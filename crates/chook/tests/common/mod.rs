//! What the `*_serve` tests of hooks, custom commands and scripting
//! share: a scripted OpenAI-compatible provider on a local port, `chook
//! serve --stdio` in a throw-away home, and a checker for the JSON Schemas
//! in docs/protocol/ (the subset schemars writes, strict about unknown
//! fields).

#![allow(dead_code)]

use std::cell::RefCell;
use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

pub mod diag;

/// How long a step may take, and chook may stay silent meanwhile. A turn
/// or a helper starts slowly on a busy machine or a slow disk (helpers
/// create their memory layers first), so this only stops a test that
/// hangs; chook ending fails at once.
pub const LIMIT: Duration = Duration::from_secs(600);

// A scripted provider.

/// Picks the streamed `delta`s answering a chat request's body.
type Router = Arc<dyn Fn(&Value) -> Vec<Value> + Send + Sync>;

/// A mock provider; returns its URL and the request bodies it got.
pub fn provider(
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
  if let Some((status, body)) = deltas.first().and_then(as_error) {
    let _ = write!(
      stream,
      "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
       Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
      body.len()
    );
    return;
  }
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

/// An answer that is an HTTP error instead of a stream: `status` (e.g.
/// "400 Bad Request") with `body`.
pub fn http_error(status: &str, body: Value) -> Vec<Value> {
  vec![json!({"__http_error": status, "__body": body})]
}

fn as_error(delta: &Value) -> Option<(String, String)> {
  let status = delta["__http_error"].as_str()?;
  Some((status.to_string(), delta["__body"].to_string()))
}

pub fn text(t: &str) -> Vec<Value> {
  vec![json!({"content": t})]
}

// The server.

pub struct Server {
  child: Child,
  stdin: Option<ChildStdin>,
  lines: Receiver<Value>,
  /// What [`Server::ok`] read on the way to its response, for the next
  /// reads: an event the request caused may come before its response.
  backlog: RefCell<VecDeque<Value>>,
  next_id: i64,
  /// How long the `initialize` request took to be answered.
  pub init_took: Duration,
  /// What chook said, for the report when it stops answering.
  watch: diag::Watch,
}

impl Server {
  pub fn start(
    home: &Path,
    project: &Path,
    url: &str,
    extra: &[&str],
  ) -> Server {
    Server::start_with(home, project, url, extra, &[], json!({}))
  }

  /// [`Server::start`] with more environment variables, and more fields
  /// for `initialize`; returns the server with the initialize result.
  pub fn start_with(
    home: &Path,
    project: &Path,
    url: &str,
    extra: &[&str],
    env: &[(&str, &str)],
    init: Value,
  ) -> Server {
    Server::launch(home, project, url, extra, env, init).0
  }

  /// [`Server::start_with`], also returning the initialize result.
  pub fn launch(
    home: &Path,
    project: &Path,
    url: &str,
    extra: &[&str],
    env: &[(&str, &str)],
    init: Value,
  ) -> (Server, Value) {
    let mut args = vec!["--url", url, "-m", "m"];
    args.extend_from_slice(extra);
    Server::launch_args(home, project, &args, env, init)
  }

  /// `chook serve --stdio ARGS` (no `--url`: the providers of the
  /// config), also returning the initialize result.
  #[track_caller]
  pub fn launch_args(
    home: &Path,
    project: &Path,
    args: &[&str],
    env: &[(&str, &str)],
    init: Value,
  ) -> (Server, Value) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chook"));
    cmd
      .args(["serve", "--stdio"])
      .args(args)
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
    for (k, v) in env {
      cmd.env(k, v);
    }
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
      backlog: RefCell::default(),
      next_id: 1,
      init_took: Duration::ZERO,
      watch,
    };
    let mut params = json!({"protocol_version": 1,
                            "client_name": "commands test"});
    if let (Some(p), Some(more)) = (params.as_object_mut(), init.as_object()) {
      p.extend(more.clone());
    }
    let asked = Instant::now();
    let init = server.call("initialize", params, &mut Vec::new());
    server.init_took = asked.elapsed();
    assert!(init.get("result").is_some(), "{init}");
    (server, init["result"].clone())
  }

  pub fn send(&mut self, method: &str, params: Value) -> i64 {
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
  pub fn next(&self) -> Value {
    if let Some(v) = self.backlog.borrow_mut().pop_front() {
      return v;
    }
    self.receive()
  }

  /// The next message from chook, past the backlog.
  #[track_caller]
  fn receive(&self) -> Value {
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

  /// The next message, if one comes within `wait`.
  #[track_caller]
  pub fn next_within(&self, wait: Duration) -> Option<Value> {
    if let Some(v) = self.backlog.borrow_mut().pop_front() {
      return Some(v);
    }
    match self.lines.recv_timeout(wait) {
      Ok(v) => {
        self.watch.saw(&v);
        Some(v)
      }
      Err(RecvTimeoutError::Timeout) => None,
      Err(RecvTimeoutError::Disconnected) => {
        panic!("{}", self.watch.report("chook serve stopped"))
      }
    }
  }

  /// Sends a request and reads until its response; events on the way go
  /// to `events`.
  #[track_caller]
  pub fn call(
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
  pub fn ok(&mut self, method: &str, params: Value) -> Value {
    let id = self.send(method, params);
    let deadline = Instant::now() + LIMIT;
    let mut passed = Vec::new();
    let reply = loop {
      assert!(Instant::now() < deadline, "no response to {method}");
      let msg = self.receive();
      if msg["id"] == id {
        break msg;
      }
      passed.push(msg);
    };
    self.backlog.borrow_mut().extend(passed);
    assert!(reply["error"].is_null(), "{method}: {reply}");
    reply["result"].clone()
  }
}

impl Drop for Server {
  fn drop(&mut self) {
    if self.stdin.is_some() {
      let _ = self.send("shutdown", json!({}));
      self.stdin = None;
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

pub fn schema(name: &str) -> Value {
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

pub fn check(
  s: &Value,
  root: &Value,
  v: &Value,
  at: &str,
) -> Result<(), String> {
  if s == &Value::Bool(true) {
    return Ok(());
  }
  if let Some(r) = s.get("$ref").and_then(Value::as_str) {
    let name = r
      .strip_prefix("#/$defs/")
      .ok_or_else(|| format!("{at}: unsupported $ref {r}"))?;
    let target = &root["$defs"][name];
    // A `$ref` with properties of its own beside it (an enum variant
    // around a struct, tagged by `type`): both sets of properties.
    if s.get("properties").is_none() {
      return check(target, root, v, at);
    }
    let mut merged = target.clone();
    for key in ["properties", "required"] {
      let mut both = merged.get(key).cloned().unwrap_or(json!(null));
      match (&mut both, s.get(key)) {
        (Value::Object(a), Some(Value::Object(b))) => {
          a.extend(b.clone());
        }
        (Value::Array(a), Some(Value::Array(b))) => a.extend(b.clone()),
        (Value::Null, Some(b)) => both = b.clone(),
        _ => {}
      }
      merged[key] = both;
    }
    return check(&merged, root, v, at);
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
pub fn fits(name: &str, v: &Value) {
  let s = schema(name);
  if let Err(e) = check(&s, &s, v, "$") {
    panic!("{name}: {e}\nvalue: {v:#}");
  }
}

impl Server {
  /// Sends `turn/send` with `params` and reads until its `turn_finished`:
  /// the events of the turn.
  #[track_caller]
  pub fn turn(&mut self, params: Value) -> Vec<Value> {
    let mut events = Vec::new();
    let reply = self.call("turn/send", params, &mut events);
    assert!(reply["error"].is_null(), "turn/send: {reply}");
    self.finish(events)
  }

  /// Reads events until the turn ends; `events` came already.
  #[track_caller]
  pub fn finish(&mut self, mut events: Vec<Value>) -> Vec<Value> {
    if events.iter().any(|e| e["type"] == "turn_finished") {
      return events;
    }
    let deadline = Instant::now() + LIMIT;
    loop {
      assert!(Instant::now() < deadline, "the turn never finished");
      let msg = self.next();
      if msg["method"] != "event" {
        continue;
      }
      let event = msg["params"].clone();
      let done = event["type"] == "turn_finished";
      events.push(event);
      if done {
        return events;
      }
    }
  }
}

/// The deltas of one tool call.
pub fn tool_call(id: &str, name: &str, args: Value) -> Vec<Value> {
  vec![json!({"tool_calls": [{"index": 0, "id": id, "function": {
    "name": name, "arguments": args.to_string()}}]})]
}

/// A message's text, whether a string or a list of parts.
pub fn content_text(m: &Value) -> String {
  match &m["content"] {
    Value::String(s) => s.clone(),
    Value::Array(parts) => parts
      .iter()
      .filter_map(|p| p["text"].as_str())
      .collect::<Vec<_>>()
      .join("\n"),
    _ => String::new(),
  }
}

/// The text of the last user message of a request.
pub fn last_user(req: &Value) -> String {
  req["messages"]
    .as_array()
    .into_iter()
    .flatten()
    .rev()
    .find(|m| m["role"] == "user")
    .map(content_text)
    .unwrap_or_default()
}

/// The results of tool calls in a request, in order.
pub fn tool_results(req: &Value) -> Vec<String> {
  req["messages"]
    .as_array()
    .into_iter()
    .flatten()
    .filter(|m| m["role"] == "tool")
    .map(content_text)
    .collect()
}

/// True once a request carries a tool result.
pub fn answered(req: &Value) -> bool {
  !tool_results(req).is_empty()
}

/// The names of the tools a request offers.
pub fn tool_names(req: &Value) -> Vec<String> {
  req["tools"]
    .as_array()
    .into_iter()
    .flatten()
    .filter_map(|t| t["function"]["name"].as_str().map(String::from))
    .collect()
}

/// The events of `kind`.
pub fn of<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
  events.iter().filter(|e| e["type"] == kind).collect()
}

// Saved conversations.

/// A saved conversation like a long agent session, as chook writes it:
/// `turns` questions (`Question N: ...`), each followed by `calls` tool
/// calls (commands with a few lines of output, an explanation before
/// every other one) and a final answer in Markdown (`Final answer of
/// turn N`). Each call's answer carries a thinking block with a
/// signature of `pad` bytes, as Claude's answers do, which is what
/// makes real conversations large. With `compacted`, it was compacted
/// once: the first turn summarized (`The summary of turn 0.`) when the
/// third question came.
pub fn long_conversation(
  id: &str,
  turns: usize,
  calls: usize,
  pad: usize,
  compacted: bool,
) -> Value {
  let mut messages = Vec::new();
  let mut questions = Vec::new();
  let signature = "S".repeat(pad);
  for t in 0..turns {
    questions.push(messages.len());
    messages.push(json!({
      "role": "user",
      "content": format!("Question {t}: what about part {t}?"),
    }));
    for c in 0..calls {
      let id = format!("toolu_{t}_{c}");
      let command = format!("cargo test -p part{c}");
      let lines: Vec<String> = (0..10 + c % 7)
        .map(|i| format!("test case_{i} ... ok"))
        .collect();
      let output = lines.join("\n");
      let explain = if c % 2 == 0 {
        format!("Looking at step {c} of turn {t}.")
      } else {
        String::new()
      };
      messages.push(json!({
        "role": "assistant",
        "content": explain,
        "model": "m",
        "tool_calls": [{
          "id": id,
          "type": "function",
          "function": {
            "name": "run_command",
            "arguments": json!({"command": command}).to_string(),
          },
        }],
        "blocks": [{
          "type": "thinking",
          "thinking": "thinking it over",
          "signature": signature,
        }],
      }));
      messages.push(json!({
        "role": "tool",
        "tool_call_id": id,
        "content": format!(
          "$ {command}\nexit 0 · 1.2 s · {} lines, {} B\n```\n{output}\n```",
          lines.len(),
          output.len()
        ),
      }));
    }
    messages.push(json!({
      "role": "assistant",
      "model": "m",
      "content": format!(
        "## Turn {t}\n\nFinal answer of turn {t}: part {t} is **done**.\n\n\
         - checked\n- tested\n"
      ),
    }));
  }
  let compactions = if compacted && turns > 2 {
    json!([{
      "upto": questions[1],
      "at": questions[2],
      "summary": "The summary of turn 0.",
      "reason": "manual",
      "created": "2026-12-01T16:02:26+01:00",
      "tokens_before": 145323,
      "tokens_after": 40665,
      "archived": true,
    }])
  } else {
    json!([])
  };
  json!({
    "id": id,
    "created": "2026-12-01T15:43:40+01:00",
    "updated": "2026-12-04T16:33:00+01:00",
    "provider": "custom",
    "model": "m",
    "title": "a long session",
    "messages": messages,
    "compactions": compactions,
  })
}

/// Saves `conversation` where chook keeps them in its data folder
/// `data` (`CHOOK_DATA_DIR`).
pub fn save_conversation(data: &Path, conversation: &Value) {
  let dir = data.join("conversations");
  std::fs::create_dir_all(&dir).unwrap();
  let id = conversation["id"].as_str().unwrap();
  std::fs::write(
    dir.join(format!("{id}.json")),
    serde_json::to_vec(conversation).unwrap(),
  )
  .unwrap();
}
