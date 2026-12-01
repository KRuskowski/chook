//! The team board's view, in place of the conversation and laid out
//! like the memory view: filters with their numbers on the left (kind,
//! author, unread, kept), the entries as a compact list in the middle
//! (newest first, one line each; a virtual list, so only the rows on
//! show are built however long the board gets), the entry on show on
//! the right with its full text, its files, the entries about the same
//! files and what can be done with it. A search box on top.
//!
//! Every part has a fixed height and clips what it holds: a long entry
//! scrolls inside its pane, never over the window's other parts.

use chook_protocol::{BoardEntry, BoardKind};
use gloomy_core::animation::Effect;
use gloomy_core::fonts::FontFace;
use gloomy_core::layout::{Align, Direction, Layout};
use gloomy_core::layout_engine::set_bounds;
use gloomy_core::style::BoxStyle;
use gloomy_core::text_area::{SubmitMode, TextAreaStyle};
use gloomy_core::theme::{mix, with_alpha};
use gloomy_core::widget::Color;
use gloomy_core::{Theme, VirtualListStyle, Widget};

use super::{age, hint_line, pal, small_md};
use crate::app::App;
use crate::model::{BoardView, ORCHESTRATOR, board_summary};
use crate::motion;
use crate::ui::{self, Icon, Look, Rich};

/// The view's root.
pub const PAGE_ID: &str = "board-page";
/// The search box.
pub const BOARD_SEARCH_ID: &str = "board-search";
/// The list of entries.
pub const BOARD_LIST_ID: &str = "board-list";
/// The field of a question to an entry's author.
pub const BOARD_ASK_ID: &str = "board-ask";
/// The pane of the entry on show.
pub const PANE_ID: &str = "board-pane";
/// A row of the list.
pub const ROW_H: f32 = 30.0;
/// Rows built beyond those on show, each way.
const OVERSCAN: usize = 6;
const GAP: f32 = 10.0;
/// The table's head.
const HEAD_H: f32 = 26.0;
/// The line above the table.
const BAR_H: f32 = 34.0;

/// The room the view has, beside the sidebar and the editor.
pub fn room(app: &App) -> f32 {
  super::main_width(app) - 28.0
}

/// The width of the pane of the entry on show.
pub fn pane_width(app: &App) -> f32 {
  (room(app) * 0.42).clamp(300.0, 560.0)
}

/// The width of the left column; none in a narrow window with the pane
/// open.
pub fn left_width(app: &App, pane: bool) -> f32 {
  let room = room(app);
  if pane && room < 920.0 {
    return 0.0;
  }
  (room * 0.17).clamp(170.0, 220.0)
}

/// The rows to build for a list scrolled to `scroll_y`.
pub fn window(
  scroll_y: f32,
  viewport: f32,
  total: usize,
) -> std::ops::Range<usize> {
  let viewport = if viewport > 0.0 { viewport } else { 1200.0 };
  let first = (scroll_y / ROW_H).floor().max(0.0) as usize;
  let last = ((scroll_y + viewport) / ROW_H).ceil() as usize;
  first.saturating_sub(OVERSCAN).min(total)..(last + OVERSCAN).min(total)
}

/// The icon and colour of an entry's kind.
pub fn kind_look(k: BoardKind) -> (Icon, Color) {
  let p = pal();
  match k {
    BoardKind::Decision => (Icon::CheckCheck, p.lime),
    BoardKind::Interface => (Icon::Layers, p.turquoise),
    BoardKind::Claim => (Icon::Lock, p.orange),
    BoardKind::Question => (Icon::CircleHelp, p.khaki),
    BoardKind::Note => (Icon::StickyNote, p.grey70),
  }
}

fn kind_title(k: BoardKind) -> &'static str {
  match k {
    BoardKind::Decision => "Decisions",
    BoardKind::Interface => "Interfaces",
    BoardKind::Claim => "Claims",
    BoardKind::Question => "Questions",
    BoardKind::Note => "Notes",
  }
}

/// The colour of an author's name: the orchestrator's khaki, the
/// helpers' lavender (as in their views).
pub fn author_color(author: &str) -> Color {
  if author == ORCHESTRATOR {
    pal().khaki
  } else {
    pal().lavender
  }
}

/// `5 min`, `just now`.
fn short_age(app: &App, at: i64) -> String {
  if at <= 0 {
    return String::new();
  }
  match app.now_secs() - at {
    s if s < 60 => "now".into(),
    s => age(s),
  }
}

/// The board's view.
pub fn board_page(app: &App) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let b = &app.model.board;
  let room = room(app);
  let mut children = vec![top_bar(app, b, room)];
  // The memory view's height, less a little: the view clips (it never
  // reaches the status line), and no scroll bar shows for a few pixels.
  let height = super::memory::body_height(app) - 8.0;
  if let Some(why) = &b.unavailable {
    children.push(ui::markdown(
      Some("board-off".into()),
      &format!("{} {why}", Icon::ShieldOff),
      small_md(theme, c.text_secondary, 13.5),
    ));
    return page(children, height + 44.0);
  }
  let rows = b.rows();
  let shown = b.shown.and_then(|id| b.entry(id));
  let left_w = left_width(app, shown.is_some());
  let pane_w = if shown.is_some() {
    pane_width(app)
  } else {
    0.0
  };
  let gaps =
    GAP * (usize::from(left_w > 0.0) + usize::from(pane_w > 0.0)) as f32;
  let main_w = (room - left_w - pane_w - gaps).max(220.0);
  let mut row = Vec::new();
  if left_w > 0.0 {
    row.push(left_column(app, b, left_w, height));
  }
  row.push(center(app, b, &rows, main_w, height));
  if let Some(e) = shown {
    row.push(pane(app, b, e, pane_w, height));
  }
  let mut body = ui::container(
    Layout {
      direction: Direction::Row,
      spacing: GAP,
      align_items: Align::Start,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    row,
  );
  ui::set_height(&mut body, height);
  children.push(body);
  page(children, height + 44.0)
}

/// The view's column, clipping what it holds.
fn page(children: Vec<Widget>, height: f32) -> Widget {
  let mut p = ui::container(
    Layout {
      direction: Direction::Column,
      spacing: 8.0,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    children,
  );
  ui::set_flex(&mut p, 1.0);
  if let Widget::Container {
    scrollable,
    height: h,
    ..
  } = &mut p
  {
    *scrollable = true;
    *h = Some(height);
  }
  ui::set_id(&mut p, PAGE_ID);
  p
}

/// Title, search, mark all read, close.
fn top_bar(app: &App, b: &BoardView, room: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let mut search = Widget::text_area(BOARD_SEARCH_ID);
  if let Widget::TextArea {
    placeholder,
    max_lines,
    style,
    value,
    width,
    submit,
    clear_on_submit,
    ..
  } = &mut search
  {
    *placeholder = "Search: words, a file, an author, #12…  (Ctrl+F)".into();
    *max_lines = 1;
    *style = TextAreaStyle::from_theme(theme);
    style.padding = 7.0;
    *value = app.board_search.clone();
    *width = Some((room * 0.34).clamp(200.0, 420.0));
    *submit = SubmitMode::Enter;
    *clear_on_submit = false;
  }
  let mut children = vec![
    ui::icon(Icon::StickyNote, 18.0, pal().khaki),
    ui::label_in("Team board", 16.0, c.text, Some("bold")),
    ui::spacer_fixed(0.0),
    ui::icon(Icon::Search, 15.0, c.text_secondary),
    search,
    ui::spacer(),
  ];
  if !b.unread.is_empty() {
    let label = if room < 760.0 { "" } else { "Mark all read" };
    let mut read = ui::icon_button(
      Icon::CheckCheck,
      label,
      "board-read-all",
      Look::Normal,
      theme,
    );
    ui::ease_hover(&mut read, app.hover("board-read-all"));
    children.push(read);
  }
  let mut close = super::header_button(
    app,
    Icon::PanelRightClose,
    "",
    "board-close",
    Look::Flat,
  );
  ui::set_flex(&mut close, 0.0);
  children.push(close);
  ui::row(8.0, 36.0, children)
}

/// A line of the left column: icon, label, number; highlighted when it
/// is the filter in effect.
fn side_row(
  app: &App,
  icon: (Icon, Color),
  label: &str,
  n: usize,
  action: &str,
  on: bool,
  width: f32,
) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let num = n.to_string();
  let num_w = gloomy_core::fonts::measure(FontFace::Sans, 12.0, &num) + 4.0;
  let text = ui::fit(label, FontFace::Sans, 13.0, width - 30.0 - num_w - 14.0);
  let color = if on { c.text } else { c.text_secondary };
  let num_color = if on {
    c.text_secondary
  } else {
    c.text_disabled
  };
  let pieces = vec![
    (8.0, ui::icon(icon.0, 14.0, icon.1)),
    (30.0, ui::label_in(&text, 13.0, color, on.then_some("bold"))),
    (width - num_w - 8.0, ui::label(&num, 12.0, num_color)),
  ];
  let mut row = ui::clickable_row(width, 28.0, pieces, action, on, theme);
  if on
    && let Widget::Container { children, .. } = &mut row
    && let Some(Widget::Button { style, .. }) = children.first_mut()
  {
    style.idle = BoxStyle::fill(mix(c.surface, c.primary, 0.16))
      .with_radius(6.0)
      .with_border(with_alpha(c.primary, 0.5), 1.0);
  }
  ui::ease_hover_row(&mut row, app.hover(action));
  row
}

fn side_head(text: &str, theme: &Theme) -> Widget {
  let mut l =
    ui::label_in(text, 11.5, theme.colors.text_disabled, Some("bold"));
  if let Widget::Label { x, .. } = &mut l {
    *x = 8.0;
  }
  let mut r = ui::row(0.0, 24.0, vec![ui::spacer_fixed(0.0), l]);
  if let Widget::Container { padding, .. } = &mut r {
    *padding = 2.0;
  }
  r
}

/// The filters, each with how many entries it has.
fn left_column(app: &App, b: &BoardView, width: f32, height: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let inner = width - 12.0;
  let f = &b.filter;
  let mut children = vec![side_head("SHOW", theme)];
  children.push(side_row(
    app,
    (Icon::Layers, c.text_secondary),
    "All entries",
    b.entries.len(),
    "boardfilter:clear",
    !f.narrows(),
    inner,
  ));
  children.push(side_row(
    app,
    (Icon::CircleDot, c.primary),
    "Unread",
    b.unread.len(),
    "boardfilter:unread",
    f.unread,
    inner,
  ));
  let kept = b.entries.iter().filter(|e| e.promoted.is_some()).count();
  children.push(side_row(
    app,
    (Icon::Brain, c.success),
    "Kept as notes",
    kept,
    "boardfilter:kept",
    f.kept,
    inner,
  ));
  children.push(side_head("KIND", theme));
  for k in BoardKind::ALL {
    let n = b.count_kind(k);
    if n == 0 && f.kind != Some(k) {
      continue;
    }
    children.push(side_row(
      app,
      kind_look(k),
      kind_title(k),
      n,
      &format!("boardfilter:kind:{}", k.name()),
      f.kind == Some(k),
      inner,
    ));
  }
  let authors = b.authors();
  if !authors.is_empty() {
    children.push(side_head("AUTHOR", theme));
    let helpers: usize = authors
      .iter()
      .filter(|(a, _)| a != ORCHESTRATOR)
      .map(|(_, n)| n)
      .sum();
    if helpers > 0 {
      children.push(side_row(
        app,
        (Icon::Bot, pal().lavender),
        "All helpers",
        helpers,
        "boardfilter:helpers",
        f.helpers,
        inner,
      ));
    }
    for (a, n) in authors {
      let icon = if a == ORCHESTRATOR {
        (Icon::Users, pal().khaki)
      } else {
        (Icon::Bot, pal().lavender)
      };
      let on = f.author.as_deref() == Some(a.as_str());
      children.push(side_row(
        app,
        icon,
        &a,
        n,
        &format!("boardfilter:author:{a}"),
        on,
        inner,
      ));
    }
  }
  let mut col = ui::container(
    Layout {
      direction: Direction::Column,
      spacing: 1.0,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    6.0,
    BoxStyle::fill(mix(c.background, c.surface, 0.6))
      .with_radius(10.0)
      .with_border(c.border, 1.0),
    children,
  );
  if let Widget::Container {
    width: w,
    height: h,
    scrollable,
    ..
  } = &mut col
  {
    *w = Some(width);
    *h = Some(height);
    *scrollable = true;
  }
  ui::set_id(&mut col, "board-left");
  col
}

/// The table's columns.
struct Columns {
  author: f32,
  author_w: f32,
  kind: Option<f32>,
  summary: f32,
  summary_w: f32,
  files: Option<f32>,
  age: f32,
}

fn columns(width: f32) -> Columns {
  let age = width - 52.0;
  let files = (width >= 560.0).then_some(age - 40.0);
  let author = 74.0;
  let author_w = (width * 0.16).clamp(70.0, 120.0);
  let kind = (width >= 680.0).then_some(author + author_w + 8.0);
  let summary = kind.map_or(author + author_w + 8.0, |k| k + 78.0);
  let end = files.unwrap_or(age) - 10.0;
  Columns {
    author,
    author_w,
    kind,
    summary,
    summary_w: (end - summary).max(40.0),
    files,
    age,
  }
}

/// The middle: how many entries, the filters in effect, the head and
/// the rows.
fn center(
  app: &App,
  b: &BoardView,
  rows: &[&BoardEntry],
  width: f32,
  height: f32,
) -> Widget {
  let list_w = width - 2.0;
  let inner = list_w - gloomy_core::virtual_list::LIST_SCROLLBAR_GUTTER;
  let cols = columns(inner);
  let mut children =
    vec![bar(app, b, rows.len(), width), head(app, &cols, inner)];
  let body_h = height - BAR_H - HEAD_H - 8.0;
  children.push(match empty_state(app, b, rows.len()) {
    Some(w) => {
      let mut holder = ui::column(8.0, vec![ui::spacer_fixed(24.0), w]);
      if let Widget::Container { layout, height, .. } = &mut holder {
        layout.align_items = Align::Center;
        *height = Some(body_h);
      }
      holder
    }
    None => list(app, b, rows, &cols, inner, body_h),
  });
  let mut col = ui::container(
    Layout {
      direction: Direction::Column,
      spacing: 4.0,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    children,
  );
  if let Widget::Container {
    width: w,
    height: h,
    scrollable,
    ..
  } = &mut col
  {
    *w = Some(width);
    *h = Some(height);
    *scrollable = true;
  }
  ui::set_id(&mut col, "board-center");
  col
}

/// Nothing on the board yet, or nothing that matches.
fn empty_state(app: &App, b: &BoardView, n: usize) -> Option<Widget> {
  let theme = &app.theme;
  let c = &theme.colors;
  if n > 0 {
    return None;
  }
  if b.entries.is_empty() {
    return Some(ui::column(
      6.0,
      vec![
        Rich::new()
          .icon(Icon::StickyNote, pal().sand)
          .add("Nothing on the board yet.", c.text)
          .label(14.0),
        ui::label(
          "The orchestrator and its helpers post decisions, interfaces \
           and claims here while they work.",
          12.5,
          c.text_disabled,
        ),
      ],
    ));
  }
  let q = b.query.trim();
  if !q.is_empty() {
    return Some(ui::column(
      6.0,
      vec![
        Rich::new()
          .icon(Icon::Search, c.text_secondary)
          .add(&format!("Nothing found for “{q}”"), c.text)
          .label(14.0),
        ui::label(
          "Fewer or other words, or Esc to see every entry.",
          12.5,
          c.text_disabled,
        ),
      ],
    ));
  }
  Some(ui::column(
    8.0,
    vec![
      Rich::new()
        .icon(Icon::SlidersHorizontal, c.text_secondary)
        .add("No entries match these filters.", c.text)
        .label(14.0),
      ui::icon_button(
        Icon::Eraser,
        "Clear the filters",
        "boardfilter:clear",
        Look::Normal,
        theme,
      ),
    ],
  ))
}

/// The filters in effect, as `(text, action that clears it)`.
fn active_filters(b: &BoardView) -> Vec<(String, String)> {
  let f = &b.filter;
  let mut out = Vec::new();
  if f.unread {
    out.push(("unread".into(), "boardfilter:unread".into()));
  }
  if f.kept {
    out.push(("kept as notes".into(), "boardfilter:kept".into()));
  }
  if let Some(k) = f.kind {
    out.push((
      kind_title(k).to_lowercase(),
      format!("boardfilter:kind:{}", k.name()),
    ));
  }
  if f.helpers {
    out.push(("helpers".into(), "boardfilter:helpers".into()));
  }
  if let Some(a) = &f.author {
    out.push((format!("by {a}"), format!("boardfilter:author:{a}")));
  }
  out
}

/// Above the table: how many entries, the filters in effect (each with
/// a ×), the keys.
fn bar(app: &App, b: &BoardView, n: usize, width: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let mut children = Vec::new();
  let total = b.entries.len();
  let noun = |n: usize| if n == 1 { "entry" } else { "entries" };
  let mut r = if n == total {
    Rich::new().bold(&format!("{n} {}", noun(n)), c.text)
  } else {
    Rich::new()
      .bold(&format!("{n}"), pal().khaki)
      .add(&format!(" of {total} {}", noun(total)), c.text_secondary)
  };
  if !b.unread.is_empty() {
    r = r
      .add(" · ", c.text_disabled)
      .add(&format!("{} unread", b.unread.len()), c.primary);
  }
  children.push(r.label(13.0));
  for (text, action) in active_filters(b) {
    let label = Rich::new()
      .add(&ui::fit(&text, FontFace::Sans, 12.0, 150.0), c.text)
      .add("  ×", c.text_secondary);
    let w = label.width(12.0) + 16.0;
    let mut chip =
      ui::button_sized(label.text(), &action, Look::Selected, theme, w, 24.0);
    if let Widget::Button { style, .. } = &mut chip {
      style.idle =
        BoxStyle::fill(mix(c.surface, c.primary, 0.14)).with_radius(12.0);
      style.hover =
        BoxStyle::fill(mix(c.surface, c.primary, 0.26)).with_radius(12.0);
    }
    children.push(chip);
  }
  children.push(ui::spacer());
  if n > 0 && width >= 520.0 {
    children.push(
      hint_line(&[("↑↓", "move"), ("/", "search"), ("Esc", "back")], theme)
        .label(11.5),
    );
  }
  ui::row(8.0, BAR_H, children)
}

/// The table's head.
fn head(app: &App, cols: &Columns, width: f32) -> Widget {
  let c = &app.theme.colors;
  let mut children = Vec::new();
  let mut cell = |x: f32, text: &str| {
    let mut l = ui::label_in(text, 11.5, c.text_secondary, Some("bold"));
    if let Widget::Label { x: lx, y, .. } = &mut l {
      *lx = x;
      *y = 6.0;
    }
    children.push(l);
  };
  cell(30.0, "#");
  cell(cols.author, "FROM");
  if let Some(x) = cols.kind {
    cell(x, "KIND");
  }
  cell(cols.summary, "ENTRY");
  if let Some(x) = cols.files {
    cell(x, "FILES");
  }
  cell(cols.age, "AGE");
  let mut w = absolute(children, width, HEAD_H);
  if let Widget::Container { style, .. } = &mut w {
    *style = BoxStyle::fill(mix(c.background, c.surface, 0.5)).with_radius(6.0);
  }
  w
}

/// The rows, as a virtual list: every entry has its place, only those
/// on show (and a few beyond) are built.
fn list(
  app: &App,
  b: &BoardView,
  rows: &[&BoardEntry],
  cols: &Columns,
  width: f32,
  height: f32,
) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let state = app.board_list_state();
  let shown = window(state.scroll_y, state.viewport_height(), rows.len());
  let mut items = Vec::with_capacity(rows.len());
  for (i, e) in rows.iter().enumerate() {
    if shown.contains(&i) {
      items.push(entry_row(app, b, e, i, cols, width));
    } else {
      items.push(spacer_row());
    }
  }
  let mut list = Widget::virtual_list(BOARD_LIST_ID, items);
  if let Widget::VirtualList {
    spacing,
    padding,
    stick_to_bottom,
    style,
    width: w,
    height: hh,
    state: s,
    ..
  } = &mut list
  {
    *spacing = 0.0;
    *padding = 0.0;
    *stick_to_bottom = false;
    *style = VirtualListStyle::from_theme(theme);
    style.scrollbar_color = mix(c.border, c.text_secondary, 0.3);
    *w = Some(width + gloomy_core::virtual_list::LIST_SCROLLBAR_GUTTER);
    *hh = Some(height);
    *s = state;
  }
  list
}

fn spacer_row() -> Widget {
  let mut s = Widget::container();
  if let Widget::Container { height, .. } = &mut s {
    *height = Some(ROW_H);
  }
  s
}

/// One entry as a row: unread mark, kind, `#id`, author, kind name,
/// the first line, files, age.
fn entry_row(
  app: &App,
  b: &BoardView,
  e: &BoardEntry,
  i: usize,
  cols: &Columns,
  width: f32,
) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let action = format!("boardrow:{}", e.id);
  let shown = b.shown == Some(e.id);
  let unread = b.is_unread(e.id);
  let bg = if shown {
    mix(c.surface, c.primary, 0.13)
  } else if i % 2 == 1 {
    mix(c.background, c.surface, 0.35)
  } else {
    with_alpha(c.background, 0.0)
  };
  let mut btn = ui::button_sized("", &action, Look::Flat, theme, width, ROW_H);
  if let Widget::Button { style, .. } = &mut btn {
    let mut idle = BoxStyle::fill(bg).with_radius(5.0);
    if shown {
      idle = idle.with_border(with_alpha(c.primary, 0.8), 1.0);
    }
    style.hover = BoxStyle::fill(mix(bg, c.text, 0.06)).with_radius(5.0);
    style.active = style.hover.clone();
    style.idle = idle;
  }
  set_bounds(&mut btn, 0.0, 0.0, width, ROW_H);
  let mut children = vec![btn];
  let y = (ROW_H - 17.0) / 2.0;
  let mut put = |mut w: Widget, x: f32, dy: f32| {
    if let Widget::Label { x: lx, y: ly, .. } = &mut w {
      *lx = x;
      *ly = y + dy;
    }
    children.push(w);
  };
  if unread {
    put(ui::label("●", 9.0, c.primary), 5.0, 3.0);
  }
  let (icon, color) = kind_look(e.kind);
  put(ui::icon(icon, 14.0, color), 13.0, 1.0);
  let quiet = if shown {
    c.text_secondary
  } else {
    c.text_disabled
  };
  put(ui::label(&format!("#{}", e.id), 12.0, quiet), 30.0, 1.0);
  let bold = unread.then_some("bold");
  let author = ui::fit(&e.author, FontFace::Sans, 12.5, cols.author_w);
  put(
    ui::label_in(&author, 12.5, author_color(&e.author), bold),
    cols.author,
    0.5,
  );
  if let Some(x) = cols.kind {
    put(
      ui::label(e.kind.name(), 12.0, mix(color, c.text, 0.2)),
      x,
      1.0,
    );
  }
  let face = if unread {
    FontFace::SansBold
  } else {
    FontFace::Sans
  };
  let text = ui::fit(&board_summary(&e.text), face, 13.0, cols.summary_w);
  let text_color = if unread || shown {
    c.text
  } else {
    c.text_secondary
  };
  put(
    ui::label_in(&text, 13.0, text_color, bold),
    cols.summary,
    0.0,
  );
  if let Some(x) = cols.files
    && !e.paths.is_empty()
  {
    put(
      Rich::new()
        .icon(Icon::File, c.text_disabled)
        .add(&e.paths.len().to_string(), c.text_disabled)
        .label(11.5),
      x,
      1.5,
    );
  }
  put(
    ui::label(&short_age(app, e.at), 12.0, c.text_secondary),
    cols.age,
    1.0,
  );
  let mut w = absolute(children, width, ROW_H);
  let id = format!("boardrow:{}", e.id);
  ui::set_id(&mut w, &id);
  if app.board_arriving(e.id) {
    let t = app.tween_from(&format!("board-arrive:{}", e.id), 0.0, 1.0, 0.9);
    app.effect(&id, Effect::fade(0.3 + 0.7 * t));
  }
  w
}

fn section(text: &str, theme: &Theme) -> Widget {
  ui::label_in(text, 11.5, theme.colors.text_disabled, Some("bold"))
}

/// The entry on show: its kind, number, author and age, its whole text
/// as Markdown, its files (a click opens one in the editor), the
/// entries it names and those about the same files (a click shows
/// one), and what can be done with it.
fn pane(
  app: &App,
  b: &BoardView,
  e: &BoardEntry,
  width: f32,
  height: f32,
) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let inner = width - 28.0;
  let (icon, color) = kind_look(e.kind);
  let mut children = Vec::new();
  let mut close =
    ui::icon_button(Icon::X, "", "board-unshow", Look::Flat, theme);
  ui::ease_hover(&mut close, app.hover("board-unshow"));
  children.push(ui::row(
    8.0,
    32.0,
    vec![
      ui::icon(icon, 17.0, color),
      Rich::new()
        .bold(&capital(e.kind.name()), color)
        .add(&format!("  #{}", e.id), c.text_disabled)
        .label(15.0),
      ui::spacer(),
      close,
    ],
  ));
  let mut meta = Rich::new();
  meta = if e.author == ORCHESTRATOR {
    meta.icon(Icon::Users, pal().khaki)
  } else {
    meta.icon(Icon::Bot, pal().lavender)
  };
  meta = meta.bold(&e.author, author_color(&e.author));
  if let Some(w) = &e.workspace {
    meta = meta.add(&format!("  ·  {w}"), c.text_disabled);
  }
  if e.at > 0 {
    let when = match app.now_secs() - e.at {
      s if s < 60 => "just now".to_string(),
      s => format!("{} ago", age(s)),
    };
    meta = meta.add(&format!("  ·  {when}"), c.text_secondary);
  }
  children.push(meta.label(12.5));
  children.push(ui::markdown(
    Some(format!("board-text-{}", e.id)),
    &e.text,
    small_md(theme, c.text, 14.0),
  ));
  if !e.paths.is_empty() {
    children.push(section("FILES", theme));
    let mut rows = Vec::new();
    for p in &e.paths {
      let action = format!("board-file:{p}");
      let mut row = ui::clickable_row(
        inner,
        24.0,
        vec![
          (6.0, ui::icon(Icon::File, 13.0, c.text_secondary)),
          (
            26.0,
            ui::label(
              &ui::fit(p, FontFace::Mono, 12.0, inner - 34.0),
              12.0,
              c.info,
            ),
          ),
        ],
        &action,
        false,
        theme,
      );
      if let Widget::Container { children, .. } = &mut row
        && let Some(Widget::Label { font, .. }) = children.get_mut(2)
      {
        *font = Some("mono".into());
      }
      ui::ease_hover_row(&mut row, app.hover(&action));
      rows.push(row);
    }
    children.push(ui::column(1.0, rows));
  }
  let named: Vec<&BoardEntry> = mentioned(&e.text)
    .into_iter()
    .filter(|id| *id != e.id)
    .filter_map(|id| b.entry(id))
    .collect();
  if !named.is_empty() {
    children.push(section("MENTIONS", theme));
    let rows = named.into_iter().map(|o| link_row(app, o, inner)).collect();
    children.push(ui::column(1.0, rows));
  }
  let same = b.same_files(e);
  if !same.is_empty() {
    children.push(section("ON THE SAME FILES", theme));
    let rows = same
      .into_iter()
      .take(8)
      .map(|o| link_row(app, o, inner))
      .collect();
    children.push(ui::column(1.0, rows));
  }
  children.extend(actions(app, e, inner));
  let mut pane = ui::container(
    Layout {
      direction: Direction::Column,
      spacing: 8.0,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    14.0,
    BoxStyle::fill(c.surface)
      .with_radius(12.0)
      .with_border(c.border, 1.0),
    children,
  );
  if let Widget::Container {
    width: w,
    height: h,
    scrollable,
    ..
  } = &mut pane
  {
    *w = Some(width);
    *h = Some(height);
    *scrollable = true;
  }
  ui::set_id(&mut pane, PANE_ID);
  let shown = app.tween_from("board-pane-in", 0.0, 1.0, motion::ARRIVE);
  app.effect(
    PANE_ID,
    Effect::fade(shown).shifted((1.0 - shown) * 30.0, 0.0),
  );
  pane
}

/// Another entry, a click away.
fn link_row(app: &App, o: &BoardEntry, inner: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let (icon, color) = kind_look(o.kind);
  let action = format!("board-show:{}", o.id);
  let line = Rich::new()
    .icon(icon, color)
    .add(&format!("#{} ", o.id), c.text_disabled)
    .bold(&o.author, author_color(&o.author))
    .add(": ", c.text_disabled);
  // The icon is wider than its estimate; room for the `…` too.
  let used = line.width(12.5) + 30.0;
  let text = ui::fit(
    &board_summary(&o.text),
    FontFace::Sans,
    12.5,
    (inner - used - 8.0).max(30.0),
  );
  let mut row = ui::clickable_row(
    inner,
    24.0,
    vec![(6.0, line.add(&text, c.text_secondary).label(12.5))],
    &action,
    false,
    theme,
  );
  ui::ease_hover_row(&mut row, app.hover(&action));
  row
}

/// The entry's buttons: keep a decision or an interface as a project
/// note, and ask its author (a helper at work, in a field here; the
/// orchestrator in the conversation).
fn actions(app: &App, e: &BoardEntry, inner: f32) -> Vec<Widget> {
  let theme = &app.theme;
  let c = &theme.colors;
  let mut out = Vec::new();
  if let Some(note) = &e.promoted {
    out.push(
      Rich::new()
        .icon(Icon::Brain, c.success)
        .add(
          &ui::fit(
            &format!("kept as the project note {note}"),
            FontFace::Sans,
            12.5,
            inner - 24.0,
          ),
          c.text_secondary,
        )
        .label(12.5),
    );
  }
  let helper = app.model.helper(&e.author);
  let can_ask = e.author == ORCHESTRATOR || helper.is_some_and(|h| h.active());
  if app.board_asking() == Some(e.id) && can_ask {
    let mut field = Widget::text_area(BOARD_ASK_ID);
    if let Widget::TextArea {
      placeholder,
      max_lines,
      style,
      value,
      width,
      submit,
      ..
    } = &mut field
    {
      *placeholder = format!("To {} about #{}…  (Enter sends)", e.author, e.id);
      *max_lines = 4;
      *style = TextAreaStyle::from_theme(theme);
      style.padding = 7.0;
      *value = app.board_ask.clone();
      *width = Some(inner);
      *submit = SubmitMode::Enter;
    }
    out.push(field);
    out.push(ui::row_end(
      8.0,
      32.0,
      vec![
        ui::button("Cancel", "board-ask-cancel", Look::Normal, theme),
        ui::icon_button(
          Icon::Send,
          "Send",
          "board-ask-send",
          Look::Primary,
          theme,
        ),
      ],
    ));
    return out;
  }
  let mut buttons = Vec::new();
  if e.promoted.is_none()
    && matches!(e.kind, BoardKind::Decision | BoardKind::Interface)
  {
    let action = format!("board-keep:{}", e.id);
    let mut keep = ui::icon_button(
      Icon::Brain,
      "Keep as project note",
      &action,
      Look::Normal,
      theme,
    );
    ui::ease_hover(&mut keep, app.hover(&action));
    buttons.push(keep);
  }
  if can_ask {
    let action = format!("board-ask:{}", e.id);
    let label = if e.author == ORCHESTRATOR {
      "Ask chook".to_string()
    } else {
      format!("Ask {}", ui::fit(&e.author, FontFace::Sans, 13.0, 100.0))
    };
    let mut ask = ui::icon_button(
      Icon::MessageSquare,
      &label,
      &action,
      Look::Normal,
      theme,
    );
    ui::ease_hover(&mut ask, app.hover(&action));
    buttons.push(ask);
  }
  if !buttons.is_empty() {
    out.push(ui::spacer_fixed(2.0));
    out.push(ui::row(8.0, 32.0, buttons));
  }
  out
}

/// `Decision` from `decision`.
fn capital(s: &str) -> String {
  let mut c = s.chars();
  c.next()
    .map(|f| f.to_uppercase().chain(c).collect())
    .unwrap_or_default()
}

/// The entries `text` names as `#12`, in order, once each.
pub fn mentioned(text: &str) -> Vec<u64> {
  let mut out = Vec::new();
  let bytes = text.as_bytes();
  let mut i = 0;
  while i < bytes.len() {
    let after_word = i > 0 && (bytes[i - 1].is_ascii_alphanumeric());
    if bytes[i] == b'#' && !after_word {
      let start = i + 1;
      let mut end = start;
      while end < bytes.len() && bytes[end].is_ascii_digit() {
        end += 1;
      }
      if end > start
        && let Ok(n) = text[start..end].parse::<u64>()
        && !out.contains(&n)
      {
        out.push(n);
      }
      i = end.max(i + 1);
    } else {
      i += 1;
    }
  }
  out
}

fn absolute(children: Vec<Widget>, w: f32, h: f32) -> Widget {
  let mut c = ui::container(
    Layout {
      direction: Direction::None,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    children,
  );
  if let Widget::Container { width, height, .. } = &mut c {
    *width = Some(w);
    *height = Some(h);
  }
  c
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn entries_named_in_a_text_are_found_once() {
    assert_eq!(mentioned("as in #12 and #3, not a#4; again #12."), [12, 3]);
    assert!(mentioned("# heading and #x").is_empty());
  }
}
