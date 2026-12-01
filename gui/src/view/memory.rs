//! The memory view, in place of the conversation: a search box, the open
//! reminders, the knowledge layers side by side as columns of cards (or
//! the link graph of the notes), the numbers of each layer, and the note
//! on show in a pane on the right, edited right there.
//!
//! Cards are dragged to another column to keep a note more widely or
//! more narrowly (the app runs the drag, see `app/memory.rs`); ticked
//! cards move or go together. The helpers' agent layers are listed
//! under the project; their notes can be dragged out, not in. On a
//! narrow window the columns that do not fit fold into strips, which
//! still take a dropped card.

use std::collections::{HashMap, HashSet};

use chook_protocol::{
  MemoryFact, MemoryKind, MemoryLayer, MemoryRegion, MemoryRegionKind,
  MemoryVia,
};
use gloomy_core::animation::Effect;
use gloomy_core::fonts::FontFace;
use gloomy_core::layout::{Align, Direction, Layout};
use gloomy_core::layout_engine::set_bounds;
use gloomy_core::style::BoxStyle;
use gloomy_core::text_area::{SubmitMode, TextAreaStyle};
use gloomy_core::theme::{mix, with_alpha};
use gloomy_core::widget::Color;
use gloomy_core::{Theme, Widget};

use super::{MEM_BODY_ID, MEM_DESC_ID, MEM_NAME_ID, hint_line, pal, small_md};
use crate::app::App;
use crate::model::{MemoryEdit, MemoryMode, MemoryView, fact_ref};
use crate::motion;
use crate::ui::{self, Icon, Look, Rich};

/// The search box.
pub const MEM_SEARCH_ID: &str = "mem-search";
/// Narrowest a column is drawn.
pub const COL_MIN: f32 = 210.0;
/// A folded column.
pub const STRIP_W: f32 = 46.0;
const GAP: f32 = 10.0;
const CARD_H: f32 = 70.0;
/// The note on show, at most.
pub const DETAIL_W: f32 = 380.0;

/// The width of the pane of the note on show.
pub fn detail_width(app: &App) -> f32 {
  (room(app) * 0.34).clamp(300.0, DETAIL_W)
}
/// The graph shows labels for every note up to this many notes.
const ALL_LABELS: usize = 40;
/// At most this many dots draw the graph's edges.
const MAX_DOTS: usize = 5000;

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

fn layer_icon(r: &MemoryRegion) -> Icon {
  match r.kind {
    MemoryRegionKind::Global => Icon::Globe,
    MemoryRegionKind::Project => Icon::FolderGit2,
    MemoryRegionKind::Workspace => Icon::Folder,
    MemoryRegionKind::Agent => Icon::Bot,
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

/// The room the memory view has, beside the sidebar.
pub fn room(app: &App) -> f32 {
  super::main_width(app) - 28.0
}

/// The height of the columns and the graph.
pub fn body_height(app: &App, v: &MemoryView) -> f32 {
  let mut used = 28.0 + 40.0 + 10.0 + 22.0 + 10.0 + 36.0 + 8.0 + 18.0 + 8.0;
  if app.tab_bar_shown() {
    used += 36.0;
  }
  if v.list.as_ref().is_some_and(|l| !l.reminders.is_empty()) {
    used += 34.0 + 8.0;
  }
  if !v.checked.is_empty() {
    used += 34.0 + 8.0;
  }
  (app.size.y - used).max(160.0)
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
  let Some(list) = &v.list else {
    children.push(
      Rich::new()
        .spinner(c.info)
        .add("loading…", c.text_secondary)
        .label(13.0),
    );
    return page(children);
  };
  if !list.enabled {
    let why = list.off.clone().unwrap_or_else(|| "switched off".into());
    children.push(ui::markdown(
      Some("memory-off".into()),
      &format!("{} The memory is off here: {why}", Icon::ShieldOff),
      small_md(theme, c.text_secondary, 13.5),
    ));
    return page(children);
  }
  children.push(summary(app, v));
  if let Some(r) = reminders(app, v, room) {
    children.push(r);
  }
  if let Some(b) = bulk_bar(app, v) {
    children.push(b);
  }
  let height = body_height(app, v);
  let pane = v.selected.is_some() || v.edit.is_some();
  let main_w = if pane {
    room - detail_width(app) - GAP
  } else {
    room
  };
  let mut row = Vec::new();
  row.push(match v.mode {
    MemoryMode::Layers => columns(app, v, main_w, height),
    MemoryMode::Graph => graph(app, v, main_w, height),
  });
  if pane {
    row.push(details(app, v, height));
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

/// Title, search, the two ways to look, a new note, close.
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
    *placeholder = "Search: words, a question, a file…".into();
    *max_lines = 1;
    *style = TextAreaStyle::from_theme(theme);
    style.padding = 7.0;
    *value = app.mem_search.clone();
    *width = Some((room * 0.36).clamp(180.0, 380.0));
    *submit = SubmitMode::Enter;
    *clear_on_submit = false;
  }
  let mode = |icon: Icon, text: &str, m: MemoryMode, action: &str| {
    let look = if v.mode == m {
      Look::Selected
    } else {
      Look::Flat
    };
    let label = if room < 720.0 { "" } else { text };
    let mut b = ui::icon_button(icon, label, action, look, theme);
    ui::ease_hover(&mut b, app.hover(action));
    b
  };
  let mut children = vec![
    ui::icon(Icon::Brain, 18.0, pal().khaki),
    ui::label_in("Memory", 16.0, c.text, Some("bold")),
    ui::spacer_fixed(0.0),
    ui::icon(Icon::Search, 15.0, c.text_secondary),
    search,
    mode(
      Icon::Layers,
      "Layers",
      MemoryMode::Layers,
      "mem-mode:layers",
    ),
    mode(Icon::Map, "Graph", MemoryMode::Graph, "mem-mode:graph"),
    ui::spacer(),
  ];
  let new_label = if room < 720.0 { "" } else { "New note" };
  let mut new =
    ui::icon_button(Icon::Plus, new_label, "mem-new", Look::Normal, theme);
  ui::ease_hover(&mut new, app.hover("mem-new"));
  children.push(new);
  // The large files the model searches, beside the notes.
  let mut docs =
    super::header_button(app, Icon::BookOpen, "", "documents", Look::Flat);
  ui::set_flex(&mut docs, 0.0);
  children.push(docs);
  let mut instr = super::header_button(
    app,
    Icon::NotebookPen,
    "",
    "instructions",
    Look::Flat,
  );
  ui::set_flex(&mut instr, 0.0);
  children.push(instr);
  let mut close = super::header_button(
    app,
    Icon::PanelRightClose,
    "",
    "memory-close",
    Look::Flat,
  );
  ui::set_flex(&mut close, 0.0);
  children.push(close);
  ui::row(8.0, 36.0, children)
}

/// How many notes, in how many layers, found, and meaning search.
fn summary(app: &App, v: &MemoryView) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let list = v.list.as_ref().expect("listed");
  let notes = list.facts.len();
  let mut r = Rich::new().add(
    &format!(
      "{notes} note{} in {} layer{}",
      if notes == 1 { "" } else { "s" },
      list.regions.len(),
      if list.regions.len() == 1 { "" } else { "s" }
    ),
    c.text_secondary,
  );
  if let Some(hits) = &v.results {
    let by_meaning =
      hits.iter().filter(|h| h.via == MemoryVia::Meaning).count();
    r = r.add("  ·  ", c.text_disabled).add(
      &format!("{} found for “{}”", hits.len(), v.query.trim()),
      pal().khaki,
    );
    if by_meaning > 0 {
      r = r
        .add("  ", c.text_disabled)
        .icon(Icon::Sparkles, pal().orchid)
        .add(&format!("{by_meaning} by meaning"), pal().orchid);
    }
  }
  if let Some(l) = &v.layers {
    let m = &l.meaning;
    r = r.add("  ·  ", c.text_disabled);
    r = match (m.mode.as_str(), m.ready) {
      ("off", _) => {
        r.add("words only (meaning search is off)", c.text_disabled)
      }
      (_, true) => r
        .icon(Icon::Sparkles, pal().orchid)
        .add("words and meaning", c.text_secondary),
      _ => r.add(
        &format!(
          "words only for now{}",
          m.note
            .as_deref()
            .map(|n| format!(": {n}"))
            .unwrap_or_default()
        ),
        c.text_disabled,
      ),
    };
  }
  r.label(12.5)
}

/// The open reminders as chips, each with its trigger and a done button.
fn reminders(app: &App, v: &MemoryView, room: f32) -> Option<Widget> {
  let theme = &app.theme;
  let c = &theme.colors;
  let list = v.list.as_ref()?;
  if list.reminders.is_empty() {
    return None;
  }
  let mut children = vec![
    Rich::new()
      .icon(Icon::Bell, pal().orchid)
      .bold("To do", c.text)
      .label(13.0),
  ];
  let mut used = 80.0;
  let mut shown = 0;
  for f in &list.reminders {
    let r = fact_ref(f);
    let when = f
      .reminder
      .as_ref()
      .and_then(|x| x.when.clone())
      .unwrap_or_else(|| "any time".into());
    let text = Rich::new()
      .bold(&ui::fit(&f.name, FontFace::SansBold, 12.5, 180.0), c.text)
      .add(&format!("  {when}"), pal().orchid);
    let w = text.width(12.5) + 54.0;
    if used + w > room - 90.0 {
      break;
    }
    used += w + 6.0;
    shown += 1;
    let mut chip = Vec::new();
    let open = format!("memcard:{r}");
    let mut bg = ui::button_sized("", &open, Look::Flat, theme, w, 28.0);
    if let Widget::Button { style, .. } = &mut bg {
      style.idle = BoxStyle::fill(mix(c.surface, pal().orchid, 0.10))
        .with_radius(14.0)
        .with_border(with_alpha(pal().orchid, 0.35), 1.0);
      style.hover =
        BoxStyle::fill(mix(c.surface, pal().orchid, 0.2)).with_radius(14.0);
    }
    set_bounds(&mut bg, 0.0, 0.0, w, 28.0);
    chip.push(bg);
    let mut label = text.label(12.5);
    if let Widget::Label { x, y, .. } = &mut label {
      *x = 12.0;
      *y = 6.0;
    }
    chip.push(label);
    let done = format!("mem-done:{r}");
    let mut b = ui::icon_button(Icon::Check, "", &done, Look::Flat, theme);
    set_bounds(&mut b, w - 30.0, 3.0, 24.0, 22.0);
    ui::ease_hover(&mut b, app.hover(&done));
    chip.push(b);
    children.push(absolute(chip, w, 28.0));
  }
  let more = list.reminders.len() - shown;
  if more > 0 {
    children.push(ui::label(&format!("+{more} more"), 12.5, c.text_secondary));
  }
  Some(ui::row(6.0, 34.0, children))
}

/// What to do with the ticked notes.
fn bulk_bar(app: &App, v: &MemoryView) -> Option<Widget> {
  let theme = &app.theme;
  let c = &theme.colors;
  if v.checked.is_empty() {
    return None;
  }
  let list = v.list.as_ref()?;
  let n = v.checked.len();
  let mut children = vec![
    Rich::new()
      .icon(Icon::ListChecks, pal().khaki)
      .bold(&format!("{n} ticked"), c.text)
      .label(13.5),
  ];
  if v.confirm_forget {
    children.push(ui::label(
      &format!("Forget {n} note{} for good?", if n == 1 { "" } else { "s" }),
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
    children.push(ui::label("move to", 13.0, c.text_secondary));
    let mut kinds = HashSet::new();
    for r in list.regions.iter().filter(|r| r.writable && !r.helper) {
      // One button per kind: the session's own layer of it.
      if !kinds.insert(format!("{:?}", r.kind)) {
        continue;
      }
      let action = format!("mem-move:{}", r.id);
      let mut b =
        ui::icon_button(layer_icon(r), &r.label, &action, Look::Normal, theme);
      ui::ease_hover(&mut b, app.hover(&action));
      children.push(b);
    }
    children.push(ui::icon_button(
      Icon::Eraser,
      "Forget",
      "mem-forget",
      Look::Danger,
      theme,
    ));
  }
  children.push(ui::spacer());
  children.push(ui::icon_button(
    Icon::X,
    "",
    "mem-untick",
    Look::Flat,
    theme,
  ));
  let mut bar = ui::row(8.0, 34.0, children);
  if let Widget::Container { style, padding, .. } = &mut bar {
    *style = BoxStyle::fill(mix(c.surface, pal().khaki, 0.06)).with_radius(8.0);
    *padding = 2.0;
  }
  Some(bar)
}

/// The columns: the layers the session has, the helpers' under the
/// project; those that do not fit are folded into strips.
fn columns(app: &App, v: &MemoryView, width: f32, height: f32) -> Widget {
  let list = v.list.as_ref().expect("listed");
  let main: Vec<&MemoryRegion> =
    list.regions.iter().filter(|r| !r.helper).collect();
  let helpers: Vec<&MemoryRegion> =
    list.regions.iter().filter(|r| r.helper).collect();
  let first_project = main
    .iter()
    .find(|r| r.kind == MemoryRegionKind::Project)
    .map(|r| r.id.clone());
  let n = main.len().max(1);
  // How many fit at full width; the rest fold.
  let mut full = n;
  while full > 1
    && (full as f32 * COL_MIN
      + (n - full) as f32 * STRIP_W
      + (n - 1) as f32 * GAP)
      > width
  {
    full -= 1;
  }
  let focus = v
    .focus
    .as_ref()
    .and_then(|f| main.iter().position(|r| &r.id == f))
    .unwrap_or(0);
  let start = focus.min(n - full);
  let col_w = ((width - (n - full) as f32 * STRIP_W - (n - 1) as f32 * GAP)
    / full as f32)
    .floor();
  let stats: HashMap<&str, &MemoryLayer> = v
    .layers
    .iter()
    .flat_map(|l| &l.layers)
    .map(|l| (l.id.as_str(), l))
    .collect();
  let mut children = Vec::new();
  for (i, r) in main.iter().enumerate() {
    if i < start || i >= start + full {
      children.push(strip(app, v, r, height));
      continue;
    }
    let under: Vec<&MemoryRegion> = if first_project.as_ref() == Some(&r.id) {
      helpers.clone()
    } else {
      Vec::new()
    };
    children.push(column(app, v, r, &under, &stats, col_w, height));
  }
  // Helpers without a project column: a column of their own.
  if first_project.is_none() && !helpers.is_empty() && full == n {
    for h in &helpers {
      children.push(column(app, v, h, &[], &stats, col_w, height));
    }
  }
  let mut row = ui::container(
    Layout {
      direction: Direction::Row,
      spacing: GAP,
      align_items: Align::Start,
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
  } = &mut row
  {
    *w = Some(width);
    *h = Some(height);
  }
  row
}

/// The drop target's look: highlighted under a dragged card, dimmed
/// when it does not take it.
fn drop_style(app: &App, v: &MemoryView, id: &str) -> (Color, f32) {
  let c = &app.theme.colors;
  match app.mem_drag() {
    Some(d) if d.over.as_deref() == Some(id) && v.droppable(id) => {
      (c.primary, 2.0)
    }
    Some(d) if d.from != id && v.droppable(id) => {
      (with_alpha(c.primary, 0.45), 1.0)
    }
    _ => (c.border, 1.0),
  }
}

fn column(
  app: &App,
  v: &MemoryView,
  r: &MemoryRegion,
  helpers: &[&MemoryRegion],
  stats: &HashMap<&str, &MemoryLayer>,
  width: f32,
  height: f32,
) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let inner = width - 20.0;
  let visible: Vec<&MemoryFact> = v.visible();
  let mut children = vec![column_head(app, r, stats.get(r.id.as_str()), inner)];
  let mine: Vec<&&MemoryFact> =
    visible.iter().filter(|f| f.layer == r.id).collect();
  if mine.is_empty() {
    let text = if v.results.is_some() {
      "nothing found here"
    } else if r.writable {
      "empty: drop a note here"
    } else {
      "empty"
    };
    children.push(ui::label(text, 12.5, c.text_disabled));
  }
  for f in mine {
    children.push(card(app, v, f, inner));
  }
  for h in helpers {
    let theirs: Vec<&&MemoryFact> =
      visible.iter().filter(|f| f.layer == h.id).collect();
    children.push(ui::spacer_fixed(4.0));
    children.push(
      Rich::new()
        .icon(Icon::Bot, pal().grey70)
        .bold(&h.label, c.text_secondary)
        .add(
          &format!("  {} · a helper's own notes", theirs.len()),
          c.text_disabled,
        )
        .label(12.5),
    );
    for f in theirs {
      children.push(card(app, v, f, inner));
    }
  }
  let (border, bw) = drop_style(app, v, &r.id);
  let mut col = ui::container(
    Layout {
      direction: Direction::Column,
      spacing: 8.0,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    10.0,
    BoxStyle::fill(mix(c.background, c.surface, 0.6))
      .with_radius(10.0)
      .with_border(border, bw),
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
  ui::set_id(&mut col, &format!("memcol:{}", r.id));
  col
}

fn size_text(b: u64) -> String {
  match b {
    b if b < 1024 => format!("{b} B"),
    b if b < 1024 * 1024 => format!("{} KiB", b.div_ceil(1024)),
    b => format!("{:.1} MiB", b as f64 / 1048576.0),
  }
}

/// A column's title and numbers.
fn column_head(
  app: &App,
  r: &MemoryRegion,
  stats: Option<&&MemoryLayer>,
  inner: f32,
) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let color = layer_color(r.kind, r.helper);
  let title = Rich::new().icon(layer_icon(r), color).bold(
    &ui::fit(&r.label, FontFace::SansBold, 14.0, inner - 60.0),
    c.text,
  );
  let mut lines = vec![title.label(14.0)];
  if let Some(s) = stats {
    let mut parts = vec![
      format!("{} note{}", s.facts, if s.facts == 1 { "" } else { "s" }),
      size_text(s.bytes),
    ];
    if let Some(n) = &s.newest {
      parts.push(format!("changed {}", short_age(app, n)));
    }
    if s.facts > 0 {
      parts.push(format!(
        "meaning {}/{}",
        s.vectors,
        s.vectors + s.missing_vectors
      ));
    }
    let text = ui::fit(&parts.join(" · "), FontFace::Sans, 11.5, inner);
    lines.push(ui::label(&text, 11.5, c.text_secondary));
  }
  ui::column(2.0, lines)
}

/// A folded column: its icon, its count, and a tooltip; a click unfolds
/// it, a dropped card lands in it.
fn strip(app: &App, v: &MemoryView, r: &MemoryRegion, height: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let action = format!("mem-focus:{}", r.id);
  let (border, bw) = drop_style(app, v, &r.id);
  let mut children = Vec::new();
  let mut b = ui::button_sized("", &action, Look::Flat, theme, STRIP_W, height);
  if let Widget::Button { style, .. } = &mut b {
    style.idle = BoxStyle::fill(mix(c.background, c.surface, 0.6))
      .with_radius(10.0)
      .with_border(border, bw);
    style.hover = BoxStyle::fill(c.hover).with_radius(10.0);
  }
  set_bounds(&mut b, 0.0, 0.0, STRIP_W, height);
  ui::ease_hover(&mut b, app.hover(&action));
  children.push(b);
  let mut icon = ui::icon(layer_icon(r), 18.0, layer_color(r.kind, r.helper));
  if let Widget::Label { x, y, .. } = &mut icon {
    *x = (STRIP_W - 18.0) / 2.0;
    *y = 12.0;
  }
  children.push(icon);
  let n = v
    .list
    .as_ref()
    .map_or(0, |l| l.facts.iter().filter(|f| f.layer == r.id).count());
  let mut count = ui::label(&n.to_string(), 12.0, c.text_secondary);
  if let Widget::Label { x, y, width, .. } = &mut count {
    *x = (STRIP_W - *width) / 2.0;
    *y = 36.0;
  }
  children.push(count);
  let mut w = absolute(children, STRIP_W, height);
  ui::set_id(&mut w, &format!("memcol:{}", r.id));
  w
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

/// A note's card: kind, name, importance, one line of description, age
/// and a reminder's moment; a search's matched words highlighted, a
/// note found by meaning marked. A tick box shows under the pointer or
/// while any card is ticked.
pub fn card(app: &App, v: &MemoryView, f: &MemoryFact, width: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let r = fact_ref(f);
  let action = format!("memcard:{r}");
  let check = format!("memcheck:{r}");
  let selected = v.selected.as_deref() == Some(r.as_str());
  let ticked = v.checked.contains(&r);
  let hit = v.hit(&r);
  let dragged = app.mem_drag().is_some_and(|d| d.refs.contains(&r));
  let hover = app.hover(&action).max(app.hover(&check));
  let mut children = Vec::new();
  let bg = if selected {
    mix(c.surface, c.primary, 0.14)
  } else if ticked {
    mix(c.surface, pal().khaki, 0.08)
  } else {
    c.surface
  };
  let mut b = ui::button_sized("", &action, Look::Flat, theme, width, CARD_H);
  if let Widget::Button { style, .. } = &mut b {
    let edge = if selected {
      c.primary
    } else if hit.is_some_and(|h| h.via == MemoryVia::Meaning) {
      with_alpha(pal().orchid, 0.6)
    } else {
      c.border
    };
    style.idle = BoxStyle::fill(bg).with_radius(8.0).with_border(edge, 1.0);
    style.hover = BoxStyle::fill(mix(bg, c.text, 0.05))
      .with_radius(8.0)
      .with_border(edge, 1.0);
    style.active = style.hover.clone();
  }
  set_bounds(&mut b, 0.0, 0.0, width, CARD_H);
  ui::ease_hover(&mut b, hover);
  children.push(b);
  // Kind icon, or the tick box.
  let show_box = ticked || !v.checked.is_empty() || hover > 0.5;
  if show_box {
    let mut tb = ui::container(
      Layout::default(),
      0.0,
      if ticked {
        BoxStyle::fill(pal().khaki).with_radius(4.0)
      } else {
        BoxStyle::fill(c.background)
          .with_radius(4.0)
          .with_border(c.text_secondary, 1.0)
      },
      Vec::new(),
    );
    set_bounds(&mut tb, 10.0, 10.0, 16.0, 16.0);
    children.push(tb);
    if ticked {
      let mut tick = ui::icon(Icon::Check, 12.0, c.background);
      if let Widget::Label { x, y, .. } = &mut tick {
        *x = 12.0;
        *y = 11.0;
      }
      children.push(tick);
    }
  } else {
    let mut icon = ui::icon(kind_icon(f.kind), 15.0, kind_color(f.kind));
    if let Widget::Label { x, y, .. } = &mut icon {
      *x = 10.0;
      *y = 10.0;
    }
    children.push(icon);
  }
  let matched: &[String] = hit.map_or(&[], |h| h.matched.as_slice());
  let star_w = 46.0;
  let name = ui::fit(&f.name, FontFace::SansBold, 13.5, width - 44.0 - star_w);
  let mut nm = Rich::new().bold(&name, c.text).label(13.5);
  if !matched.is_empty() {
    let words: Vec<String> = matched.to_vec();
    let mut r2 = Rich::new();
    for (i, part) in name.split('-').enumerate() {
      if i > 0 {
        r2 = r2.bold("-", c.text);
      }
      let color = if words.iter().any(|w| w == part) {
        pal().khaki
      } else {
        c.text
      };
      r2 = r2.bold(part, color);
    }
    nm = r2.label(13.5);
  }
  if let Widget::Label { x, y, .. } = &mut nm {
    *x = 34.0;
    *y = 8.0;
  }
  children.push(nm);
  let mut st = stars(f.importance, theme).label(11.0);
  if let Widget::Label { x, y, .. } = &mut st {
    *x = width - star_w - 4.0;
    *y = 10.0;
  }
  children.push(st);
  let desc = ui::fit(&f.description, FontFace::Sans, 12.5, width - 20.0);
  let mut d = highlighted(&desc, matched, c.text_secondary).label(12.5);
  if let Widget::Label { x, y, .. } = &mut d {
    *x = 10.0;
    *y = 29.0;
  }
  children.push(d);
  // The bottom line: age, a reminder's moment, how it was found.
  let mut meta = Rich::new().add(&short_age(app, &f.updated), c.text_disabled);
  if let Some(rem) = &f.reminder {
    meta = meta.add("  ", c.text_disabled);
    meta = match &rem.done {
      Some(_) => meta
        .icon(Icon::CheckCheck, c.text_disabled)
        .add("done", c.text_disabled),
      None => meta
        .icon(Icon::Bell, pal().orchid)
        .add(rem.when.as_deref().unwrap_or("any time"), pal().orchid),
    };
  }
  if let Some(h) = hit {
    meta = meta.add("  ", c.text_disabled);
    meta = match h.via {
      MemoryVia::Meaning => meta
        .icon(Icon::Sparkles, pal().orchid)
        .add("similar meaning", pal().orchid),
      MemoryVia::Link => meta
        .icon(Icon::Split, c.text_secondary)
        .add("linked", c.text_secondary),
      MemoryVia::Entity => meta
        .icon(Icon::File, c.text_secondary)
        .add("about it", c.text_secondary),
      _ => meta,
    };
  }
  if f.superseded {
    meta = meta.add("  superseded", c.text_disabled);
  }
  let mut m = meta.label(11.5);
  if let Widget::Label { x, y, .. } = &mut m {
    *x = 10.0;
    *y = 49.0;
  }
  children.push(m);
  // The tick box takes its own clicks (on top of the card's).
  let mut cb = ui::hotspot(&check, 4.0, 4.0, 28.0, 28.0, theme);
  if let Widget::Button { style, .. } = &mut cb {
    style.hover = BoxStyle::fill(with_alpha(c.hover, 0.0));
    style.active = style.hover.clone();
  }
  children.push(cb);
  let mut w = absolute(children, width, CARD_H);
  let id = format!("memcard:{r}");
  ui::set_id(&mut w, &id);
  // Arriving in a new column: it slides in; while dragged: it fades.
  let arrive = if app.mem_arriving(&r) {
    app.tween_from(&format!("arrive:{r}"), 0.0, 1.0, motion::ARRIVE)
  } else {
    1.0
  };
  let fade = if dragged { 0.35 } else { 1.0 };
  app.effect(
    &id,
    Effect::fade(fade * (0.2 + 0.8 * arrive))
      .shifted(0.0, (1.0 - arrive) * -16.0),
  );
  w
}

/// The ghost of the dragged card(s), under the pointer (in the overlay).
pub fn drag_ghost(app: &App) -> Option<Widget> {
  let d = app.mem_drag()?;
  let v = app.model.memory()?;
  let theme = &app.theme;
  let c = &theme.colors;
  let f = v.fact(d.refs.first()?)?;
  let w = 220.0;
  let mut children = vec![card(app, v, f, w)];
  if d.refs.len() > 1 {
    let mut badge = ui::container(
      Layout::default(),
      0.0,
      BoxStyle::fill(pal().khaki).with_radius(11.0),
      Vec::new(),
    );
    set_bounds(&mut badge, w - 16.0, -8.0, 26.0, 22.0);
    children.push(badge);
    let mut n =
      ui::label_in(&d.refs.len().to_string(), 12.5, c.background, Some("bold"));
    if let Widget::Label { x, y, width, .. } = &mut n {
      *x = w - 3.0 - *width / 2.0;
      *y = -5.0;
    }
    children.push(n);
  }
  let target = d
    .over
    .as_ref()
    .filter(|o| v.droppable(o) && **o != d.from)
    .map(|o| v.layer_label(o));
  let hint = match target {
    Some(label) => Rich::new()
      .icon(Icon::CornerDownRight, c.primary)
      .add(&format!("keep in {label}"), c.text),
    None => Rich::new().add("drop on a layer", c.text_secondary),
  };
  let mut h = hint.label(12.5);
  if let Widget::Label { x, y, .. } = &mut h {
    *x = 4.0;
    *y = CARD_H + 4.0;
  }
  children.push(h);
  let mut ghost = absolute(children, w, CARD_H + 24.0);
  if let Widget::Container { style, .. } = &mut ghost {
    *style =
      BoxStyle::default().with_shadow((0.0, 8.0), 20.0, (0.0, 0.0, 0.0, 0.5));
  }
  // Under the pointer, kept on the window.
  let x = (d.pos.x - 24.0).clamp(4.0, (app.size.x - w - 8.0).max(4.0));
  let y = (d.pos.y - 18.0).clamp(4.0, (app.size.y - CARD_H - 30.0).max(4.0));
  let mut layer = absolute(vec![ghost], app.size.x, app.size.y);
  if let Widget::Container { children, .. } = &mut layer
    && let Some(g) = children.first_mut()
  {
    set_bounds(g, x, y, w, CARD_H + 24.0);
  }
  Some(layer)
}

/// The note on show, or the form for a new or changed one.
fn details(app: &App, v: &MemoryView, height: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let pane_w = detail_width(app);
  let inner = pane_w - 28.0;
  let mut children = Vec::new();
  if let Some(edit) = &v.edit {
    children = note_form(app, edit, inner);
  } else if let Some(f) = v.shown() {
    let r = fact_ref(f);
    let mut head = vec![
      ui::icon(kind_icon(f.kind), 17.0, kind_color(f.kind)),
      ui::label_in(
        &ui::fit(&f.name, FontFace::SansBold, 15.0, inner - 70.0),
        15.0,
        c.text,
        Some("bold"),
      ),
      ui::spacer(),
    ];
    let mut close =
      ui::icon_button(Icon::X, "", "mem-unselect", Look::Flat, theme);
    ui::ease_hover(&mut close, app.hover("mem-unselect"));
    head.push(close);
    children.push(ui::row(8.0, 32.0, head));
    let meta = Rich::new()
      .add(kind_name(f.kind), kind_color(f.kind))
      .add(" · ", c.text_disabled)
      .add(&f.region_label, c.text_secondary)
      .add(" · ", c.text_disabled)
      .append(stars(f.importance, theme))
      .add(" · ", c.text_disabled)
      .add(
        &format!("changed {}", short_age(app, &f.updated)),
        c.text_secondary,
      );
    children.push(meta.label(12.5));
    let by = format!(
      "by {}{}",
      f.source,
      if f.use_count > 0 {
        format!(" · used {} times", f.use_count)
      } else {
        String::new()
      }
    );
    children.push(ui::label(&by, 12.0, c.text_disabled));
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
          ui::icon_button(
            Icon::Check,
            button.0,
            &button.1,
            Look::Normal,
            theme,
          ),
        ],
      ));
    }
    let hit = v.hit(&r);
    let desc = highlighted(
      &f.description,
      hit.map_or(&[], |h| h.matched.as_slice()),
      c.text,
    );
    children.push(ui::markdown(
      Some("mem-desc-view".into()),
      &desc.text().replace('*', "\\*"),
      small_md(theme, c.text, 14.0),
    ));
    if let Some(h) = hit {
      children.push(ui::label(
        &ui::fit(
          &format!("found: {}", h.reasons.join("; ")),
          FontFace::Sans,
          12.0,
          inner,
        ),
        12.0,
        pal().khaki,
      ));
    }
    match &v.details {
      Some(d) if d.fact.name == f.name => {
        if !d.body.trim().is_empty() {
          let body: String = d.body.chars().take(4000).collect();
          children.push(ui::markdown(
            Some("memory-body".into()),
            &body,
            small_md(theme, c.text_secondary, 13.0),
          ));
        }
        let links: Vec<String> = d
          .links_out
          .iter()
          .chain(&d.links_in)
          .map(|l| format!("{} [{}]", l.rel, l.name))
          .collect();
        if !links.is_empty() {
          children.push(ui::markdown(
            Some("memory-links".into()),
            &format!("*Links:* {}", links.join(", ")),
            small_md(theme, c.text_secondary, 12.5),
          ));
        }
        if !d.about.is_empty() {
          children.push(ui::markdown(
            Some("memory-about".into()),
            &format!("*About:* {}", d.about.join(", ")),
            small_md(theme, c.text_secondary, 12.5),
          ));
        }
        if let Some(new) = &d.superseded_by {
          children.push(ui::label(
            &format!("superseded by {new}"),
            12.5,
            c.text_disabled,
          ));
        }
      }
      _ => children.push(
        Rich::new()
          .spinner(c.info)
          .add("loading…", c.text_secondary)
          .label(12.5),
      ),
    }
    let own = v
      .list
      .as_ref()
      .and_then(|l| l.regions.iter().find(|x| x.id == f.layer));
    let changeable = own.is_none_or(|x| x.writable);
    let helper = own.is_some_and(|x| x.helper);
    let mut buttons = Vec::new();
    if v.confirm_forget && v.checked.is_empty() {
      buttons.push(ui::label("Forget it for good?", 13.0, c.text));
      buttons.push(ui::icon_button(
        Icon::Trash2,
        "Forget",
        "mem-forget-yes",
        Look::Danger,
        theme,
      ));
      buttons.push(ui::button("Keep", "mem-forget-no", Look::Normal, theme));
    } else {
      if changeable || helper {
        buttons.push(ui::icon_button(
          Icon::Eraser,
          "",
          "mem-forget",
          Look::Danger,
          theme,
        ));
      }
      if changeable && v.details.is_some() {
        buttons.push(ui::icon_button(
          Icon::SquarePen,
          "",
          "mem-editor",
          Look::Flat,
          theme,
        ));
        buttons.push(ui::icon_button(
          Icon::Pencil,
          "Edit",
          "mem-edit",
          Look::Normal,
          theme,
        ));
      }
    }
    children.push(ui::row_end(8.0, 34.0, buttons));
    if helper {
      children.push(ui::label(
        "A helper's own note: drag it to a layer to keep it there.",
        12.0,
        c.text_disabled,
      ));
    }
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
  children.push(field(
    MEM_BODY_ID,
    &app.mem_body,
    "details, in Markdown (optional)",
    (6, 14),
    SubmitMode::CtrlEnter,
    true,
    theme,
  ));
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
  let regions: HashMap<&str, &MemoryRegion> = v
    .list
    .iter()
    .flat_map(|l| &l.regions)
    .map(|r| (r.id.as_str(), r))
    .collect();
  let hovered: Option<usize> = app
    .interaction
    .hovered_action
    .as_deref()
    .and_then(|a| a.strip_prefix("memnode:"))
    .and_then(|i| i.parse().ok());
  let selected: Option<usize> = v
    .selected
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
