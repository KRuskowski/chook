//! The runner: `chook __runner`, the process that starts the model's
//! commands. It is started before the session locks itself (which forbids
//! starting programs), confines itself at once with the rules of its
//! [`Setup`] (on Linux: Landlock with execution allowed in the project, the
//! toolchains and the system folders, and nothing of the home folder
//! beyond that; a seccomp filter; on Windows the warden starts it inside
//! an AppContainer of its own), and from then on only starts, watches and
//! ends commands, each in a process tree of its own that cannot outlive
//! it (a pid namespace, a process group or a job object).
//!
//! It takes requests on stdin and reports on stdout (see [`super::wire`]).
//! When stdin closes (the session ended, or died) it kills every command
//! and everything they started, and exits.

use std::collections::HashMap;
use std::io::{BufRead, Read, Write};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::sys;
use super::wire::{MAX_INPUT, MAX_STDOUT, Message, NetSetup, Request, Setup};

/// The hidden first argument that turns chook into the runner.
pub const ARG: &str = "__runner";
/// How long a stopped command gets to end before it is killed.
const GRACE: Duration = Duration::from_secs(2);
/// How long the output of an ended command may still come.
const DRAIN: Duration = Duration::from_secs(2);
/// How often the watchdog looks at the time limits.
const TICK: Duration = Duration::from_millis(50);
/// What is kept of output beyond `forward_max`, sent now and then.
const RING: usize = 64 * 1024;

type Out = Arc<Mutex<std::io::Stdout>>;

fn send(out: &Out, msg: &Message) {
  if let Ok(text) = serde_json::to_string(msg) {
    let mut out = out.lock().unwrap_or_else(|e| e.into_inner());
    let _ = writeln!(out, "{text}");
    let _ = out.flush();
  }
}

/// One command of the runner.
struct Cmd {
  proc: sys::Proc,
  started: Instant,
  deadline: Option<Instant>,
  /// A stop was asked for at this time; killed after [`GRACE`].
  stopping: Option<Instant>,
  timed_out: bool,
  stopped: bool,
  /// The exit, once the process ended: code, signal, when.
  exit: Option<(Option<i32>, Option<i32>, Instant)>,
  /// All output was read.
  drained: bool,
  /// `Exited` was sent.
  reported: bool,
  /// For a command with its stdout apart: what it printed there, once
  /// all of it was read (`None` while it is read).
  stdout: Option<Option<String>>,
}

struct Runner {
  out: Out,
  setup: Setup,
  confined: sys::Confined,
  /// The most network one command may get.
  max_network: NetSetup,
  /// The repositories' `.git` folders that had no `commondir` when the
  /// runner started (see [`Runner::guard_git`]).
  git_watch: Vec<std::path::PathBuf>,
  cmds: Mutex<HashMap<u64, Cmd>>,
}

/// The runner's `main`. `chook __runner` calls it first thing, while the
/// process has a single thread.
pub fn main() -> ExitCode {
  let out: Out = Arc::new(Mutex::new(std::io::stdout()));
  let stdin = std::io::stdin();
  let mut input = stdin.lock();
  let mut line = String::new();
  if input.read_line(&mut line).unwrap_or(0) == 0 {
    return ExitCode::FAILURE;
  }
  let setup: Setup = match serde_json::from_str(&line) {
    Ok(s) => s,
    Err(e) => {
      send(
        &out,
        &Message::Error {
          message: format!("bad setup line: {e}"),
        },
      );
      return ExitCode::FAILURE;
    }
  };
  // Confinement first: everything after it, threads included, is held.
  let (confined, report) = match sys::confine(&setup) {
    Ok(c) => c,
    Err(e) => {
      send(
        &out,
        &Message::Error {
          message: format!("{e:#}"),
        },
      );
      return ExitCode::FAILURE;
    }
  };
  let max_network = report
    .max_network
    .clone()
    .unwrap_or_else(|| setup.network.clone());
  let git_watch = if report.git_gap().is_none() {
    setup
      .git_dirs
      .iter()
      .filter(|g| !g.join("commondir").exists())
      .cloned()
      .collect()
  } else {
    Vec::new()
  };
  send(&out, &Message::Ready { report });
  let runner = Arc::new(Runner {
    out,
    setup,
    confined,
    max_network,
    git_watch,
    cmds: Mutex::new(HashMap::new()),
  });
  {
    let r = Arc::clone(&runner);
    std::thread::spawn(move || r.watchdog());
  }
  loop {
    line.clear();
    match input.read_line(&mut line) {
      Ok(0) | Err(_) => break,
      Ok(_) => {}
    }
    if line.trim().is_empty() {
      continue;
    }
    match serde_json::from_str::<Request>(&line) {
      Ok(Request::Start {
        id,
        command,
        cwd,
        timeout_ms,
        input,
        split,
        network,
      }) => runner.start(id, &command, &cwd, timeout_ms, input, split, network),
      Ok(Request::Stop { id }) => runner.stop(id),
      Ok(Request::Shutdown) => break,
      Err(e) => send(
        &runner.out,
        &Message::Error {
          message: format!("unknown request: {e}"),
        },
      ),
    }
  }
  runner.shutdown();
  if let Some(temp) = &runner.setup.temp {
    let _ = std::fs::remove_dir_all(temp);
  }
  send(&runner.out, &Message::Bye);
  ExitCode::SUCCESS
}

impl Runner {
  /// Starts a command. Runs on the main thread, which lives as long as the
  /// runner: on Linux the commands die with the thread that started them.
  #[allow(clippy::too_many_arguments)]
  fn start(
    self: &Arc<Self>,
    id: u64,
    command: &str,
    cwd: &std::path::Path,
    timeout_ms: Option<u64>,
    input: Option<String>,
    split: bool,
    network: Option<NetSetup>,
  ) {
    let failed = |message: String| {
      send(&self.out, &Message::Failed { id, message });
    };
    if input.as_ref().is_some_and(|i| i.len() > MAX_INPUT) {
      return failed(format!(
        "the input is longer than {} KB",
        MAX_INPUT / 1024
      ));
    }
    if !self
      .setup
      .cwd_roots
      .iter()
      .any(|root| cwd.starts_with(root))
    {
      return failed(format!(
        "{} is outside the folders commands may run in",
        cwd.display()
      ));
    }
    // Held while the command starts, so that a sweep for another command
    // that ends meanwhile sees this one as running.
    let mut cmds = self.cmds.lock().expect("commands");
    if cmds.contains_key(&id) {
      drop(cmds);
      return failed(format!("command {id} exists already"));
    }
    // Its network, and the environment that goes with it.
    let net = network.unwrap_or_else(|| self.setup.network.clone());
    if !net.within(&self.max_network) {
      drop(cmds);
      return failed(format!(
        "this system cannot give one command more network than the others \
         ({} asked, {} at most)",
        net.describe(),
        self.max_network.describe()
      ));
    }
    let own;
    let setup = if net == self.setup.network {
      &self.setup
    } else {
      own = Setup {
        env: self.setup.env_for(&net),
        network: net,
        ..self.setup.clone()
      };
      &own
    };
    let spawned = self.confined.spawn(
      setup,
      command,
      cwd,
      input.as_deref().map(str::as_bytes),
      split,
    );
    let (proc, output, stdout) = match spawned {
      Ok(p) => p,
      Err(e) => {
        drop(cmds);
        return failed(format!("{e:#}"));
      }
    };
    let pid = proc.pid();
    let handle = proc.clone();
    let now = Instant::now();
    cmds.insert(
      id,
      Cmd {
        proc,
        started: now,
        deadline: timeout_ms.map(|ms| now + Duration::from_millis(ms)),
        stopping: None,
        timed_out: false,
        stopped: false,
        exit: None,
        drained: false,
        reported: false,
        stdout: if split { Some(None) } else { None },
      },
    );
    drop(cmds);
    send(&self.out, &Message::Started { id, pid });
    {
      let r = Arc::clone(self);
      std::thread::spawn(move || r.forward(id, output));
    }
    if let Some(file) = stdout {
      let r = Arc::clone(self);
      std::thread::spawn(move || r.collect_stdout(id, file));
    }
    let r = Arc::clone(self);
    self.confined.watch(
      &handle,
      Box::new(move |code, signal| r.exited(id, code, signal)),
    );
  }

  /// Sends what the command prints: everything up to `forward_max`
  /// bytes, then only the last [`RING`] bytes now and then.
  fn forward(&self, id: u64, mut output: std::fs::File) {
    let mut buf = vec![0u8; 64 * 1024];
    // Bytes of an incomplete UTF-8 character at the end of a read.
    let mut carry: Vec<u8> = Vec::new();
    let mut sent: u64 = 0;
    let mut ring: Vec<u8> = Vec::new();
    let mut skipped: u64 = 0;
    let mut last_flush = Instant::now();
    loop {
      let n = match output.read(&mut buf) {
        Ok(0) => break,
        Ok(n) => n,
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
        Err(_) => break,
      };
      if sent < self.setup.forward_max {
        carry.extend_from_slice(&buf[..n]);
        let text = take_utf8(&mut carry);
        sent += text.len() as u64;
        if !text.is_empty() {
          send(
            &self.out,
            &Message::Output {
              id,
              data: text,
              skipped: 0,
            },
          );
        }
        continue;
      }
      skipped += n as u64;
      ring.extend_from_slice(&buf[..n]);
      if ring.len() > RING {
        ring.drain(..ring.len() - RING);
      }
      if last_flush.elapsed() > Duration::from_secs(1) {
        self.flush_ring(id, &mut ring, &mut skipped);
        last_flush = Instant::now();
      }
    }
    if !carry.is_empty() {
      ring.splice(0..0, carry);
    }
    if !ring.is_empty() {
      self.flush_ring(id, &mut ring, &mut skipped);
    }
    self.drained(id);
  }

  /// Reads a split command's stdout to its end, keeping the first
  /// [`MAX_STDOUT`] bytes for its `Exited`.
  fn collect_stdout(&self, id: u64, mut file: std::fs::File) {
    let mut kept = Vec::new();
    let mut buf = vec![0u8; 16 * 1024];
    loop {
      match file.read(&mut buf) {
        Ok(0) => break,
        Ok(n) => {
          let room = MAX_STDOUT.saturating_sub(kept.len());
          kept.extend_from_slice(&buf[..n.min(room)]);
        }
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
        Err(_) => break,
      }
    }
    let text = String::from_utf8_lossy(&kept).into_owned();
    let mut cmds = self.cmds.lock().expect("commands");
    if let Some(c) = cmds.get_mut(&id) {
      c.stdout = Some(Some(text));
    }
    self.report(&mut cmds, id);
  }

  /// Sends the ring's text, the bytes before it as skipped.
  fn flush_ring(&self, id: u64, ring: &mut Vec<u8>, skipped: &mut u64) {
    let len = ring.len() as u64;
    let text = String::from_utf8_lossy(ring).into_owned();
    send(
      &self.out,
      &Message::Output {
        id,
        data: text,
        skipped: skipped.saturating_sub(len),
      },
    );
    ring.clear();
    *skipped = 0;
  }

  fn drained(&self, id: u64) {
    let mut cmds = self.cmds.lock().expect("commands");
    if let Some(c) = cmds.get_mut(&id) {
      c.drained = true;
    }
    self.report(&mut cmds, id);
  }

  fn exited(&self, id: u64, code: Option<i32>, signal: Option<i32>) {
    let mut cmds = self.cmds.lock().expect("commands");
    let live: Vec<u32> = cmds
      .iter()
      .filter(|(i, c)| **i != id && c.exit.is_none())
      .map(|(_, c)| c.proc.pid())
      .collect();
    if let Some(c) = cmds.get_mut(&id) {
      c.exit = Some((code, signal, Instant::now()));
      // Whatever of it is left goes now.
      c.proc.kill();
    }
    self.confined.sweep(&live);
    for note in self.guard_git() {
      self.note(id, &note);
    }
    self.report(&mut cmds, id);
  }

  /// Takes out a `commondir` a command created in a repository's `.git`:
  /// git would take the repository's settings (and hooks) from the folder
  /// it names, which a command can fill. Returns what was done, for the
  /// command's output.
  fn guard_git(&self) -> Vec<String> {
    let mut notes = Vec::new();
    for git in &self.git_watch {
      let planted = git.join("commondir");
      if std::fs::symlink_metadata(&planted).is_err() {
        continue;
      }
      let done = match std::fs::remove_file(&planted) {
        Ok(()) => "removed it".to_string(),
        Err(e) => format!("could not remove it ({e}); delete it yourself"),
      };
      notes.push(format!(
        "[chook: a command created {}, which would make git read its \
         settings and hooks from elsewhere; chook {done}]",
        planted.display()
      ));
    }
    notes
  }

  /// Adds `text` as a line of command `id`'s output.
  fn note(&self, id: u64, text: &str) {
    send(
      &self.out,
      &Message::Output {
        id,
        data: format!("\n{text}\n"),
        skipped: 0,
      },
    );
  }

  /// Sends `Exited` once the command ended and its output is in.
  fn report(&self, cmds: &mut HashMap<u64, Cmd>, id: u64) {
    let Some(c) = cmds.get_mut(&id) else { return };
    let Some((code, signal, at)) = c.exit else {
      return;
    };
    let stdout_in = !matches!(c.stdout, Some(None));
    if c.reported || !((c.drained && stdout_in) || at.elapsed() > DRAIN) {
      return;
    }
    c.reported = true;
    let msg = Message::Exited {
      id,
      code,
      signal,
      timed_out: c.timed_out,
      stopped: c.stopped,
      duration_ms: at.duration_since(c.started).as_millis() as u64,
      stdout: c.stdout.take().map(Option::unwrap_or_default),
    };
    cmds.remove(&id);
    send(&self.out, &msg);
  }

  fn stop(&self, id: u64) {
    let mut cmds = self.cmds.lock().expect("commands");
    if let Some(c) = cmds.get_mut(&id)
      && c.exit.is_none()
      && c.stopping.is_none()
    {
      c.stopped = true;
      c.stopping = Some(Instant::now());
      c.proc.terminate();
    }
  }

  /// Kills commands at their time limit and after a stop's grace, and
  /// reports those whose output did not finish coming.
  fn watchdog(&self) {
    let mut ticks: u32 = 0;
    loop {
      std::thread::sleep(TICK);
      ticks = ticks.wrapping_add(1);
      let mut cmds = self.cmds.lock().expect("commands");
      let now = Instant::now();
      // About once a second, while commands run (a background one).
      if ticks.is_multiple_of(20) && !cmds.is_empty() {
        let notes = self.guard_git();
        for note in &notes {
          for id in cmds.keys() {
            self.note(*id, note);
          }
        }
      }
      let ids: Vec<u64> = cmds.keys().copied().collect();
      for id in ids {
        let Some(c) = cmds.get_mut(&id) else { continue };
        if c.exit.is_none() {
          if c.deadline.is_some_and(|d| now >= d) && !c.timed_out {
            c.timed_out = true;
            c.proc.kill();
          }
          if c.stopping.is_some_and(|s| now.duration_since(s) >= GRACE) {
            c.proc.kill();
          }
        }
        self.report(&mut cmds, id);
      }
    }
  }

  /// Kills everything and waits a little for it.
  fn shutdown(&self) {
    let deadline = Instant::now() + Duration::from_secs(3);
    {
      let cmds = self.cmds.lock().expect("commands");
      for c in cmds.values() {
        c.proc.kill();
      }
    }
    self.confined.sweep(&[]);
    while Instant::now() < deadline {
      if self.cmds.lock().expect("commands").is_empty() {
        break;
      }
      self.confined.sweep(&[]);
      std::thread::sleep(TICK);
    }
    self.confined.sweep(&[]);
  }
}

/// The valid UTF-8 text at the start of `bytes` (invalid bytes replaced),
/// keeping an incomplete character at the end for the next read.
fn take_utf8(bytes: &mut Vec<u8>) -> String {
  let keep = match std::str::from_utf8(bytes) {
    Ok(_) => 0,
    Err(e) if e.error_len().is_none() => bytes.len() - e.valid_up_to(),
    Err(_) => 0,
  };
  let rest = bytes.split_off(bytes.len() - keep);
  let text = String::from_utf8_lossy(bytes).into_owned();
  *bytes = rest;
  text
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn utf8_cut_in_the_middle_waits_for_the_rest() {
    let mut b = "aé".as_bytes()[..2].to_vec();
    assert_eq!(take_utf8(&mut b), "a");
    b.extend_from_slice(&"é".as_bytes()[1..]);
    assert_eq!(take_utf8(&mut b), "é");
    assert!(b.is_empty());
    let mut b = vec![b'x', 0xff, b'y'];
    assert_eq!(take_utf8(&mut b), "x\u{fffd}y");
  }
}
