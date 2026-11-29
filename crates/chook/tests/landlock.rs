//! Real Landlock test. Landlock cannot be undone inside a process, so this
//! is its own test binary without the test harness (`harness = false` in
//! Cargo.toml). It starts itself again as a child process, which is
//! single-threaded, restricts itself exactly as chook will, and checks
//! what still works; the parent prepares and removes the temporary files.
//!
//! Three children run, each locked in its own way: the file system rules
//! and the file tools (and chook's own temporary folder, which stays usable
//! while the system's shared one does not); the network rules (`network =
//! "provider"`: TCP only to one port, skipped where the kernel's Landlock
//! ABI is older than 4); the supervisor doing for a locked process what it
//! may not do itself (writing the user's config and keys); and a session
//! with several folders, one of them read-only.
//!
//! It needs network access for the HTTPS check; set `CHOOK_TEST_OFFLINE=1`
//! to skip that part.

// Elsewhere main() only says that it skips, leaving the rest unused.
#![cfg_attr(not(target_os = "linux"), allow(unused_imports, dead_code))]

use chook_core::{audit, lockdown, sandbox, tools};

use std::process::ExitCode;

/// A neutral endpoint that answers 204 No Content.
const HTTPS_PROBE: &str = "https://www.google.com/generate_204";

/// Set in the child process to the base folder it works in.
const CHILD_ENV: &str = "CHOOK_LANDLOCK_CHILD";
/// Which checks the child runs: `files` (the default), `net` or
/// `supervisor`.
const MODE_ENV: &str = "CHOOK_LANDLOCK_MODE";
/// For the `net` child: the port it may connect to, and one it may not.
const ALLOWED_ENV: &str = "CHOOK_LANDLOCK_ALLOWED";
const DENIED_ENV: &str = "CHOOK_LANDLOCK_DENIED";
const UDP_ENV: &str = "CHOOK_LANDLOCK_UDP";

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
    Some(base) => {
      let base = std::path::Path::new(&base);
      match std::env::var(MODE_ENV).as_deref() {
        Ok("net") => net_child(base),
        Ok("supervisor") => supervisor_child(base),
        Ok("folders") => folders_child(base),
        _ => child(base),
      }
    }
    None => parent()
      .and_then(|()| net_parent())
      .and_then(|()| supervisor_parent())
      .and_then(|()| folders_parent()),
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
  // The child's temporary folder: emptied at its end. Under the lock it
  // may not remove the folder itself when that lies outside its data
  // folder ($XDG_RUNTIME_DIR); the unlocked launcher or the next start
  // does, which this parent stands in for.
  let scratch = std::path::PathBuf::from(
    fs::read_to_string(base.join("root/scratch-root.txt"))
      .map_err(|e| format!("the child named no temporary folder: {e}"))?,
  );
  if scratch.exists() {
    let left: Vec<String> = fs::read_dir(&scratch)
      .map_err(|e| e.to_string())?
      .map(|e| e.map(|e| e.file_name().to_string_lossy().into_owned()))
      .collect::<Result<_, _>>()
      .map_err(|e| e.to_string())?;
    ensure!(
      left == [".lock"] || left.is_empty(),
      "the child's temporary folder still holds {left:?}"
    );
    fs::remove_dir_all(&scratch).map_err(|e| e.to_string())?;
  }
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
  use std::os::unix::ffi::OsStrExt;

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

  // 1b. Threads that were joined do not count, although /proc may still
  // list them for a moment (as the memory database's writer threads,
  // started and joined while a helper opens its layers).
  let mut still_listed = 0;
  for _ in 0..500 {
    std::thread::spawn(|| {}).join().ok();
    if lockdown::sole_thread(std::time::Duration::ZERO).is_err() {
      still_listed += 1;
    }
    lockdown::sole_thread(lockdown::THREAD_EXIT_WAIT).map_err(|others| {
      format!("a joined thread still counts: {}", others.join(", "))
    })?;
  }
  println!("joined threads still listed right after join: {still_listed}/500");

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

  // 4b. chook's own temporary folder (chook_core::scratch) is part of
  //     the lock; the system's shared one is not.
  let scratch =
    chook_core::scratch::root().map_err(|e| format!("scratch root: {e}"))?;
  println!("temporary folder: {}", scratch.display());
  let note = chook_core::scratch::file("probe", "txt")
    .map_err(|e| format!("scratch file under the lock: {e}"))?;
  fs::write(note.path(), "scratch\n")
    .map_err(|e| format!("writing the scratch file: {e}"))?;
  ensure!(
    fs::read_to_string(note.path()).is_ok_and(|t| t == "scratch\n"),
    "the scratch file did not read back"
  );
  {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(note.path())
      .map_err(|e| e.to_string())?
      .permissions()
      .mode();
    ensure!(mode & 0o777 == 0o600, "scratch file mode {mode:o}");
  }
  let dir = chook_core::scratch::dir("probe")
    .map_err(|e| format!("scratch folder under the lock: {e}"))?;
  fs::write(dir.path().join("inner"), "x").map_err(|e| e.to_string())?;
  drop(dir);
  drop(note);
  let pid = std::process::id();
  eacces(
    "creating a file in the system temporary folder",
    fs::write(std::env::temp_dir().join(format!("chook-ll-{pid}")), "x"),
  )?;
  eacces(
    "creating a file in /tmp",
    fs::write(format!("/tmp/chook-ll-{pid}"), "x"),
  )?;
  fs::write(
    root.join("scratch-root.txt"),
    scratch.as_os_str().as_bytes(),
  )
  .map_err(|e| e.to_string())?;
  chook_core::scratch::file("left", "txt")
    .map_err(|e| e.to_string())?
    .keep();
  // The end of a session: emptied (removed, where the lock allows it).
  chook_core::scratch::cleanup();
  println!("the temporary folder under Landlock: ok");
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

/// Runs the `folders` child: a project of `api` (read-write) and `notes`
/// (read-only), locked as chook locks it.
fn folders_parent() -> Result<(), String> {
  use std::fs;
  let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
  let base = fs::canonicalize(temp.path()).map_err(|e| e.to_string())?;
  for dir in ["api", "notes", "outside"] {
    fs::create_dir_all(base.join(dir)).map_err(|e| e.to_string())?;
  }
  fs::write(base.join("notes/todo.md"), "- ship\n")
    .map_err(|e| e.to_string())?;
  let exe = std::env::current_exe().map_err(|e| e.to_string())?;
  let status = std::process::Command::new(exe)
    .env(CHILD_ENV, &base)
    .env(MODE_ENV, "folders")
    // Its temporary folder then lies in the throwaway data folder: a
    // locked process can empty but not remove one in $XDG_RUNTIME_DIR.
    .env_remove("XDG_RUNTIME_DIR")
    .status()
    .map_err(|e| format!("cannot start the folders child: {e}"))?;
  if status.code() == Some(SKIPPED_EXIT) {
    println!("landlock folders: SKIPPED, not enforced on this kernel");
    return Ok(());
  }
  ensure!(status.success(), "the folders child failed: {status}");
  ensure!(
    !base.join("notes/planted.md").exists(),
    "the child wrote into the read-only folder"
  );
  ensure!(
    fs::read_to_string(base.join("notes/todo.md"))
      .is_ok_and(|t| t == "- ship\n"),
    "the read-only folder's file changed"
  );
  ensure!(
    fs::read_to_string(base.join("api/new.rs")).is_ok_and(|t| t == "x\n"),
    "the child's write_file into api did not arrive"
  );
  println!("landlock folders: all checks passed");
  Ok(())
}

#[cfg(target_os = "linux")]
fn folders_child(base: &std::path::Path) -> Result<(), String> {
  use std::fs;

  use chook_core::projects::{Folder, FolderAccess};
  use lockdown::Level;
  use sandbox::{Access, Sandbox};
  use tools::ToolCall;

  let folder = |name: &str, access| Folder {
    name: name.into(),
    path: base.join(name),
    access,
  };
  let folders = [
    folder("api", FolderAccess::Write),
    folder("notes", FolderAccess::Read),
  ];
  let data = base.join("data");
  let rules = lockdown::Rules::for_folders(&folders, &data);
  let report = lockdown::restrict_with(&rules)
    .map_err(|e| format!("restrict_with: {e:#}"))?;
  println!("{}", report.summary());
  if report.level == Level::NotEnforced {
    std::process::exit(SKIPPED_EXIT);
  }
  let eacces = |what: &str, r: std::io::Result<()>| -> Result<(), String> {
    match r {
      Err(e) if e.raw_os_error() == Some(libc::EACCES) => {
        println!("kernel refused {what}: {e}");
        Ok(())
      }
      Err(e) => Err(format!("{what}: expected EACCES, got {e}")),
      Ok(()) => Err(format!("{what}: succeeded")),
    }
  };
  // The kernel: the read-only folder can be read and listed, not changed.
  let todo = fs::read_to_string(base.join("notes/todo.md"))
    .map_err(|e| format!("reading the read-only folder: {e}"))?;
  ensure!(todo == "- ship\n", "read {todo:?}");
  fs::read_dir(base.join("notes")).map_err(|e| format!("listing: {e}"))?;
  eacces(
    "creating a file in the read-only folder",
    fs::write(base.join("notes/planted.md"), "x"),
  )?;
  eacces(
    "changing a file in the read-only folder",
    fs::write(base.join("notes/todo.md"), "x"),
  )?;
  eacces(
    "reading outside the folders",
    fs::read_dir(base.join("outside")).map(drop),
  )?;
  fs::write(base.join("api/probe"), "x").map_err(|e| format!("api: {e}"))?;
  fs::remove_file(base.join("api/probe")).map_err(|e| e.to_string())?;

  // The file tools refuse first, with a message for the model.
  let sb = Sandbox::new(base.join("api"), Access::ReadWrite)
    .and_then(|s| s.with_folders(&folders))
    .map_err(|e| e.to_string())?;
  let call = |name: &str, args: serde_json::Value| ToolCall {
    id: "1".into(),
    name: name.into(),
    arguments: args.to_string(),
  };
  let err = sb
    .plan(&call(
      "write_file",
      serde_json::json!({"path": "notes/planted.md", "content": "x"}),
    ))
    .unwrap_err()
    .to_string();
  ensure!(err.contains("may only read"), "{err}");
  let plan = sb
    .plan(&call(
      "write_file",
      serde_json::json!({"path": "api/new.rs", "content": "x\n"}),
    ))
    .map_err(|e| e.to_string())?;
  let out = sb.apply(plan);
  ensure!(out.starts_with("Created `api/new.rs`"), "{out}");
  let out = sb
    .plan(&call(
      "read_file",
      serde_json::json!({"path": "notes/todo.md"}),
    ))
    .map(|p| sb.apply(p))
    .map_err(|e| e.to_string())?;
  ensure!(out == "- ship\n", "{out}");
  println!("folders under Landlock: ok");
  Ok(())
}

#[cfg(not(target_os = "linux"))]
fn folders_child(_: &std::path::Path) -> Result<(), String> {
  Ok(())
}

/// Runs the `net` child against two local TCP listeners: one on the port
/// it may connect to, one on a port it may not.
fn net_parent() -> Result<(), String> {
  use std::net::{TcpListener, UdpSocket};
  let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
  let base = std::fs::canonicalize(temp.path()).map_err(|e| e.to_string())?;
  std::fs::create_dir_all(base.join("root")).map_err(|e| e.to_string())?;
  let allowed = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
  let denied = TcpListener::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
  let udp = UdpSocket::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
  let port = |l: &TcpListener| l.local_addr().map(|a| a.port()).unwrap_or(0);
  let (a, d) = (port(&allowed), port(&denied));
  let u = udp.local_addr().map(|a| a.port()).unwrap_or(0);
  for listener in [allowed, denied] {
    std::thread::spawn(move || {
      for stream in listener.incoming() {
        drop(stream);
      }
    });
  }
  let exe = std::env::current_exe().map_err(|e| e.to_string())?;
  let status = std::process::Command::new(exe)
    .env(CHILD_ENV, &base)
    .env(MODE_ENV, "net")
    // Its temporary folder then lies in the throwaway data folder: a
    // locked process can empty but not remove one in $XDG_RUNTIME_DIR.
    .env_remove("XDG_RUNTIME_DIR")
    .env(ALLOWED_ENV, a.to_string())
    .env(DENIED_ENV, d.to_string())
    .env(UDP_ENV, u.to_string())
    .status()
    .map_err(|e| format!("cannot start the net child: {e}"))?;
  if status.code() == Some(SKIPPED_EXIT) {
    println!("landlock network: SKIPPED, the kernel cannot restrict TCP");
    return Ok(());
  }
  ensure!(status.success(), "the network child failed: {status}");
  let mut buf = [0u8; 16];
  udp
    .set_read_timeout(Some(std::time::Duration::from_secs(5)))
    .map_err(|e| e.to_string())?;
  let got = udp
    .recv(&mut buf)
    .map_err(|e| format!("no UDP datagram: {e}"))?;
  ensure!(&buf[..got] == b"dns?", "UDP datagram: {:?}", &buf[..got]);
  println!("landlock network: all checks passed");
  Ok(())
}

/// Locks itself in with TCP connections allowed only to one port.
#[cfg(target_os = "linux")]
fn net_child(base: &std::path::Path) -> Result<(), String> {
  use std::io::ErrorKind;
  use std::net::{TcpStream, ToSocketAddrs, UdpSocket};

  let num = |name: &str| -> Result<u16, String> {
    std::env::var(name)
      .ok()
      .and_then(|v| v.parse().ok())
      .ok_or_else(|| format!("{name} is not set"))
  };
  let (allowed, denied, udp) =
    (num(ALLOWED_ENV)?, num(DENIED_ENV)?, num(UDP_ENV)?);
  let provider = format!("http://127.0.0.1:{allowed}/v1");
  let ports = lockdown::connect_ports(&provider, &[]);
  ensure!(ports == [allowed, 53], "ports from the URL: {ports:?}");
  let rules =
    lockdown::Rules::for_session(&base.join("root"), &base.join("data"))
      .with_connect(Some(ports));
  let report =
    lockdown::restrict_with(&rules).map_err(|e| format!("restrict: {e:#}"))?;
  println!("{} · {}", report.summary(), report.network.describe());
  println!("kernel Landlock ABI: {:?}", lockdown::kernel_abi());
  match &report.network {
    lockdown::Net::Restricted(_) => {}
    lockdown::Net::Unavailable(why) => {
      println!("network not restricted: {why}");
      std::process::exit(SKIPPED_EXIT);
    }
    lockdown::Net::Any => return Err("the network was not restricted".into()),
  }
  if report.level == lockdown::Level::NotEnforced {
    std::process::exit(SKIPPED_EXIT);
  }
  TcpStream::connect(("127.0.0.1", allowed))
    .map_err(|e| format!("connect to the provider port {allowed}: {e}"))?;
  println!("connect to the provider port {allowed}: ok");
  match TcpStream::connect(("127.0.0.1", denied)) {
    Err(e) if e.raw_os_error() == Some(libc::EACCES) => {
      println!("kernel refused connecting to port {denied}: {e}");
    }
    Err(e) => return Err(format!("port {denied}: expected EACCES, got {e}")),
    Ok(_) => return Err(format!("connected to port {denied}")),
  }
  match std::net::TcpListener::bind("127.0.0.1:0") {
    Err(e) if e.kind() == ErrorKind::PermissionDenied => {
      println!("kernel refused binding a TCP port: {e}");
    }
    Err(e) => return Err(format!("bind: expected EACCES, got {e}")),
    Ok(_) => return Err("bound a TCP port".into()),
  }
  // UDP is not restricted (no UDP rules before ABI 10), which is what
  // keeps ordinary DNS lookups working.
  let socket = UdpSocket::bind("127.0.0.1:0").map_err(|e| e.to_string())?;
  socket
    .send_to(b"dns?", ("127.0.0.1", udp))
    .map_err(|e| format!("UDP send: {e}"))?;
  println!("UDP datagram to port {udp}: sent (UDP is not restricted)");
  let local = ("localhost", 80)
    .to_socket_addrs()
    .map_err(|e| format!("resolving localhost: {e}"))?
    .count();
  println!("resolving localhost: {local} addresses");
  if std::env::var_os("CHOOK_TEST_OFFLINE").is_none() {
    match ("example.com", 443).to_socket_addrs() {
      Ok(addrs) => println!(
        "DNS lookup of example.com under the restriction: {} addresses",
        addrs.count()
      ),
      Err(e) => return Err(format!("DNS lookup under the restriction: {e}")),
    }
  }
  Ok(())
}

#[cfg(not(target_os = "linux"))]
fn net_child(_: &std::path::Path) -> Result<(), String> {
  Ok(())
}

/// Runs the `supervisor` child, then checks from outside that the
/// supervisor wrote the user's config and key.
fn supervisor_parent() -> Result<(), String> {
  use std::fs;
  let temp = tempfile::tempdir().map_err(|e| e.to_string())?;
  let base = fs::canonicalize(temp.path()).map_err(|e| e.to_string())?;
  for dir in ["root", "cfg"] {
    fs::create_dir_all(base.join(dir)).map_err(|e| e.to_string())?;
  }
  let config = base.join("cfg/config.toml");
  fs::write(&config, "# Mine.\nkey_store = \"file\"\n")
    .map_err(|e| e.to_string())?;
  let exe = std::env::current_exe().map_err(|e| e.to_string())?;
  let status = std::process::Command::new(exe)
    .env(CHILD_ENV, &base)
    .env(MODE_ENV, "supervisor")
    // Its temporary folder then lies in the throwaway data folder: a
    // locked process can empty but not remove one in $XDG_RUNTIME_DIR.
    .env_remove("XDG_RUNTIME_DIR")
    .status()
    .map_err(|e| format!("cannot start the supervisor child: {e}"))?;
  if status.code() == Some(SKIPPED_EXIT) {
    println!("landlock supervisor: SKIPPED, not enforced on this kernel");
    return Ok(());
  }
  ensure!(status.success(), "the supervisor child failed: {status}");
  let text = fs::read_to_string(&config).map_err(|e| e.to_string())?;
  ensure!(
    text.starts_with("# Mine."),
    "config lost its comment: {text}"
  );
  ensure!(
    text.contains("allow = [\"edit:src/main.rs\"]"),
    "rule missing: {text}"
  );
  ensure!(text.contains("default = \"gw\""), "default missing: {text}");
  let key = fs::read_to_string(base.join("cfg/keys/gw"))
    .map_err(|e| format!("key file: {e}"))?;
  ensure!(key.trim() == "sk-kept", "key file holds {key:?}");
  println!("landlock supervisor: all checks passed");
  Ok(())
}

/// Starts the supervisor, locks itself in, and has the supervisor write
/// what the lock keeps it from writing.
#[cfg(target_os = "linux")]
fn supervisor_child(base: &std::path::Path) -> Result<(), String> {
  use std::io::{BufRead, BufReader, Write};
  use std::process::{Command, Stdio};

  let root = base.join("root");
  let config = base.join("cfg/config.toml");
  let mut child = Command::new(env!("CARGO_BIN_EXE_chook"))
    .arg("__supervisor")
    .env("CHOOK_CONFIG", &config)
    .env("HOME", base)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::inherit())
    .spawn()
    .map_err(|e| format!("cannot start the supervisor: {e}"))?;
  let mut stdin = child.stdin.take().ok_or("no stdin")?;
  let mut stdout = BufReader::new(child.stdout.take().ok_or("no stdout")?);
  let mut send =
    |line: serde_json::Value| -> Result<serde_json::Value, String> {
      writeln!(stdin, "{line}").map_err(|e| e.to_string())?;
      stdin.flush().map_err(|e| e.to_string())?;
      let mut answer = String::new();
      stdout.read_line(&mut answer).map_err(|e| e.to_string())?;
      serde_json::from_str(&answer).map_err(|e| format!("{answer:?}: {e}"))
    };
  let ready = send(serde_json::json!({
    "root": root, "helpers": null, "exec": []
  }))?;
  ensure!(ready["type"] == "ready", "supervisor: {ready}");

  let report = lockdown::restrict_session(&root, &base.join("data"))
    .map_err(|e| format!("restrict_session: {e:#}"))?;
  if report.level == lockdown::Level::NotEnforced {
    std::process::exit(SKIPPED_EXIT);
  }
  match std::fs::write(base.join("cfg/direct.txt"), "x") {
    Err(e) if e.raw_os_error() == Some(libc::EACCES) => {
      println!("kernel refused writing the config folder directly: {e}");
    }
    other => {
      return Err(format!("direct write: expected EACCES, got {other:?}"));
    }
  }
  let added = send(serde_json::json!({
    "op": "add_rule", "class": "edit", "glob": "src/main.rs",
    "policy": "allow"
  }))?;
  ensure!(added["type"] == "rule_added", "add_rule: {added}");
  println!("add_rule through the supervisor: {}", added["rule"]);
  let saved = send(serde_json::json!({
    "op": "save_login", "provider": "gw", "url": "https://gw.example/v1",
    "key": "sk-kept", "make_default": true
  }))?;
  ensure!(saved["type"] == "login_saved", "save_login: {saved}");
  println!("save_login through the supervisor: {}", saved["messages"]);
  let bye = send(serde_json::json!({"op": "shutdown"}))?;
  ensure!(bye["type"] == "bye", "shutdown: {bye}");
  let _ = child.wait();
  Ok(())
}

#[cfg(not(target_os = "linux"))]
fn supervisor_child(_: &std::path::Path) -> Result<(), String> {
  Ok(())
}
