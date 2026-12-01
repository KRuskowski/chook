//! The titles of the transcript's cards and lines (commands, lines of
//! work, changes, approvals), cut to the card's width with an ellipsis
//! ([`crate::elide`]). A title that was cut shows whole on hover and,
//! on a click, opens whole below its line; another click closes it.

use gloomy_core::layout::Direction;
use gloomy_core::layout_engine::measure_height;
use gloomy_core::style::BoxStyle;
use gloomy_core::{MarkdownStyle, Theme, Widget, WidgetBounds};

use crate::elide::{Line, MarkdownLine};
use crate::transcript::Entry;
use crate::ui;

/// The cards are built for a width rounded down to this many pixels, so
/// that a window being resized builds them again only every few pixels
/// (rounded down, the titles still fit).
pub const STEP: f32 = 8.0;

/// `width` rounded down to [`STEP`].
pub fn room(width: f32) -> f32 {
  ((width / STEP).floor() * STEP).max(STEP)
}

/// What a title that was cut reports: hovered, its tooltip; clicked,
/// it opens.
pub fn action(id: u64) -> String {
  format!("title:{id}")
}

/// The entry id of a title's action.
pub fn parse_action(action: &str) -> Option<u64> {
  action.strip_prefix("title:")?.parse().ok()
}

/// `line` at `size` in `width` pixels: a label, or, when it was cut or
/// is open, a row that answers the pointer as [`action`]`(id)`.
pub fn label_row(
  id: u64,
  line: &Line,
  size: f32,
  width: f32,
  open: bool,
  theme: &Theme,
) -> Widget {
  let fitted = line.fit(size, width);
  let mut label = fitted.rich.label(size);
  if let Widget::Label { width: w, .. } = &mut label {
    *w = w.min(width);
  }
  if !fitted.cut && !open {
    return label;
  }
  let h = (size * 1.35).ceil() + 2.0;
  ui::clickable_row(width, h, vec![(0.0, label)], &action(id), false, theme)
}

/// `line` (Markdown) in `width` pixels in `style`: the Markdown widget
/// `body_id`, or, when it was cut or is open, that widget over a
/// hotspot that answers the pointer as [`action`]`(id)` (its links
/// still answer as links).
pub fn markdown_row(
  id: u64,
  body_id: Option<String>,
  line: &MarkdownLine,
  style: MarkdownStyle,
  width: f32,
  open: bool,
  theme: &Theme,
) -> Widget {
  let (source, cut) = line.fit(&style, width);
  let mut md = ui::markdown(body_id, &source, style);
  if !cut && !open {
    return md;
  }
  let h = measure_height(&md, width).ceil();
  if let Widget::Markdown {
    bounds, width: w, ..
  } = &mut md
  {
    *bounds = WidgetBounds {
      x: 0.0,
      y: 0.0,
      width,
      height: h,
    };
    *w = Some(width);
  }
  // The hotspot first: it is drawn under the text, and the text's links
  // are hit first.
  let spot = ui::hotspot(&action(id), 0.0, 0.0, width, h, theme);
  let mut row = ui::container(
    gloomy_core::layout::Layout {
      direction: Direction::None,
      ..Default::default()
    },
    0.0,
    BoxStyle::default(),
    vec![spot, md],
  );
  if let Widget::Container {
    width: w,
    height: hh,
    ..
  } = &mut row
  {
    *w = Some(width);
    *hh = Some(h);
  }
  row
}

/// Escapes `text` so that Markdown shows it as it is.
pub fn plain_markdown(text: &str) -> String {
  let mut out = String::with_capacity(text.len());
  for c in text.chars() {
    if "\\`*_[]<>#|~".contains(c) {
      out.push('\\');
    }
    out.push(c);
  }
  out
}

/// `text` as a code block (a command, whole).
pub fn code_block(text: &str, lang: &str) -> String {
  let f = super::fence(text);
  format!("{f}{lang}\n{text}\n{f}")
}

/// The whole title of `entry` as Markdown, for its tooltip and for the
/// text that opens below the line; None for entries without one.
pub fn whole(entry: &Entry) -> Option<String> {
  match entry {
    Entry::Tool {
      label,
      title,
      detail,
      ..
    } => {
      let mut t = title.clone().unwrap_or_else(|| label.clone());
      if let Some(d) = detail.as_ref().filter(|d| !d.is_empty()) {
        t.push_str(" · ");
        t.push_str(d);
      }
      Some(t)
    }
    Entry::Command { command, cwd, .. } => {
      let mut t = code_block(command.trim_end(), "sh");
      if cwd != "." {
        t.push_str(&format!("\n\nin `{cwd}`"));
      }
      Some(t)
    }
    Entry::Change { title, summary, .. }
    | Entry::Approval { title, summary, .. } => {
      let mut t = plain_markdown(title);
      if !summary.is_empty() {
        t.push_str("\n\n");
        t.push_str(&plain_markdown(summary));
      }
      Some(t)
    }
    Entry::Session { title, .. } => title.as_deref().map(plain_markdown),
    _ => None,
  }
}

/// Whether the card of `entry` depends on the width it is built for
/// (its title is cut to it).
pub fn fits_width(entry: &Entry) -> bool {
  matches!(
    entry,
    Entry::Tool { .. }
      | Entry::Command { .. }
      | Entry::Change { .. }
      | Entry::Approval { .. }
      | Entry::Session { .. }
      | Entry::Recalled { .. }
  )
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn widths_round_down_to_steps() {
    assert_eq!(room(703.9), 696.0);
    assert_eq!(room(704.0), 704.0);
    assert_eq!(room(2.0), STEP);
  }

  #[test]
  fn actions_name_their_entry() {
    assert_eq!(parse_action(&action(42)), Some(42));
    assert_eq!(parse_action("title:x"), None);
    assert_eq!(parse_action("command:toggle:1"), None);
  }

  #[test]
  fn plain_text_stays_plain_in_markdown() {
    assert_eq!(plain_markdown("a_b *c*"), "a\\_b \\*c\\*");
  }
}
