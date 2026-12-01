//! The Instructions panel's keys and clicks: Ctrl+S saves, Ctrl+P
//! switches to the preview and back, Esc closes the panel (its unsaved
//! text stays for when it opens again); the rest goes to the text field.

use super::*;
use crate::view::instructions::INSTR_ID;

impl App {
  /// Opens the Instructions panel with the text field focused.
  pub(super) fn open_instructions(&mut self) {
    self.model.open_instructions();
    if self.model.instructions().is_some() {
      self.interaction.focused_id = Some(INSTR_ID.into());
    }
  }

  /// Takes the text the model has for the field: a file was read, or a
  /// save was reloaded or reverted.
  pub(super) fn instructions_fill(&mut self) {
    if let Some(text) = self.model.instructions_take_fill() {
      self.instr_text = text;
    }
  }

  /// Keys while the panel has the focus.
  pub(super) fn instructions_key(
    &mut self,
    ev: &InputEvent,
    clip: &mut dyn Clipboard,
  ) {
    if let InputEvent::Key { key, mods, .. } = ev
      && mods.command()
      && !mods.shift
      && !mods.alt
      && let Key::Character(c) = key
    {
      match c.to_lowercase().as_str() {
        "s" => return self.instructions_save(false),
        "p" => {
          self.model.instructions_toggle_preview();
          self.instructions_focus();
          return;
        }
        _ => {}
      }
    }
    if plain_key(ev) == Some(Key::Escape) {
      self.model.close_dialog();
      self.interaction.focused_id = Some(COMPOSER_ID.into());
      return;
    }
    let preview = self.model.instructions().is_some_and(|v| v.preview);
    if preview {
      return;
    }
    self.interaction.focused_id = Some(INSTR_ID.into());
    handle_input_event(&mut self.ui, &mut self.interaction, ev, clip);
    self.text_events();
  }

  /// The text field takes the keys, unless the preview is on show.
  fn instructions_focus(&mut self) {
    let preview = self.model.instructions().is_some_and(|v| v.preview);
    self.interaction.focused_id = (!preview).then(|| INSTR_ID.into());
  }

  fn instructions_save(&mut self, overwrite: bool) {
    let text = self.instr_text.clone();
    self.model.instructions_save(&text, overwrite);
  }

  /// The file on show goes to the editor, with what is typed (unsaved
  /// changes stay unsaved there); the panel closes.
  fn instructions_to_editor(&mut self) {
    let Some(v) = self.model.instructions() else {
      return;
    };
    let Some(doc) = v.doc.clone() else { return };
    let text = self.instr_text.clone();
    let mut d = super::EditorDoc::instructions(&doc.file.id, &doc.file.path);
    d.text = Some(text);
    let key = self.open_in_editor(d);
    if let Some(t) = self
      .editor
      .as_mut()
      .and_then(|p| p.tabs.iter_mut().find(|t| t.key == key))
    {
      t.saved = doc.saved;
      t.revision = Some(doc.revision);
      t.read_only = (!doc.file.editable).then(|| {
        doc
          .file
          .not_editable
          .unwrap_or_else(|| "it is read-only".into())
      });
    }
    self.model.close_dialog();
  }

  /// A click on one of the panel's buttons.
  pub(super) fn instructions_click(&mut self, verb: &str, arg: &str) {
    match verb {
      "instr-scope" => {
        let text = self.instr_text.clone();
        self.model.instructions_select(arg, &text);
        self.instructions_fill();
        self.instructions_focus();
      }
      "instr-save" => self.instructions_save(false),
      "instr-overwrite" => self.instructions_save(true),
      "instr-reload" => {
        self.model.instructions_reload();
        self.instructions_fill();
      }
      "instr-revert" => {
        self.model.instructions_revert();
        self.instructions_fill();
      }
      "instr-preview" => {
        self.model.instructions_toggle_preview();
        self.instructions_focus();
      }
      "instr-init" => self.model.init_instructions(),
      "instr-editor" => self.instructions_to_editor(),
      _ => {}
    }
  }
}
