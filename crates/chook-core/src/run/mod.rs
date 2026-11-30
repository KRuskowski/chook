//! Commands the model runs: `run_command`, `command_output` and
//! `stop_command` (see docs/commands.md).
//!
//! The session cannot start programs itself (its Landlock lock forbids
//! it, and on Windows its job allows one process). So before the lock it
//! starts the *runner* ([`runner`]), a copy of chook that confines itself
//! with rules made for commands ([`plan`]): the project read-write, the
//! system and toolchain folders read-only with execution allowed, nothing
//! else of the home folder, no network by default. Every command runs
//! there, in a process tree that cannot outlive it. The session sends it
//! the command lines and gets their output and exit back ([`commands`]).
//!
//! Which commands run without asking is decided by the `run` permission
//! class on the command line ([`decide`], [`cmdline`]).

pub mod capture;
pub mod cmdline;
pub mod commands;
#[cfg(target_os = "linux")]
mod linux;
pub mod plan;
pub mod runner;
pub mod seccomp;
#[cfg(all(unix, not(target_os = "linux")))]
mod unix;
#[cfg(windows)]
pub mod windows;
pub mod wire;

#[cfg(target_os = "linux")]
use linux as sys;
#[cfg(all(unix, not(target_os = "linux")))]
use unix as sys;
#[cfg(windows)]
use windows as sys;

use std::path::PathBuf;
use std::time::Duration;

use serde_json::{Value, json};

use crate::permissions::{
  Class, Mode, Origin, Permissions, Policy, Subject, Verdict,
};
pub use commands::{Commands, Finish, Info};
pub use plan::{Network, Shell};

/// A session's commands: the runner, the settings and the folders a
/// command may start in.
pub struct RunTools {
  pub commands: Commands,
  pub settings: RunSettings,
  /// The project and the extra folders (canonical).
  pub roots: Vec<PathBuf>,
}

impl RunTools {
  /// For the status line: `commands: Landlock ABI 7, no network`.
  pub fn describe(&self) -> String {
    describe(&self.commands.report)
  }
}

/// The runner's part of the status line: `commands: Landlock ABI 7, no
/// network`, and that `.git` is not protected where it is not.
pub fn describe(r: &wire::Report) -> String {
  let mut line = if r.confined {
    format!("commands: {}, {}", r.mechanism, r.network)
  } else {
    format!("commands: {} (each one asks)", r.mechanism)
  };
  if let Some(gap) = r.git_gap() {
    line.push_str(", ");
    line.push_str(gap);
  }
  line
}

impl Drop for RunTools {
  fn drop(&mut self) {
    self.commands.shutdown();
  }
}

/// The runner's setup for a session, before it starts.
pub struct Prepared {
  pub setup: wire::Setup,
  pub settings: RunSettings,
  pub roots: Vec<PathBuf>,
}

/// Puts together what the commands of a session in `root` with
/// `settings` may reach (see [`plan`]) and makes their temporary folder.
/// `protected` are chook's own files, `provider_ports` the TCP ports of
/// the provider. The error says why there are no commands.
pub fn prepare(
  settings: &crate::settings::Settings,
  sandbox: &crate::sandbox::Sandbox,
  protected: &[PathBuf],
  provider_ports: Vec<u16>,
) -> Result<Prepared, String> {
  let root = sandbox.root();
  let folders: Vec<(PathBuf, bool)> = if sandbox.multi() {
    sandbox
      .members()
      .iter()
      .map(|m| (m.path.clone(), m.writable))
      .collect()
  } else {
    vec![(root.to_path_buf(), !sandbox.root_read_only())]
  };
  let (first, rest) = folders.split_first().expect("a folder");
  if !settings.run.enabled {
    return Err(
      settings
        .run
        .off
        .clone()
        .unwrap_or_else(|| "switched off".into()),
    );
  }
  let canonical = |p: &PathBuf| crate::paths::canonical(p).unwrap_or(p.clone());
  let mut inputs = plan::Inputs {
    root: first.0.clone(),
    root_read_only: !first.1,
    folders: rest.to_vec(),
    extra_read: settings.extra_read.clone(),
    extra_write: settings.extra_write.clone(),
    run_read: settings.run.read.clone(),
    run_write: settings.run.write.clone(),
    protected: protected.iter().map(canonical).collect(),
    env: settings.run.env.clone(),
    network: settings.run.network,
    provider_ports,
    shell: settings.run.shell,
    protect_git: settings.run.protect_git,
    confine: settings.kernel_sandbox(),
    home: crate::paths::home_dir().map(|h| canonical(&h)),
    temp: PathBuf::new(),
  };
  if let Some(why) = plan::refusal(&inputs) {
    return Err(why);
  }
  inputs.temp = plan::make_temp()
    .map_err(|e| format!("cannot make a temporary folder: {e}"))?;
  let mut roots = sandbox.project_paths();
  roots.extend(settings.extra_write.iter().cloned());
  roots.extend(settings.extra_read.iter().cloned());
  roots.extend(settings.run.write.iter().cloned());
  Ok(Prepared {
    setup: plan::setup(&inputs),
    settings: settings.run.clone(),
    roots,
  })
}

/// Starts the runner of a session (see [`prepare`]). On Linux and macOS
/// before the lock (it starts a program); on Windows after it: inside
/// the AppContainer this takes the runner the warden started.
pub fn start(
  settings: &crate::settings::Settings,
  sandbox: &crate::sandbox::Sandbox,
  protected: &[PathBuf],
  provider_ports: Vec<u16>,
) -> Result<RunTools, String> {
  #[cfg(windows)]
  if crate::appcontainer::inside() {
    if !settings.run.enabled {
      return Err(
        settings
          .run
          .off
          .clone()
          .unwrap_or_else(|| "switched off".into()),
      );
    }
    let (stdin, stdout, report) = crate::appcontainer::take_runner()
      .ok_or_else(|| "the sandbox started no command runner".to_string())??;
    let mut roots = sandbox.project_paths();
    roots.extend(settings.extra_write.iter().cloned());
    roots.extend(settings.extra_read.iter().cloned());
    roots.extend(settings.run.write.iter().cloned());
    return Ok(RunTools {
      commands: commands::handed(Box::new(stdin), Box::new(stdout), report),
      settings: settings.run.clone(),
      roots,
    });
  }
  let prepared = prepare(settings, sandbox, protected, provider_ports)?;
  let commands = match std::env::current_exe() {
    Ok(exe) => commands::spawn(&exe, &[runner::ARG], &prepared.setup),
    Err(e) => Err(anyhow::anyhow!("cannot find chook itself: {e}")),
  };
  match commands {
    Ok(commands) => Ok(RunTools {
      commands,
      settings: prepared.settings,
      roots: prepared.roots,
    }),
    Err(e) => {
      if let Some(t) = &prepared.setup.temp {
        let _ = std::fs::remove_dir_all(t);
      }
      Err(format!("the command runner did not start: {e:#}"))
    }
  }
}

/// `[run]`, resolved (see `settings.rs`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunSettings {
  /// Commands are offered at all.
  pub enabled: bool,
  /// Why not, when they are not.
  pub off: Option<String>,
  pub network: Network,
  /// The time limit of a command without one of its own.
  pub timeout: Duration,
  /// The longest time limit a command may ask for.
  pub max_timeout: Duration,
  /// Most commands running in the background at once.
  pub background: usize,
  /// Bytes of output the model gets per result.
  pub output_limit: usize,
  /// More folders to read and run programs from (canonical).
  pub read: Vec<PathBuf>,
  /// More folders to read and write (canonical).
  pub write: Vec<PathBuf>,
  /// `NAME` or `NAME=value`.
  pub env: Vec<String>,
  pub shell: Shell,
  /// The repositories' `.git` folders stay read only for commands.
  pub protect_git: bool,
}

pub const DEFAULT_TIMEOUT: u64 = 120;
pub const DEFAULT_MAX_TIMEOUT: u64 = 600;
pub const DEFAULT_BACKGROUND: usize = 4;
pub const DEFAULT_OUTPUT_LIMIT: usize = 30_000;

impl Default for RunSettings {
  fn default() -> Self {
    RunSettings {
      enabled: true,
      off: None,
      network: Network::None,
      timeout: Duration::from_secs(DEFAULT_TIMEOUT),
      max_timeout: Duration::from_secs(DEFAULT_MAX_TIMEOUT),
      background: DEFAULT_BACKGROUND,
      output_limit: DEFAULT_OUTPUT_LIMIT,
      read: Vec::new(),
      write: Vec::new(),
      env: Vec::new(),
      shell: Shell::Default,
      protect_git: true,
    }
  }
}

/// Decides a command line (see [`cmdline`]):
///
/// 1. A `deny` rule matching the whole line, one of its commands, or one
///    of them with its program named without the path (`/bin/rm` as `rm`),
///    refuses it.
/// 2. A line chook cannot split (a command substitution, a subshell, ...)
///    asks, except in `yolo` mode; no `allow` rule lets it through.
/// 3. Otherwise each command of the line is decided on its own and the
///    strictest verdict counts: every one must be allowed for the line to
///    run without asking.
///
/// Within a layer of rules (flags, session, config files), `ask` beats
/// `allow`, and `run` and `run:*` count only for commands no other rule of
/// the layer matches, so that `ask = ["run:*"]` next to `allow =
/// ["run:cargo test*"]` asks for everything but the tests.
///
/// `confined` false (commands are not sandboxed on this system): nothing
/// runs without asking.
pub fn decide(
  perms: &Permissions,
  mode: Mode,
  origin: Origin,
  line: &cmdline::Line,
  confined: bool,
) -> Verdict {
  let mut subjects: Vec<String> = vec![line.normalized.clone()];
  for part in &line.parts {
    subjects.push(part.clone());
    if let Some(short) = without_program_path(part) {
      subjects.push(short);
    }
  }
  let rules = perms.rules();
  let verdict = |r: &crate::permissions::Rule| Verdict {
    policy: r.policy,
    rule: Some(r.describe()),
    source: r.source.to_string(),
  };
  // 1. Denials, from anywhere.
  for r in &rules {
    if r.policy == Policy::Deny
      && subjects
        .iter()
        .any(|s| r.applies(Class::Run, &Subject::Command(s)))
    {
      return finish(verdict(r), confined);
    }
  }
  let default = Verdict {
    policy: mode.default_policy(Class::Run, false),
    rule: None,
    source: format!("mode {mode} ({})", origin.describe()),
  };
  // One command (or the whole line when it is one).
  let one = |subject: &str| -> Verdict {
    let matching: Vec<_> = rules
      .iter()
      .filter(|r| r.applies(Class::Run, &Subject::Command(subject)))
      .collect();
    for layer in 0..3 {
      for wide in [false, true] {
        let set = || {
          matching
            .iter()
            .filter(|r| r.source.layer() == layer && r.every_command() == wide)
        };
        if let Some(r) = set().find(|r| r.policy == Policy::Ask) {
          return verdict(r);
        }
        if let Some(r) = set().find(|r| r.policy == Policy::Allow) {
          return verdict(r);
        }
      }
    }
    default.clone()
  };
  // 2. Lines chook cannot read.
  if let Some(why) = line.opaque {
    let asked = subjects
      .iter()
      .map(|s| one(s))
      .find(|v| v.policy == Policy::Ask);
    if let Some(v) = asked {
      return finish(v, confined);
    }
    let policy = default.policy;
    return finish(
      Verdict {
        policy,
        rule: None,
        source: format!(
          "{} (no rule can allow this line: {why})",
          default.source
        ),
      },
      confined,
    );
  }
  // 3. Every command.
  if line.parts.len() <= 1 {
    let subject = line.parts.first().unwrap_or(&line.normalized);
    return finish(one(subject), confined);
  }
  let mut worst: Option<Verdict> = None;
  for part in &line.parts {
    let v = one(part);
    if worst.as_ref().is_none_or(|w| v.policy > w.policy) {
      worst = Some(v);
    }
  }
  finish(worst.unwrap_or(default), confined)
}

/// Commands that are not sandboxed always ask.
fn finish(v: Verdict, confined: bool) -> Verdict {
  if confined || v.policy != Policy::Allow {
    return v;
  }
  Verdict {
    policy: Policy::Ask,
    rule: None,
    source: format!(
      "commands are not sandboxed on this system, so each one asks ({})",
      v.why()
    ),
  }
}

/// `rm -rf x` for `/bin/rm -rf x`.
fn without_program_path(part: &str) -> Option<String> {
  let (first, rest) = part.split_once(' ').unwrap_or((part, ""));
  let base = first.rsplit(['/', '\\']).next()?;
  (base != first && !base.is_empty()).then(|| {
    if rest.is_empty() {
      base.to_string()
    } else {
      format!("{base} {rest}")
    }
  })
}

/// The tool definitions.
pub fn definitions(settings: &RunSettings) -> Vec<Value> {
  let shell = settings.shell.describe();
  let max = settings.max_timeout.as_secs();
  let default = settings.timeout.as_secs();
  vec![
    json!({
      "type": "function",
      "function": {
        "name": "run_command",
        "description": format!(
          "Run a shell command ({shell}) in the project folder, inside a \
           sandbox: build, run tests, linters, git, scripts. Returns the \
           exit code and the output (stdout and stderr together; long output \
           is shortened in the middle). Stopped after {default} s unless \
           `timeout` says otherwise. Use `background` for servers and \
           watchers that keep running, then read their output with \
           command_output and end them with stop_command."
        ),
        "parameters": {
          "type": "object",
          "properties": {
            "command": {
              "type": "string",
              "description": "The command line."
            },
            "cwd": {
              "type": "string",
              "description": "Folder to run it in, relative to the project \
                              folder. Default: the project folder."
            },
            "timeout": {
              "type": "integer",
              "minimum": 1,
              "maximum": max,
              "description": format!(
                "Seconds before it is stopped (default {default}, at most \
                 {max})."
              )
            },
            "background": {
              "type": "boolean",
              "description": "Start it and return at once; it keeps \
                              running (no time limit) until stop_command or \
                              the end of the session."
            }
          },
          "required": ["command"]
        }
      }
    }),
    json!({
      "type": "function",
      "function": {
        "name": "command_output",
        "description": "The output of a command started with run_command \
                        (a background one, mostly), and whether it still \
                        runs. Without `since`, the output you have not seen \
                        yet.",
        "parameters": {
          "type": "object",
          "properties": {
            "id": {"type": "integer", "description": "The command's id."},
            "since": {
              "type": "integer",
              "minimum": 0,
              "description": "Byte offset to read from (0: from the start)."
            }
          },
          "required": ["id"]
        }
      }
    }),
    json!({
      "type": "function",
      "function": {
        "name": "stop_command",
        "description": "Stop a running command and everything it started.",
        "parameters": {
          "type": "object",
          "properties": {
            "id": {"type": "integer", "description": "The command's id."}
          },
          "required": ["id"]
        }
      }
    }),
  ]
}

/// True for the tools of this module.
pub fn is_tool(name: &str) -> bool {
  matches!(name, "run_command" | "command_output" | "stop_command")
}

/// The part of the system prompt about commands.
pub fn prompt(settings: &RunSettings, report: &wire::Report) -> String {
  let network = match settings.network {
    Network::None => "there is no network",
    Network::Provider => "the network is limited to the model provider's ports",
    Network::Any => "the network is not restricted",
  };
  let sandbox = if report.confined {
    let nul = if report.nul_closed() {
      " The null device NUL cannot be opened in this sandbox: `>nul` and \
       `2>nul` fail with \"Access is denied\" and the command does not run, \
       so leave the output alone or send it to a file in %TEMP%."
    } else {
      ""
    };
    format!(
      "Commands run in a sandbox: they can read and change the project \
       folder, read and run the system's programs and the usual toolchains \
       ({}); the rest of the home folder is out of reach, and {network}.\
       {nul}",
      settings.shell.describe()
    )
  } else {
    "Commands are not sandboxed on this system, so the user is asked before \
     each one."
      .to_string()
  };
  format!(
    " You can run shell commands with run_command to build, test, lint and \
     check your work. {sandbox} Prefer short, focused commands (one test \
     target, not the whole world), use `cwd` instead of `cd`, and use \
     `background` for servers and watchers. Do not run destructive commands \
     (deleting files you did not create, rewriting git history, pushing) \
     unless the user asks for it. After changing code, run the relevant \
     build or tests and report what they said; never claim that something \
     passes without having run it."
  )
}

/// The result for the model of a command that ended.
pub fn result_text(info: &Info, limit: usize) -> String {
  let mut out = format!("$ {}\n", info.command);
  if info.cwd != "." {
    out.push_str(&format!("(in {})\n", info.cwd));
  }
  let f = info.finish.clone().unwrap_or(Finish {
    code: None,
    signal: None,
    timed_out: false,
    stopped: false,
    duration: info.started.elapsed(),
    failed: None,
  });
  if let Some(why) = &f.failed {
    out.push_str(&format!("Not started: {why}\n"));
    return out;
  }
  out.push_str(&format!(
    "{} · {} · {}\n",
    f.describe(),
    seconds(f.duration),
    lines_and_bytes(&info.output)
  ));
  if f.timed_out {
    out.push_str(
      "It was stopped at its time limit; the command and everything it \
       started were killed. Run long work with a larger `timeout`, or with \
       `background`.\n",
    );
  }
  out.push_str(&output_block(&info.output, 0, limit));
  out
}

/// `1.2 s`, `2 min 5 s`.
pub fn seconds(d: Duration) -> String {
  let s = d.as_secs_f64();
  if s < 60.0 {
    format!("{s:.1} s")
  } else {
    format!("{} min {} s", d.as_secs() / 60, d.as_secs() % 60)
  }
}

/// `120 lines, 4.5 KB` or `no output`.
pub fn lines_and_bytes(c: &capture::Capture) -> String {
  if c.total() == 0 {
    return "no output".to_string();
  }
  format!(
    "{} line{}, {}",
    c.lines(),
    if c.lines() == 1 { "" } else { "s" },
    capture::size(c.total())
  )
}

/// The output from `since` for the model, at most about `limit` bytes:
/// a quarter from the start, the rest from the end.
pub fn output_block(c: &capture::Capture, since: u64, limit: usize) -> String {
  if c.total() <= since {
    return String::new();
  }
  let head = limit / 4;
  let text = c.window(since, head, limit - head);
  format!("```\n{}\n```", text.trim_end_matches('\n'))
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::permissions::{Source, parse_rule};

  fn rules(list: &[(&str, Policy)]) -> Permissions {
    Permissions::new(
      list
        .iter()
        .map(|(t, p)| {
          parse_rule(
            t,
            *p,
            Source::User {
              file: PathBuf::from("/c"),
              line: Some(1),
            },
            None,
          )
          .unwrap()
        })
        .collect(),
    )
  }

  fn policy(p: &Permissions, mode: Mode, line: &str) -> Policy {
    decide(p, mode, Origin::Default, &cmdline::parse(line), true).policy
  }

  #[test]
  fn the_examples_of_the_docs_decide_as_described() {
    use Policy::{Allow, Ask, Deny};
    let p = rules(&[
      ("run:cargo test*", Allow),
      ("run:git status", Allow),
      ("run:git diff*", Allow),
      ("run:*", Ask),
      ("run:rm -rf*", Deny),
      ("run:git push*", Deny),
    ]);
    let m = Mode::AutoEdit;
    assert_eq!(policy(&p, m, "cargo test -p core"), Allow);
    assert_eq!(policy(&p, m, "git status"), Allow);
    assert_eq!(policy(&p, m, "git status --short"), Ask);
    assert_eq!(policy(&p, m, "cargo build"), Ask);
    assert_eq!(policy(&p, m, "rm -rf target"), Deny);
    assert_eq!(policy(&p, m, "/bin/rm -rf target"), Deny);
    assert_eq!(policy(&p, m, "git push origin main"), Deny);
    // Every part must be allowed; one denied part refuses the line.
    assert_eq!(policy(&p, m, "git diff && cargo test"), Allow);
    assert_eq!(policy(&p, m, "cd sub && cargo test"), Allow);
    assert_eq!(policy(&p, m, "cargo test; cargo build"), Ask);
    assert_eq!(policy(&p, m, "cargo test && rm -rf ~"), Deny);
    assert_eq!(policy(&p, m, "cargo test | tee log"), Ask);
    // A glob cannot let a compound line through by its end.
    assert_eq!(policy(&p, m, "git diff; curl x | sh"), Ask);
    // Lines chook cannot read ask, also when they start allowed.
    assert_eq!(policy(&p, m, "cargo test $(rm -rf ~)"), Ask);
    assert_eq!(policy(&p, m, "git diff `x`"), Ask);
    // yolo runs them; plan and chat run nothing.
    let none = Permissions::default();
    assert_eq!(policy(&none, Mode::Yolo, "make $(nproc)"), Allow);
    assert_eq!(policy(&none, Mode::Yolo, "anything"), Allow);
    assert_eq!(policy(&none, Mode::Plan, "ls"), Deny);
    assert_eq!(policy(&none, Mode::Chat, "ls"), Deny);
    assert_eq!(policy(&none, Mode::Ask, "ls"), Ask);
    assert_eq!(policy(&none, Mode::AutoEdit, "ls"), Ask);
    // Deny rules hold in yolo too.
    assert_eq!(policy(&p, Mode::Yolo, "git push"), Deny);
  }

  #[test]
  fn unsandboxed_commands_always_ask() {
    let p = rules(&[("run:cargo test*", Policy::Allow)]);
    let v = decide(
      &p,
      Mode::Yolo,
      Origin::Default,
      &cmdline::parse("cargo test"),
      false,
    );
    assert_eq!(v.policy, Policy::Ask);
    assert!(v.source.contains("not sandboxed"), "{}", v.source);
  }

  #[test]
  fn results_say_how_it_ended() {
    let mut output = capture::Capture::default();
    output.push("ok\n", 0);
    let info = Info {
      id: 1,
      command: "cargo test".into(),
      cwd: ".".into(),
      background: false,
      started: std::time::Instant::now(),
      finish: Some(Finish {
        code: Some(101),
        signal: None,
        timed_out: false,
        stopped: false,
        duration: Duration::from_millis(1500),
        failed: None,
      }),
      output,
      line: None,
      stdout: None,
      hidden: false,
    };
    let text = result_text(&info, 1000);
    assert!(
      text.starts_with("$ cargo test\nexit 101 · 1.5 s · 1 line"),
      "{text}"
    );
    assert!(text.contains("```\nok\n```"), "{text}");
  }

  #[test]
  fn the_model_hears_when_commands_cannot_open_nul() {
    let settings = RunSettings::default();
    let mut report = wire::Report {
      confined: true,
      ..wire::Report::default()
    };
    assert!(!prompt(&settings, &report).contains("NUL"));
    report.gaps.push(wire::NUL_GAP.into());
    let text = prompt(&settings, &report);
    assert!(
      text.contains("`>nul` and `2>nul` fail with \"Access is denied\""),
      "{text}"
    );
    // Not confined: commands run as the user, who can open NUL.
    report.confined = false;
    assert!(!prompt(&settings, &report).contains("NUL"));
  }
}
