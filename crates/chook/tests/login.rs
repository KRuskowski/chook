//! `chook --login` and `--logout` end to end, typed into a real
//! pseudo-terminal like a person would: the key is entered with echo off,
//! tried against a mock server, stored in a file, and then used by a plain
//! `chook "question"` without any environment variable.
//!
//! Unix only: it needs a pty and a controlling terminal.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::fd::{FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

const GOOD: &str = "sk-pty-good";
const BAD: &str = "sk-pty-wrong";

/// Answers /v1/models (200 for [`GOOD`], 401 otherwise) and streams a
/// short chat answer for [`GOOD`]. Records the Authorization headers.
fn mock() -> (String, Arc<Mutex<Vec<String>>>) {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let url = format!("http://{}/v1", listener.local_addr().unwrap());
  let seen = Arc::new(Mutex::new(Vec::new()));
  let log = Arc::clone(&seen);
  thread::spawn(move || {
    for stream in listener.incoming().flatten() {
      let log = Arc::clone(&log);
      thread::spawn(move || serve(stream, &log));
    }
  });
  (url, seen)
}

fn serve(mut stream: TcpStream, log: &Mutex<Vec<String>>) {
  let mut reader = BufReader::new(stream.try_clone().unwrap());
  let mut first = String::new();
  reader.read_line(&mut first).unwrap_or(0);
  let mut auth = String::new();
  let mut len = 0;
  loop {
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
      break;
    }
    let lower = line.to_lowercase();
    if lower.starts_with("authorization:") {
      auth = line.trim()["authorization:".len()..].trim().to_string();
    }
    if let Some(v) = lower.strip_prefix("content-length:") {
      len = v.trim().parse().unwrap_or(0);
    }
  }
  let mut body = vec![0; len];
  let _ = reader.read_exact(&mut body);
  log.lock().unwrap().push(auth.clone());
  let good = auth == format!("Bearer {GOOD}");
  let reply = |stream: &mut TcpStream, status: &str, body: &str| {
    let _ = write!(
      stream,
      "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
       Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
      body.len()
    );
  };
  if !good {
    let body = r#"{"error":{"message":"Incorrect API key provided"}}"#;
    return reply(&mut stream, "401 Unauthorized", body);
  }
  if first.starts_with("GET /v1/models") {
    let body = r#"{"data":[{"id":"mock-b"},{"id":"mock-a"}]}"#;
    return reply(&mut stream, "200 OK", body);
  }
  let _ = write!(
    stream,
    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
     Connection: close\r\n\r\n"
  );
  for piece in ["Hello", " from", " the mock"] {
    let chunk = serde_json::json!({
      "choices": [{"index": 0, "delta": {"content": piece}}],
    });
    let _ = write!(stream, "data: {chunk}\n\n");
  }
  let _ = write!(stream, "data: [DONE]\n\n");
}

/// A scratch home with a config that keeps keys in files.
struct Home {
  dir: tempfile::TempDir,
}

impl Home {
  fn new() -> Home {
    let home = Home {
      dir: tempfile::tempdir().unwrap(),
    };
    std::fs::write(home.config(), "# Test settings.\nkey_store = \"file\"\n")
      .unwrap();
    home
  }

  fn config(&self) -> PathBuf {
    self.dir.path().join("config.toml")
  }

  fn keys(&self) -> PathBuf {
    self.dir.path().join("keys")
  }

  /// chook with nothing from the developer's environment: no API keys,
  /// no session bus (so no system keyring), no real config folder.
  fn command(&self, args: &[&str]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chook"));
    // Tests never download the local model.
    cmd
      .args(args)
      .env_clear()
      .env("CHOOK_NO_MODEL_DOWNLOAD", "1");
    if let Some(path) = std::env::var_os("PATH") {
      cmd.env("PATH", path);
    }
    let d = self.dir.path();
    cmd
      .env("HOME", d)
      .env("XDG_CONFIG_HOME", d.join("xdg-config"))
      .env("XDG_DATA_HOME", d.join("xdg-data"))
      .env("CHOOK_CONFIG", self.config())
      .env("CHOOK_ANIMATIONS", "off")
      .env("NO_COLOR", "1")
      .env("TERM", "dumb");
    cmd
  }

  fn run(&self, args: &[&str]) -> Output {
    self
      .command(args)
      .stdin(Stdio::null())
      .output()
      .expect("run chook")
  }
}

/// chook running in a pseudo-terminal that is its controlling terminal.
struct Pty {
  child: Child,
  master: std::fs::File,
  output: Arc<Mutex<String>>,
}

impl Pty {
  fn spawn(mut cmd: Command) -> Pty {
    let (mut master, mut slave) = (0, 0);
    // SAFETY: openpty writes two file descriptors; the other arguments may
    // be null.
    let r = unsafe {
      libc::openpty(
        &mut master,
        &mut slave,
        std::ptr::null_mut(),
        std::ptr::null(),
        std::ptr::null(),
      )
    };
    assert_eq!(r, 0, "openpty failed");
    // SAFETY: both descriptors are open and owned from here on.
    let (master, slave) =
      unsafe { (OwnedFd::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
    let io = |fd: &OwnedFd| Stdio::from(fd.try_clone().unwrap());
    cmd.stdin(io(&slave)).stdout(io(&slave)).stderr(io(&slave));
    use std::os::unix::process::CommandExt;
    // SAFETY: setsid and ioctl are async-signal-safe.
    unsafe {
      cmd.pre_exec(|| {
        libc::setsid();
        // Make the pty (stdin) the controlling terminal, so /dev/tty is it.
        if libc::ioctl(0, libc::TIOCSCTTY as _, 0) != 0 {
          return Err(std::io::Error::last_os_error());
        }
        Ok(())
      });
    }
    let child = cmd.spawn().expect("spawn chook in a pty");
    drop(slave);
    let master = std::fs::File::from(master);
    let output = Arc::new(Mutex::new(String::new()));
    let mut reader = master.try_clone().unwrap();
    let sink = Arc::clone(&output);
    thread::spawn(move || {
      let mut buf = [0u8; 4096];
      // Ends with EIO once chook has exited and the pty is closed.
      while let Ok(n) = reader.read(&mut buf) {
        if n == 0 {
          break;
        }
        sink
          .lock()
          .unwrap()
          .push_str(&String::from_utf8_lossy(&buf[..n]));
      }
    });
    Pty {
      child,
      master,
      output,
    }
  }

  fn text(&self) -> String {
    self.output.lock().unwrap().clone()
  }

  /// Waits until the output contains `what` after byte `from`; returns
  /// the position after it.
  fn expect_from(&self, from: usize, what: &str) -> usize {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
      let text = self.text();
      if let Some(at) = text.get(from..).and_then(|t| t.find(what)) {
        return from + at + what.len();
      }
      if Instant::now() > deadline {
        panic!("timed out waiting for {what:?}; output so far:\n{text}");
      }
      thread::sleep(Duration::from_millis(20));
    }
  }

  fn send(&mut self, line: &str) {
    // A small pause, like a person: the prompt is out, echo is set.
    thread::sleep(Duration::from_millis(50));
    self.master.write_all(line.as_bytes()).unwrap();
    self.master.write_all(b"\r").unwrap();
    self.master.flush().unwrap();
  }

  fn wait(mut self) -> (std::process::ExitStatus, String) {
    let deadline = Instant::now() + Duration::from_secs(20);
    let status = loop {
      if let Some(status) = self.child.try_wait().unwrap() {
        break status;
      }
      if Instant::now() > deadline {
        let _ = self.child.kill();
        panic!("chook did not finish; output:\n{}", self.text());
      }
      thread::sleep(Duration::from_millis(20));
    };
    // Let the reader drain what is left.
    thread::sleep(Duration::from_millis(100));
    (status, self.text())
  }
}

fn mode(path: &Path) -> u32 {
  use std::os::unix::fs::PermissionsExt;
  std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn login_in_a_terminal_then_ask_then_logout() {
  let (url, seen) = mock();
  let home = Home::new();
  let mut pty = Pty::spawn(home.command(&["--login"]));

  // The provider list ends with "another OpenAI-compatible server…".
  let at = pty.expect_from(0, "another OpenAI-compatible server");
  let text = pty.text();
  let line = text[..at].lines().last().unwrap();
  let number = line.trim().split(')').next().unwrap().trim().to_string();
  let at = pty.expect_from(at, "Number (1-");
  pty.send(&number);
  let at = pty.expect_from(at, "Base URL of the server");
  pty.send(&url);
  let at = pty.expect_from(at, "Short name for it");
  pty.send("mock");

  // A wrong key is refused and asked for again.
  let at = pty.expect_from(at, "API key for mock (typing is hidden");
  pty.send(BAD);
  let at = pty.expect_from(at, "did not accept this key (HTTP 401");
  let at = pty.expect_from(at, "Enter it again? [Y/n]");
  pty.send("");
  let at = pty.expect_from(at, "API key for mock");
  pty.send(GOOD);
  let at = pty.expect_from(at, "The key works (2 models available).");
  // The one chook would choose first: among equals, the one listed
  // first.
  let at = pty.expect_from(at, "Default model for mock, e.g. mock-b, mock-a");
  pty.send("mock-a");
  let at = pty.expect_from(at, "Key saved to");
  let at = pty.expect_from(at, "Use mock by default from now on? [Y/n]");
  pty.send("y");
  pty.expect_from(at, "Ready: chook \"your question\"");
  let (status, transcript) = pty.wait();
  assert!(status.success(), "{transcript}");
  println!("--- pty transcript ---\n{transcript}\n---");

  // The key was never shown, and never went into the config file.
  assert!(!transcript.contains(GOOD), "key echoed:\n{transcript}");
  assert!(!transcript.contains(BAD), "key echoed:\n{transcript}");
  let config = std::fs::read_to_string(home.config()).unwrap();
  assert!(!config.contains(GOOD) && !config.contains(BAD), "{config}");
  assert!(config.starts_with("# Test settings.\n"), "{config}");
  assert!(config.contains("default = \"mock\""), "{config}");
  assert!(config.contains("[providers.mock]"), "{config}");
  assert!(config.contains("model = \"mock-a\""), "{config}");

  // It is in a private file.
  let key_file = home.keys().join("mock");
  assert_eq!(
    std::fs::read_to_string(&key_file).unwrap(),
    format!("{GOOD}\n")
  );
  assert_eq!(mode(&key_file), 0o600);
  assert_eq!(mode(&home.keys()), 0o700);
  assert!(transcript.contains(&key_file.display().to_string()));

  // --providers shows it without revealing it.
  let out = home.run(&["--providers"]);
  let table = String::from_utf8_lossy(&out.stdout).into_owned();
  assert!(out.status.success(), "{table}");
  let row = table.lines().find(|l| l.contains("mock-a")).unwrap();
  assert!(row.starts_with("* mock"), "{table}");
  assert!(row.contains("✓ stored (file)"), "{table}");
  assert!(!table.contains(GOOD));
  assert!(table.contains("* mock is used (default in the config file)"));

  // A question works with no key variable at all.
  let out = home.run(&["hi"]);
  let answer = String::from_utf8_lossy(&out.stdout).into_owned();
  assert!(
    out.status.success(),
    "{answer}{}",
    String::from_utf8_lossy(&out.stderr)
  );
  assert!(answer.contains("Hello from the mock"), "{answer}");
  assert_eq!(
    seen.lock().unwrap().last().map(String::as_str),
    Some(format!("Bearer {GOOD}").as_str())
  );

  // --logout removes it again.
  let out = home.run(&["--logout", "mock"]);
  let said = String::from_utf8_lossy(&out.stderr).into_owned();
  assert!(out.status.success(), "{said}");
  assert!(said.contains("Removed the key for mock"), "{said}");
  assert!(!key_file.exists());
  let out = home.run(&["--providers"]);
  let table = String::from_utf8_lossy(&out.stdout).into_owned();
  let row = table.lines().find(|l| l.contains("mock-a")).unwrap();
  assert!(row.contains("✗"), "{table}");
  let out = home.run(&["hi"]);
  assert!(!out.status.success());
  let err = String::from_utf8_lossy(&out.stderr).into_owned();
  assert!(err.contains("chook --login mock"), "{err}");
}

#[test]
fn logout_without_a_stored_key_says_so() {
  let home = Home::new();
  let out = home.run(&["--logout", "mistral"]);
  assert!(out.status.success());
  let said = String::from_utf8_lossy(&out.stderr).into_owned();
  assert!(said.contains("No key is stored for mistral."), "{said}");
}

#[test]
fn ctrl_c_while_typing_the_key_gives_the_terminal_back() {
  let home = Home::new();
  let mut pty = Pty::spawn(home.command(&["--login", "mistral"]));
  pty.expect_from(0, "API key for mistral");
  thread::sleep(Duration::from_millis(100));
  let echo = |pty: &Pty| {
    use std::os::fd::AsRawFd;
    // SAFETY: termios is plain data; the master fd is open. On Linux the
    // master reports the settings of the terminal side.
    let mut t: libc::termios = unsafe { std::mem::zeroed() };
    assert_eq!(
      unsafe { libc::tcgetattr(pty.master.as_raw_fd(), &mut t) },
      0
    );
    t.c_lflag & libc::ECHO != 0
  };
  assert!(!echo(&pty), "echo must be off while the key is typed");
  pty.master.write_all(b"sk-half\x03").unwrap();
  let master = pty.master.try_clone().unwrap();
  let (status, text) = pty.wait();
  assert_eq!(status.code(), Some(130), "{text}");
  let mut t: libc::termios = unsafe { std::mem::zeroed() };
  use std::os::fd::AsRawFd;
  assert_eq!(unsafe { libc::tcgetattr(master.as_raw_fd(), &mut t) }, 0);
  assert!(t.c_lflag & libc::ECHO != 0, "echo left off after Ctrl+C");
  assert!(!text.contains("sk-half"), "{text}");
  assert!(!home.keys().exists());
}
