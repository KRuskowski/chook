//! The Documents panel's state: the indexed documents the session can
//! search (`documents/list`), the one highlighted, keeping one for the
//! project or every project (`documents/keep`) and forgetting one after a
//! question (`documents/forget`); and the line that shows a large file
//! being indexed (`document_indexing`, `document_indexed`).
//!
//! It is a panel of its own, beside the transcript like the memory, so it
//! can move into a fuller memory view later without changing.

use chook_protocol::{
  DocumentInfo, DocumentList, DocumentResult, DocumentScope, NoticeKind, method,
};
use serde_json::json;

use super::{Dialog, Model, Pending, parse};

/// The Documents panel.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DocumentsView {
  /// `None` while `documents/list` is on its way.
  pub list: Option<DocumentList>,
  pub selected: usize,
  /// Asks before forgetting the highlighted document.
  pub confirm_forget: bool,
  /// A request failed: why.
  pub error: Option<String>,
}

impl DocumentsView {
  /// The highlighted document.
  pub fn document(&self) -> Option<&DocumentInfo> {
    self
      .list
      .as_ref()
      .and_then(|l| l.documents.get(self.selected))
  }
}

/// A large file being indexed: what the line under the conversation says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Indexing {
  pub name: String,
  pub stage: String,
  pub done: u64,
  pub total: u64,
}

impl Indexing {
  /// `Indexing manual.pdf · cutting into passages 120/312`.
  pub fn label(&self) -> String {
    let what = match self.stage.as_str() {
      "reading" => "reading".to_string(),
      "chunking" => {
        format!("cutting into passages {}/{}", self.done, self.total)
      }
      "vectors" => format!("meaning search {}/{}", self.done, self.total),
      "indexing" => format!("indexing {}/{} passages", self.done, self.total),
      other => other.to_string(),
    };
    format!("Indexing {} · {what}", self.name)
  }
}

/// `312 pages`, `2,400 lines`.
pub fn extent(pages: Option<u32>, lines: Option<u64>) -> String {
  match (pages, lines) {
    (Some(1), _) => "1 page".into(),
    (Some(n), _) => format!("{n} pages"),
    (None, Some(1)) => "1 line".into(),
    (None, Some(n)) => format!("{n} lines"),
    _ => String::new(),
  }
}

/// Where a document is kept, for its row.
pub fn scope_label(d: &DocumentInfo) -> String {
  match d.scope {
    DocumentScope::Conversation => "this conversation".into(),
    DocumentScope::Project => match &d.scope_label {
      Some(name) => format!("project {name}"),
      None => "the project".into(),
    },
    DocumentScope::Global => "every project".into(),
  }
}

impl Model {
  fn documents_view(&mut self) -> Option<&mut DocumentsView> {
    match &mut self.dialog {
      Some(Dialog::Documents(v)) => Some(v),
      _ => None,
    }
  }

  /// The Documents panel, if it is open.
  pub fn documents(&self) -> Option<&DocumentsView> {
    match &self.dialog {
      Some(Dialog::Documents(v)) => Some(v),
      _ => None,
    }
  }

  /// Opens the Documents panel (or refreshes it) and asks for the list;
  /// `id` highlights that document once it is there.
  pub fn open_documents(&mut self, id: Option<&str>) {
    if !self.ready() {
      return;
    }
    let mut view = match self.dialog.take() {
      Some(Dialog::Documents(v)) => *v,
      _ => DocumentsView::default(),
    };
    view.confirm_forget = false;
    self.documents_wanted = id.map(str::to_string);
    self.dialog = Some(Dialog::Documents(Box::new(view)));
    self.request(method::DOCUMENTS_LIST, json!({}), Pending::DocumentsList);
  }

  /// Highlights document `i`.
  pub fn documents_select(&mut self, i: usize) {
    if let Some(v) = self.documents_view() {
      let n = v.list.as_ref().map_or(0, |l| l.documents.len());
      if i < n {
        v.selected = i;
        v.confirm_forget = false;
      }
    }
  }

  /// Moves the highlight by `delta`.
  pub fn documents_move(&mut self, delta: i32) {
    let Some(v) = self.documents() else {
      return;
    };
    let n = v.list.as_ref().map_or(0, |l| l.documents.len()) as i32;
    if n == 0 {
      return;
    }
    let i = (v.selected as i32 + delta).clamp(0, n - 1) as usize;
    self.documents_select(i);
  }

  /// Keeps the highlighted document for `to`.
  pub fn documents_keep(&mut self, to: DocumentScope) {
    let Some(d) = self.documents().and_then(|v| v.document()).cloned() else {
      return;
    };
    self.request(
      method::DOCUMENTS_KEEP,
      json!({"document": d.id, "to": to}),
      Pending::DocumentsChanged(String::new()),
    );
  }

  /// Asks before forgetting the highlighted document (a second call
  /// forgets it).
  pub fn documents_forget(&mut self) {
    let Some(v) = self.documents_view() else {
      return;
    };
    let Some(d) = v.document().cloned() else {
      return;
    };
    if !v.confirm_forget {
      v.confirm_forget = true;
      return;
    }
    v.confirm_forget = false;
    self.request(
      method::DOCUMENTS_FORGET,
      json!({"document": d.id}),
      Pending::DocumentsChanged(format!("Deleted {} and its index", d.name)),
    );
  }

  /// Takes the question to forget back.
  pub fn documents_cancel(&mut self) {
    if let Some(v) = self.documents_view() {
      v.confirm_forget = false;
    }
  }

  /// `documents/list` answered.
  fn documents_listed(&mut self, list: DocumentList) {
    let wanted = self.documents_wanted.take();
    let Some(v) = self.documents_view() else {
      return;
    };
    let keep = v.document().map(|d| d.id.clone());
    let want = wanted.or(keep);
    v.selected = want
      .and_then(|id| list.documents.iter().position(|d| d.id == id))
      .unwrap_or(0)
      .min(list.documents.len().saturating_sub(1));
    v.error = None;
    v.list = Some(list);
  }

  /// A `document_indexing` event.
  pub(super) fn indexing(
    &mut self,
    name: &str,
    stage: &str,
    done: u64,
    total: u64,
  ) {
    self.indexing = Some(Indexing {
      name: name.to_string(),
      stage: stage.to_string(),
      done,
      total,
    });
  }

  /// A `document_indexed` event: the line goes, the list is fresh.
  pub(super) fn indexed(&mut self, d: &DocumentInfo) {
    self.indexing = None;
    let how = if d.vectors {
      "by words and meaning"
    } else {
      "by words (by meaning once the local model is ready)"
    };
    self.notice(
      NoticeKind::Note,
      format!(
        "Indexed {} · {} · {} passages · searched {how}",
        d.name,
        extent(d.pages, d.lines),
        d.chunks
      ),
    );
    if self.documents().is_some() {
      self.open_documents(None);
    }
  }
}

/// Routes the answers of the panel's requests.
pub(super) fn answered(
  m: &mut Model,
  pending: &Pending,
  result: serde_json::Value,
) {
  match pending {
    Pending::DocumentsList => {
      if let Ok(list) = parse::<DocumentList>(result) {
        m.documents_listed(list);
      }
    }
    Pending::DocumentsChanged(what) => {
      let note = match parse::<DocumentResult>(result) {
        Ok(r) if what.is_empty() => match r.document.scope {
          DocumentScope::Conversation => {
            format!("{} belongs to this conversation again", r.document.name)
          }
          _ => format!(
            "Kept {} for {}: later conversations there can search it",
            r.document.name,
            scope_label(&r.document)
          ),
        },
        _ => what.clone(),
      };
      m.notice(NoticeKind::Note, note);
      if m.documents().is_some() {
        m.open_documents(None);
      }
    }
    _ => {}
  }
}

/// Routes their errors.
pub(super) fn failed(m: &mut Model, pending: &Pending, message: String) {
  match pending {
    Pending::DocumentsList => {
      if let Some(v) = m.documents_view() {
        v.list = Some(DocumentList {
          off: Some(message),
          ..DocumentList::default()
        });
      }
    }
    Pending::DocumentsChanged(_) => {
      if let Some(v) = m.documents_view() {
        v.error = Some(message.clone());
      }
      m.notice(NoticeKind::Error, message);
    }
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
                         "reasoning": false, "documents": true},
        "models": [],
        "status": {"model": "m", "provider": "p", "mode": "ask",
                   "tools": true, "busy": false, "helpers": [],
                   "budget": {}},
        "sandbox": {"locked": false, "lock": "off", "helpers": false}
      }})
      .to_string(),
    );
    m.take_outbox();
    m
  }

  fn answer(m: &mut Model, req: &Request, result: Value) {
    let Id::Number(id) = req.id else { panic!() };
    m.line(&json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string());
  }

  pub fn doc(id: &str, name: &str, scope: &str) -> Value {
    json!({"id": id, "name": name, "format": "pdf", "size": 4100000,
           "pages": 312, "chunks": 610, "text_tokens": 251000,
           "headings": 40, "scope": scope, "scope_label": "calc",
           "vectors": true, "added": "2026-11-29T12:00:00+01:00",
           "in_conversation": scope == "conversation"})
  }

  #[test]
  fn the_panel_lists_keeps_and_forgets_after_asking() {
    let mut m = ready();
    m.open_documents(Some("d2"));
    let out = m.take_outbox();
    assert_eq!(out[0].method, "documents/list");
    answer(
      &mut m,
      &out[0],
      json!({"documents": [doc("d1", "a.pdf", "conversation"),
                           doc("d2", "b.pdf", "project")],
             "enabled": true, "meaning": true}),
    );
    let v = m.documents().unwrap();
    assert_eq!(v.document().unwrap().name, "b.pdf", "the one asked for");
    m.documents_move(-1);
    m.documents_keep(DocumentScope::Global);
    let out = m.take_outbox();
    assert_eq!(out[0].method, "documents/keep");
    assert_eq!(out[0].params, json!({"document": "d1", "to": "global"}));
    answer(
      &mut m,
      &out[0],
      json!({"document": doc("d1", "a.pdf", "global")}),
    );
    let notes = m.take_notices();
    assert_eq!(
      notes[0].1,
      "Kept a.pdf for every project: later conversations there can search it"
    );
    // The list again.
    assert_eq!(m.take_outbox()[0].method, "documents/list");
    // Forgetting asks first.
    m.documents_forget();
    assert!(m.documents().unwrap().confirm_forget);
    assert!(m.take_outbox().is_empty());
    m.documents_cancel();
    m.documents_forget();
    m.documents_forget();
    let out = m.take_outbox();
    assert_eq!(out[0].method, "documents/forget");
  }

  #[test]
  fn indexing_shows_a_line_until_it_is_done() {
    let mut m = ready();
    let ev = |v: Value| {
      json!({"jsonrpc": "2.0", "method": "event", "params": v}).to_string()
    };
    m.line(&ev(json!({"type": "document_indexing", "name": "m.pdf",
                      "stage": "chunking", "done": 120, "total": 312})));
    assert_eq!(
      m.indexing.as_ref().unwrap().label(),
      "Indexing m.pdf · cutting into passages 120/312"
    );
    m.line(&ev(json!({"type": "document_indexed",
                      "document": doc("d1", "m.pdf", "conversation")})));
    assert!(m.indexing.is_none());
    assert_eq!(
      m.take_notices()[0].1,
      "Indexed m.pdf · 312 pages · 610 passages · searched by words and \
       meaning"
    );
  }
}
