//! The instruction files through `chook serve --stdio`, as the desktop
//! app's editor uses them: `instructions/list`, `instructions/read` and
//! `instructions/write`, each result checked against its JSON Schema in
//! docs/protocol/; a write over a change made elsewhere is refused; and
//! what was written is in the system prompt of the next turn. On Linux
//! the engine runs under Landlock, so the user's own file is written by
//! the supervisor; on Windows in an AppContainer, with the file sealed.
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

/// The system prompt of a request.
fn system(req: &Value) -> String {
  req["messages"][0]["content"]
    .as_str()
    .unwrap_or("")
    .to_string()
}

/// Sends `text` as a turn and returns the system prompt the provider got
/// for it.
#[track_caller]
fn turn(server: &mut Server, seen: &Mutex<Vec<Value>>, text: &str) -> String {
  let before = seen.lock().unwrap().len();
  server.ok("turn/send", json!({"text": text}));
  server.finish_turn(&mut |_| panic!("nothing should ask"));
  let seen = seen.lock().unwrap();
  assert!(seen.len() > before, "no request for {text}");
  system(&seen[seen.len() - 1])
}

fn error_code(reply: &Value) -> i64 {
  reply["error"]["code"].as_i64().unwrap_or(0)
}

#[test]
fn instructions_are_listed_read_written_and_used_from_the_next_turn() {
  let home = tempfile::tempdir().unwrap();
  let project = home.path().join("app");
  std::fs::create_dir_all(project.join("src")).unwrap();
  std::fs::write(project.join("src/CHOOK.md"), "Comment in English.\n")
    .unwrap();
  let (url, seen) = provider(|_| text("ok"));
  let mut server =
    Server::start(home.path(), &project.join("src"), &url, &["--root", ".."]);
  let global_file = home.path().join("CHOOK.md");

  let first = turn(&mut server, &seen, "hello");
  assert!(first.contains("Comment in English."), "{first}");
  assert!(!first.contains("Answer in German."));

  // The list: the user's file and the project's, also when missing.
  let list = server.ok("instructions/list", json!({}));
  fits("instructions-list.json", &list);
  assert_eq!(list["enabled"], true);
  assert_eq!(list["limit"], 32768);
  let files = list["files"].as_array().unwrap();
  let ids: Vec<&str> =
    files.iter().map(|f| f["id"].as_str().unwrap()).collect();
  assert_eq!(ids, ["global", "CHOOK.md", "src/CHOOK.md"]);
  assert_eq!(files[0]["scope"], "global");
  assert_eq!(files[0]["author"], "user");
  assert_eq!(files[0]["editable"], true, "{list}");
  assert_eq!(files[1]["scope"], "project");
  assert_eq!(files[1]["author"], "repository");
  assert_eq!(files[1]["exists"], false);
  assert_eq!(files[2]["scope"], "folder");
  assert_eq!(files[2]["loaded"], true);
  assert_eq!(files[2]["size"], 20);

  // The user's own file: read, written.
  let read = server.ok("instructions/read", json!({"file": "global"}));
  fits("instructions-text.json", &read);
  assert_eq!(read["text"], "");
  let saved = server.ok(
    "instructions/write",
    json!({"file": "global", "text": "Answer in German.\n",
           "revision": read["revision"]}),
  );
  fits("instructions-written.json", &saved);
  assert_eq!(saved["saved"], true, "{saved}");
  assert_eq!(saved["file"]["loaded"], true);
  assert!(
    saved["note"]
      .as_str()
      .unwrap()
      .contains("from your next message"),
    "{saved}"
  );
  assert_eq!(
    std::fs::read_to_string(&global_file).unwrap(),
    "Answer in German.\n"
  );

  // Changed elsewhere meanwhile: not written; the answer has the text
  // as it is now and its revision, to overwrite it knowingly.
  std::fs::write(&global_file, "Answer in French.\n").unwrap();
  let clash = server.ok(
    "instructions/write",
    json!({"file": "global", "text": "Answer in Dutch.\n",
           "revision": saved["revision"]}),
  );
  fits("instructions-written.json", &clash);
  assert_eq!(clash["saved"], false);
  assert_eq!(clash["current"], "Answer in French.\n");
  assert_eq!(
    std::fs::read_to_string(&global_file).unwrap(),
    "Answer in French.\n"
  );
  let over = server.ok(
    "instructions/write",
    json!({"file": "global", "text": "Answer in German.\n",
           "revision": clash["revision"]}),
  );
  assert_eq!(over["saved"], true);

  // The project's file: the engine writes it, without asking.
  let read = server.ok("instructions/read", json!({"file": "CHOOK.md"}));
  let saved = server.ok(
    "instructions/write",
    json!({"file": "CHOOK.md", "text": "Use tabs.\n",
           "revision": read["revision"]}),
  );
  assert_eq!(saved["saved"], true);
  assert_eq!(
    std::fs::read_to_string(project.join("CHOOK.md")).unwrap(),
    "Use tabs.\n"
  );
  let audit =
    std::fs::read_to_string(home.path().join("data/audit.log")).unwrap();
  let edits: Vec<Value> = audit
    .lines()
    .map(|l| serde_json::from_str::<Value>(l).unwrap())
    .filter(|l| l["tool"] == "edit_instructions")
    .collect();
  assert_eq!(edits.len(), 3, "{audit}");
  assert_eq!(edits[2]["paths"][0], "CHOOK.md");

  // Refused: a file that is not one of the session's, a text over the
  // limit, a write without the revision.
  let reply = server.call(
    "instructions/read",
    json!({"file": "../outside.md"}),
    &mut Vec::new(),
  );
  assert_eq!(error_code(&reply), -32000, "{reply}");
  let reply = server.call(
    "instructions/write",
    json!({"file": "CHOOK.md", "text": "x".repeat(32769),
           "revision": saved["revision"]}),
    &mut Vec::new(),
  );
  assert_eq!(error_code(&reply), -32000, "{reply}");
  assert!(
    reply["error"]["message"]
      .as_str()
      .unwrap()
      .contains("too long")
  );
  let reply = server.call(
    "instructions/write",
    json!({"file": "CHOOK.md", "text": "x"}),
    &mut Vec::new(),
  );
  assert_eq!(error_code(&reply), -32602, "{reply}");

  // The next turn has both, the user's first, marked as the user's.
  let next = turn(&mut server, &seen, "again");
  let user = next.find("# Instructions from the user").expect("user's");
  let repo = next
    .find("# Instructions from the repository (CHOOK.md)")
    .expect("project's");
  assert!(user < repo, "{next}");
  assert!(next.contains("Answer in German."));
  assert!(next.contains("Use tabs."));
  let status = server.ok("status", json!({}));
  let shown = status["memory"]["instructions"].as_array().unwrap();
  assert_eq!(shown.len(), 3, "{status}");
  assert_eq!(shown[1], "CHOOK.md");
}

#[test]
fn instructions_can_be_edited_when_the_session_does_not_use_them() {
  let home = tempfile::tempdir().unwrap();
  let project = home.path().join("app");
  std::fs::create_dir_all(&project).unwrap();
  let (url, seen) = provider(|_| text("ok"));
  let mut server = Server::start(home.path(), &project, &url, &["--no-memory"]);
  let list = server.ok("instructions/list", json!({}));
  fits("instructions-list.json", &list);
  assert_eq!(list["enabled"], false);
  assert!(list["off"].is_string(), "{list}");
  let read = server.ok("instructions/read", json!({"file": "CHOOK.md"}));
  let saved = server.ok(
    "instructions/write",
    json!({"file": "CHOOK.md", "text": "Use tabs.",
           "revision": read["revision"]}),
  );
  assert_eq!(saved["saved"], true);
  assert_eq!(saved["file"]["loaded"], false);
  assert!(
    saved["note"]
      .as_str()
      .unwrap()
      .contains("off in this session")
  );
  let next = turn(&mut server, &seen, "hi");
  assert!(!next.contains("Use tabs."), "{next}");
}

#[test]
fn files_of_other_tools_are_read_once_and_marked_as_theirs() {
  let home = tempfile::tempdir().unwrap();
  let project = home.path().join("app");
  std::fs::create_dir_all(&project).unwrap();
  std::fs::write(project.join("AGENTS.md"), "Run make test.\n").unwrap();
  std::fs::write(
    project.join("CLAUDE.md"),
    "@AGENTS.md\n\nUse the Bash tool for make lint.\n",
  )
  .unwrap();
  // A copy of AGENTS.md: read once.
  std::fs::write(project.join("GEMINI.md"), "Run make test.\n").unwrap();
  // The user's file for Claude Code: only because the config names it,
  // and read before the sandbox lock hides the home folder.
  let claude = home.path().join(".claude/CLAUDE.md");
  std::fs::create_dir_all(claude.parent().unwrap()).unwrap();
  std::fs::write(&claude, "Answer in German.\n").unwrap();
  std::fs::write(
    home.path().join("config.toml"),
    "[memory]\nuser_instruction_files = [\"~/.claude/CLAUDE.md\"]\n",
  )
  .unwrap();
  let (url, seen) = provider(|_| text("ok"));
  let mut server = Server::start(home.path(), &project, &url, &[]);

  let first = turn(&mut server, &seen, "hello");
  assert_eq!(first.matches("Run make test.").count(), 1, "{first}");
  assert!(first.contains("# Instructions from the repository (AGENTS.md)\n"));
  assert!(first.contains(
    "# Instructions from the repository (CLAUDE.md), written for Claude Code"
  ));
  assert!(first.contains("refer to Claude Code, not to your tools"));
  assert!(first.contains("Use the Bash tool for make lint."));
  assert!(!first.contains("@AGENTS.md"), "{first}");
  let sep = std::path::MAIN_SEPARATOR;
  let users = format!(
    "# Instructions from the user (~{sep}.claude{sep}CLAUDE.md), written \
     for Claude Code"
  );
  assert!(first.contains(&users), "{first}");
  assert!(first.contains("Answer in German."));

  let list = server.ok("instructions/list", json!({}));
  fits("instructions-list.json", &list);
  let rows: Vec<(String, String, bool)> = list["files"]
    .as_array()
    .unwrap()
    .iter()
    .map(|f| {
      (
        f["path"].as_str().unwrap().to_string(),
        f["tool"].as_str().unwrap().to_string(),
        f["loaded"].as_bool().unwrap(),
      )
    })
    .collect();
  let sep = std::path::MAIN_SEPARATOR;
  let claude_shown = format!("~{sep}.claude{sep}CLAUDE.md");
  // The user's CHOOK.md lies next to the config file.
  let global = format!("~{sep}CHOOK.md");
  let want: Vec<(String, String, bool)> = [
    (global.as_str(), "chook", false),
    ("CHOOK.md", "chook", false),
    (claude_shown.as_str(), "claude_code", true),
    ("AGENTS.md", "agents", true),
    ("CLAUDE.md", "claude_code", true),
    ("GEMINI.md", "gemini", false),
  ]
  .iter()
  .map(|(p, t, l)| (p.to_string(), t.to_string(), *l))
  .collect();
  assert_eq!(rows, want, "{list}");
  let files = list["files"].as_array().unwrap();
  assert_eq!(
    files[5]["not_loaded"],
    "it holds the same as AGENTS.md, which is in use"
  );
  assert_eq!(files[2]["editable"], false);
  assert_eq!(files[3]["editable"], true);
  let status = server.ok("status", json!({}));
  let shown = status["memory"]["instructions"].as_array().unwrap();
  assert_eq!(
    shown,
    &[json!(claude_shown), json!("AGENTS.md"), json!("CLAUDE.md")]
  );
}
