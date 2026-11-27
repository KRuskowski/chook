//! The file tools of a session: the model reads and edits files in one
//! folder through the tools in [`crate::tools`], as far as the session's
//! mode and permission rules allow (see [`crate::permissions`]).
//!
//! The loop itself lives in the chat loop (`repl::Repl::ask`): it sends the
//! conversation with the tool definitions, and when an answer ends with tool
//! calls it hands them to [`Agent::run_calls`], appends the results and asks
//! the model again. This module runs the calls. Each call is located first
//! (where its path leads, canonical), then decided: denied calls are
//! refused with the reason, allowed ones run, and the ones that need a yes
//! show what they would do and wait for an answer typed on the terminal
//! device (`/dev/tty`, or `CONIN$` on Windows), so approval works with
//! piped stdin, in one-shot mode and inside the interactive chat alike.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anstyle::{AnsiColor, Color, Effects, Reset, Style};
use anyhow::{Context, Result, anyhow};
use serde_json::Value;

use crate::anim::{self, Outcome, Task};
use crate::audit::{self, Decision as AuditDecision};
use crate::chat::{colors_enabled, stderr_colors};
use crate::client::ToolCall;
use crate::helpers::{self, Helpers, Unavailable};
use crate::lockdown::{Level, Report};
use crate::permissions::{
  self, Class, Mode, Origin, Permissions, Policy, Rule, Source, Subject,
  Verdict,
};
use crate::sandbox::{Located, Sandbox, Visibility, VisibilityFn};
use crate::settings::Settings;
use crate::supervisor;
use crate::theme;
use crate::tools;
use crate::ui::{self, BULLET, RESULT};
use crate::workspace;
use crate::wrap::{self, Wrap};

/// Most rounds of tool calls for one question before chook stops asking
/// the model again.
pub const MAX_ROUNDS: usize = 30;

/// What the model is told when a change cannot be approved.
pub const NO_APPROVAL: &str = "user approval unavailable; rerun with --yes \
                               (or --mode auto-edit for changes)";

const BOLD: Style = Style::new().effects(Effects::BOLD);
const YELLOW: Style =
  Style::new().fg_color(Some(Color::Ansi(AnsiColor::Yellow)));
const CYAN: Style = Style::new().fg_color(Some(Color::Ansi(AnsiColor::Cyan)));

/// How the kernel lock was set up at startup.
#[derive(Debug, Clone)]
pub enum Lock {
  /// `--no-lockdown` or `[sandbox] landlock = false`: only the path checks
  /// apply. The text says which.
  Skipped(String),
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
      Lock::Skipped(why) => format!("Landlock off ({why})"),
      Lock::Applied(report) => {
        let summary = report.summary();
        let rest = summary.strip_prefix("Landlock: ").unwrap_or(&summary);
        format!("Landlock {rest}")
      }
    }
  }
}

/// The user's answer at an approval prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
  /// `y`: yes, this once.
  Yes,
  /// `s`: yes, and to this class on this file for the rest of the session.
  Session,
  /// `p`: yes, and add a permanent rule to the user config.
  Permanent,
  /// `n`: no (a reason may follow right away: `n: wrong file`).
  No(Option<String>),
  /// `d`: no, and tell the model why (asked for when not given).
  Reason(Option<String>),
  /// `q`: no, and stop the whole answer.
  Quit,
}

/// Reads an answer like `y`, `s`, `p`, `n`, `n: too risky`, `d use X`,
/// `q` (any case, also spelled out: `yes`, `session`, `always`, `no`,
/// `quit`). `None` when the answer is not one of them, including an empty
/// line.
pub fn parse_answer(line: &str) -> Option<Answer> {
  let line = line.trim();
  let split = line
    .find(|c: char| !c.is_alphabetic())
    .unwrap_or(line.len());
  let (word, rest) = line.split_at(split);
  let rest = rest
    .trim_start_matches(|c: char| c.is_whitespace() || ":,;-—".contains(c))
    .trim();
  let reason = (!rest.is_empty()).then(|| rest.to_string());
  match word.to_lowercase().as_str() {
    "y" | "yes" => Some(Answer::Yes),
    "s" | "session" => Some(Answer::Session),
    "p" | "always" | "permanent" => Some(Answer::Permanent),
    "q" | "quit" => Some(Answer::Quit),
    "n" | "no" => Some(Answer::No(reason)),
    "d" | "decline" => Some(Answer::Reason(reason)),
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
  /// Ids of the calls that failed (refused by the sandbox or an error
  /// while running), for providers that mark failed results.
  pub failed: Vec<String>,
}

/// What the user decided about a call shown to them.
enum Approval {
  /// Yes; the answer key (`y`, `s` or `p`).
  Yes(&'static str),
  /// There is no terminal to ask on.
  NoTerminal,
  /// No, with an optional reason for the model; the answer key.
  Declined(Option<String>, &'static str),
  /// No, and stop the whole answer.
  Quit,
}

/// A call waiting for a yes.
struct Pending<'a> {
  /// The call, e.g. `edit_file calc.py`.
  title: &'a str,
  /// e.g. `Edit calc.py (+1 -1)`.
  summary: &'a str,
  /// The diff, or other text to show under the summary.
  body: &'a str,
  /// The question, e.g. `apply?`.
  verb: &'a str,
  class: Class,
  /// The path, for `s` and `p` rules.
  located: Option<&'a Located>,
}

/// The mode and rules of a session; shared with the sandbox, which asks
/// them which files a listing may show.
#[derive(Debug)]
struct State {
  perms: Permissions,
  mode: Mode,
  origin: Origin,
  /// The mode `/agent on` goes back to.
  last_tools: Mode,
}

/// One row of the `/permissions` dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassRow {
  pub class: Class,
  /// What applies to the class as a whole.
  pub verdict: Verdict,
  /// The class-wide session rule, if any.
  pub session: Option<Policy>,
  /// Rules for parts of the class (paths, names).
  pub narrower: usize,
}

/// The file tools of a session.
pub struct Agent {
  pub sandbox: Sandbox,
  state: Arc<Mutex<State>>,
  pub lock: Lock,
  /// Helper agents, or why there are none.
  pub helpers: Result<Helpers, Unavailable>,
  /// The supervisor, when one runs (it starts the editor, saves logins
  /// and rules while the lock is on, and runs the helpers).
  pub supervisor: Option<Arc<Mutex<supervisor::Client>>>,
  /// Programs the supervisor may start for the user.
  pub exec: Vec<String>,
  /// The user config file.
  pub user_file: Option<PathBuf>,
  home: Option<PathBuf>,
  /// The answer keys were explained at a prompt already.
  legend_shown: bool,
}

impl Agent {
  pub fn new(
    sandbox: Sandbox,
    settings: &Settings,
    lock: Lock,
    helpers: Result<Helpers, Unavailable>,
    supervisor: Option<Arc<Mutex<supervisor::Client>>>,
  ) -> Agent {
    let state = Arc::new(Mutex::new(State {
      perms: settings.perms.clone(),
      mode: settings.mode,
      origin: settings.origin,
      last_tools: if settings.mode == Mode::Chat {
        Mode::AutoEdit
      } else {
        settings.mode
      },
    }));
    let shared = Arc::clone(&state);
    let root = sandbox.root().to_path_buf();
    let visibility: VisibilityFn = Arc::new(move |abs: &Path, shown: &str| {
      let Ok(s) = shared.lock() else {
        return Visibility::Hidden;
      };
      let rel = abs.starts_with(&root).then_some(shown);
      let subject = Subject::Path { rel, abs };
      match s
        .perms
        .decide(s.mode, s.origin, Class::Read, &subject)
        .policy
      {
        Policy::Allow => Visibility::Shown,
        Policy::Ask => Visibility::NeedsApproval,
        Policy::Deny => Visibility::Hidden,
      }
    });
    Agent {
      sandbox: sandbox.with_visibility(visibility),
      state,
      lock,
      helpers,
      supervisor,
      exec: settings.exec.clone(),
      user_file: settings.user_file.clone(),
      home: dirs::home_dir(),
      legend_shown: false,
    }
  }

  fn state(&self) -> std::sync::MutexGuard<'_, State> {
    self.state.lock().expect("permission state")
  }

  pub fn mode(&self) -> Mode {
    self.state().mode
  }

  /// Switches the mode for the rest of the session.
  pub fn set_mode(&self, mode: Mode) {
    let mut s = self.state();
    s.mode = mode;
    s.origin = Origin::Session;
    if mode != Mode::Chat {
      s.last_tools = mode;
    }
  }

  /// Shift+Tab: the next mode (see [`Mode::next`]).
  pub fn cycle_mode(&self) -> Mode {
    let next = self.mode().next();
    self.set_mode(next);
    next
  }

  /// The mode `/agent on` returns to.
  pub fn last_tool_mode(&self) -> Mode {
    self.state().last_tools
  }

  /// Decides a call of `class` on `subject` in the current mode.
  pub fn decide(&self, class: Class, subject: &Subject) -> Verdict {
    let s = self.state();
    s.perms.decide(s.mode, s.origin, class, subject)
  }

  /// The rows of the `/permissions` dialog.
  pub fn class_rows(&self) -> Vec<ClassRow> {
    let s = self.state();
    Class::ALL
      .into_iter()
      .map(|class| ClassRow {
        class,
        verdict: s.perms.class_policy(s.mode, s.origin, class),
        session: s.perms.session_class(class),
        narrower: s
          .perms
          .rules()
          .iter()
          .filter(|r| r.class == class && !r.class_wide())
          .count(),
      })
      .collect()
  }

  /// Every rule with its source, for `/permissions`.
  pub fn rules(&self) -> Vec<Rule> {
    self.state().perms.rules().into_iter().cloned().collect()
  }

  /// Sets (or removes) the class-wide session rule for `class`.
  pub fn set_session_class(&self, class: Class, policy: Option<Policy>) {
    self.state().perms.set_session_class(class, policy);
  }

  /// Removes a session rule, by its [`Rule::describe`] text.
  pub fn remove_session_rule(&self, text: &str) -> bool {
    self.state().perms.remove_session(text)
  }

  /// The tool definitions to send in the current mode; `None` in `chat`.
  pub fn tools(&self) -> Option<Value> {
    let (mode, offered) = {
      let s = self.state();
      let offered = |c: Class| s.perms.offered(s.mode, s.origin, c);
      (
        s.mode,
        [
          offered(Class::Read),
          offered(Class::Write),
          offered(Class::Edit),
          offered(Class::Spawn),
          offered(Class::Merge),
        ],
      )
    };
    if mode == Mode::Chat {
      return None;
    }
    let [read, write, edit, spawn, merge] = offered;
    let mut list: Vec<Value> = Vec::new();
    let all = tools::definitions(crate::sandbox::Access::ReadWrite);
    for def in all.as_array().into_iter().flatten() {
      let name = def["function"]["name"].as_str().unwrap_or("");
      let keep = match name {
        "write_file" => write,
        "edit_file" => edit,
        _ => read,
      };
      if keep {
        list.push(def.clone());
      }
    }
    if let Ok(h) = &self.helpers {
      for def in h.definitions() {
        let keep = match def["function"]["name"].as_str().unwrap_or("") {
          "spawn_agent" => spawn,
          "request_merge" => merge,
          _ => true,
        };
        if keep {
          list.push(def);
        }
      }
    }
    Some(Value::Array(list))
  }

  /// A warning when the folder is the home folder or `/`.
  pub fn broad_root_note(&self) -> Option<String> {
    let root = self.sandbox.root();
    crate::settings::broad_root(root).map(|what| {
      format!(
        "note: the folder is {what} ({}); the model can reach all of it",
        root.display()
      )
    })
  }

  /// The short line for a one-shot question: only what deserves a word
  /// (a broad folder, a kernel lock that is off or partial); None when
  /// everything is as it should be.
  pub fn notable_status(&self) -> Option<String> {
    let mut notes = Vec::new();
    if let Some(what) = crate::settings::broad_root(self.sandbox.root()) {
      notes.push(format!("the folder is {what}"));
    }
    match &self.lock {
      Lock::Applied(r) if r.level == Level::Full => {}
      lock => notes.push(lock.describe()),
    }
    (!notes.is_empty()).then(|| format!("agent mode · {}", notes.join(" · ")))
  }

  /// One line such as `agent mode · root /src/app · auto-edit · Landlock
  /// fully enforced (ABI 7) · network: TCP only to ports 443, 53`.
  pub fn status(&self) -> String {
    let mode = self.mode();
    let mut parts = vec![
      "agent mode".to_string(),
      format!("root {}", self.sandbox.root().display()),
      if mode == Mode::Chat {
        "chat (no tools offered; Shift+Tab or /mode switches)".to_string()
      } else {
        mode.name().to_string()
      },
      self.lock.describe(),
    ];
    if let Lock::Applied(report) = &self.lock
      && report.level != Level::NotEnforced
    {
      parts.push(report.network.describe());
    }
    for (path, writable) in self.sandbox.extra() {
      parts.push(format!(
        "{} {}",
        if *writable {
          "also writes"
        } else {
          "also reads"
        },
        path.display()
      ));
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
    let extra = self.sandbox.extra();
    if !extra.is_empty() {
      let list = |w: bool| {
        extra
          .iter()
          .filter(|(_, writable)| *writable == w)
          .map(|(p, _)| format!("`{}`", p.display()))
          .collect::<Vec<_>>()
      };
      let (write, read) = (list(true), list(false));
      if !read.is_empty() {
        text.push_str(&format!(
          " You may also read these folders by their absolute path: {}.",
          read.join(", ")
        ));
      }
      if !write.is_empty() {
        text.push_str(&format!(
          " You may also read and change these folders by their absolute \
           path: {}.",
          write.join(", ")
        ));
      }
    }
    match self.mode() {
      Mode::Plan => text.push_str(
        " This session is in plan mode, which is read-only: you cannot \
         change any file, so describe changes and plans instead of claiming \
         to make them.",
      ),
      mode => {
        text.push_str(
          " Read a file before you change it. Prefer edit_file for small \
           changes and use write_file for new files or complete rewrites. \
           When the user asks for a change, make it with the tools instead \
           of only showing it; do not ask for permission in your answer \
           first: chook checks every call against the user's permission \
           settings and asks them itself where needed.",
        );
        text.push_str(match mode {
          Mode::Ask => " Every change is shown to the user for approval.",
          Mode::Yolo => " Changes are applied without asking the user.",
          _ => {
            " Changes inside the project folder are applied without asking \
             the user; they see each one."
          }
        });
        text.push_str(
          " When a change is declined or not allowed, do not repeat it \
           unless the user asks you to; take their reason into account. \
           Never claim that you changed a file unless a tool result \
           confirmed it.",
        );
      }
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
      self.sandbox.take_last_outcome();
      let result = self.run_call(call, &mut ran.stopped);
      if self.sandbox.take_last_outcome() == Some(audit::Outcome::Error) {
        ran.failed.push(call.id.clone());
      }
      self.sandbox.set_decision(None);
      if let Some(e) = self.sandbox.take_audit_error() {
        warn(&e);
      }
      ran.results.push((call.id.clone(), result));
    }
    ran
  }

  /// Where a file tool call leads; `None` when the call has no usable
  /// path (planning it then explains the problem).
  fn locate(
    &self,
    call: &ToolCall,
  ) -> Result<Option<Located>, tools::ToolError> {
    let args: Value = match serde_json::from_str(&call.arguments) {
      Ok(Value::Object(m)) => Value::Object(m),
      Ok(_) | Err(_) if call.arguments.trim().is_empty() => Value::Null,
      _ => return Ok(None),
    };
    let path = args.get("path").and_then(Value::as_str);
    let (path, write) = match call.name.as_str() {
      "list_files" | "search" => (path.unwrap_or("."), false),
      "read_file" => match path {
        Some(p) => (p, false),
        None => return Ok(None),
      },
      "write_file" | "edit_file" => match path {
        Some(p) => (p, true),
        None => return Ok(None),
      },
      _ => return Ok(None),
    };
    self.sandbox.locate(path, write).map(Some)
  }

  fn subject<'a>(located: Option<&'a Located>) -> Subject<'a> {
    match located {
      Some(l) => Subject::Path {
        rel: l.rel.as_deref(),
        abs: &l.abs,
      },
      None => Subject::None,
    }
  }

  /// Runs one call. Each call gets a task line on stderr: animated while
  /// it is planned or written, then `✓`, `✗` or `–` (not applied). No
  /// animation runs while a change is shown and the answer is awaited.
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
    let class = Class::of_tool(&call.name);
    let located = match class.map(|_| self.locate(call)).transpose() {
      Ok(l) => l.flatten(),
      Err(err) => {
        let text = err.to_string();
        let paths = requested_path(call).into_iter().collect();
        self.sandbox.record(
          &call.name,
          paths,
          audit::Outcome::Error,
          Some(&text),
        );
        task.finish(
          Outcome::Failed,
          Some(&describe(call, None)),
          Some(&first_line(&text)),
        );
        return text;
      }
    };
    let mut verdict =
      class.map(|c| self.decide(c, &Self::subject(located.as_ref())));
    if let Some(v) = &verdict {
      self.sandbox.set_decision(Some(audit_decision(v, None)));
    }
    let title = describe(call, located.as_ref().map(|l| &l.shown));
    if let (Some(class), Some(v)) = (class, &verdict)
      && v.policy == Policy::Deny
    {
      let text = self.refusal(&call.name, class, v);
      let paths = located.iter().map(|l| l.shown.clone()).collect();
      self.sandbox.record(
        &call.name,
        paths,
        audit::Outcome::Denied,
        Some(&text),
      );
      task.finish(Outcome::Failed, Some(&title), Some(&first_line(&text)));
      return text;
    }
    // A read that needs a yes is asked before it runs.
    if class == Some(Class::Read)
      && let Some(v) = &verdict
      && v.policy == Policy::Ask
    {
      drop(task);
      let pending = Pending {
        title: &title,
        summary: "",
        body: "",
        verb: "read?",
        class: Class::Read,
        located: located.as_ref(),
      };
      let answer = match self.approve(&pending) {
        Approval::Yes(key) => {
          self
            .sandbox
            .set_decision(Some(audit_decision(v, Some(key))));
          key
        }
        other => {
          return self.not_done(
            &call.name,
            located.as_ref(),
            v,
            other,
            stopped,
          );
        }
      };
      return self.plan_and_show(call, &tc, &title, Some(answer));
    }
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
    // The change resolved to another path than located (a race): decide
    // again on the path it will write, and keep the stricter verdict.
    if let (Some(class), Some(l), Some(first)) =
      (class, located.as_ref(), plan.paths().first())
      && *first != l.shown
      && let Ok(now) = self.sandbox.locate(first, true)
    {
      let again = self.decide(class, &Self::subject(Some(&now)));
      if verdict.as_ref().is_none_or(|v| again.policy > v.policy) {
        self
          .sandbox
          .set_decision(Some(audit_decision(&again, None)));
        verdict = Some(again);
      }
    }
    // Clears the line before the diff appears.
    drop(task);
    let summary = plan.summary();
    let diff = plan.diff().unwrap_or("").to_string();
    let path = plan.paths().first().cloned().unwrap_or_default();
    let v = verdict.unwrap_or(Verdict {
      policy: Policy::Ask,
      rule: None,
      source: "unknown tool".into(),
    });
    let change = Change {
      title: &title,
      summary: &summary,
      diff: &diff,
    };
    match v.policy {
      Policy::Deny => {
        let text = self.refusal(&call.name, class.unwrap_or(Class::Write), &v);
        declined(&format!("{path}: not applied, {}", first_line(&text)));
        return self.sandbox.deny(plan, Some(&text));
      }
      Policy::Allow => {
        let on_stderr = ui::stderr_layout().then(ui::columns);
        change.show(&mut std::io::stderr(), on_stderr, stderr_colors());
        return self.write(plan, &path, "");
      }
      Policy::Ask => {}
    }
    let pending = Pending {
      title: &title,
      summary: &summary,
      body: &diff,
      verb: "apply?",
      class: class.unwrap_or(Class::Write),
      located: located.as_ref(),
    };
    match self.approve(&pending) {
      Approval::Yes(key) => {
        self
          .sandbox
          .set_decision(Some(audit_decision(&v, Some(key))));
        let suffix = match key {
          "s" => " (allowed for this session)",
          "p" => " (allowed from now on)",
          _ => "",
        };
        self.write(plan, &path, suffix)
      }
      Approval::NoTerminal => {
        declined(&format!(
          "{path}: not applied, there is no terminal to ask on; rerun with \
           --yes or --mode auto-edit to apply changes without asking"
        ));
        self.sandbox.deny(plan, Some(NO_APPROVAL));
        format!(
          "Not applied: {NO_APPROVAL}. `{path}` was not changed. The user \
           has to run chook again in a mode that allows the change without \
           being asked."
        )
      }
      Approval::Declined(reason, key) => {
        self
          .sandbox
          .set_decision(Some(audit_decision(&v, Some(key))));
        declined(&format!("{path}: not applied, declined"));
        self.sandbox.deny(plan, reason.as_deref())
      }
      Approval::Quit => {
        self
          .sandbox
          .set_decision(Some(audit_decision(&v, Some("q"))));
        *stopped = true;
        declined(&format!("{path}: not applied, stopping this answer"));
        self
          .sandbox
          .deny(plan, Some("the user stopped this answer"))
      }
    }
  }

  /// Plans and runs a read the user approved.
  fn plan_and_show(
    &mut self,
    call: &ToolCall,
    tc: &tools::ToolCall,
    title: &str,
    answer: Option<&str>,
  ) -> String {
    let task = Task::step(&working_label(call));
    match self.sandbox.plan(tc) {
      Ok(plan) => {
        let result = self.sandbox.apply(plan);
        let mut summary = result_summary(&call.name, &result);
        if answer == Some("s") {
          summary = summary.map(|s| format!("{s} (allowed for this session)"));
        }
        task.finish(Outcome::Done, Some(title), summary.as_deref());
        result
      }
      Err(err) => {
        let text = err.to_string();
        task.finish(Outcome::Failed, Some(title), Some(&first_line(&text)));
        text
      }
    }
  }

  /// The result for a call that was asked about and not approved.
  fn not_done(
    &mut self,
    tool: &str,
    located: Option<&Located>,
    v: &Verdict,
    approval: Approval,
    stopped: &mut bool,
  ) -> String {
    let what = located.map(|l| l.shown.clone()).unwrap_or_default();
    let paths: Vec<String> = located.iter().map(|l| l.shown.clone()).collect();
    let (key, reason, text) = match approval {
      Approval::NoTerminal => {
        declined(&format!("{what}: not run, there is no terminal to ask on"));
        (
          None,
          Some(NO_APPROVAL.to_string()),
          format!("Not run: {NO_APPROVAL}."),
        )
      }
      Approval::Declined(reason, key) => {
        declined(&format!("{what}: not run, declined"));
        let mut text =
          format!("The user declined the {tool} call on `{what}`.");
        if let Some(r) =
          reason.as_deref().map(str::trim).filter(|r| !r.is_empty())
        {
          text.push_str(&format!(" Their reason: {r}"));
        }
        (Some(key), reason, text)
      }
      Approval::Quit => {
        *stopped = true;
        declined(&format!("{what}: not run, stopping this answer"));
        (
          Some("q"),
          Some("the user stopped this answer".to_string()),
          "Not run: the user stopped this answer.".to_string(),
        )
      }
      Approval::Yes(_) => unreachable!("approved calls run"),
    };
    self.sandbox.set_decision(Some(audit_decision(v, key)));
    self
      .sandbox
      .record(tool, paths, audit::Outcome::Denied, reason.as_deref());
    text
  }

  /// What the model is told about a call that is not allowed.
  fn refusal(&self, tool: &str, class: Class, v: &Verdict) -> String {
    match &v.rule {
      Some(rule) => format!(
        "Not allowed: the user's permission rule `{rule}` ({}) refuses this \
         {tool} call. Do not try to get around it; tell the user if the \
         task needs it.",
        v.source
      ),
      None => {
        let mode = self.mode();
        let why = match mode {
          Mode::Plan => "plan mode is read-only".to_string(),
          Mode::Chat => "chat mode has no file tools".to_string(),
          _ => format!("{mode} mode does not allow {class} calls"),
        };
        format!(
          "Not allowed: {why}, so the {tool} call was not run. Describe what \
           you would do instead; the user can switch the mode (Shift+Tab or \
           /mode)."
        )
      }
    }
  }

  /// Shows a pending call and asks about it: on the terminal device, or
  /// not at all without one. Helper lines are off the screen meanwhile.
  fn approve(&mut self, pending: &Pending) -> Approval {
    anim::background_hide();
    let approval = self.approve_inner(pending);
    anim::background_show();
    approval
  }

  fn approve_inner(&mut self, p: &Pending) -> Approval {
    let change = Change {
      title: p.title,
      summary: p.summary,
      diff: p.body,
    };
    let Some(mut tty) = Terminal::open() else {
      let on_stderr = ui::stderr_layout().then(ui::columns);
      change.show(&mut std::io::stderr(), on_stderr, stderr_colors());
      return Approval::NoTerminal;
    };
    let colors = colors_enabled();
    // The terminal device is a terminal, so it always gets the layout.
    change.show(&mut tty, Some(ui::columns()), colors);
    let indent = "   ";
    let target = match p.located {
      Some(l) if p.class.has_paths() => format!("{} of {}", p.class, l.shown),
      _ => format!("{} call", p.class),
    };
    if !self.legend_shown {
      self.legend_shown = true;
      let legend = format!(
        "y yes · s yes to every {target} this session · p yes, and always \
         (adds a rule to your config) · n no · d no, and tell the model why \
         · q stop this answer"
      );
      let legend = ui::paint(theme::current().dim, &legend, colors);
      let text = wrap::block(&legend, indent, indent, ui::columns(), colors);
      let _ = write!(tty, "{text}");
    }
    loop {
      let prompt = if colors {
        format!("{indent}{BOLD}{}{Reset} [y/s/p/n/d/q] ", p.verb)
      } else {
        format!("{indent}{} [y/s/p/n/d/q] ", p.verb)
      };
      let answer = match tty.read_line(&prompt) {
        Line::Text(text) => parse_answer(&text),
        Line::Interrupted | Line::Eof => return Approval::Quit,
      };
      match answer {
        Some(Answer::Yes) => return Approval::Yes("y"),
        Some(Answer::Session) => {
          let rule = self.rule_for(p, Source::Session, false);
          tty.say(&format!(
            "{indent}allowed for this session: {}",
            rule.describe()
          ));
          self.state().perms.add(rule);
          return Approval::Yes("s");
        }
        Some(Answer::Permanent) => {
          if self.permanent(&mut tty, p) {
            return Approval::Yes("p");
          }
        }
        Some(Answer::No(reason)) => {
          return Approval::Declined(
            reason.filter(|r| !r.trim().is_empty()),
            "n",
          );
        }
        Some(Answer::Reason(reason)) => {
          let reason = match reason {
            Some(r) => r,
            None => {
              match tty.read_line(&format!("{indent}tell the model why: ")) {
                Line::Text(r) => r,
                Line::Interrupted | Line::Eof => return Approval::Quit,
              }
            }
          };
          return Approval::Declined(
            Some(reason).filter(|r| !r.trim().is_empty()),
            "d",
          );
        }
        Some(Answer::Quit) => return Approval::Quit,
        None => tty.say(&format!("{indent}please answer y, s, p, n, d or q")),
      }
    }
  }

  /// The `allow` rule an `s` or `p` answer adds: this class on exactly
  /// this path (relative for the session, absolute for the user config,
  /// which applies to every project), or the whole class for helpers.
  fn rule_for(&self, p: &Pending, source: Source, permanent: bool) -> Rule {
    let glob = match p.located {
      Some(l) if p.class.has_paths() => Some(if permanent {
        permissions::absolute_glob(&l.abs, self.home.as_deref())
      } else {
        permissions::exact_glob(l.rel.as_deref(), &l.abs, self.home.as_deref())
      }),
      _ => None,
    };
    let text = match &glob {
      Some(g) => format!("{}:{g}", p.class),
      None => p.class.to_string(),
    };
    permissions::parse_rule(
      &text,
      Policy::Allow,
      source.clone(),
      self.home.as_deref(),
    )
    .unwrap_or_else(|_| {
      // A path no glob can express exactly: the session rule covers
      // nothing more than this class on this one call's file name.
      permissions::parse_rule(
        p.class.name(),
        Policy::Allow,
        source,
        self.home.as_deref(),
      )
      .expect("a bare class is a valid rule")
    })
  }

  /// `p`: shows the rule, asks to confirm, and writes it to the user
  /// config. True when the call may go ahead.
  fn permanent(&mut self, tty: &mut Terminal, p: &Pending) -> bool {
    let indent = "   ";
    let file = self
      .user_file
      .clone()
      .unwrap_or_else(|| PathBuf::from("the config file"));
    let rule = self.rule_for(
      p,
      Source::User {
        file: file.clone(),
        line: None,
      },
      true,
    );
    let question = format!(
      "{indent}add to {}: {} - ok? [y/N] ",
      file.display(),
      rule.as_toml()
    );
    match tty.read_line(&question) {
      Line::Text(t) if matches!(parse_answer(&t), Some(Answer::Yes)) => {}
      _ => return false,
    }
    match self.save_rule(&rule) {
      Ok((text, path, already)) => {
        tty.say(&format!(
          "{indent}{} {text} in {}",
          if already { "already had" } else { "added" },
          path.display()
        ));
        self.state().perms.add(rule);
        true
      }
      Err(e) => {
        tty.say(&format!("{indent}could not save the rule: {e:#}"));
        false
      }
    }
  }

  /// Writes a permanent rule to the user config: through the supervisor
  /// while the lock keeps chook out of the config folder.
  fn save_rule(&self, rule: &Rule) -> Result<(String, PathBuf, bool)> {
    if self.lock.active() {
      let sup = self.supervisor.as_ref().context(
        "the sandbox lock keeps chook out of its config folder and the \
         supervisor is not running",
      )?;
      return sup
        .lock()
        .map_err(|_| anyhow!("the supervisor is not available"))?
        .add_rule(rule);
    }
    let path = crate::config::config_path()
      .context("this system has no config folder")?;
    let added = crate::config::add_rule_at(&path, rule)?;
    Ok((rule.as_toml(), path, !added))
  }

  /// Ctrl+G while the lock is on: the supervisor starts the editor. The
  /// edited text, or why the input stays.
  pub fn run_editor(&self, text: &str) -> Result<Result<String, String>> {
    let verdict = self.decide(Class::Exec, &Subject::Name("editor"));
    if verdict.policy == Policy::Deny {
      return Ok(Err(format!(
        "starting the editor is not allowed: {}",
        verdict.why()
      )));
    }
    let sup = self
      .supervisor
      .as_ref()
      .context("the supervisor is not running, so the editor cannot start")?;
    sup
      .lock()
      .map_err(|_| anyhow!("the supervisor is not available"))?
      .run_editor(text)
  }

  /// The saver `/login` uses while the lock is on.
  pub fn login_saver(&self) -> Option<crate::login::Saver> {
    if !self.lock.active() {
      return None;
    }
    let sup = Arc::clone(self.supervisor.as_ref()?);
    Some(crate::login::Saver(Arc::new(move |req| {
      sup
        .lock()
        .map_err(|_| anyhow!("the supervisor is not available"))?
        .save_login(req)
    })))
  }

  /// `spawn_agent`, `agent_status`, `wait_agents`, `agent_diff` and
  /// `request_merge`.
  fn run_helper_call(&mut self, call: &ToolCall, stopped: &mut bool) -> String {
    if let Err(Unavailable(why)) = &self.helpers {
      skipped(&format!("{}: helpers are not available", call.name));
      return format!("Not run: helper agents are not available: {why}.");
    }
    let args: Value = serde_json::from_str(&call.arguments).unwrap_or_default();
    let name = args["name"].as_str().unwrap_or("").trim().to_string();
    if call.name == "request_merge" {
      let (result, stop) = self.merge_helper(&name, false);
      *stopped |= stop;
      return result;
    }
    if call.name == "spawn_agent" {
      let subject = if name.is_empty() {
        Subject::None
      } else {
        Subject::Name(&name)
      };
      let v = self.decide(Class::Spawn, &subject);
      self.sandbox.set_decision(Some(audit_decision(&v, None)));
      let paths = vec![name.clone()];
      match v.policy {
        Policy::Deny => {
          let text = self.refusal(&call.name, Class::Spawn, &v);
          skipped(&format!("spawn_agent: {}", first_line(&text)));
          self.sandbox.record(
            &call.name,
            paths,
            audit::Outcome::Denied,
            Some(&text),
          );
          return text;
        }
        Policy::Ask => {
          let task = args["task"].as_str().unwrap_or("").trim().to_string();
          let summary = "Start a helper agent with this task:".to_string();
          let pending = Pending {
            title: "spawn_agent",
            summary: &summary,
            body: &task,
            verb: "start it?",
            class: Class::Spawn,
            located: None,
          };
          match self.approve(&pending) {
            Approval::Yes(key) => {
              self
                .sandbox
                .set_decision(Some(audit_decision(&v, Some(key))));
            }
            other => {
              return self.not_done(&call.name, None, &v, other, stopped);
            }
          }
        }
        Policy::Allow => {}
      }
    }
    let h = self.helpers.as_ref().expect("checked above");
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
    if call.name == "spawn_agent" {
      let outcome = if line.is_ok() {
        audit::Outcome::Approved
      } else {
        audit::Outcome::Error
      };
      let started = result.split('`').nth(1).unwrap_or(&name).to_string();
      self
        .sandbox
        .record(&call.name, vec![started], outcome, None);
    }
    let task = task.unwrap_or_else(|| Task::start(&label));
    match line {
      Ok(text) => task.done(&text),
      Err(text) => task.fail(&text),
    }
    result
  }

  /// Shows a finished helper's changes and merges them into the project
  /// when allowed (`request_merge`) or when the user says yes (`/merge`,
  /// `by_user`, always asks). Returns the result for the model and
  /// whether the user chose to stop.
  pub fn merge_helper(&mut self, name: &str, by_user: bool) -> (String, bool) {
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
    let v = if by_user {
      Verdict {
        policy: Policy::Ask,
        rule: None,
        source: "/merge typed by the user".into(),
      }
    } else {
      self.decide(Class::Merge, &Subject::Name(name))
    };
    self.sandbox.set_decision(Some(audit_decision(&v, None)));
    if v.policy == Policy::Deny {
      let text = self.refusal("request_merge", Class::Merge, &v);
      skipped(&format!("{name}: not merged, {}", first_line(&text)));
      self.sandbox.record(
        "request_merge",
        vec![name.to_string()],
        audit::Outcome::Denied,
        Some(&text),
      );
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
    let approval = if v.policy == Policy::Allow {
      let change = Change {
        title: &title,
        summary: &summary,
        diff: &d.diff.patch,
      };
      let on_stderr = ui::stderr_layout().then(ui::columns);
      change.show(&mut std::io::stderr(), on_stderr, stderr_colors());
      Approval::Yes("y")
    } else {
      let pending = Pending {
        title: &title,
        summary: &summary,
        body: &d.diff.patch,
        verb: "merge?",
        class: Class::Merge,
        located: None,
      };
      self.approve(&pending)
    };
    let record = |sb: &Sandbox, outcome, detail: Option<&str>| {
      sb.record("request_merge", vec![name.to_string()], outcome, detail);
    };
    match approval {
      Approval::Yes(key) => {
        if v.policy == Policy::Ask {
          self
            .sandbox
            .set_decision(Some(audit_decision(&v, Some(key))));
        }
        let task = Task::step(&format!("merging {name}"));
        let h = self.helpers.as_ref().expect("checked above");
        match h.merge(name) {
          Ok((commit, branch, files)) => {
            record(&self.sandbox, audit::Outcome::Approved, None);
            let into = branch.unwrap_or_else(|| "the current commit".into());
            let short = commit.get(..10).unwrap_or(&commit);
            let line = format!(
              "merged {name} into {into} ({short}){}",
              if key == "s" {
                " (merges allowed for this session)"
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
            record(&self.sandbox, audit::Outcome::Error, Some(&text));
            task.finish(Outcome::Failed, None, Some(&first_line(&text)));
            (text, false)
          }
        }
      }
      Approval::NoTerminal => {
        record(&self.sandbox, audit::Outcome::Denied, Some(NO_APPROVAL));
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
      Approval::Declined(reason, key) => {
        self
          .sandbox
          .set_decision(Some(audit_decision(&v, Some(key))));
        record(&self.sandbox, audit::Outcome::Denied, reason.as_deref());
        declined(&format!("{name}: not merged, declined"));
        let mut text = format!(
          "The user declined merging `{name}`; the project was not changed."
        );
        if let Some(reason) = reason {
          text.push_str(&format!(" Their reason: {}", reason.trim()));
        }
        (text, false)
      }
      Approval::Quit => {
        record(&self.sandbox, audit::Outcome::Denied, Some("stopped"));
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

/// The audit form of a verdict, with the user's answer if they were
/// asked.
fn audit_decision(v: &Verdict, answer: Option<&str>) -> AuditDecision {
  AuditDecision {
    decision: v.policy.name().to_string(),
    rule: v.rule.clone(),
    source: v.source.clone(),
    answer: answer.map(str::to_string),
  }
}

/// The `path` argument of a call, as sent.
fn requested_path(call: &ToolCall) -> Option<String> {
  serde_json::from_str::<Value>(&call.arguments)
    .ok()?
    .get("path")?
    .as_str()
    .map(str::to_string)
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
    assert_eq!(parse_answer("s"), Some(Answer::Session));
    assert_eq!(parse_answer("Session"), Some(Answer::Session));
    assert_eq!(parse_answer("p"), Some(Answer::Permanent));
    assert_eq!(parse_answer("always"), Some(Answer::Permanent));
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
    assert_eq!(parse_answer("d"), Some(Answer::Reason(None)));
    assert_eq!(
      parse_answer("d wrong file"),
      Some(Answer::Reason(Some("wrong file".into())))
    );
  }

  #[test]
  fn unclear_answers_are_asked_again() {
    for line in ["", "   ", "maybe", "yep", "nope", "1", "?", "a", "all"] {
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
