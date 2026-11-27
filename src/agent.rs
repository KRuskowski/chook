//! Agent mode: the model reads and edits files in one folder through the
//! tools in [`crate::tools`], and the user approves every change.
//!
//! The loop itself lives in the chat loop (`repl::Repl::ask`): it sends the
//! conversation with the tool definitions, and when an answer ends with tool
//! calls it hands them to [`Agent::run_calls`], appends the results and asks
//! the model again. This module runs the calls: reads go straight through
//! and print one dim line each; changes show a summary and a coloured diff
//! and wait for an answer typed on the terminal device (`/dev/tty`, or
//! `CONIN$` on Windows), so approval works with piped stdin, in one-shot
//! mode and inside the interactive chat alike.

use std::io::Write;

use anstyle::{AnsiColor, Color, Effects, Reset, Style};
use serde_json::Value;

use crate::anim::{self, Outcome, Task};
use crate::chat::{colors_enabled, stderr_colors};
use crate::client::ToolCall;
use crate::helpers::{self, Helpers, Unavailable};
use crate::lockdown::{Level, Report};
use crate::sandbox::{Access, Sandbox};
use crate::theme;
use crate::tools;
use crate::ui::{self, BULLET, RESULT};
use crate::workspace;
use crate::wrap::{self, Wrap};

/// Most rounds of tool calls for one question before chook stops asking
/// the model again.
pub const MAX_ROUNDS: usize = 30;

/// What the model is told when a change cannot be approved.
pub const NO_APPROVAL: &str = "user approval unavailable; rerun with --yes";

const BOLD: Style = Style::new().effects(Effects::BOLD);
const YELLOW: Style =
  Style::new().fg_color(Some(Color::Ansi(AnsiColor::Yellow)));
const CYAN: Style = Style::new().fg_color(Some(Color::Ansi(AnsiColor::Cyan)));

/// How the kernel lock was set up at startup.
#[derive(Debug, Clone)]
pub enum Lock {
  /// `--no-lockdown`: only the path checks apply.
  Skipped,
  /// Landlock was requested; the report says how much of it holds.
  Applied(Report),
}

impl Lock {
  /// True when the kernel restricts this process: files outside the root
  /// and the data folder are out of reach, and nothing can be executed.
  pub fn active(&self) -> bool {
    matches!(self, Lock::Applied(r) if r.level != Level::NotEnforced)
  }

  /// For the status line, e.g. `Landlock fully enforced (ABI 7)`.
  pub fn describe(&self) -> String {
    match self {
      Lock::Skipped => "Landlock off (--no-lockdown)".to_string(),
      Lock::Applied(report) => {
        let summary = report.summary();
        let rest = summary.strip_prefix("Landlock: ").unwrap_or(&summary);
        format!("Landlock {rest}")
      }
    }
  }
}

/// The user's answer to `apply?`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
  Yes,
  /// No, with an optional reason the model gets to see.
  No(Option<String>),
  /// Yes, and to every further change in this session.
  All,
  /// No, and stop the whole answer.
  Quit,
}

/// Reads an answer like `y`, `yes`, `n`, `n: too risky`, `no, use X`, `a`,
/// `all`, `q`, `quit` (any case). `None` when the answer is not one of
/// them, including an empty line.
pub fn parse_answer(line: &str) -> Option<Answer> {
  let line = line.trim();
  let split = line
    .find(|c: char| !c.is_alphabetic())
    .unwrap_or(line.len());
  let (word, rest) = line.split_at(split);
  let rest = rest
    .trim_start_matches(|c: char| c.is_whitespace() || ":,;-—".contains(c))
    .trim();
  match word.to_lowercase().as_str() {
    "y" | "yes" => Some(Answer::Yes),
    "a" | "all" => Some(Answer::All),
    "q" | "quit" => Some(Answer::Quit),
    "n" | "no" => {
      Some(Answer::No((!rest.is_empty()).then(|| rest.to_string())))
    }
    _ => None,
  }
}

/// What became of a round of tool calls.
#[derive(Debug, Default)]
pub struct Ran {
  /// One result per call, in the order of the calls: (call id, text for
  /// the model).
  pub results: Vec<(String, String)>,
  /// The user chose `quit` (or pressed Ctrl+C at the prompt): do not ask
  /// the model again.
  pub stopped: bool,
}

/// What the user decided about a change shown to them.
enum Decision {
  /// Yes; `all` when they also said yes to every further change.
  Apply { all: bool },
  /// There is no terminal to ask on, and no `--yes`.
  NoTerminal,
  /// No, with an optional reason for the model.
  Declined(Option<String>),
  /// No, and stop the whole answer.
  Quit,
}

/// The file tools of a session in agent mode.
pub struct Agent {
  pub sandbox: Sandbox,
  /// Tools are offered to the model (`/agent off` turns this off).
  pub enabled: bool,
  /// Apply changes without asking (`--yes`, or `a` at a prompt).
  pub approve_all: bool,
  pub lock: Lock,
  /// Helper agents, or why there are none.
  pub helpers: Result<Helpers, Unavailable>,
  definitions: Value,
}

impl Agent {
  pub fn new(
    sandbox: Sandbox,
    approve_all: bool,
    lock: Lock,
    helpers: Result<Helpers, Unavailable>,
  ) -> Agent {
    let mut definitions = sandbox.definitions();
    if let (Ok(h), Some(list)) = (&helpers, definitions.as_array_mut()) {
      list.extend(h.definitions());
    }
    Agent {
      sandbox,
      enabled: true,
      approve_all,
      lock,
      helpers,
      definitions,
    }
  }

  /// The tool definitions to send, unless agent mode is switched off.
  pub fn tools(&self) -> Option<&Value> {
    self.enabled.then_some(&self.definitions)
  }

  fn access_name(&self) -> &'static str {
    match self.sandbox.access() {
      Access::ReadOnly => "read-only",
      Access::ReadWrite => "read-write",
    }
  }

  /// One line such as
  /// `agent mode · root /src/app · read-write · Landlock fully enforced
  /// (ABI 7)`.
  pub fn status(&self) -> String {
    let mut parts = vec![
      if self.enabled {
        "agent mode".to_string()
      } else {
        "agent mode off (tools not offered; /agent on)".to_string()
      },
      format!("root {}", self.sandbox.root().display()),
      self.access_name().to_string(),
      self.lock.describe(),
    ];
    if self.approve_all && self.sandbox.access() == Access::ReadWrite {
      parts.push("changes applied without asking".to_string());
    }
    if let Ok(h) = &self.helpers {
      parts.push(h.status());
    }
    parts.join(" · ")
  }

  /// Instructions added in front of the user's own system prompt.
  pub fn system_prompt(&self) -> String {
    let name = self
      .sandbox
      .root()
      .file_name()
      .map(|n| n.to_string_lossy().into_owned())
      .unwrap_or_else(|| "/".to_string());
    let mut text = format!(
      "You can work with the files of one project folder (named `{name}`) \
       through the tools you have been given. All paths are relative to \
       that folder; nothing outside it can be reached, and there is no tool \
       that runs commands. Look at the files (list_files, search, \
       read_file) before answering questions about them."
    );
    match self.sandbox.access() {
      Access::ReadWrite => text.push_str(
        " Read a file before you change it. Prefer edit_file for small \
         changes and use write_file for new files or complete rewrites. \
         When the user asks for a change, make it with the tools instead \
         of only showing it: chook shows every change to the user and asks \
         for approval, so do not ask for permission in your answer first. \
         When a change is declined, do not repeat it unless the user asks \
         you to; take their reason into account. Never claim that you \
         changed a file unless a tool result confirmed it.",
      ),
      Access::ReadOnly => text.push_str(
        " This session is read-only: you cannot change any file, so \
         describe changes instead of claiming to make them.",
      ),
    }
    if helpers::is_helper() {
      text.push_str(helpers::HELPER_PROMPT);
    } else {
      text.push_str(&helpers::system_prompt(self.helpers.as_ref()));
    }
    text
  }

  /// Runs one round of tool calls and returns one result per call. Blocks
  /// while waiting for the user's approval.
  pub fn run_calls(&mut self, calls: &[ToolCall]) -> Ran {
    // Running helpers show their lines while chook works.
    anim::background_show();
    let ran = self.run_calls_inner(calls);
    anim::background_hide();
    ran
  }

  fn run_calls_inner(&mut self, calls: &[ToolCall]) -> Ran {
    let mut ran = Ran::default();
    for call in calls {
      if ran.stopped {
        skipped(&format!("{}: not run, stopped", describe(call, None)));
        ran.results.push((
          call.id.clone(),
          "Not run: the user stopped this answer before this call.".to_string(),
        ));
        continue;
      }
      let result = self.run_call(call, &mut ran.stopped);
      if let Some(e) = self.sandbox.take_audit_error() {
        warn(&e);
      }
      ran.results.push((call.id.clone(), result));
    }
    ran
  }

  /// Runs one call. Each call gets a task line on stderr: animated while
  /// it is planned or written, then `✓`, `✗` or `–` (not applied). No
  /// animation runs while the diff is shown and the answer is awaited.
  fn run_call(&mut self, call: &ToolCall, stopped: &mut bool) -> String {
    if helpers::is_tool(&call.name) {
      return self.run_helper_call(call, stopped);
    }
    let tc = tools::ToolCall {
      id: call.id.clone(),
      name: call.name.clone(),
      arguments: call.arguments.clone(),
    };
    let task = Task::start(&working_label(call));
    let plan = match self.sandbox.plan(&tc) {
      Ok(plan) => plan,
      Err(err) => {
        let text = err.to_string();
        task.finish(
          Outcome::Failed,
          Some(&describe(call, None)),
          Some(&first_line(&text)),
        );
        return text;
      }
    };
    let title = describe(call, plan.paths().first());
    if !plan.needs_approval() {
      let result = self.sandbox.apply(plan);
      let summary = result_summary(&call.name, &result);
      task.finish(Outcome::Done, Some(&title), summary.as_deref());
      return result;
    }
    // Clears the line before the diff appears.
    drop(task);
    let summary = plan.summary();
    let diff = plan.diff().unwrap_or("").to_string();
    let path = plan.paths().first().cloned().unwrap_or_default();
    match self.decide(&title, &summary, &diff) {
      Decision::Apply { all: false } => self.write(plan, &path, ""),
      Decision::Apply { all: true } => {
        self.write(plan, &path, " (further changes are applied without asking)")
      }
      Decision::NoTerminal => {
        declined(&format!(
          "{path}: not applied, there is no terminal to ask on; rerun with \
           --yes to apply changes without asking"
        ));
        self.sandbox.deny(plan, Some(NO_APPROVAL));
        format!(
          "Not applied: {NO_APPROVAL}. `{path}` was not changed. The user \
           has to run chook again with --yes to allow changes without being \
           asked."
        )
      }
      Decision::Declined(reason) => {
        declined(&format!("{path}: not applied, declined"));
        self.sandbox.deny(plan, reason.as_deref())
      }
      Decision::Quit => {
        *stopped = true;
        declined(&format!("{path}: not applied, stopping this answer"));
        self
          .sandbox
          .deny(plan, Some("the user stopped this answer"))
      }
    }
  }

  /// Shows a change (summary and coloured diff) and asks whether to apply
  /// it: on the terminal device, or not at all with `--yes`. Helper lines
  /// are off the screen meanwhile.
  fn decide(&mut self, title: &str, summary: &str, diff: &str) -> Decision {
    anim::background_hide();
    let change = Change {
      title,
      summary,
      diff,
    };
    let decision = self.ask(&change);
    anim::background_show();
    decision
  }

  fn ask(&mut self, change: &Change) -> Decision {
    let on_stderr = ui::stderr_layout().then(ui::columns);
    if self.approve_all {
      change.show(&mut std::io::stderr(), on_stderr, stderr_colors());
      return Decision::Apply { all: false };
    }
    let Some(mut tty) = Terminal::open() else {
      change.show(&mut std::io::stderr(), on_stderr, stderr_colors());
      return Decision::NoTerminal;
    };
    let colors = colors_enabled();
    // The terminal device is a terminal, so it always gets the layout.
    change.show(&mut tty, Some(ui::columns()), colors);
    let indent = "   ";
    let answer = loop {
      let prompt = if colors {
        format!(
          "{indent}{BOLD}apply?{Reset} [y]es / [n]o / [a]ll for this \
           session / [q]uit: "
        )
      } else {
        format!(
          "{indent}apply? [y]es / [n]o / [a]ll for this session / [q]uit: "
        )
      };
      match tty.read_line(&prompt) {
        Line::Text(text) => match parse_answer(&text) {
          Some(answer) => break answer,
          None => tty.say(&format!("{indent}please answer y, n, a or q")),
        },
        Line::Interrupted | Line::Eof => break Answer::Quit,
      }
    };
    let answer = match answer {
      Answer::No(None) => match tty.read_line(&format!(
        "{indent}reason for the model (optional, Enter to skip): "
      )) {
        Line::Text(reason) => Answer::No(Some(reason)),
        Line::Interrupted | Line::Eof => Answer::Quit,
      },
      other => other,
    };
    match answer {
      Answer::Yes => Decision::Apply { all: false },
      Answer::All => {
        self.approve_all = true;
        Decision::Apply { all: true }
      }
      Answer::No(reason) => {
        Decision::Declined(reason.filter(|r| !r.trim().is_empty()))
      }
      Answer::Quit => Decision::Quit,
    }
  }

  /// `spawn_agent`, `agent_status`, `wait_agents`, `agent_diff` and
  /// `request_merge`.
  fn run_helper_call(&mut self, call: &ToolCall, stopped: &mut bool) -> String {
    let h = match &self.helpers {
      Ok(h) => h,
      Err(Unavailable(why)) => {
        skipped(&format!("{}: helpers are not available", call.name));
        return format!("Not run: helper agents are not available: {why}.");
      }
    };
    let args: Value = serde_json::from_str(&call.arguments).unwrap_or_default();
    let name = args["name"].as_str().unwrap_or("").trim().to_string();
    if call.name == "request_merge" {
      let (result, stop) = self.merge_helper(&name);
      *stopped |= stop;
      return result;
    }
    let label = match call.name.as_str() {
      "spawn_agent" => "starting a helper".to_string(),
      "wait_agents" => "waiting for helpers".to_string(),
      "agent_diff" => format!("looking at the changes of {name}"),
      _ => "checking on helpers".to_string(),
    };
    // Waiting has the helpers' own lines to look at.
    let task = (call.name != "wait_agents").then(|| Task::start(&label));
    let result = h
      .run(&call.name, &call.arguments)
      .unwrap_or_else(|| format!("Unknown tool {}", call.name));
    let line = if result.starts_with("Error:") {
      Err(format!("{}: {}", call.name, first_line(&result)))
    } else {
      Ok(match call.name.as_str() {
        "spawn_agent" => {
          let name = result.split('`').nth(1).unwrap_or("?");
          if crate::fun::enabled() && ui::stderr_layout() {
            format!("hatched {name}")
          } else {
            format!("started helper {name}")
          }
        }
        "wait_agents" => "waited for helpers".to_string(),
        "agent_diff" => format!("looked at the changes of {name}"),
        _ => "checked on helpers".to_string(),
      })
    };
    let task = task.unwrap_or_else(|| Task::start(&label));
    match line {
      Ok(text) => task.done(&text),
      Err(text) => task.fail(&text),
    }
    result
  }

  /// Shows a finished helper's changes and merges them into the project
  /// when the user approves (`request_merge` and `/merge`). Returns the
  /// result for the model and whether the user chose to stop.
  pub fn merge_helper(&mut self, name: &str) -> (String, bool) {
    let h = match &self.helpers {
      Ok(h) => h,
      Err(Unavailable(why)) => {
        return (
          format!("Not merged: helpers are not available: {why}."),
          false,
        );
      }
    };
    if let Err(e) = workspace::validate_name(name) {
      let text = format!("Not merged: {e:#}");
      skipped(&text);
      return (text, false);
    }
    let task = Task::start(&format!("preparing the merge of {name}"));
    let d = match h.diff(name) {
      Ok(d) => d,
      Err(e) => {
        let text = format!("Not merged: {e:#}");
        task.fail(&first_line(&text));
        return (text, false);
      }
    };
    if d.diff.files.is_empty() {
      task.skip(&format!("{name}: nothing to merge"));
      return (
        format!("`{name}` changed nothing; there is nothing to merge."),
        false,
      );
    }
    if !d.blocking.is_empty() {
      let text = format!(
        "Not merged: the project has uncommitted changes to {} that the \
         merge would touch. The user has to commit or stash them first.",
        workspace::list_files(&d.blocking)
      );
      task.fail(&first_line(&text));
      return (text, false);
    }
    drop(task);
    let files = d.diff.files.len();
    let into = d
      .into
      .clone()
      .unwrap_or_else(|| "the current commit".to_string());
    let summary = format!(
      "Merge helper {name} into {into} ({files} file{}, +{} -{})",
      if files == 1 { "" } else { "s" },
      d.diff.added,
      d.diff.removed
    );
    let title = format!("merge helper {name}");
    match self.decide(&title, &summary, &d.diff.patch) {
      Decision::Apply { all } => {
        let task = Task::step(&format!("merging {name}"));
        let h = self.helpers.as_ref().expect("checked above");
        match h.merge(name) {
          Ok((commit, branch, files)) => {
            let into = branch.unwrap_or_else(|| "the current commit".into());
            let short = commit.get(..10).unwrap_or(&commit);
            let line = format!(
              "merged {name} into {into} ({short}){}",
              if all {
                " (further changes are applied without asking)"
              } else {
                ""
              }
            );
            task.finish(Outcome::Done, None, Some(&line));
            (
              format!(
                "Merged `{name}` into `{into}` as merge commit {short} \
                 ({files} file{}). Its workspace stays until the user drops \
                 it (/drop {name}).",
                if files == 1 { "" } else { "s" }
              ),
              false,
            )
          }
          Err(e) => {
            let text = format!("Not merged: {e:#}");
            task.finish(Outcome::Failed, None, Some(&first_line(&text)));
            (text, false)
          }
        }
      }
      Decision::NoTerminal => {
        declined(&format!(
          "{name}: not merged, there is no terminal to ask on; rerun with \
           --yes to merge without asking"
        ));
        (
          format!(
            "Not merged: {NO_APPROVAL}. The project was not changed; the \
             helper's work stays in its workspace."
          ),
          false,
        )
      }
      Decision::Declined(reason) => {
        declined(&format!("{name}: not merged, declined"));
        let mut text = format!(
          "The user declined merging `{name}`; the project was not changed."
        );
        if let Some(reason) = reason {
          text.push_str(&format!(" Their reason: {}", reason.trim()));
        }
        (text, false)
      }
      Decision::Quit => {
        declined(&format!("{name}: not merged, stopping this answer"));
        (
          format!(
            "Not merged: the user stopped this answer; `{name}` was not \
             merged."
          ),
          true,
        )
      }
    }
  }

  /// `/drop NAME`: deletes a workspace after the user confirms.
  pub fn drop_helper(&mut self, name: &str) -> Result<String, String> {
    let h = self
      .helpers
      .as_ref()
      .map_err(|Unavailable(why)| why.clone())?;
    workspace::validate_name(name).map_err(|e| format!("{e:#}"))?;
    let info = h
      .list(Some(name))
      .map_err(|e| format!("{e:#}"))?
      .into_iter()
      .next()
      .ok_or_else(|| format!("there is no workspace named `{name}`"))?;
    if info.meta.state.active() {
      return Err(format!(
        "the helper in `{name}` is still {}",
        info.meta.state.name()
      ));
    }
    {
      let Some(mut tty) = Terminal::open() else {
        return Err("there is no terminal to confirm on".into());
      };
      let what = if info.meta.state == workspace::State::Merged {
        "merged".to_string()
      } else {
        format!("{}, not merged", info.meta.state.name())
      };
      let prompt = format!(
        "delete workspace {name} ({what}) at {}? [y/N]: ",
        info.path.display()
      );
      match tty.read_line(&prompt) {
        Line::Text(t) if matches!(parse_answer(&t), Some(Answer::Yes)) => {}
        _ => return Ok(format!("kept {name}")),
      }
    }
    h.delete(name).map_err(|e| format!("{e:#}"))?;
    Ok(format!("deleted workspace {name}"))
  }

  /// Applies an approved change behind a task line.
  fn write(
    &self,
    plan: crate::tools::Plan,
    path: &str,
    suffix: &str,
  ) -> String {
    let task = Task::step(&format!("writing {path}"));
    let result = self.sandbox.apply(plan);
    // Success messages are fixed (see `Sandbox::apply`); anything else is
    // an error that came up while writing.
    let line = format!("{}{suffix}", first_line(&result));
    let outcome = if ["Created ", "Edited ", "Replaced "]
      .iter()
      .any(|p| result.starts_with(p))
    {
      Outcome::Done
    } else {
      Outcome::Failed
    };
    task.finish(outcome, None, Some(&line));
    result
  }
}

/// What a task line says while a call runs, e.g. `reading src/main.rs`.
fn working_label(call: &ToolCall) -> String {
  let args: Value = serde_json::from_str(&call.arguments).unwrap_or_default();
  let path = args["path"]
    .as_str()
    .filter(|p| !p.is_empty())
    .unwrap_or(".");
  match call.name.as_str() {
    "read_file" => format!("reading {path}"),
    "list_files" => format!("listing {path}"),
    "search" => format!("searching {path}"),
    "write_file" | "edit_file" => format!("preparing a change to {path}"),
    name => format!("running {}", clip(name, 64)),
  }
}

/// A final `–` line for a call that was not carried out.
fn skipped(text: &str) {
  Task::start(text).finish(Outcome::Skipped, Some(text), None);
}

/// A final `⎿` line under a change that was shown but not carried out.
fn declined(text: &str) {
  Task::step(text).finish(Outcome::Skipped, None, Some(text));
}

/// A short summary of a tool's result for the line under the call, e.g.
/// `120 lines` or `3 matches in 2 files`.
pub fn result_summary(tool: &str, result: &str) -> Option<String> {
  let first = result.lines().next().unwrap_or("").trim();
  let notes = |l: &&str| l.starts_with('[') && l.ends_with(']');
  match tool {
    "read_file" => {
      if let Some(range) = first
        .strip_prefix('[')
        .and_then(|r| r.strip_suffix(']'))
        .and_then(|r| r.rsplit_once(": lines "))
      {
        return Some(format!("lines {}", range.1));
      }
      if result.lines().count() <= 1 && first.ends_with(" is empty.") {
        return Some("empty".to_string());
      }
      let n = result.lines().filter(|l| !notes(l)).count();
      Some(plural(n, "line", "lines"))
    }
    "list_files" => {
      if first.ends_with(" is empty.") || first.starts_with("No files") {
        return Some(clip(first.trim_end_matches('.'), 80));
      }
      let n = result.lines().filter(|l| !notes(l)).count();
      let more = if result.contains("[Truncated") {
        ", more not shown"
      } else {
        ""
      };
      Some(format!("{}{more}", plural(n, "entry", "entries")))
    }
    "search" => {
      if first.starts_with("No matches") {
        return Some("no matches".to_string());
      }
      let tail = result.lines().find(|l| l.ends_with(" files]"))?;
      let inner = tail.trim_start_matches('[').trim_end_matches(']');
      let (lines, files) = inner.split_once(" matching lines in ")?;
      let files = files.trim_end_matches(" files");
      Some(format!("{lines} matching lines in {files} files"))
    }
    _ => (!first.is_empty()).then(|| clip(first, 120)),
  }
}

fn plural(n: usize, one: &str, many: &str) -> String {
  if n == 1 {
    format!("1 {one}")
  } else {
    format!("{n} {many}")
  }
}

/// A short description of a call for the dim progress line, e.g.
/// `read src/main.rs (lines 1-120)`. `rel` is the path as resolved by the
/// sandbox, when the call was valid.
pub fn describe(call: &ToolCall, rel: Option<&String>) -> String {
  let args: Value = serde_json::from_str(&call.arguments).unwrap_or_default();
  let text = |key: &str| args[key].as_str().map(str::to_string);
  let path = rel.cloned().or_else(|| text("path"));
  match call.name.as_str() {
    "read_file" => {
      let path = path.unwrap_or_default();
      let lines = match (args["start_line"].as_u64(), args["end_line"].as_u64())
      {
        (Some(s), Some(e)) => format!(" (lines {s}-{e})"),
        (Some(s), None) => format!(" (from line {s})"),
        (None, Some(e)) => format!(" (lines 1-{e})"),
        (None, None) => String::new(),
      };
      format!("read {path}{lines}")
    }
    "list_files" => {
      let mut out = format!("list {}", path.unwrap_or_else(|| ".".into()));
      let mut flags = Vec::new();
      if args["recursive"].as_bool() == Some(true) {
        flags.push("recursive".to_string());
      }
      if let Some(glob) = text("glob") {
        flags.push(glob);
      }
      if !flags.is_empty() {
        out.push_str(&format!(" ({})", flags.join(", ")));
      }
      out
    }
    "search" => {
      let mut out = format!(
        "search /{}/ in {}",
        clip(&text("pattern").unwrap_or_default(), 60),
        path.unwrap_or_else(|| ".".into())
      );
      if let Some(glob) = text("glob") {
        out.push_str(&format!(" ({glob})"));
      }
      out
    }
    "write_file" | "edit_file" => {
      format!("{} {}", call.name, path.unwrap_or_default())
    }
    name => format!("{} {}", clip(name, 64), clip(&call.arguments, 80)),
  }
}

fn clip(s: &str, max: usize) -> String {
  match s.char_indices().nth(max) {
    Some((i, _)) => format!("{}…", &s[..i]),
    None => s.to_string(),
  }
}

fn first_line(s: &str) -> String {
  clip(s.lines().next().unwrap_or(""), 160)
}

fn styled_line(style: Style, text: &str) {
  anim::suspend(|| ui::eline(style, text));
}

fn warn(text: &str) {
  styled_line(YELLOW, text);
}

/// A change waiting for approval.
struct Change<'a> {
  /// The call, e.g. `edit_file calc.py`.
  title: &'a str,
  /// e.g. `Edit calc.py (+1 -1)`.
  summary: &'a str,
  diff: &'a str,
}

impl Change<'_> {
  /// Writes the change, coloured when `colors`: laid out for a terminal
  /// `columns` wide, or as plain summary and diff lines.
  fn show(&self, out: &mut dyn Write, columns: Option<usize>, colors: bool) {
    let text = match columns {
      Some(columns) => {
        ui::gap();
        ui::wrote();
        render_change_layout(self, columns, colors)
      }
      None => render_change(self.summary, self.diff, colors),
    };
    anim::suspend(|| {
      let _ = write!(out, "{text}");
      let _ = out.flush();
    });
  }
}

/// ` ● edit_file calc.py`, `   ⎿ Edit calc.py (+1 -1)` and the diff
/// indented below, its long lines cut at the edge.
fn render_change_layout(
  change: &Change,
  columns: usize,
  colors: bool,
) -> String {
  let t = theme::current();
  let marker = ui::paint(t.list_marker, &format!("{BULLET} "), colors);
  let mut out = wrap::block(change.title, &marker, "  ", columns, colors);
  let marker = format!("  {} ", ui::paint(t.dim, RESULT, colors));
  let summary = ui::paint(BOLD, change.summary, colors);
  out.push_str(&wrap::block(&summary, &marker, "    ", columns, colors));
  let mut w = Wrap::fixed(Vec::new(), columns, colors);
  w.set_block("    ", "    ");
  let _ = w.set_hard(true);
  let _ = w.write_all(render_change("", change.diff, colors).as_bytes());
  let _ = w.finish();
  out.push_str(&String::from_utf8_lossy(&w.into_inner()));
  out
}

fn render_change(summary: &str, diff: &str, colors: bool) -> String {
  let t = theme::current();
  let mut out = String::new();
  if !summary.is_empty() {
    if colors {
      out.push_str(&format!("{BOLD}{summary}{Reset}\n"));
    } else {
      out.push_str(&format!("{summary}\n"));
    }
  }
  for line in diff.lines() {
    let style = if line.starts_with("+++") || line.starts_with("---") {
      BOLD
    } else if line.starts_with('+') {
      t.diff_added
    } else if line.starts_with('-') {
      t.diff_removed
    } else if line.starts_with("@@") {
      CYAN
    } else {
      t.dim
    };
    if colors {
      out.push_str(&format!("{style}{line}{Reset}\n"));
    } else {
      out.push_str(line);
      out.push('\n');
    }
  }
  out
}

/// A line read from the terminal.
enum Line {
  Text(String),
  /// Ctrl+C. Only the Unix terminal reader produces it.
  #[cfg_attr(not(unix), allow(dead_code))]
  Interrupted,
  /// Ctrl+D on an empty line, or the terminal went away.
  Eof,
}

/// The controlling terminal, opened directly so that approval works even
/// when stdin is a pipe.
struct Terminal {
  #[cfg(unix)]
  file: std::fs::File,
  #[cfg(windows)]
  input: std::io::BufReader<std::fs::File>,
}

impl Write for Terminal {
  fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
    #[cfg(unix)]
    return self.file.write(buf);
    #[cfg(not(unix))]
    return std::io::stderr().write(buf);
  }

  fn flush(&mut self) -> std::io::Result<()> {
    #[cfg(unix)]
    return self.file.flush();
    #[cfg(not(unix))]
    return std::io::stderr().flush();
  }
}

impl Terminal {
  fn say(&mut self, text: &str) {
    let _ = writeln!(self, "{text}");
  }
}

#[cfg(unix)]
impl Terminal {
  fn open() -> Option<Terminal> {
    let file = std::fs::OpenOptions::new()
      .read(true)
      .write(true)
      .open("/dev/tty")
      .ok()?;
    use std::os::fd::AsRawFd;
    // SAFETY: isatty only inspects the open descriptor.
    if unsafe { libc::isatty(file.as_raw_fd()) } != 1 {
      return None;
    }
    Some(Terminal { file })
  }

  /// Shows `prompt` and reads one line with simple editing (Backspace,
  /// Ctrl+U). The terminal is switched to non-canonical mode without
  /// signals for the duration, so Ctrl+C arrives here as a key and stops
  /// the answer right away instead of being swallowed by the runtime's
  /// signal handler.
  fn read_line(&mut self, prompt: &str) -> Line {
    use std::io::Read;
    use std::os::fd::AsRawFd;
    let fd = self.file.as_raw_fd();
    // SAFETY: termios is plain data, filled in by tcgetattr.
    let mut saved: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: fd is an open terminal; saved is a valid termios.
    if unsafe { libc::tcgetattr(fd, &mut saved) } != 0 {
      return Line::Eof;
    }
    let mut raw = saved;
    raw.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG);
    raw.c_cc[libc::VMIN] = 1;
    raw.c_cc[libc::VTIME] = 0;
    // SAFETY: as above.
    unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) };
    struct Restore(i32, libc::termios);
    impl Drop for Restore {
      fn drop(&mut self) {
        // SAFETY: restores the settings read above on the same fd.
        unsafe { libc::tcsetattr(self.0, libc::TCSANOW, &self.1) };
      }
    }
    let _restore = Restore(fd, saved);

    let _ = write!(self.file, "{prompt}");
    let _ = self.file.flush();
    let mut line: Vec<u8> = Vec::new();
    let mut byte = [0u8; 1];
    loop {
      match self.file.read(&mut byte) {
        Ok(1) => {}
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
        _ => return Line::Eof,
      }
      match byte[0] {
        b'\r' | b'\n' => {
          let _ = write!(self.file, "\r\n");
          return Line::Text(String::from_utf8_lossy(&line).into_owned());
        }
        0x03 => {
          let _ = write!(self.file, "^C\r\n");
          return Line::Interrupted;
        }
        0x04 if line.is_empty() => {
          let _ = write!(self.file, "\r\n");
          return Line::Eof;
        }
        0x7f | 0x08 => {
          if pop_char(&mut line) {
            let _ = write!(self.file, "\x08 \x08");
          }
        }
        0x15 => {
          while pop_char(&mut line) {
            let _ = write!(self.file, "\x08 \x08");
          }
        }
        0x1b => skip_escape(&mut self.file),
        b if b < 0x20 => {}
        b => {
          line.push(b);
          let _ = self.file.write_all(&[b]);
        }
      }
      let _ = self.file.flush();
    }
  }
}

/// Removes the last UTF-8 character; false when `line` was empty.
#[cfg_attr(not(unix), allow(dead_code))]
fn pop_char(line: &mut Vec<u8>) -> bool {
  let Some(last) = line.iter().rposition(|&b| b & 0xc0 != 0x80) else {
    return !std::mem::take(line).is_empty();
  };
  line.truncate(last);
  true
}

/// Consumes the rest of an escape sequence (arrow keys and the like).
#[cfg(unix)]
fn skip_escape(file: &mut std::fs::File) {
  use std::io::Read;
  let mut byte = [0u8; 1];
  if file.read(&mut byte).ok() != Some(1) || byte[0] != b'[' {
    return;
  }
  while file.read(&mut byte).ok() == Some(1) {
    if (0x40..=0x7e).contains(&byte[0]) {
      return;
    }
  }
}

#[cfg(windows)]
impl Terminal {
  fn open() -> Option<Terminal> {
    let file = std::fs::OpenOptions::new()
      .read(true)
      .write(true)
      .open("CONIN$")
      .ok()?;
    Some(Terminal {
      input: std::io::BufReader::new(file),
    })
  }

  fn read_line(&mut self, prompt: &str) -> Line {
    use std::io::BufRead;
    let _ = write!(self, "{prompt}");
    let _ = self.flush();
    let mut line = String::new();
    match self.input.read_line(&mut line) {
      Ok(0) | Err(_) => Line::Eof,
      Ok(_) => Line::Text(line.trim_end_matches(['\r', '\n']).to_string()),
    }
  }
}

#[cfg(not(any(unix, windows)))]
impl Terminal {
  fn open() -> Option<Terminal> {
    None
  }

  fn read_line(&mut self, _prompt: &str) -> Line {
    Line::Eof
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn answers_parse() {
    assert_eq!(parse_answer("y"), Some(Answer::Yes));
    assert_eq!(parse_answer(" YES "), Some(Answer::Yes));
    assert_eq!(parse_answer("a"), Some(Answer::All));
    assert_eq!(parse_answer("All"), Some(Answer::All));
    assert_eq!(parse_answer("q"), Some(Answer::Quit));
    assert_eq!(parse_answer("quit"), Some(Answer::Quit));
    assert_eq!(parse_answer("n"), Some(Answer::No(None)));
    assert_eq!(parse_answer("no"), Some(Answer::No(None)));
    assert_eq!(
      parse_answer("n: keep the old name"),
      Some(Answer::No(Some("keep the old name".into())))
    );
    assert_eq!(
      parse_answer("no, use tabs"),
      Some(Answer::No(Some("use tabs".into())))
    );
    assert_eq!(
      parse_answer("n wrong file"),
      Some(Answer::No(Some("wrong file".into())))
    );
  }

  #[test]
  fn unclear_answers_are_asked_again() {
    for line in ["", "   ", "maybe", "yep", "nope", "1", "?"] {
      assert_eq!(parse_answer(line), None, "{line:?}");
    }
  }

  #[test]
  fn pop_char_removes_whole_utf8_characters() {
    let mut line = "aü".as_bytes().to_vec();
    assert!(pop_char(&mut line));
    assert_eq!(line, b"a");
    assert!(pop_char(&mut line));
    assert!(line.is_empty());
    assert!(!pop_char(&mut line));
  }

  fn call(name: &str, args: &str) -> ToolCall {
    ToolCall {
      id: "c".into(),
      name: name.into(),
      arguments: args.into(),
    }
  }

  #[test]
  fn calls_are_described_briefly() {
    let read = call(
      "read_file",
      r#"{"path":"./src/main.rs","start_line":1,"end_line":120}"#,
    );
    assert_eq!(
      describe(&read, Some(&"src/main.rs".to_string())),
      "read src/main.rs (lines 1-120)"
    );
    assert_eq!(
      describe(&call("read_file", r#"{"path":"/etc/passwd"}"#), None),
      "read /etc/passwd"
    );
    assert_eq!(
      describe(
        &call("list_files", r#"{"recursive":true,"glob":"*.rs"}"#),
        None
      ),
      "list . (recursive, *.rs)"
    );
    assert_eq!(
      describe(
        &call("search", r#"{"pattern":"fn main","path":"src"}"#),
        None
      ),
      "search /fn main/ in src"
    );
    assert_eq!(
      describe(&call("frobnicate", "not json"), None),
      "frobnicate not json"
    );
  }

  #[test]
  fn diffs_are_coloured_by_line_kind() {
    let diff = "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new\n same\n";
    let plain = render_change("Edit x (+1 -1)", diff, false);
    assert_eq!(plain, format!("Edit x (+1 -1)\n{diff}"));
    let coloured = render_change("Edit x (+1 -1)", diff, true);
    let t = theme::current();
    assert!(coloured.contains(&format!("{}+new{Reset}", t.diff_added)));
    assert!(coloured.contains(&format!("{}-old{Reset}", t.diff_removed)));
    assert!(coloured.contains(&format!("{BOLD}+++ b/x{Reset}")));
  }

  #[test]
  fn changes_are_laid_out_under_the_call() {
    let diff = "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new line that is a bit \
                too long\n";
    let change = Change {
      title: "edit_file x",
      summary: "Edit x (+1 -1)",
      diff,
    };
    let out = render_change_layout(&change, 30, false);
    assert_eq!(
      out,
      " ● edit_file x\n   ⎿ Edit x (+1 -1)\n     --- a/x\n     +++ b/x\n     \
       @@ -1 +1 @@\n     -old\n     +new line that is a bit \n       too \
       long\n"
    );
  }

  #[test]
  fn results_are_summarised() {
    let s = |tool, result| result_summary(tool, result);
    assert_eq!(s("read_file", "a\nb\nc\n").as_deref(), Some("3 lines"));
    assert_eq!(
      s("read_file", "[src/a.rs: lines 1-120 of 300]\nx\n").as_deref(),
      Some("lines 1-120 of 300")
    );
    assert_eq!(s("read_file", "`a` is empty.").as_deref(), Some("empty"));
    assert_eq!(s("list_files", "a\nb/\n").as_deref(), Some("2 entries"));
    assert_eq!(
      s("list_files", "a\n[Truncated: showing 1 of 9 entries.]").as_deref(),
      Some("1 entry, more not shown")
    );
    assert_eq!(
      s("search", "a:1: x\nb:2: y\n[2 matching lines in 2 files]").as_deref(),
      Some("2 matching lines in 2 files")
    );
    assert_eq!(
      s("search", "No matches for `x` in `.`.").as_deref(),
      Some("no matches")
    );
    assert_eq!(s("other", "done\nmore").as_deref(), Some("done"));
  }
}
