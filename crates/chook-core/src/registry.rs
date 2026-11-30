//! The registry of helper workspaces: one record per workspace, kept in
//! `<workspaces_dir>/.registry/<name>.json`, outside every workspace
//! folder. It outlives chook sessions and the workspace folders
//! themselves: a dropped workspace keeps its record (state `dropped`)
//! until it is pruned.
//!
//! The record is what the supervisor trusts. A helper with several
//! repositories is locked into its workspace folder and could rewrite the
//! copy there (`workspace.json`), but never the registry; a helper of a
//! one-repository project cannot reach either. Workspaces made by an older
//! chook have only the copy; [`crate::workspace::Workspaces::adopt`] takes
//! them in, checking every field.
//!
//! Only the supervisor writes records, one file each, written to a
//! temporary file and renamed, so two chook sessions on the same
//! workspaces folder never see half a record. Records are rebuildable
//! state: only merged and dropped ones are flushed to disk (see
//! `workspace::write_meta`); a record a power loss left empty
//! counts as missing, and `adopt` rebuilds it.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::workspace::{Meta, read_meta, validate_name, write_meta};

/// The registry folder inside the workspaces folder. Its name is no
/// valid workspace name, so it is never taken for a workspace.
pub const DIR: &str = ".registry";

/// The records of one workspaces folder.
#[derive(Debug, Clone)]
pub struct Registry {
  dir: PathBuf,
}

impl Registry {
  /// The registry of the workspaces folder `workspaces_dir`.
  pub fn new(workspaces_dir: &Path) -> Registry {
    Registry {
      dir: workspaces_dir.join(DIR),
    }
  }

  /// The registry folder.
  pub fn path(&self) -> &Path {
    &self.dir
  }

  fn file(&self, name: &str) -> Option<PathBuf> {
    validate_name(name).ok()?;
    Some(self.dir.join(format!("{name}.json")))
  }

  /// The record of workspace `name`, if there is one.
  pub fn get(&self, name: &str) -> Option<Meta> {
    let meta = read_meta(&self.file(name)?).ok()?;
    (meta.name == name).then_some(meta)
  }

  /// Writes the record of `meta.name`.
  pub fn put(&self, meta: &Meta) -> Result<()> {
    let file = self
      .file(&meta.name)
      .with_context(|| format!("bad workspace name `{}`", meta.name))?;
    std::fs::create_dir_all(&self.dir)
      .with_context(|| format!("cannot create {}", self.dir.display()))?;
    write_meta(&file, meta)
  }

  /// Deletes the record of `name`; false when there was none.
  pub fn remove(&self, name: &str) -> Result<bool> {
    let Some(file) = self.file(name) else {
      return Ok(false);
    };
    match std::fs::remove_file(&file) {
      Ok(()) => Ok(true),
      Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
      Err(e) => {
        Err(e).with_context(|| format!("cannot delete {}", file.display()))
      }
    }
  }

  /// Every record, of any project, oldest first. Unreadable records are
  /// skipped.
  pub fn list(&self) -> Vec<Meta> {
    let Ok(entries) = std::fs::read_dir(&self.dir) else {
      return Vec::new();
    };
    let mut found: Vec<Meta> = entries
      .flatten()
      .filter_map(|e| {
        let file = e.file_name().to_string_lossy().into_owned();
        let name = file.strip_suffix(".json")?.to_string();
        self.get(&name)
      })
      .collect();
    found.sort_by(|a, b| a.created.cmp(&b.created).then(a.name.cmp(&b.name)));
    found
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::workspace::State;
  use chrono::Local;

  fn meta(name: &str) -> Meta {
    Meta {
      name: name.into(),
      task: "t".into(),
      model: None,
      state: State::Created,
      root: PathBuf::from("/p"),
      repo: "p".into(),
      branch: name.into(),
      base_commit: "abcd".into(),
      base_branch: None,
      created: Local::now(),
      started: None,
      finished: None,
      summary: None,
      error: None,
      files_changed: None,
      lock: None,
      short_name: None,
      repos: Vec::new(),
      session: None,
      updated: None,
      last_task: None,
      adopted: false,
    }
  }

  #[test]
  fn records_are_kept_listed_and_removed() {
    let tmp = tempfile::tempdir().unwrap();
    let reg = Registry::new(tmp.path());
    assert!(reg.list().is_empty());
    assert!(reg.get("p-a").is_none());
    reg.put(&meta("p-a")).unwrap();
    reg.put(&meta("p-b")).unwrap();
    assert_eq!(reg.get("p-a").unwrap().name, "p-a");
    let names: Vec<String> = reg.list().into_iter().map(|m| m.name).collect();
    assert_eq!(names, ["p-a", "p-b"]);
    assert!(reg.remove("p-a").unwrap());
    assert!(!reg.remove("p-a").unwrap());
    assert_eq!(reg.list().len(), 1);
    // The folder is no workspace name.
    assert!(validate_name(DIR).is_err());
  }

  #[test]
  fn bad_names_and_mismatched_records_are_ignored() {
    let tmp = tempfile::tempdir().unwrap();
    let reg = Registry::new(tmp.path());
    assert!(reg.put(&meta("../x")).is_err());
    assert!(reg.get("../x").is_none());
    reg.put(&meta("p-a")).unwrap();
    // A record whose name does not match its file is not believed.
    std::fs::copy(reg.path().join("p-a.json"), reg.path().join("p-b.json"))
      .unwrap();
    assert!(reg.get("p-b").is_none());
    std::fs::write(reg.path().join("p-c.json"), "not json").unwrap();
    assert_eq!(reg.list().len(), 1);
  }
}
