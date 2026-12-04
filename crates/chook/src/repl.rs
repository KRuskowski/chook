//! Interactive chat: the input box (see [`crate::tui`]), slash commands,
//! multi-line input, and conversations that are saved after every answer.
//!
//! One-shot questions go through here too, so that `chook "q"` followed by
//! `chook -c "follow-up"` continues the same conversation.

use std::collections::HashMap;
use std::fmt::Display;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anstyle::{AnsiColor, Color, Effects, Reset, Style};
use anyhow::Result;
use chook_core::chat::Session;
use chook_core::engine::{Engine, FolderChange, Opening, Start};
use chook_core::events::Sink;
use chook_protocol::{
  self as p, Changed, CompactReason, Decision, Event, HelperState, NoticeKind,
  Outcome, TurnOutcome, TurnSummary,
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
use crate::tui::book::Book;
use crate::tui::focus::Act;
use crate::tui::panel::Target;
use crate::tui::{
  self, Hooks, Item, LiveRead, Picker, Read, Status, Tui, TurnKey,
};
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

/// The first question of a run: its text, a file piped in, and the
/// files of `-a`.
pub struct First {
  pub text: String,
  pub files: Vec<chook_core::attach::Attachment>,
  pub paths: Vec<PathBuf>,
}

/// Runs the interactive chat. `first` is a question to answer before the
/// first prompt (may be empty). `start` says which conversation to load
/// first. With `interactive` false, answer `first` in the loaded
/// conversation and exit.
pub async fn run(
  session: Session,
  opts: TurnOptions,
  first: First,
  interactive: bool,
  start: Start,
  update: Option<chook_core::updates::Check>,
  limits: (Option<usize>, Option<f64>),
) -> Result<ExitCode> {
  let has_files = !first.files.is_empty() || !first.paths.is_empty();
  let one_shot = !interactive && (!first.text.trim().is_empty() || has_files);
  let opening = Opening {
    start: start.clone(),
    one_shot,
    quiet: opts.quiet,
    max_rounds: limits.0,
    max_cost: limits.1,
    hard_limits: false,
  };
  let (mut repl, task) = Repl::new(session, &opening, opts)?;
  set_custom(&repl.engine.custom_commands());
  // The start's hooks draw their lines with the notes, done.
  let _ = repl.engine.settled().await;
  for f in first.files {
    repl.pending.push(f);
  }
  let cwd = std::env::current_dir().unwrap_or_default();
  for path in &first.paths {
    // Asked for on the command line: no question about it.
    let path = cwd.join(path);
    match repl.engine.read_attachment(path.clone()).await {
      Ok((name, bytes)) => {
        let a = chook_core::attach::from_bytes(&name, &bytes)?;
        repl.pending.push(a);
      }
      Err(e) => {
        repl.finish().await;
        drop(repl);
        let _ = task.await;
        // `-a` used to switch the file tools on (now `--agent`).
        let hint = if path.exists() {
          String::new()
        } else {
          " (-a attaches a file; the file tools are on without it)".into()
        };
        return Err(
          e.context(format!("cannot attach {}{hint}", path.display())),
        );
      }
    }
  }
  let first = first.text;
  // A release the last look found shows under the banner; a new look
  // runs in the background.
  if let Some(check) = update.filter(|_| !one_shot) {
    chook_core::updates::spawn(check, repl.engine.sink());
  }
  let code = if one_shot {
    repl.flush_intro();
    // `chook "/review src"` runs the custom command.
    let call = match parse_input(first.trim()) {
      Input::Command(Command::Custom(name, arguments)) => {
        Some(chook_protocol::CustomCommandCall { name, arguments })
      }
      _ => None,
    };
    match repl.ask_with(first.trim().to_string(), call).await {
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
  let restart = repl.restart;
  repl.finish().await;
  drop(repl);
  let _ = task.await;
  if restart {
    return Ok(ExitCode::from(chook_core::relaunch::RESTART_CODE));
  }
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
  /// `/help [NAME]`.
  Help(Option<String>),
  /// `/commands`.
  Commands,
  /// `/output [ID]`.
  Output(Option<u64>),
  /// `/stop ID`.
  Stop(u64),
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
  /// `/undo`: the files of the last turn that changed some.
  Undo,
  /// `/rewind`: a question to go back to before, and what to take back.
  Rewind,
  /// `/init`: a `CHOOK.md` proposed by the model.
  Init,
  /// `/compact [FOCUS]`.
  Compact(Option<String>),
  /// `/context`.
  Context,
  Usage,
  Save(Option<String>),
  Copy,
  /// `/attach [PATH]`.
  Attach(Option<String>),
  /// `/detach [N|all]`.
  Detach(Option<String>),
  /// `/screenshot [full]`: true to pick an area.
  Screenshot(bool),
  Agent(Option<bool>),
  /// `/orchestrate [on|off]`.
  Orchestrate(Option<bool>),
  Mode(Option<String>),
  Permissions,
  Agents,
  /// `/workspaces`: the workspace manager.
  Workspaces,
  Merge(String),
  Drop(String),
  /// `/prune [stale]`: true for the stale ones.
  Prune(bool),
  /// `/prune all`: every workspace whose helper is not at work, a copy
  /// of unmerged work kept.
  PruneAll,
  /// `/watch NAME`: a helper's view (without the input box: its last
  /// events).
  Watch(String),
  /// `/main`: back from a helper's view.
  Main,
  /// `/helpers`.
  Helpers,
  /// `/cancel NAME`.
  Cancel(String),
  /// `/nick NAME NEW`.
  Nick(String, String),
  /// `/answer NAME TEXT`: the user answers a helper's question.
  Answer(String, String),
  /// `/board [KIND|WORDS|keep ID…]`.
  Board(Option<String>),
  /// `/memory [WORDS]`: the memory dialog, or a search in it.
  Memory(Option<String>),
  /// `/documents [keep NAME [project|global]|forget NAME]`.
  Documents(crate::documents_cmd::Arg),
  /// `/history [search WORDS]`.
  History(Option<String>),
  /// `/sessions [rm ID]`.
  Sessions(Option<String>),
  /// `/instructions [global|project]`: the instruction files, or one in
  /// the editor.
  Instructions(Option<String>),
  /// `/mcp [NAME]`: the MCP servers, or one of them.
  Mcp(Option<String>),
  /// `/mcp:SERVER:PROMPT ARGS`: a server's prompt as the next message.
  McpPrompt(String, String, String),
  /// `/hooks [approve NAME]`.
  Hooks(Option<String>),
  /// `/skills`.
  Skills,
  /// `/NAME ARGS` of a custom command.
  Custom(String, String),
  Login(Option<String>),
  Logout(Option<String>),
  Theme(Option<String>),
  /// `/folders`.
  Folders,
  /// `/add-dir [--read-only] PATH`.
  AddDir(String, bool),
  /// `/remove-dir NAME`.
  RemoveDir(String),
  /// `/version` (`/about`).
  Version,
  /// `/status`: the session's setup with what each part means.
  Status,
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
  } else if text.starts_with('/') && line.starts_with('/') {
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
    "/help" | "/?" => Input::Command(Command::Help(arg)),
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
    "/undo" => plain(Command::Undo),
    "/rewind" => plain(Command::Rewind),
    "/init" => plain(Command::Init),
    "/compact" => Input::Command(Command::Compact(arg)),
    "/context" => plain(Command::Context),
    "/usage" | "/cost" => plain(Command::Usage),
    "/save" => Input::Command(Command::Save(arg)),
    "/copy" => plain(Command::Copy),
    "/attach" => Input::Command(Command::Attach(arg)),
    "/detach" => Input::Command(Command::Detach(arg)),
    "/screenshot" => match arg.as_deref() {
      None => Input::Command(Command::Screenshot(true)),
      Some("full") => Input::Command(Command::Screenshot(false)),
      Some(_) => Input::Invalid("use /screenshot, or /screenshot full".into()),
    },
    "/agent" => match arg.as_deref() {
      None => Input::Command(Command::Agent(None)),
      Some("on") => Input::Command(Command::Agent(Some(true))),
      Some("off") => Input::Command(Command::Agent(Some(false))),
      Some(_) => Input::Invalid("use /agent, /agent on or /agent off".into()),
    },
    "/agents" => plain(Command::Agents),
    "/orchestrate" => match arg.as_deref() {
      None => Input::Command(Command::Orchestrate(None)),
      Some("on") => Input::Command(Command::Orchestrate(Some(true))),
      Some("off") => Input::Command(Command::Orchestrate(Some(false))),
      Some(_) => Input::Invalid(
        "use /orchestrate, /orchestrate on or /orchestrate off".into(),
      ),
    },
    "/workspaces" => plain(Command::Workspaces),
    "/helpers" => plain(Command::Helpers),
    "/main" => plain(Command::Main),
    "/cancel" => match arg {
      Some(a) if !a.contains(char::is_whitespace) => {
        Input::Command(Command::Cancel(a))
      }
      _ => Input::Invalid(
        "use /cancel NAME with the name of a helper (see /helpers)".into(),
      ),
    },
    "/nick" => {
      let words: Vec<&str> =
        arg.as_deref().unwrap_or("").split_whitespace().collect();
      match words.as_slice() {
        [name, new] => {
          Input::Command(Command::Nick(name.to_string(), new.to_string()))
        }
        _ => Input::Invalid(
          "use /nick NAME NEW, e.g. /nick login auth (see /helpers)".into(),
        ),
      }
    }
    "/answer" => match arg.as_deref().and_then(|a| {
      a.split_once(char::is_whitespace)
        .map(|(n, t)| (n.to_string(), t.trim().to_string()))
    }) {
      Some((name, text)) if !text.is_empty() => {
        Input::Command(Command::Answer(name, text))
      }
      _ => Input::Invalid(
        "use /answer NAME TEXT, e.g. /answer api use cents".into(),
      ),
    },
    "/board" => Input::Command(Command::Board(arg)),
    "/mode" => Input::Command(Command::Mode(arg)),
    "/mcp" => match arg {
      Some(a) if a.contains(char::is_whitespace) => {
        Input::Invalid("use /mcp, or /mcp NAME with a server's name".into())
      }
      arg => Input::Command(Command::Mcp(arg)),
    },
    prompt if prompt.starts_with("/mcp:") => {
      match prompt["/mcp:".len()..].split_once(':') {
        Some((server, name)) if !server.is_empty() && !name.is_empty() => {
          Input::Command(Command::McpPrompt(
            server.to_string(),
            name.to_string(),
            arg.unwrap_or_default(),
          ))
        }
        _ => Input::Invalid(
          "use /mcp:SERVER:PROMPT [ARGUMENTS] (see /mcp for the prompts)"
            .into(),
        ),
      }
    }
    "/permissions" => plain(Command::Permissions),
    "/hooks" => match arg.as_deref() {
      None => Input::Command(Command::Hooks(None)),
      Some(a) => match a.strip_prefix("approve").map(str::trim) {
        Some(name) if !name.is_empty() => {
          Input::Command(Command::Hooks(Some(name.to_string())))
        }
        _ => Input::Invalid(
          "use /hooks, or /hooks approve NAME (or all) for a project's hook"
            .into(),
        ),
      },
    },
    "/skills" => plain(Command::Skills),
    "/memory" => Input::Command(Command::Memory(arg)),
    "/documents" => match crate::documents_cmd::parse(arg.as_deref()) {
      Ok(a) => Input::Command(Command::Documents(a)),
      Err(e) => Input::Invalid(e),
    },
    "/history" => match arg.as_deref().map(|a| a.split_once(' ')) {
      None => Input::Command(Command::History(None)),
      Some(Some(("search", words))) if !words.trim().is_empty() => {
        Input::Command(Command::History(Some(words.trim().to_string())))
      }
      _ => Input::Invalid(
        "use /history, or /history search WORDS (e.g. /history search \
         staging port)"
          .into(),
      ),
    },
    "/sessions" => match arg.as_deref().map(str::split_whitespace) {
      None => Input::Command(Command::Sessions(None)),
      Some(mut words) => match (words.next(), words.next(), words.next()) {
        (Some("list"), None, None) => Input::Command(Command::Sessions(None)),
        (Some("rm"), Some(id), None) => {
          Input::Command(Command::Sessions(Some(id.to_string())))
        }
        _ => Input::Invalid(
          "use /sessions, or /sessions rm ID with an ID from /sessions".into(),
        ),
      },
    },
    "/instructions" => match arg {
      Some(a) if a.contains(char::is_whitespace) => Input::Invalid(
        "use /instructions, /instructions global or /instructions project"
          .into(),
      ),
      arg => Input::Command(Command::Instructions(arg)),
    },
    "/prune" => match arg.as_deref() {
      None => Input::Command(Command::Prune(false)),
      Some("stale") => Input::Command(Command::Prune(true)),
      Some("all") => Input::Command(Command::PruneAll),
      Some(_) => {
        Input::Invalid("use /prune, /prune stale or /prune all".into())
      }
    },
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
    "/watch" => match arg {
      Some(a) if !a.contains(char::is_whitespace) => {
        Input::Command(Command::Watch(a))
      }
      _ => Input::Invalid("use /watch NAME with the name of a helper".into()),
    },
    "/commands" => plain(Command::Commands),
    "/output" => {
      match arg.as_deref().map(|a| a.trim_start_matches('#').parse()) {
        None => Input::Command(Command::Output(None)),
        Some(Ok(id)) => Input::Command(Command::Output(Some(id))),
        Some(Err(_)) => Input::Invalid(
          "use /output, or /output ID with a number from /commands".into(),
        ),
      }
    }
    "/stop" => {
      match arg.as_deref().map(|a| a.trim_start_matches('#').parse()) {
        Some(Ok(id)) => Input::Command(Command::Stop(id)),
        _ => Input::Invalid(
          "use /stop ID with the number of a command (see /commands)".into(),
        ),
      }
    }
    "/version" | "/about" => plain(Command::Version),
    "/status" => plain(Command::Status),
    "/cluck" => plain(Command::Cluck),
    // Not in the list on purpose.
    "/egg" => plain(Command::Egg),
    "/exit" | "/quit" => plain(Command::Exit),
    "/folders" => plain(Command::Folders),
    "/add-dir" => {
      let text = arg.as_deref().unwrap_or("");
      let (read_only, path) = match text
        .strip_prefix("--read-only")
        .or_else(|| text.strip_prefix("-r "))
      {
        Some(rest) => (true, rest.trim()),
        None => (false, text),
      };
      if path.is_empty() {
        Input::Invalid("usage: /add-dir [--read-only] PATH".into())
      } else {
        Input::Command(Command::AddDir(path.to_string(), read_only))
      }
    }
    "/remove-dir" => match arg {
      Some(name) => Input::Command(Command::RemoveDir(name)),
      None => Input::Invalid(
        "usage: /remove-dir NAME (see /folders for the names)".into(),
      ),
    },
    custom if is_custom(&custom[1..]) => Input::Command(Command::Custom(
      custom[1..].to_string(),
      arg.unwrap_or_default(),
    )),
    _ => Input::Invalid(unknown_command(name)),
  }
}

/// The custom commands of the session: name, argument hint, description
/// (see chook_core::custom_commands), for parsing, completion and /help.
static CUSTOM: std::sync::Mutex<Vec<(String, String, String)>> =
  std::sync::Mutex::new(Vec::new());

/// Makes the custom commands of `list` known to the input.
pub(crate) fn set_custom(list: &chook_protocol::CustomCommandList) {
  *CUSTOM.lock().expect("custom") = list
    .commands
    .iter()
    .map(|c| {
      (
        c.name.clone(),
        c.argument_hint.clone().unwrap_or_default(),
        c.description.clone().unwrap_or_default(),
      )
    })
    .collect();
}

fn is_custom(name: &str) -> bool {
  CUSTOM.lock().expect("custom").iter().any(|c| c.0 == name)
}

/// The description of a custom command candidate (`/review`), for the
/// list under the input box.
pub(crate) fn custom_description(candidate: &str) -> Option<String> {
  let name = candidate.strip_prefix('/')?;
  CUSTOM
    .lock()
    .expect("custom")
    .iter()
    .find(|c| c.0 == name)
    .map(|c| {
      let hint = if c.1.is_empty() {
        String::new()
      } else {
        format!("{} · ", c.1)
      };
      format!("{hint}{}", c.2)
    })
    .filter(|d| !d.is_empty())
}

fn unknown_command(name: &str) -> String {
  chook_protocol::commands::unknown(name)
}

/// The custom commands of the session, for the list under the box and
/// `/help`.
pub(crate) fn custom_commands() -> Vec<crate::slash::Custom> {
  CUSTOM.lock().expect("custom").clone()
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
  // `@pa<Tab>` and `/attach pa<Tab>`: file paths.
  let word_start = before.rfind(char::is_whitespace).map_or(0, |i| i + 1);
  let word = &before[word_start..];
  let attach_arg = before.starts_with("/attach ");
  if word.starts_with('@') || (attach_arg && word_start > 0) {
    let typed = word.strip_prefix('@').unwrap_or(word);
    let start = pos - typed.len();
    let cwd = std::env::current_dir().unwrap_or_default();
    let home = chook_core::paths::home_dir();
    return (
      start,
      crate::attachments::complete_path(typed, &cwd, home.as_deref()),
    );
  }
  if !before.starts_with('/') {
    return (pos, Vec::new());
  }
  let Some((name, rest)) = before.split_once(char::is_whitespace) else {
    let mut names: Vec<String> = chook_protocol::commands::COMMANDS
      .iter()
      .filter(|c| !c.hidden)
      .map(|c| c.name)
      .filter(|c| c.starts_with(before))
      .map(str::to_string)
      .collect();
    let custom: Vec<String> = CUSTOM
      .lock()
      .expect("custom")
      .iter()
      .map(|c| format!("/{}", c.0))
      .filter(|c| c.starts_with(before) && !names.contains(c))
      .collect();
    names.extend(custom);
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

/// [`note`], for the dialogs.
pub(crate) fn note_line(text: &str) {
  note(text);
}

/// [`warn`], for the dialogs.
pub(crate) fn warn_line(text: &str) {
  warn(text);
}

/// The keys that watch a helper: Alt+1 to Alt+9 inline; in the full
/// screen, which has Alt+1 to Alt+7 for its tabs, the Agents tab.
fn watch_keys() -> &'static str {
  if crate::fullscreen::guest::hosted() {
    "the Agents tab (Alt+2)"
  } else {
    "Alt+1 … Alt+9"
  }
}

fn note(text: impl Display) {
  styled(DIM, text);
}

/// How the recap of a continued conversation starts its last question.
const LAST_QUESTION: &str = "last question: ";

/// A note about the conversation at its start: the last question of a
/// continued conversation looks like the user's own message, the rest
/// like any note.
fn intro_note(text: impl Display) {
  let text = text.to_string();
  match text.strip_prefix(LAST_QUESTION) {
    Some(question) => ui::echo(question),
    None => note(text),
  }
}

/// How wide the header is drawn on stderr: the terminal's width, or 100
/// columns when stderr is not a terminal.
fn stderr_header_look() -> crate::header::Look<'static> {
  crate::header::Look {
    columns: if ui::stderr_layout() {
      ui::columns()
    } else {
      100
    },
    colors: stderr_colors(),
    logo: None,
  }
}

/// The header without the input box (`chook -i` with redirected input or
/// output): on stderr with the notes, plain text unless that is a
/// terminal.
fn print_header_plain(header: &crate::header::Header) {
  for line in crate::header::lines(header, &stderr_header_look()) {
    eprintln!("{line}");
  }
  ui::wrote();
}

/// `/status`: the session's setup, each part with what it means.
fn print_status(header: &crate::header::Header) {
  ui::gap();
  for line in crate::header::details(header, &stderr_header_look()) {
    eprintln!("{line}");
  }
  ui::wrote();
}

/// The output of the continued conversation's last command, as the
/// model got it (Ctrl+O before this session ran a command).
fn show_saved_output(line: &str, output: &str) {
  let ran = chook_core::run::read_result(output);
  let status = ran.as_ref().map_or("", |r| r.status);
  note(format!(
    "the last command of this conversation, `{}`: {status}",
    clip_line(line, 70)
  ));
  let lines: Vec<&str> = match &ran {
    Some(r) => r.output.clone(),
    None => output.lines().collect(),
  };
  if lines.is_empty() {
    note("(no output)");
    return;
  }
  let th = theme::current();
  let colors = stdout_colors();
  for line in lines {
    println!("{}", ui::paint(th.dim, &format!("  {line}"), colors));
  }
}

/// The first line of `text`, at most `max` characters.
fn clip_line(text: &str, max: usize) -> String {
  let first = text.lines().next().unwrap_or("");
  let mut out: String = first.chars().take(max).collect();
  if first.chars().count() > max || text.lines().count() > 1 {
    out.push('…');
  }
  out
}

fn warn(text: impl Display) {
  styled(YELLOW, text);
}

/// The note about a newer release, under the banner.
fn update_line(
  version: &str,
  current: &str,
  url: &str,
  how: Option<&str>,
) -> String {
  let line = format!("chook {version} is out (you have {current}): {url}");
  match how {
    Some(how) => format!("{line}\n{how}"),
    None => line,
  }
}

fn print_error(e: &anyhow::Error) {
  print_error_text(&format!("{e:#}"));
}

fn print_error_text(text: &str) {
  let label = ui::paint(RED, "error:", stderr_colors());
  ui::eprint_text(&format!("{label} {text}"));
}

/// `2 files: src/a.rs, src/b.rs` or `no file changes`, for the list of
/// `/rewind`.
fn checkpoint_files_label(t: &p::CheckpointTurn) -> String {
  let mut parts = Vec::new();
  if !t.files.is_empty() {
    let names: Vec<&str> =
      t.files.iter().take(3).map(|f| f.path.as_str()).collect();
    let more = t.files.len().saturating_sub(3);
    parts.push(format!(
      "{} {}: {}{}",
      t.files.len(),
      if t.files.len() == 1 { "file" } else { "files" },
      names.join(", "),
      if more > 0 {
        format!(" and {more} more")
      } else {
        String::new()
      }
    ));
  }
  if !t.merges.is_empty() {
    parts.push(format!(
      "merged {}",
      t.merges
        .iter()
        .map(|m| m.helper.as_str())
        .collect::<Vec<_>>()
        .join(", ")
    ));
  }
  if parts.is_empty() {
    "no file changes".to_string()
  } else {
    parts.join(" · ")
  }
}

/// What a rewind does to each file, one line each.
fn rewind_lines(r: &p::Rewound) -> Vec<String> {
  let mut out = Vec::new();
  for f in &r.files {
    let action = match f.action {
      p::RewindAction::Restore => "restore",
      p::RewindAction::Recreate => "bring back",
      p::RewindAction::Remove => "remove",
      p::RewindAction::RemoveFolder => "remove the folder",
      p::RewindAction::RecreateFolder => "bring back the folder",
      p::RewindAction::Nothing => continue,
    };
    let line = match (f.outcome, &f.detail) {
      (p::RewindOutcome::Done, _) => format!("  {action} {}", f.path),
      (_, Some(why)) => format!("  {action} {} — {why}", f.path),
      (_, None) => format!("  {action} {}", f.path),
    };
    out.push(line);
  }
  if out.is_empty() {
    out.push("  (no files to put back)".to_string());
  }
  out
}

fn print_notices(lines: &[p::NoticeLine]) {
  for n in lines {
    print_notice(n.kind, &n.text);
  }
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

/// The engine's events for the chat: helper updates and the helpers' own
/// events go to the book (the panel and the helper views read it) and
/// helper lines are drawn as they come (they show up even while the input
/// box waits); everything else goes to the chat's own loop.
fn chat_sink(tx: mpsc::UnboundedSender<Event>, book: Arc<Mutex<Book>>) -> Sink {
  Arc::new(move |event| match event {
    Event::HelperUpdate {
      name,
      workspace,
      state,
      model,
      text,
      outcome,
      task,
    } => {
      {
        let mut book = book.lock().expect("book");
        book.update(&name, &workspace, state, model.as_deref(), Instant::now());
        book.set_task(&workspace, task.clone());
        if let Some(text) = &text {
          book.set_result(&workspace, text);
        }
      }
      let line = HelperLine {
        name: &name,
        workspace: &workspace,
        state,
        model: model.as_deref(),
        task: task.as_deref(),
      };
      helper_line(&line, text, outcome)
    }
    Event::Helper {
      name,
      workspace,
      event,
    } => book.lock().expect("book").event(&name, &workspace, *event),
    // The panel and the helper's view show these; the chat prints a line
    // for some of them.
    Event::HelperQuestion {
      ref name,
      ref workspace,
      ref question,
    } => {
      book
        .lock()
        .expect("book")
        .question(name, workspace, question.clone());
      let _ = tx.send(event);
    }
    Event::HelperQuestionResolved {
      ref name,
      ref workspace,
      id,
      by,
      ref answer,
    } => {
      book.lock().expect("book").question_resolved(
        name,
        workspace,
        id,
        by,
        answer.as_deref(),
      );
      let _ = tx.send(event);
    }
    Event::HelperReport {
      ref name,
      ref workspace,
      ref report,
    } => {
      if !workspace.is_empty() {
        book
          .lock()
          .expect("book")
          .report(name, workspace, report.clone());
      }
      let _ = tx.send(event);
    }
    other => {
      match &other {
        Event::ApprovalRequested(_) | Event::ContinueRequested(_) => {
          book.lock().expect("book").main_asking = true
        }
        Event::ApprovalResolved { .. } | Event::ContinueResolved { .. } => {
          book.lock().expect("book").main_asking = false
        }
        _ => {}
      }
      let _ = tx.send(other);
    }
  })
}

/// What the chat says when a limit ended a turn.
fn limit_note(s: &chook_protocol::TurnSummary) -> String {
  let why = match s.limit.as_deref() {
    Some("loop") => "the model kept making the same tool calls".to_string(),
    Some("max_turn_cost") => {
      "this question reached your cost limit ([agent] max_turn_cost)".into()
    }
    Some("max_rounds") => {
      format!("{} rounds of tool calls (--max-turns)", s.max_rounds)
    }
    _ => format!("{} rounds of tool calls", s.max_rounds),
  };
  if s.summarized {
    format!(
      "stopped: {why}; the answer above sums up what was found so far (say \
       \"continue\" to let the model go on)"
    )
  } else {
    format!(
      "stopped: {why}, without a final answer; say \"continue\" to let the \
       model go on"
    )
  }
}

/// What a helper's line in the conversation says (without the panel).
struct HelperLine<'a> {
  name: &'a str,
  workspace: &'a str,
  state: HelperState,
  model: Option<&'a str>,
  task: Option<&'a str>,
}

/// The line of a helper agent beside the conversation. While the helper
/// panel is on screen it shows the running helpers, so only the final
/// lines are printed.
fn helper_line(
  line: &HelperLine,
  text: Option<String>,
  outcome: Option<Outcome>,
) {
  let HelperLine {
    name,
    workspace,
    state,
    model,
    task,
  } = *line;
  let active = matches!(
    state,
    HelperState::Created | HelperState::Queued | HelperState::Running
  );
  match (text, outcome) {
    (Some(text), Some(outcome)) => {
      crate::anim::background_finish(workspace, anim_outcome(outcome), &text)
    }
    // A finished helper renamed: nothing to draw.
    _ if !active => {}
    _ if tui::panel_active() => {}
    _ => {
      let shown = if name == workspace {
        workspace.to_string()
      } else {
        format!("{name} · {workspace}")
      };
      let model = model.unwrap_or("?");
      let mut label = if state == HelperState::Queued {
        format!("{shown} ({model}) queued")
      } else {
        format!("{shown} ({model}) working…")
      };
      if let Some(task) = task {
        label.push_str(&format!(" · {task}"));
      }
      // One row: a line the terminal wraps would throw the animated
      // lines' count of rows off.
      let label =
        crate::wrap::truncate(&label, ui::columns().saturating_sub(16));
      crate::anim::background_set(workspace, &label);
    }
  }
}

/// One board entry for `/board`: `#3 [claim] api: text (lib.rs) · 14:02`.
fn board_line(e: &chook_protocol::BoardEntry) -> String {
  let colors = stderr_colors();
  let t = crate::theme::current();
  let mut line = format!(
    "{} {} {}: {}",
    ui::paint(t.dim, &format!("#{}", e.id), colors),
    ui::paint(t.heading, &format!("[{}]", e.kind.name()), colors),
    e.author,
    e.text
  );
  let mut meta = Vec::new();
  if !e.paths.is_empty() {
    meta.push(e.paths.join(", "));
  }
  if let Some(at) = chrono::DateTime::from_timestamp(e.at, 0) {
    let local: chrono::DateTime<chrono::Local> = at.into();
    meta.push(local.format("%H:%M").to_string());
  }
  if let Some(note) = &e.promoted {
    meta.push(format!("kept as [{note}]"));
  }
  if !meta.is_empty() {
    line.push_str(&ui::paint(
      t.dim,
      &format!(" · {}", meta.join(" · ")),
      colors,
    ));
  }
  line
}

fn anim_outcome(o: Outcome) -> crate::anim::Outcome {
  match o {
    Outcome::Done => crate::anim::Outcome::Done,
    Outcome::Failed => crate::anim::Outcome::Failed,
    Outcome::Skipped => crate::anim::Outcome::Skipped,
  }
}

/// What the chat keeps of a running command: its last lines.
#[derive(Debug, Default)]
struct LiveCommand {
  command: String,
  background: bool,
  /// The `tool_started` line it belongs to.
  tool_id: Option<String>,
  /// The last complete lines.
  lines: std::collections::VecDeque<String>,
  /// The line being written.
  partial: String,
  /// Lines in all.
  count: u64,
}

impl LiveCommand {
  /// Adds output; keeps the last few lines.
  fn push(&mut self, text: &str) {
    for c in text.chars() {
      if c == '\n' {
        let line = std::mem::take(&mut self.partial);
        self.lines.push_back(line);
        self.count += 1;
        while self.lines.len() > 8 {
          self.lines.pop_front();
        }
      } else if self.partial.len() < 4096 {
        self.partial.push(c);
      }
    }
  }

  /// The last `n` lines, the one being written included.
  fn last(&self, n: usize) -> Vec<String> {
    let mut all: Vec<String> = self.lines.iter().cloned().collect();
    if !self.partial.is_empty() {
      all.push(self.partial.clone());
    }
    let skip = all.len().saturating_sub(n);
    all.split_off(skip)
  }
}

struct Repl {
  engine: Engine,
  events: mpsc::UnboundedReceiver<Event>,
  /// The session's helpers, for the panel and the helper views.
  book: Arc<Mutex<Book>>,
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
  /// The notes under the banner are out; later ones are printed as they
  /// come.
  intro_done: bool,
  /// The header is out (it stands for the agent's status line).
  header_shown: bool,
  /// The session's first `session_started` was seen.
  started: bool,
  /// The session started with a saved conversation (`chook -c`, `chook
  /// --resume ID`, a restart): it is drawn under the header.
  resumed_at_start: bool,
  /// The last command of the continued conversation and its saved
  /// output, for Ctrl+O before this session ran one.
  past_output: Option<(String, String)>,
  /// The approval keys were explained once.
  legend_shown: bool,
  /// The answer of the request that runs.
  request: Option<chat::Request>,
  /// When the running turn started (its first request), for the time on
  /// the working line.
  turn_started: Option<Instant>,
  /// Lines of tool calls that are still running, by id.
  tasks: HashMap<String, crate::anim::Task>,
  /// The line of a compaction that runs.
  compacting: Option<crate::anim::Task>,
  /// The model's commands of this session, for their live output.
  commands: HashMap<u64, LiveCommand>,
  /// The last command that ended, for Ctrl+O.
  last_command: Option<u64>,
  /// A panel action asked for during a turn, done after it.
  after_turn: Option<(Act, String)>,
  /// The session asked its launcher to start it again with other
  /// folders (see chook_core::relaunch): leave and exit with its code.
  restart: bool,
  /// Files for the next message.
  pending: crate::attachments::Pending,
  /// How this terminal shows images.
  graphics: crate::attachments::Graphics,
  /// What was typed while the model worked and waits, oldest first.
  steer: Vec<Steer>,
  /// Turns a message from the live box started (the one it was meant
  /// for had just ended), still to be followed.
  extra_turns: usize,
  /// Keys of the live box that came during an approval, for after it.
  live_later: Vec<LiveRead>,
  /// Lists for the menu under the box that take a while to make.
  menu_cache: Arc<MenuCache>,
}

/// Lists for the menu under the box, kept for a few seconds so that
/// typing does not read them again at every key.
#[derive(Default)]
struct MenuCache {
  /// Id, title, details.
  sessions: Cached<Vec<(String, String, String)>>,
  /// Name, model.
  providers: Cached<Vec<(String, String)>>,
}

/// A list and when it was made.
type Cached<T> = Mutex<Option<(Instant, T)>>;

/// How long [`MenuCache`] keeps a list.
const MENU_CACHE: Duration = Duration::from_secs(10);

/// The list in `slot` while it is fresh, else made anew by `make`.
fn cached<T: Clone>(slot: &Cached<T>, make: impl FnOnce() -> T) -> T {
  let mut slot = slot.lock().expect("menu cache");
  if let Some((at, list)) = slot.as_ref()
    && at.elapsed() < MENU_CACHE
  {
    return list.clone();
  }
  let list = make();
  *slot = Some((Instant::now(), list.clone()));
  list
}

/// Something typed while the model worked: a message queued in the
/// engine (with its id), or a line the chat holds until the turn is over
/// (a command that needs the session idle, and everything after it, so
/// that the order stays).
struct Steer {
  id: Option<u64>,
  text: String,
  files: Vec<chook_core::attach::Attachment>,
}

/// How often the live box looks for keys while the model works.
const LIVE_POLL: Duration = Duration::from_millis(25);

impl Repl {
  fn new(
    session: Session,
    opening: &Opening,
    opts: TurnOptions,
  ) -> Result<(Repl, JoinHandle<()>)> {
    let (tx, rx) = mpsc::unbounded_channel();
    let book = Arc::new(Mutex::new(Book::default()));
    let (engine, task) =
      Engine::start(session, opening.clone(), chat_sink(tx, book.clone()))?;
    let mut repl = Repl {
      engine,
      events: rx,
      book,
      opts,
      clipboard: None,
      one_shot: opening.one_shot,
      prefill: String::new(),
      tui: None,
      intro: Vec::new(),
      intro_done: false,
      header_shown: false,
      started: false,
      resumed_at_start: false,
      past_output: None,
      legend_shown: false,
      request: None,
      turn_started: None,
      tasks: HashMap::new(),
      compacting: None,
      commands: HashMap::new(),
      last_command: None,
      after_turn: None,
      restart: false,
      pending: crate::attachments::Pending::default(),
      graphics: crate::attachments::this_terminal(),
      steer: Vec::new(),
      extra_turns: 0,
      live_later: Vec::new(),
      menu_cache: Arc::default(),
    };
    repl.drain();
    // A question at a limit asks on the terminal (see `on_event`).
    repl.engine.set_continue_prompts(true);
    // `@api/...` names a folder of a session with several.
    let folders = repl.engine.status().folders;
    if folders.len() > 1 {
      crate::attachments::set_folders(
        folders
          .into_iter()
          .map(|f| (f.name, PathBuf::from(f.path)))
          .collect(),
      );
    }
    Ok((repl, task))
  }

  /// What the header at the start shows (see [`crate::header`]).
  fn header(&self) -> crate::header::Header {
    let status = self.engine.status();
    crate::header::Header {
      version: env!("CARGO_PKG_VERSION").to_string(),
      provider: status.provider,
      model: status.model,
      rows: self.engine.summary(),
    }
  }

  /// Prints the notes for the start of the session. The agent's status
  /// line is the header (printed before them in the input box's chat,
  /// here in the plain one); a question on the command line keeps its
  /// short line.
  fn flush_intro(&mut self) {
    self.drain();
    for line in std::mem::take(&mut self.intro) {
      if !self.one_shot && line.starts_with("agent mode") {
        if !self.header_shown {
          self.header_shown = true;
          print_header_plain(&self.header());
        }
        continue;
      }
      intro_note(line);
    }
    self.intro_done = true;
  }

  /// Handles the events that are there, without waiting.
  fn drain(&mut self) {
    while let Ok(event) = self.events.try_recv() {
      self.on_event(event);
    }
  }

  /// Draws the events of a turn until it ends; Ctrl+C empties the live
  /// box, or cancels the turn. [`Repl::follow_rest`] comes after it.
  async fn follow_turn(&mut self) -> TurnSummary {
    self
      .follow_turn_inner(false)
      .await
      .expect("a turn that runs ends")
  }

  /// After a turn: the turns that messages typed meanwhile started, then
  /// the box gives the keys back.
  async fn follow_rest(&mut self) {
    loop {
      let summary = if self.extra_turns > 0 {
        self.extra_turns -= 1;
        self.follow_turn_inner(false).await
      } else if self.steer.iter().any(|s| s.id.is_some()) {
        self.follow_turn_inner(true).await
      } else {
        break;
      };
      if let Some(s) = summary {
        self.footer(&s);
        self.turn_notes(&s);
        if let Some(back) = &s.returned {
          self.put_back(back);
        }
      }
    }
    self.live_finish();
  }

  /// What a turn's end says, beyond its footer.
  fn turn_notes(&self, s: &TurnSummary) {
    match s.outcome {
      TurnOutcome::Stopped if s.nothing => {
        note("stopped before the answer began; the message was not kept")
      }
      TurnOutcome::Stopped => note(
        "answer stopped; what happened so far stays in the conversation \
         (/retry asks again)",
      ),
      TurnOutcome::Quit => note(
        "stopped at your request; the conversation so far is kept (/retry \
         asks again)",
      ),
      TurnOutcome::Rounds => warn(limit_note(s)),
      TurnOutcome::Error => {
        print_error_text(s.error.as_deref().unwrap_or("the request failed"))
      }
      TurnOutcome::Answer => {}
    }
  }

  /// The box takes keys while the model works (see [`Tui::live_start`]).
  fn live_begin(&mut self) {
    if let Some(tui) = &mut self.tui {
      tui.live_start("");
    }
  }

  /// The box gives the keys back; what is typed in it stays for later.
  fn live_finish(&mut self) {
    let live = self.tui.as_ref().is_some_and(Tui::live);
    if live {
      if let Some(Err(e)) = self.with_tui(|tui, hooks| tui.live_end(hooks)) {
        print_error(&e.into());
      }
    } else if let Some(tui) = &mut self.tui {
      tui.turn_keys_off();
    }
  }

  /// `text` back into the box: the live one, or the next one.
  fn put_back(&mut self, text: &str) {
    let live = self.tui.as_mut().is_some_and(|t| t.live_put(text));
    if !live {
      self.prefill = if self.prefill.trim().is_empty() {
        text.to_string()
      } else {
        format!("{}\n{text}", self.prefill.trim_end())
      };
    }
  }

  /// A note in the live box's status line, or a line in the
  /// conversation without one.
  fn live_note(&mut self, text: &str) {
    match &mut self.tui {
      Some(tui) if tui.live() => tui.live_hint(text),
      _ => note(text),
    }
  }

  /// What waits, for the rows above the box: the text and whether it
  /// waits for the end of the turn.
  fn steer_rows(&self) -> Vec<(String, bool)> {
    self
      .steer
      .iter()
      .map(|s| (s.text.clone(), s.id.is_none()))
      .collect()
  }

  /// The keys typed into the live box since the last look.
  async fn live_tick(&mut self) {
    let mut reads = std::mem::take(&mut self.live_later);
    let rows = self.steer_rows();
    match self.with_tui(|tui, hooks| tui.live_poll(hooks, &rows)) {
      Some(Ok(more)) => reads.extend(more),
      Some(Err(e)) => print_error(&e.into()),
      None => {}
    }
    for read in reads {
      // Boxed: an action may run a command that follows a turn again.
      Box::pin(self.live_act(read)).await;
    }
  }

  /// Does what a key of the live box asks for.
  async fn live_act(&mut self, read: LiveRead) {
    match read {
      LiveRead::Line(line) => self.live_line(line).await,
      LiveRead::Editor(text) => {
        // The editor has the terminal; the answer goes on meanwhile and
        // is drawn once it closes.
        self.live_finish();
        crate::anim::pause();
        tui::set_echo(true);
        let text = self.open_editor(text).await;
        crate::anim::resume();
        if let Some(tui) = &mut self.tui {
          tui.live_start(&text);
        }
      }
      LiveRead::Withdraw => self.withdraw_last(),
      LiveRead::Stop => self.stop(),
      LiveRead::ShowOutput => self.show_output(None),
      LiveRead::Turn(TurnKey::Switch(Target::Helper(ws))) => {
        self.live_finish();
        self.watch_helper(ws, true).await;
        self.live_begin();
      }
      LiveRead::Turn(TurnKey::Switch(Target::Main)) => {}
      LiveRead::Turn(TurnKey::Act(Act::Cancel, ws)) => self.cancel_helper(&ws),
      LiveRead::Turn(TurnKey::Act(act, ws)) => {
        self.after_turn = Some((act, ws))
      }
    }
  }

  /// Enter in the live box: a message steers the turn (it is queued for
  /// its next step); a command runs now if it can, else after the turn.
  /// Once something waits for the end of the turn, everything typed
  /// after it waits too, so that the order stays.
  async fn live_line(&mut self, line: String) {
    let holding = self.steer.iter().any(|s| s.id.is_none());
    let input = parse_input(&line);
    match input {
      Input::Empty => {}
      Input::Invalid(msg) => {
        // Never lost: back into the box, to be put right.
        self.live_note(&msg);
        self.put_back(line.trim_end());
      }
      Input::Text(text) if !holding => self.steer_message(text).await,
      Input::Command(command)
        if !holding && chook_protocol::commands::runs_while_busy(&line) =>
      {
        if let Command::Watch(_) = command {
          self.live_finish();
          self.command(command).await;
          self.live_begin();
          return;
        }
        ui::echo(line.trim_end());
        self.command(command).await;
      }
      _ => {
        let name = line.split_whitespace().next().unwrap_or("").to_string();
        self.steer.push(Steer {
          id: None,
          text: line,
          files: Vec::new(),
        });
        let note = if name.starts_with('/') && !holding {
          format!("{name} needs the session idle: it runs after this turn")
        } else {
          "this waits for the end of the turn, after what waits before it"
            .to_string()
        };
        self.live_note(&note);
      }
    }
  }

  /// A message typed while the model works: queued for the turn's next
  /// step, with the files attached to it.
  async fn steer_message(&mut self, text: String) {
    let Some(files) = self.files_for(&text).await else {
      self.put_back(&text);
      return;
    };
    if text.trim().is_empty() && files.is_empty() {
      return;
    }
    let accepted = self.engine.send_with(text.clone(), files.clone());
    match accepted.id {
      Some(id) => self.steer.push(Steer {
        id: Some(id),
        text,
        files,
      }),
      None => {
        // The turn ended just now: the message starts the next one.
        ui::echo(text.trim_end());
        self.extra_turns += 1;
      }
    }
  }

  /// Up or Esc on the empty live box: what was queued last comes back
  /// into it (with its files), unless the model has it already.
  fn withdraw_last(&mut self) {
    let Some(last) = self.steer.pop() else {
      return;
    };
    let back = match last.id {
      None => Some((last.text, last.files)),
      Some(id) => self.engine.withdraw(Some(id)).map(|(_, t, f)| (t, f)),
    };
    match back {
      Some((text, files)) => {
        self.pending.restore(files);
        self.put_back(&text);
      }
      None => self.live_note("that message went to the model already"),
    }
  }

  /// The next line held for the end of the turn, if nothing is queued
  /// in the engine before it.
  fn next_held(&mut self) -> Option<Steer> {
    match self.steer.first() {
      Some(s) if s.id.is_none() => Some(self.steer.remove(0)),
      _ => None,
    }
  }

  /// Follows a turn until its end (None when `waiting` for a turn that
  /// queued messages start, and they were all taken back instead).
  async fn follow_turn_inner(
    &mut self,
    mut waiting: bool,
  ) -> Option<TurnSummary> {
    let mut tick = tokio::time::interval(Duration::from_millis(100));
    let mut keys = tokio::time::interval(LIVE_POLL);
    keys.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    self.live_begin();
    loop {
      if waiting && !self.steer.iter().any(|s| s.id.is_some()) {
        return None;
      }
      let live = self.tui.as_ref().is_some_and(Tui::live);
      let event = tokio::select! {
        e = self.events.recv() => e,
        _ = tokio::signal::ctrl_c() => {
          // Text in the box goes first, as Ctrl+C does in the idle box.
          let cleared = self.tui.as_mut().is_some_and(Tui::live_clear);
          if !cleared {
            self.stop();
          }
          continue;
        }
        _ = tick.tick() => {
          if let Some(r) = &mut self.request {
            r.tick();
          }
          self.turn_tick().await;
          continue;
        }
        _ = keys.tick(), if live => {
          self.live_tick().await;
          continue;
        }
      };
      let Some(event) = event else {
        return Some(TurnSummary {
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
          limit: None,
          summarized: false,
        });
      };
      if let Event::MessageInjected { new_turn: true, .. } = &event {
        waiting = false;
      }
      if let Event::TurnFinished(summary) = event {
        self.end_request();
        self.turn_started = None;
        return Some(summary);
      }
      self.on_event(event);
    }
  }

  /// Now and then while the main agent works: the panel keys, and the
  /// footer redrawn where the panel or the status changed.
  async fn turn_tick(&mut self) {
    let key = self.tui.as_mut().and_then(Tui::turn_key);
    match key {
      Some(TurnKey::Switch(Target::Helper(ws))) => {
        self.watch_helper(ws, true).await
      }
      Some(TurnKey::Act(Act::Cancel, ws)) => self.cancel_helper(&ws),
      // The others change the session: after the turn.
      Some(TurnKey::Act(act, ws)) => self.after_turn = Some((act, ws)),
      Some(TurnKey::Switch(Target::Main)) | None => {}
    }
    let status = self.status();
    if let Some(tui) = &mut self.tui {
      let _ = tokio::task::block_in_place(|| tui.refresh_idle(status));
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
      Event::SessionStarted {
        notes,
        resumed,
        messages,
        ..
      } => {
        // Later conversations report their notes in the command's
        // result.
        if !self.started {
          self.started = true;
          self.resumed_at_start = resumed && messages > 0;
          self.intro.extend(notes);
        }
        Ok(())
      }
      Event::RequestStarted { model } => {
        self.end_request();
        self.compacting = None;
        let provider = self.engine.status().provider;
        let turn = *self.turn_started.get_or_insert_with(Instant::now);
        self.request =
          Some(chat::Request::start(&self.opts, &model, &provider, turn));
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
        // A merge says so only in its line: the panel shows it too.
        if tool.as_deref() == Some("request_merge")
          && outcome == Outcome::Done
          && let Some(name) = detail
            .as_deref()
            .and_then(|d| d.strip_prefix("merged "))
            .and_then(|d| d.split_whitespace().next())
        {
          let mut book = self.book.lock().expect("book");
          if let Some(ws) = book.resolve(name) {
            book.merged(&ws);
          }
        }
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
        if tool.as_deref() == Some("run_command") {
          self.show_command_tail(&id);
        }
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
        // What is being typed into the live box stays there: the question
        // waits until the typing pauses, then has the keys.
        let rows = self.steer_rows();
        match self.with_tui(|tui, hooks| tui.live_pause(hooks, &rows)) {
          Some(Ok(reads)) => self.live_later.extend(reads),
          Some(Err(e)) => print_error(&e.into()),
          None => {}
        }
        crate::anim::background_hide();
        let legend = &mut self.legend_shown;
        let (decision, reason, choice) = tokio::task::block_in_place(|| {
          crate::approval::ask(&request, legend)
        });
        crate::anim::background_show();
        if let Some(tui) = &mut self.tui {
          tui.live_resume();
        }
        self
          .engine
          .answer_approval(request.id, decision, reason, choice)
      }
      Event::ContinueRequested(request) => {
        crate::anim::background_hide();
        let go = tokio::task::block_in_place(|| {
          crate::approval::ask_continue(&request.text, &request.more)
        });
        crate::anim::background_show();
        use crate::approval::Continue;
        match go {
          Continue::Go => self.engine.answer_continue(request.id, true),
          // Nobody to ask (no terminal): stop, with a summary.
          Continue::Stop | Continue::NoTerminal => {
            self.engine.answer_continue(request.id, false)
          }
          Continue::Cancel => {
            self.stop();
            Ok(())
          }
        }
      }
      Event::ContinueResolved { .. } => Ok(()),
      // Only `chook serve` says so; the terminal's commands come here.
      Event::RequestWaiting { .. } | Event::ModelsChanged { .. } => Ok(()),
      Event::Notice { kind, text } => {
        print_notice(kind, &text);
        Ok(())
      }
      Event::UpdateAvailable {
        version,
        current,
        url,
        note: how,
      } => {
        let line = update_line(&version, &current, &url, how.as_deref());
        if self.intro_done {
          note(line);
        } else {
          self.intro.push(line);
        }
        Ok(())
      }
      Event::Error { message } => {
        print_error_text(&message);
        Ok(())
      }
      Event::UserMessage { attachments, .. } => {
        // An indexing that did not finish said why in a notice.
        let left: Vec<String> = self
          .tasks
          .keys()
          .filter(|k| k.starts_with("doc:"))
          .cloned()
          .collect();
        for key in left {
          // Dropped, the line goes away.
          drop(self.tasks.remove(&key));
        }
        self.show_files(&attachments);
        Ok(())
      }
      Event::DocumentIndexing {
        name,
        stage,
        done,
        total,
      } => {
        let label =
          crate::documents_cmd::indexing_label(&name, &stage, done, total);
        let key = format!("doc:{name}");
        match self.tasks.get(&key) {
          Some(task) => task.set_label(&label),
          None => {
            self.tasks.insert(key, crate::anim::Task::start(&label));
          }
        }
        Ok(())
      }
      Event::CheckpointRecorded { files, .. } => {
        let n = files.len();
        note(format!(
          "chook kept what {} {} before; /undo puts {} back",
          if n == 1 {
            "the file".to_string()
          } else {
            format!("the {n} files")
          },
          if n == 1 { "was" } else { "were" },
          if n == 1 { "it" } else { "them" }
        ));
        Ok(())
      }
      // `/rewind` prints what it did itself.
      Event::Rewound(_) => Ok(()),
      // A page web_fetch indexed: its own line says so.
      Event::DocumentIndexed { document } if document.url.is_some() => Ok(()),
      Event::WebFetched { .. } | Event::WebSearched { .. } => Ok(()),
      Event::DocumentIndexed { document } => {
        let (title, detail) = crate::documents_cmd::indexed_lines(&document);
        let task = self
          .tasks
          .remove(&format!("doc:{}", document.name))
          .unwrap_or_else(|| crate::anim::Task::start(""));
        task.finish(crate::anim::Outcome::Done, Some(&title), Some(&detail));
        Ok(())
      }
      Event::ToolAttachments { attachments, .. } => {
        self.show_files(&attachments);
        Ok(())
      }
      Event::CompactionStarted { reason } => {
        let label = match reason {
          CompactReason::Manual => "compacting the conversation",
          CompactReason::Auto => {
            "the context window is filling up: compacting the conversation"
          }
          CompactReason::Overflow => "compacting the conversation to fit",
        };
        self.compacting = Some(crate::anim::Task::start(label));
        Ok(())
      }
      Event::ContextCompacted(c) => {
        let task = self
          .compacting
          .take()
          .unwrap_or_else(|| crate::anim::Task::start(""));
        let (title, detail) = compacted_lines(&c);
        task.finish(crate::anim::Outcome::Done, Some(&title), Some(&detail));
        Ok(())
      }
      Event::ContextRecalled {
        passages,
        messages,
        conversations,
      } => {
        note(recalled_line(passages, &messages, &conversations));
        Ok(())
      }
      Event::TurnFinished(_) => {
        self.compacting = None;
        self.turn_started = None;
        Ok(())
      }
      Event::CommandStarted {
        id,
        command,
        background,
        tool_id,
        ..
      } => {
        self.commands.insert(
          id,
          LiveCommand {
            command,
            background,
            tool_id,
            ..LiveCommand::default()
          },
        );
        Ok(())
      }
      Event::CommandOutput { id, text } => {
        if let Some(c) = self.commands.get_mut(&id) {
          c.push(&text);
          let lines = c.last(crate::anim::TAIL_LINES);
          if let Some(task) =
            c.tool_id.as_ref().and_then(|t| self.tasks.get_mut(t))
          {
            task.set_tail(&lines);
          }
        }
        Ok(())
      }
      Event::CommandFinished {
        id,
        exit_code,
        timed_out,
        stopped,
        error,
        duration_ms,
        ..
      } => {
        self.last_command = Some(id);
        // A background command's end comes whenever: a line of its own.
        if let Some(c) = self.commands.get(&id)
          && c.background
        {
          let how = match (error, exit_code) {
            (Some(e), _) => format!("not started: {e}"),
            _ if timed_out => "timed out".to_string(),
            _ if stopped => "stopped".to_string(),
            (None, Some(code)) => format!("exit {code}"),
            (None, None) => "ended".to_string(),
          };
          let outcome = if exit_code == Some(0) {
            crate::anim::Outcome::Done
          } else {
            crate::anim::Outcome::Failed
          };
          let secs = duration_ms as f64 / 1000.0;
          crate::anim::background_finish(
            &format!("command-{id}"),
            outcome,
            &format!(
              "command {id} `{}` ended: {how} after {secs:.1} s · /output \
               {id} shows its output",
              clip_line(&c.command, 60)
            ),
          );
        }
        Ok(())
      }
      Event::ApprovalResolved { .. }
      | Event::StatusChanged(_)
      | Event::UsageUpdated(_)
      | Event::HelperUpdate { .. }
      | Event::Helper { .. }
      | Event::McpServer(_)
      | Event::HookFinished { .. }
      | Event::TasksUpdated { .. } => Ok(()),
      Event::HelperQuestion { name, question, .. } => {
        let options = if question.options.is_empty() {
          String::new()
        } else {
          format!(" ({})", question.options.join(", "))
        };
        if question.escalated {
          let from = question
            .note
            .map(|n| format!(" · the orchestrator: {n}"))
            .unwrap_or_default();
          warn(format!(
            "{name} asks you: {}{options}{from} · answer with /answer \
             {name} TEXT",
            question.question
          ));
        } else {
          note(format!(
            "{name} asks the orchestrator: {}{options}",
            question.question
          ));
        }
        Ok(())
      }
      Event::HelperQuestionResolved {
        name, by, answer, ..
      } => {
        match (by, answer) {
          (chook_protocol::QuestionEnd::User, Some(a)) => {
            note(format!("{name} has your answer: {a}"))
          }
          (chook_protocol::QuestionEnd::Timeout, _) => {
            note(format!("{name} got no answer in time and decides itself"))
          }
          _ => {}
        }
        Ok(())
      }
      Event::HelperReport { name, report, .. } => {
        use chook_protocol::ReportKind;
        match report.kind {
          ReportKind::Warning => warn(format!("{name} warns: {}", report.text)),
          ReportKind::Blocker => {
            warn(format!("{name} is blocked: {}", report.text))
          }
          ReportKind::DoneEarly => {
            note(format!("{name}: done early: {}", report.text))
          }
          ReportKind::Progress => {}
        }
        Ok(())
      }
      Event::TeamCall { .. } | Event::BoardPosted { .. } => Ok(()),
      // The terminal shows the memory call's line already.
      Event::MemoryChanged { .. } => Ok(()),
      // The chat queued it and knows.
      Event::MessageQueued { .. } => Ok(()),
      Event::MessageInjected { ids, text, .. } => {
        self
          .steer
          .retain(|s| !s.id.is_some_and(|id| ids.contains(&id)));
        ui::echo(text.trim_end());
        Ok(())
      }
      // Taken back by a cancel or a hook (the chat's own withdrawals are
      // out of the list already): back into the box.
      Event::QueuedMessageWithdrawn { id, text, reason } => {
        if let Some(i) = self.steer.iter().position(|s| s.id == Some(id)) {
          let s = self.steer.remove(i);
          self.pending.restore(s.files);
          self.put_back(&text);
          if let Some(why) = reason {
            note(format!("your queued message is back in the box: {why}"));
          }
        }
        Ok(())
      }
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
    self.ask_with(text, None).await
  }

  /// Asks `text`, or the custom command `call` (then `text` is not used).
  async fn ask_with(
    &mut self,
    text: String,
    call: Option<chook_protocol::CustomCommandCall>,
  ) -> Asked {
    let Some(files) = self.files_for(&text).await else {
      self.prefill = text;
      return Asked::Nothing;
    };
    if text.trim().is_empty() && files.is_empty() && call.is_none() {
      return Asked::Nothing;
    }
    let sent = files.clone();
    match call {
      Some(call) => {
        if let Err(e) = self.engine.send_command(call, files) {
          self.pending.restore(sent);
          return Asked::Error(e);
        }
      }
      None => {
        self.engine.send_with(text, files);
      }
    }
    let s = self.follow_turn().await;
    let asked = self.settle_turn(&s, sent);
    self.follow_rest().await;
    asked
  }

  /// The files for a message: those attached, and the `@path` words of
  /// `text` that name files; without images when the model does not see
  /// them and the user agrees. None when the user said no to something;
  /// the files wait for the next message then.
  async fn files_for(
    &mut self,
    text: &str,
  ) -> Option<Vec<chook_core::attach::Attachment>> {
    let mut files = self.pending.take();
    for word in crate::attachments::at_words(text) {
      let cwd = std::env::current_dir().unwrap_or_default();
      let home = chook_core::paths::home_dir();
      let path = crate::attachments::resolve(&word, &cwd, home.as_deref());
      // `@alice` is a name, not a file. A sandbox may not even look at a
      // file outside the project (Windows): such a file is tried too.
      let candidate = match std::fs::metadata(&path) {
        Ok(m) => m.is_file(),
        Err(e) => e.kind() == std::io::ErrorKind::PermissionDenied,
      };
      if !candidate {
        continue;
      }
      match self.attach_path(&word).await {
        Some(a) => files.push(a),
        None => {
          self.pending.restore(files);
          return None;
        }
      }
    }
    let images = files.iter().filter(|a| a.is_image()).count();
    if images > 0 && self.engine.vision() == Some(false) {
      let model = self.engine.status().model;
      let what = if images == 1 {
        "the image".to_string()
      } else {
        format!("the {images} images")
      };
      let question = format!(
        "{}{model} does not see images. Send without {what}?",
        margin()
      );
      let yes = tokio::task::block_in_place(|| {
        crate::approval::chat_confirm(&question, false)
      })
      .unwrap_or(false);
      if !yes {
        note("not sent; /model picks a model that sees images");
        self.pending.restore(files);
        return None;
      }
      files.retain(|a| !a.is_image());
    }
    Some(files)
  }

  /// What came of the turn of a question: its footer and notes, the
  /// question back into the box when the turn ended before any answer.
  fn settle_turn(
    &mut self,
    s: &TurnSummary,
    sent: Vec<chook_core::attach::Attachment>,
  ) -> Asked {
    self.footer(s);
    if let Some(back) = s.returned.clone() {
      self.put_back(&back);
      self.pending.restore(sent);
    }
    let continues = if self.one_shot {
      "chook -c continues"
    } else {
      "/retry asks again"
    };
    let asked = match s.outcome {
      TurnOutcome::Answer => Asked::Answer,
      TurnOutcome::Stopped if s.nothing => Asked::Nothing,
      TurnOutcome::Stopped if s.limit.as_deref() == Some("max_turn_cost") => {
        warn(limit_note(s));
        Asked::Answer
      }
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
        warn(limit_note(s));
        Asked::Answer
      }
      TurnOutcome::Error => Asked::Error(anyhow::anyhow!(
        "{}",
        s.error
          .clone()
          .unwrap_or_else(|| "the request failed".into())
      )),
    };
    if matches!(asked, Asked::Nothing) && s.returned.is_some() {
      note("stopped before the answer began; the question was not kept");
    }
    asked
  }

  /// `/init`: the model proposes the project's instruction file; the
  /// change is asked about like any other.
  async fn init(&mut self) {
    self.engine.init_instructions();
    let s = self.follow_turn().await;
    self.footer(&s);
    match s.outcome {
      TurnOutcome::Error => {
        print_error_text(s.error.as_deref().unwrap_or("the request failed"))
      }
      TurnOutcome::Stopped | TurnOutcome::Quit => {
        note("stopped; nothing more is written")
      }
      _ => {}
    }
    self.follow_rest().await;
  }

  /// `/undo`: puts back what the last turn that changed files changed.
  async fn undo(&mut self) {
    let list = match self.engine.checkpoints().await {
      Ok(list) => list,
      Err(e) => return print_error(&e),
    };
    if let Some(why) = &list.unavailable {
      return warn(format!("file changes cannot be undone: {why}"));
    }
    let Some(last) = list
      .turns
      .iter()
      .rev()
      .find(|t| !t.files.is_empty() || !t.merges.is_empty())
    else {
      return note("no file changes to undo in this conversation");
    };
    let what = format!("question {} ({})", last.number, last.question);
    self
      .rewind_to(last.turn, p::RewindScope::Files, &what)
      .await;
  }

  /// `/rewind`: a list of the questions; then what to take back.
  async fn rewind(&mut self) {
    let list = match self.engine.checkpoints().await {
      Ok(list) => list,
      Err(e) => return print_error(&e),
    };
    if list.turns.is_empty() {
      return note("nothing to rewind: the conversation has no questions yet");
    }
    let Some(turn) = self.pick_turn(&list) else {
      return note("nothing rewound");
    };
    let Some(chosen) = list.turns.iter().find(|t| t.turn == turn) else {
      return;
    };
    let changed = list.unavailable.is_none()
      && list
        .turns
        .iter()
        .filter(|t| t.turn >= turn)
        .any(|t| !t.files.is_empty() || !t.merges.is_empty());
    let scope = if changed {
      match self.pick_scope() {
        Some(scope) => scope,
        None => return note("nothing rewound"),
      }
    } else {
      if let Some(why) = &list.unavailable {
        note(format!("file changes cannot be undone here: {why}"));
      } else {
        note("these turns changed no files; only the conversation goes back");
      }
      p::RewindScope::Conversation
    };
    let what = format!("question {} ({})", chosen.number, chosen.question);
    self.rewind_to(turn, scope, &what).await;
  }

  /// Picks the question to go back to before: a list in the chat, a
  /// number elsewhere.
  fn pick_turn(&mut self, list: &p::CheckpointList) -> Option<u64> {
    let items: Vec<Item> = list
      .turns
      .iter()
      .rev()
      .map(|t| {
        let files = checkpoint_files_label(t);
        Item::new(&format!("#{} {}", t.number, t.question), &files)
          .with_id(&t.turn.to_string())
      })
      .collect();
    let mut picker =
      Picker::new("Rewind to before a question", "by question", None);
    picker.label =
      Some("↑↓ choose · Enter go on (asks first) · Esc cancel".to_string());
    picker.set_items(items);
    let mut load = || None;
    match self.with_tui(|tui, hooks| tui.pick(picker, &mut load, hooks)) {
      Some(Ok(id)) => id.and_then(|id| id.parse().ok()),
      Some(Err(e)) => {
        print_error(&e.into());
        None
      }
      None => {
        for t in &list.turns {
          note(format!(
            "{}. {} ({})",
            t.number,
            t.question,
            checkpoint_files_label(t)
          ));
        }
        let answer =
          crate::approval::chat_line("rewind to before question number: ")
            .ok()??;
        let n: u32 = answer.trim().parse().ok()?;
        list.turns.iter().find(|t| t.number == n).map(|t| t.turn)
      }
    }
  }

  /// Files, conversation or both.
  fn pick_scope(&mut self) -> Option<p::RewindScope> {
    let choices = [
      (
        "files and conversation",
        "put the files back and go back to before the question",
        p::RewindScope::Both,
      ),
      (
        "files only",
        "put the files back; the conversation stays",
        p::RewindScope::Files,
      ),
      (
        "conversation only",
        "go back to before the question; the files stay as they are",
        p::RewindScope::Conversation,
      ),
    ];
    let mut picker = Picker::new("What to take back", "", None);
    picker.set_items(
      choices
        .iter()
        .map(|(name, about, _)| Item::new(name, about))
        .collect(),
    );
    let mut load = || None;
    let name =
      match self.with_tui(|tui, hooks| tui.pick(picker, &mut load, hooks)) {
        Some(Ok(name)) => name?,
        Some(Err(e)) => {
          print_error(&e.into());
          return None;
        }
        None => {
          let answer = crate::approval::chat_line(
            "take back [b]oth, [f]iles only or [c]onversation only? ",
          )
          .ok()??;
          match answer.trim() {
            "b" | "both" => choices[0].0.to_string(),
            "f" | "files" => choices[1].0.to_string(),
            "c" | "conversation" => choices[2].0.to_string(),
            _ => return None,
          }
        }
      };
    choices.iter().find(|c| c.0 == name).map(|c| c.2)
  }

  /// Shows what rewinding to before `turn` does, asks, and does it.
  async fn rewind_to(&mut self, turn: u64, scope: p::RewindScope, what: &str) {
    let ask = |conflicts| p::RewindParams {
      turn,
      scope,
      conflicts,
      dry_run: false,
    };
    let mut conflicts = p::RewindConflicts::Stop;
    if scope != p::RewindScope::Conversation {
      let dry = p::RewindParams {
        dry_run: true,
        ..ask(p::RewindConflicts::Stop)
      };
      let plan = match self.engine.rewind(dry).await {
        Ok(plan) => plan,
        Err(e) => return print_error(&e),
      };
      for line in rewind_lines(&plan) {
        note(line);
      }
      print_notices(&plan.notices);
      let doing = plan
        .files
        .iter()
        .filter(|f| f.action != p::RewindAction::Nothing)
        .count();
      if doing == 0 && scope == p::RewindScope::Files {
        return note("the files already are as they were; nothing to do");
      }
      if plan.conflicts > 0 {
        let n = plan.conflicts;
        let question = format!(
          "{}{} changed by something else since chook changed {}: \
           [o]verwrite {} too, [s]kip {}, or [n]o? ",
          margin(),
          if n == 1 {
            "1 file was".to_string()
          } else {
            format!("{n} files were")
          },
          if n == 1 { "it" } else { "them" },
          if n == 1 { "it" } else { "them" },
          if n == 1 { "it" } else { "them" },
        );
        let answer =
          tokio::task::block_in_place(|| crate::approval::chat_line(&question));
        conflicts = match answer.ok().flatten().as_deref().map(str::trim) {
          Some("o" | "overwrite") => p::RewindConflicts::Overwrite,
          Some("s" | "skip") => p::RewindConflicts::Skip,
          _ => return note("nothing rewound"),
        };
      }
    }
    if conflicts == p::RewindConflicts::Stop {
      let question = format!(
        "{}{} to before {what}?",
        margin(),
        match scope {
          p::RewindScope::Files => "put the files back as they were",
          p::RewindScope::Conversation => "take the conversation back",
          p::RewindScope::Both => "put the files and the conversation back",
        }
      );
      let yes = tokio::task::block_in_place(|| {
        crate::approval::chat_confirm(&question, false)
      })
      .unwrap_or(false);
      if !yes {
        return note("nothing rewound");
      }
    }
    let done = match self.engine.rewind(ask(conflicts)).await {
      Ok(done) => done,
      Err(e) => return print_error(&e),
    };
    let restored = done
      .files
      .iter()
      .filter(|f| {
        f.outcome == p::RewindOutcome::Done
          && f.action != p::RewindAction::Nothing
      })
      .count();
    for f in done
      .files
      .iter()
      .filter(|f| f.outcome == p::RewindOutcome::Failed)
    {
      warn(format!(
        "{}: not put back: {}",
        f.path,
        f.detail.as_deref().unwrap_or("failed")
      ));
    }
    if scope != p::RewindScope::Conversation && done.applied {
      note(format!(
        "put back {}",
        if restored == 1 {
          "1 file".to_string()
        } else {
          format!("{restored} files")
        }
      ));
    }
    if done.conversation {
      note(format!(
        "the conversation is back to before {what}; its text is in the box \
         to edit and send again"
      ));
      if let Some(q) = done.question {
        self.prefill = q;
      }
    }
    if !done.applied {
      print_notices(&done.notices);
    }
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
      TurnOutcome::Rounds => warn(limit_note(&s)),
      TurnOutcome::Error => {
        print_error_text(s.error.as_deref().unwrap_or("the request failed"))
      }
      TurnOutcome::Answer => {}
    }
    self.follow_rest().await;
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
      let past = std::mem::take(&mut self.resumed_at_start);
      if past {
        self.drop_last_question();
      }
      self.flush_intro();
      if past {
        self.show_past().await;
      }
      if !first.is_empty() {
        self.handle(Input::Text(first)).await;
      }
      return self.interact_plain().await;
    }
    let history =
      chook_core::store::Store::open().map(|s| s.root().join("history.txt"));
    let mut tui = Tui::new(history, self.book.clone());
    // In the full screen: its panels ask the engine over the link.
    crate::fullscreen::guest::serve(self.engine.clone());
    // Helpers' approval requests come to this terminal.
    self.engine.set_helper_approvals(true);
    if pick {
      self.tui = Some(tui);
      match self.pick_conversation(true).await {
        Resumed::Cancelled => {
          self.tui = None;
          crate::fullscreen::guest::stop();
          return Ok(());
        }
        Resumed::Empty => self
          .intro
          .push("no saved conversations yet; starting a new one".into()),
        Resumed::Chosen(id) => match self.engine.resume(Some(id)).await {
          Ok(info) => {
            self.drain();
            self.intro.extend(info.notes);
            self.resumed_at_start = true;
          }
          Err(e) => {
            self.tui = None;
            crate::fullscreen::guest::stop();
            return Err(e);
          }
        },
      }
      tui = self.tui.take().expect("set above");
      tokio::task::block_in_place(|| tui.suspend())?;
    }
    let past = std::mem::take(&mut self.resumed_at_start);
    // A restart in the full screen draws the conversation anew: what the
    // chat before it showed goes, so that it is not there twice.
    if past
      && crate::fullscreen::guest::hosted()
      && chook_core::relaunch::restart_state().is_some()
    {
      print!("\x1b[2J\x1b[3J\x1b[H");
      ui::set_gap_state(true);
    }
    tui.header(&self.header());
    self.header_shown = true;
    if past {
      self.drop_last_question();
      self.show_past().await;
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
      if let Some((act, ws)) = self.after_turn.take() {
        self.helper_act(act, ws).await;
        continue;
      }
      // What was typed for after the turn, in order.
      if let Some(held) = self.next_held() {
        ui::echo(held.text.trim_end());
        if !self.handle(parse_input(&held.text)).await {
          break;
        }
        continue;
      }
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
        Read::Switch(Target::Helper(ws)) => {
          self.watch_helper(ws, false).await;
          continue;
        }
        Read::Switch(Target::Main) => continue,
        Read::Act(act, ws) => {
          self.helper_act(act, ws).await;
          continue;
        }
        Read::Ask(ws) => {
          self.answer_helper(&ws);
          continue;
        }
        // Esc or Ctrl+C while only the helpers work.
        Read::Stop => {
          let engine = self.engine.clone();
          let stopped = tokio::task::block_in_place(|| engine.stop(None));
          if !stopped.helpers.is_empty() {
            note(stopped.summary());
          } else if !self.engine.status().helpers.is_empty() {
            note(
              "the helpers go on ([helpers] stop_with_main = false); \
               /cancel NAME stops one, Ctrl+D leaves",
            );
          }
          continue;
        }
      };
      let input = parse_input(&line);
      if let Input::Invalid(msg) = &input {
        // A mistyped command is never sent: it waits in the box, to be
        // put right.
        warn(msg);
        self.prefill = line.trim_end().to_string();
        continue;
      }
      if !matches!(input, Input::Empty) {
        ui::echo(line.trim_end());
      }
      if !self.handle(input).await {
        break;
      }
    }
    self.tui = None;
    // The link holds the engine; it goes with the chat.
    crate::fullscreen::guest::stop();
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
      Input::Command(Command::McpPrompt(server, prompt, args)) => {
        if let Some(text) = self.mcp_prompt(&server, &prompt, &args) {
          return Box::pin(self.handle(Input::Text(text))).await;
        }
      }
      Input::Command(Command::Custom(name, arguments)) => {
        let call = chook_protocol::CustomCommandCall { name, arguments };
        match self.ask_with(String::new(), Some(call)).await {
          Asked::Answer => self.mascot(true),
          Asked::Error(e) => {
            print_error(&e);
            self.mascot(false);
          }
          Asked::Partial | Asked::Nothing => {}
        }
      }
      Input::Command(command) => self.command(command).await,
      Input::Invalid(msg) => warn(msg),
    }
    self.drain();
    !self.restart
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
      let files = self.pending.clone();
      let engine = self.engine.clone();
      let chips = move || {
        let model = engine.status().model;
        let vision = chook_core::models::info(&model).vision;
        files
          .list()
          .iter()
          .map(|a| {
            let index =
              engine.document_plan(a) == chook_core::documents::Plan::Index;
            crate::attachments::chip(a, &model, vision, index)
          })
          .collect()
      };
      let files = self.pending.clone();
      let detach = move || files.remove(None).map(|a| a.name);
      let menu_models = self.engine.models();
      let models = move || {
        menu_models.start(false);
        menu_models.poll()
      };
      let engine = self.engine.clone();
      let cache = self.menu_cache.clone();
      let sessions = move || {
        cached(&cache.sessions, || {
          tokio::runtime::Handle::current()
            .block_on(engine.list_sessions())
            .map(|list| {
              let now = chrono::Local::now();
              list
                .sessions
                .iter()
                .map(chook_core::proto::summary_of)
                .map(|s| (s.id.clone(), s.title.clone(), s.details(now)))
                .collect()
            })
            .unwrap_or_default()
        })
      };
      let book = self.book.clone();
      let helpers = move || {
        let book = book.lock().expect("book");
        book
          .helpers()
          .iter()
          .map(|h| {
            let state = format!("{:?}", h.state).to_lowercase();
            let about = if h.activity.is_empty() {
              state
            } else {
              format!("{state} · {}", h.activity)
            };
            (h.name.clone(), about)
          })
          .collect()
      };
      let cache = self.menu_cache.clone();
      let providers = move || {
        cached(&cache.providers, || {
          let Ok(file) = chook_core::config::load_file_config() else {
            return Vec::new();
          };
          chook_core::config::all_providers(&file)
            .into_iter()
            .map(|d| (d.name, d.model.unwrap_or_default()))
            .collect()
        })
      };
      let now = self.engine.status();
      let sources = crate::slash::Sources {
        models: &models,
        model: now.model.clone(),
        mode: Mode::from(now.mode).name().to_string(),
        theme: theme::active_name(),
        sessions: &sessions,
        helpers: &helpers,
        providers: &providers,
        custom: custom_commands(),
      };
      let suggest =
        |text: &str, busy: bool| crate::slash::suggest(text, busy, &sources);
      let hooks = Hooks {
        status: &status,
        complete: &complete,
        suggest: &suggest,
        sendable: input_complete,
        pending: &pending,
        print_pending: &print_pending,
        cycle_mode: &cycle_mode,
        chips: &chips,
        detach: &detach,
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
      Ok(info) => {
        self.show_past().await;
        info
          .notes
          .into_iter()
          .filter(|n| !n.starts_with(LAST_QUESTION))
          .for_each(intro_note);
      }
      Err(e) => print_error(&e),
    }
  }

  /// The recap's last question goes: the conversation itself is drawn
  /// (see [`Repl::show_past`]).
  fn drop_last_question(&mut self) {
    self.intro.retain(|n| !n.starts_with(LAST_QUESTION));
  }

  /// Draws the conversation that goes on as it looked: its most recent
  /// part, and above it a line about the earlier messages, which the
  /// full screen loads as the view comes near (see [`crate::past`]).
  async fn show_past(&mut self) {
    let started = Instant::now();
    let past = match self.engine.read_conversation(crate::past::build).await {
      Ok(past) => past,
      Err(e) => {
        print_error(&e);
        return;
      }
    };
    self.past_output = past.last_output.clone();
    if past.items.is_empty() {
      return;
    }
    let look = crate::past::Look::now();
    let (text, from) = crate::past::recent(&past, &look);
    crate::anim::suspend(|| {
      if look.layout {
        ui::gap();
      }
      // A blank line between it and what follows (the notes).
      if look.layout {
        println!("{text}");
      } else {
        print!("{text}");
      }
      use std::io::Write;
      let _ = std::io::stdout().flush();
    });
    if look.layout {
      ui::set_gap_state(true);
    }
    let items = past.items.len();
    if look.hosted && from > 0 {
      crate::past::set_shown(Arc::new(past), from);
    }
    chook_core::trace::event(|| {
      format!(
        "conversation drawn: items {from}..{items} in {} us",
        started.elapsed().as_micros()
      )
    });
  }

  /// `/history [search WORDS]`.
  fn history_command(&mut self, words: Option<String>) {
    let query = words.clone().unwrap_or_default();
    let r =
      match self
        .engine
        .history_search(chook_protocol::HistorySearchParams {
          query,
          limit: Some(8),
        }) {
        Ok(r) => r,
        Err(e) => return warn(format!("{e:#}")),
      };
    if !r.enabled {
      return note(
        "the conversation history is off; history = \"project\" under \
         [context] in the config file searches this project's earlier \
         conversations (docs/context.md)",
      );
    }
    match words {
      None => note(format!(
        "the conversation history is on ({}); /history search WORDS \
         searches it",
        if r.mode == "all" {
          "every project"
        } else {
          "this project"
        }
      )),
      Some(w) if r.hits.is_empty() => {
        note(format!("nothing in earlier conversations matches \"{w}\""))
      }
      Some(_) => {
        ui::print_text(&history_hits(&r), "  ");
        note("/resume ID switches to one of them");
      }
    }
  }

  /// `/sessions rm ID`: deletes a saved conversation, after asking.
  async fn delete_session(&mut self, id: String) {
    let list = match self.engine.list_sessions().await {
      Ok(list) => list.sessions,
      Err(e) => return print_error(&e),
    };
    let Some(found) = list.iter().find(|s| s.id == id) else {
      return warn(format!(
        "there is no saved conversation `{id}`; /sessions lists them"
      ));
    };
    let prompt = format!(
      "delete \"{}\" ({id}) with its archive, documents, history and \
       checkpoints? [y/N]: ",
      found.title
    );
    match tokio::task::block_in_place(|| crate::approval::confirm(&prompt)) {
      None => warn("there is no terminal to confirm on"),
      Some(false) => note(format!("kept {id}")),
      Some(true) => match self.engine.delete_session(id).await {
        Ok(d) => note(crate::sessions_cmd::deleted_line(&d)),
        Err(e) => print_error(&e),
      },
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
      Command::Help(name) => print_help(name.as_deref()),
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
        Ok(info) => info.notes.into_iter().for_each(intro_note),
        Err(e) => print_error(&e),
      },
      Command::Resume(id) => self.resume_command(id).await,
      Command::Rename(name) => match self.engine.rename(name).await {
        Ok(info) => info.notes.into_iter().for_each(intro_note),
        Err(e) => print_error(&e),
      },
      Command::Retry => self.retry().await,
      Command::Undo => self.undo().await,
      Command::Rewind => self.rewind().await,
      Command::Init => self.init().await,
      Command::Compact(focus) => self.compact(focus).await,
      Command::Context => self.context().await,
      Command::Usage => {
        let usage = chat::print_usage(self.engine.key_info());
        if let Some(Err(e)) = cancellable(usage).await {
          print_error(&e);
        }
      }
      Command::Save(file) => self.save_markdown(file).await,
      Command::Copy => self.copy().await,
      Command::Attach(None) => self.list_pending(),
      Command::Attach(Some(path)) => {
        let path = path.trim().trim_matches(['"', '\'']).to_string();
        if let Some(a) = self.attach_path(&path).await {
          note(format!("attached {}", a.describe()));
          self.pending.push(a);
        }
      }
      Command::Detach(arg) => self.detach(arg.as_deref()),
      Command::Screenshot(area) => self.screenshot(area).await,
      Command::Agent(on) => match self.engine.switch_tools(on).await {
        Ok(changed) => print_changed(&changed),
        Err(e) => print_error(&e),
      },
      Command::Orchestrate(on) => match self.engine.set_orchestrate(on).await {
        Ok(changed) => print_changed(&changed),
        Err(e) => print_error(&e),
      },
      Command::Mode(name) => self.mode(name).await,
      Command::Permissions => self.permissions().await,
      Command::Agents => self.agents(),
      Command::Workspaces => self.workspaces().await,
      Command::Merge(name) => self.merge(name).await,
      Command::Drop(name) => self.drop_helper(name),
      Command::Prune(stale) => self.prune_workspaces(stale),
      Command::PruneAll => self.prune_all_workspaces(),
      Command::Watch(name) => match self.book_name(&name) {
        Some(ws) if self.tui.is_some() => self.watch_helper(ws, false).await,
        _ => self.watch(&name),
      },
      Command::Main => note("this is the main agent"),
      Command::Helpers => self.list_session_helpers(),
      Command::Commands => self.list_commands(),
      Command::Output(id) => self.show_output(id),
      Command::Stop(id) => match self.engine.stop_command(id) {
        Ok(()) => note(format!("stopping command {id}")),
        Err(e) => print_error(&e),
      },
      Command::Cancel(name) => self.cancel_helper(&name),
      Command::Nick(name, new) => self.nick(&name, &new),
      Command::Answer(name, text) => self.answer_question(&name, &text),
      Command::Board(arg) => self.board(arg.as_deref()),
      Command::Memory(words) => self.memory(words),
      Command::Documents(arg) => self.documents(arg),
      Command::History(words) => self.history_command(words),
      Command::Sessions(None) => self.print_conversations().await,
      Command::Sessions(Some(id)) => self.delete_session(id).await,
      Command::Instructions(arg) => self.instructions(arg).await,
      Command::Mcp(name) => self.mcp(name),
      Command::McpPrompt(..) | Command::Custom(..) => {}
      Command::Hooks(approve) => self.hooks(approve),
      Command::Skills => self.skills(),
      Command::Login(name) => self.login(name).await,
      Command::Logout(name) => self.logout(name),
      Command::Theme(name) => self.theme(name),
      Command::Status => print_status(&self.header()),
      Command::Version => {
        let r = crate::version_cmd::report_async(false).await;
        ui::print_text(crate::version_cmd::text(&r).trim_end(), "");
      }
      Command::Cluck => {
        let t = theme::current();
        let colors = stdout_colors();
        let face = ui::paint(t.inline_code, &fun::face(colors), colors);
        let fact = ui::paint(t.quote, fun::cluck(), colors);
        ui::print_text(&format!("{face} {fact}"), "    ");
      }
      Command::Egg => ui::print_text(fun::egg(), ""),
      Command::Folders => self.print_folders(),
      Command::AddDir(path, read_only) => {
        let path = chook_core::projects::expand(&path);
        match std::path::absolute(&path) {
          Ok(path) => {
            self
              .change_folders(FolderChange::Add {
                path,
                read_only,
                name: None,
              })
              .await
          }
          Err(e) => warn(format!("cannot use {}: {e}", path.display())),
        }
      }
      Command::RemoveDir(name) => {
        self.change_folders(FolderChange::Remove(name)).await
      }
      Command::Exit => {}
    }
  }

  /// `/hooks`: the hooks and their state; `/hooks approve NAME` approves
  /// a project's hook.
  fn hooks(&mut self, approve: Option<String>) {
    if let Some(name) = approve {
      let list = self.engine.hooks_list();
      let wanted: Vec<&chook_protocol::HookInfo> = list
        .hooks
        .iter()
        .filter(|h| h.origin == "project" && !h.approved)
        .filter(|h| name == "all" || h.name == name)
        .collect();
      for h in &wanted {
        note(format!("{} ({}):", h.name, h.source));
        for line in h.approval.as_deref().unwrap_or("").lines() {
          note(format!("  {line}"));
        }
      }
      if !wanted.is_empty() {
        let question = format!(
          "{}approve {} for this project?",
          margin(),
          if wanted.len() == 1 { "it" } else { "them" }
        );
        let yes = tokio::task::block_in_place(|| {
          crate::approval::chat_confirm(&question, false)
        })
        .unwrap_or(false);
        if !yes {
          note("nothing approved");
          return;
        }
      }
      match self.engine.hooks_approve(&name) {
        Ok(changed) => print_changed(&changed),
        Err(e) => print_error(&e),
      }
      return;
    }
    let list = self.engine.hooks_list();
    for p in &list.problems {
      warn(p);
    }
    if list.hooks.is_empty() {
      note(
        list
          .unavailable
          .unwrap_or_else(|| "no hooks are configured".into()),
      );
      return;
    }
    if let Some(why) = &list.unavailable {
      warn(format!("hooks do not run in this session: {why}"));
    }
    for h in &list.hooks {
      let state = match h.state {
        chook_protocol::HookState::Ready => "ready",
        chook_protocol::HookState::NeedsApproval => {
          "waits for approval (/hooks approve NAME)"
        }
        chook_protocol::HookState::Off => "off",
      };
      let matcher = h
        .matcher
        .as_deref()
        .map(|m| format!(" {m}"))
        .unwrap_or_default();
      ui::print_text(
        &format!(
          "  {} · {}{matcher} · {} · {state}\n    {}",
          h.name, h.event, h.origin, h.run
        ),
        "    ",
      );
    }
  }

  /// `/skills`: the skills and the custom commands of the session.
  fn skills(&mut self) {
    let list = self.engine.custom_commands();
    set_custom(&list);
    for p in &list.problems {
      warn(p);
    }
    if list.skills.is_empty() && list.commands.is_empty() {
      note(
        "no skills and no custom commands; see docs/custom-commands.md for \
         where to put them",
      );
      return;
    }
    for s in &list.skills {
      ui::print_text(
        &format!("  skill {} ({}): {}", s.name, s.origin, s.description),
        "    ",
      );
    }
    for c in &list.commands {
      let mut extra = Vec::new();
      if !c.allowed_tools.is_empty() {
        extra.push(format!("tools {}", c.allowed_tools.join(", ")));
      }
      if let Some(m) = &c.model {
        extra.push(format!("model {m}"));
      }
      if let Some(e) = c.effort {
        extra.push(format!("effort {}", effort_name(e)));
      }
      let extra = if extra.is_empty() {
        String::new()
      } else {
        format!(" [{}]", extra.join(" · "))
      };
      ui::print_text(
        &format!(
          "  /{} ({}): {}{extra}",
          c.name,
          c.origin,
          c.description.as_deref().unwrap_or("")
        ),
        "    ",
      );
    }
  }

  /// `/folders`: the session's folders, one per line.
  fn print_folders(&self) {
    let status = self.engine.status();
    if status.folders.is_empty() {
      note("this chat has no file tools, so it has no folders");
      return;
    }
    if let Some(name) = &status.project {
      note(format!("project {name}"));
    }
    let width = status
      .folders
      .iter()
      .map(|f| f.name.len())
      .max()
      .unwrap_or(0);
    for f in &status.folders {
      note(format!(
        "  {:<width$}  {}  {}",
        f.name,
        if f.writable { "rw" } else { "ro" },
        crate::config::tilde(std::path::Path::new(&f.path))
      ));
    }
    if status.folders.len() == 1 {
      note("/add-dir PATH adds a folder (chook starts again with it)");
    } else {
      note("paths start with the folder's name; /add-dir, /remove-dir");
    }
  }

  /// `/add-dir`, `/remove-dir`: plans the change with the engine and asks
  /// the launcher to start the session again with it. What the change
  /// does to the folders the new session says with its notes; a folder
  /// the session reaches already changes nothing and is a note now.
  async fn change_folders(&mut self, change: FolderChange) {
    let changed = match self.engine.change_folders(change).await {
      Ok(c) => c,
      Err(e) => return print_error(&e),
    };
    print_notices(&changed.notices);
    if changed.unchanged {
      return;
    }
    let restart =
      match chook_core::projects::Restart::from_env(&changed.restart) {
        Ok(r) => r,
        Err(e) => return print_error(&e),
      };
    let summary = restart
      .folders
      .as_ref()
      .map(|f| f.summary())
      .unwrap_or_default();
    if !chook_core::relaunch::available() {
      for n in &restart.notices {
        note(n);
      }
      let resume = changed
        .conversation
        .as_ref()
        .map(|id| format!(" -r {id}"))
        .unwrap_or_default();
      let project = restart.folders.as_ref().and_then(|f| f.project.clone());
      if let Some(name) = project {
        warn(format!(
          "this chook cannot start itself again (it runs without a \
           launcher: no terminal, or CHOOK_LAUNCHER=never); the kernel sandbox \
           cannot grow while it runs. Change the project with `chook project \
           add` or `rm`, leave and start: chook -P {name}{resume}"
        ));
        return;
      }
      let flags: Vec<String> = restart
        .folders
        .iter()
        .flat_map(|f| f.list.iter().skip(1))
        .map(|f| {
          let flag = if f.writable() {
            "--add-dir"
          } else {
            "--add-dir-read-only"
          };
          format!(" {flag} {}", crate::config::tilde(&f.path))
        })
        .collect();
      warn(format!(
        "this chook cannot start itself again (it runs without a launcher: \
         no terminal, or CHOOK_LAUNCHER=never); the kernel sandbox cannot grow \
         while it runs. Leave and start: chook{}{resume}",
        flags.concat()
      ));
      return;
    }
    if let Err(e) = chook_core::relaunch::request(&restart) {
      return print_error(&e);
    }
    note(format!("starting again with the folders {summary} …"));
    self.restart = true;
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
    // `--default`: new sessions start in it too.
    let (name, default) = split_default_flag(name);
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
      Ok(mode) if default => match self.engine.set_default_mode(mode).await {
        Ok(changed) => print_changed(&changed),
        Err(e) => print_error(&e),
      },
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
        if row.class == Class::Web {
          about.push_str(" · new sites; web:search for searching");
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

  /// `/mcp [NAME]` (see [`crate::mcp_dialog`]).
  fn mcp(&mut self, name: Option<String>) {
    let engine = self.engine.clone();
    if self.tui.is_none() {
      return crate::mcp_dialog::run(&engine, name, None);
    }
    let mut pick = |picker: Picker| {
      self
        .with_tui(|tui, hooks| tui.pick(picker, &mut || None, hooks))
        .map(|r| r.map_err(anyhow::Error::from))
    };
    crate::mcp_dialog::run(&engine, name, Some(&mut pick));
  }

  /// `/mcp:SERVER:PROMPT ARGS`: the prompt's text, to send as a message;
  /// `None` after saying why not.
  fn mcp_prompt(
    &mut self,
    server: &str,
    prompt: &str,
    args: &str,
  ) -> Option<String> {
    let list = self.engine.mcp_list();
    let Some(s) = list.servers.iter().find(|s| s.name == server) else {
      warn(format!("there is no MCP server `{server}` (see /mcp)"));
      return None;
    };
    let Some(p) = s.prompts.iter().find(|p| p.name == prompt) else {
      let names: Vec<&str> =
        s.prompts.iter().map(|p| p.name.as_str()).collect();
      warn(format!(
        "{server} has no prompt `{prompt}`{}",
        if names.is_empty() {
          String::new()
        } else {
          format!("; it has {}", names.join(", "))
        }
      ));
      return None;
    };
    let arguments = match crate::mcp_dialog::prompt_arguments(p, args) {
      Ok(a) => a,
      Err(e) => {
        warn(e);
        return None;
      }
    };
    let engine = self.engine.clone();
    match tokio::task::block_in_place(|| {
      engine.mcp_prompt(server, prompt, &arguments)
    }) {
      Ok(text) => Some(text),
      Err(e) => {
        print_error(&e);
        None
      }
    }
  }

  /// `/instructions`: the instruction files that apply; with an argument,
  /// one of them in the editor (see [`crate::instructions_cmd`]).
  async fn instructions(&mut self, arg: Option<String>) {
    use crate::instructions_cmd as ic;
    let engine = self.engine.clone();
    let Some(arg) = arg else {
      let list = tokio::task::block_in_place(|| engine.instructions_list());
      match list {
        Ok(list) => {
          let (lines, hint) = ic::list_lines(&list);
          for line in lines {
            ui::print_text(&line, "  ");
          }
          note(hint);
        }
        Err(e) => print_error(&e),
      }
      return;
    };
    let id = ic::file_id(&arg);
    let read = tokio::task::block_in_place(|| engine.instructions_read(&id));
    let read = match read {
      Ok(r) => r,
      Err(e) => return print_error(&e),
    };
    let start = ic::start_text(&read);
    let edited = self.open_editor(start.clone()).await;
    let Some(text) = ic::to_save(&start, &edited) else {
      note(format!("{} stays as it was", read.file.path));
      return;
    };
    let mut revision = read.revision;
    loop {
      let done = tokio::task::block_in_place(|| {
        engine.instructions_write(&id, &text, &revision)
      });
      let done = match done {
        Ok(d) => d,
        Err(e) => return print_error(&e),
      };
      if done.saved {
        note(done.note.unwrap_or_default());
        return;
      }
      warn(format!(
        "{} was changed elsewhere while you edited it",
        done.file.path
      ));
      let question = format!("{}overwrite it with your version?", margin());
      let yes = tokio::task::block_in_place(|| {
        crate::approval::chat_confirm(&question, false)
      });
      if !yes.unwrap_or(false) {
        note("not saved; your version was:");
        ui::print_text(&text, "  ");
        return;
      }
      revision = done.revision;
    }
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
      let dir = chook_core::config::tilde(std::path::Path::new(&dir));
      note(format!("workspaces in {dir}"));
    }
  }

  /// `/workspaces` (see [`crate::workspaces_dialog`]), and what was chosen
  /// in it.
  async fn workspaces(&mut self) {
    if !self.engine.status().tools {
      note("helpers need the file tools (this chat was started with --chat)");
      return;
    }
    let shell = match self.engine.program_access("shell").await {
      Ok(a) => {
        a.exec.iter().any(|p| p == "shell")
          && !matches!(a.policy, Some((Policy::Deny, _)))
      }
      Err(_) => false,
    };
    let engine = self.engine.clone();
    let action = if self.tui.is_none() {
      crate::workspaces_dialog::run(&engine, None, shell)
    } else {
      let mut pick = |picker: Picker| {
        self
          .with_tui(|tui, hooks| tui.pick(picker, &mut || None, hooks))
          .map(|r| r.map_err(anyhow::Error::from))
      };
      crate::workspaces_dialog::run(&engine, Some(&mut pick), shell)
    };
    use crate::workspaces_dialog::Action;
    match action {
      None => {}
      Some(Action::Watch(ws)) => match self.book_name(&ws) {
        Some(ws) if self.tui.is_some() => self.watch_helper(ws, false).await,
        _ => self.watch(&ws),
      },
      Some(Action::Merge(ws)) => self.merge(ws).await,
      Some(Action::Drop(ws)) => self.drop_helper(ws),
      Some(Action::Rename(ws, new)) => {
        let result = self.engine.rename_workspace(&ws, &new);
        match result {
          Ok(changed) => {
            if self.book.lock().expect("book").get(&ws).is_some() {
              self.book.lock().expect("book").rename(&ws, new.trim());
            }
            print_changed(&changed)
          }
          Err(e) => warn(format!("{e:#}")),
        }
      }
      Some(Action::Resume(ws, text)) => {
        match self.engine.resume_workspace(&ws, &text, None) {
          Ok(changed) => print_changed(&changed),
          Err(e) => warn(format!("{e:#}")),
        }
      }
      Some(Action::Shell(ws)) => self.workspace_shell(&ws).await,
      Some(Action::Path(ws)) => match self.engine.workspace(&ws) {
        Ok(w) => match w.path {
          Some(p) => ui::print_text(&p, "  "),
          None => warn(format!("{ws} has no folder")),
        },
        Err(e) => warn(format!("{e:#}")),
      },
      Some(Action::Prune) => self.prune_workspaces(false),
      Some(Action::PruneStale) => self.prune_workspaces(true),
      Some(Action::PruneAll) => self.prune_all_workspaces(),
    }
  }

  /// `open` in `/workspaces`: the user's shell in the workspace's folder,
  /// started by the supervisor on this terminal; chook waits for it.
  async fn workspace_shell(&mut self, ws: &str) {
    let access = match self.engine.program_access("shell").await {
      Ok(a) => a,
      Err(e) => return print_error(&e),
    };
    if let Some((policy, why)) = &access.policy {
      match policy {
        Policy::Deny => {
          return warn(format!("starting a shell is not allowed: {why}"));
        }
        Policy::Ask => {
          let question = format!("{}start a shell in {ws}?", margin());
          let yes = tokio::task::block_in_place(|| {
            crate::approval::chat_confirm(&question, true)
          });
          if !yes.unwrap_or(false) {
            return;
          }
        }
        Policy::Allow => {}
      }
    }
    let _ = self.with_tui(|tui, _| tui.suspend());
    tui::set_echo(true);
    note(format!("a shell in {ws}; leave it with exit to come back"));
    let engine = self.engine.clone();
    let name = ws.to_string();
    // In the full screen, the shell gets the whole terminal.
    let done = tokio::task::block_in_place(|| {
      crate::fullscreen::guest::exclusive(true);
      let done = engine.workspace_shell(&name);
      crate::fullscreen::guest::exclusive(false);
      done
    });
    tui::reclaim_console();
    match done {
      Ok(path) => note(format!("back from {}", path.display())),
      Err(e) => warn(format!("{e:#}")),
    }
  }

  /// `prune all` in `/workspaces` and `/prune all`: names every
  /// workspace whose helper is not at work, asks once, then deletes them
  /// all, keeping a copy of unmerged work.
  fn prune_all_workspaces(&mut self) {
    let list = match self.engine.list_workspaces() {
      Ok(list) => list,
      Err(e) => return print_error(&e),
    };
    let Some(about) = crate::workspaces_dialog::prune_all_about(&list) else {
      return note("no workspace to delete");
    };
    let now = chrono::Local::now();
    let done: Vec<_> = list
      .workspaces
      .iter()
      .filter(|w| crate::workspaces_dialog::idle(w))
      .cloned()
      .collect();
    for item in crate::workspaces_dialog::rows(&done, now) {
      ui::print_text(&format!("{}  {}", item.name, item.about), "    ");
    }
    let prompt = format!("{about}? [y/N]: ");
    match tokio::task::block_in_place(|| crate::approval::confirm(&prompt)) {
      None => warn("there is no terminal to confirm on"),
      Some(false) => note("nothing was deleted"),
      Some(true) => match self.engine.prune_workspaces_with(false, true) {
        Ok(pruned) => {
          for ws in &pruned.dropped {
            self.book.lock().expect("book").remove(ws);
          }
          print_changed(&chook_protocol::Changed {
            notices: pruned.notices,
          });
        }
        Err(e) => warn(format!("{e:#}")),
      },
    }
  }

  /// `prune` in `/workspaces` and `/prune`: asks once, then drops the
  /// workspaces that hold nothing unmerged and forgets the dropped ones;
  /// with `stale` (`prune stale`, `/prune stale`) the stale ones, naming
  /// each.
  fn prune_workspaces(&mut self, stale: bool) {
    let list = match self.engine.list_workspaces() {
      Ok(list) => list,
      Err(e) => return print_error(&e),
    };
    let about = if stale {
      crate::workspaces_dialog::stale_about(&list)
    } else {
      crate::workspaces_dialog::prune_about(&list.workspaces)
    };
    let Some(about) = about else {
      return note(if stale {
        "no stale workspaces"
      } else {
        "nothing to prune"
      });
    };
    if stale {
      let now = chrono::Local::now();
      let old: Vec<_> = list
        .workspaces
        .iter()
        .filter(|w| w.stale && !w.live)
        .cloned()
        .collect();
      for item in crate::workspaces_dialog::rows(&old, now) {
        ui::print_text(&format!("{}  {}", item.name, item.about), "    ");
      }
    }
    let prompt = format!("{about} (their folders and memory notes)? [y/N]: ");
    match tokio::task::block_in_place(|| crate::approval::confirm(&prompt)) {
      None => warn("there is no terminal to confirm on"),
      Some(false) => note("nothing was pruned"),
      Some(true) => match self.engine.prune_workspaces(stale) {
        Ok(pruned) => {
          for ws in &pruned.dropped {
            self.book.lock().expect("book").remove(ws);
          }
          print_changed(&chook_protocol::Changed {
            notices: pruned.notices,
          });
        }
        Err(e) => warn(format!("{e:#}")),
      },
    }
  }

  /// `/merge NAME`: the same approval as the model's request_merge.
  async fn merge(&mut self, name: String) {
    let name_shown = name.clone();
    // The approval comes as an event while the merge waits for it.
    let mut result = Box::pin(self.engine.merge_workspace(name));
    let text = loop {
      tokio::select! {
        r = &mut result => break r,
        e = self.events.recv() => match e {
          Some(e) => self.on_event(e),
          None => break Err(anyhow::anyhow!("the session ended")),
        },
      }
    };
    // The merge's own lines first, so its spinner is gone before the
    // note is printed.
    self.drain();
    match text {
      Ok(text) if text.starts_with("Merged") => {
        if let Some(ws) = self.book_name(&name_shown) {
          self.book.lock().expect("book").merged(&ws);
        }
        self.mascot(true)
      }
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
        Ok(changed) => {
          self.book.lock().expect("book").remove(&info.workspace);
          print_changed(&changed)
        }
        Err(e) => warn(format!("{e:#}")),
      },
    }
  }

  /// `/documents`: lists, keeps or forgets documents (forgetting asks
  /// first).
  fn documents(&mut self, arg: crate::documents_cmd::Arg) {
    use crate::documents_cmd::{self as d, Arg};
    match arg {
      Arg::List => match self.engine.documents_list() {
        Ok(list) => {
          for line in d::list_lines(&list) {
            note(line);
          }
        }
        Err(e) => warn(format!("{e:#}")),
      },
      Arg::Keep(name, to) => match self.engine.documents_keep(&name, to) {
        Ok(r) => note(d::kept_line(&r.document)),
        Err(e) => warn(format!("{e:#}")),
      },
      Arg::Forget(name) => {
        let list = match self.engine.documents_list() {
          Ok(l) => l,
          Err(e) => return warn(format!("{e:#}")),
        };
        let shown = list
          .documents
          .iter()
          .find(|x| x.id == name || x.name == name)
          .map(|x| x.name.clone())
          .unwrap_or_else(|| name.clone());
        let prompt = format!(
          "delete {shown} and its index (the model cannot search it \
           then)? [y/N]: "
        );
        match tokio::task::block_in_place(|| crate::approval::confirm(&prompt))
        {
          None => warn("there is no terminal to confirm on"),
          Some(false) => note(format!("kept {shown}")),
          Some(true) => match self.engine.documents_forget(&name) {
            Ok(r) => note(format!("deleted {} and its index", r.document.name)),
            Err(e) => warn(format!("{e:#}")),
          },
        }
      }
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

  /// The workspace of a helper of this session, by short or workspace
  /// name.
  fn book_name(&self, name: &str) -> Option<String> {
    self.book.lock().expect("book").resolve(name)
  }

  /// The name a helper of this session goes by.
  fn helper_name(&self, workspace: &str) -> String {
    let book = self.book.lock().expect("book");
    book
      .get(workspace)
      .map_or(workspace.to_string(), |h| h.name.clone())
  }

  /// A helper's view: its output on the alternate screen, and the box
  /// sends it messages, until the user goes back to the main agent. With
  /// `in_turn`, the main agent works meanwhile: its events wait in the
  /// queue and are drawn when the view closes.
  async fn watch_helper(&mut self, workspace: String, in_turn: bool) {
    let opened = match &mut self.tui {
      Some(tui) => tokio::task::block_in_place(|| tui.watch(&workspace)),
      None => return,
    };
    match opened {
      Ok(true) => {}
      Ok(false) => {
        warn("the terminal is too small to watch a helper (10 rows at least)");
        return;
      }
      Err(e) => return print_error(&e.into()),
    }
    let gap = ui::gap_state();
    let mut later = None;
    loop {
      let prefill = std::mem::take(&mut self.prefill);
      let read = match self.with_tui(|tui, hooks| tui.read(&prefill, hooks)) {
        Some(Ok(read)) => read,
        Some(Err(e)) => {
          print_error(&e.into());
          break;
        }
        None => break,
      };
      let Some(ws) = self.tui.as_ref().and_then(|t| t.viewing()) else {
        break;
      };
      let ws = ws.to_string();
      match read {
        Read::Line(line) => {
          if !self.view_input(&ws, &line, in_turn, &mut later) {
            break;
          }
        }
        Read::Eof | Read::Switch(Target::Main) => break,
        Read::Switch(Target::Helper(other)) => {
          if let Some(tui) = &mut self.tui
            && let Err(e) = tokio::task::block_in_place(|| tui.watch(&other))
          {
            print_error(&e.into());
            break;
          }
        }
        // The editor is the session's (its settings, the supervisor's
        // terminal), which the main agent's turn holds.
        Read::Editor(text) if in_turn && self.engine.status().busy => {
          self.prefill = text;
          if let Some(tui) = &mut self.tui {
            tui
              .hint("Ctrl+G works once the main agent's answer is done".into());
          }
        }
        Read::Editor(text) => {
          tui::set_echo(true);
          self.prefill = self.open_editor(text).await;
          if let Some(tui) = &mut self.tui {
            let _ = tokio::task::block_in_place(|| tui.redraw_view());
          }
        }
        Read::Act(Act::Cancel, w) => self.cancel_helper(&w),
        Read::Act(act, w) if in_turn => self.after_turn = Some((act, w)),
        Read::Act(act, w) => {
          // Merging and dropping show their questions in the main
          // conversation, where their outcome stays.
          later = Some((act, w));
          break;
        }
        Read::Ask(w) => self.answer_helper(&w),
        // Not in a view (Esc goes back to the main agent there).
        Read::Stop => {}
      }
    }
    if let Some(tui) = &mut self.tui {
      let _ = tokio::task::block_in_place(|| tui.unwatch());
    }
    ui::set_gap_state(gap);
    if let Some((act, w)) = later {
      self.helper_act(act, w).await;
    }
  }

  /// A line typed in a helper's view: a message for the helper, or one of
  /// the commands that make sense there. False to leave the view.
  fn view_input(
    &mut self,
    workspace: &str,
    line: &str,
    in_turn: bool,
    later: &mut Option<(Act, String)>,
  ) -> bool {
    let say = |tui: &mut Option<Tui>, text: &str| {
      if let Some(t) = tui {
        let _ = t.view_note(text);
      }
    };
    // A helper that waits on its question gets the text as the answer.
    let question = {
      let book = self.book.lock().expect("book");
      book
        .get(workspace)
        .and_then(|h| h.question.as_ref())
        .map(|q| q.id)
    };
    match parse_input(line) {
      Input::Empty => {}
      Input::Text(text) if question.is_some() => {
        let id = question.unwrap_or_default();
        match self.engine.answer_helper_question(workspace, id, &text) {
          Ok(()) => {
            let name = self.helper_name(workspace);
            if let Some(t) = &mut self.tui {
              t.hint(format!("answered {name}'s question"));
            }
          }
          Err(e) => say(&mut self.tui, &format!("not answered: {e:#}")),
        }
      }
      Input::Command(Command::Answer(name, text)) => {
        let said = self.answered(&name, &text);
        say(&mut self.tui, &said);
      }
      Input::Command(Command::Board(arg)) => {
        for line in self.board_lines(arg.as_deref()) {
          say(&mut self.tui, &line);
        }
      }
      Input::Text(text) => match self.engine.send_to_helper(workspace, &text) {
        Ok(()) => {
          let name = self.helper_name(workspace);
          if let Some(t) = &mut self.tui {
            t.hint(format!("sent to {name} · it answers in a turn of its own"));
          }
        }
        Err(e) => say(&mut self.tui, &format!("not sent: {e:#}")),
      },
      Input::Command(Command::Main | Command::Exit) => return false,
      Input::Command(Command::Watch(name)) => match self.book_name(&name) {
        Some(ws) => {
          if let Some(t) = &mut self.tui {
            let _ = tokio::task::block_in_place(|| t.watch(&ws));
          }
        }
        None => say(
          &mut self.tui,
          &format!("there is no helper named {name} in this session"),
        ),
      },
      Input::Command(Command::Cancel(name)) => self.cancel_helper(&name),
      Input::Command(Command::Nick(name, new)) => self.nick(&name, &new),
      Input::Command(Command::Helpers) => {
        for line in self.session_helper_lines() {
          say(&mut self.tui, &line);
        }
      }
      Input::Command(Command::Merge(name))
      | Input::Command(Command::Drop(name))
        if in_turn =>
      {
        let _ = name;
        say(
          &mut self.tui,
          "the main agent is working; that has to wait until its answer is \
           done",
        );
      }
      Input::Command(Command::Merge(name)) => {
        *later = self.book_name(&name).map(|ws| (Act::Merge, ws));
        return later.is_none();
      }
      Input::Command(Command::Drop(name)) => {
        *later = self.book_name(&name).map(|ws| (Act::Drop, ws));
        return later.is_none();
      }
      Input::Command(Command::Help(_)) => say(
        &mut self.tui,
        &format!(
          "in a helper's view: type to message it · /main, Esc or Alt+0 go \
           back · /watch NAME, {} switch · /helpers · /cancel NAME · /nick \
           NAME NEW · /merge NAME · /drop NAME · Alt+Down selects in the \
           panel",
          watch_keys()
        ),
      ),
      Input::Command(_) => say(
        &mut self.tui,
        "that command works in the main conversation; /main goes back there",
      ),
      Input::Invalid(msg) => say(&mut self.tui, &msg),
    }
    true
  }

  /// A panel action on the helper in `workspace`.
  async fn helper_act(&mut self, act: Act, workspace: String) {
    match act {
      Act::Cancel => self.cancel_helper(&workspace),
      Act::Merge => self.merge(workspace).await,
      Act::Drop => self.drop_helper(workspace),
      Act::Rename => {
        let name = self.helper_name(&workspace);
        self.prefill = format!("/nick {name} ");
      }
    }
  }

  /// Esc or Ctrl+C while the main agent works, or while only its helpers
  /// do: stops the turn and, by default (`[helpers] stop_with_main`),
  /// every helper of the session; says which helpers it stopped.
  fn stop(&mut self) {
    let engine = self.engine.clone();
    let stopped = tokio::task::block_in_place(|| engine.stop(None));
    if !stopped.helpers.is_empty() {
      note(stopped.summary());
    }
  }

  /// `/cancel NAME` and `c` in the panel.
  fn cancel_helper(&mut self, name: &str) {
    let shown = self
      .book_name(name)
      .map_or(name.to_string(), |ws| self.helper_name(&ws));
    let result = self.engine.cancel_helper(name);
    let text = match &result {
      Ok(()) => format!(
        "stopping {shown}; what it changed so far stays in its workspace"
      ),
      Err(e) => format!("{e:#}"),
    };
    match &mut self.tui {
      Some(t) if t.viewing().is_some() => {
        let _ = t.view_note(&text);
      }
      _ if result.is_ok() => note(text),
      _ => warn(text),
    }
  }

  /// `/nick NAME NEW` (and `r` in the panel, which prefills it).
  fn nick(&mut self, name: &str, new: &str) {
    let ws = self.book_name(name);
    let result = self.engine.rename_helper(name, new);
    if result.is_ok()
      && let Some(ws) = &ws
    {
      self.book.lock().expect("book").rename(ws, new);
    }
    let lines: Vec<String> = match &result {
      Ok(changed) => changed.notices.iter().map(|n| n.text.clone()).collect(),
      Err(e) => vec![format!("{e:#}")],
    };
    match &mut self.tui {
      Some(t) if t.viewing().is_some() => {
        for l in &lines {
          let _ = t.view_note(l);
        }
      }
      _ => match result {
        Ok(changed) => print_changed(&changed),
        Err(e) => warn(format!("{e:#}")),
      },
    }
  }

  /// A helper's approval request, put to the user on the terminal; the
  /// answer goes back to the helper.
  fn answer_helper(&mut self, workspace: &str) {
    let request = {
      let mut book = self.book.lock().expect("book");
      book.mark_asked(workspace);
      book.get(workspace).and_then(|h| h.asking.clone())
    };
    let Some(request) = request else {
      return;
    };
    // The prompt says whose request it is: `● login · edit_file a.rs`.
    let name = self.helper_name(workspace);
    let shown = chook_protocol::ApprovalRequest {
      title: format!("{name} · {}", request.title),
      ..request.clone()
    };
    let legend = &mut self.legend_shown;
    let (mut decision, reason, _choice) =
      tokio::task::block_in_place(|| crate::approval::ask(&shown, legend));
    if decision == Decision::Permanent {
      decision = Decision::Session;
      crate::approval::say(
        "a helper cannot add rules to your config; allowed for the rest of \
         its session instead",
      );
    }
    if let Err(e) = self
      .engine
      .answer_helper_approval(workspace, request.id, decision, reason)
    {
      warn(format!("{e:#}"));
    }
  }

  /// The rows of `/helpers`.
  fn session_helper_lines(&self) -> Vec<String> {
    let book = self.book.lock().expect("book");
    if book.is_empty() {
      return vec!["no helpers in this session yet".into()];
    }
    let entries = tui::panel::entries(
      &book,
      None,
      tui::panel::Main::default(),
      Instant::now(),
    );
    entries
      .iter()
      .zip(book.helpers())
      .map(|(e, h)| {
        let mut parts = vec![
          format!("{}", e.index.map_or(" ".into(), |i| i.to_string())),
          format!("{:<12}", e.name),
          format!("{:<10}", helper_state_name(h.state)),
          e.activity.clone(),
        ];
        if !e.usage.is_empty() {
          parts.push(e.usage.clone());
        }
        parts.push(e.elapsed.clone());
        if e.name != h.workspace {
          parts.push(format!("({})", h.workspace));
        }
        parts.join("  ")
      })
      .collect()
  }

  /// `/helpers`: this session's helpers; without the input box, from the
  /// engine.
  /// `/commands`: the model's commands of this session.
  fn list_commands(&mut self) {
    let list = self.engine.list_commands();
    if let Some(why) = &list.unavailable {
      note(format!("the model cannot run commands here: {why}"));
      return;
    }
    if let Some(s) = &list.sandbox {
      note(s);
    }
    if list.commands.is_empty() {
      note("no commands in this session yet");
      return;
    }
    for c in &list.commands {
      let place = if c.cwd == "." {
        String::new()
      } else {
        format!(" (in {})", c.cwd)
      };
      ui::print_text(
        &format!(
          "{:>3}  {:<12} {:>7.1} s  {:>6} lines  {}{}{place}",
          c.id,
          c.state,
          c.seconds,
          c.output_lines,
          if c.background { "[bg] " } else { "" },
          clip_line(&c.command, 70),
        ),
        "",
      );
    }
    note("/output ID shows a command's output, /stop ID stops one");
  }

  /// `/output [ID]` and Ctrl+O: what a command printed.
  fn show_output(&mut self, id: Option<u64>) {
    let Some(id) = id
      .or(self.last_command)
      .or_else(|| self.engine.list_commands().commands.first().map(|c| c.id))
    else {
      match &self.past_output {
        Some((line, output)) => show_saved_output(line, output),
        None => note("no command has run yet"),
      }
      return;
    };
    match self.engine.command_output(id, None) {
      Ok(out) => {
        let c = &out.command;
        note(format!(
          "command {id} `{}`: {} · {:.1} s · {} lines",
          clip_line(&c.command, 70),
          c.state,
          c.seconds,
          c.output_lines
        ));
        let text = out.text.trim_end_matches('\n');
        if text.is_empty() {
          note("(no output)");
        } else {
          let th = theme::current();
          let colors = stdout_colors();
          for line in text.lines() {
            println!("{}", ui::paint(th.dim, &format!("  {line}"), colors));
          }
        }
      }
      Err(e) => print_error(&e),
    }
  }

  /// The last lines of a command under its final line, with a hint
  /// when there is more.
  fn show_command_tail(&mut self, tool_id: &str) {
    let Some((&id, c)) = self
      .commands
      .iter()
      .find(|(_, c)| c.tool_id.as_deref() == Some(tool_id))
    else {
      return;
    };
    if c.background {
      return;
    }
    self.last_command = Some(id);
    let lines = c.last(4);
    let total = c.count + u64::from(!c.partial.is_empty());
    if lines.is_empty() || !ui::stderr_layout() {
      return;
    }
    let th = theme::current();
    let colors = stderr_colors();
    let width = ui::columns().saturating_sub(6);
    let mut text = String::new();
    for line in &lines {
      let line = crate::wrap::truncate(&line.replace('\t', "  "), width);
      text.push_str(&ui::paint(th.dim, &format!("    {line}"), colors));
      text.push('\n');
    }
    if total > lines.len() as u64 {
      let more = total - lines.len() as u64;
      text.push_str(&ui::paint(
        th.dim,
        &format!(
          "    … {more} more line{} · Ctrl+O shows all",
          if more == 1 { "" } else { "s" }
        ),
        colors,
      ));
      text.push('\n');
    }
    crate::anim::eprint_line(text.trim_end_matches('\n'));
  }

  fn list_session_helpers(&mut self) {
    if self.tui.is_none() {
      match self.engine.list_helpers() {
        Ok(list) => {
          let mine: Vec<_> =
            list.helpers.iter().filter(|h| h.this_session).collect();
          if mine.is_empty() {
            note("no helpers in this session yet");
          }
          for h in mine {
            ui::print_text(&helper_row(h), "");
          }
        }
        Err(e) => print_error(&e),
      }
      return;
    }
    let lines = self.session_helper_lines();
    for line in lines {
      ui::print_text(&line, "");
    }
    note(format!(
      "Alt+Down selects one in the panel, {} or /watch NAME watch it",
      watch_keys()
    ));
  }

  /// `/answer NAME TEXT`: the open question of a helper, answered by the
  /// user.
  fn answer_question(&mut self, name: &str, text: &str) {
    note(self.answered(name, text));
  }

  /// Answers helper `name`'s open question; what happened.
  fn answered(&mut self, name: &str, text: &str) -> String {
    let found = {
      let book = self.book.lock().expect("book");
      book
        .position(name)
        .map(|i| &book.helpers()[i])
        .map(|h| (h.name.clone(), h.question.as_ref().map(|q| q.id)))
    };
    match found {
      None => format!("there is no helper named {name} (see /helpers)"),
      Some((shown, None)) => format!("{shown} has no open question"),
      Some((shown, Some(id))) => {
        match self.engine.answer_helper_question(name, id, text) {
          Ok(()) => format!("answered {shown}'s question"),
          Err(e) => format!("not answered: {e:#}"),
        }
      }
    }
  }

  /// `/board`: the team board, all of it, one kind, a search, or `keep
  /// ID…` to keep entries as project notes.
  fn board(&mut self, arg: Option<&str>) {
    for line in self.board_lines(arg) {
      ui::print_text(&line, "");
    }
  }

  /// The lines `/board` prints.
  fn board_lines(&mut self, arg: Option<&str>) -> Vec<String> {
    let arg = arg.map(str::trim).unwrap_or("");
    if let Some(ids) = arg.strip_prefix("keep") {
      let ids: Result<Vec<u64>, _> = ids
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|w| !w.is_empty())
        .map(|w| w.trim_start_matches('#').parse::<u64>())
        .collect();
      return match ids {
        Ok(ids) if !ids.is_empty() => match self.engine.board_promote(&ids) {
          Ok(changed) => changed.notices.into_iter().map(|n| n.text).collect(),
          Err(e) => vec![format!("error: {e:#}")],
        },
        _ => vec!["use /board keep ID [ID…], e.g. /board keep 3 7".into()],
      };
    }
    let mut params = chook_protocol::BoardListParams::default();
    if let Some(kind) = chook_protocol::BoardKind::parse(arg) {
      params.kind = Some(kind);
    } else if !arg.is_empty() {
      params.query = Some(arg.to_string());
    }
    let list = self.engine.board_list(params);
    if let Some(why) = list.unavailable {
      return vec![why];
    }
    if list.entries.is_empty() {
      return vec![if arg.is_empty() {
        "the team board is empty".to_string()
      } else {
        format!("nothing on the team board for `{arg}`")
      }];
    }
    let mut lines: Vec<String> = list.entries.iter().map(board_line).collect();
    lines.push(
      "/board keep ID keeps a decision or interface as a project note".into(),
    );
    lines
  }

  /// Ctrl+G: edits `text` in the external editor and returns the text to
  /// put back on the input line. While the sandbox lock is on, the
  /// supervisor starts the editor (chook itself may not start programs).
  async fn open_editor(&self, text: String) -> String {
    let text = self.run_editor(text).await;
    tui::reclaim_console();
    text
  }

  /// The work of [`Self::open_editor`], without tidying up after it.
  async fn run_editor(&self, text: String) -> String {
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
          let yes = tokio::task::block_in_place(|| {
            crate::approval::chat_confirm(&question, true)
          });
          if !yes.unwrap_or(false) {
            return text;
          }
        }
        Policy::Allow => {}
      }
      if access.locked {
        // In the full screen, the editor gets the whole terminal.
        tokio::task::block_in_place(|| {
          crate::fullscreen::guest::exclusive(true)
        });
        let edited = self.engine.run_editor(text.clone()).await;
        tokio::task::block_in_place(|| {
          crate::fullscreen::guest::exclusive(false)
        });
        return match edited {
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
    let edited = tokio::task::block_in_place(|| {
      crate::fullscreen::guest::exclusive(true);
      let edited = editor::edit(&editor::editor(), &text);
      crate::fullscreen::guest::exclusive(false);
      edited
    });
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

  /// Prints the files of a message or a tool result: images drawn where
  /// the terminal can, else a line each.
  fn show_files(&self, files: &[chook_protocol::Attachment]) {
    if files.is_empty() || !ui::stdout_layout() {
      return;
    }
    let mut out = String::new();
    for a in files {
      out.push_str(&crate::attachments::show(
        a,
        self.graphics,
        ui::columns(),
        ui::rows(),
      ));
    }
    print!("{out}");
    use std::io::Write;
    let _ = std::io::stdout().flush();
  }

  /// Reads a file to attach. A file the session may read is read at
  /// once; one outside the project only after the user said yes,
  /// through the supervisor while the lock is on. None after a problem,
  /// which is printed.
  async fn attach_path(
    &mut self,
    word: &str,
  ) -> Option<chook_core::attach::Attachment> {
    let cwd = std::env::current_dir().unwrap_or_default();
    let home = chook_core::paths::home_dir();
    let path = crate::attachments::resolve(word, &cwd, home.as_deref());
    if self.pending.len() >= chook_core::attach::MAX_FILES {
      warn(format!(
        "at most {} files go with one message",
        chook_core::attach::MAX_FILES
      ));
      return None;
    }
    if !self.engine.readable_inside(&path) {
      let question = format!(
        "{}attach {} from outside the project?",
        margin(),
        path.display()
      );
      let yes = tokio::task::block_in_place(|| {
        crate::approval::chat_confirm(&question, true)
      })
      .unwrap_or(false);
      if !yes {
        note("not attached");
        return None;
      }
    }
    let read = self.engine.read_attachment(path.clone()).await;
    let made = read
      .and_then(|(name, bytes)| chook_core::attach::from_bytes(&name, &bytes));
    match made {
      Ok(a) => Some(a),
      Err(e) => {
        print_error(&e.context(format!("cannot attach {word}")));
        None
      }
    }
  }

  /// `/attach` without a path: the files waiting for the next message.
  fn list_pending(&self) {
    let files = self.pending.list();
    if files.is_empty() {
      note(
        "no files attached; /attach PATH or @path in a message attaches \
         one, /screenshot takes a screenshot",
      );
      return;
    }
    for (i, a) in files.iter().enumerate() {
      note(format!("{}. {}", i + 1, a.describe()));
    }
  }

  /// `/detach [N|all]`.
  fn detach(&self, arg: Option<&str>) {
    match arg {
      Some("all") => {
        let n = self.pending.clear();
        note(format!("removed {n} file{}", if n == 1 { "" } else { "s" }));
      }
      Some(n) => match n.parse::<usize>() {
        Ok(n) if n >= 1 => match self.pending.remove(Some(n - 1)) {
          Some(a) => note(format!("removed {}", a.name)),
          None => warn(format!("there is no file {n}; /attach lists them")),
        },
        _ => warn("use /detach, /detach N or /detach all"),
      },
      None => match self.pending.remove(None) {
        Some(a) => note(format!("removed {}", a.name)),
        None => note("no files attached"),
      },
    }
  }

  /// `/screenshot`: the user takes a screenshot (the desktop's own dialog
  /// asks), and it goes with the next message.
  async fn screenshot(&mut self, area: bool) {
    note(if area {
      "taking a screenshot: choose the area on your screen (Esc cancels)"
    } else {
      "taking a screenshot of the whole screen"
    });
    match self.engine.screenshot(area).await {
      Ok(Some(png)) => {
        let name = chrono::Local::now()
          .format("screenshot-%Y-%m-%d-%H%M%S.png")
          .to_string();
        match chook_core::attach::from_bytes(&name, &png) {
          Ok(a) => {
            note(format!("attached {}", a.describe()));
            self.pending.push(a);
          }
          Err(e) => print_error(&e),
        }
      }
      Ok(None) => note("no screenshot: cancelled"),
      Err(e) => print_error(&e),
    }
  }

  /// `/compact [focus]`.
  async fn compact(&mut self, focus: Option<String>) {
    let focus = focus.filter(|f| !f.trim().is_empty());
    let result = cancellable(self.engine.compact(focus)).await;
    self.drain();
    self.compacting = None;
    match result {
      // The `context_compacted` event drew the line.
      Some(Ok(_)) => {}
      Some(Err(e)) => print_error(&e),
      None => {
        self.engine.cancel();
        note("compaction stopped");
      }
    }
  }

  /// `/context`.
  async fn context(&mut self) {
    match self.engine.context().await {
      Ok(report) => ui::print_text(&context_report(&report), "  "),
      Err(e) => print_error(&e),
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

/// `ctx 62%` with the share of the window used, or `ctx 41k` when the
/// window is unknown; nothing before the first message.
fn context_meter(c: &chook_protocol::ContextStatus) -> Option<(String, f64)> {
  if c.used == 0 {
    return None;
  }
  match c.window {
    Some(w) if w > 0 => {
      let share = c.used as f64 / w as f64;
      Some((format!("ctx {:.0}%", (share * 100.0).min(999.0)), share))
    }
    _ => Some((
      format!("ctx {}", chook_core::context::short_count(c.used)),
      0.0,
    )),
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
    session_cost: chat::total_cost(s.session_cost, s.helpers_cost),
    fun: fun::enabled(),
    // While the model works, its answer so far; then the last answer.
    last: s
      .turn
      .as_ref()
      .map(chat::turn_text)
      .or_else(|| s.last.as_ref().map(chat::last_text)),
    context: s.context.as_ref().and_then(context_meter),
    busy: s.busy,
    viewing: None,
    badge: None,
    project: s.project.clone(),
    folders: s.folders.len(),
    tasks: s.tasks.clone(),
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
    HelperState::Dropped => "dropped",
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
    crate::approval::chat_line(&format!("{}{prompt}", margin()))
  }

  fn secret(&mut self, prompt: &str) -> Result<Option<String>> {
    crate::login::Terminal.secret(&format!("{}{prompt}", margin()))
  }

  fn confirm(&mut self, question: &str, default: bool) -> Result<bool> {
    crate::approval::chat_confirm(&format!("{}{question}", margin()), default)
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

/// Rows of the `/model` list: tier, effort levels, price and whether it
/// sees images. The current model shows the effort in use; the others the
/// configured level, else their own starting level.
fn model_items(
  names: &[String],
  current: &str,
  effort: Option<Effort>,
  wanted: Option<Effort>,
) -> Vec<Item> {
  // By family, the family of the model in use first; models for
  // embeddings are not for chat.
  let mine = model_family(current);
  let mut names: Vec<&String> = names
    .iter()
    .filter(|n| !n.to_ascii_lowercase().contains("embed"))
    .collect();
  names.sort_by_key(|n| {
    let f = model_family(n);
    (f != mine, f.to_lowercase())
  });
  names
    .into_iter()
    .map(|name| {
      let info = crate::models::info(name);
      let shown = if name == current {
        effort.or(wanted).or(info.start_level())
      } else {
        wanted.or(info.start_level())
      };
      let price = info.price.map(|p| p.short());
      let vision = match info.vision {
        Some(true) => Some("sees images"),
        Some(false) => Some("text only"),
        None => None,
      };
      let context = info
        .context
        .map(|n| format!("{} ctx", chook_core::context::short_count(n)));
      let about: Vec<String> = price
        .into_iter()
        .chain(context)
        .chain(vision.map(str::to_string))
        .collect();
      Item::new(name, &about.join(" · "))
        .with_search(&model_family(name))
        .with_model(info.tier, info.levels, shown)
    })
    .collect()
}

/// `/mode`'s argument without `--default`, and whether it was there.
fn split_default_flag(arg: Option<String>) -> (Option<String>, bool) {
  let Some(arg) = arg else {
    return (None, false);
  };
  let mut default = false;
  let words: Vec<&str> = arg
    .split_whitespace()
    .filter(|w| {
      let flag = matches!(*w, "--default" | "-d");
      default |= flag;
      !flag
    })
    .collect();
  let name = (!words.is_empty()).then(|| words.join(" "));
  (name, default)
}

/// The family of a model, for the order of `/model`'s list and its
/// filter: `Gemini`, `Llama`, `gpt-oss`, `Mistral`, ... from its name.
fn model_family(id: &str) -> String {
  let name = id.rsplit('/').next().unwrap_or(id).to_ascii_lowercase();
  if name.starts_with("gpt-oss") {
    return "gpt-oss".into();
  }
  let first = name
    .split(['-', '_', '.', ':', ' '])
    .next()
    .unwrap_or("")
    .trim_end_matches(|c: char| c.is_ascii_digit());
  match first {
    "gpt" | "chatgpt" | "o" => "OpenAI".into(),
    "mistral" | "mixtral" | "codestral" | "ministral" | "magistral"
    | "devstral" | "pixtral" => "Mistral".into(),
    f => {
      let mut c = f.chars();
      c.next()
        .map(|h| h.to_uppercase().chain(c).collect())
        .unwrap_or_else(|| "Other".into())
    }
  }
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

/// The final line of a compaction: what it did, and what it means.
pub(crate) fn compacted_lines(
  c: &chook_protocol::Compacted,
) -> (String, String) {
  use chook_core::context::short_tokens;
  let mut what = Vec::new();
  if c.summarized > 0 {
    what.push(format!(
      "{} message{} summarized",
      c.summarized,
      if c.summarized == 1 { "" } else { "s" }
    ));
  }
  if c.elided > 0 {
    what.push(format!(
      "{} old output{} cut down",
      c.elided,
      if c.elided == 1 { "" } else { "s" }
    ));
  }
  let title = format!(
    "compacted the conversation: {} → {}",
    short_tokens(c.tokens_before),
    short_tokens(c.tokens_after)
  );
  what.push("still searchable".to_string());
  what.push("the prompt cache starts over once".to_string());
  (title, what.join(" · "))
}

/// `recalled 3 passages from earlier (#12, #40)`.
pub(crate) fn recalled_line(
  passages: u32,
  messages: &[u64],
  conversations: &[chook_protocol::RecalledConversation],
) -> String {
  let s = if passages == 1 { "" } else { "s" };
  let numbers = |m: &[u64]| -> String {
    m.iter()
      .map(|n| format!("#{n}"))
      .collect::<Vec<_>>()
      .join(", ")
  };
  let earlier: Vec<String> = conversations
    .iter()
    .map(|c| format!("\"{}\" {}", c.title, numbers(&c.messages)))
    .collect();
  match (messages.is_empty(), earlier.is_empty()) {
    (_, true) => format!(
      "recalled {passages} passage{s} from earlier in this conversation ({})",
      numbers(messages)
    ),
    (true, false) => format!(
      "recalled {passages} passage{s} from earlier conversations ({})",
      earlier.join("; ")
    ),
    (false, false) => format!(
      "recalled {passages} passage{s} from earlier in this conversation ({}) \
       and from earlier conversations ({})",
      numbers(messages),
      earlier.join("; ")
    ),
  }
}

/// `/history search` as text: each passage under its conversation.
fn history_hits(r: &chook_protocol::HistorySearchResult) -> String {
  let mut out = String::new();
  for h in &r.hits {
    let date = h.created.get(..10).unwrap_or(&h.created);
    let what = match (h.role.as_str(), &h.call) {
      ("tool", Some(call)) => format!("output of {call}"),
      ("tool", None) => "tool output".to_string(),
      (role, _) => role.to_string(),
    };
    let mut why = chook_core::retrieval::search::explain(&h.words, h.meaning);
    if why.is_empty() {
      why.push("ranked".into());
    }
    out.push_str(&format!(
      "\"{}\" · {date} · #{} · {what} · {}\n  {}\n",
      h.title,
      h.message,
      h.conversation,
      why.join(", ")
    ));
    let text: String = h.text.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut: String = text.chars().take(240).collect();
    let more = if cut.len() < text.len() { "…" } else { "" };
    out.push_str(&format!("  {cut}{more}\n\n"));
  }
  out
}

/// `/context` as text: the meter, the parts, the compactions.
fn context_report(r: &chook_protocol::ContextReport) -> String {
  use chook_core::context::{short_count, short_tokens};
  let mut out = match r.window {
    Some(w) => format!(
      "{} · {} of {} ({:.0} %){}\n",
      r.model,
      short_count(r.used),
      short_tokens(w),
      r.used as f64 * 100.0 / w.max(1) as f64,
      if r.reported { "" } else { ", estimated" }
    ),
    None => format!(
      "{} · {} (the context window of this model is unknown; \
       [models.\"{}\"] context = N in the config file sets it)\n",
      r.model,
      short_tokens(r.used),
      r.model
    ),
  };
  if r.during_turn {
    out.push_str("as of the running turn's last step\n");
  }
  out.push('\n');
  let total: u64 = r.parts.iter().map(|p| p.tokens).sum::<u64>().max(1);
  for p in r.parts.iter().filter(|p| p.tokens > 0) {
    let share = p.tokens as f64 / total as f64;
    let bar = "█".repeat(((share * 20.0).round() as usize).max(1));
    out.push_str(&format!(
      "  {:<14} {:>6}  {bar}\n",
      p.name,
      short_count(p.tokens)
    ));
  }
  out.push('\n');
  if r.compactions > 0 {
    out.push_str(&format!(
      "compacted {} time{} · {} earlier message{} in the archive ({} \
       passages, search by {})\n",
      r.compactions,
      if r.compactions == 1 { "" } else { "s" },
      r.archived_messages,
      if r.archived_messages == 1 { "" } else { "s" },
      r.archived_passages,
      if r.meaning {
        "words and meaning"
      } else {
        "words"
      }
    ));
  }
  let auto = if r.auto_compact {
    format!(
      "compacts by itself at {:.0} % of the window",
      r.threshold * 100.0
    )
  } else {
    "automatic compaction is off".to_string()
  };
  out.push_str(&format!(
    "{auto} · recall {} · /compact [focus] does it now",
    if r.auto_recall { "on" } else { "off" }
  ));
  if let Some(m) = &r.compact_model {
    out.push_str(&format!(" · summaries by {m}"));
  }
  match r.history.as_str() {
    "off" => {}
    mode => out.push_str(&format!(
      "\nearlier conversations searchable ({}){} · /history search WORDS",
      if mode == "all" {
        "every project"
      } else {
        "this project"
      },
      if r.history_recall {
        ", recalled by themselves too"
      } else {
        ""
      }
    )),
  }
  out
}

fn effort_name(e: chook_protocol::Effort) -> String {
  serde_json::to_value(e)
    .ok()
    .and_then(|v| v.as_str().map(String::from))
    .unwrap_or_default()
}

/// `/help [NAME]` (see [`crate::slash::help`]).
fn print_help(name: Option<&str>) {
  let colors = stdout_colors();
  let paint = |text: &str| {
    if colors {
      format!("{COMMAND}{text}{Reset}")
    } else {
      text.to_string()
    }
  };
  match crate::slash::help(name, &custom_commands(), &paint) {
    Ok(lines) => {
      for (line, hang) in lines {
        ui::print_text(&line, &" ".repeat(hang));
      }
    }
    Err(e) => warn(e),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn cmd(c: Command) -> Input {
    Input::Command(c)
  }

  /// The status line follows the engine's status during a turn: after
  /// each request the session's cost (its helpers' included), the
  /// context meter and the answer's tokens so far.
  #[test]
  fn the_status_line_moves_during_a_turn() {
    let mut s: chook_protocol::Status = serde_json::from_value(
      serde_json::json!({"model": "m", "provider": "work", "mode": "ask",
        "tools": true, "busy": true, "session_cost": 0.01,
        "last": {"prompt_tokens": 211, "completion_tokens": 108,
                 "elapsed_ms": 1500},
        "context": {"window": 100000, "used": 20000, "auto_compact": true,
                    "threshold": 0.8}}),
    )
    .unwrap();
    let before = status_line(&s).line(200);
    assert!(before.contains("session $0.01 "), "{before}");
    assert!(before.contains("ctx 20%"), "{before}");
    assert!(before.contains("last 211→108"), "{before}");
    // Two more requests of the running turn, and a helper at work.
    s.session_cost = Some(0.03);
    s.helpers_cost = Some(0.02);
    s.turn = Some(chook_protocol::Usage {
      prompt_tokens: Some(41_200),
      completion_tokens: Some(2_100),
      cost: Some(0.02),
      ..Default::default()
    });
    s.context.as_mut().unwrap().used = 35_000;
    let during = status_line(&s).line(200);
    assert!(during.contains("session $0.05"), "{during}");
    assert!(during.contains("ctx 35%"), "{during}");
    // The turn's requests together: each sent the whole conversation
    // again, so the tokens in add up; the cached part is said.
    assert!(during.contains("this turn 41k in → 2.1k out"), "{during}");
    s.turn.as_mut().unwrap().cache_read = Some(36_000);
    let during = status_line(&s).line(200);
    assert!(
      during.contains("this turn 41k in (36k cached) → 2.1k out"),
      "{during}"
    );
    assert!(!during.contains("last"), "{during}");
  }

  #[test]
  fn context_and_rename_run_during_a_turn_and_switching_waits() {
    use chook_protocol::commands::runs_while_busy;
    assert!(runs_while_busy("/context"));
    assert!(runs_while_busy("/rename x"));
    assert!(!runs_while_busy("/model"));
    assert!(!runs_while_busy("/compact"));
  }

  #[test]
  fn the_update_note_names_both_versions_and_the_page() {
    assert_eq!(
      update_line(
        "0.2.0",
        "0.1.0",
        "https://github.com/KRuskowski/chook/releases/tag/v0.2.0",
        None
      ),
      "chook 0.2.0 is out (you have 0.1.0): \
       https://github.com/KRuskowski/chook/releases/tag/v0.2.0"
    );
  }

  #[test]
  fn the_update_note_says_what_to_do() {
    assert_eq!(
      update_line("0.2.0", "0.1.0", "https://x", Some("Run `chook update`.")),
      "chook 0.2.0 is out (you have 0.1.0): https://x\nRun `chook update`."
    );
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
  fn history_and_sessions_parse() {
    assert_eq!(parse_input("/history"), cmd(Command::History(None)));
    assert_eq!(
      parse_input("/history search staging  port"),
      cmd(Command::History(Some("staging  port".into())))
    );
    assert!(matches!(parse_input("/history staging"), Input::Invalid(_)));
    assert!(matches!(parse_input("/history search "), Input::Invalid(_)));
    assert_eq!(parse_input("/sessions"), cmd(Command::Sessions(None)));
    assert_eq!(parse_input("/sessions list"), cmd(Command::Sessions(None)));
    assert_eq!(
      parse_input("/sessions rm 2026-11-27_10-00-00"),
      cmd(Command::Sessions(Some("2026-11-27_10-00-00".into())))
    );
    assert!(matches!(parse_input("/sessions rm"), Input::Invalid(_)));
    assert!(matches!(parse_input("/sessions rm a b"), Input::Invalid(_)));
  }

  #[test]
  fn recall_lines_name_earlier_conversations() {
    assert_eq!(
      recalled_line(2, &[12, 40], &[]),
      "recalled 2 passages from earlier in this conversation (#12, #40)"
    );
    let earlier = [chook_protocol::RecalledConversation {
      id: "c".into(),
      title: "Set up staging".into(),
      messages: vec![5],
    }];
    assert_eq!(
      recalled_line(1, &[], &earlier),
      "recalled 1 passage from earlier conversations (\"Set up staging\" #5)"
    );
    assert_eq!(
      recalled_line(2, &[3], &earlier),
      "recalled 2 passages from earlier in this conversation (#3) and from \
       earlier conversations (\"Set up staging\" #5)"
    );
  }

  #[test]
  fn commands_parse() {
    assert_eq!(parse_input("/help"), cmd(Command::Help(None)));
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
    assert_eq!(parse_input("/undo"), cmd(Command::Undo));
    assert_eq!(parse_input("/rewind"), cmd(Command::Rewind));
    assert_eq!(parse_input("/init"), cmd(Command::Init));
    assert_eq!(parse_input("/usage"), cmd(Command::Usage));
    assert_eq!(parse_input("/save"), cmd(Command::Save(None)));
    assert_eq!(
      parse_input("/save ~/chat.md"),
      cmd(Command::Save(Some("~/chat.md".into())))
    );
    assert_eq!(parse_input("/copy"), cmd(Command::Copy));
    assert_eq!(parse_input("/agents"), cmd(Command::Agents));
    assert_eq!(
      parse_input("/answer api use cents, please"),
      cmd(Command::Answer("api".into(), "use cents, please".into()))
    );
    assert!(matches!(parse_input("/answer api"), Input::Invalid(_)));
    assert_eq!(parse_input("/board"), cmd(Command::Board(None)));
    assert_eq!(
      parse_input("/board keep 3 7"),
      cmd(Command::Board(Some("keep 3 7".into())))
    );
    assert_eq!(parse_input("/orchestrate"), cmd(Command::Orchestrate(None)));
    assert_eq!(
      parse_input("/orchestrate on"),
      cmd(Command::Orchestrate(Some(true)))
    );
    assert_eq!(
      parse_input("/orchestrate off"),
      cmd(Command::Orchestrate(Some(false)))
    );
    assert!(matches!(
      parse_input("/orchestrate maybe"),
      Input::Invalid(_)
    ));
    assert_eq!(parse_input("/memory"), cmd(Command::Memory(None)));
    assert_eq!(
      parse_input("/documents"),
      cmd(Command::Documents(crate::documents_cmd::Arg::List))
    );
    assert_eq!(
      parse_input("/documents keep big.pdf global"),
      cmd(Command::Documents(crate::documents_cmd::Arg::Keep(
        "big.pdf".into(),
        chook_protocol::DocumentScope::Global
      )))
    );
    assert!(matches!(
      parse_input("/documents shred x"),
      Input::Invalid(_)
    ));
    assert_eq!(
      parse_input("/instructions"),
      cmd(Command::Instructions(None))
    );
    assert_eq!(
      parse_input("/instructions global"),
      cmd(Command::Instructions(Some("global".into())))
    );
    assert!(matches!(
      parse_input("/instructions global project"),
      Input::Invalid(_)
    ));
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
    assert_eq!(parse_input("/prune"), cmd(Command::Prune(false)));
    assert_eq!(parse_input("/prune stale"), cmd(Command::Prune(true)));
    assert_eq!(parse_input("/prune all"), cmd(Command::PruneAll));
    assert!(matches!(parse_input("/prune old"), Input::Invalid(_)));
    assert_eq!(parse_input("/exit"), cmd(Command::Exit));
    assert_eq!(parse_input("/folders"), cmd(Command::Folders));
    assert_eq!(
      parse_input("/add-dir ~/notes"),
      cmd(Command::AddDir("~/notes".into(), false))
    );
    assert_eq!(
      parse_input("/add-dir --read-only /srv/docs"),
      cmd(Command::AddDir("/srv/docs".into(), true))
    );
    assert_eq!(
      parse_input("/add-dir -r /srv/docs"),
      cmd(Command::AddDir("/srv/docs".into(), true))
    );
    assert!(matches!(parse_input("/add-dir"), Input::Invalid(_)));
    assert_eq!(
      parse_input("/remove-dir web"),
      cmd(Command::RemoveDir("web".into()))
    );
    assert!(matches!(parse_input("/remove-dir"), Input::Invalid(_)));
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
      msg.contains("Did you mean /mode, /model or /models?"),
      "{msg}"
    );
    let Input::Invalid(msg) = parse_input("/frobnicate x") else {
      panic!("expected an error");
    };
    assert!(!msg.contains("Did you mean"), "{msg}");
    // A typo is never sent to the model either.
    let Input::Invalid(msg) = parse_input("/usge") else {
      panic!("expected an error");
    };
    assert!(msg.contains("Did you mean /usage?"), "{msg}");
    assert!(msg.contains("write // or a space first"), "{msg}");
  }

  #[test]
  fn a_slash_after_a_space_or_doubled_is_a_message() {
    assert_eq!(parse_input(" /usage"), Input::Text("/usage".into()));
    assert_eq!(parse_input("//usage"), Input::Text("/usage".into()));
    assert_eq!(parse_input("/usage"), cmd(Command::Usage));
    assert_eq!(parse_input("/cost"), cmd(Command::Usage));
    assert_eq!(
      parse_input("/help model"),
      cmd(Command::Help(Some("model".into())))
    );
    assert_eq!(
      parse_input("/? keys"),
      cmd(Command::Help(Some("keys".into())))
    );
  }

  /// The names `parse_command` matches, read from its source: every
  /// `"/name"` in the pattern of a match arm.
  fn parsed_names() -> Vec<String> {
    let src = include_str!("repl.rs");
    let start = src.find("fn parse_command(").expect("parse_command");
    let body = &src[start..];
    let body = &body[..body.find("\n}\n").expect("its end")];
    let mut names = Vec::new();
    for line in body.lines() {
      let line = line.trim();
      if !line.starts_with('"') || !line.contains("=>") {
        continue;
      }
      let pattern = &line[..line.find("=>").unwrap()];
      for part in pattern.split('|') {
        let part = part.trim().trim_matches('"');
        if part.starts_with('/') && !part.contains(':') {
          names.push(part.to_string());
        }
      }
    }
    names
  }

  #[test]
  fn every_command_the_chat_handles_is_in_the_catalogue_and_back() {
    use chook_protocol::commands::{COMMANDS, find};
    let parsed = parsed_names();
    assert!(parsed.len() > 50, "{parsed:?}");
    for name in &parsed {
      let c = find(name);
      assert!(c.is_some(), "{name} is handled but not in the catalogue");
    }
    for c in COMMANDS {
      for name in std::iter::once(&c.name).chain(c.aliases) {
        assert!(
          parsed.iter().any(|p| p == name),
          "{name} is in the catalogue but the chat does not handle it"
        );
        // And it really parses as a command: never a message, never
        // unknown.
        let line = if c.required() {
          format!("{name} x y")
        } else {
          name.to_string()
        };
        match parse_input(&line) {
          Input::Command(_) => {}
          Input::Invalid(msg) => {
            assert!(!msg.contains("unknown command"), "{line}: {msg}")
          }
          other => panic!("{line}: {other:?}"),
        }
      }
    }
  }

  #[test]
  fn version_and_about_print_the_details() {
    assert_eq!(parse_input("/version"), Input::Command(Command::Version));
    assert_eq!(parse_input("/about"), Input::Command(Command::Version));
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
  fn custom_commands_parse_complete_and_describe() {
    let list = chook_protocol::CustomCommandList {
      commands: vec![chook_protocol::CustomCommandInfo {
        name: "zz-review".into(),
        description: Some("Review a file".into()),
        argument_hint: Some("FILE".into()),
        origin: "project".into(),
        path: "/p/.chook/commands/zz-review.md".into(),
        allowed_tools: Vec::new(),
        model: None,
        effort: None,
      }],
      ..Default::default()
    };
    set_custom(&list);
    assert_eq!(
      parse_input("/zz-review src/a.rs  tests"),
      cmd(Command::Custom(
        "zz-review".into(),
        "src/a.rs  tests".into()
      ))
    );
    assert_eq!(
      parse_input("/zz-review"),
      cmd(Command::Custom("zz-review".into(), String::new()))
    );
    // Built-in commands win; unknown ones stay errors.
    assert_eq!(parse_input("/help"), cmd(Command::Help(None)));
    assert!(matches!(parse_input("/zz-other"), Input::Invalid(_)));
    let (start, found) = complete_input("/zz", 3, Vec::new);
    assert_eq!((start, found), (0, vec!["/zz-review".to_string()]));
    assert_eq!(
      custom_description("/zz-review").as_deref(),
      Some("FILE · Review a file")
    );
    assert_eq!(custom_description("/help"), None);
  }

  #[test]
  fn completes_commands() {
    let (start, found) = complete_input("/mo", 3, || panic!("not needed"));
    assert_eq!(start, 0);
    assert_eq!(found, vec!["/model", "/models", "/mode"]);
    let (_, found) = complete_input("/he", 3, Vec::new);
    assert_eq!(found, vec!["/helpers", "/help"]);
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
    assert_eq!(
      found,
      ["/resume", "/rename", "/retry", "/rewind", "/remove-dir"]
    );
  }

  #[test]
  fn custom_commands_cannot_take_a_built_in_name() {
    let catalogue = chook_protocol::commands::COMMANDS.iter();
    let names =
      catalogue.flat_map(|c| std::iter::once(&c.name).chain(c.aliases));
    for name in names.filter(|n| **n != "/?") {
      let name = name.trim_start_matches('/');
      assert!(
        chook_core::custom_commands::RESERVED.contains(&name),
        "/{name} is not reserved for custom commands"
      );
    }
  }

  #[test]
  fn model_rows_show_tier_effort_price_and_window() {
    let names: Vec<String> = ["gemini-pro", "claude-opus-5-5", "llama", "x"]
      .map(String::from)
      .to_vec();
    // The current model shows the level in use.
    let items = model_items(&names, "gemini-pro", Some(Effort::High), None);
    assert_eq!(items[0].effort(), Some(Effort::High));
    assert_eq!(items[0].tier, Some(crate::models::Tier::Frontier));
    assert_eq!(
      items[0].about, "1M ctx · sees images",
      "no price unless certain"
    );
    // Others start at their own level, or the configured one.
    assert_eq!(items[1].effort(), Some(Effort::Medium));
    assert_eq!(items[1].about, "$4/$20 · 1M ctx · sees images");
    assert_eq!(items[2].about, "128k ctx · text only");
    assert_eq!(items[3].about, "", "not known either way");
    assert_eq!(items[2].effort(), None);
    assert!(items[2].levels.is_empty());
    assert_eq!(items[3].tier, None);
    let items = model_items(&names, "llama", None, Some(Effort::Max));
    let named = |n: &str| items.iter().find(|i| i.name == n).unwrap();
    // The model in use comes first.
    assert_eq!(items[0].name, "llama");
    assert_eq!(
      named("gemini-pro").effort(),
      Some(Effort::High),
      "fitted to l·m·h"
    );
    assert_eq!(named("claude-opus-5-5").effort(), Some(Effort::Max));
  }

  #[test]
  fn the_model_list_of_a_gateway_goes_by_family_and_scrolls() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let names: Vec<String> = [
      "gemini-2.5-flash",
      "gemini-2.5-pro",
      "gemini-embedding-001",
      "gemma-3-27b",
      "llama-3.3-70b",
      "llama-4-maverick",
      "gpt-oss-120b",
      "gpt-oss-20b",
      "mistral-small",
      "mistral-medium",
      "claude-sonnet",
      "gemini-2.0-flash",
      "gemini-2.0-flash-lite",
      "gemma-3-12b",
      "mistral-large",
      "qwen3-coder",
    ]
    .map(String::from)
    .to_vec();
    let items = model_items(&names, "llama-4-maverick", None, None);
    let order: Vec<&str> = items.iter().map(|i| i.name.as_str()).collect();
    // The family in use first, then by family; no embeddings.
    assert_eq!(&order[..2], ["llama-3.3-70b", "llama-4-maverick"]);
    assert_eq!(order[2], "claude-sonnet");
    assert!(!order.iter().any(|n| n.contains("embedding")), "{order:?}");
    assert_eq!(order.len(), 15);
    // In a short terminal every model is reached with ↓, and typing a
    // family finds its models.
    let mut p = Picker::new("Select a model", "models", None);
    p.set_items(items);
    let mut seen = std::collections::BTreeSet::new();
    for _ in 0..15 {
      let w = p.window(5);
      assert!(w.contains(&p.selected()), "{w:?} {}", p.selected());
      seen.insert(p.items()[p.matches()[p.selected()]].name.clone());
      p.key(KeyEvent::new(KeyCode::Down, KeyModifiers::NONE));
    }
    assert_eq!(seen.len(), 15);
    for c in "mistral".chars() {
      p.key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
    }
    assert_eq!(p.matches().len(), 3);
  }

  #[test]
  fn mode_default_flag_is_taken_off_the_name() {
    let s = |t: &str| Some(t.to_string());
    assert_eq!(split_default_flag(s("yolo --default")), (s("yolo"), true));
    assert_eq!(split_default_flag(s("--default ask")), (s("ask"), true));
    assert_eq!(split_default_flag(s("plan")), (s("plan"), false));
    assert_eq!(split_default_flag(s("--default")), (None, true));
    assert_eq!(split_default_flag(None), (None, false));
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
