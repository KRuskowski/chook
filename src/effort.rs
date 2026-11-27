//! How much effort the model should spend on an answer.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
  Low,
  Medium,
  High,
  XHigh,
  Max,
}

impl Effort {
  /// The name on the wire, e.g. `output_config.effort` of the Claude API.
  pub fn as_str(self) -> &'static str {
    match self {
      Effort::Low => "low",
      Effort::Medium => "medium",
      Effort::High => "high",
      Effort::XHigh => "xhigh",
      Effort::Max => "max",
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn wire_names_match_serde() {
    for e in [
      Effort::Low,
      Effort::Medium,
      Effort::High,
      Effort::XHigh,
      Effort::Max,
    ] {
      assert_eq!(serde_json::to_value(e).unwrap(), e.as_str());
    }
  }
}
