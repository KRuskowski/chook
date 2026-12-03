//! What chook knows about models: a tier (light, standard, frontier), the
//! effort levels a model takes, and its price where it is certain.
//!
//! A built-in table covers well-known model names; `[models."name"]`
//! sections in the config file add to it or correct it, matched against
//! the model name the provider uses (exactly, or as a glob with `*`):
//!
//! ```toml
//! [models."my-frontier"]
//! tier = "frontier"
//! effort = ["low", "medium", "high", "xhigh"]
//! price = { input = 5.0, output = 25.0 }
//! vision = true
//! context = 200000
//! ```
//!
//! A model that matches nothing has no tier, no effort and no price:
//! chook then sends no effort and shows none.

use std::collections::BTreeMap;
use std::sync::RwLock;

use serde::Deserialize;

use crate::effort::Effort;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tier {
  Light,
  Standard,
  Frontier,
}

impl Tier {
  /// The short badge in the `/model` list.
  pub fn badge(self) -> &'static str {
    match self {
      Tier::Light => "light",
      Tier::Standard => "std",
      Tier::Frontier => "frontier",
    }
  }
}

/// Dollars per million tokens.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Price {
  pub input: f64,
  pub output: f64,
}

impl Price {
  /// What `prompt` and `completion` tokens cost at this price, in
  /// dollars (cached tokens counted at the full price).
  pub fn cost(self, prompt: u64, completion: u64) -> f64 {
    (prompt as f64 * self.input + completion as f64 * self.output) / 1_000_000.0
  }

  /// `$4/$20`, or with cents where needed: `$0.10/$0.50`.
  pub fn short(self) -> String {
    let one = |p: f64| {
      if p.fract() == 0.0 {
        format!("${p:.0}")
      } else {
        format!("${p:.2}")
      }
    };
    format!("{}/{}", one(self.input), one(self.output))
  }
}

/// `[models."pattern"]` in the config file. Fields left out keep what the
/// built-in table says.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelConfig {
  pub tier: Option<Tier>,
  /// The effort levels the model takes; `[]` for none.
  pub effort: Option<Vec<Effort>>,
  pub price: Option<Price>,
  /// The model sees images.
  pub vision: Option<bool>,
  /// The context window in tokens: how much one request may hold.
  pub context: Option<u64>,
}

/// What is known about one model.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Info {
  pub tier: Option<Tier>,
  /// Effort levels the model takes, lowest first; empty for none.
  pub levels: Vec<Effort>,
  /// The level the model uses when none is sent, where documented.
  pub default: Option<Effort>,
  pub price: Option<Price>,
  /// The model sees images; None when chook does not know.
  pub vision: Option<bool>,
  /// The context window in tokens; None when chook does not know.
  pub context: Option<u64>,
}

impl Info {
  /// The level to start from for this model when nothing else says:
  /// its documented default, else medium (or the nearest level).
  pub fn start_level(&self) -> Option<Effort> {
    if let Some(d) = self.default.filter(|d| self.levels.contains(d)) {
      return Some(d);
    }
    Effort::clamp(Effort::Medium, &self.levels)
  }
}

struct Known {
  /// Glob over the model name (after any `vendor/` prefix), lower case.
  pattern: &'static str,
  tier: Tier,
  levels: &'static [Effort],
  default: Option<Effort>,
  /// Input and output dollars per million tokens.
  price: Option<(f64, f64)>,
}

/// Which models see images, after any `vendor/` prefix, lower case; the
/// first match wins. Models that match nothing are not known either way.
const VISION: &[(&str, bool)] = &[
  // Every current Claude model takes images.
  ("claude-*", true),
  ("gemini*", true),
  ("gemma-3*", true),
  ("gpt-oss*", false),
  ("gpt-4o*", true),
  ("gpt-4.1*", true),
  ("gpt-5*", true),
  ("o3*", true),
  ("o4-mini*", true),
  ("pixtral*", true),
  ("mistral-small*", true),
  ("mistral-medium*", true),
  ("llama-4*", true),
  ("llama*vision*", true),
  ("llama*", false),
  ("deepseek*", false),
  ("qwen*vl*", true),
];

/// Context windows in tokens, after any `vendor/` prefix, lower case;
/// the first match wins. From the providers' model pages (November
/// 2026); models that match nothing have no known window.
const CONTEXT: &[(&str, u64)] = &[
  ("claude-haiku-4-5*", 200_000),
  ("claude-*", 1_000_000),
  ("gemini*", 1_048_576),
  ("gemma-3*", 131_072),
  ("gpt-oss*", 131_072),
  ("gpt-4.1*", 1_047_576),
  ("gpt-4o*", 128_000),
  ("gpt-5*", 400_000),
  ("o3*", 200_000),
  ("o4-mini*", 200_000),
  ("magistral*", 128_000),
  ("mistral*", 128_000),
  ("llama-4*", 1_000_000),
  ("llama*", 128_000),
  ("deepseek*", 128_000),
];

use Effort::{High, Low, Max, Medium, XHigh};

const ALL: &[Effort] = &[Low, Medium, High, XHigh, Max];
const NO_XHIGH: &[Effort] = &[Low, Medium, High, Max];
const LMH: &[Effort] = &[Low, Medium, High];
const LH: &[Effort] = &[Low, High];
const NONE: &[Effort] = &[];

const fn known(
  pattern: &'static str,
  tier: Tier,
  levels: &'static [Effort],
  default: Option<Effort>,
  price: Option<(f64, f64)>,
) -> Known {
  Known {
    pattern,
    tier,
    levels,
    default,
    price,
  }
}

/// The built-in table; the first matching pattern wins. Claude prices are
/// Anthropic's own list prices; other prices vary by reseller and are left
/// out. Levels are what the provider's interface accepts for the model.
const KNOWN: &[Known] = &[
  // Anthropic.
  known(
    "claude-fable-5-2*",
    Tier::Frontier,
    ALL,
    Some(High),
    Some((8.0, 40.0)),
  ),
  known(
    "claude-mythos-5-2*",
    Tier::Frontier,
    ALL,
    Some(High),
    Some((8.0, 40.0)),
  ),
  known(
    "claude-fable-5*",
    Tier::Frontier,
    ALL,
    Some(High),
    Some((10.0, 50.0)),
  ),
  known(
    "claude-mythos-5*",
    Tier::Frontier,
    ALL,
    Some(High),
    Some((10.0, 50.0)),
  ),
  known(
    "claude-opus-5-5*",
    Tier::Frontier,
    ALL,
    Some(Medium),
    Some((4.0, 20.0)),
  ),
  known(
    "claude-opus-5*",
    Tier::Frontier,
    ALL,
    Some(High),
    Some((5.0, 25.0)),
  ),
  known(
    "claude-opus-4-8*",
    Tier::Frontier,
    ALL,
    Some(High),
    Some((5.0, 25.0)),
  ),
  known(
    "claude-opus-4-7*",
    Tier::Frontier,
    ALL,
    Some(High),
    Some((5.0, 25.0)),
  ),
  known(
    "claude-opus-4-6*",
    Tier::Frontier,
    NO_XHIGH,
    Some(High),
    Some((5.0, 25.0)),
  ),
  known(
    "claude-sonnet-5-5*",
    Tier::Standard,
    ALL,
    Some(High),
    Some((2.0, 10.0)),
  ),
  known(
    "claude-sonnet-5*",
    Tier::Standard,
    ALL,
    Some(High),
    Some((2.0, 10.0)),
  ),
  known(
    "claude-sonnet-4-6*",
    Tier::Standard,
    NO_XHIGH,
    Some(High),
    Some((3.0, 15.0)),
  ),
  known(
    "claude-haiku-5-5*",
    Tier::Light,
    ALL,
    Some(Medium),
    Some((0.1, 0.5)),
  ),
  known(
    "claude-haiku-4-5*",
    Tier::Light,
    NONE,
    None,
    Some((1.0, 5.0)),
  ),
  // Google, through the OpenAI interface (`reasoning_effort`).
  known("gemini*flash-lite*", Tier::Light, LH, None, None),
  known("gemini*flash*", Tier::Standard, LH, None, None),
  known("gemini*pro*", Tier::Frontier, LMH, None, None),
  known("gemini", Tier::Standard, LH, None, None),
  // OpenAI.
  known("gpt-oss*", Tier::Standard, LMH, Some(Medium), None),
  known("gpt-5*nano*", Tier::Light, LMH, Some(Medium), None),
  known("gpt-5*mini*", Tier::Standard, LMH, Some(Medium), None),
  known("gpt-5*", Tier::Frontier, LMH, Some(Medium), None),
  known("o4-mini*", Tier::Standard, LMH, Some(Medium), None),
  known("o3*", Tier::Frontier, LMH, Some(Medium), None),
  // Models without an effort setting.
  known("magistral*", Tier::Standard, NONE, None, None),
  known("mistral-large*", Tier::Standard, NONE, None, None),
  known("mistral-medium*", Tier::Standard, NONE, None, None),
  known("mistral-small*", Tier::Light, NONE, None, None),
  known("mistral*", Tier::Standard, NONE, None, None),
  known("llama*", Tier::Standard, NONE, None, None),
];

/// The config file's `[models]` sections, installed at startup.
static CONFIGURED: RwLock<Vec<(String, ModelConfig)>> = RwLock::new(Vec::new());

/// Uses `[models]` from the config file from now on.
pub fn install(configured: &BTreeMap<String, ModelConfig>) {
  *CONFIGURED.write().expect("models lock") = sorted(configured);
}

/// Exact names first, then globs, the most specific (most literal
/// characters) first.
fn sorted(
  configured: &BTreeMap<String, ModelConfig>,
) -> Vec<(String, ModelConfig)> {
  let mut list: Vec<(String, ModelConfig)> = configured
    .iter()
    .map(|(k, v)| (k.clone(), v.clone()))
    .collect();
  list.sort_by_key(|(k, _)| {
    let literal = k.chars().filter(|&c| c != '*' && c != '?').count();
    (k.contains(['*', '?']), std::cmp::Reverse(literal))
  });
  list
}

/// True when `name` matches `pattern`, where `*` stands for any run of
/// characters and `?` for one; case is ignored.
pub fn glob(pattern: &str, name: &str) -> bool {
  let p: Vec<char> = pattern.to_lowercase().chars().collect();
  let n: Vec<char> = name.to_lowercase().chars().collect();
  // Iterative matching with backtracking to the last `*`.
  let (mut i, mut j) = (0, 0);
  let mut star: Option<(usize, usize)> = None;
  while j < n.len() {
    if i < p.len() && (p[i] == '?' || p[i] == n[j]) {
      i += 1;
      j += 1;
    } else if i < p.len() && p[i] == '*' {
      star = Some((i, j));
      i += 1;
    } else if let Some((si, sj)) = star {
      i = si + 1;
      j = sj + 1;
      star = Some((si, sj + 1));
    } else {
      return false;
    }
  }
  p[i..].iter().all(|&c| c == '*')
}

/// The name without a `vendor/` prefix, as gateways and OpenRouter write
/// it (`anthropic/claude-opus-5-5`, `models/gemini-2.5-pro`).
fn base_name(model: &str) -> &str {
  model.rsplit('/').next().unwrap_or(model)
}

fn builtin(model: &str) -> Info {
  let base = base_name(model);
  let mut info = KNOWN
    .iter()
    .find(|k| glob(k.pattern, base))
    .map(|k| Info {
      tier: Some(k.tier),
      levels: k.levels.to_vec(),
      default: k.default,
      price: k.price.map(|(input, output)| Price { input, output }),
      vision: None,
      context: None,
    })
    .unwrap_or_default();
  info.vision = VISION
    .iter()
    .find(|(pattern, _)| glob(pattern, base))
    .map(|(_, v)| *v);
  info.context = CONTEXT
    .iter()
    .find(|(pattern, _)| glob(pattern, base))
    .map(|(_, n)| *n);
  info
}

/// What is known about `model`, with `configured` sections (sorted, see
/// [`sorted`]) taking precedence field by field.
fn lookup(model: &str, configured: &[(String, ModelConfig)]) -> Info {
  let mut info = builtin(model);
  let over = configured.iter().find(|(pattern, _)| {
    pattern.eq_ignore_ascii_case(model)
      || (pattern.contains(['*', '?']) && glob(pattern, model))
  });
  if let Some((_, c)) = over {
    if let Some(tier) = c.tier {
      info.tier = Some(tier);
    }
    if let Some(levels) = &c.effort {
      let mut levels = levels.clone();
      levels.sort();
      levels.dedup();
      info.levels = levels;
      info.default = info.default.filter(|d| info.levels.contains(d));
    }
    if let Some(price) = c.price {
      info.price = Some(price);
    }
    if let Some(vision) = c.vision {
      info.vision = Some(vision);
    }
    if let Some(context) = c.context.filter(|&n| n > 0) {
      info.context = Some(context);
    }
  }
  info
}

/// Mistral's models (on Mistral's API or a reseller's), after any
/// `vendor/` prefix: their API takes only tool call ids of nine letters
/// and digits.
const MISTRAL: &[&str] = &[
  "mistral*",
  "magistral*",
  "codestral*",
  "devstral*",
  "ministral*",
  "pixtral*",
  "mixtral*",
  "open-mistral*",
  "open-mixtral*",
];

/// True for a Mistral model, by its name.
pub fn is_mistral(model: &str) -> bool {
  let base = base_name(model);
  MISTRAL.iter().any(|p| glob(p, base))
}

/// True for OpenAI's open-weight gpt-oss models, which want the
/// reasoning of their earlier tool calls back (`reasoning_content`).
pub fn is_gpt_oss(model: &str) -> bool {
  glob("gpt-oss*", base_name(model))
}

/// What is known about `model`.
pub fn info(model: &str) -> Info {
  lookup(model, &CONFIGURED.read().expect("models lock"))
}

/// Words in the names of models that do not chat: embeddings, speech,
/// pictures and video, moderation, reranking, old completion models.
const NOT_FOR_CHAT: &[&str] = &[
  "embed",
  "tts",
  "whisper",
  "transcribe",
  "speech",
  "audio",
  "realtime",
  "dall-e",
  "image",
  "imagen",
  "veo",
  "lyria",
  "sora",
  "moderation",
  "rerank",
  "guard",
  "davinci",
  "babbage",
];

/// True when `model` is one to chat with, by its name: not one that
/// makes embeddings, speech or pictures.
pub fn chat_model(model: &str) -> bool {
  let base = base_name(model).to_lowercase();
  !base.is_empty() && !NOT_FOR_CHAT.iter().any(|w| base.contains(w))
}

/// The model to chat with when a provider has no default model: one of
/// `listed` (the provider's list), the same one for the same list. Only
/// models to chat with; those chook knows a tier of first (the config
/// file's `[models]` included), standard before frontier before light;
/// a name without a date before a dated one; then the highest name (the
/// newest version, as names go).
pub fn pick_chat_model(listed: &[String]) -> Option<String> {
  pick_from(listed, &CONFIGURED.read().expect("models lock"))
}

fn pick_from(
  listed: &[String],
  configured: &[(String, ModelConfig)],
) -> Option<String> {
  let rank = |m: &str| match lookup(m, configured).tier {
    Some(Tier::Standard) => 0,
    Some(Tier::Frontier) => 1,
    Some(Tier::Light) => 2,
    None => 3,
  };
  listed
    .iter()
    .filter(|m| chat_model(m))
    .min_by(|a, b| {
      (rank(a), dated(a))
        .cmp(&(rank(b), dated(b)))
        .then_with(|| base_name(b).cmp(base_name(a)))
        .then_with(|| b.cmp(a))
    })
    .cloned()
}

/// True when the name ends in a date (`-20251001`, `-2025-08-07`,
/// `@20250929`): a snapshot of a model that has an undated name too.
fn dated(model: &str) -> bool {
  let digits = |s: &str| s.chars().filter(char::is_ascii_digit).count();
  let tail = model.rsplit(['-', '@']).next().unwrap_or("");
  if tail.len() == 8 && digits(tail) == 8 && tail.starts_with("20") {
    return true;
  }
  // `-2025-08-07`: the last three parts.
  let parts: Vec<&str> = model.rsplit('-').take(3).collect();
  parts.len() == 3
    && parts[2].len() == 4
    && parts[2].starts_with("20")
    && digits(parts[2]) == 4
    && parts[..2].iter().all(|p| p.len() == 2 && digits(p) == 2)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn globs() {
    assert!(glob("gemini*pro*", "gemini-2.5-pro"));
    assert!(glob("gemini*pro*", "Gemini-Pro"));
    assert!(!glob("gemini*pro*", "gemini-flash"));
    assert!(glob("gpt-5*", "gpt-5"));
    assert!(glob("a?c", "abc"));
    assert!(!glob("a?c", "ac"));
    assert!(glob("*", ""));
    assert!(glob("*-mini*", "o4-mini-high"));
    assert!(!glob("gemini", "gemini-pro"));
    assert!(glob("a*b*c", "a-x-b-y-b-c"));
  }

  #[test]
  fn the_built_in_table() {
    let opus = info("claude-opus-5-5");
    assert_eq!(opus.tier, Some(Tier::Frontier));
    assert_eq!(opus.levels, ALL);
    assert_eq!(
      opus.price,
      Some(Price {
        input: 4.0,
        output: 20.0
      })
    );
    assert_eq!(opus.start_level(), Some(Medium));
    // A vendor prefix and a date suffix still match.
    assert_eq!(info("anthropic/claude-opus-5-5").tier, Some(Tier::Frontier));
    assert_eq!(info("claude-sonnet-4-6-x").levels, NO_XHIGH);
    assert_eq!(info("claude-haiku-5-5").tier, Some(Tier::Light));
    assert!(info("claude-haiku-4-5").levels.is_empty());
    let pro = info("gemini-pro");
    assert_eq!(pro.tier, Some(Tier::Frontier));
    assert_eq!(pro.levels, LMH);
    assert_eq!(pro.price, None, "no price unless certain");
    assert_eq!(info("gemini").levels, LH);
    assert_eq!(info("gemini-2.5-flash").tier, Some(Tier::Standard));
    assert_eq!(info("gemini-2.5-flash-lite").tier, Some(Tier::Light));
    assert_eq!(info("gpt-oss").levels, LMH);
    assert_eq!(info("openai/gpt-oss-120b").levels, LMH);
    assert_eq!(info("gpt-5-mini").tier, Some(Tier::Standard));
    for none in ["llama", "mistral-medium", "mistral-small", "magistral-x"] {
      assert!(info(none).levels.is_empty(), "{none}");
      assert!(info(none).tier.is_some(), "{none}");
    }
    assert_eq!(info("something-else"), Info::default());
  }

  #[test]
  fn chat_models_by_name() {
    for chat in ["gpt-5-mini", "claude-sonnet-5-5", "llama-4", "my-model"] {
      assert!(chat_model(chat), "{chat}");
    }
    for not in [
      "text-embedding-3-small",
      "openai/text-embedding-3-large",
      "gemini-embedding-001",
      "tts-1",
      "whisper-1",
      "dall-e-3",
      "gpt-image-1",
      "gemini-2.5-flash-image",
      "omni-moderation-latest",
      "",
    ] {
      assert!(!chat_model(not), "{not}");
    }
  }

  #[test]
  fn the_model_picked_for_a_provider_without_one() {
    let names =
      |v: &[&str]| -> Vec<String> { v.iter().map(|s| s.to_string()).collect() };
    let pick = |v: &[&str]| pick_from(&names(v), &[]);
    // A chat model, never the embedding model before it.
    assert_eq!(
      pick(&["text-embedding-3-small", "chat-model"]).as_deref(),
      Some("chat-model")
    );
    assert_eq!(pick(&["text-embedding-3-small", "tts-1"]), None);
    assert_eq!(pick(&[]), None);
    // Known tiers first: standard, then frontier, then light.
    let mixed = [
      "zz-unknown",
      "claude-haiku-5-5",
      "claude-opus-5-5",
      "claude-sonnet-5-5",
    ];
    assert_eq!(pick(&mixed).as_deref(), Some("claude-sonnet-5-5"));
    assert_eq!(
      pick(&["zz-unknown", "claude-haiku-5-5", "claude-opus-5-5"]).as_deref(),
      Some("claude-opus-5-5")
    );
    // An undated name before a dated snapshot; the newest version.
    assert_eq!(
      pick(&["claude-sonnet-4-6-20260101", "claude-sonnet-4-6"]).as_deref(),
      Some("claude-sonnet-4-6")
    );
    assert_eq!(
      pick(&["gpt-5-mini-2025-08-07", "gpt-5-mini"]).as_deref(),
      Some("gpt-5-mini")
    );
    assert_eq!(
      pick(&["claude-sonnet-4-6", "claude-sonnet-5-5"]).as_deref(),
      Some("claude-sonnet-5-5")
    );
    // The order of the list does not matter.
    let a = pick(&["b-model", "a-model", "c-model"]);
    let b = pick(&["c-model", "b-model", "a-model"]);
    assert_eq!(a, b);
    // A tier from the config file counts like a built-in one.
    let configured = sorted(&BTreeMap::from([(
      "house-chat".to_string(),
      ModelConfig {
        tier: Some(Tier::Standard),
        ..ModelConfig::default()
      },
    )]));
    assert_eq!(
      pick_from(&names(&["zz-unknown", "house-chat"]), &configured).as_deref(),
      Some("house-chat")
    );
  }

  #[test]
  fn context_windows() {
    assert_eq!(info("claude-opus-5-5").context, Some(1_000_000));
    assert_eq!(info("claude-haiku-4-5-20251001").context, Some(200_000));
    assert_eq!(info("anthropic/claude-haiku-5-5").context, Some(1_000_000));
    assert_eq!(info("gpt-oss-120b").context, Some(131_072));
    assert_eq!(info("gemini-flash-latest").context, Some(1_048_576));
    assert_eq!(info("my-local-model").context, None);
    let mut map = BTreeMap::new();
    map.insert(
      "claude-haiku-5-5".to_string(),
      ModelConfig {
        context: Some(8_000),
        ..ModelConfig::default()
      },
    );
    map.insert(
      "local-*".to_string(),
      ModelConfig {
        context: Some(0),
        ..ModelConfig::default()
      },
    );
    let configured = sorted(&map);
    assert_eq!(lookup("claude-haiku-5-5", &configured).context, Some(8_000));
    // 0 says nothing.
    assert_eq!(lookup("local-x", &configured).context, None);
  }

  #[test]
  fn which_models_see_images() {
    for yes in [
      "claude-opus-5-5",
      "anthropic/claude-haiku-4-5",
      "gemini",
      "gemini-2.5-flash",
      "gpt-5-mini",
      "pixtral-large",
      "llama-4-maverick",
    ] {
      assert_eq!(info(yes).vision, Some(true), "{yes}");
    }
    for no in ["gpt-oss-120b", "llama-3.3-70b", "deepseek-flash"] {
      assert_eq!(info(no).vision, Some(false), "{no}");
    }
    assert_eq!(info("my-local-model").vision, None);
    let mut map = BTreeMap::new();
    map.insert(
      "my-local-*".to_string(),
      ModelConfig {
        vision: Some(true),
        ..ModelConfig::default()
      },
    );
    map.insert(
      "gemini".to_string(),
      ModelConfig {
        vision: Some(false),
        ..ModelConfig::default()
      },
    );
    let configured = sorted(&map);
    assert_eq!(lookup("my-local-model", &configured).vision, Some(true));
    assert_eq!(lookup("gemini", &configured).vision, Some(false));
  }

  #[test]
  fn start_levels() {
    // Only low and high: medium is not on offer, low is the nearest below.
    assert_eq!(info("gemini").start_level(), Some(Low));
    assert_eq!(info("gpt-oss").start_level(), Some(Medium));
    assert_eq!(info("claude-sonnet-5-5").start_level(), Some(High));
    assert_eq!(info("llama").start_level(), None);
  }

  #[test]
  fn config_sections_win_field_by_field() {
    let mut map = BTreeMap::new();
    map.insert(
      "my-frontier".to_string(),
      ModelConfig {
        tier: Some(Tier::Frontier),
        effort: Some(vec![XHigh, Low, High, Medium, Low]),
        price: Some(Price {
          input: 5.0,
          output: 25.0,
        }),
        vision: None,
        context: Some(32_000),
      },
    );
    map.insert(
      "gemini*".to_string(),
      ModelConfig {
        price: Some(Price {
          input: 1.0,
          output: 2.0,
        }),
        ..ModelConfig::default()
      },
    );
    map.insert(
      "gemini-pro".to_string(),
      ModelConfig {
        effort: Some(vec![]),
        ..ModelConfig::default()
      },
    );
    map.insert(
      "llama*".to_string(),
      ModelConfig {
        effort: Some(vec![Low, High]),
        ..ModelConfig::default()
      },
    );
    let configured = sorted(&map);
    let mine = lookup("my-frontier", &configured);
    assert_eq!(mine.tier, Some(Tier::Frontier));
    assert_eq!(
      mine.levels,
      [Low, Medium, High, XHigh],
      "sorted, no repeats"
    );
    assert_eq!(mine.price.unwrap().short(), "$5/$25");
    assert_eq!(mine.context, Some(32_000));
    // The exact name beats the glob, and keeps the built-in tier.
    let pro = lookup("gemini-pro", &configured);
    assert!(pro.levels.is_empty());
    assert_eq!(pro.tier, Some(Tier::Frontier));
    assert_eq!(pro.price, None);
    // The glob adds a price to the built-in levels.
    let flash = lookup("gemini-2.5-flash", &configured);
    assert_eq!(flash.levels, LH);
    assert_eq!(flash.price.unwrap().short(), "$1/$2");
    assert_eq!(lookup("llama-3.3-70b", &configured).levels, [Low, High]);
    assert_eq!(lookup("unknown", &configured), Info::default());
  }

  #[test]
  fn prices_are_short() {
    let p = |input, output| Price { input, output }.short();
    assert_eq!(p(4.0, 20.0), "$4/$20");
    assert_eq!(p(0.1, 0.5), "$0.10/$0.50");
    assert_eq!(p(2.5, 10.0), "$2.50/$10");
  }

  #[test]
  fn config_sections_parse() {
    #[derive(Deserialize)]
    struct File {
      models: BTreeMap<String, ModelConfig>,
    }
    let text = r#"
      [models."my-frontier"]
      tier = "frontier"
      effort = ["low", "medium", "high", "xhigh"]
      price = { input = 5.0, output = 25.0 }
      vision = false
      context = 64000
    "#;
    let f: File = toml::from_str(text).unwrap();
    let c = &f.models["my-frontier"];
    assert_eq!(c.vision, Some(false));
    assert_eq!(c.context, Some(64_000));
    assert_eq!(c.tier, Some(Tier::Frontier));
    assert_eq!(c.effort.as_ref().unwrap().len(), 4);
    let bad = r#"
      [models.x]
      effort = ["huge"]
    "#;
    assert!(toml::from_str::<File>(bad).is_err());
  }
}
