//! Conversions between chook's own types and those of the protocol.

use chook_protocol as p;

use crate::effort::Effort;
use crate::models::{Info, Price, Tier};
use crate::permissions::Mode;
use crate::workspace::State;

impl From<Effort> for p::Effort {
  fn from(e: Effort) -> p::Effort {
    match e {
      Effort::Low => p::Effort::Low,
      Effort::Medium => p::Effort::Medium,
      Effort::High => p::Effort::High,
      Effort::XHigh => p::Effort::Xhigh,
      Effort::Max => p::Effort::Max,
    }
  }
}

impl From<p::Effort> for Effort {
  fn from(e: p::Effort) -> Effort {
    match e {
      p::Effort::Low => Effort::Low,
      p::Effort::Medium => Effort::Medium,
      p::Effort::High => Effort::High,
      p::Effort::Xhigh => Effort::XHigh,
      p::Effort::Max => Effort::Max,
    }
  }
}

impl From<Mode> for p::Mode {
  fn from(m: Mode) -> p::Mode {
    match m {
      Mode::Chat => p::Mode::Chat,
      Mode::Plan => p::Mode::Plan,
      Mode::Ask => p::Mode::Ask,
      Mode::AutoEdit => p::Mode::AutoEdit,
      Mode::Yolo => p::Mode::Yolo,
    }
  }
}

impl From<p::Mode> for Mode {
  fn from(m: p::Mode) -> Mode {
    match m {
      p::Mode::Chat => Mode::Chat,
      p::Mode::Plan => Mode::Plan,
      p::Mode::Ask => Mode::Ask,
      p::Mode::AutoEdit => Mode::AutoEdit,
      p::Mode::Yolo => Mode::Yolo,
    }
  }
}

impl From<Tier> for p::Tier {
  fn from(t: Tier) -> p::Tier {
    match t {
      Tier::Light => p::Tier::Light,
      Tier::Standard => p::Tier::Standard,
      Tier::Frontier => p::Tier::Frontier,
    }
  }
}

impl From<p::Tier> for Tier {
  fn from(t: p::Tier) -> Tier {
    match t {
      p::Tier::Light => Tier::Light,
      p::Tier::Standard => Tier::Standard,
      p::Tier::Frontier => Tier::Frontier,
    }
  }
}

impl From<Price> for p::Price {
  fn from(price: Price) -> p::Price {
    p::Price {
      input: price.input,
      output: price.output,
    }
  }
}

impl From<State> for p::HelperState {
  fn from(s: State) -> p::HelperState {
    match s {
      State::Created => p::HelperState::Created,
      State::Queued => p::HelperState::Queued,
      State::Running => p::HelperState::Running,
      State::Done => p::HelperState::Done,
      State::Failed => p::HelperState::Failed,
      State::Timeout => p::HelperState::Timeout,
      State::Interrupted => p::HelperState::Interrupted,
      State::Merged => p::HelperState::Merged,
    }
  }
}

/// What chook knows about the model `id`, for lists.
pub fn model_info(id: &str, current: bool) -> p::ModelInfo {
  let info: Info = crate::models::info(id);
  p::ModelInfo {
    id: id.to_string(),
    tier: info.tier.map(Into::into),
    levels: info.levels.iter().map(|&l| l.into()).collect(),
    default_level: info.default.map(Into::into),
    start_level: info.start_level().map(Into::into),
    price: info.price.map(Into::into),
    current,
  }
}

/// The protocol's form of a saved conversation.
pub fn session_summary(s: &crate::store::Summary) -> p::SessionSummary {
  p::SessionSummary {
    id: s.id.clone(),
    title: s.title.clone(),
    updated: s.updated.to_rfc3339(),
    model: s.model.clone(),
    provider: s.provider.clone(),
    messages: s.messages as u64,
    root: s.root.clone(),
  }
}

/// Back from the protocol's form, for clients that use chook's own
/// formatting (`2 h ago · model · ...`).
pub fn summary_of(s: &p::SessionSummary) -> crate::store::Summary {
  let updated = chrono::DateTime::parse_from_rfc3339(&s.updated)
    .map(|d| d.with_timezone(&chrono::Local))
    .unwrap_or_else(|_| chrono::Local::now());
  crate::store::Summary {
    id: s.id.clone(),
    title: s.title.clone(),
    updated,
    model: s.model.clone(),
    provider: s.provider.clone(),
    messages: s.messages as usize,
    root: s.root.clone(),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn efforts_and_modes_round_trip() {
    for e in Effort::ALL {
      assert_eq!(Effort::from(p::Effort::from(e)), e);
    }
    for m in Mode::ALL {
      assert_eq!(Mode::from(p::Mode::from(m)), m);
      // The same names on the wire as on the command line.
      assert_eq!(
        serde_json::to_value(p::Mode::from(m)).unwrap(),
        serde_json::json!(m.name())
      );
    }
  }

  #[test]
  fn summaries_round_trip() {
    let s = crate::store::Summary {
      id: "2026-01-01_10-00-00".into(),
      title: "t".into(),
      updated: chrono::Local::now(),
      model: "m".into(),
      provider: "p".into(),
      messages: 3,
      root: Some("/x".into()),
    };
    let back = summary_of(&session_summary(&s));
    assert_eq!(back.id, s.id);
    assert_eq!(back.messages, 3);
    assert_eq!(back.updated.timestamp(), s.updated.timestamp());
  }
}
