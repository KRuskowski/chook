//! Updates at the app's start. chook does the work: `chook update
//! --apply-staged` puts a release that chook downloaded and checked in
//! the background in place, if no other chook runs; the app then starts
//! its new self and ends. While the app runs it holds chook's mark of a
//! running chook (a shared lock on `running.lock` in chook's data
//! folder), so that no update is put in place under it.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// chook's data folder: `CHOOK_DATA_DIR`, else `<data dir>/chook`, as
/// chook itself finds it.
pub fn chook_data_dir() -> Option<PathBuf> {
  if let Some(dir) =
    std::env::var_os("CHOOK_DATA_DIR").filter(|d| !d.is_empty())
  {
    let dir = PathBuf::from(dir);
    if let Ok(rest) = dir.strip_prefix("~")
      && let Some(home) = dirs::home_dir()
    {
      return Some(home.join(rest));
    }
    return Some(dir);
  }
  dirs::data_dir().map(|d| d.join("chook"))
}

static HELD: std::sync::OnceLock<std::fs::File> = std::sync::OnceLock::new();

/// Marks the app as a running chook until it ends.
pub fn mark_running() {
  let Some(dir) = chook_data_dir() else { return };
  if std::fs::create_dir_all(&dir).is_err() {
    return;
  }
  let Ok(file) = std::fs::OpenOptions::new()
    .read(true)
    .write(true)
    .create(true)
    .truncate(false)
    .open(dir.join("running.lock"))
  else {
    return;
  };
  // Waits while an update is being put in place.
  for _ in 0..600 {
    match file.try_lock_shared() {
      Ok(()) => {
        let _ = HELD.set(file);
        return;
      }
      Err(std::fs::TryLockError::WouldBlock) => {
        std::thread::sleep(std::time::Duration::from_millis(100));
      }
      Err(_) => return,
    }
  }
}

/// The version `chook update --apply-staged` reports it installed.
pub fn installed(stdout: &str) -> Option<&str> {
  stdout
    .lines()
    .find_map(|l| l.trim().strip_prefix("updated "))
    .map(str::trim)
    .filter(|v| !v.is_empty())
}

/// Lets the chook next to the app put a downloaded update in place. When
/// it did, starts the new app with `args` and returns true: this one
/// should end.
pub fn apply_at_start(chook: &Path, args: &[OsString]) -> bool {
  // Decided before the update renames this program aside (Windows).
  let me = std::env::current_exe().ok();
  let mut cmd = Command::new(chook);
  cmd
    .args(["update", "--apply-staged"])
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::null());
  #[cfg(windows)]
  {
    use std::os::windows::process::CommandExt;
    // No console window flashing up for it.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    cmd.creation_flags(CREATE_NO_WINDOW);
  }
  let Ok(out) = cmd.output() else {
    return false;
  };
  let stdout = String::from_utf8_lossy(&out.stdout);
  if installed(&stdout).is_none() {
    return false;
  }
  // From an AppImage, its file holds the new version; else the program
  // file in the same place.
  let next = match std::env::var_os("APPIMAGE") {
    Some(file) if std::env::var_os("APPDIR").is_some() => {
      let mut c = Command::new(file);
      c.arg("--gui");
      c
    }
    _ => match me {
      Some(me) => Command::new(me),
      None => return false,
    },
  };
  let mut next = next;
  next.args(args);
  next.spawn().is_ok()
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn the_installed_version_is_read_from_chooks_answer() {
    assert_eq!(installed("updated 0.2.0\n"), Some("0.2.0"));
    assert_eq!(installed(""), None);
    assert_eq!(installed("chook 0.2.0 is out\n"), None);
  }
}
