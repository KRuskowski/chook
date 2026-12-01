//! The editor's requests: the texts of its documents and their saves.
//! A project file goes through `files/read` and `files/write` (the
//! engine writes it as the model's file tools would, kept in the
//! conversation's checkpoint), an instruction file through
//! `instructions/read` and `instructions/write`, a memory note through
//! `memory/update`. What came back waits in [`Model::take_editor_replies`]
//! for the app, which owns the documents.
//!
//! Opening a file never waits for a running turn: chook answers
//! `files/read` at once, with the file as the turn left it so far. A
//! save waits for the turn ([`Model::editor_save_waits`]). While a file
//! is open, the events of the turn that may have changed files
//! ([`Model::take_files_touched`]) have the app read it again
//! ([`Model::editor_check_file`]), to offer the new text.

use chook_protocol::{
  FileText, FileWritten, InstructionsText, InstructionsWritten, MemoryKind,
  method,
};
use serde_json::{Value, json};

use super::{Model, Pending, parse};

/// What an editor request was for: the document's key and what was
/// sent.
#[derive(Debug, Clone, PartialEq)]
pub enum EditorPending {
  FileRead(u64),
  /// Reading an open file again, to see whether it changed.
  FileCheck(u64),
  FileWrite(u64, String),
  InstructionsRead(u64),
  InstructionsWrite(u64, String),
  MemoryWrite(u64, String),
}

/// An answer for the document `key`.
#[derive(Debug, Clone, PartialEq)]
pub enum EditorReply {
  /// Its text: as on disk, the revision a save goes over, why it
  /// cannot be saved (if it cannot), and whether it ends lines in CRLF.
  Loaded {
    key: u64,
    text: String,
    revision: String,
    read_only: Option<String>,
    crlf: bool,
  },
  /// It could not be read.
  LoadFailed { key: u64, why: String },
  /// An open file read again: its text and revision now.
  Checked {
    key: u64,
    text: String,
    revision: String,
  },
  /// `text` was saved; the next save goes over `revision`.
  Saved {
    key: u64,
    text: String,
    revision: Option<String>,
    note: Option<String>,
  },
  /// It changed elsewhere since it was read: nothing was written.
  Conflict {
    key: u64,
    revision: String,
    current: String,
  },
  /// The save failed (a permission rule, a read-only folder, ...).
  SaveFailed { key: u64, why: String },
}

impl Model {
  fn editor_request(&mut self, name: &str, params: Value, p: EditorPending) {
    self.request(name, params, Pending::Editor(p));
  }

  /// Reads project file `path` for document `key`.
  pub fn editor_read_file(&mut self, key: u64, path: &str) {
    self.editor_request(
      method::FILES_READ,
      json!({"path": path}),
      EditorPending::FileRead(key),
    );
  }

  /// Reads open project file `path` of document `key` again, to see
  /// whether something (the model, say) changed it.
  pub fn editor_check_file(&mut self, key: u64, path: &str) {
    self.editor_request(
      method::FILES_READ,
      json!({"path": path}),
      EditorPending::FileCheck(key),
    );
  }

  /// The save of document `key` waits for the running turn (chook said
  /// so with `request_waiting`).
  pub fn editor_save_waits(&self, key: u64) -> bool {
    self.waiting.keys().any(|id| {
      matches!(
        self.pending.get(id),
        Some(Pending::Editor(
          EditorPending::FileWrite(k, _) | EditorPending::InstructionsWrite(k, _)
        )) if *k == key
      )
    })
  }

  /// Whether events since the last take may have changed files (a
  /// change applied, a command, a rewind, the end of a turn).
  pub fn take_files_touched(&mut self) -> bool {
    std::mem::take(&mut self.files_touched)
  }

  /// Saves `text` to project file `path` over `revision`.
  pub fn editor_write_file(
    &mut self,
    key: u64,
    path: &str,
    text: &str,
    revision: &str,
  ) {
    self.editor_request(
      method::FILES_WRITE,
      json!({"path": path, "text": text, "revision": revision}),
      EditorPending::FileWrite(key, text.to_string()),
    );
  }

  /// Reads instruction file `id` (`global`, `CHOOK.md`, ...).
  pub fn editor_read_instructions(&mut self, key: u64, id: &str) {
    self.editor_request(
      method::INSTRUCTIONS_READ,
      json!({"file": id}),
      EditorPending::InstructionsRead(key),
    );
  }

  /// Saves `text` to instruction file `id` over `revision`.
  pub fn editor_write_instructions(
    &mut self,
    key: u64,
    id: &str,
    text: &str,
    revision: &str,
  ) {
    self.editor_request(
      method::INSTRUCTIONS_WRITE,
      json!({"file": id, "text": text, "revision": revision}),
      EditorPending::InstructionsWrite(key, text.to_string()),
    );
  }

  /// Saves `body` as memory note `name` (a fact reference), keeping its
  /// description, kind and importance.
  pub fn editor_write_memory(
    &mut self,
    key: u64,
    name: &str,
    description: &str,
    body: &str,
    kind: MemoryKind,
    importance: u8,
  ) {
    self.editor_request(
      method::MEMORY_UPDATE,
      json!({"name": name, "description": description, "body": body,
             "kind": kind, "importance": importance}),
      EditorPending::MemoryWrite(key, body.to_string()),
    );
  }

  /// The answers that came for the editor since the last take.
  pub fn take_editor_replies(&mut self) -> Vec<EditorReply> {
    std::mem::take(&mut self.editor_replies)
  }
}

/// Routes an answer.
pub(super) fn answered(m: &mut Model, pending: EditorPending, result: Value) {
  let reply = match pending {
    EditorPending::FileRead(key) => match parse::<FileText>(result) {
      Ok(t) => EditorReply::Loaded {
        key,
        text: t.text,
        revision: t.revision,
        read_only: if t.editable {
          None
        } else {
          Some(t.not_editable.unwrap_or_else(|| "it is read-only".into()))
        },
        crlf: t.crlf,
      },
      Err(e) => EditorReply::LoadFailed {
        key,
        why: format!("{e}"),
      },
    },
    EditorPending::FileCheck(key) => match parse::<FileText>(result) {
      Ok(t) => EditorReply::Checked {
        key,
        text: t.text,
        revision: t.revision,
      },
      // Not readable any more: the save says why, if it comes to one.
      Err(_) => return,
    },
    EditorPending::FileWrite(key, text) => match parse::<FileWritten>(result) {
      Ok(w) if w.saved => EditorReply::Saved {
        key,
        text,
        revision: Some(w.revision),
        note: w.note,
      },
      Ok(w) => EditorReply::Conflict {
        key,
        revision: w.revision,
        current: w.current.unwrap_or_default(),
      },
      Err(e) => EditorReply::SaveFailed {
        key,
        why: format!("{e}"),
      },
    },
    EditorPending::InstructionsRead(key) => {
      match parse::<InstructionsText>(result) {
        Ok(t) => EditorReply::Loaded {
          key,
          text: t.text,
          revision: t.revision,
          read_only: if t.file.editable {
            None
          } else {
            Some(
              t.file
                .not_editable
                .unwrap_or_else(|| "it is read-only".into()),
            )
          },
          crlf: false,
        },
        Err(e) => EditorReply::LoadFailed {
          key,
          why: format!("{e}"),
        },
      }
    }
    EditorPending::InstructionsWrite(key, text) => {
      match parse::<InstructionsWritten>(result) {
        Ok(w) if w.saved => EditorReply::Saved {
          key,
          text,
          revision: Some(w.revision),
          note: w.note,
        },
        Ok(w) => EditorReply::Conflict {
          key,
          revision: w.revision,
          current: w.current.unwrap_or_default(),
        },
        Err(e) => EditorReply::SaveFailed {
          key,
          why: format!("{e}"),
        },
      }
    }
    EditorPending::MemoryWrite(key, text) => EditorReply::Saved {
      key,
      text,
      revision: None,
      note: None,
    },
  };
  m.editor_replies.push(reply);
}

/// Routes an error.
pub(super) fn failed(m: &mut Model, pending: EditorPending, why: String) {
  let reply = match pending {
    // Gone or closed meanwhile: a save says so, if it comes to one.
    EditorPending::FileCheck(_) => return,
    EditorPending::FileRead(key) | EditorPending::InstructionsRead(key) => {
      EditorReply::LoadFailed { key, why }
    }
    EditorPending::FileWrite(key, _)
    | EditorPending::InstructionsWrite(key, _)
    | EditorPending::MemoryWrite(key, _) => {
      EditorReply::SaveFailed { key, why }
    }
  };
  m.editor_replies.push(reply);
}
