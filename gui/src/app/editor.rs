//! The editor: a surface of its own beside the conversation (or in its
//! place, maximized) with a tab for each open document: the message
//! being written (Ctrl+G), instruction files (`CHOOK.md`), memory notes
//! and project files. Each tab keeps its own text, undo history, caret
//! and scroll position; a dot marks unsaved changes.
//!
//! Saving goes where the document belongs: the message back into the
//! composer (or sent), an instruction file through `instructions/write`,
//! a note through `memory/update`, a project file through `files/write`,
//! which chook writes as its own file tools would (the user's permission
//! rules apply, and the conversation's checkpoint keeps what the file
//! was). A save over a change made elsewhere is refused and offers to
//! reload or overwrite.
//!
//! A running turn does not hold up opening a file: chook reads it at
//! once, as the turn left it so far. A save waits for the turn, and the
//! tab says so ("Saves after this turn"). When the model (or anything
//! else) changes an open file meanwhile, the tab says so and offers the
//! new text ([`EditorTab::changed`]); nothing replaces what is typed
//! without the user's word.
//!
//! Keys while the editor has the focus: Ctrl+S saves, Ctrl+W closes the
//! tab, Ctrl+Tab and Ctrl+Shift+Tab switch tabs, Ctrl+F finds, Ctrl+H
//! replaces, Ctrl+L goes to a line, Ctrl+P shows Markdown's preview
//! beside the text, Ctrl+Shift+E maximizes, Esc goes back to the
//! conversation (the tabs stay; Ctrl+E or Ctrl+G shows them again). In
//! the message's tab Ctrl+Enter sends and Ctrl+G puts the text back.
//!
//! Marks the text field does not draw itself (the other matches of a
//! search, the bracket matching the one at the caret) are laid over it
//! after layout: where a byte of the text is drawn comes from gloomy's
//! own layout of the field ([`ime_cursor_area`]).

use std::sync::atomic::{AtomicU64, Ordering};

use chook_protocol::MemoryKind;
use gloomy_core::layout::Layout;
use gloomy_core::text_area::{TextEditState, ime_cursor_area};
use gloomy_core::{BoxStyle, WidgetBounds};

use super::*;
use crate::editing::{self, Query};
use crate::highlight;
use crate::model::EditorReply;
use crate::ui;
use crate::view::editor::{
  BODY_HOLDER, FIND_ID, GOTO_ID, REPLACE_ID, field_id,
};

/// The single-line fields of the editor's bars.
const BAR_FIELDS: [&str; 3] = [FIND_ID, REPLACE_ID, GOTO_ID];

/// Most marks laid over the text at once.
const MARK_LIMIT: usize = 300;

/// What a tab holds.
#[derive(Debug, Clone, PartialEq)]
pub enum DocKind {
  /// The message being written (Ctrl+G).
  Draft,
  /// An instruction file, by its id in `instructions/list`.
  Instructions { id: String },
  /// A memory note: its reference, and what a save keeps as it is.
  Memory {
    name: String,
    description: String,
    kind: MemoryKind,
    importance: u8,
  },
  /// A project file, by its path as chook's file tools take it.
  File { path: String },
}

/// A document to open: what it is, its tab's title and the path the
/// breadcrumb shows, and its text when the caller has it (else it is
/// read).
#[derive(Debug, Clone, PartialEq)]
pub struct EditorDoc {
  pub kind: DocKind,
  pub title: String,
  pub path: String,
  pub text: Option<String>,
}

impl EditorDoc {
  /// A project file (relative to the project, or absolute in an extra
  /// folder); its text is read through chook.
  pub fn file(path: &str) -> EditorDoc {
    let path = path.trim().trim_start_matches("./").to_string();
    EditorDoc {
      title: file_name(&path),
      kind: DocKind::File { path: path.clone() },
      path,
      text: None,
    }
  }

  /// An instruction file: its id (`global`, `CHOOK.md`) and the path to
  /// show (`~/.config/chook/CHOOK.md`).
  pub fn instructions(id: &str, shown: &str) -> EditorDoc {
    EditorDoc {
      title: file_name(shown),
      kind: DocKind::Instructions { id: id.into() },
      path: shown.into(),
      text: None,
    }
  }

  /// A memory note: its reference (`@project/name`), description, body,
  /// kind and importance (a save changes only the body).
  pub fn memory_note(
    name: &str,
    description: &str,
    body: &str,
    kind: MemoryKind,
    importance: u8,
  ) -> EditorDoc {
    let short = name.rsplit('/').next().unwrap_or(name);
    EditorDoc {
      title: format!("{short}.md"),
      kind: DocKind::Memory {
        name: name.into(),
        description: description.into(),
        kind,
        importance,
      },
      path: format!("memory/{}", name.trim_start_matches('@')),
      text: Some(body.into()),
    }
  }
}

/// The last part of a path.
fn file_name(path: &str) -> String {
  path
    .trim_end_matches(['/', '\\'])
    .rsplit(['/', '\\'])
    .next()
    .unwrap_or(path)
    .to_string()
}

/// An open document.
#[derive(Debug, Clone, PartialEq)]
pub struct EditorTab {
  /// Unique in the app: the text field's id is made from it.
  pub key: u64,
  pub kind: DocKind,
  pub title: String,
  pub path: String,
  /// What the field holds.
  pub text: String,
  /// The text as last read or saved (for the message: as it came from
  /// the composer); the tab is dirty when `text` differs.
  pub saved: String,
  /// What a save goes over (files and instruction files).
  pub revision: Option<String>,
  /// Why it cannot be changed, if it cannot.
  pub read_only: Option<String>,
  /// Being read; being saved.
  pub loading: bool,
  pub saving: bool,
  /// It could not be read: why.
  pub error: Option<String>,
  /// A save found it changed elsewhere: its revision and text now.
  pub conflict: Option<(String, String)>,
  /// It changed on disk while open (the model changed it, say): its
  /// revision and text now, until reloaded or dismissed.
  pub changed: Option<(String, String)>,
  /// The revision on disk the user chose to keep their text over: not
  /// offered again (a save then shows the conflict).
  pub kept: Option<String>,
  /// The file ends lines in CRLF (kept when saved).
  pub crlf: bool,
  /// Markdown's preview beside the text.
  pub preview: bool,
  /// The lines a large file is coloured in, around those on show.
  pub window: Option<(usize, usize)>,
  /// Scroll the caret into view after the next layout.
  pub reveal: bool,
}

impl EditorTab {
  pub fn dirty(&self) -> bool {
    self.text != self.saved
  }

  /// Its text is Markdown: the message, instructions, notes, `.md`.
  pub fn markdown(&self) -> bool {
    match &self.kind {
      DocKind::File { path } => highlight::is_markdown(path),
      _ => true,
    }
  }

  /// The text field's id.
  pub fn field(&self) -> String {
    field_id(self.key)
  }

  fn same_doc(&self, kind: &DocKind) -> bool {
    match (&self.kind, kind) {
      (DocKind::Draft, DocKind::Draft) => true,
      (DocKind::Instructions { id: a }, DocKind::Instructions { id: b }) => {
        a == b
      }
      (DocKind::Memory { name: a, .. }, DocKind::Memory { name: b, .. }) => {
        a == b
      }
      (DocKind::File { path: a }, DocKind::File { path: b }) => a == b,
      _ => false,
    }
  }
}

/// The find bar.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct FindBar {
  pub query: Query,
  pub replace: String,
  /// The replace row is shown (Ctrl+H).
  pub replacing: bool,
  /// Where the query matches in the tab on show.
  pub matches: Vec<(usize, usize)>,
  /// The match on show.
  pub current: Option<usize>,
  /// The query is no valid regular expression: why.
  pub error: Option<String>,
  /// The text and query the matches are of.
  for_text: (u64, usize, u64),
}

/// The editor's state: its tabs and bars.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EditorPane {
  pub tabs: Vec<EditorTab>,
  pub active: usize,
  /// On show (Esc hides it, the tabs stay).
  pub shown: bool,
  /// It takes the conversation's place.
  pub maximized: bool,
  pub find: Option<FindBar>,
  /// The go-to-line bar, with what is typed.
  pub goto: Option<String>,
  /// A tab with unsaved changes asked to close: its key.
  pub confirm_close: Option<u64>,
}

impl EditorPane {
  pub fn tab(&self) -> Option<&EditorTab> {
    self.tabs.get(self.active)
  }

  pub fn tab_mut(&mut self) -> Option<&mut EditorTab> {
    self.tabs.get_mut(self.active)
  }

  fn by_key(&mut self, key: u64) -> Option<&mut EditorTab> {
    self.tabs.iter_mut().find(|t| t.key == key)
  }
}

/// Keys of documents, unique across the app's sessions (their fields
/// share one interaction state).
fn next_key() -> u64 {
  static NEXT: AtomicU64 = AtomicU64::new(1);
  NEXT.fetch_add(1, Ordering::Relaxed)
}

/// A cheap fingerprint of a text, to tell whether matches are stale.
fn fingerprint(text: &str) -> u64 {
  let b = text.as_bytes();
  let mut h: u64 = 0xcbf2_9ce4_8422_2325;
  // Long texts: the length and a sample are enough between edits,
  // together with the edit counter (see `find_refresh`).
  let step = (b.len() / 4096).max(1);
  for x in b.iter().step_by(step) {
    h ^= u64::from(*x);
    h = h.wrapping_mul(0x0100_0000_01b3);
  }
  h ^ b.len() as u64
}

fn query_key(q: &Query) -> u64 {
  fingerprint(&format!("{}\0{}{}{}", q.text, q.regex, q.case, q.word))
}

/// A mark laid over the text: where (window space) and how it looks.
struct Mark {
  rect: (Vec2, Vec2),
  style: BoxStyle,
}

impl App {
  /// The editor's tabs, if any are open.
  pub fn editor(&self) -> Option<&EditorPane> {
    self.editor.as_ref().filter(|e| !e.tabs.is_empty())
  }

  /// The editor is on show.
  pub fn editor_shown(&self) -> bool {
    self.screen == Screen::Session
      && self.settings_view.is_none()
      && self.editor().is_some_and(|e| e.shown)
  }

  /// The editor has the keys: its text field or one of its bars has the
  /// focus.
  pub fn editor_focused(&self) -> bool {
    if !self.editor_shown() {
      return false;
    }
    let Some(f) = self.interaction.focused_id.as_deref() else {
      return false;
    };
    BAR_FIELDS.contains(&f) || f.starts_with(crate::view::editor::FIELD_PREFIX)
  }

  /// Opens `doc` in a tab of its own (or shows the tab it is open in),
  /// shows the editor and gives it the keys. Its text is read when
  /// `doc` has none. Returns the tab's key.
  pub fn open_in_editor(&mut self, doc: EditorDoc) -> u64 {
    let pane = self.editor.get_or_insert_with(EditorPane::default);
    pane.shown = true;
    pane.confirm_close = None;
    if let Some(i) = pane.tabs.iter().position(|t| t.same_doc(&doc.kind)) {
      pane.active = i;
      let key = pane.tabs[i].key;
      self.editor_focus_text();
      return key;
    }
    let key = next_key();
    let loading = doc.text.is_none();
    let text = doc.text.unwrap_or_default();
    let tab = EditorTab {
      key,
      kind: doc.kind.clone(),
      title: doc.title,
      path: doc.path,
      saved: text.clone(),
      text,
      revision: None,
      read_only: None,
      loading,
      saving: false,
      error: None,
      conflict: None,
      changed: None,
      kept: None,
      crlf: false,
      preview: false,
      window: None,
      reveal: false,
    };
    // The message's tab comes first.
    if doc.kind == DocKind::Draft {
      pane.tabs.insert(0, tab);
      pane.active = 0;
    } else {
      pane.tabs.push(tab);
      pane.active = pane.tabs.len() - 1;
    }
    if loading {
      match &doc.kind {
        DocKind::File { path } => self.model.editor_read_file(key, path),
        DocKind::Instructions { id } => {
          self.model.editor_read_instructions(key, id)
        }
        _ => {}
      }
    }
    self.editor_focus_text();
    self.anim.get_mut().remove("editor-in");
    key
  }

  /// The file typed in the folders popover, in the editor.
  pub(super) fn open_typed_file(&mut self) {
    let path = self.open_file_input.trim().to_string();
    if path.is_empty() {
      return;
    }
    self.open_file_input.clear();
    self.model.close_dialog();
    self.open_in_editor(EditorDoc::file(&path));
  }

  /// Gives the keys to the text of the tab on show.
  fn editor_focus_text(&mut self) {
    if let Some(t) = self.editor.as_ref().and_then(|e| e.tab()) {
      self.interaction.focused_id = Some(t.field());
    }
  }

  /// Ctrl+G: the message in the editor. A tab of the message already
  /// open is shown, with the composer's text when that changed since
  /// and the tab holds nothing of its own.
  pub(super) fn open_editor(&mut self) {
    if self.screen != Screen::Session || !self.model.ready() {
      return;
    }
    let composer = self.composer.clone();
    if let Some(t) = self
      .editor
      .as_mut()
      .and_then(|e| e.tabs.iter_mut().find(|t| t.kind == DocKind::Draft))
      && !t.dirty()
      && t.saved != composer
    {
      t.text = composer.clone();
      t.saved = composer.clone();
    }
    self.open_in_editor(EditorDoc {
      kind: DocKind::Draft,
      title: "Message".into(),
      path: "Your message".into(),
      text: Some(composer),
    });
  }

  /// The message's tab is done: its text goes into the composer and,
  /// with `send`, is sent. The tab closes; the conversation gets the
  /// keys (and room, when the editor was maximized).
  fn draft_back(&mut self, send: bool) {
    let Some(pane) = &mut self.editor else { return };
    let Some(i) = pane.tabs.iter().position(|t| t.kind == DocKind::Draft)
    else {
      return;
    };
    let tab = pane.tabs.remove(i);
    self.interaction.text_edits.remove(&tab.field());
    if pane.active >= pane.tabs.len() {
      pane.active = pane.tabs.len().saturating_sub(1);
    }
    pane.maximized = false;
    if pane.tabs.is_empty() {
      self.editor = None;
    } else if self.editor_covers() {
      // A window too narrow for both: the conversation comes back.
      if let Some(p) = &mut self.editor {
        p.shown = false;
      }
    }
    self.composer = tab.text;
    self.interaction.focused_id = Some(COMPOSER_ID.into());
    if send {
      let text = self.composer.clone();
      self.send_with_files(text);
    }
  }

  /// Esc: back to the conversation; the tabs stay for Ctrl+E (and the
  /// message for Ctrl+G).
  fn editor_hide(&mut self) {
    let Some(pane) = &mut self.editor else { return };
    pane.shown = false;
    let draft = pane.tab().is_some_and(|t| t.kind == DocKind::Draft);
    self.interaction.focused_id = Some(COMPOSER_ID.into());
    let keys = if draft { "Ctrl+G" } else { "Ctrl+E" };
    self.toasts.push(
      format!(
        "{}  Kept: <kbd>{keys}</kbd> opens it again",
        ui_icon::Pencil
      ),
      ToastKind::Info,
      5.0,
    );
  }

  /// Ctrl+E: shows the editor and gives it the keys, or gives them back
  /// to the conversation.
  pub(super) fn editor_toggle(&mut self) {
    if self.editor().is_none() {
      self.toasts.push(
        "Nothing open in the editor: <kbd>Ctrl+G</kbd> writes a message \
         there, and a file opens from a change or the folders popover"
          .to_string(),
        ToastKind::Info,
        5.0,
      );
      return;
    }
    if self.editor_focused() {
      self.interaction.focused_id = Some(COMPOSER_ID.into());
      // Out of the way when it covers the conversation.
      let covers = self.editor_covers();
      if let Some(p) = &mut self.editor
        && covers
      {
        p.shown = false;
      }
      return;
    }
    if let Some(p) = &mut self.editor {
      p.shown = true;
    }
    self.editor_focus_text();
  }

  /// The editor takes the conversation's place (maximized, or a window
  /// too narrow for both).
  pub(super) fn editor_covers(&self) -> bool {
    let room = self.size.x - view::sidebar_width(self);
    view::editor::takes_row(self, room)
  }

  /// Ctrl+Shift+E: the editor in the conversation's place, or beside it
  /// again.
  pub(super) fn editor_maximize(&mut self) {
    if let Some(p) = &mut self.editor
      && !p.tabs.is_empty()
    {
      p.maximized = !p.maximized;
      p.shown = true;
    }
  }

  /// The editors' switches (the Instructions panel shares them): line
  /// numbers (`numbers`) and wrapping (`wrap`), kept in the settings.
  pub(super) fn editor_option(&mut self, which: &str) {
    let s = &mut self.settings;
    match which {
      "numbers" => s.editor_line_numbers = !s.editor_line_numbers,
      "wrap" => s.editor_wrap = !s.editor_wrap,
      _ => return,
    }
    self.settings_changed = true;
  }

  /// Shows tab `i`.
  fn editor_select(&mut self, i: usize) {
    let Some(p) = &mut self.editor else { return };
    if i < p.tabs.len() {
      p.active = i;
      p.confirm_close = None;
      if let Some(f) = &mut p.find {
        f.for_text = (0, 0, 0);
      }
    }
    self.editor_focus_text();
  }

  /// The next (or previous) tab, round.
  fn editor_cycle(&mut self, forward: bool) {
    let Some(p) = &self.editor else { return };
    let n = p.tabs.len();
    if n == 0 {
      return;
    }
    let i = if forward {
      (p.active + 1) % n
    } else {
      (p.active + n - 1) % n
    };
    self.editor_select(i);
  }

  /// Closes the tab with `key`; one with unsaved changes asks first
  /// (in the editor) unless `force`. The message's tab puts its text
  /// back into the composer.
  pub fn editor_close(&mut self, key: u64, force: bool) {
    let Some(p) = &mut self.editor else { return };
    let Some(i) = p.tabs.iter().position(|t| t.key == key) else {
      return;
    };
    if p.tabs[i].kind == DocKind::Draft {
      p.active = i;
      return self.draft_back(false);
    }
    if !force && p.tabs[i].dirty() && p.tabs[i].read_only.is_none() {
      p.active = i;
      p.confirm_close = Some(key);
      return;
    }
    let tab = p.tabs.remove(i);
    p.confirm_close = None;
    if p.active >= p.tabs.len() || p.active > i {
      p.active = p.active.saturating_sub(1).min(p.tabs.len().max(1) - 1);
    }
    self.interaction.text_edits.remove(&tab.field());
    if p.tabs.is_empty() {
      self.editor = None;
      self.interaction.focused_id = Some(COMPOSER_ID.into());
    } else if self.interaction.focused_id.as_deref() == Some(&tab.field()) {
      self.editor_focus_text();
    }
  }

  /// Ctrl+S: saves the tab on show where it belongs.
  pub(super) fn editor_save(&mut self, overwrite: bool) {
    let Some(tab) = self.editor.as_ref().and_then(|p| p.tab()).cloned() else {
      return;
    };
    if tab.kind == DocKind::Draft {
      return self.draft_back(false);
    }
    if tab.loading || tab.saving {
      return;
    }
    if let Some(why) = &tab.read_only {
      self.toasts.push(
        format!("{}  Read-only: {why}", ui_icon::Lock),
        ToastKind::Warning,
        5.0,
      );
      return;
    }
    let revision = match (&tab.conflict, overwrite) {
      (Some((rev, _)), true) => Some(rev.clone()),
      // A conflict waits for reload or overwrite.
      (Some(_), false) => return,
      (None, _) => tab.revision.clone(),
    };
    let key = tab.key;
    match &tab.kind {
      DocKind::File { path } => {
        let Some(rev) = revision else { return };
        self.model.editor_write_file(key, path, &tab.text, &rev);
      }
      DocKind::Instructions { id } => {
        let Some(rev) = revision else { return };
        self
          .model
          .editor_write_instructions(key, id, &tab.text, &rev);
      }
      DocKind::Memory {
        name,
        description,
        kind,
        importance,
      } => {
        self.model.editor_write_memory(
          key,
          name,
          description,
          &tab.text,
          *kind,
          *importance,
        );
      }
      DocKind::Draft => {}
    }
    if let Some(t) = self.editor.as_mut().and_then(|p| p.by_key(key)) {
      t.saving = true;
    }
  }

  /// After a conflict: the text the file has now, dropping the edits.
  fn editor_reload(&mut self) {
    let Some(t) = self.editor.as_mut().and_then(|p| p.tab_mut()) else {
      return;
    };
    let Some((rev, current)) = t.conflict.take() else {
      return;
    };
    t.revision = Some(rev);
    t.saved = current.clone();
    set_field_value(&mut self.ui, &t.field(), &current);
    t.text = current;
  }

  /// After a change on disk: the text the file has now, dropping the
  /// edits.
  fn editor_reload_changed(&mut self) {
    let Some(t) = self.editor.as_mut().and_then(|p| p.tab_mut()) else {
      return;
    };
    let Some((rev, current)) = t.changed.take() else {
      return;
    };
    t.revision = Some(rev);
    t.conflict = None;
    t.saved = current.clone();
    set_field_value(&mut self.ui, &t.field(), &current);
    t.text = current;
  }

  /// Reads the open project files again when events said files may
  /// have changed (see [`crate::model::Model::take_files_touched`]).
  pub(super) fn editor_recheck(&mut self) {
    if !self.model.take_files_touched() {
      return;
    }
    let Some(pane) = &self.editor else { return };
    let open: Vec<(u64, String)> = pane
      .tabs
      .iter()
      .filter(|t| !t.loading && !t.saving && t.revision.is_some())
      .filter_map(|t| match &t.kind {
        DocKind::File { path } => Some((t.key, path.clone())),
        _ => None,
      })
      .collect();
    for (key, path) in open {
      self.model.editor_check_file(key, &path);
    }
  }

  /// Takes what the model has for the documents: texts read, saves
  /// done or refused.
  pub(super) fn editor_replies(&mut self) {
    for reply in self.model.take_editor_replies() {
      let key = match &reply {
        EditorReply::Loaded { key, .. }
        | EditorReply::LoadFailed { key, .. }
        | EditorReply::Checked { key, .. }
        | EditorReply::Saved { key, .. }
        | EditorReply::Conflict { key, .. }
        | EditorReply::SaveFailed { key, .. } => *key,
      };
      let Some(t) = self.editor.as_mut().and_then(|p| p.by_key(key)) else {
        continue;
      };
      let mut toast = None;
      match reply {
        EditorReply::Loaded {
          text,
          revision,
          read_only,
          crlf,
          ..
        } => {
          t.loading = false;
          t.error = None;
          t.saved = text.clone();
          // The caret at the top of a file just read.
          let mut state = TextEditState::new(&text, true);
          state.editor.set_cursor(0, false);
          self.interaction.text_edits.insert(t.field(), state);
          t.text = text;
          t.revision = Some(revision);
          t.read_only = read_only;
          t.crlf = crlf;
        }
        EditorReply::Checked { text, revision, .. } => {
          // A save on its way decides; its answer has the revision.
          if t.loading || t.saving {
            continue;
          }
          if t.revision.as_deref() == Some(revision.as_str()) {
            t.changed = None;
          } else if t.saved == text {
            // Back to what the tab has (or changed to the same text).
            t.revision = Some(revision);
            t.changed = None;
          } else if t.kept.as_deref() != Some(revision.as_str()) {
            t.changed = Some((revision, text));
          }
        }
        EditorReply::LoadFailed { why, .. } => {
          t.loading = false;
          t.read_only = Some("it could not be read".into());
          t.error = Some(why);
        }
        EditorReply::Saved {
          text,
          revision,
          note,
          ..
        } => {
          t.saving = false;
          t.conflict = None;
          t.changed = None;
          t.saved = text;
          if revision.is_some() {
            t.revision = revision;
          }
          let what = note.unwrap_or_else(|| format!("Saved {}", t.title));
          toast =
            Some((format!("{}  {what}", ui_icon::Check), ToastKind::Success));
        }
        EditorReply::Conflict {
          revision, current, ..
        } => {
          t.saving = false;
          t.conflict = Some((revision, current));
        }
        EditorReply::SaveFailed { why, .. } => {
          t.saving = false;
          toast =
            Some((format!("{}  {why}", ui_icon::CircleX), ToastKind::Error));
        }
      }
      if let Some((text, kind)) = toast {
        self.toasts.push(text, kind, 6.0);
      }
    }
  }

  /// A change of the text field of a tab.
  pub(super) fn editor_changed(&mut self, id: &str, text: String) {
    let Some(p) = &mut self.editor else { return };
    if let Some(t) = p.tabs.iter_mut().find(|t| t.field() == id) {
      t.text = text;
    }
  }

  /// The bars' fields changed or were submitted (Enter).
  pub(super) fn editor_bar_text(
    &mut self,
    id: &str,
    text: String,
    submit: bool,
    shift: bool,
  ) {
    match id {
      FIND_ID => {
        if let Some(f) = self.editor.as_mut().and_then(|p| p.find.as_mut()) {
          let changed = f.query.text != text;
          f.query.text = text;
          if changed {
            // Typing finds from the caret on, as it goes.
            self.find_refresh();
            self.find_step(true, true);
            return;
          }
        }
        if submit {
          self.find_step(!shift, false);
        }
      }
      REPLACE_ID => {
        if let Some(f) = self.editor.as_mut().and_then(|p| p.find.as_mut()) {
          f.replace = text;
        }
        if submit {
          self.replace_one();
        }
      }
      GOTO_ID => {
        if let Some(p) = &mut self.editor {
          p.goto = Some(text.clone());
        }
        if submit {
          self.goto_line(&text);
        }
      }
      _ => {}
    }
  }

  /// The caret and selection of the tab on show: (cursor, anchor).
  fn editor_caret(&self) -> Option<(usize, usize)> {
    let t = self.editor.as_ref()?.tab()?;
    let s = self.interaction.text_edit(&t.field())?;
    (s.editor.text() == t.text).then(|| (s.editor.cursor(), s.editor.anchor()))
  }

  /// The editing state of the tab on show, made when it has none yet.
  fn editor_state(&mut self) -> Option<&mut TextEditState> {
    let t = self.editor.as_ref()?.tab()?;
    let (id, text) = (t.field(), t.text.clone());
    let state = self
      .interaction
      .text_edits
      .entry(id)
      .or_insert_with(|| TextEditState::new(&text, true));
    state.sync(&text);
    Some(state)
  }

  /// Selects `s..e` in the tab on show and scrolls it into view.
  fn editor_select_range(&mut self, s: usize, e: usize) {
    if let Some(state) = self.editor_state() {
      state.editor.select_range(s, e);
    }
    if let Some(t) = self.editor.as_mut().and_then(|p| p.tab_mut()) {
      t.reveal = true;
    }
  }

  /// Ctrl+F (or Ctrl+H, `replacing`): the find bar, with the selection
  /// (one line of it) as what to find.
  fn find_open(&mut self, replacing: bool) {
    let selected = self.editor_caret().and_then(|(c, a)| {
      let t = self.editor.as_ref()?.tab()?;
      let (s, e) = (c.min(a), c.max(a));
      let sel = t.text.get(s..e)?;
      (!sel.is_empty() && !sel.contains('\n')).then(|| sel.to_string())
    });
    let Some(p) = &mut self.editor else { return };
    // An open bar keeps its query; a new one starts from the selection.
    let fresh = p.find.is_none();
    let f = p.find.get_or_insert_with(FindBar::default);
    f.replacing = f.replacing || replacing;
    if let Some(sel) = selected.filter(|_| fresh) {
      f.query.text = sel;
    }
    p.goto = None;
    self.interaction.focused_id = Some(
      if replacing && !f.query.text.is_empty() {
        REPLACE_ID
      } else {
        FIND_ID
      }
      .into(),
    );
    self.find_refresh();
  }

  /// Brings the matches up to date with the text and the query.
  fn find_refresh(&mut self) {
    let Some(p) = &mut self.editor else { return };
    let Some(t) = p.tabs.get(p.active) else {
      return;
    };
    let Some(f) = &mut p.find else { return };
    let stamp = (
      t.key,
      t.text.len(),
      fingerprint(&t.text) ^ query_key(&f.query),
    );
    if f.for_text == stamp {
      return;
    }
    f.for_text = stamp;
    match editing::find(&t.text, &f.query) {
      Ok(m) => {
        f.matches = m;
        f.error = None;
      }
      Err(e) => {
        f.matches.clear();
        f.error = Some(e);
      }
    }
    f.current = None;
  }

  /// The next (previous) match from the caret; `from_start`: one
  /// starting at the selection's start counts (typing in the find
  /// field keeps the match it has).
  fn find_step(&mut self, forward: bool, from_start: bool) {
    self.find_refresh();
    let caret = self.editor_caret();
    let Some(f) = self.editor.as_mut().and_then(|p| p.find.as_mut()) else {
      return;
    };
    let at = match (caret, from_start, forward) {
      (Some((c, a)), true, _) => c.min(a),
      (Some((c, a)), false, true) => c.max(a),
      (Some((c, a)), false, false) => c.min(a),
      (None, ..) => 0,
    };
    let Some(i) = editing::next_match(&f.matches, at, forward) else {
      f.current = None;
      return;
    };
    // Stepping from exactly the match on show moves on.
    let i = if !from_start
      && forward
      && f.current == Some(i)
      && caret.is_some_and(|(c, a)| c.min(a) == f.matches[i].0)
    {
      (i + 1) % f.matches.len()
    } else {
      i
    };
    f.current = Some(i);
    let (s, e) = f.matches[i];
    self.editor_select_range(s, e);
  }

  /// Replaces the match on show and goes to the next.
  fn replace_one(&mut self) {
    if self.editor_read_only() {
      return;
    }
    self.find_refresh();
    let caret = self.editor_caret();
    let Some(p) = &self.editor else { return };
    let Some(t) = p.tab() else { return };
    let Some(f) = &p.find else { return };
    let selected = caret.map(|(c, a)| (c.min(a), c.max(a)));
    let Some(range) = selected.filter(|r| f.matches.contains(r)) else {
      // Nothing to replace yet: show the next match first.
      return self.find_step(true, true);
    };
    let with = editing::replacement(&t.text, range, &f.query, &f.replace);
    let Some(state) = self.editor_state() else {
      return;
    };
    state.editor.select_range(range.0, range.1);
    state.editor.insert(&with);
    let text = state.editor.text().to_string();
    self.editor_set_text(text);
    self.find_step(true, true);
  }

  /// Replaces every match, as one step to undo.
  fn replace_all(&mut self) {
    if self.editor_read_only() {
      return;
    }
    let Some(p) = &self.editor else { return };
    let (Some(t), Some(f)) = (p.tab(), &p.find) else {
      return;
    };
    let (text, n) = editing::replace_all(&t.text, &f.query, &f.replace);
    if n == 0 {
      return;
    }
    let caret = self.editor_caret().map_or(0, |c| c.0);
    let Some(state) = self.editor_state() else {
      return;
    };
    state.editor.select_all();
    state.editor.insert(&text);
    state.editor.set_cursor(caret.min(text.len()), false);
    self.editor_set_text(text);
    self.toasts.push(
      format!(
        "{}  Replaced {n} match{}",
        ui_icon::RefreshCw,
        if n == 1 { "" } else { "es" }
      ),
      ToastKind::Info,
      4.0,
    );
  }

  fn editor_read_only(&self) -> bool {
    self
      .editor
      .as_ref()
      .and_then(|p| p.tab())
      .is_none_or(|t| t.read_only.is_some() || t.loading)
  }

  /// The tab on show's text changed from here (a replace). The field
  /// in the tree follows at once: a key before the next build must not
  /// find it at the old text (that would reset its undo history).
  fn editor_set_text(&mut self, text: String) {
    if let Some(t) = self.editor.as_mut().and_then(|p| p.tab_mut()) {
      set_field_value(&mut self.ui, &t.field(), &text);
      t.text = text;
    }
    self.find_refresh();
  }

  /// Ctrl+L, Enter: the caret to the line (and column) typed.
  fn goto_line(&mut self, input: &str) {
    let Some((line, col)) = editing::parse_goto(input) else {
      return;
    };
    let Some(text) = self
      .editor
      .as_ref()
      .and_then(|p| p.tab())
      .map(|t| t.text.clone())
    else {
      return;
    };
    let at = editing::offset_of(&text, line, col);
    self.editor_select_range(at, at);
    if let Some(p) = &mut self.editor {
      p.goto = None;
    }
    self.editor_focus_text();
  }

  /// Keys while the editor has the focus.
  pub(super) fn editor_key(
    &mut self,
    ev: &InputEvent,
    clip: &mut dyn Clipboard,
  ) {
    let focus = self.interaction.focused_id.clone().unwrap_or_default();
    let in_bar = BAR_FIELDS.contains(&focus.as_str());
    let draft = self
      .editor
      .as_ref()
      .and_then(|p| p.tab())
      .is_some_and(|t| t.kind == DocKind::Draft);
    if let InputEvent::Key { key, mods, .. } = ev {
      let command = mods.command() && !mods.alt;
      match key {
        Key::Escape if !mods.ctrl && !mods.alt && !mods.shift => {
          let p = self.editor.as_mut().expect("shown");
          if p.confirm_close.take().is_some() {
            return;
          }
          if in_bar {
            p.find = None;
            p.goto = None;
            return self.editor_focus_text();
          }
          return self.editor_hide();
        }
        Key::Enter if command && !mods.shift && draft => {
          return self.draft_back(true);
        }
        Key::Enter if focus == FIND_ID => {
          return self.find_step(!mods.shift, false);
        }
        Key::Enter if focus == REPLACE_ID && command => {
          return self.replace_all();
        }
        Key::Enter if focus == REPLACE_ID => return self.replace_one(),
        Key::F(3) => return self.find_step(!mods.shift, false),
        Key::Tab if mods.ctrl => return self.editor_cycle(!mods.shift),
        Key::PageDown if mods.ctrl => return self.editor_cycle(true),
        Key::PageUp if mods.ctrl => return self.editor_cycle(false),
        Key::Character(c) if mods.alt && !mods.ctrl && in_bar => {
          let flip = |q: &mut Query| match c.to_lowercase().as_str() {
            "c" => q.case = !q.case,
            "r" => q.regex = !q.regex,
            "w" => q.word = !q.word,
            _ => {}
          };
          if let Some(f) = self.editor.as_mut().and_then(|p| p.find.as_mut()) {
            flip(&mut f.query);
          }
          self.find_refresh();
          return;
        }
        Key::Character(c) if command => {
          match (c.to_lowercase().as_str(), mods.shift) {
            ("s", false) => return self.editor_save(false),
            ("w", false) => {
              let key =
                self.editor.as_ref().and_then(|p| p.tab()).map(|t| t.key);
              if let Some(k) = key {
                self.editor_close(k, false);
              }
              return;
            }
            ("f", false) => return self.find_open(false),
            ("h", false) => return self.find_open(true),
            ("l", false) => {
              if let Some(p) = &mut self.editor {
                p.goto = Some(String::new());
                p.find = None;
              }
              self.interaction.focused_id = Some(GOTO_ID.into());
              return;
            }
            ("p", false) => {
              if let Some(t) = self.editor.as_mut().and_then(|p| p.tab_mut())
                && t.markdown()
              {
                t.preview = !t.preview;
              }
              return;
            }
            ("g", false) if draft => return self.draft_back(false),
            ("g", false) => return self.open_editor(),
            ("e", false) => return self.editor_toggle(),
            ("e", true) => return self.editor_maximize(),
            ("m", false) => return self.shortcut("models"),
            ("t", false) => return self.shortcut("new-tab"),
            ("n", false) => return self.shortcut("new"),
            ("o", false) => return self.shortcut("sessions"),
            ("b", false) => return self.shortcut("sidebar"),
            (",", false) => return self.shortcut("settings"),
            _ => {}
          }
        }
        _ => {}
      }
    }
    handle_input_event(&mut self.ui, &mut self.interaction, ev, clip);
    self.text_events();
    if in_bar {
      self.find_refresh();
    }
  }

  /// A click on one of the editor's buttons; returns whether it was
  /// one.
  pub(super) fn editor_click(&mut self, action: &str) -> bool {
    let Some(rest) = action.strip_prefix("editor:") else {
      return false;
    };
    let (verb, arg) = rest.split_once(':').unwrap_or((rest, ""));
    let key = arg.parse::<u64>().ok();
    match verb {
      "open" => self.open_editor(),
      "apply" => self.draft_back(false),
      "send" => self.draft_back(true),
      "tab" => {
        let i = self
          .editor
          .as_ref()
          .and_then(|p| p.tabs.iter().position(|t| Some(t.key) == key));
        if let Some(i) = i {
          self.editor_select(i);
        }
      }
      "close" => {
        if let Some(k) = key {
          self.editor_close(k, false);
        }
      }
      "discard" => {
        if let Some(k) = key {
          self.editor_close(k, true);
        }
      }
      "keep" => {
        if let Some(p) = &mut self.editor {
          p.confirm_close = None;
        }
        self.editor_focus_text();
      }
      "save" => self.editor_save(false),
      "save-close" => {
        self.editor_save(false);
        if let Some(p) = &mut self.editor {
          p.confirm_close = None;
        }
      }
      "overwrite" => self.editor_save(true),
      "reload" => self.editor_reload(),
      "reload-changed" => self.editor_reload_changed(),
      "keep-changed" => {
        if let Some(t) = self.editor.as_mut().and_then(|p| p.tab_mut()) {
          t.kept = t.changed.take().map(|(rev, _)| rev);
        }
        self.editor_focus_text();
      }
      "preview" => {
        if let Some(t) = self.editor.as_mut().and_then(|p| p.tab_mut()) {
          t.preview = !t.preview;
        }
      }
      "max" => self.editor_maximize(),
      "hide" => self.editor_hide(),
      "find" => self.find_open(false),
      "replace" => self.find_open(true),
      "find-close" => {
        if let Some(p) = &mut self.editor {
          p.find = None;
        }
        self.editor_focus_text();
      }
      "find-next" => self.find_step(true, false),
      "find-prev" => self.find_step(false, false),
      "replace-one" => self.replace_one(),
      "replace-all" => self.replace_all(),
      "find-opt" => {
        if let Some(f) = self.editor.as_mut().and_then(|p| p.find.as_mut()) {
          match arg {
            "case" => f.query.case = !f.query.case,
            "regex" => f.query.regex = !f.query.regex,
            "word" => f.query.word = !f.query.word,
            _ => {}
          }
        }
        self.find_refresh();
      }
      "goto" => {
        if let Some(p) = &mut self.editor {
          p.goto = Some(String::new());
          p.find = None;
        }
        self.interaction.focused_id = Some(GOTO_ID.into());
      }
      "file" => {
        self.open_in_editor(EditorDoc::file(arg));
      }
      _ => return false,
    }
    true
  }

  /// Where bytes `offsets` of the tab on show are drawn: the top-left
  /// of the caret there and its height, in window space, as gloomy laid
  /// the field out (`None` for an offset it does not draw).
  pub(super) fn editor_probe(
    &self,
    offsets: &[usize],
  ) -> Vec<Option<(Vec2, f32)>> {
    let Some(t) = self.editor.as_ref().and_then(|p| p.tab()) else {
      return Vec::new();
    };
    let id = t.field();
    let mut fake = InteractionState {
      focused_id: Some(id.clone()),
      ..InteractionState::default()
    };
    let mut state = TextEditState::new(&t.text, true);
    if let Some(real) = self.interaction.text_edit(&id) {
      state.scroll_x = real.scroll_x;
      state.scroll_y = real.scroll_y;
    }
    fake.text_edits.insert(id.clone(), state);
    offsets
      .iter()
      .map(|&o| {
        let s = fake.text_edits.get_mut(&id).expect("inserted");
        s.editor.set_cursor(o, false);
        ime_cursor_area(&self.ui, &fake).map(|(p, size)| (p, size.y))
      })
      .collect()
  }

  /// After the layout: scrolls the caret into view when asked to,
  /// moves a large file's coloured lines along with what is on show
  /// (true: the tree must be built again), and lays the marks over the
  /// text.
  pub(super) fn editor_after_layout(&mut self) -> bool {
    if !self.editor_shown() {
      return false;
    }
    let Some(t) = self.editor.as_ref().and_then(|p| p.tab()).cloned() else {
      return false;
    };
    let id = t.field();
    // The field fills its holder (a free layout, so that the marks can
    // lie over it).
    let Some(holder) =
      absolute_bounds(&self.ui, &self.interaction, BODY_HOLDER)
    else {
      return false;
    };
    fit_field(&mut self.ui, &id, holder.width, holder.height);
    let Some(field) = absolute_bounds(&self.ui, &self.interaction, &id) else {
      return false;
    };
    let (top, bottom) = (field.y, field.y + field.height);
    let caret = self.editor_caret();
    if t.reveal {
      if let Some(t) = self.editor.as_mut().and_then(|p| p.tab_mut()) {
        t.reveal = false;
      }
      let at = caret.map_or(0, |c| c.0);
      if let Some(Some((pos, h))) = self.editor_probe(&[at]).first().copied()
        && let Some(state) = self.editor_state()
      {
        let pad = h * 2.0;
        if pos.y < top + pad || pos.y + h > bottom - pad {
          // The line in the middle of the field.
          let mid = top + field.height * 0.4;
          state.scroll_y = (state.scroll_y + pos.y - mid).max(0.0);
        }
        let left = field.x + 60.0;
        let right = field.x + field.width - 30.0;
        if pos.x < left || pos.x > right {
          state.scroll_x =
            (state.scroll_x + pos.x - (field.x + field.width * 0.5)).max(0.0);
        }
      }
    }
    // A large file: the coloured lines follow the scrolling.
    let mut again = false;
    let lines = editing::line_count(&t.text);
    if lines > highlight::WINDOW_FROM {
      let scroll = self.interaction.text_edit(&id).map_or(0.0, |s| s.scroll_y);
      let line_h = (ui::text_sizes().code_px(14.0) * 1.35).max(1.0);
      let first = (scroll / line_h) as usize;
      let shown = (field.height / line_h) as usize + 1;
      let want = (
        first.saturating_sub(shown * 2 + 150),
        (first + shown + 150).min(lines),
      );
      let ok = t.window.is_some_and(|(a, b)| {
        a <= first.saturating_sub(shown) && b >= (first + shown * 2).min(lines)
      });
      if !ok {
        if let Some(t) = self.editor.as_mut().and_then(|p| p.tab_mut()) {
          t.window = Some(want);
        }
        again = true;
      }
    } else if t.window.is_some() {
      if let Some(t) = self.editor.as_mut().and_then(|p| p.tab_mut()) {
        t.window = None;
      }
      again = true;
    }
    if again {
      return true;
    }
    let marks = self.editor_marks(&t, field, caret);
    if marks.is_empty() {
      return false;
    }
    let mut add = Vec::new();
    for m in marks {
      let mut w = ui::container(Layout::default(), 0.0, m.style, Vec::new());
      if let Widget::Container { bounds, .. } = &mut w {
        *bounds = WidgetBounds {
          x: m.rect.0.x - holder.x,
          y: m.rect.0.y - holder.y,
          width: m.rect.1.x,
          height: m.rect.1.y,
        };
      }
      add.push(w);
    }
    push_children(&mut self.ui, BODY_HOLDER, add);
    false
  }

  /// The marks over the text: every match of the search on show (the
  /// current one framed) and the bracket pair at the caret.
  fn editor_marks(
    &self,
    t: &EditorTab,
    field: WidgetBounds,
    caret: Option<(usize, usize)>,
  ) -> Vec<Mark> {
    let c = &self.theme.colors;
    let p = crate::view::pal();
    let mut out = Vec::new();
    // What of the field shows text (not the gutter, the scrollbar).
    let text_left = self.editor_probe_at_scroll0().map_or(field.x, |x| x - 2.0);
    let clip = (
      Vec2::new(text_left, field.y + 2.0),
      Vec2::new(field.x + field.width - 10.0, field.y + field.height - 2.0),
    );
    let push = |out: &mut Vec<Mark>, a: Vec2, b: Vec2, style: BoxStyle| {
      let x0 = a.x.max(clip.0.x);
      let y0 = a.y.max(clip.0.y);
      let x1 = b.x.min(clip.1.x);
      let y1 = b.y.min(clip.1.y);
      if x1 > x0 && y1 > y0 {
        out.push(Mark {
          rect: (Vec2::new(x0, y0), Vec2::new(x1 - x0, y1 - y0)),
          style,
        });
      }
    };
    let find = self.editor.as_ref().and_then(|p| p.find.as_ref());
    if let Some(f) = find.filter(|f| !f.matches.is_empty()) {
      // The first match at or below the field's top: probes are in
      // text order, so a binary search over them.
      let probe_y = |i: usize| {
        self.editor_probe(&[f.matches[i].0])[0].map_or(f32::MAX, |(p, _)| p.y)
      };
      let (mut lo, mut hi) = (0, f.matches.len());
      while lo < hi {
        let mid = (lo + hi) / 2;
        if probe_y(mid) < field.y - 40.0 {
          lo = mid + 1;
        } else {
          hi = mid;
        }
      }
      for i in lo..f.matches.len() {
        if out.len() >= MARK_LIMIT {
          break;
        }
        let (s, e) = f.matches[i];
        let ends = self.editor_probe(&[s, e]);
        let (Some((a, h)), Some((b, _))) = (ends[0], ends[1]) else {
          continue;
        };
        if a.y > field.y + field.height {
          break;
        }
        // A match over a line's end is marked to the field's edge.
        let right = if (b.y - a.y).abs() < 1.0 {
          b.x
        } else {
          clip.1.x
        };
        let current = f.current == Some(i);
        let style = if current {
          BoxStyle::fill(ui_with_alpha(p.khaki, 0.30))
            .with_radius(2.0)
            .with_border(p.khaki, 1.0)
        } else {
          BoxStyle::fill(ui_with_alpha(p.khaki, 0.20)).with_radius(2.0)
        };
        push(
          &mut out,
          Vec2::new(a.x - 1.0, a.y - 1.0),
          Vec2::new(right.max(a.x + 4.0) + 1.0, a.y + h + 1.0),
          style,
        );
      }
    }
    // The bracket at the caret and its partner, while the text has the
    // keys and nothing is selected.
    let focused =
      self.interaction.focused_id.as_deref() == Some(t.field().as_str());
    if focused
      && let Some((cur, anchor)) = caret
      && cur == anchor
      && let Some((a, b)) = editing::bracket_pair(&t.text, cur)
    {
      let probes = self.editor_probe(&[a, a + 1, b, b + 1]);
      for pair in [(probes[0], probes[1]), (probes[2], probes[3])] {
        if let (Some((s, h)), Some((e, _))) = pair {
          let w = if (e.y - s.y).abs() < 1.0 {
            e.x - s.x
          } else {
            h * 0.6
          };
          push(
            &mut out,
            Vec2::new(s.x - 0.5, s.y - 0.5),
            Vec2::new(s.x + w + 0.5, s.y + h + 0.5),
            BoxStyle::fill(ui_with_alpha(c.text_secondary, 0.14))
              .with_radius(2.0)
              .with_border(ui_with_alpha(c.text_secondary, 0.7), 1.0),
          );
        }
      }
    }
    out
  }

  /// Where the text starts on the left (after the gutter), in window
  /// space: the caret at the start, scrolled to the far left.
  fn editor_probe_at_scroll0(&self) -> Option<f32> {
    let t = self.editor.as_ref()?.tab()?;
    let id = t.field();
    let mut fake = InteractionState {
      focused_id: Some(id.clone()),
      ..InteractionState::default()
    };
    let mut state = TextEditState::new(&t.text, true);
    state.editor.set_cursor(0, false);
    fake.text_edits.insert(id, state);
    ime_cursor_area(&self.ui, &fake).map(|(p, _)| p.x)
  }
}

/// `c` with alpha `a`.
fn ui_with_alpha(
  c: gloomy_core::widget::Color,
  a: f32,
) -> gloomy_core::widget::Color {
  (c.0, c.1, c.2, a)
}

/// Gives text field `id` in `root` the size `w` × `h` at the top left
/// of its container.
fn fit_field(root: &mut Widget, id: &str, w: f32, h: f32) {
  match root {
    Widget::TextArea {
      id: wid, bounds, ..
    } if wid == id => {
      *bounds = WidgetBounds {
        x: 0.0,
        y: 0.0,
        width: w,
        height: h,
      };
    }
    Widget::Container { children, .. } => {
      for c in children {
        fit_field(c, id, w, h);
      }
    }
    _ => {}
  }
}

/// Sets the value of text field `id` in `root`.
fn set_field_value(root: &mut Widget, id: &str, text: &str) {
  match root {
    Widget::TextArea { id: wid, value, .. } if wid == id => {
      *value = text.to_string();
    }
    Widget::Container { children, .. } => {
      for c in children {
        set_field_value(c, id, text);
      }
    }
    _ => {}
  }
}

/// Appends `add` to the children of the container `id` in `root`.
fn push_children(root: &mut Widget, id: &str, add: Vec<Widget>) {
  fn walk(w: &mut Widget, id: &str, add: &mut Option<Vec<Widget>>) {
    if add.is_none() {
      return;
    }
    if let Widget::Container {
      id: wid, children, ..
    } = w
    {
      if wid.as_deref() == Some(id) {
        children.extend(add.take().unwrap_or_default());
        return;
      }
      for c in children {
        walk(c, id, add);
      }
    }
  }
  walk(root, id, &mut Some(add));
}
