//! The archive of a conversation: what compactions left out, kept
//! searchable so that nothing is really lost.
//!
//! A muninn database next to the saved conversation
//! (`<data dir>/conversations/<id>.archive/`). Every message a compaction
//! summarizes or elides is indexed as passages: a question or an answer
//! whole (cut into pieces when long), a tool output in pieces of about
//! [`PIECE_CHARS`] characters at line breaks. Each passage records the
//! message it comes from (numbered from 1, as `read_turn` takes them) and
//! a hash of that message, so a passage of a message that was taken back
//! (`/retry`) is never served.
//!
//! Search is hybrid, with the retrieval layer the documents use too
//! ([`crate::retrieval`], tuned as
//! [`crate::retrieval::search::CONVERSATIONS`]): BM25 over the words
//! (English stemming) and, when the local embedding model is there,
//! cosine similarity of meaning, fused by muninn's weighted fusion
//! (meaning 0.3, words 0.7). Until the model is downloaded, words only;
//! passages get their vectors later, when it is.
//!
//! The history of past conversations ([`super::history`]) keeps the same
//! passages ([`message_passages`]) with the conversation they come from,
//! searched the same way.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use muninn::{Document, Id};
use serde_json::{Value, json};

use crate::memory::embed::Embedder;
use crate::memory::store::VectorModel;
use crate::retrieval::search as hybrid;
use crate::retrieval::store::{Layout, Store};
use crate::store::{Conversation, Entry};

pub use crate::retrieval::words::stemmed::{coverage, stem, tokens, words};

/// The collection of passages.
const PASSAGES: &str = "passages";
/// About this many characters make one passage of a long message.
pub const PIECE_CHARS: usize = 1_500;
/// Most passages one message gives (a huge output is still searchable
/// in its first part; read_turn shows all of it).
pub const MAX_PIECES: usize = 400;

/// How an archive keeps its passages: `passages` with the text in
/// `body` (English stemming and stop words: `shards` finds
/// `SHARD_COUNT`, identifiers split at `_` anyway), `v_<model>` with the
/// vectors.
pub static LAYOUT: Layout = Layout {
  text: PASSAGES,
  schema: passages_schema,
  fields: &[("body", None)],
  vectors: vector_collection,
  vector_schema,
  vector_prefix: "v_",
};

fn passages_schema() -> muninn::Schema {
  muninn::Schema::text(["body"])
    .analyzer(muninn::AnalyzerConfig::english())
    .filterable(muninn::FieldSpec::integer("n"))
}

/// `v_` and the model's key with everything but letters and digits as
/// `_`.
pub fn vector_collection(model: &VectorModel) -> String {
  let key: String = model
    .key
    .chars()
    .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
    .collect();
  format!("v_{key}")
}

fn vector_schema(model: &VectorModel) -> muninn::Schema {
  muninn::Schema::vector(muninn::VectorField::flat(
    model.dims,
    muninn::Metric::Cosine,
  ))
}

/// One passage of the archive.
#[derive(Debug, Clone, PartialEq)]
pub struct Passage {
  /// The message it comes from, numbered from 1.
  pub message: usize,
  /// `user`, `assistant` or `tool`.
  pub role: String,
  /// For a tool output: the call, e.g. `read src/main.rs`.
  pub call: Option<String>,
  /// The lines of the message it covers, from 1.
  pub lines: (usize, usize),
  pub text: String,
  /// The fused score, higher is better (for ordering only).
  pub score: f64,
  /// The share of the query's words that occur in the passage.
  pub coverage: f64,
  /// The cosine similarity of meaning, when the model was there.
  pub similarity: Option<f64>,
}

impl Passage {
  /// A heading such as `#42 · output of read src/main.rs · lines 1-40`.
  pub fn heading(&self) -> String {
    let what = match (self.role.as_str(), &self.call) {
      ("tool", Some(call)) => format!("output of {call}"),
      ("tool", None) => "tool output".to_string(),
      ("user", _) => "user".to_string(),
      _ => "assistant".to_string(),
    };
    format!(
      "#{} · {what} · lines {}-{}",
      self.message, self.lines.0, self.lines.1
    )
  }
}

/// Where the archive of the conversation saved as `id` lives under the
/// store's root.
pub fn dir_for(store_root: &Path, id: &str) -> PathBuf {
  store_root
    .join("conversations")
    .join(format!("{id}.archive"))
}

/// A conversation's archive.
pub struct Archive {
  dir: PathBuf,
  store: Store,
  embedder: Option<Arc<dyn Embedder>>,
  /// The passages that have a vector of the current model.
  vectors: Mutex<HashSet<u64>>,
}

fn passage_id(message: usize, piece: usize) -> u64 {
  ((message as u64) << 16) | piece as u64
}

/// The hash of a message's text, to notice a message that changed.
pub fn entry_hash(e: &Entry) -> u64 {
  let mut text = format!("{}\n{}", e.role, e.content);
  for c in e.tool_calls.iter().flatten() {
    text.push_str(&c.id);
    text.push_str(&c.arguments);
  }
  text.push_str(e.tool_call_id.as_deref().unwrap_or(""));
  crate::memory::store::text_hash(&text)
}

/// The text of message `i` as passages carry it: a question, an answer
/// with the calls it made, a tool output.
pub fn entry_text(conv: &Conversation, i: usize) -> String {
  let e = &conv.messages[i];
  let mut text = e.content.clone();
  for a in &e.attachments {
    if !text.is_empty() {
      text.push('\n');
    }
    if a.is_image() {
      text.push_str(&format!("[image `{}`]", a.name));
    } else {
      text.push_str(&a.as_text());
    }
  }
  for c in e.tool_calls.iter().flatten() {
    if !text.is_empty() {
      text.push('\n');
    }
    text.push_str(&format!("[called {}]", crate::agent::describe(c, None)));
  }
  text
}

/// The call a tool output answers, as a line describes it.
pub fn call_of(conv: &Conversation, e: &Entry) -> Option<String> {
  let id = e.tool_call_id.as_deref()?;
  conv.tool_call(id).map(|c| crate::agent::describe(c, None))
}

/// `text` in pieces of about [`PIECE_CHARS`] characters, cut at line
/// breaks, each with the lines it covers (from 1).
pub fn pieces(text: &str) -> Vec<((usize, usize), String)> {
  let mut out = Vec::new();
  let mut piece = String::new();
  let mut size = 0;
  let mut first = 1;
  let mut last = 0;
  for (i, line) in text.lines().enumerate() {
    let n = i + 1;
    last = n;
    let len = line.chars().count();
    if size > 0 && size + 1 + len > PIECE_CHARS {
      out.push(((first, n - 1), std::mem::take(&mut piece)));
      size = 0;
    }
    if size == 0 {
      first = n;
    }
    if len > PIECE_CHARS {
      // A very long line is cut by characters; its last part starts the
      // next piece.
      let chars: Vec<char> = line.chars().collect();
      let mut parts = chars.chunks(PIECE_CHARS).peekable();
      while let Some(part) = parts.next() {
        let part: String = part.iter().collect();
        if parts.peek().is_some() {
          out.push(((n, n), part));
        } else {
          size = part.chars().count();
          piece = part;
        }
      }
      first = n;
      continue;
    }
    if size > 0 {
      piece.push('\n');
      size += 1;
    }
    piece.push_str(line);
    size += len;
  }
  if !piece.trim().is_empty() {
    out.push(((first, last), piece));
  }
  out
}

/// One passage of a message, as the archive and the history keep it.
pub struct Piece {
  /// Its number among the message's passages, from 0.
  pub piece: usize,
  /// The lines of the message it covers, from 1.
  pub lines: (usize, usize),
  /// What search looks at: the call a tool output answers and the text.
  pub body: String,
  /// The text.
  pub text: String,
}

/// The passages of message `i` of `conv` (at most [`MAX_PIECES`]), with
/// the call it answers (a tool output) and its hash.
pub fn message_passages(
  conv: &Conversation,
  i: usize,
) -> (Vec<Piece>, Option<String>, u64) {
  let e = &conv.messages[i];
  let call = call_of(conv, e);
  let text = entry_text(conv, i);
  // The call and the role are searchable too.
  let head = match &call {
    Some(c) => format!("output of {c}\n"),
    None => String::new(),
  };
  let pieces = pieces(&text)
    .into_iter()
    .take(MAX_PIECES)
    .enumerate()
    .map(|(piece, (lines, body))| Piece {
      piece,
      lines,
      body: format!("{head}{body}"),
      text: body,
    })
    .collect();
  (pieces, call, entry_hash(e))
}

/// How long opening an archive waits for its lock. A process started
/// while this one had the archive open holds a copy of the lock until it
/// starts its program (on Unix; moments, longer on a busy machine), so a
/// reopen right after a close waits for that instead of failing. Another
/// chook session that has the conversation open holds it for longer:
/// opening still fails then, after this wait.
const OPEN_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

impl Archive {
  /// Opens (or creates) the archive in `dir`. `embedder` adds meaning
  /// search when its model is loaded.
  pub fn open(
    dir: &Path,
    embedder: Option<Arc<dyn Embedder>>,
  ) -> Result<Archive> {
    std::fs::create_dir_all(dir)
      .with_context(|| format!("cannot create {}", dir.display()))?;
    let options = muninn::Options::default().lock_timeout(OPEN_WAIT);
    let db = muninn::Database::open(dir, options)
      .with_context(|| format!("cannot open {}", dir.display()))?;
    let store = Store::new(db, &LAYOUT, true)?;
    let have = match embedder.as_deref().and_then(|e| e.model()) {
      Some(model) => store.vector_ids(&model)?,
      None => HashSet::new(),
    };
    Ok(Archive {
      dir: dir.to_path_buf(),
      store,
      embedder,
      vectors: Mutex::new(have),
    })
  }

  pub fn dir(&self) -> &Path {
    &self.dir
  }

  /// How many passages the archive holds.
  pub fn len(&self) -> usize {
    self.store.len()
  }

  pub fn is_empty(&self) -> bool {
    self.len() == 0
  }

  /// Indexes the messages `which` (indexes into `conv.messages`) that are
  /// not in the archive as they are now. Returns the passages written.
  pub fn index(&self, conv: &Conversation, which: &[usize]) -> Result<usize> {
    let mut docs = Vec::new();
    let mut deletes = Vec::new();
    for &i in which {
      let Some(e) = conv.messages.get(i) else {
        continue;
      };
      let n = i + 1;
      let hash = entry_hash(e);
      if let Some(doc) = self.store.get(passage_id(n, 0))?
        && doc.payload["h"].as_u64() == Some(hash)
      {
        continue;
      }
      // A message that changed (retry) loses its old passages.
      for piece in 0..MAX_PIECES {
        let id = passage_id(n, piece);
        if self.store.get(id)?.is_none() {
          break;
        }
        deletes.push(Id::U64(id));
      }
      let (pieces, call, _) = message_passages(conv, i);
      for p in pieces {
        docs.push(
          Document::new(passage_id(n, p.piece))
            .text("body", p.body)
            .payload(json!({
              "n": n,
              "h": hash,
              "role": e.role,
              "call": call,
              "l0": p.lines.0,
              "l1": p.lines.1,
              "text": p.text,
            })),
        );
      }
    }
    if docs.is_empty() && deletes.is_empty() {
      return Ok(0);
    }
    let written = docs.len();
    let ids: Vec<u64> = docs
      .iter()
      .filter_map(|d| match d.id {
        Id::U64(id) => Some(id),
        _ => None,
      })
      .collect();
    self.store.write(&docs, &deletes)?;
    self.store.flush()?;
    {
      let mut have = self.vectors.lock().unwrap_or_else(|e| e.into_inner());
      for id in &ids {
        have.remove(id);
      }
    }
    self.fill_vectors()?;
    Ok(written)
  }

  /// Gives passages without a vector one, when the model is loaded.
  /// Returns how many got one.
  pub fn fill_vectors(&self) -> Result<usize> {
    let Some(embedder) = self.embedder.as_ref().filter(|e| e.ready()) else {
      return Ok(0);
    };
    let Some(model) = embedder.model() else {
      return Ok(0);
    };
    let have = self
      .vectors
      .lock()
      .unwrap_or_else(|e| e.into_inner())
      .clone();
    let todo: Vec<(u64, String)> = self
      .store
      .missing_vectors(&have)?
      .into_iter()
      .filter_map(|doc| match doc.id {
        Id::U64(id) => {
          Some((id, doc.payload["text"].as_str().unwrap_or("").to_string()))
        }
        Id::Str(_) => None,
      })
      .collect();
    if todo.is_empty() {
      return Ok(0);
    }
    let mut done = 0;
    for batch in todo.chunks(crate::retrieval::VECTOR_BATCH) {
      let texts: Vec<String> = batch.iter().map(|(_, t)| t.clone()).collect();
      let vectors = embedder.passages(&texts)?;
      let items = batch
        .iter()
        .zip(vectors)
        .map(|((id, _), v)| (*id, v, None))
        .collect();
      self.store.write_vectors(&model, items)?;
      let mut have = self.vectors.lock().unwrap_or_else(|e| e.into_inner());
      have.extend(batch.iter().map(|(id, _)| *id));
      done += batch.len();
    }
    self.store.flush_vectors(&model)?;
    Ok(done)
  }

  /// The passages that best match `query`, best first, at most `limit`;
  /// only those of messages of `conv` that are still as they were
  /// indexed.
  pub fn search(
    &self,
    conv: &Conversation,
    query: &str,
    limit: usize,
  ) -> Result<Vec<Passage>> {
    let limit = limit.max(1);
    let wide = (limit * 4).max(20);
    let _ = self.fill_vectors();
    let fused =
      search_store(&self.store, self.embedder.as_deref(), query, wide)?;
    let q = words(query);
    let weights = self.weights(&q);
    let mut out = Vec::new();
    for hit in fused {
      let Some(doc) = self.store.get(hit.id)? else {
        continue;
      };
      let p = &doc.payload;
      let n = p["n"].as_u64().unwrap_or(0) as usize;
      let fresh = n >= 1
        && conv
          .messages
          .get(n - 1)
          .is_some_and(|e| Some(entry_hash(e)) == p["h"].as_u64());
      if !fresh {
        continue;
      }
      out.push(passage_of(p, &hit, &q, &weights));
      if out.len() >= limit {
        break;
      }
    }
    Ok(out)
  }

  /// How much each word says: its inverse document frequency in the
  /// archive (a word in every passage says nothing, a rare one a lot).
  fn weights(&self, words: &[String]) -> Vec<f64> {
    crate::retrieval::words::stemmed::weights(words, self.len(), &|w| {
      self.store.document_frequency(w)
    })
  }

  /// The messages (numbered from 1) the archive has passages of.
  pub fn messages(&self) -> Result<Vec<usize>> {
    let mut out = std::collections::BTreeSet::new();
    for doc in self.store.scan(None)? {
      if let Some(n) = doc.payload["n"].as_u64() {
        out.insert(n as usize);
      }
    }
    Ok(out.into_iter().collect())
  }

  /// The embedding model is loaded, so search also goes by meaning.
  pub fn meaning(&self) -> bool {
    self.embedder.as_ref().is_some_and(|e| e.ready())
  }
}

/// The fused hits of `query` in `store` (a conversation's passages): at
/// most `wide`, best first, by words and, with `embedder`'s model, by
/// meaning, tuned as [`hybrid::CONVERSATIONS`].
pub fn search_store(
  store: &Store,
  embedder: Option<&dyn Embedder>,
  query: &str,
  wide: usize,
) -> Result<Vec<hybrid::Ranked>> {
  let text = store.search_text(query, None, wide)?;
  let mut vector = Vec::new();
  if let Some(e) = embedder
    && let Some(model) = e.model()
    && let Some(v) = e.query(query).vector
  {
    vector = store.search_vectors(&model, &v, None, wide)?;
  }
  Ok(hybrid::fuse(
    text,
    vector,
    &hybrid::CONVERSATIONS,
    0.0,
    wide,
  ))
}

/// A passage of a conversation as its payload `p` keeps it, found as
/// `hit`, with how much of the query's words `q` (weighed by `weights`)
/// it has.
pub fn passage_of(
  p: &Value,
  hit: &hybrid::Ranked,
  q: &[String],
  weights: &[f64],
) -> Passage {
  let text = p["text"].as_str().unwrap_or("").to_string();
  let call = p["call"].as_str().map(str::to_string);
  let searchable = format!("{}\n{text}", call.as_deref().unwrap_or(""));
  Passage {
    message: p["n"].as_u64().unwrap_or(0) as usize,
    role: p["role"].as_str().unwrap_or("").to_string(),
    call,
    lines: (
      p["l0"].as_u64().unwrap_or(1) as usize,
      p["l1"].as_u64().unwrap_or(1) as usize,
    ),
    coverage: coverage(q, weights, &searchable),
    similarity: hit.similarity,
    score: hit.score,
    text,
  }
}

/// Keeps a passage's payload readable in tests and the docs.
pub fn describe(p: &Value) -> String {
  format!("#{} {}", p["n"], p["role"])
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn pieces_cover_every_line_once() {
    let text: String = (1..=400)
      .map(|i| format!("line {i} with some words in it\n"))
      .collect();
    let p = pieces(&text);
    assert!(p.len() > 5, "{}", p.len());
    assert_eq!(p[0].0.0, 1);
    assert_eq!(p.last().unwrap().0.1, 400);
    for w in p.windows(2) {
      assert_eq!(w[0].0.1 + 1, w[1].0.0, "{:?} {:?}", w[0].0, w[1].0);
    }
    for (_, body) in &p {
      assert!(body.chars().count() <= PIECE_CHARS + 40, "{}", body.len());
    }
    let joined: Vec<String> = p.iter().map(|(_, b)| b.clone()).collect();
    assert_eq!(joined.join("\n").lines().count(), 400);
  }

  #[test]
  fn a_long_line_is_cut() {
    let line = "x".repeat(PIECE_CHARS * 3 + 10);
    let p = pieces(&line);
    assert_eq!(p.len(), 4);
    assert!(p.iter().all(|(l, _)| *l == (1, 1)));
    assert_eq!(p.iter().map(|(_, b)| b.len()).sum::<usize>(), line.len());
  }

  #[test]
  fn short_text_is_one_piece() {
    assert_eq!(pieces("a\nb"), vec![((1, 2), "a\nb".to_string())]);
    assert!(pieces("").is_empty());
  }

  #[test]
  fn words_skip_fillers_and_are_stemmed() {
    assert_eq!(
      words("What was the port of the staging DB? The ports, 41!"),
      ["port", "stag", "41"]
    );
    assert_eq!(words("How many shards are there?"), ["shard"]);
    assert_eq!(words("max_upload_mb"), ["max", "upload"]);
    let q = words("staging port");
    assert!((coverage(&q, &[1.0, 1.0], "port 5433") - 0.5).abs() < 1e-9);
    // A rare word counts more.
    assert!((coverage(&q, &[3.0, 1.0], "staging area") - 0.75).abs() < 1e-9);
    assert_eq!(coverage(&words("shards"), &[1.0], "SHARD_COUNT = 96"), 1.0);
  }
}
