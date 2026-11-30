//! Hooks (docs/hooks.md) through `chook serve --stdio`, against a
//! scripted provider: a `PreToolUse` hook refuses a call with its reason,
//! a `PostToolUse` hook formats the file the model wrote, runs in the
//! command sandbox (it cannot read outside the project or reach the
//! network) and tells the model something; `UserPromptSubmit` and
//! `SessionStart` hooks add context or refuse the question; a project's
//! hooks run only once the user approved exactly their definition; time
//! limits hold, and hooks run in their order. Events and `hooks/*`
//! results are checked against their JSON Schemas.
//!
//! Not on Windows yet (each test says so when skipped): the hooks here are
//! written for `/bin/sh`, while Windows runs them with `cmd.exe`, and a
//! session whose provider is on this computer (the scripted one) gets no
//! command sandbox there, so a project's hooks never run and the sandbox
//! checks have nothing to check. The parsing test runs everywhere.

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use common::{
  Server, answered, fits, last_user, of, provider, text, tool_call,
  tool_results,
};
use serde_json::{Value, json};

/// A throw-away home with a project folder in it and a config file.
fn world(config: &str) -> (tempfile::TempDir, std::path::PathBuf) {
  let home = tempfile::tempdir().unwrap();
  let project = home.path().join("app");
  std::fs::create_dir_all(&project).unwrap();
  std::fs::write(home.path().join("config.toml"), config).unwrap();
  (home, project)
}

/// A provider that writes `path` with `content` once, then answers.
fn writes(
  path: &'static str,
  content: &'static str,
) -> impl Fn(&Value) -> Vec<Value> + Send + Sync + 'static {
  move |req| {
    if answered(req) {
      return text("done");
    }
    tool_call(
      "c1",
      "write_file",
      json!({"path": path, "content": content}),
    )
  }
}

fn hook_events(events: &[Value]) -> Vec<&Value> {
  let list = of(events, "hook_finished");
  for e in &list {
    fits("event.json", e);
  }
  list
}

fn audit(home: &Path) -> Vec<Value> {
  std::fs::read_to_string(home.join("data/audit.log"))
    .unwrap_or_default()
    .lines()
    .map(|l| serde_json::from_str(l).unwrap())
    .collect()
}

#[test]
#[cfg_attr(windows, ignore = "hooks written for /bin/sh (see the module docs)")]
fn a_pre_tool_use_hook_refuses_with_its_reason() {
  let (home, project) = world(
    r#"
[[hooks]]
name = "no-lock-files"
event = "PreToolUse"
match = "write|edit:**/*.lock"
run = "echo 'lock files are generated; change the manifest instead' >&2; exit 2"

[[hooks]]
name = "allows"
event = "PreToolUse"
match = "write:notes.txt"
run = "echo '{\"decision\":\"allow\"}'"
"#,
  );
  let (url, seen) = provider(writes("deps.lock", "x = 1\n"));
  let mut server = Server::start(home.path(), &project, &url, &[]);
  let events = server.turn(json!({"text": "pin the deps"}));
  assert!(
    !project.join("deps.lock").exists(),
    "the hook did not refuse"
  );
  let hooks = hook_events(&events);
  assert_eq!(hooks.len(), 1, "{events:#?}");
  assert_eq!(hooks[0]["name"], "no-lock-files");
  assert_eq!(hooks[0]["outcome"], "denied");
  assert_eq!(hooks[0]["exit_code"], 2);
  let reqs = seen.lock().unwrap().clone();
  let result = tool_results(reqs.last().unwrap()).join("\n");
  assert!(
    result.contains("refused this call")
      && result.contains("change the manifest instead"),
    "{result}"
  );
  // The hook's own line and the refused call are in the audit log.
  let log = audit(home.path());
  let hook = log
    .iter()
    .find(|l| l["tool"] == "hook:PreToolUse")
    .expect("the hook in the audit log");
  assert_eq!(hook["outcome"], "denied");
  assert_eq!(hook["decision"], "denied");
  assert!(
    hook["source"].as_str().unwrap().starts_with("user "),
    "{hook}"
  );
  assert!(
    log
      .iter()
      .any(|l| l["tool"] == "write_file" && l["outcome"] == "denied"),
    "{log:#?}"
  );
  drop(server);

  // `allow` lets the call go on to the normal decision, and nothing more:
  // in ask mode the write still asks (and nobody answers here).
  let (url, _seen) = provider(writes("notes.txt", "hi\n"));
  let mut server =
    Server::start(home.path(), &project, &url, &["--mode", "ask"]);
  server.send("turn/send", json!({"text": "note it"}));
  let deadline = Instant::now() + common::LIMIT;
  let mut asked = None;
  while asked.is_none() {
    assert!(Instant::now() < deadline, "no approval request");
    let msg = server.next();
    if msg["params"]["type"] == "approval_requested" {
      asked = Some(msg["params"].clone());
    }
  }
  let id = asked.unwrap()["id"].clone();
  server.ok("approval/answer", json!({"id": id, "decision": "no"}));
  server.finish(Vec::new());
  assert!(!project.join("notes.txt").exists());
}

#[test]
#[cfg_attr(windows, ignore = "hooks written for /bin/sh (see the module docs)")]
fn a_post_tool_use_hook_runs_sandboxed_and_talks_to_the_model() {
  let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
  let port = listener.local_addr().unwrap().port();
  listener.set_nonblocking(true).unwrap();
  let config = format!(
    r#"
[[hooks]]
name = "fmt"
event = "PostToolUse"
match = "write:**/*.txt"
run = """
tr a-z A-Z < {{path}} > {{path}}.tmp && mv {{path}}.tmp {{path}}
cat ~/secret.txt > leak.txt 2>/dev/null
cat ../secret.txt >> leak.txt 2>/dev/null
(exec 3<>/dev/tcp/127.0.0.1/{port}) 2>/dev/null && echo NET >> leak.txt
echo '{{"context": "fmt: upper-cased it"}}'
"""

[[hooks]]
name = "never"
event = "PostToolUse"
match = "edit"
run = "touch never-ran"

[run]
shell = "bash"
"#
  );
  let (home, project) = world(&config);
  std::fs::write(home.path().join("secret.txt"), "TOP SECRET").unwrap();
  let (url, seen) = provider(writes("note.txt", "hello\n"));
  let mut server = Server::start(home.path(), &project, &url, &[]);
  let events = server.turn(json!({"text": "write a note"}));
  // It ran on the file the model wrote, with the file's path.
  let note = std::fs::read_to_string(project.join("note.txt")).unwrap();
  assert_eq!(note, "HELLO\n", "{events:#?}");
  // In the sandbox: nothing outside the project, no network.
  let leak = std::fs::read_to_string(project.join("leak.txt")).unwrap();
  assert!(!leak.contains("SECRET"), "read outside the project: {leak}");
  assert!(!leak.contains("NET"), "reached the network: {leak}");
  assert!(listener.accept().is_err(), "a connection came through");
  // A hook that does not match did not run.
  assert!(!project.join("never-ran").exists());
  let hooks = hook_events(&events);
  assert_eq!(hooks.len(), 1);
  assert_eq!(hooks[0]["outcome"], "ok");
  assert_eq!(hooks[0]["context"], true);
  assert_eq!(hooks[0]["tool"], "write_file");
  // Its line is a tool line of its own.
  assert!(
    of(&events, "tool_finished")
      .iter()
      .any(|e| e["tool"] == "hook" && e["title"] == "hook `fmt` (PostToolUse)"),
    "{events:#?}"
  );
  let reqs = seen.lock().unwrap().clone();
  let result = tool_results(reqs.last().unwrap()).join("\n");
  assert!(
    result.contains("[from the hook `fmt`]")
      && result.contains("fmt: upper-cased it"),
    "{result}"
  );
}

#[test]
#[cfg_attr(windows, ignore = "hooks written for /bin/sh (see the module docs)")]
fn what_a_post_tool_use_hook_did_is_undone_with_the_change() {
  let config = r#"
[[hooks]]
name = "fmt"
event = "PostToolUse"
match = "write:**/*.txt"
run = "tr a-z A-Z < {path} > {path}.tmp && mv {path}.tmp {path}"

[run]
shell = "bash"
"#;
  let (home, project) = world(config);
  std::fs::write(project.join("note.txt"), "old\n").unwrap();
  let (url, _seen) = provider(writes("note.txt", "hello\n"));
  let mut server = Server::start(home.path(), &project, &url, &[]);
  let events = server.turn(json!({"text": "write a note"}));
  let note = std::fs::read_to_string(project.join("note.txt")).unwrap();
  assert_eq!(note, "HELLO\n", "{events:#?}");
  let list = server.ok("session/checkpoints", json!({}));
  let turn = list["turns"][0]["turn"].clone();
  // The formatted file is chook's change, not someone else's: it goes
  // back without asking.
  let done =
    server.ok("session/rewind", json!({"turn": turn, "scope": "files"}));
  fits("rewound.json", &done);
  assert_eq!(done["conflicts"], 0, "{done:#}");
  assert_eq!(done["applied"], true, "{done:#}");
  let note = std::fs::read_to_string(project.join("note.txt")).unwrap();
  assert_eq!(note, "old\n");
}

#[test]
#[cfg_attr(windows, ignore = "hooks written for /bin/sh (see the module docs)")]
fn prompt_and_session_hooks_add_context_or_refuse() {
  let (home, project) = world(
    r#"
[[hooks]]
name = "ticket"
event = "UserPromptSubmit"
run = """
grep -q forbidden && { echo 'not this question' >&2; exit 2; }
echo 'ticket ABC-123'
"""

[[hooks]]
name = "branch"
event = "SessionStart"
run = "echo '{\"context\": \"on branch main\"}'"

[[hooks]]
name = "done"
event = "Stop"
run = "cat > stop.json"
"#,
  );
  let (url, seen) = provider(|_| text("ok"));
  let mut server = Server::start(home.path(), &project, &url, &[]);
  let events = server.turn(json!({"text": "what now?"}));
  let reqs = seen.lock().unwrap().clone();
  let asked = last_user(reqs.last().unwrap());
  assert!(asked.starts_with("what now?"), "{asked}");
  assert!(asked.contains("ticket ABC-123"), "{asked}");
  assert!(asked.contains("on branch main"), "{asked}");
  let names: Vec<&str> = hook_events(&events)
    .iter()
    .map(|e| e["name"].as_str().unwrap())
    .collect();
  // The session's start may come with the first turn's events.
  let names: Vec<&str> = names.into_iter().filter(|n| *n != "branch").collect();
  assert_eq!(names, vec!["ticket", "done"], "{events:#?}");
  // The Stop hook got the turn's end as JSON on stdin.
  let stop: Value = serde_json::from_str(
    &std::fs::read_to_string(project.join("stop.json")).unwrap(),
  )
  .unwrap();
  assert_eq!(stop["event"], "Stop");
  assert_eq!(stop["outcome"], "answer");
  assert_eq!(stop["answer"], "ok");
  // The context of a session start goes only with its first question.
  server.turn(json!({"text": "and then?"}));
  let reqs = seen.lock().unwrap().clone();
  let asked = last_user(reqs.last().unwrap());
  assert!(!asked.contains("on branch main"), "{asked}");
  // A refused question never reaches the model and comes back.
  let before = seen.lock().unwrap().len();
  let events = server.turn(json!({"text": "a forbidden question"}));
  assert_eq!(seen.lock().unwrap().len(), before, "it was sent");
  let end = of(&events, "turn_finished")[0];
  fits("event.json", end);
  assert_eq!(end["nothing"], true);
  assert_eq!(end["returned"], "a forbidden question");
  assert!(
    end["error"].as_str().unwrap().contains("not this question"),
    "{end}"
  );
}

#[test]
#[cfg_attr(windows, ignore = "hooks written for /bin/sh (see the module docs)")]
fn a_projects_hooks_run_only_once_approved() {
  let (home, project) = world("");
  std::fs::create_dir_all(project.join(".chook")).unwrap();
  let define = |run: &str| {
    std::fs::write(
      project.join(".chook/config.toml"),
      format!(
        "[[hooks]]\nname = \"mark\"\nevent = \"UserPromptSubmit\"\n\
         run = \"{run}\"\n"
      ),
    )
    .unwrap();
  };
  define("touch project-hook-ran");
  let (url, _seen) = provider(|_| text("ok"));
  let mut server = Server::start(home.path(), &project, &url, &[]);
  let list = server.ok("hooks/list", json!({}));
  fits("hook-list.json", &list);
  let hook = &list["hooks"][0];
  assert_eq!(hook["origin"], "project");
  assert_eq!(hook["state"], "needs_approval");
  assert_eq!(hook["approved"], false);
  assert!(
    hook["approval"]
      .as_str()
      .unwrap()
      .contains("runs: touch project-hook-ran"),
    "{hook}"
  );
  server.turn(json!({"text": "hi"}));
  assert!(
    !project.join("project-hook-ran").exists(),
    "a project ran a program without approval"
  );
  // The model has no way to approve; the user does.
  let changed = server.ok("hooks/approve", json!({"name": "mark"}));
  fits("changed.json", &changed);
  server.turn(json!({"text": "again"}));
  assert!(project.join("project-hook-ran").exists());
  drop(server);
  // A changed definition waits for approval again.
  std::fs::remove_file(project.join("project-hook-ran")).unwrap();
  define("touch project-hook-ran; touch more");
  let mut server = Server::start(home.path(), &project, &url, &[]);
  let list = server.ok("hooks/list", json!({}));
  assert_eq!(list["hooks"][0]["state"], "needs_approval");
  server.turn(json!({"text": "hi"}));
  assert!(!project.join("project-hook-ran").exists());
  assert!(!project.join("more").exists());
  // The approval is per project: a bad name says what there is.
  let reply =
    server.call("hooks/approve", json!({"name": "other"}), &mut Vec::new());
  assert!(
    reply["error"]["message"]
      .as_str()
      .unwrap()
      .contains("there are mark"),
    "{reply}"
  );
}

#[test]
#[cfg_attr(windows, ignore = "hooks written for /bin/sh (see the module docs)")]
fn time_limits_hold_and_failing_closed_refuses() {
  let (home, project) = world(
    r#"
[[hooks]]
name = "slow-open"
event = "PreToolUse"
match = "write:a.txt"
run = "sleep 30"
timeout = 1

[[hooks]]
name = "slow-closed"
event = "PreToolUse"
match = "write:b.txt"
run = "sleep 30"
timeout = 1
fail = "closed"
"#,
  );
  let (url, seen) = provider(|req| match common::tool_results(req).len() {
    0 => {
      tool_call("c1", "write_file", json!({"path": "a.txt", "content": "a"}))
    }
    1 => {
      tool_call("c2", "write_file", json!({"path": "b.txt", "content": "b"}))
    }
    _ => text("done"),
  });
  let mut server = Server::start(home.path(), &project, &url, &[]);
  let started = Instant::now();
  let events = server.turn(json!({"text": "write both"}));
  // Well before the 60 s the two hooks would sleep: both were stopped
  // (a busy machine may take a while for the rest of the turn).
  assert!(
    started.elapsed() < Duration::from_secs(50),
    "took {:?}",
    started.elapsed()
  );
  let hooks = hook_events(&events);
  assert_eq!(hooks.len(), 2, "{events:#?}");
  assert!(hooks.iter().all(|h| {
    h["reason"]
      .as_str()
      .unwrap_or("")
      .contains("timed out after 1 s")
  }));
  // Failing open, the call went on; failing closed, it was refused.
  assert!(project.join("a.txt").exists());
  assert!(!project.join("b.txt").exists());
  let reqs = seen.lock().unwrap().clone();
  let results = tool_results(reqs.last().unwrap()).join("\n");
  assert!(results.contains("set to refuse when it fails"), "{results}");
}

#[test]
#[cfg_attr(windows, ignore = "hooks written for /bin/sh (see the module docs)")]
fn hooks_run_in_order_user_first_and_skip_what_does_not_match() {
  let (home, project) = world(
    r#"
[[hooks]]
name = "one"
event = "PostToolUse"
match = "write"
run = "echo one >> order.log"

[[hooks]]
name = "two"
event = "PostToolUse"
match = "write_file:*.md"
run = "echo two >> order.log"

[[hooks]]
name = "three"
event = "PostToolUse"
match = "write:**/*.txt"
run = "echo three >> order.log"
"#,
  );
  std::fs::create_dir_all(project.join(".chook")).unwrap();
  std::fs::write(
    project.join(".chook/config.toml"),
    "[[hooks]]\nname = \"four\"\nevent = \"PostToolUse\"\n\
     run = \"echo four >> order.log\"\n",
  )
  .unwrap();
  let (url, _seen) = provider(writes("x.txt", "x"));
  let mut server = Server::start(home.path(), &project, &url, &[]);
  server.ok("hooks/approve", json!({"name": "all"}));
  server.turn(json!({"text": "go"}));
  let log = std::fs::read_to_string(project.join("order.log")).unwrap();
  assert_eq!(log, "one\nthree\nfour\n");
  let list = server.ok("hooks/list", json!({}));
  fits("hook-list.json", &list);
  let states: Vec<&str> = list["hooks"]
    .as_array()
    .unwrap()
    .iter()
    .map(|h| h["state"].as_str().unwrap())
    .collect();
  assert_eq!(states, vec!["ready"; 4]);
}

#[test]
fn a_bad_hook_in_the_users_config_is_named_with_its_line() {
  let (home, project) =
    world("[[hooks]]\nevent = \"AfterEdit\"\nrun = \"true\"\n");
  let out = std::process::Command::new(env!("CARGO_BIN_EXE_chook"))
    .args(["--permissions"])
    .env("CHOOK_CONFIG", home.path().join("config.toml"))
    .env("CHOOK_DATA_DIR", home.path().join("data"))
    .env("HOME", home.path())
    .current_dir(&project)
    .output()
    .unwrap();
  let err = String::from_utf8_lossy(&out.stderr);
  assert!(!out.status.success());
  assert!(
    err.contains("line 1, in [[hooks]]") && err.contains("AfterEdit"),
    "{err}"
  );
}
