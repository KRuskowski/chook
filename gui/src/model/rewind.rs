//! Undoing what turns changed: the Rewind dialog (`session/checkpoints`,
//! `session/rewind`), the "Undo changes" of a question, and `/init` from
//! the Instructions panel (`instructions/init`).

use chook_protocol::{
  CheckpointList, NoticeKind, RewindConflicts, RewindOutcome, RewindScope,
  Rewound, method,
};
use serde_json::{Value, json};

use super::{Dialog, Model, Pending, parse};

/// The Rewind dialog.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RewindView {
  /// `None` while `session/checkpoints` is on its way.
  pub list: Option<CheckpointList>,
  /// The question to go back to before (its turn).
  pub selected: Option<u64>,
  pub scope: RewindScope,
  /// What going back would do (a dry run), for the selection.
  pub plan: Option<Rewound>,
  /// A rewind that stopped at files changed elsewhere: the user picks.
  pub conflicts: Option<Rewound>,
  /// `session/rewind` is on its way.
  pub busy: bool,
}

impl RewindView {
  /// Whether the turns from the selected one on changed files.
  pub fn changes_files(&self) -> bool {
    let (Some(list), Some(turn)) = (&self.list, self.selected) else {
      return false;
    };
    list.unavailable.is_none()
      && list
        .turns
        .iter()
        .filter(|t| t.turn >= turn)
        .any(|t| !t.files.is_empty() || !t.merges.is_empty())
  }

  /// The scope a rewind of the selection takes: the conversation only
  /// when no files changed.
  pub fn effective_scope(&self) -> RewindScope {
    if self.changes_files() {
      self.scope
    } else {
      RewindScope::Conversation
    }
  }
}

/// What a `session/checkpoints` is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckpointsFor {
  /// The dialog's list.
  Dialog,
  /// The "Undo changes" buttons of the transcript's questions.
  Transcript,
}

impl Model {
  fn rewind_view(&mut self) -> Option<&mut RewindView> {
    match &mut self.dialog {
      Some(Dialog::Rewind(v)) => Some(v),
      _ => None,
    }
  }

  /// Opens the Rewind dialog, with the question `turn` chosen and
  /// `scope` (an "Undo changes": that turn's files).
  pub fn open_rewind(&mut self, turn: Option<u64>, scope: RewindScope) {
    if !self.ready() {
      return;
    }
    self.dialog = Some(Dialog::Rewind(Box::new(RewindView {
      selected: turn,
      scope,
      ..RewindView::default()
    })));
    self.request(
      method::SESSION_CHECKPOINTS,
      Value::Null,
      Pending::Checkpoints(CheckpointsFor::Dialog),
    );
  }

  /// Chooses the question to go back to before.
  pub fn rewind_select(&mut self, turn: u64) {
    if let Some(v) = self.rewind_view() {
      v.selected = Some(turn);
      v.conflicts = None;
    }
    self.rewind_preview();
  }

  pub fn rewind_scope(&mut self, scope: RewindScope) {
    if let Some(v) = self.rewind_view() {
      v.scope = scope;
      v.conflicts = None;
    }
    self.rewind_preview();
  }

  /// Asks what going back would do to the files.
  fn rewind_preview(&mut self) {
    let Some(v) = self.rewind_view() else { return };
    v.plan = None;
    let Some(turn) = v.selected else { return };
    if v.effective_scope() == RewindScope::Conversation {
      return;
    }
    self.request(
      method::SESSION_REWIND,
      json!({"turn": turn, "scope": "files", "dry_run": true}),
      Pending::Rewind(true),
    );
  }

  /// Goes back: with `conflicts` for files changed elsewhere since.
  pub fn rewind_go(&mut self, conflicts: RewindConflicts) {
    let Some(v) = self.rewind_view() else { return };
    let Some(turn) = v.selected else { return };
    if v.busy {
      return;
    }
    v.busy = true;
    let scope = v.effective_scope();
    self.request(
      method::SESSION_REWIND,
      json!({"turn": turn, "scope": scope, "conflicts": conflicts}),
      Pending::Rewind(false),
    );
  }

  /// Asks the server which questions' changes can still be undone, for
  /// the transcript's buttons.
  pub(super) fn refresh_changes(&mut self) {
    self.request(
      method::SESSION_CHECKPOINTS,
      Value::Null,
      Pending::Checkpoints(CheckpointsFor::Transcript),
    );
  }

  /// `/init`: the model proposes the project's `CHOOK.md`; the change
  /// comes as an approval in the transcript.
  pub fn init_instructions(&mut self) {
    if self.ready() {
      self.request(method::INSTRUCTIONS_INIT, Value::Null, Pending::Plain);
    }
  }

  /// A rewind happened (here or in another client): the transcript
  /// follows.
  pub(super) fn rewound(&mut self, r: &Rewound) {
    if r.conversation {
      self.main.clear_messages();
      self.mark_history_asked();
      self.request(method::SESSION_HISTORY, Value::Null, Pending::History);
    } else {
      self.refresh_changes();
    }
  }
}

/// A `session/checkpoints` or `session/rewind` answered.
pub(super) fn answered(m: &mut Model, pending: Pending, result: Value) {
  match pending {
    Pending::Checkpoints(CheckpointsFor::Dialog) => {
      let Ok(list) = parse::<CheckpointList>(result) else {
        return;
      };
      let Some(v) = m.rewind_view() else { return };
      if v.selected.is_none() {
        // The last question that changed files, else the last one.
        v.selected = list
          .turns
          .iter()
          .rev()
          .find(|t| !t.files.is_empty())
          .or(list.turns.last())
          .map(|t| t.turn);
      }
      v.list = Some(list);
      m.rewind_preview();
    }
    Pending::Checkpoints(CheckpointsFor::Transcript) => {
      if let Ok(list) = parse::<CheckpointList>(result) {
        let by_turn: Vec<(u64, u32)> = list
          .turns
          .iter()
          .map(|t| (t.turn, t.files.len() as u32))
          .collect();
        m.main.set_changes(&by_turn);
      }
    }
    Pending::Rewind(true) => {
      if let (Ok(plan), Some(v)) = (parse::<Rewound>(result), m.rewind_view())
        && v.selected == Some(plan.turn)
      {
        v.plan = Some(plan);
      }
    }
    Pending::Rewind(false) => {
      let Ok(r) = parse::<Rewound>(result) else {
        return;
      };
      if !r.applied && r.conflicts > 0 {
        if let Some(v) = m.rewind_view() {
          v.busy = false;
          v.conflicts = Some(r);
        }
        return;
      }
      m.dialog = None;
      let back = r
        .files
        .iter()
        .filter(|f| f.outcome == RewindOutcome::Done)
        .filter(|f| f.action != chook_protocol::RewindAction::Nothing)
        .count();
      if back > 0 {
        let what = if back == 1 {
          "1 file".to_string()
        } else {
          format!("{back} files")
        };
        m.notice(NoticeKind::Note, format!("Put back {what}."));
      }
      for f in r
        .files
        .iter()
        .filter(|f| f.outcome == RewindOutcome::Failed)
      {
        m.notice(
          NoticeKind::Warning,
          format!(
            "{}: not put back: {}",
            f.path,
            f.detail.as_deref().unwrap_or("failed")
          ),
        );
      }
      for n in &r.notices {
        m.notice(n.kind, n.text.clone());
      }
      if let Some(q) = &r.question {
        m.composer_refill = Some(q.clone());
      }
    }
    _ => {}
  }
}

pub(super) fn failed(m: &mut Model, pending: Pending, message: String) {
  if let (Pending::Rewind(false), Some(v)) = (&pending, m.rewind_view()) {
    v.busy = false;
  }
  m.notice(NoticeKind::Error, message);
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::transcript::Entry;
  use chook_protocol::Id;

  fn ready() -> Model {
    super::super::tests::ready(false)
  }

  fn answer(m: &mut Model, id: i64, result: Value) {
    m.line(&json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string());
  }

  fn event(m: &mut Model, v: Value) {
    m.line(
      &json!({"jsonrpc": "2.0", "method": "event", "params": v}).to_string(),
    );
  }

  /// The last request of `method` sent: its id and params.
  fn sent(m: &mut Model, method: &str) -> (i64, Value) {
    let out = m.take_outbox();
    let r = out
      .iter()
      .rev()
      .find(|r| r.method == method)
      .unwrap_or_else(|| panic!("no {method} in {out:?}"));
    let id = match r.id {
      Id::Number(n) => n,
      _ => 0,
    };
    (id, r.params.clone())
  }

  fn view(m: &Model) -> &RewindView {
    match &m.dialog {
      Some(Dialog::Rewind(v)) => v,
      other => panic!("no Rewind dialog: {other:?}"),
    }
  }

  fn list() -> Value {
    json!({"turns": [
      {"turn": 0, "number": 1, "question": "refactor",
       "files": [{"path": "src/a.rs", "change": "modified"},
                 {"path": "NOTES.md", "change": "deleted"}],
       "merges": [], "unrecorded": []},
      {"turn": 5, "number": 2, "question": "explain it",
       "files": [], "merges": [], "unrecorded": []}
    ], "bytes": 120, "limit": 1000})
  }

  #[test]
  fn a_question_that_changed_files_offers_to_undo_them() {
    let mut m = ready();
    event(&mut m, json!({"type": "user_message", "text": "refactor"}));
    event(
      &mut m,
      json!({"type": "checkpoint_recorded", "turn": 0,
             "files": ["src/a.rs", "NOTES.md"]}),
    );
    let user = m
      .main
      .items()
      .iter()
      .find_map(|i| match &i.entry {
        Entry::User { turn, changed, .. } => Some((*turn, *changed)),
        _ => None,
      })
      .unwrap();
    assert_eq!(user, (Some(0), 2));
    // A rewind elsewhere: the buttons follow the server.
    event(
      &mut m,
      json!({"type": "rewound", "turn": 0, "dry_run": false,
             "applied": true, "conversation": false, "messages": 4}),
    );
    let (id, _) = sent(&mut m, "session/checkpoints");
    let mut l = list();
    l["turns"][0]["files"] = json!([]);
    answer(&mut m, id, l);
    let changed = m.main.items().iter().find_map(|i| match &i.entry {
      Entry::User { changed, .. } => Some(*changed),
      _ => None,
    });
    assert_eq!(changed, Some(0));
  }

  #[test]
  fn undo_previews_the_files_asks_about_conflicts_and_rewinds() {
    let mut m = ready();
    m.open_rewind(Some(0), RewindScope::Files);
    let (id, _) = sent(&mut m, "session/checkpoints");
    answer(&mut m, id, list());
    let (id, dry) = sent(&mut m, "session/rewind");
    assert_eq!(dry["dry_run"], true);
    assert_eq!(dry["turn"], 0);
    answer(
      &mut m,
      id,
      json!({"turn": 0, "dry_run": true, "applied": false,
             "files": [{"path": "src/a.rs", "action": "restore",
                        "outcome": "done"}],
             "conflicts": 0, "conversation": false, "messages": 7}),
    );
    assert_eq!(view(&m).plan.as_ref().unwrap().files.len(), 1);
    m.rewind_go(RewindConflicts::Stop);
    let (id, go) = sent(&mut m, "session/rewind");
    assert_eq!(go["scope"], "files");
    assert_eq!(go["conflicts"], "stop");
    // Something else changed a file: the dialog stays and asks.
    answer(
      &mut m,
      id,
      json!({"turn": 0, "dry_run": false, "applied": false,
             "files": [{"path": "src/a.rs", "action": "restore",
                        "outcome": "conflict",
                        "detail": "changed by something else since"}],
             "conflicts": 1, "conversation": false, "messages": 7}),
    );
    assert!(view(&m).conflicts.is_some() && !view(&m).busy);
    m.rewind_go(RewindConflicts::Overwrite);
    let (id, go) = sent(&mut m, "session/rewind");
    assert_eq!(go["conflicts"], "overwrite");
    answer(
      &mut m,
      id,
      json!({"turn": 0, "dry_run": false, "applied": true,
             "files": [{"path": "src/a.rs", "action": "restore",
                        "outcome": "done"}],
             "conflicts": 1, "conversation": false, "messages": 7}),
    );
    assert!(m.dialog.is_none());
  }

  #[test]
  fn a_question_without_changes_takes_the_conversation_back() {
    let mut m = ready();
    m.open_rewind(None, RewindScope::Both);
    let (id, _) = sent(&mut m, "session/checkpoints");
    answer(&mut m, id, list());
    // The last question that changed files is chosen first.
    assert_eq!(view(&m).selected, Some(0));
    m.take_outbox();
    m.rewind_select(5);
    assert_eq!(view(&m).effective_scope(), RewindScope::Conversation);
    assert!(m.take_outbox().is_empty(), "no preview without files");
    m.rewind_go(RewindConflicts::Stop);
    let (id, go) = sent(&mut m, "session/rewind");
    assert_eq!(go["scope"], "conversation");
    answer(
      &mut m,
      id,
      json!({"turn": 5, "dry_run": false, "applied": true, "files": [],
             "conflicts": 0, "conversation": true,
             "question": "explain it", "messages": 5}),
    );
    assert_eq!(m.composer_refill.as_deref(), Some("explain it"));
    // The event reloads the transcript.
    event(
      &mut m,
      json!({"type": "rewound", "turn": 5, "dry_run": false,
             "applied": true, "conversation": true, "messages": 5}),
    );
    sent(&mut m, "session/history");
  }

  #[test]
  fn init_is_a_request_of_its_own() {
    let mut m = ready();
    m.init_instructions();
    sent(&mut m, "instructions/init");
  }
}
