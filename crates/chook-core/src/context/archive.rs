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
//! Search is hybrid, as the memory's recall: BM25 over the words (English
//! stemming) and, when the local embedding model is there, cosine
//! similarity of meaning, fused by muninn's weighted fusion (meaning 0.3,
//! words 0.7).
//! Until the model is downloaded, words only; passages get their vectors
//! later, when it is.
//!
//! The seam for searching across conversations later: an [`Archive`] is a
//! directory and a set of passages with their message numbers; a
//! project-wide history would be one more archive whose passages also
//! name their conversation, searched with the same [`Archive::search`].

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context as _, Result};
use muninn::{Document, Id, Query};
use serde_json::{Value, json};

use crate::memory::embed::Embedder;
use crate::store::{Conversation, Entry};

/// The collection of passages.
const PASSAGES: &str = "passages";
/// About this many characters make one passage of a long message.
pub const PIECE_CHARS: usize = 1_500;
/// The weight of meaning against words. Lower than the memory's 0.7:
/// passages of a conversation are long and full of code, where words
/// find a detail and meaning blurs it (on the synthetic session of
/// docs/context.md, 0.3 matched words alone, 0.5 and 0.7 lost first
/// places).
const MEANING_WEIGHT: f32 = 0.3;
/// Most passages one message gives (a huge output is still searchable
/// in its first part; read_turn shows all of it).
const MAX_PIECES: usize = 400;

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
  db: muninn::Database,
  passages: muninn::Collection,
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

/// Strips the common English plural and verb endings, so `shards`
/// matches `shard` and `rotated` `rotate`d text (a rough stem, for
/// telling how well a passage fits; search itself stems properly).
pub fn stem(word: &str) -> String {
  let n = word.chars().count();
  for (suffix, keep) in [("ies", "y"), ("es", ""), ("s", ""), ("ing", "")] {
    if n > suffix.len() + 3
      && let Some(base) = word.strip_suffix(suffix)
    {
      return format!("{base}{keep}");
    }
  }
  match word.strip_suffix("ed") {
    Some(base) if n > 5 => base.to_string(),
    _ => word.to_string(),
  }
}

/// The words of `text`, lower case and stemmed, split at everything but
/// letters and digits (so `max_upload_mb` is three words).
pub fn tokens(text: &str) -> HashSet<String> {
  text
    .split(|c: char| !c.is_alphanumeric())
    .filter(|w| !w.is_empty())
    .map(|w| stem(&w.to_lowercase()))
    .collect()
}

/// The distinct words of a query that say something: stemmed, at least
/// three characters (numbers two), not a common English or German
/// filler word.
pub fn words(text: &str) -> Vec<String> {
  const STOP: &[&str] = &[
    "the", "and", "for", "are", "was", "were", "that", "this", "with", "what",
    "which", "who", "how", "why", "when", "where", "did", "does", "has",
    "have", "had", "you", "your", "our", "its", "from", "into", "about",
    "there", "their", "them", "then", "than", "can", "could", "would",
    "should", "will", "not", "but", "all", "any", "one", "use", "used", "set",
    "get", "many", "much", "there", "der", "die", "das", "und", "ist", "wie",
    "wir", "ich", "mit", "von", "den", "dem", "des", "ein", "eine", "nicht",
    "auf",
  ];
  let mut seen = HashSet::new();
  text
    .split(|c: char| !c.is_alphanumeric())
    .map(str::to_lowercase)
    .filter(|w| {
      let digits = w.chars().all(|c| c.is_ascii_digit());
      w.chars().count() >= if digits { 2 } else { 3 }
        && !STOP.contains(&w.as_str())
    })
    .map(|w| stem(&w))
    .filter(|w| seen.insert(w.clone()))
    .collect()
}

/// How much of `query` (its words, each weighted by how rare it is in
/// the archive: `weights`) `text` has, from 0 to 1.
pub fn coverage(query: &[String], weights: &[f64], text: &str) -> f64 {
  let total: f64 = weights.iter().sum();
  if query.is_empty() || total <= 0.0 {
    return 0.0;
  }
  let have = tokens(text);
  let found: f64 = query
    .iter()
    .zip(weights)
    .filter(|(w, _)| have.contains(w.as_str()))
    .map(|(_, weight)| weight)
    .sum();
  found / total
}

fn vector_collection(e: &dyn Embedder) -> Option<(String, usize)> {
  let model = e.model()?;
  let key: String = model
    .key
    .chars()
    .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
    .collect();
  Some((format!("v_{key}"), model.dims))
}

impl Archive {
  /// Opens (or creates) the archive in `dir`. `embedder` adds meaning
  /// search when its model is loaded.
  pub fn open(
    dir: &Path,
    embedder: Option<Arc<dyn Embedder>>,
  ) -> Result<Archive> {
    std::fs::create_dir_all(dir)
      .with_context(|| format!("cannot create {}", dir.display()))?;
    let db = muninn::Database::open(dir, muninn::Options::default())
      .with_context(|| format!("cannot open {}", dir.display()))?;
    let passages = match db.collection(PASSAGES) {
      Ok(c) => c,
      Err(muninn::Error::NotFound(_)) => db.create_collection(
        PASSAGES,
        // English stemming and stop words: `shards` finds `SHARD_COUNT`
        // (identifiers split at `_` anyway).
        muninn::Schema::text(["body"])
          .analyzer(muninn::AnalyzerConfig::english())
          .filterable(muninn::FieldSpec::integer("n")),
      )?,
      Err(e) => return Err(e.into()),
    };
    let archive = Archive {
      dir: dir.to_path_buf(),
      db,
      passages,
      embedder,
      vectors: Mutex::new(HashSet::new()),
    };
    if let Some(c) = archive.vector_store(false)? {
      let mut have = archive.vectors.lock().unwrap_or_else(|e| e.into_inner());
      for doc in c.scan(None)? {
        if let Id::U64(id) = doc?.id {
          have.insert(id);
        }
      }
    }
    Ok(archive)
  }

  pub fn dir(&self) -> &Path {
    &self.dir
  }

  /// The vector collection of the current model; created when `create`.
  fn vector_store(&self, create: bool) -> Result<Option<muninn::Collection>> {
    let Some((name, dims)) =
      self.embedder.as_deref().and_then(vector_collection)
    else {
      return Ok(None);
    };
    match self.db.collection(&name) {
      Ok(c) => Ok(Some(c)),
      Err(muninn::Error::NotFound(_)) if create => {
        Ok(Some(self.db.create_collection(
          &name,
          muninn::Schema::vector(muninn::VectorField::flat(
            dims,
            muninn::Metric::Cosine,
          )),
        )?))
      }
      Err(muninn::Error::NotFound(_)) => Ok(None),
      Err(e) => Err(e.into()),
    }
  }

  /// How many passages the archive holds.
  pub fn len(&self) -> usize {
    self
      .passages
      .stats()
      .map(|s| s.live_docs as usize)
      .unwrap_or(0)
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
      let first = Id::U64(passage_id(n, 0));
      if let Some(doc) = self.passages.get(&first)?
        && doc.payload["h"].as_u64() == Some(hash)
      {
        continue;
      }
      // A message that changed (retry) loses its old passages.
      for piece in 0..MAX_PIECES {
        let id = Id::U64(passage_id(n, piece));
        if self.passages.get(&id)?.is_none() {
          break;
        }
        deletes.push(id);
      }
      let call = call_of(conv, e);
      let text = entry_text(conv, i);
      for (piece, (lines, body)) in
        pieces(&text).into_iter().take(MAX_PIECES).enumerate()
      {
        // The call and the role are searchable too.
        let head = match &call {
          Some(c) => format!("output of {c}\n"),
          None => String::new(),
        };
        docs.push(
          Document::new(passage_id(n, piece))
            .text("body", format!("{head}{body}"))
            .payload(json!({
              "n": n,
              "h": hash,
              "role": e.role,
              "call": call,
              "l0": lines.0,
              "l1": lines.1,
              "text": body,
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
    self.passages.write(&docs, &deletes)?;
    self.passages.flush()?;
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
    let have = self
      .vectors
      .lock()
      .unwrap_or_else(|e| e.into_inner())
      .clone();
    let mut todo: Vec<(u64, String)> = Vec::new();
    for doc in self.passages.scan(None)? {
      let doc = doc?;
      if let Id::U64(id) = doc.id
        && !have.contains(&id)
      {
        let text = doc.payload["text"].as_str().unwrap_or("").to_string();
        todo.push((id, text));
      }
    }
    if todo.is_empty() {
      return Ok(0);
    }
    let Some(store) = self.vector_store(true)? else {
      return Ok(0);
    };
    let mut done = 0;
    for batch in todo.chunks(64) {
      let texts: Vec<String> = batch.iter().map(|(_, t)| t.clone()).collect();
      let vectors = embedder.passages(&texts)?;
      let docs: Vec<Document> = batch
        .iter()
        .zip(vectors)
        .map(|((id, _), v)| Document::new(*id).vector(v))
        .collect();
      store.upsert(&docs)?;
      let mut have = self.vectors.lock().unwrap_or_else(|e| e.into_inner());
      have.extend(batch.iter().map(|(id, _)| *id));
      done += docs.len();
    }
    store.flush()?;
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
    let text_hits: Vec<muninn::SearchHit> = if query.trim().is_empty() {
      Vec::new()
    } else {
      self
        .passages
        .search(&Query::text(query).fields(["body"]).k(wide))?
    };
    let mut similarity: std::collections::HashMap<u64, f64> =
      std::collections::HashMap::new();
    let mut vector_hits: Vec<muninn::SearchHit> = Vec::new();
    if let Some(e) = &self.embedder
      && let Some(v) = e.query(query).vector
      && let Some(store) = self.vector_store(false)?
    {
      for hit in store.search(&Query::vector(v).k(wide))? {
        if let Id::U64(id) = hit.id {
          similarity.insert(id, f64::from(hit.score));
        }
        vector_hits.push(hit);
      }
    }
    let fused = if vector_hits.is_empty() {
      text_hits
    } else {
      muninn::Fusion::Weighted {
        vector: MEANING_WEIGHT,
        text: 1.0 - MEANING_WEIGHT,
      }
      .fuse(&vector_hits, &text_hits, wide)
    };
    let q = words(query);
    let weights = self.weights(&q);
    let mut out = Vec::new();
    for hit in fused {
      let Some(doc) = self.passages.get(&hit.id)? else {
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
      let text = p["text"].as_str().unwrap_or("").to_string();
      let call = p["call"].as_str().map(str::to_string);
      let searchable = format!("{}\n{text}", call.as_deref().unwrap_or(""));
      out.push(Passage {
        message: n,
        role: p["role"].as_str().unwrap_or("").to_string(),
        call,
        lines: (
          p["l0"].as_u64().unwrap_or(1) as usize,
          p["l1"].as_u64().unwrap_or(1) as usize,
        ),
        coverage: coverage(&q, &weights, &searchable),
        similarity: match hit.id {
          Id::U64(id) => similarity.get(&id).copied(),
          _ => None,
        },
        score: f64::from(hit.score),
        text,
      });
      if out.len() >= limit {
        break;
      }
    }
    Ok(out)
  }

  /// How much each word says: its inverse document frequency in the
  /// archive (a word in every passage says nothing, a rare one a lot).
  fn weights(&self, words: &[String]) -> Vec<f64> {
    let n = self.len().max(1) as f64;
    words
      .iter()
      .map(|w| {
        let df = self
          .passages
          .search(
            &Query::text(w.as_str())
              .fields(["body"])
              .k(self.len().max(1)),
          )
          .map(|hits| hits.len())
          .unwrap_or(0) as f64;
        // A word no passage has cannot tell passages apart ("answer in
        // one line"); it counts for nothing.
        if df == 0.0 {
          0.0
        } else {
          ((n + 1.0) / (df + 1.0)).ln().max(0.05)
        }
      })
      .collect()
  }

  /// The messages (numbered from 1) the archive has passages of.
  pub fn messages(&self) -> Result<Vec<usize>> {
    let mut out = std::collections::BTreeSet::new();
    for doc in self.passages.scan(None)? {
      if let Some(n) = doc?.payload["n"].as_u64() {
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
