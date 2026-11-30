//! Permissions: what the model may do without asking, what needs a yes,
//! and what is never allowed.
//!
//! Every tool call belongs to a *class* ([`Class`]): `read`, `write`,
//! `edit`, `delete`, `spawn`, `merge`, `helpers` (deleting helpers'
//! workspaces), `run` (the model's commands),
//! `exec` (programs started on the user's behalf, such as the editor),
//! `memory` (the persistent memory's tools), `mcp` (the tools of MCP
//! servers) and `web` (fetching pages and searching the web, by domain).
//! A call that touches several paths (`move_file`) is decided for each
//! of them, and the strictest answer counts.
//! The session's *mode* ([`Mode`]) gives every class a default policy
//! (allow, ask or deny); *rules* override it for a whole class or for
//! paths matching a glob.
//!
//! A rule is written `"<class>"` or `"<class>:<glob>"` and sits in one of
//! the lists `allow`, `ask` or `deny`. Path globs are relative to the
//! project folder (`src/**`), or absolute (`/srv/data/**`, `~/notes/**`)
//! for the extra folders of `[sandbox]`. `*` and `?` stay within one path
//! component, `**` spans any number of them, and a glob also covers
//! everything below a folder it matches. Globs are always matched against
//! the canonical path the sandbox resolved (links followed), never against
//! what the model wrote. For `spawn` and `merge` the glob is matched
//! against the helper's name, for `helpers` against `drop` (a workspace
//! that holds nothing unmerged) or `discard` (one with unmerged changes),
//! for `exec` against the program (`editor`),
//! for `memory` against `read` or `write` (what the memory tool does),
//! for `web` against the host of the address (`*.github.com` also covers
//! `github.com`) or, for a search, the word `search`,
//! for `mcp` against `<server>:<tool>` (a glob without `:` names servers:
//! `mcp:github` is every tool of `github`),
//! for `run` against the command line, normalized (see
//! [`crate::run::cmdline`]): there `*` matches anything, spaces and `/`
//! included, and a line of several commands is decided command by command
//! (see [`crate::run::decide`]).
//!
//! How a call is decided ([`Permissions::decide`]):
//!
//! 1. A matching `deny` rule from any source refuses it.
//! 2. Otherwise the first layer with a matching rule decides, in this
//!    order: rules given as flags, rules from this session (an `s` at a
//!    prompt, the `/permissions` dialog), then the config files (user and
//!    project together). Within a layer `ask` beats `allow`.
//! 3. Otherwise the mode's default applies (see [`Mode::default_policy`]).
//!
//! So a session or flag rule can loosen an `ask` from a config file (that
//! is what answering `s` does), but nothing loosens a `deny`.

use std::fmt;
use std::path::{Path, PathBuf};

use clap::ValueEnum;
use globset::{GlobBuilder, GlobMatcher};
use serde::Deserialize;

/// Longest rule accepted, in bytes.
const RULE_MAX: usize = 1024;

/// What a tool call does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Class {
  /// `read_file`, `list_files`, `search`.
  Read,
  /// `write_file`, `create_dir`, and the new path of `move_file`.
  Write,
  /// `edit_file`, `multi_edit`, and the old path of `move_file`.
  Edit,
  /// `delete_file`, and a file that `move_file` replaces.
  Delete,
  /// `spawn_agent`.
  Spawn,
  /// `request_merge`.
  Merge,
  /// `drop_agent`, `cleanup_agents`: deleting helpers' workspaces, by
  /// [`HELPERS_DROP`] (nothing unmerged is lost) or [`HELPERS_DISCARD`]
  /// (unmerged changes go with it).
  Helpers,
  /// `run_command`: the model's commands, in the runner's sandbox.
  Run,
  /// Programs the supervisor starts on the user's behalf (the editor).
  Exec,
  /// The memory tools: `recall` and `memory_get` read, `remember`,
  /// `link_memories`, `forget_memory` and `supersede_memory` write.
  Memory,
  /// The tools of MCP servers, by `<server>:<tool>`.
  Mcp,
  /// `web_fetch` by the host it fetches from, and `web_search` (the
  /// name [`WEB_SEARCH`]).
  Web,
}

/// What a `memory` rule's glob is matched against.
pub const MEMORY_READ: &str = "read";
pub const MEMORY_WRITE: &str = "write";
/// What a `web` rule's glob is matched against for a search.
pub const WEB_SEARCH: &str = "search";
/// What a `helpers` rule's glob is matched against: deleting a workspace
/// whose work is merged or that changed nothing, and deleting one whose
/// changes were never merged.
pub const HELPERS_DROP: &str = "drop";
pub const HELPERS_DISCARD: &str = "discard";
/// Days chook keeps the copy of unmerged work it deleted without asking
/// (`helpers:discard` allowed, as in `yolo` mode).
pub const DISCARD_KEEP_DAYS: u64 = 14;

impl Class {
  pub const ALL: [Class; 12] = [
    Class::Read,
    Class::Write,
    Class::Edit,
    Class::Delete,
    Class::Spawn,
    Class::Merge,
    Class::Helpers,
    Class::Run,
    Class::Exec,
    Class::Memory,
    Class::Mcp,
    Class::Web,
  ];

  pub fn name(self) -> &'static str {
    match self {
      Class::Read => "read",
      Class::Write => "write",
      Class::Edit => "edit",
      Class::Delete => "delete",
      Class::Spawn => "spawn",
      Class::Merge => "merge",
      Class::Helpers => "helpers",
      Class::Run => "run",
      Class::Exec => "exec",
      Class::Memory => "memory",
      Class::Mcp => "mcp",
      Class::Web => "web",
    }
  }

  pub fn parse(name: &str) -> Option<Class> {
    // `net` was reserved for the web before there was a web tool.
    if name == "net" {
      return Some(Class::Web);
    }
    Class::ALL.into_iter().find(|c| c.name() == name)
  }

  /// The class of a tool; `None` for tools that need no permission
  /// (`agent_status`, `wait_agents`, `agent_diff`).
  pub fn of_tool(tool: &str) -> Option<Class> {
    match tool {
      "read_file" | "list_files" | "search" => Some(Class::Read),
      "write_file" | "create_dir" => Some(Class::Write),
      "edit_file" | "multi_edit" => Some(Class::Edit),
      "delete_file" => Some(Class::Delete),
      // Also decided for its new path (see the sandbox's plan).
      "move_file" => Some(Class::Edit),
      "spawn_agent" | "message_agent" => Some(Class::Spawn),
      "request_merge" => Some(Class::Merge),
      "drop_agent" | "cleanup_agents" => Some(Class::Helpers),
      "run_command" => Some(Class::Run),
      name if crate::memory::tools::is_memory_tool(name) => Some(Class::Memory),
      name if crate::mcp::is_tool(name) => Some(Class::Mcp),
      name if crate::web::is_tool(name) => Some(Class::Web),
      _ => None,
    }
  }

  /// True when the class's globs are paths (otherwise names).
  pub fn has_paths(self) -> bool {
    matches!(
      self,
      Class::Read | Class::Write | Class::Edit | Class::Delete
    )
  }

  /// What the class covers, for help texts.
  pub fn about(self) -> &'static str {
    match self {
      Class::Read => "read_file, list_files, search",
      Class::Write => "write_file, create_dir, the new path of move_file",
      Class::Edit => "edit_file, multi_edit, the old path of move_file",
      Class::Delete => "delete_file, a file move_file replaces",
      Class::Spawn => "spawn_agent, message_agent (helper agents)",
      Class::Merge => "request_merge (merging a helper's work)",
      Class::Helpers => {
        "drop_agent, cleanup_agents (helpers:drop, helpers:discard)"
      }
      Class::Run => "run_command (the model's commands, in a sandbox)",
      Class::Exec => "programs chook starts for you (the editor)",
      Class::Memory => "the memory tools (memory:read, memory:write)",
      Class::Mcp => "the tools of MCP servers (mcp:<server>:<tool>)",
      Class::Web => {
        "web_fetch by domain (web:docs.rs), web_search (web:search)"
      }
    }
  }
}

impl fmt::Display for Class {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(self.name())
  }
}

/// What happens to a call.
#[derive(
  Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Policy {
  Allow,
  Ask,
  Deny,
}

impl Policy {
  pub const ALL: [Policy; 3] = [Policy::Allow, Policy::Ask, Policy::Deny];

  pub fn name(self) -> &'static str {
    match self {
      Policy::Allow => "allow",
      Policy::Ask => "ask",
      Policy::Deny => "deny",
    }
  }

  pub fn parse(name: &str) -> Option<Policy> {
    Policy::ALL.into_iter().find(|p| p.name() == name)
  }
}

impl fmt::Display for Policy {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(self.name())
  }
}

/// How much the model may do without asking.
#[derive(
  Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Deserialize, ValueEnum,
)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
  /// No tools are sent: a plain chat.
  Chat,
  /// Read-only: list, read and search.
  Plan,
  /// Reads inside the project are free; every change asks.
  Ask,
  /// Changes inside the project apply without asking; helpers and
  /// merges still ask.
  #[default]
  AutoEdit,
  /// Everything without asking (the sandbox still applies).
  Yolo,
}

impl Mode {
  pub const ALL: [Mode; 5] = [
    Mode::Chat,
    Mode::Plan,
    Mode::Ask,
    Mode::AutoEdit,
    Mode::Yolo,
  ];

  pub fn name(self) -> &'static str {
    match self {
      Mode::Chat => "chat",
      Mode::Plan => "plan",
      Mode::Ask => "ask",
      Mode::AutoEdit => "auto-edit",
      Mode::Yolo => "yolo",
    }
  }

  pub fn parse(name: &str) -> Option<Mode> {
    let name = name.trim().to_ascii_lowercase().replace('_', "-");
    match name.as_str() {
      "autoedit" | "auto" => Some(Mode::AutoEdit),
      other => Mode::ALL.into_iter().find(|m| m.name() == other),
    }
  }

  /// One line about the mode.
  pub fn about(self) -> &'static str {
    match self {
      Mode::Chat => "no file tools, a plain chat",
      Mode::Plan => "read-only: list, read and search",
      Mode::Ask => "reads are free, every change asks",
      Mode::AutoEdit => {
        "changes inside the folder apply without asking; helpers ask"
      }
      Mode::Yolo => "everything without asking (the sandbox still applies)",
    }
  }

  /// 0 for the strictest mode.
  fn rank(self) -> u8 {
    match self {
      Mode::Chat => 0,
      Mode::Plan => 1,
      Mode::Ask => 2,
      Mode::AutoEdit => 3,
      Mode::Yolo => 4,
    }
  }

  /// True when `self` allows less than `other`.
  pub fn tighter_than(self, other: Mode) -> bool {
    self.rank() < other.rank()
  }

  /// The next mode for Shift+Tab: towards stricter modes first, so one
  /// stray key press never makes the session more permissive; after
  /// `chat` comes `yolo`, then `auto-edit` again.
  pub fn next(self) -> Mode {
    match self {
      Mode::AutoEdit => Mode::Ask,
      Mode::Ask => Mode::Plan,
      Mode::Plan => Mode::Chat,
      Mode::Chat => Mode::Yolo,
      Mode::Yolo => Mode::AutoEdit,
    }
  }

  /// The policy for `class` when no rule matches. `outside` is true for
  /// paths in an extra folder of `[sandbox]` rather than the project. For
  /// `memory` this is the policy for reading; see
  /// [`Mode::memory_write_policy`] for changes.
  pub fn default_policy(self, class: Class, outside: bool) -> Policy {
    use Policy::{Allow, Ask, Deny};
    match (self, class) {
      // The user's own actions (Ctrl+G) are never the model's.
      (_, Class::Exec) => Allow,
      (Mode::Chat, _) => Deny,
      // The memory never touches the project's files.
      (_, Class::Memory) => Allow,
      // Deleting a helper's workspace that holds nothing unmerged loses
      // nothing (see [`Mode::helpers_discard_policy`] for the rest); plan
      // mode changes nothing.
      (Mode::Plan, Class::Helpers) => Deny,
      (_, Class::Helpers) => Allow,
      (Mode::Yolo, _) => Allow,
      // Every new site asks, also in plan mode (reading the web changes
      // nothing here, but the address leaves the computer).
      (_, Class::Web) => Ask,
      (Mode::Plan, Class::Read) => Allow,
      (Mode::Plan, _) => Deny,
      (Mode::Ask, Class::Read) if outside => Ask,
      (Mode::Ask, Class::Read) => Allow,
      (Mode::Ask, _) => Ask,
      (Mode::AutoEdit, Class::Read) => Allow,
      // Deleting is the one change that asks inside the project too.
      (Mode::AutoEdit, Class::Delete) => Ask,
      (Mode::AutoEdit, Class::Write | Class::Edit) if outside => Ask,
      (Mode::AutoEdit, Class::Write | Class::Edit) => Allow,
      (Mode::AutoEdit, _) => Ask,
    }
  }

  /// The policy for a call of an MCP tool when no rule matches:
  /// `read_only` is a tool the server marks read-only (and whose marks
  /// chook believes). Such tools run without asking in `auto-edit` and
  /// ask in `plan`; every other tool asks, except in `yolo`, and is not
  /// offered in `plan` and `chat`.
  pub fn mcp_policy(self, read_only: bool) -> Policy {
    match (self, read_only) {
      (Mode::Chat, _) => Policy::Deny,
      (Mode::Plan, true) => Policy::Ask,
      (Mode::Plan, false) => Policy::Deny,
      (Mode::Ask, _) => Policy::Ask,
      (Mode::AutoEdit, true) => Policy::Allow,
      (Mode::AutoEdit, false) => Policy::Ask,
      (Mode::Yolo, _) => Policy::Allow,
    }
  }

  /// The policy for changing the memory when no rule matches: refused in
  /// `chat` and in the read-only `plan`, allowed otherwise. Saving a
  /// memory never changes a file, so `ask` mode does not ask for it; an
  /// `ask = ["memory:write"]` rule does.
  pub fn memory_write_policy(self) -> Policy {
    match self {
      Mode::Chat | Mode::Plan => Policy::Deny,
      _ => Policy::Allow,
    }
  }

  /// The policy for deleting a helper's workspace with changes that were
  /// never merged, when no rule matches: it asks in `ask` and
  /// `auto-edit`, since the work would be lost. `yolo` goes ahead: the
  /// user chose not to be asked, and chook keeps a copy of the work for
  /// [`DISCARD_KEEP_DAYS`] days whenever it deletes unmerged work
  /// without asking (see [`crate::hygiene`]). An `allow =
  /// ["helpers:discard"]` rule (or `s` at the question) lets it go
  /// without asking in the other modes too.
  pub fn helpers_discard_policy(self) -> Policy {
    match self {
      Mode::Chat | Mode::Plan => Policy::Deny,
      Mode::Yolo => Policy::Allow,
      _ => Policy::Ask,
    }
  }

  /// The policy for a web search when no rule matches: allowed in every
  /// mode with tools. The search service is the user's own choice in
  /// their config (or the provider, which sees the conversation anyway);
  /// `ask = ["web:search"]` asks before each search.
  pub fn web_search_policy(self) -> Policy {
    match self {
      Mode::Chat => Policy::Deny,
      _ => Policy::Allow,
    }
  }
}

impl fmt::Display for Mode {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(self.name())
  }
}

/// Where the session's mode came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
  /// Nothing chose one: `auto-edit`.
  Default,
  /// `[permissions] mode` in the user config.
  User,
  /// `[permissions] mode` in the project's `.chook/config.toml`.
  Project,
  /// `--mode`, `--read-only`, `--yes` or `--chat`.
  Flag,
  /// Shift+Tab, `/mode` or `/agent` in this session.
  Session,
}

impl Origin {
  pub fn describe(self) -> &'static str {
    match self {
      Origin::Default => "built-in default",
      Origin::User => "user config",
      Origin::Project => "project config",
      Origin::Flag => "command line",
      Origin::Session => "set in this session",
    }
  }
}

/// Where a rule came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
  /// The user config file, with the line of the rule.
  User { file: PathBuf, line: Option<usize> },
  /// The project's `.chook/config.toml`.
  Project { file: PathBuf, line: Option<usize> },
  /// An answer at a prompt or the `/permissions` dialog.
  Session,
  /// `--allow`, `--ask` or `--deny`.
  Flag,
}

impl Source {
  /// `user`, `project`, `session` or `flag`.
  pub fn kind(&self) -> &'static str {
    match self {
      Source::User { .. } => "user",
      Source::Project { .. } => "project",
      Source::Session => "session",
      Source::Flag => "flag",
    }
  }

  /// 0 for flags, 1 for this session, 2 for the config files.
  pub fn layer(&self) -> usize {
    match self {
      Source::Flag => 0,
      Source::Session => 1,
      Source::User { .. } | Source::Project { .. } => 2,
    }
  }
}

impl fmt::Display for Source {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    match self {
      Source::User { file, line } | Source::Project { file, line } => {
        write!(f, "{} {}", self.kind(), file.display())?;
        if let Some(line) = line {
          write!(f, ":{line}")?;
        }
        Ok(())
      }
      Source::Session => f.write_str("session"),
      Source::Flag => f.write_str("flag"),
    }
  }
}

/// A compiled glob of a rule.
#[derive(Debug, Clone)]
enum Pattern {
  /// Relative to the project folder.
  Relative(GlobMatcher),
  /// An absolute path glob (also `~/...`), already expanded.
  Absolute(GlobMatcher),
  /// A helper or program name.
  Name(GlobMatcher),
  /// A command line (normalized).
  Command(GlobMatcher),
}

/// One `allow`, `ask` or `deny` entry.
#[derive(Debug, Clone)]
pub struct Rule {
  pub policy: Policy,
  pub class: Class,
  /// The glob as written, if any.
  pub glob: Option<String>,
  pattern: Option<Pattern>,
  pub source: Source,
}

impl Rule {
  /// `edit:src/**` or `spawn`, as written in a config file.
  pub fn text(&self) -> String {
    match &self.glob {
      Some(glob) => format!("{}:{glob}", self.class),
      None => self.class.to_string(),
    }
  }

  /// `deny read:secrets/**`.
  pub fn describe(&self) -> String {
    format!("{} {}", self.policy, self.text())
  }

  /// How the rule looks in a config file: `allow = ["edit:src/main.rs"]`.
  pub fn as_toml(&self) -> String {
    format!(
      "{} = [{}]",
      self.policy,
      toml_edit::Value::from(self.text()).to_string().trim()
    )
  }

  /// True when the rule has no glob and so covers the whole class.
  pub fn class_wide(&self) -> bool {
    self.pattern.is_none()
  }

  /// True when the rule covers `class` on `subject`.
  pub fn applies(&self, class: Class, subject: &Subject) -> bool {
    self.matches(class, subject)
  }

  /// `run` or `run:*`: a rule for every command.
  pub fn every_command(&self) -> bool {
    self.class_wide() || self.glob.as_deref().map(str::trim) == Some("*")
  }

  fn matches(&self, class: Class, subject: &Subject) -> bool {
    if self.class != class {
      return false;
    }
    let Some(pattern) = &self.pattern else {
      return true;
    };
    match (pattern, subject) {
      (Pattern::Relative(m), Subject::Path { rel: Some(rel), .. }) => {
        matches_or_ancestor(m, rel)
      }
      (Pattern::Absolute(m), Subject::Path { abs, .. }) => {
        matches_or_ancestor(m, &slashed(abs))
      }
      // `merge:*@api` matches the repository part of a helper with
      // several repositories (`fix-x@api`); a glob without `@` matches the
      // helper's name only.
      (Pattern::Name(m), Subject::Mcp { name, .. }) => {
        // `mcp:github` is every tool of the server.
        if self.glob.as_deref().is_some_and(|g| g.contains(':')) {
          m.is_match(name)
        } else {
          m.is_match(name.split(':').next().unwrap_or(name))
        }
      }
      (Pattern::Command(m), Subject::Command(line)) => m.is_match(line),
      // `web:*` is every site, never searching (`web:search`), and
      // `*.github.com` covers `github.com` too.
      (Pattern::Name(m), Subject::Name(name)) if class == Class::Web => {
        let glob = self.glob.as_deref().unwrap_or("");
        if *name == WEB_SEARCH || glob == WEB_SEARCH {
          return *name == glob;
        }
        let name = name.to_ascii_lowercase();
        m.is_match(&name) || glob.strip_prefix("*.") == Some(name.as_str())
      }
      (Pattern::Name(m), Subject::Name(name)) => {
        let glob_has = self.glob.as_deref().is_some_and(|g| g.contains('@'));
        glob_has == name.contains('@') && m.is_match(name)
      }
      _ => false,
    }
  }
}

/// True when `m` matches `path` or one of the folders above it, so that
/// `secrets` covers `secrets/a/b.txt`.
fn matches_or_ancestor(m: &GlobMatcher, path: &str) -> bool {
  let mut current = path;
  loop {
    if m.is_match(current) {
      return true;
    }
    match current.rfind('/') {
      Some(0) if current.len() > 1 => current = "/",
      Some(i) if i > 0 => current = &current[..i],
      _ => return false,
    }
  }
}

/// A path as a `/`-separated string.
fn slashed(path: &Path) -> String {
  let text = path.to_string_lossy();
  if cfg!(windows) {
    // Canonical paths that keep the verbatim prefix `\\?\` (see paths.rs).
    let text = text.strip_prefix("\\\\?\\").unwrap_or(&text);
    text.replace('\\', "/")
  } else {
    text.into_owned()
  }
}

/// What a call touches.
#[derive(Debug, Clone, Copy)]
pub enum Subject<'a> {
  /// Nothing in particular (a whole class).
  None,
  /// A canonical path; `rel` is its path relative to the project folder
  /// (with `/`), or `None` when it lies in an extra folder.
  Path { rel: Option<&'a str>, abs: &'a Path },
  /// A helper or program name.
  Name(&'a str),
  /// An MCP tool: `<server>:<tool>`, and whether the server marks it
  /// read-only (for the mode's default).
  Mcp { name: &'a str, read_only: bool },
  /// A command line, normalized.
  Command(&'a str),
}

impl Subject<'_> {
  fn outside(&self) -> bool {
    matches!(self, Subject::Path { rel: None, .. })
  }
}

/// The outcome of [`Permissions::decide`], with the reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Verdict {
  pub policy: Policy,
  /// The rule that decided, e.g. `deny read:secrets/**`; `None` for the
  /// mode's default.
  pub rule: Option<String>,
  /// Where that rule came from (`user /home/me/.config/chook/config.toml:4`,
  /// `session`), or the mode and where it came from (`mode auto-edit
  /// (built-in default)`).
  pub source: String,
}

impl Verdict {
  /// `rule deny read:secrets/** (user ~/.config/chook/config.toml:4)` or
  /// `mode auto-edit (built-in default)`.
  pub fn why(&self) -> String {
    match &self.rule {
      Some(rule) => format!("rule `{rule}` ({})", self.source),
      None => self.source.clone(),
    }
  }
}

/// A rule that could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleError(pub String);

impl fmt::Display for RuleError {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(&self.0)
  }
}

impl std::error::Error for RuleError {}

/// Parses one rule (`"edit:src/**"`). `home` expands `~/`.
pub fn parse_rule(
  text: &str,
  policy: Policy,
  source: Source,
  home: Option<&Path>,
) -> Result<Rule, RuleError> {
  let err = |m: String| Err(RuleError(m));
  let text = text.trim();
  if text.is_empty() {
    return err(
      "the rule is empty; write \"<class>\" or \"<class>:<glob>\"".into(),
    );
  }
  if text.len() > RULE_MAX {
    return err(format!("the rule is longer than {RULE_MAX} bytes"));
  }
  if text.chars().any(char::is_control) {
    return err("the rule contains a control character".into());
  }
  let (class_name, glob) = match text.split_once(':') {
    Some((c, g)) => (c.trim(), Some(g.trim())),
    None => (text, None),
  };
  let Some(class) = Class::parse(class_name) else {
    let names = Class::ALL.map(Class::name);
    let hint = crate::config::closest(class_name, names)
      .map(|n| format!("did you mean `{n}`? "))
      .unwrap_or_default();
    return err(format!(
      "`{class_name}` is not a permission class; {hint}use one of {}",
      names.join(", ")
    ));
  };
  let Some(glob) = glob else {
    return Ok(Rule {
      policy,
      class,
      glob: None,
      pattern: None,
      source,
    });
  };
  if glob.is_empty() {
    return err(format!(
      "nothing after `{class_name}:`; write `{class_name}` for the whole \
       class"
    ));
  }
  let pattern = if class.has_paths() {
    path_pattern(glob, home)?
  } else if class == Class::Run {
    let normalized = crate::run::cmdline::normalize_glob(glob);
    let m = GlobBuilder::new(&normalized)
      .literal_separator(false)
      .backslash_escape(true)
      .build()
      .map_err(|e| RuleError(format!("bad pattern `{glob}`: {}", e.kind())))?
      .compile_matcher();
    return Ok(Rule {
      policy,
      class,
      glob: Some(glob.to_string()),
      pattern: Some(Pattern::Command(m)),
      source,
    });
  } else {
    if glob.contains('/') || glob.contains('\\') {
      return err(format!(
        "`{class_name}` rules match names, not paths (got `{glob}`)"
      ));
    }
    if class == Class::Mcp && glob.matches(':').count() > 1 {
      return err(format!(
        "`mcp` rules are `mcp`, `mcp:<server>` or `mcp:<server>:<tool>` (got \
         `mcp:{glob}`)"
      ));
    }
    // `<helper>@<repository>`, for helpers with several repositories.
    let repo_part = matches!(class, Class::Spawn | Class::Merge)
      && glob.matches('@').count() == 1
      && glob.split('@').all(|p| !p.is_empty());
    if glob.contains('@') && !repo_part {
      return err(format!(
        "`{class_name}:{glob}`: only spawn and merge rules take \
         `<helper>@<repository>`, with one `@`"
      ));
    }
    if class == Class::Helpers
      && !compile(glob, false)
        .is_ok_and(|m| m.is_match(HELPERS_DROP) || m.is_match(HELPERS_DISCARD))
    {
      return err(format!(
        "`helpers` rules are `helpers`, `helpers:drop` or `helpers:discard` \
         (got `helpers:{glob}`)"
      ));
    }
    if class == Class::Memory && ![MEMORY_READ, MEMORY_WRITE].contains(&glob) {
      return err(format!(
        "`memory` rules are `memory`, `memory:read` or `memory:write` (got \
         `memory:{glob}`)"
      ));
    }
    if class == Class::Web {
      // An IPv6 address is written without brackets: `2001:db8::1`.
      let ipv6 = glob.matches(':').count() >= 2
        && glob
          .chars()
          .all(|c| c.is_ascii_hexdigit() || ":.*".contains(c));
      if (glob.contains(':') && !ipv6)
        || glob.contains('@')
        || glob.contains(' ')
      {
        return err(format!(
          "`web` rules name a domain, such as `web:docs.rs` or \
           `web:*.github.com`, or `web:search` (got `web:{glob}`)"
        ));
      }
      return Ok(Rule {
        policy,
        class,
        glob: Some(glob.to_ascii_lowercase()),
        pattern: Some(Pattern::Name(compile(
          &glob.to_ascii_lowercase(),
          false,
        )?)),
        source,
      });
    }
    Pattern::Name(compile(glob, false)?)
  };
  Ok(Rule {
    policy,
    class,
    glob: Some(glob.to_string()),
    pattern: Some(pattern),
    source,
  })
}

fn compile(glob: &str, paths: bool) -> Result<GlobMatcher, RuleError> {
  GlobBuilder::new(glob)
    .literal_separator(paths)
    .build()
    .map(|g| g.compile_matcher())
    .map_err(|e| RuleError(format!("bad glob `{glob}`: {}", e.kind())))
}

/// True for `/x`, `C:/x`, `C:\x` and `\\server\x`.
fn is_absolute(glob: &str) -> bool {
  let b = glob.as_bytes();
  glob.starts_with('/')
    || (cfg!(windows)
      && (glob.starts_with("\\\\")
        || (b.len() > 2
          && b[0].is_ascii_alphabetic()
          && b[1] == b':'
          && (b[2] == b'/' || b[2] == b'\\'))))
}

fn path_pattern(glob: &str, home: Option<&Path>) -> Result<Pattern, RuleError> {
  let glob = if cfg!(windows) {
    glob.replace('\\', "/")
  } else {
    glob.to_string()
  };
  let expanded = if glob == "~" || glob.starts_with("~/") {
    let Some(home) = home else {
      return Err(RuleError(
        "`~` cannot be expanded: this system has no home folder".into(),
      ));
    };
    let home = crate::paths::canonical(home).unwrap_or(home.to_path_buf());
    let rest = glob.trim_start_matches('~').trim_start_matches('/');
    let mut text = slashed(&home);
    if !rest.is_empty() {
      text = format!("{}/{rest}", text.trim_end_matches('/'));
    }
    Some(text)
  } else if is_absolute(&glob) {
    Some(canonical_prefix(&glob))
  } else {
    None
  };
  match expanded {
    Some(abs) => Ok(Pattern::Absolute(compile(&abs, true)?)),
    None => {
      let rel = glob.strip_prefix("./").unwrap_or(&glob);
      if rel.split('/').any(|c| c == "..") {
        return Err(RuleError(format!(
          "`{glob}`: `..` is not allowed; path globs are relative to the \
           project folder, or absolute (`/...`, `~/...`)"
        )));
      }
      Ok(Pattern::Relative(compile(rel, true)?))
    }
  }
}

/// `glob` with its leading folders that contain no glob characters
/// replaced by their canonical form, so that `/home/me/x/**` still
/// matches when `/home` is a link.
fn canonical_prefix(glob: &str) -> String {
  let special = |c: char| "*?[]{}\\".contains(c);
  let parts: Vec<&str> = glob.split('/').collect();
  let literal = parts.iter().take_while(|p| !p.contains(special)).count();
  for n in (1..=literal).rev() {
    let prefix = parts[..n].join("/");
    let prefix = if prefix.is_empty() { "/" } else { &prefix };
    if let Ok(canonical) = crate::paths::canonical(prefix) {
      let mut out = slashed(&canonical);
      for rest in &parts[n..] {
        if !out.ends_with('/') {
          out.push('/');
        }
        out.push_str(rest);
      }
      return out;
    }
  }
  glob.to_string()
}

/// A rule from the own config of one folder of a session with several
/// (`<folder>/.chook/config.toml`), made to apply to that folder: its
/// relative path globs get the folder's name in front (`edit:src/**`
/// becomes `edit:api/src/**`), and a path class without a glob covers the
/// folder (`write` becomes `write:api`). Absolute globs and the classes
/// of names stay as they are.
pub fn rebase_rule(text: &str, folder: &str) -> String {
  let text = text.trim();
  let (class_name, glob) = match text.split_once(':') {
    Some((c, g)) => (c.trim(), Some(g.trim())),
    None => (text, None),
  };
  let Some(class) = Class::parse(class_name) else {
    return text.to_string();
  };
  if !class.has_paths() {
    return text.to_string();
  }
  let folder = escape_glob(folder);
  match glob {
    None => format!("{class_name}:{folder}"),
    Some(g) if g == "~" || g.starts_with("~/") || is_absolute(g) => {
      text.to_string()
    }
    Some(g) => {
      let g = g.strip_prefix("./").unwrap_or(g);
      format!("{class_name}:{folder}/{g}")
    }
  }
}

/// `text` with every glob character made literal (`[*]`).
pub fn escape_glob(text: &str) -> String {
  let mut out = String::with_capacity(text.len());
  for c in text.chars() {
    match c {
      '*' | '?' | '[' | ']' | '{' | '}' => {
        out.push('[');
        out.push(c);
        out.push(']');
      }
      '\\' if !cfg!(windows) => out.push_str("\\\\"),
      c => out.push(c),
    }
  }
  out
}

/// The glob for exactly this path: relative when it is inside the
/// project, else `~/...` below the home folder, else absolute.
pub fn exact_glob(
  rel: Option<&str>,
  abs: &Path,
  home: Option<&Path>,
) -> String {
  if let Some(rel) = rel {
    return escape_glob(rel);
  }
  if let Some(home) = home {
    let home = crate::paths::canonical(home).unwrap_or(home.to_path_buf());
    if let Ok(rest) = abs.strip_prefix(&home)
      && rest.components().next().is_some()
    {
      return format!("~/{}", escape_glob(&slashed(rest)));
    }
  }
  escape_glob(&slashed(abs))
}

/// The glob for this path anywhere, for a rule kept in the user config
/// (which applies to every project): `~/...` or absolute.
pub fn absolute_glob(abs: &Path, home: Option<&Path>) -> String {
  exact_glob(None, abs, home)
}

/// All rules of a session, by source.
#[derive(Debug, Clone, Default)]
pub struct Permissions {
  rules: Vec<Rule>,
}

impl Permissions {
  pub fn new(rules: Vec<Rule>) -> Permissions {
    Permissions { rules }
  }

  /// Every rule: flags, session, then the config files.
  pub fn rules(&self) -> Vec<&Rule> {
    let mut all: Vec<&Rule> = self.rules.iter().collect();
    all.sort_by_key(|r| r.source.layer());
    all
  }

  pub fn add(&mut self, rule: Rule) {
    let duplicate = self.rules.iter().any(|r| {
      r.source == rule.source
        && r.policy == rule.policy
        && r.class == rule.class
        && r.glob == rule.glob
    });
    if !duplicate {
      self.rules.push(rule);
    }
  }

  /// Removes the session rule whose [`Rule::describe`] is `text`.
  pub fn remove_session(&mut self, text: &str) -> bool {
    let before = self.rules.len();
    self
      .rules
      .retain(|r| !(r.source == Source::Session && r.describe() == text));
    self.rules.len() != before
  }

  /// The class-wide session rule for `class`, if any.
  pub fn session_class(&self, class: Class) -> Option<Policy> {
    self
      .rules
      .iter()
      .find(|r| {
        r.source == Source::Session && r.class == class && r.class_wide()
      })
      .map(|r| r.policy)
  }

  /// Sets (or with `None` removes) the class-wide session rule.
  pub fn set_session_class(&mut self, class: Class, policy: Option<Policy>) {
    self.rules.retain(|r| {
      !(r.source == Source::Session && r.class == class && r.class_wide())
    });
    if let Some(policy) = policy {
      self.rules.push(Rule {
        policy,
        class,
        glob: None,
        pattern: None,
        source: Source::Session,
      });
    }
  }

  /// Decides a call of `class` on `subject` in `mode` (see the module
  /// docs). `origin` is where the mode came from, for the reason.
  pub fn decide(
    &self,
    mode: Mode,
    origin: Origin,
    class: Class,
    subject: &Subject,
  ) -> Verdict {
    let matching: Vec<&Rule> = self
      .rules()
      .into_iter()
      .filter(|r| r.matches(class, subject))
      .collect();
    let verdict = |r: &Rule| Verdict {
      policy: r.policy,
      rule: Some(r.describe()),
      source: r.source.to_string(),
    };
    if let Some(r) = matching.iter().find(|r| r.policy == Policy::Deny) {
      return verdict(r);
    }
    for layer in 0..3 {
      let in_layer = || matching.iter().filter(|r| r.source.layer() == layer);
      if let Some(r) = in_layer().find(|r| r.policy == Policy::Ask) {
        return verdict(r);
      }
      if let Some(r) = in_layer().find(|r| r.policy == Policy::Allow) {
        return verdict(r);
      }
    }
    let policy = match (class, subject) {
      (Class::Memory, Subject::Name(MEMORY_WRITE)) => {
        mode.memory_write_policy()
      }
      (Class::Mcp, Subject::Mcp { read_only, .. }) => {
        mode.mcp_policy(*read_only)
      }
      (Class::Mcp, _) => mode.mcp_policy(false),
      (Class::Web, Subject::Name(WEB_SEARCH)) => mode.web_search_policy(),
      (Class::Helpers, Subject::Name(HELPERS_DISCARD)) => {
        mode.helpers_discard_policy()
      }
      _ => mode.default_policy(class, subject.outside()),
    };
    Verdict {
      policy,
      rule: None,
      source: format!("mode {mode} ({})", origin.describe()),
    }
  }

  /// Decides a call that touches several things at once (a helper with
  /// several repositories: its name and `<name>@<repo>` for each): the
  /// rules matching any of them are weighed together as in
  /// [`Permissions::decide`], so a deny for one repository refuses the
  /// whole call and an ask for one makes it ask.
  pub fn decide_any(
    &self,
    mode: Mode,
    origin: Origin,
    class: Class,
    subjects: &[Subject],
  ) -> Verdict {
    let matching: Vec<&Rule> = self
      .rules()
      .into_iter()
      .filter(|r| subjects.iter().any(|s| r.matches(class, s)))
      .collect();
    let verdict = |r: &Rule| Verdict {
      policy: r.policy,
      rule: Some(r.describe()),
      source: r.source.to_string(),
    };
    if let Some(r) = matching.iter().find(|r| r.policy == Policy::Deny) {
      return verdict(r);
    }
    for layer in 0..3 {
      let in_layer = || matching.iter().filter(|r| r.source.layer() == layer);
      if let Some(r) = in_layer().find(|r| r.policy == Policy::Ask) {
        return verdict(r);
      }
      if let Some(r) = in_layer().find(|r| r.policy == Policy::Allow) {
        return verdict(r);
      }
    }
    let first = subjects.first().copied().unwrap_or(Subject::None);
    self.decide(mode, origin, class, &first)
  }

  /// The policy for a call of `class` that no path or name rule matches.
  pub fn class_policy(
    &self,
    mode: Mode,
    origin: Origin,
    class: Class,
  ) -> Verdict {
    self.decide(mode, origin, class, &Subject::None)
  }

  /// Whether to offer the model the tools of `class` at all: not when the
  /// whole class is denied and no rule could allow a part of it.
  pub fn offered(&self, mode: Mode, origin: Origin, class: Class) -> bool {
    if self.class_policy(mode, origin, class).policy != Policy::Deny {
      return true;
    }
    self
      .rules
      .iter()
      .any(|r| r.class == class && !r.class_wide() && r.policy != Policy::Deny)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn rule(text: &str, policy: Policy, source: Source) -> Rule {
    parse_rule(text, policy, source, Some(Path::new("/home/u"))).unwrap()
  }

  fn user(line: usize) -> Source {
    Source::User {
      file: PathBuf::from("/c/config.toml"),
      line: Some(line),
    }
  }

  fn project() -> Source {
    Source::Project {
      file: PathBuf::from("/p/.chook/config.toml"),
      line: Some(1),
    }
  }

  fn path<'a>(rel: &'a str, abs: &'a Path) -> Subject<'a> {
    Subject::Path {
      rel: Some(rel),
      abs,
    }
  }

  fn decide(p: &Permissions, mode: Mode, class: Class, rel: &str) -> Verdict {
    let abs = PathBuf::from("/p").join(rel);
    p.decide(mode, Origin::Default, class, &path(rel, &abs))
  }

  #[test]
  fn rules_name_the_folders_of_a_project() {
    // In a session with several folders a path starts with the folder's
    // name, so a rule names its folder like `@repo` names a repository.
    let p = Permissions::new(vec![
      rule("edit:api/**", Policy::Allow, user(1)),
      rule("read:notes/private/**", Policy::Deny, user(2)),
      rule("write:web", Policy::Ask, user(3)),
    ]);
    let ask = Mode::Ask;
    assert_eq!(
      decide(&p, ask, Class::Edit, "api/src/x.rs").policy,
      Policy::Allow
    );
    assert_eq!(decide(&p, ask, Class::Edit, "web/x.rs").policy, Policy::Ask);
    assert_eq!(
      decide(&p, ask, Class::Read, "notes/private/a.md").policy,
      Policy::Deny
    );
    assert_eq!(
      decide(&p, ask, Class::Read, "notes/a.md").policy,
      Policy::Allow
    );
    let auto = Mode::AutoEdit;
    assert_eq!(
      decide(&p, auto, Class::Write, "web/new.html").policy,
      Policy::Ask
    );
    assert_eq!(
      decide(&p, auto, Class::Write, "api/new.rs").policy,
      Policy::Allow
    );
    // `api/**` does not reach a folder whose name only starts the same.
    assert_eq!(
      decide(&p, ask, Class::Edit, "api2/x.rs").policy,
      Policy::Ask
    );
  }

  #[test]
  fn a_folders_own_rules_apply_to_that_folder() {
    assert_eq!(rebase_rule("edit:src/**", "api"), "edit:api/src/**");
    assert_eq!(rebase_rule("read:./secrets", "api"), "read:api/secrets");
    assert_eq!(rebase_rule("write", "web"), "write:web");
    assert_eq!(rebase_rule("read:/srv/x/**", "api"), "read:/srv/x/**");
    assert_eq!(rebase_rule("read:~/x", "api"), "read:~/x");
    assert_eq!(rebase_rule("spawn", "api"), "spawn");
    assert_eq!(rebase_rule("merge:*@prod", "api"), "merge:*@prod");
    assert_eq!(rebase_rule("edit:x", "a[1]"), "edit:a[[]1[]]/x");
    let p = Permissions::new(vec![rule(
      &rebase_rule("write", "web"),
      Policy::Deny,
      project(),
    )]);
    let auto = Mode::AutoEdit;
    assert_eq!(
      decide(&p, auto, Class::Write, "web/a/b").policy,
      Policy::Deny
    );
    assert_eq!(
      decide(&p, auto, Class::Write, "api/a").policy,
      Policy::Allow
    );
  }

  #[test]
  fn rules_parse_with_and_without_globs() {
    let r = rule("edit:src/**", Policy::Allow, Source::Session);
    assert_eq!(r.class, Class::Edit);
    assert_eq!(r.glob.as_deref(), Some("src/**"));
    assert_eq!(r.text(), "edit:src/**");
    assert_eq!(r.describe(), "allow edit:src/**");
    assert_eq!(r.as_toml(), "allow = [\"edit:src/**\"]");
    let r = rule(" spawn ", Policy::Ask, Source::Flag);
    assert!(r.class_wide());
    assert_eq!(r.text(), "spawn");
    let r = rule("net", Policy::Deny, Source::Flag);
    assert_eq!(r.class, Class::Web);
  }

  #[test]
  fn bad_rules_say_why() {
    let e = |t: &str| {
      parse_rule(t, Policy::Allow, Source::Flag, None)
        .unwrap_err()
        .to_string()
    };
    assert!(e("").contains("empty"));
    assert!(
      e("reed:src").contains("did you mean `read`?"),
      "{}",
      e("reed")
    );
    assert!(
      e("frob").contains("use one of read, write"),
      "{}",
      e("frob")
    );
    assert!(e("edit:").contains("nothing after `edit:`"));
    assert!(e("edit:../x").contains("`..` is not allowed"));
    assert!(e("read:a/../../b").contains("`..` is not allowed"));
    assert!(e("edit:src/[").contains("bad glob"));
    assert!(e("spawn:a/b").contains("match names, not paths"));
    assert!(e("edit:a\nb").contains("control character"));
    assert!(e("read:~/x").contains("no home folder"));
    assert!(e(&format!("read:{}", "a".repeat(2000))).contains("longer"));
  }

  #[test]
  fn globs_match_root_relative_paths_and_folders() {
    let p = Permissions::new(vec![
      rule("read:secrets", Policy::Deny, user(1)),
      rule("edit:src/*.rs", Policy::Ask, user(2)),
      rule("write:docs/**/*.md", Policy::Deny, user(3)),
    ]);
    let m = Mode::Yolo;
    let d = |c, rel| decide(&p, m, c, rel).policy;
    // A folder rule covers everything below it.
    assert_eq!(d(Class::Read, "secrets"), Policy::Deny);
    assert_eq!(d(Class::Read, "secrets/a/b.txt"), Policy::Deny);
    assert_eq!(d(Class::Read, "secrets.txt"), Policy::Allow);
    assert_eq!(d(Class::Read, "x/secrets"), Policy::Allow);
    // `*` stays within a component.
    assert_eq!(d(Class::Edit, "src/main.rs"), Policy::Ask);
    assert_eq!(d(Class::Edit, "src/a/main.rs"), Policy::Allow);
    // `**` spans components, also none.
    assert_eq!(d(Class::Write, "docs/a.md"), Policy::Deny);
    assert_eq!(d(Class::Write, "docs/x/y/a.md"), Policy::Deny);
    assert_eq!(d(Class::Write, "docs/a.txt"), Policy::Allow);
    // Rules only apply to their class.
    assert_eq!(d(Class::Edit, "secrets/a"), Policy::Allow);
  }

  #[test]
  fn absolute_and_home_globs_match_absolute_paths() {
    let home = tempfile::tempdir().unwrap();
    let home_path = crate::paths::canonical(home.path()).unwrap();
    let notes = home_path.join("notes");
    std::fs::create_dir(&notes).unwrap();
    let r = parse_rule(
      "read:~/notes/private/**",
      Policy::Deny,
      user(1),
      Some(&home_path),
    )
    .unwrap();
    let abs_rule = parse_rule(
      &format!("write:{}/**", notes.display()),
      Policy::Ask,
      user(2),
      None,
    )
    .unwrap();
    let p = Permissions::new(vec![r, abs_rule]);
    let inside = notes.join("private/a.txt");
    let outside = Subject::Path {
      rel: None,
      abs: &inside,
    };
    let v = p.decide(Mode::Yolo, Origin::Default, Class::Read, &outside);
    assert_eq!(v.policy, Policy::Deny);
    let v = p.decide(Mode::Yolo, Origin::Default, Class::Write, &outside);
    assert_eq!(v.policy, Policy::Ask);
    let other = notes.join("public.txt");
    let s = Subject::Path {
      rel: None,
      abs: &other,
    };
    let v = p.decide(Mode::Yolo, Origin::Default, Class::Read, &s);
    assert_eq!(v.policy, Policy::Allow);
    // A relative rule never matches a path outside the project.
    let p = Permissions::new(vec![rule("read:**", Policy::Deny, user(1))]);
    let v = p.decide(Mode::Yolo, Origin::Default, Class::Read, &s);
    assert_eq!(v.policy, Policy::Allow);
  }

  #[cfg(unix)]
  #[test]
  fn absolute_globs_follow_links_in_their_literal_part() {
    let dir = tempfile::tempdir().unwrap();
    let real = crate::paths::canonical(dir.path()).unwrap().join("real");
    std::fs::create_dir(&real).unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    let r = parse_rule(
      &format!("read:{}/**", link.display()),
      Policy::Deny,
      user(1),
      None,
    )
    .unwrap();
    let p = Permissions::new(vec![r]);
    let target = real.join("f.txt");
    let s = Subject::Path {
      rel: None,
      abs: &target,
    };
    let v = p.decide(Mode::Yolo, Origin::Default, Class::Read, &s);
    assert_eq!(v.policy, Policy::Deny);
  }

  #[test]
  fn name_rules_match_helper_and_program_names() {
    let p = Permissions::new(vec![
      rule("spawn:docs-*", Policy::Allow, user(1)),
      rule("exec:editor", Policy::Deny, user(2)),
    ]);
    let m = Mode::AutoEdit;
    let o = Origin::Default;
    let v = p.decide(m, o, Class::Spawn, &Subject::Name("docs-fix"));
    assert_eq!(v.policy, Policy::Allow);
    let v = p.decide(m, o, Class::Spawn, &Subject::Name("code-fix"));
    assert_eq!(v.policy, Policy::Ask);
    let v = p.decide(m, o, Class::Exec, &Subject::Name("editor"));
    assert_eq!(v.policy, Policy::Deny);
  }

  #[test]
  fn web_rules_name_domains_and_searching() {
    let p = Permissions::new(vec![
      rule("web:docs.rs", Policy::Allow, user(1)),
      rule("web:*.GitHub.com", Policy::Allow, user(2)),
      rule("web:*.internal", Policy::Deny, user(3)),
      rule("web:ads.github.com", Policy::Deny, user(4)),
    ]);
    let o = Origin::Default;
    let site = |m: Mode, host: &str| {
      p.decide(m, o, Class::Web, &Subject::Name(host)).policy
    };
    let m = Mode::AutoEdit;
    assert_eq!(site(m, "docs.rs"), Policy::Allow);
    assert_eq!(site(m, "api.github.com"), Policy::Allow);
    // `*.github.com` covers the domain itself.
    assert_eq!(site(m, "github.com"), Policy::Allow);
    assert_eq!(site(m, "notgithub.com"), Policy::Ask);
    assert_eq!(site(m, "wiki.corp.internal"), Policy::Deny);
    assert_eq!(site(m, "ads.github.com"), Policy::Deny);
    assert_eq!(site(m, "example.org"), Policy::Ask);
    // A new site asks in every mode with tools but yolo, plan included.
    assert_eq!(site(Mode::Plan, "example.org"), Policy::Ask);
    assert_eq!(site(Mode::Ask, "example.org"), Policy::Ask);
    assert_eq!(site(Mode::Yolo, "example.org"), Policy::Allow);
    assert_eq!(site(Mode::Chat, "example.org"), Policy::Deny);
    assert_eq!(site(Mode::Yolo, "x.internal"), Policy::Deny);
    // Searching: allowed in every mode with tools, by default.
    let search = |p: &Permissions, m: Mode| {
      p.decide(m, o, Class::Web, &Subject::Name(WEB_SEARCH))
        .policy
    };
    assert_eq!(search(&p, Mode::Plan), Policy::Allow);
    assert_eq!(search(&p, Mode::Ask), Policy::Allow);
    assert_eq!(search(&p, Mode::Chat), Policy::Deny);
    // `web:*` is every site, not searching; `web` is both.
    let all = Permissions::new(vec![rule("web:*", Policy::Ask, user(1))]);
    assert_eq!(
      all
        .decide(Mode::Yolo, o, Class::Web, &Subject::Name("a.b"))
        .policy,
      Policy::Ask
    );
    assert_eq!(search(&all, Mode::Yolo), Policy::Allow);
    let no_search =
      Permissions::new(vec![rule("web:search", Policy::Deny, user(1))]);
    assert_eq!(search(&no_search, Mode::Yolo), Policy::Deny);
    assert_eq!(
      no_search
        .decide(Mode::Yolo, o, Class::Web, &Subject::Name("a.b"))
        .policy,
      Policy::Allow
    );
    let none = Permissions::new(vec![rule("web", Policy::Deny, user(1))]);
    assert_eq!(search(&none, Mode::Yolo), Policy::Deny);
    assert!(!none.offered(Mode::AutoEdit, o, Class::Web));
    // `net`, reserved before, is the same class.
    assert_eq!(
      rule("net:docs.rs", Policy::Allow, user(1)).class,
      Class::Web
    );
    assert_eq!(Class::of_tool("web_fetch"), Some(Class::Web));
    assert_eq!(Class::of_tool("web_search"), Some(Class::Web));
    // Lowercased as written in a config file.
    assert_eq!(
      rule("web:*.GitHub.com", Policy::Allow, user(1)).text(),
      "web:*.github.com"
    );
  }

  #[test]
  fn web_rules_are_checked() {
    let bad = |t: &str| {
      parse_rule(t, Policy::Allow, Source::Flag, None)
        .unwrap_err()
        .to_string()
    };
    assert!(bad("web:docs.rs:443").contains("name a domain"));
    assert!(bad("web:user@docs.rs").contains("only spawn and merge"));
    assert!(bad("web:docs.rs/serde").contains("not paths"));
    assert!(bad("web:https://docs.rs").contains("not paths"));
    assert!(
      parse_rule("web:2001:db8::1", Policy::Allow, Source::Flag, None).is_ok()
    );
  }

  #[test]
  fn deny_beats_ask_beats_allow_beats_the_mode() {
    let src = |p| rule("edit:src/**", p, user(1));
    let all = |p| rule("edit", p, user(2));
    let m = Mode::Ask;
    // Same layer: deny > ask > allow.
    let p = Permissions::new(vec![
      src(Policy::Allow),
      all(Policy::Ask),
      src(Policy::Deny),
    ]);
    let v = decide(&p, m, Class::Edit, "src/a.rs");
    assert_eq!(v.policy, Policy::Deny);
    assert_eq!(v.rule.as_deref(), Some("deny edit:src/**"));
    let p = Permissions::new(vec![src(Policy::Allow), all(Policy::Ask)]);
    assert_eq!(decide(&p, m, Class::Edit, "src/a.rs").policy, Policy::Ask);
    let p = Permissions::new(vec![src(Policy::Allow)]);
    assert_eq!(decide(&p, m, Class::Edit, "src/a.rs").policy, Policy::Allow);
    // No rule: the mode decides, and says so.
    let v = decide(&p, m, Class::Edit, "lib/a.rs");
    assert_eq!(v.policy, Policy::Ask);
    assert_eq!(v.rule, None);
    assert_eq!(v.source, "mode ask (built-in default)");
    // A deny from any layer wins over flags and session rules.
    let p = Permissions::new(vec![
      rule("edit", Policy::Allow, Source::Flag),
      rule("edit", Policy::Allow, Source::Session),
      src(Policy::Deny),
    ]);
    let v = decide(&p, Mode::Yolo, Class::Edit, "src/a.rs");
    assert_eq!(v.policy, Policy::Deny);
    assert_eq!(v.source, "user /c/config.toml:1");
  }

  #[test]
  fn session_and_flag_rules_loosen_an_ask_from_a_config_file() {
    let mut p = Permissions::new(vec![rule("edit", Policy::Ask, user(1))]);
    assert_eq!(
      decide(&p, Mode::Yolo, Class::Edit, "src/a.rs").policy,
      Policy::Ask
    );
    // What `s` at a prompt adds.
    p.add(rule("edit:src/a.rs", Policy::Allow, Source::Session));
    let v = decide(&p, Mode::Yolo, Class::Edit, "src/a.rs");
    assert_eq!(v.policy, Policy::Allow);
    assert_eq!(v.source, "session");
    assert_eq!(
      decide(&p, Mode::Yolo, Class::Edit, "src/b.rs").policy,
      Policy::Ask
    );
    // A flag rule beats a session rule.
    p.add(rule("edit:src/**", Policy::Ask, Source::Flag));
    assert_eq!(
      decide(&p, Mode::Yolo, Class::Edit, "src/a.rs").policy,
      Policy::Ask
    );
  }

  #[test]
  fn project_rules_tighten_alongside_user_rules() {
    // Same layer: a project ask beats a user allow, a user deny beats
    // a project ask.
    let p = Permissions::new(vec![
      rule("edit", Policy::Allow, user(1)),
      rule("edit:src/**", Policy::Ask, project()),
      rule("read:src/gen/**", Policy::Ask, project()),
      rule("read:src/gen", Policy::Deny, user(2)),
    ]);
    assert_eq!(
      decide(&p, Mode::AutoEdit, Class::Edit, "src/a.rs").policy,
      Policy::Ask
    );
    let v = decide(&p, Mode::AutoEdit, Class::Read, "src/gen/x.rs");
    assert_eq!(v.policy, Policy::Deny);
  }

  #[test]
  fn mode_defaults_per_class() {
    use Policy::{Allow as A, Ask as K, Deny as D};
    // read, write, edit, delete, spawn, merge, helpers (dropping),
    // run, exec, memory (reading), mcp (inside the project); web below.
    let table: [(Mode, [Policy; 11]); 5] = [
      (Mode::Chat, [D, D, D, D, D, D, D, D, A, D, D]),
      (Mode::Plan, [A, D, D, D, D, D, D, D, A, A, D]),
      (Mode::Ask, [A, K, K, K, K, K, A, K, A, A, K]),
      (Mode::AutoEdit, [A, A, A, K, K, K, A, K, A, A, K]),
      (Mode::Yolo, [A, A, A, A, A, A, A, A, A, A, A]),
    ];
    for (mode, expected) in table {
      for (class, want) in Class::ALL.into_iter().zip(expected) {
        assert_eq!(mode.default_policy(class, false), want, "{mode} {class}");
      }
    }
    // Outside the project (extra folders) some ask instead.
    assert_eq!(Mode::Ask.default_policy(Class::Read, true), K);
    assert_eq!(Mode::AutoEdit.default_policy(Class::Read, true), A);
    assert_eq!(Mode::AutoEdit.default_policy(Class::Edit, true), K);
    assert_eq!(Mode::AutoEdit.default_policy(Class::Write, true), K);
    assert_eq!(Mode::AutoEdit.default_policy(Class::Delete, true), K);
    assert_eq!(Mode::Yolo.default_policy(Class::Write, true), A);
    assert_eq!(Mode::Plan.default_policy(Class::Read, true), A);
  }

  #[test]
  fn dropping_helpers_loses_nothing_discarding_asks_except_in_yolo() {
    let drop = Subject::Name(HELPERS_DROP);
    let discard = Subject::Name(HELPERS_DISCARD);
    let o = Origin::Default;
    let none = Permissions::new(Vec::new());
    for (mode, want_drop, want_discard) in [
      (Mode::Chat, Policy::Deny, Policy::Deny),
      (Mode::Plan, Policy::Deny, Policy::Deny),
      (Mode::Ask, Policy::Allow, Policy::Ask),
      (Mode::AutoEdit, Policy::Allow, Policy::Ask),
      // yolo asks nothing; chook keeps a copy of the unmerged work.
      (Mode::Yolo, Policy::Allow, Policy::Allow),
    ] {
      let d = none.decide(mode, o, Class::Helpers, &drop);
      assert_eq!(d.policy, want_drop, "{mode} drop");
      let d = none.decide(mode, o, Class::Helpers, &discard);
      assert_eq!(d.policy, want_discard, "{mode} discard");
    }
    // The user's rules: a deny of the class covers both, an allow of
    // discard lets it go without asking, an ask of drop asks.
    let p = Permissions::new(vec![rule("helpers", Policy::Deny, user(1))]);
    for s in [&drop, &discard] {
      let v = p.decide(Mode::Yolo, o, Class::Helpers, s);
      assert_eq!(v.policy, Policy::Deny);
    }
    let p = Permissions::new(vec![
      rule("helpers:discard", Policy::Allow, user(1)),
      rule("helpers:drop", Policy::Ask, user(2)),
    ]);
    let v = p.decide(Mode::AutoEdit, o, Class::Helpers, &discard);
    assert_eq!(v.policy, Policy::Allow);
    let v = p.decide(Mode::AutoEdit, o, Class::Helpers, &drop);
    assert_eq!(v.policy, Policy::Ask);
    // The user's ask rule holds in yolo too.
    let p =
      Permissions::new(vec![rule("helpers:discard", Policy::Ask, user(1))]);
    let v = p.decide(Mode::Yolo, o, Class::Helpers, &discard);
    assert_eq!(v.policy, Policy::Ask);
    assert_eq!(Class::of_tool("drop_agent"), Some(Class::Helpers));
    assert_eq!(Class::of_tool("cleanup_agents"), Some(Class::Helpers));
    assert_eq!(Class::parse("helpers"), Some(Class::Helpers));
    // Only the two words are rules of the class.
    let bad = parse_rule("helpers:delete", Policy::Allow, Source::Flag, None)
      .unwrap_err()
      .to_string();
    assert!(bad.contains("helpers:drop"), "{bad}");
    assert!(parse_rule("helpers:d*", Policy::Deny, Source::Flag, None).is_ok());
  }

  #[test]
  fn memory_reads_and_writes_are_decided_apart() {
    let write = Subject::Name(MEMORY_WRITE);
    let read = Subject::Name(MEMORY_READ);
    let o = Origin::Default;
    let p = Permissions::default();
    let policy = |p: &Permissions, m: Mode, s: &Subject| {
      p.decide(m, o, Class::Memory, s).policy
    };
    assert_eq!(policy(&p, Mode::Plan, &read), Policy::Allow);
    assert_eq!(policy(&p, Mode::Plan, &write), Policy::Deny);
    assert_eq!(policy(&p, Mode::Chat, &read), Policy::Deny);
    assert_eq!(policy(&p, Mode::Ask, &write), Policy::Allow);
    assert_eq!(policy(&p, Mode::AutoEdit, &write), Policy::Allow);
    // A rule for writes leaves reading alone; one for the class covers
    // both.
    let p =
      Permissions::new(vec![rule("memory:write", Policy::Deny, project())]);
    assert_eq!(policy(&p, Mode::Yolo, &write), Policy::Deny);
    assert_eq!(policy(&p, Mode::Yolo, &read), Policy::Allow);
    let p = Permissions::new(vec![rule("memory", Policy::Deny, user(1))]);
    assert_eq!(policy(&p, Mode::Yolo, &read), Policy::Deny);
    assert!(!p.offered(Mode::Yolo, o, Class::Memory));
    let p = Permissions::new(vec![rule("memory:write", Policy::Ask, user(1))]);
    assert_eq!(policy(&p, Mode::AutoEdit, &write), Policy::Ask);
    let e = parse_rule("memory:secrets", Policy::Deny, Source::Flag, None)
      .unwrap_err()
      .to_string();
    assert!(e.contains("`memory:read` or `memory:write`"), "{e}");
  }

  #[test]
  fn shift_tab_cycles_through_every_mode_stricter_first() {
    let mut seen = vec![Mode::AutoEdit];
    let mut m = Mode::AutoEdit;
    for _ in 0..4 {
      m = m.next();
      seen.push(m);
    }
    assert_eq!(
      seen,
      [
        Mode::AutoEdit,
        Mode::Ask,
        Mode::Plan,
        Mode::Chat,
        Mode::Yolo
      ]
    );
    assert_eq!(m.next(), Mode::AutoEdit);
    assert!(Mode::AutoEdit.next().tighter_than(Mode::AutoEdit));
  }

  #[test]
  fn modes_parse_and_order() {
    assert_eq!(Mode::parse("auto-edit"), Some(Mode::AutoEdit));
    assert_eq!(Mode::parse("Auto_Edit"), Some(Mode::AutoEdit));
    assert_eq!(Mode::parse("YOLO"), Some(Mode::Yolo));
    assert_eq!(Mode::parse("nope"), None);
    assert!(Mode::Plan.tighter_than(Mode::Ask));
    assert!(Mode::Chat.tighter_than(Mode::Plan));
    assert!(!Mode::Yolo.tighter_than(Mode::AutoEdit));
    assert_eq!(Mode::default(), Mode::AutoEdit);
  }

  #[test]
  fn session_class_rules_are_set_and_removed() {
    let mut p = Permissions::default();
    p.set_session_class(Class::Edit, Some(Policy::Deny));
    assert_eq!(p.session_class(Class::Edit), Some(Policy::Deny));
    p.set_session_class(Class::Edit, Some(Policy::Allow));
    assert_eq!(p.rules().len(), 1);
    assert_eq!(p.session_class(Class::Edit), Some(Policy::Allow));
    p.add(rule("read:a.txt", Policy::Allow, Source::Session));
    assert!(p.remove_session("allow read:a.txt"));
    assert!(!p.remove_session("allow read:a.txt"));
    p.set_session_class(Class::Edit, None);
    assert!(p.rules().is_empty());
  }

  #[test]
  fn denied_classes_are_not_offered_unless_a_rule_allows_part() {
    let p = Permissions::default();
    let o = Origin::Default;
    assert!(!p.offered(Mode::Plan, o, Class::Edit));
    assert!(p.offered(Mode::Plan, o, Class::Read));
    let p =
      Permissions::new(vec![rule("edit:docs/**", Policy::Allow, user(1))]);
    assert!(p.offered(Mode::Plan, o, Class::Edit));
    let p = Permissions::new(vec![rule("write", Policy::Deny, user(1))]);
    assert!(!p.offered(Mode::Yolo, o, Class::Write));
  }

  #[test]
  fn exact_globs_escape_glob_characters() {
    let g = escape_glob("src/[a]*?{b}.rs");
    assert_eq!(g, "src/[[]a[]][*][?][{]b[}].rs");
    let r = rule(&format!("edit:{g}"), Policy::Allow, Source::Session);
    let p = Permissions::new(vec![r]);
    assert_eq!(
      decide(&p, Mode::Ask, Class::Edit, "src/[a]*?{b}.rs").policy,
      Policy::Allow
    );
    assert_eq!(
      decide(&p, Mode::Ask, Class::Edit, "src/axyb.rs").policy,
      Policy::Ask
    );
    let home = tempfile::tempdir().unwrap();
    let home = crate::paths::canonical(home.path()).unwrap();
    let abs = home.join("proj/src/main.rs");
    assert_eq!(exact_glob(None, &abs, Some(&home)), "~/proj/src/main.rs");
    assert_eq!(
      exact_glob(Some("src/main.rs"), &abs, Some(&home)),
      "src/main.rs"
    );
    assert_eq!(
      absolute_glob(Path::new("/srv/x.txt"), Some(&home)),
      "/srv/x.txt"
    );
  }

  #[test]
  fn verdicts_explain_themselves() {
    let p = Permissions::new(vec![rule("read:secret", Policy::Deny, user(7))]);
    let v = decide(&p, Mode::AutoEdit, Class::Read, "secret/k");
    assert_eq!(v.why(), "rule `deny read:secret` (user /c/config.toml:7)");
    let v = p.decide(Mode::Plan, Origin::Flag, Class::Write, &Subject::None);
    assert_eq!(v.why(), "mode plan (command line)");
  }

  #[test]
  fn repository_rules_weigh_with_the_helper_rules() {
    let o = Origin::Default;
    let name = |n: &'static str| Subject::Name(n);
    // Merging is allowed, but anything for `api` asks and `prod` never.
    let p = Permissions::new(vec![
      rule("merge", Policy::Allow, user(1)),
      rule("merge:*@api", Policy::Ask, user(2)),
      rule("merge:*@prod", Policy::Deny, user(3)),
    ]);
    let v = p.decide_any(
      Mode::Ask,
      o,
      Class::Merge,
      &[name("p-fix"), name("p-fix@web")],
    );
    assert_eq!(v.policy, Policy::Allow);
    let v = p.decide_any(
      Mode::Ask,
      o,
      Class::Merge,
      &[name("p-fix"), name("p-fix@web"), name("p-fix@api")],
    );
    assert_eq!(v.policy, Policy::Ask);
    assert_eq!(v.rule.as_deref(), Some("ask merge:*@api"));
    let v = p.decide_any(
      Mode::Yolo,
      o,
      Class::Merge,
      &[name("p-fix"), name("p-fix@prod")],
    );
    assert_eq!(v.policy, Policy::Deny);
    // A plain name glob does not match a repository part, and a
    // repository glob does not match a plain name.
    let p = Permissions::new(vec![
      rule("spawn:*web", Policy::Deny, user(1)),
      rule("spawn:*@secrets", Policy::Deny, user(2)),
    ]);
    let v = p.decide_any(
      Mode::Yolo,
      o,
      Class::Spawn,
      &[name("tidy"), name("tidy@web")],
    );
    assert_eq!(v.policy, Policy::Allow, "{v:?}");
    let v = p.decide(Mode::Yolo, o, Class::Spawn, &name("fix-web"));
    assert_eq!(v.policy, Policy::Deny);
    let v = p.decide(Mode::Yolo, o, Class::Spawn, &name("secrets"));
    assert_eq!(v.policy, Policy::Allow);
    let v = p.decide_any(
      Mode::Yolo,
      o,
      Class::Spawn,
      &[name("tidy"), name("tidy@secrets")],
    );
    assert_eq!(v.policy, Policy::Deny);
    // Nothing matches: the mode decides.
    let v = p.decide_any(Mode::AutoEdit, o, Class::Spawn, &[name("x@web")]);
    assert_eq!(v.policy, Policy::Ask);
    // Only spawn and merge take a repository part, with one `@`.
    let e = |t: &str| {
      parse_rule(t, Policy::Deny, user(1), None)
        .unwrap_err()
        .to_string()
    };
    assert!(e("exec:a@b").contains("only spawn and merge"));
    assert!(e("merge:a@b@c").contains("one `@`"));
    assert!(e("merge:@api").contains("one `@`"));
    assert!(e("merge:*/api").contains("not paths"));
  }

  #[test]
  fn run_rules_match_command_lines() {
    let r = rule("run:cargo  test*", Policy::Allow, user(1));
    assert_eq!(r.text(), "run:cargo  test*");
    let p = Permissions::new(vec![r]);
    let d = |line: &str| {
      p.decide(
        Mode::AutoEdit,
        Origin::Default,
        Class::Run,
        &Subject::Command(line),
      )
      .policy
    };
    assert_eq!(d("cargo test"), Policy::Allow);
    assert_eq!(d("cargo test -p a/b --lib"), Policy::Allow);
    assert_eq!(d("cargo build"), Policy::Ask);
    // Paths and `..` are text in a command.
    let r =
      parse_rule("run:./scripts/check.sh ../x", Policy::Deny, user(2), None);
    assert!(r.is_ok());
  }
}
