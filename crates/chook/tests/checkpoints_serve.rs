//! Checkpoints, the new file tools and `/init` through `chook serve
//! --stdio`, as the desktop app uses them: a turn that writes, edits,
//! deletes and moves files is recorded (`checkpoint_recorded`), listed
//! (`session/checkpoints`) and rewound (`session/rewind`), files only,
//! the conversation only or both; a file changed elsewhere since stops
//! the rewind until the client says what to do; `instructions/init`
//! proposes a `CHOOK.md` that is always shown for approval. Every result
//! is checked against its JSON Schema in docs/protocol/.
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
      json!({"protocol_version": 1, "client_name": "instructions test"}),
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

/// Tool calls in one answer: (name, arguments).
fn calls(list: &[(&str, Value)]) -> Vec<Value> {
  let calls: Vec<Value> = list
    .iter()
    .enumerate()
    .map(|(i, (name, args))| {
      json!({"index": i, "id": format!("call_{i}_{name}"), "type": "function",
             "function": {"name": name, "arguments": args.to_string()}})
    })
    .collect();
  vec![json!({ "tool_calls": calls })]
}

/// The text of the last user message of a request.
fn last_user(req: &Value) -> String {
  req["messages"]
    .as_array()
    .unwrap()
    .iter()
    .rev()
    .find(|m| m["role"] == "user")
    .and_then(|m| m["content"].as_str())
    .unwrap_or("")
    .to_string()
}

/// True when the last message of a request is a tool result.
fn after_tools(req: &Value) -> bool {
  req["messages"].as_array().unwrap().last().unwrap()["role"] == "tool"
}

fn read(root: &Path, rel: &str) -> String {
  std::fs::read_to_string(root.join(rel)).unwrap()
}

/// Yes to every approval; returns the requests seen.
fn yes(seen: &mut Vec<Value>) -> impl FnMut(&Value) -> Value + '_ {
  move |event: &Value| {
    seen.push(event.clone());
    json!({"id": event["id"], "decision": "yes"})
  }
}

#[test]
fn a_refactor_is_recorded_listed_and_rewound() {
  let home = tempfile::tempdir().unwrap();
  let project = home.path().join("app");
  std::fs::create_dir_all(project.join("src")).unwrap();
  std::fs::write(project.join("src/lib.rs"), "pub fn old() {}\n").unwrap();
  std::fs::write(project.join("src/util.rs"), "fn helper() {}\n").unwrap();
  std::fs::write(project.join("NOTES.md"), "remove me\n").unwrap();
  let (url, _seen) = provider(|req| {
    if after_tools(req) {
      return text("Done.");
    }
    match last_user(req).as_str() {
      "refactor" => calls(&[
        (
          "move_file",
          json!({"from": "src/util.rs", "to": "src/helpers.rs"}),
        ),
        (
          "multi_edit",
          json!({"path": "src/lib.rs", "edits": [
            {"old_text": "old", "new_text": "new"},
            {"old_text": "{}", "new_text": "{ helpers::helper() }"}
          ]}),
        ),
        ("delete_file", json!({"path": "NOTES.md"})),
        (
          "write_file",
          json!({"path": "docs/api.md", "content": "# API\n"}),
        ),
      ]),
      _ => calls(&[(
        "edit_file",
        json!({"path": "src/lib.rs", "old_text": "new", "new_text": "newer"}),
      )]),
    }
  });
  let mut server = Server::start(home.path(), &project, &url, &[]);

  // The turn: in auto-edit only the delete asks, with what goes.
  server.ok("turn/send", json!({"text": "refactor"}));
  let mut asked = Vec::new();
  let mut events = Vec::new();
  {
    let deadline = Instant::now() + LIMIT;
    loop {
      assert!(Instant::now() < deadline, "the turn never finished");
      let msg = server.next();
      if msg["method"] != "event" {
        continue;
      }
      let event = msg["params"].clone();
      events.push(event.clone());
      match event["type"].as_str().unwrap_or("") {
        "approval_requested" => {
          let params = yes(&mut asked)(&event);
          server.send("approval/answer", params);
        }
        "turn_finished" => break,
        _ => {}
      }
    }
  }
  assert_eq!(asked.len(), 1, "{asked:#?}");
  assert_eq!(asked[0]["verb"], "delete?");
  assert_eq!(asked[0]["class"], "delete");
  assert_eq!(asked[0]["summary"], "Delete NOTES.md (1 line)");
  assert!(asked[0]["diff"].as_str().unwrap().contains("-remove me"));
  let shown: Vec<&Value> = events
    .iter()
    .filter(|e| e["type"] == "change_shown")
    .collect();
  assert!(
    shown
      .iter()
      .any(|e| e["summary"] == "Move src/util.rs to src/helpers.rs"),
    "{shown:#?}"
  );
  let recorded = events
    .iter()
    .find(|e| e["type"] == "checkpoint_recorded")
    .expect("checkpoint_recorded");
  fits("event.json", recorded);
  assert_eq!(recorded["turn"], 0);
  assert_eq!(
    read(&project, "src/lib.rs"),
    "pub fn new() { helpers::helper() }\n"
  );
  assert!(project.join("src/helpers.rs").exists());
  assert!(!project.join("NOTES.md").exists());

  // A second turn changes lib.rs again.
  server.ok("turn/send", json!({"text": "rename again"}));
  server.finish_turn(&mut |_| panic!("an edit does not ask in auto-edit"));
  assert!(read(&project, "src/lib.rs").contains("newer"));

  let list = server.ok("session/checkpoints", json!({}));
  fits("checkpoint-list.json", &list);
  let turns = list["turns"].as_array().unwrap();
  assert_eq!(turns.len(), 2, "{list:#}");
  assert_eq!(turns[0]["number"], 1);
  assert_eq!(turns[0]["question"], "refactor");
  let files: Vec<(&str, &str)> = turns[0]["files"]
    .as_array()
    .unwrap()
    .iter()
    .map(|f| (f["path"].as_str().unwrap(), f["change"].as_str().unwrap()))
    .collect();
  assert_eq!(
    files,
    [
      ("src/util.rs", "deleted"),
      ("src/helpers.rs", "created"),
      ("src/lib.rs", "modified"),
      ("NOTES.md", "deleted"),
      ("docs", "folder_created"),
      ("docs/api.md", "created"),
    ]
  );
  assert_eq!(turns[0]["files"][0]["note"], "moved to src/helpers.rs");
  // Question, answer with four calls, four results, answer.
  assert_eq!(turns[1]["turn"], 7, "{list:#}");
  assert!(list["bytes"].as_u64().unwrap() > 0);

  // A dry run says what would happen and changes nothing.
  let dry = server.ok(
    "session/rewind",
    json!({"turn": 0, "scope": "files", "dry_run": true}),
  );
  fits("rewound.json", &dry);
  assert_eq!(dry["applied"], false);
  assert_eq!(dry["conflicts"], 0);
  assert!(read(&project, "src/lib.rs").contains("newer"));

  // The files only: everything back, the conversation stays.
  let mut events = Vec::new();
  let done = server.call(
    "session/rewind",
    json!({"turn": 0, "scope": "files"}),
    &mut events,
  );
  let done = done["result"].clone();
  fits("rewound.json", &done);
  assert_eq!(done["applied"], true, "{done:#}");
  assert_eq!(done["conversation"], false);
  assert_eq!(read(&project, "src/lib.rs"), "pub fn old() {}\n");
  assert_eq!(read(&project, "src/util.rs"), "fn helper() {}\n");
  assert_eq!(read(&project, "NOTES.md"), "remove me\n");
  assert!(!project.join("src/helpers.rs").exists());
  assert!(!project.join("docs").exists());
  let history = server.ok("session/history", json!({}));
  assert_eq!(history["messages"].as_array().unwrap().len(), 11);
  // Nothing left to undo for those turns.
  let list = server.ok("session/checkpoints", json!({}));
  assert!(
    list["turns"]
      .as_array()
      .unwrap()
      .iter()
      .all(|t| t["files"].as_array().unwrap().is_empty()),
    "{list:#}"
  );

  // The conversation only: back to before the second question, which
  // comes back to be sent again.
  let mut events = Vec::new();
  let done = server.call(
    "session/rewind",
    json!({"turn": 7, "scope": "conversation"}),
    &mut events,
  );
  let done = done["result"].clone();
  fits("rewound.json", &done);
  assert_eq!(done["conversation"], true);
  assert_eq!(done["question"], "rename again");
  assert_eq!(done["messages"], 7);
  // Events and responses travel apart; it may come just after.
  while !events.iter().any(|e| e["type"] == "rewound") {
    let msg = server.next();
    if msg["method"] == "event" {
      events.push(msg["params"].clone());
    }
  }
  let mut event = events
    .iter()
    .find(|e| e["type"] == "rewound")
    .unwrap()
    .clone();
  // The checker here does not merge `$ref` with its siblings; the event
  // is the result with its `type`.
  event.as_object_mut().unwrap().remove("type");
  assert_eq!(event, done);
  let history = server.ok("session/history", json!({}));
  assert_eq!(history["messages"].as_array().unwrap().len(), 7);
  let reply = server.call(
    "session/rewind",
    json!({"turn": 1, "scope": "both"}),
    &mut Vec::new(),
  );
  assert!(
    reply["error"]["message"]
      .as_str()
      .unwrap()
      .contains("no question 1"),
    "{reply}"
  );
}

#[test]
fn a_file_changed_elsewhere_stops_the_rewind_until_the_client_decides() {
  let home = tempfile::tempdir().unwrap();
  let project = home.path().join("app");
  std::fs::create_dir_all(&project).unwrap();
  std::fs::write(project.join("a.txt"), "a1\n").unwrap();
  std::fs::write(project.join("b.txt"), "b1\n").unwrap();
  let (url, _seen) = provider(|req| {
    if after_tools(req) {
      return text("Done.");
    }
    calls(&[
      ("write_file", json!({"path": "a.txt", "content": "a2\n"})),
      ("write_file", json!({"path": "b.txt", "content": "b2\n"})),
    ])
  });
  let mut server = Server::start(home.path(), &project, &url, &[]);
  server.ok("turn/send", json!({"text": "change both"}));
  server.finish_turn(&mut |_| panic!("auto-edit does not ask"));
  // The user edits a.txt by hand.
  std::fs::write(project.join("a.txt"), "by hand\n").unwrap();

  let both = json!({"turn": 0, "scope": "both"});
  let stopped = server.ok("session/rewind", both.clone());
  fits("rewound.json", &stopped);
  assert_eq!(stopped["applied"], false);
  assert_eq!(stopped["conflicts"], 1);
  assert_eq!(stopped["conversation"], false, "nothing at all happens");
  let a = stopped["files"]
    .as_array()
    .unwrap()
    .iter()
    .find(|f| f["path"] == "a.txt")
    .unwrap();
  assert_eq!(a["outcome"], "conflict");
  assert_eq!(a["detail"], "changed by something else since");
  assert_eq!(read(&project, "a.txt"), "by hand\n");
  assert_eq!(read(&project, "b.txt"), "b2\n");
  assert_eq!(
    server.ok("session/history", json!({}))["messages"]
      .as_array()
      .unwrap()
      .len(),
    5
  );

  // Skip: b goes back, a stays, and the conversation goes back too.
  let mut params = both;
  params["conflicts"] = json!("skip");
  let done = server.ok("session/rewind", params);
  fits("rewound.json", &done);
  assert_eq!(done["applied"], true);
  assert_eq!(done["conversation"], true);
  assert_eq!(done["question"], "change both");
  assert_eq!(read(&project, "a.txt"), "by hand\n");
  assert_eq!(read(&project, "b.txt"), "b1\n");
}

#[test]
fn init_proposes_chook_md_for_approval_and_improves_one_that_exists() {
  let home = tempfile::tempdir().unwrap();
  let project = home.path().join("app");
  std::fs::create_dir_all(&project).unwrap();
  std::fs::write(project.join("Makefile"), "test:\n\tcargo test\n").unwrap();
  let (url, seen) = provider(|req| {
    let user = last_user(req);
    // Tool results since the question.
    let results = req["messages"]
      .as_array()
      .unwrap()
      .iter()
      .rev()
      .take_while(|m| m["role"] != "user")
      .filter(|m| m["role"] == "tool")
      .count();
    if !user.starts_with("/init") {
      return text("ok");
    }
    let existing = user.contains("exists already");
    match (existing, results) {
      (false, 0) => calls(&[("read_file", json!({"path": "Makefile"}))]),
      // Anything but the instruction file is refused.
      (false, 1) => {
        calls(&[("write_file", json!({"path": "x.txt", "content": "x"}))])
      }
      (false, 2) => calls(&[(
        "write_file",
        json!({"path": "CHOOK.md", "content": "# app\n\n- Test: `make test`\n"}),
      )]),
      (true, 0) => calls(&[(
        "edit_file",
        json!({"path": "CHOOK.md", "old_text": "make test",
               "new_text": "make test (runs cargo test)"}),
      )]),
      _ => text("Wrote CHOOK.md."),
    }
  });
  // Even in yolo mode the file is shown for approval.
  let mut server =
    Server::start(home.path(), &project, &url, &["--mode", "yolo"]);
  let accepted = server.ok("instructions/init", json!({}));
  fits("accepted.json", &accepted);
  let mut asked = Vec::new();
  server.finish_turn(&mut yes(&mut asked));
  assert_eq!(asked.len(), 1, "{asked:#?}");
  assert_eq!(asked[0]["title"], "write_file CHOOK.md");
  assert!(
    asked[0]["diff"]
      .as_str()
      .unwrap()
      .contains("+- Test: `make test`")
  );
  assert_eq!(read(&project, "CHOOK.md"), "# app\n\n- Test: `make test`\n");
  assert!(!project.join("x.txt").exists());
  {
    let seen = seen.lock().unwrap();
    let first = &seen[0];
    let tools: Vec<&str> = first["tools"]
      .as_array()
      .unwrap()
      .iter()
      .map(|t| t["function"]["name"].as_str().unwrap())
      .collect();
    assert_eq!(
      tools,
      [
        "list_files",
        "read_file",
        "search",
        "write_file",
        "edit_file",
        "multi_edit",
        "update_tasks"
      ]
    );
    let refused = seen
      .iter()
      .flat_map(|r| r["messages"].as_array().unwrap())
      .filter(|m| m["role"] == "tool")
      .filter_map(|m| m["content"].as_str())
      .find(|c| c.contains("only `CHOOK.md` may be changed"));
    assert!(refused.is_some(), "x.txt was not refused");
  }

  // Now that it exists, /init improves it with an edit.
  server.ok("instructions/init", json!({}));
  let mut asked = Vec::new();
  server.finish_turn(&mut yes(&mut asked));
  assert_eq!(asked.len(), 1, "{asked:#?}");
  assert_eq!(asked[0]["title"], "edit_file CHOOK.md");
  assert!(read(&project, "CHOOK.md").contains("(runs cargo test)"));
  {
    let seen = seen.lock().unwrap();
    let prompt = last_user(&seen[seen.len() - 1]);
    assert!(prompt.contains("exists already"), "{prompt}");
  }
  // A normal turn afterwards has every tool again.
  server.ok("turn/send", json!({"text": "hello"}));
  server.finish_turn(&mut |_| panic!("nothing asks"));
  let seen = seen.lock().unwrap();
  let tools = seen[seen.len() - 1]["tools"].as_array().unwrap().len();
  assert!(tools > 6, "{tools}");
}

/// The task list's state as `status` reports it: (title, state).
fn task_states(status: &Value) -> Vec<(String, String)> {
  status["tasks"]
    .as_array()
    .map(|list| {
      list
        .iter()
        .map(|t| {
          let s = |k: &str| t[k].as_str().unwrap_or("").to_string();
          (s("title"), s("state"))
        })
        .collect()
    })
    .unwrap_or_default()
}

#[test]
fn rewinding_the_conversation_takes_the_task_list_back() {
  let home = tempfile::tempdir().unwrap();
  let project = home.path().join("app");
  std::fs::create_dir_all(&project).unwrap();
  let plan = |first: &str| {
    json!({"tasks": [
      {"title": "Read the parser", "state": first},
      {"title": "Fix the off-by-one", "state": "open"},
      {"title": "Run the tests", "state": "open"}
    ]})
  };
  let (url, _seen) = provider(move |req| {
    if after_tools(req) {
      return text("Noted.");
    }
    match last_user(req).as_str() {
      "plan" => calls(&[("update_tasks", plan("in_progress"))]),
      _ => calls(&[("update_tasks", plan("done"))]),
    }
  });
  let mut server = Server::start(home.path(), &project, &url, &[]);
  server.ok("turn/send", json!({"text": "plan"}));
  server.finish_turn(&mut |e| panic!("nothing asks: {e}"));
  server.ok("turn/send", json!({"text": "tick"}));
  server.finish_turn(&mut |e| panic!("nothing asks: {e}"));
  let status = server.ok("status", json!({}));
  assert_eq!(task_states(&status)[0].1, "done", "{status:#}");

  // Back to before the second question: the list as the first left it,
  // reported at once.
  let list = server.ok("session/checkpoints", json!({}));
  let second = list["turns"][1]["turn"].clone();
  let mut events = Vec::new();
  let done = server.call(
    "session/rewind",
    json!({"turn": second, "scope": "conversation"}),
    &mut events,
  );
  assert_eq!(done["result"]["conversation"], true, "{done:#}");
  // Events and responses travel apart; it may come just after.
  let deadline = Instant::now() + LIMIT;
  while !events.iter().any(|e| e["type"] == "tasks_updated") {
    assert!(Instant::now() < deadline, "no tasks_updated: {events:#?}");
    let msg = server.next();
    if msg["method"] == "event" {
      events.push(msg["params"].clone());
    }
  }
  let updated = events.iter().find(|e| e["type"] == "tasks_updated");
  let updated = updated.unwrap();
  assert_eq!(updated["tasks"][0]["state"], "in_progress", "{updated:#}");
  let status = server.ok("status", json!({}));
  let states = task_states(&status);
  assert_eq!(states.len(), 3, "{status:#}");
  assert_eq!(states[0].1, "in_progress", "{status:#}");
  let history = server.ok("session/history", json!({}));
  assert_eq!(history["tasks"][0]["state"], "in_progress", "{history:#}");

  // Back to before the first: no list at all.
  server.ok(
    "session/rewind",
    json!({"turn": 0, "scope": "conversation"}),
  );
  let status = server.ok("status", json!({}));
  assert!(task_states(&status).is_empty(), "{status:#}");
}
