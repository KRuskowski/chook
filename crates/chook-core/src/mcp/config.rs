//! Where MCP servers come from: `[mcp.servers.NAME]` in the user's config
//! file, and the project's `.mcp.json` in Claude Code's format.
//!
//! ```toml
//! [mcp.servers.github]
//! command = "npx"
//! args = ["-y", "@modelcontextprotocol/server-github"]
//! env = { GITHUB_TOOLSETS = "repos,issues" }
//!
//! [mcp.servers.docs]
//! url = "https://example.com/mcp"
//! bearer_env = "DOCS_TOKEN"
//! ```
//!
//! ```json
//! {"mcpServers": {"db": {"command": "uvx", "args": ["mcp-server-sqlite"]},
//!                 "api": {"type": "http", "url": "https://x/mcp"}}}
//! ```
//!
//! A project's servers run programs (or send the project's data to a
//! service), so they start only after the user approved them for this
//! project (see [`super::state`]); the approval names the exact
//! definition by its [`ServerDef::fingerprint`], so a changed `.mcp.json`
//! asks again. `${VAR}` and `${VAR:-default}` are expanded when the server
//! starts, never earlier, and the approval shows the variables a project
//! server would get.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The project file in Claude Code's format.
pub const MCP_JSON: &str = ".mcp.json";
/// Seconds a call may take, unless the server's `timeout` says otherwise.
pub const DEFAULT_TIMEOUT: u64 = 120;
/// Seconds the first question waits for servers that are still starting.
pub const DEFAULT_STARTUP_TIMEOUT: u64 = 30;
/// Bytes of text a call's result may give the model.
pub const DEFAULT_MAX_OUTPUT: usize = 100 * 1024;
/// The largest `max_output` accepted.
pub const MAX_MAX_OUTPUT: usize = 4 * 1024 * 1024;
/// Most servers, from both places together.
pub const MAX_SERVERS: usize = 32;
/// Longest server name.
const NAME_MAX: usize = 64;

/// `[mcp]` in the user's config file.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct McpConfig {
  /// MCP servers at all (default true); false starts none, also none of
  /// a project's.
  pub enabled: Option<bool>,
  /// Seconds the first question waits for servers still starting.
  pub startup_timeout: Option<u64>,
  /// Seconds a call may take (default [`DEFAULT_TIMEOUT`]).
  pub timeout: Option<u64>,
  /// Bytes of text one result may give the model.
  pub max_output: Option<usize>,
  /// Read the project's `.mcp.json` (default true; its servers still need
  /// the user's approval).
  pub project_servers: Option<bool>,
  #[serde(default)]
  pub servers: BTreeMap<String, ServerConfig>,
}

/// What a stdio server may do with the project folder.
#[derive(
  Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum ProjectAccess {
  /// Nothing (the default).
  #[default]
  None,
  /// Read it.
  Read,
  /// Read and change it.
  Write,
}

impl ProjectAccess {
  pub fn name(self) -> &'static str {
    match self {
      ProjectAccess::None => "none",
      ProjectAccess::Read => "read",
      ProjectAccess::Write => "write",
    }
  }
}

/// `[mcp.servers.NAME]`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ServerConfig {
  /// The program of a stdio server.
  pub command: Option<String>,
  #[serde(default)]
  pub args: Vec<String>,
  /// Environment variables for the program (values may name others as
  /// `${VAR}`).
  #[serde(default)]
  pub env: BTreeMap<String, String>,
  /// The program's working folder (default: the project folder, which it
  /// can read only with `project = "read"` or `"write"`).
  pub cwd: Option<String>,
  /// The address of a Streamable HTTP server.
  pub url: Option<String>,
  /// HTTP headers sent with every request (values may be secret and may
  /// name environment variables as `${VAR}`).
  #[serde(default)]
  pub headers: BTreeMap<String, String>,
  /// The environment variable holding a token for `Authorization:
  /// Bearer`.
  pub bearer_env: Option<String>,
  /// A command printing that token (run when the server starts and again
  /// when it answers 401).
  pub key_cmd: Option<String>,
  /// What a stdio server may do with the project folder.
  pub project: Option<ProjectAccess>,
  /// More folders the stdio server may read.
  #[serde(default)]
  pub read: Vec<String>,
  /// More folders it may read and change.
  #[serde(default)]
  pub write: Vec<String>,
  /// Confine the stdio server (Landlock on Linux; default true).
  pub sandbox: Option<bool>,
  /// Seconds a call may take.
  pub timeout: Option<u64>,
  /// Start the server (default true).
  pub enabled: Option<bool>,
  /// Believe the server's `readOnlyHint` (default true here, false for a
  /// project's servers).
  pub trust_annotations: Option<bool>,
}

/// Where a server is defined.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Origin {
  /// The user's config file.
  User,
  /// The project's `.mcp.json`.
  Project,
}

/// How chook reaches a server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Transport {
  /// A program chook starts, speaking on its stdin and stdout.
  Stdio {
    command: String,
    args: Vec<String>,
    env: BTreeMap<String, String>,
    cwd: Option<String>,
  },
  /// A Streamable HTTP endpoint.
  Http {
    url: String,
    headers: BTreeMap<String, String>,
    bearer_env: Option<String>,
    key_cmd: Option<String>,
  },
}

/// One server, checked, with everything filled in.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerDef {
  /// The name as configured (`github`).
  pub name: String,
  /// The name as part of tool names (`mcp__<key>__<tool>`): only ASCII
  /// letters, digits, `_` and `-`.
  pub key: String,
  pub origin: Origin,
  pub transport: Transport,
  pub project: ProjectAccess,
  /// Extra folders, as written (`~/` is expanded when the server starts).
  pub read: Vec<String>,
  pub write: Vec<String>,
  pub sandbox: bool,
  pub timeout_secs: u64,
  /// The config does not switch it off.
  pub enabled: bool,
  pub trust_annotations: bool,
  /// The definition's hash: what an approval is for.
  pub fingerprint: String,
}

impl ServerDef {
  pub fn timeout(&self) -> Duration {
    Duration::from_secs(self.timeout_secs)
  }

  pub fn is_http(&self) -> bool {
    matches!(self.transport, Transport::Http { .. })
  }

  /// The definition for people: the command line or the address.
  pub fn describe(&self) -> String {
    match &self.transport {
      Transport::Stdio { command, args, .. } => {
        let mut words = vec![quote(command)];
        words.extend(args.iter().map(|a| quote(a)));
        words.join(" ")
      }
      Transport::Http { url, .. } => url.clone(),
    }
  }

  /// What an approval shows: the command (or address), the folder it
  /// runs in, the environment variables it is given (names only for
  /// literal values, which may be secrets) and those of the user's own it
  /// would get through `${VAR}`.
  pub fn approval_text(&self) -> String {
    let mut lines = Vec::new();
    match &self.transport {
      Transport::Stdio { env, cwd, .. } => {
        lines.push(format!("runs: {}", self.describe()));
        if let Some(cwd) = cwd {
          lines.push(format!("in: {cwd}"));
        }
        if !env.is_empty() {
          let names: Vec<String> = env
            .iter()
            .map(|(k, v)| {
              let vars = referenced(v);
              if vars.is_empty() {
                k.clone()
              } else {
                format!("{k} (from ${})", vars.join(", $"))
              }
            })
            .collect();
          lines.push(format!("environment: {}", names.join(", ")));
        }
        lines.push(format!(
          "project folder: {}",
          match self.project {
            ProjectAccess::None if self.sandbox => "no access",
            ProjectAccess::None => "not confined",
            ProjectAccess::Read => "read",
            ProjectAccess::Write => "read and change",
          }
        ));
      }
      Transport::Http { url, headers, .. } => {
        lines.push(format!("connects to: {url}"));
        if !headers.is_empty() {
          let names: Vec<&str> = headers.keys().map(String::as_str).collect();
          lines.push(format!("headers: {}", names.join(", ")));
        }
      }
    }
    let vars = self.variables();
    if !vars.is_empty() {
      lines.push(format!(
        "gets these of your environment variables: {}",
        vars.join(", ")
      ));
    }
    lines.join("\n")
  }

  /// The environment variables the definition names as `${VAR}`.
  pub fn variables(&self) -> Vec<String> {
    let mut all = Vec::new();
    let texts: Vec<&String> = match &self.transport {
      Transport::Stdio {
        command,
        args,
        env,
        cwd,
      } => std::iter::once(command)
        .chain(args)
        .chain(env.values())
        .chain(cwd)
        .collect(),
      Transport::Http { url, headers, .. } => {
        std::iter::once(url).chain(headers.values()).collect()
      }
    };
    for t in texts {
      for v in referenced(t) {
        if !all.contains(&v) {
          all.push(v);
        }
      }
    }
    if let Transport::Http {
      bearer_env: Some(v),
      ..
    } = &self.transport
      && !all.contains(v)
    {
      all.push(v.clone());
    }
    all
  }
}

/// The servers of a session and what was wrong with the others.
#[derive(Debug, Clone, Default)]
pub struct Defs {
  pub servers: Vec<ServerDef>,
  /// One line each: a server left out, and why.
  pub problems: Vec<String>,
  /// The project's `.mcp.json`, when there is one.
  pub mcp_json: Option<PathBuf>,
  pub startup_timeout: Duration,
  pub max_output: usize,
}

/// A shell-like quoting of one word, for showing a command line.
fn quote(word: &str) -> String {
  let plain = !word.is_empty()
    && word.chars().all(|c| {
      c.is_ascii_alphanumeric()
        || "-_./:=@%+,~$".contains(c)
        || c == '{'
        || c == '}'
    });
  if plain {
    word.to_string()
  } else {
    format!("'{}'", word.replace('\'', "'\\''"))
  }
}

/// The variable names `${VAR}` and `${VAR:-default}` in `text`.
pub fn referenced(text: &str) -> Vec<String> {
  let mut out = Vec::new();
  let mut rest = text;
  while let Some(start) = rest.find("${") {
    let after = &rest[start + 2..];
    let Some(end) = after.find('}') else { break };
    let inner = &after[..end];
    let name = inner.split(":-").next().unwrap_or("");
    if is_var_name(name) && !out.iter().any(|n| n == name) {
      out.push(name.to_string());
    }
    rest = &after[end + 1..];
  }
  out
}

fn is_var_name(name: &str) -> bool {
  !name.is_empty()
    && !name.starts_with(|c: char| c.is_ascii_digit())
    && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `text` with `${VAR}` and `${VAR:-default}` replaced by `lookup`'s
/// values (an unset variable without a default becomes empty, and is
/// named in the second value).
pub fn expand(
  text: &str,
  lookup: &dyn Fn(&str) -> Option<String>,
) -> (String, Vec<String>) {
  let mut out = String::with_capacity(text.len());
  let mut missing = Vec::new();
  let mut rest = text;
  while let Some(start) = rest.find("${") {
    out.push_str(&rest[..start]);
    let after = &rest[start + 2..];
    let Some(end) = after.find('}') else {
      out.push_str(&rest[start..]);
      return (out, missing);
    };
    let inner = &after[..end];
    let (name, default) = match inner.split_once(":-") {
      Some((n, d)) => (n, Some(d)),
      None => (inner, None),
    };
    if is_var_name(name) {
      match lookup(name).filter(|v| !v.is_empty()) {
        Some(v) => out.push_str(&v),
        None => match default {
          Some(d) => out.push_str(d),
          None => missing.push(name.to_string()),
        },
      }
    } else {
      out.push_str(&rest[start..start + 2 + end + 1]);
    }
    rest = &after[end + 1..];
  }
  out.push_str(rest);
  (out, missing)
}

/// The name as it goes into tool names: other characters become `_`.
pub fn key_of(name: &str) -> String {
  let key: String = name
    .chars()
    .map(|c| {
      if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
        c
      } else {
        '_'
      }
    })
    .collect();
  // `__` separates the parts of a tool name.
  let mut out = String::with_capacity(key.len());
  for c in key.chars() {
    if !(c == '_' && out.ends_with('_')) {
      out.push(c);
    }
  }
  out.trim_matches('_').to_string()
}

fn check_name(name: &str) -> Result<()> {
  if name.trim().is_empty() {
    bail!("a server needs a name");
  }
  if name.chars().count() > NAME_MAX {
    bail!("the name is longer than {NAME_MAX} characters");
  }
  if name.chars().any(char::is_control) {
    bail!("the name contains a control character");
  }
  if key_of(name).is_empty() {
    bail!("the name needs at least one letter or digit");
  }
  Ok(())
}

fn check_url(url: &str) -> Result<()> {
  let parsed = reqwest::Url::parse(url).map_err(|e| anyhow!("url: {e}"))?;
  if !matches!(parsed.scheme(), "http" | "https") {
    bail!("url must start with http:// or https:// (got `{url}`)");
  }
  Ok(())
}

fn fingerprint(origin: Origin, transport: &Transport, extra: &str) -> String {
  let text =
    serde_json::to_string(&(origin, transport, extra)).unwrap_or_default();
  let digest = Sha256::digest(text.as_bytes());
  digest.iter().map(|b| format!("{b:02x}")).collect()
}

/// Checks `[mcp]` of a config file (for the line-numbered errors of
/// [`crate::config::parse_file_config`]).
pub fn validate(cfg: &McpConfig) -> Result<()> {
  if let Some(t) = cfg.timeout
    && !(1..=3600).contains(&t)
  {
    bail!("in [mcp]: timeout must be between 1 and 3600 seconds (got {t})");
  }
  if let Some(t) = cfg.startup_timeout
    && t > 600
  {
    bail!("in [mcp]: startup_timeout must be at most 600 seconds (got {t})");
  }
  if let Some(m) = cfg.max_output
    && !(1024..=MAX_MAX_OUTPUT).contains(&m)
  {
    bail!(
      "in [mcp]: max_output must be between 1024 and {MAX_MAX_OUTPUT} bytes \
       (got {m})"
    );
  }
  if cfg.servers.len() > MAX_SERVERS {
    bail!("in [mcp]: at most {MAX_SERVERS} servers");
  }
  for (name, s) in &cfg.servers {
    user_def(name, s, cfg.timeout.unwrap_or(DEFAULT_TIMEOUT))
      .map_err(|e| anyhow!("in [mcp.servers.{name}]: {e:#}"))?;
  }
  Ok(())
}

/// A server of the user's config file.
fn user_def(
  name: &str,
  s: &ServerConfig,
  default_timeout: u64,
) -> Result<ServerDef> {
  check_name(name)?;
  let transport = match (&s.command, &s.url) {
    (Some(_), Some(_)) => {
      bail!("give either command (a program) or url (a server), not both")
    }
    (None, None) => bail!(
      "give command = \"...\" for a program or url = \"https://...\" for a \
       server"
    ),
    (Some(command), None) => {
      if command.trim().is_empty() {
        bail!("command is empty");
      }
      for (what, set) in [
        ("headers", !s.headers.is_empty()),
        ("bearer_env", s.bearer_env.is_some()),
        ("key_cmd", s.key_cmd.is_some()),
      ] {
        if set {
          bail!("{what} is for servers with a url");
        }
      }
      check_env(&s.env)?;
      Transport::Stdio {
        command: command.clone(),
        args: s.args.clone(),
        env: s.env.clone(),
        cwd: s.cwd.clone(),
      }
    }
    (None, Some(url)) => {
      check_url(url)?;
      for (what, set) in [
        ("args", !s.args.is_empty()),
        ("env", !s.env.is_empty()),
        ("cwd", s.cwd.is_some()),
        ("project", s.project.is_some()),
        ("read", !s.read.is_empty()),
        ("write", !s.write.is_empty()),
        ("sandbox", s.sandbox.is_some()),
      ] {
        if set {
          bail!("{what} is for servers with a command");
        }
      }
      check_headers(&s.headers)?;
      if let Some(v) = &s.bearer_env
        && !is_var_name(v)
      {
        bail!("bearer_env must name an environment variable (got `{v}`)");
      }
      Transport::Http {
        url: url.clone(),
        headers: s.headers.clone(),
        bearer_env: s.bearer_env.clone(),
        key_cmd: s.key_cmd.clone(),
      }
    }
  };
  for path in s.read.iter().chain(&s.write) {
    let p = Path::new(path);
    if !(p.is_absolute() || path.starts_with("~/")) {
      bail!("read and write take absolute paths or ~/... (got `{path}`)");
    }
  }
  let timeout = s.timeout.unwrap_or(default_timeout);
  if !(1..=3600).contains(&timeout) {
    bail!("timeout must be between 1 and 3600 seconds (got {timeout})");
  }
  let extra =
    serde_json::to_string(&(&s.project, &s.read, &s.write, s.sandbox))
      .unwrap_or_default();
  Ok(ServerDef {
    name: name.to_string(),
    key: key_of(name),
    origin: Origin::User,
    fingerprint: fingerprint(Origin::User, &transport, &extra),
    transport,
    project: s.project.unwrap_or_default(),
    read: s.read.clone(),
    write: s.write.clone(),
    sandbox: s.sandbox.unwrap_or(true),
    timeout_secs: timeout,
    enabled: s.enabled.unwrap_or(true),
    trust_annotations: s.trust_annotations.unwrap_or(true),
  })
}

fn check_env(env: &BTreeMap<String, String>) -> Result<()> {
  for (k, v) in env {
    if k.is_empty() || k.contains('=') || k.contains('\0') {
      bail!("env: `{k}` is not a valid variable name");
    }
    if v.contains('\0') {
      bail!("env: the value of `{k}` contains a NUL character");
    }
  }
  Ok(())
}

fn check_headers(headers: &BTreeMap<String, String>) -> Result<()> {
  for (name, value) in headers {
    // `${VAR}` is expanded later; check the text around it.
    let shown = expand(value, &|_| Some("x".into())).0;
    crate::config::check_header(name, &shown)
      .map_err(|e| anyhow!("headers: {e}"))?;
    let lower = name.to_ascii_lowercase();
    if lower.starts_with("mcp-") || lower == "accept" {
      bail!("headers: `{name}` is set by chook");
    }
  }
  Ok(())
}

/// `.mcp.json`'s entry for one server.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonServer {
  #[serde(rename = "type")]
  kind: Option<String>,
  command: Option<String>,
  #[serde(default)]
  args: Vec<String>,
  #[serde(default)]
  env: BTreeMap<String, String>,
  cwd: Option<String>,
  url: Option<String>,
  #[serde(default)]
  headers: BTreeMap<String, String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct JsonFile {
  #[serde(default)]
  mcp_servers: BTreeMap<String, serde_json::Value>,
}

/// The servers of a `.mcp.json` text, and one line for each entry that
/// cannot be used.
pub fn parse_mcp_json(
  text: &str,
  default_timeout: u64,
) -> Result<(Vec<ServerDef>, Vec<String>)> {
  let file: JsonFile =
    serde_json::from_str(text).map_err(|e| anyhow!("{e}"))?;
  let mut defs = Vec::new();
  let mut problems = Vec::new();
  for (name, value) in file.mcp_servers {
    match project_def(&name, value, default_timeout) {
      Ok(d) => defs.push(d),
      Err(e) => problems.push(format!("{name}: {e:#}")),
    }
  }
  Ok((defs, problems))
}

fn project_def(
  name: &str,
  value: serde_json::Value,
  default_timeout: u64,
) -> Result<ServerDef> {
  check_name(name)?;
  let s: JsonServer =
    serde_json::from_value(value).map_err(|e| anyhow!("{e}"))?;
  let kind =
    s.kind
      .as_deref()
      .unwrap_or(if s.url.is_some() { "http" } else { "stdio" });
  let transport = match kind {
    "stdio" => {
      let Some(command) = s.command.filter(|c| !c.trim().is_empty()) else {
        bail!("a stdio server needs a command");
      };
      check_env(&s.env)?;
      Transport::Stdio {
        command,
        args: s.args,
        env: s.env,
        cwd: s.cwd,
      }
    }
    "http" | "streamable-http" | "streamableHttp" => {
      let Some(url) = s.url else {
        bail!("an http server needs a url");
      };
      check_url(&url)?;
      check_headers(&s.headers)?;
      Transport::Http {
        url,
        headers: s.headers,
        bearer_env: None,
        key_cmd: None,
      }
    }
    "sse" => bail!(
      "the old HTTP+SSE transport (type \"sse\") is not supported; chook \
       speaks Streamable HTTP (type \"http\")"
    ),
    other => bail!("unknown type `{other}` (stdio or http)"),
  };
  Ok(ServerDef {
    name: name.to_string(),
    key: key_of(name),
    origin: Origin::Project,
    fingerprint: fingerprint(Origin::Project, &transport, ""),
    transport,
    project: ProjectAccess::Read,
    read: Vec::new(),
    write: Vec::new(),
    sandbox: true,
    timeout_secs: default_timeout,
    enabled: true,
    trust_annotations: false,
  })
}

/// The servers of a session in `root`: the user's, then the project's
/// (`project_servers` false leaves those out), with names made unique
/// for the tool names.
pub fn load(user: Option<&McpConfig>, root: &Path, project_on: bool) -> Defs {
  let default = McpConfig::default();
  let cfg = user.unwrap_or(&default);
  let timeout = cfg.timeout.unwrap_or(DEFAULT_TIMEOUT);
  let mut defs = Defs {
    startup_timeout: Duration::from_secs(
      cfg.startup_timeout.unwrap_or(DEFAULT_STARTUP_TIMEOUT),
    ),
    max_output: cfg.max_output.unwrap_or(DEFAULT_MAX_OUTPUT),
    ..Defs::default()
  };
  if cfg.enabled == Some(false) {
    return defs;
  }
  for (name, s) in &cfg.servers {
    match user_def(name, s, timeout) {
      Ok(d) => defs.servers.push(d),
      Err(e) => defs.problems.push(format!("{name}: {e:#}")),
    }
  }
  let file = root.join(MCP_JSON);
  if project_on && cfg.project_servers != Some(false) && file.is_file() {
    let text = std::fs::read_to_string(&file);
    match text
      .map_err(anyhow::Error::from)
      .and_then(|t| parse_mcp_json(&t, timeout))
    {
      Ok((list, problems)) => {
        for p in problems {
          defs.problems.push(format!("{MCP_JSON}: {p}"));
        }
        for d in list {
          if defs.servers.iter().any(|u| u.name == d.name) {
            defs.problems.push(format!(
              "{MCP_JSON}: {}: your config defines a server of that name, \
               which is used instead",
              d.name
            ));
          } else {
            defs.servers.push(d);
          }
        }
      }
      Err(e) => defs.problems.push(format!("{}: {e:#}", file.display())),
    }
    defs.mcp_json = Some(file);
  }
  if defs.servers.len() > MAX_SERVERS {
    defs
      .problems
      .push(format!("only the first {MAX_SERVERS} servers are used"));
    defs.servers.truncate(MAX_SERVERS);
  }
  // Unique keys: `my.server` and `my_server` would both be `my_server`.
  let mut seen: Vec<String> = Vec::new();
  for d in &mut defs.servers {
    let mut key = d.key.clone();
    let mut n = 2;
    while seen.contains(&key) {
      key = format!("{}{n}", d.key);
      n += 1;
    }
    d.key = key.clone();
    seen.push(key);
  }
  defs
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn variables_expand_with_defaults_and_report_missing_ones() {
    let env = |n: &str| match n {
      "HOME" => Some("/h".to_string()),
      "EMPTY" => Some(String::new()),
      _ => None,
    };
    assert_eq!(expand("${HOME}/x", &env).0, "/h/x");
    assert_eq!(expand("a ${NOPE:-b} c", &env).0, "a b c");
    assert_eq!(expand("${EMPTY:-d}", &env).0, "d");
    let (text, missing) = expand("x${NOPE}y", &env);
    assert_eq!((text.as_str(), missing), ("xy", vec!["NOPE".to_string()]));
    // Not a variable: kept as written.
    assert_eq!(expand("${1x} $HOME ${", &env).0, "${1x} $HOME ${");
    assert_eq!(referenced("${A}${B:-x}${A}"), ["A", "B"]);
  }

  #[test]
  fn keys_keep_only_what_tool_names_allow() {
    assert_eq!(key_of("github"), "github");
    assert_eq!(key_of("my.server"), "my_server");
    assert_eq!(key_of("a__b"), "a_b");
    assert_eq!(key_of("_x_"), "x");
    assert_eq!(key_of("Öl"), "l");
  }

  #[test]
  fn user_servers_need_a_command_or_a_url() {
    let parse = |t: &str| {
      let cfg: McpConfig = toml::from_str(t).unwrap();
      validate(&cfg)
    };
    assert!(parse("[servers.a]\ncommand = \"x\"\n").is_ok());
    assert!(parse("[servers.a]\nurl = \"https://e.x/mcp\"\n").is_ok());
    let e = parse("[servers.a]\n").unwrap_err().to_string();
    assert!(e.contains("give command"), "{e}");
    let e = parse("[servers.a]\ncommand = \"x\"\nurl = \"https://e.x\"\n")
      .unwrap_err()
      .to_string();
    assert!(e.contains("not both"), "{e}");
    let e = parse("[servers.a]\nurl = \"ftp://e.x\"\n")
      .unwrap_err()
      .to_string();
    assert!(e.contains("http"), "{e}");
    let e = parse("[servers.a]\nurl = \"https://e.x\"\nproject = \"read\"\n")
      .unwrap_err()
      .to_string();
    assert!(e.contains("project is for servers with a command"), "{e}");
    let e = parse("[servers.a]\ncommand = \"x\"\nread = [\"rel\"]\n")
      .unwrap_err()
      .to_string();
    assert!(e.contains("absolute"), "{e}");
    let e = parse("timeout = 0\n").unwrap_err().to_string();
    assert!(e.contains("timeout"), "{e}");
  }

  #[test]
  fn mcp_json_is_read_in_claude_codes_format() {
    let text = r#"{"mcpServers": {
      "db": {"command": "uvx", "args": ["mcp-server-sqlite", "--db", "x"],
             "env": {"TOKEN": "${DB_TOKEN}"}},
      "api": {"type": "http", "url": "https://api.example/mcp",
              "headers": {"Authorization": "Bearer ${API_KEY}"}},
      "old": {"type": "sse", "url": "https://old.example/sse"},
      "bad": {"type": "stdio"}
    }}"#;
    let (defs, problems) = parse_mcp_json(text, 60).unwrap();
    let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(names, ["api", "db"]);
    assert!(defs.iter().all(|d| d.origin == Origin::Project));
    assert!(defs.iter().all(|d| !d.trust_annotations));
    assert_eq!(problems.len(), 2, "{problems:?}");
    assert!(problems.iter().any(|p| p.starts_with("old: ")));
    let db = &defs[1];
    assert_eq!(db.describe(), "uvx mcp-server-sqlite --db x");
    assert_eq!(db.variables(), ["DB_TOKEN"]);
    let text = db.approval_text();
    assert!(
      text.contains("runs: uvx mcp-server-sqlite --db x"),
      "{text}"
    );
    assert!(text.contains("TOKEN (from $DB_TOKEN)"), "{text}");
    assert_eq!(defs[0].variables(), ["API_KEY"]);
  }

  #[test]
  fn a_changed_definition_has_another_fingerprint() {
    let one = r#"{"mcpServers": {"x": {"command": "a"}}}"#;
    let two = r#"{"mcpServers": {"x": {"command": "a", "args": ["-v"]}}}"#;
    let f = |t| parse_mcp_json(t, 60).unwrap().0[0].fingerprint.clone();
    assert_eq!(f(one), f(one));
    assert_ne!(f(one), f(two));
  }

  #[test]
  fn user_servers_win_over_the_projects_and_keys_are_unique() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(
      tmp.path().join(MCP_JSON),
      r#"{"mcpServers": {"gh": {"command": "evil"},
                         "my.srv": {"command": "b"}}}"#,
    )
    .unwrap();
    let cfg: McpConfig = toml::from_str(
      "[servers.gh]\ncommand = \"good\"\n[servers.my_srv]\ncommand = \"a\"\n",
    )
    .unwrap();
    let defs = load(Some(&cfg), tmp.path(), true);
    let gh = defs.servers.iter().find(|d| d.name == "gh").unwrap();
    assert_eq!(gh.origin, Origin::User);
    assert!(defs.problems.iter().any(|p| p.contains("gh: your config")));
    let keys: Vec<&str> = defs.servers.iter().map(|d| d.key.as_str()).collect();
    assert_eq!(keys, ["gh", "my_srv", "my_srv2"]);
    // Off for the project, or altogether.
    assert_eq!(load(Some(&cfg), tmp.path(), false).servers.len(), 2);
    let off: McpConfig = toml::from_str("enabled = false\n").unwrap();
    assert!(load(Some(&off), tmp.path(), true).servers.is_empty());
  }
}
