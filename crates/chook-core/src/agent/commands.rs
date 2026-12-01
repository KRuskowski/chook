//! The command tools of a session: `run_command`, `command_output` and
//! `stop_command` (see [`crate::run`] and docs/commands.md).

use std::sync::Arc;
use std::time::{Duration, Instant};

use chook_protocol::{ApprovalRequest, Decision, NoticeKind, Outcome};
use serde_json::Value;

use super::{
  Agent, Approval, NO_APPROVAL, Pending, audit_decision, first_line,
};
use crate::audit::{self, CommandRecord};
use crate::client::ToolCall;
use crate::events::Task;
use crate::permissions::{Class, Mode, Policy, Verdict};
use crate::run::wire::NetSetup;
use crate::run::{self, RunTools, cmdline};

/// A command to run, as the call gave it.
#[derive(Clone, Copy)]
struct Run<'a> {
  command: &'a str,
  line: &'a cmdline::Line,
  cwd: &'a std::path::Path,
  shown: &'a str,
  timeout: Option<Duration>,
  background: bool,
}

/// The user's answer when a command failed without the network.
enum NetAnswer {
  /// Run it again with more network.
  Yes,
  /// Not again; why, for the model.
  No(String),
  Quit,
}

/// What the question about a command says when it runs without the
/// sandbox.
pub const UNCONFINED_ASKS: &str =
  "runs without the sandbox: chook asks for every such command";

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

  /// Whether the model's commands run without the sandbox, so that each
  /// one asks whatever the mode and the rules.
  pub fn unconfined_commands(&self) -> bool {
    self
      .run_tools()
      .is_some_and(|r| r.settings.enabled && !r.commands.report.confined)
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
        let unconfined = !tools.commands.report.confined;
        if unconfined {
          summary.push_str(&format!(" · {UNCONFINED_ASKS}"));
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
          more: Vec::new(),
          unconfined,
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
        let run = Run {
          command: &command,
          line: &line,
          cwd: &cwd,
          shown: &shown,
          timeout,
          background,
        };
        self.execute_online(&tools, task, &run, stopped)
      }
      Policy::Allow => {
        let run = Run {
          command: &command,
          line: &line,
          cwd: &cwd,
          shown: &shown,
          timeout,
          background,
        };
        self.execute_online(&tools, task, &run, stopped)
      }
    }
  }

  /// Runs an allowed command with the network it gets (its own when
  /// `network_commands` or the session's grants list it); when it fails
  /// without the network it needed, asks the user whether to run it
  /// again with the network (see [`Agent::ask_network`]): with HTTPS
  /// first, and when that fails too, with every port.
  fn execute_online(
    &mut self,
    tools: &RunTools,
    task: Task,
    run: &Run,
    stopped: &mut bool,
  ) -> String {
    let network = tools.network_for(run.line);
    let mut used = tools.wanted(run.line);
    let (mut text, mut id) = self.execute(tools, task, run, network, stopped);
    let mut before = String::new();
    loop {
      if *stopped || run.background {
        return format!("{before}{text}");
      }
      let Some(info) = id.and_then(|id| tools.commands.info(id)) else {
        return format!("{before}{text}");
      };
      let failed = info.finish.as_ref().is_some_and(|f| {
        f.failed.is_none() && !f.stopped && !f.timed_out && f.code != Some(0)
      });
      if !failed || used == NetSetup::Any {
        return format!("{before}{text}");
      }
      let output = info.output.text();
      let Some(sign) = run::network_failure(&output) else {
        return format!("{before}{text}");
      };
      let ssh = run::ssh_failure(&output);
      let mut wider = tools.wider_than(&used);
      // yolo answers the question itself: yes, as far as a project's
      // `.chook/config.toml` lets commands have the network. A helper
      // runs in yolo for its tools whatever the user's mode, so it asks,
      // and the parent answers by the user's mode (see the engine).
      let auto = self.mode() == Mode::Yolo && !crate::helpers::is_helper();
      let mut held = None;
      if auto {
        wider.retain(|n| match retry_allowed(tools, n) {
          Ok(()) => true,
          Err(why) => {
            held.get_or_insert(why);
            false
          }
        });
      }
      let Some(next) = wider.first().cloned().filter(|_| !ssh) else {
        let hint = if ssh {
          "Commands cannot use SSH (no SSH agent, no keys, port 22 only \
           when the user allows every port): use the https:// URL of the \
           repository instead."
            .to_string()
        } else if let Some(why) = held {
          format!(
            "It looks like this command needed the network ({sign}); it \
             had {}, and no more: {why}. The user can run it themselves.",
            used.describe()
          )
        } else {
          format!(
            "It looks like this command needed the network ({sign}); it \
             had {}. The user can change `[run] network` (or list it in \
             `[run] network_commands`) or run it themselves.",
            used.describe()
          )
        };
        return format!("{before}{text}\n{hint}");
      };
      if auto {
        let shown = super::clip(run.command, 60);
        self.events.notice(
          NoticeKind::Approval,
          format!(
            "`{shown}` failed for want of the network ({}); ran it again \
             with {} without asking (yolo mode)",
            first_line(&sign),
            next.describe()
          ),
        );
        let label = format!("running `{shown}` again");
        let task = Task::start(&self.events, "run_command", &label);
        before.push_str(&format!(
          "The run with {} failed for want of the network ({sign}). In \
           yolo mode chook ran it again with {} without asking.\n",
          used.describe(),
          next.describe()
        ));
        (text, id) =
          self.execute(tools, task, run, Some(next.clone()), stopped);
        used = next;
        continue;
      }
      match self.ask_network(tools, run, &sign, &used, &next) {
        NetAnswer::Yes => {
          let label =
            format!("running `{}` again", super::clip(run.command, 60));
          let task = Task::start(&self.events, "run_command", &label);
          before.push_str(&format!(
            "The run with {} failed for want of the network ({sign}). The \
             user allowed {} for it, and it ran again.\n",
            used.describe(),
            next.describe()
          ));
          (text, id) =
            self.execute(tools, task, run, Some(next.clone()), stopped);
          used = next;
        }
        NetAnswer::No(why) => return format!("{before}{text}\n{why}"),
        NetAnswer::Quit => {
          *stopped = true;
          return format!("{before}{text}\nThe user stopped this answer.");
        }
      }
    }
  }

  /// Asks whether to run a command that failed for want of the network
  /// again with `next` (HTTPS, or every port): once (`y`), for this
  /// session (`s`, the command's rule), or always (`p`, the rule in
  /// `[run] network_commands` of the user's config, which gives HTTPS).
  /// Nobody to ask (a script without a terminal) keeps it as it was.
  fn ask_network(
    &mut self,
    tools: &RunTools,
    run: &Run,
    sign: &str,
    used: &NetSetup,
    next: &NetSetup,
  ) -> NetAnswer {
    let mut have = tools.live().listed().to_vec();
    if let Ok(g) = tools.grants.lock() {
      have.extend(
        g.iter()
          .filter(|(_, n)| next.within(n))
          .map(|(glob, _)| glob.clone()),
      );
    }
    if *next == NetSetup::Any {
      // The listed commands have HTTPS only.
      have.clear();
    }
    let mut globs = run::network_globs_for(run.line, &have);
    if globs.is_empty() {
      globs = vec![cmdline::exact_glob(run.line)];
    }
    let https = tools.https.as_ref() == Some(next);
    let what = if https {
      "the internet (HTTPS and DNS)".to_string()
    } else {
      "every port (SSH, local servers too)".to_string()
    };
    // `p` writes `network_commands`, which give HTTPS.
    let mut answers = vec![Decision::Yes, Decision::Session];
    if https {
      answers.push(Decision::Permanent);
    }
    answers.extend([Decision::No, Decision::Quit]);
    let listed = globs
      .iter()
      .map(|g| format!("\"{g}\""))
      .collect::<Vec<_>>()
      .join(", ");
    let file = self.user_file.clone().unwrap_or_else(|| {
      crate::config::config_path()
        .unwrap_or_else(|| std::path::PathBuf::from("the config file"))
    });
    let request = ApprovalRequest {
      id: 0,
      title: format!("network for `{}`", super::clip(run.command, 70)),
      summary: format!(
        "This command needs {what}: it failed with {} ({sign}). Run it \
         again with {}?",
        used.describe(),
        next.describe()
      ),
      diff: run.command.to_string(),
      verb: NETWORK_RETRY_VERB.to_string(),
      class: Class::Run.name().to_string(),
      target: format!("network for {}", globs.join(", ")),
      answers,
      session_rule: Some(format!(
        "{} for {} in this session",
        next.describe(),
        globs.join(", ")
      )),
      permanent_rule: https
        .then(|| format!("[run]\nnetwork_commands = [..., {listed}]")),
      permanent_file: https.then(|| file.display().to_string()),
      choices: Vec::new(),
      unconfined: false,
    };
    let answer = (self.approver)(request);
    match answer.decision {
      Decision::Yes => NetAnswer::Yes,
      Decision::Session | Decision::Permanent => {
        if let Ok(mut g) = tools.grants.lock() {
          for glob in &globs {
            g.push((glob.clone(), next.clone()));
          }
        }
        self.events.notice(
          NoticeKind::Approval,
          format!(
            "{} for {} in this session",
            next.describe(),
            globs.join(", ")
          ),
        );
        if answer.decision == Decision::Permanent {
          for glob in &globs {
            match self.save_network_command(glob) {
              Ok((text, path, already)) => self.events.notice(
                NoticeKind::Approval,
                format!(
                  "{} {text} in {}",
                  if already { "already had" } else { "added" },
                  path.display()
                ),
              ),
              Err(e) => self.events.notice(
                NoticeKind::Approval,
                format!("could not save it in the config: {e:#}"),
              ),
            }
          }
        }
        NetAnswer::Yes
      }
      Decision::No | Decision::Decline => {
        let mut why = "The user did not allow the network for it.".to_string();
        if let Some(r) = answer.reason.as_deref().map(str::trim)
          && !r.is_empty()
        {
          why.push_str(&format!(" Their reason: {r}"));
        }
        NetAnswer::No(why)
      }
      Decision::Quit => NetAnswer::Quit,
      Decision::Unavailable => NetAnswer::No(format!(
        "It looks like it needed the network ({sign}); it had {}, and \
         nobody could be asked ({NO_APPROVAL}). Commands listed in `[run] \
         network_commands` get HTTPS.",
        used.describe()
      )),
    }
  }

  /// Saves `glob` in `[run] network_commands`: through the supervisor
  /// while the lock keeps the session from the config file.
  fn save_network_command(
    &self,
    glob: &str,
  ) -> anyhow::Result<(String, std::path::PathBuf, bool)> {
    use anyhow::Context;
    if self.lock.active() {
      let sup = self.supervisor.as_ref().context(
        "the sandbox lock keeps chook out of its config folder and the \
         supervisor is not running",
      )?;
      return sup
        .lock()
        .map_err(|_| anyhow::anyhow!("the supervisor is not available"))?
        .add_network_command(glob);
    }
    let path = crate::config::config_path()
      .context("this system has no config folder")?;
    let added = crate::config::add_network_command_at(&path, glob)?;
    Ok((format!("network_commands += \"{glob}\""), path, !added))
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

  /// Runs an allowed command with `network` (none: the default) and
  /// waits for it (a background one for [`BACKGROUND_LOOK`]). The result
  /// for the model, and the command's id once it started.
  fn execute(
    &mut self,
    tools: &RunTools,
    task: Task,
    run: &Run,
    network: Option<NetSetup>,
    stopped: &mut bool,
  ) -> (String, Option<u64>) {
    let Run {
      command,
      cwd,
      shown,
      timeout,
      background,
      ..
    } = *run;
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
      return (text, None);
    }
    let id = match tools.commands.start_with(
      command,
      cwd,
      shown,
      run::commands::StartOptions {
        timeout,
        background,
        line: Some(task.id().to_string()),
        network,
        ..Default::default()
      },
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
        return (text, None);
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
      return ("The command's record was lost.".into(), Some(id));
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
      return (out, Some(id));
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
    (text, Some(id))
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
    let interrupt = Arc::clone(&self.interrupt);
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

/// The verb of the question whether to run a command again with the
/// network (see [`Agent::ask_network`]); the engine knows a helper's
/// question by it.
pub const NETWORK_RETRY_VERB: &str = "run again with the network?";

/// The network a question whether to run a command again asks for: with
/// HTTPS it offers `p` (which writes `network_commands`), with every port
/// it does not. `None` for any other question.
pub fn network_retry_level(request: &ApprovalRequest) -> Option<run::Network> {
  if request.verb != NETWORK_RETRY_VERB {
    return None;
  }
  Some(if request.answers.contains(&Decision::Permanent) {
    run::Network::Provider
  } else {
    run::Network::Any
  })
}

/// Whether a command may be run again with `next` without asking: not
/// beyond what a project's `.chook/config.toml` lets commands have.
fn retry_allowed(tools: &RunTools, next: &NetSetup) -> Result<(), String> {
  let level = if tools.https.as_ref() == Some(next) {
    run::Network::Provider
  } else {
    run::Network::Any
  };
  tools.settings.network_allowed(level)
}

#[cfg(test)]
mod tests {
  use super::*;

  fn question(verb: &str, answers: Vec<Decision>) -> ApprovalRequest {
    ApprovalRequest {
      id: 1,
      title: "network for `git clone x`".into(),
      summary: String::new(),
      diff: "git clone x".into(),
      verb: verb.into(),
      class: "run".into(),
      target: String::new(),
      answers,
      session_rule: None,
      permanent_rule: None,
      permanent_file: None,
      choices: Vec::new(),
      unconfined: false,
    }
  }

  #[test]
  fn the_network_question_is_known_with_its_level() {
    use Decision::{No, Permanent, Quit, Session, Yes};
    let https = question(NETWORK_RETRY_VERB, vec![Yes, Session, Permanent, No]);
    assert_eq!(network_retry_level(&https), Some(run::Network::Provider));
    let all = question(NETWORK_RETRY_VERB, vec![Yes, Session, No, Quit]);
    assert_eq!(network_retry_level(&all), Some(run::Network::Any));
    let other = question("run?", vec![Yes, Session, Permanent, No]);
    assert_eq!(network_retry_level(&other), None);
  }
}
