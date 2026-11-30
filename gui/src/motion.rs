//! The little moving parts: the pecking chick, the shimmering verb and
//! the timings of the app's animations (gloomy's `Animator` runs them).
//!
//! Everything moves only while there is a reason (a turn runs, a card
//! arrives, the pointer rests on a button) and stands still with
//! reduced motion (`GLOOMY_REDUCED_MOTION=1` or `--reduced-motion`).

use gloomy_core::theme::mix;
use gloomy_core::widget::Color;

use crate::ui::Rich;

/// Seconds a button takes to change between Send and Stop.
pub const MORPH: f32 = 0.32;
/// Seconds of a hover fade.
pub const HOVER: f32 = 0.12;
/// Seconds a popover takes to appear.
pub const POP: f32 = 0.16;
/// Seconds a card (an approval, a side panel) takes to slide in.
pub const ARRIVE: f32 = 0.3;
/// Seconds the transcript takes to change tabs.
pub const TAB_SWITCH: f32 = 0.22;
/// Seconds a step's tick takes to pop in when the step is done.
pub const TICK: f32 = 0.45;
/// Poses per second of the chick and the shimmer: stepped, so a running
/// turn redraws a dozen times a second instead of every frame.
pub const STEPS_PER_SEC: f32 = 12.0;

/// The chick pecking, as the terminal's spinner draws it.
pub const CHICK: [&str; 4] = ["(•>", "(•v", "(•.", "(•v"];

/// What chook is up to while a turn runs, one per few seconds.
pub const VERBS: [&str; 12] = [
  "Pecking",
  "Clucking",
  "Scratching",
  "Brooding",
  "Foraging",
  "Preening",
  "Henpecking",
  "Strutting",
  "Hatching",
  "Dust-bathing",
  "Free-ranging",
  "Winging it",
];

/// The chick's pose at step `step` of a stepped loop (two steps per
/// pose, as in the terminal).
pub fn chick(step: usize) -> &'static str {
  CHICK[step / 2 % CHICK.len()]
}

/// The verb for `secs` seconds into a turn: a new one every four.
pub fn verb(secs: f64) -> &'static str {
  VERBS[(secs.max(0.0) / 4.0) as usize % VERBS.len()]
}

/// `text` with a bright band of three letters at `pos` running across
/// it over `base`, as the terminal's shimmer.
pub fn shimmer(text: &str, pos: usize, base: Color, bright: Color) -> Rich {
  let mut r = Rich::new();
  for (i, c) in text.chars().enumerate() {
    let d = i.abs_diff(pos);
    let color = match d {
      0 => bright,
      1 => mix(base, bright, 0.55),
      _ => base,
    };
    r = r.add(&c.to_string(), color);
  }
  r
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn the_chick_pecks_in_four_poses() {
    let poses: Vec<&str> = (0..8).map(chick).collect();
    assert_eq!(
      poses,
      ["(•>", "(•>", "(•v", "(•v", "(•.", "(•.", "(•v", "(•v"]
    );
  }

  #[test]
  fn verbs_change_every_few_seconds() {
    assert_eq!(verb(0.0), "Pecking");
    assert_eq!(verb(3.9), "Pecking");
    assert_eq!(verb(4.0), "Clucking");
    assert_eq!(verb(4.0 * VERBS.len() as f64), "Pecking");
  }

  #[test]
  fn the_shimmer_keeps_the_text() {
    let base = (0.2, 0.2, 0.2, 1.0);
    let bright = (1.0, 1.0, 1.0, 1.0);
    assert_eq!(shimmer("Pecking…", 3, base, bright).text(), "Pecking…");
    assert_eq!(shimmer("Pecking…", 99, base, bright).text(), "Pecking…");
  }
}
