//! The connection to `chook serve --stdio`: the child process, a writer
//! for requests and two reader threads (stdout, stderr) that deliver
//! [`Incoming`] lines through a channel and wake the window.
//!
//! The engine locks itself into the project folder (Landlock); this
//! process holds no file tools. Everything that touches the project goes
//! through the protocol.

use std::io::{self, BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::{Duration, Instant};

use chook_protocol::Request;

use crate::model::Incoming;

/// Wakes the window's event loop from a reader thread, so a line that
/// arrives while the window is idle gets drawn.
///
/// gloomy's windows draw only when something happens, so the window
/// passes `GloomyApp::waker` (an `EventLoopProxy`) wrapped as
/// `Arc::new(move || waker.wake())`; tests pass [`no_wake`].
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// A waker that does nothing (tests, headless use).
pub fn no_wake() -> Wake {
  Arc::new(|| {})
}

/// A running `chook serve --stdio`.
pub struct Connection {
  child: Child,
  stdin: Option<ChildStdin>,
  rx: Receiver<Incoming>,
}

impl Connection {
  /// Starts `chook serve --stdio [args] [launch.args]` in the launch's
  /// folder, with its environment.
  pub fn spawn(
    chook: &Path,
    launch: &crate::projects::Launch,
    args: &[String],
    wake: Wake,
  ) -> io::Result<Connection> {
    let dir = launch.dir.as_path();
    // A relative path would be looked up from `dir`, the child's working
    // folder; a bare name is looked up on PATH.
    let chook = if chook.components().count() > 1 {
      std::path::absolute(chook).unwrap_or_else(|_| chook.to_path_buf())
    } else {
      chook.to_path_buf()
    };
    let mut cmd = Command::new(chook);
    cmd
      .args(["serve", "--stdio"])
      .args(args)
      .args(&launch.args)
      .envs(launch.env.iter().map(|(k, v)| (k, v)))
      .current_dir(dir)
      .stdin(Stdio::piped())
      .stdout(Stdio::piped())
      .stderr(Stdio::piped());
    Connection::spawn_command(cmd, wake)
  }

  /// Starts a prepared command (tests set its environment).
  pub fn spawn_command(mut cmd: Command, wake: Wake) -> io::Result<Connection> {
    #[cfg(windows)]
    {
      use std::os::windows::process::CommandExt;
      // No console window for the engine.
      const CREATE_NO_WINDOW: u32 = 0x0800_0000;
      cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn()?;
    let (tx, rx) = channel();
    let stdout = child.stdout.take().expect("piped stdout");
    let stderr = child.stderr.take().expect("piped stderr");
    {
      let tx = tx.clone();
      let wake = wake.clone();
      thread::Builder::new()
        .name("chook-stdout".into())
        .spawn(move || {
          for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if tx.send(Incoming::Line(line)).is_err() {
              return;
            }
            wake();
          }
          let _ = tx.send(Incoming::Closed("chook serve stopped".into()));
          wake();
        })?;
    }
    thread::Builder::new()
      .name("chook-stderr".into())
      .spawn(move || {
        for line in BufReader::new(stderr).lines() {
          let Ok(line) = line else { break };
          if tx.send(Incoming::Log(line)).is_err() {
            return;
          }
          wake();
        }
      })?;
    Ok(Connection {
      stdin: child.stdin.take(),
      child,
      rx,
    })
  }

  /// Writes one request as one line.
  pub fn send(&mut self, request: &Request) -> io::Result<()> {
    let stdin = self
      .stdin
      .as_mut()
      .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "closed"))?;
    let line = serde_json::to_string(request)?;
    writeln!(stdin, "{line}")?;
    stdin.flush()
  }

  /// Everything that arrived so far.
  pub fn drain(&self) -> Vec<Incoming> {
    self.rx.try_iter().collect()
  }

  /// The next thing that arrives within `timeout`.
  pub fn recv_timeout(&self, timeout: Duration) -> Option<Incoming> {
    self.rx.recv_timeout(timeout).ok()
  }

  /// How the process ended, once it has.
  pub fn exit_status(&mut self) -> Option<String> {
    match self.child.try_wait() {
      Ok(Some(status)) => Some(status.to_string()),
      _ => None,
    }
  }

  /// Closes stdin (the server then stops its helpers and exits) and
  /// waits up to `grace` for it; kills it after that. Only this child
  /// is ever signalled.
  pub fn close(&mut self, grace: Duration) {
    drop(self.stdin.take());
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline {
      if !matches!(self.child.try_wait(), Ok(None)) {
        return;
      }
      thread::sleep(Duration::from_millis(20));
    }
    let _ = self.child.kill();
    let _ = self.child.wait();
  }
}

impl Drop for Connection {
  fn drop(&mut self) {
    self.close(Duration::from_secs(3));
  }
}
