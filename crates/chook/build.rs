//! Embeds the icon into chook.exe when building for Windows, and what
//! the build was made from (the commit, its date, the platform) into the
//! program for `chook --version`.
//!
//! The icon is cosmetic, so a missing resource compiler only prints a
//! warning: MSVC builds use rc.exe from the Windows SDK, MinGW builds the
//! compiler named by `RC_<target>` or `x86_64-w64-mingw32-windres`. The
//! release scripts set `RC_x86_64_pc_windows_gnu` to `llvm-windres`.

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
  build_info();
  println!("cargo:rerun-if-changed=../../packaging/windows/chook.rc");
  println!("cargo:rerun-if-changed=../../packaging/icons/chook.ico");
  if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
    return;
  }
  if let Err(e) = embed_resource::compile(
    "../../packaging/windows/chook.rc",
    embed_resource::NONE,
  )
  .manifest_optional()
  {
    println!("cargo:warning=chook.exe is built without its icon: {e}");
  }
}

/// Sets `CHOOK_BUILD_TARGET`, and `CHOOK_BUILD_COMMIT` and
/// `CHOOK_BUILD_DATE` when they are known: from the variables of the same
/// names (for builds from a source archive), else from git when this
/// crate's files are part of a git checkout. A build from crates.io has
/// no commit, and says so by having none.
fn build_info() {
  println!("cargo:rerun-if-env-changed=CHOOK_BUILD_COMMIT");
  println!("cargo:rerun-if-env-changed=CHOOK_BUILD_DATE");
  let target = std::env::var("TARGET").unwrap_or_default();
  println!("cargo:rustc-env=CHOOK_BUILD_TARGET={target}");
  let given = |name: &str| {
    std::env::var(name)
      .ok()
      .map(|v| v.trim().to_string())
      .filter(|v| !v.is_empty())
  };
  let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
  let (commit, date) = match given("CHOOK_BUILD_COMMIT") {
    Some(commit) => (Some(commit), given("CHOOK_BUILD_DATE")),
    None => from_git(&dir),
  };
  let version = env!("CARGO_PKG_VERSION");
  match &commit {
    Some(c) => {
      println!("cargo:rustc-env=CHOOK_BUILD_COMMIT={c}");
      println!("cargo:rustc-env=CHOOK_VERSION_TEXT={version} ({c})");
    }
    None => println!("cargo:rustc-env=CHOOK_VERSION_TEXT={version}"),
  }
  if let Some(d) = date {
    println!("cargo:rustc-env=CHOOK_BUILD_DATE={d}");
  }
}

/// `git ARGS` in `dir`: its first line, when it worked.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
  let out = Command::new("git")
    .args(args)
    .current_dir(dir)
    .output()
    .ok()?;
  if !out.status.success() {
    return None;
  }
  let text = String::from_utf8(out.stdout).ok()?;
  let line = text.lines().next()?.trim().to_string();
  (!line.is_empty()).then_some(line)
}

/// The commit and its date, when this crate is tracked in a git
/// checkout (not merely lying in some other repository's folder).
/// Builds again when the checkout moves to another commit.
fn from_git(dir: &Path) -> (Option<String>, Option<String>) {
  if git(dir, &["ls-files", "--error-unmatch", "build.rs"]).is_none() {
    return (None, None);
  }
  let Some(commit) = git(dir, &["rev-parse", "--short=7", "HEAD"]) else {
    return (None, None);
  };
  let date = git(dir, &["log", "-1", "--format=%cs", "HEAD"]);
  let mut watched = vec!["HEAD".to_string(), "packed-refs".to_string()];
  if let Some(branch) = git(dir, &["symbolic-ref", "-q", "HEAD"]) {
    watched.push(branch);
  }
  for name in watched {
    // Only files that exist: cargo runs this again at every build for
    // one that does not.
    if let Some(path) = git(dir, &["rev-parse", "--git-path", &name])
      && dir.join(&path).is_file()
    {
      println!("cargo:rerun-if-changed={}", dir.join(path).display());
    }
  }
  (Some(commit), date)
}
