//! Putting a checked release in place, per installation:
//!
//! - AppImage: the new file is written next to the old one and renamed
//!   over it (one step, nothing running from the old file notices). The
//!   old file stays as `.<name>.previous` until the new one has started
//!   once (`__update-selftest`), else it is put back.
//! - MSI for one user: `chook.exe` and `chook-gui.exe` are renamed aside
//!   (Windows allows that for running programs, not deleting), then the
//!   new MSI is run silently into the same folder. Renamed back when the
//!   installer fails; deleted at a later start.
//! - zip: the new programs are unpacked next to the old ones, the old
//!   ones renamed aside and the new ones renamed into their place; all
//!   put back when the new chook does not start.
//!
//! The caller must hold [`super::lock::alone`]: no other chook process of
//! the user runs.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::install::Install;
use super::stage::{self, Staged};
use super::verify::Trusted;

/// The hidden first argument the new program is started with once, to
/// show that it runs.
pub const SELFTEST_ARG: &str = "__update-selftest";

/// What the new program answers to [`SELFTEST_ARG`].
pub fn selftest_reply() -> String {
  format!("chook {}", super::current_version())
}

/// Starts `program` with [`SELFTEST_ARG`] and checks its answer.
fn selftest(program: &Path) -> Result<()> {
  let mut child = Command::new(program)
    .arg(SELFTEST_ARG)
    .env(super::ENV_OFF, "1")
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .with_context(|| {
      format!("the new chook does not start ({})", program.display())
    })?;
  let until = Instant::now() + Duration::from_secs(60);
  let status = loop {
    if let Some(s) = child.try_wait()? {
      break s;
    }
    if Instant::now() > until {
      let _ = child.kill();
      let _ = child.wait();
      bail!("the new chook did not answer within a minute");
    }
    std::thread::sleep(Duration::from_millis(50));
  };
  let mut out = String::new();
  if let Some(mut o) = child.stdout.take() {
    use std::io::Read;
    let _ = o.read_to_string(&mut out);
  }
  if !status.success() || !out.trim_start().starts_with("chook ") {
    let mut err = String::new();
    if let Some(mut e) = child.stderr.take() {
      use std::io::Read;
      let _ = e.read_to_string(&mut err);
    }
    bail!(
      "the new chook does not run ({status}){}",
      err
        .lines()
        .next()
        .map(|l| format!(": {l}"))
        .unwrap_or_default()
    );
  }
  Ok(())
}

/// The program to start after `install` was updated.
pub fn program(install: &Install) -> Option<PathBuf> {
  match install {
    Install::AppImage { file } => Some(file.clone()),
    Install::MsiUser { dir, .. } | Install::Zip { dir, .. } => {
      Some(dir.join(exe_name("chook")))
    }
    _ => None,
  }
}

fn exe_name(stem: &str) -> String {
  format!("{stem}{}", std::env::consts::EXE_SUFFIX)
}

/// Puts `staged` in place for `install`.
pub fn put_in_place(install: &Install, staged: &Staged) -> Result<()> {
  let file = staged
    .files
    .first()
    .map(|f| staged.file(f))
    .context("nothing downloaded")?;
  match install {
    Install::AppImage { file: target } => appimage(target, &file),
    Install::MsiUser { dir, .. } => msi(dir, &file, &staged.dir),
    Install::Zip { dir, gui } => zip(dir, *gui, &file, &staged.dir),
    other => bail!("chook cannot update {} by itself", other.describe()),
  }
}

fn appimage(target: &Path, new: &Path) -> Result<()> {
  let dir = target.parent().context("the AppImage has no folder")?;
  let name = target
    .file_name()
    .context("the AppImage has no name")?
    .to_string_lossy()
    .into_owned();
  let tmp = dir.join(format!(".{name}.new"));
  let previous = dir.join(format!(".{name}.previous"));
  let _ = std::fs::remove_file(&tmp);
  std::fs::copy(new, &tmp).with_context(|| {
    format!("cannot write {} (is the folder yours?)", tmp.display())
  })?;
  #[cfg(unix)]
  {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(target)
      .map(|m| m.permissions().mode())
      .unwrap_or(0o755)
      | 0o111;
    std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(mode))?;
  }
  std::fs::File::open(&tmp)?.sync_all()?;
  let _ = std::fs::remove_file(&previous);
  if std::fs::hard_link(target, &previous).is_err() {
    std::fs::copy(target, &previous).with_context(|| {
      format!("cannot keep the old AppImage as {}", previous.display())
    })?;
  }
  if let Err(e) = std::fs::rename(&tmp, target) {
    let _ = std::fs::remove_file(&tmp);
    let _ = std::fs::remove_file(&previous);
    return Err(e)
      .with_context(|| format!("cannot replace {}", target.display()));
  }
  if let Err(e) = selftest(target) {
    let back = std::fs::rename(&previous, target);
    return Err(e).context(match back {
      Ok(()) => "the old AppImage is back in place".to_string(),
      Err(b) => format!(
        "and the old AppImage could not be put back from {}: {b}",
        previous.display()
      ),
    });
  }
  let _ = std::fs::remove_file(&previous);
  Ok(())
}

/// Renames the programs `names` in `dir` aside; the pairs to rename back.
fn move_aside(dir: &Path, names: &[String]) -> Result<Vec<(PathBuf, PathBuf)>> {
  let mut moved = Vec::new();
  for name in names {
    let from = dir.join(name);
    if !from.exists() {
      continue;
    }
    let to = dir.join(format!("{name}.old-{}", std::process::id()));
    if let Err(e) = std::fs::rename(&from, &to) {
      restore(&moved);
      return Err(e)
        .with_context(|| format!("cannot move {} aside", from.display()));
    }
    moved.push((from, to));
  }
  Ok(moved)
}

fn restore(moved: &[(PathBuf, PathBuf)]) {
  for (orig, aside) in moved.iter().rev() {
    if orig.exists() {
      let _ = std::fs::remove_file(orig);
    }
    let _ = std::fs::rename(aside, orig);
  }
}

fn programs() -> Vec<String> {
  vec![exe_name("chook"), exe_name("chook-gui")]
}

fn system_program(name: &str) -> PathBuf {
  let root =
    std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
  PathBuf::from(root).join("System32").join(name)
}

fn msi(dir: &Path, package: &Path, work: &Path) -> Result<()> {
  let log = work.join("msiexec.log");
  let moved = move_aside(dir, &programs())?;
  let mut cmd = Command::new(system_program("msiexec.exe"));
  cmd
    .arg("/i")
    .arg(package)
    .args(["/qn", "/norestart", "/l*v"])
    .arg(&log);
  // msiexec reads PROPERTY="value" itself; the folder ends in a
  // backslash, which a quoted argument would turn into an escape.
  #[cfg(windows)]
  {
    use std::os::windows::process::CommandExt;
    cmd.raw_arg(format!("INSTALLDIR=\"{}\\\"", dir.display()));
  }
  let status = cmd.status().context("cannot start msiexec")?;
  // 3010: done, a restart would finish it (nothing should be in use).
  if !matches!(status.code(), Some(0) | Some(3010)) {
    restore(&moved);
    bail!(
      "the installer failed (msiexec exit code {}); its log is {}",
      status.code().unwrap_or(-1),
      log.display()
    );
  }
  selftest(&dir.join(exe_name("chook")))
}

fn zip(dir: &Path, gui: bool, archive: &Path, work: &Path) -> Result<()> {
  let unpacked = work.join("unpacked");
  let _ = std::fs::remove_dir_all(&unpacked);
  std::fs::create_dir_all(&unpacked)?;
  // tar.exe ships with Windows 10 and later and reads zip files.
  let status = Command::new(system_program("tar.exe"))
    .arg("-xf")
    .arg(archive)
    .arg("-C")
    .arg(&unpacked)
    .status()
    .context("cannot start tar.exe to unpack the zip")?;
  if !status.success() {
    bail!("cannot unpack {}", archive.display());
  }
  let mut names = vec![exe_name("chook")];
  if gui {
    names.push(exe_name("chook-gui"));
  }
  let mut new = Vec::new();
  for name in &names {
    let found = find(&unpacked, name, 2)
      .with_context(|| format!("the zip has no {name}"))?;
    super::verify::check_machine(&found)?;
    let next = dir.join(format!("{name}.new"));
    let _ = std::fs::remove_file(&next);
    std::fs::copy(&found, &next)
      .with_context(|| format!("cannot write {}", next.display()))?;
    new.push((next, dir.join(name)));
  }
  let moved = move_aside(dir, &names)?;
  for (next, target) in &new {
    if let Err(e) = std::fs::rename(next, target) {
      restore(&moved);
      return Err(e).context("cannot put the new programs in place");
    }
  }
  if let Err(e) = selftest(&dir.join(exe_name("chook"))) {
    restore(&moved);
    return Err(e).context("the old programs are back in place");
  }
  let _ = std::fs::remove_dir_all(&unpacked);
  Ok(())
}

fn find(dir: &Path, name: &str, depth: u32) -> Option<PathBuf> {
  let direct = dir.join(name);
  if direct.is_file() {
    return Some(direct);
  }
  if depth == 0 {
    return None;
  }
  std::fs::read_dir(dir)
    .ok()?
    .flatten()
    .filter(|e| e.path().is_dir())
    .find_map(|e| find(&e.path(), name, depth - 1))
}

/// Deletes what earlier updates left: programs renamed aside (once
/// nothing runs them any more) and an AppImage's previous file.
pub fn clean_up(install: &Install) {
  match install {
    Install::MsiUser { dir, .. } | Install::Zip { dir, .. } => {
      let Ok(entries) = std::fs::read_dir(dir) else {
        return;
      };
      for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        let old = programs().iter().any(|p| {
          name.starts_with(&format!("{p}.old-")) || name == format!("{p}.new")
        });
        if old {
          let _ = std::fs::remove_file(e.path());
        }
      }
    }
    Install::AppImage { file } => {
      if let (Some(dir), Some(name)) = (file.parent(), file.file_name()) {
        let name = name.to_string_lossy();
        let _ = std::fs::remove_file(dir.join(format!(".{name}.new")));
      }
    }
    _ => {}
  }
}

/// Runs `program` (the updated chook) with `args` in place of this one:
/// on Unix this process becomes it; on Windows it starts as a child in
/// the same console, this process ignores Ctrl+C (the child gets it) and
/// passes the child's exit code on.
pub fn run_new(
  program: &Path,
  args: &[std::ffi::OsString],
) -> std::process::ExitCode {
  let mut cmd = Command::new(program);
  cmd.args(args);
  #[cfg(unix)]
  {
    use std::os::unix::process::CommandExt;
    let e = cmd.exec();
    eprintln!("chook: cannot start the new version ({e}); start chook again");
    std::process::ExitCode::FAILURE
  }
  #[cfg(not(unix))]
  {
    #[cfg(windows)]
    unsafe {
      windows_sys::Win32::System::Console::SetConsoleCtrlHandler(None, 1);
    }
    match cmd.status() {
      Ok(s) => std::process::ExitCode::from(s.code().unwrap_or(1) as u8),
      Err(e) => {
        eprintln!(
          "chook: cannot start the new version ({e}); start chook again"
        );
        std::process::ExitCode::FAILURE
      }
    }
  }
}

/// A version whose installation failed, so that it is not tried at every
/// start (`chook update` tries again).
#[derive(Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Failed {
  pub version: String,
  pub error: String,
}

fn failed_path(data_dir: &Path) -> PathBuf {
  stage::updates_dir(data_dir).join("failed.json")
}

pub fn failed(data_dir: &Path) -> Option<Failed> {
  serde_json::from_str(&std::fs::read_to_string(failed_path(data_dir)).ok()?)
    .ok()
}

pub fn set_failed(data_dir: &Path, failed: Option<&Failed>) {
  match failed {
    Some(f) => {
      let _ = std::fs::create_dir_all(stage::updates_dir(data_dir));
      let _ = crate::scratch::atomic_write(
        &failed_path(data_dir),
        serde_json::to_string(f).unwrap_or_default().as_bytes(),
      );
    }
    None => {
      let _ = std::fs::remove_file(failed_path(data_dir));
    }
  }
}

/// What [`pending`] found.
#[derive(Debug)]
pub enum Pending {
  /// Nothing newer is downloaded, or it failed before.
  Nothing,
  /// A release, checked again, ready to be put in place.
  Ready(Staged),
  /// A download that does not pass the checks any more (removed).
  Refused(String),
}

/// The newest downloaded release that is newer than `current`, checked
/// again, unless putting it in place failed before.
pub fn pending(data_dir: &Path, current: &str, trusted: &Trusted) -> Pending {
  let Some(version) = stage::newest(data_dir, current) else {
    return Pending::Nothing;
  };
  if failed(data_dir).is_some_and(|f| f.version == version) {
    return Pending::Nothing;
  }
  match stage::load(data_dir, &version, trusted) {
    Ok(s) => Pending::Ready(s),
    Err(e) => {
      let _ =
        std::fs::remove_dir_all(stage::updates_dir(data_dir).join(&version));
      Pending::Refused(format!("{e:#}"))
    }
  }
}

#[cfg(all(test, unix))]
mod tests {
  use super::*;
  use crate::updates::stage::{self, Source};
  use crate::updates::verify::testing::Signer;

  /// A stand-in program that answers the self-test as `chook <word>`, or
  /// fails.
  fn script(word: &str, ok: bool) -> Vec<u8> {
    let code = if ok { 0 } else { 3 };
    format!("#!/bin/sh\necho \"chook {word}\"\nexit {code}\n").into_bytes()
  }

  async fn staged_appimage(
    payload: &[u8],
    data: &Path,
  ) -> (Install, Staged, PathBuf, tempfile::TempDir) {
    let signer = Signer::new();
    let trusted = Trusted::from_base64(&[&signer.public]).unwrap();
    let server = stage::testing::Server::start();
    let home = tempfile::tempdir().unwrap();
    let target = home.path().join("chook.AppImage");
    std::fs::write(&target, script("old", true)).unwrap();
    {
      use std::os::unix::fs::PermissionsExt;
      std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755))
        .unwrap();
    }
    let install = Install::AppImage {
      file: target.clone(),
    };
    let name = install.assets("0.2.0").remove(0);
    server.release(&signer, "0.2.0", "chook 0.2.0", &[(&name, payload)]);
    let source = Source::Feed(server.base.clone());
    let staged = stage_unchecked(&source, data, &trusted, &name).await;
    (install, staged, target, home)
  }

  /// Stages without the CPU check, which the shell-script stand-ins
  /// would not pass.
  async fn stage_unchecked(
    source: &Source,
    data: &Path,
    trusted: &Trusted,
    name: &str,
  ) -> Staged {
    let dir = stage::updates_dir(data).join("0.2.0");
    std::fs::create_dir_all(&dir).unwrap();
    let http = reqwest::Client::new();
    for f in ["SHA256SUMS", "SHA256SUMS.minisig", name] {
      let body = http
        .get(source.file_url("0.2.0", f))
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
      std::fs::write(dir.join(f), body).unwrap();
    }
    let sums = crate::updates::verify::verify_sums(
      trusted,
      &std::fs::read(dir.join("SHA256SUMS")).unwrap(),
      &std::fs::read_to_string(dir.join("SHA256SUMS.minisig")).unwrap(),
      "0.2.0",
    )
    .unwrap();
    Staged {
      version: "0.2.0".into(),
      dir,
      files: vec![name.to_string()],
      sums,
    }
  }

  #[tokio::test]
  async fn an_appimage_is_replaced_and_the_old_one_goes_once_the_new_runs() {
    let data = tempfile::tempdir().unwrap();
    let (install, staged, target, home) =
      staged_appimage(&script("new", true), data.path()).await;
    tokio::task::spawn_blocking(move || {
      put_in_place(&install, &staged).unwrap();
      assert!(
        std::fs::read_to_string(&target)
          .unwrap()
          .contains("chook new")
      );
      let left: Vec<_> = std::fs::read_dir(home.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
      assert_eq!(left, ["chook.AppImage"], "{left:?}");
    })
    .await
    .unwrap();
  }

  #[tokio::test]
  async fn an_appimage_that_does_not_run_is_rolled_back() {
    let data = tempfile::tempdir().unwrap();
    let (install, staged, target, home) =
      staged_appimage(&script("broken", false), data.path()).await;
    tokio::task::spawn_blocking(move || {
      let e = format!("{:#}", put_in_place(&install, &staged).unwrap_err());
      assert!(e.contains("old AppImage is back"), "{e}");
      assert!(
        std::fs::read_to_string(&target)
          .unwrap()
          .contains("chook old")
      );
      let left: Vec<_> = std::fs::read_dir(home.path())
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
      assert_eq!(left, ["chook.AppImage"], "{left:?}");
    })
    .await
    .unwrap();
  }

  #[test]
  fn a_failed_version_is_not_tried_again_at_every_start() {
    let data = tempfile::tempdir().unwrap();
    let dir = stage::updates_dir(data.path()).join("0.2.0");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
      dir.join("staged.json"),
      r#"{"version":"0.2.0","files":[]}"#,
    )
    .unwrap();
    let signer = Signer::new();
    let trusted = Trusted::from_base64(&[&signer.public]).unwrap();
    // Unsigned: refused and removed.
    assert!(matches!(
      pending(data.path(), "0.1.0", &trusted),
      Pending::Refused(_)
    ));
    assert!(!dir.exists());
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
      dir.join("staged.json"),
      r#"{"version":"0.2.0","files":[]}"#,
    )
    .unwrap();
    set_failed(
      data.path(),
      Some(&Failed {
        version: "0.2.0".into(),
        error: "x".into(),
      }),
    );
    assert!(matches!(
      pending(data.path(), "0.1.0", &trusted),
      Pending::Nothing
    ));
    // An older download is never pending (no downgrades).
    assert!(matches!(
      pending(data.path(), "0.3.0", &trusted),
      Pending::Nothing
    ));
  }
}
