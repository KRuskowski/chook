//! The helper panel: one row per helper agent of the session, under the
//! status line. Each row has the helper's number (for Alt+1 to Alt+9), a
//! mark of its state, its short name, what it was asked to do, what it
//! does right now, its rounds, tokens and cost, and how long it has run:
//!
//! ```text
//!    1 ● login  Review the login · editing src/auth.rs   3 rounds  4.1k tok  41s
//!    2 ● api    Add the price API · thinking · last: ran `cargo test`  2.0k  38s
//!    3 ✓ docs   finished · 1 file changed · Wrote the usage section    1m02s
//! ```
//!
//! A finished helper's row is one line of its result: the engine's final
//! line and the first line of its answer. It stays for [`LINGER`], then
//! leaves the panel (the full screen's side pane and Agents tab, and
//! `/helpers`, still list it). A helper that waits for the
//! answer to its question has a `?` for a mark and the question as its
//! activity; one that reported a warning or a blocker the user has not
//! looked at yet has a `!` and the report.
//!
//! Nothing in a row moves by itself: the time goes on and the activity
//! changes with what the helper does.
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
/// Widest task in a row that also shows an activity.
const MAX_TASK_W: usize = 36;
/// Least room for a task next to the activity; narrower rows leave the
/// task out.
const MIN_TASK_ROOM: usize = 44;
/// How long a finished helper's result stays in the panel; then the
/// panel holds only the helpers that work or wait, and the finished ones
/// are in the full screen's side pane and Agents tab, `/helpers` and
/// `/agents`.
pub const LINGER: std::time::Duration = std::time::Duration::from_secs(10);

/// An agent the chat can show.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Target {
  Main,
  /// A helper, by workspace name.
  Helper(String),
}

/// The state a row's mark shows.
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
  /// What it was asked to do (a short title), or empty.
  pub task: String,
  pub activity: String,
  /// `3 rounds`, or empty.
  pub rounds: String,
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

/// What a running helper does: the tool it runs, else what it waits
/// for, with what it did last.
fn running(h: &Helper) -> String {
  let waiting = match h.activity.as_str() {
    "" if h.rounds() == 0 && h.last.is_none() => return "starting".into(),
    "" | "thinking" => "thinking",
    "writing" => return "writing its answer".into(),
    other => return other.to_string(),
  };
  match &h.last {
    Some(last) => format!("{waiting} · last: {last}"),
    None => waiting.to_string(),
  }
}

/// A finished helper in one line: the engine's final line (or the
/// state) and the first line of its answer.
fn finished(h: &Helper, word: &str) -> String {
  let mut line = h.result.clone().unwrap_or_else(|| word.to_string());
  if matches!(h.state, HelperState::Done | HelperState::Merged)
    && let Some(summary) = h.summary()
  {
    line.push_str(" · ");
    line.push_str(&summary);
  }
  line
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
    HelperState::Running => running(h),
    HelperState::Done => finished(h, "done"),
    HelperState::Failed => finished(h, "failed"),
    HelperState::Timeout => finished(h, "timed out"),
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
      task: String::new(),
      activity: activity.into(),
      rounds: String::new(),
      usage: String::new(),
      elapsed: String::new(),
    });
  }
  let shown = book.helpers().iter().filter(|h| {
    let gone = !h.active()
      && h.warning.is_none()
      && h
        .ended
        .is_some_and(|e| now.saturating_duration_since(e) >= LINGER);
    !gone || viewing == Some(h.workspace.as_str())
  });
  for (i, h) in shown.enumerate() {
    let secs = h.elapsed(now).as_secs() as i64;
    let rounds = match h.rounds() {
      0 => String::new(),
      1 => "1 round".to_string(),
      n => format!("{n} rounds"),
    };
    out.push(Entry {
      target: Target::Helper(h.workspace.clone()),
      index: (i < 9).then_some(i + 1),
      name: h.name.clone(),
      dot: dot_of(h),
      // A finished helper's row is its result.
      task: if h.active() {
        h.task.clone().unwrap_or_default()
      } else {
        String::new()
      },
      activity: activity_of(h),
      rounds,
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

/// The mark itself: it never moves, the colour and the activity say
/// what goes on.
fn dot_glyph(dot: Dot) -> &'static str {
  match dot {
    Dot::Asking => "◆",
    Dot::Question => "?",
    Dot::Warned => "!",
    Dot::Done | Dot::Merged => "✓",
    Dot::Failed => "✗",
    _ => "●",
  }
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
    let r = row(e, picked, viewing, name_w, look, t);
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

/// The right side of a row, as much as fits in `room`: the time while
/// the rest keeps 12 columns, then the tokens and cost, then the rounds,
/// each only while the rest still fits whole (`want` columns).
fn right_side(e: &Entry, room: usize, want: usize) -> String {
  let mut parts: Vec<&str> = Vec::new();
  for (i, part) in [&e.elapsed, &e.usage, &e.rounds].into_iter().enumerate() {
    if part.is_empty() {
      continue;
    }
    let mut more = parts.clone();
    more.insert(0, part.as_str());
    let w = wrap::width(&more.join("  ")) + 2;
    let keep = if i == 0 { want.min(12) } else { want };
    if w + keep > room {
      break;
    }
    parts = more;
  }
  parts.join("  ")
}

fn row(
  e: &Entry,
  selected: bool,
  viewing: &Target,
  name_w: usize,
  look: &Look,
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
  row.push(dot_style(e.dot, t), format!("{} ", dot_glyph(e.dot)));
  let name = wrap::truncate(&e.name, name_w.max(1));
  let pad = " ".repeat(name_w.saturating_sub(wrap::width(&name)));
  let name_style = if on_screen {
    t.heading.bold().underline()
  } else {
    t.heading
  };
  row.push(name_style, name);
  row.push(Style::new(), format!("{pad}  "));
  // The right side: time, tokens and cost, rounds, as far as they fit
  // next to the task and the activity.
  let used: usize = row.segments.iter().map(|(_, s)| wrap::width(s)).sum();
  let mut room = width.saturating_sub(used);
  let task_want = match wrap::width(&e.task) {
    0 => 0,
    w => w.min(MAX_TASK_W) + 3,
  };
  let right = right_side(e, room, task_want + wrap::width(&e.activity));
  if !right.is_empty() {
    room -= wrap::width(&right) + 2;
  }
  // The task, where there is room for it next to the activity.
  if !e.task.is_empty() && room >= MIN_TASK_ROOM {
    // As much of the task as leaves the activity whole, at least two
    // fifths of the room.
    let left = room.saturating_sub(wrap::width(&e.activity) + 3);
    let task_w = left.max(room * 2 / 5).min(MAX_TASK_W);
    let task = wrap::truncate(&e.task, task_w);
    room -= wrap::width(&task) + 3;
    row.push(Style::new(), task);
    row.push(t.dim, " · ");
  }
  let activity_style = match e.dot {
    Dot::Asking | Dot::Question => t.inline_code,
    Dot::Failed | Dot::Warned => t.diff_removed,
    _ => t.dim,
  };
  let activity = wrap::truncate(&e.activity, room);
  let gap = room.saturating_sub(wrap::width(&activity));
  row.push(activity_style, activity);
  if !right.is_empty() {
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
    let l = lines(&look(60), &e, 6, None, &Target::Main);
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
    assert_eq!(lines(&look(60), &e, cap(24), None, &Target::Main).len(), 3);
    let names: Vec<String> = (0..12).map(|i| format!("h{i}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let b = book(&refs);
    let e = entries(&b, None, Main::default(), Instant::now());
    assert_eq!(lines(&look(60), &e, cap(24), None, &Target::Main).len(), 6);
    assert_eq!(lines(&look(60), &e, cap(12), None, &Target::Main).len(), 3);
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
    let l = lines(&look(60), &e, 6, None, &Target::Main);
    assert_eq!(l.len(), 2);
    assert_eq!(
      l[0],
      "   1 ● login  reading src/auth.rs                        0s"
    );
    assert_eq!(
      l[1],
      "   2 ✓ docs   done                                       0s"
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
    let l = lines(&look(60), &e, 4, None, &Target::Main);
    assert_eq!(l.len(), 4);
    assert!(l[3].contains("+6 more · Alt+↓ to browse"), "{:?}", l[3]);
    // Scrolled to the selection.
    let l = lines(&look(60), &e, 4, Some(8), &Target::Main);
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
      let l = lines(&look(cols), &e, 6, None, &Target::Main);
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
    let l = lines(&look(60), &e, 6, None, &viewing);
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
    let l = lines(&look(70), &e, 6, None, &Target::Main);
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
    let l = lines(&look(70), &e, 6, None, &Target::Main);
    assert!(l[0].contains("! api"), "{l:?}");
    b.seen("app-api");
    let e = entries(&b, None, Main::default(), now);
    assert_eq!(e[0].dot, Dot::Running);
  }

  #[test]
  fn rows_say_the_task_what_the_helper_does_and_how_it_ended() {
    use chook_protocol::{Event, HelperReport, ReportKind};
    let mut b = book(&["login", "api", "docs"]);
    let now = Instant::now();
    let tool = |id: &str, tool: &str, label: &str| Event::ToolStarted {
      id: id.into(),
      tool: tool.into(),
      label: label.into(),
      step: false,
    };
    let done = |id: &str| Event::ToolFinished {
      id: id.into(),
      outcome: chook_protocol::Outcome::Done,
      title: None,
      detail: None,
      tool: None,
    };
    let model = || Event::RequestStarted { model: "m".into() };
    b.set_task("app-login", Some("Review the login flow".into()));
    b.set_task("app-api", Some("Add the price API".into()));
    b.set_task("app-docs", Some("Document the API".into()));
    // login edits a file right now.
    b.event("login", "app-login", model());
    b.event(
      "login",
      "app-login",
      tool("1", "edit_file", "edit_file src/auth.rs"),
    );
    // api ran the tests and waits for its model.
    b.event("api", "app-api", model());
    b.event(
      "api",
      "app-api",
      tool("2", "run_command", "run `cargo test`"),
    );
    b.event("api", "app-api", done("2"));
    b.event("api", "app-api", model());
    // docs wrote its answer and is done.
    b.event("docs", "app-docs", model());
    b.event(
      "docs",
      "app-docs",
      Event::AssistantDelta {
        text: "## Wrote the usage section\n\nDetails follow.".into(),
      },
    );
    b.update("docs", "app-docs", HelperState::Done, None, now);
    b.set_result("app-docs", "app-docs finished · 1 file changed");
    let e = entries(&b, None, Main::default(), now);
    assert_eq!(e[0].task, "Review the login flow");
    assert_eq!(e[0].activity, "editing src/auth.rs");
    assert_eq!(e[0].rounds, "1 round");
    assert_eq!(e[1].activity, "thinking · last: ran `cargo test`");
    assert_eq!(e[1].rounds, "2 rounds");
    // A finished helper is one line: its result and its answer's start.
    assert_eq!(e[2].task, "");
    assert_eq!(
      e[2].activity,
      "finished · 1 file changed · Wrote the usage section"
    );
    assert_eq!(e[2].dot, Dot::Done);
    let l = lines(&look(100), &e, 6, None, &Target::Main);
    assert_eq!(
      l,
      [
        "   1 ● login  Review the login flow · editing src/auth.rs                               \
         1 round  0s",
        "   2 ● api    Add the price API · thinking · last: ran `cargo test`                    \
         2 rounds  0s",
        "   3 ✓ docs   finished · 1 file changed · Wrote the usage section                       \
         1 round  0s",
      ]
    );
    // Narrow: the activity stays, the task goes first.
    let l = lines(&look(40), &e, 6, None, &Target::Main);
    assert!(l[0].contains("editing src/auth.rs"), "{l:#?}");
    assert!(!l[0].contains("Review"), "{l:#?}");
    // A progress report is what it did last.
    b.report(
      "api",
      "app-api",
      HelperReport {
        kind: ReportKind::Progress,
        text: "tests pass, now the docs".into(),
        at: 0,
      },
    );
    let e = entries(&b, None, Main::default(), now);
    assert_eq!(e[1].activity, "thinking · last: “tests pass, now the docs”");
  }

  #[test]
  fn finished_helpers_leave_the_panel_after_a_while() {
    let mut b = book(&["login", "docs", "api"]);
    let t0 = Instant::now();
    b.update("docs", "app-docs", HelperState::Done, None, t0);
    b.update("api", "app-api", HelperState::Failed, None, t0);
    let names = |e: &[Entry]| -> Vec<String> {
      e.iter()
        .map(|e| format!("{:?} {}", e.index, e.name))
        .collect()
    };
    // Its result shows for a while.
    let e = entries(&b, None, Main::default(), t0 + LINGER / 2);
    assert_eq!(names(&e), ["Some(1) login", "Some(2) docs", "Some(3) api"]);
    // Then only what works or waits is left, numbered from 1.
    let later = t0 + LINGER;
    let e = entries(&b, None, Main::default(), later);
    assert_eq!(names(&e), ["Some(1) login"]);
    // A helper on screen keeps its row; so does an unseen warning.
    let e = entries(&b, Some("app-docs"), Main::default(), later);
    assert_eq!(names(&e), ["Some(0) main", "Some(1) login", "Some(2) docs"]);
    b.report(
      "api",
      "app-api",
      chook_protocol::HelperReport {
        kind: chook_protocol::ReportKind::Blocker,
        text: "no access".into(),
        at: 0,
      },
    );
    let e = entries(&b, None, Main::default(), later);
    assert_eq!(names(&e), ["Some(1) login", "Some(2) api"]);
    // The book still knows them all (the views, /helpers, the side pane).
    assert_eq!(b.helpers().len(), 3);
  }

  #[test]
  fn rows_never_move_by_themselves() {
    let b = book(&["a"]);
    let now = Instant::now();
    let e = entries(&b, None, Main::default(), now);
    let first = lines(&look(60), &e, 6, None, &Target::Main);
    for _ in 0..20 {
      assert_eq!(lines(&look(60), &e, 6, None, &Target::Main), first);
    }
    assert!(first[0].contains("● a  starting"), "{first:?}");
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
    let l = lines(&colored, &e, 6, Some(0), &Target::Main);
    let paint = |s: Style, text: &str| format!("{s}{text}{}", anstyle::Reset);
    let on = |s: Style| s.bg_color(t.ui.selection);
    assert!(l[0].contains(&paint(on(t.diff_added), "● ")), "{:?}", l[0]);
    assert!(l[1].contains(&paint(t.diff_removed, "✗ ")), "{:?}", l[1]);
    let plain = lines(&look(60), &e, 6, Some(0), &Target::Main);
    for (a, b) in plain.iter().zip(&l) {
      assert!(!a.contains('\x1b'));
      assert_eq!(&wrap::strip_ansi(b), a);
    }
  }
}
