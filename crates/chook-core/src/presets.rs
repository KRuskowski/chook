//! Built-in providers. Order matters: when no provider is chosen, the first
//! one whose key is available is used.
//!
//! Each entry was checked against the provider's own documentation (see
//! docs/providers.md for the pages). Default models are a cheap, current
//! model, preferably an alias that the provider moves forward itself.
//! Aggregators (OpenRouter, Together) have no default: pick one with `-m`.

use crate::config::{
  ANTHROPIC_KEY_HEADER, Auth, KeySource, Protocol, ProviderDef,
};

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
    protocol: Protocol::OpenAi,
    auth,
    headers: Default::default(),
    model: model.map(Into::into),
    system: None,
    key: KeySource {
      key_env: key_env.map(Into::into),
      ..KeySource::default()
    },
    embedding_model: None,
    embedding_dimensions: None,
  }
}

/// A preset with an embedding model (for `[memory] embeddings = {
/// provider = ... }`; never used unless configured).
fn with_embeddings(mut def: ProviderDef, model: &str) -> ProviderDef {
  def.embedding_model = Some(model.into());
  def
}

pub fn presets() -> Vec<ProviderDef> {
  vec![
    with_embeddings(
      preset(
        "openai",
        "https://api.openai.com/v1",
        Some("OPENAI_API_KEY"),
        Auth::Bearer,
        Some("gpt-6-luna"),
      ),
      "text-embedding-3-small",
    ),
    // The Claude API in its own protocol (the Messages API): the root
    // URL, to which the client appends /v1/messages and /v1/models. API
    // keys go in the x-api-key header, as in Anthropic's examples.
    ProviderDef {
      protocol: Protocol::Anthropic,
      ..preset(
        "anthropic",
        "https://api.anthropic.com",
        Some("ANTHROPIC_API_KEY"),
        Auth::Header(ANTHROPIC_KEY_HEADER.into()),
        Some("claude-opus-5-5"),
      )
    },
    // `gemini-flash-latest` is moved to each new Flash release by Google.
    with_embeddings(
      preset(
        "gemini",
        "https://generativelanguage.googleapis.com/v1beta/openai",
        Some("GEMINI_API_KEY"),
        Auth::Bearer,
        Some("gemini-flash-latest"),
      ),
      "gemini-embedding-001",
    ),
    with_embeddings(
      preset(
        "mistral",
        "https://api.mistral.ai/v1",
        Some("MISTRAL_API_KEY"),
        Auth::Bearer,
        Some("mistral-small-latest"),
      ),
      "mistral-embed",
    ),
    // DeepSeek documents its base URL without /v1.
    preset(
      "deepseek",
      "https://api.deepseek.com",
      Some("DEEPSEEK_API_KEY"),
      Auth::Bearer,
      Some("deepseek-flash"),
    ),
    preset(
      "groq",
      "https://api.groq.com/openai/v1",
      Some("GROQ_API_KEY"),
      Auth::Bearer,
      Some("openai/gpt-oss-120b"),
    ),
    preset(
      "xai",
      "https://api.x.ai/v1",
      Some("XAI_API_KEY"),
      Auth::Bearer,
      Some("grok-4.3"),
    ),
    preset(
      "openrouter",
      "https://openrouter.ai/api/v1",
      Some("OPENROUTER_API_KEY"),
      Auth::Bearer,
      None,
    ),
    preset(
      "together",
      "https://api.together.ai/v1",
      Some("TOGETHER_API_KEY"),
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

  #[test]
  fn every_preset_has_a_key_or_needs_none() {
    for p in presets() {
      assert_eq!(
        p.key.key_env.is_none(),
        p.auth == Auth::None,
        "{}: key_env must be set exactly when a key is sent",
        p.name
      );
      if let Some(var) = &p.key.key_env {
        assert!(var.ends_with("_API_KEY"), "{}: {var}", p.name);
      }
    }
  }

  #[test]
  fn hosted_presets_use_https() {
    for p in presets().into_iter().filter(|p| p.auth != Auth::None) {
      assert!(p.url.starts_with("https://"), "{}", p.name);
    }
  }

  /// Network check that every hosted preset URL is the API (not a 404):
  /// `GET <url>/models` with a made-up key must be refused (400/401/403),
  /// or answered, for providers whose model list is public. Run with
  /// `cargo test -- --ignored presets_answer`.
  #[tokio::test]
  #[ignore = "needs internet access"]
  async fn presets_answer_unauthenticated() {
    let http = reqwest::Client::new();
    let mut bad = Vec::new();
    for p in presets()
      .into_iter()
      .filter(|p| p.auth != Auth::None && p.protocol == Protocol::OpenAi)
    {
      let status = http
        .get(format!("{}/models", p.url))
        .bearer_auth("chook-invalid-key")
        .send()
        .await
        .map(|r| r.status().as_u16());
      println!("{:<11} {:?}", p.name, status);
      if !matches!(status, Ok(200 | 400 | 401 | 403)) {
        bad.push((p.name, status.map_err(|e| e.to_string())));
      }
    }
    assert!(bad.is_empty(), "{bad:?}");
  }
}
