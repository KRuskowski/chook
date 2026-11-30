//! Requests during a turn through `chook serve --stdio` (docs/protocol.md,
//! "During a turn"): reads answer at once while the turn waits for the
//! model (the saved conversations, the history, the context report, the
//! checkpoints, the memory, the workspaces, the models, the documents),
//! from the conversation as of the turn's last step; a rename and the
//! deletion of another conversation apply at once; a command that has to
//! wait for the turn says so with `request_waiting` and answers after it.
//! Reads that race the end of turns never hang.
//!
//! The scripted provider holds the first answer of the second turn until
//! the test lets it go, so the requests are sure to arrive during it.

mod common;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use common::{LIMIT, Server, answered, fits, of, provider, text, tool_call};
use serde_json::{Value, json};

/// How long a request during a turn may take. The turn itself waits
/// until the test opens the gate, so anything that waits for it fails;
/// the margin is for a busy machine.
const QUICK: Duration = Duration::from_secs(2);

/// A throw-away home with a project folder holding `a.txt`.
fn world() -> (tempfile::TempDir, std::path::PathBuf) {
  let home = tempfile::tempdir().unwrap();
  let project = home.path().join("app");
  std::fs::create_dir_all(&project).unwrap();
  std::fs::write(project.join("a.txt"), "alpha\n").unwrap();
  std::fs::write(home.path().join("config.toml"), "").unwrap();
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

/// A provider that answers the first question with text and holds the
/// second one's first answer (a call of `read_file`) at the gate; the
/// answer after the call's result is "done".
fn gated(gate: &Gate) -> (String, Arc<Mutex<Vec<Value>>>) {
  let gate = gate.clone();
  let n = Arc::new(AtomicUsize::new(0));
  provider(move |req| match n.fetch_add(1, Ordering::SeqCst) {
    0 => text("first answer"),
    1 => {
      gate.wait();
      tool_call("c1", "read_file", json!({"path": "a.txt"}))
    }
    _ if answered(req) => text("done"),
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

/// Sends a request that must be answered within [`QUICK`]; events on the
/// way go to `events`. The whole response; one that does not come in
/// time fails the test, after the other requests had their chance (so a
/// failure names all the requests that waited for the turn).
fn quick(
  server: &mut Server,
  method: &str,
  params: Value,
  events: &mut Vec<Value>,
) -> Value {
  let id = server.send(method, params);
  let deadline = Instant::now() + QUICK;
  loop {
    let left = deadline.saturating_duration_since(Instant::now());
    let Some(msg) = server.next_within(left) else {
      SLOW.lock().unwrap().push(method.to_string());
      return json!({"error": "waited for the turn"});
    };
    if msg["id"] == id {
      return msg;
    }
    if msg["method"] == "event" {
      events.push(msg["params"].clone());
    }
  }
}

/// The requests that waited for the turn.
static SLOW: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// Fails the test when requests waited for the turn.
fn none_waited() {
  let slow = SLOW.lock().unwrap().clone();
  assert!(slow.is_empty(), "these waited for the turn: {slow:?}");
}

/// [`quick`], expecting a result (Null when it did not come in time).
fn quick_ok(
  server: &mut Server,
  method: &str,
  params: Value,
  events: &mut Vec<Value>,
) -> Value {
  let reply = quick(server, method, params, events);
  if reply["error"] == "waited for the turn" {
    return Value::Null;
  }
  assert!(reply["error"].is_null(), "{method}: {reply}");
  reply["result"].clone()
}

/// The text of the last user message of a history.
fn last_question(history: &Value) -> String {
  history["messages"]
    .as_array()
    .unwrap()
    .iter()
    .rev()
    .find(|m| m["role"] == "user")
    .map(|m| m["text"].as_str().unwrap_or("").to_string())
    .unwrap_or_default()
}

#[test]
fn reads_answer_during_a_turn_and_waiting_commands_say_so() {
  let (home, project) = world();
  let gate = Gate::default();
  let (url, seen) = gated(&gate);
  let mut server = Server::start(home.path(), &project, &url, &[]);
  let mut events = Vec::new();

  // A finished conversation, then a new one whose turn is held.
  let first = server.turn(json!({"text": "hello there"}));
  assert!(!of(&first, "turn_finished").is_empty());
  let old = server.ok("status", json!({}))["conversation"]
    .as_str()
    .expect("the first conversation is saved")
    .to_string();
  server.ok("session/new", json!({}));
  server.call("turn/send", json!({"text": "look at a"}), &mut events);
  requests(&seen, 2);
  let status = quick_ok(&mut server, "status", json!({}), &mut events);
  assert_eq!(status["busy"], true, "{status}");

  // Reads, each at once.
  let list = quick_ok(&mut server, "session/list", json!({}), &mut events);
  let history =
    quick_ok(&mut server, "session/history", json!({}), &mut events);
  let context =
    quick_ok(&mut server, "session/context", json!({}), &mut events);
  let checkpoints =
    quick_ok(&mut server, "session/checkpoints", json!({}), &mut events);
  let dry = quick_ok(
    &mut server,
    "session/rewind",
    json!({"turn": 0, "dry_run": true}),
    &mut events,
  );
  for (method, params) in [
    ("memory/list", json!({})),
    ("memory/recall", json!({"query": "alpha"})),
    ("memory/layers", json!({})),
    ("workspaces/list", json!({})),
    ("helpers/list", json!({})),
    ("model/list", json!({})),
    ("documents/list", json!({})),
    ("history/search", json!({"query": "hello"})),
    ("commands/list", json!({})),
    ("custom_commands/list", json!({})),
  ] {
    let reply = quick(&mut server, method, params, &mut events);
    assert!(reply.get("result").is_some() || reply.get("error").is_some());
  }
  // A rename applies at once; so does deleting another conversation.
  let renamed = quick_ok(
    &mut server,
    "session/rename",
    json!({"name": "busy  one"}),
    &mut events,
  );
  let title = quick_ok(&mut server, "status", json!({}), &mut events);
  let deleted = quick_ok(
    &mut server,
    "session/delete",
    json!({"id": old}),
    &mut events,
  );
  none_waited();

  fits("session-list.json", &list);
  let ids: Vec<&str> = list["sessions"]
    .as_array()
    .unwrap()
    .iter()
    .filter_map(|s| s["id"].as_str())
    .collect();
  assert!(ids.contains(&old.as_str()), "{list}");
  fits("history.json", &history);
  assert_eq!(last_question(&history), "look at a", "{history}");
  fits("context-report.json", &context);
  assert_eq!(context["during_turn"], true, "{context}");
  assert!(context["used"].as_u64().unwrap() > 0, "{context}");
  fits("checkpoint-list.json", &checkpoints);
  assert_eq!(checkpoints["turns"].as_array().unwrap().len(), 1);
  fits("rewound.json", &dry);
  assert_eq!(dry["applied"], false, "{dry}");
  assert_eq!(renamed["title"], "busy one", "{renamed}");
  assert_eq!(title["title"], "busy one", "{title}");
  assert_eq!(deleted["id"], old.as_str(), "{deleted}");

  // A command that waits for the turn says so, and answers after it.
  let id = server.send("effort/set", json!({"effort": "low"}));
  let deadline = Instant::now() + QUICK;
  let mut waiting = None;
  while waiting.is_none() {
    let left = deadline.saturating_duration_since(Instant::now());
    let Some(msg) = server.next_within(left) else {
      panic!("no request_waiting for effort/set: {events:#?}");
    };
    assert_ne!(msg["id"], id, "effort/set did not wait: {msg}");
    if msg["method"] == "event" {
      if msg["params"]["type"] == "request_waiting" {
        waiting = Some(msg["params"].clone());
      }
      events.push(msg["params"].clone());
    }
  }
  let waiting = waiting.unwrap();
  fits("event.json", &waiting);
  assert_eq!(waiting["id"], id, "{waiting}");
  assert_eq!(waiting["method"], "effort/set", "{waiting}");
  assert!(
    of(&events, "request_waiting").len() == 1,
    "only effort/set waits: {events:#?}"
  );
  thread::sleep(Duration::from_millis(300));
  // Still no answer: it waits for the turn.
  while let Some(msg) = server.next_within(Duration::from_millis(10)) {
    assert_ne!(msg["id"], id, "effort/set did not wait: {msg}");
    events.push(msg["params"].clone());
  }

  gate.open();
  let deadline = Instant::now() + LIMIT;
  let mut finished_first = false;
  loop {
    assert!(Instant::now() < deadline, "no answer to effort/set");
    let msg = server.next();
    if msg["id"] == id {
      assert!(msg["error"].is_null(), "{msg}");
      break;
    }
    if msg["params"]["type"] == "turn_finished" {
      finished_first = true;
    }
  }
  assert!(finished_first, "effort/set answered before the turn ended");

  // The name is in the saved conversation; the old one is gone.
  let list = server.ok("session/list", json!({}));
  let sessions = list["sessions"].as_array().unwrap();
  assert_eq!(sessions.len(), 1, "{list}");
  assert_eq!(sessions[0]["title"], "busy one", "{list}");
  let id = sessions[0]["id"].as_str().unwrap();
  let file = home
    .path()
    .join("data")
    .join("conversations")
    .join(format!("{id}.json"));
  // The list does not wait for the disk; the file follows.
  let deadline = Instant::now() + LIMIT;
  loop {
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    let saved: Value = serde_json::from_str(&text).unwrap_or_default();
    if saved["title"] == "busy one" {
      break;
    }
    assert!(Instant::now() < deadline, "saved without the name: {text}");
    thread::sleep(Duration::from_millis(20));
  }
  let context = server.ok("session/context", json!({}));
  assert!(context.get("during_turn").is_none(), "{context}");
}

#[test]
fn reads_racing_the_end_of_turns_never_hang() {
  let (home, project) = world();
  // Every question: one round of tool calls, then the answer.
  let (url, _seen) = provider(|req| {
    if answered(req) {
      text("done")
    } else {
      tool_call("c1", "read_file", json!({"path": "a.txt"}))
    }
  });
  let mut server = Server::start(home.path(), &project, &url, &[]);
  let reads = [
    "session/list",
    "session/history",
    "session/context",
    "session/checkpoints",
    "memory/list",
    "status",
  ];
  for round in 0..50 {
    let mut ids = vec![server.send("turn/send", json!({"text": "again"}))];
    for method in reads {
      ids.push(server.send(method, json!({})));
    }
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut finished = false;
    while !ids.is_empty() || !finished {
      let left = deadline.saturating_duration_since(Instant::now());
      let Some(msg) = server.next_within(left) else {
        panic!("round {round}: no answer to {ids:?} (turn over: {finished})");
      };
      if let Some(id) = msg["id"].as_i64() {
        assert!(msg["error"].is_null(), "round {round}: {msg}");
        ids.retain(|&i| i != id);
      }
      if msg["params"]["type"] == "turn_finished" {
        finished = true;
      }
    }
  }
  let list = server.ok("session/list", json!({}));
  assert_eq!(list["sessions"].as_array().unwrap().len(), 1, "{list}");
  let history = server.ok("session/history", json!({}));
  let questions = history["messages"]
    .as_array()
    .unwrap()
    .iter()
    .filter(|m| m["role"] == "user")
    .count();
  assert_eq!(questions, 50);
}
