use super::*;

/// A throw-away base folder, as `$XDG_RUNTIME_DIR/chook` or
/// `<data dir>/tmp` would be.
fn base() -> tempfile::TempDir {
  tempfile::tempdir().unwrap()
}

fn in_base(base: &tempfile::TempDir) -> Scratch {
  Scratch::create_in(&base.path().join("tmp"), LIMIT).unwrap()
}

/// Sets the modification time of `path` an hour back.
fn age(path: &Path) {
  let then = SystemTime::now() - Duration::from_secs(3600);
  let mut options = OpenOptions::new();
  // Windows opens a folder only with FILE_FLAG_BACKUP_SEMANTICS, and its
  // times need FILE_WRITE_ATTRIBUTES.
  #[cfg(windows)]
  {
    use std::os::windows::fs::OpenOptionsExt;
    options.access_mode(0x100).custom_flags(0x0200_0000);
  }
  #[cfg(not(windows))]
  if path.is_dir() {
    options.read(true);
  } else {
    options.write(true);
  }
  options.open(path).unwrap().set_modified(then).unwrap();
}

/// A folder as a process that is gone left it: a folder name with a
/// process ID no system hands out (above Linux's largest, not a multiple
/// of 4 as on Windows), a file inside, an unlocked lock file, all older
/// than the grace period.
fn crashed(base: &Path) -> PathBuf {
  let dir = base.join("4194305-00112233445566ff");
  fs::create_dir_all(&dir).unwrap();
  fs::write(dir.join("prompt-0123456789abcdef.md"), "left over").unwrap();
  fs::write(dir.join(LOCK_FILE), "").unwrap();
  age(&dir.join(LOCK_FILE));
  age(&dir);
  dir
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
  use std::os::unix::fs::PermissionsExt;
  fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[cfg(unix)]
#[test]
fn folders_are_0700_and_files_0600() {
  let b = base();
  let s = in_base(&b);
  assert_eq!(mode(&b.path().join("tmp")), 0o700);
  assert_eq!(mode(&s.root), 0o700);
  assert_eq!(mode(&s.root.join(LOCK_FILE)), 0o600);
  let f = s.file("prompt", "md").unwrap();
  assert_eq!(mode(f.path()), 0o600);
  // Writing through the path keeps the mode.
  fs::write(f.path(), "secret").unwrap();
  assert_eq!(mode(f.path()), 0o600);
  let d = s.dir("nvim").unwrap();
  assert_eq!(mode(d.path()), 0o700);
}

#[cfg(unix)]
#[test]
fn a_wide_open_base_is_tightened() {
  use std::os::unix::fs::PermissionsExt;
  let b = base();
  let tmp = b.path().join("tmp");
  fs::create_dir(&tmp).unwrap();
  fs::set_permissions(&tmp, fs::Permissions::from_mode(0o777)).unwrap();
  let _s = in_base(&b);
  assert_eq!(mode(&tmp), 0o700);
}

#[test]
fn names_cannot_be_guessed() {
  let b = base();
  let s = in_base(&b);
  let t = in_base(&b);
  // Two processes' folders (here two in one process) differ in their
  // random part, not only in the process ID.
  assert_ne!(s.root, t.root);
  let id = s.root.file_name().unwrap().to_str().unwrap();
  assert!(is_folder_name(id), "{id}");
  let pid = std::process::id().to_string();
  let (p, random) = id.split_once('-').unwrap();
  assert_eq!(p, pid);
  assert_eq!(random.len(), RANDOM_DIGITS);
  let mut seen = std::collections::HashSet::new();
  let files: Vec<ScratchFile> =
    (0..200).map(|_| s.file("prompt", "md").unwrap()).collect();
  for f in &files {
    let name = f.path().file_name().unwrap().to_str().unwrap().to_string();
    let random = name
      .strip_prefix("prompt-")
      .and_then(|n| n.strip_suffix(".md"))
      .unwrap();
    assert_eq!(random.len(), RANDOM_DIGITS, "{name}");
    assert!(random.bytes().all(|b| b.is_ascii_hexdigit()), "{name}");
    assert!(seen.insert(random.to_string()), "{name} twice");
  }
  // Consecutive names do not count up.
  let a = u64::from_str_radix(&random_hex(), 16).unwrap();
  let b = u64::from_str_radix(&random_hex(), 16).unwrap();
  assert!(a.abs_diff(b) > 1_000_000, "{a:x} {b:x}");
}

#[test]
fn bad_name_parts_are_refused() {
  let b = base();
  let s = in_base(&b);
  for bad in ["", "../x", "a/b", "a.b", ".hidden", &"x".repeat(41)] {
    assert!(s.file(bad, "md").is_err(), "{bad:?}");
    assert!(s.dir(bad).is_err(), "{bad:?}");
  }
  assert!(s.file("prompt", "m/d").is_err());
  assert!(s.file("prompt", "").is_ok());
}

#[test]
fn files_and_folders_go_when_dropped_unless_kept() {
  let b = base();
  let s = in_base(&b);
  let f = s.file("prompt", "md").unwrap();
  let path = f.path().to_path_buf();
  assert!(path.is_file());
  drop(f);
  assert!(!path.exists());
  let d = s.dir("nvim").unwrap();
  let inner = d.path().join("export.lua");
  fs::write(&inner, "x").unwrap();
  let dir = d.path().to_path_buf();
  drop(d);
  assert!(!dir.exists());
  let kept = s.file("prompt", "md").unwrap().keep();
  assert!(kept.is_file());
  let kept_dir = s.dir("d").unwrap().keep();
  assert!(kept_dir.is_dir());
}

#[test]
fn closing_removes_the_folder_with_everything_in_it() {
  let b = base();
  let mut s = in_base(&b);
  let root = s.root.clone();
  let kept = s.file("prompt", "md").unwrap().keep();
  fs::write(s.dir("d").unwrap().keep().join("f"), "x").unwrap();
  s.close();
  assert!(!kept.exists());
  assert!(!root.exists());
  // Dropping a folder that was not closed removes it too.
  let s = in_base(&b);
  let root = s.root.clone();
  drop(s);
  assert!(!root.exists());
}

/// Under the Linux lock the folder itself cannot be removed: it is
/// emptied, and the lock file stays, unlocked, for the next sweep.
#[test]
fn a_folder_that_cannot_go_is_emptied_and_unlocked() {
  let b = base();
  let mut s = in_base(&b);
  s.removable = false;
  let root = s.root.clone();
  s.file("prompt", "md").unwrap().keep();
  s.close();
  let left: Vec<_> = fs::read_dir(&root)
    .unwrap()
    .map(|e| e.unwrap().file_name())
    .collect();
  assert_eq!(left, [LOCK_FILE]);
  let lock = File::open(root.join(LOCK_FILE)).unwrap();
  assert!(lock.try_lock().is_ok(), "the lock is still held");
  drop(lock);
  age(&root.join(LOCK_FILE));
  sweep_base(&b.path().join("tmp"));
  assert!(!root.exists());
}

#[test]
fn folders_of_crashed_processes_are_swept_at_the_next_start() {
  let b = base();
  let tmp = b.path().join("tmp");
  let dead = crashed(&tmp);
  // A folder that lost its lock file too.
  let bare = tmp.join("4194309-aabbccddeeff0011");
  fs::create_dir(&bare).unwrap();
  age(&bare);
  let s = in_base(&b);
  assert!(
    !dead.exists(),
    "the crashed process's folder is still there"
  );
  assert!(!bare.exists());
  assert!(s.root.is_dir());
}

#[test]
fn running_and_starting_processes_keep_their_folders() {
  let b = base();
  let tmp = b.path().join("tmp");
  let mut first = in_base(&b);
  let file = first.file("prompt", "md").unwrap();
  // Old, but its lock is held: a long-running process.
  age(&first.root.join(LOCK_FILE));
  age(&first.root);
  // Unlocked but new: a process between creating and locking.
  let starting = tmp.join("4194313-0011223344556677");
  fs::create_dir(&starting).unwrap();
  fs::write(starting.join(LOCK_FILE), "").unwrap();
  // Not a process folder at all.
  let foreign = tmp.join("notes");
  fs::create_dir(&foreign).unwrap();
  age(&foreign);
  let second = in_base(&b);
  sweep(b.path());
  assert!(first.root.is_dir() && file.path().is_file());
  assert!(starting.is_dir());
  assert!(foreign.is_dir());
  assert!(second.root.is_dir());
  // Each closes only its own.
  first.close();
  assert!(!first.root.exists());
  assert!(second.root.is_dir());
}

/// Notices given in this test binary.
static NOTICES: AtomicU64 = AtomicU64::new(0);

#[test]
fn the_size_limit_refuses_new_files_with_one_notice() {
  set_notice(|text| {
    assert!(text.contains("is full"), "{text}");
    NOTICES.fetch_add(1, Ordering::SeqCst);
  });
  let b = base();
  let s = Scratch::create_in(&b.path().join("tmp"), 1000).unwrap();
  let f = s.file("out", "txt").unwrap();
  fs::write(f.path(), vec![b'x'; 600]).unwrap();
  assert!(s.ensure_room(400).is_ok());
  assert_eq!(NOTICES.load(Ordering::SeqCst), 0);
  let d = s.dir("deep").unwrap();
  fs::write(d.path().join("more"), vec![b'x'; 600]).unwrap();
  assert_eq!(s.usage(), 1200);
  let err = s.file("next", "txt").unwrap_err().to_string();
  assert!(err.contains("is full (1 of 0 MB)"), "{err}");
  assert!(s.dir("next").is_err());
  assert!(s.ensure_room(1).is_err());
  // One line, the first time only.
  assert_eq!(NOTICES.load(Ordering::SeqCst), 1);
  drop(d);
  assert!(s.file("next", "txt").is_ok());
  assert!(s.ensure_room(401).is_err());
}

#[test]
fn the_process_folder_holds_new_files() {
  let root = root().unwrap();
  assert_eq!(root, super::root().unwrap());
  assert!(root.starts_with(default_data_dir().unwrap().join(DATA_SUBDIR)));
  let f = file("prompt", "md").unwrap();
  assert_eq!(f.path().parent(), Some(root.as_path()));
  let d = dir("nvim").unwrap();
  assert_eq!(d.path().parent(), Some(root.as_path()));
  assert!(ensure_room(0).is_ok());
}

#[test]
fn atomic_write_replaces_and_leaves_nothing_behind() {
  let b = base();
  let path = b.path().join("conv.json");
  atomic_write(&path, b"one").unwrap();
  atomic_write(&path, b"two").unwrap();
  assert_eq!(fs::read(&path).unwrap(), b"two");
  let names: Vec<_> = fs::read_dir(b.path())
    .unwrap()
    .map(|e| e.unwrap().file_name())
    .collect();
  assert_eq!(names, ["conv.json"]);
  // A failure before the rename keeps the old file and removes the
  // sibling.
  let fail = |_: &Path| -> io::Result<()> { Err(io::Error::other("no")) };
  let err = AtomicWrite::new(&path).before_rename(&fail).write(b"three");
  assert!(err.is_err());
  assert_eq!(fs::read(&path).unwrap(), b"two");
  assert_eq!(fs::read_dir(b.path()).unwrap().count(), 1);
  // The hook sees the finished sibling.
  let check = |tmp: &Path| -> io::Result<()> {
    assert_eq!(fs::read(tmp)?, b"four");
    assert!(is_sibling_name(tmp.file_name().unwrap().to_str().unwrap()));
    Ok(())
  };
  AtomicWrite::new(&path)
    .before_rename(&check)
    .write(b"four")
    .unwrap();
  assert_eq!(fs::read(&path).unwrap(), b"four");
  assert!(atomic_write(&b.path().join("missing/x"), b"x").is_err());
}

/// Windows: another program that has the file open without sharing its
/// deletion (a virus scanner or the search indexer looking at the new
/// file, a backup) only delays the replacement; it never fails it.
#[cfg(windows)]
#[test]
fn a_program_holding_the_file_only_delays_its_replacement() {
  use std::os::windows::fs::OpenOptionsExt;
  let b = base();
  let path = b.path().join("conv.json");
  atomic_write(&path, b"one").unwrap();
  // FILE_SHARE_READ only: a rename over the file fails while it is open.
  let held = OpenOptions::new()
    .read(true)
    .share_mode(0x1)
    .open(&path)
    .unwrap();
  assert!(fs::rename(&path, b.path().join("other.json")).is_err());
  let started = std::time::Instant::now();
  let release = std::thread::spawn(move || {
    std::thread::sleep(Duration::from_millis(300));
    drop(held);
  });
  atomic_write(&path, b"two").unwrap();
  release.join().unwrap();
  assert!(started.elapsed() >= Duration::from_millis(250));
  assert_eq!(fs::read(&path).unwrap(), b"two");
  assert_eq!(fs::read_dir(b.path()).unwrap().count(), 1);
}

#[test]
fn only_durable_writes_are_flushed() {
  let b = base();
  let path = b.path().join("record.json");
  let before = flushes();
  AtomicWrite::new(&path)
    .durable(false)
    .write(b"one")
    .unwrap();
  assert_eq!(flushes(), before, "a rebuildable file is not flushed");
  assert_eq!(fs::read(&path).unwrap(), b"one");
  AtomicWrite::new(&path)
    .durable(false)
    .write(b"two")
    .unwrap();
  assert_eq!(fs::read(&path).unwrap(), b"two");
  // Replaced through a sibling all the same: nothing is left behind.
  assert_eq!(fs::read_dir(b.path()).unwrap().count(), 1);
  atomic_write(&path, b"three").unwrap();
  // The file, and on Unix its folder.
  let expected = if cfg!(unix) { 2 } else { 1 };
  assert_eq!(flushes(), before + expected);
  assert_eq!(fs::read(&path).unwrap(), b"three");
}

#[cfg(unix)]
#[test]
fn atomic_write_sets_the_permissions_asked_for() {
  use std::os::unix::fs::PermissionsExt;
  let b = base();
  let path = b.path().join("config.toml");
  fs::write(&path, "old").unwrap();
  fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
  AtomicWrite::new(&path)
    .keep_permissions()
    .write(b"new")
    .unwrap();
  assert_eq!(mode(&path), 0o640);
  AtomicWrite::new(&path).private().write(b"key").unwrap();
  assert_eq!(mode(&path), 0o600);
  AtomicWrite::new(&path)
    .permissions(fs::Permissions::from_mode(0o644))
    .write(b"x")
    .unwrap();
  assert_eq!(mode(&path), 0o644);
}

#[test]
fn siblings_left_by_a_crash_are_removed() {
  let b = base();
  let old = b.path().join(".conv.json.chook-0123456789abcdef.tmp");
  let young = b.path().join(".conv.json.chook-fedcba9876543210.tmp");
  let other = b.path().join(".conv.json.tmp");
  for p in [&old, &young, &other] {
    fs::write(p, "x").unwrap();
  }
  age(&old);
  age(&other);
  atomic_write(&b.path().join("conv.json"), b"new").unwrap();
  assert!(!old.exists(), "a sibling from a crash is still there");
  // Another process may be writing this one right now.
  assert!(young.exists());
  // Not one of ours.
  assert!(other.exists());
}

#[test]
fn folder_and_sibling_names_are_recognised() {
  assert!(is_folder_name("1234-0123456789abcdef"));
  for bad in [
    "1234",
    "-0123456789abcdef",
    "12a4-0123456789abcdef",
    "1234-0123456789ABCDEF",
    "1234-0123456789abcde",
    "notes",
  ] {
    assert!(!is_folder_name(bad), "{bad}");
  }
  assert!(is_sibling_name(".x.json.chook-0123456789abcdef.tmp"));
  assert!(!is_sibling_name("x.json.chook-0123456789abcdef.tmp"));
  assert!(!is_sibling_name(".x.json.0123456789abcdef.tmp"));
  assert!(!is_sibling_name(".chook-0123456789abcdef.tmp"));
  assert!(!is_sibling_name(".x.json.tmp"));
}

#[cfg(target_os = "linux")]
#[test]
fn only_a_private_tmpfs_runtime_folder_is_used() {
  use std::os::unix::fs::PermissionsExt;
  let b = base();
  let open = b.path().join("open");
  fs::create_dir(&open).unwrap();
  fs::set_permissions(&open, fs::Permissions::from_mode(0o755)).unwrap();
  assert!(!runtime_dir_ok(&open));
  // Private, but on a disk, not in memory (the test folder is not
  // tmpfs here; skip where it is).
  let private = b.path().join("private");
  fs::create_dir(&private).unwrap();
  fs::set_permissions(&private, fs::Permissions::from_mode(0o700)).unwrap();
  let on_disk = !runtime_dir_ok(&private);
  // The session's own, as systemd sets it up.
  if let Some(dir) = std::env::var_os("XDG_RUNTIME_DIR") {
    let dir = PathBuf::from(dir);
    println!("{}: {}", dir.display(), runtime_dir_ok(&dir));
    if on_disk && dir.starts_with("/run/user") {
      assert!(runtime_dir_ok(&dir));
    }
  }
  assert!(!runtime_dir_ok(Path::new("/nonexistent")));
  assert!(!runtime_dir_ok(Path::new("/tmp")));
}
