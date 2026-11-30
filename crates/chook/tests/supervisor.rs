//! The helper supervisor as the parent sees it: the real binary started as
//! `chook __supervisor` against temporary git repositories, spoken to with
//! JSON lines over its stdin and stdout.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::{Arc, Mutex};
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
    Supervisor::start_with(f, setup, false)
  }

  /// With `detached`, in a new session without a controlling terminal.
  fn start_with(
    f: &Fixture,
    setup: Value,
    detached: bool,
  ) -> (Supervisor, Value) {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chook"));
    #[cfg(unix)]
    if detached {
      use std::os::unix::process::CommandExt;
      // SAFETY: setsid is async-signal-safe and touches no memory.
      unsafe {
        cmd.pre_exec(|| {
          libc::setsid();
          Ok(())
        });
      }
    }
    #[cfg(not(unix))]
    let _ = detached;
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
      .env("CHOOK_API_KEY", "sk-test")
      // No desktop: a screenshot request can never reach a real one.
      .env(
        "DBUS_SESSION_BUS_ADDRESS",
        "unix:path=/nonexistent/chook-bus",
      );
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
    "helpers": {
      "workspaces_dir": f.workspaces,
      "max_agents": max_agents,
      "timeout_secs": timeout,
      "provider": null,
      "url": url,
      "default_model": "mock-model",
    },
    "exec": ["editor"],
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
  } else if cfg!(windows) {
    "appcontainer"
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
  s["helpers"]["workspaces_dir"] = json!(f.root.join("ws"));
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

/// A setup without helpers: the supervisor only starts the editor and
/// writes the user's config and keys.
fn plain_setup(root: &Path, exec: &[&str]) -> Value {
  json!({"root": root, "helpers": null, "exec": exec})
}

#[test]
fn without_helpers_it_works_in_any_folder() {
  let f = fixture();
  let plain = f.tmp.path().join("plain");
  std::fs::create_dir(&plain).unwrap();
  let (mut sup, ready) =
    Supervisor::start(&f, plain_setup(&plain, &["editor"]));
  assert_eq!(ready["type"], "ready", "{ready}");
  assert!(ready["git"].is_null(), "{ready}");
  for op in [
    json!({"op": "status"}),
    json!({"op": "create_workspace", "task": "x"}),
    json!({"op": "merge", "workspace": "plain-x"}),
  ] {
    let err = error_of(&sup.send(&op));
    assert!(err.contains("helper agents are not available"), "{err}");
  }
  // Only programs chook knows may be allowed.
  let (sup2, reply) = Supervisor::start(&f, plain_setup(&plain, &["sh"]));
  assert!(error_of(&reply).contains("cannot start `sh`"));
  sup2.close();
  assert_eq!(sup.send(&json!({"op": "shutdown"}))["type"], "bye");
  assert!(sup.close().success());
}

#[test]
fn add_rule_appends_to_the_user_config_only() {
  let f = fixture();
  let config = f.tmp.path().join("config.toml");
  std::fs::write(
    &config,
    "# My settings.\ntheme = \"ocean\"  # blue\n\n[permissions]\n\
     # careful\ndeny = [\"read:secrets/**\"]\n",
  )
  .unwrap();
  let (mut sup, _) = Supervisor::start(&f, plain_setup(&f.root, &[]));
  let added = sup.send(&json!({
    "op": "add_rule", "class": "edit", "glob": "~/proj/src/main.rs",
    "policy": "allow"
  }));
  assert_eq!(added["type"], "rule_added", "{added}");
  assert_eq!(added["rule"], "allow = [\"edit:~/proj/src/main.rs\"]");
  assert_eq!(added["already"], false);
  // On Windows with abbreviated parts spelled out, as chook names its
  // config file (`TEMP` may be `C:\Users\RUNNER~1\...`).
  assert_eq!(added["file"], json!(chook_core::paths::long(&config)));
  let again = sup.send(&json!({
    "op": "add_rule", "class": "edit", "glob": "~/proj/src/main.rs",
    "policy": "allow"
  }));
  assert_eq!(again["already"], true, "{again}");
  let spawn = sup.send(&json!({
    "op": "add_rule", "class": "spawn", "policy": "ask"
  }));
  assert_eq!(spawn["type"], "rule_added", "{spawn}");
  let text = std::fs::read_to_string(&config).unwrap();
  for kept in ["# My settings.", "theme = \"ocean\"  # blue", "# careful"] {
    assert!(text.contains(kept), "lost {kept:?}:\n{text}");
  }
  assert!(
    text.contains("allow = [\"edit:~/proj/src/main.rs\"]"),
    "{text}"
  );
  assert!(text.contains("ask = [\"spawn\"]"), "{text}");
  assert!(text.contains("deny = [\"read:secrets/**\"]"), "{text}");
  // Nothing else is accepted.
  for (bad, why) in [
    (
      json!({"op": "add_rule", "class": "frob", "policy": "allow"}),
      "not a permission class",
    ),
    (
      json!({"op": "add_rule", "class": "edit", "glob": "../x",
             "policy": "allow"}),
      "`..`",
    ),
    (
      json!({"op": "add_rule", "class": "edit", "glob": "a\nb",
             "policy": "allow"}),
      "control character",
    ),
    (
      json!({"op": "add_rule", "class": "edit", "policy": "maybe"}),
      "unknown policy",
    ),
    (
      json!({"op": "add_rule", "class": "edit", "policy": "allow",
             "file": "/etc/passwd"}),
      "unknown request",
    ),
  ] {
    let err = error_of(&sup.send(&bad));
    assert!(err.contains(why), "{bad}: {err}");
  }
  assert_eq!(
    std::fs::read_to_string(&config).unwrap(),
    text,
    "refused requests changed nothing"
  );
  sup.close();
}

/// Every file below `dir`, relative, sorted.
fn tree(dir: &Path) -> Vec<String> {
  let mut out = Vec::new();
  let mut todo = vec![dir.to_path_buf()];
  while let Some(d) = todo.pop() {
    for e in std::fs::read_dir(&d).unwrap() {
      let path = e.unwrap().path();
      if path.is_dir() && !path.is_symlink() {
        todo.push(path.clone());
      }
      let rel = path.strip_prefix(dir).unwrap();
      out.push(rel.to_string_lossy().replace('\\', "/"));
    }
  }
  out.sort();
  out
}

#[test]
fn instruction_requests_reach_only_the_users_chook_md() {
  let f = fixture();
  // CHOOK_CONFIG is <tmp>/config.toml: the user's file is <tmp>/CHOOK.md.
  let file = f.tmp.path().join("CHOOK.md");
  let (mut sup, _) = Supervisor::start(&f, plain_setup(&f.root, &[]));
  let read = sup.send(&json!({"op": "read_instructions"}));
  assert_eq!(read["type"], "instructions", "{read}");
  assert_eq!(read["file"]["exists"], false);
  assert_eq!(read["file"]["text"], "");
  let empty = read["file"]["revision"].clone();
  let before = tree(f.tmp.path());

  // A path, anywhere in a request, makes it no request at all.
  for bad in [
    json!({"op": "write_instructions", "text": "x", "revision": empty,
           "path": f.root.join("evil.md")}),
    json!({"op": "write_instructions", "text": "x", "revision": empty,
           "file": "../evil.md"}),
    json!({"op": "read_instructions", "path": "/etc/passwd"}),
  ] {
    let err = error_of(&sup.send(&bad));
    assert!(err.contains("unknown request"), "{bad}: {err}");
  }
  // Too long, a NUL, and no revision.
  let long = "x".repeat(32 * 1024 + 1);
  for (bad, why) in [
    (
      json!({"op": "write_instructions", "text": long, "revision": empty}),
      "too long",
    ),
    (
      json!({"op": "write_instructions", "text": "a\0b",
             "revision": empty}),
      "NUL",
    ),
    (
      json!({"op": "write_instructions", "text": "x"}),
      "unknown request",
    ),
  ] {
    let err = error_of(&sup.send(&bad));
    assert!(err.contains(why), "{why}: {err}");
  }
  assert_eq!(tree(f.tmp.path()), before, "refused requests wrote nothing");

  let saved = sup.send(&json!({
    "op": "write_instructions", "text": "Answer in German.\n",
    "revision": empty
  }));
  assert_eq!(saved["type"], "instructions_written", "{saved}");
  assert_eq!(saved["saved"], true);
  assert_eq!(
    std::fs::read_to_string(&file).unwrap(),
    "Answer in German.\n"
  );
  let mut want = before.clone();
  want.push("CHOOK.md".into());
  want.sort();
  assert_eq!(tree(f.tmp.path()), want, "exactly one file was written");

  // Over a stale revision: nothing is written.
  let stale = sup.send(&json!({
    "op": "write_instructions", "text": "Answer in Dutch.\n",
    "revision": empty
  }));
  assert_eq!(stale["saved"], false, "{stale}");
  assert_eq!(stale["file"]["text"], "Answer in German.\n");
  assert_eq!(
    std::fs::read_to_string(&file).unwrap(),
    "Answer in German.\n"
  );

  // A symbolic link in its place is neither read nor written.
  #[cfg(unix)]
  {
    let secret = f.tmp.path().join("secret.txt");
    std::fs::write(&secret, "the key").unwrap();
    std::fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink(&secret, &file).unwrap();
    let read = sup.send(&json!({"op": "read_instructions"}));
    assert_eq!(read["type"], "instructions", "{read}");
    assert!(read["file"]["text"].is_null(), "{read}");
    assert!(
      read["file"]["problem"]
        .as_str()
        .unwrap()
        .contains("symbolic link")
    );
    let err = error_of(&sup.send(&json!({
      "op": "write_instructions", "text": "x",
      "revision": stale["file"]["revision"]
    })));
    assert!(err.contains("symbolic link"), "{err}");
    assert_eq!(std::fs::read_to_string(&secret).unwrap(), "the key");
  }
  sup.close();
}

#[test]
fn save_login_keeps_the_key_and_the_settings() {
  let f = fixture();
  let config = f.tmp.path().join("config.toml");
  std::fs::write(&config, "# Mine.\nkey_store = \"file\"\n").unwrap();
  let (mut sup, _) = Supervisor::start(&f, plain_setup(&f.root, &[]));
  let saved = sup.send(&json!({
    "op": "save_login", "provider": "gw", "url": "https://gw.example/v1",
    "model": "m-1", "key": "sk-kept", "make_default": true
  }));
  assert_eq!(saved["type"], "login_saved", "{saved}");
  let key_file = f.tmp.path().join("keys").join("gw");
  assert_eq!(
    std::fs::read_to_string(&key_file).unwrap().trim(),
    "sk-kept"
  );
  #[cfg(unix)]
  {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::metadata(&key_file).unwrap().permissions().mode();
    assert_eq!(mode & 0o077, 0, "{mode:o}");
  }
  let text = std::fs::read_to_string(&config).unwrap();
  assert!(text.starts_with("# Mine."), "{text}");
  assert!(text.contains("default = \"gw\""), "{text}");
  assert!(text.contains("[providers.gw]"), "{text}");
  assert!(text.contains("url = \"https://gw.example/v1\""), "{text}");
  assert!(text.contains("model = \"m-1\""), "{text}");
  assert!(
    !text.contains("sk-kept"),
    "the key never goes into the config"
  );
  for (bad, why) in [
    (
      json!({"op": "save_login", "provider": "../x", "key": "k"}),
      "bad provider name",
    ),
    (
      json!({"op": "save_login", "provider": "a", "url": "file:///etc",
             "key": "k"}),
      "bad url",
    ),
    (
      json!({"op": "save_login", "provider": "a", "key": "k\nx"}),
      "bad key",
    ),
    (
      json!({"op": "save_login", "provider": "a", "key": "k", "model": "-rf"}),
      "not a valid model name",
    ),
  ] {
    let err = error_of(&sup.send(&bad));
    assert!(err.contains(why), "{bad}: {err}");
  }
  sup.close();
}

#[cfg(unix)]
#[test]
fn the_editor_needs_exec_and_a_terminal() {
  let f = fixture();
  let (mut sup, _) =
    Supervisor::start_with(&f, plain_setup(&f.root, &[]), true);
  let err = error_of(&sup.send(&json!({"op": "run_editor", "text": "x"})));
  assert!(err.contains("switched off ([sandbox] exec)"), "{err}");
  sup.close();
  let (mut sup, _) =
    Supervisor::start_with(&f, plain_setup(&f.root, &["editor"]), true);
  let err = error_of(&sup.send(&json!({"op": "run_editor", "text": "x"})));
  assert!(err.contains("no terminal for the editor"), "{err}");
  sup.close();
}

#[test]
fn screenshots_need_exec_and_a_desktop() {
  let f = fixture();
  let (mut sup, _) = Supervisor::start(&f, plain_setup(&f.root, &["editor"]));
  let err = error_of(&sup.send(&json!({"op": "screenshot", "area": true})));
  assert!(err.contains("screenshots are switched off"), "{err}");
  sup.close();
  // Allowed, but there is no desktop (Linux: no bus, no display; Windows:
  // a remote shell or a service): it says so. On a Windows desktop the
  // user sees (CI runners have one), the request would open the snipping
  // overlay and wait for someone to use it: not checked there.
  let (mut sup, _) =
    Supervisor::start(&f, plain_setup(&f.root, &["screenshot"]));
  if chook_core::capture::has_desktop() && cfg!(windows) {
    println!("screenshot without a desktop: not checked, there is one");
  } else {
    let err = error_of(&sup.send(&json!({"op": "screenshot", "area": true})));
    if cfg!(any(target_os = "linux", windows)) {
      assert!(err.contains("no way to take a screenshot here"), "{err}");
    }
  }
  // Unknown fields make the request invalid.
  let reply = sup.send(&json!({"op": "screenshot", "path": "/tmp/x"}));
  assert_eq!(reply["type"], "error", "{reply}");
  sup.close();
}

#[test]
fn files_from_outside_are_read_only_when_they_are_plain_files() {
  let f = fixture();
  let (mut sup, _) = Supervisor::start(&f, plain_setup(&f.root, &[]));
  let downloads = f.tmp.path().join("Downloads");
  std::fs::create_dir_all(&downloads).unwrap();
  std::fs::write(
    downloads.join("notes.md"),
    "# from outside
",
  )
  .unwrap();
  let reply = sup.send(&json!({"op": "read_file",
                               "path": downloads.join("notes.md")}));
  assert_eq!(reply["type"], "file_read", "{reply}");
  assert_eq!(reply["name"], "notes.md");
  // "# from outside\n" in base64.
  assert_eq!(reply["data"], "IyBmcm9tIG91dHNpZGUK");
  // Not relative, not a folder, not a binary, not a secret.
  let ssh = f.tmp.path().join(".ssh");
  std::fs::create_dir_all(&ssh).unwrap();
  std::fs::write(
    ssh.join("config"),
    "Host x
",
  )
  .unwrap();
  std::fs::write(
    downloads.join(".env"),
    "KEY=1
",
  )
  .unwrap();
  std::fs::write(
    downloads.join("server.key"),
    "k
",
  )
  .unwrap();
  std::fs::write(downloads.join("tool.bin"), b"ELF ").unwrap();
  for (path, why) in [
    (json!("notes.md"), "must be absolute"),
    (json!(downloads), "is not a file"),
    (
      json!(downloads.join("tool.bin")),
      "not an image, a PDF or a text",
    ),
    (json!(ssh.join("config")), "folder of keys or logins"),
    (json!(downloads.join(".env")), "looks like it holds secrets"),
    (
      json!(downloads.join("server.key")),
      "looks like it holds secrets",
    ),
    (json!(f.tmp.path().join("config.toml")), "cannot find"),
  ] {
    let err = error_of(&sup.send(&json!({"op": "read_file", "path": path})));
    assert!(err.contains(why), "{path}: {err}");
  }
  // chook's own config is not handed out either.
  std::fs::write(
    f.tmp.path().join("config.toml"),
    "[x]
",
  )
  .unwrap();
  let err = error_of(&sup.send(&json!({"op": "read_file",
    "path": f.tmp.path().join("config.toml")})));
  assert!(err.contains("one of chook's own files"), "{err}");
  sup.close();
}

/// A provider whose first answer takes a while (so a message can reach
/// the helper during its first turn) and which repeats the last user
/// message in every answer. Records the last user message of each chat
/// request.
fn echo_provider(delay: Duration) -> (String, Arc<Mutex<Vec<String>>>) {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let url = format!("http://{}/v1", listener.local_addr().unwrap());
  let seen = Arc::new(Mutex::new(Vec::new()));
  let log = Arc::clone(&seen);
  std::thread::spawn(move || {
    for mut stream in listener.incoming().flatten() {
      let log = Arc::clone(&log);
      std::thread::spawn(move || {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut first = String::new();
        let _ = reader.read_line(&mut first);
        let mut len = 0;
        loop {
          let mut h = String::new();
          if reader.read_line(&mut h).unwrap_or(0) == 0 {
            return;
          }
          let h = h.trim_end().to_string();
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
        let _ = std::io::Read::read_exact(&mut reader, &mut body);
        let req: Value = serde_json::from_slice(&body).unwrap_or_default();
        let last = req["messages"]
          .as_array()
          .and_then(|m| m.iter().rev().find(|m| m["role"] == "user"))
          .and_then(|m| m["content"].as_str())
          .unwrap_or("")
          .to_string();
        let n = {
          let mut log = log.lock().unwrap();
          log.push(last.clone());
          log.len()
        };
        if n == 1 {
          std::thread::sleep(delay);
        }
        let chunk = json!({"choices": [{"index": 0,
          "delta": {"content": format!("answer to {last}")}}]});
        let _ = write!(
          stream,
          "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
           Connection: close\r\n\r\ndata: {chunk}\n\n\
           data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":1,\
           \"completion_tokens\":2}}}}\n\ndata: [DONE]\n\n"
        );
      });
    }
  });
  (url, seen)
}

impl Supervisor {
  /// Like `send`, keeping the relayed helper events that come first.
  fn send_keeping(
    &mut self,
    request: &Value,
    events: &mut Vec<Value>,
  ) -> Value {
    let stdin = self.stdin.as_mut().unwrap();
    writeln!(stdin, "{request}").unwrap();
    stdin.flush().unwrap();
    loop {
      let mut answer = String::new();
      assert!(self.stdout.read_line(&mut answer).unwrap() > 0, "closed");
      let v: Value = serde_json::from_str(&answer)
        .unwrap_or_else(|e| panic!("bad line {answer:?}: {e}"));
      if v["type"] == "helper_event" {
        events.push(v);
      } else {
        return v;
      }
    }
  }

  fn wait_keeping(
    &mut self,
    name: &str,
    state: &str,
    events: &mut Vec<Value>,
  ) -> Value {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
      let reply = self.send_keeping(&json!({"op": "status"}), events);
      let all = reply["workspaces"].as_array().unwrap().clone();
      if let Some(w) = all.iter().find(|w| w["name"] == name)
        && w["state"] == state
      {
        return w.clone();
      }
      assert!(Instant::now() < deadline, "{name} never became {state}");
      std::thread::sleep(Duration::from_millis(100));
    }
  }
}

#[test]
fn helpers_stream_their_events_and_take_messages() {
  let f = fixture();
  let (url, seen) = echo_provider(Duration::from_millis(2500));
  let mut s = setup(&f, &url, 2, 60);
  s["events"] = json!(true);
  let (mut sup, ready) = Supervisor::start(&f, s);
  assert_eq!(ready["type"], "ready", "{ready}");
  let mut events = Vec::new();
  let created = sup.send_keeping(
    &json!({"op": "create_workspace", "task": "FIRST: write docs",
            "name_hint": "docs", "short_name": "docs"}),
    &mut events,
  );
  assert_eq!(created["short_name"], "docs", "{created}");
  let name = created["workspace"].as_str().unwrap().to_string();
  // A short name is given once per session, and must be a plain word.
  let again = sup.send_keeping(
    &json!({"op": "create_workspace", "task": "x", "short_name": "docs"}),
    &mut events,
  );
  assert!(error_of(&again).contains("already"), "{again}");
  let bad = sup.send_keeping(
    &json!({"op": "create_workspace", "task": "x", "short_name": "../x"}),
    &mut events,
  );
  assert!(error_of(&bad).contains("not a valid short name"), "{bad}");
  // Messages need a running helper.
  let early = sup.send_keeping(
    &json!({"op": "helper_message", "workspace": name, "text": "hi"}),
    &mut events,
  );
  assert!(error_of(&early).contains("not running"), "{early}");

  let started = sup.send_keeping(
    &json!({"op": "start_agent", "workspace": name,
            "task": "FIRST: write docs"}),
    &mut events,
  );
  assert_eq!(started["type"], "started", "{started}");
  // While the first answer is slow, a second message goes in.
  let deadline = Instant::now() + Duration::from_secs(20);
  while seen.lock().unwrap().is_empty() {
    assert!(Instant::now() < deadline, "the helper never asked");
    sup.send_keeping(&json!({"op": "status"}), &mut events);
    std::thread::sleep(Duration::from_millis(50));
  }
  let sent = sup.send_keeping(
    &json!({"op": "helper_message", "workspace": name,
            "text": "SECOND: and a changelog line"}),
    &mut events,
  );
  assert_eq!(sent["type"], "sent", "{sent}");
  let done = sup.wait_keeping(&name, "done", &mut events);
  assert_eq!(done["short_name"], "docs", "{done}");
  let summary = done["summary"].as_str().unwrap();
  assert!(summary.contains("answer to FIRST: write docs"), "{summary}");
  assert!(
    summary.contains("answer to SECOND: and a changelog line"),
    "{summary}"
  );
  assert_eq!(
    *seen.lock().unwrap(),
    ["FIRST: write docs", "SECOND: and a changelog line"]
  );
  // The helper's engine reported its work, tagged with the workspace.
  assert!(events.iter().all(|e| e["workspace"] == name.as_str()));
  let kinds: Vec<&str> = events
    .iter()
    .map(|e| e["event"]["type"].as_str().unwrap())
    .collect();
  assert_eq!(kinds[0], "session_started", "{kinds:?}");
  assert_eq!(
    kinds.iter().filter(|k| **k == "turn_finished").count(),
    2,
    "{kinds:?}"
  );
  assert!(
    events
      .iter()
      .any(|e| e["event"]["type"] == "assistant_delta"
        && e["event"]["text"] == "answer to SECOND: and a changelog line"),
    "{events:#?}"
  );
  // A finished helper takes no more messages and cannot be cancelled.
  let late = sup.send_keeping(
    &json!({"op": "helper_message", "workspace": name, "text": "more"}),
    &mut events,
  );
  assert!(error_of(&late).contains("not running"), "{late}");
  let cancel = sup.send_keeping(
    &json!({"op": "cancel_helper", "workspace": name}),
    &mut events,
  );
  assert!(error_of(&cancel).contains("not running"), "{cancel}");
  sup.close();
}

#[test]
fn a_cancelled_helper_is_stopped_and_its_workspace_kept() {
  let f = fixture();
  let (url, _listener) = silent_provider();
  let (mut sup, _) = Supervisor::start(&f, setup(&f, &url, 1, 600));
  let mut names = Vec::new();
  for hint in ["busy", "waiting"] {
    let created = sup.send(&json!({
      "op": "create_workspace", "task": "wait", "name_hint": hint
    }));
    let name = created["workspace"].as_str().unwrap().to_string();
    sup.send(&json!({"op": "start_agent", "workspace": name, "task": "w"}));
    names.push(name);
  }
  wait_for_state(&mut sup, &names[0], "running");
  // The queued one is taken out of the queue ...
  let cancelled =
    sup.send(&json!({"op": "cancel_helper", "workspace": names[1]}));
  assert_eq!(cancelled["type"], "cancelled", "{cancelled}");
  let w = wait_for_state(&mut sup, &names[1], "interrupted");
  assert!(w["error"].as_str().unwrap().contains("before it started"));
  // ... and the running one stopped.
  let started = Instant::now();
  sup.send(&json!({"op": "cancel_helper", "workspace": names[0]}));
  let w = wait_for_state(&mut sup, &names[0], "interrupted");
  assert!(started.elapsed() < Duration::from_secs(15));
  assert_eq!(w["error"], "stopped by the user", "{w}");
  assert!(f.workspaces.join(&names[0]).is_dir());
  sup.close();
}
