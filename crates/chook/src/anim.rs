//! Terminal animations.
//!
//! - [`Spinner`]: shown while waiting for a model. A rotating glyph, a silly
//!   verb with a highlight sweeping across it, what we are waiting for, an
//!   optional note, and the elapsed time. On long waits the verb changes.
//! - [`Task`]: one line per piece of work chook does itself (e.g. an agent
//!   reading a file). Animated while running, then replaced by its final
//!   form: on a terminal `● title` with the outcome in the bullet's colour
//!   and an optional `⎿ detail` line below; otherwise the plain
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
use crate::ui::{self, BULLET, RESULT};
use crate::verbs;
use crate::wrap;

pub const FRAMES: &[&str] = &["◜", "◠", "◝", "◞", "◡", "◟"];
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

/// Set while a helper's view covers the screen: nothing here draws.
static PAUSED: AtomicBool = AtomicBool::new(false);

/// Stops all drawing (a helper's view takes the screen): the animated
/// lines are wiped and keep ticking without being drawn, and final lines
/// wait for [`resume`].
pub fn pause() {
  if PAUSED.swap(true, Ordering::SeqCst) {
    return;
  }
  let _ = multi().clear();
  multi().set_draw_target(indicatif::ProgressDrawTarget::hidden());
}

/// Draws again after [`pause`], at the cursor.
pub fn resume() {
  if !PAUSED.swap(false, Ordering::SeqCst) {
    return;
  }
  multi().set_draw_target(indicatif::ProgressDrawTarget::stderr());
}

/// True between [`pause`] and [`resume`].
pub fn paused() -> bool {
  PAUSED.load(Ordering::SeqCst)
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

/// A background line, not drawn anywhere yet. A new bar draws itself on
/// stderr as soon as its message is set, outside the [`MultiProgress`],
/// which would leave a stray copy of the line on the screen; so it starts
/// hidden and gets its place (and its tick) from [`background_set`].
fn background_bar(label: &str) -> ProgressBar {
  let pb = ProgressBar::with_draw_target(
    None,
    indicatif::ProgressDrawTarget::hidden(),
  );
  let template = if stderr_colors() {
    " {spinner:.cyan} {msg:.dim} {elapsed:.dim}"
  } else {
    " {spinner} {msg} {elapsed}"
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
  let pb = if bg.visible { multi().add(pb) } else { pb };
  pb.enable_steady_tick(TICK);
  bg.bars.push((key.to_string(), pb));
}

/// Ends the background line `key` (if any) with a final line, printed now
/// when the lines are on screen and at the next chance otherwise.
pub fn background_finish(key: &str, outcome: Outcome, text: &str) {
  let line = final_text(outcome, Some(text), None);
  let mut bg = background().lock().expect("background lines");
  if let Some(i) = bg.bars.iter().position(|(k, _)| k == key) {
    let (_, pb) = bg.bars.remove(i);
    pb.finish_and_clear();
    multi().remove(&pb);
  }
  if bg.visible && !paused() {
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
  // Removing a bar does not wipe its line; without this, the lines would
  // stay on the screen, frozen, above the answer that comes next.
  if !bg.bars.is_empty() {
    let _ = multi().clear();
  }
}

/// True when final lines came while the background lines were hidden.
pub fn background_pending() -> bool {
  !background()
    .lock()
    .expect("background lines")
    .pending
    .is_empty()
}

/// Prints the final lines that came while hidden, e.g. before the next
/// input prompt, without showing the running ones. Each is a block of its
/// own, like a tool call: a blank line comes before it.
pub fn background_flush() {
  let pending = {
    let mut bg = background().lock().expect("background lines");
    std::mem::take(&mut bg.pending)
  };
  for line in pending {
    suspend(|| {
      ui::gap();
      eprintln!("{line}");
    });
    ui::wrote();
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
  /// `detail` says what we wait for, e.g. the model name; the time
  /// shown counts from `since` (the start of the turn, so that it goes
  /// on over the turn's rounds instead of starting over at each).
  pub fn start(detail: &str, quiet: bool, since: Instant) -> Spinner {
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
    // Helper lines may be on screen: the blank line goes above them.
    suspend(ui::gap);
    background_show();
    // Otherwise the cursor sits at the end of the spinner's line, a block
    // at the right edge of the window, for as long as chook waits.
    let _ = crossterm::execute!(std::io::stderr(), crossterm::cursor::Hide);
    let pb = multi().add(
      ProgressBar::new_spinner()
        .with_elapsed(Instant::now().saturating_duration_since(since)),
    );
    pb.set_style(
      ProgressStyle::with_template(" {prefix} {msg} {elapsed:.dim}")
        .expect("valid template"),
    );
    let colors = stderr_colors();
    let animate = animations_wanted();
    let fun = crate::fun::enabled();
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
              // Sweep at half the frame rate (a letter every 160 ms),
              // then pause a little before the next sweep.
              let period = len + 8;
              let pos = ((frame / 2) as isize % period) - 2;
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
          let g = if animate && fun {
            crate::fun::pecking(frame, crate::fun::ascii(colors))
          } else if animate {
            FRAMES[frame % FRAMES.len()].to_string()
          } else {
            "◌".to_string()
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
      // The box that takes keys meanwhile draws a cursor of its own.
      if !crate::tui::box_live() {
        let _ = crossterm::execute!(std::io::stderr(), crossterm::cursor::Show);
      }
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

/// Most lines of live output under a running task (a command).
pub const TAIL_LINES: usize = 3;

/// A line for one piece of work, animated while it runs.
pub struct Task {
  pb: Option<ProgressBar>,
  /// Lines of live output under it, dim.
  tail: Vec<ProgressBar>,
  finished: bool,
}

impl Task {
  /// A new block, e.g. a tool call.
  pub fn start(label: &str) -> Task {
    Task::begin(label, false)
  }

  /// A step under the block before, e.g. writing an approved change. Its
  /// final line has no title, only the detail.
  pub fn step(label: &str) -> Task {
    Task::begin(label, true)
  }

  fn begin(label: &str, step: bool) -> Task {
    if !live() {
      return Task {
        pb: None,
        tail: Vec::new(),
        finished: false,
      };
    }
    if !step {
      // Helper lines may be on screen; a newline written past them would
      // leave a copy of them behind.
      suspend(ui::gap);
    }
    let pb = multi().add(ProgressBar::new_spinner());
    let colors = stderr_colors();
    let template = match (colors, step) {
      (true, false) => " {spinner:.cyan} {msg:.dim}",
      (true, true) => "   {spinner:.cyan} {msg:.dim}",
      (false, false) => " {spinner} {msg}",
      (false, true) => "   {spinner} {msg}",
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
    let room = ui::columns().saturating_sub(8);
    pb.set_message(wrap::truncate(label, room));
    pb.enable_steady_tick(TICK);
    Task {
      pb: Some(pb),
      tail: Vec::new(),
      finished: false,
    }
  }

  /// Changes the animated line's text.
  pub fn set_label(&self, label: &str) {
    if let Some(pb) = &self.pb {
      let room = ui::columns().saturating_sub(8);
      pb.set_message(wrap::truncate(label, room));
    }
  }

  /// Shows `lines` (the last lines a command printed) under the line,
  /// at most [`TAIL_LINES`] of them, fewer on a short terminal.
  pub fn set_tail(&mut self, lines: &[String]) {
    let Some(pb) = &self.pb else { return };
    if paused() {
      return;
    }
    let rows = crossterm::terminal::size().map_or(24, |(_, r)| r as usize);
    let room = if rows < 16 { 1 } else { TAIL_LINES };
    let lines = &lines[lines.len().saturating_sub(room)..];
    while self.tail.len() > lines.len() {
      if let Some(bar) = self.tail.pop() {
        bar.finish_and_clear();
        multi().remove(&bar);
      }
    }
    let colors = stderr_colors();
    let width = ui::columns().saturating_sub(8);
    for (i, line) in lines.iter().enumerate() {
      if i == self.tail.len() {
        let after = self.tail.last().unwrap_or(pb).clone();
        let bar = multi().insert_after(
          &after,
          ProgressBar::with_draw_target(
            None,
            indicatif::ProgressDrawTarget::hidden(),
          ),
        );
        let template = if colors {
          "     {msg:.dim}"
        } else {
          "     {msg}"
        };
        bar.set_style(
          ProgressStyle::with_template(template).expect("valid template"),
        );
        self.tail.push(bar);
      }
      let text = wrap::truncate(&line.replace('\t', "  "), width);
      self.tail[i].set_message(text);
      self.tail[i].tick();
    }
  }

  fn clear_tail(&mut self) {
    for bar in self.tail.drain(..) {
      bar.finish_and_clear();
      multi().remove(&bar);
    }
  }

  /// Replaces the animated line with its final form: `title`, and
  /// `detail` below it on a terminal (after a colon otherwise, unless the
  /// work succeeded).
  pub fn finish(
    mut self,
    outcome: Outcome,
    title: Option<&str>,
    detail: Option<&str>,
  ) {
    self.finished = true;
    self.clear_tail();
    if let Some(pb) = self.pb.take() {
      pb.finish_and_clear();
      multi().remove(&pb);
    }
    eprint_line(&final_text(outcome, title, detail));
  }

  pub fn done(self, summary: &str) {
    self.finish(Outcome::Done, Some(summary), None);
  }

  pub fn fail(self, error: &str) {
    self.finish(Outcome::Failed, Some(error), None);
  }
}

/// The final line(s) of a piece of work, for stderr: laid out on a
/// terminal, plain otherwise. Without the last line break.
pub fn final_text(
  outcome: Outcome,
  title: Option<&str>,
  detail: Option<&str>,
) -> String {
  if ui::stderr_layout() {
    ui::wrote();
    let text =
      final_lines(outcome, title, detail, ui::columns(), stderr_colors());
    text.trim_end_matches('\n').to_string()
  } else {
    final_line(outcome, &plain_text(outcome, title, detail))
  }
}

/// The final line of a piece of work without a terminal (see
/// [`final_line`]).
pub fn plain_lines(
  outcome: Outcome,
  title: Option<&str>,
  detail: Option<&str>,
) -> String {
  final_line(outcome, &plain_text(outcome, title, detail))
}

/// The text of a final line where there is no room for a detail line.
fn plain_text(
  outcome: Outcome,
  title: Option<&str>,
  detail: Option<&str>,
) -> String {
  match (title, detail) {
    (Some(t), Some(d)) if outcome != Outcome::Done => format!("{t}: {d}"),
    (Some(t), _) => t.to_string(),
    (None, Some(d)) => d.to_string(),
    (None, None) => String::new(),
  }
}

impl Drop for Task {
  fn drop(&mut self) {
    self.clear_tail();
    if !self.finished
      && let Some(pb) = self.pb.take()
    {
      pb.finish_and_clear();
      multi().remove(&pb);
    }
  }
}

/// The final line where stderr is not a terminal: `✓ text`, `✗ text` or
/// `– text`.
pub fn final_line(outcome: Outcome, text: &str) -> String {
  let mark = match outcome {
    Outcome::Done => "✓",
    Outcome::Failed => "✗",
    Outcome::Skipped => "–",
  };
  format!("{mark} {text}")
}

/// The final lines on a terminal `columns` wide: `● title`, the bullet in
/// the colour of the outcome, and `⎿ detail` below.
pub fn final_lines(
  outcome: Outcome,
  title: Option<&str>,
  detail: Option<&str>,
  columns: usize,
  colors: bool,
) -> String {
  let th = theme::current();
  let (mark_style, title_style, detail_style) = match outcome {
    Outcome::Done => (th.diff_added, Style::new(), th.dim),
    Outcome::Failed => (th.diff_removed, Style::new(), th.diff_removed),
    Outcome::Skipped => (th.dim, th.dim, th.dim),
  };
  let mut out = String::new();
  if let Some(title) = title {
    let marker = ui::paint(mark_style, &format!("{BULLET} "), colors);
    // One line, cut to the terminal (a path in its middle), so that a
    // long command or path does not wrap across the screen. A failure's
    // title is its reason: that wraps, to be read whole.
    let title = if outcome == Outcome::Failed {
      title.to_string()
    } else {
      wrap::truncate_title(title, columns.saturating_sub(4))
    };
    let text = ui::paint(title_style, &title, colors);
    out.push_str(&wrap::block(&text, &marker, "  ", columns, colors));
  }
  if let Some(detail) = detail {
    let marker = format!("  {} ", ui::paint(th.dim, RESULT, colors));
    let text = ui::paint(detail_style, detail, colors);
    out.push_str(&wrap::block(&text, &marker, "    ", columns, colors));
  }
  out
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
  fn plain_final_lines() {
    assert_eq!(final_line(Outcome::Done, "read a.rs"), "✓ read a.rs");
    assert_eq!(final_line(Outcome::Failed, "nope"), "✗ nope");
    assert_eq!(final_line(Outcome::Skipped, "denied"), "– denied");
    let text = |o, t, d| plain_text(o, t, d);
    assert_eq!(
      text(Outcome::Done, Some("read a"), Some("3 lines")),
      "read a"
    );
    assert_eq!(
      text(Outcome::Failed, Some("read a"), Some("no such file")),
      "read a: no such file"
    );
    assert_eq!(
      text(Outcome::Done, None, Some("Edited `a`.")),
      "Edited `a`."
    );
  }

  #[test]
  fn terminal_final_lines() {
    let out = final_lines(
      Outcome::Done,
      Some("read src/main.rs"),
      Some("120 lines"),
      40,
      false,
    );
    assert_eq!(out, " ● read src/main.rs\n   ⎿ 120 lines\n");
    let out = final_lines(
      Outcome::Skipped,
      None,
      Some("calc.py: not applied, declined by the user today"),
      30,
      false,
    );
    assert_eq!(
      out,
      "   ⎿ calc.py: not applied,\n     declined by the user\n     today\n"
    );
    // A long title stays on one line, cut; a failure's reason wraps.
    let long = "read crates/chook-core/src/tools/a/very/deep/folder/calc.rs";
    let out = final_lines(Outcome::Done, Some(long), None, 40, false);
    assert_eq!(out.lines().count(), 1, "{out}");
    assert!(wrap::width(out.trim_end()) < 40, "{out}");
    assert!(out.contains("/calc.rs") && out.contains('…'), "{out}");
    let out = final_lines(Outcome::Failed, Some(long), None, 40, false);
    assert!(out.lines().count() > 1, "{out}");
    let coloured = final_lines(Outcome::Failed, Some("x"), None, 40, true);
    let red = theme::current().diff_removed;
    assert!(
      coloured.contains(&format!("{red}{BULLET} ")),
      "{coloured:?}"
    );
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
