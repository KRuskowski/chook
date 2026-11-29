//! Identifying projects and workspaces: the keys their regions are stored
//! under.

use std::path::{Path, PathBuf};

use super::types::{ProjectRef, WorkspaceRef};

/// The canonical form of a folder, or the folder itself when it does not
/// exist (a workspace that was already removed).
pub fn canonical(path: &Path) -> PathBuf {
  crate::paths::canonical(path).unwrap_or_else(|_| path.to_path_buf())
}

/// The URL of the `origin` remote in the repository at `root`. Reads the
/// git config directly (also for worktrees, whose `.git` is a file), so it
/// works without git and under Landlock.
pub fn origin_url(root: &Path) -> Option<String> {
  let dot_git = root.join(".git");
  let git_dir = if dot_git.is_dir() {
    dot_git
  } else {
    let text = std::fs::read_to_string(&dot_git).ok()?;
    let dir = PathBuf::from(text.strip_prefix("gitdir:")?.trim());
    let dir = if dir.is_absolute() {
      dir
    } else {
      root.join(dir)
    };
    // A worktree keeps its config in the common git folder.
    match std::fs::read_to_string(dir.join("commondir")) {
      Ok(common) => dir.join(common.trim()),
      Err(_) => dir,
    }
  };
  let config = std::fs::read_to_string(git_dir.join("config")).ok()?;
  parse_origin(&config)
}

/// The `url` of `[remote "origin"]` in a git config file.
fn parse_origin(config: &str) -> Option<String> {
  let mut in_origin = false;
  for line in config.lines() {
    let line = line.trim();
    if line.starts_with('[') {
      let section: String = line.chars().filter(|c| *c != ' ').collect();
      in_origin = section == "[remote\"origin\"]";
      continue;
    }
    if in_origin
      && let Some((key, value)) = line.split_once('=')
      && key.trim() == "url"
    {
      let value = value.trim().trim_matches('"');
      return Some(value.to_string()).filter(|v| !v.is_empty());
    }
  }
  None
}

/// A remote URL reduced to what identifies the repository, so that
/// `git@github.com:me/x.git`, `https://github.com/me/x` and
/// `ssh://git@github.com/me/x.git` are the same project: `host/path`
/// with a lower-case host and no `.git`. Local remotes become canonical
/// paths.
pub fn normalize_remote(url: &str) -> String {
  let url = url.trim().trim_end_matches('/');
  let url = url.strip_suffix(".git").unwrap_or(url);
  if let Some(path) = url.strip_prefix("file://") {
    return canonical(Path::new(path)).to_string_lossy().into_owned();
  }
  if let Some((_, rest)) = url.split_once("://") {
    let rest = rest.rsplit_once('@').map_or(rest, |(_, r)| r);
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.split(':').next().unwrap_or(host).to_lowercase();
    return format!("{host}/{path}");
  }
  // scp-like `user@host:path`; not a Windows drive (`C:\...`).
  if let Some((before, path)) = url.split_once(':')
    && !before.contains('/')
    && before.len() > 1
  {
    let host = before.rsplit_once('@').map_or(before, |(_, h)| h);
    return format!("{}/{}", host.to_lowercase(), path.trim_start_matches('/'));
  }
  canonical(Path::new(url)).to_string_lossy().into_owned()
}

/// The key of a project's region: `git:<normalized remote>` when it has a
/// remote, else `path:<canonical folder>`. The only place that derives
/// it (the agent layers' keys build on it too), so another notion of a
/// project's identity is changed here alone.
pub fn project_key(project: &ProjectRef) -> String {
  // A named multi-root project keeps one region under its name, whichever
  // of its folders it is detected from (see crate::projects).
  if let Some(key) = crate::projects::memory_key(&project.root) {
    return key;
  }
  match &project.remote {
    Some(remote) => format!("git:{}", normalize_remote(remote)),
    None => format!("path:{}", canonical(&project.root).to_string_lossy()),
  }
}

/// A short display name for a project.
pub fn project_name(project: &ProjectRef) -> String {
  if let Some(name) = &project.name {
    return name.clone();
  }
  if let Some(name) = crate::projects::named_project(&project.root) {
    return name;
  }
  let from_remote = project.remote.as_deref().and_then(|r| {
    let norm = normalize_remote(r);
    norm
      .rsplit(['/', '\\'])
      .find(|s| !s.is_empty())
      .map(str::to_string)
  });
  from_remote
    .or_else(|| {
      canonical(&project.root)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
    })
    .unwrap_or_else(|| "project".to_string())
}

/// The key of a workspace's region: its name and canonical folder.
pub fn workspace_key(workspace: &WorkspaceRef) -> String {
  format!(
    "{}:{}",
    workspace.name,
    canonical(&workspace.dir).to_string_lossy()
  )
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn remotes_normalize_to_one_key() {
    let same = [
      "git@github.com:Me/chook.git",
      "https://github.com/Me/chook",
      "https://GitHub.com/Me/chook.git/",
      "ssh://git@github.com/Me/chook.git",
      "https://user:pw@github.com/Me/chook",
    ];
    for url in same {
      assert_eq!(normalize_remote(url), "github.com/Me/chook", "{url}");
    }
    assert_eq!(normalize_remote("ssh://git@host:2222/a/b"), "host/a/b");
  }

  #[test]
  fn origin_from_git_config() {
    let config = "[core]\n\turl = nope\n[remote \"upstream\"]\n\turl = x\n\
                  [remote \"origin\"]\n\turl = git@host:a/b.git\n\
                  \tfetch = +refs/heads/*:refs/remotes/origin/*\n";
    assert_eq!(parse_origin(config).as_deref(), Some("git@host:a/b.git"));
    assert_eq!(parse_origin("[core]\n"), None);
  }

  #[test]
  fn origin_from_repository_and_worktree() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    std::fs::create_dir_all(repo.join(".git/worktrees/wt")).unwrap();
    std::fs::write(
      repo.join(".git/config"),
      "[remote \"origin\"]\n  url = https://example.org/r.git\n",
    )
    .unwrap();
    assert_eq!(
      origin_url(&repo).as_deref(),
      Some("https://example.org/r.git")
    );
    let wt = temp.path().join("wt");
    std::fs::create_dir_all(&wt).unwrap();
    let wt_git = repo.join(".git/worktrees/wt");
    std::fs::write(wt_git.join("commondir"), "../..\n").unwrap();
    std::fs::write(wt.join(".git"), format!("gitdir: {}\n", wt_git.display()))
      .unwrap();
    assert_eq!(
      origin_url(&wt).as_deref(),
      Some("https://example.org/r.git")
    );
    assert_eq!(origin_url(temp.path()), None);
  }

  #[test]
  fn names_and_keys() {
    let temp = tempfile::tempdir().unwrap();
    let p = ProjectRef::at(temp.path()).with_remote("git@h:me/thing.git");
    assert_eq!(project_name(&p), "thing");
    assert_eq!(project_key(&p), "git:h/me/thing");
    let local = ProjectRef::at(temp.path());
    assert!(project_key(&local).starts_with("path:"));
  }
}
