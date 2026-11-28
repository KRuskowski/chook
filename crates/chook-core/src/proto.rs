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
/// The messages of a conversation as `session/history` sends them: tool
/// calls with the titles of the terminal's lines, tool results cut to
/// their one-line summary.
pub fn history(conv: &crate::store::Conversation) -> p::History {
  use std::collections::HashMap;
  let mut tool_names: HashMap<&str, &str> = HashMap::new();
  let mut messages = Vec::new();
  for e in &conv.messages {
    let role = match e.role.as_str() {
      "user" => p::HistoryRole::User,
      "assistant" => p::HistoryRole::Assistant,
      "tool" => p::HistoryRole::Tool,
      _ => continue,
    };
    let calls: Vec<p::HistoryToolCall> = e
      .tool_calls
      .iter()
      .flatten()
      .map(|c| {
        tool_names.insert(&c.id, &c.name);
        p::HistoryToolCall {
          id: c.id.clone(),
          name: c.name.clone(),
          title: crate::agent::describe(c, None),
        }
      })
      .collect();
    let text = if role == p::HistoryRole::Tool {
      let name = e
        .tool_call_id
        .as_deref()
        .and_then(|id| tool_names.get(id))
        .copied()
        .unwrap_or("");
      crate::agent::result_summary(name, &e.content)
        .unwrap_or_else(|| crate::engine::preview(&e.content, 160))
    } else {
      e.content.clone()
    };
    messages.push(p::HistoryMessage {
      role,
      text,
      model: e.model.clone(),
      interrupted: e.interrupted,
      tool_calls: calls,
      tool_call_id: e.tool_call_id.clone(),
      is_error: e.is_error,
    });
  }
  p::History {
    id: conv.id.clone(),
    title: (!conv.messages.is_empty()).then(|| conv.title()),
    messages,
  }
}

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

// The memory.

impl From<crate::memory::RegionKind> for p::MemoryRegionKind {
  fn from(k: crate::memory::RegionKind) -> p::MemoryRegionKind {
    use crate::memory::RegionKind as R;
    match k {
      R::Global => p::MemoryRegionKind::Global,
      R::Project => p::MemoryRegionKind::Project,
      R::Workspace => p::MemoryRegionKind::Workspace,
      R::Session => p::MemoryRegionKind::Session,
    }
  }
}

impl From<p::MemoryRegionKind> for crate::memory::RegionKind {
  fn from(k: p::MemoryRegionKind) -> crate::memory::RegionKind {
    use crate::memory::RegionKind as R;
    match k {
      p::MemoryRegionKind::Global => R::Global,
      p::MemoryRegionKind::Project => R::Project,
      p::MemoryRegionKind::Workspace => R::Workspace,
      p::MemoryRegionKind::Session => R::Session,
    }
  }
}

impl From<crate::memory::Kind> for p::MemoryKind {
  fn from(k: crate::memory::Kind) -> p::MemoryKind {
    use crate::memory::Kind as K;
    match k {
      K::User => p::MemoryKind::User,
      K::Feedback => p::MemoryKind::Feedback,
      K::Project => p::MemoryKind::Project,
      K::Reference => p::MemoryKind::Reference,
      K::Note => p::MemoryKind::Note,
    }
  }
}

impl From<p::MemoryKind> for crate::memory::Kind {
  fn from(k: p::MemoryKind) -> crate::memory::Kind {
    use crate::memory::Kind as K;
    match k {
      p::MemoryKind::User => K::User,
      p::MemoryKind::Feedback => K::Feedback,
      p::MemoryKind::Project => K::Project,
      p::MemoryKind::Reference => K::Reference,
      p::MemoryKind::Note => K::Note,
    }
  }
}

impl From<crate::memory::Via> for p::MemoryVia {
  fn from(v: crate::memory::Via) -> p::MemoryVia {
    use crate::memory::Via as V;
    match v {
      V::Text => p::MemoryVia::Text,
      V::Entity => p::MemoryVia::Entity,
      V::Link => p::MemoryVia::Link,
      V::Top => p::MemoryVia::Top,
    }
  }
}

/// Seconds since the epoch as RFC 3339.
fn rfc3339(ts: i64) -> String {
  chrono::DateTime::from_timestamp(ts, 0)
    .map(|d| d.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
    .unwrap_or_default()
}

pub fn memory_fact(f: &crate::memory::Fact) -> p::MemoryFact {
  p::MemoryFact {
    name: f.name.clone(),
    kind: f.kind.into(),
    region: f.region.into(),
    region_label: f.region_label.clone(),
    description: f.description.clone(),
    importance: f.importance,
    source: f.source.clone(),
    created: rfc3339(f.created_at),
    updated: rfc3339(f.updated_at),
    last_used: f.last_used_at.map(rfc3339),
    use_count: u64::try_from(f.use_count).unwrap_or(0),
    superseded: f.superseded_by.is_some(),
  }
}

pub fn memory_details(d: &crate::memory::FactDetails) -> p::MemoryFactDetails {
  let links = |list: &[(crate::memory::Rel, String)]| -> Vec<p::MemoryLink> {
    list
      .iter()
      .map(|(rel, name)| p::MemoryLink {
        rel: rel.as_str().to_string(),
        name: name.clone(),
      })
      .collect()
  };
  p::MemoryFactDetails {
    fact: memory_fact(&d.fact),
    body: d.fact.body.clone(),
    links_out: links(&d.links_out),
    links_in: links(&d.links_in),
    about: d.about.iter().map(|e| e.to_string()).collect(),
    dangling: d.dangling.clone(),
    superseded_by: d.superseded_by.as_ref().map(|(n, _)| n.clone()),
    superseded_reason: d.superseded_by.as_ref().and_then(|(_, r)| r.clone()),
  }
}

pub fn memory_recalled(r: &crate::memory::Recalled) -> p::MemoryRecalled {
  p::MemoryRecalled {
    fact: memory_fact(&r.fact),
    score: r.score,
    via: r.via.into(),
    reasons: r.reasons.clone(),
  }
}

pub fn memory_remembered(r: &crate::memory::Remembered) -> p::MemoryRemembered {
  p::MemoryRemembered {
    fact: memory_fact(&r.fact),
    created: r.created,
    links: r.links.clone(),
    dangling: r.dangling.clone(),
    also_in: r.also_in.clone(),
    similar: r.similar.iter().map(|(n, _)| n.clone()).collect(),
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
