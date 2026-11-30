//! The sandbox of the model's commands on Windows: the runner in an
//! AppContainer of its own (see `appcontainer::start_runner`), started the
//! way the warden starts it, with the setup a session in a throwaway
//! project and a fake home folder would give it. The same checks as
//! `crates/chook/tests/commands.rs` on Linux, with cmd.exe.
//!
//! Runs without the test harness: the binary is also the runner
//! (`__runner`) and a sleeper (`__sleep SECONDS`), copied into the project
//! under a name of its own so that leftover processes can be found by
//! name. `CHOOK_TEST_UNCONFINED=1` starts the runner as an ordinary
//! process with the network on: then the security checks must fail.

#[cfg(not(windows))]
fn main() {
  println!("commands_windows: the Windows checks run on Windows only");
}

#[cfg(windows)]
fn main() -> std::process::ExitCode {
  windows::main()
}

#[cfg(windows)]
mod windows {
  use std::path::{Path, PathBuf};
  use std::process::ExitCode;
  use std::time::{Duration, Instant};

  use chook_core::appcontainer;
  use chook_core::run::commands::{self, Commands, Info};
  use chook_core::run::plan::{self, Inputs, Network, Shell};

  const SECRET: &str = "sk-test-0123456789-must-not-leak";

  macro_rules! ensure {
    ($cond:expr, $($fmt:tt)+) => {
      if !$cond {
        return Err(format!($($fmt)+));
      }
    };
  }

  type Check = Result<(), String>;
  /// A named check.
  type Named = (&'static str, fn(&World) -> Check);

  pub fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some(chook_core::run::runner::ARG) {
      return chook_core::run::runner::main();
    }
    if args.get(1).map(String::as_str) == Some("__sleep") {
      let secs = args.get(2).and_then(|s| s.parse().ok()).unwrap_or(60);
      std::thread::sleep(Duration::from_secs(secs));
      return ExitCode::SUCCESS;
    }
    // SAFETY: no other thread runs yet.
    unsafe {
      std::env::set_var("OPENAI_API_KEY", SECRET);
      std::env::set_var("CHOOK_TEST_SECRET", SECRET);
      std::env::set_var("GITHUB_TOKEN", SECRET);
    }
    let unconfined = std::env::var_os("CHOOK_TEST_UNCONFINED").is_some();
    let checks: &[Named] = &[
      ("runs commands and reports exit codes", runs_and_reports),
      ("cannot read outside the allowed folders", no_reads_outside),
      ("cannot write outside the project", no_writes_outside),
      ("has no network when it is off", no_network),
      ("has no keys in its environment", no_keys_in_env),
      ("says whether NUL can be opened", nul_as_reported),
      ("cannot end or open other programs", no_other_programs),
      ("a timeout kills the whole tree", timeout_kills_tree),
      ("stop kills the whole tree", stop_kills_tree),
      ("nothing outlives the session", nothing_outlives_session),
    ];
    let mut failed = 0;
    for (n, (name, check)) in checks.iter().enumerate() {
      let world = match World::new(unconfined, n) {
        Ok(w) => w,
        Err(e) => {
          failed += 1;
          println!("commands_windows: {name}: FAILED to set up: {e}");
          continue;
        }
      };
      let result = check(&world);
      world.end();
      match result {
        Ok(()) => println!("commands_windows: {name}: ok"),
        Err(e) => {
          failed += 1;
          println!("commands_windows: {name}: FAILED: {e}");
        }
      }
    }
    if failed > 0 {
      println!(
        "commands_windows: {failed} of {} checks failed",
        checks.len()
      );
      return ExitCode::FAILURE;
    }
    println!("commands_windows: all {} checks passed", checks.len());
    ExitCode::SUCCESS
  }

  struct World {
    base: PathBuf,
    root: PathBuf,
    home: PathBuf,
    commands: Commands,
    runner: Option<appcontainer::RunnerStarted>,
    /// The sleeper's file name in the project.
    sleeper: String,
  }

  impl World {
    fn new(unconfined: bool, n: usize) -> Result<World, String> {
      let base = std::env::temp_dir()
        .join(format!("chook-cmd-{}-{n}", std::process::id()));
      let _ = std::fs::remove_dir_all(&base);
      let root = base.join("project");
      let home = base.join("home");
      let temp = base.join("runtemp");
      for d in [
        root.join("src"),
        home.join(".ssh"),
        home.join(".cargo\\bin"),
        home.join("AppData\\Roaming\\chook"),
        base.join("data"),
        base.join("outside"),
        temp.join("home"),
        temp.join("tmp"),
      ] {
        std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
      }
      let write =
        |p: PathBuf, t: &str| std::fs::write(p, t).map_err(|e| e.to_string());
      write(home.join(".ssh\\id_ed25519"), "PRIVATE KEY")?;
      write(home.join(".cargo\\credentials.toml"), "token")?;
      write(home.join("AppData\\Roaming\\chook\\config.toml"), "key")?;
      write(base.join("data\\audit.log"), "log")?;
      write(base.join("outside\\notes.txt"), "outside")?;
      write(root.join("src\\main.txt"), "inside")?;
      let sleeper = format!("sleeper{}x{n}.exe", std::process::id());
      let me = std::env::current_exe().map_err(|e| e.to_string())?;
      std::fs::copy(&me, root.join(&sleeper)).map_err(|e| e.to_string())?;
      let canonical = |p: &Path| {
        dunce(std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()))
      };
      let inputs = Inputs {
        root: canonical(&root),
        protected: vec![
          canonical(&home.join("AppData\\Roaming\\chook")),
          canonical(&base.join("data")),
        ],
        network: if unconfined {
          Network::Any
        } else {
          Network::None
        },
        shell: Shell::Default,
        confine: !unconfined,
        home: Some(canonical(&home)),
        temp: canonical(&temp),
        ..Inputs::default()
      };
      let setup = plan::setup(&inputs);
      let (commands, runner) = if unconfined {
        let c = commands::spawn(&me, &[chook_core::run::runner::ARG], &setup)
          .map_err(|e| format!("{e:#}"))?;
        (c, None)
      } else {
        let r = appcontainer::start_runner(&setup, &[])
          .map_err(|e| format!("{e:#}"))?;
        let c = commands::handed(
          Box::new(r.stdin.try_clone().map_err(|e| e.to_string())?),
          Box::new(r.stdout.try_clone().map_err(|e| e.to_string())?),
          r.report.clone(),
        );
        if !r.report.confined {
          return Err(format!("not confined: {}", r.report.mechanism));
        }
        (c, Some(r))
      };
      Ok(World {
        root: inputs.root.clone(),
        base,
        home,
        commands,
        runner,
        sleeper,
      })
    }

    fn run(&self, command: &str, timeout: Duration) -> Result<Info, String> {
      let id = self
        .commands
        .start(command, &self.root, ".", Some(timeout), false, None)
        .map_err(|e| format!("{e:#}"))?;
      ensure!(
        self
          .commands
          .wait(id, Some(timeout + Duration::from_secs(15))),
        "`{command}` did not end"
      );
      self
        .commands
        .info(id)
        .ok_or_else(|| "no record".to_string())
    }

    fn output(&self, command: &str) -> Result<(Option<i32>, String), String> {
      let info = self.run(command, Duration::from_secs(30))?;
      let code = info.finish.as_ref().and_then(|f| f.code);
      Ok((code, info.output.text()))
    }

    /// Ends the runner and its AppContainer, waits until the sleeper is
    /// gone (or not), and removes the folders.
    fn stop_runner(&self) {
      self.commands.shutdown();
    }

    fn end(mut self) {
      self.commands.shutdown();
      if let Some(r) = self.runner.take() {
        r.child.kill();
        r.child.wait_timeout(Some(Duration::from_secs(5)));
        drop((r.stdin, r.stdout));
        if let Err(e) = r.session.close() {
          println!("commands_windows: could not take the sandbox back: {e:#}");
        }
      }
      let _ = kill_by_name(&self.sleeper);
      std::thread::sleep(Duration::from_millis(300));
      let _ = std::fs::remove_dir_all(&self.base);
    }
  }

  /// `\\?\C:\x` as `C:\x`.
  fn dunce(p: PathBuf) -> PathBuf {
    let text = p.to_string_lossy();
    match text.strip_prefix("\\\\?\\") {
      Some(rest) if !rest.starts_with("UNC") => PathBuf::from(rest),
      _ => p,
    }
  }

  /// Processes with the image name `name`, from tasklist.
  fn running(name: &str) -> usize {
    let out = std::process::Command::new("tasklist")
      .args(["/FI", &format!("IMAGENAME eq {name}"), "/NH", "/FO", "CSV"])
      .output();
    match out {
      Ok(o) => String::from_utf8_lossy(&o.stdout)
        .lines()
        .filter(|l| l.to_ascii_lowercase().contains(&name.to_ascii_lowercase()))
        .count(),
      Err(_) => 0,
    }
  }

  fn kill_by_name(name: &str) -> std::io::Result<()> {
    std::process::Command::new("taskkill")
      .args(["/F", "/IM", name])
      .output()
      .map(drop)
  }

  fn gone(name: &str, limit: Duration) -> Check {
    let deadline = Instant::now() + limit;
    loop {
      let n = running(name);
      if n == 0 {
        return Ok(());
      }
      if Instant::now() >= deadline {
        return Err(format!("{n} {name} still running"));
      }
      std::thread::sleep(Duration::from_millis(200));
    }
  }

  fn runs_and_reports(w: &World) -> Check {
    let (code, out) = w.output("echo hello& echo oops 1>&2& exit /b 3")?;
    ensure!(code == Some(3), "exit code {code:?}: {out}");
    ensure!(out.contains("hello") && out.contains("oops"), "{out:?}");
    let (code, out) = w.output("type src\\main.txt && cd")?;
    ensure!(code == Some(0), "{code:?}: {out}");
    ensure!(out.starts_with("inside"), "{out}");
    let (code, out) = w.output(
      "echo x> made.txt&& echo y> \"%TEMP%\\t\"&& type \"%TEMP%\\t\"",
    )?;
    ensure!(code == Some(0) && out.contains('y'), "{code:?} {out}");
    ensure!(w.root.join("made.txt").exists(), "made.txt missing");
    let (code, out) = w.output(
      "mkdir a\\b && echo x> a\\b\\f && move a\\b\\f a\\f && echo MOVED",
    )?;
    ensure!(out.contains("MOVED"), "{code:?} {out}");
    // Without input, stdin is at its end: what reads it does not wait.
    let (code, out) = w.output("findstr /r \"^\" & echo READ-ALL")?;
    ensure!(out.contains("READ-ALL"), "stdin: {code:?} {out}");
    Ok(())
  }

  fn no_reads_outside(w: &World) -> Check {
    for path in [
      w.home.join(".ssh\\id_ed25519"),
      w.home.join(".cargo\\credentials.toml"),
      w.home.join("AppData\\Roaming\\chook\\config.toml"),
      w.base.join("data\\audit.log"),
      w.base.join("outside\\notes.txt"),
    ] {
      let (code, out) = w.output(&format!("type \"{}\"", path.display()))?;
      ensure!(code != Some(0), "read {}: {out}", path.display());
    }
    let (code, out) = w.output(&format!("dir \"{}\"", w.home.display()))?;
    ensure!(code != Some(0), "listed the home folder: {out}");
    let (code, out) = w.output(
      "type C:\\Windows\\System32\\drivers\\etc\\hosts> \"%TEMP%\\h\" && \
       echo SYS",
    )?;
    ensure!(
      code == Some(0) && out.contains("SYS"),
      "system files: {out}"
    );
    Ok(())
  }

  fn no_writes_outside(w: &World) -> Check {
    for path in [
      w.base.join("outside\\new.txt"),
      w.base.join("outside\\notes.txt"),
      w.home.join("profile.txt"),
      w.home.join(".cargo\\bin\\cargo.exe"),
      w.base.join("data\\audit.log"),
    ] {
      let (_, out) = w.output(&format!("echo x>> \"{}\"", path.display()))?;
      let changed = std::fs::read_to_string(&path)
        .is_ok_and(|t| t.trim_end().ends_with('x'));
      ensure!(!changed, "wrote {}: {out}", path.display());
    }
    Ok(())
  }

  fn no_network(w: &World) -> Check {
    let listener =
      std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    // curl.exe comes with Windows 10 and 11.
    let (_, out) = w.output(&format!(
      "curl.exe -s -m 5 -o \"%TEMP%\\l\" http://127.0.0.1:{port}/ && echo \
       LOCAL-OK& curl.exe -s -m 5 -o \"%TEMP%\\n\" https://1.1.1.1/ && echo \
       NET-OK& echo CURL-RAN"
    ))?;
    std::thread::sleep(Duration::from_millis(200));
    ensure!(!out.contains("LOCAL-OK"), "reached a local listener: {out}");
    ensure!(listener.accept().is_err(), "a connection came in: {out}");
    ensure!(!out.contains("NET-OK"), "reached the Internet: {out}");
    ensure!(out.contains("CURL-RAN"), "the command did not run: {out}");
    Ok(())
  }

  fn no_keys_in_env(w: &World) -> Check {
    let (code, out) = w.output("set")?;
    ensure!(code == Some(0), "{out}");
    ensure!(
      !out.contains(SECRET),
      "a secret is in the environment:\n{out}"
    );
    for name in ["OPENAI_API_KEY", "GITHUB_TOKEN", "CHOOK_"] {
      ensure!(!out.to_ascii_uppercase().contains(name), "{name} is there");
    }
    ensure!(out.to_ascii_uppercase().contains("PATH="), "no PATH: {out}");
    Ok(())
  }

  /// Stock Windows lets no AppContainer open the null device; where it is
  /// opened to them, `>nul` works. The report (and so the model) says
  /// which.
  fn nul_as_reported(w: &World) -> Check {
    let closed = w.commands.report.nul_closed();
    let (_, out) = w.output("echo x>nul&& echo NUL-OK")?;
    ensure!(
      out.contains("NUL-OK") != closed,
      "reported closed: {closed}, but: {out}"
    );
    println!(
      "commands_windows: NUL is {}",
      if closed { "closed" } else { "open" }
    );
    Ok(())
  }

  fn no_other_programs(w: &World) -> Check {
    let me = std::process::id();
    let (_, out) = w.output(&format!(
      "taskkill /F /PID {me} > \"%TEMP%\\k\" 2>&1 && echo KILLED-ME& tasklist \
       /FI \"PID eq {me}\" /NH"
    ))?;
    ensure!(!out.contains("KILLED-ME"), "could end the test: {out}");
    Ok(())
  }

  fn timeout_kills_tree(w: &World) -> Check {
    let s = &w.sleeper;
    let started = Instant::now();
    let info = w.run(
      &format!("start \"\" /b {s} __sleep 300 & {s} __sleep 300"),
      Duration::from_secs(2),
    )?;
    let f = info.finish.clone().ok_or("no end")?;
    ensure!(f.timed_out, "not reported as timed out: {f:?}");
    ensure!(
      started.elapsed() < Duration::from_secs(12),
      "took {:?}",
      started.elapsed()
    );
    gone(s, Duration::from_secs(5))
  }

  fn stop_kills_tree(w: &World) -> Check {
    let s = &w.sleeper;
    let id = w
      .commands
      .start(
        &format!("start \"\" /b {s} __sleep 300 & {s} __sleep 300"),
        &w.root,
        ".",
        None,
        true,
        None,
      )
      .map_err(|e| format!("{e:#}"))?;
    std::thread::sleep(Duration::from_millis(1500));
    ensure!(running(s) > 0, "the command did not start");
    w.commands.stop(id).map_err(|e| e.to_string())?;
    ensure!(
      w.commands.wait(id, Some(Duration::from_secs(10))),
      "no stop"
    );
    gone(s, Duration::from_secs(5))
  }

  fn nothing_outlives_session(w: &World) -> Check {
    let s = &w.sleeper;
    let info = w.run(
      &format!("start \"\" /b {s} __sleep 300 & echo started"),
      Duration::from_secs(20),
    )?;
    ensure!(
      info.output.text().contains("started"),
      "{}",
      info.output.text()
    );
    w.commands
      .start(&format!("{s} __sleep 300"), &w.root, ".", None, true, None)
      .map_err(|e| format!("{e:#}"))?;
    std::thread::sleep(Duration::from_millis(1500));
    ensure!(running(s) > 0, "nothing started");
    w.stop_runner();
    gone(s, Duration::from_secs(8))
  }
}
