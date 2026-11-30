//! The session's side of the runner: starts it (before the lock), sends
//! it commands, keeps their output and reports what they do as events.

use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use chook_protocol::Event;

use super::capture::Capture;
use super::wire::{Message, NetSetup, Report, Request, Setup};
use crate::events::SharedSink;

/// How often the output of running commands goes out as events.
const EMIT_EVERY: Duration = Duration::from_millis(150);

/// How a command ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finish {
  pub code: Option<i32>,
  pub signal: Option<i32>,
  pub timed_out: bool,
  pub stopped: bool,
  pub duration: Duration,
  /// It could not be started; why.
  pub failed: Option<String>,
}

impl Finish {
  pub fn success(&self) -> bool {
    self.code == Some(0) && self.failed.is_none()
  }

  /// `exit 0`, `exit 2`, `killed by signal 9`, `stopped`, `timed out`.
  pub fn describe(&self) -> String {
    if let Some(why) = &self.failed {
      return format!("not started: {why}");
    }
    if self.timed_out {
      return "timed out".to_string();
    }
    if self.stopped {
      return "stopped".to_string();
    }
    match (self.code, self.signal) {
      (Some(c), _) => format!("exit {c}"),
      (None, Some(s)) => format!("killed by signal {s}"),
      (None, None) => "ended".to_string(),
    }
  }
}

/// One command of the session.
#[derive(Debug, Clone)]
pub struct Info {
  pub id: u64,
  pub command: String,
  /// The folder, as the model sees it (relative to the project).
  pub cwd: String,
  pub background: bool,
  pub started: Instant,
  pub finish: Option<Finish>,
  pub output: Capture,
  /// The tool line (`ToolStarted` id) it belongs to.
  pub line: Option<String>,
  /// What it printed on stdout, for a command started with its stdout
  /// apart (a hook); then `output` holds its stderr.
  pub stdout: Option<String>,
  /// Not one of the model's commands (a hook): no events, not listed.
  pub hidden: bool,
}

/// How [`Commands::start_with`] starts a command.
#[derive(Debug, Clone, Default)]
pub struct StartOptions {
  pub timeout: Option<Duration>,
  pub background: bool,
  /// The tool line it belongs to.
  pub line: Option<String>,
  /// What it reads on stdin.
  pub input: Option<String>,
  /// Keep its stdout apart (see [`Info::stdout`]).
  pub split: bool,
  /// Not one of the model's commands: no events, not in [`Commands::list`].
  pub hidden: bool,
  /// Its network, when it is not the runner's default (at most
  /// [`Report::max_network`]).
  pub network: Option<NetSetup>,
}

struct Entry {
  info: Info,
  /// Output not yet sent as an event.
  unsent: String,
  last_emit: Instant,
  /// The model read the output up to here (`command_output`).
  read_to: u64,
  timeout: Option<Duration>,
}

#[derive(Default)]
struct State {
  cmds: BTreeMap<u64, Entry>,
  next: u64,
  /// The runner has gone; why.
  gone: Option<String>,
}

struct Inner {
  writer: Mutex<Option<Box<dyn Write + Send>>>,
  /// Read by the reader thread, started with the first command (after the
  /// session's lock, which threads started before it would escape).
  reader: Mutex<Option<BufReader<Box<dyn std::io::Read + Send>>>>,
  child: Mutex<Option<Child>>,
  state: Mutex<State>,
  changed: Condvar,
  events: Mutex<SharedSink>,
}

/// The runner of a session and its commands. Cheap to clone.
#[derive(Clone)]
pub struct Commands {
  inner: Arc<Inner>,
  pub report: Report,
}

/// Starts `exe` as the runner (`exe __runner`, or `args` instead) and
/// hands it `setup`. Must run before the session's lock.
pub fn spawn(exe: &Path, args: &[&str], setup: &Setup) -> Result<Commands> {
  let mut cmd = Command::new(exe);
  // The runner needs nothing of chook's environment (keys included):
  // commands get theirs from the setup.
  cmd.env_clear();
  // No TMPDIR: the runner gives commands a folder of their own.
  for keep in ["PATH", "SystemRoot", "windir", "TEMP", "TMP"] {
    if let Some(v) = std::env::var_os(keep) {
      cmd.env(keep, v);
    }
  }
  cmd
    .args(args)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
  #[cfg(unix)]
  {
    use std::os::unix::process::CommandExt;
    // Ctrl+C in the terminal is for chook; the runner ends commands
    // itself.
    cmd.process_group(0);
  }
  #[cfg(windows)]
  {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(0x0000_0200);
  }
  let mut child = cmd.spawn().context("cannot start the command runner")?;
  let stdin = child.stdin.take().expect("piped");
  let stdout = child.stdout.take().expect("piped");
  let commands = connect(Box::new(stdin), Box::new(stdout), setup)?;
  *commands.inner.child.lock().expect("child") = Some(child);
  Ok(commands)
}

/// Talks to a runner over `stdin` and `stdout` (one started here, or the
/// one a Windows warden started): sends `setup` and waits for its report.
pub fn connect(
  mut stdin: Box<dyn Write + Send>,
  stdout: Box<dyn std::io::Read + Send>,
  setup: &Setup,
) -> Result<Commands> {
  let reader = BufReader::new(stdout);
  writeln!(stdin, "{}", serde_json::to_string(setup)?)
    .and_then(|_| stdin.flush())
    .context("the command runner did not start")?;
  connect_ready(stdin, reader)
}

/// A runner that a Windows warden started and handed over, its setup
/// answered already.
pub fn handed(
  stdin: Box<dyn Write + Send>,
  stdout: Box<dyn std::io::Read + Send>,
  report: Report,
) -> Commands {
  Commands {
    inner: Arc::new(Inner {
      writer: Mutex::new(Some(stdin)),
      reader: Mutex::new(Some(BufReader::new(stdout))),
      child: Mutex::new(None),
      state: Mutex::new(State {
        next: 1,
        ..State::default()
      }),
      changed: Condvar::new(),
      events: Mutex::new(SharedSink::default()),
    }),
    report,
  }
}

/// Reads the runner's answer to its setup (already sent).
pub fn connect_ready(
  stdin: Box<dyn Write + Send>,
  mut reader: BufReader<Box<dyn std::io::Read + Send>>,
) -> Result<Commands> {
  let mut line = String::new();
  if reader.read_line(&mut line).unwrap_or(0) == 0 {
    bail!("the command runner ended at once");
  }
  let report = match serde_json::from_str::<Message>(&line) {
    Ok(Message::Ready { report }) => report,
    Ok(Message::Error { message }) => bail!("{message}"),
    _ => bail!("the command runner answered something else"),
  };
  Ok(Commands {
    inner: Arc::new(Inner {
      writer: Mutex::new(Some(stdin)),
      reader: Mutex::new(Some(reader)),
      child: Mutex::new(None),
      state: Mutex::new(State {
        next: 1,
        ..State::default()
      }),
      changed: Condvar::new(),
      events: Mutex::new(SharedSink::default()),
    }),
    report,
  })
}

impl Commands {
  /// Where events go.
  pub fn connect(&self, events: SharedSink) {
    *self.inner.events.lock().expect("events") = events;
  }

  fn emit(&self, event: Event) {
    let sink = self.inner.events.lock().expect("events").clone();
    sink.emit(event);
  }

  /// Starts the reader and the emitter threads, once.
  fn threads(&self) {
    let Some(reader) = self.inner.reader.lock().expect("reader").take() else {
      return;
    };
    let me = self.clone();
    std::thread::spawn(move || me.read(reader));
    let me = Arc::downgrade(&self.inner);
    let report = self.report.clone();
    std::thread::spawn(move || {
      loop {
        std::thread::sleep(EMIT_EVERY);
        let Some(inner) = me.upgrade() else { return };
        let c = Commands {
          inner,
          report: report.clone(),
        };
        c.flush_events(false);
        if c.inner.state.lock().expect("state").gone.is_some() {
          return;
        }
      }
    });
  }

  fn read(&self, mut reader: BufReader<Box<dyn std::io::Read + Send>>) {
    let mut line = String::new();
    loop {
      line.clear();
      if reader.read_line(&mut line).unwrap_or(0) == 0 {
        break;
      }
      match serde_json::from_str::<Message>(&line) {
        Ok(msg) => self.on_message(msg),
        Err(_) => continue,
      }
    }
    let mut st = self.inner.state.lock().expect("state");
    st.gone = Some("the command runner has stopped".into());
    for e in st.cmds.values_mut() {
      if e.info.finish.is_none() {
        e.info.finish = Some(Finish {
          code: None,
          signal: None,
          timed_out: false,
          stopped: true,
          duration: e.info.started.elapsed(),
          failed: None,
        });
      }
    }
    self.inner.changed.notify_all();
  }

  fn on_message(&self, msg: Message) {
    let finish = match msg {
      Message::Output { id, data, skipped } => {
        let mut st = self.inner.state.lock().expect("state");
        if let Some(e) = st.cmds.get_mut(&id) {
          let clean = e.info.output.push(&data, skipped);
          e.unsent.push_str(&clean);
        }
        return;
      }
      Message::Exited {
        id,
        code,
        signal,
        timed_out,
        stopped,
        duration_ms,
        stdout,
      } => {
        if stdout.is_some() {
          let mut st = self.inner.state.lock().expect("state");
          if let Some(e) = st.cmds.get_mut(&id) {
            e.info.stdout = stdout;
          }
        }
        Some((
          id,
          Finish {
            code,
            signal,
            timed_out,
            stopped,
            duration: Duration::from_millis(duration_ms),
            failed: None,
          },
        ))
      }
      Message::Failed { id, message } => {
        let duration = self
          .info(id)
          .map(|i| i.started.elapsed())
          .unwrap_or_default();
        Some((
          id,
          Finish {
            code: None,
            signal: None,
            timed_out: false,
            stopped: false,
            duration,
            failed: Some(message),
          },
        ))
      }
      _ => None,
    };
    let Some((id, f)) = finish else { return };
    // The last output and the end go out before anyone waiting sees the
    // command as ended, so that clients get them before the tool's line.
    self.flush_events(true);
    if let Some(info) = self.info(id).filter(|i| !i.hidden) {
      self.emit(Event::CommandFinished {
        id,
        exit_code: f.code,
        signal: f.signal,
        timed_out: f.timed_out,
        stopped: f.stopped,
        error: f.failed.clone(),
        duration_ms: f.duration.as_millis() as u64,
        output_bytes: info.output.total(),
        output_lines: info.output.lines(),
      });
    }
    let mut st = self.inner.state.lock().expect("state");
    if let Some(e) = st.cmds.get_mut(&id) {
      e.info.finish = Some(f);
    }
    self.inner.changed.notify_all();
  }

  /// Sends the output that came since the last event, for commands whose
  /// last event is older than [`EMIT_EVERY`] (all with `now`).
  fn flush_events(&self, now: bool) {
    let mut out = Vec::new();
    {
      let mut st = self.inner.state.lock().expect("state");
      for e in st.cmds.values_mut() {
        if e.info.hidden {
          e.unsent.clear();
          continue;
        }
        if e.unsent.is_empty() || !now && e.last_emit.elapsed() < EMIT_EVERY {
          continue;
        }
        e.last_emit = Instant::now();
        out.push(Event::CommandOutput {
          id: e.info.id,
          text: std::mem::take(&mut e.unsent),
        });
      }
    }
    for event in out {
      self.emit(event);
    }
  }

  fn emit_finished(&self, id: u64) {
    let Some(info) = self.info(id).filter(|i| !i.hidden) else {
      return;
    };
    let Some(f) = info.finish else { return };
    self.emit(Event::CommandFinished {
      id,
      exit_code: f.code,
      signal: f.signal,
      timed_out: f.timed_out,
      stopped: f.stopped,
      error: f.failed.clone(),
      duration_ms: f.duration.as_millis() as u64,
      output_bytes: info.output.total(),
      output_lines: info.output.lines(),
    });
  }

  fn send(&self, request: &Request) -> Result<()> {
    let text = serde_json::to_string(request)?;
    let mut w = self.inner.writer.lock().expect("writer");
    let w = w
      .as_mut()
      .ok_or_else(|| anyhow!("the command runner has stopped"))?;
    writeln!(w, "{text}")
      .and_then(|_| w.flush())
      .map_err(|_| anyhow!("the command runner has stopped"))
  }

  /// Starts `command` in `cwd` (absolute; `shown` for the model and the
  /// user). Returns its id.
  pub fn start(
    &self,
    command: &str,
    cwd: &Path,
    shown: &str,
    timeout: Option<Duration>,
    background: bool,
    line: Option<String>,
  ) -> Result<u64> {
    self.start_with(
      command,
      cwd,
      shown,
      StartOptions {
        timeout,
        background,
        line,
        ..StartOptions::default()
      },
    )
  }

  /// [`Commands::start`] with all the options.
  pub fn start_with(
    &self,
    command: &str,
    cwd: &Path,
    shown: &str,
    opts: StartOptions,
  ) -> Result<u64> {
    let StartOptions {
      timeout,
      background,
      line,
      input,
      split,
      hidden,
      network,
    } = opts;
    self.threads();
    let id = {
      let mut st = self.inner.state.lock().expect("state");
      if let Some(why) = &st.gone {
        bail!("{why}");
      }
      let id = st.next;
      st.next += 1;
      st.cmds.insert(
        id,
        Entry {
          info: Info {
            id,
            command: command.to_string(),
            cwd: shown.to_string(),
            background,
            started: Instant::now(),
            finish: None,
            output: Capture::default(),
            line: line.clone(),
            stdout: None,
            hidden,
          },
          unsent: String::new(),
          last_emit: Instant::now(),
          read_to: 0,
          timeout,
        },
      );
      id
    };
    if !hidden {
      self.emit(Event::CommandStarted {
        id,
        command: command.to_string(),
        cwd: shown.to_string(),
        background,
        tool_id: line,
      });
    }
    let sent = self.send(&Request::Start {
      id,
      command: command.to_string(),
      cwd: cwd.to_path_buf(),
      timeout_ms: timeout.map(|t| t.as_millis() as u64),
      input,
      split,
      network,
    });
    if let Err(e) = sent {
      let mut st = self.inner.state.lock().expect("state");
      if let Some(e2) = st.cmds.get_mut(&id) {
        e2.info.finish = Some(Finish {
          code: None,
          signal: None,
          timed_out: false,
          stopped: false,
          duration: Duration::ZERO,
          failed: Some(e.to_string()),
        });
      }
      drop(st);
      self.emit_finished(id);
      return Err(e);
    }
    Ok(id)
  }

  /// Waits until command `id` ends or `limit` passes (`None`: forever);
  /// true when it ended.
  pub fn wait(&self, id: u64, limit: Option<Duration>) -> bool {
    let deadline = limit.map(|l| Instant::now() + l);
    let mut st = self.inner.state.lock().expect("state");
    loop {
      match st.cmds.get(&id) {
        None => return true,
        Some(e) if e.info.finish.is_some() => return true,
        _ => {}
      }
      let wait = match deadline {
        Some(d) => {
          let now = Instant::now();
          if now >= d {
            return false;
          }
          (d - now).min(Duration::from_millis(100))
        }
        None => Duration::from_millis(100),
      };
      st = self.inner.changed.wait_timeout(st, wait).expect("state").0;
    }
  }

  /// Asks the runner to stop command `id`.
  pub fn stop(&self, id: u64) -> Result<()> {
    {
      let st = self.inner.state.lock().expect("state");
      match st.cmds.get(&id) {
        None => bail!("there is no command {id}"),
        Some(e) if e.info.finish.is_some() => return Ok(()),
        _ => {}
      }
    }
    self.send(&Request::Stop { id })
  }

  pub fn info(&self, id: u64) -> Option<Info> {
    let st = self.inner.state.lock().expect("state");
    st.cmds.get(&id).map(|e| e.info.clone())
  }

  /// Every command of the session (not the hidden ones), oldest first.
  pub fn list(&self) -> Vec<Info> {
    let st = self.inner.state.lock().expect("state");
    st.cmds
      .values()
      .filter(|e| !e.info.hidden)
      .map(|e| e.info.clone())
      .collect()
  }

  /// Forgets a hidden command that ended (its output is not kept).
  pub fn forget(&self, id: u64) {
    let mut st = self.inner.state.lock().expect("state");
    if st
      .cmds
      .get(&id)
      .is_some_and(|e| e.info.hidden && e.info.finish.is_some())
    {
      st.cmds.remove(&id);
    }
  }

  /// The commands that still run in the background.
  pub fn running_background(&self) -> usize {
    let st = self.inner.state.lock().expect("state");
    st.cmds
      .values()
      .filter(|e| e.info.background && e.info.finish.is_none())
      .count()
  }

  /// Output of `id` from byte `since` (default: where the model read up
  /// to), at most `head` + `tail` bytes; also marks it read. With the
  /// offset after it.
  pub fn output_since(
    &self,
    id: u64,
    since: Option<u64>,
    head: usize,
    tail: usize,
  ) -> Result<(String, u64, Info)> {
    let mut st = self.inner.state.lock().expect("state");
    let e = st
      .cmds
      .get_mut(&id)
      .ok_or_else(|| anyhow!("there is no command {id}"))?;
    let from = since.unwrap_or(e.read_to);
    let text = e.info.output.window(from, head, tail);
    let end = e.info.output.total();
    e.read_to = end;
    Ok((text, end, e.info.clone()))
  }

  /// The time limit command `id` was started with.
  pub fn timeout_of(&self, id: u64) -> Option<Duration> {
    let st = self.inner.state.lock().expect("state");
    st.cmds.get(&id).and_then(|e| e.timeout)
  }

  /// Ends the runner and with it every command.
  pub fn shutdown(&self) {
    let _ = self.send(&Request::Shutdown);
    *self.inner.writer.lock().expect("writer") = None;
    if let Some(mut child) = self.inner.child.lock().expect("child").take() {
      let deadline = Instant::now() + Duration::from_secs(5);
      while Instant::now() < deadline {
        if !matches!(child.try_wait(), Ok(None)) {
          return;
        }
        std::thread::sleep(Duration::from_millis(20));
      }
      let _ = child.kill();
      let _ = child.wait();
    }
  }

  /// The runner's process id, for tests.
  pub fn runner_pid(&self) -> Option<u32> {
    self
      .inner
      .child
      .lock()
      .expect("child")
      .as_ref()
      .map(Child::id)
  }
}

impl Drop for Inner {
  fn drop(&mut self) {
    if let Ok(mut w) = self.writer.lock() {
      *w = None;
    }
  }
}
