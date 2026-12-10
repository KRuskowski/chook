//! Providers, keys and defaults.
//!
//! A provider is an OpenAI-compatible endpoint, or the Claude Messages API
//! (`protocol = "anthropic"`): a base URL, a key, how the key is sent, and
//! a default model. Providers come from the built-in
//! presets (see `presets.rs`) and from the config file, where a section with
//! a preset's name overrides individual fields of that preset.
//!
//! Which provider is used: `-p/--provider`, else `CHOOK_PROVIDER`, else
//! `default` in the config file, else the first preset whose key is
//! available. `--url` (or `CHOOK_URL`) skips all of this and talks to that
//! URL directly, with the key from `CHOOK_API_KEY`.
//!
//! Keys stored with `chook --login` (see `keystore.rs`) come last: any key
//! the config file or the environment provides for a provider wins.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::keystore;
use crate::presets;

pub const PROVIDER_ENV: &str = "CHOOK_PROVIDER";
pub const API_KEY_ENV: &str = "CHOOK_API_KEY";
/// The header the Claude API takes an API key in.
pub const ANTHROPIC_KEY_HEADER: &str = "x-api-key";
/// Overrides the location of the config file.
pub const CONFIG_ENV: &str = "CHOOK_CONFIG";
/// Overrides chook's data folder (conversations, history, audit log).
/// Helper agents get their own this way.
pub const DATA_DIR_ENV: &str = "CHOOK_DATA_DIR";

/// Most helper agents running at once, unless `max_agents` says otherwise.
pub const DEFAULT_MAX_AGENTS: usize = 3;
/// Minutes a helper agent may run, unless `subagent_timeout` says
/// otherwise.
pub const DEFAULT_SUBAGENT_TIMEOUT_MIN: u64 = 15;
/// Seconds a helper waits for the answer to its question, unless
/// `question_timeout` says otherwise.
pub const DEFAULT_QUESTION_TIMEOUT_SECS: u64 = 300;

/// How the key travels with each request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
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

/// Which wire protocol a provider speaks.
#[derive(
  Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default,
)]
#[serde(rename_all = "lowercase")]
pub enum Protocol {
  /// OpenAI chat completions (`<url>/chat/completions`), spoken by nearly
  /// every provider and gateway.
  #[default]
  OpenAi,
  /// The Claude Messages API (`<url>/v1/messages`).
  Anthropic,
}

impl Protocol {
  pub fn name(self) -> &'static str {
    match self {
      Protocol::OpenAi => "openai",
      Protocol::Anthropic => "anthropic",
    }
  }
}

/// Where the key comes from. The first one set wins, in this order; a key
/// stored with `chook --login` is used when none of them delivers one.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct KeySource {
  /// The key itself (least safe; prefer the others).
  pub key: Option<String>,
  /// Environment variable holding the key.
  pub key_env: Option<String>,
  /// File containing the key; `~/` is expanded.
  pub key_file: Option<String>,
  /// Command that prints the key, e.g. `pass show openai`.
  pub key_cmd: Option<String>,
  /// Where to look for a key saved by `chook --login`.
  pub stored: Option<StoredKey>,
}

/// A key saved by `chook --login`: the provider's name in the key store.
#[derive(Debug, Clone, PartialEq)]
pub struct StoredKey {
  pub account: String,
  pub store: keystore::Store,
}

/// What `--providers` can say about a key without running anything.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyStatus {
  /// A key can (probably) be obtained.
  pub available: bool,
  /// Where it comes from, e.g. `$OPENAI_API_KEY` or `~/.keys/x`.
  pub source: String,
  /// Why it is not available, or a caveat such as "not run".
  pub note: Option<&'static str>,
}

/// One provider section as written in the config file. Every field is
/// optional so a section can override just part of a preset.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderConfig {
  pub url: Option<String>,
  /// "openai" (default) or "anthropic".
  pub protocol: Option<Protocol>,
  pub auth: Option<Auth>,
  /// Extra HTTP headers sent with every request, e.g. a beta flag. The
  /// values may be secret: they are never printed.
  pub headers: Option<BTreeMap<String, String>>,
  pub model: Option<String>,
  pub system: Option<String>,
  /// Effort level for this provider's models (see [`crate::effort`]).
  pub effort: Option<crate::effort::Effort>,
  /// The provider's embedding model, for `[memory] embeddings = {
  /// provider = ... }` (OpenAI-compatible `/embeddings`).
  pub embedding_model: Option<String>,
  /// The vector length to ask that model for (OpenAI's `dimensions`).
  pub embedding_dimensions: Option<u32>,
  pub key: Option<String>,
  pub key_env: Option<String>,
  pub key_file: Option<String>,
  pub key_cmd: Option<String>,
}

impl ProviderConfig {
  pub fn key_source(&self) -> KeySource {
    KeySource {
      key: self.key.clone(),
      key_env: self.key_env.clone(),
      key_file: self.key_file.clone(),
      key_cmd: self.key_cmd.clone(),
      stored: None,
    }
  }
}

/// When the line with tokens, cost and time follows an answer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FooterMode {
  /// After one-shot answers only; the chat has the status line.
  #[default]
  Oneshot,
  /// After every answer, in the chat too.
  Always,
  /// Never.
  Never,
}

/// How the interactive chat uses the terminal.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TuiMode {
  /// The whole window: tabs, a pane with its own scrollback, the mouse.
  #[default]
  #[serde(alias = "full-screen", alias = "full")]
  Fullscreen,
  /// Below the shell's output: the conversation goes into the
  /// terminal's own scrollback.
  Inline,
}

/// `[tui]` of the config file: the chat's look on a terminal.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TuiConfig {
  /// `"fullscreen"` (default) or `"inline"`.
  pub mode: Option<TuiMode>,
  /// The side pane with the helpers, the task list and the memory is
  /// open at the start (default false).
  pub side: Option<bool>,
  /// The bar with the keys at the bottom (default true).
  pub hints: Option<bool>,
}

/// Which network connections a locked session may open.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Network {
  /// TCP connections only to the provider's port (and DNS), where
  /// Landlock can restrict the network (ABI 4, Linux 6.7).
  #[default]
  Provider,
  /// Not restricted.
  Any,
}

/// Programs the supervisor may start for the user (`[sandbox] exec`):
/// the editor (Ctrl+G), the user's shell in a helper's workspace
/// (`/workspaces`), and the screenshot tool (`/screenshot`: the desktop's
/// own dialog, or grim and slurp, maim, the snipping overlay).
pub const EXEC_PROGRAMS: [&str; 3] = ["editor", "shell", "screenshot"];
/// What `[sandbox] exec` is without a setting: the shell only when asked
/// for.
pub const DEFAULT_EXEC: [&str; 2] = ["editor", "screenshot"];

/// `[permissions]`: the mode and the rules.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PermissionsConfig {
  /// chat, plan, ask, auto-edit or yolo.
  pub mode: Option<crate::permissions::Mode>,
  #[serde(default)]
  pub allow: Vec<toml::Spanned<String>>,
  #[serde(default)]
  pub ask: Vec<toml::Spanned<String>>,
  #[serde(default)]
  pub deny: Vec<toml::Spanned<String>>,
}

impl PermissionsConfig {
  /// The three lists with their policy.
  pub fn lists(
    &self,
  ) -> [(crate::permissions::Policy, &[toml::Spanned<String>]); 3] {
    use crate::permissions::Policy;
    [
      (Policy::Allow, &self.allow),
      (Policy::Ask, &self.ask),
      (Policy::Deny, &self.deny),
    ]
  }
}

/// `[sandbox]`: the kernel lock and what it lets through.
/// `[web]`: web lookup (see docs/web.md).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WebConfig {
  /// `web_fetch` (and `web_search`, if there is a search) in sessions
  /// with tools (default true).
  pub enabled: Option<bool>,
  /// Where searches go: `"provider"` (the provider's own search, where it
  /// has one), `"searxng"`, `"brave"`, `"tavily"` or `"off"`. Unset: the
  /// provider's own where it has one, else none.
  pub search: Option<String>,
  /// The SearXNG instance, for `search = "searxng"`.
  pub searxng_url: Option<String>,
  /// The search service's API key (Brave, Tavily), as for providers.
  pub key: Option<String>,
  pub key_env: Option<String>,
  pub key_file: Option<String>,
  pub key_cmd: Option<String>,
  /// Fetch addresses on this computer and in private networks too
  /// (default false).
  pub allow_private: Option<bool>,
}

impl WebConfig {
  pub fn key_source(&self) -> KeySource {
    KeySource {
      key: self.key.clone(),
      key_env: self.key_env.clone(),
      key_file: self.key_file.clone(),
      key_cmd: self.key_cmd.clone(),
      stored: None,
    }
  }
}

/// `[updates]`: the daily look for a newer release (see docs/updates.md).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdatesConfig {
  /// Look once a day and say so when there is one (default true).
  pub check: Option<bool>,
  /// Download a new release in the background and put it in place when
  /// chook next starts on a terminal (default true).
  pub apply: Option<bool>,
}

/// `[memory]`: what chook keeps across sessions (see docs/memory.md).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoryConfig {
  /// The remembered facts and the memory tools (default true).
  pub enabled: Option<bool>,
  /// The instruction files (`CHOOK.md`) at the start (default true).
  pub instructions: Option<bool>,
  /// Characters of the memory index in the system prompt (default
  /// [`DEFAULT_MEMORY_BUDGET`]).
  pub budget: Option<usize>,
  /// The files of other AI tools read besides `CHOOK.md`, in the
  /// project (default [`crate::instruction_sources::default_names`]).
  pub instruction_files: Option<Vec<String>>,
  /// The user's own files for other tools (`~/.claude/CLAUDE.md`);
  /// none by default.
  pub user_instruction_files: Option<Vec<String>>,
  /// Meaning search: `"local"` (default), `"off"`, or a table naming a
  /// provider whose embeddings to use.
  pub embeddings: Option<EmbeddingsConfig>,
}

/// `[memory] embeddings`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmbeddingsConfig {
  /// `"local"` or `"off"`.
  Name(String),
  /// `{ provider = "...", model = "...", dimensions = 768 }`.
  Provider(ProviderEmbeddings),
}

/// A string or a table, with the table's own errors (an unknown key is
/// named) rather than "did not match any variant".
impl<'de> Deserialize<'de> for EmbeddingsConfig {
  fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
    struct V;
    impl<'de> serde::de::Visitor<'de> for V {
      type Value = EmbeddingsConfig;
      fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(
          "\"local\", \"off\" or a table such as { provider = \"openai\" }",
        )
      }
      fn visit_str<E: serde::de::Error>(
        self,
        v: &str,
      ) -> Result<Self::Value, E> {
        Ok(EmbeddingsConfig::Name(v.to_string()))
      }
      fn visit_map<A: serde::de::MapAccess<'de>>(
        self,
        map: A,
      ) -> Result<Self::Value, A::Error> {
        ProviderEmbeddings::deserialize(
          serde::de::value::MapAccessDeserializer::new(map),
        )
        .map(EmbeddingsConfig::Provider)
      }
    }
    d.deserialize_any(V)
  }
}

/// Embeddings from a provider (`[memory] embeddings = { ... }`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderEmbeddings {
  /// The provider; default: the one the session uses.
  pub provider: Option<String>,
  /// The model; default: the provider's `embedding_model`.
  pub model: Option<String>,
  /// The vector length to ask for (OpenAI's `dimensions`); default: the
  /// provider's `embedding_dimensions`, else the model's own.
  pub dimensions: Option<u32>,
}

/// `[helpers]`: how the main agent works with helper agents (see
/// docs/subagents.md).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HelpersConfig {
  /// The main agent plans and delegates the work to helpers (default
  /// true); false: it delegates independent subtasks and does the rest
  /// itself.
  pub orchestrate: Option<bool>,
  /// Keep a helper's workspace after its work was merged (default
  /// false: it is deleted right after the merge; its commits stay in the
  /// project's history).
  pub keep_merged: Option<bool>,
  /// Days after which a finished helper whose work was never merged is
  /// listed as stale (default 14).
  pub stale_days: Option<u32>,
  /// Stop (Esc, Ctrl+C, the app's Stop button) stops the session's
  /// helpers too (default true); false stops only the main agent's turn.
  pub stop_with_main: Option<bool>,
}

/// `[checkpoints]`: what chook keeps of the files before it changes them,
/// so that `/undo` and `/rewind` can put them back (see docs/agent.md).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckpointsConfig {
  /// Keep the files' earlier states (default true).
  pub enabled: Option<bool>,
  /// Most megabytes (MiB) kept per conversation (default 256).
  pub max_mb: Option<u64>,
}

/// `[context]`: how chook keeps a long conversation inside the model's
/// context window (see docs/context.md).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextConfig {
  /// Compact the conversation by itself when it fills the window past
  /// `threshold` (default true).
  pub auto_compact: Option<bool>,
  /// The share of the window that starts a compaction (default 0.8).
  pub threshold: Option<f64>,
  /// The model that writes the summary (default: the session's model).
  pub compact_model: Option<String>,
  /// Questions kept word for word after a summary (default 2).
  pub keep_turns: Option<usize>,
  /// Tool outputs and files older than this many questions are the first
  /// to be cut down to a stub (default 4).
  pub elide_after: Option<usize>,
  /// Before each question after a compaction, look up the archive of the
  /// summarized part and add what fits the question (default true).
  pub auto_recall: Option<bool>,
  /// Search earlier conversations: `off` (the default), `project` (this
  /// project's) or `all` (every project's).
  pub history: Option<crate::context::history::Mode>,
  /// What of a conversation goes into the history: `all` (every message,
  /// the default) or `archived` (what compactions archived).
  pub history_turns: Option<crate::context::history::Turns>,
  /// Automatic recall also adds what fits a question from earlier
  /// conversations (default false; needs `history`).
  pub history_recall: Option<bool>,
}

/// Characters of the memory index at the start of a session.
pub const DEFAULT_MEMORY_BUDGET: usize = 8_000;
/// The largest index budget accepted.
pub const MAX_MEMORY_BUDGET: usize = 64_000;

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SandboxConfig {
  /// Apply Landlock (Linux); false leaves only the path checks.
  pub landlock: Option<bool>,
  /// Run in an AppContainer (Windows); false leaves only the path checks.
  pub appcontainer: Option<bool>,
  /// More folders the tools may read (absolute or `~/`).
  #[serde(default)]
  pub extra_read: Vec<toml::Spanned<String>>,
  /// More folders the tools may read and change.
  #[serde(default)]
  pub extra_write: Vec<toml::Spanned<String>>,
  /// Programs the supervisor may start for the user (default `["editor"]`).
  pub exec: Option<Vec<String>>,
  /// "provider" (default) or "any".
  pub network: Option<Network>,
}

/// `[run]`: the model's commands (see docs/commands.md).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RunConfig {
  /// Offer `run_command` (default true).
  pub enabled: Option<bool>,
  /// "none", "provider" (default) or "any".
  pub network: Option<crate::run::Network>,
  /// Commands that get HTTPS whatever `network` says (globs like `run`
  /// rules); default: git's clone, fetch, pull, ls-remote and submodule
  /// update.
  pub network_commands: Option<Vec<String>>,
  /// Seconds before a command is stopped (default 120).
  pub timeout: Option<u64>,
  /// The longest time limit the model may ask for (default 600).
  pub max_timeout: Option<u64>,
  /// Most commands in the background at once (default 4).
  pub background: Option<usize>,
  /// Bytes of output the model gets per result (default 30000).
  pub output_limit: Option<usize>,
  /// More folders commands may read and run programs from.
  #[serde(default)]
  pub read: Vec<toml::Spanned<String>>,
  /// More folders commands may read and change.
  #[serde(default)]
  pub write: Vec<toml::Spanned<String>>,
  /// Environment variables for commands: `NAME` (taken from chook's own
  /// environment) or `NAME=value`.
  #[serde(default)]
  pub env: Vec<String>,
  /// "sh" (default on Unix), "bash", "cmd" (default on Windows),
  /// "powershell" or "pwsh".
  pub shell: Option<String>,
  /// Keep the hooks and settings of the repositories' `.git` read only
  /// for commands (default true; Linux).
  pub protect_git: Option<bool>,
}

/// `[custom_commands]` of the config file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CustomCommandsConfig {
  /// Custom commands and skills at all (default true).
  pub enabled: Option<bool>,
  /// Read Claude Code's `.claude/commands/` and `.claude/skills/` in
  /// projects too (default true).
  pub claude: Option<bool>,
  /// Read `~/.claude/commands/` and `~/.claude/skills/` (default false).
  pub claude_user: Option<bool>,
  /// Offer skills to the model (default true).
  pub skills: Option<bool>,
}

/// `[agent]`: the file tools and how long one question may keep them
/// busy (see docs/agent.md). `agent = false` alone is short for
/// `[agent] enabled = false`.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentConfig {
  /// File tools in every session (default), or a plain chat (`false`).
  pub enabled: Option<bool>,
  /// Rounds of tool calls for one question before chook asks whether to
  /// go on (default [`crate::limits::DEFAULT_MAX_ROUNDS`]; 0: no limit).
  pub max_rounds: Option<usize>,
  /// Dollars one question may cost before chook asks whether to go on
  /// (default: no limit).
  pub max_turn_cost: Option<f64>,
}

/// `agent = true|false` or an `[agent]` table.
fn agent_config<'de, D>(d: D) -> Result<Option<AgentConfig>, D::Error>
where
  D: serde::Deserializer<'de>,
{
  struct Visit;
  impl<'de> serde::de::Visitor<'de> for Visit {
    type Value = Option<AgentConfig>;
    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
      f.write_str("true, false or an [agent] table")
    }
    fn visit_bool<E: serde::de::Error>(
      self,
      v: bool,
    ) -> Result<Self::Value, E> {
      Ok(Some(AgentConfig {
        enabled: Some(v),
        ..AgentConfig::default()
      }))
    }
    fn visit_map<A: serde::de::MapAccess<'de>>(
      self,
      map: A,
    ) -> Result<Self::Value, A::Error> {
      let d = serde::de::value::MapAccessDeserializer::new(map);
      AgentConfig::deserialize(d).map(Some)
    }
  }
  d.deserialize_any(Visit)
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileConfig {
  /// `agent = false` (a plain chat) or the `[agent]` table.
  #[serde(default, deserialize_with = "agent_config")]
  pub agent: Option<AgentConfig>,
  /// Provider used when none is chosen explicitly.
  pub default: Option<String>,
  /// System prompt for every provider unless the provider sets its own.
  pub system: Option<String>,
  /// Colour theme (see `chook --themes`).
  pub theme: Option<String>,
  /// Playful touches: the hatching chick at the start, the chicken fact
  /// under the banner, the mascot in the status line and chicks (default
  /// true).
  pub fun: Option<bool>,
  /// Effort level for models that take one, unless the provider sets its
  /// own (see [`crate::effort`]).
  pub effort: Option<crate::effort::Effort>,
  /// When the line with tokens, cost and time follows an answer.
  pub footer: Option<FooterMode>,
  /// Where helper agents' workspaces live (default: `<data dir>/workspaces`).
  pub workspaces_dir: Option<String>,
  /// Most helper agents running at once; more are queued.
  pub max_agents: Option<usize>,
  /// Model for helper agents (default: the model of the session).
  pub subagent_model: Option<String>,
  /// Minutes a helper agent may run before it is stopped.
  pub subagent_timeout: Option<u64>,
  /// Seconds a helper waits for the answer to a question it put to the
  /// orchestrator before it decides itself.
  pub question_timeout: Option<u64>,
  /// Where `chook --login` keeps keys: auto, keyring or file.
  pub key_store: Option<keystore::Mode>,
  #[serde(default)]
  pub providers: BTreeMap<String, ProviderConfig>,
  /// What chook should know about models (tier, effort levels, price),
  /// by name or glob, and which to choose first (`prefer`); see
  /// [`crate::models`].
  #[serde(default)]
  pub models: crate::models::ModelsConfig,
  pub permissions: Option<PermissionsConfig>,
  pub sandbox: Option<SandboxConfig>,
  pub run: Option<RunConfig>,
  pub memory: Option<MemoryConfig>,
  pub helpers: Option<HelpersConfig>,
  pub updates: Option<UpdatesConfig>,
  pub context: Option<ContextConfig>,
  pub checkpoints: Option<CheckpointsConfig>,
  /// `[mcp]`: MCP servers (see docs/mcp.md).
  pub mcp: Option<crate::mcp::config::McpConfig>,
  pub web: Option<WebConfig>,
  /// `[[hooks]]`: commands run when something happens in a session (see
  /// docs/hooks.md), checked by [`crate::hooks::parse_list`].
  #[serde(default)]
  pub hooks: Vec<toml::Value>,
  /// Read the hooks of projects (`.chook/config.toml`) at all; each still
  /// needs approving (default true).
  pub project_hooks: Option<bool>,
  /// `[custom_commands]`: custom slash commands and skills (see
  /// docs/custom-commands.md).
  pub custom_commands: Option<CustomCommandsConfig>,
  /// `[tui]`: full screen or inline, and the full screen's parts (see
  /// docs/tui.md).
  pub tui: Option<TuiConfig>,
  /// The text the file was parsed from, for line numbers.
  #[serde(skip)]
  pub text: Option<std::sync::Arc<str>>,
}

/// Settings for helper agents, with defaults filled in.
#[derive(Debug, Clone, PartialEq)]
pub struct Subagents {
  /// `None` when the system has no data folder and none is configured.
  pub workspaces_dir: Option<PathBuf>,
  pub max_agents: usize,
  pub model: Option<String>,
  pub timeout: std::time::Duration,
  /// How long a helper's question waits for an answer.
  pub question_timeout: std::time::Duration,
}

impl FileConfig {
  /// `agent = false` or `[agent] enabled = false`: no file tools.
  pub fn agent_off(&self) -> bool {
    self.agent.as_ref().and_then(|a| a.enabled) == Some(false)
  }

  /// The 1-based line of byte offset `pos` in the parsed text.
  pub fn line_at(&self, pos: usize) -> Option<usize> {
    self.text.as_deref().map(|t| line_of(t, pos))
  }

  pub fn subagents(&self) -> Subagents {
    Subagents {
      workspaces_dir: match &self.workspaces_dir {
        Some(dir) => Some(expand_tilde(dir)),
        None => data_dir().map(|d| d.join("workspaces")),
      },
      max_agents: self.max_agents.unwrap_or(DEFAULT_MAX_AGENTS),
      model: self.subagent_model.clone(),
      timeout: std::time::Duration::from_secs(
        60 * self
          .subagent_timeout
          .unwrap_or(DEFAULT_SUBAGENT_TIMEOUT_MIN),
      ),
      question_timeout: std::time::Duration::from_secs(
        self
          .question_timeout
          .unwrap_or(DEFAULT_QUESTION_TIMEOUT_SECS),
      ),
    }
  }
}

/// A provider with everything resolved except the key.
#[derive(Debug, Clone, PartialEq)]
pub struct ProviderDef {
  pub name: String,
  pub url: String,
  pub protocol: Protocol,
  pub auth: Auth,
  pub headers: BTreeMap<String, String>,
  pub model: Option<String>,
  pub system: Option<String>,
  pub key: KeySource,
  /// Its embedding model and vector length, when it has one.
  pub embedding_model: Option<String>,
  pub embedding_dimensions: Option<u32>,
}

/// The provider chosen for this run, key included. Serialized only to
/// hand it from the supervisor to the locked session (`use_provider`).
#[derive(Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Provider {
  pub name: String,
  pub url: String,
  pub protocol: Protocol,
  pub auth: Auth,
  /// Extra headers from the config file (values may be secret).
  pub headers: BTreeMap<String, String>,
  pub key: Option<String>,
  /// The `key_cmd` the key came from, run again when the provider
  /// rejects the key (short-lived tokens such as `ant auth
  /// print-credentials --access-token`).
  pub key_cmd: Option<String>,
  pub model: Option<String>,
  pub system: Option<String>,
  /// Its embedding model and vector length (see [`ProviderConfig`]).
  pub embedding_model: Option<String>,
  pub embedding_dimensions: Option<u32>,
}

/// Never shows the key or the header values.
impl std::fmt::Debug for Provider {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("Provider")
      .field("name", &self.name)
      .field("url", &self.url)
      .field("protocol", &self.protocol)
      .field("auth", &self.auth)
      .field("headers", &self.headers.keys().collect::<Vec<_>>())
      .field("key", &self.key.as_ref().map(|_| "<set>"))
      .field("model", &self.model)
      .finish_non_exhaustive()
  }
}

/// Values given on the command line (or via their environment variables).
#[derive(Debug, Default)]
pub struct Overrides {
  pub provider: Option<String>,
  pub url: Option<String>,
  pub model: Option<String>,
  pub system: Option<String>,
}

/// Why a provider was chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
  /// `--url` or `CHOOK_URL`.
  Url,
  /// `-p/--provider`.
  Flag,
  /// `CHOOK_PROVIDER`.
  Env,
  /// `default` in the config file.
  Config,
  /// The first provider whose key is available.
  Auto,
  /// The first provider of the config file that takes no key.
  Keyless,
  /// The only provider in the config file.
  Only,
}

impl Reason {
  pub fn describe(self) -> String {
    match self {
      Reason::Url => "--url or $CHOOK_URL".into(),
      Reason::Flag => "-p/--provider".into(),
      Reason::Env => format!("${PROVIDER_ENV}"),
      Reason::Config => "default in the config file".into(),
      Reason::Auto => "auto-detected: first provider with a key".into(),
      Reason::Keyless => {
        "auto-detected: first provider in the config file that needs no \
         key"
          .into()
      }
      Reason::Only => "the only provider in the config file".into(),
    }
  }
}

/// The provider for this run and why it was picked.
#[derive(Debug, Clone)]
pub struct Selection {
  pub def: ProviderDef,
  pub reason: Reason,
}

/// The config file: `$CHOOK_CONFIG`, else `<config dir>/chook/config.toml`.
/// In chook's Windows sandbox the one the unconfined chook found: Windows
/// does not tell the sandboxed copy where the AppData folder is.
pub fn config_path() -> Option<PathBuf> {
  let path = if let Some(path) =
    std::env::var_os(CONFIG_ENV).filter(|p| !p.is_empty())
  {
    expand_tilde(&path.to_string_lossy())
  } else if let Some(path) = handed_config_path() {
    return Some(path);
  } else {
    crate::paths::config_base()?
      .join("chook")
      .join("config.toml")
  };
  // Spelled out, so that chook's sandbox can use it (see paths::long).
  Some(crate::paths::long(&path))
}

/// chook's data folder: `$CHOOK_DATA_DIR`, else `<data dir>/chook`; in
/// chook's Windows sandbox the one the unconfined chook found.
pub fn data_dir() -> Option<PathBuf> {
  let dir = if let Some(dir) =
    std::env::var_os(DATA_DIR_ENV).filter(|d| !d.is_empty())
  {
    expand_tilde(&dir.to_string_lossy())
  } else if let Some(dir) = handed_data_dir() {
    return Some(dir);
  } else {
    crate::paths::data_base()?.join("chook")
  };
  // Spelled out, so that chook's sandbox can use it (see paths::long).
  Some(crate::paths::long(&dir))
}

#[cfg(windows)]
fn handed_config_path() -> Option<PathBuf> {
  crate::appcontainer::handed_config_path()
}

#[cfg(not(windows))]
fn handed_config_path() -> Option<PathBuf> {
  None
}

#[cfg(windows)]
fn handed_data_dir() -> Option<PathBuf> {
  crate::appcontainer::handed_data_dir()
}

#[cfg(not(windows))]
fn handed_data_dir() -> Option<PathBuf> {
  None
}

pub fn expand_tilde(path: &str) -> PathBuf {
  match path.strip_prefix("~/").zip(crate::paths::home_dir()) {
    // On Windows with its own separators, so that `~/.claude/CLAUDE.md`
    // shows as `~\.claude\CLAUDE.md`, not half and half.
    Some((rest, home)) if cfg!(windows) => home.join(rest.replace('/', "\\")),
    Some((rest, home)) => home.join(rest),
    None => PathBuf::from(path),
  }
}

/// `path` for display, with the home folder as `~`: the reverse of
/// [`expand_tilde`]. Keeps user names out of what is shown on screen.
pub fn tilde(path: &Path) -> String {
  tilde_in(path, crate::paths::home_dir().as_deref())
}

fn tilde_in(path: &Path, home: Option<&Path>) -> String {
  // A home folder of `/` would turn every path into `~/...`.
  let home = home.filter(|h| h.parent().is_some());
  match home.and_then(|h| crate::paths::below(path, h)) {
    Some(rest) if rest.as_os_str().is_empty() => "~".to_string(),
    Some(rest) => {
      format!("~{}{}", std::path::MAIN_SEPARATOR, rest.display())
    }
    None => path.display().to_string(),
  }
}

/// The config file as first read by this process.
static FIRST_LOAD: std::sync::OnceLock<FileConfig> = std::sync::OnceLock::new();

pub fn load_file_config() -> Result<FileConfig> {
  let file = match config_path() {
    Some(path) => read_file_config(&path)?,
    None => FileConfig::default(),
  };
  let _ = FIRST_LOAD.set(file.clone());
  Ok(file)
}

/// The config file now, or as it was when this process first read it if
/// it cannot be read any more (in agent mode, the kernel lock keeps chook
/// out of the config folder).
pub fn current_or_first_file_config() -> Result<FileConfig> {
  load_file_config().or_else(|e| FIRST_LOAD.get().cloned().ok_or(e))
}

fn read_file_config(path: &Path) -> Result<FileConfig> {
  // In the AppContainer the file is out of reach: the warden read it.
  #[cfg(windows)]
  if let Some(text) = crate::appcontainer::handed_config(path) {
    return parse_file_config(&text)
      .map_err(|e| anyhow!("config file {}, {e:#}", path.display()));
  }
  match std::fs::read_to_string(path) {
    Ok(text) => parse_file_config(&text)
      .map_err(|e| anyhow!("config file {}, {e:#}", path.display())),
    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
      Ok(FileConfig::default())
    }
    Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
  }
}

/// Parses and checks a config file. Errors name the line and the section,
/// e.g. "line 5, in [providers.work]: unknown field `modle` ...".
pub fn parse_file_config(text: &str) -> Result<FileConfig> {
  let mut file: FileConfig =
    toml::from_str(text).map_err(|e| anyhow!(describe_toml_error(text, &e)))?;
  validate(text, &file)?;
  if !file.hooks.is_empty() {
    crate::hooks::parse_list(text, Path::new(""), crate::hooks::Origin::User)?;
  }
  file.text = Some(text.into());
  Ok(file)
}

/// 1-based line of byte offset `pos`.
fn line_of(text: &str, pos: usize) -> usize {
  text[..pos.min(text.len())].matches('\n').count() + 1
}

/// The `[table]` header in force at byte offset `pos`, if any.
fn section_at(text: &str, pos: usize) -> Option<String> {
  text[..pos.min(text.len())]
    .lines()
    .rev()
    .map(str::trim)
    .find(|l| l.starts_with('[') && !l.starts_with("[["))
    .map(|l| match l.find(']') {
      Some(end) => l[..=end].to_string(),
      None => l.to_string(),
    })
}

/// Where a section is defined: "line 7, in [providers.work]" or just the
/// section when its header cannot be found (inline tables, dotted keys).
fn locate_section(text: &str, name: &str) -> String {
  let headers = [
    format!("[providers.{name}]"),
    format!("[providers.\"{name}\"]"),
    format!("[providers.'{name}']"),
  ];
  let mut offset = 0;
  for line in text.split_inclusive('\n') {
    if headers.iter().any(|h| line.trim() == h) {
      return format!("line {}, in {}", line_of(text, offset), headers[0]);
    }
    offset += line.len();
  }
  format!("in {}", headers[0])
}

/// The names in backticks after the first one in a serde message such as
/// "unknown field `modle`, expected one of `url`, `auth`".
fn backticked(message: &str) -> Vec<&str> {
  message.split('`').skip(1).step_by(2).collect()
}

fn describe_toml_error(text: &str, err: &toml::de::Error) -> String {
  let message = err.message().trim();
  let mut out = String::new();
  if let Some(span) = err.span() {
    out.push_str(&format!("line {}", line_of(text, span.start)));
    if let Some(section) = section_at(text, span.start) {
      out.push_str(&format!(", in {section}"));
    }
    out.push_str(": ");
  }
  let is_unknown = message.starts_with("unknown field")
    || message.starts_with("unknown variant");
  let names = backticked(message);
  if is_unknown
    && let Some((wrong, expected)) = names.split_first()
    && let Some(right) = closest(wrong, expected.iter().copied())
  {
    let what = message.split('`').next().unwrap_or("").trim();
    out.push_str(&format!("{what} `{wrong}`; did you mean `{right}`?"));
  } else {
    out.push_str(message);
  }
  out
}

/// Levenshtein distance, for "did you mean" hints.
fn edit_distance(a: &str, b: &str) -> usize {
  let b: Vec<char> = b.chars().collect();
  let mut row: Vec<usize> = (0..=b.len()).collect();
  for (i, ca) in a.chars().enumerate() {
    let mut prev = row[0];
    row[0] = i + 1;
    for (j, cb) in b.iter().enumerate() {
      let cur = row[j + 1];
      row[j + 1] = (prev + usize::from(ca != *cb)).min(row[j] + 1).min(cur + 1);
      prev = cur;
    }
  }
  row[b.len()]
}

/// The candidate closest to `wrong`, if it is close enough to be a typo.
pub fn closest<'a>(
  wrong: &str,
  candidates: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
  let wrong = wrong.to_lowercase();
  let limit = if wrong.chars().count() <= 4 { 1 } else { 2 };
  candidates
    .into_iter()
    .map(|c| (edit_distance(&wrong, &c.to_lowercase()), c))
    .filter(|(d, _)| *d <= limit)
    .min_by_key(|(d, _)| *d)
    .map(|(_, c)| c)
}

/// Checks what the TOML types cannot: sections that are neither a preset
/// nor complete, bad URLs, empty header names, an unknown `default`.
fn validate(text: &str, file: &FileConfig) -> Result<()> {
  let preset_names: Vec<String> =
    presets::presets().into_iter().map(|p| p.name).collect();
  let is_preset = |n: &str| preset_names.iter().any(|p| p == n);
  for (name, cfg) in &file.providers {
    let at = || locate_section(text, name);
    match &cfg.url {
      None if !is_preset(name) => {
        let hint = match closest(name, preset_names.iter().map(String::as_str))
        {
          Some(p) => format!(
            "; did you mean [providers.{p}]? (built-in providers need no \
             url)"
          ),
          None => "; add url = \"https://.../v1\", or use the name of a \
                   built-in provider (see `chook --providers`)"
            .into(),
        };
        bail!(
          "{}: `{name}` is not a built-in provider and has no url{hint}",
          at()
        );
      }
      Some(url)
        if !url.starts_with("http://") && !url.starts_with("https://") =>
      {
        bail!(
          "{}: url must start with http:// or https:// (got `{url}`)",
          at()
        );
      }
      _ => {}
    }
    match &cfg.auth {
      Some(Auth::Header(h))
        if reqwest::header::HeaderName::from_bytes(h.as_bytes()).is_err() =>
      {
        bail!("{}: `{h}` is not a valid header name for auth", at());
      }
      Some(Auth::Query(q)) if q.trim().is_empty() => {
        bail!("{}: auth query parameter name is empty", at());
      }
      _ => {}
    }
    for (header, value) in cfg.headers.iter().flatten() {
      if let Err(why) = check_header(header, value) {
        bail!("{}: headers: {why}", at());
      }
    }
  }
  for (key, value, max) in [
    ("max_agents", file.max_agents.map(|v| v as u64), 16),
    ("subagent_timeout", file.subagent_timeout, 24 * 60),
    ("question_timeout", file.question_timeout, 24 * 60 * 60),
  ] {
    if let Some(value) = value
      && !(1..=max).contains(&value)
    {
      bail!("{key} must be between 1 and {max} (got {value})");
    }
  }
  if let Some(agent) = &file.agent {
    let at = |key: &str| {
      key_line(text, key, Some("[agent]"))
        .map(|l| format!("line {l}, "))
        .unwrap_or_default()
    };
    if let Some(n) = agent.max_rounds
      && n > crate::limits::MAX_ROUNDS_SETTING
    {
      bail!(
        "{}in [agent]: max_rounds must be between 0 (no limit) and {} \
         (got {n})",
        at("max_rounds"),
        crate::limits::MAX_ROUNDS_SETTING
      );
    }
    if let Some(c) = agent.max_turn_cost
      && !(c.is_finite() && c >= 0.0)
    {
      bail!(
        "{}in [agent]: max_turn_cost is in dollars, 0 or more (got {c})",
        at("max_turn_cost")
      );
    }
  }
  validate_permissions(text, file.permissions.as_ref())?;
  if let Some(mcp) = &file.mcp {
    crate::mcp::config::validate(mcp)?;
  }
  if let Some(budget) = file.memory.as_ref().and_then(|m| m.budget)
    && !(1..=MAX_MEMORY_BUDGET).contains(&budget)
  {
    let at = key_line(text, "budget", Some("[memory]"))
      .map(|l| format!("line {l}, "))
      .unwrap_or_default();
    bail!(
      "{at}in [memory]: budget must be between 1 and {MAX_MEMORY_BUDGET} \
       characters (got {budget})"
    );
  }
  if let Some(sandbox) = &file.sandbox {
    for program in sandbox.exec.iter().flatten() {
      if !EXEC_PROGRAMS.contains(&program.as_str()) {
        let at = key_line(text, "exec", Some("[sandbox]"))
          .map(|l| format!("line {l}, "))
          .unwrap_or_default();
        bail!(
          "{at}in [sandbox]: exec names `{program}`, but chook can only \
           start {} for you",
          EXEC_PROGRAMS.join(", ")
        );
      }
    }
  }
  if let Some(default) = &file.default
    && !is_preset(default)
    && !file.providers.contains_key(default)
  {
    let names = all_providers(file);
    let hint = closest(default, names.iter().map(|d| d.name.as_str()))
      .map(|n| format!("; did you mean `{n}`?"))
      .unwrap_or_else(|| "; see `chook --providers`".into());
    let line = text
      .split_inclusive('\n')
      .scan(0, |off, l| {
        let start = *off;
        *off += l.len();
        Some((start, l))
      })
      .find(|(start, l)| {
        l.trim_start().starts_with("default")
          && section_at(text, *start).is_none()
      })
      .map(|(start, _)| format!("line {}: ", line_of(text, start)))
      .unwrap_or_default();
    bail!("{line}default names unknown provider `{default}`{hint}");
  }
  Ok(())
}

/// Checks one entry of a provider's `headers`. The value is never part of
/// the message, since it may be a secret.
pub fn check_header(name: &str, value: &str) -> Result<(), String> {
  use reqwest::header::{HeaderName, HeaderValue};
  let parsed = HeaderName::from_bytes(name.as_bytes())
    .map_err(|_| format!("`{name}` is not a valid header name"))?;
  if HeaderValue::from_str(value).is_err() {
    return Err(format!(
      "the value of `{name}` is not a valid header value (no line breaks \
       or control characters)"
    ));
  }
  // chook sets these itself; a different value would break requests.
  for reserved in ["content-type", "content-length", "host"] {
    if parsed.as_str() == reserved {
      return Err(format!("`{name}` is set by chook and cannot be changed"));
    }
  }
  Ok(())
}

/// Checks every rule of `[permissions]`; errors name the line.
pub fn validate_permissions(
  text: &str,
  permissions: Option<&PermissionsConfig>,
) -> Result<()> {
  use crate::permissions::{Source, parse_rule};
  let Some(permissions) = permissions else {
    return Ok(());
  };
  let home = crate::paths::home_dir();
  for (policy, list) in permissions.lists() {
    for entry in list {
      if let Err(e) =
        parse_rule(entry.get_ref(), policy, Source::Flag, home.as_deref())
      {
        bail!(
          "line {}, in [permissions]: {policy} entry `{}`: {e}",
          line_of(text, entry.span().start),
          entry.get_ref().trim()
        );
      }
    }
  }
  Ok(())
}

/// The line of `key = ...` inside `section` (or at the top level).
fn key_line(text: &str, key: &str, section: Option<&str>) -> Option<usize> {
  let mut offset = 0;
  for line in text.split_inclusive('\n') {
    let here = section_at(text, offset);
    let trimmed = line.trim_start();
    if here.as_deref() == section
      && trimmed.starts_with(key)
      && trimmed[key.len()..].trim_start().starts_with('=')
    {
      return Some(line_of(text, offset));
    }
    offset += line.len();
  }
  None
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

  /// Which source `resolve` would use and whether it looks usable,
  /// without running `key_cmd`.
  pub fn status(&self) -> KeyStatus {
    let ok = |source: String, note| KeyStatus {
      available: true,
      source,
      note,
    };
    let missing = |source: String, note| KeyStatus {
      available: false,
      source,
      note: Some(note),
    };
    if self.key.is_some() {
      return ok("key in config file".into(), None);
    }
    if let Some(var) = &self.key_env
      && std::env::var(var).is_ok_and(|v| !v.trim().is_empty())
    {
      return ok(format!("${var}"), None);
    }
    if let Some(file) = &self.key_file
      && expand_tilde(file).is_file()
    {
      return ok(file.clone(), None);
    }
    if let Some(cmd) = &self.key_cmd {
      return ok(format!("`{cmd}`"), Some("not run"));
    }
    if let Some(place) = self.stored_place() {
      return ok(format!("stored ({})", place.label()), None);
    }
    if let Some(file) = &self.key_file {
      return missing(file.clone(), "file not found");
    }
    if let Some(var) = &self.key_env {
      return missing(format!("${var}"), "not set");
    }
    missing(
      "no key configured".into(),
      "chook --login, or set key_env, key_file or key_cmd",
    )
  }

  /// The kind of source [`status`](Self::status) names, in the same
  /// order: `config`, `env`, `file`, `command`, `keyring`, `stored-file`,
  /// or `none` when no source delivers a key.
  pub fn kind(&self) -> &'static str {
    if self.key.is_some() {
      return "config";
    }
    if let Some(var) = &self.key_env
      && std::env::var(var).is_ok_and(|v| !v.trim().is_empty())
    {
      return "env";
    }
    if let Some(file) = &self.key_file
      && expand_tilde(file).is_file()
    {
      return "file";
    }
    if self.key_cmd.is_some() {
      return "command";
    }
    match self.stored_place() {
      Some(keystore::Place::Keyring) => "keyring",
      Some(keystore::Place::File(_)) => "stored-file",
      None => "none",
    }
  }

  /// Where the key saved by `chook --login` is, if there is one.
  pub fn stored_place(&self) -> Option<keystore::Place> {
    let stored = self.stored.as_ref()?;
    stored.store.locate(&stored.account)
  }

  /// The key saved by `chook --login`, if any.
  fn resolve_stored(&self) -> Result<Option<String>> {
    match &self.stored {
      Some(s) => Ok(s.store.get(&s.account)?.map(|(key, _)| key)),
      None => Ok(None),
    }
  }

  /// This source without the stored key: what the config file and the
  /// environment provide.
  pub fn configured(&self) -> KeySource {
    KeySource {
      stored: None,
      ..self.clone()
    }
  }

  /// True when a key can be obtained without running anything.
  pub fn looks_available(&self) -> bool {
    self.status().available
  }

  /// The `key_cmd` that [`KeySource::resolve`] takes the key from, if it
  /// is that one: a key from it can be fetched again later.
  pub fn refresh_cmd(&self) -> Option<String> {
    let env_set = self
      .key_env
      .as_ref()
      .is_some_and(|v| std::env::var(v).is_ok_and(|v| !v.trim().is_empty()));
    let file_there = self
      .key_file
      .as_ref()
      .is_some_and(|f| expand_tilde(f).is_file());
    if self.key.is_some() || env_set || file_there {
      return None;
    }
    self.key_cmd.clone()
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
      let missing = !path.is_file() && self.key_cmd.is_none();
      if missing && let Some(key) = self.resolve_stored()? {
        return Ok(Some(key));
      }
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
    if let Some(key) = self.resolve_stored()? {
      return Ok(Some(key));
    }
    if let Some(var) = &self.key_env {
      bail!("environment variable {var} is not set");
    }
    Ok(None)
  }
}

pub fn run_key_cmd(cmd: &str) -> Result<String> {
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
  let mut defs = configured_providers(file);
  let store = keystore::Store::from_config(file);
  for def in &mut defs {
    def.key.stored = Some(StoredKey {
      account: def.name.clone(),
      store: store.clone(),
    });
  }
  defs
}

/// Like [`all_providers`], without stored keys.
fn configured_providers(file: &FileConfig) -> Vec<ProviderDef> {
  let mut defs: Vec<ProviderDef> = presets::presets();
  for (name, cfg) in &file.providers {
    match defs.iter_mut().find(|d| &d.name == name) {
      Some(def) => {
        if let Some(url) = &cfg.url {
          def.url = url.clone();
        }
        if let Some(protocol) = cfg.protocol {
          def.protocol = protocol;
        }
        if let Some(auth) = &cfg.auth {
          def.auth = auth.clone();
        }
        if let Some(headers) = &cfg.headers {
          def.headers = headers.clone();
        }
        if cfg.model.is_some() {
          def.model = cfg.model.clone();
        }
        if cfg.system.is_some() {
          def.system = cfg.system.clone();
        }
        if cfg.embedding_model.is_some() {
          def.embedding_model = cfg.embedding_model.clone();
        }
        if cfg.embedding_dimensions.is_some() {
          def.embedding_dimensions = cfg.embedding_dimensions;
        }
        def.key = def.key.overlay(&cfg.key_source());
      }
      None => defs.push(ProviderDef {
        name: name.clone(),
        url: cfg.url.clone().unwrap_or_default(),
        protocol: cfg.protocol.unwrap_or_default(),
        auth: cfg.auth.clone().unwrap_or_else(|| {
          match cfg.protocol.unwrap_or_default() {
            Protocol::OpenAi => Auth::Bearer,
            Protocol::Anthropic => Auth::Header(ANTHROPIC_KEY_HEADER.into()),
          }
        }),
        headers: cfg.headers.clone().unwrap_or_default(),
        model: cfg.model.clone(),
        system: cfg.system.clone(),
        key: cfg.key_source(),
        embedding_model: cfg.embedding_model.clone(),
        embedding_dimensions: cfg.embedding_dimensions,
      }),
    }
  }
  defs
}

/// The environment variables of the built-in providers, for hints.
pub fn preset_key_vars() -> Vec<String> {
  presets::presets()
    .into_iter()
    .filter_map(|p| p.key.key_env)
    .collect()
}

/// Picks the provider for this run (without fetching its key).
pub fn select_provider(
  file: &FileConfig,
  overrides: &Overrides,
) -> Result<ProviderDef> {
  choose_provider(file, overrides).map(|s| s.def)
}

/// Like `select_provider`, and also says why.
pub fn choose_provider(
  file: &FileConfig,
  overrides: &Overrides,
) -> Result<Selection> {
  if let Some(url) = &overrides.url {
    return Ok(Selection {
      def: ProviderDef {
        name: "custom".into(),
        url: url.clone(),
        protocol: Protocol::OpenAi,
        auth: Auth::Bearer,
        headers: BTreeMap::new(),
        model: None,
        system: None,
        key: KeySource {
          key_env: Some(API_KEY_ENV.into()),
          ..KeySource::default()
        },
        embedding_model: None,
        embedding_dimensions: None,
      },
      reason: Reason::Url,
    });
  }
  let defs = all_providers(file);
  let env = std::env::var(PROVIDER_ENV).ok().filter(|s| !s.is_empty());
  let wanted = match (&overrides.provider, env, &file.default) {
    (Some(name), _, _) => Some((name.clone(), Reason::Flag)),
    (None, Some(name), _) => Some((name, Reason::Env)),
    (None, None, Some(name)) => Some((name.clone(), Reason::Config)),
    (None, None, None) => None,
  };
  if let Some((name, reason)) = wanted {
    let hint = closest(&name, defs.iter().map(|d| d.name.as_str()))
      .map(|n| format!("; did you mean `{n}`?"))
      .unwrap_or_else(|| "; see `chook --providers`".into());
    let def =
      defs
        .iter()
        .find(|d| d.name == name)
        .cloned()
        .with_context(|| {
          format!(
            "unknown provider `{name}` (from {}){hint}",
            reason.describe()
          )
        })?;
    return Ok(Selection { def, reason });
  }
  match auto_detect(file, &defs) {
    Some((def, reason)) => Ok(Selection { def, reason }),
    None => bail!(no_provider_text(file, &defs, config_path().as_deref())),
  }
}

/// The provider a run without `-p`, `$CHOOK_PROVIDER` or `default` uses,
/// and why:
///
/// 1. in the Windows sandbox, the one the warden's settings choose: it
///    read the keys that the sandbox cannot (stored keys, key files);
/// 2. the first provider whose key is available, in preset order (the
///    built-in ones first, then those of the config file by name);
/// 3. the first provider of the config file that takes no key;
/// 4. the only provider of the config file, whatever its key: its own
///    error then says what is missing.
fn auto_detect(
  file: &FileConfig,
  defs: &[ProviderDef],
) -> Option<(ProviderDef, Reason)> {
  #[cfg(windows)]
  if let Some(name) = crate::appcontainer::handed_provider()
    && let Some(def) = defs.iter().find(|d| d.name == name)
  {
    return Some((def.clone(), Reason::Auto));
  }
  if let Some(def) = defs.iter().find(|d| d.key.looks_available()) {
    return Some((def.clone(), Reason::Auto));
  }
  let in_file = |d: &&ProviderDef| file.providers.contains_key(&d.name);
  if let Some(def) = defs
    .iter()
    .filter(in_file)
    .find(|d| d.auth == Auth::None && !d.url.is_empty())
  {
    return Some((def.clone(), Reason::Keyless));
  }
  if file.providers.len() == 1 {
    return defs.iter().find(in_file).map(|d| (d.clone(), Reason::Only));
  }
  None
}

/// Why a provider cannot be used: what its key source lacks, or its
/// missing address.
pub fn unusable_why(def: &ProviderDef) -> String {
  if def.url.is_empty() {
    return "no url in its section".into();
  }
  let status = def.key.status();
  match (&def.key.key_file, &def.key.key_env, status.note) {
    (Some(f), _, Some("file not found")) => {
      format!("key_file {} not found", tilde(&expand_tilde(f)))
    }
    (None, Some(var), Some("not set")) => {
      format!("${var} is not set and no key is stored")
    }
    _ if inside_sandbox() => format!(
      "no key that chook can read in its sandbox; `chook --login {}` \
       stores one",
      def.name
    ),
    _ => format!("no key; `chook --login {}` stores one", def.name),
  }
}

/// This process is chook's confined copy in the Windows sandbox, which
/// cannot read stored keys or key files.
#[cfg(windows)]
fn inside_sandbox() -> bool {
  crate::appcontainer::inside()
}

#[cfg(not(windows))]
fn inside_sandbox() -> bool {
  false
}

/// The error when no provider can be chosen: which config file was read
/// (or that there is none), why each of its providers cannot be used,
/// and what to do. Never shows a key.
fn no_provider_text(
  file: &FileConfig,
  defs: &[ProviderDef],
  path: Option<&Path>,
) -> String {
  let vars = preset_key_vars().join(", ");
  let shown = path.map(tilde);
  let mut out = String::from("no provider is set up");
  let configured: Vec<&ProviderDef> = defs
    .iter()
    .filter(|d| file.providers.contains_key(&d.name))
    .collect();
  match (&shown, file.text.is_some()) {
    (Some(path), true) if configured.is_empty() => {
      out.push_str(&format!(" (the config file {path} names no provider)"));
    }
    (Some(path), true) => {
      out.push_str(&format!(
        ". The config file {path} has providers, but none can be used \
         here:"
      ));
      for def in &configured {
        out.push_str(&format!("\n  {}: {}", def.name, unusable_why(def)));
      }
      let first = configured[0].name.as_str();
      out.push_str(&format!(
        "\nRun `chook --login {first}` to store its key, or choose one with \
         `chook config set default {first}`"
      ));
      if inside_sandbox() {
        out.push_str(
          " (chook runs in its Windows sandbox here, where stored keys \
           and key files cannot be read)",
        );
      }
      out.push_str("; `chook --providers` shows every provider");
      return out;
    }
    (Some(path), false) => {
      out.push_str(&format!(" (there is no config file at {path})"));
    }
    (None, _) => out.push_str(
      " (this system has no config folder; `CHOOK_CONFIG` can name the \
       config file)",
    ),
  }
  out.push_str(&format!(
    ". Run `chook --login` to enter an API key, set an API key variable \
     ({vars}), or add a provider to the config file (`chook --init-config` \
     writes a commented one); `chook --providers` shows what is available"
  ));
  out
}

impl Provider {
  pub fn load(overrides: Overrides) -> Result<Provider> {
    let file = load_file_config()?;
    let def = select_provider(&file, &overrides)?;
    if def.url.is_empty() {
      bail!("provider `{}` has no url in the config file", def.name);
    }
    // In the AppContainer neither key files, nor the key store, nor a
    // key_cmd can be reached: the warden got the key.
    #[cfg(windows)]
    let handed = crate::appcontainer::handed_key(&def.name);
    #[cfg(not(windows))]
    let handed: Option<Option<String>> = None;
    let key = match handed {
      Some(key) => key,
      None => def
        .key
        .resolve()
        .with_context(|| format!("no key for provider `{}`", def.name))?,
    };
    if key.is_none() && def.auth != Auth::None {
      bail!(
        "provider `{}` needs a key: run `chook --login {}`, or set key_env, \
         key_file, key_cmd or key in its config section",
        def.name,
        def.name
      );
    }
    let system = overrides.system.or(def.system).or(file.system.clone());
    Ok(Provider {
      name: def.name,
      url: def.url.trim_end_matches('/').to_string(),
      protocol: def.protocol,
      auth: def.auth,
      headers: def.headers,
      key,
      key_cmd: def.key.refresh_cmd(),
      model: overrides.model.or(def.model),
      system,
      embedding_model: def.embedding_model,
      embedding_dimensions: def.embedding_dimensions,
    })
  }
}

pub const TEMPLATE: &str = r#"# chook configuration.
#
# Built-in providers (see `chook --providers`) work without any entry here
# as soon as their API key variable is set: openai, anthropic, gemini,
# mistral, deepseek, groq, xai, openrouter, together, ollama.
# A [providers.<name>] section with a built-in name overrides just the
# fields you write; any other name defines a new provider and needs a url.
# More examples: docs/providers.md in the chook repository.
# CHOOK_CONFIG=/some/file.toml makes chook read another file instead.

# Provider used when you don't pass -p (otherwise: the first one with a key).
# default = "openai"

# The model can read and change the files of the folder chook starts in
# (see [permissions] below). agent = false here, or enabled = false in
# the section [agent] below, makes it a plain chat without file tools,
# like `chook --chat`.

# System prompt for every provider (a provider's own `system` wins).
# system = "Answer briefly. Use metric units."

# Colour theme: psychotropic (the default), ocean, solarized, github (for
# light terminals), or one of your own; `chook --themes` lists them.
# theme = "ocean"

# The hatching chick at the start, the chicken fact under the banner, the
# mascot in the status line and the other poultry. Off with fun = false
# (or CHOOK_ANIMATIONS=off).
# fun = false

# How hard models that offer it think before answering: low, medium,
# high, xhigh or max. A provider section can set its own; --effort and
# the arrow keys in /model change it for a session. Models that do not
# take the level asked for get the nearest one below.
# effort = "high"

# The line with tokens, cost and time after an answer: "oneshot" (the
# default: after `chook "question"`; the chat shows the same in its status
# line), "always" (after every answer in the chat too) or "never".
# footer = "always"

# Helper agents (in a git repository; see docs/subagents.md).
# Where their workspaces live (default: the "workspaces" folder in chook's
# data folder):
# workspaces_dir = "~/chook-workspaces"
# How many run at once; more wait in a queue:
# max_agents = 3
# Their model (default: the model you are chatting with):
# subagent_model = "mistral-small"
# Minutes a helper may work before it is stopped:
# subagent_timeout = 15
# Seconds a helper waits for the answer to a question it asks before it
# decides itself:
# question_timeout = 300

# Where `chook --login` keeps keys: "auto" (the system keyring when one is
# running, otherwise a file in the "keys" folder next to this file),
# "keyring" or "file". Keys are never written into this file.
# key_store = "auto"

# What the model may do (docs/permissions.md). The mode is the starting
# point: "chat" (no file tools), "plan" (read-only), "ask" (every change
# asks), "auto-edit" (the default: changes inside the folder apply without
# asking, helper agents ask) or "yolo" (nothing asks). Shift+Tab in the
# chat switches it. Rules win over the mode: "<class>" or "<class>:<glob>"
# with the classes read, write, edit, delete, spawn, merge, helpers, run,
# exec, memory, mcp and web ("memory:write" is saving, changing and
# forgetting memories; "delete" asks in auto-edit too; "helpers:discard"
# is deleting a helper's unmerged work, which always asks; "web" takes a
# domain, such as "web:docs.rs", or "web:search"). Globs
# are relative to the folder, or absolute ("~/notes/**"). A deny always
# wins, then ask, then allow. A project can add rules of its own in
# .chook/config.toml, but only deny and ask: it can never loosen these.
#
# [permissions]
# mode = "auto-edit"
# allow = ["edit:src/**"]
# ask = ["write"]
# deny = ["read:secrets/**", "edit:Cargo.lock"]

# The sandbox. On Linux the Landlock kernel lock keeps chook inside the
# folder, on Windows an AppContainer does; false leaves only chook's own
# path checks. Extra folders are
# absolute or start with ~/; the tools see them under their full path.
# exec lists what chook may start for you: "editor" (Ctrl+G), "shell"
# (a shell in a helper's workspace, from /workspaces) and "screenshot"
# (/screenshot); [] switches them off. network = "provider" lets a
# locked chook connect only to the provider's port (Linux 6.7 and
# later); "any" does not restrict it.
#
# [sandbox]
# landlock = true
# appcontainer = true
# extra_read = ["~/notes"]
# extra_write = ["~/scratch"]
# exec = ["editor", "screenshot"]
# network = "provider"

# The model's commands (docs/commands.md): builds, tests, git, in a
# sandbox of their own (the project, your toolchains, HTTPS and DNS by
# default). Rules such as "run:cargo test*" in the allow list under
# permissions let commands run without asking. network = "none" keeps
# them offline, except the commands of network_commands (HTTPS; by
# default git clone, fetch, pull, ls-remote and submodule update).
#
# [run]
# enabled = true
# network = "provider"
# network_commands = ["git clone*", "git fetch*", "npm install*"]
# timeout = 120
# max_timeout = 600
# background = 4
# output_limit = 30000
# read = ["~/opt/toolchains"]
# write = ["~/scratch"]
# env = ["RUST_LOG", "RUST_BACKTRACE=1"]
# shell = "sh"
# protect_git = true

# The memory (docs/memory.md): facts the model saves with `remember` and
# finds again in later sessions, and the instruction files CHOOK.md (in
# this folder, and in a project). budget is how many characters of the
# memory's index go into every conversation. --no-memory switches both off
# for one run; `/memory` in the chat shows what is kept. The memory stays
# on this computer.
# embeddings: how recall finds facts that say the same in other words:
# "local" (the default: a small model on this computer, downloaded once),
# "off" (words only), or a provider's embeddings, which sends the facts'
# text to that provider, e.g. { provider = "openai", dimensions = 768 }.
#
# [memory]
# enabled = true
# instructions = true
# budget = 8000
# embeddings = "local"

# Helper agents (more settings for them are at the top). orchestrate =
# true (the default): the model you talk to plans the work, hands it to
# helpers, reviews their changes and asks you to merge them. false: it
# does most of the work itself and delegates only independent parts.
# /orchestrate in the chat switches it for a session; a project can only
# switch it off. keep_merged = false (the default) deletes a helper's
# workspace right after its work was merged (its commits stay in your
# project's history); true keeps it until you drop it. Finished helpers
# whose work was never merged count as stale after stale_days days:
# chook lists them, and /prune stale deletes them after asking.
# Stop (Esc, Ctrl+C, the app's Stop button) stops the helpers too,
# keeping what they changed so far in their workspaces; with the
# setting stop_with_main = false it stops only the main agent's answer.
#
# [helpers]
# orchestrate = true
# keep_merged = false
# stale_days = 14
# stop_with_main = true

# How long one question may keep the tools busy (docs/agent.md). After
# max_rounds rounds of tool calls chook asks whether to go on (scripts
# stop there, helpers stop with a summary); 0 means no limit.
# max_turn_cost asks the same once a question has cost that many dollars
# (it needs a price for the model, see [models], or a provider that
# reports costs). A project can only lower them.
#
# [agent]
# enabled = true
# max_rounds = 200
# max_turn_cost = 2.0

# New versions (docs/updates.md): once a day chook asks GitHub whether a
# newer release is out and says so under the banner. It sends nothing
# about you. check = false (or CHOOK_NO_UPDATE_CHECK=1) switches it off.
# With apply (the default), a new release is downloaded, checked against
# chook's release signature, and installed the next time chook starts on
# a terminal while no other chook runs; apply = false leaves that to
# `chook update`.
#
# [updates]
# check = true
# apply = true

# Long conversations (docs/context.md): when a conversation fills the
# model's context window past threshold, chook first cuts old tool outputs
# down to a line, then has the model summarize the older part and keeps
# the last keep_turns questions word for word. Nothing is lost: what was
# summarized stays searchable on this computer, the model can look it up,
# and with auto_recall chook adds what fits each new question. /compact in
# the chat does it at once, /context shows what fills the window.
# compact_model: a cheaper model for the summaries (same provider).
#
# [context]
# auto_compact = true
# threshold = 0.8
# keep_turns = 2
# elide_after = 4
# auto_recall = true
# compact_model = "claude-haiku-5-5"
#
# Earlier conversations, searchable from a new one (off by default; they
# stay on this computer): history = "project" for this project's, "all"
# for every project's; history_recall = true adds what fits each question.
# history = "project"
# history_recall = false

# What chook keeps of the files before it changes them, for /undo and
# /rewind (docs/agent.md): on, and at most 256 MB per conversation.
#
# [checkpoints]
# enabled = true
# max_mb = 256

# The web (docs/web.md): web_fetch reads a page, cut down to its content;
# each new site asks first (rules: "web:docs.rs", "web:*.github.com").
# web_search goes to: "provider" (Claude's own search; the default for a
# Claude provider), "searxng" (with searxng_url), "brave" or "tavily"
# (with an API key: key_env, key_file or key_cmd), or "off". Addresses
# and queries leave this computer. Addresses on this computer and in
# private networks are never fetched unless allow_private = true.
#
# [web]
# enabled = true
# search = "searxng"
# searxng_url = "http://localhost:8888"
# key_env = "BRAVE_API_KEY"
# allow_private = false

# Hooks (docs/hooks.md): commands of yours that run when something
# happens: PreToolUse (may refuse a call), PostToolUse (after a call: a
# formatter, the tests), UserPromptSubmit and SessionStart (may add
# context), Stop, HelperStart, HelperStop. They run in the commands'
# sandbox; {path} is the file of the call. A project's hooks (in its
# .chook/config.toml) run only once approved with /hooks;
# `project_hooks = false` at the top of this file ignores them.
#
# [[hooks]]
# event = "PostToolUse"
# match = "write|edit:**/*.rs"
# run = "rustfmt {path}"
# timeout = 60

# Custom commands and skills (docs/custom-commands.md): Markdown files in
# commands/ and skills/ next to this file, and in a project's
# .chook/commands/ and .chook/skills/. claude reads a project's
# .claude/commands/ and .claude/skills/ too, claude_user ~/.claude/'s.
#
# [custom_commands]
# enabled = true
# claude = true
# claude_user = false
# skills = true

# The chat on a terminal (docs/tui.md): "fullscreen" takes the whole
# window, with tabs, a pane with its own scrollback and the mouse;
# "inline" stays below your shell's output (also: chook --inline).
#
# [tui]
# mode = "fullscreen"
# side = false
# hints = true

# Keys: `chook --login` asks for one and stores it. Or give one of key_env,
# key_file, key_cmd or key; these win over a stored key.
#
# [providers.mistral]
# key_file = "~/.config/chook/mistral-key"
# model = "mistral-medium-latest"
#
# [providers.openai]
# key_cmd = "pass show openai"
# model = "gpt-6.1-terra"
#
# The Claude API (its own protocol), signed in with Anthropic's `ant` CLI
# (`ant auth login`) instead of an API key:
# [providers.anthropic]
# auth = "bearer"
# key_cmd = "ant auth print-credentials --access-token"
# headers = { "anthropic-beta" = "oauth-2025-04-20" }
#
# Any OpenAI-compatible server, e.g. a LiteLLM proxy:
# [providers.work]
# url = "https://llm.example.com/v1"
# key_env = "WORK_LLM_KEY"
# model = "some-model"
#
# Google Vertex AI with an express-mode API key, sent as a header
# (with auth = { query = "key" } it goes into the URL instead):
# [providers.vertex]
# url = "https://aiplatform.googleapis.com/v1/projects/PROJECT/locations/global/endpoints/openapi"
# auth = { header = "x-goog-api-key" }
# key_file = "~/.config/chook/vertex-key"
# model = "google/gemini-3.8-flash"
#
# A local server without a key (llama.cpp, vLLM, LM Studio, ...):
# [providers.local]
# url = "http://localhost:8080/v1"
# auth = "none"
# model = "local-model"

# What chook knows about a model: its tier (light, standard, frontier),
# the effort levels it takes and its price in dollars per million tokens.
# Well-known models are built in; a section here adds a model or corrects
# one, matched against the model name exactly or with * as a wildcard.
# [models."my-frontier"]
# tier = "frontier"
# effort = ["low", "medium", "high", "xhigh"]
# price = { input = 5.0, output = 25.0 }
#
# The models to choose first when a provider has no default model, by
# name or with * as a wildcard (else chook chooses, see providers.md):
# [models]
# prefer = ["gemini", "claude-sonnet*"]
"#;

/// Changes the config file at `path` with `edit`, keeping its comments
/// and layout. A missing file starts out as the commented [`TEMPLATE`].
/// The result must still be a valid config, or nothing is written.
pub fn edit_config_at(
  path: &Path,
  edit: impl FnOnce(&mut toml_edit::DocumentMut) -> Result<()>,
) -> Result<()> {
  let text = match std::fs::read_to_string(path) {
    Ok(text) => text,
    Err(e) if e.kind() == std::io::ErrorKind::NotFound => TEMPLATE.to_string(),
    Err(e) => {
      return Err(e).with_context(|| format!("cannot read {}", path.display()));
    }
  };
  let mut doc: toml_edit::DocumentMut = text
    .parse()
    .map_err(|e| anyhow!("config file {}: {e}", path.display()))?;
  let new = if doc.as_table().is_empty() {
    // Only comments (the template, or nothing set yet): toml_edit would
    // put new settings above them, so they go below instead.
    let mut fresh = toml_edit::DocumentMut::new();
    edit(&mut fresh)?;
    match text.trim_end() {
      "" => fresh.to_string(),
      comments => format!("{comments}\n\n{fresh}"),
    }
  } else {
    edit(&mut doc)?;
    doc.to_string()
  };
  parse_file_config(&new).map_err(|e| {
    anyhow!("the changed config file would be invalid ({e:#}); not written")
  })?;
  // Nothing changed: the file stays as it is, not even written again.
  if new == text && path.is_file() {
    return Ok(());
  }
  if let Some(dir) = path.parent() {
    std::fs::create_dir_all(dir)
      .with_context(|| format!("cannot create {}", dir.display()))?;
  }
  // Written next to the file and renamed over it, keeping its permissions,
  // so an interrupted write never leaves half a config behind.
  crate::scratch::AtomicWrite::new(path)
    .keep_permissions()
    .before_rename(&seal_on_windows)
    .write(new.as_bytes())
    .with_context(|| format!("cannot write {}", path.display()))
}

/// Sets `default = "<name>"` at the top level.
pub fn set_default(doc: &mut toml_edit::DocumentMut, name: &str) {
  let first_setting = !doc.as_table().iter().any(|(_, item)| item.is_value());
  put_value(doc.as_table_mut(), "default", name.into());
  if first_setting {
    keep_file_comment_on_top(doc, "default");
  }
}

/// A new first top-level setting is written above the first section, and
/// so above the comments in front of it. Comments separated from the
/// section by a blank line (a heading for the whole file) move above the
/// setting instead, so they stay at the top.
pub(crate) fn keep_file_comment_on_top(
  doc: &mut toml_edit::DocumentMut,
  key: &str,
) {
  fn first_table(
    table: &mut toml_edit::Table,
  ) -> Option<&mut toml_edit::Table> {
    let mut best: Option<&mut toml_edit::Table> = None;
    for (_, item) in table.iter_mut() {
      let Some(t) = item.as_table_mut() else {
        continue;
      };
      let candidate = if t.is_implicit() {
        first_table(t)
      } else {
        Some(t)
      };
      if let Some(c) = candidate {
        let earlier = match &best {
          Some(b) => {
            c.position().unwrap_or(isize::MAX)
              < b.position().unwrap_or(isize::MAX)
          }
          None => true,
        };
        if earlier {
          best = Some(c);
        }
      }
    }
    best
  }
  let root = doc.as_table_mut();
  let Some(table) = first_table(root) else {
    return;
  };
  let prefix = table
    .decor()
    .prefix()
    .and_then(|p| p.as_str())
    .unwrap_or("")
    .to_string();
  let Some(split) = prefix.rfind("\n\n") else {
    return;
  };
  let (head, tail) = prefix.split_at(split + 2);
  let head = head.to_string();
  table.decor_mut().set_prefix(format!("\n{tail}"));
  if let Some(mut k) = root.key_mut(key) {
    k.leaf_decor_mut().set_prefix(head);
  }
}

/// Sets string fields of `[providers.<name>]`, creating the section if
/// needed. `providers` itself stays implicit, so a new section is written
/// as `[providers.<name>]`.
pub fn set_provider_fields(
  doc: &mut toml_edit::DocumentMut,
  name: &str,
  fields: &[(&str, &str)],
) -> Result<()> {
  let root = doc.as_table_mut();
  if !root.contains_key("providers") {
    let mut providers = toml_edit::Table::new();
    providers.set_implicit(true);
    root.insert("providers", toml_edit::Item::Table(providers));
  }
  let providers = root["providers"]
    .as_table_like_mut()
    .context("`providers` in the config file is not a table")?;
  if providers.get(name).is_none() {
    providers.insert(name, toml_edit::Item::Table(toml_edit::Table::new()));
  }
  let section = providers
    .get_mut(name)
    .and_then(|s| s.as_table_like_mut())
    .with_context(|| format!("[providers.{name}] is not a table"))?;
  for (key, value) in fields {
    put_value(section, key, (*value).into());
  }
  Ok(())
}

/// Puts `value` at `key` of `table`, changing nothing else: a value that
/// is there already keeps its key as written and the comments around it,
/// and an equal one stays as it is (its quotes too).
pub(crate) fn put_value(
  table: &mut dyn toml_edit::TableLike,
  key: &str,
  value: toml_edit::Value,
) {
  match table.get_mut(key) {
    Some(toml_edit::Item::Value(old)) => {
      let same = match (old.as_str(), value.as_str()) {
        (Some(a), Some(b)) => a == b,
        _ => {
          let mut bare = old.clone();
          bare.decor_mut().clear();
          bare.to_string() == value.to_string()
        }
      };
      if same {
        return;
      }
      let decor = old.decor().clone();
      let mut value = value;
      *value.decor_mut() = decor;
      *old = value;
    }
    _ => {
      table.insert(key, toml_edit::Item::Value(value));
    }
  }
}

/// Adds `rule` to its list in `[permissions]` (creating both if needed).
/// False when the list has it already.
pub fn add_rule_to_doc(
  doc: &mut toml_edit::DocumentMut,
  rule: &crate::permissions::Rule,
) -> Result<bool> {
  let root = doc.as_table_mut();
  if !root.contains_key("permissions") {
    root.insert(
      "permissions",
      toml_edit::Item::Table(toml_edit::Table::new()),
    );
  }
  let table = root["permissions"]
    .as_table_like_mut()
    .context("`permissions` in the config file is not a table")?;
  let key = rule.policy.name();
  if table.get(key).is_none() {
    table.insert(key, toml_edit::value(toml_edit::Array::new()));
  }
  let list = table
    .get_mut(key)
    .and_then(|i| i.as_array_mut())
    .with_context(|| format!("`permissions.{key}` is not a list"))?;
  let text = rule.text();
  if list.iter().any(|v| v.as_str() == Some(text.as_str())) {
    return Ok(false);
  }
  list.push(text);
  Ok(true)
}

/// Adds `glob` to `[run] network_commands` in `doc`, starting the list
/// from the defaults when the file has none (an unset list means the
/// defaults). False when it was there already.
pub fn add_network_command_to_doc(
  doc: &mut toml_edit::DocumentMut,
  glob: &str,
) -> Result<bool> {
  crate::run::network_glob(glob).map_err(|e| anyhow!("{e}"))?;
  let glob = crate::run::cmdline::normalize_glob(glob);
  let root = doc.as_table_mut();
  if !root.contains_key("run") {
    root.insert("run", toml_edit::Item::Table(toml_edit::Table::new()));
  }
  let table = root["run"]
    .as_table_like_mut()
    .context("`run` in the config file is not a table")?;
  if table.get("network_commands").is_none() {
    let mut list = toml_edit::Array::new();
    for d in crate::run::DEFAULT_NETWORK_COMMANDS {
      list.push(*d);
    }
    table.insert("network_commands", toml_edit::value(list));
  }
  let list = table
    .get_mut("network_commands")
    .and_then(|i| i.as_array_mut())
    .context("`run.network_commands` is not a list")?;
  if list.iter().any(|v| v.as_str() == Some(glob.as_str())) {
    return Ok(false);
  }
  list.push(glob);
  Ok(true)
}

/// Adds `glob` to `[run] network_commands` of the config file at `path`,
/// keeping its comments. False when it was there already.
pub fn add_network_command_at(path: &Path, glob: &str) -> Result<bool> {
  let mut added = false;
  edit_config_at(path, |doc| {
    added = add_network_command_to_doc(doc, glob)?;
    Ok(())
  })?;
  Ok(added)
}

/// Appends `rule` to the config file at `path`, keeping its comments.
/// False when it was there already.
pub fn add_rule_at(
  path: &Path,
  rule: &crate::permissions::Rule,
) -> Result<bool> {
  let mut added = false;
  edit_config_at(path, |doc| {
    added = add_rule_to_doc(doc, rule)?;
    Ok(())
  })?;
  Ok(added)
}

/// Writes the commented template config. Refuses to overwrite.
pub fn init_config() -> Result<PathBuf> {
  let path = config_path().context("no config directory on this system")?;
  // An empty file may be the placeholder the Windows sandbox keeps there.
  let empty = std::fs::metadata(&path).is_ok_and(|m| m.len() == 0);
  if path.exists() && !empty {
    bail!("{} already exists; edit it instead", path.display());
  }
  if let Some(dir) = path.parent() {
    std::fs::create_dir_all(dir)
      .with_context(|| format!("cannot create {}", dir.display()))?;
  }
  std::fs::write(&path, TEMPLATE)
    .and_then(|_| seal_on_windows(&path))
    .with_context(|| format!("cannot write {}", path.display()))?;
  Ok(path)
}

/// Windows: keeps a sandboxed session's access to the data folder, where
/// the config file lies, from reaching a newly written config file (see
/// `appcontainer::seal`). Elsewhere nothing.
pub(crate) fn seal_on_windows(path: &Path) -> std::io::Result<()> {
  #[cfg(windows)]
  crate::appcontainer::seal(path).map_err(std::io::Error::other)?;
  let _ = path;
  Ok(())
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
      // Only lines that are TOML: `[section]` or `name = value`.
      .filter(|l| {
        l.starts_with('[')
          || l.split_once(" = ").is_some_and(|(k, _)| {
            !k.is_empty()
              && k.chars().all(|c| c.is_ascii_lowercase() || c == '_')
          })
      })
      .collect::<Vec<_>>()
      .join("\n");
    let cfg = parse_file_config(&text).unwrap();
    assert_eq!(cfg.default.as_deref(), Some("openai"));
    assert_eq!(cfg.theme.as_deref(), Some("ocean"));
    assert_eq!(cfg.max_agents, Some(3));
    assert_eq!(cfg.subagent_model.as_deref(), Some("mistral-small"));
    assert_eq!(cfg.helpers.as_ref().unwrap().orchestrate, Some(true));
    assert_eq!(cfg.helpers.as_ref().unwrap().stop_with_main, Some(true));
    let agent = cfg.agent.as_ref().unwrap();
    assert_eq!(agent.max_rounds, Some(200));
    assert_eq!(agent.enabled, Some(true));
    assert_eq!(cfg.hooks.len(), 1);
    assert_eq!(
      cfg.custom_commands.as_ref().unwrap().claude_user,
      Some(false)
    );
    let sub = cfg.subagents();
    assert_eq!(sub.timeout, std::time::Duration::from_secs(15 * 60));
    assert_eq!(sub.workspaces_dir, Some(expand_tilde("~/chook-workspaces")));
    assert_eq!(
      cfg.providers["vertex"].auth,
      Some(Auth::Header("x-goog-api-key".into()))
    );
    assert_eq!(cfg.providers["local"].auth, Some(Auth::None));
    assert_eq!(
      cfg.providers["openai"].key_cmd.as_deref(),
      Some("pass show openai")
    );
  }

  #[test]
  fn subagent_settings_have_defaults_and_limits() {
    let sub = FileConfig::default().subagents();
    assert_eq!(sub.max_agents, DEFAULT_MAX_AGENTS);
    assert_eq!(sub.model, None);
    assert_eq!(sub.timeout.as_secs(), DEFAULT_SUBAGENT_TIMEOUT_MIN * 60);
    for bad in ["max_agents = 0", "max_agents = 99", "subagent_timeout = 0"] {
      let e = format!("{:#}", parse_file_config(bad).unwrap_err());
      assert!(e.contains("must be between"), "{bad}: {e}");
    }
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
    assert_eq!(def.protocol, Protocol::OpenAi);
    assert_eq!(def.auth, Auth::Bearer);
  }

  #[test]
  fn anthropic_protocol_defaults_to_the_x_api_key_header() {
    let file = parse_file_config(
      "[providers.c]\nurl = \"https://c.example\"\nprotocol = \
       \"anthropic\"\n[providers.d]\nurl = \"https://d.example\"\n\
       protocol = \"anthropic\"\nauth = \"bearer\"\n\
       headers = { \"anthropic-beta\" = \"oauth-2025-04-20\" }\n",
    )
    .unwrap();
    let defs = all_providers(&file);
    let get = |n: &str| defs.iter().find(|d| d.name == n).unwrap();
    assert_eq!(get("c").protocol, Protocol::Anthropic);
    assert_eq!(get("c").auth, Auth::Header("x-api-key".into()));
    assert_eq!(get("d").auth, Auth::Bearer);
    assert_eq!(
      get("d").headers.get("anthropic-beta").map(String::as_str),
      Some("oauth-2025-04-20")
    );
    // The preset speaks the native protocol; a section can switch it back
    // to Anthropic's OpenAI-compatible endpoint.
    assert_eq!(get("anthropic").protocol, Protocol::Anthropic);
    assert_eq!(get("anthropic").url, "https://api.anthropic.com");
    let file = parse_file_config(
      "[providers.anthropic]\nprotocol = \"openai\"\n\
       url = \"https://api.anthropic.com/v1\"\nauth = \"bearer\"\n",
    )
    .unwrap();
    let defs = all_providers(&file);
    let compat = defs.iter().find(|d| d.name == "anthropic").unwrap();
    assert_eq!(compat.protocol, Protocol::OpenAi);
    assert_eq!(compat.auth, Auth::Bearer);
    assert!(parse_file_config("[providers.a]\nprotocol = \"claude\"").is_err());
  }

  #[test]
  fn headers_are_checked_without_echoing_values() {
    assert!(check_header("anthropic-beta", "oauth-2025-04-20").is_ok());
    let bad_name = check_header("bad name", "v").unwrap_err();
    assert!(bad_name.contains("`bad name`"), "{bad_name}");
    let bad_value = check_header("x-token", "secret-test\n").unwrap_err();
    assert!(!bad_value.contains("secret-test"), "{bad_value}");
    assert!(check_header("Content-Type", "text/plain").is_err());
    let err = parse_file_config(
      "[providers.a]\nurl = \"https://a.example\"\n\
       headers = { \"Host\" = \"x\" }\n",
    )
    .unwrap_err();
    assert!(format!("{err:#}").contains("set by chook"), "{err:#}");
  }

  #[test]
  fn refresh_cmd_only_when_the_key_comes_from_key_cmd() {
    let cmd = KeySource {
      key_cmd: Some("print-token".into()),
      ..KeySource::default()
    };
    assert_eq!(cmd.refresh_cmd().as_deref(), Some("print-token"));
    let key_wins = KeySource {
      key: Some("k".into()),
      ..cmd.clone()
    };
    assert_eq!(key_wins.refresh_cmd(), None);
    let missing_file = KeySource {
      key_file: Some("/nonexistent/chook-test-key".into()),
      ..cmd.clone()
    };
    assert_eq!(missing_file.refresh_cmd().as_deref(), Some("print-token"));
    assert_eq!(KeySource::default().refresh_cmd(), None);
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
    let home = crate::paths::home_dir().unwrap();
    assert_eq!(expand_tilde("~/a/b"), home.join("a/b"));
    assert_eq!(expand_tilde("/abs"), PathBuf::from("/abs"));
  }

  #[test]
  fn tilde_shows_the_home_folder_as_a_tilde() {
    let home = Path::new("/home/hen");
    let sep = std::path::MAIN_SEPARATOR;
    assert_eq!(
      tilde_in(&home.join("projects").join("calc"), Some(home)),
      format!("~{sep}projects{sep}calc")
    );
    assert_eq!(tilde_in(home, Some(home)), "~");
    assert_eq!(
      tilde_in(Path::new("/home/henry"), Some(home)),
      "/home/henry"
    );
    assert_eq!(tilde_in(Path::new("/srv/x"), Some(home)), "/srv/x");
    assert_eq!(
      tilde_in(Path::new("/srv/x"), Some(Path::new("/"))),
      "/srv/x"
    );
    assert_eq!(tilde_in(Path::new("/srv/x"), None), "/srv/x");
  }

  /// On GitHub's Windows runner `TEMP` is `C:\Users\RUNNER~1\...`: a
  /// home folder given in one form holds the paths given in the other,
  /// files that do not exist yet included.
  #[cfg(windows)]
  #[test]
  fn tilde_knows_the_home_folder_by_its_abbreviated_name_too() {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let tmp = tempfile::tempdir().unwrap();
    let made = tmp.path().join("a home with a long name");
    std::fs::create_dir_all(made.join("projects")).unwrap();
    let long = crate::paths::canonical(&made).unwrap();
    let wide: Vec<u16> =
      long.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut buf = vec![0u16; 1024];
    // SAFETY: NUL-terminated input; the buffer holds `buf.len()` units.
    let n = unsafe {
      windows_sys::Win32::Storage::FileSystem::GetShortPathNameW(
        wide.as_ptr(),
        buf.as_mut_ptr(),
        buf.len() as u32,
      )
    };
    assert!(n != 0 && (n as usize) < buf.len());
    let short =
      PathBuf::from(std::ffi::OsString::from_wide(&buf[..n as usize]));
    if short == long {
      eprintln!("no abbreviated names on this volume: nothing to check");
      return;
    }
    let file = Path::new("projects").join("CHOOK.md");
    assert_eq!(
      tilde_in(&short.join(&file), Some(&long)),
      r"~\projects\CHOOK.md"
    );
    assert_eq!(
      tilde_in(&long.join(&file), Some(&short)),
      r"~\projects\CHOOK.md"
    );
    assert_eq!(tilde_in(&short, Some(&long)), "~");
    // Windows ignores case in names.
    let upper = PathBuf::from(long.to_string_lossy().to_uppercase());
    assert_eq!(tilde_in(&upper.join("x"), Some(&long)), r"~\x");
  }

  fn err(text: &str) -> String {
    format!("{:#}", parse_file_config(text).unwrap_err())
  }

  #[test]
  fn unknown_field_names_line_section_and_suggestion() {
    let e = err(
      "default = \"work\"\n\n[providers.work]\nurl = \"http://x/v1\"\n\
       modle = \"m\"\n",
    );
    assert_eq!(
      e,
      "line 5, in [providers.work]: unknown field `modle`; did you mean \
       `model`?"
    );
  }

  #[test]
  fn unknown_top_level_field_is_located() {
    let e = err("defualt = \"openai\"\n");
    assert!(e.starts_with("line 1: unknown field `defualt`"), "{e}");
    assert!(e.contains("did you mean `default`?"), "{e}");
  }

  #[test]
  fn unknown_auth_variant_gets_a_suggestion() {
    let e = err("[providers.openai]\nauth = \"bearr\"\n");
    assert!(e.contains("in [providers.openai]"), "{e}");
    assert!(e.contains("did you mean `bearer`?"), "{e}");
  }

  #[test]
  fn field_without_a_close_match_lists_the_valid_ones() {
    let e = err("[providers.openai]\ncolour = \"red\"\n");
    assert!(e.contains("unknown field `colour`, expected one of"), "{e}");
    assert!(e.contains("`key_cmd`"), "{e}");
  }

  #[test]
  fn syntax_error_is_located() {
    let e = err("[providers.openai]\nmodel = \n");
    assert!(e.starts_with("line 2, in [providers.openai]:"), "{e}");
  }

  #[test]
  fn misspelled_preset_section_gets_a_hint() {
    let e = err("[providers.opeani]\nkey_env = \"K\"\n");
    assert_eq!(
      e,
      "line 1, in [providers.opeani]: `opeani` is not a built-in provider \
       and has no url; did you mean [providers.openai]? (built-in \
       providers need no url)"
    );
  }

  #[test]
  fn custom_section_without_url_is_an_error() {
    let e = err("\n[providers.mybox]\nmodel = \"m\"\n");
    assert!(e.starts_with("line 2, in [providers.mybox]:"), "{e}");
    assert!(e.contains("add url ="), "{e}");
  }

  #[test]
  fn bad_url_and_auth_names_are_rejected() {
    let e = err("[providers.a]\nurl = \"localhost:8080/v1\"\n");
    assert!(e.contains("must start with http:// or https://"), "{e}");
    let e =
      err("[providers.a]\nurl = \"http://h\"\nauth = { header = \"a b\" }");
    assert!(e.contains("not a valid header name"), "{e}");
    let e = err("[providers.a]\nurl = \"http://h\"\nauth = { query = \"\" }");
    assert!(e.contains("query parameter name is empty"), "{e}");
  }

  #[test]
  fn unknown_default_gets_a_hint() {
    let e = err("default = \"mistrall\"\n");
    assert_eq!(
      e,
      "line 1: default names unknown provider `mistrall`; did you mean \
       `mistral`?"
    );
    let file = parse_file_config(
      "default = \"w\"\n[providers.w]\nurl = \"http://x/v1\"\n",
    );
    assert!(file.is_ok(), "a config-defined default is fine");
  }

  #[test]
  fn read_errors_name_the_file() {
    let dir =
      std::env::temp_dir().join(format!("chook-cfg-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("config.toml");
    std::fs::write(&path, "[providers.work]\nurl = \"http://x\"\nmodle = 1\n")
      .unwrap();
    let e = format!("{:#}", read_file_config(&path).unwrap_err());
    assert!(
      e.starts_with(&format!("config file {}, line 3", path.display())),
      "{e}"
    );
    std::fs::remove_dir_all(&dir).unwrap();
  }

  #[test]
  fn selection_reasons() {
    let file = parse_file_config("default = \"mistral\"\n").unwrap();
    let flag = Overrides {
      provider: Some("groq".into()),
      ..Default::default()
    };
    let s = choose_provider(&file, &flag).unwrap();
    assert_eq!((s.def.name.as_str(), s.reason), ("groq", Reason::Flag));
    if std::env::var_os(PROVIDER_ENV).is_none() {
      let s = choose_provider(&file, &Overrides::default()).unwrap();
      assert_eq!((s.def.name.as_str(), s.reason), ("mistral", Reason::Config));
    }
    let url = Overrides {
      url: Some("http://h/v1".into()),
      ..Default::default()
    };
    assert_eq!(choose_provider(&file, &url).unwrap().reason, Reason::Url);
  }

  #[test]
  fn unknown_provider_from_flag_suggests_a_name() {
    let o = Overrides {
      provider: Some("antropic".into()),
      ..Default::default()
    };
    let e = format!(
      "{:#}",
      select_provider(&FileConfig::default(), &o).unwrap_err()
    );
    assert_eq!(
      e,
      "unknown provider `antropic` (from -p/--provider); did you mean \
       `anthropic`?"
    );
  }

  #[test]
  fn key_status_follows_resolve_order_without_running_commands() {
    let marker =
      std::env::temp_dir().join(format!("chook-status-{}", std::process::id()));
    let cmd = KeySource {
      key_cmd: Some(format!("touch {}", marker.display())),
      ..Default::default()
    };
    let st = cmd.status();
    assert!(st.available);
    assert_eq!(st.note, Some("not run"));
    assert!(!marker.exists(), "status must not run key_cmd");

    let missing_file = KeySource {
      key_file: Some("/nonexistent/chook/key".into()),
      ..Default::default()
    };
    let st = missing_file.status();
    assert!(!st.available);
    assert_eq!(st.note, Some("file not found"));

    // A missing file falls back to key_cmd, just like resolve().
    let fallback = KeySource {
      key_cmd: Some("echo k".into()),
      ..missing_file.clone()
    };
    assert!(fallback.status().available);

    let in_config = KeySource {
      key: Some("k".into()),
      key_env: Some("CHOOK_TEST_SURELY_UNSET".into()),
      ..Default::default()
    };
    assert_eq!(in_config.status().source, "key in config file");

    let unset_env = KeySource {
      key_env: Some("CHOOK_TEST_SURELY_UNSET".into()),
      ..Default::default()
    };
    let st = unset_env.status();
    assert!(!st.available);
    assert_eq!(st.source, "$CHOOK_TEST_SURELY_UNSET");
    assert_eq!(st.note, Some("not set"));
  }

  /// A file store in a fresh temporary folder with a key for `work`.
  fn store_with_work_key() -> (tempfile::TempDir, StoredKey) {
    let dir = tempfile::tempdir().unwrap();
    let store = keystore::Store::files(&dir.path().join("keys"));
    store.save("work", "sk-stored").unwrap();
    let stored = StoredKey {
      account: "work".into(),
      store,
    };
    (dir, stored)
  }

  #[test]
  fn stored_key_comes_after_every_configured_source() {
    let (dir, stored) = store_with_work_key();
    let with = |src: KeySource| KeySource {
      stored: Some(stored.clone()),
      ..src
    };
    let resolve = |src: KeySource| with(src).resolve().unwrap();

    // Only the stored key.
    let only = with(KeySource::default());
    assert_eq!(only.resolve().unwrap().as_deref(), Some("sk-stored"));
    let st = only.status();
    assert!(st.available);
    assert_eq!(st.source, "stored (file)");

    // An unset variable (every preset has one) falls back to it.
    let unset = KeySource {
      key_env: Some("CHOOK_TEST_SURELY_UNSET".into()),
      ..Default::default()
    };
    assert_eq!(resolve(unset.clone()).as_deref(), Some("sk-stored"));
    assert_eq!(with(unset).status().source, "stored (file)");

    // A set variable wins. PATH is always set.
    let set = KeySource {
      key_env: Some("PATH".into()),
      ..Default::default()
    };
    let path = std::env::var("PATH").unwrap();
    assert_eq!(resolve(set).as_deref(), Some(path.trim()));

    // A key file wins; a missing one falls back to the stored key.
    let file = dir.path().join("k");
    std::fs::write(&file, "sk-file\n").unwrap();
    let in_file = KeySource {
      key_file: Some(file.display().to_string()),
      ..Default::default()
    };
    assert_eq!(resolve(in_file).as_deref(), Some("sk-file"));
    let missing = KeySource {
      key_file: Some("/nonexistent/chook/key".into()),
      ..Default::default()
    };
    assert_eq!(resolve(missing.clone()).as_deref(), Some("sk-stored"));
    assert_eq!(with(missing).status().source, "stored (file)");

    // The key in the config file wins.
    let in_config = KeySource {
      key: Some("sk-config".into()),
      ..Default::default()
    };
    assert_eq!(resolve(in_config).as_deref(), Some("sk-config"));

    if cfg!(unix) {
      let cmd = KeySource {
        key_cmd: Some("echo sk-cmd".into()),
        ..Default::default()
      };
      assert_eq!(resolve(cmd).as_deref(), Some("sk-cmd"));
    }
  }

  #[test]
  fn without_a_stored_key_errors_stay_as_before() {
    let (_dir, mut stored) = store_with_work_key();
    stored.account = "other".into();
    let unset = KeySource {
      key_env: Some("CHOOK_TEST_SURELY_UNSET".into()),
      stored: Some(stored.clone()),
      ..Default::default()
    };
    let e = unset.resolve().unwrap_err().to_string();
    assert_eq!(e, "environment variable CHOOK_TEST_SURELY_UNSET is not set");
    assert_eq!(unset.status().note, Some("not set"));
    let missing = KeySource {
      key_file: Some("/nonexistent/chook/key".into()),
      stored: Some(stored.clone()),
      ..Default::default()
    };
    assert!(missing.resolve().is_err());
    assert_eq!(missing.status().note, Some("file not found"));
    let none = KeySource {
      stored: Some(stored),
      ..Default::default()
    };
    assert_eq!(none.resolve().unwrap(), None);
    assert!(none.status().note.unwrap().contains("chook --login"));
  }

  #[test]
  fn every_provider_looks_for_a_stored_key_under_its_name() {
    let file = parse_file_config(
      "key_store = \"file\"\n[providers.work]\nurl = \"http://x/v1\"\n\
       key_file = \"/k\"\n",
    )
    .unwrap();
    assert_eq!(file.key_store, Some(keystore::Mode::File));
    for def in all_providers(&file) {
      let stored = def.key.stored.as_ref().expect("stored key source");
      assert_eq!(stored.account, def.name);
      assert_eq!(stored.store.mode, keystore::Mode::File);
    }
    let work = all_providers(&file)
      .into_iter()
      .find(|d| d.name == "work")
      .unwrap();
    assert_eq!(work.key.configured().stored, None);
    assert_eq!(work.key.configured().key_file.as_deref(), Some("/k"));
    let e = err("key_store = \"wallet\"\n");
    assert!(e.contains("unknown variant `wallet`"), "{e}");
  }

  const EXISTING: &str = "\
# My settings.
theme = \"ocean\"  # the blue one

# Work stuff below.
[providers.openai]
# from pass
key_cmd = \"pass show openai\"

[providers.local]
url = \"http://localhost:8080/v1\"
auth = \"none\"
";

  #[test]
  fn editing_keeps_comments_and_sections() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, EXISTING).unwrap();
    edit_config_at(&path, |doc| {
      set_provider_fields(
        doc,
        "work",
        &[("url", "https://llm.example.com/v1"), ("model", "m-1")],
      )?;
      set_provider_fields(doc, "openai", &[("model", "gpt-x")])?;
      set_default(doc, "work");
      Ok(())
    })
    .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    // Everything that was there is still there, in the same order.
    let mut rest = text.as_str();
    for line in EXISTING.lines().filter(|l| !l.is_empty()) {
      let at = rest.find(line).unwrap_or_else(|| {
        panic!("lost or moved {line:?}:\n{text}");
      });
      rest = &rest[at + line.len()..];
    }
    let cfg = parse_file_config(&text).unwrap();
    assert_eq!(cfg.default.as_deref(), Some("work"));
    assert_eq!(cfg.theme.as_deref(), Some("ocean"));
    assert_eq!(
      cfg.providers["work"].url.as_deref(),
      Some("https://llm.example.com/v1")
    );
    assert_eq!(cfg.providers["work"].model.as_deref(), Some("m-1"));
    assert_eq!(cfg.providers["openai"].model.as_deref(), Some("gpt-x"));
    assert_eq!(
      cfg.providers["openai"].key_cmd.as_deref(),
      Some("pass show openai")
    );
    assert!(text.contains("[providers.work]"), "{text}");
    assert!(!text.contains("[providers]\n"), "{text}");
    // Top-level keys stay above the first section.
    let default_at = text.find("default = \"work\"").unwrap();
    assert!(default_at < text.find("[providers.").unwrap(), "{text}");
  }

  #[test]
  fn editing_a_missing_file_starts_from_the_template() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sub").join("config.toml");
    edit_config_at(&path, |doc| {
      set_provider_fields(doc, "work", &[("url", "http://h/v1")])?;
      set_default(doc, "work");
      Ok(())
    })
    .unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(text.starts_with("# chook configuration."), "{text}");
    let tail = text
      .split("# prefer = [\"gemini\", \"claude-sonnet*\"]")
      .nth(1)
      .unwrap();
    assert_eq!(
      tail,
      "\n\ndefault = \"work\"\n\n[providers.work]\nurl = \"http://h/v1\"\n"
    );
    assert!(text.contains("# key_store = \"auto\""), "{text}");
    let cfg = parse_file_config(&text).unwrap();
    assert_eq!(cfg.default.as_deref(), Some("work"));
    assert_eq!(cfg.providers["work"].url.as_deref(), Some("http://h/v1"));
  }

  #[test]
  fn a_login_changes_only_the_values_it_sets() {
    let text = "default = 'work'   # mine\n\n[providers.work]\n\
       url = 'http://h/v1'   # the office\n\"model\" = \"m-1\"\n\
       key_cmd = \"~/bin/key work\"\n";
    let mut doc: toml_edit::DocumentMut = text.parse().unwrap();
    // The same values: nothing changes, quotes included.
    set_provider_fields(&mut doc, "work", &[("url", "http://h/v1")]).unwrap();
    set_default(&mut doc, "work");
    assert_eq!(doc.to_string(), text);
    // New ones replace the value only.
    set_provider_fields(&mut doc, "work", &[("model", "m-2")]).unwrap();
    set_default(&mut doc, "other");
    assert_eq!(
      doc.to_string(),
      text
        .replace("'work'   # mine", "\"other\"   # mine")
        .replace("\"m-1\"", "\"m-2\"")
    );
  }

  #[test]
  fn an_edit_that_changes_nothing_does_not_write() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, EXISTING).unwrap();
    let before = std::fs::metadata(&path).unwrap().modified().unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    edit_config_at(&path, |_| Ok(())).unwrap();
    let after = std::fs::metadata(&path).unwrap().modified().unwrap();
    assert_eq!(before, after);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), EXISTING);
  }

  #[test]
  fn a_new_first_setting_goes_below_the_file_heading() {
    let mut doc: toml_edit::DocumentMut =
      "# Heading.\n\n# About gw.\n[providers.gw]\nurl = \"http://h\"\n"
        .parse()
        .unwrap();
    set_default(&mut doc, "gw");
    assert_eq!(
      doc.to_string(),
      "# Heading.\n\ndefault = \"gw\"\n\n# About gw.\n[providers.gw]\n\
       url = \"http://h\"\n"
    );
    // A comment that belongs to the section stays with it.
    let mut doc: toml_edit::DocumentMut =
      "# About gw.\n[providers.gw]\nurl = \"http://h\"\n"
        .parse()
        .unwrap();
    set_default(&mut doc, "gw");
    assert_eq!(
      doc.to_string(),
      "default = \"gw\"\n# About gw.\n[providers.gw]\nurl = \"http://h\"\n"
    );
  }

  #[test]
  fn an_edit_that_breaks_the_config_is_not_written() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, EXISTING).unwrap();
    let e = edit_config_at(&path, |doc| {
      set_default(doc, "nonexistent");
      Ok(())
    })
    .unwrap_err();
    assert!(format!("{e:#}").contains("not written"), "{e:#}");
    assert_eq!(std::fs::read_to_string(&path).unwrap(), EXISTING);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
  }

  #[test]
  fn permission_rules_are_checked_with_their_line() {
    let e = err(
      "theme = \"ocean\"\n[permissions]\nallow = [\n  \"edit:src/**\",\n  \
       \"wirte:x\",\n]\n",
    );
    assert_eq!(
      e,
      "line 5, in [permissions]: allow entry `wirte:x`: `wirte` is not a \
       permission class; did you mean `write`? use one of read, write, \
       edit, delete, spawn, merge, helpers, run, exec, memory, mcp, web"
    );
    let e = err("[memory]\nbudget = 0\n");
    assert!(
      e.starts_with("line 2, in [memory]: budget must be between"),
      "{e}"
    );
    let e = err("[permissions]\ndeny = [\"edit:../up\"]\n");
    assert!(e.starts_with("line 2, in [permissions]: deny entry"), "{e}");
    assert!(e.contains("`..` is not allowed"), "{e}");
    let e = err("[permissions]\nmode = \"autoedit\"\n");
    assert!(e.contains("did you mean `auto-edit`?"), "{e}");
    let e = err("[sandbox]\nexec = [\"editor\", \"sh\"]\n");
    assert!(
      e.starts_with("line 2, in [sandbox]: exec names `sh`"),
      "{e}"
    );
    let e = err("[sandbox]\nnetwork = \"none\"\n");
    assert!(e.contains("unknown variant `none`"), "{e}");
    let ok = parse_file_config(
      "agent = false\n[permissions]\nmode = \"plan\"\nask = [\"write\"]\n\
       [sandbox]\nlandlock = false\nexec = []\nnetwork = \"any\"\n",
    )
    .unwrap();
    assert!(ok.agent_off());
    let p = ok.permissions.unwrap();
    assert_eq!(p.mode, Some(crate::permissions::Mode::Plan));
    assert_eq!(p.ask[0].get_ref(), "write");
    let s = ok.sandbox.unwrap();
    assert_eq!(s.network, Some(Network::Any));
    assert_eq!(s.exec, Some(Vec::new()));
  }

  #[test]
  fn permanent_rules_are_appended_keeping_comments() {
    use crate::permissions::{Policy, Source, parse_rule};
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.toml");
    std::fs::write(&path, EXISTING).unwrap();
    let rule = |text: &str, policy| {
      parse_rule(text, policy, Source::Session, Some(Path::new("/h"))).unwrap()
    };
    assert!(
      add_rule_at(&path, &rule("edit:src/main.rs", Policy::Allow)).unwrap()
    );
    assert!(
      !add_rule_at(&path, &rule("edit:src/main.rs", Policy::Allow)).unwrap()
    );
    assert!(add_rule_at(&path, &rule("spawn", Policy::Allow)).unwrap());
    assert!(add_rule_at(&path, &rule("read:secrets", Policy::Deny)).unwrap());
    let text = std::fs::read_to_string(&path).unwrap();
    let mut rest = text.as_str();
    for line in EXISTING.lines().filter(|l| !l.is_empty()) {
      let at = rest.find(line).unwrap_or_else(|| {
        panic!("lost or moved {line:?}:\n{text}");
      });
      rest = &rest[at + line.len()..];
    }
    let cfg = parse_file_config(&text).unwrap();
    let p = cfg.permissions.unwrap();
    let texts = |l: &[toml::Spanned<String>]| {
      l.iter().map(|e| e.get_ref().clone()).collect::<Vec<_>>()
    };
    assert_eq!(texts(&p.allow), ["edit:src/main.rs", "spawn"]);
    assert_eq!(texts(&p.deny), ["read:secrets"]);
    // A missing file starts from the template, rule at the end.
    let fresh = dir.path().join("new.toml");
    add_rule_at(&fresh, &rule("write", Policy::Ask)).unwrap();
    let text = std::fs::read_to_string(&fresh).unwrap();
    assert!(text.starts_with("# chook configuration."), "{text}");
    assert!(
      text.ends_with("[permissions]\nask = [\"write\"]\n"),
      "{text}"
    );
  }

  #[test]
  fn typo_matching() {
    let names = ["openai", "gemini", "groq", "xai"];
    assert_eq!(closest("opeani", names), Some("openai"));
    assert_eq!(closest("OpenAI", names), Some("openai"));
    assert_eq!(closest("gorq", names), None, "short names: 1 edit only");
    assert_eq!(closest("grok", names), Some("groq"));
    assert_eq!(closest("work", names), None);
    assert_eq!(edit_distance("kitten", "sitting"), 3);
  }

  #[test]
  fn permission_examples_in_the_docs_parse() {
    let doc = include_str!("../../../docs/permissions.md");
    let blocks: Vec<&str> = doc
      .split("```toml\n")
      .skip(1)
      .map(|b| b.split("```").next().unwrap())
      .collect();
    assert!(blocks.len() >= 2, "found {} toml blocks", blocks.len());
    for block in blocks {
      if let Err(e) = parse_file_config(block) {
        panic!("{e:#}\nin docs/permissions.md block:\n{block}");
      }
    }
  }

  #[test]
  fn documented_examples_parse() {
    let doc = include_str!("../../../docs/providers.md");
    let blocks: Vec<&str> = doc
      .split("```toml\n")
      .skip(1)
      .map(|b| b.split("```").next().unwrap())
      .collect();
    assert!(blocks.len() >= 7, "found {} toml blocks", blocks.len());
    for block in blocks {
      if let Err(e) = parse_file_config(block) {
        panic!("{e:#}\nin docs/providers.md block:\n{block}");
      }
    }
  }
}
