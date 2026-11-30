//! Ctrl+G: chook's own editor for the message being written, larger
//! than the composer, in a dialog: a Markdown editor, a Markdown preview
//! (Ctrl+P), Ctrl+S puts the text back into the composer, Ctrl+Enter
//! puts it back and sends it, Esc closes and keeps the text for the next
//! Ctrl+G (as long as the composer was not changed meanwhile).

use super::*;
use crate::view::editor::EDITOR_ID;

/// The editor while it is open.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct EditorState {
  pub text: String,
  pub preview: bool,
}

impl App {
  /// Opens the editor with the composer's text, or with what was written
  /// in it before Esc when the composer is still as it was then.
  pub(super) fn open_editor(&mut self) {
    if self.screen != Screen::Session || !self.model.ready() {
      return;
    }
    let text = match self.editor_kept.take() {
      Some((composer, draft)) if composer == self.composer => draft,
      _ => self.composer.clone(),
    };
    self.editor = Some(EditorState {
      text,
      preview: false,
    });
    self.interaction.focused_id = Some(EDITOR_ID.into());
    self.anim.get_mut().remove("editor-in");
  }

  /// Closes the editor; `back` puts its text into the composer, `send`
  /// sends it too. Without either it is kept for the next Ctrl+G.
  pub(super) fn close_editor(&mut self, back: bool, send: bool) {
    let Some(state) = self.editor.take() else {
      return;
    };
    self.interaction.focused_id = Some(COMPOSER_ID.into());
    if !back {
      if state.text != self.composer {
        self.editor_kept = Some((self.composer.clone(), state.text));
        self.toasts.push(
          format!(
            "{}  Kept: <kbd>Ctrl+G</kbd> opens it again",
            ui_icon::Pencil
          ),
          ToastKind::Info,
          5.0,
        );
      }
      return;
    }
    self.editor_kept = None;
    self.composer = state.text;
    if send {
      let text = self.composer.clone();
      self.send_with_files(text);
    }
  }

  /// The editors' switches (both editors share them): line numbers
  /// (`numbers`) and wrapping (`wrap`), kept in the settings.
  pub(super) fn editor_option(&mut self, which: &str) {
    let s = &mut self.settings;
    match which {
      "numbers" => s.editor_line_numbers = !s.editor_line_numbers,
      "wrap" => s.editor_wrap = !s.editor_wrap,
      _ => return,
    }
    self.settings_changed = true;
  }

  pub(super) fn editor_preview(&mut self) {
    if let Some(e) = &mut self.editor {
      e.preview = !e.preview;
      self.interaction.focused_id = (!e.preview).then(|| EDITOR_ID.into());
    }
  }

  /// Keys while the editor is open.
  pub(super) fn editor_key(
    &mut self,
    ev: &InputEvent,
    clip: &mut dyn Clipboard,
  ) {
    if let InputEvent::Key { key, mods, .. } = ev {
      let command = mods.command() && !mods.alt && !mods.shift;
      match key {
        Key::Escape => return self.close_editor(false, false),
        Key::Enter if command => return self.close_editor(true, true),
        Key::Character(c) if command => match c.to_lowercase().as_str() {
          "s" => return self.close_editor(true, false),
          "p" => return self.editor_preview(),
          // Ctrl+G again: back with the text, as in a terminal.
          "g" => return self.close_editor(true, false),
          _ => {}
        },
        _ => {}
      }
    }
    if self.editor.as_ref().is_some_and(|e| e.preview) {
      return;
    }
    if let Some(o) = self.overlay.as_mut() {
      self.interaction.focused_id = Some(EDITOR_ID.into());
      handle_input_event(o, &mut self.interaction, ev, clip);
      self.text_events();
    }
  }
}
