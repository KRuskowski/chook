//! Long conversations end to end (`chook serve --stdio` against a mock
//! OpenAI-compatible provider): the context meter, automatic compaction
//! when a small window fills, the summary request, what is sent after a
//! compaction and after a resume, a request the provider refuses as too
//! long (OpenAI's and LiteLLM's error shapes), the model looking back with
//! `search_conversation` and `read_turn`, automatic recall, and a helper
//! compacting its own conversation. Everything runs in a scratch folder:
//! no network, no real key, nothing of the developer's own data.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// How long a step may take, and chook may stay silent meanwhile. A turn
/// or a helper starts slowly on a busy machine or a slow disk (helpers
/// create their memory layers first), so this only stops a test that
/// hangs; chook ending fails at once.
const LIMIT: Duration = Duration::from_secs(600);

/// What the mock answers to one chat request.
enum Reply {
  Text(String),
  Call(String, Value),
  /// An error status with this body.
  Status(u16, String),
}

type Router = Arc<dyn Fn(&Value) -> Reply + Send + Sync>;
type Seen = Arc<Mutex<Vec<Value>>>;

/// The marker the mock's summaries carry.
const SUMMARY: &str = "## Goals\n- SUMMARY-MARK: plan the release";

fn is_summary_request(req: &Value) -> bool {
  req["messages"][0]["content"]
    .as_str()
    .is_some_and(|s| s.starts_with("You write the working summary"))
}

fn text_of(req: &Value) -> String {
  req["messages"].to_string()
}

fn last_role(req: &Value) -> String {
  req["messages"]
    .as_array()
    .and_then(|m| m.last())
    .map(|m| m["role"].as_str().unwrap_or("").to_string())
    .unwrap_or_default()
}

fn has_tool(req: &Value, name: &str) -> bool {
  req["tools"]
    .as_array()
    .is_some_and(|t| t.iter().any(|t| t["function"]["name"] == name))
}

/// A mock provider: summary requests get [`SUMMARY`], everything else
/// what `router` says. Usage counts about four characters a token, as a
/// real provider would, so chook's calibration stays near 1.
fn mock(
  router: impl Fn(&Value) -> Reply + Send + Sync + 'static,
) -> (String, Seen) {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let url = format!("http://{}/v1", listener.local_addr().unwrap());
  let seen: Seen = Arc::new(Mutex::new(Vec::new()));
  let log = Arc::clone(&seen);
  let router: Router = Arc::new(router);
  thread::spawn(move || {
    for stream in listener.incoming().flatten() {
      let log = Arc::clone(&log);
      let router = Arc::clone(&router);
      thread::spawn(move || serve(stream, &log, &router));
    }
  });
  (url, seen)
}

fn serve(mut stream: TcpStream, log: &Mutex<Vec<Value>>, router: &Router) {
  let mut reader = BufReader::new(stream.try_clone().unwrap());
  let mut first = String::new();
  if reader.read_line(&mut first).is_err() {
    return;
  }
  let mut len = 0;
  loop {
    let mut h = String::new();
    if reader.read_line(&mut h).is_err() {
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
  let send = |stream: &mut TcpStream, status: &str, body: &str| {
    let _ = write!(
      stream,
      "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
       Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
      body.len()
    );
  };
  if first.starts_with("GET /v1/models") {
    send(
      &mut stream,
      "200 OK",
      r#"{"object":"list","data":[{"id":"mock-a"}]}"#,
    );
    return;
  }
  let req: Value = serde_json::from_slice(&body).unwrap_or_default();
  log.lock().unwrap().push(req.clone());
  let reply = if is_summary_request(&req) {
    Reply::Text(SUMMARY.into())
  } else {
    router(&req)
  };
  let deltas = match reply {
    Reply::Status(code, body) => {
      send(&mut stream, &format!("{code} Error"), &body);
      return;
    }
    Reply::Text(t) => vec![json!({"content": t})],
    Reply::Call(name, args) => vec![json!({"tool_calls": [{
      "index": 0, "id": format!("call_{}", log.lock().unwrap().len()),
      "type": "function",
      "function": {"name": name, "arguments": args.to_string()}
    }]})],
  };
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
    "data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":{},\
     \"completion_tokens\":20}}}}\n\ndata: [DONE]\n\n",
    body.len() / 4
  );
}

struct Server {
  child: Child,
  stdin: Option<ChildStdin>,
  lines: Receiver<Value>,
  /// What [`Server::call`] read on the way to its response, for the next
  /// reads: an event the request caused may come before its response.
  backlog: std::cell::RefCell<std::collections::VecDeque<Value>>,
  next_id: i64,
}

impl Server {
  fn start(home: &Path, url: &str, env: &[(&str, &str)]) -> Server {
    let project = home.join("project");
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chook"));
    cmd
      .args(["serve", "--stdio", "--url", url, "-m", "mock-a"])
      .args(["--mode", "auto-edit"])
      // Tests never download the local model.
      .env_clear()
      .env("CHOOK_NO_MODEL_DOWNLOAD", "1")
      .current_dir(&project)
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
    for (k, v) in env {
      cmd.env(k, v);
    }
    let mut child = cmd.spawn().expect("start chook serve");
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = channel();
    thread::spawn(move || {
      for line in BufReader::new(stdout).lines() {
        let Ok(line) = line else { break };
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
          continue;
        };
        if tx.send(value).is_err() {
          break;
        }
      }
    });
    let mut s = Server {
      stdin: child.stdin.take(),
      child,
      lines: rx,
      backlog: Default::default(),
      next_id: 1,
    };
    let init = s.call("initialize", json!({"protocol_version": 1}));
    assert!(init["result"].is_object(), "{init}");
    s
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
    if let Some(v) = self.backlog.borrow_mut().pop_front() {
      return v;
    }
    match self.lines.recv_timeout(LIMIT) {
      Ok(v) => v,
      Err(RecvTimeoutError::Timeout) => panic!("no message for {LIMIT:?}"),
      Err(RecvTimeoutError::Disconnected) => panic!("chook serve stopped"),
    }
  }

  /// A request and its response; events on the way are dropped.
  fn call(&mut self, method: &str, params: Value) -> Value {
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
    reply
  }

  /// Sends a message and returns the events of its turn, up to and with
  /// `turn_finished`.
  fn turn(&mut self, text: &str) -> Vec<Value> {
    let id = self.send("turn/send", json!({"text": text}));
    let mut events = Vec::new();
    let deadline = Instant::now() + LIMIT;
    loop {
      assert!(Instant::now() < deadline, "the turn did not finish");
      let msg = self.next();
      if msg["id"] == id {
        assert!(msg["result"].is_object(), "{msg}");
        continue;
      }
      if msg["method"] == "event" {
        let e = msg["params"].clone();
        let done = e["type"] == "turn_finished";
        events.push(e);
        if done {
          return events;
        }
      }
    }
  }
}

impl Drop for Server {
  fn drop(&mut self) {
    // Only our own child, and only if it is still there.
    if matches!(self.child.try_wait(), Ok(None)) {
      let _ = self.child.kill();
      let _ = self.child.wait();
    }
  }
}

/// Opens `path` as a virus scanner or the search indexer may, on Windows:
/// without sharing its deletion, so that it cannot be replaced while it
/// is open. Other systems have no such readers: nothing is held there.
#[cfg(windows)]
fn hold(path: &Path) -> Option<std::fs::File> {
  use std::os::windows::fs::OpenOptionsExt;
  // FILE_SHARE_READ only. While chook itself still writes the file, such
  // an open is refused (sharing violation); a reader then tries again.
  let deadline = Instant::now() + Duration::from_secs(10);
  loop {
    match std::fs::OpenOptions::new()
      .read(true)
      .share_mode(0x1)
      .open(path)
    {
      Ok(file) => return Some(file),
      Err(e) if e.raw_os_error() == Some(32) && Instant::now() < deadline => {
        thread::sleep(Duration::from_millis(20));
      }
      Err(e) => panic!("cannot open {}: {e}", path.display()),
    }
  }
}

#[cfg(not(windows))]
fn hold(_: &Path) -> Option<std::fs::File> {
  None
}

/// A scratch HOME with a project folder and the config.
fn scratch(name: &str, config: &str) -> PathBuf {
  let dir = std::env::temp_dir()
    .join(format!("chook-context-{}-{name}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(dir.join("project")).unwrap();
  std::fs::write(dir.join("config.toml"), config).unwrap();
  dir
}

fn of_type<'a>(events: &'a [Value], kind: &str) -> Vec<&'a Value> {
  events.iter().filter(|e| e["type"] == kind).collect()
}

/// About `tokens` tokens of text, starting with `mark`.
fn filler(mark: &str, tokens: usize) -> String {
  let mut s = format!("{mark} ");
  while s.len() < tokens * 4 {
    s.push_str("the quick brown fox jumps over the lazy dog ");
  }
  s
}

/// A small window: three long questions fill it past the threshold.
const SMALL_WINDOW: &str = r#"
[models."mock-a"]
context = 14000

[context]
threshold = 0.6
keep_turns = 1
auto_recall = false
"#;

#[test]
fn a_full_window_is_compacted_and_resume_sends_the_compacted_state() {
  let (url, seen) = mock(|_| Reply::Text("noted".into()));
  let dir = scratch("auto", SMALL_WINDOW);
  let mut server = Server::start(&dir, &url, &[]);
  let status = server.call("status", json!({}));
  let ctx = &status["result"]["context"];
  assert_eq!(ctx["window"], 14000, "{status}");
  assert_eq!(ctx["auto_compact"], true);

  let mut compacted = Vec::new();
  let mut held = None;
  for (i, mark) in ["FIRST-QUESTION", "SECOND", "THIRD", "FOURTH"]
    .iter()
    .enumerate()
  {
    if i == 3 {
      // Another program reads the saved conversation meanwhile, so that
      // the last answer is still being saved when the session ends.
      let id = server.call("status", json!({}))["result"]["conversation"]
        .as_str()
        .unwrap()
        .to_string();
      held = hold(&dir.join("data/conversations").join(format!("{id}.json")));
    }
    let events = server.turn(&filler(mark, 1_500));
    let done = of_type(&events, "turn_finished");
    assert_eq!(done[0]["outcome"], "answer", "turn {i}: {events:?}");
    compacted
      .extend(of_type(&events, "context_compacted").into_iter().cloned());
  }
  let released = thread::spawn(move || {
    thread::sleep(Duration::from_millis(500));
    drop(held);
  });
  assert!(!compacted.is_empty(), "no compaction");
  let c = &compacted[0];
  assert_eq!(c["reason"], "auto");
  assert!(c["summarized"].as_u64().unwrap() >= 2, "{c}");
  assert!(
    c["tokens_after"].as_u64().unwrap() < c["tokens_before"].as_u64().unwrap()
  );
  assert!(c["summary"].as_str().unwrap().contains("SUMMARY-MARK"));

  // The last request: the summary first, the first question gone.
  let bodies = seen.lock().unwrap().clone();
  let summaries = bodies.iter().filter(|b| is_summary_request(b)).count();
  assert!(summaries >= 1);
  let last = bodies.last().unwrap();
  assert!(!is_summary_request(last));
  let text = text_of(last);
  assert!(text.contains("SUMMARY-MARK"), "{text}");
  assert!(!text.contains("FIRST-QUESTION"));
  assert!(text.contains("FOURTH"));
  assert_eq!(last["messages"][1]["role"], "user");
  // The tools that look back are offered once there is something to
  // look back into.
  assert!(has_tool(last, "search_conversation"));
  assert!(has_tool(last, "read_turn"));

  // The meter fell, the history keeps everything with a marker.
  let status = server.call("status", json!({}));
  let ctx = &status["result"]["context"];
  assert!(ctx["used"].as_u64().unwrap() < 14000 * 6 / 10, "{ctx}");
  assert!(ctx["compactions"].as_u64().unwrap() >= 1);
  let history = server.call("session/history", json!({}));
  let h = &history["result"];
  assert_eq!(h["messages"].as_array().unwrap().len(), 8, "{h}");
  assert!(
    h["messages"][0]["text"]
      .as_str()
      .unwrap()
      .starts_with("FIRST-QUESTION")
  );
  let marks = h["compactions"].as_array().unwrap();
  assert!(!marks.is_empty());
  assert!(marks[0]["at"].as_u64().unwrap() >= 2);
  assert!(
    marks[0]["summary"]
      .as_str()
      .unwrap()
      .contains("SUMMARY-MARK")
  );
  let report = server.call("session/context", json!({}));
  let r = &report["result"];
  let part = |name: &str| {
    r["parts"]
      .as_array()
      .unwrap()
      .iter()
      .find(|p| p["name"] == name)
      .map(|p| p["tokens"].as_u64().unwrap())
      .unwrap()
  };
  assert!(part("summary") > 0, "{r}");
  assert!(part("tools") > 0);
  assert!(r["archived_passages"].as_u64().unwrap() > 0, "{r}");
  let id = status["result"]["conversation"]
    .as_str()
    .unwrap()
    .to_string();
  // The session ends as a client ends it: what is still being saved is
  // written first.
  server.call("shutdown", json!({}));
  assert!(server.child.wait().unwrap().success());
  released.join().unwrap();

  // A new process: what it sends is the compacted state.
  let before = seen.lock().unwrap().len();
  let mut server = Server::start(&dir, &url, &[]);
  let resumed = server.call("session/resume", json!({"id": id}));
  assert!(resumed["result"].is_object(), "{resumed}");
  let events = server.turn("FIFTH and short");
  assert_eq!(of_type(&events, "turn_finished")[0]["outcome"], "answer");
  let bodies = seen.lock().unwrap().clone();
  let after: Vec<&Value> = bodies[before..]
    .iter()
    .filter(|b| !is_summary_request(b))
    .collect();
  let text = text_of(after[0]);
  assert!(text.contains("SUMMARY-MARK"), "{text}");
  assert!(!text.contains("FIRST-QUESTION"));
  assert!(text.contains("FOURTH"), "{text}");
  assert!(text.contains("FIFTH"));
  // The saved file keeps every message.
  let saved = std::fs::read_to_string(
    dir.join("data/conversations").join(format!("{id}.json")),
  )
  .unwrap();
  assert!(saved.contains("FIRST-QUESTION"));
  assert!(
    dir
      .join("data/conversations")
      .join(format!("{id}.archive"))
      .is_dir()
  );
  let _ = std::fs::remove_dir_all(&dir);
}

/// The two error shapes for "too long": OpenAI's own and LiteLLM's.
fn overflow_bodies() -> [(&'static str, String); 2] {
  [
    (
      "openai",
      json!({"error": {"message": "This model's maximum context length \
        is 8192 tokens. However, your messages resulted in 9000 tokens.",
        "type": "invalid_request_error", "param": "messages",
        "code": "context_length_exceeded"}})
      .to_string(),
    ),
    (
      "litellm",
      json!({"error": {"message": "litellm.ContextWindowExceededError: \
        litellm.BadRequestError: ContextWindowExceededError: \
        OpenAIException - prompt too long", "type": null, "param": null,
        "code": "400"}})
      .to_string(),
    ),
  ]
}

#[test]
fn a_request_refused_as_too_long_is_compacted_and_sent_again() {
  for (shape, body) in overflow_bodies() {
    let (url, seen) = mock(move |req| {
      let text = text_of(req);
      if text.contains("TOO-LONG") && !text.contains("SUMMARY-MARK") {
        Reply::Status(400, body.clone())
      } else {
        Reply::Text("fits now".into())
      }
    });
    let dir = scratch(&format!("overflow-{shape}"), "");
    let mut server = Server::start(&dir, &url, &[]);
    server.turn("hello there, an early question");
    server.turn("and a second one");
    let events = server.turn("TOO-LONG question");
    let done = of_type(&events, "turn_finished")[0];
    assert_eq!(done["outcome"], "answer", "{shape}: {events:?}");
    let notices: Vec<String> = of_type(&events, "notice")
      .iter()
      .map(|n| n["text"].as_str().unwrap().to_string())
      .collect();
    assert!(
      notices
        .iter()
        .any(|n| n.contains("refused the request as too long")),
      "{shape}: {notices:?}"
    );
    let c = of_type(&events, "context_compacted");
    assert_eq!(c.len(), 1, "{shape}");
    assert_eq!(c[0]["reason"], "overflow");
    // Refused once, then the summary, then the same question again.
    let bodies = seen.lock().unwrap().clone();
    let n = bodies.len();
    assert!(is_summary_request(&bodies[n - 2]), "{shape}");
    assert!(text_of(&bodies[n - 1]).contains("TOO-LONG"));
    assert!(text_of(&bodies[n - 1]).contains("SUMMARY-MARK"));
    drop(server);
    let _ = std::fs::remove_dir_all(&dir);
  }
}

#[test]
fn a_request_still_too_long_after_compacting_is_an_error() {
  let body = overflow_bodies()[0].1.clone();
  let (url, _seen) = mock(move |req| {
    if text_of(req).contains("ALWAYS-TOO-LONG") {
      Reply::Status(400, body.clone())
    } else {
      Reply::Text("ok".into())
    }
  });
  let dir = scratch("overflow-twice", "");
  let mut server = Server::start(&dir, &url, &[]);
  server.turn("an early question");
  let events = server.turn("ALWAYS-TOO-LONG");
  let done = of_type(&events, "turn_finished")[0];
  assert_eq!(done["outcome"], "error", "{events:?}");
  assert!(
    done["error"]
      .as_str()
      .unwrap()
      .contains("does not fit the model's context window"),
    "{done}"
  );
  // Once, not in a loop.
  assert!(of_type(&events, "context_compacted").len() <= 1);
  drop(server);
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn the_model_looks_back_and_recall_brings_details_unasked() {
  let config = r#"
[context]
elide_after = 1
keep_turns = 1
"#;
  let dir = scratch("lookback", config);
  let big: String = (1..=400)
    .map(|i| format!("line {i}: value_{i} = {}\n", i * 7))
    .collect();
  std::fs::write(dir.join("project/data.txt"), &big).unwrap();
  // Turn 1 reads the big file; later turns look back once the
  // conversation was compacted.
  let (url, seen) = mock(|req| {
    let last = req["messages"].as_array().unwrap().last().unwrap().clone();
    // The question itself, after a block of recalled passages.
    let content = last["content"].as_str().unwrap_or("").to_string();
    let text = content.rsplit("\n\n").next().unwrap_or("").to_string();
    match last_role(req).as_str() {
      "user" if text.contains("read data.txt") => {
        Reply::Call("read_file".into(), json!({"path": "data.txt"}))
      }
      "user" if text.contains("LOOK-BACK") => Reply::Call(
        "search_conversation".into(),
        json!({"query": "staging database port"}),
      ),
      "user" if text.contains("READ-BACK") => {
        // The data file's output is message 3.
        Reply::Call("read_turn".into(), json!({"n": 3, "from_line": 390}))
      }
      _ => Reply::Text("done".into()),
    }
  });
  let mut server = Server::start(&dir, &url, &[]);
  server.turn("please read data.txt");
  server.turn("remember: the staging database listens on port 5433");
  server.turn("now something else entirely");
  server.turn("and one more thing");
  let compacted = server.call("session/compact", json!({"focus": "ports"}));
  let c = &compacted["result"];
  assert_eq!(c["reason"], "manual", "{compacted}");
  assert!(c["elided"].as_u64().unwrap() >= 1, "{c}");
  assert!(c["summarized"].as_u64().unwrap() >= 1, "{c}");
  // The focus went to the summarizer.
  let bodies = seen.lock().unwrap().clone();
  let summary = bodies.iter().rev().find(|b| is_summary_request(b)).unwrap();
  assert!(text_of(summary).contains("keep this in mind: ports"));

  // Automatic recall: a question about the summarized part gets the
  // passage with it, and the client hears of it.
  let before = seen.lock().unwrap().len();
  let events = server.turn("Which port does the staging database use?");
  let recalled = of_type(&events, "context_recalled");
  assert_eq!(recalled.len(), 1, "{events:?}");
  assert!(recalled[0]["passages"].as_u64().unwrap() >= 1);
  let bodies = seen.lock().unwrap().clone();
  let sent = bodies[before..]
    .iter()
    .find(|b| !is_summary_request(b))
    .unwrap();
  let question = sent["messages"].as_array().unwrap().last().unwrap();
  let q = question["content"].as_str().unwrap();
  assert!(q.starts_with("[From earlier in this conversation"), "{q}");
  assert!(q.contains("5433"));
  assert!(q.ends_with("Which port does the staging database use?"));
  // The history says which messages were recalled.
  let history = server.call("session/history", json!({}));
  let messages = history["result"]["messages"].as_array().unwrap();
  let last_q = messages.iter().rev().find(|m| m["role"] == "user").unwrap();
  assert!(
    !last_q["recalled"].as_array().unwrap().is_empty(),
    "{last_q}"
  );
  // The model searches the archive: the detail only the summarized part
  // had comes back.
  let before = seen.lock().unwrap().len();
  let events = server.turn("LOOK-BACK: which port was it?");
  assert_eq!(of_type(&events, "turn_finished")[0]["outcome"], "answer");
  let searched = of_type(&events, "tool_finished")
    .into_iter()
    .filter(|e| e["tool"] == "search_conversation")
    .count();
  assert_eq!(searched, 1, "{events:?}");
  let bodies = seen.lock().unwrap().clone();
  let result = bodies[before..]
    .iter()
    .filter_map(|b| b["messages"].as_array())
    .flat_map(|m| m.iter())
    .find(|m| m["role"] == "tool")
    .map(|m| m["content"].as_str().unwrap().to_string())
    .unwrap();
  assert!(result.contains("5433"), "{result}");
  assert!(result.contains("#"), "{result}");

  // The elided output of data.txt is read back by its number.
  let before = seen.lock().unwrap().len();
  server.turn("READ-BACK the end of the data file");
  let bodies = seen.lock().unwrap().clone();
  let result = bodies[before..]
    .iter()
    .filter_map(|b| b["messages"].as_array())
    .flat_map(|m| m.iter())
    .rfind(|m| m["role"] == "tool")
    .map(|m| m["content"].as_str().unwrap().to_string())
    .unwrap();
  assert!(
    result.starts_with("#3 · output of read data.txt"),
    "{result}"
  );
  assert!(result.contains("line 400: value_400 = 2800"), "{result}");

  drop(server);
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn recall_can_be_switched_off() {
  let config = r#"
[context]
keep_turns = 1
auto_recall = false
"#;
  let dir = scratch("norecall", config);
  let (url, seen) = mock(|_| Reply::Text("ok".into()));
  let mut server = Server::start(&dir, &url, &[]);
  server.turn("the staging database listens on port 5433");
  server.turn("something else");
  let c = server.call("session/compact", json!({}));
  assert!(c["result"].is_object(), "{c}");
  let events = server.turn("Which port does the staging database use?");
  assert!(of_type(&events, "context_recalled").is_empty());
  let last = seen.lock().unwrap().last().unwrap().clone();
  let q = last["messages"].as_array().unwrap().last().unwrap().clone();
  assert!(!q["content"].as_str().unwrap().starts_with("[From earlier"));
  drop(server);
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn compacting_a_conversation_without_history_says_so() {
  let dir = scratch("nothing", "");
  let (url, _seen) = mock(|_| Reply::Text("ok".into()));
  let mut server = Server::start(&dir, &url, &[]);
  let r = server.call("session/compact", json!({}));
  let message = r["error"]["message"].as_str().unwrap_or_default();
  assert!(message.contains("nothing to compact"), "{r}");
  drop(server);
  let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_helper_compacts_its_own_conversation() {
  let (url, seen) = mock(|_| Reply::Text("noted".into()));
  let dir = scratch("helper", SMALL_WINDOW);
  // A helper is an engine like any other, started by the supervisor with
  // CHOOK_SUBAGENT set: the same settings, its own conversation.
  let mut server = Server::start(&dir, &url, &[("CHOOK_SUBAGENT", "1")]);
  let mut compacted = 0;
  for mark in ["H-ONE", "H-TWO", "H-THREE", "H-FOUR", "H-FIVE", "H-SIX"] {
    let events = server.turn(&filler(mark, 1_500));
    compacted += of_type(&events, "context_compacted").len();
  }
  assert!(compacted >= 1);
  let last = seen.lock().unwrap().last().unwrap().clone();
  assert!(!text_of(&last).contains("H-ONE"));
  assert!(text_of(&last).contains("SUMMARY-MARK"));
  drop(server);
  let _ = std::fs::remove_dir_all(&dir);
}

/// The conversation history on, with automatic recall from it.
const HISTORY_ON: &str = r#"
[context]
history = "project"
history_recall = true
"#;

#[test]
fn earlier_conversations_are_searched_recalled_and_deleted() {
  let (url, seen) = mock(|req| {
    let text = text_of(req);
    if last_role(req) == "tool" {
      Reply::Text("It listens on 6543.".into())
    } else if text.contains("Which port") && has_tool(req, "search_history") {
      Reply::Call(
        "search_history".into(),
        json!({"query": "staging database port"}),
      )
    } else {
      Reply::Text("noted".into())
    }
  });
  let dir = scratch("history", HISTORY_ON);
  let mut server = Server::start(&dir, &url, &[]);
  server.turn("The staging database listens on port 6543, remember it.");
  let first =
    server.call("session/list", json!({}))["result"]["sessions"][0]["id"]
      .as_str()
      .unwrap()
      .to_string();
  // A new conversation ends the first: it goes into the history.
  server.call("session/new", json!({}));
  let found = server.call(
    "history/search",
    json!({"query": "staging database port", "limit": 3}),
  );
  let r = &found["result"];
  assert_eq!(r["enabled"], true, "{found}");
  assert_eq!(r["mode"], "project");
  let hit = &r["hits"][0];
  assert_eq!(hit["conversation"], first.as_str(), "{found}");
  assert_eq!(hit["message"], 1);
  assert!(hit["title"].as_str().unwrap().starts_with("The staging"));
  assert!(hit["text"].as_str().unwrap().contains("6543"));
  // The model searches it, and recall brought it along already.
  let events = server.turn("Which port does the staging database use?");
  let recalled = of_type(&events, "context_recalled");
  assert_eq!(recalled.len(), 1, "{events:?}");
  assert_eq!(recalled[0]["conversations"][0]["id"], first.as_str());
  let asked = seen.lock().unwrap().clone();
  let with_tool = asked
    .iter()
    .find(|r| last_role(r) == "tool")
    .expect("the tool's result went back");
  assert!(has_tool(with_tool, "search_history"));
  let result =
    with_tool["messages"].as_array().unwrap().last().unwrap()["content"]
      .as_str()
      .unwrap()
      .to_string();
  // A passage is headed `"<title>" (<date>, <id>)`: the first
  // conversation's, not one whose id only starts the same way.
  assert!(
    result.contains("6543") && result.contains(&format!(", {first})")),
    "{result}"
  );
  assert!(
    text_of(with_tool).contains("[From earlier conversations"),
    "recall"
  );
  // The current conversation cannot be deleted, the first one can, and
  // its passages go with it.
  let current = server.call("session/list", json!({}))["result"]["sessions"][0]
    ["id"]
    .as_str()
    .unwrap()
    .to_string();
  let refused = server.call("session/delete", json!({"id": current}));
  assert!(refused["error"].is_object(), "{refused}");
  let deleted = server.call("session/delete", json!({"id": first}));
  assert_eq!(deleted["result"]["history"], true, "{deleted}");
  let found = server.call(
    "history/search",
    json!({"query": "staging database port", "limit": 3}),
  );
  assert!(
    found["result"]["hits"]
      .as_array()
      .unwrap()
      .iter()
      .all(|h| h["conversation"] != first.as_str()),
    "{found}"
  );
  // Started in the same second, the current conversation's id is the
  // first one's with `-2` added: compare whole ids.
  let list = server.call("session/list", json!({}));
  let ids: Vec<&str> = list["result"]["sessions"]
    .as_array()
    .unwrap()
    .iter()
    .map(|s| s["id"].as_str().unwrap())
    .collect();
  assert_eq!(ids, [current.as_str()], "{list}");
}

#[test]
fn the_history_stays_off_without_the_memory() {
  let (url, seen) = mock(|_| Reply::Text("noted".into()));
  let config = format!("{HISTORY_ON}\n[memory]\nenabled = false\n");
  let dir = scratch("history-off", &config);
  let mut server = Server::start(&dir, &url, &[]);
  server.turn("The staging database listens on port 6543.");
  server.call("session/new", json!({}));
  let found = server.call("history/search", json!({"query": "staging"}));
  assert_eq!(found["result"]["enabled"], false, "{found}");
  server.turn("Which port?");
  let asked = seen.lock().unwrap().clone();
  assert!(asked.iter().all(|r| !has_tool(r, "search_history")));
  assert!(!dir.join("data/conversation-history").exists());
}

#[test]
fn chook_sessions_lists_and_deletes_saved_conversations() {
  let (url, _) = mock(|_| Reply::Text("noted".into()));
  let dir = scratch("sessions-rm", HISTORY_ON);
  let id = {
    let mut server = Server::start(&dir, &url, &[]);
    server.turn("Plan the release of version 3.");
    let list = server.call("session/list", json!({}));
    // Ending the session puts the conversation into the history.
    server.call("shutdown", json!({}));
    assert!(server.child.wait().unwrap().success());
    list["result"]["sessions"][0]["id"]
      .as_str()
      .unwrap()
      .to_string()
  };
  assert!(dir.join("data/conversation-history/projects").is_dir());
  // A document set of its own, to see it go along.
  let docs = dir.join("data/documents/conversations").join(&id);
  std::fs::create_dir_all(&docs).unwrap();
  std::fs::write(docs.join("set.json"), "{}").unwrap();
  let chook = |args: &[&str]| {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chook"));
    cmd.args(args).env_clear();
    // What a Windows program needs besides PATH.
    for var in ["PATH", "SYSTEMROOT", "WINDIR", "TEMP", "TMP"] {
      if let Some(v) = std::env::var_os(var) {
        cmd.env(var, v);
      }
    }
    cmd
      .env("HOME", &dir)
      .env("USERPROFILE", &dir)
      .env("APPDATA", dir.join("appdata"))
      .env("CHOOK_DATA_DIR", dir.join("data"))
      .env("CHOOK_CONFIG", dir.join("config.toml"))
      .stdin(Stdio::null());
    // Without a terminal, as the test means: chook asks on the terminal
    // device (/dev/tty, CONIN$) even when stdin is not one, so a child of
    // a terminal or console waits for an answer nobody gives.
    #[cfg(unix)]
    {
      use std::os::unix::process::CommandExt;
      // SAFETY: setsid is async-signal-safe and touches no memory.
      unsafe {
        cmd.pre_exec(|| {
          libc::setsid();
          Ok(())
        });
      }
    }
    #[cfg(windows)]
    {
      use std::os::windows::process::CommandExt;
      const DETACHED_PROCESS: u32 = 0x0000_0008;
      cmd.creation_flags(DETACHED_PROCESS);
    }
    cmd.output().unwrap()
  };
  let out = chook(&["sessions", "list"]);
  let text = String::from_utf8_lossy(&out.stdout).to_string();
  assert!(out.status.success(), "{out:?}");
  assert!(
    text.starts_with(&format!("{id}  Plan the release")),
    "{text}"
  );
  // Without a terminal it does not delete without --yes.
  let out = chook(&["sessions", "rm", &id]);
  assert!(!out.status.success());
  assert!(dir.join(format!("data/conversations/{id}.json")).exists());
  let out = chook(&["sessions", "rm", &id, "--yes"]);
  let text = String::from_utf8_lossy(&out.stdout).to_string();
  assert!(out.status.success(), "{out:?}");
  let want = format!(
    "deleted \"Plan the release of version 3.\" ({id}) with its documents \
     and its passages in the conversation history"
  );
  assert!(text.starts_with(&want), "{text}");
  assert!(!dir.join(format!("data/conversations/{id}.json")).exists());
  assert!(!docs.exists());
  let out = chook(&["sessions", "rm", &id, "--yes"]);
  assert!(!out.status.success());
}
