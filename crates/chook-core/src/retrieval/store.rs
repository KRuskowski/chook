//! Passages in a muninn database: a collection of their text and one
//! collection of vectors per embedding model.
//!
//! A passage has a 64-bit id, the same in the text collection and in
//! every vector collection; its text fields are searched with BM25, its
//! payload says where it comes from (each feature its own fields). What
//! the collections are called and how they are made is the feature's
//! [`Layout`], kept as it was when the feature came, so stores written
//! by earlier versions open as they are:
//!
//! | | text | text fields | vectors |
//! |---|---|---|---|
//! | documents | `chunks` | `text`, `heading` (weighs 2) | `vec-<hash of model>` |
//! | archive | `passages` | `body` | `v_<model>` |
//! | history | `passages` | `body` | `v_<model>` |

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use anyhow::Result;
use muninn::{Document, Filter, Id, Query};
use serde_json::Value;

use crate::memory::store::VectorModel;

/// How a feature keeps its passages; see the module docs.
#[derive(Debug)]
pub struct Layout {
  /// The collection of the passages' text.
  pub text: &'static str,
  /// Its schema, for a new store.
  pub schema: fn() -> muninn::Schema,
  /// The text fields search looks at, with their weight when it is not 1.
  pub fields: &'static [(&'static str, Option<f32>)],
  /// The collection of the vectors of a model.
  pub vectors: fn(&VectorModel) -> String,
  /// Its schema.
  pub vector_schema: fn(&VectorModel) -> muninn::Schema,
  /// What the names of vector collections start with.
  pub vector_prefix: &'static str,
}

/// Whether opening failed because another process has the database.
pub fn would_block(e: &muninn::Error) -> bool {
  matches!(e, muninn::Error::Io(io)
    if io.kind() == std::io::ErrorKind::WouldBlock)
}

/// Opens the database in `dir` for writing (one process at a time) or
/// reading (any number), waiting up to `wait` for another process.
pub fn open_database(
  dir: &Path,
  write: bool,
  wait: Duration,
) -> std::result::Result<muninn::Database, muninn::Error> {
  let options = crate::memory::layers::options().lock_timeout(wait);
  if write {
    muninn::Database::open(dir, options)
  } else {
    muninn::Database::open_read_only(dir, options)
  }
}

/// Passages in an open database.
pub struct Store {
  db: muninn::Database,
  text: muninn::Collection,
  layout: &'static Layout,
}

/// Text hits or vector hits: a passage id and its score, best first.
pub type Hits = Vec<(u64, f64)>;

fn hits(found: Vec<muninn::SearchHit>) -> Hits {
  found
    .into_iter()
    .filter_map(|h| match h.id {
      Id::U64(id) => Some((id, f64::from(h.score))),
      Id::Str(_) => None,
    })
    .collect()
}

impl Store {
  /// The passages of `db` as `layout` keeps them; the text collection is
  /// made when it is missing and `create` (an error otherwise).
  pub fn new(
    db: muninn::Database,
    layout: &'static Layout,
    create: bool,
  ) -> Result<Store> {
    let text = match db.collection(layout.text) {
      Ok(c) => c,
      Err(muninn::Error::NotFound(_)) if create => {
        db.create_collection(layout.text, (layout.schema)())?
      }
      Err(e) => return Err(e.into()),
    };
    Ok(Store { db, text, layout })
  }

  pub fn db(&self) -> &muninn::Database {
    &self.db
  }

  /// The collection of the passages' text.
  pub fn text(&self) -> &muninn::Collection {
    &self.text
  }

  pub fn layout(&self) -> &'static Layout {
    self.layout
  }

  /// How many passages there are.
  pub fn len(&self) -> usize {
    self.text.stats().map(|s| s.live_docs as usize).unwrap_or(0)
  }

  pub fn is_empty(&self) -> bool {
    self.len() == 0
  }

  pub fn get(&self, id: u64) -> Result<Option<Document>> {
    Ok(self.text.get(&Id::U64(id))?)
  }

  /// Every passage (matching `filter`).
  pub fn scan(&self, filter: Option<&Filter>) -> Result<Vec<Document>> {
    let mut out = Vec::new();
    for d in self.text.scan(filter)? {
      out.push(d?);
    }
    Ok(out)
  }

  /// Writes passages in batches.
  pub fn upsert(&self, docs: &[Document]) -> Result<()> {
    for batch in docs.chunks(256) {
      self.text.upsert(batch)?;
    }
    Ok(())
  }

  /// Writes `docs` and deletes `deletes` in one go (the text only; see
  /// [`Store::delete`] for the vectors).
  pub fn write(&self, docs: &[Document], deletes: &[Id]) -> Result<()> {
    self.text.write(docs, deletes)?;
    Ok(())
  }

  pub fn flush(&self) -> Result<()> {
    self.text.flush()?;
    Ok(())
  }

  /// The names of the vector collections, of any model.
  pub fn vector_collections(&self) -> Result<Vec<String>> {
    Ok(
      self
        .db
        .list_collections()?
        .into_iter()
        .filter(|n| n.starts_with(self.layout.vector_prefix))
        .collect(),
    )
  }

  /// Deletes passages with their vectors of every model.
  pub fn delete(&self, ids: &[Id]) -> Result<()> {
    for batch in ids.chunks(512) {
      self.text.delete(batch)?;
    }
    for name in self.vector_collections()? {
      if let Ok(c) = self.db.collection(&name) {
        for batch in ids.chunks(512) {
          c.delete(batch)?;
        }
      }
    }
    Ok(())
  }

  /// The vector collection of `model`; made first when `create`.
  pub fn vectors(
    &self,
    model: &VectorModel,
    create: bool,
  ) -> Result<Option<muninn::Collection>> {
    let name = (self.layout.vectors)(model);
    match self.db.collection(&name) {
      Ok(c) => Ok(Some(c)),
      Err(muninn::Error::NotFound(_)) if create => Ok(Some(
        self
          .db
          .create_collection(&name, (self.layout.vector_schema)(model))?,
      )),
      Err(muninn::Error::NotFound(_)) => Ok(None),
      Err(e) => Err(e.into()),
    }
  }

  /// Stores vectors of `model`: an id, the vector and a payload each
  /// (a vector of other dimensions is left out), and flushes them.
  pub fn put_vectors(
    &self,
    model: &VectorModel,
    items: Vec<(u64, Vec<f32>, Option<Value>)>,
  ) -> Result<()> {
    self.write_vectors(model, items)?;
    let _ = self.flush_vectors(model);
    Ok(())
  }

  /// [`Store::put_vectors`] without flushing (several batches go to disk
  /// together with [`Store::flush_vectors`]: muninn compares vectors of
  /// one segment and of several in a slightly different order, so this
  /// keeps the similarities exactly as an archive always had them).
  pub fn write_vectors(
    &self,
    model: &VectorModel,
    items: Vec<(u64, Vec<f32>, Option<Value>)>,
  ) -> Result<()> {
    let Some(c) = self.vectors(model, true)? else {
      return Ok(());
    };
    let docs: Vec<Document> = items
      .into_iter()
      .filter(|(_, v, _)| v.len() == model.dims)
      .map(|(id, v, payload)| {
        let d = Document::new(id).vector(v);
        match payload {
          Some(p) => d.payload(p),
          None => d,
        }
      })
      .collect();
    for batch in docs.chunks(256) {
      c.upsert(batch)?;
    }
    Ok(())
  }

  /// Flushes the vectors of `model`.
  pub fn flush_vectors(&self, model: &VectorModel) -> Result<()> {
    if let Some(c) = self.vectors(model, false)? {
      c.flush()?;
    }
    Ok(())
  }

  /// The passages that have a vector of `model`.
  pub fn vector_ids(&self, model: &VectorModel) -> Result<HashSet<u64>> {
    let mut have = HashSet::new();
    if let Some(c) = self.vectors(model, false)? {
      for doc in c.scan(None)? {
        if let Id::U64(id) = doc?.id {
          have.insert(id);
        }
      }
    }
    Ok(have)
  }

  /// The passages not in `have` (those with a vector), for giving them
  /// one.
  pub fn missing_vectors(&self, have: &HashSet<u64>) -> Result<Vec<Document>> {
    let mut out = Vec::new();
    for doc in self.text.scan(None)? {
      let doc = doc?;
      if let Id::U64(id) = doc.id
        && !have.contains(&id)
      {
        out.push(doc);
      }
    }
    Ok(out)
  }

  /// BM25 hits for `query` over the layout's fields, best first, at most
  /// `k`, of the passages that match `filter`.
  pub fn search_text(
    &self,
    query: &str,
    filter: Option<Filter>,
    k: usize,
  ) -> Result<Hits> {
    if query.trim().is_empty() {
      return Ok(Vec::new());
    }
    let mut q =
      Query::text(query).fields(self.layout.fields.iter().map(|(f, _)| *f));
    for (field, weight) in self.layout.fields {
      if let Some(w) = weight {
        q = q.boost(*field, *w);
      }
    }
    q = q.k(k);
    if let Some(f) = filter {
      q = q.filter(f);
    }
    Ok(hits(self.text.search(&q)?))
  }

  /// The passages closest in meaning to `vector` (cosine similarity),
  /// best first, at most `k`, of those with a vector of `model` that
  /// match `filter`.
  pub fn search_vectors(
    &self,
    model: &VectorModel,
    vector: &[f32],
    filter: Option<Filter>,
    k: usize,
  ) -> Result<Hits> {
    if vector.len() != model.dims {
      return Ok(Vec::new());
    }
    let Some(c) = self.vectors(model, false)? else {
      return Ok(Vec::new());
    };
    let mut q = Query::vector(vector.to_vec()).k(k);
    if let Some(f) = filter {
      q = q.filter(f);
    }
    Ok(hits(c.search(&q)?))
  }

  /// How many passages have `word` (as search sees it) in the first of
  /// the layout's fields.
  pub fn document_frequency(&self, word: &str) -> usize {
    let field = self.layout.fields[0].0;
    self
      .text
      .search(&Query::text(word).fields([field]).k(self.len().max(1)))
      .map(|hits| hits.len())
      .unwrap_or(0)
  }
}
