//! Tool call ids the way each API takes them. A conversation can hold
//! calls of several models (the user switched models halfway), and the
//! ids one provider made are not always ones another accepts: Mistral's
//! API takes only nine letters and digits, the Claude API only letters,
//! digits, `_` and `-`. Before a request, the ids that do not fit are
//! replaced, the same way in the assistant's calls and in the results
//! that answer them. The saved conversation keeps the original ids.

use std::collections::{HashMap, HashSet};

use sha2::{Digest, Sha256};

use crate::client::Message;
use crate::config::Protocol;

/// What a provider accepts as a tool call id.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IdRule {
  /// Any text (OpenAI and most OpenAI-compatible servers).
  Free,
  /// The Claude API: `^[a-zA-Z0-9_-]+$`.
  Anthropic,
  /// Mistral's API: exactly nine of `a-z`, `A-Z`, `0-9`.
  Mistral,
}

const BASE62: &[u8] =
  b"0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ";

impl IdRule {
  /// The rule for `model` on a provider speaking `protocol`; `mistral`
  /// when the provider already refused an id with Mistral's message.
  pub fn for_model(protocol: Protocol, model: &str, mistral: bool) -> IdRule {
    match protocol {
      Protocol::Anthropic => IdRule::Anthropic,
      Protocol::OpenAi if mistral || crate::models::is_mistral(model) => {
        IdRule::Mistral
      }
      Protocol::OpenAi => IdRule::Free,
    }
  }

  pub fn accepts(self, id: &str) -> bool {
    match self {
      IdRule::Free => true,
      IdRule::Anthropic => {
        !id.is_empty()
          && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
      }
      IdRule::Mistral => {
        id.len() == 9 && id.bytes().all(|b| b.is_ascii_alphanumeric())
      }
    }
  }

  /// An id this rule accepts for `id`; `attempt` > 0 gives other ones
  /// for when the first is taken.
  fn derive(self, id: &str, attempt: u32) -> String {
    let digest = Sha256::digest(format!("{id}\0{attempt}").as_bytes());
    let hashed = |n: usize| -> String {
      digest
        .iter()
        .take(n)
        .map(|b| BASE62[usize::from(*b) % BASE62.len()] as char)
        .collect()
    };
    match self {
      IdRule::Free => id.to_string(),
      IdRule::Mistral => hashed(9),
      IdRule::Anthropic => {
        let clean: String = id
          .chars()
          .map(|c| {
            if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
              c
            } else {
              '_'
            }
          })
          .collect();
        match (clean.is_empty(), attempt) {
          (true, _) => format!("call_{}", hashed(12)),
          (false, 0) => clean,
          (false, _) => format!("{clean}_{}", hashed(8)),
        }
      }
    }
  }
}

/// `messages` with every tool call id `rule` refuses replaced by one it
/// accepts, consistently in calls and results; None when all fit. The
/// replacement depends only on the old id (and on the ids already in
/// use, which it never collides with), so every request of a
/// conversation sends the same ids.
pub fn fit(messages: &[Message], rule: IdRule) -> Option<Vec<Message>> {
  let ids = || {
    messages.iter().flat_map(|m| {
      m.tool_calls
        .iter()
        .flatten()
        .map(|c| c.id.as_str())
        .chain(m.tool_call_id.as_deref())
    })
  };
  if ids().all(|id| rule.accepts(id)) {
    return None;
  }
  let mut taken: HashSet<String> = ids()
    .filter(|id| rule.accepts(id))
    .map(str::to_string)
    .collect();
  let mut map: HashMap<String, String> = HashMap::new();
  for id in ids() {
    if rule.accepts(id) || map.contains_key(id) {
      continue;
    }
    let mut attempt = 0;
    let new = loop {
      let candidate = rule.derive(id, attempt);
      if !taken.contains(&candidate) {
        break candidate;
      }
      attempt += 1;
    };
    taken.insert(new.clone());
    map.insert(id.to_string(), new);
  }
  let swap = |id: &mut String| {
    if let Some(new) = map.get(id.as_str()) {
      *id = new.clone();
    }
  };
  let mut out = messages.to_vec();
  for m in &mut out {
    for c in m.tool_calls.iter_mut().flatten() {
      swap(&mut c.id);
    }
    if let Some(id) = &mut m.tool_call_id {
      swap(id);
    }
  }
  Some(out)
}

/// True when an error answer is Mistral's refusal of a tool call id
/// ("Tool call id was call_2135193814539691288 but must be a-z, A-Z,
/// 0-9, with a length of 9."), also when a gateway passes it on.
pub fn is_mistral_id_error(body: &str) -> bool {
  let lower = body.to_lowercase();
  lower.contains("tool call id") && lower.contains("length of 9")
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::client::ToolCall;

  fn calls(ids: &[&str]) -> Message {
    let mut m = Message::new("assistant", "");
    m.tool_calls = Some(
      ids
        .iter()
        .map(|id| ToolCall {
          id: id.to_string(),
          name: "read_file".into(),
          arguments: "{}".into(),
        })
        .collect(),
    );
    m
  }

  fn result(id: &str) -> Message {
    let mut m = Message::new("tool", "text");
    m.tool_call_id = Some(id.into());
    m
  }

  /// A conversation with Gemini's calls (`call_<digits>`), one of
  /// Claude's and one of a server that puts dots and colons in its ids.
  fn mixed() -> Vec<Message> {
    vec![
      Message::new("user", "q"),
      calls(&["call_2135193814539691288", "call_99"]),
      result("call_2135193814539691288"),
      result("call_99"),
      calls(&["toolu_01AbC-x_y"]),
      result("toolu_01AbC-x_y"),
      calls(&["functions.search:0"]),
      result("functions.search:0"),
    ]
  }

  fn all_ids(messages: &[Message]) -> Vec<String> {
    messages
      .iter()
      .flat_map(|m| {
        m.tool_calls
          .iter()
          .flatten()
          .map(|c| c.id.clone())
          .chain(m.tool_call_id.clone())
      })
      .collect()
  }

  /// Every result still answers the call before it, under the new id.
  fn assert_paired(messages: &[Message]) {
    let mut open: Vec<String> = Vec::new();
    for m in messages {
      if let Some(calls) = &m.tool_calls {
        open = calls.iter().map(|c| c.id.clone()).collect();
      }
      if let Some(id) = &m.tool_call_id {
        assert!(open.contains(id), "{id} answers no call in {open:?}");
      }
    }
  }

  #[test]
  fn gemini_ids_become_mistral_ids() {
    let sent = fit(&mixed(), IdRule::Mistral).unwrap();
    let ids = all_ids(&sent);
    assert!(ids.iter().all(|id| IdRule::Mistral.accepts(id)), "{ids:?}");
    assert_paired(&sent);
    let distinct: HashSet<&String> = ids.iter().collect();
    assert_eq!(distinct.len(), 4, "{ids:?}");
    // The same for every request: the mapping depends on the old id only.
    assert_eq!(fit(&mixed(), IdRule::Mistral).unwrap(), sent);
    // Only the ids changed.
    assert_eq!(sent[0], mixed()[0]);
    assert_eq!(sent[2].content, "text");
  }

  #[test]
  fn foreign_ids_become_claude_ids() {
    let sent = fit(&mixed(), IdRule::Anthropic).unwrap();
    let ids = all_ids(&sent);
    assert!(
      ids.iter().all(|id| IdRule::Anthropic.accepts(id)),
      "{ids:?}"
    );
    assert_paired(&sent);
    // Ids that fit stay as they are.
    assert_eq!(ids[0], "call_2135193814539691288");
    assert_eq!(ids[4], "toolu_01AbC-x_y");
    assert_eq!(ids[6], "functions_search_0");
  }

  #[test]
  fn mistral_ids_go_anywhere_unchanged() {
    let from_mistral = vec![
      Message::new("user", "q"),
      calls(&["Ab3dE6gH9"]),
      result("Ab3dE6gH9"),
    ];
    for rule in [IdRule::Mistral, IdRule::Anthropic, IdRule::Free] {
      assert_eq!(fit(&from_mistral, rule), None, "{rule:?}");
    }
    assert_eq!(fit(&mixed(), IdRule::Free), None);
  }

  #[test]
  fn replacements_never_collide() {
    // `a.b` and `a:b` both clean up to `a_b`, which is also taken.
    let messages = vec![
      calls(&["a_b", "a.b", "a:b"]),
      result("a_b"),
      result("a.b"),
      result("a:b"),
    ];
    let sent = fit(&messages, IdRule::Anthropic).unwrap();
    let ids = all_ids(&sent);
    assert_eq!(ids[0], "a_b");
    assert_eq!(ids[..3], ids[3..]);
    let distinct: HashSet<&String> = ids[..3].iter().collect();
    assert_eq!(distinct.len(), 3, "{ids:?}");
    assert!(
      ids.iter().all(|id| IdRule::Anthropic.accepts(id)),
      "{ids:?}"
    );
  }

  #[test]
  fn rules_by_model_and_protocol() {
    for m in ["mistral-medium", "codestral-2501", "vertex/devstral-small"] {
      assert_eq!(
        IdRule::for_model(Protocol::OpenAi, m, false),
        IdRule::Mistral,
        "{m}"
      );
    }
    assert_eq!(
      IdRule::for_model(Protocol::OpenAi, "gemini", false),
      IdRule::Free
    );
    // A model name that does not say Mistral, after its refusal.
    assert_eq!(
      IdRule::for_model(Protocol::OpenAi, "company-fast", true),
      IdRule::Mistral
    );
    assert_eq!(
      IdRule::for_model(Protocol::Anthropic, "claude-opus-5-5", false),
      IdRule::Anthropic
    );
  }

  #[test]
  fn mistral_refusal_is_recognized() {
    let body = concat!(
      r#"{"error":{"message":"litellm.BadRequestError: Vertex_aiException "#,
      r#"BadRequestError - b'Tool call id was call_2135193814539691288 but "#,
      r#"must be a-z, A-Z, 0-9, with a length of 9.'","code":"400"}}"#
    );
    assert!(is_mistral_id_error(body));
    assert!(!is_mistral_id_error(r#"{"error":{"message":"bad tool"}}"#));
  }
}
