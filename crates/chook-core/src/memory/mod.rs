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
//! # Integration (not wired yet)
//!
//! ```ignore
//! use crate::memory::{self, Context, Memory, MemoryAccess, ProjectRef};
//!
//! // 1. Session start, BEFORE the Landlock restriction (the config folder
//! //    with the user's CHOOK.md is unreadable afterwards):
//! let files = memory::instructions::collect(&root, &cwd);
//! let instructions = memory::instructions::render(&files, &root);
//! let ctx = Context::project(ProjectRef::detect(&root))
//!   .with_session(&session_id);
//! let mem = Memory::open(&memory::dir(&data_dir), &ctx,
//!   MemoryAccess::main(), "main")?;          // Mutex<Memory> in the session
//!
//! // 2. System prompt: user instructions, repository instructions (marked
//! //    untrusted by render), then the memory guidance and index. The
//! //    budget is in characters; ~8000 is a good default.
//! system.push_str(&instructions);
//! system.push_str(&memory::tools::startup_context(&mem, 8_000));
//!
//! // 3. Every request offers the tools (read-only handles get no write
//! //    tools, helpers get `remember` limited to their workspace):
//! tools.extend(mem.tool_definitions());
//!
//! // 4. Dispatch: memory tools never touch project files, so they need
//! //    no file approval; `is_write_tool` tells the permission layer which
//! //    calls change the memory (e.g. a `memory` class in plan mode).
//! if let Some(result) = memory::tools::call(&mut mem, &call.name,
//!   &call.arguments) {
//!   messages.push(tool_message(call.id, result));
//! }
//!
//! // 5. Session end: drop session notes.
//! mem.end_session()?;
//! ```
//!
//! **Helpers.** The supervisor passes the main memory folder to the
//! helper (env [`DIR_ENV`]) and adds that folder to the helper's Landlock
//! read-write paths (`Rules::with_extra(&[], &[memory::dir(&data_dir)])`;
//! WAL needs to create `memory.db-wal` and `-shm` there, so the folder,
//! not just the file). The helper opens:
//!
//! ```ignore
//! let ws = WorkspaceRef::new(&meta.name, &workspace_dir,
//!   vec![ProjectRef::detect(&main_root)]);
//! let mem = Memory::open(&memory::dir(&data_dir), &Context::workspace(ws),
//!   MemoryAccess::helper(), &meta.name)?;
//! ```
//!
//! After a merge the main session offers to keep the workspace's notes:
//! `mem.workspace_facts(&ws)` lists them, `mem.promote(&ws, &names,
//! PromoteTo::Project(None))` moves the chosen ones (ids and links kept;
//! name clashes are reported). `/drop NAME` calls
//! `mem.drop_workspace(&ws)`, which returns how many facts went.
//!
//! **`/memory` in the chat** can be built from [`Memory::list`],
//! [`Memory::details`], [`Memory::stats`], [`Memory::forget`],
//! [`Memory::recall`] and [`export::export`]. **`--memory`** on the
//! command line is `memory_cli::run` in the chook binary (hidden for
//! now: `export DIR`, `import DIR`, `stats`), which uses
//! [`Memory::open_admin`], a handle that sees every region.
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

// Not wired into the chat yet.
#![allow(dead_code, unused_imports)]

pub mod engine;
pub mod export;
pub mod instructions;
pub mod project;
pub mod recall;
pub mod secrets;
pub mod sqlite;
pub mod store;
pub mod tools;
pub mod types;

#[cfg(test)]
mod tests;

pub use engine::{
  DB_FILE, DIR_ENV, DIR_NAME, Fact, FactDetails, Memory, PromoteReport,
  PromoteTo, RememberInput, Remembered, Stats, dir,
};
pub use recall::{Recalled, Via};
pub use store::MemoryStore;
pub use types::{
  Context, Entity, EntityKind, Kind, MemoryAccess, ProjectRef, RegionKind,
  RegionSet, Rel, WorkspaceRef,
};
