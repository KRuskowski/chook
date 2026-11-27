//! Built-in providers. Order matters: when no provider is chosen, the first
//! one whose key is available is used.

use crate::config::{Auth, KeySource, ProviderDef};

fn preset(
  name: &str,
  url: &str,
  key_env: Option<&str>,
  auth: Auth,
  model: Option<&str>,
) -> ProviderDef {
  ProviderDef {
    name: name.into(),
    url: url.into(),
    auth,
    model: model.map(Into::into),
    system: None,
    key: KeySource {
      key_env: key_env.map(Into::into),
      ..KeySource::default()
    },
  }
}

pub fn presets() -> Vec<ProviderDef> {
  vec![
    preset(
      "openai",
      "https://api.openai.com/v1",
      Some("OPENAI_API_KEY"),
      Auth::Bearer,
      Some("gpt-4.1-mini"),
    ),
    preset(
      "anthropic",
      "https://api.anthropic.com/v1",
      Some("ANTHROPIC_API_KEY"),
      Auth::Bearer,
      None,
    ),
    preset(
      "gemini",
      "https://generativelanguage.googleapis.com/v1beta/openai",
      Some("GEMINI_API_KEY"),
      Auth::Bearer,
      Some("gemini-2.5-flash"),
    ),
    preset(
      "mistral",
      "https://api.mistral.ai/v1",
      Some("MISTRAL_API_KEY"),
      Auth::Bearer,
      Some("mistral-small-latest"),
    ),
    preset(
      "openrouter",
      "https://openrouter.ai/api/v1",
      Some("OPENROUTER_API_KEY"),
      Auth::Bearer,
      None,
    ),
    preset(
      "ollama",
      "http://localhost:11434/v1",
      None,
      Auth::None,
      None,
    ),
  ]
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn names_are_unique() {
    let mut names: Vec<String> =
      presets().into_iter().map(|p| p.name).collect();
    let n = names.len();
    names.sort();
    names.dedup();
    assert_eq!(names.len(), n);
  }

  #[test]
  fn urls_have_no_trailing_slash() {
    for p in presets() {
      assert!(!p.url.ends_with('/'), "{}", p.name);
    }
  }
}
