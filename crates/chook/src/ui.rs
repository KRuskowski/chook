//! How chook's own lines look on a terminal.
//!
//! Everything keeps one column free on both sides and is wrapped to the
//! terminal width (see [`crate::wrap`]). Blocks are marked and separated
//! by a blank line, like this:
//!
//! ```text
//!  › what is in src?               your message, echoed (dim)
//!
//!  ● list src                      a tool call
//!    ⎿ 12 entries                  and its result (dim)
//!
//!  ● There are twelve files …      the answer
//!  gemini · 812→96 tokens · 1.2s   the footer (dim)
//! ```
//!
//! When the stream in question is not a terminal, lines are printed as
//! they always were: no margins, no markers, no colour.

use std::io::IsTerminal;
use std::sync::atomic::{AtomicBool, Ordering};

use anstyle::{Reset, Style};

use crate::chat::{stderr_colors, stdout_colors};
use crate::theme;
use crate::wrap;

/// Marks an answer and a tool call.
pub const BULLET: &str = "●";
/// Marks the result of a tool call.
pub const RESULT: &str = "⎿";
/// Marks the user's own message.
pub const PROMPT: &str = "›";

/// Width of the terminal in columns (at least [`wrap::MIN_COLUMNS`]).
pub fn columns() -> usize {
  crossterm::terminal::size()
    .map(|(c, _)| usize::from(c))
    .unwrap_or(80)
    .max(wrap::MIN_COLUMNS)
}

/// Height of the terminal in rows.
pub fn rows() -> usize {
  crossterm::terminal::size()
    .map(|(_, r)| usize::from(r))
    .unwrap_or(24)
    .max(8)
}

pub fn stdout_layout() -> bool {
  std::io::stdout().is_terminal()
}

pub fn stderr_layout() -> bool {
  std::io::stderr().is_terminal()
}

/// True when the last line on the terminal is blank (or nothing was
/// written yet, so no blank line is needed either).
static GAP: AtomicBool = AtomicBool::new(true);

/// A blank line before the next block, unless there is one already.
pub fn gap() {
  if stderr_layout() && !GAP.swap(true, Ordering::Relaxed) {
    eprintln!();
  }
}

/// Notes that something visible was written since the last [`gap`].
pub fn wrote() {
  GAP.store(false, Ordering::Relaxed);
}

/// Whether the last line is blank, to put back with [`set_gap_state`]
/// after writing somewhere else (a helper's view).
pub fn gap_state() -> bool {
  GAP.load(Ordering::Relaxed)
}

pub fn set_gap_state(blank: bool) {
  GAP.store(blank, Ordering::Relaxed);
}

/// `text` in `style`, or plain without colours.
pub fn paint(style: Style, text: &str, colors: bool) -> String {
  if colors {
    format!("{style}{text}{Reset}")
  } else {
    text.to_string()
  }
}

/// Prints `text` (which may contain colour codes) to stderr: laid out on a
/// terminal, otherwise unchanged.
pub fn eprint_text(text: &str) {
  if stderr_layout() {
    let colors = stderr_colors();
    eprint!("{}", wrap::block(text, "", "", columns(), colors));
    wrote();
  } else {
    eprintln!("{}", wrap::strip_ansi(text));
  }
}

/// A status line on stderr in `style`.
pub fn eline(style: Style, text: &str) {
  eprint_text(&paint(style, text, stderr_colors()));
}

/// Prints `text` to stdout: laid out on a terminal (continuation lines
/// indented by `hang`), otherwise unchanged and without colour.
pub fn print_text(text: &str, hang: &str) {
  if stdout_layout() {
    let colors = stdout_colors();
    print!("{}", wrap::block(text, "", hang, columns(), colors));
    wrote();
  } else {
    println!("{}", wrap::strip_ansi(text));
  }
}

/// Echoes a message the user sent, above the answer: `› text`, dim.
pub fn echo(text: &str) {
  if !stdout_layout() {
    return;
  }
  gap();
  let colors = stdout_colors();
  let dim = theme::current().dim;
  let marker = paint(dim, &format!("{PROMPT} "), colors);
  print!(
    "{}",
    wrap::block(&paint(dim, text, colors), &marker, "  ", columns(), colors)
  );
  wrote();
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn paint_only_with_colours() {
    let bold = Style::new().bold();
    assert_eq!(paint(bold, "x", false), "x");
    assert_eq!(paint(bold, "x", true), format!("{bold}x{Reset}"));
  }
}
