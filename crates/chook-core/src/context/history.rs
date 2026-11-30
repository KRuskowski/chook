//! The history of past conversations: earlier conversations of a project,
//! searchable from a new one (`search_history`, `read_turn` with a
//! conversation, automatic recall when asked for). Opt-in:
//! `[context] history = "project"` (this project's conversations) or
//! `"all"` (every project's); off by default, and off without the memory
//! (`--no-memory`).
//!
//! ```text
//! <data>/conversation-history/projects/<name>-<hash>/
//!   history.json   the project and its conversations (title, dates, key)
//!   (muninn)       `passages` and `v_<model>`, as an archive keeps them
//! ```
//!
//! A project is found as for its documents and memory, by the address of
//! its `origin` remote, else its folder. Each conversation's passages are
//! those its archive has ([`super::archive::message_passages`]), with the
//! conversation they come from: what a compaction archives goes in at
//! once, and when the conversation ends (another one starts, or chook
//! stops) the rest of it, unless `history_turns = "archived"`. A
//! conversation that changed since is indexed again, message by message
//! (a message taken back loses its passages); one whose file is gone
//! loses all of them ([`sweep`], [`remove_conversation`]).
//!
//! Search is the archive's ([`super::archive::search_store`], tuned as
//! [`crate::retrieval::search::CONVERSATIONS`]): words (English stemming)
//! and, with the memory's local model, meaning. A passage's id is the
//! conversation's 32-bit key (unique among all projects' histories) and
//! its message and piece numbers, so the histories of several projects
//! are searched together. Like the document sets, a history is opened
//! only for the moment it is needed, so several chook processes take
//! turns, and `history.json` is written only by whoever holds the
//! database for writing.
//!
//! Nothing leaves the computer: indexing, the model and search run here,
//! and the model only sees the passages it is given.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context as _, Result, anyhow, bail};
use chrono::{DateTime, Local};
use muninn::{Document, Filter, Id};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::archive::{self, Passage};
use crate::memory::embed::Embedder;
use crate::memory::layers;
use crate::memory::store::VectorModel;
use crate::memory::types::ProjectRef;
use crate::retrieval::store::{Layout, Store, open_database, would_block};
use crate::store::Conversation;

/// The history's folder in the data folder.
pub const DIR_NAME: &str = "conversation-history";
/// A project's history: what it is and its conversations.
pub const META_FILE: &str = "history.json";
/// How long a process waits for another one to finish with a history.
const BUSY: std::time::Duration = layers::BUSY_TIMEOUT;
/// Messages of one conversation the history keeps (the id has 16 bits
/// for them).
const MAX_MESSAGES: usize = u16::MAX as usize;

/// `[context] history`.
#[derive(
  Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
  #[default]
  Off,
  /// Earlier conversations of the same project.
  Project,
  /// Earlier conversations of every project.
  All,
}

impl Mode {
  pub fn name(self) -> &'static str {
    match self {
      Mode::Off => "off",
      Mode::Project => "project",
      Mode::All => "all",
    }
  }
}

/// `[context] history_turns`: what of a conversation goes into the
/// history.
#[derive(
  Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Turns {
  /// Every message, when the conversation ends (and what a compaction
  /// archives, at once).
  #[default]
  All,
  /// Only what compactions archived.
  Archived,
}

/// How a history keeps its passages: as an archive, and filterable by
/// conversation.
pub static LAYOUT: Layout = Layout {
  text: "passages",
  schema: passages_schema,
  fields: &[("body", None)],
  vectors: archive::vector_collection,
  vector_schema,
  vector_prefix: "v_",
};

fn passages_schema() -> muninn::Schema {
  muninn::Schema::text(["body"])
    .analyzer(muninn::AnalyzerConfig::english())
    .filterable(muninn::FieldSpec::keyword("c"))
    .filterable(muninn::FieldSpec::integer("n"))
}

fn vector_schema(model: &VectorModel) -> muninn::Schema {
  muninn::Schema::vector(muninn::VectorField::flat(
    model.dims,
    muninn::Metric::Cosine,
  ))
  .filterable(muninn::FieldSpec::keyword("c"))
}

/// A conversation as `history.json` keeps it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConversationMeta {
  pub id: String,
  pub key: u32,
  pub title: String,
  pub created: DateTime<Local>,
  /// When it was saved last, as indexed.
  pub updated: DateTime<Local>,
  /// The messages that were indexed (all, or those archived).
  pub messages: usize,
}

/// `history.json`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct HistoryMeta {
  /// The project's key and name.
  pub key: String,
  pub name: String,
  #[serde(default)]
  pub conversations: Vec<ConversationMeta>,
}

/// One passage found in the history.
#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
  /// The conversation's id (its file name), title and when it started.
  pub conversation: String,
  pub title: String,
  pub created: DateTime<Local>,
  /// The project it belongs to.
  pub project: String,
  pub passage: Passage,
}

impl Hit {
  /// `"Fix the parser" (2026-11-20, 2026-11-20_10-00-00) #42 · output of
  /// read src/x.rs · lines 1-40`.
  pub fn heading(&self) -> String {
    format!(
      "\"{}\" ({}, {}) {}",
      self.title,
      self.created.format("%Y-%m-%d"),
      self.conversation,
      self.passage.heading()
    )
  }
}

/// The id of piece `piece` of message `n` of the conversation `key`.
fn passage_id(key: u32, n: usize, piece: usize) -> u64 {
  ((key as u64) << 32) | ((n as u64) << 16) | piece as u64
}

/// The history of a session's project; see the module docs.
pub struct History {
  /// `<data>/conversation-history`.
  root: PathBuf,
  /// `<data>`, for the conversations themselves.
  data: PathBuf,
  /// The project's key and name.
  project: (String, String),
  mode: Mode,
  turns: Turns,
  embedder: Option<Arc<dyn Embedder>>,
  /// Writers of this process take turns (the session and its background
  /// thread); other processes wait for the database's lock.
  writing: std::sync::Mutex<()>,
}

/// The project folder of a history: its name made safe and a hash of its
/// key, as for documents.
fn project_dir(root: &Path, key: &str, name: &str) -> PathBuf {
  root
    .join("projects")
    .join(crate::documents::store::project_folder(name, key))
}

/// Every project's history folder under `root`.
fn all_dirs(root: &Path) -> Vec<PathBuf> {
  let Ok(entries) = std::fs::read_dir(root.join("projects")) else {
    return Vec::new();
  };
  let mut dirs: Vec<PathBuf> = entries
    .flatten()
    .map(|e| e.path())
    .filter(|p| p.join(META_FILE).is_file())
    .collect();
  dirs.sort();
  dirs
}

fn read_meta(dir: &Path) -> Result<HistoryMeta> {
  let path = dir.join(META_FILE);
  let text = std::fs::read_to_string(&path)
    .with_context(|| format!("cannot read {}", path.display()))?;
  serde_json::from_str(&text)
    .with_context(|| format!("{} is damaged", path.display()))
}

fn write_meta(dir: &Path, meta: &HistoryMeta) -> Result<()> {
  let text = serde_json::to_string_pretty(meta)? + "\n";
  let path = dir.join(META_FILE);
  crate::scratch::atomic_write(&path, text.as_bytes())
    .with_context(|| format!("cannot write {}", path.display()))
}

/// A history's database, open for one operation.
struct Open {
  dir: PathBuf,
  store: Store,
  meta: HistoryMeta,
}

/// Opens the history in `dir` (`None` when there is none), waiting for
/// another process to finish with it.
fn open(dir: &Path, write: bool) -> Result<Option<Open>> {
  if !dir.join(META_FILE).is_file() {
    return Ok(None);
  }
  let db = match open_database(dir, write, BUSY) {
    Ok(db) => db,
    Err(e) if would_block(&e) => bail!(
      "the conversation history is busy: another chook process has {} open \
       for longer than {} s",
      dir.display(),
      BUSY.as_secs()
    ),
    Err(e) => {
      return Err(anyhow!(e))
        .with_context(|| format!("cannot open {}", dir.display()));
    }
  };
  let meta = read_meta(dir)?;
  let store = Store::new(db, &LAYOUT, write)?;
  Ok(Some(Open {
    dir: dir.to_path_buf(),
    store,
    meta,
  }))
}

/// Opens the history in `dir` for writing, making it first.
fn open_or_create(dir: &Path, key: &str, name: &str) -> Result<Open> {
  if let Some(open) = open(dir, true)? {
    return Ok(open);
  }
  let parent = dir.parent().context("a history needs a parent folder")?;
  if let Some(root) = parent.parent() {
    layers::create_private_dir(root)?;
  }
  layers::create_private_dir(parent)?;
  // Built aside and renamed, so a half-made history is never seen;
  // another process (or thread) that made it first wins.
  static MADE: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
  let tmp = parent.join(format!(
    ".creating-{}-{}-{}",
    dir
      .file_name()
      .and_then(|n| n.to_str())
      .unwrap_or("history"),
    std::process::id(),
    MADE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
  ));
  let _ = std::fs::remove_dir_all(&tmp);
  std::fs::create_dir_all(&tmp)
    .with_context(|| format!("cannot create {}", tmp.display()))?;
  layers::make_private(&tmp);
  {
    let db = muninn::Database::open(&tmp, layers::options())
      .with_context(|| format!("cannot create {}", tmp.display()))?;
    Store::new(db, &LAYOUT, true)?;
  }
  write_meta(
    &tmp,
    &HistoryMeta {
      key: key.to_string(),
      name: name.to_string(),
      conversations: Vec::new(),
    },
  )?;
  if std::fs::rename(&tmp, dir).is_err() {
    let _ = std::fs::remove_dir_all(&tmp);
  }
  open(dir, true)?.with_context(|| format!("cannot open {}", dir.display()))
}

impl Open {
  fn save(&self) -> Result<()> {
    write_meta(&self.dir, &self.meta)
  }

  /// The ids of every passage of conversation `id`.
  fn passages_of(&self, id: &str) -> Result<Vec<Id>> {
    Ok(
      self
        .store
        .scan(Some(&Filter::eq("c", id)))?
        .into_iter()
        .map(|d| d.id)
        .collect(),
    )
  }

  /// Deletes conversation `id` with its passages; whether it was there.
  fn remove(&mut self, id: &str) -> Result<bool> {
    let ids = self.passages_of(id)?;
    self.store.delete(&ids)?;
    let _ = self.store.flush();
    let before = self.meta.conversations.len();
    self.meta.conversations.retain(|c| c.id != id);
    let gone = before != self.meta.conversations.len() || !ids.is_empty();
    if gone {
      self.save()?;
    }
    Ok(gone)
  }
}

/// The keys of the conversations in every history under `root`.
fn taken_keys(root: &Path) -> HashSet<u32> {
  all_dirs(root)
    .iter()
    .filter_map(|d| read_meta(d).ok())
    .flat_map(|m| m.conversations.into_iter().map(|c| c.key))
    .collect()
}

impl History {
  /// The history of the session in `project` with the data folder
  /// `data_dir`; None when it is off.
  pub fn new(
    data_dir: &Path,
    project: &ProjectRef,
    mode: Mode,
    turns: Turns,
    embedder: Option<Arc<dyn Embedder>>,
  ) -> Option<History> {
    if mode == Mode::Off {
      return None;
    }
    Some(History {
      root: data_dir.join(DIR_NAME),
      data: data_dir.to_path_buf(),
      project: (
        crate::memory::project::project_key(project),
        crate::memory::project::project_name(project),
      ),
      mode,
      turns,
      embedder,
      writing: std::sync::Mutex::new(()),
    })
  }

  pub fn mode(&self) -> Mode {
    self.mode
  }

  pub fn turns(&self) -> Turns {
    self.turns
  }

  /// The project's name.
  pub fn project_name(&self) -> &str {
    &self.project.1
  }

  /// Meaning search works now.
  pub fn meaning(&self) -> bool {
    self.embedder.as_ref().is_some_and(|e| e.ready())
  }

  fn own_dir(&self) -> PathBuf {
    project_dir(&self.root, &self.project.0, &self.project.1)
  }

  /// The histories searched: the project's, or every project's.
  fn dirs(&self) -> Vec<PathBuf> {
    match self.mode {
      Mode::All => all_dirs(&self.root),
      _ => {
        let own = self.own_dir();
        if own.join(META_FILE).is_file() {
          vec![own]
        } else {
          Vec::new()
        }
      }
    }
  }

  /// The conversations that can be searched (newest first), with their
  /// project.
  pub fn conversations(&self) -> Vec<(String, ConversationMeta)> {
    let mut out: Vec<(String, ConversationMeta)> = self
      .dirs()
      .iter()
      .filter_map(|d| read_meta(d).ok())
      .flat_map(|m| {
        let name = m.name.clone();
        m.conversations.into_iter().map(move |c| (name.clone(), c))
      })
      .collect();
    out.sort_by(|a, b| b.1.updated.cmp(&a.1.updated));
    out
  }

  /// Indexes the messages `which` (indexes into `conv.messages`) of the
  /// saved conversation `conv` into the project's history, those that are
  /// not there as they are now; with `all`, also drops the passages of
  /// messages that are gone. Returns the passages written.
  pub fn index(
    &self,
    conv: &Conversation,
    which: &[usize],
    all: bool,
  ) -> Result<usize> {
    let Some(id) = conv.id.clone() else {
      return Ok(0);
    };
    let _turn = self.writing.lock().unwrap_or_else(|e| e.into_inner());
    let mut open =
      open_or_create(&self.own_dir(), &self.project.0, &self.project.1)?;
    let key = match open.meta.conversations.iter().find(|c| c.id == id) {
      Some(c) => c.key,
      None => {
        // From the conversation's id, so indexing the same conversations
        // again gives the same ids; the next free one when taken.
        let taken = taken_keys(&self.root);
        let mut k = (crate::memory::store::text_hash(&id) as u32).max(1);
        while taken.contains(&k) {
          k = k.wrapping_add(1).max(1);
        }
        k
      }
    };
    let mut docs = Vec::new();
    let mut deletes = Vec::new();
    for &i in which {
      let n = i + 1;
      if i >= conv.messages.len() || n > MAX_MESSAGES {
        continue;
      }
      let e = &conv.messages[i];
      let hash = archive::entry_hash(e);
      if let Some(doc) = open.store.get(passage_id(key, n, 0))?
        && doc.payload["h"].as_u64() == Some(hash)
      {
        continue;
      }
      for piece in 0..archive::MAX_PIECES {
        let pid = passage_id(key, n, piece);
        if open.store.get(pid)?.is_none() {
          break;
        }
        deletes.push(Id::U64(pid));
      }
      let (pieces, call, _) = archive::message_passages(conv, i);
      for p in pieces {
        docs.push(
          Document::new(passage_id(key, n, p.piece))
            .text("body", p.body)
            .payload(json!({
              "c": id,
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
    if all {
      // Messages taken back since.
      for d in open.store.scan(Some(&Filter::eq("c", id.as_str())))? {
        let n = d.payload["n"].as_u64().unwrap_or(0) as usize;
        if n > conv.messages.len() {
          deletes.push(d.id);
        }
      }
    }
    let written = docs.len();
    if !docs.is_empty() || !deletes.is_empty() {
      open.store.delete(&deletes)?;
      open.store.upsert(&docs)?;
      open.store.flush()?;
      if let Some(e) = self.embedder.as_ref().filter(|e| e.ready())
        && let Some(model) = e.model()
      {
        let texts: Vec<String> = docs
          .iter()
          .map(|d| d.payload["text"].as_str().unwrap_or("").to_string())
          .collect();
        if let Ok(vectors) = crate::retrieval::embed_all(e.as_ref(), &texts) {
          let items = docs
            .iter()
            .zip(vectors)
            .filter_map(|(d, v)| match d.id {
              Id::U64(pid) => Some((pid, v, Some(json!({"c": id})))),
              Id::Str(_) => None,
            })
            .collect();
          open.store.put_vectors(&model, items)?;
        }
      }
    }
    let indexed = which.iter().filter(|&&i| i < conv.messages.len()).count();
    let entry = ConversationMeta {
      id: id.clone(),
      key,
      title: conv.title(),
      created: conv.created,
      updated: conv.updated,
      messages: match open.meta.conversations.iter().find(|c| c.id == id) {
        Some(c) if !all => c.messages.max(indexed),
        _ => indexed,
      },
    };
    let had = open.meta.conversations.iter().position(|c| c.id == id);
    match had {
      Some(i) if open.meta.conversations[i] == entry => {}
      Some(i) => {
        open.meta.conversations[i] = entry;
        open.save()?;
      }
      None => {
        open.meta.conversations.push(entry);
        open.save()?;
      }
    }
    Ok(written)
  }

  /// Indexes what of `conv` belongs in the history now that it ends:
  /// every message, or (`history_turns = "archived"`) what compactions
  /// archived.
  pub fn index_ended(&self, conv: &Conversation) -> Result<usize> {
    if conv.id.is_none() || conv.messages.is_empty() {
      return Ok(0);
    }
    match self.turns {
      Turns::All => {
        let all: Vec<usize> = (0..conv.messages.len()).collect();
        self.index(conv, &all, true)
      }
      Turns::Archived => self.index(conv, &archived(conv), false),
    }
  }

  /// Gives the passages of the project's history without a vector of the
  /// current model one; how many got one.
  pub fn fill_vectors(&self) -> Result<usize> {
    let Some(e) = self.embedder.as_ref().filter(|e| e.ready()) else {
      return Ok(0);
    };
    let Some(model) = e.model() else {
      return Ok(0);
    };
    let dir = self.own_dir();
    let todo = match open(&dir, false)? {
      Some(o) => {
        let have = o.store.vector_ids(&model)?;
        o.store.missing_vectors(&have)?
      }
      None => return Ok(0),
    };
    if todo.is_empty() {
      return Ok(0);
    }
    let texts: Vec<String> = todo
      .iter()
      .map(|d| d.payload["text"].as_str().unwrap_or("").to_string())
      .collect();
    let vectors = crate::retrieval::embed_all(e.as_ref(), &texts)?;
    let _turn = self.writing.lock().unwrap_or_else(|e| e.into_inner());
    let Some(o) = open(&dir, true)? else {
      return Ok(0);
    };
    let items: Vec<(u64, Vec<f32>, Option<serde_json::Value>)> = todo
      .iter()
      .zip(vectors)
      .filter_map(|(d, v)| match d.id {
        Id::U64(pid) => Some((pid, v, Some(json!({"c": d.payload["c"]})))),
        Id::Str(_) => None,
      })
      .collect();
    let n = items.len();
    o.store.put_vectors(&model, items)?;
    Ok(n)
  }

  /// The passages of earlier conversations that best match `query`, best
  /// first, at most `limit`; none of the conversation `except` (the
  /// current one, which has its own archive).
  pub fn search(
    &self,
    query: &str,
    limit: usize,
    except: Option<&str>,
  ) -> Result<Vec<Hit>> {
    let limit = limit.max(1);
    let wide = (limit * 4).max(20);
    let mut text = Vec::new();
    let mut vector = Vec::new();
    let mut opened: Vec<Open> = Vec::new();
    let embedder = self.embedder.as_deref().filter(|e| e.ready());
    let model = embedder.and_then(|e| e.model());
    let q_vector = match (embedder, &model) {
      (Some(e), Some(_)) => e.query(query).vector,
      _ => None,
    };
    for dir in self.dirs() {
      let Some(o) = open(&dir, false)? else {
        continue;
      };
      // Wider when the current conversation's passages are left out.
      let k = wide + if except.is_some() { wide } else { 0 };
      text.extend(o.store.search_text(query, None, k)?);
      if let (Some(m), Some(v)) = (&model, &q_vector) {
        vector.extend(o.store.search_vectors(m, v, None, k)?);
      }
      opened.push(o);
    }
    if opened.is_empty() {
      return Ok(Vec::new());
    }
    crate::retrieval::search::sort(&mut text);
    crate::retrieval::search::sort(&mut vector);
    let fused = crate::retrieval::search::fuse(
      text,
      vector,
      &crate::retrieval::search::CONVERSATIONS,
      0.0,
      wide * 2,
    );
    let q = archive::words(query);
    let total: usize = opened.iter().map(|o| o.store.len()).sum();
    let weights = crate::retrieval::words::stemmed::weights(&q, total, &|w| {
      opened.iter().map(|o| o.store.document_frequency(w)).sum()
    });
    let mut out = Vec::new();
    for hit in fused {
      let key = (hit.id >> 32) as u32;
      let Some((o, c)) = opened.iter().find_map(|o| {
        o.meta
          .conversations
          .iter()
          .find(|c| c.key == key)
          .map(|c| (o, c))
      }) else {
        continue;
      };
      if Some(c.id.as_str()) == except {
        continue;
      }
      let Some(doc) = o.store.get(hit.id)? else {
        continue;
      };
      out.push(Hit {
        conversation: c.id.clone(),
        title: c.title.clone(),
        created: c.created,
        project: o.meta.name.clone(),
        passage: archive::passage_of(&doc.payload, &hit, &q, &weights),
      });
      if out.len() >= limit {
        break;
      }
    }
    Ok(out)
  }

  /// Whether conversation `id` is one the history can show (it is in a
  /// history searched).
  pub fn knows(&self, id: &str) -> bool {
    self.conversations().iter().any(|(_, c)| c.id == id)
  }

  /// The saved conversation `id`, when the history knows it.
  pub fn load(&self, id: &str) -> Result<Conversation> {
    if !self.knows(id) {
      bail!(
        "there is no conversation `{id}` in the conversation history{}; \
         search_history names them",
        match self.mode {
          Mode::All => "",
          _ => " of this project",
        }
      );
    }
    crate::store::Store::new(&self.data).load(id)
  }

  /// Indexes saved conversations of this project (started in `root`)
  /// that are not in its history as they were saved last, the newest
  /// first, at most `limit`, but not `except` (the current one). How
  /// many were indexed.
  pub fn catch_up(
    &self,
    root: &str,
    except: Option<&str>,
    limit: usize,
  ) -> usize {
    let store = crate::store::Store::new(&self.data);
    let Ok(list) = store.list() else {
      return 0;
    };
    let known: Vec<ConversationMeta> = read_meta(&self.own_dir())
      .map(|m| m.conversations)
      .unwrap_or_default();
    let mut done = 0;
    for s in list.iter().filter(|s| s.root.as_deref() == Some(root)) {
      if done >= limit || Some(s.id.as_str()) == except {
        continue;
      }
      let fresh = known.iter().any(|c| c.id == s.id && c.updated >= s.updated);
      if fresh {
        continue;
      }
      let Ok(conv) = store.load(&s.id) else {
        continue;
      };
      if self.index_ended(&conv).is_ok() {
        done += 1;
      }
    }
    done
  }
}

/// The messages compactions of `conv` archived: everything they
/// summarized and every output they cut down.
pub fn archived(conv: &Conversation) -> Vec<usize> {
  let mut out: std::collections::BTreeSet<usize> = Default::default();
  for c in &conv.compactions {
    if c.summary.is_some() {
      out.extend(0..c.upto.min(conv.messages.len()));
    }
    out.extend(
      c.elided
        .iter()
        .copied()
        .filter(|&i| i < conv.messages.len()),
    );
  }
  out.into_iter().collect()
}

/// Deletes the passages of conversation `id` from every history in the
/// data folder `data_dir`; whether there were any.
pub fn remove_conversation(data_dir: &Path, id: &str) -> Result<bool> {
  let mut gone = false;
  for dir in all_dirs(&data_dir.join(DIR_NAME)) {
    let Some(mut o) = open(&dir, true)? else {
      continue;
    };
    if o.meta.conversations.iter().any(|c| c.id == id) {
      gone |= o.remove(id)?;
    }
  }
  Ok(gone)
}

/// Deletes from every history the conversations whose file is gone (and
/// that are not `keep`); how many went. A history another process has
/// open is left for next time.
pub fn sweep(data_dir: &Path, keep: &dyn Fn(&str) -> bool) -> usize {
  let conversations = data_dir.join("conversations");
  let saved =
    |id: &str| keep(id) || conversations.join(format!("{id}.json")).exists();
  let mut removed = 0;
  for dir in all_dirs(&data_dir.join(DIR_NAME)) {
    let Ok(meta) = read_meta(&dir) else {
      continue;
    };
    let gone: Vec<String> = meta
      .conversations
      .iter()
      .filter(|c| !saved(&c.id))
      .map(|c| c.id.clone())
      .collect();
    if gone.is_empty() {
      continue;
    }
    let db =
      match open_database(&dir, true, std::time::Duration::from_millis(50)) {
        Ok(db) => db,
        Err(_) => continue,
      };
    let Ok(store) = Store::new(db, &LAYOUT, false) else {
      continue;
    };
    // Read again now that it is ours.
    let Ok(meta) = read_meta(&dir) else {
      continue;
    };
    let mut o = Open {
      dir: dir.clone(),
      store,
      meta,
    };
    for id in gone {
      if o.remove(&id).unwrap_or(false) {
        removed += 1;
      }
    }
  }
  removed
}

#[cfg(test)]
mod tests;
