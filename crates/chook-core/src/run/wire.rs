//! What the engine and the runner say to each other: one JSON object per
//! line, over the runner's stdin and stdout. The first line is the
//! [`Setup`], answered with [`Message::Ready`] or [`Message::Error`]; then
//! [`Request`]s go one way and [`Message`]s the other, in any order (output
//! and exits come whenever they happen).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// How the runner confines its commands, decided by the unlocked chook
/// before its own lock (see `run::plan`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Setup {
  /// The shell and its arguments before the command (`/bin/sh -c`).
  pub shell: Vec<String>,
  /// The whole environment of every command.
  pub env: Vec<(String, String)>,
  /// Folders a command may start in (and below).
  pub cwd_roots: Vec<PathBuf>,
  /// Read, write and run programs: the project, the temporary folder.
  pub read_write: Vec<PathBuf>,
  /// Read and run programs: the system's and the toolchains' folders.
  pub exec: Vec<PathBuf>,
  /// Read only.
  pub read_only: Vec<PathBuf>,
  /// Device files: read and write.
  pub devices: Vec<PathBuf>,
  /// Files that may be written though their folder is read only (the
  /// lock files of package caches).
  #[serde(default)]
  pub write_files: Vec<PathBuf>,
  /// Folders inside `read_write` that stay read only (the repositories'
  /// `.git`), where the system can do that (Linux, a mount namespace).
  #[serde(default)]
  pub read_only_inside: Vec<PathBuf>,
  pub network: NetSetup,
  /// Confine the commands with the kernel (false: `--no-lockdown`).
  pub confine: bool,
  /// Bytes of a command's output sent to the engine in full; beyond, only
  /// the last part, now and then.
  pub forward_max: u64,
  /// The session's temporary folder, removed when the runner ends.
  #[serde(default)]
  pub temp: Option<PathBuf>,
  /// No user namespaces even where the system allows them (Linux): the
  /// fallback without them, for its tests.
  #[serde(default)]
  pub no_user_namespaces: bool,
}

/// The network of the commands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NetSetup {
  /// No sockets for the network at all (TCP and UDP).
  #[default]
  None,
  /// TCP connections only to these ports.
  Ports(Vec<u16>),
  /// Not restricted.
  Any,
}

/// What the runner reports about its confinement.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Report {
  /// The kernel confines the commands to the folders of the setup.
  pub confined: bool,
  /// e.g. `Landlock ABI 7` or `AppContainer chook.run.1234.ab12cd34`, or
  /// why there is none.
  pub mechanism: String,
  /// e.g. `no network`, `network: TCP only to ports 443, 53`.
  pub network: String,
  /// How a command's processes are held together: `pid namespace`,
  /// `process group`, `job object`.
  pub tree: String,
  /// What does not hold on this system, in a few words each.
  #[serde(default)]
  pub gaps: Vec<String>,
}

/// How the gap starts that the repositories' `.git` are not read only.
pub const GIT_GAP: &str = ".git is not protected";

/// The gap that commands cannot open the null device: Windows lets no
/// AppContainer open `NUL` unless an administrator opened it to them, so
/// `>nul` fails there with "Access is denied".
pub const NUL_GAP: &str = "commands cannot open NUL";

impl Report {
  /// The gap that commands can change `.git`, which the startup line
  /// shows.
  pub fn git_gap(&self) -> Option<&str> {
    self
      .gaps
      .iter()
      .find(|g| g.starts_with(GIT_GAP))
      .map(String::as_str)
  }

  /// Whether commands cannot open the null device (see [`NUL_GAP`]).
  pub fn nul_closed(&self) -> bool {
    self.gaps.iter().any(|g| g.starts_with(NUL_GAP))
  }
}

/// From the engine.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
  /// Starts `command` in `cwd`; killed after `timeout_ms` (none: never).
  Start {
    id: u64,
    command: String,
    cwd: PathBuf,
    #[serde(default)]
    timeout_ms: Option<u64>,
    /// What the command reads on stdin (else nothing); at most
    /// [`MAX_INPUT`] bytes. For hooks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    input: Option<String>,
    /// Keep stdout apart: [`Message::Output`] carries only stderr, and
    /// the first [`MAX_STDOUT`] bytes of stdout come with
    /// [`Message::Exited`]. For hooks, which answer on stdout.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    split: bool,
  },
  /// Ends the command and everything it started.
  Stop { id: u64 },
  /// Ends every command and the runner.
  Shutdown,
}

/// From the runner.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Message {
  Ready {
    report: Report,
  },
  Error {
    message: String,
  },
  /// The command `id` runs (its process id in the runner's view).
  Started {
    id: u64,
    pid: u32,
  },
  /// It could not be started.
  Failed {
    id: u64,
    message: String,
  },
  /// More output; `skipped` bytes before it were not sent.
  Output {
    id: u64,
    data: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    skipped: u64,
  },
  /// The command and all it started have ended.
  Exited {
    id: u64,
    /// The exit code (`None` when a signal ended it).
    code: Option<i32>,
    /// The signal that ended it (Unix).
    #[serde(default)]
    signal: Option<i32>,
    /// Killed at its time limit.
    #[serde(default)]
    timed_out: bool,
    /// Ended by a stop request.
    #[serde(default)]
    stopped: bool,
    duration_ms: u64,
    /// Its stdout, for a command started with `split` (at most
    /// [`MAX_STDOUT`] bytes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stdout: Option<String>,
  },
  Bye,
}

/// The most input a command may get on stdin.
pub const MAX_INPUT: usize = 256 * 1024;
/// The most of a split command's stdout that is kept.
pub const MAX_STDOUT: usize = 64 * 1024;

fn is_zero(n: &u64) -> bool {
  *n == 0
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn lines_round_trip() {
    let r = Request::Start {
      id: 3,
      command: "cargo test".into(),
      cwd: PathBuf::from("/p"),
      timeout_ms: Some(120_000),
      input: None,
      split: false,
    };
    let text = serde_json::to_string(&r).unwrap();
    assert!(text.starts_with(r#"{"op":"start","id":3"#), "{text}");
    assert_eq!(serde_json::from_str::<Request>(&text).unwrap(), r);
    let m = Message::Output {
      id: 3,
      data: "x".into(),
      skipped: 0,
    };
    let text = serde_json::to_string(&m).unwrap();
    assert_eq!(text, r#"{"type":"output","id":3,"data":"x"}"#);
    assert!(
      serde_json::from_str::<Request>(
        r#"{"op":"start","id":1,"command":"x","cwd":"/","evil":1}"#
      )
      .is_err()
    );
  }
}
