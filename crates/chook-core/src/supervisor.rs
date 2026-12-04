//! The supervisor: a second chook process that does what the locked
//! session may not: run git and start helper agents, start the user's
//! editor, and write the user's config and key store.
//!
//! With file tools, Landlock forbids executing anything and writing
//! outside the project (see [`crate::lockdown`]). So before the lock goes
//! on, `main` starts the same binary as `chook __supervisor` with piped
//! stdin and stdout, and keeps the pipes. The supervisor is not locked,
//! which is why it accepts only a small fixed set of requests, one JSON
//! object per line:
//!
//! ```text
//! {"op":"create_workspace","task":"...","name_hint":"...","short_name":"...",
//!  "repos":["api","web"],"session":"..."}
//! {"op":"start_agent","workspace":"...","task":"...","model":"..."}
//! {"op":"resume","workspace":"...","text":"...","model":null,
//!  "short_name":null}
//! {"op":"helper_message","workspace":"...","text":"..."}
//! {"op":"helper_reply","workspace":"...","id":3,"text":"..."}
//! {"op":"helper_notice","workspace":"...","text":"..."}
//! {"op":"cancel_helper","workspace":"..."}
//! {"op":"status","workspace":null}
//! {"op":"inspect","workspace":null,"files":false}
//! {"op":"diff","workspace":"..."}
//! {"op":"merge","workspace":"..."}
//! {"op":"delete","workspace":"..."}
//! {"op":"prune"}
//! {"op":"shell","workspace":"..."}
//! {"op":"run_editor","text":"..."}
//! {"op":"screenshot","area":true}
//! {"op":"read_file","path":"/home/me/Downloads/plot.png"}
//! {"op":"save_login","provider":"...","url":null,"model":null,
//!  "key":"...","make_default":false}
//! {"op":"use_provider","provider":"...","model":null}
//! {"op":"add_rule","class":"edit","glob":"src/main.rs","policy":"allow"}
//! {"op":"add_network_command","glob":"git clone*"}
//! {"op":"set_default_mode","mode":"yolo"}
//! {"op":"read_instructions"}
//! {"op":"write_instructions","text":"...","revision":"..."}
//! {"op":"check_update","stage":true}
//! {"op":"web_fetch","url":"https://docs.rs/","etag":null,
//!  "last_modified":null}
//! {"op":"web_search","query":"...","limit":5}
//! {"op":"shutdown"}
//! ```
//!
//! and answers each with one [`Reply`] line, in order. The very first line
//! from the parent is the [`Setup`]; the supervisor answers it with
//! [`Reply::Ready`] or an error and then exits. The setup is sent before
//! the parent locks itself, so what it says (the project, whether helpers
//! exist, which programs may be started) is the unlocked chook's word.
//!
//! The supervisor never runs a shell or a command made from model text:
//! git gets argument vectors, workspace names and model names are checked
//! (see [`crate::workspace`]), every path is derived from a checked name
//! below the workspaces folder or from the root, and helpers get their task
//! on stdin. The editor is the user's own `$VISUAL`/`$EDITOR`, started only
//! when `[sandbox] exec` lists `editor`, with the text in a file. Logins
//! and rules are checked (provider and model names, URLs, rule syntax, no
//! `..`) and written only to the user's config file and key store, whose
//! locations the supervisor finds itself. The instruction requests read
//! and write exactly one file, the user's own `CHOOK.md` next to the
//! config file, which the supervisor finds itself too: they carry no
//! path, refuse a symbolic link or anything but a plain file there, take
//! at most 32 KiB of text, write only over the revision the parent saw,
//! and seal the new file again on Windows (see
//! [`crate::instruction_files`]). A screenshot is taken only when `[sandbox]
//! exec` lists `screenshot`, through the desktop's own dialog where there
//! is one (see [`crate::capture`]); the parent sends the request only for
//! the user's `/screenshot`. `read_file` reads one file the user attached
//! from outside the project (the parent asks the user first): an absolute
//! path to a regular file of at most 32 MB that is an image, a PDF or
//! text, never one that looks like it holds secrets (keys, `.env`, the
//! folders of SSH, GnuPG and cloud tools, chook's own config and data).
//! `use_provider` is the user's switch to another provider of the user's
//! config (`provider/set`, or the config changed): the supervisor reads
//! that provider from the config as it is now, with its key (running its
//! `key_cmd` if it has one), hands it to the session, which cannot read
//! the config folder or run anything itself, and starts helpers with it
//! from then on. The name is checked and must be one of the config's
//! providers; the model's tools never reach this request.
//! `web_fetch` gets one web address for a session whose network reaches
//! only its provider, only when the setup has `web`: an `http` or `https`
//! address without a user name, refused when its host resolves to an
//! address on this computer or in a private network (unless the user's
//! `[web] allow_private`, which came with the setup, allows it), fetched
//! from exactly the address checked, without following redirects, cut at
//! a size and a time limit (see [`crate::web::net`]). The session decided
//! about the site, and about each redirect, before it asked. `web_search`
//! sends a query to the search service the setup names (its address and
//! key came from the user's config before the lock), never anywhere else.
//! It exits when the parent's end
//! of the pipe closes, stopping the helpers that still run.
//!
//! The helper requests need a project with git repositories (the top of
//! one, or several, see [`workspace::repo_set`]); the others work in any
//! folder. Workspaces are kept in the registry (see [`crate::registry`]),
//! so they outlive the session: at the start the supervisor takes in
//! workspaces left without a record and marks those whose helper was
//! still running as interrupted.
//!
//! Helpers run as `chook serve --stdio` (see docs/protocol.md): the
//! supervisor initializes each, sends the task as its first message,
//! forwards `helper_message` requests as further messages, and asks it to
//! shut down once its last turn is over. `helper_reply` and
//! `helper_notice` pass the orchestrator's answers to a helper's team
//! calls on (`team/reply`, `team/notice`; see [`crate::team`]); without
//! `events` nobody gets those calls, and the supervisor answers them
//! itself that nobody can be asked. A helper runs with `--yes`, so
//! it only asks where an `ask` rule says so. Without `events` in the
//! setup nobody watches its prompts and the supervisor answers them
//! `unavailable`; with `events` the request is relayed like every other
//! event and the parent answers it with `helper_approval`. The helper's answers make up its summary. With `events`
//! in the setup, every event of every helper is relayed to the parent as
//! a `{"type":"helper_event","workspace":...,"event":{...}}` line between
//! the replies, which the parent's [`Client`] sorts out.
//!
//! Helpers are started through a [`Launcher`]. On Linux the helper locks
//! itself in with Landlock at startup like any agent-mode chook, so the
//! launcher has nothing to add. On Windows the helper does the same in
//! its own way: it starts a copy of itself in an AppContainer and a job
//! object, and that copy is the helper (see `appcontainer.rs`); the
//! launcher only takes back what a killed helper left behind. macOS
//! (Seatbelt) can only confine a process from outside, at launch; for now
//! its launcher starts the helper unconfined, with the path checks of the
//! file tools only, and says so.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitCode, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use chook_protocol as p;
use chrono::Local;
use serde::{Deserialize, Serialize};

use crate::workspace::{self, Diff, Meta, State, Workspaces};

/// The hidden first argument that turns chook into the supervisor.
pub const ARG: &str = "__supervisor";
/// Set for helper processes: they offer no helpers of their own and are
/// told that they are a helper.
pub const HELPER_ENV: &str = "CHOOK_SUBAGENT";
/// Most bytes of a helper's final answer that are kept.
const SUMMARY_LIMIT: usize = 8 * 1024;
/// How often a waiting helper thread checks its process.
const POLL: Duration = Duration::from_millis(100);

/// What the parent tells the supervisor once, first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Setup {
  /// The project.
  pub root: PathBuf,
  /// Helper agents, when the project is the top of a git repository.
  #[serde(default)]
  pub helpers: Option<HelperSetup>,
  /// Programs the supervisor may start for the user (`[sandbox] exec`).
  #[serde(default)]
  pub exec: Vec<String>,
  /// Relay the helpers' events as `helper_event` lines.
  #[serde(default)]
  pub events: bool,
  /// Web lookup for the session, when it has it.
  #[serde(default)]
  pub web: Option<WebSetup>,
}

/// The web part of [`Setup`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WebSetup {
  /// `[web] allow_private`.
  #[serde(default)]
  pub allow_private: bool,
  /// The search service, if one is set up.
  #[serde(default)]
  pub search: Option<crate::web::search::Searcher>,
}

/// The helper part of [`Setup`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HelperSetup {
  pub workspaces_dir: PathBuf,
  pub max_agents: usize,
  pub timeout_secs: u64,
  /// Provider selection passed to helpers: `--provider=` ...
  pub provider: Option<String>,
  /// ... or `--url=`.
  pub url: Option<String>,
  /// Model when a request names none.
  pub default_model: String,
  /// The parent's memory folder: helpers read the global and project
  /// memory there and keep notes in their workspace's region. `None`:
  /// helpers run without memory (`--no-memory`).
  #[serde(default)]
  pub memory_dir: Option<PathBuf>,
  /// The project's repositories, in merge order (see
  /// [`workspace::repo_set`]); empty: the root, which must be the top of
  /// a git repository.
  #[serde(default)]
  pub repos: Vec<workspace::RepoSpec>,
  /// Seconds a helper's question waits for an answer (0: the default).
  #[serde(default)]
  pub question_timeout_secs: u64,
  /// A folder per repository in each workspace, also for one: the
  /// project has several folders (see [`workspace::folder_repos`]).
  #[serde(default)]
  pub per_repo: bool,
  /// The named project the session belongs to, for the helpers' memory.
  #[serde(default)]
  pub project: Option<String>,
}

/// A request from the parent. Fields it does not know make a request
/// invalid rather than being ignored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
  CreateWorkspace {
    task: String,
    #[serde(default)]
    name_hint: Option<String>,
    /// What the model calls the helper (`login`); unique per session.
    #[serde(default)]
    short_name: Option<String>,
    /// The repositories to clone (default: all of the project's).
    #[serde(default)]
    repos: Option<Vec<String>>,
    /// Repositories the helper only reads: not copied, the helper reads
    /// the project's own (see [`workspace::RepoMeta::shared`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    shared: Option<Vec<String>>,
    /// The conversation that asks for it.
    #[serde(default)]
    session: Option<String>,
  },
  StartAgent {
    workspace: String,
    task: String,
    #[serde(default)]
    model: Option<String>,
  },
  /// A new turn of a finished helper, in its workspace, continuing its
  /// conversation.
  Resume {
    workspace: String,
    text: String,
    #[serde(default)]
    model: Option<String>,
    /// Its short name in this session.
    #[serde(default)]
    short_name: Option<String>,
  },
  Status {
    #[serde(default)]
    workspace: Option<String>,
  },
  /// The workspaces with what the manager shows: per repository the
  /// commits ahead and behind, the diffstat (with `files`, per file), and
  /// the room each takes. Dropped ones included.
  Inspect {
    #[serde(default)]
    workspace: Option<String>,
    #[serde(default)]
    files: bool,
  },
  /// What the workspaces take on disk, cheaply: the records and the
  /// sizes measured before; sizes not known yet are measured for at most
  /// `budget_ms`, the rest in the background.
  Usage {
    #[serde(default)]
    budget_ms: u64,
  },
  /// Drops every merged workspace and forgets the dropped ones; with
  /// `stale_days`, also drops finished workspaces whose work was never
  /// merged and that did not change for that many days.
  Prune {
    #[serde(default)]
    stale_days: Option<u32>,
  },
  /// Marks as merged the finished workspaces (those named, else all of
  /// the project's) whose work the project has already without a merge
  /// through chook (see [`workspace::Workspaces::integrated`]).
  Settle {
    #[serde(default)]
    workspaces: Option<Vec<String>>,
  },
  /// The user's shell in a workspace folder, on the user's terminal.
  Shell {
    workspace: String,
  },
  Diff {
    workspace: String,
  },
  Merge {
    workspace: String,
  },
  Delete {
    workspace: String,
    /// Keep a copy of its unmerged work first, in chook's data folder
    /// (see [`crate::workspace::Workspaces::keep_copy`]).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    keep: bool,
  },
  /// A message for a running helper, answered in a turn of its own.
  HelperMessage {
    workspace: String,
    text: String,
  },
  /// Stops a queued or running helper.
  CancelHelper {
    workspace: String,
  },
  /// Stops those of `workspaces` that are queued or running, all at
  /// once: a queued one never takes the slot of one stopped before it.
  CancelHelpers {
    workspaces: Vec<String>,
  },
  /// The orchestrator's answer to a helper's team call (`team/reply`).
  HelperReply {
    workspace: String,
    id: u64,
    text: String,
  },
  /// News for a running helper's model (`team/notice`).
  HelperNotice {
    workspace: String,
    text: String,
  },
  /// The answer to a helper's approval request, which the supervisor
  /// relayed (with `events` in the setup) instead of answering it.
  HelperApproval {
    workspace: String,
    id: u64,
    /// `yes`, `session`, `no`, `decline`, `quit` or `unavailable`.
    decision: p::Decision,
    #[serde(default)]
    reason: Option<String>,
  },
  /// A new short name for a helper of this session.
  RenameHelper {
    workspace: String,
    short_name: String,
  },
  /// Ctrl+G: edit `text` in the user's editor, on the user's terminal.
  RunEditor {
    text: String,
  },
  /// `/screenshot`: a screenshot the user takes, `area` to pick a part.
  Screenshot {
    #[serde(default)]
    area: bool,
  },
  /// A file the user attached from outside the project.
  ReadFile {
    path: PathBuf,
  },
  /// `/login` in a locked session: keep the key and settings.
  SaveLogin {
    provider: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    model: Option<String>,
    key: String,
    #[serde(default)]
    make_default: bool,
  },
  /// The user switches the session to another provider of the user
  /// config (or its settings changed): that provider, read now, with its
  /// key; helpers start with it from then on.
  UseProvider {
    provider: String,
    #[serde(default)]
    model: Option<String>,
  },
  /// `p` at an approval prompt: a permanent rule in the user config.
  AddRule {
    class: String,
    #[serde(default)]
    glob: Option<String>,
    policy: String,
  },
  /// `p` after a command failed without the network: the command's rule
  /// in `[run] network_commands` of the user config.
  AddNetworkCommand {
    glob: String,
  },
  /// `/mode NAME --default`: `[permissions] mode` of the user config.
  SetDefaultMode {
    mode: String,
  },
  /// The user's own instruction file (`CHOOK.md` next to the config
  /// file), for the instruction editor. A struct variant, so that an
  /// unknown field (a path) makes it invalid.
  ReadInstructions {},
  /// Saves the user's own instruction file, when it is still at
  /// `revision` (see [`crate::instruction_files::write_checked`]).
  WriteInstructions {
    text: String,
    revision: String,
  },
  /// The daily look for a newer chook release (see [`crate::updates`]),
  /// which a locked session may not be able to make itself. The
  /// supervisor knows its version and the address; `stage` asks it to
  /// download a newer release in the background, checked, to be put in
  /// place at the next start.
  CheckUpdate {
    #[serde(default)]
    stage: bool,
  },
  /// Starts downloading the local model for meaning search into the
  /// memory folder (see [`crate::memory::embed::fetch_model`]), in the
  /// background, for a session whose sandbox keeps it from the
  /// download's server; the session sees the model appear. It carries
  /// nothing: the address, the files, their checksums and the folder
  /// are fixed.
  FetchModel {},
  /// One web address (see the module docs).
  WebFetch {
    url: String,
    #[serde(default)]
    etag: Option<String>,
    #[serde(default)]
    last_modified: Option<String>,
  },
  /// A query for the search service of the setup.
  WebSearch {
    query: String,
    #[serde(default)]
    limit: Option<usize>,
  },
  Shutdown,
}

impl Request {
  /// True for the requests that need helper agents.
  fn needs_helpers(&self) -> bool {
    matches!(
      self,
      Request::CreateWorkspace { .. }
        | Request::StartAgent { .. }
        | Request::Status { .. }
        | Request::Diff { .. }
        | Request::Merge { .. }
        | Request::Delete { .. }
        | Request::HelperMessage { .. }
        | Request::CancelHelper { .. }
        | Request::CancelHelpers { .. }
        | Request::HelperReply { .. }
        | Request::HelperNotice { .. }
        | Request::HelperApproval { .. }
        | Request::RenameHelper { .. }
        | Request::Resume { .. }
        | Request::Inspect { .. }
        | Request::Usage { .. }
        | Request::Prune { .. }
        | Request::Settle { .. }
        | Request::Shell { .. }
    )
  }
}

/// How helpers are confined on this system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confinement {
  /// Each helper locks itself in with Landlock when it starts.
  Landlock,
  /// Each helper starts a copy of itself in an AppContainer (Windows).
  #[serde(rename = "appcontainer")]
  AppContainer,
  /// Path checks only.
  None,
}

/// A workspace as reported to the parent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Info {
  #[serde(flatten)]
  pub meta: Meta,
  /// Seconds the helper ran (so far).
  pub elapsed_secs: Option<i64>,
  /// Folder of the clone.
  pub path: PathBuf,
  /// The helper's stderr log.
  pub log: PathBuf,
}

/// A repository of a workspace, as the manager shows it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RepoStatus {
  pub name: String,
  /// The repository it was cloned from.
  pub source: PathBuf,
  /// The clone.
  pub path: PathBuf,
  pub base_commit: String,
  #[serde(default)]
  pub base_branch: Option<String>,
  /// The source's branch now, which a merge goes into.
  #[serde(default)]
  pub into: Option<String>,
  #[serde(default)]
  pub ahead: Option<u64>,
  #[serde(default)]
  pub behind: Option<u64>,
  #[serde(default)]
  pub files_changed: Option<usize>,
  #[serde(default)]
  pub added: Option<usize>,
  #[serde(default)]
  pub removed: Option<usize>,
  /// The merge commit, once merged.
  #[serde(default)]
  pub merged: Option<String>,
  /// Per file, when asked for.
  #[serde(default)]
  pub files: Vec<workspace::FileStat>,
  /// Not copied: the helper reads the repository itself (see
  /// [`workspace::RepoMeta::shared`]); `path` is the source.
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub shared: bool,
}

/// A workspace as the manager shows it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Details {
  #[serde(flatten)]
  pub info: Info,
  /// Per repository, in merge order.
  pub repo_status: Vec<RepoStatus>,
  /// What its folder takes; `None` without a folder.
  #[serde(default)]
  pub disk_bytes: Option<u64>,
  /// A helper of this supervisor works (or waits) in it.
  #[serde(default)]
  pub live: bool,
  /// Its size is being measured; `disk_bytes` is older or missing.
  #[serde(default)]
  pub disk_pending: bool,
}

/// A workspace with what it takes on disk, from [`Request::Usage`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Usage {
  #[serde(flatten)]
  pub info: Info,
  /// What its folder takes, as last measured; `None` without a folder or
  /// before it was measured.
  #[serde(default)]
  pub disk_bytes: Option<u64>,
  /// Its size is being measured.
  #[serde(default)]
  pub disk_pending: bool,
  /// A helper of this supervisor works (or waits) in it.
  #[serde(default)]
  pub live: bool,
}

/// A workspace's changes, plus what would stop a merge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiffInfo {
  pub workspace: String,
  #[serde(flatten)]
  pub diff: Diff,
  /// The root's current branch, which a merge would go into (with
  /// several repositories, the first one's).
  pub into: Option<String>,
  /// Uncommitted files in the project that the merge would touch.
  pub blocking: Vec<String>,
  /// Uncommitted changes in the workspace's own clones (work in no
  /// commit, such as edits made in a shell there).
  #[serde(default)]
  pub uncommitted: Vec<String>,
  pub task: String,
  pub model: Option<String>,
  /// With several repositories: the branch each would be merged into.
  #[serde(default)]
  pub into_repos: Vec<(String, Option<String>)>,
  #[serde(default)]
  pub multi: bool,
}

/// The answer to a request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Reply {
  Ready {
    confinement: Confinement,
    /// git's version, when helpers are set up.
    #[serde(default)]
    git: Option<String>,
  },
  Created {
    workspace: String,
    branch: String,
    base_commit: String,
    base_branch: Option<String>,
    #[serde(default)]
    short_name: Option<String>,
  },
  Started {
    workspace: String,
    model: String,
    /// Waits for a free slot.
    queued: bool,
  },
  Status {
    workspaces: Vec<Info>,
  },
  Inspected {
    workspaces: Vec<Details>,
  },
  Usage {
    workspaces: Vec<Usage>,
  },
  Diff(DiffInfo),
  Merged {
    workspace: String,
    commit: String,
    branch: Option<String>,
    files: usize,
    /// Each repository merged, in order.
    #[serde(default)]
    repos: Vec<workspace::RepoMerged>,
    /// Why a repository could not be merged; those after it were not
    /// tried.
    #[serde(default)]
    failed: Option<String>,
    /// Every repository with changes is merged now.
    #[serde(default)]
    complete: bool,
  },
  /// `prune`: the workspaces whose folders were deleted, and the records
  /// that were removed.
  Pruned {
    dropped: Vec<String>,
    removed: Vec<String>,
    /// What the deleted folders took.
    #[serde(default)]
    freed: u64,
  },
  /// `settle`: the workspaces now marked merged, because the project
  /// had their work already.
  Settled {
    merged: Vec<String>,
  },
  /// The shell ended.
  ShellDone {
    path: PathBuf,
  },
  Deleted {
    workspace: String,
    /// What its folder took, as far as known.
    #[serde(default)]
    freed: Option<u64>,
    /// The folder with the copy of its unmerged work, when one was kept.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    kept: Option<PathBuf>,
  },
  /// The message went to the helper.
  Sent {
    workspace: String,
  },
  /// The helper is being stopped.
  Cancelled {
    workspace: String,
  },
  /// These helpers (of the ones asked for) were queued or running and
  /// are being stopped.
  CancelledHelpers {
    workspaces: Vec<String>,
  },
  /// The approval answer went to the helper.
  Answered {
    workspace: String,
  },
  /// The helper has a new short name.
  Renamed {
    workspace: String,
    short_name: String,
    /// The name it had before, if any.
    #[serde(default)]
    old: Option<String>,
  },
  /// Not a reply: an event of a running helper, relayed between the
  /// replies when the setup asked for `events`.
  HelperEvent {
    workspace: String,
    event: Box<p::Event>,
  },
  /// The editor ended: the new text, or why the input stays as it was.
  Edited {
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    note: Option<String>,
  },
  LoginSaved {
    /// What was done, one line each.
    messages: Vec<String>,
  },
  /// `use_provider`: the provider with its key (never shown in logs:
  /// [`crate::config::Provider`]'s `Debug` leaves the key out).
  Provider {
    provider: Box<crate::config::Provider>,
  },
  /// The screenshot as PNG (base64); none when the user cancelled.
  Screenshot {
    #[serde(default)]
    data: Option<String>,
  },
  /// `read_file`: the file's bytes (base64) and its name.
  FileRead {
    name: String,
    data: String,
  },
  RuleAdded {
    /// As written, e.g. `allow = ["edit:src/main.rs"]`.
    rule: String,
    file: PathBuf,
    /// The rule was there already.
    already: bool,
  },
  /// The user's instruction file as it is.
  Instructions {
    file: crate::instruction_files::FileState,
  },
  /// `write_instructions`: saved, or not because the file changed since
  /// the revision (`file` is then how it is now).
  InstructionsWritten {
    saved: bool,
    file: crate::instruction_files::FileState,
  },
  /// `check_update`: the latest release, when it is newer than this
  /// chook.
  Update {
    #[serde(default)]
    latest: Option<crate::updates::Release>,
  },
  /// `fetch_model`: the download runs (or the model is there).
  ModelFetching {},
  /// `web_fetch`: the server's answer.
  WebFetched(crate::web::net::Response),
  /// `web_search`: the results.
  WebSearched {
    hits: Vec<crate::web::search::Hit>,
  },
  Bye,
  Error {
    message: String,
  },
}

// Launching helpers.

/// Everything needed to start one helper.
#[derive(Debug, Clone)]
pub struct LaunchSpec {
  pub exe: PathBuf,
  pub args: Vec<OsString>,
  pub env: Vec<(OsString, OsString)>,
  /// The clone the helper works in (its `--root`).
  pub root: PathBuf,
  /// The helper's data folder.
  pub data_dir: PathBuf,
  /// The parent's memory folder (the knowledge layers), if any; the
  /// helper writes its own layers in it and reads the shared ones.
  pub memory_dir: Option<PathBuf>,
  /// Where its stderr goes.
  pub log: PathBuf,
}

/// Starts helper processes, confined as well as the system allows. The
/// one place where launch-time confinement (Windows AppContainer, macOS
/// Seatbelt) belongs.
pub trait Launcher: Send + Sync {
  fn confinement(&self) -> Confinement;

  /// Starts the helper with piped stdin and stdout and stderr in the log.
  fn launch(&self, spec: &LaunchSpec) -> std::io::Result<Child>;

  /// Called after a helper process ended, however it ended.
  fn ended(&self) {}
}

/// The command shared by all launchers.
fn base_command(spec: &LaunchSpec) -> std::io::Result<Command> {
  let log = std::fs::OpenOptions::new()
    .create(true)
    .append(true)
    .open(&spec.log)?;
  let mut cmd = Command::new(&spec.exe);
  cmd
    .args(&spec.args)
    .env(crate::config::DATA_DIR_ENV, &spec.data_dir)
    .current_dir(&spec.root)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::from(log));
  for (k, v) in &spec.env {
    cmd.env(k, v);
  }
  Ok(cmd)
}

/// Linux: the helper applies Landlock to itself before it starts any
/// thread, exactly like chook itself does, confined to its clone, its
/// data folder and the memory folder.
#[cfg(target_os = "linux")]
struct SelfLandlock;

#[cfg(target_os = "linux")]
impl Launcher for SelfLandlock {
  fn confinement(&self) -> Confinement {
    Confinement::Landlock
  }

  fn launch(&self, spec: &LaunchSpec) -> std::io::Result<Child> {
    base_command(spec)?.spawn()
  }
}

/// Windows: like on Linux, the helper confines itself when it starts. It
/// cannot lock itself in, so it starts a copy of itself in an
/// AppContainer and waits for it (see `appcontainer.rs`). A helper that is
/// stopped is killed with that warden, which leaves its grants behind;
/// they are taken back right after.
#[cfg(windows)]
struct SelfAppContainer;

#[cfg(windows)]
impl Launcher for SelfAppContainer {
  fn confinement(&self) -> Confinement {
    Confinement::AppContainer
  }

  fn launch(&self, spec: &LaunchSpec) -> std::io::Result<Child> {
    base_command(spec)?.spawn()
  }

  fn ended(&self) {
    let _ = crate::appcontainer::cleanup_stale();
  }
}

/// macOS and others: no kernel confinement yet.
///
/// TODO(macos): run it under a Seatbelt profile allowing `spec.root`,
/// `spec.data_dir` and `spec.memory_dir`.
#[cfg(not(any(target_os = "linux", windows)))]
struct Unconfined;

#[cfg(not(any(target_os = "linux", windows)))]
impl Launcher for Unconfined {
  fn confinement(&self) -> Confinement {
    Confinement::None
  }

  fn launch(&self, spec: &LaunchSpec) -> std::io::Result<Child> {
    base_command(spec)?.spawn()
  }
}

pub fn platform_launcher() -> Box<dyn Launcher> {
  #[cfg(target_os = "linux")]
  return Box::new(SelfLandlock);
  #[cfg(windows)]
  return Box::new(SelfAppContainer);
  #[cfg(not(any(target_os = "linux", windows)))]
  return Box::new(Unconfined);
}

// The supervisor process.

struct Run {
  /// Set by `shutdown` or `cancel_helper`: the helper thread kills the
  /// process.
  stop: bool,
  /// Stopped by `cancel_helper` rather than by the end of the session.
  cancelled: bool,
  /// A resumed helper: it continues its conversation.
  resume: bool,
  /// The way to the running helper's engine.
  link: Option<Arc<Mutex<Link>>>,
}

/// The supervisor's end of a helper's JSON-RPC connection.
struct Link {
  /// None once the helper was asked to shut down.
  stdin: Option<ChildStdin>,
  /// Turns sent and not finished yet.
  turns: usize,
  next_id: i64,
}

impl Link {
  fn request(&mut self, method: &str, params: serde_json::Value) -> Result<()> {
    let stdin = self
      .stdin
      .as_mut()
      .context("the helper takes no more messages")?;
    let id = self.next_id;
    self.next_id += 1;
    let line = serde_json::to_string(&p::Request::new(
      p::Id::Number(id),
      method,
      params,
    ))?;
    writeln!(stdin, "{line}")?;
    stdin.flush()?;
    crate::trace::event(|| {
      format!("supervisor to helper: {}", crate::trace::clip(&line, 160))
    });
    Ok(())
  }

  /// A new turn with `text` as the user's message.
  fn send(&mut self, text: &str) -> Result<()> {
    self.request(p::method::TURN_SEND, serde_json::json!({ "text": text }))?;
    self.turns += 1;
    Ok(())
  }

  /// Asks the helper to end; it gets nothing after this.
  fn close(&mut self) {
    let _ = self.request(p::method::SHUTDOWN, serde_json::Value::Null);
    self.stdin = None;
  }
}

/// Where a helper's relayed events go.
type Relay = Box<dyn Fn(p::Event) + Send>;

/// How many of the messages sent to a helper (`turn/send`) `event` settles:
/// a turn that ended settles the message it was the turn of; messages
/// that went into a running turn are settled when they went in (several
/// that started a turn of their own: all but the one its end settles);
/// one taken back is settled too. None for every other event.
fn sends_done(event: &p::Event) -> Option<usize> {
  match event {
    p::Event::TurnFinished(_) | p::Event::QueuedMessageWithdrawn { .. } => {
      Some(1)
    }
    p::Event::MessageInjected { ids, new_turn, .. } => {
      Some(ids.len().saturating_sub(usize::from(*new_turn)))
    }
    _ => None,
  }
}

/// What a helper said, read from its JSON-RPC stream.
#[derive(Default)]
struct Followed {
  /// Its answers, as a one-shot run would have printed them.
  answer: String,
  /// Why its last failed turn failed.
  error: Option<String>,
}

/// Reads a helper's messages until it closes stdout: answers approval
/// requests (or, with a relay, leaves them to the parent), closes the
/// connection after the last turn, collects the answer and relays every
/// event.
fn follow(
  stdout: ChildStdout,
  link: &Mutex<Link>,
  relay: Option<Relay>,
) -> Followed {
  let mut out = Followed::default();
  let mut wrote = false;
  for line in BufReader::new(stdout).lines() {
    let Ok(line) = line else { break };
    crate::trace::event(|| {
      format!("supervisor from helper: {}", crate::trace::clip(&line, 160))
    });
    let Ok(msg) = serde_json::from_str::<p::Message>(&line) else {
      continue;
    };
    let event = match msg {
      p::Message::Notification(n) if n.method == p::method::EVENT => {
        match serde_json::from_value::<p::Event>(n.params) {
          Ok(e) => e,
          Err(_) => continue,
        }
      }
      p::Message::Response(r) => {
        if let Some(e) = r.error {
          out.error = Some(e.message);
          link.lock().unwrap().close();
        }
        continue;
      }
      _ => continue,
    };
    match &event {
      p::Event::AssistantDelta { text } => {
        out.answer.push_str(text);
        wrote = true;
      }
      p::Event::RequestFinished { .. } => {
        if wrote && !out.answer.ends_with('\n') {
          out.answer.push('\n');
        }
        wrote = false;
      }
      // With a relay, the parent sees the request and answers it with
      // `helper_approval` (its engine answers `unavailable` when its
      // client cannot ask anybody); without one, nobody could.
      p::Event::ApprovalRequested(r) if relay.is_none() => {
        let _ = link.lock().unwrap().request(
          p::method::APPROVAL_ANSWER,
          serde_json::json!({"id": r.id, "decision": "unavailable"}),
        );
      }
      // Likewise a team call: nobody runs the board or answers.
      p::Event::TeamCall { id, tool, .. }
        if relay.is_none()
          && !matches!(tool.as_str(), "report" | "withdraw") =>
      {
        let text = if tool == "ask_orchestrator" {
          "Nobody can answer questions in this session. Decide yourself as \
           you think best, go on, and name the decision in your summary."
        } else {
          "Error: there is no team board in this session."
        };
        let _ = link.lock().unwrap().request(
          p::method::TEAM_REPLY,
          serde_json::json!({"id": id, "text": text}),
        );
      }
      p::Event::TurnFinished(t) => {
        if let Some(e) = &t.error {
          out.error = Some(e.clone());
        }
      }
      _ => {}
    }
    if let Some(done) = sends_done(&event).filter(|&n| n > 0) {
      let mut l = link.lock().unwrap();
      l.turns = l.turns.saturating_sub(done);
      if l.turns == 0 {
        l.close();
      }
    }
    if let Some(relay) = &relay {
      relay(event);
    }
  }
  out
}

struct Sched {
  runs: HashMap<String, Run>,
  queue: VecDeque<String>,
  running: usize,
  shutting_down: bool,
}

/// The supervisor's stdout, shared by the replies and the relayed events.
type Out = Arc<Mutex<std::io::Stdout>>;

struct Supervisor {
  setup: Setup,
  out: Out,
  /// Short names given in this session.
  short_names: Mutex<std::collections::HashSet<String>>,
  /// The workspaces, when helpers are set up.
  ws_opt: Option<Workspaces>,
  launcher: Box<dyn Launcher>,
  exe: PathBuf,
  sched: Mutex<Sched>,
  wake: Condvar,
  /// Serialises metadata writes of the helper threads and the main loop.
  meta_lock: Mutex<()>,
  threads: Mutex<Vec<std::thread::JoinHandle<()>>>,
  /// What the workspaces take, measured off the requests' way.
  sizes: crate::sizes::Sizes,
  /// The provider and default model helpers start with after the user
  /// switched the session's provider (`use_provider`); none: those of
  /// the setup.
  switched: Mutex<Option<(String, String)>>,
}

/// How long one request may spend measuring workspaces it has no size
/// of yet; the rest are measured in the background.
const SIZE_BUDGET: Duration = Duration::from_millis(150);

/// `chook __supervisor`: serves requests on stdin until it closes.
pub fn main() -> ExitCode {
  crate::trace::init();
  let stdin = std::io::stdin();
  let mut input = stdin.lock();
  let out: Out = Arc::new(Mutex::new(std::io::stdout()));
  let mut line = String::new();
  if input.read_line(&mut line).unwrap_or(0) == 0 {
    return ExitCode::FAILURE;
  }
  let sup = match serde_json::from_str::<Setup>(&line)
    .context("bad setup line")
    .and_then(|setup| Supervisor::new(setup, Arc::clone(&out)))
  {
    Ok(sup) => Arc::new(sup),
    Err(e) => {
      let _ = send(&out, &error(e));
      return ExitCode::FAILURE;
    }
  };
  let git = match sup.ws_opt.is_some().then(workspace::git_version) {
    None => None,
    Some(Ok(git)) => Some(git),
    Some(Err(e)) => {
      let _ = send(&out, &error(e));
      return ExitCode::FAILURE;
    }
  };
  let ready = Reply::Ready {
    confinement: sup.launcher.confinement(),
    git,
  };
  if send(&out, &ready).is_err() {
    return ExitCode::FAILURE;
  }
  if sup.ws_opt.is_some() {
    sup.mark_leftovers();
  }
  loop {
    line.clear();
    match input.read_line(&mut line) {
      Ok(0) | Err(_) => break,
      Ok(_) => {}
    }
    if line.trim().is_empty() {
      continue;
    }
    crate::trace::event(|| {
      format!("supervisor in: {}", crate::trace::clip(&line, 200))
    });
    let reply = match serde_json::from_str::<Request>(&line) {
      Ok(Request::Shutdown) => {
        sup.shutdown();
        let _ = send(&out, &Reply::Bye);
        return ExitCode::SUCCESS;
      }
      Ok(request) => sup.handle(request),
      Err(e) => error(anyhow!("unknown request: {e}")),
    };
    if send(&out, &reply).is_err() {
      break;
    }
  }
  sup.shutdown();
  ExitCode::SUCCESS
}

fn send(out: &Out, reply: &Reply) -> std::io::Result<()> {
  let text = serde_json::to_string(reply).map_err(std::io::Error::other)?;
  let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
  writeln!(out, "{text}")?;
  out.flush()?;
  crate::trace::event(|| {
    format!("supervisor out: {}", crate::trace::clip(&text, 200))
  });
  Ok(())
}

fn error(e: anyhow::Error) -> Reply {
  Reply::Error {
    message: format!("{e:#}"),
  }
}

impl Supervisor {
  fn new(setup: Setup, out: Out) -> Result<Supervisor> {
    for program in &setup.exec {
      if !crate::config::EXEC_PROGRAMS.contains(&program.as_str()) {
        bail!("chook cannot start `{program}`");
      }
    }
    let ws = match &setup.helpers {
      None => {
        if !setup.root.is_dir() {
          bail!("{} is not a folder", setup.root.display());
        }
        None
      }
      Some(h) => {
        if h.max_agents == 0 {
          bail!("max_agents must be at least 1");
        }
        if let Some(p) = &h.provider
          && (p.starts_with('-') || p.contains('\n'))
        {
          bail!("bad provider name");
        }
        if let Some(u) = &h.url
          && !(u.starts_with("http://") || u.starts_with("https://"))
        {
          bail!("bad url");
        }
        // Empty: the session started without a model; it names one
        // with each helper it starts.
        if !h.default_model.is_empty() {
          workspace::validate_model(&h.default_model)?;
        }
        if let Some(dir) = &h.memory_dir
          && !(dir.is_absolute() && dir.is_dir())
        {
          bail!("the memory folder {} is not a folder", dir.display());
        }
        if h.repos.is_empty() {
          workspace::is_repo_top(&setup.root)?;
          Some(Workspaces::open(&setup.root, &h.workspaces_dir)?)
        } else {
          Some(
            Workspaces::open_with(
              &setup.root,
              &h.workspaces_dir,
              h.repos.clone(),
            )?
            .with_folder_per_repo(h.per_repo),
          )
        }
      }
    };
    let exe = std::env::current_exe().context("cannot find chook itself")?;
    Ok(Supervisor {
      setup,
      out,
      short_names: Mutex::new(std::collections::HashSet::new()),
      ws_opt: ws,
      launcher: platform_launcher(),
      exe,
      sched: Mutex::new(Sched {
        runs: HashMap::new(),
        queue: VecDeque::new(),
        running: 0,
        shutting_down: false,
      }),
      wake: Condvar::new(),
      meta_lock: Mutex::new(()),
      threads: Mutex::new(Vec::new()),
      sizes: crate::sizes::Sizes::default(),
      switched: Mutex::new(None),
    })
  }

  /// The default model of helpers: the setup's, or the one of a
  /// provider switched to.
  fn default_model(&self) -> String {
    match &*self.switched.lock().unwrap() {
      Some((_, model)) => model.clone(),
      None => self.hs().default_model.clone(),
    }
  }

  /// `use_provider`: `name` from the user config as it is now, with its
  /// key; helpers start with it from now on (their default model: the
  /// config's `subagent_model`, else the session's new model).
  fn use_provider(&self, name: &str, model: Option<String>) -> Result<Reply> {
    crate::keystore::check_name(name)
      .map_err(|why| anyhow!("bad provider name: {why}"))?;
    if let Some(m) = &model {
      workspace::validate_model(m)?;
    }
    let file = crate::config::load_file_config()?;
    if !crate::config::all_providers(&file)
      .iter()
      .any(|d| d.name == name)
    {
      bail!("there is no provider `{name}` in your settings");
    }
    let provider = crate::config::Provider::load(crate::config::Overrides {
      provider: Some(name.to_string()),
      model,
      ..Default::default()
    })?;
    if self.setup.helpers.is_some()
      && let Some(m) = file.subagent_model.clone().or(provider.model.clone())
    {
      *self.switched.lock().unwrap() = Some((name.to_string(), m));
    }
    Ok(Reply::Provider {
      provider: Box::new(provider),
    })
  }

  /// The workspaces; only called once [`Request::needs_helpers`] passed.
  fn ws(&self) -> &Workspaces {
    self.ws_opt.as_ref().expect("helpers are set up")
  }

  fn hs(&self) -> &HelperSetup {
    self.setup.helpers.as_ref().expect("helpers are set up")
  }

  /// Workspaces of earlier sessions: those without a record are taken in,
  /// and those left queued or running by a session that ended abruptly
  /// are interrupted: no helper works in them any more.
  fn mark_leftovers(&self) {
    let _guard = self.meta_lock.lock().unwrap();
    self.ws().adopt();
    for mut meta in self.ws().list() {
      if meta.state.active() {
        meta.state = State::Interrupted;
        meta.error = Some("chook stopped before the helper finished".into());
        let _ = self.ws().save(&meta);
      }
    }
  }

  fn handle(self: &Arc<Self>, request: Request) -> Reply {
    if request.needs_helpers() && self.ws_opt.is_none() {
      return error(anyhow!(
        "helper agents are not available in this session (the project is \
         not the top of a git repository)"
      ));
    }
    let result = match request {
      Request::CreateWorkspace {
        task,
        name_hint,
        short_name,
        repos,
        shared,
        session,
      } => self.create(
        &task,
        name_hint.as_deref(),
        short_name,
        repos,
        shared.unwrap_or_default(),
        session,
      ),
      Request::Resume {
        workspace,
        text,
        model,
        short_name,
      } => self.resume(&workspace, &text, model, short_name),
      Request::Inspect { workspace, files } => {
        self.inspect(workspace.as_deref(), files)
      }
      Request::Prune { stale_days } => self.prune(stale_days),
      Request::Settle { workspaces } => self.settle(workspaces.as_deref()),
      Request::Usage { budget_ms } => self.usage(budget_ms),
      Request::Shell { workspace } => self.shell(&workspace),
      Request::StartAgent {
        workspace,
        task,
        model,
      } => self.start(&workspace, &task, model),
      Request::Status { workspace } => self.status(workspace.as_deref()),
      Request::Diff { workspace } => self.diff(&workspace),
      Request::Merge { workspace } => self.merge(&workspace),
      Request::Delete { workspace, keep } => self.delete(&workspace, keep),
      Request::HelperMessage { workspace, text } => {
        self.message(&workspace, &text)
      }
      Request::CancelHelper { workspace } => self.cancel(&workspace),
      Request::CancelHelpers { workspaces } => self.cancel_many(&workspaces),
      Request::HelperReply {
        workspace,
        id,
        text,
      } => self.team(
        &workspace,
        p::method::TEAM_REPLY,
        serde_json::json!({"id": id, "text": text}),
        &text,
      ),
      Request::HelperNotice { workspace, text } => self.team(
        &workspace,
        p::method::TEAM_NOTICE,
        serde_json::json!({"text": text}),
        &text,
      ),
      Request::HelperApproval {
        workspace,
        id,
        decision,
        reason,
      } => self.answer(&workspace, id, decision, reason),
      Request::RenameHelper {
        workspace,
        short_name,
      } => self.rename(&workspace, &short_name),
      Request::RunEditor { text } => self.run_editor(&text),
      Request::Screenshot { area } => self.screenshot(area),
      Request::ReadFile { path } => read_attachment(&path),
      Request::SaveLogin {
        provider,
        url,
        model,
        key,
        make_default,
      } => save_login(&crate::login::SaveLogin {
        provider,
        url,
        model,
        key,
        make_default,
      }),
      Request::UseProvider { provider, model } => {
        self.use_provider(&provider, model)
      }
      Request::AddRule {
        class,
        glob,
        policy,
      } => add_rule(&class, glob.as_deref(), &policy),
      Request::AddNetworkCommand { glob } => add_network_command(&glob),
      Request::SetDefaultMode { mode } => set_default_mode(&mode),
      Request::ReadInstructions {} => read_instructions(),
      Request::WriteInstructions { text, revision } => {
        write_instructions(&text, &revision)
      }
      Request::CheckUpdate { stage } => check_update(stage),
      Request::FetchModel {} => fetch_model(),
      Request::WebFetch {
        url,
        etag,
        last_modified,
      } => self.web_fetch(crate::web::net::Request {
        url,
        etag,
        last_modified,
      }),
      Request::WebSearch { query, limit } => self.web_search(&query, limit),
      Request::Shutdown => Ok(Reply::Bye),
    };
    result.unwrap_or_else(error)
  }

  /// `web_fetch`: one address, checked (see the module docs).
  fn web_fetch(&self, req: crate::web::net::Request) -> Result<Reply> {
    let web = self
      .setup
      .web
      .as_ref()
      .context("the web is switched off in this session")?;
    let fetcher = crate::web::net::Fetcher {
      allow_private: web.allow_private,
      ..crate::web::net::Fetcher::default()
    };
    Ok(Reply::WebFetched(fetcher.fetch_blocking(&req)?))
  }

  /// `web_search`: the setup's search service.
  fn web_search(&self, query: &str, limit: Option<usize>) -> Result<Reply> {
    let searcher = self
      .setup
      .web
      .as_ref()
      .and_then(|w| w.search.as_ref())
      .context("no search service is set up ([web] search)")?;
    let limit = limit.unwrap_or(crate::web::search::LIMIT_DEFAULT);
    Ok(Reply::WebSearched {
      hits: searcher.search_blocking(query, limit)?,
    })
  }

  /// Ctrl+G under the lock: the user's editor on the user's terminal.
  fn run_editor(&self, text: &str) -> Result<Reply> {
    if !self.setup.exec.iter().any(|p| p == "editor") {
      bail!("starting the editor is switched off ([sandbox] exec)");
    }
    if text.len() > EDIT_LIMIT {
      bail!("the text is too long for the editor");
    }
    let editor = crate::editor::editor();
    match edit_on_terminal(&editor, text)? {
      crate::editor::Edited::Text(text) => Ok(Reply::Edited {
        text: Some(text),
        note: None,
      }),
      crate::editor::Edited::Kept(note) => Ok(Reply::Edited {
        text: None,
        note: Some(note),
      }),
    }
  }

  /// `/screenshot` under the lock.
  fn screenshot(&self, area: bool) -> Result<Reply> {
    if !self.setup.exec.iter().any(|p| p == "screenshot") {
      bail!("screenshots are switched off ([sandbox] exec)");
    }
    match crate::capture::screenshot(area)? {
      crate::capture::Shot::Image(bytes) => Ok(Reply::Screenshot {
        data: Some(crate::attach::encode_base64(&bytes)),
      }),
      crate::capture::Shot::Cancelled => Ok(Reply::Screenshot { data: None }),
    }
  }

  fn create(
    &self,
    task: &str,
    hint: Option<&str>,
    short_name: Option<String>,
    repos: Option<Vec<String>>,
    shared: Vec<String>,
    session: Option<String>,
  ) -> Result<Reply> {
    if task.trim().is_empty() {
      bail!("the task is empty");
    }
    if let Some(s) = &short_name {
      workspace::validate_short_name(s)?;
      if !self.short_names.lock().unwrap().insert(s.clone()) {
        bail!("there is a helper named `{s}` in this session already");
      }
    }
    if let Some(id) = &session
      && (id.len() > 128 || id.chars().any(char::is_control))
    {
      bail!("bad session id");
    }
    let created = self.ws().create_with(
      task,
      hint,
      repos.as_deref(),
      &shared,
      short_name.clone(),
      session,
    );
    let meta = match created {
      Ok(meta) => meta,
      Err(e) => {
        if let Some(s) = &short_name {
          self.short_names.lock().unwrap().remove(s);
        }
        return Err(e);
      }
    };
    Ok(Reply::Created {
      workspace: meta.name,
      branch: meta.branch,
      base_commit: meta.base_commit,
      base_branch: meta.base_branch,
      short_name,
    })
  }

  /// A message for a running helper.
  fn message(&self, name: &str, text: &str) -> Result<Reply> {
    workspace::validate_name(name)?;
    if text.trim().is_empty() {
      bail!("the message is empty");
    }
    if text.len() > EDIT_LIMIT {
      bail!("the message is too long");
    }
    let link = {
      let sched = self.sched.lock().unwrap();
      match sched.runs.get(name) {
        None => bail!("the helper in `{name}` is not running"),
        Some(run) => run.link.clone().with_context(|| {
          format!("the helper in `{name}` is queued and has not started yet")
        })?,
      }
    };
    let mut link = link.lock().unwrap();
    if link.stdin.is_none() {
      bail!("the helper in `{name}` has finished; it takes no more messages");
    }
    link.send(text)?;
    Ok(Reply::Sent {
      workspace: name.to_string(),
    })
  }

  /// The link to the running helper in workspace `name`.
  fn link(&self, name: &str) -> Result<Arc<Mutex<Link>>> {
    let sched = self.sched.lock().unwrap();
    match sched.runs.get(name) {
      None => bail!("the helper in `{name}` is not running"),
      Some(run) => run.link.clone().with_context(|| {
        format!("the helper in `{name}` is queued and has not started yet")
      }),
    }
  }

  /// Passes the orchestrator's answer to a team call, or news, on to the
  /// running helper in workspace `name`.
  fn team(
    &self,
    name: &str,
    method: &str,
    params: serde_json::Value,
    text: &str,
  ) -> Result<Reply> {
    workspace::validate_name(name)?;
    if text.len() > EDIT_LIMIT {
      bail!("the text is too long");
    }
    let link = self.link(name)?;
    link.lock().unwrap().request(method, params)?;
    Ok(Reply::Sent {
      workspace: name.to_string(),
    })
  }

  /// Passes the parent's answer to a helper's approval request on.
  fn answer(
    &self,
    name: &str,
    id: u64,
    decision: p::Decision,
    reason: Option<String>,
  ) -> Result<Reply> {
    workspace::validate_name(name)?;
    if decision == p::Decision::Permanent {
      bail!("a helper cannot add permanent rules; answer yes or session");
    }
    if reason.as_ref().is_some_and(|r| r.len() > EDIT_LIMIT) {
      bail!("the reason is too long");
    }
    let link = self.link(name)?;
    let mut link = link.lock().unwrap();
    link.request(
      p::method::APPROVAL_ANSWER,
      serde_json::to_value(p::AnswerParams {
        id,
        decision,
        reason,
        // Only merges offer choices, and helpers do not merge.
        choice: None,
      })?,
    )?;
    Ok(Reply::Answered {
      workspace: name.to_string(),
    })
  }

  /// Gives a helper of this session a new short name.
  fn rename(&self, name: &str, short_name: &str) -> Result<Reply> {
    workspace::validate_name(name)?;
    workspace::validate_short_name(short_name)?;
    let _guard = self.meta_lock.lock().unwrap();
    let mut meta = self.ws().load(name)?;
    let old = meta.short_name.clone();
    if old.as_deref() == Some(short_name) {
      return Ok(Reply::Renamed {
        workspace: name.to_string(),
        short_name: short_name.to_string(),
        old,
      });
    }
    {
      let mut names = self.short_names.lock().unwrap();
      if !names.insert(short_name.to_string()) {
        bail!("there is a helper named `{short_name}` in this session already");
      }
      if let Some(o) = &old {
        names.remove(o);
      }
    }
    meta.short_name = Some(short_name.to_string());
    self.ws().save(&meta)?;
    Ok(Reply::Renamed {
      workspace: name.to_string(),
      short_name: short_name.to_string(),
      old,
    })
  }

  /// Stops a queued or running helper; its changes so far are committed.
  fn cancel(&self, name: &str) -> Result<Reply> {
    workspace::validate_name(name)?;
    {
      let mut sched = self.sched.lock().unwrap();
      match sched.runs.get_mut(name) {
        None => bail!("the helper in `{name}` is not running"),
        Some(run) => {
          run.stop = true;
          run.cancelled = true;
        }
      }
    }
    self.wake.notify_all();
    Ok(Reply::Cancelled {
      workspace: name.to_string(),
    })
  }

  /// Stops those of `names` that are queued or running, under one lock:
  /// a queued one sees that it is stopped before a slot frees up.
  fn cancel_many(&self, names: &[String]) -> Result<Reply> {
    for name in names {
      workspace::validate_name(name)?;
    }
    let mut stopped = Vec::new();
    {
      let mut sched = self.sched.lock().unwrap();
      for name in names {
        if let Some(run) = sched.runs.get_mut(name)
          && !run.stop
        {
          run.stop = true;
          run.cancelled = true;
          stopped.push(name.clone());
        }
      }
    }
    self.wake.notify_all();
    Ok(Reply::CancelledHelpers {
      workspaces: stopped,
    })
  }

  /// A new turn of a finished helper in its workspace: its process is
  /// started again with `--continue`, so it goes on with its own
  /// conversation, and `text` is its next message.
  fn resume(
    self: &Arc<Self>,
    name: &str,
    text: &str,
    model: Option<String>,
    short_name: Option<String>,
  ) -> Result<Reply> {
    workspace::validate_name(name)?;
    if text.trim().is_empty() {
      bail!("the message is empty");
    }
    if text.len() > EDIT_LIMIT {
      bail!("the message is too long");
    }
    if let Some(s) = &short_name {
      workspace::validate_short_name(s)?;
    }
    let _guard = self.meta_lock.lock().unwrap();
    let mut meta = self.ws().load(name)?;
    if !meta.state.finished() {
      bail!(
        "`{name}` is {}; only a helper that has finished (done, failed, \
         timeout, interrupted) can be resumed",
        meta.state.name()
      );
    }
    if !self.ws().helper_root(&meta)?.is_dir() {
      bail!("the folder of `{name}` is gone");
    }
    let model = model
      .filter(|m| !m.trim().is_empty())
      .or_else(|| meta.model.clone())
      .unwrap_or_else(|| self.default_model());
    workspace::validate_model(&model)?;
    let mut sched = self.sched.lock().unwrap();
    if sched.shutting_down {
      bail!("chook is shutting down");
    }
    if sched.runs.contains_key(name) {
      bail!("the helper in `{name}` is already running");
    }
    if let Some(s) = &short_name
      && meta.short_name.as_deref() != Some(s)
      && !self.short_names.lock().unwrap().insert(s.clone())
    {
      bail!("there is a helper named `{s}` in this session already");
    }
    let queued =
      sched.running >= self.hs().max_agents || !sched.queue.is_empty();
    sched.queue.push_back(name.to_string());
    sched.runs.insert(
      name.to_string(),
      Run {
        stop: false,
        cancelled: false,
        resume: true,
        link: None,
      },
    );
    drop(sched);
    meta.state = State::Queued;
    meta.model = Some(model.clone());
    meta.last_task = Some(text.to_string());
    meta.error = None;
    meta.started = None;
    meta.finished = None;
    if short_name.is_some() {
      meta.short_name = short_name;
    }
    self.ws().save(&meta)?;
    let sup = Arc::clone(self);
    let name_owned = name.to_string();
    let handle = std::thread::spawn(move || sup.run_helper(&name_owned));
    self.threads.lock().unwrap().push(handle);
    Ok(Reply::Started {
      workspace: name.to_string(),
      model,
      queued,
    })
  }

  /// The manager's view of one workspace or all of them.
  fn inspect(&self, name: Option<&str>, files: bool) -> Result<Reply> {
    let metas = {
      let _guard = self.meta_lock.lock().unwrap();
      match name {
        Some(name) => vec![self.ws().load(name)?],
        None => self.ws().list_all(),
      }
    };
    let live: Vec<String> =
      self.sched.lock().unwrap().runs.keys().cloned().collect();
    let deadline = Instant::now() + SIZE_BUDGET;
    let workspaces = metas
      .into_iter()
      .map(|m| self.details(m, files, &live, deadline))
      .collect();
    Ok(Reply::Inspected { workspaces })
  }

  /// The size of a workspace's folder (see [`crate::sizes`]); none when
  /// it has no folder any more.
  fn size(
    &self,
    meta: &Meta,
    live: bool,
    deadline: Option<Instant>,
  ) -> crate::sizes::Size {
    let folder = self.ws().path(&meta.name).ok().filter(|p| p.is_dir());
    match folder {
      Some(f) if meta.state != State::Dropped => {
        let stamp = meta.updated.or(meta.finished);
        self.sizes.get(&meta.name, &f, stamp, live, deadline)
      }
      _ => crate::sizes::Size::default(),
    }
  }

  /// Every workspace of the project with what it takes on disk, from the
  /// records alone (no git).
  fn usage(&self, budget_ms: u64) -> Result<Reply> {
    let metas = {
      let _guard = self.meta_lock.lock().unwrap();
      self.ws().list_all()
    };
    let live: Vec<String> =
      self.sched.lock().unwrap().runs.keys().cloned().collect();
    let deadline = Instant::now() + Duration::from_millis(budget_ms.min(5000));
    let workspaces = metas
      .into_iter()
      .map(|meta| {
        let is_live = live.contains(&meta.name);
        let size = self.size(&meta, is_live, Some(deadline));
        Usage {
          info: self.info(meta),
          disk_bytes: size.bytes,
          disk_pending: size.pending,
          live: is_live,
        }
      })
      .collect();
    Ok(Reply::Usage { workspaces })
  }

  fn details(
    &self,
    meta: Meta,
    files: bool,
    live: &[String],
    deadline: Instant,
  ) -> Details {
    let ws = self.ws();
    let folder = ws.path(&meta.name).ok().filter(|p| p.is_dir());
    let gone = folder.is_none() || meta.state == State::Dropped;
    let mut repos = Vec::new();
    for r in meta.repo_list() {
      if r.shared {
        repos.push(RepoStatus {
          name: r.name.clone(),
          source: r.source.clone(),
          path: r.source.clone(),
          base_commit: r.base_commit.clone(),
          base_branch: r.base_branch.clone(),
          shared: true,
          ..RepoStatus::default()
        });
        continue;
      }
      let path = ws.clone_path(&meta, &r.name).unwrap_or_default();
      let mut status = RepoStatus {
        name: r.name.clone(),
        source: r.source.clone(),
        path,
        base_commit: r.base_commit.clone(),
        base_branch: r.base_branch.clone(),
        merged: r.merged.clone(),
        ..RepoStatus::default()
      };
      if !gone && let Ok(d) = ws.diff_one(&meta, &r) {
        status.files_changed = Some(d.files.len());
        status.added = Some(d.added);
        status.removed = Some(d.removed);
        status.ahead = d.ahead;
        status.behind = d.behind;
        if files {
          // Relative to the repository.
          let prefix = format!("{}/", r.name);
          status.files = d
            .file_stats
            .into_iter()
            .map(|mut f| {
              if meta.multi()
                && let Some(rest) = f.path.strip_prefix(&prefix)
              {
                f.path = rest.to_string();
              }
              f
            })
            .collect();
        }
      } else if !gone {
        (status.ahead, status.behind) = ws.ahead_behind(&meta, &r);
      }
      status.into = ws
        .into_branches(&meta)
        .into_iter()
        .find(|(n, _)| n == &r.name)
        .and_then(|(_, b)| b);
      repos.push(status);
    }
    let is_live = live.contains(&meta.name);
    let size = if gone {
      crate::sizes::Size::default()
    } else {
      self.size(&meta, is_live, Some(deadline))
    };
    Details {
      info: self.info(meta),
      repo_status: repos,
      disk_bytes: size.bytes,
      live: is_live,
      disk_pending: size.pending,
    }
  }

  /// Drops every merged workspace (not one a helper works in) and forgets
  /// the dropped ones; with `stale_days`, also drops the finished ones
  /// that were not merged and did not change for that long (the client
  /// asked the user first).
  fn prune(&self, stale_days: Option<u32>) -> Result<Reply> {
    let live: Vec<String> =
      self.sched.lock().unwrap().runs.keys().cloned().collect();
    let _guard = self.meta_lock.lock().unwrap();
    let (mut dropped, mut removed) = (Vec::new(), Vec::new());
    let mut freed = 0;
    let now = chrono::Local::now();
    for mut meta in self.ws().list_all() {
      if live.contains(&meta.name) {
        continue;
      }
      let stale =
        stale_days.is_some_and(|days| workspace::is_stale(&meta, days, now));
      match meta.state {
        _ if stale => {
          let folder = self.ws().path(&meta.name)?;
          if folder.is_dir() {
            freed += self.freed(&meta.name, &folder);
            self.ws().delete(&meta.name)?;
          }
          self.sizes.forget(&meta.name);
          meta.state = State::Dropped;
          self.ws().save(&meta)?;
          dropped.push(meta.name.clone());
        }
        State::Merged => {
          let folder = self.ws().path(&meta.name)?;
          if folder.is_dir() {
            freed += self.freed(&meta.name, &folder);
            self.ws().delete(&meta.name)?;
          }
          self.sizes.forget(&meta.name);
          dropped.push(meta.name.clone());
          self.ws().registry().remove(&meta.name)?;
          removed.push(meta.name.clone());
        }
        State::Dropped => {
          self.ws().registry().remove(&meta.name)?;
          removed.push(meta.name.clone());
        }
        _ => continue,
      }
      if let Some(s) = &meta.short_name {
        self.short_names.lock().unwrap().remove(s);
      }
    }
    Ok(Reply::Pruned {
      dropped,
      removed,
      freed,
    })
  }

  /// `settle`: finished workspaces (not one a helper works in) whose
  /// work the project has already become merged, with the project's
  /// commits that have it.
  fn settle(&self, names: Option<&[String]>) -> Result<Reply> {
    let live: Vec<String> =
      self.sched.lock().unwrap().runs.keys().cloned().collect();
    let metas = {
      let _guard = self.meta_lock.lock().unwrap();
      match names {
        Some(names) => names
          .iter()
          .filter_map(|n| self.ws().load(n).ok())
          .collect(),
        None => self.ws().list(),
      }
    };
    let mut merged = Vec::new();
    for meta in metas {
      if !meta.state.finished() || live.contains(&meta.name) {
        continue;
      }
      // git looks at each clone; a workspace git cannot read stays.
      let Ok(Some(found)) = self.ws().integrated(&meta) else {
        continue;
      };
      let _guard = self.meta_lock.lock().unwrap();
      let Ok(mut now) = self.ws().load(&meta.name) else {
        continue;
      };
      if !now.state.finished() {
        continue;
      }
      for (repo, commit) in &found {
        if let Some(r) = now.repos.iter_mut().find(|r| &r.name == repo) {
          r.merged = Some(commit.clone());
        }
      }
      now.state = State::Merged;
      if self.ws().save(&now).is_ok() {
        if let Some(s) = &now.short_name {
          self.short_names.lock().unwrap().remove(s);
        }
        merged.push(now.name.clone());
      }
    }
    Ok(Reply::Settled { merged })
  }

  /// What a folder about to be deleted takes: the size known, else
  /// measured now.
  fn freed(&self, name: &str, folder: &Path) -> u64 {
    self
      .sizes
      .last(name)
      .unwrap_or_else(|| workspace::disk_usage(folder))
  }

  /// The user's shell in a workspace folder, on the user's terminal;
  /// returns when it ends.
  fn shell(&self, name: &str) -> Result<Reply> {
    if !self.setup.exec.iter().any(|p| p == "shell") {
      bail!("starting a shell is switched off ([sandbox] exec)");
    }
    let meta = {
      let _guard = self.meta_lock.lock().unwrap();
      self.ws().load(name)?
    };
    let path = self.ws().path(&meta.name)?;
    if !path.is_dir() {
      bail!("the folder of `{name}` is gone");
    }
    shell_on_terminal(&path)?;
    Ok(Reply::ShellDone { path })
  }

  fn start(
    self: &Arc<Self>,
    name: &str,
    task: &str,
    model: Option<String>,
  ) -> Result<Reply> {
    if task.trim().is_empty() {
      bail!("the task is empty");
    }
    let model = model
      .filter(|m| !m.trim().is_empty())
      .unwrap_or_else(|| self.default_model());
    workspace::validate_model(&model)?;
    let queued = {
      let _guard = self.meta_lock.lock().unwrap();
      let mut meta = self.ws().load(name)?;
      if meta.state != State::Created {
        bail!(
          "`{name}` already had a helper ({}); create a new workspace",
          meta.state.name()
        );
      }
      let mut sched = self.sched.lock().unwrap();
      if sched.shutting_down {
        bail!("chook is shutting down");
      }
      let queued =
        sched.running >= self.hs().max_agents || !sched.queue.is_empty();
      sched.queue.push_back(name.to_string());
      sched.runs.insert(
        name.to_string(),
        Run {
          stop: false,
          cancelled: false,
          resume: false,
          link: None,
        },
      );
      meta.task = task.to_string();
      meta.model = Some(model.clone());
      meta.state = State::Queued;
      self.ws().save(&meta)?;
      queued
    };
    let sup = Arc::clone(self);
    let name_owned = name.to_string();
    let handle = std::thread::spawn(move || sup.run_helper(&name_owned));
    self.threads.lock().unwrap().push(handle);
    Ok(Reply::Started {
      workspace: name.to_string(),
      model,
      queued,
    })
  }

  fn info(&self, meta: Meta) -> Info {
    let base = self.ws().dir.join(&meta.name);
    let path = if meta.multi() {
      base.clone()
    } else {
      base.join(&meta.repo)
    };
    Info {
      elapsed_secs: meta.elapsed_secs(),
      path,
      log: base.join(workspace::DATA_DIR).join(workspace::LOG_FILE),
      meta,
    }
  }

  fn status(&self, name: Option<&str>) -> Result<Reply> {
    let _guard = self.meta_lock.lock().unwrap();
    let metas = match name {
      Some(name) => vec![self.ws().load(name)?],
      None => self.ws().list(),
    };
    Ok(Reply::Status {
      workspaces: metas.into_iter().map(|m| self.info(m)).collect(),
    })
  }

  fn finished_meta(&self, name: &str, what: &str) -> Result<Meta> {
    let meta = {
      let _guard = self.meta_lock.lock().unwrap();
      self.ws().load(name)?
    };
    if meta.state.active() {
      bail!(
        "the helper in `{name}` is still {}; wait for it before {what}",
        meta.state.name()
      );
    }
    if meta.state == State::Dropped {
      bail!("`{name}` was dropped; its folder is gone");
    }
    Ok(meta)
  }

  fn diff(&self, name: &str) -> Result<Reply> {
    let meta = self.finished_meta(name, "looking at its changes")?;
    let diff = self.ws().diff(&meta)?;
    let blocking = self.ws().blocking(&meta)?;
    let uncommitted = self.ws().uncommitted(&meta)?;
    let into_repos = self.ws().into_branches(&meta);
    let into = if meta.multi() {
      into_repos.first().and_then(|(_, b)| b.clone())
    } else {
      self.ws().root_branch()
    };
    Ok(Reply::Diff(DiffInfo {
      workspace: meta.name.clone(),
      diff,
      into,
      blocking,
      uncommitted,
      task: meta.task.clone(),
      model: meta.model.clone(),
      into_repos,
      multi: meta.multi(),
    }))
  }

  fn merge(&self, name: &str) -> Result<Reply> {
    let meta = self.finished_meta(name, "merging")?;
    if meta.state == State::Merged {
      bail!("`{name}` was merged already");
    }
    let merged = self.ws().merge(&meta)?;
    let complete = {
      let _guard = self.meta_lock.lock().unwrap();
      let mut meta = self.ws().load(name)?;
      for done in &merged.repos {
        if let Some(r) = meta.repos.iter_mut().find(|r| r.name == done.repo) {
          r.merged = Some(done.commit.clone());
        }
      }
      let complete = merged.failed.is_none();
      if complete {
        meta.state = State::Merged;
      }
      self.ws().save(&meta)?;
      // A merged helper cannot continue: its short name is free for a
      // new helper of this session.
      if complete && let Some(s) = &meta.short_name {
        self.short_names.lock().unwrap().remove(s);
      }
      complete
    };
    Ok(Reply::Merged {
      workspace: meta.name,
      commit: merged.commit,
      branch: merged.branch,
      files: merged.files,
      repos: merged.repos,
      failed: merged.failed,
      complete,
    })
  }

  fn delete(&self, name: &str, keep: bool) -> Result<Reply> {
    let meta = {
      let _guard = self.meta_lock.lock().unwrap();
      self.ws().load(name)?
    };
    if meta.state.active() {
      bail!(
        "the helper in `{name}` is still {}; it cannot be deleted now",
        meta.state.name()
      );
    }
    if meta.state == State::Dropped {
      bail!("`{name}` was dropped already");
    }
    let folder = self.ws().path(name)?;
    let freed = folder.is_dir().then(|| self.freed(name, &folder));
    // A copy of the work first: when it cannot be made, nothing goes.
    let kept = if keep && folder.is_dir() {
      let into = crate::config::data_dir()
        .context("this system has no data folder for the copy")?
        .join(workspace::KEPT_DIR);
      workspace::prune_kept(&into, crate::permissions::DISCARD_KEEP_DAYS);
      let dir = self
        .ws()
        .keep_copy(&meta, &into)
        .context("could not keep a copy of its work, so it was not deleted")?;
      Some(dir)
    } else {
      None
    };
    self.ws().delete(name)?;
    self.sizes.forget(name);
    let _guard = self.meta_lock.lock().unwrap();
    if meta.state == State::Created {
      // Never started (a failed spawn): nothing worth remembering.
      self.ws().registry().remove(name)?;
    } else if let Ok(mut meta) = self.ws().load(name) {
      meta.state = State::Dropped;
      self.ws().save(&meta)?;
    }
    if let Some(s) = &meta.short_name {
      self.short_names.lock().unwrap().remove(s);
    }
    Ok(Reply::Deleted {
      workspace: name.to_string(),
      freed,
      kept,
    })
  }

  /// Stops every helper and waits briefly for their threads, which record
  /// the interruption.
  fn shutdown(&self) {
    {
      let mut sched = self.sched.lock().unwrap();
      sched.shutting_down = true;
      for run in sched.runs.values_mut() {
        run.stop = true;
      }
    }
    self.wake.notify_all();
    let threads = std::mem::take(&mut *self.threads.lock().unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    for t in threads {
      while !t.is_finished() && Instant::now() < deadline {
        std::thread::sleep(POLL);
      }
      if t.is_finished() {
        let _ = t.join();
      }
    }
  }

  fn update(&self, name: &str, change: impl FnOnce(&mut Meta)) {
    let _guard = self.meta_lock.lock().unwrap();
    if let Ok(mut meta) = self.ws().load(name) {
      change(&mut meta);
      let _ = self.ws().save(&meta);
    }
  }

  fn stopped(&self, name: &str) -> bool {
    let sched = self.sched.lock().unwrap();
    sched.shutting_down || sched.runs.get(name).is_none_or(|r| r.stop)
  }

  fn cancelled(&self, name: &str) -> bool {
    let sched = self.sched.lock().unwrap();
    sched.runs.get(name).is_some_and(|r| r.cancelled)
  }

  /// Where the events of the helper in `name` go, if anywhere.
  fn relay(&self, name: &str) -> Option<Relay> {
    if !self.setup.events {
      return None;
    }
    let out = Arc::clone(&self.out);
    let workspace = name.to_string();
    Some(Box::new(move |event| {
      let _ = send(
        &out,
        &Reply::HelperEvent {
          workspace: workspace.clone(),
          event: Box::new(event),
        },
      );
    }))
  }

  /// A helper's whole life: wait for a slot, run, commit, record.
  fn run_helper(&self, name: &str) {
    // Wait for a free slot, in order.
    {
      let mut sched = self.sched.lock().unwrap();
      loop {
        if sched.shutting_down {
          sched.queue.retain(|n| n != name);
          drop(sched);
          self.update(name, |m| {
            m.state = State::Interrupted;
            m.error = Some("chook stopped before the helper started".into());
          });
          return;
        }
        if sched.runs.get(name).is_some_and(|r| r.cancelled) {
          sched.queue.retain(|n| n != name);
          sched.runs.remove(name);
          drop(sched);
          self.wake.notify_all();
          self.update(name, |m| {
            m.state = State::Interrupted;
            m.error = Some("stopped by the user before it started".into());
          });
          return;
        }
        if sched.queue.front().map(String::as_str) == Some(name)
          && sched.running < self.hs().max_agents
        {
          sched.queue.pop_front();
          sched.running += 1;
          break;
        }
        sched = self.wake.wait(sched).unwrap();
      }
    }
    // The next in line may also fit.
    self.wake.notify_all();
    let outcome = self.execute(name);
    {
      let mut sched = self.sched.lock().unwrap();
      sched.running -= 1;
      sched.runs.remove(name);
    }
    self.wake.notify_all();
    self.finish(name, outcome);
  }

  fn spec(&self, meta: &Meta, resume: bool) -> Result<LaunchSpec> {
    let root = self.ws().helper_root(meta)?;
    let data_dir = self.ws().data_path(&meta.name)?;
    std::fs::create_dir_all(&data_dir)?;
    let model = meta.model.clone().unwrap_or_default();
    workspace::validate_model(&model)?;
    let mut args: Vec<OsString> = vec!["serve".into(), "--stdio".into()];
    let switched = self.switched.lock().unwrap().clone();
    if let Some((provider, _)) = switched {
      args.push(format!("--provider={provider}").into());
    } else if let Some(url) = &self.hs().url {
      args.push(format!("--url={url}").into());
    } else if let Some(provider) = &self.hs().provider {
      args.push(format!("--provider={provider}").into());
    }
    args.push(format!("--model={model}").into());
    let mut root_arg = OsString::from("--root=");
    root_arg.push(&root);
    args.push(root_arg);
    args.push("--yes".into());
    if resume {
      args.push("--continue".into());
    }
    let mut env: Vec<(OsString, OsString)> = vec![
      (HELPER_ENV.into(), "1".into()),
      ("CHOOK_ANIMATIONS".into(), "off".into()),
      ("NO_COLOR".into(), "1".into()),
    ];
    if self.hs().question_timeout_secs > 0 {
      env.push((
        crate::team::QUESTION_ENV.into(),
        self.hs().question_timeout_secs.to_string().into(),
      ));
    }
    // Shared repositories: the helper's folders are its clones and the
    // project's own repositories it only reads.
    if let Some(folders) = self.ws().helper_folders(meta)? {
      env.push((
        crate::projects::HELPER_FOLDERS_ENV.into(),
        serde_json::to_string(&folders)?.into(),
      ));
    }
    let memory_dir = self.hs().memory_dir.clone();
    match &memory_dir {
      // The helper opens the parent's memory in its workspace's region.
      Some(dir) => {
        env.push((crate::memory::DIR_ENV.into(), dir.into()));
        env.push((
          crate::memory::session::WORKSPACE_ENV.into(),
          meta.name.clone().into(),
        ));
        // The project whose memory it shares: with several repositories
        // the helper's folder is no clone that could tell.
        env.push((
          crate::memory::session::PROJECT_ENV.into(),
          self.ws().root.clone().into(),
        ));
        // A named project keeps its memory under its name.
        if let Some(name) = &self.hs().project {
          crate::projects::validate_project_name(name)?;
          env.push((crate::projects::PROJECT_ENV.into(), name.into()));
        }
        // Its agent layer: kept across its runs under its name (the short
        // name when it has one, so `docs` stays `docs` across workspaces).
        env.push((
          crate::memory::session::AGENT_ENV.into(),
          meta.display_name().to_string().into(),
        ));
      }
      None => args.push("--no-memory".into()),
    }
    Ok(LaunchSpec {
      exe: self.exe.clone(),
      args,
      env,
      log: data_dir.join(workspace::LOG_FILE),
      root,
      data_dir,
      memory_dir,
    })
  }

  /// Runs the helper process to its end.
  fn execute(&self, name: &str) -> Outcome {
    let outcome = self.run_process(name);
    self.launcher.ended();
    outcome
  }

  fn run_process(&self, name: &str) -> Outcome {
    let meta = {
      let _guard = self.meta_lock.lock().unwrap();
      match self.ws().load(name) {
        Ok(meta) => meta,
        Err(e) => return Outcome::failed(format!("{e:#}")),
      }
    };
    let resume = self
      .sched
      .lock()
      .unwrap()
      .runs
      .get(name)
      .is_some_and(|r| r.resume);
    let spec = match self.spec(&meta, resume) {
      Ok(spec) => spec,
      Err(e) => return Outcome::failed(format!("{e:#}")),
    };
    let mut child = match self.launcher.launch(&spec) {
      Ok(child) => child,
      Err(e) => return Outcome::failed(format!("cannot start chook: {e}")),
    };
    self.update(name, |m| {
      m.state = State::Running;
      m.started = Some(Local::now());
    });
    // The task goes in as the first message, never on the command line.
    let link = Arc::new(Mutex::new(Link {
      stdin: child.stdin.take(),
      turns: 0,
      next_id: 1,
    }));
    {
      let mut l = link.lock().unwrap();
      let init = l.request(
        p::method::INITIALIZE,
        serde_json::json!({
          "protocol_version": p::PROTOCOL_VERSION,
          "client_name": "chook supervisor",
          "list_models": false,
        }),
      );
      let first = first_message(self.ws(), &meta, resume);
      if init.and_then(|()| l.send(&first)).is_err() {
        l.stdin = None;
      }
    }
    if let Some(run) = self.sched.lock().unwrap().runs.get_mut(name) {
      run.link = Some(Arc::clone(&link));
    }
    let reader = child.stdout.take().map(|stdout| {
      let link = Arc::clone(&link);
      let relay = self.relay(name);
      std::thread::spawn(move || follow(stdout, &link, relay))
    });
    let deadline =
      Instant::now() + Duration::from_secs(self.hs().timeout_secs.max(1));
    let status = loop {
      match child.try_wait() {
        Ok(Some(status)) => break Some(status),
        Ok(None) => {}
        Err(_) => break None,
      }
      if self.stopped(name) {
        let _ = child.kill();
        let _ = child.wait();
        return Outcome {
          state: State::Interrupted,
          summary: None,
          error: Some(if self.cancelled(name) {
            "stopped by the user".into()
          } else {
            "stopped when chook ended".into()
          }),
        };
      }
      if Instant::now() >= deadline {
        let _ = child.kill();
        let _ = child.wait();
        let mins = self.hs().timeout_secs.div_ceil(60);
        return Outcome {
          state: State::Timeout,
          summary: None,
          error: Some(format!("stopped after {mins} min (subagent_timeout)")),
        };
      }
      std::thread::sleep(POLL);
    };
    link.lock().unwrap().stdin = None;
    let followed = reader.and_then(|r| r.join().ok()).unwrap_or_default();
    let answer = followed.answer.trim().to_string();
    let summary = (!answer.is_empty()).then(|| clip(&answer, SUMMARY_LIMIT));
    match status {
      Some(s) if s.success() && followed.error.is_none() => Outcome {
        state: State::Done,
        summary,
        error: None,
      },
      Some(s) if s.success() => Outcome {
        state: State::Failed,
        summary,
        error: followed.error.map(|e| clip(&e, 300)),
      },
      other => Outcome {
        state: State::Failed,
        summary,
        error: Some(format!(
          "{}{}",
          match other {
            Some(s) => format!("chook exited with {s}"),
            None => "lost track of the helper process".into(),
          },
          last_error(&spec.log)
            .map(|e| format!(": {e}"))
            .unwrap_or_default()
        )),
      },
    }
  }

  /// Commits what the helper changed and records the outcome.
  fn finish(&self, name: &str, outcome: Outcome) {
    let meta = {
      let _guard = self.meta_lock.lock().unwrap();
      self.ws().load(name).ok()
    };
    let Some(meta) = meta else { return };
    // The subject says what the change does: the helper's own line, else
    // its task; never a later message to it (see commit_message).
    let mut pending = self.ws().changed_files(&meta).unwrap_or_default();
    pending.extend(self.ws().uncommitted(&meta).unwrap_or_default());
    pending.sort();
    pending.dedup();
    let previous = self.ws().branch_subject(&meta);
    let message = workspace::commit_message(
      &meta,
      outcome.summary.as_deref(),
      previous.as_deref(),
      &pending,
      (outcome.state != State::Done).then_some(outcome.state),
    );
    let commit_error = self.ws().commit_changes(&meta, &message).err();
    let files = self.ws().changed_files(&meta).ok().map(|f| f.len());
    let lock = lock_line(&self.ws().data_path(name).unwrap_or_default());
    self.update(name, |m| {
      m.state = outcome.state;
      m.finished = Some(Local::now());
      m.summary = outcome.summary;
      m.error = match (outcome.error, commit_error) {
        (Some(e), _) => Some(e),
        (None, Some(c)) => {
          Some(format!("committing its changes failed: {c:#}"))
        }
        (None, None) => None,
      };
      if m.error.is_some() && m.state == State::Done {
        m.state = State::Failed;
      }
      m.files_changed = files;
      m.lock = lock;
    });
  }
}

/// The helper's first message: its task, or the message it was resumed
/// with. A helper that reads some repositories where they are has no
/// workspace folder it could read its instruction file from, so that
/// text comes in front of its task (once: a resumed helper has it in
/// its conversation).
fn first_message(ws: &Workspaces, meta: &Meta, resume: bool) -> String {
  let text = meta.last_task.as_deref().unwrap_or(&meta.task);
  if resume || !meta.has_shared() {
    return text.to_string();
  }
  let notes = ws
    .path(&meta.name)
    .ok()
    .and_then(|p| {
      std::fs::read_to_string(p.join(workspace::INSTRUCTIONS_FILE)).ok()
    })
    .unwrap_or_default();
  if notes.trim().is_empty() {
    return text.to_string();
  }
  format!("{}\n\n# Your task\n\n{text}", notes.trim())
}

struct Outcome {
  state: State,
  summary: Option<String>,
  error: Option<String>,
}

impl Outcome {
  fn failed(error: String) -> Outcome {
    Outcome {
      state: State::Failed,
      summary: None,
      error: Some(error),
    }
  }
}

fn clip(text: &str, max: usize) -> String {
  if text.len() <= max {
    return text.to_string();
  }
  let mut end = max;
  while !text.is_char_boundary(end) {
    end -= 1;
  }
  format!("{}\n[… cut after {max} bytes]", &text[..end])
}

/// The last `error:` line of a helper's log.
fn last_error(log: &Path) -> Option<String> {
  let text = std::fs::read_to_string(log).ok()?;
  text
    .lines()
    .rev()
    .find_map(|l| l.strip_prefix("error: "))
    .map(|e| clip(e.trim(), 300))
}

/// Most bytes of text that go to the editor.
const EDIT_LIMIT: usize = 4 * 1024 * 1024;

/// Runs the editor with the terminal as its stdin, stdout and stderr, in
/// the parent's process group, which is the one in the foreground: the
/// supervisor's own group is in the background, where reading the
/// terminal or switching it to raw mode would stop the editor.
#[cfg(unix)]
fn edit_on_terminal(editor: &str, text: &str) -> Result<crate::editor::Edited> {
  use std::os::unix::process::CommandExt;
  let tty = std::fs::OpenOptions::new()
    .read(true)
    .write(true)
    .open("/dev/tty")
    .context("there is no terminal for the editor")?;
  // SAFETY: getppid and getpgid only read process information.
  let group = unsafe { libc::getpgid(libc::getppid()) };
  crate::editor::edit_with(editor, text, |cmd| {
    cmd
      .stdin(Stdio::from(tty.try_clone()?))
      .stdout(Stdio::from(tty.try_clone()?))
      .stderr(Stdio::from(tty.try_clone()?));
    if group > 0 {
      cmd.process_group(group);
    }
    Ok(())
  })
}

/// Windows: the editor on the console, like the shell (see
/// [`console_stdio`]); the supervisor's own stdin and stdout are its pipes
/// to chook.
#[cfg(windows)]
fn edit_on_terminal(editor: &str, text: &str) -> Result<crate::editor::Edited> {
  crate::editor::edit_with(editor, text, console_stdio)
}

#[cfg(not(any(unix, windows)))]
fn edit_on_terminal(editor: &str, text: &str) -> Result<crate::editor::Edited> {
  crate::editor::edit(editor, text)
}

/// Connects `cmd` to the console: stdin to `CONIN$`, stdout and stderr to
/// `CONOUT$`. Both are opened for reading and writing: a program asks the
/// console where its cursor is and how its input is set up through these
/// handles, and that needs read access. With write access only, cmd.exe
/// got no answer and wrote its prompt and its echo over earlier lines.
#[cfg(windows)]
fn console_stdio(cmd: &mut Command) -> std::io::Result<()> {
  let open = |name: &str| {
    std::fs::OpenOptions::new()
      .read(true)
      .write(true)
      .open(name)
  };
  cmd
    .stdin(Stdio::from(open("CONIN$")?))
    .stdout(Stdio::from(open("CONOUT$")?))
    .stderr(Stdio::from(open("CONOUT$")?));
  Ok(())
}

/// The user's own shell (`$SHELL`, else `/bin/sh`) in `dir`, on the
/// terminal, in the foreground process group like the editor (see
/// [`edit_on_terminal`]). Never a terminal emulator.
#[cfg(unix)]
fn shell_on_terminal(dir: &Path) -> Result<()> {
  use std::os::unix::process::CommandExt;
  let tty = std::fs::OpenOptions::new()
    .read(true)
    .write(true)
    .open("/dev/tty")
    .context("there is no terminal for a shell")?;
  let shell = std::env::var_os("SHELL")
    .filter(|s| !s.is_empty())
    .unwrap_or_else(|| "/bin/sh".into());
  // SAFETY: getppid and getpgid only read process information.
  let group = unsafe { libc::getpgid(libc::getppid()) };
  let mut cmd = Command::new(&shell);
  cmd
    .current_dir(dir)
    .stdin(Stdio::from(tty.try_clone()?))
    .stdout(Stdio::from(tty.try_clone()?))
    .stderr(Stdio::from(tty));
  if group > 0 {
    cmd.process_group(group);
  }
  cmd
    .status()
    .with_context(|| format!("cannot start {}", Path::new(&shell).display()))?;
  Ok(())
}

/// Windows: `%COMSPEC%` (else `cmd.exe`) in `dir`, on the console.
#[cfg(windows)]
fn shell_on_terminal(dir: &Path) -> Result<()> {
  let shell = std::env::var_os("COMSPEC")
    .filter(|s| !s.is_empty())
    .unwrap_or_else(|| "cmd.exe".into());
  let mut cmd = Command::new(&shell);
  cmd.current_dir(dir);
  console_stdio(&mut cmd).context("there is no console for a shell")?;
  cmd
    .status()
    .with_context(|| format!("cannot start {}", Path::new(&shell).display()))?;
  Ok(())
}

#[cfg(not(any(unix, windows)))]
fn shell_on_terminal(_dir: &Path) -> Result<()> {
  bail!("starting a shell is not supported on this system")
}

/// Keeps a login: the key in the key store, the settings in the user
/// config. Everything is checked first.
fn save_login(req: &crate::login::SaveLogin) -> Result<Reply> {
  crate::keystore::check_name(&req.provider)
    .map_err(|why| anyhow!("bad provider name: {why}"))?;
  if let Some(url) = &req.url {
    crate::login::check_url(url).map_err(|why| anyhow!("bad url: {why}"))?;
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
      bail!("bad url");
    }
  }
  if let Some(model) = &req.model {
    workspace::validate_model(model)?;
  }
  if req.key.trim().is_empty()
    || req.key.len() > 8192
    || req.key.chars().any(char::is_control)
  {
    bail!("bad key");
  }
  let file = crate::config::load_file_config()?;
  let store = crate::keystore::Store::from_config(&file);
  let path = crate::config::config_path();
  let messages =
    crate::login::save_login_now(&store, path.as_deref(), &file, req)?;
  Ok(Reply::LoginSaved { messages })
}

/// Appends a permanent rule to the user config, after checking it.
fn add_rule(class: &str, glob: Option<&str>, policy: &str) -> Result<Reply> {
  use crate::permissions::{Policy, Source, parse_rule};
  let policy = Policy::parse(policy)
    .ok_or_else(|| anyhow!("unknown policy `{policy}`"))?;
  let text = match glob {
    Some(g) => format!("{class}:{g}"),
    None => class.to_string(),
  };
  if let Some(g) = glob
    && g.split(['/', '\\']).any(|c| c == "..")
  {
    bail!("`..` is not allowed in a rule");
  }
  let rule = parse_rule(
    &text,
    policy,
    Source::Session,
    crate::paths::home_dir().as_deref(),
  )
  .map_err(|e| anyhow!("{e}"))?;
  let path =
    crate::config::config_path().context("this system has no config folder")?;
  let already = !crate::config::add_rule_at(&path, &rule)?;
  Ok(Reply::RuleAdded {
    rule: rule.as_toml(),
    file: path,
    already,
  })
}

/// Adds a command's rule to `[run] network_commands` of the user config.
fn add_network_command(glob: &str) -> Result<Reply> {
  let path =
    crate::config::config_path().context("this system has no config folder")?;
  let already = !crate::config::add_network_command_at(&path, glob)?;
  Ok(Reply::RuleAdded {
    rule: format!(
      "network_commands += \"{}\"",
      crate::run::cmdline::normalize_glob(glob)
    ),
    file: path,
    already,
  })
}

/// Sets the mode new sessions start in.
fn set_default_mode(mode: &str) -> Result<Reply> {
  let path =
    crate::config::config_path().context("this system has no config folder")?;
  crate::config_edit::apply(
    &path,
    &[("permissions.mode".to_string(), Some(mode.to_string()))],
  )?;
  Ok(Reply::RuleAdded {
    rule: format!("mode = \"{mode}\""),
    file: path,
    already: false,
  })
}

/// The user's own instruction file, as the instruction editor reads it.
fn read_instructions() -> Result<Reply> {
  let path = crate::instruction_files::global_path()
    .context("this system has no config folder")?;
  Ok(Reply::Instructions {
    file: crate::instruction_files::read_state(&path),
  })
}

/// The local model for meaning search, for a locked session: downloaded
/// in a thread of its own (once per supervisor), so the other requests
/// do not wait for it.
fn fetch_model() -> Result<Reply> {
  use std::sync::atomic::{AtomicBool, Ordering};
  static STARTED: AtomicBool = AtomicBool::new(false);
  let data =
    crate::config::data_dir().context("this system has no data folder")?;
  let dir = crate::memory::dir(&data);
  let spec = crate::memory::embed::LOCAL_MODEL;
  if crate::memory::embed::model_present(&dir, &spec)
    || STARTED.swap(true, Ordering::SeqCst)
  {
    return Ok(Reply::ModelFetching {});
  }
  std::thread::Builder::new()
    .name("chook-fetch-model".into())
    .spawn(move || {
      if let Err(e) =
        crate::memory::embed::fetch_model(&dir, &spec, &mut |_, _| {})
      {
        crate::trace::event(|| format!("fetching the local model: {e:#}"));
        STARTED.store(false, Ordering::SeqCst);
      }
    })?;
  Ok(Reply::ModelFetching {})
}

/// The daily look for a newer release, for a locked session, and with
/// `stage` its download in the background.
fn check_update(stage: bool) -> Result<Reply> {
  use crate::updates;
  let data =
    crate::config::data_dir().context("this system has no data folder")?;
  let latest = updates::refresh_blocking(
    &data,
    updates::current_version(),
    &updates::Source::from_env().latest_url(),
  )?;
  let install = updates::Install::detect();
  if stage
    && install.automatic()
    && let Some(release) = &latest
  {
    updates::stage_in_background(data, install, release.version.clone());
  }
  Ok(Reply::Update { latest })
}

/// Saves the user's own instruction file over `revision`, sealed again.
fn write_instructions(text: &str, revision: &str) -> Result<Reply> {
  use crate::instruction_files::{Written, global_path, write_checked};
  let path = global_path().context("this system has no config folder")?;
  Ok(match write_checked(&path, text, revision, true)? {
    Written::Saved(file) => Reply::InstructionsWritten { saved: true, file },
    Written::Conflict(file) => {
      Reply::InstructionsWritten { saved: false, file }
    }
  })
}

/// How the helper says it was confined, from its startup line
/// (`agent mode · root ... · Landlock fully enforced (ABI 7)`, or
/// `AppContainer fully enforced (...)` on Windows).
/// Why `path` may not be attached from outside the project, if it may
/// not: it looks like it holds secrets.
pub fn attachment_refused(path: &Path) -> Option<String> {
  const PRIVATE_DIRS: [&str; 8] = [
    ".ssh",
    ".gnupg",
    ".aws",
    ".azure",
    ".kube",
    ".docker",
    ".password-store",
    ".netrc",
  ];
  let shown = path.display().to_string();
  let names: Vec<String> = path
    .components()
    .map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase())
    .collect();
  if names.iter().any(|n| PRIVATE_DIRS.contains(&n.as_str())) {
    return Some(format!("`{shown}` is in a folder of keys or logins"));
  }
  let name = names.last().map(String::as_str).unwrap_or("");
  if crate::sandbox::is_secret(name) {
    return Some(format!("`{shown}` looks like it holds secrets"));
  }
  // The config file, the keys next to it, the key store, the data
  // folder (conversations, the memory, the audit log).
  let config = crate::config::config_path();
  let own = [
    config.clone(),
    config.and_then(|p| p.parent().map(|d| d.join("keys"))),
    crate::keystore::default_dir(),
    crate::config::data_dir(),
  ];
  for dir in own.into_iter().flatten() {
    let dir = crate::paths::canonical(&dir).unwrap_or(dir);
    if path.starts_with(&dir) {
      return Some(format!("`{shown}` is one of chook's own files"));
    }
  }
  None
}

/// `read_file`: one file the user attached from outside the project.
fn read_attachment(path: &Path) -> Result<Reply> {
  let (name, bytes) = read_outside(path)?;
  Ok(Reply::FileRead {
    name,
    data: crate::attach::encode_base64(&bytes),
  })
}

/// Reads a file the user attached from outside the project, with the
/// checks of the supervisor's `read_file`: its name and bytes.
pub fn read_outside(path: &Path) -> Result<(String, Vec<u8>)> {
  if !path.is_absolute() {
    bail!("the path must be absolute");
  }
  let real = crate::paths::canonical(path)
    .with_context(|| format!("cannot find {}", path.display()))?;
  for p in [path, real.as_path()] {
    if let Some(why) = attachment_refused(p) {
      bail!("{why}; chook does not attach it");
    }
  }
  let meta = std::fs::metadata(&real)?;
  if !meta.is_file() {
    bail!("{} is not a file", path.display());
  }
  let bytes = crate::engine::read_limited(&real)
    .with_context(|| format!("cannot read {}", path.display()))?;
  if crate::attach::sniff(&bytes) == crate::attach::Sniffed::Other {
    bail!("{} is not an image, a PDF or a text file", path.display());
  }
  let name = path
    .file_name()
    .map(|n| n.to_string_lossy().to_string())
    .unwrap_or_else(|| "file".into());
  Ok((name, bytes))
}

fn lock_line(data_dir: &Path) -> Option<String> {
  let text =
    std::fs::read_to_string(data_dir.join(workspace::LOG_FILE)).ok()?;
  let line = text.lines().find(|l| l.starts_with("agent mode"))?;
  line
    .split(" · ")
    .find(|p| p.starts_with("Landlock") || p.starts_with("AppContainer"))
    .map(str::to_string)
}

// The parent's side.

/// The parent's connection to its supervisor. Requests are answered in
/// order, one at a time.
/// Where the parent puts the helpers' relayed events: the workspace and
/// the event.
pub type EventSink = Arc<dyn Fn(String, p::Event) + Send + Sync>;

pub struct Client {
  /// None in a confined copy on Windows, whose warden started the
  /// supervisor (see `appcontainer.rs`).
  child: Option<Child>,
  stdin: Option<Box<dyn Write + Send>>,
  /// Read directly until the reader thread takes it over.
  stdout: Option<BufReader<Box<dyn std::io::Read + Send>>>,
  /// The raw pipe handles (as numbers, for `Send`), for handing them to
  /// a confined copy.
  #[cfg(windows)]
  pipes: Option<(usize, usize)>,
  /// The replies, from the reader thread, which sorts out the relayed
  /// helper events.
  replies: Option<std::sync::mpsc::Receiver<String>>,
  /// Setup has been answered: later lines may carry events.
  ready: bool,
  sink: Arc<Mutex<Option<EventSink>>>,
}

impl Client {
  /// Starts `chook __supervisor` and hands it `setup`. Must run before the
  /// Landlock lock (which forbids starting programs). The supervisor gets
  /// its own process group, so Ctrl+C in the terminal stops the answer but
  /// not the helpers.
  pub fn spawn(setup: &Setup) -> Result<(Client, Reply)> {
    let exe = std::env::current_exe().context("cannot find chook itself")?;
    let mut cmd = Command::new(exe);
    cmd
      .arg(ARG)
      .stdin(Stdio::piped())
      .stdout(Stdio::piped())
      .stderr(Stdio::null());
    #[cfg(unix)]
    {
      use std::os::unix::process::CommandExt;
      cmd.process_group(0);
    }
    #[cfg(windows)]
    {
      use std::os::windows::process::CommandExt;
      // CREATE_NEW_PROCESS_GROUP: Ctrl+C is not passed on.
      cmd.creation_flags(0x0000_0200);
    }
    let mut child =
      cmd.spawn().context("cannot start the helper supervisor")?;
    let stdin = child.stdin.take().expect("piped");
    let stdout = child.stdout.take().expect("piped");
    #[cfg(windows)]
    let pipes = {
      use std::os::windows::io::AsRawHandle;
      Some((
        stdin.as_raw_handle() as usize,
        stdout.as_raw_handle() as usize,
      ))
    };
    let mut client = Client {
      child: Some(child),
      stdin: Some(Box::new(stdin)),
      stdout: Some(BufReader::new(Box::new(stdout))),
      #[cfg(windows)]
      pipes,
      replies: None,
      ready: false,
      sink: Arc::new(Mutex::new(None)),
    };
    let line = serde_json::to_string(setup)?;
    let ready = client.exchange(&line)?;
    client.ready = true;
    Ok((client, ready))
  }

  /// The connection a warden started and handed over (Windows, see
  /// `appcontainer.rs`): the setup is answered already.
  #[cfg(windows)]
  pub fn from_pipes(stdin: std::fs::File, stdout: std::fs::File) -> Client {
    Client {
      child: None,
      stdin: Some(Box::new(stdin)),
      stdout: Some(BufReader::new(Box::new(stdout))),
      pipes: None,
      replies: None,
      ready: true,
      sink: Arc::new(Mutex::new(None)),
    }
  }

  /// The pipe handles, for a confined copy to inherit.
  #[cfg(windows)]
  pub fn pipes(&self) -> Option<(usize, usize)> {
    self
      .pipes
      .filter(|_| self.stdin.is_some() && self.stdout.is_some())
  }

  /// Closes this process's ends of the pipes once a confined copy has
  /// its own: the supervisor stops when the copy's close.
  #[cfg(windows)]
  pub fn release_pipes(&mut self) {
    self.stdin = None;
    self.stdout = None;
    self.pipes = None;
  }

  /// Waits up to `limit` for the supervisor process to end.
  pub fn wait_exit(&mut self, limit: Duration) {
    let Some(child) = self.child.as_mut() else {
      return;
    };
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline {
      if !matches!(child.try_wait(), Ok(None)) {
        return;
      }
      std::thread::sleep(POLL);
    }
  }

  /// Where relayed helper events go (asked for with `events` in the
  /// setup).
  pub fn set_event_sink(&mut self, sink: EventSink) {
    *self.sink.lock().unwrap() = Some(sink);
  }

  /// The next reply line. After the setup, a thread reads the
  /// supervisor's output: it passes events to the sink and replies to
  /// here. It starts with the first request after the setup, which comes
  /// after the Landlock lock (threads started before it would not be
  /// covered by it).
  fn read_reply(&mut self) -> Option<String> {
    if !self.ready {
      let mut answer = String::new();
      let stdout = self.stdout.as_mut()?;
      return (stdout.read_line(&mut answer).unwrap_or(0) > 0)
        .then_some(answer);
    }
    if self.replies.is_none() {
      let mut stdout = self.stdout.take()?;
      let sink = Arc::clone(&self.sink);
      let (tx, rx) = std::sync::mpsc::channel();
      std::thread::spawn(move || {
        loop {
          let mut line = String::new();
          if stdout.read_line(&mut line).unwrap_or(0) == 0 {
            break;
          }
          if line.starts_with(r#"{"type":"helper_event""#)
            && let Ok(Reply::HelperEvent { workspace, event }) =
              serde_json::from_str::<Reply>(&line)
          {
            crate::trace::event(|| {
              format!("client event: {}", crate::trace::clip(&line, 200))
            });
            let sink = sink.lock().unwrap().clone();
            if let Some(sink) = sink {
              sink(workspace, *event);
            }
            crate::trace::event(|| "client event passed on".to_string());
            continue;
          }
          crate::trace::event(|| {
            format!("client reply: {}", crate::trace::clip(&line, 200))
          });
          if tx.send(line).is_err() {
            break;
          }
        }
      });
      self.replies = Some(rx);
    }
    self.replies.as_ref()?.recv().ok()
  }

  fn exchange(&mut self, line: &str) -> Result<Reply> {
    crate::trace::event(|| {
      format!("client call: {}", crate::trace::clip(line, 200))
    });
    let stdin = self
      .stdin
      .as_mut()
      .ok_or_else(|| anyhow!("the helper supervisor has stopped"))?;
    writeln!(stdin, "{line}")
      .and_then(|_| stdin.flush())
      .map_err(|_| anyhow!("the helper supervisor has stopped"))?;
    let Some(answer) = self.read_reply() else {
      bail!("the helper supervisor has stopped");
    };
    serde_json::from_str(&answer).context("bad answer from the supervisor")
  }

  /// Sends a request; an error reply becomes `Err`.
  pub fn call(&mut self, request: &Request) -> Result<Reply> {
    let line = serde_json::to_string(request)?;
    match self.exchange(&line)? {
      Reply::Error { message } => Err(anyhow!(message)),
      reply => Ok(reply),
    }
  }

  /// Ctrl+G: the edited text, or why the input stays as it was.
  pub fn run_editor(&mut self, text: &str) -> Result<Result<String, String>> {
    match self.call(&Request::RunEditor {
      text: text.to_string(),
    })? {
      Reply::Edited {
        text: Some(text), ..
      } => Ok(Ok(text)),
      Reply::Edited { note, .. } => Ok(Err(
        note.unwrap_or_else(|| "your input is unchanged".into()),
      )),
      _ => bail!("unexpected answer from the supervisor"),
    }
  }

  /// `/screenshot`: the PNG, or None when the user cancelled.
  pub fn screenshot(&mut self, area: bool) -> Result<Option<Vec<u8>>> {
    match self.call(&Request::Screenshot { area })? {
      Reply::Screenshot { data: Some(d) } => {
        Ok(Some(crate::attach::decode_base64(&d)?))
      }
      Reply::Screenshot { data: None } => Ok(None),
      _ => bail!("unexpected answer from the supervisor"),
    }
  }

  /// A file the user attached from outside the project: its name and
  /// bytes.
  pub fn read_file(&mut self, path: &Path) -> Result<(String, Vec<u8>)> {
    match self.call(&Request::ReadFile {
      path: path.to_path_buf(),
    })? {
      Reply::FileRead { name, data } => {
        Ok((name, crate::attach::decode_base64(&data)?))
      }
      _ => bail!("unexpected answer from the supervisor"),
    }
  }

  /// The daily look for a newer release (see [`crate::updates`]): the
  /// newer release, if there is one; with `stage` also downloaded in the
  /// background.
  pub fn check_update(
    &mut self,
    stage: bool,
  ) -> Result<Option<crate::updates::Release>> {
    match self.call(&Request::CheckUpdate { stage })? {
      Reply::Update { latest } => Ok(latest),
      _ => bail!("unexpected answer from the supervisor"),
    }
  }

  /// Has the local model downloaded, in the background (see
  /// [`Request::FetchModel`]).
  /// `web_fetch`: one address (see [`crate::web::net`]).
  pub fn web_fetch(
    &mut self,
    req: &crate::web::net::Request,
  ) -> Result<crate::web::net::Response> {
    match self.call(&Request::WebFetch {
      url: req.url.clone(),
      etag: req.etag.clone(),
      last_modified: req.last_modified.clone(),
    })? {
      Reply::WebFetched(r) => Ok(r),
      other => bail!("unexpected answer from the supervisor: {other:?}"),
    }
  }

  /// `web_search`: the search service of the setup.
  pub fn web_search(
    &mut self,
    query: &str,
    limit: usize,
  ) -> Result<Vec<crate::web::search::Hit>> {
    match self.call(&Request::WebSearch {
      query: query.to_string(),
      limit: Some(limit),
    })? {
      Reply::WebSearched { hits } => Ok(hits),
      other => bail!("unexpected answer from the supervisor: {other:?}"),
    }
  }

  pub fn fetch_model(&mut self) -> Result<()> {
    match self.call(&Request::FetchModel {})? {
      Reply::ModelFetching {} => Ok(()),
      _ => bail!("unexpected answer from the supervisor"),
    }
  }

  /// Keeps a login; the lines say what was done.
  pub fn save_login(
    &mut self,
    req: &crate::login::SaveLogin,
  ) -> Result<Vec<String>> {
    match self.call(&Request::SaveLogin {
      provider: req.provider.clone(),
      url: req.url.clone(),
      model: req.model.clone(),
      key: req.key.clone(),
      make_default: req.make_default,
    })? {
      Reply::LoginSaved { messages } => Ok(messages),
      _ => bail!("unexpected answer from the supervisor"),
    }
  }

  /// `use_provider`: provider `name` of the user config as it is now,
  /// with its key; helpers start with it from now on.
  pub fn use_provider(
    &mut self,
    name: &str,
    model: Option<&str>,
  ) -> Result<crate::config::Provider> {
    match self.call(&Request::UseProvider {
      provider: name.to_string(),
      model: model.map(str::to_string),
    })? {
      Reply::Provider { provider } => Ok(*provider),
      _ => bail!("unexpected answer from the supervisor"),
    }
  }

  /// Appends a rule to the user config: (the rule as written, the file,
  /// whether it was there already).
  pub fn add_rule(
    &mut self,
    rule: &crate::permissions::Rule,
  ) -> Result<(String, PathBuf, bool)> {
    match self.call(&Request::AddRule {
      class: rule.class.name().to_string(),
      glob: rule.glob.clone(),
      policy: rule.policy.name().to_string(),
    })? {
      Reply::RuleAdded {
        rule,
        file,
        already,
      } => Ok((rule, file, already)),
      _ => bail!("unexpected answer from the supervisor"),
    }
  }

  /// Adds `glob` to `[run] network_commands` of the user config: (what
  /// was added, the file, whether it was there already).
  pub fn add_network_command(
    &mut self,
    glob: &str,
  ) -> Result<(String, PathBuf, bool)> {
    match self.call(&Request::AddNetworkCommand {
      glob: glob.to_string(),
    })? {
      Reply::RuleAdded {
        rule,
        file,
        already,
      } => Ok((rule, file, already)),
      _ => bail!("unexpected answer from the supervisor"),
    }
  }

  /// Sets `[permissions] mode` of the user config: the file.
  pub fn set_default_mode(&mut self, mode: &str) -> Result<PathBuf> {
    match self.call(&Request::SetDefaultMode {
      mode: mode.to_string(),
    })? {
      Reply::RuleAdded { file, .. } => Ok(file),
      _ => bail!("unexpected answer from the supervisor"),
    }
  }

  /// Asks the supervisor to stop its helpers and exit, and waits a little
  /// for it.
  pub fn shutdown(&mut self) {
    if self.stdin.is_some() {
      let _ =
        self.exchange(&serde_json::to_string(&Request::Shutdown).unwrap());
    }
    self.stdin = None;
    self.wait_exit(Duration::from_secs(12));
  }
}

impl Drop for Client {
  fn drop(&mut self) {
    self.shutdown();
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn queued_messages_settle_their_sends() {
    let injected = |ids: Vec<u64>, new_turn: bool| p::Event::MessageInjected {
      ids,
      text: "x".into(),
      step: 1,
      new_turn,
    };
    // Two went into the running turn: both settled, its end settles its
    // own message.
    assert_eq!(sends_done(&injected(vec![1, 2], false)), Some(2));
    // Three started a turn of their own, whose end settles one of them.
    assert_eq!(sends_done(&injected(vec![3, 4, 5], true)), Some(2));
    assert_eq!(sends_done(&injected(vec![6], true)), Some(0));
    let back = p::Event::QueuedMessageWithdrawn {
      id: 7,
      text: "x".into(),
      reason: None,
    };
    assert_eq!(sends_done(&back), Some(1));
    assert_eq!(sends_done(&p::Event::ToolsFinished), None);
  }

  #[test]
  fn requests_round_trip_as_json_lines() {
    let requests = [
      Request::CreateWorkspace {
        task: "fix it".into(),
        name_hint: Some("fix".into()),
        short_name: Some("fix".into()),
        repos: Some(vec!["api".into(), "web".into()]),
        shared: Some(vec!["web".into()]),
        session: Some("20261128-1".into()),
      },
      Request::Settle {
        workspaces: Some(vec!["p-fix".into()]),
      },
      Request::Resume {
        workspace: "p-fix".into(),
        text: "and the tests".into(),
        model: None,
        short_name: Some("fix".into()),
      },
      Request::Inspect {
        workspace: None,
        files: true,
      },
      Request::Prune { stale_days: None },
      Request::Prune {
        stale_days: Some(14),
      },
      Request::Usage { budget_ms: 150 },
      Request::Shell {
        workspace: "p-fix".into(),
      },
      Request::HelperMessage {
        workspace: "p-fix".into(),
        text: "also the docs".into(),
      },
      Request::CancelHelper {
        workspace: "p-fix".into(),
      },
      Request::CancelHelpers {
        workspaces: vec!["p-fix".into(), "p-docs".into()],
      },
      Request::HelperReply {
        workspace: "p-fix".into(),
        id: 3,
        text: "Answer from the orchestrator: cents".into(),
      },
      Request::HelperNotice {
        workspace: "p-fix".into(),
        text: "web claims lib.rs too".into(),
      },
      Request::StartAgent {
        workspace: "p-fix".into(),
        task: "fix it".into(),
        model: None,
      },
      Request::Status { workspace: None },
      Request::Diff {
        workspace: "p-fix".into(),
      },
      Request::Merge {
        workspace: "p-fix".into(),
      },
      Request::Delete {
        workspace: "p-fix".into(),
        keep: false,
      },
      Request::Delete {
        workspace: "p-fix".into(),
        keep: true,
      },
      Request::RunEditor {
        text: "draft\nmore".into(),
      },
      Request::Screenshot { area: true },
      Request::ReadFile {
        path: "/home/me/Downloads/plot.png".into(),
      },
      Request::SaveLogin {
        provider: "gw".into(),
        url: Some("https://gw.example/v1".into()),
        model: None,
        key: "sk-x".into(),
        make_default: true,
      },
      Request::UseProvider {
        provider: "gw".into(),
        model: Some("gemini".into()),
      },
      Request::AddRule {
        class: "edit".into(),
        glob: Some("src/main.rs".into()),
        policy: "allow".into(),
      },
      Request::AddNetworkCommand {
        glob: "git clone*".into(),
      },
      Request::SetDefaultMode {
        mode: "yolo".into(),
      },
      Request::ReadInstructions {},
      Request::WriteInstructions {
        text: "Answer in German.\n".into(),
        revision: "0-cbf29ce484222325".into(),
      },
      Request::CheckUpdate { stage: true },
      Request::FetchModel {},
      Request::WebFetch {
        url: "https://docs.rs/".into(),
        etag: Some("\"v1\"".into()),
        last_modified: None,
      },
      Request::WebSearch {
        query: "hen roost".into(),
        limit: Some(5),
      },
      Request::Shutdown,
    ];
    for r in requests {
      let line = serde_json::to_string(&r).unwrap();
      assert!(!line.contains('\n'));
      assert_eq!(serde_json::from_str::<Request>(&line).unwrap(), r);
    }
    let line = r#"{"op":"status"}"#;
    assert_eq!(
      serde_json::from_str::<Request>(line).unwrap(),
      Request::Status { workspace: None }
    );
    // A prune from an older parent (no fields) is the plain prune.
    assert_eq!(
      serde_json::from_str::<Request>(r#"{"op":"prune"}"#).unwrap(),
      Request::Prune { stale_days: None }
    );
  }

  #[test]
  fn anything_else_is_not_a_request() {
    for line in [
      r#"{"op":"run","command":"rm -rf /"}"#,
      r#"{"op":"shell"}"#,
      r#"{"task":"x"}"#,
      "not json",
    ] {
      assert!(serde_json::from_str::<Request>(line).is_err(), "{line}");
    }
  }

  #[test]
  fn web_requests_carry_an_address_or_a_query_and_nothing_else() {
    for line in [
      // No other fields: a proxy, a resolver, a header, a file.
      r#"{"op":"web_fetch","url":"https://a.example/","proxy":"x"}"#,
      r#"{"op":"web_fetch","url":"https://a.example/","allow_private":true}"#,
      r#"{"op":"web_search","query":"x","endpoint":"http://10.0.0.1/"}"#,
      r#"{"op":"web_search","query":"x","key":"k"}"#,
      r#"{"op":"web_fetch"}"#,
    ] {
      assert!(serde_json::from_str::<Request>(line).is_err(), "{line}");
    }
  }

  /// A supervisor without helpers, for the requests that need none.
  fn bare(web: Option<WebSetup>) -> (tempfile::TempDir, Arc<Supervisor>) {
    let dir = tempfile::tempdir().unwrap();
    let setup = Setup {
      root: dir.path().to_path_buf(),
      helpers: None,
      exec: Vec::new(),
      events: false,
      web,
    };
    let out: Out = Arc::new(Mutex::new(std::io::stdout()));
    (dir, Arc::new(Supervisor::new(setup, out).unwrap()))
  }

  #[test]
  fn web_fetches_are_checked_by_the_supervisor() {
    let fetch = |url: &str| Request::WebFetch {
      url: url.into(),
      etag: None,
      last_modified: None,
    };
    let error = |r: Reply| match r {
      Reply::Error { message } => message,
      other => panic!("expected an error, got {other:?}"),
    };
    // Without web in the setup: nothing.
    let (_d, sup) = bare(None);
    assert!(
      error(sup.handle(fetch("https://example.com/"))).contains("switched off")
    );
    assert!(
      error(sup.handle(Request::WebSearch {
        query: "x".into(),
        limit: None
      }))
      .contains("no search service")
    );
    // With it: only the web, and never this computer.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (_d, sup) = bare(Some(WebSetup {
      allow_private: false,
      search: None,
    }));
    for (url, why) in [
      ("file:///etc/passwd", "only http"),
      ("http://user:pw@example.com/", "user name"),
      (
        &format!("http://127.0.0.1:{port}/") as &str,
        "this computer",
      ),
      ("http://[::1]/", "this computer"),
      ("http://169.254.169.254/latest/", "link-local"),
      ("http://192.168.1.1/", "private network"),
    ] {
      let e = error(sup.handle(fetch(url)));
      assert!(e.contains(why), "{url}: {e}");
    }
    listener.set_nonblocking(true).unwrap();
    assert!(listener.accept().is_err(), "something connected");
  }

  #[test]
  fn lock_line_is_read_from_the_helper_log() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
      dir.path().join(workspace::LOG_FILE),
      "agent mode · root /x · read-write · Landlock fully enforced (ABI 7) \
       · changes applied without asking\n",
    )
    .unwrap();
    assert_eq!(
      lock_line(dir.path()).as_deref(),
      Some("Landlock fully enforced (ABI 7)")
    );
  }

  #[test]
  fn long_answers_are_clipped_on_a_char_boundary() {
    let text = "ä".repeat(10);
    let out = clip(&text, 5);
    assert!(out.starts_with("ää"));
    assert!(out.contains("cut after 5 bytes"));
  }
}
