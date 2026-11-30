//! Projects of several folders in the app: how a session's chook is
//! started (its folder and what it gets besides the app's own serve
//! options), the user's saved projects as `chook project list --json`
//! lists them, the `chook project` commands that change them, and
//! completing a typed folder path.
//!
//! The app never writes a project definition itself: chook does that
//! (`chook project new`, `add`, `rm`), so its checks apply (a folder
//! must exist, may not be the home folder, ...). See docs/projects.md.

use std::path::{Path, PathBuf};
use std::process::Command;

use chook_protocol::FolderInfo;

/// The environment variable that hands a restarted chook its folders
/// and conversation (the `restart` of a `folders/add` answer).
pub const RESTART_ENV: &str = "CHOOK_RESTART";

/// How a session's `chook serve` is started.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Launch {
  /// Its working folder: the project folder, or a project's first one.
  pub dir: PathBuf,
  /// Arguments after the app's own serve options (`-P NAME`,
  /// `--add-dir DIR`).
  pub args: Vec<String>,
  /// Extra environment (the restart after a change of folders).
  pub env: Vec<(String, String)>,
}

impl Launch {
  /// chook in one folder.
  pub fn folder(dir: &Path) -> Launch {
    Launch {
      dir: dir.to_path_buf(),
      ..Launch::default()
    }
  }

  /// A saved project, started in its first folder.
  pub fn project(name: &str, dir: &Path) -> Launch {
    Launch {
      dir: dir.to_path_buf(),
      args: vec!["-P".into(), name.into()],
      env: Vec::new(),
    }
  }

  /// Folders for this session only: the first one, and the others added
  /// (read-write, or read-only when marked).
  pub fn folders(list: &[(PathBuf, bool)]) -> Option<Launch> {
    let ((first, _), rest) = list.split_first()?;
    let mut args = Vec::new();
    for (dir, read_only) in rest {
      args.push(if *read_only {
        "--add-dir-read-only".into()
      } else {
        "--add-dir".into()
      });
      args.push(dir.to_string_lossy().into_owned());
    }
    Some(Launch {
      dir: first.clone(),
      args,
      env: Vec::new(),
    })
  }

  /// The same session, started again with the folders of `restart`.
  pub fn restarted(&self, restart: &str) -> Launch {
    let mut next = self.clone();
    next.env.retain(|(k, _)| k != RESTART_ENV);
    next.env.push((RESTART_ENV.into(), restart.into()));
    next
  }

  /// The same, in `mode` (`--mode`, replacing one given before): a
  /// session started again keeps the mode it was in.
  pub fn with_mode(&self, mode: &str) -> Launch {
    let mut next = self.clone();
    if let Some(i) = next.args.iter().position(|a| a == "--mode") {
      next.args.drain(i..(i + 2).min(next.args.len()));
    }
    next.args.push("--mode".into());
    next.args.push(mode.into());
    next
  }

  /// The saved project this launch opens, if any.
  pub fn project_name(&self) -> Option<&str> {
    let i = self.args.iter().position(|a| a == "-P")?;
    self.args.get(i + 1).map(String::as_str)
  }
}

/// A saved project, as `chook project list --json` lists it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedProject {
  pub name: String,
  pub folders: Vec<FolderInfo>,
}

impl SavedProject {
  /// Where its chook starts: its first folder.
  pub fn first_dir(&self) -> Option<PathBuf> {
    self.folders.first().map(|f| PathBuf::from(&f.path))
  }

  /// `api · web · notes`.
  pub fn summary(&self) -> String {
    self
      .folders
      .iter()
      .map(|f| f.name.as_str())
      .collect::<Vec<_>>()
      .join(" · ")
  }
}

/// The projects in the output of `chook project list --json`; entries
/// it cannot read are left out.
pub fn parse_projects(json: &str) -> Vec<SavedProject> {
  let Ok(serde_json::Value::Array(list)) = serde_json::from_str(json) else {
    return Vec::new();
  };
  list
    .iter()
    .filter_map(|p| {
      Some(SavedProject {
        name: p["name"].as_str()?.to_string(),
        folders: serde_json::from_value(p["folders"].clone()).ok()?,
      })
    })
    .collect()
}

/// Runs `chook project ARGS...` and returns what it printed, or why it
/// failed.
pub fn project_command(
  chook: &Path,
  args: &[String],
) -> Result<String, String> {
  let mut cmd = Command::new(chook);
  cmd.arg("project").args(args);
  #[cfg(windows)]
  {
    use std::os::windows::process::CommandExt;
    // No console window.
    cmd.creation_flags(0x0800_0000);
  }
  let out = cmd
    .output()
    .map_err(|e| format!("cannot start {}: {e}", chook.display()))?;
  if out.status.success() {
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
  } else {
    let err = String::from_utf8_lossy(&out.stderr);
    let err = err.trim();
    Err(err.strip_prefix("error: ").unwrap_or(err).to_string())
  }
}

/// The user's saved projects (none when chook cannot list them).
pub fn list_projects(chook: &Path) -> Vec<SavedProject> {
  project_command(chook, &["list".into(), "--json".into()])
    .map(|out| parse_projects(&out))
    .unwrap_or_default()
}

/// The arguments of `chook project new` for `folders` (path, read-only).
pub fn new_project_args(
  name: &str,
  folders: &[(PathBuf, bool)],
) -> Vec<String> {
  let mut args = vec!["new".to_string(), name.to_string()];
  for (dir, read_only) in folders {
    if *read_only {
      args.push("--read-only".into());
    }
    args.push(dir.to_string_lossy().into_owned());
  }
  args
}

/// `~` and `~/...` with the home folder.
pub fn expand_home(path: &str) -> PathBuf {
  if path == "~" {
    return dirs::home_dir().unwrap_or_else(|| PathBuf::from(path));
  }
  match (path.strip_prefix("~/"), dirs::home_dir()) {
    (Some(rest), Some(home)) => home.join(rest),
    _ => PathBuf::from(path),
  }
}

/// Completes the folder path being typed in `text`, as a shell does on
/// Tab: the one folder whose name starts with what follows the last
/// separator, with a separator after it; else the longest start that all
/// such folders share. Hidden folders only when a `.` was typed. None
/// when nothing matches or nothing would change.
pub fn complete_dir(text: &str) -> Option<String> {
  let sep = std::path::MAIN_SEPARATOR;
  let cut = text.rfind(['/', sep]).map(|i| i + 1).unwrap_or(0);
  let (base, prefix) = text.split_at(cut);
  let dir = if base.is_empty() {
    PathBuf::from(".")
  } else {
    expand_home(base)
  };
  let mut names: Vec<String> = std::fs::read_dir(&dir)
    .ok()?
    .flatten()
    .filter(|e| e.path().is_dir())
    .map(|e| e.file_name().to_string_lossy().into_owned())
    .filter(|n| n.starts_with(prefix))
    .filter(|n| prefix.starts_with('.') || !n.starts_with('.'))
    .collect();
  names.sort();
  let first = names.first()?;
  let done = if names.len() == 1 {
    format!("{first}{}", if base.contains('\\') { '\\' } else { '/' })
  } else {
    let mut common = first.clone();
    for n in &names[1..] {
      while !n.starts_with(&common) {
        common.pop();
      }
    }
    common
  };
  let out = format!("{base}{done}");
  (out != text).then_some(out)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn launches_carry_the_project_the_folders_and_a_restart() {
    let p = Launch::project("shop", Path::new("/w/api"));
    assert_eq!(p.args, ["-P", "shop"]);
    assert_eq!(p.project_name(), Some("shop"));
    let f = Launch::folders(&[
      (PathBuf::from("/w/api"), false),
      (PathBuf::from("/w/web"), false),
      (PathBuf::from("/w/notes"), true),
    ])
    .unwrap();
    assert_eq!(f.dir, PathBuf::from("/w/api"));
    assert_eq!(
      f.args,
      ["--add-dir", "/w/web", "--add-dir-read-only", "/w/notes"]
    );
    assert_eq!(f.project_name(), None);
    assert!(Launch::folders(&[]).is_none());
    let r = p.restarted("{1}").restarted("{2}");
    assert_eq!(r.env, [(RESTART_ENV.to_string(), "{2}".to_string())]);
    assert_eq!(r.args, p.args);
  }

  #[test]
  fn saved_projects_are_read_from_chooks_list() {
    let json = r#"[
      {"name": "shop", "file": "/c/projects/shop.toml",
       "folders": [{"name": "api", "path": "/w/api", "writable": true},
                   {"name": "notes", "path": "/n", "writable": false}],
       "model": null, "mode": "ask"},
      {"name": "broken"}
    ]"#;
    let list = parse_projects(json);
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].summary(), "api · notes");
    assert_eq!(list[0].first_dir(), Some(PathBuf::from("/w/api")));
    assert!(parse_projects("no json").is_empty());
    assert_eq!(
      new_project_args(
        "shop",
        &[(PathBuf::from("/a"), false), (PathBuf::from("/n"), true)]
      ),
      ["new", "shop", "/a", "--read-only", "/n"]
    );
  }

  #[test]
  fn folder_paths_complete_like_in_a_shell() {
    let tmp = std::env::temp_dir()
      .join(format!("chook-gui-complete-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    for d in [
      "projects/api",
      "projects/app",
      "projects/web",
      "projects/.hid",
    ] {
      std::fs::create_dir_all(tmp.join(d)).unwrap();
    }
    std::fs::write(tmp.join("projects/web-notes.txt"), "").unwrap();
    let base = tmp.to_string_lossy().replace('\\', "/");
    let at = |rest: &str| format!("{base}/{rest}");
    assert_eq!(complete_dir(&at("proj")), Some(at("projects/")));
    assert_eq!(complete_dir(&at("projects/a")), Some(at("projects/ap")));
    assert_eq!(complete_dir(&at("projects/ap")), None);
    assert_eq!(complete_dir(&at("projects/w")), Some(at("projects/web/")));
    assert_eq!(complete_dir(&at("projects/.")), Some(at("projects/.hid/")));
    assert_eq!(complete_dir(&at("projects/zz")), None);
    assert_eq!(complete_dir(&at("nope/x")), None);
    let _ = std::fs::remove_dir_all(&tmp);
  }
}
