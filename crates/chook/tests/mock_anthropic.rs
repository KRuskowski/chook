//! End-to-end tests of `protocol = "anthropic"` against a mock of the
//! Claude Messages API on a free local port. The mock answers with the
//! server-sent events and JSON shapes of the Claude API documentation
//! (streaming, tool use, models, errors) and records every request, so the
//! tests can check headers and request bodies exactly. The chook binary
//! runs with a throw-away HOME, config and data folder: no network access,
//! no real key, nothing of the developer's own setup is touched.

mod common;

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::{Value, json};

#[derive(Debug, Clone)]
struct Request {
  method: String,
  target: String,
  headers: Vec<(String, String)>,
  body: String,
}

impl Request {
  fn header(&self, name: &str) -> Option<&str> {
    self
      .headers
      .iter()
      .find(|(n, _)| n == name)
      .map(|(_, v)| v.as_str())
  }

  fn json(&self) -> Value {
    serde_json::from_str(&self.body).unwrap()
  }
}

/// What the mock sends for one `POST /v1/messages`.
enum Reply {
  /// The `data` of each server-sent event, in order.
  Events(Vec<Value>),
  /// An error status with an Anthropic error body.
  Status(u16, Value),
}

type Router = Arc<dyn Fn(&Request) -> Option<Reply> + Send + Sync>;

/// Key the mock refuses with 401.
const REJECTED_KEY: &str = "expired-test";

struct MockServer {
  url: String,
  requests: Arc<Mutex<Vec<Request>>>,
}

impl MockServer {
  fn scripted(replies: Vec<Reply>) -> MockServer {
    let replies = Mutex::new(VecDeque::from(replies));
    MockServer::routed(move |_| replies.lock().unwrap().pop_front())
  }

  fn routed(
    router: impl Fn(&Request) -> Option<Reply> + Send + Sync + 'static,
  ) -> MockServer {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    // The root, as for the real API: chook appends /v1/... itself.
    let url = format!("http://{}", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let router: Router = Arc::new(router);
    let log = Arc::clone(&requests);
    thread::spawn(move || {
      for stream in listener.incoming().flatten() {
        let log = Arc::clone(&log);
        let router = Arc::clone(&router);
        thread::spawn(move || serve(stream, &log, &router));
      }
    });
    MockServer { url, requests }
  }

  fn requests(&self) -> Vec<Request> {
    self.requests.lock().unwrap().clone()
  }

  fn messages_requests(&self) -> Vec<Request> {
    self
      .requests()
      .into_iter()
      .filter(|r| r.target == "/v1/messages")
      .collect()
  }
}

fn read_request(stream: &TcpStream) -> Option<Request> {
  let mut reader = BufReader::new(stream);
  let mut line = String::new();
  reader.read_line(&mut line).ok()?;
  let mut parts = line.split_whitespace();
  let method = parts.next()?.to_string();
  let target = parts.next()?.to_string();
  let mut headers = Vec::new();
  loop {
    let mut h = String::new();
    reader.read_line(&mut h).ok()?;
    let h = h.trim_end();
    if h.is_empty() {
      break;
    }
    let (name, value) = h.split_once(':')?;
    headers.push((name.trim().to_lowercase(), value.trim().to_string()));
  }
  let len = headers
    .iter()
    .find(|(n, _)| n == "content-length")
    .and_then(|(_, v)| v.parse().ok())
    .unwrap_or(0);
  let mut body = vec![0; len];
  reader.read_exact(&mut body).ok()?;
  Some(Request {
    method,
    target,
    headers,
    body: String::from_utf8_lossy(&body).into_owned(),
  })
}

fn error_body(kind: &str, message: &str) -> Value {
  json!({"type": "error", "error": {"type": kind, "message": message},
    "request_id": "req_test"})
}

fn serve(mut stream: TcpStream, log: &Mutex<Vec<Request>>, router: &Router) {
  let Some(req) = read_request(&stream) else {
    return;
  };
  log.lock().unwrap().push(req.clone());
  let send = |stream: &mut TcpStream, status: u16, body: &str| {
    let _ = write!(
      stream,
      "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\n\
       Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
      body.len()
    );
  };
  if req.headers.iter().any(|(_, v)| v.contains(REJECTED_KEY)) {
    let body = error_body("authentication_error", "invalid x-api-key");
    send(&mut stream, 401, &body.to_string());
    return;
  }
  let path = req.target.split('?').next().unwrap_or("");
  match (req.method.as_str(), path) {
    ("GET", "/v1/models") => {
      // Two pages, paginated with after_id / has_more / last_id.
      let body = if req.target.contains("after_id=claude-a") {
        json!({"data": [{"type": "model", "id": "claude-c",
          "display_name": "C", "created_at": "2026-01-01T00:00:00Z"}],
          "has_more": false, "first_id": "claude-c", "last_id": "claude-c"})
      } else {
        json!({"data": [
          {"type": "model", "id": "claude-b", "display_name": "B",
           "created_at": "2026-01-02T00:00:00Z"},
          {"type": "model", "id": "claude-a", "display_name": "A",
           "created_at": "2026-01-01T00:00:00Z"}],
          "has_more": true, "first_id": "claude-b", "last_id": "claude-a"})
      };
      send(&mut stream, 200, &body.to_string());
    }
    ("POST", "/v1/messages") => {
      match router(&req).unwrap_or_else(|| text_reply("Hello from Claude")) {
        Reply::Status(status, body) => {
          send(&mut stream, status, &body.to_string())
        }
        Reply::Events(events) => {
          let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
             Cache-Control: no-cache\r\nConnection: close\r\n\r\n"
          );
          for data in events {
            let kind = data["type"].as_str().unwrap_or("").to_string();
            let _ = write!(stream, "event: {kind}\ndata: {data}\n\n");
            let _ = stream.flush();
            thread::sleep(Duration::from_millis(2));
          }
        }
      }
    }
    _ => send(
      &mut stream,
      404,
      &error_body("not_found_error", "nope").to_string(),
    ),
  }
}

// --- Replies, shaped like the streams in the API docs ------------------

fn message_start(input: u64, cache_read: u64, cache_write: u64) -> Value {
  json!({"type": "message_start", "message": {
    "id": "msg_test", "type": "message", "role": "assistant", "content": [],
    "model": "claude-opus-5-5", "stop_reason": null, "stop_sequence": null,
    "usage": {"input_tokens": input, "cache_read_input_tokens": cache_read,
      "cache_creation_input_tokens": cache_write, "output_tokens": 1}}})
}

fn message_end(stop_reason: &str, output: u64) -> Vec<Value> {
  vec![
    json!({"type": "message_delta", "delta": {"stop_reason": stop_reason,
      "stop_sequence": null}, "usage": {"output_tokens": output}}),
    json!({"type": "message_stop"}),
  ]
}

/// A thinking block (omitted text, as by default) with its signature.
fn thinking(index: usize, signature: &str) -> Vec<Value> {
  vec![
    json!({"type": "content_block_start", "index": index,
      "content_block": {"type": "thinking", "thinking": "", "signature": ""}}),
    json!({"type": "content_block_delta", "index": index,
      "delta": {"type": "thinking_delta", "thinking": ""}}),
    json!({"type": "content_block_delta", "index": index,
      "delta": {"type": "signature_delta", "signature": signature}}),
    json!({"type": "content_block_stop", "index": index}),
  ]
}

fn text(index: usize, text: &str) -> Vec<Value> {
  let (a, b) = text.split_at(text.len() / 2);
  vec![
    json!({"type": "content_block_start", "index": index,
      "content_block": {"type": "text", "text": ""}}),
    json!({"type": "ping"}),
    json!({"type": "content_block_delta", "index": index,
      "delta": {"type": "text_delta", "text": a}}),
    json!({"type": "content_block_delta", "index": index,
      "delta": {"type": "text_delta", "text": b}}),
    json!({"type": "content_block_stop", "index": index}),
  ]
}

/// A `tool_use` block whose input arrives in three `input_json_delta`s.
fn tool_use(index: usize, id: &str, name: &str, input: Value) -> Vec<Value> {
  let input = input.to_string();
  let (a, rest) = input.split_at(input.len() / 3);
  let (b, c) = rest.split_at(rest.len() / 2);
  let mut out = vec![json!({"type": "content_block_start", "index": index,
    "content_block": {"type": "tool_use", "id": id, "name": name,
      "input": {}}})];
  for piece in ["", a, b, c] {
    out.push(json!({"type": "content_block_delta", "index": index,
      "delta": {"type": "input_json_delta", "partial_json": piece}}));
  }
  out.push(json!({"type": "content_block_stop", "index": index}));
  out
}

fn text_reply(answer: &str) -> Reply {
  let mut events = vec![message_start(25, 3000, 1000)];
  events.extend(text(0, answer));
  events.extend(message_end("end_turn", 15));
  Reply::Events(events)
}

// --- Running chook ------------------------------------------------------

struct Sandbox {
  dir: PathBuf,
}

impl Sandbox {
  fn new(name: &str) -> Sandbox {
    let dir = std::env::temp_dir()
      .join(format!("chook-anth-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Sandbox { dir }
  }

  fn write_config(&self, text: &str) {
    std::fs::write(self.dir.join("config.toml"), text).unwrap();
  }

  fn command(&self, args: &[&str], env: &[(&str, &str)]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chook"));
    cmd
      .args(args)
      // Tests never download the local model.
      .env_clear()
      .env("CHOOK_NO_MODEL_DOWNLOAD", "1")
      .stdin(Stdio::null())
      .current_dir(&self.dir);
    for var in ["PATH", "SYSTEMROOT", "WINDIR", "TEMP", "TMP"] {
      if let Some(v) = std::env::var_os(var) {
        cmd.env(var, v);
      }
    }
    cmd
      .env("HOME", &self.dir)
      .env("USERPROFILE", &self.dir)
      .env("APPDATA", self.dir.join("appdata"))
      .env("XDG_CONFIG_HOME", self.dir.join("xdg-config"))
      .env("XDG_DATA_HOME", self.dir.join("xdg-data"))
      .env("CHOOK_CONFIG", self.dir.join("config.toml"))
      .env("NO_COLOR", "1");
    // Windows finds its data folder through the shell, not APPDATA: name
    // it, where the tests look for it elsewhere.
    #[cfg(windows)]
    cmd.env("CHOOK_DATA_DIR", self.dir.join("xdg-data").join("chook"));
    for (k, v) in env {
      cmd.env(k, v);
    }
    cmd
  }

  fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
    self.command(args, env).output().expect("run chook")
  }

  /// Like `run`, in `dir`, without a controlling terminal.
  fn run_detached(
    &self,
    dir: &Path,
    args: &[&str],
    env: &[(&str, &str)],
  ) -> Output {
    let mut cmd = self.command(args, env);
    cmd.current_dir(dir);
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
    // Windows: no console, which chook would ask on (CONIN$) and wait.
    #[cfg(windows)]
    {
      use std::os::windows::process::CommandExt;
      const DETACHED_PROCESS: u32 = 0x0000_0008;
      cmd.creation_flags(DETACHED_PROCESS);
    }
    cmd.output().expect("run chook")
  }

  fn project(&self, files: &[(&str, &str)]) -> PathBuf {
    let dir = self.dir.join("project");
    std::fs::create_dir_all(&dir).unwrap();
    for (name, text) in files {
      std::fs::write(dir.join(name), text).unwrap();
    }
    dir
  }
}

impl Drop for Sandbox {
  fn drop(&mut self) {
    let _ = std::fs::remove_dir_all(&self.dir);
  }
}

fn stdout(out: &Output) -> String {
  String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
  String::from_utf8_lossy(&out.stderr).into_owned()
}

fn assert_ok(out: &Output) {
  assert!(
    out.status.success(),
    "chook failed\nstdout: {}\nstderr: {}",
    stdout(out),
    stderr(out)
  );
}

/// The built-in `anthropic` provider, pointed at the mock.
fn preset_config(mock: &MockServer) -> String {
  format!("[providers.anthropic]\nurl = \"{}\"\n", mock.url)
}

const KEY_ENV: (&str, &str) = ("ANTHROPIC_API_KEY", "test");

/// The exact text of the JSON value of the top-level `key` in the object
/// `body`, as sent (to compare bytes, not parsed values).
fn raw_field<'a>(body: &'a str, key: &str) -> &'a str {
  let bytes = body.as_bytes();
  // Where the value of the top-level key starts, then where it ends.
  let mut start = None;
  let (mut depth, mut in_str, mut escaped) = (0i32, false, false);
  let mut str_start = 0;
  for (i, &b) in bytes.iter().enumerate() {
    if in_str {
      match (escaped, b) {
        (true, _) => escaped = false,
        (false, b'\\') => escaped = true,
        (false, b'"') => {
          in_str = false;
          let is_key = body[i + 1..].trim_start().starts_with(':');
          if start.is_none()
            && depth == 1
            && is_key
            && &body[str_start..i] == key
          {
            let colon = i + 1 + body[i + 1..].find(':').unwrap();
            start = Some(colon + 1);
          }
        }
        _ => {}
      }
      continue;
    }
    match b {
      b'"' => {
        in_str = true;
        str_start = i + 1;
      }
      b'[' | b'{' => depth += 1,
      b']' | b'}' => depth -= 1,
      b',' if depth == 1 => {
        if let Some(s) = start {
          return body[s..i].trim();
        }
      }
      _ => {}
    }
    if depth == 0
      && let Some(s) = start
    {
      return body[s..i].trim();
    }
  }
  panic!("no top-level {key}")
}

// --- Tests --------------------------------------------------------------

#[test]
fn preset_streams_text_with_x_api_key_and_no_sampling() {
  let mock = MockServer::scripted(vec![]);
  let sb = Sandbox::new("text");
  sb.write_config(&preset_config(&mock));
  let out = sb.run(
    &["-p", "anthropic", "--chat", "-q", "-t", "0.2", "say", "hi"],
    &[KEY_ENV],
  );
  assert_ok(&out);
  assert_eq!(stdout(&out), "Hello from Claude\n");
  assert!(
    stderr(&out).contains("--temperature is not sent"),
    "{}",
    stderr(&out)
  );

  let reqs = mock.requests();
  assert_eq!(reqs.len(), 1, "{reqs:#?}");
  let req = &reqs[0];
  assert_eq!(
    (req.method.as_str(), req.target.as_str()),
    ("POST", "/v1/messages")
  );
  assert_eq!(req.header("x-api-key"), Some("test"));
  assert_eq!(req.header("authorization"), None);
  assert_eq!(req.header("anthropic-version"), Some("2026-10-21"));
  assert_eq!(req.header("anthropic-beta"), None);
  let body = req.json();
  assert_eq!(body["model"], "claude-opus-5-5");
  assert_eq!(body["stream"], true);
  assert_eq!(body["max_tokens"], 64000);
  assert_eq!(body["cache_control"], json!({"type": "ephemeral"}));
  assert_eq!(body["thinking"], json!({"type": "adaptive"}));
  for absent in ["temperature", "top_p", "top_k"] {
    assert!(body.get(absent).is_none(), "{absent}: {body:#}");
  }
  // A plain chat offers only chook_help, with its line in the system
  // prompt.
  assert_eq!(body["tools"][0]["name"], "chook_help", "{body:#}");
  assert_eq!(body["tools"].as_array().unwrap().len(), 1, "{body:#}");
  assert!(
    body["system"].to_string().contains("chook_help"),
    "{body:#}"
  );
  assert_eq!(
    body["messages"],
    json!([{"role": "user", "content": [{"type": "text", "text": "say hi"}]}])
  );
}

#[test]
fn ant_login_token_goes_as_bearer_with_the_oauth_beta() {
  let mock = MockServer::scripted(vec![]);
  let sb = Sandbox::new("bearer");
  sb.write_config(&format!(
    "[providers.claude]\nurl = \"{}\"\nprotocol = \"anthropic\"\n\
     auth = \"bearer\"\nkey_cmd = \"echo tok-test\"\n\
     model = \"claude-sonnet-5-5\"\n\
     headers = {{ \"anthropic-beta\" = \"oauth-2025-04-20\" }}\n",
    mock.url
  ));
  let out = sb.run(&["-p", "claude", "--chat", "-q", "hi"], &[]);
  assert_ok(&out);
  let req = &mock.requests()[0];
  assert_eq!(req.header("authorization"), Some("Bearer tok-test"));
  assert_eq!(req.header("x-api-key"), None);
  assert_eq!(req.header("anthropic-beta"), Some("oauth-2025-04-20"));
  assert_eq!(req.header("anthropic-version"), Some("2026-10-21"));
  assert_eq!(req.json()["model"], "claude-sonnet-5-5");
  // Header values are secrets as far as chook knows: never printed.
  let shown = sb.run(&["--providers"], &[]);
  assert!(!stdout(&shown).contains("oauth-2025"), "{}", stdout(&shown));
  assert!(
    stdout(&shown).contains("anthropic protocol"),
    "{}",
    stdout(&shown)
  );
}

#[cfg(unix)]
#[test]
fn expired_token_from_key_cmd_is_fetched_again() {
  let mock = MockServer::scripted(vec![]);
  let sb = Sandbox::new("refresh");
  // The first run of the command prints a token the mock refuses, every
  // later one a fresh token.
  let marker = sb.dir.join("ran-once");
  let script = sb.dir.join("token.sh");
  std::fs::write(
    &script,
    format!(
      "if [ -e '{m}' ]; then echo tok-fresh; \
       else touch '{m}'; echo {REJECTED_KEY}; fi\n",
      m = marker.display()
    ),
  )
  .unwrap();
  sb.write_config(&format!(
    "[providers.claude]\nurl = \"{}\"\nprotocol = \"anthropic\"\n\
     auth = \"bearer\"\nkey_cmd = \"sh '{}'\"\n",
    mock.url,
    script.display()
  ));
  let out = sb.run(
    &[
      "-p",
      "claude",
      "-m",
      "claude-opus-5-5",
      "--chat",
      "-q",
      "hi",
    ],
    &[],
  );
  assert_ok(&out);
  let auth: Vec<_> = mock
    .requests()
    .iter()
    .map(|r| r.header("authorization").unwrap_or("").to_string())
    .collect();
  assert_eq!(
    auth,
    vec![
      format!("Bearer {REJECTED_KEY}"),
      "Bearer tok-fresh".to_string()
    ]
  );
}

#[test]
fn rejected_key_is_explained() {
  let mock = MockServer::scripted(vec![]);
  let sb = Sandbox::new("rejected");
  sb.write_config(&preset_config(&mock));
  let out = sb.run(
    &["-p", "anthropic", "--chat", "-q", "hi"],
    &[("ANTHROPIC_API_KEY", REJECTED_KEY)],
  );
  assert!(!out.status.success());
  assert!(
    stderr(&out).contains("rejected the key"),
    "{}",
    stderr(&out)
  );
}

#[test]
fn list_models_follows_every_page() {
  let mock = MockServer::scripted(vec![]);
  let sb = Sandbox::new("models");
  sb.write_config(&preset_config(&mock));
  let out = sb.run(&["-p", "anthropic", "-l"], &[KEY_ENV]);
  assert_ok(&out);
  assert_eq!(stdout(&out), "claude-a\nclaude-b\nclaude-c\n");
  let reqs = mock.requests();
  let targets: Vec<&str> = reqs.iter().map(|r| r.target.as_str()).collect();
  assert_eq!(
    targets,
    vec![
      "/v1/models?limit=1000",
      "/v1/models?limit=1000&after_id=claude-a"
    ]
  );
  for r in &reqs {
    assert_eq!(r.header("x-api-key"), Some("test"));
    assert_eq!(r.header("anthropic-version"), Some("2026-10-21"));
  }
}

/// Agent mode: the model thinks, says a sentence and calls read_file; the
/// second request must replay that turn exactly and answer the call with
/// one `tool_result`, while tools and system stay the same bytes.
#[test]
fn tool_use_round_trip_replays_the_turn_and_keeps_the_prefix() {
  let mut first = vec![message_start(900, 0, 0)];
  first.extend(thinking(0, "sig-first"));
  first.extend(text(1, "Let me read it."));
  first.extend(tool_use(
    2,
    "toolu_r1",
    "read_file",
    json!({"path": "notes.txt"}),
  ));
  first.extend(message_end("tool_use", 40));
  let mock = MockServer::scripted(vec![
    Reply::Events(first),
    text_reply("The notes say hello."),
  ]);
  let sb = Sandbox::new("agent");
  sb.write_config(&preset_config(&mock));
  let project = sb.project(&[("notes.txt", "hello from the notes\n")]);
  let out = sb.run_detached(
    &project,
    &["-p", "anthropic", "-q", "--agent", "what is in notes.txt?"],
    &[KEY_ENV],
  );
  assert_ok(&out);
  assert_eq!(stdout(&out), "Let me read it.\nThe notes say hello.\n");

  let reqs = mock.messages_requests();
  assert_eq!(reqs.len(), 2, "{reqs:#?}");
  let (a, b) = (reqs[0].json(), reqs[1].json());
  // The agent's instructions are the top-level system prompt, cached.
  assert!(
    a["system"][0]["text"]
      .as_str()
      .unwrap()
      .contains("relative to that folder"),
    "{a:#}"
  );
  assert_eq!(
    a["system"][0]["cache_control"],
    json!({"type": "ephemeral"})
  );
  assert!(
    a["messages"]
      .as_array()
      .unwrap()
      .iter()
      .all(|m| m["role"] != "system")
  );
  let names: Vec<&str> = a["tools"]
    .as_array()
    .unwrap()
    .iter()
    .map(|t| t["name"].as_str().unwrap())
    .collect();
  assert!(names.contains(&"read_file"), "{names:?}");
  assert!(a["tools"][0]["input_schema"].is_object(), "{a:#}");
  assert!(a["tools"][0].get("function").is_none(), "{a:#}");

  // The assistant turn comes back exactly as streamed.
  assert_eq!(
    b["messages"][1],
    json!({"role": "assistant", "content": [
      {"type": "thinking", "thinking": "", "signature": "sig-first"},
      {"type": "text", "text": "Let me read it."},
      {"type": "tool_use", "id": "toolu_r1", "name": "read_file",
       "input": {"path": "notes.txt"}},
    ]})
  );
  let results = b["messages"][2]["content"].as_array().unwrap();
  assert_eq!(b["messages"][2]["role"], "user");
  assert_eq!(results.len(), 1, "{b:#}");
  assert_eq!(results[0]["type"], "tool_result");
  assert_eq!(results[0]["tool_use_id"], "toolu_r1");
  assert!(results[0].get("is_error").is_none());
  assert!(
    results[0]["content"]
      .as_str()
      .unwrap()
      .contains("hello from the notes"),
    "{b:#}"
  );
  assert_eq!(b["messages"].as_array().unwrap().len(), 3);
  // Byte-identical tools and system, and the first request's messages as
  // an unchanged prefix: what prompt caching and thinking need.
  for key in ["tools", "system", "thinking", "cache_control"] {
    assert_eq!(
      raw_field(&reqs[0].body, key),
      raw_field(&reqs[1].body, key),
      "{key}"
    );
  }
  let first_messages = raw_field(&reqs[0].body, "messages");
  let second_messages = raw_field(&reqs[1].body, "messages");
  assert!(
    second_messages.starts_with(&first_messages[..first_messages.len() - 1]),
    "{first_messages}\n{second_messages}"
  );
}

#[test]
fn parallel_calls_get_their_results_in_one_message_with_is_error() {
  let mut first = vec![message_start(900, 0, 0)];
  first.extend(tool_use(
    0,
    "toolu_ok",
    "read_file",
    json!({"path": "a.txt"}),
  ));
  first.extend(tool_use(
    1,
    "toolu_bad",
    "read_file",
    json!({"path": "../outside.txt"}),
  ));
  first.extend(message_end("tool_use", 40));
  let mock =
    MockServer::scripted(vec![Reply::Events(first), text_reply("Done.")]);
  let sb = Sandbox::new("parallel");
  sb.write_config(&preset_config(&mock));
  let project = sb.project(&[("a.txt", "alpha\n")]);
  let out = sb.run_detached(
    &project,
    &["-p", "anthropic", "-q", "--agent", "read both"],
    &[KEY_ENV],
  );
  assert_ok(&out);
  let reqs = mock.messages_requests();
  assert_eq!(reqs.len(), 2, "{reqs:#?}");
  let b = reqs[1].json();
  let messages = b["messages"].as_array().unwrap();
  assert_eq!(messages.len(), 3, "{b:#}");
  let results = messages[2]["content"].as_array().unwrap();
  let ids: Vec<&str> = results
    .iter()
    .map(|r| r["tool_use_id"].as_str().unwrap())
    .collect();
  assert_eq!(ids, vec!["toolu_ok", "toolu_bad"]);
  assert!(results[0].get("is_error").is_none(), "{b:#}");
  assert!(results[0]["content"].as_str().unwrap().contains("alpha"));
  assert_eq!(results[1]["is_error"], true, "{b:#}");
}

#[test]
fn refusal_is_reported_with_its_category() {
  let mut events = vec![message_start(412, 0, 0)];
  events.push(json!({"type": "message_delta", "delta": {
    "stop_reason": "refusal", "stop_sequence": null,
    "stop_details": {"type": "refusal", "category": "cyber",
      "explanation":
        "This request was declined because it could enable cyber harm."}},
    "usage": {"output_tokens": 0}}));
  events.push(json!({"type": "message_stop"}));
  let mock = MockServer::scripted(vec![Reply::Events(events)]);
  let sb = Sandbox::new("refusal");
  sb.write_config(&preset_config(&mock));
  let out = sb.run(&["-p", "anthropic", "--chat", "-q", "hi"], &[KEY_ENV]);
  assert!(!out.status.success());
  let err = stderr(&out);
  assert!(
    err.contains("declined to answer (category: cyber)"),
    "{err}"
  );
  assert!(err.contains("another model"), "{err}");
}

#[test]
fn error_event_mid_stream_is_reported() {
  let mut events = vec![message_start(10, 0, 0)];
  events.extend(text(0, "partial")[..3].to_vec());
  events.push(
    json!({"type": "error", "error": {"type": "overloaded_error",
    "message": "Overloaded"}}),
  );
  let mock = MockServer::scripted(vec![Reply::Events(events)]);
  let sb = Sandbox::new("error-event");
  sb.write_config(&preset_config(&mock));
  let out = sb.run(&["-p", "anthropic", "--chat", "-q", "hi"], &[KEY_ENV]);
  assert!(!out.status.success());
  assert!(stderr(&out).contains("overloaded"), "{}", stderr(&out));
}

/// A continued conversation sends the stored thinking block back. When the
/// API refuses it as bound to a different conversation (here: always, as
/// after a mode switch), chook asks once more with drop_block.
#[test]
fn thinking_survives_continue_and_a_mismatch_is_recovered() {
  let mock = MockServer::routed(|req| {
    let body: Value = serde_json::from_str(&req.body).unwrap();
    let replays_thinking = body["messages"]
      .as_array()
      .unwrap()
      .iter()
      .flat_map(|m| m["content"].as_array().cloned().unwrap_or_default())
      .any(|b| b["type"] == "thinking");
    let drops = body["thinking"]["block_binding"]["prefix_mismatch_behavior"]
      == "drop_block";
    if replays_thinking && !drops {
      return Some(Reply::Status(
        400,
        error_body(
          "invalid_request_error",
          "messages.1.content.0: Invalid signature in thinking block: the \
           block is bound to a different conversation",
        ),
      ));
    }
    let mut events = vec![message_start(30, 0, 0)];
    events.extend(thinking(0, "sig-turn"));
    events.extend(text(1, "Answer."));
    events.extend(message_end("end_turn", 5));
    Some(Reply::Events(events))
  });
  let sb = Sandbox::new("continue");
  sb.write_config(&preset_config(&mock));
  assert_ok(&sb.run(&["-p", "anthropic", "--chat", "-q", "one"], &[KEY_ENV]));
  let out = sb.run(
    &["-p", "anthropic", "--chat", "-q", "-c", "two"],
    &[KEY_ENV],
  );
  assert_ok(&out);
  assert_eq!(stdout(&out), "Answer.\n");

  let reqs = mock.messages_requests();
  assert_eq!(reqs.len(), 3, "{reqs:#?}");
  let replayed = reqs[1].json();
  assert_eq!(
    replayed["messages"][1]["content"][0],
    json!({"type": "thinking", "thinking": "", "signature": "sig-turn"})
  );
  assert_eq!(reqs[1].header("anthropic-beta"), None);
  assert_eq!(
    reqs[2].header("anthropic-beta"),
    Some("thinking-binding-controls-2026-08-01")
  );
  assert_eq!(
    reqs[2].json()["thinking"]["block_binding"],
    json!({"prefix_mismatch_behavior": "drop_block"})
  );
  assert_eq!(reqs[2].json()["messages"], replayed["messages"]);
}

#[test]
fn bad_header_in_config_is_refused_without_showing_the_value() {
  let sb = Sandbox::new("bad-header");
  sb.write_config(
    "[providers.claude]\nurl = \"https://example.invalid\"\n\
     protocol = \"anthropic\"\n\
     headers = { \"x-secret\" = \"line\\nbreak-test\" }\n",
  );
  let out = sb.run(&["--providers"], &[]);
  assert!(!out.status.success());
  let err = stderr(&out);
  assert!(err.contains("not a valid header value"), "{err}");
  assert!(!err.contains("break-test"), "{err}");
}

fn git(dir: &Path, args: &[&str]) {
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
  assert!(out.status.success(), "git {args:?}");
}

fn is_helper(req: &Request) -> bool {
  req.json()["system"][0]["text"]
    .as_str()
    .is_some_and(|s| s.contains("You are a helper agent"))
}

fn tool_results(req: &Request) -> usize {
  req.json()["messages"]
    .as_array()
    .unwrap()
    .iter()
    .flat_map(|m| m["content"].as_array().cloned().unwrap_or_default())
    .filter(|b| b["type"] == "tool_result")
    .count()
}

fn calls(id: &str, name: &str, input: Value) -> Reply {
  let mut events = vec![message_start(100, 0, 0)];
  events.extend(tool_use(0, id, name, input));
  events.extend(message_end("tool_use", 10));
  Reply::Events(events)
}

/// A helper agent started on the native protocol talks to the same
/// provider the same way: Messages API, x-api-key, the session's model.
#[test]
fn helpers_inherit_the_native_provider() {
  let sb = Sandbox::new("helpers");
  let project = sb.project(&[("calc.py", "x = 1\n")]);
  git(&project, &["init", "-q", "-b", "main"]);
  git(&project, &["config", "user.name", "Test Person"]);
  git(&project, &["config", "user.email", "test@example.com"]);
  git(&project, &["config", "commit.gpgsign", "false"]);
  // Line endings as written, whatever the system git config says.
  git(&project, &["config", "core.autocrlf", "false"]);
  git(&project, &["add", "-A"]);
  git(&project, &["commit", "-q", "-m", "initial"]);
  let mock = MockServer::routed(|req| {
    if is_helper(req) {
      return Some(text_reply("Looked at calc.py."));
    }
    Some(match tool_results(req) {
      0 => calls(
        "toolu_spawn",
        "spawn_agent",
        json!({"task": "look at calc.py", "name": "look"}),
      ),
      1 => calls("toolu_wait", "wait_agents", json!({})),
      _ => text_reply("The helper is done."),
    })
  });
  sb.write_config(&format!(
    "workspaces_dir = '{}'\n{}",
    sb.dir.join("ws").display(),
    preset_config(&mock)
  ));
  let out = sb.run_detached(
    &project,
    &[
      "-p",
      "anthropic",
      "-m",
      "claude-sonnet-5-5",
      "-q",
      "--yes",
      "go",
    ],
    &[KEY_ENV],
  );
  assert_ok(&out);
  assert_eq!(stdout(&out), "The helper is done.\n", "{}", stderr(&out));
  let reqs = mock.messages_requests();
  let helper: Vec<&Request> = reqs.iter().filter(|r| is_helper(r)).collect();
  assert_eq!(helper.len(), 1, "{}", stderr(&out));
  let h = helper[0];
  assert_eq!(h.header("x-api-key"), Some("test"));
  assert_eq!(h.header("anthropic-version"), Some("2026-10-21"));
  assert_eq!(h.json()["model"], "claude-sonnet-5-5");
  assert!(h.json()["tools"][0]["input_schema"].is_object());
  let waited = reqs
    .iter()
    .filter(|r| !is_helper(r))
    .find(|r| tool_results(r) == 2)
    .expect("request after wait_agents")
    .json();
  let text = waited.to_string();
  assert!(text.contains("Looked at calc.py."), "{text}");
}

#[test]
fn effort_goes_into_output_config_for_models_that_take_it() {
  let mock = MockServer::scripted(vec![]);
  let sb = Sandbox::new("effort");
  sb.write_config(&format!("{}effort = \"xhigh\"\n", preset_config(&mock)));
  let ask = |extra: &[&str]| {
    let mut args = vec!["-p", "anthropic", "--chat", "-q"];
    args.extend_from_slice(extra);
    args.push("hi");
    assert_ok(&sb.run(&args, &[KEY_ENV]));
  };
  // The provider section's level (the line lands in that section), on
  // the default model.
  ask(&[]);
  // The flag wins; Sonnet 4.6 has no xhigh, so it goes down to high.
  ask(&["-m", "claude-sonnet-4-6", "--effort", "xhigh"]);
  // Haiku 4.5 takes no effort: nothing is sent.
  ask(&["-m", "claude-haiku-4-5", "--effort", "high"]);
  let sent: Vec<Value> = mock
    .requests()
    .iter()
    .map(|r| r.json()["output_config"]["effort"].clone())
    .collect();
  assert_eq!(sent, [json!("xhigh"), json!("high"), Value::Null]);
}

/// A PDF with one line of text per page.
fn pdf(pages: &[String]) -> Vec<u8> {
  let n = pages.len();
  let mut objects: Vec<String> = vec![
    "<< /Type /Catalog /Pages 2 0 R >>".into(),
    format!(
      "<< /Type /Pages /Kids [{}] /Count {n} >>",
      (0..n)
        .map(|i| format!("{} 0 R", 4 + 2 * i))
        .collect::<Vec<_>>()
        .join(" ")
    ),
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
  ];
  for (i, text) in pages.iter().enumerate() {
    let content = format!("BT /F1 12 Tf 72 712 Td ({text}) Tj ET");
    objects.push(format!(
      "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {} 0 \
       R /Resources << /Font << /F1 3 0 R >> >> >>",
      5 + 2 * i
    ));
    objects.push(format!(
      "<< /Length {} >>\nstream\n{content}\nendstream",
      content.len()
    ));
  }
  let mut out = b"%PDF-1.4\n".to_vec();
  let mut offsets = Vec::new();
  for (i, body) in objects.iter().enumerate() {
    offsets.push(out.len());
    out.extend_from_slice(
      format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes(),
    );
  }
  let xref = out.len();
  out.extend_from_slice(
    format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
  );
  for o in offsets {
    out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
  }
  out.extend_from_slice(
    format!(
      "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
      objects.len() + 1
    )
    .as_bytes(),
  );
  out
}

fn tool_names(req: &Value) -> Vec<String> {
  req["tools"]
    .as_array()
    .into_iter()
    .flatten()
    .filter_map(|t| t["name"].as_str().map(str::to_string))
    .collect()
}

#[test]
fn a_long_pdf_is_indexed_and_searched_a_short_one_read_whole() {
  let pages: Vec<String> = (1..=120)
    .map(|i| {
      if i == 77 {
        "The secret fruit of the orchard is the pineapple.".to_string()
      } else {
        format!("Page {i} is about apple tree number {i} and its care.")
      }
    })
    .collect();
  let mut first = vec![message_start(900, 0, 0)];
  first.extend(tool_use(
    0,
    "toolu_d1",
    "search_document",
    json!({"query": "secret fruit"}),
  ));
  first.extend(message_end("tool_use", 20));
  let mock = MockServer::scripted(vec![
    Reply::Events(first),
    text_reply("The pineapple (p. 77)."),
    text_reply("Three pages."),
  ]);
  let sb = Sandbox::new("documents");
  sb.write_config(&preset_config(&mock));
  let project = sb.project(&[]);
  std::fs::write(project.join("orchard.pdf"), pdf(&pages)).unwrap();
  let out = sb.run_detached(
    &project,
    &[
      "-p",
      "anthropic",
      "-q",
      "-a",
      "orchard.pdf",
      "what is the secret fruit?",
    ],
    &[KEY_ENV],
  );
  assert_ok(&out);
  assert_eq!(stdout(&out), "The pineapple (p. 77).\n");
  let reqs = mock.messages_requests();
  assert_eq!(reqs.len(), 2, "{reqs:#?}");
  let (a, b) = (reqs[0].json(), reqs[1].json());
  // Over 100 pages: the outline as text, and the tools; no document
  // block.
  let names = tool_names(&a);
  assert!(names.contains(&"search_document".into()), "{names:?}");
  assert!(names.contains(&"read_document".into()), "{names:?}");
  let blocks = a["messages"][0]["content"].as_array().unwrap();
  assert!(blocks.iter().all(|b| b["type"] != "document"), "{a:#}");
  assert_eq!(blocks[0]["type"], "text");
  let outline = blocks[0]["text"].as_str().unwrap();
  assert!(
    outline.starts_with("<document name=\"orchard.pdf\""),
    "{outline}"
  );
  assert!(outline.contains("PDF, 120 pages"), "{outline}");
  assert!(!outline.contains("pineapple"), "{outline}");
  let result = &b["messages"][2]["content"][0];
  assert_eq!(result["type"], "tool_result");
  let found = result["content"].as_str().unwrap();
  assert!(found.contains("pineapple"), "{found}");
  // Short pages share a passage, which marks where each starts.
  assert!(found.contains("[orchard.pdf · pp. "), "{found}");
  assert!(
    found.contains("[p. 77] The secret fruit of the orchard"),
    "{found}"
  );
  // A short PDF goes as it is, and there is nothing to search.
  std::fs::write(project.join("short.pdf"), pdf(&pages[..3])).unwrap();
  let out = sb.run_detached(
    &project,
    &[
      "-p",
      "anthropic",
      "-q",
      "-a",
      "short.pdf",
      "how long is it?",
    ],
    &[KEY_ENV],
  );
  assert_ok(&out);
  let reqs = mock.messages_requests();
  let c = reqs[2].json();
  let blocks = c["messages"][0]["content"].as_array().unwrap();
  assert_eq!(blocks[0]["type"], "document", "{c:#}");
  assert!(!tool_names(&c).contains(&"search_document".into()));
}

/// The Claude API refuses a request that does not fit the window with
/// `prompt is too long`: chook compacts (the model writes the summary)
/// and sends the question once more, without the thinking blocks of the
/// answers before the compaction, which are bound to the old history.
#[test]
fn prompt_too_long_is_compacted_and_sent_again() {
  let summary_system = "You write the working summary";
  let mock = MockServer::routed(move |req| {
    let body: Value = serde_json::from_str(&req.body).unwrap();
    let system = body["system"][0]["text"].as_str().unwrap_or("");
    if system.starts_with(summary_system) {
      return Some(text_reply("## Goals\n- CLAUDE-SUMMARY"));
    }
    let sent = body["messages"].to_string();
    if sent.contains("TOO-LONG") && !sent.contains("CLAUDE-SUMMARY") {
      return Some(Reply::Status(
        400,
        error_body(
          "invalid_request_error",
          "prompt is too long: 1043211 tokens > 1000000 maximum",
        ),
      ));
    }
    let mut events = vec![message_start(30, 0, 0)];
    events.extend(thinking(0, "sig-answer"));
    events.extend(text(1, "Answer."));
    events.extend(message_end("end_turn", 5));
    Some(Reply::Events(events))
  });
  let sb = Sandbox::new("too-long");
  sb.write_config(&preset_config(&mock));
  let model = ["-p", "anthropic", "-m", "claude-haiku-5-5", "--chat", "-q"];
  let args = |rest: &[&'static str]| -> Vec<&'static str> {
    model.iter().chain(rest).copied().collect()
  };
  assert_ok(&sb.run(&args(&["first question"]), &[KEY_ENV]));
  assert_ok(&sb.run(&args(&["-c", "second question"]), &[KEY_ENV]));
  let out = sb.run(&args(&["-c", "TOO-LONG third"]), &[KEY_ENV]);
  assert_ok(&out);
  assert_eq!(stdout(&out), "Answer.\n");

  let reqs = mock.messages_requests();
  let n = reqs.len();
  // Refused, the summary, then the same question again.
  assert!(
    reqs[n - 3].json()["messages"]
      .to_string()
      .contains("TOO-LONG")
  );
  let summary = reqs[n - 2].json();
  assert!(
    summary["system"][0]["text"]
      .as_str()
      .unwrap()
      .starts_with(summary_system)
  );
  assert!(summary.get("tools").is_none());
  let again = reqs[n - 1].json();
  let messages = again["messages"].as_array().unwrap();
  assert_eq!(messages[0]["role"], "user");
  let first = messages[0]["content"][0]["text"].as_str().unwrap();
  assert!(first.contains("CLAUDE-SUMMARY"), "{first}");
  assert!(again["messages"].to_string().contains("TOO-LONG third"));
  // No thinking block from before the compaction goes back.
  let stale = messages
    .iter()
    .flat_map(|m| m["content"].as_array().cloned().unwrap_or_default())
    .filter(|b| b["type"] == "thinking")
    .count();
  assert_eq!(stale, 0, "{again}");
}

// --- The provider's own web search ---------------------------------------

/// A `server_tool_use` block of the web search and its results.
fn server_search(index: usize, id: &str, query: &str) -> Vec<Value> {
  let input = json!({"query": query}).to_string();
  let (a, b) = input.split_at(input.len() / 2);
  vec![
    json!({"type": "content_block_start", "index": index,
      "content_block": {"type": "server_tool_use", "id": id,
        "name": "web_search", "input": {}}}),
    json!({"type": "content_block_delta", "index": index,
      "delta": {"type": "input_json_delta", "partial_json": a}}),
    json!({"type": "content_block_delta", "index": index,
      "delta": {"type": "input_json_delta", "partial_json": b}}),
    json!({"type": "content_block_stop", "index": index}),
    json!({"type": "content_block_start", "index": index + 1,
      "content_block": {"type": "web_search_tool_result", "tool_use_id": id,
        "content": [{"type": "web_search_result", "title": "Incubation",
          "url": "https://poultry.example.org/incubation",
          "encrypted_content": "EqgfCioIARgB-secret",
          "page_age": "May 2026"}]}}),
    json!({"type": "content_block_stop", "index": index + 1}),
  ]
}

#[test]
fn the_providers_search_runs_in_the_answer_and_a_pause_goes_on() {
  let mut first = vec![message_start(300, 0, 0)];
  first.extend(text(0, "Searching."));
  first.extend(server_search(1, "srvtoolu_1", "egg incubation days"));
  first.push(json!({"type": "message_delta",
    "delta": {"stop_reason": "pause_turn", "stop_sequence": null},
    "usage": {"output_tokens": 30,
              "server_tool_use": {"web_search_requests": 1}}}));
  first.push(json!({"type": "message_stop"}));
  let mock = MockServer::scripted(vec![
    Reply::Events(first),
    text_reply(" Eggs hatch in 21 days."),
  ]);
  let sb = Sandbox::new("websearch");
  sb.write_config(&preset_config(&mock));
  let project = sb.project(&[("notes.txt", "x\n")]);
  let out = sb.run_detached(
    &project,
    &["-p", "anthropic", "-q", "--agent", "how long do eggs take?"],
    &[KEY_ENV],
  );
  assert_ok(&out);
  assert_eq!(stdout(&out), "Searching.\n Eggs hatch in 21 days.\n");
  let reqs = mock.messages_requests();
  assert_eq!(reqs.len(), 2, "{reqs:#?}");
  let (a, b) = (reqs[0].json(), reqs[1].json());
  // The server tool goes as it is, instead of chook's own web_search.
  let tools = a["tools"].as_array().unwrap();
  assert!(
    tools.contains(&json!({"type": "web_search_20250305",
                           "name": "web_search", "max_uses": 5})),
    "{tools:#?}"
  );
  assert_eq!(
    tools.iter().filter(|t| t["name"] == "web_search").count(),
    1,
    "{tools:#?}"
  );
  assert!(tools.iter().any(|t| t["name"] == "web_fetch"));
  // The paused answer goes back unchanged, last, to let it go on.
  let messages = b["messages"].as_array().unwrap();
  let last = messages.last().unwrap();
  assert_eq!(last["role"], "assistant");
  assert_eq!(last["content"][1]["type"], "server_tool_use");
  assert_eq!(last["content"][1]["input"]["query"], "egg incubation days");
  assert_eq!(
    last["content"][2]["content"][0]["encrypted_content"],
    "EqgfCioIARgB-secret"
  );
  // The search is in the audit log, as the provider's.
  let audit = std::fs::read_to_string(
    sb.dir.join("xdg-data").join("chook").join("audit.log"),
  )
  .unwrap();
  let line = audit
    .lines()
    .find(|l| l.contains("\"tool\":\"web_search\""))
    .unwrap_or_else(|| panic!("{audit}"));
  let v: Value = serde_json::from_str(line).unwrap();
  assert_eq!(v["query"], "egg incubation days");
  assert_eq!(v["via"], "provider");
  assert_eq!(v["results"], 1);
  assert_eq!(v["outcome"], "approved");
}

#[test]
fn no_provider_search_when_switched_off_or_asked_about() {
  for extra in [
    "[web]\nsearch = \"off\"\n",
    "[permissions]\nask = [\"web:search\"]\n",
    "[web]\nenabled = false\n",
  ] {
    let mock = MockServer::scripted(vec![text_reply("ok")]);
    let sb = Sandbox::new("nosearch");
    sb.write_config(&format!("{}{extra}", preset_config(&mock)));
    let project = sb.project(&[("notes.txt", "x\n")]);
    let out = sb.run_detached(
      &project,
      &["-p", "anthropic", "-q", "--agent", "hi"],
      &[KEY_ENV],
    );
    assert_ok(&out);
    let a = mock.messages_requests()[0].json();
    let tools = a["tools"].as_array().unwrap();
    assert!(
      !tools.iter().any(|t| t["name"] == "web_search"),
      "{extra}: {tools:#?}"
    );
    assert_eq!(
      tools.iter().any(|t| t["name"] == "web_fetch"),
      !extra.contains("enabled = false"),
      "{extra}"
    );
  }
}

/// A conversation started with a model whose server makes ids the Claude
/// API refuses (`functions.read_file:0`) and continued with Claude: the
/// ids are made to fit, the same in the call and in its result.
#[test]
fn foreign_tool_call_ids_are_made_to_fit_when_claude_continues() {
  let (openai, _seen) = common::provider(|req| {
    if common::answered(req) {
      return common::text("It says hello.");
    }
    common::tool_call(
      "functions.read_file:0",
      "read_file",
      json!({"path": "notes.txt"}),
    )
  });
  let mock = MockServer::scripted(vec![text_reply("Still hello.")]);
  let sb = Sandbox::new("foreign-ids");
  sb.write_config(&format!(
    "{}\n[providers.gw]\nurl = \"{openai}\"\nkey = \"sk-test\"\n",
    preset_config(&mock)
  ));
  let project = sb.project(&[("notes.txt", "hello\n")]);
  assert_ok(&sb.run_detached(
    &project,
    &[
      "-p",
      "gw",
      "-m",
      "kimi",
      "-q",
      "--agent",
      "what is in notes.txt?",
    ],
    &[KEY_ENV],
  ));
  let out = sb.run_detached(
    &project,
    &["-p", "anthropic", "-q", "--agent", "-c", "and now?"],
    &[KEY_ENV],
  );
  assert_ok(&out);
  assert_eq!(stdout(&out), "Still hello.\n");
  let reqs = mock.messages_requests();
  assert_eq!(reqs.len(), 1, "{reqs:#?}");
  let body = reqs[0].json();
  let blocks: Vec<Value> = body["messages"]
    .as_array()
    .unwrap()
    .iter()
    .flat_map(|m| m["content"].as_array().cloned().unwrap_or_default())
    .collect();
  let call = blocks
    .iter()
    .find(|b| b["type"] == "tool_use")
    .unwrap_or_else(|| panic!("no tool_use in {body:#}"));
  let result = blocks
    .iter()
    .find(|b| b["type"] == "tool_result")
    .unwrap_or_else(|| panic!("no tool_result in {body:#}"));
  assert_eq!(call["id"], "functions_read_file_0");
  assert_eq!(result["tool_use_id"], call["id"]);
}
