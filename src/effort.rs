//! How hard the model thinks before it answers: the effort level.
//!
//! Chosen with `--effort`, `effort = "..."` in the config file (top level
//! or per provider), or with ←/→ in the `/model` list. Only models that
//! know about effort get it (see [`crate::models`]); a level a model does
//! not offer is moved to the nearest one it does, never above the level
//! asked for unless the model offers nothing lower.

use std::fmt;
use std::str::FromStr;

use anstyle::Style;
use serde::{Deserialize, Serialize};

use crate::theme::Theme;

#[derive(
  Debug,
  Clone,
  Copy,
  PartialEq,
  Eq,
  PartialOrd,
  Ord,
  Hash,
  Serialize,
  Deserialize,
  clap::ValueEnum,
)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
  Low,
  Medium,
  High,
  #[value(name = "xhigh")]
  XHigh,
  Max,
}

impl Effort {
  pub const ALL: [Effort; 5] = [
    Effort::Low,
    Effort::Medium,
    Effort::High,
    Effort::XHigh,
    Effort::Max,
  ];

  /// The name on the wire, e.g. `output_config.effort` of the Claude API
  /// (the same as [`Effort::name`]).
  pub fn as_str(self) -> &'static str {
    self.name()
  }

  /// The name in the config file, on the command line and in requests.
  pub fn name(self) -> &'static str {
    match self {
      Effort::Low => "low",
      Effort::Medium => "medium",
      Effort::High => "high",
      Effort::XHigh => "xhigh",
      Effort::Max => "max",
    }
  }

  /// One letter for compact lists: `l·m·h`.
  pub fn letter(self) -> &'static str {
    match self {
      Effort::Low => "l",
      Effort::Medium => "m",
      Effort::High => "h",
      Effort::XHigh => "x",
      Effort::Max => "M",
    }
  }

  /// The intensity meter: one bar more per level, `max` as full as
  /// `xhigh` (it is shown bold instead).
  pub fn bars(self) -> &'static str {
    match self {
      Effort::Low => "▂",
      Effort::Medium => "▂▄",
      Effort::High => "▂▄▆",
      Effort::XHigh | Effort::Max => "▂▄▆█",
    }
  }

  /// `▂▄▆ high`.
  pub fn meter(self) -> String {
    format!("{} {}", self.bars(), self.name())
  }

  /// The meter's colour, from the theme: lime for low over khaki and
  /// orange to coral, bold at `max`.
  pub fn style(self, t: &Theme) -> Style {
    t.ui.effort[self as usize]
  }

  /// `level` moved to what `supported` offers: the level itself, else the
  /// highest offered level below it, else the lowest offered level. None
  /// when the model offers no levels at all.
  pub fn clamp(level: Effort, supported: &[Effort]) -> Option<Effort> {
    if supported.contains(&level) {
      return Some(level);
    }
    supported
      .iter()
      .copied()
      .filter(|&l| l < level)
      .max()
      .or_else(|| supported.iter().copied().min())
  }
}

impl fmt::Display for Effort {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(self.name())
  }
}

impl FromStr for Effort {
  type Err = String;

  fn from_str(s: &str) -> Result<Effort, String> {
    let s = s.trim().to_lowercase();
    match s.as_str() {
      "low" | "l" => Ok(Effort::Low),
      "medium" | "med" | "m" => Ok(Effort::Medium),
      "high" | "h" => Ok(Effort::High),
      "xhigh" | "x-high" | "extra-high" => Ok(Effort::XHigh),
      "max" => Ok(Effort::Max),
      _ => Err(format!(
        "unknown effort level `{s}`; use low, medium, high, xhigh or max"
      )),
    }
  }
}

/// `l·m·h` for the levels in `levels`.
pub fn letters(levels: &[Effort]) -> String {
  levels
    .iter()
    .map(|l| l.letter())
    .collect::<Vec<_>>()
    .join("·")
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn names_parse_both_ways() {
    for level in Effort::ALL {
      assert_eq!(level.name().parse::<Effort>(), Ok(level));
    }
    assert_eq!(" HIGH ".parse::<Effort>(), Ok(Effort::High));
    assert_eq!("x-high".parse::<Effort>(), Ok(Effort::XHigh));
    let e = "ultra".parse::<Effort>().unwrap_err();
    assert!(e.contains("low, medium, high, xhigh or max"), "{e}");
    assert!(Effort::Low < Effort::Max);
  }

  #[test]
  fn wire_names_match_serde() {
    for e in Effort::ALL {
      assert_eq!(serde_json::to_value(e).unwrap(), e.as_str());
    }
  }

  #[test]
  fn clamping_moves_down_to_what_is_offered() {
    use Effort::*;
    let lmh = [Low, Medium, High];
    assert_eq!(Effort::clamp(XHigh, &lmh), Some(High));
    assert_eq!(Effort::clamp(Max, &lmh), Some(High));
    assert_eq!(Effort::clamp(Medium, &lmh), Some(Medium));
    // Only low and high: medium goes down to low.
    assert_eq!(Effort::clamp(Medium, &[Low, High]), Some(Low));
    // Nothing lower on offer: the lowest offered level.
    assert_eq!(Effort::clamp(Low, &[High, Max]), Some(High));
    assert_eq!(Effort::clamp(High, &[]), None);
  }

  #[test]
  fn meters_grow_with_the_level() {
    assert_eq!(Effort::Low.meter(), "▂ low");
    assert_eq!(Effort::Medium.meter(), "▂▄ medium");
    assert_eq!(Effort::High.meter(), "▂▄▆ high");
    assert_eq!(Effort::XHigh.meter(), "▂▄▆█ xhigh");
    assert_eq!(Effort::Max.meter(), "▂▄▆█ max");
    assert_eq!(
      letters(&[Effort::Low, Effort::Medium, Effort::High]),
      "l·m·h"
    );
  }

  #[test]
  fn colours_go_from_lime_to_coral() {
    use anstyle::{Color, Effects, RgbColor};
    // The default theme, psychotropic.
    let t = crate::theme::current();
    let fg = |e: Effort| e.style(t).get_fg_color();
    let rgb = |r, g, b| Some(Color::Rgb(RgbColor(r, g, b)));
    assert_eq!(fg(Effort::Low), rgb(0x99, 0xda, 0x3d));
    assert_eq!(fg(Effort::Medium), rgb(0xf9, 0xcb, 0x52));
    assert_eq!(fg(Effort::High), rgb(0xde, 0x93, 0x5f));
    assert_eq!(fg(Effort::XHigh), rgb(0xf0, 0x94, 0x79));
    assert!(Effort::Max.style(t).get_effects().contains(Effects::BOLD));
  }
}
