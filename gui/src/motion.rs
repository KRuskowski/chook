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
/// Redraws per second while something loops (the chick, the shimmer,
/// a pulse): enough for smooth colour changes, not every frame.
pub const STEPS_PER_SEC: f32 = 30.0;

/// Seconds of one peck of the chick: it rests for half of it.
pub const PECK: f32 = 0.8;
/// Seconds the shimmer takes to cross the verb (and rest after it).
pub const SWEEP: f32 = 2.6;
/// Seconds for the grain's dots to fade out and in again.
pub const GRAIN: f32 = 1.8;

/// The chick pecking, as the terminal's spinner draws it.
pub const CHICK: [&str; 4] = ["(•>", "(•v", "(•.", "(•v"];

/// Seconds into a stepped loop at step `step`.
pub fn time(step: usize) -> f32 {
  step as f32 / STEPS_PER_SEC
}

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

/// The chick's pose `t` seconds into a turn: resting, then a quick
/// dip and back, once every [`PECK`] seconds.
pub fn chick(t: f32) -> &'static str {
  let phase = (t.max(0.0) / PECK).fract();
  match phase {
    p if p < 0.5 => CHICK[0],
    p if p < 0.62 => CHICK[1],
    p if p < 0.8 => CHICK[2],
    p if p < 0.9 => CHICK[3],
    _ => CHICK[0],
  }
}

/// Where the shimmer's band is `t` seconds in, in letters of a verb of
/// `len` letters: it eases across from before the first to after the
/// last, then waits off the end.
pub fn band(t: f32, len: usize) -> f32 {
  let phase = (t.max(0.0) / SWEEP).fract();
  // The crossing takes 70 % of the sweep, eased in and out.
  let x = (phase / 0.7).min(1.0);
  let eased = x * x * (3.0 - 2.0 * x);
  -2.0 + eased * (len as f32 + 4.0)
}

/// How bright grain dot `n` is `t` seconds in, from 0 to 1: the dots
/// fade one after the other.
pub fn grain(t: f32, n: usize) -> f32 {
  let phase = t.max(0.0) / GRAIN - n as f32 / 3.0;
  0.5 - 0.5 * (phase * std::f32::consts::TAU).cos()
}

/// The verb for `secs` seconds into a turn: a new one every four.
pub fn verb(secs: f64) -> &'static str {
  VERBS[(secs.max(0.0) / 4.0) as usize % VERBS.len()]
}

/// `text` over `base`, brighter towards `bright` around the band at
/// `pos` (in letters, see [`band`]): a soft glow about three letters
/// wide whose colours change smoothly as it moves.
pub fn shimmer(text: &str, pos: f32, base: Color, bright: Color) -> Rich {
  let mut r = Rich::new();
  for (i, c) in text.chars().enumerate() {
    let d = (i as f32 - pos).abs();
    let x = (1.0 - d / 2.0).clamp(0.0, 1.0);
    let k = x * x * (3.0 - 2.0 * x);
    r = r.add(&c.to_string(), mix(base, bright, k));
  }
  r
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn the_chick_pecks_calmly() {
    // A second at the redraw rate: about one peck, resting most of it.
    let poses: Vec<&str> = (0..STEPS_PER_SEC as usize)
      .map(|s| chick(time(s)))
      .collect();
    let changes = poses.windows(2).filter(|w| w[0] != w[1]).count();
    assert!(changes <= 5, "{changes} changes in a second: {poses:?}");
    let rest = poses.iter().filter(|p| **p == CHICK[0]).count();
    assert!(rest * 2 >= poses.len(), "{poses:?}");
    assert!(poses.contains(&"(•."), "it pecks: {poses:?}");
    // Every pose lasts at least two redraws.
    let mut run = 1;
    for w in poses.windows(2) {
      if w[0] == w[1] {
        run += 1;
      } else {
        assert!(run >= 2, "{poses:?}");
        run = 1;
      }
    }
  }

  #[test]
  fn the_shimmer_glides_and_the_grain_fades() {
    // Between two redraws the band moves less than half a letter.
    let len = "Pecking…".chars().count();
    let steps = (SWEEP * STEPS_PER_SEC) as usize;
    let mut most: f32 = 0.0;
    for s in 0..steps {
      let d = (band(time(s + 1), len) - band(time(s), len)).abs();
      if d < len as f32 {
        most = most.max(d);
      }
    }
    assert!(most < 0.5, "jumps {most} letters");
    // It crosses the whole verb each sweep.
    assert!(band(0.0, len) < 0.0 && band(SWEEP * 0.69, len) > len as f32);
    // The dots change brightness by little steps, never blink.
    for s in 0..steps {
      let d = (grain(time(s + 1), 1) - grain(time(s), 1)).abs();
      assert!(d < 0.15, "{d}");
    }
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
    assert_eq!(shimmer("Pecking…", 3.0, base, bright).text(), "Pecking…");
    assert_eq!(shimmer("Pecking…", 99.0, base, bright).text(), "Pecking…");
  }
}
