//! The memory through `chook serve --stdio`, as a GUI uses it: the
//! `memory/*` methods, each result checked against the JSON Schema in
//! docs/protocol/; and helper agents that keep notes in their workspace
//! (confined there by the memory and, on Linux, by Landlock), whose notes
//! the user keeps after a merge or loses with the workspace.
//!
//! Everything runs against a scripted OpenAI-compatible server on a local
//! port, with a throw-away home, config and data folder.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use chook_core::memory::{Memory, RegionKind, RegionSet};
use serde_json::{Value, json};

#[path = "common/diag.rs"]
mod diag;

/// How long a turn or a merge may take in all, and chook may stay silent
/// meanwhile. Helpers start slowly on a busy machine (each creates its
/// memory layers, which flushes some forty files), so this only stops a
/// test that hangs; chook ending fails at once.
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

/// One answer calling `calls`: (id, tool, arguments).
fn calls(calls: &[(&str, &str, Value)]) -> Vec<Value> {
  let list: Vec<Value> = calls
    .iter()
    .enumerate()
    .map(|(i, (id, name, args))| {
      json!({"index": i, "id": id, "type": "function",
             "function": {"name": name, "arguments": args.to_string()}})
    })
    .collect();
  vec![json!({"tool_calls": list})]
}

fn messages(req: &Value) -> Vec<Value> {
  req["messages"].as_array().cloned().unwrap_or_default()
}

/// The first user message (a helper's task) and the number of tool
/// results after the last user message.
fn position(req: &Value) -> (String, usize) {
  let msgs = messages(req);
  let first = msgs
    .iter()
    .find(|m| m["role"] == "user")
    .and_then(|m| m["content"].as_str())
    .unwrap_or("")
    .to_string();
  let last_user = msgs.iter().rposition(|m| m["role"] == "user").unwrap_or(0);
  let results = msgs[last_user..]
    .iter()
    .filter(|m| m["role"] == "tool")
    .count();
  (first, results)
}

fn last_user(req: &Value) -> String {
  messages(req)
    .iter()
    .rev()
    .find(|m| m["role"] == "user")
    .and_then(|m| m["content"].as_str())
    .unwrap_or("")
    .to_string()
}

fn is_helper(req: &Value) -> bool {
  req["messages"][0]["content"]
    .as_str()
    .is_some_and(|s| s.contains("You are a helper agent"))
}

/// The tool result answering `id` in any of `reqs`.
fn tool_result(reqs: &[Value], id: &str) -> String {
  for req in reqs {
    for m in messages(req) {
      if m["role"] == "tool" && m["tool_call_id"] == id {
        return m["content"].as_str().unwrap_or("").to_string();
      }
    }
  }
  panic!("no tool result for {id}")
}

// The server.

struct Server {
  child: Child,
  stdin: Option<ChildStdin>,
  lines: Receiver<Value>,
  /// What [`Server::ok`] read on the way to its response, for the next
  /// reads: an event the request caused may come before its response.
  backlog: std::cell::RefCell<std::collections::VecDeque<Value>>,
  next_id: i64,
  /// What chook said, for the report when it stops answering.
  watch: diag::Watch,
}

impl Server {
  #[track_caller]
  fn start(home: &Path, project: &Path, url: &str, extra: &[&str]) -> Server {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chook"));
    cmd
      .args(["serve", "--stdio", "--url", url, "-m", "m"])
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
      .env("CHOOK_DATA_DIR", home.join("data"))
      .env("CHOOK_CONFIG", home.join("config.toml"))
      .env("CHOOK_API_KEY", "sk-test");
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
    let mut server = Server {
      stdin: child.stdin.take(),
      child,
      lines: rx,
      backlog: Default::default(),
      next_id: 1,
      watch,
    };
    let init = server.call(
      "initialize",
      json!({"protocol_version": 1, "client_name": "memory test"}),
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

  #[track_caller]
  fn next(&self) -> Value {
    if let Some(v) = self.backlog.borrow_mut().pop_front() {
      return v;
    }
    match self.lines.recv_timeout(LIMIT) {
      Ok(v) => {
        self.watch.saw(&v);
        v
      }
      Err(RecvTimeoutError::Timeout) => panic!("{}", self.watch.silent(LIMIT)),
      Err(RecvTimeoutError::Disconnected) => {
        panic!("{}", self.watch.report("chook serve stopped"))
      }
    }
  }

  /// Sends a request and reads until its response; events on the way go
  /// to `events`.
  #[track_caller]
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
  #[track_caller]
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

  /// Reads events until the turn is over; approvals are answered with
  /// `answer`, which returns the `approval/answer` params.
  #[track_caller]
  fn finish_turn(&mut self, answer: &mut dyn FnMut(&Value) -> Value) {
    let deadline = Instant::now() + LIMIT;
    loop {
      assert!(Instant::now() < deadline, "the turn never finished");
      let msg = self.next();
      if msg["method"] != "event" {
        continue;
      }
      let event = &msg["params"];
      match event["type"].as_str().unwrap_or("") {
        "approval_requested" => {
          let params = answer(event);
          self.send("approval/answer", params);
        }
        "turn_finished" => {
          assert_eq!(event["outcome"], "answer", "{event}");
          return;
        }
        _ => {}
      }
    }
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

#[test]
fn the_validator_catches_what_it_should() {
  let s = schema("memory-promote-params.json");
  assert!(check(&s, &s, &json!({"name": "a", "to": "global"}), "$").is_ok());
  for bad in [
    json!({"name": "a"}),
    json!({"name": "a", "to": "elsewhere"}),
    json!({"name": 1, "to": "global"}),
    json!({"name": "a", "to": "global", "extra": true}),
  ] {
    assert!(check(&s, &s, &bad, "$").is_err(), "{bad}");
  }
}

// Fixtures.

fn tgit(dir: &Path, args: &[&str]) -> String {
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
  String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// A scratch home with a project folder (a git repository with one
/// commit when `git`) and a config that keeps workspaces in it.
fn scratch(name: &str, git: bool) -> (tempfile::TempDir, PathBuf, PathBuf) {
  let tmp = tempfile::Builder::new()
    .prefix(&format!("chook-memory-{name}-"))
    .tempdir()
    .unwrap();
  let home = std::fs::canonicalize(tmp.path()).unwrap();
  let project = home.join("project");
  std::fs::create_dir_all(&project).unwrap();
  std::fs::write(project.join("calc.py"), "def add(a, b):\n  return a - b\n")
    .unwrap();
  if git {
    tgit(&project, &["init", "-q", "-b", "main"]);
    tgit(&project, &["config", "user.name", "Test Person"]);
    tgit(&project, &["config", "user.email", "test@example.com"]);
    tgit(&project, &["config", "commit.gpgsign", "false"]);
    // Line endings as written, whatever the system git config says.
    tgit(&project, &["config", "core.autocrlf", "false"]);
    tgit(&project, &["add", "-A"]);
    tgit(&project, &["commit", "-q", "-m", "initial"]);
  }
  let ws = home.join("ws");
  std::fs::write(
    home.join("config.toml"),
    format!("workspaces_dir = '{}'\n", ws.display()),
  )
  .unwrap();
  (tmp, home, project)
}

/// Every fact in the database, as (region, name, source).
fn all_facts(home: &Path) -> Vec<(RegionKind, String, String)> {
  let mem = Memory::open_admin(&home.join("data/memory")).unwrap();
  mem
    .list(RegionSet::ALL, true)
    .unwrap()
    .into_iter()
    .map(|f| (f.region, f.name.clone(), f.source.clone()))
    .collect()
}

// The tests.

#[test]
fn memory_methods_round_trip_and_fit_their_schemas() {
  let (url, _seen) = provider(|_| text("hi"));
  let (_tmp, home, project) = scratch("methods", false);
  let mut server = Server::start(&home, &project, &url, &[]);

  let status = server.ok("status", json!({}));
  fits("status.json", &status);
  assert_eq!(status["memory"]["enabled"], true, "{status}");
  assert_eq!(status["memory"]["facts"], 0);

  let params = json!({
    "name": "prefers-tabs",
    "description": "The user indents Python with tabs",
    "body": "Why: their editor. Related: [[style-guide]]",
    "kind": "feedback",
    "importance": 2
  });
  fits("memory-remember-params.json", &params);
  let saved = server.ok("memory/remember", params);
  fits("memory-remembered.json", &saved);
  assert_eq!(saved["created"], true);
  assert_eq!(saved["fact"]["region"], "project");
  assert_eq!(saved["fact"]["source"], "user");
  assert_eq!(saved["dangling"], json!(["style-guide"]));

  let list = server.ok("memory/list", json!({}));
  fits("memory-list.json", &list);
  assert_eq!(list["enabled"], true);
  let names: Vec<&str> = list["facts"]
    .as_array()
    .unwrap()
    .iter()
    .map(|f| f["name"].as_str().unwrap())
    .collect();
  assert_eq!(names, ["prefers-tabs"]);
  let kinds: Vec<&str> = list["regions"]
    .as_array()
    .unwrap()
    .iter()
    .map(|r| r["kind"].as_str().unwrap())
    .collect();
  assert_eq!(kinds, ["agent", "project", "global"], "{list}");
  let only_global = server.ok("memory/list", json!({"region": "global"}));
  fits("memory-list.json", &only_global);
  assert_eq!(only_global["facts"], json!([]));

  let params = json!({"query": "python tabs", "limit": 5});
  fits("memory-recall-params.json", &params);
  let found = server.ok("memory/recall", params);
  fits("memory-recall-result.json", &found);
  assert_eq!(found["results"][0]["fact"]["name"], "prefers-tabs");
  assert_eq!(found["results"][0]["via"], "text");
  assert!(
    found["results"][0]["reasons"][0]
      .as_str()
      .unwrap()
      .starts_with("matches"),
    "{found}"
  );

  fits("memory-name-params.json", &json!({"name": "prefers-tabs"}));
  let details = server.ok("memory/get", json!({"name": "prefers-tabs"}));
  fits("memory-fact-details.json", &details);
  assert!(details["body"].as_str().unwrap().starts_with("Why: their"));
  assert_eq!(details["dangling"], json!(["style-guide"]));

  let params = json!({"name": "prefers-tabs", "importance": 3});
  fits("memory-update-params.json", &params);
  let updated = server.ok("memory/update", params);
  fits("memory-fact-result.json", &updated);
  assert_eq!(updated["fact"]["importance"], 3);
  assert_eq!(updated["fact"]["kind"], "feedback");

  let params = json!({"name": "prefers-tabs", "to": "global"});
  fits("memory-promote-params.json", &params);
  let moved = server.ok("memory/promote", params);
  fits("memory-fact-result.json", &moved);
  assert_eq!(moved["fact"]["region"], "global");
  assert_eq!(moved["fact"]["region_label"], "global");

  // Secrets are refused, and so are bad params. (A made-up key, put
  // together here so that it never appears in the source as one.)
  let fake_key =
    ["sk", "proj", "abcdefghijklmnopqrstuvwxyz0123456789ABCD"].join("-");
  let refused = server.call(
    "memory/remember",
    json!({"name": "key", "description": "the key", "body": fake_key}),
    &mut Vec::new(),
  );
  assert_eq!(refused["error"]["code"], -32000, "{refused}");
  assert!(
    refused["error"]["message"]
      .as_str()
      .unwrap()
      .contains("never hold secrets"),
    "{refused}"
  );
  let bad =
    server.call("memory/promote", json!({"name": "x"}), &mut Vec::new());
  assert_eq!(bad["error"]["code"], -32602, "{bad}");

  let forgot = server.ok("memory/forget", json!({"name": "prefers-tabs"}));
  fits("memory-fact-result.json", &forgot);
  assert_eq!(forgot["fact"]["name"], "prefers-tabs");
  let list = server.ok("memory/list", json!({}));
  assert_eq!(list["facts"], json!([]));
  let missing = server.call(
    "memory/get",
    json!({"name": "prefers-tabs"}),
    &mut Vec::new(),
  );
  assert_eq!(missing["error"]["code"], -32000, "{missing}");
  drop(server);

  // --no-memory: the methods say so instead of failing.
  let mut server = Server::start(&home, &project, &url, &["--no-memory"]);
  let list = server.ok("memory/list", json!({}));
  fits("memory-list.json", &list);
  assert_eq!(list["enabled"], false);
  assert_eq!(list["off"], "--no-memory");
  let status = server.ok("status", json!({}));
  assert_eq!(status["memory"]["enabled"], false);
}

#[test]
fn memory_manager_methods_fit_their_schemas() {
  let (url, _seen) = provider(|_| text("hi"));
  let (_tmp, home, project) = scratch("manager", false);
  let mut server = Server::start(&home, &project, &url, &[]);
  for (name, description, body, kind) in [
    (
      "a",
      "Signing keys are rotated yearly",
      "see [[b]]",
      "project",
    ),
    (
      "b",
      "The rotation is in the calendar",
      "src/keys.rs",
      "note",
    ),
    ("c", "Remember the key rotation", "", "reminder"),
  ] {
    server.ok(
      "memory/remember",
      json!({"name": name, "description": description, "body": body,
             "kind": kind}),
    );
  }

  let layers = server.ok("memory/layers", json!({}));
  fits("memory-layers.json", &layers);
  let labels: Vec<&str> = layers["layers"]
    .as_array()
    .unwrap()
    .iter()
    .map(|l| l["label"].as_str().unwrap())
    .collect();
  assert_eq!(labels.len(), 3, "{layers}");
  let project_layer = &layers["layers"][1];
  assert_eq!(project_layer["facts"], 3);
  assert_eq!(project_layer["open_reminders"], 1);
  assert_eq!(layers["meaning"]["mode"], "local");
  let global_id = layers["layers"][2]["id"].as_str().unwrap().to_string();

  // The list names its layers by id; facts carry theirs.
  let list = server.ok("memory/list", json!({}));
  assert_eq!(list["regions"][1]["id"], project_layer["id"]);
  assert_eq!(list["facts"][0]["layer"], project_layer["id"]);
  let one = server.ok("memory/list", json!({"layer": project_layer["id"]}));
  fits("memory-list.json", &one);
  assert_eq!(one["facts"].as_array().unwrap().len(), 3);

  // Recall says which words matched, and filters by kind.
  let params = json!({"query": "rotated keys", "kind": "project"});
  fits("memory-recall-params.json", &params);
  let found = server.ok("memory/recall", params);
  fits("memory-recall-result.json", &found);
  let results = found["results"].as_array().unwrap();
  assert_eq!(results.len(), 1, "{found}");
  assert_eq!(results[0]["matched"], json!(["rotated", "keys"]));

  let graph_params = json!({"limit": 10});
  fits("memory-graph-params.json", &graph_params);
  let graph = server.ok("memory/graph", graph_params);
  fits("memory-graph.json", &graph);
  let labels: Vec<&str> = graph["nodes"]
    .as_array()
    .unwrap()
    .iter()
    .map(|n| n["label"].as_str().unwrap())
    .collect();
  assert_eq!(labels, ["a", "b", "c", "src/keys.rs"]);
  assert_eq!(
    graph["edges"][0],
    json!({"from": 0, "to": 1, "rel": "relates"})
  );

  let params = json!({"names": ["a", "@1/nope"], "layer": global_id});
  fits("memory-move-params.json", &params);
  let moved = server.ok("memory/move", params);
  fits("memory-bulk-result.json", &moved);
  assert_eq!(moved["done"][0]["region"], "global");
  assert_eq!(moved["failed"][0]["name"], "@1/nope");
  let moved = server.ok("memory/move", json!({"names": ["b"], "to": "agent"}));
  assert_eq!(moved["done"][0]["region"], "agent");
  let bad =
    server.call("memory/move", json!({"names": ["b"]}), &mut Vec::new());
  assert_eq!(bad["error"]["code"], -32000, "{bad}");

  let params = json!({"names": ["global/a", "agent/b", "zzz"]});
  fits("memory-names-params.json", &params);
  let gone = server.ok("memory/forget_many", params);
  fits("memory-bulk-result.json", &gone);
  assert_eq!(gone["done"].as_array().unwrap().len(), 2);
  assert_eq!(gone["failed"][0]["name"], "zzz");
  let list = server.ok("memory/list", json!({}));
  assert_eq!(list["facts"].as_array().unwrap().len(), 1);
}

const HELPER_TASK: &str = "HELPER: in calc.py make add return a + b";
const SECOND_TASK: &str = "SECOND: look around and take notes";

/// The parent spawns a helper and waits for it, once per turn; the first
/// helper saves a note to its workspace, tries the project, and fixes
/// calc.py; the second saves a note.
fn helper_script(req: &Value) -> Vec<Value> {
  let (first, results) = position(req);
  if is_helper(req) {
    return match (first.as_str(), results) {
      (HELPER_TASK, 0) => calls(&[
        (
          "h_ws",
          "remember",
          json!({"name": "parse-test-is-flaky",
                 "description": "The parse test fails now and then on slow \
                                 machines",
                 "body": "Seen while fixing calc.py."}),
        ),
        (
          "h_proj",
          "remember",
          json!({"name": "sneaky-project-note",
                 "description": "A helper trying to write the project",
                 "body": "x", "region": "project"}),
        ),
        (
          "h_edit",
          "edit_file",
          json!({"path": "calc.py", "old_text": "return a - b",
                 "new_text": "return a + b"}),
        ),
      ]),
      (SECOND_TASK, 0) => calls(&[(
        "h2_ws",
        "remember",
        json!({"name": "second-helper-note",
               "description": "Something the second helper noticed",
               "body": "y"}),
      )]),
      _ => text("Done."),
    };
  }
  let (task, hint) = if last_user(req) == "delegate" {
    (HELPER_TASK, "fix add")
  } else {
    (SECOND_TASK, "notes")
  };
  match results {
    0 => calls(&[(
      "p_spawn",
      "spawn_agent",
      json!({"task": task, "name": hint}),
    )]),
    1 => calls(&[("p_wait", "wait_agents", json!({}))]),
    _ => text("The helper is done."),
  }
}

/// The log of helper `workspace` (its stderr), empty when there is none.
fn helper_log(home: &Path, workspace: &str) -> String {
  let log = home.join("ws").join(workspace).join(".chook/helper.log");
  std::fs::read_to_string(log).unwrap_or_default()
}

/// The requests of the helpers among `reqs`; fails, with what the helper
/// `workspace` logged and what `wait_agents` reported, when it made none
/// (it did not start, or ended before asking the model anything).
fn helper_requests(reqs: &[Value], home: &Path, workspace: &str) -> Vec<Value> {
  let helper: Vec<Value> =
    reqs.iter().filter(|r| is_helper(r)).cloned().collect();
  if helper.is_empty() {
    let waited = reqs
      .iter()
      .flat_map(messages)
      .filter(|m| m["role"] == "tool")
      .map(|m| m["content"].as_str().unwrap_or("").to_string())
      .collect::<Vec<_>>()
      .join("\n---\n");
    panic!(
      "helper {workspace} sent no request to the model.\n\
       its log:\n{}\ntool results of the parent:\n{waited}",
      helper_log(home, workspace)
    );
  }
  helper
}

/// The `Landlock ...` part of a helper's status line.
fn helper_lock(home: &Path, workspace: &str) -> String {
  let log = helper_log(home, workspace);
  log
    .lines()
    .find(|l| l.starts_with("agent mode"))
    .and_then(|l| {
      l.split(" · ")
        .find(|p| p.starts_with("Landlock") || p.starts_with("AppContainer"))
    })
    .unwrap_or("")
    .to_string()
}

fn landlock_available() -> bool {
  cfg!(target_os = "linux")
    && std::fs::read_to_string("/sys/kernel/security/lsm")
      .is_ok_and(|l| l.contains("landlock"))
}

#[test]
fn helpers_keep_notes_in_their_workspace_until_merged_or_dropped() {
  let (url, seen) = provider(helper_script);
  let (_tmp, home, project) = scratch("helpers", true);
  let mut server = Server::start(
    &home,
    &project,
    &url,
    &["--mode", "auto-edit", "--allow", "spawn"],
  );
  let mut no_approvals = |e: &Value| -> Value {
    panic!("unexpected approval request {e}");
  };

  // A helper saves a note in its workspace; the project is refused.
  server.ok("turn/send", json!({"text": "delegate"}));
  server.finish_turn(&mut no_approvals);
  let reqs = seen.lock().unwrap().clone();
  let helper_reqs = helper_requests(&reqs, &home, "project-fix-add");
  let names: Vec<&str> = helper_reqs[0]["tools"]
    .as_array()
    .unwrap()
    .iter()
    .map(|t| t["function"]["name"].as_str().unwrap())
    .collect();
  assert!(names.contains(&"remember"), "{names:?}");
  let regions = helper_reqs[0]["tools"]
    .as_array()
    .unwrap()
    .iter()
    .find(|t| t["function"]["name"] == "remember")
    .map(|t| {
      t["function"]["parameters"]["properties"]["region"]["enum"].clone()
    })
    .unwrap();
  assert_eq!(regions, json!(["workspace", "agent"]));
  let system = helper_reqs[0]["messages"][0]["content"].as_str().unwrap();
  assert!(
    system.contains("You are a helper: you write your agent layer"),
    "{system}"
  );
  let saved = tool_result(&helper_reqs, "h_ws");
  assert!(
    saved
      .starts_with("Saved [parse-test-is-flaky] in workspace project-fix-add"),
    "{saved}"
  );
  let refused = tool_result(&helper_reqs, "h_proj");
  assert!(
    refused.contains("may not change memories in project"),
    "{refused}"
  );
  assert!(
    tool_result(&helper_reqs, "h_edit").contains("Edited `calc.py`"),
    "{}",
    tool_result(&helper_reqs, "h_edit")
  );
  let lock = helper_lock(&home, "project-fix-add");
  // The helper says how it is locked in: Landlock on Linux, an
  // AppContainer on Windows.
  let kind = if cfg!(windows) {
    "AppContainer"
  } else {
    "Landlock"
  };
  assert!(lock.starts_with(kind), "{lock:?}");
  if landlock_available() {
    assert!(lock.contains("fully enforced"), "{lock}");
  }
  assert_eq!(
    all_facts(&home),
    [(
      RegionKind::Workspace,
      "parse-test-is-flaky".to_string(),
      "project-fix-add".to_string()
    )]
  );
  // The parent does not see the workspace's notes.
  let list = server.ok("memory/list", json!({}));
  assert_eq!(list["facts"], json!([]), "{list}");

  // The merge asks first, then whether to keep the notes, and where.
  let mut asked = Vec::new();
  let merge = server.send("helpers/merge", json!({"name": "project-fix-add"}));
  let deadline = Instant::now() + LIMIT;
  let merged = loop {
    assert!(Instant::now() < deadline, "the merge never finished");
    let msg = server.next();
    if msg["id"] == merge {
      break msg;
    }
    if msg["params"]["type"] == "approval_requested" {
      let event = msg["params"].clone();
      let answer = if event["choices"].is_array() {
        json!({"id": event["id"], "decision": "yes", "choice": "global"})
      } else {
        json!({"id": event["id"], "decision": "yes"})
      };
      fits("answer-params.json", &answer);
      server.send("approval/answer", answer);
      asked.push(event);
    }
  };
  assert_eq!(asked.len(), 2, "{asked:#?}");
  assert_eq!(asked[0]["verb"], "merge?");
  let keep = &asked[1];
  assert_eq!(keep["verb"], "keep them?", "{keep}");
  assert_eq!(keep["class"], "memory");
  assert!(
    keep["diff"]
      .as_str()
      .unwrap()
      .contains("[parse-test-is-flaky]"),
    "{keep}"
  );
  let choices: Vec<&str> = keep["choices"]
    .as_array()
    .unwrap()
    .iter()
    .map(|c| c["id"].as_str().unwrap())
    .collect();
  assert_eq!(choices, ["project", "global"]);
  let notes = merged["result"]["notices"].to_string();
  assert!(notes.contains("Merged `project-fix-add`"), "{merged}");
  assert!(
    notes.contains("Kept 1 memory note of `project-fix-add` for every project"),
    "{merged}"
  );
  // (Git for Windows checks files out with CRLF by default.)
  assert_eq!(
    std::fs::read_to_string(project.join("calc.py"))
      .unwrap()
      .replace("\r\n", "\n"),
    "def add(a, b):\n  return a + b\n"
  );
  let list = server.ok("memory/list", json!({}));
  assert_eq!(list["facts"][0]["name"], "parse-test-is-flaky", "{list}");
  assert_eq!(list["facts"][0]["region"], "global");
  assert_eq!(list["facts"][0]["source"], "project-fix-add");

  // A second helper's note goes when its workspace is dropped.
  server.ok("turn/send", json!({"text": "second"}));
  server.finish_turn(&mut no_approvals);
  let helpers = server.ok("helpers/list", json!({}));
  let second = helpers["helpers"]
    .as_array()
    .unwrap()
    .iter()
    .find(|h| h["task"] == SECOND_TASK)
    .map(|h| h["workspace"].as_str().unwrap().to_string())
    .expect("the second helper");
  let facts = all_facts(&home);
  assert!(
    facts.contains(&(
      RegionKind::Workspace,
      "second-helper-note".to_string(),
      second.clone()
    )),
    "{facts:?}"
  );
  let dropped = server.ok("helpers/drop", json!({"name": second}));
  let notes = dropped["notices"].to_string();
  assert!(
    notes.contains(&format!("deleted the 1 memory note of {second}")),
    "{dropped}"
  );
  assert_eq!(
    all_facts(&home),
    [(
      RegionKind::Global,
      "parse-test-is-flaky".to_string(),
      "project-fix-add".to_string()
    )]
  );
}

#[test]
fn in_yolo_a_merge_keeps_the_helpers_notes_without_a_question() {
  let (url, _seen) = provider(helper_script);
  let (_tmp, home, project) = scratch("helpers-yolo", true);
  let mut server = Server::start(&home, &project, &url, &["--mode", "yolo"]);
  let mut no_approvals = |e: &Value| -> Value {
    panic!("unexpected approval request {e}");
  };
  server.ok("turn/send", json!({"text": "delegate"}));
  server.finish_turn(&mut no_approvals);

  // The user's merge (the desktop app's button) asks nothing in yolo:
  // neither the merge nor the notes.
  let merge = server.send("helpers/merge", json!({"name": "project-fix-add"}));
  let deadline = Instant::now() + LIMIT;
  let mut events = Vec::new();
  let merged = loop {
    assert!(Instant::now() < deadline, "the merge never finished");
    let msg = server.next();
    if msg["id"] == merge {
      break msg;
    }
    assert_ne!(
      msg["params"]["type"], "approval_requested",
      "yolo asks nothing: {msg}"
    );
    if msg["method"] == "event" {
      events.push(msg["params"].clone());
    }
  };
  assert!(merged["error"].is_null(), "{merged}");
  let notes = merged["result"]["notices"].to_string();
  assert!(notes.contains("Merged `project-fix-add`"), "{merged}");
  assert!(
    notes.contains(
      "Kept 1 memory note of `project-fix-add` for the project project \
       (parse-test-is-flaky) without asking"
    ),
    "{merged}"
  );
  // The summary of the merge is in the transcript, with why it did not
  // ask.
  let shown: Vec<String> = events
    .iter()
    .chain(merged["result"]["notices"].as_array().into_iter().flatten())
    .filter_map(|e| e["text"].as_str().map(str::to_string))
    .collect();
  assert!(
    shown
      .iter()
      .any(|t| t.starts_with("Merge helper project-fix-add into")
        && t.contains("merged without asking (mode yolo")),
    "{shown:#?}"
  );
  assert_eq!(
    std::fs::read_to_string(project.join("calc.py"))
      .unwrap()
      .replace("\r\n", "\n"),
    "def add(a, b):\n  return a + b\n"
  );
  let list = server.ok("memory/list", json!({}));
  assert_eq!(list["facts"][0]["name"], "parse-test-is-flaky", "{list}");
  assert_eq!(list["facts"][0]["region"], "project");
}

/// `chook ARGS` in `project` with the scratch home; stdout, stderr and
/// whether it succeeded.
fn chook_cli(
  home: &Path,
  project: &Path,
  args: &[&str],
) -> (String, String, bool) {
  let mut cmd = Command::new(env!("CARGO_BIN_EXE_chook"));
  // Tests never download the local model.
  cmd
    .args(args)
    .env_clear()
    .env("CHOOK_NO_MODEL_DOWNLOAD", "1")
    .current_dir(project);
  for var in ["PATH", "SYSTEMROOT", "WINDIR", "TEMP", "TMP"] {
    if let Some(v) = std::env::var_os(var) {
      cmd.env(var, v);
    }
  }
  let out = cmd
    .env("HOME", home)
    .env("USERPROFILE", home)
    .env("APPDATA", home.join("appdata"))
    .env("XDG_CONFIG_HOME", home.join("xdg-config"))
    .env("XDG_DATA_HOME", home.join("xdg-data"))
    .env("CHOOK_DATA_DIR", home.join("data"))
    .env("CHOOK_CONFIG", home.join("config.toml"))
    .stdin(Stdio::null())
    .output()
    .unwrap();
  (
    String::from_utf8_lossy(&out.stdout).into_owned(),
    String::from_utf8_lossy(&out.stderr).into_owned(),
    out.status.success(),
  )
}

#[test]
fn chook_memory_from_the_shell() {
  let (url, _seen) = provider(|_| text("hi"));
  let (_tmp, home, project) = scratch("cli", false);
  let mut server = Server::start(&home, &project, &url, &[]);
  server.ok(
    "memory/remember",
    json!({"name": "uses-tabs", "description": "Python is indented with \
           tabs here", "kind": "project", "importance": 2}),
  );
  drop(server);

  // Piped: one tab-separated line per fact, no colours.
  let (out, err, ok) = chook_cli(&home, &project, &["memory", "list"]);
  assert!(ok, "{err}");
  assert_eq!(
    out,
    "project project\tuses-tabs\tproject\t2\tPython is indented with tabs \
     here\n"
  );
  assert!(!out.contains('\u{1b}'));
  let (out, _, ok) =
    chook_cli(&home, &project, &["memory", "search", "indent", "python"]);
  assert!(ok);
  assert!(out.contains("\tuses-tabs\tmatched words\t"), "{out}");
  let (out, _, ok) = chook_cli(&home, &project, &["memory", "stats", "--json"]);
  assert!(ok);
  let v: Value = serde_json::from_str(&out).unwrap();
  fits("memory-layers.json", &v);
  // Elsewhere, this project's facts are not listed; --project finds them.
  let (out, _, _) = chook_cli(&home, &home, &["memory", "list"]);
  assert_eq!(out, "");
  let dir = project.display().to_string();
  let (out, _, _) =
    chook_cli(&home, &home, &["memory", "list", "--project", &dir]);
  assert!(out.contains("uses-tabs"));
  // A saved project of several folders keeps its memory under its name;
  // --project NAME finds it.
  let api = home.join("api");
  std::fs::create_dir_all(&api).unwrap();
  std::fs::create_dir_all(home.join("projects")).unwrap();
  std::fs::write(
    home.join("projects").join("shop.toml"),
    format!(
      "folders = [{{ path = {:?}, name = \"api\" }}]\n",
      api.display().to_string()
    ),
  )
  .unwrap();
  chook_core::projects::register_named(&api, "shop");
  let ctx = chook_core::memory::session::context_for(&api);
  let mut shop = Memory::open(
    &home.join("data/memory"),
    &ctx,
    chook_core::memory::MemoryAccess::main(),
    "main",
  )
  .unwrap();
  shop
    .remember(chook_core::memory::RememberInput {
      name: "shop-uses-postgres".into(),
      description: "The shop keeps its orders in PostgreSQL".into(),
      ..Default::default()
    })
    .unwrap();
  drop(shop);
  let (out, err, ok) =
    chook_cli(&home, &home, &["memory", "list", "--project", "shop"]);
  assert!(ok, "{err}");
  assert!(out.contains("project shop\tshop-uses-postgres"), "{out}");
  let (out, _, _) = chook_cli(&home, &api, &["memory", "list"]);
  assert!(
    !out.contains("shop-uses-postgres"),
    "the folder alone: {out}"
  );
  // Forgetting without a terminal needs --yes.
  let (_, err, ok) =
    chook_cli(&home, &project, &["memory", "forget", "uses-tabs"]);
  assert!(!ok && err.contains("--yes"), "{err}");
  // The old form still works.
  let (out, err, ok) = chook_cli(&home, &project, &["--memory", "stats"]);
  assert!(ok, "{err}");
  assert!(out.contains("project project\t1\t"), "{out}");
  let (out, _, ok) =
    chook_cli(&home, &project, &["memory", "forget", "--yes", "uses-tabs"]);
  assert!(ok);
  assert_eq!(out, "forgot [uses-tabs] (project project)\n");
}

/// Fills the memory a session in `project` sees with `n` notes over the
/// agent, project and global layers, as the model and the user would
/// have saved them over time: every kind, importance 0 to 3, a reminder
/// every 50th (due: its day has come), topics, links and dates.
fn many_notes(home: &Path, project: &Path, n: usize) {
  use chook_core::memory::{Kind, MemoryAccess, RememberInput, Trigger};
  let ctx = chook_core::memory::session::context_for(project);
  let mut m = Memory::open(
    &home.join("data/memory"),
    &ctx,
    MemoryAccess::main(),
    "main",
  )
  .unwrap();
  let kinds = [Kind::User, Kind::Feedback, Kind::Project, Kind::Note];
  let regions = [RegionKind::Project, RegionKind::Global, RegionKind::Agent];
  let words = ["zebra", "lantern", "harbour", "quartz", "meadow"];
  // 2026-11-01 and the days before it.
  let start = 1_793_491_200_i64;
  m.batch(|m| {
    for i in 0..n {
      let reminder = i % 50 == 0;
      let body = if i % 10 == 0 && i > 0 {
        format!("Follows [[note-{:04}]].", i - 1)
      } else {
        String::new()
      };
      m.remember(RememberInput {
        name: format!("note-{i:04}"),
        description: format!(
          "Note {i} about the {} in topic {}",
          words[i % words.len()],
          i % 5
        ),
        body,
        kind: Some(if reminder {
          Kind::Reminder
        } else {
          kinds[i % kinds.len()]
        }),
        importance: Some((i % 4) as u8),
        region: Some(regions[i % regions.len()]),
        about: Some(vec![format!("topic:t{}", i % 5)]),
        created_at: Some(start - (i as i64) * 3600),
        updated_at: Some(start - (i as i64) * 3600),
        trigger: reminder.then_some(Trigger::Date(start - 86_400)),
        ..RememberInput::default()
      })?;
    }
    Ok(())
  })
  .unwrap();
}

fn names_of(list: &Value) -> Vec<String> {
  list["facts"]
    .as_array()
    .unwrap()
    .iter()
    .map(|f| f["name"].as_str().unwrap().to_string())
    .collect()
}

#[test]
fn memory_list_pages_sorts_filters_and_searches_thousands() {
  const N: usize = 1500;
  let (url, _seen) = provider(|_| text("hi"));
  let (_tmp, home, project) = scratch("pages", false);
  let project = std::fs::canonicalize(&project).unwrap();
  many_notes(&home, &project, N);
  let mut server = Server::start(&home, &project, &url, &[]);

  // The first page with the facets: a page, not the whole memory.
  let params = json!({"limit": 100, "facets": true});
  fits("memory-list-params.json", &params);
  let started = Instant::now();
  let first = server.ok("memory/list", params);
  let took = started.elapsed();
  fits("memory-list.json", &first);
  assert_eq!(first["total"], N, "{}", first["total"]);
  assert_eq!(first["facts"].as_array().unwrap().len(), 100);
  assert_eq!(first["offset"], 0);
  assert_eq!(first["next_cursor"], "100");
  assert_eq!(first["reminders"], json!([]), "a page lists no reminders");
  assert!(first["facts"][0]["links"].is_u64(), "{}", first["facts"][0]);
  let size = first.to_string().len();
  eprintln!("first page of {N}: {size} bytes in {took:?}");
  assert!(size < 120_000, "the first page is {size} bytes");
  let facets = &first["facets"];
  assert_eq!(facets["total"], N);
  let per_layer: u64 = facets["layers"]
    .as_array()
    .unwrap()
    .iter()
    .map(|l| l["count"].as_u64().unwrap())
    .sum();
  assert_eq!(per_layer, N as u64);
  assert_eq!(facets["importance"], json!([375, 375, 375, 375]));
  assert_eq!(facets["open_reminders"], N / 50);
  assert_eq!(facets["due_reminders"], N / 50);
  let t1 = facets["about"]
    .as_array()
    .unwrap()
    .iter()
    .find(|a| a["key"] == "topic:t1")
    .unwrap_or_else(|| panic!("{facets}"));
  assert_eq!(t1["count"], N / 5);
  assert_eq!(t1["label"], "t1");

  // Following the cursor gives every fact once, in the order of the
  // list without pages.
  let whole = server.ok("memory/list", json!({}));
  let mut paged = names_of(&first);
  let mut cursor = first["next_cursor"].as_str().map(str::to_string);
  while let Some(c) = cursor {
    let page = server.ok("memory/list", json!({"limit": 500, "cursor": c}));
    paged.extend(names_of(&page));
    cursor = page["next_cursor"].as_str().map(str::to_string);
  }
  assert_eq!(paged, names_of(&whole));
  // Any page at once: the scrollbar dragged to the end.
  let last = server.ok("memory/list", json!({"limit": 100, "offset": 1450}));
  assert_eq!(last["facts"].as_array().unwrap().len(), 50);
  assert!(last["next_cursor"].is_null(), "{}", last["next_cursor"]);

  // Sorted by a column, either way.
  let by_imp = server.ok(
    "memory/list",
    json!({"limit": 50, "sort": "importance", "desc": true}),
  );
  assert!(
    by_imp["facts"]
      .as_array()
      .unwrap()
      .iter()
      .all(|f| f["importance"] == 3)
  );
  let by_name = server.ok("memory/list", json!({"limit": 3, "sort": "name"}));
  assert_eq!(names_of(&by_name), ["note-0000", "note-0001", "note-0002"]);
  let newest = server.ok(
    "memory/list",
    json!({"limit": 1, "sort": "updated", "desc": true}),
  );
  assert_eq!(names_of(&newest), ["note-0000"]);
  let linked = server.ok(
    "memory/list",
    json!({"limit": 1, "sort": "links", "desc": true}),
  );
  assert!(
    linked["facts"][0]["links"].as_u64().unwrap() >= 1,
    "{linked}"
  );

  // Filters, alone and together, with their totals.
  let due = server.ok(
    "memory/list",
    json!({"limit": 10, "reminders": "due", "kinds": ["reminder"]}),
  );
  fits("memory-list.json", &due);
  assert_eq!(due["total"], N / 50);
  let essential =
    server.ok("memory/list", json!({"limit": 10, "min_importance": 3}));
  assert_eq!(essential["total"], N / 4);
  let topic = server.ok(
    "memory/list",
    json!({"limit": 10, "about": "topic:t1", "kinds": ["user"]}),
  );
  assert!(topic["total"].as_u64().unwrap() > 0);
  assert!(
    topic["facts"]
      .as_array()
      .unwrap()
      .iter()
      .all(|f| f["kind"] == "user")
  );
  let project_id = whole["regions"]
    .as_array()
    .unwrap()
    .iter()
    .find(|r| r["kind"] == "project")
    .unwrap()["id"]
    .clone();
  let layer =
    server.ok("memory/list", json!({"limit": 5, "layer": project_id}));
  assert_eq!(layer["total"], N / 3);
  let recent = server.ok("memory/list", json!({"limit": 5, "changed_days": 3}));
  assert_eq!(recent["total"], 0, "the notes are a month old");

  // A search: ranked, each with why, paged like the rest.
  let found = server.ok("memory/list", json!({"query": "zebra", "limit": 20}));
  fits("memory-list.json", &found);
  let hits = found["facts"].as_array().unwrap();
  assert_eq!(hits.len(), 20);
  assert_eq!(found["found"].as_array().unwrap().len(), 20);
  assert!(found["total"].as_u64().unwrap() >= 20);
  assert!(
    hits
      .iter()
      .all(|f| f["description"].as_str().unwrap().contains("zebra")),
    "{found}"
  );
  assert_eq!(found["found"][0]["via"], "text");
  assert_eq!(found["found"][0]["matched"], json!(["zebra"]));
  assert!(
    found["found"][0]["reasons"][0]
      .as_str()
      .unwrap()
      .starts_with("matches"),
    "{found}"
  );
  let scores: Vec<f64> = found["found"]
    .as_array()
    .unwrap()
    .iter()
    .map(|f| f["score"].as_f64().unwrap())
    .collect();
  assert!(scores.windows(2).all(|w| w[0] >= w[1]), "{scores:?}");
  let bad = server.call(
    "memory/list",
    json!({"limit": 5, "cursor": "nope"}),
    &mut Vec::new(),
  );
  assert_eq!(bad["error"]["code"], -32000, "{bad}");
}

#[test]
fn changes_to_the_memory_are_announced() {
  // The model saves a note in its turn; the user forgets it.
  let (url, _seen) = provider(|req| match position(req).1 {
    0 => calls(&[(
      "r1",
      "remember",
      json!({"name": "uses-tabs", "description": "The project uses tabs"}),
    )]),
    _ => text("noted"),
  });
  let (_tmp, home, project) = scratch("announced", false);
  let mut server = Server::start(&home, &project, &url, &["--mode", "yolo"]);
  server.ok("turn/send", json!({"text": "remember tabs"}));
  let deadline = Instant::now() + LIMIT;
  let mut seen = Vec::new();
  loop {
    assert!(Instant::now() < deadline, "the turn never finished");
    let msg = server.next();
    if msg["method"] != "event" {
      continue;
    }
    let kind = msg["params"]["type"].as_str().unwrap_or("").to_string();
    if kind == "memory_changed" {
      seen.push(msg["params"].clone());
    }
    if kind == "turn_finished" {
      break;
    }
  }
  assert_eq!(
    seen,
    [json!({"type": "memory_changed", "change": "saved",
            "names": ["uses-tabs"], "by": "model"})]
  );
  let mut events = Vec::new();
  let forgot = server.call(
    "memory/forget_many",
    json!({"names": ["uses-tabs"]}),
    &mut events,
  );
  assert!(forgot["error"].is_null(), "{forgot}");
  // The event may come after the response.
  while !events.iter().any(|e| e["type"] == "memory_changed") {
    let msg = server.next();
    if msg["method"] == "event" {
      events.push(msg["params"].clone());
    }
  }
  let changed = events
    .iter()
    .find(|e| e["type"] == "memory_changed")
    .unwrap();
  assert_eq!(changed["change"], "forgot");
  assert_eq!(changed["by"], "user");
  assert!(
    changed["names"][0]
      .as_str()
      .unwrap()
      .ends_with("/uses-tabs"),
    "{changed}"
  );
}
