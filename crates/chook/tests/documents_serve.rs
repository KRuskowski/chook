//! Large documents through `chook serve --stdio`, as a desktop app uses
//! them: a large file attached to `turn/send` is indexed (progress
//! events, an attachment with `document`), the model gets an outline and
//! the document tools (only then) and finds passages with page or line
//! references; the documents come back when the conversation is resumed
//! in a new process, are kept for the project (a new conversation finds
//! them) and forgotten; every result fits its JSON Schema in
//! docs/protocol/.
//!
//! Everything runs against a scripted OpenAI-compatible server on a local
//! port, with a throw-away home, config and data folder; no model for
//! meaning search is there, so search matches words (the BM25-only path).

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
      json!({"protocol_version": 1, "client_name": "documents test"}),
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

impl Server {
  /// Reads the events of a turn until it is over; the turn must answer.
  #[track_caller]
  fn turn_events(&mut self) -> Vec<Value> {
    let deadline = Instant::now() + LIMIT;
    let mut events = Vec::new();
    loop {
      assert!(Instant::now() < deadline, "the turn never finished");
      let msg = self.next();
      if msg["method"] != "event" {
        continue;
      }
      let event = msg["params"].clone();
      let done = event["type"] == "turn_finished";
      if done {
        assert_eq!(event["outcome"], "answer", "{event}");
      }
      events.push(event);
      if done {
        return events;
      }
    }
  }

  /// Sends a message (with files) and returns the turn's events.
  #[track_caller]
  fn ask(&mut self, text: &str, files: Value) -> Vec<Value> {
    let reply = self.call(
      "turn/send",
      json!({"text": text, "attachments": files}),
      &mut Vec::new(),
    );
    assert!(reply["error"].is_null(), "{reply}");
    self.turn_events()
  }
}

/// A Markdown handbook of about 120 KB with one fact deep inside.
fn handbook() -> String {
  let mut md = String::from("# Handbook\n\nHow this team works.\n\n");
  for i in 0..40 {
    md.push_str(&format!("## Section {i}\n\n"));
    for p in 0..6 {
      let words: Vec<String> = (0..80)
        .map(|w| format!("filler{}x{}", i, (p + w) % 17))
        .collect();
      md.push_str(&format!("{}.\n\n", words.join(" ")));
    }
    if i == 27 {
      md.push_str("Invoices are paid within thirty days of receipt.\n\n");
    }
  }
  md
}

fn tool_names(req: &Value) -> Vec<String> {
  req["tools"]
    .as_array()
    .into_iter()
    .flatten()
    .filter_map(|t| t["function"]["name"].as_str().map(str::to_string))
    .collect()
}

/// The model: searches the documents when it has the tool and no result
/// yet, then answers with what it found; otherwise says hello.
fn router(req: &Value) -> Vec<Value> {
  let msgs = messages(req);
  let last_user = msgs.iter().rposition(|m| m["role"] == "user").unwrap_or(0);
  let results: Vec<&Value> = msgs[last_user..]
    .iter()
    .filter(|m| m["role"] == "tool")
    .collect();
  let asks = msgs[last_user]["content"].to_string().contains("invoices");
  if asks
    && results.is_empty()
    && tool_names(req).contains(&"search_document".to_string())
  {
    return calls(&[(
      "s1",
      "search_document",
      json!({"query": "invoices paid days"}),
    )]);
  }
  if !results.is_empty() {
    return text("Within thirty days (handbook.md, Section 27).");
  }
  text("Hello.")
}

fn scratch() -> (tempfile::TempDir, PathBuf, PathBuf) {
  let tmp = tempfile::Builder::new()
    .prefix("chook-documents-")
    .tempdir()
    .unwrap();
  let home = std::fs::canonicalize(tmp.path()).unwrap();
  let project = home.join("project");
  std::fs::create_dir_all(&project).unwrap();
  std::fs::write(project.join("notes.txt"), "a small file\n").unwrap();
  std::fs::write(home.join("config.toml"), "").unwrap();
  (tmp, home, project)
}

#[test]
fn a_large_file_is_indexed_searched_kept_and_forgotten() {
  let (_tmp, home, project) = scratch();
  let (url, seen) = provider(router);
  let mut server = Server::start(&home, &project, &url, &[]);
  let reqs = |from: usize| seen.lock().unwrap()[from..].to_vec();

  // No documents yet: no document tools.
  server.ask("hi", json!([]));
  let first = reqs(0);
  assert!(!tool_names(&first[0]).contains(&"search_document".into()));
  assert!(tool_names(&first[0]).contains(&"read_file".into()));
  let list = server.ok("documents/list", json!({}));
  fits("document-list.json", &list);
  assert_eq!(list["documents"], json!([]));
  assert_eq!(list["enabled"], json!(true));

  // A large file: indexed before the question goes in.
  let before = seen.lock().unwrap().len();
  let data = chook_core::attach::encode_base64(handbook().as_bytes());
  let events = server.ask(
    "When are invoices paid?",
    json!([{"name": "handbook.md", "data": data}]),
  );
  let kinds: Vec<&str> =
    events.iter().map(|e| e["type"].as_str().unwrap()).collect();
  let indexing = kinds.iter().position(|k| *k == "document_indexing");
  let indexed = kinds.iter().position(|k| *k == "document_indexed");
  let user = kinds.iter().position(|k| *k == "user_message");
  assert!(indexing < indexed && indexed < user, "{kinds:?}");
  for e in events.iter().filter(|e| {
    matches!(
      e["type"].as_str(),
      Some("document_indexing" | "document_indexed" | "user_message")
    )
  }) {
    fits("event.json", e);
  }
  let info = &events[indexed.unwrap()]["document"];
  assert_eq!(info["name"], "handbook.md");
  assert_eq!(info["format"], "markdown");
  assert_eq!(info["scope"], "conversation");
  assert_eq!(info["vectors"], json!(false));
  let attachment = &events[user.unwrap()]["attachments"][0];
  assert_eq!(attachment["document"]["id"], info["id"]);
  assert!(
    attachment["tokens"].as_u64().unwrap() < 2000,
    "{attachment}"
  );
  // The model got the outline and the tools, not the text.
  let asked = reqs(before);
  let sent = asked[0]["messages"].to_string();
  assert!(
    sent.contains("<document name=\\\"handbook.md\\\""),
    "{sent}"
  );
  assert!(sent.contains("Section 27 (line"), "the outline");
  assert!(!sent.contains("Invoices are paid"), "not the passage");
  let names = tool_names(&asked[0]);
  assert!(names.contains(&"search_document".into()), "{names:?}");
  assert!(names.contains(&"read_document".into()), "{names:?}");
  let system = asked[0]["messages"][0]["content"].as_str().unwrap();
  assert!(system.contains("## Documents"), "{system}");
  // The search found the passage, with its lines and section.
  let found = tool_result(&asked, "s1");
  assert!(
    found.contains("Invoices are paid within thirty days"),
    "{found}"
  );
  assert!(found.contains("[handbook.md · lines "), "{found}");
  assert!(found.contains("Handbook › Section 27"), "{found}");
  assert!(found.contains("(by words only)"), "{found}");
  let line = events
    .iter()
    .find(|e| e["type"] == "tool_finished" && e["tool"] == "search_document")
    .unwrap();
  assert!(
    line["detail"].as_str().unwrap().contains("passage"),
    "{line}"
  );
  let history = server.ok("session/history", json!({}));
  fits("history.json", &history);
  let conv = history["id"].as_str().unwrap().to_string();
  let listed = server.ok("documents/list", json!({}));
  fits("document-list.json", &listed);
  assert_eq!(listed["documents"][0]["in_conversation"], json!(true));
  drop(server);

  // A new process continues the conversation: the document is there.
  let mut server = Server::start(&home, &project, &url, &[]);
  let resumed = server.ok("session/resume", json!({"id": conv}));
  assert_eq!(resumed["id"], json!(conv));
  let listed = server.ok("documents/list", json!({}));
  assert_eq!(listed["documents"][0]["name"], "handbook.md");
  assert_eq!(listed["documents"][0]["in_conversation"], json!(true));
  let before = seen.lock().unwrap().len();
  server.ask("and again", json!([]));
  let again = reqs(before);
  assert!(tool_names(&again[0]).contains(&"search_document".into()));

  // Kept for the project: a new conversation finds it.
  let kept = server.ok("documents/keep", json!({"document": "handbook.md"}));
  fits("document-result.json", &kept);
  assert_eq!(kept["document"]["scope"], "project");
  server.ok("session/new", json!({}));
  let listed = server.ok("documents/list", json!({}));
  assert_eq!(listed["documents"][0]["scope"], "project");
  assert_eq!(listed["documents"][0]["in_conversation"], json!(false));
  let before = seen.lock().unwrap().len();
  server.ask("When are invoices paid?", json!([]));
  let later = reqs(before);
  let system = later[0]["messages"][0]["content"].as_str().unwrap();
  assert!(
    system.contains("Documents kept for later conversations:\n- handbook.md"),
    "{system}"
  );
  assert!(tool_result(&later, "s1").contains("thirty days"));

  // Plan mode: still searchable, nothing to write.
  server.ok("mode/set", json!({"mode": "plan"}));
  let before = seen.lock().unwrap().len();
  server.ask("hi", json!([]));
  let plan = tool_names(&reqs(before)[0]);
  assert!(plan.contains(&"search_document".into()), "{plan:?}");
  assert!(!plan.contains(&"write_file".into()), "{plan:?}");

  // Forgotten: gone, and so are the tools.
  let unknown = server.call(
    "documents/forget",
    json!({"document": "nope.md"}),
    &mut Vec::new(),
  );
  assert_eq!(unknown["error"]["code"], json!(-32000), "{unknown}");
  let gone = server.ok("documents/forget", json!({"document": "handbook.md"}));
  fits("document-result.json", &gone);
  assert_eq!(
    server.ok("documents/list", json!({}))["documents"],
    json!([])
  );
  let before = seen.lock().unwrap().len();
  server.ask("hi", json!([]));
  assert!(!tool_names(&reqs(before)[0]).contains(&"search_document".into()));
}
