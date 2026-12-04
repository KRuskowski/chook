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

  /// Sends `text` as a turn and reads until it is over, giving every
  /// event to `on_event` (which may send requests; their responses are
  /// checked to be no errors). Returns all events.
  #[track_caller]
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
  let marks = Marks::default();
  let m = marks.clone();
  let (url, seen) = provider(move |req: &Value| {
    if is_helper(req) {
      if position(req).1 > 0 {
        // Busy with the answer until the orchestrator's wait has ended.
        m.wait("woken");
      }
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
      // The user's answer stopped that wait; the helper still works.
      4 => {
        m.set("woken");
        call("p_wait3", "wait_agents", json!({}))
      }
      _ => text("The user decided."),
    }
  });
  let mut server = Server::start(&home, &shop, &url, &FLAGS);
  let mut question = None;
  let mut answered = false;
  let events = server.turn("change the price unit", &mut |s, e| {
    if e["type"] == "helper_question" && e["question"]["escalated"] == true {
      assert_eq!(e["question"]["note"], "This is a business decision.", "{e}");
      question = Some(e["question"]["id"].clone());
    }
    // The user answers once the round that passed the question on is
    // over, as a slow machine does: the answer is news that came after
    // that round's results, so it stops the next wait, and the turn may
    // end only once the helper is done with it.
    if e["type"] == "tools_finished"
      && !answered
      && let Some(id) = &question
    {
      let params = json!({"name": "price", "id": id,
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
  // The orchestrator heard the answer at once, in the wait it stopped ...
  let woken = tool_result(&reqs, "p_wait2");
  assert!(woken.contains("Stopped waiting"), "{woken}");
  assert!(woken.contains("The user answered"), "{woken}");
  assert!(woken.contains("Euros, please."), "{woken}");
  // ... and waited on until the helper had finished with it.
  let waited = tool_result(&reqs, "p_wait3");
  assert!(waited.contains(": done"), "{waited}");
  assert!(
    waited.contains("the user answered: Euros, please."),
    "{waited}"
  );
  let got = tool_result(&reqs, "h_ask");
  assert!(got.contains("Euros, please."), "{got}");
  assert!(got.contains("the user"), "{got}");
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

/// The last user message of a request (the question of the turn).
fn last_user(req: &Value) -> String {
  messages(req)
    .iter()
    .rev()
    .find(|m| m["role"] == "user")
    .and_then(|m| m["content"].as_str())
    .unwrap_or("")
    .to_string()
}

/// The last event of `kind` among `seen`, else the next one to come.
#[track_caller]
fn event_of(server: &mut Server, seen: Vec<Value>, kind: &str) -> Value {
  if let Some(e) = seen.into_iter().rev().find(|e| e["type"] == kind) {
    return e;
  }
  let deadline = Instant::now() + LIMIT;
  loop {
    assert!(Instant::now() < deadline, "no {kind}");
    let msg = server.next();
    if msg["method"] == "event" && msg["params"]["type"] == kind {
      return msg["params"].clone();
    }
  }
}

const PLAN_TASK: &str = "HELPER: make price() return cents";

#[test]
fn the_task_list_names_its_helpers_and_comes_back_on_resume() {
  let (_tmp, home, shop) = scratch("");
  let plan = json!({"tasks": [
    {"title": "Read lib.rs", "state": "done"},
    {"title": "Change price()", "state": "in_progress", "helper": "price"},
    {"title": "Review the change", "state": "open"}
  ]});
  let reviewed = json!({"tasks": [
    {"title": "Read lib.rs", "state": "done"},
    {"title": "Change price()", "state": "done", "helper": "price"},
    {"title": "Review the change", "state": "in_progress",
     "note": "agent_diff next"}
  ]});
  let (url, seen) = provider(move |req: &Value| {
    if is_helper(req) {
      return text("Changed it.");
    }
    match position(req).1 {
      0 => calls(&[
        ("p_plan", "update_tasks", plan.clone()),
        (
          "p_spawn",
          "spawn_agent",
          json!({"task": PLAN_TASK, "short_name": "price"}),
        ),
      ]),
      2 => call("p_wait", "wait_agents", json!({})),
      3 => call("p_review", "update_tasks", reviewed.clone()),
      _ => text("Planned and delegated."),
    }
  });
  let mut server = Server::start(&home, &shop, &url, &FLAGS);
  let events = server.turn("make prices cents", &mut |_, _| {});
  let reqs = seen.lock().unwrap().clone();

  // The orchestrator was told to keep a list, naming helpers on it.
  let main = reqs.iter().find(|r| !is_helper(r)).unwrap();
  assert!(tool_names(main).contains(&"update_tasks".to_string()));
  let prompt = system(main);
  assert!(
    prompt.contains("Plan and track your work with update_tasks"),
    "{prompt}"
  );
  assert!(prompt.contains("(`helper`: its short name)"), "{prompt}");
  // A helper keeps a list of its own, without the helpers' part.
  let helper = reqs.iter().find(|r| is_helper(r)).unwrap();
  assert!(tool_names(helper).contains(&"update_tasks".to_string()));
  assert!(!system(helper).contains("(`helper`: its short name)"));
  assert!(
    tool_result(&reqs, "p_plan").starts_with("Task list saved (1/3 done)")
  );

  // The client heard of each list at once, with the helper on its task.
  let updates = of_type(&events, "tasks_updated");
  assert_eq!(updates.len(), 2, "{events:#?}");
  for u in &updates {
    fits("event.json", u);
  }
  assert_eq!(updates[0]["tasks"][1]["helper"], "price");
  assert_eq!(updates[0]["tasks"][1]["state"], "in_progress");
  assert_eq!(updates[0]["tasks"][1]["id"], "2");
  assert_eq!(updates[1]["tasks"][2]["note"], "agent_diff next");
  // The list came before the helper's round was over.
  let first = events
    .iter()
    .position(|e| e["type"] == "tasks_updated")
    .unwrap();
  let spawned = events
    .iter()
    .position(|e| e["type"] == "helper_update")
    .unwrap();
  assert!(first < spawned, "{events:#?}");
  let line = events
    .iter()
    .find(|e| e["type"] == "tool_finished" && e["title"] == "update tasks")
    .unwrap();
  assert_eq!(line["detail"], "1/3 done · now: Change price()");

  // Status and history carry it.
  let status = server.ok("status", json!({}));
  fits("status.json", &status);
  assert_eq!(status["tasks"], updates[1]["tasks"], "{status}");
  assert_eq!(status["orchestrate"], true);
  let history = server.ok("session/history", json!({}));
  fits("history.json", &history);
  assert_eq!(history["tasks"], updates[1]["tasks"]);
  let id = history["id"].as_str().unwrap().to_string();

  // A new conversation has none; resuming brings the list back.
  let mut on_the_way = Vec::new();
  server.call("session/new", json!({}), &mut on_the_way);
  let cleared = event_of(&mut server, on_the_way, "tasks_updated");
  assert_eq!(cleared["tasks"], json!([]), "{cleared}");
  assert!(server.ok("status", json!({})).get("tasks").is_none());
  let mut on_the_way = Vec::new();
  server.call("session/resume", json!({"id": id}), &mut on_the_way);
  let back = event_of(&mut server, on_the_way, "tasks_updated");
  assert_eq!(back["tasks"], updates[1]["tasks"]);
  drop(server);

  // So does a new process that continues the conversation.
  let mut flags = FLAGS.to_vec();
  flags.push("-c");
  let mut server = Server::start(&home, &shop, &url, &flags);
  let status = server.ok("status", json!({}));
  assert_eq!(status["tasks"], updates[1]["tasks"], "{status}");
}

#[test]
fn orchestration_is_switched_for_the_session_through_the_protocol() {
  let (_tmp, home, shop) = scratch("");
  let (url, seen) = provider(|_: &Value| text("ok"));
  let mut server = Server::start(&home, &shop, &url, &FLAGS);
  let orchestrator = "You are the orchestrator";
  assert_eq!(server.ok("status", json!({}))["orchestrate"], true);
  server.turn("one", &mut |_, _| {});
  assert!(system(seen.lock().unwrap().last().unwrap()).contains(orchestrator));

  let params = json!({"on": false});
  fits("orchestrate-params.json", &params);
  let mut events = Vec::new();
  let off = server.call("helpers/orchestrate", params, &mut events);
  fits("changed.json", &off["result"]);
  assert!(
    off["result"]["notices"][0]["text"]
      .as_str()
      .unwrap()
      .starts_with("no orchestrator"),
    "{off}"
  );
  let status = server.ok("status", json!({}));
  assert_eq!(status["orchestrate"], false, "{status}");
  server.turn("two", &mut |_, _| {});
  let prompt = system(seen.lock().unwrap().last().unwrap());
  assert!(!prompt.contains(orchestrator), "{prompt}");
  assert!(prompt.contains("do small or tightly coupled changes yourself"));

  let on = server.ok("helpers/orchestrate", json!({"on": true}));
  assert!(
    on["notices"][0]["text"]
      .as_str()
      .unwrap()
      .starts_with("orch")
  );
  assert_eq!(server.ok("status", json!({}))["orchestrate"], true);
  server.turn("three", &mut |_, _| {});
  assert!(system(seen.lock().unwrap().last().unwrap()).contains(orchestrator));
  // A bad value is the client's mistake.
  let bad =
    server.call("helpers/orchestrate", json!({"on": "yes"}), &mut vec![]);
  assert_eq!(bad["error"]["code"], -32602, "{bad}");
}

/// Merges helper `name` through the protocol, saying yes to every
/// question on the way.
#[track_caller]
fn merge(server: &mut Server, name: &str) -> Value {
  let id = server.send("helpers/merge", json!({"name": name}));
  let deadline = Instant::now() + LIMIT;
  loop {
    assert!(Instant::now() < deadline, "the merge never finished");
    let msg = server.next();
    if msg["id"] == id {
      assert!(msg["error"].is_null(), "{msg}");
      return msg["result"].clone();
    }
    if msg["params"]["type"] == "approval_requested" {
      let ask = msg["params"]["id"].clone();
      server.send("approval/answer", json!({"id": ask, "decision": "yes"}));
    }
  }
}

const NOTE: &str = "price-tests-live-in-tests-price";

#[test]
fn a_short_name_passes_on_after_a_merge_or_a_drop_with_its_agent_layer() {
  let (_tmp, home, shop) = scratch("");
  let (url, seen) = provider(|req: &Value| {
    let (first, results) = position(req);
    if is_helper(req) {
      return match (first.contains("first run"), results) {
        // The first helper learns something for its later runs, and
        // changes a file to merge.
        (true, 0) => calls(&[
          (
            "h_learn",
            "remember",
            json!({"name": NOTE, "region": "agent",
                   "description": "The price tests live in tests/price.rs",
                   "body": "Found while writing them."}),
          ),
          (
            "h_edit",
            "edit_file",
            json!({"path": "lib.rs", "old_text": "{ 1 }",
                   "new_text": "{ 100 }"}),
          ),
        ]),
        // The later ones change a file too: a helper that changed
        // nothing leaves no workspace behind at the end of its turn.
        (false, 0) => calls(&[(
          "h_edit2",
          "edit_file",
          json!({"path": "lib.rs", "old_text": "{ 100 }",
                 "new_text": "{ 200 }"}),
        )]),
        _ => text("Done."),
      };
    }
    let run = last_user(req);
    match results {
      0 => call(
        "p_spawn",
        "spawn_agent",
        json!({"task": format!("HELPER: {run}"), "short_name": "tests"}),
      ),
      1 => call("p_wait", "wait_agents", json!({})),
      _ => text("ok"),
    }
  });
  let mut server = Server::start(&home, &shop, &url, &FLAGS);
  server.turn("first run", &mut |_, _| {});
  let facts = all_facts(&home);
  assert!(
    facts
      .iter()
      .any(|(r, name, _)| *r == RegionKind::Agent && name == NOTE),
    "{facts:?}"
  );
  let first = server.ok("helpers/list", json!({}))["helpers"][0]["workspace"]
    .as_str()
    .unwrap()
    .to_string();
  let merged = merge(&mut server, "tests");
  assert!(merged["notices"].to_string().contains("Merged"), "{merged}");

  // A new helper of the session takes the name of the merged one ...
  server.turn("second run", &mut |_, _| {});
  let reqs = seen.lock().unwrap().clone();
  let spawned = tool_result(&reqs, "p_spawn");
  let started: Vec<&Value> = reqs
    .iter()
    .filter(|r| is_helper(r) && position(r).0.contains("second run"))
    .collect();
  assert!(
    !started.is_empty(),
    "the second helper never asked: {reqs:#?}"
  );
  // ... and finds what the first one learned under it.
  let prompt = system(started[0]);
  assert!(prompt.contains(NOTE), "{prompt}");
  let list = server.ok("helpers/list", json!({}));
  let second = list["helpers"]
    .as_array()
    .unwrap()
    .iter()
    .find(|h| h["workspace"] != first.as_str())
    .unwrap_or_else(|| panic!("{spawned}\n{list:#}"));
  assert_eq!(second["short_name"], "tests", "{list:#}");
  let second = second["workspace"].as_str().unwrap().to_string();
  assert_ne!(first, second);

  // Dropped, the name passes on again.
  let dropped = server.ok("helpers/drop", json!({"name": "tests"}));
  assert!(
    dropped["notices"].to_string().contains(&second),
    "{dropped}"
  );
  server.turn("third run", &mut |_, _| {});
  let reqs = seen.lock().unwrap().clone();
  let third: Vec<&Value> = reqs
    .iter()
    .filter(|r| is_helper(r) && position(r).0.contains("third run"))
    .collect();
  assert!(!third.is_empty(), "the third helper never asked");
  assert!(system(third[0]).contains(NOTE));
  let names: Vec<String> = server.ok("helpers/list", json!({}))["helpers"]
    .as_array()
    .unwrap()
    .iter()
    .filter(|h| h["short_name"] == "tests")
    .map(|h| h["workspace"].as_str().unwrap().to_string())
    .collect();
  assert_eq!(names.len(), 1, "one helper goes by the name: {names:?}");
  assert!(names[0] != first && names[0] != second, "{names:?}");
}

/// Arguments in the shape Llama 4 Maverick sends them through an
/// OpenAI-compatible gateway: lists as the text of a Python or JSON
/// list, arguments inside `{"parameters": ...}`, a helper called by the
/// `name` given to spawn_agent. chook repairs the format and finds the
/// helper; a made-up name or a near-miss argument gets an error that
/// lists the helpers or shows the tool's parameters.
#[test]
fn llama_shaped_arguments_are_repaired_and_helpers_found_by_name() {
  let (_tmp, home, shop) = scratch("");
  let plan = r#"[{'title': 'Change price()', 'state': 'in_progress',
    'helper': 'price'}, {'title': 'Review the change', 'state': 'open'}]"#;
  let (url, seen) = provider(move |req: &Value| {
    if is_helper(req) {
      return text("Changed it.");
    }
    match position(req).1 {
      0 => calls(&[
        ("l_plan", "update_tasks", json!({"tasks": plan})),
        (
          "l_spawn",
          "spawn_agent",
          json!({"task": PLAN_TASK, "name": "price-cents"}),
        ),
      ]),
      2 => call(
        "l_wait",
        "wait_agents",
        json!({"names": "[\"price-cents\"]"}),
      ),
      3 => calls(&[
        (
          "l_bad",
          "message_agent",
          json!({"name": "docs", "text": "Hi."}),
        ),
        (
          "l_miss",
          "message_agent",
          json!({"name": "price-cents", "message": "Hi."}),
        ),
      ]),
      5 => call(
        "l_msg",
        "message_agent",
        json!({"parameters": {"name": "price", "text": "Also round."}}),
      ),
      6 => call("l_wait2", "wait_agents", json!({})),
      _ => text("Planned and delegated."),
    }
  });
  let mut server = Server::start(&home, &shop, &url, &FLAGS);
  let events = server.turn("make prices cents", &mut |_, _| {});
  let reqs = seen.lock().unwrap().clone();

  // The task list from text: saved, and shown to the client.
  let saved = tool_result(&reqs, "l_plan");
  assert!(saved.starts_with("Task list saved (0/2 done)"), "{saved}");
  let updates = of_type(&events, "tasks_updated");
  assert_eq!(updates.len(), 1, "{events:#?}");
  assert_eq!(updates[0]["tasks"][0]["helper"], "price");
  assert_eq!(updates[0]["tasks"][1]["title"], "Review the change");
  // The conversation keeps the call in the right format.
  let later = reqs
    .iter()
    .find(|r| !is_helper(r) && position(r).1 == 2)
    .unwrap();
  let made = messages(later)
    .into_iter()
    .find(|m| m["role"] == "assistant" && m.get("tool_calls").is_some())
    .unwrap();
  let args: Value = serde_json::from_str(
    made["tool_calls"][0]["function"]["arguments"]
      .as_str()
      .unwrap(),
  )
  .unwrap();
  assert!(args["tasks"].is_array(), "{args}");

  // The helper answers to the name the model gave it, and to the start
  // of it.
  let waited = tool_result(&reqs, "l_wait");
  assert!(!waited.starts_with("Error"), "{waited}");
  assert!(waited.contains("shop-price-cents"), "{waited}");
  let sent = tool_result(&reqs, "l_msg");
  assert!(sent.contains("continues its work"), "{sent}");

  // No guessing: the made-up name lists the helpers, the near miss
  // shows the parameters.
  let bad = tool_result(&reqs, "l_bad");
  assert!(bad.contains("there is no helper named `docs`"), "{bad}");
  assert!(bad.contains("`shop-price-cents`"), "{bad}");
  let miss = tool_result(&reqs, "l_miss");
  for part in [
    "unknown argument `message`",
    "`text` is missing",
    "`message_agent` takes: name (string, required), text (string, \
     required)",
    r#"Example: {"name":"<name>","text":"<text>"}"#,
  ] {
    assert!(miss.contains(part), "{part} not in {miss}");
  }

  // One dim line says it; the status counts the repairs.
  let fixed: Vec<&Value> = of_type(&events, "notice")
    .into_iter()
    .filter(|n| {
      n["text"]
        .as_str()
        .is_some_and(|t| t.contains("fixed the arguments' format"))
    })
    .collect();
  assert_eq!(fixed.len(), 1, "{events:#?}");
  assert_eq!(fixed[0]["kind"], "note");
  let status = server.ok("status", json!({}));
  fits("status.json", &status);
  assert_eq!(status["argument_repairs"], 3, "{status}");
}
