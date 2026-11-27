//! The vocabulary of the memory: regions, kinds, relations, access, and the
//! context a session opens the memory in.

use std::fmt;
use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

/// Where a fact lives, which decides who sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RegionKind {
  /// Applies everywhere: the user's preferences and habits.
  Global,
  /// One repository.
  Project,
  /// One chook workspace (a helper's clone, later multi-repo workspaces).
  Workspace,
  /// One conversation; never in the start-up index.
  Session,
}

impl RegionKind {
  pub const ALL: [RegionKind; 4] = [
    RegionKind::Global,
    RegionKind::Project,
    RegionKind::Workspace,
    RegionKind::Session,
  ];

  pub fn as_str(self) -> &'static str {
    match self {
      RegionKind::Global => "global",
      RegionKind::Project => "project",
      RegionKind::Workspace => "workspace",
      RegionKind::Session => "session",
    }
  }

  /// Parses a region name; `user` is accepted for `global` (the scope's
  /// old name, and what Claude Code's memory calls it).
  pub fn parse(text: &str) -> Result<RegionKind> {
    Ok(match text.trim().to_ascii_lowercase().as_str() {
      "global" | "user" => RegionKind::Global,
      "project" => RegionKind::Project,
      "workspace" => RegionKind::Workspace,
      "session" => RegionKind::Session,
      other => bail!(
        "unknown region `{other}`; use global, project, workspace or session"
      ),
    })
  }

  fn bit(self) -> u8 {
    match self {
      RegionKind::Global => 1,
      RegionKind::Project => 2,
      RegionKind::Workspace => 4,
      RegionKind::Session => 8,
    }
  }
}

impl fmt::Display for RegionKind {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(self.as_str())
  }
}

/// A set of region kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RegionSet(u8);

impl RegionSet {
  pub const NONE: RegionSet = RegionSet(0);
  pub const ALL: RegionSet = RegionSet(15);
  pub const GLOBAL: RegionSet = RegionSet(1);
  pub const PROJECT: RegionSet = RegionSet(2);
  pub const WORKSPACE: RegionSet = RegionSet(4);
  pub const SESSION: RegionSet = RegionSet(8);

  pub fn of(kinds: &[RegionKind]) -> RegionSet {
    RegionSet(kinds.iter().fold(0, |acc, k| acc | k.bit()))
  }

  pub fn contains(self, kind: RegionKind) -> bool {
    self.0 & kind.bit() != 0
  }

  pub fn union(self, other: RegionSet) -> RegionSet {
    RegionSet(self.0 | other.0)
  }

  pub fn intersect(self, other: RegionSet) -> RegionSet {
    RegionSet(self.0 & other.0)
  }

  pub fn is_empty(self) -> bool {
    self.0 == 0
  }

  pub fn kinds(self) -> Vec<RegionKind> {
    RegionKind::ALL
      .into_iter()
      .filter(|k| self.contains(*k))
      .collect()
  }
}

/// What a handle may read and write. Enforced by [`super::Memory`] for
/// every operation, by the tool definitions (write tools and regions a
/// handle may not use are not offered), and below that by SQLite: a handle
/// without write access opens the file read-only, and a handle confined to
/// some regions installs connection-local triggers that abort any write
/// outside them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryAccess {
  pub read: RegionSet,
  pub write: RegionSet,
}

impl MemoryAccess {
  /// The main agent: reads and writes every region of its context.
  pub fn main() -> MemoryAccess {
    MemoryAccess {
      read: RegionSet::ALL,
      write: RegionSet::ALL,
    }
  }

  /// A helper agent: reads global, project and its workspace; writes only
  /// its own workspace (and its session).
  pub fn helper() -> MemoryAccess {
    MemoryAccess {
      read: RegionSet::ALL,
      write: RegionSet::WORKSPACE.union(RegionSet::SESSION),
    }
  }

  /// Reading only (plan mode, `--memory stats`); the file is opened with
  /// `SQLITE_OPEN_READ_ONLY`.
  pub fn read_only() -> MemoryAccess {
    MemoryAccess {
      read: RegionSet::ALL,
      write: RegionSet::NONE,
    }
  }

  pub fn can_write(&self, kind: RegionKind) -> bool {
    self.write.contains(kind)
  }

  pub fn is_full(&self) -> bool {
    self.write == RegionSet::ALL && self.read == RegionSet::ALL
  }
}

/// What a fact is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
  /// Who the user is: role, preferences, habits.
  User,
  /// A correction or guidance from the user, with why and how to apply it.
  Feedback,
  /// A decision, constraint or state of the project not visible in code.
  Project,
  /// Where something lives (a dashboard, a document, a machine).
  Reference,
  /// Anything else.
  Note,
}

impl Kind {
  pub const ALL: [Kind; 5] = [
    Kind::User,
    Kind::Feedback,
    Kind::Project,
    Kind::Reference,
    Kind::Note,
  ];

  pub fn as_str(self) -> &'static str {
    match self {
      Kind::User => "user",
      Kind::Feedback => "feedback",
      Kind::Project => "project",
      Kind::Reference => "reference",
      Kind::Note => "note",
    }
  }

  pub fn parse(text: &str) -> Result<Kind> {
    let text = text.trim().to_ascii_lowercase();
    match Kind::ALL.into_iter().find(|k| k.as_str() == text) {
      Some(kind) => Ok(kind),
      None => bail!(
        "unknown kind `{text}`; use user, feedback, project, reference or note"
      ),
    }
  }
}

impl fmt::Display for Kind {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(self.as_str())
  }
}

/// How two facts are related. `About` links a fact to an entity (a file,
/// module, person, tool or topic) rather than to another fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Rel {
  Relates,
  Supersedes,
  About,
  Contradicts,
  PartOf,
}

impl Rel {
  pub fn as_str(self) -> &'static str {
    match self {
      Rel::Relates => "relates",
      Rel::Supersedes => "supersedes",
      Rel::About => "about",
      Rel::Contradicts => "contradicts",
      Rel::PartOf => "part_of",
    }
  }

  pub fn parse(text: &str) -> Result<Rel> {
    Ok(
      match text.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "relates" | "related" => Rel::Relates,
        "supersedes" => Rel::Supersedes,
        "about" => Rel::About,
        "contradicts" => Rel::Contradicts,
        "part_of" => Rel::PartOf,
        other => bail!(
          "unknown relation `{other}`; use relates, contradicts, part_of or \
         about"
        ),
      },
    )
  }
}

impl fmt::Display for Rel {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(self.as_str())
  }
}

/// What kind of thing an entity is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum EntityKind {
  File,
  Module,
  Person,
  Tool,
  Topic,
}

impl EntityKind {
  pub fn as_str(self) -> &'static str {
    match self {
      EntityKind::File => "file",
      EntityKind::Module => "module",
      EntityKind::Person => "person",
      EntityKind::Tool => "tool",
      EntityKind::Topic => "topic",
    }
  }

  pub fn parse(text: &str) -> Option<EntityKind> {
    Some(match text {
      "file" => EntityKind::File,
      "module" => EntityKind::Module,
      "person" => EntityKind::Person,
      "tool" => EntityKind::Tool,
      "topic" => EntityKind::Topic,
      _ => return None,
    })
  }
}

/// Something facts can be about, e.g. `file:src/agent.rs`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Entity {
  pub kind: EntityKind,
  pub key: String,
}

impl Entity {
  /// Parses `kind:key`; without a known kind prefix, path-like text is a
  /// file and anything else a topic.
  pub fn parse(text: &str) -> Result<Entity> {
    let text = text.trim();
    if text.is_empty() {
      bail!("an empty entity");
    }
    if text.chars().count() > 200 || text.contains('\n') {
      bail!("entity `{text}` is too long or has several lines");
    }
    if let Some((kind, key)) = text.split_once(':')
      && let Some(kind) = EntityKind::parse(&kind.to_ascii_lowercase())
    {
      let key = key.trim();
      if key.is_empty() {
        bail!("entity `{text}` has no name after the colon");
      }
      return Ok(Entity::new(kind, key));
    }
    if super::recall::looks_like_path(text) {
      Ok(Entity::new(EntityKind::File, text))
    } else {
      Ok(Entity::new(EntityKind::Topic, text))
    }
  }

  /// File keys use `/` and no leading `./`; other keys are lower case.
  pub fn new(kind: EntityKind, key: &str) -> Entity {
    let key = match kind {
      EntityKind::File => {
        let key = key.replace('\\', "/");
        key.trim_start_matches("./").to_string()
      }
      _ => key.to_lowercase(),
    };
    Entity { kind, key }
  }
}

impl fmt::Display for Entity {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(f, "{}:{}", self.kind.as_str(), self.key)
  }
}

/// A repository, as the session knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRef {
  /// The project folder (the sandbox root).
  pub root: PathBuf,
  /// The URL of its `origin` remote, so that moved and second clones find
  /// the same memory. [`ProjectRef::detect`] reads it from `.git/config`.
  pub remote: Option<String>,
  /// A display name; default: the remote's last path part, else the
  /// folder name.
  pub name: Option<String>,
}

impl ProjectRef {
  /// A project without a remote: keyed by its canonical folder.
  pub fn at(root: &Path) -> ProjectRef {
    ProjectRef {
      root: root.to_path_buf(),
      remote: None,
      name: None,
    }
  }

  /// Reads the `origin` remote of the git repository at `root`, if any,
  /// without running git (it must work under Landlock).
  pub fn detect(root: &Path) -> ProjectRef {
    ProjectRef {
      root: root.to_path_buf(),
      remote: super::project::origin_url(root),
      name: None,
    }
  }

  pub fn with_remote(mut self, remote: &str) -> ProjectRef {
    self.remote = Some(remote.to_string());
    self
  }

  pub fn with_name(mut self, name: &str) -> ProjectRef {
    self.name = Some(name.to_string());
    self
  }
}

/// A chook workspace: a helper's folder `<workspaces_dir>/<name>/`, or a
/// multi-repo workspace. Keyed by name and folder; it belongs to one or
/// more projects.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceRef {
  pub name: String,
  pub dir: PathBuf,
  pub projects: Vec<ProjectRef>,
}

impl WorkspaceRef {
  pub fn new(name: &str, dir: &Path, projects: Vec<ProjectRef>) -> Self {
    WorkspaceRef {
      name: name.to_string(),
      dir: dir.to_path_buf(),
      projects,
    }
  }
}

/// Where a session runs, which decides the regions it sees.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Context {
  /// The session's own project (a plain session in a repository).
  pub project: Option<ProjectRef>,
  /// The workspace the session runs in, if any.
  pub workspace: Option<WorkspaceRef>,
  /// An id for the conversation, for session-scoped notes.
  pub session: Option<String>,
}

impl Context {
  /// No project: only the global region.
  pub fn global() -> Context {
    Context::default()
  }

  pub fn project(project: ProjectRef) -> Context {
    Context {
      project: Some(project),
      ..Context::default()
    }
  }

  pub fn workspace(workspace: WorkspaceRef) -> Context {
    Context {
      workspace: Some(workspace),
      ..Context::default()
    }
  }

  pub fn with_session(mut self, id: &str) -> Context {
    self.session = Some(id.to_string());
    self
  }
}
