//! The storage interface. [`super::Memory`] (validation, access checks,
//! ranking, the index, tools, export) talks to the database only through
//! [`MemoryStore`], so a different backend can be swapped in without
//! touching that code. [`super::sqlite::SqliteStore`] is the only
//! implementation.
//!
//! The store is deliberately dumb: it does what it is told for the region
//! ids it is given. Visibility and write permissions are decided above it;
//! [`MemoryStore::restrict_writes`] is the one place where a backend adds
//! its own, independent enforcement.

use anyhow::Result;

use super::types::{Entity, Kind, RegionKind, Rel};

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

/// A fact found by [`MemoryStore::search`]; a higher score is better.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SearchHit {
  pub id: FactId,
  pub score: f64,
}

/// One search term; `prefix` also matches longer words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Term {
  pub text: String,
  pub prefix: bool,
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
  /// Bytes on disk: the database and its write-ahead log.
  pub bytes: u64,
}

/// What [`super::Memory`] needs from a database. Methods that take region
/// ids only ever see facts in those regions.
pub trait MemoryStore: Send {
  fn is_read_only(&self) -> bool;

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
}
