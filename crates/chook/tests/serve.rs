//! A reference client for `chook serve --stdio`: starts the real binary
//! against a mock OpenAI-compatible server, speaks JSON-RPC 2.0 to it one
//! line at a time, and goes through a whole turn: initialize, send a
//! message, receive streamed deltas, answer the approval request for a
//! file write, and get `turn_finished` with the token counts.

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

#[path = "common/diag.rs"]
mod diag;

/// How long a step may take, and chook may stay silent meanwhile. A turn
/// or a helper starts slowly on a busy machine or a slow disk (helpers
/// create their memory layers first), so this only stops a test that
/// hangs; chook ending fails at once. See [`diag::limit`].
static LIMIT: std::sync::LazyLock<Duration> =
  std::sync::LazyLock::new(|| diag::limit(Duration::from_secs(600)));

/// The bodies of the chat requests the mock got.
type Seen = Arc<Mutex<Vec<Value>>>;

/// A mock provider: the first answer writes a file with a tool call, the
/// one after the tool result is streamed text.
fn mock_provider() -> (String, Seen) {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let url = format!("http://{}/v1", listener.local_addr().unwrap());
  let seen: Seen = Arc::new(Mutex::new(Vec::new()));
  let log = Arc::clone(&seen);
  thread::spawn(move || {
    for stream in listener.incoming().flatten() {
      let log = Arc::clone(&log);
      thread::spawn(move || serve(stream, &log));
    }
  });
  (url, seen)
}

/// Reads one HTTP request: its first line and its body. Model lists are
/// answered right here (None then).
fn read_request(stream: &mut TcpStream) -> Option<Value> {
  let mut reader = BufReader::new(stream.try_clone().unwrap());
  let mut first = String::new();
  if reader.read_line(&mut first).is_err() {
    return None;
  }
  let mut len = 0;
  loop {
    let mut h = String::new();
    if reader.read_line(&mut h).is_err() {
      return None;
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
    return None;
  }
  if first.starts_with("GET /v1/models") {
    let body = r#"{"object":"list","data":[{"id":"mock-a"},{"id":"mock-b"}]}"#;
    let _ = write!(
      stream,
      "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
       Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
      body.len()
    );
    return None;
  }
  Some(serde_json::from_slice(&body).unwrap_or_default())
}

/// Streams `deltas` as the answer, with a usage chunk at the end.
fn stream_deltas(stream: &mut TcpStream, deltas: Vec<Value>) {
  let _ = write!(
    stream,
    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
     Connection: close\r\n\r\n"
  );
  for d in deltas {
    let chunk = json!({"choices": [{"index": 0, "delta": d}]});
    let _ = write!(stream, "data: {chunk}\n\n");
    let _ = stream.flush();
    thread::sleep(Duration::from_millis(5));
  }
  let _ = write!(
    stream,
    "data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":3,\
     \"completion_tokens\":4}}}}\n\ndata: [DONE]\n\n"
  );
}

fn last_role(req: &Value) -> String {
  req["messages"]
    .as_array()
    .and_then(|m| m.last())
    .map(|m| m["role"].as_str().unwrap_or("").to_string())
    .unwrap_or_default()
}

fn tool_call(name: &str, args: Value) -> Vec<Value> {
  vec![json!({"tool_calls": [{
    "index": 0, "id": format!("call_{name}"), "type": "function",
    "function": {"name": name, "arguments": args.to_string()}
  }]})]
}

fn serve(mut stream: TcpStream, log: &Mutex<Vec<Value>>) {
  let Some(req) = read_request(&mut stream) else {
    return;
  };
  log.lock().unwrap().push(req.clone());
  let deltas: Vec<Value> = if last_role(&req) == "tool" {
    ["Wrote ", "the ", "file."]
      .map(|t| json!({"content": t}))
      .to_vec()
  } else {
    tool_call(
      "write_file",
      json!({"path": "notes.txt", "content": "from the engine\n"}),
    )
  };
  stream_deltas(&mut stream, deltas);
}

/// A mock for a session with a helper: the main agent (it has the
/// `spawn_agent` tool) starts a helper named `reader`; the helper reads
/// `a.txt`, then says it is done.
fn helper_provider() -> String {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let url = format!("http://{}/v1", listener.local_addr().unwrap());
  thread::spawn(move || {
    for mut stream in listener.incoming().flatten() {
      thread::spawn(move || {
        let Some(req) = read_request(&mut stream) else {
          return;
        };
        let main = req["tools"].as_array().is_some_and(|t| {
          t.iter().any(|t| t["function"]["name"] == "spawn_agent")
        });
        let deltas = match (main, last_role(&req) == "tool") {
          (true, false) => tool_call(
            "spawn_agent",
            json!({"task": "read a.txt", "name": "reader",
                   "short_name": "reader"}),
          ),
          (true, true) => vec![json!({"content": "hatched"})],
          (false, false) => tool_call("read_file", json!({"path": "a.txt"})),
          (false, true) => vec![json!({"content": "read it"})],
        };
        stream_deltas(&mut stream, deltas);
      });
    }
  });
  url
}

/// Test setup git that ignores the developer's own configuration.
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
  assert!(out.status.success(), "git {args:?}");
}

/// The server process and the messages it sent, read on a thread.
struct Server {
  child: Child,
  stdin: Option<ChildStdin>,
  lines: Receiver<Value>,
  next_id: i64,
  /// What it said, for the report when it stops answering.
  watch: diag::Watch,
  /// The events [`Server::response`] read on the way to a response, for
  /// [`wait_event`]: a response comes in any order with the events, so
  /// what it caused may come before it (a helper reads its file before
  /// the answer to `helpers/approve` is out).
  passed: RefCell<VecDeque<Value>>,
}

impl Server {
  fn start(home: &Path, project: &Path, url: &str) -> Server {
    Server::start_with(home, project, url, &[])
  }

  fn start_with(
    home: &Path,
    project: &Path,
    url: &str,
    extra: &[&str],
  ) -> Server {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chook"));
    cmd.args(["serve", "--stdio", "--url", url]);
    if !extra.contains(&"-m") {
      cmd.args(["-m", "mock-a"]);
    }
    cmd
      .args(["--mode", "ask"])
      .args(extra)
      // Tests never download the local model.
      .env_clear()
      .env("CHOOK_NO_MODEL_DOWNLOAD", "1")
      .current_dir(project)
      .stdin(Stdio::piped())
      .stdout(Stdio::piped());
    let watch = diag::Watch::attach(&mut cmd, home);
    for var in ["PATH", "SYSTEMROOT", "WINDIR", "TEMP", "TMP"] {
      if let Some(v) = std::env::var_os(var) {
        cmd.env(var, v);
      }
    }
    cmd
      .env("HOME", home)
      .env("USERPROFILE", home)
      .env("APPDATA", home.join("appdata"))
      .env("XDG_CONFIG_HOME", home.join("xdg-config"))
      .env("XDG_DATA_HOME", home.join("xdg-data"))
      .env("CHOOK_CONFIG", home.join("config.toml"))
      .env("CHOOK_API_KEY", "sk-test");
    // Windows finds its data folder through the shell, not APPDATA: name
    // it, where the tests look for it there.
    #[cfg(windows)]
    cmd.env("CHOOK_DATA_DIR", home.join("appdata").join("chook"));
    let mut child = cmd.spawn().expect("start chook serve");
    watch.follow_stderr(child.stderr.take());
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = channel();
    thread::spawn(move || {
      for line in BufReader::new(stdout).lines() {
        let Ok(line) = line else { break };
        let value: Value = serde_json::from_str(&line)
          .unwrap_or_else(|e| panic!("not one JSON message: {line:?}: {e}"));
        if tx.send(value).is_err() {
          break;
        }
      }
    });
    Server {
      stdin: child.stdin.take(),
      child,
      lines: rx,
      next_id: 1,
      watch,
      passed: RefCell::default(),
    }
  }

  /// Sends a request and returns its id.
  fn send(&mut self, method: &str, params: Value) -> i64 {
    let id = self.next_id;
    self.next_id += 1;
    let msg = json!({"jsonrpc": "2.0", "id": id, "method": method,
                     "params": params});
    let stdin = self.stdin.as_mut().unwrap();
    writeln!(stdin, "{msg}").unwrap();
    stdin.flush().unwrap();
    id
  }

  #[track_caller]
  fn next(&self) -> Value {
    match self.lines.recv_timeout(*LIMIT) {
      Ok(v) => {
        self.watch.saw(&v);
        v
      }
      Err(RecvTimeoutError::Timeout) => {
        panic!("{}", self.watch.silent(*LIMIT))
      }
      Err(RecvTimeoutError::Disconnected) => {
        panic!("{}", self.watch.report("chook serve stopped"))
      }
    }
  }

  /// Names the step the next reads are for, for the report when chook
  /// stops answering.
  fn step(&self, what: impl Into<String>) {
    self.watch.step(what);
  }

  /// Reads until the response to `id`; the events on the way are kept,
  /// in `events` and for the next [`wait_event`].
  #[track_caller]
  fn response(&self, id: i64, events: &mut Vec<Value>) -> Value {
    self.step(format!("the response to request {id}"));
    let deadline = Instant::now() + *LIMIT;
    loop {
      assert!(
        Instant::now() < deadline,
        "{}",
        self.watch.report(&format!("no response to {id}"))
      );
      let msg = self.next();
      assert_eq!(msg["jsonrpc"], "2.0", "{msg}");
      if msg["id"] == id {
        self.watch.step_done();
        return msg;
      }
      if msg["method"] == "event" {
        events.push(msg["params"].clone());
        self.passed.borrow_mut().push_back(msg["params"].clone());
      }
    }
  }
}

impl Drop for Server {
  fn drop(&mut self) {
    // Only our own child, and only if it is still there.
    if matches!(self.child.try_wait(), Ok(None)) {
      let _ = self.child.kill();
      let _ = self.child.wait();
    }
  }
}

fn scratch(name: &str) -> PathBuf {
  let dir = std::env::temp_dir()
    .join(format!("chook-serve-{}-{name}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(dir.join("project")).unwrap();
  dir
}

#[test]
fn a_whole_turn_over_json_rpc() {
  let (url, seen) = mock_provider();
  let dir = scratch("turn");
  let project = dir.join("project");
  let mut server = Server::start(&dir, &project, &url);
  let mut events = Vec::new();

  // Anything before initialize is refused.
  let early = server.send("status", json!({}));
  let refused = server.response(early, &mut events);
  assert_eq!(refused["error"]["code"], -32002, "{refused}");

  let init = server.send(
    "initialize",
    json!({"protocol_version": 1, "client_name": "reference test"}),
  );
  let init = server.response(init, &mut events);
  let result = &init["result"];
  assert_eq!(result["protocol_version"], 1, "{init}");
  assert_eq!(result["capabilities"]["approvals"], true);
  // The model list never holds up the answer: `models_changed` brings
  // it (it is in the answer only when it was there already).
  let mut listed = None;
  if result["models_pending"] == true {
    assert_eq!(result["models"], json!([]), "{init}");
  } else {
    listed = Some(result["models"].clone());
  }
  assert_eq!(result["status"]["mode"], "ask");
  assert_eq!(result["status"]["model"], "mock-a");
  let root = result["sandbox"]["root"].as_str().unwrap();
  assert!(root.ends_with("project"), "{root}");
  // A chicken fact for the client's start screen.
  let fact = result["fact"].as_str().unwrap_or_default();
  assert!(fact.len() > 10, "{init}");
  // chook's version and the build: the commit when build.rs knew it.
  assert_eq!(result["server_version"], env!("CARGO_PKG_VERSION"));
  let build = &result["build"];
  assert!(
    build["target"].as_str().is_some_and(|t| !t.is_empty()),
    "{init}"
  );
  assert_eq!(build["commit"].as_str(), option_env!("CHOOK_BUILD_COMMIT"));
  assert!(events.is_empty(), "no events before the answer: {events:?}");

  let send = server.send("turn/send", json!({"text": "write the notes"}));
  let accepted = server.response(send, &mut events);
  assert_eq!(accepted["result"]["queued"], false, "{accepted}");

  // Events until the turn is over; the approval is answered on the way.
  let mut answered = false;
  let deadline = Instant::now() + *LIMIT;
  let summary = loop {
    assert!(Instant::now() < deadline, "the turn never finished");
    let msg = server.next();
    if msg.get("id").is_some() {
      // The answer to approval/answer.
      assert_eq!(msg["result"], json!({}), "{msg}");
      continue;
    }
    assert_eq!(msg["method"], "event", "{msg}");
    let event = msg["params"].clone();
    events.push(event.clone());
    match event["type"].as_str().unwrap() {
      "approval_requested" => {
        assert_eq!(event["class"], "write", "{event}");
        assert_eq!(event["verb"], "apply?");
        assert!(
          event["diff"].as_str().unwrap().contains("+from the engine"),
          "{event}"
        );
        assert!(
          event["answers"]
            .as_array()
            .unwrap()
            .contains(&json!("permanent"))
        );
        // Not yet written: the engine waits for the answer.
        assert!(!project.join("notes.txt").exists());
        server.send(
          "approval/answer",
          json!({"id": event["id"], "decision": "y"}),
        );
        answered = true;
      }
      "turn_finished" => break event,
      _ => {}
    }
  };
  assert!(answered, "no approval request in {events:#?}");
  let listed = match listed {
    Some(models) => models,
    None => {
      let seen = events.iter().find(|e| e["type"] == "models_changed");
      let event = match seen {
        Some(e) => e.clone(),
        None => wait_event(&server, &mut events, "models_changed", |e| {
          e["type"] == "models_changed"
        }),
      };
      assert!(event["error"].is_null(), "{event}");
      event["models"].clone()
    }
  };
  let models: Vec<&str> = listed
    .as_array()
    .unwrap()
    .iter()
    .map(|m| m["id"].as_str().unwrap())
    .collect();
  assert_eq!(models, ["mock-a", "mock-b"]);
  assert_eq!(listed[0]["current"], true);
  let kinds: Vec<&str> =
    events.iter().map(|e| e["type"].as_str().unwrap()).collect();
  assert_eq!(kinds[0], "session_started", "{kinds:?}");
  for kind in [
    "user_message",
    "request_started",
    "tools_started",
    "tool_finished",
    "approval_resolved",
    "request_finished",
  ] {
    assert!(kinds.contains(&kind), "{kind} missing: {kinds:?}");
  }
  let text: String = events
    .iter()
    .filter(|e| e["type"] == "assistant_delta")
    .map(|e| e["text"].as_str().unwrap())
    .collect();
  assert_eq!(text, "Wrote the file.");
  assert_eq!(
    kinds.iter().filter(|k| **k == "assistant_delta").count(),
    3,
    "streamed in pieces"
  );
  let written = events
    .iter()
    .find(|e| e["type"] == "tool_finished" && e["tool"] == "write")
    .expect("the write's line");
  assert!(
    written["detail"].as_str().unwrap().starts_with("Created"),
    "{written}"
  );

  assert_eq!(summary["outcome"], "answer", "{summary}");
  assert_eq!(summary["added"], true);
  // Two requests of 3→4 tokens each.
  assert_eq!(summary["usage"]["prompt_tokens"], 6, "{summary}");
  assert_eq!(summary["usage"]["completion_tokens"], 8);
  assert_eq!(
    std::fs::read_to_string(project.join("notes.txt")).unwrap(),
    "from the engine\n"
  );
  // The model got the tool's result.
  let reqs = seen.lock().unwrap().clone();
  assert_eq!(reqs.len(), 2);
  let tool = reqs[1]["messages"]
    .as_array()
    .unwrap()
    .iter()
    .find(|m| m["role"] == "tool")
    .unwrap()
    .clone();
  assert!(
    tool["content"].as_str().unwrap().starts_with("Created"),
    "{tool}"
  );

  // The conversation, message by message, for a client's transcript.
  let history = server.send("session/history", json!(null));
  let history = server.response(history, &mut events);
  let messages = history["result"]["messages"].as_array().unwrap().clone();
  let roles: Vec<&str> = messages
    .iter()
    .map(|m| m["role"].as_str().unwrap())
    .collect();
  assert_eq!(
    roles,
    ["user", "assistant", "tool", "assistant"],
    "{history}"
  );
  assert_eq!(messages[0]["text"], "write the notes");
  let call = &messages[1]["tool_calls"][0];
  assert_eq!(call["name"], "write_file", "{history}");
  assert!(
    call["title"].as_str().unwrap().contains("notes.txt"),
    "{history}"
  );
  assert_eq!(messages[2]["tool_call_id"], call["id"]);
  assert!(
    messages[2]["text"].as_str().unwrap().len() < 200,
    "a summary, not the output: {history}"
  );
  assert_eq!(messages[3]["text"], "Wrote the file.");
  assert_eq!(messages[3]["model"], "mock-a");

  // Status, a bad method, and the end.
  let status = server.send("status", json!(null));
  let status = server.response(status, &mut events);
  assert_eq!(status["result"]["busy"], false, "{status}");
  assert_eq!(status["result"]["last"]["prompt_tokens"], 6, "{status}");
  let bad = server.send("no/such", json!({}));
  assert_eq!(server.response(bad, &mut events)["error"]["code"], -32601);
  let bye = server.send("shutdown", json!({}));
  assert_eq!(server.response(bye, &mut events)["result"], json!({}));
  let deadline = Instant::now() + *LIMIT;
  let status = loop {
    if let Some(s) = server.child.try_wait().unwrap() {
      break s;
    }
    assert!(Instant::now() < deadline, "chook serve did not exit");
    thread::sleep(Duration::from_millis(50));
  };
  assert!(status.success());
  let log = server.watch.stderr();
  // The log starts with the agent status line, like a helper's.
  assert!(log.starts_with("agent mode · root "), "{log}");
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_declined_write_is_not_applied_and_the_reason_reaches_the_model() {
  let (url, seen) = mock_provider();
  let dir = scratch("decline");
  let project = dir.join("project");
  // No poultry: no chicken fact in the initialize answer.
  std::fs::write(dir.join("config.toml"), "fun = false\n").unwrap();
  let mut server = Server::start(&dir, &project, &url);
  let mut events = Vec::new();
  let init = server.send("initialize", json!({"protocol_version": 1}));
  let init = server.response(init, &mut events);
  assert_eq!(init["result"]["fact"], Value::Null, "{init}");
  server.send("turn/send", json!({"text": "write the notes"}));
  let deadline = Instant::now() + *LIMIT;
  loop {
    assert!(Instant::now() < deadline);
    let msg = server.next();
    if msg["method"] != "event" {
      continue;
    }
    match msg["params"]["type"].as_str().unwrap() {
      "approval_requested" => {
        server.send(
          "approval/answer",
          json!({"id": msg["params"]["id"], "decision": "d",
                 "reason": "not now"}),
        );
      }
      "turn_finished" => break,
      _ => {}
    }
  }
  assert!(!project.join("notes.txt").exists());
  let reqs = seen.lock().unwrap().clone();
  let tool = reqs[1]["messages"]
    .as_array()
    .unwrap()
    .iter()
    .find(|m| m["role"] == "tool")
    .unwrap()
    .clone();
  assert!(
    tool["content"].as_str().unwrap().contains("not now"),
    "{tool}"
  );
  // An unknown approval id is an error, not a hang.
  let stale =
    server.send("approval/answer", json!({"id": 99, "decision": "y"}));
  let stale = server.response(stale, &mut events);
  assert_eq!(stale["error"]["code"], -32000, "{stale}");
  let bye = server.send("shutdown", json!({}));
  server.response(bye, &mut events);
  let _ = std::fs::remove_dir_all(&dir);
}

/// Reads messages until `pred` holds for an event; returns that event.
/// The events a response was read past (already in `events`) come first.
#[track_caller]
fn wait_event(
  server: &Server,
  events: &mut Vec<Value>,
  what: &str,
  pred: impl Fn(&Value) -> bool,
) -> Value {
  server.step(what);
  while let Some(event) = server.passed.borrow_mut().pop_front() {
    if pred(&event) {
      server.watch.step_done();
      return event;
    }
  }
  let deadline = Instant::now() + *LIMIT;
  loop {
    assert!(
      Instant::now() < deadline,
      "{}",
      server.watch.report(&format!("no {what} in {events:#?}"))
    );
    let msg = server.next();
    if msg["method"] != "event" {
      continue;
    }
    let event = msg["params"].clone();
    events.push(event.clone());
    if pred(&event) {
      server.watch.step_done();
      return event;
    }
  }
}

#[test]
fn helper_approvals_reach_the_client_that_asks_for_them() {
  let url = helper_provider();
  let dir = scratch("helper-approvals");
  let project = dir.join("project");
  std::fs::write(project.join("a.txt"), "a\n").unwrap();
  tgit(&project, &["init", "-q", "-b", "main"]);
  tgit(&project, &["config", "user.name", "Test Person"]);
  tgit(&project, &["config", "user.email", "test@example.com"]);
  tgit(&project, &["config", "commit.gpgsign", "false"]);
  // Line endings as written, whatever the system git config says.
  tgit(&project, &["config", "core.autocrlf", "false"]);
  tgit(&project, &["add", "-A"]);
  tgit(&project, &["commit", "-q", "-m", "initial"]);
  // The helper runs with --yes, but an `ask` rule still asks.
  std::fs::write(
    dir.join("config.toml"),
    "[permissions]\nask = [\"read:a.txt\"]\n",
  )
  .unwrap();
  let mut server = Server::start(&dir, &project, &url);
  let mut events = Vec::new();
  let init = server.send(
    "initialize",
    json!({"protocol_version": 1, "helper_approvals": true,
           "list_models": false}),
  );
  let init = server.response(init, &mut events);
  assert_eq!(init["result"]["capabilities"]["helpers"], true, "{init}");
  assert_eq!(init["result"]["capabilities"]["helper_approvals"], true);

  server.send("turn/send", json!({"text": "hatch a reader"}));
  // Starting the helper asks (mode ask).
  let spawn = wait_event(&server, &mut events, "spawn approval", |e| {
    e["type"] == "approval_requested"
  });
  assert_eq!(spawn["class"], "spawn", "{spawn}");
  server.send(
    "approval/answer",
    json!({"id": spawn["id"], "decision": "yes"}),
  );
  // The helper's request comes as a helper event.
  let asked = wait_event(&server, &mut events, "helper approval", |e| {
    e["type"] == "helper" && e["event"]["type"] == "approval_requested"
  });
  assert_eq!(asked["name"], "reader", "{asked}");
  assert_eq!(asked["event"]["class"], "read", "{asked}");
  let id = asked["event"]["id"].as_u64().unwrap();
  // `permanent` and unknown ids are refused, and the helper keeps waiting.
  let p = server.send(
    "helpers/approve",
    json!({"name": "reader", "id": id, "decision": "permanent"}),
  );
  let p = server.response(p, &mut events);
  assert_eq!(p["error"]["code"], -32000, "{p}");
  let stale = server.send(
    "helpers/approve",
    json!({"name": "reader", "id": id + 100, "decision": "yes"}),
  );
  let stale = server.response(stale, &mut events);
  assert!(
    stale["error"]["message"]
      .as_str()
      .unwrap()
      .contains("not waiting"),
    "{stale}"
  );
  let yes = server.send(
    "helpers/approve",
    json!({"name": "reader", "id": id, "decision": "yes"}),
  );
  assert_eq!(server.response(yes, &mut events)["result"], json!({}));
  // It read the file and finished.
  wait_event(&server, &mut events, "the helper's read", |e| {
    e["type"] == "helper"
      && e["event"]["type"] == "tool_finished"
      && e["event"]["outcome"] == "done"
  });
  wait_event(&server, &mut events, "the helper's end", |e| {
    e["type"] == "helper_update" && e["state"] == "done"
  });
  assert!(
    events.iter().any(|e| e["type"] == "helper"
      && e["event"]["type"] == "approval_resolved"
      && e["event"]["decision"] == "yes"),
    "{events:#?}"
  );

  // A new short name; the old one still finds the helper.
  let r = server.send(
    "helpers/rename",
    json!({"name": "reader", "new_name": "scout"}),
  );
  let r = server.response(r, &mut events);
  assert_eq!(
    r["result"]["notices"][0]["text"], "helper reader is now called scout",
    "{r}"
  );
  let list = server.send("helpers/list", json!({}));
  let list = server.response(list, &mut events);
  assert_eq!(
    list["result"]["helpers"][0]["short_name"], "scout",
    "{list}"
  );
  let bad = server.send(
    "helpers/rename",
    json!({"name": "reader", "new_name": "Not OK"}),
  );
  assert_eq!(server.response(bad, &mut events)["error"]["code"], -32000);
  assert!(
    events
      .iter()
      .any(|e| e["type"] == "helper_update" && e["name"] == "scout"),
    "{events:#?}"
  );
  let bye = server.send("shutdown", json!({}));
  server.response(bye, &mut events);
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn without_helper_approvals_the_engine_answers_unavailable() {
  let url = helper_provider();
  let dir = scratch("helper-unavailable");
  let project = dir.join("project");
  std::fs::write(project.join("a.txt"), "a\n").unwrap();
  tgit(&project, &["init", "-q", "-b", "main"]);
  tgit(&project, &["config", "user.name", "Test Person"]);
  tgit(&project, &["config", "user.email", "test@example.com"]);
  tgit(&project, &["config", "commit.gpgsign", "false"]);
  // Line endings as written, whatever the system git config says.
  tgit(&project, &["config", "core.autocrlf", "false"]);
  tgit(&project, &["add", "-A"]);
  tgit(&project, &["commit", "-q", "-m", "initial"]);
  std::fs::write(
    dir.join("config.toml"),
    "[permissions]\nask = [\"read:a.txt\"]\n",
  )
  .unwrap();
  let mut server = Server::start(&dir, &project, &url);
  let mut events = Vec::new();
  let init = server.send(
    "initialize",
    json!({"protocol_version": 1, "list_models": false}),
  );
  let init = server.response(init, &mut events);
  assert_eq!(init["result"]["capabilities"]["helper_approvals"], false);
  server.send("turn/send", json!({"text": "hatch a reader"}));
  let spawn = wait_event(&server, &mut events, "spawn approval", |e| {
    e["type"] == "approval_requested"
  });
  server.send(
    "approval/answer",
    json!({"id": spawn["id"], "decision": "yes"}),
  );
  let resolved = wait_event(&server, &mut events, "the helper's answer", |e| {
    e["type"] == "helper" && e["event"]["type"] == "approval_resolved"
  });
  assert_eq!(resolved["event"]["decision"], "unavailable", "{resolved}");
  wait_event(&server, &mut events, "the helper's end", |e| {
    e["type"] == "helper_update" && e["state"] == "done"
  });
  let bye = server.send("shutdown", json!({}));
  server.response(bye, &mut events);
  let _ = std::fs::remove_dir_all(&dir);
}

/// A mock whose first answer reads an image of the project; once a tool
/// result is in the conversation it answers with text.
fn image_provider() -> (String, Seen) {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let url = format!("http://{}/v1", listener.local_addr().unwrap());
  let seen: Seen = Arc::new(Mutex::new(Vec::new()));
  let log = Arc::clone(&seen);
  thread::spawn(move || {
    for mut stream in listener.incoming().flatten() {
      let log = Arc::clone(&log);
      thread::spawn(move || {
        let Some(req) = read_request(&mut stream) else {
          return;
        };
        log.lock().unwrap().push(req.clone());
        let after_tool = req["messages"]
          .as_array()
          .unwrap()
          .iter()
          .any(|m| m["role"] == "tool");
        let deltas = if after_tool {
          vec![json!({"content": "A chicken and a chart."})]
        } else {
          tool_call("read_file", json!({"path": "logo.png"}))
        };
        stream_deltas(&mut stream, deltas);
      });
    }
  });
  (url, seen)
}

/// A small PNG made in code (a gradient).
fn png(w: u32, h: u32) -> Vec<u8> {
  // Uncompressed PNG: zlib stored blocks, one row filter byte per row.
  fn crc(data: &[u8]) -> u32 {
    let mut c = 0xFFFF_FFFFu32;
    for &b in data {
      c ^= b as u32;
      for _ in 0..8 {
        c = (c >> 1) ^ (0xEDB8_8320 & (c & 1).wrapping_neg());
      }
    }
    !c
  }
  fn chunk(out: &mut Vec<u8>, kind: &[u8], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let mut typed = kind.to_vec();
    typed.extend_from_slice(data);
    out.extend_from_slice(&typed);
    out.extend_from_slice(&crc(&typed).to_be_bytes());
  }
  let mut raw = Vec::new();
  for y in 0..h {
    raw.push(0);
    for x in 0..w {
      raw.extend_from_slice(&[(x * 255 / w) as u8, (y * 255 / h) as u8, 90]);
    }
  }
  let mut z = vec![0x78, 0x01];
  for (i, block) in raw.chunks(65535).enumerate() {
    let last = (i + 1) * 65535 >= raw.len();
    z.push(u8::from(last));
    z.extend_from_slice(&(block.len() as u16).to_le_bytes());
    z.extend_from_slice(&(!(block.len() as u16)).to_le_bytes());
    z.extend_from_slice(block);
  }
  let (mut a, mut b) = (1u32, 0u32);
  for &byte in &raw {
    a = (a + byte as u32) % 65521;
    b = (b + a) % 65521;
  }
  z.extend_from_slice(&((b << 16) | a).to_be_bytes());
  let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
  let mut ihdr = w.to_be_bytes().to_vec();
  ihdr.extend_from_slice(&h.to_be_bytes());
  ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
  chunk(&mut out, b"IHDR", &ihdr);
  chunk(&mut out, b"IDAT", &z);
  chunk(&mut out, b"IEND", &[]);
  out
}

fn b64(bytes: &[u8]) -> String {
  const T: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  let mut out = String::new();
  for c in bytes.chunks(3) {
    let n = (c[0] as u32) << 16
      | (*c.get(1).unwrap_or(&0) as u32) << 8
      | *c.get(2).unwrap_or(&0) as u32;
    for i in 0..4 {
      if i <= c.len() {
        out.push(T[(n >> (18 - 6 * i) & 63) as usize] as char);
      } else {
        out.push('=');
      }
    }
  }
  out
}

/// Runs one turn to its end, answering nothing (yolo).
#[track_caller]
fn finish_turn(server: &Server, events: &mut Vec<Value>) -> Value {
  let deadline = Instant::now() + *LIMIT;
  loop {
    assert!(Instant::now() < deadline, "the turn never finished");
    let msg = server.next();
    if msg["method"] != "event" {
      continue;
    }
    let event = msg["params"].clone();
    events.push(event.clone());
    if event["type"] == "turn_finished" {
      return event;
    }
  }
}

#[test]
fn attachments_go_to_the_model_and_come_back_on_resume() {
  let (url, seen) = image_provider();
  let dir = scratch("attach");
  let project = dir.join("project");
  std::fs::write(project.join("logo.png"), png(40, 20)).unwrap();
  std::fs::write(project.join("notes.md"), "# Notes\nfine\n").unwrap();
  std::fs::write(dir.join("outside.txt"), "not for the engine\n").unwrap();
  let mut server = Server::start(&dir, &project, &url);
  let mut events = Vec::new();
  let init = server.send(
    "initialize",
    json!({"protocol_version": 1, "list_models": false}),
  );
  let init = server.response(init, &mut events);
  assert_eq!(
    init["result"]["capabilities"]["attachments"], true,
    "{init}"
  );
  let yolo = server.send("mode/set", json!({"mode": "yolo"}));
  server.response(yolo, &mut events);

  // A path outside the project is refused before the turn: the client
  // has to send the bytes.
  let refused = server.send(
    "turn/send",
    json!({"text": "q", "attachments": [{"path": "../outside.txt"}]}),
  );
  let refused = server.response(refused, &mut events);
  assert_eq!(refused["error"]["code"], -32602, "{refused}");
  assert!(
    refused["error"]["message"]
      .as_str()
      .unwrap()
      .contains("outside the project"),
    "{refused}"
  );
  // Neither text nor files: nothing to send.
  let empty = server.send("turn/send", json!({"text": " "}));
  assert_eq!(server.response(empty, &mut events)["error"]["code"], -32602);

  // Bytes from the client, a path inside the project.
  let shot = png(300, 150);
  let send = server.send(
    "turn/send",
    json!({"text": "what is this?", "attachments": [
      {"name": "/home/me/Downloads/shot.png", "data": b64(&shot)},
      {"path": "notes.md"},
    ]}),
  );
  let accepted = server.response(send, &mut events);
  assert_eq!(accepted["result"]["queued"], false, "{accepted}");
  let summary = finish_turn(&server, &mut events);
  assert_eq!(summary["outcome"], "answer", "{summary}");
  assert!(
    summary["usage"]["attachment_tokens"].as_u64().unwrap() > 0,
    "{summary}"
  );

  let user = events
    .iter()
    .find(|e| e["type"] == "user_message")
    .expect("user_message")
    .clone();
  let files = user["attachments"].as_array().unwrap().clone();
  assert_eq!(files.len(), 2, "{user}");
  assert_eq!(files[0]["name"], "shot.png", "only the file name: {user}");
  assert_eq!(files[0]["kind"], "image");
  assert_eq!(files[0]["width"], 300);
  assert!(files[0]["thumbnail"].is_string() && files[0]["data"].is_string());
  assert_eq!(files[1]["kind"], "text");
  assert_eq!(files[1]["lines"], 2);
  let tool = events
    .iter()
    .find(|e| e["type"] == "tool_attachments")
    .expect("tool_attachments")
    .clone();
  assert_eq!(tool["attachments"][0]["name"], "logo.png", "{tool}");

  // What the model got: the question with an image and the text file,
  // then the tool's image in a user message after the tool result.
  let reqs = seen.lock().unwrap().clone();
  assert_eq!(reqs.len(), 2);
  let question =
    &reqs[0]["messages"].as_array().unwrap().last().unwrap()["content"];
  assert_eq!(question[0]["type"], "image_url", "{question}");
  let url0 = question[0]["image_url"]["url"].as_str().unwrap();
  assert!(url0.starts_with("data:image/png;base64,"));
  assert_eq!(question[1]["type"], "text");
  assert!(question[1]["text"].as_str().unwrap().contains("# Notes"));
  assert_eq!(question[2]["text"], "what is this?");
  let second = reqs[1]["messages"].as_array().unwrap();
  let roles: Vec<&str> =
    second.iter().map(|m| m["role"].as_str().unwrap()).collect();
  assert_eq!(roles[roles.len() - 2..], ["tool", "user"], "{roles:?}");
  assert_eq!(
    second.last().unwrap()["content"][1]["type"],
    "image_url",
    "{second:?}"
  );

  // The history has them.
  let history = server.send("session/history", json!(null));
  let history = server.response(history, &mut events);
  let messages = history["result"]["messages"].as_array().unwrap().clone();
  assert_eq!(messages[0]["attachments"].as_array().unwrap().len(), 2);
  assert_eq!(messages[2]["attachments"][0]["name"], "logo.png");
  let bye = server.send("shutdown", json!({}));
  server.response(bye, &mut events);
  drop(server);

  // A new process continues the conversation: the files came back from
  // the saved conversation, even though they are gone from the disk.
  std::fs::remove_file(project.join("logo.png")).unwrap();
  std::fs::remove_file(project.join("notes.md")).unwrap();
  let mut again = Server::start_with(&dir, &project, &url, &["-c"]);
  let init = again.send(
    "initialize",
    json!({"protocol_version": 1, "list_models": false}),
  );
  again.response(init, &mut events);
  let history = again.send("session/history", json!(null));
  let history = again.response(history, &mut events);
  let messages = history["result"]["messages"].as_array().unwrap().clone();
  let first = &messages[0]["attachments"];
  assert_eq!(first[0]["name"], "shot.png", "{history}");
  assert_eq!(first[0]["data"], files[0]["data"], "the same image");
  assert_eq!(first[1]["name"], "notes.md");
  let bye = again.send("shutdown", json!({}));
  again.response(bye, &mut events);
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_model_that_does_not_see_images_gets_a_line_and_the_user_a_warning() {
  let (url, seen) = image_provider();
  let dir = scratch("blind");
  let project = dir.join("project");
  let mut server =
    Server::start_with(&dir, &project, &url, &["-m", "gpt-oss-120b"]);
  let mut events = Vec::new();
  let init = server.send(
    "initialize",
    json!({"protocol_version": 1, "list_models": false}),
  );
  server.response(init, &mut events);
  let send = server.send(
    "turn/send",
    json!({"text": "describe", "attachments": [
      {"name": "shot.png", "data": b64(&png(64, 32))}]}),
  );
  server.response(send, &mut events);
  finish_turn(&server, &mut events);
  let warned = events.iter().any(|e| {
    e["type"] == "notice"
      && e["text"]
        .as_str()
        .is_some_and(|t| t.contains("gpt-oss-120b does not see images"))
  });
  assert!(warned, "{events:#?}");
  let req = seen.lock().unwrap()[0].clone();
  let all = req["messages"].to_string();
  assert!(!all.contains("image_url"), "{all}");
  assert!(
    all.contains("left out: this model does not see images"),
    "{all}"
  );
  let bye = server.send("shutdown", json!({}));
  server.response(bye, &mut events);
  let _ = std::fs::remove_dir_all(&dir);
}

/// Puts a fresh `update-check.json` naming `version` into every place the
/// data folder can be under `home` (Linux, Windows, macOS), so the engine
/// reports it without asking GitHub.
fn cached_release(home: &Path, version: &str) {
  let now = chrono_like_now();
  let cache = json!({
    "checked_at": now,
    "etag": "\"test\"",
    "latest": {
      "version": version,
      "url": format!(
        "https://github.com/KRuskowski/chook/releases/tag/v{version}"
      ),
    },
  });
  for dir in [
    home.join("xdg-data"),
    home.join("appdata"),
    home.join("Library").join("Application Support"),
  ] {
    let dir = dir.join("chook");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("update-check.json"), cache.to_string()).unwrap();
  }
}

/// The current time as RFC 3339, without a date library.
fn chrono_like_now() -> String {
  let secs = std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .unwrap()
    .as_secs() as i64;
  let days = secs.div_euclid(86_400);
  let rest = secs.rem_euclid(86_400);
  // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
  let z = days + 719_468;
  let era = z.div_euclid(146_097);
  let doe = z.rem_euclid(146_097);
  let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
  let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
  let mp = (5 * doy + 2) / 153;
  let d = doy - (153 * mp + 2) / 5 + 1;
  let m = if mp < 10 { mp + 3 } else { mp - 9 };
  let y = yoe + era * 400 + i64::from(m <= 2);
  format!(
    "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
    rest / 3600,
    rest % 3600 / 60,
    rest % 60
  )
}

/// Initializes with `params`, then asks for the status; the events seen
/// until its answer, and the initialize result.
#[track_caller]
fn start_and_settle(server: &mut Server, params: Value) -> (Value, Vec<Value>) {
  let mut events = Vec::new();
  let init = server.send("initialize", params);
  let init = server.response(init, &mut events);
  let status = server.send("status", json!({}));
  server.response(status, &mut events);
  (init["result"].clone(), events)
}

fn update_events(events: &[Value]) -> Vec<&Value> {
  events
    .iter()
    .filter(|e| e["type"] == "update_available")
    .collect()
}

#[test]
fn a_client_that_asks_hears_of_a_newer_release() {
  let (url, _) = mock_provider();
  let dir = scratch("update-on");
  let project = dir.join("project");
  cached_release(&dir, "999.0.0");
  let mut server = Server::start(&dir, &project, &url);
  let (result, events) = start_and_settle(
    &mut server,
    json!({"protocol_version": 1, "list_models": false,
           "update_check": true}),
  );
  assert_eq!(result["capabilities"]["update_check"], true, "{result}");
  // The check runs in the background and may answer after the status:
  // read on until it does (`next` gives up after a while).
  let mut events = events;
  while update_events(&events).is_empty() {
    let msg = server.next();
    if msg["method"] == "event" {
      events.push(msg["params"].clone());
    }
  }
  // One more round trip: a second event would be there by now.
  let status = server.send("status", json!({}));
  server.response(status, &mut events);
  let updates = update_events(&events);
  assert_eq!(updates.len(), 1, "{events:#?}");
  assert_eq!(updates[0]["version"], "999.0.0");
  assert_eq!(updates[0]["current"], env!("CARGO_PKG_VERSION"));
  assert_eq!(
    updates[0]["url"],
    "https://github.com/KRuskowski/chook/releases/tag/v999.0.0"
  );
}

#[test]
fn no_release_news_unless_asked_for_and_switched_on() {
  let (url, _) = mock_provider();
  // Not asked for.
  let dir = scratch("update-not-asked");
  let project = dir.join("project");
  cached_release(&dir, "999.0.0");
  let mut server = Server::start(&dir, &project, &url);
  let (result, events) = start_and_settle(
    &mut server,
    json!({"protocol_version": 1, "list_models": false}),
  );
  assert_eq!(result["capabilities"]["update_check"], false, "{result}");
  assert!(update_events(&events).is_empty(), "{events:#?}");
  // Asked for, but switched off in the config file.
  let dir = scratch("update-off");
  let project = dir.join("project");
  cached_release(&dir, "999.0.0");
  std::fs::write(dir.join("config.toml"), "[updates]\ncheck = false\n")
    .unwrap();
  let mut server = Server::start(&dir, &project, &url);
  let (result, events) = start_and_settle(
    &mut server,
    json!({"protocol_version": 1, "list_models": false,
           "update_check": true}),
  );
  assert_eq!(result["capabilities"]["update_check"], false, "{result}");
  assert!(update_events(&events).is_empty(), "{events:#?}");
  // Not newer than this chook: nothing to say.
  let dir = scratch("update-same");
  let project = dir.join("project");
  cached_release(&dir, env!("CARGO_PKG_VERSION"));
  let mut server = Server::start(&dir, &project, &url);
  let (result, events) = start_and_settle(
    &mut server,
    json!({"protocol_version": 1, "list_models": false,
           "update_check": true}),
  );
  assert_eq!(result["capabilities"]["update_check"], true, "{result}");
  assert!(update_events(&events).is_empty(), "{events:#?}");
}

/// Starts `chook serve` in `project` as the desktop app does on Windows,
/// with chook's config folder being its data folder (`%APPDATA%\chook`,
/// under `appdata`), sends `initialize` and returns its result, or what
/// chook said when it stopped. `args` come after `serve --stdio`.
#[cfg(windows)]
fn locked_engine(
  project: &Path,
  appdata: &Path,
  args: &[&str],
  env: &[(&str, &str)],
) -> Result<Value, String> {
  locked_engine_in(project, Some(appdata), args, env)
}

/// [`locked_engine`]; with `appdata` `None` in the user's own folders, as
/// an installed chook runs: no `CHOOK_CONFIG` or `CHOOK_DATA_DIR`, so that
/// chook asks Windows where they are.
#[cfg(windows)]
fn locked_engine_in(
  project: &Path,
  appdata: Option<&Path>,
  args: &[&str],
  env: &[(&str, &str)],
) -> Result<Value, String> {
  let mut cmd = Command::new(env!("CARGO_BIN_EXE_chook"));
  cmd
    .args(["serve", "--stdio"])
    .args(args)
    // Tests never download the local model.
    .env_clear()
    .env("CHOOK_NO_MODEL_DOWNLOAD", "1")
    .current_dir(project)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
  // What Windows needs to set up an AppContainer for the user (its
  // profile, its folder); chook's own folders are set below.
  for var in [
    "PATH",
    "SYSTEMROOT",
    "WINDIR",
    "TEMP",
    "TMP",
    "USERPROFILE",
    "LOCALAPPDATA",
    "USERNAME",
    "USERDOMAIN",
    "COMPUTERNAME",
    "SYSTEMDRIVE",
    "PROGRAMDATA",
    "ALLUSERSPROFILE",
    "HOMEDRIVE",
    "HOMEPATH",
  ] {
    if let Some(v) = std::env::var_os(var) {
      cmd.env(var, v);
    }
  }
  match appdata {
    // The config folder is the data folder, as by default on Windows.
    Some(appdata) => {
      let data = appdata.join("chook");
      cmd
        .env("HOME", appdata.parent().unwrap_or(appdata))
        .env("APPDATA", appdata)
        .env("CHOOK_DATA_DIR", &data)
        .env("CHOOK_CONFIG", data.join("config.toml"));
    }
    None => {
      if let Some(v) = std::env::var_os("APPDATA") {
        cmd.env("APPDATA", v);
      }
    }
  }
  for (k, v) in env {
    cmd.env(k, v);
  }
  let mut child = cmd.spawn().expect("start chook serve");
  let mut stdin = child.stdin.take().unwrap();
  let stdout = child.stdout.take().unwrap();
  writeln!(
    stdin,
    "{}",
    json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
           "params": {"protocol_version": 1, "list_models": false}})
  )
  .unwrap();
  stdin.flush().unwrap();
  let mut line = String::new();
  let read = BufReader::new(stdout).read_line(&mut line).unwrap_or(0);
  if read == 0 {
    let _ = child.wait();
    let mut err = String::new();
    let _ = child.stderr.take().unwrap().read_to_string(&mut err);
    return Err(format!("the engine stopped: {err}"));
  }
  let _ = child.kill();
  let _ = child.wait();
  let answer: Value = serde_json::from_str(&line).unwrap();
  assert_eq!(answer["id"], 1, "{answer}");
  Ok(answer["result"].clone())
}

/// Windows' default: the config folder is the data folder
/// (`%APPDATA%\chook`), and without a config file the sandbox's warden
/// seals an empty one there. The sandboxed engine must start anyway, as
/// with no config file at all (it once failed with "cannot read
/// config.toml: Access is denied").
#[cfg(windows)]
#[test]
fn a_locked_engine_starts_without_a_config_file_in_the_data_folder() {
  let dir = scratch("no-config");
  let project = dir.join("project");
  let appdata = dir.join("appdata");
  std::fs::create_dir_all(&appdata).unwrap();
  // A provider elsewhere than on this computer, so the lock goes on (a
  // local one keeps the session out of the AppContainer); it is never
  // asked anything here.
  let result = locked_engine(
    &project,
    &appdata,
    &["--url", "https://provider.invalid/v1", "-m", "mock-a"],
    &[("CHOOK_API_KEY", "sk-test")],
  )
  .unwrap();
  assert!(result.is_object(), "{result}");
  assert_eq!(result["sandbox"]["locked"], true, "{result}");
  // The warden sealed an empty config file in place of the missing one.
  assert!(appdata.join("chook").join("config.toml").exists());
  let _ = std::fs::remove_dir_all(&dir);
}

/// A provider set up the way the desktop app's Settings and `chook
/// --login` do it: a section with its address, the key in chook's key
/// store, no `default`. The warden finds the key; the sandboxed engine
/// cannot read the key store, and once chose again by itself and found
/// no provider at all ("no provider is set up", chook 0.2.9 on Windows).
/// It must use the warden's provider and the key the warden handed over.
#[cfg(windows)]
#[test]
fn a_locked_engine_uses_the_provider_whose_key_only_the_warden_can_read() {
  let dir = scratch("stored-key");
  let project = dir.join("project");
  let appdata = dir.join("appdata");
  let data = appdata.join("chook");
  std::fs::create_dir_all(data.join("keys")).unwrap();
  // The key store's file, where `chook --login` keeps a key when the
  // Credential Manager is out of reach; in the sandbox, both are.
  std::fs::write(
    data.join("config.toml"),
    "key_store = \"file\"\n\n[providers.work]\n\
     url = \"https://provider.invalid/v1\"\nmodel = \"mock-a\"\n",
  )
  .unwrap();
  std::fs::write(data.join("keys").join("work"), "sk-stored\n").unwrap();
  let result = locked_engine(&project, &appdata, &[], &[]).unwrap();
  assert_eq!(result["sandbox"]["locked"], true, "{result}");
  assert_eq!(result["status"]["provider"], "work", "{result}");
  assert_eq!(result["status"]["model"], "mock-a", "{result}");
  let _ = std::fs::remove_dir_all(&dir);
}

/// The same, with chook's folders where an installed chook has them: no
/// `CHOOK_CONFIG` or `CHOOK_DATA_DIR`, so that both chook and its
/// sandboxed copy ask Windows for the AppData folder. On a user's
/// computer the sandboxed copy got no answer, read no config file and
/// said "no provider is set up (this system has no config folder)". It
/// must use the folders the warden found. Only on CI: it writes to the
/// user's own `%APPDATA%\chook`.
#[cfg(windows)]
#[test]
fn a_locked_engine_finds_the_config_in_the_users_own_appdata() {
  if std::env::var_os("GITHUB_ACTIONS").is_none() {
    eprintln!("skipped: writes to %APPDATA%\\chook; runs on CI only");
    return;
  }
  let appdata = PathBuf::from(std::env::var_os("APPDATA").unwrap());
  let data = appdata.join("chook");
  assert!(
    !data.join("config.toml").exists(),
    "{} already has a config file",
    data.display()
  );
  let dir = scratch("own-appdata");
  let project = dir.join("project");
  std::fs::create_dir_all(data.join("keys")).unwrap();
  std::fs::write(
    data.join("config.toml"),
    "key_store = \"file\"\n\n[providers.work]\n\
     url = \"https://provider.invalid/v1\"\nmodel = \"mock-a\"\n",
  )
  .unwrap();
  std::fs::write(data.join("keys").join("work"), "sk-stored\n").unwrap();
  let result = locked_engine_in(&project, None, &[], &[]);
  let _ = std::fs::remove_dir_all(&data);
  let _ = std::fs::remove_dir_all(&dir);
  let result = result.unwrap();
  assert_eq!(result["sandbox"]["locked"], true, "{result}");
  assert_eq!(result["status"]["provider"], "work", "{result}");
  assert_eq!(result["status"]["model"], "mock-a", "{result}");
}
