//! Terminal animations.
//!
//! - [`Spinner`]: shown while waiting for a model. A rotating glyph, a silly
//!   verb with a highlight sweeping across it, what we are waiting for, an
//!   optional note, and the elapsed time. On long waits the verb changes.
//! - [`Task`]: one line per piece of work chook does itself (e.g. an agent
//!   reading a file). Animated while running, then replaced by a final
//!   `✓ summary` / `✗ error` / `– skipped` line.
//! - Background lines ([`background_set`]): work that goes on for a while
//!   beside the conversation, such as helper agents. Several at once, all
//!   drawn together with the spinner and task lines through one
//!   [`MultiProgress`], so they never overwrite each other. They are only
//!   on screen while chook itself is busy (waiting for the model, running
//!   tools); while an answer streams in or chook waits for input they are
//!   hidden, and their final lines are printed at the next chance.
//!
//! Everything goes to stderr. Nothing animates when stderr is not a terminal
//! (task results are still printed, plainly); NO_COLOR removes colour, and
//! `CHOOK_ANIMATIONS=off` keeps a plain, still spinner.

use std::io::IsTerminal;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use anstyle::{Effects, Reset, Style};
use indicatif::{MultiProgress, ProgressBar, ProgressStyle};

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

/// All animated lines are drawn through this, so they stack instead of
/// overwriting each other.
pub fn multi() -> &'static MultiProgress {
  static MULTI: OnceLock<MultiProgress> = OnceLock::new();
  MULTI.get_or_init(MultiProgress::new)
}

/// Prints a line on stderr without disturbing the animated lines.
pub fn eprint_line(text: &str) {
  multi().suspend(|| eprintln!("{text}"));
}

/// Runs `f`, which writes to the terminal, with the animated lines out of
/// the way.
pub fn suspend<R>(f: impl FnOnce() -> R) -> R {
  multi().suspend(f)
}

struct Background {
  visible: bool,
  /// Key, bar; in the order they were added.
  bars: Vec<(String, ProgressBar)>,
  /// Final lines that came while hidden.
  pending: Vec<String>,
}

fn background() -> &'static Mutex<Background> {
  static BG: OnceLock<Mutex<Background>> = OnceLock::new();
  BG.get_or_init(|| {
    Mutex::new(Background {
      visible: false,
      bars: Vec::new(),
      pending: Vec::new(),
    })
  })
}

fn background_bar(label: &str) -> ProgressBar {
  let pb = ProgressBar::new_spinner();
  let template = if stderr_colors() {
    "{spinner:.cyan} {msg:.dim} {elapsed:.dim}"
  } else {
    "{spinner} {msg} {elapsed}"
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
  pb
}

/// Adds the background line `key`, or changes its text.
pub fn background_set(key: &str, label: &str) {
  if !live() {
    return;
  }
  let mut bg = background().lock().expect("background lines");
  if let Some((_, pb)) = bg.bars.iter().find(|(k, _)| k == key) {
    pb.set_message(label.to_string());
    return;
  }
  let pb = background_bar(label);
  let pb = if bg.visible {
    multi().add(pb)
  } else {
    pb.set_draw_target(indicatif::ProgressDrawTarget::hidden());
    pb
  };
  bg.bars.push((key.to_string(), pb));
}

/// Ends the background line `key` (if any) with a final line, printed now
/// when the lines are on screen and at the next chance otherwise.
pub fn background_finish(key: &str, outcome: Outcome, text: &str) {
  let line = final_line(outcome, text, stderr_colors());
  let mut bg = background().lock().expect("background lines");
  if let Some(i) = bg.bars.iter().position(|(k, _)| k == key) {
    let (_, pb) = bg.bars.remove(i);
    pb.finish_and_clear();
    multi().remove(&pb);
  }
  if bg.visible {
    drop(bg);
    eprint_line(&line);
  } else {
    bg.pending.push(line);
  }
}

/// Puts the background lines on screen (chook is busy now) and prints the
/// final lines that came while they were hidden.
pub fn background_show() {
  let mut bg = background().lock().expect("background lines");
  if bg.visible {
    return;
  }
  bg.visible = true;
  let pending = std::mem::take(&mut bg.pending);
  for line in pending {
    multi().suspend(|| eprintln!("{line}"));
  }
  for (_, pb) in &bg.bars {
    multi().add(pb.clone());
  }
}

/// Takes the background lines off the screen (an answer streams in, or
/// chook waits for input).
pub fn background_hide() {
  let mut bg = background().lock().expect("background lines");
  if !bg.visible {
    return;
  }
  bg.visible = false;
  for (_, pb) in &bg.bars {
    multi().remove(pb);
  }
}

/// Prints the final lines that came while hidden, e.g. before the next
/// input prompt, without showing the running ones.
pub fn background_flush() {
  let pending = {
    let mut bg = background().lock().expect("background lines");
    std::mem::take(&mut bg.pending)
  };
  for line in pending {
    eprint_line(&line);
  }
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
    background_show();
    let pb = multi().add(ProgressBar::new_spinner());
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
      multi().remove(&pb);
      // The answer streams in next: nothing may draw over it.
      background_hide();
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
    let pb = multi().add(ProgressBar::new_spinner());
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
      multi().remove(&pb);
    }
    eprint_line(&final_line(outcome, text, stderr_colors()));
  }

  pub fn done(self, summary: &str) {
    self.finish(Outcome::Done, summary);
  }

  pub fn fail(self, error: &str) {
    self.finish(Outcome::Failed, error);
  }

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
      multi().remove(&pb);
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
