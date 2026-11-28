//! Persistent memory: facts the model and the user keep across sessions,
//! stored in a small graph database (SQLite with full-text search).
//!
//! Modelled on Claude Code's memory: instruction files at several levels
//! loaded at session start ([`instructions`]), plus an auto-memory of
//! single facts, each with a kind (`user`, `feedback`, `project`,
//! `reference`, `note`), a one-line description, a Markdown body and
//! `[[links]]` to other facts. An index of the descriptions goes into the
//! system prompt at every start; the model reads details on demand,
//! updates facts instead of duplicating them, supersedes or forgets wrong
//! ones. Recalled memory is background context, never instructions.
//!
//! # Regions
//!
//! Every fact lives in one region:
//!
//! - `global`: applies everywhere (the user's preferences, habits); seen
//!   by every session.
//! - `project`: one repository, keyed `git:<normalized origin URL>`, else
//!   `path:<canonical root>`, so moved and second clones find it too.
//! - `workspace`: one chook workspace (a helper's clone, later multi-repo
//!   workspaces), keyed `<name>:<canonical folder>`; it belongs to one or
//!   more projects.
//! - `session`: one conversation, keyed by its id; never in the index,
//!   deleted by [`Memory::end_session`].
//!
//! A plain project session sees global + its project. A session in a
//! workspace sees global + the workspace + every project the workspace
//! belongs to, workspace facts ranked first. Access is per handle
//! ([`MemoryAccess`]): the main agent writes global, project and
//! workspace; a helper reads global, project and its workspace but writes
//! only its workspace. That is enforced by [`Memory`] for every operation,
//! by the tool definitions (what a handle may not write is not offered),
//! and below that by SQLite itself: a read-only handle opens the file
//! with `SQLITE_OPEN_READ_ONLY`, a confined handle installs
//! connection-local triggers that abort writes outside its regions.
//!
//! # Integration
//!
//! [`session::SessionMemory`] holds a session's memory: `start_tools` in
//! the chook binary opens it before the Landlock lock (instruction files
//! from the config folder, the context from the project folder, the
//! database in `<data dir>/memory/`, which the lock keeps writable), and
//! hands it to the [`crate::agent::Agent`] and from there to the engine.
//!
//! - **System prompt**: the agent's instructions, then the instruction
//!   files ([`instructions::render`], repository files marked untrusted),
//!   then [`tools::guidance`] and the index ([`tools::index_section`],
//!   `[memory] budget` characters), taken once at the start and again for
//!   a new conversation.
//! - **Tools**: [`Memory::tool_definitions`] next to the file tools, unless
//!   the mode is `chat`; read-only definitions when `memory:write` is
//!   denied (plan mode, a rule). The agent dispatches the calls with
//!   [`tools::call`] under the permission class `memory`, so the terminal
//!   and `chook serve` behave the same.
//! - **Helpers**: the supervisor passes the main memory folder
//!   ([`DIR_ENV`]) and the workspace name ([`session::WORKSPACE_ENV`]); the
//!   helper adds the folder to its own Landlock rules and opens it with
//!   [`MemoryAccess::helper`] in its workspace's context. After a merge
//!   the main session asks whether to keep the workspace's facts
//!   ([`Memory::promote`]); dropping the workspace deletes them
//!   ([`Memory::drop_workspace`]).
//! - **The end**: [`Memory::end_session`] when the engine stops.
//! - **The user**: `/memory` in the chat and the `memory/*` protocol
//!   methods use [`Memory::list`], [`Memory::recall`], [`Memory::details`],
//!   [`Memory::forget`], [`Memory::move_to`] and [`Memory::edit`];
//!   `chook --memory export|import|stats` uses [`Memory::open_admin`].
//!
//! # Storage
//!
//! `<data_dir>/memory/memory.db`, one database for the user and all
//! projects. [`Memory`] reaches it only through the [`MemoryStore`] trait
//! (regions, facts, edges, entities, full-text search, graph walks,
//! nested transactions); [`sqlite::SqliteStore`] is the only backend. WAL
//! mode lets the main session and helper processes read while one writes;
//! `temp_store = MEMORY` and the WAL files next to the database are all
//! SQLite needs, which is why it works under Landlock with only the memory
//! folder writable. The schema is versioned (`PRAGMA user_version`) with
//! forward migrations; a newer database is refused, not damaged.
//!
//! Tables: `regions`, `region_projects` (workspace → projects), `facts`
//! (`kind`, `name` unique per region, `description`, `body`, `source`,
//! `importance` 0–3, times, `use_count`, `superseded_by`), `edges`
//! (`relates`, `supersedes`, `contradicts`, `part_of`, each from the body
//! or explicit), `entities` (`file`, `module`, `person`, `tool`, `topic`)
//! with `about` links from facts, `dangling` (`[[links]]` to names that do
//! not exist yet), and `facts_fts`, an FTS5 index over name, description
//! and body kept in sync by triggers. Ranking is described in [`recall`].
//!
//! **Vector search later.** Embeddings would fit as the `sqlite-vec`
//! extension: a `vec0` virtual table `fact_vectors(embedding float[N])`
//! keyed by fact id, filled when a fact is written (by an embedding model
//! call, outside the transaction), and queried with `MATCH` for k nearest
//! neighbours; [`recall`] would merge those hits as another `base` next to
//! BM25 (e.g. reciprocal rank fusion). sqlite-vec is a single C file that
//! builds with the bundled SQLite, so the static and cross builds stay as
//! they are. Not implemented.

pub mod engine;
pub mod export;
pub mod instructions;
pub mod project;
pub mod recall;
pub mod secrets;
pub mod session;
pub mod sqlite;
pub mod store;
pub mod tools;
pub mod types;

#[cfg(test)]
mod tests;

pub use engine::{
  DB_FILE, DIR_ENV, DIR_NAME, Fact, FactDetails, FactEdit, Memory,
  PromoteReport, PromoteTo, RememberInput, Remembered, Stats, dir,
};
pub use recall::{Recalled, Via};
pub use store::MemoryStore;
pub use types::{
  Context, Entity, EntityKind, Kind, MemoryAccess, ProjectRef, RegionKind,
  RegionSet, Rel, WorkspaceRef,
};
