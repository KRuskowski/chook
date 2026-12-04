//! What the input box, the picker and the status line look like: lines of
//! styled text for the region at the bottom of the terminal.

use anstyle::Style;

use super::history::History;
use super::input::Input;
use super::menu::Menu;
use super::picker::Picker;
use crate::models::Tier;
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
/// Most rows of the list of commands (or values) under the box.
const MAX_MENU: usize = 8;
/// Most picker rows.
const MAX_ITEMS: usize = 10;

const PLACEHOLDER: &str = "Ask anything · /help for commands";
/// While the model works.
const BUSY_PLACEHOLDER: &str =
  "Type ahead · Enter queues it for the model's next step";
/// Most queued messages listed above the box; more are counted.
const MAX_QUEUED: usize = 3;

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
  pub fn box_width(&self) -> usize {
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

  /// `segments` as one row of `width` columns: cut to fit and padded,
  /// each in its style, all on the row's background when it has one.
  pub fn segments(&self, row: &Row, width: usize) -> String {
    let mut out = String::new();
    let mut used = 0;
    let bg = row.background.filter(|_| self.colors);
    for (style, text) in &row.segments {
      let room = width.saturating_sub(used);
      if room == 0 {
        break;
      }
      let text = if wrap::width(text) > room {
        truncate(text, room)
      } else {
        text.clone()
      };
      used += wrap::width(&text);
      out.push_str(&self.paint(style.bg_color(bg), &text));
    }
    let pad = " ".repeat(width.saturating_sub(used));
    if bg.is_some() {
      out.push_str(&self.paint(Style::new().bg_color(bg), &pad));
    } else {
      out.push_str(&pad);
    }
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
    None => out.push_str(&status.styled(rest, look.colors)),
  }
  out
}

/// The input box with the status line under it. `to` is the helper the
/// text goes to (its view is open): its name is in the top border.
pub fn input(
  look: &Look,
  input: &mut Input,
  history: &History,
  status_line: Option<String>,
  to: Option<&str>,
  chips: &[String],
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
  let title = title.or_else(|| to.map(|name| format!("→ {name}")));
  lines.push(look.top(title.as_deref()));
  // The files that go with the message, one row each, above the text.
  let chip_rows = chip_rows(look, chips);
  let chip_count = chip_rows.len();
  lines.extend(chip_rows);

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
  // The list under the box, as tall as the room allows (with a row
  // for its hint): at least the box's own row and a row to spare stay.
  let menu_room = look.rows.saturating_sub(5 + chip_count).min(MAX_MENU + 1);
  let menu = input
    .menu
    .as_ref()
    .map(|m| menu_rows(look, m, menu_room))
    .unwrap_or_default();
  // Borders, status line, chips, and a row to spare.
  let room = look
    .rows
    .saturating_sub(4 + candidates + menu.len() + chip_count)
    .max(1);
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
      let placeholder = match to {
        Some(name) => format!("Message {name} · Esc back to main"),
        None if input.busy => BUSY_PLACEHOLDER.to_string(),
        None => PLACEHOLDER.to_string(),
      };
      let p = truncate(&placeholder, text_w);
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
    None => (
      1 + chip_count + cur_row - top,
      1 + 2 + PROMPT_W + cur_col.min(text_w),
    ),
  };
  if let Some(c) = &input.completion {
    for (i, cand) in c.candidates.iter().enumerate().take(MAX_CANDIDATES) {
      // A custom command shows what it does.
      let cand = match crate::repl::custom_description(cand) {
        Some(d) => format!("{cand}  {d}"),
        None => cand.clone(),
      };
      let cand = truncate(&cand, look.columns.saturating_sub(8));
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
  lines.extend(menu);
  lines.extend(status_line);
  View {
    lines,
    cursor: Some(cursor),
  }
}

/// The list under the box: a row per command (`› /model  [name]
/// [effort]  switch the model …`) or value, the chosen one highlighted,
/// at most `room` rows with the hint line under them (how to choose,
/// and `/help NAME for details`).
pub fn menu_rows(look: &Look, menu: &Menu, room: usize) -> Vec<String> {
  let t = theme::current();
  let width = look.columns.saturating_sub(4);
  if room < 2 {
    return Vec::new();
  }
  let mut lines = Vec::new();
  if menu.entries.is_empty() {
    let note = menu.note.as_deref().unwrap_or("nothing fits");
    let note = truncate(&format!("  {note}"), width);
    lines.push(format!("  {}", look.paint(t.dim, &note)));
    return lines;
  }
  let shown = (room - 1).min(menu.entries.len());
  let top = menu
    .selected
    .saturating_sub(shown - 1)
    .min(menu.entries.len() - shown);
  let window = &menu.entries[top..top + shown];
  let label_w = window
    .iter()
    .map(|e| wrap::width(&e.label))
    .max()
    .unwrap_or(0)
    .min(width / 3);
  let args_w = window
    .iter()
    .map(|e| wrap::width(&e.args))
    .max()
    .unwrap_or(0)
    .min(width / 4);
  let dots = window.iter().any(|e| e.current);
  let pad =
    |text: &str, w: usize| " ".repeat(w.saturating_sub(wrap::width(text)));
  for (i, e) in window.iter().enumerate() {
    let selected = top + i == menu.selected;
    let mut row = Row {
      background: if selected { t.ui.selection } else { None },
      ..Row::default()
    };
    if selected {
      row.push(t.heading, "› ");
    } else {
      row.push(Style::new(), "  ");
    }
    if e.current {
      row.push(t.ui.current, "● ");
    } else if dots {
      row.push(Style::new(), "  ");
    }
    let label = truncate(&e.label, label_w.max(1));
    let style = if selected {
      Style::new().bold()
    } else {
      Style::new()
    };
    row.push(style, label.clone());
    row.push(Style::new(), format!("{}  ", pad(&label, label_w)));
    if args_w > 0 {
      let args = truncate(&e.args, args_w);
      row.push(t.inline_code, args.clone());
      row.push(Style::new(), format!("{}  ", pad(&args, args_w)));
    }
    // The about is cut so that `(after this turn)` always shows.
    let marker = if e.after_turn {
      "  (after this turn)"
    } else {
      ""
    };
    let used: usize = row.segments.iter().map(|(_, t)| wrap::width(t)).sum();
    let room = width.saturating_sub(used + wrap::width(marker));
    if room > 0 {
      row.push(t.dim, truncate(&e.about, room));
    }
    row.push(t.dim, marker);
    lines.push(format!("  {}", look.segments(&row, width)));
  }
  let mut hint = String::new();
  if menu.entries.len() > shown {
    hint.push_str(&format!("{}/{} · ", menu.selected + 1, menu.entries.len()));
  }
  let enter = match menu.entries.get(menu.selected) {
    Some(e) if e.runs => "run",
    _ => "choose",
  };
  let details = menu
    .help_name()
    .map(|name| format!(" · /help {name} for details"))
    .unwrap_or_default();
  let keys = format!("↑↓ choose · Tab complete · Enter {enter} · Esc close");
  let full = format!("  {hint}{keys}{details}");
  // Narrow: the keys short, so that the help hint still fits.
  let hint = if wrap::width(&full) <= width {
    full
  } else {
    truncate(&format!("  {hint}↑↓ Tab Enter Esc{details}"), width)
  };
  lines.push(format!("  {}", look.paint(t.dim, &hint)));
  lines
}

/// What waits for the model above the box: a row per queued message
/// (`› text`, the mark as on the user's messages, the text dim), commands that wait for the end of the turn marked so, and
/// a line that says when they go and how to edit them. `items` are the
/// text and whether it waits for the end of the turn.
pub fn queued_rows(look: &Look, items: &[(String, bool)]) -> Vec<String> {
  if items.is_empty() {
    return Vec::new();
  }
  let t = theme::current();
  let width = look.columns.saturating_sub(4);
  let mut rows = Vec::new();
  let shown = if items.len() > MAX_QUEUED {
    MAX_QUEUED - 1
  } else {
    items.len()
  };
  for (text, after) in &items[..shown] {
    let first = text.lines().next().unwrap_or_default();
    let more = if text.lines().nth(1).is_some() {
      " …"
    } else {
      ""
    };
    let when = if *after { "  (after this turn)" } else { "" };
    let row = truncate(&format!("{first}{more}{when}"), width - 2);
    // The user's mark, as on their messages; dim text: not sent yet.
    let mark = t.heading.get_fg_color();
    rows.push(format!(
      "  {}{}",
      look.paint(Style::new().fg_color(mark).bold(), "› "),
      look.paint(t.dim, &row)
    ));
  }
  if items.len() > shown {
    let row = format!("+ {} more queued", items.len() - shown);
    rows.push(format!("  {}", look.paint(t.dim, &row)));
  }
  let note = if items.iter().all(|(_, after)| *after) {
    "queued · runs after the current turn · Esc/Up to edit"
  } else {
    "queued · will be sent after the current step · Esc/Up to edit"
  };
  rows.push(format!("  {}", look.paint(t.dim, &truncate(note, width))));
  rows
}

/// Most chip rows in the box; more files are counted on the last.
const MAX_CHIPS: usize = 4;

/// `│ 📎 plot.png · 1280×720 · 1.2 MB · ~1.6k tokens   │`, dim, and the
/// hint how to remove them on the last.
fn chip_rows(look: &Look, chips: &[String]) -> Vec<String> {
  if chips.is_empty() {
    return Vec::new();
  }
  let t = theme::current();
  let inner = look.inner();
  let shown = if chips.len() > MAX_CHIPS {
    MAX_CHIPS - 1
  } else {
    chips.len()
  };
  let mut rows = Vec::new();
  for chip in &chips[..shown] {
    let text = truncate(&format!("+ {chip}"), inner);
    let w = wrap::width(&text);
    rows.push(look.row(&look.paint(t.inline_code, &text), w));
  }
  if chips.len() > shown {
    let text = format!("+ {} more files", chips.len() - shown);
    let w = wrap::width(&text);
    rows.push(look.row(&look.paint(t.inline_code, &text), w));
  }
  let hint = truncate("Backspace in the empty box removes the last", inner);
  let w = wrap::width(&hint);
  rows.push(look.row(&look.paint(t.dim, &hint), w));
  rows
}

/// The box while chook prints: inactive, with a dim `…`.
pub fn idle(
  look: &Look,
  status_line: Option<String>,
  to: Option<&str>,
) -> View {
  let t = theme::current();
  let title = to.map(|name| format!("→ {name}"));
  let mut lines = vec![look.top(title.as_deref())];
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

/// One row of a list: styled pieces of text, and the background of the
/// highlighted row.
#[derive(Debug, Default)]
pub struct Row {
  pub segments: Vec<(Style, String)>,
  pub background: Option<anstyle::Color>,
}

impl Row {
  pub fn push(&mut self, style: Style, text: impl Into<String>) {
    self.segments.push((style, text.into()));
  }
}

/// Width of the tier column in `/model`: `frontier`.
const TIER_W: usize = 8;
/// Width of the effort column in `/model`: `▂▄▆█ xhigh`.
const METER_W: usize = 10;

/// One row of the picker: the cursor, the `●` of the item in use, the
/// name (padded to `name_w`), then for models the tier badge and effort
/// meter, and the description, dim.
pub fn picker_row(
  item: &super::picker::Item,
  current: bool,
  selected: bool,
  models: bool,
  name_w: usize,
) -> Row {
  let t = theme::current();
  let ui = &t.ui;
  let mut row = Row {
    background: if selected { ui.selection } else { None },
    ..Row::default()
  };
  let pad =
    |text: &str, w: usize| " ".repeat(w.saturating_sub(wrap::width(text)));
  if selected {
    row.push(t.heading, "❯ ");
  } else {
    row.push(Style::new(), "  ");
  }
  if let Some(dot) = item.dot {
    row.push(super::panel::dot_style(dot, t), "● ");
  } else if current {
    row.push(ui.current, "● ");
  } else {
    row.push(Style::new(), "  ");
  }
  let name = truncate(&item.name, name_w.max(1));
  let name_style = if current {
    Style::new().bold()
  } else {
    Style::new()
  };
  row.push(name_style, name.clone());
  row.push(Style::new(), format!("{}  ", pad(&name, name_w)));
  if models {
    let (style, badge) = match item.tier {
      Some(tier @ Tier::Light) => (ui.tier_light, tier.badge()),
      Some(tier @ Tier::Standard) => (ui.tier_standard, tier.badge()),
      Some(tier @ Tier::Frontier) => (ui.tier_frontier, tier.badge()),
      None => (t.dim, "–"),
    };
    row.push(style, badge);
    row.push(Style::new(), format!("{}  ", pad(badge, TIER_W)));
    let meter = match item.effort() {
      Some(e) => (crate::theme::effort_style(e, t), e.meter()),
      None => (t.dim, "–".to_string()),
    };
    row.push(meter.0, meter.1.clone());
    row.push(Style::new(), format!("{}  ", pad(&meter.1, METER_W)));
  }
  if !item.about.is_empty() {
    row.push(t.dim, item.about.clone());
  }
  row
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
    (look.paint(t.inline_code, &filter), filter_w)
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
      let is_current = p.current.as_deref() == Some(item.id.as_str());
      let row = picker_row(item, is_current, m == selected, p.models, name_w);
      lines.push(look.row(&look.segments(&row, inner), inner));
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
  use anstyle::Reset;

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
  fn queued_messages_are_listed_with_when_they_go() {
    assert!(queued_rows(&look(60), &[]).is_empty());
    let items = vec![
      ("check the size too\nand the date".to_string(), false),
      ("/compact".to_string(), true),
    ];
    let rows: Vec<String> = queued_rows(&look(80), &items)
      .iter()
      .map(|l| crate::wrap::strip_ansi(l))
      .collect();
    assert_eq!(rows[0], "  › check the size too …");
    assert_eq!(rows[1], "  › /compact  (after this turn)");
    assert!(rows[2].contains("after the current step · Esc/Up to edit"));
    let many: Vec<(String, bool)> =
      (0..5).map(|i| (format!("m{i}"), false)).collect();
    let rows = queued_rows(&look(60), &many);
    assert_eq!(rows.len(), 4, "two, a count and the note: {rows:#?}");
    assert!(crate::wrap::strip_ansi(&rows[2]).contains("+ 3 more queued"));
    let mut input = Input::new("");
    input.busy = true;
    let v =
      super::input(&look(70), &mut input, &History::default(), None, None, &[]);
    let box_row = crate::wrap::strip_ansi(&v.lines[1]);
    assert!(
      box_row.contains("Type ahead · Enter queues it"),
      "{box_row}"
    );
  }

  #[test]
  fn chips_sit_above_the_text_and_the_cursor_follows() {
    let mut input = Input::new("hi");
    let chips = vec![
      "plot.png · 64×32 · 2 KB · ~6 tokens".to_string(),
      "notes.md · 3 lines · 40 B · ~30 tokens".to_string(),
    ];
    let v = super::input(
      &look(50),
      &mut input,
      &History::default(),
      None,
      None,
      &chips,
    );
    let plain: Vec<String> =
      v.lines.iter().map(|l| crate::wrap::strip_ansi(l)).collect();
    assert!(plain[1].contains("+ plot.png · 64×32"), "{plain:#?}");
    assert!(plain[2].contains("+ notes.md · 3 lines"), "{plain:#?}");
    assert!(
      plain[3].contains("Backspace in the empty box"),
      "{plain:#?}"
    );
    assert!(plain[4].contains("> hi"), "{plain:#?}");
    // The cursor is on the text row, after the chips.
    assert_eq!(v.cursor.unwrap().0, 4);
    // Many files: the last chip row counts the rest.
    let many: Vec<String> = (0..7).map(|i| format!("f{i}.txt")).collect();
    let v = super::input(
      &look(50),
      &mut Input::new(""),
      &History::default(),
      None,
      None,
      &many,
    );
    let plain: Vec<String> =
      v.lines.iter().map(|l| crate::wrap::strip_ansi(l)).collect();
    assert!(plain[4].contains("+ 4 more files"), "{plain:#?}");
    assert!(plain.iter().all(|l| !l.contains("f3.txt")));
  }

  #[test]
  fn empty_box_shows_the_placeholder() {
    let mut input = Input::new("");
    let chat = Status {
      mode: "chat".into(),
      ..Status::default()
    };
    let status = status_line(&look(50), None, &chat, None);
    let v = super::input(
      &look(50),
      &mut input,
      &History::default(),
      Some(status),
      None,
      &[],
    );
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
      None,
      &[],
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
  fn talking_to_a_helper_shows_its_name() {
    let mut input = Input::new("");
    let v = super::input(
      &look(50),
      &mut input,
      &History::default(),
      None,
      Some("login"),
      &[],
    );
    assert_eq!(
      v.lines,
      [
        " ╭─ → login ────────────────────────────────────╮",
        " │ > Message login · Esc back to main           │",
        " ╰──────────────────────────────────────────────╯",
      ]
    );
    assert_layout(&v, 50);
    let idle = super::idle(&look(50), None, Some("login"));
    assert_eq!(idle.lines[0], v.lines[0]);
    // Searching the history wins the border.
    input.search = Some(crate::tui::input::Search {
      query: "x".into(),
      found: None,
      saved: Default::default(),
    });
    let v = super::input(
      &look(50),
      &mut input,
      &History::default(),
      None,
      Some("login"),
      &[],
    );
    assert!(v.lines[0].contains("search history"), "{:?}", v.lines[0]);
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
        " │     gpt-oss                        │",
        " │ ❯ ● gemini                         │",
        " │     mistral-small                  │",
        " ╰─ ↑↓ choose · Enter select · Esc … ─╯",
        "  status",
      ]
    );
    assert_layout(&v, 40);
  }

  #[test]
  fn model_rows_have_tier_meter_and_price_columns() {
    use crate::effort::Effort::*;
    use crate::models::Tier;
    let mut p = Picker::new("Select a model", "models", Some("gemini-pro"));
    p.models = true;
    p.label = Some("↑↓ model · ←→ effort · Enter select · Esc cancel".into());
    p.set_items(vec![
      Item::new("gemini-pro", "").with_model(
        Some(Tier::Frontier),
        vec![Low, Medium, High],
        Some(High),
      ),
      Item::new("opus", "$4/$20").with_model(
        Some(Tier::Frontier),
        vec![Low, Medium, High, XHigh, Max],
        Some(XHigh),
      ),
      Item::new("haiku", "$0.10/$0.50").with_model(
        Some(Tier::Light),
        vec![Low, Max],
        Some(Low),
      ),
      Item::new("llama", "").with_model(Some(Tier::Standard), vec![], None),
      Item::new("mystery", ""),
    ]);
    let v = super::picker(&look(66), &mut p, 0, None);
    assert_eq!(
      v.lines[2..7],
      [
        " │ ❯ ● gemini-pro  frontier  ▂▄▆ high                           │",
        " │     opus        frontier  ▂▄▆█ xhigh  $4/$20                 │",
        " │     haiku       light     ▂ low       $0.10/$0.50            │",
        " │     llama       std       –                                  │",
        " │     mystery     –         –                                  │",
      ]
    );
    assert!(v.lines[7].contains("↑↓ model · ←→ effort"), "{:?}", v.lines);
    assert_layout(&v, 66);
    // ←→ change the meter of the highlighted row in place.
    p.key(crossterm::event::KeyEvent::new(
      crossterm::event::KeyCode::Left,
      crossterm::event::KeyModifiers::NONE,
    ));
    let v = super::picker(&look(66), &mut p, 0, None);
    assert!(v.lines[2].contains("▂▄ medium "), "{:?}", v.lines[2]);
  }

  #[test]
  fn picker_colours_come_from_the_theme() {
    use crate::effort::Effort::*;
    use crate::models::Tier;
    let t = theme::current();
    let mut p = Picker::new("Select a model", "models", Some("pro"));
    p.models = true;
    p.set_items(vec![
      Item::new("pro", "").with_model(
        Some(Tier::Frontier),
        vec![High],
        Some(High),
      ),
      Item::new("haiku", "$0.10/$0.50").with_model(
        Some(Tier::Light),
        vec![Max],
        Some(Max),
      ),
      Item::new("llama", "").with_model(Some(Tier::Standard), vec![], None),
    ]);
    p.filter.clear();
    let colored = Look {
      columns: 66,
      rows: 24,
      colors: true,
    };
    let v = super::picker(&colored, &mut p, 0, None);
    let bg = t.ui.selection;
    assert!(bg.is_some(), "psychotropic has a selection colour");
    let on = |s: anstyle::Style| s.bg_color(bg);
    let paint = |s: anstyle::Style, text: &str| format!("{s}{text}{}", Reset);
    let selected = &v.lines[2];
    assert!(
      selected.contains(&paint(on(t.heading), "❯ ")),
      "{selected:?}"
    );
    assert!(selected.contains(&paint(on(t.ui.current), "● ")));
    assert!(selected.contains(&paint(on(Style::new().bold()), "pro")));
    assert!(selected.contains(&paint(on(t.ui.tier_frontier), "frontier")));
    assert!(selected.contains(&paint(on(t.ui.effort[2]), "▂▄▆ high")));
    let other = &v.lines[3];
    assert!(!other.contains("48;2"), "no background: {other:?}");
    assert!(other.contains(&paint(t.ui.tier_light, "light")));
    assert!(other.contains(&paint(t.ui.effort[4], "▂▄▆█ max")));
    assert!(other.contains(&paint(t.dim, "$0.10/$0.50")));
    assert!(v.lines[4].contains(&paint(t.ui.tier_standard, "std")));
    assert!(v.lines[4].contains(&paint(t.dim, "–")));
    assert!(v.lines[0].contains(&paint(t.heading, "Select a model")));
    // The typed filter is khaki.
    p.filter = "pro".into();
    let v = super::picker(&colored, &mut p, 0, None);
    assert!(v.lines[1].contains(&paint(t.inline_code, "pro")), "{v:?}");
    // Without colour: the same text, no escapes at all.
    p.filter.clear();
    let plain = super::picker(&look(66), &mut p, 0, None);
    let v = super::picker(&colored, &mut p, 0, None);
    for (a, b) in plain.lines.iter().zip(&v.lines) {
      assert!(!a.contains('\x1b'));
      assert_eq!(&wrap::strip_ansi(b), a);
    }
  }

  #[test]
  fn status_line_is_coloured_by_part() {
    let t = theme::current();
    let status = Status {
      model: "gemini".into(),
      mode: "yolo".into(),
      ..Status::default()
    };
    let colored = Look {
      columns: 60,
      rows: 24,
      colors: true,
    };
    let line = status_line(&colored, Some("(•>"), &status, None);
    assert!(
      line.contains(&format!("{}gemini{Reset}", t.heading)),
      "{line:?}"
    );
    assert!(line.contains(&format!("{}yolo{Reset}", t.diff_removed.bold())));
    let plain = status_line(&look(60), Some("(o>"), &status, None);
    assert_eq!(plain, "  (o> gemini · yolo");
  }

  #[test]
  fn picker_while_loading() {
    let mut p = Picker::new("Select a model", "models", None);
    let v = super::picker(&look(40), &mut p, 0, None);
    assert!(v.lines[2].contains("◜ loading models…"), "{:?}", v.lines);
  }

  #[test]
  fn the_list_sits_under_the_box_with_its_hint() {
    use crate::tui::menu::{Entry, Menu};
    let entry = |label: &str, args: &str, about: &str| Entry {
      insert: label.into(),
      label: label.into(),
      args: args.into(),
      about: about.into(),
      runs: true,
      ..Entry::default()
    };
    let mut input = Input::new("/mo");
    input.menu = Some(Menu {
      names: true,
      entries: vec![
        entry("/model", "[name] [effort]", "switch the model"),
        Entry {
          after_turn: true,
          ..entry("/models", "", "list the models")
        },
      ],
      ..Menu::default()
    });
    let v = super::input(
      &look(70),
      &mut input,
      &History::default(),
      Some("  status".into()),
      None,
      &[],
    );
    let plain: Vec<String> =
      v.lines.iter().map(|l| crate::wrap::strip_ansi(l)).collect();
    assert!(plain[1].contains("> /mo"), "{plain:#?}");
    assert_eq!(
      plain[3].trim_end(),
      "  › /model   [name] [effort]  switch the model"
    );
    assert_eq!(
      plain[4].trim_end(),
      "    /models                   list the models  (after this turn)"
    );
    assert_eq!(
      plain[5].trim_end(),
      "    ↑↓ Tab Enter Esc · /help model for details"
    );
    let wide = super::input(
      &look(100),
      &mut input,
      &History::default(),
      None,
      None,
      &[],
    );
    let hint = crate::wrap::strip_ansi(&wide.lines[5]);
    assert_eq!(
      hint.trim_end(),
      "    ↑↓ choose · Tab complete · Enter run · Esc close · /help model \
       for details"
    );
    assert_eq!(plain[6], "  status");
    assert_eq!(v.cursor.unwrap().0, 1, "the cursor stays in the box");
    assert_layout(&v, 70);
    // Many rows: a window around the chosen one, counted in the hint.
    let mut m = input.menu.clone().unwrap();
    m.entries = (0..20).map(|i| entry(&format!("/c{i}"), "", "")).collect();
    m.selected = 15;
    let rows = menu_rows(&look(70), &m, 9);
    assert_eq!(rows.len(), 9);
    let rows: Vec<String> =
      rows.iter().map(|l| crate::wrap::strip_ansi(l)).collect();
    assert!(rows[7].contains("› /c15"), "{rows:#?}");
    assert!(rows[8].contains("16/20 ·"), "{rows:#?}");
    // A list still loading says so.
    let loading = Menu {
      note: Some("loading models…".into()),
      ..Menu::default()
    };
    let rows = menu_rows(&look(70), &loading, 9);
    assert!(crate::wrap::strip_ansi(&rows[0]).contains("loading models…"));
  }
}
