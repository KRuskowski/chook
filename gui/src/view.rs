//! The widget trees: the start screen, the session (tabs, header,
//! transcript or splash, composer, status bar) and the overlay layer
//! (approval dialog, model picker, sessions, confirmations, toasts).
//!
//! Everything here is a function of the app's state; the app keeps the
//! pieces that must survive a rebuild (the lists' scroll state and
//! cards, the text fields' values).

use chook_protocol::{
  ApprovalRequest, Decision, HelperState, NoticeKind, Tier, TurnOutcome, Usage,
};
use chook_protocol::{MemoryKind, MemoryRegionKind};
use gloomy_core::fonts::FontFace;
use gloomy_core::layout::{Align, Direction, Justify, Layout};
use gloomy_core::overlay::{self, ModalStyle};
use gloomy_core::style::BoxStyle;
use gloomy_core::tab_bar::{TabBarItem, TabBarStyle, TabStatus};
use gloomy_core::text_area::{SubmitMode, TextAreaStyle};
use gloomy_core::theme::mix;
use gloomy_core::widget::Color;
use gloomy_core::{PsychotropicPalette, Theme, Vec2, VirtualListStyle, Widget};

use crate::app::{App, Screen};
use crate::highlight::{diff_color, diff_line};
use crate::model::{
  ApprovalStage, Dialog, Helper, MemoryEdit, Model, Phase, Tab, effort_name,
  mode_name,
};
use crate::transcript::{Entry, Item, ToolState};
use crate::ui::{self, Look, Rich};

pub const LIST_ID: &str = "transcript";
pub const COMPOSER_ID: &str = "composer";
pub const TABS_ID: &str = "tabs";
pub const DIFF_ID: &str = "diff";
pub const REASON_ID: &str = "reason";
pub const RENAME_ID: &str = "session-name";
pub const PATH_ID: &str = "path";
pub const HELPER_NAME_ID: &str = "helper-name";
pub const MEM_NAME_ID: &str = "mem-name";
pub const WS_FIELD_ID: &str = "ws-field";
pub const MEM_DESC_ID: &str = "mem-desc";
pub const MEM_BODY_ID: &str = "mem-body";

/// The palette, for colours the theme has no name for.
pub fn pal() -> PsychotropicPalette {
  PsychotropicPalette::new()
}

/// Colour of a mode, as in the terminal's status line: calm for chat and
/// plan, khaki for ask, lime for auto-edit, coral for yolo.
pub fn mode_color(mode: chook_protocol::Mode) -> Color {
  use chook_protocol::Mode::*;
  let p = pal();
  match mode {
    Chat => p.lavender,
    Plan => p.turquoise,
    Ask => p.khaki,
    AutoEdit => p.lime,
    Yolo => p.coral,
  }
}

/// Colour of an effort level, green to coral.
pub fn effort_color(e: chook_protocol::Effort) -> Color {
  use chook_protocol::Effort::*;
  let p = pal();
  match e {
    Low => p.green,
    Medium => p.lime,
    High => p.khaki,
    Xhigh => p.orange,
    Max => p.coral,
  }
}

pub fn tier_color(t: Option<Tier>) -> Color {
  let p = pal();
  match t {
    Some(Tier::Light) => p.turquoise,
    Some(Tier::Standard) => p.khaki,
    Some(Tier::Frontier) => p.orchid,
    None => p.grey62,
  }
}

pub fn tier_name(t: Option<Tier>) -> &'static str {
  match t {
    Some(Tier::Light) => "light",
    Some(Tier::Standard) => "standard",
    Some(Tier::Frontier) => "frontier",
    None => "",
  }
}

fn notice_color(kind: NoticeKind, theme: &Theme) -> Color {
  let c = &theme.colors;
  match kind {
    NoticeKind::Note => c.text_secondary,
    NoticeKind::Warning => c.warning,
    NoticeKind::Error => c.error,
    NoticeKind::Approval => pal().lime,
  }
}

/// `1234` as `1.2k`.
pub fn tokens(n: u64) -> String {
  if n >= 10_000 {
    format!("{}k", n / 1000)
  } else if n >= 1000 {
    format!("{:.1}k", n as f64 / 1000.0)
  } else {
    n.to_string()
  }
}

/// Dollars with as many digits as small amounts need.
pub fn dollars(v: f64) -> String {
  if v >= 100.0 {
    format!("${v:.0}")
  } else if v >= 1.0 {
    format!("${v:.2}")
  } else {
    format!("${v:.4}")
  }
}

/// `prompt→completion tok` of a usage, if known.
pub fn usage_text(u: &Usage) -> Option<String> {
  let (p, c) = (u.prompt_tokens?, u.completion_tokens.unwrap_or(0));
  let mut s = format!("{}→{} tok", tokens(p), tokens(c));
  if let Some(cached) = u.cache_read.filter(|c| *c > 0) {
    s.push_str(&format!(" ({} cached)", tokens(cached)));
  }
  Some(s)
}

/// A fence of backticks longer than any run inside `text`.
fn fence(text: &str) -> String {
  let mut longest = 0;
  let mut run = 0;
  for ch in text.chars() {
    if ch == '`' {
      run += 1;
      longest = longest.max(run);
    } else {
      run = 0;
    }
  }
  "`".repeat((longest + 1).max(3))
}

// The session screen.

/// The status dot of a helper tab.
pub fn helper_status(h: &Helper) -> TabStatus {
  match h.state {
    HelperState::Running => TabStatus::Running,
    HelperState::Created | HelperState::Queued => TabStatus::None,
    HelperState::Done | HelperState::Merged => TabStatus::Done,
    HelperState::Failed | HelperState::Timeout | HelperState::Interrupted => {
      TabStatus::Error
    }
    HelperState::Dropped => TabStatus::None,
  }
}

/// The name of a helper state.
pub fn state_name(s: HelperState) -> &'static str {
  match s {
    HelperState::Created => "created",
    HelperState::Queued => "queued",
    HelperState::Running => "running",
    HelperState::Done => "done",
    HelperState::Failed => "failed",
    HelperState::Timeout => "timed out",
    HelperState::Interrupted => "interrupted",
    HelperState::Merged => "merged",
    HelperState::Dropped => "dropped",
  }
}

/// The colour of a helper state's dot.
pub fn state_color(s: HelperState, theme: &Theme) -> Color {
  let c = &theme.colors;
  match s {
    HelperState::Running => c.info,
    HelperState::Created | HelperState::Queued => c.text_secondary,
    HelperState::Done => c.success,
    HelperState::Failed | HelperState::Timeout | HelperState::Interrupted => {
      c.error
    }
    HelperState::Merged => pal().lavender,
    HelperState::Dropped => c.text_disabled,
  }
}

/// Seconds since 1970 of an RFC 3339 time (`2026-11-28T10:03:40+01:00`).
pub fn rfc3339_secs(t: &str) -> Option<i64> {
  let num = |a: usize, b: usize| t.get(a..b)?.parse::<i64>().ok();
  let (y, mo, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
  let (h, mi, s) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
  // Days from the civil date (Howard Hinnant's algorithm).
  let y = if mo <= 2 { y - 1 } else { y };
  let era = y.div_euclid(400);
  let yoe = y - era * 400;
  let mp = (mo + 9) % 12;
  let doy = (153 * mp + 2) / 5 + d - 1;
  let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
  let days = era * 146_097 + doe - 719_468;
  let mut secs = days * 86_400 + h * 3600 + mi * 60 + s;
  // The offset: Z, or +hh:mm / -hh:mm after optional fractions.
  let rest = &t[19..];
  let rest = rest.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
  if let Some(sign) = rest.chars().next().filter(|c| *c == '+' || *c == '-') {
    let oh: i64 = rest.get(1..3)?.parse().ok()?;
    let om: i64 = rest.get(4..6)?.parse().ok()?;
    let off = oh * 3600 + om * 60;
    secs -= if sign == '+' { off } else { -off };
  }
  Some(secs)
}

/// How long ago, shortly: `40 s`, `5 min`, `3 h`, `2 d`.
pub fn age(secs: i64) -> String {
  let s = secs.max(0);
  if s < 60 {
    format!("{s} s")
  } else if s < 3600 {
    format!("{} min", s / 60)
  } else if s < 86_400 {
    format!("{} h", s / 3600)
  } else {
    format!("{} d", s / 86_400)
  }
}

/// `64 KB`, `1.2 MB`.
pub fn bytes(n: u64) -> String {
  let n = n as f64;
  if n >= 1e9 {
    format!("{:.1} GB", n / 1e9)
  } else if n >= 1e6 {
    format!("{:.1} MB", n / 1e6)
  } else if n >= 1e3 {
    format!("{:.0} KB", n / 1e3)
  } else {
    format!("{n} B")
  }
}

/// `+12 −3` of a diffstat.
fn diffstat(added: Option<u64>, removed: Option<u64>) -> Rich {
  let p = pal();
  Rich::new()
    .add(&format!("+{}", added.unwrap_or(0)), p.lime)
    .add(" ", p.grey62)
    .add(&format!("−{}", removed.unwrap_or(0)), p.coral)
}

fn tab_bar(m: &Model, theme: &Theme) -> Widget {
  let title = m
    .status
    .as_ref()
    .and_then(|s| s.title.clone())
    .unwrap_or_else(|| "main".into());
  let mut main = TabBarItem::new(title).closable(false);
  if m.approvals.iter().any(|a| a.helper.is_none()) {
    main = main.with_status(TabStatus::Attention);
  } else if m.busy() {
    main = main.with_status(TabStatus::Running);
  }
  let mut tabs = vec![main];
  for h in &m.helpers {
    let status = if m.helper_waits(&h.name) {
      TabStatus::Attention
    } else {
      helper_status(h)
    };
    let mut t = TabBarItem::new(&h.name).with_status(status).closable(false);
    if h.unread > 0 {
      t = t.with_badge(h.unread.to_string());
    }
    tabs.push(t);
  }
  let mut bar = Widget::tab_bar(TABS_ID, tabs);
  if let Widget::TabBar {
    style, selected, ..
  } = &mut bar
  {
    *style = TabBarStyle::from_theme(theme);
    *selected = m.tab_index();
  }
  bar
}

fn header(app: &App) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let m = &app.model;
  let mut children = Vec::new();
  match &m.tab {
    Tab::Main => {
      let name = app
        .dir
        .as_ref()
        .and_then(|d| d.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "chook".into());
      children.push(ui::label_in(&name, 15.0, c.text, Some("bold")));
      if let Some(d) = &app.dir {
        let path = ui::fit(&d.to_string_lossy(), FontFace::Sans, 12.0, 360.0);
        children.push(ui::label(&path, 12.0, c.text_disabled));
      }
      children.push(ui::spacer());
      if matches!(m.phase, Phase::Failed(_) | Phase::Exited(_)) {
        children.push(ui::button(
          "Restart chook",
          "reopen",
          Look::Primary,
          theme,
        ));
        children.push(ui::button("Other folder", "choose", Look::Flat, theme));
      }
      if m.ready() {
        children.push(ui::button("Model", "models", Look::Flat, theme));
        children.push(ui::button("Sessions", "sessions", Look::Flat, theme));
        children.push(ui::button("New", "new", Look::Flat, theme));
        if m.server.as_ref().is_some_and(|s| s.capabilities.helpers) {
          children.push(ui::button(
            "Workspaces",
            "workspaces",
            Look::Flat,
            theme,
          ));
        }
        let memory = m.status.as_ref().and_then(|s| s.memory.as_ref());
        if memory.is_some() {
          children.push(ui::button("Memory", "memory", Look::Flat, theme));
        }
      }
    }
    Tab::Helper(name) => {
      let Some(h) = m.helper(name) else {
        return ui::row(8.0, 40.0, children);
      };
      let mut line = Rich::new()
        .bold(&h.name, pal().lavender)
        .add("  ·  ", c.text_disabled)
        .add(state_name(h.state), state_color(h.state, theme));
      if let Some(model) = &h.model {
        line = line.add("  ·  ", c.text_disabled).add(model, c.text);
      }
      if let Some(files) = h.files_changed {
        line = line
          .add("  ·  ", c.text_disabled)
          .add(&format!("{files} files changed"), c.text_secondary);
      }
      children.push(line.label(14.0));
      children.push(ui::spacer());
      children.push(ui::button("Rename", "helper:rename", Look::Flat, theme));
      if h.active() {
        children.push(ui::button(
          "Cancel",
          "helper:cancel",
          Look::Normal,
          theme,
        ));
      }
      if matches!(h.state, HelperState::Done | HelperState::Interrupted) {
        children.push(ui::button(
          "Merge",
          "helper:merge",
          Look::Primary,
          theme,
        ));
      }
      if !h.active() && h.state != HelperState::Dropped {
        children.push(ui::button("Drop", "helper:drop", Look::Danger, theme));
      }
    }
  }
  ui::row(8.0, 40.0, children)
}

/// One piece of the status line: its text, and the action that gives it
/// a tooltip (and a click: the model opens the picker, the mode cycles).
pub struct StatusPiece {
  pub rich: Rich,
  pub action: Option<&'static str>,
  /// The tooltip.
  pub tip: Option<String>,
}

fn piece(rich: Rich, action: &'static str, tip: String) -> StatusPiece {
  StatusPiece {
    rich,
    action: Some(action),
    tip: Some(tip),
  }
}

fn mode_tip(mode: chook_protocol::Mode) -> &'static str {
  use chook_protocol::Mode::*;
  match mode {
    Chat => "**chat**: no file tools",
    Plan => "**plan**: the model only reads",
    Ask => "**ask**: every change asks you first",
    AutoEdit => "**auto-edit**: changes in the folder are made right away",
    Yolo => "**yolo**: nothing asks (deny rules and the sandbox still apply)",
  }
}

/// The pieces of the status line: model, effort, mode, tokens, cost,
/// budget, helpers, notes, sandbox.
pub fn status_pieces(m: &Model, theme: &Theme) -> Vec<StatusPiece> {
  let c = &theme.colors;
  let p = pal();
  let plain = |rich: Rich| StatusPiece {
    rich,
    action: None,
    tip: None,
  };
  let mut out = Vec::new();
  match &m.phase {
    Phase::Starting => {
      out.push(plain(Rich::new().add("starting chook…", c.text_secondary)));
      return out;
    }
    Phase::Failed(_) => {
      out.push(plain(Rich::new().add("chook did not start", c.error)));
      return out;
    }
    Phase::Exited(why) => {
      let text = format!("chook stopped ({why})");
      out.push(plain(Rich::new().add(&text, c.error)));
      return out;
    }
    Phase::Ready => {}
  }
  let Some(s) = &m.status else {
    return out;
  };
  out.push(piece(
    Rich::new().bold(&s.model, c.text),
    "status:model",
    format!(
      "**{}** via {}  ·  click or **Ctrl+M** to pick",
      s.model, s.provider
    ),
  ));
  if let Some(e) = s.effort {
    out.push(piece(
      Rich::new().add(effort_name(e), effort_color(e)),
      "status:effort",
      "How hard the model thinks  ·  click or **Ctrl+M** to change".into(),
    ));
  }
  out.push(piece(
    Rich::new().add(mode_name(s.mode), mode_color(s.mode)),
    "status:mode",
    format!(
      "{}  ·  click or **Shift+Tab** for the next mode",
      mode_tip(s.mode)
    ),
  ));
  if let Some(u) = &s.last
    && let Some(t) = usage_text(u)
  {
    out.push(piece(
      Rich::new().add(&t, c.text_secondary),
      "status:tokens",
      format!(
        "The last answer: tokens in → out, {:.1} s",
        u.elapsed_ms as f64 / 1000.0
      ),
    ));
  }
  if let Some(cost) = s.session_cost {
    out.push(piece(
      Rich::new().add(&format!("{} session", dollars(cost)), c.text_secondary),
      "status:cost",
      "What this conversation cost so far".into(),
    ));
  }
  if let Some(spend) = s.budget.spend {
    let text = match s.budget.max {
      Some(max) => format!("{} of {}", dollars(spend), dollars(max)),
      None => format!("{} spent", dollars(spend)),
    };
    let share = s.budget.max.map(|max| spend / max.max(0.01));
    let color = match share {
      Some(f) if f >= 0.9 => p.coral,
      Some(f) if f >= 0.6 => p.khaki,
      Some(_) => p.green,
      None => c.text_secondary,
    };
    out.push(piece(
      Rich::new().add(&text, color),
      "status:budget",
      "What the key has spent, and its limit".into(),
    ));
  }
  if !s.helpers.is_empty() {
    let text = match s.helpers.len() {
      1 => "1 helper".to_string(),
      n => format!("{n} helpers"),
    };
    out.push(piece(
      Rich::new().add(&text, p.lavender),
      "status:helpers",
      format!("At work: {}", s.helpers.join(", ")),
    ));
  }
  if let Some(mem) = s.memory.as_ref().filter(|m| m.enabled) {
    let n = mem.facts;
    let text = if n == 1 {
      "1 note".into()
    } else {
      format!("{n} notes")
    };
    out.push(piece(
      Rich::new().add(&text, p.sky),
      "status:notes",
      "What chook remembers here  ·  click or **Ctrl+Shift+M**".into(),
    ));
  }
  if let Some(server) = &m.server {
    let sb = &server.sandbox;
    let (text, color) = if sb.locked {
      ("sandboxed", p.green)
    } else if sb.root.is_some() {
      ("not sandboxed", p.coral)
    } else {
      ("chat only", c.text_secondary)
    };
    let mut tip = sb.lock.clone();
    if let Some(n) = &sb.network {
      tip.push_str(&format!("  ·  {n}"));
    }
    out.push(piece(Rich::new().add(text, color), "status:sandbox", tip));
  }
  if m.busy() {
    out.push(plain(Rich::new().add("working…", c.info)));
  }
  out
}

/// The status line as one row: each piece a label, the ones with an
/// action over a transparent button (tooltip, click).
pub fn status_bar(m: &Model, theme: &Theme) -> Widget {
  let c = &theme.colors;
  let size = 12.5;
  let gap = ui::label("  ·  ", size, c.text_disabled);
  let gap_w = match &gap {
    Widget::Label { width, .. } => *width,
    _ => 0.0,
  };
  let mut children = Vec::new();
  let mut buttons = Vec::new();
  let mut x = 0.0;
  for (i, piece) in status_pieces(m, theme).into_iter().enumerate() {
    if i > 0 {
      let mut g = gap.clone();
      if let Widget::Label { x: gx, .. } = &mut g {
        *gx = x;
      }
      children.push(g);
      x += gap_w;
    }
    let mut label = piece.rich.label(size);
    let w = match &mut label {
      Widget::Label { x: lx, width, .. } => {
        *lx = x;
        *width
      }
      _ => 0.0,
    };
    if let Some(action) = piece.action {
      buttons.push(ui::hotspot(action, x - 3.0, 0.0, w + 6.0, 20.0, theme));
    }
    children.push(label);
    x += w;
  }
  // The buttons first: their hover fill goes under the text.
  buttons.extend(children);
  let mut row = ui::container(
    Layout {
      direction: Direction::None,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    buttons,
  );
  ui::set_height(&mut row, 20.0);
  row
}

/// The status line as one coloured line of text.
pub fn status_line(m: &Model, theme: &Theme) -> Rich {
  let c = &theme.colors;
  let mut r = Rich::new();
  for (i, p) in status_pieces(m, theme).into_iter().enumerate() {
    if i > 0 {
      r = r.add("  ·  ", c.text_disabled);
    }
    r = r.append(p.rich);
  }
  r
}

fn composer(app: &App) -> Widget {
  let theme = &app.theme;
  let m = &app.model;
  let mut area = Widget::text_area(COMPOSER_ID);
  let placeholder = match &m.tab {
    Tab::Main if m.busy() => {
      "Message (queued until the turn is done; Esc stops it)".to_string()
    }
    Tab::Main => "Message chook (Enter sends, Shift+Enter: new line)".into(),
    Tab::Helper(name) => format!("Message for {name} (Enter sends)"),
  };
  if let Widget::TextArea {
    placeholder: p,
    max_lines,
    style,
    flex,
    value,
    submit,
    ..
  } = &mut area
  {
    *p = placeholder;
    *max_lines = 10;
    *submit = SubmitMode::Enter;
    *style = TextAreaStyle::from_theme(theme);
    style.padding = 11.0;
    *flex = 1.0;
    *value = app.composer.clone();
  }
  let mut children = vec![area];
  if m.tab == Tab::Main && m.busy() {
    children.push(ui::button_sized(
      "Stop",
      "cancel",
      Look::Danger,
      theme,
      72.0,
      41.6,
    ));
  }
  children.push(ui::button_sized(
    "Send",
    "send",
    Look::Primary,
    theme,
    76.0,
    41.6,
  ));
  ui::container(
    Layout {
      direction: Direction::Row,
      spacing: 10.0,
      align_items: Align::End,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    children,
  )
}

fn queued(m: &Model, theme: &Theme) -> Option<Widget> {
  if m.queued.is_empty() || m.tab != Tab::Main {
    return None;
  }
  let c = &theme.colors;
  let mut r = Rich::new().bold("Queued: ", c.warning);
  for (i, q) in m.queued.iter().enumerate() {
    if i > 0 {
      r = r.add("  ·  ", c.text_disabled);
    }
    let one = q.lines().next().unwrap_or_default();
    r = r.add(&ui::fit(one, FontFace::Sans, 12.5, 240.0), c.text_secondary);
  }
  Some(r.label(12.5))
}

/// The transcript list with `items` (the app keeps them between frames).
pub fn transcript_list(items: Vec<Widget>, theme: &Theme) -> Widget {
  let mut list = Widget::virtual_list(LIST_ID, items);
  if let Widget::VirtualList {
    flex,
    padding,
    spacing,
    style,
    ..
  } = &mut list
  {
    *flex = 1.0;
    *padding = 2.0;
    // Cards bring their own margin; tool lines sit close together.
    *spacing = 2.0;
    *style = VirtualListStyle::from_theme(theme);
  }
  list
}

/// The session screen around `list` (the transcript, or the splash).
pub fn session(app: &App, list: Widget) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let mut body_children = vec![header(app), list];
  if let Some(q) = queued(&app.model, theme) {
    body_children.push(q);
  }
  if app.model.ready() {
    body_children.push(composer(app));
  }
  body_children.push(status_bar(&app.model, theme));
  let mut body = ui::container(
    Layout {
      direction: Direction::Column,
      spacing: 10.0,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    14.0,
    BoxStyle::default(),
    body_children,
  );
  ui::set_flex(&mut body, 1.0);
  let mut root = ui::container(
    Layout {
      direction: Direction::Column,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    0.0,
    BoxStyle::fill(c.background),
    vec![tab_bar(&app.model, theme), body],
  );
  size_root(&mut root, app.size);
  root
}

pub fn size_root(root: &mut Widget, size: Vec2) {
  if let Widget::Container { bounds, .. } = root {
    bounds.width = size.x;
    bounds.height = size.y;
  }
}

// Transcript cards.

fn card(style: BoxStyle, children: Vec<Widget>) -> Widget {
  margin(ui::container(
    Layout {
      direction: Direction::Column,
      spacing: 6.0,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    12.0,
    style,
    children,
  ))
}

/// A line of the transcript (tool, approval, notice), indented to line
/// up with the text of the cards.
fn indented(mut w: Widget) -> Widget {
  ui::set_flex(&mut w, 1.0);
  let mut indent = ui::spacer_fixed(1.0);
  if let Widget::Container { width, .. } = &mut indent {
    *width = Some(14.0);
  }
  ui::container(
    Layout {
      direction: Direction::Row,
      align_items: Align::Start,
      ..Layout::default()
    },
    3.0,
    BoxStyle::default(),
    vec![indent, w],
  )
}

/// Space above and below a card, so cards stand apart from the tight run
/// of tool lines between them.
fn margin(w: Widget) -> Widget {
  ui::container(
    Layout {
      direction: Direction::Column,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    4.0,
    BoxStyle::default(),
    vec![w],
  )
}

/// The control that folds and unfolds an answer's reasoning: a chevron
/// and a label on a row that highlights under the pointer.
fn disclosure(open: bool, words: usize, action: &str, theme: &Theme) -> Widget {
  let c = &theme.colors;
  let text = if open {
    "Reasoning".to_string()
  } else {
    format!("Reasoning  ·  {words} words")
  };
  let label = ui::label(&text, 12.5, c.text_secondary);
  let w = match &label {
    Widget::Label { width, .. } => *width,
    _ => 0.0,
  };
  let chevron = if open { "−" } else { "+" };
  ui::clickable_row(
    w + 34.0,
    24.0,
    vec![
      (
        6.0,
        ui::label_in(chevron, 14.0, pal().lavender, Some("bold")),
      ),
      (22.0, label),
    ],
    action,
    false,
    theme,
  )
}

fn small_md(
  theme: &Theme,
  color: Color,
  size: f32,
) -> gloomy_core::MarkdownStyle {
  let mut s = ui::markdown_style(theme);
  s.font_size = size;
  s.line_height = 1.45;
  s.text = color;
  s.block_spacing = 4.0;
  s
}

/// The card of one transcript entry.
pub fn entry_widget(item: &Item, theme: &Theme) -> Widget {
  let c = &theme.colors;
  let p = pal();
  let id = item.id;
  let body_id = Some(format!("e{id}"));
  match &item.entry {
    Entry::Session {
      title,
      resumed,
      messages,
      notes,
    } => {
      let mut head = Rich::new().bold(
        if *resumed {
          "Conversation resumed"
        } else {
          "New conversation"
        },
        p.khaki,
      );
      if let Some(t) = title {
        head = head.add("  ·  ", c.text_disabled).add(t, c.text);
      }
      if *resumed {
        head = head
          .add("  ·  ", c.text_disabled)
          .add(&format!("{messages} messages"), c.text_secondary);
      }
      let mut children = vec![head.label(13.0)];
      if !notes.is_empty() {
        let text = notes.join("\n\n");
        children.push(ui::markdown(
          body_id,
          &text,
          small_md(theme, c.text_secondary, 12.5),
        ));
      }
      card(BoxStyle::default(), children)
    }
    Entry::User { text } => {
      // A bubble on the right, only as wide as its text (up to four
      // fifths of the transcript).
      let mut body = ui::markdown(body_id, text, ui::markdown_style(theme));
      if let Widget::Markdown {
        fit_width,
        max_width_fraction,
        ..
      } = &mut body
      {
        *fit_width = true;
        *max_width_fraction = 0.8;
      }
      let bubble = ui::container(
        Layout {
          direction: Direction::Column,
          align_items: Align::Stretch,
          ..Layout::default()
        },
        12.0,
        BoxStyle::fill(c.surface).with_radius(12.0),
        vec![body],
      );
      let mut who = ui::label_in("you", 12.0, p.khaki, Some("bold"));
      if let Widget::Label { text_align, .. } = &mut who {
        *text_align = gloomy_core::widget::TextAlign::Right;
      }
      margin(ui::container(
        Layout {
          direction: Direction::Column,
          spacing: 6.0,
          align_items: Align::End,
          ..Layout::default()
        },
        0.0,
        BoxStyle::default(),
        vec![who, bubble],
      ))
    }
    Entry::Assistant {
      text,
      reasoning,
      streaming,
      show_reasoning,
    } => {
      let mut head = Rich::new().bold("chook", p.lavender);
      if *streaming {
        head = head.add("  ·  writing…", c.text_disabled);
      }
      let mut children = vec![head.label(12.0)];
      if !reasoning.is_empty() {
        children.push(disclosure(
          *show_reasoning,
          reasoning.split_whitespace().count(),
          &format!("reasoning:{id}"),
          theme,
        ));
        if *show_reasoning {
          let mut s = small_md(theme, c.text_secondary, 13.0);
          s.emphasis = Some(c.text_secondary);
          children.push(ui::markdown(
            Some(format!("e{id}-reasoning")),
            reasoning,
            s,
          ));
        }
      }
      if !text.is_empty() || reasoning.is_empty() {
        children.push(ui::markdown(body_id, text, ui::markdown_style(theme)));
      }
      card(BoxStyle::default(), children)
    }
    Entry::Tool {
      label,
      step,
      state,
      title,
      detail,
      tool,
      ..
    } => {
      let (dot, color) = match state {
        ToolState::Preparing => ("○", c.text_disabled),
        ToolState::Running => ("◌", c.info),
        ToolState::Done => ("●", c.success),
        ToolState::Failed => ("●", c.error),
        ToolState::Skipped => ("●", c.text_disabled),
      };
      let what = match state {
        ToolState::Preparing => format!("preparing {tool}…"),
        ToolState::Running => format!("{label}…"),
        _ => title.clone().unwrap_or_else(|| label.clone()),
      };
      let mut text = format!("**{dot}** {what}");
      if let Some(d) = detail.as_ref().filter(|d| !d.is_empty()) {
        text.push_str(" · ");
        text.push_str(d);
      }
      let mut s = small_md(theme, c.text_secondary, 13.0);
      s.strong = Some(color);
      if *step {
        // A step under the call before it.
        text = format!("↳ {text}");
      }
      indented(ui::markdown(body_id, &text, s))
    }
    Entry::Change {
      title,
      summary,
      diff,
    } => {
      let f = fence(diff);
      let text = format!("{f}diff\n{}\n{f}", diff.trim_end_matches('\n'));
      card(
        BoxStyle::fill(mix(c.surface, c.background, 0.5)).with_radius(10.0),
        vec![
          Rich::new()
            .bold("● ", c.success)
            .bold(title, c.text)
            .add("  ", c.text)
            .add(summary, c.text_secondary)
            .label(13.0),
          ui::markdown(body_id, &text, ui::markdown_style(theme)),
        ],
      )
    }
    Entry::Approval {
      title,
      summary,
      decision,
      ..
    } => {
      let (answer, color) = match decision {
        None => ("waiting for you".to_string(), c.warning),
        Some(d @ (Decision::Yes | Decision::Session | Decision::Permanent)) => {
          (decision_text(*d).to_string(), c.success)
        }
        Some(d) => (decision_text(*d).to_string(), c.error),
      };
      let mut r = Rich::new().bold("? ", c.warning).add(title, c.text);
      if !summary.is_empty() {
        r = r.add("  ", c.text).add(summary, c.text_secondary);
      }
      r = r.add("  →  ", c.text_disabled).add(&answer, color);
      indented(r.label(13.0))
    }
    Entry::Turn {
      outcome,
      usage,
      error,
      ..
    } => {
      let (what, color) = match outcome {
        TurnOutcome::Answer => ("answered", c.text_secondary),
        TurnOutcome::Stopped => ("stopped", c.warning),
        TurnOutcome::Quit => ("stopped at the approval", c.warning),
        TurnOutcome::Rounds => ("too many rounds of tools", c.warning),
        TurnOutcome::Error => ("failed", c.error),
      };
      let mut text = format!("**{what}**");
      if let Some(u) = usage_text(usage) {
        text.push_str(&format!(" · {u}"));
      }
      text.push_str(&format!(" · {:.1} s", usage.elapsed_ms as f64 / 1000.0));
      if let Some(e) = error {
        text.push_str(&format!("\n\n{e}"));
      }
      let mut s = small_md(theme, c.text_secondary, 12.5);
      s.strong = Some(color);
      indented(ui::markdown(body_id, &text, s))
    }
    Entry::Error { text } => card(
      BoxStyle::fill(mix(c.error, c.background, 0.85)).with_radius(10.0),
      vec![ui::markdown(body_id, text, small_md(theme, c.text, 13.5))],
    ),
    Entry::Note { kind, text } => {
      let s = small_md(theme, notice_color(*kind, theme), 12.5);
      indented(ui::markdown(body_id, text, s))
    }
  }
}

pub fn decision_text(d: Decision) -> &'static str {
  match d {
    Decision::Yes => "yes",
    Decision::Session => "yes for the session",
    Decision::Permanent => "yes, permanently",
    Decision::No => "no",
    Decision::Decline => "declined",
    Decision::Quit => "stopped",
    Decision::Unavailable => "nobody to ask",
  }
}

// The splash and the start screen.

fn centered(children: Vec<Widget>, width: f32) -> Widget {
  let mut inner = ui::column(10.0, children);
  if let Widget::Container { width: w, .. } = &mut inner {
    *w = Some(width);
  }
  let mut outer = ui::container(
    Layout {
      direction: Direction::Row,
      justify_content: Justify::Center,
      align_items: Align::Start,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    vec![inner],
  );
  ui::set_flex(&mut outer, 1.0);
  outer
}

fn mascot(theme: &Theme) -> Widget {
  let _ = theme;
  ui::label_in("(•>", 40.0, pal().khaki, Some("bold"))
}

/// The splash in place of an empty transcript: the chicken, a fact, the
/// sandbox report and the session's notes. While starting or after a
/// failure it says so.
pub fn splash(app: &App) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let p = pal();
  let m = &app.model;
  let width = (app.size.x - 80.0).clamp(280.0, 640.0);
  let mut children = vec![ui::spacer_fixed(24.0), mascot(theme)];
  let version = m
    .server
    .as_ref()
    .map(|s| format!("  {}", s.version))
    .unwrap_or_default();
  children.push(
    Rich::new()
      .bold("chook", c.text)
      .add(&version, c.text_disabled)
      .label(26.0),
  );
  match &m.phase {
    Phase::Starting => {
      let dir = app
        .dir
        .as_ref()
        .map(|d| d.to_string_lossy().into_owned())
        .unwrap_or_default();
      children.push(ui::markdown(
        None,
        &format!("Starting chook in `{dir}`…"),
        small_md(theme, c.text_secondary, 14.0),
      ));
    }
    Phase::Failed(why) | Phase::Exited(why) => {
      let title = if matches!(m.phase, Phase::Failed(_)) {
        "chook did not start"
      } else {
        "chook stopped"
      };
      children.push(ui::label_in(title, 16.0, c.error, Some("bold")));
      children.push(ui::markdown(
        Some("failure".into()),
        why,
        small_md(theme, c.text, 14.0),
      ));
      let log: Vec<&str> = m
        .log
        .iter()
        .rev()
        .take(12)
        .rev()
        .map(String::as_str)
        .collect();
      if !log.is_empty() {
        let text = log.join("\n");
        let f = fence(&text);
        children.push(ui::markdown(
          Some("log".into()),
          &format!("{f}\n{text}\n{f}"),
          small_md(theme, c.text_secondary, 12.5),
        ));
      }
      children.push(ui::row(
        8.0,
        34.0,
        vec![ui::button(
          "Choose a folder",
          "choose",
          Look::Primary,
          theme,
        )],
      ));
    }
    Phase::Ready => {
      if let Some(fact) = m.server.as_ref().and_then(|s| s.fact.as_ref()) {
        let mut s = small_md(theme, c.text_secondary, 14.0);
        s.emphasis = Some(p.sand);
        children.push(ui::markdown(
          Some("fact".into()),
          &format!("*Did you know:* {fact}"),
          s,
        ));
      }
      children.push(ui::spacer_fixed(6.0));
      children.push(sandbox_card(m, theme));
      let notes = m.main.items().iter().find_map(|i| match &i.entry {
        Entry::Session { notes, .. } if !notes.is_empty() => {
          Some(notes.join("\n\n"))
        }
        _ => None,
      });
      if let Some(n) = notes {
        children.push(ui::markdown(
          Some("notes".into()),
          &n,
          small_md(theme, c.text_secondary, 12.5),
        ));
      }
      children.push(ui::markdown(
        None,
        "Type below and press **Enter**. **Shift+Enter** starts a new \
         line, **Esc** stops a running answer, **Ctrl+M** picks the \
         model, **Shift+Tab** the mode, **Ctrl+O** opens a saved \
         conversation.",
        small_md(theme, c.text_disabled, 12.5),
      ));
    }
  }
  centered(children, width)
}

fn sandbox_card(m: &Model, theme: &Theme) -> Widget {
  let c = &theme.colors;
  let p = pal();
  let mut lines = Vec::new();
  if let Some(server) = &m.server {
    let sb = &server.sandbox;
    let row = |k: &str, v: &str, color: Color| {
      let mut key = ui::label(k, 13.0, c.text_disabled);
      if let Widget::Label { width, .. } = &mut key {
        *width = 70.0;
      }
      ui::row(0.0, 20.0, vec![key, ui::label(v, 13.0, color)])
    };
    if let Some(root) = &sb.root {
      lines.push(row("folder", root, c.text));
    } else {
      lines.push(row("folder", "none: a plain chat", c.text_secondary));
    }
    lines.push(row(
      "lock",
      &sb.lock,
      if sb.locked { p.green } else { p.coral },
    ));
    if let Some(n) = &sb.network {
      lines.push(row("network", n, c.text_secondary));
    }
    let helpers = if sb.helpers {
      "available".to_string()
    } else {
      sb.helpers_note
        .clone()
        .unwrap_or_else(|| "not available".into())
    };
    lines.push(row("helpers", &helpers, c.text_secondary));
    if let Some(s) = &m.status {
      let model = format!("{} via {}", s.model, s.provider);
      lines.push(row("model", &model, c.text));
      lines.push(row("mode", mode_name(s.mode), mode_color(s.mode)));
    }
    if let Some(e) = &server.models_error {
      lines.push(row("models", e, c.warning));
    }
  }
  card(
    BoxStyle::fill(c.surface)
      .with_radius(10.0)
      .with_border(c.border, 1.0),
    lines,
  )
}

/// The start screen: a folder to open, typed or picked from the recent
/// ones.
pub fn chooser(app: &App) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let width = (app.size.x - 80.0).clamp(280.0, 620.0);
  let Screen::Choose { recent, error } = &app.screen else {
    return Widget::container();
  };
  let mut children = vec![ui::spacer_fixed(40.0), mascot(theme)];
  children.push(ui::label_in(
    "Open a project folder",
    22.0,
    c.text,
    Some("bold"),
  ));
  children.push(ui::markdown(
    None,
    "chook works in one folder at a time and cannot reach anything \
     outside it.",
    small_md(theme, c.text_secondary, 13.5),
  ));
  let mut path = Widget::text_area(PATH_ID);
  if let Widget::TextArea {
    placeholder,
    max_lines,
    style,
    flex,
    value,
    ..
  } = &mut path
  {
    *placeholder = "/path/to/project".into();
    *max_lines = 1;
    *style = TextAreaStyle::from_theme(theme);
    style.padding = 9.0;
    *flex = 1.0;
    *value = app.path_input.clone();
  }
  children.push(ui::container(
    Layout {
      direction: Direction::Row,
      spacing: 8.0,
      align_items: Align::End,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    vec![
      path,
      ui::button_sized("Open", "open-path", Look::Primary, theme, 80.0, 37.0),
    ],
  ));
  if let Some(e) = error {
    children.push(ui::label(e, 13.0, c.error));
  }
  if !recent.is_empty() {
    children.push(ui::spacer_fixed(8.0));
    children.push(ui::label_in(
      "Recent folders",
      13.0,
      c.text_secondary,
      Some("bold"),
    ));
    for (i, dir) in recent.iter().enumerate() {
      let name = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
      let full =
        ui::fit(&dir.to_string_lossy(), FontFace::Sans, 12.5, width - 200.0);
      children.push(ui::clickable_row(
        width,
        34.0,
        vec![
          (12.0, ui::label_in(&name, 14.0, c.text, Some("bold"))),
          (180.0, ui::label(&full, 12.5, c.text_disabled)),
        ],
        &format!("recent:{i}"),
        false,
        theme,
      ));
    }
  }
  let mut root = ui::container(
    Layout {
      direction: Direction::Column,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    0.0,
    BoxStyle::fill(c.background),
    vec![centered(children, width)],
  );
  size_root(&mut root, app.size);
  root
}

// The overlay.

/// The approval dialog's body. `diff` is the list of diff lines (kept by
/// the app between frames for its scroll position).
pub fn approval_dialog(
  app: &App,
  req: &ApprovalRequest,
  stage: &ApprovalStage,
  diff: Widget,
  inner: f32,
) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let p = pal();
  let helper = app.model.approval_helper();
  let mut children = Vec::new();
  if let Some(name) = helper {
    children.push(
      Rich::new()
        .add("helper ", c.text_secondary)
        .bold(name, p.lavender)
        .add(" asks", c.text_secondary)
        .label(13.0),
    );
  }
  children.push(
    Rich::new()
      .bold(&req.title, c.text)
      .add("  ", c.text)
      .bold(&req.verb, p.khaki)
      .label(16.0),
  );
  if !req.summary.is_empty() {
    children.push(ui::label(&req.summary, 13.0, c.text_secondary));
  }
  if !req.diff.is_empty() {
    children.push(diff);
  }
  match stage {
    ApprovalStage::Choose if !req.choices.is_empty() => {
      // Several ways to say yes: one button each, keys 1 to 9.
      for (i, choice) in req.choices.iter().enumerate() {
        let text = if i < 9 {
          format!("{} ({})", choice.label, i + 1)
        } else {
          choice.label.clone()
        };
        let look = if i == 0 { Look::Primary } else { Look::Normal };
        let mut b = ui::button(&text, &format!("choice:{i}"), look, theme);
        if let Widget::Button { width, .. } = &mut b {
          *width = Some(ui::button_width(&text).min(inner));
        }
        children.push(ui::row_end(8.0, 34.0, vec![b]));
      }
      let mut buttons = Vec::new();
      if req.answers.contains(&Decision::No) {
        buttons.push(ui::button("No (n)", "approve:n", Look::Normal, theme));
      }
      if req.answers.contains(&Decision::Decline) {
        buttons.push(ui::button("Deny (d)", "approve:d", Look::Danger, theme));
      }
      children.push(ui::row_end(8.0, 34.0, buttons));
    }
    ApprovalStage::Choose => {
      if req.answers.contains(&Decision::Session) && helper.is_some() {
        children.push(
          Rich::new()
            .bold("s ", p.khaki)
            .add(
              &format!("allows every {} for this helper's session", req.target),
              c.text_secondary,
            )
            .label(12.5),
        );
      } else if req.answers.contains(&Decision::Session) {
        let mut r = Rich::new().bold("s ", p.khaki).add(
          &format!("allows every {} this session", req.target),
          c.text_secondary,
        );
        if let Some(rule) = &req.session_rule {
          r = r.add(&format!("  ({rule})"), c.text_disabled);
        }
        let text = ui::fit(r.text(), FontFace::Sans, 12.5, inner);
        if text == r.text() {
          children.push(r.label(12.5));
        } else {
          children.push(ui::label(&text, 12.5, c.text_secondary));
        }
      }
      let mut buttons = Vec::new();
      // For a helper, p is its session too: no rule in the config.
      let session = if helper.is_some() {
        "Its session (s/p)"
      } else {
        "Session (s)"
      };
      for (d, text, look) in [
        (Decision::Yes, "Yes (y)", Look::Primary),
        (Decision::Session, session, Look::Normal),
        (Decision::Permanent, "Always (p)", Look::Normal),
        (Decision::No, "No (n)", Look::Normal),
        (Decision::Decline, "Deny (d)", Look::Danger),
      ] {
        if req.answers.contains(&d)
          && !(helper.is_some() && d == Decision::Permanent)
        {
          buttons.push(ui::button(
            text,
            &format!("approve:{}", d.letter()),
            look,
            theme,
          ));
        }
      }
      children.push(ui::row_end(8.0, 34.0, buttons));
    }
    ApprovalStage::ConfirmPermanent => {
      let rule = req.permanent_rule.clone().unwrap_or_default();
      let file = req.permanent_file.clone().unwrap_or_default();
      let f = fence(&rule);
      children.push(ui::markdown(
        Some("permanent".into()),
        &format!(
          "This rule goes into `{file}` and applies from now on:\n\n\
           {f}toml\n{rule}\n{f}"
        ),
        small_md(theme, c.text, 13.5),
      ));
      children.push(ui::row_end(
        8.0,
        34.0,
        vec![
          ui::button("Back", "approve:back", Look::Normal, theme),
          ui::button(
            "Add the rule (Enter)",
            "approve:confirm",
            Look::Primary,
            theme,
          ),
        ],
      ));
    }
    ApprovalStage::Reason => {
      let mut area = Widget::text_area(REASON_ID);
      if let Widget::TextArea {
        placeholder,
        max_lines,
        style,
        value,
        ..
      } = &mut area
      {
        *placeholder = "Why not? The model reads this (Enter sends)".into();
        *max_lines = 4;
        *style = TextAreaStyle::from_theme(theme);
        style.padding = 9.0;
        *value = app.reason.clone();
      }
      children.push(area);
      children.push(ui::row_end(
        8.0,
        34.0,
        vec![
          ui::button("Back", "approve:back", Look::Normal, theme),
          ui::button("Deny", "approve:confirm", Look::Danger, theme),
        ],
      ));
    }
  }
  if app.model.approvals.len() > 1 {
    children.push(ui::label(
      &format!("{} more waiting", app.model.approvals.len() - 1),
      12.0,
      c.text_disabled,
    ));
  }
  ui::column(10.0, children)
}

/// The diff of an approval as a scrolling list of coloured lines, each
/// cut to `width`.
pub fn diff_items(diff: &str, width: f32, plain: bool) -> Vec<Widget> {
  let size = 12.5;
  diff
    .trim_end_matches('\n')
    .split('\n')
    .map(|line| {
      // A list (the notes of a merge) is not a diff.
      let kind = if plain {
        crate::highlight::DiffLine::Context
      } else {
        diff_line(line)
      };
      let text = line.replace('\t', "    ");
      let text = ui::fit(&text, FontFace::Mono, size, width - 24.0);
      let text = if text.is_empty() {
        " ".to_string()
      } else {
        text
      };
      if line.starts_with("# repository ") {
        // A merge of several repositories: each part has a header.
        return ui::label_in(&text, size, pal().lavender, Some("bold"));
      }
      ui::label_in(&text, size, diff_color(kind), Some("mono"))
    })
    .collect()
}

/// The list widget around diff lines, `height` high.
pub fn diff_list(items: Vec<Widget>, height: f32, theme: &Theme) -> Widget {
  let mut list = Widget::virtual_list(DIFF_ID, items);
  if let Widget::VirtualList {
    height: h,
    padding,
    spacing,
    style,
    stick_to_bottom,
    ..
  } = &mut list
  {
    *h = Some(height);
    *padding = 8.0;
    *spacing = 0.0;
    *stick_to_bottom = false;
    let mut s = VirtualListStyle::from_theme(theme);
    s.background = BoxStyle::fill(gloomy_core::srgb_hex("#121212"))
      .with_radius(8.0)
      .with_border(theme.colors.border, 1.0);
    *style = s;
  }
  list
}

/// The model picker: models with tier, levels and price, the effort of
/// the highlighted one, and the modes.
pub fn models_dialog(app: &App, inner: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let m = &app.model;
  let Some(Dialog::Models(picker)) = &m.dialog else {
    return Widget::container();
  };
  let mut children = vec![ui::label_in("Model", 17.0, c.text, Some("bold"))];
  if picker.loading && m.models.is_empty() {
    children.push(ui::label("asking the provider…", 13.0, c.text_secondary));
  }
  // Show at most this many rows around the highlighted one.
  let max_rows = ((app.size.y - 330.0) / 32.0).clamp(3.0, 14.0) as usize;
  let start = picker
    .selected
    .saturating_sub(max_rows / 2)
    .min(m.models.len().saturating_sub(max_rows));
  for (i, info) in m.models.iter().enumerate().skip(start).take(max_rows) {
    let marker = if info.current { "●" } else { " " };
    let mut pieces = vec![
      (10.0, ui::label(marker, 13.0, c.success)),
      (
        28.0,
        ui::label_in(
          &ui::fit(&info.id, FontFace::SansBold, 14.0, inner * 0.36),
          14.0,
          c.text,
          Some("bold"),
        ),
      ),
      (
        inner * 0.40,
        ui::label(tier_name(info.tier), 12.5, tier_color(info.tier)),
      ),
    ];
    let levels =
      info
        .levels
        .iter()
        .enumerate()
        .fold(Rich::new(), |r, (i, l)| {
          let r = if i > 0 { r.add(" ", c.text) } else { r };
          r.add(level_short(*l), effort_color(*l))
        });
    if !levels.is_empty() {
      pieces.push((inner * 0.53, levels.label(12.5)));
    }
    if let Some(price) = info.price {
      pieces.push((
        inner * 0.82,
        ui::label(
          &format!("${} / ${}", trim(price.input), trim(price.output)),
          12.5,
          c.text_secondary,
        ),
      ));
    }
    children.push(ui::clickable_row(
      inner,
      30.0,
      pieces,
      &format!("pick:{i}"),
      i == picker.selected,
      theme,
    ));
  }
  if let Some(info) = m.models.get(picker.selected)
    && !info.levels.is_empty()
  {
    let mut row = vec![ui::label("effort", 13.0, c.text_secondary)];
    for l in &info.levels {
      let look = if picker.effort == Some(*l) {
        Look::Selected
      } else {
        Look::Flat
      };
      row.push(ui::button(
        effort_name(*l),
        &format!("effort:{}", effort_name(*l)),
        look,
        theme,
      ));
    }
    children.push(ui::row(6.0, 34.0, row));
  }
  if let Some(s) = &m.status {
    let mut row = vec![ui::label("mode", 13.0, c.text_secondary)];
    for mode in crate::model::MODES {
      let look = if s.mode == mode {
        Look::Selected
      } else {
        Look::Flat
      };
      row.push(ui::button(
        mode_name(mode),
        &format!("mode:{}", mode_name(mode)),
        look,
        theme,
      ));
    }
    children.push(ui::row(6.0, 34.0, row));
  }
  children.push(ui::label(
    "↑↓ model  ·  ←→ effort  ·  Enter applies  ·  Esc closes  ·  \
     prices per million tokens in / out",
    12.0,
    c.text_disabled,
  ));
  children.push(ui::row_end(
    8.0,
    34.0,
    vec![
      ui::button("Close", "close-dialog", Look::Normal, theme),
      ui::button("Apply", "apply-model", Look::Primary, theme),
    ],
  ));
  ui::column(8.0, children)
}

/// An effort level in the picker's level column.
fn level_short(e: chook_protocol::Effort) -> &'static str {
  match e {
    chook_protocol::Effort::Medium => "med",
    e => effort_name(e),
  }
}

fn trim(v: f64) -> String {
  let s = format!("{v:.3}");
  s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// Saved conversations, and renaming the current one.
pub fn sessions_dialog(app: &App, inner: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let Some(Dialog::Sessions { list, selected }) = &app.model.dialog else {
    return Widget::container();
  };
  let mut children =
    vec![ui::label_in("Conversations", 17.0, c.text, Some("bold"))];
  match list {
    None => children.push(ui::label("loading…", 13.0, c.text_secondary)),
    Some(list) if list.is_empty() => children.push(ui::label(
      "No saved conversations yet.",
      13.0,
      c.text_secondary,
    )),
    Some(list) => {
      let max_rows = ((app.size.y - 300.0) / 36.0).clamp(3.0, 12.0) as usize;
      let start = selected
        .saturating_sub(max_rows / 2)
        .min(list.len().saturating_sub(max_rows));
      for (i, s) in list.iter().enumerate().skip(start).take(max_rows) {
        let when = s.updated.get(..16).unwrap_or(&s.updated).replace('T', " ");
        let title = ui::fit(&s.title, FontFace::SansBold, 14.0, inner * 0.55);
        children.push(ui::clickable_row(
          inner,
          34.0,
          vec![
            (10.0, ui::label_in(&title, 14.0, c.text, Some("bold"))),
            (inner * 0.6, ui::label(&when, 12.0, c.text_secondary)),
            (
              inner * 0.82,
              ui::label(&format!("{} msgs", s.messages), 12.0, c.text_disabled),
            ),
          ],
          &format!("resume:{i}"),
          i == *selected,
          theme,
        ));
      }
    }
  }
  let mut rename = Widget::text_area(RENAME_ID);
  if let Widget::TextArea {
    placeholder,
    max_lines,
    style,
    flex,
    value,
    ..
  } = &mut rename
  {
    *placeholder = "A name for this conversation".into();
    *max_lines = 1;
    *style = TextAreaStyle::from_theme(theme);
    style.padding = 8.0;
    *flex = 1.0;
    *value = app.rename.clone();
  }
  children.push(ui::container(
    Layout {
      direction: Direction::Row,
      spacing: 8.0,
      align_items: Align::End,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    vec![rename, ui::button("Rename", "rename", Look::Normal, theme)],
  ));
  children.push(ui::row_end(
    8.0,
    34.0,
    vec![
      ui::button("Close", "close-dialog", Look::Normal, theme),
      ui::button("New conversation", "new", Look::Normal, theme),
      ui::button("Resume", "resume", Look::Primary, theme),
    ],
  ));
  ui::column(8.0, children)
}

fn kind_color(k: MemoryKind) -> Color {
  let p = pal();
  match k {
    MemoryKind::User => p.khaki,
    MemoryKind::Feedback => p.orange,
    MemoryKind::Project => p.lime,
    MemoryKind::Reference => p.turquoise,
    MemoryKind::Note => p.grey70,
  }
}

fn kind_name(k: MemoryKind) -> &'static str {
  match k {
    MemoryKind::User => "user",
    MemoryKind::Feedback => "feedback",
    MemoryKind::Project => "project",
    MemoryKind::Reference => "reference",
    MemoryKind::Note => "note",
  }
}

/// The memory: what chook remembers here, a fact in full, and forgetting
/// or keeping a fact further.
pub fn memory_dialog(app: &App, inner: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let Some(Dialog::Memory(view)) = &app.model.dialog else {
    return Widget::container();
  };
  let mut children = vec![ui::label_in("Memory", 17.0, c.text, Some("bold"))];
  let close = ui::button("Close", "close-dialog", Look::Normal, theme);
  let Some(list) = &view.list else {
    children.push(ui::label("loading…", 13.0, c.text_secondary));
    children.push(ui::row_end(8.0, 34.0, vec![close]));
    return ui::column(8.0, children);
  };
  if !list.enabled {
    let why = list.off.clone().unwrap_or_else(|| "switched off".into());
    children.push(ui::markdown(
      Some("memory-off".into()),
      &format!("The memory is off here: {why}"),
      small_md(theme, c.text_secondary, 13.5),
    ));
    children.push(ui::row_end(8.0, 34.0, vec![close]));
    return ui::column(8.0, children);
  }
  if let Some(edit) = &view.edit {
    return memory_form(app, edit, inner);
  }
  let regions =
    list
      .regions
      .iter()
      .enumerate()
      .fold(Rich::new(), |r, (i, g)| {
        let r = if i > 0 {
          r.add("  ·  ", c.text_disabled)
        } else {
          r
        };
        r.add(&format!("{} {}", g.label, g.facts), c.text_secondary)
      });
  if !regions.is_empty() {
    children.push(regions.label(12.5));
  }
  if list.facts.is_empty() {
    children.push(ui::label("Nothing remembered yet.", 13.0, c.text_secondary));
  }
  let max_rows = ((app.size.y - 420.0) / 30.0).clamp(3.0, 10.0) as usize;
  let start = view
    .selected
    .saturating_sub(max_rows / 2)
    .min(list.facts.len().saturating_sub(max_rows));
  for (i, f) in list.facts.iter().enumerate().skip(start).take(max_rows) {
    let dots: String = (0..3)
      .map(|n| if n < f.importance { '●' } else { '○' })
      .collect();
    children.push(ui::clickable_row(
      inner,
      28.0,
      vec![
        (
          10.0,
          ui::label_in(
            &ui::fit(&f.name, FontFace::SansBold, 13.5, inner * 0.34),
            13.5,
            c.text,
            Some("bold"),
          ),
        ),
        (
          inner * 0.38,
          ui::label(kind_name(f.kind), 12.5, kind_color(f.kind)),
        ),
        (
          inner * 0.52,
          ui::label(
            &ui::fit(&f.region_label, FontFace::Sans, 12.5, inner * 0.3),
            12.5,
            c.text_secondary,
          ),
        ),
        (inner * 0.88, ui::label(&dots, 12.0, pal().khaki)),
      ],
      &format!("mem:{i}"),
      i == view.selected,
      theme,
    ));
  }
  if let Some(f) = view.fact() {
    children.push(ui::label(
      &ui::fit(&f.description, FontFace::Sans, 13.5, inner),
      13.5,
      c.text,
    ));
    if let Some(d) = &view.details {
      let mut body: String = d.body.chars().take(1200).collect();
      if body.len() < d.body.len() {
        body.push('…');
      }
      if !d.about.is_empty() {
        body.push_str(&format!("\n\n*About:* {}", d.about.join(", ")));
      }
      if !body.trim().is_empty() {
        children.push(ui::markdown(
          Some("memory-body".into()),
          &body,
          small_md(theme, c.text_secondary, 13.0),
        ));
      }
    }
    let writable = |k: MemoryRegionKind| {
      list.regions.iter().any(|g| g.kind == k && g.writable)
    };
    let mut buttons =
      vec![ui::button("Forget", "mem-forget", Look::Danger, theme)];
    if view.details.is_some() {
      buttons.push(ui::button("Edit", "mem-edit", Look::Normal, theme));
    }
    if matches!(
      f.region,
      MemoryRegionKind::Workspace | MemoryRegionKind::Session
    ) && writable(MemoryRegionKind::Project)
    {
      buttons.push(ui::button(
        "Keep for the project",
        "mem-project",
        Look::Normal,
        theme,
      ));
    }
    if f.region != MemoryRegionKind::Global
      && writable(MemoryRegionKind::Global)
    {
      buttons.push(ui::button(
        "Keep everywhere",
        "mem-global",
        Look::Normal,
        theme,
      ));
    }
    buttons.push(ui::button("New note", "mem-new", Look::Normal, theme));
    buttons.push(close);
    children.push(ui::row_end(8.0, 34.0, buttons));
  } else {
    let new = ui::button("New note", "mem-new", Look::Primary, theme);
    children.push(ui::row_end(8.0, 34.0, vec![new, close]));
  }
  ui::column(8.0, children)
}

fn form_field(
  id: &str,
  value: &str,
  placeholder: &str,
  lines: (usize, usize),
  submit: SubmitMode,
  theme: &Theme,
) -> Widget {
  let mut field = Widget::text_area(id);
  if let Widget::TextArea {
    placeholder: p,
    min_lines,
    max_lines,
    style,
    value: v,
    submit: s,
    ..
  } = &mut field
  {
    *p = placeholder.into();
    *min_lines = lines.0;
    *max_lines = lines.1;
    *style = TextAreaStyle::from_theme(theme);
    style.padding = 8.0;
    *v = value.to_string();
    *s = submit;
  }
  field
}

/// The note form: name (for a new note), kind, importance, description
/// and body.
fn memory_form(app: &App, edit: &MemoryEdit, inner: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let _ = inner;
  let title = match &edit.name {
    Some(name) => format!("Edit {}", name.rsplit('/').next().unwrap_or("")),
    None => "New note".into(),
  };
  let mut children = vec![ui::label_in(&title, 17.0, c.text, Some("bold"))];
  if edit.name.is_none() {
    children.push(form_field(
      MEM_NAME_ID,
      &app.mem_name,
      "name, e.g. prefers-short-answers",
      (1, 1),
      SubmitMode::Enter,
      theme,
    ));
  }
  let mut kinds = vec![ui::label("kind", 13.0, c.text_secondary)];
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
    kinds.push(ui::button(
      kind_name(k),
      &format!("mem-kind:{}", kind_name(k)),
      look,
      theme,
    ));
  }
  children.push(ui::row(6.0, 34.0, kinds));
  let mut imp = vec![ui::label("importance", 13.0, c.text_secondary)];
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
  children.push(ui::row(6.0, 34.0, imp));
  children.push(form_field(
    MEM_DESC_ID,
    &app.mem_desc,
    "one line: what it is and when it matters",
    (1, 2),
    SubmitMode::Enter,
    theme,
  ));
  children.push(form_field(
    MEM_BODY_ID,
    &app.mem_body,
    "details, in Markdown (optional)",
    (3, 8),
    SubmitMode::CtrlEnter,
    theme,
  ));
  children.push(ui::label(
    "Tab moves between the fields  ·  Ctrl+Enter saves  ·  Esc goes back",
    12.0,
    c.text_disabled,
  ));
  children.push(ui::row_end(
    8.0,
    34.0,
    vec![
      ui::button("Cancel", "mem-cancel", Look::Normal, theme),
      ui::button("Save", "mem-save", Look::Primary, theme),
    ],
  ));
  ui::column(8.0, children)
}

/// The workspace manager: the workspaces with their state, repositories,
/// branch, commits ahead and behind, changes, size and age; the
/// highlighted one with its files per repository; and the actions.
pub fn workspaces_dialog(app: &App, inner: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let p = pal();
  let Some(Dialog::Workspaces(view)) = &app.model.dialog else {
    return Widget::container();
  };
  let mut children =
    vec![ui::label_in("Workspaces", 17.0, c.text, Some("bold"))];
  let close = ui::button("Close", "close-dialog", Look::Normal, theme);
  let Some(list) = &view.list else {
    children.push(ui::label(
      "looking at the workspaces…",
      13.0,
      c.text_secondary,
    ));
    children.push(ui::row_end(8.0, 34.0, vec![close]));
    return ui::column(8.0, children);
  };
  if let Some(why) = &list.unavailable {
    children.push(ui::markdown(
      Some("ws-off".into()),
      &format!("No workspaces here: {why}"),
      small_md(theme, c.text_secondary, 13.5),
    ));
    children.push(ui::row_end(8.0, 34.0, vec![close]));
    return ui::column(8.0, children);
  }
  if !list.repos.is_empty() {
    children.push(
      Rich::new()
        .add("repositories, in merge order: ", c.text_disabled)
        .add(&list.repos.join(", "), c.text_secondary)
        .label(12.5),
    );
  }
  if list.workspaces.is_empty() {
    children.push(ui::label(
      "No helper workspaces yet. The model starts helpers for work that \
       can run on its own.",
      13.0,
      c.text_secondary,
    ));
  }
  let now = app.now_secs();
  let max_rows = ((app.size.y - 470.0) / 30.0).clamp(3.0, 9.0) as usize;
  let start = view
    .selected
    .saturating_sub(max_rows / 2)
    .min(list.workspaces.len().saturating_sub(max_rows));
  for (i, w) in list
    .workspaces
    .iter()
    .enumerate()
    .skip(start)
    .take(max_rows)
  {
    let repos: Vec<&str> = w.repos.iter().map(|r| r.name.as_str()).collect();
    let ahead: u64 = w.repos.iter().filter_map(|r| r.ahead).sum();
    let behind: u64 = w.repos.iter().filter_map(|r| r.behind).sum();
    let mut pieces = vec![
      (8.0, ui::label("●", 12.0, state_color(w.state, theme))),
      (
        24.0,
        ui::label_in(
          &ui::fit(w.display_name(), FontFace::SansBold, 13.5, inner * 0.17),
          13.5,
          c.text,
          Some("bold"),
        ),
      ),
      (
        inner * 0.21,
        ui::label(state_name(w.state), 12.0, state_color(w.state, theme)),
      ),
      (
        inner * 0.32,
        ui::label(
          &ui::fit(&repos.join(", "), FontFace::Sans, 12.0, inner * 0.13),
          12.0,
          c.text_secondary,
        ),
      ),
      (
        inner * 0.46,
        ui::label(
          &ui::fit(&w.branch, FontFace::Sans, 12.0, inner * 0.15),
          12.0,
          c.text_disabled,
        ),
      ),
    ];
    if w.state != chook_protocol::HelperState::Dropped {
      pieces.push((
        inner * 0.62,
        Rich::new()
          .add(&format!("↑{ahead}"), p.sky)
          .add(" ", c.text)
          .add(
            &format!("↓{behind}"),
            if behind > 0 { p.orange } else { p.grey62 },
          )
          .label(12.0),
      ));
      pieces.push((inner * 0.71, diffstat(w.added, w.removed).label(12.0)));
    }
    if let Some(b) = w.disk_bytes {
      pieces.push((inner * 0.82, ui::label(&bytes(b), 12.0, c.text_secondary)));
    }
    if let Some(t) = rfc3339_secs(&w.created) {
      pieces.push((
        inner * 0.92,
        ui::label(&age(now - t), 12.0, c.text_disabled),
      ));
    }
    children.push(ui::clickable_row(
      inner,
      28.0,
      pieces,
      &format!("ws:{i}"),
      i == view.selected,
      theme,
    ));
  }
  let Some(w) = view.selected() else {
    let prune = ui::button("Prune", "ws-prune", Look::Normal, theme);
    children.push(ui::row_end(8.0, 34.0, vec![prune, close]));
    return ui::column(8.0, children);
  };
  // The highlighted workspace in full (once workspaces/get answered).
  let d = view
    .details
    .as_ref()
    .filter(|d| d.name == w.name)
    .unwrap_or(w);
  let mut head = Rich::new().bold(d.display_name(), p.lavender);
  if d.short_name.is_some() {
    head = head.add(&format!("  ({})", d.name), c.text_disabled);
  }
  if let Some(m) = &d.model {
    head = head.add("  ·  ", c.text_disabled).add(m, c.text_secondary);
  }
  if d.live {
    head = head.add("  ·  ", c.text_disabled).add("at work", c.info);
  }
  children.push(head.label(14.0));
  let task = d.last_task.as_deref().unwrap_or(&d.task);
  children.push(ui::label(
    &ui::fit(task, FontFace::Sans, 13.0, inner),
    13.0,
    c.text,
  ));
  if let Some(e) = &d.error {
    children.push(ui::label(
      &ui::fit(e, FontFace::Sans, 12.5, inner),
      12.5,
      c.error,
    ));
  }
  let mut file_rows = 0;
  for r in &d.repos {
    let mut line = Rich::new().bold(&r.name, c.text);
    if let Some(into) = &r.into {
      line = line.add(&format!("  → {into}"), c.text_secondary);
    }
    line = line
      .add("  ·  ", c.text_disabled)
      .add(&format!("↑{}", r.ahead.unwrap_or(0)), p.sky)
      .add(" ", c.text)
      .add(&format!("↓{}", r.behind.unwrap_or(0)), p.grey62)
      .add("  ·  ", c.text_disabled)
      .append(diffstat(r.added, r.removed))
      .add(
        &match r.files_changed.unwrap_or(0) {
          1 => "  (1 file)".to_string(),
          n => format!("  ({n} files)"),
        },
        c.text_disabled,
      );
    if let Some(m) = &r.merged_commit {
      line = line
        .add("  ·  merged ", c.text_disabled)
        .add(m.get(..10).unwrap_or(m), p.lavender);
    }
    children.push(line.label(12.5));
    let shown = 6usize.saturating_sub(file_rows).max(2);
    for f in r.files.iter().take(shown) {
      let stat = match (f.added, f.removed) {
        (Some(a), Some(rm)) => diffstat(Some(a), Some(rm)),
        _ => Rich::new().add("binary", c.text_disabled),
      };
      children.push(ui::clickable_row(
        inner,
        20.0,
        vec![
          (
            18.0,
            ui::label_in(
              &ui::fit(&f.path, FontFace::Mono, 12.0, inner * 0.7),
              12.0,
              c.text_secondary,
              Some("mono"),
            ),
          ),
          (inner * 0.78, stat.label(12.0)),
        ],
        "",
        false,
        theme,
      ));
      file_rows += 1;
    }
    if r.files.len() > shown {
      children.push(ui::label(
        &format!("    … {} more", r.files.len() - shown),
        12.0,
        c.text_disabled,
      ));
    }
  }
  use chook_protocol::HelperState as S;
  let finished =
    matches!(d.state, S::Done | S::Failed | S::Timeout | S::Interrupted);
  match &view.stage {
    crate::model::WorkspaceStage::List => {
      let mut buttons = Vec::new();
      if d.this_session {
        buttons.push(ui::button("Watch", "ws-watch", Look::Normal, theme));
      }
      if matches!(d.state, S::Done | S::Interrupted) {
        buttons.push(ui::button("Merge", "ws-merge", Look::Primary, theme));
      }
      if finished {
        buttons.push(ui::button("Resume", "ws-resume", Look::Normal, theme));
      }
      if d.state != S::Dropped {
        buttons.push(ui::button("Rename", "ws-rename", Look::Flat, theme));
      }
      if !d.live && d.state != S::Dropped {
        buttons.push(ui::button("Drop", "ws-drop", Look::Danger, theme));
      }
      buttons.push(ui::button("Prune", "ws-prune", Look::Flat, theme));
      buttons.push(close);
      children.push(ui::row_end(8.0, 34.0, buttons));
    }
    crate::model::WorkspaceStage::ConfirmDrop(name) => {
      children.push(ui::markdown(
        Some("ws-ask".into()),
        &format!(
          "Drop **{name}**? Its folder and its memory notes are deleted; \
           whatever was not merged is gone."
        ),
        small_md(theme, c.text, 13.5),
      ));
      children.push(ui::row_end(
        8.0,
        34.0,
        vec![
          ui::button("Keep", "ws-back", Look::Normal, theme),
          ui::button("Drop", "ws-confirm", Look::Danger, theme),
        ],
      ));
    }
    crate::model::WorkspaceStage::ConfirmPrune => {
      children.push(ui::markdown(
        Some("ws-ask".into()),
        "Prune? Every **merged** workspace is deleted and dropped ones are \
         forgotten. Workspaces that are not merged stay.",
        small_md(theme, c.text, 13.5),
      ));
      children.push(ui::row_end(
        8.0,
        34.0,
        vec![
          ui::button("Keep", "ws-back", Look::Normal, theme),
          ui::button("Prune", "ws-confirm", Look::Danger, theme),
        ],
      ));
    }
    crate::model::WorkspaceStage::Rename(_)
    | crate::model::WorkspaceStage::Resume(_) => {
      let rename =
        matches!(view.stage, crate::model::WorkspaceStage::Rename(_));
      let mut field = Widget::text_area(WS_FIELD_ID);
      if let Widget::TextArea {
        placeholder,
        max_lines,
        style,
        value,
        ..
      } = &mut field
      {
        *placeholder = if rename {
          "a new short name: letters, digits and dashes".into()
        } else {
          "what the helper should do next (Enter sends)".into()
        };
        *max_lines = if rename { 1 } else { 4 };
        *style = TextAreaStyle::from_theme(theme);
        style.padding = 8.0;
        *value = app.ws_text.clone();
      }
      children.push(field);
      children.push(ui::row_end(
        8.0,
        34.0,
        vec![
          ui::button("Back", "ws-back", Look::Normal, theme),
          ui::button(
            if rename { "Rename" } else { "Resume" },
            "ws-confirm",
            Look::Primary,
            theme,
          ),
        ],
      ));
    }
  }
  ui::column(6.0, children)
}

/// A new short name for the helper `name`.
pub fn rename_helper_dialog(app: &App, name: &str) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let mut field = Widget::text_area(HELPER_NAME_ID);
  if let Widget::TextArea {
    placeholder,
    max_lines,
    style,
    value,
    ..
  } = &mut field
  {
    *placeholder = "letters, digits and dashes".into();
    *max_lines = 1;
    *style = TextAreaStyle::from_theme(theme);
    style.padding = 8.0;
    *value = app.helper_name.clone();
  }
  ui::column(
    10.0,
    vec![
      ui::label_in(&format!("Rename {name}"), 17.0, c.text, Some("bold")),
      ui::label("The old name keeps working.", 13.0, c.text_secondary),
      field,
      ui::row_end(
        8.0,
        34.0,
        vec![
          ui::button("Cancel", "close-dialog", Look::Normal, theme),
          ui::button("Rename", "rename-helper", Look::Primary, theme),
        ],
      ),
    ],
  )
}

/// The modal style for a dialog `width` wide.
pub fn modal_style(theme: &Theme, width: f32) -> ModalStyle {
  let mut s = ModalStyle::from_theme(theme);
  s.width = width;
  s
}

/// Puts two overlay layers into one.
pub fn stack(layers: Vec<Widget>, size: Vec2) -> Option<Widget> {
  match layers.len() {
    0 => None,
    1 => layers.into_iter().next(),
    _ => {
      let mut root = ui::container(
        Layout {
          direction: Direction::None,
          ..Layout::default()
        },
        0.0,
        BoxStyle::default(),
        layers,
      );
      size_root(&mut root, size);
      Some(root)
    }
  }
}

/// A confirmation dialog.
pub fn confirm(
  title: &str,
  message: &str,
  buttons: &[(&str, &str)],
  theme: &Theme,
) -> Widget {
  overlay::message_dialog(title, message, buttons, theme)
}
