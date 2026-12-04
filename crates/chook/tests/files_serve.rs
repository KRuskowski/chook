//! Files the user opens and saves in the desktop app's editor, through
//! `chook serve --stdio`: `files/read` and `files/write`, each result
//! checked against its JSON Schema in docs/protocol/. A save keeps the
//! file's CRLF endings, goes into the checkpoint of the conversation's
//! latest question (so rewinding it puts the file back), is refused
//! over a change made elsewhere, and obeys the user's permission rules
//! that deny reading or changing a path; the mode does not stop it, as
//! the mode is about the model.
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
      json!({"protocol_version": 1, "client_name": "files test"}),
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

/// Sends a request and returns its error message, expecting one.
#[track_caller]
fn error(server: &mut Server, method: &str, params: Value) -> String {
  let reply = server.call(method, params, &mut Vec::new());
  assert!(reply["result"].is_null(), "{method}: {reply}");
  reply["error"]["message"].as_str().unwrap_or("").to_string()
}

/// A project with a CRLF source file, a folder the rules keep closed,
/// one they keep from being changed, and a file of secrets.
fn project(home: &Path) -> std::path::PathBuf {
  let project = home.join("app");
  for dir in ["src", "private", "locked"] {
    std::fs::create_dir_all(project.join(dir)).unwrap();
  }
  std::fs::write(project.join("src/lib.rs"), "fn a() {}\r\nfn b() {}\r\n")
    .unwrap();
  std::fs::write(project.join("private/notes.md"), "mine\n").unwrap();
  std::fs::write(project.join("locked/api.md"), "# API\n").unwrap();
  std::fs::write(project.join(".env"), "TOKEN=x\n").unwrap();
  std::fs::write(
    home.join("config.toml"),
    "[permissions]\ndeny = [\"read:private/**\", \"edit:locked/**\"]\n",
  )
  .unwrap();
  project
}

#[test]
fn a_saved_file_keeps_its_line_endings_and_is_rewound_with_its_question() {
  let home = tempfile::tempdir().unwrap();
  let project = project(home.path());
  let (url, _seen) = provider(|_| text("Hi."));
  let mut server = Server::start(home.path(), &project, &url, &[]);

  let read = server.ok("files/read", json!({"path": "src/lib.rs"}));
  fits("file-text.json", &read);
  assert_eq!(read["path"], "src/lib.rs");
  assert_eq!(read["text"], "fn a() {}\nfn b() {}\n");
  assert_eq!(read["crlf"], true);
  assert_eq!(read["editable"], true);
  assert_eq!(read["size"], 22);

  // Before the first question: saved, but no checkpoint keeps it.
  let first = server.ok(
    "files/write",
    json!({"path": "src/lib.rs", "text": "fn a() {}\nfn b() { 1 }\n",
           "revision": read["revision"]}),
  );
  fits("file-written.json", &first);
  assert_eq!(first["saved"], true, "{first}");
  assert!(first["checkpoint"].is_null(), "{first}");
  let note = first["note"].as_str().unwrap();
  assert!(note.contains("no question yet"), "{note}");
  let on_disk = std::fs::read_to_string(project.join("src/lib.rs")).unwrap();
  assert_eq!(on_disk, "fn a() {}\r\nfn b() { 1 }\r\n", "CRLF kept");

  // After a question: kept in its checkpoint.
  server.ok("turn/send", json!({"text": "hello"}));
  server.finish_turn(&mut |e| json!({"id": e["id"], "decision": "yes"}));
  let mut events = Vec::new();
  let reply = server.call(
    "files/write",
    json!({"path": "src/lib.rs", "text": "fn c() {}\n",
           "revision": first["revision"]}),
    &mut events,
  );
  let saved = reply["result"].clone();
  fits("file-written.json", &saved);
  assert_eq!(saved["saved"], true, "{saved}");
  let turn = saved["checkpoint"].as_u64().expect("kept in a checkpoint");
  let recorded = events
    .iter()
    .find(|e| e["type"] == "checkpoint_recorded")
    .expect("checkpoint_recorded");
  assert_eq!(recorded["turn"], turn);
  assert_eq!(recorded["files"], json!(["src/lib.rs"]));
  let list = server.ok("session/checkpoints", json!({}));
  let listed = list["turns"]
    .as_array()
    .unwrap()
    .iter()
    .find(|t| t["turn"] == turn)
    .expect("the question");
  assert_eq!(listed["files"][0]["path"], "src/lib.rs");
  assert_eq!(listed["files"][0]["change"], "modified");

  // Rewinding the question's files puts the file back.
  let rewound =
    server.ok("session/rewind", json!({"turn": turn, "scope": "files"}));
  assert_eq!(rewound["applied"], true, "{rewound}");
  let back = std::fs::read_to_string(project.join("src/lib.rs")).unwrap();
  assert_eq!(back, "fn a() {}\r\nfn b() { 1 }\r\n");
}

#[test]
fn a_save_over_a_change_made_elsewhere_is_refused_with_the_text_now() {
  let home = tempfile::tempdir().unwrap();
  let project = project(home.path());
  let (url, _seen) = provider(|_| text("Hi."));
  let mut server = Server::start(home.path(), &project, &url, &[]);
  let read = server.ok("files/read", json!({"path": "src/lib.rs"}));
  std::fs::write(project.join("src/lib.rs"), "changed elsewhere\n").unwrap();
  let refused = server.ok(
    "files/write",
    json!({"path": "src/lib.rs", "text": "mine\n",
           "revision": read["revision"]}),
  );
  fits("file-written.json", &refused);
  assert_eq!(refused["saved"], false);
  assert_eq!(refused["current"], "changed elsewhere\n");
  let on_disk = std::fs::read_to_string(project.join("src/lib.rs")).unwrap();
  assert_eq!(on_disk, "changed elsewhere\n", "nothing written");
  // Overwriting: the revision the conflict answered with.
  let saved = server.ok(
    "files/write",
    json!({"path": "src/lib.rs", "text": "mine\n",
           "revision": refused["revision"]}),
  );
  assert_eq!(saved["saved"], true, "{saved}");
  let on_disk = std::fs::read_to_string(project.join("src/lib.rs")).unwrap();
  assert_eq!(on_disk, "mine\n");
}

#[test]
fn deny_rules_secrets_and_the_outside_are_obeyed_but_not_the_mode() {
  let home = tempfile::tempdir().unwrap();
  let project = project(home.path());
  let (url, _seen) = provider(|_| text("Hi."));
  let mut server = Server::start(home.path(), &project, &url, &[]);

  let why = error(
    &mut server,
    "files/read",
    json!({"path": "private/notes.md"}),
  );
  assert!(why.contains("read:private/**"), "{why}");
  let why = error(&mut server, "files/read", json!({"path": ".env"}));
  assert!(why.contains("secrets"), "{why}");
  let why = error(&mut server, "files/read", json!({"path": "../config.toml"}));
  assert!(why.contains("outside") || why.contains("denied"), "{why}");

  // A file the rules keep from being changed opens read-only.
  let locked = server.ok("files/read", json!({"path": "locked/api.md"}));
  fits("file-text.json", &locked);
  assert_eq!(locked["editable"], false);
  let not = locked["not_editable"].as_str().unwrap();
  assert!(not.contains("edit:locked/**"), "{not}");
  let why = error(
    &mut server,
    "files/write",
    json!({"path": "locked/api.md", "text": "# Mine\n",
           "revision": locked["revision"]}),
  );
  assert!(why.contains("edit:locked/**"), "{why}");
  let on_disk = std::fs::read_to_string(project.join("locked/api.md")).unwrap();
  assert_eq!(on_disk, "# API\n");

  // Plan mode keeps the model from changing files, not the user.
  server.ok("mode/set", json!({"mode": "plan"}));
  let read = server.ok("files/read", json!({"path": "src/lib.rs"}));
  assert_eq!(read["editable"], true);
  let saved = server.ok(
    "files/write",
    json!({"path": "src/lib.rs", "text": "fn a() {}\n",
           "revision": read["revision"]}),
  );
  assert_eq!(saved["saved"], true, "{saved}");
}

/// A small Word document, made here: one heading, one paragraph.
fn docx() -> Vec<u8> {
  use std::io::Write;
  let mut w = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
  let opts = zip::write::SimpleFileOptions::default();
  let w_ns = "xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/\
              2006/main\"";
  let parts = [
    (
      "_rels/.rels",
      "<Relationships><Relationship Id=\"r1\" Type=\"http://x/\
       officeDocument\" Target=\"word/document.xml\"/></Relationships>"
        .to_string(),
    ),
    (
      "word/document.xml",
      format!(
        "<w:document {w_ns}><w:body><w:p><w:pPr><w:outlineLvl w:val=\"0\"/>\
         </w:pPr><w:r><w:t>Minutes</w:t></w:r></w:p><w:p><w:r><w:t>We \
         agreed on the plan.</w:t></w:r></w:p></w:body></w:document>"
      ),
    ),
  ];
  for (name, text) in parts {
    w.start_file(name, opts).unwrap();
    w.write_all(text.as_bytes()).unwrap();
  }
  w.finish().unwrap().into_inner()
}

#[test]
fn an_office_document_opens_converted_and_read_only() {
  let home = tempfile::tempdir().unwrap();
  let project = project(home.path());
  let bytes = docx();
  std::fs::write(project.join("minutes.docx"), &bytes).unwrap();
  let (url, _seen) = provider(|_| text("Hi."));
  let mut server = Server::start(home.path(), &project, &url, &[]);

  let read = server.ok("files/read", json!({"path": "minutes.docx"}));
  fits("file-text.json", &read);
  let t = read["text"].as_str().unwrap();
  assert!(t.contains("# Minutes\n\nWe agreed on the plan."), "{t}");
  assert!(
    t.starts_with("[minutes.docx: a Word document (.docx)"),
    "{t}"
  );
  assert_eq!(read["editable"], false);
  let not = read["not_editable"].as_str().unwrap();
  assert!(
    not.starts_with("converted from .docx — edit the original in Word"),
    "{not}"
  );
  // A save would put text over the document: refused.
  let why = error(
    &mut server,
    "files/write",
    json!({"path": "minutes.docx", "text": "# Mine\n",
           "revision": read["revision"]}),
  );
  assert!(why.contains("edit the original in Word"), "{why}");
  assert_eq!(std::fs::read(project.join("minutes.docx")).unwrap(), bytes);
}
