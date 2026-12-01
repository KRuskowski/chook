//! Viewing during a turn through `chook serve --stdio` (docs/protocol.md,
//! "During a turn"): what a client opens to look at answers at once
//! while the turn runs, also a project file for the editor
//! (`files/read`), with the same checks as out of a turn (the user's
//! deny rules, files that look like secrets, paths outside the project,
//! rules that keep a file from being changed). It sees what the turn
//! wrote so far. A save (`files/write`) still waits for the turn and says
//! so with `request_waiting`.
//!
//! The scripted provider changes a file in the turn's first round and
//! holds the answer after it until the test lets it go, so the requests
//! are sure to arrive during the turn.

mod common;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use common::{LIMIT, Server, fits, of, provider, text, tool_call};
use serde_json::{Value, json};

/// How long a request during a turn may take. The turn itself waits
/// until the test opens the gate, so anything that waits for it fails;
/// the margin is for a busy machine.
const QUICK: Duration = Duration::from_secs(2);

/// A throw-away home with a project: a source file, a folder the rules
/// keep closed, one they keep from being changed, and a file of secrets.
fn world() -> (tempfile::TempDir, std::path::PathBuf) {
  let home = tempfile::tempdir().unwrap();
  let project = home.path().join("app");
  for dir in ["src", "private", "locked"] {
    std::fs::create_dir_all(project.join(dir)).unwrap();
  }
  std::fs::write(project.join("a.txt"), "alpha\n").unwrap();
  std::fs::write(project.join("src/lib.rs"), "fn a() {}\n").unwrap();
  std::fs::write(project.join("private/notes.md"), "mine\n").unwrap();
  std::fs::write(project.join("locked/api.md"), "# API\n").unwrap();
  std::fs::write(project.join(".env"), "TOKEN=x\n").unwrap();
  std::fs::write(
    home.path().join("config.toml"),
    "[permissions]\ndeny = [\"read:private/**\", \"edit:locked/**\"]\n",
  )
  .unwrap();
  (home, project)
}

/// The gate the held answer waits at.
#[derive(Clone, Default)]
struct Gate(Arc<AtomicBool>);

impl Gate {
  fn open(&self) {
    self.0.store(true, Ordering::SeqCst);
  }

  fn wait(&self) {
    let deadline = Instant::now() + LIMIT;
    while !self.0.load(Ordering::SeqCst) && Instant::now() < deadline {
      thread::sleep(Duration::from_millis(10));
    }
  }
}

/// The first question changes `a.txt`; the second changes `src/lib.rs`
/// and its answer after that waits at the gate.
fn gated(gate: &Gate) -> (String, Arc<Mutex<Vec<Value>>>) {
  let gate = gate.clone();
  let n = Arc::new(AtomicUsize::new(0));
  provider(move |_| match n.fetch_add(1, Ordering::SeqCst) {
    0 => tool_call(
      "c1",
      "write_file",
      json!({"path": "a.txt", "content": "beta\n"}),
    ),
    1 => text("changed a"),
    2 => tool_call(
      "c2",
      "write_file",
      json!({"path": "src/lib.rs", "content": "fn model() {}\n"}),
    ),
    3 => {
      gate.wait();
      text("done")
    }
    _ => text("again"),
  })
}

/// Waits until the provider got `n` requests.
fn requests(seen: &Mutex<Vec<Value>>, n: usize) {
  let deadline = Instant::now() + LIMIT;
  while seen.lock().unwrap().len() < n {
    assert!(Instant::now() < deadline, "the provider never got {n}");
    thread::sleep(Duration::from_millis(10));
  }
}

/// The requests that waited for the turn, and how long each took.
#[derive(Default)]
struct Timings {
  slow: Vec<String>,
  took: Vec<(String, Duration)>,
}

/// Sends a request that must be answered within [`QUICK`]; events on the
/// way go to `events`. The whole response, or Null when it did not come
/// in time (the test fails later, naming every request that waited).
fn quick(
  server: &mut Server,
  t: &mut Timings,
  method: &str,
  params: Value,
  events: &mut Vec<Value>,
) -> Value {
  let label = format!("{method} {params}");
  let start = Instant::now();
  let id = server.send(method, params);
  let deadline = start + QUICK;
  loop {
    let left = deadline.saturating_duration_since(Instant::now());
    let Some(msg) = server.next_within(left) else {
      t.slow.push(label);
      return Value::Null;
    };
    if msg["id"] == id {
      t.took.push((label, start.elapsed()));
      return msg;
    }
    if msg["method"] == "event" {
      events.push(msg["params"].clone());
    }
  }
}

/// The error message of a response, failing on a result.
fn refused(reply: &Value) -> String {
  if reply.is_null() {
    return String::new();
  }
  assert!(reply["result"].is_null(), "not refused: {reply}");
  reply["error"]["message"].as_str().unwrap_or("").to_string()
}

#[test]
fn views_answer_during_a_turn_and_saves_wait_for_it() {
  let (home, project) = world();
  let gate = Gate::default();
  let (url, seen) = gated(&gate);
  let flags = ["--mode", "auto-edit"];
  let mut server = Server::start(home.path(), &project, &url, &flags);
  let mut events = Vec::new();
  let mut t = Timings::default();

  // A finished question that changed a file, then one held mid-turn
  // after it changed another.
  let first = server.turn(json!({"text": "change a"}));
  assert!(!of(&first, "turn_finished").is_empty());
  server.call("turn/send", json!({"text": "change lib"}), &mut events);
  requests(&seen, 4);
  let status = quick(&mut server, &mut t, "status", json!({}), &mut events);
  assert_eq!(status["result"]["busy"], true, "{status}");

  // The editor opens a file at once, as the turn left it so far.
  let read = quick(
    &mut server,
    &mut t,
    "files/read",
    json!({"path": "src/lib.rs"}),
    &mut events,
  );
  // The same checks as out of a turn.
  let secret = quick(
    &mut server,
    &mut t,
    "files/read",
    json!({"path": ".env"}),
    &mut events,
  );
  let private = quick(
    &mut server,
    &mut t,
    "files/read",
    json!({"path": "private/notes.md"}),
    &mut events,
  );
  let outside = quick(
    &mut server,
    &mut t,
    "files/read",
    json!({"path": "../config.toml"}),
    &mut events,
  );
  let locked = quick(
    &mut server,
    &mut t,
    "files/read",
    json!({"path": "locked/api.md"}),
    &mut events,
  );
  // What else a client opens to look at.
  let checkpoints = quick(
    &mut server,
    &mut t,
    "session/checkpoints",
    json!({}),
    &mut events,
  );
  let preview = quick(
    &mut server,
    &mut t,
    "session/rewind",
    json!({"turn": 0, "dry_run": true}),
    &mut events,
  );
  for (method, params) in [
    ("session/history", json!({})),
    ("instructions/list", json!({})),
    ("documents/list", json!({})),
    ("workspaces/list", json!({})),
    ("helpers/list", json!({})),
    ("commands/list", json!({})),
  ] {
    quick(&mut server, &mut t, method, params, &mut events);
  }
  for (label, took) in &t.took {
    eprintln!("during the turn: {label} took {took:?}");
  }
  assert!(t.slow.is_empty(), "these waited for the turn: {:?}", t.slow);

  let read = read["result"].clone();
  fits("file-text.json", &read);
  assert_eq!(read["text"], "fn model() {}\n", "{read}");
  assert_eq!(read["editable"], true, "{read}");
  let why = refused(&secret);
  assert!(why.contains("secrets"), "{why}");
  let why = refused(&private);
  assert!(why.contains("read:private/**"), "{why}");
  let why = refused(&outside);
  assert!(why.contains("outside") || why.contains("denied"), "{why}");
  let locked = locked["result"].clone();
  fits("file-text.json", &locked);
  assert_eq!(locked["editable"], false, "{locked}");
  let not = locked["not_editable"].as_str().unwrap_or("");
  assert!(not.contains("edit:locked/**"), "{not}");
  let checkpoints = checkpoints["result"].clone();
  fits("checkpoint-list.json", &checkpoints);
  assert_eq!(checkpoints["turns"][0]["files"][0]["path"], "a.txt");
  let preview = preview["result"].clone();
  fits("rewound.json", &preview);
  assert_eq!(preview["applied"], false, "{preview}");
  assert_eq!(preview["files"][0]["path"], "a.txt", "{preview}");

  // A save waits for the turn and says so.
  let id = server.send(
    "files/write",
    json!({"path": "src/lib.rs", "text": "fn mine() {}\n",
           "revision": read["revision"]}),
  );
  let deadline = Instant::now() + QUICK;
  let mut waiting = None;
  while waiting.is_none() {
    let left = deadline.saturating_duration_since(Instant::now());
    let Some(msg) = server.next_within(left) else {
      panic!("no request_waiting for files/write: {events:#?}");
    };
    assert_ne!(msg["id"], id, "files/write did not wait: {msg}");
    if msg["params"]["type"] == "request_waiting" {
      waiting = Some(msg["params"].clone());
    }
  }
  let waiting = waiting.unwrap();
  assert_eq!(waiting["id"], id, "{waiting}");
  assert_eq!(waiting["method"], "files/write", "{waiting}");
  assert_eq!(
    of(&events, "request_waiting").len(),
    0,
    "only the save waits: {events:#?}"
  );
  thread::sleep(Duration::from_millis(300));
  while let Some(msg) = server.next_within(Duration::from_millis(10)) {
    assert_ne!(msg["id"], id, "files/write did not wait: {msg}");
  }
  let on_disk = std::fs::read_to_string(project.join("src/lib.rs")).unwrap();
  assert_eq!(on_disk, "fn model() {}\n", "not saved during the turn");

  gate.open();
  let deadline = Instant::now() + LIMIT;
  let mut finished_first = false;
  let saved = loop {
    assert!(Instant::now() < deadline, "no answer to files/write");
    let msg = server.next();
    if msg["id"] == id {
      break msg;
    }
    if msg["params"]["type"] == "turn_finished" {
      finished_first = true;
    }
  };
  assert!(finished_first, "files/write answered before the turn ended");
  let saved = saved["result"].clone();
  fits("file-written.json", &saved);
  assert_eq!(saved["saved"], true, "{saved}");
  let on_disk = std::fs::read_to_string(project.join("src/lib.rs")).unwrap();
  assert_eq!(on_disk, "fn mine() {}\n");

  // Out of a turn a read sees the save sent before it.
  let read = server.ok("files/read", json!({"path": "src/lib.rs"}));
  assert_eq!(read["text"], "fn mine() {}\n", "{read}");
}
