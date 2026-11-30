//! Temporary files: one private folder per process, removed when it ends.
//!
//! Everything chook keeps only for a moment (the text the editor of
//! Ctrl+G opens, a screenshot on its way in, Neovim's colour export, and
//! later the output of commands or a download) goes into a folder of this
//! process's own, never into the shared system temporary folder:
//!
//! - Linux: `$XDG_RUNTIME_DIR/chook/<id>/` when `XDG_RUNTIME_DIR` is a
//!   private folder (the user's own, mode 0700, on tmpfs, as systemd
//!   sets it up), else `<data dir>/tmp/<id>/`. Elsewhere always
//!   `<data dir>/tmp/<id>/` (on Windows `%APPDATA%\chook\tmp\<id>\`).
//! - `<id>` is the process ID and 16 random hex digits. The folder is
//!   0700 and every file in it 0600 (Unix); names of files in it carry
//!   random digits too, so nothing in it can be guessed.
//! - While the process runs it holds a lock on `<id>/.lock`. The first
//!   use of the folder in a process ([`init`], [`root`]) removes the
//!   folders of processes that are gone: their lock is free (a crashed
//!   or killed process holds no lock), and they are older than a minute
//!   (a process that is just creating its folder has not locked it yet).
//!   Locks, not process IDs, decide, so a reused process ID or another
//!   user's chook never counts as alive or dead by mistake, and folders
//!   of chooks that run at the same time are never touched.
//! - At the end ([`cleanup`], called by the guard of `main`, see
//!   [`guard`]) the folder is removed. Under the Linux lock a process may
//!   only empty it (Landlock lets it remove its folder's contents, not
//!   the folder itself); the launcher, or the next chook, removes the
//!   empty folder.
//! - Each folder holds at most [`LIMIT`] bytes. Beyond that, new
//!   temporary files are refused, with a one-line notice the first time.
//!
//! [`atomic_write`] (and [`AtomicWrite`] with options) is the other half:
//! replacing a file through a temporary sibling, flushed to disk and
//! renamed over it, so a crash never leaves half a file behind. The
//! sibling lies in the same folder (a rename cannot cross file systems)
//! and has a random name, so two processes writing the same file never
//! share it; siblings older than an hour (left by a crash) are removed
//! the first time a process writes into that folder. State that chook
//! can rebuild skips the flush ([`AtomicWrite::durable`]): still whole
//! after a crash of chook, but not guaranteed after a power loss.
//!
//! The sandbox: the locked session's folder is in its writable set
//! (`lockdown::restrict_with` adds it), helpers get folders of their own,
//! and neither needs the system temporary folder.
//!
//! ```ignore
//! let note = scratch::file("prompt", "md")?;
//! std::fs::write(note.path(), text)?;
//! run_editor(note.path())?;
//! let edited = std::fs::read_to_string(note.path())?;
//! // `note` is removed here, when it goes out of scope.
//! ```

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Most bytes one process keeps in its folder.
pub const LIMIT: u64 = 256 * 1024 * 1024;

/// The folder below the data folder that holds the processes' folders.
pub const DATA_SUBDIR: &str = "tmp";

/// The variable Unix programs take their temporary folder from. chook
/// sets it (and `TEMP`, `TMP` on Windows) for the programs it gives a
/// folder of their own from here: the model's commands, MCP servers.
pub const TMPDIR_VAR: &str = "TMPDIR";

/// The folder below `$XDG_RUNTIME_DIR` that holds them.
const RUNTIME_SUBDIR: &str = "chook";

/// The file in each folder that its process keeps locked.
const LOCK_FILE: &str = ".lock";

/// How old an unlocked folder must be before a sweep removes it.
const GRACE: Duration = Duration::from_secs(60);

/// How old a temporary sibling of [`atomic_write`] must be before it
/// counts as left over.
const STALE_SIBLING: Duration = Duration::from_secs(60 * 60);

/// Random hex digits in names.
const RANDOM_DIGITS: usize = 16;

/// This process's folder.
struct Scratch {
  root: PathBuf,
  /// The open lock file; `None` once closed.
  lock: Option<File>,
  limit: u64,
  /// The notice about the limit was given.
  warned: AtomicBool,
  /// Whether the process may remove `root` itself (not under Landlock
  /// when its parent is outside the writable set).
  removable: bool,
}

impl Scratch {
  /// Creates a folder of this process's own in `base` (which is created
  /// private when missing), after removing the folders of processes that
  /// are gone.
  fn create_in(base: &Path, limit: u64) -> io::Result<Scratch> {
    private_dir(base)?;
    sweep_base(base);
    for _ in 0..16 {
      let root = base.join(format!("{}-{}", std::process::id(), random_hex()));
      match new_dir(&root) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
        Err(e) => return Err(with_path(e, "cannot create", &root)),
      }
      let lock = match lock_new(&root.join(LOCK_FILE)) {
        Ok(lock) => lock,
        Err(e) => {
          let _ = fs::remove_dir_all(&root);
          return Err(e);
        }
      };
      return Ok(Scratch {
        root,
        lock: Some(lock),
        limit,
        warned: AtomicBool::new(false),
        removable: true,
      });
    }
    Err(io::Error::other(format!(
      "cannot create a temporary folder in {}",
      base.display()
    )))
  }

  /// Bytes in the folder's files.
  fn usage(&self) -> u64 {
    tree_size(&self.root)
  }

  /// Fails, with a notice the first time, when `extra` more bytes would
  /// take the folder over its limit.
  fn ensure_room(&self, extra: u64) -> io::Result<()> {
    let used = self.usage();
    if used.saturating_add(extra) <= self.limit {
      return Ok(());
    }
    let text = format!(
      "chook's temporary folder {} is full ({} of {} MB); new temporary \
       files are refused",
      crate::config::tilde(&self.root),
      used.div_ceil(1024 * 1024),
      self.limit / (1024 * 1024)
    );
    if !self.warned.swap(true, Ordering::SeqCst) {
      notify(&text);
    }
    Err(io::Error::other(text))
  }

  fn file(&self, prefix: &str, ext: &str) -> io::Result<ScratchFile> {
    check_part(prefix, "prefix", false)?;
    check_part(ext, "extension", true)?;
    self.ensure_room(0)?;
    for _ in 0..16 {
      let name = if ext.is_empty() {
        format!("{prefix}-{}", random_hex())
      } else {
        format!("{prefix}-{}.{ext}", random_hex())
      };
      let path = self.root.join(name);
      match private_options().open(&path) {
        Ok(_) => return Ok(ScratchFile { path, kept: false }),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
        Err(e) => return Err(with_path(e, "cannot create", &path)),
      }
    }
    Err(io::Error::other("cannot find a free temporary file name"))
  }

  fn dir(&self, name: &str) -> io::Result<ScratchDir> {
    check_part(name, "name", false)?;
    self.ensure_room(0)?;
    for _ in 0..16 {
      let path = self.root.join(format!("{name}-{}", random_hex()));
      match new_dir(&path) {
        Ok(()) => return Ok(ScratchDir { path, kept: false }),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
        Err(e) => return Err(with_path(e, "cannot create", &path)),
      }
    }
    Err(io::Error::other("cannot find a free temporary folder name"))
  }

  /// Removes the folder (or, when it may not, everything in it but the
  /// lock file) and gives up the lock.
  fn close(&mut self) {
    if let Ok(entries) = fs::read_dir(&self.root) {
      for e in entries.flatten() {
        if e.file_name() == LOCK_FILE {
          continue;
        }
        let path = e.path();
        let is_dir = e.file_type().is_ok_and(|t| t.is_dir());
        let _ = if is_dir {
          fs::remove_dir_all(&path)
        } else {
          fs::remove_file(&path)
        };
      }
    }
    // Windows deletes an open file only when the last handle goes, and a
    // folder only when it is empty: unlock first. Explicitly: a child
    // process just forked holds a copy of the file until it starts its
    // program, and with it the lock, which unlocking releases.
    if let Some(lock) = self.lock.take() {
      let _ = lock.unlock();
    }
    if self.removable {
      let _ = fs::remove_dir_all(&self.root);
    }
  }
}

impl Drop for Scratch {
  fn drop(&mut self) {
    if self.lock.is_some() {
      self.close();
    }
  }
}

/// This process's folder, once it has one.
enum Global {
  Unset,
  Open(Scratch),
  /// Removed by [`cleanup`]; not created again.
  Closed,
}

static GLOBAL: Mutex<Global> = Mutex::new(Global::Unset);

/// Where one-line notices go; stderr when unset.
static NOTICE: Mutex<Option<fn(&str)>> = Mutex::new(None);

fn global() -> std::sync::MutexGuard<'static, Global> {
  GLOBAL.lock().unwrap_or_else(|e| e.into_inner())
}

/// Sends the notice about a full folder to `sink` instead of stderr (the
/// terminal UI draws it as one of its notes).
pub fn set_notice(sink: fn(&str)) {
  *NOTICE.lock().unwrap_or_else(|e| e.into_inner()) = Some(sink);
}

fn notify(text: &str) {
  let sink = *NOTICE.lock().unwrap_or_else(|e| e.into_inner());
  match sink {
    Some(sink) => sink(text),
    None => eprintln!("chook: {text}"),
  }
}

/// Creates this process's folder, if it has none yet, and returns it.
/// Folders of processes that are gone are removed first, in both places
/// folders can be (see the module docs). `data_dir` is chook's data
/// folder, the place of last resort. Call it before the lock, which
/// then includes the folder; [`root`] does it with the usual data folder.
pub fn init(data_dir: &Path) -> io::Result<PathBuf> {
  let mut g = global();
  match &*g {
    Global::Open(s) => return Ok(s.root.clone()),
    Global::Closed => {
      return Err(io::Error::other(
        "chook's temporary folder was removed already",
      ));
    }
    Global::Unset => {}
  }
  let data_base = data_dir.join(DATA_SUBDIR);
  let runtime = runtime_base();
  let made = match &runtime {
    Some(base) => Scratch::create_in(base, LIMIT)
      .or_else(|_| Scratch::create_in(&data_base, LIMIT)),
    None => Scratch::create_in(&data_base, LIMIT),
  }?;
  // The other place may hold folders of earlier runs too.
  if made.root.starts_with(&data_base) {
    if let Some(base) = &runtime {
      sweep_base(base);
    }
  } else if data_base.is_dir() {
    sweep_base(&data_base);
  }
  let root = made.root.clone();
  *g = Global::Open(made);
  Ok(root)
}

/// This process's folder: created (see [`init`]) in chook's usual data
/// folder on first use.
pub fn root() -> io::Result<PathBuf> {
  if let Global::Open(s) = &*global() {
    return Ok(s.root.clone());
  }
  let data = default_data_dir().ok_or_else(|| {
    io::Error::other("this system has no data folder for temporary files")
  })?;
  init(&data)
}

/// A new, empty file `<prefix>-<random>.<ext>` in this process's folder,
/// readable only by the user, removed when the handle is dropped (unless
/// [`ScratchFile::keep`] is called). `prefix` and `ext` are letters,
/// digits, `-` and `_`; `ext` may be empty.
pub fn file(prefix: &str, ext: &str) -> io::Result<ScratchFile> {
  root()?;
  match &*global() {
    Global::Open(s) => s.file(prefix, ext),
    _ => Err(io::Error::other("chook's temporary folder is gone")),
  }
}

/// A new, empty folder `<name>-<random>` in this process's folder,
/// removed with everything in it when the handle is dropped (unless
/// [`ScratchDir::keep`] is called).
pub fn dir(name: &str) -> io::Result<ScratchDir> {
  root()?;
  match &*global() {
    Global::Open(s) => s.dir(name),
    _ => Err(io::Error::other("chook's temporary folder is gone")),
  }
}

/// Fails when `extra` more bytes would take this process's folder over
/// [`LIMIT`] (with a one-line notice the first time). Code that writes
/// much into a [`file`] or [`dir`] (a command's output, a download) asks
/// before it writes more.
pub fn ensure_room(extra: u64) -> io::Result<()> {
  root()?;
  match &*global() {
    Global::Open(s) => s.ensure_room(extra),
    _ => Err(io::Error::other("chook's temporary folder is gone")),
  }
}

/// Removes this process's folder. Called at the end of `main` (see
/// [`guard`]) and before `std::process::exit`; afterwards no new folder
/// is created.
pub fn cleanup() {
  let mut g = global();
  if let Global::Open(s) = &mut *g {
    s.close();
  }
  *g = Global::Closed;
}

/// Calls [`cleanup`] when dropped: `let _scratch = scratch::guard();` at
/// the top of `main`.
#[must_use = "the folder is removed when the guard is dropped"]
pub struct Guard(());

/// See [`Guard`].
pub fn guard() -> Guard {
  Guard(())
}

impl Drop for Guard {
  fn drop(&mut self) {
    cleanup();
  }
}

/// Removes the folders of processes that are gone, in both places (see
/// [`init`]). For a process that outlives others: the launcher after its
/// session ended, the Windows warden after the sandboxed copy.
pub fn sweep(data_dir: &Path) {
  if let Some(base) = runtime_base() {
    sweep_base(&base);
  }
  let base = data_dir.join(DATA_SUBDIR);
  if base.is_dir() {
    sweep_base(&base);
  }
}

/// Tells this process's folder that the process is now locked to
/// `read_write` (Landlock): when the folder's parent is not in it, the
/// folder can be emptied at the end but not removed.
pub fn note_lock(read_write: &[PathBuf]) {
  if let Global::Open(s) = &mut *global()
    && let Some(parent) = s.root.parent()
  {
    s.removable = read_write.iter().any(|p| parent.starts_with(p));
  }
}

/// A temporary file of [`file`].
#[derive(Debug)]
pub struct ScratchFile {
  path: PathBuf,
  kept: bool,
}

impl ScratchFile {
  pub fn path(&self) -> &Path {
    &self.path
  }

  /// Leaves the file in place when the handle goes; it is removed with
  /// the folder when the process ends.
  pub fn keep(mut self) -> PathBuf {
    self.kept = true;
    self.path.clone()
  }
}

impl Drop for ScratchFile {
  fn drop(&mut self) {
    if !self.kept {
      let _ = fs::remove_file(&self.path);
    }
  }
}

/// A temporary folder of [`dir`].
#[derive(Debug)]
pub struct ScratchDir {
  path: PathBuf,
  kept: bool,
}

impl ScratchDir {
  pub fn path(&self) -> &Path {
    &self.path
  }

  /// Leaves the folder in place when the handle goes; it is removed with
  /// this process's folder when the process ends.
  pub fn keep(mut self) -> PathBuf {
    self.kept = true;
    self.path.clone()
  }
}

impl Drop for ScratchDir {
  fn drop(&mut self) {
    if !self.kept {
      let _ = fs::remove_dir_all(&self.path);
    }
  }
}

/// Replaces `path` with `bytes` (see [`AtomicWrite`]): readers see the
/// old file or the new one, never a part.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
  AtomicWrite::new(path).write(bytes)
}

/// The permissions of a file written by [`AtomicWrite`].
#[derive(Debug, Clone)]
enum Mode {
  /// As for any new file (umask).
  Default,
  /// Those of the file it replaces, if there is one.
  Keep,
  /// Only the user may read and write it (0600 on Unix).
  Private,
  Exact(fs::Permissions),
}

/// What [`AtomicWrite::before_rename`] runs on the finished sibling.
pub type Hook<'a> = &'a dyn Fn(&Path) -> io::Result<()>;

/// Replaces a file through a temporary sibling: written, flushed to disk
/// ([`File::sync_all`]), renamed over the file (on Windows waiting a
/// moment for a program that holds it, see [`rename_over`]), and the
/// folder flushed (Unix). On failure the sibling is removed and the file
/// is unchanged.
/// The parent folder must exist.
pub struct AtomicWrite<'a> {
  path: &'a Path,
  mode: Mode,
  before_rename: Option<Hook<'a>>,
  durable: bool,
}

impl<'a> AtomicWrite<'a> {
  pub fn new(path: &'a Path) -> AtomicWrite<'a> {
    AtomicWrite {
      path,
      mode: Mode::Default,
      before_rename: None,
      durable: true,
    }
  }

  /// `false` skips both flushes (file and folder). Readers still see the
  /// old file or the new one, and a crash or kill of chook leaves one of
  /// them; after a power loss or a crash of the system the file may be
  /// the old one, or empty. Only for state chook rebuilds when it finds
  /// it missing or unreadable (the records of helper workspaces, caches),
  /// never for what the user would lose: on a busy disk each flush can
  /// take a second. On by default.
  pub fn durable(mut self, on: bool) -> Self {
    self.durable = on;
    self
  }

  /// The new file gets the permissions of the one it replaces.
  pub fn keep_permissions(mut self) -> Self {
    self.mode = Mode::Keep;
    self
  }

  /// Only the user may read and write the new file (0600 on Unix).
  pub fn private(mut self) -> Self {
    self.mode = Mode::Private;
    self
  }

  /// The new file gets `permissions`.
  pub fn permissions(mut self, permissions: fs::Permissions) -> Self {
    self.mode = Mode::Exact(permissions);
    self
  }

  /// Runs `f` on the finished sibling just before the rename (to seal it
  /// on Windows, for example); an error stops the write.
  pub fn before_rename(mut self, f: Hook<'a>) -> Self {
    self.before_rename = Some(f);
    self
  }

  pub fn write(self, bytes: &[u8]) -> io::Result<()> {
    let dir = match self.path.parent() {
      Some(d) if !d.as_os_str().is_empty() => d,
      _ => Path::new("."),
    };
    let name = self
      .path
      .file_name()
      .ok_or_else(|| io::Error::other("the path has no file name"))?
      .to_string_lossy()
      .into_owned();
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    if matches!(self.mode, Mode::Private) {
      use std::os::unix::fs::OpenOptionsExt;
      options.mode(0o600);
    }
    let mut tmp = None;
    for _ in 0..16 {
      let candidate = dir.join(format!(".{name}.chook-{}.tmp", random_hex()));
      match options.open(&candidate) {
        Ok(file) => {
          tmp = Some((candidate, file));
          break;
        }
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
        Err(e) => return Err(e),
      }
    }
    let (tmp, mut file) = tmp.ok_or_else(|| {
      io::Error::other("cannot find a free temporary file name")
    })?;
    let written = (|| {
      file.write_all(bytes)?;
      match &self.mode {
        Mode::Default => {}
        Mode::Keep => {
          if let Ok(meta) = fs::metadata(self.path) {
            file.set_permissions(meta.permissions())?;
          }
        }
        Mode::Private => set_private(&file)?,
        Mode::Exact(p) => file.set_permissions(p.clone())?,
      }
      if self.durable {
        file.sync_all()?;
        count_flush();
      }
      drop(file);
      if let Some(f) = self.before_rename {
        f(&tmp)?;
      }
      rename_over(&tmp, self.path)
    })();
    if written.is_err() {
      let _ = fs::remove_file(&tmp);
      return written;
    }
    if self.durable {
      sync_dir(dir);
    }
    remove_stale_siblings(dir);
    Ok(())
  }
}

/// How long [`rename_over`] keeps trying while another program holds the
/// file (Windows).
#[cfg(windows)]
const REPLACE_PATIENCE: Duration = Duration::from_secs(3);

/// Renames `from` over the file `to`. On Windows, a program that has `to`
/// open without sharing its deletion (a virus scanner or the search
/// indexer looking at the file just written, a backup) makes the rename
/// fail with "access denied" until it closes the file, usually within
/// milliseconds: then it is tried again, for up to [`REPLACE_PATIENCE`].
fn rename_over(from: &Path, to: &Path) -> io::Result<()> {
  #[cfg(windows)]
  {
    let deadline = std::time::Instant::now() + REPLACE_PATIENCE;
    let mut pause = Duration::from_millis(5);
    loop {
      match fs::rename(from, to) {
        Err(e)
          if held_by_another(&e)
            && std::time::Instant::now() + pause < deadline =>
        {
          std::thread::sleep(pause);
          pause = (pause * 2).min(Duration::from_millis(100));
        }
        done => return done,
      }
    }
  }
  #[cfg(not(windows))]
  fs::rename(from, to)
}

/// Windows: the error of a rename over a file another program holds
/// (ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION).
#[cfg(windows)]
fn held_by_another(e: &io::Error) -> bool {
  matches!(e.raw_os_error(), Some(5 | 32 | 33))
}

/// Creates `path` (and its parents) for the user alone: 0700 on Unix,
/// also when it exists already with wider permissions. Fails when it is
/// not a folder, or (Unix) belongs to someone else.
pub fn private_dir(path: &Path) -> io::Result<()> {
  if let Some(parent) = path.parent()
    && !parent.as_os_str().is_empty()
  {
    fs::create_dir_all(parent)
      .map_err(|e| with_path(e, "cannot create", parent))?;
  }
  match new_dir(path) {
    Ok(()) => return Ok(()),
    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
    Err(e) => return Err(with_path(e, "cannot create", path)),
  }
  let meta = fs::symlink_metadata(path)?;
  if !meta.is_dir() {
    return Err(io::Error::other(format!(
      "{} is not a folder",
      path.display()
    )));
  }
  #[cfg(unix)]
  {
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    if meta.uid() != euid() {
      return Err(io::Error::other(format!(
        "{} belongs to another user",
        path.display()
      )));
    }
    if meta.mode() & 0o077 != 0 {
      fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
  }
  Ok(())
}

/// Creates one folder, 0700 on Unix.
fn new_dir(path: &Path) -> io::Result<()> {
  #[cfg(unix)]
  {
    use std::os::unix::fs::DirBuilderExt;
    fs::DirBuilder::new().mode(0o700).create(path)
  }
  #[cfg(not(unix))]
  fs::create_dir(path)
}

/// Options that create a new file, 0600 on Unix.
fn private_options() -> OpenOptions {
  let mut options = OpenOptions::new();
  options.read(true).write(true).create_new(true);
  #[cfg(unix)]
  {
    use std::os::unix::fs::OpenOptionsExt;
    options.mode(0o600);
  }
  options
}

fn set_private(file: &File) -> io::Result<()> {
  #[cfg(unix)]
  {
    use std::os::unix::fs::PermissionsExt;
    file.set_permissions(fs::Permissions::from_mode(0o600))?;
  }
  let _ = file;
  Ok(())
}

/// Creates and locks a new lock file.
fn lock_new(path: &Path) -> io::Result<File> {
  let file = private_options()
    .open(path)
    .map_err(|e| with_path(e, "cannot create", path))?;
  match file.try_lock() {
    Ok(()) => Ok(file),
    Err(std::fs::TryLockError::WouldBlock) => {
      Err(io::Error::other(format!("{} is locked", path.display())))
    }
    Err(std::fs::TryLockError::Error(e)) => {
      Err(with_path(e, "cannot lock", path))
    }
  }
}

/// Whether `name` is that of a process's folder: digits, `-`, random hex.
fn is_folder_name(name: &str) -> bool {
  let Some((pid, random)) = name.split_once('-') else {
    return false;
  };
  !pid.is_empty()
    && pid.bytes().all(|b| b.is_ascii_digit())
    && random.len() == RANDOM_DIGITS
    && random
      .bytes()
      .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Removes the folders in `base` whose process is gone (see the module
/// docs). Errors are ignored: what cannot be removed now is tried again
/// at the next start.
fn sweep_base(base: &Path) {
  let Ok(entries) = fs::read_dir(base) else {
    return;
  };
  for e in entries.flatten() {
    let name = e.file_name();
    if !name.to_str().is_some_and(is_folder_name) {
      continue;
    }
    if !e.file_type().is_ok_and(|t| t.is_dir()) {
      continue;
    }
    let path = e.path();
    if is_abandoned(&path) {
      let _ = fs::remove_dir_all(&path);
    }
  }
}

/// True when no process holds the lock of folder `dir`, and the lock file
/// (or the folder, when the lock file is missing) is older than [`GRACE`].
fn is_abandoned(dir: &Path) -> bool {
  let lock = dir.join(LOCK_FILE);
  match OpenOptions::new().read(true).open(&lock) {
    Ok(file) => match file.try_lock() {
      Ok(()) => older_than(&lock, GRACE),
      Err(_) => false,
    },
    Err(e) if e.kind() == io::ErrorKind::NotFound => older_than(dir, GRACE),
    Err(_) => false,
  }
}

fn older_than(path: &Path, age: Duration) -> bool {
  fs::symlink_metadata(path)
    .and_then(|m| m.modified())
    .ok()
    .and_then(|t| SystemTime::now().duration_since(t).ok())
    .is_some_and(|d| d >= age)
}

/// Bytes in the files below `dir`, links not followed, the lock file
/// left out.
fn tree_size(dir: &Path) -> u64 {
  let mut total = 0u64;
  let mut stack = vec![dir.to_path_buf()];
  while let Some(d) = stack.pop() {
    let Ok(entries) = fs::read_dir(&d) else {
      continue;
    };
    for e in entries.flatten() {
      let Ok(meta) = e.metadata() else {
        continue;
      };
      if meta.is_dir() {
        stack.push(e.path());
      } else if !(d == dir && e.file_name() == LOCK_FILE) {
        total = total.saturating_add(meta.len());
      }
    }
  }
  total
}

/// Folders [`remove_stale_siblings`] went through already.
static SWEPT_DIRS: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

/// Removes temporary siblings of [`AtomicWrite`]
/// (`.<name>.chook-<random>.tmp`)
/// older than [`STALE_SIBLING`] from `dir`, once per folder and process.
fn remove_stale_siblings(dir: &Path) {
  {
    let mut swept = SWEPT_DIRS.lock().unwrap_or_else(|e| e.into_inner());
    if swept.iter().any(|d| d == dir) {
      return;
    }
    swept.push(dir.to_path_buf());
  }
  let Ok(entries) = fs::read_dir(dir) else {
    return;
  };
  for e in entries.flatten() {
    let name = e.file_name();
    let Some(name) = name.to_str() else {
      continue;
    };
    if is_sibling_name(name)
      && e.file_type().is_ok_and(|t| t.is_file())
      && older_than(&e.path(), STALE_SIBLING)
    {
      let _ = fs::remove_file(e.path());
    }
  }
}

/// `.<name>.chook-<16 hex digits>.tmp`.
fn is_sibling_name(name: &str) -> bool {
  let Some(rest) = name.strip_prefix('.').and_then(|n| n.strip_suffix(".tmp"))
  else {
    return false;
  };
  let Some((stem, random)) = rest.rsplit_once(".chook-") else {
    return false;
  };
  !stem.is_empty()
    && random.len() == RANDOM_DIGITS
    && random
      .bytes()
      .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Flushes a folder's entries (a rename) to disk; Unix only.
fn sync_dir(dir: &Path) {
  #[cfg(unix)]
  if let Ok(d) = File::open(dir) {
    let _ = d.sync_all();
    count_flush();
  }
  let _ = dir;
}

#[cfg(test)]
thread_local! {
  /// Flushes [`AtomicWrite`] made in this thread, for tests.
  pub(crate) static FLUSHES: std::cell::Cell<u64> =
    const { std::cell::Cell::new(0) };
}

/// Counts a flush in tests; nothing otherwise.
fn count_flush() {
  #[cfg(test)]
  FLUSHES.with(|n| n.set(n.get() + 1));
}

/// The flushes [`AtomicWrite`] made in this thread so far (tests).
#[cfg(test)]
pub(crate) fn flushes() -> u64 {
  FLUSHES.with(|n| n.get())
}

/// `what` is a part of a name: letters, digits, `-` and `_`, at most 40;
/// empty only when `may_be_empty`.
fn check_part(part: &str, what: &str, may_be_empty: bool) -> io::Result<()> {
  let fine = part.len() <= 40
    && (may_be_empty || !part.is_empty())
    && part
      .bytes()
      .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
  if fine {
    Ok(())
  } else {
    Err(io::Error::new(
      io::ErrorKind::InvalidInput,
      format!("{part:?} is not a temporary file {what}"),
    ))
  }
}

/// [`RANDOM_DIGITS`] random hex digits. std's `RandomState` keys SipHash
/// with random numbers from the operating system, so its hashes of a
/// counter cannot be predicted by anyone without those keys.
fn random_hex() -> String {
  use std::hash::{BuildHasher, Hasher};
  static COUNTER: AtomicU64 = AtomicU64::new(0);
  let mut h = std::collections::hash_map::RandomState::new().build_hasher();
  h.write_u64(COUNTER.fetch_add(1, Ordering::Relaxed));
  h.write_u32(std::process::id());
  h.write_u128(
    SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .map(|d| d.as_nanos())
      .unwrap_or(0),
  );
  format!("{:016x}", h.finish())
}

fn with_path(e: io::Error, what: &str, path: &Path) -> io::Error {
  io::Error::new(e.kind(), format!("{what} {}: {e}", path.display()))
}

#[cfg(unix)]
fn euid() -> u32 {
  // SAFETY: geteuid cannot fail and touches no memory.
  unsafe { libc::geteuid() }
}

/// chook's data folder; in this crate's own tests a throw-away one in
/// the system temporary folder, so that they leave the real one alone.
fn default_data_dir() -> Option<PathBuf> {
  if cfg!(test) {
    return Some(std::env::temp_dir().join("chook-unit-tests"));
  }
  crate::config::data_dir()
}

/// `$XDG_RUNTIME_DIR/chook` when `XDG_RUNTIME_DIR` is private (see
/// [`runtime_dir_ok`]); never in this crate's own tests.
fn runtime_base() -> Option<PathBuf> {
  if cfg!(test) {
    return None;
  }
  let dir = PathBuf::from(std::env::var_os("XDG_RUNTIME_DIR")?);
  (dir.is_absolute() && runtime_dir_ok(&dir)).then(|| dir.join(RUNTIME_SUBDIR))
}

/// Whether `dir` is a private runtime folder: a folder of this user's,
/// for nobody else (mode 0700), on tmpfs (in memory, gone at shutdown).
#[cfg(target_os = "linux")]
fn runtime_dir_ok(dir: &Path) -> bool {
  use std::os::unix::ffi::OsStrExt;
  use std::os::unix::fs::MetadataExt;
  /// `TMPFS_MAGIC` of `<linux/magic.h>`.
  const TMPFS: u64 = 0x0102_1994;
  let Ok(meta) = fs::metadata(dir) else {
    return false;
  };
  if !meta.is_dir() || meta.uid() != euid() || meta.mode() & 0o077 != 0 {
    return false;
  }
  let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
    return false;
  };
  // SAFETY: statfs writes only into the zeroed struct it is given, and
  // reads the NUL-terminated path.
  let mut st: libc::statfs = unsafe { std::mem::zeroed() };
  let r = unsafe { libc::statfs(c.as_ptr(), &mut st) };
  r == 0 && st.f_type as u64 == TMPFS
}

#[cfg(not(target_os = "linux"))]
fn runtime_dir_ok(_: &Path) -> bool {
  false
}

#[cfg(test)]
mod tests;
