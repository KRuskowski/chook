//! The full screen's own parts and what keys and the mouse do with them:
//! the tab bar on top, the conversation pane (the chat's screen, with a
//! scrollback of its own), the tabs' panels, the side pane and the hint
//! bar at the bottom. Nothing here touches the terminal: [`Ui::render`]
//! makes a frame, [`Ui::token`] turns input into [`Effect`]s, so both can
//! be tested without one.

use std::time::{Duration, Instant};

use super::grid::{BOLD, Grid, REVERSE, Rect, Style, UNDERLINE, text_width};
use super::keys::{
  ALT, BUTTON_LEFT, CTRL, Code, Key, Mouse, MouseKind, SHIFT, Token,
};
use super::panels::{self, Ask, Effect, Panels, Role, Sheet, Span, Tab, fit};
use super::scroll::{Pos, Selection, Viewer, split};
use super::vt::Term;

/// Smaller than this, the chat gets the whole window, without the full
/// screen's parts.
pub const MIN_COLS: usize = 40;
pub const MIN_ROWS: usize = 10;
/// From this height on there is a hint bar (when it is on).
const HINT_ROWS: usize = 14;
/// From this width on the side pane can be open.
const SIDE_COLS: usize = 80;
/// Lines one turn of the mouse wheel scrolls.
const WHEEL: isize = 3;
/// Two clicks closer than this are a double click.
const DOUBLE_CLICK: Duration = Duration::from_millis(400);
/// How long a note stays in the hint bar.
pub const TOAST: Duration = Duration::from_secs(4);
/// Between two keys of the hint bar.
const HINT_GAP: usize = 2;

/// What the user chose to see.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Prefs {
  pub side: bool,
  pub hints: bool,
}

impl Default for Prefs {
  fn default() -> Prefs {
    Prefs {
      side: false,
      hints: true,
    }
  }
}

/// Where the parts go on a window of a given size. There are no frames:
/// the tab bar is the first row, the hint bar the last, and the side
/// pane is set off by a dim vertical line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Layout {
  pub top: Option<Rect>,
  /// The chat's screen (a tab's list covers its upper part).
  pub inner: Rect,
  /// The side pane, its line in the first column.
  pub side: Option<Rect>,
  /// The side pane's content.
  pub side_inner: Option<Rect>,
  pub hints: Option<Rect>,
}

pub fn layout(cols: usize, rows: usize, prefs: Prefs) -> Layout {
  let full = Rect::new(0, 0, cols, rows);
  if cols < MIN_COLS || rows < MIN_ROWS {
    return Layout {
      top: None,
      inner: full,
      side: None,
      side_inner: None,
      hints: None,
    };
  }
  let top = Rect::new(0, 0, cols, 1);
  let hints =
    (prefs.hints && rows >= HINT_ROWS).then(|| Rect::new(0, rows - 1, cols, 1));
  let body_h = rows - 1 - usize::from(hints.is_some());
  let body = Rect::new(0, 1, cols, body_h);
  let side_w = (cols / 4).clamp(26, 42);
  let side = (prefs.side && cols >= SIDE_COLS)
    .then(|| Rect::new(cols - side_w, body.y, side_w, body.h));
  // A column of space between the chat and the side pane's line.
  let inner = Rect::new(0, body.y, cols - side.map_or(0, |s| s.w + 1), body.h);
  let side_inner = side.map(|s| Rect::new(s.x + 2, s.y, s.w - 2, s.h));
  Layout {
    top: Some(top),
    inner,
    side,
    side_inner,
    hints,
  }
}

/// What keys do right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
  /// Keys go to the chat (or to the tab's panel).
  Normal,
  /// Keys scroll the conversation.
  Scroll,
  /// Typing the search.
  Search,
  /// After Ctrl+T: keys pick a tab.
  Tabs,
}

/// Where the keys go: the pane on the left (the chat or a tab's list),
/// or the side pane.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Focus {
  Main,
  Side,
}

/// A row of the side pane that the keys can select.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SideItem {
  /// A heading: opens its tab.
  Heading(Tab),
  /// A helper: watches it.
  Helper(usize),
}

/// A key in the hint bar: the key, what it does, and what a click on it
/// does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hint {
  pub key: String,
  pub what: String,
  pub target: Option<Target>,
}

fn hint(key: &str, what: &str) -> Hint {
  Hint {
    key: key.into(),
    what: what.into(),
    target: None,
  }
}

/// What is under the mouse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
  Tab(Tab),
  SideToggle,
  HintsToggle,
  Pill,
  Row(usize),
  Button(usize),
  SideHelper(usize),
  SideTab(Tab),
  Conversation,
  Footer,
}

/// The colours of the parts, from the theme.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
  pub text: Style,
  pub dim: Style,
  pub accent: Style,
  pub good: Style,
  pub bad: Style,
  pub warn: Style,
  pub bold: Style,
  pub selection: Style,
  pub active_tab: Style,
  /// The "new output" button.
  pub pill: Style,
}

impl Palette {
  pub fn new(colors: bool) -> Palette {
    let t = crate::theme::current();
    let s = |st: anstyle::Style| Style::from_anstyle(st, colors);
    let plain =
      |st: anstyle::Style| s(anstyle::Style::new().fg_color(st.get_fg_color()));
    let accent = plain(t.heading);
    let selection = match (colors, t.ui.selection) {
      (true, Some(c)) => s(anstyle::Style::new().bg_color(Some(c))).with(BOLD),
      _ => Style::PLAIN.with(REVERSE),
    };
    Palette {
      text: Style::PLAIN,
      dim: if colors { s(t.dim) } else { Style::PLAIN },
      accent,
      good: plain(t.diff_added),
      bad: plain(t.diff_removed),
      warn: plain(t.inline_code),
      bold: Style::PLAIN.with(BOLD),
      selection,
      active_tab: accent.with(BOLD | UNDERLINE),
      pill: accent.with(REVERSE | BOLD),
    }
  }

  pub fn role(&self, r: Role) -> Style {
    match r {
      Role::Text => self.text,
      Role::Dim => self.dim,
      Role::Accent => self.accent,
      Role::Good => self.good,
      Role::Bad => self.bad,
      Role::Warn => self.warn,
      Role::Bold => self.bold,
    }
  }
}

/// The full screen's state.
pub struct Ui {
  pub cols: usize,
  pub rows: usize,
  pub prefs: Prefs,
  pub tab: Tab,
  pub mode: Mode,
  pub viewer: Viewer,
  pub panels: Panels,
  pub toast: Option<(String, Instant)>,
  pub hover: Option<(usize, usize)>,
  /// The project or folder, for the tab bar.
  pub place: String,
  /// The chat has a list open (`/model`), which takes PgUp and PgDn.
  pub picker: bool,
  pub focus: Focus,
  /// The selected row of the side pane (see [`side_items`]).
  pub side_sel: usize,
  /// chook's version (and commit), dim at the foot of the side pane.
  pub version: String,
  /// The whole conversation is wanted (Home or a search in scroll mode):
  /// the earlier messages of a continued one that are not drawn yet are
  /// asked for (see `crate::past`).
  pub earlier_all: bool,
  pal: Palette,
  hits: Vec<(Rect, Target)>,
  drag: Option<Pos>,
  last_click: Option<(Instant, usize, usize)>,
}

impl Ui {
  pub fn new(cols: usize, rows: usize, prefs: Prefs, colors: bool) -> Ui {
    Ui {
      cols,
      rows,
      prefs,
      tab: Tab::Chat,
      mode: Mode::Normal,
      viewer: Viewer::default(),
      panels: Panels::default(),
      toast: None,
      hover: None,
      place: String::new(),
      picker: false,
      focus: Focus::Main,
      side_sel: 0,
      version: format!("chook {}", crate::version_cmd::VERSION_TEXT),
      earlier_all: false,
      pal: Palette::new(colors),
      hits: Vec::new(),
      drag: None,
      last_click: None,
    }
  }

  pub fn layout(&self) -> Layout {
    layout(self.cols, self.rows, self.prefs)
  }

  /// The size of the chat's screen.
  pub fn inner_size(&self) -> (usize, usize) {
    let l = self.layout();
    (l.inner.w.max(1), l.inner.h.max(1))
  }

  pub fn resize(&mut self, cols: usize, rows: usize) {
    self.cols = cols;
    self.rows = rows;
  }

  pub fn say(&mut self, text: impl Into<String>, now: Instant) {
    self.toast = Some((text.into(), now));
  }

  /// Shows `tab`; what to ask the engine for it.
  pub fn show(&mut self, tab: Tab) -> Vec<Effect> {
    self.focus = Focus::Main;
    if self.tab == tab {
      return Vec::new();
    }
    self.tab = tab;
    self.mode = Mode::Normal;
    self.panels.ask = None;
    self.panels.refresh(tab)
  }

  /// Applies effects that only change the full screen itself; the rest
  /// is for the host.
  pub fn settle(&mut self, effects: Vec<Effect>, now: Instant) -> Vec<Effect> {
    let mut out = Vec::new();
    for e in effects {
      match e {
        Effect::Show(t) => {
          let more = self.show(t);
          out.extend(self.settle(more, now));
        }
        Effect::Toast(t) => self.say(t, now),
        other => out.push(other),
      }
    }
    out
  }

  // ---- Drawing ----

  /// The frame to show, and where the terminal's cursor goes (if it is
  /// shown).
  pub fn render(
    &mut self,
    term: &Term,
    now: Instant,
  ) -> (Grid, Option<(usize, usize)>) {
    self.viewer.sync(term);
    if let Some((_, at)) = &self.toast
      && now.duration_since(*at) > TOAST
    {
      self.toast = None;
    }
    let l = self.layout();
    if l.side.is_none() {
      self.focus = Focus::Main;
    }
    let mut g = Grid::new(self.cols, self.rows);
    self.hits.clear();
    if let Some(top) = l.top {
      self.top_bar(&mut g, top, term);
    }
    let conv_rows = split(term).min(l.inner.h);
    let conv = Rect::new(l.inner.x, l.inner.y, l.inner.w, conv_rows);
    let footer = Rect::new(
      l.inner.x,
      l.inner.y + conv_rows,
      l.inner.w,
      l.inner.h - conv_rows,
    );
    let hints = self.hints();
    // A tab's keys are in the hint bar; those that do not fit there (all
    // of them without one) are shown under the tab's list.
    let in_bar = match l.hints {
      // In the side pane, the tab's keys are not at work.
      _ if self.focus == Focus::Side => usize::MAX,
      Some(h) => buttons_in_bar(&hints, h.w),
      None => 0,
    };
    let mut cursor = None;
    if self.tab == Tab::Chat {
      self.viewer.draw(term, &mut g, l.inner, self.pal.accent);
      self.hits.push((conv, Target::Conversation));
      if self.viewer.following() && term.cursor_visible {
        let (x, y) = term.cursor();
        if x < l.inner.w && y < l.inner.h {
          cursor = Some((l.inner.x + x, l.inner.y + y));
        }
      }
      self.overlays(&mut g, conv);
    } else {
      // The chat's footer stays (the box, the status line).
      let mut v = Viewer::default();
      v.sync(term);
      v.draw(term, &mut g, l.inner, self.pal.accent);
      g.fill(conv, Style::PLAIN);
      let sheet = self.panels.sheet(
        self.tab,
        conv.w.saturating_sub(2),
        conv.h.saturating_sub(2),
      );
      self.draw_sheet(&mut g, conv, &sheet, in_bar);
    }
    self.hits.push((footer, Target::Footer));
    if let (Some(side), Some(inner)) = (l.side, l.side_inner) {
      let style = if self.focus == Focus::Side {
        self.pal.accent
      } else {
        self.pal.dim
      };
      for y in side.y..side.bottom() {
        g.text(side.x, y, "│", style, 1);
      }
      self.side_pane(&mut g, inner);
    }
    if let Some(h) = l.hints {
      self.hint_bar(&mut g, h, hints);
    }
    if let Some((x, y)) = self.hover {
      self.highlight_hover(&mut g, x, y);
    }
    if self.mode != Mode::Normal
      || self.tab != Tab::Chat
      || self.focus == Focus::Side
    {
      cursor = None;
    }
    (g, cursor)
  }

  /// Where the conversation is, while the user looks further up.
  fn scroll_info(&self, term: &Term) -> Option<String> {
    if self.tab != Tab::Chat || self.viewer.following() {
      return None;
    }
    Some(format!(
      "↑ {} of {} lines back",
      self.viewer.offset,
      term.history_len()
    ))
  }

  /// The tab bar: chook and the folder, the tabs as plain words (the
  /// current one underlined in the accent colour), and on the right what
  /// the chat does, how far back the conversation is scrolled, and the
  /// side pane's button.
  fn top_bar(&mut self, g: &mut Grid, r: Rect, term: &Term) {
    let pal = self.pal;
    g.fill(r, pal.text);
    let mut x = r.x;
    let brand = if crate::fun::enabled() {
      " (•> chook "
    } else {
      " chook "
    };
    x += g.text(x, r.y, brand, pal.accent.with(BOLD), r.w);
    if !self.place.is_empty() {
      x += g.text(x, r.y, &format!("{} ", self.place), pal.dim, r.right() - x);
    }
    x += g.text(x, r.y, " ", pal.text, 1);
    let status = self.panels.data.status.as_ref();
    let busy = status.is_some_and(|s| s.busy);
    // The right end; when it does not fit, the least needed part goes
    // first (the number is how much it is needed).
    let mut right: Vec<(String, Style, Option<Target>, u8)> = Vec::new();
    let scroll = self.scroll_info(term);
    if let Some(info) = &scroll {
      right.push((format!("{info}  "), pal.accent, None, 3));
    }
    if busy {
      right.push(("● working  ".into(), pal.accent, None, 2));
    }
    if !self.prefs.hints {
      right.push(("? keys ".into(), pal.dim, Some(Target::HintsToggle), 1));
    }
    let side = if self.prefs.side {
      "◨ side "
    } else {
      "◧ side "
    };
    right.push((side.into(), pal.dim, Some(Target::SideToggle), 4));
    // Room for the tabs' full names first, then at least their letters.
    let full_tabs: usize = self
      .tab_labels(usize::MAX)
      .iter()
      .map(|(_, l)| text_width(l))
      .sum();
    let width = |right: &[(String, Style, Option<Target>, u8)]| {
      right.iter().map(|(t, ..)| text_width(t)).sum::<usize>()
    };
    if scroll.is_some() && x + full_tabs + width(&right) > r.right() {
      right[0].0 = format!("↑ {}/{}  ", self.viewer.offset, term.history_len());
    }
    let too_wide = |right: &[(String, Style, Option<Target>, u8)]| {
      x + width(right) + 8 > r.right()
    };
    while right.len() > 1 && too_wide(&right) {
      if let Some(i) = right.iter().position(|e| e.3 == 3)
        && !right[i].0.contains('/')
      {
        // The short form of the scroll position first.
        right[i].0 =
          format!("↑ {}/{}  ", self.viewer.offset, term.history_len());
        continue;
      }
      let least = (0..right.len()).min_by_key(|&i| right[i].3).unwrap_or(0);
      right.remove(least);
    }
    let right_w: usize = right.iter().map(|(t, ..)| text_width(t)).sum();
    let room = r.right().saturating_sub(x + right_w + 1);
    let labels = self.tab_labels(room);
    for (tab, label) in labels {
      let w = text_width(&label);
      if x + w > r.right().saturating_sub(right_w) {
        break;
      }
      let word = label.trim();
      if tab == self.tab {
        g.text(x + 1, r.y, word, pal.active_tab, w);
      } else {
        g.text(x + 1, r.y, word, pal.dim, w);
      }
      self.hits.push((Rect::new(x, r.y, w, 1), Target::Tab(tab)));
      x += w;
    }
    // The conversation's title, quietly, where it fits.
    let title = status.and_then(|s| s.title.clone()).unwrap_or_default();
    let rx = r.right().saturating_sub(right_w);
    let tw = text_width(&title);
    if !title.is_empty() && x + 4 + tw <= rx && self.tab == Tab::Chat {
      g.text(rx - 2 - tw, r.y, &title, pal.dim, tw);
    }
    let mut rx = rx;
    for (text, style, target, _) in right {
      let w = g.text(rx, r.y, &text, style, r.right() - rx);
      if let Some(t) = target {
        self.hits.push((Rect::new(rx, r.y, w, 1), t));
      }
      rx += w;
    }
  }

  /// The tabs' labels, as long as `room` allows.
  fn tab_labels(&self, room: usize) -> Vec<(Tab, String)> {
    let d = &self.panels.data;
    let running = d
      .helpers
      .iter()
      .filter(|h| {
        matches!(
          h.state,
          chook_protocol::HelperState::Running
            | chook_protocol::HelperState::Queued
        )
      })
      .count();
    let tasks = d
      .status
      .as_ref()
      .map(|s| s.tasks.clone())
      .unwrap_or_default();
    let count = |t: Tab| -> String {
      match t {
        Tab::Agents if running > 0 => format!(" {running}"),
        Tab::Tasks if !tasks.is_empty() => {
          let done = tasks
            .iter()
            .filter(|t| t.state == chook_protocol::TaskState::Done)
            .count();
          format!(" {done}/{}", tasks.len())
        }
        _ => String::new(),
      }
    };
    let make = |f: &dyn Fn(Tab) -> String| -> Vec<(Tab, String)> {
      Tab::ALL.iter().map(|&t| (t, f(t))).collect()
    };
    let width =
      |v: &[(Tab, String)]| v.iter().map(|(_, s)| text_width(s)).sum::<usize>();
    let full = make(&|t| format!(" {}{} ", t.title(), count(t)));
    if width(&full) <= room {
      return full;
    }
    let plain = make(&|t| format!(" {} ", t.title()));
    if width(&plain) <= room {
      return plain;
    }
    let short = make(&|t| format!(" {} ", &t.title()[..3]));
    if width(&short) <= room {
      return short;
    }
    make(&|t| format!(" {} ", t.letter().to_ascii_uppercase()))
  }

  /// The "new output" pill and the search line over the conversation.
  fn overlays(&mut self, g: &mut Grid, conv: Rect) {
    if conv.h == 0 {
      return;
    }
    let pal = self.pal;
    if self.viewer.unseen && !self.viewer.following() {
      let pill = " ↓ new output ";
      let w = text_width(pill);
      if conv.w > w + 2 {
        let x = conv.right() - w - 1;
        let y = conv.bottom() - 1;
        g.text(x, y, pill, pal.pill, w);
        self.hits.insert(0, (Rect::new(x, y, w, 1), Target::Pill));
      }
    }
    if let Some(s) = &self.viewer.search
      && (self.mode == Mode::Search || !s.query.is_empty())
    {
      let y = conv.bottom() - 1;
      let status = self.viewer.search_status().unwrap_or_default();
      let line = format!(" / {}", s.query);
      g.fill(Rect::new(conv.x, y, conv.w.min(40), 1), pal.selection);
      let w = g.text(conv.x, y, &line, pal.selection, conv.w.min(40));
      if self.mode == Mode::Search {
        g.text(conv.x + w, y, " ", pal.selection.with(REVERSE), 1);
      }
      let sx = conv.x + w + 2;
      if sx < conv.right() {
        g.text(sx, y, &status, pal.selection.with(BOLD), conv.right() - sx);
      }
    }
  }

  /// A tab's content: its heading, the list (or a text), and under it
  /// the question that waits, or the tab's keys from the `in_bar`th on
  /// (the hint bar has the others).
  fn draw_sheet(
    &mut self,
    g: &mut Grid,
    area: Rect,
    sheet: &Sheet,
    in_bar: usize,
  ) {
    if area.h < 2 || area.w < 10 {
      return;
    }
    let pal = self.pal;
    let x0 = area.x + 1;
    let w = area.w - 2;
    spans(g, x0, area.y, &sheet.heading, &pal, w);
    // The keys below the list, in rows.
    let mut key_rows: Vec<Vec<(usize, usize)>> = Vec::new();
    let mut x = x0;
    for (i, b) in sheet.buttons.iter().enumerate().skip(in_bar) {
      let bw = text_width(b.key) + 1 + text_width(b.label);
      if key_rows.is_empty() || x + bw > area.right() {
        key_rows.push(Vec::new());
        x = x0;
      }
      key_rows.last_mut().expect("a row").push((i, x));
      x += bw + HINT_GAP;
    }
    let below = if self.panels.ask.is_some() {
      1
    } else {
      key_rows.len().min(2)
    };
    let below = below.min(area.h.saturating_sub(2));
    let list = Rect::new(area.x, area.y + 1, area.w, area.h - 1 - below);
    // Where the list is, at the heading's right end.
    let mut info = String::new();
    if sheet.rows.is_empty() {
      if let Some(e) = &sheet.empty {
        for (i, piece) in
          panels::wrap_text(e, w).iter().take(list.h).enumerate()
        {
          g.text(x0, list.y + i, piece, pal.dim, w);
        }
      }
    } else {
      let start = match sheet.selected {
        Some(sel) if sel >= list.h => sel + 1 - list.h,
        Some(_) => 0,
        None => sheet.scroll,
      };
      // With the focus in the side pane the row stays marked, quietly.
      let focused = self.focus == Focus::Main;
      for (i, row) in sheet.rows.iter().enumerate().skip(start).take(list.h) {
        let y = list.y + i - start;
        if sheet.selected == Some(i) && focused {
          g.fill(Rect::new(list.x, y, list.w, 1), pal.selection);
          spans(g, x0, y, row, &pal, w);
          g.restyle(Rect::new(list.x, y, list.w, 1), |s| Style {
            bg: pal.selection.bg,
            flags: s.flags | pal.selection.flags,
            ..s
          });
        } else if sheet.selected == Some(i) {
          spans(g, x0, y, row, &pal, w);
          g.restyle(Rect::new(list.x, y, list.w, 1), |s| s.with(BOLD));
        } else {
          spans(g, x0, y, row, &pal, w);
        }
        if sheet.selected.is_some() {
          self
            .hits
            .push((Rect::new(list.x, y, list.w, 1), Target::Row(i)));
        }
      }
      if sheet.rows.len() > list.h {
        info = match sheet.selected {
          Some(sel) => format!(" {}/{} ", sel + 1, sheet.rows.len()),
          None => format!(
            " {}-{} of {} ",
            start + 1,
            (start + list.h).min(sheet.rows.len()),
            sheet.rows.len()
          ),
        };
      }
    }
    if !info.is_empty() {
      let mw = text_width(&info);
      g.text(area.right() - mw - 1, area.y, &info, pal.dim, mw);
    }
    if below == 0 {
      return;
    }
    // The question that waits, or the keys.
    let y = area.bottom() - below;
    match &self.panels.ask {
      Some(Ask::Confirm { text, .. }) => {
        let w2 = g.text(x0, y, text, pal.warn.with(BOLD), w);
        g.text(x0 + w2, y, "  y yes · n no", pal.dim, w.saturating_sub(w2));
      }
      Some(Ask::Line { label, text, .. }) => {
        let w2 = g.text(x0, y, &format!("{label}: "), pal.accent, w);
        let w3 = g.text(x0 + w2, y, text, pal.text, w.saturating_sub(w2 + 1));
        g.text(x0 + w2 + w3, y, " ", pal.text.with(REVERSE), 1);
      }
      None => {
        for (row, keys) in key_rows.iter().take(below).enumerate() {
          for &(i, x) in keys {
            let b = &sheet.buttons[i];
            let bw = text_width(b.key) + 1 + text_width(b.label);
            let bw = bw.min(area.right().saturating_sub(x));
            let kw = g.text(x, y + row, b.key, pal.accent.with(BOLD), bw);
            g.text(x + kw + 1, y + row, b.label, pal.dim, bw);
            self
              .hits
              .push((Rect::new(x, y + row, bw, 1), Target::Button(i)));
          }
        }
      }
    }
  }

  /// The overview next to the conversation: the helpers, the task list,
  /// the memory, the context window and the cost. With the focus there,
  /// the selected row (see [`side_items`]) is marked.
  fn side_pane(&mut self, g: &mut Grid, r: Rect) {
    let pal = self.pal;
    let d = self.panels.data.clone();
    let w = r.w;
    let x = r.x;
    let mut y = r.y;
    let end = r.bottom();
    let items = side_items(&d);
    let picked = (self.focus == Focus::Side)
      .then(|| items.get(self.side_sel.min(items.len().saturating_sub(1))))
      .flatten()
      .copied();
    let mark = |g: &mut Grid, y: usize, item: SideItem| {
      if picked == Some(item) {
        let row = Rect::new(r.x.saturating_sub(1), y, r.w + 1, 1);
        g.restyle(row, |s| Style {
          bg: pal.selection.bg,
          flags: s.flags | pal.selection.flags,
          ..s
        });
      }
    };
    let mut heading = |g: &mut Grid, y: &mut usize, text: &str, tab: Tab| {
      if *y < end {
        g.text(x, *y, text, pal.bold, w);
        mark(g, *y, SideItem::Heading(tab));
        self
          .hits
          .push((Rect::new(r.x, *y, r.w, 1), Target::SideTab(tab)));
        *y += 1;
      }
    };
    heading(
      g,
      &mut y,
      &format!("Agents · {}", d.helpers.len()),
      Tab::Agents,
    );
    if d.helpers.is_empty() && y < end {
      g.text(x, y, "none yet", pal.dim, w);
      y += 1;
    }
    let mut helper_rows = Vec::new();
    for (i, h) in d.helpers.iter().enumerate() {
      if y + 1 >= end {
        break;
      }
      let (dot, role) = panels::state_dot(h.state);
      g.text(x, y, dot, pal.role(role), 1);
      let name = fit(h.name(), 12);
      g.text(x + 2, y, &name, pal.text, 12);
      let what = match (&h.question, h.elapsed_secs) {
        (Some(_), _) => "asks".to_string(),
        (None, Some(s)) => format!("{s}s"),
        _ => String::new(),
      };
      let ww = text_width(&what);
      if w > ww + 15 {
        g.text(x + w - ww, y, &what, pal.dim, ww);
      }
      mark(g, y, SideItem::Helper(i));
      helper_rows.push((Rect::new(r.x, y, r.w, 1), Target::SideHelper(i)));
      y += 1;
    }
    self.hits.extend(helper_rows);
    y += 1;
    let tasks = d
      .status
      .as_ref()
      .map(|s| s.tasks.clone())
      .unwrap_or_default();
    if !tasks.is_empty() && y < end {
      let done = tasks
        .iter()
        .filter(|t| t.state == chook_protocol::TaskState::Done)
        .count();
      let text = format!("Tasks · {done}/{}", tasks.len());
      g.text(x, y, &text, pal.bold, w);
      mark(g, y, SideItem::Heading(Tab::Tasks));
      self
        .hits
        .push((Rect::new(r.x, y, r.w, 1), Target::SideTab(Tab::Tasks)));
      y += 1;
      for t in &tasks {
        if y + 1 >= end {
          break;
        }
        let (mark, role) = panels::task_mark(t.state);
        g.text(x, y, mark, pal.role(role), 1);
        g.text(x + 2, y, &t.title, pal.text, w.saturating_sub(2));
        y += 1;
      }
      y += 1;
    }
    if let Some(s) = &d.status
      && y < end
    {
      g.text(x, y, "Memory", pal.bold, w);
      mark(g, y, SideItem::Heading(Tab::Memory));
      self
        .hits
        .push((Rect::new(r.x, y, r.w, 1), Target::SideTab(Tab::Memory)));
      y += 1;
      let line = match &s.memory {
        Some(m) if m.enabled => format!("{} facts in the index", m.facts),
        Some(m) => m.off.clone().unwrap_or_else(|| "off".into()),
        None => "off".into(),
      };
      if y < end {
        g.text(x, y, &line, pal.dim, w);
        y += 1;
      }
      if let Some(m) = &s.memory {
        for i in &m.instructions {
          if y >= end {
            break;
          }
          g.text(x, y, i, pal.dim, w);
          y += 1;
        }
      }
      y += 1;
      if let Some(c) = &s.context
        && let Some(win) = c.window
        && win > 0
        && y < end
      {
        let share = c.used as f64 / win as f64;
        let style = if share >= 0.8 {
          pal.bad
        } else if share >= 0.6 {
          pal.warn
        } else {
          pal.dim
        };
        g.text(x, y, &format!("context {:.0}%", share * 100.0), style, w);
        y += 1;
      }
      if let Some(cost) =
        crate::chat::total_cost(s.session_cost, s.helpers_cost)
        && y < end
      {
        g.text(x, y, &format!("session ${cost:.4}"), pal.dim, w);
        y += 1;
      }
    }
    // The version on the last row, when it is free.
    if y < end.saturating_sub(1) && end > r.y {
      g.text(x, end - 1, &self.version, pal.dim, w);
    }
  }

  fn hint_bar(&mut self, g: &mut Grid, r: Rect, hints: Vec<Hint>) {
    let pal = self.pal;
    g.fill(r, pal.text);
    let close = " × ";
    let cw = text_width(close);
    let limit = r.right().saturating_sub(cw);
    let mut x = r.x + 1;
    let toast = self.toast.as_ref().map(|(t, _)| t.clone());
    let toast_w = toast.as_ref().map_or(0, |t| text_width(t) + 2);
    let room = limit.saturating_sub(toast_w);
    for h in hints {
      let need = text_width(&h.key) + 1 + text_width(&h.what);
      if x + need > room {
        break;
      }
      let kw = g.text(x, r.y, &h.key, pal.accent.with(BOLD), need);
      g.text(x + kw + 1, r.y, &h.what, pal.dim, need);
      if let Some(t) = h.target {
        self.hits.push((Rect::new(x, r.y, need, 1), t));
      }
      x += need + HINT_GAP;
    }
    if let Some(t) = toast {
      let tx = limit.saturating_sub(toast_w).max(x);
      g.text(tx, r.y, &t, pal.accent.with(BOLD), limit.saturating_sub(tx));
    }
    g.text(limit, r.y, close, pal.dim, cw);
    self
      .hits
      .push((Rect::new(limit, r.y, cw, 1), Target::HintsToggle));
  }

  /// The keys of the moment, for the hint bar: those of the place the
  /// focus is in first, the ways elsewhere after them.
  pub fn hints(&self) -> Vec<Hint> {
    let tabs = hint("Alt+1…7", "tabs");
    match self.mode {
      Mode::Tabs => vec![
        hint("←→", "tab"),
        hint("1…7 c a m w t b f", "pick"),
        hint("s", "side pane"),
        hint("?", "hints"),
        hint("Esc", "done"),
      ],
      Mode::Search => vec![
        hint("type", "to search"),
        hint("Enter", "keep"),
        hint("Esc", "cancel"),
      ],
      Mode::Scroll => vec![
        hint("↑↓ PgUp PgDn", "scroll"),
        hint("Home End", "top, end"),
        hint("/", "search"),
        hint("n N", "next, previous"),
        hint("Esc", "back"),
        tabs,
      ],
      Mode::Normal if self.focus == Focus::Side => {
        let items = side_items(&self.panels.data);
        let open = match items.get(self.side_sel) {
          Some(SideItem::Helper(_)) => "watch",
          _ => "open",
        };
        vec![
          hint("↑↓", "move"),
          hint("Enter", open),
          hint("Esc", "back"),
          hint("Alt+S", "close"),
          tabs,
        ]
      }
      Mode::Normal if self.tab != Tab::Chat => {
        if let Some(ask) = &self.panels.ask {
          return match ask {
            Ask::Confirm { .. } => vec![hint("y", "yes"), hint("n", "no")],
            Ask::Line { .. } => {
              vec![hint("Enter", "done"), hint("Esc", "cancel")]
            }
          };
        }
        let sheet = self.panels.sheet(self.tab, 80, 10);
        let mut v: Vec<Hint> = sheet
          .buttons
          .iter()
          .enumerate()
          .map(|(i, b)| Hint {
            key: b.key.into(),
            what: b.label.into(),
            target: Some(Target::Button(i)),
          })
          .collect();
        if !sheet.buttons.iter().any(|b| b.act == panels::Act::Back) {
          v.push(hint("Esc", "chat"));
        }
        v.push(hint("↑↓", "move"));
        v.push(tabs);
        if self.layout().side.is_some() {
          v.push(hint("→", "side pane"));
        }
        v
      }
      Mode::Normal if !self.viewer.following() => vec![
        hint("PgUp PgDn", "scroll"),
        hint("End", "back to the end"),
        hint("drag", "copies"),
        tabs,
      ],
      Mode::Normal => {
        let mut v = vec![tabs, hint("PgUp", "scroll")];
        if self.layout().side.is_some() {
          v.push(hint("Alt+W", "into the side pane"));
        } else {
          v.push(hint("Alt+S", "side pane"));
        }
        v.push(hint("drag", "copies"));
        v.push(hint("Ctrl+Z", "suspend"));
        v.push(hint("Shift+drag", "terminal's selection"));
        v
      }
    }
  }

  fn highlight_hover(&self, g: &mut Grid, x: usize, y: usize) {
    for (r, t) in &self.hits {
      if !r.contains(x, y) {
        continue;
      }
      match t {
        Target::Conversation | Target::Footer => return,
        Target::Row(_) => {
          g.restyle(*r, |s| s.with(BOLD));
          return;
        }
        _ => {
          g.restyle(*r, |s| s.with(UNDERLINE));
          return;
        }
      }
    }
  }

  fn target_at(&self, x: usize, y: usize) -> Option<Target> {
    self
      .hits
      .iter()
      .find(|(r, _)| r.contains(x, y))
      .map(|(_, t)| *t)
  }

  // ---- Input ----

  /// What a piece of input does.
  pub fn token(
    &mut self,
    term: &Term,
    token: Token,
    now: Instant,
  ) -> Vec<Effect> {
    let effects = match token {
      Token::Mouse(m) => self.mouse(term, m, now),
      Token::Paste(text) => self.paste(term, text),
      Token::Other(raw) => vec![Effect::Forward(raw)],
      Token::Key(key, raw) => self.key(term, key, raw),
    };
    self.settle(effects, now)
  }

  fn paste(&mut self, term: &Term, text: Vec<u8>) -> Vec<Effect> {
    let s = String::from_utf8_lossy(&text).into_owned();
    if self.mode == Mode::Search {
      let q = format!(
        "{}{}",
        self
          .viewer
          .search
          .as_ref()
          .map(|s| s.query.clone())
          .unwrap_or_default(),
        s.lines().next().unwrap_or_default()
      );
      self.viewer.find(term, &q);
      return Vec::new();
    }
    if self.tab != Tab::Chat && self.panels.paste(&s) {
      return Vec::new();
    }
    self.mode = Mode::Normal;
    self.viewer.jump_end();
    let mut out = Vec::new();
    if self.tab != Tab::Chat {
      out.push(Effect::Show(Tab::Chat));
    }
    let mut bytes = Vec::new();
    if term.bracketed_paste {
      bytes.extend_from_slice(b"\x1b[200~");
      bytes.extend_from_slice(&text);
      bytes.extend_from_slice(b"\x1b[201~");
    } else {
      bytes = text;
    }
    out.push(Effect::Forward(bytes));
    out
  }

  fn page(&self, term: &Term) -> usize {
    split(term)
      .min(self.layout().inner.h)
      .saturating_sub(1)
      .max(1)
  }

  fn key(&mut self, term: &Term, key: Key, raw: Vec<u8>) -> Vec<Effect> {
    let ctrl = |c: char| key.code == Code::Char(c) && key.mods & CTRL != 0;
    if ctrl('z') && self.mode != Mode::Search {
      return vec![Effect::Suspend];
    }
    if self.mode != Mode::Search
      && let Some(effects) = self.global_key(key)
    {
      return effects;
    }
    match self.mode {
      Mode::Tabs => return self.tabs_key(key, raw),
      Mode::Search => return self.search_key(term, key),
      Mode::Scroll => return self.scroll_key(term, key, raw),
      Mode::Normal => {}
    }
    if ctrl('t') {
      self.mode = Mode::Tabs;
      return Vec::new();
    }
    if self.focus == Focus::Side {
      return self.side_key(key, raw);
    }
    if self.tab != Tab::Chat {
      // Right: into the side pane, when it is open.
      if key.code == Code::Right
        && key.mods == 0
        && self.panels.ask.is_none()
        && self.layout().side.is_some()
      {
        self.focus = Focus::Side;
        return Vec::new();
      }
      let page = self.page(term).saturating_sub(2);
      if let Some(effects) = self.panels.key(self.tab, key, page) {
        return effects;
      }
      // Typing goes to the chat, and the chat comes to the front.
      if key.text().is_some() {
        return vec![Effect::Show(Tab::Chat), Effect::Forward(raw)];
      }
      return vec![Effect::Forward(raw)];
    }
    let scroll_key = !self.picker
      && matches!(key.code, Code::PageUp)
      && key.mods & (CTRL | ALT) == 0;
    if ctrl('s')
      || scroll_key
      || (key.code == Code::PageUp && key.mods == SHIFT)
    {
      self.mode = Mode::Scroll;
      if key.code == Code::PageUp {
        let page = self.page(term) as isize;
        self.viewer.scroll(term, page);
      }
      return Vec::new();
    }
    if key.code == Code::PageDown
      && key.mods == SHIFT
      && !self.viewer.following()
    {
      let page = self.page(term) as isize;
      self.viewer.scroll(term, -page);
      return Vec::new();
    }
    if key.code == Code::End && key.mods == 0 && !self.viewer.following() {
      self.viewer.jump_end();
      return Vec::new();
    }
    // Any other key goes to the chat; the view follows the end again.
    if !self.viewer.following() {
      self.viewer.jump_end();
    }
    self.viewer.selection = None;
    vec![Effect::Forward(raw)]
  }

  /// The keys that work everywhere (but while a search is typed): pick a
  /// tab (Alt+1 to Alt+7, F1 to F7), the one before or after (Ctrl+PgUp,
  /// Ctrl+PgDn; Alt+Left and Alt+Right outside the chat, where they move
  /// by words), open or close the side pane (Alt+S), and go into it and
  /// back (Alt+W).
  fn global_key(&mut self, key: Key) -> Option<Vec<Effect>> {
    let nth = |n: usize| Tab::ALL.get(n.wrapping_sub(1)).copied();
    let word_keys = self.tab == Tab::Chat && self.focus == Focus::Main;
    let pick = match (key.code, key.mods) {
      (Code::Char(c @ '1'..='7'), ALT) => nth(usize::from(c as u8 - b'0')),
      (Code::F(n @ 1..=7), 0) => nth(usize::from(n)),
      (Code::PageUp, CTRL) => Some(self.tab.next(true)),
      (Code::PageDown, CTRL) => Some(self.tab.next(false)),
      (Code::Left, ALT) if !word_keys => Some(self.tab.next(true)),
      (Code::Right, ALT) if !word_keys => Some(self.tab.next(false)),
      _ => None,
    };
    if let Some(tab) = pick {
      if self.mode == Mode::Tabs {
        self.mode = Mode::Normal;
      }
      return Some(vec![Effect::Show(tab)]);
    }
    let narrow = || {
      Effect::Toast(format!(
        "the side pane needs a window of {SIDE_COLS} columns"
      ))
    };
    match (key.code, key.mods) {
      (Code::Char('s' | 'S'), ALT) => {
        self.prefs.side = !self.prefs.side;
        if !self.prefs.side {
          self.focus = Focus::Main;
          return Some(Vec::new());
        }
        if self.cols < SIDE_COLS {
          return Some(vec![narrow()]);
        }
        Some(Vec::new())
      }
      (Code::Char('w' | 'W'), ALT) => {
        if self.focus == Focus::Side {
          self.focus = Focus::Main;
          return Some(Vec::new());
        }
        if self.cols < SIDE_COLS || self.layout().top.is_none() {
          return Some(vec![narrow()]);
        }
        self.prefs.side = true;
        self.focus = Focus::Side;
        self.mode = Mode::Normal;
        Some(Vec::new())
      }
      _ => None,
    }
  }

  /// A key while the side pane has the focus.
  fn side_key(&mut self, key: Key, raw: Vec<u8>) -> Vec<Effect> {
    let items = side_items(&self.panels.data);
    let last = items.len().saturating_sub(1);
    self.side_sel = self.side_sel.min(last);
    let plain = key.mods & (CTRL | ALT) == 0;
    match key.code {
      Code::Up | Code::Char('k') if plain => {
        self.side_sel = self.side_sel.saturating_sub(1);
      }
      Code::Down | Code::Char('j') if plain => {
        self.side_sel = (self.side_sel + 1).min(last);
      }
      Code::Home | Code::PageUp => self.side_sel = 0,
      Code::End | Code::PageDown => self.side_sel = last,
      Code::Enter if plain => {
        self.focus = Focus::Main;
        return match items.get(self.side_sel) {
          Some(SideItem::Heading(t)) => vec![Effect::Show(*t)],
          Some(SideItem::Helper(i)) => match self.panels.data.helpers.get(*i) {
            Some(h) => vec![
              Effect::Show(Tab::Chat),
              Effect::Command(format!("/watch {}", h.name())),
            ],
            None => Vec::new(),
          },
          None => Vec::new(),
        };
      }
      Code::Esc | Code::Left | Code::Tab | Code::BackTab if plain => {
        self.focus = Focus::Main;
      }
      _ if key.text().is_some() => {
        // Typing goes to the chat, as in a tab.
        self.focus = Focus::Main;
        let mut out = Vec::new();
        if self.tab != Tab::Chat {
          out.push(Effect::Show(Tab::Chat));
        }
        out.push(Effect::Forward(raw));
        return out;
      }
      _ => {}
    }
    Vec::new()
  }

  fn tabs_key(&mut self, key: Key, raw: Vec<u8>) -> Vec<Effect> {
    let _ = raw;
    self.mode = Mode::Normal;
    match key.code {
      Code::Left | Code::Char('h') | Code::BackTab => {
        self.mode = Mode::Tabs;
        vec![Effect::Show(self.tab.next(true))]
      }
      Code::Right | Code::Char('l') | Code::Tab => {
        self.mode = Mode::Tabs;
        vec![Effect::Show(self.tab.next(false))]
      }
      Code::Char('s') => {
        self.prefs.side = !self.prefs.side;
        Vec::new()
      }
      Code::Char('?') => {
        self.prefs.hints = !self.prefs.hints;
        Vec::new()
      }
      Code::Char(c @ '1'..='7') => {
        let i = (c as u8 - b'1') as usize;
        vec![Effect::Show(Tab::ALL[i])]
      }
      Code::Char(c) if key.mods & CTRL == 0 => {
        match Tab::ALL.iter().find(|t| t.letter() == c) {
          Some(t) => vec![Effect::Show(*t)],
          None => Vec::new(),
        }
      }
      _ => Vec::new(),
    }
  }

  fn search_key(&mut self, term: &Term, key: Key) -> Vec<Effect> {
    let mut q = self
      .viewer
      .search
      .as_ref()
      .map(|s| s.query.clone())
      .unwrap_or_default();
    match key.code {
      Code::Enter => {
        self.mode = Mode::Scroll;
        if let Some(s) = &mut self.viewer.search {
          s.editing = false;
        }
        return Vec::new();
      }
      Code::Esc => {
        self.mode = Mode::Scroll;
        self.viewer.search = None;
        return Vec::new();
      }
      Code::Char('c') if key.mods & CTRL != 0 => {
        self.mode = Mode::Scroll;
        self.viewer.search = None;
        return Vec::new();
      }
      Code::Char('u') if key.mods & CTRL != 0 => q.clear(),
      Code::Backspace => {
        q.pop();
      }
      Code::Char(c) if key.mods & (CTRL | ALT) == 0 => q.push(c),
      _ => return Vec::new(),
    }
    self.viewer.find(term, &q);
    if let Some(s) = &mut self.viewer.search {
      s.editing = true;
    }
    Vec::new()
  }

  fn scroll_key(&mut self, term: &Term, key: Key, raw: Vec<u8>) -> Vec<Effect> {
    let page = self.page(term) as isize;
    let half = (page / 2).max(1);
    let ctrl = key.mods & CTRL != 0;
    match key.code {
      Code::Up | Code::Char('k') if !ctrl => self.viewer.scroll(term, 1),
      Code::Down | Code::Char('j') if !ctrl => self.viewer.scroll(term, -1),
      Code::PageUp | Code::Char('b') => self.viewer.scroll(term, page),
      Code::Char('u') if ctrl => self.viewer.scroll(term, half),
      Code::Char('d') if ctrl => self.viewer.scroll(term, -half),
      Code::PageDown | Code::Char(' ') | Code::Char('f') => {
        self.viewer.scroll(term, -page)
      }
      Code::Home | Code::Char('g') => {
        self.viewer.jump_top(term);
        self.earlier_all = true;
      }
      Code::End | Code::Char('G') => self.leave_scroll(),
      Code::Char('/') => {
        self.earlier_all = true;
        self.mode = Mode::Search;
        let s = self.viewer.search.get_or_insert_with(Default::default);
        s.editing = true;
      }
      Code::Char('n') if !ctrl => self.viewer.next_hit(term, true),
      Code::Char('N') => self.viewer.next_hit(term, false),
      Code::Esc | Code::Char('q') | Code::Enter => self.leave_scroll(),
      Code::Char('s') if ctrl => self.leave_scroll(),
      Code::Char('c') if ctrl => {
        self.leave_scroll();
        return vec![Effect::Forward(raw)];
      }
      _ if key.text().is_some() => {
        // Typing: back to the chat with the key.
        self.leave_scroll();
        return vec![Effect::Forward(raw)];
      }
      _ => {}
    }
    Vec::new()
  }

  fn leave_scroll(&mut self) {
    self.mode = Mode::Normal;
    self.viewer.search = None;
    self.viewer.jump_end();
  }

  fn mouse(&mut self, term: &Term, m: Mouse, now: Instant) -> Vec<Effect> {
    let target = self.target_at(m.x, m.y);
    let inner = self.layout().inner;
    let forward = |m: &Mouse| -> Vec<Effect> {
      if term.mouse.any() && term.mouse.sgr && inner.contains(m.x, m.y) {
        let wanted = match m.kind {
          MouseKind::Move => term.mouse.motion,
          MouseKind::Drag(_) => term.mouse.drag || term.mouse.motion,
          _ => true,
        };
        if wanted {
          return vec![Effect::Forward(m.encode(m.x - inner.x, m.y - inner.y))];
        }
      }
      Vec::new()
    };
    match m.kind {
      MouseKind::Move => {
        self.hover = Some((m.x, m.y));
        if target == Some(Target::Footer) {
          return forward(&m);
        }
        Vec::new()
      }
      MouseKind::WheelUp | MouseKind::WheelDown => {
        let up = m.kind == MouseKind::WheelUp;
        match target {
          Some(Target::Footer) if term.mouse.any() => forward(&m),
          Some(Target::Row(_) | Target::Button(_)) => {
            self
              .panels
              .move_by(self.tab, if up { -WHEEL } else { WHEEL });
            Vec::new()
          }
          _ if self.tab != Tab::Chat => {
            self
              .panels
              .move_by(self.tab, if up { -WHEEL } else { WHEEL });
            Vec::new()
          }
          Some(Target::Conversation | Target::Footer | Target::Pill) | None => {
            self.viewer.scroll(term, if up { WHEEL } else { -WHEEL });
            if self.viewer.following() && self.mode == Mode::Scroll {
              self.mode = Mode::Normal;
            }
            Vec::new()
          }
          _ => Vec::new(),
        }
      }
      MouseKind::Press(BUTTON_LEFT) => {
        self.focus = Focus::Main;
        let double = self.last_click.is_some_and(|(t, x, y)| {
          now.duration_since(t) < DOUBLE_CLICK && x == m.x && y == m.y
        });
        self.last_click = Some((now, m.x, m.y));
        self.click(term, target, m, double)
      }
      MouseKind::Drag(BUTTON_LEFT) => {
        if let Some(anchor) = self.drag {
          let conv =
            Rect::new(inner.x, inner.y, inner.w, split(term).min(inner.h));
          // Dragging past the edges scrolls.
          if m.y < conv.y {
            self.viewer.scroll(term, 1);
          } else if m.y >= conv.bottom() && conv.h > 0 {
            self.viewer.scroll(term, -1);
          }
          let y = m.y.clamp(conv.y, conv.bottom().saturating_sub(1)) - conv.y;
          let x = m.x.clamp(conv.x, conv.right().saturating_sub(1)) - conv.x;
          let head = Pos {
            line: self.viewer.line_at_row(term, y),
            col: x,
          };
          self.viewer.selection = Some(Selection { anchor, head });
          return Vec::new();
        }
        if target == Some(Target::Footer) {
          return forward(&m);
        }
        Vec::new()
      }
      MouseKind::Release(BUTTON_LEFT) => {
        if self.drag.take().is_some() {
          if let Some(sel) = self.viewer.selection
            && sel.anchor != sel.head
            && let Some(text) = self.viewer.selected_text(term)
          {
            let n = text.chars().count();
            return vec![
              Effect::Copy(text),
              Effect::Toast(format!("copied {n} characters")),
            ];
          }
          return Vec::new();
        }
        if target == Some(Target::Footer) {
          return forward(&m);
        }
        Vec::new()
      }
      _ => {
        if target == Some(Target::Footer) {
          return forward(&m);
        }
        Vec::new()
      }
    }
  }

  fn click(
    &mut self,
    term: &Term,
    target: Option<Target>,
    m: Mouse,
    double: bool,
  ) -> Vec<Effect> {
    let inner = self.layout().inner;
    match target {
      Some(Target::Tab(t)) => {
        if t == self.tab && t != Tab::Chat {
          return self.panels.refresh(t);
        }
        vec![Effect::Show(t)]
      }
      Some(Target::SideToggle) => {
        self.prefs.side = !self.prefs.side;
        Vec::new()
      }
      Some(Target::HintsToggle) => {
        self.prefs.hints = !self.prefs.hints;
        Vec::new()
      }
      Some(Target::Pill) => {
        self.viewer.jump_end();
        self.mode = Mode::Normal;
        Vec::new()
      }
      Some(Target::Row(i)) => {
        self.panels.select(self.tab, i);
        if double {
          return self
            .panels
            .key(self.tab, Key::plain(Code::Enter), 1)
            .unwrap_or_default();
        }
        Vec::new()
      }
      Some(Target::Button(i)) => {
        let sheet = self.panels.sheet(self.tab, 80, 10);
        match sheet.buttons.get(i) {
          Some(b) => self.panels.act(self.tab, b.act),
          None => Vec::new(),
        }
      }
      Some(Target::SideHelper(i)) => match self.panels.data.helpers.get(i) {
        Some(h) => vec![
          Effect::Show(Tab::Chat),
          Effect::Command(format!("/watch {}", h.name())),
        ],
        None => Vec::new(),
      },
      Some(Target::SideTab(t)) => vec![Effect::Show(t)],
      Some(Target::Conversation) => {
        let line = self.viewer.line_at_row(term, m.y - inner.y);
        let col = m.x - inner.x;
        if double {
          self.drag = None;
          self.viewer.select_word(term, line, col);
          if let Some(text) = self.viewer.selected_text(term) {
            let n = text.chars().count();
            return vec![
              Effect::Copy(text),
              Effect::Toast(format!("copied {n} characters")),
            ];
          }
          return Vec::new();
        }
        let pos = Pos { line, col };
        self.drag = Some(pos);
        self.viewer.selection = Some(Selection {
          anchor: pos,
          head: pos,
        });
        Vec::new()
      }
      Some(Target::Footer) => {
        if term.mouse.any() && term.mouse.sgr {
          return vec![Effect::Forward(m.encode(m.x - inner.x, m.y - inner.y))];
        }
        Vec::new()
      }
      None => Vec::new(),
    }
  }
}

/// Draws spans from (`x`, `y`), at most `w` columns.
fn spans(
  g: &mut Grid,
  x: usize,
  y: usize,
  row: &[Span],
  pal: &Palette,
  w: usize,
) {
  let mut col = 0;
  for (text, role) in row {
    if col >= w {
      break;
    }
    col += g.text(x + col, y, text, pal.role(*role), w - col);
  }
}

/// The rows of the side pane the keys can select, in their order: the
/// Agents heading, each helper, the Tasks heading (when there is a task
/// list) and the Memory heading (once the chat said how it is).
pub fn side_items(d: &panels::Data) -> Vec<SideItem> {
  let mut v = vec![SideItem::Heading(Tab::Agents)];
  v.extend((0..d.helpers.len()).map(SideItem::Helper));
  if d.status.as_ref().is_some_and(|s| !s.tasks.is_empty()) {
    v.push(SideItem::Heading(Tab::Tasks));
  }
  if d.status.is_some() {
    v.push(SideItem::Heading(Tab::Memory));
  }
  v
}

/// How many of a tab's keys (the hints with a button, which come
/// first) fit into a hint bar `w` wide.
fn buttons_in_bar(hints: &[Hint], w: usize) -> usize {
  let limit = w.saturating_sub(3);
  let mut x = 1;
  let mut n = 0;
  for h in hints {
    let need = text_width(&h.key) + 1 + text_width(&h.what);
    if x + need > limit {
      break;
    }
    if matches!(h.target, Some(Target::Button(_))) {
      n += 1;
    }
    x += need + HINT_GAP;
  }
  n
}
