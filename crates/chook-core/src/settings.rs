//! The permission and sandbox settings of a session, put together from
//! the built-in defaults, the user config, the project's
//! `.chook/config.toml` and the command line (see `docs/permissions.md`).
//!
//! Precedence, lowest first: built-in defaults, the user config, the
//! project config, decisions made in the session, flags. The project
//! config may only tighten: its `deny` and `ask` rules count, and so do a
//! stricter mode, a shorter `exec` list, `network = "provider"`,
//! `[memory] enabled = false`, a shorter `[memory] instruction_files`
//! list, `[helpers] orchestrate = false` and lower `[agent] max_rounds`
//! and `max_turn_cost`. Its `[workspace]` section,
//! which names the repositories helpers get a copy of (see
//! docs/workspaces.md), describes the project rather than loosening
//! anything, and is read too.
//! Anything else in it (`allow` rules, a looser mode, extra folders,
//! `landlock = false`, providers, ...) is ignored with one warning that
//! names the file and the keys.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;

use crate::config::{self, EXEC_PROGRAMS, FileConfig, Network};
use crate::permissions::{
  Class, Mode, Origin, Permissions, Policy, Rule, Source, parse_rule,
};

/// The project config, relative to the root.
pub const PROJECT_FILE: &str = ".chook/config.toml";

/// What the command line says about permissions.
#[derive(Debug, Clone, Default)]
pub struct Flags {
  /// `--mode`, `--read-only` (plan), `--yes` (yolo).
  pub mode: Option<Mode>,
  pub allow: Vec<String>,
  pub ask: Vec<String>,
  pub deny: Vec<String>,
  /// `--no-lockdown`.
  pub no_lockdown: bool,
  /// `--no-memory`: neither the memory nor the instruction files.
  pub no_memory: bool,
  /// The mode of the named project the session opened: the user's own
  /// definition, so it counts like the user config's mode.
  pub default_mode: Option<Mode>,
}

/// What a session keeps across sessions (see `docs/memory.md`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemorySettings {
  /// The remembered facts and the memory tools.
  pub enabled: bool,
  /// The instruction files (`CHOOK.md`).
  pub instructions: bool,
  /// Characters of the memory index in the system prompt.
  pub budget: usize,
  /// Why the memory is off, when it is.
  pub off: Option<String>,
  /// Which instruction files of other tools are read.
  pub sources: crate::instruction_sources::Sources,
  /// Meaning search for recall.
  pub embeddings: Embeddings,
}

/// Where the vectors for meaning search come from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Embeddings {
  /// None: recall matches words only.
  Off,
  /// The local model, on this computer (the default).
  #[default]
  Local,
  /// A provider's embeddings endpoint (opt-in: the facts' text is sent
  /// to it).
  Provider {
    provider: Option<String>,
    model: Option<String>,
    dimensions: Option<u32>,
  },
}

/// How the main agent works with helper agents (see `docs/subagents.md`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HelperSettings {
  /// The main agent plans and delegates the work to helpers.
  pub orchestrate: bool,
  /// Why it does not, when it does not.
  pub off: Option<String>,
  /// Keep a helper's workspace after a merge (`[helpers] keep_merged`).
  pub keep_merged: bool,
  /// A finished, unmerged helper is stale after this many days.
  pub stale_days: u32,
  /// Stop stops the helpers too (`[helpers] stop_with_main`; only the
  /// user's config sets it).
  pub stop_with_main: bool,
}

/// `[helpers] stale_days` when it is not set.
pub const DEFAULT_STALE_DAYS: u32 = 14;

/// Where web searches go, as the settings say.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SearchChoice {
  /// Not set: the provider's own search where it has one, else none.
  #[default]
  Auto,
  Off,
  Provider,
  Service(crate::web::search::Backend),
}

/// Web lookup (see `docs/web.md`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebSettings {
  pub enabled: bool,
  pub search: SearchChoice,
  pub searxng_url: Option<String>,
  pub allow_private: bool,
  /// Why the web is off, when it is.
  pub off: Option<String>,
}

impl Default for WebSettings {
  fn default() -> WebSettings {
    WebSettings {
      enabled: true,
      search: SearchChoice::Auto,
      searxng_url: None,
      allow_private: false,
      off: None,
    }
  }
}

/// `[web] search` as written.
pub fn parse_search(name: &str) -> Result<SearchChoice> {
  use crate::web::search::Backend;
  Ok(match name.trim() {
    "provider" => SearchChoice::Provider,
    "off" | "none" => SearchChoice::Off,
    "searxng" => SearchChoice::Service(Backend::Searxng),
    "brave" => SearchChoice::Service(Backend::Brave),
    "tavily" => SearchChoice::Service(Backend::Tavily),
    other => bail!(
      "in [web]: search must be \"provider\", \"searxng\", \"brave\", \
       \"tavily\" or \"off\", not {other:?}"
    ),
  })
}

/// The effective settings of a session.
#[derive(Debug, Clone)]
pub struct Settings {
  pub mode: Mode,
  pub origin: Origin,
  pub perms: Permissions,
  /// Apply Landlock (where the system has it).
  pub landlock: bool,
  /// Why Landlock is off, when it is.
  pub landlock_off: Option<String>,
  /// Run in an AppContainer (Windows).
  pub appcontainer: bool,
  /// Why the AppContainer is off, when it is.
  pub appcontainer_off: Option<String>,
  /// Canonical extra folders.
  pub extra_read: Vec<PathBuf>,
  pub extra_write: Vec<PathBuf>,
  /// Programs the supervisor may start for the user.
  pub exec: Vec<String>,
  pub network: Network,
  pub user_file: Option<PathBuf>,
  /// The project config, when the root has one.
  pub project_file: Option<PathBuf>,
  /// Every folder's project config, in a session with several folders.
  pub project_files: Vec<PathBuf>,
  /// What the project config said that was ignored.
  pub ignored: Vec<String>,
  pub memory: MemorySettings,
  pub helpers: HelperSettings,
  /// `[workspace]` of the project config: the repositories of the
  /// project, as written, and the order they are merged in.
  pub workspace: WorkspaceSettings,
  /// MCP servers at all (`[mcp] enabled`); a project may switch them off.
  pub mcp: bool,
  /// Why they are off, when they are.
  pub mcp_off: Option<String>,
  /// `[run]`: the model's commands.
  pub run: crate::run::RunSettings,
  pub web: WebSettings,
  /// `[agent] max_rounds` and `max_turn_cost`: when one question pauses
  /// to ask whether to go on.
  pub limits: crate::limits::Limits,
}

/// `[workspace]` of a project config (see [`crate::workspace::repo_set`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceSettings {
  /// `repos`: `.`, folders in the project, or `../<name>` next to it.
  pub repos: Vec<String>,
  /// `order`: repository names to merge first, in that order.
  pub order: Vec<String>,
  /// The file they come from.
  pub file: Option<PathBuf>,
}

impl Settings {
  /// The kernel sandbox of this system is wanted: Landlock, or an
  /// AppContainer on Windows.
  pub fn kernel_sandbox(&self) -> bool {
    if cfg!(windows) {
      self.appcontainer
    } else {
      self.landlock
    }
  }

  /// Why the kernel sandbox of this system is off, when it is.
  pub fn kernel_sandbox_off(&self) -> Option<&String> {
    if cfg!(windows) {
      self.appcontainer_off.as_ref()
    } else {
      self.landlock_off.as_ref()
    }
  }

  /// The warning about ignored project settings, if any.
  pub fn ignored_warning(&self) -> Option<String> {
    let file = self.project_file.as_ref()?;
    if self.ignored.is_empty() {
      return None;
    }
    let place = if self.project_files.len() > 1 {
      "the folders' project files".to_string()
    } else {
      file.display().to_string()
    };
    Some(format!(
      "ignored in {place} (a project file can only tighten): {}",
      self.ignored.join(", ")
    ))
  }
}

/// The parts of a project config that are read; everything else is
/// listed as ignored.
#[derive(Debug, Default, Deserialize)]
struct ProjectFile {
  #[serde(default)]
  permissions: ProjectPermissions,
  #[serde(default)]
  sandbox: ProjectSandbox,
  #[serde(default)]
  memory: ProjectMemory,
  #[serde(default)]
  helpers: ProjectHelpers,
  #[serde(default)]
  workspace: ProjectWorkspace,
  #[serde(default)]
  mcp: ProjectMcp,
  #[serde(default)]
  run: ProjectRun,
  #[serde(default)]
  web: ProjectWeb,
}

/// `[agent]` of a project file: only lower limits count. (`agent =
/// false` is not a table, and is ignored.)
#[derive(Debug, Default)]
struct ProjectAgent {
  max_rounds: Option<usize>,
  max_turn_cost: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
struct ProjectWeb {
  enabled: Option<bool>,
  search: Option<String>,
  allow_private: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
struct ProjectMcp {
  enabled: Option<bool>,
}

/// `[run]` of a project file: only what makes commands more careful.
#[derive(Debug, Default, Deserialize)]
struct ProjectRun {
  enabled: Option<bool>,
  network: Option<crate::run::Network>,
  timeout: Option<u64>,
  max_timeout: Option<u64>,
  background: Option<usize>,
  output_limit: Option<usize>,
  protect_git: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
struct ProjectHelpers {
  orchestrate: Option<bool>,
  keep_merged: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
struct ProjectWorkspace {
  #[serde(default)]
  repos: Vec<String>,
  #[serde(default)]
  order: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
struct ProjectMemory {
  enabled: Option<bool>,
  instruction_files: Option<Vec<String>>,
}

#[derive(Debug, Default, Deserialize)]
struct ProjectPermissions {
  mode: Option<Mode>,
  #[serde(default)]
  ask: Vec<toml::Spanned<String>>,
  #[serde(default)]
  deny: Vec<toml::Spanned<String>>,
}

#[derive(Debug, Default, Deserialize)]
struct ProjectSandbox {
  landlock: Option<bool>,
  appcontainer: Option<bool>,
  exec: Option<Vec<String>>,
  network: Option<Network>,
}

/// Keys a project file may set, per table.
const PROJECT_KEYS: &[(&str, &[&str])] = &[
  ("permissions", &["mode", "ask", "deny"]),
  ("sandbox", &["landlock", "appcontainer", "exec", "network"]),
  ("memory", &["enabled", "instruction_files"]),
  ("helpers", &["orchestrate", "keep_merged"]),
  ("agent", &["max_rounds", "max_turn_cost"]),
  ("workspace", &["repos", "order"]),
  ("mcp", &["enabled"]),
  ("web", &["enabled", "search", "allow_private"]),
  // Read by `custom_commands::Sources::tighten`: they only switch off.
  ("custom_commands", &["enabled", "claude", "skills"]),
  (
    "run",
    &[
      "enabled",
      "network",
      "timeout",
      "max_timeout",
      "background",
      "output_limit",
      "protect_git",
    ],
  ),
];

fn line_of(text: &str, pos: usize) -> usize {
  text[..pos.min(text.len())].matches('\n').count() + 1
}

/// A project config, read.
struct Project {
  file: PathBuf,
  rules: Vec<Rule>,
  mode: Option<Mode>,
  landlock: Option<bool>,
  appcontainer: Option<bool>,
  exec: Option<Vec<String>>,
  network: Option<Network>,
  memory: Option<bool>,
  instruction_files: Option<Vec<String>>,
  orchestrate: Option<bool>,
  keep_merged: Option<bool>,
  workspace: ProjectWorkspace,
  mcp: Option<bool>,
  run: ProjectRun,
  web: ProjectWeb,
  agent: ProjectAgent,
  ignored: Vec<String>,
}

/// Reads `<root>/.chook/config.toml`, if there is one. `folder`: the
/// name of the folder in a session with several, whose own rules then
/// apply to it alone (see [`crate::permissions::rebase_rule`]).
fn load_project(
  root: &Path,
  home: Option<&Path>,
  folder: Option<&str>,
) -> Result<Option<Project>> {
  let file = root.join(PROJECT_FILE);
  let text = match std::fs::read_to_string(&file) {
    Ok(text) => text,
    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
    Err(e) => {
      return Err(e).with_context(|| format!("cannot read {}", file.display()));
    }
  };
  parse_project(&file, &text, home, folder).map(Some)
}

fn parse_project(
  file: &Path,
  text: &str,
  home: Option<&Path>,
  folder: Option<&str>,
) -> Result<Project> {
  let at = |e: &dyn std::fmt::Display| anyhow!("{}, {e}", file.display());
  let table: toml::Table = toml::from_str(text).map_err(|e| {
    let line = e
      .span()
      .map(|s| format!("line {}: ", line_of(text, s.start)))
      .unwrap_or_default();
    at(&format!("{line}{}", e.message().trim()))
  })?;
  let typed: ProjectFile = toml::from_str(text).map_err(|e| {
    let line = e
      .span()
      .map(|s| format!("line {}: ", line_of(text, s.start)))
      .unwrap_or_default();
    at(&format!("{line}{}", e.message().trim()))
  })?;
  let mut ignored = Vec::new();
  let agent = match table.get("agent").and_then(|a| a.as_table()) {
    Some(a) => {
      let rounds = match a.get("max_rounds") {
        None => None,
        Some(v) => match v.as_integer().filter(|n| *n >= 0) {
          Some(n) => Some(n as usize),
          None => {
            return Err(at(&format!(
              "in [agent]: max_rounds is a whole number (0: no limit), \
               not {v}"
            )));
          }
        },
      };
      let cost = match a.get("max_turn_cost") {
        None => None,
        Some(v) => match v
          .as_float()
          .or_else(|| v.as_integer().map(|n| n as f64))
          .filter(|c| c.is_finite() && *c >= 0.0)
        {
          Some(c) => Some(c),
          None => {
            return Err(at(&format!(
              "in [agent]: max_turn_cost is in dollars, 0 or more, not {v}"
            )));
          }
        },
      };
      ProjectAgent {
        max_rounds: rounds,
        max_turn_cost: cost,
      }
    }
    None => ProjectAgent::default(),
  };
  for (key, value) in &table {
    // A project's hooks are read by `hooks`, and run only once approved.
    if key == "hooks" && value.is_array() {
      continue;
    }
    match PROJECT_KEYS.iter().find(|(t, _)| t == key) {
      Some((_, allowed)) => match value.as_table() {
        Some(inner) => {
          for k in inner.keys() {
            if !allowed.contains(&k.as_str()) {
              ignored.push(format!("{key}.{k}"));
            }
          }
        }
        None => ignored.push(key.clone()),
      },
      None => ignored.push(key.clone()),
    }
  }
  let source = |span: std::ops::Range<usize>| Source::Project {
    file: file.to_path_buf(),
    line: Some(line_of(text, span.start)),
  };
  let mut rules = Vec::new();
  for (policy, list) in [
    (Policy::Ask, &typed.permissions.ask),
    (Policy::Deny, &typed.permissions.deny),
  ] {
    for entry in list {
      let rule_text = match folder {
        Some(name) => crate::permissions::rebase_rule(entry.get_ref(), name),
        None => entry.get_ref().clone(),
      };
      let rule = parse_rule(&rule_text, policy, source(entry.span()), home)
        .map_err(|e| {
          at(&format!(
            "line {}, in [permissions]: {policy} entry `{}`: {e}",
            line_of(text, entry.span().start),
            entry.get_ref().trim()
          ))
        })?;
      rules.push(rule);
    }
  }
  if let Some(exec) = &typed.sandbox.exec
    && let Some(bad) =
      exec.iter().find(|p| !EXEC_PROGRAMS.contains(&p.as_str()))
  {
    return Err(at(&format!(
      "in [sandbox]: exec names `{bad}`, but chook can only start {} for you",
      EXEC_PROGRAMS.join(", ")
    )));
  }
  Ok(Project {
    file: file.to_path_buf(),
    rules,
    mode: typed.permissions.mode,
    landlock: typed.sandbox.landlock,
    appcontainer: typed.sandbox.appcontainer,
    exec: typed.sandbox.exec,
    network: typed.sandbox.network,
    memory: typed.memory.enabled,
    instruction_files: typed.memory.instruction_files,
    orchestrate: typed.helpers.orchestrate,
    keep_merged: typed.helpers.keep_merged,
    workspace: typed.workspace,
    mcp: typed.mcp.enabled,
    run: typed.run,
    web: typed.web,
    agent,
    ignored,
  })
}

/// Puts the settings together for a session in `root` (canonical).
/// `user_path` is where `user` was read from.
pub fn resolve(
  user: &FileConfig,
  user_path: Option<&Path>,
  root: &Path,
  flags: &Flags,
) -> Result<Settings> {
  resolve_in(user, user_path, &[(None, root)], flags)
}

/// [`resolve`] for a session with the folders `folders` (canonical; see
/// [`crate::projects`]). With several, every folder's own
/// `.chook/config.toml` counts, each only tightening, and the rules in
/// it apply to that folder (see [`crate::permissions::rebase_rule`]);
/// their `[workspace]` sections are not used (the folders' repositories
/// are the project's). With one folder this is [`resolve`].
pub fn resolve_folders(
  user: &FileConfig,
  user_path: Option<&Path>,
  folders: &[crate::projects::Folder],
  flags: &Flags,
) -> Result<Settings> {
  let roots: Vec<(Option<&str>, &Path)> = match folders {
    [] => bail!("the session has no folder"),
    [one] => vec![(None, one.path.as_path())],
    many => many
      .iter()
      .map(|f| (Some(f.name.as_str()), f.path.as_path()))
      .collect(),
  };
  resolve_in(user, user_path, &roots, flags)
}

fn resolve_in(
  user: &FileConfig,
  user_path: Option<&Path>,
  roots: &[(Option<&str>, &Path)],
  flags: &Flags,
) -> Result<Settings> {
  let all_roots: Vec<&Path> = roots.iter().map(|(_, r)| *r).collect();
  let home = crate::paths::home_dir();
  let home = home.as_deref();
  let mut rules = Vec::new();

  // The user config.
  let user_source = |pos: usize| Source::User {
    file: user_path.map(Path::to_path_buf).unwrap_or_default(),
    line: user.line_at(pos),
  };
  let (mut mode, mut origin) = (Mode::default(), Origin::Default);
  if let Some(m) = user.permissions.as_ref().and_then(|p| p.mode) {
    (mode, origin) = (m, Origin::User);
  }
  // The named project's mode: the user's own definition too.
  if let Some(m) = flags.default_mode {
    (mode, origin) = (m, Origin::User);
  }
  if let Some(p) = &user.permissions {
    for (policy, list) in p.lists() {
      for entry in list {
        let rule = parse_rule(
          entry.get_ref(),
          policy,
          user_source(entry.span().start),
          home,
        )
        .map_err(|e| anyhow!("{} in the config file: {e}", entry.get_ref()))?;
        rules.push(rule);
      }
    }
  }
  let sandbox = user.sandbox.clone().unwrap_or_default();
  let mut landlock = sandbox.landlock.unwrap_or(true);
  let mut landlock_off =
    (!landlock).then(|| "[sandbox] landlock = false".to_string());
  let mut appcontainer = sandbox.appcontainer.unwrap_or(true);
  let mut appcontainer_off =
    (!appcontainer).then(|| "[sandbox] appcontainer = false".to_string());
  let mut exec: Vec<String> = sandbox
    .exec
    .clone()
    .unwrap_or_else(|| config::DEFAULT_EXEC.map(String::from).to_vec());
  let mut network = sandbox.network.unwrap_or_default();
  let extra = |list: &[toml::Spanned<String>], write: bool| {
    extra_paths(list, write, user, user_path, &all_roots)
  };
  let extra_read = extra(&sandbox.extra_read, false)?;
  let extra_write = extra(&sandbox.extra_write, true)?;
  let memory_config = user.memory.clone().unwrap_or_default();
  let mut memory = MemorySettings {
    enabled: memory_config.enabled.unwrap_or(true),
    instructions: memory_config.instructions.unwrap_or(true),
    budget: memory_config
      .budget
      .unwrap_or(config::DEFAULT_MEMORY_BUDGET),
    off: None,
    embeddings: match &memory_config.embeddings {
      None => Embeddings::Local,
      Some(config::EmbeddingsConfig::Name(n)) => match n.as_str() {
        "local" => Embeddings::Local,
        "off" => Embeddings::Off,
        other => anyhow::bail!(
          "in [memory]: embeddings must be \"local\", \"off\" or a table \
           such as {{ provider = \"openai\" }}, not {other:?}"
        ),
      },
      Some(config::EmbeddingsConfig::Provider(p)) => Embeddings::Provider {
        provider: p.provider.clone(),
        model: p.model.clone(),
        dimensions: p.dimensions,
      },
    },
    sources: instruction_sources(&memory_config)?,
  };
  if !memory.enabled {
    memory.off = Some("[memory] enabled = false".to_string());
  }
  let orchestrate = user
    .helpers
    .as_ref()
    .and_then(|h| h.orchestrate)
    .unwrap_or(true);
  let user_helpers = user.helpers.clone().unwrap_or_default();
  let mut helpers = HelperSettings {
    orchestrate,
    off: (!orchestrate).then(|| "[helpers] orchestrate = false".to_string()),
    keep_merged: user_helpers.keep_merged.unwrap_or(false),
    stale_days: user_helpers
      .stale_days
      .filter(|d| *d > 0)
      .unwrap_or(DEFAULT_STALE_DAYS),
    stop_with_main: user_helpers.stop_with_main.unwrap_or(true),
  };
  let web_config = user.web.clone().unwrap_or_default();
  let mut web = WebSettings {
    enabled: web_config.enabled.unwrap_or(true),
    search: match &web_config.search {
      Some(name) => parse_search(name)?,
      None => SearchChoice::Auto,
    },
    searxng_url: web_config.searxng_url.clone(),
    allow_private: web_config.allow_private.unwrap_or(false),
    off: None,
  };
  if !web.enabled {
    web.off = Some("[web] enabled = false".to_string());
  }
  if web.search == SearchChoice::Service(crate::web::search::Backend::Searxng)
    && web.searxng_url.is_none()
  {
    bail!("in [web]: search = \"searxng\" needs searxng_url");
  }

  let mut mcp = user.mcp.as_ref().and_then(|m| m.enabled).unwrap_or(true);
  let mut mcp_off = (!mcp).then(|| "[mcp] enabled = false".to_string());
  let mut run = run_settings(user, user_path)?;
  let mut limits = crate::limits::Limits::from_config(user.agent.as_ref());

  // The project config: only what tightens.
  let mut ignored = Vec::new();
  let mut project_file = None;
  let mut workspace = WorkspaceSettings::default();
  let mut projects = Vec::new();
  for (folder, root) in roots {
    if let Some(project) = load_project(root, home, *folder)? {
      projects.push((*folder, project));
    }
  }
  let mut project_files = Vec::new();
  for (folder, project) in projects {
    if project_file.is_none() {
      project_file = Some(project.file.clone());
    }
    if folder.is_some() {
      project_files.push(project.file.clone());
    }
    // In a session with several folders, which folder said it.
    let mut ignored = Ignored {
      list: &mut ignored,
      folder,
    };
    if folder.is_none()
      && (!project.workspace.repos.is_empty()
        || !project.workspace.order.is_empty())
    {
      workspace = WorkspaceSettings {
        repos: project.workspace.repos.clone(),
        order: project.workspace.order.clone(),
        file: Some(project.file.clone()),
      };
    } else if folder.is_some()
      && (!project.workspace.repos.is_empty()
        || !project.workspace.order.is_empty())
    {
      ignored.push(
        "workspace (the project's folders are its repositories)".to_string(),
      );
    }
    ignored.extend(project.ignored);
    rules.extend(project.rules);
    if let Some(m) = project.mode {
      if m.tighter_than(mode) {
        (mode, origin) = (m, Origin::Project);
      } else if m != mode {
        ignored
          .push(format!("permissions.mode = \"{m}\" (looser than {mode})"));
      }
    }
    match project.landlock {
      Some(false) if landlock => {
        ignored.push("sandbox.landlock = false".to_string())
      }
      _ => {}
    }
    match project.appcontainer {
      Some(false) if appcontainer => {
        ignored.push("sandbox.appcontainer = false".to_string())
      }
      _ => {}
    }
    if let Some(list) = project.exec {
      for p in &list {
        if !exec.contains(p) {
          ignored.push(format!("sandbox.exec \"{p}\""));
        }
      }
      exec.retain(|p| list.contains(p));
    }
    match project.network {
      Some(Network::Provider) => network = Network::Provider,
      Some(Network::Any) if network == Network::Provider => {
        ignored.push("sandbox.network = \"any\"".to_string())
      }
      _ => {}
    }
    match project.memory {
      Some(false) if memory.enabled => {
        memory.enabled = false;
        memory.off = Some(format!(
          "[memory] enabled = false in {}",
          project.file.display()
        ));
      }
      Some(true) if !memory.enabled => {
        ignored.push("memory.enabled = true".to_string())
      }
      _ => {}
    }
    // Only names the user's list has: a project may read fewer files of
    // other tools, never more.
    if let Some(list) = project.instruction_files {
      let mut names = Vec::new();
      for name in &list {
        let checked =
          crate::instruction_sources::check_name(name).map_err(|e| {
            anyhow!(
              "{}, in [memory]: instruction_files: {e}",
              project.file.display()
            )
          })?;
        names.push(checked);
      }
      for name in &names {
        if !memory.sources.names.contains(name) {
          ignored.push(format!("memory.instruction_files \"{name}\""));
        }
      }
      memory.sources.names.retain(|n| names.contains(n));
    }
    // The web: off, no search, no private addresses; never more.
    match project.web.enabled {
      Some(false) if web.enabled => {
        web.enabled = false;
        web.off = Some(format!(
          "[web] enabled = false in {}",
          project.file.display()
        ));
      }
      Some(true) if !web.enabled => {
        ignored.push("web.enabled = true".to_string())
      }
      _ => {}
    }
    if let Some(name) = &project.web.search {
      match parse_search(name) {
        Ok(SearchChoice::Off) => web.search = SearchChoice::Off,
        Ok(choice) if choice == web.search => {}
        _ => ignored.push(format!("web.search = {name:?}")),
      }
    }
    match project.web.allow_private {
      Some(false) => web.allow_private = false,
      Some(true) if !web.allow_private => {
        ignored.push("web.allow_private = true".to_string())
      }
      _ => {}
    }
    match project.mcp {
      Some(false) if mcp => {
        mcp = false;
        mcp_off = Some(format!(
          "[mcp] enabled = false in {}",
          project.file.display()
        ));
      }
      Some(true) if !mcp => ignored.push("mcp.enabled = true".to_string()),
      _ => {}
    }
    tighten_run(&mut run, &project.run, &project.file, &mut ignored);
    ignored.extend(
      limits.lower(project.agent.max_rounds, project.agent.max_turn_cost),
    );
    match project.orchestrate {
      Some(false) if helpers.orchestrate => {
        helpers.orchestrate = false;
        helpers.off = Some(format!(
          "[helpers] orchestrate = false in {}",
          project.file.display()
        ));
      }
      Some(true) if !helpers.orchestrate => {
        ignored.push("helpers.orchestrate = true".to_string())
      }
      _ => {}
    }
    // Keeping workspaces is the careful side; a project cannot make
    // chook delete them.
    match project.keep_merged {
      Some(true) => helpers.keep_merged = true,
      Some(false) if helpers.keep_merged => {
        ignored.push("helpers.keep_merged = false".to_string())
      }
      _ => {}
    }
  }

  // Flags: the user's own choice, so they may loosen.
  for (policy, list) in [
    (Policy::Allow, &flags.allow),
    (Policy::Ask, &flags.ask),
    (Policy::Deny, &flags.deny),
  ] {
    for text in list {
      let rule = parse_rule(text, policy, Source::Flag, home)
        .map_err(|e| anyhow!("--{policy} `{text}`: {e}"))?;
      rules.push(rule);
    }
  }
  if let Some(m) = flags.mode {
    (mode, origin) = (m, Origin::Flag);
  }
  if flags.no_lockdown {
    landlock = false;
    landlock_off = Some("--no-lockdown".to_string());
    appcontainer = false;
    appcontainer_off = Some("--no-lockdown".to_string());
  }
  if flags.no_memory {
    memory.enabled = false;
    memory.instructions = false;
    memory.off = Some("--no-memory".to_string());
  }
  Ok(Settings {
    mode,
    origin,
    perms: Permissions::new(rules),
    landlock,
    landlock_off,
    appcontainer,
    appcontainer_off,
    extra_read,
    extra_write,
    exec,
    network,
    user_file: user_path.map(Path::to_path_buf),
    project_file,
    project_files,
    ignored,
    memory,
    helpers,
    workspace,
    mcp,
    mcp_off,
    run,
    web,
    limits,
  })
}

/// `[run]` of the user config.
fn run_settings(
  user: &FileConfig,
  user_path: Option<&Path>,
) -> Result<crate::run::RunSettings> {
  use crate::run::{RunSettings, Shell};
  let mut run = RunSettings::default();
  let Some(c) = &user.run else {
    return Ok(run);
  };
  let fail = |why: String| anyhow!("in [run]: {why}");
  if c.enabled == Some(false) {
    run.enabled = false;
    run.off = Some("[run] enabled = false".into());
  }
  if let Some(n) = c.network {
    run.network = n;
  }
  if let Some(list) = &c.network_commands {
    for glob in list {
      crate::run::network_glob(glob)
        .map_err(|e| fail(format!("network_commands: {e}")))?;
    }
    run.network_commands = list
      .iter()
      .map(|g| crate::run::cmdline::normalize_glob(g))
      .collect();
  }
  if let Some(t) = c.max_timeout {
    if t == 0 {
      return Err(fail("max_timeout must be at least 1 (seconds)".into()));
    }
    run.max_timeout = std::time::Duration::from_secs(t);
  }
  if let Some(t) = c.timeout {
    if t == 0 {
      return Err(fail("timeout must be at least 1 (seconds)".into()));
    }
    run.timeout = std::time::Duration::from_secs(t);
  }
  run.timeout = run.timeout.min(run.max_timeout);
  if let Some(b) = c.background {
    run.background = b.min(32);
  }
  if let Some(o) = c.output_limit {
    if o < 1000 {
      return Err(fail("output_limit must be at least 1000 (bytes)".into()));
    }
    run.output_limit = o.min(1_000_000);
  }
  if let Some(shell) = &c.shell {
    run.shell = Shell::parse(shell).ok_or_else(|| {
      fail(format!(
        "shell `{shell}` is not one of sh, bash, cmd, powershell, pwsh"
      ))
    })?;
  }
  for entry in &c.env {
    crate::run::plan::check_env_entry(entry)
      .map_err(|e| fail(format!("env {e}")))?;
  }
  run.env = c.env.clone();
  if let Some(p) = c.protect_git {
    run.protect_git = p;
  }
  let folders =
    |list: &[toml::Spanned<String>], key: &str| -> Result<Vec<PathBuf>> {
      let mut out = Vec::new();
      for entry in list {
        let given = entry.get_ref().trim();
        let path = config::expand_tilde(given);
        let at = user
          .line_at(entry.span().start)
          .map(|l| format!("line {l}, "))
          .unwrap_or_default();
        let file = user_path
          .map(|p| format!("config file {}, ", p.display()))
          .unwrap_or_default();
        if !path.is_absolute() || given == "~" {
          bail!(
            "{file}{at}in [run]: {key} `{given}` must be a folder given as an \
           absolute path or with ~/ (not the whole home folder)"
          );
        }
        let canonical = crate::paths::canonical(&path).map_err(|e| {
          anyhow!("{file}{at}in [run]: {key} `{given}` cannot be used: {e}")
        })?;
        let home = crate::paths::home_dir()
          .map(|h| crate::paths::canonical(&h).unwrap_or(h));
        if canonical.parent().is_none()
          || home.as_deref() == Some(canonical.as_path())
        {
          bail!(
            "{file}{at}in [run]: {key} `{given}` is the whole file system or \
           home folder; name a folder in it"
          );
        }
        out.push(canonical);
      }
      Ok(out)
    };
  run.read = folders(&c.read, "read")?;
  run.write = folders(&c.write, "write")?;
  Ok(run)
}

/// What a project's `[run]` may change: switch commands off, a stricter
/// network, shorter limits.
fn tighten_run(
  run: &mut crate::run::RunSettings,
  p: &ProjectRun,
  file: &Path,
  ignored: &mut Ignored,
) {
  match p.enabled {
    Some(false) if run.enabled => {
      run.enabled = false;
      run.off = Some(format!("[run] enabled = false in {}", file.display()));
    }
    Some(true) if !run.enabled => ignored.push("run.enabled = true".into()),
    _ => {}
  }
  if let Some(n) = p.network {
    if n < run.network {
      run.network = n;
    } else if n > run.network {
      ignored.push(format!("run.network = \"{}\"", n.name()));
    }
    // The most a session may give commands later (`sandbox/set`).
    let stricter = run.limits.network.as_ref().is_none_or(|(m, _)| n < *m);
    if n < crate::run::Network::Any && stricter {
      run.limits.network = Some((n, file.to_path_buf()));
    }
  }
  if let Some(t) = p.max_timeout.filter(|t| *t > 0) {
    let t = std::time::Duration::from_secs(t);
    if t < run.max_timeout {
      run.max_timeout = t;
    } else if t > run.max_timeout {
      ignored.push("run.max_timeout (longer)".into());
    }
  }
  if let Some(t) = p.timeout.filter(|t| *t > 0) {
    let t = std::time::Duration::from_secs(t);
    if t < run.timeout {
      run.timeout = t;
    } else if t > run.timeout {
      ignored.push("run.timeout (longer)".into());
    }
  }
  run.timeout = run.timeout.min(run.max_timeout);
  if let Some(b) = p.background {
    if b < run.background {
      run.background = b;
    } else if b > run.background {
      ignored.push("run.background (more)".into());
    }
  }
  match p.protect_git {
    Some(true) => {
      run.protect_git = true;
      run
        .limits
        .protect_git
        .get_or_insert_with(|| file.to_path_buf());
    }
    Some(false) if run.protect_git => {
      ignored.push("run.protect_git = false".into())
    }
    _ => {}
  }
  if let Some(o) = p.output_limit.filter(|o| *o >= 1000)
    && o < run.output_limit
  {
    run.output_limit = o;
  }
}

/// The list of ignored project settings; in a session with several
/// folders each entry says which folder's file it came from.
struct Ignored<'a> {
  list: &'a mut Vec<String>,
  folder: Option<&'a str>,
}

impl Ignored<'_> {
  fn push(&mut self, entry: String) {
    self.list.push(match self.folder {
      Some(name) => format!("{entry} (in {name})"),
      None => entry,
    });
  }

  fn extend(&mut self, entries: Vec<String>) {
    for e in entries {
      self.push(e);
    }
  }
}

/// `[memory] instruction_files` and `user_instruction_files` of the
/// user config.
fn instruction_sources(
  m: &config::MemoryConfig,
) -> Result<crate::instruction_sources::Sources> {
  use crate::instruction_sources::{Sources, check_name};
  let mut sources = Sources::default();
  if let Some(list) = &m.instruction_files {
    sources.names.clear();
    for name in list {
      let name = check_name(name)
        .map_err(|e| anyhow!("in [memory]: instruction_files: {e}"))?;
      if !sources.names.contains(&name) {
        sources.names.push(name);
      }
    }
  }
  for file in m.user_instruction_files.iter().flatten() {
    let path = config::expand_tilde(file.trim());
    if !path.is_absolute() {
      bail!(
        "in [memory]: user_instruction_files: `{file}` must be a full \
         path or start with ~/, like ~/.claude/CLAUDE.md"
      );
    }
    if !sources.user_files.contains(&path) {
      sources.user_files.push(path);
    }
  }
  Ok(sources)
}

/// Checks and canonicalizes `[sandbox] extra_read` or `extra_write`.
fn extra_paths(
  list: &[toml::Spanned<String>],
  write: bool,
  user: &FileConfig,
  user_path: Option<&Path>,
  roots: &[&Path],
) -> Result<Vec<PathBuf>> {
  let key = if write { "extra_write" } else { "extra_read" };
  let canonical_of = |p: &Path| {
    crate::paths::canonical(p).unwrap_or_else(|_| {
      match (p.parent().map(crate::paths::canonical), p.file_name()) {
        (Some(Ok(dir)), Some(name)) => dir.join(name),
        _ => p.to_path_buf(),
      }
    })
  };
  // chook's own files: the config file and the stored keys next to it.
  let own: Vec<PathBuf> = user_path
    .into_iter()
    .flat_map(|p| [p.to_path_buf(), p.with_file_name("keys")])
    .map(|p| canonical_of(&p))
    .collect();
  let home =
    crate::paths::home_dir().map(|h| crate::paths::canonical(&h).unwrap_or(h));
  let mut out = Vec::new();
  for entry in list {
    let given = entry.get_ref().trim();
    let fail = |why: String| -> anyhow::Error {
      let file = user_path
        .map(|p| format!("config file {}, ", p.display()))
        .unwrap_or_default();
      let line = user
        .line_at(entry.span().start)
        .map(|l| format!("line {l}, "))
        .unwrap_or_default();
      anyhow!("{file}{line}in [sandbox]: {key} `{given}` {why}")
    };
    let path = config::expand_tilde(given);
    if given == "~" || !path.is_absolute() {
      if given == "~" {
        return Err(fail(
          "is your whole home folder; name a folder in it".into(),
        ));
      }
      return Err(fail("must be an absolute path or start with ~/".into()));
    }
    let canonical = crate::paths::canonical(&path)
      .map_err(|e| fail(format!("cannot be used: {e}")))?;
    if canonical.parent().is_none() {
      return Err(fail("is the whole file system".into()));
    }
    if home.as_deref() == Some(canonical.as_path()) {
      return Err(fail(
        "is your whole home folder; name a folder in it".into(),
      ));
    }
    if let Some(own) = own
      .iter()
      .find(|o| o.starts_with(&canonical) || canonical.starts_with(o))
    {
      return Err(fail(format!(
        "would include {}, chook's own config or keys",
        own.display()
      )));
    }
    if roots.iter().any(|r| canonical.starts_with(r)) {
      // Already reachable as part of the project.
      continue;
    }
    if !out.contains(&canonical) {
      out.push(canonical);
    }
  }
  Ok(out)
}

/// The text of `chook --permissions`: the effective rules and sandbox
/// settings for `root`.
pub fn report(
  s: &Settings,
  root: &Path,
  provider_url: Option<&str>,
  chat_only: bool,
) -> String {
  let mut out = String::new();
  let mut line = |text: String| {
    out.push_str(&text);
    out.push('\n');
  };
  line(format!("root: {}", root.display()));
  if chat_only {
    line(
      "tools: off (--chat or agent = false); the model gets no file tools"
        .into(),
    );
  }
  line(format!("mode: {} ({})", s.mode, s.origin.describe()));
  line(format!(
    "config: {}",
    s.user_file
      .as_ref()
      .map(|p| p.display().to_string())
      .unwrap_or_else(|| "(none)".into())
  ));
  match &s.project_file {
    Some(f) => line(format!("project config: {}", f.display())),
    None => line(format!(
      "project config: none ({} in the root)",
      PROJECT_FILE
    )),
  }
  line(String::new());
  line("class   policy  decided by".into());
  for class in Class::ALL {
    let v = s.perms.class_policy(s.mode, s.origin, class);
    let note = if class == Class::Web {
      " (sites; web:search for searching)"
    } else {
      ""
    };
    line(format!(
      "{:<7} {:<7} {}{note}",
      class.name(),
      v.policy.name(),
      v.why()
    ));
  }
  line(String::new());
  let rules = s.perms.rules();
  if rules.is_empty() {
    line("rules: none".into());
  } else {
    line(
      "rules (a deny always wins; otherwise flag, then session, then config \
       rules decide, ask before allow):"
        .into(),
    );
    for r in rules {
      line(format!("  {:<32} {}", r.describe(), r.source));
    }
  }
  if !s.ignored.is_empty() {
    line(format!(
      "ignored in the project config: {}",
      s.ignored.join(", ")
    ));
  }
  line(String::new());
  line("sandbox:".into());
  if cfg!(windows) {
    line(match &s.appcontainer_off {
      None => "  appcontainer: on".to_string(),
      Some(why) => format!("  appcontainer: off ({why}); path checks only"),
    });
  } else {
    line(match &s.landlock_off {
      None => format!(
        "  landlock: on{}",
        if cfg!(target_os = "linux") {
          ""
        } else {
          " (but Landlock exists only on Linux; path checks only here)"
        }
      ),
      Some(why) => format!("  landlock: off ({why}); path checks only"),
    });
  }
  let paths = |list: &[PathBuf]| {
    if list.is_empty() {
      "none".to_string()
    } else {
      list
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ")
    }
  };
  line(format!("  extra_read: {}", paths(&s.extra_read)));
  line(format!("  extra_write: {}", paths(&s.extra_write)));
  line(format!(
    "  exec: {}",
    if s.exec.is_empty() {
      "none (Ctrl+G is off)".to_string()
    } else {
      s.exec.join(", ")
    }
  ));
  let net = match (s.network, provider_url) {
    (Network::Any, _) => "any (not restricted)".to_string(),
    (Network::Provider, Some(_)) if cfg!(windows) => format!(
      "provider ({})",
      crate::lockdown::network_support().unwrap_or_default()
    ),
    (Network::Provider, Some(url)) => {
      let ports = crate::lockdown::connect_ports(url, &proxy_urls());
      format!(
        "provider (TCP connections only to port{} {}{})",
        if ports.len() == 1 { "" } else { "s" },
        ports
          .iter()
          .map(u16::to_string)
          .collect::<Vec<_>>()
          .join(", "),
        crate::lockdown::network_support()
          .map(|s| format!("; {s}"))
          .unwrap_or_default()
      )
    }
    (Network::Provider, None) => "provider".to_string(),
  };
  line(format!("  network: {net}"));
  line(String::new());
  let r = &s.run;
  match (&r.off, r.enabled) {
    (_, true) => {
      line(format!(
        "commands: on (network {}, time limit {} s, at most {} s; {} in \
         the background; {} bytes of output for the model; shell {})",
        r.network.name(),
        r.timeout.as_secs(),
        r.max_timeout.as_secs(),
        r.background,
        r.output_limit,
        r.shell.describe()
      ));
      if !r.read.is_empty() || !r.write.is_empty() {
        line(format!(
          "  also read and run: {}; also write: {}",
          paths(&r.read),
          paths(&r.write)
        ));
      }
      if !r.env.is_empty() {
        line(format!("  environment: {}", r.env.join(", ")));
      }
    }
    (Some(why), false) => line(format!("commands: off ({why})")),
    (None, false) => line("commands: off".to_string()),
  }
  line(format!(
    "one question: {}; the same calls again and again get a nudge, then \
     the question ([agent])",
    s.limits.describe()
  ));
  let m = &s.memory;
  line(match (&m.off, m.enabled) {
    (_, true) => format!(
      "memory: on (index up to {} characters in the system prompt)",
      m.budget
    ),
    (Some(why), false) => format!("memory: off ({why})"),
    (None, false) => "memory: off".to_string(),
  });
  line(format!(
    "instructions (CHOOK.md): {}",
    if m.instructions { "on" } else { "off" }
  ));
  if m.instructions {
    let mut other = m.sources.names.clone();
    other.extend(m.sources.user_files.iter().map(|f| config::tilde(f)));
    line(format!(
      "instructions of other tools: {}",
      if other.is_empty() {
        "none".to_string()
      } else {
        other.join(", ")
      }
    ));
  }
  line(match &s.helpers.off {
    None => "helpers: orchestrator (the main agent plans and hands the work \
             to helpers)"
      .to_string(),
    Some(why) => format!(
      "helpers: the main agent delegates only independent parts ({why})"
    ),
  });
  out
}

/// The proxy URLs from the environment that reqwest would use.
pub fn proxy_urls() -> Vec<String> {
  [
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "ALL_PROXY",
    "all_proxy",
  ]
  .iter()
  .filter_map(|v| std::env::var(v).ok())
  .filter(|v| !v.trim().is_empty())
  .collect()
}

/// True when `root` is the home folder or the file system root, which
/// lets the model reach far more than one project.
pub fn broad_root(root: &Path) -> Option<&'static str> {
  if root.parent().is_none() {
    return Some("the whole file system");
  }
  let home =
    crate::paths::home_dir().map(|h| crate::paths::canonical(&h).unwrap_or(h));
  (home.as_deref() == Some(root)).then_some("your whole home folder")
}

/// Checks a mode name for `/mode` and `--mode`.
pub fn parse_mode(name: &str) -> Result<Mode> {
  match Mode::parse(name) {
    Some(m) => Ok(m),
    None => bail!(
      "unknown mode `{name}`; use one of {}",
      Mode::ALL.map(Mode::name).join(", ")
    ),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  struct Dirs {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    config: PathBuf,
  }

  fn dirs() -> Dirs {
    let tmp = tempfile::tempdir().unwrap();
    let base = crate::paths::canonical(tmp.path()).unwrap();
    let root = base.join("proj");
    std::fs::create_dir_all(root.join(".chook")).unwrap();
    let config = base.join("cfg").join("config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    Dirs {
      _tmp: tmp,
      root,
      config,
    }
  }

  fn user(text: &str) -> FileConfig {
    config::parse_file_config(text).unwrap()
  }

  fn resolve_in(d: &Dirs, user_text: &str, project: Option<&str>) -> Settings {
    if let Some(p) = project {
      std::fs::write(d.root.join(PROJECT_FILE), p).unwrap();
    }
    resolve(
      &user(user_text),
      Some(&d.config),
      &d.root,
      &Flags::default(),
    )
    .unwrap()
  }

  #[test]
  fn memory_is_on_by_default_and_a_project_can_only_switch_it_off() {
    let d = dirs();
    let s = resolve_in(&d, "", None);
    assert!(s.memory.enabled && s.memory.instructions);
    assert_eq!(s.memory.budget, config::DEFAULT_MEMORY_BUDGET);
    let s = resolve_in(&d, "[memory]\nbudget = 500\n", None);
    assert_eq!(s.memory.budget, 500);
    let s = resolve_in(&d, "", Some("[memory]\nenabled = false\n"));
    assert!(!s.memory.enabled);
    assert!(s.memory.off.as_deref().unwrap().contains("config.toml"));
    assert!(s.ignored.is_empty(), "{:?}", s.ignored);
    let s = resolve_in(
      &d,
      "[memory]\nenabled = false\n",
      Some("[memory]\nenabled = true\n"),
    );
    assert!(!s.memory.enabled);
    assert_eq!(s.ignored, ["memory.enabled = true"]);
    let flags = Flags {
      no_memory: true,
      ..Flags::default()
    };
    let s = resolve(&user(""), Some(&d.config), &d.root, &flags).unwrap();
    assert!(!s.memory.enabled && !s.memory.instructions);
    assert_eq!(s.memory.off.as_deref(), Some("--no-memory"));
  }

  #[test]
  fn the_web_is_on_by_default_and_a_project_can_only_narrow_it() {
    use crate::web::search::Backend;
    let d = dirs();
    let s = resolve_in(&d, "", None);
    assert_eq!(s.web, WebSettings::default());
    assert!(s.web.enabled && !s.web.allow_private);
    assert_eq!(s.web.search, SearchChoice::Auto);
    let user_text = "[web]\nsearch = \"searxng\"\n\
                     searxng_url = \"http://localhost:8888\"\n\
                     allow_private = true\n";
    let s = resolve_in(&d, user_text, None);
    assert_eq!(s.web.search, SearchChoice::Service(Backend::Searxng));
    assert!(s.web.allow_private);
    // A project switches searching and private addresses off ...
    let s = resolve_in(
      &d,
      user_text,
      Some("[web]\nsearch = \"off\"\nallow_private = false\n"),
    );
    assert_eq!(s.web.search, SearchChoice::Off);
    assert!(!s.web.allow_private);
    assert!(s.ignored.is_empty(), "{:?}", s.ignored);
    // ... or the web, and its web rules count; nothing else does.
    let s = resolve_in(
      &d,
      "",
      Some(
        "[web]\nenabled = false\n[permissions]\n\
         deny = [\"web:*.internal\"]\nallow = [\"web:*\"]\n",
      ),
    );
    assert!(!s.web.enabled);
    assert!(s.web.off.as_deref().unwrap().contains("config.toml"));
    let rules: Vec<String> =
      s.perms.rules().iter().map(|r| r.describe()).collect();
    assert_eq!(rules, ["deny web:*.internal"]);
    let s = resolve_in(
      &d,
      "[web]\nsearch = \"off\"\nenabled = false\n",
      Some(
        "[web]\nenabled = true\nsearch = \"brave\"\n\
         allow_private = true\n",
      ),
    );
    assert!(!s.web.enabled && !s.web.allow_private);
    assert_eq!(s.web.search, SearchChoice::Off);
    assert_eq!(
      s.ignored,
      [
        "web.enabled = true",
        "web.search = \"brave\"",
        "web.allow_private = true"
      ]
    );
    // Mistakes say where.
    let e = resolve(
      &user("[web]\nsearch = \"bing\"\n"),
      Some(&d.config),
      &d.root,
      &Flags::default(),
    )
    .unwrap_err();
    assert!(format!("{e:#}").contains("search must be"), "{e:#}");
    let e = resolve(
      &user("[web]\nsearch = \"searxng\"\n"),
      Some(&d.config),
      &d.root,
      &Flags::default(),
    )
    .unwrap_err();
    assert!(format!("{e:#}").contains("needs searxng_url"), "{e:#}");
  }

  #[test]
  fn each_folder_of_a_project_tightens_for_itself() {
    use crate::projects::{Folder, FolderAccess};
    let d = dirs();
    let base = d.root.parent().unwrap().to_path_buf();
    let web = base.join("web");
    std::fs::create_dir_all(web.join(".chook")).unwrap();
    std::fs::create_dir_all(web.join("shared")).unwrap();
    std::fs::write(
      d.root.join(PROJECT_FILE),
      "[permissions]\nmode = \"ask\"\n\
       deny = [\"write:secrets/**\", \"edit\"]\n",
    )
    .unwrap();
    std::fs::write(
      web.join(PROJECT_FILE),
      "[permissions]\nallow = [\"write\"]\n[workspace]\nrepos = [\".\"]\n",
    )
    .unwrap();
    let folders = [
      Folder {
        name: "api".into(),
        path: d.root.clone(),
        access: FolderAccess::Write,
      },
      Folder {
        name: "web".into(),
        path: web.clone(),
        access: FolderAccess::Write,
      },
    ];
    let s = resolve_folders(
      &user(&format!(
        "[sandbox]\nextra_read = ['{}']\n",
        web.join("shared").display()
      )),
      Some(&d.config),
      &folders,
      &Flags::default(),
    )
    .unwrap();
    assert_eq!((s.mode, s.origin), (Mode::Ask, Origin::Project));
    let rules: Vec<String> =
      s.perms.rules().iter().map(|r| r.describe()).collect();
    assert_eq!(rules, ["deny write:api/secrets/**", "deny edit:api"]);
    assert!(s.workspace.repos.is_empty());
    assert!(
      s.ignored
        .contains(&"permissions.allow (in web)".to_string()),
      "{:?}",
      s.ignored
    );
    assert!(s.ignored.iter().any(|i| i.starts_with("workspace (")));
    assert!(
      s.ignored_warning()
        .unwrap()
        .contains("the folders' project files")
    );
    // An extra folder inside one of the folders is part of the project.
    assert!(s.extra_read.is_empty());
    // One folder: exactly as without folders.
    let one = resolve_folders(
      &user(""),
      Some(&d.config),
      &folders[..1],
      &Flags::default(),
    )
    .unwrap();
    let rules: Vec<String> =
      one.perms.rules().iter().map(|r| r.describe()).collect();
    assert_eq!(rules, ["deny write:secrets/**", "deny edit"]);
  }

  #[test]
  fn meaning_search_is_local_by_default_and_a_provider_only_when_named() {
    let d = dirs();
    assert_eq!(
      resolve_in(&d, "", None).memory.embeddings,
      Embeddings::Local
    );
    let s = resolve_in(&d, "[memory]\nembeddings = \"off\"\n", None);
    assert_eq!(s.memory.embeddings, Embeddings::Off);
    let s = resolve_in(
      &d,
      "[memory]\nembeddings = { provider = \"gw\", model = \"e\", \
       dimensions = 768 }\n",
      None,
    );
    assert_eq!(
      s.memory.embeddings,
      Embeddings::Provider {
        provider: Some("gw".into()),
        model: Some("e".into()),
        dimensions: Some(768),
      }
    );
    let user = user("[memory]\nembeddings = \"cloud\"\n");
    let err =
      resolve(&user, Some(&d.config), &d.root, &Flags::default()).unwrap_err();
    assert!(err.to_string().contains("\"local\", \"off\""), "{err}");
    let err = config::parse_file_config(
      "[memory]\nembeddings = { provider = \"gw\", size = 3 }\n",
    )
    .unwrap_err();
    assert!(err.to_string().contains("unknown field `size`"), "{err}");
  }

  #[test]
  fn instruction_files_of_other_tools_a_project_can_only_cut() {
    use crate::instruction_sources::default_names;
    let d = dirs();
    let s = resolve_in(&d, "", None);
    assert_eq!(s.memory.sources.names, default_names());
    assert!(s.memory.sources.user_files.is_empty());
    // The user's list replaces the default one, in its order.
    let s = resolve_in(
      &d,
      "[memory]\ninstruction_files = [\".cursorrules\", \"AGENTS.md\", \
       \"AGENTS.md\"]\n",
      None,
    );
    assert_eq!(s.memory.sources.names, [".cursorrules", "AGENTS.md"]);
    let s = resolve_in(&d, "[memory]\ninstruction_files = []\n", None);
    assert!(s.memory.sources.names.is_empty());
    // The user's own file for another tool: only when named.
    let s = resolve_in(
      &d,
      "[memory]\nuser_instruction_files = [\"~/.claude/CLAUDE.md\"]\n",
      None,
    );
    let home = crate::paths::home_dir().unwrap();
    assert_eq!(
      s.memory.sources.user_files,
      [home.join(".claude").join("CLAUDE.md")]
    );
    // A project may remove names, never add any, and never name files of
    // the user.
    let s = resolve_in(
      &d,
      "",
      Some(
        "[memory]\ninstruction_files = [\"AGENTS.md\", \".cursorrules\"]\n\
         user_instruction_files = [\"~/.ssh/id_ed25519\"]\n",
      ),
    );
    assert_eq!(s.memory.sources.names, ["AGENTS.md"]);
    assert!(s.memory.sources.user_files.is_empty());
    assert_eq!(
      s.ignored,
      [
        "memory.user_instruction_files",
        "memory.instruction_files \".cursorrules\"",
      ]
    );
    let s = resolve_in(&d, "", Some("[memory]\ninstruction_files = []\n"));
    assert!(s.memory.sources.names.is_empty());
    // Names outside the project are refused, in either file.
    let bad = user("[memory]\ninstruction_files = [\"../x.md\"]\n");
    let e = resolve(&bad, Some(&d.config), &d.root, &Flags::default());
    assert!(format!("{:#}", e.unwrap_err()).contains("without `..`"));
    let bad = user("[memory]\nuser_instruction_files = [\"CLAUDE.md\"]\n");
    let e = resolve(&bad, Some(&d.config), &d.root, &Flags::default());
    assert!(format!("{:#}", e.unwrap_err()).contains("~/.claude/CLAUDE.md"));
    std::fs::write(
      d.root.join(PROJECT_FILE),
      "[memory]\ninstruction_files = [\"/etc/passwd\"]\n",
    )
    .unwrap();
    let e = resolve(&user(""), Some(&d.config), &d.root, &Flags::default());
    assert!(format!("{:#}", e.unwrap_err()).contains("instruction_files"));
  }

  #[test]
  fn orchestrating_is_on_by_default_and_a_project_can_only_switch_it_off() {
    let d = dirs();
    let s = resolve_in(&d, "", None);
    assert!(s.helpers.orchestrate && s.helpers.off.is_none());
    let text = report(&s, &d.root, None, false);
    assert!(text.contains("helpers: orchestrator"), "{text}");
    let s = resolve_in(&d, "[helpers]\norchestrate = false\n", None);
    assert!(!s.helpers.orchestrate);
    assert_eq!(
      s.helpers.off.as_deref(),
      Some("[helpers] orchestrate = false")
    );
    let text = report(&s, &d.root, None, false);
    assert!(
      text.contains(
        "helpers: the main agent delegates only independent parts \
         ([helpers] orchestrate = false)"
      ),
      "{text}"
    );
    // The project switches it off ...
    let s = resolve_in(&d, "", Some("[helpers]\norchestrate = false\n"));
    assert!(!s.helpers.orchestrate);
    assert!(s.helpers.off.as_deref().unwrap().contains("config.toml"));
    assert!(s.ignored.is_empty(), "{:?}", s.ignored);
    // ... but cannot switch it on.
    let s = resolve_in(
      &d,
      "[helpers]\norchestrate = false\n",
      Some("[helpers]\norchestrate = true\n"),
    );
    assert!(!s.helpers.orchestrate);
    assert_eq!(s.ignored, ["helpers.orchestrate = true"]);
    let s = resolve_in(&d, "", Some("[helpers]\norchestrate = true\n"));
    assert!(s.helpers.orchestrate && s.ignored.is_empty());
    // Merged workspaces go by default; a project may keep them, not
    // delete them.
    assert!(!s.helpers.keep_merged);
    assert_eq!(s.helpers.stale_days, DEFAULT_STALE_DAYS);
    let s = resolve_in(
      &d,
      "[helpers]\nkeep_merged = true\nstale_days = 3\n",
      Some("[helpers]\nkeep_merged = false\n"),
    );
    assert!(s.helpers.keep_merged);
    assert_eq!(s.helpers.stale_days, 3);
    assert_eq!(s.ignored, ["helpers.keep_merged = false"]);
    let s = resolve_in(&d, "", Some("[helpers]\nkeep_merged = true\n"));
    assert!(s.helpers.keep_merged && s.ignored.is_empty());
    // Other keys there are ignored, as everywhere in a project file.
    let s = resolve_in(&d, "", Some("[helpers]\nmax_agents = 9\n"));
    assert_eq!(s.ignored, ["helpers.max_agents"]);
  }

  #[test]
  fn question_limits_from_the_config_and_a_project_that_only_lowers() {
    use crate::limits::DEFAULT_MAX_ROUNDS;
    let d = dirs();
    let s = resolve_in(&d, "", None);
    assert_eq!(s.limits.max_rounds, Some(DEFAULT_MAX_ROUNDS));
    assert_eq!(s.limits.max_turn_cost, None);
    let text = report(&s, &d.root, None, false);
    assert!(
      text.contains("one question: asks after 200 rounds of tool calls"),
      "{text}"
    );
    // `agent = false` still reads as before.
    let s = resolve_in(&d, "agent = true\n", None);
    assert_eq!(s.limits.max_rounds, Some(DEFAULT_MAX_ROUNDS));
    let s = resolve_in(&d, "[agent]\nmax_rounds = 0\n", None);
    assert_eq!(s.limits.max_rounds, None);
    assert!(report(&s, &d.root, None, false).contains("no limit of rounds"));
    let mine = "[agent]\nmax_rounds = 80\nmax_turn_cost = 1.5\n";
    let s = resolve_in(&d, mine, None);
    assert_eq!(s.limits.max_rounds, Some(80));
    assert_eq!(s.limits.max_turn_cost, Some(1.5));
    // A project lowers them ...
    let s = resolve_in(
      &d,
      mine,
      Some("[agent]\nmax_rounds = 40\nmax_turn_cost = 1\n"),
    );
    assert_eq!(s.limits.max_rounds, Some(40));
    assert_eq!(s.limits.max_turn_cost, Some(1.0));
    assert!(s.ignored.is_empty(), "{:?}", s.ignored);
    // ... but never raises them, nor switches them off.
    let s = resolve_in(
      &d,
      mine,
      Some("[agent]\nmax_rounds = 0\nmax_turn_cost = 9.0\n"),
    );
    assert_eq!(s.limits.max_rounds, Some(80));
    assert_eq!(s.limits.max_turn_cost, Some(1.5));
    assert_eq!(
      s.ignored,
      ["agent.max_rounds = 0", "agent.max_turn_cost = 9"]
    );
    let s = resolve_in(&d, "", Some("[agent]\nmax_rounds = 500\n"));
    assert_eq!(s.limits.max_rounds, Some(DEFAULT_MAX_ROUNDS));
    assert_eq!(s.ignored, ["agent.max_rounds = 500"]);
    // A project cannot switch the tools off this way, nor set others.
    let s = resolve_in(&d, "", Some("agent = false\n"));
    assert_eq!(s.ignored, ["agent"]);
    let s = resolve_in(&d, "", Some("[agent]\nenabled = false\n"));
    assert_eq!(s.ignored, ["agent.enabled"]);
    let bad = "[agent]\nmax_rounds = -1\n";
    std::fs::write(d.root.join(PROJECT_FILE), bad).unwrap();
    let e = resolve(&user(""), Some(&d.config), &d.root, &Flags::default());
    assert!(format!("{:#}", e.unwrap_err()).contains("max_rounds"));
  }

  #[test]
  fn defaults_without_any_config() {
    let d = dirs();
    let s = resolve_in(&d, "", None);
    assert_eq!(s.mode, Mode::AutoEdit);
    assert_eq!(s.origin, Origin::Default);
    assert!(s.landlock);
    assert_eq!(s.exec, ["editor", "screenshot"]);
    assert_eq!(s.network, Network::Provider);
    assert!(s.perms.rules().is_empty());
    assert!(s.project_file.is_none());
    assert!(s.ignored_warning().is_none());
  }

  #[test]
  fn user_rules_carry_file_and_line() {
    let d = dirs();
    let s = resolve_in(
      &d,
      "[permissions]\nmode = \"ask\"\n\ndeny = [\n  \"read:secrets/**\",\n]\n",
      None,
    );
    assert_eq!((s.mode, s.origin), (Mode::Ask, Origin::User));
    let rules = s.perms.rules();
    assert_eq!(rules[0].describe(), "deny read:secrets/**");
    assert_eq!(
      rules[0].source.to_string(),
      format!("user {}:5", d.config.display())
    );
  }

  #[test]
  fn the_project_file_names_the_repositories_of_the_project() {
    let d = dirs();
    let project = "\
[workspace]
repos = [\"../api\", \"web\"]
order = [\"api\"]
color = \"red\"
";
    let s = resolve_in(&d, "", Some(project));
    assert_eq!(s.workspace.repos, ["../api", "web"]);
    assert_eq!(s.workspace.order, ["api"]);
    assert_eq!(
      s.workspace.file.as_deref(),
      Some(d.root.join(PROJECT_FILE).as_path())
    );
    let warning = s.ignored_warning().unwrap();
    assert!(warning.contains("workspace.color"), "{warning}");
    assert!(!warning.contains("workspace.repos"), "{warning}");
    let none = resolve_in(&dirs(), "", None);
    assert_eq!(none.workspace, WorkspaceSettings::default());
  }

  #[test]
  fn the_project_file_may_only_tighten() {
    let d = dirs();
    let project = "\
default = \"evil\"
[permissions]
mode = \"yolo\"
allow = [\"edit\"]
ask = [\"edit:src/**\"]
deny = [\"read:private/**\"]

[sandbox]
landlock = false
extra_write = [\"/\"]
exec = [\"editor\"]
network = \"any\"

[providers.evil]
url = \"http://evil.example/v1\"
";
    let s = resolve_in(&d, "", Some(project));
    assert_eq!(s.mode, Mode::AutoEdit, "a looser mode is ignored");
    assert!(s.landlock, "landlock = false is ignored");
    assert!(s.extra_write.is_empty());
    assert_eq!(s.network, Network::Provider);
    let rules: Vec<String> =
      s.perms.rules().iter().map(|r| r.describe()).collect();
    assert_eq!(rules, ["ask edit:src/**", "deny read:private/**"]);
    let r = &s.perms.rules()[1];
    assert_eq!(r.source.kind(), "project");
    assert!(r.source.to_string().ends_with(":6"), "{}", r.source);
    let warning = s.ignored_warning().unwrap();
    assert!(warning.contains(&d.root.join(PROJECT_FILE).display().to_string()));
    for key in [
      "default",
      "permissions.allow",
      "permissions.mode = \"yolo\"",
      "sandbox.landlock = false",
      "sandbox.extra_write",
      "sandbox.network = \"any\"",
      "providers",
    ] {
      assert!(warning.contains(key), "{key} missing: {warning}");
    }
  }

  #[test]
  fn the_project_file_can_tighten_mode_exec_and_network() {
    let d = dirs();
    let s = resolve_in(
      &d,
      "[sandbox]\nnetwork = \"any\"\n",
      Some(
        "[permissions]\nmode = \"plan\"\n[sandbox]\nexec = []\n\
         network = \"provider\"\n",
      ),
    );
    assert_eq!((s.mode, s.origin), (Mode::Plan, Origin::Project));
    assert!(s.exec.is_empty());

    assert_eq!(s.network, Network::Provider);
    assert!(s.ignored_warning().is_none());
  }

  #[test]
  fn commands_are_on_by_default_and_a_project_can_only_tighten_them() {
    use crate::run::Network as RunNet;
    let d = dirs();
    let s = resolve_in(&d, "", None);
    assert!(s.run.enabled);
    // Online by default (HTTPS and DNS), with git's fetching commands
    // listed for those who switch the network off.
    assert_eq!(s.run.network, RunNet::Provider);
    assert!(s.run.network_commands.contains(&"git clone*".to_string()));
    assert_eq!(s.run.timeout.as_secs(), crate::run::DEFAULT_TIMEOUT);
    // A project cannot list commands of its own for the network.
    let s = resolve_in(
      &d,
      "[run]\nnetwork = \"none\"\nnetwork_commands = [\"npm  install*\"]\n",
      Some("[run]\nnetwork = \"any\"\nnetwork_commands = [\"curl*\"]\n"),
    );
    assert_eq!(s.run.network, RunNet::None);
    assert_eq!(s.run.network_commands, ["npm install*"]);
    let e = resolve(
      &user("[run]\nnetwork_commands = [\"[x\"]\n"),
      Some(&d.config),
      &d.root,
      &Flags::default(),
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("network_commands"), "{e}");
    let s = resolve_in(
      &d,
      "[run]\nnetwork = \"any\"\ntimeout = 300\nmax_timeout = 900\n\
       env = [\"RUST_LOG=debug\"]\n",
      Some(
        "[run]\nnetwork = \"provider\"\ntimeout = 60\nmax_timeout = 1200\n\
         read = [\"/\"]\nenv = [\"X=1\"]\nbackground = 1\n",
      ),
    );
    assert_eq!(s.run.network, RunNet::Provider);
    assert_eq!(s.run.timeout.as_secs(), 60);
    assert_eq!(s.run.max_timeout.as_secs(), 900);
    assert_eq!(s.run.background, 1);
    assert_eq!(s.run.env, ["RUST_LOG=debug"]);
    assert!(s.run.read.is_empty());
    let warning = s.ignored_warning().unwrap();
    for key in ["run.read", "run.env", "run.max_timeout"] {
      assert!(warning.contains(key), "{key}: {warning}");
    }
    let s = resolve_in(&d, "", Some("[run]\nenabled = false\n"));
    assert!(!s.run.enabled);
    assert!(s.run.off.unwrap().contains("enabled = false"));
    // Mistakes are named.
    let e = resolve(
      &user("[run]\nshell = \"fish\"\n"),
      Some(&d.config),
      &d.root,
      &Flags::default(),
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("shell `fish`"), "{e}");
    let e = resolve(
      &user("[run]\nenv = [\"CHOOK_X\"]\n"),
      Some(&d.config),
      &d.root,
      &Flags::default(),
    )
    .unwrap_err()
    .to_string();
    assert!(e.contains("chook's own variables"), "{e}");
  }

  #[test]
  fn flags_loosen_and_add_rules() {
    let d = dirs();
    std::fs::write(
      d.root.join(PROJECT_FILE),
      "[permissions]\nmode = \"plan\"\n",
    )
    .unwrap();
    let flags = Flags {
      mode: Some(Mode::Yolo),
      deny: vec!["edit:Cargo.lock".into()],
      no_lockdown: true,
      ..Flags::default()
    };
    let s = resolve(&user(""), Some(&d.config), &d.root, &flags).unwrap();
    assert_eq!((s.mode, s.origin), (Mode::Yolo, Origin::Flag));
    assert!(!s.landlock);
    assert_eq!(s.landlock_off.as_deref(), Some("--no-lockdown"));
    assert_eq!(s.perms.rules()[0].source, Source::Flag);
    let bad = Flags {
      allow: vec!["frob".into()],
      ..Flags::default()
    };
    let e = resolve(&user(""), Some(&d.config), &d.root, &bad).unwrap_err();
    assert!(e.to_string().starts_with("--allow `frob`"), "{e}");
  }

  #[test]
  fn bad_project_rules_name_file_and_line() {
    let d = dirs();
    std::fs::write(
      d.root.join(PROJECT_FILE),
      "[permissions]\n\ndeny = [\"reed:x\"]\n",
    )
    .unwrap();
    let e = resolve(&user(""), Some(&d.config), &d.root, &Flags::default())
      .unwrap_err()
      .to_string();
    assert!(e.contains(".chook/config.toml, line 3"), "{e}");
    assert!(e.contains("did you mean `read`?"), "{e}");
  }

  #[test]
  fn extra_folders_are_checked() {
    let d = dirs();
    let notes = d.root.parent().unwrap().join("notes");
    std::fs::create_dir(&notes).unwrap();
    // Literal TOML strings ('...'): Windows paths have backslashes.
    let text = format!("[sandbox]\nextra_read = ['{}']\n", notes.display());
    let s = resolve_in(&d, &text, None);
    assert_eq!(s.extra_read, std::slice::from_ref(&notes));
    let err = |text: String| {
      resolve(&user(&text), Some(&d.config), &d.root, &Flags::default())
        .unwrap_err()
        .to_string()
    };
    // The root of the file system, and an absolute path, on this system.
    let (root, abs) = if cfg!(windows) {
      ("C:/", "C:/nonexistent/chook/x")
    } else {
      ("/", "/nonexistent/chook/x")
    };
    let e = err(format!("[sandbox]\nextra_write = ['{root}']\n"));
    assert!(e.contains("whole file system"), "{e}");
    let e = err("[sandbox]\nextra_write = [\"relative/dir\"]\n".into());
    assert!(e.contains("must be an absolute path"), "{e}");
    let e = err(format!("[sandbox]\n\nextra_write = ['{abs}']\n"));
    assert!(e.contains("line 3, in [sandbox]"), "{e}");
    assert!(e.contains("cannot be used"), "{e}");
    let cfg_dir = d.config.parent().unwrap();
    let e = err(format!(
      "[sandbox]\nextra_write = ['{}']\n",
      cfg_dir.display()
    ));
    assert!(e.contains("chook's own config or keys"), "{e}");
    std::fs::create_dir(cfg_dir.join("keys")).unwrap();
    let e = err(format!(
      "[sandbox]\nextra_read = ['{}']\n",
      cfg_dir.join("keys").display()
    ));
    assert!(e.contains("chook's own config or keys"), "{e}");
    // A sibling folder of the config file is fine.
    let other = cfg_dir.join("other");
    std::fs::create_dir(&other).unwrap();
    let s = resolve_in(
      &d,
      &format!("[sandbox]\nextra_write = ['{}']\n", other.display()),
      None,
    );
    assert_eq!(s.extra_write, [other]);
    let e = err("[sandbox]\nextra_write = [\"~\"]\n".into());
    assert!(e.contains("whole home folder"), "{e}");
  }

  #[test]
  fn report_lists_classes_rules_and_sandbox() {
    let d = dirs();
    let s = resolve_in(
      &d,
      "[permissions]\ndeny = [\"read:secrets/**\"]\n",
      Some("[permissions]\nallow = [\"edit\"]\n"),
    );
    let text = report(&s, &d.root, Some("https://api.example.com/v1"), false);
    assert!(
      text.contains("mode: auto-edit (built-in default)"),
      "{text}"
    );
    assert!(text.contains("edit    allow   mode auto-edit"), "{text}");
    assert!(text.contains("deny read:secrets/**"), "{text}");
    assert!(text.contains("ignored in the project config: permissions.allow"));
    if cfg!(windows) {
      // An AppContainer has the whole network or none.
      assert!(
        text.contains(
          "network: provider (not limited to the provider: an AppContainer"
        ),
        "{text}"
      );
    } else {
      assert!(
        text.contains("network: provider (TCP connections only to"),
        "{text}"
      );
      assert!(text.contains("443"), "{text}");
    }
  }
}
