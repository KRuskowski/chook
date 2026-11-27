//! Real Landlock test. Landlock cannot be undone inside a process, so this
//! is its own test binary without the test harness (`harness = false` in
//! Cargo.toml). It starts itself again as a child process, which is
//! single-threaded, restricts itself exactly as chook will, and checks
//! what still works; the parent prepares and removes the temporary files.
//!
//! It needs network access for the HTTPS check; set `CHOOK_TEST_OFFLINE=1`
//! to skip that part.

// The included modules are only partly used here, and their unit test
// modules are compiled without their #[test] functions.
#![allow(dead_code, unused_imports)]

#[path = "../src/audit.rs"]
mod audit;
#[path = "../src/lockdown.rs"]
mod lockdown;
#[path = "../src/sandbox.rs"]
mod sandbox;
#[path = "../src/tools.rs"]
mod tools;

use std::process::ExitCode;

/// A neutral endpoint that answers 204 No Content.
const HTTPS_PROBE: &str = "https://www.google.com/generate_204";

/// Set in the child process to the base folder it works in.
const CHILD_ENV: &str = "CHOOK_LANDLOCK_CHILD";

/// Exit code of the child when the kernel does not enforce Landlock (no
/// support, disabled, or blocked by seccomp as in some containers). The
/// parent then reports the test as skipped instead of failing.
const SKIPPED_EXIT: i32 = 77;

fn main() -> ExitCode {
  if !cfg!(target_os = "linux") {
    println!("landlock: skipped, Landlock exists only on Linux");
    return ExitCode::SUCCESS;
  }
  let result = match std::env::var_os(CHILD_ENV) {
    Some(base) => child(std::path::Path::new(&base)),
    None => parent(),
  };
  match result {
    Ok(()) => ExitCode::SUCCESS,
    Err(e) => {
      eprintln!("landlock: FAILED: {e}");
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

/// Prepares a temporary folder, runs this binary again as the restricted
/// child, checks from outside that the child left no trace there, and
/// cleans up (which the restricted child itself could not).
fn parent() -> Result<(), String> {
  use std::fs;
  let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
  let base = fs::canonicalize(temp.path()).map_err(|e| e.to_string())?;
  for dir in ["root", "outside"] {
    fs::create_dir_all(base.join(dir)).map_err(|e| e.to_string())?;
  }
  fs::write(base.join("outside/secret.txt"), "outside\n")
    .map_err(|e| e.to_string())?;
  fs::write(base.join("root/inside.txt"), "inside\n")
    .map_err(|e| e.to_string())?;
  println!("unrestricted parent: clipboard {}", clipboard_probe());

  let exe = std::env::current_exe().map_err(|e| e.to_string())?;
  let status = std::process::Command::new(exe)
    .env(CHILD_ENV, &base)
    .status()
    .map_err(|e| format!("cannot start the child: {e}"))?;
  if status.code() == Some(SKIPPED_EXIT) {
    println!("landlock: SKIPPED, not enforced on this kernel");
    return Ok(());
  }
  ensure!(status.success(), "the restricted child failed: {status}");
  ensure!(
    !base.join("outside/planted.txt").exists(),
    "the child managed to create a file outside its root"
  );
  ensure!(
    fs::read_to_string(base.join("root/new/file.txt"))
      .is_ok_and(|t| t == "hi\n"),
    "the child's write_file did not arrive"
  );
  println!("landlock: all checks passed");
  Ok(())
}

/// Opens the Wayland clipboard and reads text without changing it.
fn clipboard_probe() -> String {
  if std::env::var_os("WAYLAND_DISPLAY").is_none() {
    return "not checked (no Wayland session)".to_string();
  }
  match arboard::Clipboard::new() {
    Ok(mut clipboard) => match clipboard.get_text() {
      Ok(text) => format!("read ok ({} bytes)", text.len()),
      Err(e) => format!("opened; get_text: {e}"),
    },
    Err(e) => format!("cannot open: {e}"),
  }
}

/// Restricts this process the way chook will and checks what still works.
#[cfg(target_os = "linux")]
fn child(base: &std::path::Path) -> Result<(), String> {
  use std::fs;
  use std::io::ErrorKind;

  use lockdown::Level;
  use sandbox::{Access, Sandbox};
  use tools::ToolCall;

  let root = base.join("root");
  let data = base.join("data");
  let outside = base.join("outside");

  // Built before the restriction, like chook's client; rustls may load the
  // root certificates only on the first connection.
  let early_client = reqwest::Client::builder()
    .build()
    .map_err(|e| e.to_string())?;

  // 1. With a second thread alive, restricting must be refused.
  let (tx, rx) = std::sync::mpsc::channel::<()>();
  let helper = std::thread::spawn(move || rx.recv().ok());
  let refused = lockdown::restrict_session(&root, &data);
  ensure!(
    refused.is_err(),
    "restrict succeeded with two threads running"
  );
  println!("refused while multithreaded: {}", refused.unwrap_err());
  tx.send(()).ok();
  helper.join().ok();

  // 2. Restrict for real.
  let report = lockdown::restrict_session(&root, &data)
    .map_err(|e| format!("restrict_session: {e:#}"))?;
  println!("{}", report.summary());
  println!("read-write: {:?}", report.rules.read_write);
  println!("read-only:  {:?}", report.rules.read_only);
  println!("devices:    {:?}", report.rules.devices);
  if !report.skipped.is_empty() {
    println!("skipped:    {:?}", report.skipped);
  }
  if report.level == Level::NotEnforced {
    std::process::exit(SKIPPED_EXIT);
  }

  // 3. The kernel refuses everything outside the rules, even with plain
  //    std::fs and no sandbox path checks involved.
  let eacces = |what: &str, r: std::io::Result<()>| -> Result<(), String> {
    match r {
      Err(e) if e.raw_os_error() == Some(libc::EACCES) => {
        println!("kernel refused {what}: {e}");
        Ok(())
      }
      Err(e) => Err(format!("{what}: expected EACCES, got {e}")),
      Ok(()) => Err(format!("{what}: succeeded outside the sandbox")),
    }
  };
  eacces(
    "reading a file outside the root",
    fs::read(outside.join("secret.txt")).map(drop),
  )?;
  eacces(
    "creating a file outside the root",
    fs::write(outside.join("planted.txt"), "x"),
  )?;
  eacces(
    "listing a folder outside the root",
    fs::read_dir(&outside).map(drop),
  )?;
  eacces("reading /etc/passwd", fs::read("/etc/passwd").map(drop))?;
  if let Some(home) = std::env::var_os("HOME") {
    eacces("listing $HOME", fs::read_dir(home).map(drop))?;
  }
  eacces(
    "running /bin/sh",
    std::process::Command::new("/bin/sh")
      .arg("-c")
      .arg("true")
      .status()
      .map(drop),
  )?;

  // 4. Inside the root and the data folder everything works.
  let probe = root.join("sub").join("probe.txt");
  fs::create_dir_all(probe.parent().unwrap()).map_err(|e| e.to_string())?;
  fs::write(&probe, "written\n").map_err(|e| format!("write inside: {e}"))?;
  let back = fs::read_to_string(&probe).map_err(|e| format!("read: {e}"))?;
  ensure!(back == "written\n", "read back {back:?}");
  fs::rename(&probe, root.join("renamed.txt")).map_err(|e| e.to_string())?;
  fs::remove_file(root.join("renamed.txt")).map_err(|e| e.to_string())?;
  fs::write(data.join("history"), "x").map_err(|e| format!("data dir: {e}"))?;
  println!("read, write, rename and delete inside the root and data: ok");
  ensure!(
    fs::read_dir("/dev")
      .is_err_and(|e| e.kind() == ErrorKind::PermissionDenied),
    "/dev should not be listable"
  );
  fs::OpenOptions::new()
    .write(true)
    .truncate(true)
    .open("/dev/null")
    .map_err(|e| format!("/dev/null: {e}"))?;

  // 5. The file tools work under the restriction, and audit into data.
  let sb = Sandbox::new(&root, Access::ReadWrite)
    .map_err(|e| e.to_string())?
    .with_audit_log(audit::AuditLog::in_dir(&data));
  let call = |name: &str, args: serde_json::Value| ToolCall {
    id: "1".into(),
    name: name.into(),
    arguments: args.to_string(),
  };
  let plan = sb
    .plan(&call(
      "write_file",
      serde_json::json!({"path": "new/file.txt", "content": "hi\n"}),
    ))
    .map_err(|e| e.to_string())?;
  let out = sb.apply(plan);
  ensure!(out.starts_with("Created"), "write_file: {out}");
  let out = sb
    .plan(&call(
      "read_file",
      serde_json::json!({"path": "inside.txt"}),
    ))
    .map(|p| sb.apply(p))
    .map_err(|e| e.to_string())?;
  ensure!(out == "inside\n", "read_file: {out}");
  let err = sb
    .plan(&call(
      "read_file",
      serde_json::json!({"path": "../outside/secret.txt"}),
    ))
    .unwrap_err()
    .to_string();
  ensure!(err.contains("outside the project folder"), "{err}");
  let log = fs::read_to_string(data.join(audit::FILE_NAME))
    .map_err(|e| format!("audit log: {e}"))?;
  ensure!(log.lines().count() == 3, "audit log has: {log}");
  ensure!(sb.take_audit_error().is_none(), "audit error");
  println!("file tools and audit log under Landlock: ok");

  // 6. HTTPS (DNS, TLS roots, the connection) after the restriction. The
  //    runtime is built only now, so its threads are restricted too.
  if std::env::var_os("CHOOK_TEST_OFFLINE").is_some() {
    println!("HTTPS check skipped (CHOOK_TEST_OFFLINE)");
  } else {
    let runtime = tokio::runtime::Builder::new_multi_thread()
      .enable_all()
      .build()
      .map_err(|e| e.to_string())?;
    runtime.block_on(async {
      for (name, client) in [
        ("client built before", early_client),
        (
          "client built after",
          reqwest::Client::builder()
            .build()
            .map_err(|e| e.to_string())?,
        ),
      ] {
        let response = client
          .get(HTTPS_PROBE)
          .send()
          .await
          .map_err(|e| format!("HTTPS GET with {name}: {e:?}"))?;
        let status = response.status().as_u16();
        ensure!(status == 204, "HTTPS GET with {name}: status {status}");
        println!("HTTPS GET {HTTPS_PROBE} with {name} the restriction: 204");
      }
      Ok::<(), String>(())
    })?;
  }

  // 7. Wayland: connecting to the compositor's socket is not restricted
  //    (no ResolveUnix right before ABI 9), so the clipboard keeps working.
  if let (Some(dir), Some(display)) = (
    std::env::var_os("XDG_RUNTIME_DIR"),
    std::env::var_os("WAYLAND_DISPLAY"),
  ) {
    let socket = std::path::Path::new(&dir).join(display);
    match std::os::unix::net::UnixStream::connect(&socket) {
      Ok(_) => println!("Wayland socket {}: connect ok", socket.display()),
      Err(e) => println!("Wayland socket {}: {e}", socket.display()),
    }
  }
  println!("restricted child: clipboard {}", clipboard_probe());
  Ok(())
}

#[cfg(not(target_os = "linux"))]
fn child(_: &std::path::Path) -> Result<(), String> {
  Ok(())
}
