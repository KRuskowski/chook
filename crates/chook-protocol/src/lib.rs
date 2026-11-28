//! The chook engine protocol: JSON-RPC 2.0 messages between a client (the
//! terminal UI, a desktop app, a script) and `chook serve --stdio`.
//!
//! This crate holds only the types: the JSON-RPC envelope, the method
//! names with their parameters and results, and the events the engine
//! sends while it works. A client depends on this crate alone; it never
//! needs chook's engine.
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
  /// [`crate::SendParams`] → [`crate::Accepted`]. The turn runs in the
  /// background; its events follow, ending with `turn_finished`.
  pub const TURN_SEND: &str = "turn/send";
  /// No params → [`crate::Accepted`]: asks the last question again.
  pub const TURN_RETRY: &str = "turn/retry";
  /// No params → `{}`. Stops what the running turn waits for.
  pub const TURN_CANCEL: &str = "turn/cancel";
  /// [`crate::AnswerParams`] → `{}`.
  pub const APPROVAL_ANSWER: &str = "approval/answer";
  /// [`crate::ListModelsParams`] → [`crate::ModelList`].
  pub const MODEL_LIST: &str = "model/list";
  /// [`crate::SetModelParams`] → [`crate::Changed`].
  pub const MODEL_SET: &str = "model/set";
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
  /// Server to client notification; params: an [`crate::Event`].
  pub const EVENT: &str = "event";

  /// Every client-to-server method.
  pub const ALL: [&str; 23] = [
    INITIALIZE,
    SHUTDOWN,
    STATUS,
    SESSION_NEW,
    SESSION_RESUME,
    SESSION_LIST,
    SESSION_RENAME,
    TURN_SEND,
    TURN_RETRY,
    TURN_CANCEL,
    APPROVAL_ANSWER,
    MODEL_LIST,
    MODEL_SET,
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
  /// The session uses this model.
  #[serde(default)]
  pub current: bool,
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
  /// Tokens and time of the last complete answer.
  #[serde(default)]
  pub last: Option<Usage>,
  /// The current conversation, once it has been saved.
  #[serde(default)]
  pub conversation: Option<String>,
  #[serde(default)]
  pub title: Option<String>,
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
  /// The permission class: read, write, edit, spawn, merge, ...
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
  /// The user's message, as it went into the conversation.
  UserMessage { text: String },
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
  /// The turn is over.
  TurnFinished(TurnSummary),
  /// Model, effort, mode, budget, cost or helpers changed.
  StatusChanged(Status),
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
  },
  /// An event of a helper agent, as that helper's own engine sent it.
  Helper {
    name: String,
    workspace: String,
    event: Box<Event>,
  },
  /// Something to tell the user.
  Notice { kind: NoticeKind, text: String },
  /// Something went wrong outside a turn.
  Error { message: String },
}

// Parameters and results.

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
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct InitializeResult {
  pub protocol_version: u32,
  /// chook's own version.
  pub server_version: String,
  pub capabilities: Capabilities,
  /// The provider's models; empty when it did not list them in time.
  #[serde(default)]
  pub models: Vec<ModelInfo>,
  /// Why `models` is empty, if it is.
  #[serde(default)]
  pub models_error: Option<String>,
  pub status: Status,
  pub sandbox: SandboxReport,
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

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct SessionList {
  pub sessions: Vec<SessionSummary>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct SendParams {
  pub text: String,
}

/// A request that starts work in the background.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct Accepted {
  /// It waits behind a turn that is still running.
  pub queued: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct AnswerParams {
  pub id: u64,
  pub decision: Decision,
  /// For `no` and `decline`: why, for the model.
  #[serde(default)]
  pub reason: Option<String>,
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct SetEffortParams {
  pub effort: Effort,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(JsonSchema))]
pub struct SetModeParams {
  pub mode: Mode,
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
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
    ("resume-params.json", one::<ResumeParams>()),
    ("rename-params.json", one::<RenameParams>()),
    ("send-params.json", one::<SendParams>()),
    ("accepted.json", one::<Accepted>()),
    ("answer-params.json", one::<AnswerParams>()),
    ("list-models-params.json", one::<ListModelsParams>()),
    ("model-list.json", one::<ModelList>()),
    ("set-model-params.json", one::<SetModelParams>()),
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
