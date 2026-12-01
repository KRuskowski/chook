//! Embeds the icon into chook-gui.exe when building for Windows, the same
//! way crates/chook/build.rs does for chook.exe, and what the build was
//! made from (the commit, its date, the platform, gloomy's version) for
//! the app's About.
//!
//! The icon is cosmetic, so a missing resource compiler only prints a
//! warning: MSVC builds use rc.exe from the Windows SDK, MinGW builds the
//! compiler named by `RC_<target>` or `x86_64-w64-mingw32-windres`. The
//! release scripts set `RC_x86_64_pc_windows_gnu` to `llvm-windres`.

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
  build_info();
  println!("cargo:rerun-if-changed=../packaging/windows/chook-gui.rc");
  println!("cargo:rerun-if-changed=../packaging/icons/chook.ico");
  if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
    return;
  }
  if let Err(e) = embed_resource::compile(
    "../packaging/windows/chook-gui.rc",
    embed_resource::NONE,
  )
  .manifest_optional()
  {
    println!("cargo:warning=chook-gui.exe is built without its icon: {e}");
  }
}

/// Sets `CHOOK_BUILD_TARGET`, `CHOOK_GLOOMY_VERSION` (from Cargo.lock),
/// and `CHOOK_BUILD_COMMIT` and `CHOOK_BUILD_DATE` when they are known:
/// from the variables of the same names (for builds from a source
/// archive), else from git when this crate's files are part of a git
/// checkout. Each one that is unknown is left unset.
fn build_info() {
  println!("cargo:rerun-if-env-changed=CHOOK_BUILD_COMMIT");
  println!("cargo:rerun-if-env-changed=CHOOK_BUILD_DATE");
  println!("cargo:rerun-if-changed=Cargo.lock");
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
  if let Some(c) = commit {
    println!("cargo:rustc-env=CHOOK_BUILD_COMMIT={c}");
  }
  if let Some(d) = date {
    println!("cargo:rustc-env=CHOOK_BUILD_DATE={d}");
  }
  let lock = std::fs::read_to_string(dir.join("Cargo.lock"));
  if let Some(v) = lock.ok().and_then(|l| locked_version(&l, "gloomy-core")) {
    println!("cargo:rustc-env=CHOOK_GLOOMY_VERSION={v}");
  }
}

/// The version of package `name` in the text of a Cargo.lock.
fn locked_version(lock: &str, name: &str) -> Option<String> {
  let want = format!("name = \"{name}\"");
  let mut lines = lock.lines();
  while let Some(line) = lines.next() {
    if line.trim() == want {
      let next = lines.next()?.trim();
      let v = next.strip_prefix("version = \"")?.strip_suffix('"')?;
      return Some(v.to_string());
    }
  }
  None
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
