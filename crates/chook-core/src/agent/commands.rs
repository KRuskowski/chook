//! The command tools of a session: `run_command`, `command_output` and
//! `stop_command` (see [`crate::run`] and docs/commands.md).

use std::sync::Arc;
use std::time::{Duration, Instant};

use chook_protocol::Outcome;
use serde_json::Value;

use super::{
  Agent, Approval, NO_APPROVAL, Pending, audit_decision, first_line,
};
use crate::audit::{self, CommandRecord};
use crate::client::ToolCall;
use crate::events::Task;
use crate::permissions::{Class, Mode, Policy, Verdict};
use crate::run::{self, RunTools, cmdline};

/// Longest command line taken.
const COMMAND_MAX: usize = 16 * 1024;
/// How long a background command is watched before its call returns,
/// to catch a quick failure.
const BACKGROUND_LOOK: Duration = Duration::from_secs(1);

impl Agent {
  /// The command tools, when commands can run in this session.
  pub fn run_tools(&self) -> Option<&Arc<RunTools>> {
    self.run.as_ref().ok()
  }

  /// Decides a command line in the current mode (`plan` and `chat` run
  /// nothing, whatever the rules say).
  pub fn decide_run(&self, line: &cmdline::Line) -> Verdict {
    let confined = self.run_tools().is_some_and(|r| r.commands.report.confined);
    let s = self.state();
    if matches!(s.mode, Mode::Plan | Mode::Chat) {
      return Verdict {
        policy: Policy::Deny,
        rule: None,
        source: format!("mode {} ({})", s.mode, s.origin.describe()),
      };
    }
    run::decide(&s.perms, s.mode, s.origin, line, confined)
  }

  /// Whether to offer the command tools now.
  pub(super) fn run_offered(&self) -> bool {
    let Some(r) = self.run_tools() else {
      return false;
    };
    if !r.settings.enabled {
      return false;
    }
    let s = self.state();
    !matches!(s.mode, Mode::Plan | Mode::Chat)
      && s.perms.offered(s.mode, s.origin, Class::Run)
  }

  pub(super) fn run_command_call(
    &mut self,
    call: &ToolCall,
    stopped: &mut bool,
  ) -> String {
    let args: Value = serde_json::from_str(&call.arguments).unwrap_or_default();
    match call.name.as_str() {
      "command_output" => return self.command_output(&args),
      "stop_command" => return self.stop_command(&args),
      _ => {}
    }
    let command = args["command"].as_str().unwrap_or("").trim().to_string();
    let label = format!("running `{}`", super::clip(&command, 70));
    let task = Task::start(&self.events, &call.name, &label);
    let record = |cwd: &str| CommandRecord {
      command: command.chars().take(COMMAND_MAX).collect(),
      cwd: cwd.to_string(),
      ..CommandRecord::default()
    };
    let fail = |me: &Self, task: Task, text: String, cwd: &str| {
      me.sandbox.record_command(
        &call.name,
        audit::Outcome::Error,
        0,
        Some(&text),
        record(cwd),
      );
      task.finish(
        Outcome::Failed,
        Some(&format!("run `{}`", super::clip(&command, 70))),
        Some(&first_line(&text)),
      );
      text
    };
    let tools = match &self.run {
      Ok(t) => Arc::clone(t),
      Err(why) => {
        return fail(
          self,
          task,
          format!("Commands cannot run here: {why}"),
          "",
        );
      }
    };
    if command.is_empty() {
      return fail(self, task, "No command was given.".into(), "");
    }
    if command.len() > COMMAND_MAX || command.contains('\0') {
      return fail(
        self,
        task,
        format!(
          "The command is longer than {COMMAND_MAX} bytes or contains a NUL \
           byte; write a script file and run that."
        ),
        "",
      );
    }
    let (cwd, shown) = match self.command_cwd(&tools, args["cwd"].as_str()) {
      Ok(c) => c,
      Err(e) => {
        let cwd = args["cwd"].as_str().unwrap_or(".").to_string();
        return fail(self, task, format!("Not run: {e}"), &cwd);
      }
    };
    let background = args["background"].as_bool() == Some(true);
    let timeout = if background {
      None
    } else {
      let max = tools.settings.max_timeout;
      Some(
        args["timeout"]
          .as_u64()
          .map(|s| Duration::from_secs(s.max(1)).min(max))
          .unwrap_or(tools.settings.timeout),
      )
    };
    let line = cmdline::parse(&command);
    let verdict = self.decide_run(&line);
    self
      .sandbox
      .set_decision(Some(audit_decision(&verdict, None)));
    let title = format!("run `{}`", super::clip(&command, 70));
    match verdict.policy {
      Policy::Deny => {
        let text = self.refusal(&call.name, Class::Run, &verdict);
        self.sandbox.record_command(
          &call.name,
          audit::Outcome::Denied,
          0,
          Some(&text),
          record(&shown),
        );
        task.finish(Outcome::Failed, Some(&title), Some(&first_line(&text)));
        text
      }
      Policy::Ask => {
        drop(task);
        let exact = cmdline::exact_glob(&line);
        let prefix =
          cmdline::prefix_glob(&line).unwrap_or_else(|| exact.clone());
        let mut summary = format!("Run in {shown}");
        if background {
          summary.push_str(", in the background");
        }
        if let Some(why) = line.opaque {
          summary.push_str(&format!(" (no rule can cover it: {why})"));
        }
        if !tools.commands.report.confined {
          summary.push_str(" · NOT sandboxed on this system");
        }
        let pending = Pending {
          title: &title,
          summary: &summary,
          body: &command,
          verb: "run?",
          class: Class::Run,
          located: None,
          glob: Some(&exact),
          permanent_glob: Some(&prefix),
        };
        match self.approve(&pending) {
          Approval::Yes(key) => {
            self
              .sandbox
              .set_decision(Some(audit_decision(&verdict, Some(key))));
          }
          other => {
            let (key, text) = match other {
              Approval::NoTerminal => (
                None,
                format!(
                  "Not run: {NO_APPROVAL}. The user has to allow this \
                   command (an allow rule for `run`, or yolo mode)."
                ),
              ),
              Approval::Declined(reason, key) => {
                let mut text = format!("The user declined to run `{command}`.");
                if let Some(r) =
                  reason.as_deref().map(str::trim).filter(|r| !r.is_empty())
                {
                  text.push_str(&format!(" Their reason: {r}"));
                }
                (Some(key), text)
              }
              Approval::Quit => {
                *stopped = true;
                (Some("q"), "Not run: the user stopped this answer.".into())
              }
              Approval::Yes(_) => unreachable!("handled above"),
            };
            self.declined(&format!("`{}`: not run", super::clip(&command, 60)));
            self
              .sandbox
              .set_decision(Some(audit_decision(&verdict, key)));
            self.sandbox.record_command(
              &call.name,
              audit::Outcome::Denied,
              0,
              Some(&text),
              record(&shown),
            );
            return text;
          }
        }
        let task = Task::step(&self.events, &call.name, &label);
        self.execute(
          &tools, task, &command, &cwd, &shown, timeout, background, stopped,
        )
      }
      Policy::Allow => self.execute(
        &tools, task, &command, &cwd, &shown, timeout, background, stopped,
      ),
    }
  }

  /// The folder a command starts in, and how the model sees it: `cwd`
  /// as a path of the project (with several folders, starting with a
  /// folder's name), or the project's first folder.
  fn command_cwd(
    &self,
    tools: &RunTools,
    cwd: Option<&str>,
  ) -> Result<(std::path::PathBuf, String), String> {
    let given = cwd.map(str::trim).filter(|c| !c.is_empty() && *c != ".");
    let Some(given) = given else {
      return Ok(match self.sandbox.members().first() {
        Some(m) => (m.path.clone(), m.name.clone()),
        None => (self.sandbox.root().to_path_buf(), ".".to_string()),
      });
    };
    let located = self
      .sandbox
      .locate(given, false)
      .map_err(|e| e.to_string())?;
    if !located.abs.is_dir() {
      return Err(format!("`{given}` is not a folder."));
    }
    if !tools.roots.iter().any(|r| located.abs.starts_with(r)) {
      return Err(format!(
        "`{given}` is outside the project; commands run only in the \
         project's folders (and the extra folders of the settings)."
      ));
    }
    let shown = if located.shown.is_empty() {
      ".".to_string()
    } else {
      located.shown
    };
    Ok((located.abs, shown))
  }

  /// Runs an allowed command and waits for it (a background one for
  /// [`BACKGROUND_LOOK`]).
  #[allow(clippy::too_many_arguments)]
  fn execute(
    &mut self,
    tools: &RunTools,
    task: Task,
    command: &str,
    cwd: &std::path::Path,
    shown: &str,
    timeout: Option<Duration>,
    background: bool,
    stopped: &mut bool,
  ) -> String {
    let title = format!("ran `{}`", super::clip(command, 70));
    let mut record = CommandRecord {
      command: command.to_string(),
      cwd: shown.to_string(),
      ..CommandRecord::default()
    };
    if background
      && tools.commands.running_background() >= tools.settings.background
    {
      let text = format!(
        "Not run: {} commands already run in the background, the most \
         allowed. Stop one with stop_command first.",
        tools.settings.background
      );
      self.sandbox.record_command(
        "run_command",
        audit::Outcome::Error,
        0,
        Some(&text),
        record,
      );
      task.finish(Outcome::Failed, Some(&title), Some(&first_line(&text)));
      return text;
    }
    let id = match tools.commands.start(
      command,
      cwd,
      shown,
      timeout,
      background,
      Some(task.id().to_string()),
    ) {
      Ok(id) => id,
      Err(e) => {
        let text = format!("Not run: {e:#}.");
        self.sandbox.record_command(
          "run_command",
          audit::Outcome::Error,
          0,
          Some(&text),
          record,
        );
        task.finish(Outcome::Failed, Some(&title), Some(&first_line(&text)));
        return text;
      }
    };
    record.id = Some(id);
    let limit = if background {
      Some(BACKGROUND_LOOK)
    } else {
      None
    };
    let interrupted = self.wait_command(&tools.commands, id, limit);
    if interrupted {
      let _ = tools.commands.stop(id);
      tools.commands.wait(id, Some(Duration::from_secs(4)));
      *stopped = true;
    }
    let Some(info) = tools.commands.info(id) else {
      task.finish(Outcome::Failed, Some(&title), Some("lost"));
      return "The command's record was lost.".into();
    };
    let output_limit = tools.settings.output_limit;
    if background && info.finish.is_none() {
      let text = tools
        .commands
        .output_since(id, Some(0), output_limit / 4, output_limit * 3 / 4)
        .map(|(t, _, _)| t)
        .unwrap_or_default();
      record.ended = Some("background".into());
      self.sandbox.record_command(
        "run_command",
        audit::Outcome::Approved,
        info.output.total(),
        None,
        record,
      );
      task.finish(
        Outcome::Done,
        Some(&format!(
          "started `{}` in the background",
          super::clip(command, 60)
        )),
        Some(&format!(
          "command {id} · /commands lists it, /stop {id} ends it"
        )),
      );
      let mut out = format!(
        "Started in the background as command {id} (`{command}`, in \
         {shown}). It runs until stop_command or the end of the session; \
         command_output with id {id} shows what it prints."
      );
      if !text.trim().is_empty() {
        out.push_str(&format!(
          "\nOutput so far:\n```\n{}\n```",
          text.trim_end_matches('\n')
        ));
      }
      return out;
    }
    // Mark everything as read: the result carries it.
    let _ = tools
      .commands
      .output_since(id, Some(info.output.total()), 0, 0);
    let mut text = run::result_text(&info, output_limit);
    if interrupted {
      text.push_str(
        "\nThe user stopped this command and the answer; \
         wait for their next message.",
      );
    }
    let finish = info.finish.clone();
    record.exit = finish.as_ref().and_then(|f| f.code);
    record.ended = finish.as_ref().map(|f| f.describe());
    record.duration_ms = finish.as_ref().map(|f| f.duration.as_millis() as u64);
    let failed = finish.as_ref().and_then(|f| f.failed.clone());
    self.sandbox.record_command(
      "run_command",
      if failed.is_some() {
        audit::Outcome::Error
      } else {
        audit::Outcome::Approved
      },
      info.output.total(),
      failed.as_deref(),
      record,
    );
    let detail = match &finish {
      Some(f) if f.failed.is_some() => f.describe(),
      Some(f) => format!(
        "{} · {} · {}",
        f.describe(),
        run::seconds(f.duration),
        run::lines_and_bytes(&info.output)
      ),
      None => "still running".into(),
    };
    let outcome = match &finish {
      Some(f) if f.success() => Outcome::Done,
      Some(f) if f.stopped && interrupted => Outcome::Skipped,
      _ => Outcome::Failed,
    };
    task.finish(outcome, Some(&title), Some(&detail));
    text
  }

  /// Waits for command `id` (at most `limit`); true when the user
  /// interrupted the wait.
  fn wait_command(
    &self,
    commands: &run::Commands,
    id: u64,
    limit: Option<Duration>,
  ) -> bool {
    let deadline = limit.map(|l| Instant::now() + l);
    let Some(interrupt) = self.interrupt.clone() else {
      commands.wait(id, limit);
      return false;
    };
    let done = || commands.info(id).is_none_or(|i| i.finish.is_some());
    match tokio::runtime::Handle::try_current() {
      Ok(handle) => handle.block_on(async {
        let watch = async {
          loop {
            if done() || deadline.is_some_and(|d| Instant::now() >= d) {
              break;
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
          }
        };
        tokio::select! {
          _ = watch => false,
          _ = interrupt.wait() => true,
        }
      }),
      Err(_) => {
        commands.wait(id, limit);
        false
      }
    }
  }

  fn command_output(&mut self, args: &Value) -> String {
    let Some(tools) = self.run_tools().cloned() else {
      return "There are no commands in this session.".into();
    };
    let Some(id) = args["id"].as_u64() else {
      return "Give the `id` of a command started with run_command.".into();
    };
    let task = Task::start(&self.events, "command_output", "reading output");
    let limit = tools.settings.output_limit;
    match tools.commands.output_since(
      id,
      args["since"].as_u64(),
      limit / 4,
      limit * 3 / 4,
    ) {
      Ok((text, end, info)) => {
        let state = match &info.finish {
          None => {
            format!("running for {}", run::seconds(info.started.elapsed()))
          }
          Some(f) => {
            format!("{} after {}", f.describe(), run::seconds(f.duration))
          }
        };
        task.finish(
          Outcome::Done,
          Some(&format!("output of command {id}")),
          Some(&state),
        );
        let body = if text.trim().is_empty() {
          "(no new output)".to_string()
        } else {
          format!("```\n{}\n```", text.trim_end_matches('\n'))
        };
        format!(
          "Command {id} (`{}`): {state}; {} in all. Output up to byte {end} \
           (pass since={end} next time for what follows):\n{body}",
          info.command,
          run::lines_and_bytes(&info.output)
        )
      }
      Err(e) => {
        task.finish(
          Outcome::Failed,
          Some(&format!("output of command {id}")),
          Some(&e.to_string()),
        );
        format!("{e:#}")
      }
    }
  }

  fn stop_command(&mut self, args: &Value) -> String {
    let Some(tools) = self.run_tools().cloned() else {
      return "There are no commands in this session.".into();
    };
    let Some(id) = args["id"].as_u64() else {
      return "Give the `id` of a command started with run_command.".into();
    };
    let task = Task::start(
      &self.events,
      "stop_command",
      &format!("stopping command {id}"),
    );
    let title = format!("stop command {id}");
    if let Err(e) = tools.commands.stop(id) {
      task.finish(Outcome::Failed, Some(&title), Some(&e.to_string()));
      return format!("{e:#}");
    }
    tools.commands.wait(id, Some(Duration::from_secs(4)));
    let info = tools.commands.info(id);
    let state = info
      .as_ref()
      .and_then(|i| i.finish.as_ref())
      .map(|f| f.describe())
      .unwrap_or_else(|| "still stopping".into());
    if let Some(i) = &info {
      self.sandbox.record_command(
        "stop_command",
        audit::Outcome::Approved,
        0,
        None,
        CommandRecord {
          command: i.command.clone(),
          cwd: i.cwd.clone(),
          id: Some(id),
          ended: Some(state.clone()),
          ..CommandRecord::default()
        },
      );
    }
    task.finish(Outcome::Done, Some(&title), Some(&state));
    format!("Command {id}: {state}.")
  }
}
