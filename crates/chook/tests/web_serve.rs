//! Web lookup through `chook serve --stdio`, as a desktop app sees it,
//! with the kernel lock on: the model searches (a SearXNG server on a
//! local port), fetches a short page and a long one, the user approves
//! the new site once for the session, the long page is indexed and its
//! passage for the focus comes along, every web event fits its JSON
//! Schema, and the audit log records each fetch and search. Under the
//! lock the session cannot reach the page server's port itself: the
//! supervisor fetches. A deny rule refuses a site without asking.
//!
//! Everything runs on local ports, with a throw-away home, config and
//! data folder; `[web] allow_private = true` lets chook reach them.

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
  next_id: i64,
  /// The `initialize` result.
  init: Value,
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
      next_id: 1,
      init: Value::Null,
      watch,
    };
    let init = server.call(
      "initialize",
      json!({"protocol_version": 1, "client_name": "web test"}),
      &mut Vec::new(),
    );
    assert!(init.get("result").is_some(), "{init}");
    server.init = init["result"].clone();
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
  /// Sends `text` and reads the events of the turn until it is over,
  /// answering approval requests with `decision`.
  #[track_caller]
  fn turn_answering(&mut self, text: &str, decision: &str) -> Vec<Value> {
    let reply = self.call(
      "turn/send",
      json!({"text": text, "attachments": []}),
      &mut Vec::new(),
    );
    assert!(reply["error"].is_null(), "{reply}");
    let deadline = Instant::now() + LIMIT;
    let mut events = Vec::new();
    loop {
      assert!(Instant::now() < deadline, "the turn never finished");
      let msg = self.next();
      if msg["method"] != "event" {
        continue;
      }
      let event = msg["params"].clone();
      if event["type"] == "approval_requested" {
        let id = event["id"].clone();
        self.send("approval/answer", json!({"id": id, "decision": decision}));
      }
      let done = event["type"] == "turn_finished";
      events.push(event);
      if done {
        return events;
      }
    }
  }
}

// The web on a local port.

/// A short article and a long page, a redirect, and a SearXNG search
/// that finds them; returns the address and the paths asked for.
fn pages() -> (String, Arc<Mutex<Vec<String>>>) {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let base = format!("http://{}", listener.local_addr().unwrap());
  let seen = Arc::new(Mutex::new(Vec::new()));
  let log = Arc::clone(&seen);
  let me = base.clone();
  thread::spawn(move || {
    for stream in listener.incoming().flatten() {
      let log = Arc::clone(&log);
      let me = me.clone();
      thread::spawn(move || page(stream, &log, &me));
    }
  });
  (base, seen)
}

fn page(mut stream: TcpStream, log: &Mutex<Vec<String>>, base: &str) {
  let mut reader = BufReader::new(stream.try_clone().unwrap());
  let mut first = String::new();
  if reader.read_line(&mut first).is_err() {
    return;
  }
  loop {
    let mut h = String::new();
    if reader.read_line(&mut h).unwrap_or(0) == 0 || h.trim().is_empty() {
      break;
    }
  }
  let path = first.split_whitespace().nth(1).unwrap_or("/").to_string();
  log.lock().unwrap().push(path.clone());
  let (status, extra, kind, body) = if path.starts_with("/sx/search") {
    let body = json!({"results": [
      {"title": "Hatching", "url": format!("{base}/small"),
       "content": "Eggs hatch after 21 days."},
      {"title": "Feeding", "url": format!("{base}/long"),
       "content": "All about feeding hens."}]});
    (
      "200 OK",
      String::new(),
      "application/json",
      body.to_string(),
    )
  } else if path == "/go" {
    (
      "302 Found",
      "Location: /small\r\n".into(),
      "text/html",
      String::new(),
    )
  } else if path == "/small" {
    let body = "<html><head><title>Hatching</title></head><body>\
                <nav>Home About</nav><main><h1>Hatching</h1>\
                <p>Chicken eggs hatch after 21 days.</p></main>\
                <footer>Privacy</footer></body></html>";
    ("200 OK", String::new(), "text/html", body.to_string())
  } else if path == "/long" {
    let mut body = String::from(
      "<html><head><title>Feeding hens</title></head><body><main>",
    );
    for i in 0..60 {
      body.push_str(&format!("<h2>Part {i}</h2>"));
      for j in 0..4 {
        body.push_str(&format!(
          "<p>Paragraph {j} of part {i}: grain, greens, water and the \
           daily routine of a small flock, told at some length.</p>"
        ));
      }
    }
    body.push_str(
      "<h2>Grit</h2><p>Oyster shell grit keeps eggshells strong.</p>\
       </main></body></html>",
    );
    ("200 OK", String::new(), "text/html", body)
  } else {
    ("404 Not Found", String::new(), "text/plain", "no".into())
  };
  let _ = write!(
    stream,
    "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\n{extra}\
     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
    body.len()
  );
}

fn tool_names(req: &Value) -> Vec<String> {
  req["tools"]
    .as_array()
    .into_iter()
    .flatten()
    .filter_map(|t| t["function"]["name"].as_str().map(str::to_string))
    .collect()
}

/// The model: searches, then fetches what it found (through a redirect
/// for the short page), then answers.
fn router(base: String) -> impl Fn(&Value) -> Vec<Value> + Send + Sync {
  move |req: &Value| {
    let msgs = messages(req);
    let last_user = msgs.iter().rposition(|m| m["role"] == "user").unwrap_or(0);
    let results = msgs[last_user..]
      .iter()
      .filter(|m| m["role"] == "tool")
      .count();
    match results {
      0 => calls(&[("s1", "web_search", json!({"query": "egg incubation"}))]),
      1 => calls(&[
        ("f1", "web_fetch", json!({"url": format!("{base}/go")})),
        (
          "f2",
          "web_fetch",
          json!({"url": format!("{base}/long"), "focus": "oyster shell grit"}),
        ),
      ]),
      _ => text("21 days."),
    }
  }
}

fn scratch(config: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
  let tmp = tempfile::Builder::new()
    .prefix("chook-web-")
    .tempdir()
    .unwrap();
  let home = std::fs::canonicalize(tmp.path()).unwrap();
  let project = home.join("project");
  std::fs::create_dir_all(&project).unwrap();
  std::fs::write(project.join("notes.txt"), "a small file\n").unwrap();
  std::fs::write(home.join("config.toml"), config).unwrap();
  (tmp, home, project)
}

#[test]
fn the_model_searches_and_reads_pages_the_user_allows() {
  let (base, asked) = pages();
  let config = format!(
    "[web]\nallow_private = true\nsearch = \"searxng\"\n\
     searxng_url = \"{base}/sx\"\n"
  );
  let (_tmp, home, project) = scratch(&config);
  let (url, seen) = provider(router(base.clone()));
  let mut server = Server::start(&home, &project, &url, &[]);
  // Under the kernel lock the session reaches only the provider's port:
  // the pages come through the supervisor.
  let page_port = base.rsplit(':').next().unwrap().to_string();
  let network = server.init["sandbox"]["network"].as_str().unwrap_or("");
  if network.contains("TCP only to ports") {
    assert!(!network.contains(&page_port), "{network}");
  } else {
    eprintln!("note: the network is not limited here ({network})");
  }
  let events = server.turn_answering("how long do eggs take?", "session");
  let last = events.last().unwrap();
  assert_eq!(last["outcome"], "answer", "{events:#?}");
  for e in &events {
    if e["type"].as_str().is_some_and(|t| t.starts_with("web_")) {
      fits("event.json", e);
    }
  }
  // One question for the new site, answered for the session.
  let approvals: Vec<&Value> = events
    .iter()
    .filter(|e| e["type"] == "approval_requested")
    .collect();
  assert_eq!(approvals.len(), 1, "{approvals:#?}");
  let a = approvals[0];
  assert_eq!(a["class"], "web");
  assert_eq!(a["verb"], "fetch?");
  assert_eq!(a["target"], "fetch from 127.0.0.1");
  assert_eq!(a["session_rule"], "allow web:127.0.0.1");
  assert_eq!(a["permanent_rule"], "allow = [\"web:127.0.0.1\"]");
  // The search, the short page (whole) and the long one (indexed).
  let searched: Vec<&Value> = events
    .iter()
    .filter(|e| e["type"] == "web_searched")
    .collect();
  assert_eq!(searched.len(), 1);
  assert_eq!(searched[0]["via"], "searxng");
  assert_eq!(searched[0]["results"].as_array().unwrap().len(), 2);
  let pages: Vec<&Value> = events
    .iter()
    .filter(|e| e["type"] == "web_fetched")
    .map(|e| &e["page"])
    .collect();
  assert_eq!(pages.len(), 2, "{events:#?}");
  assert_eq!(pages[0]["url"], format!("{base}/small"));
  assert_eq!(pages[0]["requested"], format!("{base}/go"));
  assert_eq!(pages[0]["redirects"], 1);
  assert_eq!(pages[0]["indexed"], false);
  assert_eq!(pages[1]["indexed"], true);
  assert!(pages[1]["chunks"].as_u64().unwrap() > 1);
  // Each page's line names it, and the tool line comes with it.
  for e in events.iter().filter(|e| e["type"] == "web_fetched") {
    let id = e["tool_id"].as_str().unwrap();
    assert!(events.iter().any(|f| f["type"] == "tool_finished"
      && f["id"] == id
      && f["detail"].as_str().unwrap().contains("127.0.0.1")));
  }
  let reqs = seen.lock().unwrap().clone();
  let search = tool_result(&reqs, "s1");
  assert!(search.contains(&format!("{base}/small")), "{search}");
  let small = tool_result(&reqs, "f1");
  assert!(
    small.contains("Chicken eggs hatch after 21 days."),
    "{small}"
  );
  assert!(
    !small.contains("Privacy") && !small.contains("About"),
    "{small}"
  );
  let long = tool_result(&reqs, "f2");
  assert!(long.contains("indexed as document"), "{long}");
  assert!(long.contains("Oyster shell grit"), "{long}");
  // The page became a document: its tools are offered from then on.
  let last_req = reqs.last().unwrap();
  assert!(tool_names(last_req).contains(&"search_document".to_string()));
  assert!(tool_names(&reqs[0]).contains(&"web_search".to_string()));
  // The pages were fetched once each, the search ran once.
  let paths = asked.lock().unwrap().clone();
  assert_eq!(
    paths.iter().filter(|p| p.starts_with("/sx/search")).count(),
    1,
    "{paths:?}"
  );
  assert_eq!(paths.iter().filter(|p| *p == "/long").count(), 1);
  // The audit log keeps each of them, with the decision.
  let audit =
    std::fs::read_to_string(home.join("data").join("audit.log")).unwrap();
  let lines: Vec<Value> = audit
    .lines()
    .map(|l| serde_json::from_str(l).unwrap())
    .filter(|v: &Value| {
      v["tool"].as_str().is_some_and(|t| t.starts_with("web_"))
    })
    .collect();
  assert_eq!(lines.len(), 3, "{audit}");
  assert_eq!(lines[0]["tool"], "web_search");
  assert_eq!(lines[0]["via"], "searxng");
  assert_eq!(lines[0]["query"], "egg incubation");
  assert_eq!(lines[1]["url"], format!("{base}/go"));
  assert_eq!(lines[1]["final_url"], format!("{base}/small"));
  assert_eq!(lines[1]["status"], 200);
  assert_eq!(lines[1]["decision"], "ask");
  assert_eq!(lines[1]["answer"], "s");
  assert_eq!(lines[2]["rule"], "allow web:127.0.0.1");
  assert!(lines[2]["document"].as_str().unwrap().starts_with('d'));
}

#[test]
fn a_deny_rule_refuses_a_site_without_asking() {
  let (base, asked) = pages();
  let (_tmp, home, project) = scratch("[web]\nallow_private = true\n");
  let target = format!("{base}/small");
  let (url, seen) = provider(move |req: &Value| {
    let done = messages(req).iter().any(|m| m["role"] == "tool");
    if done {
      text("I may not read it.")
    } else {
      calls(&[("f1", "web_fetch", json!({"url": target}))])
    }
  });
  let mut server =
    Server::start(&home, &project, &url, &["--deny", "web:127.0.0.1"]);
  let events = server.turn_answering("read the page", "yes");
  assert!(!events.iter().any(|e| e["type"] == "approval_requested"));
  let reqs = seen.lock().unwrap().clone();
  // No search service set up: no web_search for the model.
  assert!(!tool_names(&reqs[0]).contains(&"web_search".to_string()));
  let result = tool_result(&reqs, "f1");
  assert!(result.contains("deny web:127.0.0.1"), "{result}");
  assert!(asked.lock().unwrap().is_empty());
}
