//! The memory database across processes: under Landlock, with one writer
//! and two reader processes at once, and (opt-in) a benchmark.
//!
//! Its own test binary without the test harness (`harness = false`): it
//! starts itself again as child processes, selected by environment
//! variables, the same way `tests/landlock.rs` does.
//!
//! - Landlock (Linux): a child restricted like a chook session (the data
//!   folder, which holds `memory/`, read-write) creates, writes and reads
//!   the layer databases; a second child restricted like a helper (its
//!   clone and its own data folder, its workspace and agent layers
//!   read-write, the global and project layers read-only) reads the
//!   project's facts and writes to its workspace, and cannot change the
//!   project layer's files at all. The parent checks that nothing else
//!   was created and that both children's writes arrived.
//! - Processes: one writer and two readers run at the same time on one
//!   database; readers must never see a count going back, nor an error
//!   other than the memory being busy for a while (a slow disk), and
//!   must keep seeing the writer get on.
//! - `CHOOK_MEMORY_BENCH=1`: cold open, recall p50/p95 at 5,000 and
//!   50,000 facts (run with `--release`).

// The Landlock parts are Linux only; elsewhere their imports go unused.
#![cfg_attr(not(target_os = "linux"), allow(unused_imports))]

use chook_core::{lockdown, memory};

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};

use memory::{
  Context, Memory, MemoryAccess, ProjectRef, RegionKind, RegionSet,
  RememberInput, WorkspaceRef,
};

const ROLE_ENV: &str = "CHOOK_MEMORY_TEST_ROLE";
const BASE_ENV: &str = "CHOOK_MEMORY_TEST_BASE";
const SKIPPED_EXIT: i32 = 77;
const WRITES: usize = 400;

fn main() -> ExitCode {
  let result = match std::env::var(ROLE_ENV) {
    Ok(role) => {
      let base = PathBuf::from(std::env::var_os(BASE_ENV).expect("base"));
      match role.as_str() {
        "session" => session_child(&base),
        "helper" => helper_child(&base),
        "writer" => writer_child(&base),
        "reader" => reader_child(&base),
        other => Err(format!("unknown role {other}")),
      }
    }
    Err(_) => landlock_parent()
      .and_then(|()| processes_parent())
      .and_then(|()| bench()),
  };
  match result {
    Ok(()) => ExitCode::SUCCESS,
    Err(e) => {
      eprintln!("memory: FAILED: {e}");
      ExitCode::FAILURE
    }
  }
}

macro_rules! ensure {
  ($cond:expr, $($fmt:tt)+) => {
    if !$cond {
      return Err(format!($($fmt)+));
    }
  };
}

fn err(e: impl std::fmt::Display) -> String {
  e.to_string()
}

fn input(name: &str, description: &str) -> RememberInput {
  RememberInput {
    name: name.into(),
    description: description.into(),
    ..RememberInput::default()
  }
}

/// The layout both Landlock children use, below `base`.
struct Layout {
  root: PathBuf,
  data: PathBuf,
  memory: PathBuf,
  ws_dir: PathBuf,
  clone: PathBuf,
  ws_data: PathBuf,
  outside: PathBuf,
}

impl Layout {
  fn new(base: &Path) -> Layout {
    let data = base.join("data");
    let ws_dir = data.join("workspaces/proj-helper");
    Layout {
      root: base.join("proj"),
      memory: data.join("memory"),
      clone: ws_dir.join("proj"),
      ws_data: ws_dir.join(".chook"),
      ws_dir,
      data,
      outside: base.join("outside"),
    }
  }

  fn project(&self) -> ProjectRef {
    ProjectRef::at(&self.root)
  }

  fn workspace(&self) -> WorkspaceRef {
    WorkspaceRef::new("proj-helper", &self.ws_dir, vec![self.project()])
  }
}

fn run_child(role: &str, base: &Path) -> Result<std::process::Child, String> {
  let exe = std::env::current_exe().map_err(err)?;
  Command::new(exe)
    .env(ROLE_ENV, role)
    .env(BASE_ENV, base)
    // Locked children keep their temporary folder in the throwaway data
    // folder; one in $XDG_RUNTIME_DIR they could empty but not remove.
    .env_remove("XDG_RUNTIME_DIR")
    .spawn()
    .map_err(|e| format!("cannot start the {role} child: {e}"))
}

fn landlock_parent() -> Result<(), String> {
  if !cfg!(target_os = "linux") {
    println!("memory landlock: skipped, Landlock exists only on Linux");
    return Ok(());
  }
  let temp = tempfile::tempdir().map_err(err)?;
  let base = std::fs::canonicalize(temp.path()).map_err(err)?;
  let l = Layout::new(&base);
  for dir in [&l.root, &l.data, &l.clone, &l.ws_data, &l.outside] {
    std::fs::create_dir_all(dir).map_err(err)?;
  }
  let status = run_child("session", &base)?.wait().map_err(err)?;
  if status.code() == Some(SKIPPED_EXIT) {
    println!("memory landlock: SKIPPED, not enforced on this kernel");
    return Ok(());
  }
  ensure!(status.success(), "the session child failed: {status}");
  let status = run_child("helper", &base)?.wait().map_err(err)?;
  ensure!(status.success(), "the helper child failed: {status}");

  // Only the memory folder got files: the layers, the creation lock and
  // the mark of those waiting for it.
  let mut files: Vec<String> = std::fs::read_dir(&l.memory)
    .map_err(err)?
    .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
    .collect();
  files.sort();
  println!("files in the memory folder: {files:?}");
  ensure!(
    files
      == [
        "agents",
        "global",
        "layers.lock",
        "layers.wait",
        "projects",
        "workspaces"
      ],
    "unexpected files: {files:?}"
  );
  ensure!(
    std::fs::read_dir(&l.outside).map_err(err)?.next().is_none(),
    "something was written outside"
  );
  let m = Memory::open(
    &l.memory,
    &Context::workspace(l.workspace()),
    MemoryAccess::read_only(),
    "check",
  )
  .map_err(err)?;
  let names: Vec<String> = m
    .list(RegionSet::ALL, false)
    .map_err(err)?
    .into_iter()
    .map(|f| format!("{}:{}", f.region, f.name))
    .collect();
  ensure!(
    names
      == [
        "workspace:helper-finding",
        "project:wal-under-landlock",
        "global:likes-tests",
      ],
    "stored: {names:?}"
  );
  println!("memory landlock: all checks passed");
  Ok(())
}

/// Restricted like a chook session: the database is created, written and
/// searched with only the project and the data folder accessible.
#[cfg(target_os = "linux")]
fn session_child(base: &Path) -> Result<(), String> {
  let l = Layout::new(base);
  let report = lockdown::restrict_session(&l.root, &l.data)
    .map_err(|e| format!("restrict: {e:#}"))?;
  println!("session child: {}", report.summary());
  if report.level == lockdown::Level::NotEnforced {
    std::process::exit(SKIPPED_EXIT);
  }
  ensure!(
    std::fs::write(l.outside.join("x"), "x").is_err(),
    "the restriction does not hold"
  );
  let mut m = Memory::open(
    &l.memory,
    &Context::project(l.project()),
    MemoryAccess::main(),
    "main",
  )
  .map_err(|e| format!("open under Landlock: {e:#}"))?;
  m.remember(RememberInput {
    body: "SQLite in WAL mode needs the -wal and -shm files next to the \
           database: the memory folder must be writable."
      .into(),
    importance: Some(2),
    ..input("wal-under-landlock", "the memory folder must be writable")
  })
  .map_err(err)?;
  m.remember(RememberInput {
    region: Some(RegionKind::Global),
    ..input("likes-tests", "the user wants tests seen to fail first")
  })
  .map_err(err)?;
  let found = m.recall("writable wal", RegionSet::ALL, 5).map_err(err)?;
  ensure!(found.len() == 1, "recall under Landlock: {}", found.len());
  // Each layer is a muninn database with its write-ahead log.
  ensure!(
    l.memory.join("global/collections/records/wal").is_dir(),
    "no global layer under Landlock"
  );
  // A database outside the allowed folders cannot be created.
  let refused = Memory::open(
    &l.outside.join("memory"),
    &Context::global(),
    MemoryAccess::main(),
    "x",
  );
  ensure!(
    refused.is_err(),
    "opened a database outside the data folder"
  );
  println!("session child: create, write, recall under Landlock: ok");
  Ok(())
}

/// Restricted like a helper: its clone, its own data folder, and the main
/// memory folder, nothing else of the main data folder.
#[cfg(target_os = "linux")]
fn helper_child(base: &Path) -> Result<(), String> {
  let l = Layout::new(base);
  // Opened before the lock, as chook does: that creates the helper's own
  // layers and tells which folders it writes and which it only reads.
  let mut m = Memory::open(
    &l.memory,
    &Context::workspace(l.workspace()).with_agent("proj-helper"),
    MemoryAccess::helper(),
    "proj-helper",
  )
  .map_err(|e| format!("open as helper: {e:#}"))?;
  let (write, read) = m.layer_dirs();
  ensure!(write.len() == 2, "the helper writes {write:?}");
  ensure!(read.len() == 2, "the helper reads {read:?}");
  let rules = lockdown::Rules::for_session(&l.clone, &l.ws_data)
    .with_extra(&read, &write);
  let report =
    lockdown::restrict_with(&rules).map_err(|e| format!("restrict: {e:#}"))?;
  println!("helper child: {}", report.summary());
  ensure!(
    std::fs::read_dir(&l.data).is_err(),
    "the helper can list the main data folder"
  );
  // The project layer's files cannot be changed, not even its lock.
  let project_dir = read
    .iter()
    .find(|d| d.starts_with(l.memory.join("projects")))
    .ok_or("no project layer")?;
  ensure!(
    std::fs::write(project_dir.join("x"), "x").is_err(),
    "the helper can write into the project layer"
  );
  ensure!(
    std::fs::OpenOptions::new()
      .write(true)
      .open(project_dir.join("LOCK"))
      .is_err(),
    "the helper can open the project layer for writing"
  );
  let found = m.recall("wal", RegionSet::ALL, 5).map_err(err)?;
  ensure!(found.len() == 1, "the helper does not see the project fact");
  m.remember(RememberInput {
    body: "Builds on [[wal-under-landlock]].".into(),
    ..input("helper-finding", "found by the helper")
  })
  .map_err(err)?;
  let refused = m.remember(RememberInput {
    region: Some(RegionKind::Project),
    ..input("helper-escape", "must not be stored")
  });
  ensure!(refused.is_err(), "the helper wrote to the project");
  m.remember(RememberInput {
    region: Some(RegionKind::Agent),
    ..input("helper-habit", "the helper's own way of working")
  })
  .map_err(err)?;
  println!("helper child: read project, write workspace under Landlock: ok");
  Ok(())
}

#[cfg(not(target_os = "linux"))]
fn session_child(_: &Path) -> Result<(), String> {
  Ok(())
}

#[cfg(not(target_os = "linux"))]
fn helper_child(_: &Path) -> Result<(), String> {
  Ok(())
}

/// One writer process and two reader processes on one database.
fn processes_parent() -> Result<(), String> {
  let temp = tempfile::tempdir().map_err(err)?;
  let base = temp.path().to_path_buf();
  // Created first, so the readers can open it read-only.
  drop(
    Memory::open(
      &base.join("memory"),
      &Context::project(ProjectRef::at(&base)),
      MemoryAccess::main(),
      "setup",
    )
    .map_err(err)?,
  );
  let started = Instant::now();
  let mut children = vec![
    ("reader", run_child("reader", &base)?),
    ("reader", run_child("reader", &base)?),
    ("writer", run_child("writer", &base)?),
  ];
  // All of them, so none still runs when the folder goes away.
  let mut failed = Vec::new();
  for (role, child) in &mut children {
    let status = child.wait().map_err(err)?;
    if !status.success() {
      failed.push(format!("a {role} process failed: {status}"));
    }
  }
  ensure!(failed.is_empty(), "{}", failed.join("; "));
  println!(
    "memory processes: 1 writer ({WRITES} facts, one transaction each) and \
     2 readers in {:.2?}: ok",
    started.elapsed()
  );
  Ok(())
}

fn writer_child(base: &Path) -> Result<(), String> {
  let mut m = Memory::open(
    &base.join("memory"),
    &Context::project(ProjectRef::at(base)),
    MemoryAccess::main(),
    "writer",
  )
  .map_err(err)?;
  for i in 0..WRITES {
    while_busy(|| {
      m.remember(RememberInput {
        body: format!("written by the writer process, number {i}"),
        ..input(&format!("fact-{i}"), "a fact from another process")
      })
    })?;
  }
  Ok(())
}

/// How long a process may get nowhere. How long the writer takes depends
/// on the disk (each fact is flushed to it), and one flushed write can
/// keep the others waiting for longer than the memory's busy timeout on
/// a busy disk; what must not happen is that a process stops getting
/// anywhere.
const STALL: Duration = Duration::from_secs(120);

/// Runs `f` again while it fails only because the memory is busy, for at
/// most [`STALL`].
fn while_busy<T>(
  mut f: impl FnMut() -> anyhow::Result<T>,
) -> Result<T, String> {
  let since = Instant::now();
  loop {
    match f() {
      Ok(v) => return Ok(v),
      Err(e)
        if format!("{e:#}").contains("the memory is busy")
          && since.elapsed() < STALL => {}
      Err(e) => return Err(format!("{e:#}")),
    }
  }
}

fn reader_child(base: &Path) -> Result<(), String> {
  let m = Memory::open(
    &base.join("memory"),
    &Context::project(ProjectRef::at(base)),
    MemoryAccess::read_only(),
    "reader",
  )
  .map_err(err)?;
  let mut grew = Instant::now();
  let (mut last, mut rounds) = (0, 0);
  loop {
    let n = while_busy(|| m.list(RegionSet::ALL, false))?.len();
    ensure!(n >= last, "count went back from {last} to {n}");
    while_busy(|| m.recall("writer process", RegionSet::ALL, 8))?;
    if n > last {
      grew = Instant::now();
    }
    last = n;
    rounds += 1;
    if n == WRITES {
      println!(
        "reader {}: {rounds} rounds, saw every fact",
        std::process::id()
      );
      return Ok(());
    }
    ensure!(
      grew.elapsed() < STALL,
      "the writer got nowhere for {} s ({n} of {WRITES} facts)",
      STALL.as_secs()
    );
  }
}

const WORDS: &[&str] = &[
  "build",
  "cache",
  "release",
  "landlock",
  "sandbox",
  "token",
  "provider",
  "helper",
  "workspace",
  "merge",
  "commit",
  "signing",
  "theme",
  "render",
  "markdown",
  "stream",
  "retry",
  "timeout",
  "config",
  "keyring",
  "audit",
  "permission",
  "network",
  "proxy",
  "model",
  "budget",
  "usage",
  "editor",
  "clipboard",
  "wayland",
  "windows",
  "linux",
  "musl",
  "zig",
  "cargo",
  "clippy",
  "format",
  "test",
  "bench",
  "schema",
  "migration",
  "index",
  "recall",
  "memory",
  "graph",
  "edge",
  "entity",
  "fact",
  "region",
  "project",
  "global",
  "session",
  "export",
  "import",
  "secret",
  "pattern",
];

/// A vocabulary: the common words above, then `extra` made-up ones.
fn vocabulary(extra: usize) -> Vec<String> {
  let syllables = ["ka", "lo", "mi", "ne", "ru", "sa", "ti", "vo", "ze", "qu"];
  let mut words: Vec<String> = WORDS.iter().map(|w| w.to_string()).collect();
  for i in 0..extra {
    let mut n = i + 10;
    let mut word = String::new();
    while n > 0 {
      word.push_str(syllables[n % 10]);
      n /= 10;
    }
    words.push(word);
  }
  words
}

/// Facts with pseudo-random words (Zipf-like: word `r` is picked about
/// `1/r` as often as the first), some links and file mentions.
fn fill(
  m: &mut Memory,
  from: usize,
  to: usize,
  vocab: &[String],
) -> Result<(), String> {
  let mut state: u64 = 0x9e37_79b9 ^ from as u64;
  let n = vocab.len() as f64;
  let mut word = || {
    state = state
      .wrapping_mul(6_364_136_223_846_793_005)
      .wrapping_add(1_442_695_040_888_963_407);
    let u = (state >> 11) as f64 / (1u64 << 53) as f64;
    let rank = (n.powf(u) as usize).saturating_sub(1).min(vocab.len() - 1);
    vocab[rank].as_str()
  };
  m.batch(|m| {
    for i in from..to {
      let description = (0..8).map(|_| word()).collect::<Vec<_>>().join(" ");
      let mut body = (0..40).map(|_| word()).collect::<Vec<_>>().join(" ");
      if i > 0 && i % 3 == 0 {
        body.push_str(&format!(" see [[fact-{}]]", i - 1));
      }
      if i % 10 == 0 {
        body.push_str(&format!(" in src/mod{}.rs", i % 50));
      }
      m.remember(RememberInput {
        body,
        importance: Some((i % 4) as u8),
        ..input(&format!("fact-{i}"), &description)
      })?;
    }
    Ok(())
  })
  .map_err(err)
}

fn percentile(sorted: &[Duration], p: f64) -> Duration {
  let i = ((sorted.len() as f64 - 1.0) * p).round() as usize;
  sorted[i]
}

fn bench() -> Result<(), String> {
  if std::env::var_os("CHOOK_MEMORY_BENCH").is_none() {
    println!("memory bench: skipped (set CHOOK_MEMORY_BENCH=1)");
    return Ok(());
  }
  // A realistic vocabulary, then the worst case: every fact made of the
  // same few dozen words, so every query matches nearly everything.
  bench_with(
    "vocabulary 3,056 words",
    &vocabulary(3_000),
    &[5_000, 50_000],
  )?;
  bench_with("vocabulary 56 words (worst case)", &vocabulary(0), &[5_000])
}

fn bench_with(
  label: &str,
  vocab: &[String],
  sizes: &[usize],
) -> Result<(), String> {
  let temp = tempfile::tempdir().map_err(err)?;
  let dir = temp.path().join("memory");
  let ctx = Context::project(ProjectRef::at(temp.path()));
  let mut m =
    Memory::open(&dir, &ctx, MemoryAccess::main(), "bench").map_err(err)?;
  let queries = [
    "build cache",
    "landlock sandbox network",
    "how does signing work for commits",
    "src/mod20.rs",
    "keyring provider token",
    "zig musl release",
    "graph edge entity",
    "wayland clipboard",
    "kalo mine",
    "rusa tivo zeku",
  ];
  let mut filled = 0;
  for &size in sizes {
    let started = Instant::now();
    fill(&mut m, filled, size, vocab)?;
    let fill_time = started.elapsed();
    let before = filled;
    filled = size;
    drop(m);
    let started = Instant::now();
    m = Memory::open(&dir, &ctx, MemoryAccess::main(), "bench").map_err(err)?;
    let cold = started.elapsed();
    let mut times = Vec::new();
    for round in 0..50 {
      for q in queries {
        let started = Instant::now();
        let found = m.recall(q, RegionSet::ALL, 8).map_err(err)?;
        times.push(started.elapsed());
        // The common words are in every vocabulary.
        let common = WORDS.iter().any(|w| q.contains(w));
        ensure!(round > 0 || !common || !found.is_empty(), "nothing for {q}");
      }
    }
    times.sort();
    let started = Instant::now();
    let index = m.index(8_000).map_err(err)?;
    let index_time = started.elapsed();
    let bytes = m.stats().map_err(err)?.store.bytes;
    println!(
      "memory bench ({label}): {size} facts: insert {:.2?} ({} new), cold open \
       {cold:.2?}, recall p50 {:.2?} p95 {:.2?} max {:.2?} ({} queries), \
       index(8000) {index_time:.2?} ({} chars), {} KiB on disk",
      fill_time,
      size - before,
      percentile(&times, 0.5),
      percentile(&times, 0.95),
      times[times.len() - 1],
      times.len(),
      index.chars().count(),
      bytes / 1024
    );
  }
  Ok(())
}
