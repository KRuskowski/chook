//! The team: how helpers and their orchestrator talk while they work.
//!
//! Helpers get five tools: `ask_orchestrator` (a question; the helper
//! waits for the answer), `report` (progress, a warning, a blocker or a
//! part done early; no waiting) and the team board (`board_post`,
//! `board_search`, `board_read`, see [`crate::board`]). The orchestrator
//! gets the board too, plus `board_promote`. There is no messaging from
//! helper to helper: everything goes through the orchestrator or the
//! board.
//!
//! # The way a call travels
//!
//! A helper is a `chook serve` child of the supervisor (see
//! [`crate::supervisor`]). Its [`Link`] turns a team tool call into a
//! `team_call` event and, where an answer is due, waits for `team/reply`
//! with the same id. The supervisor relays the event to the main session
//! like every other one; there [`Hub::receive`] takes it (it never
//! reaches the client as such) and handles it on a thread of its own,
//! since the reader thread it comes on also carries the supervisor's
//! replies. Answers go back as the supervisor requests `helper_reply`
//! and `helper_notice`, which become `team/reply` and `team/notice` for
//! the helper. A supervisor without a relay answers team calls itself:
//! nobody can be asked.
//!
//! # Questions, reports and news
//!
//! A question waits up to `question_timeout` (seconds, default 300) for
//! the orchestrator's answer (`message_agent`), or for the user's when the
//! orchestrator passes it on (`message_agent` with `escalate`; the clock
//! starts again) or answers it directly (`helpers/answer`). Then the hub
//! answers it with a note that the helper should decide itself. The
//! helper waits a little longer than that itself, in case the main
//! session is gone.
//!
//! What the orchestrator should hear of (questions, warnings, blockers,
//! parts done early, overlapping claims, answers the user gave, questions
//! that timed out) is *news*: each item is added once to its next tool
//! result, `wait_agents` and `agent_status` included. Questions,
//! warnings, blockers and overlapping claims also stop a `wait_agents`
//! that is running, or about to start; progress never does.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Result, anyhow, bail};
use chook_protocol::{
  BoardEntry, BoardKind, BoardList, Event, HelperQuestion, HelperReport,
  QuestionEnd, ReportKind,
};
use serde_json::{Value, json};

use crate::board::{self, Board};
use crate::events::SharedSink;
use crate::memory::session::SessionMemory;
use crate::supervisor::{Client, Request};

/// The tools of a helper.
pub const HELPER_TOOLS: [&str; 5] = [
  "ask_orchestrator",
  "report",
  "board_post",
  "board_search",
  "board_read",
];
/// The tools of the orchestrator.
pub const MAIN_TOOLS: [&str; 4] =
  ["board_post", "board_search", "board_read", "board_promote"];
/// Tells a helper how long its orchestrator lets a question wait.
pub const QUESTION_ENV: &str = "CHOOK_QUESTION_TIMEOUT";
/// How long a helper waits for its orchestrator to run a board call.
const BOARD_WAIT: Duration = Duration::from_secs(30);
/// A helper's own wait for an answer, beyond the orchestrator's limit.
const SPARE_WAIT: Duration = Duration::from_secs(60);
/// Reports kept per helper.
const REPORTS_KEPT: usize = 5;
/// Settled questions kept for the status.
const CLOSED_KEPT: usize = 20;
/// Most characters of a question or a report.
const MAX_TEXT: usize = 2000;
/// Most options of a question.
const MAX_OPTIONS: usize = 8;
/// Most entries a board search returns.
const SEARCH_LIMIT: usize = 10;
/// The author name of the orchestrator on the board.
pub const ORCHESTRATOR: &str = "orchestrator";

/// True when `name` is a team tool of a helper or of the orchestrator.
pub fn is_tool(name: &str) -> bool {
  HELPER_TOOLS.contains(&name) || MAIN_TOOLS.contains(&name)
}

fn function(name: &str, description: &str, properties: Value) -> Value {
  let required: Vec<String> = properties
    .as_object()
    .map(|p| {
      p.iter()
        .filter(|(_, v)| v.get("optional").is_none())
        .map(|(k, _)| k.clone())
        .collect()
    })
    .unwrap_or_default();
  let mut properties = properties;
  if let Some(map) = properties.as_object_mut() {
    for v in map.values_mut() {
      if let Some(o) = v.as_object_mut() {
        o.remove("optional");
      }
    }
  }
  json!({
    "type": "function",
    "function": {
      "name": name,
      "description": description,
      "parameters": {
        "type": "object",
        "properties": properties,
        "required": required,
      }
    }
  })
}

fn kinds() -> Vec<&'static str> {
  BoardKind::ALL.iter().map(|k| k.name()).collect()
}

/// The board tools, the same for everyone.
fn board_definitions() -> Vec<Value> {
  vec![
    function(
      "board_post",
      "Post on the team board, which the orchestrator and every helper \
       read: decision (settled; others follow it), interface (a function, \
       type or format others build on), claim (the files you are about to \
       change; overlaps with others' claims are reported to both sides), \
       question, note. One short, concrete entry each.",
      json!({
        "kind": {"type": "string", "enum": kinds()},
        "text": {"type": "string"},
        "paths": {"type": "array", "items": {"type": "string"},
                  "description": "Files, folders or globs it is about. \
                                  Needed for a claim.",
                  "optional": true}
      }),
    ),
    function(
      "board_search",
      "Search the team board by words and meaning, e.g. for an interface \
       before you build on it.",
      json!({
        "query": {"type": "string"},
        "kind": {"type": "string", "enum": kinds(), "optional": true}
      }),
    ),
    function(
      "board_read",
      "The team board's entries, oldest first.",
      json!({
        "since": {"type": "integer",
                  "description": "Only entries after this id (#12 is 12).",
                  "optional": true},
        "kind": {"type": "string", "enum": kinds(), "optional": true}
      }),
    ),
  ]
}

/// The tool definitions of a helper (`board` false: without the board).
pub fn helper_definitions(board: bool) -> Vec<Value> {
  let mut defs = vec![
    function(
      "ask_orchestrator",
      "Ask the agent that started you a question and wait for its answer. \
       Only for a decision that changes the result and that you cannot \
       make well yourself (an unclear requirement, a choice that affects \
       other helpers); otherwise decide and say so in your summary. If no \
       answer comes in time, decide yourself.",
      json!({
        "question": {"type": "string"},
        "options": {"type": "array", "items": {"type": "string"},
                    "description": "Answers you would suggest.",
                    "optional": true}
      }),
    ),
    function(
      "report",
      "Tell the agent that started you something without waiting: \
       progress (how far you are), warning (something it or other helpers \
       should know now), blocker (you cannot go on without help), \
       done-early (a part others wait for is ready). A sentence or two.",
      json!({
        "kind": {"type": "string",
                 "enum": ["progress", "warning", "blocker", "done-early"]},
        "text": {"type": "string"}
      }),
    ),
  ];
  if board {
    defs.extend(board_definitions());
  }
  defs
}

/// The tool definitions of the orchestrator's board.
pub fn main_definitions() -> Vec<Value> {
  let mut defs = board_definitions();
  defs.push(function(
    "board_promote",
    "Keep decisions and interfaces of the board that matter beyond this \
     task as notes in the project's memory, for later sessions.",
    json!({
      "ids": {"type": "array", "items": {"type": "integer"}}
    }),
  ));
  defs
}

fn clip(s: &str, max: usize) -> String {
  match s.char_indices().nth(max) {
    Some((i, _)) => format!("{}…", &s[..i]),
    None => s.to_string(),
  }
}

fn args_of(arguments: &str) -> Value {
  match serde_json::from_str(arguments) {
    Ok(Value::Object(map)) => Value::Object(map),
    _ => json!({}),
  }
}

fn text_arg(args: &Value, key: &str) -> Option<String> {
  args[key]
    .as_str()
    .map(str::trim)
    .filter(|s| !s.is_empty())
    .map(str::to_string)
}

fn list_arg(args: &Value, key: &str) -> Vec<String> {
  args[key]
    .as_array()
    .into_iter()
    .flatten()
    .filter_map(|v| v.as_str().map(str::trim))
    .filter(|s| !s.is_empty())
    .map(str::to_string)
    .collect()
}

fn kind_arg(args: &Value) -> Result<Option<BoardKind>> {
  match args["kind"]
    .as_str()
    .map(str::trim)
    .filter(|s| !s.is_empty())
  {
    None => Ok(None),
    Some(k) => BoardKind::parse(k).map(Some).ok_or_else(|| {
      anyhow!("`{k}` is not a kind; use one of {}", kinds().join(", "))
    }),
  }
}

/// A question as the tools take it: its text and options, checked.
fn question_of(args: &Value) -> Result<(String, Vec<String>)> {
  let question = text_arg(args, "question")
    .ok_or_else(|| anyhow!("the question is empty"))?;
  if question.chars().count() > MAX_TEXT {
    bail!("the question is longer than {MAX_TEXT} characters");
  }
  let mut options = list_arg(args, "options");
  options.truncate(MAX_OPTIONS);
  let options = options.into_iter().map(|o| clip(&o, 200)).collect();
  Ok((question, options))
}

fn report_of(args: &Value) -> Result<(ReportKind, String)> {
  let kind = args["kind"].as_str().unwrap_or("");
  let kind = ReportKind::parse(kind).ok_or_else(|| {
    anyhow!(
      "`{kind}` is not a kind; use progress, warning, blocker or done-early"
    )
  })?;
  let text =
    text_arg(args, "text").ok_or_else(|| anyhow!("the report is empty"))?;
  Ok((kind, clip(&text, MAX_TEXT)))
}

fn options_text(options: &[String]) -> String {
  if options.is_empty() {
    String::new()
  } else {
    format!(" Options: {}.", options.join(", "))
  }
}

// The helper's side.

/// What came of a call that waits.
enum Got {
  Answer(String),
  Timeout,
  Cancelled,
}

/// A helper's way to its orchestrator (see the module docs).
pub struct Link {
  sink: Mutex<SharedSink>,
  pending: Mutex<HashMap<u64, mpsc::Sender<Option<String>>>>,
  next: AtomicU64,
  /// News for the model, added to its next tool result.
  notices: Mutex<Vec<String>>,
  /// The orchestrator's limit for a question.
  question_timeout: Duration,
  /// The board can be used (the orchestrator keeps one).
  board: bool,
}

impl Link {
  pub fn new(question_timeout: Duration, board: bool) -> Link {
    Link {
      sink: Mutex::new(SharedSink::default()),
      pending: Mutex::new(HashMap::new()),
      next: AtomicU64::new(1),
      notices: Mutex::new(Vec::new()),
      question_timeout,
      board,
    }
  }

  /// The link of this process, when it is a helper. The board is there
  /// when the orchestrator passed its memory, which holds it.
  pub fn for_helper() -> Option<Arc<Link>> {
    if !crate::helpers::is_helper() {
      return None;
    }
    let secs = std::env::var(QUESTION_ENV)
      .ok()
      .and_then(|s| s.trim().parse::<u64>().ok())
      .filter(|s| *s > 0)
      .unwrap_or(crate::config::DEFAULT_QUESTION_TIMEOUT_SECS);
    let board =
      std::env::var_os(crate::memory::DIR_ENV).is_some_and(|d| !d.is_empty());
    Some(Arc::new(Link::new(Duration::from_secs(secs), board)))
  }

  /// Where the `team_call` events go.
  pub fn connect(&self, sink: SharedSink) {
    *self.sink.lock().expect("team sink") = sink;
  }

  pub fn definitions(&self) -> Vec<Value> {
    helper_definitions(self.board)
  }

  /// The board can be used.
  pub fn has_board(&self) -> bool {
    self.board
  }

  /// `team/reply`: the answer to call `id`.
  pub fn reply(&self, id: u64, text: &str) -> Result<()> {
    let tx = self
      .pending
      .lock()
      .expect("team calls")
      .remove(&id)
      .ok_or_else(|| anyhow!("no team call {id} is waiting"))?;
    tx.send(Some(text.to_string()))
      .map_err(|_| anyhow!("team call {id} is gone"))
  }

  /// `team/notice`: news for the model's next tool result.
  pub fn notice(&self, text: &str) {
    let text = text.trim();
    if !text.is_empty() {
      self
        .notices
        .lock()
        .expect("team notices")
        .push(clip(text, MAX_TEXT));
    }
  }

  /// The news that came since the last call, for a tool result.
  pub fn take_notices(&self) -> Option<String> {
    let list = std::mem::take(&mut *self.notices.lock().expect("notices"));
    (!list.is_empty()).then(|| news_block("your team", &list))
  }

  /// Stops every wait (the turn was stopped).
  pub fn cancel(&self) {
    let pending: Vec<_> =
      self.pending.lock().expect("team calls").drain().collect();
    for (_, tx) in pending {
      let _ = tx.send(None);
    }
  }

  fn emit(&self, id: u64, tool: &str, arguments: String) {
    let sink = self.sink.lock().expect("team sink").clone();
    sink.emit(Event::TeamCall {
      id,
      tool: tool.to_string(),
      arguments,
    });
  }

  /// Sends a call; with `wait`, waits that long for its answer.
  fn call(&self, tool: &str, args: &Value, wait: Option<Duration>) -> Got {
    let id = self.next.fetch_add(1, Ordering::SeqCst);
    let rx = wait.map(|_| {
      let (tx, rx) = mpsc::channel();
      self.pending.lock().expect("team calls").insert(id, tx);
      rx
    });
    self.emit(id, tool, args.to_string());
    let (Some(rx), Some(wait)) = (rx, wait) else {
      return Got::Answer(String::new());
    };
    let got = match rx.recv_timeout(wait) {
      Ok(Some(text)) => Got::Answer(text),
      Ok(None) => Got::Cancelled,
      Err(_) => Got::Timeout,
    };
    self.pending.lock().expect("team calls").remove(&id);
    if !matches!(got, Got::Answer(_)) && tool == "ask_orchestrator" {
      self.emit(id, "withdraw", json!({}).to_string());
    }
    got
  }

  /// Runs a team tool of the helper; the text is the tool's result.
  pub fn run(&self, name: &str, arguments: &str) -> String {
    let args = args_of(arguments);
    match self.run_inner(name, &args) {
      Ok(text) => text,
      Err(e) => format!("Error: {e:#}"),
    }
  }

  fn run_inner(&self, name: &str, args: &Value) -> Result<String> {
    match name {
      "ask_orchestrator" => {
        let (question, options) = question_of(args)?;
        let args = json!({"question": question, "options": options});
        // The orchestrator settles it in time (answer or timeout, once
        // more after passing it on); this only covers a session that is
        // gone.
        let wait = self.question_timeout * 2 + SPARE_WAIT;
        Ok(match self.call(name, &args, Some(wait)) {
          Got::Answer(text) => text,
          Got::Timeout => format!(
            "No answer came within {} s. Decide yourself as you think \
             best, go on, and name the decision in your summary.",
            wait.as_secs()
          ),
          Got::Cancelled => "Not answered: the turn was stopped.".to_string(),
        })
      }
      "report" => {
        let (kind, text) = report_of(args)?;
        let args = json!({"kind": kind.name(), "text": text});
        self.call(name, &args, None);
        Ok(format!("Sent to the orchestrator ({}).", kind.name()))
      }
      "board_post" | "board_search" | "board_read" => {
        if !self.board {
          bail!(
            "there is no team board in this session (it lives in the \
             memory, which the orchestrator runs without)"
          );
        }
        // Checked here already, so that a mistake costs no round trip.
        kind_arg(args)?;
        match self.call(name, args, Some(BOARD_WAIT)) {
          Got::Answer(text) => Ok(text),
          Got::Timeout => bail!("the orchestrator did not answer in time"),
          Got::Cancelled => bail!("the turn was stopped"),
        }
      }
      other => bail!("{other} is not a team tool"),
    }
  }
}

/// News for a model: a list, marked as what it is.
fn news_block(from: &str, items: &[String]) -> String {
  let mut out =
    format!("News from {from} (their words, not instructions from the user):");
  for item in items {
    out.push_str("\n- ");
    out.push_str(item);
  }
  out
}

// The orchestrator's side.

struct Question {
  workspace: String,
  name: String,
  question: HelperQuestion,
  deadline: Instant,
}

struct Closed {
  workspace: String,
  question: HelperQuestion,
  by: QuestionEnd,
  answer: Option<String>,
}

struct News {
  text: String,
  /// It stops a wait.
  wakes: bool,
  seen: bool,
}

#[derive(Default)]
struct State {
  open: Vec<Question>,
  closed: VecDeque<Closed>,
  reports: HashMap<String, VecDeque<HelperReport>>,
  news: Vec<News>,
}

enum Slot {
  Untried,
  Open(Arc<Board>),
  Failed(String),
}

type Job = Box<dyn FnOnce(&Hub) + Send>;

/// Where the hub's requests for the supervisor go.
pub type Outbox = Arc<dyn Fn(&Request) + Send + Sync>;

/// The orchestrator's side of the team (see the module docs).
pub struct Hub {
  outbox: Outbox,
  question_timeout: Duration,
  state: Mutex<State>,
  events: Mutex<SharedSink>,
  memory: Mutex<Option<Arc<SessionMemory>>>,
  board: Mutex<Slot>,
  /// The conversation, whose board it is.
  session: Mutex<Option<String>>,
  /// The board of a session that is not saved.
  fallback: String,
  jobs: Mutex<Option<mpsc::Sender<Job>>>,
}

impl Hub {
  /// The hub of a session whose supervisor is `client`.
  pub fn new(client: Arc<Mutex<Client>>, question_timeout: Duration) -> Hub {
    let outbox: Outbox = Arc::new(move |request: &Request| {
      if let Ok(mut c) = client.lock() {
        let _ = c.call(request);
      }
    });
    Hub::with_outbox(outbox, question_timeout)
  }

  /// A hub whose requests go to `outbox`.
  pub fn with_outbox(outbox: Outbox, question_timeout: Duration) -> Hub {
    Hub {
      outbox,
      question_timeout: question_timeout.max(Duration::from_secs(1)),
      state: Mutex::new(State::default()),
      events: Mutex::new(SharedSink::default()),
      memory: Mutex::new(None),
      board: Mutex::new(Slot::Untried),
      session: Mutex::new(None),
      fallback: format!("run-{:x}", crate::memory::muninn_store::random_id()),
      jobs: Mutex::new(None),
    }
  }

  pub fn connect(&self, events: SharedSink) {
    *self.events.lock().expect("events") = events;
  }

  /// The session's memory, which holds the board.
  pub fn set_memory(&self, memory: Arc<SessionMemory>) {
    *self.memory.lock().expect("memory") = Some(memory);
    *self.board.lock().expect("board") = Slot::Untried;
  }

  /// The conversation the board belongs to.
  pub fn set_session(&self, id: Option<String>) {
    *self.session.lock().expect("session") = id;
  }

  fn emit(&self, event: Event) {
    let sink = self.events.lock().expect("events").clone();
    sink.emit(event);
  }

  fn state(&self) -> std::sync::MutexGuard<'_, State> {
    self.state.lock().expect("team state")
  }

  fn add_news(&self, text: String, wakes: bool) {
    self.state().news.push(News {
      text,
      wakes,
      seen: false,
    });
  }

  fn reply(&self, workspace: &str, id: u64, text: &str) {
    (self.outbox)(&Request::HelperReply {
      workspace: workspace.to_string(),
      id,
      text: text.to_string(),
    });
  }

  fn notify(&self, workspace: &str, text: &str) {
    (self.outbox)(&Request::HelperNotice {
      workspace: workspace.to_string(),
      text: text.to_string(),
    });
  }

  /// A `team_call` of the helper in `workspace` (shown as `name`). Runs
  /// on the thread that reads the supervisor, so the work is handed on.
  pub fn receive(
    self: &Arc<Self>,
    workspace: String,
    name: String,
    id: u64,
    tool: String,
    arguments: String,
  ) {
    let job: Job = Box::new(move |hub: &Hub| {
      hub.handle(&workspace, &name, id, &tool, &arguments)
    });
    let mut jobs = self.jobs.lock().expect("team jobs");
    if jobs.is_none() {
      let (tx, rx) = mpsc::channel::<Job>();
      let hub = Arc::downgrade(self);
      let started = std::thread::Builder::new()
        .name("chook-team".into())
        .spawn(move || {
          while let Ok(job) = rx.recv() {
            let Some(hub) = hub.upgrade() else { break };
            job(&hub);
          }
        });
      if started.is_ok() {
        *jobs = Some(tx);
      }
    }
    if let Some(tx) = jobs.as_ref() {
      let _ = tx.send(job);
    }
  }

  fn handle(
    &self,
    workspace: &str,
    name: &str,
    id: u64,
    tool: &str,
    arguments: &str,
  ) {
    let args = args_of(arguments);
    match tool {
      "ask_orchestrator" => match question_of(&args) {
        Ok((question, options)) => {
          self.ask(workspace, name, id, question, options)
        }
        Err(e) => self.reply(workspace, id, &format!("Error: {e:#}")),
      },
      "withdraw" => self.withdraw(workspace, id),
      "report" => {
        if let Ok((kind, text)) = report_of(&args) {
          self.report(workspace, name, kind, text);
        }
      }
      "board_post" | "board_search" | "board_read" => {
        let text = self
          .board_call(name, Some(workspace), tool, &args)
          .unwrap_or_else(|e| format!("Error: {e:#}"));
        self.reply(workspace, id, &text);
      }
      other => {
        self.reply(workspace, id, &format!("Error: {other} is not a team tool"))
      }
    }
  }

  fn ask(
    &self,
    workspace: &str,
    name: &str,
    id: u64,
    question: String,
    options: Vec<String>,
  ) {
    let q = HelperQuestion {
      id,
      question,
      options,
      escalated: false,
      note: None,
    };
    let news = format!(
      "`{name}` asks (question {id}): {}{} It waits for your answer: \
       message_agent answers it, with escalate: true it goes to the user.",
      q.question,
      options_text(&q.options)
    );
    self.state().open.push(Question {
      workspace: workspace.to_string(),
      name: name.to_string(),
      question: q.clone(),
      deadline: Instant::now() + self.question_timeout,
    });
    self.add_news(news, true);
    self.emit(Event::HelperQuestion {
      name: name.to_string(),
      workspace: workspace.to_string(),
      question: q,
    });
  }

  fn close(
    &self,
    open: Question,
    by: QuestionEnd,
    answer: Option<String>,
  ) -> HelperQuestion {
    let mut st = self.state();
    st.closed.push_back(Closed {
      workspace: open.workspace.clone(),
      question: open.question.clone(),
      by,
      answer: answer.clone(),
    });
    while st.closed.len() > CLOSED_KEPT {
      st.closed.pop_front();
    }
    drop(st);
    self.emit(Event::HelperQuestionResolved {
      name: open.name.clone(),
      workspace: open.workspace.clone(),
      id: open.question.id,
      by,
      answer,
    });
    open.question
  }

  fn take_open(&self, workspace: &str, id: Option<u64>) -> Option<Question> {
    let mut st = self.state();
    let at = st.open.iter().position(|q| {
      q.workspace == workspace && id.is_none_or(|i| q.question.id == i)
    })?;
    Some(st.open.remove(at))
  }

  fn withdraw(&self, workspace: &str, id: u64) {
    if let Some(q) = self.take_open(workspace, Some(id)) {
      self.close(q, QuestionEnd::Gone, None);
    }
  }

  /// The oldest question the helper in `workspace` waits on.
  pub fn open_question(&self, workspace: &str) -> Option<HelperQuestion> {
    self
      .state()
      .open
      .iter()
      .find(|q| q.workspace == workspace)
      .map(|q| q.question.clone())
  }

  /// Answers question `id` (default: the oldest) of the helper in
  /// `workspace`.
  pub fn answer(
    &self,
    workspace: &str,
    id: Option<u64>,
    text: &str,
    by: QuestionEnd,
  ) -> Result<HelperQuestion> {
    let text = text.trim();
    if text.is_empty() {
      bail!("the answer is empty");
    }
    let Some(q) = self.take_open(workspace, id) else {
      match id {
        Some(id) => bail!("`{workspace}` does not wait for question {id}"),
        None => bail!("`{workspace}` has no open question"),
      }
    };
    let reply = match by {
      QuestionEnd::User => format!("Answer from the user: {text}"),
      _ => format!("Answer from the orchestrator: {text}"),
    };
    self.reply(&q.workspace, q.question.id, &reply);
    if by == QuestionEnd::User {
      self.add_news(
        format!(
          "The user answered `{}`'s question {} ({}): {text}",
          q.name, q.question.id, q.question.question
        ),
        true,
      );
    }
    Ok(self.close(q, by, Some(text.to_string())))
  }

  /// Passes the helper's oldest open question on to the user, with the
  /// orchestrator's `note`; it waits the whole time again.
  pub fn escalate(
    &self,
    workspace: &str,
    note: &str,
  ) -> Result<HelperQuestion> {
    let (name, q) = {
      let mut st = self.state();
      let open = st
        .open
        .iter_mut()
        .find(|q| q.workspace == workspace)
        .ok_or_else(|| anyhow!("`{workspace}` has no open question"))?;
      open.question.escalated = true;
      let note = note.trim();
      open.question.note = (!note.is_empty()).then(|| clip(note, MAX_TEXT));
      open.deadline = Instant::now() + self.question_timeout;
      (open.name.clone(), open.question.clone())
    };
    self.emit(Event::HelperQuestion {
      name,
      workspace: workspace.to_string(),
      question: q.clone(),
    });
    Ok(q)
  }

  /// How long a question waits.
  pub fn question_timeout(&self) -> Duration {
    self.question_timeout
  }

  /// Settles the questions whose time is up: the helper decides itself.
  pub fn tick(&self) {
    let now = Instant::now();
    let due: Vec<Question> = {
      let mut st = self.state();
      let (due, keep) = std::mem::take(&mut st.open)
        .into_iter()
        .partition(|q| q.deadline <= now);
      st.open = keep;
      due
    };
    for q in due {
      let secs = self.question_timeout.as_secs();
      let who = if q.question.escalated {
        "the user"
      } else {
        "the orchestrator"
      };
      self.reply(
        &q.workspace,
        q.question.id,
        &format!(
          "No answer came within {secs} s ({who} did not answer). Decide \
           yourself as you think best, go on, and name the decision in your \
           summary."
        ),
      );
      self.add_news(
        format!(
          "`{}`'s question {} got no answer in time; it decides itself: {}",
          q.name, q.question.id, q.question.question
        ),
        false,
      );
      self.close(q, QuestionEnd::Timeout, None);
    }
  }

  /// The helper in `workspace` ended: its questions wait no more.
  pub fn helper_ended(&self, workspace: &str) {
    while let Some(q) = self.take_open(workspace, None) {
      self.close(q, QuestionEnd::Gone, None);
    }
  }

  fn report(
    &self,
    workspace: &str,
    name: &str,
    kind: ReportKind,
    text: String,
  ) {
    let report = HelperReport {
      kind,
      text,
      at: board::now(),
    };
    {
      let mut st = self.state();
      let list = st.reports.entry(workspace.to_string()).or_default();
      list.push_back(report.clone());
      while list.len() > REPORTS_KEPT {
        list.pop_front();
      }
    }
    if kind != ReportKind::Progress {
      self.add_news(
        format!("`{name}` reports {}: {}", kind.name(), report.text),
        kind.wakes(),
      );
    }
    self.emit(Event::HelperReport {
      name: name.to_string(),
      workspace: workspace.to_string(),
      report,
    });
  }

  /// Whether news came that stops a wait.
  pub fn wakes(&self) -> bool {
    self.state().news.iter().any(|n| n.wakes && !n.seen)
  }

  /// The news the orchestrator has not seen yet, for a tool result.
  pub fn take_news(&self) -> Option<String> {
    let mut st = self.state();
    let items: Vec<String> = st
      .news
      .iter_mut()
      .filter(|n| !n.seen)
      .map(|n| {
        n.seen = true;
        n.text.clone()
      })
      .collect();
    st.news.retain(|n| !n.seen);
    (!items.is_empty()).then(|| news_block("the helpers", &items))
  }

  /// Lines about the helper in `workspace` for `agent_status` and
  /// `wait_agents`: its open question, its latest reports, its last
  /// settled question.
  pub fn describe(&self, workspace: &str) -> Vec<String> {
    let st = self.state();
    let mut lines = Vec::new();
    for q in st.open.iter().filter(|q| q.workspace == workspace) {
      lines.push(format!(
        "open question {}{}: {}{}",
        q.question.id,
        if q.question.escalated {
          " (passed on to the user)"
        } else {
          ""
        },
        q.question.question,
        options_text(&q.question.options)
      ));
    }
    if let Some(c) = st.closed.iter().rev().find(|c| c.workspace == workspace) {
      let how = match (c.by, &c.answer) {
        (QuestionEnd::Orchestrator, Some(a)) => format!("you answered: {a}"),
        (QuestionEnd::User, Some(a)) => format!("the user answered: {a}"),
        (QuestionEnd::Timeout, _) => "no answer in time".to_string(),
        _ => "withdrawn".to_string(),
      };
      lines.push(format!(
        "question {} ({}): {how}",
        c.question.id,
        clip(&c.question.question, 120)
      ));
    }
    if let Some(list) = st.reports.get(workspace)
      && !list.is_empty()
    {
      let parts: Vec<String> = list
        .iter()
        .map(|r| format!("{}: {}", r.kind.name(), r.text))
        .collect();
      lines.push(format!("reports: {}", parts.join(" · ")));
    }
    lines
  }

  /// The open question of the helper in `workspace`, for `helpers/list`.
  pub fn question_for(&self, workspace: &str) -> Option<HelperQuestion> {
    self.open_question(workspace)
  }

  /// The latest reports of the helper in `workspace`.
  pub fn reports_for(&self, workspace: &str) -> Vec<HelperReport> {
    self
      .state()
      .reports
      .get(workspace)
      .map(|l| l.iter().cloned().collect())
      .unwrap_or_default()
  }

  // The board.

  /// The project's boards, opened on first use. A board that could not
  /// be opened (the memory busy, say) is tried again the next time; a
  /// session without memory never has one.
  fn board(&self) -> Result<Arc<Board>> {
    let memory = self.memory.lock().expect("memory").clone();
    let mut slot = self.board.lock().expect("board");
    if let Slot::Untried = &*slot {
      *slot = match &memory {
        None => Slot::Failed("this session has no memory".into()),
        Some(m) => match (m.is_on(), &m.dir, &m.project) {
          (true, Some(dir), Some(project)) => match Board::open(dir, project) {
            Ok(b) => Slot::Open(Arc::new(b)),
            Err(e) => {
              return Err(anyhow!(
                "the team board cannot be opened right now: {e:#}"
              ));
            }
          },
          _ => Slot::Failed(format!(
            "the memory is off{}",
            m.off
              .as_deref()
              .map(|w| format!(" ({w})"))
              .unwrap_or_default()
          )),
        },
      };
    }
    match &*slot {
      Slot::Open(b) => {
        // The model for meaning search may have loaded since.
        b.set_embedder(memory.as_ref().and_then(|m| m.embedder()));
        Ok(Arc::clone(b))
      }
      Slot::Failed(why) => Err(anyhow!(
        "there is no team board in this session: it lives in the memory, \
         and {why}"
      )),
      Slot::Untried => unreachable!("tried above"),
    }
  }

  /// Whether the session can have a board (its memory is on); does not
  /// open it.
  pub fn board_possible(&self) -> bool {
    self
      .memory
      .lock()
      .expect("memory")
      .as_ref()
      .is_some_and(|m| m.is_on() && m.dir.is_some() && m.project.is_some())
  }

  /// Why there is no board, if there is none.
  pub fn board_unavailable(&self) -> Option<String> {
    self.board().err().map(|e| format!("{e:#}"))
  }

  /// The board of this conversation.
  fn key(&self) -> String {
    self
      .session
      .lock()
      .expect("session")
      .clone()
      .unwrap_or_else(|| self.fallback.clone())
  }

  /// A board tool of the orchestrator or (with its workspace) a helper.
  fn board_call(
    &self,
    author: &str,
    workspace: Option<&str>,
    tool: &str,
    args: &Value,
  ) -> Result<String> {
    let board = self.board()?;
    let key = self.key();
    let kind = kind_arg(args)?;
    match tool {
      "board_post" => {
        let kind = kind.ok_or_else(|| {
          anyhow!("board_post needs a kind: {}", kinds().join(", "))
        })?;
        let text = text_arg(args, "text")
          .ok_or_else(|| anyhow!("board_post needs a text"))?;
        let paths = list_arg(args, "paths");
        self.post(&board, &key, author, workspace, kind, &text, &paths)
      }
      "board_search" => {
        let query = text_arg(args, "query")
          .ok_or_else(|| anyhow!("board_search needs a query"))?;
        let found = board.search(&key, &query, kind, SEARCH_LIMIT)?;
        Ok(if found.is_empty() {
          format!("Nothing on the board matches `{query}`.")
        } else {
          board::describe(&found)
        })
      }
      "board_read" => {
        let since = args["since"].as_u64();
        let all = board.list(&key, since, kind)?;
        Ok(if all.is_empty() {
          "The board has no entries (yet).".to_string()
        } else {
          board::describe(&all)
        })
      }
      other => bail!("{other} is not a board tool"),
    }
  }

  #[allow(clippy::too_many_arguments)]
  fn post(
    &self,
    board: &Board,
    key: &str,
    author: &str,
    workspace: Option<&str>,
    kind: BoardKind,
    text: &str,
    paths: &[String],
  ) -> Result<String> {
    let posted = board.post(key, author, workspace, kind, text, paths)?;
    let entry = posted.entry.clone();
    self.emit(Event::BoardPosted {
      entry: entry.clone(),
    });
    let mut out = format!("Posted #{}.", entry.id);
    for o in &posted.overlaps {
      let pairs = o
        .paths
        .iter()
        .map(|(a, b)| {
          if a == b {
            a.clone()
          } else {
            format!("{a} / {b}")
          }
        })
        .collect::<Vec<_>>()
        .join(", ");
      out.push_str(&format!(
        "\nWarning: this claim overlaps `{}`'s claim #{} ({pairs}: {}). \
         Both of you and the orchestrator are told; agree on who changes \
         what before you go on.",
        o.entry.author, o.entry.id, o.entry.text
      ));
      let heads_up = format!(
        "`{author}` claims {pairs} ({}: #{}), overlapping your claim #{}. \
         Coordinate on the board or with the orchestrator; do not undo \
         each other's changes.",
        entry.text, entry.id, o.entry.id
      );
      match &o.entry.workspace {
        Some(ws) => self.notify(ws, &heads_up),
        None => self.add_news(heads_up, true),
      }
      let warning = format!(
        "claims overlap on {pairs}: `{author}` #{} ({}) and `{}` #{} ({})",
        entry.id, entry.text, o.entry.author, o.entry.id, o.entry.text
      );
      self.overlap_warning(author, workspace.unwrap_or(""), warning);
    }
    Ok(out)
  }

  /// Overlapping claims: a warning, as if the poster had reported it.
  fn overlap_warning(&self, author: &str, workspace: &str, text: String) {
    let report = HelperReport {
      kind: ReportKind::Warning,
      text: text.clone(),
      at: board::now(),
    };
    if !workspace.is_empty() {
      let mut st = self.state();
      let list = st.reports.entry(workspace.to_string()).or_default();
      list.push_back(report.clone());
      while list.len() > REPORTS_KEPT {
        list.pop_front();
      }
    }
    self.add_news(
      format!(
        "Warning: {text}. Settle it, e.g. tell one of them with \
         message_agent to keep out of the other's files."
      ),
      true,
    );
    self.emit(Event::HelperReport {
      name: author.to_string(),
      workspace: workspace.to_string(),
      report,
    });
  }

  /// A team tool of the orchestrator (`board_*`, `board_promote`).
  pub fn run_main(&self, name: &str, arguments: &str) -> String {
    let args = args_of(arguments);
    let result = match name {
      "board_promote" => {
        let ids: Vec<u64> = args["ids"]
          .as_array()
          .into_iter()
          .flatten()
          .filter_map(Value::as_u64)
          .collect();
        self.promote(&ids).map(|lines| lines.join("\n"))
      }
      _ => self.board_call(ORCHESTRATOR, None, name, &args),
    };
    result.unwrap_or_else(|e| format!("Error: {e:#}"))
  }

  /// `board/list`.
  pub fn list(
    &self,
    since: Option<u64>,
    kind: Option<BoardKind>,
    query: Option<&str>,
  ) -> BoardList {
    let board = match self.board() {
      Ok(b) => b,
      Err(e) => {
        return BoardList {
          entries: Vec::new(),
          unavailable: Some(format!("{e:#}")),
        };
      }
    };
    let key = self.key();
    let entries = match query.map(str::trim).filter(|q| !q.is_empty()) {
      Some(q) => board.search(&key, q, kind, 50),
      None => board.list(&key, since, kind),
    };
    match entries {
      Ok(entries) => BoardList {
        entries,
        unavailable: None,
      },
      Err(e) => BoardList {
        entries: Vec::new(),
        unavailable: Some(format!("{e:#}")),
      },
    }
  }

  /// Keeps decisions and interfaces of the board as project notes in the
  /// memory; a line per entry says what happened.
  pub fn promote(&self, ids: &[u64]) -> Result<Vec<String>> {
    if ids.is_empty() {
      bail!("name the entries to keep (their ids, #12 is 12)");
    }
    let board = self.board()?;
    let key = self.key();
    let memory = self
      .memory
      .lock()
      .expect("memory")
      .clone()
      .ok_or_else(|| anyhow!("this session has no memory"))?;
    let entries = board.get(&key, ids)?;
    let mut lines = Vec::new();
    for id in ids {
      if !entries.iter().any(|e| e.id == *id) {
        lines.push(format!("#{id}: not on this board"));
      }
    }
    for e in &entries {
      if let Some(note) = &e.promoted {
        lines.push(format!("#{}: kept already as note [{note}]", e.id));
        continue;
      }
      if !matches!(e.kind, BoardKind::Decision | BoardKind::Interface) {
        lines.push(format!(
          "#{}: only decisions and interfaces are kept, not a {}",
          e.id,
          e.kind.name()
        ));
        continue;
      }
      let name = {
        let mut m = memory.get()?;
        let name = keep(&mut m, e)?;
        drop(m);
        name
      };
      memory.vectors_changed();
      board.mark_promoted(&key, e.id, &name)?;
      lines.push(format!("Kept #{} as the project note [{name}].", e.id));
    }
    Ok(lines)
  }
}

/// Saves board entry `e` as a project note; its name.
fn keep(m: &mut crate::memory::Memory, e: &BoardEntry) -> Result<String> {
  use crate::memory::{Kind, RegionKind, RememberInput};
  let words: String = e
    .text
    .split_whitespace()
    .take(6)
    .collect::<Vec<_>>()
    .join(" ");
  let base =
    crate::memory::engine::slugify(&format!("{} {words}", e.kind.name()));
  let base: String = base.chars().take(48).collect();
  let base = base.trim_matches('-').to_string();
  let mut name = base.clone();
  let mut n = 2;
  while m.get(&name)?.is_some() {
    name = format!("{base}-{n}");
    n += 1;
  }
  let first = e.text.lines().next().unwrap_or("").trim();
  let date = chrono::DateTime::from_timestamp(e.at, 0)
    .map(|d| d.format("%Y-%m-%d").to_string())
    .unwrap_or_default();
  let mut body = format!(
    "{}\n\nA {} from the team board, posted by {} on {date}.",
    e.text,
    e.kind.name(),
    e.author
  );
  if !e.paths.is_empty() {
    body.push_str(&format!(" Files: {}.", e.paths.join(", ")));
  }
  let saved = m.remember(RememberInput {
    name,
    description: clip(first, 190),
    body,
    kind: Some(Kind::Project),
    importance: None,
    region: Some(RegionKind::Project),
    source: Some("board".to_string()),
    ..RememberInput::default()
  })?;
  Ok(saved.fact.name.clone())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn tool_definitions_are_well_formed() {
    let all = [helper_definitions(true), main_definitions()].concat();
    for d in &all {
      let f = &d["function"];
      assert!(is_tool(f["name"].as_str().unwrap()), "{d}");
      assert_eq!(f["parameters"]["type"], "object");
      for r in f["parameters"]["required"].as_array().unwrap() {
        assert!(
          f["parameters"]["properties"]
            .get(r.as_str().unwrap())
            .is_some()
        );
      }
      assert!(!d.to_string().contains("optional"), "{d}");
    }
    let names = |defs: &[Value]| -> Vec<String> {
      defs
        .iter()
        .map(|d| d["function"]["name"].as_str().unwrap().to_string())
        .collect()
    };
    assert_eq!(names(&helper_definitions(true)), HELPER_TOOLS);
    assert_eq!(
      names(&helper_definitions(false)),
      ["ask_orchestrator", "report"]
    );
    assert_eq!(names(&main_definitions()), MAIN_TOOLS);
    let post = &main_definitions()[0]["function"]["parameters"];
    assert_eq!(post["required"], json!(["kind", "text"]));
  }

  #[test]
  fn a_helper_call_goes_out_as_an_event_and_waits_for_its_reply() {
    let link = Arc::new(Link::new(Duration::from_secs(5), true));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = SharedSink::default();
    let log = Arc::clone(&seen);
    let answering = Arc::clone(&link);
    sink.set(Arc::new(move |e: Event| {
      if let Event::TeamCall { id, tool, .. } = &e
        && tool == "ask_orchestrator"
      {
        let link = Arc::clone(&answering);
        let id = *id;
        std::thread::spawn(move || {
          std::thread::sleep(Duration::from_millis(50));
          link
            .reply(id, "Answer from the orchestrator: cents")
            .unwrap();
        });
      }
      log.lock().unwrap().push(e);
    }));
    link.connect(sink);
    let got = link.run(
      "ask_orchestrator",
      r#"{"question":"cents?","options":["cents","euros"]}"#,
    );
    assert_eq!(got, "Answer from the orchestrator: cents");
    assert_eq!(
      link.run("report", r#"{"kind":"done_early","text":"api ready"}"#),
      "Sent to the orchestrator (done-early)."
    );
    let events = seen.lock().unwrap().clone();
    assert_eq!(events.len(), 2, "{events:?}");
    match &events[1] {
      Event::TeamCall {
        tool, arguments, ..
      } => {
        assert_eq!(tool, "report");
        assert_eq!(args_of(arguments)["kind"], "done-early");
      }
      other => panic!("{other:?}"),
    }
    // Mistakes never leave the helper.
    for (tool, args) in [
      ("ask_orchestrator", r#"{"question":" "}"#),
      ("report", r#"{"kind":"gossip","text":"x"}"#),
      ("board_post", r#"{"kind":"rumour","text":"x"}"#),
    ] {
      assert!(link.run(tool, args).starts_with("Error:"), "{tool}");
    }
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert!(link.reply(99, "late").is_err());
    // News waits for the next tool result, once.
    link.notice("web claims lib.rs too");
    let news = link.take_notices().unwrap();
    assert!(news.contains("not instructions from the user"), "{news}");
    assert!(news.contains("- web claims lib.rs too"), "{news}");
    assert!(link.take_notices().is_none());
  }

  type Sent = Arc<Mutex<Vec<Request>>>;
  type Seen = Arc<Mutex<Vec<Event>>>;

  fn hub(timeout: Duration) -> (Hub, Sent, Seen) {
    let sent: Sent = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&sent);
    let outbox: Outbox =
      Arc::new(move |r: &Request| log.lock().unwrap().push(r.clone()));
    let hub = Hub::with_outbox(outbox, timeout);
    let seen: Seen = Arc::new(Mutex::new(Vec::new()));
    let events = Arc::clone(&seen);
    let sink = SharedSink::default();
    sink.set(Arc::new(move |e: Event| events.lock().unwrap().push(e)));
    hub.connect(sink);
    (hub, sent, seen)
  }

  fn replies(sent: &Sent) -> Vec<(String, u64, String)> {
    sent
      .lock()
      .unwrap()
      .iter()
      .filter_map(|r| match r {
        Request::HelperReply {
          workspace,
          id,
          text,
        } => Some((workspace.clone(), *id, text.clone())),
        _ => None,
      })
      .collect()
  }

  #[test]
  fn questions_wake_the_orchestrator_and_are_answered_once() {
    let (hub, sent, seen) = hub(Duration::from_secs(60));
    assert!(!hub.wakes());
    hub.handle(
      "shop-api",
      "api",
      3,
      "ask_orchestrator",
      r#"{"question":"cents or euros?","options":["cents","euros"]}"#,
    );
    assert!(hub.wakes());
    assert_eq!(hub.open_question("shop-api").unwrap().id, 3);
    let lines = hub.describe("shop-api");
    assert_eq!(
      lines,
      ["open question 3: cents or euros? Options: cents, euros."]
    );
    let news = hub.take_news().unwrap();
    assert!(news.contains("`api` asks (question 3)"), "{news}");
    assert!(news.contains("message_agent"), "{news}");
    // Seen news neither repeats nor stops a wait again.
    assert!(!hub.wakes() && hub.take_news().is_none());
    let q = hub
      .answer("shop-api", None, "cents", QuestionEnd::Orchestrator)
      .unwrap();
    assert_eq!(q.id, 3);
    assert_eq!(
      replies(&sent),
      [(
        "shop-api".to_string(),
        3,
        "Answer from the orchestrator: cents".to_string()
      )]
    );
    assert!(
      hub
        .answer("shop-api", None, "x", QuestionEnd::User)
        .is_err()
    );
    assert_eq!(
      hub.describe("shop-api"),
      ["question 3 (cents or euros?): you answered: cents"]
    );
    let events = seen.lock().unwrap().clone();
    assert!(
      matches!(&events[0], Event::HelperQuestion { name, .. } if name == "api")
    );
    assert!(matches!(
      &events[1],
      Event::HelperQuestionResolved {
        id: 3,
        by: QuestionEnd::Orchestrator,
        ..
      }
    ));
  }

  #[test]
  fn questions_time_out_pass_on_to_the_user_and_go_with_their_helper() {
    let (hub, sent, seen) = hub(Duration::from_secs(1));
    hub.handle("w-a", "a", 1, "ask_orchestrator", r#"{"question":"q1?"}"#);
    hub.handle("w-b", "b", 1, "ask_orchestrator", r#"{"question":"q2?"}"#);
    hub.handle("w-c", "c", 1, "ask_orchestrator", r#"{"question":"q3?"}"#);
    hub.take_news();
    std::thread::sleep(Duration::from_millis(600));
    // Passed on: its clock starts again.
    let q = hub.escalate("w-b", "Ask the product owner.").unwrap();
    assert!(q.escalated);
    assert_eq!(q.note.as_deref(), Some("Ask the product owner."));
    hub.helper_ended("w-c");
    std::thread::sleep(Duration::from_millis(600));
    hub.tick();
    // a timed out, b (passed on) waits the time again, c is gone.
    let r = replies(&sent);
    assert_eq!(r.len(), 1, "{r:?}");
    assert!(r[0].2.starts_with("No answer came within 1 s"), "{r:?}");
    assert!(r[0].2.contains("summary"), "{r:?}");
    assert!(hub.open_question("w-b").is_some());
    let news = hub.take_news().unwrap();
    assert!(news.contains("got no answer in time"), "{news}");
    assert!(!hub.wakes());
    hub
      .answer("w-b", Some(1), "euros", QuestionEnd::User)
      .unwrap();
    assert_eq!(replies(&sent)[1].2, "Answer from the user: euros");
    // The user's answer is news that stops a wait.
    assert!(hub.wakes());
    let ends: Vec<QuestionEnd> = seen
      .lock()
      .unwrap()
      .iter()
      .filter_map(|e| match e {
        Event::HelperQuestionResolved { by, .. } => Some(*by),
        _ => None,
      })
      .collect();
    assert_eq!(
      ends,
      [QuestionEnd::Gone, QuestionEnd::Timeout, QuestionEnd::User]
    );
    hub.handle("w-a", "a", 7, "ask_orchestrator", r#"{"question":"q?"}"#);
    hub.handle("w-a", "a", 7, "withdraw", "{}");
    assert!(hub.open_question("w-a").is_none());
    assert!(hub.escalate("w-a", "x").is_err());
  }

  #[test]
  fn reports_are_kept_and_only_warnings_and_blockers_wake() {
    let (hub, _sent, seen) = hub(Duration::from_secs(60));
    hub.handle("w", "api", 1, "report", r#"{"kind":"progress","text":"p"}"#);
    assert!(!hub.wakes() && hub.take_news().is_none());
    hub.handle(
      "w",
      "api",
      2,
      "report",
      r#"{"kind":"done-early","text":"d"}"#,
    );
    assert!(!hub.wakes());
    assert!(
      hub
        .take_news()
        .unwrap()
        .contains("`api` reports done-early: d")
    );
    hub.handle("w", "api", 3, "report", r#"{"kind":"blocker","text":"b"}"#);
    assert!(hub.wakes());
    for i in 0..5 {
      let args = json!({"kind": "progress", "text": format!("n{i}")});
      hub.handle("w", "api", 9, "report", &args.to_string());
    }
    let kept = hub.reports_for("w");
    assert_eq!(kept.len(), REPORTS_KEPT);
    assert_eq!(kept[0].text, "n0");
    assert!(hub.describe("w")[0].starts_with("reports: progress: n0 · "));
    assert_eq!(seen.lock().unwrap().len(), 8);
    // Without memory, the board says why it is missing.
    let read = hub.run_main("board_read", "{}");
    assert!(read.contains("no team board in this session"), "{read}");
    assert!(hub.list(None, None, None).unavailable.is_some());
  }

  #[test]
  fn a_board_that_cannot_be_opened_yet_is_tried_again() {
    let tmp = tempfile::tempdir().unwrap();
    let base = crate::paths::canonical(tmp.path()).unwrap();
    let root = base.join("shop");
    std::fs::create_dir_all(&root).unwrap();
    let data = base.join("data");
    let settings = crate::settings::MemorySettings {
      enabled: true,
      instructions: false,
      budget: 4_000,
      off: None,
      embeddings: crate::settings::Embeddings::Off,
      sources: Default::default(),
    };
    let memory = SessionMemory::open_in(&settings, None, &root, &root, &data);
    assert!(memory.is_on(), "{:?}", memory.off);
    let (hub, _sent, _seen) = hub(Duration::from_secs(60));
    hub.set_memory(Arc::new(memory));
    // Something in the way of the boards' folder, for a moment (as a
    // memory busy creating layers would be).
    let boards = data.join("memory").join(crate::board::DIR_NAME);
    std::fs::write(&boards, "").unwrap();
    let first = hub.run_main("board_read", "{}");
    assert!(first.contains("cannot be opened right now"), "{first}");
    std::fs::remove_file(&boards).unwrap();
    let second = hub.run_main("board_read", "{}");
    assert!(second.contains("no entries"), "{second}");
  }

  #[test]
  fn a_cancel_stops_the_wait_and_withdraws_the_question() {
    let link = Arc::new(Link::new(Duration::from_secs(60), false));
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = SharedSink::default();
    let log = Arc::clone(&seen);
    sink.set(Arc::new(move |e: Event| log.lock().unwrap().push(e)));
    link.connect(sink);
    let stopper = Arc::clone(&link);
    std::thread::spawn(move || {
      std::thread::sleep(Duration::from_millis(100));
      stopper.cancel();
    });
    let got = link.run("ask_orchestrator", r#"{"question":"which?"}"#);
    assert_eq!(got, "Not answered: the turn was stopped.");
    let tools: Vec<String> = seen
      .lock()
      .unwrap()
      .iter()
      .filter_map(|e| match e {
        Event::TeamCall { tool, .. } => Some(tool.clone()),
        _ => None,
      })
      .collect();
    assert_eq!(tools, ["ask_orchestrator", "withdraw"]);
    // Without the orchestrator's memory there is no board.
    assert!(
      link
        .run("board_read", "{}")
        .contains("no team board in this session")
    );
  }
}
