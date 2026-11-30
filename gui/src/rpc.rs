//! The connection to `chook serve --stdio`: the child process, a writer
//! thread for requests and two reader threads (stdout, stderr) that
//! deliver [`Incoming`] lines through a channel and wake the window.
//!
//! Nothing here blocks the window's thread: the process is started on a
//! thread of its own (starting a program can take seconds on a busy
//! computer), requests queue for the writer (a chook that is slow to read
//! never stalls the window, and one that is gone only fails the write),
//! and a process that cannot start or ends arrives as
//! [`Incoming::Closed`] like any other line. A window thread that stops
//! answering for long gets its window closed by the desktop.
//!
//! What chook writes to stderr goes to the model's log and, line by line,
//! to a log file of the app's own (see [`crate::start::log_file`]), so
//! that why chook stopped can still be read afterwards.
//!
//! The engine locks itself into the project folder (Landlock); this
//! process holds no file tools. Everything that touches the project goes
//! through the protocol.

use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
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

/// A `chook serve --stdio`, starting or running.
pub struct Connection {
  /// The process, once it started.
  child: Arc<Mutex<Option<Child>>>,
  /// Lines for the writer thread; none once closed.
  writer: Option<Sender<String>>,
  rx: Receiver<Incoming>,
  /// Set when the connection is closed: a process that starts after
  /// that is stopped at once.
  closed: Arc<AtomicBool>,
  /// Where chook's stderr is written.
  pub log_file: Option<PathBuf>,
}

impl Connection {
  /// Starts `chook serve --stdio [args] [launch.args]` in the launch's
  /// folder, with its environment; its stderr goes to a new log file.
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
    if !dir.is_dir() {
      return Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("no folder {}", dir.display()),
      ));
    }
    let mut cmd = Command::new(chook);
    cmd
      .args(["serve", "--stdio"])
      .args(args)
      .args(&launch.args)
      .envs(launch.env.iter().map(|(k, v)| (k, v)))
      .current_dir(dir);
    Connection::spawn_logged(cmd, wake, crate::start::log_file())
  }

  /// Starts a prepared command (tests set its environment), without a
  /// log file.
  pub fn spawn_command(cmd: Command, wake: Wake) -> io::Result<Connection> {
    Connection::spawn_logged(cmd, wake, None)
  }

  /// Starts a prepared command, its stderr also written to `log`.
  pub fn spawn_logged(
    mut cmd: Command,
    wake: Wake,
    log: Option<PathBuf>,
  ) -> io::Result<Connection> {
    cmd
      .stdin(Stdio::piped())
      .stdout(Stdio::piped())
      .stderr(Stdio::piped());
    #[cfg(windows)]
    {
      use std::os::windows::process::CommandExt;
      // No console window for the engine.
      const CREATE_NO_WINDOW: u32 = 0x0800_0000;
      cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let (tx, rx) = channel();
    let (writer, lines) = channel::<String>();
    let child = Arc::new(Mutex::new(None));
    let closed = Arc::new(AtomicBool::new(false));
    let shared = Arc::clone(&child);
    let stop = Arc::clone(&closed);
    let log_path = log.clone();
    thread::Builder::new()
      .name("chook-start".into())
      .spawn(move || {
        start(cmd, shared, stop, tx, lines, wake, log_path);
      })?;
    Ok(Connection {
      child,
      writer: Some(writer),
      rx,
      closed,
      log_file: log,
    })
  }

  /// Queues one request, written as one line. Fails once the connection
  /// is closed or chook is gone; never waits for chook.
  pub fn send(&mut self, request: &Request) -> io::Result<()> {
    let writer = self
      .writer
      .as_ref()
      .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "closed"))?;
    let line = serde_json::to_string(request)?;
    writer
      .send(line)
      .map_err(|_| io::Error::new(io::ErrorKind::BrokenPipe, "chook is gone"))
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
    let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
    match child.as_mut()?.try_wait() {
      Ok(Some(status)) => Some(status.to_string()),
      _ => None,
    }
  }

  /// Closes stdin (the server then stops its helpers and exits) and
  /// waits up to `grace` for it; kills it after that. Only this child
  /// is ever signalled.
  pub fn close(&mut self, grace: Duration) {
    self.closed.store(true, Ordering::SeqCst);
    drop(self.writer.take());
    let deadline = Instant::now() + grace;
    loop {
      {
        let mut child = self.child.lock().unwrap_or_else(|e| e.into_inner());
        let Some(c) = child.as_mut() else {
          // Not started (yet): the start thread stops it if it does.
          return;
        };
        if !matches!(c.try_wait(), Ok(None)) {
          return;
        }
        if Instant::now() >= deadline {
          let _ = c.kill();
          let _ = c.wait();
          return;
        }
      }
      thread::sleep(Duration::from_millis(20));
    }
  }
}

impl Drop for Connection {
  fn drop(&mut self) {
    self.close(Duration::from_secs(3));
  }
}

/// The start thread: starts the process, then its readers and writer.
fn start(
  mut cmd: Command,
  shared: Arc<Mutex<Option<Child>>>,
  closed: Arc<AtomicBool>,
  tx: Sender<Incoming>,
  lines: Receiver<String>,
  wake: Wake,
  log: Option<PathBuf>,
) {
  let program = cmd.get_program().to_string_lossy().into_owned();
  let mut child = match cmd.spawn() {
    Ok(c) => c,
    Err(e) => {
      let _ = tx.send(Incoming::Closed(format!("cannot start {program}: {e}")));
      wake();
      return;
    }
  };
  if closed.load(Ordering::SeqCst) {
    let _ = child.kill();
    let _ = child.wait();
    return;
  }
  let stdout = child.stdout.take();
  let stderr = child.stderr.take();
  let stdin = child.stdin.take();
  *shared.lock().unwrap_or_else(|e| e.into_inner()) = Some(child);
  if let Some(mut stdin) = stdin {
    let _ =
      thread::Builder::new()
        .name("chook-stdin".into())
        .spawn(move || {
          for line in lines {
            // A broken pipe ends the writer; the reader reports the end.
            if writeln!(stdin, "{line}")
              .and_then(|_| stdin.flush())
              .is_err()
            {
              break;
            }
          }
        });
  }
  let mut stderr_reader = None;
  if let Some(stderr) = stderr {
    let tx = tx.clone();
    let wake = wake.clone();
    stderr_reader = thread::Builder::new()
      .name("chook-stderr".into())
      .spawn(move || {
        let mut file = log.as_deref().and_then(open_log);
        for line in BufReader::new(stderr).lines() {
          let Ok(line) = line else { break };
          if let Some(f) = &mut file {
            let _ = writeln!(f, "{line}");
          }
          if tx.send(Incoming::Log(line)).is_err() {
            return;
          }
          wake();
        }
      })
      .ok();
  }
  if let Some(stdout) = stdout {
    for line in BufReader::new(stdout).lines() {
      let Ok(line) = line else { break };
      if tx.send(Incoming::Line(line)).is_err() {
        return;
      }
      wake();
    }
  }
  // chook's last words on stderr come before the end, so that the end
  // can quote them; a process it left behind may hold stderr open, so
  // not for long.
  if let Some(reader) = stderr_reader {
    let deadline = Instant::now() + Duration::from_secs(2);
    while !reader.is_finished() && Instant::now() < deadline {
      thread::sleep(Duration::from_millis(10));
    }
  }
  let _ = tx.send(Incoming::Closed("chook serve stopped".into()));
  wake();
}

/// Opens (creates) the log file, with its folder.
fn open_log(path: &Path) -> Option<std::fs::File> {
  if let Some(dir) = path.parent() {
    std::fs::create_dir_all(dir).ok()?;
  }
  std::fs::OpenOptions::new()
    .create(true)
    .append(true)
    .open(path)
    .ok()
}

#[cfg(all(test, unix))]
mod tests {
  use super::*;

  fn sh(script: &str) -> Command {
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(script);
    cmd
  }

  /// Everything until the connection reports its end.
  fn until_closed(conn: &Connection) -> Vec<Incoming> {
    let mut all = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
      if let Some(i) = conn.recv_timeout(Duration::from_millis(100)) {
        let end = matches!(i, Incoming::Closed(_));
        all.push(i);
        if end {
          return all;
        }
      }
    }
    panic!("no end within 10 s: {all:?}");
  }

  #[test]
  fn an_early_exit_reports_its_stderr_and_keeps_it_in_the_log_file() {
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("logs").join("serve.log");
    let cmd = sh(
      "echo 'error: config file broken' >&2; echo second >&2; \
                  exit 3",
    );
    let mut conn =
      Connection::spawn_logged(cmd, no_wake(), Some(log.clone())).unwrap();
    let all = until_closed(&conn);
    let logged: Vec<&Incoming> = all
      .iter()
      .filter(|i| matches!(i, Incoming::Log(_)))
      .collect();
    assert_eq!(logged.len(), 2, "{all:?}");
    let deadline = Instant::now() + Duration::from_secs(5);
    while conn.exit_status().is_none() && Instant::now() < deadline {
      thread::sleep(Duration::from_millis(20));
    }
    assert!(conn.exit_status().unwrap().contains('3'));
    let text = std::fs::read_to_string(&log).unwrap();
    assert_eq!(text, "error: config file broken\nsecond\n");
  }

  #[test]
  fn a_program_that_cannot_start_is_reported_not_returned() {
    let cmd = Command::new("/nonexistent/chook-for-a-test");
    let mut conn = Connection::spawn_command(cmd, no_wake()).unwrap();
    match until_closed(&conn).pop() {
      Some(Incoming::Closed(why)) => {
        assert!(why.contains("cannot start"), "{why}")
      }
      other => panic!("{other:?}"),
    }
    assert!(conn.exit_status().is_none());
  }

  #[test]
  fn a_slow_or_gone_chook_never_blocks_the_sender() {
    // Starts slowly and never reads: the requests queue.
    let mut conn =
      Connection::spawn_command(sh("sleep 30"), no_wake()).unwrap();
    let big = Request::new(
      chook_protocol::Id::Number(1),
      "status",
      serde_json::json!({}),
    );
    let at = Instant::now();
    for _ in 0..5000 {
      conn.send(&big).unwrap();
    }
    assert!(at.elapsed() < Duration::from_secs(2), "{:?}", at.elapsed());
    let at = Instant::now();
    conn.close(Duration::from_millis(200));
    assert!(at.elapsed() < Duration::from_secs(3));
    // Gone: a write fails, it does not panic or hang.
    let mut conn = Connection::spawn_command(sh("exit 0"), no_wake()).unwrap();
    until_closed(&conn);
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut failed = false;
    while Instant::now() < deadline && !failed {
      failed = conn.send(&big).is_err();
      thread::sleep(Duration::from_millis(20));
    }
    assert!(failed, "writing to a gone chook kept succeeding");
  }
}
