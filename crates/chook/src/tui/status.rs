//! The status line under the input box.

use anstyle::Style;

use crate::chat::format_cost;
use crate::effort::Effort;
use crate::theme::{self, Theme};
use crate::ui::paint;
use crate::wrap;

/// Everything the status line shows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Status {
  pub model: String,
  /// The effort level in use; None for models without one.
  pub effort: Option<Effort>,
  pub provider: String,
  /// The permission mode: `chat`, `plan`, `ask`, `auto-edit`, `yolo`.
  pub mode: String,
  /// Helper agents queued or running; nothing is shown for 0.
  pub helpers: usize,
  /// Spend and budget of the key in dollars, from the last answer.
  pub spend: Option<f64>,
  pub budget: Option<f64>,
  /// What this session's answers cost so far, when the provider says.
  pub session_cost: Option<f64>,
  /// Poultry words: helpers are chicks.
  pub fun: bool,
  /// Tokens and time of the last answer (`last 211→108 · 1.5s`); the
  /// first thing left out when space is short.
  pub last: Option<String>,
  /// The context meter (`ctx 62%`) and the share of the window used.
  pub context: Option<(String, f64)>,
  /// The main agent is working on a turn.
  pub busy: bool,
  /// The helper whose view is open (`watching login`); shown first.
  pub viewing: Option<String>,
  /// Somebody waits for an approval: `login asks · Alt+1`.
  pub badge: Option<String>,
  /// The named project of the session (`chook -P NAME`).
  pub project: Option<String>,
  /// How many folders the session has (`3 folders` when more than one
  /// and no project names them).
  pub folders: usize,
  /// The model's task list, drawn above the box (not on this line).
  pub tasks: Vec<chook_protocol::TaskItem>,
}

/// One part of the line: the order in which it is left out when the line
/// is too long (lowest first), its colour, and its text.
struct Part {
  rank: u8,
  style: Style,
  text: String,
}

/// The colour of a mode, by how much it lets the model do: calm for chat
/// and plan, khaki for ask, lime for auto-edit, coral for yolo.
pub fn mode_style(mode: &str, t: &Theme) -> Style {
  match mode {
    "ask" => t.inline_code,
    "auto-edit" => t.diff_added,
    "yolo" => t.diff_removed.bold(),
    _ => t.list_marker,
  }
}

/// The colour of the budget by the share already spent: green below half,
/// khaki below 80 %, coral from there on.
pub fn budget_style(spend: f64, max: f64, t: &Theme) -> Style {
  let used = if max > 0.0 { spend / max } else { 1.0 };
  if used < 0.5 {
    t.diff_added
  } else if used < 0.8 {
    t.inline_code
  } else {
    t.diff_removed
  }
}

/// The colour of the context meter: calm below 60 %, khaki below 80 %,
/// coral from there on (compaction comes soon).
pub fn context_style(share: f64, t: &Theme) -> Style {
  if share < 0.6 {
    t.dim
  } else if share < 0.8 {
    t.inline_code
  } else {
    t.diff_removed
  }
}

impl Status {
  /// The parts in display order.
  fn parts(&self, t: &Theme) -> Vec<Part> {
    let part = |rank, style, text: String| Part { rank, style, text };
    let mut parts = Vec::new();
    if let Some(name) = &self.viewing {
      parts.push(part(12, t.heading.bold(), format!("watching {name}")));
    }
    if let Some(badge) = &self.badge {
      parts.push(part(11, t.inline_code.bold(), badge.clone()));
    }
    parts.push(part(10, t.heading, self.model.clone()));
    if let Some(e) = self.effort {
      parts.push(part(9, crate::theme::effort_style(e, t), e.meter()));
    }
    if !self.provider.is_empty() {
      parts.push(part(1, t.dim, self.provider.clone()));
    }
    if !self.mode.is_empty() {
      parts.push(part(8, mode_style(&self.mode, t), self.mode.clone()));
    }
    match &self.project {
      Some(name) => parts.push(part(6, t.list_marker, format!("▣ {name}"))),
      None if self.folders > 1 => {
        parts.push(part(5, t.list_marker, format!("{} folders", self.folders)))
      }
      None => {}
    }
    let helpers = match (self.helpers, self.fun) {
      (0, _) => None,
      (n, true) => Some(format!("chicks: {n}")),
      (1, false) => Some("1 helper running".to_string()),
      (n, false) => Some(format!("{n} helpers running")),
    };
    if let Some(text) = helpers {
      parts.push(part(7, t.list_marker, text));
    }
    if let (Some(spend), Some(max)) = (self.spend, self.budget) {
      parts.push(part(
        4,
        budget_style(spend, max, t),
        format!("{} of ${max:.2}", format_cost(spend)),
      ));
    }
    if let Some((text, share)) = &self.context {
      parts.push(part(5, context_style(*share, t), text.clone()));
    }
    if let Some(cost) = self.session_cost {
      let text = format!("session {}", format_cost(cost));
      parts.push(part(3, t.inline_code, text));
    }
    if let Some(last) = &self.last {
      parts.push(part(0, t.quote, last.clone()));
    }
    parts
  }

  /// The parts that fit in `width` columns: left out least important
  /// first; the last one left is cut with `…`.
  fn fitted(&self, width: usize, t: &Theme) -> Vec<Part> {
    let mut parts = self.parts(t);
    let plain = |parts: &[Part]| {
      parts
        .iter()
        .map(|p| p.text.as_str())
        .collect::<Vec<_>>()
        .join(" · ")
    };
    while parts.len() > 1 && wrap::width(&plain(&parts)) > width {
      let lowest = parts
        .iter()
        .enumerate()
        .min_by_key(|(_, p)| p.rank)
        .map(|(i, _)| i)
        .expect("more than one part");
      parts.remove(lowest);
    }
    if let [only] = parts.as_mut_slice() {
      only.text = wrap::truncate(&only.text, width);
    }
    parts
  }

  /// The status line in at most `width` columns, without colour.
  #[cfg(test)]
  pub fn line(&self, width: usize) -> String {
    self.styled(width, false)
  }

  /// The status line in at most `width` columns, each part in its colour
  /// when `colors`; the separators are dim.
  pub fn styled(&self, width: usize, colors: bool) -> String {
    let t = theme::current();
    let sep = paint(t.dim, " · ", colors);
    self
      .fitted(width, t)
      .iter()
      .map(|p| paint(p.style, &p.text, colors))
      .collect::<Vec<_>>()
      .join(&sep)
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use anstyle::Reset;

  fn full() -> Status {
    Status {
      model: "gemini".into(),
      effort: None,
      provider: "gateway".into(),
      mode: "ask".into(),
      helpers: 2,
      spend: Some(1.5),
      budget: Some(50.0),
      session_cost: Some(0.0042),
      fun: false,
      last: None,
      ..Status::default()
    }
  }

  #[test]
  fn everything_fits_on_a_wide_terminal() {
    assert_eq!(
      full().line(200),
      "gemini · gateway · ask · 2 helpers running · $1.50 of $50.00 · \
       session $0.00420"
    );
  }

  #[test]
  fn the_project_and_the_folders_are_shown() {
    let named = Status {
      project: Some("shop".into()),
      folders: 3,
      ..full()
    };
    assert_eq!(
      named.line(200),
      "gemini · gateway · ask · ▣ shop · 2 helpers running · $1.50 of \
       $50.00 · session $0.00420"
    );
    let adhoc = Status {
      folders: 2,
      ..full()
    };
    assert!(adhoc.line(200).contains("ask · 2 folders · 2 helpers"));
    assert!(!full().line(200).contains("folder"));
    // The project stays longer than the cost when space is short.
    let short = named.line(45);
    assert!(short.contains("▣ shop"), "{short}");
  }

  #[test]
  fn nothing_unknown_is_shown() {
    let s = Status {
      model: "m".into(),
      provider: "p".into(),
      mode: "chat".into(),
      ..Status::default()
    };
    assert_eq!(s.line(80), "m · p · chat");
    let s = Status {
      helpers: 1,
      mode: "auto-edit".into(),
      ..s
    };
    assert_eq!(s.line(80), "m · p · auto-edit · 1 helper running");
  }

  #[test]
  fn the_last_answer_goes_first() {
    let s = Status {
      model: "m".into(),
      mode: "chat".into(),
      last: Some("last 211→108 · 1.5s".into()),
      ..Status::default()
    };
    assert_eq!(s.line(80), "m · chat · last 211→108 · 1.5s");
    assert_eq!(s.line(20), "m · chat");
  }

  #[test]
  fn helpers_are_chicks_for_fun_and_no_eggs_are_counted() {
    let s = Status {
      model: "m".into(),
      mode: "chat".into(),
      helpers: 3,
      fun: true,
      ..Status::default()
    };
    assert_eq!(s.line(80), "m · chat · chicks: 3");
    let s = Status { fun: false, ..s };
    assert_eq!(s.line(80), "m · chat · 3 helpers running");
  }

  #[test]
  fn narrow_terminals_drop_the_least_important_parts() {
    // The provider goes first, then the session cost, then the budget;
    // the mode outlasts the helpers.
    assert_eq!(
      full().line(72),
      "gemini · ask · 2 helpers running · $1.50 of $50.00 · session $0.00420"
    );
    assert_eq!(
      full().line(53),
      "gemini · ask · 2 helpers running · $1.50 of $50.00"
    );
    assert_eq!(full().line(34), "gemini · ask · 2 helpers running");
    assert_eq!(full().line(27), "gemini · ask");
    assert_eq!(full().line(11), "gemini");
    let long = Status {
      model: "a-very-long-model-name".into(),
      ..Status::default()
    };
    assert_eq!(long.line(10), "a-very-lo…");
  }

  #[test]
  fn the_effort_meter_follows_the_model_and_stays_longest() {
    let s = Status {
      effort: Some(Effort::High),
      last: Some("last 1→2 · 1s".into()),
      ..full()
    };
    assert_eq!(
      s.line(200),
      "gemini · ▂▄▆ high · gateway · ask · 2 helpers running · $1.50 of \
       $50.00 · session $0.00420 · last 1→2 · 1s"
    );
    assert_eq!(s.line(30), "gemini · ▂▄▆ high · ask");
    assert_eq!(s.line(20), "gemini · ▂▄▆ high");
  }

  fn colour(style: Style, text: &str) -> String {
    format!("{style}{text}{Reset}")
  }

  #[test]
  fn parts_are_coloured_by_role() {
    let t = theme::current();
    let s = Status {
      effort: Some(Effort::XHigh),
      helpers: 1,
      fun: true,
      ..full()
    };
    let line = s.styled(200, true);
    assert!(line.contains(&colour(t.heading, "gemini")), "{line:?}");
    assert!(line.contains(&colour(t.ui.effort[3], "▂▄▆█ xhigh")));
    assert!(line.contains(&colour(t.dim, "gateway")));
    assert!(line.contains(&colour(t.inline_code, "ask")));
    assert!(line.contains(&colour(t.list_marker, "chicks: 1")));
    assert!(line.contains(&colour(t.diff_added, "$1.50 of $50.00")));
    assert!(line.contains(&colour(t.inline_code, "session $0.00420")));
    assert!(line.contains(&colour(t.dim, " · ")));
    // Colour never changes what is shown or how it is cut.
    for width in [12, 30, 60, 200] {
      assert_eq!(wrap::strip_ansi(&s.styled(width, true)), s.line(width));
    }
  }

  #[test]
  fn the_viewed_helper_and_a_waiting_approval_come_first_and_stay() {
    let t = theme::current();
    let s = Status {
      viewing: Some("login".into()),
      badge: Some("main asks · Alt+0".into()),
      last: Some("last 1→2 · 1s".into()),
      ..full()
    };
    assert_eq!(
      s.line(200),
      "watching login · main asks · Alt+0 · gemini · gateway · ask · 2 \
       helpers running · $1.50 of $50.00 · session $0.00420 · last 1→2 · 1s"
    );
    assert_eq!(s.line(40), "watching login · main asks · Alt+0");
    let line = s.styled(200, true);
    assert!(line.contains(&colour(t.heading.bold(), "watching login")));
    assert!(line.contains(&colour(t.inline_code.bold(), "main asks · Alt+0")));
    assert!(line.contains(&colour(t.quote, "last 1→2 · 1s")));
  }

  #[test]
  fn without_colour_there_are_no_escapes() {
    let s = Status {
      effort: Some(Effort::Max),
      ..full()
    };
    assert!(!s.styled(200, false).contains('\x1b'));
    assert_eq!(s.styled(200, false), s.line(200));
  }

  #[test]
  fn modes_are_coloured_by_risk() {
    let t = theme::current();
    assert_eq!(mode_style("chat", t), t.list_marker);
    assert_eq!(mode_style("plan", t), t.list_marker);
    assert_eq!(mode_style("ask", t), t.inline_code);
    assert_eq!(mode_style("auto-edit", t), t.diff_added);
    assert_eq!(mode_style("yolo", t), t.diff_removed.bold());
  }

  #[test]
  fn budget_colour_thresholds() {
    let t = theme::current();
    assert_eq!(budget_style(0.0, 10.0, t), t.diff_added);
    assert_eq!(budget_style(4.99, 10.0, t), t.diff_added);
    assert_eq!(budget_style(5.0, 10.0, t), t.inline_code);
    assert_eq!(budget_style(7.99, 10.0, t), t.inline_code);
    assert_eq!(budget_style(8.0, 10.0, t), t.diff_removed);
    assert_eq!(budget_style(12.0, 10.0, t), t.diff_removed);
    assert_eq!(
      budget_style(1.0, 0.0, t),
      t.diff_removed,
      "no budget at all"
    );
  }
}
