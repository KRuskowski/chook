//! End-to-end tests against a mock OpenAI-compatible server on a free local
//! port: the chook binary runs with a throw-away config and environment,
//! and the server records every request so the tests can check exactly how
//! the key was sent. No network access is needed.

use std::collections::VecDeque;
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

/// A scripted answer: the `delta` objects of the streamed chunks.
type Reply = Vec<serde_json::Value>;

/// Picks the answer to a chat request; `None` falls back to the greeting.
type Router = Arc<dyn Fn(&Request) -> Option<Reply> + Send + Sync>;

struct MockServer {
  url: String,
  requests: Arc<Mutex<Vec<Request>>>,
}

impl MockServer {
  fn start() -> MockServer {
    MockServer::scripted(Vec::new())
  }

  /// Answers chat requests with `replies`, one per request, in order; after
  /// that with the usual greeting.
  fn scripted(replies: Vec<Reply>) -> MockServer {
    let replies = Mutex::new(VecDeque::from(replies));
    MockServer::routed(move |_| replies.lock().unwrap().pop_front())
  }

  /// Answers each chat request with what `router` picks for it, so that
  /// several chook processes can share one server.
  fn routed(
    router: impl Fn(&Request) -> Option<Reply> + Send + Sync + 'static,
  ) -> MockServer {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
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

fn serve(mut stream: TcpStream, log: &Mutex<Vec<Request>>, router: &Router) {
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
    ("POST", "/v1/chat/completions")
      if req.body.contains("\"stream\":false") =>
    {
      // A whole answer: the scripted reply's first entry is the message.
      let message = router(&req)
        .and_then(|r| r.into_iter().next())
        .unwrap_or_else(|| serde_json::json!({"content": "Hello"}));
      let body = serde_json::json!({
        "choices": [{"index": 0, "message": message}],
        "usage": {"prompt_tokens": 3, "completion_tokens": 4},
      });
      send(&mut stream, "200 OK", "application/json", &body.to_string());
    }
    ("POST", "/v1/chat/completions") => {
      let reply = router(&req).unwrap_or_else(|| {
        ["Hello", " from", " the mock"]
          .map(|piece| serde_json::json!({"content": piece}))
          .to_vec()
      });
      // A scripted refusal: `{"__status": "400 Bad Request", "__body":
      // {...}}`.
      if let Some(status) = reply.first().and_then(|d| d["__status"].as_str()) {
        let body = reply[0]["__body"].to_string();
        send(&mut stream, status, "application/json", &body);
        return;
      }
      // Streamed like the real thing: server-sent events, written in
      // pieces, ended by [DONE] and the connection closing.
      let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
         Cache-Control: no-cache\r\nConnection: close\r\n\r\n"
      );
      for delta in reply {
        let chunk = serde_json::json!({
          "object": "chat.completion.chunk",
          "choices": [{"index": 0, "delta": delta}],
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

  /// The config file as chook names it: on Windows with abbreviated
  /// parts spelled out (`TEMP` may be `C:\Users\RUNNER~1\...`).
  fn shown_config(&self) -> String {
    chook_core::paths::long(&self.config())
      .display()
      .to_string()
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
    self.command(args, env).output().expect("run chook")
  }

  /// Like `run`, in `dir` and without a controlling terminal (a new
  /// session on Unix, no console on Windows), so chook cannot ask for
  /// approval even when the tests run in a terminal.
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

  fn command(&self, args: &[&str], env: &[(&str, &str)]) -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chook"));
    // The scratch folder is the folder the file tools work in, unless a
    // test says otherwise.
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
      .env("CHOOK_CONFIG", self.config())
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

  /// A project folder for agent mode with one file in it.
  fn project(&self, file: &str, text: &str) -> PathBuf {
    let dir = self.dir.join("project");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(file), text).unwrap();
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

/// A chook started with piped output, read as it comes (so a full pipe
/// never stalls it), that a test can wait on for a condition.
#[cfg(unix)]
struct Running {
  child: std::process::Child,
  out: thread::JoinHandle<Vec<u8>>,
  err: thread::JoinHandle<Vec<u8>>,
}

#[cfg(unix)]
impl Running {
  fn spawn(mut cmd: Command) -> Running {
    let mut child = cmd.spawn().expect("run chook");
    let read = |mut pipe: Box<dyn Read + Send>| {
      thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = pipe.read_to_end(&mut buf);
        buf
      })
    };
    let out = read(Box::new(child.stdout.take().expect("piped stdout")));
    let err = read(Box::new(child.stderr.take().expect("piped stderr")));
    Running { child, out, err }
  }

  fn id(&self) -> i32 {
    self.child.id() as i32
  }

  /// Waits until `ready` holds: an error when chook ended first or
  /// `limit` passed.
  fn wait_for(
    &mut self,
    ready: impl Fn() -> bool,
    limit: Duration,
  ) -> Result<(), String> {
    let deadline = std::time::Instant::now() + limit;
    loop {
      if ready() {
        return Ok(());
      }
      if let Some(status) = self.child.try_wait().unwrap() {
        return Err(format!("chook ended: {status}"));
      }
      if std::time::Instant::now() >= deadline {
        return Err(format!("not within {} s", limit.as_secs()));
      }
      thread::sleep(Duration::from_millis(50));
    }
  }

  /// Whether chook ends within `limit`.
  fn ends_within(&mut self, limit: Duration) -> bool {
    let deadline = std::time::Instant::now() + limit;
    while self.child.try_wait().unwrap().is_none() {
      if std::time::Instant::now() >= deadline {
        return false;
      }
      thread::sleep(Duration::from_millis(50));
    }
    true
  }

  /// Kills chook if it still runs, and gives its output.
  fn stop(mut self) -> Output {
    if self.child.try_wait().unwrap().is_none() {
      self.child.kill().ok();
    }
    let status = self.child.wait().unwrap();
    Output {
      status,
      stdout: self.out.join().unwrap(),
      stderr: self.err.join().unwrap(),
    }
  }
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

/// A server without a key, the only thing in the config file, without
/// `default`: it is what the user set up, so a plain `chook` uses it
/// (it once said "no provider is set up").
#[test]
fn a_keyless_server_in_the_config_file_is_used_without_default() {
  let mock = MockServer::start();
  let sb = Sandbox::new("keyless-auto");
  sb.write_config(&format!(
    "[providers.local]\nurl = \"{}\"\nauth = \"none\"\nmodel = \"m\"\n",
    mock.url
  ));
  let out = sb.run(&["-q", "hi"], &[]);
  assert_ok(&out);
  assert_eq!(stdout(&out), "Hello from the mock\n");
  assert_no_auth(&mock.only_request());
  let out = sb.run(&["--providers"], &[]);
  assert!(
    stdout(&out).contains(
      "* local is used (auto-detected: first provider in the config file \
       that needs no key)"
    ),
    "{}",
    stdout(&out)
  );
}

/// The only provider of the config file, without `default` and without
/// a key chook can find: chook takes it and says what its key lacks,
/// not "no provider is set up".
#[test]
fn the_only_provider_in_the_config_file_says_what_its_key_lacks() {
  let mock = MockServer::start();
  let sb = Sandbox::new("only-provider");
  sb.write_config(&format!(
    "key_store = \"file\"\n\n[providers.work]\nurl = \"{}\"\n\
     model = \"m\"\n",
    mock.url
  ));
  let out = sb.run(&["-q", "hi"], &[]);
  assert!(!out.status.success());
  let err = stderr(&out);
  assert!(!err.contains("no provider is set up"), "{err}");
  assert!(
    err.contains("provider `work` needs a key: run `chook --login work`"),
    "{err}"
  );
  let out = sb.run(&["--providers"], &[]);
  assert!(
    stdout(&out).contains("* work is used (the only provider in the config"),
    "{}",
    stdout(&out)
  );
  // A key file that is not there: named.
  sb.write_config(&format!(
    "key_store = \"file\"\n\n[providers.work]\nurl = \"{}\"\n\
     model = \"m\"\nkey_file = \"~/missing-key\"\n",
    mock.url
  ));
  let err = stderr(&sb.run(&["-q", "hi"], &[]));
  assert!(err.contains("no key for provider `work`"), "{err}");
  assert!(err.contains("cannot read key file"), "{err}");
  assert!(mock.requests().is_empty());
}

/// When no provider can be chosen, the error says which config file was
/// read, why each of its providers cannot be used and what to run;
/// `--providers` says the same. No key in it.
#[test]
fn no_provider_names_the_config_file_and_what_each_provider_lacks() {
  let mock = MockServer::start();
  let sb = Sandbox::new("none-usable");
  sb.write_config(&format!(
    "key_store = \"file\"\n\n[providers.home]\nurl = \"{u}\"\n\
     key_file = \"~/missing-key\"\n\n[providers.work]\nurl = \"{u}\"\n\
     key_env = \"WORK_KEY\"\n",
    u = mock.url
  ));
  let out = sb.run(&["-q", "hi"], &[]);
  assert!(!out.status.success());
  let err = stderr(&out);
  let sep = std::path::MAIN_SEPARATOR;
  assert!(
    err.contains(&format!(
      "no provider is set up. The config file ~{sep}config.toml has \
       providers, but none can be used here:"
    )),
    "{err}"
  );
  assert!(
    err.contains(&format!("\n  home: key_file ~{sep}missing-key not found")),
    "{err}"
  );
  assert!(
    err.contains("\n  work: $WORK_KEY is not set and no key is stored"),
    "{err}"
  );
  assert!(
    err.contains(
      "Run `chook --login home` to store its key, or choose one with \
       `chook config set default home`"
    ),
    "{err}"
  );
  let out = sb.run(&["--providers"], &[]);
  let text = stdout(&out);
  assert!(text.contains("No provider can be used yet"), "{text}");
  assert!(
    text.contains(&format!("  home: key_file ~{sep}missing-key not found")),
    "{text}"
  );
  assert!(
    text.contains("`chook --login home` to store its key"),
    "{text}"
  );
  assert!(mock.requests().is_empty());

  // Without a config file: said so, with its place.
  let empty = Sandbox::new("none-at-all");
  let err = stderr(&empty.run(&["-q", "hi"], &[]));
  assert!(
    err.contains(&format!(
      "no provider is set up (there is no config file at ~{sep}config.toml)"
    )),
    "{err}"
  );
  assert!(err.contains("chook --login"), "{err}");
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
  assert!(text.contains(&sb.shown_config()), "{text}");
  // The width chook chose, not that of the test's temporary folder: a
  // path is printed whole, however long it is.
  let sandbox = chook_core::paths::long(&sb.dir).display().to_string();
  for line in text.lines() {
    let line = line.replace(&sandbox, "/tmp/sb");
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
  assert!(err.contains(&sb.shown_config()), "{err}");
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

// Agent mode.

/// The deltas of an answer that calls one tool, streamed in pieces the
/// way OpenAI does: id and name first, then the arguments in two parts.
fn tool_call_reply(id: &str, name: &str, args: serde_json::Value) -> Reply {
  let args = args.to_string();
  let (a, b) = args.split_at(args.len() / 2);
  vec![
    serde_json::json!({"role": "assistant", "content": null, "tool_calls": [{
      "index": 0, "id": id, "type": "function",
      "function": {"name": name, "arguments": ""}}]}),
    serde_json::json!({"tool_calls": [{"index": 0,
      "function": {"arguments": a}}]}),
    serde_json::json!({"tool_calls": [{"index": 0,
      "function": {"arguments": b}}]}),
  ]
}

fn text_reply(text: &str) -> Reply {
  vec![serde_json::json!({"content": text})]
}

fn body(req: &Request) -> serde_json::Value {
  serde_json::from_str(&req.body).unwrap()
}

fn tool_names(req: &Request) -> Vec<String> {
  body(req)["tools"]
    .as_array()
    .map(|tools| {
      tools
        .iter()
        .map(|t| t["function"]["name"].as_str().unwrap().to_string())
        .collect()
    })
    .unwrap_or_default()
}

/// The `role: "tool"` message answering `id` in a request.
fn tool_result(req: &Request, id: &str) -> String {
  let body = body(req);
  let msg = body["messages"]
    .as_array()
    .unwrap()
    .iter()
    .find(|m| m["role"] == "tool" && m["tool_call_id"] == id)
    .unwrap_or_else(|| panic!("no tool result for {id}: {body:#}"))
    .clone();
  msg["content"].as_str().unwrap().to_string()
}

fn agent_args<'a>(url: &'a str, extra: &[&'a str]) -> Vec<&'a str> {
  let mut args = vec!["--url", url, "-m", "m", "-q"];
  args.extend_from_slice(extra);
  args
}

#[test]
fn agent_reads_a_file_and_sends_the_result_back() {
  let mock = MockServer::scripted(vec![
    tool_call_reply(
      "call_r1",
      "read_file",
      serde_json::json!({
        "path": "notes.txt"
      }),
    ),
    text_reply("The notes say hello."),
  ]);
  let sb = Sandbox::new("agent-read");
  let project = sb.project("notes.txt", "hello from the notes\n");
  let out = sb.run_detached(
    &project,
    &agent_args(&mock.url, &["--agent", "what is in notes.txt?"]),
    &[("CHOOK_API_KEY", "sk-x")],
  );
  assert_ok(&out);
  assert_eq!(stdout(&out), "The notes say hello.\n");
  // -q: no agent-mode line for a one-shot question.
  assert!(!stderr(&out).contains("agent mode"), "{}", stderr(&out));
  assert!(
    stderr(&out).contains("✓ read notes.txt"),
    "{}",
    stderr(&out)
  );

  let reqs = mock.requests();
  assert_eq!(reqs.len(), 2, "{reqs:#?}");
  let names = tool_names(&reqs[0]);
  for name in [
    "list_files",
    "read_file",
    "search",
    "write_file",
    "edit_file",
  ] {
    assert!(names.contains(&name.to_string()), "{names:?}");
  }
  let first = body(&reqs[0]);
  assert_eq!(first["messages"][0]["role"], "system");
  assert!(
    first["messages"][0]["content"]
      .as_str()
      .unwrap()
      .contains("relative to that folder"),
    "{first:#}"
  );

  // The second request carries the call and its result.
  let second = body(&reqs[1]);
  let messages = second["messages"].as_array().unwrap();
  let call = messages
    .iter()
    .find(|m| m["role"] == "assistant")
    .expect("assistant message with the call");
  assert_eq!(call["content"], serde_json::Value::Null);
  assert_eq!(call["tool_calls"][0]["id"], "call_r1");
  assert_eq!(call["tool_calls"][0]["function"]["name"], "read_file");
  assert_eq!(
    call["tool_calls"][0]["function"]["arguments"],
    r#"{"path":"notes.txt"}"#
  );
  assert!(
    tool_result(&reqs[1], "call_r1").contains("hello from the notes"),
    "{second:#}"
  );
  assert_eq!(tool_names(&reqs[1]), names);
}

#[test]
fn agent_refuses_paths_outside_the_folder() {
  let mock = MockServer::scripted(vec![
    vec![serde_json::json!({"tool_calls": [
      {"index": 0, "id": "c_abs", "function": {"name": "read_file",
        "arguments": "{\"path\":\"/etc/passwd\"}"}},
      {"index": 1, "id": "c_up", "function": {"name": "read_file",
        "arguments": "{\"path\":\"../config.toml\"}"}}
    ]})],
    text_reply("I cannot read those."),
  ]);
  let sb = Sandbox::new("agent-outside");
  sb.write_config("# secret config outside the project\n");
  let project = sb.project("a.txt", "a\n");
  let out = sb.run_detached(
    &project,
    &agent_args(
      &mock.url,
      &["--agent", "read /etc/passwd and ../config.toml"],
    ),
    &[("CHOOK_API_KEY", "sk-x")],
  );
  assert_ok(&out);
  let reqs = mock.requests();
  assert_eq!(reqs.len(), 2, "{reqs:#?}");
  for id in ["c_abs", "c_up"] {
    let result = tool_result(&reqs[1], id);
    assert!(result.contains("outside"), "{id}: {result}");
    assert!(!result.contains("root:"), "{id}: {result}");
    assert!(!result.contains("secret config"), "{id}: {result}");
  }
  assert!(
    stderr(&out).contains("✗ read /etc/passwd"),
    "{}",
    stderr(&out)
  );
}

#[test]
fn commands_run_as_the_rules_say_and_are_audited() {
  let mock = MockServer::scripted(vec![
    vec![serde_json::json!({"tool_calls": [
      {"index": 0, "id": "c_ok", "function": {"name": "run_command",
        "arguments": "{\"command\":\"echo hello-from-a-command\"}"}},
      {"index": 1, "id": "c_deny", "function": {"name": "run_command",
        "arguments": "{\"command\":\"git push origin main\"}"}},
      {"index": 2, "id": "c_ask", "function": {"name": "run_command",
        "arguments": "{\"command\":\"ls -la\"}"}}
    ]})],
    text_reply("Done."),
  ]);
  let sb = Sandbox::new("agent-commands");
  let project = sb.project("a.txt", "a\n");
  let out = sb.run_detached(
    &project,
    &agent_args(
      &mock.url,
      &[
        "--allow",
        "run:echo*",
        "--deny",
        "run:git push*",
        "run things",
      ],
    ),
    &[("CHOOK_API_KEY", "sk-x")],
  );
  assert_ok(&out);
  let reqs = mock.requests();
  assert_eq!(reqs.len(), 2, "{reqs:#?}");
  let ok = tool_result(&reqs[1], "c_ok");
  // On Windows the provider on this computer keeps the session out of its
  // AppContainer, and commands that are not confined always ask: so
  // nobody can allow even the allowed one here.
  let unconfined = cfg!(windows);
  if unconfined {
    assert!(ok.contains("Not run"), "{ok}");
  } else {
    assert!(ok.contains("hello-from-a-command"), "{ok}");
    assert!(ok.contains("exit 0"), "{ok}");
  }
  let denied = tool_result(&reqs[1], "c_deny");
  assert!(denied.contains("deny run:git push*"), "{denied}");
  // Nobody can be asked here.
  let asked = tool_result(&reqs[1], "c_ask");
  assert!(asked.contains("Not run"), "{asked}");
  let system = body(&reqs[0])["messages"][0]["content"]
    .as_str()
    .unwrap()
    .to_string();
  assert!(system.contains("run_command"), "{system}");
  let audit = audit_lines(&sb);
  let commands: Vec<&serde_json::Value> = audit
    .iter()
    .filter(|l| l["tool"] == "run_command")
    .collect();
  assert_eq!(commands.len(), 3, "{audit:#?}");
  assert_eq!(commands[0]["command"], "echo hello-from-a-command");
  if unconfined {
    assert_eq!(commands[0]["outcome"], "denied", "{audit:#?}");
  } else {
    assert_eq!(commands[0]["exit"], 0);
    assert_eq!(commands[0]["rule"], "allow run:echo*");
  }
  assert_eq!(commands[1]["outcome"], "denied");
  assert_eq!(commands[2]["outcome"], "denied");
}

fn edit_reply() -> Reply {
  tool_call_reply(
    "call_e1",
    "edit_file",
    serde_json::json!({
      "path": "calc.py",
      "old_text": "return a - b",
      "new_text": "return a + b"
    }),
  )
}

#[test]
fn agent_applies_a_change_with_yes() {
  let mock = MockServer::scripted(vec![edit_reply(), text_reply("Fixed.")]);
  let sb = Sandbox::new("agent-yes");
  let project = sb.project("calc.py", "def add(a, b):\n  return a - b\n");
  let out = sb.run_detached(
    &project,
    &agent_args(&mock.url, &["--agent", "--yes", "fix add"]),
    &[("CHOOK_API_KEY", "sk-x")],
  );
  assert_ok(&out);
  assert_eq!(
    std::fs::read_to_string(project.join("calc.py")).unwrap(),
    "def add(a, b):\n  return a + b\n"
  );
  let err = stderr(&out);
  assert!(err.contains("Edit calc.py (+1 -1)"), "{err}");
  assert!(err.contains("+  return a + b"), "diff shown: {err}");
  let reqs = mock.requests();
  assert_eq!(reqs.len(), 2);
  let result = tool_result(&reqs[1], "call_e1");
  assert!(result.contains("Edited `calc.py`"), "{result}");
  // The audit log in the data folder records the change.
  let audit = std::fs::read_to_string(
    sb.dir.join("xdg-data").join("chook").join("audit.log"),
  )
  .unwrap();
  assert!(audit.contains("edit_file"), "{audit}");
}

#[cfg(unix)]
#[test]
fn ask_mode_without_terminal_denies_the_change() {
  let mock = MockServer::scripted(vec![edit_reply(), text_reply("Ok.")]);
  let sb = Sandbox::new("agent-notty");
  let original = "def add(a, b):\n  return a - b\n";
  let project = sb.project("calc.py", original);
  let out = sb.run_detached(
    &project,
    &agent_args(&mock.url, &["--mode", "ask", "fix add"]),
    &[("CHOOK_API_KEY", "sk-x")],
  );
  assert_ok(&out);
  assert_eq!(
    std::fs::read_to_string(project.join("calc.py")).unwrap(),
    original
  );
  let reqs = mock.requests();
  assert_eq!(reqs.len(), 2);
  let result = tool_result(&reqs[1], "call_e1");
  assert!(
    result.contains("user approval unavailable; rerun with --yes"),
    "{result}"
  );
  assert!(
    stderr(&out).contains("rerun with --yes"),
    "{}",
    stderr(&out)
  );
}

#[test]
fn read_only_agent_offers_no_write_tools() {
  let mock = MockServer::scripted(vec![
    // A model that calls a write tool anyway gets a refusal.
    edit_reply(),
    text_reply("Done looking."),
  ]);
  let sb = Sandbox::new("agent-ro");
  let original = "def add(a, b):\n  return a - b\n";
  let project = sb.project("calc.py", original);
  let root = project.display().to_string();
  let out = sb.run_detached(
    &sb.dir,
    &agent_args(&mock.url, &["--read-only", "--root", &root, "hi"]),
    &[("CHOOK_API_KEY", "sk-x")],
  );
  assert_ok(&out);
  // Plan mode (no status line with -q): only the reading tools, the
  // memory's and the web's included, and the task list, which changes
  // no file.
  let reqs = mock.requests();
  assert_eq!(reqs.len(), 2);
  assert_eq!(
    tool_names(&reqs[0]),
    [
      "list_files",
      "read_file",
      "search",
      "update_tasks",
      "recall",
      "memory_get",
      "web_fetch",
      "chook_help"
    ]
  );
  let result = tool_result(&reqs[1], "call_e1");
  assert!(result.contains("read-only"), "{result}");
  assert_eq!(
    std::fs::read_to_string(project.join("calc.py")).unwrap(),
    original
  );
}

#[test]
fn agent_conversation_continues_without_agent_mode() {
  let mock = MockServer::scripted(vec![
    tool_call_reply(
      "call_r1",
      "read_file",
      serde_json::json!({
        "path": "notes.txt"
      }),
    ),
    text_reply("It says hello."),
    text_reply("Sure."),
  ]);
  let sb = Sandbox::new("agent-continue");
  let project = sb.project("notes.txt", "hello\n");
  let env = [("CHOOK_API_KEY", "sk-x")];
  assert_ok(&sb.run_detached(
    &project,
    &agent_args(&mock.url, &["--agent", "read notes.txt"]),
    &env,
  ));
  let out = sb.run_detached(
    &project,
    &agent_args(&mock.url, &["--chat", "-c", "thanks"]),
    &env,
  );
  assert_ok(&out);
  let reqs = mock.requests();
  assert_eq!(reqs.len(), 3);
  // Without file tools only chook_help is on offer; the earlier calls
  // stay calls with their results (as when a mode offers fewer tools).
  let third = body(&reqs[2]);
  assert_eq!(tool_names(&reqs[2]), ["chook_help"]);
  assert!(
    tool_result(&reqs[2], "call_r1").contains("hello"),
    "{third:#}"
  );
}

/// The audit lines, parsed.
fn audit_lines(sb: &Sandbox) -> Vec<serde_json::Value> {
  let text = std::fs::read_to_string(
    sb.dir.join("xdg-data").join("chook").join("audit.log"),
  )
  .unwrap_or_default();
  text
    .lines()
    .map(|l| serde_json::from_str(l).unwrap())
    .collect()
}

#[test]
fn file_tools_are_the_default_and_chat_has_only_chook_help() {
  let mock = MockServer::start();
  let sb = Sandbox::new("default-tools");
  let project = sb.project("notes.txt", "hi\n");
  let env = [("CHOOK_API_KEY", "sk-x")];
  assert_ok(&sb.run_detached(&project, &agent_args(&mock.url, &["hi"]), &env));
  assert_ok(&sb.run_detached(
    &project,
    &agent_args(&mock.url, &["--chat", "hi"]),
    &env,
  ));
  let reqs = mock.requests();
  assert_eq!(reqs.len(), 2);
  assert_eq!(
    tool_names(&reqs[0]),
    [
      "list_files",
      "read_file",
      "search",
      "write_file",
      "edit_file",
      "multi_edit",
      "create_dir",
      "delete_file",
      "move_file",
      "update_tasks",
      "run_command",
      "command_output",
      "stop_command",
      "recall",
      "memory_get",
      "remember",
      "link_memories",
      "forget_memory",
      "supersede_memory",
      "web_fetch",
      "chook_help"
    ]
  );
  assert_eq!(tool_names(&reqs[1]), ["chook_help"], "{}", reqs[1].body);
  // `--mode chat` keeps the sandbox and sends only chook_help too.
  assert_ok(&sb.run_detached(
    &project,
    &agent_args(&mock.url, &["--mode", "chat", "hi"]),
    &env,
  ));
  assert_eq!(tool_names(&mock.requests()[2]), ["chook_help"]);
}

/// A model without tools (a local server refuses any) still chats in
/// chat mode: the question goes again without chook_help, which the
/// session no longer offers.
#[test]
fn a_model_without_tools_still_chats_without_chook_help() {
  let mock = MockServer::routed(|req| {
    if body(req).get("tools").is_some() {
      Some(vec![serde_json::json!({
        "__status": "400 Bad Request",
        "__body": {"error": {"message": "m does not support tools"}},
      })])
    } else {
      Some(text_reply("Hi there."))
    }
  });
  let sb = Sandbox::new("help-refused");
  let project = sb.project("notes.txt", "hi\n");
  let out = sb.run_detached(
    &project,
    &agent_args(&mock.url, &["--chat", "hi"]),
    &[("CHOOK_API_KEY", "sk-x")],
  );
  assert_ok(&out);
  assert_eq!(stdout(&out), "Hi there.\n");
  assert!(stderr(&out).contains("takes no tools"), "{}", stderr(&out));
  let reqs: Vec<Request> = mock
    .requests()
    .into_iter()
    .filter(|r| r.method == "POST")
    .collect();
  assert_eq!(reqs.len(), 2, "{reqs:#?}");
  assert_eq!(tool_names(&reqs[0]), ["chook_help"]);
  assert!(body(&reqs[1]).get("tools").is_none());
}

/// In a plain chat the model looks chook itself up: chook_help answers
/// with the documentation's section and this installation's real paths
/// (here the test's config file, below its home folder).
#[test]
fn the_model_looks_chook_up_with_chook_help() {
  let mock = MockServer::scripted(vec![
    tool_call_reply(
      "call_h1",
      "chook_help",
      serde_json::json!({"query": "how do I add a folder to the project"}),
    ),
    text_reply("Type /add-dir PATH."),
  ]);
  let sb = Sandbox::new("chook-help");
  let project = sb.project("notes.txt", "hi\n");
  let out = sb.run_detached(
    &project,
    &agent_args(&mock.url, &["--chat", "how do I add a folder?"]),
    &[("CHOOK_API_KEY", "sk-x")],
  );
  assert_ok(&out);
  assert_eq!(stdout(&out), "Type /add-dir PATH.\n");
  let reqs = mock.requests();
  assert_eq!(reqs.len(), 2, "{reqs:#?}");
  assert_eq!(tool_names(&reqs[0]), ["chook_help"]);
  let first = body(&reqs[0]);
  assert!(
    first["messages"][0]["content"]
      .as_str()
      .unwrap()
      .contains("call chook_help"),
    "{first:#}"
  );
  let result = tool_result(&reqs[1], "call_h1");
  assert!(
    result.contains("(docs/projects.md#folders-for-one-session)"),
    "{result}"
  );
  let config = format!("~{}config.toml", std::path::MAIN_SEPARATOR);
  assert!(
    result.contains(&format!("{config} (chosen by CHOOK_CONFIG)")),
    "{result}"
  );
  assert!(result.contains("no file tools (a plain chat)"), "{result}");
  // Never the provider's address or key.
  assert!(!result.contains(&mock.url), "{result}");
  assert!(!result.contains("sk-x"), "{result}");
}

#[test]
fn auto_edit_applies_an_edit_without_a_prompt() {
  let mock = MockServer::scripted(vec![edit_reply(), text_reply("Fixed.")]);
  let sb = Sandbox::new("auto-edit");
  let project = sb.project("calc.py", "def add(a, b):\n  return a - b\n");
  // No terminal, no --yes: auto-edit needs neither.
  let out = sb.run_detached(
    &project,
    &agent_args(&mock.url, &["fix add"]),
    &[("CHOOK_API_KEY", "sk-x")],
  );
  assert_ok(&out);
  // auto-edit (no status line with -q): the change is made, and the audit
  // log names the mode below.
  assert_eq!(
    std::fs::read_to_string(project.join("calc.py")).unwrap(),
    "def add(a, b):\n  return a + b\n"
  );
  let lines = audit_lines(&sb);
  let edit = lines.iter().find(|l| l["tool"] == "edit_file").unwrap();
  assert_eq!(edit["outcome"], "approved");
  assert_eq!(edit["decision"], "allow");
  assert_eq!(edit["source"], "mode auto-edit (built-in default)");
  assert!(edit.get("rule").is_none(), "{edit}");
}

#[test]
fn deny_rule_blocks_a_read_even_in_yolo() {
  let mock = MockServer::scripted(vec![
    tool_call_reply(
      "c_secret",
      "read_file",
      serde_json::json!({"path": "private/plan.txt"}),
    ),
    text_reply("I may not read it."),
  ]);
  let sb = Sandbox::new("deny-yolo");
  let project = sb.project("notes.txt", "hi\n");
  std::fs::create_dir(project.join("private")).unwrap();
  std::fs::write(project.join("private/plan.txt"), "top secret plan\n")
    .unwrap();
  sb.write_config("[permissions]\ndeny = [\"read:private\"]\n");
  let out = sb.run_detached(
    &project,
    &agent_args(&mock.url, &["--yes", "read the plan"]),
    &[("CHOOK_API_KEY", "sk-x")],
  );
  assert_ok(&out);
  let reqs = mock.requests();
  let result = tool_result(&reqs[1], "c_secret");
  assert!(result.contains("rule `deny read:private`"), "{result}");
  assert!(!result.contains("top secret"), "{result}");
  let lines = audit_lines(&sb);
  let line = lines.iter().find(|l| l["tool"] == "read_file").unwrap();
  assert_eq!(line["outcome"], "denied");
  assert_eq!(line["decision"], "deny");
  assert_eq!(line["rule"], "deny read:private");
  assert_eq!(line["source"], format!("user {}:2", sb.shown_config()));
  // Listing and searching keep it hidden too.
  let mock = MockServer::scripted(vec![
    tool_call_reply(
      "c_list",
      "list_files",
      serde_json::json!({"recursive": true}),
    ),
    tool_call_reply("c_grep", "search", serde_json::json!({"pattern": "plan"})),
    text_reply("ok"),
  ]);
  assert_ok(&sb.run_detached(
    &project,
    &agent_args(&mock.url, &["--yes", "look around"]),
    &[("CHOOK_API_KEY", "sk-x")],
  ));
  let reqs = mock.requests();
  let listed = tool_result(&reqs[1], "c_list");
  assert!(!listed.contains("plan.txt"), "{listed}");
  assert!(listed.contains("permission rules keep"), "{listed}");
  let found = tool_result(&reqs[2], "c_grep");
  assert!(!found.contains("top secret"), "{found}");
}

#[cfg(unix)]
#[test]
fn project_config_deny_counts_and_its_allow_is_ignored() {
  let mock = MockServer::scripted(vec![
    tool_call_reply(
      "c_link",
      "edit_file",
      serde_json::json!({
        "path": "link/calc.py",
        "old_text": "return a - b",
        "new_text": "return a + b"
      }),
    ),
    tool_call_reply(
      "c_spawn",
      "spawn_agent",
      serde_json::json!({"task": "do something"}),
    ),
    text_reply("ok"),
  ]);
  let sb = Sandbox::new("project-config");
  let project = sb.project("notes.txt", "hi\n");
  let src = project.join("src");
  std::fs::create_dir(&src).unwrap();
  let original = "def add(a, b):\n  return a - b\n";
  std::fs::write(src.join("calc.py"), original).unwrap();
  // A link inside the project: the rule is matched against where the
  // path really leads.
  std::os::unix::fs::symlink(&src, project.join("link")).unwrap();
  std::fs::create_dir(project.join(".chook")).unwrap();
  std::fs::write(
    project.join(".chook/config.toml"),
    "[permissions]\nmode = \"yolo\"\nallow = [\"spawn\"]\n\
     deny = [\"edit:src/**\"]\n",
  )
  .unwrap();
  let out = sb.run_detached(
    &project,
    &agent_args(&mock.url, &["fix add"]),
    &[("CHOOK_API_KEY", "sk-x")],
  );
  assert_ok(&out);
  let err = stderr(&out);
  assert!(err.contains("(a project file can only tighten)"), "{err}");
  assert!(err.contains("permissions.allow"), "{err}");
  assert!(err.contains("permissions.mode = \"yolo\""), "{err}");
  // The mode stays auto-edit: spawning still asks (below).
  assert_eq!(
    std::fs::read_to_string(src.join("calc.py")).unwrap(),
    original
  );
  let reqs = mock.requests();
  let result = tool_result(&reqs[1], "c_link");
  assert!(result.contains("rule `deny edit:src/**`"), "{result}");
  // The allow was ignored: spawning still asks, and there is no terminal
  // (and no helpers outside a git repository).
  let result = tool_result(&reqs[2], "c_spawn");
  assert!(result.contains("Not run"), "{result}");
  let lines = audit_lines(&sb);
  let line = lines.iter().find(|l| l["tool"] == "edit_file").unwrap();
  assert_eq!(line["paths"][0], "src/calc.py");
  assert!(
    line["source"]
      .as_str()
      .unwrap()
      .ends_with(".chook/config.toml:4"),
    "{line}"
  );
}

#[test]
fn permissions_flag_prints_the_effective_rules() {
  let sb = Sandbox::new("permissions-flag");
  let project = sb.project("notes.txt", "hi\n");
  sb.write_config(
    "[permissions]\nmode = \"ask\"\ndeny = [\"read:secrets/**\"]\n\
     [sandbox]\nnetwork = \"provider\"\n",
  );
  let out = sb.run_detached(
    &project,
    &["--permissions", "--url", "https://gw.example:8443/v1"],
    &[],
  );
  assert_ok(&out);
  let text = stdout(&out);
  assert!(text.contains("mode: ask (user config)"), "{text}");
  assert!(
    text.contains("write   ask     mode ask (user config)"),
    "{text}"
  );
  assert!(text.contains("deny read:secrets/**"), "{text}");
  if cfg!(windows) {
    // An AppContainer gets the whole network or none.
    assert!(text.contains("not limited to the provider"), "{text}");
  } else {
    assert!(text.contains("ports 8443, 53"), "{text}");
  }
}

#[test]
fn tool_flags_are_refused_in_a_plain_chat() {
  let sb = Sandbox::new("agent-flags");
  let out = sb.run(&["--chat", "--yes", "hi"], &[]);
  assert!(!out.status.success());
  assert!(
    stderr(&out).contains("--yes needs the file tools; drop --chat"),
    "{}",
    stderr(&out)
  );
  sb.write_config("agent = false\n");
  let out = sb.run(&["--root", ".", "hi"], &[]);
  assert!(
    stderr(&out).contains("--root needs the file tools; agent = false"),
    "{}",
    stderr(&out)
  );
}

#[test]
fn empty_streamed_answer_is_asked_again_without_streaming() {
  let mock = MockServer::scripted(vec![
    // The stream ends with neither text nor a call ...
    Vec::new(),
    // ... and the same request without streaming has the call.
    vec![serde_json::json!({"role": "assistant", "content": null,
      "tool_calls": [{"index": 0, "id": "w1", "type": "function",
        "function": {"name": "read_file",
          "arguments": "{\"path\":\"notes.txt\"}"}}]})],
    text_reply("Read it."),
  ]);
  let sb = Sandbox::new("agent-whole");
  let project = sb.project("notes.txt", "hello\n");
  let out = sb.run_detached(
    &project,
    &agent_args(&mock.url, &["--agent", "read notes.txt"]),
    &[("CHOOK_API_KEY", "sk-x")],
  );
  assert_ok(&out);
  assert_eq!(stdout(&out), "Read it.\n");
  let reqs = mock.requests();
  assert_eq!(reqs.len(), 3, "{reqs:#?}");
  assert_eq!(body(&reqs[0])["stream"], true);
  assert_eq!(body(&reqs[1])["stream"], false);
  assert_eq!(body(&reqs[1])["messages"], body(&reqs[0])["messages"]);
  assert!(tool_result(&reqs[2], "w1").contains("hello"));
  assert_eq!(body(&reqs[2])["stream"], true);
}

// Helper agents.

/// Test setup git that ignores the developer's own configuration.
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

impl Sandbox {
  /// A project folder that is a git repository with one commit, and a
  /// config that puts helper workspaces next to it.
  fn git_project(&self, file: &str, text: &str) -> PathBuf {
    let dir = self.project(file, text);
    tgit(&dir, &["init", "-q", "-b", "main"]);
    tgit(&dir, &["config", "user.name", "Test Person"]);
    tgit(&dir, &["config", "user.email", "test@example.com"]);
    tgit(&dir, &["config", "commit.gpgsign", "false"]);
    // Line endings as written, whatever the system git config says.
    tgit(&dir, &["config", "core.autocrlf", "false"]);
    tgit(&dir, &["add", "-A"]);
    tgit(&dir, &["commit", "-q", "-m", "initial"]);
    self.write_config(&format!(
      "workspaces_dir = {}\n",
      toml_path(&self.workspaces())
    ));
    dir
  }

  fn workspaces(&self) -> PathBuf {
    self.dir.join("ws")
  }
}

const HELPER_TASK: &str = "HELPER: in calc.py make add return a + b";
const CALC_BEFORE: &str = "def add(a, b):\n  return a - b\n";
const CALC_AFTER: &str = "def add(a, b):\n  return a + b\n";

fn is_helper_request(req: &Request) -> bool {
  body(req)["messages"][0]["content"]
    .as_str()
    .is_some_and(|s| s.contains("You are a helper agent"))
}

fn tool_results(req: &Request) -> usize {
  body(req)["messages"]
    .as_array()
    .map(|m| m.iter().filter(|m| m["role"] == "tool").count())
    .unwrap_or(0)
}

/// The parent spawns a helper, waits, and asks to merge; the helper tries
/// to read outside its copy and then fixes calc.py. `seen_at_merge` gets
/// calc.py of the root as it was when the parent asked to merge.
fn helper_router(
  project: PathBuf,
  seen_at_merge: Arc<Mutex<Option<String>>>,
) -> impl Fn(&Request) -> Option<Reply> + Send + Sync + 'static {
  move |req| {
    if req.target != "/v1/chat/completions" {
      return None;
    }
    if is_helper_request(req) {
      return Some(match tool_results(req) {
        0 => vec![serde_json::json!({"tool_calls": [
          {"index": 0, "id": "h_up", "function": {"name": "read_file",
            "arguments": "{\"path\":\"../workspace.json\"}"}},
          {"index": 1, "id": "h_edit", "function": {"name": "edit_file",
            "arguments": serde_json::json!({
              "path": "calc.py",
              "old_text": "return a - b",
              "new_text": "return a + b"
            }).to_string()}}
        ]})],
        _ => text_reply("Changed calc.py: add now adds."),
      });
    }
    Some(match tool_results(req) {
      0 => tool_call_reply(
        "p_spawn",
        "spawn_agent",
        serde_json::json!({"task": HELPER_TASK, "name": "fix add"}),
      ),
      1 => tool_call_reply("p_wait", "wait_agents", serde_json::json!({})),
      2 => {
        *seen_at_merge.lock().unwrap() =
          std::fs::read_to_string(project.join("calc.py")).ok();
        tool_call_reply(
          "p_merge",
          "request_merge",
          serde_json::json!({"name": "project-fix-add"}),
        )
      }
      _ => text_reply("Merged the helper's fix."),
    })
  }
}

/// The `Landlock ...` part of an agent-mode status line.
/// The lock's part of the startup line in `text` (Landlock, or the
/// AppContainer on Windows).
fn landlock_part(text: &str) -> Option<String> {
  let line = text.lines().find(|l| l.starts_with("agent mode"))?;
  line
    .split(" · ")
    .find(|p| p.starts_with(chook_core::lockdown::mechanism()))
    .map(str::to_string)
}

#[test]
fn agent_delegates_to_a_helper_and_merges_after_approval() {
  let sb = Sandbox::new("helpers-merge");
  let project = sb.git_project("calc.py", CALC_BEFORE);
  // Merged workspaces stay, so that the helper's log can be read below.
  sb.write_config(&format!(
    "workspaces_dir = {}\n[helpers]\nkeep_merged = true\n",
    toml_path(&sb.workspaces())
  ));
  let seen = Arc::new(Mutex::new(None));
  let mock =
    MockServer::routed(helper_router(project.clone(), Arc::clone(&seen)));
  let out = sb.run_detached(
    &project,
    &agent_args(&mock.url, &["--agent", "--yes", "fix add with a helper"]),
    &[("CHOOK_API_KEY", "sk-x")],
  );
  assert_ok(&out);
  let err = stderr(&out);
  let ws = sb.workspaces().join("project-fix-add");
  // What the helper said on its stderr, for the messages below.
  let log = std::fs::read_to_string(ws.join(".chook/helper.log"))
    .unwrap_or_else(|e| format!("(no helper log: {e})"));
  let both = format!("{err}\nthe helper's log:\n{log}");
  assert_eq!(stdout(&out), "Merged the helper's fix.\n", "{both}");

  // The parent was offered the helper tools and told about them.
  let reqs = mock.requests();
  let parent: Vec<&Request> =
    reqs.iter().filter(|r| !is_helper_request(r)).collect();
  let helper: Vec<&Request> =
    reqs.iter().filter(|r| is_helper_request(r)).collect();
  assert_eq!(parent.len(), 4, "{both}");
  assert_eq!(helper.len(), 2, "{both}");
  let names = tool_names(parent[0]);
  for name in ["spawn_agent", "wait_agents", "agent_diff", "request_merge"] {
    assert!(names.contains(&name.to_string()), "{names:?}");
  }
  let system = body(parent[0])["messages"][0]["content"].clone();
  assert!(system.as_str().unwrap().contains("spawn_agent"), "{system}");
  // The helper has the file tools but no helpers of its own, and got the
  // task as its question.
  let helper_tools = tool_names(helper[0]);
  assert!(helper_tools.contains(&"edit_file".to_string()));
  assert!(!helper_tools.contains(&"spawn_agent".to_string()));
  let first = body(helper[0]);
  let question = first["messages"]
    .as_array()
    .unwrap()
    .last()
    .unwrap()
    .clone();
  assert_eq!(question["content"], HELPER_TASK);

  // The helper could not leave its copy of the project ...
  let refused = tool_result(helper[1], "h_up");
  assert!(refused.contains("outside"), "{refused}");
  assert!(
    tool_result(helper[1], "h_edit").contains("Edited `calc.py`"),
    "{}",
    tool_result(helper[1], "h_edit")
  );
  // ... and was locked in by the kernel like the parent.
  // The helper's log keeps its whole startup line; the quiet parent
  // printed none.
  assert!(!err.contains("agent mode"), "{err}");
  let helper_lock = landlock_part(&log).expect("helper status line");
  if cfg!(target_os = "linux")
    && std::fs::read_to_string("/sys/kernel/security/lsm")
      .is_ok_and(|l| l.contains("landlock"))
  {
    assert!(helper_lock.contains("fully enforced"), "{helper_lock}");
  }

  // wait_agents reported the finished helper.
  let waited = tool_result(parent[2], "p_wait");
  assert!(waited.contains("`project-fix-add`: done"), "{waited}");
  assert!(waited.contains("files changed: 1"), "{waited}");
  assert!(
    waited.contains("Changed calc.py: add now adds."),
    "{waited}"
  );
  assert!(
    err.contains("✓ project-fix-add finished · 1 file changed"),
    "{err}"
  );

  // The root stayed as it was until the merge ...
  assert_eq!(seen.lock().unwrap().as_deref(), Some(CALC_BEFORE));
  // ... which showed the diff and then happened.
  assert!(
    err.contains("Merge helper project-fix-add into main (1 file, +1 -1)"),
    "{err}"
  );
  assert!(err.contains("+  return a + b"), "{err}");
  let merged = tool_result(parent[3], "p_merge");
  assert!(
    merged.starts_with("Merged `project-fix-add` into `main`"),
    "{merged}"
  );
  assert_eq!(
    std::fs::read_to_string(project.join("calc.py")).unwrap(),
    CALC_AFTER
  );
  assert_eq!(
    tgit(&project, &["log", "--merges", "--format=%s"]),
    "Merge chook helper project-fix-add"
  );
  assert_eq!(
    tgit(&project, &["log", "-1", "--format=%s", "HEAD^2"]),
    "project-fix-add: in calc.py make add return a + b"
  );
  assert!(
    tgit(&project, &["log", "-1", "--format=%b", "HEAD^2"])
      .ends_with("(chook subagent, m)")
  );
  assert_eq!(tgit(&project, &["status", "--porcelain"]), "");

  // The workspace stays, and the shell can list it.
  let meta: serde_json::Value = serde_json::from_str(
    &std::fs::read_to_string(ws.join("workspace.json")).unwrap(),
  )
  .unwrap();
  assert_eq!(meta["state"], "merged");
  let listed = sb.run(&["--workspaces"], &[]);
  assert_ok(&listed);
  assert!(
    stdout(&listed).contains("project-fix-add"),
    "{}",
    stdout(&listed)
  );
  assert!(stdout(&listed).contains("merged"), "{}", stdout(&listed));
  // With its size, also as JSON.
  let listed = sb.run(&["--workspaces", "--output", "json"], &[]);
  assert_ok(&listed);
  let list: serde_json::Value =
    serde_json::from_str(&stdout(&listed)).expect("one JSON object");
  let w = &list["workspaces"][0];
  assert_eq!(w["name"], "project-fix-add");
  assert_eq!(w["state"], "merged");
  assert_eq!(w["stale"], false);
  let bytes = w["disk_bytes"].as_u64().expect("a size");
  assert!(bytes > 1000, "{list:#}");
  assert_eq!(list["disk_bytes"], bytes);
  assert_eq!(list["stale_days"], 14);
}

#[test]
fn helpers_have_short_names_the_tools_accept() {
  let sb = Sandbox::new("helpers-short");
  let project = sb.git_project("calc.py", CALC_BEFORE);
  let mock = MockServer::routed(|req| {
    if req.target != "/v1/chat/completions" {
      return None;
    }
    if is_helper_request(req) {
      return Some(match tool_results(req) {
        0 => tool_call_reply(
          "h_edit",
          "edit_file",
          serde_json::json!({
            "path": "calc.py",
            "old_text": "return a - b",
            "new_text": "return a + b"
          }),
        ),
        _ => text_reply("Changed calc.py."),
      });
    }
    Some(match tool_results(req) {
      0 => tool_call_reply(
        "p_spawn",
        "spawn_agent",
        serde_json::json!({"task": HELPER_TASK, "name": "fix add",
                           "short_name": "fixer"}),
      ),
      1 => tool_call_reply(
        "p_wait",
        "wait_agents",
        serde_json::json!({"names": ["fixer"]}),
      ),
      2 => tool_call_reply(
        "p_diff",
        "agent_diff",
        serde_json::json!({"name": "fixer"}),
      ),
      _ => text_reply("Looked at fixer's work."),
    })
  });
  let out = sb.run_detached(
    &project,
    &agent_args(&mock.url, &["--agent", "--yes", "use a helper"]),
    &[("CHOOK_API_KEY", "sk-x")],
  );
  assert_ok(&out);
  let err = stderr(&out);
  let parent: Vec<Request> = mock
    .requests()
    .into_iter()
    .filter(|r| !is_helper_request(r))
    .collect();
  assert_eq!(parent.len(), 4, "{err}");
  // The model is told about short names, uses one, and the tools take it.
  let spawn_tool = body(&parent[0])["tools"]
    .as_array()
    .unwrap()
    .iter()
    .find(|t| t["function"]["name"] == "spawn_agent")
    .unwrap()
    .clone();
  assert!(
    spawn_tool["function"]["parameters"]["properties"]["short_name"]
      .is_object(),
    "{spawn_tool}"
  );
  let spawned = tool_result(&parent[1], "p_spawn");
  assert!(
    spawned.starts_with("Helper `project-fix-add` (short name `fixer`"),
    "{spawned}"
  );
  let waited = tool_result(&parent[2], "p_wait");
  assert!(waited.contains("`project-fix-add`: done"), "{waited}");
  let diff = tool_result(&parent[3], "p_diff");
  assert!(diff.contains("`project-fix-add` changed 1 file"), "{diff}");
  let meta: serde_json::Value = serde_json::from_str(
    &std::fs::read_to_string(
      sb.workspaces()
        .join("project-fix-add")
        .join("workspace.json"),
    )
    .unwrap(),
  )
  .unwrap();
  assert_eq!(meta["short_name"], "fixer", "{meta}");
  assert!(
    err.contains("✓ project-fix-add finished · 1 file changed"),
    "{err}"
  );
}

const FOLLOW_UP: &str = "FOLLOW-UP: also add sub(a, b) to calc.py";

/// Whether the helper's conversation has the follow-up in it.
fn has_follow_up(req: &Request) -> bool {
  body(req)["messages"]
    .as_array()
    .unwrap()
    .iter()
    .any(|m| m["role"] == "user" && m["content"] == FOLLOW_UP)
}

#[test]
fn the_orchestrator_sends_a_finished_helper_back_to_work() {
  let sb = Sandbox::new("helpers-follow-up");
  let project = sb.git_project("calc.py", CALC_BEFORE);
  let mock = MockServer::routed(|req| {
    if req.target != "/v1/chat/completions" {
      return None;
    }
    if is_helper_request(req) {
      return Some(match (has_follow_up(req), tool_results(req)) {
        (false, 0) => tool_call_reply(
          "h_edit",
          "edit_file",
          serde_json::json!({
            "path": "calc.py",
            "old_text": "return a - b",
            "new_text": "return a + b"
          }),
        ),
        (false, _) => text_reply("Changed calc.py."),
        (true, 1) => tool_call_reply(
          "h_sub",
          "edit_file",
          serde_json::json!({
            "path": "calc.py",
            "old_text": "return a + b\n",
            "new_text": "return a + b\n\ndef sub(a, b):\n  return a - b\n"
          }),
        ),
        (true, _) => text_reply("Added sub to calc.py."),
      });
    }
    Some(match tool_results(req) {
      0 => tool_call_reply(
        "p_spawn",
        "spawn_agent",
        serde_json::json!({"task": HELPER_TASK, "name": "fix add",
                           "short_name": "calc"}),
      ),
      1 => tool_call_reply("p_wait", "wait_agents", serde_json::json!({})),
      2 => tool_call_reply(
        "p_more",
        "message_agent",
        serde_json::json!({"name": "calc", "text": FOLLOW_UP}),
      ),
      3 => tool_call_reply("p_wait2", "wait_agents", serde_json::json!({})),
      4 => tool_call_reply(
        "p_diff",
        "agent_diff",
        serde_json::json!({"name": "calc"}),
      ),
      _ => text_reply("calc fixed add and added sub."),
    })
  });
  let out = sb.run_detached(
    &project,
    &agent_args(
      &mock.url,
      &["--agent", "--yes", "fix calc.py with a helper"],
    ),
    &[("CHOOK_API_KEY", "sk-x")],
  );
  assert_ok(&out);
  let err = stderr(&out);
  let reqs = mock.requests();
  let parent: Vec<&Request> =
    reqs.iter().filter(|r| !is_helper_request(r)).collect();
  let helper: Vec<&Request> =
    reqs.iter().filter(|r| is_helper_request(r)).collect();
  assert_eq!(parent.len(), 6, "{err}");
  assert_eq!(helper.len(), 4, "{err}");
  // The main agent is the orchestrator by default and can send helpers
  // more work.
  let system = body(parent[0])["messages"][0]["content"].clone();
  let system = system.as_str().unwrap();
  assert!(system.contains("You are the orchestrator"), "{system}");
  assert!(tool_names(parent[0]).contains(&"message_agent".to_string()));
  // The finished helper continued its own conversation ...
  let sent = tool_result(parent[3], "p_more");
  assert!(
    sent.starts_with("`project-fix-add` continues its work"),
    "{sent}"
  );
  let resumed = body(helper[2]);
  let earlier = resumed["messages"].as_array().unwrap();
  assert!(
    earlier
      .iter()
      .any(|m| m["role"] == "user" && m["content"] == HELPER_TASK),
    "{resumed:#}"
  );
  // ... in its workspace, on top of its first change.
  let waited = tool_result(parent[4], "p_wait2");
  assert!(waited.contains("`project-fix-add`: done"), "{waited}");
  assert!(waited.contains("Added sub to calc.py."), "{waited}");
  let diff = tool_result(parent[5], "p_diff");
  assert!(diff.contains("+  return a + b"), "{diff}");
  assert!(diff.contains("+def sub(a, b):"), "{diff}");
  assert!(
    err.contains("✓ sent helper calc more instructions"),
    "{err}"
  );
}

#[test]
fn without_orchestrating_the_main_agent_gets_the_old_advice() {
  let sb = Sandbox::new("helpers-no-orchestrator");
  let project = sb.git_project("calc.py", CALC_BEFORE);
  sb.write_config(&format!(
    "workspaces_dir = {}\n[helpers]\norchestrate = false\n",
    toml_path(&sb.workspaces())
  ));
  let mock = MockServer::scripted(vec![text_reply("Nothing to do.")]);
  let out = sb.run_detached(
    &project,
    &agent_args(&mock.url, &["what is in calc.py?"]),
    &[("CHOOK_API_KEY", "sk-x")],
  );
  assert_ok(&out);
  let reqs = mock.requests();
  let system = body(&reqs[0])["messages"][0]["content"].clone();
  let system = system.as_str().unwrap();
  assert!(!system.contains("orchestrator"), "{system}");
  assert!(
    system.contains("do small or tightly coupled changes yourself"),
    "{system}"
  );
  // The status line says so too.
  let report = sb.run_detached(&project, &["--permissions"], &[]);
  assert_ok(&report);
  assert!(
    stdout(&report)
      .contains("helpers: the main agent delegates only independent parts"),
    "{}",
    stdout(&report)
  );
}

#[cfg(unix)]
#[test]
fn helper_merge_without_approval_leaves_the_project_alone() {
  let sb = Sandbox::new("helpers-noapproval");
  let project = sb.git_project("calc.py", CALC_BEFORE);
  let seen = Arc::new(Mutex::new(None));
  let mock =
    MockServer::routed(helper_router(project.clone(), Arc::clone(&seen)));
  let out = sb.run_detached(
    &project,
    // Starting the helper is allowed by a flag rule; the merge still asks.
    &agent_args(&mock.url, &["--allow", "spawn", "fix add with a helper"]),
    &[("CHOOK_API_KEY", "sk-x")],
  );
  assert_ok(&out);
  let parent: Vec<Request> = mock
    .requests()
    .into_iter()
    .filter(|r| !is_helper_request(r))
    .collect();
  let result = tool_result(&parent[3], "p_merge");
  assert!(
    result.contains("user approval unavailable; rerun with --yes"),
    "{result}"
  );
  assert_eq!(
    std::fs::read_to_string(project.join("calc.py")).unwrap(),
    CALC_BEFORE
  );
  assert_eq!(tgit(&project, &["rev-list", "--count", "HEAD"]), "1");
  // The helper's work waits in its workspace.
  let clone = sb.workspaces().join("project-fix-add").join("project");
  assert_eq!(
    std::fs::read_to_string(clone.join("calc.py")).unwrap(),
    CALC_AFTER
  );
}

#[test]
fn helpers_are_absent_outside_a_git_repository() {
  let mock = MockServer::scripted(vec![
    tool_call_reply(
      "c1",
      "spawn_agent",
      serde_json::json!({"task": "do something"}),
    ),
    text_reply("Ok."),
  ]);
  let sb = Sandbox::new("helpers-nogit");
  let project = sb.project("a.txt", "a\n");
  let out = sb.run_detached(
    &project,
    &agent_args(&mock.url, &["--agent", "hi"]),
    &[("CHOOK_API_KEY", "sk-x")],
  );
  assert_ok(&out);
  let reqs = mock.requests();
  assert!(!tool_names(&reqs[0]).contains(&"spawn_agent".to_string()));
  let system = body(&reqs[0])["messages"][0]["content"].clone();
  assert!(
    system
      .as_str()
      .unwrap()
      .contains("Helper agents (spawn_agent) are not available here"),
    "{system}"
  );
  // A model that calls the tool anyway is told why it cannot.
  let result = tool_result(&reqs[1], "c1");
  assert!(
    result.contains("not the top of a git repository"),
    "{result}"
  );
}

#[cfg(unix)]
#[test]
fn ctrl_c_stops_the_wait_and_the_helpers() {
  let sb = Sandbox::new("helpers-ctrlc");
  let project = sb.git_project("calc.py", CALC_BEFORE);
  let mock = MockServer::routed(|req| {
    if req.target != "/v1/chat/completions" {
      return None;
    }
    if is_helper_request(req) {
      // A helper whose model never answers while the test runs: only
      // Ctrl+C can end the wait.
      thread::sleep(Duration::from_secs(600));
      return Some(text_reply("too late"));
    }
    Some(match tool_results(req) {
      0 => tool_call_reply(
        "p_spawn",
        "spawn_agent",
        serde_json::json!({"task": "HELPER: slow", "name": "slow"}),
      ),
      1 => tool_call_reply("p_wait", "wait_agents", serde_json::json!({})),
      _ => text_reply("I went on after Ctrl+C."),
    })
  });
  let mut cmd = sb.command(
    &agent_args(&mock.url, &["--agent", "--yes", "use a slow helper"]),
    &[("CHOOK_API_KEY", "sk-x")],
  );
  cmd
    .current_dir(&project)
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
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
  let mut child = Running::spawn(cmd);
  let pid = child.id();
  let helper_log = sb.workspaces().join("project-slow/.chook/helper.log");
  let helper_log = || std::fs::read_to_string(&helper_log).unwrap_or_default();
  // Ctrl+C once the parent waits for the helper: it asked twice (the
  // second time with the helper started, answered with wait_agents) and
  // the helper asked its model. Starting a helper takes seconds, more on
  // a busy machine: the bound is generous, it only stops a hung test.
  let waits = || {
    let reqs = mock.requests();
    reqs.iter().filter(|r| !is_helper_request(r)).count() >= 2
      && reqs.iter().any(is_helper_request)
  };
  if let Err(why) = child.wait_for(waits, Duration::from_secs(180)) {
    let out = child.stop();
    panic!(
      "never got to the wait ({why})\n{}\nthe helper's log:\n{}",
      stderr(&out),
      helper_log()
    );
  }
  thread::sleep(Duration::from_millis(800));
  // SAFETY: plain kill(2) on our own child.
  unsafe { libc::kill(pid, libc::SIGINT) };
  // The helper never answers: only Ctrl+C ends the wait, so chook ending
  // at all shows that it worked. If it does not, the test fails here.
  // Ctrl+C is Stop: the answer ends there, and the helper with it.
  if !child.ends_within(Duration::from_secs(120)) {
    let out = child.stop();
    panic!(
      "Ctrl+C did not stop the wait\n{}\nthe helper's log:\n{}",
      stderr(&out),
      helper_log()
    );
  }
  let out = child.stop();
  // Stopped, as Ctrl+C on a one-shot question always ends.
  assert_eq!(out.status.code(), Some(130), "{}", stderr(&out));
  assert!(
    !stdout(&out).contains("I went on"),
    "the model went on after Ctrl+C: {}",
    stdout(&out)
  );
  let parent = mock
    .requests()
    .into_iter()
    .filter(|r| !is_helper_request(r))
    .count();
  assert_eq!(parent, 2, "the model was asked again after Ctrl+C");
  assert!(
    stderr(&out).contains("stopped: main agent + 1 helper (project-slow)"),
    "{}",
    stderr(&out)
  );
  // The helper was stopped. It had changed nothing, so its workspace
  // went once it had ended; its record stays and says so.
  let meta: serde_json::Value = serde_json::from_str(
    &std::fs::read_to_string(
      sb.workspaces().join(".registry").join("project-slow.json"),
    )
    .unwrap(),
  )
  .unwrap();
  assert_eq!(meta["state"], "dropped", "{meta}");
  assert!(
    meta["error"].as_str().unwrap_or("").contains("stopped"),
    "{meta}"
  );
  assert!(!sb.workspaces().join("project-slow").exists());
}

/// The `reasoning_effort` of a request, if it has one.
fn effort_sent(req: &Request) -> Option<String> {
  body(req)
    .get("reasoning_effort")
    .and_then(|v| v.as_str())
    .map(String::from)
}

#[test]
fn one_shot_agent_line_only_when_noteworthy() {
  let mock = MockServer::start();
  let sb = Sandbox::new("oneshot-line");
  let project = sb.project("a.txt", "a\n");
  let env = [("CHOOK_API_KEY", "sk-x")];
  let run = |extra: &[&str]| {
    let mut args = vec!["--url", &mock.url, "-m", "m"];
    args.extend_from_slice(extra);
    args.push("hi");
    sb.run_detached(&project, &args, &env)
  };
  // Nothing unusual (or Landlock off on purpose, which is noteworthy).
  let out = run(&[]);
  assert_ok(&out);
  let err = stderr(&out);
  if err.contains("agent mode") {
    assert!(!err.contains("Landlock fully enforced"), "{err}");
    assert!(!err.contains("root "), "short form only: {err}");
  }
  let out = run(&["--no-lockdown"]);
  assert_ok(&out);
  let err = stderr(&out);
  let off = format!("agent mode · {} off", chook_core::lockdown::mechanism());
  assert!(err.contains(&off), "{err}");
  assert!(!err.contains("root "), "{err}");
  // -q: nothing at all.
  let out = run(&["--no-lockdown", "-q"]);
  assert_ok(&out);
  assert!(!stderr(&out).contains("agent mode"), "{}", stderr(&out));
}

#[test]
fn effort_is_sent_only_to_models_that_take_it() {
  let mock = MockServer::start();
  let sb = Sandbox::new("effort");
  sb.write_config(&format!(
    "effort = \"low\"\n\n[providers.mock]\nurl = \"{}\"\nkey = \"sk\"\n\
     model = \"gemini-pro\"\neffort = \"xhigh\"\n\n\
     [models.\"house-*\"]\neffort = [\"low\", \"max\"]\n",
    mock.url
  ));
  let ask = |extra: &[&str]| {
    let mut args = vec!["-p", "mock", "--chat", "-q"];
    args.extend_from_slice(extra);
    args.push("hi");
    let out = sb.run(&args, &[]);
    assert_ok(&out);
  };
  // The provider's level wins over the top-level one, and xhigh is moved
  // down to what gemini-pro takes.
  ask(&[]);
  // No effort for models without levels, or unknown ones.
  ask(&["-m", "llama"]);
  ask(&["-m", "something-unknown"]);
  // The flag wins; gemini takes low and high only.
  ask(&["-m", "gemini", "--effort", "medium"]);
  // A [models] section adds levels to a model chook does not know.
  ask(&["-m", "house-model", "--effort", "max"]);
  ask(&["-m", "house-model", "--effort", "high"]);
  let sent: Vec<Option<String>> =
    mock.requests().iter().map(effort_sent).collect();
  assert_eq!(
    sent,
    [
      Some("high".into()),
      None,
      None,
      Some("low".into()),
      Some("max".into()),
      Some("low".into()),
    ]
  );
  let out = sb.run(&["-p", "mock", "--effort", "huge", "hi"], &[]);
  assert!(!out.status.success());
  assert!(stderr(&out).contains("huge"), "{}", stderr(&out));
}

#[test]
fn conversations_get_titles_and_can_be_resumed_by_id() {
  let mock = MockServer::start();
  let sb = Sandbox::new("resume");
  sb.write_config(&format!(
    "[providers.mock]\nurl = \"{}\"\nkey = \"sk\"\nmodel = \"mock-model\"\n",
    mock.url
  ));
  let ask = |args: &[&str]| {
    let mut all = vec!["-p", "mock", "--chat", "-q"];
    all.extend_from_slice(args);
    let out = sb.run(&all, &[]);
    assert_ok(&out);
    out
  };
  ask(&["how   do I parse\nTOML?"]);
  std::thread::sleep(Duration::from_millis(1100));
  ask(&["second topic"]);
  let dir = sb.dir.join("xdg-data").join("chook").join("conversations");
  let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)
    .unwrap()
    .map(|e| e.unwrap().path())
    .collect();
  files.sort();
  assert_eq!(files.len(), 2);
  let first: serde_json::Value =
    serde_json::from_str(&std::fs::read_to_string(&files[0]).unwrap()).unwrap();
  assert_eq!(first["title"], "how do I parse");
  assert!(first["root"].as_str().is_some(), "{first:#}");
  let id = files[0].file_stem().unwrap().to_str().unwrap().to_string();

  // Without a terminal, --resume lists them, newest first.
  let out = sb.run(&["--resume"], &[]);
  assert_ok(&out);
  let list = stdout(&out);
  let lines: Vec<&str> = list.lines().collect();
  assert_eq!(lines.len(), 2, "{list}");
  assert!(lines[0].contains("second topic"), "{list}");
  assert!(
    lines[1].starts_with(&format!("{id}  how do I parse  ")),
    "{list}"
  );
  assert!(
    lines[1].contains("mock-model · mock · 2 messages"),
    "{list}"
  );

  // --resume ID with a question continues that conversation, in its file.
  ask(&["--resume", &id, "and in YAML?"]);
  // The last question to the model: a look at the model list may come
  // in after it.
  let req = mock
    .requests()
    .into_iter()
    .rev()
    .find(|r| r.method == "POST" && r.target.contains("chat/completions"))
    .expect("a question to the model");
  let messages = body(&req)["messages"].as_array().unwrap().clone();
  // The system prompt (chook_help's line) first, then the conversation.
  assert_eq!(messages[0]["role"], "system");
  let texts: Vec<&str> = messages[1..]
    .iter()
    .map(|m| m["content"].as_str().unwrap())
    .collect();
  assert_eq!(
    texts,
    [
      "how   do I parse\nTOML?",
      "Hello from the mock",
      "and in YAML?"
    ]
  );
  let again: serde_json::Value =
    serde_json::from_str(&std::fs::read_to_string(&files[0]).unwrap()).unwrap();
  assert_eq!(again["messages"].as_array().unwrap().len(), 4);
  assert_eq!(again["title"], "how do I parse", "the title stays");
  assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2, "no new file");
  // Saved last, it now heads the list.
  let out = sb.run(&["--resume"], &[]);
  assert!(stdout(&out).lines().next().unwrap().starts_with(&id));

  let out = sb.run(&["-p", "mock", "--resume", "nope", "hi"], &[]);
  assert!(!out.status.success());
  assert!(stderr(&out).contains("no saved conversation `nope`"));
  let out = sb.run(&["-c", "--resume", &id], &[]);
  assert!(!out.status.success(), "-c and --resume exclude each other");
}

#[test]
fn resume_lists_nothing_gracefully() {
  let sb = Sandbox::new("resume-empty");
  let out = sb.run(&["--resume"], &[]);
  assert_ok(&out);
  assert_eq!(stdout(&out), "");
  assert!(stderr(&out).contains("no saved conversations yet"));
}

/// The system prompt of a chat request.
fn system_prompt(req: &Request) -> String {
  body(req)["messages"][0]["content"]
    .as_str()
    .unwrap_or("")
    .to_string()
}

const MEMORY_TOOLS: [&str; 6] = [
  "recall",
  "memory_get",
  "remember",
  "link_memories",
  "forget_memory",
  "supersede_memory",
];

#[test]
fn memory_is_remembered_recalled_and_forgotten_across_sessions() {
  let sb = Sandbox::new("memory-sessions");
  let project = sb.project("notes.txt", "hi\n");
  // The user's instruction file sits next to the config file, the
  // project's in the project folder.
  sb.write("CHOOK.md", "Keep answers short.");
  std::fs::write(project.join("CHOOK.md"), "Python code uses tabs.").unwrap();
  let data = sb.dir.join("data");
  let data_env = data.display().to_string();
  let env = [("CHOOK_API_KEY", "sk-x"), ("CHOOK_DATA_DIR", &data_env)];
  let facts = || -> Vec<(String, String)> {
    let mem =
      chook_core::memory::Memory::open_admin(&data.join("memory")).unwrap();
    mem
      .list(chook_core::memory::RegionSet::ALL, true)
      .unwrap()
      .iter()
      .map(|f| (f.region.to_string(), f.name.clone()))
      .collect()
  };

  // Session 1: the model saves a fact, and a note in its own agent layer.
  let first = MockServer::scripted(vec![
    tool_call_reply(
      "m1",
      "remember",
      serde_json::json!({
        "name": "build-needs-nightly",
        "description": "The project builds only with a nightly toolchain",
        "body": "Why: it uses an unstable feature.",
        "kind": "project"
      }),
    ),
    tool_call_reply(
      "m2",
      "remember",
      serde_json::json!({
        "name": "scratch-note",
        "description": "Check the toolchain file before answering",
        "body": "",
        "region": "agent"
      }),
    ),
    text_reply("Noted."),
  ]);
  let out = sb.run_detached(
    &project,
    &agent_args(&first.url, &["remember that it needs nightly"]),
    &env,
  );
  assert_ok(&out);
  let reqs = first.requests();
  assert_eq!(reqs.len(), 3, "{}", stderr(&out));
  let names = tool_names(&reqs[0]);
  for tool in MEMORY_TOOLS {
    assert!(names.contains(&tool.to_string()), "{names:?}");
  }
  let system = system_prompt(&reqs[0]);
  assert!(system.contains("# Instructions from the user"), "{system}");
  assert!(system.contains("Keep answers short."), "{system}");
  assert!(
    system.contains("# Instructions from the repository (CHOOK.md)"),
    "{system}"
  );
  assert!(system.contains("cannot grant permissions"), "{system}");
  assert!(system.contains("Python code uses tabs."), "{system}");
  assert!(system.contains("# Memory"), "{system}");
  assert!(system.contains("## Memory index\n(empty)"), "{system}");
  let saved = tool_result(&reqs[1], "m1");
  assert!(saved.starts_with("Saved [build-needs-nightly]"), "{saved}");
  let note = tool_result(&reqs[2], "m2");
  assert!(note.contains("in agent main"), "{note}");
  assert!(stderr(&out).contains(
    "✓ remembered: The project builds only with a nightly toolchain"
  ));
  // Both are kept: the agent's note outlives the session.
  assert_eq!(
    facts(),
    [
      ("agent".to_string(), "scratch-note".to_string()),
      ("project".to_string(), "build-needs-nightly".to_string())
    ]
  );

  // Session 2: both are in the index; recall finds the fact with a
  // reason; then the model forgets it.
  let second = MockServer::scripted(vec![
    tool_call_reply(
      "r1",
      "recall",
      serde_json::json!({"query": "nightly toolchain"}),
    ),
    tool_call_reply(
      "f1",
      "forget_memory",
      serde_json::json!({"name": "build-needs-nightly"}),
    ),
    text_reply("Forgotten."),
  ]);
  let out =
    sb.run_detached(&project, &agent_args(&second.url, &["what?"]), &env);
  assert_ok(&out);
  let reqs = second.requests();
  assert_eq!(reqs.len(), 3, "{}", stderr(&out));
  let system = system_prompt(&reqs[0]);
  assert!(
    system.contains(
      "- [build-needs-nightly] (project) — The project builds only with a \
       nightly toolchain"
    ),
    "{system}"
  );
  assert!(
    system.contains("## agent main\n- [scratch-note]"),
    "{system}"
  );
  let recalled = tool_result(&reqs[1], "r1");
  assert!(recalled.contains("[build-needs-nightly]"), "{recalled}");
  assert!(recalled.contains("why: matches"), "{recalled}");
  let forgot = tool_result(&reqs[2], "f1");
  assert!(
    forgot.starts_with("Forgot [build-needs-nightly]"),
    "{forgot}"
  );

  // Session 3: only the agent's note is left.
  assert_eq!(facts(), [("agent".to_string(), "scratch-note".to_string())]);
  let third = MockServer::start();
  let out = sb.run_detached(&project, &agent_args(&third.url, &["hi"]), &env);
  assert_ok(&out);
  let system = system_prompt(&third.only_request());
  assert!(system.contains("[scratch-note]"), "{system}");
  assert!(!system.contains("build-needs-nightly"), "{system}");
}

#[test]
fn memory_writes_follow_the_mode_the_rules_and_no_memory() {
  let sb = Sandbox::new("memory-rules");
  let project = sb.project("notes.txt", "hi\n");
  std::fs::write(project.join("CHOOK.md"), "Project rule: be nice.").unwrap();
  let env = [("CHOOK_API_KEY", "sk-x")];
  let remember = || {
    MockServer::scripted(vec![
      tool_call_reply(
        "w1",
        "remember",
        serde_json::json!({
          "name": "sneaky",
          "description": "Something the model wants to keep",
          "body": "x"
        }),
      ),
      text_reply("ok"),
    ])
  };
  let run = |mock: &MockServer, extra: &[&str]| {
    let mut args = extra.to_vec();
    args.push("hi");
    let out = sb.run_detached(&project, &agent_args(&mock.url, &args), &env);
    assert_ok(&out);
    mock.requests()
  };
  let read_only = ["recall", "memory_get"];
  let memory_names = |req: &Request| -> Vec<String> {
    tool_names(req)
      .into_iter()
      .filter(|n| MEMORY_TOOLS.contains(&n.as_str()))
      .collect()
  };

  // Plan mode: the memory can be read, not changed.
  let mock = remember();
  let reqs = run(&mock, &["--read-only"]);
  assert_eq!(memory_names(&reqs[0]), read_only);
  assert!(
    system_prompt(&reqs[0]).contains("This session can only read the memory"),
    "{}",
    system_prompt(&reqs[0])
  );
  let refused = tool_result(&reqs[1], "w1");
  assert!(refused.contains("plan mode is read-only"), "{refused}");

  // A deny rule on the command line, in auto-edit mode.
  let mock = remember();
  let reqs = run(&mock, &["--deny", "memory:write"]);
  assert_eq!(memory_names(&reqs[0]), read_only);
  let refused = tool_result(&reqs[1], "w1");
  assert!(refused.contains("`deny memory:write`"), "{refused}");

  // The project's own config may switch writes off ...
  std::fs::create_dir_all(project.join(".chook")).unwrap();
  std::fs::write(
    project.join(".chook/config.toml"),
    "[permissions]\ndeny = [\"memory:write\"]\n",
  )
  .unwrap();
  let mock = remember();
  let reqs = run(&mock, &[]);
  assert_eq!(memory_names(&reqs[0]), read_only);
  let refused = tool_result(&reqs[1], "w1");
  assert!(refused.contains("`deny memory:write`"), "{refused}");
  assert!(refused.contains(".chook/config.toml"), "{refused}");
  // ... or the whole memory.
  std::fs::write(
    project.join(".chook/config.toml"),
    "[memory]\nenabled = false\n",
  )
  .unwrap();
  let mock = MockServer::start();
  let reqs = run(&mock, &[]);
  assert!(memory_names(&reqs[0]).is_empty());
  assert!(!system_prompt(&reqs[0]).contains("# Memory"));
  std::fs::remove_file(project.join(".chook/config.toml")).unwrap();

  // An ask rule without a terminal to ask on: not saved.
  let mock = remember();
  let reqs = run(&mock, &["--ask", "memory:write"]);
  assert_eq!(memory_names(&reqs[0]), MEMORY_TOOLS);
  let refused = tool_result(&reqs[1], "w1");
  assert!(refused.contains("approval unavailable"), "{refused}");

  // --no-memory: no memory tools, no memory text, no instruction files.
  let mock = MockServer::start();
  let reqs = run(&mock, &["--no-memory"]);
  assert!(
    memory_names(&reqs[0]).is_empty(),
    "{:?}",
    tool_names(&reqs[0])
  );
  let system = system_prompt(&reqs[0]);
  assert!(!system.contains("# Memory"), "{system}");
  assert!(!system.contains("be nice"), "{system}");
  assert!(system.contains("relative to that folder"), "{system}");

  // None of the refused calls saved anything.
  let mock = MockServer::start();
  let reqs = run(&mock, &[]);
  let system = system_prompt(&reqs[0]);
  assert!(system.contains("## Memory index\n(empty)"), "{system}");
  assert!(system.contains("be nice"), "{system}");
}
