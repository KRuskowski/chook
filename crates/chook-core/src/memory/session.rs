//! The memory of one chook session: the instruction files and the
//! remembered facts, opened once at the start (before the Landlock lock,
//! which hides the config folder) and shared by the agent (the tools and
//! the system prompt) and the engine (`/memory`, the `memory/*` protocol
//! methods, the end of the session).
//!
//! Where a session runs decides what it sees ([`Context`]):
//!
//! - a plain session sees global + its project;
//! - a session in a workspace sees global + the workspace + the projects
//!   it belongs to. A session is in a workspace when [`WORKSPACE_ENV`]
//!   names one (the supervisor sets it for helpers; other tools that make
//!   takt-style workspaces may set it too), or when the folder above the
//!   project folder holds a chook workspace's `workspace.json`. The
//!   workspace is that folder above; its project is the repository the
//!   clone was made from (its `origin`, when that is a local folder), so a
//!   helper and its parent share the project's memory.
//!
//! A helper opens the main session's memory folder ([`DIR_ENV`], set by
//! the supervisor) with [`MemoryAccess::helper`]: it reads global,
//! project and its workspace and writes only its workspace. Without that
//! variable a helper has no memory at all, rather than one of its own.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};

use anyhow::Result;
use serde_json::Value;

use super::engine::{DIR_ENV, Memory, dir};
use super::instructions::{self, Trust};
use super::project::{canonical, origin_url};
use super::tools;
use super::types::{Context, MemoryAccess, ProjectRef, WorkspaceRef};
use crate::settings::MemorySettings;

/// Names the workspace a session runs in (the supervisor sets it for
/// helpers).
pub const WORKSPACE_ENV: &str = "CHOOK_MEMORY_WORKSPACE";
/// The project folder whose memory a helper shares (the supervisor sets
/// it): a helper of a project with several repositories works in a
/// folder of clones, which cannot tell.
pub const PROJECT_ENV: &str = "CHOOK_MEMORY_PROJECT";

/// The memory of a session; see the module docs.
pub struct SessionMemory {
  /// The database handle; `None` when the memory is off or could not be
  /// opened.
  memory: Option<Mutex<Memory>>,
  /// The memory folder, when the database is open: it must stay
  /// writable under Landlock (the WAL files live next to the database)
  /// and out of the file tools' reach.
  pub dir: Option<PathBuf>,
  /// The instruction files, rendered for the system prompt.
  instructions: String,
  /// The instruction files as shown to the user (`CHOOK.md`,
  /// `~/.config/chook/CHOOK.md`).
  pub instruction_files: Vec<String>,
  /// The `## Memory index` part of the system prompt, as of the start
  /// (or the last [`SessionMemory::refresh`]).
  index: Mutex<String>,
  pub budget: usize,
  /// The session's project.
  pub project: Option<ProjectRef>,
  /// The workspace the session runs in, if any.
  pub workspace: Option<WorkspaceRef>,
  /// Why the memory is off (a setting, or an error opening it).
  pub off: Option<String>,
  /// The id of this run's session region.
  pub session: String,
}

impl SessionMemory {
  /// A session without memory or instructions.
  pub fn none(why: &str) -> SessionMemory {
    SessionMemory {
      memory: None,
      dir: None,
      instructions: String::new(),
      instruction_files: Vec::new(),
      index: Mutex::new(String::new()),
      budget: 0,
      project: None,
      workspace: None,
      off: Some(why.to_string()),
      session: String::new(),
    }
  }

  /// Collects the instruction files and opens the memory in `data_dir`
  /// for a session in `root` (canonical), started in `cwd`. Never fails:
  /// a memory that cannot be opened is off, and [`SessionMemory::off`]
  /// says why. Call it before the Landlock lock.
  pub fn open(
    settings: &MemorySettings,
    root: &Path,
    cwd: &Path,
    data_dir: &Path,
  ) -> SessionMemory {
    let helper = crate::helpers::is_helper();
    let mut out = SessionMemory::none("");
    out.off = settings.off.clone();
    out.budget = settings.budget;
    out.session = session_id();
    if settings.instructions {
      let files = instructions::collect(&settings.sources, root, cwd);
      out.instructions = instructions::render(&files, root);
      out.instruction_files = files
        .files
        .iter()
        .map(|f| shown_path(&f.path, f.trust, root))
        .collect();
    }
    if !settings.enabled {
      return out;
    }
    if helper && std::env::var_os(DIR_ENV).is_none_or(|d| d.is_empty()) {
      out.off = Some(
        "a helper uses its parent's memory, and none was passed to it"
          .to_string(),
      );
      return out;
    }
    let (ctx, source) = context(root, &out.session);
    let access = if helper {
      MemoryAccess::helper()
    } else {
      MemoryAccess::main()
    };
    let folder = dir(data_dir);
    match Memory::open(&folder, &ctx, access, &source) {
      Ok(memory) => {
        *out.index.get_mut().unwrap_or_else(|e| e.into_inner()) =
          tools::index_section(&memory, out.budget);
        out.memory = Some(Mutex::new(memory));
        out.dir = Some(canonical(&folder));
        out.off = None;
      }
      Err(e) => out.off = Some(format!("cannot open the memory: {e:#}")),
    }
    out.project = ctx.project.or_else(|| {
      ctx
        .workspace
        .as_ref()
        .and_then(|w| w.projects.first().cloned())
    });
    out.workspace = ctx.workspace;
    out
  }

  /// True when the remembered facts are there to read and save.
  pub fn is_on(&self) -> bool {
    self.memory.is_some()
  }

  /// The database, locked; `None` when the memory is off.
  pub fn lock(&self) -> Option<MutexGuard<'_, Memory>> {
    self
      .memory
      .as_ref()
      .map(|m| m.lock().unwrap_or_else(|e| e.into_inner()))
  }

  /// Like [`SessionMemory::lock`], with an error that says why there is
  /// no memory.
  pub fn get(&self) -> Result<MutexGuard<'_, Memory>> {
    self.lock().ok_or_else(|| {
      anyhow::anyhow!(
        "the memory is off{}",
        self
          .off
          .as_deref()
          .map(|w| format!(" ({w})"))
          .unwrap_or_default()
      )
    })
  }

  /// What the handle may do.
  pub fn access(&self) -> Option<MemoryAccess> {
    self.lock().map(|m| m.access())
  }

  /// The instruction files for the system prompt (empty without any).
  pub fn instructions(&self) -> &str {
    &self.instructions
  }

  /// The memory part of the system prompt: how to use the memory, then
  /// the index. `write` is false when the session may not change the
  /// memory now (plan mode, a `memory:write` deny rule). Empty when the
  /// memory is off.
  pub fn prompt(&self, write: bool) -> String {
    let Some(m) = self.lock() else {
      return String::new();
    };
    let access = if write {
      m.access()
    } else {
      MemoryAccess::read_only()
    };
    let mut text = tools::guidance(&access, m.readable_regions());
    text.push_str(&self.index.lock().unwrap_or_else(|e| e.into_inner()));
    text
  }

  /// The tool definitions; the write tools only with `write`.
  pub fn definitions(&self, write: bool) -> Vec<Value> {
    let Some(m) = self.lock() else {
      return Vec::new();
    };
    if write {
      m.tool_definitions()
    } else {
      tools::definitions(&MemoryAccess::read_only(), m.readable_regions())
    }
  }

  /// Runs a memory tool call (see [`tools::call`]).
  pub fn call(&self, name: &str, arguments: &str) -> String {
    match self.lock() {
      Some(mut m) => tools::call(&mut m, name, arguments)
        .unwrap_or_else(|| format!("Error: {name} is not a memory tool.")),
      None => "Error: the memory is off in this session.".to_string(),
    }
  }

  /// Takes a new snapshot of the index for the system prompt (a new
  /// conversation sees what the last one saved).
  pub fn refresh(&self) {
    if let Some(m) = self.lock() {
      let index = tools::index_section(&m, self.budget);
      *self.index.lock().unwrap_or_else(|e| e.into_inner()) = index;
    }
  }

  /// How many facts the index in the system prompt lists.
  pub fn facts_loaded(&self) -> usize {
    self
      .index
      .lock()
      .unwrap_or_else(|e| e.into_inner())
      .lines()
      .filter(|l| l.starts_with("- ["))
      .count()
  }

  /// The short line under the banner: `memory: 4 facts · instructions:
  /// CHOOK.md`. `None` when there is nothing worth a line.
  pub fn note(&self) -> Option<String> {
    let mut parts = Vec::new();
    if self.is_on() {
      let n = self.facts_loaded();
      if n > 0 {
        parts.push(format!(
          "memory: {n} fact{} (/memory)",
          if n == 1 { "" } else { "s" }
        ));
      }
    } else if let Some(why) = &self.off
      && why.starts_with("cannot open")
    {
      parts.push(format!("memory off: {why}"));
    }
    if !self.instruction_files.is_empty() {
      parts.push(format!(
        "instructions: {}",
        self.instruction_files.join(", ")
      ));
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
  }

  /// Deletes this run's session notes (at the end of the session).
  pub fn end_session(&self) -> usize {
    self
      .lock()
      .and_then(|mut m| m.end_session().ok())
      .unwrap_or(0)
  }

  /// The workspace of a helper of this session, named `name` in
  /// `workspaces_dir`, as the helper itself sees it.
  pub fn helper_workspace(
    &self,
    name: &str,
    workspaces_dir: &Path,
  ) -> WorkspaceRef {
    WorkspaceRef::new(
      name,
      &canonical(&workspaces_dir.join(name)),
      self.project.iter().cloned().collect(),
    )
  }
}

/// An id for this run's session region: time and process.
fn session_id() -> String {
  format!(
    "{}-{}",
    chrono::Utc::now().format("%Y%m%dT%H%M%S%.3f"),
    std::process::id()
  )
}

/// The context of a session in `root`, and the source its writes are
/// recorded under.
fn context(root: &Path, session: &str) -> (Context, String) {
  let helper = crate::helpers::is_helper();
  let named = std::env::var(WORKSPACE_ENV)
    .ok()
    .filter(|n| !n.trim().is_empty());
  let parent = root.parent().filter(|p| p.parent().is_some());
  let detected = parent
    .filter(|p| p.join(crate::workspace::META_FILE).is_file())
    .and_then(|p| p.file_name())
    .map(|n| n.to_string_lossy().into_owned());
  let workspace = match (named.or(detected), parent) {
    // A helper with several repositories is locked into the workspace
    // folder itself.
    (Some(name), _)
      if root
        .file_name()
        .is_some_and(|f| f.to_string_lossy() == name) =>
    {
      Some((name, root.to_path_buf()))
    }
    (Some(name), Some(dir)) => Some((name, dir.to_path_buf())),
    _ => None,
  };
  let ctx = match workspace {
    Some((name, dir)) => {
      let project = std::env::var_os(PROJECT_ENV)
        .filter(|_| helper)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_dir())
        .map(|p| ProjectRef::detect(&canonical(&p)))
        .unwrap_or_else(|| upstream_project(root));
      Context::workspace(WorkspaceRef::new(&name, &dir, vec![project]))
    }
    None => Context::project(ProjectRef::detect(root)),
  };
  let source = match (&ctx.workspace, helper) {
    (Some(ws), true) => ws.name.clone(),
    _ => "main".to_string(),
  };
  (ctx.with_session(session), source)
}

/// The project a clone in a workspace belongs to: the repository its
/// `origin` points at when that is a local folder (`git clone --local`),
/// else the clone itself.
pub fn upstream_project(root: &Path) -> ProjectRef {
  let local = origin_url(root).and_then(|url| {
    let path = PathBuf::from(url.strip_prefix("file://").unwrap_or(&url));
    (path.is_absolute() && path.join(".git").exists()).then_some(path)
  });
  match local {
    Some(path) => ProjectRef::detect(&canonical(&path)),
    None => ProjectRef::detect(root),
  }
}

/// How an instruction file is named to the user: relative to the
/// project for the repository's, with `~` for the home folder otherwise.
fn shown_path(path: &Path, trust: Trust, root: &Path) -> String {
  if trust == Trust::Repository
    && let Ok(rel) = path.strip_prefix(root)
  {
    return rel.display().to_string();
  }
  if let Some(home) = dirs::home_dir()
    && let Ok(rel) = path.strip_prefix(&home)
  {
    return format!("~/{}", rel.display());
  }
  path.display().to_string()
}

#[cfg(test)]
mod tests {
  use super::*;

  fn settings() -> MemorySettings {
    MemorySettings {
      enabled: true,
      instructions: true,
      budget: 4_000,
      off: None,
      sources: Default::default(),
    }
  }

  #[test]
  fn a_clone_in_a_workspace_shares_its_source_project() {
    let tmp = tempfile::tempdir().unwrap();
    let base = canonical(tmp.path());
    let main = base.join("main");
    std::fs::create_dir_all(main.join(".git")).unwrap();
    std::fs::write(
      main.join(".git/config"),
      "[remote \"origin\"]\n  url = https://example.org/me/main.git\n",
    )
    .unwrap();
    let ws = base.join("ws/main-fix");
    let clone = ws.join("main");
    std::fs::create_dir_all(clone.join(".git")).unwrap();
    std::fs::write(
      clone.join(".git/config"),
      format!("[remote \"origin\"]\n  url = {}\n", main.display()),
    )
    .unwrap();
    std::fs::write(ws.join(crate::workspace::META_FILE), "{}").unwrap();
    let (ctx, source) = context(&clone, "s1");
    let w = ctx.workspace.expect("a workspace");
    assert_eq!(w.name, "main-fix");
    assert_eq!(w.dir, ws);
    assert_eq!(w.projects[0].root, main);
    assert_eq!(
      w.projects[0].remote.as_deref(),
      Some("https://example.org/me/main.git")
    );
    assert_eq!(source, "main");
    assert_eq!(ctx.session.as_deref(), Some("s1"));
    // The main checkout itself is a plain project session.
    let (ctx, _) = context(&main, "s2");
    assert!(ctx.workspace.is_none());
    assert_eq!(ctx.project.unwrap().root, main);
  }

  #[test]
  fn opens_with_instructions_index_and_session_notes() {
    let tmp = tempfile::tempdir().unwrap();
    let base = canonical(tmp.path());
    let root = base.join("proj");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("CHOOK.md"), "Use tabs.").unwrap();
    let data = base.join("data");
    let m = SessionMemory::open(&settings(), &root, &root, &data);
    assert!(m.is_on(), "{:?}", m.off);
    assert_eq!(m.dir.as_deref(), Some(data.join("memory").as_path()));
    assert!(m.instructions().contains("Use tabs."));
    assert!(m.instructions().contains("from the repository (CHOOK.md)"));
    assert!(m.instruction_files.contains(&"CHOOK.md".to_string()));
    assert_eq!(m.facts_loaded(), 0);
    let saved = m.call(
      "remember",
      r#"{"name":"uses-tabs","description":"The project indents with tabs",
          "body":"x"}"#,
    );
    assert!(saved.starts_with("Saved [uses-tabs]"), "{saved}");
    let note = m.call(
      "remember",
      r#"{"name":"scratch","description":"A note for now","body":"",
          "region":"session"}"#,
    );
    assert!(note.contains("in session"), "{note}");
    // The snapshot changes only on refresh.
    assert!(!m.prompt(true).contains("uses-tabs"));
    m.refresh();
    assert!(m.prompt(true).contains("[uses-tabs]"));
    assert!(!m.prompt(true).contains("[scratch]"));
    assert_eq!(m.facts_loaded(), 1);
    assert!(m.prompt(false).contains("can only read the memory"));
    let names = |defs: Vec<Value>| -> Vec<String> {
      defs
        .iter()
        .map(|d| d["function"]["name"].as_str().unwrap().to_string())
        .collect()
    };
    assert!(names(m.definitions(true)).contains(&"remember".to_string()));
    assert_eq!(names(m.definitions(false)), ["recall", "memory_get"]);
    assert_eq!(
      m.note().unwrap(),
      "memory: 1 fact (/memory) · instructions: \
                                   CHOOK.md"
    );
    assert_eq!(m.end_session(), 1);
    let off = MemorySettings {
      enabled: false,
      instructions: false,
      off: Some("--no-memory".into()),
      ..settings()
    };
    let m = SessionMemory::open(&off, &root, &root, &data);
    assert!(!m.is_on() && m.instructions().is_empty());
    assert!(m.prompt(true).is_empty() && m.definitions(true).is_empty());
    assert_eq!(m.off.as_deref(), Some("--no-memory"));
    assert_eq!(m.note(), None);
  }
}
