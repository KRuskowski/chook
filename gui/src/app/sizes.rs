//! The window's zoom and the text sizes, as the app changes them: the
//! zoom keys (Ctrl+= / Ctrl++ / Ctrl+- / Ctrl+0) on every screen, Ctrl
//! and the wheel, and the three size rows of Settings › Appearance with
//! their keys. The window glue applies the zoom (`window_zoom`); the
//! views read the text sizes (`ui::text_sizes`).

use super::*;
use crate::sizes::{self, ZoomKey};

/// The size rows of Settings › Appearance, in their order.
pub const SIZE_ROWS: [&str; 3] =
  ["app.zoom", "app.code_size", "app.conversation_size"];

/// Seconds the zoom's toast stays.
const ZOOM_TOAST_SECS: f32 = 1.2;

impl App {
  /// The zoom the window gets now, for a window `unzoomed` large (its
  /// logical size at 100 %): the chosen one, capped where the layout
  /// would get smaller than it is made for.
  pub fn window_zoom(&self, unzoomed: Vec2) -> f32 {
    sizes::applied_zoom(self.settings.zoom, unzoomed)
  }

  /// A zoom key: zooms and returns true, or false when `ev` is none.
  pub(super) fn zoom_key(&mut self, ev: &InputEvent) -> bool {
    let Some(k) = sizes::zoom_key(ev) else {
      return false;
    };
    let pct = match k {
      ZoomKey::In => sizes::zoom_step(self.settings.zoom, true),
      ZoomKey::Out => sizes::zoom_step(self.settings.zoom, false),
      ZoomKey::Reset => sizes::ZOOM_DEFAULT,
    };
    self.set_zoom(pct);
    true
  }

  /// Ctrl and the wheel moved by `dy` (the app's pixels, 48 a notch;
  /// positive is down): a step a notch, up zooms in.
  pub fn zoom_wheel(&mut self, dy: f32) {
    let steps = self.wheel_zoom.feed(dy);
    let mut pct = self.settings.zoom;
    for _ in 0..steps.unsigned_abs() {
      pct = sizes::zoom_step(pct, steps > 0);
    }
    if steps != 0 {
      self.set_zoom(pct);
    }
  }

  /// Zooms the window to `pct` percent, saves it and says so in a
  /// toast (one toast, updated while the keys are pressed again).
  pub fn set_zoom(&mut self, pct: u32) {
    let pct = sizes::clamp_zoom(pct);
    if pct != self.settings.zoom {
      self.settings.zoom = pct;
      self.settings_changed = true;
    }
    let text = format!("{}  {}", ui_icon::Search, sizes::zoom_label(pct));
    let updated = self
      .zoom_toast
      .is_some_and(|id| self.toasts.update(id, text.clone(), ZOOM_TOAST_SECS));
    if !updated {
      self.zoom_toast =
        Some(self.toasts.push(text, ToastKind::Info, ZOOM_TOAST_SECS));
    }
  }

  /// The value a size row shows.
  pub fn size_text(&self, key: &str) -> String {
    match key {
      "app.zoom" => sizes::zoom_label(self.settings.zoom),
      "app.code_size" => px(self.settings.code_size),
      "app.conversation_size" => px(self.settings.conversation_size),
      _ => String::new(),
    }
  }

  /// Whether the size row `key` has its default.
  pub fn size_is_default(&self, key: &str) -> bool {
    let s = &self.settings;
    match key {
      "app.zoom" => s.zoom == sizes::ZOOM_DEFAULT,
      "app.code_size" => s.code_size == sizes::CODE_DEFAULT,
      "app.conversation_size" => {
        s.conversation_size == sizes::CONVERSATION_DEFAULT
      }
      _ => true,
    }
  }

  /// − and + of a size row. Returns false for other keys.
  pub(super) fn size_step(&mut self, key: &str, up: bool) -> bool {
    let d = if up { 1.0 } else { -1.0 };
    match key {
      "app.zoom" => {
        self.set_zoom(sizes::zoom_step(self.settings.zoom, up));
        return true;
      }
      "app.code_size" => {
        self.settings.code_size = sizes::clamp_size(
          self.settings.code_size.round() + d,
          sizes::CODE_RANGE,
          sizes::CODE_DEFAULT,
        );
      }
      "app.conversation_size" => {
        self.settings.conversation_size = sizes::clamp_size(
          self.settings.conversation_size.round() + d,
          sizes::CONVERSATION_RANGE,
          sizes::CONVERSATION_DEFAULT,
        );
      }
      _ => return false,
    }
    self.sizes_changed();
    true
  }

  /// A size row's Reset button.
  pub(super) fn size_reset(&mut self, key: &str) {
    match key {
      "app.zoom" => self.set_zoom(sizes::ZOOM_DEFAULT),
      "app.code_size" => {
        self.settings.code_size = sizes::CODE_DEFAULT;
        self.sizes_changed();
      }
      "app.conversation_size" => {
        self.settings.conversation_size = sizes::CONVERSATION_DEFAULT;
        self.sizes_changed();
      }
      _ => {}
    }
  }

  /// A text size changed: saved, applied at the next rebuild.
  fn sizes_changed(&mut self) {
    self.settings_changed = true;
    if let Some(v) = &mut self.settings_view {
      v.saved = Some("Saved · the app's own setting, applies now".into());
    }
  }

  /// The text sizes the views build with now.
  pub fn text_sizes(&self) -> sizes::TextSizes {
    sizes::TextSizes {
      code: self.settings.code_size,
      conversation: self.settings.conversation_size,
    }
  }

  /// The size row of Settings that has the keys, if one has.
  pub fn size_row_focus(&self) -> Option<&'static str> {
    self.settings_view.as_ref().and_then(|v| v.size_focus)
  }

  /// Whether the size rows are on show in the Settings view.
  fn size_rows_shown(&self) -> bool {
    self
      .settings_rows()
      .iter()
      .any(|r| SIZE_ROWS.contains(&r.key))
  }

  /// Keys for the size rows in the Settings view: Tab and Shift+Tab
  /// move between them (when no text field has the keys), ← ↓ and − make
  /// the focused one smaller, → ↑ and + larger, Backspace, Delete and 0
  /// reset it, Esc lets go. Returns whether the key was used.
  pub(super) fn size_row_key(&mut self, ev: &InputEvent) -> bool {
    let InputEvent::Key { key, mods, .. } = ev else {
      return false;
    };
    if mods.ctrl || mods.alt || mods.logo {
      return false;
    }
    let mut focus = self.size_row_focus();
    if focus.is_some() && !self.size_rows_shown() {
      // Another section or a search: the rows are gone.
      if let Some(v) = &mut self.settings_view {
        v.size_focus = None;
      }
      focus = None;
    }
    if *key == Key::Tab {
      let field_has_keys = self.interaction.focused_id.is_some();
      if field_has_keys || !self.size_rows_shown() {
        return false;
      }
      let shown: Vec<&'static str> = self
        .settings_rows()
        .iter()
        .map(|r| r.key)
        .filter(|k| SIZE_ROWS.contains(k))
        .collect();
      let n = shown.len();
      let at = focus.and_then(|f| shown.iter().position(|k| *k == f));
      let next = match (at, mods.shift) {
        (None, false) => 0,
        (None, true) => n - 1,
        (Some(i), false) => (i + 1) % n,
        (Some(i), true) => (i + n - 1) % n,
      };
      if let Some(v) = &mut self.settings_view {
        v.size_focus = Some(shown[next]);
      }
      return true;
    }
    let Some(row) = focus else {
      return false;
    };
    let typed = match key {
      Key::Character(c) => c.as_str(),
      _ => "",
    };
    match key {
      Key::Left | Key::Down => {
        self.size_step(row, false);
      }
      Key::Right | Key::Up => {
        self.size_step(row, true);
      }
      Key::Backspace | Key::Delete => self.size_reset(row),
      Key::Escape => {
        if let Some(v) = &mut self.settings_view {
          v.size_focus = None;
        }
      }
      _ if typed == "-" => {
        self.size_step(row, false);
      }
      _ if typed == "+" || typed == "=" => {
        self.size_step(row, true);
      }
      _ if typed == "0" => self.size_reset(row),
      _ => return false,
    }
    true
  }
}

/// "14 px", "14.5 px".
fn px(v: f32) -> String {
  if v.fract() == 0.0 {
    format!("{v:.0} px")
  } else {
    format!("{v:.1} px")
  }
}
