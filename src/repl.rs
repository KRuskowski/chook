//! Interactive chat: the input box (see [`crate::tui`]), slash commands,
//! multi-line input, and conversations that are saved after every answer.
//!
//! One-shot questions go through here too, so that `chook "q"` followed by
//! `chook -c "follow-up"` continues the same conversation.

use std::fmt::Display;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anstyle::{AnsiColor, Color, Effects, Reset, Style};
use anyhow::{Result, bail};
use futures_util::FutureExt;
use tokio::task::JoinHandle;

use crate::agent::MAX_ROUNDS;
use crate::chat::{self, Session, Turn, stderr_colors, stdout_colors};
use crate::client::{Client, Message};
use crate::config;
use crate::editor::{self, Edited};
use crate::effort::Effort;
use crate::fun;
use crate::permissions::{Class, Mode, Policy, Source, Subject};
use crate::store::{Conversation, Entry, Store};
use crate::theme;
use crate::tui::{self, Hooks, Item, Picker, Read, Status, Tui};
use crate::ui;

const DIM: Style = Style::new().effects(Effects::DIMMED);
const YELLOW: Style =
  Style::new().fg_color(Some(Color::Ansi(AnsiColor::Yellow)));
const RED: Style = Style::new()
  .fg_color(Some(Color::Ansi(AnsiColor::Red)))
  .effects(Effects::BOLD);
const COMMAND: Style =
  Style::new().fg_color(Some(Color::Ansi(AnsiColor::Cyan)));

const BLOCK: &str = "\"\"\"";

/// How long Tab waits for the model list before giving up for now.
const COMPLETION_WAIT: Duration = Duration::from_secs(5);
/// How long `/model <name>` waits for the list to check the name.
const CHECK_WAIT: Duration = Duration::from_secs(3);
/// `/models` waits this long; a cold gateway can take ~40 s to answer.
const LIST_WAIT: Duration = Duration::from_secs(90);

/// Slash commands for help and completion: name, arguments, description.
const COMMANDS: &[(&str, &str, &str)] = &[
  ("/help", "", "this list"),
  (
    "/model",
    "[name] [effort]",
    "switch the model and its effort (a list without a name: ↑↓ model, \
     ←→ effort)",
  ),
  ("/models", "", "list the provider's models"),
  (
    "/system",
    "[text|off]",
    "show, set or remove the system prompt",
  ),
  (
    "/clear",
    "",
    "start a new conversation (the old one stays saved)",
  ),
  (
    "/resume",
    "[ID]",
    "switch to an earlier conversation (a list without an ID)",
  ),
  (
    "/rename",
    "NAME",
    "give this conversation a name for /resume",
  ),
  ("/retry", "", "drop the last answer and ask again"),
  ("/usage", "", "spend and budget of the key"),
  (
    "/login",
    "[provider]",
    "enter an API key, keep it, and switch to that provider (also /api)",
  ),
  ("/api", "[provider]", ""),
  (
    "/logout",
    "[provider]",
    "remove a stored API key (asks first)",
  ),
  (
    "/save",
    "[file]",
    "save the conversation as a Markdown file",
  ),
  ("/copy", "", "copy the last answer to the clipboard"),
  (
    "/theme",
    "[name]",
    "switch the colour theme (a list without a name)",
  ),
  (
    "/mode",
    "[name]",
    "chat, plan, ask, auto-edit or yolo (a list without a name)",
  ),
  (
    "/permissions",
    "",
    "what the model may do: classes, rules, session settings",
  ),
  (
    "/agent",
    "[on|off]",
    "file tools status; off is /mode chat, on goes back",
  ),
  (
    "/agents",
    "",
    "helper agents of this project and their state",
  ),
  (
    "/merge",
    "NAME",
    "review a helper's changes and merge them into the project",
  ),
  ("/drop", "NAME", "delete a helper's workspace (asks first)"),
  ("/cluck", "", "a chicken fact"),
  ("/exit", "", "leave (also /quit or Ctrl+D)"),
  ("/quit", "", ""),
];

const KEYS: &[(&str, &str)] = &[
  (
    "Alt+Enter",
    "new line (also Shift+Enter where the terminal tells them apart, and \
     Ctrl+J); or start a block with \"\"\" and end it with \"\"\"",
  ),
  (
    "Tab",
    "complete commands, and model names and effort levels after /model",
  ),
  (
    "Left, Right",
    "in the /model list: the effort level of the highlighted model",
  ),
  (
    "Shift+Tab",
    "next mode: auto-edit, ask, plan, chat, yolo (shown in the status line)",
  ),
  (
    "Ctrl+G",
    "edit the input in your text editor ($VISUAL or $EDITOR)",
  ),
  ("Up, Ctrl+R", "earlier input; Ctrl+R searches it"),
  ("Ctrl+C", "clear the box, or stop an answer"),
  ("Ctrl+L", "clear the screen"),
  ("Ctrl+D", "leave"),
];

/// Which conversation a run starts with.
#[derive(Debug, Clone, PartialEq)]
pub enum Start {
  /// A new one.
  New,
  /// The most recently saved one (`-c`).
  Last,
  /// One chosen from a list (`--resume`).
  Pick,
  /// The one saved under this ID (`--resume ID`).
  Id(String),
}

/// Runs the interactive chat. `first` is a question to answer before the
/// first prompt (may be empty). `start` says which conversation to load
/// first. With `interactive` false, answer `first` in the loaded
/// conversation and exit.
pub async fn run(
  session: Session,
  first: String,
  interactive: bool,
  start: Start,
) -> Result<ExitCode> {
  let one_shot = !interactive && !first.trim().is_empty();
  let mut repl = Repl::new(session, &start, one_shot)?;
  if one_shot {
    repl.flush_intro();
    return Ok(match repl.ask_question(first.trim().to_string()).await {
      Asked::Answer => ExitCode::SUCCESS,
      Asked::Partial | Asked::Nothing => ExitCode::from(130),
      Asked::Error(e) => return Err(e),
    });
  }
  repl
    .interact(first.trim().to_string(), start == Start::Pick)
    .await?;
  Ok(ExitCode::SUCCESS)
}

// Input parsing.

#[derive(Debug, PartialEq)]
enum SystemArg {
  Show,
  Off,
  Set(String),
}

#[derive(Debug, PartialEq)]
enum Command {
  Help,
  /// `/model [NAME [LEVEL]]`.
  Model(Option<String>, Option<Effort>),
  /// `/effort [LEVEL]`: a hidden alias; the list of `/model`, or the
  /// level for the current model.
  Effort(Option<Effort>),
  Models,
  System(SystemArg),
  Clear,
  Resume(Option<String>),
  Rename(String),
  Retry,
  Usage,
  Save(Option<String>),
  Copy,
  Agent(Option<bool>),
  Mode(Option<String>),
  Permissions,
  Agents,
  Merge(String),
  Drop(String),
  Login(Option<String>),
  Logout(Option<String>),
  Theme(Option<String>),
  Cluck,
  Egg,
  Exit,
}

#[derive(Debug, PartialEq)]
enum Input {
  Empty,
  /// A message for the model.
  Text(String),
  Command(Command),
  /// A slash command that cannot run; the text says why.
  Invalid(String),
}

/// True unless `input` opens a `"""` block that is not closed yet.
pub(crate) fn input_complete(input: &str) -> bool {
  match input.trim_start().strip_prefix(BLOCK) {
    Some(rest) => rest.trim_end().ends_with(BLOCK),
    None => true,
  }
}

/// The text inside a complete `"""` block, without the quotes and the line
/// breaks right after the opening and before the closing quotes.
fn unwrap_block(input: &str) -> Option<String> {
  let inner = input
    .trim()
    .strip_prefix(BLOCK)?
    .strip_suffix(BLOCK)
    .unwrap_or("");
  let inner = inner.strip_prefix("\r\n").unwrap_or(inner);
  let inner = inner.strip_prefix('\n').unwrap_or(inner);
  let inner = inner.strip_suffix('\n').unwrap_or(inner);
  let inner = inner.strip_suffix('\r').unwrap_or(inner);
  Some(inner.to_string())
}

fn parse_input(line: &str) -> Input {
  if let Some(block) = unwrap_block(line) {
    return if block.trim().is_empty() {
      Input::Empty
    } else {
      Input::Text(block)
    };
  }
  let text = line.trim();
  if text.is_empty() {
    Input::Empty
  } else if let Some(escaped) = text.strip_prefix("//") {
    Input::Text(format!("/{escaped}"))
  } else if text.starts_with('/') {
    parse_command(text)
  } else {
    Input::Text(text.to_string())
  }
}

fn parse_command(text: &str) -> Input {
  let (name, arg) = match text.split_once(char::is_whitespace) {
    Some((name, arg)) => (name, arg.trim()),
    None => (text, ""),
  };
  let arg = (!arg.is_empty()).then(|| arg.to_string());
  let plain = |command| match &arg {
    Some(_) => Input::Invalid(format!("{name} takes no arguments")),
    None => Input::Command(command),
  };
  match name {
    "/help" | "/?" => plain(Command::Help),
    "/model" => {
      let words: Vec<&str> =
        arg.as_deref().unwrap_or("").split_whitespace().collect();
      match words.as_slice() {
        [] => Input::Command(Command::Model(None, None)),
        [name] => Input::Command(Command::Model(Some(name.to_string()), None)),
        [name, level] => match level.parse::<Effort>() {
          Ok(level) => {
            Input::Command(Command::Model(Some(name.to_string()), Some(level)))
          }
          Err(e) => Input::Invalid(e),
        },
        _ => Input::Invalid(
          "use /model, /model NAME or /model NAME LEVEL (e.g. /model \
           gemini-pro high)"
            .into(),
        ),
      }
    }
    // Not in the list: /model does it (←→ in its list).
    "/effort" => match arg.as_deref().map(str::parse::<Effort>) {
      None => Input::Command(Command::Effort(None)),
      Some(Ok(level)) => Input::Command(Command::Effort(Some(level))),
      Some(Err(e)) => Input::Invalid(e),
    },
    "/models" => plain(Command::Models),
    "/system" => Input::Command(Command::System(match arg {
      None => SystemArg::Show,
      Some(a) if a == "off" => SystemArg::Off,
      Some(a) => SystemArg::Set(a),
    })),
    "/clear" | "/new" => plain(Command::Clear),
    "/resume" => match arg {
      Some(a) if a.contains(char::is_whitespace) => Input::Invalid(
        "use /resume, or /resume ID with an ID from chook --resume".into(),
      ),
      arg => Input::Command(Command::Resume(arg)),
    },
    "/rename" => match arg {
      Some(name) => Input::Command(Command::Rename(name)),
      None => Input::Invalid(
        "use /rename NAME, e.g. /rename Parser refactoring".into(),
      ),
    },
    "/retry" => plain(Command::Retry),
    "/usage" => plain(Command::Usage),
    "/save" => Input::Command(Command::Save(arg)),
    "/copy" => plain(Command::Copy),
    "/agent" => match arg.as_deref() {
      None => Input::Command(Command::Agent(None)),
      Some("on") => Input::Command(Command::Agent(Some(true))),
      Some("off") => Input::Command(Command::Agent(Some(false))),
      Some(_) => Input::Invalid("use /agent, /agent on or /agent off".into()),
    },
    "/agents" => plain(Command::Agents),
    "/mode" => Input::Command(Command::Mode(arg)),
    "/permissions" => plain(Command::Permissions),
    "/merge" | "/drop" => match arg {
      Some(a) if !a.contains(char::is_whitespace) => {
        Input::Command(if name == "/merge" {
          Command::Merge(a)
        } else {
          Command::Drop(a)
        })
      }
      _ => Input::Invalid(format!(
        "use {name} NAME with the name of a helper (see /agents)"
      )),
    },
    "/login" | "/api" | "/logout" => match arg {
      Some(a) if a.contains(char::is_whitespace) => Input::Invalid(format!(
        "use {name} or {name} PROVIDER (see chook --providers)"
      )),
      arg if name == "/logout" => Input::Command(Command::Logout(arg)),
      arg => Input::Command(Command::Login(arg)),
    },
    "/theme" => Input::Command(Command::Theme(arg)),
    "/cluck" => plain(Command::Cluck),
    // Not in the list on purpose.
    "/egg" => plain(Command::Egg),
    "/exit" | "/quit" => plain(Command::Exit),
    _ => Input::Invalid(unknown_command(name)),
  }
}

fn unknown_command(name: &str) -> String {
  let close: Vec<&str> = COMMANDS
    .iter()
    .map(|c| c.0)
    .filter(|c| c.starts_with(name) || name.starts_with(c))
    .collect();
  let hint = match close.as_slice() {
    [] => String::new(),
    [one] => format!(" Did you mean {one}?"),
    many => format!(" Did you mean {}?", many.join(" or ")),
  };
  format!(
    "unknown command {name}.{hint} /help lists the commands; to send a \
     message that starts with /, write // instead."
  )
}

/// Completion candidates for `line` with the cursor at `pos`: the position
/// they replace from, and the candidates. `models` is only called when
/// model names are needed.
fn complete_input(
  line: &str,
  pos: usize,
  models: impl FnOnce() -> Vec<String>,
) -> (usize, Vec<String>) {
  let before = &line[..pos];
  if !before.starts_with('/') {
    return (pos, Vec::new());
  }
  let Some((name, rest)) = before.split_once(char::is_whitespace) else {
    let names = COMMANDS
      .iter()
      .map(|c| c.0)
      .filter(|c| c.starts_with(before))
      .map(str::to_string)
      .collect();
    return (0, names);
  };
  let word = rest.trim_start();
  if name != "/model" {
    return (pos, Vec::new());
  }
  if let Some((model, level)) = word.split_once(char::is_whitespace) {
    // `/model NAME l<Tab>`: the levels that model takes.
    let level = level.trim_start();
    if level.contains(char::is_whitespace) {
      return (pos, Vec::new());
    }
    let found = crate::models::info(model)
      .levels
      .iter()
      .map(|l| l.name().to_string())
      .filter(|l| l.starts_with(level))
      .collect();
    return (pos - level.len(), found);
  }
  let all = models();
  let mut found: Vec<String> = all
    .iter()
    .filter(|m| m.starts_with(word))
    .cloned()
    .collect();
  if found.is_empty() {
    // `/model small<Tab>` finds `mistral-small`.
    found = all.into_iter().filter(|m| m.contains(word)).collect();
  }
  (pos - word.len(), found)
}

// The model list, fetched once in the background on first use.

enum ModelState {
  Idle,
  Loading(JoinHandle<Result<Vec<String>, String>>),
  Ready(Vec<String>),
  Failed(String),
}

struct Models {
  client: Mutex<Client>,
  state: Mutex<ModelState>,
}

impl Models {
  fn new(client: Client) -> Models {
    Models {
      client: Mutex::new(client),
      state: Mutex::new(ModelState::Idle),
    }
  }

  /// Forgets the list and asks `client` from now on (after /login).
  fn reset(&self, client: Client) {
    *self.client.lock().unwrap() = client;
    if let ModelState::Loading(handle) =
      std::mem::replace(&mut *self.state.lock().unwrap(), ModelState::Idle)
    {
      handle.abort();
    }
  }

  /// The provider's models. Starts the request on first use and waits up
  /// to `wait` for it; a request still running is kept for the next call.
  /// After a failure, only `retry` asks again.
  async fn get(
    &self,
    wait: Duration,
    retry: bool,
  ) -> Result<Vec<String>, String> {
    let mut handle = {
      let mut state = self.state.lock().unwrap();
      match std::mem::replace(&mut *state, ModelState::Idle) {
        ModelState::Ready(names) => {
          *state = ModelState::Ready(names.clone());
          return Ok(names);
        }
        ModelState::Failed(e) if !retry => {
          *state = ModelState::Failed(e.clone());
          return Err(e);
        }
        ModelState::Loading(handle) => handle,
        ModelState::Idle | ModelState::Failed(_) => {
          let client = self.client.lock().unwrap().clone();
          tokio::spawn(async move {
            client.models().await.map_err(|e| format!("{e:#}"))
          })
        }
      }
    };
    let result = match tokio::time::timeout(wait, &mut handle).await {
      Ok(Ok(result)) => result,
      Ok(Err(e)) => Err(format!("cannot list models: {e}")),
      Err(_) => {
        *self.state.lock().unwrap() = ModelState::Loading(handle);
        return Err("the provider has not sent its model list yet".into());
      }
    };
    *self.state.lock().unwrap() = match &result {
      Ok(names) => ModelState::Ready(names.clone()),
      Err(e) => ModelState::Failed(e.clone()),
    };
    result
  }

  /// Starts the request unless the list is there (or failed, unless
  /// `retry`), without waiting.
  fn start(&self, retry: bool) {
    let mut state = self.state.lock().unwrap();
    let start = match &*state {
      ModelState::Idle => true,
      ModelState::Failed(_) => retry,
      ModelState::Loading(_) | ModelState::Ready(_) => false,
    };
    if start {
      let client = self.client.lock().unwrap().clone();
      *state = ModelState::Loading(tokio::spawn(async move {
        client.models().await.map_err(|e| format!("{e:#}"))
      }));
    }
  }

  /// The list, or the error, once the request has finished; never waits.
  fn poll(&self) -> Option<Result<Vec<String>, String>> {
    let mut state = self.state.lock().unwrap();
    let result = match &mut *state {
      ModelState::Ready(names) => return Some(Ok(names.clone())),
      ModelState::Failed(e) => return Some(Err(e.clone())),
      ModelState::Idle => return None,
      ModelState::Loading(handle) => match handle.now_or_never()? {
        Ok(result) => result,
        Err(e) => Err(format!("cannot list models: {e}")),
      },
    };
    *state = match &result {
      Ok(names) => ModelState::Ready(names.clone()),
      Err(e) => ModelState::Failed(e.clone()),
    };
    Some(result)
  }
}

// Output helpers. Status messages go to stderr; answers and lists that were
// asked for go to stdout.

fn styled(style: Style, text: impl Display) {
  ui::eline(style, &text.to_string());
}

fn note(text: impl Display) {
  styled(DIM, text);
}

fn warn(text: impl Display) {
  styled(YELLOW, text);
}

fn print_error(e: &anyhow::Error) {
  let label = ui::paint(RED, "error:", stderr_colors());
  ui::eprint_text(&format!("{label} {e:#}"));
}

/// Runs `fut` unless Ctrl+C comes first.
async fn cancellable<T>(fut: impl Future<Output = T>) -> Option<T> {
  tokio::select! {
    v = fut => Some(v),
    _ = tokio::signal::ctrl_c() => None,
  }
}

fn preview(text: &str, max: usize) -> String {
  let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
  let line = line.trim();
  match line.char_indices().nth(max) {
    Some((i, _)) => format!("{}…", &line[..i]),
    None if text.trim().lines().count() > 1 => format!("{line} …"),
    None => line.to_string(),
  }
}

/// Why the answer loop ended.
enum End {
  Answer,
  /// Ctrl+C.
  Stopped,
  /// `quit` at an approval prompt.
  Quit,
  /// [`MAX_ROUNDS`] reached.
  Rounds,
}

/// What became of a question.
enum Asked {
  Answer,
  /// Stopped with Ctrl+C after part of the answer arrived; kept.
  Partial,
  /// Stopped with Ctrl+C before anything arrived; nothing kept.
  Nothing,
  Error(anyhow::Error),
}

struct Repl {
  session: Session,
  conv: Conversation,
  store: Option<Store>,
  models: Arc<Models>,
  /// Created on first /copy and kept: on Wayland the copied text lives
  /// only as long as this object.
  clipboard: Option<arboard::Clipboard>,
  save_warned: bool,
  /// Answer one question and exit (no line editor, no /commands).
  one_shot: bool,
  /// Text to put on the next input line (a question that got no answer).
  prefill: String,
  /// The input box (interactive chat only).
  tui: Option<Tui>,
  /// What this session's answers cost, when the provider says.
  session_cost: Option<f64>,
  /// Spend and budget of the key from the last answer's headers.
  budget: crate::client::Budget,
  /// Tokens and time of the last answer, for the status line.
  last: Option<String>,
  /// Notes for the start of the session (agent mode, the recap of a
  /// continued conversation), printed under the banner.
  intro: Vec<String>,
}

/// What came of the list of saved conversations.
enum Resumed {
  Chosen(String),
  Cancelled,
  /// There are none.
  Empty,
}

impl Repl {
  fn new(mut session: Session, start: &Start, one_shot: bool) -> Result<Repl> {
    let store = Store::open();
    let mut intro = Vec::new();
    if let Some(agent) = &session.agent {
      // A one-shot answer gets a word only when something is unusual,
      // and none with -q; the chat shows the whole line, and so does a
      // helper, whose log keeps it.
      if !one_shot || crate::helpers::is_helper() {
        intro.push(agent.status());
        intro.extend(agent.broad_root_note());
      } else if !session.turn.quiet {
        intro.extend(agent.notable_status());
      }
    }
    let loaded = match start {
      Start::New => None,
      Start::Pick if one_shot => bail!(
        "--resume without an ID opens a list; for a single question give \
         the ID: chook --resume ID \"question\" (chook --resume | cat \
         lists the IDs)"
      ),
      Start::Pick => None,
      Start::Last => {
        let last = match &store {
          Some(store) => store.load_last()?,
          None => None,
        };
        if last.is_none() {
          if one_shot {
            bail!("there is no saved conversation to continue");
          }
          intro.push("no saved conversation yet; starting a new one".into());
        }
        last
      }
      Start::Id(id) => match &store {
        Some(store) => Some(store.load(id)?),
        None => bail!("this system has no data folder for conversations"),
      },
    };
    let conv = match loaded {
      Some(mut conv) => {
        intro.extend(adopt(&mut session, &mut conv));
        if !one_shot {
          intro.extend(recap(&conv, &session));
        }
        conv
      }
      None => fresh_conversation(&session),
    };
    session.fit_effort();
    let models = Arc::new(Models::new(session.client.clone()));
    Ok(Repl {
      session,
      conv,
      store,
      models,
      clipboard: None,
      save_warned: false,
      one_shot,
      prefill: String::new(),
      tui: None,
      session_cost: None,
      budget: crate::client::Budget::default(),
      last: None,
      intro,
    })
  }

  /// Prints the notes for the start of the session.
  fn flush_intro(&mut self) {
    for line in std::mem::take(&mut self.intro) {
      note(line);
    }
  }

  /// What the status line under the input box shows.
  fn status(&self) -> Status {
    let mode = match &self.session.agent {
      None => Mode::Chat.name().to_string(),
      Some(a) => a.mode().name().to_string(),
    };
    Status {
      model: self.session.model.clone(),
      effort: self.session.effort,
      provider: self.session.provider.name.clone(),
      mode,
      helpers: self.running_helpers(),
      spend: self.budget.spend,
      budget: self.budget.max,
      session_cost: self.session_cost,
      fun: fun::enabled(),
      last: self.last.clone(),
    }
  }

  /// Helper agents of this session that are queued or running.
  fn running_helpers(&self) -> usize {
    match &self.session.agent {
      Some(agent) => agent.helpers.as_ref().map_or(0, |h| h.busy().len()),
      None => 0,
    }
  }

  /// Notes the cost and budget of an answer for the status line.
  fn account(&mut self, total: &Turn) {
    if let Some(cost) = total.cost {
      *self.session_cost.get_or_insert(0.0) += cost;
    }
    if !total.interrupted {
      self.last = Some(chat::last_text(total));
    }
    if let (Some(spend), Some(max)) = (total.budget.spend, total.budget.max) {
      self.budget = crate::client::Budget {
        spend: Some(spend + total.cost.unwrap_or(0.0)),
        max: Some(max),
      };
    }
  }

  fn save(&mut self) {
    let Some(store) = &self.store else { return };
    self.conv.model = self.session.model.clone();
    if let Err(e) = store.save(&mut self.conv)
      && !self.save_warned
    {
      warn(format!("cannot save the conversation: {e:#}"));
      self.save_warned = true;
    }
  }

  /// The request for the next round: with tools, the agent's instructions
  /// go in front of the system prompt; without, earlier tool calls are sent
  /// as plain text.
  fn request(&self, with_tools: bool) -> Vec<Message> {
    if !with_tools {
      return self.conv.request_without_tools();
    }
    let mut request = self.conv.request();
    let prompt = match &self.session.agent {
      Some(agent) => agent.system_prompt(),
      None => return request,
    };
    match request.first_mut() {
      Some(first) if first.role == "system" => {
        first.content = format!("{prompt}\n\n{}", first.content);
      }
      _ => request.insert(0, Message::new("system", prompt)),
    }
    request
  }

  /// Sends the conversation, which ends with a question, and records the
  /// answer. In agent mode this is a loop: as long as the model calls
  /// tools, they run and their results go back to the model. Whatever
  /// happened before a stop or an error stays in the conversation.
  async fn ask(&mut self) -> Asked {
    let start = self.conv.messages.len();
    let mut total: Option<Turn> = None;
    let mut rounds = 0;
    let end = loop {
      let tools = self.session.agent.as_ref().and_then(|a| a.tools());
      let request = self.request(tools.is_some());
      let mut turn =
        match chat::run_turn(&self.session, &request, tools.as_ref()).await {
          Ok(turn) => turn,
          Err(e) => break Err(e),
        };
      // Some gateways drop streamed tool calls now and then (seen with
      // gpt-oss behind LiteLLM): the stream ends with neither text nor a
      // call. Asking once more without streaming gets the call. (The
      // Claude API ends every stream explicitly, so not there.)
      if tools.is_some()
        && self.session.provider.protocol == crate::config::Protocol::OpenAi
        && !turn.interrupted
        && turn.content.trim().is_empty()
        && turn.tool_calls.is_empty()
      {
        let mut whole = self.session.request_options();
        whole.whole = true;
        let again =
          chat::run_turn_with(&self.session, &request, tools.as_ref(), &whole)
            .await;
        match again {
          Ok(again) => {
            let mut first = std::mem::replace(&mut turn, again);
            first.elapsed = std::time::Duration::ZERO;
            match &mut total {
              Some(t) => t.add(&first),
              None => total = Some(first),
            }
          }
          Err(e) => break Err(e),
        }
      }
      match &mut total {
        Some(t) => t.add(&turn),
        None => total = Some(turn.clone()),
      }
      let model = self.session.model.clone();
      if turn.interrupted || turn.tool_calls.is_empty() {
        if !turn.content.trim().is_empty() || !turn.interrupted {
          let entry = Entry::assistant(turn.content, &model, turn.interrupted)
            .with_blocks(turn.blocks);
          self.conv.messages.push(entry);
        }
        break Ok(if turn.interrupted {
          End::Stopped
        } else {
          End::Answer
        });
      }
      let calls = turn.tool_calls;
      self.conv.messages.push(
        Entry::tool_calls(turn.content, &model, calls.clone())
          .with_blocks(turn.blocks),
      );
      let ran = match self
        .session
        .agent
        .as_mut()
        .filter(|a| a.mode() != Mode::Chat)
      {
        Some(agent) => tokio::task::block_in_place(|| agent.run_calls(&calls)),
        None => crate::agent::Ran {
          results: calls
            .iter()
            .map(|c| {
              (
                c.id.clone(),
                "Not run: file tools are switched off in this session."
                  .to_string(),
              )
            })
            .collect(),
          stopped: false,
          failed: Vec::new(),
        },
      };
      for (id, result) in ran.results {
        let failed = ran.failed.contains(&id);
        self
          .conv
          .messages
          .push(Entry::tool_result(&id, result).failed(failed));
      }
      self.save();
      if ran.stopped {
        break Ok(End::Quit);
      }
      rounds += 1;
      if rounds >= MAX_ROUNDS {
        break Ok(End::Rounds);
      }
    };
    let added = self.conv.messages.len() > start;
    if let Some(total) = &total
      && (added || total.interrupted)
    {
      use crate::config::FooterMode;
      match (chat::footer_mode(), self.tui.is_some()) {
        (FooterMode::Always, _) | (FooterMode::Oneshot, false) => {
          chat::print_footer(&self.session, total)
        }
        (_, true) if total.interrupted => chat::print_stopped(&self.session),
        _ => {}
      }
      self.account(total);
    }
    if added {
      self.save();
    }
    let continues = if self.one_shot {
      "chook -c continues"
    } else {
      "/retry asks again"
    };
    match end {
      Ok(End::Answer) => Asked::Answer,
      Ok(End::Stopped) if !added => Asked::Nothing,
      Ok(End::Stopped) => {
        note(if self.one_shot {
          "answer stopped; what happened so far was saved (chook -c \
           continues)"
        } else {
          "answer stopped; what happened so far stays in the conversation \
           (/retry asks again)"
        });
        Asked::Partial
      }
      Ok(End::Quit) => {
        note(format!(
          "stopped at your request; the conversation so far is kept \
           ({continues})"
        ));
        Asked::Partial
      }
      Ok(End::Rounds) => {
        warn(format!(
          "stopped after {MAX_ROUNDS} rounds of tool calls without a final \
           answer; say \"continue\" to let the model go on"
        ));
        Asked::Answer
      }
      Err(e) => Asked::Error(e),
    }
  }

  /// Asks a new question. Without an answer, the question is taken back
  /// out of the conversation and offered again on the next input line.
  async fn ask_question(&mut self, text: String) -> Asked {
    // The first question names the conversation, unless /rename did.
    let titled = self.conv.title.is_none()
      && !self.conv.messages.iter().any(|e| e.role == "user");
    if titled {
      self.conv.title = Some(crate::store::title_from(&text));
    }
    self.conv.messages.push(Entry::user(text.clone()));
    let asked_at = self.conv.messages.len();
    let asked = self.ask().await;
    // After tool calls, an error leaves the rounds so far in place.
    if matches!(asked, Asked::Nothing | Asked::Error(_))
      && self.conv.messages.len() == asked_at
    {
      self.conv.messages.pop();
      if titled {
        self.conv.title = None;
      }
      self.prefill = text;
      if matches!(asked, Asked::Nothing) {
        note("stopped before the answer began; the question was not kept");
      }
    }
    asked
  }

  /// The chat: the splash, the notes for the start, `first` (if any),
  /// then one input after the other. With `pick`, the list of saved
  /// conversations comes first; Esc there leaves.
  async fn interact(&mut self, first: String, pick: bool) -> Result<()> {
    let stdin_tty = std::io::IsTerminal::is_terminal(&std::io::stdin());
    if !(stdin_tty && ui::stdout_layout()) {
      self.flush_intro();
      if !first.is_empty() {
        self.handle(Input::Text(first)).await;
      }
      return self.interact_plain().await;
    }
    let history = self.store.as_ref().map(|s| s.root().join("history.txt"));
    let mut tui = Tui::new(history);
    if pick {
      self.tui = Some(tui);
      match self.pick_conversation(true) {
        Resumed::Cancelled => {
          self.tui = None;
          return Ok(());
        }
        Resumed::Empty => self
          .intro
          .push("no saved conversations yet; starting a new one".into()),
        Resumed::Chosen(id) => match self.resume(&id) {
          Ok(lines) => self.intro.extend(lines),
          Err(e) => {
            self.tui = None;
            return Err(e);
          }
        },
      }
      tui = self.tui.take().expect("set above");
      tokio::task::block_in_place(|| tui.suspend())?;
    }
    let details = format!(
      "{} via {} · /help for commands · Ctrl+D to leave",
      self.session.model, self.session.provider.name
    );
    let kept = tokio::task::block_in_place(|| tui.splash(&details))?;
    if self.prefill.is_empty() {
      self.prefill = kept;
    }
    self.flush_intro();
    self.tui = Some(tui);
    if !first.is_empty() {
      ui::echo(&first);
      self.handle(Input::Text(first)).await;
    }
    loop {
      // Helpers that finished while the last answer streamed in.
      crate::anim::background_flush();
      let prefill = std::mem::take(&mut self.prefill);
      let read = self
        .with_tui(|tui, hooks| tui.read(&prefill, hooks))
        .expect("the input box is set up")?;
      let line = match read {
        Read::Line(line) => line,
        Read::Eof => break,
        Read::Editor(text) => {
          tui::set_echo(true);
          self.prefill = self.open_editor(text);
          continue;
        }
      };
      let input = parse_input(&line);
      if !matches!(input, Input::Empty) {
        ui::echo(line.trim_end());
      }
      if !self.handle(input).await {
        break;
      }
    }
    self.tui = None;
    Ok(())
  }

  /// Without a terminal (`chook -i` with redirected input or output): one
  /// message per line, no input box.
  async fn interact_plain(&mut self) -> Result<()> {
    note(format!(
      "chatting with {} via {} · one message per line · Ctrl+D to leave",
      self.session.model, self.session.provider.name
    ));
    let mut pending = String::new();
    loop {
      let mut line = String::new();
      let n =
        tokio::task::block_in_place(|| std::io::stdin().read_line(&mut line))?;
      if n == 0 {
        break;
      }
      pending.push_str(&line);
      if !input_complete(pending.trim_end_matches(['\n', '\r'])) {
        continue;
      }
      let text = std::mem::take(&mut pending);
      let input = parse_input(text.trim_end_matches(['\n', '\r']));
      if !self.handle(input).await {
        break;
      }
    }
    Ok(())
  }

  /// Acts on what the user sent; false to leave.
  async fn handle(&mut self, input: Input) -> bool {
    match input {
      Input::Empty => {}
      Input::Text(text) => match self.ask_question(text).await {
        Asked::Answer => self.mascot(true),
        Asked::Error(e) => {
          print_error(&e);
          self.mascot(false);
        }
        Asked::Partial | Asked::Nothing => {}
      },
      Input::Command(Command::Exit) => return false,
      Input::Command(command) => self.command(command).await,
      Input::Invalid(msg) => warn(msg),
    }
    true
  }

  /// The mascot cheers (true) or gets dizzy (false).
  fn mascot(&mut self, happy: bool) {
    if let Some(tui) = &mut self.tui {
      if happy {
        tui.cheer();
      } else {
        tui.stumble();
      }
    }
  }

  /// Runs `f` with the input box and what it needs from the chat; None
  /// without an input box. Blocking inside is fine.
  fn with_tui<R>(
    &mut self,
    f: impl FnOnce(&mut Tui, &Hooks) -> R,
  ) -> Option<R> {
    let mut tui = self.tui.take()?;
    let result = {
      let models = self.models.clone();
      let complete = move |line: &str, pos: usize| {
        complete_input(line, pos, || {
          // Inside block_in_place, where blocking on the runtime is fine.
          tokio::runtime::Handle::current()
            .block_on(models.get(COMPLETION_WAIT, false))
            .unwrap_or_default()
        })
      };
      let status = || self.status();
      let cycle_mode = || self.cycle_mode();
      let pending = crate::anim::background_pending;
      let print_pending = crate::anim::background_flush;
      let hooks = Hooks {
        status: &status,
        complete: &complete,
        sendable: input_complete,
        pending: &pending,
        print_pending: &print_pending,
        cycle_mode: &cycle_mode,
      };
      tokio::task::block_in_place(|| f(&mut tui, &hooks))
    };
    self.tui = Some(tui);
    Some(result)
  }

  /// `/model` without a name: a list of models to choose from, ←/→
  /// changing the effort of the highlighted one.
  async fn pick_model(&mut self) {
    self.models.start(true);
    let mut picker =
      Picker::new("Select a model", "models", Some(&self.session.model));
    picker.custom = true;
    picker.models = true;
    picker.label =
      Some("↑↓ model · ←→ effort · Enter select · Esc cancel".to_string());
    let models = self.models.clone();
    let current = self.session.model.clone();
    let (effort, wanted) = (self.session.effort, self.session.effort_wanted);
    let mut load = move || {
      models
        .poll()
        .map(|r| r.map(|names| model_items(&names, &current, effort, wanted)))
    };
    let chosen =
      self.with_tui(|tui, hooks| tui.pick_effort(picker, &mut load, hooks));
    match chosen {
      None => {
        let effort = self
          .session
          .effort
          .map(|e| format!(" at effort {e}"))
          .unwrap_or_default();
        ui::print_text(
          &format!(
            "{}{effort} (provider {})",
            self.session.model, self.session.provider.name
          ),
          "",
        )
      }
      Some(Ok(Some((name, effort)))) => self.apply_model(name, effort).await,
      Some(Ok(None)) => note(format!("still using {}", self.describe_model())),
      Some(Err(e)) => print_error(&e.into()),
    }
  }

  /// The model with its effort: `gemini-pro at effort high`.
  fn describe_model(&self) -> String {
    match self.session.effort {
      Some(e) => format!("{} at effort {e}", self.session.model),
      None => self.session.model.clone(),
    }
  }

  /// `/model NAME [LEVEL]`. A level alone (`/model high`) is a mistake
  /// unless a model has that name.
  async fn model_command(&mut self, name: String, effort: Option<Effort>) {
    if effort.is_none()
      && name.parse::<Effort>().is_ok()
      && name != self.session.model
      && !self
        .models
        .get(CHECK_WAIT, false)
        .await
        .is_ok_and(|names| names.contains(&name))
    {
      warn(format!(
        "{name} is an effort level, not a model; use /model {} {name} for \
         the current model, or /model and ←→ in the list",
        self.session.model
      ));
      return;
    }
    self.apply_model(name, effort).await;
  }

  /// Switches to `name` (if it is another model) and sets the effort:
  /// `effort` if given, else the level in use fitted to the new model.
  async fn apply_model(&mut self, name: String, effort: Option<Effort>) {
    if name != self.session.model {
      self.switch_model(name, effort).await;
    } else if let Some(level) = effort {
      self.set_effort(level);
    } else {
      note(format!("already using {}", self.describe_model()));
    }
  }

  /// The effort for the current model, moved to a level it takes.
  fn set_effort(&mut self, level: Effort) {
    let model = self.session.model.clone();
    let levels = crate::models::info(&model).levels;
    match Effort::clamp(level, &levels) {
      None => {
        self.session.effort = None;
        note(format!(
          "{model} has no effort setting known to chook; nothing is sent \
           (a [models] section in the config file can add one)"
        ));
      }
      Some(fitted) => {
        self.session.effort = Some(fitted);
        if fitted == level {
          note(format!("{model} at effort {fitted}"));
        } else {
          note(format!(
            "{model} does not take {level}; using {fitted} (it takes {})",
            crate::effort::letters(&levels)
          ));
        }
      }
    }
  }

  /// `/resume` and `/resume ID`.
  fn resume_command(&mut self, id: Option<String>) {
    let id = match id {
      Some(id) => id,
      None if self.tui.is_none() => {
        self.print_conversations();
        return;
      }
      None => match self.pick_conversation(false) {
        Resumed::Chosen(id) => id,
        Resumed::Cancelled => {
          note("still in this conversation");
          return;
        }
        Resumed::Empty => {
          note("no saved conversations yet");
          return;
        }
      },
    };
    if self.conv.id.as_deref() == Some(id.as_str()) {
      note("already in this conversation");
      return;
    }
    match self.resume(&id) {
      Ok(lines) => lines.into_iter().for_each(note),
      Err(e) => print_error(&e),
    }
  }

  /// The saved conversations as text (`/resume` without the input box).
  fn print_conversations(&self) {
    let list = match self.store.as_ref().map(Store::list) {
      Some(Ok(list)) => list,
      Some(Err(e)) => return print_error(&e),
      None => return note("this system has no data folder"),
    };
    if list.is_empty() {
      return note("no saved conversations yet");
    }
    let now = chrono::Local::now();
    for s in list {
      ui::print_text(&format!("{}  {}  {}", s.id, s.title, s.details(now)), "");
    }
    note("/resume ID switches to one of them");
  }

  /// The list of saved conversations, newest first; filtered by typing.
  fn pick_conversation(&mut self, at_start: bool) -> Resumed {
    let list = match self.store.as_ref().map(Store::list) {
      Some(Ok(list)) => list,
      Some(Err(e)) => {
        print_error(&e);
        return Resumed::Empty;
      }
      None => return Resumed::Empty,
    };
    if list.is_empty() {
      return Resumed::Empty;
    }
    let mut picker = Picker::new(
      "Resume a conversation",
      "by title or folder",
      self.conv.id.as_deref(),
    );
    picker.label = Some(
      if at_start {
        "↑↓ choose · Enter resume · Esc leave"
      } else {
        "↑↓ choose · Enter resume · Esc cancel"
      }
      .to_string(),
    );
    picker.set_items(resume_items(&list, chrono::Local::now()));
    let mut load = || None;
    match self.with_tui(|tui, hooks| tui.pick(picker, &mut load, hooks)) {
      Some(Ok(Some(id))) => Resumed::Chosen(id),
      Some(Ok(None)) | None => Resumed::Cancelled,
      Some(Err(e)) => {
        print_error(&e.into());
        Resumed::Cancelled
      }
    }
  }

  /// Makes the saved conversation `id` the current one; the current one
  /// stays saved. Returns the notes to show (the recap).
  fn resume(&mut self, id: &str) -> Result<Vec<String>> {
    let Some(store) = &self.store else {
      bail!("this system has no data folder for conversations");
    };
    let mut conv = store.load(id)?;
    if !self.conv.messages.is_empty() {
      self.save();
    }
    let mut lines = adopt(&mut self.session, &mut conv);
    self.session.fit_effort();
    lines.extend(recap(&conv, &self.session));
    self.conv = conv;
    Ok(lines)
  }

  /// `/rename NAME`.
  fn rename(&mut self, name: String) {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    self.conv.title = Some(name.clone());
    if self.conv.messages.is_empty() {
      note(format!(
        "this conversation will be listed as “{name}” once it is saved \
         after the first answer"
      ));
      return;
    }
    self.save();
    note(format!("renamed to “{name}”"));
  }

  /// `/theme` and `/theme NAME`.
  fn theme(&mut self, name: Option<String>) {
    let name = match name {
      Some(name) => name,
      None => {
        let mut picker =
          Picker::new("Choose a theme", "themes", Some(&theme::active_name()));
        picker.set_items(
          theme::choices()
            .iter()
            .map(|(name, about)| Item::new(name, about))
            .collect(),
        );
        let mut load = || None;
        match self.with_tui(|tui, hooks| tui.pick(picker, &mut load, hooks)) {
          Some(Ok(Some(name))) => name,
          Some(Ok(None)) => {
            note(format!("still using {}", theme::active_name()));
            return;
          }
          Some(Err(e)) => {
            print_error(&e.into());
            return;
          }
          None => {
            ui::print_text(&theme::active_name(), "");
            return;
          }
        }
      }
    };
    match theme::switch(&name) {
      Ok(()) => note(format!(
        "now using the theme {}; answers from here on are in its colours",
        theme::active_name()
      )),
      Err(e) => print_error(&e),
    }
  }

  async fn command(&mut self, command: Command) {
    match command {
      Command::Help => print_help(),
      Command::Model(None, _) | Command::Effort(None) => {
        self.pick_model().await
      }
      Command::Model(Some(name), effort) => {
        self.model_command(name, effort).await
      }
      Command::Effort(Some(level)) => self.set_effort(level),
      Command::Models => self.list_models().await,
      Command::System(arg) => self.system(arg),
      Command::Clear => {
        let system = self.conv.system.clone();
        self.conv = fresh_conversation(&self.session);
        self.conv.system = system;
        note("new conversation");
      }
      Command::Resume(id) => self.resume_command(id),
      Command::Rename(name) => self.rename(name),
      Command::Retry => self.retry().await,
      Command::Usage => {
        let usage = chat::print_usage(&self.session.client);
        if let Some(Err(e)) = cancellable(usage).await {
          print_error(&e);
        }
      }
      Command::Save(file) => self.save_markdown(file),
      Command::Copy => self.copy(),
      Command::Agent(on) => self.agent(on),
      Command::Mode(name) => self.mode(name),
      Command::Permissions => self.permissions(),
      Command::Agents => self.agents(),
      Command::Merge(name) => self.merge(name),
      Command::Drop(name) => self.drop_helper(name),
      Command::Login(name) => self.login(name).await,
      Command::Logout(name) => self.logout(name),
      Command::Theme(name) => self.theme(name),
      Command::Cluck => {
        let t = theme::current();
        let colors = stdout_colors();
        let face = ui::paint(t.inline_code, &fun::face(colors), colors);
        let fact = ui::paint(t.quote, fun::cluck(), colors);
        ui::print_text(&format!("{face} {fact}"), "    ");
      }
      Command::Egg => ui::print_text(fun::egg(), ""),
      Command::Exit => {}
    }
  }

  /// Switches to the model `name`, with the effort `wanted` (else the
  /// level in use) fitted to it; one note says what happened.
  async fn switch_model(&mut self, name: String, wanted: Option<Effort>) {
    if let Ok(names) = self.models.get(CHECK_WAIT, false).await
      && !names.contains(&name)
    {
      warn(format!(
        "{name} is not in the provider's model list; if the next answer \
         fails, see /models"
      ));
    }
    let before = self.session.effort;
    self.session.model = name;
    if wanted.is_some() {
      self.session.effort = wanted;
    }
    self.session.fit_effort();
    let effort = match (wanted.or(before), self.session.effort) {
      (Some(_), None) => " (it has no effort setting; none is sent)".into(),
      (Some(asked), Some(e)) if wanted.is_some() && asked != e => {
        format!(" at effort {e} (it does not take {asked})")
      }
      (_, Some(e)) => format!(" at effort {e}"),
      (None, None) => String::new(),
    };
    if self.conv.messages.is_empty() {
      note(format!("now using {}{effort}", self.session.model));
    } else {
      note(format!(
        "now using {}{effort}; the conversation so far goes with the next \
         question",
        self.session.model
      ));
    }
  }

  async fn list_models(&mut self) {
    match cancellable(self.models.get(LIST_WAIT, true)).await {
      Some(Ok(names)) if names.is_empty() => {
        note("the provider lists no models")
      }
      Some(Ok(names)) => {
        for name in names {
          let mark = if name == self.session.model { "*" } else { " " };
          ui::print_text(&format!("{mark} {name}"), "  ");
        }
      }
      Some(Err(e)) => warn(e),
      None => {}
    }
  }

  fn system(&mut self, arg: SystemArg) {
    match arg {
      SystemArg::Show => match &self.conv.system {
        Some(text) => ui::print_text(text, ""),
        None => note("no system prompt"),
      },
      SystemArg::Off => {
        self.conv.system = None;
        note("system prompt removed");
      }
      SystemArg::Set(text) => {
        self.conv.system = Some(text);
        note("system prompt set; it applies from the next answer on");
      }
    }
  }

  async fn retry(&mut self) {
    // Everything after the last question: the answer, and in agent mode
    // the tool calls that led to it. Files already changed stay changed.
    let last_question =
      self.conv.messages.iter().rposition(|e| e.role == "user");
    let Some(question) =
      last_question.filter(|&i| i + 1 < self.conv.messages.len())
    else {
      note("nothing to retry yet");
      return;
    };
    let old = self.conv.messages.split_off(question + 1);
    match self.ask().await {
      Asked::Answer | Asked::Partial => {}
      Asked::Nothing => {
        self.conv.messages.extend(old);
        note("stopped before the new answer began; the old one is kept");
      }
      Asked::Error(e) => {
        if self.conv.messages.len() == question + 1 {
          self.conv.messages.extend(old);
        }
        print_error(&e);
      }
    }
  }

  /// True while the kernel lock of agent mode is on: the config folder
  /// cannot be written then.
  fn locked(&self) -> bool {
    self.session.agent.as_ref().is_some_and(|a| a.lock.active())
  }

  /// `/login [provider]` and `/api`: runs the login flow between two
  /// input lines, then continues the conversation with the new provider.
  async fn login(&mut self, wanted: Option<String>) {
    let file = match config::current_or_first_file_config() {
      Ok(file) => file,
      Err(e) => return print_error(&e),
    };
    let saver = self.session.agent.as_ref().and_then(|a| a.login_saver());
    let env = crate::login::Env::system(&file, self.locked()).with_saver(saver);
    let watch = crate::login::watch_ctrl_c(false);
    let result = {
      let mut ui = ChatPrompter { repl: self };
      crate::login::login(&file, wanted.as_deref(), &mut ui, &env).await
    };
    watch.abort();
    match result {
      Ok(Some(done)) => self.switch_provider(done.provider),
      Ok(None) => note("nothing was changed"),
      Err(e) => print_error(&e),
    }
  }

  /// Continues the conversation with `provider` and its key.
  fn switch_provider(&mut self, provider: config::Provider) {
    let client = match Client::new(&provider) {
      Ok(client) => client,
      Err(e) => return print_error(&e),
    };
    self.models.reset(client.clone());
    self.session.client = client;
    match &provider.model {
      Some(model) => self.session.model = model.clone(),
      None => warn(format!(
        "{} has no default model; still using the name {} (pick one with \
         /model, /models lists them)",
        provider.name, self.session.model
      )),
    }
    self.conv.provider = provider.name.clone();
    self.session.provider = provider;
    note(format!(
      "now chatting with {} via {}",
      self.session.model, self.session.provider.name
    ));
  }

  /// `/logout [provider]`.
  fn logout(&mut self, wanted: Option<String>) {
    let file = match config::current_or_first_file_config() {
      Ok(file) => file,
      Err(e) => return print_error(&e),
    };
    let env = crate::login::Env::system(&file, self.locked());
    let current = self.session.provider.name.clone();
    let removed = {
      let mut ui = ChatPrompter { repl: self };
      tokio::task::block_in_place(|| {
        crate::login::logout(&file, wanted.as_deref(), &mut ui, &env, true)
      })
    };
    match removed {
      Ok(true) if wanted.as_deref() == Some(current.as_str()) => {
        note("this chat keeps using the key until you leave")
      }
      Ok(_) => {}
      Err(e) => print_error(&e),
    }
  }

  /// What a chat without file tools says when asked to switch modes.
  const NO_TOOLS: &'static str = "this chat was started without file \
    tools (--chat, or agent = false in the config); the sandbox can only \
    be set up when chook starts, so restart chook without them to use \
    another mode";

  /// Shift+Tab in the input box: the next mode; the text is shown in
  /// place of the status line.
  fn cycle_mode(&self) -> String {
    match &self.session.agent {
      None => Self::NO_TOOLS.to_string(),
      Some(agent) => {
        let mode = agent.cycle_mode();
        format!("mode {mode}: {}", mode.about())
      }
    }
  }

  /// `/agent`, `/agent on`, `/agent off`: `off` is `/mode chat`, `on`
  /// goes back to the mode before.
  fn agent(&mut self, on: Option<bool>) {
    let Some(agent) = self.session.agent.as_mut() else {
      note(Self::NO_TOOLS);
      return;
    };
    match on {
      None => {}
      Some(true) if agent.mode() != Mode::Chat => {
        note("the file tools are already on")
      }
      Some(false) if agent.mode() == Mode::Chat => {
        note("the file tools are already off")
      }
      Some(true) => agent.set_mode(agent.last_tool_mode()),
      Some(false) => agent.set_mode(Mode::Chat),
    }
    note(agent.status());
  }

  /// `/mode` and `/mode NAME`.
  fn mode(&mut self, name: Option<String>) {
    let current = match &self.session.agent {
      Some(agent) => agent.mode(),
      None => {
        match name.as_deref().map(crate::settings::parse_mode) {
          Some(Ok(Mode::Chat)) | None => {
            note("mode chat: this chat has no file tools")
          }
          _ => note(Self::NO_TOOLS),
        }
        return;
      }
    };
    let name = match name {
      Some(name) => name,
      None => {
        let mut picker =
          Picker::new("Choose a mode", "modes", Some(current.name()));
        picker.set_items(
          Mode::ALL
            .iter()
            .map(|m| Item::new(m.name(), m.about()))
            .collect(),
        );
        let mut load = || None;
        match self.with_tui(|tui, hooks| tui.pick(picker, &mut load, hooks)) {
          Some(Ok(Some(name))) => name,
          Some(Ok(None)) => {
            note(format!("still in mode {current}"));
            return;
          }
          Some(Err(e)) => {
            print_error(&e.into());
            return;
          }
          None => {
            for m in Mode::ALL {
              let mark = if m == current { "*" } else { " " };
              ui::print_text(
                &format!("{mark} {:<10}{}", m.name(), m.about()),
                "",
              );
            }
            return;
          }
        }
      }
    };
    match crate::settings::parse_mode(&name) {
      Ok(mode) => {
        let agent = self.session.agent.as_ref().expect("checked above");
        agent.set_mode(mode);
        note(format!("mode {mode}: {}", mode.about()));
      }
      Err(e) => warn(format!("{e:#}")),
    }
  }

  /// `/permissions`: the classes with their policy and the rules with
  /// their source, in the footer's list. Enter on a class switches its
  /// session policy (none, allow, ask, deny); Enter on a session rule
  /// removes it.
  fn permissions(&mut self) {
    if self.session.agent.is_none() {
      note(
        "this chat has no file tools (--chat); `chook --permissions` shows \
         what a session with them would allow",
      );
      return;
    }
    let mut current: Option<String> = None;
    loop {
      let agent = self.session.agent.as_ref().expect("checked above");
      let mode = agent.mode();
      let rows = agent.class_rows();
      let rules = agent.rules();
      let mut items = Vec::new();
      for row in &rows {
        let mut about =
          format!("{:<5}  {}", row.verdict.policy.name(), row.verdict.why());
        if row.narrower > 0 {
          about.push_str(&format!(
            " · {} rule{} for parts of it",
            row.narrower,
            if row.narrower == 1 { "" } else { "s" }
          ));
        }
        if row.class == Class::Net {
          about.push_str(" · reserved");
        }
        items.push(Item::new(row.class.name(), &about));
      }
      for rule in &rules {
        let about = if rule.source == Source::Session {
          "session · Enter removes it".to_string()
        } else {
          rule.source.to_string()
        };
        items.push(Item::new(&format!("› {}", rule.describe()), &about));
      }
      if self.tui.is_none() {
        for item in &items {
          ui::print_text(&format!("  {:<28} {}", item.name, item.about), "");
        }
        return;
      }
      let mut picker = Picker::new(
        &format!("Permissions · mode {mode}"),
        "classes and rules",
        current.as_deref(),
      );
      picker.label = Some(
        "Enter: class policy for this session / remove a session rule · Esc \
         closes"
          .to_string(),
      );
      picker.set_items(items);
      // The selection stays where it was; no "current" mark.
      picker.current = None;
      let mut load = || None;
      let chosen =
        match self.with_tui(|tui, hooks| tui.pick(picker, &mut load, hooks)) {
          Some(Ok(Some(name))) => name,
          Some(Ok(None)) | None => return,
          Some(Err(e)) => {
            print_error(&e.into());
            return;
          }
        };
      let agent = self.session.agent.as_ref().expect("checked above");
      if let Some(class) = Class::parse(&chosen) {
        let row = rows.iter().find(|r| r.class == class).expect("listed");
        let next = match row.session {
          None => Some(Policy::Allow),
          Some(Policy::Allow) => Some(Policy::Ask),
          Some(Policy::Ask) => Some(Policy::Deny),
          Some(Policy::Deny) => None,
        };
        agent.set_session_class(class, next);
        match next {
          Some(p) => note(format!("{class}: {p} for the rest of this session")),
          None => note(format!("{class}: back to the mode and the config")),
        }
      } else if let Some(text) = chosen.strip_prefix("› ") {
        let rule = rules.iter().find(|r| r.describe() == text);
        match rule {
          Some(r) if r.source == Source::Session => {
            agent.remove_session_rule(text);
            note(format!("removed the session rule {text}"));
          }
          Some(r) => {
            note(format!("{text} comes from {}; change it there", r.source))
          }
          None => {}
        }
      }
      current = Some(chosen);
    }
  }

  /// `/agents`.
  fn agents(&mut self) {
    let Some(agent) = self.session.agent.as_ref() else {
      note("helpers need the file tools (this chat was started with --chat)");
      return;
    };
    let h = match &agent.helpers {
      Ok(h) => h,
      Err(crate::helpers::Unavailable(why)) => {
        note(format!("helpers are not available: {why}"));
        return;
      }
    };
    h.report_finished();
    crate::anim::background_flush();
    match h.list(None) {
      Ok(list) if list.is_empty() => note("no helper workspaces yet"),
      Ok(list) => {
        for info in list {
          ui::print_text(
            &crate::helpers::table_line(&info.meta, info.elapsed_secs),
            "",
          );
        }
        note(format!("workspaces in {}", h.workspaces_dir.display()));
      }
      Err(e) => print_error(&e),
    }
  }

  /// `/merge NAME`: the same approval as the model's request_merge.
  fn merge(&mut self, name: String) {
    let Some(agent) = self.session.agent.as_mut() else {
      note("helpers need the file tools (this chat was started with --chat)");
      return;
    };
    let (result, _) =
      tokio::task::block_in_place(|| agent.merge_helper(&name, true));
    if result.starts_with("Merged") {
      self.mascot(true);
    } else {
      note(result);
    }
  }

  /// `/drop NAME`.
  fn drop_helper(&mut self, name: String) {
    let Some(agent) = self.session.agent.as_mut() else {
      note("helpers need the file tools (this chat was started with --chat)");
      return;
    };
    match tokio::task::block_in_place(|| agent.drop_helper(&name)) {
      Ok(text) => note(text),
      Err(e) => warn(e),
    }
  }

  /// Ctrl+G: edits `text` in the external editor and returns the text to
  /// put back on the input line. While the sandbox lock is on, the
  /// supervisor starts the editor (chook itself may not start programs).
  fn open_editor(&self, text: String) -> String {
    let exec = match &self.session.agent {
      Some(agent) => agent.exec.clone(),
      None => config::current_or_first_file_config()
        .ok()
        .and_then(|f| f.sandbox.and_then(|s| s.exec))
        .unwrap_or_else(|| config::EXEC_PROGRAMS.map(String::from).to_vec()),
    };
    if !exec.iter().any(|p| p == "editor") {
      warn("Ctrl+G is switched off: [sandbox] exec does not list \"editor\"");
      return text;
    }
    if let Some(agent) = &self.session.agent {
      let verdict = agent.decide(Class::Exec, &Subject::Name("editor"));
      match verdict.policy {
        Policy::Deny => {
          warn(format!(
            "starting the editor is not allowed: {}",
            verdict.why()
          ));
          return text;
        }
        Policy::Ask => {
          let question = format!("{}start your editor?", margin());
          use crate::login::Prompter;
          if !crate::login::Terminal
            .confirm(&question, true)
            .unwrap_or(false)
          {
            return text;
          }
        }
        Policy::Allow => {}
      }
      if agent.lock.active() {
        return match agent.run_editor(&text) {
          Ok(Ok(new)) => new,
          Ok(Err(why)) => {
            note(why);
            text
          }
          Err(e) => {
            print_error(&e);
            text
          }
        };
      }
    }
    match editor::edit(&editor::editor(), &text) {
      Ok(Edited::Text(new)) => new,
      Ok(Edited::Kept(why)) => {
        note(why);
        text
      }
      Err(e) => {
        print_error(&e);
        text
      }
    }
  }

  fn save_markdown(&self, file: Option<String>) {
    if self.conv.messages.is_empty() {
      note("nothing to save yet");
      return;
    }
    let path = match file {
      Some(name) => config::expand_tilde(&name),
      None => PathBuf::from(format!(
        "chook-{}.md",
        chrono::Local::now().format("%Y-%m-%d_%H-%M-%S")
      )),
    };
    match std::fs::write(&path, self.conv.to_markdown()) {
      Ok(()) => note(format!("saved to {}", path.display())),
      Err(e)
        if e.kind() == std::io::ErrorKind::PermissionDenied
          && self.session.agent.as_ref().is_some_and(|a| a.lock.active()) =>
      {
        let agent = self.session.agent.as_ref().expect("checked above");
        warn(format!(
          "cannot write {}: while the sandbox lock is on, chook can only \
           write inside {} (and its own data folder); save there instead, \
           e.g. /save chat.md",
          path.display(),
          agent.sandbox.root().display()
        ))
      }
      Err(e) => print_error(
        &anyhow::Error::from(e)
          .context(format!("cannot write {}", path.display())),
      ),
    }
  }

  fn copy(&mut self) {
    let Some(answer) = self.conv.last_answer() else {
      note("no answer to copy yet");
      return;
    };
    let text = answer.content.clone();
    if self.clipboard.is_none() {
      match arboard::Clipboard::new() {
        Ok(clipboard) => self.clipboard = Some(clipboard),
        Err(e) => {
          warn(format!(
            "no clipboard here ({e}); over SSH, use /save instead"
          ));
          return;
        }
      }
    }
    let clipboard = self.clipboard.as_mut().expect("set above");
    match clipboard.set_text(text) {
      Ok(()) => note("copied the last answer"),
      Err(e) => warn(format!("cannot copy: {e}")),
    }
  }
}

/// The login flow's questions in the chat: lists in the chat's own
/// picker, typed answers on the line below the conversation, messages in
/// the chat's style.
struct ChatPrompter<'a> {
  repl: &'a mut Repl,
}

impl crate::login::Prompter for ChatPrompter<'_> {
  fn pick(
    &mut self,
    title: &str,
    choices: &[crate::login::Choice],
  ) -> Result<Option<usize>> {
    let mut picker = Picker::new(title, "providers", None);
    picker.set_items(
      choices
        .iter()
        .map(|c| Item::new(&c.name, &c.about))
        .collect(),
    );
    let mut load = || None;
    match self
      .repl
      .with_tui(|tui, hooks| tui.pick(picker, &mut load, hooks))
    {
      Some(chosen) => {
        Ok(chosen?.and_then(|name| choices.iter().position(|c| c.name == name)))
      }
      None => crate::login::Terminal.pick(title, choices),
    }
  }

  fn line(&mut self, prompt: &str) -> Result<Option<String>> {
    crate::login::Terminal.line(&format!("{}{prompt}", margin()))
  }

  fn secret(&mut self, prompt: &str) -> Result<Option<String>> {
    crate::login::Terminal.secret(&format!("{}{prompt}", margin()))
  }

  fn confirm(&mut self, question: &str, default: bool) -> Result<bool> {
    crate::login::Terminal.confirm(&format!("{}{question}", margin()), default)
  }

  fn say(&mut self, text: &str) {
    note(text);
  }

  fn warn(&mut self, text: &str) {
    warn(text);
  }
}

/// The chat's left margin in front of a prompt, when there is one.
fn margin() -> &'static str {
  if ui::stderr_layout() { " " } else { "" }
}

/// A new conversation for `session`, noting the folder it started in.
fn fresh_conversation(session: &Session) -> Conversation {
  let mut conv = Conversation::new(
    &session.provider.name,
    &session.model,
    session.system.clone(),
  );
  conv.root = match &session.agent {
    Some(agent) => Some(agent.sandbox.root().display().to_string()),
    None => std::env::current_dir()
      .ok()
      .map(|d| d.display().to_string()),
  };
  conv
}

/// Takes over the model and system prompt of a saved conversation, unless
/// they were given on the command line. Returns what to tell the user.
fn adopt(session: &mut Session, conv: &mut Conversation) -> Vec<String> {
  let mut lines = Vec::new();
  if conv.provider == session.provider.name {
    if !session.model_given {
      session.model = conv.model.clone();
    }
  } else {
    lines.push(format!(
      "this conversation was with {} ({}); continuing with {} ({})",
      conv.provider, conv.model, session.provider.name, session.model
    ));
  }
  if session.system_given {
    conv.system = session.system.clone();
  }
  lines
}

/// The dim lines that introduce a continued conversation.
fn recap(conv: &Conversation, session: &Session) -> Vec<String> {
  let n = conv.messages.len();
  let mut lines = vec![format!(
    "continuing “{}” from {} · {n} earlier message{} · {}",
    conv.title(),
    conv.created.format("%Y-%m-%d %H:%M"),
    if n == 1 { "" } else { "s" },
    session.model
  )];
  if let Some(q) = conv.messages.iter().rev().find(|e| e.role == "user") {
    lines.push(format!("last question: {}", preview(&q.content, 70)));
  }
  lines
}

/// Rows of the `/model` list: tier, effort levels and price of each
/// model. The current model shows the effort in use; the others the
/// configured level, else their own starting level.
fn model_items(
  names: &[String],
  current: &str,
  effort: Option<Effort>,
  wanted: Option<Effort>,
) -> Vec<Item> {
  names
    .iter()
    .map(|name| {
      let info = crate::models::info(name);
      let shown = if name == current {
        effort.or(wanted).or(info.start_level())
      } else {
        wanted.or(info.start_level())
      };
      let price = info.price.map(|p| p.short()).unwrap_or_default();
      Item::new(name, &price).with_model(info.tier, info.levels, shown)
    })
    .collect()
}

/// Rows of the `/resume` list: title, then when, model, provider, number
/// of messages and folder; the filter also finds the folder.
fn resume_items(
  list: &[crate::store::Summary],
  now: chrono::DateTime<chrono::Local>,
) -> Vec<Item> {
  list
    .iter()
    .map(|s| {
      Item::new(&s.title, &s.details(now))
        .with_id(&s.id)
        .with_search(&s.search_text())
    })
    .collect()
}

fn print_help() {
  let colors = stdout_colors();
  let (on, off) = if colors {
    (format!("{COMMAND}"), format!("{Reset}"))
  } else {
    (String::new(), String::new())
  };
  let hang = " ".repeat(22);
  for (name, args, what) in COMMANDS.iter().filter(|c| !c.2.is_empty()) {
    let usage = format!("{name} {args}");
    ui::print_text(&format!("  {on}{usage:<20}{off}{what}"), &hang);
  }
  println!();
  for (key, what) in KEYS {
    ui::print_text(&format!("  {on}{key:<20}{off}{what}"), &hang);
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn cmd(c: Command) -> Input {
    Input::Command(c)
  }

  #[test]
  fn plain_text_is_a_message() {
    assert_eq!(parse_input("  hello  "), Input::Text("hello".into()));
    assert_eq!(parse_input("   "), Input::Empty);
    assert_eq!(
      parse_input("//etc/hosts?"),
      Input::Text("/etc/hosts?".into())
    );
  }

  #[test]
  fn commands_parse() {
    assert_eq!(parse_input("/help"), cmd(Command::Help));
    assert_eq!(parse_input("/model"), cmd(Command::Model(None, None)));
    assert_eq!(
      parse_input("/model  mistral-small "),
      cmd(Command::Model(Some("mistral-small".into()), None))
    );
    assert_eq!(
      parse_input("/model gemini-pro HIGH"),
      cmd(Command::Model(
        Some("gemini-pro".into()),
        Some(Effort::High)
      ))
    );
    let Input::Invalid(msg) = parse_input("/model gemini-pro hard") else {
      panic!("expected an error");
    };
    assert!(msg.contains("unknown effort level `hard`"), "{msg}");
    assert!(matches!(parse_input("/model a b c"), Input::Invalid(_)));
    // The hidden alias.
    assert_eq!(parse_input("/effort"), cmd(Command::Effort(None)));
    assert_eq!(
      parse_input("/effort xhigh"),
      cmd(Command::Effort(Some(Effort::XHigh)))
    );
    assert!(matches!(parse_input("/effort lots"), Input::Invalid(_)));
    assert_eq!(parse_input("/resume"), cmd(Command::Resume(None)));
    assert_eq!(
      parse_input("/resume 2026-11-27_10-00-00"),
      cmd(Command::Resume(Some("2026-11-27_10-00-00".into())))
    );
    assert!(matches!(parse_input("/resume a b"), Input::Invalid(_)));
    assert_eq!(
      parse_input("/rename  Parser refactoring "),
      cmd(Command::Rename("Parser refactoring".into()))
    );
    assert!(matches!(parse_input("/rename"), Input::Invalid(_)));
    assert_eq!(parse_input("/models"), cmd(Command::Models));
    assert_eq!(
      parse_input("/system"),
      cmd(Command::System(SystemArg::Show))
    );
    assert_eq!(
      parse_input("/system off"),
      cmd(Command::System(SystemArg::Off))
    );
    assert_eq!(
      parse_input("/system Be brief.\nUse metric."),
      cmd(Command::System(SystemArg::Set(
        "Be brief.\nUse metric.".into()
      )))
    );
    assert_eq!(parse_input("/clear"), cmd(Command::Clear));
    assert_eq!(parse_input("/retry"), cmd(Command::Retry));
    assert_eq!(parse_input("/usage"), cmd(Command::Usage));
    assert_eq!(parse_input("/save"), cmd(Command::Save(None)));
    assert_eq!(
      parse_input("/save ~/chat.md"),
      cmd(Command::Save(Some("~/chat.md".into())))
    );
    assert_eq!(parse_input("/copy"), cmd(Command::Copy));
    assert_eq!(parse_input("/agents"), cmd(Command::Agents));
    assert_eq!(
      parse_input("/merge proj-fix"),
      cmd(Command::Merge("proj-fix".into()))
    );
    assert_eq!(
      parse_input("/drop proj-fix"),
      cmd(Command::Drop("proj-fix".into()))
    );
    assert!(matches!(parse_input("/merge"), Input::Invalid(_)));
    assert!(matches!(parse_input("/drop a b"), Input::Invalid(_)));
    assert_eq!(parse_input("/exit"), cmd(Command::Exit));
    assert_eq!(parse_input("/quit"), cmd(Command::Exit));
    assert_eq!(parse_input("/login"), cmd(Command::Login(None)));
    assert_eq!(
      parse_input("/login mistral"),
      cmd(Command::Login(Some("mistral".into())))
    );
    assert_eq!(
      parse_input("/api work"),
      cmd(Command::Login(Some("work".into())))
    );
    assert_eq!(parse_input("/logout"), cmd(Command::Logout(None)));
    assert_eq!(
      parse_input("/logout work"),
      cmd(Command::Logout(Some("work".into())))
    );
    assert!(matches!(parse_input("/login a b"), Input::Invalid(_)));
  }

  #[test]
  fn bad_commands_are_never_messages() {
    let Input::Invalid(msg) = parse_input("/clear everything") else {
      panic!("expected an error");
    };
    assert_eq!(msg, "/clear takes no arguments");
    let Input::Invalid(msg) = parse_input("/mod") else {
      panic!("expected an error");
    };
    assert!(msg.contains("unknown command /mod."), "{msg}");
    assert!(
      msg.contains("Did you mean /model or /models or /mode?"),
      "{msg}"
    );
    let Input::Invalid(msg) = parse_input("/frobnicate x") else {
      panic!("expected an error");
    };
    assert!(!msg.contains("Did you mean"), "{msg}");
  }

  #[test]
  fn block_validation() {
    assert!(input_complete("hello"));
    assert!(input_complete(""));
    assert!(!input_complete("\"\"\""));
    assert!(!input_complete("\"\"\"\nfirst line"));
    assert!(!input_complete("  \"\"\"\nfirst\nsecond  "));
    assert!(input_complete("\"\"\"\nfirst\nsecond\n\"\"\""));
    assert!(input_complete("\"\"\"\nfirst\nlast line\"\"\"  "));
    assert!(input_complete("\"\"\"one line\"\"\""));
    // Quotes in the middle of ordinary text do not open a block.
    assert!(input_complete("say \"\"\" please"));
  }

  #[test]
  fn blocks_become_messages() {
    assert_eq!(
      parse_input("\"\"\"\n/not a command\n  indented\n\"\"\""),
      Input::Text("/not a command\n  indented".into())
    );
    assert_eq!(
      parse_input("\"\"\"inline\"\"\""),
      Input::Text("inline".into())
    );
    assert_eq!(parse_input("\"\"\"\n\n\"\"\""), Input::Empty);
  }

  fn models() -> Vec<String> {
    ["gemini", "mistral-medium", "mistral-small"]
      .map(String::from)
      .to_vec()
  }

  #[test]
  fn completes_commands() {
    let (start, found) = complete_input("/mo", 3, || panic!("not needed"));
    assert_eq!(start, 0);
    assert_eq!(found, vec!["/model", "/models", "/mode"]);
    let (_, found) = complete_input("/he", 3, Vec::new);
    assert_eq!(found, vec!["/help"]);
    let (_, found) = complete_input("hello", 5, || panic!("not needed"));
    assert!(found.is_empty());
  }

  #[test]
  fn completes_model_names() {
    let line = "/model mis";
    let (start, found) = complete_input(line, line.len(), models);
    assert_eq!(start, 7);
    assert_eq!(found, vec!["mistral-medium", "mistral-small"]);
    let line = "/model small";
    let (start, found) = complete_input(line, line.len(), models);
    assert_eq!(start, 7);
    assert_eq!(found, vec!["mistral-small"]);
    let line = "/save mis";
    let (_, found) = complete_input(line, line.len(), || panic!("no"));
    assert!(found.is_empty());
  }

  #[test]
  fn completes_effort_levels_after_the_model() {
    let line = "/model gemini-pro ";
    let (start, found) = complete_input(line, line.len(), || panic!("no"));
    assert_eq!(start, line.len());
    assert_eq!(found, ["low", "medium", "high"]);
    let line = "/model claude-opus-5-5 x";
    let (start, found) = complete_input(line, line.len(), || panic!("no"));
    assert_eq!(start, line.len() - 1);
    assert_eq!(found, ["xhigh"]);
    let line = "/model llama ";
    let (_, found) = complete_input(line, line.len(), || panic!("no"));
    assert!(found.is_empty(), "no levels, nothing to complete");
    // Effort and the hidden alias are not offered as commands.
    let (_, found) = complete_input("/ef", 3, Vec::new);
    assert!(found.is_empty());
    let (_, found) = complete_input("/re", 3, Vec::new);
    assert_eq!(found, ["/resume", "/rename", "/retry"]);
  }

  #[test]
  fn model_rows_show_tier_effort_and_price() {
    let names: Vec<String> = ["gemini-pro", "claude-opus-5-5", "llama", "x"]
      .map(String::from)
      .to_vec();
    // The current model shows the level in use.
    let items = model_items(&names, "gemini-pro", Some(Effort::High), None);
    assert_eq!(items[0].effort(), Some(Effort::High));
    assert_eq!(items[0].tier, Some(crate::models::Tier::Frontier));
    assert_eq!(items[0].about, "", "no price unless certain");
    // Others start at their own level, or the configured one.
    assert_eq!(items[1].effort(), Some(Effort::Medium));
    assert_eq!(items[1].about, "$4/$20");
    assert_eq!(items[2].effort(), None);
    assert!(items[2].levels.is_empty());
    assert_eq!(items[3].tier, None);
    let items = model_items(&names, "llama", None, Some(Effort::Max));
    assert_eq!(items[0].effort(), Some(Effort::High), "fitted to l·m·h");
    assert_eq!(items[1].effort(), Some(Effort::Max));
  }

  #[test]
  fn resume_rows_filter_by_title_and_folder() {
    use crate::store::Summary;
    let now = chrono::Local::now();
    let summary = |id: &str, title: &str, root: Option<&str>| Summary {
      id: id.into(),
      title: title.into(),
      updated: now - chrono::Duration::minutes(5),
      model: "m".into(),
      provider: "p".into(),
      messages: 2,
      root: root.map(String::from),
    };
    let list = [
      summary("b", "Parsing TOML", Some("/srv/parser")),
      summary("a", "Fix the build", Some("/srv/web")),
      summary("c", "an old question", None),
    ];
    let mut p = Picker::new("Resume", "conversations", None);
    p.set_items(resume_items(&list, now));
    assert_eq!(
      p.items()[0].about,
      "5 min ago · m · p · 2 messages · /srv/parser"
    );
    assert_eq!(p.items()[2].about, "5 min ago · m · p · 2 messages");
    let found = |p: &mut Picker, f: &str| -> Vec<String> {
      p.filter = f.to_string();
      p.matches()
        .iter()
        .map(|&i| p.items()[i].id.clone())
        .collect()
    };
    assert_eq!(found(&mut p, "toml"), ["b"]);
    assert_eq!(found(&mut p, "WEB"), ["a"]);
    assert_eq!(found(&mut p, "srv"), ["b", "a"], "newest first");
    assert_eq!(found(&mut p, ""), ["b", "a", "c"]);
    assert!(found(&mut p, "nothing like it").is_empty());
  }

  #[test]
  fn previews_are_short() {
    assert_eq!(preview("short", 10), "short");
    assert_eq!(preview("\nfirst\nsecond", 10), "first …");
    assert_eq!(preview("abcdefghijkl", 5), "abcde…");
  }
}
