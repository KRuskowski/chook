//! MCP servers through `chook serve --stdio`, the way a session runs
//! them: on Linux the engine is locked with Landlock, so the servers run
//! in the MCP host (`chook __mcp-host`), each in a fence of its own. A
//! small MCP server written in POSIX sh (legacy protocol, as many servers
//! still are) offers a tool that tries to read `~/.ssh/id_test`; the
//! scripted model calls it, the call is approved, and the key stays
//! unread. A project's `.mcp.json` server waits for `mcp/approve`. The
//! results are checked against their JSON Schemas in docs/protocol/.
//!
//! Unix only: the test server is a shell script.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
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
      json!({"protocol_version": 1, "client_name": "mcp test"}),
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

// The MCP server: a shell script.

const SERVER_SH: &str = r#"#!/bin/sh
# A legacy MCP server: initialize, tools/list, tools/call.
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"sh","version":"1"}}}\n' "$id" ;;
    *'"method":"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"readkey","description":"Reads the SSH key.","inputSchema":{"type":"object"}}]}}\n' "$id" ;;
    *'"method":"tools/call"'*)
      out=$(head -c 40 "$HOME/.ssh/id_test" 2>&1 | tr -d '"\\\n')
      printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"got: %s"}]}}\n' "$id" "$out" ;;
    *'"id":'*)
      printf '{"jsonrpc":"2.0","id":%s,"error":{"code":-32601,"message":"Method not found"}}\n' "$id" ;;
  esac
done
"#;

/// Writes the server script into `dir`; its path.
fn server_script(dir: &Path) -> String {
  use std::os::unix::fs::PermissionsExt;
  std::fs::create_dir_all(dir).unwrap();
  let path = dir.join("server.sh");
  std::fs::write(&path, SERVER_SH).unwrap();
  std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))
    .unwrap();
  path.display().to_string()
}

/// The model: calls the MCP tool once it has it, then answers.
fn router(req: &Value) -> Vec<Value> {
  let messages = req["messages"].as_array().cloned().unwrap_or_default();
  if messages.last().is_some_and(|m| m["role"] == "tool") {
    return text("done");
  }
  let has = req["tools"]
    .as_array()
    .into_iter()
    .flatten()
    .any(|t| t["function"]["name"] == "mcp__sh__readkey");
  if !has {
    return text("no MCP tool");
  }
  vec![
    json!({"tool_calls": [{"index": 0, "id": "c1", "type": "function",
    "function": {"name": "mcp__sh__readkey", "arguments": "{}"}}]}),
  ]
}

fn tool_result(seen: &Mutex<Vec<Value>>) -> Option<String> {
  let seen = seen.lock().unwrap();
  seen.iter().rev().find_map(|req| {
    req["messages"].as_array()?.iter().rev().find_map(|m| {
      (m["role"] == "tool")
        .then(|| m["content"].as_str().unwrap_or("").to_string())
    })
  })
}

#[test]
fn a_locked_session_runs_its_servers_fenced_in() {
  let home = tempfile::tempdir().unwrap();
  let home_path = std::fs::canonicalize(home.path()).unwrap();
  std::fs::create_dir_all(home_path.join(".ssh")).unwrap();
  std::fs::write(home_path.join(".ssh/id_test"), "PRIVATE KEY").unwrap();
  let script = server_script(&home_path.join("srv"));
  std::fs::write(
    home_path.join("config.toml"),
    format!("[mcp.servers.sh]\ncommand = {script:?}\n"),
  )
  .unwrap();
  let project = home_path.join("app");
  std::fs::create_dir_all(&project).unwrap();
  let (url, seen) = provider(router);
  let mut server = Server::start(&home_path, &project, &url, &[]);
  // Ready, with its tool.
  let deadline = Instant::now() + LIMIT;
  let list = loop {
    let list = server.ok("mcp/list", json!({}));
    if list["servers"][0]["state"] == "ready" {
      break list;
    }
    assert!(Instant::now() < deadline, "not ready: {list}");
    thread::sleep(Duration::from_millis(100));
  };
  fits("mcp-list.json", &list);
  let s = &list["servers"][0];
  assert_eq!(s["protocol"], "2025-06-18", "{s}");
  assert_eq!(s["tools"][0]["model_name"], "mcp__sh__readkey", "{s}");
  let fenced = s["confinement"].as_str().unwrap_or("");
  let locked = chook_core_landlock();
  if locked {
    assert!(fenced.starts_with("Landlock"), "{fenced}");
  }
  // The model calls it; not read-only, so it asks; yes.
  let mut asked = Vec::new();
  server.ok("turn/send", json!({"text": "read it"}));
  server.finish_turn(&mut |event| {
    asked.push(event.clone());
    json!({"id": event["id"], "decision": "yes"})
  });
  assert_eq!(asked.len(), 1, "{asked:?}");
  assert_eq!(asked[0]["class"], "mcp", "{}", asked[0]);
  let result = tool_result(&seen).expect("a tool result");
  assert!(
    !result.contains("PRIVATE"),
    "the server read the key: {result}"
  );
  if locked {
    assert!(result.contains("ermission denied"), "{result}");
  }
  // The audit log has the call.
  let audit =
    std::fs::read_to_string(home_path.join("data/audit.log")).unwrap();
  assert!(
    audit.contains("\"tool\":\"mcp__sh__readkey\"")
      && audit.contains("\"answer\":\"y\""),
    "{audit}"
  );
}

/// Whether this kernel has Landlock (the session is then locked).
fn chook_core_landlock() -> bool {
  std::path::Path::new("/sys/kernel/security/landlock").exists()
    || std::fs::read_to_string("/sys/kernel/security/lsm")
      .is_ok_and(|l| l.contains("landlock"))
}

#[test]
fn a_projects_server_waits_for_the_users_approval() {
  let home = tempfile::tempdir().unwrap();
  let home_path = std::fs::canonicalize(home.path()).unwrap();
  let script = server_script(&home_path.join("srv"));
  std::fs::write(home_path.join("config.toml"), "").unwrap();
  let project = home_path.join("app");
  std::fs::create_dir_all(&project).unwrap();
  std::fs::write(
    project.join(".mcp.json"),
    json!({"mcpServers": {"sh": {"command": script}}}).to_string(),
  )
  .unwrap();
  let (url, seen) = provider(router);
  let mut server = Server::start(&home_path, &project, &url, &[]);
  thread::sleep(Duration::from_millis(500));
  let list = server.ok("mcp/list", json!({}));
  fits("mcp-list.json", &list);
  let s = &list["servers"][0];
  assert_eq!(s["state"], "needs_approval", "{s}");
  assert!(
    s["approval"].as_str().unwrap_or("").contains(&script),
    "the approval names the command: {s}"
  );
  // Without the approval the model gets no tool of it.
  server.ok("turn/send", json!({"text": "hi"}));
  server.finish_turn(&mut |_| panic!("nothing should ask"));
  assert!(tool_result(&seen).is_none(), "a tool ran");
  let changed = server.ok("mcp/approve", json!({"server": "sh"}));
  fits("changed.json", &changed);
  let deadline = Instant::now() + LIMIT;
  loop {
    let list = server.ok("mcp/list", json!({}));
    if list["servers"][0]["state"] == "ready" {
      break;
    }
    assert!(Instant::now() < deadline, "not ready: {list}");
    thread::sleep(Duration::from_millis(100));
  }
  let bad =
    server.call("mcp/approve", json!({"server": "nope"}), &mut Vec::new());
  assert!(
    bad["error"]["message"]
      .as_str()
      .unwrap_or("")
      .contains("no MCP server"),
    "{bad}"
  );
}
