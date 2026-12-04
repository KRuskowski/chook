//! Stop stops everything that works for the user: `turn/cancel` (the
//! desktop app's Stop button, Esc) ends the main agent's turn and stops
//! every queued or running helper of the session, through `chook serve
//! --stdio` against a scripted provider. A helper in the middle of a long
//! command loses that command too, what it changed so far stays committed
//! in its workspace, a queued one never starts, and nothing starts again
//! by itself afterwards (the orchestrator's `message_agent` right after
//! its `wait_agents` is not run). Stopping one helper, and stopping only
//! the main agent (`helpers: false`, `[helpers] stop_with_main = false`),
//! still work.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use common::{LIMIT, Server, fits, text};
use serde_json::{Value, json};

/// The command helper `alpha` is in when the user stops everything.
#[cfg(not(windows))]
const LONG: &str = "sleep 2718.281";
/// `ping` is in every Windows; `sleep` only comes with some tools.
#[cfg(windows)]
const LONG: &str = "ping -n 2718 127.0.0.1";
/// How long nothing may start again after a stop.
const QUIET: Duration = Duration::from_secs(5);
const FLAGS: [&str; 4] = ["--mode", "auto-edit", "--allow", "spawn"];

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

/// A scratch home with a git project `shop` and a config that keeps
/// workspaces in the home, plus `extra` config lines.
fn scratch(extra: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
  let tmp = tempfile::Builder::new()
    .prefix("chook-stop-")
    .tempdir()
    .unwrap();
  let home = std::fs::canonicalize(tmp.path()).unwrap();
  let shop = home.join("shop");
  std::fs::create_dir_all(&shop).unwrap();
  tgit(&shop, &["init", "-q", "-b", "main"]);
  tgit(&shop, &["config", "user.name", "Test Person"]);
  tgit(&shop, &["config", "user.email", "test@example.com"]);
  tgit(&shop, &["config", "commit.gpgsign", "false"]);
  tgit(&shop, &["config", "core.autocrlf", "false"]);
  std::fs::write(shop.join("lib.rs"), "pub fn price() -> u32 { 1 }\n").unwrap();
  tgit(&shop, &["add", "-A"]);
  tgit(&shop, &["commit", "-q", "-m", "initial"]);
  std::fs::write(
    home.join("config.toml"),
    format!("workspaces_dir = '{}'\n{extra}", home.join("ws").display()),
  )
  .unwrap();
  (tmp, home, shop)
}

// What the scripted provider sees.

fn messages(req: &Value) -> Vec<Value> {
  req["messages"].as_array().cloned().unwrap_or_default()
}

fn is_helper(req: &Value) -> bool {
  req["messages"][0]["content"]
    .as_str()
    .is_some_and(|s| s.contains("You are a helper agent"))
}

/// The first user message (a helper's task), the last one, and the
/// number of tool results after the last one.
fn position(req: &Value) -> (String, String, usize) {
  let msgs = messages(req);
  let user = |m: &&Value| m["role"] == "user";
  let content =
    |m: Option<&Value>| m.map(common::content_text).unwrap_or_default();
  let first = content(msgs.iter().find(user));
  let last = content(msgs.iter().rfind(user));
  let at = msgs.iter().rposition(|m| m["role"] == "user").unwrap_or(0);
  let results = msgs[at..].iter().filter(|m| m["role"] == "tool").count();
  (first, last, results)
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

/// The result of tool call `id` in `req`, if it has one.
fn result_in(req: &Value, id: &str) -> Option<String> {
  messages(req)
    .into_iter()
    .find(|m| m["role"] == "tool" && m["tool_call_id"] == id)
    .map(|m| common::content_text(&m))
}

/// Who asked the provider what, and the gate that holds helper answers.
#[derive(Default)]
struct Script {
  asked: Mutex<Vec<String>>,
  /// Lets held helper answers go (at the end of a test).
  release: AtomicBool,
}

impl Script {
  fn note(&self, who: &str) {
    self.asked.lock().unwrap().push(who.to_string());
  }

  fn count(&self, who: &str) -> usize {
    self
      .asked
      .lock()
      .unwrap()
      .iter()
      .filter(|w| *w == who)
      .count()
  }

  fn all(&self) -> Vec<String> {
    self.asked.lock().unwrap().clone()
  }

  /// A helper's answer that never comes while the test runs: the helper
  /// is busy until it is stopped.
  fn hold(&self) -> Vec<Value> {
    let deadline = Instant::now() + LIMIT;
    while !self.release.load(Ordering::SeqCst) && Instant::now() < deadline {
      thread::sleep(Duration::from_millis(50));
    }
    text("done")
  }

  fn wait_for(&self, who: &str) {
    let deadline = Instant::now() + LIMIT;
    while self.count(who) == 0 {
      assert!(Instant::now() < deadline, "{who} never asked the model");
      thread::sleep(Duration::from_millis(20));
    }
  }
}

impl Drop for Script {
  fn drop(&mut self) {
    self.release.store(true, Ordering::SeqCst);
  }
}

/// Processes running `cmd` (Linux: by their command line in /proc).
#[cfg(target_os = "linux")]
fn running(cmd: &str) -> Vec<u32> {
  let Ok(dir) = std::fs::read_dir("/proc") else {
    return Vec::new();
  };
  dir
    .flatten()
    .filter_map(|e| {
      let pid: u32 = e.file_name().to_str()?.parse().ok()?;
      let line = std::fs::read(e.path().join("cmdline")).ok()?;
      let line = String::from_utf8_lossy(&line).replace('\0', " ");
      line.contains(cmd).then_some(pid)
    })
    .collect()
}

/// Processes running `cmd` (Windows: by their command line, from
/// PowerShell; the text goes in through the environment, so that the
/// query does not find itself).
#[cfg(windows)]
fn running(cmd: &str) -> Vec<u32> {
  let query = "Get-CimInstance Win32_Process | Where-Object { \
               $_.CommandLine -and \
               $_.CommandLine.Contains($env:CHOOK_TEST_RUNNING) } | \
               ForEach-Object { $_.ProcessId }";
  let Ok(out) = Command::new("powershell")
    .args(["-NoProfile", "-NonInteractive", "-Command", query])
    .env("CHOOK_TEST_RUNNING", cmd)
    .output()
  else {
    return Vec::new();
  };
  String::from_utf8_lossy(&out.stdout)
    .split_whitespace()
    .filter_map(|p| p.parse().ok())
    .collect()
}

/// The first top-level event in `seen` that fits `ok`, else reads until
/// one comes; every event read goes to `seen`.
fn until(
  server: &Server,
  seen: &mut Vec<Value>,
  what: &str,
  ok: impl Fn(&Value) -> bool,
) -> Value {
  if let Some(e) = seen.iter().find(|e| ok(e)) {
    return e.clone();
  }
  let deadline = Instant::now() + LIMIT;
  loop {
    assert!(Instant::now() < deadline, "never saw {what}");
    let msg = server.next();
    if msg["method"] != "event" {
      continue;
    }
    let event = msg["params"].clone();
    seen.push(event.clone());
    if ok(&event) {
      return event;
    }
  }
}

/// The session's helpers by short name: (state, path).
fn helpers(server: &mut Server) -> Vec<(String, String, String)> {
  let list = server.ok("helpers/list", json!({}));
  let mut out: Vec<(String, String, String)> = list["helpers"]
    .as_array()
    .unwrap()
    .iter()
    .map(|h| {
      (
        h["short_name"].as_str().unwrap_or("").to_string(),
        h["state"].as_str().unwrap_or("").to_string(),
        h["path"].as_str().unwrap_or("").to_string(),
      )
    })
    .collect();
  out.sort();
  out
}

/// Waits until no helper of the session is queued or running.
fn settled(server: &mut Server) -> Vec<(String, String, String)> {
  let deadline = Instant::now() + LIMIT;
  loop {
    let now = helpers(server);
    if now.iter().all(|(_, s, _)| s != "queued" && s != "running") {
      return now;
    }
    assert!(Instant::now() < deadline, "helpers still at work: {now:?}");
    thread::sleep(Duration::from_millis(200));
  }
}

/// For `QUIET`: no helper is queued or started again, and nobody asks
/// the model; returns the events of that time.
fn stays_quiet(server: &Server, script: &Script) -> Vec<Value> {
  let before = script.all();
  let mut events = Vec::new();
  let end = Instant::now() + QUIET;
  while let Some(wait) = end.checked_duration_since(Instant::now()) {
    let Some(msg) = server.next_within(wait) else {
      break;
    };
    if msg["method"] == "event" {
      let e = &msg["params"];
      if e["type"] == "helper_update" {
        assert!(
          e["state"] != "queued" && e["state"] != "running",
          "a helper started again after the stop: {e}"
        );
      }
      events.push(e.clone());
    }
  }
  assert_eq!(script.all(), before, "the model was asked again");
  events
}

#[test]
fn stop_ends_the_turn_and_every_helper_and_nothing_starts_again() {
  // Two helpers at a time: the third waits in the queue.
  let (_tmp, home, shop) = scratch("max_agents = 2\n");
  let script = Arc::new(Script::default());
  let s = Arc::clone(&script);
  let (url, bodies) = common::provider(move |req| {
    let (first, last, results) = position(req);
    if is_helper(req) {
      if first.contains("task alpha") {
        s.note("alpha");
        // Something changed, then a command that runs for long.
        return match results {
          0 => calls(&[
            (
              "a1",
              "write_file",
              json!({"path": "half.txt", "content": "half done\n"}),
            ),
            (
              "a2",
              "run_command",
              json!({"command": LONG, "timeout": 600}),
            ),
          ]),
          _ => text("done"),
        };
      }
      if first.contains("task beta") {
        s.note("beta");
        return s.hold();
      }
      s.note("gamma");
      return text("done");
    }
    if last.contains("and now") {
      s.note("main-after");
      return text("Everything was stopped.");
    }
    s.note("main");
    match results {
      0 => calls(&[
        (
          "s1",
          "spawn_agent",
          json!({"task": "task alpha", "short_name": "alpha"}),
        ),
        (
          "s2",
          "spawn_agent",
          json!({"task": "task beta", "short_name": "beta"}),
        ),
        (
          "s3",
          "spawn_agent",
          json!({"task": "task gamma", "short_name": "gamma"}),
        ),
      ]),
      // A model that sends a helper on right after its wait.
      3 => calls(&[
        ("w1", "wait_agents", json!({})),
        (
          "m1",
          "message_agent",
          json!({"name": "alpha", "text": "go on"}),
        ),
      ]),
      _ => text("I would go on here."),
    }
  });
  // The client answers helpers' questions, as the desktop app does: where
  // commands are not confined (Windows with the provider on this
  // computer), each one asks, also alpha's; without an answer it would
  // not run and alpha would end at once.
  let mut server = Server::start_with(
    &home,
    &shop,
    &url,
    &FLAGS,
    &[],
    json!({"helper_approvals": true}),
  );
  let mut seen = Vec::new();
  server.send("turn/send", json!({"text": "do the three tasks"}));
  // The second round, whose first call is the wait (which has no line
  // of its own).
  until(&server, &mut seen, "the wait for the helpers", |e| {
    e["type"] == "tools_started" && e["count"] == 2
  });
  let alpha_ended = |e: &Value| {
    e["type"] == "helper_update"
      && e["name"] == "alpha"
      && e["state"] != "queued"
      && e["state"] != "running"
  };
  assert!(
    !seen.iter().any(alpha_ended),
    "alpha ended before the stop: {seen:#?}"
  );
  let queued = |e: &Value| {
    e["type"] == "helper_update"
      && e["name"] == "gamma"
      && e["state"] == "queued"
  };
  assert!(seen.iter().any(queued), "gamma is not queued: {seen:#?}");
  // alpha is in its long command (the user lets it run where it asks),
  // beta waits for the model.
  let mut answered = Vec::new();
  loop {
    let e = until(&server, &mut seen, "alpha's command", |e| {
      e["type"] == "helper"
        && e["name"] == "alpha"
        && (e["event"]["type"] == "command_started"
          || (e["event"]["type"] == "approval_requested"
            && !answered.contains(&e["event"]["id"])))
    });
    if e["event"]["type"] == "command_started" {
      break;
    }
    assert_eq!(e["event"]["diff"], LONG, "{e}");
    let id = e["event"]["id"].clone();
    server.ok(
      "helpers/approve",
      json!({"name": "alpha", "id": id, "decision": "yes"}),
    );
    answered.push(id);
  }
  script.wait_for("beta");
  #[cfg(any(target_os = "linux", windows))]
  {
    let deadline = Instant::now() + LIMIT;
    while running(LONG).is_empty() {
      assert!(Instant::now() < deadline, "alpha's command never ran");
      thread::sleep(Duration::from_millis(50));
    }
  }

  let stopped = server.ok("turn/cancel", json!({}));
  fits("stopped.json", &stopped);
  assert_eq!(stopped["turn"], true, "{stopped}");
  let mut names: Vec<&str> = stopped["helpers"]
    .as_array()
    .unwrap()
    .iter()
    .filter_map(Value::as_str)
    .collect();
  names.sort();
  assert_eq!(names, ["alpha", "beta", "gamma"], "{stopped}");
  let end = until(&server, &mut seen, "the end of the turn", |e| {
    e["type"] == "turn_finished"
  });
  assert_eq!(end["outcome"], "stopped", "{end}");
  assert_eq!(script.count("main"), 2, "the model went on after the stop");

  // All three stopped. alpha's change is committed in its workspace,
  // which stays; beta and gamma changed nothing and leave no workspace
  // behind (docs/subagents.md, "Cleaning up").
  let now = settled(&mut server);
  let states: Vec<(&str, &str)> = now
    .iter()
    .map(|(n, s, _)| (n.as_str(), s.as_str()))
    .collect();
  assert_eq!(states, [("alpha", "interrupted")]);
  for (name, _, path) in &now {
    assert!(
      Path::new(path).is_dir(),
      "{name}'s workspace is gone: {path}"
    );
  }
  let list = server.ok("workspaces/list", json!({}));
  for short in ["beta", "gamma"] {
    let w = list["workspaces"]
      .as_array()
      .unwrap()
      .iter()
      .find(|w| w["short_name"] == short)
      .unwrap_or_else(|| panic!("no record of {short}: {list:#}"));
    assert_eq!(w["state"], "dropped", "{w:#}");
    assert!(
      w["path"].is_null() || !Path::new(w["path"].as_str().unwrap()).exists(),
      "{w:#}"
    );
  }
  let alpha = Path::new(&now[0].2);
  assert_eq!(
    std::fs::read_to_string(alpha.join("half.txt")).unwrap(),
    "half done\n"
  );
  let log = tgit(alpha, &["log", "-1", "--stat", "--format=%B"]);
  assert!(
    log.contains("half.txt"),
    "alpha's work is not committed: {log}"
  );
  assert_eq!(script.count("gamma"), 0, "the queued helper started");
  // The command alpha was in ended with it (on Windows: its job).
  #[cfg(any(target_os = "linux", windows))]
  {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !running(LONG).is_empty() {
      assert!(
        Instant::now() < deadline,
        "alpha's command still runs: {:?}",
        running(LONG)
      );
      thread::sleep(Duration::from_millis(100));
    }
  }

  // Nothing starts again by itself.
  stays_quiet(&server, &script);
  assert_eq!(helpers(&mut server), now);

  // The next message: the model learns that its message_agent did not
  // run, and may start helpers again.
  seen.clear();
  server.send("turn/send", json!({"text": "and now?"}));
  let end = until(&server, &mut seen, "the next turn's end", |e| {
    e["type"] == "turn_finished"
  });
  assert_eq!(end["outcome"], "answer", "{end}");
  let reqs = bodies.lock().unwrap().clone();
  let after = reqs
    .iter()
    .rfind(|r| !is_helper(r))
    .expect("the next turn's request");
  let not_run = result_in(after, "m1").expect("message_agent's result");
  assert!(not_run.contains("stopped all work"), "{not_run}");
  let waited = result_in(after, "w1").expect("wait_agents' result");
  assert!(waited.contains("helpers were stopped too"), "{waited}");
  assert_eq!(script.count("alpha"), 1, "alpha was sent on: {not_run}");
}

#[test]
fn one_helper_or_only_the_main_agent_can_still_be_stopped() {
  // Stop leaves the helpers alone with this setting.
  let (_tmp, home, shop) = scratch("[helpers]\nstop_with_main = false\n");
  let script = Arc::new(Script::default());
  let s = Arc::clone(&script);
  let (url, _seen) = common::provider(move |req| {
    let (first, _, results) = position(req);
    if is_helper(req) {
      let who = if first.contains("task alpha") {
        "alpha"
      } else {
        "beta"
      };
      s.note(who);
      return s.hold();
    }
    s.note("main");
    match results {
      0 => calls(&[
        (
          "s1",
          "spawn_agent",
          json!({"task": "task alpha", "short_name": "alpha"}),
        ),
        (
          "s2",
          "spawn_agent",
          json!({"task": "task beta", "short_name": "beta"}),
        ),
      ]),
      _ => text("Both are at work."),
    }
  });
  let mut server = Server::start(&home, &shop, &url, &FLAGS);
  let mut seen = Vec::new();
  server.send("turn/send", json!({"text": "start two helpers"}));
  let end = until(&server, &mut seen, "the end of the turn", |e| {
    e["type"] == "turn_finished"
  });
  assert_eq!(end["outcome"], "answer", "{end}");
  script.wait_for("alpha");
  script.wait_for("beta");

  // One helper: the other keeps working.
  server.ok("helpers/cancel", json!({"name": "alpha"}));
  let deadline = Instant::now() + LIMIT;
  loop {
    let now = helpers(&mut server);
    if now[0].1 == "interrupted" {
      assert_eq!(now[1].1, "running", "{now:?}");
      break;
    }
    assert!(Instant::now() < deadline, "alpha never stopped: {now:?}");
    thread::sleep(Duration::from_millis(200));
  }

  // Stop with `stop_with_main = false`, and with `helpers: false`: only
  // the main agent, which does not work now.
  for params in [json!({}), json!({"helpers": false})] {
    let stopped = server.ok("turn/cancel", params);
    fits("stopped.json", &stopped);
    assert_eq!(stopped, json!({"turn": false, "helpers": []}));
  }
  stays_quiet(&server, &script);
  assert_eq!(helpers(&mut server)[1].1, "running");

  // `helpers: true` stops the rest, also without a turn.
  let stopped = server.ok("turn/cancel", json!({"helpers": true}));
  assert_eq!(stopped, json!({"turn": false, "helpers": ["beta"]}));
  let now = settled(&mut server);
  assert_eq!(now[1].1, "interrupted", "{now:?}");
  assert!(Path::new(&now[1].2).is_dir(), "beta's workspace is gone");
}
