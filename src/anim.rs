//! Terminal animations.
//!
//! - [`Spinner`]: shown while waiting for a model. A rotating glyph, a silly
//!   verb with a highlight sweeping across it, what we are waiting for, an
//!   optional note, and the elapsed time. On long waits the verb changes.
//! - [`Task`]: one line per piece of work chook does itself (e.g. an agent
//!   reading a file). Animated while running, then replaced by a final
//!   `✓ summary` / `✗ error` / `– skipped` line.
//!
//! Everything goes to stderr. Nothing animates when stderr is not a terminal
//! (task results are still printed, plainly); NO_COLOR removes colour, and
//! `CHOOK_ANIMATIONS=off` keeps a plain, still spinner.

use std::io::IsTerminal;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anstyle::{Effects, Reset, Style};
use indicatif::{ProgressBar, ProgressStyle};

use crate::chat::stderr_colors;
use crate::theme;
use crate::verbs;

const FRAMES: &[&str] = &["◜", "◠", "◝", "◞", "◡", "◟"];
const TICK: Duration = Duration::from_millis(80);
/// On long waits, a new verb this often.
const NEW_VERB_EVERY: Duration = Duration::from_secs(12);
/// Width of the highlight band sweeping over the verb.
const BAND: usize = 3;

/// True unless the user switched animations off.
pub fn animations_wanted() -> bool {
  !matches!(
    std::env::var("CHOOK_ANIMATIONS")
      .unwrap_or_default()
      .to_ascii_lowercase()
      .as_str(),
    "0" | "off" | "false" | "no"
  )
}

fn live() -> bool {
  std::io::stderr().is_terminal()
}

/// The verb with a band of brighter letters at `pos` (may be off either
/// end, so the band enters and leaves smoothly).
pub fn shimmer(text: &str, pos: isize, base: Style, bright: Style) -> String {
  let mut out = String::new();
  for (i, c) in text.chars().enumerate() {
    let d = (i as isize - pos).unsigned_abs();
    let style = if d < BAND.div_ceil(2) { bright } else { base };
    out.push_str(&format!("{style}{c}{Reset}"));
  }
  out
}

struct State {
  verb: &'static str,
  verb_since: Instant,
  detail: String,
  note: Option<String>,
}

pub struct Spinner {
  pb: Option<ProgressBar>,
  state: Arc<Mutex<State>>,
  stop: Arc<AtomicBool>,
  ticker: Option<JoinHandle<()>>,
}

impl Spinner {
  /// `detail` says what we wait for, e.g. the model name.
  pub fn start(detail: &str, quiet: bool) -> Spinner {
    let state = Arc::new(Mutex::new(State {
      verb: verbs::random(),
      verb_since: Instant::now(),
      detail: detail.to_string(),
      note: None,
    }));
    let stop = Arc::new(AtomicBool::new(false));
    if quiet || !live() {
      return Spinner {
        pb: None,
        state,
        stop,
        ticker: None,
      };
    }
    let pb = ProgressBar::new_spinner();
    pb.set_style(
      ProgressStyle::with_template("{prefix} {msg} {elapsed:.dim}")
        .expect("valid template"),
    );
    let colors = stderr_colors();
    let animate = animations_wanted();
    let th = theme::current();
    let (glyph, base, bright) = if colors {
      (th.list_marker, th.dim, th.heading.effects(Effects::BOLD))
    } else {
      (Style::new(), Style::new(), Style::new())
    };
    let ticker = {
      let pb = pb.clone();
      let state = state.clone();
      let stop = stop.clone();
      std::thread::spawn(move || {
        let mut frame: usize = 0;
        while !stop.load(Ordering::Relaxed) {
          let msg = {
            let mut s = state.lock().expect("spinner state");
            if animate && s.verb_since.elapsed() >= NEW_VERB_EVERY {
              s.verb = verbs::random();
              s.verb_since = Instant::now();
            }
            let word = format!("{}…", s.verb);
            let len = word.chars().count() as isize;
            let word = if animate && colors {
              // Sweep, then pause a little before the next sweep.
              let period = len + 8;
              let pos = (frame as isize % period) - 2;
              shimmer(&word, pos, base, bright)
            } else {
              format!("{base}{word}{Reset}")
            };
            let mut msg = format!("{word} {base}({}){Reset}", s.detail);
            if let Some(note) = &s.note {
              msg.push_str(&format!(" {base}· {note}{Reset}"));
            }
            msg
          };
          let g = if animate {
            FRAMES[frame % FRAMES.len()]
          } else {
            "◌"
          };
          pb.set_prefix(format!("{glyph}{g}{Reset}"));
          pb.set_message(msg);
          pb.tick();
          frame = frame.wrapping_add(1);
          std::thread::sleep(TICK);
        }
      })
    };
    Spinner {
      pb: Some(pb),
      state,
      stop,
      ticker: Some(ticker),
    }
  }

  /// A short dim note after the detail, e.g. "thinking".
  pub fn set_note(&self, note: impl Into<String>) {
    self.state.lock().expect("spinner state").note = Some(note.into());
  }

  pub fn clear(&mut self) {
    self.stop.store(true, Ordering::Relaxed);
    if let Some(t) = self.ticker.take() {
      let _ = t.join();
    }
    if let Some(pb) = self.pb.take() {
      pb.finish_and_clear();
    }
  }
}

impl Drop for Spinner {
  fn drop(&mut self) {
    self.clear();
  }
}

/// How a [`Task`] ended.
#[derive(Debug, Clone, Copy, PartialEq)]
// `Skipped` and `Task::skip` are for agent mode (denied tool calls).
#[allow(dead_code)]
pub enum Outcome {
  Done,
  Failed,
  Skipped,
}

/// A line for one piece of work, animated while it runs.
pub struct Task {
  pb: Option<ProgressBar>,
  finished: bool,
}

impl Task {
  pub fn start(label: &str) -> Task {
    if !live() {
      return Task {
        pb: None,
        finished: false,
      };
    }
    let pb = ProgressBar::new_spinner();
    let colors = stderr_colors();
    let template = if colors {
      "{spinner:.cyan} {msg:.dim}"
    } else {
      "{spinner} {msg}"
    };
    let frames: Vec<&str> = if animations_wanted() {
      FRAMES.iter().copied().chain(["✓"]).collect()
    } else {
      vec!["◌", "◌", "✓"]
    };
    pb.set_style(
      ProgressStyle::with_template(template)
        .expect("valid template")
        .tick_strings(&frames),
    );
    pb.set_message(label.to_string());
    pb.enable_steady_tick(TICK);
    Task {
      pb: Some(pb),
      finished: false,
    }
  }

  /// Replaces the animated line with its final form.
  pub fn finish(mut self, outcome: Outcome, text: &str) {
    self.finished = true;
    if let Some(pb) = self.pb.take() {
      pb.finish_and_clear();
    }
    eprintln!("{}", final_line(outcome, text, stderr_colors()));
  }

  pub fn done(self, summary: &str) {
    self.finish(Outcome::Done, summary);
  }

  pub fn fail(self, error: &str) {
    self.finish(Outcome::Failed, error);
  }

  #[allow(dead_code)]
  pub fn skip(self, why: &str) {
    self.finish(Outcome::Skipped, why);
  }
}

impl Drop for Task {
  fn drop(&mut self) {
    if !self.finished
      && let Some(pb) = self.pb.take()
    {
      pb.finish_and_clear();
    }
  }
}

pub fn final_line(outcome: Outcome, text: &str, colors: bool) -> String {
  let mark = match outcome {
    Outcome::Done => "✓",
    Outcome::Failed => "✗",
    Outcome::Skipped => "–",
  };
  if !colors {
    return format!("{mark} {text}");
  }
  let th = theme::current();
  let (mark_style, text_style) = match outcome {
    Outcome::Done => (th.diff_added, th.dim),
    Outcome::Failed => (th.diff_removed, Style::new()),
    Outcome::Skipped => (th.dim, th.dim),
  };
  format!("{mark_style}{mark}{Reset} {text_style}{text}{Reset}")
}

#[cfg(test)]
mod tests {
  use super::*;

  fn strip(s: &str) -> String {
    let mut out = String::new();
    let mut esc = false;
    for c in s.chars() {
      match (esc, c) {
        (false, '\x1b') => esc = true,
        (true, c) if c.is_ascii_alphabetic() => esc = false,
        (true, _) => {}
        (false, c) => out.push(c),
      }
    }
    out
  }

  #[test]
  fn shimmer_keeps_text_and_brightens_the_band() {
    let base = Style::new().effects(Effects::DIMMED);
    let bright = Style::new().effects(Effects::BOLD);
    let out = shimmer("Pecking…", 3, base, bright);
    assert_eq!(strip(&out), "Pecking…");
    let bold = format!("{bright}");
    assert_eq!(out.matches(&bold).count(), 3, "band of three letters");
    // Band entirely off the end: no bright letters.
    assert_eq!(shimmer("abc", -5, base, bright).matches(&bold).count(), 0);
  }

  #[test]
  fn final_lines() {
    assert_eq!(final_line(Outcome::Done, "read a.rs", false), "✓ read a.rs");
    assert_eq!(final_line(Outcome::Failed, "nope", false), "✗ nope");
    assert_eq!(final_line(Outcome::Skipped, "denied", false), "– denied");
    assert!(final_line(Outcome::Done, "x", true).contains('\x1b'));
  }

  #[test]
  fn animation_switch() {
    // Only checks parsing; env is process-global, so restore it.
    let old = std::env::var_os("CHOOK_ANIMATIONS");
    for (v, want) in [("off", false), ("0", false), ("on", true), ("", true)] {
      unsafe { std::env::set_var("CHOOK_ANIMATIONS", v) };
      assert_eq!(animations_wanted(), want, "{v:?}");
    }
    match old {
      Some(v) => unsafe { std::env::set_var("CHOOK_ANIMATIONS", v) },
      None => unsafe { std::env::remove_var("CHOOK_ANIMATIONS") },
    }
  }
}
