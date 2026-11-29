//! Which chook processes run: every chook process of the user (sessions,
//! `chook serve`, the supervisor, helpers through their supervisor, the
//! desktop app) holds a shared lock on `running.lock` in the data folder
//! for as long as it runs. An update is put in place only by a process
//! that gets the exclusive lock, which the system grants only when no
//! other process holds the file. The system drops a process's lock when
//! the process ends, however it ends, so a crash leaves nothing behind
//! and a reused process number cannot be mistaken for a running chook.
//!
//! The file is in the user's own data folder: on a computer shared by
//! several people, each sees only their own chook processes. That is
//! enough because chook updates only installations that belong to the
//! user (per-user MSI, zip, AppImage); per-machine installations are left
//! to the administrator.

use std::fs::{File, OpenOptions, TryLockError};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// The lock file in `data_dir`.
pub fn path(data_dir: &Path) -> PathBuf {
  data_dir.join("running.lock")
}

fn open(data_dir: &Path) -> std::io::Result<File> {
  std::fs::create_dir_all(data_dir)?;
  OpenOptions::new()
    .read(true)
    .write(true)
    .create(true)
    .truncate(false)
    .open(path(data_dir))
}

/// The shared lock of this process, kept until it ends.
static HELD: OnceLock<File> = OnceLock::new();

/// Marks this process as a running chook for the rest of its life. Waits
/// up to `wait` while an update is being put in place (the exclusive
/// lock is held), then goes on without the mark. False when the mark
/// could not be set.
pub fn hold(data_dir: &Path, wait: Duration) -> bool {
  if HELD.get().is_some() {
    return true;
  }
  let Ok(file) = open(data_dir) else {
    return false;
  };
  let until = Instant::now() + wait;
  loop {
    match file.try_lock_shared() {
      Ok(()) => {
        let _ = HELD.set(file);
        return true;
      }
      Err(TryLockError::WouldBlock) if Instant::now() < until => {
        std::thread::sleep(Duration::from_millis(100));
      }
      Err(_) => return false,
    }
  }
}

/// The exclusive lock: no other chook process of the user runs while it
/// is held. Released when dropped.
pub struct Alone {
  _file: File,
}

/// The exclusive lock, when no other chook process holds the file; none
/// when one does. Must be taken before [`hold`] in the same process.
pub fn alone(data_dir: &Path) -> std::io::Result<Option<Alone>> {
  let file = open(data_dir)?;
  match file.try_lock() {
    Ok(()) => Ok(Some(Alone { _file: file })),
    Err(TryLockError::WouldBlock) => Ok(None),
    Err(TryLockError::Error(e)) => Err(e),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// One at a time: a child process started by another test copies this
  /// process's open files until it runs its program, and with them their
  /// locks, for a moment.
  static SERIAL: std::sync::Mutex<()> = std::sync::Mutex::new(());

  /// The exclusive lock, given a moment: other tests' child processes
  /// may hold a copy of a just closed file until they run their program.
  fn alone_soon(dir: &Path) -> Option<Alone> {
    let until = Instant::now() + Duration::from_secs(2);
    loop {
      match alone(dir).unwrap() {
        Some(a) => return Some(a),
        None if Instant::now() < until => {
          std::thread::sleep(Duration::from_millis(20));
        }
        None => return None,
      }
    }
  }

  #[test]
  fn exclusive_only_while_nobody_else_holds_it() {
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let a = alone_soon(dir.path());
    assert!(a.is_some());
    // While one holds it exclusively, a second cannot.
    assert!(alone(dir.path()).unwrap().is_none());
    drop(a);
    // A running chook (here: a second handle with a shared lock).
    let shared = open(dir.path()).unwrap();
    shared.try_lock_shared().unwrap();
    assert!(alone(dir.path()).unwrap().is_none());
    drop(shared);
    assert!(alone_soon(dir.path()).is_some());
  }

  #[test]
  fn a_process_that_ends_lets_go() {
    // A child process holds the shared lock; once it is gone, the lock
    // is free again without anybody cleaning up.
    let _one = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let lock = path(dir.path());
    std::fs::write(&lock, b"").unwrap();
    #[cfg(unix)]
    let mut child = std::process::Command::new("flock")
      .args(["-s", lock.to_str().unwrap(), "sleep", "1"])
      .spawn();
    #[cfg(not(unix))]
    let mut child: std::io::Result<std::process::Child> =
      Err(std::io::Error::other("no flock"));
    let Ok(child) = child.as_mut() else {
      // No flock(1) on this system: nothing to show.
      return;
    };
    let started = Instant::now();
    while alone(dir.path()).unwrap().is_some() {
      assert!(started.elapsed() < Duration::from_secs(5), "never locked");
      std::thread::sleep(Duration::from_millis(20));
    }
    child.wait().unwrap();
    assert!(alone_soon(dir.path()).is_some());
  }
}
