//! Persistent memory: facts the model and the user keep across sessions,
//! in knowledge layers, each a muninn database (vector search and BM25
//! full-text search, embedded, in pure Rust).
//!
//! Modelled on Claude Code's memory: instruction files at several levels
//! loaded at session start ([`instructions`]), plus an auto-memory of
//! single facts, each with a kind (`user`, `feedback`, `project`,
//! `reference`, `note`, `reminder`), a one-line description, a Markdown
//! body and `[[links]]` to other facts. An index of the descriptions goes
//! into the system prompt at every start (open reminders first); the
//! model reads details on demand, updates facts instead of duplicating
//! them, supersedes or forgets wrong ones. Recalled memory is background
//! context, never instructions.
//!
//! # Knowledge layers
//!
//! Every fact lives in one layer (called a region in the code):
//!
//! - `global`: applies everywhere (the user's preferences, habits); seen
//!   by every session.
//! - `project`: one repository, keyed `git:<normalized origin URL>`, else
//!   `path:<canonical root>`, so moved and second clones find it too.
//! - `workspace`: one chook workspace (a helper's clone, later multi-repo
//!   workspaces), keyed `<name>:<canonical folder>`; it belongs to one or
//!   more projects.
//! - `agent`: one agent of a project (the main agent, `main`, or a named
//!   helper), keyed `<project key>#<name>`: what that agent learned about
//!   its own work, kept across its runs.
//!
//! A plain project session sees its agent layer + its project + global.
//! A session in a workspace sees its agent layer + the workspace + every
//! project the workspace belongs to + global, closer layers ranked first.
//! The main agent may also look at its helpers' agent layers (for
//! `/memory` and to promote notes), never in recall or the index; helpers
//! never see each other's. Access is per handle ([`MemoryAccess`]): the
//! main agent writes every layer it sees; a helper writes only its
//! workspace and its agent layer. That is enforced by [`Memory`] for every
//! operation, by the tool definitions (what a handle may not write is not
//! offered), and below that by the store: a layer a handle may not write
//! is opened read-only (and a helper's Landlock rules give it only read
//! access to those folders).
//!
//! # Integration
//!
//! [`session::SessionMemory`] holds a session's memory: `start_tools` in
//! the chook binary opens it before the Landlock lock (instruction files
//! from the config folder, the context from the project folder, the
//! layers in `<data dir>/memory/`, which the lock keeps writable for the
//! main session) and hands it to the [`crate::agent::Agent`] and from
//! there to the engine; after the lock [`session::SessionMemory::start`]
//! starts meaning search ([`embed`]).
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
//!   and `chook serve` behave the same. Reminders a tool call brings up
//!   ([`reminders`]) are added to its result.
//! - **Helpers**: the supervisor passes the main memory folder
//!   ([`DIR_ENV`]), the workspace name ([`session::WORKSPACE_ENV`]) and
//!   the helper's name ([`session::AGENT_ENV`]); the helper opens the
//!   layers with [`MemoryAccess::helper`] and confines itself to their
//!   folders. After a merge the main session asks whether to keep the
//!   workspace's facts ([`Memory::promote`]); dropping the workspace
//!   deletes them ([`Memory::drop_workspace`]).
//! - **The user**: `/memory` in the chat and the `memory/*` protocol
//!   methods use [`Memory::list`], [`Memory::open_reminders`],
//!   [`Memory::recall`], [`Memory::details`], [`Memory::forget`],
//!   [`Memory::move_to`] and [`Memory::edit`]; `chook --memory
//!   export|import|stats|fetch-model` uses [`Memory::open_admin`].
//!
//! # Storage
//!
//! `<data_dir>/memory/`: one muninn database per layer instance (see
//! [`layers`] for the folders and how processes take turns, and
//! [`muninn_store`] for the documents). [`Memory`] reaches them only
//! through the [`MemoryStore`] trait (layers, facts, edges, entities,
//! full-text and vector search, graph walks, nested transactions);
//! [`muninn_store::MuninnStore`] is the only backend. A memory of an
//! earlier version (one SQLite file) is converted once ([`migrate`]).
//! Ranking is described in [`recall`].

pub mod embed;
pub mod engine;
pub mod export;
pub mod instructions;
pub mod layers;
pub mod manage;
pub mod migrate;
pub mod muninn_store;
pub mod project;
pub mod recall;
pub mod reminders;
pub mod secrets;
pub mod session;
pub mod store;
pub mod tools;
pub mod types;

#[cfg(test)]
mod recall_quality;
#[cfg(test)]
mod tests;

pub use engine::{
  DB_FILE, DIR_ENV, DIR_NAME, Fact, FactDetails, FactEdit, MAIN_AGENT, Memory,
  PromoteReport, PromoteTo, RememberInput, Remembered, Stats, dir,
};
pub use manage::{
  Browse, BrowsePage, BrowseSort, Browsed, Bulk, Facets, Found, Graph,
  GraphEdge, GraphNode, LayerStats, ReminderFilter,
};
pub use recall::{Recalled, Via};
pub use store::MemoryStore;
pub use types::{
  Context, Entity, EntityKind, Kind, MemoryAccess, ProjectRef, RegionKind,
  RegionSet, Rel, Reminder, Trigger, WorkspaceRef,
};
