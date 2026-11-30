//! The helper panel: one row per helper agent of the session, under the
//! status line. Each row has the helper's number (for Alt+1 to Alt+9), a
//! dot in the colour of its state, its short name, what it does right
//! now, its tokens and cost, and how long it has run:
//!
//! ```text
//!    1 ● login  (•> Pecking · reading src/auth.rs     4.1k tok $0.0031  41s
//!    2 ● docs   done                                  2.0k tok $0.0012  1m02s
//! ```
//!
//! A helper that waits for the answer to its question has a `?` for a
//! dot and the question as its activity; one that reported a warning or
//! a blocker the user has not looked at yet has a `!` and the report.
//!
//! With no helpers the panel takes no rows at all. It is never taller
//! than [`MAX_ROWS`] (and less on a short terminal); the rows that do not
//! fit are summed up in a last `+N more` row, and the window follows the
//! selection. While a helper's view is open, the first row is the main
//! agent (number 0), so that its state, and a request for approval, stay
//! in sight.

use anstyle::Style;
use chook_protocol::HelperState;
use std::time::Instant;

use super::book::{Book, Helper};
use super::view::{Look, Row};
use crate::chat::format_cost;
use crate::theme;
use crate::wrap;

/// Most rows of the panel, the `+N more` row included.
pub const MAX_ROWS: usize = 6;
/// Rows the conversation keeps, at least, above the footer.
const OUTPUT_ROWS: usize = 3;
/// The box with one row of text, and the status line.
const BOX_ROWS: usize = 4;
/// Rows left for a box that grows with its text before the panel shrinks.
const SPARE_ROWS: usize = 2;
/// Widest name column.
const MAX_NAME_W: usize = 16;

/// An agent the chat can show.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Target {
  Main,
  /// A helper, by workspace name.
  Helper(String),
}

/// The state a row's dot shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dot {
  Queued,
  Running,
  /// Waits for an approval.
  Asking,
  /// Waits for the answer to its question.
  Question,
  /// Reported a warning or a blocker the user has not looked at.
  Warned,
  Done,
  Failed,
  Merged,
  /// Interrupted or cancelled.
  Stopped,
  MainIdle,
  MainBusy,
}

/// One row of the panel, before it is laid out.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
  pub target: Target,
  /// The digit of Alt+digit; None past 9.
  pub index: Option<usize>,
  pub name: String,
  pub dot: Dot,
  pub activity: String,
  /// A running helper: the little chick pecks in front of the activity.
  pub chick: bool,
  /// `4.1k tok $0.0031`, or empty.
  pub usage: String,
  /// `41s`, or empty.
  pub elapsed: String,
}

/// What the panel knows about the main agent.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Main {
  pub busy: bool,
  pub asking: bool,
}

/// `4.1k tok $0.0031`.
fn usage_text(h: &Helper) -> String {
  let mut parts = Vec::new();
  if h.tokens > 0 {
    parts.push(format!("{} tok", tokens(h.tokens)));
  }
  if let Some(c) = h.cost {
    parts.push(format_cost(c));
  }
  parts.join(" ")
}

/// `812`, `4.1k`, `1.2M`.
pub fn tokens(n: u64) -> String {
  match n {
    n if n < 1000 => n.to_string(),
    n if n < 1_000_000 => format!("{:.1}k", n as f64 / 1000.0),
    n => format!("{:.1}M", n as f64 / 1_000_000.0),
  }
}

fn dot_of(h: &Helper) -> Dot {
  if h.asking.is_some() {
    return Dot::Asking;
  }
  if h.question.is_some() {
    return Dot::Question;
  }
  if h.warning.is_some() {
    return Dot::Warned;
  }
  match h.state {
    HelperState::Created | HelperState::Queued => Dot::Queued,
    HelperState::Running => Dot::Running,
    HelperState::Done => Dot::Done,
    HelperState::Failed | HelperState::Timeout => Dot::Failed,
    HelperState::Merged => Dot::Merged,
    HelperState::Interrupted | HelperState::Dropped => Dot::Stopped,
  }
}

fn activity_of(h: &Helper) -> String {
  if let Some(r) = &h.asking {
    return format!("asks: {} {}", r.verb, r.title);
  }
  if let Some(q) = &h.question {
    return if q.escalated {
      format!("asks you: {} · /answer {} …", q.question, h.name)
    } else {
      format!("asks the orchestrator: {}", q.question)
    };
  }
  if let Some(r) = &h.warning {
    return format!("{}: {}", r.kind.name(), r.text);
  }
  match h.state {
    HelperState::Created | HelperState::Queued => "queued".into(),
    HelperState::Running if h.activity.is_empty() => format!("{}…", h.verb),
    HelperState::Running if h.activity == "writing" => {
      format!("{} · writing", h.verb)
    }
    HelperState::Running => h.activity.clone(),
    HelperState::Done => "done".into(),
    HelperState::Failed => "failed".into(),
    HelperState::Timeout => "timed out".into(),
    HelperState::Interrupted => "stopped".into(),
    HelperState::Merged => "merged".into(),
    HelperState::Dropped => "dropped".into(),
  }
}

/// The panel's rows: the main agent first while a helper is viewed, then
/// the helpers in the order they started.
pub fn entries(
  book: &Book,
  viewing: Option<&str>,
  main: Main,
  now: Instant,
) -> Vec<Entry> {
  let mut out = Vec::new();
  if viewing.is_some() {
    let (dot, activity) = match (main.asking, main.busy) {
      (true, _) => (Dot::Asking, "asks for your approval"),
      (false, true) => (Dot::MainBusy, "working"),
      (false, false) => (Dot::MainIdle, "waiting for you"),
    };
    out.push(Entry {
      target: Target::Main,
      index: Some(0),
      name: "main".into(),
      dot,
      activity: activity.into(),
      chick: false,
      usage: String::new(),
      elapsed: String::new(),
    });
  }
  for (i, h) in book.helpers().iter().enumerate() {
    let secs = h.elapsed(now).as_secs() as i64;
    out.push(Entry {
      target: Target::Helper(h.workspace.clone()),
      index: (i < 9).then_some(i + 1),
      name: h.name.clone(),
      dot: dot_of(h),
      activity: activity_of(h),
      chick: h.state == HelperState::Running
        && h.asking.is_none()
        && h.question.is_none(),
      usage: usage_text(h),
      elapsed: chook_core::helpers::duration(secs),
    });
  }
  out
}

/// How many rows the panel may take on a terminal `rows` high.
pub fn cap(rows: usize) -> usize {
  rows
    .saturating_sub(OUTPUT_ROWS + BOX_ROWS + SPARE_ROWS)
    .min(MAX_ROWS)
}

/// The rows shown of `n` with room for `cap`: the range, and how many are
/// left out (shown as one `+N more` row). The window keeps `keep` (the
/// selected row) in sight.
pub fn window(
  n: usize,
  cap: usize,
  keep: Option<usize>,
) -> (std::ops::Range<usize>, usize) {
  if n <= cap {
    return (0..n, 0);
  }
  if cap <= 1 {
    // Only room for the summary.
    return (0..0, n);
  }
  let shown = cap - 1;
  let start = match keep {
    Some(k) if k >= shown => k + 1 - shown,
    _ => 0,
  };
  (start..start + shown, n - shown)
}

pub(crate) fn dot_style(dot: Dot, t: &theme::Theme) -> Style {
  match dot {
    Dot::Queued | Dot::Stopped => t.dim,
    Dot::Running | Dot::MainBusy => t.diff_added,
    Dot::Asking | Dot::Question => t.inline_code.bold(),
    Dot::Warned => t.diff_removed.bold(),
    Dot::Done | Dot::MainIdle => t.heading,
    Dot::Failed => t.diff_removed,
    Dot::Merged => t.ui.current,
  }
}

/// The dot itself: a spinning glyph for a running helper when animations
/// are on and the chick is off, else `●`.
fn dot_glyph(dot: Dot, frame: usize, spin: bool) -> &'static str {
  match dot {
    Dot::Running if spin => {
      crate::anim::FRAMES[frame % crate::anim::FRAMES.len()]
    }
    Dot::Asking => "◆",
    Dot::Question => "?",
    Dot::Warned => "!",
    _ => "●",
  }
}

/// How the panel moves: the animation frame, the chick.
#[derive(Debug, Clone, Copy)]
pub struct Anim {
  pub frame: usize,
  /// The poultry is on (`fun`).
  pub fun: bool,
  /// Animations are on.
  pub animate: bool,
}

/// The panel's lines (at most `cap`), each a footer row starting with
/// the margin. `selected` is the highlighted row (the panel has the
/// keyboard), `viewing` the agent on screen.
pub fn lines(
  look: &Look,
  entries: &[Entry],
  cap: usize,
  selected: Option<usize>,
  viewing: &Target,
  how: Anim,
) -> Vec<String> {
  let t = theme::current();
  let (range, more) = window(entries.len(), cap, selected);
  let width = look.box_width();
  let name_w = entries[range.clone()]
    .iter()
    .map(|e| wrap::width(&e.name))
    .max()
    .unwrap_or(0)
    .min(MAX_NAME_W);
  let mut out = Vec::new();
  for i in range {
    let e = &entries[i];
    let picked = selected == Some(i);
    let r = row(e, picked, viewing, name_w, look, how, t);
    out.push(format!(" {}", look.segments(&r, width)));
  }
  if more > 0 {
    let hint = if selected.is_some() {
      "↑↓ to scroll"
    } else {
      "Alt+↓ to browse"
    };
    let text = wrap::truncate(&format!("+{more} more · {hint}"), width - 6);
    let mut r = Row::default();
    r.push(Style::new(), "      ");
    r.push(t.dim, text);
    out.push(format!(" {}", look.segments(&r, width)));
  }
  out
}

fn row(
  e: &Entry,
  selected: bool,
  viewing: &Target,
  name_w: usize,
  look: &Look,
  how: Anim,
  t: &theme::Theme,
) -> Row {
  let width = look.box_width();
  let mut row = Row {
    background: if selected { t.ui.selection } else { None },
    ..Row::default()
  };
  let on_screen = &e.target == viewing;
  let marker = match (selected, on_screen) {
    (true, _) => "❯ ",
    (false, true) => "▸ ",
    (false, false) => "  ",
  };
  row.push(t.heading, marker);
  let index = e.index.map_or("  ".to_string(), |i| format!("{i} "));
  row.push(t.dim, index);
  let spin = how.animate && !how.fun;
  row.push(
    dot_style(e.dot, t),
    format!("{} ", dot_glyph(e.dot, how.frame, spin)),
  );
  let name = wrap::truncate(&e.name, name_w.max(1));
  let pad = " ".repeat(name_w.saturating_sub(wrap::width(&name)));
  let name_style = if on_screen {
    t.heading.bold().underline()
  } else {
    t.heading
  };
  row.push(name_style, name);
  row.push(Style::new(), format!("{pad}  "));
  // The right side: usage and time, if they fit.
  let right = match (e.usage.is_empty(), e.elapsed.is_empty()) {
    (true, true) => String::new(),
    (true, false) => e.elapsed.clone(),
    (false, true) => e.usage.clone(),
    (false, false) => format!("{}  {}", e.usage, e.elapsed),
  };
  let used: usize = row.segments.iter().map(|(_, s)| wrap::width(s)).sum();
  let mut room = width.saturating_sub(used);
  let right_w = wrap::width(&right);
  let show_right = !right.is_empty() && room >= right_w + 12;
  if show_right {
    room -= right_w + 2;
  }
  if e.chick && how.fun && room > 6 {
    let chick = crate::fun::pecking(how.frame, crate::fun::ascii(look.colors));
    room -= wrap::width(&chick) + 1;
    row.push(t.inline_code, chick);
    row.push(Style::new(), " ");
  }
  let activity_style = match e.dot {
    Dot::Asking | Dot::Question => t.inline_code,
    Dot::Failed | Dot::Warned => t.diff_removed,
    _ => t.dim,
  };
  let activity = wrap::truncate(&e.activity, room);
  let gap = room.saturating_sub(wrap::width(&activity));
  row.push(activity_style, activity);
  if show_right {
    row.push(Style::new(), " ".repeat(gap + 2));
    row.push(t.dim, right);
  }
  row
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::tui::book::Book;

  fn look(columns: usize) -> Look {
    Look {
      columns,
      rows: 24,
      colors: false,
    }
  }

  const STILL: Anim = Anim {
    frame: 0,
    fun: false,
    animate: false,
  };

  fn book(names: &[&str]) -> Book {
    let mut b = Book::default();
    let now = Instant::now();
    for n in names {
      b.update(n, &format!("app-{n}"), HelperState::Running, Some("m"), now);
    }
    b
  }

  #[test]
  fn no_helpers_no_rows() {
    let b = Book::default();
    let e = entries(&b, None, Main::default(), Instant::now());
    assert!(e.is_empty());
    let l = lines(&look(60), &e, 6, None, &Target::Main, STILL);
    assert!(l.is_empty());
  }

  #[test]
  fn caps_follow_the_terminal_height() {
    assert_eq!(cap(40), MAX_ROWS);
    assert_eq!(cap(24), MAX_ROWS);
    assert_eq!(cap(14), 5);
    assert_eq!(cap(11), 2);
    assert_eq!(cap(9), 0);
    // The panel is as tall as its rows, up to the cap.
    let b = book(&["a", "b", "c"]);
    let e = entries(&b, None, Main::default(), Instant::now());
    assert_eq!(
      lines(&look(60), &e, cap(24), None, &Target::Main, STILL).len(),
      3
    );
    let names: Vec<String> = (0..12).map(|i| format!("h{i}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let b = book(&refs);
    let e = entries(&b, None, Main::default(), Instant::now());
    assert_eq!(
      lines(&look(60), &e, cap(24), None, &Target::Main, STILL).len(),
      6
    );
    assert_eq!(
      lines(&look(60), &e, cap(12), None, &Target::Main, STILL).len(),
      3
    );
  }

  #[test]
  fn windows_keep_the_selection_in_sight() {
    assert_eq!(window(3, 6, None), (0..3, 0));
    assert_eq!(window(10, 6, None), (0..5, 5));
    assert_eq!(window(10, 6, Some(4)), (0..5, 5));
    assert_eq!(window(10, 6, Some(5)), (1..6, 5));
    assert_eq!(window(10, 6, Some(9)), (5..10, 5));
    assert_eq!(window(10, 1, Some(9)), (0..0, 10));
    assert_eq!(window(2, 0, None), (0..0, 2));
  }

  #[test]
  fn rows_line_up_and_fit() {
    let mut b = book(&["login", "docs"]);
    let now = Instant::now();
    b.event(
      "login",
      "app-login",
      chook_protocol::Event::ToolStarted {
        id: "1".into(),
        tool: "read_file".into(),
        label: "reading src/auth.rs".into(),
        step: false,
      },
    );
    b.update("docs", "app-docs", HelperState::Done, None, now);
    let e = entries(&b, None, Main::default(), now);
    let l = lines(&look(60), &e, 6, None, &Target::Main, STILL);
    assert_eq!(l.len(), 2);
    assert_eq!(
      l[0],
      "   1 ● login  reading src/auth.rs                        0s"
    );
    assert_eq!(
      l[1],
      "   2 ● docs   done                                       0s"
    );
    for line in &l {
      assert!(line.starts_with(' '));
      assert!(wrap::width(line) < 60, "{line:?}");
    }
  }

  #[test]
  fn many_helpers_end_in_a_more_row() {
    let names: Vec<String> = (0..9).map(|i| format!("h{i}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let b = book(&refs);
    let e = entries(&b, None, Main::default(), Instant::now());
    let l = lines(&look(60), &e, 4, None, &Target::Main, STILL);
    assert_eq!(l.len(), 4);
    assert!(l[3].contains("+6 more · Alt+↓ to browse"), "{:?}", l[3]);
    // Scrolled to the selection.
    let l = lines(&look(60), &e, 4, Some(8), &Target::Main, STILL);
    assert!(l[2].contains("❯ 9 ● h8"), "{l:?}");
    assert!(l[3].contains("↑↓ to scroll"));
  }

  #[test]
  fn wide_names_and_activities_are_cut_by_width() {
    let mut b = book(&["日本語の名前ですよとても長い"]);
    b.event(
      "日本語の名前ですよとても長い",
      "app-日本語の名前ですよとても長い",
      chook_protocol::Event::ToolStarted {
        id: "1".into(),
        tool: "read_file".into(),
        label: "reading 説明書/とても長いファイルの名前.md".into(),
        step: false,
      },
    );
    let e = entries(&b, None, Main::default(), Instant::now());
    for cols in [24, 40, 80] {
      let l = lines(&look(cols), &e, 6, None, &Target::Main, STILL);
      for line in &l {
        assert!(wrap::width(line) < cols, "{cols}: {line:?}");
      }
    }
  }

  #[test]
  fn viewing_a_helper_puts_main_first() {
    let b = book(&["login"]);
    let main = Main {
      busy: false,
      asking: true,
    };
    let e = entries(&b, Some("app-login"), main, Instant::now());
    assert_eq!(e[0].target, Target::Main);
    assert_eq!(e[0].dot, Dot::Asking);
    assert_eq!(e[1].index, Some(1));
    let viewing = Target::Helper("app-login".into());
    let l = lines(&look(60), &e, 6, None, &viewing, STILL);
    assert!(l[0].contains("0 ◆ main   asks for your approval"), "{l:?}");
    assert!(l[1].starts_with(" ▸ 1 ● login"), "{l:?}");
  }

  #[test]
  fn usage_and_states_read_well() {
    assert_eq!(tokens(812), "812");
    assert_eq!(tokens(4120), "4.1k");
    assert_eq!(tokens(2_500_000), "2.5M");
    let mut b = book(&["a"]);
    let now = Instant::now();
    for (state, word, dot) in [
      (HelperState::Queued, "queued", Dot::Queued),
      (HelperState::Failed, "failed", Dot::Failed),
      (HelperState::Timeout, "timed out", Dot::Failed),
      (HelperState::Interrupted, "stopped", Dot::Stopped),
      (HelperState::Merged, "merged", Dot::Merged),
    ] {
      b.update("a", "app-a", state, None, now);
      let e = entries(&b, None, Main::default(), now);
      assert_eq!(e[0].activity, word);
      assert_eq!(e[0].dot, dot);
    }
  }

  #[test]
  fn questions_and_warnings_mark_the_row() {
    use chook_protocol::{HelperQuestion, HelperReport, ReportKind};
    let mut b = book(&["api"]);
    let now = Instant::now();
    let q = HelperQuestion {
      id: 1,
      question: "cents or euros?".into(),
      options: Vec::new(),
      escalated: false,
      note: None,
    };
    b.question("api", "app-api", q.clone());
    let e = entries(&b, None, Main::default(), now);
    assert_eq!(e[0].dot, Dot::Question);
    assert_eq!(e[0].activity, "asks the orchestrator: cents or euros?");
    assert!(!e[0].chick);
    b.question(
      "api",
      "app-api",
      HelperQuestion {
        escalated: true,
        ..q
      },
    );
    let e = entries(&b, None, Main::default(), now);
    assert_eq!(e[0].activity, "asks you: cents or euros? · /answer api …");
    let l = lines(&look(70), &e, 6, None, &Target::Main, STILL);
    assert!(l[0].contains("? api"), "{l:?}");
    b.question_resolved(
      "api",
      "app-api",
      1,
      chook_protocol::QuestionEnd::User,
      Some("cents"),
    );
    b.report(
      "api",
      "app-api",
      HelperReport {
        kind: ReportKind::Blocker,
        text: "no access to the price list".into(),
        at: 0,
      },
    );
    let e = entries(&b, None, Main::default(), now);
    assert_eq!(e[0].dot, Dot::Warned);
    assert_eq!(e[0].activity, "blocker: no access to the price list");
    let l = lines(&look(70), &e, 6, None, &Target::Main, STILL);
    assert!(l[0].contains("! api"), "{l:?}");
    b.seen("app-api");
    let e = entries(&b, None, Main::default(), now);
    assert_eq!(e[0].dot, Dot::Running);
  }

  #[test]
  fn the_chick_pecks_for_running_helpers_only() {
    let b = book(&["a"]);
    let e = entries(&b, None, Main::default(), Instant::now());
    let fun = Anim {
      frame: 0,
      fun: true,
      animate: true,
    };
    let l = lines(&look(60), &e, 6, None, &Target::Main, fun);
    assert!(l[0].contains("(o> ") || l[0].contains("(•> "), "{l:?}");
    let l2 = lines(
      &look(60),
      &e,
      6,
      None,
      &Target::Main,
      Anim { frame: 6, ..fun },
    );
    assert_ne!(l, l2, "it moves");
    let spin = Anim {
      frame: 1,
      fun: false,
      animate: true,
    };
    let l = lines(&look(60), &e, 6, None, &Target::Main, spin);
    assert!(l[0].contains("◠ a"), "{l:?}");
  }

  #[test]
  fn colours_come_from_the_theme_and_vanish_without() {
    let mut b = book(&["a", "b"]);
    b.update("b", "app-b", HelperState::Failed, None, Instant::now());
    let e = entries(&b, None, Main::default(), Instant::now());
    let colored = Look {
      columns: 60,
      rows: 24,
      colors: true,
    };
    let t = theme::current();
    let l = lines(&colored, &e, 6, Some(0), &Target::Main, STILL);
    let paint = |s: Style, text: &str| format!("{s}{text}{}", anstyle::Reset);
    let on = |s: Style| s.bg_color(t.ui.selection);
    assert!(l[0].contains(&paint(on(t.diff_added), "● ")), "{:?}", l[0]);
    assert!(l[1].contains(&paint(t.diff_removed, "● ")), "{:?}", l[1]);
    let plain = lines(&look(60), &e, 6, Some(0), &Target::Main, STILL);
    for (a, b) in plain.iter().zip(&l) {
      assert!(!a.contains('\x1b'));
      assert_eq!(&wrap::strip_ansi(b), a);
    }
  }
}
