//! The status line follows the usage during a turn, on a real terminal:
//! chook runs in a tmux server of the test's own (`tmux -L`), against a
//! scripted provider that holds its second answer until the test lets it
//! go. While the model works on that one, the status line already shows
//! what the first request cost and the answer's tokens so far; once it is
//! done, the session's total and the last answer.
//!
//! Skipped (with a note) where tmux is not installed.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// How long the screen may take to show what the test waits for.
const LIMIT: Duration = Duration::from_secs(120);

/// The first answer calls a tool; the one after its result waits for
/// `go`, then answers. Each costs a quarter.
#[derive(Default)]
struct Script {
  go: AtomicBool,
  asked: AtomicUsize,
}

fn provider(script: Arc<Script>) -> String {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let url = format!("http://{}/v1", listener.local_addr().unwrap());
  thread::spawn(move || {
    for stream in listener.incoming().flatten() {
      let script = Arc::clone(&script);
      thread::spawn(move || answer(stream, &script));
    }
  });
  url
}

fn answer(mut stream: TcpStream, script: &Script) {
  let mut reader = BufReader::new(stream.try_clone().unwrap());
  let mut first = String::new();
  if reader.read_line(&mut first).is_err() {
    return;
  }
  let mut len = 0;
  loop {
    let mut h = String::new();
    if reader.read_line(&mut h).unwrap_or(0) == 0 {
      return;
    }
    let h = h.trim_end();
    if h.is_empty() {
      break;
    }
    if let Some((k, v)) = h.split_once(':')
      && k.eq_ignore_ascii_case("content-length")
    {
      len = v.trim().parse().unwrap_or(0);
    }
  }
  let mut body = vec![0; len];
  if reader.read_exact(&mut body).is_err() {
    return;
  }
  if first.starts_with("GET") {
    let body = r#"{"object":"list","data":[{"id":"m"}]}"#;
    let _ = write!(
      stream,
      "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
       Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
      body.len()
    );
    return;
  }
  let req: Value = serde_json::from_slice(&body).unwrap_or_default();
  let after_tool = req["messages"]
    .as_array()
    .is_some_and(|m| m.iter().any(|m| m["role"] == "tool"));
  script.asked.fetch_add(1, Ordering::SeqCst);
  let delta = if after_tool {
    let deadline = Instant::now() + LIMIT;
    while !script.go.load(Ordering::SeqCst) && Instant::now() < deadline {
      thread::sleep(Duration::from_millis(20));
    }
    json!({"content": "All done."})
  } else {
    json!({"tool_calls": [{"index": 0, "id": "c1", "type": "function",
      "function": {"name": "read_file",
                   "arguments": json!({"path": "a.txt"}).to_string()}}]})
  };
  let _ = write!(
    stream,
    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
     Connection: close\r\n\r\n"
  );
  let chunk = json!({"choices": [{"index": 0, "delta": delta}]});
  let usage = json!({"choices": [], "usage": {"prompt_tokens": 41_200,
    "completion_tokens": 2_100, "cost": 0.25}});
  let _ = write!(stream, "data: {chunk}\n\ndata: {usage}\n\ndata: [DONE]\n\n");
}

/// A tmux server of this test's own; only it is ever killed.
struct Tmux {
  socket: String,
}

impl Tmux {
  fn run(&self, args: &[&str]) -> String {
    let out = Command::new("tmux")
      .args(["-L", &self.socket, "-f", "/dev/null"])
      .args(args)
      .env_remove("TMUX")
      .output()
      .expect("tmux");
    assert!(
      out.status.success(),
      "tmux {args:?}: {}",
      String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
  }

  fn screen(&self) -> Vec<String> {
    self
      .run(&["capture-pane", "-p", "-t", "chat"])
      .lines()
      .map(|l| l.trim_end().to_string())
      .collect()
  }

  /// Waits until the screen fits `ok`; returns it.
  fn wait(&self, what: &str, ok: impl Fn(&[String]) -> bool) -> Vec<String> {
    let deadline = Instant::now() + LIMIT;
    loop {
      let screen = self.screen();
      if ok(&screen) {
        return screen;
      }
      assert!(
        Instant::now() < deadline,
        "the screen never showed {what}:\n{}",
        screen.join("\n")
      );
      thread::sleep(Duration::from_millis(100));
    }
  }
}

impl Drop for Tmux {
  fn drop(&mut self) {
    let _ = Command::new("tmux")
      .args(["-L", &self.socket, "kill-server"])
      .env_remove("TMUX")
      .output();
  }
}

fn tmux_available() -> bool {
  Command::new("tmux")
    .arg("-V")
    .output()
    .is_ok_and(|o| o.status.success())
}

fn scratch() -> PathBuf {
  let dir = std::env::temp_dir()
    .join(format!("chook-tui-usage-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(dir.join("project")).unwrap();
  std::fs::write(dir.join("project").join("a.txt"), "alpha\n").unwrap();
  std::fs::write(dir.join("config.toml"), "fun = false\n").unwrap();
  dir
}

/// Starts chook in a tmux window of 120 by 40, the inline layout.
fn start(home: &Path, url: &str) -> Tmux {
  let tmux = Tmux {
    socket: format!("chook-usage-{}", std::process::id()),
  };
  let mut args: Vec<String> = [
    "new-session",
    "-d",
    "-s",
    "chat",
    "-x",
    "120",
    "-y",
    "40",
    "-c",
  ]
  .iter()
  .map(|s| s.to_string())
  .collect();
  args.push(home.join("project").display().to_string());
  args.extend(["env".to_string(), "-i".to_string()]);
  for (k, v) in [
    ("PATH", std::env::var("PATH").unwrap_or_default()),
    ("HOME", home.display().to_string()),
    (
      "XDG_CONFIG_HOME",
      home.join("xdg-config").display().to_string(),
    ),
    ("XDG_DATA_HOME", home.join("xdg-data").display().to_string()),
    (
      "CHOOK_CONFIG",
      home.join("config.toml").display().to_string(),
    ),
    ("CHOOK_API_KEY", "sk-test".to_string()),
    ("CHOOK_NO_MODEL_DOWNLOAD", "1".to_string()),
    ("CHOOK_ANIMATIONS", "off".to_string()),
    ("NO_COLOR", "1".to_string()),
    ("TERM", "xterm-256color".to_string()),
    ("LANG", "C.UTF-8".to_string()),
  ] {
    args.push(format!("{k}={v}"));
  }
  args.push(env!("CARGO_BIN_EXE_chook").to_string());
  for a in ["--url", url, "-m", "m", "--mode", "auto-edit", "--inline"] {
    args.push(a.to_string());
  }
  let refs: Vec<&str> = args.iter().map(String::as_str).collect();
  tmux.run(&refs);
  tmux.wait("the input box", |s| {
    s.iter().any(|l| l.contains("Ask anything"))
  });
  tmux
}

/// The status line: the one naming the model's mode.
fn status_line(screen: &[String]) -> Option<&str> {
  screen
    .iter()
    .rev()
    .find(|l| l.contains(" · auto-edit"))
    .map(String::as_str)
}

#[test]
fn the_status_line_shows_the_cost_while_the_model_works() {
  if !tmux_available() {
    eprintln!("tmux is not installed; the terminal test is skipped");
    return;
  }
  let home = scratch();
  let script = Arc::new(Script::default());
  let url = provider(Arc::clone(&script));
  let tmux = start(&home, &url);
  tmux.run(&["send-keys", "-t", "chat", "-l", "look at a"]);
  tmux.run(&["send-keys", "-t", "chat", "Enter"]);
  let deadline = Instant::now() + LIMIT;
  while script.asked.load(Ordering::SeqCst) < 2 {
    assert!(Instant::now() < deadline, "the model was not asked twice");
    thread::sleep(Duration::from_millis(20));
  }

  // The second answer is held back: the turn runs, and the first
  // request's cost and tokens are on the status line already.
  let screen = tmux.wait("the first request's cost mid-turn", |s| {
    status_line(s).is_some_and(|l| l.contains("session $0.25"))
  });
  let line = status_line(&screen).unwrap();
  assert!(line.contains("this turn 41k in → 2.1k out"), "{line}");
  assert_eq!(script.asked.load(Ordering::SeqCst), 2);

  // Done: both requests, and the last answer instead.
  script.go.store(true, Ordering::SeqCst);
  let screen = tmux.wait("the session's cost after the turn", |s| {
    status_line(s).is_some_and(|l| l.contains("session $0.50"))
  });
  let line = status_line(&screen).unwrap();
  assert!(line.contains("last 82400→4200"), "{line}");
  assert!(!line.contains("this answer"), "{line}");
  let _ = std::fs::remove_dir_all(&home);
}
