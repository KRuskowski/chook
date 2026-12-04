//! An opt-in timing trace: `CHOOK_TRACE=/path/file` writes one line per
//! event with the microseconds since the process started and its process
//! id. The terminal traces its input box (key received, frame built,
//! bytes written, flush done, terminal queries and how long their
//! answers took); `chook serve`, the helper supervisor and the helpers
//! (which inherit the variable) trace the messages they exchange, so one
//! file shows how a request and its events went through all of them.
//!
//! The file is opened at startup, before agent mode locks the process
//! down, so it may be anywhere. Every line is written with one call to
//! a file opened for appending, so the processes' lines do not mix.

use std::fs::File;
use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

struct Trace {
  start: Instant,
  file: Mutex<File>,
}

static TRACE: OnceLock<Option<Trace>> = OnceLock::new();

/// Opens the trace file named by `CHOOK_TRACE`, if any.
pub fn init() {
  TRACE.get_or_init(|| {
    let path = std::env::var_os("CHOOK_TRACE").filter(|p| !p.is_empty())?;
    let file = std::fs::OpenOptions::new()
      .create(true)
      .append(true)
      .open(path)
      .ok()?;
    Some(Trace {
      start: Instant::now(),
      file: Mutex::new(file),
    })
  });
}

/// Writes `what` with a timestamp and the process id, when tracing.
pub fn event(what: impl FnOnce() -> String) {
  let Some(Some(t)) = TRACE.get() else { return };
  let us = t.start.elapsed().as_micros();
  let line = format!("{us:>12} {:>7} {}\n", std::process::id(), what());
  if let Ok(mut f) = t.file.lock() {
    let _ = f.write_all(line.as_bytes());
  }
}

/// A message for the trace: at most `max` characters of `text`, on one
/// line.
pub fn clip(text: &str, max: usize) -> String {
  let text = text.trim_end();
  match text.char_indices().nth(max) {
    Some((end, _)) => format!("{}…", &text[..end]),
    None => text.to_string(),
  }
}
