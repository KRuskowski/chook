//! Helper workspaces through `chook serve --stdio`, as a GUI uses them:
//! a project of two repositories, a helper that changes both, and the
//! `workspaces/*` methods (each result checked against its JSON Schema in
//! docs/protocol/): list and get with per-repository diffstats, the
//! registry across a restart (and a workspace left without a record),
//! rename, resume, one approval for the merge of both repositories in
//! their configured order, drop with the helper's memory notes, prune.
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

/// How long a turn, a merge or waiting for a workspace's state may take
/// in all, and chook may stay silent meanwhile. Helpers start slowly on a
/// busy machine (each creates its memory layers, which flushes some forty
/// files), so this only stops a test that hangs; chook ending fails at
/// once.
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
      json!({"protocol_version": 1, "client_name": "workspaces test"}),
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

fn repo(dir: &Path, file: &str, text: &str) {
  std::fs::create_dir_all(dir).unwrap();
  tgit(dir, &["init", "-q", "-b", "main"]);
  tgit(dir, &["config", "user.name", "Test Person"]);
  tgit(dir, &["config", "user.email", "test@example.com"]);
  tgit(dir, &["config", "commit.gpgsign", "false"]);
  // Line endings as written, whatever the system git config says.
  tgit(dir, &["config", "core.autocrlf", "false"]);
  std::fs::write(dir.join(file), text).unwrap();
  tgit(dir, &["add", "-A"]);
  tgit(dir, &["commit", "-q", "-m", "initial"]);
}

/// A scratch home with a folder `shop` holding the repositories `api`
/// and `web` (web is merged first), and a config that keeps workspaces in
/// the home.
fn scratch() -> (tempfile::TempDir, PathBuf, PathBuf) {
  let tmp = tempfile::Builder::new()
    .prefix("chook-workspaces-")
    .tempdir()
    .unwrap();
  // Not std's form: on Windows that is `\\?\C:\...`, which is not the
  // form chook shows (and so never shown as `~`).
  let home = chook_core::paths::canonical(tmp.path()).unwrap();
  let shop = home.join("shop");
  repo(&shop.join("api"), "lib.rs", API_BEFORE);
  repo(&shop.join("web"), "index.html", WEB_BEFORE);
  std::fs::create_dir_all(shop.join(".chook")).unwrap();
  std::fs::write(
    shop.join(".chook/config.toml"),
    "[workspace]\norder = [\"web\", \"api\"]\n",
  )
  .unwrap();
  std::fs::write(
    home.join("config.toml"),
    // Merged workspaces stay, so that the test can look at one.
    format!(
      "workspaces_dir = '{}'\n[helpers]\nkeep_merged = true\n",
      home.join("ws").display()
    ),
  )
  .unwrap();
  (tmp, home, shop)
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

const API_BEFORE: &str = "pub fn price() -> u32 { 1 }\n";
const API_AFTER: &str = "pub fn price() -> u32 { 2 }\n";
const WEB_BEFORE: &str = "<p>price</p>\n";
const WEB_AFTER: &str = "<p>price: 2</p>\n";
const WEB_RESUMED: &str = "<p>price: 2 EUR</p>\n";
const HELPER_TASK: &str = "HELPER: show the new price in api and web";
const RESUME_TASK: &str = "RESUME: add the currency in web";
/// A question of the parent whose answer waits until [`HELD`] is let go.
const HOLD: &str = "HOLD: think a while";

/// Holds the answer to [`HOLD`] while true.
static HELD: std::sync::atomic::AtomicBool =
  std::sync::atomic::AtomicBool::new(true);

/// The parent spawns a helper over both repositories and waits for it;
/// the helper keeps a note, tries a source repository, and changes both
/// clones; resumed, it changes web again.
fn script(source: PathBuf) -> impl Fn(&Value) -> Vec<Value> + Send + Sync {
  move |req: &Value| {
    let (_, results) = position(req);
    if is_helper(req) {
      if last_user(req) == RESUME_TASK {
        return match results {
          0 => calls(&[(
            "r_edit",
            "edit_file",
            json!({"path": "web/index.html", "old_text": "price: 2",
                   "new_text": "price: 2 EUR"}),
          )]),
          _ => text("Added the currency."),
        };
      }
      return match results {
        0 => calls(&[
          (
            "h_note",
            "remember",
            json!({"name": "price-lives-in-api",
                   "description": "The web page shows what api computes",
                   "body": "Seen while changing the price."}),
          ),
          (
            "h_source",
            "read_file",
            json!({"path": source.join("api/lib.rs").display().to_string()}),
          ),
          (
            "h_api",
            "edit_file",
            json!({"path": "api/lib.rs", "old_text": "{ 1 }",
                   "new_text": "{ 2 }"}),
          ),
          (
            "h_web",
            "edit_file",
            json!({"path": "web/index.html", "old_text": "<p>price</p>",
                   "new_text": "<p>price: 2</p>"}),
          ),
        ]),
        _ => text("Changed api/lib.rs and web/index.html."),
      };
    }
    if last_user(req) == HOLD {
      let deadline = Instant::now() + LIMIT;
      while HELD.load(std::sync::atomic::Ordering::SeqCst)
        && Instant::now() < deadline
      {
        thread::sleep(Duration::from_millis(10));
      }
      return text("Thought it over.");
    }
    match results {
      0 => calls(&[(
        "p_spawn",
        "spawn_agent",
        json!({"task": HELPER_TASK, "name": "price", "short_name": "price"}),
      )]),
      1 => calls(&[("p_wait", "wait_agents", json!({}))]),
      _ => text("The helper is done."),
    }
  }
}

fn landlock_available() -> bool {
  cfg!(target_os = "linux")
    && std::fs::read_to_string("/sys/kernel/security/lsm")
      .is_ok_and(|l| l.contains("landlock"))
}

/// The one workspace of `list`, after checking the list's schema.
fn only(list: &Value) -> Value {
  fits("workspace-list.json", list);
  let all = list["workspaces"].as_array().unwrap();
  assert_eq!(all.len(), 1, "{list:#}");
  all[0].clone()
}

/// `workspaces/list` until the workspace is `state` and no helper works
/// in it.
#[track_caller]
fn wait_for(server: &mut Server, state: &str) -> Value {
  let deadline = Instant::now() + LIMIT;
  loop {
    let w = only(&server.ok("workspaces/list", json!({})));
    if w["state"] == state && w["live"] == false {
      return w;
    }
    assert!(Instant::now() < deadline, "never {state}: {w:#}");
    thread::sleep(Duration::from_millis(200));
  }
}

// The test.

#[test]
fn a_workspace_of_two_repositories_from_spawn_to_prune() {
  let (_tmp, home, shop) = scratch();
  let (url, seen) = provider(script(shop.clone()));
  let flags = ["--mode", "auto-edit", "--allow", "spawn"];
  let mut server = Server::start(&home, &shop, &url, &flags);
  let mut no_approvals = |e: &Value| -> Value {
    panic!("unexpected approval request {e}");
  };

  // The helper works in a copy of both repositories, locked into it.
  server.ok("turn/send", json!({"text": "delegate"}));
  server.finish_turn(&mut no_approvals);
  let reqs = seen.lock().unwrap().clone();
  let parent: Vec<Value> =
    reqs.iter().filter(|r| !is_helper(r)).cloned().collect();
  let helper: Vec<Value> =
    reqs.iter().filter(|r| is_helper(r)).cloned().collect();
  let spawn = parent[0]["tools"]
    .as_array()
    .unwrap()
    .iter()
    .find(|t| t["function"]["name"] == "spawn_agent")
    .cloned()
    .unwrap();
  assert_eq!(
    spawn["function"]["parameters"]["properties"]["repos"]["items"]["enum"],
    json!(["web", "api"])
  );
  let system = helper[0]["messages"][0]["content"].as_str().unwrap();
  assert!(
    system.contains("This folder holds 2 git repositories"),
    "{system}"
  );
  assert!(system.contains("in this order: web, api"), "{system}");
  let refused = tool_result(&helper, "h_source");
  assert!(refused.contains("outside"), "{refused}");
  assert!(tool_result(&helper, "h_api").contains("Edited `api/lib.rs`"));
  assert!(tool_result(&helper, "h_web").contains("Edited `web/index.html`"));
  let folder = home.join("ws/shop-price");
  let log = std::fs::read_to_string(folder.join(".chook/helper.log")).unwrap();
  let status = log.lines().find(|l| l.starts_with("agent mode")).unwrap();
  // The folder is in the helper's HOME, so it is shown with `~`.
  let sep = std::path::MAIN_SEPARATOR;
  assert!(
    status.contains(&format!("root ~{sep}ws{sep}shop-price ")),
    "{status}"
  );
  if landlock_available() {
    assert!(status.contains("Landlock fully enforced"), "{status}");
  }
  // The project's repositories are untouched until the merge.
  assert_eq!(
    std::fs::read_to_string(shop.join("api/lib.rs")).unwrap(),
    API_BEFORE
  );

  // The manager's list and one workspace in full.
  let w = only(&server.ok("workspaces/list", json!({})));
  assert_eq!(w["name"], "shop-price");
  assert_eq!(w["short_name"], "price");
  assert_eq!(w["state"], "done");
  assert_eq!(w["multi"], true);
  assert_eq!(w["this_session"], true);
  assert_eq!(w["branch"], "shop-price");
  assert!(w["session"].is_string(), "{w:#}");
  assert!(w["disk_bytes"].as_u64().unwrap() > 0, "{w:#}");
  assert_eq!(w["files_changed"], 2);
  let names: Vec<&str> = w["repos"]
    .as_array()
    .unwrap()
    .iter()
    .map(|r| r["name"].as_str().unwrap())
    .collect();
  assert_eq!(names, ["web", "api"]);
  for r in w["repos"].as_array().unwrap() {
    assert_eq!(
      (r["ahead"].as_u64(), r["behind"].as_u64()),
      (Some(1), Some(0))
    );
    assert_eq!(r["files_changed"], 1);
    assert_eq!(r["into"], "main");
    assert_eq!(r["files"], json!([]), "only workspaces/get lists files");
  }
  let params = json!({"name": "price"});
  fits("workspace-params.json", &params);
  let got = server.ok("workspaces/get", params);
  fits("workspace-info.json", &got);
  assert_eq!(got["repos"][0]["files"][0]["path"], "index.html", "{got:#}");
  assert_eq!(got["repos"][1]["files"][0]["added"], 1);
  assert_eq!(got["summary"], "Changed api/lib.rs and web/index.html.");

  // While a turn of the parent runs, the workspace and its files are
  // there at once.
  let parent_requests = seen.lock().unwrap().len();
  server.send("turn/send", json!({"text": HOLD}));
  let deadline = Instant::now() + LIMIT;
  while seen.lock().unwrap().len() == parent_requests {
    assert!(Instant::now() < deadline, "the held question never came");
    thread::sleep(Duration::from_millis(10));
  }
  let mut passed: Vec<Value> = server.backlog.get_mut().drain(..).collect();
  for (method, params) in [
    ("workspaces/list", json!({})),
    ("workspaces/get", json!({"name": "price"})),
    ("helpers/events", json!({"name": "price", "limit": 200})),
  ] {
    let start = Instant::now();
    let id = server.send(method, params);
    let reply = loop {
      let left = Duration::from_secs(2).saturating_sub(start.elapsed());
      let msg = server
        .lines
        .recv_timeout(left)
        .unwrap_or_else(|_| panic!("{method} waited for the turn"));
      if msg["id"] == id {
        break msg;
      }
      passed.push(msg);
    };
    eprintln!("during the turn: {method} took {:?}", start.elapsed());
    assert!(reply["error"].is_null(), "{method}: {reply}");
  }
  server.backlog.get_mut().extend(passed);
  HELD.store(false, std::sync::atomic::Ordering::SeqCst);
  server.finish_turn(&mut no_approvals);

  // A restart: the registry still knows it. Without its record (as an
  // older chook left it) it is taken in again from its folder.
  drop(server);
  std::fs::remove_file(home.join("ws/.registry/shop-price.json")).unwrap();
  let mut server = Server::start(&home, &shop, &url, &flags);
  let w = only(&server.ok("workspaces/list", json!({})));
  assert_eq!(w["state"], "done");
  assert_eq!(w["adopted"], true);
  assert_eq!(w["this_session"], false);
  assert_eq!(w["short_name"], "price");

  // Renamed, and given another task in the same workspace.
  let rename = json!({"name": "shop-price", "new_name": "pricing"});
  fits("workspace-rename-params.json", &rename);
  let renamed = server.ok("workspaces/rename", rename);
  fits("changed.json", &renamed);
  assert!(
    renamed.to_string().contains("now called pricing"),
    "{renamed}"
  );
  let resume = json!({"name": "pricing", "text": RESUME_TASK});
  fits("workspace-resume-params.json", &resume);
  let resumed = server.ok("workspaces/resume", resume);
  fits("changed.json", &resumed);
  let w = wait_for(&mut server, "done");
  assert_eq!(w["short_name"], "pricing");
  assert_eq!(w["this_session"], true);
  assert_eq!(w["last_task"], RESUME_TASK);
  // Its earlier commit and the new change are one commit again, whose
  // subject is not the message it was resumed with.
  assert_eq!(w["repos"][0]["ahead"], 1, "{w:#}");
  assert_eq!(w["repos"][1]["ahead"], 1, "{w:#}");
  let web_clone = PathBuf::from(w["repos"][0]["path"].as_str().unwrap());
  let subject = tgit(&web_clone, &["log", "-1", "--format=%s"]);
  assert!(
    !subject.contains(RESUME_TASK.lines().next().unwrap()),
    "{subject}"
  );
  assert!(
    tgit(&web_clone, &["log", "-1", "--format=%b"])
      .ends_with("(chook subagent, m)")
  );
  let reqs = seen.lock().unwrap().clone();
  let resumed_helper: Vec<&Value> = reqs
    .iter()
    .filter(|r| is_helper(r) && last_user(r) == RESUME_TASK)
    .collect();
  // It went on with its own conversation.
  assert!(
    messages(resumed_helper[0])
      .iter()
      .any(|m| m["content"] == HELPER_TASK),
    "{:#}",
    resumed_helper[0]
  );

  // One approval for both repositories, then merged web first.
  let mut asked = Vec::new();
  let merge = server.send("workspaces/merge", json!({"name": "pricing"}));
  let deadline = Instant::now() + LIMIT;
  let merged = loop {
    assert!(Instant::now() < deadline, "the merge never finished");
    let msg = server.next();
    if msg["id"] == merge {
      break msg;
    }
    if msg["params"]["type"] == "approval_requested" {
      let event = msg["params"].clone();
      let decision = if event["choices"].is_array() {
        "no"
      } else {
        "yes"
      };
      server.send(
        "approval/answer",
        json!({"id": event["id"], "decision": decision}),
      );
      asked.push(event);
    }
  };
  assert_eq!(asked.len(), 2, "{asked:#?}");
  let approval = &asked[0];
  assert_eq!(approval["verb"], "merge?");
  assert_eq!(
    approval["summary"],
    "Merge helper shop-price into web (main), api (main) (2 files, +2 -2)"
  );
  let diff = approval["diff"].as_str().unwrap();
  let web_at = diff.find("# repository web").expect(diff);
  let api_at = diff.find("# repository api").expect(diff);
  assert!(web_at < api_at, "{diff}");
  assert!(diff.contains("+++ b/web/index.html"), "{diff}");
  assert!(diff.contains("+<p>price: 2 EUR</p>"), "{diff}");
  assert_eq!(asked[1]["verb"], "keep them?");
  fits("changed.json", &merged["result"]);
  let notes = merged["result"]["notices"].to_string();
  assert!(
    notes.contains("Merged `shop-price`: web into main ("),
    "{notes}"
  );
  assert!(notes.contains("), api into main ("), "{notes}");
  for (repo, file, text) in [
    ("api", "lib.rs", API_AFTER),
    ("web", "index.html", WEB_RESUMED),
  ] {
    let dir = shop.join(repo);
    assert_eq!(std::fs::read_to_string(dir.join(file)).unwrap(), text);
    assert_eq!(
      tgit(&dir, &["log", "-1", "--format=%s"]),
      "Merge chook helper shop-price"
    );
  }
  let web_time: i64 = tgit(&shop.join("web"), &["log", "-1", "--format=%ct"])
    .parse()
    .unwrap();
  let api_time: i64 = tgit(&shop.join("api"), &["log", "-1", "--format=%ct"])
    .parse()
    .unwrap();
  assert!(web_time <= api_time);
  let w = only(&server.ok("workspaces/list", json!({})));
  assert_eq!(w["state"], "merged");
  assert!(w["repos"][0]["merged_commit"].is_string(), "{w:#}");
  assert_ne!(WEB_AFTER, WEB_RESUMED);

  // Dropped: the folder and the helper's note go, the record stays.
  assert_eq!(
    all_facts(&home),
    [(
      RegionKind::Workspace,
      "price-lives-in-api".to_string(),
      "shop-price".to_string()
    )]
  );
  let dropped = server.ok("workspaces/drop", json!({"name": "pricing"}));
  fits("changed.json", &dropped);
  let notes = dropped["notices"].to_string();
  assert!(
    notes.contains("deleted the 1 memory note of shop-price"),
    "{dropped}"
  );
  assert!(!folder.exists());
  assert!(all_facts(&home).is_empty());
  let w = only(&server.ok("workspaces/list", json!({})));
  assert_eq!(w["state"], "dropped");
  assert!(w["disk_bytes"].is_null(), "{w:#}");
  let helpers = server.ok("helpers/list", json!({}));
  assert_eq!(helpers["helpers"], json!([]), "helpers/* leave it out");

  // Pruned: forgotten.
  let pruned = server.ok("workspaces/prune", json!({}));
  fits("workspace-pruned.json", &pruned);
  assert_eq!(pruned["removed"], json!(["shop-price"]));
  assert_eq!(pruned["dropped"], json!([]));
  let list = server.ok("workspaces/list", json!({}));
  fits("workspace-list.json", &list);
  assert_eq!(list["workspaces"], json!([]));
  assert_eq!(list["repos"], json!(["web", "api"]));
}

#[test]
fn workspace_methods_check_their_params() {
  let (_tmp, home, shop) = scratch();
  let (url, _) = provider(|_| text("Hi."));
  let mut server = Server::start(&home, &shop, &url, &[]);
  for (method, params) in [
    ("workspaces/get", json!({})),
    ("workspaces/rename", json!({"name": "x"})),
    ("workspaces/resume", json!({"name": "x", "text": " "})),
  ] {
    let reply = server.call(method, params, &mut Vec::new());
    assert_eq!(reply["error"]["code"], -32602, "{method}: {reply}");
  }
  for (method, params) in [
    ("workspaces/get", json!({"name": "shop-nothing"})),
    ("workspaces/drop", json!({"name": "../etc"})),
    (
      "workspaces/rename",
      json!({"name": "shop-x", "new_name": "Bad Name"}),
    ),
  ] {
    let reply = server.call(method, params, &mut Vec::new());
    assert_eq!(reply["error"]["code"], -32000, "{method}: {reply}");
  }
  let pruned = server.ok("workspaces/prune", json!({}));
  fits("workspace-pruned.json", &pruned);
  assert!(pruned["notices"].to_string().contains("nothing to prune"));
}
