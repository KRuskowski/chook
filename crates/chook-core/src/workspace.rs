//! Workspaces for helper agents, modelled on takt: the project the user
//! runs chook in is the *root*, and every helper works in its own folder
//! made with `git clone --local`, on its own branch. No git worktrees.
//!
//! ```text
//! <workspaces_dir>/
//!   <name>/                 one per helper, name = <project>-<task slug>
//!     workspace.json        task, model, state, timestamps, base commit
//!     .chook/               the helper's own chook data folder and log
//!     <repo>/               the clone; the helper is locked in here
//! ```
//!
//! Only the supervisor (see [`crate::supervisor`]) calls the functions that
//! run git. Every git call is an argument vector, never a shell line, and
//! every path is derived from a name checked by [`validate_name`] below the
//! workspaces folder, or from the root.
//!
//! Git in a workspace runs with hooks and the file system monitor switched
//! off, so a file planted in a clone cannot make the supervisor run it.
//! (The file tools already refuse to write inside `.git`.)

use std::ffi::OsStr;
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
/// Where the root receives a workspace's branch for the merge.
const INCOMING: &str = "refs/chook/incoming";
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
    }
  }

  /// Queued or running.
  pub fn active(self) -> bool {
    matches!(self, State::Queued | State::Running)
  }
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
}

impl Meta {
  /// Seconds between start and end (or now, while running).
  pub fn elapsed_secs(&self) -> Option<i64> {
    let start = self.started?;
    let end = self.finished.unwrap_or_else(Local::now);
    Some((end - start).num_seconds().max(0))
  }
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

// Paths and metadata.

/// The workspaces folder and the project it serves.
#[derive(Debug, Clone)]
pub struct Workspaces {
  /// Canonical root (the user's project, top of a git repository).
  pub root: PathBuf,
  /// Canonical workspaces folder.
  pub dir: PathBuf,
}

impl Workspaces {
  /// Checks both folders; creates the workspaces folder.
  pub fn open(root: &Path, dir: &Path) -> Result<Workspaces> {
    let root = std::fs::canonicalize(root)
      .with_context(|| format!("cannot find {}", root.display()))?;
    std::fs::create_dir_all(dir)
      .with_context(|| format!("cannot create {}", dir.display()))?;
    let dir = std::fs::canonicalize(dir)
      .with_context(|| format!("cannot find {}", dir.display()))?;
    if dir.starts_with(&root) {
      bail!(
        "the workspaces folder {} is inside the project; set workspaces_dir \
         to a folder outside it",
        dir.display()
      );
    }
    if root.starts_with(&dir) {
      bail!(
        "the project {} is inside the workspaces folder {}",
        root.display(),
        dir.display()
      );
    }
    Ok(Workspaces { root, dir })
  }

  pub fn project(&self) -> String {
    project_name(&self.root)
  }

  /// `<dir>/<name>`, after checking the name.
  pub fn path(&self, name: &str) -> Result<PathBuf> {
    validate_name(name)?;
    Ok(self.dir.join(name))
  }

  fn meta_path(&self, name: &str) -> Result<PathBuf> {
    Ok(self.path(name)?.join(META_FILE))
  }

  /// The clone of a workspace.
  pub fn repo_path(&self, meta: &Meta) -> Result<PathBuf> {
    validate_name(&meta.repo).context("bad repo folder in workspace.json")?;
    Ok(self.path(&meta.name)?.join(&meta.repo))
  }

  /// The helper's data folder in a workspace.
  pub fn data_path(&self, name: &str) -> Result<PathBuf> {
    Ok(self.path(name)?.join(DATA_DIR))
  }

  /// Loads a workspace of this root. A workspace of another project is
  /// treated as missing.
  pub fn load(&self, name: &str) -> Result<Meta> {
    let path = self.meta_path(name)?;
    let meta = read_meta(&path)
      .map_err(|_| anyhow!("there is no workspace named `{name}`"))?;
    if meta.name != name || meta.root != self.root {
      bail!("there is no workspace named `{name}` for this project");
    }
    Ok(meta)
  }

  pub fn save(&self, meta: &Meta) -> Result<()> {
    write_meta(&self.meta_path(&meta.name)?, meta)
  }

  /// All workspaces of this root, oldest first.
  pub fn list(&self) -> Vec<Meta> {
    list_dir(&self.dir)
      .into_iter()
      .filter(|m| m.root == self.root)
      .collect()
  }
}

fn read_meta(path: &Path) -> Result<Meta> {
  let text = std::fs::read_to_string(path)
    .with_context(|| format!("cannot read {}", path.display()))?;
  serde_json::from_str(&text)
    .with_context(|| format!("cannot parse {}", path.display()))
}

/// Written to a temporary file and renamed, so readers never see half a
/// file.
fn write_meta(path: &Path, meta: &Meta) -> Result<()> {
  let tmp = path.with_extension("json.tmp");
  let text = serde_json::to_string_pretty(meta)?;
  std::fs::write(&tmp, text + "\n")
    .with_context(|| format!("cannot write {}", tmp.display()))?;
  std::fs::rename(&tmp, path)
    .with_context(|| format!("cannot write {}", path.display()))
}

/// Every workspace in `dir`, of any project, oldest first. Folders without
/// readable metadata are skipped.
pub fn list_dir(dir: &Path) -> Vec<Meta> {
  let Ok(entries) = std::fs::read_dir(dir) else {
    return Vec::new();
  };
  let mut found: Vec<Meta> = entries
    .flatten()
    .filter(|e| validate_name(&e.file_name().to_string_lossy()).is_ok())
    .filter_map(|e| read_meta(&e.path().join(META_FILE)).ok())
    .filter(|m| validate_name(&m.name).is_ok())
    .collect();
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
  let top = std::fs::canonicalize(&top).unwrap_or_else(|_| top.into());
  let dir = std::fs::canonicalize(dir)?;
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

impl Workspaces {
  /// Creates a workspace for `task`: a fresh name from `hint` or the task
  /// (with `-2`, `-3`, ... when taken), a `git clone --local` of the root
  /// checked out at the root's current commit, a branch named like the
  /// workspace, and the root's git identity.
  pub fn create(&self, task: &str, hint: Option<&str>) -> Result<Meta> {
    let base_commit = git(&self.root, Trust::Root, &["rev-parse", "HEAD"])
      .map_err(|_| {
        anyhow!(
          "the project has no commits yet; helpers start from the last \
           commit, so commit something first"
        )
      })?;
    let base_branch = git(
      &self.root,
      Trust::Root,
      &["symbolic-ref", "--short", "-q", "HEAD"],
    )
    .ok()
    .filter(|b| !b.is_empty());
    let project = self.project();
    let proposed = propose_name(&project, task, hint);
    let (name, folder) = self.reserve(&proposed)?;
    let result = self.fill(&folder, &name, &project, &base_commit);
    match result {
      Ok(()) => {}
      Err(e) => {
        let _ = std::fs::remove_dir_all(&folder);
        return Err(e);
      }
    }
    let meta = Meta {
      name: name.clone(),
      task: task.to_string(),
      model: None,
      state: State::Created,
      root: self.root.clone(),
      repo: project,
      branch: name,
      base_commit,
      base_branch,
      created: Local::now(),
      started: None,
      finished: None,
      summary: None,
      error: None,
      files_changed: None,
      lock: None,
      short_name: None,
    };
    if let Err(e) = self.save(&meta) {
      let _ = std::fs::remove_dir_all(&folder);
      return Err(e);
    }
    Ok(meta)
  }

  /// Creates the folder for the first free name `proposed`, `-2`, `-3`, ...
  /// `create_dir` fails when the folder exists, so two helpers never get
  /// the same one.
  fn reserve(&self, proposed: &str) -> Result<(String, PathBuf)> {
    for n in 1..1000 {
      let name = if n == 1 {
        proposed.to_string()
      } else {
        format!("{proposed}-{n}")
      };
      let path = self.path(&name)?;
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

  fn fill(
    &self,
    folder: &Path,
    name: &str,
    repo: &str,
    base: &str,
  ) -> Result<()> {
    std::fs::create_dir(folder.join(DATA_DIR))?;
    let clone = folder.join(repo);
    let mut cmd = git_command(&self.dir, Trust::Workspace);
    cmd
      .args(["clone", "--local", "--quiet", "--no-checkout"])
      .arg(&self.root)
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
    let name_value = config_value(&self.root, "user.name")
      .unwrap_or_else(|| "chook helper".to_string());
    let email_value = config_value(&self.root, "user.email")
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

  /// Commits whatever the helper changed in its workspace, unsigned (the
  /// branch is internal; the merge into the root follows the user's own
  /// signing settings). Returns false when nothing changed.
  pub fn commit_changes(&self, meta: &Meta, message: &str) -> Result<bool> {
    let repo = self.repo_path(meta)?;
    git(&repo, Trust::Workspace, &["add", "-A"])?;
    let staged =
      git_status(&repo, Trust::Workspace, &["diff", "--cached", "--quiet"])?;
    if staged.status.success() {
      return Ok(false);
    }
    git(
      &repo,
      Trust::Workspace,
      &["commit", "--quiet", "--no-verify", "-m", message],
    )?;
    Ok(true)
  }

  /// Files the workspace changed since it was created.
  pub fn changed_files(&self, meta: &Meta) -> Result<Vec<String>> {
    let repo = self.repo_path(meta)?;
    let range = format!("{}..HEAD", meta.base_commit);
    let out = git(
      &repo,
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

  /// The committed changes of a workspace since it was created.
  pub fn diff(&self, meta: &Meta) -> Result<Diff> {
    let repo = self.repo_path(meta)?;
    let range = format!("{}..HEAD", meta.base_commit);
    let stat = git(&repo, Trust::Workspace, &["diff", "--stat", &range])?;
    let numstat = git(
      &repo,
      Trust::Workspace,
      &["diff", "--numstat", "-z", &range],
    )?;
    let patch = git(
      &repo,
      Trust::Workspace,
      &["diff", "--no-color", "--no-ext-diff", &range],
    )?;
    let (mut added, mut removed) = (0, 0);
    for record in numstat.split('\0') {
      let mut parts = record.split('\t');
      if let (Some(a), Some(r)) = (parts.next(), parts.next()) {
        added += a.parse::<usize>().unwrap_or(0);
        removed += r.parse::<usize>().unwrap_or(0);
      }
    }
    Ok(Diff {
      files: self.changed_files(meta)?,
      stat,
      patch,
      added,
      removed,
    })
  }

  /// Paths with uncommitted changes in the root, untracked files included.
  pub fn root_dirty(&self) -> Result<Vec<String>> {
    let out = git(
      &self.root,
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

  /// Uncommitted files in the root that a merge of `files` would touch.
  pub fn blocking_files(&self, files: &[String]) -> Result<Vec<String>> {
    let dirty = self.root_dirty()?;
    Ok(
      files
        .iter()
        .filter(|f| dirty.iter().any(|d| d == *f))
        .cloned()
        .collect(),
    )
  }

  /// The root's current branch, or `None` when its HEAD is detached.
  pub fn root_branch(&self) -> Option<String> {
    git(
      &self.root,
      Trust::Root,
      &["symbolic-ref", "--short", "-q", "HEAD"],
    )
    .ok()
    .filter(|b| !b.is_empty())
  }

  /// Merges the workspace branch into the root's current branch with
  /// `git merge --no-ff`, using the user's own git configuration (so a
  /// merge commit is signed when they sign their commits). Exactly one
  /// attempt: on failure the merge is aborted and the error explains why.
  /// Refuses when the root has uncommitted changes to files the merge
  /// touches, or is in the middle of another merge.
  pub fn merge(&self, meta: &Meta) -> Result<Merged> {
    let repo = self.repo_path(meta)?;
    let head = git(&repo, Trust::Workspace, &["rev-parse", "HEAD"])?;
    if head == meta.base_commit {
      bail!("`{}` has no changes to merge", meta.name);
    }
    if self.merge_in_progress() {
      bail!(
        "the project is in the middle of a merge; finish or abort it first"
      );
    }
    // Into a temporary ref, removed again below: no branch is created in
    // the user's project.
    let repo_text = repo.to_string_lossy().into_owned();
    let refspec = format!("+refs/heads/{}:{INCOMING}", meta.branch);
    git(
      &self.root,
      Trust::Root,
      &[
        "fetch",
        "--quiet",
        "--no-tags",
        "--no-write-fetch-head",
        repo_text.as_str(),
        refspec.as_str(),
      ],
    )?;
    let result = self.merge_fetched(meta, &head);
    let _ = git(&self.root, Trust::Root, &["update-ref", "-d", INCOMING]);
    result
  }

  fn merge_fetched(&self, meta: &Meta, head: &str) -> Result<Merged> {
    let fetched = git(&self.root, Trust::Root, &["rev-parse", INCOMING])?;
    if fetched != head {
      bail!("fetched {fetched} instead of {head}; nothing was merged");
    }
    let touched = git(
      &self.root,
      Trust::Root,
      &["diff", "--name-only", "-z", &format!("HEAD...{INCOMING}")],
    )?;
    let touched: Vec<String> = touched
      .split('\0')
      .filter(|s| !s.is_empty())
      .map(str::to_string)
      .collect();
    if touched.is_empty() {
      bail!(
        "`{}` changes nothing that is not already in the project",
        meta.name
      );
    }
    let blocking = self.blocking_files(&touched)?;
    if !blocking.is_empty() {
      bail!(
        "not merged: the project has uncommitted changes to {} that the \
         merge would touch; commit or stash them first",
        list_files(&blocking)
      );
    }
    let branch = self.root_branch();
    let message = format!(
      "Merge chook helper {}\n\n{} ({})",
      meta.name,
      task_summary(&meta.task),
      meta.model.as_deref().unwrap_or("unknown model")
    );
    let out = git_status(
      &self.root,
      Trust::Root,
      &[
        "merge",
        "--no-ff",
        "--no-edit",
        "-m",
        message.as_str(),
        INCOMING,
      ],
    )?;
    if !out.status.success() {
      let why = failure_text("merge", &out);
      let aborted = if self.merge_in_progress() {
        match git(&self.root, Trust::Root, &["merge", "--abort"]) {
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
    let commit = git(&self.root, Trust::Root, &["rev-parse", "HEAD"])?;
    Ok(Merged {
      commit,
      branch,
      files: touched.len(),
    })
  }

  fn merge_in_progress(&self) -> bool {
    git(
      &self.root,
      Trust::Root,
      &["rev-parse", "-q", "--verify", "MERGE_HEAD"],
    )
    .is_ok()
  }

  /// Deletes a workspace folder (clone, metadata, the helper's data).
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

/// Changes of a workspace.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Diff {
  pub files: Vec<String>,
  pub stat: String,
  pub patch: String,
  pub added: usize,
  pub removed: usize,
}

/// A successful merge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Merged {
  pub commit: String,
  pub branch: Option<String>,
  pub files: usize,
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
      "git {args:?}: {}",
      String::from_utf8_lossy(&out.stderr)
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
    // sign.
    tgit(&root, &["config", "commit.gpgsign", "false"]);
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
      std::fs::canonicalize(origin).unwrap(),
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
    assert!(!f.ws.merge_in_progress());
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

  #[test]
  fn file_lists_read_naturally() {
    let files = |n: usize| (0..n).map(|i| format!("f{i}")).collect::<Vec<_>>();
    assert_eq!(list_files(&files(1)), "`f0`");
    assert_eq!(list_files(&files(2)), "`f0` and `f1`");
    assert_eq!(list_files(&files(3)), "`f0`, `f1` and `f2`");
    assert_eq!(list_files(&files(5)), "`f0`, `f1`, `f2` and 2 more");
  }
}
