//! How chook's own lines look on a terminal.
//!
//! Everything keeps one column free on both sides and is wrapped to the
//! terminal width (see [`crate::wrap`]). Blocks are marked and separated
//! by a blank line, like this:
//!
//! ```text
//!  › what is in src?               your message, on a tint (see echo)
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

/// Echoes a message the user sent, above the answer, after a blank line
/// (see [`user_block`]).
pub fn echo(text: &str) {
  if !stdout_layout() {
    return;
  }
  gap();
  let look = theme::current().user(theme::Depth::of_terminal());
  print!("{}", user_block(text, columns(), stdout_colors(), &look));
  wrote();
}

/// The user's own message, set apart from everything chook prints: `›`
/// in the accent colour, the text in the theme's foreground, and a tint
/// behind every row of it from margin to margin. Without colour it is
/// the `›` and the text.
pub fn user_block(
  text: &str,
  columns: usize,
  colors: bool,
  look: &theme::UserLook,
) -> String {
  let laid = wrap::block(text, &format!("{PROMPT} "), "  ", columns, false);
  if !colors {
    return laid;
  }
  let width = columns.max(wrap::MIN_COLUMNS) - wrap::MARGIN;
  let mut out = String::new();
  for line in laid.lines() {
    let pad = " ".repeat(width.saturating_sub(wrap::width(line)));
    let (lead, rest) = match line.strip_prefix(&format!(" {PROMPT} ")) {
      Some(rest) => (
        format!(
          "{}{}",
          paint(look.text, " ", true),
          paint(look.marker, &format!("{PROMPT} "), true)
        ),
        rest,
      ),
      None => (String::new(), line),
    };
    out.push_str(&lead);
    out.push_str(&paint(look.text, &format!("{rest}{pad}"), true));
    out.push('\n');
  }
  out
}

#[cfg(test)]
mod tests {
  use super::*;
  use anstyle::Color;

  #[test]
  fn the_users_messages_stand_out() {
    let t = theme::current();
    let rgb = t.user(theme::Depth::Rgb);
    let bg = rgb.background.expect("psychotropic has a tint");
    let block = user_block("check the tests too", 40, true, &rgb);
    let lines: Vec<&str> = block.lines().collect();
    assert_eq!(lines.len(), 1);
    // The mark in the accent colour, the tint across the whole row.
    assert!(
      lines[0].contains(&paint(rgb.marker, &format!("{PROMPT} "), true)),
      "{block:?}"
    );
    assert_eq!(rgb.marker.get_bg_color(), Some(bg));
    assert_eq!(rgb.text.get_bg_color(), Some(bg));
    assert_eq!(wrap::width(lines[0]), 39, "margin to margin: {block:?}");
    assert_eq!(
      wrap::strip_ansi(lines[0]).trim_end(),
      " › check the tests too"
    );
    // Long messages: every row is tinted, the text hangs under itself.
    let long = user_block(&"word ".repeat(20), 40, true, &rgb);
    for line in long.lines() {
      assert_eq!(wrap::width(line), 39, "{line:?}");
      assert!(line.contains(&format!("{}", rgb.text)), "{line:?}");
    }
    assert!(
      wrap::strip_ansi(long.lines().nth(1).unwrap()).starts_with("   word")
    );
    // 256 colours: the nearest of them; 16 colours: no tint, the mark.
    let c256 = t.user(theme::Depth::Ansi256);
    assert!(matches!(c256.background, Some(Color::Ansi256(_))));
    let c16 = t.user(theme::Depth::Ansi16);
    assert_eq!(c16.background, None);
    let block16 = user_block("hi", 40, true, &c16);
    assert!(
      block16.contains(&paint(c16.marker, "› ", true)),
      "{block16:?}"
    );
    // NO_COLOR: the mark and the text, nothing else.
    assert_eq!(user_block("hi", 40, false, &rgb), " › hi\n");
  }

  #[test]
  fn paint_only_with_colours() {
    let bold = Style::new().bold();
    assert_eq!(paint(bold, "x", false), "x");
    assert_eq!(paint(bold, "x", true), format!("{bold}x{Reset}"));
  }
}
