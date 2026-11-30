//! Deleting the stores of conversations that are gone: a conversation's
//! documents (`documents/conversations/<id>/`) and its archive
//! (`conversations/<id>.archive/`) go when its saved file
//! (`conversations/<id>.json`) does, whether chook deleted it
//! (`chook sessions rm`) or the user did by hand. Its passages in the
//! conversation history are swept by [`crate::context::history`].
//!
//! A store another process has open is left alone (it is in use, so its
//! conversation is not gone), and so is one being created; folders left
//! over from a creation or a removal that was cut short go after a day.

use std::path::Path;
use std::time::Duration;

use super::store::open_database;

/// Leftovers of a cut-short creation or removal older than this go.
const STALE: Duration = Duration::from_secs(86_400);

fn stale(p: &Path) -> bool {
  std::fs::metadata(p)
    .and_then(|m| m.modified())
    .ok()
    .and_then(|t| t.elapsed().ok())
    .is_some_and(|age| age > STALE)
}

/// Whether the database in `dir` is free: it opens, and nobody else has
/// it open (one that does not open is left for the user to look at).
fn free(dir: &Path) -> bool {
  open_database(dir, true, Duration::from_millis(50)).is_ok()
}

/// What a folder in a swept directory is.
pub enum Entry<'a> {
  /// The store of conversation `id`.
  Store(&'a str),
  /// Something else: left alone.
  Other,
}

/// Deletes the stores in `dir` whose conversation is not `saved`;
/// `entry` says which conversation a folder (by its name and path) is
/// the store of. Returns how many went.
pub fn sweep(
  dir: &Path,
  entry: &dyn for<'a> Fn(&'a str, &Path) -> Entry<'a>,
  saved: &dyn Fn(&str) -> bool,
) -> usize {
  let Ok(entries) = std::fs::read_dir(dir) else {
    return 0;
  };
  let mut removed = 0;
  for e in entries.flatten() {
    let path = e.path();
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
      continue;
    };
    if name.starts_with(".creating-") || name.starts_with(".removing-") {
      if stale(&path) {
        let _ = std::fs::remove_dir_all(&path);
      }
      continue;
    }
    let Entry::Store(id) = entry(name, &path) else {
      continue;
    };
    // Not while another process works with it.
    if !saved(id) && free(&path) && remove(&path).is_ok() {
      removed += 1;
    }
  }
  removed
}

/// Deletes a store's folder: renamed aside first, so a half-deleted
/// store is never opened.
pub fn remove(dir: &Path) -> anyhow::Result<()> {
  crate::memory::layers::remove(dir)
}

/// The conversation ids of the archives in the conversations folder
/// (`<id>.archive/`).
pub fn archive_entry<'a>(name: &'a str, path: &Path) -> Entry<'a> {
  match name.strip_suffix(".archive") {
    Some(id) if !id.is_empty() && path.is_dir() => Entry::Store(id),
    _ => Entry::Other,
  }
}

/// Deletes the archives of conversations whose file is gone (or not
/// `keep`); how many went.
pub fn archives(data_dir: &Path, keep: &dyn Fn(&str) -> bool) -> usize {
  let dir = data_dir.join("conversations");
  sweep(&dir, &archive_entry, &|id| {
    keep(id) || dir.join(format!("{id}.json")).exists()
  })
}
