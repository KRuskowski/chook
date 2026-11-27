//! End-to-end tests against a mock OpenAI-compatible server on a free local
//! port: the chook binary runs with a throw-away config and environment,
//! and the server records every request so the tests can check exactly how
//! the key was sent. No network access is needed.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

/// A request as the mock server saw it.
#[derive(Debug, Clone)]
struct Request {
  method: String,
  /// Path and query, e.g. `/v1/models?key=abc`.
  target: String,
  /// Header names in lower case.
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
}

/// Key that makes the mock answer 401, like a real provider would.
const REJECTED_KEY: &str = "sk-rejected";

struct MockServer {
  url: String,
  requests: Arc<Mutex<Vec<Request>>>,
}

impl MockServer {
  fn start() -> MockServer {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let requests = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&requests);
    thread::spawn(move || {
      for stream in listener.incoming().flatten() {
        let log = Arc::clone(&log);
        thread::spawn(move || serve(stream, &log));
      }
    });
    MockServer { url, requests }
  }

  fn requests(&self) -> Vec<Request> {
    self.requests.lock().unwrap().clone()
  }

  /// The single request the test expects.
  fn only_request(&self) -> Request {
    let reqs = self.requests();
    assert_eq!(reqs.len(), 1, "expected one request, got {reqs:#?}");
    reqs.into_iter().next().unwrap()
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

fn serve(mut stream: TcpStream, log: &Mutex<Vec<Request>>) {
  let Some(req) = read_request(&stream) else {
    return;
  };
  log.lock().unwrap().push(req.clone());
  let rejected = req.headers.iter().any(|(_, v)| v.contains(REJECTED_KEY))
    || req.target.contains(REJECTED_KEY);
  let path = req.target.split('?').next().unwrap_or("");
  let send = |stream: &mut TcpStream, status: &str, ctype: &str, body: &str| {
    let _ = write!(
      stream,
      "HTTP/1.1 {status}\r\nContent-Type: {ctype}\r\n\
       Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
      body.len()
    );
  };
  if rejected {
    let body = r#"{"error":{"message":"Incorrect API key provided",
      "type":"invalid_request_error","code":"invalid_api_key"}}"#;
    send(&mut stream, "401 Unauthorized", "application/json", body);
    return;
  }
  match (req.method.as_str(), path) {
    ("GET", "/v1/models") => {
      let body =
        r#"{"object":"list","data":[{"id":"mock-b"},{"id":"mock-a"}]}"#;
      send(&mut stream, "200 OK", "application/json", body);
    }
    ("POST", "/v1/chat/completions") => {
      // Streamed like the real thing: server-sent events, written in
      // pieces, ended by [DONE] and the connection closing.
      let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
         Cache-Control: no-cache\r\nConnection: close\r\n\r\n"
      );
      for piece in ["Hello", " from", " the mock"] {
        let chunk = serde_json::json!({
          "object": "chat.completion.chunk",
          "choices": [{"index": 0, "delta": {"content": piece}}],
        });
        let _ = write!(stream, "data: {chunk}\n\n");
        let _ = stream.flush();
        thread::sleep(Duration::from_millis(5));
      }
      let _ = write!(
        stream,
        "data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":3,\
         \"completion_tokens\":4}}}}\n\ndata: [DONE]\n\n"
      );
    }
    _ => send(&mut stream, "404 Not Found", "text/plain", "not found"),
  }
}

/// A scratch directory standing in for HOME, with the config file in it.
struct Sandbox {
  dir: PathBuf,
}

impl Sandbox {
  fn new(name: &str) -> Sandbox {
    let dir = std::env::temp_dir()
      .join(format!("chook-it-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    Sandbox { dir }
  }

  fn config(&self) -> PathBuf {
    self.dir.join("config.toml")
  }

  fn write_config(&self, text: &str) {
    std::fs::write(self.config(), text).unwrap();
  }

  fn write(&self, name: &str, text: &str) -> PathBuf {
    let path = self.dir.join(name);
    std::fs::write(&path, text).unwrap();
    path
  }

  /// Runs chook with only the environment given here: no API keys from
  /// the developer's shell leak in.
  fn run(&self, args: &[&str], env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chook"));
    cmd.args(args).env_clear().stdin(Stdio::null());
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
      .env("CHOOK_CONFIG", self.config())
      .env("NO_COLOR", "1");
    for (k, v) in env {
      cmd.env(k, v);
    }
    cmd.output().expect("run chook")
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

/// TOML string literal for a path (backslashes on Windows).
fn toml_path(p: &Path) -> String {
  format!("'{}'", p.display())
}

/// Asserts that `req` carries no key in any of the supported places.
fn assert_no_auth(req: &Request) {
  assert_eq!(req.header("authorization"), None, "{req:#?}");
  assert_eq!(req.header("x-goog-api-key"), None, "{req:#?}");
  assert!(!req.target.contains('?'), "query in {}", req.target);
}

#[test]
fn bearer_key_from_config_streams_the_answer() {
  let mock = MockServer::start();
  let sb = Sandbox::new("bearer");
  sb.write_config(&format!(
    "[providers.mock]\nurl = \"{}\"\nkey = \"sk-bearer\"\n\
     model = \"mock-model\"\n",
    mock.url
  ));
  let out = sb.run(&["-p", "mock", "-q", "say", "hi"], &[]);
  assert_ok(&out);
  assert_eq!(stdout(&out), "Hello from the mock\n");

  let req = mock.only_request();
  assert_eq!(req.method, "POST");
  assert_eq!(req.target, "/v1/chat/completions");
  assert_eq!(req.header("authorization"), Some("Bearer sk-bearer"));
  assert_eq!(req.header("x-goog-api-key"), None);
  let body: serde_json::Value = serde_json::from_str(&req.body).unwrap();
  assert_eq!(body["model"], "mock-model");
  assert_eq!(body["stream"], true);
  let last = body["messages"].as_array().unwrap().last().unwrap().clone();
  assert_eq!(last["role"], "user");
  assert_eq!(last["content"], "say hi");
}

#[test]
fn header_auth_with_key_file() {
  let mock = MockServer::start();
  let sb = Sandbox::new("header");
  let key = sb.write("vertex-key", "sk-header\n");
  sb.write_config(&format!(
    "default = \"vertexish\"\n\n[providers.vertexish]\nurl = \"{}\"\n\
     auth = {{ header = \"x-goog-api-key\" }}\nkey_file = {}\n\
     model = \"google/some-model\"\n",
    mock.url,
    toml_path(&key)
  ));
  let out = sb.run(&["-q", "hi"], &[]);
  assert_ok(&out);
  let req = mock.only_request();
  assert_eq!(req.header("x-goog-api-key"), Some("sk-header"));
  assert_eq!(req.header("authorization"), None);
  assert_eq!(req.target, "/v1/chat/completions");
}

#[test]
fn query_auth_with_key_cmd() {
  let mock = MockServer::start();
  let sb = Sandbox::new("query");
  sb.write_config(&format!(
    "[providers.q]\nurl = \"{}\"\nauth = {{ query = \"key\" }}\n\
     key_cmd = \"echo sk-query\"\nmodel = \"m\"\n",
    mock.url
  ));
  let out = sb.run(&["-q", "hi"], &[("CHOOK_PROVIDER", "q")]);
  assert_ok(&out);
  let req = mock.only_request();
  assert_eq!(req.target, "/v1/chat/completions?key=sk-query");
  assert_eq!(req.header("authorization"), None);
  assert_eq!(req.header("x-goog-api-key"), None);
}

#[test]
fn none_auth_sends_no_key_even_when_one_is_configured() {
  let mock = MockServer::start();
  let sb = Sandbox::new("none");
  sb.write_config(&format!(
    "[providers.local]\nurl = \"{}\"\nauth = \"none\"\nkey = \"sk-unused\"\n\
     model = \"m\"\n",
    mock.url
  ));
  let out = sb.run(&["-p", "local", "-q", "hi"], &[]);
  assert_ok(&out);
  let req = mock.only_request();
  assert_no_auth(&req);
  assert!(
    req.headers.iter().all(|(_, v)| !v.contains("sk-unused")),
    "{req:#?}"
  );
}

#[test]
fn none_auth_without_any_key() {
  let mock = MockServer::start();
  let sb = Sandbox::new("nokey");
  sb.write_config(&format!(
    "[providers.local]\nurl = \"{}\"\nauth = \"none\"\n",
    mock.url
  ));
  let out = sb.run(&["-p", "local", "-m", "m", "-q", "hi"], &[]);
  assert_ok(&out);
  assert_eq!(stdout(&out), "Hello from the mock\n");
  assert_no_auth(&mock.only_request());
}

#[test]
fn list_models_uses_the_same_auth() {
  let mock = MockServer::start();
  let sb = Sandbox::new("models");
  sb.write_config(&format!(
    "[providers.mock]\nurl = \"{}/\"\nauth = {{ header = \"x-api-key\" }}\n\
     key_env = \"MOCK_KEY\"\n",
    mock.url
  ));
  let out = sb.run(&["-p", "mock", "-l"], &[("MOCK_KEY", "sk-env")]);
  assert_ok(&out);
  assert_eq!(stdout(&out), "mock-a\nmock-b\n");
  let req = mock.only_request();
  assert_eq!(req.method, "GET");
  assert_eq!(req.target, "/v1/models", "trailing slash in url is dropped");
  assert_eq!(req.header("x-api-key"), Some("sk-env"));
  assert_eq!(req.header("authorization"), None);
}

#[test]
fn url_flag_with_chook_api_key() {
  let mock = MockServer::start();
  let sb = Sandbox::new("urlflag");
  let out = sb.run(
    &["--url", &mock.url, "-m", "m", "-q", "hi"],
    &[("CHOOK_API_KEY", "sk-adhoc")],
  );
  assert_ok(&out);
  let req = mock.only_request();
  assert_eq!(req.header("authorization"), Some("Bearer sk-adhoc"));
}

#[test]
fn rejected_key_is_explained() {
  let mock = MockServer::start();
  let sb = Sandbox::new("rejected");
  sb.write_config(&format!(
    "[providers.mock]\nurl = \"{}\"\nkey = \"{REJECTED_KEY}\"\nmodel = \"m\"\n",
    mock.url
  ));
  let out = sb.run(&["-p", "mock", "-q", "hi"], &[]);
  assert!(!out.status.success());
  assert!(
    stderr(&out).contains("rejected the key"),
    "{}",
    stderr(&out)
  );
}

#[test]
fn missing_key_file_is_reported_before_any_request() {
  let mock = MockServer::start();
  let sb = Sandbox::new("nofile");
  sb.write_config(&format!(
    "[providers.mock]\nurl = \"{}\"\nkey_file = \"~/missing-key\"\n\
     model = \"m\"\n",
    mock.url
  ));
  let out = sb.run(&["-p", "mock", "-q", "hi"], &[]);
  assert!(!out.status.success());
  assert!(
    stderr(&out).contains("cannot read key file"),
    "{}",
    stderr(&out)
  );
  assert!(mock.requests().is_empty());
}

#[test]
fn providers_marks_the_choice_and_why() {
  let mock = MockServer::start();
  let sb = Sandbox::new("providers");
  sb.write_config(&format!(
    "default = \"work\"\n\n[providers.work]\nurl = \"{}\"\n\
     key_cmd = \"exit 1\"\nmodel = \"work-model\"\n",
    mock.url
  ));
  let out = sb.run(&["--providers"], &[]);
  assert_ok(&out);
  let text = stdout(&out);
  assert!(!text.contains('\x1b'), "plain when piped: {text:?}");
  let work = text.lines().find(|l| l.contains("work-model")).unwrap();
  assert!(work.starts_with("* work"), "{text}");
  assert!(
    work.contains("`exit 1` (not run)"),
    "key_cmd not run: {text}"
  );
  assert!(text.contains("* work is used (default in the config file)"));
  assert!(text.contains(&mock.url));
  assert!(text.contains(&sb.config().display().to_string()));
  for line in text.lines() {
    assert!(line.chars().count() <= 80, "too wide: {line:?}");
  }
  assert!(mock.requests().is_empty(), "--providers sends nothing");

  let out = sb.run(&["--providers"], &[("CHOOK_PROVIDER", "ollama")]);
  assert!(stdout(&out).contains("* ollama is used ($CHOOK_PROVIDER)"));
  let out = sb.run(&["--providers", "-p", "mistral"], &[]);
  assert!(stdout(&out).contains("* mistral is used (-p/--provider)"));
}

#[test]
fn providers_auto_detects_a_preset_key() {
  let sb = Sandbox::new("auto");
  let out = sb.run(&["--providers"], &[("GROQ_API_KEY", "gsk-x")]);
  assert_ok(&out);
  let text = stdout(&out);
  assert!(text.contains("* groq"), "{text}");
  assert!(text.contains("auto-detected"), "{text}");
  assert!(text.contains("✓ $GROQ_API_KEY"), "{text}");
  assert!(text.contains("✗ $OPENAI_API_KEY (not set)"), "{text}");
  assert!(text.contains("not created yet;"), "no config file: {text}");
}

#[test]
fn providers_without_any_key_explains_what_to_do() {
  let sb = Sandbox::new("empty");
  let out = sb.run(&["--providers"], &[]);
  assert_ok(&out);
  let text = stdout(&out);
  assert!(!text.contains("* "), "nothing selected: {text}");
  assert!(text.contains("No provider is ready yet"), "{text}");
  assert!(text.contains("chook --init-config"), "{text}");

  let out = sb.run(&["hi"], &[]);
  assert!(!out.status.success());
  assert!(stderr(&out).contains("OPENAI_API_KEY"), "{}", stderr(&out));
}

#[test]
fn config_errors_point_at_file_line_and_section() {
  let sb = Sandbox::new("badcfg");
  sb.write_config(
    "[providers.work]\nurl = \"http://localhost:1/v1\"\nmodle = \"m\"\n",
  );
  let out = sb.run(&["--providers"], &[]);
  assert!(!out.status.success());
  let err = stderr(&out);
  assert!(err.contains(&sb.config().display().to_string()), "{err}");
  assert!(
    err.contains("line 3, in [providers.work]: unknown field `modle`"),
    "{err}"
  );
  assert!(err.contains("did you mean `model`?"), "{err}");

  sb.write_config("[providers.opeani]\nkey_env = \"MY_KEY\"\n");
  let err = stderr(&sb.run(&["hi"], &[]));
  assert!(err.contains("did you mean [providers.openai]?"), "{err}");
}

#[test]
fn init_config_writes_a_parsable_template() {
  let sb = Sandbox::new("init");
  let out = sb.run(&["--init-config"], &[]);
  assert_ok(&out);
  assert!(sb.config().is_file());
  let out = sb.run(&["--init-config"], &[]);
  assert!(!out.status.success(), "refuses to overwrite");
  assert_ok(&sb.run(&["--providers"], &[]));
}
