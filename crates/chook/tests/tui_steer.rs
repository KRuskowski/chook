//! Typing while the model works, on a real terminal: chook runs in a tmux
//! server of the test's own (`tmux -L`), against a scripted provider that
//! holds its answers until the test lets them go. The screen is read
//! with `capture-pane`: text typed during a turn is in the box, Enter
//! queues it (listed above the box), Up takes it back, the queued message
//! reaches the model's next request after the tool round, and a question
//! for the user's yes that comes while they type never takes their
//! typing as its answer.
//!
//! Skipped (with a note) where tmux is not installed.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// How long the screen may take to show what a test waits for.
const LIMIT: Duration = Duration::from_secs(120);

/// The marker the model gets in front of a message added during a turn.
const MARK: &str = "[The user added this while you were working";

/// What the scripted model does: its first answer (`first`) waits for
/// `go[0]`, the one after the tool result says "All done." after `go[1]`.
struct Script {
  first: Value,
  go: [AtomicBool; 2],
  asked: AtomicUsize,
  bodies: Mutex<Vec<Value>>,
}

impl Script {
  fn new(first: Value) -> Arc<Script> {
    Arc::new(Script {
      first,
      go: [AtomicBool::new(false), AtomicBool::new(false)],
      asked: AtomicUsize::new(0),
      bodies: Mutex::new(Vec::new()),
    })
  }

  fn release(&self, i: usize) {
    self.go[i].store(true, Ordering::SeqCst);
  }

  fn wait_for(&self, i: usize) {
    let deadline = Instant::now() + LIMIT;
    while !self.go[i].load(Ordering::SeqCst) && Instant::now() < deadline {
      thread::sleep(Duration::from_millis(20));
    }
  }

  fn asked(&self) -> usize {
    self.asked.load(Ordering::SeqCst)
  }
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
  script.bodies.lock().unwrap().push(req);
  script.asked.fetch_add(1, Ordering::SeqCst);
  let delta = if after_tool {
    script.wait_for(1);
    json!({"content": "All done."})
  } else {
    script.wait_for(0);
    script.first.clone()
  };
  let _ = write!(
    stream,
    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
     Connection: close\r\n\r\n"
  );
  let chunk = json!({"choices": [{"index": 0, "delta": delta}]});
  let _ = write!(
    stream,
    "data: {chunk}\n\ndata: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":3,\
     \"completion_tokens\":4}}}}\n\ndata: [DONE]\n\n"
  );
}

fn call(name: &str, args: Value) -> Value {
  json!({"tool_calls": [{"index": 0, "id": "c1", "type": "function",
    "function": {"name": name, "arguments": args.to_string()}}]})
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

  fn keys(&self, keys: &[&str]) {
    let mut args = vec!["send-keys", "-t", "chat"];
    args.extend_from_slice(keys);
    self.run(&args);
  }

  /// Types `text` literally.
  fn type_text(&self, text: &str) {
    self.run(&["send-keys", "-t", "chat", "-l", text]);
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

fn scratch(name: &str) -> PathBuf {
  let dir = std::env::temp_dir()
    .join(format!("chook-tui-steer-{name}-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(dir.join("project")).unwrap();
  std::fs::write(dir.join("project").join("a.txt"), "alpha\n").unwrap();
  std::fs::write(dir.join("config.toml"), "fun = false\n").unwrap();
  dir
}

/// Starts chook in a tmux window of 100 by 40.
fn start(name: &str, home: &Path, url: &str, mode: &str) -> Tmux {
  let tmux = Tmux {
    socket: format!("chook-steer-{name}-{}", std::process::id()),
  };
  let mut args: Vec<String> = [
    "new-session",
    "-d",
    "-s",
    "chat",
    "-x",
    "100",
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
  // The inline layout (the full screen hosts this same box).
  for a in ["--url", url, "-m", "m", "--mode", mode, "--inline"] {
    args.push(a.to_string());
  }
  let refs: Vec<&str> = args.iter().map(String::as_str).collect();
  tmux.run(&refs);
  tmux.wait("the input box", |s| {
    s.iter().any(|l| l.contains("Ask anything"))
  });
  tmux
}

/// The row of the input box with the text, if any.
fn box_row(screen: &[String]) -> Option<&str> {
  screen
    .iter()
    .rev()
    .find(|l| l.trim_start().starts_with("│ >"))
    .map(String::as_str)
}

fn in_box(screen: &[String], text: &str) -> bool {
  box_row(screen).is_some_and(|r| r.contains(text))
}

const QUEUED: &str = "queued · will be sent after the current step";

#[test]
fn typing_during_a_turn_queues_the_message_for_the_next_step() {
  if !tmux_available() {
    eprintln!("tmux is not installed; the terminal test is skipped");
    return;
  }
  let home = scratch("queue");
  let script = Script::new(call("read_file", json!({"path": "a.txt"})));
  let url = provider(Arc::clone(&script));
  let tmux = start("queue", &home, &url, "auto-edit");
  tmux.type_text("look at a");
  tmux.keys(&["Enter"]);
  let deadline = Instant::now() + LIMIT;
  while script.asked() < 1 {
    assert!(Instant::now() < deadline, "the model was never asked");
    thread::sleep(Duration::from_millis(20));
  }

  // The model works; the box takes what is typed.
  tmux.type_text("also check the size");
  let screen = tmux.wait("the text typed during the turn in the box", |s| {
    in_box(s, "also check the size")
  });
  assert!(!screen.iter().any(|l| l.contains(QUEUED)), "{screen:#?}");
  tmux.keys(&["Enter"]);
  let screen = tmux.wait("the queued message above the box", |s| {
    s.iter().any(|l| l.contains(QUEUED))
      && s.iter().any(|l| l.trim() == "› also check the size")
      && in_box(s, "Type ahead")
  });
  // Listed right above the box, the note under it.
  let top = screen
    .iter()
    .rposition(|l| l.trim_start().starts_with('╭'))
    .expect("the box");
  assert!(screen[top - 1].contains(QUEUED), "{screen:#?}");
  assert_eq!(
    screen[top - 2].trim(),
    "› also check the size",
    "{screen:#?}"
  );

  // A second one, taken back with Up and deleted.
  tmux.type_text("oops, ignore");
  tmux.keys(&["Enter"]);
  tmux.wait("two queued messages", |s| {
    s.iter().any(|l| l.trim() == "› oops, ignore")
  });
  tmux.keys(&["Up"]);
  let screen = tmux.wait("the last one back in the box", |s| {
    in_box(s, "oops, ignore") && !s.iter().any(|l| l.trim() == "› oops, ignore")
  });
  assert!(
    screen.iter().any(|l| l.trim() == "› also check the size"),
    "the first stays queued: {screen:#?}"
  );
  tmux.keys(&["C-u"]);
  tmux.wait("the empty box", |s| in_box(s, "Type ahead"));

  // The tool round ends: the message goes in before the next request.
  script.release(0);
  let deadline = Instant::now() + LIMIT;
  while script.asked() < 2 {
    assert!(Instant::now() < deadline, "no request after the tool");
    thread::sleep(Duration::from_millis(20));
  }
  let second = script.bodies.lock().unwrap()[1].clone();
  let msgs = second["messages"].as_array().unwrap().clone();
  let last = msgs.last().unwrap();
  assert_eq!(last["role"], "user", "{msgs:#?}");
  let text = last["content"].as_str().unwrap_or_default();
  assert!(text.starts_with(MARK), "{text}");
  assert!(text.ends_with("also check the size"), "{text}");
  assert!(!text.contains("oops"), "taken back: {text}");
  // In the conversation now, no longer queued.
  let screen = tmux.wait("the message in the conversation", |s| {
    !s.iter().any(|l| l.contains(QUEUED))
  });
  let echoed = screen
    .iter()
    .position(|l| l.trim() == "› also check the size")
    .expect("the message in the conversation");
  let read = screen
    .iter()
    .position(|l| l.contains("read a.txt") || l.contains("read_file"))
    .expect("the tool's line");
  assert!(read < echoed, "after the tool's line: {screen:#?}");

  script.release(1);
  tmux.wait("the answer and the idle box", |s| {
    s.iter().any(|l| l.contains("All done."))
      && s.iter().any(|l| l.contains("Ask anything"))
  });
  assert_eq!(script.asked(), 2, "one turn: the message went into it");
  tmux.keys(&["C-d"]);
  drop(tmux);
  let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn a_question_for_a_change_never_takes_typed_text_as_its_answer() {
  if !tmux_available() {
    eprintln!("tmux is not installed; the terminal test is skipped");
    return;
  }
  let home = scratch("approve");
  let script = Script::new(call(
    "write_file",
    json!({"path": "b.txt", "content": "beta\n"}),
  ));
  script.release(1);
  let url = provider(Arc::clone(&script));
  let tmux = start("approve", &home, &url, "ask");
  tmux.type_text("write b");
  tmux.keys(&["Enter"]);
  let deadline = Instant::now() + LIMIT;
  while script.asked() < 1 {
    assert!(Instant::now() < deadline, "the model was never asked");
    thread::sleep(Duration::from_millis(20));
  }
  // Typing goes on while the question comes: key by key, with Enter-free
  // words that would answer it ("y", "yes").
  let typed = "y yes yes and also the docs";
  let mut released = false;
  for (i, c) in typed.chars().enumerate() {
    if i == 4 && !released {
      script.release(0);
      released = true;
    }
    tmux.type_text(&c.to_string());
    thread::sleep(Duration::from_millis(60));
  }
  let screen = tmux.wait("the question, once the typing paused", |s| {
    s.iter().any(|l| l.contains("[y/s/p/n/d/q]"))
  });
  let prompt = screen
    .iter()
    .rev()
    .find(|l| l.contains("[y/s/p/n/d/q]"))
    .unwrap();
  assert!(
    prompt.trim_end().ends_with("[y/s/p/n/d/q]"),
    "nothing typed went into the question: {screen:#?}"
  );
  assert!(in_box(&screen, typed), "the box has it all: {screen:#?}");
  assert!(
    !home.join("project/b.txt").exists(),
    "not answered by the typing"
  );
  // The question has the keys now.
  tmux.keys(&["y", "Enter"]);
  let deadline = Instant::now() + LIMIT;
  while !home.join("project/b.txt").exists() {
    assert!(Instant::now() < deadline, "the change was never applied");
    thread::sleep(Duration::from_millis(50));
  }
  let screen = tmux.wait("the answer with the text still in the box", |s| {
    s.iter().any(|l| l.contains("All done.")) && in_box(s, typed)
  });
  assert!(
    !screen.iter().any(|l| l.contains(QUEUED)),
    "nothing was queued: {screen:#?}"
  );
  tmux.keys(&["C-u"]);
  tmux.keys(&["C-d"]);
  drop(tmux);
  let _ = std::fs::remove_dir_all(&home);
}
