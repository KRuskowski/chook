//! The widget trees: the start screen, the session (the tab bar of the
//! sessions, header, transcript or splash or a workspace's view, the
//! memory panel, the sidebar of agents and workspaces, composer, status
//! line) and the overlay layer (popovers, confirmations, toasts).
//!
//! Everything here is a function of the app's state; the app keeps the
//! pieces that must survive a rebuild (the lists' scroll state and
//! cards, the text fields' values, the animations).

use chook_protocol::{
  Decision, HelperState, NoticeKind, Tier, TurnOutcome, Usage,
};
use gloomy_core::animation::Effect;
use gloomy_core::fonts::FontFace;
use gloomy_core::layout::{Align, Direction, Justify, Layout};
use gloomy_core::layout_engine::{measure_height, set_bounds};
use gloomy_core::overlay::{self, ModalStyle, Placement};
use gloomy_core::style::BoxStyle;
use gloomy_core::tab_bar::{TabBarItem, TabBarStyle, TabStatus};
use gloomy_core::text_area::{SubmitMode, TextAreaStyle};
use gloomy_core::theme::{mix, with_alpha};
use gloomy_core::widget::Color;
use gloomy_core::{PsychotropicPalette, Theme, Vec2, VirtualListStyle, Widget};

use crate::app::{App, Screen};
use crate::elide::{self, Fit, Line, MarkdownLine};
use crate::model::{
  ApprovalStage, Asked, Dialog, GroupState, Model, Phase, PickRow, SessionRow,
  Tab, WorkspaceStage, effort_name, mode_name,
};
use crate::motion;
use crate::transcript::{Entry, Item, ToolState, Web};
use crate::ui::{self, Icon, Look, Rich, Sign};

pub mod about;
pub mod attach;
pub mod board;
pub mod documents;
pub mod editor;
pub mod instructions;
pub mod memory;
pub mod rewind;
pub mod sandbox;
pub mod settings;
pub mod sidebar;
pub mod start_fix;
pub mod tasks;
pub mod titles;

pub const LIST_ID: &str = "transcript";
pub const COMPOSER_ID: &str = "composer";
/// The tab bar of the sessions.
pub const TABS_ID: &str = "tabs";
/// The sidebar of agents and workspaces.
pub const SIDEBAR_ID: &str = "sidebar";
/// The approval card, as the holder of the keys y, s, p, n and d.
pub const APPROVAL_ID: &str = "approval";
/// The status line's row (popovers open above its pieces).
pub const STATUS_ID: &str = "status";
/// The line above the message field that shows chook at work.
pub const WORKING_SLOT_ID: &str = "working-slot";
/// The card of the model's task list.
pub const TASKS_ID: &str = "tasks";
/// The card of the open popover.
pub const POPOVER_ID: &str = "popover";
/// The side panel (memory, workspaces).
pub const PANEL_ID: &str = "panel";
/// The transcript, for the tab change.
pub const BODY_ID: &str = "transcript-body";
pub const REASON_ID: &str = "reason";
pub const RENAME_ID: &str = "session-name";
/// The sessions popover's search field.
pub const SESSIONS_SEARCH_ID: &str = "session-search";
pub const PATH_ID: &str = "path";
/// The folders popover's path field.
pub const FOLDER_ID: &str = "folder-path";
/// The folders popover's field for a file to open in the editor.
pub const OPEN_FILE_ID: &str = "open-file-path";
/// The start screen's field for a new project's name.
pub const PROJECT_NAME_ID: &str = "project-name";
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

/// The icon of a mode.
pub fn mode_icon(mode: chook_protocol::Mode) -> Icon {
  use chook_protocol::Mode::*;
  match mode {
    Chat => Icon::MessageCircle,
    Plan => Icon::Map,
    Ask => Icon::Hand,
    AutoEdit => Icon::PencilLine,
    Yolo => Icon::Flame,
  }
}

/// What a mode does, in a few words.
pub fn mode_blurb(mode: chook_protocol::Mode) -> &'static str {
  use chook_protocol::Mode::*;
  match mode {
    Chat => "talk only, no file tools",
    Plan => "reads the project, changes nothing",
    Ask => "every change asks you first",
    AutoEdit => "changes in the folder happen right away",
    Yolo => "nothing asks; deny rules and sandbox still apply",
  }
}

/// The icons of chook's own tools that the words of their names would
/// get wrong: the helpers', the team's, the task list.
const TOOL_ICONS: [(&str, Icon); 13] = [
  ("spawn_agent", Icon::GitFork),
  ("message_agent", Icon::MessageSquare),
  ("agent_status", Icon::Activity),
  ("wait_agents", Icon::Hourglass),
  ("agent_diff", Icon::FileDiff),
  ("request_merge", Icon::GitMerge),
  ("ask_orchestrator", Icon::CircleHelp),
  ("report", Icon::Bell),
  ("board_post", Icon::StickyNote),
  ("board_search", Icon::Search),
  ("board_read", Icon::Inbox),
  ("board_promote", Icon::Star),
  ("update_tasks", Icon::ListChecks),
];

/// The icon of a tool, by the tool's name.
pub fn tool_icon(tool: &str) -> Icon {
  if let Some((_, icon)) = TOOL_ICONS.iter().find(|(n, _)| *n == tool) {
    return *icon;
  }
  let t = tool.to_ascii_lowercase();
  let has = |words: &[&str]| words.iter().any(|w| t.contains(w));
  // An MCP server's tool (`mcp__<server>__<tool>`), or reading its
  // resources.
  if t.starts_with("mcp__") || t.starts_with("mcp_") {
    Icon::Cpu
  } else if t == "hook" {
    // A hook of the user's or the project's (docs/hooks.md).
    Icon::Zap
  } else if t == "use_skill" {
    Icon::WandSparkles
  } else if has(&["read", "view", "cat"]) {
    Icon::FileText
  } else if has(&["write", "edit", "patch", "replace"]) {
    Icon::FilePen
  } else if has(&["search", "grep", "glob", "find"]) {
    Icon::Search
  } else if has(&["run", "shell", "bash", "exec", "command", "test"]) {
    Icon::Terminal
  } else if has(&["spawn", "helper", "hatch", "merge"]) {
    Icon::GitFork
  } else if has(&["memory", "remember", "recall", "forget", "note"]) {
    Icon::Brain
  } else if has(&["list", "ls", "tree"]) {
    Icon::List
  } else if has(&["web", "fetch", "http", "url"]) {
    Icon::Globe
  } else {
    Icon::Wrench
  }
}

/// A domain as a small chip: its name, no picture from the site.
fn domain_chip(domain: &str, theme: &Theme) -> Widget {
  let c = &theme.colors;
  let mut chip = ui::container(
    Layout {
      direction: Direction::Row,
      spacing: 4.0,
      align_items: Align::Center,
      ..Layout::default()
    },
    3.0,
    BoxStyle::fill(c.surface)
      .with_radius(6.0)
      .with_border(c.border, 1.0),
    vec![
      Rich::new()
        .icon(Icon::Globe, c.text_secondary)
        .add(" ", c.text)
        .add(&ui::fit(domain, FontFace::Sans, 12.0, 260.0), c.text)
        .label(12.0),
    ],
  );
  ui::set_height(&mut chip, 22.0);
  chip
}

/// A link for a web card's markdown: the text with `[`, `]` escaped,
/// the address only when it is http or https.
fn web_link(text: &str, url: &str) -> String {
  let text = text.replace('[', "\\[").replace(']', "\\]");
  if url.starts_with("https://") || url.starts_with("http://") {
    let url = url
      .replace(' ', "%20")
      .replace(')', "%29")
      .replace('(', "%28");
    format!("[{text}]({url})")
  } else {
    text
  }
}

/// What a web call got: the page's domain, its title as a link (opened
/// only on a click), sizes and whether it was indexed; or a search's
/// results. Links report `web<id>:link:<url>` (see `App::click`).
fn web_card(id: u64, web: &Web, theme: &Theme, room: f32) -> Widget {
  let c = &theme.colors;
  let link_style = small_md(theme, c.text_secondary, 12.5);
  match web {
    Web::Page(p) => {
      let mut meta = format!(
        "{} → {}",
        chook_protocol::attach::size_label(p.bytes),
        chook_protocol::attach::size_label(p.kept)
      );
      if p.indexed {
        meta.push_str(&format!(
          " · indexed, {} passages",
          p.chunks.unwrap_or_default()
        ));
      }
      if p.cached {
        meta.push_str(" · cached");
      }
      if p.truncated {
        meta.push_str(" · cut at the size limit");
      }
      let chip = domain_chip(&p.domain, theme);
      let chip_w = Rich::new()
        .icon(Icon::Globe, c.text_secondary)
        .add(" ", c.text)
        .add(&ui::fit(&p.domain, FontFace::Sans, 12.0, 260.0), c.text)
        .width(12.0)
        + 2.0 * 3.0
        + 4.0;
      let meta = elide::end(&meta, FontFace::Sans, 12.0, room - chip_w - 12.0);
      let head = ui::row(
        8.0,
        22.0,
        vec![chip, ui::label(&meta, 12.0, c.text_secondary)],
      );
      let title = p.title.clone().unwrap_or_else(|| p.url.clone());
      let link = ui::markdown(
        Some(format!("web{id}")),
        &web_link(&title, &p.url),
        link_style,
      );
      ui::column(4.0, vec![head, link])
    }
    Web::Search {
      via,
      results,
      error,
      ..
    } => {
      let via = match via.as_str() {
        "provider" => "the provider's search".to_string(),
        "searxng" => "SearXNG".to_string(),
        "brave" => "Brave Search".to_string(),
        "tavily" => "Tavily".to_string(),
        other => other.to_string(),
      };
      let mut lines: Vec<String> = results
        .iter()
        .take(8)
        .map(|r| {
          let title = if r.title.is_empty() { &r.url } else { &r.title };
          format!("- {} · {}", web_link(title, &r.url), r.domain)
        })
        .collect();
      if results.len() > 8 {
        lines.push(format!("- … {} more", results.len() - 8));
      }
      if let Some(e) = error {
        lines.push(e.clone());
      }
      let n = results.len();
      let head = ui::label(
        &format!("{n} result{} by {via}", if n == 1 { "" } else { "s" }),
        12.0,
        c.text_secondary,
      );
      let mut parts = vec![head];
      if !lines.is_empty() {
        parts.push(ui::markdown(
          Some(format!("web{id}")),
          &lines.join("\n"),
          link_style,
        ));
      }
      ui::column(4.0, parts)
    }
  }
}

/// The sign of a helper state: an icon, or a spinner while it runs.
pub fn state_icon(s: HelperState) -> Sign {
  let icon = match s {
    HelperState::Created | HelperState::Queued => Icon::Hourglass,
    HelperState::Running => return Sign::Spinner,
    HelperState::Done => Icon::CircleCheck,
    HelperState::Failed => Icon::CircleX,
    HelperState::Timeout => Icon::TimerOff,
    HelperState::Interrupted => Icon::CirclePause,
    HelperState::Merged => Icon::GitMerge,
    HelperState::Dropped => Icon::Trash2,
  };
  Sign::Icon(icon)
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
/// What the session cost so far: chook's requests and its helpers'.
pub fn session_total(s: &chook_protocol::Status) -> Option<f64> {
  match (s.session_cost, s.helpers_cost) {
    (Some(a), Some(b)) => Some(a + b),
    (a, b) => a.or(b),
  }
}

pub fn usage_text(u: &Usage) -> Option<String> {
  let (p, c) = (u.prompt_tokens?, u.completion_tokens.unwrap_or(0));
  let mut s = format!("{}→{} tok", tokens(p), tokens(c));
  if let Some(cached) = u.cache_read.filter(|c| *c > 0) {
    s.push_str(&format!(" ({} cached)", tokens(cached)));
  }
  if let Some(files) = u.attachment_tokens.filter(|n| *n > 0) {
    s.push_str(&format!(" · ~{} for files", tokens(files)));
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

/// The id of the holder of header button `action`, for anchoring.
pub fn hdr(action: &str) -> String {
  format!("hdr:{action}")
}

/// A smooth pulse from 0 to 1 and back every `period` seconds, stepped
/// a dozen times a second (see [`motion::STEPS_PER_SEC`]).
fn pulse(app: &App, period: f32) -> f32 {
  if app.reduced_motion() {
    return 0.0;
  }
  let t = app.step() as f32 / motion::STEPS_PER_SEC;
  let phase = (t / period).fract();
  0.5 - 0.5 * (phase * std::f32::consts::TAU).cos()
}

/// The tab bar of the sessions, when it shows: a tab per session (its
/// folder), with a dot while it works or waits, and a button for a new
/// one.
fn session_tabs(app: &App) -> Option<Widget> {
  if !app.tab_bar_shown() {
    return None;
  }
  let theme = &app.theme;
  let mut items = Vec::new();
  for t in app.tabs() {
    let icon = if t.dir.is_some() {
      Icon::FolderOpen
    } else {
      Icon::Plus
    };
    let mut item = TabBarItem::new(&t.title).with_icon(icon);
    if t.waiting {
      item = item
        .with_status(TabStatus::Attention)
        .with_pulse(pulse(app, 0.9))
        .with_badge("!");
    } else if t.busy {
      item = item
        .with_status(TabStatus::Running)
        .with_pulse(pulse(app, 1.6));
    } else if t.failed {
      item = item.with_status(TabStatus::Error);
    }
    items.push(item);
  }
  let mut bar = Widget::tab_bar(TABS_ID, items);
  if let Widget::TabBar {
    style,
    selected,
    flex,
    ..
  } = &mut bar
  {
    *style = TabBarStyle::from_theme(theme);
    *selected = app.session_index();
    *flex = 1.0;
  }
  // The new tab button, over the bar's line, which runs on under it.
  let style = TabBarStyle::from_theme(theme);
  let mut plus = header_button(app, Icon::Plus, "", "tab:new", Look::Flat);
  set_bounds(&mut plus, 4.0, 3.0, 34.0, 32.0);
  let mut line = ui::container(
    Layout::default(),
    0.0,
    BoxStyle::fill(style.divider),
    vec![],
  );
  set_bounds(&mut line, 0.0, 37.0, 42.0, 1.0);
  let mut holder = ui::container(
    Layout {
      direction: Direction::None,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    vec![line, plus],
  );
  if let Widget::Container { width, height, .. } = &mut holder {
    *width = Some(42.0);
    *height = Some(38.0);
  }
  let mut row = ui::container(
    Layout {
      direction: Direction::Row,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    0.0,
    BoxStyle::fill(style.background),
    vec![bar, holder],
  );
  ui::set_height(&mut row, 38.0);
  Some(row)
}

/// The icon of an action on a sidebar entry.
pub fn verb_icon(verb: &str) -> Icon {
  match verb {
    "cancel" => Icon::CircleStop,
    "merge" => Icon::GitMerge,
    "resume" => Icon::Play,
    "rename" => Icon::Pencil,
    "drop" => Icon::Trash2,
    _ => Icon::Eye,
  }
}

/// A hint line of keys and what they do: each key as a keycap.
pub fn hint_line(parts: &[(&str, &str)], theme: &Theme) -> Rich {
  let c = &theme.colors;
  let mut r = Rich::new();
  for (i, (keys, what)) in parts.iter().enumerate() {
    if i > 0 {
      r = r.add("   ", c.text_disabled);
    }
    if !keys.is_empty() {
      r = r.kbd(keys, c.text_secondary);
    }
    if !what.is_empty() {
      let sep = if keys.is_empty() { "" } else { " " };
      r = r.add(&format!("{sep}{what}"), c.text_disabled);
    }
  }
  r
}

/// An icon button with an eased hover, a dip when pressed and an id
/// for anchoring popovers to it.
pub fn header_button(
  app: &App,
  icon: Icon,
  text: &str,
  action: &str,
  look: Look,
) -> Widget {
  let mut b = ui::icon_button(icon, text, action, look, &app.theme);
  if look == Look::Flat {
    ui::ease_hover(&mut b, app.hover(action));
  }
  let (w, h) = match &b {
    Widget::Button { width, height, .. } => {
      (width.unwrap_or(34.0), height.unwrap_or(32.0))
    }
    _ => (34.0, 32.0),
  };
  set_bounds(&mut b, 0.0, 0.0, w, h);
  let id = hdr(action);
  let dip = app.anim.borrow().value(&format!("press:{action}"));
  if let Some(d) = dip.filter(|d| *d > 0.0) {
    app.effect(&id, Effect::shift(0.0, d * 1.5));
  }
  let mut holder = ui::container(
    Layout {
      direction: Direction::None,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    vec![b],
  );
  if let Widget::Container {
    width,
    height,
    id: i,
    ..
  } = &mut holder
  {
    *width = Some(w);
    *height = Some(h);
    *i = Some(id);
  }
  holder
}

/// The action of the project's name at the left of the header: back to
/// the main conversation.
pub const GO_CHAT: &str = "go-chat";
/// The action of the header's button back to the main conversation.
pub const BACK_CHAT: &str = "back-chat";

/// The project's (or the folder's) name at the left of the header,
/// with its icon: a click leads back to the main conversation from any
/// view.
fn chat_title(app: &App, compact: bool) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let m = &app.model;
  let (icon, name) = match m.project() {
    Some(project) => (Icon::Layers, project.to_string()),
    None => (
      Icon::FolderOpen,
      app
        .dir
        .as_ref()
        .and_then(|d| d.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "chook".into()),
    ),
  };
  let mut pieces = vec![(7.0, ui::icon(icon, 16.0, pal().khaki))];
  let mut width = 30.0;
  if !compact {
    let name = ui::fit(&name, FontFace::SansBold, 15.0, 280.0);
    let label = ui::label_in(&name, 15.0, c.text, Some("bold"));
    if let Widget::Label { width: w, .. } = &label {
      width += *w + 10.0;
    }
    pieces.push((31.0, label));
  }
  let mut row = ui::clickable_row(width, 30.0, pieces, GO_CHAT, false, theme);
  ui::ease_hover_row(&mut row, app.hover(GO_CHAT));
  ui::set_flex(&mut row, 0.0);
  row
}

/// Whether `w` is the flexible space between a header's left and right.
fn is_spacer(w: &Widget) -> bool {
  matches!(
    w,
    Widget::Container { flex, children, id: None, .. }
      if *flex > 0.0 && children.is_empty()
  )
}

/// The width a header's `children` take side by side, `spacing` apart.
fn row_width(children: &[Widget], spacing: f32) -> f32 {
  let each = |w: &Widget| match w {
    Widget::Label { width, .. } => *width,
    Widget::Container { width: Some(w), .. }
    | Widget::Button { width: Some(w), .. }
    | Widget::TextArea { width: Some(w), .. } => *w,
    _ => 0.0,
  };
  let sum: f32 = children.iter().map(each).sum();
  sum + spacing * children.len().saturating_sub(1) as f32
}

/// The header of the view on show, as much of it as fits: what it
/// tells gives way first (the folder's path, a helper's model), then the
/// project's name before a helper's (its icon stays), never a button.
fn header(app: &App) -> Widget {
  let room = main_width(app) - 28.0;
  for level in 0..3 {
    let children = header_at(app, level);
    if row_width(&children, 8.0) <= room {
      return ui::row(8.0, 40.0, children);
    }
  }
  ui::row(8.0, 40.0, header_at(app, 3))
}

/// The header's pieces at `level` 0 (all) to 3 (the least).
fn header_at(app: &App, level: u8) -> Vec<Widget> {
  let theme = &app.theme;
  let c = &theme.colors;
  let m = &app.model;
  let mut children = Vec::new();
  if m.tab != Tab::Main {
    // Where the helper or workspace belongs, a click away.
    children.push(chat_title(app, level >= 1));
    children.push(ui::label("›", 15.0, c.text_disabled));
  }
  match &m.tab {
    Tab::Main => {
      let folders = m.folders();
      children.push(chat_title(app, false));
      if level < 2 && folders.len() > 1 {
        let names: Vec<&str> =
          folders.iter().map(|f| f.name.as_str()).collect();
        let text = ui::fit(&names.join(" · "), FontFace::Sans, 12.0, 360.0);
        children.push(ui::label(&text, 12.0, c.text_disabled));
      } else if level < 2
        && let Some(d) = &app.dir
      {
        let path = ui::fit(&d.to_string_lossy(), FontFace::Sans, 12.0, 360.0);
        children.push(ui::label(&path, 12.0, c.text_disabled));
      }
      children.push(ui::spacer());
      if m.ready() && !folders.is_empty() {
        let count = if folders.len() > 1 {
          format!("{}", folders.len())
        } else {
          String::new()
        };
        children.push(header_button(
          app,
          Icon::Folder,
          &count,
          "folders",
          Look::Flat,
        ));
      }
      if matches!(m.phase, Phase::Failed(_) | Phase::Exited(_)) {
        children.push(header_button(
          app,
          Icon::RotateCcw,
          "Restart chook",
          "reopen",
          Look::Primary,
        ));
        children.push(header_button(
          app,
          Icon::Folder,
          "Other folder",
          "choose",
          Look::Flat,
        ));
      }
      if m.ready() {
        children.push(header_button(app, Icon::Cpu, "", "models", Look::Flat));
        children.push(header_button(
          app,
          Icon::History,
          "",
          "sessions",
          Look::Flat,
        ));
        children.push(header_button(
          app,
          Icon::SquarePen,
          "",
          "new",
          Look::Flat,
        ));
        let memory = m.status.as_ref().and_then(|s| s.memory.as_ref());
        if memory.is_some() {
          children.push(header_button(
            app,
            Icon::Brain,
            "",
            "memory",
            Look::Flat,
          ));
        }
        if m.board_available() {
          // The team board, with how many entries are unread.
          let unread = m.board.unread.len();
          let count = if unread > 0 {
            unread.to_string()
          } else {
            String::new()
          };
          children.push(header_button(
            app,
            Icon::StickyNote,
            &count,
            "board",
            Look::Flat,
          ));
        }
      }
    }
    Tab::Helper(name) => {
      let Some(h) = m.helper(name) else {
        return children;
      };
      children.push(ui::icon(Icon::Bot, 17.0, pal().lavender));
      let renaming =
        matches!(&m.dialog, Some(Dialog::RenameHelper(n)) if n == &h.name);
      if renaming {
        // The new name, typed right where the old one stands.
        let mut field = Widget::text_area(HELPER_NAME_ID);
        if let Widget::TextArea {
          placeholder,
          max_lines,
          style,
          value,
          width,
          ..
        } = &mut field
        {
          *placeholder = "letters, digits and dashes".into();
          *max_lines = 1;
          *style = TextAreaStyle::from_theme(theme);
          style.padding = 6.0;
          *value = app.helper_name.clone();
          *width = Some(220.0);
        }
        children.push(field);
        children.push(header_button(
          app,
          Icon::Check,
          "",
          "rename-helper",
          Look::Primary,
        ));
        children.push(header_button(
          app,
          Icon::X,
          "",
          "rename-helper:cancel",
          Look::Flat,
        ));
        children.push(ui::label(
          "the old name keeps working",
          12.0,
          c.text_disabled,
        ));
      } else {
        children.push(Rich::new().bold(&h.name, pal().lavender).label(14.5));
      }
      let mut line = Rich::new()
        .add("·  ", c.text_disabled)
        .icon(state_icon(h.state), state_color(h.state, theme))
        .add(state_name(h.state), state_color(h.state, theme));
      if let Some(model) = h.model.as_ref().filter(|_| level < 2) {
        line = line
          .add("  ·  ", c.text_disabled)
          .icon(Icon::Cpu, c.text_secondary)
          .add(model, c.text);
      }
      if let Some(files) = h.files_changed.filter(|_| level < 3) {
        line = line
          .add("  ·  ", c.text_disabled)
          .icon(Icon::Files, c.text_secondary)
          .add(&format!("{files} files changed"), c.text_secondary);
      }
      children.push(line.label(13.5));
      children.push(ui::spacer());
      if !renaming {
        children.push(header_button(
          app,
          Icon::Pencil,
          "",
          "helper:rename",
          Look::Flat,
        ));
      }
      if h.active() {
        children.push(header_button(
          app,
          Icon::CircleStop,
          "Cancel",
          "helper:cancel",
          Look::Normal,
        ));
      }
      if matches!(h.state, HelperState::Done | HelperState::Interrupted) {
        children.push(header_button(
          app,
          Icon::GitMerge,
          "Merge",
          "helper:merge",
          Look::Primary,
        ));
      }
      if !h.active() && h.state != HelperState::Dropped {
        children.push(header_button(
          app,
          Icon::Trash2,
          "Drop",
          "helper:drop",
          Look::Danger,
        ));
      }
    }
    Tab::Workspace(_) => workspace_header(app, level, &mut children),
  }
  if app.chat_hidden() {
    // Back to the conversation: first of the icons on the right.
    let back =
      header_button(app, Icon::MessageSquare, "", BACK_CHAT, Look::Flat);
    match children.iter().position(is_spacer) {
      Some(i) => children.insert(i + 1, back),
      None => {
        children.push(ui::spacer());
        children.push(back);
      }
    }
  }
  if app.screen == Screen::Session {
    // On the right of every view: the sidebar and the app's menu.
    let side = if app.settings.sidebar {
      Icon::PanelRightClose
    } else {
      Icon::PanelRight
    };
    children.push(header_button(app, side, "", "sidebar:toggle", Look::Flat));
    children.push(header_button(app, Icon::Menu, "", "app-menu", Look::Flat));
  }
  children
}

/// The header of a workspace's view: its name, state and model, and its
/// actions (merge, rename, drop, prune). A new name is typed in place
/// of the old one.
fn workspace_header(app: &App, level: u8, children: &mut Vec<Widget>) {
  use chook_protocol::HelperState as S;
  let theme = &app.theme;
  let c = &theme.colors;
  let Some(w) = app.model.shown_workspace() else {
    return;
  };
  children.push(ui::icon(Icon::FolderGit2, 17.0, pal().khaki));
  let renaming = matches!(
    &app.model.workspaces.stage,
    WorkspaceStage::Rename(n) if *n == w.name
  );
  if renaming {
    let mut field = Widget::text_area(WS_FIELD_ID);
    if let Widget::TextArea {
      placeholder,
      max_lines,
      style,
      value,
      width,
      ..
    } = &mut field
    {
      *placeholder = "letters, digits and dashes".into();
      *max_lines = 1;
      *style = TextAreaStyle::from_theme(theme);
      style.padding = 6.0;
      *value = app.ws_text.clone();
      *width = Some(220.0);
    }
    children.push(field);
    children.push(header_button(
      app,
      Icon::Check,
      "",
      "ws-confirm",
      Look::Primary,
    ));
    children.push(header_button(app, Icon::X, "", "ws-back", Look::Flat));
  } else {
    children.push(Rich::new().bold(w.display_name(), p_lav()).label(14.5));
  }
  let mut line = Rich::new()
    .add("·  ", c.text_disabled)
    .icon(state_icon(w.state), state_color(w.state, theme))
    .add(state_name(w.state), state_color(w.state, theme));
  if let Some(model) = w.model.as_ref().filter(|_| level < 2) {
    line = line
      .add("  ·  ", c.text_disabled)
      .icon(Icon::Cpu, c.text_secondary)
      .add(model, c.text);
  }
  if !w.this_session && level < 3 {
    line = line
      .add("  ·  ", c.text_disabled)
      .add("an earlier session", c.text_disabled);
  }
  children.push(line.label(13.5));
  children.push(ui::spacer());
  if renaming {
    return;
  }
  if app.model.workspace_resumable(&w.name) {
    children.push(header_button(
      app,
      Icon::Play,
      "Resume",
      "ws-resume",
      Look::Normal,
    ));
  }
  if matches!(w.state, S::Done | S::Interrupted) {
    children.push(header_button(
      app,
      Icon::GitMerge,
      "Merge",
      "ws-merge",
      Look::Primary,
    ));
  }
  if w.state != S::Dropped {
    children.push(header_button(
      app,
      Icon::Pencil,
      "",
      "ws-rename",
      Look::Flat,
    ));
  }
  if !w.live && w.state != S::Dropped {
    children.push(header_button(
      app,
      Icon::Trash2,
      "Drop",
      "ws-drop",
      Look::Danger,
    ));
  }
  if !app.model.stale_workspaces().is_empty() {
    children.push(header_button(
      app,
      Icon::Clock,
      "",
      "ws-prune-stale",
      Look::Flat,
    ));
  }
  children.push(header_button(app, Icon::Eraser, "", "ws-prune", Look::Flat));
}

fn p_lav() -> Color {
  pal().lavender
}

/// One piece of the status line: its text, and the action that gives it
/// a tooltip (and a click: the model, effort and mode open their
/// popovers, the notes the memory).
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
  let dim = c.text_disabled;
  let plain = |rich: Rich| StatusPiece {
    rich,
    action: None,
    tip: None,
  };
  let mut out = Vec::new();
  match &m.phase {
    Phase::Starting => {
      out.push(plain(
        Rich::new()
          .icon(Icon::Hourglass, c.text_secondary)
          .add("starting chook…", c.text_secondary),
      ));
      return out;
    }
    Phase::Failed(_) => {
      out.push(plain(
        Rich::new()
          .icon(Icon::OctagonAlert, c.error)
          .add("chook did not start", c.error),
      ));
      return out;
    }
    Phase::Exited(why) => {
      let text = format!("chook stopped ({why})");
      out.push(plain(
        Rich::new()
          .icon(Icon::OctagonAlert, c.error)
          .add(&text, c.error),
      ));
      return out;
    }
    Phase::Ready => {}
  }
  let Some(s) = &m.status else {
    return out;
  };
  out.push(piece(
    Rich::new().icon(Icon::Cpu, dim).bold(&s.model, c.text),
    "status:model",
    format!(
      "**{}** via {}  ·  click or <kbd>Ctrl+M</kbd> to pick",
      s.model, s.provider
    ),
  ));
  if let Some(e) = s.effort {
    out.push(piece(
      Rich::new()
        .icon(Icon::Gauge, dim)
        .add(effort_name(e), effort_color(e)),
      "status:effort",
      "How hard the model thinks  ·  click to change".into(),
    ));
  }
  // A mode other than the default holds for this session only.
  let only_now = m.default_mode.is_some_and(|d| d != s.mode);
  let mut mode = Rich::new()
    .icon(mode_icon(s.mode), mode_color(s.mode))
    .add(mode_name(s.mode), mode_color(s.mode));
  if only_now {
    mode = mode.add(" · this session", dim);
  }
  let default_note = match m.default_mode {
    Some(d) if only_now => {
      format!("  ·  new sessions start in **{}**", mode_name(d))
    }
    _ => String::new(),
  };
  out.push(piece(
    mode,
    "status:mode",
    format!(
      "{}{default_note}  ·  click to pick, <kbd>Shift+Tab</kbd> for the \
       next mode",
      mode_tip(s.mode)
    ),
  ));
  if let Some((text, share)) = s.context.as_ref().and_then(crate::model::meter)
  {
    out.push(piece(
      Rich::new()
        .icon(Icon::Layers, dim)
        .add(&text, context_color(share, theme)),
      "status:context",
      context_tip(s.context.as_ref().expect("a meter")),
    ));
  }
  // While the model works, its answer so far (after each request); then
  // the last answer.
  if let Some(u) = &s.turn
    && let Some(t) = usage_text(u)
  {
    out.push(piece(
      Rich::new().icon(Icon::Zap, dim).add(&t, c.text_secondary),
      "status:tokens",
      "This answer so far: tokens in → out of its requests together, \
       counted as each one ends"
        .into(),
    ));
  } else if let Some(u) = &s.last
    && let Some(t) = usage_text(u)
  {
    out.push(piece(
      Rich::new().icon(Icon::Zap, dim).add(&t, c.text_secondary),
      "status:tokens",
      format!(
        "The last answer: tokens in → out, {:.1} s",
        u.elapsed_ms as f64 / 1000.0
      ),
    ));
  }
  if let Some(cost) = session_total(s) {
    let tip = match s.helpers_cost {
      Some(h) => format!(
        "What this conversation cost so far: {} for chook, {} for its \
         helpers",
        dollars(s.session_cost.unwrap_or(0.0)),
        dollars(h)
      ),
      None => "What this conversation cost so far".into(),
    };
    out.push(piece(
      Rich::new()
        .icon(Icon::Coins, dim)
        .add(&format!("{} session", dollars(cost)), c.text_secondary),
      "status:cost",
      tip,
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
      Rich::new().icon(Icon::Wallet, dim).add(&text, color),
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
      Rich::new()
        .icon(Icon::Users, p.lavender)
        .add(&text, p.lavender),
      "status:helpers",
      format!("At work: {}", s.helpers.join(", ")),
    ));
  }
  if let Some(u) = s.workspaces.as_deref()
    && (u.disk_bytes > WORKSPACES_BIG || !u.stale.is_empty())
  {
    let big = u.disk_bytes > WORKSPACES_BIG;
    let mut rich = Rich::new().icon(Icon::Database, dim).add(
      &format!("workspaces {}", bytes(u.disk_bytes)),
      if big { c.warning } else { c.text_secondary },
    );
    let mut tip = format!(
      "The helpers' {} workspace{} take {} on disk",
      u.count,
      if u.count == 1 { "" } else { "s" },
      bytes(u.disk_bytes)
    );
    if !u.stale.is_empty() {
      rich = rich.add(&format!(" · {} stale", u.stale.len()), c.warning);
      tip.push_str(&format!(
        "  ·  stale (finished, never merged, unchanged for {} days): {}",
        u.stale_days,
        u.stale.join(", ")
      ));
    }
    tip.push_str("  ·  click for the workspaces");
    out.push(piece(rich, "status:workspaces", tip));
  }
  if let Some(mem) = s.memory.as_ref().filter(|m| m.enabled) {
    let n = mem.facts;
    let text = if n == 1 {
      "1 note".into()
    } else {
      format!("{n} notes")
    };
    out.push(piece(
      Rich::new().icon(Icon::StickyNote, p.sky).add(&text, p.sky),
      "status:notes",
      "What chook remembers here  ·  click or <kbd>Ctrl+Shift+M</kbd>".into(),
    ));
  }
  if let Some((rich, tip)) = sandbox::sandbox_chip(m, theme) {
    out.push(piece(rich, "status:sandbox", tip));
  }
  out
}

/// The colour of the context meter: calm below 60 %, khaki below 80 %,
/// coral from there on (a compaction comes soon).
pub fn context_color(share: f64, theme: &Theme) -> Color {
  if share < 0.6 {
    theme.colors.text_secondary
  } else if share < 0.8 {
    pal().khaki
  } else {
    pal().coral
  }
}

/// The context meter's tooltip.
fn context_tip(c: &chook_protocol::ContextStatus) -> String {
  use crate::model::short;
  let mut tip = match c.window {
    Some(w) => format!(
      "The context window: {} of {} tokens used",
      short(c.used),
      short(w)
    ),
    None => format!(
      "{} tokens in the next request (the model's window is unknown)",
      short(c.used)
    ),
  };
  if c.auto_compact {
    tip.push_str(&format!(
      "  ·  compacts by itself at {:.0} %",
      c.threshold * 100.0
    ));
  }
  tip.push_str("  ·  click for what fills it");
  tip
}

/// From this size on the workspaces show in the status line.
const WORKSPACES_BIG: u64 = 1_000_000_000;

/// Status pieces in the order they give way when the line does not fit
/// beside the sidebar: the model, its effort and the mode stay longest.
const STATUS_DROP_ORDER: [&str; 8] = [
  "status:tokens",
  "status:workspaces",
  "status:notes",
  "status:helpers",
  "status:cost",
  "status:sandbox",
  "status:budget",
  "status:context",
];

/// Leaves out the least important status pieces until the rest fit in
/// `room` pixels, so the line never runs under the sidebar.
pub fn fit_status(
  mut pieces: Vec<StatusPiece>,
  room: f32,
  gap_w: f32,
  size: f32,
) -> Vec<StatusPiece> {
  let width = |ps: &[StatusPiece]| -> f32 {
    let labels: f32 = ps
      .iter()
      .map(|p| match p.rich.clone().label(size) {
        Widget::Label { width, .. } => width,
        _ => 0.0,
      })
      .sum();
    labels + gap_w * ps.len().saturating_sub(1) as f32
  };
  for action in STATUS_DROP_ORDER {
    if width(&pieces) <= room {
      break;
    }
    pieces.retain(|p| p.action != Some(action));
  }
  pieces
}

/// The status line as one row: each piece a label, the ones with an
/// action over a transparent button (tooltip, click). Whether chook is
/// at work shows in the conversation (the pecking chick), not here.
pub fn status_bar(app: &App) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let size = 12.5;
  let gap = ui::label("  ·  ", size, c.text_disabled);
  let gap_w = match &gap {
    Widget::Label { width, .. } => *width,
    _ => 0.0,
  };
  let mut children = Vec::new();
  let mut buttons = Vec::new();
  let mut spots = Vec::new();
  let mut x = 0.0;
  let room = main_width(app) - 28.0;
  let pieces = fit_status(status_pieces(&app.model, theme), room, gap_w, size);
  for (i, piece) in pieces.into_iter().enumerate() {
    let rich = piece.rich;
    if i > 0 {
      let mut g = gap.clone();
      if let Widget::Label { x: gx, .. } = &mut g {
        *gx = x;
      }
      children.push(g);
      x += gap_w;
    }
    let mut label = rich.label(size);
    let w = match &mut label {
      Widget::Label { x: lx, width, .. } => {
        *lx = x;
        *width
      }
      _ => 0.0,
    };
    if let Some(action) = piece.action {
      let mut spot = ui::hotspot(action, x - 3.0, 0.0, w + 6.0, 20.0, theme);
      ui::ease_hover(&mut spot, app.hover(action));
      buttons.push(spot);
      spots.push((action.to_string(), x, w));
    }
    children.push(label);
    x += w;
  }
  *app.status_spots.borrow_mut() = spots;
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
  ui::set_id(&mut row, STATUS_ID);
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

/// The size of the Send/Stop button: a square as tall as the one-line
/// composer.
const MORPH_W: f32 = 44.0;
pub(crate) const MORPH_H: f32 = 41.6;
/// The size of its icons.
const MORPH_ICON: f32 = 19.0;

/// The one button of the input row, an icon only: Send while idle, Stop
/// (a square) while the tab on show is at work. Between the two it
/// morphs: the colour blends, the old icon slides up and fades, the new
/// one rises from below; a running Stop breathes. gloomy centres a lone
/// icon's ink in its box, so both sit in the middle of the button.
fn send_stop(app: &App) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let action = app.send_or_stop();
  let stop = app.tween(
    "send-stop",
    (action == "cancel") as u8 as f32,
    motion::MORPH,
  );
  let hover = app.hover(action);
  let danger = mix(c.error, c.background, 0.35);
  let mut bg = mix(c.primary, danger, stop);
  bg = mix(bg, c.text, 0.12 * hover);
  let breath = if action == "cancel" {
    pulse(app, 1.6)
  } else {
    0.0
  };
  let mut b =
    ui::button_sized("", action, Look::Primary, theme, MORPH_W, MORPH_H);
  if let Widget::Button { style, .. } = &mut b {
    let border = with_alpha(c.error, 0.25 + 0.5 * breath * stop);
    let fill = BoxStyle::fill(bg)
      .with_radius(8.0)
      .with_border(if stop > 0.5 { border } else { bg }, 1.5);
    style.idle = fill.clone();
    style.hover = fill.clone();
    style.active = BoxStyle::fill(mix(bg, c.text, 0.25)).with_radius(8.0);
  }
  set_bounds(&mut b, 0.0, 0.0, MORPH_W, MORPH_H);
  let face = |icon: Icon, color: Color, id: &str| {
    // The icon's box over the whole button: gloomy centres the ink.
    let mut l = ui::icon(icon, MORPH_ICON, color);
    if let Widget::Label {
      x,
      y,
      width,
      height,
      text_align,
      ..
    } = &mut l
    {
      *x = 0.0;
      *y = 0.0;
      *width = MORPH_W;
      *height = MORPH_H;
      *text_align = gloomy_core::widget::TextAlign::Center;
    }
    let mut holder = ui::container(
      Layout {
        direction: Direction::None,
        ..Layout::default()
      },
      0.0,
      BoxStyle::default(),
      vec![l],
    );
    set_bounds(&mut holder, 0.0, 0.0, MORPH_W, MORPH_H);
    ui::set_id(&mut holder, id);
    holder
  };
  let send = face(Icon::SendHorizontal, c.background, "face:send");
  let halt = face(Icon::Square, c.text, "face:stop");
  app.effect(
    "face:send",
    Effect::fade(1.0 - stop).shifted(0.0, -9.0 * stop),
  );
  app.effect(
    "face:stop",
    Effect::fade(stop).shifted(0.0, 9.0 * (1.0 - stop)),
  );
  let dip = app.anim.borrow().value(&format!("press:{action}"));
  if let Some(d) = dip.filter(|d| *d > 0.0) {
    app.effect("send-stop", Effect::shift(0.0, d * 1.5));
  }
  let mut holder = ui::container(
    Layout {
      direction: Direction::None,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    vec![b, send, halt],
  );
  if let Widget::Container {
    width, height, id, ..
  } = &mut holder
  {
    *width = Some(MORPH_W);
    *height = Some(MORPH_H);
    *id = Some("send-stop".into());
  }
  holder
}

fn composer(app: &App) -> Widget {
  let theme = &app.theme;
  let m = &app.model;
  let mut area = Widget::text_area(COMPOSER_ID);
  let placeholder = match &m.tab {
    Tab::Main if m.busy() => {
      "Message (goes in after the current step; Esc stops)".to_string()
    }
    Tab::Main => "Message chook (Enter sends, Shift+Enter: new line)".into(),
    Tab::Helper(name) => format!("Message for {name} (Enter sends)"),
    Tab::Workspace(name) => {
      let short = m
        .workspaces
        .get(name)
        .map_or(name.as_str(), |w| w.display_name());
      format!("The next task for {short} (Enter resumes it)")
    }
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
  let mut row_children = attach::composer_tools(app);
  row_children.push(area);
  row_children.push(send_stop(app));
  let row = ui::container(
    Layout {
      direction: Direction::Row,
      spacing: 6.0,
      align_items: Align::End,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    row_children,
  );
  match attach::chips(app) {
    Some(chips) => ui::column(8.0, vec![chips, row]),
    None => row,
  }
}

/// The line while a large file is indexed: its name and how far it is.
fn indexing(m: &Model, theme: &Theme) -> Option<Widget> {
  let ix = m.indexing.as_ref().filter(|_| m.tab == Tab::Main)?;
  let c = &theme.colors;
  Some(
    Rich::new()
      .icon(Icon::BookOpen, c.info)
      .add(&ix.label(), c.text_secondary)
      .label(12.5),
  )
}

/// Most commands the list above the composer shows.
const SLASH_ROWS: usize = 8;

/// The commands that fit the `/name` being typed in the composer (the
/// built-in ones the app runs, and the custom ones), with their
/// arguments and descriptions: a click (or Tab or Enter, ↑↓ to choose)
/// runs a built-in one or puts a custom one in the composer.
fn slash_list(app: &App) -> Option<Widget> {
  if app.model.tab != Tab::Main || !app.slash_open() {
    return None;
  }
  let found = app.model.slash_matches(&app.composer);
  if found.is_empty() {
    return None;
  }
  let theme = &app.theme;
  let c = &theme.colors;
  // The main column, less its margins and the list's padding.
  let width = (main_width(app) - 46.0).max(240.0);
  let selected = app.slash_selected.min(found.len() - 1);
  let mut rows = vec![
    Rich::new()
      .icon(Icon::WandSparkles, pal().khaki)
      .bold("Commands", c.text)
      .add(
        "   Tab or Enter takes it · ↑↓ choose · Esc closes",
        c.text_disabled,
      )
      .label(12.0),
  ];
  let start = selected.saturating_sub(SLASH_ROWS - 1);
  for (i, cmd) in found.iter().enumerate().skip(start).take(SLASH_ROWS) {
    let name = format!("/{}", cmd.name);
    let hint = cmd.hint.clone();
    let what = cmd.about.clone();
    let origin = cmd.origin;
    let name_w = width * 0.26;
    let hint_w = width * 0.16;
    let action = format!("slash:{}", cmd.name);
    let mut row = ui::clickable_row(
      width,
      28.0,
      vec![
        (
          10.0,
          ui::label_in(
            &ui::fit(&name, FontFace::Mono, 13.0, name_w - 14.0),
            13.0,
            c.text,
            Some("mono"),
          ),
        ),
        (
          10.0 + name_w,
          ui::label(
            &ui::fit(&hint, FontFace::Sans, 12.0, hint_w - 8.0),
            12.0,
            c.text_disabled,
          ),
        ),
        (
          10.0 + name_w + hint_w,
          ui::label(
            &ui::fit(
              &what,
              FontFace::Sans,
              12.5,
              width - name_w - hint_w - 120.0,
            ),
            12.5,
            c.text_secondary,
          ),
        ),
        (width - 100.0, ui::label(origin, 11.0, c.text_disabled)),
      ],
      &action,
      i == selected,
      theme,
    );
    ui::ease_hover_row(&mut row, app.hover(&action));
    rows.push(row);
  }
  if found.len() > SLASH_ROWS {
    rows.push(ui::label(
      &format!("… {} more", found.len() - SLASH_ROWS),
      11.5,
      c.text_disabled,
    ));
  }
  Some(ui::container(
    Layout {
      direction: Direction::Column,
      spacing: 2.0,
      align_items: Align::Start,
      ..Layout::default()
    },
    8.0,
    BoxStyle::fill(c.surface)
      .with_radius(10.0)
      .with_border(c.border, 1.0),
    rows,
  ))
}

fn queued(m: &Model, theme: &Theme) -> Option<Widget> {
  if m.queued.is_empty() || m.tab != Tab::Main {
    return None;
  }
  let c = &theme.colors;
  let mut r = Rich::new()
    .icon(Icon::Layers, c.warning)
    .bold("Queued: ", c.warning);
  for (i, q) in m.queued.iter().enumerate() {
    if i > 0 {
      r = r.add("  ·  ", c.text_disabled);
    }
    let one = q.text.lines().next().unwrap_or_default();
    r = r.add(&ui::fit(one, FontFace::Sans, 12.5, 240.0), c.text_secondary);
  }
  r = r
    .add("   sent after the current step · ", c.text_disabled)
    .kbd("Esc", c.text_secondary)
    .add(" or ", c.text_disabled)
    .kbd("↑", c.text_secondary)
    .add(" to edit", c.text_disabled);
  Some(r.label(12.5))
}

/// A bar above the composer when the question on show waits in another
/// tab: who asks and what, and a click to go there.
fn elsewhere(app: &App) -> Option<Widget> {
  let m = &app.model;
  let tab = m.approval_tab()?;
  if *tab == m.tab {
    return None;
  }
  let req = m.approval()?;
  let theme = &app.theme;
  let c = &theme.colors;
  let who = match tab {
    Tab::Main | Tab::Workspace(_) => "chook".to_string(),
    Tab::Helper(n) => format!("helper {n}"),
  };
  let width = (app.size.x - 28.0).max(200.0);
  let mut text = Rich::new()
    .icon(Icon::ShieldAlert, c.warning)
    .bold(&who, pal().lavender)
    .add(" asks: ", c.text_secondary)
    .add(&req.title, c.text)
    .add("  ", c.text)
    .bold(&req.verb, pal().khaki);
  if app.approval_focused() {
    text = text
      .add("   ", c.text)
      .kbd("Y", c.text_secondary)
      .add(" ", c.text)
      .kbd("N", c.text_secondary)
      .add(" answer here", c.text_disabled);
  }
  let show = Rich::new()
    .icon(Icon::Eye, c.text_secondary)
    .add("Show", c.text_secondary)
    .label(13.0);
  let mut row = ui::clickable_row(
    width,
    30.0,
    vec![(10.0, text.label(13.0)), (width - 80.0, show)],
    "approval:show",
    true,
    theme,
  );
  ui::ease_hover_row(&mut row, app.hover("approval:show"));
  Some(row)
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

/// The session screen around `list` (the transcript, the splash or a
/// workspace's view): the sessions' tab bar on top, the main column
/// (header, view and memory panel, composer, status line) and the
/// sidebar on the right.
pub fn session(app: &App, list: Widget) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  // The view slides in from the side of a change in the sidebar.
  let shift = app.anim.borrow().value("tab-switch").unwrap_or(1.0);
  let mut body = ui::column(0.0, vec![list]);
  ui::set_flex(&mut body, 1.0);
  ui::set_id(&mut body, BODY_ID);
  // The conversation's area clips what it holds: nothing of the
  // transcript or the splash draws over the composer, the status line,
  // a side panel or the sidebar. (It never scrolls itself: what it holds
  // fills it, and the app keeps its offset at 0.)
  if let Widget::Container { scrollable, .. } = &mut body {
    *scrollable = true;
  }
  app.effect(
    BODY_ID,
    Effect::fade(0.35 + 0.65 * shift)
      .shifted((1.0 - shift) * 28.0 * app.tab_direction(), 0.0),
  );
  let mut middle = vec![body];
  if let Some(p) = panel(app) {
    middle.push(p);
  }
  let mut middle = ui::container(
    Layout {
      direction: Direction::Row,
      spacing: 12.0,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    middle,
  );
  ui::set_flex(&mut middle, 1.0);
  let mut body_children = vec![header(app), middle];
  if let Some(ix) = indexing(&app.model, theme) {
    body_children.push(ix);
  }
  if let Some(q) = queued(&app.model, theme) {
    body_children.push(q);
  }
  if let Some(e) = elsewhere(app) {
    body_children.push(e);
  }
  if app.model.ready() && composer_shown(app) {
    if let Some(card) = tasks::card(app) {
      body_children.push(card);
    }
    body_children.push(working_slot(app));
    if let Some(list) = slash_list(app) {
      body_children.push(list);
    }
    body_children.push(composer(app));
  }
  body_children.push(status_bar(app));
  let mut main = ui::container(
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
  ui::set_flex(&mut main, 1.0);
  // The editor beside the conversation, or in its place.
  let room = app.size.x - sidebar_width(app);
  let editor_w = editor::surface_width(app, room);
  let mut row = match editor::surface(app, editor_w - 1.0) {
    Some(ed) if editor::takes_row(app, room) => vec![ed],
    Some(ed) => vec![main, ed],
    None => vec![main],
  };
  if let Some(side) = crate::view::sidebar::sidebar(app) {
    row.push(side);
  }
  let mut row = ui::container(
    Layout {
      direction: Direction::Row,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    row,
  );
  ui::set_flex(&mut row, 1.0);
  let mut children = Vec::new();
  if let Some(t) = session_tabs(app) {
    children.push(t);
  }
  children.push(row);
  let mut root = ui::container(
    Layout {
      direction: Direction::Column,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    0.0,
    BoxStyle::fill(c.background),
    children,
  );
  size_root(&mut root, app.size);
  root
}

/// The composer shows in the session's and the helpers' views, and in a
/// finished workspace's, whose next task it takes.
fn composer_shown(app: &App) -> bool {
  if app.model.memory().is_some() || app.model.board_open() {
    return false;
  }
  match &app.model.tab {
    Tab::Workspace(name) => app.model.workspace_resumable(name),
    _ => true,
  }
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
  let chevron = if open {
    Icon::ChevronDown
  } else {
    Icon::ChevronRight
  };
  ui::clickable_row(
    w + 34.0,
    24.0,
    vec![
      (5.0, ui::icon(chevron, 14.0, pal().lavender)),
      (22.0, label),
    ],
    action,
    false,
    theme,
  )
}

pub(crate) fn small_md(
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
/// A change's diff longer than this many lines is folded ...
const CHANGE_FOLD_AFTER: usize = 40;
/// ... to its first this many lines.
const CHANGE_FOLDED: usize = 24;

/// The width of the text in a card ([`card`]) built for `width`: its
/// margin and padding off.
fn card_room(width: f32) -> f32 {
  width - 2.0 * (4.0 + 12.0)
}

/// The width of the text of a line ([`indented`]) built for `width`.
fn line_room(width: f32) -> f32 {
  width - 2.0 * 3.0 - 14.0
}

/// The card of `item` for a transcript `width` pixels wide (the list's
/// width less its padding); `open`: its title is shown whole.
pub fn entry_widget(
  item: &Item,
  theme: &Theme,
  width: f32,
  open: bool,
) -> Widget {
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
      let (icon, what) = if *resumed {
        (Icon::History, "Conversation resumed")
      } else {
        (Icon::Sprout, "New conversation")
      };
      let mut head =
        Line::new()
          .icon(icon, p.khaki)
          .bold(what, p.khaki, Fit::Keep);
      if let Some(t) = title {
        head = head.add("  ·  ", c.text_disabled, Fit::Keep).add(
          &elide::first_line(t),
          c.text,
          Fit::End(2),
        );
      }
      if *resumed {
        head = head.add(
          &format!("  ·  {messages} messages"),
          c.text_secondary,
          Fit::Drop(1),
        );
      }
      let room = card_room(width);
      let mut children =
        vec![titles::label_row(id, &head, 13.0, room, open, theme)];
      if open && let Some(t) = title {
        children.push(ui::markdown(
          Some(format!("e{id}-title")),
          &titles::plain_markdown(t),
          small_md(theme, c.text_secondary, 12.5),
        ));
      }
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
    Entry::User {
      text,
      attachments,
      turn,
      changed,
    } => {
      // A bubble on the right, only as wide as its text (up to four
      // fifths of the transcript).
      let mut body = ui::markdown(body_id, text, ui::conversation_style(theme));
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
      let who = Rich::new().icon(Icon::User, p.khaki).bold("you", p.khaki);
      let mut who = who.label(12.0);
      if let Widget::Label { text_align, .. } = &mut who {
        *text_align = gloomy_core::widget::TextAlign::Right;
      }
      let mut children = vec![who];
      if let Some(files) = attach::card_files(id, attachments, false, theme) {
        children.push(files);
      }
      if !text.trim().is_empty() || attachments.is_empty() {
        children.push(bubble);
      }
      // What its turn changed can be put back.
      if let Some(t) = turn
        && *changed > 0
      {
        let what = if *changed == 1 {
          "Undo changes (1 file)".to_string()
        } else {
          format!("Undo changes ({changed} files)")
        };
        children.push(ui::icon_button(
          Icon::Undo2,
          &what,
          &format!("undo:{t}"),
          Look::Flat,
          theme,
        ));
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
        children,
      ))
    }
    Entry::Assistant {
      text,
      reasoning,
      streaming,
      show_reasoning,
    } => {
      let mut head = Rich::new()
        .icon(Icon::Bird, p.lavender)
        .bold("chook", p.lavender);
      if *streaming {
        head = head
          .add("  ·  ", c.text_disabled)
          .icon(Icon::Feather, c.text_disabled)
          .add("writing…", c.text_disabled);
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
          let size = ui::text_sizes().conversation_px(13.0);
          let mut s = small_md(theme, c.text_secondary, size);
          s.emphasis = Some(c.text_secondary);
          children.push(ui::markdown(
            Some(format!("e{id}-reasoning")),
            reasoning,
            s,
          ));
        }
      }
      if !text.is_empty() || reasoning.is_empty() {
        children.push(ui::markdown(
          body_id,
          text,
          ui::conversation_style(theme),
        ));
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
      attachments,
      web,
      ..
    } => {
      // The tool's own icon once done; how it stands before and if not.
      let (dot, color): (Sign, Color) = match state {
        ToolState::Preparing => (Icon::CircleDashed.into(), c.text_disabled),
        ToolState::Running => (Sign::Spinner, c.info),
        ToolState::Done => (tool_icon(tool).into(), c.success),
        ToolState::Failed => (Icon::CircleX.into(), c.error),
        ToolState::Skipped => (Icon::CircleSlash.into(), c.text_disabled),
      };
      let mut lead = format!("**{dot}** ");
      if *step {
        // A step under the call before it.
        lead = format!("{} {lead}", Icon::CornerDownRight);
      }
      let mut line = MarkdownLine::new().text(&lead, Fit::Keep);
      let text = |t: &str| elide::first_line(t);
      line = match state {
        ToolState::Preparing => {
          line.text(&format!("preparing {tool}…"), Fit::End(2))
        }
        ToolState::Running => {
          line.text(&text(&format!("{label}…")), Fit::End(2))
        }
        _ => {
          // The file a call read or changed: its path cut in the
          // middle, and once done a link into the editor.
          let t = text(title.as_deref().unwrap_or(label));
          let link = |p: &str| format!("{FILE_LINK}{p}");
          match changed_file(&t).and_then(|p| file_link_parts(&t, &p)) {
            Some((before, path, after)) => line
              .text(&before, Fit::Keep)
              .path(
                &path,
                (*state == ToolState::Done).then(|| link(&path)).as_deref(),
                Fit::Middle(2),
              )
              .text(&after, Fit::End(1)),
            None => line.text(&t, Fit::End(2)),
          }
        }
      };
      // A web card says it all below.
      if let Some(d) =
        detail.as_ref().filter(|d| !d.is_empty() && web.is_none())
      {
        line = line.text(&format!(" · {}", text(d)), Fit::End(0));
      }
      let mut s = small_md(theme, c.text_secondary, 13.0);
      s.strong = Some(color);
      let room = line_room(width);
      let row =
        titles::markdown_row(id, body_id, &line, s.clone(), room, open, theme);
      let mut parts = vec![row];
      if open && let Some(whole) = titles::whole(&item.entry) {
        let mut s = small_md(theme, c.text_secondary, 12.5);
        s.strong = Some(color);
        parts.push(ui::markdown(Some(format!("e{id}-title")), &whole, s));
      }
      if let Some(w) = web {
        parts.push(web_card(id, w, theme, room));
      }
      if let Some(files) = attach::card_files(id, attachments, true, theme) {
        parts.push(files);
      }
      if parts.len() == 1 {
        indented(parts.remove(0))
      } else {
        indented(ui::column(6.0, parts))
      }
    }
    Entry::Command {
      id: cmd,
      command,
      cwd,
      background,
      output,
      dropped,
      running,
      exit_code,
      ended,
      duration_ms,
      lines,
      expanded,
      ..
    } => {
      let (icon, color, state): (Sign, Color, String) =
        match (running, exit_code, ended) {
          (true, _, _) => (Sign::Spinner, c.info, "running…".to_string()),
          (false, _, Some(how)) => (Icon::CircleX.into(), c.error, how.clone()),
          (false, Some(0), None) => {
            (Icon::Terminal.into(), c.success, "exit 0".into())
          }
          (false, Some(code), None) => {
            (Icon::CircleX.into(), c.error, format!("exit {code}"))
          }
          (false, None, None) => {
            (Icon::CircleX.into(), c.error, "ended".into())
          }
        };
      // Very long commands: only what a line can ever show is measured.
      let first: String =
        elide::first_line(command).chars().take(1000).collect();
      let mut head = Line::new()
        .icon(icon, color)
        .bold(&format!("$ {first}"), c.text, Fit::End(3))
        .add(&format!("  {state}"), color, Fit::Keep);
      if !*running {
        head = head.add(
          &format!(
            "  ·  {:.1} s  ·  {lines} lines",
            *duration_ms as f64 / 1000.0
          ),
          c.text_secondary,
          Fit::Drop(1),
        );
      }
      if cwd != "." {
        head =
          head.add(&format!("  ·  in {cwd}"), c.text_disabled, Fit::Drop(0));
      }
      if *background {
        head = head.add("  ·  background", c.text_disabled, Fit::Drop(2));
      }
      let room = card_room(width);
      let mut children =
        vec![titles::label_row(id, &head, 13.0, room, open, theme)];
      if open && let Some(whole) = titles::whole(&item.entry) {
        children.push(ui::markdown(
          Some(format!("e{id}-title")),
          &whole,
          ui::markdown_style(theme),
        ));
      }
      let all: Vec<&str> = output.trim_end_matches('\n').lines().collect();
      const FOLDED: usize = 12;
      let from = if *expanded {
        0
      } else {
        all.len().saturating_sub(FOLDED)
      };
      if !all.is_empty() {
        let mut text = String::new();
        if *dropped > 0 {
          text.push_str("… earlier output left out …\n");
        } else if from > 0 {
          text.push_str(&format!("… {from} lines above …\n"));
        }
        text.push_str(&all[from..].join("\n"));
        let f = fence(&text);
        children.push(ui::markdown(
          body_id,
          &format!("{f}text\n{text}\n{f}"),
          ui::markdown_style(theme),
        ));
      }
      let mut buttons = Vec::new();
      if all.len() > FOLDED {
        let label = if *expanded {
          "Show less".to_string()
        } else {
          format!("Show all {} lines", all.len())
        };
        buttons.push(ui::button(
          &label,
          &format!("command:toggle:{id}"),
          Look::Flat,
          theme,
        ));
      }
      if *running {
        buttons.push(ui::button(
          "Stop",
          &format!("command:stop:{cmd}"),
          Look::Danger,
          theme,
        ));
      }
      if !buttons.is_empty() {
        children.push(ui::row(6.0, 28.0, buttons));
      }
      card(
        BoxStyle::fill(mix(c.surface, c.background, 0.5)).with_radius(10.0),
        children,
      )
    }
    Entry::Change {
      title,
      summary,
      diff,
      expanded,
    } => {
      // A long diff (a whole new file, say) shows its first lines; the
      // rest is a click away.
      let all: Vec<&str> = diff.trim_end_matches('\n').lines().collect();
      let folded = !*expanded && all.len() > CHANGE_FOLD_AFTER;
      let mut shown = if folded {
        all[..CHANGE_FOLDED].join("\n")
      } else {
        all.join("\n")
      };
      if folded {
        let more = all.len() - CHANGE_FOLDED;
        shown.push_str(&format!("\n… {more} more lines …"));
      }
      let f = fence(&shown);
      let text = format!("{f}diff\n{shown}\n{f}");
      let head = Line::new()
        .icon(Icon::FileDiff, c.success)
        .bold(&elide::first_line(title), c.text, Fit::Middle(2))
        .add(
          &format!("  {}", elide::first_line(summary)),
          c.text_secondary,
          Fit::End(1),
        );
      let room = card_room(width);
      let mut children =
        vec![titles::label_row(id, &head, 13.0, room, open, theme)];
      if open && let Some(whole) = titles::whole(&item.entry) {
        children.push(ui::markdown(
          Some(format!("e{id}-title")),
          &whole,
          small_md(theme, c.text_secondary, 12.5),
        ));
      }
      children.push(ui::markdown(body_id, &text, ui::markdown_style(theme)));
      let mut buttons = Vec::new();
      if all.len() > CHANGE_FOLD_AFTER {
        let label = if *expanded {
          "Show less".to_string()
        } else {
          format!("Show all {} lines", all.len())
        };
        buttons.push(ui::button(
          &label,
          &format!("change:toggle:{id}"),
          Look::Flat,
          theme,
        ));
      }
      // The file, in the editor.
      if let Some(path) = changed_file(title) {
        buttons.push(ui::icon_button(
          Icon::SquarePen,
          "Open in the editor",
          &format!("editor:file:{path}"),
          Look::Flat,
          theme,
        ));
      }
      if !buttons.is_empty() {
        children.push(ui::row(6.0, 28.0, buttons));
      }
      card(
        BoxStyle::fill(mix(c.surface, c.background, 0.5)).with_radius(10.0),
        children,
      )
    }
    Entry::Approval {
      title,
      summary,
      decision,
      ..
    } => {
      let (answer, color, icon) = match decision {
        None => ("waiting".to_string(), c.warning, Icon::ShieldAlert),
        Some(d @ (Decision::Yes | Decision::Session | Decision::Permanent)) => {
          (decision_text(*d).to_string(), c.success, Icon::ShieldCheck)
        }
        Some(d) => (decision_text(*d).to_string(), c.error, Icon::ShieldOff),
      };
      let fit = if changed_file(title).is_some() {
        Fit::Middle(2)
      } else {
        Fit::End(2)
      };
      let mut r = Line::new().icon(icon, color).add(
        &elide::first_line(title),
        c.text,
        fit,
      );
      if !summary.is_empty() {
        r = r.add(
          &format!("  {}", elide::first_line(summary)),
          c.text_secondary,
          Fit::End(1),
        );
      }
      r = r.add("  →  ", c.text_disabled, Fit::Keep).add(
        &answer,
        color,
        Fit::Keep,
      );
      let row = titles::label_row(id, &r, 13.0, line_room(width), open, theme);
      match titles::whole(&item.entry).filter(|_| open) {
        Some(whole) => indented(ui::column(
          4.0,
          vec![
            row,
            ui::markdown(
              Some(format!("e{id}-title")),
              &whole,
              small_md(theme, c.text_secondary, 12.5),
            ),
          ],
        )),
        None => indented(row),
      }
    }
    Entry::Turn {
      outcome,
      usage,
      error,
      ..
    } => {
      let (what, color, icon) = match outcome {
        TurnOutcome::Answer => ("answered", c.text_secondary, Icon::Check),
        TurnOutcome::Stopped => ("stopped", c.warning, Icon::CircleStop),
        TurnOutcome::Quit => {
          ("stopped at the approval", c.warning, Icon::CircleStop)
        }
        TurnOutcome::Rounds => (
          "stopped at a limit of tool rounds",
          c.warning,
          Icon::RefreshCw,
        ),
        TurnOutcome::Error => ("failed", c.error, Icon::CircleX),
      };
      let mut text = format!("**{icon} {what}**");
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
      vec![ui::markdown(
        body_id,
        &format!("{}  {text}", Icon::OctagonAlert),
        small_md(theme, c.text, 13.5),
      )],
    ),
    Entry::Note { kind, text } => {
      let icon = match kind {
        NoticeKind::Note => Icon::Info,
        NoticeKind::Warning => Icon::TriangleAlert,
        NoticeKind::Error => Icon::CircleAlert,
        NoticeKind::Approval => Icon::ShieldCheck,
      };
      let s = small_md(theme, notice_color(*kind, theme), 12.5);
      indented(ui::markdown(body_id, &format!("{icon} {text}"), s))
    }
    Entry::Summary {
      summary,
      tokens_before,
      tokens_after,
      open,
    } => {
      use crate::model::short;
      let rule = || {
        let mut r = ui::container(
          Layout::default(),
          0.0,
          BoxStyle::fill(with_alpha(p.lavender, 0.35)),
          Vec::new(),
        );
        ui::set_height(&mut r, 1.0);
        ui::set_flex(&mut r, 1.0);
        r
      };
      let action = format!("summary:{id}");
      let mut head = Rich::new()
        .icon(Icon::Layers, p.lavender)
        .add("conversation summarized here", p.lavender)
        .add("  ·  ", c.text_disabled)
        .add(
          if *open {
            "hide summary"
          } else {
            "show summary"
          },
          c.info,
        )
        .label(12.5);
      ui::set_flex(&mut head, 0.0);
      let w = match &head {
        Widget::Label { width, .. } => *width,
        _ => 0.0,
      };
      let toggle = ui::clickable_row(
        w + 16.0,
        24.0,
        vec![(8.0, head)],
        &action,
        false,
        theme,
      );
      let tokens = ui::label(
        &format!(
          "{} → {} tokens",
          short(*tokens_before),
          short(*tokens_after)
        ),
        11.5,
        c.text_disabled,
      );
      let mut children = vec![ui::row(
        10.0,
        24.0,
        vec![rule(), toggle, sized_flex(tokens), rule()],
      )];
      if *open {
        children.push(card(
          BoxStyle::fill(mix(c.surface, c.background, 0.5)).with_radius(10.0),
          vec![ui::markdown(
            body_id,
            summary,
            small_md(theme, c.text_secondary, 13.0),
          )],
        ));
      }
      margin(ui::column(6.0, children))
    }
    Entry::Loading { messages } => indented(
      Rich::new()
        .spinner(c.info)
        .add(
          &format!("Loading the conversation… ({messages} messages)"),
          c.text_secondary,
        )
        .label(13.0),
    ),
    Entry::Compacting => indented(
      Rich::new()
        .spinner(c.info)
        .add("compacting the conversation…", c.text_secondary)
        .label(13.0),
    ),
    Entry::Recalled {
      passages,
      messages,
      conversations,
    } => {
      let list: Vec<String> =
        messages.iter().map(|n| format!("#{n}")).collect();
      let titles: Vec<String> =
        conversations.iter().map(|t| format!("“{t}”")).collect();
      let s = if *passages == 1 { "" } else { "s" };
      let text = match (list.is_empty(), titles.is_empty()) {
        (_, true) => {
          format!(
            "recalled {passages} passage{s} from earlier ({})",
            list.join(", ")
          )
        }
        (true, false) => format!(
          "recalled {passages} passage{s} from earlier conversations ({})",
          titles.join(", ")
        ),
        (false, false) => format!(
          "recalled {passages} passage{s} from earlier ({}) and from \
           earlier conversations ({})",
          list.join(", "),
          titles.join(", ")
        ),
      };
      let room = width - 8.0;
      let mut line = Line::new()
        .icon(Icon::History, p.sky)
        .add(&text, c.text_disabled, Fit::End(1))
        .fit(11.5, room)
        .rich
        .label(11.5);
      if let Widget::Label {
        text_align,
        width: w,
        ..
      } = &mut line
      {
        *text_align = gloomy_core::widget::TextAlign::Right;
        *w = w.min(room);
      }
      margin(line)
    }
    Entry::Question {
      id: qid,
      question,
      options,
      escalated,
      note,
      end,
    } => question_card(*qid, question, options, *escalated, note, end, theme),
    Entry::Continue {
      id: cid,
      text,
      more,
      answer,
    } => continue_card(*cid, text, more, *answer, theme),
  }
}

/// A question at a limit (rounds, a loop, its cost): go on, or stop and
/// have the model sum up; once answered, the answer.
fn continue_card(
  cid: u64,
  text: &str,
  more: &str,
  answer: Option<bool>,
  theme: &Theme,
) -> Widget {
  let c = &theme.colors;
  let open = answer.is_none();
  let color = if open { c.warning } else { c.text_secondary };
  let mut children = vec![
    Rich::new()
      .icon(Icon::RefreshCw, color)
      .add(text, c.text)
      .label(13.5),
  ];
  match answer {
    None => children.push(ui::row(
      6.0,
      30.0,
      vec![
        ui::button(
          &ui::plain(&format!("Keep going · {more}")),
          &format!("continue:{cid}:go"),
          Look::Normal,
          theme,
        ),
        ui::button(
          &ui::plain("Stop and sum up"),
          &format!("continue:{cid}:stop"),
          Look::Normal,
          theme,
        ),
      ],
    )),
    Some(go) => {
      let said = if go {
        "you let it go on"
      } else {
        "stopped here; the model sums up what it found"
      };
      children.push(Rich::new().add(said, c.text_secondary).label(12.5));
    }
  }
  let fill = if open {
    mix(c.warning, c.background, 0.975)
  } else {
    mix(c.surface, c.background, 0.5)
  };
  card(BoxStyle::fill(fill).with_radius(10.0), children)
}

/// A label that keeps its own width in a row.
fn sized_flex(mut w: Widget) -> Widget {
  ui::set_flex(&mut w, 0.0);
  w
}

/// A helper's question to its orchestrator: what it asks, the
/// orchestrator's note when it passed the question on to the user, and,
/// while it waits, its options as buttons (the message field answers
/// too); once settled, who answered what.
fn question_card(
  qid: u64,
  question: &str,
  options: &[String],
  escalated: bool,
  note: &Option<String>,
  end: &Option<(chook_protocol::QuestionEnd, Option<String>)>,
  theme: &Theme,
) -> Widget {
  use chook_protocol::QuestionEnd;
  let c = &theme.colors;
  let p = pal();
  let open = end.is_none();
  let to = if escalated {
    "asks you"
  } else {
    "asks the orchestrator"
  };
  let color = if open { c.warning } else { c.text_secondary };
  let head = Rich::new()
    .icon(Icon::CircleHelp, color)
    .bold(to, color)
    .label(12.5);
  let mut children = vec![
    head,
    ui::markdown(
      Some(format!("q{qid}")),
      question,
      small_md(theme, c.text, 14.0),
    ),
  ];
  if let Some(n) = note {
    children.push(
      Rich::new()
        .icon(Icon::Bird, p.lavender)
        .add("the orchestrator: ", c.text_secondary)
        .add(n, c.text)
        .label(12.5),
    );
  }
  match end {
    None => {
      if !options.is_empty() {
        let buttons: Vec<Widget> = options
          .iter()
          .enumerate()
          .take(6)
          .map(|(i, o)| {
            ui::button(
              &ui::plain(o),
              &format!("question:{qid}:{i}"),
              Look::Normal,
              theme,
            )
          })
          .collect();
        children.push(ui::row(6.0, 30.0, buttons));
      }
      children.push(
        Rich::new()
          .add(
            "Type an answer below to answer it yourself.",
            c.text_disabled,
          )
          .label(12.0),
      );
    }
    Some((by, answer)) => {
      let (who, icon) = match by {
        QuestionEnd::Orchestrator => ("the orchestrator answered", Icon::Bird),
        QuestionEnd::User => ("you answered", Icon::User),
        QuestionEnd::Timeout => ("no answer in time; it decides", Icon::Clock),
        QuestionEnd::Gone => ("it stopped waiting", Icon::CircleSlash),
      };
      let mut r = Rich::new()
        .icon(icon, c.text_secondary)
        .add(who, c.text_secondary);
      if let Some(a) = answer {
        r = r.add(": ", c.text_secondary).add(a, c.text);
      }
      children.push(r.label(12.5));
    }
  }
  let fill = if open {
    mix(c.warning, c.background, 0.975)
  } else {
    mix(c.surface, c.background, 0.5)
  };
  card(BoxStyle::fill(fill).with_radius(10.0), children)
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

/// The chick of the splash and the start screen. It hops in once when
/// the screen appears (no loop: an idle window stays idle).
fn mascot(app: &App) -> Widget {
  mascot_sized(app, 40.0)
}

/// The chick, `size` pixels high.
fn mascot_sized(app: &App, size: f32) -> Widget {
  let hop = app.tween_from("mascot", 0.0, 1.0, 0.6);
  let lift =
    (hop * std::f32::consts::PI).sin() * size * 0.25 * (1.0 - hop * 0.4);
  let face = if hop < 0.98 { "(^>" } else { "(•>" };
  let chick = ui::label_in(face, size, pal().khaki, Some("bold"));
  let mut holder = ui::column(0.0, vec![chick]);
  ui::set_id(&mut holder, "mascot");
  app.effect("mascot", Effect::fade(0.3 + 0.7 * hop).shifted(0.0, -lift));
  holder
}

/// The id of the splash's scrolling column.
pub const SPLASH_ID: &str = "splash";

/// The splash in place of an empty transcript: the chicken, a fact, the
/// sandbox report and the session's notes. While starting or after a
/// failure it says so. It sits in the middle of the conversation's area
/// when there is room; in a low window a compact form (a small chick,
/// the report in a line or two with the rest behind Details, the keys
/// behind ?) takes its place, and what is still too tall scrolls. The
/// conversation's area clips it either way.
pub fn splash(app: &App) -> Widget {
  // The conversation's area as the last layout had it, else a guess.
  let room = app.splash_room.unwrap_or_else(|| {
    Vec2::new(app.size.x - panel_width(app), app.size.y - 200.0)
  });
  let width = (room.x - 48.0).clamp(240.0, 640.0);
  let full = splash_children(app, width);
  let ready = matches!(app.model.phase, Phase::Ready);
  // Measured as it would be laid out, with the column's padding.
  let tall = measure_height(&splash_column(full.clone(), width), width)
    + 2.0 * SPLASH_PAD
    > room.y;
  let fits = |c: &Vec<Widget>| {
    measure_height(&splash_column(c.clone(), width), width) + 2.0 * SPLASH_PAD
      <= room.y
  };
  let children = if ready && tall {
    // What fits of the rest: the fact, then the keys.
    [(true, true), (true, false), (false, false)]
      .into_iter()
      .map(|(fact, keys)| compact_splash(app, fact, keys))
      .find(|c| fits(c))
      .unwrap_or_else(|| compact_splash(app, false, false))
  } else {
    full
  };
  let mut outer = ui::container(
    Layout {
      direction: Direction::Column,
      justify_content: Justify::Center,
      align_items: Align::Center,
      ..Layout::default()
    },
    SPLASH_PAD,
    BoxStyle::default(),
    vec![splash_column(children, width)],
  );
  ui::set_flex(&mut outer, 1.0);
  if let Widget::Container { scrollable, id, .. } = &mut outer {
    *scrollable = true;
    *id = Some(SPLASH_ID.into());
  }
  outer
}

/// Space around the splash in its area.
const SPLASH_PAD: f32 = 12.0;

/// The splash's column, `width` wide.
fn splash_column(children: Vec<Widget>, width: f32) -> Widget {
  let mut inner = ui::column(10.0, children);
  if let Widget::Container { width: w, .. } = &mut inner {
    *w = Some(width);
  }
  ui::set_flex(&mut inner, 0.0);
  inner
}

/// The splash in a low window: the chick and the version in a line,
/// with buttons for the details and the keys; the sandbox report as one
/// or two lines of text (all of it behind Details).
fn compact_splash(app: &App, fact: bool, keys_shown: bool) -> Vec<Widget> {
  let theme = &app.theme;
  let c = &theme.colors;
  let m = &app.model;
  let version = m
    .server
    .as_ref()
    .map(|s| format!("  {}", s.version))
    .unwrap_or_default();
  let title = Rich::new()
    .bold("chook", c.text)
    .add(&version, c.text_disabled)
    .label(18.0);
  let details = if app.splash_details {
    "Less"
  } else {
    "Details"
  };
  let mut more = ui::icon_button(
    if app.splash_details {
      Icon::ChevronUp
    } else {
      Icon::ChevronDown
    },
    details,
    "splash:details",
    Look::Flat,
    theme,
  );
  ui::ease_hover(&mut more, app.hover("splash:details"));
  let mut top = vec![mascot_sized(app, 22.0), title, ui::spacer(), more];
  if !keys_shown {
    let mut keys = ui::icon_button(
      Icon::CircleHelp,
      "",
      "splash:keys",
      if app.splash_keys {
        Look::Selected
      } else {
        Look::Flat
      },
      theme,
    );
    ui::ease_hover(&mut keys, app.hover("splash:keys"));
    top.push(keys);
  }
  let mut children = vec![ui::row(10.0, 34.0, top)];
  if fact && let Some(f) = m.server.as_ref().and_then(|s| s.fact.as_ref()) {
    let mut st = small_md(theme, c.text_secondary, 13.0);
    st.emphasis = Some(pal().sand);
    children.push(ui::markdown(
      Some("fact".into()),
      &format!("*Did you know:* {f}"),
      st,
    ));
  }
  if app.splash_details {
    children.push(sandbox_card(m, theme));
    if let Some(n) = session_notes(m) {
      children.push(ui::markdown(
        Some("notes".into()),
        &n,
        small_md(theme, c.text_secondary, 12.5),
      ));
    }
  } else if let Some(line) = sandbox_line(m) {
    children.push(ui::markdown(
      Some("report".into()),
      &line,
      small_md(theme, c.text_secondary, 12.5),
    ));
  }
  if let Some(b) = instructions_button(app) {
    children.push(b);
  }
  if keys_shown || app.splash_keys {
    children.push(keys_hint(theme));
  }
  children
}

/// The sandbox report in a line or two: the project, the folder, the
/// lock, the network, the model and the mode.
fn sandbox_line(m: &Model) -> Option<String> {
  let server = m.server.as_ref()?;
  let sb = &server.sandbox;
  let mut parts = Vec::new();
  if let Some(p) = &sb.project {
    parts.push(format!("**{p}**"));
  }
  match (&sb.root, sb.folders.len()) {
    (_, n) if n > 1 => parts.push(format!("{n} folders")),
    (Some(root), _) => parts.push(format!("`{root}`")),
    (None, _) => parts.push("a plain chat".to_string()),
  }
  parts.push(sb.lock.clone());
  if let Some(n) = &sb.network {
    parts.push(n.clone());
  }
  if let Some(s) = &m.status {
    parts.push(format!("{} via {}", s.model, s.provider));
    parts.push(mode_name(s.mode).to_string());
  }
  Some(parts.join("  ·  "))
}

/// The notes of the session's start, as one text.
fn session_notes(m: &Model) -> Option<String> {
  m.main.items().iter().find_map(|i| match &i.entry {
    Entry::Session { notes, .. } if !notes.is_empty() => {
      Some(notes.join("\n\n"))
    }
    _ => None,
  })
}

/// With file tools: the way to the instruction files.
fn instructions_button(app: &App) -> Option<Widget> {
  if app.model.status.as_ref().is_none_or(|s| s.memory.is_none()) {
    return None;
  }
  let mut b = ui::icon_button(
    Icon::NotebookPen,
    "Tell chook how you like to work",
    "instructions",
    Look::Flat,
    &app.theme,
  );
  ui::ease_hover(&mut b, app.hover("instructions"));
  Some(ui::row(0.0, 34.0, vec![b]))
}

/// The keys of the session, as the splash explains them.
pub const KEYS_HINT: &str = "Type below and press <kbd>Enter</kbd>. \
  <kbd>Shift+Enter</kbd> starts a new line, <kbd>Esc</kbd> stops a running \
  answer, <kbd>Ctrl+M</kbd> picks the model, <kbd>Shift+Tab</kbd> the \
  mode, <kbd>Ctrl+O</kbd> opens a saved conversation, <kbd>Ctrl+T</kbd> a \
  new tab, <kbd>Ctrl+B</kbd> the sidebar.";

fn keys_hint(theme: &Theme) -> Widget {
  ui::markdown(
    None,
    KEYS_HINT,
    small_md(theme, theme.colors.text_disabled, 12.5),
  )
}

/// The splash's full form (see [`splash`]).
fn splash_children(app: &App, width: f32) -> Vec<Widget> {
  let theme = &app.theme;
  let c = &theme.colors;
  let p = pal();
  let m = &app.model;
  let mut children = vec![mascot(app)];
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
      let secs = m.started_at.map_or(0, |t| (app.now_secs() - t).max(0));
      let clock = if secs >= 1 {
        format!("  ·  {secs} s")
      } else {
        String::new()
      };
      children.push(ui::markdown(
        None,
        &format!("Starting chook in `{dir}`…{clock}"),
        small_md(theme, c.text_secondary, 14.0),
      ));
      if secs >= SLOW_START_SECS {
        children.push(slow_start(app, secs, width));
      }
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
        children.push(ui::label(
          "What chook said last:",
          12.5,
          c.text_secondary,
        ));
        children.push(ui::markdown(
          Some("log".into()),
          &format!("{f}\n{text}\n{f}"),
          small_md(theme, c.text_secondary, 12.5),
        ));
      }
      // A cause the app can fix: the fix, right here.
      let problem = app.start_problem();
      if let Some(p) = &problem {
        children.extend(start_fix::start_fix(app, p, width));
      }
      let mut buttons = vec![
        ui::icon_button(
          Icon::RotateCcw,
          "Try again",
          "reopen",
          if problem.is_some() {
            Look::Normal
          } else {
            Look::Primary
          },
          theme,
        ),
        ui::icon_button(
          Icon::Folder,
          "Choose a folder",
          "choose",
          Look::Normal,
          theme,
        ),
        ui::icon_button(
          Icon::Settings,
          "Open Settings",
          "fix-settings",
          Look::Flat,
          theme,
        ),
      ];
      if let Some(f) = &m.log_file {
        buttons.push(ui::icon_button(
          Icon::FileText,
          "Open log",
          "log:open",
          Look::Flat,
          theme,
        ));
        children.push(buttons_row(buttons));
        let path = ui::fit(&f.to_string_lossy(), FontFace::Sans, 11.5, width);
        children.push(ui::label(&path, 11.5, c.text_disabled));
      } else {
        children.push(buttons_row(buttons));
      }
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
      if let Some(n) = session_notes(m) {
        children.push(ui::markdown(
          Some("notes".into()),
          &n,
          small_md(theme, c.text_secondary, 12.5),
        ));
      }
      if let Some(b) = instructions_button(app) {
        children.push(b);
      }
      children.push(keys_hint(theme));
    }
  }
  children
}

/// Seconds after which a start counts as slow.
pub const SLOW_START_SECS: i64 = 6;

fn buttons_row(buttons: Vec<Widget>) -> Widget {
  ui::row(8.0, 34.0, buttons)
}

/// A start that takes long: say so, and offer to wait on or give up.
/// There is no time limit; chook may just be slow on a busy computer.
fn slow_start(app: &App, secs: i64, width: f32) -> Widget {
  let theme = &app.theme;
  let text = if app.model.keep_waiting {
    format!(
      "Still starting after {secs} s. The app waits as long as it takes; \
       Cancel stops this chook."
    )
  } else {
    format!(
      "This usually takes a second or two. The computer seems busy \
       (chook has been starting for {secs} s); it keeps trying, there is \
       no time limit."
    )
  };
  let mut buttons = Vec::new();
  if !app.model.keep_waiting {
    buttons.push(ui::icon_button(
      Icon::Hourglass,
      "Keep waiting",
      "start:wait",
      Look::Normal,
      theme,
    ));
  }
  buttons.push(ui::icon_button(
    Icon::X,
    "Cancel",
    "start:cancel",
    Look::Flat,
    theme,
  ));
  settings::callout(
    app,
    Icon::Hourglass,
    "chook is starting…",
    &text,
    width,
    vec![buttons_row(buttons)],
  )
}

fn sandbox_card(m: &Model, theme: &Theme) -> Widget {
  let c = &theme.colors;
  let p = pal();
  let mut lines = Vec::new();
  if let Some(server) = &m.server {
    let sb = &server.sandbox;
    let row = |icon: Icon, k: &str, v: &str, color: Color| {
      let mut key = Rich::new()
        .icon(icon, c.text_disabled)
        .add(k, c.text_disabled)
        .label(13.0);
      if let Widget::Label { width, .. } = &mut key {
        *width = 92.0;
      }
      ui::row(0.0, 20.0, vec![key, ui::label(v, 13.0, color)])
    };
    if let Some(project) = &sb.project {
      lines.push(row(Icon::Layers, "project", project, c.text));
    }
    if sb.folders.len() > 1 {
      for (i, f) in sb.folders.iter().enumerate() {
        let access = if f.writable { "" } else { "  (read only)" };
        let text = format!("{}  {}{access}", f.name, f.path);
        let key = if i == 0 { "folders" } else { "" };
        lines.push(row(Icon::Folder, key, &text, c.text));
      }
    } else if let Some(root) = &sb.root {
      lines.push(row(Icon::Folder, "folder", root, c.text));
    } else {
      lines.push(row(
        Icon::Folder,
        "folder",
        "none: a plain chat",
        c.text_secondary,
      ));
    }
    lines.push(row(
      if sb.locked {
        Icon::Lock
      } else {
        Icon::LockOpen
      },
      "lock",
      &sb.lock,
      if sb.locked { p.green } else { p.coral },
    ));
    if let Some(n) = &sb.network {
      lines.push(row(Icon::Globe, "network", n, c.text_secondary));
    }
    let helpers = if sb.helpers {
      "available".to_string()
    } else {
      sb.helpers_note
        .clone()
        .unwrap_or_else(|| "not available".into())
    };
    lines.push(row(Icon::Bot, "helpers", &helpers, c.text_secondary));
    if let Some(s) = &m.status {
      let model = format!("{} via {}", s.model, s.provider);
      lines.push(row(Icon::Cpu, "model", &model, c.text));
      lines.push(row(
        mode_icon(s.mode),
        "mode",
        mode_name(s.mode),
        mode_color(s.mode),
      ));
    }
    if let Some(e) = &server.models_error {
      lines.push(row(Icon::TriangleAlert, "models", e, c.warning));
    }
  }
  card(
    BoxStyle::fill(c.surface)
      .with_radius(10.0)
      .with_border(c.border, 1.0),
    lines,
  )
}

/// The start screen's choice of the provider a new session starts with:
/// the providers of the settings as buttons (the chosen one marked, one
/// without a key greyed: it leads to Settings), in lines that fit
/// `width`. None while the settings are not read or offer only one.
fn start_providers(app: &App, width: f32) -> Option<Widget> {
  let theme = &app.theme;
  let c = &theme.colors;
  let report = app.config.report.as_ref()?;
  let offered = crate::app::offered_providers(report);
  if offered.len() < 2 || app.provider_missing().is_some() {
    return None;
  }
  let chosen = app.start_provider_name();
  let lead = Rich::new()
    .icon(Icon::Cpu, c.text_secondary)
    .add("Provider", c.text_secondary)
    .label(12.5);
  let lead_w = 84.0;
  let mut lines = Vec::new();
  let mut line = vec![sized_widget(lead, lead_w)];
  let mut used = lead_w;
  for p in offered {
    let usable = crate::app::provider_has_key(p);
    let text = if usable {
      p.name.clone()
    } else {
      ui::with_icon(Icon::Lock, &p.name)
    };
    let look = if chosen.as_deref() == Some(p.name.as_str()) {
      Look::Primary
    } else if usable {
      Look::Normal
    } else {
      Look::Flat
    };
    let action = format!("start-provider:{}", p.name);
    let mut b = ui::button(&text, &action, look, theme);
    ui::ease_hover(&mut b, app.hover(&action));
    let w = ui::button_width(&text) + 6.0;
    if used + w > width && line.len() > 1 {
      lines.push(centred_row(std::mem::take(&mut line)));
      line.push(sized_widget(ui::label("", 12.5, c.text), lead_w));
      used = lead_w;
    }
    used += w;
    line.push(b);
  }
  lines.push(centred_row(line));
  Some(ui::column(4.0, lines))
}

/// A line of buttons, each centred on it.
fn centred_row(children: Vec<Widget>) -> Widget {
  let mut row = ui::row(6.0, 32.0, children);
  if let Widget::Container { layout, .. } = &mut row {
    layout.align_items = Align::Center;
  }
  row
}

/// `w` in a box `width` wide.
fn sized_widget(w: Widget, width: f32) -> Widget {
  let mut row = centred_row(vec![w]);
  if let Widget::Container { width: cw, .. } = &mut row {
    *cw = Some(width);
  }
  ui::set_flex(&mut row, 0.0);
  row
}

/// The start screen: a folder to open, typed or picked from the recent
/// ones.
pub fn chooser(app: &App) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let width = (app.size.x - 80.0).clamp(280.0, 620.0);
  let Screen::Choose {
    recent,
    error,
    notice,
    here,
  } = &app.screen
  else {
    return Widget::container();
  };
  let mut settings = ui::icon_button(
    Icon::Settings,
    "Settings",
    "settings",
    Look::Normal,
    theme,
  );
  ui::ease_hover(&mut settings, app.hover("settings"));
  let mut top = ui::row(8.0, 56.0, vec![mascot(app), ui::spacer(), settings]);
  if let Widget::Container { layout, .. } = &mut top {
    layout.align_items = Align::End;
  }
  let mut children = vec![ui::spacer_fixed(28.0), top];
  children.push(ui::label_in(
    "Open a folder to work in",
    22.0,
    c.text,
    Some("bold"),
  ));
  children.push(ui::markdown(
    None,
    "chook works in the folders you open and cannot reach anything \
     outside them. Open one, a saved project, or a recent folder.",
    small_md(theme, c.text_secondary, 13.5),
  ));
  if let Some(why) = app.provider_missing() {
    children.push(settings::callout(
      app,
      Icon::TriangleAlert,
      "Set up a provider first",
      &format!(
        "chook needs an AI provider and its key to answer ({}).",
        why.trim_end_matches('.')
      ),
      width,
      vec![ui::row(
        8.0,
        34.0,
        vec![ui::icon_button(
          Icon::ArrowRight,
          "Set up a provider",
          "settings:providers",
          Look::Primary,
          theme,
        )],
      )],
    ));
  }
  // The main ways in: the system's folder dialog, a new project.
  let mut open = ui::button_sized(
    &ui::with_icon(Icon::FolderOpen, "Open folder…"),
    "open-folder",
    Look::Primary,
    theme,
    160.0,
    40.0,
  );
  if let Widget::Button { disabled, .. } = &mut open {
    *disabled = app.picking.is_some();
  }
  let mut project = ui::button_sized(
    &ui::with_icon(Icon::Layers, "New project…"),
    "project-browse",
    Look::Normal,
    theme,
    160.0,
    40.0,
  );
  ui::ease_hover(&mut project, app.hover("project-browse"));
  let mut keys = hint_line(
    &[("Ctrl+O", "open a folder"), ("Ctrl+,", "settings")],
    theme,
  )
  .label(12.0);
  ui::set_flex(&mut keys, 0.0);
  children.push(ui::spacer_fixed(2.0));
  children.push(ui::row(10.0, 42.0, vec![open, project, ui::spacer(), keys]));
  if let Some(choice) = start_providers(app, width) {
    children.push(choice);
  }
  if app.picking.is_some() {
    children.push(
      Rich::new()
        .spinner(c.text_secondary)
        .add(
          "The folder dialog is open (it may be behind this window).",
          c.text_secondary,
        )
        .label(12.5),
    );
  }
  if let Some(n) = notice {
    children.push(ui::markdown(
      None,
      &format!("{}  {n}", Icon::TriangleAlert),
      small_md(theme, c.warning, 13.0),
    ));
  }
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
    *placeholder = "or type a folder's path (Tab completes)".into();
    *max_lines = 1;
    *style = TextAreaStyle::from_theme(theme);
    style.padding = 8.0;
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
      ui::button_sized(
        &ui::with_icon(Icon::CornerDownLeft, "Open"),
        "open-path",
        Look::Normal,
        theme,
        90.0,
        35.0,
      ),
      ui::button_sized(
        &ui::with_icon(Icon::Plus, "Add to project"),
        "project-pick",
        Look::Flat,
        theme,
        150.0,
        35.0,
      ),
    ],
  ));
  if let Some(e) = error {
    children.push(ui::label(e, 13.0, c.error));
  }
  if !app.new_project.is_empty() {
    children.push(new_project_card(app, width));
  }
  if let Some(dir) = here {
    // A new tab: the folder of the tab it came from, again.
    let name = dir
      .file_name()
      .map(|n| n.to_string_lossy().into_owned())
      .unwrap_or_default();
    children.push(ui::spacer_fixed(4.0));
    children.push(ui::row(
      8.0,
      36.0,
      vec![
        ui::icon_button(
          Icon::FolderOpen,
          &format!("{name} again"),
          "here:open",
          Look::Normal,
          theme,
        ),
        ui::icon_button(
          Icon::History,
          &format!("Resume a conversation in {name}"),
          "here:resume",
          Look::Normal,
          theme,
        ),
      ],
    ));
  }
  if app.session_count() > 1 {
    children.push(
      hint_line(
        &[
          ("Ctrl+Tab", "back to the other tabs"),
          ("Ctrl+W", "close this one"),
        ],
        theme,
      )
      .label(12.0),
    );
  }
  if !app.projects.is_empty() {
    children.push(ui::spacer_fixed(8.0));
    children.push(
      Rich::new()
        .icon(Icon::Layers, c.text_secondary)
        .bold("Open a project", c.text_secondary)
        .label(13.0),
    );
    for (i, p) in app.projects.iter().enumerate() {
      let folders = ui::fit(&p.summary(), FontFace::Sans, 12.5, width - 200.0);
      let action = format!("project:{i}");
      let mut row = ui::clickable_row(
        width,
        34.0,
        vec![
          (12.0, ui::icon(Icon::Layers, 15.0, pal().lavender)),
          (38.0, ui::label_in(&p.name, 14.0, c.text, Some("bold"))),
          (180.0, ui::label(&folders, 12.5, c.text_disabled)),
        ],
        &action,
        false,
        theme,
      );
      ui::ease_hover_row(&mut row, app.hover(&action));
      children.push(row);
    }
  }
  if !recent.is_empty() {
    children.push(ui::spacer_fixed(8.0));
    children.push(
      Rich::new()
        .icon(Icon::History, c.text_secondary)
        .bold("Recent folders", c.text_secondary)
        .label(13.0),
    );
    for (i, dir) in recent.iter().enumerate() {
      let name = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
      let full =
        ui::fit(&dir.to_string_lossy(), FontFace::Sans, 12.5, width - 200.0);
      let action = format!("recent:{i}");
      let mut row = ui::clickable_row(
        width,
        34.0,
        vec![
          (12.0, ui::icon(Icon::Folder, 15.0, pal().khaki)),
          (38.0, ui::label_in(&name, 14.0, c.text, Some("bold"))),
          (180.0, ui::label(&full, 12.5, c.text_disabled)),
        ],
        &action,
        false,
        theme,
      );
      ui::ease_hover_row(&mut row, app.hover(&action));
      children.push(row);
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
    session_tabs(app)
      .into_iter()
      .chain([
        scrolling(centered(children, width), "start-page"),
        // The version, dim, at the foot of the window.
        about::footer(app),
      ])
      .collect(),
  );
  size_root(&mut root, app.size);
  root
}

/// `w` in a column that scrolls when it is taller than the window.
fn scrolling(mut w: Widget, id: &str) -> Widget {
  ui::set_flex(&mut w, 0.0);
  let mut col = ui::container(
    Layout {
      direction: Direction::Column,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    vec![w, ui::spacer_fixed(24.0)],
  );
  ui::set_flex(&mut col, 1.0);
  if let Widget::Container {
    scrollable, id: i, ..
  } = &mut col
  {
    *scrollable = true;
    *i = Some(id.to_string());
  }
  col
}

/// The start screen's card of a new project: its folders so far (each
/// read-write or read-only, and a button to take it out), a field for
/// its name, and the buttons that make it or open the folders once.
fn new_project_card(app: &App, width: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let inner = width - 28.0;
  let mut lines = vec![
    Rich::new()
      .icon(Icon::Layers, pal().lavender)
      .bold("A new project", c.text)
      .add(
        "  ·  add folders with Add folder…, or type a path above",
        c.text_secondary,
      )
      .label(13.5),
  ];
  for (i, (dir, read_only)) in app.new_project.iter().enumerate() {
    let name = dir
      .file_name()
      .map(|n| n.to_string_lossy().into_owned())
      .unwrap_or_default();
    let path =
      ui::fit(&dir.to_string_lossy(), FontFace::Sans, 12.0, inner * 0.45);
    let (look, text) = if *read_only {
      (Look::Selected, "Read only")
    } else {
      (Look::Normal, "Read & write")
    };
    lines.push(ui::row(
      8.0,
      32.0,
      vec![
        ui::icon(Icon::Folder, 15.0, pal().khaki),
        ui::label_in(&name, 14.0, c.text, Some("bold")),
        ui::label(&path, 12.0, c.text_disabled),
        ui::spacer(),
        ui::icon_button(
          Icon::Lock,
          text,
          &format!("project-ro:{i}"),
          look,
          theme,
        ),
        ui::icon_button(
          Icon::X,
          "",
          &format!("project-unpick:{i}"),
          Look::Flat,
          theme,
        ),
      ],
    ));
  }
  let mut name = Widget::text_area(PROJECT_NAME_ID);
  if let Widget::TextArea {
    placeholder,
    max_lines,
    style,
    flex,
    value,
    ..
  } = &mut name
  {
    *placeholder = "A name for the project, e.g. shop".into();
    *max_lines = 1;
    *style = TextAreaStyle::from_theme(theme);
    style.padding = 8.0;
    *flex = 1.0;
    *value = app.project_name.clone();
  }
  lines.push(ui::container(
    Layout {
      direction: Direction::Row,
      spacing: 8.0,
      align_items: Align::End,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    vec![
      name,
      ui::icon_button(
        Icon::Plus,
        "Add folder…",
        "project-browse",
        Look::Normal,
        theme,
      ),
      ui::icon_button(
        Icon::FolderOpen,
        "Open without saving",
        "project-open",
        Look::Normal,
        theme,
      ),
      ui::icon_button(
        Icon::Check,
        "Create",
        "project-create",
        Look::Primary,
        theme,
      ),
    ],
  ));
  card(
    BoxStyle::fill(c.surface)
      .with_radius(10.0)
      .with_border(c.border, 1.0),
    lines,
  )
}

// The overlay.

/// Lines of a diff the approval card shows before "Show all".
const FOLDED_LINES: usize = 14;
/// Lines of a diff the approval card shows at most, unfolded.
const UNFOLDED_LINES: usize = 600;

/// Text size of the approval card's buttons.
const ANSWER_TEXT: f32 = 13.0;
/// Height of the approval card's buttons.
const ANSWER_H: f32 = 28.0;

/// A compact button of the approval card: an icon, a label and its key
/// as a keycap, with an eased hover.
fn answer_button(
  app: &App,
  icon: Icon,
  text: &str,
  key: &str,
  action: &str,
  look: Look,
) -> Widget {
  let mut markup = format!("<size={ANSWER_TEXT}>{icon}  {}", ui::plain(text));
  if !key.is_empty() {
    markup.push_str("  ");
    markup.push_str(&gloomy_core::kbd::markup(key));
  }
  markup.push_str("</size>");
  let font = (look == Look::Primary).then(|| "bold".to_string());
  let style = gloomy_core::rich_text::TextStyle {
    font_family: font,
    ..Default::default()
  };
  let w = gloomy_core::rich_text::RichText::parse(&markup, style).width(16.0);
  let mut b = ui::button_sized(
    &markup,
    action,
    look,
    &app.theme,
    (w + 22.0).ceil(),
    ANSWER_H,
  );
  ui::ease_hover(&mut b, app.hover(action));
  b
}

/// A row of the approval card's buttons.
fn answer_row(buttons: Vec<Widget>) -> Widget {
  ui::row(6.0, ANSWER_H + 2.0, buttons)
}

/// The card of the approval on show, in the transcript of its tab
/// (entry `id` of `tab`): what is asked, the change (folded when long),
/// and the answers as buttons with their keys. `p` asks to confirm the
/// rule and `d` for a reason, both right in the card. It slides in when
/// it arrives and its border breathes while it waits.
pub fn approval_card(app: &App, tab: &Tab, id: u64, asked: &Asked) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let p = pal();
  let req = &asked.req;
  let helper = asked.helper.as_deref();
  let stage = &app.model.approval_stage;
  let focused = app.approval_focused();
  let mut children = Vec::new();
  // The title and the summary cut to the card; whole on hover, and
  // below them on a click.
  let room = card_room(app.list_width());
  let open = app.model.shown().title_open(id);
  let fit = if changed_file(&req.title).is_some() {
    Fit::Middle(3)
  } else {
    Fit::End(3)
  };
  let mut head = Line::new()
    .icon(Icon::ShieldAlert, c.warning)
    .bold(&elide::first_line(&req.title), c.text, fit)
    .bold(&format!("  {}", req.verb), p.khaki, Fit::Keep);
  if let Some(name) = helper {
    head = head
      .add("   ", c.text, Fit::Drop(1))
      .icon(Icon::Bot, p.lavender)
      .add("helper ", c.text_secondary, Fit::Drop(1))
      .bold(name, p.lavender, Fit::End(2))
      .add(" asks", c.text_secondary, Fit::Drop(1));
  }
  children.push(titles::label_row(id, &head, 15.0, room, open, theme));
  if !req.summary.is_empty() {
    let summary = Line::new().add(
      &elide::first_line(&req.summary),
      c.text_secondary,
      Fit::End(1),
    );
    children.push(titles::label_row(id, &summary, 13.0, room, open, theme));
  }
  if open {
    let mut whole = titles::plain_markdown(&req.title);
    if !req.summary.is_empty() {
      whole.push_str("\n\n");
      whole.push_str(&titles::plain_markdown(&req.summary));
    }
    children.push(ui::markdown(
      Some(format!("e{id}-title")),
      &whole,
      small_md(theme, c.text_secondary, 12.5),
    ));
  }
  if req.unconfined {
    // Why there is no Session and no Always.
    children.push(
      Rich::new()
        .icon(Icon::LockOpen, p.coral)
        .bold("No sandbox for this command.", p.coral)
        .add(
          " It runs with your rights, so chook asks before every command; \
           it can only be allowed this once.",
          c.text_secondary,
        )
        .label(12.5),
    );
  }
  let lines: Vec<&str> = req.diff.trim_end_matches('\n').split('\n').collect();
  if !req.diff.is_empty() {
    let unfolded = app.unfolded.contains(&(tab.clone(), id));
    let shown = if unfolded {
      UNFOLDED_LINES
    } else {
      FOLDED_LINES
    };
    let text = lines[..lines.len().min(shown)].join("\n");
    let source = if req.class == "memory" {
      // The notes of a merge: a list, not a diff.
      text
    } else {
      let f = fence(&text);
      format!("{f}diff\n{text}\n{f}")
    };
    let mut style = ui::markdown_style(theme);
    style.font_size = 13.0;
    children.push(ui::markdown(Some(format!("e{id}-diff")), &source, style));
    if lines.len() > FOLDED_LINES {
      let (icon, what) = if unfolded {
        (Icon::ChevronUp, "Show less".to_string())
      } else {
        (Icon::ChevronDown, format!("Show all {} lines", lines.len()))
      };
      let label = Rich::new()
        .icon(icon, p.lavender)
        .add(&what, c.text_secondary)
        .label(12.5);
      let w = match &label {
        Widget::Label { width, .. } => *width,
        _ => 120.0,
      };
      let mut toggle = ui::clickable_row(
        w + 18.0,
        24.0,
        vec![(8.0, label)],
        "diff:toggle",
        false,
        theme,
      );
      ui::ease_hover_row(&mut toggle, app.hover("diff:toggle"));
      children.push(toggle);
    }
  }
  match stage {
    ApprovalStage::Choose if !req.choices.is_empty() => {
      // Several ways to say yes: one button each, keys 1 to 9.
      let mut buttons: Vec<Widget> = Vec::new();
      for (i, choice) in req.choices.iter().enumerate() {
        let key = if i < 9 {
          (i + 1).to_string()
        } else {
          String::new()
        };
        let look = if i == 0 { Look::Primary } else { Look::Normal };
        buttons.push(answer_button(
          app,
          Icon::Check,
          &choice.label,
          &key,
          &format!("choice:{i}"),
          look,
        ));
      }
      if req.answers.contains(&Decision::No) {
        buttons.push(answer_button(
          app,
          Icon::X,
          "No",
          "N",
          "approve:n",
          Look::Normal,
        ));
      }
      if req.answers.contains(&Decision::Decline) {
        buttons.push(answer_button(
          app,
          Icon::Ban,
          "Deny",
          "D",
          "approve:d",
          Look::Danger,
        ));
      }
      children.push(answer_row(buttons));
    }
    ApprovalStage::Choose => {
      if req.answers.contains(&Decision::Session) {
        let what = if helper.is_some() {
          format!("allows every {} for this helper's session", req.target)
        } else {
          format!("allows every {} this session", req.target)
        };
        let mut r = Rich::new()
          .kbd("S", p.khaki)
          .add(" ", c.text)
          .add(&what, c.text_secondary);
        if helper.is_none()
          && let Some(rule) = &req.session_rule
        {
          r = r.add(&format!("  ({rule})"), c.text_disabled);
        }
        children.push(r.label(12.5));
      }
      let mut buttons = Vec::new();
      // For a helper, p is its session too: no rule in the config.
      let (session, session_key) = if helper.is_some() {
        ("Its session", "S")
      } else {
        ("Session", "S")
      };
      for (d, icon, text, key, look) in [
        (Decision::Yes, Icon::Check, "Yes", "Y", Look::Primary),
        (
          Decision::Session,
          Icon::CheckCheck,
          session,
          session_key,
          Look::Normal,
        ),
        (
          Decision::Permanent,
          Icon::Infinity,
          "Always",
          "P",
          Look::Normal,
        ),
        (Decision::No, Icon::X, "No", "N", Look::Normal),
        (Decision::Decline, Icon::Ban, "Deny", "D", Look::Danger),
      ] {
        if req.answers.contains(&d)
          && !(helper.is_some() && d == Decision::Permanent)
        {
          let action = format!("approve:{}", d.letter());
          buttons.push(answer_button(app, icon, text, key, &action, look));
        }
      }
      children.push(answer_row(buttons));
    }
    ApprovalStage::ConfirmPermanent => {
      let rule = req.permanent_rule.clone().unwrap_or_default();
      let file = req.permanent_file.clone().unwrap_or_default();
      let f = fence(&rule);
      children.push(ui::markdown(
        Some(format!("e{id}-permanent")),
        &format!(
          "{} This rule goes into `{file}` and applies from now on:\n\n\
           {f}toml\n{rule}\n{f}",
          Icon::Infinity
        ),
        small_md(theme, c.text, 13.5),
      ));
      children.push(answer_row(vec![
        answer_button(
          app,
          Icon::Infinity,
          "Add the rule",
          "Enter",
          "approve:confirm",
          Look::Primary,
        ),
        answer_button(
          app,
          Icon::Undo2,
          "Back",
          "Esc",
          "approve:back",
          Look::Normal,
        ),
      ]));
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
      children.push(answer_row(vec![
        answer_button(
          app,
          Icon::Ban,
          "Deny",
          "Enter",
          "approve:confirm",
          Look::Danger,
        ),
        answer_button(
          app,
          Icon::Undo2,
          "Back",
          "Esc",
          "approve:back",
          Look::Normal,
        ),
      ]));
    }
  }
  let mut foot = if focused {
    Rich::new()
      .icon(Icon::Keyboard, c.text_disabled)
      .add("keys answer  ·  ", c.text_disabled)
      .kbd("Esc", c.text_secondary)
      .add(" stops the turn", c.text_disabled)
  } else {
    Rich::new()
      .icon(Icon::Keyboard, p.lavender)
      .add("Click here to answer with the keys", c.text_secondary)
  };
  let waiting = app.model.approvals.len().saturating_sub(1);
  if waiting > 0 {
    foot = foot.add(&format!("  ·  {waiting} more waiting"), c.text_disabled);
  }
  let foot = foot.label(12.0);
  if focused {
    children.push(foot);
  } else {
    let w = match &foot {
      Widget::Label { width, .. } => *width,
      _ => 200.0,
    };
    let mut row = ui::clickable_row(
      w + 16.0,
      22.0,
      vec![(8.0, foot)],
      "approval:focus",
      false,
      theme,
    );
    ui::ease_hover_row(&mut row, app.hover("approval:focus"));
    children.push(row);
  }
  // It arrives with a slide, then its border breathes while it waits.
  let key = format!("card:{}:{}", req.id, helper.unwrap_or(""));
  let shown = app.tween_from(&key, 0.0, 1.0, motion::ARRIVE);
  let breath = pulse(app, 1.8);
  let border = mix(mix(c.border, c.warning, 0.45), c.warning, breath * 0.55);
  let style = BoxStyle::fill(mix(c.surface, c.background, 0.25))
    .with_radius(12.0)
    .with_border(border, 1.5);
  let mut w = card(style, children);
  if let Widget::Container { children, .. } = &mut w
    && let Some(inner) = children.first_mut()
  {
    ui::set_id(inner, "approval-card");
  }
  app.effect(
    "approval-card",
    Effect::fade(shown).shifted(0.0, (1.0 - shown) * 16.0),
  );
  w
}

/// The last row of the transcript while the tab on show is at work: the
/// chick pecking, a shimmering verb and the seconds so far.
/// Height of the line above the message field that shows chook at work.
pub const WORKING_SLOT_HEIGHT: f32 = 22.0;

/// The line above the message field: the pecking chick and its verb
/// while chook works, else empty. Its height never changes, so nothing
/// above it moves when a turn starts or ends.
pub fn working_slot(app: &App) -> Widget {
  let mut slot = if app.verb_shown() {
    working_row(app)
  } else {
    ui::spacer_fixed(1.0)
  };
  ui::set_height(&mut slot, WORKING_SLOT_HEIGHT);
  ui::set_id(&mut slot, WORKING_SLOT_ID);
  slot
}

pub fn working_row(app: &App) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let p = pal();
  let t = motion::time(app.step());
  let secs = app.turn_secs();
  let verb = format!("{}…", motion::verb(secs));
  let size = 14.0;
  // Each part in a slot of its own, as wide as its widest form: the
  // chick's poses, the verbs and the seconds differ in width, and
  // nothing after them may move when they change.
  let slot = |mut w: Widget, width: f32| {
    if let Widget::Label { width: lw, .. } = &mut w {
      *lw = width;
    }
    w
  };
  let chick_w = motion::CHICK
    .iter()
    .map(|f| Rich::new().bold(f, p.khaki).width(size))
    .fold(0.0, f32::max)
    .ceil()
    + 2.0;
  let verb_w = motion::VERBS
    .iter()
    .map(|v| Rich::new().add(&format!("{v}…"), c.text).width(size))
    .fold(0.0, f32::max)
    .ceil()
    + 2.0;
  let chick = Rich::new().bold(motion::chick(t), p.khaki).label(size);
  let shimmer = motion::shimmer(
    &verb,
    motion::band(t, verb.chars().count()),
    mix(c.text_secondary, c.background, 0.2),
    p.khaki,
  )
  .label(size);
  let mut parts = vec![slot(chick, chick_w), slot(shimmer, verb_w)];
  let clock = if secs >= 1.0 {
    format!("·  {:.0} s", secs.floor())
  } else {
    String::new()
  };
  let clock_w = Rich::new()
    .add("·  0000 s", c.text_disabled)
    .width(size)
    .ceil()
    + 2.0;
  parts.push(slot(
    Rich::new().add(&clock, c.text_disabled).label(size),
    clock_w,
  ));
  // Grain for the chick: dots that brighten and fade one after another.
  let mut grain = Rich::new();
  for n in 0..3 {
    let k = motion::grain(t, n);
    let color = mix(mix(p.sand, c.background, 0.75), p.sand, k);
    grain = grain.add(if n == 0 { "•" } else { " •" }, color);
  }
  parts.push(grain.label(size));
  let mut row = ui::row(12.0, WORKING_SLOT_HEIGHT, parts);
  ui::set_flex(&mut row, 0.0);
  indented(row)
}

/// The body, width and side of the open popover, if one is open.
pub fn popover(app: &App) -> Option<(Widget, f32, Placement)> {
  let size = app.size;
  match &app.model.dialog {
    Some(Dialog::Models(_)) => {
      let w = (size.x - 32.0).clamp(300.0, 600.0);
      Some((models_popover(app, w - 20.0), w, Placement::Below))
    }
    Some(Dialog::Effort) => {
      let n = app.model.effort_levels().len().max(1) as f32;
      let w = (n * 84.0 + 20.0).max(300.0);
      Some((effort_popover(app, w - 20.0), w, Placement::Above))
    }
    Some(Dialog::Mode { .. }) => {
      Some((mode_popover(app, 380.0), 400.0, Placement::Above))
    }
    Some(Dialog::Sessions { .. }) => {
      let w = (size.x - 32.0).clamp(300.0, 520.0);
      Some((sessions_popover(app, w - 20.0), w, Placement::Below))
    }
    Some(Dialog::Context(_)) => {
      Some((context_popover(app, 400.0), 420.0, Placement::Above))
    }
    Some(Dialog::Folders) => {
      let w = (size.x - 32.0).clamp(320.0, 560.0);
      Some((folders_popover(app, w - 20.0), w, Placement::Below))
    }
    Some(Dialog::Sandbox(_)) => {
      let w = (size.x - 32.0).clamp(320.0, 500.0);
      Some((sandbox::sandbox_popover(app, w - 20.0), w, Placement::Above))
    }
    _ => None,
  }
}

/// What fills the context window, part by part, with "Compact now".
pub fn context_popover(app: &App, inner: f32) -> Widget {
  use crate::model::short;
  let theme = &app.theme;
  let c = &theme.colors;
  let p = pal();
  let Some(Dialog::Context(view)) = &app.model.dialog else {
    return Widget::container();
  };
  let mut children = vec![popover_title(
    Icon::Layers,
    "Context",
    &[("Enter", "compact"), ("Esc", "")],
    theme,
  )];
  let Some(r) = &view.report else {
    children.push(match &view.error {
      Some(e) => Rich::new()
        .icon(Icon::Info, c.warning)
        .add(&format!("Could not count: {e}"), c.text_secondary)
        .label(13.0),
      None => Rich::new()
        .spinner(c.info)
        .add("counting…", c.text_secondary)
        .label(13.0),
    });
    return ui::column(8.0, children);
  };
  let head = match r.window {
    Some(w) => {
      let share = r.used as f64 / w.max(1) as f64;
      Rich::new()
        .bold(&r.model, c.text)
        .add("  ·  ", c.text_disabled)
        .add(
          &format!("{} of {} tokens", short(r.used), short(w)),
          context_color(share, theme),
        )
        .add(&format!(" ({:.0} %)", share * 100.0), c.text_secondary)
    }
    None => Rich::new()
      .bold(&r.model, c.text)
      .add("  ·  ", c.text_disabled)
      .add(&format!("{} tokens", short(r.used)), c.text_secondary)
      .add("  ·  window unknown", c.text_disabled),
  };
  let head = if r.reported {
    head
  } else {
    head.add("  ·  estimated", c.text_disabled)
  };
  // Asked during a turn: the numbers of its last request.
  let head = if r.during_turn {
    head.add("  ·  as of the turn's last step", c.text_disabled)
  } else {
    head
  };
  children.push(head.label(13.0));
  // One row per part: its name, its tokens, a bar of its share.
  let total: u64 = r.parts.iter().map(|p| p.tokens).sum::<u64>().max(1);
  let bar_room = inner - 190.0;
  let mut rows = Vec::new();
  for part in r.parts.iter().filter(|p| p.tokens > 0) {
    let share = part.tokens as f32 / total as f32;
    let width = (bar_room * share).max(3.0);
    let mut bar = ui::container(
      Layout::default(),
      0.0,
      BoxStyle::fill(with_alpha(p.lavender, 0.7)).with_radius(3.0),
      Vec::new(),
    );
    set_bounds(&mut bar, 0.0, 0.0, width, 8.0);
    let mut bar_box = ui::container(
      Layout {
        direction: Direction::None,
        ..Layout::default()
      },
      0.0,
      BoxStyle::default(),
      vec![bar],
    );
    ui::set_height(&mut bar_box, 8.0);
    rows.push(ui::row(
      8.0,
      18.0,
      vec![
        sized(ui::label(&part.name, 12.5, c.text_secondary), 110.0),
        sized(ui::label(&short(part.tokens), 12.5, c.text), 56.0),
        bar_box,
      ],
    ));
  }
  children.push(ui::column(2.0, rows));
  let mut facts = Vec::new();
  if r.compactions > 0 {
    facts.push(format!(
      "compacted {} time{} · {} earlier messages in the archive ({} \
       passages, search by {})",
      r.compactions,
      if r.compactions == 1 { "" } else { "s" },
      r.archived_messages,
      r.archived_passages,
      if r.meaning {
        "words and meaning"
      } else {
        "words"
      }
    ));
  }
  facts.push(if r.auto_compact {
    format!(
      "compacts by itself at {:.0} % of the window",
      r.threshold * 100.0
    )
  } else {
    "automatic compaction is off".to_string()
  });
  facts.push(format!(
    "recall of earlier passages {}",
    if r.auto_recall { "on" } else { "off" }
  ));
  if let Some(m) = &r.compact_model {
    facts.push(format!("summaries by {m}"));
  }
  children.push(ui::markdown(
    Some("context-facts".into()),
    &facts.join("  \n"),
    small_md(theme, c.text_disabled, 12.0),
  ));
  let button = if view.compacting
    && app
      .model
      .waits_for_turn(chook_protocol::method::SESSION_COMPACT)
  {
    ui::button(
      "Compacts after this turn",
      "compact:busy",
      Look::Normal,
      theme,
    )
  } else if view.compacting {
    ui::button("Compacting…", "compact:busy", Look::Normal, theme)
  } else {
    ui::button("Compact now", "compact:now", Look::Primary, theme)
  };
  let mut row = vec![button];
  match &view.result {
    Some(Ok(line)) => row.push(
      Rich::new()
        .icon(Icon::Check, c.success)
        .add(line, c.text_secondary)
        .label(12.0),
    ),
    Some(Err(e)) => row.push(
      Rich::new()
        .icon(Icon::Info, c.warning)
        .add(&first_sentence(e), c.text_secondary)
        .label(12.0),
    ),
    None => {}
  }
  children.push(ui::row(10.0, 32.0, row));
  ui::column(8.0, children)
}

/// The text up to its first colon or full stop: errors can be long.
fn first_sentence(text: &str) -> String {
  match text.find([':', '.']) {
    Some(i) => text[..i].to_string(),
    None => text.to_string(),
  }
}

/// `w` with a fixed width.
fn sized(mut w: Widget, width: f32) -> Widget {
  ui::set_flex(&mut w, 0.0);
  if let Widget::Label { width: lw, .. } = &mut w {
    *lw = width;
  }
  w
}

/// A popover's title: an icon and a name, with its keys on the right.
fn popover_title(
  icon: Icon,
  title: &str,
  keys: &[(&str, &str)],
  theme: &Theme,
) -> Widget {
  let c = &theme.colors;
  let mut hint = hint_line(keys, theme).label(11.5);
  ui::set_flex(&mut hint, 0.0);
  ui::row(
    6.0,
    26.0,
    vec![
      ui::icon(icon, 16.0, pal().khaki),
      ui::label_in(title, 15.0, c.text, Some("bold")),
      ui::spacer(),
      hint,
    ],
  )
}

/// A segmented meter of effort `levels` with `at` lit, `width` wide:
/// each level a button (`effort-set:…` or `effort:…`, by `prefix`). The
/// lit part slides to a new level.
fn effort_meter(
  app: &App,
  levels: &[chook_protocol::Effort],
  at: Option<chook_protocol::Effort>,
  prefix: &str,
  width: f32,
) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let n = levels.len().max(1);
  let index = at.and_then(|e| levels.iter().position(|l| *l == e));
  let target = index.map_or(-1.0, |i| i as f32);
  let fill = app.tween(&format!("meter:{prefix}"), target, 0.22);
  let gap = 4.0;
  let seg = ((width - gap * (n as f32 - 1.0)) / n as f32).floor();
  let mut children = Vec::new();
  for (i, l) in levels.iter().enumerate() {
    let x = i as f32 * (seg + gap);
    // Lit up to the (moving) level; the one under the pointer glows.
    let lit = (fill - i as f32 + 1.0).clamp(0.0, 1.0);
    let action = format!("{prefix}:{}", effort_name(*l));
    let hover = app.hover(&action);
    let color = effort_color(*l);
    let bg = mix(mix(c.hover, color, 0.18 + 0.12 * hover), color, lit * 0.75);
    let mut b = ui::button_sized("", &action, Look::Flat, theme, seg, 30.0);
    if let Widget::Button { style, .. } = &mut b {
      let radius = 6.0;
      style.idle = BoxStyle::fill(bg).with_radius(radius);
      style.hover = style.idle.clone();
      style.active = BoxStyle::fill(mix(bg, c.text, 0.2)).with_radius(radius);
    }
    set_bounds(&mut b, x, 0.0, seg, 30.0);
    children.push(b);
    let text_color = if lit > 0.5 {
      c.background
    } else {
      c.text_secondary
    };
    let face = if index == Some(i) { Some("bold") } else { None };
    let mut name = ui::label_in(effort_name(*l), 13.0, text_color, face);
    if let Widget::Label {
      x: lx,
      y,
      width: lw,
      ..
    } = &mut name
    {
      *lx = x + ((seg - *lw) * 0.5).round();
      *y = 7.0;
    }
    children.push(name);
  }
  let mut row = ui::container(
    Layout {
      direction: Direction::None,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    children,
  );
  if let Widget::Container {
    width: w, height, ..
  } = &mut row
  {
    *w = Some(width);
    *height = Some(30.0);
  }
  row
}

/// The model picker: models with tier, levels and price, and the effort
/// of the highlighted one. A click on a model takes it.
pub fn models_popover(app: &App, inner: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let m = &app.model;
  let Some(Dialog::Models(picker)) = &m.dialog else {
    return Widget::container();
  };
  let any_context = (0..m.picker_len())
    .filter_map(|i| m.picker_entry(i))
    .any(|(_, i)| i.context.is_some());
  let legend = if any_context {
    format!(
      "{} sees images · $ per M tokens in / out · context window",
      Icon::Eye
    )
  } else {
    format!("{} sees images · $ per M tokens in / out", Icon::Eye)
  };
  let mut children = vec![popover_title(
    Icon::Cpu,
    "Model",
    &[
      ("↑↓", "model"),
      ("←→", "effort"),
      ("Enter", ""),
      ("", legend.as_str()),
    ],
    theme,
  )];
  if picker.loading && m.models.is_empty() {
    children.push(
      Rich::new()
        .spinner(c.info)
        .add("asking the provider…", c.text_secondary)
        .label(13.0),
    );
  }
  let mut search = Widget::text_area(MODELS_SEARCH_ID);
  if let Widget::TextArea {
    placeholder,
    max_lines,
    style,
    value,
    ..
  } = &mut search
  {
    *placeholder = "Type to find a model: name, family, tier".into();
    *max_lines = 1;
    *style = TextAreaStyle::from_theme(theme);
    style.padding = 7.0;
    *value = picker.query.clone();
  }
  children.push(search);
  let rows = m.picker_rows();
  let mut lines = Vec::new();
  for r in &rows {
    match r {
      PickRow::Family(f) => lines.push(model_family_heading(f, theme)),
      PickRow::Provider(g) => lines.push(provider_heading(app, *g)),
      PickRow::Note(g) => lines.push(provider_note(app, *g, inner)),
      PickRow::Model(i) => {
        let Some((_, info)) = m.picker_entry(*i) else {
          continue;
        };
        lines.push(model_row(
          app,
          info,
          *i,
          *i == picker.selected,
          any_context,
          inner,
        ));
      }
    }
  }
  if rows.is_empty() && m.picker_len() > 0 {
    lines.push(
      Rich::new()
        .icon(Icon::Search, c.text_disabled)
        .add(
          &format!("No model matches “{}”.", picker.query),
          c.text_secondary,
        )
        .label(13.0),
    );
  }
  // The list takes the height the window has (the rest of the card is
  // about 190 high), and scrolls.
  let content = model_list_height(&rows);
  let room = (app.size.y - 90.0 - MODEL_CARD_REST).max(3.0 * MODEL_ROW_STEP);
  let mut list = ui::column(MODEL_LIST_GAP, lines);
  if let Widget::Container {
    height,
    scrollable,
    id,
    ..
  } = &mut list
  {
    *height = Some(content.min(room).max(MODEL_ROW_STEP));
    *scrollable = true;
    *id = Some(MODEL_LIST_ID.into());
  }
  children.push(list);
  let shown = m.picker_order().len();
  let hidden = m.picker_hidden();
  let mut foot = Rich::new();
  if content > room {
    let off = app
      .interaction
      .scroll_offsets
      .get(MODEL_LIST_ID)
      .map_or(0.0, |o| o.y);
    let below = model_rows_below(&rows, off + room);
    if below > 0 {
      foot = foot
        .icon(Icon::ChevronDown, c.text_disabled)
        .add(&format!("{below} more below · ",), c.text_secondary);
    }
    foot = foot.add(
      &format!("{shown} models · scroll, or type to narrow them"),
      c.text_disabled,
    );
  }
  if hidden > 0 {
    if !foot.is_empty() {
      foot = foot.add("  ·  ", c.text_disabled);
    }
    foot = foot.add(
      &format!(
        "{hidden} model{} for embeddings not shown",
        if hidden == 1 { "" } else { "s" }
      ),
      c.text_disabled,
    );
  }
  if !foot.is_empty() {
    children.push(foot.label(12.0));
  }
  if let Some((_, info)) = m.picker_entry(picker.selected)
    && !info.levels.is_empty()
  {
    children.push(
      Rich::new()
        .icon(Icon::Gauge, c.text_disabled)
        .add("effort for ", c.text_secondary)
        .bold(&info.id, c.text)
        .label(12.5),
    );
    children.push(effort_meter(
      app,
      &info.levels,
      picker.effort,
      "effort",
      inner,
    ));
  }
  ui::column(6.0, children)
}

/// The id of the model picker's search field.
pub const MODELS_SEARCH_ID: &str = "model-search";
/// The id of the model picker's scrolling list.
pub const MODEL_LIST_ID: &str = "model-list";
/// A model's line and the gap after it; a family's heading.
pub const MODEL_ROW: f32 = 30.0;
pub const MODEL_LIST_GAP: f32 = 2.0;
pub const MODEL_ROW_STEP: f32 = MODEL_ROW + MODEL_LIST_GAP;
pub const MODEL_HEADING: f32 = 22.0;
/// A provider's heading.
pub const MODEL_PROVIDER: f32 = 30.0;
/// The model card without its list: title, search, effort, notes.
const MODEL_CARD_REST: f32 = 200.0;

/// The height of a line of the picker's list, without the gap after it.
fn pick_row_height(r: &PickRow) -> f32 {
  match r {
    PickRow::Family(_) => MODEL_HEADING,
    PickRow::Provider(_) => MODEL_PROVIDER,
    PickRow::Note(_) | PickRow::Model(_) => MODEL_ROW,
  }
}

/// The height of the picker's list with all of `rows`.
pub fn model_list_height(rows: &[PickRow]) -> f32 {
  rows
    .iter()
    .map(|r| pick_row_height(r) + MODEL_LIST_GAP)
    .sum::<f32>()
    - MODEL_LIST_GAP
}

/// Where the line of model `i` starts and ends in the picker's list.
pub fn model_row_span(rows: &[PickRow], i: usize) -> Option<(f32, f32)> {
  let mut y = 0.0;
  for r in rows {
    if *r == PickRow::Model(i) {
      return Some((y, y + MODEL_ROW));
    }
    y += pick_row_height(r) + MODEL_LIST_GAP;
  }
  None
}

/// How many models start below `bottom` in the list.
fn model_rows_below(rows: &[PickRow], bottom: f32) -> usize {
  let mut y = 0.0;
  let mut n = 0;
  for r in rows {
    if matches!(r, PickRow::Model(_)) && y + MODEL_ROW > bottom + 1.0 {
      n += 1;
    }
    y += pick_row_height(r) + MODEL_LIST_GAP;
  }
  n
}

/// A provider's heading in the model picker: its name, where its key
/// comes from, and for another provider than the session's what picking
/// one of its models does.
fn provider_heading(app: &App, g: Option<usize>) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let m = &app.model;
  let mut text = Rich::new().icon(Icon::Cpu, c.text_secondary);
  match g.and_then(|g| m.providers.get(g)) {
    None => {
      let name = m.current_provider().unwrap_or("");
      text = text
        .bold(name, c.text)
        .add("  ·  this session's provider", c.text_disabled);
    }
    Some(group) => {
      let color = if group.state == GroupState::NoKey {
        c.text_disabled
      } else {
        c.text
      };
      text = text.bold(&group.name, color).add(
        &format!("  ·  {}", group.key),
        if group.state == GroupState::NoKey {
          c.text_disabled
        } else {
          c.success
        },
      );
      if !group.models.is_empty() {
        text = text.add("  ·  pick a model to switch", c.text_disabled);
      }
    }
  }
  let mut row = ui::row(0.0, MODEL_PROVIDER, vec![text.label(12.5)]);
  if let Widget::Container { layout, .. } = &mut row {
    layout.align_items = Align::End;
  }
  row
}

/// Instead of another provider's models: they are on their way, could
/// not be read (a click asks again), the provider lists none, or it has
/// no key ("Add a key" opens Settings at its login).
fn provider_note(app: &App, g: usize, inner: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let Some(group) = app.model.providers.get(g) else {
    return Widget::container();
  };
  match &group.state {
    GroupState::Loading => ui::row(
      0.0,
      MODEL_ROW,
      vec![
        Rich::new()
          .add("    ", c.text)
          .spinner(c.info)
          .add(
            &format!("asking {} for its models…", group.name),
            c.text_disabled,
          )
          .label(12.5),
      ],
    ),
    GroupState::Failed(why) => {
      let action = format!("provider-retry:{}", group.name);
      let text = ui::fit(
        &format!("its models could not be read: {why} · click to ask again"),
        FontFace::Sans,
        12.5,
        inner - 60.0,
      );
      let pieces = vec![
        (12.0, ui::icon(Icon::TriangleAlert, 13.0, c.warning)),
        (32.0, ui::label(&text, 12.5, c.text_secondary)),
      ];
      let mut row =
        ui::clickable_row(inner, MODEL_ROW, pieces, &action, false, theme);
      ui::ease_hover_row(&mut row, app.hover(&action));
      row
    }
    GroupState::Ready => ui::row(
      0.0,
      MODEL_ROW,
      vec![
        Rich::new()
          .add("    ", c.text)
          .add(
            "lists no models and has no default model (Settings › \
             Providers & keys sets one)",
            c.text_disabled,
          )
          .label(12.5),
      ],
    ),
    GroupState::NoKey => {
      let action = format!("provider-key:{}", group.name);
      let pieces = vec![
        (12.0, ui::icon(Icon::Lock, 13.0, c.text_disabled)),
        (
          32.0,
          ui::label(
            "no key yet: Add a key… (Settings › Providers & keys)",
            12.5,
            c.text_disabled,
          ),
        ),
      ];
      let mut row =
        ui::clickable_row(inner, MODEL_ROW, pieces, &action, false, theme);
      ui::ease_hover_row(&mut row, app.hover(&action));
      row
    }
  }
}

/// A family's heading in the model picker.
fn model_family_heading(family: &str, theme: &Theme) -> Widget {
  let c = &theme.colors;
  let l = ui::label_in(
    &format!("  {}", family.to_uppercase()),
    11.0,
    c.text_disabled,
    Some("bold"),
  );
  ui::row(0.0, MODEL_HEADING, vec![l])
}

/// One model in the picker: whether it is in use, its name, whether it
/// sees images, its tier, effort levels, price and window.
fn model_row(
  app: &App,
  info: &chook_protocol::ModelInfo,
  i: usize,
  selected: bool,
  any_context: bool,
  inner: f32,
) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let marker = if info.current {
    ui::icon(Icon::Check, 14.0, c.success)
  } else {
    ui::label(" ", 13.0, c.text)
  };
  let mut pieces = vec![
    (8.0, marker),
    (
      28.0,
      ui::label_in(
        &ui::fit(&info.id, FontFace::SansBold, 14.0, inner * 0.36 - 22.0),
        14.0,
        c.text,
        Some("bold"),
      ),
    ),
  ];
  // Whether it sees images.
  match info.vision {
    Some(true) => {
      pieces.push((inner * 0.40 - 24.0, ui::icon(Icon::Eye, 14.0, p_lav())))
    }
    Some(false) => pieces.push((
      inner * 0.40 - 24.0,
      ui::icon(Icon::EyeOff, 14.0, c.text_disabled),
    )),
    None => {}
  }
  if info.tier.is_some() {
    pieces.push((
      inner * 0.40,
      Rich::new()
        .icon(Icon::Sparkles, tier_color(info.tier))
        .add(tier_name(info.tier), tier_color(info.tier))
        .label(12.5),
    ));
  }
  // With windows to show, the levels and the price make room for them.
  let (levels_x, price_x) = if any_context {
    (0.54, 0.79)
  } else {
    (0.56, 0.84)
  };
  let levels = info
    .levels
    .iter()
    .enumerate()
    .fold(Rich::new(), |r, (i, l)| {
      let r = if i > 0 { r.add(" ", c.text) } else { r };
      r.add(level_short(*l), effort_color(*l))
    });
  if !levels.is_empty() {
    pieces.push((inner * levels_x, levels.label(12.5)));
  }
  if let Some(n) = info.context {
    pieces.push((
      inner * 0.93,
      ui::label(&crate::model::short(n), 12.5, c.text_disabled),
    ));
  }
  if let Some(price) = info.price {
    pieces.push((
      inner * price_x,
      ui::label(
        &format!("${} / ${}", trim(price.input), trim(price.output)),
        12.5,
        c.text_secondary,
      ),
    ));
  }
  let action = format!("pick:{i}");
  let mut row =
    ui::clickable_row(inner, MODEL_ROW, pieces, &action, selected, theme);
  ui::ease_hover_row(&mut row, app.hover(&action));
  row
}

/// The effort meter of the model in use: click or drag along it, or the
/// arrow keys; each change applies at once.
pub fn effort_popover(app: &App, inner: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let m = &app.model;
  let levels = m.effort_levels();
  let at = m.status.as_ref().and_then(|s| s.effort);
  let model = m.current_model().unwrap_or("the model");
  ui::column(
    8.0,
    vec![
      popover_title(
        Icon::Gauge,
        "Effort",
        &[("←→", "or drag"), ("Esc", "")],
        theme,
      ),
      Rich::new()
        .add("How hard ", c.text_secondary)
        .bold(model, c.text)
        .add(" thinks: more is slower and costs more.", c.text_secondary)
        .label(12.5),
      effort_meter(app, &levels, at, "effort-set", inner),
    ],
  )
}

/// The modes, each with its icon and what it does; a click switches.
pub fn mode_popover(app: &App, inner: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let m = &app.model;
  let Some(Dialog::Mode { selected }) = &m.dialog else {
    return Widget::container();
  };
  let now = m.status.as_ref().map(|s| s.mode);
  let mut children = vec![popover_title(
    Icon::Shield,
    "Mode",
    &[("↑↓", ""), ("Enter", ""), ("Shift+Tab", "next")],
    theme,
  )];
  for (i, mode) in crate::model::MODES.into_iter().enumerate() {
    let action = format!("mode-pick:{i}");
    let color = mode_color(mode);
    let mut pieces = vec![
      (10.0, ui::icon(mode_icon(mode), 16.0, color)),
      (
        36.0,
        ui::label_in(mode_name(mode), 14.0, c.text, Some("bold")),
      ),
      (122.0, ui::label(mode_blurb(mode), 12.5, c.text_secondary)),
    ];
    if now == Some(mode) {
      pieces.push((inner - 24.0, ui::icon(Icon::Check, 14.0, c.success)));
    }
    let mut row =
      ui::clickable_row(inner, 32.0, pieces, &action, i == *selected, theme);
    ui::ease_hover_row(&mut row, app.hover(&action));
    children.push(row);
  }
  // The mode in use, for new sessions too.
  if let Some(now) = now {
    match m.default_mode {
      Some(d) if d == now => children.push(
        Rich::new()
          .icon(Icon::Check, c.text_disabled)
          .add(
            &format!(
              "{} is also the mode new sessions start in",
              mode_name(now)
            ),
            c.text_disabled,
          )
          .label(12.0),
      ),
      _ => {
        let mut b = ui::icon_button(
          Icon::Star,
          &format!("Use {} for new sessions too", mode_name(now)),
          "mode-default",
          Look::Normal,
          theme,
        );
        ui::ease_hover(&mut b, app.hover("mode-default"));
        children.push(ui::row(0.0, 34.0, vec![b]));
        if now == chook_protocol::Mode::Yolo {
          children.push(
            Rich::new()
              .icon(Icon::TriangleAlert, c.warning)
              .add(
                "New sessions would run everything without asking; deny \
                 rules and the sandbox still hold.",
                c.text_secondary,
              )
              .label(12.0),
          );
        }
      }
    }
  }
  ui::column(4.0, children)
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

/// Saved conversations, and renaming the current one: a popover below
/// the header's button. Its field filters them by title and, with the
/// conversation history on, finds what was said in them.
pub fn sessions_popover(app: &App, inner: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let Some(Dialog::Sessions {
    list,
    selected,
    query,
    error,
    ..
  }) = &app.model.dialog
  else {
    return Widget::container();
  };
  let mut children = vec![popover_title(
    Icon::History,
    "Conversations",
    &[
      ("↑↓", ""),
      ("Enter", "resumes"),
      ("Tab", "renames"),
      ("Esc", ""),
    ],
    theme,
  )];
  let mut search = Widget::text_area(SESSIONS_SEARCH_ID);
  if let Widget::TextArea {
    placeholder,
    max_lines,
    style,
    value,
    ..
  } = &mut search
  {
    *placeholder = if app.model.sessions_search_content() {
      "Search titles and what was said".into()
    } else {
      "Search titles".into()
    };
    *max_lines = 1;
    *style = TextAreaStyle::from_theme(theme);
    style.padding = 8.0;
    *value = app.sessions_query.clone();
  }
  children.push(search);
  let rows = app.model.sessions_rows();
  match list {
    None if error.is_some() => children.push(
      Rich::new()
        .icon(Icon::Info, c.warning)
        .add(
          &format!(
            "Could not list the conversations: {}",
            error.as_deref().unwrap_or_default()
          ),
          c.text_secondary,
        )
        .label(13.0),
    ),
    None => children.push(
      Rich::new()
        .spinner(c.info)
        .add("loading…", c.text_secondary)
        .label(13.0),
    ),
    Some(list) if list.is_empty() => children.push(
      Rich::new()
        .icon(Icon::Inbox, c.text_disabled)
        .add("No saved conversations yet.", c.text_secondary)
        .label(13.0),
    ),
    Some(_) if rows.is_empty() => children.push(
      Rich::new()
        .icon(Icon::Search, c.text_disabled)
        .add(&format!("Nothing matches “{query}”."), c.text_secondary)
        .label(13.0),
    ),
    Some(_) => {
      let max_rows = ((app.size.y - 340.0) / 36.0).clamp(3.0, 12.0) as usize;
      let start = selected
        .saturating_sub(max_rows / 2)
        .min(rows.len().saturating_sub(max_rows));
      let mut said_shown = false;
      for (i, r) in rows.iter().enumerate().skip(start).take(max_rows) {
        let action = format!("resume:{i}");
        let cells = match r {
          SessionRow::Saved(s) => {
            let when =
              s.updated.get(..16).unwrap_or(&s.updated).replace('T', " ");
            let title =
              ui::fit(&s.title, FontFace::SansBold, 14.0, inner * 0.5);
            vec![
              (10.0, ui::icon(Icon::MessageSquare, 14.0, c.text_disabled)),
              (32.0, ui::label_in(&title, 14.0, c.text, Some("bold"))),
              (inner * 0.58, ui::label(&when, 12.0, c.text_secondary)),
              (
                inner * 0.84,
                ui::label(
                  &format!("{} msgs", s.messages),
                  12.0,
                  c.text_disabled,
                ),
              ),
            ]
          }
          SessionRow::Said(h) => {
            if !said_shown {
              said_shown = true;
              children.push(ui::label(
                "Said in earlier conversations",
                12.0,
                c.text_secondary,
              ));
            }
            let title =
              ui::fit(&h.title, FontFace::SansBold, 14.0, inner * 0.36);
            let text: String =
              h.text.split_whitespace().collect::<Vec<_>>().join(" ");
            let said = ui::fit(
              &format!("#{} · {text}", h.message),
              FontFace::Sans,
              12.0,
              inner * 0.56,
            );
            vec![
              (10.0, ui::icon(Icon::Search, 14.0, c.text_disabled)),
              (32.0, ui::label_in(&title, 14.0, c.text, Some("bold"))),
              (inner * 0.42, ui::label(&said, 12.0, c.text_secondary)),
            ]
          }
        };
        let mut row =
          ui::clickable_row(inner, 34.0, cells, &action, i == *selected, theme);
        ui::ease_hover_row(&mut row, app.hover(&action));
        children.push(row);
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
    vec![
      rename,
      ui::icon_button(Icon::Pencil, "Rename", "rename", Look::Normal, theme),
    ],
  ));
  children.push(ui::row_end(
    8.0,
    34.0,
    vec![
      ui::icon_button(Icon::SquarePen, "New", "new", Look::Normal, theme),
      ui::icon_button(Icon::Play, "Resume", "resume", Look::Primary, theme),
    ],
  ));
  ui::column(6.0, children)
}

/// The session's folders: name, access and path of each, a button to
/// leave one out, and a field to add one. A change starts chook again
/// with the new folders (the conversation goes on).
pub fn folders_popover(app: &App, inner: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let m = &app.model;
  let title = match m.project() {
    Some(p) => format!("Folders of {p}"),
    None => "Folders".to_string(),
  };
  let mut children = vec![popover_title(
    Icon::Folder,
    &title,
    &[
      ("Enter", "adds or opens"),
      ("Tab", "next field"),
      ("Esc", ""),
    ],
    theme,
  )];
  let folders = m.folders();
  for (i, f) in folders.iter().enumerate() {
    let (icon, access, color) = if f.writable {
      (Icon::Folder, "read & write", pal().khaki)
    } else {
      (Icon::Lock, "read only", c.text_secondary)
    };
    let path = ui::fit(&f.path, FontFace::Sans, 12.0, inner * 0.5);
    let mut pieces = vec![
      ui::icon(icon, 15.0, color),
      ui::label_in(&f.name, 14.0, c.text, Some("bold")),
      ui::label(access, 12.0, c.text_secondary),
      ui::label(&path, 12.0, c.text_disabled),
      ui::spacer(),
    ];
    // The folder an ad hoc session started in stays.
    let removable = folders.len() > 1 && (i > 0 || m.project().is_some());
    if removable {
      pieces.push(ui::icon_button(
        Icon::X,
        "",
        &format!("folder-remove:{i}"),
        Look::Flat,
        theme,
      ));
    }
    children.push(ui::row(8.0, 32.0, pieces));
  }
  let mut field = Widget::text_area(FOLDER_ID);
  if let Widget::TextArea {
    placeholder,
    max_lines,
    style,
    flex,
    value,
    ..
  } = &mut field
  {
    *placeholder = "/path/to/another/folder".into();
    *max_lines = 1;
    *style = TextAreaStyle::from_theme(theme);
    style.padding = 8.0;
    *flex = 1.0;
    *value = app.folder_input.clone();
  }
  let ro_look = if app.folder_read_only {
    Look::Selected
  } else {
    Look::Normal
  };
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
      field,
      ui::icon_button(
        Icon::FolderOpen,
        "",
        "folder-browse",
        Look::Normal,
        theme,
      ),
      ui::icon_button(Icon::Lock, "Read only", "folder-ro", ro_look, theme),
      ui::icon_button(Icon::Plus, "Add", "folder-add", Look::Primary, theme),
    ],
  ));
  // A project file into the editor.
  let mut file = Widget::text_area(OPEN_FILE_ID);
  if let Widget::TextArea {
    placeholder,
    max_lines,
    style,
    flex,
    value,
    submit,
    clear_on_submit,
    ..
  } = &mut file
  {
    *placeholder = "src/main.rs: a file of the project to edit".into();
    *max_lines = 1;
    *style = TextAreaStyle::from_theme(theme);
    style.padding = 8.0;
    *flex = 1.0;
    *value = app.open_file_input.clone();
    *submit = SubmitMode::Enter;
    *clear_on_submit = false;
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
      file,
      ui::icon_button(
        Icon::SquarePen,
        "Open in the editor",
        "folder-open-file",
        Look::Normal,
        theme,
      ),
    ],
  ));
  let note = if m.folders_busy {
    "starting chook again with the new folders…".to_string()
  } else {
    let saved = match m.project() {
      Some(p) => format!(" Changes are saved to the project {p}."),
      None => String::new(),
    };
    format!(
      "chook starts again with the new folders and goes on with this \
       conversation; only while it is not working.{saved}"
    )
  };
  children.push(ui::markdown(
    None,
    &note,
    small_md(theme, c.text_secondary, 12.5),
  ));
  ui::column(6.0, children)
}

/// The width the sidebar takes, 0 when it is hidden.
pub fn sidebar_width(app: &App) -> f32 {
  if app.sidebar_shown() {
    app.settings.sidebar_width
  } else {
    0.0
  }
}

/// The file a tool line or a change is about, from its title: `read
/// src/a.rs (lines 1-9)`, `edit_file src/a.rs`, `write_file docs/b.md`.
pub fn changed_file(title: &str) -> Option<String> {
  let (verb, rest) = title.split_once(' ')?;
  if !matches!(verb, "read" | "write_file" | "edit_file" | "multi_edit") {
    return None;
  }
  let path = match rest.rfind(" (") {
    Some(i) if rest.ends_with(')') => &rest[..i],
    _ => rest,
  };
  let path = path.trim();
  (!path.is_empty() && !path.contains('\n')).then(|| path.to_string())
}

/// The scheme of the links that open a file in the editor.
pub const FILE_LINK: &str = "chook-file:";

/// `title` split around `path`, for a link that opens it in the editor:
/// the text before it, the path and the text after it. None for a path
/// a Markdown link cannot hold.
fn file_link_parts(
  title: &str,
  path: &str,
) -> Option<(String, String, String)> {
  let plain = |c: char| !c.is_whitespace() && !"()[]<>`*_\\".contains(c);
  let i = title.find(path).filter(|_| path.chars().all(plain))?;
  Some((
    title[..i].to_string(),
    path.to_string(),
    title[i + path.len()..].to_string(),
  ))
}

/// The width the editor takes beside the conversation, 0 when it is not
/// on show or takes the conversation's place.
pub fn editor_side_width(app: &App) -> f32 {
  if !app.editor_shown() {
    return 0.0;
  }
  let room = app.size.x - sidebar_width(app);
  if editor::takes_row(app, room) {
    0.0
  } else {
    editor::surface_width(app, room)
  }
}

/// The width the conversation's column has: the window less the
/// sidebar and the editor beside it.
pub fn main_width(app: &App) -> f32 {
  app.size.x - sidebar_width(app) - editor_side_width(app)
}

/// The width the side panel takes (with its gap), 0 when it is closed.
pub fn panel_width(app: &App) -> f32 {
  if !matches!(
    &app.model.dialog,
    Some(Dialog::Instructions(_) | Dialog::Documents(_))
  ) {
    return 0.0;
  }
  let room = main_width(app);
  (room * 0.46).clamp(340.0, 620.0) + 12.0
}

/// The side panel beside the transcript: the instruction files or the
/// documents, with a title and a close button. It slides in from the
/// right, and it has the height of the conversation beside it: what does
/// not fit scrolls inside it, never over the task list, the composer or
/// the status line below.
fn panel(app: &App) -> Option<Widget> {
  let theme = &app.theme;
  let c = &theme.colors;
  let (icon, title) = match &app.model.dialog {
    Some(Dialog::Instructions(_)) => (Icon::NotebookPen, "Instructions"),
    Some(Dialog::Documents(_)) => (Icon::BookOpen, "Documents"),
    _ => return None,
  };
  let width = panel_width(app) - 12.0;
  let inner = width - 32.0;
  let body = match app.model.dialog {
    Some(Dialog::Documents(_)) => documents::documents_dialog(app, inner),
    _ => instructions::instructions_dialog(app, inner),
  };
  let mut close =
    header_button(app, Icon::PanelRightClose, "", "panel:close", Look::Flat);
  ui::set_flex(&mut close, 0.0);
  let mut head = vec![
    ui::icon(icon, 18.0, pal().khaki),
    ui::label_in(title, 16.0, c.text, Some("bold")),
  ];
  // Unsaved changes in the instruction file on show.
  if app
    .model
    .instructions()
    .is_some_and(|v| v.dirty(&app.instr_text))
  {
    head.push(ui::label("•", 18.0, pal().khaki));
  }
  head.push(ui::spacer());
  // The instruction file on show in the editor, with what is typed.
  if app.model.instructions().is_some_and(|v| v.doc.is_some()) {
    let mut open =
      header_button(app, Icon::Maximize2, "", "instr-editor", Look::Flat);
    ui::set_flex(&mut open, 0.0);
    head.push(open);
  }
  head.push(close);
  let head = ui::row(8.0, 32.0, head);
  let mut p = ui::container(
    Layout {
      direction: Direction::Column,
      spacing: 8.0,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    14.0,
    BoxStyle::fill(c.surface)
      .with_radius(12.0)
      .with_border(c.border, 1.0)
      .with_shadow((0.0, 6.0), 18.0, (0.0, 0.0, 0.0, 0.45)),
    vec![head, body],
  );
  if let Widget::Container {
    width: w,
    scrollable,
    ..
  } = &mut p
  {
    *w = Some(width);
    *scrollable = true;
  }
  ui::set_id(&mut p, PANEL_ID);
  let shown = app.tween_from("panel-in", 0.0, 1.0, motion::ARRIVE);
  app.effect(
    PANEL_ID,
    Effect::fade(shown).shifted((1.0 - shown) * 40.0, 0.0),
  );
  Some(p)
}

/// A workspace's view, in place of a transcript: what it was asked to
/// do, its repositories with branch, commits ahead and behind, changes
/// and files, and the question its header's actions ask (drop, prune).
/// A finished one takes its next task in the composer below.
pub fn workspace_page(app: &App) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let p = pal();
  let room = main_width(app) - panel_width(app) - 28.0;
  let inner = (room - 40.0).clamp(280.0, 900.0);
  let mut children = Vec::new();
  let Some(d) = app.model.shown_workspace() else {
    children.push(
      Rich::new()
        .spinner(c.info)
        .add("looking at the workspace…", c.text_secondary)
        .label(13.0),
    );
    return page(children);
  };
  let list = app.model.workspaces.list.as_ref();
  if let Some(l) = list.filter(|l| !l.repos.is_empty()) {
    children.push(
      Rich::new()
        .add("repositories, in merge order: ", c.text_disabled)
        .add(&l.repos.join(", "), c.text_secondary)
        .label(12.5),
    );
  }
  let mut head = Rich::new().bold(d.display_name(), p.lavender);
  if d.short_name.is_some() {
    head = head.add(&format!("  ({})", d.name), c.text_disabled);
  }
  head = head
    .add("  ·  ", c.text_disabled)
    .add(&format!("branch {}", d.branch), c.text_secondary);
  if let Some(b) = d.disk_bytes {
    head = head
      .add("  ·  ", c.text_disabled)
      .add(&bytes(b), c.text_secondary);
  }
  if let Some(t) = rfc3339_secs(&d.created) {
    head = head
      .add("  ·  ", c.text_disabled)
      .add(&format!("{} ago", age(app.now_secs() - t)), c.text_disabled);
  }
  if d.live {
    head = head.add("  ·  ", c.text_disabled).add("at work", c.info);
  }
  children.push(head.label(14.0));
  let task = d.last_task.as_deref().unwrap_or(&d.task);
  let mut s = small_md(theme, c.text, 14.0);
  s.emphasis = Some(p.sand);
  children.push(ui::markdown(
    Some("ws-task".into()),
    &format!("*Task:* {task}"),
    s,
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
    let mut line = Rich::new()
      .icon(Icon::GitBranch, c.text_disabled)
      .bold(&r.name, c.text);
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
    children.push(line.label(13.0));
    let shown = 12usize.saturating_sub(file_rows).max(3);
    for f in r.files.iter().take(shown) {
      let stat = match (f.added, f.removed) {
        (Some(a), Some(rm)) => diffstat(Some(a), Some(rm)),
        _ => Rich::new().add("binary", c.text_disabled),
      };
      children.push(ui::clickable_row(
        inner,
        22.0,
        vec![
          (
            22.0,
            ui::label_in(
              &ui::fit(&f.path, FontFace::Mono, 12.5, inner * 0.7),
              12.5,
              c.text_secondary,
              Some("mono"),
            ),
          ),
          (inner * 0.78, stat.label(12.5)),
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
  if let Some(summary) = d.summary.as_deref().filter(|s| !s.is_empty()) {
    children.push(ui::markdown(
      Some("ws-summary".into()),
      summary,
      small_md(theme, c.text_secondary, 13.0),
    ));
  }
  let ask = match &app.model.workspaces.stage {
    WorkspaceStage::ConfirmDrop(name) => Some((
      format!(
        "Drop **{name}**? Its folder and its memory notes are deleted; \
         whatever was not merged is gone."
      ),
      Icon::Trash2,
      "Drop",
    )),
    WorkspaceStage::ConfirmPrune => Some((
      "Prune? Every **merged** workspace is deleted and dropped ones are \
       forgotten. Workspaces that are not merged stay."
        .to_string(),
      Icon::Eraser,
      "Prune",
    )),
    WorkspaceStage::ConfirmPruneStale => {
      let names: Vec<String> = app
        .model
        .stale_workspaces()
        .iter()
        .map(|w| format!("**{}**", w.display_name()))
        .collect();
      let days = list.and_then(|l| l.stale_days).unwrap_or(14);
      Some((
        format!(
          "Prune the stale workspaces? {} {} deleted: finished helpers \
           whose work was never merged and that did not change for {days} \
           days. Their unmerged changes and memory notes are gone.",
          names.join(", "),
          if names.len() == 1 { "is" } else { "are" }
        ),
        Icon::Clock,
        "Prune stale",
      ))
    }
    _ => None,
  };
  if let Some((text, icon, verb)) = ask {
    let card_children = vec![
      ui::markdown(Some("ws-ask".into()), &text, small_md(theme, c.text, 13.5)),
      ui::row(
        8.0,
        34.0,
        vec![
          ui::icon_button(icon, verb, "ws-confirm", Look::Danger, theme),
          ui::icon_button(Icon::Undo2, "Keep", "ws-back", Look::Normal, theme),
          hint_line(&[("Enter", verb), ("Esc", "keep")], theme).label(12.0),
        ],
      ),
    ];
    children.push(card(
      BoxStyle::fill(mix(c.surface, c.background, 0.25))
        .with_radius(12.0)
        .with_border(mix(c.border, c.warning, 0.5), 1.5),
      card_children,
    ));
  } else if app.model.workspace_resumable(&d.name) {
    children.push(
      hint_line(&[("Enter", "in the message field resumes it")], theme)
        .label(12.0),
    );
  }
  page(children)
}

/// A page of a view: its children in a padded column at the top.
fn page(children: Vec<Widget>) -> Widget {
  let mut col = ui::container(
    Layout {
      direction: Direction::Column,
      spacing: 8.0,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    14.0,
    BoxStyle::default(),
    children,
  );
  ui::set_flex(&mut col, 1.0);
  if let Widget::Container { scrollable, id, .. } = &mut col {
    *scrollable = true;
    *id = Some("ws-page".into());
  }
  col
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
