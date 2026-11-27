//! The helper supervisor as the parent sees it: the real binary started as
//! `chook __supervisor` against temporary git repositories, spoken to with
//! JSON lines over its stdin and stdout.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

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

struct Fixture {
  tmp: tempfile::TempDir,
  root: PathBuf,
  workspaces: PathBuf,
}

fn fixture() -> Fixture {
  let tmp = tempfile::tempdir().unwrap();
  let root = tmp.path().join("demo");
  std::fs::create_dir(&root).unwrap();
  tgit(&root, &["init", "-q", "-b", "main"]);
  tgit(&root, &["config", "user.name", "Test Person"]);
  tgit(&root, &["config", "user.email", "test@example.com"]);
  tgit(&root, &["config", "commit.gpgsign", "false"]);
  std::fs::write(root.join("a.txt"), "a\n").unwrap();
  tgit(&root, &["add", "-A"]);
  tgit(&root, &["commit", "-q", "-m", "initial"]);
  let root = std::fs::canonicalize(root).unwrap();
  let workspaces = tmp.path().join("ws");
  Fixture {
    tmp,
    root,
    workspaces,
  }
}

struct Supervisor {
  child: Child,
  stdin: Option<ChildStdin>,
  stdout: BufReader<ChildStdout>,
}

impl Supervisor {
  /// Starts the supervisor with a clean environment (no global git
  /// configuration, no keys) and sends `setup`.
  fn start(f: &Fixture, setup: Value) -> (Supervisor, Value) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chook"));
    cmd
      .arg("__supervisor")
      .env_clear()
      .stdin(Stdio::piped())
      .stdout(Stdio::piped())
      .stderr(Stdio::inherit());
    for var in ["PATH", "SYSTEMROOT", "WINDIR", "TEMP", "TMP"] {
      if let Some(v) = std::env::var_os(var) {
        cmd.env(var, v);
      }
    }
    cmd
      .env("HOME", f.tmp.path())
      .env("XDG_CONFIG_HOME", f.tmp.path().join("cfg"))
      .env("XDG_DATA_HOME", f.tmp.path().join("data"))
      .env("CHOOK_CONFIG", f.tmp.path().join("config.toml"))
      .env("CHOOK_API_KEY", "sk-test");
    let mut child = cmd.spawn().expect("start the supervisor");
    let stdin = child.stdin.take();
    let stdout = BufReader::new(child.stdout.take().unwrap());
    let mut sup = Supervisor {
      child,
      stdin,
      stdout,
    };
    let ready = sup.send(&setup);
    (sup, ready)
  }

  fn send(&mut self, request: &Value) -> Value {
    self.send_line(&request.to_string())
  }

  fn send_line(&mut self, line: &str) -> Value {
    let stdin = self.stdin.as_mut().unwrap();
    writeln!(stdin, "{line}").unwrap();
    stdin.flush().unwrap();
    let mut answer = String::new();
    self.stdout.read_line(&mut answer).unwrap();
    serde_json::from_str(&answer)
      .unwrap_or_else(|e| panic!("bad answer {answer:?}: {e}"))
  }

  fn status(&mut self) -> Vec<Value> {
    let reply = self.send(&json!({"op": "status"}));
    assert_eq!(reply["type"], "status", "{reply}");
    reply["workspaces"].as_array().unwrap().clone()
  }

  /// Closes stdin and waits for the process to end.
  fn close(mut self) -> std::process::ExitStatus {
    self.stdin = None;
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
      if let Some(status) = self.child.try_wait().unwrap() {
        return status;
      }
      assert!(Instant::now() < deadline, "the supervisor did not exit");
      std::thread::sleep(Duration::from_millis(50));
    }
  }
}

fn setup(f: &Fixture, url: &str, max_agents: usize, timeout: u64) -> Value {
  json!({
    "root": f.root,
    "workspaces_dir": f.workspaces,
    "max_agents": max_agents,
    "timeout_secs": timeout,
    "provider": null,
    "url": url,
    "default_model": "mock-model",
  })
}

fn error_of(reply: &Value) -> String {
  assert_eq!(reply["type"], "error", "{reply}");
  reply["message"].as_str().unwrap().to_string()
}

#[test]
fn protocol_round_trip() {
  let f = fixture();
  let (mut sup, ready) =
    Supervisor::start(&f, setup(&f, "http://127.0.0.1:9/v1", 2, 60));
  assert_eq!(ready["type"], "ready", "{ready}");
  let expected = if cfg!(target_os = "linux") {
    "landlock"
  } else {
    "none"
  };
  assert_eq!(ready["confinement"], expected);
  assert!(ready["git"].as_str().unwrap().starts_with("git version"));

  let created = sup.send(&json!({
    "op": "create_workspace", "task": "Fix the docs", "name_hint": "docs"
  }));
  assert_eq!(created["type"], "created", "{created}");
  assert_eq!(created["workspace"], "demo-docs");
  assert_eq!(created["branch"], "demo-docs");
  assert_eq!(created["base_branch"], "main");
  assert_eq!(
    created["base_commit"],
    tgit(&f.root, &["rev-parse", "HEAD"])
  );
  let clone = f.workspaces.join("demo-docs").join("demo");
  assert!(clone.join("a.txt").is_file());
  assert!(f.workspaces.join("demo-docs/workspace.json").is_file());

  // A hint that tries to climb out becomes a plain name.
  let sneaky = sup.send(&json!({
    "op": "create_workspace", "task": "x", "name_hint": "../../etc/passwd"
  }));
  assert_eq!(sneaky["workspace"], "demo-etc-passwd", "{sneaky}");

  let all = sup.status();
  assert_eq!(all.len(), 2);
  assert_eq!(all[0]["name"], "demo-docs");
  assert_eq!(all[0]["state"], "created");
  assert_eq!(all[0]["task"], "Fix the docs");

  let diff = sup.send(&json!({"op": "diff", "workspace": "demo-docs"}));
  assert_eq!(diff["type"], "diff", "{diff}");
  assert_eq!(diff["files"], json!([]));
  assert_eq!(diff["into"], "main");
  let err =
    error_of(&sup.send(&json!({"op": "merge", "workspace": "demo-docs"})));
  assert!(err.contains("no changes"), "{err}");

  // Names and models are checked before anything happens.
  for bad in ["../demo", "/etc", "-rf", "demo-docs/../x"] {
    for op in ["diff", "merge", "delete", "status"] {
      let err = error_of(&sup.send(&json!({"op": op, "workspace": bad})));
      assert!(
        err.contains("not a valid workspace name"),
        "{op} {bad}: {err}"
      );
    }
  }
  let err = error_of(&sup.send(&json!({
    "op": "start_agent", "workspace": "demo-docs", "task": "t",
    "model": "--no-lockdown"
  })));
  assert!(err.contains("not a valid model name"), "{err}");
  let err = error_of(&sup.send(&json!({
    "op": "start_agent", "workspace": "nope", "task": "t"
  })));
  assert!(err.contains("no workspace named `nope`"), "{err}");

  // There is nothing beyond the fixed set of requests.
  for line in [
    r#"{"op":"run","command":"touch /tmp/pwned"}"#,
    r#"{"op":"exec"}"#,
    "rm -rf /",
  ] {
    let err = error_of(&sup.send_line(line));
    assert!(err.contains("unknown request"), "{line}: {err}");
  }

  let deleted = sup.send(&json!({"op": "delete", "workspace": "demo-docs"}));
  assert_eq!(deleted["type"], "deleted", "{deleted}");
  assert!(!f.workspaces.join("demo-docs").exists());
  assert_eq!(sup.status().len(), 1);
  assert!(f.root.join("a.txt").is_file(), "the root is untouched");

  // Shutdown is answered, then the process ends.
  let bye = sup.send(&json!({"op": "shutdown"}));
  assert_eq!(bye["type"], "bye");
  assert!(sup.close().success());
}

#[test]
fn supervisor_exits_when_the_parent_goes_away() {
  let f = fixture();
  let (sup, ready) =
    Supervisor::start(&f, setup(&f, "http://127.0.0.1:9/v1", 1, 60));
  assert_eq!(ready["type"], "ready", "{ready}");
  assert!(sup.close().success());
}

#[test]
fn setup_outside_a_repository_is_refused() {
  let f = fixture();
  let plain = f.tmp.path().join("plain");
  std::fs::create_dir(&plain).unwrap();
  let mut s = setup(&f, "http://127.0.0.1:9/v1", 1, 60);
  s["root"] = json!(plain);
  let (sup, reply) = Supervisor::start(&f, s);
  let err = error_of(&reply);
  assert!(err.contains("not a git repository"), "{err}");
  assert!(!sup.close().success());

  // Nor a workspaces folder inside the project.
  let mut s = setup(&f, "http://127.0.0.1:9/v1", 1, 60);
  s["workspaces_dir"] = json!(f.root.join("ws"));
  let (sup, reply) = Supervisor::start(&f, s);
  assert!(error_of(&reply).contains("inside the project"));
  sup.close();
}

/// A provider that accepts connections and never answers.
fn silent_provider() -> (String, TcpListener) {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let url = format!("http://{}/v1", listener.local_addr().unwrap());
  (url, listener)
}

fn wait_for_state(sup: &mut Supervisor, name: &str, state: &str) -> Value {
  let deadline = Instant::now() + Duration::from_secs(30);
  loop {
    let all = sup.status();
    if let Some(w) = all.iter().find(|w| w["name"] == name)
      && w["state"] == state
    {
      return w.clone();
    }
    assert!(
      Instant::now() < deadline,
      "{name} never became {state}: {all:#?}"
    );
    std::thread::sleep(Duration::from_millis(100));
  }
}

#[test]
fn helpers_are_queued_and_stopped_at_the_timeout() {
  let f = fixture();
  let (url, _listener) = silent_provider();
  let (mut sup, ready) = Supervisor::start(&f, setup(&f, &url, 1, 2));
  assert_eq!(ready["type"], "ready", "{ready}");
  let mut names = Vec::new();
  for hint in ["one", "two"] {
    let created = sup.send(&json!({
      "op": "create_workspace", "task": "wait forever", "name_hint": hint
    }));
    names.push(created["workspace"].as_str().unwrap().to_string());
  }
  let first = sup.send(&json!({
    "op": "start_agent", "workspace": names[0], "task": "wait forever"
  }));
  assert_eq!(first["type"], "started", "{first}");
  assert_eq!(first["model"], "mock-model");
  assert_eq!(first["queued"], false);
  let second = sup.send(&json!({
    "op": "start_agent", "workspace": names[1], "task": "wait forever",
    "model": "other-model"
  }));
  assert_eq!(second["queued"], true, "max_agents = 1: {second}");
  wait_for_state(&mut sup, &names[0], "running");
  assert_eq!(
    sup.status().iter().find(|w| w["name"] == names[1]).unwrap()["state"],
    "queued"
  );
  // A running helper can be neither diffed nor deleted.
  let err =
    error_of(&sup.send(&json!({"op": "delete", "workspace": names[0]})));
  assert!(err.contains("still running"), "{err}");
  let err = error_of(&sup.send(&json!({"op": "diff", "workspace": names[0]})));
  assert!(err.contains("still running"), "{err}");
  // Starting the same workspace twice is refused.
  let err = error_of(&sup.send(&json!({
    "op": "start_agent", "workspace": names[0], "task": "again"
  })));
  assert!(err.contains("already had a helper"), "{err}");

  let timed_out = wait_for_state(&mut sup, &names[0], "timeout");
  assert!(
    timed_out["error"]
      .as_str()
      .unwrap()
      .contains("subagent_timeout"),
    "{timed_out}"
  );
  // The queued one gets the slot and runs into the timeout too.
  let second = wait_for_state(&mut sup, &names[1], "timeout");
  assert_eq!(second["model"], "other-model");
  assert_eq!(second["files_changed"], 0);
  // Its log holds the helper's own startup line.
  let log = std::fs::read_to_string(second["log"].as_str().unwrap()).unwrap();
  assert!(log.contains("agent mode · root "), "{log}");
  sup.close();
}

#[test]
fn running_helpers_are_interrupted_when_the_parent_goes_away() {
  let f = fixture();
  let (url, _listener) = silent_provider();
  let (mut sup, _) = Supervisor::start(&f, setup(&f, &url, 2, 600));
  let created = sup.send(&json!({
    "op": "create_workspace", "task": "wait", "name_hint": "w"
  }));
  let name = created["workspace"].as_str().unwrap().to_string();
  sup.send(&json!({"op": "start_agent", "workspace": name, "task": "wait"}));
  wait_for_state(&mut sup, &name, "running");
  let started = Instant::now();
  assert!(sup.close().success());
  assert!(started.elapsed() < Duration::from_secs(15));
  let meta: Value = serde_json::from_str(
    &std::fs::read_to_string(f.workspaces.join(&name).join("workspace.json"))
      .unwrap(),
  )
  .unwrap();
  assert_eq!(meta["state"], "interrupted", "{meta}");
}
