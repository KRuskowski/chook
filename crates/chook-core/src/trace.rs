//! An opt-in timing trace of the input box: `CHOOK_TRACE=/path/file`
//! writes one line per event (key received, frame built, bytes written,
//! flush done, terminal queries and how long their answers took), with
//! the microseconds since chook started.
//!
//! The file is opened at startup, before agent mode locks the process
//! down, so it may be anywhere.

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

/// Writes `what` with a timestamp, when tracing.
pub fn event(what: impl FnOnce() -> String) {
  let Some(Some(t)) = TRACE.get() else { return };
  let us = t.start.elapsed().as_micros();
  if let Ok(mut f) = t.file.lock() {
    let _ = writeln!(f, "{us:>12} {}", what());
  }
}
