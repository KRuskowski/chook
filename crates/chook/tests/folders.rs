//! Sessions with several folders, end to end: a named project opened by
//! `chook serve -P`, its folders in `initialize` and in the model's
//! paths, `folders/add` and the restart that keeps the conversation; the
//! same restart in the terminal (`/add-dir` under the launcher); and the
//! checks a folder has to pass at the start.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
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

type Seen = Arc<Mutex<Vec<Value>>>;

/// A mock provider: a message with "list" gets a `list_files` call for
/// the top of the project, the tool's result gets "done", anything else
/// "hello".
fn mock_provider() -> (String, Seen) {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let url = format!("http://{}/v1", listener.local_addr().unwrap());
  let seen: Seen = Arc::new(Mutex::new(Vec::new()));
  let log = Arc::clone(&seen);
  thread::spawn(move || {
    for stream in listener.incoming().flatten() {
      let log = Arc::clone(&log);
      thread::spawn(move || answer(stream, &log));
    }
  });
  (url, seen)
}

fn read_request(stream: &mut TcpStream) -> Option<Value> {
  let mut reader = BufReader::new(stream.try_clone().unwrap());
  let mut first = String::new();
  reader.read_line(&mut first).ok()?;
  let mut len = 0;
  loop {
    let mut h = String::new();
    reader.read_line(&mut h).ok()?;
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
  reader.read_exact(&mut body).ok()?;
  if first.starts_with("GET /v1/models") {
    let body = r#"{"object":"list","data":[{"id":"mock-a"}]}"#;
    let _ = write!(
      stream,
      "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
       Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
      body.len()
    );
    return None;
  }
  Some(serde_json::from_slice(&body).unwrap_or_default())
}

fn last(req: &Value) -> Value {
  req["messages"]
    .as_array()
    .and_then(|m| m.last())
    .cloned()
    .unwrap_or_default()
}

fn answer(mut stream: TcpStream, log: &Mutex<Vec<Value>>) {
  let Some(req) = read_request(&mut stream) else {
    return;
  };
  log.lock().unwrap().push(req.clone());
  let last = last(&req);
  let delta = if last["role"] == "tool" {
    json!({"content": "done"})
  } else if last["content"].as_str().is_some_and(|c| c.contains("list")) {
    json!({"tool_calls": [{
      "index": 0, "id": "call_1", "type": "function",
      "function": {"name": "list_files", "arguments": "{}"}
    }]})
  } else {
    json!({"content": "hello"})
  };
  let chunk = json!({"choices": [{"index": 0, "delta": delta}]});
  let _ = write!(
    stream,
    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
     Connection: close\r\n\r\ndata: {chunk}\n\n\
     data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":3,\
     \"completion_tokens\":4}}}}\n\ndata: [DONE]\n\n"
  );
}

/// The tool results the provider was sent, in order.
fn tool_results(seen: &Seen) -> Vec<String> {
  seen
    .lock()
    .unwrap()
    .iter()
    .map(last)
    .filter(|m| m["role"] == "tool")
    .map(|m| m["content"].as_str().unwrap_or("").to_string())
    .collect()
}

/// A home folder with chook's config and a project `stack`: `api`
/// (read-write) and `notes` (read-only); `docs` is a third folder.
struct Home {
  dir: PathBuf,
}

impl Home {
  fn new(name: &str) -> Home {
    let dir = std::env::temp_dir()
      .join(format!("chook-folders-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    for d in [
      "home/api/src",
      "home/notes",
      "home/docs",
      "home/cfg/projects",
    ] {
      std::fs::create_dir_all(dir.join(d)).unwrap();
    }
    let dir = std::fs::canonicalize(&dir).unwrap();
    std::fs::write(dir.join("home/api/src/main.rs"), "fn main() {}\n").unwrap();
    std::fs::write(dir.join("home/notes/todo.md"), "- ship\n").unwrap();
    std::fs::write(dir.join("home/cfg/config.toml"), "").unwrap();
    let project = format!(
      "folders = [\n  {{ path = \"{}\", name = \"api\" }},\n  {{ path = \
       \"{}\", access = \"read\" }},\n]\n",
      dir.join("home/api").display(),
      dir.join("home/notes").display()
    )
    .replace('\\', "/");
    std::fs::write(dir.join("home/cfg/projects/stack.toml"), project).unwrap();
    Home { dir }
  }

  fn home(&self) -> PathBuf {
    self.dir.join("home")
  }

  /// `chook` with this home folder and nothing else of the user's.
  fn command(&self, url: &str) -> Command {
    let home = self.home();
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chook"));
    // Tests never download the local model.
    cmd
      .env_clear()
      .env("CHOOK_NO_MODEL_DOWNLOAD", "1")
      .current_dir(home.join("api"));
    for var in ["PATH", "SYSTEMROOT", "WINDIR", "TEMP", "TMP"] {
      if let Some(v) = std::env::var_os(var) {
        cmd.env(var, v);
      }
    }
    cmd
      .env("HOME", &home)
      .env("USERPROFILE", &home)
      .env("APPDATA", home.join("appdata"))
      .env("XDG_CONFIG_HOME", home.join("xdg-config"))
      .env("XDG_DATA_HOME", home.join("xdg-data"))
      .env("CHOOK_CONFIG", home.join("cfg/config.toml"))
      .env("CHOOK_DATA_DIR", home.join("data"))
      .env("CHOOK_API_KEY", "sk-test")
      .env("CHOOK_ANIMATIONS", "off")
      .env("NO_COLOR", "1")
      .env("CHOOK_URL", url);
    cmd
  }
}

impl Drop for Home {
  fn drop(&mut self) {
    let _ = std::fs::remove_dir_all(&self.dir);
  }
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
  fn start(mut cmd: Command) -> Server {
    cmd
      .stdin(Stdio::piped())
      .stdout(Stdio::piped())
      .stderr(Stdio::null());
    let mut child = cmd.spawn().expect("start chook serve");
    let stdout = child.stdout.take().unwrap();
    let (tx, rx) = channel();
    thread::spawn(move || {
      for line in BufReader::new(stdout).lines() {
        let Ok(line) = line else { break };
        let Ok(value) = serde_json::from_str::<Value>(&line) else {
          panic!("not one JSON message: {line:?}");
        };
        if tx.send(value).is_err() {
          break;
        }
      }
    });
    Server {
      stdin: child.stdin.take(),
      child,
      lines: rx,
      backlog: Default::default(),
      next_id: 1,
    }
  }

  fn call(&mut self, method: &str, params: Value) -> Value {
    let id = self.next_id;
    self.next_id += 1;
    let msg = json!({"jsonrpc": "2.0", "id": id, "method": method,
                     "params": params});
    let stdin = self.stdin.as_mut().unwrap();
    writeln!(stdin, "{msg}").unwrap();
    stdin.flush().unwrap();
    let mut passed: Vec<Value> = self.backlog.get_mut().drain(..).collect();
    let deadline = Instant::now() + LIMIT;
    let reply = loop {
      assert!(Instant::now() < deadline, "no response to {method}");
      let msg = match self.lines.recv_timeout(LIMIT) {
        Ok(v) => v,
        Err(RecvTimeoutError::Timeout) => panic!("no message for {LIMIT:?}"),
        Err(RecvTimeoutError::Disconnected) => panic!("chook serve stopped"),
      };
      if msg["id"] == id {
        break msg;
      }
      passed.push(msg);
    };
    self.backlog.get_mut().extend(passed);
    reply
  }

  /// Sends a message and waits for the end of its turn.
  fn turn(&mut self, text: &str) {
    let r = self.call("turn/send", json!({"text": text}));
    assert!(r["error"].is_null(), "{r}");
    let deadline = Instant::now() + LIMIT;
    loop {
      assert!(Instant::now() < deadline, "no turn_finished");
      let queued = self.backlog.get_mut().pop_front();
      let msg = queued
        .unwrap_or_else(|| self.lines.recv_timeout(LIMIT).expect("an event"));
      if msg["params"]["type"] == "turn_finished" {
        assert!(msg["params"]["error"].is_null(), "{msg}");
        return;
      }
    }
  }

  fn stop(mut self) {
    let r = self.call("shutdown", json!({}));
    assert!(r["error"].is_null(), "{r}");
    let _ = self.child.wait();
  }
}

impl Drop for Server {
  fn drop(&mut self) {
    if matches!(self.child.try_wait(), Ok(None)) {
      let _ = self.child.kill();
      let _ = self.child.wait();
    }
  }
}

fn names(folders: &Value) -> Vec<String> {
  folders
    .as_array()
    .unwrap()
    .iter()
    .map(|f| {
      let rw = if f["writable"] == true { "rw" } else { "ro" };
      format!("{} {rw}", f["name"].as_str().unwrap())
    })
    .collect()
}

#[test]
fn a_project_restarts_with_one_more_folder_in_the_same_conversation() {
  let (url, seen) = mock_provider();
  let home = Home::new("serve");
  let serve_cmd = |restart: Option<&str>| {
    let mut cmd = home.command(&url);
    cmd.args(["serve", "--stdio", "-m", "mock-a", "-P", "stack"]);
    if let Some(r) = restart {
      cmd.env("CHOOK_RESTART", r);
    }
    cmd
  };
  let mut server = Server::start(serve_cmd(None));
  let init = server.call(
    "initialize",
    json!({"protocol_version": 1, "list_models": false}),
  );
  let result = &init["result"];
  assert_eq!(result["status"]["project"], "stack", "{init}");
  assert_eq!(names(&result["status"]["folders"]), ["api rw", "notes ro"]);
  assert_eq!(names(&result["sandbox"]["folders"]), ["api rw", "notes ro"]);
  assert!(
    result["sandbox"]["status_line"]
      .as_str()
      .unwrap()
      .contains("project stack · folders: api (rw) · notes (ro)"),
    "{init}"
  );

  // The model sees the folders by name.
  server.turn("list the files");
  assert_eq!(
    tool_results(&seen),
    ["api/\nnotes/\n[Read-only folders (no changes possible): notes]"]
  );
  let system = seen.lock().unwrap()[0]["messages"][0]["content"]
    .as_str()
    .unwrap()
    .to_string();
  assert!(system.contains("the project `stack`"), "{system}");
  assert!(system.contains("`notes` (read only"), "{system}");

  // A relative path or a busy engine is refused; nothing changes.
  let bad = server.call("folders/add", json!({"path": "docs"}));
  assert!(
    bad["error"]["message"]
      .as_str()
      .unwrap()
      .contains("absolute")
  );
  // The user switched this session to ask: the restart keeps it.
  let set = server.call("mode/set", json!({"mode": "ask"}));
  assert!(set["error"].is_null(), "{set}");
  let docs = home.home().join("docs");
  let changed =
    server.call("folders/add", json!({"path": docs, "read_only": true}));
  let changed = &changed["result"];
  assert_eq!(
    names(&changed["folders"]),
    ["api rw", "notes ro", "docs ro"],
    "{changed}"
  );
  let status = server.call("status", json!({}));
  let conversation = status["result"]["conversation"].clone();
  assert!(conversation.is_string(), "{status}");
  assert_eq!(changed["conversation"], conversation);
  assert_eq!(names(&status["result"]["folders"]), ["api rw", "notes ro"]);
  let restart = changed["restart"].as_str().unwrap().to_string();
  server.stop();

  // The client starts chook again with the restart: same conversation,
  // one folder more.
  let mut server = Server::start(serve_cmd(Some(&restart)));
  let init = server.call(
    "initialize",
    json!({"protocol_version": 1, "list_models": false}),
  );
  let status = &init["result"]["status"];
  assert_eq!(status["conversation"], conversation, "{init}");
  assert_eq!(status["mode"], "ask", "the mode was lost: {init}");
  assert_eq!(names(&status["folders"]), ["api rw", "notes ro", "docs ro"]);
  let history = server.call("session/history", json!({}));
  let messages = history["result"]["messages"].as_array().unwrap().len();
  assert!(messages >= 3, "{history}");
  server.turn("list again");
  let results = tool_results(&seen);
  assert_eq!(
    results[1],
    "api/\nnotes/\ndocs/\n[Read-only folders (no changes possible): notes, \
     docs]"
  );
  // The earlier turn went along: the conversation goes on.
  let last_request = seen.lock().unwrap().last().unwrap().clone();
  let sent = last_request["messages"].to_string();
  assert!(sent.contains("list the files"), "{sent}");
  // A file attached by its path in the model's terms: `notes/...`.
  let r = server.call(
    "turn/send",
    json!({"text": "see this", "attachments": [{"path": "notes/todo.md"}]}),
  );
  assert!(r["error"].is_null(), "{r}");
  let deadline = Instant::now() + LIMIT;
  loop {
    assert!(Instant::now() < deadline, "no turn_finished");
    let msg = server.lines.recv_timeout(LIMIT).expect("an event");
    if msg["params"]["type"] == "turn_finished" {
      break;
    }
  }
  let sent = seen.lock().unwrap().last().unwrap()["messages"].to_string();
  assert!(sent.contains("- ship"), "{sent}");
  let outside = server.call(
    "turn/send",
    json!({"text": "x", "attachments": [{"path": "api/../../cfg/config.toml"}]}),
  );
  assert!(outside["error"].is_object(), "{outside}");
  // And a folder can go again; the last one cannot.
  let gone = server.call("folders/remove", json!({"name": "docs"}));
  assert_eq!(names(&gone["result"]["folders"]), ["api rw", "notes ro"]);
  let nope = server.call("folders/remove", json!({"name": "nope"}));
  assert!(nope["error"]["message"].as_str().unwrap().contains("api"));
  server.stop();
}

#[test]
fn folders_that_may_not_be_used_stop_the_start() {
  let (url, _) = mock_provider();
  let home = Home::new("checks");
  for (args, why) in [
    (vec!["--add-dir", "/"], "whole file system"),
    (vec!["--add-dir", "../nope"], "cannot be used"),
    (vec!["-P", "nope"], "there is no project `nope`"),
  ] {
    let mut cmd = home.command(&url);
    cmd.args(["serve", "--stdio", "-m", "mock-a"]).args(&args);
    let out = cmd.stdin(Stdio::null()).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success(), "{args:?}");
    assert!(err.contains(why), "{args:?}: {err}");
  }
  let mut cmd = home.command(&url);
  cmd
    .args(["serve", "--stdio", "-m", "mock-a"])
    .arg("--add-dir")
    .arg(home.home().join("cfg"));
  let out = cmd.stdin(Stdio::null()).output().unwrap();
  let err = String::from_utf8_lossy(&out.stderr);
  assert!(err.contains("chook's own config"), "{err}");
}

impl Server {
  /// Waits for the event of `kind`, also among those read already.
  fn event(&mut self, kind: &str) -> Value {
    let backlog = self.backlog.get_mut();
    if let Some(i) = backlog.iter().position(|m| m["params"]["type"] == kind) {
      return backlog.remove(i).unwrap();
    }
    let deadline = Instant::now() + LIMIT;
    loop {
      assert!(Instant::now() < deadline, "no {kind}");
      let msg = self.lines.recv_timeout(LIMIT).expect("an event");
      if msg["params"]["type"] == kind {
        return msg;
      }
    }
  }
}

/// A folder inside the session's, given at the start or added later:
/// there already, a note and no restart; a folder around the one chook
/// started in is refused with how to start there; and a restart whose
/// folders went meanwhile goes on with the command line's, saying why.
#[test]
fn folders_inside_the_session_folders_are_there_already() {
  let (url, _) = mock_provider();
  let home = Home::new("inside");
  let api = home.home().join("api");
  let mut cmd = home.command(&url);
  cmd.args(["serve", "--stdio", "-m", "mock-a", "--add-dir", "src"]);
  let mut server = Server::start(cmd);
  let init = server.call(
    "initialize",
    json!({"protocol_version": 1, "list_models": false}),
  );
  assert_eq!(names(&init["result"]["status"]["folders"]), ["api rw"]);
  let started = server.event("session_started");
  let notes = started["params"]["notes"].to_string();
  assert!(notes.contains("is already inside"), "{started}");
  // Added in the chat: the same, as a note, and no restart.
  let src = api.join("src");
  let r = server.call("folders/add", json!({"path": src}));
  let r = &r["result"];
  assert_eq!(r["unchanged"], true, "{r}");
  assert_eq!(names(&r["folders"]), ["api rw"]);
  let text = r["notices"][0]["text"].as_str().unwrap();
  assert!(
    text.contains("already inside") && text.contains("`api`"),
    "{r}"
  );
  // Around the folder chook started in.
  let r = server.call("folders/add", json!({"path": home.home()}));
  let e = r["error"]["message"].as_str().unwrap_or_default();
  assert!(e.contains("home folder") || e.contains("--root"), "{r}");
  let outer = home.home().join("outer");
  std::fs::create_dir_all(&outer).unwrap();
  // A folder that is not there, at once rather than at the restart.
  let r = server.call("folders/add", json!({"path": outer.join("nope")}));
  if !cfg!(windows) {
    let e = r["error"]["message"].as_str().unwrap_or_default();
    assert!(e.contains("cannot be used"), "{r}");
  }
  server.stop();

  // A restart whose folder went meanwhile.
  let restart = json!({
    "resume": null,
    "folders": {"project": null, "list": [
      {"name": "api", "path": api, "access": "write"},
      {"name": "gone", "path": outer.join("gone"), "access": "read"}]},
  })
  .to_string();
  let mut cmd = home.command(&url);
  cmd
    .args(["serve", "--stdio", "-m", "mock-a"])
    .env("CHOOK_RESTART", restart);
  let mut server = Server::start(cmd);
  let init = server.call(
    "initialize",
    json!({"protocol_version": 1, "list_models": false}),
  );
  assert_eq!(names(&init["result"]["status"]["folders"]), ["api rw"]);
  let started = server.event("session_started");
  let notes = started["params"]["notes"].to_string();
  assert!(
    notes.contains("cannot be used") && notes.contains("command line"),
    "{started}"
  );
  server.stop();
}

#[test]
fn projects_are_made_and_listed_from_the_command_line() {
  let (url, _) = mock_provider();
  let home = Home::new("cli");
  let run = |args: &[&str]| {
    let out = home.command(&url).args(args).output().unwrap();
    (
      out.status.success(),
      String::from_utf8_lossy(&out.stdout).to_string()
        + &String::from_utf8_lossy(&out.stderr),
    )
  };
  let api = home.home().join("api");
  let docs = home.home().join("docs");
  let (ok, out) = run(&[
    "project",
    "new",
    "site",
    &api.to_string_lossy(),
    &docs.to_string_lossy(),
  ]);
  assert!(ok, "{out}");
  assert!(out.contains("chook -P site"), "{out}");
  let (ok, out) = run(&[
    "project",
    "add",
    "site",
    &home.home().join("notes").to_string_lossy(),
    "--read-only",
  ]);
  assert!(ok, "{out}");
  assert!(out.contains("notes  ro"), "{out}");
  let (ok, out) = run(&["project", "rm", "site", "docs"]);
  assert!(ok, "{out}");
  let (ok, out) = run(&["project", "list", "--json"]);
  assert!(ok, "{out}");
  let list: Value = serde_json::from_str(&out).unwrap();
  let site = list
    .as_array()
    .unwrap()
    .iter()
    .find(|p| p["name"] == "site")
    .unwrap();
  assert_eq!(names(&site["folders"]), ["api rw", "notes ro"]);
  let (ok, out) = run(&["project", "add", "site", "/"]);
  assert!(!ok && out.contains("whole file system"), "{out}");
}

/// The terminal session under its launcher: `/add-dir` starts it again
/// with the folder, in the same conversation. Lines go through a socket
/// (no terminal: the plain line mode), one at a time, so that each
/// process reads only its own.
#[cfg(unix)]
#[test]
fn add_dir_in_the_terminal_starts_the_session_again() {
  use std::os::unix::net::UnixStream;
  let (url, seen) = mock_provider();
  let home = Home::new("tui");
  let (mut ours, theirs) = UnixStream::pair().unwrap();
  let mut cmd = home.command(&url);
  cmd
    .args(["-i", "-m", "mock-a", "--mode", "ask"])
    .env("CHOOK_LAUNCHER", "always")
    .stdin(Stdio::from(std::os::fd::OwnedFd::from(theirs)))
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
  let mut child = cmd.spawn().unwrap();
  let stderr = child.stderr.take().unwrap();
  let (tx, rx) = channel::<String>();
  thread::spawn(move || {
    for line in BufReader::new(stderr).lines().map_while(Result::ok) {
      let _ = tx.send(line);
    }
  });
  let wait_for = |what: &str| {
    let deadline = Instant::now() + LIMIT;
    let mut got = Vec::new();
    while Instant::now() < deadline {
      match rx.recv_timeout(Duration::from_millis(200)) {
        Ok(line) => {
          let hit = line.contains(what);
          got.push(line);
          if hit {
            return got;
          }
        }
        Err(RecvTimeoutError::Disconnected) => {
          panic!("chook ended before {what:?}: {got:#?}")
        }
        Err(RecvTimeoutError::Timeout) => {}
      }
    }
    panic!("no {what:?} in {got:#?}");
  };
  let mut requests = |n: usize| {
    let deadline = Instant::now() + LIMIT;
    while seen.lock().unwrap().len() < n {
      assert!(Instant::now() < deadline, "{n} requests");
      if let Ok(Some(status)) = child.try_wait() {
        panic!("chook ended before {n} requests: {status}");
      }
      thread::sleep(Duration::from_millis(50));
    }
  };
  wait_for("one message per line");
  writeln!(ours, "list the files").unwrap();
  requests(2);
  let docs = home.home().join("docs");
  writeln!(ours, "/add-dir --read-only {}", docs.display()).unwrap();
  wait_for("starting again with the folders api (rw) · docs (ro)");
  // The new session says what it has, and goes on in the conversation.
  wait_for("folders: api (rw) · docs (ro)");
  wait_for("one message per line");
  writeln!(ours, "list again").unwrap();
  requests(4);
  drop(ours);
  let status = child.wait().unwrap();
  assert!(status.success(), "{status}");
  let results = tool_results(&seen);
  assert_eq!(results[0], "src/");
  assert_eq!(
    results[1],
    "api/\ndocs/\n[Read-only folders (no changes possible): docs]"
  );
  let sent = seen.lock().unwrap()[2]["messages"].to_string();
  assert!(sent.contains("list the files"), "{sent}");
  // The launcher took its restart file away.
  let left: Vec<_> = std::fs::read_dir(home.home().join("data"))
    .unwrap()
    .flatten()
    .filter(|e| e.file_name().to_string_lossy().starts_with("restart-"))
    .collect();
  assert!(left.is_empty(), "{left:?}");
}

/// `mode/set` with `default`: the session's mode and the one new sessions
/// start in, written to the config file (through the supervisor, as the
/// session is locked); the next session starts in it.
#[test]
fn a_mode_can_become_the_default_of_new_sessions() {
  let (url, _seen) = mock_provider();
  let home = Home::new("mode-default");
  let serve_cmd = || {
    let mut cmd = home.command(&url);
    cmd.args(["serve", "--stdio", "-m", "mock-a"]);
    cmd
  };
  let mut server = Server::start(serve_cmd());
  let init = server.call(
    "initialize",
    json!({"protocol_version": 1, "list_models": false}),
  );
  assert_eq!(init["result"]["status"]["mode"], "auto-edit", "{init}");
  // Only this session.
  let set = server.call("mode/set", json!({"mode": "ask"}));
  assert!(set["error"].is_null(), "{set}");
  let config = home.home().join("cfg/config.toml");
  assert!(!std::fs::read_to_string(&config).unwrap().contains("mode"));
  // And the default.
  let set = server.call("mode/set", json!({"mode": "plan", "default": true}));
  assert!(set["error"].is_null(), "{set}");
  let text = set["result"].to_string();
  assert!(text.contains("new ones"), "{text}");
  let file = std::fs::read_to_string(&config).unwrap();
  assert!(file.contains("mode = \"plan\""), "{file}");
  let status = server.call("status", json!({}));
  assert_eq!(status["result"]["mode"], "plan");
  server.stop();
  let mut server = Server::start(serve_cmd());
  let init = server.call(
    "initialize",
    json!({"protocol_version": 1, "list_models": false}),
  );
  assert_eq!(init["result"]["status"]["mode"], "plan", "{init}");
  server.stop();
}
