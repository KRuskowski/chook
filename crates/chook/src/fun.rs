//! The poultry: the chick's face in front of the name at the start, the
//! mascot in the status line, and chicken facts.
//!
//! None of it is in the way: it only shows on a terminal, never delays
//! input, and is off with `CHOOK_ANIMATIONS=off` or `fun = false` in the
//! config file. The art is plain text (no emoji, whose widths differ
//! between terminals); without colour, or on the old Windows console, the
//! chick's eye is an `o` instead of a `•`.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anstyle::{Color, Effects, Reset, RgbColor, Style};

use crate::theme::{self, Theme};
use crate::verbs;

static FUN_OFF: AtomicBool = AtomicBool::new(false);

/// `fun = false` in the config file.
pub fn set_enabled(on: bool) {
  FUN_OFF.store(!on, Ordering::Relaxed);
}

/// True unless switched off (config or `CHOOK_ANIMATIONS=off`).
pub fn enabled() -> bool {
  !FUN_OFF.load(Ordering::Relaxed) && crate::anim::animations_wanted()
}

/// Plain ASCII art instead of the `•` eye: without colour, and on the
/// Windows console, where fonts vary most.
pub fn ascii(colors: bool) -> bool {
  !colors || cfg!(windows)
}

fn eye(ascii: bool) -> &'static str {
  if ascii { "o" } else { "•" }
}

/// The eye at `xhigh` and `max` effort: concentrating.
fn focused_eye(ascii: bool) -> &'static str {
  if ascii { "O" } else { "ò" }
}

/// True for effort levels at which the mascot looks focused.
pub fn focused(effort: crate::effort::Effort) -> bool {
  effort >= crate::effort::Effort::XHigh
}

/// The mascot's mood.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mood {
  Idle,
  /// Nothing typed for a minute.
  Asleep,
  /// Just after an answer arrived or a merge went through.
  Happy,
  /// Just after an error.
  Dizzy,
}

pub const ASLEEP_AFTER: Duration = Duration::from_secs(60);
pub const HAPPY_FOR: Duration = Duration::from_millis(1800);
pub const DIZZY_FOR: Duration = Duration::from_secs(4);
/// The mascot blinks this long after the user last did something, and
/// then again every this long, while it is awake.
pub const BLINK_EVERY: Duration = Duration::from_secs(9);
/// How long a blink lasts.
pub const BLINK_FOR: Duration = Duration::from_millis(400);
/// After a key the face holds still this long: no blink, no mood, so
/// nothing moves while the user types.
pub const TYPING_QUIET: Duration = Duration::from_secs(3);

/// The mascot in the status line. It is still: the same face, with a
/// short blink now and then while nothing happens, and a face of its
/// mood (pleased after an answer, dizzy after an error, asleep after a
/// minute without a key). Every face is three columns wide, so nothing
/// after it moves, and none changes while the user types.
#[derive(Debug, Clone)]
pub struct Mascot {
  awake_since: Instant,
  /// The user's last key (or click).
  last_key: Option<Instant>,
  /// A mood that lasts until the instant.
  passing: Option<(Mood, Instant)>,
}

impl Mascot {
  pub fn new(now: Instant) -> Mascot {
    Mascot {
      awake_since: now,
      last_key: None,
      passing: None,
    }
  }

  /// The user did something: wakes the mascot up and holds its face
  /// still for a while.
  pub fn poke(&mut self, now: Instant) {
    self.awake_since = now;
    self.last_key = Some(now);
  }

  /// An answer arrived (or a merge went through).
  pub fn cheer(&mut self, now: Instant) {
    self.awake_since = now;
    self.passing = Some((Mood::Happy, now + HAPPY_FOR));
  }

  /// Something went wrong.
  pub fn stumble(&mut self, now: Instant) {
    self.awake_since = now;
    self.passing = Some((Mood::Dizzy, now + DIZZY_FOR));
  }

  pub fn mood(&self, now: Instant) -> Mood {
    match self.passing {
      Some((mood, until)) if now < until => mood,
      _ if now.duration_since(self.awake_since) >= ASLEEP_AFTER => Mood::Asleep,
      _ => Mood::Idle,
    }
  }

  /// True while the user types (a key within [`TYPING_QUIET`]).
  fn typing(&self, now: Instant) -> bool {
    self
      .last_key
      .is_some_and(|k| now.saturating_duration_since(k) < TYPING_QUIET)
  }

  /// True during a blink: [`BLINK_FOR`] every [`BLINK_EVERY`] of rest.
  fn blinking(&self, now: Instant) -> bool {
    let rest = now.saturating_duration_since(self.awake_since);
    let Some(since) = rest.checked_sub(BLINK_EVERY) else {
      return false;
    };
    let every = BLINK_EVERY.as_millis();
    (since.as_millis() % every) < BLINK_FOR.as_millis()
  }

  /// The face to show now; `focused` (a high effort level) narrows the
  /// eye while the mascot is idle.
  pub fn face(&self, now: Instant, ascii: bool, focused: bool) -> String {
    let e = if focused {
      focused_eye(ascii)
    } else {
      eye(ascii)
    };
    if self.typing(now) {
      return format!("({e}>");
    }
    match self.mood(now) {
      Mood::Idle if self.blinking(now) => "(->".to_string(),
      Mood::Idle => format!("({e}>"),
      Mood::Asleep => "(->".to_string(),
      Mood::Dizzy => "(x>".to_string(),
      Mood::Happy => "(^>".to_string(),
    }
  }
}

/// Frames of one peck: the chick rests for half of it, dips and comes
/// back up (at the spinner's 80 ms a frame, a peck every 0.8 s; every
/// face is three columns wide, so nothing after it moves).
pub const PECK_FRAMES: usize = 10;

/// The spinner's chick, pecking while chook waits for the model.
pub fn pecking(frame: usize, ascii: bool) -> String {
  let e = eye(ascii);
  match frame % PECK_FRAMES {
    5 | 8 => format!("({e}v"),
    6 | 7 => format!("({e}."),
    _ => format!("({e}>"),
  }
}

/// RGB stops for gradients: the theme's accent colours.
fn stops(t: &Theme) -> Vec<RgbColor> {
  [
    t.list_marker,
    t.diff_added,
    t.inline_code,
    t.diff_removed,
    t.heading,
  ]
  .iter()
  .filter_map(|s| match s.get_fg_color() {
    Some(Color::Rgb(c)) => Some(c),
    _ => None,
  })
  .collect()
}

fn mix(a: RgbColor, b: RgbColor, f: f32) -> RgbColor {
  let m = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * f).round() as u8;
  RgbColor(m(a.0, b.0), m(a.1, b.1), m(a.2, b.2))
}

/// `word` with a colour gradient from the theme across its letters,
/// shifted by `phase` (0.0 to 1.0). Themes without RGB colours cycle
/// through their accent styles instead.
pub fn gradient(word: &str, phase: f32, colors: bool) -> String {
  if !colors {
    return word.to_string();
  }
  let t = theme::current();
  let stops = stops(t);
  let n = word.chars().count().max(1) as f32;
  let mut out = String::new();
  for (i, c) in word.chars().enumerate() {
    let style = if stops.len() >= 2 {
      let span = (stops.len() - 1) as f32;
      let pos = ((i as f32 / n + phase).fract()) * span;
      let k = (pos.floor() as usize).min(stops.len() - 2);
      let rgb = mix(stops[k], stops[k + 1], pos - k as f32);
      Style::new().fg_color(Some(Color::Rgb(rgb))).bold()
    } else {
      let styles = [t.list_marker, t.heading, t.inline_code];
      let k = (i + (phase * 3.0) as usize) % styles.len();
      styles[k].effects(Effects::BOLD)
    };
    out.push_str(&format!("{style}{c}{Reset}"));
  }
  out
}

/// The chick's face for one-off lines such as `/cluck`.
pub fn face(colors: bool) -> String {
  format!("({}>", eye(ascii(colors)))
}

/// The mascot now and then tells a fact in the status line while the box
/// sits idle: first after [`FACT_FIRST`] of idling, then at most every
/// [`FACT_EVERY`], each for [`FACT_FOR`].
pub const FACT_FIRST: Duration = Duration::from_secs(3 * 60);
pub const FACT_EVERY: Duration = Duration::from_secs(10 * 60);
pub const FACT_FOR: Duration = Duration::from_secs(12);

/// When the mascot tells an idle fact; the clock is passed in.
#[derive(Debug, Clone)]
pub struct IdleFacts {
  idle_since: Instant,
  last: Option<Instant>,
  showing: Option<(&'static str, Instant)>,
}

impl IdleFacts {
  pub fn new(now: Instant) -> IdleFacts {
    IdleFacts {
      idle_since: now,
      last: None,
      showing: None,
    }
  }

  /// The user did something: the idle time starts over and a fact on
  /// show goes away.
  pub fn poke(&mut self, now: Instant) {
    self.idle_since = now;
    self.showing = None;
  }

  /// The fact to show now, if any. `quiet` is true while the box has text
  /// or helpers are at work: no fact then.
  pub fn tick(&mut self, now: Instant, quiet: bool) -> Option<&'static str> {
    if quiet {
      self.showing = None;
      return None;
    }
    if let Some((fact, until)) = self.showing {
      if now < until {
        return Some(fact);
      }
      self.showing = None;
    }
    let idle = now.saturating_duration_since(self.idle_since);
    let rested = self
      .last
      .is_none_or(|l| now.saturating_duration_since(l) >= FACT_EVERY);
    if idle >= FACT_FIRST && rested {
      let fact = cluck();
      self.last = Some(now);
      self.showing = Some((fact, now + FACT_FOR));
      return Some(fact);
    }
    None
  }
}

/// Chicken facts and proverbs for `/cluck`.
pub const FACTS: &[&str] = &[
  "A chook can remember more than a hundred faces, so be nice to it.",
  "Chickens dream. Mostly about grain, presumably.",
  "A hen turns her egg about fifty times a day. Code review is similar.",
  "The chicken is the closest living relative of the T. rex. Act accordingly.",
  "Chickens see more colours than you do, and judge your theme for it.",
  "An egg takes about 26 hours to make. Some builds take longer.",
  "Hens talk to their chicks before they hatch. Comment your code.",
  "A rooster crows when it likes, not when the sun says so.",
  "Chickens can run at about 14 km/h. Deadlines run faster.",
  "Don't count your chickens before they compile.",
  "The early bird gets the worm; the second chicken gets the merge.",
  "A chicken with a plan is still a chicken. But a focused one.",
  "Scratch where the grain is, not where the light is.",
  "One good egg is worth a dozen promises.",
  "There are more chickens on Earth than any other bird. Strength in flocks.",
  "Chickens have a pecking order. Your merge queue does too.",
  "A broody hen sits for 21 days without complaint. Be the hen.",
  "Every rooster is a morning person, whether it wants to be or not.",
  "Chickens take dust baths to stay clean. Refactoring works the same way.",
  "Cross the road when the tests are green.",
  "If it walks like a duck and clucks, check the type annotations.",
  "Chickens have a third eyelid. Handy for reading long stack traces.",
  "Chickens can sleep with half the brain awake. So can whoever is on call.",
  "Roosters close their ears while crowing. Consider it for stand-ups.",
  "Chickens descend from the red junglefowl. Legacy code, basically.",
  "A hen's body runs at about 41 °C. Hot takes are her natural state.",
  "Hens lay with or without a rooster. Tests run with or without you.",
  "Chickens swallow small stones to grind food. Every pipeline needs grit.",
  "A hen's earlobe colour hints at her egg colour. Read the docs, too.",
  "Chickens have over twenty distinct calls, including 'hawk overhead'.",
  "Chicks can tell more from less days after hatching. So can a profiler.",
  "Chickens yawn, and nobody knows exactly why. Same as most meetings.",
  "A hen lays every 25 hours or so, so her schedule drifts. Like cron in DST.",
  "Chickens can fly, just not far. Small releases still ship.",
  "The longest recorded chicken flight lasted 13 seconds. Ship it anyway.",
  "Chickens recognise their keeper. Your CI does not.",
  "Some breeds have feathered feet. Not every unrequested feature is bad.",
  "Silkies have black skin under white fluff. Never judge by the theme.",
  "Ayam Cemani chickens are black inside and out. Psychotropic approves.",
  "Chickens can't sweat; they pant to cool off. Your laptop sympathises.",
  "Hens lay less in short winter days. Plan your sprints accordingly.",
  "Yolk colour depends on what the hen eats. Output depends on input.",
  "Brown and white eggs taste the same. So do tabs and spaces. Fight anyway.",
  "Chickens have a few hundred taste buds, you about ten thousand. Be kind.",
  "Fear of chickens is alektorophobia. Fear of merges has no name yet.",
  "Early chickens were kept as curiosities, not food. Like side projects.",
  "A rooster's comb gets redder when he's healthy. Watch your CI badge.",
  "Double yolks come from two yolks released too close together. Race condition.",
  "Hens prefer nests that already hold an egg. Copy-paste, basically.",
  "A hen sings the 'egg song' after laying. Announce your releases.",
  "Chickens dust-bathe, sunbathe and nap. Work-life balance: solved.",
  "Don't put all your eggs in one basket. Or one region.",
  "Old chook saying: never merge on a full moon or a Friday.",
  "Old chook saying: a quiet coop means someone found the feed bin.",
  "Old chook saying: measure twice, peck once.",
  "Old chook saying: the fox reads your logs too. Don't log keys.",
  "Old chook saying: if the build is green, take a dust bath.",
  "Old chook saying: a hen that crows will be asked to explain herself.",
  "Old chook saying: you can lead a chook to a linter, but you can't make it peck.",
  "Old chook saying: the coop is only as safe as its loosest wire.",
];

/// A random fact (fixed by `CHOOK_SEED`).
pub fn cluck() -> &'static str {
  FACTS[verbs::pick(FACTS.len())]
}

/// Answers to `/egg`.
pub const EGG: &[&str] = &[
  "You found an egg. It is warm. It is looking at you.",
  "(_) <- an egg, drawn by hand. Hatching is left as an exercise.",
  "This egg is still compiling. Please sit on it for 21 days.",
  "Egg-xactly what were you expecting?",
];

pub fn egg() -> &'static str {
  EGG[verbs::pick(EGG.len())]
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::wrap;

  #[test]
  fn moods_follow_what_happens() {
    let t0 = Instant::now();
    let mut m = Mascot::new(t0);
    assert_eq!(m.mood(t0), Mood::Idle);
    assert_eq!(m.mood(t0 + ASLEEP_AFTER), Mood::Asleep);
    m.poke(t0 + ASLEEP_AFTER);
    assert_eq!(m.mood(t0 + ASLEEP_AFTER), Mood::Idle);
    let t1 = t0 + Duration::from_secs(100);
    m.cheer(t1);
    assert_eq!(m.mood(t1), Mood::Happy);
    assert_eq!(m.mood(t1 + HAPPY_FOR), Mood::Idle);
    m.stumble(t1);
    assert_eq!(m.mood(t1 + Duration::from_secs(1)), Mood::Dizzy);
    assert_eq!(m.mood(t1 + DIZZY_FOR), Mood::Idle);
    // Asleep even after a mood passed, once nothing happened for long.
    assert_eq!(m.mood(t1 + ASLEEP_AFTER), Mood::Asleep);
  }

  #[test]
  fn idle_facts_are_rare() {
    let t0 = Instant::now();
    let mut f = IdleFacts::new(t0);
    let at = |s: u64| t0 + Duration::from_secs(s);
    assert_eq!(f.tick(at(60), false), None);
    assert_eq!(f.tick(at(179), false), None);
    let fact = f.tick(at(180), false).expect("first fact after 3 minutes");
    assert!(FACTS.contains(&fact));
    assert_eq!(f.tick(at(191), false), Some(fact), "shown for 12 s");
    assert_eq!(f.tick(at(192), false), None);
    // Not again within ten minutes, however long the idling.
    assert_eq!(f.tick(at(180 + 599), false), None);
    assert!(f.tick(at(180 + 600), false).is_some());
    // Typing or text in the box: gone at once, and the clock starts over.
    f.tick(at(800), true);
    assert_eq!(f.tick(at(800), true), None);
    f.poke(at(2000));
    assert_eq!(f.tick(at(2000 + 179), false), None);
    assert!(f.tick(at(2000 + 180), false).is_some());
    f.poke(at(2181));
    assert_eq!(f.tick(at(2181), false), None, "a key hides the fact");
  }

  #[test]
  fn faces() {
    let t0 = Instant::now();
    let mut m = Mascot::new(t0);
    assert_eq!(m.face(t0, false, false), "(•>");
    assert_eq!(m.face(t0, true, false), "(o>");
    m.cheer(t0);
    assert_eq!(m.face(t0, false, false), "(^>");
    m.stumble(t0);
    assert_eq!(m.face(t0, false, false), "(x>");
    assert_eq!(Mascot::new(t0).face(t0 + ASLEEP_AFTER, true, false), "(->");
    let frames: Vec<String> = (0..10).map(|f| pecking(f, true)).collect();
    assert_eq!(frames[0], "(o>");
    assert_eq!(frames[5], "(ov");
    assert_eq!(frames[6], "(o.");
    // A calm peck: resting most of the time, at most four changes in a
    // peck, and always three columns wide.
    let rest = frames.iter().filter(|f| *f == "(o>").count();
    assert!(rest >= PECK_FRAMES / 2, "{frames:?}");
    let changes = frames.windows(2).filter(|w| w[0] != w[1]).count();
    assert!(changes <= 4, "{frames:?}");
    assert!(frames.iter().all(|f| f.chars().count() == 3));
  }

  #[test]
  fn gradients_keep_the_word() {
    let g = gradient("chook", 0.3, true);
    assert_eq!(wrap::strip_ansi(&g), "chook");
    let reset = format!("{Reset}");
    assert_eq!(g.matches(&reset).count(), 5, "a colour per letter");
    assert_eq!(gradient("chook", 0.3, false), "chook");
  }

  #[test]
  fn the_mascot_is_still_and_never_moves_while_the_user_types() {
    let t0 = Instant::now();
    let ms = |n: u64| Duration::from_millis(n);
    // Every face of a minute without a key, a frame each 50 ms: one
    // face nearly all the time, a short blink every few seconds.
    let m = Mascot::new(t0);
    let frames: Vec<String> = (0..1200)
      .map(|i| m.face(t0 + ms(i * 50), true, false))
      .collect();
    let changes = frames.windows(2).filter(|w| w[0] != w[1]).count();
    assert!(
      changes <= 2 * (60 / BLINK_EVERY.as_secs() as usize),
      "{changes}"
    );
    let still = frames.iter().filter(|f| *f == "(o>").count();
    assert!(still * 100 / frames.len() >= 90, "{still} of 1200");
    assert!(frames.iter().all(|f| f.chars().count() == 3), "{frames:?}");
    // Typing: a key every 300 ms for half a minute, an answer arriving
    // and an error meanwhile; the face never changes between frames.
    let mut m = Mascot::new(t0);
    let mut seen = Vec::new();
    for i in 0..600 {
      let now = t0 + ms(i * 50);
      if i % 6 == 0 {
        m.poke(now);
      }
      if i == 100 {
        m.cheer(now);
      }
      if i == 300 {
        m.stumble(now);
      }
      seen.push(m.face(now, true, false));
    }
    assert!(seen.iter().all(|f| f == "(o>"), "{seen:?}");
    // Once the typing pauses, the face may show the mood again.
    m.cheer(t0 + ms(32_000));
    assert_eq!(m.face(t0 + ms(32_800), true, false), "(^>");
  }

  #[test]
  fn banner_facts_repeat_under_a_seed() {
    // CHOOK_SEED fixes the sequence of picks: the n-th pick of a run is
    // the same in every run with the same seed.
    let run = |seed| -> Vec<&str> {
      (0..5)
        .map(|call| FACTS[verbs::seeded(seed, call, FACTS.len())])
        .collect()
    };
    assert_eq!(run(1), run(1));
    assert_ne!(run(1), run(2));
    assert!(FACTS.contains(&run(7)[0]));
  }

  #[test]
  fn focused_faces_at_high_effort() {
    use crate::effort::Effort;
    let t0 = Instant::now();
    let mut m = Mascot::new(t0);
    assert_eq!(m.face(t0, false, true), "(ò>");
    assert_eq!(m.face(t0, true, true), "(O>");
    assert!(!focused(Effort::High));
    assert!(focused(Effort::XHigh));
    assert!(focused(Effort::Max));
    // Moods win over focus.
    m.cheer(t0);
    assert_eq!(m.face(t0, false, true), "(^>");
    assert_eq!(Mascot::new(t0).face(t0 + ASLEEP_AFTER, false, true), "(->");
  }

  #[test]
  fn facts_are_short_and_unique() {
    let mut f = FACTS.to_vec();
    f.sort_unstable();
    f.dedup();
    assert_eq!(f.len(), FACTS.len());
    assert_eq!(FACTS.len(), 60);
    assert!(FACTS.iter().all(|f| f.chars().count() <= 90));
  }
}
