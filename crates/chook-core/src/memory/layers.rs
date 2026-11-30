//! The memory on disk: one muninn database per knowledge layer instance.
//!
//! ```text
//! <memory>/
//!   global/                   the global layer
//!   projects/<name>-<id>/     one per project
//!   workspaces/<name>-<id>/   one per helper workspace
//!   agents/<name>-<id>/       one per agent of a project (main, helpers)
//!   models/                   the local embedding model (see embed.rs)
//!   layers.lock               taken while a layer is created
//!   layers.wait               held (shared) by those waiting for it
//! ```
//!
//! Every layer folder holds a muninn database (`LOCK`, `LOCK.turn`,
//! `collections/`) plus two files of chook's: `layer.json`, the layer's
//! identity (id, kind, key, name, folder, remote, its projects), written
//! atomically by whoever may write the layer, and `readers.wait` (see
//! below).
//!
//! # Several processes
//!
//! muninn opens a database in one process at a time for writing, or in
//! any number of processes read-only. chook therefore opens a layer only
//! for the moment it needs it ([`Opened`]: one read scope or one write
//! transaction) and closes it again, so the main session, helper processes
//! and `chook --memory` take turns, each seeing everything the others
//! wrote before. A process that may not write a layer opens it
//! read-only, which also works where Landlock gives it only read access.
//!
//! Turns are fair both ways. muninn's lock wait
//! ([`muninn::Options::lock_timeout`]) lets a writer that waits for
//! readers to finish go ahead of readers that arrive after it, so a
//! steady stream of readers cannot keep it out. The other way round is
//! chook's: a writer that writes again and again (one transaction per
//! fact) would get the lock back the moment it let go, before a waiting
//! reader looks again, and keep that reader out for as long as it writes.
//! So a reader that has to wait holds [`READERS_FILE`] locked (shared)
//! while it does, and a writer about to open the layer first lets such
//! readers in (for at most [`YIELD_LIMIT`]), then waits its turn. Several
//! layers are always locked in the same order (by folder), so two
//! processes never wait for each other in a circle. Every wait gives up
//! after [`BUSY_TIMEOUT`].
//!
//! Creating a layer takes [`CREATE_LOCK`], for longer: the new database
//! flushes some twenty files and folders, which on a busy disk takes
//! seconds. Waiting for it is fair the same way ([`CREATE_WAIT`]: a
//! helper that creates its two layers one after the other lets a session
//! that waits go in between), and gives up after [`CREATE_TIMEOUT`].

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use super::store::{RegionId, RegionRow};
use super::types::RegionKind;

/// How long a process waits for another one's turn.
pub const BUSY_TIMEOUT: Duration = Duration::from_secs(10);
/// The identity of a layer, in its folder.
pub const LAYER_FILE: &str = "layer.json";
/// Held locked (shared) by readers of a layer that wait for a writer, in
/// its folder (see the module docs).
pub const READERS_FILE: &str = "readers.wait";
/// Longest a writer lets waiting readers go first.
pub const YIELD_LIMIT: Duration = Duration::from_secs(2);
/// Serializes the creation of layers.
pub const CREATE_LOCK: &str = "layers.lock";
/// Held locked (shared) by those waiting for [`CREATE_LOCK`].
pub const CREATE_WAIT: &str = "layers.wait";
/// How long a process waits for others to finish creating layers.
pub const CREATE_TIMEOUT: Duration = Duration::from_secs(60);
/// The collection of a layer's facts and links.
pub const RECORDS: &str = "records";
/// The id of the global layer.
pub const GLOBAL_ID: RegionId = 1;
/// The version of this layout, shown by `--memory stats`.
pub const LAYOUT_VERSION: i64 = 1;

/// `layer.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LayerMeta {
  pub id: RegionId,
  pub kind: String,
  pub key: String,
  pub name: String,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub path: Option<String>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub remote: Option<String>,
  pub created_at: i64,
  /// A workspace's projects.
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub projects: Vec<RegionId>,
}

impl LayerMeta {
  pub fn from_row(row: &RegionRow, projects: Vec<RegionId>) -> LayerMeta {
    LayerMeta {
      id: row.id,
      kind: row.kind.as_str().to_string(),
      key: row.key.clone(),
      name: row.name.clone(),
      path: row.path.clone(),
      remote: row.remote.clone(),
      created_at: row.created_at,
      projects,
    }
  }

  pub fn row(&self) -> Result<RegionRow> {
    Ok(RegionRow {
      id: self.id,
      kind: RegionKind::parse(&self.kind)?,
      key: self.key.clone(),
      name: self.name.clone(),
      path: self.path.clone(),
      remote: self.remote.clone(),
      created_at: self.created_at,
    })
  }
}

/// A layer as found on disk.
#[derive(Debug, Clone)]
pub struct LayerInfo {
  pub meta: LayerMeta,
  pub dir: PathBuf,
}

/// The folder that holds the layers of one kind.
fn kind_dir(memory: &Path, kind: RegionKind) -> PathBuf {
  match kind {
    RegionKind::Global => memory.to_path_buf(),
    RegionKind::Project => memory.join("projects"),
    RegionKind::Workspace => memory.join("workspaces"),
    RegionKind::Agent => memory.join("agents"),
  }
}

/// Every layer in `memory` with a readable `layer.json`, by id.
pub fn scan(memory: &Path) -> Result<Vec<LayerInfo>> {
  let mut out = Vec::new();
  let global = memory.join("global");
  if let Some(info) = read_info(&global)? {
    out.push(info);
  }
  for kind in [
    RegionKind::Project,
    RegionKind::Workspace,
    RegionKind::Agent,
  ] {
    let dir = kind_dir(memory, kind);
    let entries = match std::fs::read_dir(&dir) {
      Ok(e) => e,
      Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
      Err(e) => {
        return Err(e)
          .with_context(|| format!("cannot read {}", dir.display()));
      }
    };
    for e in entries {
      let path = e?.path();
      let hidden = path
        .file_name()
        .and_then(|n| n.to_str())
        .is_none_or(|n| n.starts_with('.'));
      if hidden || !path.is_dir() {
        continue;
      }
      if let Some(info) = read_info(&path)? {
        out.push(info);
      }
    }
  }
  out.sort_by_key(|i| i.meta.id);
  Ok(out)
}

fn read_info(dir: &Path) -> Result<Option<LayerInfo>> {
  let text = match std::fs::read_to_string(dir.join(LAYER_FILE)) {
    Ok(t) => t,
    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
    Err(e) => {
      return Err(e).with_context(|| format!("cannot read {}", dir.display()));
    }
  };
  let meta: LayerMeta = serde_json::from_str(&text).with_context(|| {
    format!("{} is damaged", dir.join(LAYER_FILE).display())
  })?;
  Ok(Some(LayerInfo {
    meta,
    dir: dir.to_path_buf(),
  }))
}

/// Writes `layer.json` atomically.
pub fn write_meta(dir: &Path, meta: &LayerMeta) -> Result<()> {
  let text = serde_json::to_string_pretty(meta)? + "\n";
  let path = dir.join(LAYER_FILE);
  crate::scratch::atomic_write(&path, text.as_bytes())
    .with_context(|| format!("cannot write {}", path.display()))
}

/// A folder name: the layer's name made safe, and its id.
fn folder_name(meta: &LayerMeta) -> String {
  let mut slug: String = meta
    .name
    .chars()
    .map(|c| {
      if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
        c.to_ascii_lowercase()
      } else {
        '-'
      }
    })
    .take(40)
    .collect();
  slug = slug.trim_matches('-').to_string();
  if slug.is_empty() {
    slug = meta.kind.clone();
  }
  format!("{slug}-{:x}", meta.id)
}

/// Creates the memory folder, private to the user.
pub fn create_private_dir(dir: &Path) -> Result<()> {
  if dir.is_dir() {
    return Ok(());
  }
  std::fs::create_dir_all(dir)
    .with_context(|| format!("cannot create {}", dir.display()))?;
  make_private(dir);
  Ok(())
}

/// The memory holds personal notes: only the user may read it.
pub fn make_private(dir: &Path) {
  #[cfg(unix)]
  {
    use std::os::unix::fs::PermissionsExt;
    let _ =
      std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700));
  }
  #[cfg(not(unix))]
  let _ = dir;
}

/// Runs `f` holding the creation lock of `memory`.
pub fn with_create_lock<T>(
  memory: &Path,
  f: impl FnOnce() -> Result<T>,
) -> Result<T> {
  create_private_dir(memory)?;
  let path = memory.join(CREATE_LOCK);
  let file = std::fs::OpenOptions::new()
    .read(true)
    .write(true)
    .create(true)
    .truncate(false)
    .open(&path)
    .with_context(|| format!("cannot open {}", path.display()))?;
  let turns = memory.join(CREATE_WAIT);
  let deadline = Instant::now() + CREATE_TIMEOUT;
  let_waiting_go_first(&turns, deadline);
  let mut waiting = None;
  let mut wait = Backoff::new();
  loop {
    match file.try_lock() {
      Ok(()) => break,
      Err(std::fs::TryLockError::WouldBlock) if Instant::now() < deadline => {
        waiting.get_or_insert_with(|| Waiting::mark(&turns));
        wait.sleep();
      }
      Err(std::fs::TryLockError::WouldBlock) => {
        bail!("the memory is busy: another chook keeps creating a layer")
      }
      Err(std::fs::TryLockError::Error(e)) => return Err(e.into()),
    }
  }
  drop(waiting);
  let out = f();
  let _ = file.unlock();
  out
}

/// Creates a layer: its folder, `layer.json` and the database with its
/// collections, built under a temporary name and renamed, so a
/// half-made layer is never seen. Call it holding
/// [`with_create_lock`].
pub fn create(
  memory: &Path,
  kind: RegionKind,
  meta: &LayerMeta,
  vectors: Option<&super::store::VectorModel>,
) -> Result<LayerInfo> {
  let parent = kind_dir(memory, kind);
  create_private_dir(&parent)?;
  let target = match kind {
    RegionKind::Global => memory.join("global"),
    _ => parent.join(folder_name(meta)),
  };
  let tmp = parent.join(format!(".creating-{:x}", meta.id));
  let _ = std::fs::remove_dir_all(&tmp);
  std::fs::create_dir_all(&tmp)
    .with_context(|| format!("cannot create {}", tmp.display()))?;
  make_private(&tmp);
  {
    let db = muninn::Database::open(&tmp, options())
      .with_context(|| format!("cannot create {}", tmp.display()))?;
    db.create_collection(RECORDS, records_schema())?;
    if let Some(model) = vectors {
      db.create_collection(&vector_collection(model), vector_schema(model))?;
    }
  }
  write_meta(&tmp, meta)?;
  std::fs::rename(&tmp, &target).with_context(|| {
    format!("cannot move {} to {}", tmp.display(), target.display())
  })?;
  Ok(LayerInfo {
    meta: meta.clone(),
    dir: target,
  })
}

/// Deletes a layer's folder (when its workspace is dropped), first
/// renaming it aside, so a half-deleted layer is never opened.
pub fn remove(dir: &Path) -> Result<()> {
  let Some(parent) = dir.parent() else {
    bail!("cannot remove {}", dir.display());
  };
  let name = dir.file_name().map(|n| n.to_string_lossy().into_owned());
  let aside = parent.join(format!(".removing-{}", name.unwrap_or_default()));
  let _ = std::fs::remove_dir_all(&aside);
  std::fs::rename(dir, &aside)
    .with_context(|| format!("cannot remove {}", dir.display()))?;
  std::fs::remove_dir_all(&aside)
    .with_context(|| format!("cannot remove {}", aside.display()))?;
  Ok(())
}

/// The muninn options for a layer: every write on disk before it returns.
pub fn options() -> muninn::Options {
  muninn::Options::default()
}

/// The schema of a layer's facts and links: the text fields recall
/// searches, and the payload fields filters use.
pub fn records_schema() -> muninn::Schema {
  use muninn::FieldSpec;
  muninn::Schema::text(["name", "description", "body"])
    .analyzer(muninn::AnalyzerConfig::default().fold_diacritics(true))
    .filterable(FieldSpec::keyword("t"))
    .filterable(FieldSpec::keyword("kind"))
    .filterable(FieldSpec::integer("importance"))
    .filterable(FieldSpec::boolean("superseded"))
    .filterable(FieldSpec::keyword("paths"))
    .filterable(FieldSpec::keyword("tags"))
    .filterable(FieldSpec::integer("created"))
    .filterable(FieldSpec::integer("updated"))
    .filterable(FieldSpec::keyword("trigger"))
    .filterable(FieldSpec::keyword("state"))
}

/// The collection that holds the vectors of one model.
pub fn vector_collection(model: &super::store::VectorModel) -> String {
  format!(
    "vec-{:016x}",
    super::store::text_hash(&format!("{}\n{}", model.key, model.dims))
  )
}

/// Cosine similarity over exact vectors: a memory is small enough that a
/// scan beats any index.
pub fn vector_schema(model: &super::store::VectorModel) -> muninn::Schema {
  muninn::Schema::vector(muninn::VectorField::flat(
    model.dims,
    muninn::Metric::Cosine,
  ))
}

/// Growing pauses between tries, up to 20 ms.
pub struct Backoff(u32);

impl Backoff {
  pub fn new() -> Backoff {
    Backoff(0)
  }

  pub fn sleep(&mut self) {
    let ms = [1, 1, 2, 2, 5, 5, 10, 10, 20][(self.0 as usize).min(8)];
    self.0 += 1;
    std::thread::sleep(Duration::from_millis(ms));
  }
}

impl Default for Backoff {
  fn default() -> Self {
    Backoff::new()
  }
}

fn would_block(e: &muninn::Error) -> bool {
  matches!(e, muninn::Error::Io(io)
    if io.kind() == std::io::ErrorKind::WouldBlock)
}

/// A layer's database, open for one scope.
pub struct Opened {
  pub db: muninn::Database,
  pub records: muninn::Collection,
  pub write: bool,
}

/// Opens the database in `dir`, for writing or read-only, waiting for its
/// turn (see the module docs) until `deadline`.
pub fn open(dir: &Path, write: bool, deadline: Instant) -> Result<Opened> {
  let opened = if write {
    let_waiting_go_first(&dir.join(READERS_FILE), deadline);
    open_db(dir, true, deadline)
  } else {
    // At once if no writer has it; otherwise as a reader that waits.
    match open_db(dir, false, Instant::now()) {
      Err(e) if would_block(&e) => {
        let _waiting = Waiting::mark(&dir.join(READERS_FILE));
        open_db(dir, false, deadline)
      }
      other => other,
    }
  };
  let db = match opened {
    Ok(db) => db,
    Err(e) if would_block(&e) => bail!(
      "the memory is busy: another chook process has {} open for longer \
       than {} s",
      dir.display(),
      BUSY_TIMEOUT.as_secs()
    ),
    Err(e) => {
      return Err(anyhow!(e))
        .with_context(|| format!("cannot open {}", dir.display()));
    }
  };
  let records = db
    .collection(RECORDS)
    .with_context(|| format!("{} has no records", dir.display()))?;
  Ok(Opened { db, records, write })
}

fn open_db(
  dir: &Path,
  write: bool,
  deadline: Instant,
) -> std::result::Result<muninn::Database, muninn::Error> {
  // At least a moment: a child process just started may still hold a
  // copy of the lock (see muninn::Options::lock_timeout).
  let wait = deadline
    .saturating_duration_since(Instant::now())
    .max(Duration::from_millis(50));
  let options = options().lock_timeout(wait);
  if write {
    muninn::Database::open(dir, options)
  } else {
    muninn::Database::open_read_only(dir, options)
  }
}

/// A mark that this process waits for a lock: the file at `path` (see
/// [`READERS_FILE`], [`CREATE_WAIT`]) locked shared, until dropped.
struct Waiting(Option<std::fs::File>);

impl Waiting {
  /// Marks a waiter. Without the file, and where it cannot be created (a
  /// layer this process may only read, under the sandbox), it waits
  /// unmarked, as with plain locks.
  fn mark(path: &Path) -> Waiting {
    let file = std::fs::File::open(path).ok().or_else(|| {
      std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .ok()
    });
    let Some(file) = file else {
      return Waiting(None);
    };
    // Someone about to take the lock holds it only for the moment it
    // looks.
    let until = Instant::now() + Duration::from_millis(200);
    let mut wait = Backoff::new();
    loop {
      match file.try_lock_shared() {
        Ok(()) => return Waiting(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) if Instant::now() < until => {
          wait.sleep();
        }
        Err(_) => return Waiting(None),
      }
    }
  }
}

impl Drop for Waiting {
  fn drop(&mut self) {
    if let Some(f) = &self.0 {
      let _ = f.unlock();
    }
  }
}

/// Before taking a lock again: while others wait for it (see
/// [`Waiting`], marked at `path`), pauses (at most [`YIELD_LIMIT`],
/// never past `deadline`), so they get it first.
fn let_waiting_go_first(path: &Path, deadline: Instant) {
  let Ok(file) = std::fs::OpenOptions::new()
    .read(true)
    .write(true)
    .create(true)
    .truncate(false)
    .open(path)
  else {
    return;
  };
  let until = deadline.min(Instant::now() + YIELD_LIMIT);
  let mut wait = Backoff::new();
  loop {
    match file.try_lock() {
      Ok(()) => {
        let _ = file.unlock();
        return;
      }
      Err(std::fs::TryLockError::WouldBlock) if Instant::now() < until => {
        wait.sleep();
      }
      Err(_) => return,
    }
  }
}
