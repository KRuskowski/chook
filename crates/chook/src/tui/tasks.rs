//! The model's task list above the input box: one row per task, under
//! the working line, folded to one row when the window is short:
//!
//! ```text
//!   Tasks · 1/3 done
//!   ✓ Read the parser
//!   ▸ Fix the off-by-one in parse.rs
//!   ○ Run the tests · tests
//! ```
//!
//! ```text
//!   ▸ 1/3 done · current: Fix the off-by-one in parse.rs
//! ```
//!
//! No list, no rows. A list that is all done stays for [`LINGER`], then
//! goes until the model writes a new one.

use std::time::{Duration, Instant};

use anstyle::Style;
use chook_core::tasks;
use chook_protocol::{TaskItem, TaskState};

use super::view::{Look, Row};
use crate::theme;

/// Most rows of the list, its heading included.
pub const MAX_ROWS: usize = 8;
/// Rows the conversation keeps above the footer before the list folds:
/// beyond the footer's own minimum.
const KEEP_ROWS: usize = 6;
/// Fewest rows of a list that is not folded: the heading and three
/// tasks (or all of a shorter list).
const MIN_LIST_ROWS: usize = 4;
/// How long a list that is all done stays on screen.
pub const LINGER: Duration = Duration::from_secs(20);

/// What the box shows of the list: when it was last seen all done, to
/// hide it after a while.
#[derive(Debug, Default)]
pub struct Shown {
  done: Option<(Vec<TaskItem>, Instant)>,
}

impl Shown {
  /// The tasks to draw now: none for an empty list, or for one that has
  /// been all done for [`LINGER`].
  pub fn visible(&mut self, list: &[TaskItem], now: Instant) -> Vec<TaskItem> {
    if !tasks::all_done(list) {
      self.done = None;
      return list.to_vec();
    }
    let since = match &self.done {
      Some((seen, at)) if seen.as_slice() == list => *at,
      _ => {
        self.done = Some((list.to_vec(), now));
        now
      }
    };
    if now.duration_since(since) >= LINGER {
      Vec::new()
    } else {
      list.to_vec()
    }
  }
}

/// How many rows the list may take on a terminal of `rows` rows whose
/// footer is `footer` rows high without it: (the room for the whole
/// list, the room for the folded line).
pub fn room(rows: usize, footer: usize) -> (usize, usize) {
  let free = rows.saturating_sub(footer + super::MIN_OUTPUT_ROWS);
  (
    free.saturating_sub(KEEP_ROWS).min(MAX_ROWS),
    free.saturating_sub(1).min(1),
  )
}

fn mark(state: TaskState) -> &'static str {
  match state {
    TaskState::Done => "✓",
    TaskState::InProgress => "▸",
    TaskState::Blocked => "!",
    TaskState::Open => "○",
  }
}

fn style(state: TaskState, t: &theme::Theme) -> (Style, Style) {
  match state {
    TaskState::Done => (t.diff_added, t.dim),
    TaskState::InProgress => (t.heading, t.heading.bold()),
    TaskState::Blocked => (t.diff_removed, t.diff_removed),
    TaskState::Open => (t.dim, Style::new()),
  }
}

/// The rows of `list` in `room` rows (the list) or `fold` rows (the one
/// line); none when neither fits or the list is empty.
pub fn lines(
  look: &Look,
  list: &[TaskItem],
  room: usize,
  fold: usize,
) -> Vec<String> {
  if list.is_empty() {
    return Vec::new();
  }
  let t = theme::current();
  let width = look.box_width();
  let needed = list.len() + 1;
  if room >= needed.min(MIN_LIST_ROWS) {
    let shown = (room - 1).min(list.len());
    let start = window(list, shown);
    let mut head = Row::default();
    head.push(t.dim, format!("  Tasks · {}", tasks::progress(list)));
    let hidden = list.len() - shown;
    if hidden > 0 {
      head.push(t.dim, format!(" · {hidden} more"));
    }
    let mut out = vec![format!(" {}", look.segments(&head, width))];
    for task in &list[start..start + shown] {
      out.push(format!(" {}", look.segments(&row(task, t), width)));
    }
    return out;
  }
  if fold == 0 {
    return Vec::new();
  }
  let mut r = Row::default();
  let current = tasks::current(list);
  let state = current.map_or(TaskState::Open, |c| c.state);
  r.push(style(state, t).0, format!("  {} ", mark(state)));
  r.push(t.dim, tasks::progress(list));
  if let Some(c) = current {
    r.push(t.dim, " · current: ");
    r.push(t.heading, c.title.clone());
    if let Some(h) = &c.helper {
      r.push(t.list_marker, format!(" · {h}"));
    }
  }
  vec![format!(" {}", look.segments(&r, width))]
}

/// One task: its mark, its title, the helper on it and the note.
fn row(task: &TaskItem, t: &theme::Theme) -> Row {
  let (mark_style, text) = style(task.state, t);
  let mut r = Row::default();
  r.push(mark_style, format!("  {} ", mark(task.state)));
  r.push(text, task.title.clone());
  if let Some(h) = &task.helper {
    r.push(t.list_marker, format!(" · {h}"));
  }
  if let Some(n) = &task.note {
    r.push(t.dim, format!(" — {n}"));
  }
  r
}

/// The first of `shown` tasks to draw: the window keeps the task in
/// progress in sight, with the one done before it.
fn window(list: &[TaskItem], shown: usize) -> usize {
  if shown >= list.len() {
    return 0;
  }
  let focus = list
    .iter()
    .position(|t| t.state == TaskState::InProgress)
    .or_else(|| list.iter().position(|t| t.state != TaskState::Done))
    .unwrap_or(list.len() - 1);
  focus.saturating_sub(1).min(list.len() - shown)
}

#[cfg(test)]
mod tests {
  use super::*;

  fn task(title: &str, state: TaskState) -> TaskItem {
    TaskItem {
      id: title.into(),
      title: title.into(),
      state,
      helper: None,
      note: None,
    }
  }

  fn plan() -> Vec<TaskItem> {
    let mut list = vec![
      task("Read the parser", TaskState::Done),
      task("Fix the off-by-one", TaskState::InProgress),
      task("Run the tests", TaskState::Open),
    ];
    list[2].helper = Some("tests".into());
    list
  }

  fn look(columns: usize) -> Look {
    Look {
      columns,
      rows: 30,
      colors: false,
    }
  }

  #[test]
  fn the_list_has_a_row_per_task_under_its_heading() {
    let out = lines(&look(60), &plan(), 8, 1);
    let text: Vec<&str> = out.iter().map(|l| l.trim_end()).collect();
    assert_eq!(
      text,
      [
        "   Tasks · 1/3 done",
        "   ✓ Read the parser",
        "   ▸ Fix the off-by-one",
        "   ○ Run the tests · tests",
      ]
    );
    // Every row is exactly as wide as the box, so the footer's cells
    // line up.
    for l in &out {
      assert_eq!(crate::wrap::width(l), 1 + look(60).box_width());
    }
  }

  #[test]
  fn a_short_window_folds_the_list_to_one_line() {
    let out = lines(&look(60), &plan(), 2, 1);
    assert_eq!(out.len(), 1);
    assert_eq!(
      out[0].trim_end(),
      "   ▸ 1/3 done · current: Fix the off-by-one"
    );
    // No room at all: nothing.
    assert!(lines(&look(60), &plan(), 0, 0).is_empty());
    assert!(lines(&look(60), &[], 8, 1).is_empty());
  }

  #[test]
  fn a_long_list_keeps_the_current_task_in_sight() {
    let mut list: Vec<TaskItem> = (1..=12)
      .map(|i| task(&format!("step {i}"), TaskState::Done))
      .collect();
    list[8].state = TaskState::InProgress;
    for t in &mut list[9..] {
      t.state = TaskState::Open;
    }
    let out = lines(&look(60), &list, 5, 1);
    let text: Vec<&str> = out.iter().map(|l| l.trim()).collect();
    assert_eq!(
      text,
      [
        "Tasks · 8/12 done · 8 more",
        "✓ step 8",
        "▸ step 9",
        "○ step 10",
        "○ step 11"
      ]
    );
  }

  #[test]
  fn room_leaves_the_conversation_its_rows() {
    // 40 rows, a footer of 4: the whole list.
    assert_eq!(room(40, 4), (MAX_ROWS, 1));
    // 16 rows: only the folded line.
    let (list, fold) = room(16, 4);
    assert!(list < MIN_LIST_ROWS && fold == 1, "{list} {fold}");
    // No room for even the line.
    assert_eq!(room(8, 4), (0, 0));
  }

  #[test]
  fn an_all_done_list_goes_after_a_while() {
    let mut shown = Shown::default();
    let start = Instant::now();
    let mut list = plan();
    assert_eq!(shown.visible(&list, start).len(), 3);
    for t in &mut list {
      t.state = TaskState::Done;
    }
    assert_eq!(shown.visible(&list, start).len(), 3);
    let later = start + LINGER / 2;
    assert_eq!(shown.visible(&list, later).len(), 3);
    assert!(shown.visible(&list, start + LINGER).is_empty());
    // A new list shows at once.
    list[2].state = TaskState::Open;
    assert_eq!(shown.visible(&list, start + LINGER * 2).len(), 3);
  }
}
