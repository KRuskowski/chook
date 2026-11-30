//! The context window: the meter of the status line, its popover with
//! what fills the window (`session/context`) and "Compact now"
//! (`session/compact`), and the divider a compaction leaves in the
//! transcript (placed with the help of `session/history`).

use chook_protocol::{
  Compacted, ContextReport, ContextStatus, History, method,
};
use serde_json::{Value, json};

use super::{Dialog, Model, Pending, parse};

/// The context popover.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ContextView {
  /// `None` while `session/context` is on its way (or failed: `error`).
  pub report: Option<ContextReport>,
  /// Why `session/context` failed.
  pub error: Option<String>,
  /// `session/compact` is on its way.
  pub compacting: bool,
  /// What the last "Compact now" came to: a line, or why not.
  pub result: Option<Result<String, String>>,
}

/// How full the window is, for the status line: (`ctx 62%`, the share
/// used) or (`ctx 41k`, 0) when the window is unknown; none before
/// anything was sent.
pub fn meter(c: &ContextStatus) -> Option<(String, f64)> {
  if c.used == 0 {
    return None;
  }
  match c.window.filter(|&w| w > 0) {
    Some(w) => {
      let share = c.used as f64 / w as f64;
      Some((format!("ctx {:.0}%", (share * 100.0).min(999.0)), share))
    }
    None => Some((format!("ctx {}", short(c.used)), 0.0)),
  }
}

/// `950`, `4.2k`, `38k`, `1M`.
pub fn short(n: u64) -> String {
  let unit = |x: f64, suffix: &str| {
    if x < 10.0 {
      let text = format!("{x:.1}");
      format!("{}{suffix}", text.strip_suffix(".0").unwrap_or(&text))
    } else {
      format!("{x:.0}{suffix}")
    }
  };
  match n {
    n if n < 1_000 => n.to_string(),
    n if n < 999_500 => unit(n as f64 / 1_000.0, "k"),
    n => unit(n as f64 / 1_000_000.0, "M"),
  }
}

/// The line for what a compaction did, e.g. `62k → 18k tokens · 34
/// messages summarized · 3 old outputs cut down`.
pub fn compacted_line(c: &Compacted) -> String {
  let mut parts = vec![format!(
    "{} → {} tokens",
    short(c.tokens_before),
    short(c.tokens_after)
  )];
  let plural = |n: u64, one: &str, many: &str| {
    format!("{n} {}", if n == 1 { one } else { many })
  };
  if c.summarized > 0 {
    parts.push(format!(
      "{} summarized",
      plural(c.summarized, "message", "messages")
    ));
  }
  if c.elided > 0 {
    parts.push(format!(
      "{} cut down",
      plural(c.elided, "old output", "old outputs")
    ));
  }
  parts.join(" · ")
}

impl Model {
  /// The context popover: asks what fills the window.
  pub fn open_context(&mut self) {
    self.dialog = Some(Dialog::Context(Box::default()));
    self.request(method::SESSION_CONTEXT, Value::Null, Pending::Context);
  }

  /// "Compact now" in the popover. Once at a time.
  pub fn compact_now(&mut self) {
    let Some(Dialog::Context(view)) = &mut self.dialog else {
      return;
    };
    if view.compacting {
      return;
    }
    view.compacting = true;
    view.result = None;
    self.request(method::SESSION_COMPACT, json!({}), Pending::Compact);
  }

  /// A compaction happened: the transcript gets its divider once the
  /// history says where it goes.
  pub(super) fn compacted(&mut self, c: Compacted) {
    if c.summary.is_some() {
      self.request(
        method::SESSION_HISTORY,
        Value::Null,
        Pending::Divider(Box::new(c)),
      );
    }
  }
}

pub(super) fn answered(m: &mut Model, pending: Pending, result: Value) {
  match pending {
    Pending::Context => {
      let report = parse::<ContextReport>(result);
      if let Some(Dialog::Context(view)) = &mut m.dialog {
        match report {
          Ok(r) => {
            view.report = Some(r);
            view.error = None;
          }
          Err(e) => view.error = Some(e.to_string()),
        }
      }
    }
    Pending::Compact => {
      let done = parse::<Compacted>(result);
      if let Some(Dialog::Context(view)) = &mut m.dialog {
        view.compacting = false;
        view.result = Some(match &done {
          Ok(c) => Ok(compacted_line(c)),
          Err(e) => Err(e.to_string()),
        });
        // The breakdown after it.
        m.request(method::SESSION_CONTEXT, Value::Null, Pending::Context);
      }
    }
    Pending::Divider(c) => {
      if let Ok(h) = parse::<History>(result) {
        m.main.insert_summary(&h.messages, &c);
      }
    }
    _ => {}
  }
}

pub(super) fn failed(m: &mut Model, pending: Pending, message: String) {
  // No breakdown: the popover says why instead of counting on.
  if matches!(pending, Pending::Context) {
    if let Some(Dialog::Context(view)) = &mut m.dialog {
      view.error = Some(message);
    }
    return;
  }
  // No divider: nothing to say.
  if !matches!(pending, Pending::Compact) {
    return;
  }
  match &mut m.dialog {
    Some(Dialog::Context(view)) => {
      view.compacting = false;
      view.result = Some(Err(message));
    }
    _ => m.notice(chook_protocol::NoticeKind::Warning, message),
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::transcript::Entry;
  use chook_protocol::Request;

  fn init_line() -> String {
    json!({"jsonrpc": "2.0", "id": 1, "result": {
      "protocol_version": 1, "server_version": "0.1.0",
      "capabilities": {"approvals": true, "helpers": false,
                       "reasoning": false},
      "models": [{"id": "big", "levels": [], "current": true,
                  "context": 1000000}],
      "status": {"model": "big", "provider": "work", "mode": "ask",
                 "tools": true, "busy": false, "helpers": [],
                 "context": {"window": 1000000, "used": 620000,
                             "reported": true, "auto_compact": true,
                             "threshold": 0.8, "compactions": 0}},
      "sandbox": {"root": "/p", "locked": true, "lock": "on",
                  "helpers": false}
    }})
    .to_string()
  }

  fn event(v: Value) -> String {
    json!({"jsonrpc": "2.0", "method": "event", "params": v}).to_string()
  }

  fn answer(id: i64, result: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string()
  }

  fn ready() -> Model {
    let mut m = Model::new();
    m.take_outbox();
    m.line(&init_line());
    m.take_outbox();
    m
  }

  fn ids(out: &[Request]) -> Vec<(i64, &str)> {
    out
      .iter()
      .map(|r| match r.id {
        chook_protocol::Id::Number(n) => (n, r.method.as_str()),
        _ => (0, r.method.as_str()),
      })
      .collect()
  }

  fn kinds(m: &Model) -> Vec<&'static str> {
    m.main
      .items()
      .iter()
      .map(|i| match &i.entry {
        Entry::User { .. } => "user",
        Entry::Assistant { .. } => "assistant",
        Entry::Summary { .. } => "summary",
        Entry::Compacting => "compacting",
        Entry::Recalled { .. } => "recalled",
        Entry::Session { .. } => "session",
        _ => "other",
      })
      .collect()
  }

  #[test]
  fn the_meter_shows_the_share_of_the_window() {
    let m = ready();
    let c = m.status.as_ref().unwrap().context.as_ref().unwrap();
    assert_eq!(meter(c), Some(("ctx 62%".to_string(), 0.62)));
    let unknown = ContextStatus {
      window: None,
      used: 41_200,
      ..ContextStatus::default()
    };
    assert_eq!(meter(&unknown), Some(("ctx 41k".to_string(), 0.0)));
    assert_eq!(meter(&ContextStatus::default()), None, "nothing sent yet");
    assert_eq!(short(1_048_576), "1M");
    assert_eq!(short(4_200), "4.2k");
    assert_eq!(short(950), "950");
  }

  #[test]
  fn the_popover_asks_for_the_breakdown_and_compacts() {
    let mut m = ready();
    m.open_context();
    let out = m.take_outbox();
    assert_eq!(ids(&out), [(2, "session/context")]);
    m.line(&answer(
      2,
      json!({"model": "big", "window": 1000000, "used": 620000,
        "reported": true,
        "parts": [{"name": "tools", "tokens": 4000},
                  {"name": "messages", "tokens": 600000}],
        "compactions": 0, "auto_compact": true, "threshold": 0.8,
        "auto_recall": true}),
    ));
    let Some(Dialog::Context(view)) = &m.dialog else {
      panic!("{:?}", m.dialog);
    };
    assert_eq!(view.report.as_ref().unwrap().parts.len(), 2);
    m.compact_now();
    // Once: a second click while it runs sends nothing.
    m.compact_now();
    let out = m.take_outbox();
    assert_eq!(ids(&out), [(3, "session/compact")]);
    assert_eq!(out[0].params, json!({}));
    m.line(&answer(
      3,
      json!({"reason": "manual", "tokens_before": 620000,
        "tokens_after": 41000, "summarized": 34, "elided": 3, "at": 40,
        "archived": 120, "summary": "## Goals"}),
    ));
    let Some(Dialog::Context(view)) = &m.dialog else {
      panic!();
    };
    assert!(!view.compacting);
    assert_eq!(
      view.result,
      Some(Ok(
        "620k → 41k tokens · 34 messages summarized · 3 old outputs cut down"
          .to_string()
      ))
    );
    // And the breakdown again.
    assert_eq!(ids(&m.take_outbox()), [(4, "session/context")]);
  }

  #[test]
  fn nothing_to_compact_is_said_in_the_popover() {
    let mut m = ready();
    m.open_context();
    m.compact_now();
    m.take_outbox();
    m.line(
      &json!({"jsonrpc": "2.0", "id": 3, "error": {"code": -32000,
        "message": "nothing to compact yet: the conversation has no \
                    earlier questions"}})
      .to_string(),
    );
    let Some(Dialog::Context(view)) = &m.dialog else {
      panic!();
    };
    assert!(!view.compacting);
    assert!(
      matches!(&view.result, Some(Err(e)) if e.starts_with("nothing to"))
    );
    assert!(m.take_notices().is_empty(), "no toast besides");
  }

  fn history(n_questions: usize) -> Value {
    let mut messages = Vec::new();
    for q in 0..n_questions {
      messages.push(json!({"role": "user", "text": format!("q{q}")}));
      messages.push(json!({"role": "assistant", "text": format!("a{q}")}));
    }
    json!({"messages": messages})
  }

  #[test]
  fn a_compaction_leaves_a_divider_before_the_first_kept_question() {
    let mut m = ready();
    m.line(&event(json!({"type": "session_started", "resumed": false,
      "messages": 0})));
    for q in 0..3 {
      m.line(&event(
        json!({"type": "user_message", "text": format!("q{q}")}),
      ));
      m.line(&event(json!({"type": "request_started", "model": "big"})));
      m.line(&event(
        json!({"type": "assistant_delta", "text": format!("a{q}")}),
      ));
      m.line(&event(
        json!({"type": "request_finished", "interrupted": false}),
      ));
    }
    m.line(&event(
      json!({"type": "compaction_started", "reason": "auto"}),
    ));
    assert_eq!(kinds(&m).last(), Some(&"compacting"));
    m.line(&event(
      json!({"type": "context_compacted", "reason": "auto",
      "tokens_before": 9000, "tokens_after": 2000, "summarized": 4,
      "elided": 0, "at": 4, "archived": 6, "summary": "## Goals\n- q"}),
    ));
    assert!(!kinds(&m).contains(&"compacting"), "the line goes");
    let out = m.take_outbox();
    assert_eq!(ids(&out), [(2, "session/history")]);
    m.line(&answer(2, history(3)));
    assert_eq!(
      kinds(&m),
      [
        "session",
        "user",
        "assistant",
        "user",
        "assistant",
        "summary",
        "user",
        "assistant"
      ]
    );
    // Folded; a click shows the summary.
    let id = m
      .main
      .items()
      .iter()
      .find(|i| matches!(i.entry, Entry::Summary { .. }))
      .map(|i| i.id)
      .unwrap();
    m.main.toggle_summary(id);
    assert!(m.main.items().iter().any(|i| matches!(
      &i.entry,
      Entry::Summary { open: true, summary, .. } if summary == "## Goals\n- q"
    )));
  }

  #[test]
  fn a_resumed_conversation_shows_its_dividers_and_recalls() {
    let mut m = ready();
    m.line(&event(json!({"type": "session_started", "id": "c1",
      "resumed": true, "messages": 6})));
    let out = m.take_outbox();
    assert_eq!(ids(&out), [(2, "session/history")]);
    let mut h = history(3);
    h["messages"][4]["recalled"] = json!([1, 2]);
    h["compactions"] = json!([{"at": 4, "summary": "## Goals",
      "reason": "manual", "created": "2026-11-29T10:00:00+01:00",
      "tokens_before": 9000, "tokens_after": 2000}]);
    m.line(&answer(2, h));
    assert_eq!(
      kinds(&m),
      [
        "session",
        "user",
        "assistant",
        "user",
        "assistant",
        "summary",
        "user",
        "recalled",
        "assistant"
      ]
    );
  }

  #[test]
  fn recalled_passages_show_under_the_question() {
    let mut m = ready();
    m.line(&event(
      json!({"type": "user_message", "text": "which port?"}),
    ));
    m.line(&event(json!({"type": "context_recalled", "passages": 2,
      "messages": [12, 40]})));
    assert_eq!(kinds(&m), ["user", "recalled"]);
    assert!(matches!(
      &m.main.items()[1].entry,
      Entry::Recalled { passages: 2, messages, .. } if messages == &[12, 40]
    ));
    // From an earlier conversation: its title.
    m.line(&event(json!({"type": "context_recalled", "passages": 1,
      "messages": [], "conversations": [{"id": "c1",
      "title": "Set up staging", "messages": [3]}]})));
    assert!(matches!(
      &m.main.items()[2].entry,
      Entry::Recalled { conversations, .. }
        if conversations == &["Set up staging".to_string()]
    ));
  }

  #[test]
  fn the_compacting_line_goes_with_the_turn() {
    let mut m = ready();
    m.line(&event(json!({"type": "user_message", "text": "q"})));
    m.line(&event(
      json!({"type": "compaction_started", "reason": "overflow"}),
    ));
    m.line(&event(json!({"type": "turn_finished", "outcome": "error",
      "model": "big", "usage": {"elapsed_ms": 5}, "interrupted": false,
      "added": false, "nothing": false, "retry": false, "max_rounds": 30,
      "error": "too long"})));
    assert!(!kinds(&m).contains(&"compacting"));
  }

  fn error(id: i64, message: &str) -> String {
    json!({"jsonrpc": "2.0", "id": id,
           "error": {"code": -32000, "message": message}})
    .to_string()
  }

  fn view(m: &Model) -> &ContextView {
    match &m.dialog {
      Some(Dialog::Context(view)) => view,
      other => panic!("{other:?}"),
    }
  }

  #[test]
  fn the_popover_says_why_it_has_no_breakdown_and_asks_again_when_reopened() {
    let mut m = ready();
    m.open_context();
    assert_eq!(ids(&m.take_outbox()), [(2, "session/context")]);
    m.line(&error(2, "the session has ended"));
    assert_eq!(view(&m).error.as_deref(), Some("the session has ended"));
    assert!(view(&m).report.is_none());
    // Closed and opened again: asked again, and the answer shows.
    m.dialog = None;
    m.open_context();
    assert_eq!(ids(&m.take_outbox()), [(3, "session/context")]);
    assert_eq!(view(&m).error, None);
    m.line(&answer(
      3,
      json!({"model": "big", "used": 5000, "parts": [],
        "auto_compact": true, "threshold": 0.8, "auto_recall": true,
        "during_turn": true}),
    ));
    let report = view(&m).report.as_ref().expect("the breakdown");
    assert!(report.during_turn);
    // An answer that is no report is an error too, not a spinner.
    m.dialog = None;
    m.open_context();
    m.take_outbox();
    m.line(&answer(4, json!({"nonsense": 1})));
    assert!(view(&m).error.is_some());
  }

  #[test]
  fn a_compaction_that_waits_for_the_turn_says_so() {
    let mut m = ready();
    m.open_context();
    m.take_outbox();
    m.compact_now();
    assert_eq!(ids(&m.take_outbox()), [(3, "session/compact")]);
    assert!(!m.waits_for_turn("session/compact"));
    m.line(&event(json!({"type": "request_waiting", "id": 3,
                         "method": "session/compact"})));
    assert!(m.waits_for_turn("session/compact"));
    let notices = m.take_notices();
    assert!(
      notices.iter().any(|(_, t)| t.contains("after this turn")),
      "{notices:?}"
    );
    m.line(&answer(
      3,
      json!({"reason": "manual", "tokens_before": 620000,
        "tokens_after": 41000, "summarized": 34, "elided": 3, "at": 40,
        "archived": 120, "summary": "## Goals"}),
    ));
    assert!(!m.waits_for_turn("session/compact"));
    // A late notice for an answered request changes nothing.
    m.line(&event(json!({"type": "request_waiting", "id": 3,
                         "method": "session/compact"})));
    assert!(!m.waits_for_turn("session/compact"));
  }
}
