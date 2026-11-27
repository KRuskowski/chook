//! The status line under the input box.

use crate::chat::format_cost;
use crate::wrap;

/// What the model may do in this session.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Mode {
  /// No file tools.
  #[default]
  Chat,
  /// Agent mode, switched off with `/agent off`.
  AgentOff,
  /// Agent mode; every change is shown and needs a yes.
  Asks,
  /// Agent mode with `--yes`, or after answering `a`.
  AutoApprove,
  /// Agent mode with `--read-only`.
  ReadOnly,
}

impl Mode {
  pub fn label(self) -> &'static str {
    match self {
      Mode::Chat => "chat",
      Mode::AgentOff => "agent off",
      Mode::Asks => "agent · asks before edits",
      Mode::AutoApprove => "agent · auto-approve",
      Mode::ReadOnly => "agent · read-only",
    }
  }
}

/// Everything the status line shows.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Status {
  pub model: String,
  pub provider: String,
  pub mode: Mode,
  /// Helper agents queued or running; nothing is shown for 0.
  pub helpers: usize,
  /// Spend and budget of the key in dollars, from the last answer.
  pub spend: Option<f64>,
  pub budget: Option<f64>,
  /// What this session's answers cost so far, when the provider says.
  pub session_cost: Option<f64>,
  /// Answers today (eggs laid); shown only with `fun`.
  pub eggs: Option<u64>,
  /// Poultry words: helpers are chicks.
  pub fun: bool,
  /// Tokens and time of the last answer (`last 211→108 · 1.5s`); the
  /// first thing left out when space is short.
  pub last: Option<String>,
}

impl Status {
  /// The parts in display order, each with the order in which they are
  /// left out when the line is too long (lowest first).
  fn parts(&self) -> Vec<(u8, String)> {
    let mut parts = vec![(9, self.model.clone())];
    if !self.provider.is_empty() {
      parts.push((1, self.provider.clone()));
    }
    parts.push((6, self.mode.label().to_string()));
    match (self.helpers, self.fun) {
      (0, _) => {}
      (n, true) => parts.push((7, format!("chicks: {n}"))),
      (1, false) => parts.push((7, "1 helper running".to_string())),
      (n, false) => parts.push((7, format!("{n} helpers running"))),
    }
    if let (Some(spend), Some(max)) = (self.spend, self.budget) {
      parts.push((4, format!("{} of ${max:.2}", format_cost(spend))));
    }
    if let Some(cost) = self.session_cost {
      parts.push((3, format!("session {}", format_cost(cost))));
    }
    if let Some(n) = self.eggs.filter(|_| self.fun) {
      parts.push((2, format!("eggs laid: {n}")));
    }
    if let Some(last) = &self.last {
      parts.push((0, last.clone()));
    }
    parts
  }

  /// The status line in at most `width` columns: parts are left out,
  /// least important first, and what is left is cut with `…`.
  pub fn line(&self, width: usize) -> String {
    let mut parts = self.parts();
    let join = |parts: &[(u8, String)]| {
      parts
        .iter()
        .map(|(_, p)| p.as_str())
        .collect::<Vec<_>>()
        .join(" · ")
    };
    while parts.len() > 1 && wrap::width(&join(&parts)) > width {
      let lowest = parts
        .iter()
        .enumerate()
        .min_by_key(|(_, (rank, _))| *rank)
        .map(|(i, _)| i)
        .expect("more than one part");
      parts.remove(lowest);
    }
    wrap::truncate(&join(&parts), width)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn full() -> Status {
    Status {
      model: "gemini".into(),
      provider: "gateway".into(),
      mode: Mode::Asks,
      helpers: 2,
      spend: Some(1.5),
      budget: Some(50.0),
      session_cost: Some(0.0042),
      eggs: None,
      fun: false,
      last: None,
    }
  }

  #[test]
  fn everything_fits_on_a_wide_terminal() {
    assert_eq!(
      full().line(200),
      "gemini · gateway · agent · asks before edits · 2 helpers running · \
       $1.50 of $50.00 · session $0.00420"
    );
  }

  #[test]
  fn nothing_unknown_is_shown() {
    let s = Status {
      model: "m".into(),
      provider: "p".into(),
      ..Status::default()
    };
    assert_eq!(s.line(80), "m · p · chat");
    let s = Status {
      helpers: 1,
      mode: Mode::AutoApprove,
      ..s
    };
    assert_eq!(
      s.line(80),
      "m · p · agent · auto-approve · 1 helper running"
    );
  }

  #[test]
  fn the_last_answer_goes_first() {
    let s = Status {
      model: "m".into(),
      last: Some("last 211→108 · 1.5s".into()),
      ..Status::default()
    };
    assert_eq!(s.line(80), "m · chat · last 211→108 · 1.5s");
    assert_eq!(s.line(20), "m · chat");
  }

  #[test]
  fn helpers_are_chicks_and_answers_eggs_for_fun() {
    let s = Status {
      model: "m".into(),
      helpers: 3,
      eggs: Some(7),
      fun: true,
      ..Status::default()
    };
    assert_eq!(s.line(80), "m · chat · chicks: 3 · eggs laid: 7");
    let s = Status { fun: false, ..s };
    assert_eq!(s.line(80), "m · chat · 3 helpers running");
  }

  #[test]
  fn narrow_terminals_drop_the_least_important_parts() {
    // The provider goes first, then the session cost, then the budget.
    assert_eq!(
      full().line(91),
      "gemini · agent · asks before edits · 2 helpers running · $1.50 of \
       $50.00 · session $0.00420"
    );
    assert_eq!(
      full().line(72),
      "gemini · agent · asks before edits · 2 helpers running · $1.50 of \
       $50.00"
    );
    assert_eq!(
      full().line(56),
      "gemini · agent · asks before edits · 2 helpers running"
    );
    assert_eq!(full().line(30), "gemini · 2 helpers running");
    assert_eq!(full().line(12), "gemini");
    let long = Status {
      model: "a-very-long-model-name".into(),
      ..Status::default()
    };
    assert_eq!(long.line(10), "a-very-lo…");
  }
}
