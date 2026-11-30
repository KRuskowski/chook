//! The AppContainer sandbox on Windows (chook-core/src/appcontainer.rs):
//! a process started in a session's AppContainer reaches exactly the
//! folders granted to it, cannot start programs, and leaves no access
//! entries, profile or record behind, not even after a crash.
//!
//! Runs without the test harness: the binary starts copies of itself in
//! the AppContainer (`--probe`) and as a warden that crashes (`--crash`).
//! With `CHOOK_TEST_UNCONFINED=1` the probe runs as an ordinary process
//! instead, and the checks must fail: that shows they test the sandbox.
//! Elsewhere than on Windows there is nothing to test.

#[cfg(not(windows))]
fn main() {
  println!("the AppContainer tests run on Windows only");
}

#[cfg(windows)]
fn main() {
  windows::main();
}

#[cfg(windows)]
mod windows {
  use std::ffi::OsString;
  use std::path::{Path, PathBuf};

  use chook_core::appcontainer::{
    self, Access, Grant, Seal, Session, entries_for, loopback_host,
    profile_folder, quote_arg,
  };

  type Test = fn() -> Result<(), String>;

  /// `BUILTIN\Users`, for an entry of the user's own that must survive.
  const USERS: &str = "S-1-5-32-545";

  /// The folders of one test run, removed at the end.
  struct Fixture {
    base: PathBuf,
  }

  impl Fixture {
    fn new(name: &str) -> Fixture {
      let base = std::env::temp_dir()
        .join(format!("chook-ac-{}-{name}", std::process::id()));
      let _ = std::fs::remove_dir_all(&base);
      for dir in ["proj/sub", "outside", "ro", "data"] {
        std::fs::create_dir_all(base.join(dir)).unwrap();
      }
      std::fs::write(base.join("proj/in.txt"), "inside").unwrap();
      std::fs::write(base.join("proj/sub/deep.txt"), "deep").unwrap();
      std::fs::write(base.join("outside/secret.txt"), "secret").unwrap();
      std::fs::write(base.join("ro/r.txt"), "read me").unwrap();
      std::fs::write(base.join("data/config.toml"), "key = 1").unwrap();
      std::fs::write(base.join("data/other.txt"), "data").unwrap();
      Fixture { base }
    }

    fn path(&self, rel: &str) -> PathBuf {
      self.base.join(rel)
    }
  }

  impl Drop for Fixture {
    fn drop(&mut self) {
      let _ = std::fs::remove_dir_all(&self.base);
    }
  }

  /// One file operation in the probe: `r` read, `w` create, `l` list,
  /// `a` replace through a temporary file and a rename, `x` start a
  /// program (the path is ignored).
  fn op(kind: &str, path: &Path) -> String {
    format!("{kind}:{}", path.display())
  }

  /// In the AppContainer: runs `ops` and writes one line per operation,
  /// `ok` or `denied <error>`, to `results`.
  fn probe(args: &[String]) {
    // What the warden hands over (see abbreviated_paths_...).
    if let Ok(text) = std::env::var(KNOWN_ENV) {
      chook_core::paths::add_known(serde_json::from_str(&text).unwrap());
    }
    let results = PathBuf::from(&args[0]);
    let mut out = String::new();
    for spec in &args[1..] {
      let (kind, path) = spec.split_once(':').unwrap();
      let path = Path::new(path);
      let result = match kind {
        "r" => std::fs::read(path).map(drop),
        "w" => std::fs::write(path, "written"),
        "l" => std::fs::read_dir(path).map(drop),
        "a" => {
          let tmp = path.with_extension("tmp");
          std::fs::write(&tmp, "replaced")
            .and_then(|()| std::fs::rename(&tmp, path))
        }
        "x" => std::process::Command::new("cmd")
          .args(["/c", "exit 0"])
          .status()
          .map(drop),
        "t" => scratch_probe(path),
        "p" => chook_core::paths::canonical(path).map(drop),
        "n" => long_path_name(path),
        "s" => spelled_out(path),
        _ => Ok(()),
      };
      match result {
        Ok(()) => out.push_str(&format!("{spec} => ok\n")),
        Err(e) => out.push_str(&format!("{spec} => denied {e}\n")),
      }
    }
    std::fs::write(results, out).unwrap();
  }

  /// `s`: whether chook spells out every abbreviated part of `path`.
  fn spelled_out(path: &Path) -> std::io::Result<()> {
    let long = chook_core::paths::long(path);
    if long.to_string_lossy().contains('~') || !long.exists() {
      return Err(std::io::Error::other(format!(
        "not spelled out: {}",
        long.display()
      )));
    }
    Ok(())
  }

  /// `n`: what Windows' GetLongPathNameW says about `path`.
  fn long_path_name(path: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    let wide: Vec<u16> =
      path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut buf = vec![0u16; 1024];
    // SAFETY: NUL-terminated input; the buffer holds `buf.len()` units.
    let n = unsafe {
      windows_sys::Win32::Storage::FileSystem::GetLongPathNameW(
        wide.as_ptr(),
        buf.as_mut_ptr(),
        buf.len() as u32,
      )
    };
    if n == 0 {
      return Err(std::io::Error::last_os_error());
    }
    Ok(())
  }

  /// `path` as GetShortPathNameW gives it.
  fn short_path(path: &Path) -> PathBuf {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let wide: Vec<u16> =
      path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut buf = vec![0u16; 1024];
    // SAFETY: NUL-terminated input; the buffer holds `buf.len()` units.
    let n = unsafe {
      windows_sys::Win32::Storage::FileSystem::GetShortPathNameW(
        wide.as_ptr(),
        buf.as_mut_ptr(),
        buf.len() as u32,
      )
    };
    assert!(n != 0 && (n as usize) < buf.len());
    PathBuf::from(OsString::from_wide(&buf[..n as usize]))
  }

  /// `t`: chook's temporary folder in data folder `data`, as a session
  /// uses it: created (sweeping what crashed sessions left), a file and a
  /// folder in it, a file replaced through a sibling, and removed at the
  /// end.
  fn scratch_probe(data: &Path) -> std::io::Result<()> {
    use chook_core::scratch;
    let fail = |what: &str| Err(std::io::Error::other(what.to_string()));
    let root = scratch::init(data)?;
    if !root.starts_with(data.join(scratch::DATA_SUBDIR)) {
      return fail("the folder is not in the data folder");
    }
    let f = scratch::file("probe", "txt")?;
    std::fs::write(f.path(), "scratch")?;
    if std::fs::read_to_string(f.path())? != "scratch" {
      return fail("the file did not read back");
    }
    let d = scratch::dir("probe")?;
    std::fs::write(d.path().join("inner"), "x")?;
    drop(d);
    drop(f);
    scratch::atomic_write(&data.join("conv.json"), b"{}")?;
    scratch::cleanup();
    if root.exists() {
      return fail("the folder is still there after the end");
    }
    Ok(())
  }

  /// Runs the probe in `session` (or unconfined, see the module docs) and
  /// returns its result lines.
  fn run_probe(session: &Session, results: &Path, ops: &[String]) -> String {
    run_probe_with(session, results, ops, &[])
  }

  /// [`run_probe`] with more environment variables.
  fn run_probe_with(
    session: &Session,
    results: &Path,
    ops: &[String],
    env: &[(OsString, OsString)],
  ) -> String {
    let exe = std::env::current_exe().unwrap();
    let mut args: Vec<OsString> = vec!["--probe".into(), results.into()];
    args.extend(ops.iter().map(OsString::from));
    if std::env::var_os("CHOOK_TEST_UNCONFINED").is_some() {
      let status = std::process::Command::new(&exe)
        .args(&args)
        .envs(env.iter().cloned())
        .status();
      assert!(status.unwrap().success());
    } else {
      let mut line = quote_arg(exe.as_os_str());
      for a in &args {
        line.push(" ");
        line.push(quote_arg(a));
      }
      let child = session.spawn(&exe, &line, env, &[]).unwrap();
      assert_eq!(child.wait(), 0, "the probe failed");
    }
    std::fs::read_to_string(results).unwrap()
  }

  fn expect(results: &str, spec: &str, ok: bool) -> Result<(), String> {
    let line = results
      .lines()
      .find(|l| l.starts_with(&format!("{spec} =>")))
      .ok_or_else(|| format!("no result for {spec}"))?;
    if line.ends_with("=> ok") == ok {
      Ok(())
    } else {
      Err(format!(
        "expected {} for {spec}, got: {line}",
        if ok { "success" } else { "access denied" }
      ))
    }
  }

  /// The paths the probe is handed, as chook's warden hands them over.
  const KNOWN_ENV: &str = "CHOOK_TEST_KNOWN_PATHS";

  /// Windows can give a folder an abbreviated (8.3) second name, and
  /// `TEMP` uses them for long user names (`C:\Users\RUNNER~1`). Inside
  /// the AppContainer Windows refuses to spell them out, so the sandbox
  /// takes the long forms that the unconfined process found and handed
  /// over (chook_core::paths::known); without them it cannot.
  fn abbreviated_paths_use_what_the_warden_spelled_out() -> Result<(), String> {
    let f = Fixture::new("short");
    std::fs::create_dir_all(f.path("averylongfoldername/inner")).unwrap();
    std::fs::write(f.path("averylongfoldername/inner/f.txt"), "x").unwrap();
    let long = chook_core::paths::canonical(f.path("averylongfoldername"))
      .map_err(|e| e.to_string())?;
    let short = short_path(&long);
    if !short.to_string_lossy().contains('~') {
      println!(
        "skipped: this volume gives folders no abbreviated (8.3) names; \
         see `fsutil 8dot3name query`"
      );
      return Ok(());
    }
    // Unconfined, as chook's warden does it before the sandbox starts.
    let spelled = chook_core::paths::long(&short.join("inner"));
    if spelled != long.join("inner") {
      return Err(format!(
        "{} was spelled out as {}",
        short.display(),
        spelled.display()
      ));
    }
    let known = serde_json::to_string(&chook_core::paths::known()).unwrap();
    let session = Session::create(
      "test",
      &[Grant::new(&long, Access::ReadWrite), exe_grant()],
      &[],
    )
    .map_err(|e| format!("{e:#}"))?;
    let inner = short.join("inner");
    let ops = [op("n", &inner), op("s", &inner), op("p", &inner)];
    let results = long.join("results.txt");
    let alone = run_probe(&session, &results, &ops);
    let handed = run_probe_with(
      &session,
      &results,
      &ops,
      &[(KNOWN_ENV.into(), known.into())],
    );
    session.close().map_err(|e| format!("{e:#}"))?;
    // Windows' own way is refused in the AppContainer, so on its own the
    // sandbox cannot spell the path out...
    expect(&alone, &op("n", &inner), false)?;
    expect(&alone, &op("s", &inner), false)?;
    // ...and with what the warden found it can, and uses it.
    expect(&handed, &op("s", &inner), true)?;
    expect(&handed, &op("p", &inner), true)?;
    Ok(())
  }

  fn exe_grant() -> Grant {
    Grant::new(std::env::current_exe().unwrap(), Access::Execute)
  }

  fn confined_process_is_held_to_its_folders() -> Result<(), String> {
    let f = Fixture::new("held");
    let session = Session::create(
      "test",
      &[
        Grant::new(f.path("proj"), Access::ReadWrite),
        Grant::new(f.path("ro"), Access::ReadOnly),
        exe_grant(),
      ],
      &[],
    )
    .map_err(|e| format!("{e:#}"))?;
    let checks = [
      (op("r", &f.path("proj/in.txt")), true),
      (op("r", &f.path("proj/sub/deep.txt")), true),
      (op("w", &f.path("proj/sub/new.txt")), true),
      (op("a", &f.path("proj/in.txt")), true),
      (op("l", &f.path("proj")), true),
      (op("r", &f.path("ro/r.txt")), true),
      (op("w", &f.path("ro/new.txt")), false),
      (op("r", &f.path("outside/secret.txt")), false),
      (op("w", &f.path("outside/new.txt")), false),
      (op("l", &f.path("outside")), false),
      (op("x", Path::new("cmd")), false),
    ];
    let ops: Vec<String> = checks.iter().map(|(o, _)| o.clone()).collect();
    let results = run_probe(&session, &f.path("proj/results.txt"), &ops);
    let outcome = checks
      .iter()
      .try_for_each(|(spec, ok)| expect(&results, spec, *ok));
    session.close().map_err(|e| format!("{e:#}"))?;
    outcome?;
    if f.path("outside/new.txt").exists() {
      return Err("the probe wrote outside its folders".into());
    }
    Ok(())
  }

  /// The confined session keeps its temporary files in the data folder
  /// granted to it (`%APPDATA%\chook\tmp\<id>`): it creates the folder,
  /// uses and removes it, and removes what a crashed session left, while
  /// the system's temporary folder stays out of reach.
  fn confined_process_uses_its_temporary_folder() -> Result<(), String> {
    let f = Fixture::new("scratch");
    let config = f.path("data/config.toml");
    let session = Session::create(
      "test",
      &[Grant::new(f.path("data"), Access::ReadWrite), exe_grant()],
      &[Seal::file(&config), Seal::folder(f.path("data/sandbox"))],
    )
    .map_err(|e| format!("{e:#}"))?;
    let system_temp = std::env::temp_dir()
      .join(format!("chook-ac-{}-system-temp.txt", std::process::id()));
    let checks = [
      (op("t", &f.path("data")), true),
      (op("w", &system_temp), false),
    ];
    let ops: Vec<String> = checks.iter().map(|(o, _)| o.clone()).collect();
    // First without a tmp folder: the session creates it.
    let first = run_probe(&session, &f.path("data/results.txt"), &ops);
    // Then with what a crashed session left: an unlocked, old folder.
    let crashed = f.path("data/tmp/4194305-00112233445566ff");
    std::fs::create_dir_all(&crashed).map_err(|e| e.to_string())?;
    std::fs::write(crashed.join("prompt-0123456789abcdef.md"), "left")
      .map_err(|e| e.to_string())?;
    let lock = crashed.join(".lock");
    std::fs::write(&lock, "").map_err(|e| e.to_string())?;
    std::fs::OpenOptions::new()
      .write(true)
      .open(&lock)
      .and_then(|l| {
        l.set_modified(
          std::time::SystemTime::now() - std::time::Duration::from_secs(3600),
        )
      })
      .map_err(|e| e.to_string())?;
    let second = run_probe(&session, &f.path("data/results.txt"), &ops);
    let outcome = checks.iter().try_for_each(|(spec, ok)| {
      expect(&first, spec, *ok).and_then(|()| expect(&second, spec, *ok))
    });
    session.close().map_err(|e| format!("{e:#}"))?;
    let wrote_system_temp = system_temp.exists();
    let _ = std::fs::remove_file(&system_temp);
    outcome?;
    if wrote_system_temp {
      return Err("the probe wrote to the system temporary folder".into());
    }
    if crashed.exists() {
      return Err("the crashed session's folder is still there".into());
    }
    let left: Vec<_> = std::fs::read_dir(f.path("data/tmp"))
      .map_err(|e| e.to_string())?
      .flatten()
      .map(|e| e.file_name())
      .collect();
    if !left.is_empty() {
      return Err(format!("left in the tmp folder: {left:?}"));
    }
    Ok(())
  }

  fn sealed_files_stay_out_of_reach() -> Result<(), String> {
    let f = Fixture::new("sealed");
    let config = f.path("data/config.toml");
    let session = Session::create(
      "test",
      &[
        Grant::new(f.path("data"), Access::ReadWrite),
        Grant::new(f.path("data/CHOOK.md"), Access::ReadOnly),
        exe_grant(),
      ],
      &[
        Seal::file(&config),
        Seal::file(f.path("data/CHOOK.md")),
        Seal::folder(f.path("data/keys")),
      ],
    )
    .map_err(|e| format!("{e:#}"))?;
    let checks = [
      (op("r", &f.path("data/other.txt")), true),
      (op("r", &config), false),
      (op("a", &config), false),
      // Missing before, so created and sealed: not the sandbox's to make.
      (op("w", &f.path("data/keys/planted")), false),
      // Sealed, but granted for reading on its own.
      (op("r", &f.path("data/CHOOK.md")), true),
      (op("a", &f.path("data/CHOOK.md")), false),
    ];
    let ops: Vec<String> = checks.iter().map(|(o, _)| o.clone()).collect();
    let results = run_probe(&session, &f.path("data/results.txt"), &ops);
    let outcome = checks
      .iter()
      .try_for_each(|(spec, ok)| expect(&results, spec, *ok));
    session.close().map_err(|e| format!("{e:#}"))?;
    outcome
  }

  /// The supervisor writing the user's instruction file for a confined
  /// session (`instruction_files::write_checked` with `seal`): the new
  /// file is sealed again, so the session cannot change what the next
  /// unconfined start reads. The control file, written the same way but
  /// without the seal, is the session's to change: that shows the probe
  /// would see a missing seal.
  fn instructions_written_for_the_session_stay_sealed() -> Result<(), String> {
    use chook_core::instruction_files::{Written, revision, write_checked};
    let f = Fixture::new("instr");
    let file = f.path("data/CHOOK.md");
    let control = f.path("data/control.md");
    let session = Session::create(
      "test",
      &[
        Grant::new(f.path("data"), Access::ReadWrite),
        Grant::new(&file, Access::ReadOnly),
        exe_grant(),
      ],
      &[Seal::file(&file)],
    )
    .map_err(|e| format!("{e:#}"))?;
    // The seal left an empty placeholder: the revision of nothing.
    let text = "Answer in German.\n";
    let saved = write_checked(&file, text, &revision(b""), true)
      .map_err(|e| format!("{e:#}"))?;
    if !matches!(saved, Written::Saved(_)) {
      return Err(format!("not saved: {saved:?}"));
    }
    write_checked(&control, "x", &revision(b""), false)
      .map_err(|e| format!("{e:#}"))?;
    let left =
      entries_for(&file, &session.sid()).map_err(|e| format!("{e:#}"))?;
    let checks = [
      (op("w", &file), false),
      (op("a", &file), false),
      (op("w", &control), true),
    ];
    let ops: Vec<String> = checks.iter().map(|(o, _)| o.clone()).collect();
    let results = run_probe(&session, &f.path("data/results.txt"), &ops);
    let outcome = checks
      .iter()
      .try_for_each(|(spec, ok)| expect(&results, spec, *ok))
      .and_then(|()| {
        if left > 0 {
          return Err(format!("{left} entries for the session on CHOOK.md"));
        }
        match std::fs::read_to_string(&file) {
          Ok(t) if t == text => Ok(()),
          other => Err(format!("CHOOK.md changed: {other:?}")),
        }
      });
    session.close().map_err(|e| format!("{e:#}"))?;
    outcome
  }

  /// Fails with what is left of `sid` and `profile` below `paths`.
  fn nothing_left(
    sid: &str,
    profile: &str,
    paths: &[PathBuf],
  ) -> Result<(), String> {
    for p in paths {
      let n = entries_for(p, sid).map_err(|e| format!("{e:#}"))?;
      if n > 0 {
        return Err(format!("{n} entries for {sid} left on {}", p.display()));
      }
    }
    if profile_folder(profile).is_some_and(|p| p.exists()) {
      return Err(format!("the profile {profile} is still there"));
    }
    let records = ledger_records();
    if !records.is_empty() {
      return Err(format!("records left: {records:?}"));
    }
    Ok(())
  }

  fn ledger_records() -> Vec<String> {
    let dir = chook_core::config::config_path()
      .unwrap()
      .parent()
      .unwrap()
      .join("sandbox");
    std::fs::read_dir(dir)
      .map(|d| {
        d.flatten()
          .map(|e| e.file_name().to_string_lossy().into_owned())
          .filter(|n| n.ends_with(".json"))
          .collect()
      })
      .unwrap_or_default()
  }

  fn grants_are_taken_back_on_close() -> Result<(), String> {
    let f = Fixture::new("close");
    let keep = f.path("proj/in.txt");
    let icacls = std::process::Command::new("icacls")
      .arg(&keep)
      .arg("/grant")
      .arg(format!("*{USERS}:R"))
      .output()
      .map_err(|e| e.to_string())?;
    if !icacls.status.success() {
      return Err("icacls failed".into());
    }
    let before = entries_for(&keep, USERS).map_err(|e| format!("{e:#}"))?;
    let session = Session::create(
      "test",
      &[
        Grant::new(f.path("proj"), Access::ReadWrite),
        Grant::new(f.path("ro"), Access::ReadOnly),
        exe_grant(),
      ],
      &[],
    )
    .map_err(|e| format!("{e:#}"))?;
    let (sid, profile) = (session.sid(), session.profile().to_string());
    let granted = entries_for(&f.path("proj/sub/deep.txt"), &sid)
      .map_err(|e| format!("{e:#}"))?;
    if granted == 0 {
      return Err("the grant did not reach the files below".into());
    }
    session.close().map_err(|e| format!("{e:#}"))?;
    nothing_left(
      &sid,
      &profile,
      &[
        f.path("proj"),
        f.path("proj/in.txt"),
        f.path("proj/sub/deep.txt"),
        f.path("ro/r.txt"),
        std::env::current_exe().unwrap(),
      ],
    )?;
    let after = entries_for(&keep, USERS).map_err(|e| format!("{e:#}"))?;
    if after != before {
      return Err(format!(
        "the file's own entry changed: {before} entries before, {after} after"
      ));
    }
    Ok(())
  }

  /// A warden that dies with its grants in place.
  fn crash(args: &[String]) {
    let proj = PathBuf::from(&args[0]);
    let session = Session::create(
      "test",
      &[Grant::new(&proj, Access::ReadWrite), exe_grant()],
      &[],
    )
    .unwrap();
    std::fs::write(
      proj.join("crashed.txt"),
      format!("{}\n{}", session.sid(), session.profile()),
    )
    .unwrap();
    session.abandon();
    std::process::abort();
  }

  fn crashed_sessions_are_cleaned_up_on_the_next_start() -> Result<(), String> {
    let f = Fixture::new("crash");
    let proj = f.path("proj");
    let status = std::process::Command::new(std::env::current_exe().unwrap())
      .arg("--crash")
      .arg(&proj)
      .status()
      .map_err(|e| e.to_string())?;
    if status.success() {
      return Err("the crashing warden did not crash".into());
    }
    let text = std::fs::read_to_string(proj.join("crashed.txt"))
      .map_err(|e| e.to_string())?;
    let (sid, profile) = text.split_once('\n').unwrap();
    let left = entries_for(&proj, sid).map_err(|e| format!("{e:#}"))?;
    if left == 0 || ledger_records().is_empty() {
      return Err("the crash left nothing behind to clean up".into());
    }
    let cleaned =
      appcontainer::cleanup_stale().map_err(|e| format!("{e:#}"))?;
    if cleaned != 1 {
      return Err(format!("cleaned up {cleaned} sessions, expected 1"));
    }
    nothing_left(
      sid,
      profile,
      &[
        proj.clone(),
        proj.join("in.txt"),
        std::env::current_exe().unwrap(),
      ],
    )
  }

  fn loopback_providers_are_recognized() -> Result<(), String> {
    for url in [
      "http://localhost:11434/v1",
      "http://127.0.0.1:8080",
      "http://[::1]:8080/v1",
      "localhost:3128",
      "http://0.0.0.0:11434",
    ] {
      if loopback_host(url).is_none() {
        return Err(format!("{url} is this computer"));
      }
    }
    for url in ["https://api.openai.com/v1", "http://192.0.2.5:8080/v1"] {
      if loopback_host(url).is_some() {
        return Err(format!("{url} is not this computer"));
      }
    }
    Ok(())
  }

  pub fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args.get(1).map(String::as_str) {
      Some("--probe") => {
        probe(&args[2..]);
        return;
      }
      Some("--crash") => {
        crash(&args[2..]);
      }
      _ => {}
    }
    // The records and seals go next to the config file: a throw-away one.
    let cfg = std::env::temp_dir()
      .join(format!("chook-ac-{}-config", std::process::id()));
    std::fs::create_dir_all(&cfg).unwrap();
    // SAFETY: no other thread runs yet.
    unsafe {
      std::env::set_var(
        chook_core::config::CONFIG_ENV,
        cfg.join("config.toml"),
      );
    }
    let tests: [(&str, Test); 8] = [
      (
        "abbreviated_paths_use_what_the_warden_spelled_out",
        abbreviated_paths_use_what_the_warden_spelled_out,
      ),
      (
        "confined_process_is_held_to_its_folders",
        confined_process_is_held_to_its_folders,
      ),
      (
        "confined_process_uses_its_temporary_folder",
        confined_process_uses_its_temporary_folder,
      ),
      (
        "sealed_files_stay_out_of_reach",
        sealed_files_stay_out_of_reach,
      ),
      (
        "instructions_written_for_the_session_stay_sealed",
        instructions_written_for_the_session_stay_sealed,
      ),
      (
        "grants_are_taken_back_on_close",
        grants_are_taken_back_on_close,
      ),
      (
        "crashed_sessions_are_cleaned_up_on_the_next_start",
        crashed_sessions_are_cleaned_up_on_the_next_start,
      ),
      (
        "loopback_providers_are_recognized",
        loopback_providers_are_recognized,
      ),
    ];
    let mut failed = 0;
    for (name, test) in tests {
      match test() {
        Ok(()) => println!("test {name} ... ok"),
        Err(e) => {
          println!("test {name} ... FAILED: {e}");
          failed += 1;
        }
      }
    }
    let _ = std::fs::remove_dir_all(&cfg);
    println!(
      "\ntest result: {}. {} passed; {failed} failed",
      if failed == 0 { "ok" } else { "FAILED" },
      tests.len() - failed
    );
    if failed > 0 {
      std::process::exit(1);
    }
  }
}
