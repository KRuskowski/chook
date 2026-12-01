//! What the chat knows about its helper agents: one entry per helper of
//! the session, kept up to date by the engine's events. It feeds the
//! helper panel under the status line (state, what the helper does right
//! now, tokens, cost, time) and keeps a bounded buffer of each helper's
//! own events, which the helper's view replays when it is opened and then
//! follows as new ones arrive.
//!
//! The engine's event sink writes here from whatever thread it runs on;
//! the input box reads it while it waits for keys. Everything is behind
//! one mutex and every operation is short.

use std::collections::VecDeque;
use std::time::Instant;

use chook_protocol::{
  ApprovalRequest, Event, HelperQuestion, HelperReport, HelperState,
  NoticeKind, QuestionEnd, ReportKind,
};

/// Events kept per helper before older ones are compacted.
const MAX_EVENTS: usize = 3000;
/// The newest events are never compacted: the helper's view may not have
/// shown them yet.
const KEEP_FRESH: usize = 500;
/// Reports kept per helper.
const REPORTS_KEPT: usize = 5;

/// One helper of the session.
#[derive(Debug, Clone)]
pub struct Helper {
  pub workspace: String,
  /// The short name (`login`), else the workspace name.
  pub name: String,
  pub state: HelperState,
  pub model: Option<String>,
  /// What it does right now: `reading src/main.rs`, `writing`, ...
  pub activity: String,
  /// A silly verb for its current request (stays for the request).
  pub verb: &'static str,
  /// Prompt plus completion tokens of its turns so far, the running one
  /// up to its last request.
  pub tokens: u64,
  pub cost: Option<f64>,
  /// Tokens and cost of its finished turns.
  finished: (u64, Option<f64>),
  pub started: Instant,
  /// When it reached a final state.
  pub ended: Option<Instant>,
  /// An approval request it waits for.
  pub asking: Option<ApprovalRequest>,
  /// That request was put to the user already.
  pub asked: bool,
  /// The question it waits to have answered (`ask_orchestrator`).
  pub question: Option<HelperQuestion>,
  /// Its latest reports, oldest first.
  pub reports: VecDeque<HelperReport>,
  /// A warning or blocker the user has not looked at yet (its view
  /// clears it).
  pub warning: Option<HelperReport>,
  /// Its events, oldest first, each with a sequence number.
  events: VecDeque<(u64, Event)>,
  next_seq: u64,
  /// Events were dropped from the front of the buffer.
  pub trimmed: bool,
  requests: u64,
}

impl Helper {
  fn new(workspace: &str, name: &str, now: Instant) -> Helper {
    Helper {
      workspace: workspace.to_string(),
      name: name.to_string(),
      state: HelperState::Queued,
      model: None,
      activity: String::new(),
      verb: verb_for(workspace, 0),
      tokens: 0,
      cost: None,
      finished: (0, None),
      started: now,
      ended: None,
      asking: None,
      asked: false,
      question: None,
      reports: VecDeque::new(),
      warning: None,
      events: VecDeque::new(),
      next_seq: 1,
      trimmed: false,
      requests: 0,
    }
  }

  /// Still queued or running.
  pub fn active(&self) -> bool {
    matches!(
      self.state,
      HelperState::Created | HelperState::Queued | HelperState::Running
    )
  }

  /// How long it ran (so far).
  pub fn elapsed(&self, now: Instant) -> std::time::Duration {
    self
      .ended
      .unwrap_or(now)
      .saturating_duration_since(self.started)
  }

  /// The events after sequence number `seq` and the newest number; the
  /// flag says that events after `seq` were dropped (the view starts
  /// over).
  pub fn events_after(&self, seq: u64) -> (Vec<Event>, u64, bool) {
    let first = self.events.front().map_or(self.next_seq, |e| e.0);
    let lost = seq + 1 < first && self.trimmed;
    let new = self
      .events
      .iter()
      .filter(|(s, _)| *s > seq)
      .map(|(_, e)| e.clone())
      .collect();
    (new, self.next_seq - 1, lost)
  }

  /// The number of the newest event (0 before any).
  #[cfg(test)]
  pub fn last_seq(&self) -> u64 {
    self.next_seq - 1
  }

  fn push(&mut self, event: Event) {
    let seq = self.next_seq;
    self.next_seq += 1;
    self.events.push_back((seq, event));
    if self.events.len() > MAX_EVENTS {
      self.compact();
    }
  }

  /// Makes room: the older events get their answer and reasoning pieces
  /// joined (which shows the same text) and lose what only mattered while
  /// they happened; if that is not enough, the oldest go.
  fn compact(&mut self) {
    let old = self.events.len().saturating_sub(KEEP_FRESH);
    let mut kept: VecDeque<(u64, Event)> = VecDeque::new();
    for (i, (seq, event)) in self.events.drain(..).enumerate() {
      if i >= old {
        kept.push_back((seq, event));
        continue;
      }
      if matches!(event, Event::ToolPreparing { .. }) {
        continue;
      }
      match (kept.back_mut(), event) {
        (
          Some((last, Event::AssistantDelta { text: a })),
          Event::AssistantDelta { text: b },
        ) => {
          a.push_str(&b);
          *last = seq;
        }
        (
          Some((last, Event::ReasoningDelta { text: a })),
          Event::ReasoningDelta { text: b },
        ) => {
          a.push_str(&b);
          *last = seq;
        }
        (_, event) => kept.push_back((seq, event)),
      }
    }
    while kept.len() > MAX_EVENTS - KEEP_FRESH / 2 {
      kept.pop_front();
      self.trimmed = true;
    }
    self.events = kept;
  }
}

/// A verb for a helper's `n`-th request: the same every time for the
/// same helper and request, so redrawing never changes it, and without
/// using up the spinner's own sequence of verbs (see `CHOOK_SEED`).
fn verb_for(workspace: &str, n: u64) -> &'static str {
  let mut h: u64 = 0xcbf2_9ce4_8422_2325;
  for b in workspace.bytes().chain(n.to_le_bytes()) {
    h ^= u64::from(b);
    h = h.wrapping_mul(0x0100_0000_01b3);
  }
  crate::verbs::VERBS[(h % crate::verbs::VERBS.len() as u64) as usize]
}

/// The helpers of this session, in the order they were started.
#[derive(Debug, Default)]
pub struct Book {
  helpers: Vec<Helper>,
  /// The main agent waits for an approval.
  pub main_asking: bool,
  /// Goes up with every change, so a view can tell it is behind.
  pub version: u64,
}

impl Book {
  pub fn helpers(&self) -> &[Helper] {
    &self.helpers
  }

  pub fn is_empty(&self) -> bool {
    self.helpers.is_empty()
  }

  #[cfg(test)]
  pub fn len(&self) -> usize {
    self.helpers.len()
  }

  pub fn get(&self, workspace: &str) -> Option<&Helper> {
    self.helpers.iter().find(|h| h.workspace == workspace)
  }

  fn get_mut(&mut self, workspace: &str) -> Option<&mut Helper> {
    self.helpers.iter_mut().find(|h| h.workspace == workspace)
  }

  /// The position of a helper, by workspace or by name.
  pub fn position(&self, name: &str) -> Option<usize> {
    self
      .helpers
      .iter()
      .position(|h| h.workspace == name || h.name == name)
  }

  /// The workspace a name (short or workspace) stands for.
  pub fn resolve(&self, name: &str) -> Option<String> {
    self
      .position(name)
      .map(|i| self.helpers[i].workspace.clone())
  }

  fn entry(
    &mut self,
    workspace: &str,
    name: &str,
    now: Instant,
  ) -> &mut Helper {
    let i = match self.helpers.iter().position(|h| h.workspace == workspace) {
      Some(i) => i,
      None => {
        self.helpers.push(Helper::new(workspace, name, now));
        self.helpers.len() - 1
      }
    };
    let h = &mut self.helpers[i];
    if h.name != name && !name.is_empty() {
      h.name = name.to_string();
    }
    h
  }

  /// A `helper_update`: queued, started, finished or renamed.
  pub fn update(
    &mut self,
    name: &str,
    workspace: &str,
    state: HelperState,
    model: Option<&str>,
    now: Instant,
  ) {
    self.version += 1;
    let h = self.entry(workspace, name, now);
    if h.state == HelperState::Queued && state == HelperState::Running {
      h.started = now;
    }
    h.state = state;
    if model.is_some() {
      h.model = model.map(str::to_string);
    }
    if h.active() {
      h.ended = None;
    } else {
      h.ended.get_or_insert(now);
      h.asking = None;
      h.question = None;
      h.activity.clear();
    }
  }

  /// A `helper_question`: it waits for an answer (again, when passed on
  /// to the user). Its view says so too.
  pub fn question(&mut self, name: &str, workspace: &str, q: HelperQuestion) {
    self.version += 1;
    let h = self.entry(workspace, name, Instant::now());
    let text = if q.escalated {
      format!("asks you: {}", q.question)
    } else {
      format!("asks the orchestrator: {}", q.question)
    };
    h.question = Some(q);
    h.push(Event::Notice {
      kind: NoticeKind::Note,
      text,
    });
  }

  /// A `helper_question_resolved`.
  pub fn question_resolved(
    &mut self,
    name: &str,
    workspace: &str,
    id: u64,
    by: QuestionEnd,
    answer: Option<&str>,
  ) {
    self.version += 1;
    let h = self.entry(workspace, name, Instant::now());
    if h.question.as_ref().is_some_and(|q| q.id == id) {
      h.question = None;
    }
    let text = match (by, answer) {
      (QuestionEnd::Orchestrator, Some(a)) => {
        format!("the orchestrator answered: {a}")
      }
      (QuestionEnd::User, Some(a)) => format!("you answered: {a}"),
      (QuestionEnd::Timeout, _) => "no answer in time; it decides".into(),
      _ => "it stopped waiting for an answer".into(),
    };
    h.push(Event::Notice {
      kind: NoticeKind::Note,
      text,
    });
  }

  /// A `helper_report`; a warning or blocker marks the helper until its
  /// view is opened.
  pub fn report(&mut self, name: &str, workspace: &str, r: HelperReport) {
    self.version += 1;
    let h = self.entry(workspace, name, Instant::now());
    let kind = if r.kind.wakes() {
      NoticeKind::Warning
    } else {
      NoticeKind::Note
    };
    h.push(Event::Notice {
      kind,
      text: format!("report ({}): {}", r.kind.name(), r.text),
    });
    if r.kind.wakes() {
      h.warning = Some(r.clone());
    } else if r.kind == ReportKind::DoneEarly {
      h.warning = None;
    }
    h.reports.push_back(r);
    while h.reports.len() > REPORTS_KEPT {
      h.reports.pop_front();
    }
  }

  /// The user looked at the helper: its warning is seen.
  pub fn seen(&mut self, workspace: &str) {
    if let Some(h) = self.get_mut(workspace)
      && h.warning.take().is_some()
    {
      self.version += 1;
    }
  }

  /// The helper that waits for an answer from the user, if any.
  pub fn asks_user(&self) -> Option<&Helper> {
    self
      .helpers
      .iter()
      .find(|h| h.question.as_ref().is_some_and(|q| q.escalated))
  }

  /// One of a helper's own events.
  pub fn event(&mut self, name: &str, workspace: &str, event: Event) {
    let now = Instant::now();
    self.version += 1;
    let h = self.entry(workspace, name, now);
    match &event {
      Event::RequestStarted { model } => {
        h.requests += 1;
        h.verb = verb_for(workspace, h.requests);
        h.model = Some(model.clone());
        h.activity = String::new();
        if h.state == HelperState::Queued {
          h.state = HelperState::Running;
          h.started = now;
        }
      }
      Event::ReasoningDelta { .. } => h.activity = "thinking".into(),
      Event::AssistantDelta { .. } => h.activity = "writing".into(),
      Event::ToolPreparing { name } => {
        h.activity = format!("preparing {name}");
      }
      Event::ToolStarted { label, .. } => h.activity = label.clone(),
      Event::ApprovalRequested(r) => {
        h.asking = Some(r.clone());
        h.asked = false;
      }
      Event::ApprovalResolved { id, .. } => {
        if h.asking.as_ref().is_some_and(|r| r.id == *id) {
          h.asking = None;
          h.asked = false;
        }
      }
      // Its answer so far, after each request.
      Event::UsageUpdated(u) => {
        if let Some(turn) = &u.turn {
          (h.tokens, h.cost) = plus(h.finished, turn);
        }
      }
      Event::TurnFinished(s) => {
        h.finished = plus(h.finished, &s.usage);
        (h.tokens, h.cost) = h.finished;
        h.activity = "waiting for its next message".into();
      }
      _ => {}
    }
    h.push(event);
  }

  /// A helper's workspace was deleted.
  pub fn remove(&mut self, workspace: &str) {
    self.version += 1;
    self.helpers.retain(|h| h.workspace != workspace);
  }

  /// A helper got a new short name.
  pub fn rename(&mut self, workspace: &str, name: &str) {
    self.version += 1;
    if let Some(h) = self.get_mut(workspace) {
      h.name = name.to_string();
    }
  }

  /// A helper was merged (the engine does not report that as an event).
  pub fn merged(&mut self, workspace: &str) {
    self.version += 1;
    if let Some(h) = self.get_mut(workspace) {
      h.state = HelperState::Merged;
    }
  }

  /// The first helper with an approval request the user has not been
  /// asked about yet.
  pub fn unasked(&self) -> Option<&Helper> {
    self.helpers.iter().find(|h| h.asking.is_some() && !h.asked)
  }

  /// The first helper that waits for an approval.
  pub fn asking(&self) -> Option<(usize, &Helper)> {
    self
      .helpers
      .iter()
      .enumerate()
      .find(|(_, h)| h.asking.is_some())
  }

  /// Marks a helper's request as put to the user.
  pub fn mark_asked(&mut self, workspace: &str) {
    if let Some(h) = self.get_mut(workspace) {
      h.asked = true;
    }
  }

  /// Helpers queued or running.
  pub fn running(&self) -> usize {
    self.helpers.iter().filter(|h| h.active()).count()
  }
}

/// Tokens and cost with those of `u` added.
fn plus(
  (tokens, cost): (u64, Option<f64>),
  u: &chook_protocol::Usage,
) -> (u64, Option<f64>) {
  let tokens =
    tokens + u.prompt_tokens.unwrap_or(0) + u.completion_tokens.unwrap_or(0);
  let cost = match (cost, u.cost) {
    (Some(a), Some(b)) => Some(a + b),
    (a, b) => a.or(b),
  };
  (tokens, cost)
}

#[cfg(test)]
mod tests {
  use super::*;
  use chook_protocol::{Decision, TurnOutcome, TurnSummary, Usage};

  fn delta(text: &str) -> Event {
    Event::AssistantDelta { text: text.into() }
  }

  fn book_with_login() -> Book {
    let mut b = Book::default();
    let now = Instant::now();
    b.update("login", "app-login", HelperState::Running, Some("m"), now);
    b
  }

  #[test]
  fn updates_and_events_fill_the_entry() {
    let mut b = book_with_login();
    assert_eq!(b.len(), 1);
    b.event(
      "login",
      "app-login",
      Event::ToolStarted {
        id: "t1".into(),
        tool: "read_file".into(),
        label: "reading src/a.rs".into(),
        step: false,
      },
    );
    let h = b.get("app-login").unwrap();
    assert_eq!(h.activity, "reading src/a.rs");
    assert_eq!(h.name, "login");
    b.event(
      "login",
      "app-login",
      Event::TurnFinished(TurnSummary {
        outcome: TurnOutcome::Answer,
        model: "m".into(),
        usage: Usage {
          prompt_tokens: Some(1000),
          completion_tokens: Some(234),
          cost: Some(0.002),
          ..Usage::default()
        },
        budget: Default::default(),
        interrupted: false,
        added: true,
        nothing: false,
        returned: None,
        retry: false,
        max_rounds: 30,
        error: None,
        limit: None,
        summarized: false,
      }),
    );
    let h = b.get("app-login").unwrap();
    assert_eq!(h.tokens, 1234);
    assert_eq!(h.cost, Some(0.002));
    b.update(
      "login",
      "app-login",
      HelperState::Done,
      None,
      Instant::now(),
    );
    let h = b.get("app-login").unwrap();
    assert!(!h.active());
    assert!(h.ended.is_some());
    assert_eq!(h.model.as_deref(), Some("m"));
    assert_eq!(b.resolve("login").as_deref(), Some("app-login"));
    assert_eq!(b.resolve("app-login").as_deref(), Some("app-login"));
  }

  fn so_far(prompt: u64, completion: u64, cost: f64) -> Event {
    let turn = Usage {
      prompt_tokens: Some(prompt),
      completion_tokens: Some(completion),
      cost: Some(cost),
      ..Usage::default()
    };
    Event::UsageUpdated(Box::new(chook_protocol::UsageUpdate {
      source: chook_protocol::UsageSource::Answer,
      request: Usage::default(),
      turn: Some(turn),
      session_cost: Some(cost),
      helpers_cost: None,
      context: Default::default(),
      budget: Default::default(),
    }))
  }

  #[test]
  fn a_helpers_tokens_and_cost_move_with_each_request() {
    let mut b = book_with_login();
    b.event("login", "app-login", so_far(100, 10, 0.001));
    let h = b.get("app-login").unwrap();
    assert_eq!((h.tokens, h.cost), (110, Some(0.001)));
    b.event("login", "app-login", so_far(300, 30, 0.003));
    let h = b.get("app-login").unwrap();
    assert_eq!((h.tokens, h.cost), (330, Some(0.003)));
    // The end of the turn settles it, without counting it twice.
    b.event(
      "login",
      "app-login",
      Event::TurnFinished(TurnSummary {
        outcome: TurnOutcome::Answer,
        model: "m".into(),
        usage: Usage {
          prompt_tokens: Some(300),
          completion_tokens: Some(30),
          cost: Some(0.003),
          ..Usage::default()
        },
        budget: Default::default(),
        interrupted: false,
        added: true,
        nothing: false,
        returned: None,
        retry: false,
        max_rounds: 30,
        error: None,
        limit: None,
        summarized: false,
      }),
    );
    let h = b.get("app-login").unwrap();
    assert_eq!((h.tokens, h.cost), (330, Some(0.003)));
    // The next turn adds to it.
    b.event("login", "app-login", so_far(50, 5, 0.0005));
    let h = b.get("app-login").unwrap();
    assert_eq!(h.tokens, 385);
    assert!((h.cost.unwrap() - 0.0035).abs() < 1e-12);
  }

  #[test]
  fn the_buffer_replays_and_follows() {
    let mut b = book_with_login();
    b.event("login", "app-login", delta("Hel"));
    b.event("login", "app-login", delta("lo"));
    let h = b.get("app-login").unwrap();
    let (all, seq, lost) = h.events_after(0);
    assert_eq!(all, [delta("Hel"), delta("lo")]);
    assert_eq!(seq, 2);
    assert!(!lost);
    b.event("login", "app-login", delta("!"));
    let (new, seq, _) = b.get("app-login").unwrap().events_after(seq);
    assert_eq!(new, [delta("!")]);
    assert_eq!(seq, 3);
    let (none, same, _) = b.get("app-login").unwrap().events_after(seq);
    assert!(none.is_empty());
    assert_eq!(same, 3);
  }

  #[test]
  fn the_buffer_is_bounded_and_keeps_the_text() {
    let mut b = book_with_login();
    let n = MAX_EVENTS * 2;
    for i in 0..n {
      b.event("login", "app-login", delta(&format!("{} ", i % 10)));
    }
    let h = b.get("app-login").unwrap();
    assert!(h.events.len() <= MAX_EVENTS, "{}", h.events.len());
    let (all, seq, _) = h.events_after(0);
    assert_eq!(seq, n as u64);
    let text: String = all
      .iter()
      .map(|e| match e {
        Event::AssistantDelta { text } => text.as_str(),
        _ => "",
      })
      .collect();
    // Joined, not lost: every piece is still there.
    assert_eq!(text.len(), n * 2);
    assert!(!h.trimmed);
    // The newest ones are untouched pieces.
    assert_eq!(all.last(), Some(&delta(&format!("{} ", (n - 1) % 10))));
  }

  #[test]
  fn many_other_events_drop_the_oldest() {
    let mut b = book_with_login();
    for i in 0..MAX_EVENTS * 2 {
      b.event(
        "login",
        "app-login",
        Event::Notice {
          kind: chook_protocol::NoticeKind::Note,
          text: format!("n{i}"),
        },
      );
    }
    let h = b.get("app-login").unwrap();
    assert!(h.events.len() <= MAX_EVENTS);
    assert!(h.trimmed);
    // A view that saw nothing yet starts over without the dropped ones.
    let (_, _, lost) = h.events_after(0);
    assert!(lost);
    let (_, _, lost) = h.events_after(h.last_seq() - 1);
    assert!(!lost);
  }

  #[test]
  fn approvals_are_tracked_until_answered() {
    let mut b = book_with_login();
    let request = ApprovalRequest {
      id: 7,
      title: "edit_file README.md".into(),
      summary: String::new(),
      diff: String::new(),
      verb: "apply?".into(),
      class: "edit".into(),
      target: "edit of README.md".into(),
      answers: vec![Decision::Yes, Decision::No],
      session_rule: None,
      permanent_rule: None,
      permanent_file: None,
      choices: Vec::new(),
      unconfined: false,
    };
    b.event("login", "app-login", Event::ApprovalRequested(request));
    assert_eq!(b.unasked().unwrap().workspace, "app-login");
    b.mark_asked("app-login");
    assert!(b.unasked().is_none());
    assert_eq!(b.asking().unwrap().0, 0);
    b.event(
      "login",
      "app-login",
      Event::ApprovalResolved {
        id: 7,
        decision: Decision::Yes,
      },
    );
    assert!(b.asking().is_none());
  }

  #[test]
  fn questions_and_reports_mark_the_helper_and_show_in_its_view() {
    let mut b = book_with_login();
    let q = HelperQuestion {
      id: 3,
      question: "cents or euros?".into(),
      options: vec!["cents".into()],
      escalated: false,
      note: None,
    };
    b.question("login", "app-login", q.clone());
    assert_eq!(b.get("app-login").unwrap().question.as_ref(), Some(&q));
    assert!(b.asks_user().is_none());
    b.question(
      "login",
      "app-login",
      HelperQuestion {
        escalated: true,
        ..q.clone()
      },
    );
    assert_eq!(b.asks_user().unwrap().workspace, "app-login");
    b.question_resolved(
      "login",
      "app-login",
      3,
      QuestionEnd::User,
      Some("cents"),
    );
    assert!(b.get("app-login").unwrap().question.is_none());
    let warn = HelperReport {
      kind: ReportKind::Warning,
      text: "lib.rs has no tests".into(),
      at: 0,
    };
    b.report("login", "app-login", warn.clone());
    assert_eq!(b.get("app-login").unwrap().warning.as_ref(), Some(&warn));
    b.seen("app-login");
    assert!(b.get("app-login").unwrap().warning.is_none());
    let (events, _, _) = b.get("app-login").unwrap().events_after(0);
    let notes: Vec<String> = events
      .iter()
      .filter_map(|e| match e {
        Event::Notice { text, .. } => Some(text.clone()),
        _ => None,
      })
      .collect();
    assert_eq!(
      notes,
      [
        "asks the orchestrator: cents or euros?",
        "asks you: cents or euros?",
        "you answered: cents",
        "report (warning): lib.rs has no tests",
      ]
    );
  }

  #[test]
  fn rename_merge_and_remove() {
    let mut b = book_with_login();
    b.rename("app-login", "auth");
    assert_eq!(b.get("app-login").unwrap().name, "auth");
    assert_eq!(b.position("auth"), Some(0));
    b.merged("app-login");
    assert_eq!(b.get("app-login").unwrap().state, HelperState::Merged);
    b.remove("app-login");
    assert!(b.is_empty());
  }

  #[test]
  fn verbs_stay_put_per_request() {
    assert_eq!(verb_for("a", 1), verb_for("a", 1));
    let several: std::collections::HashSet<_> =
      (0..20).map(|n| verb_for("a", n)).collect();
    assert!(several.len() > 5);
  }
}
