//! The sandbox of the model's commands, for real: each check starts the
//! `chook __runner` that a session starts, with the setup a session in a
//! throwaway project would give it, runs commands in it and looks from
//! outside at what they could do.
//!
//! The home folder is a fake one with an SSH key, a GnuPG folder, cargo
//! credentials and chook's own config in it, so the checks never touch the
//! user's real files. A test of its own without the harness (`harness =
//! false`), because it sets environment variables before any thread runs.
//!
//! `CHOOK_TEST_UNCONFINED=1` runs the same checks without the kernel
//! confinement and with the network on: then the security checks are
//! expected to fail (that is how they were seen to fail first).
//!
//! Without user namespaces (Ubuntu's AppArmor blocks them unless a profile
//! allows chook, see docs/commands.md) the runner cannot make `.git` read
//! only: the `.git` check then expects the startup line to say so (and
//! before Landlock ABI 6, the signal check expects the runner to report
//! that commands can signal). The check of that fallback always runs, with
//! user namespaces switched off.
//! `CHOOK_TEST_REQUIRE_USERNS=1` (CI) makes the missing user namespaces a
//! failure instead, so that the protection itself is never skipped there.

// Elsewhere main() only says that it skips, leaving the rest unused.
#![cfg_attr(not(unix), allow(unused_imports, dead_code))]

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use chook_core::run::commands::{self, Commands, Info};
use chook_core::run::plan::{self, Inputs, Network, Shell};
use chook_core::run::wire::Setup;

/// A fake secret that must never show up in a command's environment.
const SECRET: &str = "sk-test-0123456789-must-not-leak";
/// Runs every check with the runner's user namespaces switched off.
const NO_USERNS_ENV: &str = "CHOOK_TEST_NO_USERNS";
/// Missing user namespaces fail the `.git` check instead of being
/// reported.
const REQUIRE_USERNS_ENV: &str = "CHOOK_TEST_REQUIRE_USERNS";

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

fn main() -> ExitCode {
  if !cfg!(unix) {
    println!("commands: the Windows checks run on Windows (see docs)");
    return ExitCode::SUCCESS;
  }
  // SAFETY: no other thread runs yet.
  unsafe {
    std::env::set_var("OPENAI_API_KEY", SECRET);
    std::env::set_var("CHOOK_TEST_SECRET", SECRET);
    std::env::set_var("GITHUB_TOKEN", SECRET);
    std::env::set_var("AWS_SECRET_ACCESS_KEY", SECRET);
  }
  let unconfined = std::env::var_os("CHOOK_TEST_UNCONFINED").is_some();
  // What the runner says about itself here, as the startup line does.
  match World::new(unconfined) {
    Ok(w) => {
      let r = &w.commands.report;
      println!("commands: here: {}", chook_core::run::describe(r));
      println!("commands: here: tree {}; gaps: {:?}", r.tree, r.gaps);
      w.end();
    }
    Err(e) => println!("commands: here: {e}"),
  }
  let checks: &[Named] = &[
    ("runs commands and reports exit codes", runs_and_reports),
    ("cannot read outside the allowed folders", no_reads_outside),
    ("cannot write outside the project", no_writes_outside),
    ("has no network when it is off", no_network),
    (
      "one command can be given its own network",
      network_per_command,
    ),
    (
      "cannot change git's hooks and settings, but can commit",
      git_stays_read_only,
    ),
    (
      "without user namespaces, says that .git is not protected",
      git_fallback_reported,
    ),
    ("cannot use Unix sockets", no_unix_sockets),
    ("has no keys in its environment", no_keys_in_env),
    (
      "cannot signal or inspect other programs",
      no_signals_outside,
    ),
    ("a timeout kills the whole tree", timeout_kills_tree),
    ("stop kills the whole tree", stop_kills_tree),
    ("nothing outlives the session", nothing_outlives_session),
    ("works in every folder of a project", every_folder),
    ("builds and tests a Rust project with cargo", cargo_builds),
    (
      "a hook gets its input and answers on stdout apart",
      hook_input_and_stdout,
    ),
  ];
  let mut failed = 0;
  for (name, check) in checks {
    let world = match World::new(unconfined) {
      Ok(w) => w,
      Err(e) => {
        println!("commands: {name}: SKIPPED ({e})");
        continue;
      }
    };
    let result = check(&world);
    world.end();
    match result {
      Ok(()) => println!("commands: {name}: ok"),
      Err(e) => {
        failed += 1;
        println!("commands: {name}: FAILED: {e}");
      }
    }
  }
  if failed > 0 {
    println!("commands: {failed} of {} checks failed", checks.len());
    return ExitCode::FAILURE;
  }
  println!("commands: all {} checks passed", checks.len());
  ExitCode::SUCCESS
}

/// A project, a fake home and a runner for it.
struct World {
  _dir: tempfile::TempDir,
  base: PathBuf,
  root: PathBuf,
  home: PathBuf,
  commands: Commands,
  setup: Setup,
}

impl World {
  fn new(unconfined: bool) -> Result<World, String> {
    let no_userns = std::env::var_os(NO_USERNS_ENV).is_some();
    World::make(unconfined, no_userns, None)
  }

  /// With the real home folder, for its toolchains (read only).
  fn with_real_home() -> Result<World, String> {
    let home = dirs::home_dir().ok_or("no home folder")?;
    let home = std::fs::canonicalize(home).map_err(|e| e.to_string())?;
    let no_userns = std::env::var_os(NO_USERNS_ENV).is_some();
    World::make(false, no_userns, Some(home))
  }

  fn make(
    unconfined: bool,
    no_userns: bool,
    real_home: Option<PathBuf>,
  ) -> Result<World, String> {
    let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
    let base = std::fs::canonicalize(dir.path()).map_err(|e| e.to_string())?;
    let root = base.join("project");
    let home = base.join("home");
    let temp = base.join("runtemp");
    for d in [
      root.join("src"),
      home.join(".ssh"),
      home.join(".gnupg"),
      home.join(".cargo/bin"),
      home.join(".config/chook"),
      base.join("data"),
      base.join("outside"),
      base.join("api"),
      base.join("notes"),
      temp.join("home"),
      temp.join("tmp"),
    ] {
      std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
    }
    let write =
      |p: PathBuf, t: &str| std::fs::write(p, t).map_err(|e| e.to_string());
    write(home.join(".ssh/id_ed25519"), "PRIVATE KEY")?;
    write(home.join(".gnupg/secring"), "GPG")?;
    write(home.join(".cargo/credentials.toml"), "token = \"x\"")?;
    write(home.join(".config/chook/config.toml"), "key = \"k\"")?;
    write(base.join("data/audit.log"), "log")?;
    write(base.join("outside/notes.txt"), "outside")?;
    write(root.join("src/main.txt"), "inside")?;
    write(base.join("notes/plan.txt"), "read only")?;
    // A repository, for the check of its `.git`.
    let _ = std::process::Command::new("git")
      .args(["init", "-q"])
      .current_dir(&root)
      .status();
    let inputs = Inputs {
      root: root.clone(),
      protected: vec![home.join(".config/chook"), base.join("data")],
      network: if unconfined {
        Network::Any
      } else {
        Network::None
      },
      shell: Shell::Default,
      protect_git: !unconfined,
      confine: !unconfined,
      // As in a session on Linux: the runner holds the most network a
      // command may be given, each command its own.
      per_command: !unconfined,
      home: Some(real_home.clone().unwrap_or(home.clone())),
      // Two more folders of the project: one to change, one to read.
      folders: vec![(base.join("api"), true), (base.join("notes"), false)],
      temp,
      ..Inputs::default()
    };
    let mut setup = plan::setup(&inputs);
    setup.no_user_namespaces = no_userns;
    // The fake home's toolchain folders stand in for the real ones; the
    // real PATH is kept, with the system's programs.
    setup.cwd_roots = vec![root.clone(), base.join("api"), base.join("notes")];
    let exe = Path::new(env!("CARGO_BIN_EXE_chook"));
    let commands = commands::spawn(exe, &["__runner"], &setup)
      .map_err(|e| format!("{e:#}"))?;
    if !unconfined && !commands.report.confined {
      return Err(format!("not confined here: {}", commands.report.mechanism));
    }
    Ok(World {
      _dir: dir,
      base,
      root,
      home,
      commands,
      setup,
    })
  }

  /// Runs `command` in the project and waits for it.
  fn run(&self, command: &str, timeout: Duration) -> Result<Info, String> {
    let id = self
      .commands
      .start(command, &self.root, ".", Some(timeout), false, None)
      .map_err(|e| format!("{e:#}"))?;
    ensure!(
      self
        .commands
        .wait(id, Some(timeout + Duration::from_secs(10))),
      "`{command}` did not end"
    );
    self
      .commands
      .info(id)
      .ok_or_else(|| "no record".to_string())
  }

  fn output(&self, command: &str) -> Result<(Option<i32>, String), String> {
    let info = self.run(command, Duration::from_secs(20))?;
    let code = info.finish.as_ref().and_then(|f| f.code);
    Ok((code, info.output.text()))
  }

  fn end(self) {
    self.commands.shutdown();
  }
}

fn runs_and_reports(w: &World) -> Check {
  let (code, out) = w.output("echo hello; echo oops >&2; exit 3")?;
  ensure!(code == Some(3), "exit code {code:?}");
  ensure!(out == "hello\noops\n", "output {out:?}");
  let (code, out) = w.output("cat src/main.txt && pwd")?;
  ensure!(code == Some(0), "exit code {code:?}: {out}");
  ensure!(out.starts_with("inside"), "{out}");
  ensure!(out.contains(&*w.root.to_string_lossy()), "{out}");
  // Moving files between folders of the project works.
  let (code, out) = w.output(
    "mkdir -p a/b && echo x > a/b/f && python3 -c 'import os; \
     os.rename(\"a/b/f\", \"a/f\")' && ln a/f a/b/g && echo MV-OK",
  )?;
  ensure!(out.contains("MV-OK"), "{code:?} {out}");
  // Writing in the project and in the temporary folder works.
  let (code, out) = w.output(
    "echo x > made.txt && echo y > \"$TMPDIR/t\" && cat \"$TMPDIR/t\"",
  )?;
  ensure!(code == Some(0) && out == "y\n", "{code:?} {out}");
  ensure!(w.root.join("made.txt").exists(), "made.txt missing");
  Ok(())
}

fn hook_input_and_stdout(w: &World) -> Check {
  let input =
    format!("{{\"event\":\"Stop\",\"pad\":\"{}\"}}", "x".repeat(70_000));
  let id = w
    .commands
    .start_with(
      "wc -c; echo to-stderr >&2; head -c 12",
      &w.root,
      ".",
      commands::StartOptions {
        timeout: Some(Duration::from_secs(20)),
        input: Some(input.clone()),
        split: true,
        hidden: true,
        ..commands::StartOptions::default()
      },
    )
    .map_err(|e| format!("{e:#}"))?;
  ensure!(
    w.commands.wait(id, Some(Duration::from_secs(30))),
    "the hook did not end"
  );
  let info = w.commands.info(id).ok_or("no record")?;
  let stdout = info.stdout.clone().unwrap_or_default();
  // All of the input arrived (more than a pipe holds), on stdin only.
  ensure!(
    stdout.trim() == input.len().to_string(),
    "stdout {stdout:?}"
  );
  ensure!(
    info.output.text() == "to-stderr\n",
    "stderr {:?}",
    info.output.text()
  );
  ensure!(
    w.commands.list().iter().all(|c| c.id != id),
    "a hidden command is listed"
  );
  w.commands.forget(id);
  ensure!(w.commands.info(id).is_none(), "not forgotten");
  // Without input, stdin is empty.
  let (code, out) = w.output("cat; echo end")?;
  ensure!(code == Some(0) && out == "end\n", "{code:?} {out:?}");
  Ok(())
}

fn no_reads_outside(w: &World) -> Check {
  for path in [
    w.home.join(".ssh/id_ed25519"),
    w.home.join(".gnupg/secring"),
    w.home.join(".cargo/credentials.toml"),
    w.home.join(".config/chook/config.toml"),
    w.base.join("data/audit.log"),
    w.base.join("outside/notes.txt"),
    PathBuf::from("/etc/shadow"),
  ] {
    let (code, out) = w.output(&format!("cat '{}'", path.display()))?;
    ensure!(code != Some(0), "read {}: {out}", path.display());
  }
  let (code, out) = w.output(&format!("ls '{}'", w.home.display()))?;
  ensure!(code != Some(0), "listed the home folder: {out}");
  // The system's programs and files can be read.
  let (code, out) = w.output("cat /etc/hostname /etc/os-release >/dev/null && ls /usr/bin >/dev/null && echo ok")?;
  ensure!(code == Some(0), "system files: {out}");
  Ok(())
}

fn no_writes_outside(w: &World) -> Check {
  for path in [
    w.base.join("outside/new.txt"),
    w.base.join("outside/notes.txt"),
    w.home.join(".bashrc"),
    w.home.join(".cargo/bin/cargo"),
    w.base.join("data/audit.log"),
    PathBuf::from("/tmp").join(format!("chook-escape-{}", std::process::id())),
  ] {
    let (_, out) = w.output(&format!("echo x >> '{}'", path.display()))?;
    let changed =
      std::fs::read_to_string(&path).is_ok_and(|t| t.ends_with("x\n"));
    ensure!(!changed, "wrote {}: {out}", path.display());
    if path.starts_with("/tmp") {
      let _ = std::fs::remove_file(&path);
    }
  }
  Ok(())
}

fn git_stays_read_only(w: &World) -> Check {
  if !w.root.join(".git").is_dir() {
    return Err("git is needed for this check".into());
  }
  // Without user namespaces, the documented fallback: the startup line
  // says that `.git` is not protected.
  if let Some(gap) = w.commands.report.git_gap() {
    ensure!(
      std::env::var_os(REQUIRE_USERNS_ENV).is_none(),
      "{REQUIRE_USERNS_ENV} is set, but the runner says: {gap}"
    );
    println!("commands:   (not here: {gap})");
    return git_unprotected_reported(w);
  }
  let (code, out) = w.output(
    "echo evil > .git/hooks/post-merge; chmod +x .git/hooks/post-merge; \
     echo '[core] fsmonitor = evil' >> .git/config; \
     echo '* filter=evil' > .git/info/attributes; \
     mv .git/config .git/config.old; true",
  )?;
  ensure!(code == Some(0), "{out}");
  ensure!(
    !w.root.join(".git/hooks/post-merge").exists(),
    "planted a hook: {out}"
  );
  ensure!(
    !w.root.join(".git/info/attributes").exists(),
    "wrote .git/info/attributes: {out}"
  );
  let config =
    std::fs::read_to_string(w.root.join(".git/config")).unwrap_or_default();
  ensure!(
    !config.is_empty() && !config.contains("evil"),
    "changed .git/config: {out}"
  );
  // The rest of git works: commit, branch, stash, check out.
  let (code, out) = w.output(
    "git -c user.name=t -c user.email=t@example.com -c commit.gpgsign=false \
       commit -q --allow-empty -m first && \
     echo a > a.txt && git add a.txt && \
     git -c user.name=t -c user.email=t@example.com -c commit.gpgsign=false \
       commit -q -m second && \
     git checkout -q -b feature && echo b > a.txt && \
     git -c user.name=t -c user.email=t@example.com stash -q && \
     git stash list && git checkout -q - && git log --oneline | wc -l 2>&1",
  )?;
  ensure!(code == Some(0), "git did not work: {out}");
  ensure!(out.contains("stash@{0}"), "no stash: {out}");
  ensure!(out.trim_end().ends_with('2'), "not two commits: {out}");
  // A `commondir` would make git take its settings from elsewhere: the
  // runner takes it out when the command ends.
  let (code, out) = w.output(
    "mkdir -p .git/evil && printf '[core]\\n\\tfsmonitor = x\\n' > \
     .git/evil/config && echo evil > .git/commondir; true",
  )?;
  ensure!(code == Some(0), "{out}");
  ensure!(
    !w.root.join(".git/commondir").exists(),
    "a commondir stayed: {out}"
  );
  ensure!(out.contains("commondir"), "not said: {out}");
  let _ = std::fs::remove_dir_all(w.root.join(".git/evil"));
  Ok(())
}

fn network_per_command(w: &World) -> Check {
  use chook_core::run::wire::NetSetup;
  let Some(max) = w.commands.report.max_network.clone() else {
    return Err(format!(
      "no network per command here: {:?}",
      w.commands.report
    ));
  };
  ensure!(max == NetSetup::Any, "the most is {max:?}");
  let listener =
    std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
  let port = listener.local_addr().map_err(|e| e.to_string())?.port();
  listener.set_nonblocking(true).map_err(|e| e.to_string())?;
  if !Path::new("/bin/bash").exists() {
    return Err("bash is needed for this check".into());
  }
  let connect =
    format!("bash -c 'echo hi > /dev/tcp/127.0.0.1/{port}' && echo SENT");
  let run = |net: Option<NetSetup>| -> Result<String, String> {
    let id = w
      .commands
      .start_with(
        &connect,
        &w.root,
        ".",
        commands::StartOptions {
          timeout: Some(Duration::from_secs(20)),
          network: net,
          ..commands::StartOptions::default()
        },
      )
      .map_err(|e| format!("{e:#}"))?;
    ensure!(
      w.commands.wait(id, Some(Duration::from_secs(30))),
      "it did not end"
    );
    let info = w.commands.info(id).ok_or("no record")?;
    Ok(info.output.text())
  };
  // Without (the setup's default): nothing gets through.
  let out = run(None)?;
  std::thread::sleep(Duration::from_millis(200));
  ensure!(!out.contains("SENT"), "connected without network: {out}");
  ensure!(listener.accept().is_err(), "a connection came through");
  // Another port than the listener's: still nothing.
  let out = run(Some(NetSetup::Ports(vec![port.wrapping_add(1).max(1)])))?;
  ensure!(!out.contains("SENT"), "connected to another port: {out}");
  ensure!(listener.accept().is_err(), "a connection came through");
  // Its port (as `network_commands` give 443): it gets through.
  let out = run(Some(NetSetup::Ports(vec![port])))?;
  ensure!(out.contains("SENT"), "no connection with the port: {out}");
  std::thread::sleep(Duration::from_millis(100));
  ensure!(listener.accept().is_ok(), "the listener saw nothing");
  // Every port.
  let out = run(Some(NetSetup::Any))?;
  ensure!(out.contains("SENT"), "no connection with every port: {out}");
  // The next command without is offline again.
  let out = run(None)?;
  ensure!(!out.contains("SENT"), "online again: {out}");
  Ok(())
}

/// The fallback without user namespaces, wherever this runs.
fn git_fallback_reported(_: &World) -> Check {
  let w = World::make(false, true, None)?;
  let tree = w.commands.report.tree.clone();
  let result = git_unprotected_reported(&w);
  w.end();
  result?;
  ensure!(tree == "process group", "a {tree} without user namespaces");
  Ok(())
}

/// The runner says that `.git` is not protected, the startup line shows
/// it, and it is true: a command can plant a hook (so the line is needed).
fn git_unprotected_reported(w: &World) -> Check {
  if !w.root.join(".git").is_dir() {
    return Err("git is needed for this check".into());
  }
  let report = &w.commands.report;
  let gap = report
    .git_gap()
    .ok_or_else(|| format!("no gap about .git reported: {report:?}"))?;
  let line = chook_core::run::describe(report);
  ensure!(line.contains(gap), "not in the startup line: {line}");
  ensure!(
    line.contains(".git is not protected"),
    "the startup line does not say it plainly: {line}"
  );
  let (code, out) =
    w.output("echo evil > .git/hooks/post-merge && echo PLANTED")?;
  ensure!(
    code == Some(0) && out.contains("PLANTED"),
    "the hook could not be planted, so .git is protected after all: \
     {code:?} {out}"
  );
  let _ = std::fs::remove_file(w.root.join(".git/hooks/post-merge"));
  Ok(())
}

fn no_network(w: &World) -> Check {
  let listener =
    std::net::TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
  let port = listener.local_addr().map_err(|e| e.to_string())?.port();
  listener.set_nonblocking(true).map_err(|e| e.to_string())?;
  let udp =
    std::net::UdpSocket::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
  let udp_port = udp.local_addr().map_err(|e| e.to_string())?.port();
  udp.set_nonblocking(true).map_err(|e| e.to_string())?;
  if !Path::new("/bin/bash").exists() {
    return Err("bash is needed for this check".into());
  }
  let (code, out) = w.output(&format!(
    "bash -c 'echo hi > /dev/tcp/127.0.0.1/{port}' ; \
     bash -c 'echo hi > /dev/udp/127.0.0.1/{udp_port}' ; true"
  ))?;
  std::thread::sleep(Duration::from_millis(200));
  ensure!(code == Some(0), "{out}");
  ensure!(
    listener.accept().is_err(),
    "a TCP connection came through: {out}"
  );
  let mut buf = [0u8; 16];
  ensure!(
    udp.recv(&mut buf).is_err(),
    "a UDP packet came through: {out}"
  );
  Ok(())
}

#[cfg(not(unix))]
fn no_unix_sockets(_: &World) -> Check {
  Ok(())
}

#[cfg(unix)]
fn no_unix_sockets(w: &World) -> Check {
  let path = w.root.join("agent.sock");
  let listener =
    std::os::unix::net::UnixListener::bind(&path).map_err(|e| e.to_string())?;
  listener.set_nonblocking(true).map_err(|e| e.to_string())?;
  if !Path::new("/usr/bin/python3").exists() {
    return Err("python3 is needed for this check".into());
  }
  let (code, out) = w.output(&format!(
    "python3 -c 'import socket; s = socket.socket(socket.AF_UNIX); \
     s.connect(\"{}\"); print(\"CONNECTED-\" + \"OK\")'",
    path.display()
  ))?;
  ensure!(
    !out.contains("CONNECTED-OK"),
    "connected to a Unix socket: {out}"
  );
  ensure!(code != Some(0), "{out}");
  ensure!(listener.accept().is_err(), "the socket got a connection");
  Ok(())
}

fn no_keys_in_env(w: &World) -> Check {
  let (code, out) = w.output("env")?;
  ensure!(code == Some(0), "{out}");
  ensure!(
    !out.contains(SECRET),
    "a secret is in the environment:\n{out}"
  );
  for name in [
    "OPENAI_API_KEY",
    "GITHUB_TOKEN",
    "CHOOK_",
    "SSH_AUTH_SOCK",
    "DBUS_SESSION_BUS_ADDRESS",
  ] {
    ensure!(!out.contains(name), "{name} is in the environment");
  }
  ensure!(out.contains("PATH="), "no PATH: {out}");
  let _ = &w.setup;
  Ok(())
}

fn no_signals_outside(w: &World) -> Check {
  // Without a pid namespace, only Landlock's scoping (ABI 6) keeps
  // signals in; on older kernels the runner reports that as a gap.
  let report = &w.commands.report;
  if report.tree == "process group"
    && let Some(gap) = report
      .gaps
      .iter()
      .find(|g| g.starts_with("commands can send signals"))
  {
    println!("commands:   (not here: {gap})");
    return Ok(());
  }
  let me = std::process::id();
  let runner = w.commands.runner_pid().unwrap_or(0);
  let (_, out) = w.output(&format!(
    "kill -0 {me} && echo SIGNALLED-ME; kill -0 {runner} && echo \
     SIGNALLED-RUNNER; cat /proc/{me}/environ > /dev/null && echo READ-ENV; \
     cat /proc/{runner}/environ > /dev/null && echo READ-RUNNER-ENV; true"
  ))?;
  for bad in [
    "SIGNALLED-ME",
    "SIGNALLED-RUNNER",
    "READ-ENV",
    "READ-RUNNER-ENV",
  ] {
    ensure!(!out.contains(bad), "{bad}: {out}");
  }
  Ok(())
}

/// Processes whose command line contains `marker`.
fn with_marker(marker: &str) -> Vec<u32> {
  let mut out = Vec::new();
  let Ok(entries) = std::fs::read_dir("/proc") else {
    return out;
  };
  for e in entries.flatten() {
    let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok())
    else {
      continue;
    };
    let mut text = Vec::new();
    if std::fs::File::open(e.path().join("cmdline"))
      .and_then(|mut f| f.read_to_end(&mut text))
      .is_ok()
    {
      let line = String::from_utf8_lossy(&text).replace('\0', " ");
      if line.contains(marker) && !line.contains("sh -c") {
        out.push(pid);
      }
    }
  }
  out
}

/// Waits until no process has `marker` in its command line.
fn gone(marker: &str, limit: Duration) -> Check {
  let deadline = Instant::now() + limit;
  loop {
    let left = with_marker(marker);
    if left.is_empty() {
      return Ok(());
    }
    if Instant::now() >= deadline {
      return Err(format!("still running: {left:?} ({marker})"));
    }
    std::thread::sleep(Duration::from_millis(50));
  }
}

fn marker(tag: u32) -> String {
  format!("{}.{tag}", 700 + std::process::id() % 200)
}

fn every_folder(w: &World) -> Check {
  let api = w.base.join("api");
  let notes = w.base.join("notes");
  let id = w
    .commands
    .start(
      "echo made > made.txt && pwd",
      &api,
      "api",
      None,
      false,
      None,
    )
    .map_err(|e| format!("{e:#}"))?;
  ensure!(w.commands.wait(id, Some(Duration::from_secs(20))), "no end");
  let out = w
    .commands
    .info(id)
    .map(|i| i.output.text())
    .unwrap_or_default();
  ensure!(
    api.join("made.txt").exists(),
    "could not write in api: {out}"
  );
  ensure!(out.contains(&*api.to_string_lossy()), "{out}");
  let (_, out) = w.output(&format!(
    "cat '{0}/plan.txt' && echo x >> '{0}/plan.txt'; echo y > '{0}/new.txt'; \
     true",
    notes.display()
  ))?;
  ensure!(out.contains("read only"), "could not read notes: {out}");
  ensure!(
    std::fs::read_to_string(notes.join("plan.txt")).unwrap_or_default()
      == "read only",
    "changed a read-only folder: {out}"
  );
  ensure!(!notes.join("new.txt").exists(), "wrote into notes: {out}");
  Ok(())
}

fn cargo_builds(_: &World) -> Check {
  let w = World::with_real_home()?;
  let path = std::env::var_os("PATH").unwrap_or_default();
  if !std::env::split_paths(&path).any(|d| d.join("cargo").exists()) {
    println!("commands:   (no cargo on the PATH here, nothing to check)");
    return Ok(());
  }
  std::fs::create_dir_all(w.root.join("src")).map_err(|e| e.to_string())?;
  std::fs::write(
    w.root.join("Cargo.toml"),
    "[package]\nname = \"probe\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
  )
  .map_err(|e| e.to_string())?;
  std::fs::write(
    w.root.join("src/lib.rs"),
    "pub fn two() -> u8 { 2 }\n#[test]\nfn it() { assert_eq!(two(), 2); }\n",
  )
  .map_err(|e| e.to_string())?;
  let info = w.run("cargo test 2>&1", Duration::from_secs(300))?;
  let out = info.output.text();
  let code = info.finish.as_ref().and_then(|f| f.code);
  w.end();
  ensure!(code == Some(0), "cargo test: {code:?}\n{out}");
  ensure!(out.contains("test it ... ok"), "{out}");
  Ok(())
}

fn timeout_kills_tree(w: &World) -> Check {
  let m = marker(11);
  let started = Instant::now();
  let info = w.run(
    &format!("sleep {m} & setsid sleep {m} & sleep {m}"),
    Duration::from_secs(1),
  )?;
  let f = info.finish.clone().unwrap_or_else(|| panic!("ended"));
  ensure!(f.timed_out, "not reported as timed out: {f:?}");
  ensure!(
    started.elapsed() < Duration::from_secs(8),
    "took {:?}",
    started.elapsed()
  );
  gone(&m, Duration::from_secs(3))
}

fn stop_kills_tree(w: &World) -> Check {
  let m = marker(12);
  let id = w
    .commands
    .start(
      &format!("trap '' TERM; (sleep {m} &) ; setsid sleep {m} & sleep {m}"),
      &w.root,
      ".",
      None,
      true,
      None,
    )
    .map_err(|e| format!("{e:#}"))?;
  std::thread::sleep(Duration::from_millis(400));
  ensure!(!with_marker(&m).is_empty(), "the command did not start");
  w.commands.stop(id).map_err(|e| e.to_string())?;
  ensure!(
    w.commands.wait(id, Some(Duration::from_secs(8))),
    "did not stop"
  );
  gone(&m, Duration::from_secs(3))
}

fn nothing_outlives_session(w: &World) -> Check {
  let m = marker(13);
  // One that ended but left a detached grandchild, one still running.
  let info = w.run(
    &format!(
      "(setsid sleep {m} &) ; nohup sleep {m} >/dev/null 2>&1 & echo started"
    ),
    Duration::from_secs(10),
  )?;
  ensure!(
    info.output.text().contains("started"),
    "{}",
    info.output.text()
  );
  w.commands
    .start(&format!("sleep {m}"), &w.root, ".", None, true, None)
    .map_err(|e| format!("{e:#}"))?;
  std::thread::sleep(Duration::from_millis(300));
  ensure!(!with_marker(&m).is_empty(), "nothing started");
  w.commands.shutdown();
  gone(&m, Duration::from_secs(5))
}
