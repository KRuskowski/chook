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
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::audit::{AuditLog, Entry, Outcome};
use crate::tools::{self, Change, Plan, PlanKind, ToolCall, ToolError};

/// What the model may do with the files.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
  /// `list_files`, `read_file` and `search` only.
  ReadOnly,
  /// Also `write_file` and `edit_file`, each one approved by the user.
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
}

/// A model path after confinement checks.
#[derive(Debug)]
pub(crate) struct Resolved {
  /// Canonical absolute path (inside the root).
  pub abs: PathBuf,
  /// Path relative to the root with `/` separators; `.` for the root.
  pub rel: String,
  /// Metadata of the target (links followed), when it exists.
  pub meta: Option<fs::Metadata>,
}

/// File names that are skipped by walks and never shown to the model when
/// listing a folder recursively.
pub(crate) const SKIP_DIRS: [&str; 3] = [".git", "target", "node_modules"];

/// The folder the model is locked into, with its access level and audit
/// log. Cheap to share by reference; all methods take `&self`.
#[derive(Debug)]
pub struct Sandbox {
  root: PathBuf,
  /// The root as given (made absolute but not canonical), used only to word
  /// error messages about symbolic links.
  lexical_root: PathBuf,
  access: Access,
  allow_secrets: bool,
  audit: Option<AuditLog>,
  audit_error: Mutex<Option<String>>,
}

impl Sandbox {
  /// Locks the tools into `root`, which must be an existing folder.
  pub fn new(root: impl AsRef<Path>, access: Access) -> io::Result<Sandbox> {
    let given = root.as_ref();
    let root = fs::canonicalize(given)?;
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
      audit: None,
      audit_error: Mutex::new(None),
    })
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
    let change = match plan.kind {
      PlanKind::Output(text) => return text,
      PlanKind::Change(change) => change,
    };
    match self.commit(&change) {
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

  fn log(
    &self,
    tool: &str,
    paths: Vec<String>,
    outcome: Outcome,
    bytes: u64,
    detail: Option<&str>,
  ) {
    let Some(audit) = &self.audit else { return };
    let tool: String = tool.chars().take(64).collect();
    let mut entry = Entry::new(&tool, paths, outcome);
    entry.bytes = bytes;
    entry.detail = detail;
    if let Err(e) = audit.record(&entry)
      && let Ok(mut slot) = self.audit_error.lock()
    {
      *slot = Some(format!(
        "cannot write audit log {}: {e}",
        audit.path().display()
      ));
    }
  }

  /// Resolves a model path and applies the policy for `intent`.
  pub(crate) fn resolve(
    &self,
    input: &str,
    intent: Intent,
  ) -> Result<Resolved, ToolError> {
    let trimmed = input.trim();
    let input = match trimmed {
      "" if intent == Intent::Write => {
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
    } else {
      self.root.join(path)
    };
    let normal = normalize(&joined);
    let lexically_inside =
      normal.starts_with(&self.root) || normal.starts_with(&self.lexical_root);

    let (existing, missing) = split_existing(&normal).map_err(|e| {
      if e.kind() == io::ErrorKind::NotADirectory {
        ToolError::new(format!("`{input}`: a part of the path is a file."))
      } else {
        ToolError::new(format!("Cannot access `{input}`: {e}"))
      }
    })?;
    let canonical = fs::canonicalize(&existing).map_err(|e| {
      if e.kind() == io::ErrorKind::NotFound {
        ToolError::new(format!(
          "`{input}` contains a symbolic link whose target does not exist."
        ))
      } else {
        ToolError::new(format!("Cannot access `{input}`: {e}"))
      }
    })?;
    if !canonical.starts_with(&self.root) {
      return Err(ToolError::new(if lexically_inside {
        format!(
          "Access denied: `{input}` leads through a symbolic link to a \
           location outside the project folder."
        )
      } else {
        format!(
          "Access denied: `{input}` is outside the project folder. Use paths \
           relative to the project folder."
        )
      }));
    }
    let mut abs = canonical;
    for name in missing.iter().rev() {
      abs.push(name);
    }
    let rel = rel_of(&self.root, &abs);
    // The lexical form as well, so that a link named `.env` or a path
    // through `.git` is caught even when its target looks harmless.
    let lexical_rel = normal
      .strip_prefix(&self.root)
      .or_else(|_| normal.strip_prefix(&self.lexical_root))
      .ok()
      .map(|r| rel_of(Path::new(""), r));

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
      Intent::Write => {
        for candidate in std::iter::once(&rel).chain(lexical_rel.as_ref()) {
          if candidate.split('/').any(|c| c.eq_ignore_ascii_case(".git")) {
            return Err(ToolError::new(format!(
              "Access denied: `{input}` is inside .git; chook does not \
               change git's internal files."
            )));
          }
        }
        if abs == self.root {
          return Err(ToolError::new("That is the project folder itself."));
        }
        if let Some(m) = &meta
          && !m.is_file()
        {
          return Err(ToolError::new(format!(
            "`{input}` exists and is not a regular file."
          )));
        }
      }
    }
    Ok(Resolved { abs, rel, meta })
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
      (Some(_), Some(cur)) => match &change.edit {
        // Another change to the same file was applied in between; the
        // replacement still applies when old_text still matches once.
        Some((old_text, new_text)) => {
          tools::apply_edit(cur, old_text, new_text, &change.rel)?
        }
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
    write_atomic(&now.abs, &new, permissions).map_err(|e| {
      ToolError::new(format!("Cannot write `{}`: {e}", change.rel))
    })?;
    let lines = new.iter().filter(|&&b| b == b'\n').count();
    let message = match (&change.old, &change.edit) {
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
fn write_atomic(
  target: &Path,
  data: &[u8],
  keep: Option<fs::Permissions>,
) -> io::Result<()> {
  let dir = target
    .parent()
    .ok_or_else(|| io::Error::other("the path has no parent folder"))?;
  let name = target
    .file_name()
    .ok_or_else(|| io::Error::other("the path has no file name"))?;
  fs::create_dir_all(dir)?;
  let nanos = SystemTime::now()
    .duration_since(UNIX_EPOCH)
    .map(|d| d.subsec_nanos())
    .unwrap_or(0);
  let temp = dir.join(format!(
    ".{}.chook-{}-{nanos}.tmp",
    name.to_string_lossy(),
    std::process::id()
  ));
  let result = (|| {
    let mut file = OpenOptions::new()
      .write(true)
      .create_new(true)
      .open(&temp)?;
    file.write_all(data)?;
    if let Some(permissions) = keep {
      file.set_permissions(permissions)?;
    }
    file.sync_all()?;
    drop(file);
    fs::rename(&temp, target)
  })();
  if result.is_err() {
    let _ = fs::remove_file(&temp);
  }
  result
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

  #[test]
  fn rel_of_uses_slashes_and_dot_for_root() {
    let root = Path::new("/r");
    assert_eq!(rel_of(root, Path::new("/r")), ".");
    assert_eq!(rel_of(root, Path::new("/r/a/b.txt")), "a/b.txt");
  }
}
