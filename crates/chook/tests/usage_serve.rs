//! Usage reaches the client while a turn runs, through `chook serve
//! --stdio`: after each request to the model a `usage_updated` event with
//! the request's tokens and cost, the turn's so far, the session's cost,
//! the context meter and the key's budget, and the status says the same;
//! not only `turn_finished` at the end. The key's budget comes with the
//! answers' headers: no extra request to the provider. A helper's cost
//! reaches its orchestrator's status while the orchestrator waits for it.
//! Every event is checked against its JSON Schema in docs/protocol/.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

use common::{LIMIT, Server, fits, text, tool_call, tool_results};
use serde_json::{Value, json};

/// What one answer of the orchestrator costs, in dollars.
const MAIN_COST: f64 = 0.001;
/// What one answer of a helper costs.
const HELPER_COST: f64 = 0.002;
/// The key's spend and limit the provider's headers report.
const SPEND: f64 = 1.5;
const MAX_BUDGET: f64 = 10.0;

/// A scripted provider that reports tokens (about the request's size),
/// a cost per answer and the key's budget in LiteLLM's headers, and
/// counts the requests for the key's info.
struct Provider {
  url: String,
  bodies: Arc<Mutex<Vec<Value>>>,
  key_info: Arc<AtomicUsize>,
}

type Router = Arc<dyn Fn(&Value) -> Vec<Value> + Send + Sync>;

fn provider(
  router: impl Fn(&Value) -> Vec<Value> + Send + Sync + 'static,
) -> Provider {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let url = format!("http://{}/v1", listener.local_addr().unwrap());
  let bodies = Arc::new(Mutex::new(Vec::new()));
  let key_info = Arc::new(AtomicUsize::new(0));
  let router: Router = Arc::new(router);
  let (log, info) = (Arc::clone(&bodies), Arc::clone(&key_info));
  thread::spawn(move || {
    for stream in listener.incoming().flatten() {
      let (log, info) = (Arc::clone(&log), Arc::clone(&info));
      let router = Arc::clone(&router);
      thread::spawn(move || answer(stream, &log, &info, &router));
    }
  });
  Provider {
    url,
    bodies,
    key_info,
  }
}

fn answer(
  mut stream: TcpStream,
  log: &Mutex<Vec<Value>>,
  key_info: &AtomicUsize,
  router: &Router,
) {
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
    if first.contains("/key/info") {
      key_info.fetch_add(1, Ordering::SeqCst);
    }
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
  log.lock().unwrap().push(req.clone());
  let cost = if is_helper(&req) {
    HELPER_COST
  } else {
    MAIN_COST
  };
  let deltas = router(&req);
  let _ = write!(
    stream,
    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
     x-litellm-key-spend: {SPEND}\r\nx-litellm-key-max-budget: \
     {MAX_BUDGET}\r\nConnection: close\r\n\r\n"
  );
  for d in deltas {
    let chunk = json!({"choices": [{"index": 0, "delta": d}]});
    let _ = write!(stream, "data: {chunk}\n\n");
  }
  // About as many tokens as chook estimates, so the context meter rests
  // on the provider's count without being cut to its bounds.
  let usage = json!({"choices": [], "usage": {
    "prompt_tokens": body.len() / 4, "completion_tokens": 20,
    "cost": cost}});
  let _ = write!(stream, "data: {usage}\n\ndata: [DONE]\n\n");
}

fn is_helper(req: &Value) -> bool {
  req["messages"][0]["content"]
    .as_str()
    .is_some_and(|s| s.contains("You are a helper agent"))
}

/// Reads events until `turn_finished`; every event is checked against
/// the schema.
fn turn(server: &mut Server, text: &str) -> Vec<Value> {
  server.send("turn/send", json!({"text": text}));
  let deadline = Instant::now() + LIMIT;
  let mut events = Vec::new();
  loop {
    assert!(Instant::now() < deadline, "no turn_finished: {events:#?}");
    let msg = server.next();
    if msg["method"] != "event" {
      continue;
    }
    let event = msg["params"].clone();
    // A helper's event is checked on its own (the checker does not follow
    // the schema's reference to itself).
    match event["type"].as_str() {
      Some("helper") => fits("event.json", &event["event"]),
      _ => fits("event.json", &event),
    }
    events.push(event.clone());
    if event["type"] == "turn_finished" {
      return events;
    }
  }
}

fn kind(e: &Value) -> &str {
  e["type"].as_str().unwrap_or("")
}

fn near(a: &Value, b: f64) -> bool {
  a.as_f64().is_some_and(|a| (a - b).abs() < 1e-9)
}

/// Reads another file each round, three rounds, then answers.
fn explores(req: &Value) -> Vec<Value> {
  let n = tool_results(req).len();
  if n == 3 {
    return text("Read all three.");
  }
  tool_call(
    &format!("c{n}"),
    "read_file",
    json!({"path": format!("f{n}.txt")}),
  )
}

#[test]
fn usage_is_reported_after_each_request_of_a_turn() {
  let home = tempfile::tempdir().unwrap();
  let project = home.path().join("app");
  std::fs::create_dir_all(&project).unwrap();
  for i in 0..3 {
    // Each file adds to the conversation, so the meter grows.
    let body = format!("file {i}\n").repeat(200);
    std::fs::write(project.join(format!("f{i}.txt")), body).unwrap();
  }
  std::fs::write(home.path().join("config.toml"), "").unwrap();
  let p = provider(explores);
  let mut server =
    Server::start(home.path(), &project, &p.url, &["--mode", "auto-edit"]);
  let events = turn(&mut server, "read the three files");
  let requests = p.bodies.lock().unwrap().len();
  assert_eq!(requests, 4, "three rounds of tools, then the answer");

  let updates: Vec<&Value> = events
    .iter()
    .filter(|e| kind(e) == "usage_updated")
    .collect();
  assert_eq!(updates.len(), requests, "{events:#?}");
  // Each comes right after its request, before the next one starts.
  let mut started = 0;
  let mut counted = 0;
  for e in &events {
    match kind(e) {
      "request_started" => {
        assert_eq!(
          started, counted,
          "a request began before the last \
                                      one was counted: {events:#?}"
        );
        started += 1;
      }
      "usage_updated" => {
        counted += 1;
        assert_eq!(started, counted, "{events:#?}");
      }
      _ => {}
    }
  }
  let mut last_prompt = 0;
  let mut last_used = 0;
  for (i, u) in updates.iter().enumerate() {
    let n = (i + 1) as f64;
    let mut plain = (*u).clone();
    plain.as_object_mut().unwrap().remove("type");
    fits("usage-update.json", &plain);
    assert_eq!(u["source"], "answer");
    assert!(near(&u["request"]["cost"], MAIN_COST), "{u}");
    assert_eq!(u["request"]["completion_tokens"], 20);
    // The turn so far grows with each request ...
    let turn = &u["turn"];
    assert!(near(&turn["cost"], MAIN_COST * n), "{u}");
    assert_eq!(turn["completion_tokens"], 20 * (i as u64 + 1));
    let prompt = turn["prompt_tokens"].as_u64().unwrap();
    assert!(prompt > last_prompt, "{u}");
    last_prompt = prompt;
    // ... and so do the session's cost, the key's spend and the meter.
    assert!(near(&u["session_cost"], MAIN_COST * n), "{u}");
    assert!(near(&u["budget"]["spend"], SPEND + MAIN_COST * n), "{u}");
    assert!(near(&u["budget"]["max"], MAX_BUDGET), "{u}");
    let used = u["context"]["used"].as_u64().unwrap();
    assert!(used > last_used, "{u}");
    assert_eq!(u["context"]["reported"], true, "{u}");
    last_used = used;
  }
  // The status said the same right after each one.
  for (i, e) in events.iter().enumerate() {
    if kind(e) != "usage_updated" {
      continue;
    }
    let status = events[i + 1..]
      .iter()
      .find(|s| kind(s) == "status_changed")
      .unwrap_or_else(|| panic!("no status after {e}"));
    assert_eq!(status["session_cost"], e["session_cost"]);
    assert_eq!(status["turn"], e["turn"]);
    assert_eq!(status["context"], e["context"]);
  }
  // At the end: what the last update said, and the running turn is gone.
  let end = events.last().unwrap();
  assert_eq!(kind(end), "turn_finished");
  assert_eq!(end["usage"], updates.last().unwrap()["turn"]);
  assert_eq!(end["budget"], updates.last().unwrap()["budget"]);
  let status = server.ok("status", json!({}));
  fits("status.json", &status);
  assert!(status.get("turn").is_none(), "{status}");
  assert!(near(&status["session_cost"], MAIN_COST * 4.0), "{status}");
  // The budget came with the answers: never a request of its own.
  assert_eq!(p.key_info.load(Ordering::SeqCst), 0);
}

fn tgit(dir: &Path, args: &[&str]) {
  let out = Command::new("git")
    .arg("-C")
    .arg(dir)
    .args(args)
    .env(
      "GIT_CONFIG_GLOBAL",
      if cfg!(windows) { "NUL" } else { "/dev/null" },
    )
    .env("GIT_CONFIG_NOSYSTEM", "1")
    .output()
    .expect("git");
  assert!(
    out.status.success(),
    "git {args:?}: {}",
    String::from_utf8_lossy(&out.stderr)
  );
}

/// A scratch home with a git project `shop` and workspaces in the home.
fn shop() -> (tempfile::TempDir, PathBuf, PathBuf) {
  let tmp = tempfile::Builder::new()
    .prefix("chook-usage-")
    .tempdir()
    .unwrap();
  let home = std::fs::canonicalize(tmp.path()).unwrap();
  let shop = home.join("shop");
  std::fs::create_dir_all(&shop).unwrap();
  tgit(&shop, &["init", "-q", "-b", "main"]);
  tgit(&shop, &["config", "user.name", "Test Person"]);
  tgit(&shop, &["config", "user.email", "test@example.com"]);
  tgit(&shop, &["config", "commit.gpgsign", "false"]);
  tgit(&shop, &["config", "core.autocrlf", "false"]);
  std::fs::write(shop.join("lib.rs"), "pub fn price() -> u32 { 1 }\n").unwrap();
  tgit(&shop, &["add", "-A"]);
  tgit(&shop, &["commit", "-q", "-m", "initial"]);
  std::fs::write(
    home.join("config.toml"),
    format!("workspaces_dir = '{}'\n", home.join("ws").display()),
  )
  .unwrap();
  (tmp, home, shop)
}

#[test]
fn a_helpers_cost_reaches_the_orchestrator_while_it_waits() {
  let (_tmp, home, shop) = shop();
  let p = provider(|req: &Value| {
    let n = tool_results(req).len();
    if is_helper(req) {
      // Two answers: a look at the file, then its summary.
      return match n {
        0 => tool_call("h_read", "read_file", json!({"path": "lib.rs"})),
        _ => text("price() returns 1."),
      };
    }
    match n {
      0 => tool_call(
        "p_spawn",
        "spawn_agent",
        json!({"task": "HELPER: read lib.rs", "short_name": "reader"}),
      ),
      1 => tool_call("p_wait", "wait_agents", json!({})),
      _ => text("The helper read it."),
    }
  });
  let mut server = Server::start(
    &home,
    &shop,
    &p.url,
    &["--mode", "auto-edit", "--allow", "spawn"],
  );
  let events = turn(&mut server, "have a helper read lib.rs");

  // The helper's own updates came inside its events ...
  let helper_updates: Vec<&Value> = events
    .iter()
    .filter(|e| kind(e) == "helper" && kind(&e["event"]) == "usage_updated")
    .collect();
  assert_eq!(helper_updates.len(), 2, "{events:#?}");
  assert!(near(
    &helper_updates[1]["event"]["session_cost"],
    2.0 * HELPER_COST
  ));
  // ... and the orchestrator's status had its cost while it waited, before
  // its last request.
  let last_request = events
    .iter()
    .rposition(|e| kind(e) == "request_started")
    .unwrap();
  let waiting = events[..last_request].iter().any(|e| {
    kind(e) == "status_changed" && near(&e["helpers_cost"], 2.0 * HELPER_COST)
  });
  assert!(waiting, "{events:#?}");
  let status = server.ok("status", json!({}));
  fits("status.json", &status);
  assert!(near(&status["helpers_cost"], 2.0 * HELPER_COST), "{status}");
  assert!(near(&status["session_cost"], 3.0 * MAIN_COST), "{status}");
}
