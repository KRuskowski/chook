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
  ApprovalStage, Dialog, Helper, Model, Phase, Tab, effort_name, mode_name,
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
  }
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
      let state = format!("{:?}", h.state).to_lowercase();
      let mut line = Rich::new()
        .bold(&h.name, pal().lavender)
        .add("  ·  ", c.text_disabled)
        .add(&state, status_color(helper_status(h), theme));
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
      if !h.active() {
        children.push(ui::button("Drop", "helper:drop", Look::Danger, theme));
      }
    }
  }
  ui::row(8.0, 40.0, children)
}

fn status_color(s: TabStatus, theme: &Theme) -> Color {
  let c = &theme.colors;
  match s {
    TabStatus::Running => c.info,
    TabStatus::Attention => c.warning,
    TabStatus::Error => c.error,
    TabStatus::Done => c.success,
    TabStatus::None => c.text_secondary,
  }
}

/// The line under the composer: model, effort, mode, tokens, cost,
/// budget, sandbox.
pub fn status_line(m: &Model, theme: &Theme) -> Rich {
  let c = &theme.colors;
  let p = pal();
  let dot = |r: Rich| r.add("  ·  ", c.text_disabled);
  let mut r = Rich::new();
  match &m.phase {
    Phase::Starting => return r.add("starting chook…", c.text_secondary),
    Phase::Failed(_) => return r.add("chook did not start", c.error),
    Phase::Exited(why) => {
      return r.add(&format!("chook stopped ({why})"), c.error);
    }
    Phase::Ready => {}
  }
  let Some(s) = &m.status else {
    return r;
  };
  r = r.bold(&s.model, c.text);
  if let Some(e) = s.effort {
    r = r.add(" ", c.text).add(effort_name(e), effort_color(e));
  }
  r = dot(r).add(mode_name(s.mode), mode_color(s.mode));
  if let Some(t) = s.last.as_ref().and_then(usage_text) {
    r = dot(r).add(&t, c.text_secondary);
  }
  if let Some(cost) = s.session_cost {
    r = dot(r).add(&format!("{} session", dollars(cost)), c.text_secondary);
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
    r = dot(r).add(&text, color);
  }
  if !s.helpers.is_empty() {
    r = dot(r).add(&format!("{} helpers", s.helpers.len()), p.lavender);
  }
  if let Some(mem) = s.memory.as_ref().filter(|m| m.enabled) {
    let n = mem.facts;
    let text = if n == 1 {
      "1 note".into()
    } else {
      format!("{n} notes")
    };
    r = dot(r).add(&text, p.sky);
  }
  if let Some(server) = &m.server {
    let (text, color) = if server.sandbox.locked {
      ("sandboxed", p.green)
    } else if server.sandbox.root.is_some() {
      ("not sandboxed", p.coral)
    } else {
      ("chat only", c.text_secondary)
    };
    r = dot(r).add(text, color);
  }
  if m.busy() {
    r = dot(r).add("working…", c.info);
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
    *spacing = 10.0;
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
  body_children.push(status_line(&app.model, theme).label(12.5));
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
  ui::container(
    Layout {
      direction: Direction::Column,
      spacing: 6.0,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    12.0,
    style,
    children,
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
    Entry::User { text } => card(
      BoxStyle::fill(c.surface).with_radius(10.0),
      vec![
        ui::label_in("you", 12.0, p.khaki, Some("bold")),
        ui::markdown(body_id, text, ui::markdown_style(theme)),
      ],
    ),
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
        let words = reasoning.split_whitespace().count();
        let label = if *show_reasoning {
          "Hide the reasoning".to_string()
        } else {
          format!("Show the reasoning ({words} words)")
        };
        let mut b =
          ui::button(&label, &format!("reasoning:{id}"), Look::Flat, theme);
        if let Widget::Button { height, .. } = &mut b {
          *height = Some(26.0);
        }
        children.push(ui::row(0.0, 26.0, vec![b]));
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
      ui::column(0.0, vec![ui::markdown(body_id, &text, s)]).padded(4.0)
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
      ui::container(
        Layout::default(),
        0.0,
        BoxStyle::default(),
        vec![r.label(13.0)],
      )
      .padded(4.0)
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
      ui::container(
        Layout::default(),
        0.0,
        BoxStyle::default(),
        vec![ui::markdown(body_id, &text, s)],
      )
      .padded(4.0)
    }
    Entry::Error { text } => card(
      BoxStyle::fill(mix(c.error, c.background, 0.85)).with_radius(10.0),
      vec![ui::markdown(body_id, text, small_md(theme, c.text, 13.5))],
    ),
    Entry::Note { kind, text } => {
      let s = small_md(theme, notice_color(*kind, theme), 12.5);
      ui::container(
        Layout::default(),
        0.0,
        BoxStyle::default(),
        vec![ui::markdown(body_id, text, s)],
      )
      .padded(4.0)
    }
  }
}

/// Padding on all sides (gloomy containers have one padding value).
trait Padded {
  fn padded(self, pad: f32) -> Widget;
}

impl Padded for Widget {
  fn padded(mut self, pad: f32) -> Widget {
    if let Widget::Container { padding, .. } = &mut self {
      *padding = pad;
    }
    self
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
          format!("{}  {}", choice.label, i + 1)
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
        buttons.push(ui::button("No  n", "approve:n", Look::Normal, theme));
      }
      if req.answers.contains(&Decision::Decline) {
        buttons.push(ui::button("Deny  d…", "approve:d", Look::Danger, theme));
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
        "Its session  s/p"
      } else {
        "Session  s"
      };
      for (d, text, look) in [
        (Decision::Yes, "Yes  y", Look::Primary),
        (Decision::Session, session, Look::Normal),
        (Decision::Permanent, "Always  p…", Look::Normal),
        (Decision::No, "No  n", Look::Normal),
        (Decision::Decline, "Deny  d…", Look::Danger),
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
            "Add the rule  ⏎",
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
        body.push_str(&format!(
          "

*About:* {}",
          d.about.join(", ")
        ));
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
    buttons.push(close);
    children.push(ui::row_end(8.0, 34.0, buttons));
  } else {
    children.push(ui::row_end(8.0, 34.0, vec![close]));
  }
  ui::column(8.0, children)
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
