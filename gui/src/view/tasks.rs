//! The model's task list as a small card pinned above the message field:
//! its progress in the heading, one row per step with the step in
//! progress highlighted, the helper working on a step beside it, and a
//! tick that pops in when a step is done. A click on the heading folds
//! the card to that line.

use chook_protocol::{TaskItem, TaskState};

use super::*;

/// Most rows of steps; longer lists show a window around the current
/// step and say how many are left out.
const MAX_ROWS: usize = 7;
/// Height of a step's row.
const ROW_H: f32 = 22.0;

/// The icon and colour of a step's state.
fn state_look(state: TaskState, theme: &Theme) -> (Icon, Color) {
  let c = &theme.colors;
  match state {
    TaskState::Done => (Icon::CircleCheck, c.success),
    TaskState::InProgress => (Icon::CircleDot, pal().khaki),
    TaskState::Blocked => (Icon::OctagonAlert, c.error),
    TaskState::Open => (Icon::Circle, c.text_disabled),
  }
}

/// `2/5 done`.
fn progress(tasks: &[TaskItem]) -> String {
  let done = tasks.iter().filter(|t| t.state == TaskState::Done).count();
  format!("{done}/{} done", tasks.len())
}

/// The step worked on now: the model's own first, else a helper's.
pub(crate) fn current(tasks: &[TaskItem]) -> Option<&TaskItem> {
  let active = |t: &&TaskItem| t.state == TaskState::InProgress;
  tasks
    .iter()
    .filter(active)
    .find(|t| t.helper.is_none())
    .or_else(|| tasks.iter().find(active))
}

/// The first of `shown` steps: the current one stays in sight, with the
/// one done before it.
fn window(tasks: &[TaskItem], shown: usize) -> usize {
  if shown >= tasks.len() {
    return 0;
  }
  let focus = tasks
    .iter()
    .position(|t| t.state == TaskState::InProgress)
    .or_else(|| tasks.iter().position(|t| t.state != TaskState::Done))
    .unwrap_or(tasks.len() - 1);
  focus.saturating_sub(1).min(tasks.len() - shown)
}

/// What a step whose row was cut reports under the pointer: its
/// tooltip shows the whole step.
pub fn title_action(id: &str) -> String {
  format!("task-title:{id}")
}

/// The whole of step `id` of `tasks` (Markdown), for its tooltip.
pub fn whole(tasks: &[TaskItem], action: &str) -> Option<String> {
  let id = action.strip_prefix("task-title:")?;
  let t = tasks.iter().find(|t| t.id == id)?;
  let mut out = titles::plain_markdown(&t.title);
  if let Some(h) = &t.helper {
    out.push_str(&format!("  ·  helper {}", titles::plain_markdown(h)));
  }
  if let Some(n) = &t.note {
    out.push_str(&format!("\n\n{}", titles::plain_markdown(n)));
  }
  Some(out)
}

/// `label` in the middle of a row `height` high, in a free layout.
fn label_at(mut label: Widget, height: f32) -> Widget {
  if let Widget::Label { y, height: lh, .. } = &mut label {
    *y = ((height - *lh) * 0.5).max(0.0);
  }
  label
}

/// The card for the transcript on show, when it has a list.
pub fn card(app: &App) -> Option<Widget> {
  let tasks = app.model.shown().shown_tasks();
  if tasks.is_empty() {
    return None;
  }
  let theme = &app.theme;
  let c = &theme.colors;
  let side = if app.sidebar_shown() {
    app.settings.sidebar_width
  } else {
    0.0
  };
  let width =
    (app.size.x - side - super::editor_side_width(app) - 28.0).max(240.0);
  let open = !app.tasks_collapsed;
  let shown = tasks.len().min(MAX_ROWS);
  let mut head = Line::new()
    .icon(Icon::ListChecks, pal().khaki)
    .bold("Tasks", c.text, Fit::Keep)
    .add(
      &format!("  {}", progress(tasks)),
      c.text_secondary,
      Fit::Keep,
    );
  if open && tasks.len() > shown {
    head = head.add(
      &format!("  ·  {} more", tasks.len() - shown),
      c.text_disabled,
      Fit::Drop(0),
    );
  }
  if !open && let Some(t) = current(tasks) {
    head = head.add("  ·  ", c.text_disabled, Fit::Keep).add(
      &elide::first_line(&t.title),
      c.text,
      Fit::End(2),
    );
    if let Some(h) = &t.helper {
      head = head
        .add("  ", c.text, Fit::Keep)
        .icon(Icon::Bot, pal().lavender)
        .add(h, pal().lavender, Fit::End(1));
    }
  }
  let chevron = if open {
    Icon::ChevronDown
  } else {
    Icon::ChevronUp
  };
  let head_w = width - 24.0;
  // Cut to the room left of the chevron, keeping the colours.
  let head_label = head.fit(13.0, head_w - 40.0).rich.label(13.0);
  let mut header = ui::clickable_row(
    head_w,
    24.0,
    vec![
      (6.0, head_label),
      (head_w - 26.0, ui::icon(chevron, 14.0, c.text_secondary)),
    ],
    "tasks:toggle",
    false,
    theme,
  );
  ui::ease_hover_row(&mut header, app.hover("tasks:toggle"));
  let mut rows = vec![header];
  if open {
    let start = window(tasks, shown);
    for t in &tasks[start..start + shown] {
      rows.push(task_row(app, t, head_w));
    }
  }
  let mut card = ui::container(
    Layout {
      direction: Direction::Column,
      spacing: 2.0,
      align_items: Align::Stretch,
      ..Layout::default()
    },
    6.0,
    BoxStyle::fill(c.surface)
      .with_radius(10.0)
      .with_border(mix(c.border, pal().khaki, 0.15), 1.0),
    rows,
  );
  ui::set_id(&mut card, TASKS_ID);
  // The card slides up a little when a list first comes.
  let arrived = app.tween_from("tasks-in", 0.0, 1.0, motion::ARRIVE);
  app.effect(
    TASKS_ID,
    Effect::fade(arrived).shifted(0.0, (1.0 - arrived) * 10.0),
  );
  Some(card)
}

/// One step: its mark (a tick popping in once it is done), its title
/// (highlighted while in progress), the helper on it and its note.
fn task_row(app: &App, t: &TaskItem, width: f32) -> Widget {
  let theme = &app.theme;
  let c = &theme.colors;
  let (icon, color) = state_look(t.state, theme);
  // 0 to 1 (with an overshoot) right after the step was done.
  let pop = app
    .anim
    .borrow()
    .value(&format!("task-done:{}", t.id))
    .unwrap_or(1.0);
  let mut mark = ui::container(
    Layout {
      direction: Direction::Row,
      justify_content: Justify::Center,
      align_items: Align::Center,
      ..Layout::default()
    },
    0.0,
    BoxStyle::default(),
    vec![ui::icon(icon, 14.0 * (0.4 + 0.6 * pop), color)],
  );
  if let Widget::Container {
    width: w,
    height: h,
    ..
  } = &mut mark
  {
    *w = Some(18.0);
    *h = Some(ROW_H);
  }
  let tick_id = format!("task-tick:{}", t.id);
  ui::set_id(&mut mark, &tick_id);
  if t.state == TaskState::Done && pop < 1.0 {
    app.effect(&tick_id, Effect::fade(pop.clamp(0.0, 1.0)));
  }
  let title_color = match t.state {
    TaskState::Done => mix(c.text_secondary, c.text_disabled, pop * 0.5),
    TaskState::InProgress => c.text,
    TaskState::Blocked => mix(c.text, c.error, 0.3),
    TaskState::Open => c.text_secondary,
  };
  let title = elide::first_line(&t.title);
  let mut text = if t.state == TaskState::InProgress {
    Line::new().bold(&title, title_color, Fit::End(2))
  } else {
    Line::new().add(&title, title_color, Fit::End(2))
  };
  if let Some(h) = &t.helper {
    text = text
      .add("   ", c.text, Fit::Keep)
      .icon(Icon::Bot, pal().lavender)
      .add(h, pal().lavender, Fit::End(1));
  }
  if let Some(n) = &t.note {
    text = text.add(
      &format!("  —  {}", elide::first_line(n)),
      c.text_disabled,
      Fit::End(0),
    );
  }
  // Cut to the row, its colours kept; then the whole step on hover.
  let room = width - 40.0;
  let fitted = text.fit(13.0, room);
  let label = fitted.rich.label(13.0);
  let label = if fitted.cut {
    let mut spot = ui::container(
      Layout {
        direction: Direction::None,
        ..Layout::default()
      },
      0.0,
      BoxStyle::default(),
      vec![
        ui::hotspot(&title_action(&t.id), 0.0, 0.0, room, ROW_H, theme),
        label_at(label, ROW_H),
      ],
    );
    if let Widget::Container {
      width: w,
      height: h,
      ..
    } = &mut spot
    {
      *w = Some(room);
      *h = Some(ROW_H);
    }
    spot
  } else {
    label
  };
  let style = if t.state == TaskState::InProgress {
    BoxStyle::fill(mix(c.surface, pal().khaki, 0.025)).with_radius(6.0)
  } else {
    BoxStyle::default()
  };
  let mut row = ui::container(
    Layout {
      direction: Direction::Row,
      spacing: 6.0,
      align_items: Align::Center,
      ..Layout::default()
    },
    0.0,
    style,
    vec![mark, label],
  );
  if let Widget::Container {
    height, padding, ..
  } = &mut row
  {
    *height = Some(ROW_H);
    *padding = 2.0;
  }
  row
}
