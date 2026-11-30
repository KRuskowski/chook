//! What helper workspaces take on disk, measured without holding up a
//! request: the supervisor answers from what it measured before, walks a
//! folder right away only while a short budget lasts, and leaves the rest
//! to a thread of its own (see [`Sizes::get`]). A workspace of a few
//! hundred megabytes on a slow disk takes seconds to walk; a list that
//! waits for it would hold up the helpers' tools behind it.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Local};

use crate::workspace::disk_usage_until;

/// How long a size counts as current for a workspace a helper works in
/// (it builds, so it grows), and for one that rests.
const LIVE_FRESH: Duration = Duration::from_secs(20);
const REST_FRESH: Duration = Duration::from_secs(10 * 60);

/// When the record last changed: a size measured before is out of date.
pub type Stamp = Option<DateTime<Local>>;

/// A workspace's size as far as it is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Size {
  /// Bytes, from the last time it was measured; `None` before that.
  pub bytes: Option<u64>,
  /// It is being measured; `bytes` is older or missing.
  pub pending: bool,
}

#[derive(Debug, Clone)]
struct Measured {
  bytes: u64,
  at: Instant,
  stamp: Stamp,
}

#[derive(Default)]
struct Inner {
  known: HashMap<String, Measured>,
  /// Waiting for the thread: name, folder, stamp.
  queue: Vec<(String, PathBuf, Stamp)>,
  /// The thread runs.
  busy: bool,
}

/// The sizes of the workspaces of one project.
#[derive(Clone, Default)]
pub struct Sizes {
  inner: Arc<Mutex<Inner>>,
}

impl Sizes {
  /// The size of workspace `name` in `folder`: a current one at once; else
  /// measured now if that ends before `deadline` (`None`: wait for it);
  /// else the last one known, `pending`, while a thread measures it.
  pub fn get(
    &self,
    name: &str,
    folder: &Path,
    stamp: Stamp,
    live: bool,
    deadline: Option<Instant>,
  ) -> Size {
    let fresh = if live { LIVE_FRESH } else { REST_FRESH };
    let last = self.lock().known.get(name).cloned();
    if let Some(m) = &last
      && m.stamp == stamp
      && m.at.elapsed() < fresh
    {
      return Size {
        bytes: Some(m.bytes),
        pending: false,
      };
    }
    if deadline.is_none_or(|d| Instant::now() < d)
      && let Some(bytes) = disk_usage_until(folder, deadline)
    {
      self.store(name, bytes, stamp);
      return Size {
        bytes: Some(bytes),
        pending: false,
      };
    }
    self.queue(name, folder, stamp);
    Size {
      bytes: last.map(|m| m.bytes),
      pending: true,
    }
  }

  /// The last size known of `name`, however old.
  pub fn last(&self, name: &str) -> Option<u64> {
    self.lock().known.get(name).map(|m| m.bytes)
  }

  /// Forgets `name` (its folder is gone).
  pub fn forget(&self, name: &str) {
    let mut inner = self.lock();
    inner.known.remove(name);
    inner.queue.retain(|(n, _, _)| n != name);
  }

  fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
    self.inner.lock().unwrap_or_else(|e| e.into_inner())
  }

  fn store(&self, name: &str, bytes: u64, stamp: Stamp) {
    self.lock().known.insert(
      name.to_string(),
      Measured {
        bytes,
        at: Instant::now(),
        stamp,
      },
    );
  }

  /// Puts `name` in the thread's queue (once), starting the thread when
  /// none runs.
  fn queue(&self, name: &str, folder: &Path, stamp: Stamp) {
    let start = {
      let mut inner = self.lock();
      if !inner.queue.iter().any(|(n, _, _)| n == name) {
        inner
          .queue
          .push((name.to_string(), folder.to_path_buf(), stamp));
      }
      !std::mem::replace(&mut inner.busy, true)
    };
    if start {
      let sizes = self.clone();
      std::thread::spawn(move || sizes.work());
    }
  }

  /// The thread: measures what is queued until nothing is.
  fn work(&self) {
    loop {
      let next = {
        let mut inner = self.lock();
        if inner.queue.is_empty() {
          inner.busy = false;
          return;
        }
        inner.queue.remove(0)
      };
      let (name, folder, stamp) = next;
      let bytes = disk_usage_until(&folder, None).unwrap_or(0);
      let mut inner = self.lock();
      // Forgotten meanwhile (dropped): not brought back.
      if folder.is_dir() {
        inner.known.insert(
          name,
          Measured {
            bytes,
            at: Instant::now(),
            stamp,
          },
        );
      }
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn folder(bytes: usize) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a"), vec![0u8; bytes]).unwrap();
    dir
  }

  #[test]
  fn sizes_come_at_once_within_the_budget_and_are_kept() {
    let dir = folder(1200);
    let sizes = Sizes::default();
    let soon = Some(Instant::now() + Duration::from_secs(60));
    let got = sizes.get("w", dir.path(), None, false, soon);
    assert_eq!(
      got,
      Size {
        bytes: Some(1200),
        pending: false
      }
    );
    // Kept: a file added later is not seen until the record changes.
    std::fs::write(dir.path().join("b"), vec![0u8; 300]).unwrap();
    let got = sizes.get("w", dir.path(), None, false, soon);
    assert_eq!(got.bytes, Some(1200));
    let changed = Some(Local::now());
    let got = sizes.get("w", dir.path(), changed, false, soon);
    assert_eq!(got.bytes, Some(1500));
    assert_eq!(sizes.last("w"), Some(1500));
    sizes.forget("w");
    assert_eq!(sizes.last("w"), None);
  }

  #[test]
  fn without_time_left_the_size_comes_later_from_a_thread() {
    let dir = folder(700);
    let sizes = Sizes::default();
    let past = Some(Instant::now() - Duration::from_secs(1));
    let got = sizes.get("w", dir.path(), None, false, past);
    assert_eq!(
      got,
      Size {
        bytes: None,
        pending: true
      }
    );
    let deadline = Instant::now() + Duration::from_secs(60);
    while sizes.last("w").is_none() {
      assert!(Instant::now() < deadline, "never measured");
      std::thread::sleep(Duration::from_millis(10));
    }
    let got = sizes.get("w", dir.path(), None, false, past);
    assert_eq!(
      got,
      Size {
        bytes: Some(700),
        pending: false
      }
    );
  }
}
