//! What the input box, the picker and the status line look like: lines of
//! styled text for the region at the bottom of the terminal.

use anstyle::Style;

use super::history::History;
use super::input::Input;
use super::picker::Picker;
use crate::theme;
use crate::ui::paint;
use crate::wrap::{self, truncate};

/// The box spans the terminal minus a margin on either side; inside it,
/// a border and a space on either side, then the prompt.
const PROMPT_W: usize = 2;
/// Most text rows shown in the box; longer text scrolls.
const MAX_TEXT_ROWS: usize = 10;
/// Most completion candidates listed under the box.
const MAX_CANDIDATES: usize = 6;
/// Most picker rows.
const MAX_ITEMS: usize = 10;

const PLACEHOLDER: &str = "Ask anything · /help for commands";

/// Lines to draw, and where the cursor goes (row, column).
#[derive(Debug, Default)]
pub struct View {
  pub lines: Vec<String>,
  pub cursor: Option<(usize, usize)>,
}

pub struct Look {
  pub columns: usize,
  pub rows: usize,
  pub colors: bool,
}

impl Look {
  fn paint(&self, style: Style, text: &str) -> String {
    paint(style, text, self.colors)
  }

  /// Width of the box from border to border.
  fn box_width(&self) -> usize {
    self.columns.max(wrap::MIN_COLUMNS) - 2 * wrap::MARGIN
  }

  /// Width inside the borders and their padding.
  fn inner(&self) -> usize {
    self.box_width() - 4
  }

  fn border(&self) -> Style {
    theme::current().dim
  }

  /// `╭─ title ───╮`
  fn top(&self, title: Option<&str>) -> String {
    self.edge('╭', '╮', title, None)
  }

  /// `╰─ label ───╯`
  fn bottom(&self, label: Option<&str>) -> String {
    self.edge('╰', '╯', None, label)
  }

  fn edge(
    &self,
    left: char,
    right: char,
    title: Option<&str>,
    label: Option<&str>,
  ) -> String {
    let w = self.box_width();
    let b = self.border();
    let mut out = format!(" {}", self.paint(b, &format!("{left}─")));
    let mut used = 2;
    if let Some(text) = title.or(label) {
      let text = truncate(text, w.saturating_sub(6));
      let style = if title.is_some() {
        theme::current().heading
      } else {
        theme::current().dim
      };
      out.push_str(&format!(" {} ", self.paint(style, &text)));
      used += wrap::width(&text) + 2;
    }
    let fill = "─".repeat(w.saturating_sub(used + 1));
    out.push_str(&self.paint(b, &format!("{fill}{right}")));
    out
  }

  /// `│ content   │`; `content` is styled and `width` columns wide.
  fn row(&self, content: &str, width: usize) -> String {
    let b = self.border();
    let pad = " ".repeat(self.inner().saturating_sub(width));
    format!(
      " {} {content}{pad} {}",
      self.paint(b, "│"),
      self.paint(b, "│")
    )
  }
}

/// Something said in place of the status for a while.
#[derive(Debug, Clone, Copy)]
pub enum Hint<'a> {
  /// A note about the last key, e.g. how to leave.
  Note(&'a str),
  /// The mascot's idle chicken fact.
  Fact(&'a str),
}

/// The line under the box: the mascot's face, then the status (or a hint
/// in its place).
pub fn status_line(
  look: &Look,
  face: Option<&str>,
  status: &super::Status,
  hint: Option<Hint>,
) -> String {
  let t = theme::current();
  let room = look.columns.saturating_sub(4);
  let mut out = String::from("  ");
  let mut used = 0;
  if let Some(face) = face {
    out.push_str(&look.paint(t.inline_code, face));
    out.push(' ');
    used = wrap::width(face) + 1;
  }
  let rest = room.saturating_sub(used);
  match hint {
    Some(Hint::Note(hint)) => {
      out.push_str(&look.paint(t.quote, &truncate(hint, rest)))
    }
    Some(Hint::Fact(fact)) => {
      let text = format!("Did you know: {fact}");
      out.push_str(&look.paint(t.dim, &truncate(&text, rest)))
    }
    None => out.push_str(&look.paint(t.dim, &status.line(rest))),
  }
  out
}

/// The input box with the status line under it.
pub fn input(
  look: &Look,
  input: &mut Input,
  history: &History,
  status_line: Option<String>,
) -> View {
  let t = theme::current();
  let text_w = look.inner() - PROMPT_W;
  input.width = text_w;
  let mut lines = Vec::new();
  let searching = input.search.as_ref();
  let title = searching.map(|s| {
    let found = if s.found.is_some() || s.query.is_empty() {
      ""
    } else {
      " (no match)"
    };
    format!("search history: {}{found}", s.query)
  });
  lines.push(look.top(title.as_deref()));

  let shown = crate::tui::textbox::TextBox::new(input.shown(history));
  let (text, (cur_row, cur_col)) = if searching.is_some() {
    let pos = shown.cursor_pos(text_w);
    (&shown, pos)
  } else {
    (&input.text, input.text.cursor_pos(text_w))
  };
  let rows = text.rows(text_w);
  let candidates = input.completion.as_ref().map_or(0, |c| {
    c.candidates.len().min(MAX_CANDIDATES)
      + usize::from(c.candidates.len() > MAX_CANDIDATES)
  });
  // Borders, status line, and a row to spare.
  let room = look.rows.saturating_sub(4 + candidates).max(1);
  let visible = rows.len().min(MAX_TEXT_ROWS).min(room);
  let top = cur_row
    .saturating_sub(visible - 1)
    .min(rows.len() - visible);
  let prompt_style = t.heading;
  for (i, r) in rows.iter().enumerate().skip(top).take(visible) {
    let prompt = if i == 0 {
      look.paint(prompt_style, "> ")
    } else {
      "  ".to_string()
    };
    let row_text = &text.text()[r.clone()];
    let (row_text, w) = if text.is_empty() && searching.is_none() {
      let p = truncate(PLACEHOLDER, text_w);
      let w = wrap::width(&p);
      (look.paint(t.dim, &p), w)
    } else {
      // A space hanging over the edge at a break is not drawn.
      let cut = truncate_plain(row_text, text_w);
      let w = wrap::width(&cut);
      (cut, w)
    };
    lines.push(look.row(&format!("{prompt}{row_text}"), PROMPT_W + w));
  }
  lines.push(look.bottom(None));
  let cursor = match searching {
    Some(s) => {
      // In the title, after the query.
      let title = format!("search history: {}", s.query);
      (0, 1 + 2 + 1 + wrap::width(&title).min(look.box_width() - 6))
    }
    None => (1 + cur_row - top, 1 + 2 + PROMPT_W + cur_col.min(text_w)),
  };
  if let Some(c) = &input.completion {
    for (i, cand) in c.candidates.iter().enumerate().take(MAX_CANDIDATES) {
      let cand = truncate(cand, look.columns.saturating_sub(8));
      let line = if c.index == Some(i) {
        format!("    {} {}", look.paint(t.heading, "›"), cand)
      } else {
        format!("      {}", look.paint(t.dim, &cand))
      };
      lines.push(line);
    }
    if c.candidates.len() > MAX_CANDIDATES {
      let more = c.candidates.len() - MAX_CANDIDATES;
      lines.push(format!(
        "      {}",
        look.paint(t.dim, &format!("… {more} more"))
      ));
    }
  }
  lines.extend(status_line);
  View {
    lines,
    cursor: Some(cursor),
  }
}

/// The box while chook prints: inactive, with a dim `…`.
pub fn idle(look: &Look, status_line: Option<String>) -> View {
  let t = theme::current();
  let mut lines = vec![look.top(None)];
  lines.push(look.row(&format!("  {}", look.paint(t.dim, "…")), 3));
  lines.push(look.bottom(None));
  lines.extend(status_line);
  View {
    lines,
    cursor: None,
  }
}

/// `text` cut to `width` columns without an ellipsis.
fn truncate_plain(text: &str, width: usize) -> String {
  let mut out = String::new();
  let mut used = 0;
  for c in text.chars() {
    let w = unicode_width::UnicodeWidthChar::width(c).unwrap_or(0);
    if used + w > width {
      break;
    }
    out.push(c);
    used += w;
  }
  out
}

/// The picker: a filter line, the matching items, and help in the border.
pub fn picker(
  look: &Look,
  p: &mut Picker,
  frame: usize,
  status_line: Option<String>,
) -> View {
  let t = theme::current();
  let inner = look.inner();
  let mut lines = vec![look.top(Some(&p.title))];
  // The filter line.
  let filter = truncate_plain(&p.filter, inner - PROMPT_W - 1);
  let filter_w = wrap::width(&filter);
  let shown = if filter.is_empty() {
    let hint = truncate(&format!("type to filter {}", p.what), inner - 3);
    let w = wrap::width(&hint);
    (look.paint(t.dim, &hint), w)
  } else {
    (filter.clone(), filter_w)
  };
  lines.push(look.row(
    &format!("{}{}", look.paint(t.heading, "> "), shown.0),
    PROMPT_W + shown.1,
  ));
  let cursor = (1, 1 + 2 + PROMPT_W + filter_w);
  let room = look.rows.saturating_sub(5).clamp(1, MAX_ITEMS);
  let note = |text: &str, style: Style| {
    let text = truncate(text, inner - 2);
    let w = wrap::width(&text);
    look.row(&format!("  {}", look.paint(style, &text)), w + 2)
  };
  let matches = p.matches();
  let mut label = p
    .label
    .clone()
    .unwrap_or_else(|| "↑↓ choose · Enter select · Esc cancel".to_string());
  if p.loading {
    let glyph = crate::anim::FRAMES[frame % crate::anim::FRAMES.len()];
    lines.push(note(&format!("{glyph} loading {}…", p.what), t.dim));
  } else if let Some(e) = &p.error {
    lines.push(note(e, t.diff_removed));
    if p.custom {
      lines.push(note("type a name and press Enter to use it", t.dim));
    }
  } else if matches.is_empty() {
    let text = if p.custom && !p.filter.trim().is_empty() {
      format!("no match · Enter uses “{}”", p.filter.trim())
    } else {
      "no match".to_string()
    };
    lines.push(note(&text, t.dim));
  } else {
    let window = p.window(room);
    let selected = p.selected();
    if matches.len() > room {
      label = format!("{}/{} · {label}", selected + 1, matches.len());
    }
    let name_w = window
      .clone()
      .map(|m| wrap::width(&p.items()[matches[m]].name))
      .max()
      .unwrap_or(0)
      .min(inner / 2);
    for m in window {
      let item = &p.items()[matches[m]];
      let is_current = p.current.as_deref() == Some(item.name.as_str());
      let marker = if m == selected {
        look.paint(t.heading, "❯ ")
      } else {
        "  ".to_string()
      };
      let name = truncate(&item.name, inner - 2);
      let mut w = 2 + wrap::width(&name);
      let mut text = if m == selected {
        look.paint(t.heading, &name)
      } else {
        name.clone()
      };
      let mut extra = Vec::new();
      if is_current {
        extra.push("current".to_string());
      }
      if !item.about.is_empty() {
        extra.push(item.about.clone());
      }
      if !extra.is_empty() {
        let pad = name_w.saturating_sub(wrap::width(&name));
        let room = inner.saturating_sub(w + pad + 2);
        let about = truncate(&extra.join(", "), room);
        if room > 3 {
          text.push_str(&" ".repeat(pad + 2));
          text.push_str(&look.paint(t.dim, &about));
          w += pad + 2 + wrap::width(&about);
        }
      }
      lines.push(look.row(&format!("{marker}{text}"), w));
    }
  }
  lines.push(look.bottom(Some(&label)));
  lines.extend(status_line);
  View {
    lines,
    cursor: Some(cursor),
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::tui::Status;
  use crate::tui::picker::Item;

  fn look(columns: usize) -> Look {
    Look {
      columns,
      rows: 24,
      colors: false,
    }
  }

  fn assert_layout(view: &View, columns: usize) {
    for line in &view.lines {
      assert!(line.starts_with(' '), "{line:?}");
      assert!(wrap::width(line) < columns, "{line:?}");
    }
  }

  #[test]
  fn empty_box_shows_the_placeholder() {
    let mut input = Input::new("");
    let chat = Status {
      mode: "chat".into(),
      ..Status::default()
    };
    let status = status_line(&look(50), None, &chat, None);
    let v =
      super::input(&look(50), &mut input, &History::default(), Some(status));
    assert_eq!(
      v.lines,
      [
        " ╭──────────────────────────────────────────────╮",
        " │ > Ask anything · /help for commands          │",
        " ╰──────────────────────────────────────────────╯",
        "   · chat",
      ]
    );
    assert_eq!(v.cursor, Some((1, 5)));
    assert_layout(&v, 50);
  }

  #[test]
  fn long_text_wraps_inside_the_box() {
    let mut input = Input::new("the quick brown fox jumps over the lazy dog");
    let v = super::input(
      &look(30),
      &mut input,
      &History::default(),
      Some("  ".into()),
    );
    assert_eq!(
      v.lines[1..4],
      [
        " │ > the quick brown fox    │",
        " │   jumps over the lazy    │",
        " │   dog                    │",
      ]
    );
    assert_eq!(v.cursor, Some((3, 8)));
    assert_layout(&v, 30);
  }

  #[test]
  fn status_line_with_the_mascot() {
    let status = Status {
      model: "gemini".into(),
      provider: "work".into(),
      helpers: 2,
      fun: true,
      mode: "chat".into(),
      ..Status::default()
    };
    let line = status_line(&look(60), Some("(o>"), &status, None);
    assert_eq!(line, "  (o> gemini · work · chat · chicks: 2");
    let line = status_line(
      &look(60),
      Some("(o>"),
      &status,
      Some(Hint::Note("hi there")),
    );
    assert_eq!(line, "  (o> hi there");
  }

  #[test]
  fn picker_marks_selection_and_current() {
    let mut p = Picker::new("Select a model", "models", Some("gemini"));
    p.set_items(vec![
      Item::new("gpt-oss", ""),
      Item::new("gemini", ""),
      Item::new("mistral-small", ""),
    ]);
    let v = super::picker(&look(40), &mut p, 0, Some("  status".into()));
    assert_eq!(
      v.lines,
      [
        " ╭─ Select a model ───────────────────╮",
        " │ > type to filter models            │",
        " │   gpt-oss                          │",
        " │ ❯ gemini         current           │",
        " │   mistral-small                    │",
        " ╰─ ↑↓ choose · Enter select · Esc … ─╯",
        "  status",
      ]
    );
    assert_layout(&v, 40);
  }

  #[test]
  fn picker_while_loading() {
    let mut p = Picker::new("Select a model", "models", None);
    let v = super::picker(&look(40), &mut p, 0, None);
    assert!(v.lines[2].contains("◜ loading models…"), "{:?}", v.lines);
  }
}
