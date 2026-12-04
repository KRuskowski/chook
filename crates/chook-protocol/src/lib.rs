//! The chook engine protocol: JSON-RPC 2.0 messages between a client (the
//! terminal UI, a desktop app, a script) and `chook serve --stdio`.
//!
//! This crate holds the types: the JSON-RPC envelope, the method names
//! with their parameters and results, and the events the engine sends
//! while it works. A client depends on this crate alone; it never needs
//! chook's engine. Pieces the clients share with the terminal chat are
//! here too: the catalogue of slash commands ([`commands`]), the input
//! history file ([`history`]) and the rule for a provider's name
//! ([`provider_name`]).
//!
//! Framing: one JSON-RPC message per line (UTF-8, compact JSON, `\n` at
//! the end). See `docs/protocol.md` for the method and event tables, an
//! example transcript and the versioning policy.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[cfg(feature = "schema")]
use schemars::JsonSchema;

/// The protocol version this crate describes. It goes up when a change
/// would break an existing client (a renamed or removed method, field or
/// event, a changed meaning). New methods, new optional fields and new
/// event types do not change it: clients ignore what they do not know.
pub const PROTOCOL_VERSION: u32 = 1;

/// The `jsonrpc` member of every message.
pub const JSONRPC: &str = "2.0";

// The JSON-RPC envelope.

/// A request or response id.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(untagged)]
pub enum Id {
  Number(i64),
  String(String),
}

/// A call that expects a [`Response`] with the same id.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct Request {
  pub jsonrpc: String,
  pub id: Id,
  pub method: String,
  #[serde(default, skip_serializing_if = "Value::is_null")]
  pub params: Value,
}

/// A message without an answer; the server sends events this way.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct Notification {
  pub jsonrpc: String,
  pub method: String,
  #[serde(default, skip_serializing_if = "Value::is_null")]
  pub params: Value,
}

/// The answer to a [`Request`]: `result` or `error`, never both.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct Response {
  pub jsonrpc: String,
  /// Null only when the request could not be read at all.
  pub id: Option<Id>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub result: Option<Value>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub error: Option<RpcError>,
}

/// Why a request failed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct RpcError {
  pub code: i64,
  pub message: String,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub data: Option<Value>,
}

pub mod commands;
pub mod history;
pub mod provider_name;

/// The error codes chook uses: the JSON-RPC ones and two of its own.
pub mod error_code {
  pub const PARSE_ERROR: i64 = -32700;
  pub const INVALID_REQUEST: i64 = -32600;
  pub const METHOD_NOT_FOUND: i64 = -32601;
  pub const INVALID_PARAMS: i64 = -32602;
  pub const INTERNAL_ERROR: i64 = -32603;
  /// The request was understood but could not be carried out; the
  /// message says why (no such conversation, not allowed, ...).
  pub const FAILED: i64 = -32000;
  /// A method other than `initialize` came before `initialize`.
  pub const NOT_INITIALIZED: i64 = -32002;
}

/// Any message on the wire.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(untagged)]
pub enum Message {
  Request(Request),
  Notification(Notification),
  Response(Response),
}

impl Request {
  pub fn new(id: Id, method: &str, params: Value) -> Request {
    Request {
      jsonrpc: JSONRPC.to_string(),
      id,
      method: method.to_string(),
      params,
    }
  }
}

impl Notification {
  pub fn new(method: &str, params: Value) -> Notification {
    Notification {
      jsonrpc: JSONRPC.to_string(),
      method: method.to_string(),
      params,
    }
  }

  /// The `event` notification carrying `event`.
  pub fn event(event: &Event) -> Notification {
    Notification::new(
      method::EVENT,
      serde_json::to_value(event).unwrap_or(Value::Null),
    )
  }
}

impl Response {
  pub fn ok(id: Id, result: Value) -> Response {
    Response {
      jsonrpc: JSONRPC.to_string(),
      id: Some(id),
      result: Some(result),
      error: None,
    }
  }

  pub fn error(
    id: Option<Id>,
    code: i64,
    message: impl Into<String>,
  ) -> Response {
    Response {
      jsonrpc: JSONRPC.to_string(),
      id,
      result: None,
      error: Some(RpcError {
        code,
        message: message.into(),
        data: None,
      }),
    }
  }
}

/// Method names. Client to server unless noted.
pub mod method {
  /// [`crate::InitializeParams`] → [`crate::InitializeResult`]. Must come
  /// first.
  pub const INITIALIZE: &str = "initialize";
  /// No params → `{}`. The server stops its helpers and exits.
  pub const SHUTDOWN: &str = "shutdown";
  /// No params → [`crate::Status`].
  pub const STATUS: &str = "status";
  /// No params → [`crate::SessionInfo`]: a new, empty conversation.
  pub const SESSION_NEW: &str = "session/new";
  /// [`crate::ResumeParams`] → [`crate::SessionInfo`].
  pub const SESSION_RESUME: &str = "session/resume";
  /// No params → [`crate::SessionList`]: saved conversations.
  pub const SESSION_LIST: &str = "session/list";
  /// [`crate::RenameParams`] → [`crate::SessionInfo`].
  pub const SESSION_RENAME: &str = "session/rename";
  /// No params → [`crate::History`]: the messages of the current
  /// conversation, for a client that shows a resumed one in full.
  pub const SESSION_HISTORY: &str = "session/history";
  /// Compacts the conversation now; params: [`crate::CompactParams`];
  /// result: [`crate::Compacted`].
  pub const SESSION_COMPACT: &str = "session/compact";
  /// What fills the model's context window; result:
  /// [`crate::ContextReport`].
  pub const SESSION_CONTEXT: &str = "session/context";
  /// No params → [`crate::CheckpointList`]: the questions of the
  /// conversation with the files each turn changed, for `/rewind`.
  pub const SESSION_CHECKPOINTS: &str = "session/checkpoints";
  /// [`crate::RewindParams`] → [`crate::Rewound`]: puts the files back as
  /// they were before a turn, and/or takes the conversation back to it.
  pub const SESSION_REWIND: &str = "session/rewind";
  /// [`crate::SessionDeleteParams`] → [`crate::SessionDeleted`]: deletes
  /// a saved conversation (not the current one) with its archive, its
  /// documents and its passages in the conversation history. The client
  /// asks the user first.
  pub const SESSION_DELETE: &str = "session/delete";
  /// [`crate::HistorySearchParams`] → [`crate::HistorySearchResult`]:
  /// searches the text of earlier conversations (with `[context]
  /// history` on; else `enabled` is false and there are no hits).
  pub const HISTORY_SEARCH: &str = "history/search";
  /// [`crate::SendParams`] → [`crate::Accepted`]. The turn runs in the
  /// background; its events follow, ending with `turn_finished`. Sent
  /// while a turn runs, the message waits (`queued`, with its `id`) and
  /// goes into that turn after its current round of tool calls, or
  /// starts the next turn when that one ends first.
  pub const TURN_SEND: &str = "turn/send";
  /// No params → [`crate::Accepted`]: asks the last question again.
  pub const TURN_RETRY: &str = "turn/retry";
  /// [`crate::CancelParams`] → [`crate::Stopped`]. Stops what the
  /// running turn waits for; queued messages are taken back
  /// (`queued_message_withdrawn`). By default (`[helpers]
  /// stop_with_main`) it also stops every queued or running helper of
  /// the session; their work so far stays in their workspaces.
  pub const TURN_CANCEL: &str = "turn/cancel";
  /// [`crate::WithdrawParams`] → [`crate::Withdrawn`]: takes back a
  /// message that waits for the running turn (see `turn/send`).
  pub const TURN_WITHDRAW: &str = "turn/withdraw";
  /// [`crate::AnswerParams`] → `{}`.
  pub const APPROVAL_ANSWER: &str = "approval/answer";
  /// [`crate::ContinueParams`] → `{}`: answers a `continue_requested`
  /// (go on with the question, or stop it with a summary).
  pub const TURN_CONTINUE: &str = "turn/continue";
  /// [`crate::ListModelsParams`] → [`crate::ModelList`].
  pub const MODEL_LIST: &str = "model/list";
  /// [`crate::SetModelParams`] → [`crate::Changed`].
  pub const MODEL_SET: &str = "model/set";
  /// [`crate::SetProviderParams`] → [`crate::ProviderChanged`]: goes on
  /// with the conversation through another provider of the user's
  /// config (and one of its models), read from the config as it is now,
  /// key included. When the running engine cannot reach the provider
  /// (its sandbox lets it connect only to the old one's port), the
  /// answer's `restart` says to start it again, as for folders.
  pub const PROVIDER_SET: &str = "provider/set";
  /// No params → [`crate::Changed`]: the user's config changed (a
  /// provider added, changed or removed, a key kept): the engine reads
  /// its provider's address and key again.
  pub const PROVIDERS_RELOAD: &str = "providers/reload";
  /// [`crate::SetEffortParams`] → [`crate::Changed`].
  pub const EFFORT_SET: &str = "effort/set";
  /// [`crate::SetModeParams`] → [`crate::Changed`].
  pub const MODE_SET: &str = "mode/set";
  /// No params → [`crate::HelperList`].
  pub const HELPERS_LIST: &str = "helpers/list";
  /// [`crate::HelperMessageParams`] → `{}`: a message for a running
  /// helper, which answers it in a turn of its own.
  pub const HELPERS_SEND: &str = "helpers/send";
  /// [`crate::HelperParams`] → `{}`: stops a helper.
  pub const HELPERS_CANCEL: &str = "helpers/cancel";
  /// [`crate::HelperParams`] → [`crate::Changed`]: shows the helper's
  /// changes through `approval_requested` and merges them on a yes.
  pub const HELPERS_MERGE: &str = "helpers/merge";
  /// [`crate::HelperParams`] → [`crate::Changed`]: deletes a finished
  /// helper's workspace. The client asks the user first.
  pub const HELPERS_DROP: &str = "helpers/drop";
  /// [`crate::HelperEventsParams`] → [`crate::HelperEvents`]: the last
  /// events of a helper.
  pub const HELPERS_EVENTS: &str = "helpers/events";
  /// [`crate::HelperApprovalParams`] → `{}`: answers a helper's approval
  /// request (needs `helper_approvals` in `initialize`).
  pub const HELPERS_APPROVE: &str = "helpers/approve";
  /// [`crate::HelperRenameParams`] → [`crate::Changed`]: gives a helper
  /// of this session a new short name.
  pub const HELPERS_RENAME: &str = "helpers/rename";
  /// [`crate::HelperAnswerParams`] → `{}`: the user answers a helper's
  /// question (`helper_question`) directly.
  pub const HELPERS_ANSWER: &str = "helpers/answer";
  /// [`crate::OrchestrateParams`] → [`crate::Changed`]: whether the
  /// model is the orchestrator of its helpers, for the rest of the
  /// session (`/orchestrate on|off`).
  pub const HELPERS_ORCHESTRATE: &str = "helpers/orchestrate";
  /// [`crate::BoardListParams`] → [`crate::BoardList`]: the entries of
  /// the session's team board.
  pub const BOARD_LIST: &str = "board/list";
  /// [`crate::BoardPromoteParams`] → [`crate::Changed`]: keeps board
  /// entries as notes in the project's memory.
  pub const BOARD_PROMOTE: &str = "board/promote";
  /// [`crate::TeamReplyParams`] → `{}`: the answer to a helper engine's
  /// `team_call` (the supervisor sends it for the orchestrator).
  pub const TEAM_REPLY: &str = "team/reply";
  /// [`crate::TeamNoticeParams`] → `{}`: news for a helper engine's
  /// model, added to its next tool result (the supervisor sends it).
  pub const TEAM_NOTICE: &str = "team/notice";
  /// [`crate::MemoryListParams`] → [`crate::MemoryList`]: the facts the
  /// session sees, with its regions.
  pub const MEMORY_LIST: &str = "memory/list";
  /// [`crate::MemoryRecallParams`] → [`crate::MemoryRecallResult`]: the
  /// facts that matter for a query, ranked, each with why.
  pub const MEMORY_RECALL: &str = "memory/recall";
  /// [`crate::MemoryNameParams`] → [`crate::MemoryFactDetails`].
  pub const MEMORY_GET: &str = "memory/get";
  /// [`crate::MemoryRememberParams`] → [`crate::MemoryRemembered`]: saves a
  /// fact, or updates the one of that name in the target region.
  pub const MEMORY_REMEMBER: &str = "memory/remember";
  /// [`crate::MemoryNameParams`] → [`crate::MemoryFactResult`]: deletes a
  /// fact with its links.
  pub const MEMORY_FORGET: &str = "memory/forget";
  /// [`crate::MemoryPromoteParams`] → [`crate::MemoryFactResult`]: moves a
  /// fact to another region (a session or workspace note kept for the
  /// project, a project fact made global).
  pub const MEMORY_PROMOTE: &str = "memory/promote";
  /// [`crate::MemoryUpdateParams`] → [`crate::MemoryFactResult`]: changes
  /// some fields of a fact (its importance, say).
  pub const MEMORY_UPDATE: &str = "memory/update";
  /// No params → [`crate::MemoryLayers`]: every layer the session sees
  /// with its numbers (facts, size, age, vectors), and the state of
  /// meaning search.
  pub const MEMORY_LAYERS: &str = "memory/layers";
  /// [`crate::MemoryMoveParams`] → [`crate::MemoryBulkResult`]: moves one
  /// or several facts to a layer (dragged to another column, say).
  pub const MEMORY_MOVE: &str = "memory/move";
  /// [`crate::MemoryNamesParams`] → [`crate::MemoryBulkResult`]: deletes
  /// several facts with their links.
  pub const MEMORY_FORGET_MANY: &str = "memory/forget_many";
  /// [`crate::MemoryGraphParams`] → [`crate::MemoryGraph`]: how the facts
  /// link to each other and to the files they are about.
  pub const MEMORY_GRAPH: &str = "memory/graph";
  /// Every helper workspace of the project, also from earlier sessions
  /// and dropped ones; result: [`crate::WorkspaceList`].
  pub const WORKSPACES_LIST: &str = "workspaces/list";
  /// One workspace with its changed files; params:
  /// [`crate::WorkspaceParams`], result: [`crate::WorkspaceInfo`].
  pub const WORKSPACES_GET: &str = "workspaces/get";
  /// Shows a workspace's changes (all repositories, one approval) and
  /// merges them on a yes; params: [`crate::WorkspaceParams`], result:
  /// [`crate::Changed`].
  pub const WORKSPACES_MERGE: &str = "workspaces/merge";
  /// Deletes a workspace's folder and memory notes; params:
  /// [`crate::WorkspaceParams`], result: [`crate::Changed`].
  pub const WORKSPACES_DROP: &str = "workspaces/drop";
  /// A new short name for a workspace; params:
  /// [`crate::WorkspaceRenameParams`], result: [`crate::Changed`].
  pub const WORKSPACES_RENAME: &str = "workspaces/rename";
  /// Drops every merged workspace and forgets the dropped ones; with
  /// [`crate::WorkspacePruneParams`] `stale`, also the stale ones (the
  /// client asks first); result: [`crate::WorkspacePruned`].
  pub const WORKSPACES_PRUNE: &str = "workspaces/prune";
  /// A new turn of a finished helper in its workspace; params:
  /// [`crate::WorkspaceResumeParams`], result: [`crate::Changed`].
  pub const WORKSPACES_RESUME: &str = "workspaces/resume";
  /// No params → [`crate::InstructionsList`]: the instruction files
  /// (`CHOOK.md`) that apply to the session, existing or not.
  pub const INSTRUCTIONS_LIST: &str = "instructions/list";
  /// [`crate::InstructionsFileParams`] → [`crate::InstructionsText`]: one
  /// instruction file's text and revision.
  pub const INSTRUCTIONS_READ: &str = "instructions/read";
  /// [`crate::InstructionsWriteParams`] → [`crate::InstructionsWritten`]:
  /// saves an instruction file, unless it changed since its revision.
  pub const INSTRUCTIONS_WRITE: &str = "instructions/write";
  /// No params → [`crate::Accepted`]: a turn in which the model looks
  /// through the project and proposes a `CHOOK.md` (or improvements to
  /// the one there), shown for approval (`/init`).
  pub const INSTRUCTIONS_INIT: &str = "instructions/init";
  /// [`crate::FileParams`] → [`crate::FileText`]: a project file's text
  /// and revision, for the user's editor.
  pub const FILES_READ: &str = "files/read";
  /// [`crate::FileWriteParams`] → [`crate::FileWritten`]: saves a project
  /// file as the user, unless it changed since its revision.
  pub const FILES_WRITE: &str = "files/write";
  /// No params → [`crate::DocumentList`]: the indexed documents the
  /// session can search (this conversation's, the project's, global).
  pub const DOCUMENTS_LIST: &str = "documents/list";
  /// [`crate::DocumentKeepParams`] → [`crate::DocumentResult`]: keeps a
  /// document of this conversation for the project (or for every
  /// project), so later conversations can search it too.
  pub const DOCUMENTS_KEEP: &str = "documents/keep";
  /// [`crate::DocumentParams`] → [`crate::DocumentResult`]: deletes a
  /// document with its index.
  pub const DOCUMENTS_FORGET: &str = "documents/forget";
  /// No params → [`crate::McpList`]: the MCP servers of the session,
  /// their state, tools and prompts.
  pub const MCP_LIST: &str = "mcp/list";
  /// [`crate::McpServerParams`] → [`crate::Changed`]: the user approves a
  /// server of the project's `.mcp.json` for this project, and it starts.
  /// Only for the user's own word: the client shows
  /// [`crate::McpServerInfo::approval`] first.
  pub const MCP_APPROVE: &str = "mcp/approve";
  /// [`crate::McpEnableParams`] → [`crate::Changed`]: switches a server
  /// on or off in this project (kept for later sessions).
  pub const MCP_ENABLE: &str = "mcp/enable";
  /// [`crate::McpServerParams`] → [`crate::Changed`]: starts a server
  /// again (after a crash, say).
  pub const MCP_RESTART: &str = "mcp/restart";
  /// [`crate::McpPromptParams`] → [`crate::McpPromptText`]: a server's
  /// prompt with its arguments filled in, as the text of a message the
  /// client can send.
  pub const MCP_PROMPT: &str = "mcp/prompt";
  /// [`crate::FolderAddParams`] → [`crate::FoldersChanged`]: adds a folder
  /// to the session. The kernel sandbox cannot widen a running engine, so
  /// the client restarts it (see [`crate::FoldersChanged::restart`]).
  pub const FOLDERS_ADD: &str = "folders/add";
  /// [`crate::FolderRemoveParams`] → [`crate::FoldersChanged`]: leaves a
  /// folder out of the session, with the same restart.
  pub const FOLDERS_REMOVE: &str = "folders/remove";
  /// [`crate::SandboxSetParams`] → [`crate::SandboxChanged`]: changes the
  /// commands' network, their `network_commands` or the protection of
  /// `.git` for this session. The network applies to the next command
  /// where each command gets its own (Linux); the rest needs chook to
  /// start again, which the answer's `restart` says (as for folders).
  pub const SANDBOX_SET: &str = "sandbox/set";
  /// No params → [`crate::CommandList`]: the commands the model ran in
  /// this session, the running ones first.
  pub const COMMANDS_LIST: &str = "commands/list";
  /// [`crate::CommandOutputParams`] → [`crate::CommandOutput`]: what a
  /// command printed (the start and the end of long output).
  pub const COMMANDS_OUTPUT: &str = "commands/output";
  /// [`crate::CommandParams`] → `{}`: stops a running command and
  /// everything it started.
  pub const COMMANDS_STOP: &str = "commands/stop";
  /// No params → [`crate::HookList`]: the session's hooks, the user's and
  /// the project's, with their state.
  pub const HOOKS_LIST: &str = "hooks/list";
  /// [`crate::HookParams`] → [`crate::Changed`]: the user approves a
  /// project's hook (its exact definition) for this project. Only for the
  /// user's own word: the client shows [`crate::HookInfo::approval`]
  /// first.
  pub const HOOKS_APPROVE: &str = "hooks/approve";
  /// No params → [`crate::CustomCommandList`]: the custom commands
  /// (Markdown files) and skills of the session.
  pub const CUSTOM_COMMANDS_LIST: &str = "custom_commands/list";
  /// [`crate::CustomCommandCall`] → [`crate::CustomCommandText`]: a custom
  /// command with its arguments filled in, as it would be sent.
  pub const CUSTOM_COMMANDS_EXPAND: &str = "custom_commands/expand";
  /// Server to client notification; params: an [`crate::Event`].
  pub const EVENT: &str = "event";

  /// Every client-to-server method.
  pub const ALL: [&str; 76] = [
    INITIALIZE,
    SHUTDOWN,
    STATUS,
    SESSION_NEW,
    SESSION_RESUME,
    SESSION_LIST,
    SESSION_RENAME,
    SESSION_HISTORY,
    SESSION_COMPACT,
    SESSION_CONTEXT,
    SESSION_CHECKPOINTS,
    SESSION_REWIND,
    SESSION_DELETE,
    HISTORY_SEARCH,
    TURN_SEND,
    TURN_RETRY,
    TURN_CANCEL,
    APPROVAL_ANSWER,
    MODEL_LIST,
    MODEL_SET,
    PROVIDER_SET,
    PROVIDERS_RELOAD,
    EFFORT_SET,
    MODE_SET,
    HELPERS_LIST,
    HELPERS_SEND,
    HELPERS_CANCEL,
    HELPERS_MERGE,
    HELPERS_DROP,
    HELPERS_EVENTS,
    HELPERS_APPROVE,
    HELPERS_RENAME,
    HELPERS_ANSWER,
    HELPERS_ORCHESTRATE,
    BOARD_LIST,
    BOARD_PROMOTE,
    TEAM_REPLY,
    TEAM_NOTICE,
    MEMORY_LIST,
    MEMORY_RECALL,
    MEMORY_GET,
    MEMORY_REMEMBER,
    MEMORY_FORGET,
    MEMORY_PROMOTE,
    MEMORY_UPDATE,
    WORKSPACES_LIST,
    WORKSPACES_GET,
    WORKSPACES_MERGE,
    WORKSPACES_DROP,
    WORKSPACES_RENAME,
    WORKSPACES_PRUNE,
    WORKSPACES_RESUME,
    INSTRUCTIONS_LIST,
    INSTRUCTIONS_READ,
    INSTRUCTIONS_WRITE,
    INSTRUCTIONS_INIT,
    FILES_READ,
    FILES_WRITE,
    DOCUMENTS_LIST,
    DOCUMENTS_KEEP,
    DOCUMENTS_FORGET,
    MCP_LIST,
    MCP_APPROVE,
    MCP_ENABLE,
    MCP_RESTART,
    MCP_PROMPT,
    FOLDERS_ADD,
    FOLDERS_REMOVE,
    SANDBOX_SET,
    COMMANDS_LIST,
    COMMANDS_OUTPUT,
    COMMANDS_STOP,
    HOOKS_LIST,
    HOOKS_APPROVE,
    CUSTOM_COMMANDS_LIST,
    CUSTOM_COMMANDS_EXPAND,
  ];
}

// Shared vocabulary.

/// How hard the model thinks.
#[derive(
  Debug,
  Clone,
  Copy,
  PartialEq,
  Eq,
  PartialOrd,
  Ord,
  Hash,
  Serialize,
  Deserialize,
)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum Effort {
  Low,
  Medium,
  High,
  Xhigh,
  Max,
}

/// What the model may do without asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
  /// No file tools are offered.
  Chat,
  /// Read-only.
  Plan,
  /// Every change asks first.
  Ask,
  /// Changes inside the project are applied without asking.
  AutoEdit,
  /// Nothing asks (deny rules and the sandbox still apply).
  Yolo,
}

/// The answer to an approval request. The short forms are what the
/// terminal UI's prompt takes and are accepted as well.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Decision {
  /// `y`: yes, this once.
  #[serde(alias = "y")]
  Yes,
  /// `s`: yes, and to this kind of call on this file for the session.
  #[serde(alias = "s")]
  Session,
  /// `p`: yes, and add a permanent rule to the user's config file.
  #[serde(alias = "p")]
  Permanent,
  /// `n`: no (a reason may come along).
  #[serde(alias = "n")]
  No,
  /// `d`: no, and tell the model why (the reason).
  #[serde(alias = "d")]
  Decline,
  /// `q`: no, and stop the whole turn.
  #[serde(alias = "q")]
  Quit,
  /// Nobody can be asked (no terminal, no user at the client). The model
  /// is told that the user has to allow such changes beforehand.
  Unavailable,
}

impl Decision {
  /// The letter of the terminal prompt; `-` for [`Decision::Unavailable`].
  pub fn letter(self) -> &'static str {
    match self {
      Decision::Yes => "y",
      Decision::Session => "s",
      Decision::Permanent => "p",
      Decision::No => "n",
      Decision::Decline => "d",
      Decision::Quit => "q",
      Decision::Unavailable => "-",
    }
  }

  /// The name on the wire, e.g. `permanent`.
  pub fn name(self) -> &'static str {
    match self {
      Decision::Yes => "yes",
      Decision::Session => "session",
      Decision::Permanent => "permanent",
      Decision::No => "no",
      Decision::Decline => "decline",
      Decision::Quit => "quit",
      Decision::Unavailable => "unavailable",
    }
  }
}

/// How a piece of work ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
  Done,
  Failed,
  /// Not carried out (declined, not allowed, stopped).
  Skipped,
}

/// The kind of a [`Event::Notice`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum NoticeKind {
  /// Information, shown dim in the terminal UI.
  Note,
  /// Something worth attention (yellow).
  Warning,
  /// Something failed (red).
  Error,
  /// A short line from an approval prompt (rule added, ...).
  Approval,
}

/// Model tier, from chook's model table or the config file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum Tier {
  Light,
  Standard,
  Frontier,
}

/// Dollars per million tokens.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct Price {
  pub input: f64,
  pub output: f64,
}

/// One model the provider offers, with what chook knows about it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct ModelInfo {
  pub id: String,
  #[serde(default)]
  pub tier: Option<Tier>,
  /// Effort levels it takes, lowest first; empty for none.
  #[serde(default)]
  pub levels: Vec<Effort>,
  /// The level it uses when none is sent, where documented.
  #[serde(default)]
  pub default_level: Option<Effort>,
  /// The level the picker starts from for this model.
  #[serde(default)]
  pub start_level: Option<Effort>,
  #[serde(default)]
  pub price: Option<Price>,
  /// The model sees images: true, false, or none when chook does not
  /// know.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub vision: Option<bool>,
  /// The context window in tokens, when chook knows it.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub context: Option<u64>,
  /// The session uses this model.
  #[serde(default)]
  pub current: bool,
  /// The model chook recommends from this list: the one it chooses for
  /// a provider without a default model (the user's `[models] prefer`
  /// first, see docs/providers.md). At most one in a list; a client
  /// shows it first.
  #[serde(default)]
  pub recommended: bool,
}

/// Spend and limit of the key, when the provider reports them.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct Budget {
  #[serde(default)]
  pub spend: Option<f64>,
  #[serde(default)]
  pub max: Option<f64>,
}

/// Tokens, cost and time of a turn (all of its requests together).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct Usage {
  #[serde(default)]
  pub prompt_tokens: Option<u64>,
  #[serde(default)]
  pub completion_tokens: Option<u64>,
  /// Prompt tokens that came from the provider's prompt cache.
  #[serde(default)]
  pub cache_read: Option<u64>,
  /// Prompt tokens added to the cache.
  #[serde(default)]
  pub cache_write: Option<u64>,
  /// Dollars, when the provider says.
  #[serde(default)]
  pub cost: Option<f64>,
  pub elapsed_ms: u64,
  /// Of the prompt tokens, about how many the attachments (images, PDFs,
  /// files) of the conversation took: chook's estimate, the provider
  /// counts them in `prompt_tokens`.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub attachment_tokens: Option<u64>,
}

/// What the session looks like now.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct Status {
  pub model: String,
  /// The effort in use; none for models without levels.
  #[serde(default)]
  pub effort: Option<Effort>,
  /// The level asked for (flag or config) before it was fitted.
  #[serde(default)]
  pub effort_wanted: Option<Effort>,
  pub provider: String,
  pub mode: Mode,
  /// The session has file tools at all (false after `--chat`).
  pub tools: bool,
  /// A turn is running.
  pub busy: bool,
  /// Helpers of this session that are queued or running, by name.
  #[serde(default)]
  pub helpers: Vec<String>,
  #[serde(default)]
  pub budget: Budget,
  /// What this session's answers cost so far, when the provider says.
  #[serde(default)]
  pub session_cost: Option<f64>,
  /// What the session's helpers cost so far, on top of `session_cost`
  /// (the session's total is the two together), when their provider
  /// says; none without helpers.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub helpers_cost: Option<f64>,
  /// Tokens and time of the last complete answer.
  #[serde(default)]
  pub last: Option<Usage>,
  /// The running turn so far: tokens, cost and time of its requests
  /// together, after each of them; none between turns.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub turn: Option<Usage>,
  /// The current conversation, once it has been saved.
  #[serde(default)]
  pub conversation: Option<String>,
  #[serde(default)]
  pub title: Option<String>,
  /// The persistent memory; none in a chat without file tools.
  #[serde(default)]
  pub memory: Option<MemoryStatus>,
  /// How full the model's context window is.
  #[serde(default)]
  pub context: Option<ContextStatus>,
  /// The named project the session belongs to (`chook -P NAME`).
  #[serde(default)]
  pub project: Option<String>,
  /// The session's folders; the first is the one it started in. With
  /// several, the model's paths start with a folder's name. Empty in a
  /// chat without file tools.
  #[serde(default)]
  pub folders: Vec<FolderInfo>,
  /// The model's task list (`update_tasks`); empty while it has none.
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub tasks: Vec<TaskItem>,
  /// Whether the model is to be the orchestrator of its helpers (see
  /// `helpers/orchestrate`); none in a session without helpers.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub orchestrate: Option<bool>,
  /// What holds the session in now, and what `sandbox/set` can change;
  /// none in a chat without file tools.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub sandbox: Option<Box<SandboxStatus>>,
  /// What the project's helper workspaces take on disk; none in a
  /// session without helpers (or before it was looked at).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub workspaces: Option<Box<WorkspaceUsage>>,
  /// Tool calls of this session whose arguments chook brought into the
  /// format of the tool's schema before they ran (a list sent as text, a
  /// number in quotes, arguments inside `{"parameters": ...}`).
  #[serde(default, skip_serializing_if = "is_zero")]
  pub argument_repairs: u64,
}

/// The project's helper workspaces in a few numbers, for a status line
/// or a sidebar: what they take, and the ones to clean up.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct WorkspaceUsage {
  /// Workspaces with a folder.
  pub count: u64,
  /// What their folders take, as far as measured.
  pub disk_bytes: u64,
  /// Some sizes are still being measured.
  #[serde(default)]
  pub disk_pending: bool,
  /// Merged workspaces whose folder is still there.
  #[serde(default)]
  pub merged: u64,
  /// Stale workspaces (finished, never merged, unchanged for
  /// `stale_days`), by display name; `workspaces/prune` with `stale`
  /// deletes them.
  #[serde(default)]
  pub stale: Vec<String>,
  /// After how many days a finished, unmerged workspace is stale.
  pub stale_days: u32,
  /// Finished workspaces whose changes were never merged, by display
  /// name: chook keeps them until they are merged or dropped;
  /// `workspaces/prune` with `all` deletes them (keeping a copy).
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub unmerged: Vec<String>,
}

/// How full the model's context window is, for the status line's meter.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct ContextStatus {
  /// The model's window in tokens; none when chook does not know it
  /// (`[models."name"] context = N` tells it).
  #[serde(default)]
  pub window: Option<u64>,
  /// Tokens the next request takes: the provider's count of the last
  /// request, scaled for what came since.
  pub used: u64,
  /// `used` rests on a count from the provider (false: chook's estimate
  /// alone, before the first answer).
  #[serde(default)]
  pub reported: bool,
  /// Compaction starts by itself at `threshold` of the window.
  pub auto_compact: bool,
  pub threshold: f64,
  /// How often this conversation was compacted.
  #[serde(default)]
  pub compactions: u32,
}

/// What a request reported by `usage_updated` was for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum UsageSource {
  /// The model's answer: a request of the turn (one per round of tool
  /// calls).
  Answer,
  /// A summary of the older part of the conversation (compaction).
  Compaction,
}

/// Tokens and cost after one request to the model ended, as the
/// provider reported them (`usage_updated`). Nothing is estimated: a
/// request counts once its answer is complete.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct UsageUpdate {
  pub source: UsageSource,
  /// That request alone.
  pub request: Usage,
  /// The running turn so far: its answer requests together, as
  /// `turn_finished` reports them at its end; none outside a turn (a
  /// `/compact`).
  #[serde(default)]
  pub turn: Option<Usage>,
  /// As in [`Status::session_cost`], this request included.
  #[serde(default)]
  pub session_cost: Option<f64>,
  /// As in [`Status::helpers_cost`].
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub helpers_cost: Option<f64>,
  /// How full the context window is now.
  pub context: ContextStatus,
  /// Spend and limit of the key, this turn so far included, when the
  /// provider reports them.
  #[serde(default)]
  pub budget: Budget,
}

/// Why a conversation was compacted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CompactReason {
  /// `session/compact` (`/compact`).
  Manual,
  /// The conversation filled the window past the threshold.
  Auto,
  /// The provider refused a request as too long; it is sent again.
  Overflow,
}

/// One part of what fills the window.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct ContextPart {
  /// `system prompt`, `instructions`, `memory index`, `tools`,
  /// `summary`, `messages`, `tool results`, `attachments`, `recalled`.
  pub name: String,
  pub tokens: u64,
}

/// What fills the model's context window, for `/context`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct ContextReport {
  pub model: String,
  #[serde(default)]
  pub window: Option<u64>,
  /// As in [`ContextStatus::used`].
  pub used: u64,
  #[serde(default)]
  pub reported: bool,
  /// chook's estimate, part by part (they add up to about `used`).
  pub parts: Vec<ContextPart>,
  #[serde(default)]
  pub compactions: u32,
  /// The summary in force, if the conversation was summarized.
  #[serde(default)]
  pub summary: Option<String>,
  /// Messages sent as their summary or a stub, and the passages of the
  /// archive that keeps them searchable.
  #[serde(default)]
  pub archived_messages: u64,
  #[serde(default)]
  pub archived_passages: u64,
  /// The archive also searches by meaning (the local model is loaded).
  #[serde(default)]
  pub meaning: bool,
  pub auto_compact: bool,
  pub threshold: f64,
  pub auto_recall: bool,
  #[serde(default)]
  pub compact_model: Option<String>,
  /// The conversation history: `off`, `project` or `all`.
  #[serde(default = "history_off")]
  pub history: String,
  /// Automatic recall also looks in the history.
  #[serde(default)]
  pub history_recall: bool,
  /// Asked while a turn ran: the numbers are those of the conversation
  /// as of the turn's last request, not of the finished turn.
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub during_turn: bool,
}

fn history_off() -> String {
  "off".to_string()
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct CompactParams {
  /// What the summary should keep in mind, e.g. `the open bug in
  /// parser.rs`.
  #[serde(default)]
  pub focus: Option<String>,
}

/// What a compaction did.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct Compacted {
  pub reason: CompactReason,
  /// The prompt before and after, as chook estimates it.
  pub tokens_before: u64,
  pub tokens_after: u64,
  /// Messages newly folded into the summary.
  pub summarized: u64,
  /// Tool outputs and files newly cut down to a stub.
  pub elided: u64,
  /// The index of the first message still sent word for word: the
  /// transcript's divider goes before it.
  pub at: u64,
  /// Passages written to the conversation's archive.
  #[serde(default)]
  pub archived: u64,
  /// The summary in force.
  #[serde(default)]
  pub summary: Option<String>,
  /// The model that wrote it.
  #[serde(default)]
  pub model: Option<String>,
  /// Something the user should know (the summary failed, ...).
  #[serde(default)]
  pub note: Option<String>,
}

/// One folder of a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct FolderInfo {
  /// What the model calls it (the first part of its paths when the
  /// session has several folders).
  pub name: String,
  pub path: String,
  /// The model may change files in it (as the permissions allow); false
  /// for a read-only folder.
  pub writable: bool,
}

/// Params of `folders/add`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct FolderAddParams {
  /// An absolute path.
  pub path: String,
  /// The model may only read it.
  #[serde(default)]
  pub read_only: bool,
  /// What the model calls it; default: the folder's own name, made
  /// unique.
  #[serde(default)]
  pub name: Option<String>,
}

/// Params of `folders/remove`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct FolderRemoveParams {
  /// The folder's name (see [`FolderInfo::name`]).
  pub name: String,
}

/// The answer to `folders/add` and `folders/remove`. Nothing has changed
/// yet: the engine is idle and its conversation saved, and the client
/// now starts `chook serve` again with the environment variable
/// `CHOOK_RESTART` set to [`FoldersChanged::restart`] (other arguments as
/// before; `--continue` and `--resume` are overridden), then shuts this
/// one down. The new engine opens the same conversation with the new
/// folders, after checking them itself, and says what became of them in
/// the notes of its `session_started`.
///
/// Unless [`FoldersChanged::unchanged`]: the folder can be reached
/// already (it lies inside a folder of the session, or is one), the
/// folders stay as they are, and the client shows the notices instead
/// of restarting. (A client that restarts anyway gets the same folders
/// again.)
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct FoldersChanged {
  #[serde(default)]
  pub project: Option<String>,
  /// The folders after the restart.
  pub folders: Vec<FolderInfo>,
  /// The conversation the new engine goes on with; none while it is
  /// still empty.
  #[serde(default)]
  pub conversation: Option<String>,
  /// The value for `CHOOK_RESTART`.
  pub restart: String,
  /// Nothing to change: no restart is needed.
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub unchanged: bool,
  /// What to tell the user (why nothing changes).
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub notices: Vec<NoticeLine>,
}

/// The network of the model's commands, from none to all of it.
#[derive(
  Debug,
  Clone,
  Copy,
  PartialEq,
  Eq,
  PartialOrd,
  Ord,
  Hash,
  Serialize,
  Deserialize,
)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum CommandNetwork {
  /// No network for any command (`[run] network = "none"` with an empty
  /// `network_commands`).
  None,
  /// No network, except HTTPS for the commands of `network_commands`.
  Listed,
  /// HTTPS and DNS for every command (`network = "provider"`).
  Provider,
  /// Not restricted (`network = "any"`).
  Any,
}

/// Where a folder of [`SandboxStatus::folders`] comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum SandboxFolderKind {
  /// A folder of the session (the project's).
  Project,
  /// `[sandbox] extra_read` or `extra_write`.
  Extra,
  /// `[run] read` or `write`: for commands only.
  Commands,
}

/// A folder the sandbox opens, for the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct SandboxFolder {
  pub path: String,
  /// It may be changed; else only read.
  pub writable: bool,
  pub kind: SandboxFolderKind,
}

/// What holds the session in, as it is now ([`Status::sandbox`]): chook
/// itself and the model's commands, in words for the user, with what
/// `sandbox/set` can change.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct SandboxStatus {
  /// The kernel confines chook itself (Landlock, an AppContainer).
  pub locked: bool,
  /// e.g. `Landlock fully enforced (ABI 7)`, or why it is off.
  pub lock: String,
  /// chook's own network, e.g. `network: TCP only to ports 443, 53`;
  /// none when it is not restricted.
  #[serde(default)]
  pub network: Option<String>,
  /// The folders the file tools and commands reach, the session's first.
  #[serde(default)]
  pub folders: Vec<SandboxFolder>,
  /// The model's commands; none when the session has none.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub commands: Option<CommandSandbox>,
  /// Why the session has no commands.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub commands_off: Option<String>,
}

/// The sandbox of the model's commands (see docs/commands.md).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct CommandSandbox {
  /// The kernel confines them; false: they run as the user, and each one
  /// asks.
  pub confined: bool,
  /// e.g. `Landlock ABI 7`, `AppContainer chook.run.…`, or why there is
  /// none.
  pub mechanism: String,
  /// What holds them, e.g. `Landlock ABI 7`, `seccomp filter`, `user
  /// namespace` (Linux) or `AppContainer …`, `job object` (Windows).
  #[serde(default)]
  pub layers: Vec<String>,
  /// Their network now.
  pub network: CommandNetwork,
  /// The runner's words for it, e.g. `network: TCP only to ports 443,
  /// 53`.
  pub network_text: String,
  /// Commands that get HTTPS with the network off (`listed`).
  #[serde(default)]
  pub network_commands: Vec<String>,
  /// A change of the network applies to the next command (each command
  /// gets its own); false: it needs a restart.
  pub network_live: bool,
  /// The most network `sandbox/set` may give them: a project's
  /// `.chook/config.toml` can only tighten. None: no limit.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub network_max: Option<CommandNetwork>,
  /// Why there is a limit (the file that sets it).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub network_max_why: Option<String>,
  /// The setting `protect_git` as the session has it.
  pub protect_git: bool,
  /// The hooks and settings of `.git` are read only for commands now.
  pub git_protected: bool,
  /// Why `protect_git` cannot be changed here (a project file sets it,
  /// or the system cannot protect `.git`).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub protect_git_fixed: Option<String>,
  /// The time limit of a command, and the most one may ask for.
  pub timeout_secs: u64,
  pub max_timeout_secs: u64,
  /// What does not hold on this system, in a few words each (for
  /// example `.git is not protected: ...`, `commands cannot open NUL`).
  #[serde(default)]
  pub gaps: Vec<String>,
}

/// Params of `sandbox/set`: what to change, the rest stays.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct SandboxSetParams {
  /// The commands' network.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub network: Option<CommandNetwork>,
  /// The commands that get HTTPS with the network off (globs like `run`
  /// rules, e.g. `npm install*`).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub network_commands: Option<Vec<String>>,
  /// Keep the hooks and settings of `.git` read only for commands.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub protect_git: Option<bool>,
}

/// The answer to `sandbox/set`. Without `restart` the change holds from
/// the next command on; with it nothing has changed yet, and the client
/// starts `chook serve` again with `CHOOK_RESTART` set to it, as after
/// `folders/add` ([`FoldersChanged`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct SandboxChanged {
  /// What to tell the user.
  #[serde(default)]
  pub notices: Vec<NoticeLine>,
  /// The sandbox now (before the restart, when there is one).
  pub sandbox: SandboxStatus,
  /// The value for `CHOOK_RESTART`, when the change needs a restart.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub restart: Option<String>,
}

/// The memory of a session, for the status line.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryStatus {
  /// The remembered facts can be used (read, and saved when the mode
  /// allows).
  pub enabled: bool,
  /// How many facts the index in the system prompt lists.
  pub facts: u64,
  /// The instruction files in the system prompt, as shown to the user.
  #[serde(default)]
  pub instructions: Vec<String>,
  /// Why the memory is off, when it is.
  #[serde(default)]
  pub off: Option<String>,
}

/// A saved conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct SessionSummary {
  /// What `session/resume` takes.
  pub id: String,
  pub title: String,
  /// RFC 3339.
  pub updated: String,
  pub model: String,
  pub provider: String,
  pub messages: u64,
  /// The project folder it was started in.
  #[serde(default)]
  pub root: Option<String>,
}

/// The current conversation, after it was started, resumed or renamed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct SessionInfo {
  #[serde(default)]
  pub id: Option<String>,
  #[serde(default)]
  pub title: Option<String>,
  pub messages: u64,
  /// What to tell the user (the recap of a resumed conversation, ...).
  #[serde(default)]
  pub notes: Vec<String>,
}

/// The state of a helper agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum HelperState {
  Created,
  Queued,
  Running,
  Done,
  Failed,
  Timeout,
  Interrupted,
  Merged,
  /// Its folder was deleted; only `workspaces/*` show it, until it is
  /// pruned.
  Dropped,
}

/// A helper agent's workspace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct HelperInfo {
  /// The workspace name, `<project>-<slug>`.
  pub workspace: String,
  /// The short name the model gave it (`login`), if any.
  #[serde(default)]
  pub short_name: Option<String>,
  pub state: HelperState,
  #[serde(default)]
  pub model: Option<String>,
  pub task: String,
  #[serde(default)]
  pub elapsed_secs: Option<i64>,
  #[serde(default)]
  pub files_changed: Option<u64>,
  #[serde(default)]
  pub error: Option<String>,
  /// Its final answer.
  #[serde(default)]
  pub summary: Option<String>,
  /// The workspace was started in this session.
  #[serde(default)]
  pub this_session: bool,
  /// The folder of its copy of the project.
  #[serde(default)]
  pub path: Option<String>,
  /// The question it waits to have answered, if any.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub question: Option<HelperQuestion>,
  /// Its latest reports, oldest first (at most five).
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub reports: Vec<HelperReport>,
}

/// A question a helper put to its orchestrator (`ask_orchestrator`). The
/// helper waits for the answer, up to `question_timeout`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct HelperQuestion {
  /// What `helpers/answer` refers to.
  pub id: u64,
  pub question: String,
  /// Answers the helper suggests; any text is a valid answer.
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub options: Vec<String>,
  /// The orchestrator passed it on to the user.
  #[serde(default)]
  pub escalated: bool,
  /// The orchestrator's note for the user, when it passed the question
  /// on.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub note: Option<String>,
}

/// Who settled a helper's question.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum QuestionEnd {
  Orchestrator,
  User,
  /// Nobody answered in time; the helper decided itself.
  Timeout,
  /// The helper stopped waiting (its turn was stopped, or it ended).
  Gone,
}

/// What a helper's report is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ReportKind {
  /// How far it got; never wakes the orchestrator.
  Progress,
  /// Something the orchestrator should know, e.g. a surprise that
  /// affects other helpers.
  Warning,
  /// It cannot go on without help.
  Blocker,
  /// A part others wait for is done before the whole task is.
  DoneEarly,
}

impl ReportKind {
  /// The name the tools and the user see, e.g. `done-early`.
  pub fn name(self) -> &'static str {
    match self {
      ReportKind::Progress => "progress",
      ReportKind::Warning => "warning",
      ReportKind::Blocker => "blocker",
      ReportKind::DoneEarly => "done-early",
    }
  }

  /// Reads `progress`, `warning`, `blocker`, `done-early` (or
  /// `done_early`).
  pub fn parse(text: &str) -> Option<ReportKind> {
    match text.trim().to_ascii_lowercase().replace('_', "-").as_str() {
      "progress" => Some(ReportKind::Progress),
      "warning" => Some(ReportKind::Warning),
      "blocker" => Some(ReportKind::Blocker),
      "done-early" => Some(ReportKind::DoneEarly),
      _ => None,
    }
  }

  /// Whether it stops the orchestrator's `wait_agents`.
  pub fn wakes(self) -> bool {
    matches!(self, ReportKind::Warning | ReportKind::Blocker)
  }
}

/// A short message of a helper to its orchestrator (`report`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct HelperReport {
  pub kind: ReportKind,
  pub text: String,
  /// Unix seconds.
  pub at: i64,
}

/// What a team board entry is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum BoardKind {
  /// Something settled that others should follow.
  Decision,
  /// A function, type, format or file layout others build on.
  Interface,
  /// "I am changing these files": overlapping claims are reported.
  Claim,
  /// An open question for whoever knows.
  Question,
  /// Anything else worth sharing.
  Note,
}

impl BoardKind {
  pub const ALL: [BoardKind; 5] = [
    BoardKind::Decision,
    BoardKind::Interface,
    BoardKind::Claim,
    BoardKind::Question,
    BoardKind::Note,
  ];

  pub fn name(self) -> &'static str {
    match self {
      BoardKind::Decision => "decision",
      BoardKind::Interface => "interface",
      BoardKind::Claim => "claim",
      BoardKind::Question => "question",
      BoardKind::Note => "note",
    }
  }

  pub fn parse(text: &str) -> Option<BoardKind> {
    let text = text.trim().to_ascii_lowercase();
    BoardKind::ALL.into_iter().find(|k| k.name() == text)
  }
}

/// Where a step of the model's task list stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TaskState {
  /// Not started.
  Open,
  /// Being worked on (by the model, or by the helper it names).
  InProgress,
  Done,
  /// Cannot go on for now (the note says why).
  Blocked,
}

impl TaskState {
  pub const ALL: [TaskState; 4] = [
    TaskState::Open,
    TaskState::InProgress,
    TaskState::Done,
    TaskState::Blocked,
  ];

  pub fn name(self) -> &'static str {
    match self {
      TaskState::Open => "open",
      TaskState::InProgress => "in_progress",
      TaskState::Done => "done",
      TaskState::Blocked => "blocked",
    }
  }
}

/// One step of the model's task list (its tool `update_tasks`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct TaskItem {
  /// Stable while the list changes: the model's, else its position
  /// (`1`, `2`, ...) when it first came.
  pub id: String,
  pub title: String,
  pub state: TaskState,
  /// The short name of the helper working on it (orchestrator only).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub helper: Option<String>,
  /// A word on it: why it is blocked, what came of it.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub note: Option<String>,
}

/// One entry of the team board.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct BoardEntry {
  /// Counts up per project, from 1.
  pub id: u64,
  /// `orchestrator`, or the helper's name.
  pub author: String,
  /// The helper's workspace; none for the orchestrator.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub workspace: Option<String>,
  pub kind: BoardKind,
  pub text: String,
  /// The files it is about, relative to the project.
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub paths: Vec<String>,
  /// Unix seconds.
  pub at: i64,
  /// The project memory note it was kept as.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub promoted: Option<String>,
}

impl HelperInfo {
  /// The short name, else the workspace name.
  pub fn name(&self) -> &str {
    self.short_name.as_deref().unwrap_or(&self.workspace)
  }
}

/// Something waiting for the user's yes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct ApprovalRequest {
  /// What `approval/answer` refers to.
  pub id: u64,
  /// The call, e.g. `edit_file calc.py`.
  pub title: String,
  /// e.g. `Edit calc.py (+1 -1)`; may be empty.
  #[serde(default)]
  pub summary: String,
  /// The diff (or the task of a helper); may be empty.
  #[serde(default)]
  pub diff: String,
  /// The question, e.g. `apply?`, `read?`, `merge?`.
  pub verb: String,
  /// The permission class: read, write, edit, delete, spawn, merge, ...
  pub class: String,
  /// What an `s` answer allows, e.g. `edit of calc.py` or `merge call`.
  pub target: String,
  /// The answers that make sense here.
  pub answers: Vec<Decision>,
  /// The session rule an `s` answer adds, e.g. `allow edit:calc.py`.
  #[serde(default)]
  pub session_rule: Option<String>,
  /// The rule a `p` answer writes, and the file it goes to.
  #[serde(default)]
  pub permanent_rule: Option<String>,
  #[serde(default)]
  pub permanent_file: Option<String>,
  /// For a question with several ways to say yes (keeping a helper's
  /// memory notes for the project or for every project): the options. A
  /// `yes` answer names one in `choice`; without one, the first applies.
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub choices: Vec<Choice>,
  /// A command that runs without the sandbox (absent otherwise): chook
  /// asks for every such command whatever the mode and the rules, so
  /// `answers` has no `session` and no `permanent`. Say so to the user.
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub unconfined: bool,
}

impl ApprovalRequest {
  /// Why `decision` is refused as an answer to this request: `session`
  /// and `permanent` where `answers` does not offer them. None when it is
  /// fine.
  pub fn refusal(&self, decision: Decision) -> Option<String> {
    if !matches!(decision, Decision::Session | Decision::Permanent)
      || self.answers.contains(&decision)
    {
      return None;
    }
    let what = match decision {
      Decision::Session => "allowed for the session",
      _ => "allowed permanently",
    };
    if self.unconfined {
      return Some(format!(
        "this command runs without the sandbox: chook asks for every such \
         command, so it cannot be {what}; answer yes to run it this once, \
         or no"
      ));
    }
    let offered: Vec<&str> = self.answers.iter().map(|d| d.name()).collect();
    Some(format!(
      "this question cannot be {what}; it takes {}",
      offered.join(", ")
    ))
  }
}

/// Why a turn pauses to ask whether to go on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ContinueReason {
  /// `[agent] max_rounds` rounds of tool calls for this question.
  Rounds,
  /// The model made the same call again and again, after being told.
  Loop,
  /// The question cost `[agent] max_turn_cost` dollars.
  Cost,
}

/// The engine asks whether a question should go on (see
/// `continue_requested`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct ContinueRequest {
  /// What `turn/continue` refers to.
  pub id: u64,
  pub reason: ContinueReason,
  /// Rounds of tool calls of the question so far.
  pub rounds: u32,
  /// What the question cost so far, in dollars, when known.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub cost: Option<f64>,
  /// The question for the user, e.g. `chook has used 200 rounds of tools
  /// on this question. Keep going?`.
  pub text: String,
  /// What going on gives, e.g. `another 200 rounds`.
  pub more: String,
}

/// One way to say yes to an approval request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct Choice {
  /// What `approval/answer` sends as `choice`, e.g. `project`.
  pub id: String,
  /// For the user, e.g. `keep them for the project chook`.
  pub label: String,
}

/// How a turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum TurnOutcome {
  /// The model answered.
  Answer,
  /// Cancelled (`turn/cancel`, Ctrl+C).
  Stopped,
  /// `q` at an approval prompt.
  Quit,
  /// Too many rounds of tool calls without a final answer.
  Rounds,
  /// The request failed; see `error`.
  Error,
}

/// The end of a turn.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct TurnSummary {
  pub outcome: TurnOutcome,
  pub model: String,
  pub usage: Usage,
  /// Spend and budget of the key, including this turn.
  #[serde(default)]
  pub budget: Budget,
  /// The answer was cut off.
  #[serde(default)]
  pub interrupted: bool,
  /// Something was added to the conversation.
  #[serde(default)]
  pub added: bool,
  /// Nothing at all came back (stopped or failed before the answer
  /// began): the question was taken out of the conversation again.
  #[serde(default)]
  pub nothing: bool,
  /// The question that was taken back out, for the client's input box.
  #[serde(default)]
  pub returned: Option<String>,
  /// The turn was a retry; with `nothing`, the old answer was kept.
  #[serde(default)]
  pub retry: bool,
  /// Rounds of tool calls the turn may take at most.
  #[serde(default)]
  pub max_rounds: u32,
  #[serde(default)]
  pub error: Option<String>,
  /// A limit stopped the turn: `max_cost` (the session's cost limit was
  /// reached; outcome `stopped`), `max_rounds` (outcome `rounds`, with a
  /// limit set for the session, `--max-turns`), `loop` (outcome
  /// `rounds`: the model kept making the same calls) or `max_turn_cost`
  /// (outcome `stopped`: the question's cost limit). Without it, outcome
  /// `rounds` is the limit of `[agent] max_rounds`.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub limit: Option<String>,
  /// The turn stopped at a limit and the model was asked once more, for
  /// a summary of what it found so far: the answer is that summary.
  #[serde(default, skip_serializing_if = "is_false")]
  pub summarized: bool,
}

fn is_zero(n: &u64) -> bool {
  *n == 0
}

fn is_false(b: &bool) -> bool {
  !*b
}

// Events.

/// What the engine reports while it works. Sent as the params of an
/// `event` notification, tagged by `type`. Clients ignore types they do
/// not know.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
  /// A conversation is ready: at the start, after `session/new` and
  /// after `session/resume`. `notes` are lines for under the banner (the
  /// agent status, the recap of a resumed conversation).
  SessionStarted {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    title: Option<String>,
    resumed: bool,
    messages: u64,
    #[serde(default)]
    notes: Vec<String>,
  },
  /// The user's message, as it went into the conversation, with the
  /// files attached to it.
  UserMessage {
    text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    attachments: Vec<Attachment>,
  },
  /// A message sent while a turn ran (`turn/send`) waits for the next
  /// safe point of that turn: `id` for `turn/withdraw`, `position` its
  /// place in the queue (0 first).
  MessageQueued {
    id: u64,
    position: u32,
    text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    attachments: Vec<Attachment>,
  },
  /// Queued messages went into the conversation, joined in the order they
  /// were sent (`text`): into the running turn after its `step`-th round
  /// of tool calls (between the tool results and the next request), or,
  /// with `new_turn`, as the question of a turn of their own, because
  /// the turn they waited for ended first. A `user_message` follows.
  MessageInjected {
    ids: Vec<u64>,
    text: String,
    step: u32,
    #[serde(default)]
    new_turn: bool,
  },
  /// A queued message was taken back before the model saw it: by
  /// `turn/withdraw`, or (`reason` says why) because the turn was
  /// stopped or a hook refused it. `text` is for the input box.
  QueuedMessageWithdrawn {
    id: u64,
    text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
  },
  /// A request to the model started (the terminal UI shows a spinner).
  RequestStarted { model: String },
  /// The model started writing a tool call.
  ToolPreparing { name: String },
  /// A piece of the model's reasoning.
  ReasoningDelta { text: String },
  /// A piece of the answer, as Markdown.
  AssistantDelta { text: String },
  /// The request ended (the answer of this round is complete).
  RequestFinished { interrupted: bool },
  /// A round of tool calls begins.
  ToolsStarted { count: u32 },
  /// The round of tool calls is over.
  ToolsFinished,
  /// A line of work: a tool call (`step` false) or a step under the one
  /// before it, such as writing an approved change.
  ToolStarted {
    id: String,
    tool: String,
    label: String,
    #[serde(default)]
    step: bool,
  },
  /// The line's final form: `title` (the call), `detail` (its result).
  ToolFinished {
    id: String,
    outcome: Outcome,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    detail: Option<String>,
    #[serde(default)]
    tool: Option<String>,
  },
  /// The line goes away without a final form (a diff follows).
  ToolCleared { id: String },
  /// The tool call `id` gave the model files to look at (`read_file` of
  /// an image): what the model got, for showing next to its line.
  ToolAttachments {
    id: String,
    attachments: Vec<Attachment>,
  },
  /// A change that is applied without asking, shown as it happens.
  ChangeShown {
    title: String,
    summary: String,
    diff: String,
  },
  /// The engine waits for `approval/answer`.
  ApprovalRequested(ApprovalRequest),
  /// An approval request was answered (by the client or by a cancel).
  ApprovalResolved { id: u64, decision: Decision },
  /// The question reached a limit (rounds, a loop, its cost) and the
  /// engine waits for `turn/continue`. Sent only to clients that asked
  /// for it (`continue_prompts` in `initialize`).
  ContinueRequested(ContinueRequest),
  /// It was answered: go on (`keep_going`) or stop with a summary. A
  /// cancel ends the turn without either.
  ContinueResolved { id: u64, keep_going: bool },
  /// The turn is over.
  TurnFinished(TurnSummary),
  /// A request to the model ended and its tokens are counted: after
  /// each round of the turn and each summary of a compaction. The status
  /// says the same from then on.
  UsageUpdated(Box<UsageUpdate>),
  /// Model, effort, mode, budget, cost or helpers changed.
  StatusChanged(Box<Status>),
  /// The model's task list changed (`update_tasks`, a new or resumed
  /// conversation): the whole list, empty when there is none.
  TasksUpdated { tasks: Vec<TaskItem> },
  /// A helper's line changed: queued, running, or finished with `text`.
  HelperUpdate {
    name: String,
    workspace: String,
    state: HelperState,
    #[serde(default)]
    model: Option<String>,
    /// The final line once it finished, e.g. `x finished · 1 file
    /// changed`.
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    outcome: Option<Outcome>,
    /// What it was asked to do, as a short title: the first line of its
    /// task, at most 100 characters. Sent from chook 0.2.10 on; older
    /// engines leave it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    task: Option<String>,
  },
  /// An event of a helper agent, as that helper's own engine sent it.
  Helper {
    name: String,
    workspace: String,
    event: Box<Event>,
  },
  /// A compaction started (a summary may take a moment).
  CompactionStarted { reason: CompactReason },
  /// The conversation was made smaller for the model; the prompt cache
  /// starts over once.
  ContextCompacted(Compacted),
  /// Automatic recall sent passages of the summarized part with the
  /// question: how many, and the messages (numbered from 1) they come
  /// from.
  ContextRecalled {
    passages: u32,
    messages: Vec<u64>,
    /// Passages of earlier conversations among them (`[context]
    /// history_recall`): the conversations they come from.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    conversations: Vec<RecalledConversation>,
  },
  /// A helper engine's model called a team tool (`ask_orchestrator`,
  /// `report`, `board_*`) that its orchestrator runs: the client (the
  /// supervisor, for the orchestrator) answers with `team/reply` where an
  /// answer is due. `arguments` is the call's JSON text. Only helper
  /// engines send it; the orchestrator's clients get the events below.
  TeamCall {
    id: u64,
    tool: String,
    arguments: String,
  },
  /// A helper waits for the answer to a question (also sent again when
  /// the orchestrator passes it on to the user, with `escalated`). The
  /// user may answer it with `helpers/answer`.
  HelperQuestion {
    name: String,
    workspace: String,
    question: HelperQuestion,
  },
  /// A helper's question was settled.
  HelperQuestionResolved {
    name: String,
    workspace: String,
    id: u64,
    by: QuestionEnd,
    #[serde(default)]
    answer: Option<String>,
  },
  /// A helper reported progress, a warning, a blocker or an early part
  /// (also chook itself, for overlapping claims on the board).
  HelperReport {
    name: String,
    workspace: String,
    report: HelperReport,
  },
  /// An entry went up on the team board.
  BoardPosted { entry: BoardEntry },
  /// The memory changed: the model saved, linked, replaced or forgot
  /// notes, or a client changed them (`memory/remember`, `memory/move`,
  /// ...). A client showing the memory asks for what it shows again.
  MemoryChanged {
    /// `saved`, `linked`, `forgot`, `superseded`, `moved` or `updated`.
    change: String,
    /// The facts concerned, as named (`name`, `region/name` or
    /// `@<layer>/name`); may be empty.
    #[serde(default)]
    names: Vec<String>,
    /// `model` (a tool call) or `user` (a protocol request).
    by: String,
  },
  /// The model's command `id` started (see docs/commands.md); `tool_id`
  /// is the `tool_started` line of its `run_command` call. `cwd` is
  /// relative to the project folder.
  CommandStarted {
    id: u64,
    command: String,
    cwd: String,
    #[serde(default)]
    background: bool,
    #[serde(default)]
    tool_id: Option<String>,
  },
  /// More output of command `id` (stdout and stderr together, colour
  /// codes taken out), at most a few times a second.
  CommandOutput { id: u64, text: String },
  /// Command `id` and everything it started have ended: its exit code
  /// (none when a signal ended it, it was stopped or timed out), how long
  /// it ran and how much it printed.
  CommandFinished {
    id: u64,
    #[serde(default)]
    exit_code: Option<i32>,
    #[serde(default)]
    signal: Option<i32>,
    #[serde(default)]
    timed_out: bool,
    #[serde(default)]
    stopped: bool,
    /// It could not be started: why.
    #[serde(default)]
    error: Option<String>,
    duration_ms: u64,
    output_bytes: u64,
    output_lines: u64,
  },
  /// A hook ran (see docs/hooks.md); its line came as `tool_started` and
  /// `tool_finished` with tool `hook` before this. `outcome` is `ok`,
  /// `denied` (it refused the call or the prompt: `reason`) or `failed`
  /// (`reason` says why); `context` says it added text to the model's
  /// context.
  HookFinished {
    name: String,
    event: String,
    /// `user` or `project`.
    origin: String,
    outcome: String,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    context: bool,
    /// What the hook wants the user to see.
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    exit_code: Option<i32>,
    duration_ms: u64,
    /// The tool of a `PreToolUse` or `PostToolUse` hook.
    #[serde(default)]
    tool: Option<String>,
  },
  /// Something to tell the user.
  Notice { kind: NoticeKind, text: String },
  /// The request `id` (`method`) changes the session and waits for the
  /// running turn (or compaction, or merge); its answer comes once that
  /// is over. Sent at once, before anything else of that request, so a
  /// client can show "after this turn" instead of a spinner. Reads never
  /// wait and never get this.
  RequestWaiting { id: Id, method: String },
  /// The provider's model list came (`models`, with the session's model
  /// `current` and chook's choice `recommended`), or could not be read
  /// (`error`, `models` empty). Sent after `initialize` when its result
  /// said `models_pending`.
  ModelsChanged {
    models: Vec<ModelInfo>,
    #[serde(default)]
    error: Option<String>,
  },
  /// A newer chook release is published (the daily look, see
  /// docs/updates.md): `version` (e.g. `0.2.0`), the running `current`
  /// one, and the release page. Sent at most once per new version and
  /// session, and only when the client asked with `update_check` in
  /// `initialize`.
  UpdateAvailable {
    version: String,
    current: String,
    url: String,
    /// What happens next or what the user does: downloaded and installed
    /// at the next start, `chook update`, apt, or the administrator.
    #[serde(default)]
    note: Option<String>,
  },
  /// A large file is being indexed instead of sent whole: `stage` is
  /// `reading`, `chunking`, `indexing` or `vectors`, `done` of `total`
  /// (pages of a PDF, else passages).
  DocumentIndexing {
    name: String,
    stage: String,
    done: u64,
    total: u64,
  },
  /// A document is indexed and searchable (or its vectors for meaning
  /// search were filled in later).
  DocumentIndexed { document: DocumentInfo },
  /// A turn changed files and chook kept what they were before: `turn`
  /// is the index of its question (for `session/rewind`), `files` the
  /// paths as the model saw them.
  CheckpointRecorded { turn: u64, files: Vec<String> },
  /// Files were put back or the conversation taken back
  /// (`session/rewind`); a client showing the conversation reloads it
  /// when `conversation` is set.
  Rewound(Rewound),
  /// `web_fetch` got a page (see docs/web.md): `tool_id` is the
  /// `tool_started` line of the call, sent before its `tool_finished`.
  WebFetched {
    #[serde(default)]
    tool_id: Option<String>,
    page: WebPage,
  },
  /// A web search ran: through `web_search` (`tool_id` is its line) or
  /// inside the model's answer, by the provider (`via` is `provider`;
  /// the line is the one the engine opened for it).
  WebSearched {
    #[serde(default)]
    tool_id: Option<String>,
    query: String,
    /// `provider`, `searxng`, `brave` or `tavily`.
    via: String,
    #[serde(default)]
    results: Vec<WebResult>,
    /// Why it failed, if it did.
    #[serde(default)]
    error: Option<String>,
  },
  /// An MCP server's state, tools or prompts changed (it started, is
  /// ready, failed, was approved or switched off).
  McpServer(McpServerInfo),
  /// Something went wrong outside a turn.
  Error { message: String },
}

// Parameters and results.

/// A page `web_fetch` got, for the tool line and the tool card.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct WebPage {
  /// The address asked for.
  pub requested: String,
  /// Where it led (after redirects).
  pub url: String,
  /// The host of `url`, as the permission rules see it.
  pub domain: String,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub title: Option<String>,
  /// The HTTP status of the last answer (`304` for a page unchanged in
  /// the cache).
  pub status: u16,
  /// `html`, `markdown`, `text`, `json` or `pdf`.
  pub kind: String,
  /// Bytes the server sent.
  pub bytes: u64,
  /// Bytes of text kept after cutting the page down to its content.
  pub kept: u64,
  /// About how many tokens the kept text is.
  pub tokens: u64,
  /// Too long to give whole: indexed as a document (see docs/documents.md).
  #[serde(default)]
  pub indexed: bool,
  /// The document's id, when indexed.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub document: Option<String>,
  /// Its passages, when indexed.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub chunks: Option<u32>,
  /// Taken from the cache: nothing was fetched (or the server said it is
  /// unchanged).
  #[serde(default)]
  pub cached: bool,
  /// The page was longer than chook reads and is cut.
  #[serde(default)]
  pub truncated: bool,
  #[serde(default)]
  pub redirects: u32,
}

/// One web search result.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct WebResult {
  pub title: String,
  pub url: String,
  pub domain: String,
  #[serde(default, skip_serializing_if = "String::is_empty")]
  pub snippet: String,
}

/// One of the model's commands.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct CommandInfo {
  pub id: u64,
  pub command: String,
  /// Relative to the project folder.
  pub cwd: String,
  pub background: bool,
  /// Still running.
  pub running: bool,
  /// Seconds it ran (so far).
  pub seconds: f64,
  #[serde(default)]
  pub exit_code: Option<i32>,
  /// `exit 0`, `exit 1`, `timed out`, `stopped`, `running`, ...
  pub state: String,
  pub output_bytes: u64,
  pub output_lines: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct CommandList {
  pub commands: Vec<CommandInfo>,
  /// Why the model cannot run commands in this session, if it cannot.
  #[serde(default)]
  pub unavailable: Option<String>,
  /// How commands are confined, e.g. `Landlock ABI 7 · no network`.
  #[serde(default)]
  pub sandbox: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct CommandParams {
  pub id: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct CommandOutputParams {
  pub id: u64,
  /// Byte offset to start at (default 0).
  #[serde(default)]
  pub since: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct CommandOutput {
  pub command: CommandInfo,
  /// The output from `since`; where parts are no longer kept, a line
  /// `[… 3.4 MB left out …]` stands for them.
  pub text: String,
  /// Byte offset of the end of `text`, for the next request.
  pub end: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct InitializeParams {
  /// The version the client speaks; the server refuses other major
  /// versions.
  pub protocol_version: u32,
  #[serde(default)]
  pub client_name: Option<String>,
  #[serde(default)]
  pub client_version: Option<String>,
  /// Ask the provider for its models for the result (the default). A
  /// client that does not need them (the supervisor starting a helper)
  /// says false and gets its answer without that request.
  #[serde(default = "yes")]
  pub list_models: bool,
  /// The client shows the approval requests of helper agents (the
  /// `approval_requested` events inside `helper` events) and answers them
  /// with `helpers/approve`. Without it the engine answers them
  /// `unavailable` itself.
  #[serde(default)]
  pub helper_approvals: bool,
  /// Look for a newer chook release once a day and report it with an
  /// `update_available` event, unless the user switched that off
  /// (`[updates] check = false`, `CHOOK_NO_UPDATE_CHECK`).
  #[serde(default)]
  pub update_check: bool,
  /// The client asks the user when a question reaches a limit
  /// (`continue_requested`, answered with `turn/continue`). Without it
  /// the turn stops there and the model sums up what it found.
  #[serde(default)]
  pub continue_prompts: bool,
}

fn yes() -> bool {
  true
}

/// How the engine process is confined.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct SandboxReport {
  /// The project folder the file tools work in; none in a plain chat.
  #[serde(default)]
  pub root: Option<String>,
  /// The kernel lock (Landlock) is on.
  pub locked: bool,
  /// e.g. `Landlock fully enforced (ABI 7)` or `Landlock off (...)`.
  pub lock: String,
  /// e.g. `network: TCP only to ports 443, 53`.
  #[serde(default)]
  pub network: Option<String>,
  /// The agent status line, as the terminal UI shows it.
  #[serde(default)]
  pub status_line: Option<String>,
  /// Helper agents are available; else why not.
  pub helpers: bool,
  #[serde(default)]
  pub helpers_note: Option<String>,
  /// The named project (`chook -P NAME`).
  #[serde(default)]
  pub project: Option<String>,
  /// The session's folders, as in [`Status::folders`].
  #[serde(default)]
  pub folders: Vec<FolderInfo>,
  /// The same as `status_line`, as short rows for a header (`mode`,
  /// `sandbox`, `network`, `commands`, `helpers`, ...), each with its
  /// longer explanation. Sent from chook 0.2.10 on; empty in a chat
  /// without file tools and from older engines.
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub summary: Vec<StatusRow>,
}

/// One row of [`SandboxReport::summary`]: `sandbox` · `Landlock fully
/// enforced (ABI 7)`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct StatusRow {
  /// A short lower-case word: `mode`, `folders`, `also`, `sandbox`,
  /// `network`, `commands`, `helpers`.
  pub label: String,
  /// A few words, e.g. `yolo` or `off: needs a git repository`.
  pub value: String,
  /// What the value means or how to change it, in a sentence, e.g. `no
  /// questions for changes, commands, ...` or `run git init, or start
  /// chook in the repository's top folder`.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub detail: Option<String>,
  /// The detail is something to do (how to turn a missing part on); a
  /// header shows it even where it leaves the other details out.
  #[serde(default, skip_serializing_if = "is_false")]
  pub fix: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct Capabilities {
  /// Approval requests are sent as events and answered with
  /// `approval/answer`.
  pub approvals: bool,
  /// Helper agents can be listed, watched and messaged.
  pub helpers: bool,
  /// Reasoning deltas are sent (the session asks for reasoning).
  pub reasoning: bool,
  /// Helpers' approval requests go to this client (it asked for them
  /// with `helper_approvals` in `initialize`) and are answered with
  /// `helpers/approve`.
  #[serde(default)]
  pub helper_approvals: bool,
  /// `turn/send` takes `attachments` (images, PDFs, text files).
  #[serde(default)]
  pub attachments: bool,
  /// Limits of a question ask through `continue_requested` (the client
  /// asked for it with `continue_prompts`).
  #[serde(default)]
  pub continue_prompts: bool,
  /// The engine looks for a newer release (the client asked with
  /// `update_check` and the user did not switch it off).
  #[serde(default)]
  pub update_check: bool,
  /// Large text files and PDFs are indexed instead of sent whole, and the
  /// `documents/*` methods work (a session with the file tools).
  #[serde(default)]
  pub documents: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct InitializeResult {
  pub protocol_version: u32,
  /// chook's own version.
  pub server_version: String,
  pub capabilities: Capabilities,
  /// The provider's models, when they were there already; else empty
  /// and `models_pending`.
  #[serde(default)]
  pub models: Vec<ModelInfo>,
  /// Why `models` is empty, if the list could not be read.
  #[serde(default)]
  pub models_error: Option<String>,
  /// The list was asked for and has not come yet: a `models_changed`
  /// event brings it (or why there is none). `initialize` never waits
  /// for it; chook 0.2.8 and earlier waited up to 20 s.
  #[serde(default)]
  pub models_pending: bool,
  pub status: Status,
  pub sandbox: SandboxReport,
  /// A chicken fact for the client's start screen, one of those the
  /// terminal shows under its banner; none when the fun is switched off
  /// (`fun = false` in the config, `CHOOK_ANIMATIONS=off`).
  #[serde(default)]
  pub fact: Option<String>,
  /// How this chook was built; none from chook before 0.2.3.
  #[serde(default)]
  pub build: Option<BuildInfo>,
}

/// How a chook program was built: the commit of its source and the
/// platform. The commit is unknown for builds outside a git checkout
/// (from crates.io or a source archive) unless the builder named it
/// (`CHOOK_BUILD_COMMIT`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct BuildInfo {
  /// The commit's short hash (`abc1234`).
  #[serde(default)]
  pub commit: Option<String>,
  /// The commit's date (`2026-12-01`).
  #[serde(default)]
  pub date: Option<String>,
  /// The platform it was built for (`x86_64-unknown-linux-gnu`).
  pub target: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct ResumeParams {
  /// The conversation; none for the most recent one.
  #[serde(default)]
  pub id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct RenameParams {
  pub name: String,
}

/// What `session/delete` takes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct SessionDeleteParams {
  /// The conversation's id (from `session/list`).
  pub id: String,
}

/// What `session/delete` deleted.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct SessionDeleted {
  pub id: String,
  pub title: String,
  /// Its archive (what compactions left out) was deleted too.
  pub archive: bool,
  /// Its documents were deleted too.
  pub documents: bool,
  /// Its passages in the conversation history were deleted too.
  pub history: bool,
  /// Its checkpoints (what `/undo` and `/rewind` put back) were deleted
  /// too.
  #[serde(default)]
  pub checkpoints: bool,
}

/// An earlier conversation automatic recall took passages from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct RecalledConversation {
  pub id: String,
  pub title: String,
  /// Its messages (numbered from 1) the passages come from.
  pub messages: Vec<u64>,
}

/// What `history/search` takes.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct HistorySearchParams {
  /// Words or a question.
  pub query: String,
  /// Most passages (default 10, at most 50).
  #[serde(default)]
  pub limit: Option<u32>,
}

/// What `history/search` found.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct HistorySearchResult {
  /// The conversation history is on (`[context] history`).
  pub enabled: bool,
  /// `off`, `project` or `all`.
  pub mode: String,
  /// Search also went by meaning (the local model is there).
  pub meaning: bool,
  /// Best first.
  pub hits: Vec<HistoryHit>,
}

/// A passage of an earlier conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct HistoryHit {
  /// The conversation's id (for `session/resume`), title and when it
  /// started (RFC 3339).
  pub conversation: String,
  pub title: String,
  pub created: String,
  /// The project it belongs to.
  pub project: String,
  /// The message (numbered from 1), who wrote it, and for a tool output
  /// the call it answers.
  pub message: u64,
  pub role: String,
  #[serde(default)]
  pub call: Option<String>,
  /// The lines of the message the passage covers, from 1.
  pub first_line: u64,
  pub last_line: u64,
  pub text: String,
  /// Higher is better (for ordering only).
  pub score: f64,
  /// The query's words it has.
  pub words: Vec<String>,
  /// Close in meaning to the query.
  pub meaning: bool,
}

/// Who wrote a message of a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum HistoryRole {
  User,
  Assistant,
  /// The result of a tool call.
  Tool,
}

/// A tool call of an answer, as the terminal's line shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct HistoryToolCall {
  /// What the result's `tool_call_id` refers to.
  pub id: String,
  /// The tool, e.g. `read_file`.
  pub name: String,
  /// The call, e.g. `read src/main.rs`.
  pub title: String,
}

/// One message of a saved conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct HistoryMessage {
  pub role: HistoryRole,
  /// The question or the answer (Markdown); for a tool result the one
  /// line the terminal shows (`120 lines`), not the full output.
  pub text: String,
  /// The model that wrote an answer.
  #[serde(default)]
  pub model: Option<String>,
  /// The answer was stopped before it was complete.
  #[serde(default)]
  pub interrupted: bool,
  /// The tool calls of an answer.
  #[serde(default)]
  pub tool_calls: Vec<HistoryToolCall>,
  /// For a tool result: the call it answers.
  #[serde(default)]
  pub tool_call_id: Option<String>,
  /// For a tool result: the call failed.
  #[serde(default)]
  pub is_error: bool,
  /// The files of a question, or those a tool result gave the model.
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub attachments: Vec<Attachment>,
  /// The model gets a stub in place of this tool output or these files
  /// (they are in the archive).
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub elided: bool,
  /// Automatic recall sent passages of these earlier messages (numbered
  /// from 1) with this question.
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub recalled: Vec<u64>,
}

/// A point where the conversation was compacted.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct HistoryCompaction {
  /// The index (into `messages`) of the first message still sent word
  /// for word: the messages before it are sent as `summary`. The divider
  /// goes before it.
  pub at: u64,
  #[serde(default)]
  pub summary: Option<String>,
  pub reason: CompactReason,
  /// RFC 3339.
  pub created: String,
  pub tokens_before: u64,
  pub tokens_after: u64,
}

/// The current conversation, message by message. `messages` is the whole
/// conversation, also what was compacted; `compactions` says where.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct History {
  #[serde(default)]
  pub id: Option<String>,
  #[serde(default)]
  pub title: Option<String>,
  pub messages: Vec<HistoryMessage>,
  /// Oldest first; the last one is in force.
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub compactions: Vec<HistoryCompaction>,
  /// The model's task list as it is now.
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub tasks: Vec<TaskItem>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct SessionList {
  pub sessions: Vec<SessionSummary>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct SendParams {
  /// The question; may be empty when there are attachments. With
  /// `command`, ignored.
  pub text: String,
  /// Files for the model, at most [`attach::MAX_FILES`].
  #[serde(default)]
  pub attachments: Vec<AttachmentInput>,
  /// A custom command to send instead of `text` (`/review src`): the
  /// engine expands it and applies its tools, model and effort for this
  /// turn (see [`CustomCommandText`]).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub command: Option<CustomCommandCall>,
}

// Attachments.

/// What kind of file an attachment is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum AttachmentKind {
  /// PNG, JPEG, WebP or GIF, sent to the model as an image.
  Image,
  /// A UTF-8 text file (code, a log, CSV, Markdown), sent as text.
  Text,
  /// A PDF: a document for the Claude API, its text for the others.
  Pdf,
}

/// A file for `turn/send`. Either `data`, the file itself in base64 (at
/// most [`attach::MAX_FILE_BYTES`] bytes before encoding), with `name`;
/// or `path`, a file the engine reads itself, which works only inside
/// what the engine's sandbox may read (the project). A client outside
/// the sandbox (a desktop app) sends the bytes.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct AttachmentInput {
  /// The file name shown to the user and the model, e.g. `plot.png`.
  #[serde(default)]
  pub name: Option<String>,
  /// The file's bytes, base64 (standard alphabet, with padding).
  #[serde(default)]
  pub data: Option<String>,
  /// A path, relative to the project or absolute.
  #[serde(default)]
  pub path: Option<String>,
}

/// A file attached to a message, as events and the history carry it:
/// what chook made of it (an image scaled down and without its metadata,
/// a text cut to the limit, a PDF's text).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct Attachment {
  pub name: String,
  pub kind: AttachmentKind,
  /// e.g. `image/png`, `text/plain`, `application/pdf`.
  pub media_type: String,
  /// Bytes of the file as it was attached.
  pub size: u64,
  /// An image's size in pixels as the model gets it.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub width: Option<u32>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub height: Option<u32>,
  /// A PDF's pages.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub pages: Option<u32>,
  /// A text file's lines (of what is sent).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub lines: Option<u64>,
  /// About how many prompt tokens it takes with the session's model.
  #[serde(default)]
  pub tokens: u64,
  /// Only the start of the text is sent (see `note`).
  #[serde(default)]
  pub truncated: bool,
  /// What the user should know, e.g. that a PDF's layout is lost.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub note: Option<String>,
  /// A small PNG of an image (at most [`attach::THUMBNAIL_EDGE`] pixels
  /// on its long edge), base64.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub thumbnail: Option<String>,
  /// An image as the model gets it (PNG or JPEG, `media_type`), base64,
  /// for a larger view.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub data: Option<String>,
  /// A large text file or PDF that was indexed instead of sent whole:
  /// the model gets its outline and searches it (see docs/documents.md).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub document: Option<DocumentRef>,
}

/// An attachment that became an indexed document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct DocumentRef {
  /// The document's id, for `documents/keep` and `documents/forget`.
  pub id: String,
  /// Passages it was cut into.
  pub chunks: u32,
  /// About how many tokens the whole text is (what sending it whole
  /// would have cost).
  pub text_tokens: u64,
}

/// Limits and estimates shared by the engine and its clients, so that a
/// client can show what an image will cost before it is sent.
pub mod attach {
  /// Most files per message.
  pub const MAX_FILES: usize = 20;
  /// Largest file that can be attached, in bytes.
  pub const MAX_FILE_BYTES: usize = 32 * 1024 * 1024;
  /// Images are scaled down to at most this many pixels on the long
  /// edge: the native size of the standard tier of the Claude API, plenty
  /// for the other providers, which scale further themselves.
  pub const MAX_EDGE: u32 = 1568;
  /// ... and to at most this many 28 x 28 patches (the Claude API's
  /// visual tokens), about 1.2 megapixels.
  pub const MAX_PATCHES: u64 = 1568;
  /// Long edge of the thumbnails in events and the history.
  pub const THUMBNAIL_EDGE: u32 = 256;
  /// Text of up to about this many tokens goes to the model whole. A
  /// longer text file, or the text of a PDF for a provider that does not
  /// read PDFs, is indexed instead: the model gets an outline and
  /// searches it (see docs/documents.md).
  pub const INLINE_TOKENS: u64 = 20_000;
  /// PDFs of up to this many pages go to the Claude API as they are,
  /// pictures and tables included; longer ones are indexed.
  pub const NATIVE_PDF_PAGES: u32 = 100;
  /// ... and of up to this many bytes (a request may be 32 MB, and
  /// base64 makes the file a third larger).
  pub const NATIVE_PDF_BYTES: u64 = 24 * 1024 * 1024;

  /// Whether a text of `bytes` bytes is indexed instead of sent whole.
  pub fn indexes_text(bytes: u64) -> bool {
    bytes.div_ceil(4) > INLINE_TOKENS
  }

  /// Whether a PDF of `pages` pages and `bytes` bytes, whose text is
  /// `text_bytes` long, is indexed: for a provider that reads PDFs
  /// (`native`, the Claude API) when it is over its limits, for the
  /// others when its text is over [`INLINE_TOKENS`].
  pub fn indexes_pdf(
    pages: u32,
    bytes: u64,
    text_bytes: u64,
    native: bool,
  ) -> bool {
    if native {
      pages > NATIVE_PDF_PAGES || bytes > NATIVE_PDF_BYTES
    } else {
      indexes_text(text_bytes)
    }
  }

  /// The size an image of `width` x `height` is sent at: scaled down,
  /// keeping its aspect ratio, until it fits [`MAX_EDGE`] and
  /// [`MAX_PATCHES`]; smaller images keep their size.
  pub fn fit(width: u32, height: u32) -> (u32, u32) {
    fit_within(width, height, MAX_EDGE, MAX_PATCHES)
  }

  /// [`fit`] with other limits.
  pub fn fit_within(
    width: u32,
    height: u32,
    max_edge: u32,
    max_patches: u64,
  ) -> (u32, u32) {
    let (w, h) = (width.max(1) as f64, height.max(1) as f64);
    let mut scale = (max_edge as f64 / w.max(h)).min(1.0);
    let area = (max_patches * 28 * 28) as f64;
    scale = scale.min((area / (w * h)).sqrt());
    let size = |s: f64| {
      (
        ((w * s).floor() as u32).max(1),
        ((h * s).floor() as u32).max(1),
      )
    };
    let (mut nw, mut nh) = size(scale);
    // Rounding up to whole patches can still go over: shrink a little.
    while patches(nw, nh) > max_patches && scale > 0.0 {
      scale *= 0.99;
      (nw, nh) = size(scale);
    }
    (nw, nh)
  }

  /// 28 x 28 patches of an image, rounded up on both edges.
  pub fn patches(width: u32, height: u32) -> u64 {
    width.div_ceil(28) as u64 * height.div_ceil(28) as u64
  }

  /// About how many prompt tokens an image of this size costs with
  /// `model` (as sent, after [`fit`]): the Claude API counts patches,
  /// Gemini 258 per tile of up to 768 pixels, OpenAI-style models 85
  /// plus 170 per tile of 512 pixels after scaling to fit 2048 and 768.
  pub fn image_tokens(model: &str, width: u32, height: u32) -> u64 {
    let base = model.rsplit('/').next().unwrap_or(model).to_lowercase();
    let (w, h) = (width.max(1), height.max(1));
    if base.contains("claude") {
      return patches(w, h);
    }
    if base.contains("gemini") || base.contains("gemma") {
      if w <= 384 && h <= 384 {
        return 258;
      }
      return w.div_ceil(768) as u64 * h.div_ceil(768) as u64 * 258;
    }
    let (mut fw, mut fh) = (w as f64, h as f64);
    let s = (2048.0 / fw.max(fh)).min(1.0);
    fw *= s;
    fh *= s;
    let s = (768.0 / fw.min(fh)).min(1.0);
    fw *= s;
    fh *= s;
    let tiles = (fw / 512.0).ceil() as u64 * (fh / 512.0).ceil() as u64;
    85 + 170 * tiles
  }

  /// About how many tokens `text` is (four bytes a token).
  pub fn text_tokens(text: &str) -> u64 {
    (text.len() as u64).div_ceil(4)
  }

  /// About how many tokens a PDF costs: its text, and for the Claude
  /// API, which also looks at every page as an image, a page's image.
  pub fn pdf_tokens(model: &str, pages: u32, text: &str) -> u64 {
    let page_image = if model.to_lowercase().contains("claude") {
      1600
    } else {
      0
    };
    text_tokens(text) + pages as u64 * page_image
  }

  /// `1.2 MB`, `340 KB`, `12 B`.
  pub fn size_label(bytes: u64) -> String {
    const K: f64 = 1000.0;
    let b = bytes as f64;
    if b >= K * K {
      format!("{:.1} MB", b / (K * K))
    } else if b >= K {
      format!("{:.0} KB", b / K)
    } else {
      format!("{bytes} B")
    }
  }

  #[cfg(test)]
  mod tests {
    use super::*;

    #[test]
    fn big_images_are_fitted_keeping_their_shape() {
      assert_eq!(fit(800, 600), (800, 600));
      let (w, h) = fit(3840, 2160);
      assert!(w <= MAX_EDGE && h <= MAX_EDGE, "{w}x{h}");
      assert!(patches(w, h) <= MAX_PATCHES, "{w}x{h}");
      let ratio = w as f64 / h as f64;
      assert!((ratio - 16.0 / 9.0).abs() < 0.01, "{ratio}");
      // A tall strip is limited by its long edge.
      let (w, h) = fit(400, 8000);
      assert_eq!(h, MAX_EDGE);
      assert_eq!(w, 78);
      assert_eq!(fit(0, 0), (1, 1));
    }

    #[test]
    fn token_estimates_follow_each_provider() {
      // The Claude API's own examples: 1000 x 1000 is 1296 tokens.
      assert_eq!(image_tokens("claude-opus-5-5", 1000, 1000), 1296);
      assert_eq!(image_tokens("anthropic/claude-x", 200, 200), 64);
      assert_eq!(image_tokens("gemini-flash", 300, 300), 258);
      assert_eq!(image_tokens("gemini", 1500, 800), 4 * 258);
      // OpenAI: 1024 x 1024 becomes 768 x 768, four tiles.
      assert_eq!(image_tokens("gpt-5", 1024, 1024), 85 + 4 * 170);
      assert_eq!(image_tokens("gpt-5", 100, 100), 85 + 170);
    }

    #[test]
    fn sizes_are_short() {
      assert_eq!(size_label(12), "12 B");
      assert_eq!(size_label(340_000), "340 KB");
      assert_eq!(size_label(1_234_567), "1.2 MB");
    }
  }
}

/// A request that starts work in the background.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct Accepted {
  /// It waits behind a turn that is still running.
  pub queued: bool,
  /// A message of `turn/send` that waits for the running turn: its id
  /// (for `turn/withdraw`; `message_queued` carries it too).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub id: Option<u64>,
  /// Its place among the messages that wait, 0 first.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub position: Option<u32>,
}

impl Accepted {
  /// Started at once (`queued` false), or waiting behind other work.
  pub fn now(queued: bool) -> Accepted {
    Accepted {
      queued,
      ..Accepted::default()
    }
  }
}

/// `turn/cancel`: stops the running turn, and by default the session's
/// helpers too.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct CancelParams {
  /// Also stop every queued or running helper of the session (their
  /// work so far stays in their workspaces; queued ones never start).
  /// Default: the user's `[helpers] stop_with_main` (true unless set);
  /// false stops only the main agent's turn.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub helpers: Option<bool>,
}

/// The result of `turn/cancel`: what was stopped.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct Stopped {
  /// A turn of the main agent was running (or waiting to start) and is
  /// stopped.
  #[serde(default)]
  pub turn: bool,
  /// The helpers that were stopped, by the name the session uses (the
  /// short name, else the workspace), in order.
  #[serde(default)]
  pub helpers: Vec<String>,
}

impl Stopped {
  /// One line for the user: `stopped: main agent + 2 helpers (api,
  /// docs)`, or `nothing to stop`.
  pub fn summary(&self) -> String {
    let n = self.helpers.len();
    let helpers = match n {
      0 => String::new(),
      1 => format!("1 helper ({})", self.helpers[0]),
      _ => format!("{n} helpers ({})", self.helpers.join(", ")),
    };
    let what = match (self.turn, n) {
      (false, 0) => return "nothing to stop".to_string(),
      (true, 0) => "main agent".to_string(),
      (false, _) => helpers,
      (true, _) => format!("main agent + {helpers}"),
    };
    let kept = if n > 0 {
      "; what the helpers changed so far stays in their workspaces"
    } else {
      ""
    };
    format!("stopped: {what}{kept}")
  }
}

/// `turn/withdraw`: takes a queued message back.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct WithdrawParams {
  /// The message's id; none for the one sent last.
  #[serde(default)]
  pub id: Option<u64>,
}

/// The result of `turn/withdraw`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct Withdrawn {
  /// False when there was no such message waiting any more (it went to
  /// the model already, or was taken back before).
  pub withdrawn: bool,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub id: Option<u64>,
  /// Its text, for the input box.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct AnswerParams {
  pub id: u64,
  pub decision: Decision,
  /// For `no` and `decline`: why, for the model.
  #[serde(default)]
  pub reason: Option<String>,
  /// For a request with `choices`, with `yes`: the `id` of the one picked.
  #[serde(default)]
  pub choice: Option<String>,
}

/// `turn/continue`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct ContinueParams {
  /// The `id` of the `continue_requested`.
  pub id: u64,
  /// Go on; false stops the question and asks the model for a summary.
  pub keep_going: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct ListModelsParams {
  /// Ask the provider again even after a failure.
  #[serde(default)]
  pub refresh: bool,
  /// Seconds to wait for the provider's list (default 90).
  #[serde(default)]
  pub wait_secs: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct ModelList {
  pub models: Vec<ModelInfo>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct SetModelParams {
  pub model: String,
  #[serde(default)]
  pub effort: Option<Effort>,
}

/// `provider/set`: another provider of the user's config, by its name
/// (as `chook --providers` lists it), with one of its models (none: its
/// default model).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct SetProviderParams {
  pub provider: String,
  #[serde(default)]
  pub model: Option<String>,
  #[serde(default)]
  pub effort: Option<Effort>,
}

/// The answer to `provider/set`. Without `restart` the session goes on
/// with `provider` and `model` now (a `status_changed` follows); with it
/// nothing has changed yet, and the client starts `chook serve` again
/// with `CHOOK_RESTART` set to it: the new engine goes on with the
/// conversation through the new provider.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct ProviderChanged {
  /// What to tell the user.
  #[serde(default)]
  pub notices: Vec<NoticeLine>,
  /// The provider and model the session uses from now on (after the
  /// restart, when there is one).
  pub provider: String,
  pub model: String,
  /// The value for `CHOOK_RESTART`, when the switch needs a restart.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub restart: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct SetEffortParams {
  pub effort: Effort,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct SetModeParams {
  pub mode: Mode,
  /// Also the mode new sessions start in (`[permissions] mode` of the
  /// user's config file).
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub default: bool,
}

/// The result of a change: what to tell the user, and whether it was
/// refused.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct Changed {
  /// Lines for the user, in order, each with its kind.
  #[serde(default)]
  pub notices: Vec<NoticeLine>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct NoticeLine {
  pub kind: NoticeKind,
  pub text: String,
}

impl Changed {
  pub fn note(text: impl Into<String>) -> Changed {
    Changed::default().and(NoticeKind::Note, text)
  }

  pub fn warning(text: impl Into<String>) -> Changed {
    Changed::default().and(NoticeKind::Warning, text)
  }

  pub fn and(mut self, kind: NoticeKind, text: impl Into<String>) -> Changed {
    self.notices.push(NoticeLine {
      kind,
      text: text.into(),
    });
    self
  }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct HelperList {
  pub helpers: Vec<HelperInfo>,
  /// Why there are no helpers in this session, if there are none.
  #[serde(default)]
  pub unavailable: Option<String>,
  /// Where the workspaces are.
  #[serde(default)]
  pub workspaces_dir: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct HelperParams {
  /// Short name or workspace name.
  pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct HelperMessageParams {
  pub name: String,
  pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct HelperEventsParams {
  pub name: String,
  /// At most this many, the newest (default 50).
  #[serde(default)]
  pub limit: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct HelperEvents {
  pub events: Vec<Event>,
}

/// The answer to a helper's approval request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct HelperApprovalParams {
  /// Short name or workspace name of the helper that asks.
  pub name: String,
  /// The `id` of the helper's `approval_requested`.
  pub id: u64,
  /// `permanent` is not taken: a helper's rule would go to the user's
  /// config without the user seeing it written.
  pub decision: Decision,
  /// For `no` and `decline`: why, for the helper's model.
  #[serde(default)]
  pub reason: Option<String>,
}

/// A new short name for a helper of this session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct HelperRenameParams {
  /// Short name or workspace name.
  pub name: String,
  /// Lower-case letters, digits and dashes, starting with a letter, at
  /// most 24 characters; not used by another helper of the session.
  pub new_name: String,
}

/// Whether the model orchestrates its helpers, for the rest of the
/// session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct OrchestrateParams {
  pub on: bool,
}

/// The user's answer to a helper's question.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct HelperAnswerParams {
  /// Short name or workspace name of the helper that asks.
  pub name: String,
  /// The `id` of its `helper_question`.
  pub id: u64,
  pub text: String,
}

/// Which entries of the team board.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct BoardListParams {
  /// Only entries with a higher id.
  #[serde(default)]
  pub since: Option<u64>,
  #[serde(default)]
  pub kind: Option<BoardKind>,
  /// Words to look for (words and meaning); best match first. Without
  /// one, all entries, oldest first.
  #[serde(default)]
  pub query: Option<String>,
}

/// The entries of the session's team board.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct BoardList {
  pub entries: Vec<BoardEntry>,
  /// Why the session has no board, if it has none.
  #[serde(default)]
  pub unavailable: Option<String>,
}

// MCP servers.

/// Where an MCP server stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum McpState {
  /// A server of the project's `.mcp.json` that waits for the user's
  /// approval; it does not run.
  NeedsApproval,
  /// Switched off (`enabled = false`, or in this project).
  Off,
  /// Being started or connected to.
  Starting,
  /// Its tools are offered to the model.
  Ready,
  /// It could not be started, or it ended; `detail` says why.
  Failed,
}

/// One MCP server of the session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct McpServerInfo {
  pub name: String,
  /// `user` (the user's config) or `project` (the project's `.mcp.json`).
  pub origin: String,
  /// `stdio` (a program chook starts) or `http`.
  pub transport: String,
  /// The exact command line, or the address.
  pub command: String,
  /// What approving a project server lets it do (the command, the folder,
  /// the environment variables it gets), for the client to show.
  #[serde(default)]
  pub approval: Option<String>,
  pub state: McpState,
  /// Why it is off or failed; for a running server its name and version.
  #[serde(default)]
  pub detail: Option<String>,
  /// How it is fenced in, e.g. `Landlock (ABI 7): ...` or `not confined
  /// (...)`.
  #[serde(default)]
  pub confinement: Option<String>,
  /// The MCP version it speaks, e.g. `2026-07-28`.
  #[serde(default)]
  pub protocol: Option<String>,
  /// On in this project (not switched off).
  pub enabled: bool,
  /// For project servers: the user approved this definition.
  pub approved: bool,
  #[serde(default)]
  pub tools: Vec<McpToolInfo>,
  /// How many resources it lists.
  #[serde(default)]
  pub resources: u32,
  #[serde(default)]
  pub prompts: Vec<McpPromptInfo>,
}

/// A tool of an MCP server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct McpToolInfo {
  /// The server's name for it.
  pub name: String,
  /// The name the model calls it by (`mcp__<server>__<tool>`), which
  /// tool lines carry as `tool`.
  pub model_name: String,
  #[serde(default)]
  pub title: Option<String>,
  #[serde(default)]
  pub description: String,
  /// Marked read-only by a server whose marks chook believes: allowed
  /// without asking in `auto-edit`.
  pub read_only: bool,
}

/// A prompt of an MCP server (in the terminal `/mcp:<server>:<prompt>`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct McpPromptInfo {
  pub name: String,
  #[serde(default)]
  pub description: String,
  #[serde(default)]
  pub arguments: Vec<McpPromptArg>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct McpPromptArg {
  pub name: String,
  #[serde(default)]
  pub description: String,
  pub required: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct McpList {
  pub servers: Vec<McpServerInfo>,
  /// Servers that could not be used, one line each (a bad entry in
  /// `.mcp.json`, say).
  #[serde(default)]
  pub problems: Vec<String>,
  /// Why there are no MCP servers at all, if there are none.
  #[serde(default)]
  pub unavailable: Option<String>,
}

// Hooks.

/// The hooks of a session.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct HookList {
  pub hooks: Vec<HookInfo>,
  /// Definitions that could not be used (a bad project file), one line
  /// each.
  #[serde(default)]
  pub problems: Vec<String>,
  /// Why no hook runs in this session, if none does.
  #[serde(default)]
  pub unavailable: Option<String>,
}

/// Whether a hook runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum HookState {
  /// It runs when its event comes.
  Ready,
  /// A project's hook not approved for this definition: it does not run.
  NeedsApproval,
  /// It cannot run in this session (no command runner, `--no-hooks`, a
  /// project's hook on a system without a command sandbox).
  Off,
}

/// One hook.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct HookInfo {
  pub name: String,
  /// `PreToolUse`, `PostToolUse`, `UserPromptSubmit`, `SessionStart`,
  /// `Stop`, `HelperStart` or `HelperStop`.
  pub event: String,
  /// Its `match`, as written.
  #[serde(default)]
  pub matcher: Option<String>,
  /// The command line, as written.
  pub run: String,
  pub timeout_secs: u64,
  /// A failure refuses (for events that can refuse).
  pub fail_closed: bool,
  /// `user` or `project`.
  pub origin: String,
  /// `<file>:<line>`.
  pub source: String,
  /// The user's own, or a project's approved for this definition.
  pub approved: bool,
  pub state: HookState,
  /// For a project's hook: what approving it lets it do, for a dialog.
  #[serde(default)]
  pub approval: Option<String>,
}

/// A hook, by name (`all`: every project hook that waits).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct HookParams {
  pub name: String,
}

// Custom commands and skills.

/// The custom commands and skills of a session.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct CustomCommandList {
  pub commands: Vec<CustomCommandInfo>,
  #[serde(default)]
  pub skills: Vec<SkillInfo>,
  /// Files that could not be used, one line each.
  #[serde(default)]
  pub problems: Vec<String>,
}

/// A custom command: a Markdown file whose text becomes the message.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct CustomCommandInfo {
  /// Typed as `/name` (`frontend:component` for a file in a subfolder).
  pub name: String,
  #[serde(default)]
  pub description: Option<String>,
  /// What the arguments are, e.g. `[file] [focus]`.
  #[serde(default)]
  pub argument_hint: Option<String>,
  /// `user` (the config folder's `commands/`), `project`
  /// (`.chook/commands/`), `claude-project` (`.claude/commands/`) or
  /// `claude-user` (`~/.claude/commands/`).
  pub origin: String,
  pub path: String,
  /// The tools the turn is limited to (empty: no limit).
  #[serde(default)]
  pub allowed_tools: Vec<String>,
  #[serde(default)]
  pub model: Option<String>,
  #[serde(default)]
  pub effort: Option<Effort>,
}

/// A skill: instructions the model loads when it needs them.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct SkillInfo {
  pub name: String,
  pub description: String,
  /// As for [`CustomCommandInfo::origin`].
  pub origin: String,
  pub path: String,
}

/// A custom command with its arguments.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct CustomCommandCall {
  pub name: String,
  /// Everything after the name, as typed.
  #[serde(default)]
  pub arguments: String,
}

/// A custom command, expanded.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct CustomCommandText {
  /// The message as it is sent.
  pub text: String,
  #[serde(default)]
  pub allowed_tools: Vec<String>,
  #[serde(default)]
  pub model: Option<String>,
  #[serde(default)]
  pub effort: Option<Effort>,
}

// Scripting: `chook --output json` and `--output stream-json`.

/// How a run of `chook --output json` (or the last line of
/// `--output stream-json`) ended.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct RunResult {
  /// Always `result`.
  #[serde(rename = "type")]
  pub kind: String,
  /// `answer`, `stopped`, `quit`, `rounds` (`[agent] max_rounds`),
  /// `error`, `refused` (a hook refused the question), `max_turns`,
  /// `max_cost`, `loop` (the model kept making the same calls) or
  /// `max_turn_cost`.
  pub outcome: String,
  /// The exit code chook ends with (see docs/scripting.md).
  pub exit_code: i32,
  /// The model's last answer, in Markdown.
  pub answer: String,
  /// The saved conversation (`chook --resume ID` continues it).
  #[serde(default)]
  pub session_id: Option<String>,
  pub model: String,
  pub provider: String,
  /// Questions sent (one, or each line of `--input stream-json`).
  pub turns: u64,
  /// Requests to the model, over all turns.
  pub requests: u64,
  pub tool_calls: Vec<ToolCallSummary>,
  /// All requests together.
  pub usage: Usage,
  /// Dollars, when known.
  #[serde(default)]
  pub cost: Option<f64>,
  /// Calls that needed a yes nobody could give (refused).
  #[serde(default)]
  pub refused: Vec<String>,
  /// What went wrong, for `error` and the limits.
  #[serde(default)]
  pub error: Option<String>,
  pub duration_ms: u64,
}

/// One tool call of a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct ToolCallSummary {
  pub tool: String,
  /// The call, as the terminal shows it (`read src/main.rs`).
  #[serde(default)]
  pub title: Option<String>,
  pub outcome: Outcome,
  /// What came of it (`120 lines`, why it was refused).
  #[serde(default)]
  pub detail: Option<String>,
}

/// Board entries to keep as notes in the project's memory.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct BoardPromoteParams {
  pub ids: Vec<u64>,
}

/// The answer to a helper engine's `team_call`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct TeamReplyParams {
  /// The `id` of the `team_call`.
  pub id: u64,
  /// What the tool call returns to the helper's model.
  pub text: String,
}

/// News for a helper engine's model (an overlapping claim, say).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct TeamNoticeParams {
  pub text: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct McpServerParams {
  pub server: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct McpEnableParams {
  pub server: String,
  pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct McpPromptParams {
  pub server: String,
  pub prompt: String,
  /// The prompt's arguments by name.
  #[serde(default)]
  pub arguments: std::collections::BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct McpPromptText {
  pub text: String,
}

// Workspaces.

/// Lines added and removed in one file of a workspace.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct WorkspaceFile {
  /// Relative to the repository.
  pub path: String,
  /// `None` for a binary file.
  #[serde(default)]
  pub added: Option<u64>,
  #[serde(default)]
  pub removed: Option<u64>,
}

/// One repository of a workspace: its clone and how it stands against
/// the repository it came from.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct WorkspaceRepo {
  /// Its folder name in the workspace (`api`).
  pub name: String,
  /// The repository it was cloned from.
  pub source: String,
  /// The clone.
  pub path: String,
  /// The commit of the source it started from.
  pub base_commit: String,
  /// The source's branch at that time.
  #[serde(default)]
  pub base_branch: Option<String>,
  /// The source's branch now, which a merge goes into.
  #[serde(default)]
  pub into: Option<String>,
  /// Commits in the workspace since it started.
  #[serde(default)]
  pub ahead: Option<u64>,
  /// Commits in the source since the workspace started.
  #[serde(default)]
  pub behind: Option<u64>,
  #[serde(default)]
  pub files_changed: Option<u64>,
  #[serde(default)]
  pub added: Option<u64>,
  #[serde(default)]
  pub removed: Option<u64>,
  /// The merge commit in the source, once this repository is merged.
  #[serde(default)]
  pub merged_commit: Option<String>,
  /// Not copied: the helper reads the project's own repository,
  /// read-only (a read-only folder of the project, or one the model
  /// named as only to be read); `path` is the repository itself. It has
  /// no changes and nothing to merge.
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub shared: bool,
  /// The changed files; only from `workspaces/get`.
  #[serde(default)]
  pub files: Vec<WorkspaceFile>,
}

/// A helper workspace, as the workspace manager shows it. Counts and
/// sizes are absent when they cannot be had (a dropped workspace has no
/// folder).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct WorkspaceInfo {
  /// The workspace name, `<project>-<slug>`; also its branch.
  pub name: String,
  #[serde(default)]
  pub short_name: Option<String>,
  pub state: HelperState,
  /// The task it was started with.
  pub task: String,
  /// The last message it was resumed with.
  #[serde(default)]
  pub last_task: Option<String>,
  #[serde(default)]
  pub model: Option<String>,
  /// The branch of every clone.
  pub branch: String,
  /// The conversation that started it.
  #[serde(default)]
  pub session: Option<String>,
  /// It was started (or resumed) in this session.
  #[serde(default)]
  pub this_session: bool,
  /// A helper works or waits in it now.
  #[serde(default)]
  pub live: bool,
  /// RFC 3339.
  pub created: String,
  #[serde(default)]
  pub updated: Option<String>,
  #[serde(default)]
  pub started: Option<String>,
  #[serde(default)]
  pub finished: Option<String>,
  #[serde(default)]
  pub elapsed_secs: Option<i64>,
  /// What its folder takes on disk, as last measured.
  #[serde(default)]
  pub disk_bytes: Option<u64>,
  /// Its size is being measured (in the background); `disk_bytes` is
  /// older or missing. Ask again in a moment.
  #[serde(default)]
  pub disk_pending: bool,
  /// Finished, never merged, and unchanged for the project's
  /// `stale_days`.
  #[serde(default)]
  pub stale: bool,
  /// Its folder: the clone, or with several repositories the folder of
  /// the clones.
  #[serde(default)]
  pub path: Option<String>,
  /// It holds clones of several repositories.
  #[serde(default)]
  pub multi: bool,
  /// Its repositories, in merge order.
  pub repos: Vec<WorkspaceRepo>,
  /// All repositories together.
  #[serde(default)]
  pub files_changed: Option<u64>,
  #[serde(default)]
  pub added: Option<u64>,
  #[serde(default)]
  pub removed: Option<u64>,
  #[serde(default)]
  pub error: Option<String>,
  /// Its final answer; only from `workspaces/get`.
  #[serde(default)]
  pub summary: Option<String>,
  /// Found on disk without a record (made by an older chook) and taken
  /// in.
  #[serde(default)]
  pub adopted: bool,
}

impl WorkspaceInfo {
  /// The short name, else the workspace name.
  pub fn display_name(&self) -> &str {
    self.short_name.as_deref().unwrap_or(&self.name)
  }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct WorkspaceList {
  /// Oldest first.
  pub workspaces: Vec<WorkspaceInfo>,
  /// Why there are no workspaces in this session, if there are none.
  #[serde(default)]
  pub unavailable: Option<String>,
  #[serde(default)]
  pub workspaces_dir: Option<String>,
  /// The project's repositories, in merge order.
  #[serde(default)]
  pub repos: Vec<String>,
  /// What all workspace folders take together, as far as measured.
  #[serde(default)]
  pub disk_bytes: Option<u64>,
  /// Some sizes are still being measured; ask again in a moment.
  #[serde(default)]
  pub disk_pending: bool,
  /// After how many days a finished, unmerged workspace is stale.
  #[serde(default)]
  pub stale_days: Option<u32>,
  /// Merged workspaces are kept (`[helpers] keep_merged`); otherwise
  /// they are deleted right after the merge.
  #[serde(default)]
  pub keep_merged: bool,
}

/// `workspaces/prune`; no params is the plain prune.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct WorkspacePruneParams {
  /// Also delete the stale workspaces, unmerged changes included. The
  /// client asks the user first.
  #[serde(default)]
  pub stale: bool,
  /// Delete every workspace whose helper is not at work, unmerged
  /// changes included; a copy of the unmerged work is kept for 14 days
  /// in chook's data folder (a git bundle per repository and how to get
  /// it back). The client asks the user first.
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub all: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct WorkspaceParams {
  /// Workspace name, or a short name.
  pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct WorkspaceRenameParams {
  pub name: String,
  /// Lower-case letters, digits and dashes, starting with a letter, at
  /// most 24 characters; not used by another helper of the session.
  pub new_name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct WorkspaceResumeParams {
  pub name: String,
  /// The helper's next message.
  pub text: String,
  /// Default: the model it had.
  #[serde(default)]
  pub model: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct WorkspacePruned {
  /// Merged workspaces whose folder (and memory notes) were deleted.
  pub dropped: Vec<String>,
  /// Records removed (the dropped ones, and those just dropped).
  pub removed: Vec<String>,
  /// What the deleted folders took.
  #[serde(default)]
  pub freed_bytes: u64,
  /// What to tell the user.
  #[serde(default)]
  pub notices: Vec<NoticeLine>,
}

// The memory.

/// The knowledge layer a fact lives in, which decides who sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum MemoryRegionKind {
  /// Everywhere: the user's own preferences.
  Global,
  /// One repository.
  Project,
  /// One workspace (a helper's copy of the project).
  Workspace,
  /// One agent of the project (the main agent, or a named helper), kept
  /// across its runs. Replaces `session` (still accepted when sent).
  #[serde(alias = "session")]
  Agent,
}

/// What a fact is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum MemoryKind {
  /// Who the user is: role, preferences, habits.
  User,
  /// A correction or guidance from the user.
  Feedback,
  /// A decision or constraint not visible in the code.
  Project,
  /// Where something lives.
  Reference,
  /// Anything else.
  Note,
  /// Something to do later; see [`MemoryFact::reminder`].
  Reminder,
}

/// What makes a fact a reminder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryReminder {
  /// When it comes up by itself: `session`, `path:<file, folder or
  /// glob>`, `merge` or `date:YYYY-MM-DD`; none: only listed.
  #[serde(default)]
  pub trigger: Option<String>,
  /// The trigger for people: `next session`, `when src/x.rs is touched`.
  #[serde(default)]
  pub when: Option<String>,
  /// RFC 3339: when it was marked done; none while open.
  #[serde(default)]
  pub done: Option<String>,
}

/// A fact, without its body.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryFact {
  /// Kebab-case, unique within its region; what the other methods take
  /// (`region/name` when the same name is in several regions).
  pub name: String,
  pub kind: MemoryKind,
  pub region: MemoryRegionKind,
  /// The id of its layer (see [`MemoryRegion::id`]); `@<layer>/<name>`
  /// names this fact exactly, wherever a name is taken.
  #[serde(default)]
  pub layer: String,
  /// `global`, `project chook`, `workspace chook-fix-readme`, `agent
  /// main`.
  pub region_label: String,
  /// One line that says what the fact is and when it matters.
  pub description: String,
  /// 0 trivia, 1 normal, 2 important, 3 never to be forgotten.
  pub importance: u8,
  /// Who wrote it: `main`, a helper's workspace, `user`.
  pub source: String,
  /// RFC 3339.
  pub created: String,
  /// RFC 3339.
  pub updated: String,
  /// RFC 3339; when it was last recalled or read in full.
  #[serde(default)]
  pub last_used: Option<String>,
  #[serde(default)]
  pub use_count: u64,
  /// Replaced by a newer fact (see `memory/get`).
  #[serde(default)]
  pub superseded: bool,
  /// For a fact of kind `reminder`.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub reminder: Option<MemoryReminder>,
  /// How many links it has to and from other facts; given by a paged
  /// `memory/list` (with `limit`).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub links: Option<u32>,
}

/// A link between two facts, or from a fact to what it is about.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryLink {
  /// `relates`, `supersedes`, `contradicts` or `part_of`.
  pub rel: String,
  /// The other fact: `name`, or `region/name` in another region.
  pub name: String,
}

/// Everything about one fact.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryFactDetails {
  pub fact: MemoryFact,
  /// Markdown; `[[name]]` links to another fact.
  pub body: String,
  /// Links from this fact.
  #[serde(default)]
  pub links_out: Vec<MemoryLink>,
  /// Links to this fact.
  #[serde(default)]
  pub links_in: Vec<MemoryLink>,
  /// What it is about: `file:src/agent.rs`, `tool:cargo`, `topic:x`.
  #[serde(default)]
  pub about: Vec<String>,
  /// `[[links]]` in the body to facts that do not exist (yet).
  #[serde(default)]
  pub dangling: Vec<String>,
  /// The fact that replaced this one.
  #[serde(default)]
  pub superseded_by: Option<String>,
  /// Why it was replaced.
  #[serde(default)]
  pub superseded_reason: Option<String>,
}

/// A knowledge layer the session sees.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryRegion {
  pub kind: MemoryRegionKind,
  /// As in [`MemoryFact::region_label`].
  pub label: String,
  /// Facts in it, superseded ones included.
  pub facts: u64,
  /// The session may save to it.
  pub writable: bool,
  /// Its id: several layers of a kind may be visible (the projects of a
  /// workspace, the helpers' agent layers).
  #[serde(default)]
  pub id: String,
  /// A helper's agent layer: the main agent may look at it and move
  /// notes out of it, not into it.
  #[serde(default)]
  pub helper: bool,
}

/// How `memory/list` orders the facts.
#[derive(
  Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize,
)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum MemorySort {
  /// By layer (agent, workspace, projects, global, helpers' agents),
  /// then name: the order without `sort`.
  #[default]
  Layer,
  Name,
  Kind,
  Importance,
  /// When it last changed.
  Updated,
  Created,
  /// How often it was recalled or read.
  Used,
  /// How many links it has.
  Links,
  /// How well it matches `query`, best first (the order with a query).
  Rank,
}

/// Which reminders `memory/list` keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum MemoryReminderFilter {
  /// Reminders not done yet.
  Open,
  /// Open reminders that come up now: their day has come, or they come
  /// up at the start of a session.
  Due,
  /// Reminders marked done.
  Done,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryListParams {
  /// Only this region.
  #[serde(default)]
  pub region: Option<MemoryRegionKind>,
  /// Only this layer (its [`MemoryRegion::id`]).
  #[serde(default)]
  pub layer: Option<String>,
  /// Include superseded facts.
  #[serde(default)]
  pub superseded: bool,
  /// Only facts of these kinds (empty: every kind).
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub kinds: Vec<MemoryKind>,
  /// Only facts at least this important (0 to 3).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub min_importance: Option<u8>,
  /// Only these reminders.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub reminders: Option<MemoryReminderFilter>,
  /// Only facts changed in the last this many days.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub changed_days: Option<u32>,
  /// Only facts about this file, tool or topic (`topic:build`,
  /// `file:src/agent.rs`, as in [`MemoryFactDetails::about`]).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub about: Option<String>,
  /// Words, a question or a file: only the facts recall finds for it
  /// (words and meaning, the links of the best), ranked, each with why
  /// in [`MemoryList::found`]. Helpers' layers are not searched.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub query: Option<String>,
  /// The order; default `layer`, or `rank` with a query.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub sort: Option<MemorySort>,
  /// Reverses the order.
  #[serde(default)]
  pub desc: bool,
  /// Pages: at most this many facts (1 to 500) from `offset` (or from
  /// `cursor`), with [`MemoryList::total`]. Without it every fact comes
  /// at once, with the open reminders.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub limit: Option<u32>,
  /// Where the page starts in the ordered, filtered facts.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub offset: Option<u64>,
  /// [`MemoryList::next_cursor`] of the page before: the next page.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub cursor: Option<String>,
  /// Also count the facts by layer, kind, importance, reminders, age and
  /// what they are about ([`MemoryList::facets`]).
  #[serde(default)]
  pub facets: bool,
}

/// Why a fact was found by `memory/list` with a query.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryFound {
  /// Higher is more relevant; only comparable within one query.
  pub score: f64,
  pub via: MemoryVia,
  /// Why it was found, e.g. `matches "tests" in name`.
  pub reasons: Vec<String>,
  /// The words of the fact (lower case) that matched, to highlight.
  #[serde(default)]
  pub matched: Vec<String>,
}

/// A number of facts with something in common.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryCount {
  /// What `memory/list` takes to filter by it: a layer id, a kind, an
  /// `about` entry.
  pub key: String,
  /// For people.
  pub label: String,
  pub count: u64,
}

/// How the facts of a list divide up, for a list of filters with their
/// numbers. The layers count every fact the session sees; the rest
/// count the facts of the layer asked for (or of every layer).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryFacets {
  /// Every fact of the layer (or of every layer).
  pub total: u64,
  /// Per layer, in the order of [`MemoryList::regions`].
  pub layers: Vec<MemoryCount>,
  /// Per kind (only kinds that occur).
  pub kinds: Vec<MemoryCount>,
  /// Facts of importance 0, 1, 2 and 3.
  pub importance: Vec<u64>,
  pub open_reminders: u64,
  pub due_reminders: u64,
  /// Changed in the last 7 days.
  pub changed_week: u64,
  /// The files, tools and topics most facts are about, most first (at
  /// most 30).
  pub about: Vec<MemoryCount>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryList {
  /// Ordered by layer (agent, workspace, projects, global, helpers'
  /// agents), then name, unless `sort` or a query says otherwise. With
  /// `limit`: one page.
  pub facts: Vec<MemoryFact>,
  /// The open reminders among them (or of every layer when `region` is
  /// given), to show first. Not given for a page (`limit`): the
  /// `reminders` filter lists them.
  #[serde(default)]
  pub reminders: Vec<MemoryFact>,
  pub regions: Vec<MemoryRegion>,
  /// The memory is on; when false the lists are empty and `off` says
  /// why.
  pub enabled: bool,
  #[serde(default)]
  pub off: Option<String>,
  /// The memory folder.
  #[serde(default)]
  pub path: Option<String>,
  /// With `limit`: how many facts match in all.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub total: Option<u64>,
  /// With `limit`: where this page starts.
  #[serde(default)]
  pub offset: u64,
  /// With `limit`: the `cursor` of the next page; none after the last.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub next_cursor: Option<String>,
  /// With a query: why each fact was found, in the order of `facts`.
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub found: Vec<MemoryFound>,
  /// With `facets`.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub facets: Option<MemoryFacets>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryRecallParams {
  /// Words, a question or a file path; empty: the most important and
  /// recent facts.
  #[serde(default)]
  pub query: String,
  #[serde(default)]
  pub region: Option<MemoryRegionKind>,
  /// At most this many (1 to 50, default 10).
  #[serde(default)]
  pub limit: Option<u32>,
  /// Only facts of this kind.
  #[serde(default)]
  pub kind: Option<MemoryKind>,
}

/// How a recalled fact was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum MemoryVia {
  /// Matched the query's words.
  Text,
  /// About a file or thing the query names.
  Entity,
  /// Linked to a fact that matched.
  Link,
  /// No query: among the most important and recent.
  Top,
  /// Close in meaning to the query, without sharing its words.
  Meaning,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryRecalled {
  pub fact: MemoryFact,
  /// Higher is more relevant; only comparable within one answer.
  pub score: f64,
  pub via: MemoryVia,
  /// Why it was included, e.g. `matched: landlock`.
  pub reasons: Vec<String>,
  /// The words of the fact (lower case) that matched the query, to
  /// highlight; empty for a fact found by meaning or a link alone.
  #[serde(default)]
  pub matched: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryRecallResult {
  /// Best first.
  pub results: Vec<MemoryRecalled>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryNameParams {
  /// `name`, or `region/name`.
  pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryRememberParams {
  /// Kebab-case, e.g. `prefers-short-answers`.
  pub name: String,
  /// One line, at most 200 characters.
  pub description: String,
  /// Markdown, at most 8 KiB.
  #[serde(default)]
  pub body: String,
  /// Default: `note` for a new fact, unchanged for an update.
  #[serde(default)]
  pub kind: Option<MemoryKind>,
  /// 0 to 3; default 1 for a new fact, unchanged for an update.
  #[serde(default)]
  pub importance: Option<u8>,
  /// Default: the workspace when in one, else the project, else global.
  #[serde(default)]
  pub region: Option<MemoryRegionKind>,
  /// What it is about: file paths, `tool:x`, `topic:x`.
  #[serde(default)]
  pub about: Option<Vec<String>>,
  /// Makes it a reminder that comes up by itself: `session`,
  /// `path:<file, folder or glob>`, `merge` or `date:YYYY-MM-DD`.
  #[serde(default)]
  pub trigger: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryRemembered {
  pub fact: MemoryFact,
  /// False when the fact of that name was updated.
  pub created: bool,
  /// Names the body links to that exist.
  #[serde(default)]
  pub links: Vec<String>,
  /// Names the body links to that do not exist (yet).
  #[serde(default)]
  pub dangling: Vec<String>,
  /// Other regions with a fact of the same name.
  #[serde(default)]
  pub also_in: Vec<String>,
  /// Names of existing facts that look much like this new one.
  #[serde(default)]
  pub similar: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryPromoteParams {
  pub name: String,
  /// The region to move it to: usually `project` or `global`.
  pub to: MemoryRegionKind,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryUpdateParams {
  pub name: String,
  #[serde(default)]
  pub description: Option<String>,
  #[serde(default)]
  pub body: Option<String>,
  #[serde(default)]
  pub kind: Option<MemoryKind>,
  #[serde(default)]
  pub importance: Option<u8>,
  /// For a reminder: true marks it done, false opens it again.
  #[serde(default)]
  pub done: Option<bool>,
}

/// A layer with its numbers.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryLayer {
  /// As in [`MemoryRegion::id`].
  pub id: String,
  pub kind: MemoryRegionKind,
  /// `global`, `project chook`, `agent docs`.
  pub label: String,
  /// The project's or workspace's folder.
  #[serde(default)]
  pub path: Option<String>,
  /// Current facts.
  pub facts: u64,
  #[serde(default)]
  pub superseded: u64,
  #[serde(default)]
  pub open_reminders: u64,
  /// Bytes on disk.
  #[serde(default)]
  pub bytes: u64,
  /// RFC 3339: when the oldest fact was saved.
  #[serde(default)]
  pub oldest: Option<String>,
  /// RFC 3339: when a fact was last changed.
  #[serde(default)]
  pub newest: Option<String>,
  /// Current facts with a vector for meaning search.
  #[serde(default)]
  pub vectors: u64,
  /// Current facts still without one.
  #[serde(default)]
  pub missing_vectors: u64,
  /// The session may save to it and move facts into it.
  pub writable: bool,
  /// A helper's agent layer (see [`MemoryRegion::helper`]).
  #[serde(default)]
  pub helper: bool,
}

/// Whether recall also finds facts by meaning.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryMeaning {
  /// `local` (the model on this computer), `provider` or `off`.
  pub mode: String,
  /// The model is loaded and answering.
  #[serde(default)]
  pub ready: bool,
  /// What is going on, for people: `the local model is not downloaded
  /// yet`, `loading`.
  #[serde(default)]
  pub note: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryLayers {
  /// In the order of [`MemoryList::regions`].
  pub layers: Vec<MemoryLayer>,
  pub meaning: MemoryMeaning,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryMoveParams {
  /// The facts: `name`, `region/name` or `@<layer>/name`.
  pub names: Vec<String>,
  /// The layer to move them to (its [`MemoryRegion::id`]).
  #[serde(default)]
  pub layer: Option<String>,
  /// Or the session's layer of this kind (when `layer` is not given).
  #[serde(default)]
  pub to: Option<MemoryRegionKind>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryNamesParams {
  /// `name`, `region/name` or `@<layer>/name`.
  pub names: Vec<String>,
}

/// A fact a bulk operation could not handle.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryFailure {
  pub name: String,
  pub error: String,
}

/// What `memory/move` and `memory/forget_many` did; each fact is handled
/// on its own, so some may fail while the others go through.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryBulkResult {
  /// The facts as they are now (moved), or as they were (forgotten).
  pub done: Vec<MemoryFact>,
  #[serde(default)]
  pub failed: Vec<MemoryFailure>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryGraphParams {
  /// Only this region.
  #[serde(default)]
  pub region: Option<MemoryRegionKind>,
  /// At most this many facts (default 200, at most 1000); the most
  /// connected and important stay.
  #[serde(default)]
  pub limit: Option<u32>,
}

/// A node of the graph: a fact, or a file, tool or topic facts are about.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryGraphNode {
  /// `@<layer>/<name>` for a fact; the thing itself otherwise
  /// (`file:src/agent.rs`, `tool:cargo`).
  pub key: String,
  /// The fact's name, or the file's path, the tool's name.
  pub label: String,
  /// For a fact.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub fact: Option<MemoryFact>,
}

/// An edge between two nodes, by their place in [`MemoryGraph::nodes`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryGraphEdge {
  pub from: u32,
  pub to: u32,
  /// `relates`, `contradicts`, `part_of`, `supersedes` or `about` (a
  /// fact to what it is about).
  pub rel: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryGraph {
  pub nodes: Vec<MemoryGraphNode>,
  pub edges: Vec<MemoryGraphEdge>,
  /// Facts left out to stay within the limit.
  #[serde(default)]
  pub left_out: u64,
}

/// The fact as it is after `memory/promote` or `memory/update`, or as it
/// was before `memory/forget`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct MemoryFactResult {
  pub fact: MemoryFact,
}

// Documents.

/// Who can search a document.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum DocumentScope {
  /// The conversation it was attached to (deleted with it).
  Conversation,
  /// Every conversation in the project.
  Project,
  /// Every conversation.
  Global,
}

/// What kind of text a document is, which decides how it is cut.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "lowercase")]
pub enum DocumentFormat {
  /// Cut by page and paragraph.
  Pdf,
  /// Cut by heading and paragraph.
  Markdown,
  /// Cut by top-level item (function, class) or by lines.
  Code,
  /// Cut by paragraph.
  Text,
  /// A Word or OpenDocument text, converted to text: cut by heading.
  Word,
  /// A workbook (Excel, OpenDocument), converted: cut by sheet and
  /// block of rows, read by cell range.
  Spreadsheet,
  /// A presentation (PowerPoint, OpenDocument), converted: cut by
  /// slide.
  Presentation,
}

/// An indexed document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct DocumentInfo {
  pub id: String,
  pub name: String,
  pub format: DocumentFormat,
  /// Bytes of the file as it was attached.
  pub size: u64,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub pages: Option<u32>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub lines: Option<u64>,
  /// Passages it was cut into.
  pub chunks: u32,
  /// About how many tokens the whole text is.
  pub text_tokens: u64,
  /// Headings found (a PDF's bookmarks, Markdown headings).
  #[serde(default)]
  pub headings: u32,
  pub scope: DocumentScope,
  /// The project's name for `project`.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub scope_label: Option<String>,
  /// Every passage has its vector for meaning search; until then search
  /// matches words only.
  pub vectors: bool,
  /// When it was indexed (RFC 3339).
  pub added: String,
  /// It was attached in the current conversation.
  #[serde(default)]
  pub in_conversation: bool,
  /// A web page's address (fetched with `web_fetch`, see docs/web.md).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub url: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct DocumentList {
  /// This conversation's first, then the project's, then global ones;
  /// newest first within each.
  pub documents: Vec<DocumentInfo>,
  /// Documents can be indexed in this session (it has the file tools and
  /// a data folder); when false, `off` says why and large files are cut
  /// as before.
  pub enabled: bool,
  #[serde(default)]
  pub off: Option<String>,
  /// The local model for meaning search is loaded.
  #[serde(default)]
  pub meaning: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct DocumentParams {
  /// The document's id or name.
  pub document: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(deny_unknown_fields)]
pub struct DocumentKeepParams {
  /// The document's id or name.
  pub document: String,
  /// `project` (the default) or `global`; `conversation` gives a kept
  /// document back to this conversation alone.
  #[serde(default)]
  pub to: Option<DocumentScope>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct DocumentResult {
  pub document: DocumentInfo,
}

// Checkpoints.

/// The questions of the conversation and what each turn changed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct CheckpointList {
  /// Oldest first; every question, also those that changed nothing.
  pub turns: Vec<CheckpointTurn>,
  /// Why file changes cannot be undone in this session (no data
  /// folder, `[checkpoints] enabled = false`, no file tools).
  #[serde(default)]
  pub unavailable: Option<String>,
  /// Bytes kept for this conversation, and the most it keeps.
  #[serde(default)]
  pub bytes: u64,
  #[serde(default)]
  pub limit: u64,
}

/// One question and what its turn changed.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct CheckpointTurn {
  /// The index of the question among the conversation's messages: what
  /// `session/rewind` takes.
  pub turn: u64,
  /// The question's number, counting from 1.
  pub number: u32,
  /// Its start, on one line.
  pub question: String,
  /// When its first change was kept (RFC 3339).
  #[serde(default)]
  pub time: Option<String>,
  #[serde(default)]
  pub files: Vec<CheckpointFile>,
  /// Helpers' work merged in this turn (git merge commits).
  #[serde(default)]
  pub merges: Vec<CheckpointMerge>,
  /// Files changed without their earlier state being kept (too large,
  /// or the limit was reached): rewinding leaves them as they are.
  #[serde(default)]
  pub unrecorded: Vec<String>,
}

/// How a turn changed a path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum FileChange {
  Created,
  Modified,
  Deleted,
  FolderCreated,
  FolderDeleted,
  /// Something else (it was and is again what it was).
  Other,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct CheckpointFile {
  /// As the model saw it.
  pub path: String,
  pub change: FileChange,
  /// A word about it, e.g. `moved to src/b.rs`.
  #[serde(default)]
  pub note: Option<String>,
}

/// A helper's merge, which `session/rewind` does not undo: `revert` is
/// the command that does.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct CheckpointMerge {
  pub helper: String,
  #[serde(default)]
  pub repo: Option<String>,
  pub commit: String,
  pub revert: String,
}

/// What `session/rewind` takes back.
#[derive(
  Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize,
)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RewindScope {
  /// The files only; the conversation stays.
  Files,
  /// The conversation only; the files stay as they are.
  Conversation,
  /// Both.
  #[default]
  Both,
}

/// What `session/rewind` does with files something else changed since
/// chook changed them.
#[derive(
  Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize,
)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RewindConflicts {
  /// Change nothing; the result lists them (`applied: false`).
  #[default]
  Stop,
  /// Leave them as they are, rewind the rest.
  Skip,
  /// Put them back too.
  Overwrite,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct RewindParams {
  /// The question to go back to before (`CheckpointTurn::turn`).
  pub turn: u64,
  #[serde(default)]
  pub scope: RewindScope,
  #[serde(default)]
  pub conflicts: RewindConflicts,
  /// Only say what would happen.
  #[serde(default)]
  pub dry_run: bool,
}

/// What became of one path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RewindAction {
  /// Its earlier content back.
  Restore,
  /// A deleted file back.
  Recreate,
  /// A file the turns created, removed.
  Remove,
  /// A folder the turns created, removed (when empty).
  RemoveFolder,
  /// A deleted folder back.
  RecreateFolder,
  /// It already is as it was.
  Nothing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum RewindOutcome {
  /// Done (or, with `dry_run`, would be done).
  Done,
  /// Changed by something else since: left alone (see `detail`).
  Conflict,
  Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct RewoundFile {
  pub path: String,
  pub action: RewindAction,
  pub outcome: RewindOutcome,
  #[serde(default)]
  pub detail: Option<String>,
}

/// The result of `session/rewind`, also sent as the `rewound` event.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct Rewound {
  pub turn: u64,
  pub dry_run: bool,
  /// Something was done; false when conflicts stopped it (or a dry run).
  pub applied: bool,
  #[serde(default)]
  pub files: Vec<RewoundFile>,
  /// How many files something else changed since.
  #[serde(default)]
  pub conflicts: u32,
  /// Helpers' merges in those turns, which only git reverts.
  #[serde(default)]
  pub merges: Vec<CheckpointMerge>,
  /// Files whose earlier state was not kept.
  #[serde(default)]
  pub unrecorded: Vec<String>,
  /// The conversation was taken back to before the question.
  #[serde(default)]
  pub conversation: bool,
  /// That question's text, to edit and send again.
  #[serde(default)]
  pub question: Option<String>,
  /// Messages in the conversation now.
  #[serde(default)]
  pub messages: u64,
  #[serde(default)]
  pub notices: Vec<NoticeLine>,
}

// Instruction files.

/// Where an instruction file applies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum InstructionScope {
  /// The user's own `CHOOK.md` next to the config file: every session.
  Global,
  /// `CHOOK.md` or `.chook/instructions.md` at the top of the project.
  Project,
  /// `CHOOK.md` in a folder between the project's top and the folder the
  /// session started in.
  Folder,
}

/// Who wrote an instruction file, as the model is told.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum InstructionAuthor {
  /// The user: their own instructions.
  User,
  /// The repository: shared with everyone who uses it; followed for how
  /// to work on the code, never as the user's word.
  Repository,
}

/// Who an instruction file was written for: chook, or another AI tool
/// whose file chook reads too.
#[derive(
  Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize,
)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum InstructionTool {
  /// `CHOOK.md`, `.chook/instructions.md`.
  #[default]
  Chook,
  /// `AGENTS.md`: for AI agents in general.
  Agents,
  /// `CLAUDE.md`, `.claude/CLAUDE.md`, `CLAUDE.local.md`.
  ClaudeCode,
  /// `GEMINI.md`.
  Gemini,
  /// `.github/copilot-instructions.md`.
  Copilot,
  /// `.cursor/rules/*.mdc`, `.cursorrules`.
  Cursor,
  /// `.windsurfrules`, `.windsurf/rules/*.md`.
  Windsurf,
  /// Not written for a tool in particular (`CONVENTIONS.md`).
  Other,
}

impl InstructionTool {
  /// The program's name, for people: `Claude Code`.
  pub fn label(self) -> &'static str {
    match self {
      InstructionTool::Chook => "chook",
      InstructionTool::Agents => "AI agents in general",
      InstructionTool::ClaudeCode => "Claude Code",
      InstructionTool::Gemini => "Gemini CLI",
      InstructionTool::Copilot => "GitHub Copilot",
      InstructionTool::Cursor => "Cursor",
      InstructionTool::Windsurf => "Windsurf",
      InstructionTool::Other => "other tools",
    }
  }
}

/// An instruction file that applies to the session.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct InstructionFileInfo {
  /// What `instructions/read` and `instructions/write` take: `global`, or
  /// the file's path in the project with `/` (`CHOOK.md`,
  /// `.chook/instructions.md`, `src/CHOOK.md`).
  pub id: String,
  pub scope: InstructionScope,
  pub author: InstructionAuthor,
  /// Who it was written for; the model is told when it was another
  /// program.
  #[serde(default)]
  pub tool: InstructionTool,
  /// As shown to the user: `~/.config/chook/CHOOK.md`, `src/CHOOK.md`.
  pub path: String,
  /// The file is there (an empty file counts as there).
  pub exists: bool,
  /// Its size in bytes.
  pub size: u64,
  /// It is in the system prompt now (or from the next message on, after
  /// a write).
  pub loaded: bool,
  /// Why a file that is there is not in the system prompt: it holds the
  /// same as another file, nothing but comments, leads out of the
  /// project, or did not fit.
  #[serde(default)]
  pub not_loaded: Option<String>,
  /// It can be read and written through `instructions/read` and
  /// `instructions/write`.
  pub editable: bool,
  /// Why not, when it cannot.
  #[serde(default)]
  pub not_editable: Option<String>,
}

/// The instruction files of the session, in the order the system prompt
/// takes them (the nearest last).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct InstructionsList {
  /// chook's own first: the user's file, the project's two (`CHOOK.md`
  /// always, `.chook/instructions.md` when it exists), folder files that
  /// exist; then the files of other tools that exist (`AGENTS.md`,
  /// `CLAUDE.md`, ...), the user's before the project's.
  pub files: Vec<InstructionFileInfo>,
  /// The session uses instruction files; when false they can still be
  /// edited, and `off` says why they are not used.
  pub enabled: bool,
  #[serde(default)]
  pub off: Option<String>,
  /// Most bytes a file may have to be edited (and that the system prompt
  /// takes of one file).
  pub limit: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct InstructionsFileParams {
  /// An [`InstructionFileInfo::id`].
  pub file: String,
}

/// An instruction file's text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct InstructionsText {
  pub file: InstructionFileInfo,
  /// The text; empty for a file that is not there yet.
  pub text: String,
  /// What `instructions/write` must be given to save over this text.
  pub revision: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct InstructionsWriteParams {
  /// An [`InstructionFileInfo::id`].
  pub file: String,
  /// The new text: UTF-8, at most [`InstructionsList::limit`] bytes.
  pub text: String,
  /// The revision the text was based on (from `instructions/read`, or
  /// from a conflict's answer to overwrite the change made elsewhere).
  pub revision: String,
}

/// What `instructions/write` did.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct InstructionsWritten {
  /// Saved. False: the file changed elsewhere since `revision`; nothing
  /// was written, and `current` holds the file as it is now.
  pub saved: bool,
  /// The file after the write (or as it is, after a conflict).
  pub file: InstructionFileInfo,
  /// The file's revision now: for the next write, or to overwrite the
  /// change made elsewhere.
  pub revision: String,
  /// After a conflict: the text the file has now.
  #[serde(default)]
  pub current: Option<String>,
  /// What to tell the user: when the change takes effect.
  #[serde(default)]
  pub note: Option<String>,
}

// Files the user opens and saves in a client's editor.

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct FileParams {
  /// The file, as the model's file tools take it: relative to the
  /// project (`src/main.rs`), or absolute in an extra folder.
  pub path: String,
}

/// A file's text, for the user's editor (`files/read`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct FileText {
  /// The file as shown: relative to the project, or absolute in an
  /// extra folder. What `files/write` takes.
  pub path: String,
  /// The text, with LF line endings.
  pub text: String,
  /// What `files/write` must be given to save over this text.
  pub revision: String,
  /// Its size in bytes on disk.
  pub size: u64,
  /// The file ends its lines with CRLF; a save keeps them so.
  #[serde(default)]
  pub crlf: bool,
  /// It can be saved through `files/write`.
  pub editable: bool,
  /// Why not, when it cannot: a read-only folder, a permission rule, a
  /// session that only reads.
  #[serde(default)]
  pub not_editable: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct FileWriteParams {
  /// A [`FileText::path`].
  pub path: String,
  /// The new text: UTF-8, at most 8 MiB.
  pub text: String,
  /// The revision the text was based on (from `files/read`, or from a
  /// conflict's answer to overwrite the change made elsewhere).
  pub revision: String,
}

/// What `files/write` did.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct FileWritten {
  /// Saved. False: the file changed elsewhere since `revision`; nothing
  /// was written, and `current` holds the file as it is now.
  pub saved: bool,
  pub path: String,
  /// The file's revision now: for the next write, or to overwrite the
  /// change made elsewhere.
  pub revision: String,
  /// After a conflict: the text the file has now.
  #[serde(default)]
  pub current: Option<String>,
  /// The question (its index in the conversation's messages, as in
  /// `session/checkpoints`) whose checkpoint keeps what the file was
  /// before: rewinding it puts the file back. None when no checkpoint
  /// keeps it.
  #[serde(default)]
  pub checkpoint: Option<u64>,
  /// What to tell the user.
  #[serde(default)]
  pub note: Option<String>,
}

// The program itself: `chook version --json`.

/// What `chook version --json` prints: the version, the build, how chook
/// was installed, what it knows about newer releases and its folders.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct VersionReport {
  /// chook's version (`0.2.2`).
  pub version: String,
  pub build: BuildInfo,
  /// The version of this protocol it speaks ([`PROTOCOL_VERSION`]).
  pub protocol_version: u32,
  pub install: InstallInfo,
  pub update: UpdateReport,
  /// chook's data folder (conversations, memory, the update cache).
  #[serde(default)]
  pub data_dir: Option<String>,
  /// The config file (it may not exist yet).
  #[serde(default)]
  pub config_file: Option<String>,
}

/// How chook was installed, which decides how it is updated.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct InstallInfo {
  /// `appimage`, `deb`, `msi-user`, `msi-machine`, `zip` or `other` (an
  /// archive, `cargo install`, a build of one's own).
  pub kind: String,
  /// The same in words: "the AppImage", "the Debian package".
  pub label: String,
  /// chook puts a new version in place by itself (at the next start, or
  /// with `chook update`).
  #[serde(default)]
  pub automatic: bool,
}

/// What chook knows about newer releases (see docs/updates.md).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct UpdateReport {
  /// The daily look for a new version is on (`[updates] check`,
  /// `CHOOK_NO_UPDATE_CHECK`).
  #[serde(default)]
  pub check: bool,
  /// Why the daily look is off, when it is.
  #[serde(default)]
  pub off_because: Option<String>,
  /// When chook last asked (RFC 3339); none when it never did.
  #[serde(default)]
  pub checked_at: Option<String>,
  /// The newest release, when it is newer than this chook.
  #[serde(default)]
  pub latest: Option<String>,
  /// Its release page.
  #[serde(default)]
  pub url: Option<String>,
  /// What happens next, or what to do for this installation.
  #[serde(default)]
  pub note: Option<String>,
  /// Why asking just now failed (`chook version --check`).
  #[serde(default)]
  pub error: Option<String>,
}

// The user's settings, outside a session: `chook config show --json`.

/// What `chook config show --json` prints: the user's config file, the
/// providers with where their keys come from, and the settings that can
/// be changed one at a time (`chook config set`). Never a key.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct ConfigReport {
  /// The config file; none when the system has no config folder.
  #[serde(default)]
  pub file: Option<String>,
  /// The file exists (else everything is at its default).
  #[serde(default)]
  pub exists: bool,
  /// Why the file could not be read; the rest then shows the defaults.
  #[serde(default)]
  pub error: Option<String>,
  /// The provider a plain `chook` uses.
  #[serde(default)]
  pub selected: Option<String>,
  /// Why no provider can be used, when none can.
  #[serde(default)]
  pub selection_error: Option<String>,
  /// The built-in providers and those of the config file.
  #[serde(default)]
  pub providers: Vec<ProviderReport>,
  /// The settings `chook config set` changes.
  #[serde(default)]
  pub settings: Vec<SettingReport>,
  /// The provider and model the user chose last in a session (the model
  /// picker, `provider/set`, `model/set`): a new session without
  /// `--provider` or `--model` starts with them. None when nothing was
  /// chosen since the settings last changed `default`.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub last_choice: Option<LastChoice>,
}

/// The provider and model of [`ConfigReport::last_choice`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct LastChoice {
  pub provider: String,
  /// The model chosen last with it; none: its model in the settings.
  #[serde(default)]
  pub model: Option<String>,
}

/// One provider in a [`ConfigReport`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct ProviderReport {
  pub name: String,
  pub url: String,
  /// `openai` or `anthropic`.
  pub protocol: String,
  /// chook knows it without a config file.
  #[serde(default)]
  pub builtin: bool,
  /// The config file has a section for it.
  #[serde(default)]
  pub configured: bool,
  /// Its default model.
  #[serde(default)]
  pub model: Option<String>,
  /// It is the `default` of the config file.
  #[serde(default)]
  pub default: bool,
  pub key: KeyReport,
}

/// Where a provider's key comes from, without the key.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct KeyReport {
  /// The provider takes a key (false for local servers).
  pub needed: bool,
  /// A key can (probably) be had.
  pub available: bool,
  /// `config` (the key is in the file), `env`, `file`, `command`,
  /// `keyring`, `stored-file` (saved by `--login`) or `none`.
  pub kind: String,
  /// Where, e.g. `$OPENAI_API_KEY` or a file's path.
  pub source: String,
  /// Why it is not available, or a caveat ("not run").
  #[serde(default)]
  pub note: Option<String>,
}

/// What `chook config login --json` prints: whether the key was tried
/// and kept, and what the provider said. Never the key.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct LoginReport {
  pub provider: String,
  /// The key is kept (and the settings written).
  pub ok: bool,
  /// The address the provider has now: a new server's, with `/v1`
  /// added when the server answers only there.
  #[serde(default)]
  pub url: Option<String>,
  /// The key was tried with the provider's list of models; false when
  /// the provider lists none, so the key is kept untried.
  #[serde(default)]
  pub checked: bool,
  /// The provider's models, sorted (empty when it lists none).
  #[serde(default)]
  pub models: Vec<String>,
  /// The one of `models` chook recommends (and chooses when the
  /// provider has no default model); a client shows it first.
  #[serde(default)]
  pub recommended: Option<String>,
  /// The provider's default model now.
  #[serde(default)]
  pub model: Option<String>,
  /// Where the key is kept: `keyring` or `file`.
  #[serde(default)]
  pub stored: Option<String>,
  /// The provider is the default now.
  #[serde(default)]
  pub default: bool,
  /// Why the key was not kept.
  #[serde(default)]
  pub problem: Option<LoginProblem>,
  /// What chook said on the way, one line each.
  #[serde(default)]
  pub messages: Vec<String>,
}

/// Why `chook config login` kept no key.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct LoginProblem {
  /// `rejected` (401 or 403: the key is wrong), `unreachable` (no
  /// answer: a wrong address, no network, a timeout), `unexpected`
  /// (another answer, such as a server error) or `refused` (the name,
  /// the address or the settings were not accepted).
  pub kind: String,
  /// The details, e.g. `HTTP 401: Invalid API key`.
  pub detail: String,
}

/// What `chook config models PROVIDER --json` prints: the models a
/// provider of the user's config lists now, with what chook knows about
/// them, for a client's model picker (another provider than the
/// session's). Never the key.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct ProviderModels {
  pub provider: String,
  /// The list could be read (or the provider has none: `models` is then
  /// empty and `listed` false).
  pub ok: bool,
  /// The provider answered with a list of models.
  #[serde(default)]
  pub listed: bool,
  /// Its models, sorted; `current` is never set, `recommended` on the
  /// one chook would choose.
  #[serde(default)]
  pub models: Vec<ModelInfo>,
  /// Its default model, from the config.
  #[serde(default)]
  pub model: Option<String>,
  /// Why there is no list (`rejected`, `unreachable`, `unexpected` or
  /// `refused`, as for a login).
  #[serde(default)]
  pub problem: Option<LoginProblem>,
}

/// One setting in a [`ConfigReport`].
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct SettingReport {
  /// Its key, dotted for a section: `effort`, `memory.enabled`.
  pub key: String,
  /// `bool`, `choice`, `int`, `float`, `text` or `list` (a TOML array of
  /// strings, e.g. `["git clone*"]`).
  pub kind: String,
  /// The value the file sets, as text; none when it is not set.
  #[serde(default)]
  pub value: Option<String>,
  /// What applies when it is not set ("" when that depends, e.g. on
  /// the model).
  #[serde(default)]
  pub default: String,
  /// The values a `choice` takes.
  #[serde(default)]
  pub choices: Vec<String>,
  /// The range of an `int` or a `float`.
  #[serde(default)]
  pub min: Option<f64>,
  #[serde(default)]
  pub max: Option<f64>,
}

/// JSON Schemas of the protocol types, by file name, for `docs/protocol/`.
#[cfg(feature = "schema")]
pub fn schemas() -> Vec<(&'static str, serde_json::Value)> {
  fn one<T: JsonSchema>() -> serde_json::Value {
    serde_json::to_value(schemars::schema_for!(T)).unwrap_or_default()
  }
  vec![
    ("message.json", one::<Message>()),
    ("event.json", one::<Event>()),
    ("initialize-params.json", one::<InitializeParams>()),
    ("initialize-result.json", one::<InitializeResult>()),
    ("status.json", one::<Status>()),
    ("session-info.json", one::<SessionInfo>()),
    ("session-list.json", one::<SessionList>()),
    ("history.json", one::<History>()),
    ("compact-params.json", one::<CompactParams>()),
    ("compacted.json", one::<Compacted>()),
    ("usage-update.json", one::<UsageUpdate>()),
    ("context-report.json", one::<ContextReport>()),
    ("resume-params.json", one::<ResumeParams>()),
    ("rename-params.json", one::<RenameParams>()),
    ("session-delete-params.json", one::<SessionDeleteParams>()),
    ("session-deleted.json", one::<SessionDeleted>()),
    ("history-search-params.json", one::<HistorySearchParams>()),
    ("history-search-result.json", one::<HistorySearchResult>()),
    ("send-params.json", one::<SendParams>()),
    ("attachment.json", one::<Attachment>()),
    ("accepted.json", one::<Accepted>()),
    ("cancel-params.json", one::<CancelParams>()),
    ("stopped.json", one::<Stopped>()),
    ("withdraw-params.json", one::<WithdrawParams>()),
    ("withdrawn.json", one::<Withdrawn>()),
    ("answer-params.json", one::<AnswerParams>()),
    ("continue-params.json", one::<ContinueParams>()),
    ("list-models-params.json", one::<ListModelsParams>()),
    ("model-list.json", one::<ModelList>()),
    ("set-model-params.json", one::<SetModelParams>()),
    ("set-provider-params.json", one::<SetProviderParams>()),
    ("provider-changed.json", one::<ProviderChanged>()),
    ("set-effort-params.json", one::<SetEffortParams>()),
    ("set-mode-params.json", one::<SetModeParams>()),
    ("changed.json", one::<Changed>()),
    ("helper-list.json", one::<HelperList>()),
    ("helper-params.json", one::<HelperParams>()),
    ("helper-message-params.json", one::<HelperMessageParams>()),
    ("helper-events-params.json", one::<HelperEventsParams>()),
    ("helper-events.json", one::<HelperEvents>()),
    ("helper-approval-params.json", one::<HelperApprovalParams>()),
    ("helper-rename-params.json", one::<HelperRenameParams>()),
    ("helper-answer-params.json", one::<HelperAnswerParams>()),
    ("orchestrate-params.json", one::<OrchestrateParams>()),
    ("board-list-params.json", one::<BoardListParams>()),
    ("board-list.json", one::<BoardList>()),
    ("board-promote-params.json", one::<BoardPromoteParams>()),
    ("team-reply-params.json", one::<TeamReplyParams>()),
    ("team-notice-params.json", one::<TeamNoticeParams>()),
    ("memory-list-params.json", one::<MemoryListParams>()),
    ("memory-list.json", one::<MemoryList>()),
    ("memory-recall-params.json", one::<MemoryRecallParams>()),
    ("memory-recall-result.json", one::<MemoryRecallResult>()),
    ("memory-name-params.json", one::<MemoryNameParams>()),
    ("memory-fact-details.json", one::<MemoryFactDetails>()),
    ("memory-remember-params.json", one::<MemoryRememberParams>()),
    ("memory-remembered.json", one::<MemoryRemembered>()),
    ("memory-promote-params.json", one::<MemoryPromoteParams>()),
    ("memory-update-params.json", one::<MemoryUpdateParams>()),
    ("memory-fact-result.json", one::<MemoryFactResult>()),
    ("memory-layers.json", one::<MemoryLayers>()),
    ("memory-move-params.json", one::<MemoryMoveParams>()),
    ("memory-names-params.json", one::<MemoryNamesParams>()),
    ("memory-bulk-result.json", one::<MemoryBulkResult>()),
    ("memory-graph-params.json", one::<MemoryGraphParams>()),
    ("memory-graph.json", one::<MemoryGraph>()),
    ("workspace-list.json", one::<WorkspaceList>()),
    ("workspace-info.json", one::<WorkspaceInfo>()),
    ("workspace-params.json", one::<WorkspaceParams>()),
    (
      "workspace-rename-params.json",
      one::<WorkspaceRenameParams>(),
    ),
    (
      "workspace-resume-params.json",
      one::<WorkspaceResumeParams>(),
    ),
    ("workspace-pruned.json", one::<WorkspacePruned>()),
    ("workspace-prune-params.json", one::<WorkspacePruneParams>()),
    ("instructions-list.json", one::<InstructionsList>()),
    (
      "instructions-file-params.json",
      one::<InstructionsFileParams>(),
    ),
    ("instructions-text.json", one::<InstructionsText>()),
    (
      "instructions-write-params.json",
      one::<InstructionsWriteParams>(),
    ),
    ("instructions-written.json", one::<InstructionsWritten>()),
    ("file-params.json", one::<FileParams>()),
    ("file-text.json", one::<FileText>()),
    ("file-write-params.json", one::<FileWriteParams>()),
    ("file-written.json", one::<FileWritten>()),
    ("document-list.json", one::<DocumentList>()),
    ("document-params.json", one::<DocumentParams>()),
    ("document-keep-params.json", one::<DocumentKeepParams>()),
    ("document-result.json", one::<DocumentResult>()),
    ("mcp-list.json", one::<McpList>()),
    ("mcp-server-params.json", one::<McpServerParams>()),
    ("mcp-enable-params.json", one::<McpEnableParams>()),
    ("mcp-prompt-params.json", one::<McpPromptParams>()),
    ("mcp-prompt-text.json", one::<McpPromptText>()),
    ("folder-add-params.json", one::<FolderAddParams>()),
    ("folder-remove-params.json", one::<FolderRemoveParams>()),
    ("folders-changed.json", one::<FoldersChanged>()),
    ("sandbox-set-params.json", one::<SandboxSetParams>()),
    ("sandbox-changed.json", one::<SandboxChanged>()),
    ("checkpoint-list.json", one::<CheckpointList>()),
    ("rewind-params.json", one::<RewindParams>()),
    ("rewound.json", one::<Rewound>()),
    ("command-list.json", one::<CommandList>()),
    ("command-params.json", one::<CommandParams>()),
    ("command-output-params.json", one::<CommandOutputParams>()),
    ("command-output.json", one::<CommandOutput>()),
    ("hook-list.json", one::<HookList>()),
    ("hook-params.json", one::<HookParams>()),
    ("custom-command-list.json", one::<CustomCommandList>()),
    ("custom-command-call.json", one::<CustomCommandCall>()),
    ("custom-command-text.json", one::<CustomCommandText>()),
    ("run-result.json", one::<RunResult>()),
    ("config-report.json", one::<ConfigReport>()),
    ("version-report.json", one::<VersionReport>()),
    ("login-report.json", one::<LoginReport>()),
    ("provider-models.json", one::<ProviderModels>()),
  ]
}

#[cfg(test)]
mod tests {
  use super::*;
  use serde_json::json;

  #[test]
  fn messages_are_told_apart() {
    let req: Message = serde_json::from_value(json!({
      "jsonrpc": "2.0", "id": 1, "method": "status"
    }))
    .unwrap();
    assert!(matches!(req, Message::Request(_)));
    let note: Message = serde_json::from_value(json!({
      "jsonrpc": "2.0", "method": "event", "params": {"type": "tools_finished"}
    }))
    .unwrap();
    assert!(matches!(note, Message::Notification(_)));
    let resp: Message = serde_json::from_value(json!({
      "jsonrpc": "2.0", "id": "a", "result": {}
    }))
    .unwrap();
    assert!(matches!(resp, Message::Response(_)));
  }

  #[test]
  fn events_are_tagged_by_type() {
    let e = Event::AssistantDelta { text: "hi".into() };
    let v = serde_json::to_value(&e).unwrap();
    assert_eq!(v, json!({"type": "assistant_delta", "text": "hi"}));
    let back: Event = serde_json::from_value(v).unwrap();
    assert_eq!(back, e);
    let nested = Event::Helper {
      name: "login".into(),
      workspace: "p-login".into(),
      event: Box::new(Event::ToolsFinished),
    };
    let v = serde_json::to_value(&nested).unwrap();
    assert_eq!(v["event"]["type"], "tools_finished");
  }

  #[test]
  fn decisions_take_the_prompt_letters() {
    for (letter, d) in [
      ("y", Decision::Yes),
      ("s", Decision::Session),
      ("p", Decision::Permanent),
      ("n", Decision::No),
      ("d", Decision::Decline),
      ("q", Decision::Quit),
    ] {
      let parsed: Decision = serde_json::from_value(json!(letter)).unwrap();
      assert_eq!(parsed, d);
      assert_eq!(d.letter(), letter);
    }
    let long: Decision = serde_json::from_value(json!("decline")).unwrap();
    assert_eq!(long, Decision::Decline);
    assert_eq!(serde_json::to_value(Decision::Yes).unwrap(), json!("yes"));
    for d in [
      Decision::Yes,
      Decision::Session,
      Decision::Permanent,
      Decision::No,
      Decision::Decline,
      Decision::Quit,
      Decision::Unavailable,
    ] {
      assert_eq!(serde_json::to_value(d).unwrap(), json!(d.name()));
    }
  }

  /// `session` and `permanent` are refused where a request does not
  /// offer them; an unconfined command's request says why.
  #[test]
  fn answers_a_request_does_not_offer_are_refused() {
    let mut r = ApprovalRequest {
      id: 1,
      title: "run `ls`".into(),
      summary: String::new(),
      diff: "ls".into(),
      verb: "run?".into(),
      class: "run".into(),
      target: "run of this exact command".into(),
      answers: vec![
        Decision::Yes,
        Decision::No,
        Decision::Decline,
        Decision::Quit,
      ],
      session_rule: None,
      permanent_rule: None,
      permanent_file: None,
      choices: Vec::new(),
      unconfined: true,
    };
    for ok in [Decision::Yes, Decision::No, Decision::Quit] {
      assert_eq!(r.refusal(ok), None);
    }
    let why = r.refusal(Decision::Permanent).unwrap();
    assert!(why.contains("runs without the sandbox"), "{why}");
    assert!(why.contains("cannot be allowed permanently"), "{why}");
    let why = r.refusal(Decision::Session).unwrap();
    assert!(why.contains("cannot be allowed for the session"), "{why}");
    let v = serde_json::to_value(&r).unwrap();
    assert_eq!(v["unconfined"], true);
    r.unconfined = false;
    assert!(
      serde_json::to_value(&r)
        .unwrap()
        .get("unconfined")
        .is_none()
    );
    let why = r.refusal(Decision::Permanent).unwrap();
    assert_eq!(
      why,
      "this question cannot be allowed permanently; it takes yes, no, \
       decline, quit"
    );
    r.answers.push(Decision::Permanent);
    assert_eq!(r.refusal(Decision::Permanent), None);
  }

  #[test]
  fn modes_use_the_command_line_names() {
    assert_eq!(
      serde_json::to_value(Mode::AutoEdit).unwrap(),
      json!("auto-edit")
    );
    assert_eq!(serde_json::to_value(Effort::Xhigh).unwrap(), json!("xhigh"));
  }

  /// The schemas in docs/protocol/ are what this crate generates; after
  /// a change run `cargo run -p chook-protocol --features schema
  /// --example schema`.
  #[cfg(feature = "schema")]
  #[test]
  fn committed_schemas_are_up_to_date() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
      .join("../../docs/protocol");
    for (name, schema) in schemas() {
      let want = serde_json::to_string_pretty(&schema).unwrap() + "\n";
      let have = std::fs::read_to_string(dir.join(name))
        .unwrap_or_else(|e| panic!("docs/protocol/{name}: {e}"));
      assert_eq!(have, want, "docs/protocol/{name} is out of date");
    }
  }

  #[test]
  fn a_stop_says_what_it_stopped() {
    let stopped = |turn: bool, helpers: &[&str]| Stopped {
      turn,
      helpers: helpers.iter().map(|h| h.to_string()).collect(),
    };
    assert_eq!(stopped(false, &[]).summary(), "nothing to stop");
    assert_eq!(stopped(true, &[]).summary(), "stopped: main agent");
    let kept = "; what the helpers changed so far stays in their workspaces";
    assert_eq!(
      stopped(true, &["api", "docs", "ui"]).summary(),
      format!("stopped: main agent + 3 helpers (api, docs, ui){kept}")
    );
    assert_eq!(
      stopped(false, &["api"]).summary(),
      format!("stopped: 1 helper (api){kept}")
    );
    // Old servers answered `{}`.
    let old: Stopped = serde_json::from_value(json!({})).unwrap();
    assert_eq!(old, Stopped::default());
    let none: CancelParams = serde_json::from_value(json!({})).unwrap();
    assert_eq!(none.helpers, None);
  }

  #[test]
  fn responses_carry_result_or_error() {
    let ok = Response::ok(Id::Number(3), json!({"queued": false}));
    let text = serde_json::to_string(&ok).unwrap();
    assert!(!text.contains("error"), "{text}");
    let err = Response::error(None, error_code::PARSE_ERROR, "bad json");
    let v = serde_json::to_value(&err).unwrap();
    assert_eq!(v["id"], Value::Null);
    assert_eq!(v["error"]["code"], -32700);
  }
}
