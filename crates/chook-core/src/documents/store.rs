//! Document sets on disk: one muninn database per set, in chook's data
//! folder, apart from the memory.
//!
//! ```text
//! <data>/documents/
//!   conversations/<conversation id>/   a conversation's documents
//!   projects/<name>-<hash>/            kept for a project
//!   global/                            kept for every project
//! ```
//!
//! A project's set is found by the same key as its memory layer
//! ([`crate::memory::project::project_key`]): the address of its `origin`
//! remote, else its folder; the folder name is its name and a hash of the
//! key. Every set folder holds `set.json` (what the set is and its
//! documents with their outlines) and a muninn database with two
//! collections: `chunks` (the passages' text, searched with BM25, and
//! where each comes from) and `vec-<model>` (a vector per passage, for
//! meaning search with that model).
//!
//! A passage's id is the document's 32-bit key shifted by 20 bits plus
//! its number, so it fits a JSON number and stays the same when the
//! document moves to another set.
//!
//! Like the memory's layers, a set is opened only for the moment it is
//! needed, for writing (one process at a time) or read-only (any number),
//! and `set.json` is only written by whoever holds the database open for
//! writing, so several chook processes take turns.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use muninn::{Document, FieldSpec, Filter, Id, Query};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::chunk::{Chunk, Format, Heading};
use crate::memory::layers;
use crate::memory::store::VectorModel;

/// The folder of the document store in the data folder.
pub const DIR_NAME: &str = "documents";
/// A set's description, in its folder.
pub const SET_FILE: &str = "set.json";
/// The passages' collection.
pub const CHUNKS: &str = "chunks";
/// Bits of a passage id that number the passages of one document.
const CHUNK_BITS: u32 = 20;

/// Which set a document is in.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Scope {
  Conversation { id: String },
  Project { key: String, name: String },
  Global,
}

impl Scope {
  pub fn protocol(&self) -> chook_protocol::DocumentScope {
    match self {
      Scope::Conversation { .. } => chook_protocol::DocumentScope::Conversation,
      Scope::Project { .. } => chook_protocol::DocumentScope::Project,
      Scope::Global => chook_protocol::DocumentScope::Global,
    }
  }

  /// `this conversation`, `project chook`, `global`.
  pub fn label(&self) -> String {
    match self {
      Scope::Conversation { .. } => "this conversation".to_string(),
      Scope::Project { name, .. } => format!("project {name}"),
      Scope::Global => "global".to_string(),
    }
  }

  /// The set's folder in the store `root`.
  pub fn dir(&self, root: &Path) -> PathBuf {
    match self {
      Scope::Conversation { id } => root.join("conversations").join(id),
      Scope::Project { key, name } => {
        root.join("projects").join(project_folder(name, key))
      }
      Scope::Global => root.join("global"),
    }
  }
}

/// `chook-3fa2c1b0d4e5f607`: the name made safe and a hash of the key.
fn project_folder(name: &str, key: &str) -> String {
  let mut slug: String = name
    .chars()
    .map(|c| {
      if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
        c.to_ascii_lowercase()
      } else {
        '-'
      }
    })
    .take(40)
    .collect();
  slug = slug.trim_matches('-').to_string();
  if slug.is_empty() {
    slug = "project".into();
  }
  format!("{slug}-{:016x}", crate::memory::store::text_hash(key))
}

/// A document as `set.json` keeps it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DocMeta {
  /// `d3fa2c1b0`: `d` and the key in hex.
  pub id: String,
  pub key: u32,
  pub name: String,
  pub format: Format,
  /// Bytes of the file as it was attached.
  pub size: u64,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub pages: Option<u32>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub lines: Option<u64>,
  pub chunks: u32,
  /// About how many tokens the whole text is.
  pub text_tokens: u64,
  #[serde(default)]
  pub headings: Vec<Heading>,
  /// What the model gets instead of the text.
  pub outline: String,
  /// SHA-256 of the text, so the same file is indexed once.
  pub sha256: String,
  /// When it was indexed (RFC 3339).
  pub added: String,
  /// The model whose vectors every passage has, if any.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub vectors: Option<String>,
  /// The web address of a page fetched with `web_fetch`.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub url: Option<String>,
}

impl DocMeta {
  /// The id of passage `n`.
  pub fn chunk_id(&self, n: u32) -> u64 {
    chunk_id(self.key, n)
  }
}

pub fn chunk_id(key: u32, n: u32) -> u64 {
  ((key as u64) << CHUNK_BITS) | n as u64
}

/// The document key and passage number of a passage id.
pub fn split_id(id: u64) -> (u32, u32) {
  (
    (id >> CHUNK_BITS) as u32,
    (id & ((1 << CHUNK_BITS) - 1)) as u32,
  )
}

/// Most passages one document may have.
pub const MAX_CHUNKS: u32 = 1 << CHUNK_BITS;

/// `set.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SetMeta {
  pub scope: Scope,
  #[serde(default)]
  pub documents: Vec<DocMeta>,
}

/// A passage as it comes back from the store.
#[derive(Debug, Clone, PartialEq)]
pub struct Stored {
  pub id: u64,
  pub text: String,
  pub heading: Vec<String>,
  pub pages: Option<(u32, u32)>,
  pub lines: Option<(u32, u32)>,
}

impl Stored {
  pub fn n(&self) -> u32 {
    split_id(self.id).1
  }
}

/// How long a process waits for another one to finish with a set.
pub const BUSY: Duration = layers::BUSY_TIMEOUT;

/// The collection of the vectors of `model`.
pub fn vector_collection(model: &VectorModel) -> String {
  layers::vector_collection(model)
}

fn chunks_schema() -> muninn::Schema {
  muninn::Schema::text(["text", "heading"])
    .analyzer(muninn::AnalyzerConfig::english())
    .filterable(FieldSpec::keyword("doc"))
    .filterable(FieldSpec::integer("n"))
}

fn vector_schema(model: &VectorModel) -> muninn::Schema {
  muninn::Schema::vector(muninn::VectorField::flat(
    model.dims,
    muninn::Metric::Cosine,
  ))
  .filterable(FieldSpec::keyword("doc"))
}

/// A set's database, open for one operation.
pub struct Open {
  pub dir: PathBuf,
  pub db: muninn::Database,
  pub chunks: muninn::Collection,
  pub meta: SetMeta,
  pub write: bool,
}

fn would_block(e: &muninn::Error) -> bool {
  matches!(e, muninn::Error::Io(io)
    if io.kind() == std::io::ErrorKind::WouldBlock)
}

/// Opens the set in `dir` (`None` when there is none), waiting up to
/// [`BUSY`] for another process to finish with it.
pub fn open(dir: &Path, write: bool) -> Result<Option<Open>> {
  let meta_path = dir.join(SET_FILE);
  if !meta_path.is_file() {
    return Ok(None);
  }
  let options = layers::options().lock_timeout(BUSY);
  let opened = if write {
    muninn::Database::open(dir, options)
  } else {
    muninn::Database::open_read_only(dir, options)
  };
  let db = match opened {
    Ok(db) => db,
    Err(e) if would_block(&e) => bail!(
      "the documents are busy: another chook process has {} open for \
       longer than {} s",
      dir.display(),
      BUSY.as_secs()
    ),
    Err(e) => {
      return Err(anyhow!(e))
        .with_context(|| format!("cannot open {}", dir.display()));
    }
  };
  // Read after the lock: whoever wrote it held the database.
  let meta = read_meta(dir)?;
  let chunks = db
    .collection(CHUNKS)
    .with_context(|| format!("{} has no passages", dir.display()))?;
  Ok(Some(Open {
    dir: dir.to_path_buf(),
    db,
    chunks,
    meta,
    write,
  }))
}

/// Opens the set of `scope` for writing, creating it first.
pub fn open_or_create(root: &Path, scope: &Scope) -> Result<Open> {
  let dir = scope.dir(root);
  if let Some(open) = open(&dir, true)? {
    return Ok(open);
  }
  let parent = dir.parent().context("a set needs a parent folder")?;
  layers::create_private_dir(root)?;
  layers::create_private_dir(parent)?;
  // Built aside and renamed, so a half-made set is never seen; another
  // process that made it first wins.
  let tmp = parent.join(format!(
    ".creating-{}-{}",
    dir.file_name().and_then(|n| n.to_str()).unwrap_or("set"),
    std::process::id()
  ));
  let _ = std::fs::remove_dir_all(&tmp);
  std::fs::create_dir_all(&tmp)
    .with_context(|| format!("cannot create {}", tmp.display()))?;
  layers::make_private(&tmp);
  {
    let db = muninn::Database::open(&tmp, layers::options())
      .with_context(|| format!("cannot create {}", tmp.display()))?;
    db.create_collection(CHUNKS, chunks_schema())?;
  }
  write_meta(
    &tmp,
    &SetMeta {
      scope: scope.clone(),
      documents: Vec::new(),
    },
  )?;
  if std::fs::rename(&tmp, &dir).is_err() {
    let _ = std::fs::remove_dir_all(&tmp);
  }
  open(&dir, true)?.with_context(|| format!("cannot open {}", dir.display()))
}

pub fn read_meta(dir: &Path) -> Result<SetMeta> {
  let path = dir.join(SET_FILE);
  let text = std::fs::read_to_string(&path)
    .with_context(|| format!("cannot read {}", path.display()))?;
  serde_json::from_str(&text)
    .with_context(|| format!("{} is damaged", path.display()))
}

fn write_meta(dir: &Path, meta: &SetMeta) -> Result<()> {
  let text = serde_json::to_string_pretty(meta)? + "\n";
  let tmp = dir.join(format!("{SET_FILE}.tmp"));
  std::fs::write(&tmp, text)
    .with_context(|| format!("cannot write {}", tmp.display()))?;
  std::fs::rename(&tmp, dir.join(SET_FILE))
    .with_context(|| format!("cannot write {}", dir.display()))
}

fn chunk_doc(doc: &DocMeta, c: &Chunk) -> Document {
  Document::new(doc.chunk_id(c.n))
    .text("text", c.text.clone())
    .text("heading", c.heading.join(" › "))
    .payload(json!({
      "doc": doc.id,
      "n": c.n,
      "heading": c.heading,
      "pages": c.pages.map(|(a, b)| [a, b]),
      "lines": c.lines.map(|(a, b)| [a, b]),
    }))
}

fn stored(d: Document) -> Option<Stored> {
  let Id::U64(id) = d.id else {
    return None;
  };
  let pair = |v: &serde_json::Value| -> Option<(u32, u32)> {
    let a = v.get(0)?.as_u64()? as u32;
    let b = v.get(1)?.as_u64()? as u32;
    Some((a, b))
  };
  let heading = d.payload["heading"]
    .as_array()
    .map(|a| {
      a.iter()
        .filter_map(|h| h.as_str().map(str::to_string))
        .collect()
    })
    .unwrap_or_default();
  Some(Stored {
    id,
    text: d.text.get("text").cloned().unwrap_or_default(),
    heading,
    pages: pair(&d.payload["pages"]),
    lines: pair(&d.payload["lines"]),
  })
}

impl Open {
  fn check_write(&self) -> Result<()> {
    if !self.write {
      bail!("{} is open read-only", self.dir.display());
    }
    Ok(())
  }

  /// Saves `set.json`.
  pub fn save_meta(&self) -> Result<()> {
    self.check_write()?;
    write_meta(&self.dir, &self.meta)
  }

  /// Adds a document with its passages (and vectors, when given).
  pub fn add(
    &mut self,
    doc: DocMeta,
    chunks: &[Chunk],
    vectors: Option<(&VectorModel, &[Vec<f32>])>,
  ) -> Result<()> {
    self.check_write()?;
    for batch in chunks.chunks(256) {
      let docs: Vec<Document> =
        batch.iter().map(|c| chunk_doc(&doc, c)).collect();
      self.chunks.upsert(&docs)?;
    }
    let mut doc = doc;
    if let Some((model, vs)) = vectors
      && vs.len() == chunks.len()
    {
      let ids: Vec<u64> = chunks.iter().map(|c| doc.chunk_id(c.n)).collect();
      self.put_vectors(model, &doc.id, &ids, vs)?;
      doc.vectors = Some(model.key.clone());
    }
    self.meta.documents.retain(|d| d.id != doc.id);
    self.meta.documents.push(doc);
    let _ = self.chunks.flush();
    self.save_meta()
  }

  /// Stores vectors of `model` for passages of document `doc`.
  pub fn put_vectors(
    &self,
    model: &VectorModel,
    doc: &str,
    ids: &[u64],
    vectors: &[Vec<f32>],
  ) -> Result<()> {
    self.check_write()?;
    let name = vector_collection(model);
    let c = match self.db.collection(&name) {
      Ok(c) => c,
      Err(_) => self.db.create_collection(&name, vector_schema(model))?,
    };
    let docs: Vec<Document> = ids
      .iter()
      .zip(vectors)
      .filter(|(_, v)| v.len() == model.dims)
      .map(|(id, v)| {
        Document::new(*id)
          .vector(v.clone())
          .payload(json!({"doc": doc}))
      })
      .collect();
    for batch in docs.chunks(256) {
      c.upsert(batch)?;
    }
    let _ = c.flush();
    Ok(())
  }

  /// Every passage of document `doc`, in order.
  pub fn passages(&self, doc: &DocMeta) -> Result<Vec<Stored>> {
    let filter = Filter::eq("doc", doc.id.as_str());
    let mut out: Vec<Stored> = Vec::new();
    for d in self.chunks.scan(Some(&filter))? {
      if let Some(s) = stored(d?) {
        out.push(s);
      }
    }
    out.sort_by_key(|s| s.id);
    Ok(out)
  }

  /// Passage `n` of document `doc`.
  pub fn passage(&self, doc: &DocMeta, n: u32) -> Result<Option<Stored>> {
    Ok(self.chunks.get(&Id::U64(doc.chunk_id(n)))?.and_then(stored))
  }

  /// Full-text hits (BM25) for `query`, best first, of the documents
  /// `docs` (every one when empty).
  pub fn search_text(
    &self,
    query: &str,
    docs: &[&str],
    limit: usize,
  ) -> Result<Vec<(u64, f64)>> {
    if query.trim().is_empty() {
      return Ok(Vec::new());
    }
    let mut q = Query::text(query)
      .fields(["text", "heading"])
      .boost("heading", 2.0)
      .k(limit);
    if let Some(f) = doc_filter(docs) {
      q = q.filter(f);
    }
    Ok(
      self
        .chunks
        .search(&q)?
        .into_iter()
        .filter_map(|h| match h.id {
          Id::U64(id) => Some((id, f64::from(h.score))),
          Id::Str(_) => None,
        })
        .collect(),
    )
  }

  /// The passages closest in meaning to `vector` (cosine similarity),
  /// best first, of the documents `docs` (every one when empty) whose
  /// vectors are of `model`.
  pub fn search_vectors(
    &self,
    model: &VectorModel,
    vector: &[f32],
    docs: &[&str],
    limit: usize,
  ) -> Result<Vec<(u64, f64)>> {
    if vector.len() != model.dims {
      return Ok(Vec::new());
    }
    let Ok(c) = self.db.collection(&vector_collection(model)) else {
      return Ok(Vec::new());
    };
    let mut q = Query::vector(vector.to_vec()).k(limit);
    if let Some(f) = doc_filter(docs) {
      q = q.filter(f);
    }
    Ok(
      c.search(&q)?
        .into_iter()
        .filter_map(|h| match h.id {
          Id::U64(id) => Some((id, f64::from(h.score))),
          Id::Str(_) => None,
        })
        .collect(),
    )
  }

  /// Deletes a document's passages and vectors and its entry.
  pub fn remove(&mut self, id: &str) -> Result<Option<DocMeta>> {
    self.check_write()?;
    let Some(pos) = self.meta.documents.iter().position(|d| d.id == id) else {
      return Ok(None);
    };
    let doc = self.meta.documents.remove(pos);
    let ids: Vec<Id> =
      (0..doc.chunks).map(|n| Id::U64(doc.chunk_id(n))).collect();
    for batch in ids.chunks(512) {
      self.chunks.delete(batch)?;
    }
    for name in self.db.list_collections()? {
      if name.starts_with("vec-")
        && let Ok(c) = self.db.collection(&name)
      {
        for batch in ids.chunks(512) {
          c.delete(batch)?;
        }
      }
    }
    self.save_meta()?;
    Ok(Some(doc))
  }

  /// Bytes the set takes on disk.
  pub fn bytes(&self) -> u64 {
    dir_bytes(&self.dir)
  }
}

fn doc_filter(docs: &[&str]) -> Option<Filter> {
  let mut it = docs.iter();
  let first = Filter::eq("doc", *it.next()?);
  Some(it.fold(first, |f, d| f | Filter::eq("doc", *d)))
}

/// Bytes of the files in `dir`, recursively.
pub fn dir_bytes(dir: &Path) -> u64 {
  let Ok(entries) = std::fs::read_dir(dir) else {
    return 0;
  };
  entries
    .flatten()
    .map(|e| match e.metadata() {
      Ok(m) if m.is_dir() => dir_bytes(&e.path()),
      Ok(m) => m.len(),
      Err(_) => 0,
    })
    .sum()
}

/// Moves document `id` from the set `from` to the set of `to` (passages,
/// vectors and entry), copying first, so a crash leaves it in both sets,
/// never in none. The sets are opened in the order of their folders.
pub fn move_doc(
  root: &Path,
  from: &Path,
  id: &str,
  to: &Scope,
) -> Result<DocMeta> {
  let to_dir = to.dir(root);
  if to_dir == from {
    bail!("the document is there already");
  }
  let mut source =
    open(from, true)?.with_context(|| format!("{} is gone", from.display()))?;
  let doc = source
    .meta
    .documents
    .iter()
    .find(|d| d.id == id)
    .cloned()
    .with_context(|| format!("there is no document {id}"))?;
  let passages = source.passages(&doc)?;
  let models: Vec<String> = source
    .db
    .list_collections()?
    .into_iter()
    .filter(|n| n.starts_with("vec-"))
    .collect();
  let mut vectors: Vec<(String, muninn::Schema, Vec<Document>)> = Vec::new();
  for name in &models {
    let c = source.db.collection(name)?;
    let mut docs = Vec::new();
    for d in c.scan(Some(&Filter::eq("doc", id)))? {
      docs.push(d?);
    }
    if !docs.is_empty() {
      vectors.push((name.clone(), c.schema().clone(), docs));
    }
  }
  {
    let mut target = open_or_create(root, to)?;
    let chunks: Vec<Document> = passages
      .iter()
      .map(|s| {
        let c = Chunk {
          n: s.n(),
          text: s.text.clone(),
          heading: s.heading.clone(),
          pages: s.pages,
          lines: s.lines,
        };
        chunk_doc(&doc, &c)
      })
      .collect();
    for batch in chunks.chunks(256) {
      target.chunks.upsert(batch)?;
    }
    for (name, schema, docs) in &vectors {
      let c = match target.db.collection(name) {
        Ok(c) => c,
        Err(_) => target.db.create_collection(name, schema.clone())?,
      };
      for batch in docs.chunks(256) {
        c.upsert(batch)?;
      }
      let _ = c.flush();
    }
    let _ = target.chunks.flush();
    target
      .meta
      .documents
      .retain(|d| d.id != doc.id && d.sha256 != doc.sha256);
    target.meta.documents.push(doc.clone());
    target.save_meta()?;
  }
  source.remove(id)?;
  let empty = source.meta.documents.is_empty();
  drop(source);
  if empty
    && matches!(
      read_meta(from).map(|m| m.scope),
      Ok(Scope::Conversation { .. })
    )
  {
    let _ = layers::remove(from);
  }
  Ok(doc)
}

/// Deletes the sets of conversations that are no longer saved (deleted
/// by hand, or never saved at all after a day). `saved(id)` says whether
/// a conversation exists.
pub fn sweep(root: &Path, saved: &dyn Fn(&str) -> bool) -> usize {
  let dir = root.join("conversations");
  let Ok(entries) = std::fs::read_dir(&dir) else {
    return 0;
  };
  let mut removed = 0;
  for e in entries.flatten() {
    let path = e.path();
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
      continue;
    };
    let stale = |p: &Path| {
      std::fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age > Duration::from_secs(86_400))
    };
    if name.starts_with(".creating-") || name.starts_with(".removing-") {
      if stale(&path) {
        let _ = std::fs::remove_dir_all(&path);
      }
      continue;
    }
    if !saved(name) && path.join(SET_FILE).is_file() {
      // Not while another process works with it.
      let Ok(Some(open)) = open_quick(&path) else {
        continue;
      };
      drop(open);
      if layers::remove(&path).is_ok() {
        removed += 1;
      }
    }
  }
  removed
}

/// [`open`] for writing without waiting.
fn open_quick(dir: &Path) -> Result<Option<muninn::Database>> {
  let options = layers::options().lock_timeout(Duration::from_millis(50));
  match muninn::Database::open(dir, options) {
    Ok(db) => Ok(Some(db)),
    Err(e) if would_block(&e) => Ok(None),
    Err(e) => Err(anyhow!(e)),
  }
}

/// A new document key: random, never 0, not used in `meta`.
pub fn new_key(taken: &dyn Fn(u32) -> bool) -> u32 {
  loop {
    let k = (crate::memory::muninn_store::random_id() & 0xffff_ffff) as u32;
    if k != 0 && !taken(k) {
      return k;
    }
  }
}

/// Waits a moment between tries.
pub fn pause() {
  std::thread::sleep(Duration::from_millis(5));
}

/// The deadline of a wait that starts now.
pub fn deadline() -> Instant {
  Instant::now() + BUSY
}
