//! Interactive chat: the input box (see [`crate::tui`]), slash commands,
//! multi-line input, and conversations that are saved after every answer.
//!
//! One-shot questions go through here too, so that `chook "q"` followed by
//! `chook -c "follow-up"` continues the same conversation.

use std::collections::HashMap;
use std::fmt::Display;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anstyle::{AnsiColor, Color, Effects, Reset, Style};
use anyhow::Result;
use chook_core::chat::Session;
use chook_core::engine::{Engine, Opening, Start};
use chook_core::events::Sink;
use chook_protocol::{
  Changed, Event, HelperState, NoticeKind, Outcome, TurnOutcome, TurnSummary,
};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::chat::{self, TurnOptions, stderr_colors, stdout_colors};
use crate::config;
use crate::editor::{self, Edited};
use crate::effort::Effort;
use crate::fun;
use crate::permissions::{Class, Mode, Policy, Source};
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
/// How many events `/watch` prints.
const WATCH_EVENTS: usize = 20;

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
  (
    "/memory",
    "[WORDS]",
    "what chook remembers: browse, search, forget (see docs/memory.md)",
  ),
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

/// Runs the interactive chat. `first` is a question to answer before the
/// first prompt (may be empty). `start` says which conversation to load
/// first. With `interactive` false, answer `first` in the loaded
/// conversation and exit.
pub async fn run(
  session: Session,
  opts: TurnOptions,
  first: String,
  interactive: bool,
  start: Start,
) -> Result<ExitCode> {
  let one_shot = !interactive && !first.trim().is_empty();
  let opening = Opening {
    start: start.clone(),
    one_shot,
    quiet: opts.quiet,
  };
  let (mut repl, task) = Repl::new(session, &opening, opts)?;
  let code = if one_shot {
    repl.flush_intro();
    match repl.ask_question(first.trim().to_string()).await {
      Asked::Answer => Ok(ExitCode::SUCCESS),
      Asked::Partial | Asked::Nothing => Ok(ExitCode::from(130)),
      Asked::Error(e) => Err(e),
    }
  } else {
    repl
      .interact(first.trim().to_string(), start == Start::Pick)
      .await
      .map(|()| ExitCode::SUCCESS)
  };
  repl.finish().await;
  drop(repl);
  let _ = task.await;
  code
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
  /// `/watch NAME`: a helper's last events (not in the list).
  Watch(String),
  /// `/memory [WORDS]`: the memory dialog, or a search in it.
  Memory(Option<String>),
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
    "/memory" => Input::Command(Command::Memory(arg)),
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
    // Not in the list: a look at a helper's events, for debugging.
    "/watch" => match arg {
      Some(a) if !a.contains(char::is_whitespace) => {
        Input::Command(Command::Watch(a))
      }
      _ => Input::Invalid("use /watch NAME with the name of a helper".into()),
    },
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
  print_error_text(&format!("{e:#}"));
}

fn print_error_text(text: &str) {
  let label = ui::paint(RED, "error:", stderr_colors());
  ui::eprint_text(&format!("{label} {text}"));
}

/// Prints the lines a command returned, each in its kind's style.
fn print_changed(changed: &Changed) {
  for line in &changed.notices {
    print_notice(line.kind, &line.text);
  }
}

fn print_notice(kind: NoticeKind, text: &str) {
  match kind {
    NoticeKind::Note => note(text),
    NoticeKind::Warning => warn(text),
    NoticeKind::Error => print_error_text(text),
    NoticeKind::Approval => crate::approval::say(text),
  }
}

/// Runs `fut` unless Ctrl+C comes first.
async fn cancellable<T>(fut: impl Future<Output = T>) -> Option<T> {
  tokio::select! {
    v = fut => Some(v),
    _ = tokio::signal::ctrl_c() => None,
  }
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

/// What came of the list of saved conversations.
enum Resumed {
  Chosen(String),
  Cancelled,
  /// There are none.
  Empty,
}

/// The engine's events for the chat: helper lines are drawn as they come
/// (they show up even while the input box waits), everything else goes to
/// the chat's own loop.
fn chat_sink(tx: mpsc::UnboundedSender<Event>) -> Sink {
  Arc::new(move |event| match event {
    Event::HelperUpdate {
      name,
      workspace,
      state,
      model,
      text,
      outcome,
    } => helper_line(&name, &workspace, state, model.as_deref(), text, outcome),
    // Only `/watch` looks at those; the engine keeps them.
    Event::Helper { .. } => {}
    other => {
      let _ = tx.send(other);
    }
  })
}

/// The line of a helper agent beside the conversation.
fn helper_line(
  name: &str,
  workspace: &str,
  state: HelperState,
  model: Option<&str>,
  text: Option<String>,
  outcome: Option<Outcome>,
) {
  match (text, outcome) {
    (Some(text), Some(outcome)) => {
      crate::anim::background_finish(workspace, anim_outcome(outcome), &text)
    }
    _ => {
      let shown = if name == workspace {
        workspace.to_string()
      } else {
        format!("{name} · {workspace}")
      };
      let model = model.unwrap_or("?");
      let label = if state == HelperState::Queued {
        format!("{shown} ({model}) queued")
      } else {
        format!("{shown} ({model}) working…")
      };
      crate::anim::background_set(workspace, &label);
    }
  }
}

fn anim_outcome(o: Outcome) -> crate::anim::Outcome {
  match o {
    Outcome::Done => crate::anim::Outcome::Done,
    Outcome::Failed => crate::anim::Outcome::Failed,
    Outcome::Skipped => crate::anim::Outcome::Skipped,
  }
}

struct Repl {
  engine: Engine,
  events: mpsc::UnboundedReceiver<Event>,
  opts: TurnOptions,
  /// Created on first /copy and kept: on Wayland the copied text lives
  /// only as long as this object.
  clipboard: Option<arboard::Clipboard>,
  /// Answer one question and exit (no line editor, no /commands).
  one_shot: bool,
  /// Text to put on the next input line (a question that got no answer).
  prefill: String,
  /// The input box (interactive chat only).
  tui: Option<Tui>,
  /// Notes for the start of the session (agent mode, the recap of a
  /// continued conversation), printed under the banner.
  intro: Vec<String>,
  /// The session's first `session_started` was seen.
  started: bool,
  /// The approval keys were explained once.
  legend_shown: bool,
  /// The answer of the request that runs.
  request: Option<chat::Request>,
  /// Lines of tool calls that are still running, by id.
  tasks: HashMap<String, crate::anim::Task>,
}

impl Repl {
  fn new(
    session: Session,
    opening: &Opening,
    opts: TurnOptions,
  ) -> Result<(Repl, JoinHandle<()>)> {
    let (tx, rx) = mpsc::unbounded_channel();
    let (engine, task) =
      Engine::start(session, opening.clone(), chat_sink(tx))?;
    let mut repl = Repl {
      engine,
      events: rx,
      opts,
      clipboard: None,
      one_shot: opening.one_shot,
      prefill: String::new(),
      tui: None,
      intro: Vec::new(),
      started: false,
      legend_shown: false,
      request: None,
      tasks: HashMap::new(),
    };
    repl.drain();
    Ok((repl, task))
  }

  /// Prints the notes for the start of the session.
  fn flush_intro(&mut self) {
    self.drain();
    for line in std::mem::take(&mut self.intro) {
      note(line);
    }
  }

  /// Handles the events that are there, without waiting.
  fn drain(&mut self) {
    while let Ok(event) = self.events.try_recv() {
      self.on_event(event);
    }
  }

  /// Draws the events of a turn until it ends; Ctrl+C cancels it.
  async fn follow_turn(&mut self) -> TurnSummary {
    let mut tick = tokio::time::interval(Duration::from_millis(250));
    loop {
      let event = tokio::select! {
        e = self.events.recv() => e,
        _ = tokio::signal::ctrl_c() => {
          self.engine.cancel();
          continue;
        }
        _ = tick.tick() => {
          if let Some(r) = &mut self.request {
            r.tick();
          }
          continue;
        }
      };
      let Some(event) = event else {
        return TurnSummary {
          outcome: TurnOutcome::Error,
          model: String::new(),
          usage: Default::default(),
          budget: Default::default(),
          interrupted: false,
          added: false,
          nothing: true,
          returned: None,
          retry: false,
          max_rounds: 0,
          error: Some("the session ended".into()),
        };
      };
      if let Event::TurnFinished(summary) = event {
        self.end_request();
        return summary;
      }
      self.on_event(event);
    }
  }

  fn end_request(&mut self) {
    if let Some(r) = self.request.take()
      && let Err(e) = r.finish()
    {
      print_error(&e);
    }
  }

  /// Draws one event.
  fn on_event(&mut self, event: Event) {
    let result: Result<()> = match event {
      Event::SessionStarted { notes, .. } => {
        // Later conversations report their notes in the command's
        // result.
        if !self.started {
          self.started = true;
          self.intro.extend(notes);
        }
        Ok(())
      }
      Event::RequestStarted { model } => {
        self.end_request();
        let provider = self.engine.status().provider;
        self.request =
          Some(chat::Request::start(&self.opts, &model, &provider));
        Ok(())
      }
      Event::ToolPreparing { name } => {
        if let Some(r) = &mut self.request {
          r.preparing(&name);
        }
        Ok(())
      }
      Event::ReasoningDelta { text } => match &mut self.request {
        Some(r) => r.reasoning(&text),
        None => Ok(()),
      },
      Event::AssistantDelta { text } => match &mut self.request {
        Some(r) => r.content(&text),
        None => Ok(()),
      },
      Event::RequestFinished { .. } => {
        self.end_request();
        Ok(())
      }
      Event::ToolsStarted { .. } => {
        crate::anim::background_show();
        Ok(())
      }
      Event::ToolsFinished => {
        crate::anim::background_hide();
        Ok(())
      }
      Event::ToolStarted {
        id, label, step, ..
      } => {
        let task = if step {
          crate::anim::Task::step(&label)
        } else {
          crate::anim::Task::start(&label)
        };
        self.tasks.insert(id, task);
        Ok(())
      }
      Event::ToolFinished {
        id,
        outcome,
        title,
        detail,
        tool,
      } => {
        let title = match (title, tool.as_deref()) {
          (Some(t), Some("spawn_agent"))
            if fun::enabled()
              && ui::stderr_layout()
              && outcome == Outcome::Done =>
          {
            Some(t.replacen("started helper", "hatched", 1))
          }
          (title, _) => title,
        };
        let task = self
          .tasks
          .remove(&id)
          .unwrap_or_else(|| crate::anim::Task::start(""));
        task.finish(anim_outcome(outcome), title.as_deref(), detail.as_deref());
        Ok(())
      }
      Event::ToolCleared { id } => {
        self.tasks.remove(&id);
        Ok(())
      }
      Event::ChangeShown {
        title,
        summary,
        diff,
      } => {
        crate::approval::show_on_stderr(&crate::approval::Change {
          title: &title,
          summary: &summary,
          diff: &diff,
        });
        Ok(())
      }
      Event::ApprovalRequested(request) => {
        crate::anim::background_hide();
        let legend = &mut self.legend_shown;
        let (decision, reason, choice) = tokio::task::block_in_place(|| {
          crate::approval::ask(&request, legend)
        });
        crate::anim::background_show();
        self
          .engine
          .answer_approval(request.id, decision, reason, choice)
      }
      Event::Notice { kind, text } => {
        print_notice(kind, &text);
        Ok(())
      }
      Event::Error { message } => {
        print_error_text(&message);
        Ok(())
      }
      Event::UserMessage { .. }
      | Event::ApprovalResolved { .. }
      | Event::StatusChanged(_)
      | Event::HelperUpdate { .. }
      | Event::Helper { .. }
      | Event::TurnFinished(_) => Ok(()),
    };
    if let Err(e) = result {
      print_error(&e);
    }
  }

  /// What the status line under the input box shows.
  fn status(&self) -> Status {
    status_line(&self.engine.status())
  }

  /// The footer or the `stopped` line after a turn, as the config says.
  fn footer(&self, s: &TurnSummary) {
    if !(s.added || s.interrupted) {
      return;
    }
    use crate::config::FooterMode;
    match (chat::footer_mode(), self.tui.is_some()) {
      (FooterMode::Always, _) | (FooterMode::Oneshot, false) => {
        chat::print_footer(
          &self.opts,
          &s.model,
          &s.usage,
          &s.budget,
          s.interrupted,
        )
      }
      (_, true) if s.interrupted => chat::print_stopped(&self.opts),
      _ => {}
    }
  }

  /// Asks a new question and draws the answer. Without an answer, the
  /// question comes back to the next input line.
  async fn ask_question(&mut self, text: String) -> Asked {
    self.engine.send_message(text);
    let s = self.follow_turn().await;
    self.footer(&s);
    if let Some(back) = s.returned.clone() {
      self.prefill = back;
    }
    let continues = if self.one_shot {
      "chook -c continues"
    } else {
      "/retry asks again"
    };
    let asked = match s.outcome {
      TurnOutcome::Answer => Asked::Answer,
      TurnOutcome::Stopped if s.nothing => Asked::Nothing,
      TurnOutcome::Stopped => {
        note(if self.one_shot {
          "answer stopped; what happened so far was saved (chook -c \
           continues)"
        } else {
          "answer stopped; what happened so far stays in the conversation \
           (/retry asks again)"
        });
        Asked::Partial
      }
      TurnOutcome::Quit => {
        note(format!(
          "stopped at your request; the conversation so far is kept \
           ({continues})"
        ));
        Asked::Partial
      }
      TurnOutcome::Rounds => {
        warn(format!(
          "stopped after {} rounds of tool calls without a final answer; \
           say \"continue\" to let the model go on",
          s.max_rounds
        ));
        Asked::Answer
      }
      TurnOutcome::Error => Asked::Error(anyhow::anyhow!(
        "{}",
        s.error.unwrap_or_else(|| "the request failed".into())
      )),
    };
    if matches!(asked, Asked::Nothing) && s.returned.is_some() {
      note("stopped before the answer began; the question was not kept");
    }
    asked
  }

  /// `/retry`: drops the last answer and asks again.
  async fn retry(&mut self) {
    self.engine.retry();
    let s = self.follow_turn().await;
    self.footer(&s);
    match s.outcome {
      TurnOutcome::Stopped if s.nothing => {
        note("stopped before the new answer began; the old one is kept")
      }
      TurnOutcome::Stopped => note(
        "answer stopped; what happened so far stays in the conversation \
         (/retry asks again)",
      ),
      TurnOutcome::Quit => note(
        "stopped at your request; the conversation so far is kept (/retry \
         asks again)",
      ),
      TurnOutcome::Rounds => warn(format!(
        "stopped after {} rounds of tool calls without a final answer; say \
         \"continue\" to let the model go on",
        s.max_rounds
      )),
      TurnOutcome::Error => {
        print_error_text(s.error.as_deref().unwrap_or("the request failed"))
      }
      TurnOutcome::Answer => {}
    }
  }

  /// Ends the session: helpers that still run are stopped, and what the
  /// engine says about it is printed.
  async fn finish(&mut self) {
    if let Err(e) = self.engine.shutdown().await {
      print_error(&e);
    }
    self.drain();
    crate::anim::background_flush();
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
    let history =
      chook_core::store::Store::open().map(|s| s.root().join("history.txt"));
    let mut tui = Tui::new(history);
    if pick {
      self.tui = Some(tui);
      match self.pick_conversation(true).await {
        Resumed::Cancelled => {
          self.tui = None;
          return Ok(());
        }
        Resumed::Empty => self
          .intro
          .push("no saved conversations yet; starting a new one".into()),
        Resumed::Chosen(id) => match self.engine.resume(Some(id)).await {
          Ok(info) => {
            self.drain();
            self.intro.extend(info.notes);
          }
          Err(e) => {
            self.tui = None;
            return Err(e);
          }
        },
      }
      tui = self.tui.take().expect("set above");
      tokio::task::block_in_place(|| tui.suspend())?;
    }
    let status = self.engine.status();
    let details = format!(
      "{} via {} · /help for commands · Ctrl+D to leave",
      status.model, status.provider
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
      // Whatever the engine said meanwhile, and helpers that finished
      // while the last answer streamed in.
      self.drain();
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
          self.prefill = self.open_editor(text).await;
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
    let status = self.engine.status();
    note(format!(
      "chatting with {} via {} · one message per line · Ctrl+D to leave",
      status.model, status.provider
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
    self.drain();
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
      let models = self.engine.models();
      let complete = move |line: &str, pos: usize| {
        complete_input(line, pos, || {
          // Inside block_in_place, where blocking on the runtime is fine.
          tokio::runtime::Handle::current()
            .block_on(models.get(COMPLETION_WAIT, false))
            .unwrap_or_default()
        })
      };
      let status = || self.status();
      let engine = self.engine.clone();
      let cycle_mode = move || {
        tokio::runtime::Handle::current()
          .block_on(engine.cycle_mode())
          .unwrap_or_else(|e| format!("{e:#}"))
      };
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
    let models = self.engine.models();
    models.start(true);
    let status = self.engine.status();
    let mut picker =
      Picker::new("Select a model", "models", Some(&status.model));
    picker.custom = true;
    picker.models = true;
    picker.label =
      Some("↑↓ model · ←→ effort · Enter select · Esc cancel".to_string());
    let current = status.model.clone();
    let effort = status.effort.map(Effort::from);
    let wanted = status.effort_wanted.map(Effort::from);
    let mut load = move || {
      models
        .poll()
        .map(|r| r.map(|names| model_items(&names, &current, effort, wanted)))
    };
    let chosen =
      self.with_tui(|tui, hooks| tui.pick_effort(picker, &mut load, hooks));
    match chosen {
      None => {
        let effort = status
          .effort
          .map(|e| format!(" at effort {}", Effort::from(e)))
          .unwrap_or_default();
        ui::print_text(
          &format!("{}{effort} (provider {})", status.model, status.provider),
          "",
        )
      }
      Some(Ok(Some((name, effort)))) => self.set_model(name, effort).await,
      Some(Ok(None)) => {
        note(format!("still using {}", describe_model(&status)))
      }
      Some(Err(e)) => print_error(&e.into()),
    }
  }

  async fn set_model(&mut self, name: String, effort: Option<Effort>) {
    match self.engine.set_model(name, effort).await {
      Ok(changed) => print_changed(&changed),
      Err(e) => print_error(&e),
    }
  }

  /// `/model NAME [LEVEL]`. A level alone (`/model high`) is a mistake
  /// unless a model has that name.
  async fn model_command(&mut self, name: String, effort: Option<Effort>) {
    let current = self.engine.status().model;
    if effort.is_none()
      && name.parse::<Effort>().is_ok()
      && name != current
      && !self
        .engine
        .models()
        .get(CHECK_WAIT, false)
        .await
        .is_ok_and(|names| names.contains(&name))
    {
      warn(format!(
        "{name} is an effort level, not a model; use /model {current} \
         {name} for the current model, or /model and ←→ in the list"
      ));
      return;
    }
    self.set_model(name, effort).await;
  }

  /// `/resume` and `/resume ID`.
  async fn resume_command(&mut self, id: Option<String>) {
    let id = match id {
      Some(id) => id,
      None if self.tui.is_none() => {
        self.print_conversations().await;
        return;
      }
      None => match self.pick_conversation(false).await {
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
    match self.engine.resume(Some(id)).await {
      Ok(info) => info.notes.into_iter().for_each(note),
      Err(e) => print_error(&e),
    }
  }

  /// The saved conversations as text (`/resume` without the input box).
  async fn print_conversations(&self) {
    let list = match self.engine.list_sessions().await {
      Ok(list) => list.sessions,
      Err(e) => return print_error(&e),
    };
    if list.is_empty() {
      return note("no saved conversations yet");
    }
    let now = chrono::Local::now();
    for s in list.iter().map(chook_core::proto::summary_of) {
      ui::print_text(&format!("{}  {}  {}", s.id, s.title, s.details(now)), "");
    }
    note("/resume ID switches to one of them");
  }

  /// The list of saved conversations, newest first; filtered by typing.
  async fn pick_conversation(&mut self, at_start: bool) -> Resumed {
    let list: Vec<crate::store::Summary> =
      match self.engine.list_sessions().await {
        Ok(list) => list
          .sessions
          .iter()
          .map(chook_core::proto::summary_of)
          .collect(),
        Err(e) => {
          print_error(&e);
          return Resumed::Empty;
        }
      };
    if list.is_empty() {
      return Resumed::Empty;
    }
    let current = self.engine.status().conversation;
    let mut picker = Picker::new(
      "Resume a conversation",
      "by title or folder",
      current.as_deref(),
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
      Command::Effort(Some(level)) => match self.engine.set_effort(level).await
      {
        Ok(changed) => print_changed(&changed),
        Err(e) => print_error(&e),
      },
      Command::Models => self.list_models().await,
      Command::System(arg) => self.system(arg).await,
      Command::Clear => match self.engine.new_session().await {
        Ok(info) => info.notes.into_iter().for_each(note),
        Err(e) => print_error(&e),
      },
      Command::Resume(id) => self.resume_command(id).await,
      Command::Rename(name) => match self.engine.rename(name).await {
        Ok(info) => info.notes.into_iter().for_each(note),
        Err(e) => print_error(&e),
      },
      Command::Retry => self.retry().await,
      Command::Usage => {
        let usage = chat::print_usage(self.engine.key_info());
        if let Some(Err(e)) = cancellable(usage).await {
          print_error(&e);
        }
      }
      Command::Save(file) => self.save_markdown(file).await,
      Command::Copy => self.copy().await,
      Command::Agent(on) => match self.engine.switch_tools(on).await {
        Ok(changed) => print_changed(&changed),
        Err(e) => print_error(&e),
      },
      Command::Mode(name) => self.mode(name).await,
      Command::Permissions => self.permissions().await,
      Command::Agents => self.agents(),
      Command::Merge(name) => self.merge(name).await,
      Command::Drop(name) => self.drop_helper(name),
      Command::Watch(name) => self.watch(&name),
      Command::Memory(words) => self.memory(words),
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

  async fn list_models(&mut self) {
    let current = self.engine.status().model;
    match cancellable(self.engine.models().get(LIST_WAIT, true)).await {
      Some(Ok(names)) if names.is_empty() => {
        note("the provider lists no models")
      }
      Some(Ok(names)) => {
        for name in names {
          let mark = if name == current { "*" } else { " " };
          ui::print_text(&format!("{mark} {name}"), "  ");
        }
      }
      Some(Err(e)) => warn(e),
      None => {}
    }
  }

  async fn system(&mut self, arg: SystemArg) {
    let result = match arg {
      SystemArg::Show => match self.engine.system().await {
        Ok(Some(text)) => {
          ui::print_text(&text, "");
          return;
        }
        Ok(None) => {
          note("no system prompt");
          return;
        }
        Err(e) => Err(e),
      },
      SystemArg::Off => self.engine.set_system(None).await,
      SystemArg::Set(text) => self.engine.set_system(Some(text)).await,
    };
    match result {
      Ok(changed) => print_changed(&changed),
      Err(e) => print_error(&e),
    }
  }

  /// `/login [provider]` and `/api`: runs the login flow between two
  /// input lines, then continues the conversation with the new provider.
  async fn login(&mut self, wanted: Option<String>) {
    let file = match config::current_or_first_file_config() {
      Ok(file) => file,
      Err(e) => return print_error(&e),
    };
    let saver = self.engine.login_saver().await.ok().flatten();
    let env =
      crate::login::Env::system(&file, self.engine.locked()).with_saver(saver);
    let watch = crate::login::watch_ctrl_c(false);
    let result = {
      let mut ui = ChatPrompter { repl: self };
      crate::login::login(&file, wanted.as_deref(), &mut ui, &env).await
    };
    watch.abort();
    match result {
      Ok(Some(done)) => {
        match self.engine.switch_provider(done.provider).await {
          Ok(changed) => print_changed(&changed),
          Err(e) => print_error(&e),
        }
      }
      Ok(None) => note("nothing was changed"),
      Err(e) => print_error(&e),
    }
  }

  /// `/logout [provider]`.
  fn logout(&mut self, wanted: Option<String>) {
    let file = match config::current_or_first_file_config() {
      Ok(file) => file,
      Err(e) => return print_error(&e),
    };
    let env = crate::login::Env::system(&file, self.engine.locked());
    let current = self.engine.status().provider;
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

  /// `/mode` and `/mode NAME`.
  async fn mode(&mut self, name: Option<String>) {
    let status = self.engine.status();
    let current = Mode::from(status.mode);
    if !status.tools {
      match name.as_deref().map(crate::settings::parse_mode) {
        Some(Ok(Mode::Chat)) | None => {
          note("mode chat: this chat has no file tools")
        }
        _ => note(chook_core::engine::NO_TOOLS),
      }
      return;
    }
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
      Ok(mode) => match self.engine.set_mode(mode).await {
        Ok(changed) => print_changed(&changed),
        Err(e) => print_error(&e),
      },
      Err(e) => warn(format!("{e:#}")),
    }
  }

  /// `/permissions`: the classes with their policy and the rules with
  /// their source, in the footer's list. Enter on a class switches its
  /// session policy (none, allow, ask, deny); Enter on a session rule
  /// removes it.
  async fn permissions(&mut self) {
    let mut current: Option<String> = None;
    loop {
      let view = match self.engine.permissions().await {
        Ok(Some(view)) => view,
        Ok(None) => {
          note(
            "this chat has no file tools (--chat); `chook --permissions` \
             shows what a session with them would allow",
          );
          return;
        }
        Err(e) => return print_error(&e),
      };
      let mode = view.mode;
      let rows = view.classes;
      let rules = view.rules;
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
      if let Some(class) = Class::parse(&chosen) {
        let row = rows.iter().find(|r| r.class == class).expect("listed");
        let next = match row.session {
          None => Some(Policy::Allow),
          Some(Policy::Allow) => Some(Policy::Ask),
          Some(Policy::Ask) => Some(Policy::Deny),
          Some(Policy::Deny) => None,
        };
        if let Err(e) = self.engine.set_session_class(class, next).await {
          return print_error(&e);
        }
        match next {
          Some(p) => note(format!("{class}: {p} for the rest of this session")),
          None => note(format!("{class}: back to the mode and the config")),
        }
      } else if let Some(text) = chosen.strip_prefix("› ") {
        let rule = rules.iter().find(|r| r.describe() == text);
        match rule {
          Some(r) if r.source == Source::Session => {
            let _ = self.engine.remove_session_rule(text.to_string()).await;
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

  /// `/memory [WORDS]` (see [`crate::memory_dialog`]).
  fn memory(&mut self, words: Option<String>) {
    let engine = self.engine.clone();
    if self.tui.is_none() {
      return crate::memory_dialog::run(&engine, words, None);
    }
    let mut pick = |picker: Picker| {
      self
        .with_tui(|tui, hooks| tui.pick(picker, &mut || None, hooks))
        .map(|r| r.map_err(anyhow::Error::from))
    };
    crate::memory_dialog::run(&engine, words, Some(&mut pick));
  }

  /// `/agents`.
  fn agents(&mut self) {
    if !self.engine.status().tools {
      note("helpers need the file tools (this chat was started with --chat)");
      return;
    }
    let list = match self.engine.list_helpers() {
      Ok(list) => list,
      Err(e) => return print_error(&e),
    };
    if let Some(why) = list.unavailable {
      note(format!("helpers are not available: {why}"));
      return;
    }
    crate::anim::background_flush();
    if list.helpers.is_empty() {
      note("no helper workspaces yet");
      return;
    }
    for h in &list.helpers {
      ui::print_text(&helper_row(h), "");
    }
    if let Some(dir) = list.workspaces_dir {
      note(format!("workspaces in {dir}"));
    }
  }

  /// `/merge NAME`: the same approval as the model's request_merge.
  async fn merge(&mut self, name: String) {
    // The approval comes as an event while the merge waits for it.
    let mut result = Box::pin(self.engine.merge_helper(name));
    let text = loop {
      tokio::select! {
        r = &mut result => break r,
        e = self.events.recv() => match e {
          Some(e) => self.on_event(e),
          None => break Err(anyhow::anyhow!("the session ended")),
        },
      }
    };
    match text {
      Ok(text) if text.starts_with("Merged") => self.mascot(true),
      Ok(text) => note(text),
      Err(e) => print_error(&e),
    }
  }

  /// `/drop NAME`.
  fn drop_helper(&mut self, name: String) {
    let list = match self.engine.list_helpers() {
      Ok(list) => list,
      Err(e) => return print_error(&e),
    };
    if let Some(why) = list.unavailable {
      return warn(why);
    }
    let Some(info) = list
      .helpers
      .iter()
      .find(|h| h.workspace == name || h.short_name.as_deref() == Some(&name))
    else {
      return warn(format!("there is no workspace named `{name}`"));
    };
    if matches!(info.state, HelperState::Queued | HelperState::Running) {
      return warn(format!(
        "the helper in `{}` is still {}",
        info.workspace,
        helper_state_name(info.state)
      ));
    }
    let what = if info.state == HelperState::Merged {
      "merged".to_string()
    } else {
      format!("{}, not merged", helper_state_name(info.state))
    };
    let prompt = format!(
      "delete workspace {} ({what}) at {}? [y/N]: ",
      info.workspace,
      info.path.as_deref().unwrap_or("?")
    );
    match tokio::task::block_in_place(|| crate::approval::confirm(&prompt)) {
      None => warn("there is no terminal to confirm on"),
      Some(false) => note(format!("kept {}", info.workspace)),
      Some(true) => match self.engine.drop_helper(&info.workspace) {
        Ok(changed) => print_changed(&changed),
        Err(e) => warn(format!("{e:#}")),
      },
    }
  }

  /// `/watch NAME` (not in /help): the last events of a helper, to see
  /// the plumbing work.
  fn watch(&mut self, name: &str) {
    match self.engine.helper_events(name, WATCH_EVENTS) {
      Ok(events) if events.is_empty() => note(format!("{name}: no events yet")),
      Ok(events) => {
        for e in events {
          let line = serde_json::to_string(&e).unwrap_or_default();
          ui::print_text(&ui::paint(DIM, &line, stdout_colors()), "  ");
        }
      }
      Err(e) => warn(format!("{e:#}")),
    }
  }

  /// Ctrl+G: edits `text` in the external editor and returns the text to
  /// put back on the input line. While the sandbox lock is on, the
  /// supervisor starts the editor (chook itself may not start programs).
  async fn open_editor(&self, text: String) -> String {
    let access = match self.engine.editor_access().await {
      Ok(a) => a,
      Err(e) => {
        print_error(&e);
        return text;
      }
    };
    if !access.exec.iter().any(|p| p == "editor") {
      warn("Ctrl+G is switched off: [sandbox] exec does not list \"editor\"");
      return text;
    }
    if let Some((policy, why)) = &access.policy {
      match policy {
        Policy::Deny => {
          warn(format!("starting the editor is not allowed: {why}"));
          return text;
        }
        Policy::Ask => {
          let question = format!("{}start your editor?", margin());
          use crate::login::Prompter;
          let yes = tokio::task::block_in_place(|| {
            crate::login::Terminal.confirm(&question, true)
          });
          if !yes.unwrap_or(false) {
            return text;
          }
        }
        Policy::Allow => {}
      }
      if access.locked {
        return match self.engine.run_editor(text.clone()).await {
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
    let edited =
      tokio::task::block_in_place(|| editor::edit(&editor::editor(), &text));
    match edited {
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

  async fn save_markdown(&self, file: Option<String>) {
    let markdown = match self.engine.export_markdown().await {
      Ok(Some(m)) => m,
      Ok(None) => return note("nothing to save yet"),
      Err(e) => return print_error(&e),
    };
    let path = match file {
      Some(name) => config::expand_tilde(&name),
      None => PathBuf::from(format!(
        "chook-{}.md",
        chrono::Local::now().format("%Y-%m-%d_%H-%M-%S")
      )),
    };
    match std::fs::write(&path, markdown) {
      Ok(()) => note(format!("saved to {}", path.display())),
      Err(e)
        if e.kind() == std::io::ErrorKind::PermissionDenied
          && self.engine.locked() =>
      {
        warn(format!(
          "cannot write {}: while the sandbox lock is on, chook can only \
           write inside {} (and its own data folder); save there instead, \
           e.g. /save chat.md",
          path.display(),
          self
            .engine
            .root()
            .map(|r| r.display().to_string())
            .unwrap_or_default()
        ))
      }
      Err(e) => print_error(
        &anyhow::Error::from(e)
          .context(format!("cannot write {}", path.display())),
      ),
    }
  }

  async fn copy(&mut self) {
    let text = match self.engine.last_answer().await {
      Ok(Some(text)) => text,
      Ok(None) => return note("no answer to copy yet"),
      Err(e) => return print_error(&e),
    };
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

/// The model with its effort: `gemini-pro at effort high`.
fn describe_model(status: &chook_protocol::Status) -> String {
  match status.effort {
    Some(e) => format!("{} at effort {}", status.model, Effort::from(e)),
    None => status.model.clone(),
  }
}

/// The status line's content from the engine's status.
fn status_line(s: &chook_protocol::Status) -> Status {
  Status {
    model: s.model.clone(),
    effort: s.effort.map(Effort::from),
    provider: s.provider.clone(),
    mode: Mode::from(s.mode).name().to_string(),
    helpers: s.helpers.len(),
    spend: s.budget.spend,
    budget: s.budget.max,
    session_cost: s.session_cost,
    fun: fun::enabled(),
    last: s.last.as_ref().map(chat::last_text),
  }
}

fn helper_state_name(state: HelperState) -> &'static str {
  match state {
    HelperState::Created => "created",
    HelperState::Queued => "queued",
    HelperState::Running => "running",
    HelperState::Done => "done",
    HelperState::Failed => "failed",
    HelperState::Timeout => "timeout",
    HelperState::Interrupted => "interrupted",
    HelperState::Merged => "merged",
  }
}

/// One line per workspace for `/agents`, like `chook --workspaces`.
fn helper_row(h: &chook_protocol::HelperInfo) -> String {
  let mut parts = vec![
    format!("{:<36}", h.workspace),
    format!("{:<11}", helper_state_name(h.state)),
  ];
  parts.push(format!("{:<14}", h.model.as_deref().unwrap_or("-")));
  if let Some(secs) = h.elapsed_secs {
    parts.push(chook_core::helpers::duration(secs));
  }
  if let Some(n) = h.files_changed {
    parts.push(format!("{n} file{}", if n == 1 { "" } else { "s" }));
  }
  if let Some(s) = &h.short_name {
    parts.push(format!("({s})"));
  }
  parts.push(chook_core::workspace::task_summary(&h.task));
  parts.join("  ")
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
    assert_eq!(parse_input("/memory"), cmd(Command::Memory(None)));
    assert_eq!(
      parse_input("/memory landlock rules"),
      cmd(Command::Memory(Some("landlock rules".into())))
    );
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
}
