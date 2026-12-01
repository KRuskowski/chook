//! The model's commands through `chook serve --stdio`, as the desktop app
//! sees them: a `run_command` call reported as `command_started`,
//! `command_output` and `command_finished` events, and `commands/list`,
//! `commands/output` and `commands/stop`, each checked against its JSON
//! Schema in docs/protocol/. The command runs in the runner's sandbox.
//!
//! Everything runs against a scripted OpenAI-compatible server on a local
//! port, with a throw-away home, config and data folder.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// How long a step may take, and chook may stay silent meanwhile. A turn
/// or a helper starts slowly on a busy machine or a slow disk (helpers
/// create their memory layers first), so this only stops a test that
/// hangs; chook ending fails at once.
const LIMIT: Duration = Duration::from_secs(600);

// A scripted provider.

/// Picks the streamed `delta`s answering a chat request's body.
type Router = Arc<dyn Fn(&Value) -> Vec<Value> + Send + Sync>;

/// A mock provider; returns its URL and the request bodies it got.
fn provider(
  router: impl Fn(&Value) -> Vec<Value> + Send + Sync + 'static,
) -> (String, Arc<Mutex<Vec<Value>>>) {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let url = format!("http://{}/v1", listener.local_addr().unwrap());
  let seen = Arc::new(Mutex::new(Vec::new()));
  let log = Arc::clone(&seen);
  let router: Router = Arc::new(router);
  thread::spawn(move || {
    for stream in listener.incoming().flatten() {
      let log = Arc::clone(&log);
      let router = Arc::clone(&router);
      thread::spawn(move || answer(stream, &log, &router));
    }
  });
  (url, seen)
}

fn answer(mut stream: TcpStream, log: &Mutex<Vec<Value>>, router: &Router) {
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
  log.lock().unwrap().push(req.clone());
  let deltas = router(&req);
  let _ = write!(
    stream,
    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
     Connection: close\r\n\r\n"
  );
  for d in deltas {
    let chunk = json!({"choices": [{"index": 0, "delta": d}]});
    let _ = write!(stream, "data: {chunk}\n\n");
  }
  let _ = write!(
    stream,
    "data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":3,\
     \"completion_tokens\":4}}}}\n\ndata: [DONE]\n\n"
  );
}

fn text(t: &str) -> Vec<Value> {
  vec![json!({"content": t})]
}

// The server.

struct Server {
  child: Child,
  stdin: Option<ChildStdin>,
  lines: Receiver<Value>,
  /// What [`Server::ok`] read on the way to its response, for the next
  /// reads: an event the request caused may come before its response.
  backlog: std::cell::RefCell<std::collections::VecDeque<Value>>,
  /// What chook wrote to stderr, for the message when it stops.
  stderr: Arc<Mutex<String>>,
  next_id: i64,
}

impl Server {
  fn start(home: &Path, project: &Path, url: &str, extra: &[&str]) -> Server {
    Server::start_env(home, project, url, extra, &[])
  }

  /// [`Server::start`] with more environment variables.
  fn start_env(
    home: &Path,
    project: &Path,
    url: &str,
    extra: &[&str],
    vars: &[(&str, &str)],
  ) -> Server {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chook"));
    cmd
      .args(["serve", "--stdio", "--url", url, "-m", "m"])
      .args(extra)
      // Tests never download the local model.
      .env_clear()
      .env("CHOOK_NO_MODEL_DOWNLOAD", "1")
      .current_dir(project)
      .stdin(Stdio::piped())
      .stdout(Stdio::piped())
      .stderr(Stdio::piped());
    for var in ["PATH", "SYSTEMROOT", "WINDIR", "TEMP", "TMP"] {
      if let Some(v) = std::env::var_os(var) {
        cmd.env(var, v);
      }
    }
    // What every Windows program has and the AppContainer needs to start
    // (the profile folders are the test's own, below).
    #[cfg(windows)]
    for var in [
      "SystemDrive",
      "ComSpec",
      "PATHEXT",
      "OS",
      "PROCESSOR_ARCHITECTURE",
      "NUMBER_OF_PROCESSORS",
      "LOCALAPPDATA",
      "HOMEDRIVE",
      "HOMEPATH",
      "USERNAME",
      "USERDOMAIN",
      "COMPUTERNAME",
      "ProgramData",
      "ProgramFiles",
      "ProgramFiles(x86)",
      "CommonProgramFiles",
    ] {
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
      .env("CHOOK_DATA_DIR", home.join("data"))
      .env("CHOOK_CONFIG", home.join("config.toml"))
      .env("CHOOK_API_KEY", "sk-test");
    for (k, v) in vars {
      cmd.env(k, v);
    }
    let mut child = cmd.spawn().expect("start chook serve");
    let stdout = child.stdout.take().unwrap();
    let stderr = Arc::new(Mutex::new(String::new()));
    let mut err = child.stderr.take().unwrap();
    let into = Arc::clone(&stderr);
    thread::spawn(move || {
      let mut buf = [0u8; 4096];
      while let Ok(n) = err.read(&mut buf) {
        if n == 0 {
          break;
        }
        let text = String::from_utf8_lossy(&buf[..n]).to_string();
        into.lock().unwrap().push_str(&text);
      }
    });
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
    let mut server = Server {
      stdin: child.stdin.take(),
      child,
      lines: rx,
      backlog: Default::default(),
      stderr,
      next_id: 1,
    };
    let init = server.call(
      "initialize",
      json!({"protocol_version": 1, "client_name": "commands test"}),
      &mut Vec::new(),
    );
    assert!(init.get("result").is_some(), "{init}");
    server
  }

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

  fn next(&mut self) -> Value {
    if let Some(v) = self.backlog.borrow_mut().pop_front() {
      return v;
    }
    match self.lines.recv_timeout(LIMIT) {
      Ok(v) => v,
      Err(RecvTimeoutError::Timeout) => panic!("no message for {LIMIT:?}"),
      Err(RecvTimeoutError::Disconnected) => {
        // How it ended and what it said, so that a failure elsewhere (CI)
        // explains itself.
        let deadline = Instant::now() + Duration::from_secs(5);
        let status = loop {
          match self.child.try_wait() {
            Ok(Some(status)) => break format!("{status}"),
            _ if Instant::now() >= deadline => break "still running".into(),
            _ => thread::sleep(Duration::from_millis(50)),
          }
        };
        // Its last lines may still be on their way to the reader.
        thread::sleep(Duration::from_millis(200));
        let stderr = self.stderr.lock().unwrap().clone();
        panic!("chook serve stopped ({status}); its stderr:\n{stderr}")
      }
    }
  }

  /// Sends a request and reads until its response; events on the way go
  /// to `events`.
  fn call(
    &mut self,
    method: &str,
    params: Value,
    events: &mut Vec<Value>,
  ) -> Value {
    let id = self.send(method, params);
    let deadline = Instant::now() + LIMIT;
    loop {
      assert!(Instant::now() < deadline, "no response to {method}");
      let msg = self.next();
      if msg["id"] == id {
        return msg;
      }
      if msg["method"] == "event" {
        events.push(msg["params"].clone());
      }
    }
  }

  /// Sends a request and reads until its response, expecting a result.
  /// What comes on the way is read again by the next reads.
  fn ok(&mut self, method: &str, params: Value) -> Value {
    let mut passed: Vec<Value> = self.backlog.get_mut().drain(..).collect();
    let id = self.send(method, params);
    let deadline = Instant::now() + LIMIT;
    let reply = loop {
      assert!(Instant::now() < deadline, "no response to {method}");
      let msg = self.next();
      if msg["id"] == id {
        break msg;
      }
      passed.push(msg);
    };
    self.backlog.get_mut().extend(passed);
    assert!(reply["error"].is_null(), "{method}: {reply}");
    reply["result"].clone()
  }
}

impl Drop for Server {
  fn drop(&mut self) {
    // Never panics: it may run while a failed test unwinds, and a panic
    // then aborts the whole test binary (on Windows with 0xc0000409,
    // STATUS_STACK_BUFFER_OVERRUN) before any test's output is shown.
    if let Some(mut stdin) = self.stdin.take() {
      let msg = json!({"jsonrpc": "2.0", "id": 0, "method": "shutdown"});
      let _ = writeln!(stdin, "{msg}").and_then(|()| stdin.flush());
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
      if !matches!(self.child.try_wait(), Ok(None)) {
        return;
      }
      thread::sleep(Duration::from_millis(50));
    }
    // Only our own child, and only if it is still there.
    let _ = self.child.kill();
    let _ = self.child.wait();
  }
}

// JSON Schema: the subset schemars writes, strict about unknown fields so
// that the documented schema and the server cannot drift apart.

fn schema(name: &str) -> Value {
  let path = Path::new(env!("CARGO_MANIFEST_DIR"))
    .join("../../docs/protocol")
    .join(name);
  let text = std::fs::read_to_string(&path)
    .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
  serde_json::from_str(&text).unwrap()
}

fn type_fits(t: &str, v: &Value) -> bool {
  match t {
    "string" => v.is_string(),
    "integer" => v.is_i64() || v.is_u64(),
    "number" => v.is_number(),
    "boolean" => v.is_boolean(),
    "object" => v.is_object(),
    "array" => v.is_array(),
    "null" => v.is_null(),
    _ => false,
  }
}

fn check(s: &Value, root: &Value, v: &Value, at: &str) -> Result<(), String> {
  if s == &Value::Bool(true) {
    return Ok(());
  }
  if let Some(r) = s.get("$ref").and_then(Value::as_str) {
    let name = r
      .strip_prefix("#/$defs/")
      .ok_or_else(|| format!("{at}: unsupported $ref {r}"))?;
    return check(&root["$defs"][name], root, v, at);
  }
  for (key, need_one) in [("oneOf", true), ("anyOf", false)] {
    if let Some(list) = s.get(key).and_then(Value::as_array) {
      let fits = list
        .iter()
        .filter(|alt| check(alt, root, v, at).is_ok())
        .count();
      if fits == 0 || (need_one && fits > 1) {
        return Err(format!("{at}: {v} fits {fits} of the {key} schemas"));
      }
    }
  }
  if let Some(list) = s.get("allOf").and_then(Value::as_array) {
    for alt in list {
      check(alt, root, v, at)?;
    }
  }
  if let Some(c) = s.get("const")
    && c != v
  {
    return Err(format!("{at}: {v} is not {c}"));
  }
  if let Some(e) = s.get("enum").and_then(Value::as_array)
    && !e.contains(v)
  {
    return Err(format!("{at}: {v} is not one of {e:?}"));
  }
  if let Some(t) = s.get("type") {
    let types: Vec<&str> = match t {
      Value::String(one) => vec![one.as_str()],
      Value::Array(many) => many.iter().filter_map(Value::as_str).collect(),
      _ => Vec::new(),
    };
    if !types.iter().any(|t| type_fits(t, v)) {
      return Err(format!("{at}: {v} is not of type {t}"));
    }
  }
  if let (Some(min), Some(n)) =
    (s.get("minimum").and_then(Value::as_f64), v.as_f64())
    && n < min
  {
    return Err(format!("{at}: {n} is below {min}"));
  }
  if let (Some(max), Some(n)) =
    (s.get("maximum").and_then(Value::as_f64), v.as_f64())
    && n > max
  {
    return Err(format!("{at}: {n} is above {max}"));
  }
  if let Some(obj) = v.as_object()
    && (s.get("properties").is_some() || s.get("required").is_some())
  {
    let props = s.get("properties").and_then(Value::as_object);
    for r in s
      .get("required")
      .and_then(Value::as_array)
      .into_iter()
      .flatten()
    {
      let r = r.as_str().unwrap_or("");
      if !obj.contains_key(r) {
        return Err(format!("{at}: `{r}` is missing"));
      }
    }
    for (k, value) in obj {
      match props.and_then(|p| p.get(k)) {
        Some(sub) => check(sub, root, value, &format!("{at}.{k}"))?,
        None => return Err(format!("{at}: `{k}` is not in the schema")),
      }
    }
  }
  if let (Some(items), Some(list)) = (s.get("items"), v.as_array()) {
    for (i, item) in list.iter().enumerate() {
      check(items, root, item, &format!("{at}[{i}]"))?;
    }
  }
  Ok(())
}

/// Checks `v` against docs/protocol/`name`.
fn fits(name: &str, v: &Value) {
  let s = schema(name);
  if let Err(e) = check(&s, &s, v, "$") {
    panic!("{name}: {e}\nvalue: {v:#}");
  }
}

fn error_code(reply: &Value) -> i64 {
  reply["error"]["code"].as_i64().unwrap_or(0)
}

/// The provider: a `run_command` call first, then an answer. No space
/// before `&&`: cmd.exe would echo it.
fn router(req: &Value) -> Vec<Value> {
  let answered = req["messages"]
    .as_array()
    .is_some_and(|m| m.iter().any(|m| m["role"] == "tool"));
  if answered {
    return text("done");
  }
  vec![json!({"tool_calls": [{"index": 0, "id": "c1", "function": {
    "name": "run_command",
    "arguments": "{\"command\":\"echo hi-from-serve&& echo two\"}"}}]})]
}

#[test]
fn commands_are_reported_listed_and_read() {
  let home = tempfile::tempdir().unwrap();
  let project = home.path().join("app");
  std::fs::create_dir_all(&project).unwrap();
  let (url, _seen) = provider(router);
  let mut server =
    Server::start(home.path(), &project, &url, &["--allow", "run:echo*"]);
  server.ok("turn/send", json!({"text": "run it"}));
  let mut events = Vec::new();
  let mut asked = 0;
  let deadline = Instant::now() + LIMIT;
  loop {
    assert!(Instant::now() < deadline, "the turn never finished");
    let msg = server.next();
    if msg["method"] != "event" {
      continue;
    }
    let event = msg["params"].clone();
    // On Windows a provider on this computer keeps the session out of its
    // AppContainer, and then commands are not confined either: each one
    // asks, whatever the rules say.
    if event["type"] == "approval_requested" {
      assert!(cfg!(windows), "unexpected approval request {event}");
      server.send(
        "approval/answer",
        json!({"id": event["id"], "decision": "yes"}),
      );
      asked += 1;
      continue;
    }
    let done = event["type"] == "turn_finished";
    events.push(event);
    if done {
      break;
    }
  }
  assert_eq!(asked, usize::from(cfg!(windows)), "{events:#?}");
  let of = |t: &str| -> Vec<&Value> {
    events.iter().filter(|e| e["type"] == t).collect()
  };
  let started = of("command_started");
  assert_eq!(started.len(), 1, "{events:#?}");
  assert_eq!(started[0]["command"], "echo hi-from-serve&& echo two");
  assert_eq!(started[0]["cwd"], ".");
  assert!(started[0]["tool_id"].is_string(), "{:#}", started[0]);
  let output: String = of("command_output")
    .iter()
    .map(|e| e["text"].as_str().unwrap().to_string())
    .collect();
  assert_eq!(output, "hi-from-serve\ntwo\n");
  let finished = of("command_finished");
  assert_eq!(finished.len(), 1);
  assert_eq!(finished[0]["exit_code"], 0);
  assert_eq!(finished[0]["output_lines"], 2);
  for e in events
    .iter()
    .filter(|e| e["type"].as_str().unwrap_or("").starts_with("command_"))
  {
    fits("event.json", e);
  }
  // The command's events come before its tool line's end.
  let at = |t: &str| events.iter().position(|e| e["type"] == t).unwrap();
  assert!(at("command_finished") < at("tool_finished"), "{events:#?}");

  let list = server.ok("commands/list", json!({}));
  fits("command-list.json", &list);
  assert_eq!(list["commands"][0]["id"], 1);
  assert_eq!(list["commands"][0]["state"], "exit 0");
  assert_eq!(list["commands"][0]["running"], false);
  let out = server.ok("commands/output", json!({"id": 1}));
  fits("command-output.json", &out);
  assert_eq!(out["text"], "hi-from-serve\ntwo\n");
  assert_eq!(out["end"], 18);
  let out = server.ok("commands/output", json!({"id": 1, "since": 14}));
  assert_eq!(out["text"], "two\n");
  let reply = server.call("commands/stop", json!({"id": 99}), &mut Vec::new());
  assert_eq!(error_code(&reply), -32000, "{reply}");
  let reply =
    server.call("commands/output", json!({"id": "x"}), &mut Vec::new());
  assert_eq!(error_code(&reply), -32602, "{reply}");
}

/// Without the sandbox (`--no-lockdown` here; on Windows also a provider on
/// this computer) every command asks, whatever the mode and the rules. The
/// question says so and offers only what can hold: no `session`, no
/// `permanent`. A client that sends one anyway is refused, the question
/// keeps waiting, and nothing is written to the config.
#[test]
fn an_unconfined_command_offers_only_yes_this_once() {
  let home = tempfile::tempdir().unwrap();
  let project = home.path().join("app");
  std::fs::create_dir_all(&project).unwrap();
  let (url, _seen) = provider(router);
  let flags = ["--no-lockdown", "--yes", "--allow", "run:echo*"];
  let mut server = Server::start(home.path(), &project, &url, &flags);
  server.ok("turn/send", json!({"text": "run it"}));
  let mut events = Vec::new();
  let asked = loop {
    let msg = server.next();
    if msg["method"] != "event" {
      continue;
    }
    let event = msg["params"].clone();
    assert_ne!(event["type"], "turn_finished", "{events:#?}");
    if event["type"] == "approval_requested" {
      break event;
    }
    events.push(event);
  };
  // The event's variant refers to `ApprovalRequest` next to its `type`,
  // which `check` does not combine: the request on its own.
  let mut request = asked.clone();
  request.as_object_mut().unwrap().remove("type");
  let s = schema("event.json");
  if let Err(e) = check(&s["$defs"]["ApprovalRequest"], &s, &request, "$") {
    panic!("ApprovalRequest: {e}\nvalue: {request:#}");
  }
  assert_eq!(asked["class"], "run", "{asked:#}");
  assert_eq!(asked["unconfined"], true, "{asked:#}");
  assert_eq!(
    asked["answers"],
    json!(["yes", "no", "decline", "quit"]),
    "{asked:#}"
  );
  assert!(asked["permanent_rule"].is_null(), "{asked:#}");
  assert!(asked["session_rule"].is_null(), "{asked:#}");
  let summary = asked["summary"].as_str().unwrap();
  assert!(
    summary.contains("runs without the sandbox: chook asks for every such"),
    "{summary}"
  );
  let id = asked["id"].clone();
  for decision in ["permanent", "p", "session"] {
    let reply = server.call(
      "approval/answer",
      json!({"id": id, "decision": decision}),
      &mut events,
    );
    assert_eq!(error_code(&reply), -32000, "{decision}: {reply}");
    let message = reply["error"]["message"].as_str().unwrap();
    assert!(
      message.contains("runs without the sandbox"),
      "{decision}: {message}"
    );
  }
  // Still waiting: a yes runs it.
  server.ok("approval/answer", json!({"id": id, "decision": "yes"}));
  loop {
    let msg = server.next();
    if msg["method"] != "event" {
      continue;
    }
    let event = msg["params"].clone();
    assert_ne!(event["type"], "approval_requested", "{event:#}");
    let done = event["type"] == "turn_finished";
    events.push(event);
    if done {
      break;
    }
  }
  let finished: Vec<&Value> = events
    .iter()
    .filter(|e| e["type"] == "command_finished")
    .collect();
  assert_eq!(finished.len(), 1, "{events:#?}");
  assert_eq!(finished[0]["exit_code"], 0, "{:#}", finished[0]);
  let config = std::fs::read_to_string(home.path().join("config.toml"))
    .unwrap_or_default();
  assert!(!config.contains("run:"), "{config}");
}

/// Windows cannot keep a repository's `.git` read only for confined
/// commands: the startup line (`commands/list`'s `sandbox`, the same text)
/// says so, and only where there is a `.git`.
#[cfg(windows)]
#[test]
fn windows_says_that_git_is_not_protected() {
  let home = tempfile::tempdir().unwrap();
  // Not on this computer, or the session (and with it the commands) would
  // not be confined (see above). Never reached: this test sends no turn.
  // 192.0.2.0/24 is for documentation only (RFC 5737).
  let url = "http://192.0.2.1:9/v1";
  // The line, and the session's status for the message when it fails.
  let line = |project: &Path| -> (String, Value) {
    let mut server = Server::start(home.path(), project, url, &[]);
    let list = server.ok("commands/list", json!({}));
    fits("command-list.json", &list);
    let line = list["sandbox"].as_str().expect("commands are there");
    (line.to_string(), server.ok("status", json!({})))
  };
  let plain = home.path().join("plain");
  std::fs::create_dir_all(&plain).unwrap();
  let (without, status) = line(&plain);
  assert!(
    without.starts_with("commands: AppContainer chook.run."),
    "{without}\n{status:#}"
  );
  assert!(!without.contains(".git"), "{without}");
  let repo = home.path().join("repo");
  std::fs::create_dir_all(repo.join(".git")).unwrap();
  let (with, status) = line(&repo);
  assert!(
    with.contains(".git is not protected: Windows cannot make it read only"),
    "{with}\n{status:#}"
  );
}

// A command that fails without the network: chook asks whether to run it
// again with the network (Linux, where each command gets its own).

/// The provider's port, which `network = "provider"` opens for commands
/// (HTTPS, DNS and the session's own ports): a command reaching it stands
/// for one reaching a server on the internet.
#[cfg(target_os = "linux")]
fn network_router(
  url: Arc<Mutex<String>>,
  calls: usize,
) -> impl Fn(&Value) -> Vec<Value> + Send + Sync + 'static {
  move |req: &Value| {
    let answered = req["messages"]
      .as_array()
      .map_or(0, |m| m.iter().filter(|m| m["role"] == "tool").count());
    if answered >= calls {
      return text("done");
    }
    let base = url.lock().unwrap().trim_end_matches("/v1").to_string();
    let command = format!("git ls-remote {base}/r.git");
    let args = json!({ "command": command }).to_string();
    vec![
      json!({"tool_calls": [{"index": 0, "id": format!("c{answered}"),
      "function": {"name": "run_command", "arguments": args}}]}),
    ]
  }
}

/// Runs one turn with the network off, answering each network question
/// with `decision`. Returns the events, the questions and the provider's
/// requests.
#[cfg(target_os = "linux")]
fn network_turn(
  home: &Path,
  decision: &str,
  calls: usize,
) -> (Vec<Value>, Vec<Value>, Vec<Value>) {
  network_turn_with(home, decision, calls, &["--allow", "run:git*"], None)
}

/// [`network_turn`] with these flags, and the project's
/// `.chook/config.toml` when given.
#[cfg(target_os = "linux")]
fn network_turn_with(
  home: &Path,
  decision: &str,
  calls: usize,
  flags: &[&str],
  project_config: Option<&str>,
) -> (Vec<Value>, Vec<Value>, Vec<Value>) {
  let project = home.join("app");
  std::fs::create_dir_all(&project).unwrap();
  std::fs::write(
    home.join("config.toml"),
    "[run]\nnetwork = \"none\"\nnetwork_commands = []\n",
  )
  .unwrap();
  if let Some(config) = project_config {
    std::fs::create_dir_all(project.join(".chook")).unwrap();
    std::fs::write(project.join(".chook/config.toml"), config).unwrap();
  }
  let shared = Arc::new(Mutex::new(String::new()));
  let (url, seen) = provider(network_router(Arc::clone(&shared), calls));
  *shared.lock().unwrap() = url.clone();
  let mut server = Server::start(home, &project, &url, flags);
  server.ok("turn/send", json!({"text": "list the remote"}));
  let mut events = Vec::new();
  let mut asked = Vec::new();
  let deadline = Instant::now() + LIMIT;
  loop {
    assert!(Instant::now() < deadline, "the turn never finished");
    let msg = server.next();
    if msg["method"] != "event" {
      continue;
    }
    let event = msg["params"].clone();
    if event["type"] == "approval_requested" {
      asked.push(event.clone());
      server.send(
        "approval/answer",
        json!({"id": event["id"], "decision": decision}),
      );
      continue;
    }
    let done = event["type"] == "turn_finished";
    events.push(event);
    if done {
      break;
    }
  }
  let requests = seen.lock().unwrap().clone();
  (events, asked, requests)
}

/// What the commands printed, one text per command.
#[cfg(target_os = "linux")]
fn outputs(events: &[Value]) -> Vec<String> {
  let ids: Vec<i64> = events
    .iter()
    .filter(|e| e["type"] == "command_started")
    .map(|e| e["id"].as_i64().unwrap())
    .collect();
  ids
    .iter()
    .map(|id| {
      events
        .iter()
        .filter(|e| e["type"] == "command_output" && e["id"] == *id)
        .map(|e| e["text"].as_str().unwrap_or("").to_string())
        .collect()
    })
    .collect()
}

/// The tool results the model got.
#[cfg(target_os = "linux")]
fn tool_results(requests: &[Value]) -> Vec<String> {
  requests
    .last()
    .and_then(|r| r["messages"].as_array())
    .map(|m| {
      m.iter()
        .filter(|m| m["role"] == "tool")
        .map(|m| m["content"].as_str().unwrap_or("").to_string())
        .collect()
    })
    .unwrap_or_default()
}

#[cfg(target_os = "linux")]
fn offline(out: &str) -> bool {
  let lower = out.to_ascii_lowercase();
  lower.contains("failed to connect") || lower.contains("couldn't connect")
}

#[cfg(target_os = "linux")]
#[test]
fn a_command_that_needs_the_network_asks_and_runs_again_once() {
  let home = tempfile::tempdir().unwrap();
  let (events, asked, requests) = network_turn(home.path(), "yes", 1);
  assert_eq!(asked.len(), 1, "{asked:#?}");
  let q = &asked[0];
  assert_eq!(q["class"], "run");
  assert!(q["summary"].as_str().unwrap().contains("needs"), "{q:#}");
  let answers: Vec<&str> = q["answers"]
    .as_array()
    .unwrap()
    .iter()
    .map(|a| a.as_str().unwrap())
    .collect();
  assert_eq!(answers, ["yes", "session", "permanent", "no", "quit"]);
  assert!(
    q["permanent_rule"]
      .as_str()
      .unwrap()
      .contains("\"git ls-remote*\""),
    "{q:#}"
  );
  let out = outputs(&events);
  assert_eq!(out.len(), 2, "{out:#?}");
  assert!(offline(&out[0]), "the first run was online: {}", out[0]);
  assert!(!offline(&out[1]), "the second run was offline: {}", out[1]);
  let results = tool_results(&requests);
  assert!(results[0].contains("ran again"), "{results:#?}");
  // Once: nothing written.
  let config = std::fs::read_to_string(home.path().join("config.toml"));
  assert_eq!(
    config.unwrap(),
    "[run]\nnetwork = \"none\"\nnetwork_commands = []\n"
  );
}

#[cfg(target_os = "linux")]
#[test]
fn in_yolo_a_command_that_needs_the_network_runs_again_without_asking() {
  let home = tempfile::tempdir().unwrap();
  let flags = ["--mode", "yolo"];
  let (events, asked, requests) =
    network_turn_with(home.path(), "no", 1, &flags, None);
  assert!(asked.is_empty(), "yolo asks nothing: {asked:#?}");
  let out = outputs(&events);
  assert_eq!(out.len(), 2, "{out:#?}");
  assert!(offline(&out[0]), "the first run was online: {}", out[0]);
  assert!(!offline(&out[1]), "the second run was offline: {}", out[1]);
  let results = tool_results(&requests);
  assert!(
    results[0].contains("In yolo mode chook ran it again"),
    "{results:#?}"
  );
  let said = events.iter().any(|e| {
    e["type"] == "notice"
      && e["text"].as_str().is_some_and(|t| {
        t.contains("ran it again with network: TCP only to ports")
          && t.contains("without asking (yolo mode)")
      })
  });
  assert!(said, "{events:#?}");
  // The user's config stays as it was.
  let config = std::fs::read_to_string(home.path().join("config.toml"));
  assert_eq!(
    config.unwrap(),
    "[run]\nnetwork = \"none\"\nnetwork_commands = []\n"
  );
}

#[cfg(target_os = "linux")]
#[test]
fn in_yolo_a_project_that_keeps_commands_offline_is_not_overruled() {
  let home = tempfile::tempdir().unwrap();
  let flags = ["--mode", "yolo"];
  let project = "[run]\nnetwork = \"none\"\n";
  let (events, asked, requests) =
    network_turn_with(home.path(), "no", 1, &flags, Some(project));
  assert!(asked.is_empty(), "{asked:#?}");
  let out = outputs(&events);
  assert_eq!(out.len(), 1, "{out:#?}");
  assert!(offline(&out[0]), "{}", out[0]);
  let results = tool_results(&requests);
  assert!(
    results[0].contains("a project's file can only tighten"),
    "{results:#?}"
  );
}

#[cfg(target_os = "linux")]
#[test]
fn the_network_for_a_command_holds_for_the_session() {
  let home = tempfile::tempdir().unwrap();
  // The model runs the command twice: the second time it has the
  // network at once.
  let (events, asked, _) = network_turn(home.path(), "session", 2);
  assert_eq!(asked.len(), 1, "{asked:#?}");
  let out = outputs(&events);
  assert_eq!(out.len(), 3, "{out:#?}");
  assert!(offline(&out[0]) && !offline(&out[1]) && !offline(&out[2]));
  let config = std::fs::read_to_string(home.path().join("config.toml"));
  assert!(!config.unwrap().contains("ls-remote"));
}

#[cfg(target_os = "linux")]
#[test]
fn the_network_for_a_command_can_be_kept_in_the_config() {
  let home = tempfile::tempdir().unwrap();
  let (events, asked, _) = network_turn(home.path(), "permanent", 1);
  assert_eq!(asked.len(), 1, "{asked:#?}");
  assert_eq!(outputs(&events).len(), 2);
  let config =
    std::fs::read_to_string(home.path().join("config.toml")).unwrap();
  assert!(
    config.contains("network_commands = [\"git ls-remote*\"]"),
    "{config}"
  );
  // The next session gives it the network without asking.
  let (events, asked, _) = {
    let project = home.path().join("app");
    let shared = Arc::new(Mutex::new(String::new()));
    let (url, seen) = provider(network_router(Arc::clone(&shared), 1));
    *shared.lock().unwrap() = url.clone();
    let mut server =
      Server::start(home.path(), &project, &url, &["--allow", "run:git*"]);
    server.ok("turn/send", json!({"text": "again"}));
    let mut events = Vec::new();
    let mut asked = Vec::new();
    loop {
      let msg = server.next();
      if msg["method"] != "event" {
        continue;
      }
      let event = msg["params"].clone();
      if event["type"] == "approval_requested" {
        asked.push(event.clone());
        server.send(
          "approval/answer",
          json!({"id": event["id"], "decision": "no"}),
        );
        continue;
      }
      let done = event["type"] == "turn_finished";
      events.push(event);
      if done {
        break;
      }
    }
    let requests = seen.lock().unwrap().clone();
    (events, asked, requests)
  };
  assert!(asked.is_empty(), "{asked:#?}");
  let out = outputs(&events);
  assert_eq!(out.len(), 1);
  assert!(!offline(&out[0]), "{}", out[0]);
}

#[cfg(target_os = "linux")]
#[test]
fn a_no_keeps_the_command_offline() {
  let home = tempfile::tempdir().unwrap();
  let (events, asked, requests) = network_turn(home.path(), "no", 1);
  assert_eq!(asked.len(), 1);
  assert_eq!(outputs(&events).len(), 1);
  let results = tool_results(&requests);
  assert!(results[0].contains("did not allow"), "{results:#?}");
}

/// Without anyone to ask (a script, no terminal), a command that needs
/// the network stays offline and the model is told why.
#[cfg(target_os = "linux")]
#[test]
fn without_anyone_to_ask_the_network_stays_off() {
  use std::os::unix::process::CommandExt;
  let home = tempfile::tempdir().unwrap();
  let project = home.path().join("app");
  std::fs::create_dir_all(&project).unwrap();
  std::fs::write(
    home.path().join("config.toml"),
    "[run]\nnetwork = \"none\"\nnetwork_commands = []\n",
  )
  .unwrap();
  let shared = Arc::new(Mutex::new(String::new()));
  let (url, seen) = provider(network_router(Arc::clone(&shared), 1));
  *shared.lock().unwrap() = url.clone();
  let h = home.path();
  let mut cmd = Command::new(env!("CARGO_BIN_EXE_chook"));
  cmd
    .args(["--url", &url, "-m", "m", "--allow", "run:git*", "-q", "go"])
    .env_clear()
    .env("CHOOK_NO_MODEL_DOWNLOAD", "1")
    .env("PATH", std::env::var_os("PATH").unwrap_or_default())
    .env("HOME", h)
    .env("XDG_CONFIG_HOME", h.join("xdg-config"))
    .env("XDG_DATA_HOME", h.join("xdg-data"))
    .env("CHOOK_DATA_DIR", h.join("data"))
    .env("CHOOK_CONFIG", h.join("config.toml"))
    .env("CHOOK_API_KEY", "sk-test")
    .env("NO_COLOR", "1")
    .current_dir(&project)
    .stdin(Stdio::null());
  // SAFETY: setsid is async-signal-safe: no terminal to ask on.
  unsafe {
    cmd.pre_exec(|| {
      libc::setsid();
      Ok(())
    });
  }
  let out = cmd.output().expect("run chook");
  let requests = seen.lock().unwrap().clone();
  let results = tool_results(&requests);
  assert_eq!(results.len(), 1, "{results:#?}\n{out:?}");
  assert!(offline(&results[0]), "{}", results[0]);
  assert!(
    results[0].contains("nobody could be asked"),
    "{}",
    results[0]
  );
}

/// `path` by its abbreviated Windows name (an "8.3" name such as
/// `RUNNER~1`); None where the volume gives none.
#[cfg(windows)]
fn short_name(path: &Path) -> Option<std::path::PathBuf> {
  use std::os::windows::process::CommandExt;
  let out = Command::new("cmd")
    .raw_arg(format!(
      "/d /c for %I in (\"{}\") do @echo %~sI",
      path.display()
    ))
    .output()
    .ok()?;
  let short = std::path::PathBuf::from(
    String::from_utf8_lossy(&out.stdout).trim().to_string(),
  );
  (out.status.success() && short != path && short.is_dir()).then_some(short)
}

/// Windows puts abbreviated names into `TEMP` for long user names
/// (`C:\Users\RUNNER~1\AppData\Local\Temp`), and the sandboxed session
/// could not use a folder given that way: "cannot use ...: Access is
/// denied" (seen on Windows Server 2025; Windows 11 resolves such a path
/// in the sandbox, see tests/appcontainer.rs in chook-core for what it
/// refuses there). Here the project, the home and the data folder are all
/// given by their abbreviated names, as the current folder and with
/// `--root`.
#[cfg(windows)]
#[test]
fn windows_works_in_a_folder_given_by_its_short_name() {
  let home = tempfile::tempdir().unwrap();
  let long = home.path().join("averylongprojectfolder");
  std::fs::create_dir_all(&long).unwrap();
  let (Some(short), Some(short_home)) =
    (short_name(&long), short_name(home.path()))
  else {
    eprintln!(
      "skipped: this volume gives folders no abbreviated (8.3) names; see \
       `fsutil 8dot3name query`"
    );
    return;
  };
  assert!(short.to_string_lossy().contains('~'), "{}", short.display());
  let want = chook_core::paths::canonical(&long).unwrap();
  // Not on this computer, so that the session is confined (see
  // windows_says_that_git_is_not_protected).
  let url = "http://192.0.2.1:9/v1";
  let root = short.display().to_string();
  for (cwd, extra) in [
    (short.as_path(), &[][..]),
    (short_home.as_path(), &["--root", root.as_str()][..]),
  ] {
    let mut server = Server::start(&short_home, cwd, url, extra);
    let list = server.ok("commands/list", json!({}));
    let line = list["sandbox"].as_str().unwrap_or_default().to_string();
    let status = server.ok("status", json!({}));
    assert!(
      line.starts_with("commands: AppContainer chook.run."),
      "{line}\n{status:#}"
    );
    assert_eq!(
      status["folders"][0]["path"].as_str(),
      want.to_str(),
      "{status:#}"
    );
  }
}

// The sandbox of a running session: `sandbox/set` (Linux, where each
// command gets its own network).

/// The provider: one `git ls-remote` of its own address per question,
/// then an answer.
#[cfg(target_os = "linux")]
fn remote_router(
  url: Arc<Mutex<String>>,
) -> impl Fn(&Value) -> Vec<Value> + Send + Sync + 'static {
  move |req: &Value| {
    let messages = req["messages"].as_array().cloned().unwrap_or_default();
    if messages.last().is_some_and(|m| m["role"] == "tool") {
      return text("done");
    }
    let n = messages.iter().filter(|m| m["role"] == "tool").count();
    let base = url.lock().unwrap().trim_end_matches("/v1").to_string();
    let args = json!({ "command": format!("git ls-remote {base}/r.git") });
    vec![json!({"tool_calls": [{"index": 0, "id": format!("c{n}"),
      "function": {"name": "run_command",
                   "arguments": args.to_string()}}]})]
  }
}

/// One question; network questions are answered with no. Returns the
/// events and the questions.
#[cfg(target_os = "linux")]
fn ask_once(server: &mut Server, text: &str) -> (Vec<Value>, Vec<Value>) {
  server.ok("turn/send", json!({ "text": text }));
  let mut events = Vec::new();
  let mut asked = Vec::new();
  loop {
    let msg = server.next();
    if msg["method"] != "event" {
      continue;
    }
    let event = msg["params"].clone();
    if event["type"] == "approval_requested" {
      asked.push(event.clone());
      server.send(
        "approval/answer",
        json!({"id": event["id"], "decision": "no"}),
      );
      continue;
    }
    let done = event["type"] == "turn_finished";
    events.push(event);
    if done {
      return (events, asked);
    }
  }
}

/// A session against the remote router in `home`/app with `config`.
#[cfg(target_os = "linux")]
fn remote_session(home: &Path, config: &str) -> Server {
  let project = home.join("app");
  std::fs::create_dir_all(&project).unwrap();
  std::fs::write(home.join("config.toml"), config).unwrap();
  let shared = Arc::new(Mutex::new(String::new()));
  let (url, _) = provider(remote_router(Arc::clone(&shared)));
  *shared.lock().unwrap() = url.clone();
  Server::start(home, &project, &url, &["--allow", "run:git*"])
}

#[cfg(target_os = "linux")]
#[test]
fn a_network_change_holds_from_the_next_command_on() {
  let home = tempfile::tempdir().unwrap();
  let mut server = remote_session(
    home.path(),
    "[run]\nnetwork = \"none\"\nnetwork_commands = []\n",
  );
  let status = server.ok("status", json!({}));
  fits("status.json", &status);
  let commands = &status["sandbox"]["commands"];
  assert_eq!(commands["network"], "none", "{status:#}");
  assert_eq!(commands["network_live"], true, "{status:#}");
  let (events, asked) = ask_once(&mut server, "list the remote");
  assert_eq!(asked.len(), 1, "{asked:#?}");
  let out = outputs(&events);
  assert!(offline(&out[0]), "online without the network: {}", out[0]);
  // HTTPS for this session: the provider's port is one of its ports.
  let changed = server.ok("sandbox/set", json!({"network": "provider"}));
  fits("sandbox-changed.json", &changed);
  assert!(changed["restart"].is_null(), "{changed:#}");
  assert_eq!(changed["sandbox"]["commands"]["network"], "provider");
  let text = changed["notices"][0]["text"].as_str().unwrap();
  assert!(text.contains("next command"), "{changed:#}");
  let (events, asked) = ask_once(&mut server, "again");
  assert!(asked.is_empty(), "{asked:#?}");
  let out = outputs(&events);
  assert_eq!(out.len(), 1, "{out:#?}");
  assert!(!offline(&out[0]), "still offline: {}", out[0]);
  let status = server.ok("status", json!({}));
  assert_eq!(status["sandbox"]["commands"]["network"], "provider");
  // The config file is not touched.
  let config = std::fs::read_to_string(home.path().join("config.toml"));
  assert!(config.unwrap().contains("network = \"none\""));
}

#[cfg(target_os = "linux")]
#[test]
fn the_network_can_be_taken_away_from_a_session_that_had_all_of_it() {
  let home = tempfile::tempdir().unwrap();
  let mut server = remote_session(home.path(), "[run]\nnetwork = \"any\"\n");
  let (events, asked) = ask_once(&mut server, "list the remote");
  assert!(asked.is_empty(), "{asked:#?}");
  assert!(!offline(&outputs(&events)[0]));
  let changed = server.ok("sandbox/set", json!({"network": "none"}));
  assert!(changed["restart"].is_null(), "{changed:#}");
  assert_eq!(changed["sandbox"]["commands"]["network"], "none");
  let (events, _) = ask_once(&mut server, "again");
  let out = outputs(&events);
  assert!(
    offline(&out[0]),
    "online after the network was taken: {}",
    out[0]
  );
}

#[cfg(target_os = "linux")]
#[test]
fn a_project_file_keeps_the_session_from_loosening() {
  let home = tempfile::tempdir().unwrap();
  let project = home.path().join("app");
  std::fs::create_dir_all(project.join(".chook")).unwrap();
  std::fs::write(
    project.join(".chook/config.toml"),
    "[run]\nnetwork = \"none\"\nprotect_git = true\n",
  )
  .unwrap();
  let mut server = remote_session(home.path(), "");
  let status = server.ok("status", json!({}));
  let commands = &status["sandbox"]["commands"];
  // The listed commands keep HTTPS, as with the project's file alone.
  assert_eq!(commands["network"], "listed", "{status:#}");
  assert_eq!(commands["network_max"], "listed", "{status:#}");
  let why = commands["network_max_why"].as_str().unwrap();
  assert!(why.contains(".chook"), "{why}");
  assert!(
    commands["protect_git_fixed"]
      .as_str()
      .is_some_and(|w| w.contains("protect_git = true")),
    "{status:#}"
  );
  for params in [
    json!({"network": "provider"}),
    json!({"network": "any"}),
    json!({"protect_git": false}),
  ] {
    let reply = server.call("sandbox/set", params.clone(), &mut Vec::new());
    assert_eq!(error_code(&reply), -32000, "{params}: {reply}");
    let message = reply["error"]["message"].as_str().unwrap();
    assert!(message.contains("only"), "{params}: {message}");
  }
  // Tightening is fine.
  let changed = server.ok("sandbox/set", json!({"network": "none"}));
  assert_eq!(changed["sandbox"]["commands"]["network"], "none");
}

#[cfg(target_os = "linux")]
#[test]
fn the_git_protection_changes_with_a_restart_that_keeps_it() {
  let home = tempfile::tempdir().unwrap();
  let mut server = remote_session(home.path(), "");
  let changed = server.ok(
    "sandbox/set",
    json!({"protect_git": false, "network_commands": ["npm ci"]}),
  );
  fits("sandbox-changed.json", &changed);
  let restart = changed["restart"].as_str().expect("a restart").to_string();
  let r: Value = serde_json::from_str(&restart).unwrap();
  assert_eq!(r["run"]["protect_git"], false, "{r:#}");
  drop(server);
  let project = home.path().join("app");
  let (url, _) = provider(|_: &Value| text("done"));
  let mut server = Server::start_env(
    home.path(),
    &project,
    &url,
    &[],
    &[("CHOOK_RESTART", &restart)],
  );
  let status = server.ok("status", json!({}));
  let commands = &status["sandbox"]["commands"];
  assert_eq!(commands["protect_git"], false, "{status:#}");
  assert_eq!(commands["git_protected"], false, "{status:#}");
  assert_eq!(commands["network_commands"], json!(["npm ci"]));
}
