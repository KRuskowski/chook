//! The app's state machine: the lines `chook serve` writes go in, the
//! state the window draws comes out, and what the user does becomes
//! JSON-RPC requests in an outbox. Nothing here touches a window, a
//! process or a file, so it is tested with scripted lines.

use std::collections::{HashMap, VecDeque};

use chook_protocol::{
  self as p, ApprovalRequest, Decision, Effort, Event, HelperInfo,
  HelperQuestion, HelperReport, HelperState, Id, InitializeResult, Message,
  Mode, ModelInfo, NoticeKind, Request, Response, SandboxReport,
  SessionSummary, Status, WorkspaceInfo, WorkspaceList, WorkspacePruned,
  method,
};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::transcript::{Entry, Transcript};

mod board;
mod context;
mod documents;
mod editor;
mod instructions;
mod memory;
mod providers;
mod rewind;
mod sandbox;
mod slash;

pub use board::{
  BoardFilter, BoardView, ORCHESTRATOR, matches as board_matches, paths_meet,
  summary as board_summary,
};
pub use context::{ContextView, compacted_line, meter, short};
pub use documents::{DocumentsView, Indexing, extent, scope_label};
pub use editor::{EditorPending, EditorReply};
pub use instructions::{
  InstructionsConflict, InstructionsDoc, InstructionsView,
};
pub use memory::{
  MemoryEdit, MemoryFilter, MemoryMode, MemoryRow, MemoryView, fact_ref,
};
pub use providers::{GroupState, ProviderGroup};
pub use rewind::{CheckpointsFor, RewindView};
pub use sandbox::{
  NETWORKS, SandboxRow, SandboxView, network_name, parse_network,
};
pub use slash::{APP_COMMANDS, Slash, SlashItem, app_action};

/// What the reader threads deliver.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
  /// A line of the server's stdout: one JSON-RPC message.
  Line(String),
  /// A line of its stderr (the log).
  Log(String),
  /// The server's stdout closed; why, as far as known.
  Closed(String),
}

/// Where the connection stands.
#[derive(Debug, Clone, PartialEq)]
pub enum Phase {
  /// `initialize` is on its way.
  Starting,
  Ready,
  /// `initialize` failed, or the server could not be started.
  Failed(String),
  /// The server went away after it was ready.
  Exited(String),
}

/// What the server told about itself in its `initialize` answer.
#[derive(Debug, Clone, PartialEq)]
pub struct ServerInfo {
  pub version: String,
  pub capabilities: p::Capabilities,
  pub sandbox: SandboxReport,
  pub fact: Option<String>,
  pub models_error: Option<String>,
  /// How chook was built; none from chook before 0.2.3.
  pub build: Option<p::BuildInfo>,
  /// The newer release the engine told of (`update_available`):
  /// version, release page, what happens next.
  pub update: Option<(String, String, Option<String>)>,
}

/// A helper agent and its tab.
#[derive(Debug, Clone)]
pub struct Helper {
  /// Short name, else the workspace name.
  pub name: String,
  pub workspace: String,
  pub state: HelperState,
  pub model: Option<String>,
  pub task: Option<String>,
  /// The final line once it finished.
  pub line: Option<String>,
  pub files_changed: Option<u64>,
  pub transcript: Transcript,
  /// Entries added while the tab was not shown.
  pub unread: usize,
  /// The question it waits to have answered (`ask_orchestrator`).
  pub question: Option<HelperQuestion>,
  /// Its latest reports, oldest first.
  pub reports: Vec<HelperReport>,
  /// A warning or blocker not looked at yet (showing its tab clears it).
  pub warning: Option<HelperReport>,
}

/// Reports kept per helper.
const REPORTS_KEPT: usize = 5;

impl Helper {
  fn new(name: &str, workspace: &str, state: HelperState) -> Helper {
    Helper {
      question: None,
      reports: Vec::new(),
      warning: None,
      name: name.to_string(),
      workspace: workspace.to_string(),
      state,
      model: None,
      task: None,
      line: None,
      files_changed: None,
      transcript: Transcript::new(),
      unread: 0,
    }
  }

  /// Queued or running.
  pub fn active(&self) -> bool {
    h_active(self.state)
  }
}

/// An approval request waiting for the user: one of the session's own
/// (answered with `approval/answer`) or a helper's (`helpers/approve`).
#[derive(Debug, Clone, PartialEq)]
pub struct Asked {
  pub req: ApprovalRequest,
  /// The helper that asks; none for the session itself.
  pub helper: Option<String>,
  /// The tab whose transcript shows the question: the asking helper's,
  /// the merged helper's for a merge started from its tab, else main.
  pub tab: Tab,
}

/// What the main view shows: the session's own conversation, a
/// helper's, or a workspace (of an earlier session, say) that has no
/// helper here. The sidebar lists them all.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Tab {
  Main,
  Helper(String),
  /// A workspace by its full name.
  Workspace(String),
}

/// Where the approval dialog stands.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum ApprovalStage {
  /// Waiting for y, s, p, n or d.
  #[default]
  Choose,
  /// `p` was chosen: the rule and file are shown for a confirmation.
  ConfirmPermanent,
  /// `d` was chosen: a reason is typed.
  Reason,
}

/// The model picker.
#[derive(Debug, Clone, PartialEq)]
pub struct Picker {
  /// The highlighted model (its place in [`Model::models`]).
  pub selected: usize,
  /// The effort chosen for it.
  pub effort: Option<Effort>,
  /// `model/list` is on its way.
  pub loading: bool,
  /// What is typed in its search field: only models whose name, family
  /// or tier has every word are listed.
  pub query: String,
}

/// A line of the model picker: a family's heading or a model (its place
/// in [`Model::models`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PickRow {
  Family(String),
  /// A model of the picker's list (see [`Model::picker_entry`]).
  Model(usize),
  /// The heading of a provider: the session's (None) or another one's
  /// (its place in [`Model::providers`]).
  Provider(Option<usize>),
  /// What there is to say instead of another provider's models: they are
  /// on their way, could not be read, or it has no key.
  Note(usize),
}

/// The family of a model, for the picker's sections: `Gemini`, `Llama`,
/// `gpt-oss`, `Claude`, ... from its name (a vendor's prefix such as
/// `meta/` left out).
pub fn model_family(id: &str) -> String {
  let name = id.rsplit('/').next().unwrap_or(id).to_ascii_lowercase();
  let first = name
    .split(['-', '_', '.', ':', ' '])
    .next()
    .unwrap_or("")
    .trim_end_matches(|c: char| c.is_ascii_digit());
  if name.starts_with("gpt-oss") {
    return "gpt-oss".into();
  }
  match first {
    "gpt" | "chatgpt" | "o" | "davinci" => "OpenAI".into(),
    "mistral" | "mixtral" | "codestral" | "ministral" | "magistral"
    | "devstral" | "pixtral" | "voxtral" => "Mistral".into(),
    "deepseek" => "DeepSeek".into(),
    "gpt4all" => "GPT4All".into(),
    "" => "Other".into(),
    f => {
      let mut c = f.chars();
      match c.next() {
        Some(h) => h.to_uppercase().chain(c).collect(),
        None => "Other".into(),
      }
    }
  }
}

/// What the user is told when a request waits for the running turn.
fn waiting_text(method: &str) -> String {
  let what = match method {
    method::SESSION_NEW => "The new conversation starts",
    method::SESSION_RESUME => "The conversation opens",
    method::SESSION_COMPACT => "The conversation is compacted",
    method::SESSION_REWIND => "The rewind happens",
    method::MODEL_SET => "The model changes",
    method::EFFORT_SET => "The effort changes",
    method::MODE_SET => "The mode changes",
    method::HELPERS_ORCHESTRATE => "Orchestration changes",
    method::HELPERS_MERGE | method::WORKSPACES_MERGE => "The merge is shown",
    method::FILES_WRITE | method::INSTRUCTIONS_WRITE => "Your file is saved",
    other => return format!("{other} runs after this turn"),
  };
  format!("{what} after this turn.")
}

/// The tools of the model that change files.
const CHANGING_TOOLS: [&str; 7] = [
  "write_file",
  "edit_file",
  "multi_edit",
  "create_dir",
  "delete_file",
  "move_file",
  "run_command",
];

/// Whether `event` of the main session may come with files changed on
/// disk: a change applied, a command that ended, a rewind, the end of a
/// turn (which catches the rest).
fn touches_files(event: &Event) -> bool {
  match event {
    Event::ChangeShown { .. }
    | Event::CommandFinished { .. }
    | Event::CheckpointRecorded { .. }
    | Event::Rewound(_)
    | Event::TurnFinished(_) => true,
    Event::ToolFinished {
      outcome: p::Outcome::Done,
      tool: Some(tool),
      ..
    } => CHANGING_TOOLS.contains(&tool.as_str()),
    _ => false,
  }
}

/// Models that make embeddings, not answers: not offered for chat.
pub fn embedding_model(id: &str) -> bool {
  id.to_ascii_lowercase().contains("embed")
}

/// A dialog other than an approval. The window shows the model, effort,
/// mode and sessions pickers as popovers, the memory as a view of its own
/// in place of the conversation, the instructions as a side panel, a
/// helper's new name in its view, and only the drop confirmation as a
/// modal dialog. The workspaces live in the sidebar
/// ([`Model::workspaces`]).
#[derive(Debug, Clone, PartialEq)]
pub enum Dialog {
  Models(Picker),
  /// The effort meter of the model in use.
  Effort,
  /// The modes, with the highlighted one.
  Mode {
    selected: usize,
  },
  /// Saved conversations; `None` while `session/list` is on its way
  /// (`error`: why it failed). `query` filters them by title and, with
  /// the conversation history on, searches what was said in them
  /// (`found`).
  Sessions {
    list: Option<Vec<SessionSummary>>,
    selected: usize,
    query: String,
    found: Option<p::HistorySearchResult>,
    error: Option<String>,
  },
  /// Ask before `helpers/drop`.
  ConfirmDrop(String),
  /// Ask before leaving a conversation chook still works on: for a new
  /// one (`None`) or the saved conversation `id`.
  ConfirmSwitch(Option<String>),
  /// A new short name for a helper.
  RenameHelper(String),
  /// The memory view: the layers side by side or the link graph, a
  /// search, the note on show (see `memory.rs`).
  Memory(Box<MemoryView>),
  /// The instruction files (`CHOOK.md`), one of them in the editor.
  Instructions(Box<InstructionsView>),
  /// The indexed documents the model searches.
  Documents(Box<DocumentsView>),
  /// What fills the context window, and "Compact now".
  Context(Box<ContextView>),
  /// The team board's view, in the conversation's place; its state
  /// is [`Model::board`] (see `board.rs`).
  Board,
  /// Ask before `mcp/approve`: a server of the project's `.mcp.json`.
  ConfirmMcp(String),
  /// Ask before `hooks/approve`: a hook of the project's
  /// `.chook/config.toml`.
  ConfirmHook(String),
  /// The session's folders, with a field to add one.
  Folders,
  /// Going back to before a question: its files, the conversation or
  /// both (see `rewind.rs`).
  Rewind(Box<RewindView>),
  /// What holds the session in, with its controls (see `sandbox.rs`).
  Sandbox(Box<SandboxView>),
}

/// Every helper workspace of the project, as the sidebar lists them
/// (from earlier sessions too: done, merged, dropped).
#[derive(Debug, Clone, PartialEq, Default)]
pub struct WorkspacesView {
  /// `None` until `workspaces/list` answered.
  pub list: Option<WorkspaceList>,
  /// The workspace on show with its files (`workspaces/get`).
  pub details: Option<WorkspaceInfo>,
  /// A question or a text the workspace's view asks for before acting.
  pub stage: WorkspaceStage,
}

impl WorkspacesView {
  /// The listed workspace `name` (its full name).
  pub fn get(&self, name: &str) -> Option<&WorkspaceInfo> {
    self
      .list
      .as_ref()
      .and_then(|l| l.workspaces.iter().find(|w| w.name == name))
  }
}

/// What a workspace's view asks before an action.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum WorkspaceStage {
  #[default]
  List,
  ConfirmDrop(String),
  ConfirmPrune,
  /// Delete the stale workspaces (finished, never merged, unchanged for
  /// a while), their unmerged work included.
  ConfirmPruneStale,
  /// A new short name for the workspace (the app's text field).
  Rename(String),
  /// The next message for a finished helper (the app's text field).
  Resume(String),
}

/// A row of the session list.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionRow {
  /// A saved conversation.
  Saved(SessionSummary),
  /// A passage of one, found by what was said in it.
  Said(p::HistoryHit),
}

impl SessionRow {
  /// The conversation's id.
  pub fn id(&self) -> &str {
    match self {
      SessionRow::Saved(s) => &s.id,
      SessionRow::Said(h) => &h.conversation,
    }
  }
}

/// A message sent while a turn ran, waiting for the turn's next step.
#[derive(Debug, Clone, PartialEq)]
pub struct Queued {
  /// The engine's id once it said it (`message_queued`).
  pub id: Option<u64>,
  pub text: String,
}

/// What a request was for, to route its response.
#[derive(Debug, Clone, PartialEq)]
enum Pending {
  Initialize,
  /// `turn/send`: the text and the files, back to the composer if it
  /// fails.
  Send(String, Vec<p::AttachmentInput>),
  HelperSend(String),
  /// `turn/withdraw`: a queued message back into the composer.
  Withdraw,
  Answer,
  Models,
  /// A request whose result is `Changed` (notices).
  Changed,
  /// `helpers/merge` of a helper: notices; its questions are over.
  Merged,
  SessionInfo,
  Sessions,
  /// `history/search` for the sessions popover, with its query.
  HistorySearch(String),
  Helpers,
  HelperEvents(String),
  Workspaces,
  WorkspaceGet,
  /// A `workspaces/*` change: notices, then the list again.
  WorkspaceChanged,
  WorkspacePruned,
  /// `session/history` after a resumed conversation started.
  History,
  /// `helpers/rename`: the old and the new name.
  HelperRenamed(String, String),
  /// A `memory/*` request (see `memory.rs`).
  Memory(memory::MemoryPending),
  InstructionsList,
  /// `instructions/read` of a file id.
  InstructionsRead(String),
  /// `instructions/write` of a file id with the text sent.
  InstructionsWrite(String, String),
  DocumentsList,
  /// `documents/keep` (empty: say where it went) or `documents/forget`
  /// (what to say): a notice, then the list again.
  DocumentsChanged(String),
  /// `session/context` for the popover.
  Context,
  /// `session/compact` from the popover.
  Compact,
  /// `session/history` to place the divider of this compaction.
  Divider(Box<p::Compacted>),
  /// `board/list`.
  Board,
  /// `board/promote`: notices, then the board again.
  BoardPromoted,
  /// `mcp/list`.
  McpList,
  /// `custom_commands/list`.
  CustomCommands,
  /// `hooks/list`.
  Hooks,
  /// `hooks/approve`: notices, then the list again.
  HookApproved,
  /// `folders/add` or `folders/remove`: the change, for the app.
  Folders(FolderChange),
  /// `session/checkpoints`, for the dialog or the transcript.
  Checkpoints(CheckpointsFor),
  /// `session/rewind`; true for a dry run.
  Rewind(bool),
  /// `sandbox/set`.
  Sandbox,
  /// `provider/set`.
  ProviderSet,
  /// `turn/cancel`: says which helpers it stopped too.
  Stopped,
  /// A request of the editor (see `editor.rs`).
  Editor(EditorPending),
  Plain,
}

/// A change of the session's folders asked for (see [`Model::restart`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderChange {
  /// A path, read-only or not.
  Add(String, bool),
  /// A folder's name.
  Remove(String),
}

/// The modes in the order Shift+Tab goes through them.
pub const MODES: [Mode; 5] = [
  Mode::Chat,
  Mode::Plan,
  Mode::Ask,
  Mode::AutoEdit,
  Mode::Yolo,
];

/// The name of a mode on the wire and in the window.
pub fn mode_name(m: Mode) -> &'static str {
  match m {
    Mode::Chat => "chat",
    Mode::Plan => "plan",
    Mode::Ask => "ask",
    Mode::AutoEdit => "auto-edit",
    Mode::Yolo => "yolo",
  }
}

pub fn effort_name(e: Effort) -> &'static str {
  match e {
    Effort::Low => "low",
    Effort::Medium => "medium",
    Effort::High => "high",
    Effort::Xhigh => "xhigh",
    Effort::Max => "max",
  }
}

/// How many log lines are kept for the error screen.
const LOG_LINES: usize = 200;

/// The whole state of the app.
#[derive(Debug)]
pub struct Model {
  next_id: i64,
  pending: HashMap<i64, Pending>,
  outbox: Vec<Request>,
  pub phase: Phase,
  pub server: Option<ServerInfo>,
  /// The models of the session's provider (`model/list`).
  pub models: Vec<ModelInfo>,
  /// The other providers of the user's settings, for the model picker
  /// (the app fills them in from `chook config`; see
  /// `model/providers.rs`).
  pub providers: Vec<ProviderGroup>,
  pub status: Option<Status>,
  /// The mode new sessions start in (`permissions.mode` of the config
  /// file, or its default), once the app read it.
  pub default_mode: Option<Mode>,
  pub main: Transcript,
  pub helpers: Vec<Helper>,
  pub tab: Tab,
  /// Approval requests of the main session, oldest first; the first is
  /// shown.
  pub approvals: VecDeque<Asked>,
  pub approval_stage: ApprovalStage,
  pub dialog: Option<Dialog>,
  /// Messages sent while a turn ran, not yet in the conversation.
  pub queued: Vec<Queued>,
  /// Text for the composer: a question the engine handed back, or a
  /// message that could not be sent.
  pub composer_refill: Option<String>,
  /// Files for the composer's chips: those of a question the engine
  /// handed back or that could not be sent.
  pub files_refill: Vec<p::AttachmentInput>,
  /// The files of the last question sent, until its turn is over.
  last_files: Vec<p::AttachmentInput>,
  /// Notices for toasts, oldest first; the view takes them.
  notices: Vec<(NoticeKind, String)>,
  /// The server's stderr, newest last.
  pub log: VecDeque<String>,
  /// The file the server's stderr is also written to.
  pub log_file: Option<std::path::PathBuf>,
  /// When the server was started, in seconds since 1970 (for how long
  /// it takes to start).
  pub started_at: Option<i64>,
  /// The user chose to keep waiting for a slow start.
  pub keep_waiting: bool,
  /// The helper whose merge was asked for from its tab: its merge
  /// questions show in that tab.
  merging: Option<String>,
  /// Main session questions shown in a helper's tab: request id and
  /// helper.
  routed: Vec<(u64, String)>,
  /// The project's helper workspaces, for the sidebar.
  pub workspaces: WorkspacesView,
  /// The team board of helpers and orchestrator.
  pub board: BoardView,
  /// The Instructions panel as it was closed (with its drafts), for when
  /// it opens again.
  instructions_closed: Option<Box<InstructionsView>>,
  /// Answers for the editor's documents, for the app to take.
  editor_replies: Vec<EditorReply>,
  /// Events since the last take may have changed files (see
  /// [`Model::take_files_touched`]).
  files_touched: bool,
  /// A large file being indexed, for the line above the composer.
  pub indexing: Option<Indexing>,
  /// The document the Documents panel highlights once its list is there.
  documents_wanted: Option<String>,
  /// The session's MCP servers, as `mcp/list` and `mcp_server` events
  /// tell.
  pub mcp: Vec<p::McpServerInfo>,
  /// The custom commands (`/name`) of the session, for the composer's
  /// list and the menu.
  pub custom: Vec<p::CustomCommandInfo>,
  /// The session's hooks, for the menu (approving a project's).
  pub hooks: Vec<p::HookInfo>,
  /// `custom_commands/list` was sent.
  custom_asked: bool,
  /// Its answer came (or its error): an unknown `/name` is unknown.
  custom_loaded: bool,
  /// The engine accepted a change of folders: the app starts it again
  /// with the restart (see docs/protocol.md#folders).
  pub restart: Option<(FolderChange, p::FoldersChanged)>,
  /// A change of folders is on its way.
  pub folders_busy: bool,
  /// A change of the sandbox needs chook to start again: the value for
  /// `CHOOK_RESTART`, for the app.
  pub sandbox_restart: Option<String>,
  /// A switch of the provider needs chook to start again: the value for
  /// `CHOOK_RESTART`, for the app.
  pub provider_restart: Option<String>,
  /// `session/new` or `session/resume` was sent: the next
  /// `session_started` replaces the transcript.
  switching: bool,
  /// Requests the engine said wait for the running turn
  /// (`request_waiting`), by id, with their method; until answered.
  waiting: HashMap<i64, String>,
  /// The conversation whose history was asked for (see
  /// [`Model::check_history`]).
  history_for: Option<String>,
}

impl Default for Model {
  fn default() -> Self {
    Model::new()
  }
}

impl Model {
  /// A model whose first request, `initialize`, is in the outbox.
  pub fn new() -> Model {
    let mut m = Model {
      next_id: 1,
      pending: HashMap::new(),
      outbox: Vec::new(),
      phase: Phase::Starting,
      server: None,
      models: Vec::new(),
      providers: Vec::new(),
      status: None,
      default_mode: None,
      main: Transcript::new(),
      helpers: Vec::new(),
      tab: Tab::Main,
      approvals: VecDeque::new(),
      approval_stage: ApprovalStage::Choose,
      dialog: None,
      queued: Vec::new(),
      composer_refill: None,
      restart: None,
      folders_busy: false,
      sandbox_restart: None,
      provider_restart: None,
      files_refill: Vec::new(),
      last_files: Vec::new(),
      notices: Vec::new(),
      log: VecDeque::new(),
      log_file: None,
      started_at: None,
      keep_waiting: false,
      merging: None,
      routed: Vec::new(),
      workspaces: WorkspacesView::default(),
      board: BoardView::default(),
      instructions_closed: None,
      editor_replies: Vec::new(),
      files_touched: false,
      indexing: None,
      documents_wanted: None,
      mcp: Vec::new(),
      custom: Vec::new(),
      hooks: Vec::new(),
      custom_asked: false,
      custom_loaded: false,
      switching: false,
      history_for: None,
      waiting: HashMap::new(),
    };
    m.request(
      method::INITIALIZE,
      json!({
        "protocol_version": p::PROTOCOL_VERSION,
        "client_name": "chook-gui",
        "client_version": env!("CARGO_PKG_VERSION"),
        // Helpers' questions come to this window, not `unavailable`.
        "helper_approvals": true,
        // A newer release shows as a notice (unless switched off in
        // chook's config).
        "update_check": true,
        // A question at a limit asks here (a card in the transcript).
        "continue_prompts": true,
      }),
      Pending::Initialize,
    );
    m
  }

  /// The requests to send, in order.
  pub fn take_outbox(&mut self) -> Vec<Request> {
    std::mem::take(&mut self.outbox)
  }

  /// The notices to show as toasts, in order.
  pub fn take_notices(&mut self) -> Vec<(NoticeKind, String)> {
    std::mem::take(&mut self.notices)
  }

  fn request(&mut self, name: &str, params: Value, pending: Pending) {
    let id = self.next_id;
    self.next_id += 1;
    self.pending.insert(id, pending);
    self.outbox.push(Request::new(Id::Number(id), name, params));
  }

  fn notice(&mut self, kind: NoticeKind, text: impl Into<String>) {
    self.notices.push((kind, text.into()));
  }

  /// chook did not start, or stopped.
  pub fn down(&self) -> bool {
    matches!(self.phase, Phase::Failed(_) | Phase::Exited(_))
  }

  pub fn ready(&self) -> bool {
    self.phase == Phase::Ready
  }

  /// Whether a `method` request waits for the running turn (the engine
  /// said so with `request_waiting`).
  pub fn waits_for_turn(&self, method: &str) -> bool {
    self.waiting.values().any(|m| m == method)
  }

  /// A turn of the main session is running.
  pub fn busy(&self) -> bool {
    self.main.busy || self.status.as_ref().is_some_and(|s| s.busy)
  }

  /// The model in use.
  pub fn current_model(&self) -> Option<&str> {
    self.status.as_ref().map(|s| s.model.as_str())
  }

  pub fn helper(&self, name: &str) -> Option<&Helper> {
    self
      .helpers
      .iter()
      .find(|h| h.name == name || h.workspace == name)
  }

  fn helper_mut(&mut self, name: &str) -> Option<&mut Helper> {
    self
      .helpers
      .iter_mut()
      .find(|h| h.name == name || h.workspace == name)
  }

  /// The transcript of the tab that is shown (the main one for a
  /// workspace's view, which has none).
  pub fn shown(&self) -> &Transcript {
    match &self.tab {
      Tab::Main | Tab::Workspace(_) => &self.main,
      Tab::Helper(name) => self
        .helper(name)
        .map(|h| &h.transcript)
        .unwrap_or(&self.main),
    }
  }

  pub fn shown_mut(&mut self) -> &mut Transcript {
    let name = match &self.tab {
      Tab::Main | Tab::Workspace(_) => None,
      Tab::Helper(n) => Some(n.clone()),
    };
    match name {
      Some(n) if self.helper(&n).is_some() => {
        &mut self.helper_mut(&n).expect("checked").transcript
      }
      _ => &mut self.main,
    }
  }

  // Input from the server.

  /// Handles one thing the reader threads delivered.
  pub fn handle(&mut self, incoming: Incoming) {
    match incoming {
      Incoming::Line(line) => self.line(&line),
      Incoming::Log(line) => {
        if self.log.len() == LOG_LINES {
          self.log.pop_front();
        }
        self.log.push_back(line);
      }
      Incoming::Closed(why) => {
        self.approvals.clear();
        self.main.busy = false;
        self.phase = match &self.phase {
          Phase::Starting => Phase::Failed(why),
          Phase::Failed(e) => Phase::Failed(e.clone()),
          _ => Phase::Exited(why),
        };
      }
    }
  }

  /// Handles one line of the server's stdout.
  pub fn line(&mut self, line: &str) {
    if line.trim().is_empty() {
      return;
    }
    match serde_json::from_str::<Message>(line) {
      Ok(Message::Response(r)) => self.response(r),
      Ok(Message::Notification(n)) if n.method == method::EVENT => {
        // Unknown event types are skipped, as the protocol asks.
        if let Ok(event) = serde_json::from_value::<Event>(n.params) {
          self.event(event);
        }
      }
      Ok(_) => {}
      Err(e) => {
        self.notice(NoticeKind::Warning, format!("unreadable line: {e}"))
      }
    }
  }

  fn response(&mut self, r: Response) {
    let Some(Id::Number(id)) = r.id else {
      if let Some(e) = r.error {
        self.notice(NoticeKind::Error, e.message);
      }
      return;
    };
    let Some(pending) = self.pending.remove(&id) else {
      return;
    };
    self.waiting.remove(&id);
    if matches!(pending, Pending::CustomCommands) {
      self.custom_loaded = true;
    }
    if let Some(e) = r.error {
      self.failed(pending, e.message);
      return;
    }
    let result = r.result.unwrap_or(Value::Null);
    match pending {
      Pending::Initialize => match parse::<InitializeResult>(result) {
        Ok(init) => self.initialized(init),
        Err(e) => self.phase = Phase::Failed(format!("initialize: {e}")),
      },
      Pending::Send(text, _) => match parse::<p::Accepted>(result) {
        Ok(a) if !a.queued => self.queued.retain(|q| q.text != text),
        Ok(p::Accepted { id: Some(id), .. }) => self.queued_id(&text, id),
        _ => {}
      },
      Pending::Withdraw => {
        if let Ok(w) = parse::<p::Withdrawn>(result)
          && !w.withdrawn
        {
          self.notice(
            NoticeKind::Note,
            "that message went to the model already".to_string(),
          );
        }
      }
      Pending::Models => {
        if let Ok(list) = parse::<p::ModelList>(result) {
          self.models = list.models;
        }
        if let Some(Dialog::Models(picker)) = &mut self.dialog {
          picker.loading = false;
          let current = self.models.iter().position(|m| m.current);
          picker.selected = current.unwrap_or(0);
          picker.effort = self.status.as_ref().and_then(|s| s.effort);
        }
      }
      Pending::Changed | Pending::Merged => {
        if matches!(pending, Pending::Merged) {
          self.merging = None;
        }
        if let Ok(c) = parse::<p::Changed>(result) {
          for n in c.notices {
            self.notice(n.kind, n.text);
          }
        }
        // A merge or a drop changes the workspaces.
        self.refresh_workspaces();
      }
      Pending::SessionInfo => {
        // `switching` stays until the conversation's `session_started`,
        // which may come before or after this answer.
        if let Ok(info) = parse::<p::SessionInfo>(result) {
          for note in info.notes {
            self.notice(NoticeKind::Note, note);
          }
        }
      }
      Pending::Sessions => {
        let list = parse::<p::SessionList>(result);
        if let Some(Dialog::Sessions { list: l, error, .. }) = &mut self.dialog
        {
          match list {
            Ok(list) => *l = Some(list.sessions),
            Err(e) => *error = Some(e.to_string()),
          }
        }
      }
      Pending::CustomCommands => {
        if let Ok(list) = parse::<p::CustomCommandList>(result) {
          self.custom = list.commands;
        }
      }
      Pending::Hooks => {
        if let Ok(list) = parse::<p::HookList>(result) {
          let waiting: Vec<&str> = list
            .hooks
            .iter()
            .filter(|h| h.state == p::HookState::NeedsApproval)
            .map(|h| h.name.as_str())
            .collect();
          if !waiting.is_empty() {
            let text = format!(
              "The project has hooks that wait for your approval: {}. The \
               menu (≡) shows them.",
              waiting.join(", ")
            );
            self.notice(NoticeKind::Note, text);
          }
          self.hooks = list.hooks;
        }
      }
      Pending::HookApproved => {
        if let Ok(c) = parse::<p::Changed>(result) {
          for n in c.notices {
            self.notice(n.kind, n.text);
          }
        }
        self.request(method::HOOKS_LIST, Value::Null, Pending::Hooks);
      }
      Pending::HistorySearch(asked) => {
        if let (
          Ok(r),
          Some(Dialog::Sessions {
            query,
            found,
            selected,
            ..
          }),
        ) = (parse::<p::HistorySearchResult>(result), &mut self.dialog)
          && *query == asked
        {
          *found = Some(r);
          *selected = 0;
        }
      }
      Pending::McpList => {
        if let Ok(list) = parse::<p::McpList>(result) {
          self.mcp = list.servers;
          let waiting: Vec<&str> = self
            .mcp
            .iter()
            .filter(|s| s.state == p::McpState::NeedsApproval)
            .map(|s| s.name.as_str())
            .collect();
          if !waiting.is_empty() {
            let text = format!(
              "The project's .mcp.json has MCP servers that wait for your \
               approval: {}. The menu (≡) shows them.",
              waiting.join(", ")
            );
            self.notice(NoticeKind::Note, text);
          }
        }
      }
      Pending::Helpers => {
        if let Ok(list) = parse::<p::HelperList>(result) {
          // Helpers at work before the window came: their board too
          // (later entries come as `board_posted`).
          if list.helpers.iter().any(|h| h.this_session) {
            self.request(method::BOARD_LIST, json!({}), Pending::Board);
          }
          for info in list.helpers {
            self.helper_listed(&info);
          }
        }
      }
      Pending::HelperEvents(name) => {
        if let Ok(list) = parse::<p::HelperEvents>(result)
          && let Some(h) = self.helper_mut(&name)
          && h.transcript.is_empty()
        {
          for e in &list.events {
            h.transcript.apply(e);
          }
        }
      }
      Pending::History => {
        if let Ok(h) = parse::<p::History>(result) {
          self.main.load_history_with(&h.messages, &h.compactions);
          self.main.set_tasks(h.tasks);
          // Which of its questions' changes can be undone.
          self.refresh_changes();
        }
      }
      Pending::Checkpoints(_) | Pending::Rewind(_) => {
        rewind::answered(self, pending, result)
      }
      Pending::Context | Pending::Compact | Pending::Divider(_) => {
        context::answered(self, pending, result)
      }
      Pending::Workspaces => {
        if let Ok(list) = parse::<WorkspaceList>(result) {
          self.workspaces.list = Some(list);
        }
        // A workspace that went away (pruned, dropped and forgotten)
        // leaves the view.
        if let Tab::Workspace(name) = &self.tab
          && self.workspaces.get(name).is_none()
        {
          self.tab = Tab::Main;
        }
        self.workspace_details();
      }
      Pending::WorkspaceGet => {
        if let Ok(w) = parse::<WorkspaceInfo>(result)
          && self.workspace_name().as_deref() == Some(w.name.as_str())
        {
          self.workspaces.details = Some(w);
        }
      }
      Pending::WorkspaceChanged => {
        if let Ok(c) = parse::<p::Changed>(result) {
          for n in c.notices {
            self.notice(n.kind, n.text);
          }
        }
        self.refresh_workspaces();
      }
      Pending::WorkspacePruned => {
        if let Ok(pr) = parse::<WorkspacePruned>(result) {
          for n in pr.notices {
            self.notice(n.kind, n.text);
          }
        }
        self.refresh_workspaces();
      }
      Pending::Memory(what) => memory::answered(self, what, result),
      Pending::HelperRenamed(old, new) => {
        if let Ok(c) = parse::<p::Changed>(result) {
          for n in c.notices {
            self.notice(n.kind, n.text);
          }
        }
        if let Some(h) = self.helper_mut(&old) {
          h.name = new.clone();
        }
        if self.tab == Tab::Helper(old.clone()) {
          self.tab = Tab::Helper(new.clone());
        }
        for a in &mut self.approvals {
          if a.helper.as_deref() == Some(old.as_str()) {
            a.helper = Some(new.clone());
          }
        }
      }
      Pending::InstructionsList
      | Pending::InstructionsRead(_)
      | Pending::InstructionsWrite(..) => {
        instructions::answered(self, &pending, result)
      }
      Pending::DocumentsList | Pending::DocumentsChanged(_) => {
        documents::answered(self, &pending, result)
      }
      Pending::Board => {
        if let Ok(list) = parse::<p::BoardList>(result) {
          self.board.unavailable = list.unavailable;
          for e in list.entries {
            self.board.add(e, false);
          }
        }
      }
      Pending::BoardPromoted => {
        if let Ok(c) = parse::<p::Changed>(result) {
          for n in c.notices {
            self.notice(n.kind, n.text);
          }
        }
        self.request(method::BOARD_LIST, json!({}), Pending::Board);
      }
      Pending::Folders(change) => {
        self.folders_busy = false;
        match parse::<p::FoldersChanged>(result) {
          Ok(changed) => {
            self.dialog = None;
            for n in &changed.notices {
              self.notice(n.kind, n.text.clone());
            }
            // Reachable already: nothing to restart for.
            if !changed.unchanged {
              self.restart = Some((change, changed));
            }
          }
          Err(e) => self.notice(NoticeKind::Error, format!("folders: {e}")),
        }
      }
      Pending::Sandbox => sandbox::answered(self, result),
      Pending::ProviderSet => providers::answered(self, result),
      Pending::Stopped => {
        // The turn's own end says that it stopped; the helpers do not.
        if let Ok(stopped) = parse::<p::Stopped>(result)
          && !stopped.helpers.is_empty()
        {
          self.notice(NoticeKind::Note, stopped.summary());
        }
      }
      Pending::Editor(p) => editor::answered(self, p, result),
      Pending::HelperSend(_) | Pending::Answer | Pending::Plain => {}
    }
  }

  fn failed(&mut self, pending: Pending, message: String) {
    match pending {
      Pending::Initialize => self.phase = Phase::Failed(message),
      Pending::Send(text, files) => {
        self.queued.retain(|q| q.text != text);
        self.refill(text);
        self.files_refill = files;
        self.notice(NoticeKind::Error, message);
      }
      Pending::HelperSend(text) => {
        self.queued.retain(|q| q.text != text);
        self.refill(text);
        self.notice(NoticeKind::Error, message);
      }
      Pending::Models => {
        if let Some(Dialog::Models(picker)) = &mut self.dialog {
          picker.loading = false;
        }
        self.notice(NoticeKind::Error, message);
      }
      Pending::Memory(what) => memory::failed(self, what, message),
      Pending::Merged => {
        self.merging = None;
        self.notice(NoticeKind::Error, message);
      }
      Pending::Folders(_) => {
        self.folders_busy = false;
        self.notice(NoticeKind::Warning, message);
      }
      Pending::Sandbox => sandbox::failed(self, message),
      Pending::ProviderSet => {
        self.notice(NoticeKind::Error, message);
      }
      Pending::Editor(p) => editor::failed(self, p, message),
      Pending::InstructionsList
      | Pending::InstructionsRead(_)
      | Pending::InstructionsWrite(..) => {
        instructions::failed(self, &pending, message)
      }
      Pending::DocumentsList | Pending::DocumentsChanged(_) => {
        documents::failed(self, &pending, message)
      }
      Pending::Context | Pending::Compact | Pending::Divider(_) => {
        context::failed(self, pending, message)
      }
      Pending::Rewind(_) | Pending::Checkpoints(_) => {
        rewind::failed(self, pending, message)
      }
      Pending::SessionInfo => {
        self.switching = false;
        self.notice(NoticeKind::Error, message);
      }
      Pending::Sessions => match &mut self.dialog {
        Some(Dialog::Sessions { error, .. }) => *error = Some(message),
        _ => self.notice(NoticeKind::Error, message),
      },
      Pending::History => {
        self.main.loading_failed(&message);
        self.notice(NoticeKind::Error, message);
      }
      _ => self.notice(NoticeKind::Error, message),
    }
  }

  fn initialized(&mut self, init: InitializeResult) {
    self.phase = Phase::Ready;
    self.models = init.models;
    // A continued conversation's list (its event may have come first).
    if !init.status.tasks.is_empty() {
      self.main.set_tasks(init.status.tasks.clone());
    }
    self.status = Some(init.status);
    let helpers = init.capabilities.helpers;
    self.server = Some(ServerInfo {
      version: init.server_version,
      capabilities: init.capabilities,
      sandbox: init.sandbox,
      fact: init.fact,
      models_error: init.models_error,
      build: init.build,
      update: None,
    });
    if helpers {
      self.request(method::HELPERS_LIST, Value::Null, Pending::Helpers);
      self.request(method::WORKSPACES_LIST, Value::Null, Pending::Workspaces);
    }
  }

  /// Asks for the custom commands once (when `/` is first typed, or the
  /// menu opens).
  pub fn want_custom(&mut self) {
    if self.custom_asked || !self.ready() {
      return;
    }
    self.custom_asked = true;
    self.request(
      method::CUSTOM_COMMANDS_LIST,
      Value::Null,
      Pending::CustomCommands,
    );
  }

  /// `/name arguments` of a custom command, when `text` is one.
  fn custom_call(&self, text: &str) -> Option<p::CustomCommandCall> {
    let rest = text.trim().strip_prefix('/')?;
    if rest.starts_with('/') {
      return None;
    }
    let (name, args) = match rest.split_once(char::is_whitespace) {
      Some((n, a)) => (n, a.trim()),
      None => (rest, ""),
    };
    self
      .custom
      .iter()
      .any(|c| c.name == name)
      .then(|| p::CustomCommandCall {
        name: name.to_string(),
        arguments: args.to_string(),
      })
  }

  /// An action of the app menu on a hook: `approve` (asks first).
  pub fn hook_action(&mut self, action: &str, name: &str) {
    if action == "approve" {
      self.dialog = Some(Dialog::ConfirmHook(name.to_string()));
    }
  }

  /// Approves the hook the confirmation was about.
  pub fn hook_approve_confirmed(&mut self) {
    let Some(Dialog::ConfirmHook(name)) = self.dialog.take() else {
      return;
    };
    self.request(
      method::HOOKS_APPROVE,
      json!({ "name": name }),
      Pending::HookApproved,
    );
  }

  /// An MCP server's new state.
  fn mcp_server(&mut self, info: p::McpServerInfo) {
    match self.mcp.iter_mut().find(|s| s.name == info.name) {
      Some(s) => *s = info,
      None => self.mcp.push(info),
    }
  }

  /// An action of the app menu on an MCP server: `approve` (asks first),
  /// `on`, `off`, `restart`.
  pub fn mcp_action(&mut self, action: &str, server: &str) {
    match action {
      "approve" => self.dialog = Some(Dialog::ConfirmMcp(server.to_string())),
      "on" | "off" => self.request(
        method::MCP_ENABLE,
        json!({"server": server, "enabled": action == "on"}),
        Pending::Changed,
      ),
      "restart" => self.request(
        method::MCP_RESTART,
        json!({ "server": server }),
        Pending::Changed,
      ),
      _ => {}
    }
  }

  /// Approves the server the confirmation was about.
  pub fn mcp_approve_confirmed(&mut self) {
    let Some(Dialog::ConfirmMcp(name)) = self.dialog.take() else {
      return;
    };
    self.request(
      method::MCP_APPROVE,
      json!({ "server": name }),
      Pending::Changed,
    );
  }

  /// A helper from `helpers/list`: a tab for those of this session.
  fn helper_listed(&mut self, info: &HelperInfo) {
    if !info.this_session {
      return;
    }
    let name = info.name().to_string();
    self.pass_name(&name, &info.workspace);
    let fresh = self.helper(&name).is_none();
    if fresh {
      self
        .helpers
        .push(Helper::new(&name, &info.workspace, info.state));
    }
    if let Some(h) = self.helper_mut(&name) {
      h.state = info.state;
      h.model = info.model.clone();
      h.task = Some(info.task.clone());
      h.files_changed = info.files_changed;
      h.reports = info.reports.clone();
      if let Some(q) = &info.question {
        h.transcript.question(q);
      }
      h.question = info.question.clone();
    }
    if fresh {
      // What it did before the window saw it.
      self.request(
        method::HELPERS_EVENTS,
        json!({"name": name, "limit": 200}),
        Pending::HelperEvents(name.clone()),
      );
    }
  }

  fn event(&mut self, event: Event) {
    if touches_files(&event) {
      self.files_touched = true;
    }
    match event {
      Event::StatusChanged(s) => {
        let before = self.status.as_ref().map(|s| s.provider.clone());
        let provider = s.provider.clone();
        self.status = Some(*s);
        self.check_history();
        // Another provider: its models.
        if before.is_some_and(|b| b != provider) {
          self.models.clear();
          self.providers.retain(|g| g.name != provider);
          self.request(
            method::MODEL_LIST,
            json!({"wait_secs": 30}),
            Pending::Models,
          );
        }
      }
      Event::Notice { kind, text } => self.notice(kind, text),
      Event::RequestWaiting {
        id: Id::Number(id),
        method,
      } => {
        // Only for a request still on its way (its answer may be in).
        if self.pending.contains_key(&id) {
          self.notice(NoticeKind::Note, waiting_text(&method));
          self.waiting.insert(id, method);
        }
      }
      Event::UpdateAvailable {
        version,
        current,
        url,
        note,
      } => {
        let mut text =
          format!("chook {version} is out (you have {current}): {url}");
        if let Some(note) = &note {
          text.push(' ');
          text.push_str(note);
        }
        if let Some(s) = &mut self.server {
          s.update = Some((version, url, note));
        }
        self.notice(NoticeKind::Note, text)
      }
      Event::ApprovalRequested(req) => {
        // A merge asked for from a helper's tab is reviewed there.
        let merged = self
          .merging
          .clone()
          .filter(|_| matches!(req.class.as_str(), "merge" | "memory"))
          .filter(|n| self.helper(n).is_some());
        let tab = match merged {
          Some(name) => {
            if let Some(h) = self.helper_mut(&name) {
              h.transcript.approval(&req);
            }
            self.routed.push((req.id, name.clone()));
            Tab::Helper(name)
          }
          None => {
            self.main.approval(&req);
            Tab::Main
          }
        };
        self.ask(req, None, tab);
      }
      Event::ApprovalResolved { id, .. } => {
        self.resolved(id, None);
        match self.routed.iter().position(|r| r.0 == id) {
          Some(i) => {
            let (_, name) = self.routed.remove(i);
            if let Some(h) = self.helper_mut(&name) {
              h.transcript.apply(&event);
            }
          }
          None => {
            self.main.apply(&event);
          }
        }
      }
      Event::MessageQueued { id, ref text, .. } => self.queued_id(text, id),
      Event::MessageInjected { ref ids, .. } => {
        self
          .queued
          .retain(|q| !q.id.is_some_and(|id| ids.contains(&id)));
      }
      Event::QueuedMessageWithdrawn {
        id,
        ref text,
        ref reason,
      } => {
        self.queued.retain(|q| q.id != Some(id));
        self.refill(text.clone());
        if let Some(why) = reason {
          self.notice(
            NoticeKind::Note,
            format!("your queued message is back in the box: {why}"),
          );
        }
      }
      Event::UserMessage { ref text, .. } => {
        // A server without ids: by the text.
        if let Some(i) = self
          .queued
          .iter()
          .position(|q| q.id.is_none() && q.text == *text)
        {
          self.queued.remove(i);
        }
        // An indexing that did not finish said why in a notice.
        self.indexing = None;
        self.main.apply(&event);
      }
      Event::DocumentIndexing {
        ref name,
        ref stage,
        done,
        total,
      } => self.indexing(name, stage, done, total),
      Event::DocumentIndexed { ref document } => self.indexed(document),
      // A request ended: the session's cost, the context meter, the
      // key's budget and the running turn's tokens are the newest there
      // are, before the turn is over.
      Event::UsageUpdated(ref u) => {
        if let Some(s) = &mut self.status {
          s.session_cost = u.session_cost;
          s.helpers_cost = u.helpers_cost;
          s.context = Some(u.context.clone());
          if u.budget.spend.is_some() {
            s.budget = u.budget.clone();
          }
          if u.turn.is_some() {
            s.turn = u.turn.clone();
          }
        }
        self.main.apply(&event);
      }
      Event::TurnFinished(ref summary) => {
        // The turn is over even if no status_changed follows; its tokens
        // and the key's budget are the newest there are.
        if let Some(s) = &mut self.status {
          s.busy = false;
          s.turn = None;
          if summary.usage.prompt_tokens.is_some() {
            s.last = Some(summary.usage.clone());
          }
          if summary.budget.spend.is_some() {
            s.budget = summary.budget.clone();
          }
        }
        self.main.apply(&event);
        let files = std::mem::take(&mut self.last_files);
        if let Some(text) = self.main.returned.take() {
          self.composer_refill = Some(text);
          self.files_refill = files;
        }
        // A cancel answers the approvals it stopped.
        if !self.busy() {
          self.approvals.retain(|a| a.helper.is_some());
        }
      }
      Event::SessionStarted {
        ref id,
        resumed,
        messages,
        ref notes,
        ..
      } => {
        // Servers that wait for approval send no event of their own; the
        // notes say there are some.
        if notes.iter().any(|n| n.contains("MCP server")) {
          self.request(method::MCP_LIST, Value::Null, Pending::McpList);
        }
        // Likewise for a project's hooks.
        if notes.iter().any(|n| n.contains("(/hooks)")) {
          self.request(method::HOOKS_LIST, Value::Null, Pending::Hooks);
        }
        self.queued.clear();
        self.approvals.retain(|a| a.helper.is_some());
        // Only what this window asked for replaces what it shows; a
        // conversation that starts by itself goes below (its banner says
        // which), so nothing on show disappears.
        if std::mem::take(&mut self.switching) || !self.main.has_messages() {
          self.main.apply(&event);
        } else {
          self.main.start_below(&event);
          self.notice(
            NoticeKind::Warning,
            "chook started another conversation; the one above is saved \
             (the history button lists it)",
          );
        }
        self.history_for = id.clone();
        if resumed && messages > 0 {
          // The earlier messages, to show the conversation in full; until
          // they are here, the view says they are coming.
          self.main.start_loading(messages);
          self.request(method::SESSION_HISTORY, Value::Null, Pending::History);
        }
      }
      Event::HelperUpdate {
        name,
        workspace,
        state,
        model,
        text,
        // `helpers/list` has the whole task.
        ..
      } => self.helper_update(&name, &workspace, state, model, text),
      Event::Helper {
        name,
        workspace,
        event,
      } => self.helper_event(&name, &workspace, *event),
      Event::ContextCompacted(ref c) => {
        self.main.apply(&event);
        self.compacted(c.clone());
      }
      Event::HelperQuestion {
        name,
        workspace,
        question,
      } => self.helper_question(&name, &workspace, question),
      Event::HelperQuestionResolved {
        name,
        workspace,
        id,
        by,
        answer,
      } => {
        self.with_helper(&name, &workspace, |h| {
          if h.question.as_ref().is_some_and(|q| q.id == id) {
            h.question = None;
          }
          h.transcript.question_resolved(id, by, answer.as_deref());
        });
      }
      Event::HelperReport {
        name,
        workspace,
        report,
      } => self.helper_report(&name, &workspace, report),
      Event::BoardPosted { entry } => self.board.add(entry, true),
      Event::MemoryChanged { .. } => self.memory_changed(),
      // Only helper engines send it, to their orchestrator.
      Event::TeamCall { .. } => {}
      // This window's ids are numbers.
      Event::RequestWaiting { .. } => {}
      // The list `initialize` did not wait for (`models_pending`).
      Event::ModelsChanged { models, error } => {
        if !models.is_empty() || self.models.is_empty() {
          self.models = models;
        }
        if let Some(s) = &mut self.server {
          s.models_error = error;
        }
      }
      Event::Rewound(r) => self.rewound(&r),
      Event::McpServer(info) => self.mcp_server(info),
      other => {
        self.main.apply(&other);
      }
    }
  }

  /// Runs `f` on helper `name`, added first if this window has not seen
  /// it yet; counts what it added to the transcript as unread.
  fn with_helper(
    &mut self,
    name: &str,
    workspace: &str,
    f: impl FnOnce(&mut Helper),
  ) {
    self.pass_name(name, workspace);
    if self.helper(name).is_none() {
      self
        .helpers
        .push(Helper::new(name, workspace, HelperState::Running));
    }
    let shown = self.tab == Tab::Helper(name.to_string());
    let h = self.helper_mut(name).expect("added above");
    let before = h.transcript.len();
    f(h);
    if !shown && h.transcript.len() > before {
      h.unread += h.transcript.len() - before;
    }
  }

  /// A helper asks its orchestrator; passed on to the user, it also
  /// pops up.
  fn helper_question(
    &mut self,
    name: &str,
    workspace: &str,
    question: HelperQuestion,
  ) {
    if question.escalated {
      self.notice(
        NoticeKind::Warning,
        format!("helper {name} asks you: {}", question.question),
      );
    }
    self.with_helper(name, workspace, |h| {
      h.transcript.question(&question);
      h.question = Some(question);
    });
  }

  /// A helper's report; a warning or blocker marks it in the sidebar and
  /// pops up.
  fn helper_report(&mut self, name: &str, workspace: &str, r: HelperReport) {
    use p::ReportKind;
    if workspace.is_empty() {
      // Overlapping claims of the orchestrator's own: a notice only.
      self.notice(NoticeKind::Warning, r.text);
      return;
    }
    let kind = match r.kind {
      ReportKind::Warning | ReportKind::Blocker => NoticeKind::Warning,
      _ => NoticeKind::Note,
    };
    if kind == NoticeKind::Warning {
      self.notice(kind, format!("helper {name}: {}", r.text));
    }
    let shown = self.tab == Tab::Helper(name.to_string());
    self.with_helper(name, workspace, |h| {
      h.transcript.push(Entry::Note {
        kind,
        text: format!("{} · {}", r.kind.name(), r.text),
      });
      if r.kind.wakes() && !shown {
        h.warning = Some(r.clone());
      } else if r.kind == ReportKind::DoneEarly {
        h.warning = None;
      }
      h.reports.push(r);
      if h.reports.len() > REPORTS_KEPT {
        h.reports.remove(0);
      }
    });
  }

  /// Answers the question at a limit `id`: go on, or stop with a
  /// summary.
  pub fn answer_continue(&mut self, id: u64, keep_going: bool) {
    if self.ready() {
      self.request(
        method::TURN_CONTINUE,
        json!({"id": id, "keep_going": keep_going}),
        Pending::Plain,
      );
    }
  }

  /// The user answers helper `name`'s open question with `text`.
  /// Returns false when it asks nothing.
  pub fn answer_question(&mut self, name: &str, text: &str) -> bool {
    let text = text.trim();
    let Some(id) = self
      .helper(name)
      .and_then(|h| h.question.as_ref())
      .map(|q| q.id)
    else {
      return false;
    };
    if text.is_empty() || !self.ready() {
      return false;
    }
    self.request(
      method::HELPERS_ANSWER,
      json!({"name": name, "id": id, "text": text}),
      Pending::Plain,
    );
    true
  }

  /// Queues an approval request, shown in `tab`.
  fn ask(&mut self, req: ApprovalRequest, helper: Option<String>, tab: Tab) {
    let dup = self
      .approvals
      .iter()
      .any(|a| a.req.id == req.id && a.helper == helper);
    if dup {
      return;
    }
    if self.approvals.is_empty() {
      self.approval_stage = ApprovalStage::Choose;
    }
    self.approvals.push_back(Asked { req, helper, tab });
  }

  /// An approval request was answered (here, elsewhere or by a cancel).
  fn resolved(&mut self, id: u64, helper: Option<&str>) {
    let is = |a: &Asked| a.req.id == id && a.helper.as_deref() == helper;
    let front = self.approvals.front().is_some_and(is);
    self.approvals.retain(|a| !is(a));
    if front {
      self.approval_stage = ApprovalStage::Choose;
    }
  }

  /// The helpers' questions reach this window (the server agreed).
  pub fn helper_approvals(&self) -> bool {
    self
      .server
      .as_ref()
      .is_some_and(|s| s.capabilities.helper_approvals)
  }

  /// A helper of another workspace goes by `name` now (the one that had
  /// it was merged or dropped): the old entry keeps its workspace name.
  fn pass_name(&mut self, name: &str, workspace: &str) {
    if name == workspace {
      return;
    }
    for h in &mut self.helpers {
      if h.name == name && h.workspace != workspace {
        h.name = h.workspace.clone();
        if self.tab == Tab::Helper(name.to_string()) {
          self.tab = Tab::Helper(h.name.clone());
        }
      }
    }
  }

  fn helper_update(
    &mut self,
    name: &str,
    workspace: &str,
    state: HelperState,
    model: Option<String>,
    text: Option<String>,
  ) {
    self.pass_name(name, workspace);
    let before = self.helper(name).map(|h| h.state);
    if before.is_none() {
      self.helpers.push(Helper::new(name, workspace, state));
    }
    let h = self.helper_mut(name).expect("added above");
    h.state = state;
    if model.is_some() {
      h.model = model;
    }
    if let Some(t) = &text {
      h.line = Some(t.clone());
    }
    if let Some(t) = text {
      let kind = match state {
        HelperState::Failed | HelperState::Timeout => NoticeKind::Warning,
        _ => NoticeKind::Note,
      };
      self.main.push(Entry::Note {
        kind,
        text: t.clone(),
      });
      self.notice(kind, t);
    }
    // A new helper, or one that finished: the sidebar's workspaces
    // change with it.
    if before != Some(state) && (before.is_none() || !h_active(state)) {
      self.refresh_workspaces();
    }
  }

  fn helper_event(&mut self, name: &str, workspace: &str, event: Event) {
    self.pass_name(name, workspace);
    if self.helper(name).is_none() {
      self
        .helpers
        .push(Helper::new(name, workspace, HelperState::Running));
    }
    match &event {
      Event::ApprovalRequested(req) if self.helper_approvals() => {
        let tab = Tab::Helper(name.to_string());
        self.ask(req.clone(), Some(name.to_string()), tab);
      }
      Event::ApprovalResolved { id, .. } => self.resolved(*id, Some(name)),
      _ => {}
    }
    let shown = self.tab == Tab::Helper(name.to_string());
    let h = self.helper_mut(name).expect("added above");
    let before = h.transcript.len();
    match &event {
      Event::Notice { kind, text } => {
        h.transcript.push(Entry::Note {
          kind: *kind,
          text: text.clone(),
        });
      }
      Event::StatusChanged(s) => h.model = Some(s.model.clone()),
      e => {
        h.transcript.apply(e);
      }
    }
    if !shown && h.transcript.len() > before {
      h.unread += h.transcript.len() - before;
    }
  }

  // What the user does.

  /// Sends the composer's text: a turn in the main tab, a message to the
  /// helper in a helper's view, the next task of a finished workspace
  /// in its view. Returns false when nothing was sent.
  pub fn submit(&mut self, text: &str) -> bool {
    self.submit_with(text, Vec::new())
  }

  /// [`Model::submit`] with files, which go only to the main session.
  pub fn submit_with(
    &mut self,
    text: &str,
    files: Vec<p::AttachmentInput>,
  ) -> bool {
    let text = text.trim_end().to_string();
    if (text.trim().is_empty() && files.is_empty()) || !self.ready() {
      return false;
    }
    // A slash command is never sent as a message by mistake.
    let text = match self.slash(&text) {
      Slash::Send(text) => text,
      // The app runs these before it gets here.
      Slash::App(_) => return false,
      Slash::Refuse(why) => {
        self.refuse(why);
        return false;
      }
    };
    if !files.is_empty() && self.tab != Tab::Main {
      self.notice(
        NoticeKind::Warning,
        "files go only to the main conversation, not to helpers".to_string(),
      );
      return false;
    }
    match self.tab.clone() {
      Tab::Main => {
        if self.busy() {
          self.queued.push(Queued {
            id: None,
            text: text.clone(),
          });
        }
        self.last_files = files.clone();
        let mut params = json!({"text": text});
        if !files.is_empty() {
          params["attachments"] = json!(files);
        }
        // `/name args` of a custom command: the engine expands it.
        if let Some(call) = self.custom_call(&text) {
          params["command"] = json!(call);
        }
        self.request(method::TURN_SEND, params, Pending::Send(text, files));
      }
      // A helper waiting on its question gets the text as the answer.
      Tab::Helper(name) if self.answer_question(&name, &text) => {}
      Tab::Helper(name) => {
        self.request(
          method::HELPERS_SEND,
          json!({"name": name, "text": text}),
          Pending::HelperSend(text),
        );
      }
      Tab::Workspace(name) => {
        if !self.workspace_resumable(&name) {
          return false;
        }
        self.request(
          method::WORKSPACES_RESUME,
          json!({"name": name, "text": text}),
          Pending::WorkspaceChanged,
        );
      }
    }
    true
  }

  /// Whether the model in use sees images: what the model list says,
  /// none when it does not know.
  pub fn vision(&self) -> Option<bool> {
    let model = &self.status.as_ref()?.model;
    self.model_vision(model)
  }

  /// Whether `model` sees images, as the model list says.
  pub fn model_vision(&self, model: &str) -> Option<bool> {
    self.models.iter().find(|m| m.id == model)?.vision
  }

  /// Takes the message queued last back for the composer (Esc or Up on
  /// the empty composer); false when there is none to take back yet.
  pub fn withdraw_last(&mut self) -> bool {
    if !self.ready() || self.tab != Tab::Main {
      return false;
    }
    let Some(id) = self.queued.last().and_then(|q| q.id) else {
      return false;
    };
    self.request(
      method::TURN_WITHDRAW,
      json!({ "id": id }),
      Pending::Withdraw,
    );
    true
  }

  /// The engine numbered a queued message.
  fn queued_id(&mut self, text: &str, id: u64) {
    if self.queued.iter().any(|q| q.id == Some(id)) {
      return;
    }
    match self
      .queued
      .iter_mut()
      .find(|q| q.id.is_none() && q.text == text)
    {
      Some(q) => q.id = Some(id),
      None => self.queued.push(Queued {
        id: Some(id),
        text: text.to_string(),
      }),
    }
  }

  /// Text for the composer, after what is waiting for it already.
  fn refill(&mut self, text: String) {
    self.composer_refill = Some(match self.composer_refill.take() {
      Some(before) if !before.trim().is_empty() => {
        format!("{before}\n\n{text}")
      }
      _ => text,
    });
  }

  /// Helpers of the session that are queued or running.
  pub fn helpers_working(&self) -> usize {
    self.helpers.iter().filter(|h| h.active()).count()
  }

  /// Whether the main view's Stop has something to stop: the turn, or
  /// (the answer done) the helpers that still work.
  pub fn main_stoppable(&self) -> bool {
    self.busy() || self.helpers_working() > 0
  }

  /// Stop: the running turn and, as the user's `[helpers]
  /// stop_with_main` says (by default), every helper of the session;
  /// on the main view also when only the helpers work. Returns false
  /// when there is nothing to stop.
  pub fn cancel_turn(&mut self) -> bool {
    let helpers_only = matches!(self.tab, Tab::Main)
      && !self.busy()
      && self.helpers_working() > 0;
    if !self.ready() || !(self.busy() || helpers_only) {
      return false;
    }
    self.request(method::TURN_CANCEL, json!({}), Pending::Stopped);
    true
  }

  /// Stops only the main agent's turn, not its helpers (when the window
  /// leaves the conversation).
  fn cancel_main_turn(&mut self) {
    self.request(
      method::TURN_CANCEL,
      json!({"helpers": false}),
      Pending::Plain,
    );
  }

  /// The approval request on show.
  pub fn approval(&self) -> Option<&ApprovalRequest> {
    self.approvals.front().map(|a| &a.req)
  }

  /// The helper that asks the question on show; none for the session.
  pub fn approval_helper(&self) -> Option<&str> {
    self.approvals.front().and_then(|a| a.helper.as_deref())
  }

  /// The tab whose transcript shows the question on show.
  pub fn approval_tab(&self) -> Option<&Tab> {
    self.approvals.front().map(|a| &a.tab)
  }

  /// Helper `name` waits for an answer.
  pub fn helper_waits(&self, name: &str) -> bool {
    self
      .approvals
      .iter()
      .any(|a| a.helper.as_deref() == Some(name))
  }

  /// A key or button of the approval dialog: `y`, `s`, `p`, `n`, `d`.
  /// `p` and `d` first ask for a confirmation or a reason. Returns
  /// whether the choice was taken.
  pub fn approval_choice(&mut self, decision: Decision) -> bool {
    let Some(asked) = self.approvals.front() else {
      return false;
    };
    let req = &asked.req;
    // A helper cannot write a permanent rule: p is yes for its session.
    let decision = match (&asked.helper, decision) {
      (Some(_), Decision::Permanent) => Decision::Session,
      (_, d) => d,
    };
    if !req.answers.contains(&decision) {
      return false;
    }
    match decision {
      Decision::Permanent => {
        self.approval_stage = ApprovalStage::ConfirmPermanent
      }
      Decision::Decline => self.approval_stage = ApprovalStage::Reason,
      // With choices, yes is the first of them.
      Decision::Yes if !req.choices.is_empty() => {
        self.approval_pick(0);
      }
      d => self.answer(d, None),
    }
    true
  }

  /// Picks choice `i` of the approval on show (a yes with that choice).
  /// Returns whether there is such a choice.
  pub fn approval_pick(&mut self, i: usize) -> bool {
    let Some(choice) = self
      .approvals
      .front()
      .and_then(|a| a.req.choices.get(i))
      .map(|c| c.id.clone())
    else {
      return false;
    };
    self.answer_with(Decision::Yes, None, Some(choice));
    true
  }

  /// Confirms `p` or the reason of `d`.
  pub fn approval_confirm(&mut self, reason: &str) {
    match self.approval_stage {
      ApprovalStage::ConfirmPermanent => self.answer(Decision::Permanent, None),
      ApprovalStage::Reason => {
        let reason = reason.trim();
        let reason = (!reason.is_empty()).then(|| reason.to_string());
        self.answer(Decision::Decline, reason)
      }
      ApprovalStage::Choose => {}
    }
  }

  /// Back from the confirmation or the reason to the choice.
  pub fn approval_back(&mut self) {
    self.approval_stage = ApprovalStage::Choose;
  }

  /// Answers the approval on show; it leaves the queue at once (the
  /// `approval_resolved` event follows).
  pub fn answer(&mut self, decision: Decision, reason: Option<String>) {
    self.answer_with(decision, reason, None);
  }

  fn answer_with(
    &mut self,
    decision: Decision,
    reason: Option<String>,
    choice: Option<String>,
  ) {
    let Some(Asked { req, helper, .. }) = self.approvals.pop_front() else {
      return;
    };
    self.approval_stage = ApprovalStage::Choose;
    let mut params = json!({"id": req.id, "decision": decision});
    if let Some(name) = helper {
      params["name"] = json!(name);
      if let Some(r) = reason {
        params["reason"] = json!(r);
      }
      self.request(method::HELPERS_APPROVE, params, Pending::Answer);
      return;
    }
    if let Some(r) = reason {
      params["reason"] = json!(r);
    }
    if let Some(c) = choice {
      params["choice"] = json!(c);
    }
    self.request(method::APPROVAL_ANSWER, params, Pending::Answer);
  }

  /// Opens the model picker and asks for the list.
  pub fn open_models(&mut self) {
    if !self.ready() {
      return;
    }
    // The session's model: its list may have come before the model was
    // chosen (a provider without a default model).
    let current = self.current_model().map(str::to_string);
    let selected = self
      .models
      .iter()
      .position(|m| m.current || Some(&m.id) == current.as_ref())
      .unwrap_or(0);
    self.dialog = Some(Dialog::Models(Picker {
      selected,
      effort: self.status.as_ref().and_then(|s| s.effort),
      loading: true,
      query: String::new(),
    }));
    self.request(
      method::MODEL_LIST,
      json!({"wait_secs": 30}),
      Pending::Models,
    );
  }

  /// The picker's lines: the models for chat that match its search,
  /// by family (the family of the model in use first, then by name),
  /// each family under its heading when there are several. Models for
  /// embeddings are left out.
  pub fn picker_rows(&self) -> Vec<PickRow> {
    let query = match &self.dialog {
      Some(Dialog::Models(p)) => p.query.to_lowercase(),
      _ => String::new(),
    };
    let words: Vec<&str> = query.split_whitespace().collect();
    let provider = self
      .status
      .as_ref()
      .map(|s| s.provider.to_lowercase())
      .unwrap_or_default();
    let current = self.current_model().map(model_family);
    let mut families: Vec<(String, Vec<usize>)> = Vec::new();
    for (i, m) in self.models.iter().enumerate() {
      if embedding_model(&m.id) {
        continue;
      }
      let family = model_family(&m.id);
      let tier = m.tier.map(|t| format!("{t:?}")).unwrap_or_default();
      let hay =
        format!("{} {} {} {}", m.id, family, tier, provider).to_lowercase();
      if !words.iter().all(|w| hay.contains(w)) {
        continue;
      }
      match families.iter_mut().find(|(f, _)| *f == family) {
        Some((_, list)) => list.push(i),
        None => families.push((family, vec![i])),
      }
    }
    families
      .sort_by_key(|(f, _)| (Some(f) != current.as_ref(), f.to_lowercase()));
    let headed = families.len() > 1;
    let mut rows = Vec::new();
    // With other providers, the session's comes first under its name.
    if !self.providers.is_empty() {
      rows.push(PickRow::Provider(None));
    }
    for (family, list) in families {
      if headed {
        rows.push(PickRow::Family(family));
      }
      rows.extend(list.into_iter().map(PickRow::Model));
    }
    self.provider_rows(&words, &mut rows);
    rows
  }

  /// The models the picker lists, in its order.
  pub fn picker_order(&self) -> Vec<usize> {
    self
      .picker_rows()
      .into_iter()
      .filter_map(|r| match r {
        PickRow::Model(i) => Some(i),
        PickRow::Family(_) | PickRow::Provider(_) | PickRow::Note(_) => None,
      })
      .collect()
  }

  /// The models left out of the picker: those for embeddings.
  pub fn picker_hidden(&self) -> usize {
    self
      .models
      .iter()
      .filter(|m| embedding_model(&m.id))
      .count()
  }

  /// Types into the picker's search: the highlight stays on its model
  /// while it matches, else goes to the first that does.
  pub fn picker_filter(&mut self, text: &str) {
    if let Some(Dialog::Models(p)) = &mut self.dialog {
      p.query = text.to_string();
    }
    let order = self.picker_order();
    let at = match &self.dialog {
      Some(Dialog::Models(p)) => p.selected,
      _ => return,
    };
    if !order.contains(&at)
      && let Some(first) = order.first()
    {
      self.picker_highlight(*first);
    }
  }

  /// Moves the picker's highlight by `delta` lines of its list (around
  /// at the ends).
  pub fn picker_move(&mut self, delta: i32) {
    let order = self.picker_order();
    let Some(Dialog::Models(picker)) = &self.dialog else {
      return;
    };
    if order.is_empty() {
      return;
    }
    let n = order.len() as i64;
    let to = match order.iter().position(|i| *i == picker.selected) {
      Some(at) => (at as i64 + delta as i64).rem_euclid(n),
      None => 0,
    };
    self.picker_highlight(order[to as usize]);
  }

  /// Highlights model `i` (see [`Model::picker_entry`]) with the effort
  /// it would get.
  fn picker_highlight(&mut self, i: usize) {
    let status_effort = self.status.as_ref().and_then(|s| s.effort);
    let current = self.current_model().map(str::to_string);
    let Some((other, m)) = self.picker_entry(i) else {
      return;
    };
    let m = m.clone();
    let same = other.is_none() && current.as_deref() == Some(m.id.as_str());
    if let Some(Dialog::Models(picker)) = &mut self.dialog {
      picker.selected = i;
      picker.effort = if same {
        status_effort
      } else {
        m.start_level.or(m.default_level)
      };
      // Keep the level within what the model takes.
      if let Some(e) = picker.effort
        && !m.levels.is_empty()
        && !m.levels.contains(&e)
      {
        picker.effort = m.levels.last().copied();
      }
    }
  }

  /// Highlights model `i` (see [`Model::picker_entry`]).
  pub fn picker_select(&mut self, i: usize) {
    self.picker_highlight(i);
  }

  /// Moves the picker's effort by `delta` levels of the highlighted model.
  pub fn picker_effort(&mut self, delta: i32) {
    let Some(Dialog::Models(picker)) = &self.dialog else {
      return;
    };
    let Some((_, m)) = self.picker_entry(picker.selected) else {
      return;
    };
    let levels = m.levels.clone();
    let Some(Dialog::Models(picker)) = &mut self.dialog else {
      return;
    };
    if levels.is_empty() {
      return;
    }
    let at = picker
      .effort
      .and_then(|e| levels.iter().position(|l| *l == e))
      .unwrap_or(0) as i32;
    let i = (at + delta).clamp(0, levels.len() as i32 - 1);
    picker.effort = Some(levels[i as usize]);
  }

  /// Sets the picker's effort.
  pub fn picker_set_effort(&mut self, effort: Effort) {
    if let Some(Dialog::Models(picker)) = &mut self.dialog {
      picker.effort = Some(effort);
    }
  }

  /// Applies the picker: `model/set`, or `effort/set` when only the
  /// level changed, or `provider/set` for a model of another provider.
  /// Closes the dialog.
  pub fn picker_apply(&mut self) {
    let order = self.picker_order();
    if !matches!(self.dialog, Some(Dialog::Models(_))) {
      return;
    }
    // Nothing matches the search: nothing to apply.
    if order.is_empty() && self.picker_len() > 0 {
      return;
    }
    let Some(Dialog::Models(picker)) = self.dialog.take() else {
      return;
    };
    let Some((other, m)) = self.picker_entry(picker.selected) else {
      return;
    };
    let id = m.id.clone();
    if let Some(g) = other {
      let name = self.providers[g].name.clone();
      self.set_provider(&name, &id, picker.effort);
      return;
    }
    let same = self.current_model() == Some(id.as_str());
    if same {
      let now = self.status.as_ref().and_then(|s| s.effort);
      if let Some(e) = picker.effort
        && Some(e) != now
      {
        self.set_effort(e);
      }
      return;
    }
    let mut params = json!({"model": id});
    if let Some(e) = picker.effort {
      params["effort"] = json!(e);
    }
    self.request(method::MODEL_SET, params, Pending::Changed);
  }

  /// The effort levels the model in use takes, lowest first.
  pub fn effort_levels(&self) -> Vec<Effort> {
    let current = self.current_model();
    self
      .models
      .iter()
      .find(|m| Some(m.id.as_str()) == current)
      .map(|m| m.levels.clone())
      .unwrap_or_default()
  }

  /// Opens the effort meter of the model in use (if it has levels).
  pub fn open_effort(&mut self) {
    if self.ready() && !self.effort_levels().is_empty() {
      self.dialog = Some(Dialog::Effort);
    }
  }

  /// Moves the effort of the model in use by `delta` levels, at once.
  pub fn effort_step(&mut self, delta: i32) {
    let levels = self.effort_levels();
    if levels.is_empty() {
      return;
    }
    let now = self.status.as_ref().and_then(|s| s.effort);
    let at = now
      .and_then(|e| levels.iter().position(|l| *l == e))
      .unwrap_or(0) as i32;
    let i = (at + delta).clamp(0, levels.len() as i32 - 1) as usize;
    if Some(levels[i]) != now {
      self.set_effort(levels[i]);
      // Shown at once, so the next step starts from it; the engine's
      // status_changed confirms it.
      if let Some(s) = &mut self.status {
        s.effort = Some(levels[i]);
      }
    }
  }

  /// Opens the mode picker with the mode in use highlighted.
  pub fn open_mode(&mut self) {
    if !self.ready() {
      return;
    }
    let now = self.status.as_ref().map(|s| s.mode);
    let selected = MODES.iter().position(|m| Some(*m) == now).unwrap_or(0);
    self.dialog = Some(Dialog::Mode { selected });
  }

  /// Moves the mode picker's highlight.
  pub fn mode_move(&mut self, delta: i32) {
    if let Some(Dialog::Mode { selected }) = &mut self.dialog {
      let n = MODES.len() as i64;
      *selected = (*selected as i64 + delta as i64).rem_euclid(n) as usize;
    }
  }

  /// Switches to mode `i` of [`MODES`] and closes the picker.
  pub fn mode_pick(&mut self, i: usize) {
    if let Some(m) = MODES.get(i) {
      if matches!(self.dialog, Some(Dialog::Mode { .. })) {
        self.dialog = None;
      }
      if self.status.as_ref().map(|s| s.mode) != Some(*m) {
        self.set_mode(*m);
      }
    }
  }

  pub fn set_effort(&mut self, effort: Effort) {
    if self.ready() {
      self.request(
        method::EFFORT_SET,
        json!({"effort": effort}),
        Pending::Changed,
      );
    }
  }

  pub fn set_mode(&mut self, mode: Mode) {
    if self.ready() {
      self.request(method::MODE_SET, json!({"mode": mode}), Pending::Changed);
    }
  }

  /// The next mode, as Shift+Tab in the terminal.
  /// Whether chook orchestrates its helpers, for the rest of the
  /// session (`helpers/orchestrate`); the status says when it is set.
  pub fn set_orchestrate(&mut self, on: bool) {
    self.request(
      method::HELPERS_ORCHESTRATE,
      json!({"on": on}),
      Pending::Changed,
    );
  }

  pub fn cycle_mode(&mut self) {
    let Some(now) = self.status.as_ref().map(|s| s.mode) else {
      return;
    };
    let i = MODES.iter().position(|m| *m == now).unwrap_or(0);
    self.set_mode(MODES[(i + 1) % MODES.len()]);
  }

  /// Starts a new conversation. While chook works on this one, asks
  /// first ([`Dialog::ConfirmSwitch`]): the engine would start it only
  /// when the turn is over, emptying the view long after the click.
  pub fn new_session(&mut self) {
    if !self.ready() {
      return;
    }
    if self.busy() {
      self.dialog = Some(Dialog::ConfirmSwitch(None));
      return;
    }
    self.dialog = None;
    self.tab = Tab::Main;
    self.switching = true;
    self.request(method::SESSION_NEW, Value::Null, Pending::SessionInfo);
  }

  /// The answer to [`Dialog::ConfirmSwitch`]: stops the turn, then
  /// starts the new conversation or resumes the one asked for.
  pub fn switch_confirmed(&mut self) {
    let Some(Dialog::ConfirmSwitch(to)) = self.dialog.take() else {
      return;
    };
    // Its helpers go on in their workspaces, as before.
    if self.ready() && self.busy() {
      self.cancel_main_turn();
    }
    self.tab = Tab::Main;
    self.switching = true;
    match to {
      None => {
        self.request(method::SESSION_NEW, Value::Null, Pending::SessionInfo)
      }
      Some(id) => self.request(
        method::SESSION_RESUME,
        json!({"id": id}),
        Pending::SessionInfo,
      ),
    }
  }

  /// The history of the conversation on show was asked for (a rewind
  /// reloads it).
  pub(super) fn mark_history_asked(&mut self) {
    if let Some(id) = self.status.as_ref().and_then(|s| s.conversation.clone())
    {
      self.history_for = Some(id);
    }
  }

  /// The status names a saved conversation of which the view shows
  /// nothing (it was emptied, or its history never came): shows it
  /// again from `session/history`, once per conversation.
  fn check_history(&mut self) {
    let Some(id) = self.status.as_ref().and_then(|s| s.conversation.clone())
    else {
      return;
    };
    if self.switching
      || self.main.has_messages()
      || self.history_for.as_ref() == Some(&id)
    {
      return;
    }
    self.history_for = Some(id);
    self.request(method::SESSION_HISTORY, Value::Null, Pending::History);
  }

  /// Opens the list of saved conversations.
  /// The session's folders (from the status; empty without file tools).
  pub fn folders(&self) -> &[p::FolderInfo] {
    self
      .status
      .as_ref()
      .map(|s| s.folders.as_slice())
      .unwrap_or_default()
  }

  /// The saved project the session opened, if any.
  pub fn project(&self) -> Option<&str> {
    self.status.as_ref().and_then(|s| s.project.as_deref())
  }

  /// Opens the folders popover.
  pub fn open_folders(&mut self) {
    if self.ready() && !self.folders().is_empty() {
      self.dialog = Some(Dialog::Folders);
    }
  }

  /// Asks the engine to add `path` (absolute) as a folder; its answer
  /// becomes [`Model::restart`]. False when nothing was sent.
  pub fn folders_add(&mut self, path: &str, read_only: bool) -> bool {
    let path = path.trim();
    if !self.ready() || path.is_empty() || self.folders_busy {
      return false;
    }
    self.folders_busy = true;
    self.request(
      method::FOLDERS_ADD,
      json!({"path": path, "read_only": read_only}),
      Pending::Folders(FolderChange::Add(path.to_string(), read_only)),
    );
    true
  }

  /// Asks the engine to leave out the folder `name`.
  pub fn folders_remove(&mut self, name: &str) -> bool {
    if !self.ready() || self.folders_busy {
      return false;
    }
    self.folders_busy = true;
    self.request(
      method::FOLDERS_REMOVE,
      json!({"name": name}),
      Pending::Folders(FolderChange::Remove(name.to_string())),
    );
    true
  }

  pub fn open_sessions(&mut self) {
    if self.ready() {
      self.dialog = Some(Dialog::Sessions {
        list: None,
        selected: 0,
        query: String::new(),
        found: None,
        error: None,
      });
      self.request(method::SESSION_LIST, Value::Null, Pending::Sessions);
      // Whether the history is on, so the field can say what it searches.
      self.request(
        method::HISTORY_SEARCH,
        json!({"query": ""}),
        Pending::HistorySearch(String::new()),
      );
    }
  }

  /// The search field of the session list changed: the titles that have
  /// `text` at once, and with the history on what was said, when the
  /// answer comes.
  pub fn sessions_search(&mut self, text: &str) {
    let Some(Dialog::Sessions {
      query,
      selected,
      found,
      ..
    }) = &mut self.dialog
    else {
      return;
    };
    if *query == text {
      return;
    }
    *query = text.to_string();
    *selected = 0;
    let enabled = found.as_ref().is_some_and(|f| f.enabled);
    if let Some(f) = found.as_mut() {
      f.hits.clear();
    }
    if enabled && !text.trim().is_empty() {
      self.request(
        method::HISTORY_SEARCH,
        json!({"query": text, "limit": 8}),
        Pending::HistorySearch(text.to_string()),
      );
    }
  }

  /// The rows of the session list: the saved conversations whose title
  /// or folder has the query, then the passages of earlier conversations
  /// that match it.
  pub fn sessions_rows(&self) -> Vec<SessionRow> {
    let Some(Dialog::Sessions {
      list, query, found, ..
    }) = &self.dialog
    else {
      return Vec::new();
    };
    let want = query.trim().to_lowercase();
    let mut rows: Vec<SessionRow> = list
      .iter()
      .flatten()
      .filter(|s| {
        want.is_empty()
          || s.title.to_lowercase().contains(&want)
          || s
            .root
            .as_deref()
            .is_some_and(|r| r.to_lowercase().contains(&want))
      })
      .map(|s| SessionRow::Saved(s.clone()))
      .collect();
    if !want.is_empty()
      && let Some(f) = found
    {
      rows.extend(f.hits.iter().cloned().map(SessionRow::Said));
    }
    rows
  }

  /// The history is on: the search field also searches what was said.
  pub fn sessions_search_content(&self) -> bool {
    matches!(
      &self.dialog,
      Some(Dialog::Sessions { found: Some(f), .. }) if f.enabled
    )
  }

  /// Moves the highlight in the session list.
  pub fn sessions_move(&mut self, delta: i32) {
    let n = self.sessions_rows().len() as i64;
    if let Some(Dialog::Sessions { selected, .. }) = &mut self.dialog
      && n > 0
    {
      *selected = (*selected as i64 + delta as i64).rem_euclid(n) as usize;
    }
  }

  /// Resumes the highlighted conversation, or `id`.
  pub fn resume(&mut self, id: Option<String>) {
    let id = id.or_else(|| match &self.dialog {
      Some(Dialog::Sessions { selected, .. }) => self
        .sessions_rows()
        .get(*selected)
        .map(|r| r.id().to_string()),
      _ => None,
    });
    let Some(id) = id else {
      return;
    };
    if self.busy() {
      self.dialog = Some(Dialog::ConfirmSwitch(Some(id)));
      return;
    }
    self.dialog = None;
    self.tab = Tab::Main;
    self.switching = true;
    self.request(
      method::SESSION_RESUME,
      json!({"id": id}),
      Pending::SessionInfo,
    );
  }

  /// Gives the current conversation a name.
  pub fn rename(&mut self, name: &str) {
    let name = name.trim();
    if self.ready() && !name.is_empty() {
      self.request(
        method::SESSION_RENAME,
        json!({"name": name}),
        Pending::SessionInfo,
      );
    }
  }

  pub fn close_dialog(&mut self) {
    if let Some(Dialog::Instructions(v)) = self.dialog.take() {
      self.instructions_closed = Some(v);
    }
  }

  /// What the sidebar lists, in order: the session itself, its
  /// helpers, then the workspaces that have no helper here (earlier
  /// sessions' ones). Ctrl+1 to 9 pick from it.
  pub fn targets(&self) -> Vec<Tab> {
    let mut out = vec![Tab::Main];
    out.extend(self.helpers.iter().map(|h| Tab::Helper(h.name.clone())));
    for w in self.listed_workspaces() {
      out.push(Tab::Workspace(w.name.clone()));
    }
    out
  }

  /// The listed workspaces that no helper of this session stands for.
  pub fn listed_workspaces(&self) -> Vec<&WorkspaceInfo> {
    let Some(list) = &self.workspaces.list else {
      return Vec::new();
    };
    list
      .workspaces
      .iter()
      .filter(|w| {
        !self
          .helpers
          .iter()
          .any(|h| h.workspace == w.name || h.name == w.display_name())
      })
      .collect()
  }

  /// Shows target `i` of [`targets`](Self::targets): 0 is the main
  /// session, then the helpers, then the other workspaces.
  pub fn select_tab(&mut self, i: usize) {
    if let Some(tab) = self.targets().get(i).cloned() {
      self.select(tab);
    }
  }

  /// Shows `tab`: a helper's unread count goes, a workspace's details
  /// are asked for.
  pub fn select(&mut self, tab: Tab) {
    match &tab {
      Tab::Main => {}
      Tab::Helper(name) => {
        let Some(h) = self.helper_mut(name) else {
          return;
        };
        h.unread = 0;
        // Its warning is seen now.
        h.warning = None;
      }
      Tab::Workspace(name) => {
        let name = name.clone();
        self.select_workspace(&name);
        return;
      }
    }
    if matches!(&self.dialog, Some(Dialog::RenameHelper(_))) {
      self.dialog = None;
    }
    self.tab = tab;
  }

  /// The index of the shown tab in [`targets`](Self::targets).
  pub fn tab_index(&self) -> usize {
    self
      .targets()
      .iter()
      .position(|t| *t == self.tab)
      .unwrap_or(0)
  }

  /// The next (or previous) agent: the session itself and its helpers.
  pub fn cycle_tab(&mut self, forward: bool) {
    let n = self.helpers.len() + 1;
    let i = match &self.tab {
      Tab::Main | Tab::Workspace(_) => 0,
      Tab::Helper(_) => self.tab_index(),
    };
    self.select_tab(if forward {
      (i + 1) % n
    } else {
      (i + n - 1) % n
    });
  }

  /// Stops one of the model's commands (the card's Stop button). The
  /// main session's: a helper's commands end with the helper.
  pub fn command_stop(&mut self, id: u64) {
    if !matches!(self.tab, Tab::Main) {
      self.notice(
        NoticeKind::Note,
        "a helper's commands end with the helper (cancel it to stop them)",
      );
      return;
    }
    self.request(method::COMMANDS_STOP, json!({"id": id}), Pending::Plain);
  }

  pub fn helper_cancel(&mut self, name: &str) {
    self.request(
      method::HELPERS_CANCEL,
      json!({"name": name}),
      Pending::Plain,
    );
  }

  /// Merges a helper's work; the engine asks through an approval first,
  /// which is shown in the helper's tab.
  pub fn helper_merge(&mut self, name: &str) {
    self.merging = Some(name.to_string());
    self.request(
      method::HELPERS_MERGE,
      json!({"name": name}),
      Pending::Merged,
    );
  }

  /// Asks for a new short name for a helper.
  pub fn helper_rename_open(&mut self, name: &str) {
    self.dialog = Some(Dialog::RenameHelper(name.to_string()));
  }

  /// Renames the helper the dialog is about. Returns false (and keeps
  /// the dialog) for an empty name.
  pub fn helper_rename(&mut self, new_name: &str) -> bool {
    let new_name = new_name.trim().to_string();
    let Some(Dialog::RenameHelper(name)) = &self.dialog else {
      return false;
    };
    if new_name.is_empty() {
      return false;
    }
    let name = name.clone();
    self.dialog = None;
    self.request(
      method::HELPERS_RENAME,
      json!({"name": name, "new_name": new_name}),
      Pending::HelperRenamed(name, new_name),
    );
    true
  }

  /// The stale workspaces of the list: finished, never merged, unchanged
  /// for the project's `stale_days`.
  pub fn stale_workspaces(&self) -> Vec<&WorkspaceInfo> {
    let Some(list) = &self.workspaces.list else {
      return Vec::new();
    };
    list
      .workspaces
      .iter()
      .filter(|w| w.stale && !w.live)
      .collect()
  }

  /// Some workspace sizes are still being measured.
  pub fn workspaces_measuring(&self) -> bool {
    self
      .workspaces
      .list
      .as_ref()
      .is_some_and(|l| l.disk_pending)
  }

  /// Asks for the workspaces again (the sidebar lists them).
  pub fn open_workspaces(&mut self) {
    if self.ready() {
      self.request(method::WORKSPACES_LIST, Value::Null, Pending::Workspaces);
    }
  }

  /// The list again after a change, where the server has helpers.
  fn refresh_workspaces(&mut self) {
    let helpers = self.server.as_ref().is_some_and(|s| s.capabilities.helpers);
    if helpers {
      self.open_workspaces();
    }
  }

  /// The name of the workspace on show.
  fn workspace_name(&self) -> Option<String> {
    match &self.tab {
      Tab::Workspace(name) => Some(name.clone()),
      _ => None,
    }
  }

  /// The workspace on show, in full once `workspaces/get` answered.
  pub fn shown_workspace(&self) -> Option<&WorkspaceInfo> {
    let name = self.workspace_name()?;
    let w = &self.workspaces;
    w.details
      .as_ref()
      .filter(|d| d.name == name)
      .or_else(|| w.get(&name))
  }

  fn workspace_details(&mut self) {
    if let Some(name) = self.workspace_name() {
      self.request(
        method::WORKSPACES_GET,
        json!({"name": name}),
        Pending::WorkspaceGet,
      );
    }
  }

  /// Shows workspace `name`: its helper's view when the helper belongs
  /// to this session, else the workspace's own view with its files.
  pub fn select_workspace(&mut self, name: &str) {
    let Some(w) = self.workspaces.get(name).cloned() else {
      return;
    };
    if w.this_session {
      let short = w.display_name().to_string();
      if self.helper(&short).is_none() && self.helper(&w.name).is_none() {
        self.helpers.push(Helper::new(&short, &w.name, w.state));
        self.request(
          method::HELPERS_EVENTS,
          json!({"name": short, "limit": 200}),
          Pending::HelperEvents(short.clone()),
        );
      }
      let tab = self
        .helpers
        .iter()
        .find(|h| h.name == short || h.workspace == w.name)
        .map(|h| Tab::Helper(h.name.clone()));
      if let Some(tab) = tab {
        self.select(tab);
      }
      return;
    }
    if self.tab != Tab::Workspace(w.name.clone()) {
      self.workspaces.details = None;
      self.workspaces.stage = WorkspaceStage::List;
    }
    if matches!(&self.dialog, Some(Dialog::RenameHelper(_))) {
      self.dialog = None;
    }
    self.tab = Tab::Workspace(w.name.clone());
    self.workspace_details();
  }

  /// A finished workspace takes a next task (`workspaces/resume`).
  pub fn workspace_resumable(&self, name: &str) -> bool {
    use HelperState as S;
    self.workspaces.get(name).is_some_and(|w| {
      matches!(w.state, S::Done | S::Failed | S::Timeout | S::Interrupted)
    })
  }

  /// Merges the workspace on show; the engine asks first.
  pub fn workspace_merge(&mut self) {
    if let Some(name) = self.workspace_name() {
      self.request(
        method::WORKSPACES_MERGE,
        json!({"name": name}),
        Pending::WorkspaceChanged,
      );
    }
  }

  /// Sets what the workspace's view asks before an action.
  pub fn workspace_stage(&mut self, stage: WorkspaceStage) {
    self.workspaces.stage = stage;
  }

  /// Carries out the action the workspace's view asked about; `text` is
  /// the field's text (a new name, a message). Returns false when the
  /// text is missing (the question stays).
  pub fn workspace_confirm(&mut self, text: &str) -> bool {
    let stage = self.workspaces.stage.clone();
    let text = text.trim();
    match stage {
      WorkspaceStage::List => return false,
      WorkspaceStage::ConfirmDrop(name) => self.request(
        method::WORKSPACES_DROP,
        json!({"name": name}),
        Pending::WorkspaceChanged,
      ),
      WorkspaceStage::ConfirmPrune => self.request(
        method::WORKSPACES_PRUNE,
        Value::Null,
        Pending::WorkspacePruned,
      ),
      WorkspaceStage::ConfirmPruneStale => self.request(
        method::WORKSPACES_PRUNE,
        json!({"stale": true}),
        Pending::WorkspacePruned,
      ),
      WorkspaceStage::Rename(name) => {
        if text.is_empty() {
          return false;
        }
        self.request(
          method::WORKSPACES_RENAME,
          json!({"name": name, "new_name": text}),
          Pending::WorkspaceChanged,
        );
      }
      WorkspaceStage::Resume(name) => {
        if text.is_empty() {
          return false;
        }
        self.request(
          method::WORKSPACES_RESUME,
          json!({"name": name, "text": text}),
          Pending::WorkspaceChanged,
        );
      }
    }
    self.workspace_stage(WorkspaceStage::List);
    true
  }

  /// Asks before dropping a helper's workspace.
  pub fn helper_drop(&mut self, name: &str) {
    self.dialog = Some(Dialog::ConfirmDrop(name.to_string()));
  }

  /// Drops the workspace the confirmation was about, and its tab.
  pub fn helper_drop_confirmed(&mut self) {
    let Some(Dialog::ConfirmDrop(name)) = self.dialog.take() else {
      return;
    };
    self.request(
      method::HELPERS_DROP,
      json!({"name": name}),
      Pending::Changed,
    );
    if self.tab == Tab::Helper(name.clone()) {
      self.tab = Tab::Main;
    }
    self.helpers.retain(|h| h.name != name);
  }

  /// Asks the server to stop (the window is closing).
  pub fn shutdown(&mut self) {
    if self.ready() {
      self.request(method::SHUTDOWN, Value::Null, Pending::Plain);
    }
  }
}

/// Queued or running.
fn h_active(s: HelperState) -> bool {
  matches!(
    s,
    HelperState::Created | HelperState::Queued | HelperState::Running
  )
}

fn parse<T: DeserializeOwned>(v: Value) -> Result<T, serde_json::Error> {
  serde_json::from_value(v)
}

#[cfg(test)]
mod tests {
  use super::*;

  /// The `initialize` answer of a server with two models.
  fn init_line(helpers: bool) -> String {
    json!({"jsonrpc": "2.0", "id": 1, "result": {
      "protocol_version": 1, "server_version": "0.1.0",
      "capabilities": {"approvals": true, "helpers": helpers,
                       "reasoning": false},
      "models": [
        {"id": "small", "tier": "light", "levels": [], "current": false,
         "price": {"input": 0.1, "output": 0.4}},
        {"id": "big", "tier": "frontier", "levels": ["low", "high", "max"],
         "start_level": "high", "current": true}
      ],
      "status": {"model": "big", "effort": "high", "provider": "work",
                 "mode": "ask", "tools": true, "busy": false, "helpers": []},
      "sandbox": {"root": "/p", "locked": true,
                  "lock": "Landlock fully enforced (ABI 7)",
                  "helpers": helpers},
      "fact": "Chickens dream."
    }})
    .to_string()
  }

  fn event(v: Value) -> String {
    json!({"jsonrpc": "2.0", "method": "event", "params": v}).to_string()
  }

  pub(super) fn ready(helpers: bool) -> Model {
    let mut m = Model::new();
    m.take_outbox();
    m.line(&init_line(helpers));
    m.take_outbox();
    m
  }

  pub(super) fn methods(out: &[Request]) -> Vec<&str> {
    out.iter().map(|r| r.method.as_str()).collect()
  }

  #[test]
  fn a_model_list_that_comes_after_initialize_fills_the_picker() {
    let mut m = Model::new();
    m.take_outbox();
    // chook 0.2.9 answers at once; the list follows as an event.
    m.line(
      &json!({"jsonrpc": "2.0", "id": 1, "result": {
        "protocol_version": 1, "server_version": "0.2.9",
        "capabilities": {"approvals": true, "helpers": false,
                         "reasoning": false},
        "models": [], "models_pending": true,
        "status": {"model": "", "provider": "gw", "mode": "ask",
                   "tools": true, "busy": false, "helpers": []},
        "sandbox": {"root": "/p", "locked": true, "lock": "Landlock",
                    "helpers": false}}})
      .to_string(),
    );
    assert!(m.ready());
    assert!(m.models.is_empty());
    m.line(&event(json!({"type": "models_changed", "models": [
      {"id": "big", "levels": [], "current": false, "recommended": true},
      {"id": "small", "levels": [], "current": false}
    ]})));
    assert_eq!(m.models.len(), 2);
    assert!(m.models[0].recommended);
    // The model chosen after the list came: the picker starts on it.
    let mut status = m.status.clone().unwrap();
    status.model = "small".into();
    m.line(&event(
      serde_json::to_value(Event::StatusChanged(Box::new(status))).unwrap(),
    ));
    m.open_models();
    match &m.dialog {
      Some(Dialog::Models(p)) => assert_eq!(p.selected, 1),
      other => panic!("{other:?}"),
    }
    // A list that could not be read says why.
    m.line(&event(json!({"type": "models_changed", "models": [],
                         "error": "no answer within 90 s"})));
    assert_eq!(m.models.len(), 2, "the list is kept");
    let error = m.server.as_ref().unwrap().models_error.clone();
    assert_eq!(error.as_deref(), Some("no answer within 90 s"));
  }

  #[test]
  fn initialize_comes_first_and_fills_the_state() {
    let mut m = Model::new();
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["initialize"]);
    assert_eq!(out[0].params["protocol_version"], 1);
    assert_eq!(out[0].params["client_name"], "chook-gui");
    assert!(!m.submit("too early"), "nothing before the answer");
    m.line(&init_line(true));
    assert!(m.ready());
    let server = m.server.as_ref().unwrap();
    assert_eq!(server.fact.as_deref(), Some("Chickens dream."));
    assert!(server.sandbox.locked);
    assert_eq!(m.current_model(), Some("big"));
    assert_eq!(m.models.len(), 2);
    // Helpers already running get their views; the workspaces fill the
    // sidebar.
    assert_eq!(
      methods(&m.take_outbox()),
      ["helpers/list", "workspaces/list"]
    );
  }

  #[test]
  fn asks_for_the_update_check_and_shows_a_new_release_as_a_notice() {
    let mut m = Model::new();
    let out = m.take_outbox();
    assert_eq!(out[0].params["update_check"], true);
    m.line(&init_line(false));
    m.take_outbox();
    m.line(&event(
      json!({"type": "update_available", "version": "0.2.0",
      "current": "0.1.0",
      "url": "https://github.com/KRuskowski/chook/releases/tag/v0.2.0"}),
    ));
    assert_eq!(
      m.take_notices(),
      [(
        NoticeKind::Note,
        "chook 0.2.0 is out (you have 0.1.0): \
         https://github.com/KRuskowski/chook/releases/tag/v0.2.0"
          .to_string()
      )]
    );
  }

  #[test]
  fn the_update_notice_says_what_happens_next() {
    let mut m = ready(false);
    m.line(&event(
      json!({"type": "update_available", "version": "0.2.0",
      "current": "0.1.0", "url": "https://x",
      "note": "It is installed the next time you start chook."}),
    ));
    assert_eq!(
      m.take_notices()[0].1,
      "chook 0.2.0 is out (you have 0.1.0): https://x It is installed the \
       next time you start chook."
    );
  }

  #[test]
  fn the_engines_version_build_and_newer_release_are_kept() {
    let m = ready(false);
    let s = m.server.as_ref().unwrap();
    assert_eq!(s.version, "0.1.0");
    // From chook before 0.2.3: no build.
    assert_eq!(s.build, None);
    let mut init: Value = serde_json::from_str(&init_line(false)).unwrap();
    init["result"]["build"] = json!({"commit": "abc1234",
      "date": "2026-11-30", "target": "x86_64-unknown-linux-gnu"});
    let mut m = Model::new();
    m.line(&init.to_string());
    let build = m.server.as_ref().unwrap().build.clone().unwrap();
    assert_eq!(build.commit.as_deref(), Some("abc1234"));
    assert_eq!(build.target, "x86_64-unknown-linux-gnu");
    m.line(&event(
      json!({"type": "update_available", "version": "0.2.0",
      "current": "0.1.0", "url": "https://x", "note": "Soon."}),
    ));
    assert_eq!(
      m.server.as_ref().unwrap().update,
      Some(("0.2.0".into(), "https://x".into(), Some("Soon.".into())))
    );
  }

  #[test]
  fn a_refused_initialize_is_a_failure_with_the_reason() {
    let mut m = Model::new();
    m.line(
      &json!({"jsonrpc": "2.0", "id": 1, "error":
        {"code": -32600, "message": "speaks protocol version 2"}})
      .to_string(),
    );
    assert_eq!(m.phase, Phase::Failed("speaks protocol version 2".into()));
    m.handle(Incoming::Closed("exit status 1".into()));
    assert!(matches!(m.phase, Phase::Failed(_)));
  }

  #[test]
  fn a_server_that_dies_while_starting_fails_and_keeps_its_log() {
    let mut m = Model::new();
    m.handle(Incoming::Log("error: no key for provider".into()));
    m.handle(Incoming::Closed("exit status 1".into()));
    assert_eq!(m.phase, Phase::Failed("exit status 1".into()));
    assert_eq!(m.log.back().unwrap(), "error: no key for provider");
  }

  #[test]
  fn a_turn_streams_and_ends() {
    let mut m = ready(false);
    assert!(m.submit("fix it\n"));
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["turn/send"]);
    assert_eq!(out[0].params["text"], "fix it");
    m.line(
      &json!({"jsonrpc": "2.0", "id": 2,
                   "result": {"queued": false}})
      .to_string(),
    );
    m.line(&event(json!({"type": "user_message", "text": "fix it"})));
    assert!(m.busy());
    m.line(&event(json!({"type": "request_started", "model": "big"})));
    m.line(&event(json!({"type": "assistant_delta", "text": "Do"})));
    m.line(&event(json!({"type": "assistant_delta", "text": "ne."})));
    m.line(&event(json!({"type": "request_finished",
                         "interrupted": false})));
    m.line(&event(json!({"type": "turn_finished", "outcome": "answer",
      "model": "big", "usage": {"prompt_tokens": 10,
      "completion_tokens": 2, "elapsed_ms": 900}, "interrupted": false,
      "added": true, "nothing": false, "retry": false, "max_rounds": 30})));
    assert!(!m.busy());
    let last = m.status.as_ref().unwrap().last.clone().unwrap();
    assert_eq!(last.prompt_tokens, Some(10));
    let texts: Vec<_> = m
      .main
      .items()
      .iter()
      .filter_map(|i| match &i.entry {
        Entry::Assistant { text, .. } => Some(text.as_str()),
        _ => None,
      })
      .collect();
    assert_eq!(texts, ["Done."]);
  }

  #[test]
  fn the_end_of_a_turn_ends_busy_even_without_a_status() {
    let mut m = ready(false);
    m.line(&event(json!({"type": "status_changed", "model": "big",
      "provider": "work", "mode": "ask", "tools": true, "busy": true,
      "helpers": []})));
    assert!(m.busy());
    m.line(&event(json!({"type": "turn_finished", "outcome": "answer",
      "model": "big", "usage": {"elapsed_ms": 1}, "interrupted": false,
      "added": true, "nothing": false, "retry": false, "max_rounds": 30,
      "budget": {"spend": 2.5, "max": 10.0}})));
    assert!(!m.busy());
    let s = m.status.as_ref().unwrap();
    assert_eq!(s.budget.spend, Some(2.5));
  }

  fn usage_updated(round: u64, cost: f64) -> String {
    event(json!({"type": "usage_updated", "source": "answer",
      "request": {"prompt_tokens": 1000, "completion_tokens": 50,
                  "cost": 0.01, "elapsed_ms": 400},
      "turn": {"prompt_tokens": 1000 * round, "completion_tokens": 50 * round,
               "cost": cost, "elapsed_ms": 400 * round},
      "session_cost": cost, "helpers_cost": 0.5,
      "context": {"window": 100000, "used": 10000 * round,
                  "reported": true, "auto_compact": true, "threshold": 0.8},
      "budget": {"spend": 2.0 + cost, "max": 10.0}}))
  }

  #[test]
  fn usage_moves_on_after_each_request_of_a_turn() {
    let mut m = ready(false);
    m.line(&event(json!({"type": "status_changed", "model": "big",
      "provider": "work", "mode": "ask", "tools": true, "busy": true,
      "helpers": [], "session_cost": 0.0})));
    for round in 1..=3 {
      m.line(&usage_updated(round, 0.01 * round as f64));
      let s = m.status.as_ref().unwrap();
      assert_eq!(s.session_cost, Some(0.01 * round as f64));
      assert_eq!(s.helpers_cost, Some(0.5));
      assert_eq!(s.context.as_ref().unwrap().used, 10000 * round);
      assert_eq!(s.budget.spend, Some(2.0 + 0.01 * round as f64));
      let turn = s.turn.as_ref().unwrap();
      assert_eq!(turn.prompt_tokens, Some(1000 * round));
      // The conversation's totals (the sidebar) follow too.
      assert_eq!(m.main.totals.tokens(), 1050 * round);
      assert!(m.busy());
    }
    // The status bar shows the answer so far and the session's total.
    let s = m.status.as_ref().unwrap();
    let total = crate::view::session_total(s).unwrap();
    assert!((total - 0.53).abs() < 1e-9, "{total}");
    m.line(&event(json!({"type": "turn_finished", "outcome": "answer",
      "model": "big", "usage": {"prompt_tokens": 3000,
      "completion_tokens": 150, "cost": 0.03, "elapsed_ms": 1200},
      "interrupted": false, "added": true, "nothing": false,
      "retry": false, "max_rounds": 30})));
    let s = m.status.as_ref().unwrap();
    assert!(s.turn.is_none());
    assert_eq!(s.last.as_ref().unwrap().prompt_tokens, Some(3000));
    // Counted once, not again at the end.
    assert_eq!(m.main.totals.tokens(), 3150);
    assert_eq!(m.main.totals.cost, Some(0.03));
  }

  fn texts(m: &Model) -> Vec<&str> {
    m.queued.iter().map(|q| q.text.as_str()).collect()
  }

  #[test]
  fn messages_sent_during_a_turn_are_queued_until_they_start() {
    let mut m = ready(false);
    m.line(&event(json!({"type": "user_message", "text": "first"})));
    assert!(m.submit("second"));
    assert_eq!(texts(&m), ["second"]);
    m.take_outbox();
    m.line(
      &json!({"jsonrpc": "2.0", "id": 2,
                   "result": {"queued": true}})
      .to_string(),
    );
    assert_eq!(texts(&m), ["second"], "still waiting");
    m.line(&event(json!({"type": "user_message", "text": "second"})));
    assert!(m.queued.is_empty());
  }

  /// Sends `text` during a turn; the engine queues it as `id`.
  fn queue(m: &mut Model, text: &str, id: u64) {
    assert!(m.submit(text));
    let out = m.take_outbox();
    assert_eq!(methods(&out), [method::TURN_SEND]);
    m.line(&event(json!({"type": "message_queued", "id": id,
      "position": 0, "text": text})));
    m.line(
      &json!({"jsonrpc": "2.0", "id": id_of(&out[0]),
              "result": {"queued": true, "id": id, "position": 0}})
      .to_string(),
    );
  }

  #[test]
  fn queued_messages_leave_the_chip_when_they_go_in_together() {
    let mut m = ready(false);
    m.line(&event(json!({"type": "user_message", "text": "first"})));
    queue(&mut m, "one", 1);
    queue(&mut m, "two", 2);
    let ids: Vec<_> = m.queued.iter().map(|q| q.id).collect();
    assert_eq!(ids, [Some(1), Some(2)]);
    m.line(&event(json!({"type": "message_injected", "ids": [1, 2],
      "text": "one\n\ntwo", "step": 1, "new_turn": false})));
    assert!(m.queued.is_empty());
  }

  #[test]
  fn up_or_esc_takes_the_last_queued_message_back_into_the_composer() {
    let mut m = ready(false);
    m.line(&event(json!({"type": "user_message", "text": "first"})));
    queue(&mut m, "one", 1);
    queue(&mut m, "two", 2);
    assert!(m.withdraw_last());
    let out = m.take_outbox();
    assert_eq!(methods(&out), [method::TURN_WITHDRAW]);
    assert_eq!(out[0].params, json!({"id": 2}));
    m.line(&event(json!({"type": "queued_message_withdrawn", "id": 2,
      "text": "two"})));
    assert_eq!(texts(&m), ["one"]);
    assert_eq!(m.composer_refill.as_deref(), Some("two"));
    // A cancel brings the rest back, after it.
    m.line(&event(json!({"type": "queued_message_withdrawn", "id": 1,
      "text": "one", "reason": "the turn was stopped"})));
    assert!(m.queued.is_empty());
    assert_eq!(m.composer_refill.as_deref(), Some("two\n\none"));
    assert!(!m.withdraw_last(), "nothing left");
  }

  #[test]
  fn escape_cancels_only_a_running_turn() {
    let mut m = ready(false);
    assert!(!m.cancel_turn());
    m.line(&event(json!({"type": "user_message", "text": "q"})));
    assert!(m.cancel_turn());
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["turn/cancel"]);
    // The helpers as the user's config says (by default: them too).
    assert_eq!(out[0].params, json!({}));
  }

  #[test]
  fn stop_says_which_helpers_it_stopped() {
    let mut m = ready(false);
    m.line(&event(json!({"type": "user_message", "text": "q"})));
    assert!(m.cancel_turn());
    let out = m.take_outbox();
    m.line(
      &json!({"jsonrpc": "2.0", "id": out[0].id, "result": {
        "turn": true, "helpers": ["api", "docs", "ui"]}})
      .to_string(),
    );
    let said: Vec<&str> = m.notices.iter().map(|(_, t)| t.as_str()).collect();
    assert_eq!(
      said,
      [
        "stopped: main agent + 3 helpers (api, docs, ui); what the helpers \
        changed so far stays in their workspaces"
      ]
    );
    // Only the main agent: its turn's end says so, nothing more.
    m.notices.clear();
    assert!(m.cancel_turn());
    let out = m.take_outbox();
    m.line(
      &json!({"jsonrpc": "2.0", "id": out[0].id, "result": {
        "turn": true, "helpers": []}})
      .to_string(),
    );
    assert!(m.notices.is_empty(), "{:?}", m.notices);
  }

  #[test]
  fn a_question_that_came_back_goes_into_the_composer() {
    let mut m = ready(false);
    m.line(&event(json!({"type": "user_message", "text": "lost"})));
    m.line(&event(
      json!({"type": "turn_finished", "outcome": "stopped",
      "model": "big", "usage": {"elapsed_ms": 3}, "interrupted": true,
      "added": false, "nothing": true, "returned": "lost", "retry": false,
      "max_rounds": 30}),
    ));
    assert_eq!(m.composer_refill.as_deref(), Some("lost"));
  }

  fn approval(id: u64) -> String {
    event(json!({"type": "approval_requested", "id": id,
      "title": "edit_file calc.py", "summary": "Edit calc.py (+1 -1)",
      "diff": "--- a/calc.py\n+++ b/calc.py\n-a - b\n+a + b\n",
      "verb": "apply?", "class": "edit", "target": "edit of calc.py",
      "answers": ["yes", "session", "permanent", "no", "decline", "quit"],
      "session_rule": "allow edit:calc.py",
      "permanent_rule": "allow = [\"edit:~/p/calc.py\"]",
      "permanent_file": "/home/me/.config/chook/config.toml"}))
  }

  #[test]
  fn approvals_queue_and_answer_with_the_letters() {
    let mut m = ready(false);
    m.line(&approval(1));
    m.line(&approval(2));
    assert_eq!(m.approval().unwrap().id, 1);
    assert!(m.approval_choice(Decision::Yes));
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["approval/answer"]);
    assert_eq!(out[0].params, json!({"id": 1, "decision": "yes"}));
    assert_eq!(m.approval().unwrap().id, 2);
    // s goes straight out too.
    m.approval_choice(Decision::Session);
    assert_eq!(m.take_outbox()[0].params["decision"], "session");
    assert!(m.approval().is_none());
  }

  #[test]
  fn permanent_asks_for_confirmation_first() {
    let mut m = ready(false);
    m.line(&approval(7));
    m.approval_choice(Decision::Permanent);
    assert_eq!(m.approval_stage, ApprovalStage::ConfirmPermanent);
    assert!(m.take_outbox().is_empty(), "not before the confirmation");
    m.approval_back();
    assert_eq!(m.approval_stage, ApprovalStage::Choose);
    m.approval_choice(Decision::Permanent);
    m.approval_confirm("");
    let out = m.take_outbox();
    assert_eq!(out[0].params, json!({"id": 7, "decision": "permanent"}));
  }

  #[test]
  fn deny_takes_a_reason() {
    let mut m = ready(false);
    m.line(&approval(3));
    m.approval_choice(Decision::Decline);
    assert_eq!(m.approval_stage, ApprovalStage::Reason);
    m.approval_confirm("  use the helper instead ");
    let out = m.take_outbox();
    assert_eq!(
      out[0].params,
      json!({"id": 3, "decision": "decline",
             "reason": "use the helper instead"})
    );
  }

  #[test]
  fn answers_the_request_does_not_offer_are_refused() {
    let mut m = ready(false);
    m.line(&event(json!({"type": "approval_requested", "id": 5,
      "title": "spawn", "verb": "start it?", "class": "spawn",
      "target": "spawn", "answers": ["yes", "no"]})));
    assert!(!m.approval_choice(Decision::Session));
    assert!(m.take_outbox().is_empty());
  }

  #[test]
  fn an_approval_resolved_elsewhere_leaves_the_queue() {
    let mut m = ready(false);
    m.line(&event(json!({"type": "user_message", "text": "q"})));
    m.line(&approval(9));
    m.line(&event(json!({"type": "approval_resolved", "id": 9,
                         "decision": "quit"})));
    assert!(m.approval().is_none());
  }

  #[test]
  fn the_model_picker_lists_moves_and_applies() {
    let mut m = ready(false);
    m.open_models();
    assert_eq!(methods(&m.take_outbox()), ["model/list"]);
    m.line(
      &json!({"jsonrpc": "2.0", "id": 2, "result": {"models": [
        {"id": "small", "tier": "light", "levels": [], "current": false},
        {"id": "big", "tier": "frontier", "levels": ["low", "high", "max"],
         "current": true}]}})
      .to_string(),
    );
    let Some(Dialog::Models(p)) = &m.dialog else {
      panic!("no picker")
    };
    assert_eq!(
      (p.selected, p.effort, p.loading),
      (1, Some(Effort::High), false)
    );
    // Only the effort changed: effort/set.
    m.picker_effort(1);
    m.picker_apply();
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["effort/set"]);
    assert_eq!(out[0].params["effort"], "max");
    // Another model: model/set without a level for a model without any.
    m.open_models();
    m.take_outbox();
    m.picker_move(-1);
    m.picker_apply();
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["model/set"]);
    assert_eq!(out[0].params, json!({"model": "small"}));
    assert!(m.dialog.is_none());
  }

  #[test]
  fn changed_results_become_toasts() {
    let mut m = ready(false);
    m.cycle_mode();
    let out = m.take_outbox();
    assert_eq!(out[0].params["mode"], "auto-edit");
    m.line(
      &json!({"jsonrpc": "2.0", "id": 2, "result": {"notices": [
        {"kind": "note", "text": "mode: auto-edit"}]}})
      .to_string(),
    );
    assert_eq!(
      m.take_notices(),
      [(NoticeKind::Note, "mode: auto-edit".to_string())]
    );
  }

  #[test]
  fn sessions_list_resume_and_rename() {
    let mut m = ready(false);
    m.open_sessions();
    assert_eq!(
      methods(&m.take_outbox()),
      ["session/list", "history/search"]
    );
    m.line(
      &json!({"jsonrpc": "2.0", "id": 2, "result": {"sessions": [
        {"id": "a", "title": "first", "updated": "2026-11-01T10:00:00Z",
         "model": "big", "provider": "work", "messages": 4},
        {"id": "b", "title": "second", "updated": "2026-11-02T10:00:00Z",
         "model": "big", "provider": "work", "messages": 2}]}})
      .to_string(),
    );
    m.sessions_move(1);
    m.resume(None);
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["session/resume"]);
    assert_eq!(out[0].params["id"], "b");
    m.rename("  release notes ");
    assert_eq!(m.take_outbox()[0].params["name"], "release notes");
    m.new_session();
    assert_eq!(methods(&m.take_outbox()), ["session/new"]);
  }

  #[test]
  fn a_failed_session_list_says_why_and_reopening_asks_again() {
    let mut m = ready(false);
    m.open_sessions();
    m.take_outbox();
    m.line(
      &json!({"jsonrpc": "2.0", "id": 2,
              "error": {"code": -32000, "message": "the session has ended"}})
      .to_string(),
    );
    let Some(Dialog::Sessions { list, error, .. }) = &m.dialog else {
      panic!("{:?}", m.dialog);
    };
    assert!(list.is_none());
    assert_eq!(error.as_deref(), Some("the session has ended"));
    m.dialog = None;
    m.open_sessions();
    assert_eq!(
      methods(&m.take_outbox()),
      ["session/list", "history/search"]
    );
    let Some(Dialog::Sessions { error, .. }) = &m.dialog else {
      panic!();
    };
    assert_eq!(*error, None);
  }

  /// A conversation with a question and part of an answer, chook still
  /// at work on it.
  fn working() -> Model {
    let mut m = ready(true);
    m.line(&event(json!({"type": "session_started", "id": null,
      "resumed": false, "messages": 0, "notes": []})));
    m.line(&event(
      json!({"type": "user_message", "text": "fix the bugs"}),
    ));
    m.line(&event(json!({"type": "request_started", "model": "big"})));
    m.line(&event(json!({"type": "assistant_delta", "text": "On it."})));
    m.take_outbox();
    m
  }

  fn questions(m: &Model) -> Vec<String> {
    m.main
      .items()
      .iter()
      .filter_map(|i| match &i.entry {
        Entry::User { text, .. } => Some(text.clone()),
        _ => None,
      })
      .collect()
  }

  #[test]
  fn leaving_a_conversation_chook_works_on_is_asked_first() {
    // A click on New (or a saved conversation) during a turn used to be
    // queued by the engine until the turn was over, then emptied the
    // view minutes later, out of the blue.
    let mut m = working();
    m.new_session();
    assert!(m.take_outbox().is_empty(), "nothing sent before the answer");
    assert_eq!(m.dialog, Some(Dialog::ConfirmSwitch(None)));
    m.close_dialog();
    assert!(m.take_outbox().is_empty());
    assert_eq!(questions(&m), ["fix the bugs"]);
    // Stop and switch: the turn stops, then the new conversation.
    m.new_session();
    m.switch_confirmed();
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["turn/cancel", "session/new"]);
    // The conversation's helpers go on.
    assert_eq!(out[0].params, json!({"helpers": false}));
    // The answer may come before the event (they travel apart).
    m.line(
      &json!({"jsonrpc": "2.0", "id": out[1].id, "result": {
        "messages": 0, "notes": []}})
      .to_string(),
    );
    m.line(&event(json!({"type": "session_started", "id": null,
      "resumed": false, "messages": 0, "notes": []})));
    assert!(questions(&m).is_empty(), "asked for: the view starts over");
    // Resuming another one asks the same way.
    let mut m = working();
    m.resume(Some("b".into()));
    assert!(m.take_outbox().is_empty());
    m.switch_confirmed();
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["turn/cancel", "session/resume"]);
    assert_eq!(out[1].params["id"], "b");
  }

  #[test]
  fn a_conversation_the_window_did_not_ask_for_goes_below() {
    let mut m = working();
    m.line(&event(json!({"type": "session_started", "id": "c2",
      "resumed": false, "messages": 0, "notes": []})));
    assert_eq!(questions(&m), ["fix the bugs"], "nothing disappears");
    let banners = m
      .main
      .items()
      .iter()
      .filter(|i| matches!(i.entry, Entry::Session { .. }))
      .count();
    assert_eq!(banners, 2);
    assert!(
      m.take_notices()
        .iter()
        .any(|(k, t)| *k == NoticeKind::Warning && t.contains("another"))
    );
    // Its history goes under its own banner.
    m.line(&event(json!({"type": "session_started", "id": "c3",
      "resumed": true, "messages": 1, "notes": []})));
    let out = m.take_outbox();
    let id = out
      .iter()
      .find(|r| r.method == "session/history")
      .expect("history asked")
      .id
      .clone();
    m.line(
      &json!({"jsonrpc": "2.0", "id": id, "result": {"messages": [
        {"role": "user", "text": "earlier question"}], "compactions": []}})
      .to_string(),
    );
    assert_eq!(questions(&m), ["fix the bugs", "earlier question"]);
  }

  #[test]
  fn a_saved_conversation_the_view_shows_nothing_of_comes_back() {
    let mut m = ready(false);
    m.line(&event(json!({"type": "session_started", "id": null,
      "resumed": false, "messages": 0, "notes": []})));
    m.take_outbox();
    let status = |id: &str| {
      event(json!({"type": "status_changed", "model": "big",
        "provider": "work", "mode": "ask", "tools": true, "busy": false,
        "helpers": [], "conversation": id}))
    };
    m.line(&status("c1"));
    assert_eq!(methods(&m.take_outbox()), ["session/history"]);
    // Once.
    m.line(&status("c1"));
    assert!(m.take_outbox().is_empty());
    // A conversation on show is not loaded again.
    let mut m = working();
    m.line(&status("c4"));
    assert!(m.take_outbox().is_empty());
    // Nor one whose history a resume asked for already.
    let mut m = ready(false);
    m.line(&event(json!({"type": "session_started", "id": "c5",
      "resumed": true, "messages": 3, "notes": []})));
    assert_eq!(methods(&m.take_outbox()), ["session/history"]);
    m.line(&status("c5"));
    assert!(m.take_outbox().is_empty());
  }

  #[test]
  fn the_task_list_follows_its_events_history_and_questions() {
    let mut m = ready(true);
    let plan = json!([
      {"id": "1", "title": "Read", "state": "done"},
      {"id": "2", "title": "Tests", "state": "in_progress",
       "helper": "tests"},
      {"id": "3", "title": "Docs", "state": "open", "helper": "docs"}
    ]);
    m.line(&event(json!({"type": "tasks_updated", "tasks": plan})));
    assert_eq!(m.main.shown_tasks().len(), 3);
    assert_eq!(m.main.task_of("tests").unwrap().title, "Tests");
    assert_eq!(m.main.task_of("docs").unwrap().title, "Docs");
    assert!(m.main.task_of("api").is_none());
    // A helper's own list stays in its view.
    m.line(&event(json!({"type": "helper", "name": "tests",
      "workspace": "p-tests", "event": {"type": "tasks_updated",
      "tasks": [{"id": "1", "title": "Write", "state": "open"}]}})));
    assert_eq!(m.helper("tests").unwrap().transcript.tasks.len(), 1);
    assert_eq!(m.main.tasks.len(), 3);
    // All done: the card stays until the next question, then goes.
    let done = json!([{"id": "1", "title": "Read", "state": "done"}]);
    m.line(&event(json!({"type": "tasks_updated", "tasks": done})));
    assert_eq!(m.main.shown_tasks().len(), 1);
    m.line(&event(json!({"type": "user_message", "text": "next"})));
    assert!(m.main.shown_tasks().is_empty());
    // A resumed conversation brings its list with the history.
    m.line(&event(json!({"type": "session_started", "resumed": true,
      "messages": 2})));
    let out = m.take_outbox();
    let history = out
      .iter()
      .find(|r| r.method == "session/history")
      .expect("history asked");
    let id = history.id.clone();
    m.line(
      &json!({"jsonrpc": "2.0", "id": id, "result": {"messages": [],
        "tasks": [{"id": "a", "title": "Again", "state": "in_progress"}]}})
      .to_string(),
    );
    assert_eq!(m.main.shown_tasks()[0].title, "Again");
  }

  #[test]
  fn a_short_name_taken_over_leaves_the_old_helper_its_workspace_name() {
    let mut m = ready(true);
    m.line(&event(json!({"type": "helper_update", "name": "tests",
      "workspace": "p-tests", "state": "merged"})));
    m.line(&event(json!({"type": "helper_update", "name": "tests",
      "workspace": "p-tests-2", "state": "running"})));
    let names: Vec<(&str, &str)> = m
      .helpers
      .iter()
      .map(|h| (h.name.as_str(), h.workspace.as_str()))
      .collect();
    assert_eq!(names, [("p-tests", "p-tests"), ("tests", "p-tests-2")]);
    m.line(&event(json!({"type": "helper", "name": "tests",
      "workspace": "p-tests-2", "event":
        {"type": "assistant_delta", "text": "New"}})));
    assert_eq!(m.helper("tests").unwrap().workspace, "p-tests-2");
    assert_eq!(m.helper("tests").unwrap().unread, 1);
    assert_eq!(m.helper("p-tests").unwrap().unread, 0);
  }

  #[test]
  fn helpers_get_tabs_with_their_events_and_unread_counts() {
    let mut m = ready(true);
    m.line(&event(json!({"type": "helper_update", "name": "login",
      "workspace": "p-login", "state": "running", "model": "small"})));
    m.line(&event(json!({"type": "helper", "name": "login",
      "workspace": "p-login", "event":
        {"type": "assistant_delta", "text": "Looking"}})));
    // A new helper: its workspace joins the sidebar's list.
    assert_eq!(methods(&m.take_outbox()), ["workspaces/list"]);
    assert_eq!(m.helpers.len(), 1);
    assert_eq!(m.helpers[0].unread, 1);
    m.select_tab(1);
    assert_eq!(m.tab, Tab::Helper("login".into()));
    assert_eq!(m.helpers[0].unread, 0);
    // The composer talks to the helper now.
    assert!(m.submit("also the tests"));
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["helpers/send"]);
    assert_eq!(
      out[0].params,
      json!({"name": "login",
                                     "text": "also the tests"})
    );
    m.line(&event(json!({"type": "helper_update", "name": "login",
      "workspace": "p-login", "state": "done",
      "text": "p-login finished · 2 files changed", "outcome": "done"})));
    assert_eq!(m.helpers[0].state, HelperState::Done);
    assert_eq!(m.take_notices().len(), 1);
    // Finished: the workspaces again.
    assert_eq!(methods(&m.take_outbox()), ["workspaces/list"]);
    m.helper_merge("login");
    assert_eq!(methods(&m.take_outbox()), ["helpers/merge"]);
    m.helper_drop("login");
    assert!(m.take_outbox().is_empty(), "asks first");
    m.helper_drop_confirmed();
    assert_eq!(methods(&m.take_outbox()), ["helpers/drop"]);
    assert!(m.helpers.is_empty());
    assert_eq!(m.tab, Tab::Main);
  }

  #[test]
  fn listed_helpers_are_filled_in_from_their_events() {
    let mut m = Model::new();
    m.take_outbox();
    m.line(&init_line(true));
    m.take_outbox();
    m.line(
      &json!({"jsonrpc": "2.0", "id": 2, "result": {"helpers": [
        {"workspace": "p-docs", "short_name": "docs", "state": "running",
         "task": "write the docs", "this_session": true},
        {"workspace": "p-old", "state": "done", "task": "old",
         "this_session": false}]}})
      .to_string(),
    );
    assert_eq!(m.helpers.len(), 1, "only this session's");
    let out = m.take_outbox();
    // Their team board too.
    assert_eq!(methods(&out), ["board/list", "helpers/events"]);
    m.line(
      &json!({"jsonrpc": "2.0", "id": out[1].id, "result": {"events": [
        {"type": "user_message", "text": "write the docs"},
        {"type": "assistant_delta", "text": "On it."}]}})
      .to_string(),
    );
    assert_eq!(m.helpers[0].transcript.len(), 2);
  }

  #[test]
  fn a_failed_send_puts_the_text_back() {
    let mut m = ready(false);
    m.submit("hello");
    m.take_outbox();
    m.line(
      &json!({"jsonrpc": "2.0", "id": 2, "error":
      {"code": -32000, "message": "engine stopped"}})
      .to_string(),
    );
    assert_eq!(m.composer_refill.as_deref(), Some("hello"));
    assert_eq!(m.take_notices()[0].1, "engine stopped");
  }

  #[test]
  fn unknown_events_and_fields_are_ignored() {
    let mut m = ready(false);
    m.line(&event(json!({"type": "brand_new", "x": 1})));
    m.line(&event(json!({"type": "user_message", "text": "q",
                         "new_field": true})));
    assert_eq!(m.main.len(), 1);
    m.line("not json");
    assert_eq!(m.take_notices()[0].0, NoticeKind::Warning);
  }

  #[test]
  fn the_server_going_away_ends_the_session() {
    let mut m = ready(false);
    m.line(&approval(1));
    m.handle(Incoming::Closed("exit status 101".into()));
    assert_eq!(m.phase, Phase::Exited("exit status 101".into()));
    assert!(m.approval().is_none());
    assert!(!m.submit("hello?"));
  }

  fn keep_notes(id: u64) -> String {
    event(json!({"type": "approval_requested", "id": id,
      "title": "keep the notes of login", "summary": "2 notes",
      "diff": "- [uses-tokio] (project) — async runtime\n",
      "verb": "keep them?", "class": "memory", "target": "memory",
      "answers": ["yes", "no"],
      "choices": [{"id": "project", "label": "keep them for the project"},
                  {"id": "global", "label": "keep them everywhere"}]}))
  }

  #[test]
  fn choices_answer_yes_with_the_one_picked() {
    let mut m = ready(false);
    m.line(&keep_notes(4));
    assert_eq!(m.approval().unwrap().choices.len(), 2);
    assert!(m.approval_pick(1));
    let out = m.take_outbox();
    assert_eq!(
      out[0].params,
      json!({"id": 4, "decision": "yes", "choice": "global"})
    );
    // y takes the first choice.
    m.line(&keep_notes(5));
    m.approval_choice(Decision::Yes);
    assert_eq!(m.take_outbox()[0].params["choice"], "project");
    // No choice that does not exist; no is still no.
    m.line(&keep_notes(6));
    assert!(!m.approval_pick(7));
    m.approval_choice(Decision::No);
    let out = m.take_outbox();
    assert_eq!(out[0].params, json!({"id": 6, "decision": "no"}));
  }

  fn helper_running(m: &mut Model, name: &str) {
    m.line(&event(json!({"type": "helper_update", "name": name,
      "workspace": format!("p-{name}"), "state": "running"})));
    // The sidebar's workspaces are read again.
    m.take_outbox();
  }

  #[test]
  fn a_helpers_question_is_a_card_the_user_can_answer() {
    let mut m = ready(true);
    helper_running(&mut m, "api");
    m.line(&event(json!({"type": "helper_question", "name": "api",
      "workspace": "p-api", "question": {"id": 4,
      "question": "cents or euros?", "options": ["cents", "euros"]}})));
    let h = m.helper("api").unwrap();
    assert_eq!(h.question.as_ref().unwrap().id, 4);
    assert_eq!(h.unread, 1);
    assert!(m.take_notices().is_empty(), "the orchestrator's to answer");
    // Passed on to the user: a notice, the same card.
    m.line(&event(json!({"type": "helper_question", "name": "api",
      "workspace": "p-api", "question": {"id": 4,
      "question": "cents or euros?", "options": ["cents", "euros"],
      "escalated": true, "note": "a business decision"}})));
    assert_eq!(m.take_notices().len(), 1);
    let h = m.helper("api").unwrap();
    assert_eq!(h.transcript.len(), 1);
    assert!(matches!(
      &h.transcript.items()[0].entry,
      Entry::Question {
        escalated: true,
        end: None,
        ..
      }
    ));
    // In its view, the message field answers it.
    m.select(Tab::Helper("api".into()));
    assert!(m.submit("euros"));
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["helpers/answer"]);
    let want = json!({"name": "api", "id": 4, "text": "euros"});
    assert_eq!(out[0].params, want);
    m.line(&event(
      json!({"type": "helper_question_resolved", "name": "api",
      "workspace": "p-api", "id": 4, "by": "user", "answer": "euros"}),
    ));
    let h = m.helper("api").unwrap();
    assert!(h.question.is_none());
    assert!(matches!(
      &h.transcript.items()[0].entry,
      Entry::Question { end: Some((p::QuestionEnd::User, Some(a))), .. }
        if a == "euros"
    ));
    // Without a question, the field messages the helper again.
    assert!(m.submit("thanks"));
    assert_eq!(methods(&m.take_outbox()), ["helpers/send"]);
    assert!(!m.answer_question("api", "late"));
  }

  #[test]
  fn reports_mark_the_helper_until_its_view_is_shown() {
    let mut m = ready(true);
    helper_running(&mut m, "web");
    for (kind, text) in [("progress", "halfway"), ("blocker", "no access")] {
      m.line(&event(json!({"type": "helper_report", "name": "web",
        "workspace": "p-web",
        "report": {"kind": kind, "text": text, "at": 1}})));
    }
    let h = m.helper("web").unwrap();
    assert_eq!(h.reports.len(), 2);
    assert_eq!(h.warning.as_ref().unwrap().text, "no access");
    assert_eq!(h.transcript.len(), 2);
    let notices = m.take_notices();
    assert_eq!(notices.len(), 1, "{notices:?}");
    assert_eq!(notices[0].0, NoticeKind::Warning);
    m.select(Tab::Helper("web".into()));
    assert!(m.helper("web").unwrap().warning.is_none());
    // The orchestrator's own overlapping claim: a notice only.
    m.line(&event(
      json!({"type": "helper_report", "name": "orchestrator",
      "workspace": "", "report": {"kind": "warning",
      "text": "claims overlap on lib.rs", "at": 1}}),
    ));
    assert_eq!(m.take_notices().len(), 1);
    assert!(m.helper("orchestrator").is_none());
  }

  #[test]
  fn the_board_fills_from_events_and_keeps_entries_as_notes() {
    let mut m = ready(true);
    // Helpers of this session at the start: the board is read once.
    let id = m.next_id;
    m.line(
      &json!({"jsonrpc": "2.0", "id": 2, "result": {"helpers": [
        {"workspace": "p-api", "short_name": "api", "state": "running",
         "task": "t", "this_session": true,
         "question": {"id": 1, "question": "which unit?"},
         "reports": [{"kind": "warning", "text": "w", "at": 1}]}]}})
      .to_string(),
    );
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["board/list", "helpers/events"]);
    assert!(m.helper("api").unwrap().question.is_some());
    assert_eq!(m.helper("api").unwrap().reports.len(), 1);
    m.line(
      &json!({"jsonrpc": "2.0", "id": id, "result": {"entries": [
        {"id": 1, "author": "orchestrator", "kind": "decision",
         "text": "cents", "at": 5}]}})
      .to_string(),
    );
    m.line(&event(json!({"type": "board_posted", "entry": {"id": 2,
      "author": "api", "workspace": "p-api", "kind": "claim",
      "text": "changing lib.rs", "paths": ["lib.rs"], "at": 6}})));
    let ids: Vec<u64> = m.board.entries.iter().map(|e| e.id).collect();
    assert_eq!(ids, [1, 2]);
    m.open_board();
    assert_eq!(m.dialog, Some(Dialog::Board));
    assert_eq!(methods(&m.take_outbox()), ["board/list"]);
    m.keep_board_entry(1);
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["board/promote"]);
    assert_eq!(out[0].params, json!({"ids": [1]}));
  }

  fn helper_asks(id: u64) -> String {
    event(
      json!({"type": "helper", "name": "login", "workspace": "p-login",
      "event": {"type": "approval_requested", "id": id,
        "title": "edit_file Cargo.toml", "summary": "Edit Cargo.toml (+1 -0)",
        "diff": "+tokio = \"1\"\n", "verb": "apply?", "class": "edit",
        "target": "edit of Cargo.toml",
        "answers": ["yes", "session", "permanent", "no", "decline", "quit"]}}),
    )
  }

  /// A session whose server sends helpers' questions here.
  fn with_helper_approvals() -> Model {
    let mut m = Model::new();
    let out = m.take_outbox();
    assert_eq!(out[0].params["helper_approvals"], true);
    let mut init: Value = serde_json::from_str(&init_line(true)).unwrap();
    init["result"]["capabilities"]["helper_approvals"] = json!(true);
    m.line(&init.to_string());
    m.take_outbox();
    m
  }

  #[test]
  fn helpers_questions_are_answered_with_helpers_approve() {
    let mut m = with_helper_approvals();
    assert!(m.helper_approvals());
    m.line(&helper_asks(3));
    assert_eq!(m.approval_helper(), Some("login"));
    assert!(m.helper_waits("login"));
    // The helper's transcript shows the question too.
    assert_eq!(m.helpers[0].transcript.len(), 1);
    m.approval_choice(Decision::Yes);
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["helpers/approve"]);
    assert_eq!(
      out[0].params,
      json!({"name": "login", "id": 3, "decision": "yes"})
    );
    // p is yes for the helper's session: no permanent rule.
    m.line(&helper_asks(4));
    m.approval_choice(Decision::Permanent);
    let out = m.take_outbox();
    assert_eq!(out[0].params["decision"], "session");
    // d with a reason.
    m.line(&helper_asks(5));
    m.approval_choice(Decision::Decline);
    m.approval_confirm("not that crate");
    let out = m.take_outbox();
    assert_eq!(out[0].params["reason"], "not that crate");
    assert_eq!(out[0].method, "helpers/approve");
  }

  #[test]
  fn a_helpers_question_answered_elsewhere_leaves_the_queue() {
    let mut m = with_helper_approvals();
    m.line(&helper_asks(7));
    // The session's own question with the same id is another one.
    m.line(&approval(7));
    assert_eq!(m.approvals.len(), 2);
    m.line(&event(json!({"type": "helper", "name": "login",
      "workspace": "p-login", "event":
        {"type": "approval_resolved", "id": 7, "decision": "unavailable"}})));
    assert_eq!(m.approvals.len(), 1);
    assert_eq!(m.approval_helper(), None);
    // The end of the session's turn leaves helpers' questions alone.
    m.line(&helper_asks(8));
    m.line(&event(json!({"type": "turn_finished", "outcome": "quit",
      "model": "big", "usage": {"elapsed_ms": 1}, "interrupted": false,
      "added": false, "nothing": false, "retry": false, "max_rounds": 30})));
    assert_eq!(m.approvals.len(), 1);
    assert_eq!(m.approval_helper(), Some("login"));
  }

  #[test]
  fn without_the_capability_helpers_questions_are_only_shown() {
    let mut m = ready(true);
    m.line(&helper_asks(3));
    assert!(m.approval().is_none());
    assert_eq!(m.helpers[0].transcript.len(), 1);
  }

  #[test]
  fn helpers_can_be_renamed() {
    let mut m = ready(true);
    m.line(&event(json!({"type": "helper_update", "name": "login",
      "workspace": "p-login", "state": "running"})));
    m.take_outbox();
    m.select_tab(1);
    m.helper_rename_open("login");
    assert!(!m.helper_rename("  "), "a name is needed");
    assert!(m.helper_rename("auth"));
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["helpers/rename"]);
    assert_eq!(out[0].params, json!({"name": "login", "new_name": "auth"}));
    m.line(
      &json!({"jsonrpc": "2.0", "id": id_of(&out[0]), "result": {"notices": [
        {"kind": "note", "text": "login is now auth"}]}})
      .to_string(),
    );
    assert_eq!(m.helpers[0].name, "auth");
    assert_eq!(m.tab, Tab::Helper("auth".into()));
    // Events under the workspace name still find it.
    m.line(&event(json!({"type": "helper", "name": "p-login",
      "workspace": "p-login", "event":
        {"type": "assistant_delta", "text": "hi"}})));
    assert_eq!(m.helpers.len(), 1);
  }

  #[test]
  fn a_resumed_conversation_is_loaded_in_full() {
    let mut m = ready(false);
    m.line(&event(json!({"type": "session_started", "id": "c1",
      "title": "fix add", "resumed": true, "messages": 4,
      "notes": ["continuing “fix add”"]})));
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["session/history"]);
    m.line(
      &json!({"jsonrpc": "2.0", "id": id_of(&out[0]), "result": {
        "id": "c1", "title": "fix add", "messages": [
          {"role": "user", "text": "fix add"},
          {"role": "assistant", "text": "",
           "tool_calls": [{"id": "c", "name": "edit_file",
                           "title": "edit calc.py"}]},
          {"role": "tool", "text": "Edited `calc.py` (+1 -1 lines).",
           "tool_call_id": "c"},
          {"role": "assistant", "text": "Done.", "model": "big"}]}})
      .to_string(),
    );
    let kinds: Vec<&str> = m
      .main
      .items()
      .iter()
      .map(|i| match &i.entry {
        Entry::Session { .. } => "session",
        Entry::User { .. } => "user",
        Entry::Tool { .. } => "tool",
        Entry::Assistant { .. } => "assistant",
        _ => "other",
      })
      .collect();
    assert_eq!(kinds, ["session", "user", "tool", "assistant"]);
    assert!(matches!(
      &m.main.items()[2].entry,
      Entry::Tool { title: Some(t), detail: Some(d), .. }
        if t == "edit calc.py" && d.starts_with("Edited")
    ));
    // Then which questions' changes can still be undone.
    assert_eq!(methods(&m.take_outbox()), ["session/checkpoints"]);
    // A new conversation asks for nothing.
    m.line(&event(json!({"type": "session_started", "resumed": false,
                         "messages": 0})));
    assert!(m.take_outbox().is_empty());
  }

  fn workspace(name: &str, short: &str, state: &str, this: bool) -> Value {
    json!({"name": name, "short_name": short, "state": state,
      "task": "do it", "branch": name, "this_session": this, "live": false,
      "created": "2026-11-28T10:03:40+01:00", "multi": true,
      "repos": [
        {"name": "web", "source": "/s/web", "path": "/w/web",
         "base_commit": "b1", "into": "main", "ahead": 1, "behind": 0,
         "files_changed": 1, "added": 3, "removed": 1},
        {"name": "api", "source": "/s/api", "path": "/w/api",
         "base_commit": "b2", "into": "main", "ahead": 2, "behind": 1,
         "files_changed": 2, "added": 5, "removed": 0}],
      "files_changed": 3, "added": 8, "removed": 1, "adopted": false})
  }

  fn listed(m: &mut Model, id: Id) {
    m.line(
      &json!({"jsonrpc": "2.0", "id": id, "result": {
        "workspaces": [workspace("shop-price", "price", "done", true),
                       workspace("shop-docs", "docs", "dropped", false)],
        "repos": ["web", "api"]}})
      .to_string(),
    );
  }

  /// A server with helpers that answered `helpers/list` with nothing,
  /// and the id of its `workspaces/list`.
  fn with_workspaces() -> (Model, Id) {
    let mut m = Model::new();
    m.take_outbox();
    m.line(&init_line(true));
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["helpers/list", "workspaces/list"]);
    (m, out[1].id.clone())
  }

  #[test]
  fn the_sidebar_lists_workspaces_and_a_click_shows_one() {
    let (mut m, id) = with_workspaces();
    listed(&mut m, id);
    assert!(m.take_outbox().is_empty(), "nothing on show to ask about");
    // The session, then the workspaces without a helper here.
    assert_eq!(
      m.targets(),
      [
        Tab::Main,
        Tab::Workspace("shop-price".into()),
        Tab::Workspace("shop-docs".into())
      ]
    );
    // An earlier session's workspace: its own view, with its files.
    m.select_tab(2);
    assert_eq!(m.tab, Tab::Workspace("shop-docs".into()));
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["workspaces/get"]);
    assert_eq!(out[0].params["name"], "shop-docs");
    let mut full = workspace("shop-docs", "docs", "dropped", false);
    full["repos"][0]["files"] = json!([{"path": "index.html", "added": 3,
                                       "removed": 1}]);
    m.line(
      &json!({"jsonrpc": "2.0", "id": id_of(&out[0]), "result": full})
        .to_string(),
    );
    let shown = m.shown_workspace().unwrap();
    assert_eq!(shown.repos[0].files.len(), 1);
    assert_eq!(m.tab_index(), 2);
  }

  #[test]
  fn a_finished_workspace_merges_and_takes_its_next_task() {
    let (mut m, id) = with_workspaces();
    m.line(
      &json!({"jsonrpc": "2.0", "id": id, "result": {
        "workspaces": [workspace("shop-price", "price", "done", false)],
        "repos": ["web", "api"]}})
      .to_string(),
    );
    m.select(Tab::Workspace("shop-price".into()));
    m.take_outbox();
    // Merge: the engine asks through an approval.
    m.workspace_merge();
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["workspaces/merge"]);
    assert_eq!(out[0].params, json!({"name": "shop-price"}));
    m.line(
      &json!({"jsonrpc": "2.0", "id": id_of(&out[0]), "result": {"notices": [
        {"kind": "note", "text": "Merged `shop-price`"}]}})
      .to_string(),
    );
    // A notice, and the list again.
    assert_eq!(m.take_notices().len(), 1);
    assert_eq!(methods(&m.take_outbox()), ["workspaces/list"]);
    // The composer of its view gives a finished workspace its next task.
    assert!(m.workspace_resumable("shop-price"));
    assert!(m.submit("also the tests"));
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["workspaces/resume"]);
    assert_eq!(
      out[0].params,
      json!({"name": "shop-price", "text": "also the tests"})
    );
  }

  #[test]
  fn workspace_actions_ask_first() {
    let (mut m, id) = with_workspaces();
    listed(&mut m, id);
    m.select(Tab::Workspace("shop-docs".into()));
    m.take_outbox();
    // Drop asks, then drops.
    m.workspace_stage(WorkspaceStage::ConfirmDrop("shop-price".into()));
    assert!(m.take_outbox().is_empty());
    assert!(m.workspace_confirm(""));
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["workspaces/drop"]);
    // Rename and resume need a text.
    m.workspace_stage(WorkspaceStage::Rename("shop-price".into()));
    assert!(!m.workspace_confirm("  "));
    assert!(m.workspace_confirm("cost"));
    let out = m.take_outbox();
    assert_eq!(
      out[0].params,
      json!({"name": "shop-price",
                                     "new_name": "cost"})
    );
    m.workspace_stage(WorkspaceStage::Resume("shop-price".into()));
    assert!(m.workspace_confirm("also the tests"));
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["workspaces/resume"]);
    assert_eq!(out[0].params["text"], "also the tests");
    // Prune asks too; its answer has its own shape.
    m.workspace_stage(WorkspaceStage::ConfirmPrune);
    assert!(m.workspace_confirm(""));
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["workspaces/prune"]);
    m.line(
      &json!({"jsonrpc": "2.0", "id": id_of(&out[0]), "result": {
        "dropped": ["shop-price"], "removed": ["shop-price"],
        "notices": [{"kind": "note", "text": "deleted 1"}]}})
      .to_string(),
    );
    assert!(m.take_notices().iter().any(|(_, t)| t == "deleted 1"));
    // The list again; a pruned workspace leaves the view.
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["workspaces/list"]);
    m.line(
      &json!({"jsonrpc": "2.0", "id": id_of(&out[0]), "result": {
        "workspaces": [], "repos": []}})
      .to_string(),
    );
    assert_eq!(m.tab, Tab::Main);
  }

  #[test]
  fn a_workspace_of_this_session_shows_its_helper() {
    let (mut m, id) = with_workspaces();
    listed(&mut m, id);
    m.select(Tab::Workspace("shop-price".into()));
    assert_eq!(m.tab, Tab::Helper("price".into()));
    // Its events before the window saw it.
    let out = m.take_outbox();
    assert!(methods(&out).contains(&"helpers/events"));
    // Now a helper stands for it: the sidebar lists it once.
    assert_eq!(
      m.targets(),
      [
        Tab::Main,
        Tab::Helper("price".into()),
        Tab::Workspace("shop-docs".into())
      ]
    );
  }

  #[test]
  fn a_finished_helper_refreshes_the_workspaces() {
    let (mut m, id) = with_workspaces();
    listed(&mut m, id);
    m.line(&event(json!({"type": "helper_update", "name": "login",
      "workspace": "p-login", "state": "running"})));
    // A new helper: a new workspace.
    assert_eq!(methods(&m.take_outbox()), ["workspaces/list"]);
    m.line(&event(json!({"type": "helper_update", "name": "login",
      "workspace": "p-login", "state": "running"})));
    assert!(m.take_outbox().is_empty(), "no change");
    m.line(&event(json!({"type": "helper_update", "name": "login",
      "workspace": "p-login", "state": "done"})));
    assert_eq!(methods(&m.take_outbox()), ["workspaces/list"]);
  }

  #[test]
  fn a_project_without_workspaces_says_why() {
    let (mut m, id) = with_workspaces();
    m.line(
      &json!({"jsonrpc": "2.0", "id": id, "result": {
        "workspaces": [], "unavailable": "not a git repository",
        "repos": []}})
      .to_string(),
    );
    assert_eq!(
      m.workspaces.list.as_ref().unwrap().unavailable.as_deref(),
      Some("not a git repository")
    );
    assert!(m.take_outbox().is_empty(), "nothing to ask for");
    assert_eq!(m.targets(), [Tab::Main]);
  }

  #[test]
  fn a_dropped_helper_keeps_its_tab_with_the_state() {
    let mut m = ready(true);
    m.line(&event(json!({"type": "helper_update", "name": "login",
      "workspace": "p-login", "state": "dropped"})));
    assert_eq!(m.helpers[0].state, HelperState::Dropped);
    assert!(!m.helpers[0].active());
  }

  fn mcp_info(name: &str, state: &str) -> Value {
    json!({"name": name, "origin": "project", "transport": "stdio",
      "command": "srv", "approval": "runs: srv", "state": state,
      "enabled": state != "off", "approved": state != "needs_approval",
      "tools": [], "resources": 0, "prompts": []})
  }

  #[test]
  fn mcp_servers_are_listed_kept_up_to_date_and_acted_on() {
    let mut m = ready(false);
    // No list without MCP servers in the session's notes.
    m.line(&event(json!({"type": "session_started", "resumed": false,
      "messages": 0, "notes": ["agent mode"]})));
    assert!(m.take_outbox().is_empty());
    m.line(&event(json!({"type": "session_started", "resumed": false,
      "messages": 0, "notes": ["the project's .mcp.json has 1 MCP server \
        that does not run until you approve it: db (/mcp)"]})));
    let out = m.take_outbox();
    let list = out.iter().find(|r| r.method == method::MCP_LIST).unwrap();
    let id = match list.id {
      Id::Number(n) => n,
      _ => unreachable!(),
    };
    m.line(
      &json!({"jsonrpc": "2.0", "id": id, "result": {
        "servers": [mcp_info("db", "needs_approval")]}})
      .to_string(),
    );
    assert_eq!(m.mcp.len(), 1);
    assert!(
      m.take_notices()
        .iter()
        .any(|(_, t)| t.contains("wait for your approval")),
      "a notice about the server that waits"
    );
    // Approving asks first.
    m.mcp_action("approve", "db");
    assert!(matches!(m.dialog, Some(Dialog::ConfirmMcp(_))));
    assert!(m.take_outbox().is_empty());
    m.mcp_approve_confirmed();
    let out = m.take_outbox();
    assert_eq!(methods(&out), [method::MCP_APPROVE]);
    // The events bring the new state.
    m.line(&event(json!({"type": "mcp_server", "name": "db",
      "origin": "project", "transport": "stdio", "command": "srv",
      "state": "ready", "enabled": true, "approved": true,
      "tools": [], "resources": 0, "prompts": []})));
    assert_eq!(m.mcp[0].state, p::McpState::Ready);
    let mut other = mcp_info("other", "off");
    other["type"] = json!("mcp_server");
    m.line(&event(other));
    assert_eq!(m.mcp.len(), 2);
    m.mcp_action("on", "other");
    m.mcp_action("restart", "db");
    let out = m.take_outbox();
    assert_eq!(methods(&out), [method::MCP_ENABLE, method::MCP_RESTART]);
    assert_eq!(out[0].params["enabled"], true);
  }

  fn id_of(r: &Request) -> i64 {
    match r.id {
      Id::Number(n) => n,
      _ => unreachable!(),
    }
  }

  #[test]
  fn custom_commands_are_listed_matched_and_sent_as_commands() {
    let mut m = ready(false);
    m.want_custom();
    m.want_custom();
    let out = m.take_outbox();
    assert_eq!(methods(&out), [method::CUSTOM_COMMANDS_LIST], "asked once");
    m.line(
      &json!({"jsonrpc": "2.0", "id": id_of(&out[0]), "result": {
        "commands": [
          {"name": "review", "description": "Review a file",
           "argument_hint": "FILE", "origin": "user", "path": "/c/review.md",
           "allowed_tools": []},
          {"name": "release-notes", "origin": "project",
           "path": "/p/.chook/commands/release-notes.md",
           "allowed_tools": ["Read"]}],
        "skills": [], "problems": []}})
      .to_string(),
    );
    let names = |c: &str| -> Vec<String> {
      m.slash_matches(c).iter().map(|c| c.name.clone()).collect()
    };
    // The built-in ones the app runs come first, from the catalogue.
    assert_eq!(names("/re"), ["resume", "review", "release-notes"]);
    assert_eq!(names("/rev"), ["review"]);
    assert!(names("/review src").is_empty(), "the name is typed");
    assert!(names("//re").is_empty());
    assert!(names("re").is_empty());
    // `/review src/a.rs` goes as the command; other text as text.
    assert!(m.submit("/review src/a.rs tests"));
    let out = m.take_outbox();
    assert_eq!(methods(&out), [method::TURN_SEND]);
    assert_eq!(
      out[0].params["command"],
      json!({"name": "review", "arguments": "src/a.rs tests"})
    );
    // An unknown command is never sent to the model.
    assert!(!m.submit("/unknown thing"));
    assert!(m.take_outbox().is_empty());
    let why = m.take_notices().pop().unwrap().1;
    assert!(why.contains("unknown command /unknown"), "{why}");
    // A built-in one the app has no view for neither.
    assert!(!m.submit("/compact"));
    assert!(m.take_outbox().is_empty());
    let why = m.take_notices().pop().unwrap().1;
    assert!(why.contains("/compact works in the terminal chat"), "{why}");
    // `/version` and `/about` open Settings › About.
    assert_eq!(m.slash("/version"), Slash::App("about"));
    assert_eq!(m.slash("/about"), Slash::App("about"));
    // A typo is answered with the closest commands.
    assert!(!m.submit("/usge"));
    let why = m.take_notices().pop().unwrap().1;
    assert!(why.contains("Did you mean /usage?"), "{why}");
    // `//text` and a leading space send text that starts with a slash.
    assert!(m.submit("//usage of the word"));
    let out = m.take_outbox();
    assert_eq!(out[0].params["text"], json!("/usage of the word"));
    assert!(m.submit(" /usage"));
    let out = m.take_outbox();
    assert_eq!(out[0].params["text"], json!(" /usage"));
  }

  #[test]
  fn slash_commands_wait_for_the_custom_list_before_refusing() {
    let mut m = ready(false);
    m.take_outbox();
    assert!(!m.submit("/review a.rs"));
    let out = m.take_outbox();
    assert_eq!(methods(&out), [method::CUSTOM_COMMANDS_LIST]);
    let why = m.take_notices().pop().unwrap().1;
    assert!(why.contains("press Enter again"), "{why}");
    // Built-in commands are known without it.
    assert_eq!(m.slash("/cost"), Slash::App("usage"));
    assert_eq!(m.slash("/new"), Slash::App("new"));
    assert_eq!(m.slash("hello"), Slash::Send("hello".into()));
  }

  #[test]
  fn a_projects_hooks_are_listed_and_approved_after_a_confirmation() {
    let mut m = ready(false);
    m.line(&event(json!({"type": "session_started", "resumed": false,
      "messages": 0, "notes": ["the project has 1 hook that does not run \
        until you approve it: fmt (/hooks)"]})));
    let out = m.take_outbox();
    let list = out.iter().find(|r| r.method == method::HOOKS_LIST).unwrap();
    let hook = json!({"name": "fmt", "event": "PostToolUse",
      "matcher": "edit:**/*.rs", "run": "rustfmt {path}", "timeout_secs": 60,
      "fail_closed": false, "origin": "project",
      "source": "/p/.chook/config.toml:1", "approved": false,
      "state": "needs_approval", "approval": "runs: rustfmt {path}"});
    m.line(
      &json!({"jsonrpc": "2.0", "id": id_of(list), "result": {
        "hooks": [hook], "problems": []}})
      .to_string(),
    );
    assert_eq!(m.hooks.len(), 1);
    assert!(
      m.take_notices()
        .iter()
        .any(|(_, t)| t.contains("hooks that wait for your approval: fmt"))
    );
    m.hook_action("approve", "fmt");
    assert!(matches!(m.dialog, Some(Dialog::ConfirmHook(_))));
    assert!(m.take_outbox().is_empty(), "nothing before the yes");
    m.hook_approve_confirmed();
    let out = m.take_outbox();
    assert_eq!(methods(&out), [method::HOOKS_APPROVE]);
    assert_eq!(out[0].params, json!({"name": "fmt"}));
    m.line(
      &json!({"jsonrpc": "2.0", "id": id_of(&out[0]), "result": {
        "notices": [{"kind": "note", "text": "approved fmt"}]}})
      .to_string(),
    );
    assert_eq!(methods(&m.take_outbox()), [method::HOOKS_LIST]);
  }
}
