//! What a test of `chook serve` tells when chook stops answering: which
//! step it waited at, the last messages chook sent, the end of chook's
//! stderr, and the end of the trace (`CHOOK_TRACE`) that `chook serve`,
//! its helper supervisor and the helpers write into one file, so a hang
//! on a CI machine names the process and the message it stuck at.
//!
//! `CHOOK_TEST_LIMIT_SECS` shortens how long a step may take (600 s by
//! default), for running a test many times to catch a rare hang.

// Each test binary uses the parts it needs.
#![allow(dead_code)]

use std::collections::VecDeque;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{ChildStderr, Command};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::Value;

/// Lines of each kind a report shows.
const STDERR_LINES: usize = 30;
/// Lines of stderr kept for [`Watch::stderr`] at most (the oldest go).
const STDERR_KEPT: usize = 10_000;
const MESSAGES: usize = 15;
const TRACE_LINES: usize = 80;
/// Characters of a message in the report.
const MESSAGE_CHARS: usize = 300;

/// How long a step may take: `default`, or `CHOOK_TEST_LIMIT_SECS`.
pub fn limit(default: Duration) -> Duration {
  std::env::var("CHOOK_TEST_LIMIT_SECS")
    .ok()
    .and_then(|s| s.trim().parse::<u64>().ok())
    .filter(|&s| s > 0)
    .map_or(default, Duration::from_secs)
}

/// The step of a test that named none.
const NEXT: &str = "the next message (the panic's line says what for)";

/// Started servers in this test process, for a trace file each.
static STARTED: AtomicUsize = AtomicUsize::new(0);

/// The record of one `chook serve` process.
pub struct Watch {
  trace: PathBuf,
  stderr: Arc<Mutex<VecDeque<String>>>,
  /// The thread that reads stderr.
  reader: Mutex<Option<thread::JoinHandle<()>>>,
  messages: Mutex<VecDeque<String>>,
  /// The step a test waits at, as it named it.
  step: Mutex<String>,
}

impl Watch {
  /// Has `cmd` (a `chook serve` that is about to start) trace into a new
  /// file in `dir`, and take its stderr as a pipe.
  pub fn attach(cmd: &mut Command, dir: &Path) -> Watch {
    let n = STARTED.fetch_add(1, Ordering::SeqCst);
    let trace = dir.join(format!("trace-{n}.log"));
    let _ = std::fs::remove_file(&trace);
    cmd
      .env("CHOOK_TRACE", &trace)
      .stderr(std::process::Stdio::piped());
    Watch {
      trace,
      stderr: Arc::default(),
      reader: Mutex::default(),
      messages: Mutex::default(),
      step: Mutex::new(NEXT.into()),
    }
  }

  /// Keeps chook's stderr; reading it also keeps the pipe from filling
  /// up.
  pub fn follow_stderr(&self, stderr: Option<ChildStderr>) {
    let Some(stderr) = stderr else { return };
    let kept = Arc::clone(&self.stderr);
    let reader = thread::spawn(move || {
      for line in BufReader::new(stderr).lines() {
        let Ok(line) = line else { break };
        let mut kept = kept.lock().unwrap_or_else(|e| e.into_inner());
        if kept.len() >= STDERR_KEPT {
          kept.pop_front();
        }
        kept.push_back(line);
      }
    });
    *self.reader.lock().unwrap_or_else(|e| e.into_inner()) = Some(reader);
  }

  /// Everything chook wrote to stderr, once it has ended (it waits for
  /// the end of the pipe).
  pub fn stderr(&self) -> String {
    let reader = self.reader.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(reader) = reader {
      let _ = reader.join();
    }
    let kept = self.stderr.lock().unwrap_or_else(|e| e.into_inner());
    let mut text = String::new();
    for l in kept.iter() {
      text.push_str(l);
      text.push('\n');
    }
    text
  }

  /// Names the step the next reads are for.
  pub fn step(&self, what: impl Into<String>) {
    *self.step.lock().unwrap_or_else(|e| e.into_inner()) = what.into();
  }

  /// The step is over: the next reads are for whatever comes.
  pub fn step_done(&self) {
    self.step(NEXT);
  }

  /// Notes a message chook sent.
  pub fn saw(&self, msg: &Value) {
    let mut text = msg.to_string();
    if let Some((end, _)) = text.char_indices().nth(MESSAGE_CHARS) {
      text.truncate(end);
      text.push('…');
    }
    let mut kept = self.messages.lock().unwrap_or_else(|e| e.into_inner());
    if kept.len() >= MESSAGES {
      kept.pop_front();
    }
    kept.push_back(text);
  }

  /// The panic message when nothing came for `waited`.
  pub fn silent(&self, waited: Duration) -> String {
    self.report(&format!("no message for {waited:?}"))
  }

  /// `what` happened; the report says where and what led to it.
  pub fn report(&self, what: &str) -> String {
    let step = self.step.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let mut out = format!("{what} while waiting for {step}\n");
    let messages = self.messages.lock().unwrap_or_else(|e| e.into_inner());
    out.push_str(&format!(
      "--- the last {} messages from chook serve ---\n",
      messages.len()
    ));
    for m in messages.iter() {
      out.push_str(m);
      out.push('\n');
    }
    drop(messages);
    let stderr = self.stderr.lock().unwrap_or_else(|e| e.into_inner());
    out.push_str("--- the end of chook serve's stderr ---\n");
    for l in stderr
      .iter()
      .skip(stderr.len().saturating_sub(STDERR_LINES))
    {
      out.push_str(l);
      out.push('\n');
    }
    drop(stderr);
    out.push_str(&format!(
      "--- the end of the trace {} (microseconds, process id) ---\n",
      self.trace.display()
    ));
    match std::fs::read_to_string(&self.trace) {
      Ok(text) => {
        let lines: Vec<&str> = text.lines().collect();
        for l in &lines[lines.len().saturating_sub(TRACE_LINES)..] {
          out.push_str(l);
          out.push('\n');
        }
      }
      Err(e) => out.push_str(&format!("(cannot read it: {e})\n")),
    }
    out
  }
}
