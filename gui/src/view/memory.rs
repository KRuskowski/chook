//! The memory view, in place of the conversation, laid out like a mail
//! client: the layers and filters with their numbers on the left, the
//! notes as a sortable table in the middle (a virtual list: only the
//! rows on show are built, however many notes there are), the note on
//! show on the right, a search box on top. The middle shows the link
//! graph instead when asked.
//!
//! Rows are dragged onto a layer on the left to keep notes more widely
//! or more narrowly (the app runs the drag, see `app/memory.rs`);
//! selected rows move or go together.

use std::collections::{HashMap, HashSet};

use chook_protocol::{
  MemoryFact, MemoryFactDetails, MemoryKind, MemoryRegion, MemoryRegionKind,
  MemoryReminderFilter, MemorySort, MemoryVia,
};
use gloomy_core::animation::Effect;
use gloomy_core::fonts::FontFace;
use gloomy_core::layout::{Align, Direction, Layout};
use gloomy_core::layout_engine::set_bounds;
use gloomy_core::style::BoxStyle;
use gloomy_core::text_area::{SubmitMode, TextAreaStyle};
use gloomy_core::theme::{mix, with_alpha};
use gloomy_core::widget::Color;
use gloomy_core::{Theme, VirtualListStyle, Widget};

use super::{MEM_BODY_ID, MEM_DESC_ID, MEM_NAME_ID, hint_line, pal, small_md};
use crate::app::App;
use crate::model::{MemoryEdit, MemoryMode, MemoryRow, MemoryView, fact_ref};
use crate::motion;
use crate::ui::{self, Icon, Look, Rich};

/// The search box.
pub const MEM_SEARCH_ID: &str = "mem-search";
/// The list of notes.
pub const MEM_LIST_ID: &str = "mem-list";
/// A row of the list.
pub const ROW_H: f32 = 30.0;
/// A row of a search's results: a second line says why it was found.
pub const ROW_H_FOUND: f32 = 46.0;
/// Rows built beyond those on show, each way.
const OVERSCAN: usize = 6;
const GAP: f32 = 10.0;
/// The note on show, at most.
pub const DETAIL_W: f32 = 420.0;
/// The column of layers and filters, at most.
pub const LEFT_W: f32 = 230.0;
/// The graph shows labels for every note up to this many notes.
const ALL_LABELS: usize = 40;
/// At most this many dots draw the graph's edges.
const MAX_DOTS: usize = 5000;
/// The table's head.
const HEAD_H: f32 = 26.0;
/// The line above the table (counts, or what to do with a selection).
const BAR_H: f32 = 34.0;

/// The room the memory view has, beside the sidebar.
pub fn room(app: &App) -> f32 {
  super::main_width(app) - 28.0
}

/// The width of the pane of the note on show.
pub fn detail_width(app: &App) -> f32 {
  (room(app) * 0.32).clamp(280.0, DETAIL_W)
}

/// The width of the left column; none in a narrow window with the pane
/// open.
pub fn left_width(app: &App, pane: bool) -> f32 {
  let room = room(app);
  if pane && room < 900.0 {
    return 0.0;
  }
  (room * 0.18).clamp(170.0, LEFT_W)
}

/// The height of the body: the view less its top bar, the window's
/// header and status line.
pub fn body_height(app: &App) -> f32 {
  let mut used = 28.0 + 40.0 + 10.0 + 36.0 + 8.0 + 18.0 + 8.0;
  if app.tab_bar_shown() {
    used += 36.0;
  }
  (app.size.y - used).max(160.0)
}

/// The height of a row of the current list.
pub fn row_height(v: &MemoryView) -> f32 {
  if v.query.trim().is_empty() {
    ROW_H
  } else {
    ROW_H_FOUND
  }
}

/// The rows to build for a list scrolled to `scroll_y` in a viewport
/// of `viewport` pixels (0 before the first layout), with a few beyond
/// each way.
pub fn window(
  scroll_y: f32,
  viewport: f32,
  row_h: f32,
  total: usize,
) -> std::ops::Range<usize> {
  let viewport = if viewport > 0.0 { viewport } else { 1200.0 };
  let first = (scroll_y / row_h).floor().max(0.0) as usize;
  let last = ((scroll_y + viewport) / row_h).ceil() as usize;
  first.saturating_sub(OVERSCAN).min(total)..(last + OVERSCAN).min(total)
}

/// `1,234`.
fn count(n: u64) -> String {
  let s = n.to_string();
  let mut out = String::new();
  for (i, c) in s.chars().enumerate() {
    if i > 0 && (s.len() - i).is_multiple_of(3) {
      out.push(',');
    }
    out.push(c);
  }
  out
}

fn plural(n: u64, one: &str, many: &str) -> String {
  format!("{} {}", count(n), if n == 1 { one } else { many })
}

/// The memory view.
pub fn memory_page(app: &App) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let Some(v) = app.model.memory() else {
    return Widget::container();
  };
  let room = room(app);
  let mut children = vec![top_bar(app, v, room)];
  if let Some(why) = &v.off {
    children.push(ui::markdown(
      Some("memory-off".into()),
      &format!("{} The memory is off here: {why}", Icon::ShieldOff),
      small_md(theme, c.text_secondary, 13.5),
    ));
    return page(children);
  }
  let height = body_height(app);
  let pane = v.shown.is_some() || v.edit.is_some();
  let left_w = left_width(app, pane);
  let pane_w = if pane { detail_width(app) } else { 0.0 };
  let gaps = GAP * (usize::from(left_w > 0.0) + usize::from(pane)) as f32;
  let main_w = (room - left_w - pane_w - gaps).max(240.0);
  let mut row = Vec::new();
  if left_w > 0.0 {
    row.push(left_column(app, v, left_w, height));
  }
  row.push(match v.mode {
    MemoryMode::List => center(app, v, main_w, height),
    MemoryMode::Graph => graph(app, v, main_w, height),
  });
  if pane {
    row.push(details(app, v, pane_w, height));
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
  page(children)
}

fn page(children: Vec<Widget>) -> Widget {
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
  ui::set_id(&mut p, "memory-page");
  p
}

/// Title, search, how many, list or graph, a new note, close.
fn top_bar(app: &App, v: &MemoryView, room: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let mut search = Widget::text_area(MEM_SEARCH_ID);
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
    *placeholder = "Search: words, a question, a file…  (Ctrl+F)".into();
    *max_lines = 1;
    *style = TextAreaStyle::from_theme(theme);
    style.padding = 7.0;
    *value = app.mem_search.clone();
    *width = Some((room * 0.34).clamp(200.0, 420.0));
    *submit = SubmitMode::Enter;
    *clear_on_submit = false;
  }
  let searching = !v.query.trim().is_empty() || app.mem_search_pending();
  let mode = |icon: Icon, text: &str, m: MemoryMode, action: &str| {
    let look = if v.mode == m {
      Look::Selected
    } else {
      Look::Flat
    };
    let label = if room < 860.0 { "" } else { text };
    let mut b = ui::icon_button(icon, label, action, look, theme);
    ui::ease_hover(&mut b, app.hover(action));
    b
  };
  let mut children = vec![
    ui::icon(Icon::Brain, 18.0, pal().khaki),
    ui::label_in("Memory", 16.0, c.text, Some("bold")),
    ui::spacer_fixed(0.0),
    if searching && (v.loading() || app.mem_search_pending()) {
      ui::icon(ui::Sign::Spinner, 15.0, c.info)
    } else {
      ui::icon(Icon::Search, 15.0, c.text_secondary)
    },
    search,
    mode(Icon::List, "List", MemoryMode::List, "mem-mode:list"),
    mode(Icon::Map, "Graph", MemoryMode::Graph, "mem-mode:graph"),
    ui::spacer(),
  ];
  let new_label = if room < 860.0 { "" } else { "New note" };
  let mut new =
    ui::icon_button(Icon::Plus, new_label, "mem-new", Look::Normal, theme);
  ui::ease_hover(&mut new, app.hover("mem-new"));
  children.push(new);
  for (icon, action) in [
    (Icon::BookOpen, "documents"),
    (Icon::NotebookPen, "instructions"),
    (Icon::PanelRightClose, "memory-close"),
  ] {
    let mut b = super::header_button(app, icon, "", action, Look::Flat);
    ui::set_flex(&mut b, 0.0);
    children.push(b);
  }
  ui::row(8.0, 36.0, children)
}

/// A line of the left column: icon, label, number; highlighted when it
/// is the filter in effect.
#[allow(clippy::too_many_arguments)]
fn side_row(
  app: &App,
  icon: Option<(Icon, Color)>,
  label: &str,
  n: Option<u64>,
  action: &str,
  on: bool,
  width: f32,
  id: Option<String>,
) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let size = 13.0;
  let num = n.map(count).unwrap_or_default();
  let num_w = gloomy_core::fonts::measure(FontFace::Sans, 12.0, &num) + 4.0;
  let text_x = if icon.is_some() { 30.0 } else { 10.0 };
  let text =
    ui::fit(label, FontFace::Sans, size, width - text_x - num_w - 14.0);
  let color = if on { c.text } else { c.text_secondary };
  let mut pieces = Vec::new();
  if let Some((i, col)) = icon {
    pieces.push((8.0, ui::icon(i, 14.0, col)));
  }
  let face = on.then_some("bold");
  pieces.push((text_x, ui::label_in(&text, size, color, face)));
  if n.is_some() {
    let num_color = if on {
      c.text_secondary
    } else {
      c.text_disabled
    };
    pieces.push((width - num_w - 8.0, ui::label(&num, 12.0, num_color)));
  }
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
  if let Some(id) = id {
    ui::set_id(&mut row, &id);
  }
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

/// The drop target's look: highlighted under a dragged row, dimmed
/// when it does not take it.
fn drop_border(app: &App, v: &MemoryView, id: &str) -> Option<(Color, f32)> {
  let c = &app.theme.colors;
  match app.mem_drag() {
    Some(d) if d.over.as_deref() == Some(id) && v.droppable(id) => {
      Some((c.primary, 2.0))
    }
    Some(d) if d.from != id && v.droppable(id) => {
      Some((with_alpha(c.primary, 0.45), 1.0))
    }
    _ => None,
  }
}

fn layer_icon(r: &MemoryRegion) -> Icon {
  match r.kind {
    MemoryRegionKind::Global => Icon::Globe,
    MemoryRegionKind::Project => Icon::FolderGit2,
    MemoryRegionKind::Workspace => Icon::Folder,
    MemoryRegionKind::Agent => Icon::Bot,
  }
}

/// The layers and the filters, each with how many notes it has.
fn left_column(app: &App, v: &MemoryView, width: f32, height: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let inner = width - 12.0;
  let f = &v.filter;
  let facets = v.facets.as_ref();
  let layer_n = |id: &str| {
    facets
      .and_then(|fc| fc.layers.iter().find(|l| l.key == id))
      .map(|l| l.count)
  };
  let all: Option<u64> =
    facets.map(|fc| fc.layers.iter().map(|l| l.count).sum());
  let mut children = vec![side_head("LAYERS", theme)];
  children.push(side_row(
    app,
    Some((Icon::Layers, c.text_secondary)),
    "All notes",
    all,
    "memfilter:layer:",
    f.layer.is_none(),
    inner,
    None,
  ));
  let mut helpers = Vec::new();
  for r in &v.regions {
    if r.helper {
      helpers.push(r);
      continue;
    }
    let action = format!("memfilter:layer:{}", r.id);
    let mut row = side_row(
      app,
      Some((layer_icon(r), layer_color(r.kind, false))),
      &r.label,
      layer_n(&r.id),
      &action,
      f.layer.as_deref() == Some(r.id.as_str()),
      inner,
      Some(format!("memcol:{}", r.id)),
    );
    if let Some((edge, w)) = drop_border(app, v, &r.id)
      && let Widget::Container { children, .. } = &mut row
      && let Some(Widget::Button { style, .. }) = children.first_mut()
    {
      style.idle = style.idle.clone().with_border(edge, w);
    }
    children.push(row);
  }
  if !helpers.is_empty() {
    children.push(side_head("HELPERS' OWN NOTES", theme));
    for r in helpers {
      let action = format!("memfilter:layer:{}", r.id);
      children.push(side_row(
        app,
        Some((Icon::Bot, pal().grey70)),
        &r.label,
        layer_n(&r.id),
        &action,
        f.layer.as_deref() == Some(r.id.as_str()),
        inner,
        Some(format!("memcol:{}", r.id)),
      ));
    }
  }
  children.push(side_head("TYPE", theme));
  for k in [
    MemoryKind::User,
    MemoryKind::Feedback,
    MemoryKind::Project,
    MemoryKind::Reference,
    MemoryKind::Note,
    MemoryKind::Reminder,
  ] {
    let n = facets
      .and_then(|fc| fc.kinds.iter().find(|x| x.key == kind_name(k)))
      .map_or(0, |x| x.count);
    if facets.is_some() && n == 0 && f.kind != Some(k) {
      continue;
    }
    children.push(side_row(
      app,
      Some((kind_icon(k), kind_color(k))),
      kind_title(k),
      facets.map(|_| n),
      &format!("memfilter:kind:{}", kind_name(k)),
      f.kind == Some(k),
      inner,
      None,
    ));
  }
  children.push(side_head("IMPORTANCE", theme));
  let imp =
    |from: usize| facets.map(|fc| fc.importance.iter().skip(from).sum::<u64>());
  children.push(side_row(
    app,
    Some((Icon::Star, pal().khaki)),
    "Essential",
    imp(3),
    "memfilter:imp:3",
    f.min_importance == Some(3),
    inner,
    None,
  ));
  children.push(side_row(
    app,
    Some((Icon::Star, with_alpha(pal().khaki, 0.6))),
    "Important and up",
    imp(2),
    "memfilter:imp:2",
    f.min_importance == Some(2),
    inner,
    None,
  ));
  children.push(side_head("REMINDERS AND TIME", theme));
  let rem = [
    (
      Icon::Bell,
      "Due now",
      MemoryReminderFilter::Due,
      "due",
      facets.map(|fc| fc.due_reminders),
    ),
    (
      Icon::Bell,
      "Open reminders",
      MemoryReminderFilter::Open,
      "open",
      facets.map(|fc| fc.open_reminders),
    ),
  ];
  for (icon, label, which, key, n) in rem {
    children.push(side_row(
      app,
      Some((icon, pal().orchid)),
      label,
      n,
      &format!("memfilter:rem:{key}"),
      f.reminders == Some(which),
      inner,
      None,
    ));
  }
  children.push(side_row(
    app,
    Some((Icon::CheckCheck, c.text_disabled)),
    "Done reminders",
    None,
    "memfilter:rem:done",
    f.reminders == Some(MemoryReminderFilter::Done),
    inner,
    None,
  ));
  children.push(side_row(
    app,
    Some((Icon::Clock, pal().turquoise)),
    "Changed this week",
    facets.map(|fc| fc.changed_week),
    "memfilter:recent",
    f.recent,
    inner,
    None,
  ));
  let topics: Vec<_> = facets.map(|fc| fc.about.clone()).unwrap_or_default();
  if !topics.is_empty() {
    children.push(side_head("TOPICS AND FILES", theme));
    for t in topics.iter().take(14) {
      let icon = if t.key.starts_with("file:") {
        Icon::File
      } else {
        Icon::Tag
      };
      children.push(side_row(
        app,
        Some((icon, c.text_disabled)),
        &t.label,
        Some(t.count),
        &format!("memfilter:about:{}", t.key),
        f.about.as_deref() == Some(t.key.as_str()),
        inner,
        None,
      ));
    }
  }
  // What it all takes, and how search works here.
  if let Some(l) = &v.layers {
    let bytes: u64 = l.layers.iter().map(|x| x.bytes).sum();
    let m = &l.meaning;
    let how = match (m.mode.as_str(), m.ready) {
      ("off", _) => "words only",
      (_, true) => "words and meaning",
      _ => "words only for now",
    };
    children.push(ui::spacer_fixed(8.0));
    let mut foot = ui::label(
      &ui::fit(
        &format!("{} on disk · search: {how}", size_text(bytes)),
        FontFace::Sans,
        11.5,
        inner - 12.0,
      ),
      11.5,
      c.text_disabled,
    );
    if let Widget::Label { x, .. } = &mut foot {
      *x = 8.0;
    }
    children.push(ui::row(0.0, 20.0, vec![ui::spacer_fixed(0.0), foot]));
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
  ui::set_id(&mut col, "mem-left");
  col
}

/// The table's columns: where each starts, from the right edge in.
struct Columns {
  title_w: f32,
  layer: Option<f32>,
  kind: Option<f32>,
  stars: f32,
  updated: f32,
  links: Option<f32>,
}

fn columns(width: f32) -> Columns {
  let mut x = width - 8.0;
  let mut take = |w: f32| {
    x -= w;
    x
  };
  let links = (width >= 640.0).then(|| take(44.0));
  let updated = take(62.0);
  let stars = take(52.0);
  let kind = (width >= 560.0).then(|| take(78.0));
  let layer = (width >= 460.0).then(|| take(120.0));
  Columns {
    title_w: x - 34.0 - 8.0,
    layer,
    kind,
    stars,
    updated,
    links,
  }
}

/// The middle: what the list holds (or what to do with the selection),
/// the table's head and the rows.
fn center(app: &App, v: &MemoryView, width: f32, height: f32) -> Widget {
  let list_w = width - 2.0;
  let inner = list_w - gloomy_core::virtual_list::LIST_SCROLLBAR_GUTTER;
  let cols = columns(inner);
  let mut children = vec![bar(app, v, width), head(app, v, &cols, inner)];
  let body_h = height - BAR_H - HEAD_H - 8.0;
  children.push(match empty_state(app, v) {
    Some(w) => {
      let mut holder = ui::column(8.0, vec![ui::spacer_fixed(24.0), w]);
      if let Widget::Container { layout, height, .. } = &mut holder {
        layout.align_items = Align::Center;
        *height = Some(body_h);
      }
      holder
    }
    None => list(app, v, &cols, inner, body_h),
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
    ..
  } = &mut col
  {
    *w = Some(width);
    *h = Some(height);
  }
  ui::set_id(&mut col, "mem-center");
  col
}

/// Loading, nothing there, nothing found, or why the list failed.
fn empty_state(app: &App, v: &MemoryView) -> Option<Widget> {
  let theme = &app.theme;
  let c = &theme.colors;
  if let Some(e) = &v.error {
    return Some(ui::column(
      10.0,
      vec![
        Rich::new()
          .icon(Icon::TriangleAlert, c.error)
          .add(&format!("The notes could not be listed: {e}"), c.text)
          .label(13.5),
        ui::icon_button(
          Icon::RefreshCw,
          "Try again",
          "mem-retry",
          Look::Normal,
          theme,
        ),
      ],
    ));
  }
  let total = match v.total {
    None => {
      return Some(
        Rich::new()
          .spinner(c.info)
          .add("Loading the notes…", c.text_secondary)
          .label(13.5),
      );
    }
    Some(t) => t,
  };
  if total > 0 {
    return None;
  }
  let q = v.query.trim();
  if !q.is_empty() {
    return Some(ui::column(
      6.0,
      vec![
        Rich::new()
          .icon(Icon::Search, c.text_secondary)
          .add(&format!("Nothing found for “{q}”"), c.text)
          .label(14.0),
        ui::label(
          "Fewer or other words, or Esc to see every note.",
          12.5,
          c.text_disabled,
        ),
      ],
    ));
  }
  if v.filter.narrows() || v.filter.layer.is_some() {
    return Some(ui::column(
      8.0,
      vec![
        Rich::new()
          .icon(Icon::SlidersHorizontal, c.text_secondary)
          .add("No notes match these filters.", c.text)
          .label(14.0),
        ui::icon_button(
          Icon::Eraser,
          "Clear the filters",
          "memfilter:clear",
          Look::Normal,
          theme,
        ),
      ],
    ));
  }
  Some(ui::column(
    6.0,
    vec![
      Rich::new()
        .icon(Icon::Egg, pal().sand)
        .add("Nothing remembered yet. An empty nest.", c.text)
        .label(14.0),
      ui::label(
        "chook saves what it learns while it works; New note writes one \
         yourself.",
        12.5,
        c.text_disabled,
      ),
    ],
  ))
}

/// Above the table: how many notes, the filters in effect (each with a
/// ×), the order; with notes selected, what to do with them.
fn bar(app: &App, v: &MemoryView, width: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let n = v.selected.len() as u64;
  let mut children = Vec::new();
  if n > 1 || (n > 0 && v.confirm_forget) {
    children.push(
      Rich::new()
        .icon(Icon::ListChecks, pal().khaki)
        .bold(&format!("{} selected", count(n)), c.text)
        .label(13.5),
    );
    if v.confirm_forget {
      children.push(ui::label(
        &format!("Forget {} for good?", plural(n, "note", "notes")),
        13.5,
        c.text,
      ));
      children.push(ui::icon_button(
        Icon::Trash2,
        "Forget",
        "mem-forget-yes",
        Look::Danger,
        theme,
      ));
      children.push(ui::button("Keep", "mem-forget-no", Look::Normal, theme));
    } else {
      let compact = width < 620.0;
      let label = |t: &'static str| if compact { "" } else { t };
      for (icon, text, action, look) in [
        (Icon::ArrowUp, "Wider", "mem-promote", Look::Normal),
        (
          Icon::ArrowDownToLine,
          "Narrower",
          "mem-demote",
          Look::Normal,
        ),
        (Icon::CheckCheck, "Done", "mem-done-selected", Look::Normal),
        (Icon::Eraser, "Forget", "mem-forget", Look::Danger),
      ] {
        let mut b = ui::icon_button(icon, label(text), action, look, theme);
        ui::ease_hover(&mut b, app.hover(action));
        children.push(b);
      }
    }
    children.push(ui::spacer());
    children.push(ui::icon_button(
      Icon::X,
      "",
      "mem-unselect",
      Look::Flat,
      theme,
    ));
    let mut bar = ui::row(6.0, BAR_H, children);
    if let Widget::Container { style, padding, .. } = &mut bar {
      *style =
        BoxStyle::fill(mix(c.surface, pal().khaki, 0.07)).with_radius(8.0);
      *padding = 1.0;
    }
    return bar;
  }
  let total = v.total.map(|t| t as u64);
  let q = v.query.trim();
  let mut r = Rich::new();
  r = match (total, q.is_empty()) {
    (None, _) => r.add("…", c.text_disabled),
    (Some(t), true) => r.bold(&plural(t, "note", "notes"), c.text),
    (Some(t), false) => {
      r.bold(&format!("{} found", count(t)), pal().khaki).add(
        &format!(" for “{}”", ui::fit(q, FontFace::Sans, 13.0, 160.0)),
        c.text_secondary,
      )
    }
  };
  if let (Some(t), Some(fc)) = (total, &v.facets)
    && (v.filter.narrows() || !q.is_empty())
  {
    r = r.add(&format!(" of {}", count(fc.total)), c.text_disabled);
    let _ = t;
  }
  if v.order() == MemorySort::Rank && !q.is_empty() {
    r = r.add(" · best first", c.text_disabled);
  }
  children.push(r.label(13.0));
  // The filters in effect, each with a ×.
  for (text, action) in active_filters(v) {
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
  if v.loading() && v.total.is_some() {
    children.push(ui::icon(ui::Sign::Spinner, 13.0, c.info));
  }
  if v.mode == MemoryMode::List && v.total.is_some_and(|t| t > 0) {
    children.push(
      hint_line(
        &[("↑↓", "move"), ("Shift", "select"), ("Del", "forget")],
        theme,
      )
      .label(11.5),
    );
  }
  ui::row(8.0, BAR_H, children)
}

/// The filters in effect, as `(text, action that clears it)`.
fn active_filters(v: &MemoryView) -> Vec<(String, String)> {
  let f = &v.filter;
  let mut out = Vec::new();
  if let Some(l) = &f.layer {
    out.push((v.layer_label(l), "memfilter:layer:".to_string()));
  }
  if let Some(k) = f.kind {
    out.push((
      kind_title(k).to_string(),
      format!("memfilter:kind:{}", kind_name(k)),
    ));
  }
  if let Some(i) = f.min_importance {
    let text = if i >= 3 {
      "essential"
    } else {
      "important and up"
    };
    out.push((text.to_string(), format!("memfilter:imp:{i}")));
  }
  if let Some(r) = f.reminders {
    let (text, key) = match r {
      MemoryReminderFilter::Due => ("due now", "due"),
      MemoryReminderFilter::Open => ("open reminders", "open"),
      MemoryReminderFilter::Done => ("done reminders", "done"),
    };
    out.push((text.to_string(), format!("memfilter:rem:{key}")));
  }
  if f.recent {
    out.push(("changed this week".into(), "memfilter:recent".into()));
  }
  if let Some(a) = &f.about {
    let label = a.split_once(':').map_or(a.as_str(), |(_, k)| k);
    out.push((format!("about {label}"), format!("memfilter:about:{a}")));
  }
  out
}

/// The table's head: a click sorts by a column, again the other way.
fn head(app: &App, v: &MemoryView, cols: &Columns, width: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let order = v.order();
  let mut children = Vec::new();
  let mut cell = |x: f32, w: f32, text: &str, col: MemorySort| {
    let on = order == col;
    let arrow = match (on, v.desc) {
      (false, _) => "",
      (true, false) => " ▲",
      (true, true) => " ▼",
    };
    let action = format!("memsort:{}", sort_name(col));
    children.push(ui::hotspot(&action, x - 4.0, 0.0, w, HEAD_H, theme));
    let mut l = ui::label_in(
      &format!("{text}{arrow}"),
      11.5,
      if on { c.text } else { c.text_secondary },
      Some("bold"),
    );
    if let Widget::Label { x: lx, y, .. } = &mut l {
      *lx = x;
      *y = 6.0;
    }
    children.push(l);
  };
  cell(34.0, 90.0, "NAME", MemorySort::Name);
  if let Some(x) = cols.layer {
    cell(x, 110.0, "LAYER", MemorySort::Layer);
  }
  if let Some(x) = cols.kind {
    cell(x, 72.0, "TYPE", MemorySort::Kind);
  }
  cell(cols.stars, 50.0, "IMP.", MemorySort::Importance);
  cell(cols.updated, 60.0, "CHANGED", MemorySort::Updated);
  if let Some(x) = cols.links {
    cell(x, 44.0, "LINKS", MemorySort::Links);
  }
  let mut w = absolute(children, width, HEAD_H);
  if let Widget::Container { style, .. } = &mut w {
    *style = BoxStyle::fill(mix(c.background, c.surface, 0.5)).with_radius(6.0);
  }
  w
}

pub fn sort_name(s: MemorySort) -> &'static str {
  match s {
    MemorySort::Layer => "layer",
    MemorySort::Name => "name",
    MemorySort::Kind => "kind",
    MemorySort::Importance => "importance",
    MemorySort::Updated => "updated",
    MemorySort::Created => "created",
    MemorySort::Used => "used",
    MemorySort::Links => "links",
    MemorySort::Rank => "rank",
  }
}

/// The rows, as a virtual list: every note has its place, only those
/// on show (and a few beyond) are built; the others are empty space of
/// a row's height.
fn list(
  app: &App,
  v: &MemoryView,
  cols: &Columns,
  width: f32,
  height: f32,
) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let total = v.total.unwrap_or(0);
  let h = row_height(v);
  let state = app.mem_list_state();
  let shown = window(state.scroll_y, state.viewport_height(), h, total);
  let regions: HashMap<&str, &MemoryRegion> =
    v.regions.iter().map(|r| (r.id.as_str(), r)).collect();
  let mut items = Vec::with_capacity(total);
  for i in 0..total {
    if !shown.contains(&i) {
      items.push(spacer_row(h));
      continue;
    }
    items.push(match v.row(i) {
      Some(row) => note_row(app, v, row, i, cols, width, h, &regions),
      None => loading_row(theme, width, h, i),
    });
  }
  let mut list = Widget::virtual_list(MEM_LIST_ID, items);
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

fn spacer_row(h: f32) -> Widget {
  let mut s = Widget::container();
  if let Widget::Container { height, .. } = &mut s {
    *height = Some(h);
  }
  s
}

/// A row whose note is on its way.
fn loading_row(theme: &Theme, width: f32, h: f32, i: usize) -> Widget {
  let c = &theme.colors;
  let mut bar = ui::container(
    Layout::default(),
    0.0,
    BoxStyle::fill(with_alpha(c.text_disabled, 0.18)).with_radius(4.0),
    Vec::new(),
  );
  // Bars of a few lengths, so the column does not look like a wall.
  let w = (width * 0.25) + (i % 5) as f32 * width * 0.06;
  set_bounds(&mut bar, 34.0, (h - 10.0) / 2.0, w, 10.0);
  absolute(vec![bar], width, h)
}

/// One note as a row of the table.
#[allow(clippy::too_many_arguments)]
fn note_row(
  app: &App,
  v: &MemoryView,
  row: &MemoryRow,
  i: usize,
  cols: &Columns,
  width: f32,
  h: f32,
  regions: &HashMap<&str, &MemoryRegion>,
) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let f = &row.fact;
  let action = format!("memrow:{i}");
  let selected = v.selected.contains_key(&row.r);
  let cursor = v.cursor == Some(i);
  let shown = v.shown.as_deref() == Some(row.r.as_str());
  let dragged = app.mem_drag().is_some_and(|d| d.refs.contains(&row.r));
  let bg = if selected {
    mix(c.surface, c.primary, 0.13)
  } else if i % 2 == 1 {
    mix(c.background, c.surface, 0.35)
  } else {
    with_alpha(c.background, 0.0)
  };
  let mut b = ui::button_sized("", &action, Look::Flat, theme, width, h);
  if let Widget::Button { style, .. } = &mut b {
    let mut idle = BoxStyle::fill(bg).with_radius(5.0);
    if cursor || shown {
      idle = idle.with_border(with_alpha(c.primary, 0.8), 1.0);
    }
    style.hover = BoxStyle::fill(mix(bg, c.text, 0.06))
      .with_radius(5.0)
      .with_border(
        idle.border.as_ref().map_or(bg, |b| b.color),
        idle.border.as_ref().map_or(0.0, |b| b.width),
      );
    style.active = style.hover.clone();
    style.idle = idle;
  }
  set_bounds(&mut b, 0.0, 0.0, width, h);
  let mut children = vec![b];
  let line_y = if h > ROW_H { 5.0 } else { (h - 17.0) / 2.0 };
  let mut put = |mut w: Widget, x: f32, y: f32| {
    if let Widget::Label { x: lx, y: ly, .. } = &mut w {
      *lx = x;
      *ly = y;
    }
    children.push(w);
  };
  // Kind, or a reminder's bell.
  let (icon, color) = match &f.reminder {
    Some(r) if r.done.is_none() => (Icon::Bell, pal().orchid),
    Some(_) => (Icon::CheckCheck, c.text_disabled),
    None => (kind_icon(f.kind), kind_color(f.kind)),
  };
  put(ui::icon(icon, 14.0, color), 10.0, line_y + 1.0);
  // Name and description in one cell, the matched words marked.
  let matched: &[String] = row.found.as_ref().map_or(&[], |x| &x.matched);
  let name_w = (cols.title_w * 0.42)
    .min(gloomy_core::fonts::measure(FontFace::SansBold, 13.0, &f.name) + 4.0);
  let name = ui::fit(&f.name, FontFace::SansBold, 13.0, name_w);
  let desc_w = (cols.title_w - name_w - 12.0).max(0.0);
  let desc = ui::fit(&f.description, FontFace::Sans, 12.5, desc_w);
  let mut title = highlighted(&name, matched, c.text).label(13.0);
  if let Widget::Label { font, .. } = &mut title {
    *font = Some("bold".into());
  }
  put(title, 34.0, line_y);
  put(
    highlighted(&desc, matched, c.text_secondary).label(12.5),
    34.0 + name_w + 10.0,
    line_y + 0.5,
  );
  if let Some(x) = cols.layer {
    let helper = regions.get(f.layer.as_str()).is_some_and(|r| r.helper);
    let label = ui::fit(&f.region_label, FontFace::Sans, 12.0, 100.0);
    put(
      Rich::new()
        .add("● ", layer_color(f.region, helper))
        .add(&label, c.text_secondary)
        .label(12.0),
      x,
      line_y + 1.0,
    );
  }
  if let Some(x) = cols.kind {
    put(
      ui::label(
        kind_name(f.kind),
        12.0,
        mix(kind_color(f.kind), c.text, 0.2),
      ),
      x,
      line_y + 1.0,
    );
  }
  put(
    stars(f.importance, theme).label(10.5),
    cols.stars,
    line_y + 2.0,
  );
  put(
    ui::label(&short_age(app, &f.updated), 12.0, c.text_secondary),
    cols.updated,
    line_y + 1.0,
  );
  if let Some(x) = cols.links {
    let n = f.links.unwrap_or(0);
    let text = if n == 0 {
      "–".to_string()
    } else {
      n.to_string()
    };
    put(
      ui::label(&text, 12.0, c.text_disabled),
      x + 6.0,
      line_y + 1.0,
    );
  }
  // Why a search found it.
  if let Some(found) = &row.found
    && h > ROW_H
  {
    let why = Rich::new();
    let why = match found.via {
      MemoryVia::Meaning => why
        .icon(Icon::Sparkles, pal().orchid)
        .add("similar meaning  ", pal().orchid),
      MemoryVia::Link => why
        .icon(Icon::Split, c.text_secondary)
        .add("linked  ", c.text_secondary),
      MemoryVia::Entity => why
        .icon(Icon::File, c.text_secondary)
        .add("about it  ", c.text_secondary),
      _ => why,
    };
    let used = why.width(11.5);
    let reasons = ui::fit(
      &found.reasons.join(" · "),
      FontFace::Sans,
      11.5,
      (cols.title_w + 30.0 - used).max(60.0),
    );
    put(
      why
        .add(&reasons, mix(pal().khaki, c.text_secondary, 0.3))
        .label(11.5),
      34.0,
      26.0,
    );
  }
  let mut w = absolute(children, width, h);
  let id = format!("memrow:{i}");
  ui::set_id(&mut w, &id);
  if dragged {
    app.effect(&id, Effect::fade(0.35));
  } else if app.mem_arriving(&row.r) {
    let t = app.tween_from(&format!("arrive:{}", row.r), 0.0, 1.0, 0.9);
    app.effect(&id, Effect::fade(0.4 + 0.6 * t));
  }
  w
}

/// The ghost of the dragged rows, under the pointer (in the overlay).
pub fn drag_ghost(app: &App) -> Option<Widget> {
  let d = app.mem_drag()?;
  let v = app.model.memory()?;
  let theme = &app.theme;
  let c = &theme.colors;
  let f = v.fact(d.refs.first()?)?;
  let w = 260.0;
  let h = 54.0;
  let what = if d.refs.len() > 1 {
    format!("{} notes", count(d.refs.len() as u64))
  } else {
    ui::fit(&f.name, FontFace::SansBold, 13.0, w - 40.0)
  };
  let target = d
    .over
    .as_ref()
    .filter(|o| v.droppable(o) && **o != d.from)
    .map(|o| v.layer_label(o));
  let hint = match target {
    Some(label) => Rich::new()
      .icon(Icon::CornerDownRight, c.primary)
      .add(&format!("keep in {label}"), c.text),
    None => Rich::new().add("drop on a layer on the left", c.text_secondary),
  };
  let mut name = Rich::new()
    .icon(kind_icon(f.kind), kind_color(f.kind))
    .bold(&what, c.text)
    .label(13.0);
  if let Widget::Label { x, y, .. } = &mut name {
    *x = 10.0;
    *y = 8.0;
  }
  let mut hl = hint.label(12.0);
  if let Widget::Label { x, y, .. } = &mut hl {
    *x = 10.0;
    *y = 30.0;
  }
  let mut ghost = absolute(vec![name, hl], w, h);
  if let Widget::Container { style, .. } = &mut ghost {
    *style = BoxStyle::fill(c.surface)
      .with_radius(8.0)
      .with_border(c.primary, 1.0)
      .with_shadow((0.0, 8.0), 20.0, (0.0, 0.0, 0.0, 0.5));
  }
  let x = (d.pos.x + 12.0).clamp(4.0, (app.size.x - w - 8.0).max(4.0));
  let y = (d.pos.y + 8.0).clamp(4.0, (app.size.y - h - 8.0).max(4.0));
  let mut layer = absolute(vec![ghost], app.size.x, app.size.y);
  if let Widget::Container { children, .. } = &mut layer
    && let Some(g) = children.first_mut()
  {
    set_bounds(g, x, y, w, h);
  }
  Some(layer)
}

/// `2026-11-20`, from an RFC 3339 time.
fn day(rfc: &str) -> &str {
  rfc.get(..10).unwrap_or(rfc)
}

/// The note on show: what it is, its text, its links (a click shows the
/// note linked), what it is about (a click lists the notes about it),
/// its history and what can be done with it. Or the form for a new or
/// changed note.
fn details(app: &App, v: &MemoryView, pane_w: f32, height: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let inner = pane_w - 28.0;
  let mut children = Vec::new();
  if let Some(edit) = &v.edit {
    children = note_form(app, edit, inner);
  } else if let Some(d) = &v.details {
    children = shown_note(app, v, d, inner);
  } else {
    let mut head = vec![
      Rich::new()
        .spinner(c.info)
        .add("loading the note…", c.text_secondary)
        .label(13.0),
      ui::spacer(),
    ];
    head.push(ui::icon_button(
      Icon::X,
      "",
      "mem-unselect-note",
      Look::Flat,
      theme,
    ));
    children.push(ui::row(8.0, 32.0, head));
  }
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
    width,
    height: h,
    scrollable,
    ..
  } = &mut pane
  {
    *width = Some(pane_w);
    *h = Some(height);
    *scrollable = true;
  }
  ui::set_id(&mut pane, "mem-pane");
  let shown = app.tween_from("mem-pane-in", 0.0, 1.0, motion::ARRIVE);
  app.effect(
    "mem-pane",
    Effect::fade(shown).shifted((1.0 - shown) * 30.0, 0.0),
  );
  pane
}

fn section(text: &str, theme: &Theme) -> Widget {
  ui::label_in(text, 11.5, theme.colors.text_disabled, Some("bold"))
}

fn shown_note(
  app: &App,
  v: &MemoryView,
  d: &MemoryFactDetails,
  inner: f32,
) -> Vec<Widget> {
  let theme = &app.theme;
  let c = &theme.colors;
  let f: &MemoryFact = &d.fact;
  let r = fact_ref(f);
  let mut children = Vec::new();
  let mut head = vec![
    ui::icon(kind_icon(f.kind), 17.0, kind_color(f.kind)),
    ui::label_in(
      &ui::fit(&f.name, FontFace::SansBold, 15.0, inner - 80.0),
      15.0,
      c.text,
      Some("bold"),
    ),
    ui::spacer(),
  ];
  let mut close =
    ui::icon_button(Icon::X, "", "mem-unselect-note", Look::Flat, theme);
  ui::ease_hover(&mut close, app.hover("mem-unselect-note"));
  head.push(close);
  children.push(ui::row(8.0, 32.0, head));
  let own = v.regions.iter().find(|x| x.id == f.layer);
  let helper = own.is_some_and(|x| x.helper);
  let meta = Rich::new()
    .add(kind_name(f.kind), kind_color(f.kind))
    .add(" · ", c.text_disabled)
    .add("● ", layer_color(f.region, helper))
    .add(&f.region_label, c.text_secondary)
    .add(" · ", c.text_disabled)
    .append(stars(f.importance, theme));
  children.push(meta.label(12.5));
  if let Some(rem) = &f.reminder {
    let (text, button) = match &rem.done {
      Some(_) => (
        "done".to_string(),
        ("Open again", format!("mem-reopen:{r}")),
      ),
      None => (
        format!("comes up {}", rem.when.as_deref().unwrap_or("any time")),
        ("Done", format!("mem-done:{r}")),
      ),
    };
    children.push(ui::row(
      8.0,
      32.0,
      vec![
        Rich::new()
          .icon(Icon::Bell, pal().orchid)
          .add(&text, pal().orchid)
          .label(13.0),
        ui::spacer(),
        ui::icon_button(Icon::Check, button.0, &button.1, Look::Normal, theme),
      ],
    ));
  }
  let found = v
    .row_of(&r)
    .and_then(|i| v.row(i))
    .and_then(|row| row.found.clone());
  let matched: &[String] = found.as_ref().map_or(&[], |x| &x.matched);
  children.push(ui::markdown(
    Some("mem-desc-view".into()),
    &highlighted(&f.description, matched, c.text)
      .text()
      .replace('*', "\\*"),
    small_md(theme, c.text, 14.0),
  ));
  if let Some(x) = &found {
    children.push(ui::label(
      &ui::fit(
        &format!("found: {}", x.reasons.join("; ")),
        FontFace::Sans,
        12.0,
        inner,
      ),
      12.0,
      pal().khaki,
    ));
  }
  if !d.body.trim().is_empty() {
    children.push(ui::markdown(
      Some("memory-body".into()),
      &wiki_links(&d.body),
      small_md(theme, c.text_secondary, 13.0),
    ));
  }
  // Links: a click shows the note at the other end.
  let links: Vec<(String, &str, bool)> = d
    .links_out
    .iter()
    .map(|l| (l.name.clone(), l.rel.as_str(), true))
    .chain(
      d.links_in
        .iter()
        .map(|l| (l.name.clone(), l.rel.as_str(), false)),
    )
    .collect();
  if !links.is_empty() || !d.dangling.is_empty() {
    children.push(section("LINKS", theme));
    for (name, rel, out) in links {
      let rel_text = if out {
        format!("{rel} →")
      } else {
        format!("← {rel}")
      };
      let action = format!("memlink:{name}");
      let mut row = ui::clickable_row(
        inner,
        26.0,
        vec![
          (6.0, ui::label(&rel_text, 11.5, c.text_disabled)),
          (
            96.0,
            ui::label(
              &ui::fit(&name, FontFace::Sans, 12.5, inner - 104.0),
              12.5,
              c.info,
            ),
          ),
        ],
        &action,
        false,
        theme,
      );
      ui::ease_hover_row(&mut row, app.hover(&action));
      children.push(row);
    }
    for name in &d.dangling {
      children.push(ui::label(
        &format!("→ {name} (not written yet)"),
        12.0,
        c.text_disabled,
      ));
    }
  }
  if !d.about.is_empty() {
    children.push(section("ABOUT", theme));
    let mut chips = Vec::new();
    for e in &d.about {
      let label = e.split_once(':').map_or(e.as_str(), |(_, k)| k);
      let mut b = ui::button_sized(
        &ui::fit(label, FontFace::Sans, 13.0, 180.0),
        &format!("memfilter:about:{e}"),
        Look::Normal,
        theme,
        (gloomy_core::fonts::measure(FontFace::Sans, 13.0, label) + 22.0)
          .min(200.0),
        26.0,
      );
      if let Widget::Button { style, .. } = &mut b {
        style.idle = style.idle.clone().with_radius(13.0);
      }
      chips.push(b);
    }
    children.extend(wrapped(chips, inner));
  }
  // History.
  children.push(section("HISTORY", theme));
  let mut hist = vec![format!("written {} by {}", day(&f.created), f.source)];
  if f.updated != f.created {
    hist.push(format!(
      "changed {} ({} ago)",
      day(&f.updated),
      short_age(app, &f.updated)
    ));
  }
  match (&f.last_used, f.use_count) {
    (Some(u), n) if n > 0 => hist.push(format!(
      "used {} time{}, last {}",
      n,
      if n == 1 { "" } else { "s" },
      day(u)
    )),
    _ => hist.push("not used by the model yet".into()),
  }
  for h in hist {
    children.push(ui::label(&h, 12.0, c.text_secondary));
  }
  if let Some(new) = &d.superseded_by {
    let action = format!("memlink:{new}");
    let mut row = ui::clickable_row(
      inner,
      26.0,
      vec![(
        6.0,
        ui::label(
          &format!(
            "replaced by {new}{}",
            d.superseded_reason
              .as_deref()
              .map(|r| format!(": {r}"))
              .unwrap_or_default()
          ),
          12.0,
          c.info,
        ),
      )],
      &action,
      false,
      theme,
    );
    ui::ease_hover_row(&mut row, app.hover(&action));
    children.push(row);
  }
  // What can be done with it.
  let changeable = own.is_none_or(|x| x.writable);
  let mut buttons = Vec::new();
  if v.confirm_forget && v.selected.len() <= 1 {
    buttons.push(ui::label("Forget it for good?", 13.0, c.text));
    buttons.push(ui::icon_button(
      Icon::Trash2,
      "Forget",
      "mem-forget-yes",
      Look::Danger,
      theme,
    ));
    buttons.push(ui::button("Keep", "mem-forget-no", Look::Normal, theme));
    children.push(ui::row_end(8.0, 34.0, buttons));
  } else {
    if changeable {
      buttons.push(ui::icon_button(
        Icon::Pencil,
        "Edit",
        "mem-edit",
        Look::Normal,
        theme,
      ));
      // The whole note in the editor pane, beside the conversation.
      buttons.push(ui::icon_button(
        Icon::Maximize2,
        "Open in the editor",
        "mem-editor",
        Look::Normal,
        theme,
      ));
    }
    if changeable || helper {
      buttons.push(ui::icon_button(
        Icon::Eraser,
        "Forget",
        "mem-forget-one",
        Look::Danger,
        theme,
      ));
    }
    children.push(ui::row_end(8.0, 34.0, buttons));
    // Move to another layer.
    let targets: Vec<&MemoryRegion> = v
      .regions
      .iter()
      .filter(|x| x.writable && !x.helper && x.id != f.layer)
      .collect();
    if !targets.is_empty() {
      children.push(section("KEEP IN", theme));
      let mut moves = Vec::new();
      for t in targets {
        let action = format!("mem-move-one:{}", t.id);
        let mut b = ui::icon_button(
          layer_icon(t),
          &ui::fit(&t.label, FontFace::Sans, 13.0, 150.0),
          &action,
          Look::Flat,
          theme,
        );
        ui::ease_hover(&mut b, app.hover(&action));
        moves.push(b);
      }
      children.extend(wrapped(moves, inner));
    }
  }
  if helper {
    children.push(ui::label(
      "A helper's own note: keep it in a layer to use it here.",
      12.0,
      c.text_disabled,
    ));
  }
  children
}

/// `[[name]]` links of a body in bold (the links themselves are listed
/// under it, to be clicked).
fn wiki_links(body: &str) -> String {
  let mut out = String::with_capacity(body.len());
  let mut rest = body;
  while let Some(at) = rest.find("[[") {
    let Some(end) = rest[at + 2..].find("]]") else {
      break;
    };
    let name = &rest[at + 2..at + 2 + end];
    out.push_str(&rest[..at]);
    if name.contains('\n') || name.is_empty() {
      out.push_str(&rest[at..at + 4 + end]);
    } else {
      out.push_str(&format!("**{name}**"));
    }
    rest = &rest[at + 4 + end..];
  }
  out.push_str(rest);
  out
}

fn kind_title(k: MemoryKind) -> &'static str {
  match k {
    MemoryKind::User => "About you",
    MemoryKind::Feedback => "Feedback",
    MemoryKind::Project => "Project facts",
    MemoryKind::Reference => "References",
    MemoryKind::Note => "Notes",
    MemoryKind::Reminder => "Reminders",
  }
}

/// Whether `s` names a column to sort by.
pub fn parse_sort(s: &str) -> Option<MemorySort> {
  [
    MemorySort::Layer,
    MemorySort::Name,
    MemorySort::Kind,
    MemorySort::Importance,
    MemorySort::Updated,
    MemorySort::Created,
    MemorySort::Used,
    MemorySort::Links,
    MemorySort::Rank,
  ]
  .into_iter()
  .find(|x| sort_name(*x) == s)
}

pub fn kind_color(k: MemoryKind) -> Color {
  let p = pal();
  match k {
    MemoryKind::User => p.khaki,
    MemoryKind::Feedback => p.orange,
    MemoryKind::Project => p.lime,
    MemoryKind::Reference => p.turquoise,
    MemoryKind::Note => p.grey70,
    MemoryKind::Reminder => p.orchid,
  }
}

pub fn kind_name(k: MemoryKind) -> &'static str {
  match k {
    MemoryKind::User => "user",
    MemoryKind::Feedback => "feedback",
    MemoryKind::Project => "project",
    MemoryKind::Reference => "reference",
    MemoryKind::Note => "note",
    MemoryKind::Reminder => "reminder",
  }
}

pub fn kind_icon(k: MemoryKind) -> Icon {
  match k {
    MemoryKind::User => Icon::User,
    MemoryKind::Feedback => Icon::MessageSquare,
    MemoryKind::Project => Icon::FolderGit2,
    MemoryKind::Reference => Icon::BookOpen,
    MemoryKind::Note => Icon::StickyNote,
    MemoryKind::Reminder => Icon::Bell,
  }
}

/// The colour of a layer's nodes and markers.
pub fn layer_color(kind: MemoryRegionKind, helper: bool) -> Color {
  let p = pal();
  if helper {
    return p.grey70;
  }
  match kind {
    MemoryRegionKind::Global => p.khaki,
    MemoryRegionKind::Project => p.lime,
    MemoryRegionKind::Workspace => p.turquoise,
    MemoryRegionKind::Agent => p.lavender,
  }
}

fn stars(importance: u8, theme: &Theme) -> Rich {
  (0..3).fold(Rich::new(), |r, n| {
    let lit = n < importance;
    r.add(
      &Icon::Star.text(),
      if lit {
        pal().khaki
      } else {
        theme.colors.text_disabled
      },
    )
  })
}

/// `3 d`, `5 mo` since an RFC 3339 time.
fn short_age(app: &App, rfc: &str) -> String {
  let now = app
    .now_override
    .unwrap_or_else(|| chrono_now().unwrap_or_default());
  let Some(t) = super::rfc3339_secs(rfc) else {
    return String::new();
  };
  super::age(now - t)
}

fn chrono_now() -> Option<i64> {
  std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .ok()
    .map(|d| d.as_secs() as i64)
}

fn size_text(b: u64) -> String {
  match b {
    b if b < 1024 => format!("{b} B"),
    b if b < 1024 * 1024 => format!("{} KiB", b.div_ceil(1024)),
    b => format!("{:.1} MiB", b as f64 / 1048576.0),
  }
}

/// `text` with the words in `matched` bold in the highlight colour.
fn highlighted(text: &str, matched: &[String], base: Color) -> Rich {
  if matched.is_empty() {
    return Rich::new().add(text, base);
  }
  let mut out = Rich::new();
  let mut word = String::new();
  let mut rest = String::new();
  let flush = |out: Rich, word: &mut String, rest: &mut String| -> Rich {
    let mut out = out;
    if !rest.is_empty() {
      out = out.add(rest, base);
      rest.clear();
    }
    if !word.is_empty() {
      out = if matched.iter().any(|m| *m == word.to_lowercase()) {
        out.bold(word, pal().khaki)
      } else {
        out.add(word, base)
      };
      word.clear();
    }
    out
  };
  for ch in text.chars() {
    if ch.is_alphanumeric() {
      if !rest.is_empty() {
        out = flush(out, &mut String::new(), &mut rest);
      }
      word.push(ch);
    } else {
      if !word.is_empty() {
        out = flush(out, &mut word, &mut String::new());
      }
      rest.push(ch);
    }
  }
  flush(out, &mut word, &mut rest)
}

fn field(
  id: &str,
  value: &str,
  placeholder: &str,
  lines: (usize, usize),
  submit: SubmitMode,
  mono: bool,
  theme: &Theme,
) -> Widget {
  let mut w = Widget::text_area(id);
  if let Widget::TextArea {
    placeholder: p,
    min_lines,
    max_lines,
    style,
    value: v,
    submit: s,
    monospace,
    font_size,
    clear_on_submit,
    ..
  } = &mut w
  {
    *p = placeholder.into();
    *min_lines = lines.0;
    *max_lines = lines.1;
    *style = TextAreaStyle::from_theme(theme);
    style.padding = 8.0;
    *v = value.to_string();
    *s = submit;
    *clear_on_submit = false;
    if mono {
      *monospace = true;
      *font_size = ui::text_sizes().code_px(13.0);
    }
  }
  w
}

/// Buttons in rows that fit `inner`.
fn wrapped(buttons: Vec<Widget>, inner: f32) -> Vec<Widget> {
  let mut rows = Vec::new();
  let mut row = Vec::new();
  let mut used = 0.0;
  for b in buttons {
    let w = match &b {
      Widget::Button { width, .. } => width.unwrap_or(60.0),
      Widget::Label { width, .. } => *width,
      _ => 60.0,
    };
    if used + w > inner && !row.is_empty() {
      rows.push(ui::row(6.0, 32.0, std::mem::take(&mut row)));
      used = 0.0;
    }
    used += w + 6.0;
    row.push(b);
  }
  if !row.is_empty() {
    rows.push(ui::row(6.0, 32.0, row));
  }
  rows
}

/// The note form, in the pane: name (new note), kind, importance,
/// description, and the body in the instructions editor's monospace.
fn note_form(app: &App, edit: &MemoryEdit, inner: f32) -> Vec<Widget> {
  let theme = &app.theme;
  let c = &theme.colors;
  let title = match &edit.name {
    Some(name) => format!("Edit {}", name.rsplit('/').next().unwrap_or("")),
    None => "New note".into(),
  };
  let mut children = vec![
    Rich::new()
      .icon(Icon::NotebookPen, pal().khaki)
      .bold(&title, c.text)
      .label(15.0),
  ];
  if edit.name.is_none() {
    children.push(field(
      MEM_NAME_ID,
      &app.mem_name,
      "name, e.g. prefers-short-answers",
      (1, 1),
      SubmitMode::Enter,
      false,
      theme,
    ));
  }
  let mut kinds = Vec::new();
  for k in [
    MemoryKind::User,
    MemoryKind::Feedback,
    MemoryKind::Project,
    MemoryKind::Reference,
    MemoryKind::Note,
  ] {
    let look = if edit.kind == k {
      Look::Selected
    } else {
      Look::Flat
    };
    kinds.push(ui::icon_button(
      kind_icon(k),
      kind_name(k),
      &format!("mem-kind:{}", kind_name(k)),
      look,
      theme,
    ));
  }
  children.extend(wrapped(kinds, inner));
  let mut imp = Vec::new();
  for (n, name) in ["trivia", "normal", "important", "essential"]
    .into_iter()
    .enumerate()
  {
    let look = if edit.importance as usize == n {
      Look::Selected
    } else {
      Look::Flat
    };
    imp.push(ui::button(name, &format!("mem-imp:{n}"), look, theme));
  }
  children.extend(wrapped(imp, inner));
  children.push(field(
    MEM_DESC_ID,
    &app.mem_desc,
    "one line: what it is and when it matters",
    (1, 2),
    SubmitMode::Enter,
    false,
    theme,
  ));
  // The body in the editors' Markdown field (Fira Code, Markdown
  // colours, line numbers and wrapping as the settings say).
  let mut body = field(
    MEM_BODY_ID,
    &app.mem_body,
    "details, in Markdown (optional)",
    (8, 22),
    SubmitMode::CtrlEnter,
    true,
    theme,
  );
  super::editor::markdown_field(app, &mut body);
  children.push(body);
  children.push(
    hint_line(
      &[
        ("Tab", "next field"),
        ("Ctrl+Enter", "saves"),
        ("Esc", "back"),
      ],
      theme,
    )
    .label(12.0),
  );
  children.push(ui::row_end(
    8.0,
    34.0,
    vec![
      ui::icon_button(Icon::Undo2, "Cancel", "mem-cancel", Look::Normal, theme),
      ui::icon_button(Icon::Check, "Save", "mem-save", Look::Primary, theme),
    ],
  ));
  children
}

/// A container of fixed size whose children are placed by hand.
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

/// The link graph: notes as dots coloured by their layer (bigger when
/// more important), what they are about as small squares, links as
/// dotted lines. Names show for a small graph, else for the important
/// and connected notes and around the one on show or under the pointer.
fn graph(app: &App, v: &MemoryView, width: f32, height: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let mut children = Vec::new();
  let mut bg = ui::container(
    Layout::default(),
    0.0,
    BoxStyle::fill(mix(c.background, c.surface, 0.5))
      .with_radius(10.0)
      .with_border(c.border, 1.0),
    Vec::new(),
  );
  set_bounds(&mut bg, 0.0, 0.0, width, height);
  children.push(bg);
  let (Some(g), Some(layout)) = (&v.graph, app.mem_layout()) else {
    let mut l = Rich::new()
      .spinner(c.info)
      .add("drawing the links…", c.text_secondary)
      .label(13.0);
    if let Widget::Label { x, y, .. } = &mut l {
      *x = 16.0;
      *y = 14.0;
    }
    children.push(l);
    return absolute(children, width, height);
  };
  if g.nodes.is_empty() {
    let mut l = Rich::new()
      .icon(Icon::Egg, pal().sand)
      .add("Nothing remembered yet. An empty nest.", c.text_secondary)
      .label(13.0);
    if let Widget::Label { x, y, .. } = &mut l {
      *x = 16.0;
      *y = 14.0;
    }
    children.push(l);
    return absolute(children, width, height);
  }
  let pad = 24.0;
  let at = |i: usize| -> (f32, f32) {
    let b = layout.bodies.get(i).map_or((0.5, 0.5), |b| (b.x, b.y));
    (
      pad + b.0 * (width - 2.0 * pad),
      pad + b.1 * (height - 2.0 * pad - 18.0),
    )
  };
  let regions: HashMap<&str, &MemoryRegion> =
    v.regions.iter().map(|r| (r.id.as_str(), r)).collect();
  let hovered: Option<usize> = app
    .interaction
    .hovered_action
    .as_deref()
    .and_then(|a| a.strip_prefix("memnode:"))
    .and_then(|i| i.parse().ok());
  let selected: Option<usize> = v
    .shown
    .as_ref()
    .and_then(|s| g.nodes.iter().position(|n| &n.key == s));
  let focus: HashSet<usize> =
    [hovered, selected].into_iter().flatten().collect();
  let mut near: HashSet<usize> = focus.clone();
  for e in &g.edges {
    let (a, b) = (e.from as usize, e.to as usize);
    if focus.contains(&a) {
      near.insert(b);
    }
    if focus.contains(&b) {
      near.insert(a);
    }
  }
  // Edges as dots, spaced so the whole graph stays within MAX_DOTS.
  let total_len: f32 = g
    .edges
    .iter()
    .map(|e| {
      let (a, b) = (at(e.from as usize), at(e.to as usize));
      ((a.0 - b.0).powi(2) + (a.1 - b.1).powi(2)).sqrt()
    })
    .sum();
  let spacing = (total_len / MAX_DOTS as f32).max(6.0);
  for e in &g.edges {
    let (a, b) = (e.from as usize, e.to as usize);
    let lit = focus.contains(&a) || focus.contains(&b);
    let color = match e.rel.as_str() {
      "about" => with_alpha(pal().turquoise, if lit { 0.9 } else { 0.35 }),
      "contradicts" => with_alpha(c.error, if lit { 0.95 } else { 0.5 }),
      _ => with_alpha(c.text_secondary, if lit { 0.95 } else { 0.4 }),
    };
    let (pa, pb) = (at(a), at(b));
    let len = ((pa.0 - pb.0).powi(2) + (pa.1 - pb.1).powi(2)).sqrt();
    let step = if lit { 4.0 } else { spacing };
    let n = (len / step) as usize;
    let size = if lit { 2.5 } else { 2.0 };
    for k in 1..n {
      let t = k as f32 / n as f32;
      let mut dot = ui::container(
        Layout::default(),
        0.0,
        BoxStyle::fill(color).with_radius(size / 2.0),
        Vec::new(),
      );
      set_bounds(
        &mut dot,
        pa.0 + (pb.0 - pa.0) * t - size / 2.0,
        pa.1 + (pb.1 - pa.1) * t - size / 2.0,
        size,
        size,
      );
      children.push(dot);
    }
  }
  let mut degree = vec![0usize; g.nodes.len()];
  for e in &g.edges {
    if let Some(d) = degree.get_mut(e.from as usize) {
      *d += 1;
    }
    if let Some(d) = degree.get_mut(e.to as usize) {
      *d += 1;
    }
  }
  let facts = g.nodes.iter().filter(|n| n.fact.is_some()).count();
  let mut labels: Vec<(f32, f32, f32, f32)> = Vec::new();
  let mut label_widgets = Vec::new();
  // Nodes, the important ones last (on top).
  let mut order: Vec<usize> = (0..g.nodes.len()).collect();
  order.sort_by_key(|&i| {
    let imp = g.nodes[i].fact.as_ref().map_or(0, |f| f.importance);
    (focus.contains(&i), imp, degree[i])
  });
  for &i in &order {
    let n = &g.nodes[i];
    let (x, y) = at(i);
    let (color, r, square) = match &n.fact {
      Some(f) => {
        let helper = regions.get(f.layer.as_str()).is_some_and(|r| r.helper);
        (
          layer_color(f.region, helper),
          4.5 + 1.5 * f.importance as f32,
          false,
        )
      }
      None => (pal().turquoise, 3.5, true),
    };
    let r = if focus.contains(&i) { r + 2.0 } else { r };
    if selected == Some(i) {
      let mut ring = ui::container(
        Layout::default(),
        0.0,
        BoxStyle::fill(with_alpha(c.primary, 0.35)).with_radius(r + 5.0),
        Vec::new(),
      );
      set_bounds(
        &mut ring,
        x - r - 5.0,
        y - r - 5.0,
        2.0 * r + 10.0,
        2.0 * r + 10.0,
      );
      children.push(ring);
    }
    let dim = !near.is_empty() && !near.contains(&i);
    let fill = if dim {
      mix(color, c.background, 0.55)
    } else {
      color
    };
    let mut dot = ui::container(
      Layout::default(),
      0.0,
      BoxStyle::fill(fill).with_radius(if square { 1.5 } else { r }),
      Vec::new(),
    );
    set_bounds(&mut dot, x - r, y - r, 2.0 * r, 2.0 * r);
    children.push(dot);
    let action = format!("memnode:{i}");
    let mut hs = ui::hotspot(
      &action,
      x - r - 3.0,
      y - r - 3.0,
      2.0 * r + 6.0,
      2.0 * r + 6.0,
      theme,
    );
    if let Widget::Button { style, .. } = &mut hs {
      style.hover =
        BoxStyle::fill(with_alpha(c.text, 0.12)).with_radius(r + 3.0);
      style.active = style.hover.clone();
    }
    children.push(hs);
    let important = n.fact.as_ref().is_some_and(|f| f.importance >= 2);
    let show = near.contains(&i)
      || facts <= ALL_LABELS
      || (important && degree[i] > 0)
      || degree[i] >= 4;
    if show {
      let text = ui::fit(&n.label, FontFace::Sans, 11.5, 160.0);
      let color = if near.contains(&i) {
        c.text
      } else if dim {
        c.text_disabled
      } else {
        c.text_secondary
      };
      let label = ui::label(&text, 11.5, color);
      let lw = match &label {
        Widget::Label { width, .. } => *width,
        _ => 60.0,
      };
      let (lx, ly) = ((x - lw / 2.0).clamp(4.0, width - lw - 4.0), y + r + 2.0);
      let rect = (lx, ly, lw, 16.0);
      let overlaps = labels.iter().any(|o| {
        rect.0 < o.0 + o.2
          && o.0 < rect.0 + rect.2
          && rect.1 < o.1 + o.3
          && o.1 < rect.1 + rect.3
      });
      if !overlaps || near.contains(&i) {
        labels.push(rect);
        let mut label = label;
        if let Widget::Label { x, y, .. } = &mut label {
          *x = lx;
          *y = ly;
        }
        label_widgets.push(label);
      }
    }
  }
  children.extend(label_widgets);
  // The legend.
  let mut legend = Rich::new();
  for (kind, name) in [
    (MemoryRegionKind::Agent, "agent"),
    (MemoryRegionKind::Workspace, "workspace"),
    (MemoryRegionKind::Project, "project"),
    (MemoryRegionKind::Global, "global"),
  ] {
    legend = legend
      .add("● ", layer_color(kind, false))
      .add(&format!("{name}   "), c.text_secondary);
  }
  legend = legend
    .add("■ ", pal().turquoise)
    .add("file or topic", c.text_secondary);
  if g.left_out > 0 {
    legend = legend.add(
      &format!("   · {} less connected notes left out", g.left_out),
      c.text_disabled,
    );
  }
  let mut l = legend.label(11.5);
  if let Widget::Label { x, y, .. } = &mut l {
    *x = 12.0;
    *y = height - 22.0;
  }
  children.push(l);
  let mut w = absolute(children, width, height);
  ui::set_id(&mut w, "mem-graph");
  let shown = app.tween_from("mem-graph-in", 0.0, 1.0, motion::ARRIVE);
  app.effect("mem-graph", Effect::fade(shown));
  w
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn wiki_links_are_bold() {
    assert_eq!(
      wiki_links("See [[a-b]] and [[c]]; [[open"),
      "See **a-b** and **c**; [[open"
    );
  }

  #[test]
  fn the_window_holds_the_rows_on_show_and_a_few_more() {
    assert_eq!(window(0.0, 300.0, 30.0, 10_000), 0..16);
    assert_eq!(window(3000.0, 300.0, 30.0, 10_000), 94..116);
    assert_eq!(window(3000.0, 300.0, 30.0, 50), 50..50);
    assert_eq!(count(1_234_567), "1,234,567");
  }

  #[test]
  fn matched_words_are_marked() {
    let r = highlighted(
      "Keep answers short, always.",
      &["answers".into()],
      (1.0, 1.0, 1.0, 1.0),
    );
    assert_eq!(r.text(), "Keep answers short, always.");
    let w = highlighted("x", &[], (1.0, 1.0, 1.0, 1.0));
    assert_eq!(w.text(), "x");
  }
}
