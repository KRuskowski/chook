//! Workspaces for helper agents, modelled on takt: the project the user
//! runs chook in is the *root*, and every helper works in its own folder
//! made with `git clone --local`, on its own branch. No git worktrees.
//!
//! A project is one git repository, or several (a folder holding several
//! repositories, or a repository with sibling repositories named in its
//! `.chook/config.toml`, see [`repo_set`]). A workspace of a project with
//! several repositories holds one clone of each, all on the same branch:
//!
//! ```text
//! <workspaces_dir>/
//!   .registry/<name>.json   the record of each workspace (crate::registry)
//!   <name>/                 one per helper, name = <project>-<task slug>
//!     workspace.json        a copy of the record, for other tools
//!     .chook/               the helper's own chook data folder and log
//!     <repo>/               a clone; one per repository of the project
//!     CHOOK.md              with several repositories: what is where
//! ```
//!
//! A helper of a one-repository project is locked into its clone; with
//! several repositories it is locked into the workspace folder.
//!
//! Only the supervisor (see [`crate::supervisor`]) calls the functions that
//! run git. Every git call is an argument vector, never a shell line, and
//! every path is derived from a name checked by [`validate_name`] below the
//! workspaces folder, or from the root's repositories.
//!
//! Git in a workspace runs with hooks and the file system monitor switched
//! off, so a file planted in a clone cannot make the supervisor run it.
//! (The file tools already refuse to write inside `.git`.)

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use anyhow::{Context, Result, anyhow, bail};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

/// The metadata file in each workspace folder.
pub const META_FILE: &str = "workspace.json";
/// The helper's own chook data folder inside a workspace folder.
pub const DATA_DIR: &str = ".chook";
/// The helper's stderr, inside [`DATA_DIR`].
pub const LOG_FILE: &str = "helper.log";
/// The folder in chook's data folder with copies of helpers' unmerged
/// work that was deleted without asking (see [`Workspaces::keep_copy`]).
pub const KEPT_DIR: &str = "discarded";
/// What a kept copy says about itself.
pub const KEPT_README: &str = "README.txt";
/// Where the root receives a workspace's branch for the merge.
const INCOMING: &str = "refs/chook/incoming";
/// Where a clone receives the project's current commit, to see whether
/// the project has the helper's work already (see
/// [`Workspaces::integrated`]).
const PROJECT_REF: &str = "refs/chook/project";
/// Longest workspace name.
const MAX_NAME: usize = 64;
/// Longest task slug in a generated name.
const MAX_SLUG: usize = 32;

/// Where a helper is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
  /// The workspace exists; no helper was started in it yet.
  Created,
  /// Waiting for a free slot (`max_agents`).
  Queued,
  Running,
  /// The helper finished and answered.
  Done,
  /// The helper exited with an error or could not start.
  Failed,
  /// The helper ran out of time and was stopped.
  Timeout,
  /// chook stopped while the helper was queued or running.
  Interrupted,
  /// Its changes were merged into the root.
  Merged,
  /// Its folder was deleted; the record stays until it is pruned.
  Dropped,
}

impl State {
  pub fn name(self) -> &'static str {
    match self {
      State::Created => "created",
      State::Queued => "queued",
      State::Running => "running",
      State::Done => "done",
      State::Failed => "failed",
      State::Timeout => "timeout",
      State::Interrupted => "interrupted",
      State::Merged => "merged",
      State::Dropped => "dropped",
    }
  }

  /// Queued or running.
  pub fn active(self) -> bool {
    matches!(self, State::Queued | State::Running)
  }

  /// A helper ran in it and ended; it can be looked at, merged, resumed.
  pub fn finished(self) -> bool {
    matches!(
      self,
      State::Done | State::Failed | State::Timeout | State::Interrupted
    )
  }

  /// Whether a workspace in this state may go to `next`. The life of a
  /// workspace: created, queued, running, then done, failed, timeout or
  /// interrupted; from there merged, resumed (queued again) or dropped;
  /// a merged one can only be dropped. A dropped one stays dropped until
  /// its record is pruned.
  pub fn can_become(self, next: State) -> bool {
    use State::*;
    matches!(
      (self, next),
      (Created, Queued | Running | Interrupted | Failed | Dropped)
        | (Queued, Running | Interrupted | Failed)
        | (Running, Done | Failed | Timeout | Interrupted)
        | (
          Done | Failed | Timeout | Interrupted,
          Queued | Merged | Dropped
        )
        | (Merged, Dropped)
    )
  }
}

/// One repository of a project, as helpers see it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoSpec {
  /// Its folder name in a workspace (a checked name).
  pub name: String,
  /// The repository itself (canonical).
  pub path: PathBuf,
  /// A read-only folder of the project: helpers get to read the
  /// repository itself, never a copy of it (see [`RepoMeta::shared`]).
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub read_only: bool,
}

/// A repository of a workspace with several (see [`Meta::repos`]).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RepoMeta {
  /// Folder name of the clone in the workspace folder.
  pub name: String,
  /// The repository it was cloned from.
  pub source: PathBuf,
  /// The commit of the source the clone started from.
  pub base_commit: String,
  /// The source's branch at that time; `None` when detached.
  #[serde(default)]
  pub base_branch: Option<String>,
  /// The merge commit in the source, once merged.
  #[serde(default)]
  pub merged: Option<String>,
  /// Not copied: the helper reads the repository itself, read-only (a
  /// read-only folder of the project, or one the model named in
  /// `spawn_agent`'s `read_only`). There is no clone of it in the
  /// workspace, so it has no changes and nothing to merge.
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub shared: bool,
}

/// `workspace.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Meta {
  pub name: String,
  pub task: String,
  #[serde(default)]
  pub model: Option<String>,
  pub state: State,
  /// The project the workspace was cloned from.
  pub root: PathBuf,
  /// Folder name of the clone inside the workspace folder.
  pub repo: String,
  /// The workspace's branch (same as the name).
  pub branch: String,
  /// The commit of the root the clone started from.
  pub base_commit: String,
  /// The root's branch at that time; `None` when detached.
  #[serde(default)]
  pub base_branch: Option<String>,
  pub created: DateTime<Local>,
  #[serde(default)]
  pub started: Option<DateTime<Local>>,
  #[serde(default)]
  pub finished: Option<DateTime<Local>>,
  /// The helper's final answer.
  #[serde(default)]
  pub summary: Option<String>,
  #[serde(default)]
  pub error: Option<String>,
  /// Files changed since the base commit, once the helper finished.
  #[serde(default)]
  pub files_changed: Option<usize>,
  /// How the helper was confined, from its own startup line.
  #[serde(default)]
  pub lock: Option<String>,
  /// The short name the model gave the helper (`login`), unique in the
  /// session that started it.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub short_name: Option<String>,
  /// With several repositories: each clone, in merge order. Empty for a
  /// workspace of a one-repository project, whose clone is `repo`.
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub repos: Vec<RepoMeta>,
  /// The conversation that started it.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub session: Option<String>,
  /// Last change of the record.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub updated: Option<DateTime<Local>>,
  /// The last task or message it got, when it was resumed.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub last_task: Option<String>,
  /// Found on disk without a record (from an older chook) and taken in.
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub adopted: bool,
}

impl Meta {
  /// True for a workspace with several repositories.
  pub fn multi(&self) -> bool {
    !self.repos.is_empty()
  }

  /// Every repository of the workspace: [`Meta::repos`], or the one clone
  /// of a one-repository workspace.
  pub fn repo_list(&self) -> Vec<RepoMeta> {
    if self.multi() {
      return self.repos.clone();
    }
    vec![RepoMeta {
      name: self.repo.clone(),
      source: self.root.clone(),
      base_commit: self.base_commit.clone(),
      base_branch: self.base_branch.clone(),
      merged: None,
      shared: false,
    }]
  }

  /// The repositories the workspace has a clone of: all but the shared
  /// ones (see [`RepoMeta::shared`]).
  pub fn clones(&self) -> Vec<RepoMeta> {
    self.repo_list().into_iter().filter(|r| !r.shared).collect()
  }

  /// True when the helper reads some repositories of the project itself
  /// instead of a copy (see [`RepoMeta::shared`]).
  pub fn has_shared(&self) -> bool {
    self.repos.iter().any(|r| r.shared)
  }

  /// The name the user knows it by: the short name, else the workspace.
  pub fn display_name(&self) -> &str {
    self.short_name.as_deref().unwrap_or(&self.name)
  }

  /// Seconds between start and end (or now, while running).
  pub fn elapsed_secs(&self) -> Option<i64> {
    let start = self.started?;
    let end = self.finished.unwrap_or_else(Local::now);
    Some((end - start).num_seconds().max(0))
  }
}

/// When a workspace's record last changed: its last update, else when its
/// helper finished, else when it was made.
pub fn last_change(meta: &Meta) -> DateTime<Local> {
  meta.updated.or(meta.finished).unwrap_or(meta.created)
}

/// True for a workspace whose helper finished without its work being
/// merged, and that did not change for `days` days: chook lists it as
/// stale, and `/prune stale` deletes it after asking.
pub fn is_stale(meta: &Meta, days: u32, now: DateTime<Local>) -> bool {
  meta.state.finished()
    && now - last_change(meta) >= chrono::Duration::days(i64::from(days))
}

// Names.

/// Lower-case letters, digits and single dashes, for names and slugs.
pub fn slug(text: &str, max: usize) -> String {
  let mut out = String::new();
  for c in text.chars() {
    let c = c.to_ascii_lowercase();
    if c.is_ascii_alphanumeric() {
      out.push(c);
    } else if !out.is_empty() && !out.ends_with('-') {
      out.push('-');
    }
  }
  if out.len() > max {
    // Cut at a dash when there is one in the second half.
    let cut = &out[..max];
    out = match cut.rfind('-') {
      Some(i) if i > max / 2 => cut[..i].to_string(),
      _ => cut.to_string(),
    };
  }
  out.trim_matches('-').to_string()
}

/// The project part of workspace names: the root folder's name as a slug.
pub fn project_name(root: &Path) -> String {
  let name = root
    .file_name()
    .map(|n| slug(&n.to_string_lossy(), MAX_NAME / 2))
    .unwrap_or_default();
  if name.is_empty() {
    "project".to_string()
  } else {
    name
  }
}

/// A name for a new workspace: `<project>-<slug of hint or task>`. Not
/// checked for collisions; see [`create`].
pub fn propose_name(project: &str, task: &str, hint: Option<&str>) -> String {
  let base = hint
    .map(|h| slug(h, MAX_SLUG))
    .filter(|s| !s.is_empty())
    .unwrap_or_else(|| {
      // The first few words of the task.
      let words: Vec<&str> = task.split_whitespace().take(5).collect();
      slug(&words.join(" "), MAX_SLUG)
    });
  let base = base
    .strip_prefix(&format!("{project}-"))
    .map(str::to_string)
    .unwrap_or(base);
  let base = if base.is_empty() || base == project {
    "helper".to_string()
  } else {
    base
  };
  let name = format!("{project}-{base}");
  slug(&name, MAX_NAME - 4)
}

/// Checks a workspace name that came from outside (the model, the user,
/// the protocol): lower-case ASCII letters, digits, `-` and `_`, starting
/// with a letter or digit, at most 64 characters. That rules out `/`, `\`,
/// `..`, leading dashes (option injection) and anything git would refuse
/// as a branch name.
pub fn validate_name(name: &str) -> Result<()> {
  let ok_char =
    |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || "-_".contains(c);
  let first_ok = name
    .chars()
    .next()
    .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
  if name.is_empty()
    || name.len() > MAX_NAME
    || !first_ok
    || !name.chars().all(ok_char)
    || name.ends_with('-')
  {
    bail!(
      "`{}` is not a valid workspace name (lower-case letters, digits, - \
       and _, at most {MAX_NAME} characters)",
      name.chars().take(80).collect::<String>()
    );
  }
  Ok(())
}

/// Most characters of a helper's short name.
pub const MAX_SHORT_NAME: usize = 24;

/// Checks a helper's short name, which the model chooses: lower-case
/// ASCII letters, digits and single dashes, starting with a letter, at
/// most [`MAX_SHORT_NAME`] characters (`login`, `fix-docs`).
pub fn validate_short_name(name: &str) -> Result<()> {
  let ok = !name.is_empty()
    && name.len() <= MAX_SHORT_NAME
    && name.starts_with(|c: char| c.is_ascii_lowercase())
    && !name.ends_with('-')
    && !name.contains("--")
    && name
      .chars()
      .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
  if !ok {
    bail!(
      "`{}` is not a valid short name for a helper (lower-case letters, \
       digits and dashes, starting with a letter, at most {MAX_SHORT_NAME} \
       characters, e.g. `login`)",
      name.chars().take(40).collect::<String>()
    );
  }
  Ok(())
}

/// Checks a model name before it becomes a command-line argument of a
/// helper: no leading dash, no spaces or control characters.
pub fn validate_model(model: &str) -> Result<()> {
  let ok = |c: char| c.is_ascii_alphanumeric() || "-_.:/@+".contains(c);
  if model.is_empty()
    || model.len() > 128
    || model.starts_with('-')
    || !model.chars().all(ok)
  {
    bail!(
      "`{}` is not a valid model name",
      model.chars().take(80).collect::<String>()
    );
  }
  Ok(())
}

// The repositories of a project.

/// The repositories helpers work on, in merge order, for a project in
/// `root` (canonical):
///
/// - `root` itself when it is a git repository (named like the project);
/// - the folders `listed` in the project's `[workspace] repos`: `.` (the
///   root), a folder below the root (`api`, `libs/core`) or a sibling of
///   the root (`../web`), each the top of a git repository;
/// - when the root is no repository and nothing is listed, every folder
///   directly in it that is one (a folder holding several repositories).
///
/// `order` names repositories that must be merged first, in that order
/// (dependencies first); the others follow in the order above. Checks
/// only the folders (`.git`); the supervisor runs git on each.
pub fn repo_set(
  root: &Path,
  listed: &[String],
  order: &[String],
) -> Result<Vec<RepoSpec>> {
  let mut found: Vec<PathBuf> = Vec::new();
  let is_repo = |p: &Path| p.join(".git").exists();
  if is_repo(root) {
    found.push(root.to_path_buf());
  }
  for entry in listed {
    let path = repo_entry(root, entry)?;
    let path = crate::paths::canonical(&path).with_context(|| {
      format!(
        "[workspace] repos: `{entry}` ({}) does not exist",
        path.display()
      )
    })?;
    if !is_repo(&path) {
      bail!(
        "[workspace] repos: `{entry}` ({}) is not a git repository",
        path.display()
      );
    }
    if !found.contains(&path) {
      found.push(path);
    }
  }
  if listed.is_empty() && found.is_empty() {
    let mut subs: Vec<PathBuf> = std::fs::read_dir(root)
      .map(|d| {
        d.flatten()
          .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
          .map(|e| e.path())
          .filter(|p| is_repo(p))
          .filter_map(|p| crate::paths::canonical(p).ok())
          .collect()
      })
      .unwrap_or_default();
    subs.sort();
    found = subs;
  }
  if found.is_empty() {
    bail!(
      "the project folder is not the top of a git repository and holds \
       none (helpers work in git clones of it)"
    );
  }
  let mut repos: Vec<RepoSpec> = Vec::new();
  for path in found {
    let name = if path == root {
      project_name(root)
    } else {
      path
        .file_name()
        .map(|n| slug(&n.to_string_lossy(), MAX_NAME / 2))
        .unwrap_or_default()
    };
    validate_name(&name).with_context(|| {
      format!(
        "no usable folder name for the repository {}",
        path.display()
      )
    })?;
    if let Some(other) = repos.iter().find(|r| r.name == name) {
      bail!(
        "the repositories {} and {} would both be called `{name}` in a \
         workspace; rename one of the folders",
        other.path.display(),
        path.display()
      );
    }
    repos.push(RepoSpec {
      name,
      path,
      read_only: false,
    });
  }
  let mut ordered = Vec::new();
  for name in order {
    let Some(i) = repos.iter().position(|r| &r.name == name) else {
      let names: Vec<&str> = repos.iter().map(|r| r.name.as_str()).collect();
      bail!(
        "[workspace] order names `{name}`, which is not one of the \
         repositories ({})",
        names.join(", ")
      );
    };
    ordered.push(repos.remove(i));
  }
  ordered.extend(repos);
  Ok(ordered)
}

/// The repositories of a project with several folders (see
/// [`crate::projects`]): every folder that is the top of a git
/// repository, named like the folder (as a workspace name: lower case),
/// in the folders' order with the names in `order` first. Folders that
/// are no repository are left out: helpers work in clones. A read-only
/// folder's repository is marked so: helpers read it where it is,
/// without a copy.
pub fn folder_repos(
  folders: &[crate::projects::Folder],
  order: &[String],
) -> Result<Vec<RepoSpec>> {
  let mut repos: Vec<(String, RepoSpec)> = Vec::new();
  for f in folders {
    if !f.path.join(".git").exists() {
      continue;
    }
    let name = slug(&f.name, MAX_NAME / 2);
    validate_name(&name).with_context(|| {
      format!("no usable repository name for the folder `{}`", f.name)
    })?;
    if let Some((other, _)) = repos.iter().find(|(_, r)| r.name == name) {
      bail!(
        "the folders `{other}` and `{}` would both be called `{name}` in a \
         helper's workspace; rename one of them in the project",
        f.name
      );
    }
    repos.push((
      f.name.clone(),
      RepoSpec {
        name,
        path: f.path.clone(),
        read_only: !f.writable(),
      },
    ));
  }
  if repos.is_empty() {
    bail!(
      "none of the project's folders is the top of a git repository \
       (helpers work in git clones)"
    );
  }
  let mut ordered = Vec::new();
  for name in order {
    if let Some(i) = repos.iter().position(|(folder, _)| folder == name) {
      ordered.push(repos.remove(i).1);
    }
  }
  ordered.extend(repos.into_iter().map(|(_, r)| r));
  Ok(ordered)
}

/// Where an entry of `[workspace] repos` points: `.`, a relative folder
/// below the root without `..`, or `../<name>` next to the root.
fn repo_entry(root: &Path, entry: &str) -> Result<PathBuf> {
  use std::path::Component;
  let text = entry.trim();
  let path = Path::new(text);
  let bad = || {
    anyhow!(
      "[workspace] repos: `{entry}` must be `.`, a folder in the project \
       (`api`) or next to it (`../web`)"
    )
  };
  if text.is_empty() || path.is_absolute() || text.starts_with('~') {
    return Err(bad());
  }
  let parts: Vec<Component> = path.components().collect();
  if parts.iter().all(|c| matches!(c, Component::CurDir)) {
    return Ok(root.to_path_buf());
  }
  match parts.as_slice() {
    [Component::ParentDir, Component::Normal(name)] => {
      root.parent().map(|p| p.join(name)).ok_or_else(bad)
    }
    _ if parts
      .iter()
      .all(|c| matches!(c, Component::Normal(_) | Component::CurDir)) =>
    {
      Ok(root.join(path))
    }
    _ => Err(bad()),
  }
}

// Paths and metadata.

/// The workspaces folder and the project it serves.
#[derive(Debug, Clone)]
pub struct Workspaces {
  /// Canonical root (the user's project).
  pub root: PathBuf,
  /// Canonical workspaces folder.
  pub dir: PathBuf,
  /// The project's repositories, in merge order (see [`repo_set`]).
  pub repos: Vec<RepoSpec>,
  /// One folder per repository in a workspace even when the project is
  /// one repository: the layout of a multi-root project, whose paths
  /// start with the folder's name (see [`folder_repos`]).
  pub per_repo: bool,
}

impl Workspaces {
  /// A project that is one git repository; see [`Workspaces::open_with`].
  pub fn open(root: &Path, dir: &Path) -> Result<Workspaces> {
    let canonical = crate::paths::canonical(root)
      .with_context(|| format!("cannot find {}", root.display()))?;
    let repos = vec![RepoSpec {
      name: project_name(&canonical),
      path: canonical,
      read_only: false,
    }];
    Workspaces::open_with(root, dir, repos)
  }

  /// Checks the folders and each repository (the top of a git
  /// repository, not overlapping the workspaces folder); creates the
  /// workspaces folder.
  pub fn open_with(
    root: &Path,
    dir: &Path,
    repos: Vec<RepoSpec>,
  ) -> Result<Workspaces> {
    let root = crate::paths::canonical(root)
      .with_context(|| format!("cannot find {}", root.display()))?;
    std::fs::create_dir_all(dir)
      .with_context(|| format!("cannot create {}", dir.display()))?;
    let dir = crate::paths::canonical(dir)
      .with_context(|| format!("cannot find {}", dir.display()))?;
    if repos.is_empty() {
      bail!("the project has no git repository for helpers");
    }
    let mut checked: Vec<RepoSpec> = Vec::new();
    for repo in repos {
      validate_name(&repo.name)?;
      if checked.iter().any(|r| r.name == repo.name) {
        bail!("two repositories are called `{}`", repo.name);
      }
      let path = crate::paths::canonical(&repo.path)
        .with_context(|| format!("cannot find {}", repo.path.display()))?;
      is_repo_top(&path)?;
      checked.push(RepoSpec {
        name: repo.name,
        path,
        read_only: repo.read_only,
      });
    }
    for place in std::iter::once(&root).chain(checked.iter().map(|r| &r.path)) {
      if dir.starts_with(place) {
        bail!(
          "the workspaces folder {} is inside the project; set \
           workspaces_dir to a folder outside it",
          dir.display()
        );
      }
      if place.starts_with(&dir) {
        bail!(
          "the project {} is inside the workspaces folder {}",
          place.display(),
          dir.display()
        );
      }
    }
    Ok(Workspaces {
      root,
      dir,
      repos: checked,
      per_repo: false,
    })
  }

  /// Gives every repository its own folder in a workspace, also when
  /// there is only one (see [`Workspaces::per_repo`]).
  pub fn with_folder_per_repo(mut self, on: bool) -> Workspaces {
    self.per_repo = on;
    self
  }

  /// True when new workspaces get a folder per clone (the project is not
  /// exactly one repository at its root, or it has several folders).
  pub fn multi(&self) -> bool {
    self.per_repo || !(self.repos.len() == 1 && self.repos[0].path == self.root)
  }

  /// The configured repository named `name`.
  pub fn repo(&self, name: &str) -> Option<&RepoSpec> {
    self.repos.iter().find(|r| r.name == name)
  }

  pub fn project(&self) -> String {
    project_name(&self.root)
  }

  /// `<dir>/<name>`, after checking the name.
  pub fn path(&self, name: &str) -> Result<PathBuf> {
    validate_name(name)?;
    Ok(self.dir.join(name))
  }

  /// The clone of a one-repository workspace, or the first clone of one
  /// with several.
  pub fn repo_path(&self, meta: &Meta) -> Result<PathBuf> {
    let first = meta
      .clones()
      .into_iter()
      .next()
      .ok_or_else(|| anyhow!("`{}` has no clone", meta.name))?;
    self.clone_path(meta, &first.name)
  }

  /// The clone of repository `repo` in a workspace.
  pub fn clone_path(&self, meta: &Meta, repo: &str) -> Result<PathBuf> {
    validate_name(repo).context("bad repository folder in the record")?;
    Ok(self.path(&meta.name)?.join(repo))
  }

  /// Where the helper is locked in: its clone, or with several
  /// repositories the workspace folder. With shared repositories its
  /// first clone, the first of its folders (see
  /// [`Workspaces::helper_folders`]).
  pub fn helper_root(&self, meta: &Meta) -> Result<PathBuf> {
    if meta.multi() && !meta.has_shared() {
      self.path(&meta.name)
    } else {
      self.repo_path(meta)
    }
  }

  /// The folders of a helper that reads some repositories of the
  /// project itself (see [`RepoMeta::shared`]): each clone, writable,
  /// then each shared repository, read-only, named like the repository,
  /// so that its paths look as in any workspace (`api/src/lib.rs`).
  /// `None` without shared repositories: the helper is locked into
  /// [`Workspaces::helper_root`] alone. A shared repository that is no
  /// longer part of the project is left out.
  pub fn helper_folders(
    &self,
    meta: &Meta,
  ) -> Result<Option<Vec<crate::projects::Folder>>> {
    use crate::projects::{Folder, FolderAccess};
    if !meta.has_shared() {
      return Ok(None);
    }
    let mut folders = Vec::new();
    for r in meta.clones() {
      folders.push(Folder {
        name: r.name.clone(),
        path: self.clone_path(meta, &r.name)?,
        access: FolderAccess::Write,
      });
    }
    for r in meta.repos.iter().filter(|r| r.shared) {
      validate_name(&r.name)?;
      if let Ok(path) = self.source(meta, r) {
        folders.push(Folder {
          name: r.name.clone(),
          path,
          access: FolderAccess::Read,
        });
      }
    }
    Ok(Some(folders))
  }

  /// The helper's data folder in a workspace.
  pub fn data_path(&self, name: &str) -> Result<PathBuf> {
    Ok(self.path(name)?.join(DATA_DIR))
  }

  /// The record of a workspace of this root (see [`crate::registry`]). A
  /// workspace of another project is treated as missing.
  pub fn load(&self, name: &str) -> Result<Meta> {
    validate_name(name)?;
    let meta = self
      .registry()
      .get(name)
      .ok_or_else(|| anyhow!("there is no workspace named `{name}`"))?;
    if meta.name != name || meta.root != self.root {
      bail!("there is no workspace named `{name}` for this project");
    }
    Ok(meta)
  }

  /// Keeps the record (with the time of the change), and a copy in the
  /// workspace folder while there is one. A change of state must follow
  /// [`State::can_become`]. A record that would not change is not written
  /// again. See [`write_meta`] for what is flushed to disk.
  pub fn save(&self, meta: &Meta) -> Result<()> {
    let old = self.registry().get(&meta.name);
    if let Some(old) = &old
      && old.state != meta.state
      && !old.state.can_become(meta.state)
    {
      bail!(
        "`{}` cannot go from {} to {}",
        meta.name,
        old.state.name(),
        meta.state.name()
      );
    }
    let unchanged = old.is_some_and(|old| {
      Meta {
        updated: meta.updated,
        ..old
      } == *meta
    });
    if unchanged {
      return Ok(());
    }
    let mut meta = meta.clone();
    meta.updated = Some(Local::now());
    self.registry().put(&meta)?;
    let folder = self.path(&meta.name)?;
    if folder.is_dir() {
      write_meta(&folder.join(META_FILE), &meta)?;
    }
    Ok(())
  }

  /// All workspaces of this root, oldest first, dropped ones included.
  pub fn list_all(&self) -> Vec<Meta> {
    self
      .registry()
      .list()
      .into_iter()
      .filter(|m| m.root == self.root)
      .collect()
  }

  /// The workspaces of this root that still have their folder, oldest
  /// first.
  pub fn list(&self) -> Vec<Meta> {
    self
      .list_all()
      .into_iter()
      .filter(|m| m.state != State::Dropped)
      .collect()
  }

  pub fn registry(&self) -> crate::registry::Registry {
    crate::registry::Registry::new(&self.dir)
  }
}

pub(crate) fn read_meta(path: &Path) -> Result<Meta> {
  let text = std::fs::read_to_string(path)
    .with_context(|| format!("cannot read {}", path.display()))?;
  serde_json::from_str(&text)
    .with_context(|| format!("cannot parse {}", path.display()))
}

/// Written to a temporary file and renamed, so readers never see half a
/// file, also when chook crashes.
///
/// Only the user's own decisions (merged, also in part, and dropped) are
/// flushed to disk. Everything else in a record is chook's bookkeeping
/// while a helper is made, runs and ends; flushing it made starting a
/// helper seconds slower on a busy disk. After a power loss such a
/// record may be older or empty: an unreadable record counts as missing,
/// and [`Workspaces::adopt`] rebuilds it from the copy in the folder or
/// from the clones themselves (the helper's work is in its clone and its
/// conversation, which are flushed).
pub(crate) fn write_meta(path: &Path, meta: &Meta) -> Result<()> {
  let text = serde_json::to_string_pretty(meta)? + "\n";
  crate::scratch::AtomicWrite::new(path)
    .durable(durable(meta))
    .write(text.as_bytes())
    .with_context(|| format!("cannot write {}", path.display()))
}

/// Whether a record is flushed to disk: see [`write_meta`]. Also once
/// one repository of several is merged, and the rest failed.
fn durable(meta: &Meta) -> bool {
  matches!(meta.state, State::Merged | State::Dropped)
    || meta.repos.iter().any(|r| r.merged.is_some())
}

/// Every workspace in `dir`, of any project, oldest first: the records,
/// and folders with a `workspace.json` but no record (from an older
/// chook). Dropped workspaces are left out.
pub fn list_dir(dir: &Path) -> Vec<Meta> {
  let reg = crate::registry::Registry::new(dir);
  let mut found: Vec<Meta> = reg
    .list()
    .into_iter()
    .filter(|m| m.state != State::Dropped)
    .collect();
  if let Ok(entries) = std::fs::read_dir(dir) {
    for e in entries.flatten() {
      let name = e.file_name().to_string_lossy().into_owned();
      if validate_name(&name).is_err() || found.iter().any(|m| m.name == name) {
        continue;
      }
      if reg.get(&name).is_some() {
        continue;
      }
      if let Ok(meta) = read_meta(&e.path().join(META_FILE))
        && meta.name == name
      {
        found.push(meta);
      }
    }
  }
  found.sort_by_key(|m| m.created);
  found
}

// Git.

/// Hooks and the file system monitor off: nothing in a repository's own
/// files can make git start a program.
#[cfg(windows)]
const NO_HOOKS: &str = "core.hooksPath=NUL";
#[cfg(not(windows))]
const NO_HOOKS: &str = "core.hooksPath=/dev/null";

/// How git is run in a folder.
#[derive(Clone, Copy, PartialEq)]
enum Trust {
  /// A workspace, which a model has written to: no hooks, no monitor,
  /// no signing.
  Workspace,
  /// The user's own project: the user's configuration applies (signing,
  /// hooks), minus the file system monitor.
  Root,
}

fn git_command(dir: &Path, trust: Trust) -> Command {
  let mut cmd = Command::new("git");
  cmd.arg("-C").arg(dir);
  cmd.args(["-c", "core.fsmonitor=false"]);
  if trust == Trust::Workspace {
    cmd.args(["-c", NO_HOOKS, "-c", "commit.gpgsign=false"]);
  }
  cmd
    .env("GIT_TERMINAL_PROMPT", "0")
    .env("LC_ALL", "C")
    .stdin(Stdio::null());
  cmd
}

fn run(mut cmd: Command) -> Result<Output> {
  cmd
    .output()
    .context("cannot run git; is it installed and on PATH?")
}

/// Runs git and returns its trimmed stdout; fails with its stderr.
fn git<S: AsRef<OsStr>>(
  dir: &Path,
  trust: Trust,
  args: &[S],
) -> Result<String> {
  let mut cmd = git_command(dir, trust);
  cmd.args(args);
  let out = run(cmd)?;
  if !out.status.success() {
    bail!("{}", failure_text(&args_text(args), &out));
  }
  Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_string())
}

/// Runs git and returns whether it succeeded, with its output.
fn git_status<S: AsRef<OsStr>>(
  dir: &Path,
  trust: Trust,
  args: &[S],
) -> Result<Output> {
  let mut cmd = git_command(dir, trust);
  cmd.args(args);
  run(cmd)
}

fn args_text<S: AsRef<OsStr>>(args: &[S]) -> String {
  args
    .iter()
    .map(|a| a.as_ref().to_string_lossy().into_owned())
    .collect::<Vec<_>>()
    .join(" ")
}

fn failure_text(what: &str, out: &Output) -> String {
  let mut text = String::from_utf8_lossy(&out.stderr).trim().to_string();
  let stdout = String::from_utf8_lossy(&out.stdout);
  let stdout = stdout.trim();
  if !stdout.is_empty() {
    if !text.is_empty() {
      text.push('\n');
    }
    text.push_str(stdout);
  }
  if text.is_empty() {
    text = format!("exit status {}", out.status);
  }
  format!("git {what} failed: {text}")
}

/// `git --version`, also a check that git can be run.
pub fn git_version() -> Result<String> {
  let mut cmd = Command::new("git");
  cmd.arg("--version").stdin(Stdio::null());
  let out = run(cmd)?;
  if !out.status.success() {
    bail!("git --version failed");
  }
  Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// True when `dir` is the top folder of a git repository.
pub fn is_repo_top(dir: &Path) -> Result<()> {
  let top = git(dir, Trust::Root, &["rev-parse", "--show-toplevel"])
    .map_err(|_| anyhow!("{} is not a git repository", dir.display()))?;
  let top = crate::paths::canonical(&top).unwrap_or_else(|_| top.into());
  let dir = crate::paths::canonical(dir)?;
  if top != dir {
    bail!(
      "{} is inside the git repository {}, not its top folder; start chook \
       in {} to use helpers",
      dir.display(),
      top.display(),
      top.display()
    );
  }
  Ok(())
}

fn config_value(dir: &Path, key: &str) -> Option<String> {
  git(dir, Trust::Root, &["config", "--get", key])
    .ok()
    .filter(|v| !v.is_empty())
}

/// The first line of the task, shortened, for commit messages.
pub fn task_summary(task: &str) -> String {
  let line = task
    .lines()
    .map(str::trim)
    .find(|l| !l.is_empty())
    .unwrap_or("helper task");
  match line.char_indices().nth(72) {
    Some((i, _)) => format!("{}…", &line[..i]),
    None => line.to_string(),
  }
}

/// Longest subject of a helper's commit.
const MAX_SUBJECT: usize = 72;

/// The subject a helper wrote for its changes: the last line of its
/// summary that starts with `Commit:` (as helpers are told to end it,
/// see [`crate::helpers::HELPER_PROMPT`]), without quotes or markup, at
/// most 72 characters. `None` when there is none.
pub fn commit_subject(summary: &str) -> Option<String> {
  summary.lines().rev().find_map(|line| {
    let line = line.trim().trim_start_matches(['-', '*', '>', ' ']);
    let lower = line.to_ascii_lowercase();
    let rest = ["commit message:", "commit:", "**commit:**", "**commit**:"]
      .iter()
      .find_map(|p| lower.starts_with(p).then(|| &line[p.len()..]))?;
    let text = rest
      .trim_matches(|c: char| c.is_whitespace() || "`\"'*".contains(c))
      .to_string();
    (!text.is_empty()).then(|| clip_chars(&text, MAX_SUBJECT))
  })
}

/// The message of a helper's commit (see
/// [`Workspaces::commit_changes`]): the subject the helper wrote (see
/// [`commit_subject`]), else the subject its commit has from an earlier
/// turn (`previous`), else `<helper>: <first line of its task>`; then
/// the files it changed, how it ended when it did not finish, and last
/// the attribution `(chook subagent, <model>)`. Never the text of a
/// later message to the helper: that is an instruction, not what the
/// change does.
pub fn commit_message(
  meta: &Meta,
  summary: Option<&str>,
  previous: Option<&str>,
  files: &[String],
  ended: Option<State>,
) -> String {
  let previous = previous
    .map(str::trim)
    .filter(|p| !p.is_empty())
    .map(str::to_string);
  let subject = summary.and_then(commit_subject).or(previous);
  let subject = subject.unwrap_or_else(|| {
    let task = task_summary(&meta.task);
    // "Goal: Fix the parser" reads better without its label.
    let task = match task.split_once(':') {
      Some((label, rest))
        if !label.contains(' ')
          && label.len() <= 12
          && !rest.trim().is_empty() =>
      {
        rest.trim().to_string()
      }
      _ => task,
    };
    clip_chars(&format!("{}: {task}", meta.display_name()), MAX_SUBJECT)
  });
  let mut text = subject;
  if !files.is_empty() {
    text.push_str("\n\nChanged files:\n");
    for f in files.iter().take(20) {
      text.push_str(&format!("- {f}\n"));
    }
    if files.len() > 20 {
      text.push_str(&format!("- and {} more\n", files.len() - 20));
    }
    text = text.trim_end().to_string();
  }
  if let Some(state) = ended {
    text.push_str(&format!("\n\nThe helper ended: {}.", state.name()));
  }
  text.push_str(&format!(
    "\n\n(chook subagent, {})",
    meta.model.as_deref().unwrap_or("unknown model")
  ));
  text
}

/// `text` cut to `max` characters, with `…` when cut.
fn clip_chars(text: &str, max: usize) -> String {
  match text.char_indices().nth(max.saturating_sub(1)) {
    Some((i, _)) if text[i..].chars().count() > 1 => {
      format!("{}…", &text[..i])
    }
    _ => text.to_string(),
  }
}

impl Workspaces {
  /// Creates a workspace for `task` with every repository of the project;
  /// see [`Workspaces::create_in`].
  pub fn create(&self, task: &str, hint: Option<&str>) -> Result<Meta> {
    self.create_in(task, hint, None)
  }

  /// Creates a workspace for `task`: a fresh name from `hint` or the task
  /// (with `-2`, `-3`, ... when taken) and, for each repository (those
  /// named in `pick`, else all), a `git clone --local` checked out at the
  /// repository's current commit, a branch named like the workspace, and
  /// the repository's git identity.
  pub fn create_in(
    &self,
    task: &str,
    hint: Option<&str>,
    pick: Option<&[String]>,
  ) -> Result<Meta> {
    self.create_with(task, hint, pick, &[], None, None)
  }

  /// Like [`Workspaces::create_in`], with the repositories the helper
  /// only reads (`share`: they are not copied, see [`RepoMeta::shared`];
  /// read-only folders of the project never are), the helper's short
  /// name and the conversation that starts it in the record from the
  /// start (one write instead of two).
  pub fn create_with(
    &self,
    task: &str,
    hint: Option<&str>,
    pick: Option<&[String]>,
    share: &[String],
    short_name: Option<String>,
    session: Option<String>,
  ) -> Result<Meta> {
    let chosen = self.chosen(pick)?;
    for n in share {
      if self.repo(n).is_none() {
        bail!(
          "`{}` is not a repository of this project",
          n.chars().take(64).collect::<String>()
        );
      }
    }
    let shared: Vec<bool> = chosen
      .iter()
      .map(|r| r.read_only || share.contains(&r.name))
      .collect();
    if shared.iter().all(|s| *s) {
      bail!(
        "a helper needs at least one repository it may change, and all of \
         {} would only be read",
        chosen
          .iter()
          .map(|r| r.name.as_str())
          .collect::<Vec<_>>()
          .join(", ")
      );
    }
    let mut bases = Vec::new();
    for repo in &chosen {
      let commit = git(&repo.path, Trust::Root, &["rev-parse", "HEAD"])
        .map_err(|_| {
          let which = if self.multi() {
            format!("the repository {}", repo.name)
          } else {
            "the project".to_string()
          };
          anyhow!(
            "{which} has no commits yet; helpers start from the last \
             commit, so commit something first"
          )
        })?;
      bases.push((commit, branch_of(&repo.path)));
    }
    let project = self.project();
    let proposed = propose_name(&project, task, hint);
    let (name, folder) = self.reserve(&proposed)?;
    let filled = self.fill(&folder, &name, &chosen, &bases, &shared);
    if let Err(e) = filled {
      let _ = std::fs::remove_dir_all(&folder);
      return Err(e);
    }
    let multi = self.multi();
    let repos: Vec<RepoMeta> = if multi {
      chosen
        .iter()
        .zip(&bases)
        .zip(&shared)
        .map(|((r, (commit, branch)), shared)| RepoMeta {
          name: r.name.clone(),
          source: r.path.clone(),
          base_commit: commit.clone(),
          base_branch: branch.clone(),
          merged: None,
          shared: *shared,
        })
        .collect()
    } else {
      Vec::new()
    };
    let meta = Meta {
      name: name.clone(),
      task: task.to_string(),
      model: None,
      state: State::Created,
      root: self.root.clone(),
      repo: if multi {
        String::new()
      } else {
        chosen[0].name.clone()
      },
      branch: name,
      base_commit: bases[0].0.clone(),
      base_branch: bases[0].1.clone(),
      created: Local::now(),
      started: None,
      finished: None,
      summary: None,
      error: None,
      files_changed: None,
      lock: None,
      short_name,
      repos,
      session,
      updated: None,
      last_task: None,
      adopted: false,
    };
    if let Err(e) = self.save(&meta) {
      let _ = std::fs::remove_dir_all(&folder);
      let _ = self.registry().remove(&meta.name);
      return Err(e);
    }
    // As kept, with the time of the record.
    self.load(&meta.name)
  }

  /// The repositories named in `pick` (in the project's order), else all.
  fn chosen(&self, pick: Option<&[String]>) -> Result<Vec<RepoSpec>> {
    let Some(names) = pick.filter(|p| !p.is_empty()) else {
      return Ok(self.repos.clone());
    };
    let known: Vec<&str> = self.repos.iter().map(|r| r.name.as_str()).collect();
    for n in names {
      if !known.contains(&n.as_str()) {
        bail!(
          "`{}` is not a repository of this project (it has {})",
          n.chars().take(64).collect::<String>(),
          known.join(", ")
        );
      }
    }
    Ok(
      self
        .repos
        .iter()
        .filter(|r| names.contains(&r.name))
        .cloned()
        .collect(),
    )
  }

  /// Creates the folder for the first free name `proposed`, `-2`, `-3`, ...
  /// `create_dir` fails when the folder exists, so two helpers never get
  /// the same one. A name that a record still holds (a dropped workspace
  /// not pruned yet) is skipped as well.
  fn reserve(&self, proposed: &str) -> Result<(String, PathBuf)> {
    let reg = self.registry();
    for n in 1..1000 {
      let name = if n == 1 {
        proposed.to_string()
      } else {
        format!("{proposed}-{n}")
      };
      let path = self.path(&name)?;
      if reg.get(&name).is_some() {
        continue;
      }
      match std::fs::create_dir(&path) {
        Ok(()) => return Ok((name, path)),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
        Err(e) => {
          return Err(e)
            .with_context(|| format!("cannot create {}", path.display()));
        }
      }
    }
    bail!("too many workspaces named {proposed}")
  }

  /// Makes the clones of a new workspace (not of the `shared` ones) and,
  /// with several repositories, its instruction file.
  fn fill(
    &self,
    folder: &Path,
    name: &str,
    repos: &[RepoSpec],
    bases: &[(String, Option<String>)],
    shared: &[bool],
  ) -> Result<()> {
    std::fs::create_dir(folder.join(DATA_DIR))?;
    for ((repo, (base, _)), shared) in repos.iter().zip(bases).zip(shared) {
      if !shared {
        self.clone_into(folder, name, repo, base)?;
      }
    }
    if self.multi() {
      let text = instructions(name, &self.project(), repos, bases, shared);
      std::fs::write(folder.join(INSTRUCTIONS_FILE), text)?;
    }
    Ok(())
  }

  fn clone_into(
    &self,
    folder: &Path,
    name: &str,
    repo: &RepoSpec,
    base: &str,
  ) -> Result<()> {
    let clone = folder.join(&repo.name);
    let mut cmd = git_command(&self.dir, Trust::Workspace);
    // No `--local`: a plain path already clones locally with hard links,
    // and git copies the objects when hard links fail (another file
    // system). `--local` would make that a fatal error instead.
    cmd
      .args(["clone", "--quiet", "--no-checkout"])
      .arg(&repo.path)
      .arg(&clone);
    let out = run(cmd)?;
    if !out.status.success() {
      bail!("{}", failure_text("clone", &out));
    }
    git(
      &clone,
      Trust::Workspace,
      &["checkout", "--quiet", "-b", name, base],
    )?;
    let name_value = config_value(&repo.path, "user.name")
      .unwrap_or_else(|| "chook helper".to_string());
    let email_value = config_value(&repo.path, "user.email")
      .unwrap_or_else(|| "chook@localhost".to_string());
    git(
      &clone,
      Trust::Workspace,
      &["config", "user.name", name_value.as_str()],
    )?;
    git(
      &clone,
      Trust::Workspace,
      &["config", "user.email", email_value.as_str()],
    )?;
    Ok(())
  }

  /// The source of a repository of a workspace: it must still be one of
  /// the project's repositories (a record never points git anywhere
  /// else).
  fn source(&self, meta: &Meta, repo: &RepoMeta) -> Result<PathBuf> {
    if !meta.multi() {
      return Ok(self.root.clone());
    }
    match self.repo(&repo.name) {
      Some(spec) if spec.path == repo.source => Ok(spec.path.clone()),
      _ => bail!(
        "the repository `{}` of `{}` ({}) is no longer part of this project",
        repo.name,
        meta.name,
        repo.source.display()
      ),
    }
  }

  /// Commits whatever the helper changed in its workspace, in every
  /// clone, unsigned (the branch is internal; the merge into the root
  /// follows the user's own signing settings), as the one commit of the
  /// workspace's branch: what the helper committed before (in earlier
  /// turns) is folded into it, so that the branch always holds a single
  /// commit whose message says what all of it does, and a merge brings
  /// exactly that commit. A turn that changed nothing leaves the commit
  /// as it is. A repository merged already gets a plain commit on top.
  /// Returns false when no commit was written.
  pub fn commit_changes(&self, meta: &Meta, message: &str) -> Result<bool> {
    let mut any = false;
    for repo in meta.clones() {
      let clone = self.clone_path(meta, &repo.name)?;
      git(&clone, Trust::Workspace, &["add", "-A"])?;
      let staged =
        git_status(&clone, Trust::Workspace, &["diff", "--cached", "--quiet"])?;
      let dirty = !staged.status.success();
      let ahead = if repo.merged.is_some() {
        0
      } else {
        check_commit(&repo.base_commit)?;
        let range = format!("{}..HEAD", repo.base_commit);
        git(&clone, Trust::Workspace, &["rev-list", "--count", &range])?
          .trim()
          .parse::<u64>()
          .unwrap_or(0)
      };
      if ahead == 0 || (ahead == 1 && !dirty) {
        if dirty {
          git(
            &clone,
            Trust::Workspace,
            &["commit", "--quiet", "--no-verify", "-m", message],
          )?;
          any = true;
        }
        continue;
      }
      // Earlier commits of the helper: one commit for all of it.
      git(
        &clone,
        Trust::Workspace,
        &["reset", "--quiet", "--soft", &repo.base_commit],
      )?;
      any = true;
      let net =
        git_status(&clone, Trust::Workspace, &["diff", "--cached", "--quiet"])?;
      if net.status.success() {
        // It undid everything: the branch is back where it started.
        continue;
      }
      git(
        &clone,
        Trust::Workspace,
        &["commit", "--quiet", "--no-verify", "-m", message],
      )?;
    }
    Ok(any)
  }

  /// The subject of the helper's commit from an earlier turn (see
  /// [`Workspaces::commit_changes`]), in its first clone with one.
  pub fn branch_subject(&self, meta: &Meta) -> Option<String> {
    meta.clones().iter().find_map(|r| {
      if r.merged.is_some() || check_commit(&r.base_commit).is_err() {
        return None;
      }
      let clone = self.clone_path(meta, &r.name).ok()?;
      let range = format!("{}..HEAD", r.base_commit);
      let ahead =
        git(&clone, Trust::Workspace, &["rev-list", "--count", &range]).ok()?;
      if ahead.trim() == "0" {
        return None;
      }
      git(&clone, Trust::Workspace, &["log", "-1", "--format=%s"])
        .ok()
        .filter(|s| !s.trim().is_empty())
    })
  }

  /// Files the workspace changed since it was created; with several
  /// repositories as `<repo>/<path>`.
  pub fn changed_files(&self, meta: &Meta) -> Result<Vec<String>> {
    let mut files = Vec::new();
    for repo in meta.clones() {
      let clone = self.clone_path(meta, &repo.name)?;
      for f in names_changed(&clone, &repo.base_commit)? {
        files.push(prefixed(meta, &repo.name, &f));
      }
    }
    Ok(files)
  }

  /// The committed changes of a workspace since it was created: each
  /// repository's, and all of them together (with several repositories,
  /// paths start with the repository's folder and each repository's
  /// patch with a `# repository <name>` line; repositories merged already
  /// are left out of the whole).
  pub fn diff(&self, meta: &Meta) -> Result<Diff> {
    let mut all = Diff::default();
    for repo in meta.clones() {
      let d = self.diff_one(meta, &repo)?;
      if repo.merged.is_some() {
        all.repos.push(d);
        continue;
      }
      all.files.extend(d.files.iter().cloned());
      all.added += d.added;
      all.removed += d.removed;
      if meta.multi() {
        if !d.files.is_empty() {
          all.stat.push_str(&format!("{}:\n{}\n", repo.name, d.stat));
          all.patch.push_str(&format!(
            "# repository {} ({} file{}, +{} -{})\n{}\n",
            repo.name,
            d.files.len(),
            if d.files.len() == 1 { "" } else { "s" },
            d.added,
            d.removed,
            d.patch
          ));
        }
      } else {
        all.stat = d.stat.clone();
        all.patch = d.patch.clone();
      }
      all.repos.push(d);
    }
    if meta.multi() {
      all.stat = all.stat.trim_end().to_string();
      all.patch = all.patch.trim_end().to_string();
    }
    Ok(all)
  }

  /// The committed changes of one repository of a workspace.
  pub fn diff_one(&self, meta: &Meta, repo: &RepoMeta) -> Result<RepoDiff> {
    let clone = self.clone_path(meta, &repo.name)?;
    check_commit(&repo.base_commit)?;
    let range = format!("{}..HEAD", repo.base_commit);
    let stat = git(&clone, Trust::Workspace, &["diff", "--stat", &range])?;
    let numstat = git(
      &clone,
      Trust::Workspace,
      &["diff", "--numstat", "-z", &range],
    )?;
    let mut args: Vec<String> =
      vec!["diff".into(), "--no-color".into(), "--no-ext-diff".into()];
    if meta.multi() {
      args.push(format!("--src-prefix=a/{}/", repo.name));
      args.push(format!("--dst-prefix=b/{}/", repo.name));
    }
    args.push(range.clone());
    let patch = git(&clone, Trust::Workspace, &args)?;
    let stats = parse_numstat(&numstat);
    let (mut added, mut removed) = (0, 0);
    for f in &stats {
      added += f.added.unwrap_or(0);
      removed += f.removed.unwrap_or(0);
    }
    let files = names_changed(&clone, &repo.base_commit)?
      .into_iter()
      .map(|f| prefixed(meta, &repo.name, &f))
      .collect();
    let files_stat = stats
      .into_iter()
      .map(|mut f| {
        f.path = prefixed(meta, &repo.name, &f.path);
        f
      })
      .collect();
    let (ahead, behind) = self.ahead_behind(meta, repo);
    Ok(RepoDiff {
      repo: repo.name.clone(),
      files,
      file_stats: files_stat,
      stat,
      patch,
      added,
      removed,
      ahead,
      behind,
      merged: repo.merged.clone(),
    })
  }

  /// Commits the workspace has that it started without (ahead), and
  /// commits the source repository got since (behind); `None` when git
  /// cannot tell (no folder any more, a rewritten history).
  pub fn ahead_behind(
    &self,
    meta: &Meta,
    repo: &RepoMeta,
  ) -> (Option<u64>, Option<u64>) {
    if check_commit(&repo.base_commit).is_err() {
      return (None, None);
    }
    let range = format!("{}..HEAD", repo.base_commit);
    let count = |dir: &Path, trust: Trust| {
      git(dir, trust, &["rev-list", "--count", range.as_str()])
        .ok()
        .and_then(|n| n.trim().parse::<u64>().ok())
    };
    let ahead = self
      .clone_path(meta, &repo.name)
      .ok()
      .filter(|p| p.is_dir())
      .and_then(|p| count(&p, Trust::Workspace));
    let behind = self
      .source(meta, repo)
      .ok()
      .and_then(|p| count(&p, Trust::Root));
    (ahead, behind)
  }

  /// Paths with uncommitted changes in a repository, untracked files
  /// included.
  pub fn dirty(&self, repo: &Path) -> Result<Vec<String>> {
    let out = git(
      repo,
      Trust::Root,
      &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )?;
    let mut paths = Vec::new();
    let mut records = out.split('\0').filter(|r| !r.is_empty());
    while let Some(record) = records.next() {
      let (code, path) = record.split_at(record.len().min(3));
      paths.push(path.to_string());
      // A rename or copy is followed by its old path.
      if (code.starts_with('R') || code.starts_with('C'))
        && let Some(old) = records.next()
      {
        paths.push(old.to_string());
      }
    }
    Ok(paths)
  }

  /// Uncommitted changes in a workspace's clones (untracked files
  /// included), with several repositories as `<repo>/<path>`: work that
  /// is in no commit yet, such as what the user changed in a shell
  /// there. Clones that are gone count as clean.
  pub fn uncommitted(&self, meta: &Meta) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for repo in meta.clones() {
      let clone = self.clone_path(meta, &repo.name)?;
      if !clone.is_dir() {
        continue;
      }
      let status = git(
        &clone,
        Trust::Workspace,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
      )?;
      let mut records = status.split('\0').filter(|r| !r.is_empty());
      while let Some(record) = records.next() {
        let (code, path) = record.split_at(record.len().min(3));
        out.push(prefixed(meta, &repo.name, path));
        if code.starts_with('R') || code.starts_with('C') {
          records.next();
        }
      }
    }
    Ok(out)
  }

  /// Uncommitted files in the root that a merge of `files` would touch.
  pub fn blocking_files(&self, files: &[String]) -> Result<Vec<String>> {
    self.blocking_in(&self.root, files)
  }

  /// Uncommitted files in repository `repo` that a merge of `files` would
  /// touch.
  pub fn blocking_in(
    &self,
    repo: &Path,
    files: &[String],
  ) -> Result<Vec<String>> {
    let dirty = self.dirty(repo)?;
    Ok(
      files
        .iter()
        .filter(|f| dirty.iter().any(|d| d == *f))
        .cloned()
        .collect(),
    )
  }

  /// What would stop a merge of the workspace right now: for each
  /// repository, uncommitted files the merge would touch (paths as in
  /// [`Workspaces::changed_files`]).
  pub fn blocking(&self, meta: &Meta) -> Result<Vec<String>> {
    let mut out = Vec::new();
    for repo in meta.clones() {
      if repo.merged.is_some() {
        continue;
      }
      let clone = self.clone_path(meta, &repo.name)?;
      let files = names_changed(&clone, &repo.base_commit)?;
      if files.is_empty() {
        continue;
      }
      // A repository that left the project cannot be merged; whether
      // anything there blocks is for the merge to say.
      let Ok(source) = self.source(meta, &repo) else {
        continue;
      };
      for f in self.blocking_in(&source, &files)? {
        out.push(prefixed(meta, &repo.name, &f));
      }
    }
    Ok(out)
  }

  /// The root's current branch, or `None` when its HEAD is detached.
  pub fn root_branch(&self) -> Option<String> {
    branch_of(&self.root)
  }

  /// The branch of each repository of a workspace's sources, which a
  /// merge would go into: `(repo, branch)`.
  pub fn into_branches(&self, meta: &Meta) -> Vec<(String, Option<String>)> {
    meta
      .clones()
      .iter()
      .map(|r| {
        let branch = self.source(meta, r).ok().and_then(|p| branch_of(&p));
        (r.name.clone(), branch)
      })
      .collect()
  }

  /// Merges the workspace into the project: for each repository with
  /// changes, in the project's merge order, its branch into the
  /// repository's current branch with `git merge --no-ff`, using the
  /// user's own git configuration (so a merge commit is signed when they
  /// sign their commits). Exactly one attempt per repository.
  ///
  /// Before anything is merged, every repository is checked: no merge in
  /// progress, no uncommitted changes to files the merge touches, and
  /// (where git can tell, `merge-tree`) no conflict. If a merge still
  /// fails, it is aborted, the repositories after it are left alone, and
  /// the result says which were merged (`failed`); with nothing merged it
  /// is an error. Repositories merged before are skipped.
  pub fn merge(&self, meta: &Meta) -> Result<Merged> {
    let mut todo: Vec<(RepoMeta, PathBuf, PathBuf, String)> = Vec::new();
    let mut merged_before = 0;
    for repo in meta.clones() {
      if repo.merged.is_some() {
        merged_before += 1;
        continue;
      }
      let clone = self.clone_path(meta, &repo.name)?;
      let head = git(&clone, Trust::Workspace, &["rev-parse", "HEAD"])?;
      if head == repo.base_commit {
        continue;
      }
      let source = self.source(meta, &repo)?;
      todo.push((repo, clone, source, head));
    }
    if todo.is_empty() {
      if merged_before > 0 {
        bail!("`{}` was merged already", meta.name);
      }
      bail!("`{}` has no changes to merge", meta.name);
    }
    let multi = meta.multi();
    let at = |repo: &str| {
      if multi {
        format!("in {repo}: ")
      } else {
        String::new()
      }
    };
    // Check everything first; nothing is merged when one is not ready.
    let mut ready: Vec<(RepoMeta, PathBuf, Vec<String>)> = Vec::new();
    let mut fetched: Vec<PathBuf> = Vec::new();
    let checked: Result<()> = (|| {
      for (repo, clone, source, head) in &todo {
        if merge_in_progress(source) {
          bail!(
            "{}the project is in the middle of a merge; finish or abort it \
             first",
            at(&repo.name)
          );
        }
        let clone_text = clone.to_string_lossy().into_owned();
        let refspec = format!("+refs/heads/{}:{INCOMING}", meta.branch);
        git(
          source,
          Trust::Root,
          &[
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-write-fetch-head",
            clone_text.as_str(),
            refspec.as_str(),
          ],
        )
        .map_err(|e| anyhow!("{}{e:#}", at(&repo.name)))?;
        fetched.push(source.clone());
        let got = git(source, Trust::Root, &["rev-parse", INCOMING])?;
        if &got != head {
          bail!(
            "{}fetched {got} instead of {head}; nothing was merged",
            at(&repo.name)
          );
        }
        let touched = git(
          source,
          Trust::Root,
          &["diff", "--name-only", "-z", &format!("HEAD...{INCOMING}")],
        )?;
        let touched: Vec<String> = touched
          .split('\0')
          .filter(|s| !s.is_empty())
          .map(str::to_string)
          .collect();
        if touched.is_empty() {
          if !multi {
            bail!(
              "`{}` changes nothing that is not already in the project",
              meta.name
            );
          }
          continue;
        }
        let blocking = self.blocking_in(source, &touched)?;
        if !blocking.is_empty() {
          bail!(
            "{}not merged: the project has uncommitted changes to {} that \
             the merge would touch; commit or stash them first",
            at(&repo.name),
            list_files(&blocking)
          );
        }
        // With several repositories a conflict found late would leave
        // the first ones merged; one repository just tries (and aborts).
        if let Some(conflicts) =
          (todo.len() > 1).then(|| merge_conflicts(source)).flatten()
        {
          bail!(
            "{}not merged: the changes conflict with the project in {}; \
             nothing was changed",
            at(&repo.name),
            list_files(&conflicts)
          );
        }
        ready.push((repo.clone(), source.clone(), touched));
      }
      if ready.is_empty() {
        bail!(
          "`{}` changes nothing that is not already in the project",
          meta.name
        );
      }
      Ok(())
    })();
    if let Err(e) = checked {
      for source in &fetched {
        let _ = git(source, Trust::Root, &["update-ref", "-d", INCOMING]);
      }
      return Err(e);
    }
    // The helper's one commit says what it did (see commit_changes).
    let subject = todo
      .first()
      .and_then(|(_, clone, _, _)| {
        git(clone, Trust::Workspace, &["log", "-1", "--format=%s"]).ok()
      })
      .filter(|s| !s.trim().is_empty())
      .unwrap_or_else(|| task_summary(&meta.task));
    let message = format!(
      "Merge chook helper {}\n\n{} ({})",
      meta.name,
      subject.trim(),
      meta.model.as_deref().unwrap_or("unknown model")
    );
    let mut done: Vec<RepoMerged> = Vec::new();
    let mut failed = None;
    for (repo, source, touched) in &ready {
      if failed.is_some() {
        break;
      }
      match merge_one(source, &message) {
        Ok(commit) => done.push(RepoMerged {
          repo: repo.name.clone(),
          commit,
          branch: branch_of(source),
          files: touched.len(),
        }),
        Err(e) => failed = Some(format!("{}{e:#}", at(&repo.name))),
      }
    }
    for source in &fetched {
      let _ = git(source, Trust::Root, &["update-ref", "-d", INCOMING]);
    }
    if done.is_empty() {
      bail!("{}", failed.unwrap_or_else(|| "nothing was merged".into()));
    }
    let last = done.last().expect("not empty");
    Ok(Merged {
      commit: last.commit.clone(),
      branch: done[0].branch.clone(),
      files: done.iter().map(|d| d.files).sum(),
      repos: done.clone(),
      failed,
    })
  }

  /// Whether the project has the work of a workspace already, without
  /// a merge through chook: for every repository the helper changed,
  /// the repository's current commit contains the helper's commits (the
  /// user merged them), or merging them would change nothing (the same
  /// changes were applied another way, such as by hand or by the main
  /// agent). Returns per repository the project's commit that has them;
  /// `None` when some of the work is not there, when the workspace
  /// changed nothing, when it has uncommitted changes, or when git
  /// cannot tell (`merge-tree` needs git 2.38). Only the clones change:
  /// the project's commit is fetched into each, never the other way.
  pub fn integrated(
    &self,
    meta: &Meta,
  ) -> Result<Option<Vec<(String, String)>>> {
    if !self.uncommitted(meta)?.is_empty() {
      return Ok(None);
    }
    let mut found = Vec::new();
    for repo in meta.clones() {
      if repo.merged.is_some() {
        continue;
      }
      let clone = self.clone_path(meta, &repo.name)?;
      if !clone.is_dir() {
        return Ok(None);
      }
      if names_changed(&clone, &repo.base_commit)?.is_empty() {
        continue;
      }
      let Ok(source) = self.source(meta, &repo) else {
        return Ok(None);
      };
      let source_text = source.to_string_lossy().into_owned();
      let refspec = format!("+HEAD:{PROJECT_REF}");
      git(
        &clone,
        Trust::Workspace,
        &[
          "fetch",
          "--quiet",
          "--no-tags",
          "--no-write-fetch-head",
          source_text.as_str(),
          refspec.as_str(),
        ],
      )?;
      let has = contains_work(&clone);
      let _ = git(&clone, Trust::Workspace, &["update-ref", "-d", PROJECT_REF]);
      match has? {
        Some(commit) => found.push((repo.name.clone(), commit)),
        None => return Ok(None),
      }
    }
    Ok((!found.is_empty()).then_some(found))
  }

  /// Takes in workspaces of this project that have a folder but no
  /// record, left by an older chook (which kept only `workspace.json`) or
  /// by a record that was lost. Their `workspace.json` is checked field by
  /// field (names, commit ids, the project; repositories must be the
  /// project's); a folder without one is taken in when it holds clones of
  /// the project's repositories. Queued or running ones become
  /// interrupted: no helper works in them any more. The names taken in.
  pub fn adopt(&self) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(&self.dir) else {
      return Vec::new();
    };
    let reg = self.registry();
    let mut adopted = Vec::new();
    let mut names: Vec<String> = entries
      .flatten()
      .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
      .map(|e| e.file_name().to_string_lossy().into_owned())
      .filter(|n| validate_name(n).is_ok())
      .collect();
    names.sort();
    for name in names {
      if reg.get(&name).is_some() {
        continue;
      }
      let folder = self.dir.join(&name);
      let found = read_meta(&folder.join(META_FILE))
        .ok()
        .and_then(|meta| self.checked_copy(&name, meta))
        .or_else(|| self.record_from_clones(&name, &folder));
      let Some(mut meta) = found else { continue };
      if meta.state.active() {
        meta.state = State::Interrupted;
        meta.error = Some("chook stopped before the helper finished".into());
      }
      meta.adopted = true;
      if self.save(&meta).is_ok() {
        adopted.push(name);
      }
    }
    adopted
  }

  /// A `workspace.json` found in folder `name`, if it is a sound record of
  /// this project. Paths of repositories come from the project, never from
  /// the file.
  fn checked_copy(&self, name: &str, mut meta: Meta) -> Option<Meta> {
    if meta.name != name || meta.root != self.root {
      return None;
    }
    if validate_name(&meta.branch).is_err() {
      return None;
    }
    if meta.multi() {
      for r in &mut meta.repos {
        validate_name(&r.name).ok()?;
        check_commit(&r.base_commit).ok()?;
        r.source = self.repo(&r.name)?.path.clone();
        if let Some(m) = &r.merged {
          check_commit(m).ok()?;
        }
      }
      meta.base_commit = meta.repos[0].base_commit.clone();
    } else {
      validate_name(&meta.repo).ok()?;
      check_commit(&meta.base_commit).ok()?;
    }
    if meta.state == State::Dropped {
      return None;
    }
    Some(meta)
  }

  /// A record for folder `name` without a `workspace.json`, when it holds
  /// clones of the project's repositories (their `origin`). It starts
  /// where the clone's `origin/HEAD` was when it was made.
  fn record_from_clones(&self, name: &str, folder: &Path) -> Option<Meta> {
    let mut repos = Vec::new();
    let mut branch = None;
    for spec in &self.repos {
      let clone = folder.join(&spec.name);
      if !clone.join(".git").is_dir() {
        continue;
      }
      let origin = git(
        &clone,
        Trust::Workspace,
        &["config", "--get", "remote.origin.url"],
      )
      .ok()?;
      let origin =
        PathBuf::from(origin.strip_prefix("file://").unwrap_or(&origin));
      if crate::paths::canonical(&origin).ok()? != spec.path {
        continue;
      }
      let base = git(
        &clone,
        Trust::Workspace,
        &["merge-base", "HEAD", "refs/remotes/origin/HEAD"],
      )
      .or_else(|_| git(&clone, Trust::Workspace, &["rev-parse", "HEAD"]))
      .ok()?;
      check_commit(&base).ok()?;
      if branch.is_none() {
        branch = branch_of(&clone);
      }
      repos.push(RepoMeta {
        name: spec.name.clone(),
        source: spec.path.clone(),
        base_commit: base,
        base_branch: None,
        merged: None,
        shared: false,
      });
    }
    if repos.is_empty() {
      return None;
    }
    let created = std::fs::metadata(folder)
      .and_then(|m| m.modified())
      .map(DateTime::<Local>::from)
      .unwrap_or_else(|_| Local::now());
    let branch = branch.filter(|b| validate_name(b).is_ok())?;
    let multi = self.multi();
    let first = repos[0].clone();
    Some(Meta {
      name: name.to_string(),
      task: "(found in the workspaces folder without a record)".into(),
      model: None,
      state: State::Interrupted,
      root: self.root.clone(),
      repo: if multi {
        String::new()
      } else {
        first.name.clone()
      },
      branch,
      base_commit: first.base_commit.clone(),
      base_branch: None,
      created,
      started: None,
      finished: None,
      summary: None,
      error: Some(
        "found in the workspaces folder without a record; its changes are \
         counted from where its clone started"
          .into(),
      ),
      files_changed: None,
      lock: None,
      short_name: None,
      repos: if multi { repos } else { Vec::new() },
      session: None,
      updated: None,
      last_task: None,
      adopted: true,
    })
  }

  /// Saves the work of a workspace that was never merged into a new
  /// folder below `into` (see [`KEPT_DIR`]), before it is deleted
  /// without the user's yes: for each clone a git bundle of its commits
  /// since the workspace started, with whatever was uncommitted
  /// committed first, and a `README.txt` that says how to get it back.
  /// The project has the base commits, so a bundle holds only the
  /// helper's own commits. Returns the folder.
  pub fn keep_copy(&self, meta: &Meta, into: &Path) -> Result<PathBuf> {
    let stamp = Local::now().format("%Y%m%d-%H%M%S");
    let dir = into.join(format!("{}-{stamp}", meta.name));
    std::fs::create_dir_all(&dir)
      .with_context(|| format!("cannot create {}", dir.display()))?;
    let mut bundles = Vec::new();
    for repo in meta.clones() {
      if repo.merged.is_some() {
        continue;
      }
      let clone = self.clone_path(meta, &repo.name)?;
      if !clone.is_dir() {
        continue;
      }
      check_commit(&repo.base_commit)?;
      git(&clone, Trust::Workspace, &["add", "-A"])?;
      let staged =
        git_status(&clone, Trust::Workspace, &["diff", "--cached", "--quiet"])?;
      if !staged.status.success() {
        let message = format!(
          "Uncommitted changes of {}, kept when its workspace was deleted",
          meta.name
        );
        git(
          &clone,
          Trust::Workspace,
          &["commit", "--quiet", "--no-verify", "-m", &message],
        )?;
      }
      let range = format!("{}..HEAD", repo.base_commit);
      let count =
        git(&clone, Trust::Workspace, &["rev-list", "--count", &range])?;
      if count.trim() == "0" {
        continue;
      }
      let file = dir.join(format!("{}.bundle", repo.name));
      let mut args: Vec<OsString> = vec!["bundle".into(), "create".into()];
      args.push(file.clone().into_os_string());
      args.push(range.into());
      git(&clone, Trust::Workspace, &args)?;
      bundles.push((repo.name.clone(), repo.source.clone()));
    }
    let mut text = format!(
      "Work of the helper workspace {}, which was deleted without asking \
       before it was merged.\nTask: {}\n\nchook deletes this folder {} \
       days after it was made.\n",
      meta.name,
      task_summary(&meta.task),
      crate::permissions::DISCARD_KEEP_DAYS
    );
    for (name, source) in &bundles {
      text.push_str(&format!(
        "\nTo get the commits of {name} back as the branch {}, run in {}:\n\
         \n  git fetch \"{}\" HEAD:refs/heads/{}\n",
        meta.name,
        source.display(),
        dir.join(format!("{name}.bundle")).display(),
        meta.name
      ));
    }
    if bundles.is_empty() {
      text.push_str("\nIt had no changes to files.\n");
    }
    std::fs::write(dir.join(KEPT_README), text)
      .with_context(|| format!("cannot write in {}", dir.display()))?;
    Ok(dir)
  }

  /// Deletes a workspace folder (clones, the copy of the record, the
  /// helper's data). The record stays (see [`crate::registry`]).
  pub fn delete(&self, name: &str) -> Result<()> {
    let meta = self.load(name)?;
    let path = self.path(&meta.name)?;
    let kind = std::fs::symlink_metadata(&path)
      .with_context(|| format!("cannot find {}", path.display()))?;
    if !kind.is_dir() {
      bail!("{} is not a folder", path.display());
    }
    std::fs::remove_dir_all(&path)
      .with_context(|| format!("cannot delete {}", path.display()))
  }
}

/// The instruction file in a workspace with several repositories.
pub const INSTRUCTIONS_FILE: &str = "CHOOK.md";

/// What a helper with several repositories is told about its workspace
/// (as an instruction file of the project, see docs/memory.md; with
/// shared repositories in its first message, see
/// [`Workspaces::helper_folders`]).
fn instructions(
  name: &str,
  project: &str,
  repos: &[RepoSpec],
  bases: &[(String, Option<String>)],
  shared: &[bool],
) -> String {
  let clones = shared.iter().filter(|s| !**s).count();
  let mut text = if clones == repos.len() {
    format!(
      "# Workspace {name}\n\nThis folder holds {} git repositories of the \
       project {project}, each a clone on the branch `{name}`:\n\n",
      repos.len()
    )
  } else {
    format!(
      "# Workspace {name}\n\nYou work with {} git repositories of the \
       project {project}. Those marked read-only are the project's own \
       folders, shared with you to read (not copies): you cannot change \
       them. The others are clones on the branch `{name}`:\n\n",
      repos.len()
    )
  };
  for ((r, (commit, branch)), shared) in repos.iter().zip(bases).zip(shared) {
    let from = match branch {
      Some(b) => format!("{b} at {}", commit.get(..10).unwrap_or(commit)),
      None => format!("commit {}", commit.get(..10).unwrap_or(commit)),
    };
    if *shared {
      text.push_str(&format!("- `{}/` (read-only, at {from})\n", r.name));
    } else {
      text.push_str(&format!("- `{}/` (from {from})\n", r.name));
    }
  }
  let order: Vec<&str> = repos
    .iter()
    .zip(shared)
    .filter(|(_, s)| !**s)
    .map(|(r, _)| r.name.as_str())
    .collect();
  text.push_str(&format!(
    "\nChange files only inside {}; give paths with the \
     folder, e.g. `{}/README.md`. A repository may have its own CHOOK.md \
     or README with instructions; read it before you change it. Your \
     changes are reviewed together and merged per repository, in this \
     order: {}.\n",
    if clones == repos.len() {
      "these folders"
    } else {
      "the clones"
    },
    order[0],
    order.join(", ")
  ));
  text
}

/// The branch of a repository, or `None` when its HEAD is detached.
fn branch_of(repo: &Path) -> Option<String> {
  git(
    repo,
    Trust::Root,
    &["symbolic-ref", "--short", "-q", "HEAD"],
  )
  .ok()
  .filter(|b| !b.is_empty())
}

/// A commit id from a record: hex only, so that it can never become an
/// option of git.
/// Deletes the folders below `dir` (copies kept by
/// [`Workspaces::keep_copy`]) that are older than `days`; the names of
/// those it deleted. A missing `dir` is nothing to do.
pub fn prune_kept(dir: &Path, days: u64) -> Vec<String> {
  let max_age = std::time::Duration::from_secs(days * 24 * 60 * 60);
  let now = std::time::SystemTime::now();
  let Ok(entries) = std::fs::read_dir(dir) else {
    return Vec::new();
  };
  let mut gone = Vec::new();
  for entry in entries.flatten() {
    let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
      continue;
    };
    let old = meta
      .modified()
      .ok()
      .and_then(|m| now.duration_since(m).ok())
      .is_some_and(|age| age > max_age);
    if meta.is_dir() && old && std::fs::remove_dir_all(entry.path()).is_ok() {
      gone.push(entry.file_name().to_string_lossy().into_owned());
    }
  }
  gone
}

fn check_commit(commit: &str) -> Result<()> {
  if commit.len() < 4
    || commit.len() > 64
    || !commit.chars().all(|c| c.is_ascii_hexdigit())
  {
    bail!(
      "`{}` is not a commit id",
      commit.chars().take(80).collect::<String>()
    );
  }
  Ok(())
}

/// Files changed in a clone since `base`.
fn names_changed(clone: &Path, base: &str) -> Result<Vec<String>> {
  check_commit(base)?;
  let range = format!("{base}..HEAD");
  let out = git(
    clone,
    Trust::Workspace,
    &["diff", "--name-only", "-z", &range],
  )?;
  Ok(
    out
      .split('\0')
      .filter(|s| !s.is_empty())
      .map(str::to_string)
      .collect(),
  )
}

/// `<repo>/<path>` in a workspace with several repositories, else `path`.
fn prefixed(meta: &Meta, repo: &str, path: &str) -> String {
  if meta.multi() {
    format!("{repo}/{path}")
  } else {
    path.to_string()
  }
}

/// `git diff --numstat -z`: one record per file; binary files have `-`.
fn parse_numstat(text: &str) -> Vec<FileStat> {
  let mut out = Vec::new();
  let mut records = text.split('\0').filter(|r| !r.is_empty());
  while let Some(record) = records.next() {
    let mut parts = record.splitn(3, '\t');
    let (Some(a), Some(r), Some(path)) =
      (parts.next(), parts.next(), parts.next())
    else {
      continue;
    };
    // A rename: an empty path, then the old and the new path.
    let path = if path.is_empty() {
      let _old = records.next();
      records.next().unwrap_or_default().to_string()
    } else {
      path.to_string()
    };
    out.push(FileStat {
      path,
      added: a.parse().ok(),
      removed: r.parse().ok(),
    });
  }
  out
}

/// Whether the project's commit fetched into `clone` ([`PROJECT_REF`])
/// has the clone's work: it contains the clone's `HEAD`, or merging
/// `HEAD` into it would leave its files as they are. That commit, if
/// so.
fn contains_work(clone: &Path) -> Result<Option<String>> {
  let project = git(clone, Trust::Workspace, &["rev-parse", PROJECT_REF])?;
  check_commit(&project)?;
  let ancestor = git_status(
    clone,
    Trust::Workspace,
    &["merge-base", "--is-ancestor", "HEAD", PROJECT_REF],
  )?;
  if ancestor.status.success() {
    return Ok(Some(project));
  }
  let merged = git_status(
    clone,
    Trust::Workspace,
    &[
      "merge-tree",
      "--write-tree",
      "--no-messages",
      PROJECT_REF,
      "HEAD",
    ],
  )?;
  // 1: conflicts; anything else but 0: git cannot tell.
  if merged.status.code() != Some(0) {
    return Ok(None);
  }
  let tree = String::from_utf8_lossy(&merged.stdout)
    .lines()
    .next()
    .unwrap_or_default()
    .trim()
    .to_string();
  let have = git(
    clone,
    Trust::Workspace,
    &["rev-parse", &format!("{PROJECT_REF}^{{tree}}")],
  )?;
  Ok((!tree.is_empty() && tree == have).then_some(project))
}

fn merge_in_progress(repo: &Path) -> bool {
  git(
    repo,
    Trust::Root,
    &["rev-parse", "-q", "--verify", "MERGE_HEAD"],
  )
  .is_ok()
}

/// Files that would conflict when merging the fetched branch into the
/// repository's HEAD, from `git merge-tree --write-tree` (git 2.38 and
/// later); `None` when there are none, or when git cannot tell.
fn merge_conflicts(repo: &Path) -> Option<Vec<String>> {
  let out = git_status(
    repo,
    Trust::Root,
    &[
      "merge-tree",
      "--write-tree",
      "--name-only",
      "--no-messages",
      "-z",
      "HEAD",
      INCOMING,
    ],
  )
  .ok()?;
  // 1: conflicts; anything else but 0 means git could not tell.
  if out.status.code() != Some(1) {
    return None;
  }
  let text = String::from_utf8_lossy(&out.stdout);
  let mut files: Vec<String> = text
    .split('\0')
    .skip(1)
    .filter(|s| !s.is_empty())
    .map(str::to_string)
    .collect();
  files.dedup();
  Some(files).filter(|f| !f.is_empty())
}

/// `git merge --no-ff` of the fetched branch, with the user's settings;
/// aborted again when it fails. The merge commit.
fn merge_one(repo: &Path, message: &str) -> Result<String> {
  let out = git_status(
    repo,
    Trust::Root,
    &["merge", "--no-ff", "--no-edit", "-m", message, INCOMING],
  )?;
  if !out.status.success() {
    let why = failure_text("merge", &out);
    let aborted = if merge_in_progress(repo) {
      match git(repo, Trust::Root, &["merge", "--abort"]) {
        Ok(_) => "the merge was aborted and the project is as before",
        Err(_) => {
          "aborting the merge failed too; run `git merge --abort` in the \
           project"
        }
      }
    } else {
      "nothing was changed in the project"
    };
    bail!("{}; {aborted}", clip_lines(&why, 12));
  }
  git(repo, Trust::Root, &["rev-parse", "HEAD"])
}

/// How much room a folder takes: the sizes of its files, each file once
/// (hard links inside the folder are counted once; links to files outside,
/// such as the objects `git clone --local` shares with the project, count
/// fully), symbolic links not followed. Unreadable parts are skipped.
pub fn disk_usage(path: &Path) -> u64 {
  disk_usage_until(path, None).unwrap_or(0)
}

/// [`disk_usage`], given up when `deadline` passes first (`None`): a
/// large workspace on a slow disk takes seconds to walk, and a list
/// that waits for it must not.
pub fn disk_usage_until(
  path: &Path,
  deadline: Option<std::time::Instant>,
) -> Option<u64> {
  let mut seen = std::collections::HashSet::new();
  let mut total = 0u64;
  let mut stack = vec![path.to_path_buf()];
  while let Some(dir) = stack.pop() {
    if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
      return None;
    }
    let Ok(entries) = std::fs::read_dir(&dir) else {
      continue;
    };
    for e in entries.flatten() {
      let Ok(meta) = e.path().symlink_metadata() else {
        continue;
      };
      if meta.is_dir() {
        stack.push(e.path());
      } else if meta.is_file() {
        if !first_link(&meta, &mut seen) {
          continue;
        }
        total += meta.len();
      }
    }
  }
  Some(total)
}

#[cfg(unix)]
fn first_link(
  meta: &std::fs::Metadata,
  seen: &mut std::collections::HashSet<(u64, u64)>,
) -> bool {
  use std::os::unix::fs::MetadataExt;
  meta.nlink() < 2 || seen.insert((meta.dev(), meta.ino()))
}

#[cfg(not(unix))]
fn first_link(
  _meta: &std::fs::Metadata,
  _seen: &mut std::collections::HashSet<(u64, u64)>,
) -> bool {
  true
}

/// `812 B`, `4.1 KB`, `12 MB`, `1.2 GB`.
pub fn human_size(bytes: u64) -> String {
  const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
  if bytes < 1000 {
    return format!("{bytes} B");
  }
  let mut value = bytes as f64 / 1000.0;
  let mut unit = 0;
  while value >= 1000.0 && unit < UNITS.len() - 1 {
    value /= 1000.0;
    unit += 1;
  }
  if value < 10.0 {
    format!("{value:.1} {}", UNITS[unit])
  } else {
    format!("{value:.0} {}", UNITS[unit])
  }
}

/// Lines added and removed in one file; `None` for a binary file.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FileStat {
  pub path: String,
  #[serde(default)]
  pub added: Option<usize>,
  #[serde(default)]
  pub removed: Option<usize>,
}

/// The changes of one repository of a workspace.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RepoDiff {
  pub repo: String,
  pub files: Vec<String>,
  #[serde(default)]
  pub file_stats: Vec<FileStat>,
  pub stat: String,
  pub patch: String,
  pub added: usize,
  pub removed: usize,
  #[serde(default)]
  pub ahead: Option<u64>,
  #[serde(default)]
  pub behind: Option<u64>,
  /// The merge commit, when this repository was merged already.
  #[serde(default)]
  pub merged: Option<String>,
}

/// Changes of a workspace.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Diff {
  pub files: Vec<String>,
  pub stat: String,
  pub patch: String,
  pub added: usize,
  pub removed: usize,
  /// Per repository, in merge order.
  #[serde(default)]
  pub repos: Vec<RepoDiff>,
}

/// One repository merged.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RepoMerged {
  pub repo: String,
  pub commit: String,
  pub branch: Option<String>,
  pub files: usize,
}

/// A successful merge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Merged {
  /// The last merge commit.
  pub commit: String,
  /// The branch of the first repository merged.
  pub branch: Option<String>,
  pub files: usize,
  /// Each repository merged, in order.
  #[serde(default)]
  pub repos: Vec<RepoMerged>,
  /// Why the next repository could not be merged; the ones after it
  /// were not tried.
  #[serde(default)]
  pub failed: Option<String>,
}

/// `a`, `a and b`, `a, b and 3 more`.
pub fn list_files(files: &[String]) -> String {
  let shown: Vec<String> =
    files.iter().take(3).map(|f| format!("`{f}`")).collect();
  match files.len() {
    0 => "no files".to_string(),
    1 => shown[0].clone(),
    2 | 3 => {
      let (last, rest) = shown.split_last().expect("not empty");
      format!("{} and {last}", rest.join(", "))
    }
    n => format!("{} and {} more", shown.join(", "), n - 3),
  }
}

fn clip_lines(text: &str, max: usize) -> String {
  let lines: Vec<&str> = text.lines().collect();
  if lines.len() <= max {
    return text.to_string();
  }
  format!(
    "{}\n… ({} more lines)",
    lines[..max].join("\n"),
    lines.len() - max
  )
}

#[cfg(test)]
mod short_name_tests {
  use super::*;

  #[test]
  fn short_names_are_plain_words() {
    for good in ["login", "docs", "fix-parser", "a1", "x"] {
      assert!(validate_short_name(good).is_ok(), "{good}");
    }
    for bad in [
      "",
      "Login",
      "1st",
      "-x",
      "x-",
      "a--b",
      "a b",
      "a/b",
      "../x",
      "a_b",
      "abcdefghijklmnopqrstuvwxyz",
    ] {
      assert!(validate_short_name(bad).is_err(), "{bad}");
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn kept_copies_go_after_their_days() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join(KEPT_DIR);
    assert!(prune_kept(&dir, 14).is_empty());
    std::fs::create_dir_all(dir.join("p-fix-20261130-101010")).unwrap();
    std::fs::write(dir.join("p-fix-20261130-101010/README.txt"), "x").unwrap();
    std::fs::write(dir.join("stray.txt"), "a file, not a copy").unwrap();
    // Young enough: it stays.
    assert!(prune_kept(&dir, 14).is_empty());
    assert!(dir.join("p-fix-20261130-101010").is_dir());
    // Older than no days at all: it goes; files there are left alone.
    std::thread::sleep(std::time::Duration::from_millis(20));
    assert_eq!(prune_kept(&dir, 0), ["p-fix-20261130-101010"]);
    assert!(!dir.join("p-fix-20261130-101010").exists());
    assert!(dir.join("stray.txt").is_file());
  }

  /// A git command for test setup that ignores the developer's global
  /// configuration (signing, hooks).
  fn tgit(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
      .arg("-C")
      .arg(dir)
      .args(args)
      .env(
        "GIT_CONFIG_GLOBAL",
        if cfg!(windows) { "NUL" } else { "/dev/null" },
      )
      .env("GIT_CONFIG_NOSYSTEM", "1")
      .output()
      .expect("git");
    assert!(
      out.status.success(),
      "git {args:?}: {}{}",
      String::from_utf8_lossy(&out.stderr),
      String::from_utf8_lossy(&out.stdout)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
  }

  struct Fixture {
    _tmp: tempfile::TempDir,
    ws: Workspaces,
  }

  /// A root repository `myproj` with one commit, and a workspaces folder
  /// next to it.
  fn fixture() -> Fixture {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("myproj");
    std::fs::create_dir(&root).unwrap();
    tgit(&root, &["init", "-q", "-b", "main"]);
    tgit(&root, &["config", "user.name", "Test Person"]);
    tgit(&root, &["config", "user.email", "test@example.com"]);
    // The merge runs with the user's configuration; this user does not
    // sign, and keeps line endings as they are (Git for Windows' own
    // config turns on core.autocrlf, which would check out CRLF).
    tgit(&root, &["config", "commit.gpgsign", "false"]);
    tgit(&root, &["config", "core.autocrlf", "false"]);
    std::fs::write(root.join("calc.py"), "def add(a, b):\n  return a - b\n")
      .unwrap();
    std::fs::write(root.join("README"), "hello\n").unwrap();
    tgit(&root, &["add", "-A"]);
    tgit(&root, &["commit", "-q", "-m", "initial"]);
    let ws = Workspaces::open(&root, &tmp.path().join("ws")).unwrap();
    Fixture { _tmp: tmp, ws }
  }

  #[test]
  fn slugs_and_proposed_names() {
    assert_eq!(
      slug("Fix the Typo in README!", 40),
      "fix-the-typo-in-readme"
    );
    assert_eq!(slug("../../etc/passwd", 40), "etc-passwd");
    assert_eq!(slug("--rm -rf /", 40), "rm-rf");
    assert_eq!(slug("äöü", 40), "");
    assert_eq!(
      propose_name("myproj", "Fix the typo in README please now", None),
      "myproj-fix-the-typo-in-readme"
    );
    assert_eq!(propose_name("myproj", "x", Some("Docs")), "myproj-docs");
    assert_eq!(
      propose_name("myproj", "x", Some("myproj-docs")),
      "myproj-docs",
      "no double prefix"
    );
    assert_eq!(propose_name("myproj", "!!!", None), "myproj-helper");
    assert_eq!(propose_name("myproj", "x", Some("../..")), "myproj-x");
    let long =
      propose_name("myproj", &"word ".repeat(40), Some(&"a".repeat(99)));
    assert!(long.len() <= MAX_NAME, "{long}");
    assert!(validate_name(&long).is_ok());
    assert_eq!(project_name(Path::new("/src/My Project")), "my-project");
    assert_eq!(project_name(Path::new("/")), "project");
  }

  #[test]
  fn names_from_outside_are_checked_strictly() {
    for good in ["myproj-fix", "a", "x_1-b"] {
      assert!(validate_name(good).is_ok(), "{good}");
    }
    for bad in [
      "",
      "..",
      "../x",
      "a/b",
      "a\\b",
      "-rf",
      ".hidden",
      "Upper",
      "a b",
      "a..b.",
      "end-",
      "x\0y",
      &"a".repeat(65),
    ] {
      assert!(validate_name(bad).is_err(), "{bad:?}");
    }
    for good in ["gemini", "mistral-small", "google/gemini-3:flash@x"] {
      assert!(validate_model(good).is_ok(), "{good}");
    }
    for bad in ["", "--no-lockdown", "-m", "a b", "a;b", "a\nb"] {
      assert!(validate_model(bad).is_err(), "{bad:?}");
    }
  }

  #[test]
  fn traversal_names_never_leave_the_workspaces_folder() {
    let f = fixture();
    for bad in ["..", "../myproj", "/etc", "a/../../x"] {
      assert!(f.ws.path(bad).is_err(), "{bad}");
      assert!(f.ws.load(bad).is_err(), "{bad}");
      assert!(f.ws.delete(bad).is_err(), "{bad}");
    }
    // The root itself still exists after the delete attempts.
    assert!(f.ws.root.join("calc.py").is_file());
  }

  #[test]
  fn workspaces_folder_inside_the_project_is_refused() {
    let f = fixture();
    let inside = f.ws.root.join("ws");
    let err = Workspaces::open(&f.ws.root, &inside)
      .unwrap_err()
      .to_string();
    assert!(err.contains("inside the project"), "{err}");
  }

  /// The workspaces folder often lives on another file system than the
  /// project (data folder on `/`, projects on a separate disk). Hard
  /// links cannot cross that, so the clone has to copy instead of
  /// failing with "Invalid cross-device link".
  #[cfg(target_os = "linux")]
  #[test]
  fn create_works_when_workspaces_live_on_another_file_system() {
    use std::os::unix::fs::MetadataExt;
    let f = fixture();
    let shm = Path::new("/dev/shm");
    let Ok(other) = tempfile::tempdir_in(shm) else {
      eprintln!("skipped: no /dev/shm");
      return;
    };
    let dev = |p: &Path| std::fs::metadata(p).unwrap().dev();
    if dev(&f.ws.root) == dev(other.path()) {
      eprintln!("skipped: /dev/shm is on the project's file system");
      return;
    }
    let ws = Workspaces::open(&f.ws.root, &other.path().join("ws")).unwrap();
    let meta = ws.create("Fix add in calc.py", Some("fix add")).unwrap();
    let repo = ws.repo_path(&meta).unwrap();
    assert!(repo.join("calc.py").is_file());
    assert_eq!(
      tgit(&repo, &["symbolic-ref", "--short", "HEAD"]),
      "myproj-fix-add"
    );
  }

  #[test]
  fn create_clones_branches_and_copies_identity() {
    let f = fixture();
    let meta = f.ws.create("Fix add in calc.py", Some("fix add")).unwrap();
    assert_eq!(meta.name, "myproj-fix-add");
    assert_eq!(meta.branch, meta.name);
    assert_eq!(meta.state, State::Created);
    assert_eq!(meta.base_branch.as_deref(), Some("main"));
    assert_eq!(meta.base_commit, tgit(&f.ws.root, &["rev-parse", "HEAD"]));
    let repo = f.ws.repo_path(&meta).unwrap();
    assert_eq!(repo, f.ws.dir.join("myproj-fix-add").join("myproj"));
    assert!(repo.join("calc.py").is_file());
    // A real clone, not a worktree: .git is a folder.
    assert!(repo.join(".git").is_dir());
    assert_eq!(
      tgit(&repo, &["symbolic-ref", "--short", "HEAD"]),
      "myproj-fix-add"
    );
    assert_eq!(tgit(&repo, &["config", "user.name"]), "Test Person");
    assert_eq!(tgit(&repo, &["config", "user.email"]), "test@example.com");
    let origin = tgit(&repo, &["remote", "get-url", "origin"]);
    assert_eq!(
      crate::paths::canonical(origin).unwrap(),
      f.ws.root,
      "origin is the root"
    );
    assert!(f.ws.data_path(&meta.name).unwrap().is_dir());
    assert_eq!(f.ws.load(&meta.name).unwrap(), meta);
    // The same hint again gets a fresh name.
    let again = f.ws.create("Fix add again", Some("fix add")).unwrap();
    assert_eq!(again.name, "myproj-fix-add-2");
    assert_eq!(
      f.ws
        .list()
        .iter()
        .map(|m| m.name.as_str())
        .collect::<Vec<_>>(),
      ["myproj-fix-add", "myproj-fix-add-2"]
    );
  }

  #[test]
  fn helper_changes_are_committed_unsigned_and_diffed() {
    let f = fixture();
    let meta = f.ws.create("fix add", None).unwrap();
    let repo = f.ws.repo_path(&meta).unwrap();
    assert!(!f.ws.commit_changes(&meta, "nothing").unwrap());
    std::fs::write(repo.join("calc.py"), "def add(a, b):\n  return a + b\n")
      .unwrap();
    std::fs::write(repo.join("NEW.md"), "new\n").unwrap();
    // Even with signing switched on in the clone, the helper's commit is
    // not signed (it would ask for a passphrase).
    tgit(&repo, &["config", "commit.gpgsign", "true"]);
    assert!(
      f.ws
        .commit_changes(&meta, "fix add (chook subagent, m)")
        .unwrap()
    );
    assert_eq!(
      tgit(&repo, &["log", "-1", "--format=%s|%an|%G?"]),
      "fix add (chook subagent, m)|Test Person|N"
    );
    let diff = f.ws.diff(&meta).unwrap();
    assert_eq!(diff.files, ["NEW.md", "calc.py"]);
    assert_eq!((diff.added, diff.removed), (2, 1));
    assert!(diff.stat.contains("2 files changed"), "{}", diff.stat);
    assert!(diff.patch.contains("+  return a + b"), "{}", diff.patch);
    // The root is untouched.
    assert!(!f.ws.root.join("NEW.md").exists());
  }

  #[test]
  fn hooks_planted_in_a_workspace_do_not_run() {
    if cfg!(windows) {
      return;
    }
    let f = fixture();
    let meta = f.ws.create("hook", None).unwrap();
    let repo = f.ws.repo_path(&meta).unwrap();
    let marker = f.ws.dir.join("hook-ran");
    // pre-commit is skipped by --no-verify anyway; post-commit and
    // reference-transaction are not.
    for name in ["pre-commit", "post-commit", "reference-transaction"] {
      let hook = repo.join(".git").join("hooks").join(name);
      std::fs::write(
        &hook,
        format!("#!/bin/sh\necho {name} >> '{}'\n", marker.display()),
      )
      .unwrap();
      #[cfg(unix)]
      {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755))
          .unwrap();
      }
    }
    std::fs::write(repo.join("x"), "x\n").unwrap();
    assert!(f.ws.commit_changes(&meta, "x").unwrap());
    let ran = std::fs::read_to_string(&marker).unwrap_or_default();
    assert!(ran.is_empty(), "planted hooks ran: {ran}");
  }

  fn helper_edit(f: &Fixture, hint: &str, file: &str, text: &str) -> Meta {
    let mut meta = f.ws.create(hint, Some(hint)).unwrap();
    meta.model = Some("m".into());
    let repo = f.ws.repo_path(&meta).unwrap();
    std::fs::write(repo.join(file), text).unwrap();
    assert!(f.ws.commit_changes(&meta, hint).unwrap());
    meta
  }

  #[test]
  fn merge_brings_the_changes_into_the_root() {
    let f = fixture();
    let meta =
      helper_edit(&f, "fix", "calc.py", "def add(a, b):\n  return a + b\n");
    let before = tgit(&f.ws.root, &["rev-parse", "HEAD"]);
    // Uncommitted changes to other files do not block the merge.
    std::fs::write(f.ws.root.join("README"), "edited by the user\n").unwrap();
    let merged = f.ws.merge(&meta).unwrap();
    assert_eq!(merged.branch.as_deref(), Some("main"));
    assert_eq!(merged.files, 1);
    assert_eq!(merged.commit, tgit(&f.ws.root, &["rev-parse", "HEAD"]));
    assert_eq!(
      std::fs::read_to_string(f.ws.root.join("calc.py")).unwrap(),
      "def add(a, b):\n  return a + b\n"
    );
    // A real merge commit (--no-ff) whose first parent is the old HEAD.
    assert_eq!(tgit(&f.ws.root, &["rev-parse", "HEAD^1"]), before);
    let subject = tgit(&f.ws.root, &["log", "-1", "--format=%s"]);
    assert_eq!(subject, "Merge chook helper myproj-fix");
    // No branch or ref is left behind in the user's project.
    assert_eq!(
      tgit(&f.ws.root, &["for-each-ref", "--format=%(refname)"]),
      "refs/heads/main"
    );
    assert_eq!(
      std::fs::read_to_string(f.ws.root.join("README")).unwrap(),
      "edited by the user\n"
    );
  }

  #[test]
  fn a_merged_workspace_can_go_without_losing_its_commits() {
    let f = fixture();
    let meta = helper_edit(&f, "fix", "calc.py", "x = 1\n");
    let clone = f.ws.repo_path(&meta).unwrap();
    let head = tgit(&clone, &["rev-parse", "HEAD"]);
    f.ws.merge(&meta).unwrap();
    f.ws.delete(&meta.name).unwrap();
    assert!(!f.ws.path(&meta.name).unwrap().exists());
    // The helper's commit is the merge commit's second parent: it stays
    // in the project's history without the workspace or any branch.
    assert_eq!(tgit(&f.ws.root, &["rev-parse", "HEAD^2"]), head);
    tgit(&f.ws.root, &["merge-base", "--is-ancestor", &head, "HEAD"]);
    assert_eq!(
      tgit(&f.ws.root, &["log", "-1", "--format=%s", &head]),
      "fix"
    );
  }

  #[test]
  fn uncommitted_work_in_a_clone_is_found() {
    let f = fixture();
    let meta = f.ws.create("look", Some("look")).unwrap();
    assert_eq!(f.ws.uncommitted(&meta).unwrap(), Vec::<String>::new());
    let clone = f.ws.repo_path(&meta).unwrap();
    std::fs::write(clone.join("calc.py"), "edited in a shell\n").unwrap();
    std::fs::write(clone.join("new.txt"), "new\n").unwrap();
    let mut found = f.ws.uncommitted(&meta).unwrap();
    found.sort();
    assert_eq!(found, ["calc.py", "new.txt"]);
    // Committed, it is a change of the branch instead.
    f.ws.commit_changes(&meta, "x").unwrap();
    assert!(f.ws.uncommitted(&meta).unwrap().is_empty());
  }

  #[test]
  fn finished_unmerged_workspaces_go_stale_after_some_days() {
    let f = fixture();
    let mut meta = f.ws.create("old", Some("old")).unwrap();
    let now = Local::now();
    meta.updated = Some(now - chrono::Duration::days(20));
    for (state, stale) in [
      (State::Done, true),
      (State::Failed, true),
      (State::Timeout, true),
      (State::Interrupted, true),
      (State::Merged, false),
      (State::Dropped, false),
      (State::Running, false),
      (State::Queued, false),
    ] {
      meta.state = state;
      assert_eq!(is_stale(&meta, 14, now), stale, "{state:?}");
    }
    meta.state = State::Done;
    assert!(!is_stale(&meta, 21, now));
    meta.updated = Some(now - chrono::Duration::days(2));
    assert!(!is_stale(&meta, 14, now));
    // Without an update the end of its run counts, else its making.
    meta.updated = None;
    meta.finished = Some(now - chrono::Duration::days(15));
    assert_eq!(last_change(&meta), meta.finished.unwrap());
    assert!(is_stale(&meta, 14, now));
  }

  #[test]
  fn merge_conflict_is_aborted_and_reported() {
    let f = fixture();
    let meta =
      helper_edit(&f, "fix", "calc.py", "def add(a, b):\n  return a + b\n");
    // Meanwhile the user changed the same line and committed it.
    std::fs::write(f.ws.root.join("calc.py"), "def add(a, b):\n  return b\n")
      .unwrap();
    tgit(&f.ws.root, &["commit", "-q", "-am", "user change"]);
    let before = tgit(&f.ws.root, &["rev-parse", "HEAD"]);
    let err = format!("{:#}", f.ws.merge(&meta).unwrap_err());
    assert!(err.contains("CONFLICT"), "{err}");
    assert!(err.contains("the merge was aborted"), "{err}");
    assert_eq!(tgit(&f.ws.root, &["rev-parse", "HEAD"]), before);
    assert_eq!(tgit(&f.ws.root, &["status", "--porcelain"]), "");
    assert!(!merge_in_progress(&f.ws.root));
  }

  #[test]
  fn merge_refuses_when_touched_files_are_dirty_in_the_root() {
    let f = fixture();
    let meta =
      helper_edit(&f, "fix", "calc.py", "def add(a, b):\n  return a + b\n");
    std::fs::write(f.ws.root.join("calc.py"), "user's unsaved work\n").unwrap();
    let before = tgit(&f.ws.root, &["rev-parse", "HEAD"]);
    let err = format!("{:#}", f.ws.merge(&meta).unwrap_err());
    assert!(err.contains("uncommitted changes to `calc.py`"), "{err}");
    assert_eq!(tgit(&f.ws.root, &["rev-parse", "HEAD"]), before);
    assert_eq!(
      std::fs::read_to_string(f.ws.root.join("calc.py")).unwrap(),
      "user's unsaved work\n"
    );
    // An untracked file in the way blocks it too.
    let new = helper_edit(&f, "new", "NEW.md", "from the helper\n");
    std::fs::write(f.ws.root.join("NEW.md"), "the user's own\n").unwrap();
    let err = format!("{:#}", f.ws.merge(&new).unwrap_err());
    assert!(err.contains("`NEW.md`"), "{err}");
  }

  #[test]
  fn merge_without_changes_is_refused() {
    let f = fixture();
    let meta = f.ws.create("nothing", None).unwrap();
    let err = f.ws.merge(&meta).unwrap_err().to_string();
    assert!(err.contains("no changes"), "{err}");
  }

  #[test]
  fn delete_removes_only_the_workspace() {
    let f = fixture();
    let meta = f.ws.create("drop me", None).unwrap();
    let path = f.ws.path(&meta.name).unwrap();
    assert!(path.is_dir());
    f.ws.delete(&meta.name).unwrap();
    assert!(!path.exists());
    assert!(f.ws.dir.is_dir());
    assert!(f.ws.root.join("calc.py").is_file());
    assert!(f.ws.delete(&meta.name).is_err(), "already gone");
  }

  #[test]
  fn workspaces_of_other_projects_are_invisible() {
    let f = fixture();
    let meta = f.ws.create("mine", None).unwrap();
    let mut other = meta.clone();
    other.root = PathBuf::from("/somewhere/else");
    f.ws.save(&other).unwrap();
    assert!(f.ws.load(&meta.name).is_err());
    assert!(f.ws.list().is_empty());
    assert!(f.ws.delete(&meta.name).is_err());
    assert_eq!(list_dir(&f.ws.dir).len(), 1, "still listed for the shell");
  }

  /// A helper's commit has a subject of its own: the line it wrote, else
  /// its name and task, never the text of a later message to it; the
  /// attribution goes below. Its branch keeps one commit, also after
  /// follow-up turns, and a turn that changed nothing leaves it alone.
  #[test]
  fn a_helpers_branch_holds_one_commit_that_says_what_it_does() {
    let f = fixture();
    let mut meta = f
      .ws
      .create_with(
        "Goal: Fix add in calc.py",
        Some("fix"),
        None,
        &[],
        Some("calc".into()),
        None,
      )
      .unwrap();
    meta.model = Some("m".into());
    let repo = f.ws.repo_path(&meta).unwrap();
    let log = |range: &str| tgit(&repo, &["log", "--format=%s", range]);
    let range = format!("{}..HEAD", meta.base_commit);
    std::fs::write(repo.join("calc.py"), "def add(a, b):\n  return a + b\n")
      .unwrap();
    // No line of its own: name and task, without the task's label.
    let files = vec!["calc.py".to_string()];
    let message = commit_message(&meta, Some("Fixed it."), None, &files, None);
    assert!(f.ws.commit_changes(&meta, &message).unwrap());
    assert_eq!(log(&range), "calc: Fix add in calc.py");
    let body = tgit(&repo, &["log", "-1", "--format=%b"]);
    assert!(body.contains("- calc.py"), "{body}");
    assert!(body.ends_with("(chook subagent, m)"), "{body}");
    // The orchestrator asks for its patch: a turn without changes, its
    // message the last task. The commit stays as it was.
    meta.last_task = Some(
      "Please print the full git patch of your changes (`git diff`)".into(),
    );
    let previous = f.ws.branch_subject(&meta);
    assert_eq!(previous.as_deref(), Some("calc: Fix add in calc.py"));
    let message = commit_message(
      &meta,
      Some("Here is the patch: ..."),
      previous.as_deref(),
      &files,
      None,
    );
    assert!(!message.contains("Please"), "{message}");
    assert!(!f.ws.commit_changes(&meta, &message).unwrap());
    assert_eq!(log(&range), "calc: Fix add in calc.py");
    // More work in a later turn, with a subject of its own: still one
    // commit, now with that subject.
    std::fs::write(repo.join("NEW.md"), "tests\n").unwrap();
    let summary = "Added tests.\n\nCommit: `Fix add and test it`";
    let message =
      commit_message(&meta, Some(summary), previous.as_deref(), &files, None);
    assert!(f.ws.commit_changes(&meta, &message).unwrap());
    assert_eq!(log(&range), "Fix add and test it");
    assert_eq!(f.ws.changed_files(&meta).unwrap(), ["NEW.md", "calc.py"]);
    // Yet more work without a line of its own keeps that subject.
    std::fs::write(repo.join("NEW.md"), "more tests\n").unwrap();
    let previous = f.ws.branch_subject(&meta);
    let message =
      commit_message(&meta, Some("Done."), previous.as_deref(), &files, None);
    assert!(f.ws.commit_changes(&meta, &message).unwrap());
    assert_eq!(log(&range), "Fix add and test it");
    // A helper that ended early says so below the subject.
    let message =
      commit_message(&meta, None, None, &[], Some(State::Interrupted));
    assert!(
      message.contains("The helper ended: interrupted."),
      "{message}"
    );
  }

  #[test]
  fn commit_subjects_come_from_the_last_commit_line() {
    assert_eq!(
      commit_subject("Did it.\nCommit: Add install rules\n"),
      Some("Add install rules".into())
    );
    assert_eq!(
      commit_subject("Commit: first\n- **Commit:** \"Second one\""),
      Some("Second one".into())
    );
    assert_eq!(commit_subject("Commit:   \nNo subject here"), None);
    assert_eq!(commit_subject("I will commit: later"), None);
    let long = format!("Commit: {}", "x".repeat(100));
    assert_eq!(commit_subject(&long).unwrap().chars().count(), 72);
  }

  /// The project can have a helper's work without a merge through chook:
  /// merged with git, or the same changes applied by hand. Anything less
  /// (other changes, uncommitted work in the clone, no changes at all)
  /// is not merged.
  #[test]
  fn work_the_project_has_already_counts_as_merged() {
    let f = fixture();
    let fixed = "def add(a, b):\n  return a + b\n";
    let by_hand = helper_edit(&f, "hand", "calc.py", fixed);
    let other = helper_edit(&f, "other", "README", "hello there\n");
    let unchanged = f.ws.create("nothing", None).unwrap();
    assert_eq!(f.ws.integrated(&by_hand).unwrap(), None);
    assert_eq!(f.ws.integrated(&unchanged).unwrap(), None);
    // The user (or the main agent) applies the same change by hand, and
    // the project goes on.
    std::fs::write(f.ws.root.join("calc.py"), fixed).unwrap();
    tgit(&f.ws.root, &["commit", "-q", "-am", "fix add by hand"]);
    std::fs::write(f.ws.root.join("LATER.md"), "later\n").unwrap();
    tgit(&f.ws.root, &["add", "-A"]);
    tgit(&f.ws.root, &["commit", "-q", "-m", "later work"]);
    let head = tgit(&f.ws.root, &["rev-parse", "HEAD"]);
    assert_eq!(
      f.ws.integrated(&by_hand).unwrap(),
      Some(vec![("myproj".to_string(), head.clone())])
    );
    // Nothing of the project's changed: no ref left in the clone either.
    assert_eq!(tgit(&f.ws.root, &["rev-parse", "HEAD"]), head);
    let clone = f.ws.repo_path(&by_hand).unwrap();
    assert!(
      !tgit(&clone, &["for-each-ref", "--format=%(refname)"])
        .contains("refs/chook/")
    );
    // Uncommitted work in the clone is not in the project.
    std::fs::write(clone.join("NOTES"), "mine\n").unwrap();
    assert_eq!(f.ws.integrated(&by_hand).unwrap(), None);
    std::fs::remove_file(clone.join("NOTES")).unwrap();
    // A different change is not merged ...
    assert_eq!(f.ws.integrated(&other).unwrap(), None);
    // ... until the user merges it with git.
    let branch = format!("refs/heads/{}", other.branch);
    tgit(
      &f.ws.root,
      &[
        "fetch",
        "-q",
        f.ws.repo_path(&other).unwrap().to_str().unwrap(),
        &format!("{branch}:refs/heads/theirs"),
      ],
    );
    tgit(&f.ws.root, &["merge", "-q", "--no-edit", "theirs"]);
    assert!(f.ws.integrated(&other).unwrap().is_some());
  }

  #[test]
  fn file_lists_read_naturally() {
    let files = |n: usize| (0..n).map(|i| format!("f{i}")).collect::<Vec<_>>();
    assert_eq!(list_files(&files(1)), "`f0`");
    assert_eq!(list_files(&files(2)), "`f0` and `f1`");
    assert_eq!(list_files(&files(3)), "`f0`, `f1` and `f2`");
    assert_eq!(list_files(&files(5)), "`f0`, `f1`, `f2` and 2 more");
  }
}

#[cfg(test)]
mod multi_tests {
  use super::*;

  fn tgit(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
      .arg("-C")
      .arg(dir)
      .args(args)
      .env(
        "GIT_CONFIG_GLOBAL",
        if cfg!(windows) { "NUL" } else { "/dev/null" },
      )
      .env("GIT_CONFIG_NOSYSTEM", "1")
      .output()
      .expect("git");
    assert!(
      out.status.success(),
      "git {args:?}: {}{}",
      String::from_utf8_lossy(&out.stderr),
      String::from_utf8_lossy(&out.stdout)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
  }

  fn repo(dir: &Path, file: &str, text: &str) {
    std::fs::create_dir_all(dir).unwrap();
    tgit(dir, &["init", "-q", "-b", "main"]);
    tgit(dir, &["config", "user.name", "Test Person"]);
    tgit(dir, &["config", "user.email", "test@example.com"]);
    tgit(dir, &["config", "commit.gpgsign", "false"]);
    // Line endings as written (see `fixture` in the tests above).
    tgit(dir, &["config", "core.autocrlf", "false"]);
    std::fs::write(dir.join(file), text).unwrap();
    tgit(dir, &["add", "-A"]);
    tgit(dir, &["commit", "-q", "-m", "initial"]);
  }

  struct Multi {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    ws: Workspaces,
  }

  /// A folder `shop` holding the repositories `api` and `web`, merged in
  /// the order `order` (default: by name).
  fn multi(order: &[&str]) -> Multi {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("shop");
    repo(&root.join("api"), "lib.rs", "pub fn price() -> u32 { 1 }\n");
    repo(&root.join("web"), "index.html", "<p>price</p>\n");
    let root = crate::paths::canonical(&root).unwrap();
    let order: Vec<String> = order.iter().map(|s| s.to_string()).collect();
    let repos = repo_set(&root, &[], &order).unwrap();
    let ws =
      Workspaces::open_with(&root, &tmp.path().join("ws"), repos).unwrap();
    Multi {
      _tmp: tmp,
      root,
      ws,
    }
  }

  fn edit(m: &Multi, meta: &Meta, repo: &str, file: &str, text: &str) {
    let clone = m.ws.clone_path(meta, repo).unwrap();
    std::fs::write(clone.join(file), text).unwrap();
  }

  #[test]
  fn repo_sets_come_from_the_folder_the_config_and_the_order() {
    let tmp = tempfile::tempdir().unwrap();
    let base = crate::paths::canonical(tmp.path()).unwrap();
    // A folder of repositories: each one directly in it, by name.
    let shop = base.join("shop");
    repo(&shop.join("web"), "a", "a\n");
    repo(&shop.join("api"), "a", "a\n");
    std::fs::create_dir_all(shop.join("notes")).unwrap();
    let names = |r: &[RepoSpec]| -> Vec<String> {
      r.iter().map(|r| r.name.clone()).collect()
    };
    assert_eq!(names(&repo_set(&shop, &[], &[]).unwrap()), ["api", "web"]);
    assert_eq!(
      names(&repo_set(&shop, &[], &["web".into()]).unwrap()),
      ["web", "api"]
    );
    // A repository with a sibling named in its config comes first.
    let app = base.join("app");
    repo(&app, "a", "a\n");
    repo(&base.join("Lib Core"), "a", "a\n");
    let set = repo_set(&app, &["../Lib Core".into()], &[]).unwrap();
    assert_eq!(names(&set), ["app", "lib-core"]);
    assert_eq!(set[1].path, base.join("Lib Core"));
    let set =
      repo_set(&app, &["../Lib Core".into()], &["lib-core".into()]).unwrap();
    assert_eq!(names(&set), ["lib-core", "app"]);
    // A plain repository: just itself.
    assert_eq!(names(&repo_set(&app, &[], &[]).unwrap()), ["app"]);
    // What a project file may not name.
    for bad in ["/etc", "~/x", "../../x", "a/../../x", "..", "../a/b", ""] {
      let err = repo_set(&app, &[bad.into()], &[]).unwrap_err().to_string();
      assert!(
        err.contains("must be") || err.contains("does not exist"),
        "{bad}: {err}"
      );
    }
    let err = repo_set(&app, &["../shop".into()], &[])
      .unwrap_err()
      .to_string();
    assert!(err.contains("not a git repository"), "{err}");
    let err = repo_set(&app, &[], &["nope".into()])
      .unwrap_err()
      .to_string();
    assert!(err.contains("`nope`"), "{err}");
    let empty = base.join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let err = repo_set(&empty, &[], &[]).unwrap_err().to_string();
    assert!(err.contains("not the top of a git repository"), "{err}");
    // Two folders that would get the same name, where the file system
    // tells them apart (on Windows and macOS `API` is `api` already).
    if !shop.join("API").exists() {
      repo(&shop.join("API"), "a", "a\n");
      let err = repo_set(&shop, &[], &[]).unwrap_err().to_string();
      assert!(err.contains("both be called `api`"), "{err}");
    }
  }

  #[test]
  fn a_workspace_holds_one_clone_per_repository_on_one_branch() {
    let m = multi(&[]);
    assert!(m.ws.multi());
    let meta = m.ws.create("Show the price", Some("price")).unwrap();
    assert_eq!(meta.name, "shop-price");
    assert!(meta.multi());
    let names: Vec<&str> = meta.repos.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["api", "web"]);
    let folder = m.ws.path(&meta.name).unwrap();
    assert_eq!(m.ws.helper_root(&meta).unwrap(), folder);
    for r in &meta.repos {
      let clone = folder.join(&r.name);
      assert!(clone.join(".git").is_dir(), "{}", r.name);
      assert_eq!(
        tgit(&clone, &["symbolic-ref", "--short", "HEAD"]),
        "shop-price"
      );
      assert_eq!(r.base_commit, tgit(&r.source, &["rev-parse", "HEAD"]));
      assert_eq!(r.base_branch.as_deref(), Some("main"));
    }
    let guide =
      std::fs::read_to_string(folder.join(INSTRUCTIONS_FILE)).unwrap();
    assert!(
      guide.contains("`api/`") && guide.contains("`web/`"),
      "{guide}"
    );
    assert!(guide.contains("in this order: api, web"), "{guide}");
    // Only the repositories asked for.
    let one = m
      .ws
      .create_in("web only", Some("web"), Some(&["web".to_string()]))
      .unwrap();
    assert_eq!(one.repos.len(), 1);
    assert!(!m.ws.path(&one.name).unwrap().join("api").exists());
    let err = m
      .ws
      .create_in("x", None, Some(&["db".to_string()]))
      .unwrap_err()
      .to_string();
    assert!(err.contains("not a repository of this project"), "{err}");
  }

  #[test]
  fn changes_are_committed_and_diffed_per_repository() {
    let m = multi(&[]);
    let meta = m.ws.create("price", None).unwrap();
    edit(&m, &meta, "api", "lib.rs", "pub fn price() -> u32 { 2 }\n");
    edit(&m, &meta, "web", "index.html", "<p>price: 2</p>\n");
    edit(&m, &meta, "web", "new.css", "p {}\n");
    assert!(m.ws.commit_changes(&meta, "price").unwrap());
    let d = m.ws.diff(&meta).unwrap();
    assert_eq!(d.files, ["api/lib.rs", "web/index.html", "web/new.css"]);
    assert_eq!((d.added, d.removed), (3, 2));
    assert_eq!(d.repos.len(), 2);
    assert_eq!(d.repos[1].files, ["web/index.html", "web/new.css"]);
    assert_eq!(d.repos[0].ahead, Some(1));
    assert_eq!(d.repos[0].behind, Some(0));
    assert!(
      d.patch.starts_with("# repository api (1 file, +1 -1)"),
      "{}",
      d.patch
    );
    assert!(
      d.patch
        .contains("diff --git a/web/index.html b/web/index.html")
    );
    assert!(d.patch.contains("+++ b/api/lib.rs"), "{}", d.patch);
    let stats = &d.repos[1].file_stats;
    assert_eq!(stats[1].path, "web/new.css");
    assert_eq!((stats[1].added, stats[1].removed), (Some(1), Some(0)));
    // The project moves on: one commit behind in web.
    std::fs::write(m.root.join("web/other.txt"), "x\n").unwrap();
    tgit(&m.root.join("web"), &["add", "-A"]);
    tgit(&m.root.join("web"), &["commit", "-q", "-m", "user"]);
    let web = meta.repos[1].clone();
    assert_eq!(m.ws.ahead_behind(&meta, &web), (Some(1), Some(1)));
  }

  #[test]
  fn the_repositories_of_a_projects_folders_share_one_workspace() {
    use crate::projects::{Folder, FolderAccess};
    // Two repositories in unrelated places and a folder of notes.
    let tmp = tempfile::tempdir().unwrap();
    let base = crate::paths::canonical(tmp.path()).unwrap();
    repo(
      &base.join("src/backend"),
      "lib.rs",
      "pub fn price() -> u32 { 1 }\n",
    );
    repo(&base.join("www/site"), "index.html", "<p>price</p>\n");
    std::fs::create_dir_all(base.join("notes")).unwrap();
    let folder = |name: &str, rel: &str| Folder {
      name: name.into(),
      path: base.join(rel),
      access: FolderAccess::Write,
    };
    let folders = [
      folder("notes", "notes"),
      folder("API", "src/backend"),
      folder("web", "www/site"),
    ];
    let names = |r: &[RepoSpec]| -> Vec<String> {
      r.iter().map(|r| r.name.clone()).collect()
    };
    let repos = folder_repos(&folders, &[]).unwrap();
    assert_eq!(names(&repos), ["api", "web"]);
    assert_eq!(repos[0].path, base.join("src/backend"));
    let ordered = folder_repos(&folders, &["web".into()]).unwrap();
    assert_eq!(names(&ordered), ["web", "api"]);
    assert!(
      folder_repos(&folders[..1], &[])
        .unwrap_err()
        .to_string()
        .contains("none of the project's folders")
    );
    // The workspace has a folder per repository, even for one, so that
    // the helper's paths start with the folder's name as the parent's do.
    let ws =
      Workspaces::open_with(&base.join("notes"), &base.join("ws"), repos)
        .unwrap()
        .with_folder_per_repo(true);
    assert!(ws.multi());
    let mut meta = ws.create("Show the price", Some("price")).unwrap();
    meta.model = Some("m".into());
    let folder = ws.path(&meta.name).unwrap();
    assert_eq!(ws.helper_root(&meta).unwrap(), folder);
    for r in ["api", "web"] {
      assert!(folder.join(r).join(".git").is_dir(), "{r}");
    }
    std::fs::write(folder.join("api/lib.rs"), "pub fn price() -> u32 { 2 }\n")
      .unwrap();
    std::fs::write(folder.join("web/index.html"), "<p>2</p>\n").unwrap();
    assert!(ws.commit_changes(&meta, "price").unwrap());
    assert_eq!(
      ws.diff(&meta).unwrap().files,
      ["api/lib.rs", "web/index.html"]
    );
    let merged = ws.merge(&meta).unwrap();
    assert_eq!(merged.repos.len(), 2);
    assert_eq!(
      std::fs::read_to_string(base.join("src/backend/lib.rs")).unwrap(),
      "pub fn price() -> u32 { 2 }\n"
    );
    assert_eq!(
      std::fs::read_to_string(base.join("www/site/index.html")).unwrap(),
      "<p>2</p>\n"
    );
    // One repository among the folders still gets its own folder.
    let one = folder_repos(&folders[..2], &[]).unwrap();
    let ws = Workspaces::open_with(&base.join("notes"), &base.join("ws2"), one)
      .unwrap()
      .with_folder_per_repo(true);
    let meta = ws.create("x", Some("one")).unwrap();
    assert!(meta.multi());
    assert!(ws.path(&meta.name).unwrap().join("api/.git").is_dir());
  }

  #[test]
  fn merges_go_in_the_configured_order_into_every_repository() {
    let m = multi(&["web", "api"]);
    let mut meta = m.ws.create("price", None).unwrap();
    meta.model = Some("m".into());
    edit(&m, &meta, "api", "lib.rs", "pub fn price() -> u32 { 2 }\n");
    edit(&m, &meta, "web", "index.html", "<p>price: 2</p>\n");
    m.ws.commit_changes(&meta, "price").unwrap();
    let merged = m.ws.merge(&meta).unwrap();
    assert!(merged.failed.is_none());
    let order: Vec<&str> =
      merged.repos.iter().map(|r| r.repo.as_str()).collect();
    assert_eq!(order, ["web", "api"]);
    for (repo, file, text) in [
      ("api", "lib.rs", "pub fn price() -> u32 { 2 }\n"),
      ("web", "index.html", "<p>price: 2</p>\n"),
    ] {
      let dir = m.root.join(repo);
      assert_eq!(std::fs::read_to_string(dir.join(file)).unwrap(), text);
      assert_eq!(
        tgit(&dir, &["log", "-1", "--format=%s"]),
        "Merge chook helper shop-price"
      );
      assert_eq!(
        tgit(&dir, &["for-each-ref", "--format=%(refname)"]),
        "refs/heads/main"
      );
    }
  }

  #[test]
  fn nothing_is_merged_when_one_repository_is_not_ready() {
    let m = multi(&[]);
    let mut meta = m.ws.create("price", None).unwrap();
    meta.model = Some("m".into());
    edit(&m, &meta, "api", "lib.rs", "pub fn price() -> u32 { 2 }\n");
    edit(&m, &meta, "web", "index.html", "<p>price: 2</p>\n");
    m.ws.commit_changes(&meta, "price").unwrap();
    let api_before = tgit(&m.root.join("api"), &["rev-parse", "HEAD"]);
    // web, merged second, has the file open in the user's editor.
    std::fs::write(m.root.join("web/index.html"), "unsaved\n").unwrap();
    let err = format!("{:#}", m.ws.merge(&meta).unwrap_err());
    assert!(err.starts_with("in web: not merged"), "{err}");
    assert_eq!(
      tgit(&m.root.join("api"), &["rev-parse", "HEAD"]),
      api_before
    );
    tgit(&m.root.join("web"), &["checkout", "--", "index.html"]);
    // A conflict in web is found before api is merged too.
    std::fs::write(m.root.join("web/index.html"), "<p>cost</p>\n").unwrap();
    tgit(&m.root.join("web"), &["commit", "-q", "-am", "user"]);
    let err = format!("{:#}", m.ws.merge(&meta).unwrap_err());
    assert!(
      err.contains("in web: not merged: the changes conflict"),
      "{err}"
    );
    assert!(err.contains("`index.html`"), "{err}");
    assert_eq!(
      tgit(&m.root.join("api"), &["rev-parse", "HEAD"]),
      api_before
    );
    for repo in ["api", "web"] {
      let dir = m.root.join(repo);
      assert_eq!(tgit(&dir, &["status", "--porcelain"]), "");
      assert!(!merge_in_progress(&dir));
      assert_eq!(
        tgit(&dir, &["for-each-ref", "--format=%(refname)"]),
        "refs/heads/main"
      );
    }
  }

  #[cfg(unix)]
  #[test]
  fn a_merge_that_fails_late_stops_there_and_can_be_finished() {
    use std::os::unix::fs::PermissionsExt;
    let m = multi(&[]);
    let mut meta = m.ws.create("price", None).unwrap();
    meta.model = Some("m".into());
    edit(&m, &meta, "api", "lib.rs", "pub fn price() -> u32 { 2 }\n");
    edit(&m, &meta, "web", "index.html", "<p>price: 2</p>\n");
    m.ws.commit_changes(&meta, "price").unwrap();
    // The user's own hook in web refuses the merge commit.
    let hook = m.root.join("web/.git/hooks/pre-merge-commit");
    std::fs::write(&hook, "#!/bin/sh\necho no merges today >&2\nexit 1\n")
      .unwrap();
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755))
      .unwrap();
    let merged = m.ws.merge(&meta).unwrap();
    assert_eq!(merged.repos.len(), 1);
    assert_eq!(merged.repos[0].repo, "api");
    let failed = merged.failed.clone().unwrap();
    assert!(failed.starts_with("in web: "), "{failed}");
    assert!(failed.contains("the merge was aborted"), "{failed}");
    let web = m.root.join("web");
    assert_eq!(tgit(&web, &["status", "--porcelain"]), "");
    assert_eq!(tgit(&web, &["log", "-1", "--format=%s"]), "initial");
    // Recorded as the supervisor does; the rest is merged later.
    meta.repos[0].merged = Some(merged.repos[0].commit.clone());
    let left = m.ws.diff(&meta).unwrap();
    assert_eq!(left.files, ["web/index.html"]);
    std::fs::remove_file(&hook).unwrap();
    let rest = m.ws.merge(&meta).unwrap();
    assert!(rest.failed.is_none());
    let order: Vec<&str> = rest.repos.iter().map(|r| r.repo.as_str()).collect();
    assert_eq!(order, ["web"]);
    assert_eq!(
      tgit(&web, &["log", "-1", "--format=%s"]),
      "Merge chook helper shop-price"
    );
    meta.repos[1].merged = Some(rest.repos[0].commit.clone());
    let err = m.ws.merge(&meta).unwrap_err().to_string();
    assert!(err.contains("merged already"), "{err}");
  }

  /// Every file below `dir` by (device, inode), symbolic links not
  /// followed.
  #[cfg(unix)]
  fn inodes(dir: &Path) -> std::collections::HashSet<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let mut out = std::collections::HashSet::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
      for e in std::fs::read_dir(&d).unwrap().flatten() {
        let m = e.path().symlink_metadata().unwrap();
        if m.is_dir() {
          stack.push(e.path());
        } else if m.is_file() {
          out.insert((m.dev(), m.ino()));
        }
      }
    }
    out
  }

  /// A repository the helper only reads (a read-only folder of the
  /// project, or one the model names) is not copied: the workspace has
  /// no folder for it, not a single file of it, and the helper gets the
  /// repository itself as a read-only folder. Its changes, merges and
  /// copies leave it out.
  #[test]
  fn repositories_only_read_are_shared_not_copied() {
    use crate::projects::{Folder, FolderAccess};
    let tmp = tempfile::tempdir().unwrap();
    let base = crate::paths::canonical(tmp.path()).unwrap();
    repo(&base.join("app"), "main.c", "int main() { return 1; }\n");
    repo(&base.join("refsdk"), "sdk.h", "int sdk(void);\n");
    // A larger reference: what a copy would cost.
    std::fs::write(base.join("refsdk/blob.bin"), vec![7u8; 2_000_000]).unwrap();
    tgit(&base.join("refsdk"), &["add", "-A"]);
    tgit(&base.join("refsdk"), &["commit", "-q", "-m", "blob"]);
    let folders = vec![
      Folder {
        name: "app".into(),
        path: base.join("app"),
        access: FolderAccess::Write,
      },
      Folder {
        name: "refsdk".into(),
        path: base.join("refsdk"),
        access: FolderAccess::Read,
      },
    ];
    let repos = folder_repos(&folders, &[]).unwrap();
    assert!(!repos[0].read_only);
    assert!(repos[1].read_only);
    let ws = Workspaces::open_with(&base.join("app"), &base.join("ws"), repos)
      .unwrap()
      .with_folder_per_repo(true);
    let mut meta = ws.create("use the sdk", Some("sdk")).unwrap();
    meta.model = Some("m".into());
    let folder = ws.path(&meta.name).unwrap();
    assert!(folder.join("app/main.c").is_file());
    assert!(!folder.join("refsdk").exists(), "the reference was copied");
    assert!(meta.repos[1].shared);
    assert_eq!(meta.clones().len(), 1);
    #[cfg(unix)]
    {
      let theirs = inodes(&base.join("refsdk"));
      let ours = inodes(&folder);
      assert!(
        ours.is_disjoint(&theirs),
        "files of the reference are in it"
      );
    }
    assert!(
      disk_usage(&folder) < 1_000_000,
      "{} bytes",
      disk_usage(&folder)
    );
    // The helper's folders: its clone, then the reference itself.
    let got = ws.helper_folders(&meta).unwrap().unwrap();
    assert_eq!(got.len(), 2);
    assert_eq!(
      (got[0].name.as_str(), got[0].access),
      ("app", FolderAccess::Write)
    );
    assert_eq!(got[0].path, folder.join("app"));
    assert_eq!(
      (got[1].name.as_str(), got[1].access),
      ("refsdk", FolderAccess::Read)
    );
    assert_eq!(got[1].path, base.join("refsdk"));
    assert_eq!(ws.helper_root(&meta).unwrap(), folder.join("app"));
    let notes =
      std::fs::read_to_string(folder.join(INSTRUCTIONS_FILE)).unwrap();
    assert!(notes.contains("`refsdk/` (read-only"), "{notes}");
    assert!(notes.contains("in this order: app."), "{notes}");
    // Changes, merge and the rest look at the clone only.
    std::fs::write(folder.join("app/main.c"), "int main() { return 0; }\n")
      .unwrap();
    assert!(ws.commit_changes(&meta, "fix").unwrap());
    assert_eq!(ws.diff(&meta).unwrap().files, ["app/main.c"]);
    assert!(ws.uncommitted(&meta).unwrap().is_empty());
    let merged = ws.merge(&meta).unwrap();
    assert_eq!(merged.repos.len(), 1);
    assert_eq!(merged.repos[0].repo, "app");
    // A writable repository the model names as only to be read is
    // shared too; one that would leave nothing to change is refused.
    let names =
      |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    let err = ws
      .create_with("x", None, Some(&names(&["refsdk"])), &[], None, None)
      .unwrap_err();
    assert!(format!("{err:#}").contains("at least one"), "{err:#}");
  }

  /// A repository can leave the project (the session started again
  /// without that folder). A workspace with a clone of it can still be
  /// looked at, cleaned up and dropped; only merging changes into it is
  /// refused.
  #[test]
  fn a_repository_that_left_the_project_blocks_no_look_and_no_drop() {
    let m = multi(&[]);
    let meta = m.ws.create("price", Some("price")).unwrap();
    edit(&m, &meta, "web", "index.html", "<p>price: 2</p>\n");
    assert!(m.ws.commit_changes(&meta, "price").unwrap());
    // The project now has only web.
    let only_web: Vec<RepoSpec> = m
      .ws
      .repos
      .iter()
      .filter(|r| r.name == "web")
      .cloned()
      .collect();
    let ws = Workspaces::open_with(&m.root, &m.ws.dir, only_web).unwrap();
    let meta = ws.load(&meta.name).unwrap();
    let diff = ws.diff(&meta).unwrap();
    assert_eq!(diff.files, ["web/index.html"]);
    assert!(ws.blocking(&meta).unwrap().is_empty());
    assert!(ws.integrated(&meta).unwrap().is_none());
    assert!(ws.merge(&meta).is_ok());
    ws.delete(&meta.name).unwrap();
    assert!(!ws.path(&meta.name).unwrap().exists());
  }

  #[test]
  fn records_outlive_the_session_and_record_drops() {
    let m = multi(&[]);
    let mut meta = m.ws.create("price", None).unwrap();
    meta.session = Some("conv-1".into());
    // Created cannot become done without running.
    meta.state = State::Done;
    let err = m.ws.save(&meta).unwrap_err().to_string();
    assert!(err.contains("cannot go from created to done"), "{err}");
    for state in [State::Queued, State::Running, State::Done] {
      meta.state = state;
      m.ws.save(&meta).unwrap();
    }
    // A new chook session opens the same folder.
    let again =
      Workspaces::open_with(&m.root, &m.ws.dir, m.ws.repos.clone()).unwrap();
    let loaded = again.load(&meta.name).unwrap();
    assert_eq!(loaded.state, State::Done);
    assert_eq!(loaded.session.as_deref(), Some("conv-1"));
    assert!(loaded.updated.is_some());
    assert_eq!(loaded.repos, meta.repos);
    // The copy in the folder says the same.
    let copy =
      read_meta(&m.ws.path(&meta.name).unwrap().join(META_FILE)).unwrap();
    assert_eq!(copy.state, State::Done);
    // Dropping deletes the folder; the record stays, as dropped.
    again.delete(&meta.name).unwrap();
    let mut gone = again.load(&meta.name).unwrap();
    gone.state = State::Dropped;
    again.save(&gone).unwrap();
    assert!(!again.path(&meta.name).unwrap().exists());
    assert!(again.list().is_empty());
    assert_eq!(again.list_all().len(), 1);
    // Its name is not given out again while the record is there.
    let next = again.create("price", None).unwrap();
    assert_eq!(next.name, "shop-price-2");
  }

  #[test]
  fn only_the_users_decisions_are_flushed_to_disk() {
    let m = multi(&[]);
    let before = crate::scratch::flushes();
    let mut meta = m
      .ws
      .create_with(
        "price",
        None,
        None,
        &[],
        Some("docs".into()),
        Some("c".into()),
      )
      .unwrap();
    // Made with its short name and session in one record.
    assert_eq!(meta.short_name.as_deref(), Some("docs"));
    assert_eq!(meta.session.as_deref(), Some("c"));
    for state in [State::Queued, State::Running, State::Done] {
      meta.state = state;
      m.ws.save(&meta).unwrap();
    }
    assert_eq!(crate::scratch::flushes(), before, "bookkeeping is not");
    // An unchanged record is not written again.
    let kept = m.ws.load(&meta.name).unwrap();
    m.ws.save(&kept).unwrap();
    assert_eq!(m.ws.load(&meta.name).unwrap().updated, kept.updated);
    // Merged is the user's decision: the record and its copy, each with
    // its folder on Unix.
    meta.state = State::Merged;
    m.ws.save(&meta).unwrap();
    let expected = if cfg!(unix) { 4 } else { 2 };
    assert_eq!(crate::scratch::flushes(), before + expected);
    assert_ne!(m.ws.load(&meta.name).unwrap().updated, kept.updated);
  }

  #[test]
  fn records_emptied_by_a_power_loss_are_rebuilt() {
    let m = multi(&[]);
    let a = m.ws.create("price", None).unwrap();
    let b = m.ws.create("stock", None).unwrap();
    // An unflushed record after a power loss: there, but empty.
    let reg = m.ws.registry();
    std::fs::write(reg.path().join(format!("{}.json", a.name)), "").unwrap();
    std::fs::write(reg.path().join(format!("{}.json", b.name)), "").unwrap();
    // The copy of b is empty as well.
    let b_copy = m.ws.path(&b.name).unwrap().join(META_FILE);
    std::fs::write(&b_copy, "").unwrap();
    assert!(m.ws.load(&a.name).is_err());
    assert!(m.ws.list().is_empty());
    assert_eq!(m.ws.adopt(), [a.name.clone(), b.name.clone()]);
    // a from its copy, as it was.
    let a2 = m.ws.load(&a.name).unwrap();
    assert_eq!((a2.task.as_str(), a2.repos.clone()), ("price", a.repos));
    // b from its clones.
    let b2 = m.ws.load(&b.name).unwrap();
    assert_eq!(b2.branch, b.name);
    assert_eq!(b2.repos[0].base_commit, b.repos[0].base_commit);
    assert_eq!(m.ws.list().len(), 2);
  }

  #[test]
  fn leftovers_without_a_record_are_adopted_after_checks() {
    let m = multi(&[]);
    let meta = m.ws.create("price", None).unwrap();
    let folder = m.ws.path(&meta.name).unwrap();
    // As an older chook left it: the copy, no record, still "running".
    let mut old = meta.clone();
    old.state = State::Running;
    old.repos[0].source = PathBuf::from("/somewhere/else");
    write_meta(&folder.join(META_FILE), &old).unwrap();
    m.ws.registry().remove(&meta.name).unwrap();
    assert!(m.ws.list().is_empty());
    assert_eq!(m.ws.adopt(), std::slice::from_ref(&meta.name));
    let adopted = m.ws.load(&meta.name).unwrap();
    assert!(adopted.adopted);
    assert_eq!(adopted.state, State::Interrupted);
    // Where a repository is comes from the project, not from the file.
    assert_eq!(adopted.repos[0].source, m.root.join("api"));
    assert!(m.ws.adopt().is_empty(), "only once");

    // A copy that would smuggle an option into git is refused.
    let bad = m.ws.create("bad", None).unwrap();
    let bad_folder = m.ws.path(&bad.name).unwrap();
    let mut evil = bad.clone();
    evil.repos[1].base_commit = "--output=/tmp/x".into();
    write_meta(&bad_folder.join(META_FILE), &evil).unwrap();
    m.ws.registry().remove(&bad.name).unwrap();
    // Without a sound copy it is recognised by its clones instead.
    let found = m.ws.adopt();
    assert_eq!(found, std::slice::from_ref(&bad.name));
    let rec = m.ws.load(&bad.name).unwrap();
    assert_eq!(rec.repos[1].base_commit, bad.repos[1].base_commit);
    assert!(rec.task.contains("without a record"), "{}", rec.task);
    assert_eq!(rec.branch, bad.name);

    // A folder with clones of something else is left alone.
    let stray = m.ws.dir.join("stray-thing");
    repo(&stray.join("api"), "x", "x\n");
    assert!(m.ws.adopt().is_empty());
    assert!(m.ws.registry().get("stray-thing").is_none());
  }

  #[test]
  fn states_change_only_along_the_life_of_a_workspace() {
    use State::*;
    for (from, to) in [
      (Created, Queued),
      (Queued, Running),
      (Running, Done),
      (Running, Timeout),
      (Done, Merged),
      (Done, Queued),
      (Interrupted, Queued),
      (Failed, Dropped),
      (Merged, Dropped),
    ] {
      assert!(from.can_become(to), "{from:?} -> {to:?}");
    }
    for (from, to) in [
      (Running, Merged),
      (Running, Dropped),
      (Queued, Dropped),
      (Merged, Queued),
      (Merged, Done),
      (Dropped, Queued),
      (Dropped, Created),
      (Done, Running),
    ] {
      assert!(!from.can_become(to), "{from:?} -> {to:?}");
    }
    assert!(Done.finished() && Interrupted.finished());
    assert!(!Merged.finished() && !Running.finished() && !Dropped.finished());
  }

  #[test]
  fn disk_usage_counts_each_file_once_and_follows_no_links() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("w");
    std::fs::create_dir_all(dir.join("sub")).unwrap();
    std::fs::write(dir.join("a"), vec![0u8; 1000]).unwrap();
    std::fs::write(dir.join("sub/b"), vec![0u8; 250]).unwrap();
    assert_eq!(disk_usage(&dir), 1250);
    let outside = tmp.path().join("big");
    std::fs::write(&outside, vec![0u8; 100_000]).unwrap();
    #[cfg(unix)]
    {
      std::os::unix::fs::symlink(&outside, dir.join("link")).unwrap();
      std::os::unix::fs::symlink(tmp.path(), dir.join("up")).unwrap();
      std::fs::hard_link(dir.join("a"), dir.join("a2")).unwrap();
      assert_eq!(disk_usage(&dir), 1250, "links not followed, a once");
    }
    assert_eq!(disk_usage(&tmp.path().join("missing")), 0);
    // A walk that runs out of time says so instead of a number too small.
    let past = std::time::Instant::now() - std::time::Duration::from_secs(1);
    assert_eq!(disk_usage_until(&dir, Some(past)), None);
    let later = std::time::Instant::now() + std::time::Duration::from_secs(60);
    assert_eq!(disk_usage_until(&dir, Some(later)), Some(disk_usage(&dir)));
    assert_eq!(human_size(812), "812 B");
    assert_eq!(human_size(4_100), "4.1 KB");
    assert_eq!(human_size(12_400_000), "12 MB");
    assert_eq!(human_size(1_250_000_000), "1.2 GB");
  }

  #[test]
  fn numstat_records_parse_with_renames_and_binaries() {
    let text = "3\t1\tsrc/a.rs\0-\t-\timg.png\0\
                0\t0\t\0old.txt\0new.txt\0";
    let stats = parse_numstat(text);
    assert_eq!(stats.len(), 3);
    assert_eq!(stats[0].added, Some(3));
    assert_eq!(stats[1].added, None);
    assert_eq!(stats[2].path, "new.txt");
  }
}
