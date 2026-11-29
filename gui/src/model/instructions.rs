//! The Instructions panel's state: the instruction files (`CHOOK.md`)
//! that apply to the session (`instructions/list`), the one on show with
//! its revision (`instructions/read`), drafts of the others, and what a
//! save answered (`instructions/write`): saved, or a conflict with the
//! text the file has now. The text being edited lives in the app's
//! field ([`crate::app::App::instr_text`]); what the app should put there
//! comes out of [`Model::instructions_take_fill`].

use std::collections::HashMap;

use chook_protocol::{
  InstructionFileInfo, InstructionsList, InstructionsText, InstructionsWritten,
  NoticeKind, method,
};
use serde_json::json;

use super::{Dialog, Model, Pending, parse};

/// The Instructions panel.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct InstructionsView {
  /// `None` while `instructions/list` is on its way.
  pub list: Option<InstructionsList>,
  /// The id of the file on show (`global`, `CHOOK.md`, ...).
  pub selected: String,
  /// The file on show, once `instructions/read` answered.
  pub doc: Option<InstructionsDoc>,
  /// Unsaved texts of files not on show, by id.
  pub drafts: HashMap<String, String>,
  /// The rendered Markdown instead of the text field.
  pub preview: bool,
  /// A save found the file changed elsewhere.
  pub conflict: Option<InstructionsConflict>,
  /// `instructions/write` is on its way.
  pub saving: bool,
  /// Why the file on show cannot be edited (a failed read).
  pub error: Option<String>,
  /// The text the app's field should take next (a file was read, a save
  /// was reloaded or reverted).
  fill: Option<String>,
}

/// The file on show.
#[derive(Debug, Clone, PartialEq)]
pub struct InstructionsDoc {
  pub file: InstructionFileInfo,
  /// What a save is based on.
  pub revision: String,
  /// The text as it is on disk (as read, or as last saved).
  pub saved: String,
}

/// What a save found: the file changed elsewhere since it was read.
#[derive(Debug, Clone, PartialEq)]
pub struct InstructionsConflict {
  /// The file's revision now: overwriting writes over this one.
  pub revision: String,
  /// The text the file has now.
  pub current: String,
}

impl InstructionsView {
  /// The listed file `id`.
  pub fn file(&self, id: &str) -> Option<&InstructionFileInfo> {
    self
      .list
      .as_ref()
      .and_then(|l| l.files.iter().find(|f| f.id == id))
  }

  /// Most bytes a file may have.
  pub fn limit(&self) -> u64 {
    self.list.as_ref().map_or(32 * 1024, |l| l.limit)
  }

  /// `text` differs from the file on show as it is on disk.
  pub fn dirty(&self, text: &str) -> bool {
    self.doc.as_ref().is_some_and(|d| d.saved != text)
  }
}

impl Model {
  fn instructions_view(&mut self) -> Option<&mut InstructionsView> {
    match &mut self.dialog {
      Some(Dialog::Instructions(v)) => Some(v),
      _ => None,
    }
  }

  /// The Instructions panel, if it is open.
  pub fn instructions(&self) -> Option<&InstructionsView> {
    match &self.dialog {
      Some(Dialog::Instructions(v)) => Some(v),
      _ => None,
    }
  }

  /// Opens the Instructions panel (or refreshes it) and asks for the
  /// files. The file on show stays, as do drafts.
  pub fn open_instructions(&mut self) {
    if !self.ready() {
      return;
    }
    let view = match self.dialog.take() {
      Some(Dialog::Instructions(v)) => *v,
      _ => self
        .instructions_closed
        .take()
        .map(|v| *v)
        .unwrap_or_default(),
    };
    self.dialog = Some(Dialog::Instructions(Box::new(view)));
    self.request(
      method::INSTRUCTIONS_LIST,
      json!({}),
      Pending::InstructionsList,
    );
  }

  /// `instructions/list` answered.
  pub(super) fn instructions_listed(&mut self, list: InstructionsList) {
    let Some(v) = self.instructions_view() else {
      return;
    };
    let keep = list.files.iter().any(|f| f.id == v.selected);
    if !keep {
      // The user's own file first, else the first that can be edited.
      v.selected = list
        .files
        .iter()
        .find(|f| f.editable)
        .or(list.files.first())
        .map(|f| f.id.clone())
        .unwrap_or_default();
      v.doc = None;
    }
    let read = v.doc.is_none() && !v.selected.is_empty();
    let id = v.selected.clone();
    v.list = Some(list);
    if read {
      self.instructions_read(&id);
    }
  }

  fn instructions_read(&mut self, id: &str) {
    if let Some(v) = self.instructions_view() {
      v.error = None;
      v.conflict = None;
    }
    self.request(
      method::INSTRUCTIONS_READ,
      json!({"file": id}),
      Pending::InstructionsRead(id.to_string()),
    );
  }

  /// `instructions/read` answered for `id`.
  pub(super) fn instructions_text(&mut self, id: &str, text: InstructionsText) {
    let Some(v) = self.instructions_view() else {
      return;
    };
    if v.selected != id {
      return;
    }
    let shown = v.drafts.remove(id).unwrap_or_else(|| text.text.clone());
    v.doc = Some(InstructionsDoc {
      file: text.file,
      revision: text.revision,
      saved: text.text,
    });
    v.fill = Some(shown);
  }

  /// `instructions/read` failed for `id`.
  pub(super) fn instructions_unreadable(&mut self, id: &str, why: String) {
    if let Some(v) = self.instructions_view()
      && v.selected == id
    {
      v.doc = None;
      v.error = Some(why);
      v.fill = Some(String::new());
    }
  }

  /// Shows file `id`; `text` is what the field holds for the file on
  /// show now, kept as its draft when it is not saved.
  pub fn instructions_select(&mut self, id: &str, text: &str) {
    let Some(v) = self.instructions_view() else {
      return;
    };
    if v.selected == id || v.file(id).is_none() {
      return;
    }
    if v.dirty(text) {
      let old = v.selected.clone();
      v.drafts.insert(old, text.to_string());
    }
    v.selected = id.to_string();
    v.doc = None;
    v.preview = false;
    self.instructions_read(id);
  }

  /// Saves `text` to the file on show, over the revision it was read at
  /// (or, after a conflict, over the one found then: `overwrite`).
  /// Returns false when there is nothing to save or it is too long.
  pub fn instructions_save(&mut self, text: &str, overwrite: bool) -> bool {
    let Some(v) = self.instructions_view() else {
      return false;
    };
    let Some(doc) = &v.doc else {
      return false;
    };
    if v.saving || !doc.file.editable {
      return false;
    }
    if text.len() as u64 > v.limit() {
      let limit = v.limit();
      self.notice(
        NoticeKind::Warning,
        format!(
          "the instructions are too long: {} bytes, at most {limit}",
          text.len()
        ),
      );
      return false;
    }
    let revision = match (&v.conflict, overwrite) {
      (Some(c), true) => c.revision.clone(),
      (Some(_), false) => return false,
      (None, _) => doc.revision.clone(),
    };
    let id = v.selected.clone();
    v.saving = true;
    self.request(
      method::INSTRUCTIONS_WRITE,
      json!({"file": id, "text": text, "revision": revision}),
      Pending::InstructionsWrite(id, text.to_string()),
    );
    true
  }

  /// `instructions/write` answered.
  pub(super) fn instructions_written(
    &mut self,
    id: &str,
    text: String,
    done: InstructionsWritten,
  ) {
    let mut note = None;
    if let Some(v) = self.instructions_view() {
      v.saving = false;
      if v.selected == id {
        if done.saved {
          v.conflict = None;
          v.doc = Some(InstructionsDoc {
            file: done.file.clone(),
            revision: done.revision.clone(),
            saved: text,
          });
          note = done.note.clone();
        } else {
          v.conflict = Some(InstructionsConflict {
            revision: done.revision.clone(),
            current: done.current.clone().unwrap_or_default(),
          });
        }
      }
    }
    if let Some(n) = note {
      self.notice(NoticeKind::Note, n);
    }
    if done.saved {
      // The list's sizes and marks follow.
      self.request(
        method::INSTRUCTIONS_LIST,
        json!({}),
        Pending::InstructionsList,
      );
    }
  }

  /// `instructions/write` failed.
  pub(super) fn instructions_not_written(&mut self, message: String) {
    if let Some(v) = self.instructions_view() {
      v.saving = false;
    }
    self.notice(NoticeKind::Error, message);
  }

  /// After a conflict: takes the file as it is now, dropping the edits.
  pub fn instructions_reload(&mut self) {
    let Some(v) = self.instructions_view() else {
      return;
    };
    let (Some(c), Some(doc)) = (v.conflict.take(), v.doc.as_mut()) else {
      return;
    };
    doc.revision = c.revision;
    doc.saved = c.current.clone();
    v.fill = Some(c.current);
  }

  /// Back to the text on disk.
  pub fn instructions_revert(&mut self) {
    let Some(v) = self.instructions_view() else {
      return;
    };
    if let Some(doc) = &v.doc {
      v.fill = Some(doc.saved.clone());
    }
  }

  /// Switches between the text field and the rendered Markdown.
  pub fn instructions_toggle_preview(&mut self) {
    if let Some(v) = self.instructions_view() {
      v.preview = !v.preview;
    }
  }

  /// The text the app's field should take now, if any.
  pub fn instructions_take_fill(&mut self) -> Option<String> {
    self.instructions_view().and_then(|v| v.fill.take())
  }
}

/// Routes the answers of the Instructions panel's requests.
pub(super) fn answered(
  m: &mut Model,
  pending: &Pending,
  result: serde_json::Value,
) {
  match pending {
    Pending::InstructionsList => {
      if let Ok(list) = parse::<InstructionsList>(result) {
        m.instructions_listed(list);
      }
    }
    Pending::InstructionsRead(id) => match parse::<InstructionsText>(result) {
      Ok(t) => m.instructions_text(id, t),
      Err(e) => m.instructions_unreadable(id, format!("{e}")),
    },
    Pending::InstructionsWrite(id, text) => {
      match parse::<InstructionsWritten>(result) {
        Ok(done) => m.instructions_written(id, text.clone(), done),
        Err(e) => m.instructions_not_written(format!("{e}")),
      }
    }
    _ => {}
  }
}

/// Routes their errors.
pub(super) fn failed(m: &mut Model, pending: &Pending, message: String) {
  match pending {
    Pending::InstructionsList => {
      // Shown in the panel: no instruction files in a plain chat, say.
      if let Some(v) = m.instructions_view() {
        v.list = Some(InstructionsList::default());
        v.error = Some(message);
      }
    }
    Pending::InstructionsRead(id) => m.instructions_unreadable(id, message),
    Pending::InstructionsWrite(..) => m.instructions_not_written(message),
    _ => {}
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use chook_protocol::{Id, Request};
  use serde_json::Value;

  fn ready() -> Model {
    let mut m = Model::new();
    m.take_outbox();
    m.line(
      &json!({"jsonrpc": "2.0", "id": 1, "result": {
        "protocol_version": 1, "server_version": "0.1.0",
        "capabilities": {"approvals": true, "helpers": false,
                         "reasoning": false},
        "models": [],
        "status": {"model": "m", "provider": "p", "mode": "ask",
                   "tools": true, "busy": false, "helpers": []},
        "sandbox": {"root": "/p", "locked": true, "lock": "Landlock",
                    "helpers": false}}})
      .to_string(),
    );
    m.take_outbox();
    m
  }

  fn file(id: &str, scope: &str, author: &str, exists: bool) -> Value {
    json!({"id": id, "scope": scope, "author": author,
           "path": if id == "global" { "~/.config/chook/CHOOK.md" } else { id },
           "exists": exists, "size": 18, "loaded": exists,
           "editable": true, "not_editable": null})
  }

  fn list() -> Value {
    json!({"files": [
      file("global", "global", "user", true),
      file("CHOOK.md", "project", "repository", false),
      file("src/CHOOK.md", "folder", "repository", true)],
      "enabled": true, "off": null, "limit": 32768})
  }

  /// Answers the last request in the outbox with `result`.
  fn answer(m: &mut Model, out: &[Request], result: Value) {
    let Id::Number(id) = out.last().unwrap().id.clone() else {
      panic!("not a number id");
    };
    m.line(&json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string());
  }

  fn opened() -> Model {
    let mut m = ready();
    m.open_instructions();
    let out = m.take_outbox();
    assert_eq!(out[0].method, "instructions/list");
    answer(&mut m, &out, list());
    let out = m.take_outbox();
    assert_eq!(out[0].method, "instructions/read");
    assert_eq!(out[0].params, json!({"file": "global"}));
    answer(
      &mut m,
      &out,
      json!({"file": file("global", "global", "user", true),
             "text": "Answer in German.\n", "revision": "r1"}),
    );
    m
  }

  #[test]
  fn opening_lists_the_files_and_reads_the_users_own() {
    let mut m = opened();
    assert_eq!(
      m.instructions_take_fill().as_deref(),
      Some("Answer in German.\n")
    );
    let v = m.instructions().unwrap();
    assert_eq!(v.selected, "global");
    assert!(!v.dirty("Answer in German.\n"));
    assert!(v.dirty("Answer in Dutch.\n"));
    assert_eq!(v.list.as_ref().unwrap().files.len(), 3);
  }

  #[test]
  fn saving_sends_the_revision_and_takes_the_new_one() {
    let mut m = opened();
    m.instructions_take_fill();
    assert!(m.instructions_save("Answer in Dutch.\n", false));
    let out = m.take_outbox();
    assert_eq!(out[0].method, "instructions/write");
    assert_eq!(
      out[0].params,
      json!({"file": "global", "text": "Answer in Dutch.\n",
             "revision": "r1"})
    );
    assert!(m.instructions().unwrap().saving);
    // A second save waits for the first.
    assert!(!m.instructions_save("x", false));
    answer(
      &mut m,
      &out,
      json!({"saved": true, "file": file("global", "global", "user", true),
             "revision": "r2", "current": null,
             "note": "Saved. chook follows it from your next message."}),
    );
    let v = m.instructions().unwrap();
    assert!(!v.saving);
    assert!(!v.dirty("Answer in Dutch.\n"));
    assert_eq!(v.doc.as_ref().unwrap().revision, "r2");
    let notices = m.take_notices();
    assert!(notices[0].1.contains("next message"), "{notices:?}");
    // The list follows (sizes, marks).
    assert_eq!(m.take_outbox()[0].method, "instructions/list");
  }

  #[test]
  fn a_conflict_offers_reload_and_overwrite() {
    let mut m = opened();
    m.instructions_take_fill();
    m.instructions_save("Mine.\n", false);
    let out = m.take_outbox();
    answer(
      &mut m,
      &out,
      json!({"saved": false, "file": file("global", "global", "user", true),
             "revision": "r9", "current": "Theirs.\n", "note": null}),
    );
    let c = m.instructions().unwrap().conflict.clone().unwrap();
    assert_eq!(c.current, "Theirs.\n");
    // A plain save does nothing now; overwriting writes over theirs.
    assert!(!m.instructions_save("Mine.\n", false));
    assert!(m.instructions_save("Mine.\n", true));
    let out = m.take_outbox();
    assert_eq!(out[0].params["revision"], "r9");
    answer(
      &mut m,
      &out,
      json!({"saved": false, "file": file("global", "global", "user", true),
             "revision": "r10", "current": "Theirs again.\n", "note": null}),
    );
    // Reloading takes theirs and drops the conflict.
    m.instructions_reload();
    assert_eq!(
      m.instructions_take_fill().as_deref(),
      Some("Theirs again.\n")
    );
    let v = m.instructions().unwrap();
    assert!(v.conflict.is_none());
    assert_eq!(v.doc.as_ref().unwrap().revision, "r10");
    assert!(!v.dirty("Theirs again.\n"));
  }

  #[test]
  fn switching_files_keeps_unsaved_text_as_a_draft() {
    let mut m = opened();
    m.instructions_take_fill();
    m.instructions_select("CHOOK.md", "Answer in Dutch.\n");
    let out = m.take_outbox();
    assert_eq!(out[0].params, json!({"file": "CHOOK.md"}));
    answer(
      &mut m,
      &out,
      json!({"file": file("CHOOK.md", "project", "repository", false),
             "text": "", "revision": "r0"}),
    );
    assert_eq!(m.instructions_take_fill().as_deref(), Some(""));
    assert!(m.instructions().unwrap().drafts.contains_key("global"));
    // Back: the draft, not the file.
    m.instructions_select("global", "");
    let out = m.take_outbox();
    answer(
      &mut m,
      &out,
      json!({"file": file("global", "global", "user", true),
             "text": "Answer in German.\n", "revision": "r1"}),
    );
    assert_eq!(
      m.instructions_take_fill().as_deref(),
      Some("Answer in Dutch.\n")
    );
    assert!(m.instructions().unwrap().dirty("Answer in Dutch.\n"));
  }

  #[test]
  fn closing_keeps_the_panel_for_next_time() {
    let mut m = opened();
    m.instructions_take_fill();
    m.close_dialog();
    assert!(m.instructions().is_none());
    m.open_instructions();
    let out = m.take_outbox();
    answer(&mut m, &out, list());
    // No new read: the text being edited stays in the app's field.
    assert!(m.take_outbox().is_empty());
    assert!(m.instructions_take_fill().is_none());
    assert_eq!(m.instructions().unwrap().selected, "global");
  }

  #[test]
  fn too_long_texts_and_failures_are_reported() {
    let mut m = opened();
    m.instructions_take_fill();
    assert!(!m.instructions_save(&"x".repeat(32769), false));
    assert!(m.take_outbox().is_empty());
    assert!(m.take_notices()[0].1.contains("too long"));
    m.instructions_save("ok", false);
    let out = m.take_outbox();
    let Id::Number(id) = out[0].id.clone() else {
      panic!()
    };
    m.line(
      &json!({"jsonrpc": "2.0", "id": id,
              "error": {"code": -32000, "message": "cannot save CHOOK.md"}})
      .to_string(),
    );
    assert!(!m.instructions().unwrap().saving);
    assert_eq!(m.take_notices()[0].1, "cannot save CHOOK.md");
    // A plain chat: the panel says why there is nothing.
    let mut m = ready();
    m.open_instructions();
    let out = m.take_outbox();
    let Id::Number(id) = out[0].id.clone() else {
      panic!()
    };
    m.line(
      &json!({"jsonrpc": "2.0", "id": id,
              "error": {"code": -32000, "message": "no file tools"}})
      .to_string(),
    );
    let v = m.instructions().unwrap();
    assert_eq!(v.error.as_deref(), Some("no file tools"));
    assert!(v.list.as_ref().unwrap().files.is_empty());
  }
}
