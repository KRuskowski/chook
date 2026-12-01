//! The storage interface. [`super::Memory`] (validation, access checks,
//! ranking, the index, tools, export) talks to the databases only through
//! [`MemoryStore`], so a different backend can be swapped in without
//! touching that code. [`super::muninn_store::MuninnStore`] is the only
//! implementation: one muninn database per layer instance.
//!
//! The store is deliberately dumb: it does what it is told for the region
//! (layer) ids it is given. Visibility and write permissions are decided
//! above it; [`MemoryStore::restrict_writes`] is the one place where a
//! backend adds its own, independent enforcement.

use anyhow::Result;

use super::types::{Entity, Kind, RegionKind, Rel, Reminder};

pub type FactId = i64;
pub type RegionId = i64;

/// A stored region.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegionRow {
  /// 0 for a region that is not stored yet.
  pub id: RegionId,
  pub kind: RegionKind,
  /// Unique per kind (see [`super::project`]).
  pub key: String,
  /// For display: `chook`, `chook-fix-readme`.
  pub name: String,
  /// Project root or workspace folder, as last seen.
  pub path: Option<String>,
  /// A project's remote URL, as given.
  pub remote: Option<String>,
  pub created_at: i64,
}

/// A stored fact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactRow {
  /// 0 for a fact that is not stored yet.
  pub id: FactId,
  pub region: RegionId,
  pub kind: Kind,
  pub name: String,
  pub description: String,
  pub body: String,
  pub source: String,
  pub importance: u8,
  pub created_at: i64,
  pub updated_at: i64,
  pub last_used_at: Option<i64>,
  pub use_count: i64,
  pub superseded_by: Option<FactId>,
  /// For [`Kind::Reminder`]: its trigger and whether it is done.
  pub reminder: Option<Reminder>,
}

/// Where an edge or an `about` link came from: derived from the body
/// (`[[name]]`, file paths), so recomputed on every update, or made
/// explicitly (a tool call, an import).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Origin {
  Body,
  Explicit,
}

impl Origin {
  pub fn as_str(self) -> &'static str {
    match self {
      Origin::Body => "body",
      Origin::Explicit => "explicit",
    }
  }

  pub fn parse(text: &str) -> Origin {
    if text == "body" {
      Origin::Body
    } else {
      Origin::Explicit
    }
  }
}

/// An edge between two facts (never [`Rel::About`]; those are in
/// [`MemoryStore::about`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EdgeRow {
  pub src: FactId,
  pub dst: FactId,
  pub rel: Rel,
  pub origin: Origin,
  /// The reason of a `supersedes` edge.
  pub note: Option<String>,
  pub created_at: i64,
}

/// A fact found by [`MemoryStore::search`] (BM25) or
/// [`MemoryStore::search_vectors`] (cosine similarity); a higher score is
/// better.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SearchHit {
  pub id: FactId,
  pub score: f64,
}

/// The embedding model vectors are stored for: an identifier (the model
/// and its settings) and the vector length.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct VectorModel {
  pub key: String,
  pub dims: usize,
}

/// A fact whose vector is missing or stale: the text to embed and the
/// hash of that text, stored with the vector.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VectorTodo {
  pub id: FactId,
  pub text: String,
  pub hash: u64,
}

/// One search term; `prefix` also matches longer words that begin with
/// it, `suffix` longer words that end with it (the last part of a German
/// compound: `start` in `neustart`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Term {
  pub text: String,
  pub prefix: bool,
  pub suffix: bool,
}

/// A fact reached by walking edges from a start set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Neighbour {
  pub id: FactId,
  /// The fact it was reached from.
  pub via: FactId,
  pub rel: Rel,
  /// True when the edge points from `via` to `id`.
  pub outgoing: bool,
  pub depth: u32,
}

/// Counts for `stats`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoreStats {
  pub regions: Vec<(RegionKind, i64)>,
  pub facts: i64,
  pub superseded: i64,
  pub by_kind: Vec<(Kind, i64)>,
  pub edges: i64,
  pub dangling: i64,
  pub entities: i64,
  pub schema_version: i64,
  /// Bytes on disk: every layer's database.
  pub bytes: u64,
  /// Facts with a current vector of the store's model, when it has one.
  pub vectors: i64,
}

/// What [`super::Memory`] needs from a database. Methods that take region
/// ids only ever see facts in those regions.
pub trait MemoryStore: Send {
  fn is_read_only(&self) -> bool;

  /// Starts a read scope: until the matching [`MemoryStore::release`],
  /// reads see one state of the databases (a backend may keep them open
  /// meanwhile). Scopes nest; a write transaction is a scope too.
  fn hold(&self) -> Result<()> {
    Ok(())
  }
  fn release(&self) {}

  // Transactions: depth 0 starts a write transaction, deeper levels are
  // nested (savepoints). A rollback undoes only its own level.
  fn begin(&mut self, depth: usize) -> Result<()>;
  fn commit(&mut self, depth: usize) -> Result<()>;
  fn rollback(&mut self, depth: usize);

  /// Defence in depth below the API: after this, writing a fact outside
  /// `writable` (or an edge with neither end in it) must fail inside the
  /// backend itself. `None` lifts the restriction. A backend without such
  /// a mechanism may do nothing.
  fn restrict_writes(&mut self, writable: Option<&[RegionId]>) -> Result<()>;

  /// The regions (layers) this handle works with, so a backend can open
  /// them together at the start of every scope.
  fn attach(&mut self, _ids: &[RegionId]) -> Result<()> {
    Ok(())
  }

  // Regions.
  fn region(&self, id: RegionId) -> Result<Option<RegionRow>>;
  fn find_region(
    &self,
    kind: RegionKind,
    key: &str,
  ) -> Result<Option<RegionRow>>;
  /// A project region last seen at `path`, whatever its key.
  fn find_project_by_path(&self, path: &str) -> Result<Option<RegionRow>>;
  /// Inserts (`id == 0`) or updates a region; returns its id.
  fn put_region(&mut self, row: &RegionRow) -> Result<RegionId>;
  fn regions(&self) -> Result<Vec<RegionRow>>;
  /// Records that a workspace belongs to these projects (adds only).
  fn add_workspace_projects(
    &mut self,
    workspace: RegionId,
    projects: &[RegionId],
  ) -> Result<()>;
  fn workspace_projects(&self, workspace: RegionId) -> Result<Vec<RegionId>>;
  /// Deletes a region with all its facts; returns how many facts.
  fn delete_region(&mut self, id: RegionId) -> Result<usize>;

  // Facts.
  fn fact(&self, id: FactId) -> Result<Option<FactRow>>;
  fn find_fact(&self, region: RegionId, name: &str) -> Result<Option<FactRow>>;
  fn insert_fact(&mut self, row: &FactRow) -> Result<FactId>;
  /// Writes every field of the row (by id) except the usage counters.
  fn update_fact(&mut self, row: &FactRow) -> Result<()>;
  /// Deletes facts with their edges, `about` links and dangling links.
  fn delete_facts(&mut self, ids: &[FactId]) -> Result<usize>;
  fn facts_in(
    &self,
    regions: &[RegionId],
    include_superseded: bool,
  ) -> Result<Vec<FactRow>>;
  /// Marks facts as used now: `last_used_at`, `use_count + 1`.
  fn touch(&mut self, ids: &[FactId], now: i64) -> Result<()>;

  // Edges.
  /// Inserts or replaces the edge `(src, dst, rel)`.
  fn put_edge(&mut self, edge: &EdgeRow) -> Result<()>;
  fn delete_edge(&mut self, src: FactId, dst: FactId, rel: Rel)
  -> Result<bool>;
  /// Deletes the edges from `src` that came from `origin`.
  fn delete_edges_from(&mut self, src: FactId, origin: Origin) -> Result<()>;
  /// Every edge that starts or ends at one of `ids`.
  fn edges_touching(&self, ids: &[FactId]) -> Result<Vec<EdgeRow>>;
  /// Facts up to `depth` edges away from `ids`, in either direction; the
  /// shortest path wins.
  fn neighbours(&self, ids: &[FactId], depth: u32) -> Result<Vec<Neighbour>>;

  // Links in a body that point at no fact (yet).
  fn set_dangling(&mut self, src: FactId, targets: &[String]) -> Result<()>;
  fn add_dangling(&mut self, src: FactId, target: &str) -> Result<()>;
  fn dangling_from(&self, src: FactId) -> Result<Vec<String>>;
  fn dangling_to(&self, target: &str) -> Result<Vec<FactId>>;
  fn remove_dangling(&mut self, src: FactId, target: &str) -> Result<()>;

  // Entities (`about` links).
  /// Replaces the fact's `about` links of `origin` with `entities`.
  fn set_about(
    &mut self,
    fact: FactId,
    entities: &[Entity],
    origin: Origin,
  ) -> Result<()>;
  fn add_about(
    &mut self,
    fact: FactId,
    entity: &Entity,
    origin: Origin,
  ) -> Result<()>;
  fn about(&self, fact: FactId) -> Result<Vec<(Entity, Origin)>>;
  /// What each of `facts` is about, in one read (a list of thousands).
  fn about_many(
    &self,
    facts: &[FactId],
  ) -> Result<std::collections::HashMap<FactId, Vec<Entity>>> {
    let mut out = std::collections::HashMap::new();
    for id in facts {
      let about = self.about(*id)?.into_iter().map(|(e, _)| e).collect();
      out.insert(*id, about);
    }
    Ok(out)
  }
  /// Facts about a file whose key is `path`, ends with `/path`, or is a
  /// suffix of `path` at a `/` boundary.
  fn facts_about_file(&self, path: &str) -> Result<Vec<(FactId, Entity)>>;
  /// Facts about non-file entities with exactly one of these keys.
  fn facts_about_keys(&self, keys: &[String]) -> Result<Vec<(FactId, Entity)>>;

  /// Full-text search over name, description and body, best first.
  fn search(
    &self,
    terms: &[Term],
    regions: &[RegionId],
    include_superseded: bool,
    limit: usize,
  ) -> Result<Vec<SearchHit>>;

  fn stats(&self) -> Result<StoreStats>;

  /// The folder of a region's database, for backends that keep one.
  fn layer_dir(&self, _id: RegionId) -> Option<std::path::PathBuf> {
    None
  }

  // Vectors (embeddings), derived from the facts' text.
  /// The model vectors are stored and searched for; `None`: none.
  fn vector_model(&self) -> Option<VectorModel> {
    None
  }
  /// Stores and searches vectors of `model` from now on.
  fn set_vector_model(&mut self, _model: Option<VectorModel>) {}
  /// The `limit` facts of `regions` most similar to `query` (a vector of
  /// [`MemoryStore::vector_model`]), with their cosine similarity, best
  /// first. Facts without a current vector are not found.
  fn search_vectors(
    &self,
    _query: &[f32],
    _regions: &[RegionId],
    _include_superseded: bool,
    _limit: usize,
  ) -> Result<Vec<SearchHit>> {
    Ok(Vec::new())
  }
  /// For one region: how many current facts have a vector of the
  /// store's model made from their present text, and how many lack one.
  fn vector_state(&self, region: RegionId) -> Result<(usize, usize)> {
    Ok((0, self.facts_in(&[region], false)?.len()))
  }
  /// Facts of `regions` this handle may write whose vector is missing or
  /// was made from other text, at most `limit`.
  fn missing_vectors(
    &self,
    _regions: &[RegionId],
    _limit: usize,
  ) -> Result<Vec<VectorTodo>> {
    Ok(Vec::new())
  }
  /// Stores vectors (`id`, hash of the embedded text, vector); a vector
  /// whose fact changed meanwhile (other hash) or is gone is dropped.
  fn put_vectors(
    &mut self,
    _vectors: &[(FactId, u64, Vec<f32>)],
  ) -> Result<usize> {
    Ok(0)
  }
}

/// The text a fact's vector is made from: its name as words, the
/// description and the body.
pub fn vector_text(f: &FactRow) -> String {
  let mut text = format!("{}: {}", f.name.replace('-', " "), f.description);
  if !f.body.is_empty() {
    text.push('\n');
    text.push_str(&f.body);
  }
  text
}

/// FNV-1a of `text`: identifies the text a vector was made from.
pub fn text_hash(text: &str) -> u64 {
  let mut h: u64 = 0xcbf2_9ce4_8422_2325;
  for b in text.bytes() {
    h ^= u64::from(b);
    h = h.wrapping_mul(0x0100_0000_01b3);
  }
  h
}
