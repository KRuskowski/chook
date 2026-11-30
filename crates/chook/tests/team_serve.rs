//! Helpers and their orchestrator talking to each other, through `chook
//! serve --stdio` as a desktop app drives it: a helper's question reaches
//! the orchestrator (waking its `wait_agents`) and the answer reaches the
//! helper; an unanswered question times out and the helper decides; a
//! question passed on to the user is answered by the client; reports
//! reach the orchestrator, and only warnings stop its wait; two helpers
//! share the team board, overlapping claims bring notices to both and a
//! warning to the orchestrator, and a board entry is kept as a project
//! note. Every event and result is checked against its JSON Schema in
//! docs/protocol/.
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

fn call(id: &str, name: &str, args: Value) -> Vec<Value> {
  calls(&[(id, name, args)])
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

fn is_helper(req: &Value) -> bool {
  req["messages"][0]["content"]
    .as_str()
    .is_some_and(|s| s.contains("You are a helper agent"))
}

fn system(req: &Value) -> String {
  req["messages"][0]["content"]
    .as_str()
    .unwrap_or("")
    .to_string()
}

fn tool_names(req: &Value) -> Vec<String> {
  req["tools"]
    .as_array()
    .into_iter()
    .flatten()
    .filter_map(|t| t["function"]["name"].as_str().map(str::to_string))
    .collect()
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

/// The result of tool call `id` in the request being answered, if any.
fn result_in(req: &Value, id: &str) -> Option<String> {
  messages(req)
    .into_iter()
    .find(|m| m["role"] == "tool" && m["tool_call_id"] == id)
    .and_then(|m| m["content"].as_str().map(str::to_string))
}

/// Marks the scripts set, so that one agent's step can wait for
/// another's.
#[derive(Clone, Default)]
struct Marks(Arc<Mutex<Vec<String>>>);

impl Marks {
  fn set(&self, mark: &str) {
    let mut m = self.0.lock().unwrap();
    if !m.iter().any(|x| x == mark) {
      m.push(mark.to_string());
    }
  }

  fn has(&self, mark: &str) -> bool {
    self.0.lock().unwrap().iter().any(|x| x == mark)
  }

  /// Blocks the request being answered until `mark` is set.
  fn wait(&self, mark: &str) {
    // Another helper's step, which may first have to start.
    let deadline = Instant::now() + LIMIT;
    while !self.has(mark) {
      assert!(Instant::now() < deadline, "never got {mark}");
      thread::sleep(Duration::from_millis(20));
    }
  }
}

// The server.

struct Server {
  child: Child,
  stdin: Option<ChildStdin>,
  lines: Receiver<Value>,
  next_id: i64,
}

impl Server {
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
      .stdout(Stdio::piped())
      .stderr(Stdio::null());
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
      next_id: 1,
    };
    let id = server.send(
      "initialize",
      json!({"protocol_version": 1, "client_name": "team test",
             "helper_approvals": true}),
    );
    loop {
      let msg = server.next();
      if msg["id"] == id {
        assert!(msg.get("result").is_some(), "{msg}");
        break;
      }
    }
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

  fn next(&self) -> Value {
    match self.lines.recv_timeout(LIMIT) {
      Ok(v) => v,
      Err(RecvTimeoutError::Timeout) => panic!("no message for {LIMIT:?}"),
      Err(RecvTimeoutError::Disconnected) => panic!("chook serve stopped"),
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

  /// [`Server::call`], expecting a result.
  fn ok(&mut self, method: &str, params: Value) -> Value {
    let reply = self.call(method, params, &mut Vec::new());
    assert!(reply["error"].is_null(), "{method}: {reply}");
    reply["result"].clone()
  }

  /// Sends `text` as a turn and reads until it is over, giving every
  /// event to `on_event` (which may send requests; their responses are
  /// checked to be no errors). Returns all events.
  fn turn(
    &mut self,
    text: &str,
    on_event: &mut dyn FnMut(&mut Server, &Value),
  ) -> Vec<Value> {
    let mut events = Vec::new();
    let sent = self.send("turn/send", json!({"text": text}));
    let deadline = Instant::now() + LIMIT;
    loop {
      assert!(Instant::now() < deadline, "the turn never finished");
      let msg = self.next();
      if msg.get("id").is_some() && msg["id"] != sent {
        assert!(msg["error"].is_null(), "{msg}");
      }
      if msg["method"] != "event" {
        continue;
      }
      let event = msg["params"].clone();
      // The team's events (struct variants, which this validator knows).
      if TEAM_EVENTS.contains(&event["type"].as_str().unwrap_or("")) {
        fits("event.json", &event);
      }
      events.push(event.clone());
      on_event(self, &event);
      if event["type"] == "turn_finished" {
        assert_eq!(event["outcome"], "answer", "{event}");
        return events;
      }
    }
  }
}

impl Drop for Server {
  fn drop(&mut self) {
    // Never panics: it may run while a failed test unwinds.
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

const TEAM_EVENTS: [&str; 4] = [
  "helper_question",
  "helper_question_resolved",
  "helper_report",
  "board_posted",
];

/// Events of `kind`, at the top level of the session's stream.
fn of_type<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
  events.iter().filter(|e| e["type"] == kind).collect()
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

/// A scratch home with a git project `shop` (one file, `lib.rs`) and a
/// config that keeps workspaces in the home, plus `extra` config lines.
fn scratch(extra: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
  let tmp = tempfile::Builder::new()
    .prefix("chook-team-")
    .tempdir()
    .unwrap();
  let home = std::fs::canonicalize(tmp.path()).unwrap();
  let shop = home.join("shop");
  std::fs::create_dir_all(&shop).unwrap();
  tgit(&shop, &["init", "-q", "-b", "main"]);
  tgit(&shop, &["config", "user.name", "Test Person"]);
  tgit(&shop, &["config", "user.email", "test@example.com"]);
  tgit(&shop, &["config", "commit.gpgsign", "false"]);
  // Line endings as written, whatever the system git config says.
  tgit(&shop, &["config", "core.autocrlf", "false"]);
  std::fs::write(shop.join("lib.rs"), "pub fn price() -> u32 { 1 }\n").unwrap();
  tgit(&shop, &["add", "-A"]);
  tgit(&shop, &["commit", "-q", "-m", "initial"]);
  std::fs::write(
    home.join("config.toml"),
    format!("workspaces_dir = '{}'\n{extra}", home.join("ws").display()),
  )
  .unwrap();
  (tmp, home, shop)
}

/// Every fact in the database, as (region, name, body).
fn all_facts(home: &Path) -> Vec<(RegionKind, String, String)> {
  let mem = Memory::open_admin(&home.join("data/memory")).unwrap();
  mem
    .list(RegionSet::ALL, true)
    .unwrap()
    .into_iter()
    .map(|f| (f.region, f.name.clone(), f.body.clone()))
    .collect()
}

const FLAGS: [&str; 4] = ["--mode", "auto-edit", "--allow", "spawn"];
const ASK_TASK: &str = "HELPER: change price() in lib.rs to the new unit";
const QUESTION: &str = "Should price() return cents or euros?";

/// A helper that asks its question first and then reports what it got.
fn asking_helper(req: &Value) -> Vec<Value> {
  match position(req).1 {
    0 => call(
      "h_ask",
      "ask_orchestrator",
      json!({"question": QUESTION, "options": ["cents", "euros"]}),
    ),
    _ => text("Decided on the unit."),
  }
}

// The tests.

#[test]
fn a_question_reaches_the_orchestrator_and_its_answer_the_helper() {
  let (_tmp, home, shop) = scratch("");
  let (url, seen) = provider(|req: &Value| {
    if is_helper(req) {
      return asking_helper(req);
    }
    match position(req).1 {
      0 => call(
        "p_spawn",
        "spawn_agent",
        json!({"task": ASK_TASK, "short_name": "price"}),
      ),
      1 => call("p_wait", "wait_agents", json!({})),
      2 => call(
        "p_answer",
        "message_agent",
        json!({"name": "price", "text": "Use cents."}),
      ),
      3 => call("p_wait2", "wait_agents", json!({})),
      _ => text("The helper used cents."),
    }
  });
  let mut server = Server::start(&home, &shop, &url, &FLAGS);
  let events = server.turn("change the price unit", &mut |_, _| {});
  let reqs = seen.lock().unwrap().clone();

  // The helper was told it may ask, and when.
  let helper_req = reqs.iter().find(|r| is_helper(r)).unwrap();
  let names = tool_names(helper_req);
  for tool in ["ask_orchestrator", "report", "board_post", "board_read"] {
    assert!(names.contains(&tool.to_string()), "{names:?}");
  }
  assert!(system(helper_req).contains("ask_orchestrator"));
  // The orchestrator's wait ended early with the question ...
  let waited = tool_result(&reqs, "p_wait");
  assert!(waited.contains(QUESTION), "{waited}");
  assert!(waited.contains("cents, euros"), "{waited}");
  assert!(waited.contains("message_agent"), "{waited}");
  // ... its answer went to the waiting helper ...
  let answered = tool_result(&reqs, "p_answer");
  assert!(answered.contains("Answered"), "{answered}");
  let got = tool_result(&reqs, "h_ask");
  assert!(got.contains("Use cents."), "{got}");
  assert!(got.contains("orchestrator"), "{got}");
  // ... which then finished.
  let waited = tool_result(&reqs, "p_wait2");
  assert!(waited.contains(": done"), "{waited}");
  // The client saw the question and who settled it.
  let asked = of_type(&events, "helper_question");
  assert_eq!(asked.len(), 1, "{events:#?}");
  assert_eq!(asked[0]["name"], "price");
  assert_eq!(asked[0]["question"]["question"], QUESTION);
  assert_eq!(asked[0]["question"]["escalated"], false);
  let resolved = of_type(&events, "helper_question_resolved");
  assert_eq!(resolved.len(), 1, "{events:#?}");
  assert_eq!(resolved[0]["by"], "orchestrator");
  assert_eq!(resolved[0]["answer"], "Use cents.");
  // The team call itself is plumbing between helper and orchestrator.
  assert!(of_type(&events, "team_call").is_empty());
  let list = server.ok("helpers/list", json!({}));
  fits("helper-list.json", &list);
}

#[test]
fn an_unanswered_question_times_out_and_the_helper_decides() {
  let (_tmp, home, shop) = scratch("question_timeout = 2\n");
  let (url, seen) = provider(|req: &Value| {
    if is_helper(req) {
      return asking_helper(req);
    }
    match position(req).1 {
      0 => call(
        "p_spawn",
        "spawn_agent",
        json!({"task": ASK_TASK, "short_name": "price"}),
      ),
      1 => call("p_wait", "wait_agents", json!({})),
      // The orchestrator does not answer and waits on.
      2 => call("p_wait2", "wait_agents", json!({})),
      _ => text("The helper decided itself."),
    }
  });
  let mut server = Server::start(&home, &shop, &url, &FLAGS);
  let started = Instant::now();
  let events = server.turn("change the price unit", &mut |_, _| {});
  let reqs = seen.lock().unwrap().clone();
  let waited = tool_result(&reqs, "p_wait");
  assert!(waited.contains(QUESTION), "{waited}");
  // The second wait did not stop for the question it had seen already.
  let waited = tool_result(&reqs, "p_wait2");
  assert!(waited.contains(": done"), "{waited}");
  assert!(waited.contains("no answer"), "{waited}");
  let got = tool_result(&reqs, "h_ask");
  assert!(got.contains("No answer came within 2 s"), "{got}");
  assert!(got.contains("summary"), "{got}");
  let resolved = of_type(&events, "helper_question_resolved");
  assert_eq!(resolved.len(), 1, "{events:#?}");
  assert_eq!(resolved[0]["by"], "timeout");
  // Well before the default timeout the helper would otherwise wait.
  let default = chook_core::config::DEFAULT_QUESTION_TIMEOUT_SECS;
  assert!(
    started.elapsed() < Duration::from_secs(default),
    "{:?}",
    started.elapsed()
  );
}

#[test]
fn a_question_passed_on_to_the_user_is_answered_by_the_client() {
  let (_tmp, home, shop) = scratch("");
  let (url, seen) = provider(|req: &Value| {
    if is_helper(req) {
      return asking_helper(req);
    }
    match position(req).1 {
      0 => call(
        "p_spawn",
        "spawn_agent",
        json!({"task": ASK_TASK, "short_name": "price"}),
      ),
      1 => call("p_wait", "wait_agents", json!({})),
      2 => call(
        "p_pass",
        "message_agent",
        json!({"name": "price", "text": "This is a business decision.",
               "escalate": true}),
      ),
      3 => call("p_wait2", "wait_agents", json!({})),
      _ => text("The user decided."),
    }
  });
  let mut server = Server::start(&home, &shop, &url, &FLAGS);
  let mut answered = false;
  let events = server.turn("change the price unit", &mut |s, e| {
    if e["type"] == "helper_question"
      && e["question"]["escalated"] == true
      && !answered
    {
      assert_eq!(e["question"]["note"], "This is a business decision.", "{e}");
      let params = json!({"name": "price", "id": e["question"]["id"],
                          "text": "Euros, please."});
      fits("helper-answer-params.json", &params);
      s.send("helpers/answer", params);
      answered = true;
    }
  });
  assert!(answered, "{events:#?}");
  let reqs = seen.lock().unwrap().clone();
  let passed = tool_result(&reqs, "p_pass");
  assert!(passed.contains("user"), "{passed}");
  let got = tool_result(&reqs, "h_ask");
  assert!(got.contains("Euros, please."), "{got}");
  assert!(got.contains("the user"), "{got}");
  let waited = tool_result(&reqs, "p_wait2");
  assert!(waited.contains("Euros, please."), "{waited}");
  let resolved = of_type(&events, "helper_question_resolved");
  assert_eq!(resolved.len(), 1, "{events:#?}");
  assert_eq!(resolved[0]["by"], "user");
}

#[test]
fn reports_reach_the_orchestrator_and_only_warnings_stop_its_wait() {
  let (_tmp, home, shop) = scratch("");
  let marks = Marks::default();
  let m = marks.clone();
  let (url, seen) = provider(move |req: &Value| {
    if is_helper(req) {
      return match position(req).1 {
        0 => call(
          "h_progress",
          "report",
          json!({"kind": "progress", "text": "Started on lib.rs."}),
        ),
        1 => {
          // Well after the progress report: a wait that stopped for it
          // could not have seen the warning.
          thread::sleep(Duration::from_millis(1500));
          call(
            "h_warn",
            "report",
            json!({"kind": "warning", "text": "lib.rs has no tests."}),
          )
        }
        _ => {
          // Still busy when the orchestrator's wait ends.
          m.wait("status-seen");
          text("Changed lib.rs.")
        }
      };
    }
    match position(req).1 {
      0 => call(
        "p_spawn",
        "spawn_agent",
        json!({"task": ASK_TASK, "short_name": "price"}),
      ),
      1 => call("p_wait", "wait_agents", json!({})),
      2 => call("p_status", "agent_status", json!({"name": "price"})),
      3 => {
        m.set("status-seen");
        call("p_wait2", "wait_agents", json!({}))
      }
      _ => text("Noted the warning."),
    }
  });
  let mut server = Server::start(&home, &shop, &url, &FLAGS);
  let events = server.turn("change the price unit", &mut |_, _| {});
  let reqs = seen.lock().unwrap().clone();
  let waited = tool_result(&reqs, "p_wait");
  assert!(waited.contains("lib.rs has no tests."), "{waited}");
  assert!(waited.contains("warning"), "{waited}");
  assert!(waited.contains("running"), "{waited}");
  let status = tool_result(&reqs, "p_status");
  assert!(status.contains("progress: Started on lib.rs."), "{status}");
  assert!(status.contains("warning: lib.rs has no tests."), "{status}");
  assert!(
    tool_result(&reqs, "h_warn").contains("orchestrator"),
    "{}",
    tool_result(&reqs, "h_warn")
  );
  let reports = of_type(&events, "helper_report");
  let kinds: Vec<&Value> =
    reports.iter().map(|r| &r["report"]["kind"]).collect();
  assert_eq!(
    kinds,
    [&json!("progress"), &json!("warning")],
    "{events:#?}"
  );
  assert!(marks.has("status-seen"));
}

const API_TASK: &str = "HELPER api: make price() return cents";
const WEB_TASK: &str = "HELPER web: show the price with its currency";
const INTERFACE: &str = "price() returns u32 cents";
const DECISION: &str = "Prices are integer cents everywhere.";

/// The id of the board entry of `kind` in a board listing for the model.
fn entry_id(listing: &str, kind: &str) -> Option<u64> {
  listing.lines().find_map(|l| {
    let rest = l.trim_start().strip_prefix('#')?;
    let (id, after) = rest.split_once(' ')?;
    after
      .starts_with(&format!("[{kind}]"))
      .then(|| id.parse().ok())
      .flatten()
  })
}

#[test]
fn two_helpers_share_the_board_and_overlapping_claims_are_reported() {
  let (_tmp, home, shop) = scratch("");
  let marks = Marks::default();
  let m = marks.clone();
  let (url, seen) = provider(move |req: &Value| {
    let (task, round) = position(req);
    if is_helper(req) && task == API_TASK {
      return match round {
        0 => calls(&[
          (
            "a_iface",
            "board_post",
            json!({"kind": "interface", "text": INTERFACE,
                   "paths": ["lib.rs"]}),
          ),
          (
            "a_claim",
            "board_post",
            json!({"kind": "claim", "text": "changing price()",
                   "paths": ["lib.rs"]}),
          ),
        ]),
        // Rounds count the tool results so far: two posts above.
        2 => {
          m.set("api-posted");
          m.wait("web-claimed");
          call("a_read", "board_read", json!({}))
        }
        _ => text("price() returns cents now."),
      };
    }
    if is_helper(req) {
      return match round {
        0 => {
          m.wait("api-posted");
          calls(&[
            ("w_search", "board_search", json!({"query": "price cents"})),
            (
              "w_claim",
              "board_post",
              json!({"kind": "claim", "text": "adding the currency",
                     "paths": ["./lib.rs"]}),
            ),
          ])
        }
        _ => {
          m.set("web-claimed");
          text("Shows the currency.")
        }
      };
    }
    match round {
      0 => calls(&[
        (
          "p_api",
          "spawn_agent",
          json!({"task": API_TASK, "short_name": "api"}),
        ),
        (
          "p_web",
          "spawn_agent",
          json!({"task": WEB_TASK, "short_name": "web"}),
        ),
        (
          "p_decide",
          "board_post",
          json!({"kind": "decision", "text": DECISION}),
        ),
      ]),
      // Three results for the three calls above.
      3 => call("p_wait", "wait_agents", json!({})),
      4 => call("p_read", "board_read", json!({})),
      5 => call("p_wait2", "wait_agents", json!({})),
      6 => {
        let listing = result_in(req, "p_read").unwrap_or_default();
        let id = entry_id(&listing, "interface").unwrap_or(0);
        call("p_keep", "board_promote", json!({"ids": [id]}))
      }
      _ => text("Both helpers are done."),
    }
  });
  let mut server = Server::start(&home, &shop, &url, &FLAGS);
  let events =
    server.turn("show prices in cents with currency", &mut |_, _| {});
  let reqs = seen.lock().unwrap().clone();

  // The orchestrator has the board too, and is told about it.
  let parent = reqs.iter().find(|r| !is_helper(r)).unwrap();
  let names = tool_names(parent);
  for tool in ["board_post", "board_search", "board_read", "board_promote"] {
    assert!(
      names.contains(&tool.to_string()),
      "{names:?}\n{}",
      system(parent)
    );
  }
  assert!(
    !names.contains(&"ask_orchestrator".to_string()),
    "{names:?}"
  );
  assert!(system(parent).contains("board"), "{}", system(parent));
  let decided = tool_result(&reqs, "p_decide");
  assert!(decided.contains("Posted"), "{decided}");

  // web found api's interface ...
  let found = tool_result(&reqs, "w_search");
  assert!(found.contains(INTERFACE), "{found}");
  assert!(found.contains("api"), "{found}");
  // ... and was told at once that its claim overlaps api's ...
  let claimed = tool_result(&reqs, "w_claim");
  assert!(claimed.contains("Posted"), "{claimed}");
  assert!(claimed.contains("overlap"), "{claimed}");
  assert!(claimed.contains("api"), "{claimed}");
  // ... and api in its next tool result.
  let read = tool_result(&reqs, "a_read");
  assert!(read.contains("web"), "{read}");
  assert!(read.contains("overlap"), "{read}");
  // The orchestrator's wait stopped for the warning.
  let waited = tool_result(&reqs, "p_wait");
  assert!(waited.contains("overlap"), "{waited}");
  let warnings: Vec<&Value> = of_type(&events, "helper_report")
    .into_iter()
    .filter(|r| r["report"]["kind"] == "warning")
    .collect();
  assert_eq!(warnings.len(), 1, "{events:#?}");
  assert!(
    warnings[0]["report"]["text"]
      .as_str()
      .unwrap()
      .contains("lib.rs")
  );
  // Everyone sees every entry, in order.
  let listing = tool_result(&reqs, "p_read");
  for part in [
    DECISION,
    INTERFACE,
    "changing price()",
    "adding the currency",
  ] {
    assert!(listing.contains(part), "{part}: {listing}");
  }
  assert_eq!(of_type(&events, "board_posted").len(), 4, "{events:#?}");

  // The interface was kept as a project note.
  let kept = tool_result(&reqs, "p_keep");
  assert!(kept.contains("Kept"), "{kept}");
  let facts = all_facts(&home);
  let note = facts
    .iter()
    .find(|(region, _, body)| {
      *region == RegionKind::Project && body.contains(INTERFACE)
    })
    .unwrap_or_else(|| panic!("no project note: {facts:#?}"));
  assert!(note.2.contains("api"), "{note:?}");

  // The client lists the board too.
  let list = server.ok("board/list", json!({}));
  fits("board-list.json", &list);
  let entries = list["entries"].as_array().unwrap();
  assert_eq!(entries.len(), 4, "{list:#}");
  let iface = entries.iter().find(|e| e["kind"] == "interface").unwrap();
  assert_eq!(iface["author"], "api");
  assert_eq!(iface["promoted"], note.1.as_str());
  let found = server.ok("board/list", json!({"kind": "claim"}));
  assert_eq!(found["entries"].as_array().unwrap().len(), 2, "{found:#}");
  assert!(marks.has("web-claimed"));
}
