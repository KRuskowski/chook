//! Steering a running turn through `chook serve --stdio` (docs/agent.md,
//! "Adding to a running turn"): a message sent while a turn runs waits in
//! the queue (`{queued, id, position}`, `message_queued`), goes into that
//! turn between a round's tool results and the next request (the request
//! carries it, marked), or starts the next turn when the turn ends first;
//! several go in together and in order, `turn/withdraw` takes one back,
//! a cancel takes them all back, and `mode/set` answers at once during a
//! turn. Events and results are checked against their JSON Schemas.
//!
//! The scripted provider holds its first answer until the test lets it
//! go, so the messages are sure to arrive while the turn runs.

mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use common::{
  LIMIT, Server, answered, content_text, fits, of, provider, text, tool_call,
};
use serde_json::{Value, json};

/// The marker the model gets in front of a message added during a turn.
const MARK: &str = "[The user added this while you were working";

/// A throw-away home with a project folder holding `a.txt`.
fn world() -> (tempfile::TempDir, std::path::PathBuf) {
  let home = tempfile::tempdir().unwrap();
  let project = home.path().join("app");
  std::fs::create_dir_all(&project).unwrap();
  std::fs::write(project.join("a.txt"), "alpha\n").unwrap();
  std::fs::write(home.path().join("config.toml"), "").unwrap();
  (home, project)
}

/// The gate the first answer waits at.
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

/// A provider whose first answer waits at the gate. With `tools`, that
/// answer reads `a.txt` and the next one says "done"; without, the first
/// answer is text and so is every later one.
fn gated(gate: &Gate, tools: bool) -> (String, Arc<Mutex<Vec<Value>>>) {
  let gate = gate.clone();
  let first = Arc::new(AtomicBool::new(true));
  provider(move |req| {
    if first.swap(false, Ordering::SeqCst) {
      gate.wait();
      if tools {
        return tool_call("c1", "read_file", json!({"path": "a.txt"}));
      }
      return text("first answer");
    }
    if answered(req) {
      text("done")
    } else {
      text("second answer")
    }
  })
}

/// Waits until the provider got `n` requests.
fn requests(seen: &Mutex<Vec<Value>>, n: usize) -> Vec<Value> {
  let deadline = Instant::now() + LIMIT;
  loop {
    let now = seen.lock().unwrap().clone();
    if now.len() >= n {
      return now;
    }
    assert!(Instant::now() < deadline, "the provider never got {n}");
    thread::sleep(Duration::from_millis(10));
  }
}

/// Sends `text` while the turn runs; the result says it waits.
fn queue(server: &mut Server, text: &str, events: &mut Vec<Value>) -> Value {
  let reply = server.call("turn/send", json!({"text": text}), events);
  assert!(reply["error"].is_null(), "{reply}");
  let result = reply["result"].clone();
  fits("accepted.json", &result);
  assert_eq!(result["queued"], true, "{result}");
  result
}

/// The messages of a request: role and text.
fn messages(req: &Value) -> Vec<(String, String)> {
  req["messages"]
    .as_array()
    .into_iter()
    .flatten()
    .map(|m| {
      (
        m["role"].as_str().unwrap_or("").to_string(),
        content_text(m),
      )
    })
    .collect()
}

/// Reads events until `n` turns finished (`events` came already).
fn turns(server: &mut Server, mut events: Vec<Value>, n: usize) -> Vec<Value> {
  let deadline = Instant::now() + LIMIT;
  while of(&events, "turn_finished").len() < n {
    assert!(Instant::now() < deadline, "only {events:#?}");
    let msg = server.next();
    if msg["method"] == "event" {
      events.push(msg["params"].clone());
    }
  }
  events
}

/// The engine is idle; the provider got exactly `n` requests.
fn settled(server: &mut Server, seen: &Mutex<Vec<Value>>, n: usize) {
  let status = server.ok("status", json!({}));
  assert_eq!(status["busy"], false, "{status}");
  // A turn that would still start has had time to ask by now.
  thread::sleep(Duration::from_millis(300));
  assert_eq!(seen.lock().unwrap().len(), n, "no further request");
}

#[test]
fn a_message_sent_during_tool_calls_goes_in_before_the_next_request() {
  let (home, project) = world();
  let gate = Gate::default();
  let (url, seen) = gated(&gate, true);
  let mut server = Server::start(home.path(), &project, &url, &[]);
  let mut events = Vec::new();
  let reply =
    server.call("turn/send", json!({"text": "look at a"}), &mut events);
  assert_eq!(reply["result"]["queued"], false, "{reply}");
  requests(&seen, 1);

  let accepted = queue(&mut server, "also check the size", &mut events);
  assert_eq!(accepted["id"], 1);
  assert_eq!(accepted["position"], 0);
  gate.open();
  let events = turns(&mut server, events, 1);

  let queued = of(&events, "message_queued");
  assert_eq!(queued.len(), 1, "{events:#?}");
  assert_eq!(queued[0]["id"], 1);
  assert_eq!(queued[0]["position"], 0);
  assert_eq!(queued[0]["text"], "also check the size");
  let injected = of(&events, "message_injected");
  assert_eq!(injected.len(), 1, "{events:#?}");
  assert_eq!(injected[0]["ids"], json!([1]));
  assert_eq!(injected[0]["step"], 1, "after the first round of tools");
  assert_eq!(injected[0]["new_turn"], false);
  for e in queued.iter().chain(&injected) {
    fits("event.json", e);
  }
  // In order: queued, then the read, then in, then the next request.
  let at = |kind: &str| events.iter().position(|e| e["type"] == kind);
  assert!(at("message_queued") < at("tool_finished"), "{events:#?}");
  assert!(at("tool_finished") < at("message_injected"), "{events:#?}");
  let users: Vec<&Value> = of(&events, "user_message");
  assert_eq!(users.len(), 2, "the question and the added message");
  assert_eq!(users[1]["text"], "also check the size");

  // The second request: the tool's result, then the added message,
  // marked as news for the task at hand.
  let reqs = requests(&seen, 2);
  let msgs = messages(&reqs[1]);
  let n = msgs.len();
  assert_eq!(msgs[n - 2].0, "tool", "{msgs:#?}");
  assert!(msgs[n - 2].1.contains("alpha"), "{msgs:#?}");
  assert_eq!(msgs[n - 1].0, "user", "{msgs:#?}");
  assert!(msgs[n - 1].1.starts_with(MARK), "{msgs:#?}");
  assert!(msgs[n - 1].1.ends_with("also check the size"), "{msgs:#?}");
  // One turn only: the message went into it.
  assert_eq!(of(&events, "turn_finished").len(), 1);
  settled(&mut server, &seen, 2);
}

#[test]
fn a_message_queued_when_the_turn_ends_starts_the_next_turn() {
  let (home, project) = world();
  let gate = Gate::default();
  let (url, seen) = gated(&gate, false);
  let mut server = Server::start(home.path(), &project, &url, &[]);
  let mut events = Vec::new();
  server.call("turn/send", json!({"text": "hello"}), &mut events);
  requests(&seen, 1);
  queue(&mut server, "and now this", &mut events);
  gate.open();
  let events = turns(&mut server, events, 2);

  let injected = of(&events, "message_injected");
  assert_eq!(injected.len(), 1, "{events:#?}");
  fits("event.json", injected[0]);
  assert_eq!(injected[0]["new_turn"], true);
  assert_eq!(injected[0]["step"], 0);
  assert_eq!(injected[0]["ids"], json!([1]));
  let at = |kind: &str| events.iter().position(|e| e["type"] == kind);
  assert!(at("turn_finished") < at("message_injected"), "{events:#?}");
  let reqs = requests(&seen, 2);
  // A question of its own: no marker.
  let msgs = messages(&reqs[1]);
  let last = msgs.last().unwrap();
  assert_eq!(last, &("user".to_string(), "and now this".to_string()));
  assert!(
    msgs
      .iter()
      .any(|(r, t)| r == "assistant" && t == "first answer"),
    "{msgs:#?}"
  );
  settled(&mut server, &seen, 2);
}

#[test]
fn several_messages_go_in_together_in_order_and_one_can_be_taken_back() {
  let (home, project) = world();
  let gate = Gate::default();
  let (url, seen) = gated(&gate, true);
  let mut server = Server::start(home.path(), &project, &url, &[]);
  let mut events = Vec::new();
  server.call("turn/send", json!({"text": "look at a"}), &mut events);
  requests(&seen, 1);
  for (i, t) in ["one", "two", "three", "four"].iter().enumerate() {
    let a = queue(&mut server, t, &mut events);
    assert_eq!(a["id"], i as u64 + 1);
    assert_eq!(a["position"], i as u64);
  }
  // "two" by its id, then the last one ("four") without.
  let back = server.call("turn/withdraw", json!({"id": 2}), &mut events);
  let back = back["result"].clone();
  fits("withdrawn.json", &back);
  assert_eq!(back, json!({"withdrawn": true, "id": 2, "text": "two"}));
  let back = server.call("turn/withdraw", json!({}), &mut events);
  assert_eq!(
    back["result"],
    json!({"withdrawn": true, "id": 4, "text": "four"})
  );
  let gone = server.call("turn/withdraw", json!({"id": 2}), &mut events);
  assert_eq!(gone["result"], json!({"withdrawn": false}));
  gate.open();
  let events = turns(&mut server, events, 1);

  let withdrawn = of(&events, "queued_message_withdrawn");
  assert_eq!(withdrawn.len(), 2, "{events:#?}");
  for w in &withdrawn {
    fits("event.json", w);
    assert!(w.get("reason").is_none(), "taken back by the client: {w}");
  }
  assert_eq!(withdrawn[0]["text"], "two");
  assert_eq!(withdrawn[1]["text"], "four");
  let injected = of(&events, "message_injected");
  assert_eq!(injected.len(), 1, "{events:#?}");
  assert_eq!(injected[0]["ids"], json!([1, 3]));
  assert_eq!(injected[0]["text"], "one\n\nthree");
  let reqs = requests(&seen, 2);
  let msgs = messages(&reqs[1]);
  let added: Vec<&(String, String)> =
    msgs.iter().filter(|(_, t)| t.starts_with(MARK)).collect();
  assert_eq!(added.len(), 1, "one message for all of them: {msgs:#?}");
  assert!(added[0].1.ends_with("one\n\nthree"), "{msgs:#?}");
  // Nothing waits any more.
  let none = server.ok("turn/withdraw", json!({}));
  assert_eq!(none["withdrawn"], false);
  settled(&mut server, &seen, 2);
}

#[test]
fn a_cancel_takes_the_queued_messages_back() {
  let (home, project) = world();
  let gate = Gate::default();
  let (url, seen) = gated(&gate, true);
  let mut server = Server::start(home.path(), &project, &url, &[]);
  let mut events = Vec::new();
  server.call("turn/send", json!({"text": "look at a"}), &mut events);
  requests(&seen, 1);
  queue(&mut server, "never mind", &mut events);
  let reply = server.call("turn/cancel", json!({}), &mut events);
  assert!(reply["error"].is_null(), "{reply}");
  gate.open();
  let events = turns(&mut server, events, 1);
  let withdrawn = of(&events, "queued_message_withdrawn");
  assert_eq!(withdrawn.len(), 1, "{events:#?}");
  fits("event.json", withdrawn[0]);
  assert_eq!(withdrawn[0]["text"], "never mind");
  assert_eq!(withdrawn[0]["reason"], "the turn was stopped");
  assert!(of(&events, "message_injected").is_empty(), "{events:#?}");
  assert_eq!(of(&events, "turn_finished").len(), 1);
  settled(&mut server, &seen, 1);
}

#[test]
fn the_mode_changes_at_once_while_a_turn_runs() {
  let (home, project) = world();
  let gate = Gate::default();
  let (url, seen) = gated(&gate, true);
  let mut server = Server::start(home.path(), &project, &url, &[]);
  let mut events = Vec::new();
  server.call("turn/send", json!({"text": "look at a"}), &mut events);
  requests(&seen, 1);
  // Answered while the provider still holds its answer.
  let id = server.send("mode/set", json!({"mode": "plan"}));
  let deadline = Instant::now() + Duration::from_secs(20);
  let reply = loop {
    assert!(
      Instant::now() < deadline,
      "mode/set waited for the turn: {events:#?}"
    );
    let msg = server.next();
    if msg["id"] == id {
      break msg;
    }
    events.push(msg["params"].clone());
  };
  assert!(reply["error"].is_null(), "{reply}");
  let status = server.ok("status", json!({}));
  assert_eq!(status["mode"], "plan", "{status}");
  assert_eq!(status["busy"], true, "{status}");
  gate.open();
  turns(&mut server, events, 1);
  let status = server.ok("status", json!({}));
  assert_eq!(status["mode"], "plan", "{status}");
}
