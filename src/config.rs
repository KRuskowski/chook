//! Providers, keys and defaults.
//!
//! A provider is any OpenAI-compatible endpoint: a base URL, a key, how the
//! key is sent, and a default model. Providers come from the built-in
//! presets (see `presets.rs`) and from the config file, where a section with
//! a preset's name overrides individual fields of that preset.
//!
//! Which provider is used: `-p/--provider`, else `CHOOK_PROVIDER`, else
//! `default` in the config file, else the first preset whose key is
//! available. `--url` (or `CHOOK_URL`) skips all of this and talks to that
//! URL directly, with the key from `CHOOK_API_KEY`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};
use serde::Deserialize;

use crate::presets;

pub const PROVIDER_ENV: &str = "CHOOK_PROVIDER";
pub const API_KEY_ENV: &str = "CHOOK_API_KEY";

/// How the key travels with each request.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Auth {
  /// `Authorization: Bearer <key>` (OpenAI and nearly everyone else).
  #[default]
  Bearer,
  /// A custom header, e.g. `{ header = "x-goog-api-key" }`.
  Header(String),
  /// A URL query parameter, e.g. `{ query = "key" }`.
  Query(String),
  /// No key at all (local servers such as Ollama).
  None,
}

/// Where the key comes from. The first one set wins, in this order.
#[derive(Debug, Clone, Default, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct KeySource {
  /// The key itself (least safe; prefer the others).
  pub key: Option<String>,
  /// Environment variable holding the key.
  pub key_env: Option<String>,
  /// File containing the key; `~/` is expanded.
  pub key_file: Option<String>,
  /// Command that prints the key, e.g. `pass show openai`.
  pub key_cmd: Option<String>,
}

/// One provider section as written in the config file. Every field is
/// optional so a section can override just part of a preset.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderConfig {
  pub url: Option<String>,
  pub auth: Option<Auth>,
  pub model: Option<String>,
  pub system: Option<String>,
  #[serde(flatten)]
  pub key: KeySource,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileConfig {
  /// Provider used when none is chosen explicitly.
  pub default: Option<String>,
  /// System prompt for every provider unless the provider sets its own.
  pub system: Option<String>,
  #[serde(default)]
  pub providers: BTreeMap<String, ProviderConfig>,
}

/// A provider with everything resolved except the key.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderDef {
  pub name: String,
  pub url: String,
  pub auth: Auth,
  pub model: Option<String>,
  pub system: Option<String>,
  pub key: KeySource,
}

/// The provider chosen for this run, key included.
#[derive(Debug, Clone)]
pub struct Provider {
  pub name: String,
  pub url: String,
  pub auth: Auth,
  pub key: Option<String>,
  pub model: Option<String>,
  pub system: Option<String>,
}

/// Values given on the command line (or via their environment variables).
#[derive(Debug, Default)]
pub struct Overrides {
  pub provider: Option<String>,
  pub url: Option<String>,
  pub model: Option<String>,
  pub system: Option<String>,
}

pub fn config_path() -> Option<PathBuf> {
  dirs::config_dir().map(|d| d.join("chook").join("config.toml"))
}

// Used by the conversation store (chook-repl).
#[allow(dead_code)]
pub fn data_dir() -> Option<PathBuf> {
  dirs::data_dir().map(|d| d.join("chook"))
}

pub fn expand_tilde(path: &str) -> PathBuf {
  match path.strip_prefix("~/").zip(dirs::home_dir()) {
    Some((rest, home)) => home.join(rest),
    None => PathBuf::from(path),
  }
}

pub fn load_file_config() -> Result<FileConfig> {
  match config_path() {
    Some(path) => read_file_config(&path),
    None => Ok(FileConfig::default()),
  }
}

fn read_file_config(path: &Path) -> Result<FileConfig> {
  match std::fs::read_to_string(path) {
    Ok(text) => parse_file_config(&text)
      .with_context(|| format!("invalid config file {}", path.display())),
    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
      Ok(FileConfig::default())
    }
    Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
  }
}

pub fn parse_file_config(text: &str) -> Result<FileConfig> {
  Ok(toml::from_str(text)?)
}

impl KeySource {
  fn is_set(&self) -> bool {
    self.key.is_some()
      || self.key_env.is_some()
      || self.key_file.is_some()
      || self.key_cmd.is_some()
  }

  /// Fields set in `over` replace the whole source, so a config section
  /// that names `key_file` is not shadowed by the preset's `key_env`.
  fn overlay(&self, over: &KeySource) -> KeySource {
    if over.is_set() {
      over.clone()
    } else {
      self.clone()
    }
  }

  /// True when a key can be obtained without running anything.
  pub fn looks_available(&self) -> bool {
    if self.key.is_some() || self.key_cmd.is_some() {
      return true;
    }
    if let Some(var) = &self.key_env
      && std::env::var(var).is_ok_and(|v| !v.trim().is_empty())
    {
      return true;
    }
    if let Some(file) = &self.key_file {
      return expand_tilde(file).is_file();
    }
    false
  }

  /// Fetches the key. `Ok(None)` means no source is configured.
  pub fn resolve(&self) -> Result<Option<String>> {
    if let Some(key) = &self.key {
      return Ok(Some(key.trim().to_string()));
    }
    if let Some(var) = &self.key_env
      && let Ok(v) = std::env::var(var)
      && !v.trim().is_empty()
    {
      return Ok(Some(v.trim().to_string()));
    }
    if let Some(file) = &self.key_file {
      let path = expand_tilde(file);
      if path.is_file() || self.key_cmd.is_none() {
        let key = std::fs::read_to_string(&path).with_context(|| {
          format!("cannot read key file {}", path.display())
        })?;
        let key = key.trim().to_string();
        if key.is_empty() {
          bail!("key file {} is empty", path.display());
        }
        return Ok(Some(key));
      }
    }
    if let Some(cmd) = &self.key_cmd {
      return run_key_cmd(cmd).map(Some);
    }
    if let Some(var) = &self.key_env {
      bail!("environment variable {var} is not set");
    }
    Ok(None)
  }
}

fn run_key_cmd(cmd: &str) -> Result<String> {
  let output = if cfg!(windows) {
    Command::new("cmd").args(["/C", cmd]).output()
  } else {
    Command::new("sh").args(["-c", cmd]).output()
  }
  .with_context(|| format!("cannot run key_cmd `{cmd}`"))?;
  if !output.status.success() {
    bail!(
      "key_cmd `{cmd}` failed: {}",
      String::from_utf8_lossy(&output.stderr).trim()
    );
  }
  let key = String::from_utf8_lossy(&output.stdout).trim().to_string();
  if key.is_empty() {
    bail!("key_cmd `{cmd}` printed nothing");
  }
  Ok(key)
}

/// Merges built-in presets with the config file's provider sections.
pub fn all_providers(file: &FileConfig) -> Vec<ProviderDef> {
  let mut defs: Vec<ProviderDef> = presets::presets();
  for (name, cfg) in &file.providers {
    match defs.iter_mut().find(|d| &d.name == name) {
      Some(def) => {
        if let Some(url) = &cfg.url {
          def.url = url.clone();
        }
        if let Some(auth) = &cfg.auth {
          def.auth = auth.clone();
        }
        if cfg.model.is_some() {
          def.model = cfg.model.clone();
        }
        if cfg.system.is_some() {
          def.system = cfg.system.clone();
        }
        def.key = def.key.overlay(&cfg.key);
      }
      None => defs.push(ProviderDef {
        name: name.clone(),
        url: cfg.url.clone().unwrap_or_default(),
        auth: cfg.auth.clone().unwrap_or_default(),
        model: cfg.model.clone(),
        system: cfg.system.clone(),
        key: cfg.key.clone(),
      }),
    }
  }
  defs
}

/// Picks the provider for this run (without fetching its key).
pub fn select_provider(
  file: &FileConfig,
  overrides: &Overrides,
) -> Result<ProviderDef> {
  if let Some(url) = &overrides.url {
    return Ok(ProviderDef {
      name: "custom".into(),
      url: url.clone(),
      auth: Auth::Bearer,
      model: None,
      system: None,
      key: KeySource {
        key_env: Some(API_KEY_ENV.into()),
        ..KeySource::default()
      },
    });
  }
  let defs = all_providers(file);
  let wanted = overrides
    .provider
    .clone()
    .or_else(|| std::env::var(PROVIDER_ENV).ok().filter(|s| !s.is_empty()))
    .or_else(|| file.default.clone());
  if let Some(name) = wanted {
    return defs.into_iter().find(|d| d.name == name).with_context(|| {
      format!("unknown provider `{name}`; see `chook --providers`")
    });
  }
  // Preset order is the preference order for auto-detection.
  defs.into_iter().find(|d| d.key.looks_available()).context(
    "no provider is set up. Set an API key variable such as \
     OPENAI_API_KEY or MISTRAL_API_KEY, or run `chook --init-config`; \
     `chook --providers` shows what is available",
  )
}

impl Provider {
  pub fn load(overrides: Overrides) -> Result<Provider> {
    let file = load_file_config()?;
    let def = select_provider(&file, &overrides)?;
    if def.url.is_empty() {
      bail!("provider `{}` has no url in the config file", def.name);
    }
    let key = def
      .key
      .resolve()
      .with_context(|| format!("no key for provider `{}`", def.name))?;
    if key.is_none() && def.auth != Auth::None {
      bail!(
        "provider `{}` needs a key: set key_env, key_file, key_cmd or key \
         in its config section",
        def.name
      );
    }
    let system = overrides.system.or(def.system).or(file.system.clone());
    Ok(Provider {
      name: def.name,
      url: def.url.trim_end_matches('/').to_string(),
      auth: def.auth,
      key,
      model: overrides.model.or(def.model),
      system,
    })
  }
}

pub const TEMPLATE: &str = r#"# chook configuration.
#
# Built-in providers (see `chook --providers`) work without any entry here
# as soon as their API key variable is set. A [providers.<name>] section
# with a built-in name overrides just the fields you write; any other name
# defines a new provider.

# Provider used when you don't pass -p (otherwise: the first one with a key).
# default = "openai"

# System prompt for every provider (a provider's own `system` wins).
# system = "Answer briefly. Use metric units."

# Keys: give exactly one of key_env, key_file, key_cmd or key.
#
# [providers.mistral]
# key_file = "~/.config/chook/mistral-key"
# model = "mistral-medium-latest"
#
# [providers.openai]
# key_cmd = "pass show openai"
# model = "gpt-4.1-mini"
#
# Any OpenAI-compatible server:
# [providers.work]
# url = "https://llm.example.com/v1"
# key_env = "WORK_LLM_KEY"
# model = "some-model"
#
# Google Vertex AI with an express-mode API key (sent as a header):
# [providers.vertex]
# url = "https://aiplatform.googleapis.com/v1/projects/PROJECT/locations/global/endpoints/openapi"
# auth = { header = "x-goog-api-key" }
# key_file = "~/.config/chook/vertex-key"
# model = "google/gemini-2.5-flash"
#
# A local server without a key:
# [providers.local]
# url = "http://localhost:8080/v1"
# auth = "none"
"#;

/// Writes the commented template config. Refuses to overwrite.
pub fn init_config() -> Result<PathBuf> {
  let path = config_path().context("no config directory on this system")?;
  if path.exists() {
    bail!("{} already exists; edit it instead", path.display());
  }
  if let Some(dir) = path.parent() {
    std::fs::create_dir_all(dir)
      .with_context(|| format!("cannot create {}", dir.display()))?;
  }
  std::fs::write(&path, TEMPLATE)
    .with_context(|| format!("cannot write {}", path.display()))?;
  Ok(path)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn template_parses() {
    let cfg = parse_file_config(TEMPLATE).unwrap();
    assert!(cfg.default.is_none() && cfg.providers.is_empty());
  }

  #[test]
  fn uncommented_template_examples_parse() {
    let text: String = TEMPLATE
      .lines()
      .map(|l| l.strip_prefix("# ").unwrap_or(l))
      .filter(|l| !l.starts_with('#') && !l.contains(" (") && !l.is_empty())
      .filter(|l| l.contains('=') || l.starts_with('['))
      .collect::<Vec<_>>()
      .join("\n");
    let cfg = parse_file_config(&text).unwrap();
    assert_eq!(cfg.default.as_deref(), Some("openai"));
    assert_eq!(
      cfg.providers["vertex"].auth,
      Some(Auth::Header("x-goog-api-key".into()))
    );
    assert_eq!(cfg.providers["local"].auth, Some(Auth::None));
    assert_eq!(
      cfg.providers["openai"].key.key_cmd.as_deref(),
      Some("pass show openai")
    );
  }

  #[test]
  fn auth_forms_parse() {
    #[derive(Deserialize)]
    struct T {
      a: Auth,
    }
    let parse = |s: &str| toml::from_str::<T>(s).unwrap().a;
    assert_eq!(parse("a = \"bearer\""), Auth::Bearer);
    assert_eq!(parse("a = \"none\""), Auth::None);
    assert_eq!(
      parse("a = { header = \"x-k\" }"),
      Auth::Header("x-k".into())
    );
    assert_eq!(parse("a = { query = \"key\" }"), Auth::Query("key".into()));
  }

  #[test]
  fn unknown_fields_are_rejected() {
    assert!(parse_file_config("defualt = \"x\"").is_err());
    assert!(parse_file_config("[providers.a]\nmodle = \"x\"").is_err());
  }

  #[test]
  fn config_section_overrides_preset_fields() {
    let file = parse_file_config(
      "[providers.openai]\nmodel = \"m\"\nkey_file = \"/k\"\n",
    )
    .unwrap();
    let defs = all_providers(&file);
    let openai = defs.iter().find(|d| d.name == "openai").unwrap();
    let preset = presets::presets()
      .into_iter()
      .find(|d| d.name == "openai")
      .unwrap();
    assert_eq!(openai.url, preset.url);
    assert_eq!(openai.model.as_deref(), Some("m"));
    assert_eq!(openai.key.key_file.as_deref(), Some("/k"));
    assert_eq!(openai.key.key_env, None, "whole key source replaced");
  }

  #[test]
  fn new_provider_from_config() {
    let file = parse_file_config(
      "default = \"w\"\n[providers.w]\nurl = \"http://x/v1\"\nkey = \"k\"\n",
    )
    .unwrap();
    let def = select_provider(&file, &Overrides::default()).unwrap();
    assert_eq!(def.name, "w");
    assert_eq!(def.key.resolve().unwrap().as_deref(), Some("k"));
  }

  #[test]
  fn explicit_unknown_provider_is_an_error() {
    let file = FileConfig::default();
    let o = Overrides {
      provider: Some("nope".into()),
      ..Default::default()
    };
    let err = select_provider(&file, &o).unwrap_err().to_string();
    assert!(err.contains("unknown provider `nope`"));
  }

  #[test]
  fn url_override_bypasses_providers() {
    let o = Overrides {
      url: Some("http://h/v1".into()),
      provider: Some("nope".into()),
      ..Default::default()
    };
    let def = select_provider(&FileConfig::default(), &o).unwrap();
    assert_eq!(def.url, "http://h/v1");
    assert_eq!(def.key.key_env.as_deref(), Some(API_KEY_ENV));
  }

  #[test]
  fn key_file_and_cmd_resolve() {
    let dir =
      std::env::temp_dir().join(format!("chook-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let file = dir.join("k");
    std::fs::write(&file, "  sk-file\n").unwrap();
    let src = KeySource {
      key_file: Some(file.display().to_string()),
      ..Default::default()
    };
    assert_eq!(src.resolve().unwrap().as_deref(), Some("sk-file"));
    if cfg!(unix) {
      let src = KeySource {
        key_cmd: Some("echo sk-cmd".into()),
        ..Default::default()
      };
      assert_eq!(src.resolve().unwrap().as_deref(), Some("sk-cmd"));
      let bad = KeySource {
        key_cmd: Some("exit 3".into()),
        ..Default::default()
      };
      assert!(bad.resolve().is_err());
    }
    std::fs::remove_dir_all(&dir).unwrap();
  }

  #[test]
  fn tilde_expands_to_home() {
    let home = dirs::home_dir().unwrap();
    assert_eq!(expand_tilde("~/a/b"), home.join("a/b"));
    assert_eq!(expand_tilde("/abs"), PathBuf::from("/abs"));
  }
}
