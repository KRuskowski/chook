//! Path confinement for the model's file tools, and the plan/apply cycle
//! that lets the user approve every change before it reaches the disk.
//!
//! How to use it from the chat loop is described at the top of
//! [`crate::tools`].
//!
//! # What the checks guarantee, and what they do not
//!
//! Every path the model sends is resolved like this:
//!
//! 1. Relative paths are joined to the root; absolute paths are taken as
//!    they are (and are only accepted when they end up inside the root).
//! 2. `.` and `..` are resolved lexically.
//! 3. The longest existing prefix is canonicalized, which resolves every
//!    symbolic link in it. The result must lie inside the canonical root.
//!    Path components that do not exist yet are appended to it; they cannot
//!    be links because they do not exist.
//! 4. File operations then use the canonical path, never the one the model
//!    sent, so a link inside the root is followed only when its target is
//!    inside the root too.
//!
//! These are userspace checks, so they share the classic time-of-check to
//! time-of-use gap: something else running as the same user could replace
//! a checked directory with a link to the outside between the check and
//! the `open`. Opening with `O_NOFOLLOW` (Unix) closes that gap for the
//! last path component only. The model itself cannot exploit the gap,
//! since it has no tool that creates links, but a concurrently running
//! process could. On Linux, [`crate::lockdown`] closes it for real: the
//! kernel refuses any access outside the allowed folders, whatever the
//! path looks like.
//!
//! Other limits: hard links cannot be told apart from ordinary files (a
//! hard link inside the root to a file outside it can be read; a write
//! replaces the link instead of changing the outside file); atomic writes
//! keep the permission bits but not the owner, ACLs or extended attributes.

#![allow(dead_code)]

use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;

use std::sync::Arc;

use crate::audit::{AuditLog, Decision, Entry, Outcome};
use crate::tools::{self, Change, Plan, PlanKind, ToolCall, ToolError};

/// What the model may do with the files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
  /// `list_files`, `read_file` and `search` only.
  ReadOnly,
  /// Also the tools that change files (`write_file`, `edit_file`,
  /// `multi_edit`, `create_dir`, `delete_file`, `move_file`), as far as
  /// the permissions allow.
  ReadWrite,
}

/// What a path is about to be used for; decides which checks apply.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Intent {
  /// Listing or searching: files or folders, secrets allowed by name.
  List,
  /// Reading a file's content.
  Read,
  /// Creating or replacing a file.
  Write,
  /// Creating, deleting or moving a file or folder: the checks of
  /// `Write`, but the path may be a folder.
  Entry,
}

impl Intent {
  /// True for the intents that change something.
  fn writes(self) -> bool {
    matches!(self, Intent::Write | Intent::Entry)
  }
}

/// A model path after confinement checks.
#[derive(Debug)]
pub(crate) struct Resolved {
  /// Canonical absolute path (inside the root or an extra folder).
  pub abs: PathBuf,
  /// Path relative to the root with `/` separators (`.` for the root), or
  /// the absolute path for one in an extra folder: what the model sees.
  pub rel: String,
  /// Metadata of the target (links followed), when it exists.
  pub meta: Option<fs::Metadata>,
  /// `.` of a session with several folders: no folder of its own, but
  /// the list of the folders.
  pub top: bool,
}

/// Where a path the model sent leads, before any check of what is there
/// (see [`Sandbox::locate`]): what permission rules are matched against.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Located {
  /// Canonical absolute path.
  pub abs: PathBuf,
  /// Relative to the root with `/` separators, when inside it.
  pub rel: Option<String>,
  /// What the model sees: `rel`, or the absolute path.
  pub shown: String,
}

/// Whether a file found while listing or searching may be shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Visibility {
  Shown,
  /// Listed, but its content needs the user's approval: not searched.
  NeedsApproval,
  /// Neither listed nor searched.
  Hidden,
}

/// Decides [`Visibility`] from the canonical path and the path the model
/// sees (see [`Sandbox::with_visibility`]).
pub type VisibilityFn = Arc<dyn Fn(&Path, &str) -> Visibility + Send + Sync>;

/// The part of the file system a path lies in.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Area {
  Root,
  /// A folder of a session with several, by its index.
  Member(usize),
  /// `.` of a session with several folders: above all of them.
  Top,
  /// An extra folder of `[sandbox]`.
  Extra {
    base: PathBuf,
    writable: bool,
  },
}

/// File names that are skipped by walks and never shown to the model when
/// listing a folder recursively.
pub(crate) const SKIP_DIRS: [&str; 3] = [".git", "target", "node_modules"];

/// A folder of a session with several (a multi-root project).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Member {
  /// The first part of its paths, as the model sees them.
  pub name: String,
  /// Canonical.
  pub path: PathBuf,
  pub writable: bool,
}

/// The folder the model is locked into, with its access level and audit
/// log. Cheap to share by reference; all methods take `&self`.
///
/// A session may have several folders ([`Sandbox::with_folders`]). Then
/// every path the model sends starts with a folder's name (`api/src`),
/// `.` stands for the list of folders, and `..` cannot lead above them;
/// the root is the first (primary) folder. With one folder, paths are
/// relative to it as they always were.
pub struct Sandbox {
  root: PathBuf,
  /// The root as given (made absolute but not canonical), used only to word
  /// error messages about symbolic links.
  lexical_root: PathBuf,
  access: Access,
  allow_secrets: bool,
  /// Extra folders (canonical) and whether they may be written.
  extra: Vec<(PathBuf, bool)>,
  /// The folders of a session with several; empty otherwise.
  members: Vec<Member>,
  /// A session with one folder that may only be read.
  root_read_only: bool,
  /// chook's own folders (canonical), never touched by the tools.
  protected: Vec<PathBuf>,
  visibility: Option<VisibilityFn>,
  audit: Option<AuditLog>,
  audit_error: Mutex<Option<String>>,
  /// The permission decision of the call being run, for its audit lines.
  decision: Mutex<Option<Decision>>,
  /// The outcome of the last call recorded, audit log or not.
  last_outcome: Mutex<Option<Outcome>>,
  /// Files the last call gave the model (`read_file` of an image).
  attachments: Mutex<Vec<crate::attach::Attachment>>,
  /// Keeps what the files were before each change (checkpoints).
  recorder: Mutex<Option<Arc<crate::checkpoints::Recorder>>>,
  /// What the recorder could not keep, for the user.
  checkpoint_notice: Mutex<Option<String>>,
}

impl std::fmt::Debug for Sandbox {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("Sandbox")
      .field("root", &self.root)
      .field("access", &self.access)
      .field("extra", &self.extra)
      .field("members", &self.members)
      .finish_non_exhaustive()
  }
}

/// What some audit lines keep besides the paths: a command, a web
/// fetch or search.
#[derive(Default)]
struct Extra {
  command: Option<crate::audit::CommandRecord>,
  web: Option<crate::audit::WebRecord>,
}

impl Sandbox {
  /// Locks the tools into `root`, which must be an existing folder.
  pub fn new(root: impl AsRef<Path>, access: Access) -> io::Result<Sandbox> {
    let given = root.as_ref();
    let root = crate::paths::canonical(given)?;
    if !root.is_dir() {
      return Err(io::Error::other(format!(
        "{} is not a folder",
        given.display()
      )));
    }
    let lexical_root = std::path::absolute(given)?;
    Ok(Sandbox {
      root,
      lexical_root,
      access,
      allow_secrets: false,
      extra: Vec::new(),
      members: Vec::new(),
      root_read_only: false,
      protected: Vec::new(),
      visibility: None,
      audit: None,
      audit_error: Mutex::new(None),
      decision: Mutex::new(None),
      last_outcome: Mutex::new(None),
      attachments: Mutex::new(Vec::new()),
      recorder: Mutex::new(None),
      checkpoint_notice: Mutex::new(None),
    })
  }

  /// A copy of where paths lead and what may be reached (the folders,
  /// the access, the secrets, chook's own folders, what listings show),
  /// without the audit log and the checkpoints: for reading files
  /// outside the session's task while a turn uses the sandbox (see
  /// [`crate::user_files::Viewer`]). Nothing it does is recorded.
  pub(crate) fn paths_view(&self) -> Sandbox {
    Sandbox {
      root: self.root.clone(),
      lexical_root: self.lexical_root.clone(),
      access: self.access,
      allow_secrets: self.allow_secrets,
      extra: self.extra.clone(),
      members: self.members.clone(),
      root_read_only: self.root_read_only,
      protected: self.protected.clone(),
      visibility: self.visibility.clone(),
      audit: None,
      audit_error: Mutex::new(None),
      decision: Mutex::new(None),
      last_outcome: Mutex::new(None),
      attachments: Mutex::new(Vec::new()),
      recorder: Mutex::new(None),
      checkpoint_notice: Mutex::new(None),
    }
  }

  /// Keeps what the files were before each change from now on (see
  /// [`crate::checkpoints`]); `None` stops it.
  pub fn set_recorder(&self, r: Option<Arc<crate::checkpoints::Recorder>>) {
    if let Ok(mut slot) = self.recorder.lock() {
      *slot = r;
    }
  }

  /// The checkpoint recorder, if one is set.
  pub fn recorder(&self) -> Option<Arc<crate::checkpoints::Recorder>> {
    self.recorder.lock().ok().and_then(|r| r.clone())
  }

  /// Takes what the recorder could not keep since the last take, for a
  /// notice.
  pub fn take_checkpoint_notice(&self) -> Option<String> {
    self.checkpoint_notice.lock().ok()?.take()
  }

  /// Hands the paths a change is about to touch to the recorder, with
  /// every missing folder above them.
  fn checkpoint_before(&self, paths: &[PathBuf]) -> Vec<PathBuf> {
    let mut all: Vec<PathBuf> = Vec::new();
    for p in paths {
      let mut missing = Vec::new();
      let mut up = p.parent();
      while let Some(dir) = up {
        if fs::symlink_metadata(dir).is_ok() {
          break;
        }
        missing.push(dir.to_path_buf());
        up = dir.parent();
      }
      for dir in missing.into_iter().rev().chain([p.clone()]) {
        if !all.contains(&dir) {
          all.push(dir);
        }
      }
    }
    let Some(rec) = self.recorder() else {
      return all;
    };
    let shown: Vec<(PathBuf, String)> = all
      .iter()
      .map(|p| (p.clone(), self.display_of(p)))
      .collect();
    if let Err(e) = rec.before(&shown)
      && let Ok(mut slot) = self.checkpoint_notice.lock()
    {
      *slot = Some(e.notice);
    }
    all
  }

  /// Tells the recorder what the paths are now.
  fn checkpoint_after(&self, paths: &[PathBuf], notes: &[(PathBuf, String)]) {
    if let Some(rec) = self.recorder() {
      rec.after(paths, notes);
    }
  }

  /// What the model sees for a canonical path, and whether it lies in
  /// the project (for permission rules).
  pub fn located(&self, abs: &Path) -> Located {
    let inside = self.member_of(abs).is_some()
      || (!self.multi() && abs.starts_with(&self.root));
    let shown = self.display_of(abs);
    Located {
      abs: abs.to_path_buf(),
      rel: inside.then(|| shown.clone()),
      shown,
    }
  }

  /// True for chook's own folders and files.
  pub(crate) fn is_protected(&self, abs: &Path) -> bool {
    self.protected.iter().any(|p| abs.starts_with(p))
  }

  /// Lets the tools read the folders in `read` and read and write those
  /// in `write` (canonical paths), shown to the model by their absolute
  /// path.
  pub fn with_extra(mut self, read: &[PathBuf], write: &[PathBuf]) -> Self {
    for (paths, writable) in [(write, true), (read, false)] {
      for p in paths {
        if !self.extra.iter().any(|(e, _)| e == p) {
          self.extra.push((p.clone(), writable));
        }
      }
    }
    self
  }

  /// The folders of the session, the first being the root given to
  /// [`Sandbox::new`]. With more than one, the model's paths start with
  /// the folder's name; read-only folders refuse changes. One folder
  /// keeps the paths as they are (only its access counts).
  pub fn with_folders(
    mut self,
    folders: &[crate::projects::Folder],
  ) -> io::Result<Self> {
    if folders.len() < 2 {
      self.root_read_only = folders.first().is_some_and(|f| !f.writable());
      self.members.clear();
      return Ok(self);
    }
    let mut members = Vec::new();
    for f in folders {
      let path = crate::paths::canonical(&f.path)?;
      members.push(Member {
        name: f.name.clone(),
        path,
        writable: f.writable(),
      });
    }
    self.root = members[0].path.clone();
    self.lexical_root = self.root.clone();
    self.members = members;
    Ok(self)
  }

  /// True when the session has several folders.
  pub fn multi(&self) -> bool {
    !self.members.is_empty()
  }

  /// The folders of a session with several; empty otherwise.
  pub fn members(&self) -> &[Member] {
    &self.members
  }

  /// True when the root of a one-folder session may only be read.
  pub fn root_read_only(&self) -> bool {
    self.root_read_only
  }

  /// The folders of the project (the root, or every member), canonical:
  /// what is not in one of them lies in an extra folder or outside.
  pub fn project_paths(&self) -> Vec<PathBuf> {
    if self.multi() {
      self.members.iter().map(|m| m.path.clone()).collect()
    } else {
      vec![self.root.clone()]
    }
  }

  /// The member `abs` (canonical) lies in.
  fn member_of(&self, abs: &Path) -> Option<usize> {
    self.members.iter().position(|m| abs.starts_with(&m.path))
  }

  /// Keeps the tools out of `paths` (chook's config file, key folder and
  /// data folder), also when they lie inside the root. Paths that do not
  /// exist yet are protected by the canonical form of their folder.
  pub fn protect(mut self, paths: &[PathBuf]) -> Self {
    for p in paths {
      let p = crate::paths::canonical(p).unwrap_or_else(|_| {
        match (p.parent().map(crate::paths::canonical), p.file_name()) {
          (Some(Ok(dir)), Some(name)) => dir.join(name),
          _ => crate::paths::long(p),
        }
      });
      if !self.protected.contains(&p) {
        self.protected.push(p);
      }
    }
    self
  }

  /// Asks `f` which files a listing or search may show (permission rules
  /// for reading).
  pub fn with_visibility(mut self, f: VisibilityFn) -> Self {
    self.visibility = Some(f);
    self
  }

  /// Sets the permission decision that the audit lines of the next calls
  /// record (`None` to clear it).
  pub fn set_decision(&self, decision: Option<Decision>) {
    if let Ok(mut slot) = self.decision.lock() {
      *slot = decision;
    }
  }

  /// Whether a file found while walking may be shown.
  pub(crate) fn visible(&self, abs: &Path, shown: &str) -> Visibility {
    if self.protected.iter().any(|p| abs.starts_with(p)) {
      return Visibility::Hidden;
    }
    match &self.visibility {
      Some(f) => f(abs, shown),
      None => Visibility::Shown,
    }
  }

  /// What the model sees for a canonical path: relative to the root, or
  /// absolute in an extra folder.
  pub(crate) fn display_of(&self, abs: &Path) -> String {
    if let Some(i) = self.member_of(abs) {
      let m = &self.members[i];
      return match rel_of(&m.path, abs).as_str() {
        "." => m.name.clone(),
        rel => format!("{}/{rel}", m.name),
      };
    }
    if !self.multi() && abs.starts_with(&self.root) {
      rel_of(&self.root, abs)
    } else {
      slashed(abs)
    }
  }

  /// The folder whose ignore files apply to `abs`: the root or the extra
  /// folder it lies in.
  pub(crate) fn base_of(&self, abs: &Path) -> PathBuf {
    if let Some(i) = self.member_of(abs) {
      return self.members[i].path.clone();
    }
    if abs.starts_with(&self.root) {
      return self.root.clone();
    }
    self
      .extra
      .iter()
      .map(|(e, _)| e)
      .find(|e| abs.starts_with(e))
      .cloned()
      .unwrap_or_else(|| abs.to_path_buf())
  }

  /// True when the session has extra folders.
  pub fn has_extra(&self) -> bool {
    !self.extra.is_empty()
  }

  /// The extra folders and whether they may be written.
  pub fn extra(&self) -> &[(PathBuf, bool)] {
    &self.extra
  }

  /// Records every tool call in `log`.
  pub fn with_audit_log(mut self, log: AuditLog) -> Self {
    self.audit = Some(log);
    self
  }

  /// Lets the model read files that look like secrets (`.env`, keys, ...).
  /// Off by default.
  pub fn allow_secrets(mut self, allow: bool) -> Self {
    self.allow_secrets = allow;
    self
  }

  /// The canonical root folder.
  pub fn root(&self) -> &Path {
    &self.root
  }

  pub fn access(&self) -> Access {
    self.access
  }

  pub(crate) fn secrets_allowed(&self) -> bool {
    self.allow_secrets
  }

  /// Tool definitions for the request body; see [`tools::definitions`].
  pub fn definitions(&self) -> serde_json::Value {
    tools::definitions(self.access)
  }

  /// Validates a tool call. Read-only tools run right away and come back as
  /// a finished plan; changes come back with a diff for approval and have
  /// not touched the disk yet. An `Err` is a readable message for the model
  /// (send `err.to_string()` as the tool result).
  pub fn plan(&self, call: &ToolCall) -> Result<Plan, ToolError> {
    let result = tools::plan(self, call);
    match &result {
      Ok(plan) => {
        if let PlanKind::Output(text) = &plan.kind {
          let bytes = text.len() as u64;
          self.log(
            &call.name,
            plan.paths.clone(),
            Outcome::Approved,
            bytes,
            None,
          );
        }
      }
      Err(err) => {
        let message = err.to_string();
        let paths = requested_paths(call);
        self.log(&call.name, paths, Outcome::Error, 0, Some(&message));
      }
    }
    result
  }

  /// Carries out an approved plan and returns the tool result for the
  /// model. For read-only tools this is simply their output.
  pub fn apply(&self, plan: Plan) -> String {
    let done = match plan.kind {
      PlanKind::Output(text) => return text,
      PlanKind::Change(change) => self.commit(&change),
      PlanKind::Delete(d) => self.commit_delete(&d),
      PlanKind::Move(m) => self.commit_move(&m),
      PlanKind::CreateDir(d) => self.commit_dir(&d),
    };
    match done {
      Ok((message, written)) => {
        self.log(&plan.tool, plan.paths, Outcome::Approved, written, None);
        message
      }
      Err(err) => {
        let message = err.to_string();
        self.log(&plan.tool, plan.paths, Outcome::Error, 0, Some(&message));
        message
      }
    }
  }

  /// Records that the user declined a plan and returns the tool result that
  /// tells the model so.
  pub fn deny(&self, plan: Plan, reason: Option<&str>) -> String {
    let reason = reason.map(str::trim).filter(|r| !r.is_empty());
    self.log(&plan.tool, plan.paths.clone(), Outcome::Denied, 0, reason);
    let what = match plan.paths.first() {
      Some(path) => format!(
        "The user declined the {} call on `{path}`; nothing was changed.",
        plan.tool
      ),
      None => format!("The user declined the {} call.", plan.tool),
    };
    match reason {
      Some(reason) => format!("{what} Their reason: {reason}"),
      None => what,
    }
  }

  /// Takes the last audit-log write error, if any, so the caller can show
  /// it. Tool calls never fail because the audit log cannot be written.
  pub fn take_audit_error(&self) -> Option<String> {
    self.audit_error.lock().ok()?.take()
  }

  /// Writes an audit line for a call that did not get to [`Sandbox::plan`]
  /// (refused by a permission rule, a helper tool).
  /// The outcome of the last call recorded since the previous take.
  pub fn take_last_outcome(&self) -> Option<Outcome> {
    self.last_outcome.lock().ok().and_then(|mut l| l.take())
  }

  /// Keeps a file for the result of the call being run.
  pub(crate) fn stash_attachment(&self, a: crate::attach::Attachment) {
    if let Ok(mut list) = self.attachments.lock() {
      list.push(a);
    }
  }

  /// The files the calls since the previous take gave the model: they go
  /// with the call's result (an image from `read_file`).
  pub fn take_attachments(&self) -> Vec<crate::attach::Attachment> {
    self
      .attachments
      .lock()
      .map(|mut l| std::mem::take(&mut *l))
      .unwrap_or_default()
  }

  pub fn record(
    &self,
    tool: &str,
    paths: Vec<String>,
    outcome: Outcome,
    detail: Option<&str>,
  ) {
    self.log(tool, paths, outcome, 0, detail);
  }

  /// Records a `run_command` call (or `stop_command`) with its command.
  pub fn record_command(
    &self,
    tool: &str,
    outcome: Outcome,
    bytes: u64,
    detail: Option<&str>,
    command: crate::audit::CommandRecord,
  ) {
    let extra = Extra {
      command: Some(command),
      web: None,
    };
    self.log_with(tool, Vec::new(), outcome, bytes, detail, extra);
  }

  /// Records a `web_fetch` or `web_search` call with what went where.
  pub fn record_web(
    &self,
    tool: &str,
    outcome: Outcome,
    bytes: u64,
    detail: Option<&str>,
    web: crate::audit::WebRecord,
  ) {
    let paths = web.url.iter().cloned().collect();
    let extra = Extra {
      command: None,
      web: Some(web),
    };
    self.log_with(tool, paths, outcome, bytes, detail, extra);
  }

  fn log(
    &self,
    tool: &str,
    paths: Vec<String>,
    outcome: Outcome,
    bytes: u64,
    detail: Option<&str>,
  ) {
    self.log_with(tool, paths, outcome, bytes, detail, Extra::default());
  }

  fn log_with(
    &self,
    tool: &str,
    paths: Vec<String>,
    outcome: Outcome,
    bytes: u64,
    detail: Option<&str>,
    extra: Extra,
  ) {
    if let Ok(mut last) = self.last_outcome.lock() {
      *last = Some(outcome);
    }
    let Some(audit) = &self.audit else { return };
    let tool: String = tool.chars().take(64).collect();
    let mut entry = Entry::new(&tool, paths, outcome);
    entry.bytes = bytes;
    entry.detail = detail;
    entry.decision = self.decision.lock().ok().and_then(|d| d.clone());
    entry.command = extra.command;
    entry.web = extra.web;
    if let Err(e) = audit.record(&entry)
      && let Ok(mut slot) = self.audit_error.lock()
    {
      *slot = Some(format!(
        "cannot write audit log {}: {e}",
        audit.path().display()
      ));
    }
  }

  /// Where `input` leads, after the confinement checks but before any
  /// check of what is there (existence, secrets): permission rules are
  /// matched against this. `write` refuses read-only extra folders.
  pub fn locate(&self, input: &str, write: bool) -> Result<Located, ToolError> {
    let intent = if write { Intent::Entry } else { Intent::List };
    let c = self.confine(input, intent)?;
    let inside = matches!(c.area, Area::Root | Area::Member(_) | Area::Top);
    Ok(Located {
      rel: inside.then(|| c.rel.clone()),
      shown: c.rel,
      abs: c.abs,
    })
  }

  /// Resolves `input` to a canonical path inside the root or an extra
  /// folder (see the module docs).
  fn confine(
    &self,
    input: &str,
    intent: Intent,
  ) -> Result<Confined, ToolError> {
    let trimmed = input.trim();
    let input = match trimmed {
      "" if intent.writes() => {
        return Err(ToolError::new("The path is empty."));
      }
      "" => ".",
      other => other,
    };
    if input.contains('\0') {
      return Err(ToolError::new("The path contains a NUL character."));
    }
    let path = Path::new(input);
    if !path.is_absolute()
      && path.components().any(|c| matches!(c, Component::Prefix(_)))
    {
      return Err(ToolError::new(format!(
        "`{input}` is relative to a drive, not to the project folder. \
         Use a path relative to the project folder."
      )));
    }
    let joined = if path.is_absolute() {
      path.to_path_buf()
    } else if self.multi() {
      match self.virtual_path(input, path, intent)? {
        Some(joined) => joined,
        None => {
          return Ok(Confined {
            abs: PathBuf::new(),
            rel: ".".to_string(),
            lexical_rel: None,
            lexical: PathBuf::new(),
            area: Area::Top,
          });
        }
      }
    } else {
      self.root.join(path)
    };
    let normal = normalize(&joined);
    let lexical_extra = self.extra.iter().any(|(e, _)| normal.starts_with(e));
    let lexically_inside = normal.starts_with(&self.root)
      || normal.starts_with(&self.lexical_root)
      || self.members.iter().any(|m| normal.starts_with(&m.path))
      || lexical_extra;

    let (existing, missing) = split_existing(&normal).map_err(|e| {
      if e.kind() == io::ErrorKind::NotADirectory {
        ToolError::new(format!("`{input}`: a part of the path is a file."))
      } else {
        ToolError::new(format!("Cannot access `{input}`: {e}"))
      }
    })?;
    let canonical = crate::paths::canonical(&existing).map_err(|e| {
      if e.kind() == io::ErrorKind::NotFound {
        ToolError::new(format!(
          "`{input}` contains a symbolic link whose target does not exist."
        ))
      } else {
        ToolError::new(format!("Cannot access `{input}`: {e}"))
      }
    })?;
    let area = if let Some(i) = self.member_of(&canonical) {
      Area::Member(i)
    } else if !self.multi() && canonical.starts_with(&self.root) {
      Area::Root
    } else if let Some((base, writable)) =
      self.extra.iter().find(|(e, _)| canonical.starts_with(e))
    {
      Area::Extra {
        base: base.clone(),
        writable: *writable,
      }
    } else {
      let extra = match (self.multi(), self.extra.is_empty()) {
        (false, true) => "",
        (false, false) => " or one of the extra folders",
        (true, true) => " and its other folders",
        (true, false) => ", its other folders and the extra folders",
      };
      return Err(ToolError::new(if lexically_inside {
        format!(
          "Access denied: `{input}` leads through a symbolic link to a \
           location outside the project folder{extra}."
        )
      } else {
        format!(
          "Access denied: `{input}` is outside the project folder{extra}. \
           Use paths relative to the project folder."
        )
      }));
    };
    let mut abs = canonical;
    for name in missing.iter().rev() {
      abs.push(name);
    }
    if let Area::Extra {
      writable: false, ..
    } = &area
      && intent.writes()
    {
      return Err(ToolError::new(format!(
        "Access denied: `{input}` is in a folder chook may only read \
         ([sandbox] extra_read)."
      )));
    }
    if intent.writes() {
      let read_only = match &area {
        Area::Member(i) if !self.members[*i].writable => {
          Some(format!("the folder `{}`", self.members[*i].name))
        }
        Area::Root if self.root_read_only => {
          Some("the project folder".to_string())
        }
        _ => None,
      };
      if let Some(what) = read_only {
        return Err(ToolError::new(format!(
          "Access denied: `{input}` is in {what}, which this session may \
           only read; nothing there can be changed."
        )));
      }
    }
    if self.protected.iter().any(|p| abs.starts_with(p)) {
      return Err(ToolError::new(format!(
        "Access denied: `{input}` is inside chook's own settings or data \
         folder, which the tools never touch."
      )));
    }
    let rel = self.display_of(&abs);
    // The lexical form as well, so that a link named `.env` or a path
    // through `.git` is caught even when its target looks harmless.
    let lexical_rel = match &area {
      Area::Root => normal
        .strip_prefix(&self.root)
        .or_else(|_| normal.strip_prefix(&self.lexical_root))
        .ok()
        .map(|r| rel_of(Path::new(""), r)),
      Area::Member(i) => {
        let m = &self.members[*i];
        normal
          .strip_prefix(&m.path)
          .ok()
          .map(|r| format!("{}/{}", m.name, rel_of(Path::new(""), r)))
      }
      Area::Extra { .. } => Some(slashed(&normal)),
      Area::Top => None,
    };
    Ok(Confined {
      abs,
      rel,
      lexical_rel,
      lexical: normal,
      area,
    })
  }

  /// Where a relative path of a session with several folders leads: the
  /// folder named by its first part, joined with the rest; `None` for
  /// the folders' list itself (`.`). `..` stays inside the folders' list,
  /// so `api/../web` is `web` and `api/../..` is refused.
  fn virtual_path(
    &self,
    input: &str,
    path: &Path,
    intent: Intent,
  ) -> Result<Option<PathBuf>, ToolError> {
    let mut parts: Vec<&std::ffi::OsStr> = Vec::new();
    for c in path.components() {
      match c {
        Component::CurDir => {}
        Component::ParentDir => {
          if parts.pop().is_none() {
            return Err(ToolError::new(format!(
              "Access denied: `{input}` leads above the project's folders. \
               Paths start with a folder's name ({}).",
              self.member_names()
            )));
          }
        }
        Component::Normal(name) => parts.push(name),
        _ => {
          return Err(ToolError::new(format!(
            "`{input}` is not a path inside the project's folders."
          )));
        }
      }
    }
    let Some((first, rest)) = parts.split_first() else {
      if intent.writes() {
        return Err(ToolError::new(
          "That is the list of the project's folders, not a file.",
        ));
      }
      return Ok(None);
    };
    let name = first.to_string_lossy();
    let Some(m) = self.members.iter().find(|m| m.name == name) else {
      return Err(ToolError::new(format!(
        "`{input}` does not start with one of the project's folders ({}). \
         Paths start with a folder's name, e.g. `{}/...`; list_files with \
         path `.` shows the folders.",
        self.member_names(),
        self.members[0].name
      )));
    };
    let mut joined = m.path.clone();
    for part in rest {
      joined.push(part);
    }
    Ok(Some(joined))
  }

  fn member_names(&self) -> String {
    self
      .members
      .iter()
      .map(|m| m.name.as_str())
      .collect::<Vec<_>>()
      .join(", ")
  }

  /// Resolves a model path and applies the policy for `intent`.
  pub(crate) fn resolve(
    &self,
    input: &str,
    intent: Intent,
  ) -> Result<Resolved, ToolError> {
    let Confined {
      abs,
      rel,
      lexical_rel,
      lexical,
      area,
    } = self.confine(input, intent)?;
    if area == Area::Top {
      if intent == Intent::Read {
        return Err(ToolError::new(format!(
          "`{}` is not a file: it stands for the project's folders ({}). \
           Use list_files to see what is in them.",
          input.trim(),
          self.member_names()
        )));
      }
      return Ok(Resolved {
        abs,
        rel,
        meta: None,
        top: true,
      });
    }
    let input = match input.trim() {
      "" => ".",
      other => other,
    };
    let meta = fs::metadata(&abs).ok();
    if intent != Intent::List && !self.allow_secrets {
      for candidate in std::iter::once(&rel).chain(lexical_rel.as_ref()) {
        if is_secret(candidate) {
          return Err(ToolError::new(format!(
            "Access denied: `{input}` looks like a file that holds secrets \
             (keys, passwords or tokens), so chook neither reads nor changes \
             it. If it is needed, ask the user to share the relevant part."
          )));
        }
      }
    }
    match intent {
      Intent::List => {
        if meta.is_none() {
          return Err(ToolError::new(format!(
            "`{input}` does not exist (relative to the project folder)."
          )));
        }
      }
      Intent::Read => match &meta {
        None => {
          return Err(ToolError::new(format!(
            "`{input}` does not exist (relative to the project folder)."
          )));
        }
        Some(m) if m.is_dir() => {
          return Err(ToolError::new(format!(
            "`{input}` is a folder. Use list_files to see what is in it."
          )));
        }
        Some(m) if !m.is_file() => {
          return Err(ToolError::new(format!(
            "`{input}` is not a regular file."
          )));
        }
        Some(_) => {}
      },
      Intent::Write | Intent::Entry => {
        for candidate in std::iter::once(&rel).chain(lexical_rel.as_ref()) {
          if candidate.split('/').any(|c| c.eq_ignore_ascii_case(".git")) {
            return Err(ToolError::new(format!(
              "Access denied: `{input}` is inside .git; chook does not \
               change git's internal files."
            )));
          }
        }
        if abs == self.root
          || matches!(&area, Area::Extra { base, .. } if *base == abs)
          || matches!(&area, Area::Member(i) if self.members[*i].path == abs)
        {
          return Err(ToolError::new("That is a folder, not a file."));
        }
        // Deleting or moving a link would act on its target.
        let link = fs::symlink_metadata(&lexical).is_ok_and(|m| m.is_symlink());
        if let Some(m) = &meta
          && (intent == Intent::Write && !m.is_file()
            || intent == Intent::Entry
              && (link || !(m.is_file() || m.is_dir())))
        {
          return Err(ToolError::new(format!(
            "`{input}` exists and is not a regular file{}.",
            if intent == Intent::Entry {
              " or folder"
            } else {
              ""
            }
          )));
        }
      }
    }
    Ok(Resolved {
      abs,
      rel,
      meta,
      top: false,
    })
  }

  /// Writes a planned change after checking that the world still matches
  /// the plan.
  fn commit(&self, change: &Change) -> Result<(String, u64), ToolError> {
    let now = self.resolve(&change.rel, Intent::Write)?;
    if now.abs != change.abs {
      return Err(ToolError::new(format!(
        "`{}` now resolves to a different file than when the change was \
         proposed; nothing was written.",
        change.rel
      )));
    }
    let current = match &now.meta {
      Some(_) => Some(tools::read_for_change(&now)?),
      None => None,
    };
    let new = match (&change.old, &current) {
      (None, None) => change.new.clone(),
      (Some(old), Some(cur)) if old == cur => change.new.clone(),
      (Some(_), Some(cur)) => match &change.edits {
        // Another change to the same file was applied in between; the
        // replacements still apply when their texts still match.
        Some(edits) => tools::apply_edits(cur, edits, &change.rel)?,
        None => {
          return Err(ToolError::new(format!(
            "`{}` changed after this change was proposed; nothing was \
             written. Read it again and redo the change.",
            change.rel
          )));
        }
      },
      (None, Some(_)) => {
        return Err(ToolError::new(format!(
          "`{}` was created by something else after this change was \
           proposed; nothing was written.",
          change.rel
        )));
      }
      (Some(_), None) => {
        return Err(ToolError::new(format!(
          "`{}` was deleted after this change was proposed; nothing was \
           written.",
          change.rel
        )));
      }
    };
    let permissions = now.meta.as_ref().map(|m| m.permissions());
    let touched = self.checkpoint_before(std::slice::from_ref(&now.abs));
    let written = write_atomic(&now.abs, &new, permissions).map_err(|e| {
      ToolError::new(format!("Cannot write `{}`: {e}", change.rel))
    });
    self.checkpoint_after(&touched, &[]);
    written?;
    let lines = new.iter().filter(|&&b| b == b'\n').count();
    let message = match (&change.old, &change.edits) {
      (None, _) => format!(
        "Created `{}` ({lines} lines, {} bytes).",
        change.rel,
        new.len()
      ),
      (Some(_), Some(_)) => format!(
        "Edited `{}` (+{} -{} lines).",
        change.rel, change.added, change.removed
      ),
      (Some(_), None) => format!(
        "Replaced `{}` (+{} -{} lines, now {} bytes).",
        change.rel,
        change.added,
        change.removed,
        new.len()
      ),
    };
    Ok((message, new.len() as u64))
  }

  /// Deletes a planned file or empty folder, if it is still what it was.
  fn commit_delete(
    &self,
    d: &tools::Removal,
  ) -> Result<(String, u64), ToolError> {
    let now = self.resolve(&d.rel, Intent::Entry)?;
    if now.abs != d.abs {
      return Err(ToolError::new(format!(
        "`{}` now resolves to a different file than when the delete was \
         proposed; nothing was deleted.",
        d.rel
      )));
    }
    let unchanged = match (&d.old, &now.meta) {
      (_, None) => {
        return Err(ToolError::new(format!(
          "`{}` was already deleted by something else.",
          d.rel
        )));
      }
      (None, Some(m)) => {
        m.is_dir()
          && fs::read_dir(&now.abs).is_ok_and(|mut e| e.next().is_none())
      }
      (Some(old), Some(m)) => {
        m.is_file()
          && tools::read_entry(&now.abs, &d.rel).is_ok_and(|b| b == *old)
      }
    };
    if !unchanged {
      return Err(ToolError::new(format!(
        "`{}` changed after the delete was proposed; nothing was deleted. \
         Look at it again.",
        d.rel
      )));
    }
    let touched = self.checkpoint_before(std::slice::from_ref(&now.abs));
    let removed = match &d.old {
      None => fs::remove_dir(&now.abs),
      Some(_) => fs::remove_file(&now.abs),
    };
    self.checkpoint_after(&touched, &[]);
    removed
      .map_err(|e| ToolError::new(format!("Cannot delete `{}`: {e}", d.rel)))?;
    Ok(match &d.old {
      None => (format!("Deleted the empty folder `{}`.", d.rel), 0),
      Some(old) if d.binary => (
        format!(
          "Deleted `{}` ({}). The user can undo it with /undo.",
          d.rel,
          crate::attach::size_label(old.len() as u64)
        ),
        0,
      ),
      Some(_) => (
        format!(
          "Deleted `{}` ({} lines). The user can undo it with /undo.",
          d.rel, d.lines
        ),
        0,
      ),
    })
  }

  /// Moves a planned file or folder, if both ends are still as planned.
  fn commit_move(
    &self,
    m: &tools::Relocation,
  ) -> Result<(String, u64), ToolError> {
    let from = self.resolve(&m.from_rel, Intent::Entry)?;
    let to = self.resolve(&m.to_rel, Intent::Entry)?;
    if from.abs != m.from || to.abs != m.to {
      return Err(ToolError::new(format!(
        "`{}` or `{}` now resolves to a different place than when the move \
         was proposed; nothing was moved.",
        m.from_rel, m.to_rel
      )));
    }
    let changed = || {
      ToolError::new(format!(
        "`{}` or `{}` changed after the move was proposed; nothing was \
         moved. Look at them again.",
        m.from_rel, m.to_rel
      ))
    };
    let source_same = match (&from.meta, &m.content) {
      (Some(meta), None) => {
        meta.is_dir()
          && tools::folder_entries(self, &from.abs, &m.from_rel)
            .is_ok_and(|e| e == m.entries)
      }
      (Some(meta), Some(content)) => {
        meta.is_file()
          && tools::read_entry(&from.abs, &m.from_rel)
            .is_ok_and(|b| b == *content)
      }
      (None, _) => false,
    };
    let target_same = match (&to.meta, &m.replaced) {
      (None, None) => true,
      (Some(meta), Some(old)) => {
        meta.is_file()
          && tools::read_entry(&to.abs, &m.to_rel).is_ok_and(|b| b == *old)
      }
      _ => false,
    };
    if !source_same || !target_same {
      return Err(changed());
    }
    let mut paths = vec![from.abs.clone()];
    paths.extend(m.entries.iter().map(|e| from.abs.join(e)));
    paths.push(to.abs.clone());
    paths.extend(m.entries.iter().map(|e| to.abs.join(e)));
    let touched = self.checkpoint_before(&paths);
    let moved = move_entry(&from.abs, &to.abs, m.dir);
    let notes = vec![
      (from.abs.clone(), format!("moved to {}", m.to_rel)),
      (to.abs.clone(), format!("moved from {}", m.from_rel)),
    ];
    self.checkpoint_after(&touched, &notes);
    moved.map_err(|e| {
      ToolError::new(format!(
        "Cannot move `{}` to `{}`: {e}",
        m.from_rel, m.to_rel
      ))
    })?;
    let mut text = if m.dir {
      format!(
        "Moved the folder `{}` to `{}` ({} files and folders).",
        m.from_rel,
        m.to_rel,
        m.entries.len()
      )
    } else {
      format!("Moved `{}` to `{}`.", m.from_rel, m.to_rel)
    };
    if m.replaced.is_some() {
      text.push_str(&format!(" It replaced the earlier `{}`.", m.to_rel));
    }
    Ok((text, 0))
  }

  /// Creates a planned folder.
  fn commit_dir(&self, d: &tools::NewDir) -> Result<(String, u64), ToolError> {
    let now = self.resolve(&d.rel, Intent::Entry)?;
    if now.abs != d.abs {
      return Err(ToolError::new(format!(
        "`{}` now resolves to a different place; nothing was created.",
        d.rel
      )));
    }
    if now.meta.as_ref().is_some_and(|m| m.is_dir()) {
      return Ok((format!("The folder `{}` already exists.", d.rel), 0));
    }
    let touched = self.checkpoint_before(std::slice::from_ref(&now.abs));
    let made = fs::create_dir_all(&now.abs);
    self.checkpoint_after(&touched, &[]);
    made.map_err(|e| {
      ToolError::new(format!("Cannot create the folder `{}`: {e}", d.rel))
    })?;
    Ok((format!("Created the folder `{}`.", d.rel), 0))
  }
}

/// Moves `from` to `to` (making the folders above `to`); between file
/// systems a file is copied and the original removed.
fn move_entry(from: &Path, to: &Path, dir: bool) -> io::Result<()> {
  if let Some(parent) = to.parent() {
    fs::create_dir_all(parent)?;
  }
  match fs::rename(from, to) {
    Ok(()) => Ok(()),
    Err(e) if dir => Err(e),
    Err(_) => {
      // Another file system (a folder of the project on another drive).
      let bytes = fs::read(from)?;
      let keep = fs::metadata(from)?.permissions();
      write_atomic(to, &bytes, Some(keep))?;
      fs::remove_file(from)
    }
  }
}

/// A path after [`Sandbox::confine`].
struct Confined {
  abs: PathBuf,
  rel: String,
  lexical_rel: Option<String>,
  /// The path as given, made absolute, links not followed.
  lexical: PathBuf,
  area: Area,
}

/// A path as a `/`-separated string.
pub(crate) fn slashed(path: &Path) -> String {
  let text = path.to_string_lossy();
  if cfg!(windows) {
    let text = text.strip_prefix("\\\\?\\").unwrap_or(&text);
    text.replace('\\', "/")
  } else {
    text.into_owned()
  }
}

/// The `path` argument of a call, for audit lines about refused calls.
fn requested_paths(call: &ToolCall) -> Vec<String> {
  serde_json::from_str::<serde_json::Value>(&call.arguments)
    .ok()
    .and_then(|v| v.get("path")?.as_str().map(str::to_string))
    .into_iter()
    .collect()
}

/// Resolves `.` and `..` without touching the file system. `..` at the file
/// system root stays at the root, as the kernel does it.
fn normalize(path: &Path) -> PathBuf {
  let mut out = PathBuf::new();
  for component in path.components() {
    match component {
      Component::CurDir => {}
      Component::ParentDir => {
        out.pop();
      }
      other => out.push(other.as_os_str()),
    }
  }
  out
}

/// Splits a normalized path into its longest existing prefix and the
/// missing names after it (in reverse order).
fn split_existing(path: &Path) -> io::Result<(PathBuf, Vec<OsString>)> {
  let mut current = path.to_path_buf();
  let mut missing = Vec::new();
  loop {
    match fs::symlink_metadata(&current) {
      // Windows says "not found" for a path through a file, where Unix
      // says "not a directory" at once.
      Ok(meta) if meta.is_file() && !missing.is_empty() => {
        return Err(io::ErrorKind::NotADirectory.into());
      }
      Ok(_) => return Ok((current, missing)),
      Err(e) if e.kind() == io::ErrorKind::NotFound => {
        match current.file_name() {
          Some(name) => missing.push(name.to_owned()),
          None => return Err(e),
        }
        current.pop();
      }
      Err(e) => return Err(e),
    }
  }
}

/// `abs` relative to `root`, with `/` separators; `.` for the root itself.
pub(crate) fn rel_of(root: &Path, abs: &Path) -> String {
  let rel = abs.strip_prefix(root).unwrap_or(abs);
  let parts: Vec<String> = rel
    .components()
    .map(|c| c.as_os_str().to_string_lossy().into_owned())
    .collect();
  if parts.is_empty() {
    ".".to_string()
  } else {
    parts.join("/")
  }
}

/// Folders whose whole content counts as secret.
const SECRET_DIRS: [&str; 6] =
  [".ssh", ".gnupg", ".aws", ".azure", ".kube", ".docker"];
/// Exact file names of credential stores.
const SECRET_NAMES: [&str; 9] = [
  ".netrc",
  "_netrc",
  ".npmrc",
  ".pypirc",
  ".git-credentials",
  ".htpasswd",
  ".pgpass",
  "credentials.json",
  "service-account.json",
];
/// Endings of key, certificate and password-safe files.
const SECRET_SUFFIXES: [&str; 9] = [
  ".pem",
  ".key",
  ".p12",
  ".pfx",
  ".jks",
  ".keystore",
  ".kdbx",
  ".ppk",
  ".age",
];
/// Beginnings of private SSH key file names.
const SSH_KEY_PREFIXES: [&str; 4] =
  ["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"];
/// `.env` variants that are templates rather than secrets.
const ENV_TEMPLATES: [&str; 4] =
  [".env.example", ".env.sample", ".env.template", ".env.dist"];

/// True for paths (relative, `/`-separated) that look like they hold
/// secrets. Case-insensitive, since some file systems are.
pub(crate) fn is_secret(rel: &str) -> bool {
  let lower = rel.to_ascii_lowercase();
  let mut parts: Vec<&str> = lower.split('/').collect();
  let Some(name) = parts.pop() else {
    return false;
  };
  if parts.iter().chain([&name]).any(|p| SECRET_DIRS.contains(p)) {
    return true;
  }
  if SECRET_NAMES.contains(&name) {
    return true;
  }
  if name.starts_with(".env") && !ENV_TEMPLATES.contains(&name) {
    return true;
  }
  if SSH_KEY_PREFIXES.iter().any(|p| name.starts_with(p)) {
    return !name.ends_with(".pub");
  }
  SECRET_SUFFIXES.iter().any(|s| name.ends_with(s))
}

/// Replaces `target` with `data` through a temporary file in the same
/// folder and a rename, so readers see either the old or the new file.
/// Missing parent folders are created. `keep` carries over the permission
/// bits of the file being replaced; new files get the default mode.
pub(crate) fn write_atomic(
  target: &Path,
  data: &[u8],
  keep: Option<fs::Permissions>,
) -> io::Result<()> {
  let dir = target
    .parent()
    .ok_or_else(|| io::Error::other("the path has no parent folder"))?;
  fs::create_dir_all(dir)?;
  let write = crate::scratch::AtomicWrite::new(target);
  match keep {
    Some(permissions) => write.permissions(permissions).write(data),
    None => write.write(data),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn normalize_resolves_dots_lexically() {
    assert_eq!(normalize(Path::new("/a/b/../c/./d")), Path::new("/a/c/d"));
    assert_eq!(normalize(Path::new("/../../x")), Path::new("/x"));
  }

  #[test]
  fn secret_names() {
    for path in [
      ".env",
      "app/.env.local",
      ".envrc",
      "certs/server.pem",
      "tls/server.KEY",
      "id_rsa",
      "home/.ssh/config",
      "id_ed25519_work",
      ".netrc",
      "store.p12",
      ".aws/credentials",
      ".git-credentials",
    ] {
      assert!(is_secret(path), "{path} should count as secret");
    }
    for path in [
      ".env.example",
      "id_rsa.pub",
      "src/keyboard.rs",
      "environment.md",
      "docs/keys.md",
      "Cargo.toml",
    ] {
      assert!(!is_secret(path), "{path} should not count as secret");
    }
  }

  #[cfg(unix)]
  #[test]
  fn locate_resolves_links_to_the_canonical_path() {
    let dir = tempfile::tempdir().unwrap();
    let root = crate::paths::canonical(dir.path()).unwrap().join("root");
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/a.rs"), "x").unwrap();
    std::os::unix::fs::symlink(root.join("src"), root.join("link")).unwrap();
    let outside = root.parent().unwrap().join("outside");
    fs::create_dir(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, root.join("out")).unwrap();
    let sb = Sandbox::new(&root, Access::ReadWrite).unwrap();
    let l = sb.locate("link/a.rs", false).unwrap();
    assert_eq!(l.rel.as_deref(), Some("src/a.rs"));
    assert_eq!(l.abs, root.join("src/a.rs"));
    let l = sb.locate("./src/../link/new.rs", true).unwrap();
    assert_eq!(l.rel.as_deref(), Some("src/new.rs"));
    // Through a link to the outside: refused, unless it is an extra
    // folder, which is shown by its absolute path.
    assert!(sb.locate("out/x", false).is_err());
    let sb = sb.with_extra(std::slice::from_ref(&outside), &[]);
    let l = sb.locate("out/x", false).unwrap();
    assert_eq!(l.rel, None);
    assert_eq!(l.shown, slashed(&outside.join("x")));
    let e = sb.locate("out/x", true).unwrap_err().to_string();
    assert!(e.contains("may only read"), "{e}");
  }

  #[test]
  fn protected_paths_are_refused_even_inside_the_root() {
    let dir = tempfile::tempdir().unwrap();
    let root = crate::paths::canonical(dir.path()).unwrap();
    fs::create_dir(root.join("data")).unwrap();
    fs::write(root.join("config.toml"), "").unwrap();
    let sb = Sandbox::new(&root, Access::ReadWrite).unwrap().protect(&[
      root.join("data"),
      root.join("config.toml"),
      root.join("keys"),
    ]);
    for (path, write) in [
      ("config.toml", true),
      ("config.toml", false),
      ("data/audit.log", false),
      ("keys/gw", true),
    ] {
      let e = sb.locate(path, write).unwrap_err().to_string();
      assert!(e.contains("chook's own settings"), "{path}: {e}");
    }
    assert!(sb.locate("other.txt", true).is_ok());
    assert_eq!(
      sb.visible(&root.join("data/x"), "data/x"),
      Visibility::Hidden
    );
  }

  #[test]
  fn rel_of_uses_slashes_and_dot_for_root() {
    let root = Path::new("/r");
    assert_eq!(rel_of(root, Path::new("/r")), ".");
    assert_eq!(rel_of(root, Path::new("/r/a/b.txt")), "a/b.txt");
  }
}
