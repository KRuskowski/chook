//! What chook keeps about MCP servers between sessions, in
//! `<data dir>/mcp/state.json`: which of a project's servers the user
//! approved (by the definition's fingerprint, so a changed `.mcp.json`
//! asks again), which servers the user switched off in a project, and
//! which protocol era each definition spoke last time (so a legacy server
//! is not probed again at every start).
//!
//! The file lives in chook's data folder, which the locked engine may
//! write; nothing in a project can reach it.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// The file, below the data folder.
pub const FILE: &str = "mcp/state.json";

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct Data {
  #[serde(default)]
  projects: BTreeMap<String, ProjectState>,
  /// Era by fingerprint: `modern 2026-07-28` or `legacy 2025-06-18`.
  #[serde(default)]
  eras: BTreeMap<String, String>,
}

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
struct ProjectState {
  /// Project servers the user approved: name → fingerprint.
  #[serde(default)]
  approved: BTreeMap<String, String>,
  /// Servers switched off in this project.
  #[serde(default)]
  disabled: BTreeSet<String>,
}

/// The state file of one project.
#[derive(Debug, Clone)]
pub struct State {
  path: Option<PathBuf>,
  project: String,
}

impl State {
  /// The state of `root` in the data folder `data_dir` (`None`: nothing
  /// is kept, every project server asks again).
  pub fn new(data_dir: Option<&Path>, root: &Path) -> State {
    State {
      path: data_dir.map(|d| d.join(FILE)),
      project: root.to_string_lossy().into_owned(),
    }
  }

  fn read(&self) -> Data {
    let Some(path) = &self.path else {
      return Data::default();
    };
    std::fs::read_to_string(path)
      .ok()
      .and_then(|t| serde_json::from_str(&t).ok())
      .unwrap_or_default()
  }

  fn change(&self, f: impl FnOnce(&mut Data)) -> Result<()> {
    let Some(path) = &self.path else {
      anyhow::bail!("this system has no data folder to keep it in");
    };
    let mut data = self.read();
    f(&mut data);
    if let Some(dir) = path.parent() {
      std::fs::create_dir_all(dir)
        .with_context(|| format!("cannot create {}", dir.display()))?;
    }
    let text = serde_json::to_string_pretty(&data)? + "\n";
    let tmp = path.with_extension(format!("json.{}", std::process::id()));
    std::fs::write(&tmp, text)
      .with_context(|| format!("cannot write {}", tmp.display()))?;
    std::fs::rename(&tmp, path)
      .with_context(|| format!("cannot write {}", path.display()))
  }

  /// Whether the user approved `name` with exactly this definition.
  pub fn approved(&self, name: &str, fingerprint: &str) -> bool {
    self
      .read()
      .projects
      .get(&self.project)
      .and_then(|p| p.approved.get(name))
      .is_some_and(|f| f == fingerprint)
  }

  pub fn approve(&self, name: &str, fingerprint: &str) -> Result<()> {
    self.change(|d| {
      d.projects
        .entry(self.project.clone())
        .or_default()
        .approved
        .insert(name.to_string(), fingerprint.to_string());
    })
  }

  /// Takes an approval back.
  pub fn revoke(&self, name: &str) -> Result<()> {
    self.change(|d| {
      if let Some(p) = d.projects.get_mut(&self.project) {
        p.approved.remove(name);
      }
    })
  }

  pub fn disabled(&self, name: &str) -> bool {
    self
      .read()
      .projects
      .get(&self.project)
      .is_some_and(|p| p.disabled.contains(name))
  }

  pub fn set_disabled(&self, name: &str, off: bool) -> Result<()> {
    self.change(|d| {
      let p = d.projects.entry(self.project.clone()).or_default();
      if off {
        p.disabled.insert(name.to_string());
      } else {
        p.disabled.remove(name);
      }
    })
  }

  /// The era a definition spoke last time.
  pub fn era(&self, fingerprint: &str) -> Option<String> {
    self.read().eras.get(fingerprint).cloned()
  }

  pub fn set_era(&self, fingerprint: &str, era: Option<&str>) -> Result<()> {
    self.change(|d| match era {
      Some(e) => {
        d.eras.insert(fingerprint.to_string(), e.to_string());
      }
      None => {
        d.eras.remove(fingerprint);
      }
    })
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn approvals_are_per_project_and_per_definition() {
    let tmp = tempfile::tempdir().unwrap();
    let a = State::new(Some(tmp.path()), Path::new("/p/a"));
    let b = State::new(Some(tmp.path()), Path::new("/p/b"));
    assert!(!a.approved("db", "f1"));
    a.approve("db", "f1").unwrap();
    assert!(a.approved("db", "f1"));
    // Another definition, another project: not approved.
    assert!(!a.approved("db", "f2"));
    assert!(!b.approved("db", "f1"));
    a.revoke("db").unwrap();
    assert!(!a.approved("db", "f1"));
    a.set_disabled("gh", true).unwrap();
    assert!(a.disabled("gh") && !b.disabled("gh"));
    a.set_disabled("gh", false).unwrap();
    assert!(!a.disabled("gh"));
    a.set_era("f1", Some("legacy 2025-06-18")).unwrap();
    assert_eq!(b.era("f1").as_deref(), Some("legacy 2025-06-18"));
    // Without a data folder nothing is kept.
    let none = State::new(None, Path::new("/p/a"));
    assert!(none.approve("db", "f1").is_err());
    assert!(!none.approved("db", "f1"));
  }
}
