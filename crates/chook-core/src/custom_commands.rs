//! Custom slash commands and skills (see docs/custom-commands.md).
//!
//! A custom command is a Markdown file: `~/.config/chook/commands/NAME.md`
//! (the user's), `.chook/commands/NAME.md` in a project, and Claude Code's
//! `.claude/commands/NAME.md` (and `~/.claude/commands/`, when the user
//! asks for it). `/NAME ARGS` sends the file's text as the message, with
//! `$ARGUMENTS` and `$1` … `$9` filled in. Optional front matter gives a
//! description, an argument hint, a list of the tools the turn may use, a
//! model and an effort level for that turn.
//!
//! A project's files are repository content: they can only put words in
//! the message. Nothing in them runs (Claude Code's `` !`command` `` lines
//! stay text), and they cannot allow anything: `allowed-tools` only ever
//! narrows what the turn may do, and the mode and rules still decide every
//! call.
//!
//! A skill is a folder with a `SKILL.md` (`.chook/skills/NAME/`,
//! `~/.config/chook/skills/NAME/`, `.claude/skills/NAME/`): its
//! description is listed to the model, which loads the text with the
//! `use_skill` tool when it needs it.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Result, anyhow, bail};
use chook_protocol as p;
use serde_json::{Value, json};

use crate::effort::Effort;

/// The longest command or skill file read.
const FILE_MAX: u64 = 256 * 1024;
/// The most files of one folder.
const FILES_MAX: usize = 500;

/// Where a command or a skill comes from, in the order of precedence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Origin {
  /// `~/.config/chook/commands/`, `.../skills/`.
  User,
  /// `~/.claude/commands/`, `~/.claude/skills/` (opt-in).
  ClaudeUser,
  /// `.chook/commands/`, `.chook/skills/` in a project folder.
  Project,
  /// `.claude/commands/`, `.claude/skills/` in a project folder.
  ClaudeProject,
}

impl Origin {
  pub fn name(self) -> &'static str {
    match self {
      Origin::User => "user",
      Origin::ClaudeUser => "claude-user",
      Origin::Project => "project",
      Origin::ClaudeProject => "claude-project",
    }
  }

  pub fn is_project(self) -> bool {
    matches!(self, Origin::Project | Origin::ClaudeProject)
  }
}

/// One custom command.
#[derive(Debug, Clone, PartialEq)]
pub struct Command {
  /// `review`, or `frontend:component` for `frontend/component.md`.
  pub name: String,
  pub description: Option<String>,
  pub argument_hint: Option<String>,
  pub origin: Origin,
  pub path: PathBuf,
  /// The text after the front matter.
  pub body: String,
  /// `allowed-tools`, as written (empty: no limit).
  pub allowed_tools: Vec<String>,
  pub model: Option<String>,
  pub effort: Option<Effort>,
}

/// One skill.
#[derive(Debug, Clone, PartialEq)]
pub struct Skill {
  pub name: String,
  pub description: String,
  pub origin: Origin,
  /// Its `SKILL.md`.
  pub path: PathBuf,
  pub body: String,
}

/// A command, expanded for one turn.
#[derive(Debug, Clone, PartialEq)]
pub struct Expanded {
  pub text: String,
  /// What the turn may use; `None`: no limit.
  pub limit: Option<ToolLimit>,
  pub model: Option<String>,
  pub effort: Option<Effort>,
  /// The command's name, for messages.
  pub name: String,
}

/// Where commands and skills are read from.
#[derive(Debug, Clone, Default)]
pub struct Sources {
  /// chook's config folder (`~/.config/chook`).
  pub user_dir: Option<PathBuf>,
  /// `~/.claude`, when the user asked for it.
  pub claude_user_dir: Option<PathBuf>,
  /// The project's folders.
  pub folders: Vec<PathBuf>,
  /// Read `.claude/commands` and `.claude/skills` in the folders.
  pub claude: bool,
  pub skills: bool,
  /// Why there are none, when they are off.
  pub off: Option<String>,
}

impl Sources {
  /// What the folders' `.chook/config.toml` switch off: `[custom_commands]
  /// enabled`, `claude` and `skills` set to false count (a project can
  /// only tighten); true there changes nothing.
  pub fn tighten(mut self) -> Sources {
    for f in &self.folders {
      let file = f.join(crate::settings::PROJECT_FILE);
      let Ok(text) = std::fs::read_to_string(&file) else {
        continue;
      };
      let Ok(table) = text.parse::<toml::Table>() else {
        continue;
      };
      let Some(cc) = table.get("custom_commands").and_then(|v| v.as_table())
      else {
        continue;
      };
      let off = |k: &str| cc.get(k).and_then(|v| v.as_bool()) == Some(false);
      if off("enabled") && self.off.is_none() {
        self.off = Some(format!(
          "switched off by {} ([custom_commands] enabled = false)",
          file.display()
        ));
      }
      if off("claude") {
        self.claude = false;
      }
      if off("skills") {
        self.skills = false;
      }
    }
    self
  }

  /// From `[custom_commands]` of the config file.
  pub fn from_config(
    cfg: Option<&crate::config::CustomCommandsConfig>,
    config_file: Option<&Path>,
    folders: Vec<PathBuf>,
  ) -> Sources {
    let on = |v: Option<bool>, default: bool| v.unwrap_or(default);
    let enabled = on(cfg.and_then(|c| c.enabled), true);
    Sources {
      user_dir: config_file.and_then(Path::parent).map(Path::to_path_buf),
      claude_user_dir: on(cfg.and_then(|c| c.claude_user), false)
        .then(|| crate::paths::home_dir().map(|h| h.join(".claude")))
        .flatten(),
      folders,
      claude: on(cfg.and_then(|c| c.claude), true),
      skills: on(cfg.and_then(|c| c.skills), true),
      off: (!enabled).then(|| {
        "switched off in the config ([custom_commands] enabled = false)"
          .to_string()
      }),
    }
  }
}

/// The commands and skills of a session. The user's are read once (the
/// config folder is out of reach once the session is locked), the
/// project's again whenever they are listed or used, so that a new file
/// counts at once.
pub struct Catalog {
  sources: Sources,
  user: (Vec<Command>, Vec<Skill>, Vec<String>),
  project: Mutex<(Vec<Command>, Vec<Skill>, Vec<String>)>,
}

/// Names a custom command cannot take: the built-in commands.
pub const RESERVED: &[&str] = &[
  "help",
  "status",
  "model",
  "models",
  "effort",
  "system",
  "clear",
  "new",
  "resume",
  "rename",
  "sessions",
  "history",
  "retry",
  "undo",
  "rewind",
  "init",
  "compact",
  "context",
  "usage",
  "cost",
  "login",
  "api",
  "logout",
  "save",
  "copy",
  "attach",
  "detach",
  "screenshot",
  "theme",
  "mode",
  "permissions",
  "agent",
  "agents",
  "orchestrate",
  "workspaces",
  "merge",
  "drop",
  "prune",
  "helpers",
  "watch",
  "main",
  "cancel",
  "nick",
  "answer",
  "board",
  "commands",
  "output",
  "stop",
  "memory",
  "documents",
  "mcp",
  "hooks",
  "skills",
  "instructions",
  "folders",
  "add-dir",
  "remove-dir",
  "version",
  "about",
  "cluck",
  "egg",
  "exit",
  "quit",
];

impl Catalog {
  /// Reads the user's commands and skills now, and the project's.
  pub fn load(sources: Sources) -> Catalog {
    let user = if sources.off.is_some() {
      Default::default()
    } else {
      let mut dirs = Vec::new();
      if let Some(d) = &sources.user_dir {
        dirs.push((d.clone(), Origin::User));
      }
      if let Some(d) = &sources.claude_user_dir {
        dirs.push((d.clone(), Origin::ClaudeUser));
      }
      read_all(&dirs, sources.skills)
    };
    let catalog = Catalog {
      sources,
      user,
      project: Mutex::new(Default::default()),
    };
    catalog.refresh();
    catalog
  }

  /// An empty catalog.
  pub fn empty() -> Catalog {
    Catalog::load(Sources {
      off: Some("no custom commands in this session".into()),
      ..Sources::default()
    })
  }

  /// Reads the project's files again.
  pub fn refresh(&self) {
    if self.sources.off.is_some() {
      return;
    }
    let mut dirs = Vec::new();
    for f in &self.sources.folders {
      dirs.push((f.join(".chook"), Origin::Project));
    }
    if self.sources.claude {
      for f in &self.sources.folders {
        dirs.push((f.join(".claude"), Origin::ClaudeProject));
      }
    }
    *self.project.lock().expect("catalog") =
      read_all(&dirs, self.sources.skills);
  }

  /// Every command, the one that counts for each name; with the
  /// problems (shadowed names, bad files).
  pub fn commands(&self) -> (Vec<Command>, Vec<String>) {
    let project = self.project.lock().expect("catalog");
    let mut problems = self.user.2.clone();
    problems.extend(project.2.iter().cloned());
    let mut out: Vec<Command> = Vec::new();
    for c in self.user.0.iter().chain(project.0.iter()) {
      if RESERVED.contains(&c.name.as_str()) {
        problems.push(format!(
          "{}: /{} is a built-in command; rename the file",
          c.path.display(),
          c.name
        ));
        continue;
      }
      if let Some(first) = out.iter().find(|o| o.name == c.name) {
        problems.push(format!(
          "{}: /{} is taken by {} ({})",
          c.path.display(),
          c.name,
          first.path.display(),
          first.origin.name()
        ));
        continue;
      }
      out.push(c.clone());
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    (out, problems)
  }

  /// Every skill, the one that counts for each name.
  pub fn skills(&self) -> Vec<Skill> {
    let project = self.project.lock().expect("catalog");
    let mut out: Vec<Skill> = Vec::new();
    for s in self.user.1.iter().chain(project.1.iter()) {
      if !out.iter().any(|o| o.name == s.name) {
        out.push(s.clone());
      }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
  }

  pub fn find(&self, name: &str) -> Option<Command> {
    self.commands().0.into_iter().find(|c| c.name == name)
  }

  pub fn skill(&self, name: &str) -> Option<Skill> {
    self.skills().into_iter().find(|s| s.name == name)
  }

  /// `/name arguments`, ready to send.
  pub fn expand(&self, name: &str, arguments: &str) -> Result<Expanded> {
    self.refresh();
    let name = name.trim().trim_start_matches('/');
    let Some(c) = self.find(name) else {
      if let Some(why) = &self.sources.off {
        bail!("there are no custom commands: {why}");
      }
      bail!("there is no custom command /{name} (/help lists them)");
    };
    let limit = if c.allowed_tools.is_empty() {
      None
    } else {
      Some(ToolLimit::parse(&c.allowed_tools))
    };
    Ok(Expanded {
      text: expand_text(&c.body, arguments),
      limit,
      model: c.model.clone(),
      effort: c.effort,
      name: c.name,
    })
  }

  /// For the protocol.
  pub fn list(&self) -> p::CustomCommandList {
    self.refresh();
    let (commands, problems) = self.commands();
    p::CustomCommandList {
      commands: commands.iter().map(info).collect(),
      skills: self
        .skills()
        .iter()
        .map(|s| p::SkillInfo {
          name: s.name.clone(),
          description: s.description.clone(),
          origin: s.origin.name().to_string(),
          path: s.path.display().to_string(),
        })
        .collect(),
      problems,
    }
  }

  /// The part of the system prompt about skills, if there are any.
  pub fn skills_prompt(&self) -> Option<String> {
    let skills = self.skills();
    if skills.is_empty() {
      return None;
    }
    let mut out = String::from(
      "Skills: instructions for particular tasks, written by the user or \
       the project. When a task fits a skill's description, load it with \
       use_skill before you start and follow it.",
    );
    for s in &skills {
      out.push_str(&format!("\n- {}: {}", s.name, s.description));
    }
    Some(out)
  }

  /// The text for `use_skill`.
  pub fn use_skill(&self, name: &str) -> Result<String> {
    self.refresh();
    let skill = self.skill(name.trim()).ok_or_else(|| {
      let known: Vec<String> =
        self.skills().into_iter().map(|s| s.name).collect();
      anyhow!(
        "There is no skill `{name}`; the skills are: {}.",
        if known.is_empty() {
          "none".to_string()
        } else {
          known.join(", ")
        }
      )
    })?;
    let mut out = format!("# Skill: {}\n\n{}", skill.name, skill.body.trim());
    let dir = skill.path.parent().unwrap_or(Path::new("."));
    let mut others: Vec<String> = std::fs::read_dir(dir)
      .into_iter()
      .flatten()
      .flatten()
      .map(|e| e.file_name().to_string_lossy().into_owned())
      .filter(|n| n != "SKILL.md")
      .collect();
    others.sort();
    if !others.is_empty() {
      out.push_str(&format!(
        "\n\nThe skill's folder {} also holds: {}{}",
        dir.display(),
        others.join(", "),
        if skill.origin.is_project() {
          " (read them with read_file when the skill says to)."
        } else {
          " (outside the project: you cannot read them)."
        }
      ));
    }
    Ok(out)
  }
}

fn info(c: &Command) -> p::CustomCommandInfo {
  p::CustomCommandInfo {
    name: c.name.clone(),
    description: c.description.clone(),
    argument_hint: c.argument_hint.clone(),
    origin: c.origin.name().to_string(),
    path: c.path.display().to_string(),
    allowed_tools: c.allowed_tools.clone(),
    model: c.model.clone(),
    effort: c.effort.map(Into::into),
  }
}

/// Reads `commands/` and `skills/` of each folder.
fn read_all(
  dirs: &[(PathBuf, Origin)],
  skills: bool,
) -> (Vec<Command>, Vec<Skill>, Vec<String>) {
  let mut commands = Vec::new();
  let mut found = Vec::new();
  let mut problems = Vec::new();
  for (dir, origin) in dirs {
    let base = dir.join("commands");
    let mut files = Vec::new();
    markdown_files(&base, &base, 0, &mut files);
    for (path, name) in files {
      match read_command(&path, &name, *origin) {
        Ok(c) => commands.push(c),
        Err(e) => problems.push(format!("{}: {e:#}", path.display())),
      }
    }
    if !skills {
      continue;
    }
    let Ok(entries) = std::fs::read_dir(dir.join("skills")) else {
      continue;
    };
    let mut entries: Vec<_> = entries.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries.into_iter().take(FILES_MAX) {
      let path = e.path().join("SKILL.md");
      if !path.is_file() {
        continue;
      }
      let folder = e.file_name().to_string_lossy().into_owned();
      match read_skill(&path, &folder, *origin) {
        Ok(s) => found.push(s),
        Err(e) => problems.push(format!("{}: {e:#}", path.display())),
      }
    }
  }
  (commands, found, problems)
}

/// The `.md` files below `dir` (one level of subfolders), with their
/// command names.
fn markdown_files(
  base: &Path,
  dir: &Path,
  depth: usize,
  out: &mut Vec<(PathBuf, String)>,
) {
  let Ok(entries) = std::fs::read_dir(dir) else {
    return;
  };
  let mut entries: Vec<_> = entries.flatten().collect();
  entries.sort_by_key(|e| e.file_name());
  for e in entries {
    if out.len() >= FILES_MAX {
      return;
    }
    let path = e.path();
    let Ok(kind) = e.file_type() else { continue };
    if kind.is_dir() && depth < 2 {
      markdown_files(base, &path, depth + 1, out);
      continue;
    }
    if path.extension().and_then(|x| x.to_str()) != Some("md") {
      continue;
    }
    let Ok(rel) = path.strip_prefix(base) else {
      continue;
    };
    let name = rel
      .with_extension("")
      .components()
      .map(|c| c.as_os_str().to_string_lossy().into_owned())
      .collect::<Vec<_>>()
      .join(":");
    if valid_name(&name) {
      out.push((path, name));
    }
  }
}

/// Letters, digits, `-`, `_`, `.` and `:` (subfolders).
fn valid_name(name: &str) -> bool {
  !name.is_empty()
    && name.len() <= 64
    && name
      .chars()
      .all(|c| c.is_alphanumeric() || "-_.:".contains(c))
    && !name.starts_with(['.', ':'])
}

fn read_text(path: &Path) -> Result<String> {
  let meta = std::fs::metadata(path)?;
  if meta.len() > FILE_MAX {
    bail!("longer than {} KB", FILE_MAX / 1024);
  }
  let bytes = std::fs::read(path)?;
  String::from_utf8(bytes).map_err(|_| anyhow!("not UTF-8 text"))
}

fn read_command(path: &Path, name: &str, origin: Origin) -> Result<Command> {
  let text = read_text(path)?;
  let (front, body) = front_matter(&text);
  let get = |keys: &[&str]| {
    keys
      .iter()
      .find_map(|k| front.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()))
  };
  let effort = match get(&["effort"]) {
    Some(e) => Some(e.parse::<Effort>().map_err(|e| anyhow!("effort: {e}"))?),
    None => None,
  };
  let allowed = get(&["allowed-tools", "allowed_tools"])
    .map(|v| split_list(&v))
    .unwrap_or_default();
  // Claude Code's commands describe themselves in their first line when
  // they have no front matter.
  let description = get(&["description"]).or_else(|| {
    body
      .lines()
      .map(str::trim)
      .find(|l| !l.is_empty())
      .map(|l| clip(l.trim_start_matches('#').trim(), 100))
  });
  Ok(Command {
    name: name.to_string(),
    description,
    argument_hint: get(&["argument-hint", "argument_hint"]),
    origin,
    path: path.to_path_buf(),
    body: body.to_string(),
    allowed_tools: allowed,
    model: get(&["model"]).filter(|m| !m.is_empty()),
    effort,
  })
}

fn read_skill(path: &Path, folder: &str, origin: Origin) -> Result<Skill> {
  let text = read_text(path)?;
  let (front, body) = front_matter(&text);
  let get =
    |k: &str| front.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
  let name = get("name").unwrap_or_else(|| folder.to_string());
  if !valid_name(&name) {
    bail!("`{name}` is not a usable name");
  }
  let description = get("description")
    .filter(|d| !d.is_empty())
    .ok_or_else(|| anyhow!("no description in its front matter"))?;
  Ok(Skill {
    name,
    description: clip(&description, 400),
    origin,
    path: path.to_path_buf(),
    body: body.to_string(),
  })
}

fn clip(s: &str, max: usize) -> String {
  if s.chars().count() <= max {
    return s.to_string();
  }
  let cut: String = s.chars().take(max - 1).collect();
  format!("{cut}…")
}

/// The `key: value` lines of a leading `---` block, and the text after
/// it. Values lose their quotes; a key followed by `- item` lines gets
/// the items joined with commas.
pub fn front_matter(text: &str) -> (Vec<(String, String)>, &str) {
  let t = text.strip_prefix('\u{feff}').unwrap_or(text);
  let Some(rest) = t
    .strip_prefix("---\n")
    .or_else(|| t.strip_prefix("---\r\n"))
  else {
    return (Vec::new(), t);
  };
  let mut fields: Vec<(String, String)> = Vec::new();
  let mut offset = 0;
  for line in rest.split_inclusive('\n') {
    offset += line.len();
    let l = line.trim_end_matches(['\n', '\r']);
    if l.trim() == "---" {
      return (fields, &rest[offset..]);
    }
    if let Some(item) = l.trim_start().strip_prefix("- ")
      && l.starts_with([' ', '\t', '-'])
      && let Some(last) = fields.last_mut()
    {
      if !last.1.is_empty() {
        last.1.push_str(", ");
      }
      last.1.push_str(unquote(item.trim()));
      continue;
    }
    if let Some((k, v)) = l.split_once(':')
      && !k.starts_with([' ', '\t'])
    {
      fields.push((k.trim().to_ascii_lowercase(), unquote(v.trim()).into()));
    }
  }
  // No closing line: not front matter.
  (Vec::new(), t)
}

fn unquote(v: &str) -> &str {
  for q in ['"', '\''] {
    if v.len() >= 2 && v.starts_with(q) && v.ends_with(q) {
      return &v[1..v.len() - 1];
    }
  }
  v
}

/// `a, b` or `[a, b]`, keeping commas inside parentheses (`Bash(git
/// add:*, git commit:*)`).
fn split_list(v: &str) -> Vec<String> {
  let v = v.trim();
  let v = v
    .strip_prefix('[')
    .and_then(|x| x.strip_suffix(']'))
    .unwrap_or(v);
  let mut out = Vec::new();
  let mut depth = 0;
  let mut cur = String::new();
  for c in v.chars() {
    match c {
      '(' => depth += 1,
      ')' => depth -= 1,
      ',' if depth == 0 => {
        let item = unquote(cur.trim()).to_string();
        if !item.is_empty() {
          out.push(item);
        }
        cur.clear();
        continue;
      }
      _ => {}
    }
    cur.push(c);
  }
  let item = unquote(cur.trim()).to_string();
  if !item.is_empty() {
    out.push(item);
  }
  out
}

/// The arguments split like a shell would: blanks separate, quotes keep
/// words together.
pub fn split_arguments(args: &str) -> Vec<String> {
  let mut out = Vec::new();
  let mut cur = String::new();
  let mut quote: Option<char> = None;
  let mut any = false;
  for c in args.chars() {
    match (quote, c) {
      (Some(q), c) if c == q => quote = None,
      (Some(_), c) => cur.push(c),
      (None, '"' | '\'') => {
        quote = Some(c);
        any = true;
      }
      (None, c) if c.is_whitespace() => {
        if any || !cur.is_empty() {
          out.push(std::mem::take(&mut cur));
          any = false;
        }
      }
      (None, c) => cur.push(c),
    }
  }
  if any || !cur.is_empty() {
    out.push(cur);
  }
  out
}

/// The body with `$ARGUMENTS` and `$1` … `$9` filled in. A body that uses
/// neither gets the arguments appended.
pub fn expand_text(body: &str, arguments: &str) -> String {
  let arguments = arguments.trim();
  let words = split_arguments(arguments);
  let mut used = false;
  let mut out = String::new();
  let mut rest = body;
  while let Some(i) = rest.find('$') {
    out.push_str(&rest[..i]);
    let tail = &rest[i + 1..];
    if let Some(after) = tail.strip_prefix("ARGUMENTS") {
      out.push_str(arguments);
      used = true;
      rest = after;
      continue;
    }
    let digit = tail.chars().next().filter(|c| ('1'..='9').contains(c));
    if let Some(d) = digit {
      let n = d as usize - '0' as usize;
      out.push_str(words.get(n - 1).map(String::as_str).unwrap_or(""));
      used = true;
      rest = &tail[1..];
      continue;
    }
    out.push('$');
    rest = tail;
  }
  out.push_str(rest);
  let mut text = out.trim().to_string();
  if !used && !arguments.is_empty() {
    text.push_str("\n\n");
    text.push_str(arguments);
  }
  text
}

/// What a turn of a command with `allowed-tools` may use.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ToolLimit {
  /// Tool names and globs of them (`mcp__github__*`).
  tools: Vec<String>,
  /// For `run_command`: the command lines it may run (globs); empty with
  /// `run_command` in `tools`: any.
  commands: Vec<String>,
  /// What the list said, for messages.
  pub shown: Vec<String>,
  /// Entries that name nothing chook has.
  pub unknown: Vec<String>,
}

impl ToolLimit {
  /// From `allowed-tools`: chook's tool names (`read_file`), permission
  /// classes (`read`, `edit`, `delete`, `run`, `mcp`, `memory`, `web`),
  /// Claude Code's names (`Read`, `Edit`, `Write`, `Grep`, `Glob`, `LS`,
  /// `Bash`, `Bash(git add:*)`, `Task`, `WebFetch`, `WebSearch`,
  /// `TodoWrite`, `mcp__server__tool`).
  pub fn parse(list: &[String]) -> ToolLimit {
    let mut l = ToolLimit {
      shown: list.to_vec(),
      ..ToolLimit::default()
    };
    let mut any_command = false;
    for entry in list {
      let e = entry.trim();
      let (name, arg) = match e.split_once('(') {
        Some((n, a)) => (n.trim(), a.strip_suffix(')').map(str::trim)),
        None => (e, None),
      };
      let tools: &[&str] = match name {
        "Read" | "read_file" => &["read_file"],
        "Write" | "write_file" => &["write_file"],
        "Edit" | "MultiEdit" => &["edit_file", "multi_edit"],
        "Grep" | "search" => &["search"],
        "Glob" | "LS" | "list_files" => &["list_files"],
        "WebFetch" => &["web_fetch"],
        "WebSearch" => &["web_search"],
        "TodoWrite" => &[crate::tasks::UPDATE],
        "read" => &["read_file", "list_files", "search"],
        "write" => &["write_file", "create_dir"],
        "edit" => &["edit_file", "multi_edit", "move_file"],
        "delete" => &["delete_file"],
        "web" => &["web_fetch", "web_search"],
        "Bash" | "run_command" | "run" => &["run_command"],
        "Task" | "spawn" => &["spawn_agent", "message_agent"],
        "merge" => &["request_merge"],
        "helpers" => &["drop_agent", "cleanup_agents"],
        "memory" => &[
          "recall",
          "memory_get",
          "remember",
          "link_memories",
          "forget_memory",
          "supersede_memory",
        ],
        "mcp" => &["mcp__*"],
        n if n.starts_with("mcp__") || n.contains('_') => {
          l.tools.push(n.to_string());
          continue;
        }
        _ => {
          l.unknown.push(e.to_string());
          continue;
        }
      };
      l.tools.extend(tools.iter().map(|t| t.to_string()));
      if tools == ["run_command"] {
        match arg.filter(|a| !a.is_empty()) {
          // Claude Code's `git add:*` is a prefix.
          Some(a) => l.commands.push(a.replace(":*", "*")),
          None => any_command = true,
        }
      }
    }
    if any_command {
      l.commands.clear();
    }
    if l.tools.iter().any(|t| t == "run_command") {
      l.tools.push("command_output".into());
      l.tools.push("stop_command".into());
    }
    l
  }

  /// Whether the turn may call `tool` at all.
  pub fn allows_tool(&self, tool: &str) -> bool {
    // The engine's own tools on the conversation, the task list and
    // loading a skill never change anything.
    if matches!(
      tool,
      "use_skill"
        | "search_conversation"
        | "search_history"
        | "read_turn"
        | "search_document"
        | crate::tasks::UPDATE
    ) {
      return true;
    }
    self.tools.iter().any(|t| glob_match(t, tool))
  }

  /// Whether the turn may run `line` with `run_command`.
  pub fn allows_command(&self, line: &str) -> bool {
    if !self.allows_tool("run_command") {
      return false;
    }
    if self.commands.is_empty() {
      return true;
    }
    let parsed = crate::run::cmdline::parse(line);
    if parsed.opaque.is_some() {
      return false;
    }
    let parts = if parsed.parts.is_empty() {
      vec![parsed.normalized.clone()]
    } else {
      parsed.parts.clone()
    };
    parts
      .iter()
      .all(|p| self.commands.iter().any(|g| glob_match(g, p)))
  }

  /// What the model is told when it calls something else.
  pub fn refusal(&self, name: &str, tool: &str) -> String {
    format!(
      "Not run: the custom command /{name} limits this turn to {}; `{tool}` \
       is not among them.",
      self.shown.join(", ")
    )
  }
}

/// `*` and `?` over the whole text (spaces and `/` included).
fn glob_match(glob: &str, text: &str) -> bool {
  globset::GlobBuilder::new(glob)
    .literal_separator(false)
    .build()
    .map(|g| g.compile_matcher().is_match(text))
    .unwrap_or(glob == text)
}

/// The `use_skill` tool.
pub fn skill_tool(skills: &[Skill]) -> Value {
  let names: Vec<&str> = skills.iter().map(|s| s.name.as_str()).collect();
  json!({
    "type": "function",
    "function": {
      "name": "use_skill",
      "description": "Load a skill: instructions for a particular kind of \
                      task, listed in the system prompt. Load it before you \
                      start such a task, then follow it.",
      "parameters": {
        "type": "object",
        "properties": {
          "name": {
            "type": "string",
            "enum": names,
            "description": "The skill's name."
          }
        },
        "required": ["name"]
      }
    }
  })
}

#[cfg(test)]
mod tests {
  use super::*;

  fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
  }

  #[test]
  fn arguments_fill_the_placeholders() {
    assert_eq!(
      expand_text("Review $ARGUMENTS carefully.", "src/a.rs tests"),
      "Review src/a.rs tests carefully."
    );
    assert_eq!(
      expand_text("Fix issue #$1 with priority $2. $3", "42 high"),
      "Fix issue #42 with priority high."
    );
    assert_eq!(
      expand_text("Rename $1 to $2", "'old name' new"),
      "Rename old name to new"
    );
    // Without placeholders the arguments come after the text.
    assert_eq!(
      expand_text("Tidy up.", "the README"),
      "Tidy up.\n\nthe README"
    );
    // `$1` … `$9` are always placeholders (as in Claude Code); other
    // dollars stay.
    assert_eq!(expand_text("Costs $5 and $x.", ""), "Costs  and $x.");
    assert_eq!(expand_text("Costs $0.", "a"), "Costs $0.\n\na");
  }

  #[test]
  fn front_matter_is_read() {
    let text = "---\ndescription: \"Review a file\"\nargument-hint: [file]\n\
                allowed-tools: Read, Grep, Bash(git diff:*, git log:*)\n\
                model: m2\neffort: high\n---\nBody $1\n";
    let (f, body) = front_matter(text);
    assert_eq!(body, "Body $1\n");
    let get = |k: &str| f.iter().find(|(n, _)| n == k).unwrap().1.clone();
    assert_eq!(get("description"), "Review a file");
    assert_eq!(get("argument-hint"), "[file]");
    assert_eq!(
      split_list(&get("allowed-tools")),
      vec!["Read", "Grep", "Bash(git diff:*, git log:*)"]
    );
    let (f, _) =
      front_matter("---\nallowed-tools:\n  - Read\n  - Edit\n---\nx");
    assert_eq!(f[0].1, "Read, Edit");
    // Without a closing line it is text.
    let (f, body) = front_matter("---\nnot: front\n");
    assert!(f.is_empty());
    assert!(body.starts_with("---"));
  }

  #[test]
  fn tool_limits_narrow_the_turn() {
    let l = ToolLimit::parse(&[
      "Read".into(),
      "Grep".into(),
      "Bash(git diff:*)".into(),
      "Bash(git log:*)".into(),
      "NotebookEdit".into(),
    ]);
    assert!(l.allows_tool("read_file"));
    assert!(l.allows_tool("search"));
    assert!(!l.allows_tool("edit_file"));
    assert!(!l.allows_tool("write_file"));
    assert!(l.allows_tool("run_command"));
    assert!(l.allows_command("git diff --stat"));
    assert!(l.allows_command("git log -3 && git diff"));
    assert!(!l.allows_command("git push"));
    assert!(!l.allows_command("git diff; rm -rf x"));
    assert!(!l.allows_command("git diff $(rm x)"));
    assert_eq!(l.unknown, vec!["NotebookEdit"]);
    // The newer file tools and the web come with their classes and
    // Claude Code's names.
    let l =
      ToolLimit::parse(&["edit".into(), "delete".into(), "WebFetch".into()]);
    assert!(l.allows_tool("multi_edit") && l.allows_tool("move_file"));
    assert!(l.allows_tool("delete_file") && l.allows_tool("web_fetch"));
    assert!(!l.allows_tool("web_search") && !l.allows_tool("write_file"));
    assert!(l.unknown.is_empty(), "{:?}", l.unknown);
    let l = ToolLimit::parse(&["write".into(), "web".into(), "Edit".into()]);
    assert!(l.allows_tool("create_dir") && l.allows_tool("web_search"));
    assert!(l.allows_tool("multi_edit") && !l.allows_tool("delete_file"));
    let l = ToolLimit::parse(&["read".into(), "mcp".into()]);
    assert!(l.allows_tool("list_files"));
    assert!(l.allows_tool("mcp__github__get_issue"));
    assert!(!l.allows_tool("run_command"));
    assert!(!l.allows_command("ls"));
    let l = ToolLimit::parse(&["run_command".into()]);
    assert!(l.allows_command("anything at all"));
    assert!(l.allows_tool("command_output"));
    // The task list and the conversation tools change nothing: always
    // there, and Claude Code's name for the list is known.
    assert!(l.allows_tool("update_tasks"));
    assert!(l.allows_tool("search_history"));
    let l = ToolLimit::parse(&["TodoWrite".into()]);
    assert!(l.unknown.is_empty(), "{:?}", l.unknown);
  }

  #[test]
  fn users_win_over_projects_and_chook_over_claude() {
    let tmp = tempfile::tempdir().unwrap();
    let user = tmp.path().join("config");
    let project = tmp.path().join("p");
    write(&user.join("commands/review.md"), "user review");
    write(&project.join(".chook/commands/review.md"), "project review");
    write(&project.join(".chook/commands/fix.md"), "chook fix");
    write(&project.join(".claude/commands/fix.md"), "claude fix");
    write(
      &project.join(".claude/commands/frontend/component.md"),
      "---\ndescription: a component\n---\nMake $ARGUMENTS",
    );
    write(&project.join(".chook/commands/help.md"), "mine");
    write(
      &project.join(".chook/skills/release/SKILL.md"),
      "---\nname: release\ndescription: how to cut a release\n---\nSteps",
    );
    write(&project.join(".chook/skills/release/notes.txt"), "x");
    write(
      &project.join(".chook/skills/bad/SKILL.md"),
      "no front matter",
    );
    let cat = Catalog::load(Sources {
      user_dir: Some(user),
      folders: vec![project.clone()],
      claude: true,
      skills: true,
      ..Sources::default()
    });
    let (cmds, problems) = cat.commands();
    let names: Vec<&str> = cmds.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, vec!["fix", "frontend:component", "review"]);
    assert_eq!(cat.find("review").unwrap().origin, Origin::User);
    assert_eq!(cat.find("fix").unwrap().origin, Origin::Project);
    assert_eq!(
      cat
        .find("frontend:component")
        .unwrap()
        .description
        .as_deref(),
      Some("a component")
    );
    assert!(problems.iter().any(|p| p.contains("/help is a built-in")));
    assert!(problems.iter().any(|p| p.contains("/review is taken")));
    assert!(problems.iter().any(|p| p.contains("no description")));
    let e = cat.expand("frontend:component", "Button").unwrap();
    assert_eq!(e.text, "Make Button");
    assert!(cat.expand("nothing", "").is_err());
    // A new project file counts at once.
    write(&project.join(".chook/commands/fresh.md"), "brand new");
    assert_eq!(cat.expand("fresh", "").unwrap().text, "brand new");
    let skill = cat.use_skill("release").unwrap();
    assert!(
      skill.contains("Steps") && skill.contains("notes.txt"),
      "{skill}"
    );
    assert!(
      cat
        .skills_prompt()
        .unwrap()
        .contains("how to cut a release")
    );
    // Without `.claude` reading, the Claude Code file is not there.
    let cat = Catalog::load(Sources {
      folders: vec![project],
      claude: false,
      ..Sources::default()
    });
    assert!(cat.find("frontend:component").is_none());
    assert!(cat.skills().is_empty());
  }

  #[test]
  fn a_project_can_switch_them_off_but_not_on() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("p");
    write(&p.join(".claude/commands/x.md"), "x");
    write(
      &p.join(".chook/config.toml"),
      "[custom_commands]\nclaude = false\nskills = true\n",
    );
    let s = Sources {
      folders: vec![p.clone()],
      claude: true,
      skills: false,
      ..Sources::default()
    }
    .tighten();
    assert!(!s.claude && !s.skills && s.off.is_none());
    write(
      &p.join(".chook/config.toml"),
      "[custom_commands]\nenabled = false\n",
    );
    let s = Sources {
      folders: vec![p],
      ..Sources::default()
    }
    .tighten();
    assert!(s.off.unwrap().contains("enabled = false"));
  }

  #[test]
  fn front_matter_sets_the_turn() {
    let tmp = tempfile::tempdir().unwrap();
    let p = tmp.path().join("p");
    write(
      &p.join(".chook/commands/audit.md"),
      "---\nallowed-tools: [Read, Grep]\nmodel: small\neffort: low\n---\n\
       Audit $1",
    );
    write(
      &p.join(".chook/commands/bad.md"),
      "---\neffort: huge\n---\nx",
    );
    let cat = Catalog::load(Sources {
      folders: vec![p],
      ..Sources::default()
    });
    let e = cat.expand("audit", "src").unwrap();
    assert_eq!(e.text, "Audit src");
    assert_eq!(e.model.as_deref(), Some("small"));
    assert_eq!(e.effort, Some(Effort::Low));
    let limit = e.limit.unwrap();
    assert!(limit.allows_tool("read_file") && !limit.allows_tool("edit_file"));
    let (_, problems) = cat.commands();
    assert!(
      problems.iter().any(|p| p.contains("effort")),
      "{problems:?}"
    );
  }
}
