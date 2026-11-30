//! How large things are: the zoom of the whole window (Ctrl+= / Ctrl+-
//! / Ctrl+0, Ctrl and the wheel, Settings › Appearance), applied by
//! gloomy on top of the system's scale factor, and the sizes of code
//! and of the conversation's text.
//!
//! The window lays out in logical pixels of the zoomed size, so at a
//! large zoom the app sees a smaller window and its layouts adapt as
//! they do in one. Below [`MIN_LAYOUT`] they would not fit: the zoom
//! applied is capped there ([`applied_zoom`]).

use gloomy_core::Vec2;
use gloomy_core::input::{InputEvent, Key};

/// The zoom steps in percent, as in web browsers.
pub const ZOOM_STEPS: [u32; 10] =
  [67, 75, 80, 90, 100, 110, 125, 150, 175, 200];
/// The zoom when nobody chose one.
pub const ZOOM_DEFAULT: u32 = 100;

/// The size of code (answers, command output, diffs) and of the
/// editors' text when nobody chose one, in pixels at 100 %.
pub const CODE_DEFAULT: f32 = 14.0;
/// The smallest and largest code size.
pub const CODE_RANGE: (f32, f32) = (10.0, 24.0);
/// The size of the conversation's text (messages and answers) when
/// nobody chose one.
pub const CONVERSATION_DEFAULT: f32 = 14.0;
/// The smallest and largest conversation text size.
pub const CONVERSATION_RANGE: (f32, f32) = (11.0, 24.0);

/// The smallest window, in logical pixels, the layouts are made for (the
/// compact start screen and splash, popovers that fit). A larger zoom
/// is capped so the zoomed window keeps at least this size.
pub const MIN_LAYOUT: Vec2 = Vec2::new(560.0, 400.0);

/// The zoom one step up or down from `now` (which need not be a step,
/// say 105 from the settings file); the first or last step stays.
pub fn zoom_step(now: u32, up: bool) -> u32 {
  let next = if up {
    ZOOM_STEPS.iter().find(|s| **s > now)
  } else {
    ZOOM_STEPS.iter().rev().find(|s| **s < now)
  };
  next
    .copied()
    .unwrap_or(now)
    .clamp(ZOOM_STEPS[0], ZOOM_STEPS[9])
}

/// A zoom read from the settings file, within the steps' range.
pub fn clamp_zoom(pct: u32) -> u32 {
  pct.clamp(ZOOM_STEPS[0], ZOOM_STEPS[ZOOM_STEPS.len() - 1])
}

/// The zoom the window gets for the chosen `pct` when it is `unzoomed`
/// large (logical pixels at 100 %): the choice, but a zoom above 100 %
/// only as far as the window stays [`MIN_LAYOUT`] large. Zooming out is
/// never capped, and a window already smaller than that stays at 100 %.
pub fn applied_zoom(pct: u32, unzoomed: Vec2) -> f32 {
  let z = pct as f32 / 100.0;
  if z <= 1.0 {
    return z;
  }
  let room = (unzoomed.x / MIN_LAYOUT.x).min(unzoomed.y / MIN_LAYOUT.y);
  z.min(room.max(1.0))
}

/// "110 %".
pub fn zoom_label(pct: u32) -> String {
  format!("{pct} %")
}

/// What a zoom key asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoomKey {
  /// Ctrl+= or Ctrl++ (with or without Shift, as keyboards differ).
  In,
  /// Ctrl+-.
  Out,
  /// Ctrl+0.
  Reset,
}

/// The zoom key `ev` is, if it is one. Ctrl alone or with Shift: `+`
/// needs Shift on some keyboards and not on others.
pub fn zoom_key(ev: &InputEvent) -> Option<ZoomKey> {
  let InputEvent::Key {
    key: Key::Character(c),
    mods,
    ..
  } = ev
  else {
    return None;
  };
  if !mods.ctrl || mods.alt || mods.logo {
    return None;
  }
  match c.as_str() {
    "=" | "+" => Some(ZoomKey::In),
    "-" | "_" => Some(ZoomKey::Out),
    "0" if !mods.shift => Some(ZoomKey::Reset),
    _ => None,
  }
}

/// The wheel's distance (in the app's pixels: 48 a notch) that makes
/// one zoom step with Ctrl held; a touchpad's many small moves add up.
pub const WHEEL_STEP: f32 = 48.0;

/// Ctrl and the wheel: collects the wheel's movement into zoom steps.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct WheelZoom {
  moved: f32,
}

impl WheelZoom {
  /// Adds `dy` (positive: towards the end, that is down) and returns
  /// the whole steps it makes: positive zooms in (the wheel turned up).
  pub fn feed(&mut self, dy: f32) -> i32 {
    if dy.signum() != self.moved.signum() && self.moved != 0.0 {
      // The other way round: start counting again.
      self.moved = 0.0;
    }
    self.moved += dy;
    let steps = (self.moved / WHEEL_STEP).trunc();
    self.moved -= steps * WHEEL_STEP;
    -(steps as i32)
  }
}

/// The text sizes the views build with (set from the settings before
/// each rebuild, see `ui::set_text_sizes`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TextSizes {
  /// Code and the editors, at 100 %.
  pub code: f32,
  /// The conversation's messages and answers.
  pub conversation: f32,
}

impl Default for TextSizes {
  fn default() -> TextSizes {
    TextSizes {
      code: CODE_DEFAULT,
      conversation: CONVERSATION_DEFAULT,
    }
  }
}

impl TextSizes {
  /// `base` (a size made for the default code size) at the chosen code
  /// size, to half a pixel.
  pub fn code_px(&self, base: f32) -> f32 {
    half(base * self.code / CODE_DEFAULT)
  }

  /// `base` (a size made for the default conversation size) at the
  /// chosen conversation size, to half a pixel.
  pub fn conversation_px(&self, base: f32) -> f32 {
    half(base * self.conversation / CONVERSATION_DEFAULT)
  }
}

/// `v` to the nearest half pixel.
fn half(v: f32) -> f32 {
  (v * 2.0).round() / 2.0
}

/// A size from the settings file within `range`, to half a pixel; the
/// default when it is not a number.
pub fn clamp_size(v: f32, range: (f32, f32), default: f32) -> f32 {
  if v.is_finite() {
    half(v.clamp(range.0, range.1))
  } else {
    default
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use gloomy_core::input::Modifiers;

  fn ctrl(c: char, shift: bool) -> InputEvent {
    let mods = Modifiers {
      ctrl: true,
      shift,
      ..Modifiers::default()
    };
    InputEvent::key(Key::char(c), mods)
  }

  #[test]
  fn zoom_keys_are_found_on_every_keyboard() {
    assert_eq!(zoom_key(&ctrl('=', false)), Some(ZoomKey::In));
    // Ctrl++: Shift+= on a US keyboard, its own key on a German one.
    assert_eq!(zoom_key(&ctrl('+', true)), Some(ZoomKey::In));
    assert_eq!(zoom_key(&ctrl('+', false)), Some(ZoomKey::In));
    assert_eq!(zoom_key(&ctrl('-', false)), Some(ZoomKey::Out));
    assert_eq!(zoom_key(&ctrl('0', false)), Some(ZoomKey::Reset));
    // Not without Ctrl, not with Alt, not other keys.
    let plain = InputEvent::key(Key::char('+'), Modifiers::default());
    assert_eq!(zoom_key(&plain), None);
    let alt = Modifiers {
      ctrl: true,
      alt: true,
      ..Modifiers::default()
    };
    assert_eq!(zoom_key(&InputEvent::key(Key::char('-'), alt)), None);
    assert_eq!(zoom_key(&ctrl('9', false)), None);
    assert_eq!(zoom_key(&InputEvent::Text("+".into())), None);
  }

  #[test]
  fn zoom_steps_like_a_browser_and_stop_at_the_ends() {
    assert_eq!(zoom_step(100, true), 110);
    assert_eq!(zoom_step(110, true), 125);
    assert_eq!(zoom_step(100, false), 90);
    assert_eq!(zoom_step(75, false), 67);
    assert_eq!(zoom_step(67, false), 67);
    assert_eq!(zoom_step(200, true), 200);
    // Between steps (a hand-edited file): to the next one either way.
    assert_eq!(zoom_step(105, true), 110);
    assert_eq!(zoom_step(105, false), 100);
    assert_eq!(clamp_zoom(20), 67);
    assert_eq!(clamp_zoom(500), 200);
    assert_eq!(zoom_label(110), "110 %");
  }

  #[test]
  fn a_large_zoom_keeps_the_smallest_layout() {
    let big = Vec2::new(1920.0, 1080.0);
    assert_eq!(applied_zoom(150, big), 1.5);
    assert_eq!(applied_zoom(200, big), 2.0);
    // A low window (611 high): 200 % would leave 305 pixels.
    let low = Vec2::new(1512.0, 611.0);
    let z = applied_zoom(200, low);
    assert!((z - 611.0 / MIN_LAYOUT.y).abs() < 1e-4, "{z}");
    assert!(low.y / z >= MIN_LAYOUT.y - 0.01);
    // Zooming out is never capped; a tiny window stays at 100 %.
    assert_eq!(applied_zoom(80, low), 0.8);
    assert_eq!(applied_zoom(150, Vec2::new(500.0, 300.0)), 1.0);
  }

  #[test]
  fn the_wheel_zooms_a_step_a_notch_and_adds_up_small_moves() {
    let mut w = WheelZoom::default();
    // A notch up (towards the top) zooms in.
    assert_eq!(w.feed(-WHEEL_STEP), 1);
    assert_eq!(w.feed(WHEEL_STEP * 2.0), -2);
    // A touchpad: small moves, a step once they add up.
    assert_eq!(w.feed(-20.0), 0);
    assert_eq!(w.feed(-20.0), 0);
    assert_eq!(w.feed(-20.0), 1);
    // Turning back starts afresh.
    assert_eq!(w.feed(30.0), 0);
    assert_eq!(w.feed(30.0), -1);
  }

  #[test]
  fn text_sizes_scale_their_bases_to_half_pixels() {
    let s = TextSizes::default();
    assert_eq!(s.code_px(14.5), 14.5);
    assert_eq!(s.conversation_px(13.0), 13.0);
    let s = TextSizes {
      code: 18.0,
      conversation: 16.0,
    };
    // 14.5 × 18 / 14 = 18.64: 18.5.
    assert_eq!(s.code_px(14.5), 18.5);
    assert_eq!(s.code_px(14.0), 18.0);
    assert_eq!(s.conversation_px(14.0), 16.0);
    assert_eq!(clamp_size(40.0, CODE_RANGE, CODE_DEFAULT), 24.0);
    assert_eq!(clamp_size(13.3, CODE_RANGE, CODE_DEFAULT), 13.5);
    assert_eq!(clamp_size(f32::NAN, CODE_RANGE, CODE_DEFAULT), 14.0);
  }
}
