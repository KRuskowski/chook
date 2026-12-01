//! The sidebar on the right: the session's agents (chook itself and its
//! helpers) and the project's other workspaces, as in Claude Code. Each
//! entry shows its state (pulsing while it works), its short name, what
//! it does now, its tokens, cost and time, and a marker when it waits
//! for an answer (an approval, or the answer to its question) or carries
//! a warning it reported. A click shows it in the main view; the pointer
//! on it brings out its actions, a right click lists them. Under the
//! agents, the newest entries of the team board, a click away from the
//! board's view. The left edge is dragged to change the width.

use super::*;

/// Height of one entry.
const ROW_H: f32 = 50.0;
/// Width of the edge that is dragged.
const EDGE: f32 = 6.0;

/// The sidebar, when it shows.
pub fn sidebar(app: &App) -> Option<Widget> {
  if !app.sidebar_shown() {
    return None;
  }
  let theme = &app.theme;
  let c = &theme.colors;
  let width = app.settings.sidebar_width;
  let inner = width - EDGE - 20.0;
  let m = &app.model;
  let mut close =
    header_button(app, Icon::PanelRightClose, "", "sidebar:toggle", Look::Flat);
  ui::set_flex(&mut close, 0.0);
  let title = app
    .dir
    .as_ref()
    .and_then(|d| d.file_name())
    .map(|n| n.to_string_lossy().into_owned())
    .unwrap_or_else(|| "chook".into());
  let mut head = vec![
    ui::icon(Icon::Users, 15.0, pal().khaki),
    ui::label_in(
      &ui::fit(&title, FontFace::SansBold, 14.0, inner - 100.0),
      14.0,
      c.text,
      Some("bold"),
    ),
    ui::spacer(),
  ];
  // What the agents remember, from here too.
  if m.status.as_ref().and_then(|s| s.memory.as_ref()).is_some() {
    let mut memory = header_button(app, Icon::Brain, "", "memory", Look::Flat);
    ui::set_flex(&mut memory, 0.0);
    head.push(memory);
  }
  head.push(close);
  let head = ui::row(6.0, 32.0, head);
  let targets = m.targets();
  let hovered = hovered_entry(app);
  let mut list = vec![section("Agents", None, theme)];
  let agents = 1 + m.helpers.len();
  for (i, tab) in targets.iter().enumerate() {
    if i == agents {
      list.extend(board_section(app, inner));
      list.push(ui::spacer_fixed(6.0));
      list.push(workspaces_head(app));
    }
    list.push(entry(app, i, tab, inner, hovered == Some(i)));
  }
  if targets.len() == agents {
    list.extend(board_section(app, inner));
    list.push(ui::spacer_fixed(6.0));
    list.push(workspaces_head(app));
    list.push(no_workspaces(app, inner));
  }
  let mut scroller = ui::column(2.0, list);
  if let Widget::Container {
    scrollable, flex, ..
  } = &mut scroller
  {
    *scrollable = true;
    *flex = 1.0;
  }
  ui::set_id(&mut scroller, "sidebar-list");
  let hint =
    super::hint_line(&[("Ctrl+1…9", "show"), ("Ctrl+B", "hide")], theme);
  let mut content = ui::container(
    Layout {
      direction: Direction::Column,
      spacing: 6.0,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    10.0,
    BoxStyle::default(),
    vec![head, scroller, hint.label(11.5)],
  );
  ui::set_flex(&mut content, 1.0);
  let mut root = ui::container(
    Layout {
      direction: Direction::Row,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    0.0,
    BoxStyle::fill(background(theme)),
    vec![edge(app), content],
  );
  if let Widget::Container { width: w, .. } = &mut root {
    *w = Some(width);
  }
  ui::set_id(&mut root, SIDEBAR_ID);
  let shown = app.tween_from("sidebar-in", 0.0, 1.0, motion::ARRIVE);
  app.effect(
    SIDEBAR_ID,
    Effect::fade(shown).shifted((1.0 - shown) * 30.0, 0.0),
  );
  Some(root)
}

/// Entries of the board the sidebar shows.
const BOARD_ROWS: usize = 3;

/// The board's section: its heading (a click opens the board view, with
/// how many entries are unread) and its newest entries, one line each
/// (a click shows that entry in the view). Nothing while the board is
/// empty and no helper works.
fn board_section(app: &App, inner: f32) -> Vec<Widget> {
  let theme = &app.theme;
  let c = &theme.colors;
  let m = &app.model;
  if m.board.entries.is_empty() && m.helpers.is_empty() {
    return Vec::new();
  }
  let unread = m.board.unread.len();
  let mut head = Rich::new().bold("BOARD", c.text_disabled);
  if unread > 0 {
    head = head.add(&format!("  {unread} new"), c.primary);
  }
  let mut pieces = vec![(0.0, head.label(11.0))];
  pieces.push((
    inner - 22.0,
    ui::icon(Icon::ChevronRight, 13.0, c.text_disabled),
  ));
  let mut heading =
    ui::clickable_row(inner, 24.0, pieces, "board:open", false, theme);
  ui::ease_hover_row(&mut heading, app.hover("board:open"));
  let mut out = vec![ui::spacer_fixed(6.0), heading];
  if m.board.entries.is_empty() {
    out.push(ui::label(
      &ui::fit(
        "Decisions, interfaces and claims of the helpers show here.",
        FontFace::Sans,
        12.0,
        inner - 8.0,
      ),
      12.0,
      c.text_disabled,
    ));
    return out;
  }
  for e in m.board.entries.iter().rev().take(BOARD_ROWS) {
    let (icon, color) = super::board::kind_look(e.kind);
    let new = m.board.is_unread(e.id);
    let text =
      format!("{}: {}", e.author, crate::model::board_summary(&e.text));
    let face = if new {
      FontFace::SansBold
    } else {
      FontFace::Sans
    };
    let line = Rich::new().icon(icon, color).add(
      &ui::fit(&text, face, 12.0, inner - 36.0),
      if new { c.text } else { c.text_secondary },
    );
    let mut label = line.label(12.0);
    if new && let Widget::Label { font, .. } = &mut label {
      *font = Some("bold".into());
    }
    let mut pieces = vec![(14.0, label)];
    if new {
      pieces.push((3.0, ui::label("●", 8.0, c.primary)));
    }
    let action = format!("board-show:{}", e.id);
    let mut row = ui::clickable_row(inner, 22.0, pieces, &action, false, theme);
    ui::ease_hover_row(&mut row, app.hover(&action));
    out.push(row);
  }
  out
}

/// The sidebar's fill, a little lighter than the window's.
fn background(theme: &Theme) -> Color {
  let c = &theme.colors;
  mix(c.surface, c.background, 0.45)
}

/// The left edge: a divider line, and a handle to drag the width.
fn edge(app: &App) -> Widget {
  let c = &app.theme.colors;
  let hover = app.hover("sidebar:resize");
  let dragging = app.interaction.is_pressed && hover > 0.5;
  let line = mix(
    c.border,
    c.primary,
    hover * if dragging { 1.0 } else { 0.6 },
  );
  let mut b =
    ui::button_sized("", "sidebar:resize", Look::Flat, &app.theme, EDGE, 10.0);
  if let Widget::Button { style, height, .. } = &mut b {
    let fill = BoxStyle::fill(with_alpha(c.background, 0.0));
    style.idle = fill.clone();
    style.hover = fill.clone();
    style.active = fill;
    *height = None;
  }
  let mut bar =
    ui::container(Layout::default(), 0.0, BoxStyle::fill(line), Vec::new());
  if let Widget::Container { width, .. } = &mut bar {
    *width = Some(if hover > 0.5 { 2.0 } else { 1.0 });
  }
  // The line on the left, the handle over the whole edge.
  let mut holder = ui::container(
    Layout {
      direction: Direction::Row,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    vec![bar, b],
  );
  if let Widget::Container { width, .. } = &mut holder {
    *width = Some(EDGE);
  }
  holder
}

/// A section's title, with an optional button on the right.
fn section(title: &str, button: Option<Widget>, theme: &Theme) -> Widget {
  let c = &theme.colors;
  let mut children = vec![
    ui::label_in(&title.to_uppercase(), 11.0, c.text_disabled, Some("bold")),
    ui::spacer(),
  ];
  children.extend(button);
  ui::row(4.0, 24.0, children)
}

/// The workspaces section's title: what they take together (`…` while
/// sizes are still measured), how many went stale, and the buttons that
/// prune the stale ones and the merged ones (both ask first).
fn workspaces_head(app: &App) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let m = &app.model;
  let mut children = vec![ui::label_in(
    "WORKSPACES",
    11.0,
    c.text_disabled,
    Some("bold"),
  )];
  let stale = m.stale_workspaces().len();
  if let Some(l) = &m.workspaces.list {
    let mut info = Rich::new();
    if let Some(b) = l.disk_bytes.filter(|b| *b > 0 || l.disk_pending) {
      let more = if l.disk_pending { "…" } else { "" };
      info = info.add(&format!("  {}{more}", bytes(b)), c.text_disabled);
    }
    if stale > 0 {
      info = info.add(&format!("  · {stale} stale"), c.warning);
    }
    if !info.is_empty() {
      children.push(info.label(11.0));
    }
  }
  children.push(ui::spacer());
  if stale > 0 {
    let mut b =
      ui::icon_button(Icon::Clock, "", "ws-prune-stale", Look::Flat, theme);
    small(&mut b, 24.0);
    children.push(b);
  }
  if !m.listed_workspaces().is_empty() {
    let mut b = ui::icon_button(Icon::Eraser, "", "prune", Look::Flat, theme);
    small(&mut b, 24.0);
    children.push(b);
  }
  ui::row(4.0, 24.0, children)
}

/// Makes an icon button `size` square.
fn small(b: &mut Widget, size: f32) {
  if let Widget::Button { width, height, .. } = b {
    *width = Some(size);
    *height = Some(size);
  }
}

/// The entry under the pointer: its row or one of its buttons.
fn hovered_entry(app: &App) -> Option<usize> {
  let a = app.interaction.hovered_action.as_deref()?;
  if let Some(i) = a.strip_prefix("side:") {
    return i.parse().ok();
  }
  let rest = a.strip_prefix("side-act:")?;
  rest.rsplit(':').next()?.parse().ok()
}

/// `secs` shortly: `12 s`, `3 min`, `2 h`.
pub fn duration(secs: f64) -> String {
  let s = secs.max(0.0) as u64;
  if s < 60 {
    format!("{s} s")
  } else if s < 3600 {
    format!("{} min", s / 60)
  } else {
    format!("{:.1} h", s as f64 / 3600.0)
  }
}

/// Tokens, cost and time of an agent, shortly.
fn meta(tokens: u64, cost: Option<f64>, secs: f64, theme: &Theme) -> Rich {
  let c = &theme.colors;
  let mut parts = Vec::new();
  if tokens > 0 {
    parts.push(format!("{} tok", super::tokens(tokens)));
  }
  if let Some(cost) = cost.filter(|c| *c > 0.0) {
    parts.push(super::dollars(cost));
  }
  if secs >= 1.0 {
    parts.push(duration(secs));
  }
  Rich::new().add(&parts.join(" · "), c.text_disabled)
}

/// What an entry shows: icon and colour, name, the line under it, the
/// meta on the right, and whether it works (pulses) or waits.
struct EntryLook {
  icon: Sign,
  color: Color,
  name: String,
  line: Rich,
  meta: Rich,
  working: bool,
  waiting: bool,
  /// It reported a warning or a blocker the user has not looked at.
  warned: bool,
}

/// An entry's line while it works on a step of the task list: the
/// step, then what it does right now.
fn task_line(title: &str, activity: Option<String>, theme: &Theme) -> Rich {
  let c = &theme.colors;
  let mut r = Rich::new()
    .icon(Icon::ListChecks, pal().khaki)
    .add(title, c.text_secondary);
  if let Some(a) = activity {
    r = r.add("  ·  ", c.text_disabled).add(&a, c.text_disabled);
  }
  r
}

fn look_of(app: &App, tab: &Tab) -> Option<EntryLook> {
  let theme = &app.theme;
  let c = &theme.colors;
  let m = &app.model;
  let waits = |t: &Tab| m.approvals.iter().any(|a| a.tab == *t);
  let waiting_line = || {
    Rich::new()
      .icon(Icon::ShieldAlert, c.warning)
      .add("waits for your answer", c.warning)
  };
  match tab {
    Tab::Main => {
      let t = &m.main;
      let busy = m.busy();
      let waiting = waits(tab);
      let own = super::tasks::current(t.shown_tasks())
        .filter(|task| busy && task.helper.is_none());
      let line = if waiting {
        waiting_line()
      } else if let Some(task) = own {
        task_line(&task.title, t.activity(), theme)
      } else if let Some(a) = t.activity() {
        Rich::new().add(&a, c.text_secondary)
      } else if !m.ready() {
        let what = match &m.phase {
          Phase::Starting => "starting…",
          _ => "stopped",
        };
        Rich::new().add(what, c.text_disabled)
      } else if let Some(a) = t.last_answer() {
        Rich::new().add(&a, c.text_disabled)
      } else {
        Rich::new().add("ready for a question", c.text_disabled)
      };
      let secs = t.totals.ms as f64 / 1000.0 + app.turn_secs_main();
      let cost = m.status.as_ref().and_then(|s| s.session_cost);
      let title = m
        .status
        .as_ref()
        .and_then(|s| s.title.clone())
        .unwrap_or_else(|| "chook".into());
      Some(EntryLook {
        icon: Icon::Bird.into(),
        color: pal().khaki,
        name: title,
        line,
        meta: meta(t.totals.tokens(), cost.or(t.totals.cost), secs, theme),
        working: busy,
        waiting,
        warned: false,
      })
    }
    Tab::Helper(name) => {
      let h = m.helper(name)?;
      let approval = waits(tab);
      let waiting = approval || h.question.is_some();
      let working = h.state == HelperState::Running;
      let line = if approval {
        waiting_line()
      } else if let Some(q) = &h.question {
        let to = if q.escalated { "asks you: " } else { "asks: " };
        Rich::new()
          .icon(Icon::CircleHelp, c.warning)
          .add(to, c.warning)
          .add(&q.question, c.text_secondary)
      } else if let Some(r) = &h.warning {
        Rich::new()
          .icon(Icon::TriangleAlert, c.error)
          .add(&format!("{}: ", r.kind.name()), c.error)
          .add(&r.text, c.text_secondary)
      } else if let Some(task) = m.main.task_of(&h.name).filter(|_| h.active())
      {
        // Which step of the orchestrator's list it works on.
        task_line(&task.title, h.transcript.activity(), theme)
      } else if let Some(a) = h.transcript.activity().filter(|_| h.active()) {
        Rich::new().add(&a, c.text_secondary)
      } else if h.active() {
        Rich::new().add(state_name(h.state), c.text_secondary)
      } else if let Some(l) = &h.line {
        Rich::new().add(l, state_color(h.state, theme))
      } else {
        Rich::new().add(state_name(h.state), state_color(h.state, theme))
      };
      let t = &h.transcript.totals;
      let secs = t.ms as f64 / 1000.0
        + app.helper_secs(&h.name).filter(|_| working).unwrap_or(0.0);
      Some(EntryLook {
        icon: state_icon(h.state),
        color: state_color(h.state, theme),
        name: h.name.clone(),
        line,
        meta: meta(t.tokens(), t.cost, secs, theme),
        working,
        waiting,
        warned: h.warning.is_some(),
      })
    }
    Tab::Workspace(name) => {
      let w = m.workspaces.get(name)?;
      let mut line =
        Rich::new().add(state_name(w.state), state_color(w.state, theme));
      if w.stale {
        line = line.add(" · stale", c.warning);
      }
      if w.state != HelperState::Dropped {
        line = line.add("  ", c.text).append(diffstat(w.added, w.removed));
        if let Some(n) = w.files_changed.filter(|n| *n > 0) {
          let files = if n == 1 {
            "  1 file".to_string()
          } else {
            format!("  {n} files")
          };
          line = line.add(&files, c.text_disabled);
        }
      }
      let when = w.updated.as_deref().unwrap_or(&w.created);
      let mut meta = Rich::new();
      let size = match (w.disk_bytes, w.disk_pending) {
        (Some(b), false) => Some(bytes(b)),
        (Some(b), true) => Some(format!("{}…", bytes(b))),
        (None, true) => Some("…".to_string()),
        (None, false) => None,
      };
      if let Some(size) = size {
        meta = meta
          .add(&size, c.text_secondary)
          .add(" · ", c.text_disabled);
      }
      if let Some(t) = rfc3339_secs(when) {
        meta = meta.add(&age(app.now_secs() - t), c.text_disabled);
      }
      Some(EntryLook {
        icon: state_icon(w.state),
        color: state_color(w.state, theme),
        name: w.display_name().to_string(),
        line,
        meta,
        working: w.live,
        waiting: false,
        warned: false,
      })
    }
  }
}

/// Entry `i` of the sidebar, showing `tab`, `inner` wide.
fn entry(app: &App, i: usize, tab: &Tab, inner: f32, hovered: bool) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let Some(look) = look_of(app, tab) else {
    return ui::spacer_fixed(0.0);
  };
  let action = format!("side:{i}");
  let selected = app.model.tab == *tab;
  let mut children = Vec::new();
  // The row's button: a click shows the entry.
  let bg = if selected {
    mix(background(theme), c.text, 0.07)
  } else {
    with_alpha(c.background, 0.0)
  };
  let mut b = ui::button_sized("", &action, Look::Flat, theme, inner, ROW_H);
  if let Widget::Button { style, bounds, .. } = &mut b {
    style.idle = BoxStyle::fill(bg).with_radius(8.0);
    let over = mix(background(theme), c.text, 0.05);
    style.hover =
      BoxStyle::fill(if selected { bg } else { over }).with_radius(8.0);
    style.active = style.hover.clone();
    *bounds = gloomy_core::WidgetBounds {
      x: 0.0,
      y: 0.0,
      width: inner,
      height: ROW_H,
    };
  }
  ui::ease_hover(&mut b, app.hover(&action).max(hovered as u8 as f32 * 0.6));
  children.push(b);
  if selected {
    // A bar on the left marks the entry on show.
    let mut bar = ui::container(
      Layout::default(),
      0.0,
      BoxStyle::fill(c.primary).with_radius(1.5),
      Vec::new(),
    );
    set_bounds(&mut bar, 0.0, 12.0, 3.0, ROW_H - 24.0);
    children.push(bar);
  }
  // The state icon, with a soft halo that pulses while it works and a
  // stronger one in the warning colour while it waits.
  let glow = if look.waiting {
    Some((c.warning, 0.25 + 0.35 * pulse(app, 0.9)))
  } else if look.working {
    Some((look.color, 0.12 + 0.28 * pulse(app, 1.6)))
  } else {
    None
  };
  if let Some((color, alpha)) = glow {
    let mut halo = ui::container(
      Layout::default(),
      0.0,
      BoxStyle::fill(with_alpha(color, alpha)).with_radius(12.0),
      Vec::new(),
    );
    set_bounds(&mut halo, 6.0, 5.0, 24.0, 24.0);
    children.push(halo);
  }
  let mut icon = ui::icon(look.icon, 16.0, look.color);
  if let Widget::Label { x, y, .. } = &mut icon {
    *x = 10.0;
    *y = 9.0;
  }
  children.push(icon);
  if look.waiting || look.warned {
    // The marker: a dot on the icon's corner, in the warning colour for
    // a question, in the error colour for a warning it reported.
    let color = if look.waiting { c.warning } else { c.error };
    let mut dot = ui::container(
      Layout::default(),
      0.0,
      BoxStyle::fill(color).with_radius(4.0),
      Vec::new(),
    );
    set_bounds(&mut dot, 23.0, 5.0, 8.0, 8.0);
    children.push(dot);
  }
  let actions: Vec<(&str, &str)> = app
    .entry_actions(i)
    .into_iter()
    .filter(|(v, _)| *v != "show")
    .collect();
  let show_actions = hovered && !actions.is_empty();
  // The meta on the right, or the actions under the pointer.
  let mut right = 8.0;
  if show_actions {
    for (verb, _) in actions.iter().rev().take(4) {
      let a = format!("side-act:{verb}:{i}");
      let mut ab = ui::icon_button(verb_icon(verb), "", &a, Look::Flat, theme);
      small(&mut ab, 24.0);
      ui::ease_hover(&mut ab, app.hover(&a));
      right += 24.0;
      set_bounds(&mut ab, inner - right, 4.0, 24.0, 24.0);
      right += 2.0;
      children.push(ab);
    }
  } else if !look.meta.is_empty() {
    let mut meta = look.meta.label(11.5);
    if let Widget::Label { x, y, width, .. } = &mut meta {
      right += *width;
      *x = inner - right;
      *y = 9.0;
    }
    children.push(meta);
  }
  let name_w = (inner - 40.0 - right - 6.0).max(30.0);
  let mut name = ui::label_in(
    &ui::fit(&look.name, FontFace::SansBold, 13.5, name_w),
    13.5,
    if selected {
      c.text
    } else {
      mix(c.text, c.text_secondary, 0.3)
    },
    Some("bold"),
  );
  if let Widget::Label { x, y, .. } = &mut name {
    *x = 36.0;
    *y = 7.0;
  }
  children.push(name);
  let line_w = inner - 44.0;
  let line_text = look.line.text().to_string();
  let mut line =
    if ui::fit(&line_text, FontFace::Sans, 12.0, line_w) == line_text {
      look.line.label(12.0)
    } else {
      // Too long: the plain text, shortened, in the line's first colour.
      ui::label(
        &ui::fit(&line_text, FontFace::Sans, 12.0, line_w),
        12.0,
        c.text_secondary,
      )
    };
  if let Widget::Label { x, y, .. } = &mut line {
    *x = 36.0;
    *y = 27.0;
  }
  children.push(line);
  let mut row = ui::container(
    Layout {
      direction: Direction::None,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    children,
  );
  if let Widget::Container { width, height, .. } = &mut row {
    *width = Some(inner);
    *height = Some(ROW_H);
  }
  row
}

/// What the workspaces section says when it lists nothing.
fn no_workspaces(app: &App, inner: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let m = &app.model;
  let text = match &m.workspaces.list {
    _ if !m.server.as_ref().is_some_and(|s| s.capabilities.helpers) => {
      "Helpers are not available here.".to_string()
    }
    None => "Looking at the workspaces…".into(),
    Some(l) => match &l.unavailable {
      Some(why) => format!("None here: {why}"),
      None if m.helpers.is_empty() => {
        "None yet. The model hatches helpers for work that can run on its \
         own; each gets a workspace."
          .into()
      }
      None => "No others.".into(),
    },
  };
  let mut md =
    ui::markdown(None, &text, super::small_md(theme, c.text_disabled, 12.0));
  if let Widget::Markdown { width, .. } = &mut md {
    *width = Some(inner - 8.0);
  }
  ui::container(
    Layout {
      direction: Direction::Column,
      ..Layout::default()
    },
    4.0,
    BoxStyle::default(),
    vec![md],
  )
}
