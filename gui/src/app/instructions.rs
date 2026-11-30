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
      _ => {}
    }
  }
}
