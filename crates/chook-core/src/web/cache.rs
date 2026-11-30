//! Pages fetched before, on disk: their text as chook made it, with the
//! validators the server sent (`ETag`, `Last-Modified`), so that a page
//! fetched again is either not fetched at all (within [`FRESH`]) or asked
//! for with a conditional request that the server answers with `304 Not
//! Modified` when it did not change.
//!
//! The cache lives in `web/` in chook's data folder, one JSON file per
//! address (named by its SHA-256), at most [`MAX_TOTAL`] bytes in all: the
//! oldest go first. Nothing in it leaves the computer.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// The folder in chook's data folder.
pub const DIR_NAME: &str = "web";
/// A page this young is used without asking the server.
pub const FRESH: Duration = Duration::from_secs(10 * 60);
/// A page this old is fetched again in full.
pub const MAX_AGE: Duration = Duration::from_secs(7 * 24 * 3600);
/// Most bytes of all entries together.
pub const MAX_TOTAL: u64 = 64 * 1024 * 1024;

/// What a page became.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
  Html,
  Markdown,
  Text,
  Json,
  Pdf,
}

/// A cached page.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
  /// The address asked for.
  pub url: String,
  /// Where it led, after redirects.
  pub final_url: String,
  pub kind: Kind,
  #[serde(default)]
  pub title: Option<String>,
  /// The text kept (Markdown for HTML); for a PDF its pages.
  #[serde(default)]
  pub text: String,
  #[serde(default)]
  pub pages: Vec<String>,
  #[serde(default)]
  pub bookmarks: Vec<(u8, String, u32)>,
  /// Bytes the server sent.
  pub bytes: u64,
  /// The server's answer was cut at the limit.
  #[serde(default)]
  pub truncated: bool,
  #[serde(default)]
  pub etag: Option<String>,
  #[serde(default)]
  pub last_modified: Option<String>,
  pub content_type: String,
  /// Seconds since 1970 when it was fetched (or confirmed unchanged).
  pub fetched: u64,
}

impl Entry {
  pub fn age(&self) -> Duration {
    let now = now_secs();
    Duration::from_secs(now.saturating_sub(self.fetched))
  }
}

pub fn now_secs() -> u64 {
  SystemTime::now()
    .duration_since(SystemTime::UNIX_EPOCH)
    .map_or(0, |d| d.as_secs())
}

/// The cache in a folder.
#[derive(Debug, Clone)]
pub struct Cache {
  dir: PathBuf,
}

impl Cache {
  pub fn in_data_dir(data_dir: &Path) -> Cache {
    Cache {
      dir: data_dir.join(DIR_NAME),
    }
  }

  pub fn at(dir: &Path) -> Cache {
    Cache {
      dir: dir.to_path_buf(),
    }
  }

  pub fn dir(&self) -> &Path {
    &self.dir
  }

  fn file(&self, url: &str) -> PathBuf {
    let hash: String = Sha256::digest(url.as_bytes())
      .iter()
      .take(16)
      .map(|b| format!("{b:02x}"))
      .collect();
    self.dir.join(format!("{hash}.json"))
  }

  /// The entry for `url`, unless it is missing, damaged or too old.
  pub fn get(&self, url: &str) -> Option<Entry> {
    let text = std::fs::read_to_string(self.file(url)).ok()?;
    let entry: Entry = serde_json::from_str(&text).ok()?;
    (entry.url == url && entry.age() < MAX_AGE).then_some(entry)
  }

  /// Keeps `entry`, then makes room.
  pub fn put(&self, entry: &Entry) -> std::io::Result<()> {
    std::fs::create_dir_all(&self.dir)?;
    let file = self.file(&entry.url);
    // Not flushed to disk: an entry lost to a power loss only means
    // fetching the page again.
    crate::scratch::AtomicWrite::new(&file)
      .durable(false)
      .write(&serde_json::to_vec(entry)?)?;
    self.prune(MAX_TOTAL);
    Ok(())
  }

  /// Marks `url`'s entry as confirmed now (a `304`).
  pub fn touch(&self, entry: &Entry) -> std::io::Result<Entry> {
    let mut e = entry.clone();
    e.fetched = now_secs();
    self.put(&e)?;
    Ok(e)
  }

  /// Deletes the oldest entries until the rest take at most `max` bytes,
  /// and every entry older than [`MAX_AGE`].
  pub fn prune(&self, max: u64) {
    let Ok(read) = std::fs::read_dir(&self.dir) else {
      return;
    };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = read
      .flatten()
      .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
      .filter_map(|e| {
        let m = e.metadata().ok()?;
        Some((m.modified().ok()?, m.len(), e.path()))
      })
      .collect();
    files.sort();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    let now = SystemTime::now();
    for (modified, len, path) in files {
      let old = now.duration_since(modified).unwrap_or_default() > MAX_AGE;
      if total <= max && !old {
        continue;
      }
      if std::fs::remove_file(&path).is_ok() {
        total = total.saturating_sub(len);
      }
    }
  }

  /// Deletes every entry; how many there were.
  pub fn clear(&self) -> usize {
    let Ok(read) = std::fs::read_dir(&self.dir) else {
      return 0;
    };
    read
      .flatten()
      .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
      .filter(|e| std::fs::remove_file(e.path()).is_ok())
      .count()
  }
}
