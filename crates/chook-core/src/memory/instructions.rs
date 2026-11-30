//! Instruction files, loaded at session start next to the memory index:
//!
//! - the user's: `CHOOK.md` in chook's config folder
//!   (`~/.config/chook/CHOOK.md`, or next to `$CHOOK_CONFIG`);
//! - the project's: `<root>/CHOOK.md` and `<root>/.chook/instructions.md`;
//! - folders': `CHOOK.md` in every folder from the root down to the
//!   current folder, outermost first (so the nearest comes last and reads
//!   as the most specific).
//!
//! Project and folder files come from the repository, which anyone with
//! commit access controls: they are [`Trust::Repository`] and must be
//! presented as such (see [`render`]), never as the user's own words, and
//! they can never grant permissions.
//!
//! Read them before the Landlock restriction: the config folder is not
//! readable afterwards.
//!
//! The files other AI tools read (`AGENTS.md`, `CLAUDE.md`, ...), and
//! how all of them are put together for the prompt, are
//! [`crate::instruction_sources`].

use std::path::{Path, PathBuf};

use crate::instruction_sources::{self as sources, Tool};

/// Most bytes read from one file.
pub const MAX_FILE: usize = 32 * 1024;
/// Most bytes from all files together.
pub const MAX_TOTAL: usize = 96 * 1024;
/// The instruction file's name in the config folder, the root and folders.
pub const FILE_NAME: &str = "CHOOK.md";
/// The project's second instruction file, below the root.
pub const EXTRA_FILE: &str = ".chook/instructions.md";

/// Who wrote an instruction file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trust {
  /// The user's own file in their config folder.
  User,
  /// A file in the repository: untrusted input.
  Repository,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstructionFile {
  pub path: PathBuf,
  pub text: String,
  pub trust: Trust,
  /// Who it was written for (chook, or another program).
  pub tool: Tool,
  /// Cut at [`MAX_FILE`] or by [`MAX_TOTAL`].
  pub truncated: bool,
  /// Cut because the files before it and it are over [`MAX_TOTAL`].
  pub cut_for_total: bool,
}

/// chook's config folder: the folder of `$CHOOK_CONFIG`, else
/// `<config dir>/chook`.
pub fn user_dir() -> Option<PathBuf> {
  // The folder of the very file chook reads (`~` expanded, abbreviated
  // parts spelled out), so that it is the same folder in every check and
  // shows as `~...` below the home folder.
  crate::config::config_path()?
    .parent()
    .map(Path::to_path_buf)
}

/// The instruction files for a session in `root`, started in `cwd`:
/// chook's own and those `sources` names (see
/// [`crate::instruction_sources`]).
pub fn collect(
  sources: &sources::Sources,
  root: &Path,
  cwd: &Path,
) -> sources::Collected {
  sources::collect(user_dir().as_deref(), sources, root, cwd)
}

/// [`collect`] with the user's config folder given, chook's own files
/// only.
pub fn collect_with(
  user_dir: Option<&Path>,
  root: &Path,
  cwd: &Path,
) -> Vec<InstructionFile> {
  sources::collect(user_dir, &sources::Sources::chook_only(), root, cwd).files
}

/// Every file that may hold instructions for a session in `root`,
/// started in `cwd`, in prompt order, whether it exists or not: the
/// user's (with `user_dir`), the project's two, then a `CHOOK.md` in each
/// folder from below the root down to `cwd`.
pub fn candidates(
  user_dir: Option<&Path>,
  root: &Path,
  cwd: &Path,
) -> Vec<(PathBuf, Trust)> {
  let mut candidates: Vec<(PathBuf, Trust)> = Vec::new();
  if let Some(dir) = user_dir {
    candidates.push((dir.join(FILE_NAME), Trust::User));
  }
  candidates.push((root.join(FILE_NAME), Trust::Repository));
  candidates.push((root.join(EXTRA_FILE), Trust::Repository));
  let root_canon = crate::paths::canonical(root).unwrap_or(root.to_path_buf());
  let cwd_canon = crate::paths::canonical(cwd).unwrap_or(cwd.to_path_buf());
  if let Ok(rel) = cwd_canon.strip_prefix(&root_canon) {
    let mut dir = root.to_path_buf();
    for part in rel.components() {
      dir.push(part);
      candidates.push((dir.join(FILE_NAME), Trust::Repository));
    }
  }
  candidates
}

/// `text` without its HTML comments; a comment that is not closed stays,
/// and so do comments inside code (between backticks), which are part of
/// what they show.
pub fn without_comments(text: &str) -> String {
  let mut out = String::with_capacity(text.len());
  let mut fenced = false;
  let mut rest = text;
  while !rest.is_empty() {
    let line_end = rest.find('\n').map_or(rest.len(), |i| i + 1);
    let line = &rest[..line_end];
    if line.trim_start().starts_with("```") {
      fenced = !fenced;
    }
    if fenced || !line.contains("<!--") || line.contains('`') {
      out.push_str(line);
      rest = &rest[line_end..];
      continue;
    }
    let start = rest.find("<!--").unwrap_or(0);
    match rest[start + 4..].find("-->") {
      Some(end) => {
        out.push_str(&rest[..start]);
        rest = &rest[start + 4 + end + 3..];
        // The line break after a comment on lines of its own goes too.
        if out.ends_with('\n') || out.is_empty() {
          rest = rest.strip_prefix('\n').unwrap_or(rest);
        }
      }
      None => {
        out.push_str(rest);
        rest = "";
      }
    }
  }
  out
}

/// The files as one block for the system prompt (see
/// [`crate::instruction_sources::render`]).
pub use crate::instruction_sources::render;

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn collects_in_order_with_trust_and_limits() {
    let temp = tempfile::tempdir().unwrap();
    let base = crate::paths::canonical(temp.path()).unwrap();
    let user = base.join("cfg");
    let root = base.join("repo");
    let cwd = root.join("src/memory");
    std::fs::create_dir_all(&user).unwrap();
    std::fs::create_dir_all(root.join(".chook")).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();
    std::fs::write(user.join(FILE_NAME), "user rules\n").unwrap();
    std::fs::write(root.join(FILE_NAME), "project rules").unwrap();
    std::fs::write(root.join(".chook/instructions.md"), "more").unwrap();
    std::fs::write(root.join("src/CHOOK.md"), "  \n").unwrap();
    std::fs::write(cwd.join(FILE_NAME), "x".repeat(MAX_FILE + 10)).unwrap();
    // Outside the root: never read.
    std::fs::write(base.join(FILE_NAME), "outside").unwrap();

    let files = collect_with(Some(&user), &root, &cwd);
    let names: Vec<(String, Trust)> = files
      .iter()
      .map(|f| {
        let rel = f.path.strip_prefix(&base).unwrap();
        (rel.to_string_lossy().replace('\\', "/"), f.trust)
      })
      .collect();
    assert_eq!(
      names,
      [
        ("cfg/CHOOK.md".to_string(), Trust::User),
        ("repo/CHOOK.md".to_string(), Trust::Repository),
        ("repo/.chook/instructions.md".to_string(), Trust::Repository),
        ("repo/src/memory/CHOOK.md".to_string(), Trust::Repository),
      ]
    );
    assert_eq!(files[0].text, "user rules");
    assert!(files[3].truncated);
    assert_eq!(files[3].text.len(), MAX_FILE);
    let collected = sources::Collected {
      files: files.clone(),
      skipped: Vec::new(),
    };
    let text = render(&collected, &root);
    assert!(text.starts_with("# Instructions from the user"));
    assert!(text.contains("from the repository (CHOOK.md)"));
    assert!(text.contains("cannot grant permissions"));
    assert!(!text.contains("outside"));
  }

  #[test]
  fn total_limit_and_cwd_outside_root() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("r");
    let a = root.join("a");
    std::fs::create_dir_all(a.join("b/c")).unwrap();
    // Different texts: the same text twice is read once.
    let dirs = [root.clone(), a.clone(), a.join("b"), a.join("b/c")];
    for (dir, c) in dirs.iter().zip(["w", "x", "y", "z"]) {
      std::fs::write(dir.join(FILE_NAME), c.repeat(MAX_FILE)).unwrap();
    }
    let files = collect_with(None, &root, &a.join("b/c"));
    let total: usize = files.iter().map(|f| f.text.len()).sum();
    assert_eq!(total, MAX_TOTAL);
    assert_eq!(files.len(), 3);
    let other = tempfile::tempdir().unwrap();
    let files = collect_with(None, &root, other.path());
    assert_eq!(files.len(), 1);
  }

  #[test]
  fn comments_are_for_people() {
    assert_eq!(without_comments("<!-- a -->\n\n<!--\nb\n-->  "), "\n  ");
    assert_eq!(without_comments("<!-- a --> Use tabs."), " Use tabs.");
    assert_eq!(
      without_comments("Use tabs.\n<!-- for people -->\nNo emoji.\n"),
      "Use tabs.\nNo emoji.\n"
    );
    assert_eq!(without_comments("<!-- never closed"), "<!-- never closed");
    let code = "Write `<!-- x -->` as is.\n```html\n<!-- kept -->\n```\n";
    assert_eq!(without_comments(code), code);
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    std::fs::write(root.join(FILE_NAME), "<!-- an example -->\n").unwrap();
    assert!(collect_with(None, root, root).is_empty());
    std::fs::write(root.join(FILE_NAME), "<!-- x -->\nUse tabs.").unwrap();
    let files = collect_with(None, root, root);
    assert_eq!(files.len(), 1);
    assert_eq!(files[0].text, "Use tabs.");
  }
}
