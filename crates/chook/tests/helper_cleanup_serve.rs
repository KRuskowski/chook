//! Cleaning up helpers' workspaces through `chook serve --stdio`
//! (docs/subagents.md, "Cleaning up"): the model's `drop_agent` deletes a
//! merged helper's workspace without asking, asks before unmerged work
//! would go, and refuses a helper that still runs; `cleanup_agents`
//! deletes what holds nothing unmerged and names what stays. A merged
//! helper's workspace goes with the merge by default, while its commits
//! stay in the project. `workspaces/list` and the status say what the
//! workspaces take on disk and which went stale; `workspaces/prune` with
//! `stale` deletes those.

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use common::{LIMIT, Server, content_text, fits, provider, text};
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

/// A throw-away home with the git repository `app` (a.txt, c.txt) and a
/// config that keeps workspaces in the home, plus `more` config lines.
fn world(more: &str) -> (tempfile::TempDir, PathBuf, PathBuf) {
  let tmp = tempfile::tempdir().unwrap();
  let home = chook_core::paths::canonical(tmp.path()).unwrap();
  let app = home.join("app");
  std::fs::create_dir_all(&app).unwrap();
  tgit(&app, &["init", "-q", "-b", "main"]);
  tgit(&app, &["config", "user.name", "Test Person"]);
  tgit(&app, &["config", "user.email", "test@example.com"]);
  tgit(&app, &["config", "commit.gpgsign", "false"]);
  tgit(&app, &["config", "core.autocrlf", "false"]);
  std::fs::write(app.join("a.txt"), "alpha\n").unwrap();
  std::fs::write(app.join("c.txt"), "gamma\n").unwrap();
  tgit(&app, &["add", "-A"]);
  tgit(&app, &["commit", "-q", "-m", "initial"]);
  // Workspaces live in the home: written as a TOML literal string.
  let ws = home.join("ws").display().to_string();
  std::fs::write(
    home.join("config.toml"),
    format!("workspaces_dir = '{ws}'\n{more}"),
  )
  .unwrap();
  (tmp, home, app)
}

fn is_helper(req: &Value) -> bool {
  req["messages"][0]["content"]
    .as_str()
    .is_some_and(|s| s.contains("You are a helper agent"))
}

/// The first user message: a helper's task.
fn task(req: &Value) -> String {
  req["messages"]
    .as_array()
    .into_iter()
    .flatten()
    .find(|m| m["role"] == "user")
    .map(content_text)
    .unwrap_or_default()
}

fn results(req: &Value) -> usize {
  req["messages"]
    .as_array()
    .into_iter()
    .flatten()
    .filter(|m| m["role"] == "tool")
    .count()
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

/// The result of tool call `id` in any request.
fn tool_result(reqs: &[Value], id: &str) -> String {
  for req in reqs {
    for m in req["messages"].as_array().into_iter().flatten() {
      if m["role"] == "tool" && m["tool_call_id"] == id {
        return content_text(m);
      }
    }
  }
  panic!("no tool result for {id}")
}

/// What the helpers do, by their task: FIX and KEEP change a file, LOOK
/// changes nothing, SLOW waits at the gate first.
fn helper_answer(req: &Value, gate: &AtomicBool) -> Vec<Value> {
  let task = task(req);
  let first = results(req) == 0;
  let edit = |id: &str, path: &str, old: &str, new: &str| {
    calls(&[(
      id,
      "edit_file",
      json!({"path": path, "old_text": old, "new_text": new}),
    )])
  };
  match task.as_str() {
    "SLOW" => {
      let deadline = Instant::now() + LIMIT;
      while !gate.load(Ordering::SeqCst) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(20));
      }
      text("Slow and done.")
    }
    "FIX" if first => edit("f1", "a.txt", "alpha", "alpha fixed"),
    "KEEP" if first => edit("k1", "c.txt", "gamma", "gamma kept"),
    _ => text("Done."),
  }
}

/// Reads a turn's events to its end; approvals are answered by `answer`
/// (the `approval/answer` params) and collected.
fn finish_turn(
  server: &mut Server,
  answer: &mut dyn FnMut(&Value) -> Value,
) -> (Vec<Value>, Vec<Value>) {
  let mut events = Vec::new();
  let mut asked = Vec::new();
  let deadline = Instant::now() + LIMIT;
  loop {
    assert!(Instant::now() < deadline, "the turn never finished");
    let msg = server.next();
    if msg["method"] != "event" {
      continue;
    }
    let event = msg["params"].clone();
    match event["type"].as_str().unwrap_or("") {
      "approval_requested" => {
        let params = answer(&event);
        server.send("approval/answer", params);
        asked.push(event.clone());
      }
      "turn_finished" => {
        assert_eq!(event["outcome"], "answer", "{event}");
        events.push(event);
        return (events, asked);
      }
      _ => {}
    }
    events.push(event);
  }
}

/// The workspace of `list` with short name `short`.
fn find<'a>(list: &'a Value, short: &str) -> &'a Value {
  list["workspaces"]
    .as_array()
    .unwrap()
    .iter()
    .find(|w| w["short_name"] == short)
    .unwrap_or_else(|| panic!("no workspace {short}: {list:#}"))
}

/// `workspaces/list` until every size is measured.
fn measured(server: &mut Server) -> Value {
  let deadline = Instant::now() + LIMIT;
  loop {
    let list = server.ok("workspaces/list", json!({}));
    fits("workspace-list.json", &list);
    if list["disk_pending"] == false {
      return list;
    }
    assert!(Instant::now() < deadline, "sizes never measured: {list:#}");
    thread::sleep(Duration::from_millis(100));
  }
}

#[test]
fn helpers_are_dropped_cleaned_up_and_pruned_when_stale() {
  let (_tmp, home, app) = world("[helpers]\nkeep_merged = true\n");
  let gate = Arc::new(AtomicBool::new(false));
  let open = Arc::clone(&gate);
  let (url, seen) = provider(move |req| {
    if is_helper(req) {
      return helper_answer(req, &open);
    }
    match results(req) {
      // SLOW first, so that it holds a slot while the rest work.
      0 => calls(&[
        (
          "s_slow",
          "spawn_agent",
          json!({"task": "SLOW", "short_name": "slow"}),
        ),
        (
          "s_fix",
          "spawn_agent",
          json!({"task": "FIX", "short_name": "fix"}),
        ),
        (
          "s_look",
          "spawn_agent",
          json!({"task": "LOOK", "short_name": "look"}),
        ),
        (
          "s_keep",
          "spawn_agent",
          json!({"task": "KEEP", "short_name": "keep"}),
        ),
      ]),
      4 => calls(&[
        ("d_slow", "drop_agent", json!({"name": "slow"})),
        (
          "wait",
          "wait_agents",
          json!({"names": ["fix", "look", "keep"]}),
        ),
      ]),
      6 => calls(&[("merge", "request_merge", json!({"name": "fix"}))]),
      7 => calls(&[("d_fix", "drop_agent", json!({"name": "fix"}))]),
      8 => calls(&[("d_keep", "drop_agent", json!({"name": "keep"}))]),
      9 => calls(&[("clean", "cleanup_agents", json!({}))]),
      _ => text("Cleaned up."),
    }
  });
  let flags = [
    "--mode",
    "auto-edit",
    "--allow",
    "spawn",
    "--allow",
    "merge",
  ];
  let mut server = Server::start(&home, &app, &url, &flags);
  server.ok("turn/send", json!({"text": "go"}));
  let (_, asked) = finish_turn(&mut server, &mut |e| {
    assert_eq!(e["verb"], "drop it?", "only dropping keep asks: {e:#}");
    json!({"id": e["id"], "decision": "no"})
  });
  let reqs: Vec<Value> = seen
    .lock()
    .unwrap()
    .iter()
    .filter(|r| !is_helper(r))
    .cloned()
    .collect();
  let names: Vec<String> = reqs[0]["tools"]
    .as_array()
    .unwrap()
    .iter()
    .filter_map(|t| t["function"]["name"].as_str().map(String::from))
    .collect();
  assert!(names.contains(&"drop_agent".to_string()), "{names:?}");
  assert!(names.contains(&"cleanup_agents".to_string()), "{names:?}");
  let system = reqs[0]["messages"][0]["content"].as_str().unwrap();
  assert!(system.contains("call cleanup_agents"), "{system}");
  assert!(system.contains("keeps merged"), "{system}");

  // A helper that still works is never dropped.
  let slow = tool_result(&reqs, "d_slow");
  assert!(slow.starts_with("Not dropped:"), "{slow}");
  assert!(slow.contains("is still"), "{slow}");
  // Merged: dropped without a question.
  let fixed = tool_result(&reqs, "d_fix");
  assert!(fixed.starts_with("Dropped `fix`"), "{fixed}");
  // Unmerged work: asked, declined, kept.
  assert_eq!(asked.len(), 1, "{asked:#?}");
  let q = &asked[0];
  assert_eq!(q["class"], "helpers");
  assert!(
    q["summary"].as_str().unwrap().contains("never merged"),
    "{q:#}"
  );
  assert!(q["diff"].as_str().unwrap().contains("+gamma kept"), "{q:#}");
  let kept = tool_result(&reqs, "d_keep");
  assert!(kept.contains("declined"), "{kept}");
  assert!(kept.contains("stay as they are"), "{kept}");
  // Cleanup: look (nothing changed) goes, keep is named, slow is busy.
  let clean = tool_result(&reqs, "clean");
  assert!(clean.contains("Deleted the workspaces of look"), "{clean}");
  assert!(clean.contains("`keep` keeps its unmerged work"), "{clean}");
  assert!(!clean.contains("slow"), "{clean}");

  let list = measured(&mut server);
  assert_eq!(find(&list, "fix")["state"], "dropped");
  assert_eq!(find(&list, "look")["state"], "dropped");
  let keep = find(&list, "keep").clone();
  assert_eq!(keep["state"], "done");
  assert_eq!(keep["stale"], false);
  let keep_dir = home.join("ws").join(keep["name"].as_str().unwrap());
  assert!(keep_dir.is_dir());
  // The merge brought fix's change in.
  assert_eq!(
    std::fs::read_to_string(app.join("a.txt")).unwrap(),
    "alpha fixed\n"
  );

  // Sizes: each workspace with a folder, and their sum.
  gate.store(true, Ordering::SeqCst);
  let deadline = Instant::now() + LIMIT;
  let list = loop {
    let list = measured(&mut server);
    if find(&list, "slow")["live"] == false {
      break list;
    }
    assert!(Instant::now() < deadline, "slow never finished");
    thread::sleep(Duration::from_millis(100));
  };
  let sizes: Vec<u64> = list["workspaces"]
    .as_array()
    .unwrap()
    .iter()
    .filter(|w| w["state"] != "dropped")
    .map(|w| w["disk_bytes"].as_u64().expect("a size"))
    .collect();
  assert_eq!(sizes.len(), 2, "{list:#}");
  assert!(sizes.iter().all(|b| *b > 1000), "{sizes:?}");
  assert_eq!(list["disk_bytes"], sizes.iter().sum::<u64>());
  assert_eq!(list["stale_days"], 14);
  assert_eq!(list["keep_merged"], true);

  // keep untouched for a month: stale, in the list and the status.
  let record = home
    .join("ws/.registry")
    .join(format!("{}.json", keep["name"].as_str().unwrap()));
  let mut meta: Value =
    serde_json::from_str(&std::fs::read_to_string(&record).unwrap()).unwrap();
  let old = (chrono::Local::now() - chrono::Duration::days(30)).to_rfc3339();
  meta["updated"] = json!(old);
  meta["finished"] = json!(old);
  std::fs::write(&record, meta.to_string()).unwrap();
  let list = measured(&mut server);
  assert_eq!(find(&list, "keep")["stale"], true);
  assert_eq!(find(&list, "slow")["stale"], false);
  let status = server.ok("status", json!({}));
  fits("status.json", &status);
  let usage = &status["workspaces"];
  assert_eq!(usage["stale"], json!(["keep"]), "{status:#}");
  assert_eq!(usage["count"], 2);
  assert_eq!(usage["disk_bytes"], list["disk_bytes"]);

  // Pruning the stale ones deletes keep, unmerged work and all.
  let params = json!({"stale": true});
  fits("workspace-prune-params.json", &params);
  let pruned = server.ok("workspaces/prune", params);
  fits("workspace-pruned.json", &pruned);
  assert_eq!(pruned["dropped"], json!([keep["name"]]), "{pruned:#}");
  assert!(pruned["freed_bytes"].as_u64().unwrap() > 1000, "{pruned:#}");
  assert!(!keep_dir.exists());
  let list = measured(&mut server);
  assert_eq!(find(&list, "keep")["state"], "dropped");
  assert_eq!(find(&list, "slow")["state"], "done");
}

#[test]
fn a_merged_helper_goes_with_the_merge_and_its_commits_stay() {
  let (_tmp, home, app) = world("");
  let never = Arc::new(AtomicBool::new(true));
  let (url, seen) = provider(move |req| {
    if is_helper(req) {
      return helper_answer(req, &never);
    }
    match results(req) {
      0 => calls(&[(
        "s_fix",
        "spawn_agent",
        json!({"task": "FIX", "short_name": "fix"}),
      )]),
      1 => calls(&[("wait", "wait_agents", json!({}))]),
      2 => calls(&[("merge", "request_merge", json!({"name": "fix"}))]),
      _ => text("Merged."),
    }
  });
  let flags = [
    "--mode",
    "auto-edit",
    "--allow",
    "spawn",
    "--allow",
    "merge",
  ];
  let mut server = Server::start(&home, &app, &url, &flags);
  server.ok("turn/send", json!({"text": "go"}));
  let (events, asked) = finish_turn(&mut server, &mut |e| {
    panic!("nothing asks here: {e:#}");
  });
  assert!(asked.is_empty());
  let reqs: Vec<Value> = seen.lock().unwrap().clone();
  let merged = tool_result(&reqs, "merge");
  assert!(merged.contains("deleted after the merge"), "{merged}");
  assert!(merged.contains("freed "), "{merged}");
  assert!(merged.contains("its commits stay"), "{merged}");
  let notices: Vec<String> = events
    .iter()
    .filter(|e| e["type"] == "notice")
    .map(|e| e["text"].as_str().unwrap_or("").to_string())
    .collect();
  assert!(
    notices
      .iter()
      .any(|n| n.starts_with("deleted workspace app-")),
    "{notices:?}"
  );

  let list = server.ok("workspaces/list", json!({}));
  let fix = find(&list, "fix");
  assert_eq!(fix["state"], "dropped");
  assert!(fix["disk_bytes"].is_null());
  assert!(!home.join("ws").join(fix["name"].as_str().unwrap()).exists());
  assert_eq!(list["keep_merged"], false);
  // The helper's commit is the merge's second parent, no branch needed;
  // its subject names the helper and its task, the attribution follows.
  assert_eq!(
    tgit(&app, &["log", "-1", "--format=%s", "HEAD^2"]),
    "fix: FIX"
  );
  assert!(
    tgit(&app, &["log", "-1", "--format=%b", "HEAD^2"])
      .ends_with("(chook subagent, m)")
  );
  assert_eq!(
    tgit(&app, &["log", "-1", "--format=%b", "HEAD"]),
    "fix: FIX (m)"
  );
  assert_eq!(
    tgit(&app, &["for-each-ref", "--format=%(refname)"]),
    "refs/heads/main"
  );
  assert_eq!(
    std::fs::read_to_string(app.join("a.txt")).unwrap(),
    "alpha fixed\n"
  );
}

#[test]
fn in_yolo_unmerged_work_is_dropped_and_a_copy_kept() {
  let (_tmp, home, app) = world("");
  let never = Arc::new(AtomicBool::new(true));
  let (url, seen) = provider(move |req| {
    if is_helper(req) {
      return helper_answer(req, &never);
    }
    match results(req) {
      0 => calls(&[(
        "s_keep",
        "spawn_agent",
        json!({"task": "KEEP", "short_name": "keep"}),
      )]),
      1 => calls(&[("wait", "wait_agents", json!({}))]),
      2 => calls(&[("d_keep", "drop_agent", json!({"name": "keep"}))]),
      _ => text("Dropped."),
    }
  });
  let mut server = Server::start(&home, &app, &url, &["--mode", "yolo"]);
  server.ok("turn/send", json!({"text": "go"}));
  let (events, asked) = finish_turn(&mut server, &mut |e| {
    panic!("yolo asks nothing: {e:#}");
  });
  assert!(asked.is_empty());
  let reqs: Vec<Value> = seen.lock().unwrap().clone();
  let dropped = tool_result(&reqs, "d_keep");
  assert!(dropped.starts_with("Dropped `keep`"), "{dropped}");
  assert!(
    dropped.contains("chook keeps a copy for 14 days in"),
    "{dropped}"
  );
  let warned = events.iter().any(|e| {
    e["type"] == "notice"
      && e["text"]
        .as_str()
        .is_some_and(|t| t.contains("discarded keep's unmerged work"))
  });
  assert!(warned, "{events:#?}");
  let list = server.ok("workspaces/list", json!({}));
  let keep = find(&list, "keep");
  assert_eq!(keep["state"], "dropped");
  let name = keep["name"].as_str().unwrap().to_string();
  assert!(!home.join("ws").join(&name).exists());

  // The copy: one folder with a bundle of the helper's commit and a
  // README that says how to get it back.
  let kept: Vec<PathBuf> = std::fs::read_dir(home.join("data/discarded"))
    .expect("a folder for the copies")
    .flatten()
    .map(|e| e.path())
    .collect();
  assert_eq!(kept.len(), 1, "{kept:?}");
  assert!(
    kept[0]
      .file_name()
      .unwrap()
      .to_string_lossy()
      .starts_with(&format!("{name}-")),
    "{kept:?}"
  );
  let readme = std::fs::read_to_string(kept[0].join("README.txt")).unwrap();
  assert!(readme.contains("git fetch"), "{readme}");
  let bundle = kept[0].join("app.bundle");
  assert!(bundle.is_file(), "{readme}");
  // The project gets the work back from the bundle.
  let target = format!("HEAD:refs/heads/{name}");
  tgit(&app, &["fetch", "-q", bundle.to_str().unwrap(), &target]);
  assert_eq!(
    tgit(&app, &["show", &format!("{name}:c.txt")]),
    "gamma kept"
  );
}

/// A helper runs in yolo for its tools whatever the user's mode, so its
/// question whether to run a command again with the network goes to the
/// parent; in yolo the parent answers it itself (Linux, where each
/// command gets its own network).
#[cfg(target_os = "linux")]
#[test]
fn in_yolo_a_helpers_network_question_is_answered_without_the_user() {
  let (_tmp, home, app) =
    world("[run]\nnetwork = \"none\"\nnetwork_commands = []\n");
  let base = Arc::new(std::sync::Mutex::new(String::new()));
  let at = Arc::clone(&base);
  let (url, seen) = provider(move |req| {
    if is_helper(req) {
      if results(req) == 0 {
        let base = at.lock().unwrap().trim_end_matches("/v1").to_string();
        let command = format!("git ls-remote {base}/r.git");
        return calls(&[("net", "run_command", json!({"command": command}))]);
      }
      return text("Listed.");
    }
    match results(req) {
      0 => calls(&[(
        "s_net",
        "spawn_agent",
        json!({"task": "NET", "short_name": "net"}),
      )]),
      1 => calls(&[("wait", "wait_agents", json!({}))]),
      _ => text("Done."),
    }
  });
  *base.lock().unwrap() = url.clone();
  let mut server = Server::start_with(
    &home,
    &app,
    &url,
    &["--mode", "yolo"],
    &[],
    json!({"helper_approvals": true}),
  );
  server.ok("turn/send", json!({"text": "go"}));
  let (events, asked) = finish_turn(&mut server, &mut |e| {
    panic!("yolo asks nothing: {e:#}");
  });
  assert!(asked.is_empty());
  let flat = serde_json::to_string(&events).unwrap();
  assert!(
    !flat.contains("approval_requested"),
    "the client saw the helper's question: {events:#?}"
  );
  let said = events.iter().any(|e| {
    e["type"] == "notice"
      && e["text"].as_str().is_some_and(|t| {
        t.contains("failed for want of the network")
          && t.contains("without asking (yolo mode)")
      })
  });
  assert!(said, "{events:#?}");
  let reqs: Vec<Value> = seen.lock().unwrap().clone();
  let ran = tool_result(&reqs, "net");
  assert!(ran.contains("ran again"), "{ran}");
}

/// No tool calls of the helper since its last message: the first request
/// of a turn.
fn fresh_turn(req: &Value) -> bool {
  let msgs = req["messages"].as_array().cloned().unwrap_or_default();
  let last_user = msgs.iter().rposition(|m| m["role"] == "user");
  last_user.is_some_and(|i| msgs[i..].iter().all(|m| m["role"] != "tool"))
}

/// What the helpers of the lifecycle test do, by their task: FIX and
/// KEEP change a file (KEEP names its commit, and changes it again when
/// asked for its patch), OTHER writes a new file, LOOK changes nothing.
fn lifecycle_helper(req: &Value) -> Vec<Value> {
  let task = task(req);
  let asked = common::last_user(req);
  let fresh = fresh_turn(req);
  let edit = |id: &str, path: &str, old: &str, new: &str| {
    calls(&[(
      id,
      "edit_file",
      json!({"path": path, "old_text": old, "new_text": new}),
    )])
  };
  match task.as_str() {
    _ if asked.starts_with("Please print") && fresh => {
      edit("k2", "c.txt", "gamma kept", "gamma kept twice")
    }
    _ if asked.starts_with("Please print") => {
      text("Here is the patch:\n+gamma kept twice")
    }
    "FIX" if fresh => edit("f1", "a.txt", "alpha", "alpha fixed"),
    "KEEP" if fresh => edit("k1", "c.txt", "gamma", "gamma kept"),
    "KEEP" => text("Kept gamma.\n\nCommit: Keep gamma for later"),
    "OTHER" if fresh => calls(&[(
      "o1",
      "write_file",
      json!({"path": "new.txt", "content": "other\n"}),
    )]),
    _ => text("Done."),
  }
}

/// The notices among `events`.
fn notices(events: &[Value]) -> Vec<String> {
  events
    .iter()
    .filter(|e| e["type"] == "notice")
    .map(|e| e["text"].as_str().unwrap_or("").to_string())
    .collect()
}

/// Events until one notice contains `part` (or panics after a minute:
/// the start sends it right away).
fn notice_with(server: &mut Server, part: &str) -> String {
  let deadline = Instant::now() + Duration::from_secs(60);
  let mut seen = Vec::new();
  loop {
    assert!(
      Instant::now() < deadline,
      "no notice with {part}: {seen:#?}"
    );
    let Some(msg) = server.next_within(Duration::from_millis(500)) else {
      continue;
    };
    if msg["method"] == "event" && msg["params"]["type"] == "notice" {
      let text = msg["params"]["text"].as_str().unwrap_or("").to_string();
      if text.contains(part) {
        return text;
      }
      seen.push(text);
    }
  }
}

/// A clone's commits since the workspace started: their subjects.
fn subjects(clone: &Path, base: &str) -> String {
  tgit(clone, &["log", "--format=%s", &format!("{base}..HEAD")])
}

/// Sets back the times of a workspace's record by `hours`.
fn age_record(home: &Path, name: &str, hours: i64) {
  let record = home.join("ws/.registry").join(format!("{name}.json"));
  let mut meta: Value =
    serde_json::from_str(&std::fs::read_to_string(&record).unwrap()).unwrap();
  let old =
    (chrono::Local::now() - chrono::Duration::hours(hours)).to_rfc3339();
  meta["updated"] = json!(old);
  meta["finished"] = json!(old);
  std::fs::write(&record, meta.to_string()).unwrap();
}

/// A helper's whole life in one project (docs/subagents.md, "Cleaning
/// up"): at the end of an answer the workspace of a helper that changed
/// nothing goes, and so does one whose changes the project has already
/// (here applied by hand); unmerged work stays, with one commit whose
/// subject is the helper's own, not the orchestrator's message to it. The
/// orchestrator reads a helper's changes with agent_diff. At the next
/// start, workspaces of the earlier session go only when their work is
/// in the project; the one with unmerged work is listed, and `prune`
/// with `all` deletes it, keeping a copy.
#[test]
fn helpers_leave_no_workspace_behind_except_unmerged_work() {
  let (_tmp, home, app) = world("");
  let (url, seen) = provider(move |req| {
    if is_helper(req) {
      return lifecycle_helper(req);
    }
    if common::last_user(req) == "next" {
      return text("Ok.");
    }
    match results(req) {
      0 => calls(&[
        (
          "s_fix",
          "spawn_agent",
          json!({"task": "FIX", "short_name": "fix"}),
        ),
        (
          "s_look",
          "spawn_agent",
          json!({"task": "LOOK", "short_name": "look"}),
        ),
        (
          "s_keep",
          "spawn_agent",
          json!({"task": "KEEP", "short_name": "keep"}),
        ),
        (
          "s_other",
          "spawn_agent",
          json!({"task": "OTHER", "short_name": "other"}),
        ),
      ]),
      4 => calls(&[("w1", "wait_agents", json!({}))]),
      5 => calls(&[(
        "diff",
        "agent_diff",
        json!({"name": "keep", "file": "c.txt"}),
      )]),
      6 => calls(&[(
        "patch",
        "message_agent",
        json!({"name": "keep", "text": "Please print the full git patch of \
               your changes (`git diff`) in your response"}),
      )]),
      7 => calls(&[("w2", "wait_agents", json!({}))]),
      _ => text("Done."),
    }
  });
  let flags = ["--mode", "auto-edit", "--allow", "spawn"];
  let mut server = Server::start(&home, &app, &url, &flags);
  server.ok("turn/send", json!({"text": "go"}));
  let (events, asked) = finish_turn(&mut server, &mut |e| {
    panic!("nothing asks here: {e:#}");
  });
  assert!(asked.is_empty());
  let reqs: Vec<Value> = seen.lock().unwrap().clone();
  // The orchestrator reads keep's change itself, one file at a time.
  let diff = tool_result(&reqs, "diff");
  assert!(diff.starts_with("diff --git a/c.txt b/c.txt"), "{diff}");
  assert!(diff.contains("+gamma kept"), "{diff}");
  let patch = tool_result(&reqs, "patch");
  assert!(patch.contains("agent_diff shows them"), "{patch}");
  // look changed nothing: its workspace went at the end of the answer.
  let said = notices(&events);
  assert!(
    said.iter().any(
      |n| n.starts_with("deleted 1 helper workspace") && n.contains("look")
    ),
    "{said:#?}"
  );
  let list = server.ok("workspaces/list", json!({}));
  assert_eq!(find(&list, "look")["state"], "dropped");
  let ws_of = |list: &Value, short: &str| {
    home
      .join("ws")
      .join(find(list, short)["name"].as_str().unwrap())
  };
  for short in ["fix", "keep", "other"] {
    assert_eq!(find(&list, short)["state"], "done", "{list:#}");
    assert!(ws_of(&list, short).is_dir(), "{short}");
  }
  let base = find(&list, "keep")["repos"][0]["base_commit"]
    .as_str()
    .unwrap()
    .to_string();
  // One commit each, with a subject that says what it does: keep's own
  // line (kept through the turn that printed its patch), else the
  // helper's name and task.
  let keep_clone = ws_of(&list, "keep").join("app");
  assert_eq!(subjects(&keep_clone, &base), "Keep gamma for later");
  assert_eq!(
    tgit(&keep_clone, &["show", "HEAD:c.txt"]),
    "gamma kept twice"
  );
  let body = tgit(&keep_clone, &["log", "-1", "--format=%b"]);
  assert!(body.contains("(chook subagent, m)"), "{body}");
  assert!(!body.contains("Please"), "{body}");
  let fix_clone = ws_of(&list, "fix").join("app");
  assert_eq!(subjects(&fix_clone, &base), "fix: FIX");

  // The user applies fix's change by hand; at the end of the next
  // answer its workspace goes too.
  let fix_dir = ws_of(&list, "fix");
  std::fs::write(app.join("a.txt"), "alpha fixed\n").unwrap();
  tgit(&app, &["commit", "-q", "-am", "fix a by hand"]);
  server.ok("turn/send", json!({"text": "next"}));
  let (events, _) = finish_turn(&mut server, &mut |e| {
    panic!("nothing asks here: {e:#}");
  });
  let said = notices(&events);
  assert!(
    said
      .iter()
      .any(|n| n.contains("already has the changes of fix")),
    "{said:#?}"
  );
  assert!(!fix_dir.exists());
  let list = server.ok("workspaces/list", json!({}));
  assert_eq!(find(&list, "fix")["state"], "dropped");
  assert_eq!(find(&list, "keep")["state"], "done");
  let keep_dir = ws_of(&list, "keep");
  let other_dir = ws_of(&list, "other");
  let other_name = find(&list, "other")["name"].as_str().unwrap().to_string();
  let keep_name = find(&list, "keep")["name"].as_str().unwrap().to_string();
  drop(server);

  // Later, other's change reaches the project another way. At the next
  // start, the earlier session's other goes; keep stays and is named.
  std::fs::write(app.join("new.txt"), "other\n").unwrap();
  tgit(&app, &["add", "-A"]);
  tgit(&app, &["commit", "-q", "-m", "add new.txt"]);
  age_record(&home, &other_name, 2);
  age_record(&home, &keep_name, 2);
  let mut server = Server::start(&home, &app, &url, &flags);
  let note = notice_with(&mut server, "with unmerged work");
  assert!(note.starts_with("1 workspace with unmerged work"), "{note}");
  assert!(note.contains("keep"), "{note}");
  assert!(note.contains("/prune all"), "{note}");
  assert!(!other_dir.exists(), "other was not cleaned up");
  assert!(keep_dir.is_dir());
  let list = server.ok("workspaces/list", json!({}));
  assert_eq!(find(&list, "other")["state"], "dropped");
  let status = server.ok("status", json!({}));
  fits("status.json", &status);
  assert_eq!(
    status["workspaces"]["unmerged"],
    json!(["keep"]),
    "{status:#}"
  );

  // One command deletes the rest, keeping a copy of the unmerged work.
  let params = json!({"all": true});
  fits("workspace-prune-params.json", &params);
  let pruned = server.ok("workspaces/prune", params);
  fits("workspace-pruned.json", &pruned);
  assert_eq!(pruned["dropped"], json!([keep_name]), "{pruned:#}");
  assert!(!keep_dir.exists());
  let copies: Vec<PathBuf> = std::fs::read_dir(home.join("data/discarded"))
    .expect("a folder for the copies")
    .flatten()
    .map(|e| e.path())
    .collect();
  assert_eq!(copies.len(), 1, "{copies:?}");
  assert!(copies[0].join("app.bundle").is_file());
}

/// A read-only folder of the project is not copied into a helper's
/// workspace: the helper reads the folder itself, under the same name,
/// and cannot change it; only the writable repository is cloned.
#[test]
fn a_read_only_repository_is_read_where_it_is() {
  let (_tmp, home, app) = world("");
  let sdk = home.join("sdk");
  std::fs::create_dir_all(&sdk).unwrap();
  tgit(&sdk, &["init", "-q", "-b", "main"]);
  tgit(&sdk, &["config", "user.name", "Test Person"]);
  tgit(&sdk, &["config", "user.email", "test@example.com"]);
  tgit(&sdk, &["config", "commit.gpgsign", "false"]);
  std::fs::write(sdk.join("api.h"), "int sdk_answer(void);\n").unwrap();
  tgit(&sdk, &["add", "-A"]);
  tgit(&sdk, &["commit", "-q", "-m", "sdk"]);
  let (url, seen) = provider(move |req| {
    if is_helper(req) {
      return match results(req) {
        0 => calls(&[("r1", "read_file", json!({"path": "sdk/api.h"}))]),
        1 => calls(&[(
          "w1",
          "edit_file",
          json!({"path": "sdk/api.h", "old_text": "int", "new_text": "long"}),
        )]),
        2 => calls(&[(
          "e1",
          "edit_file",
          json!({"path": "app/a.txt", "old_text": "alpha",
                 "new_text": "alpha uses sdk"}),
        )]),
        _ => text("Read it.\nCommit: Use the sdk"),
      };
    }
    match results(req) {
      0 => calls(&[(
        "s",
        "spawn_agent",
        json!({"task": "READ", "short_name": "reader"}),
      )]),
      1 => calls(&[("w", "wait_agents", json!({}))]),
      _ => text("Done."),
    }
  });
  let sdk_arg = sdk.display().to_string();
  let flags = [
    "--mode",
    "auto-edit",
    "--allow",
    "spawn",
    "--add-dir-read-only",
    sdk_arg.as_str(),
  ];
  let mut server = Server::start(&home, &app, &url, &flags);
  server.ok("turn/send", json!({"text": "go"}));
  finish_turn(&mut server, &mut |e| panic!("nothing asks here: {e:#}"));
  let reqs: Vec<Value> = seen.lock().unwrap().clone();
  let helper: Vec<Value> =
    reqs.iter().filter(|r| is_helper(r)).cloned().collect();
  let read = tool_result(&helper, "r1");
  assert!(read.contains("int sdk_answer(void);"), "{read}");
  let write = tool_result(&helper, "w1");
  assert!(!write.contains("Edited"), "{write}");
  assert_eq!(
    std::fs::read_to_string(sdk.join("api.h")).unwrap(),
    "int sdk_answer(void);\n"
  );
  // The helper was told what is where.
  let first = task(&helper[0]);
  assert!(first.contains("`sdk/` (read-only"), "{first}");
  assert!(first.ends_with("READ"), "{first}");
  let list = server.ok("workspaces/list", json!({}));
  let w = find(&list, "reader");
  let dir = home.join("ws").join(w["name"].as_str().unwrap());
  assert!(dir.join("app/a.txt").is_file());
  assert!(!dir.join("sdk").exists(), "the read-only folder was copied");
  let repos = w["repos"].as_array().unwrap();
  let shared: Vec<&Value> =
    repos.iter().filter(|r| r["shared"] == true).collect();
  assert_eq!(shared.len(), 1, "{w:#}");
  assert_eq!(shared[0]["name"], "sdk");
  assert_eq!(w["files_changed"], 1, "{w:#}");
  let clone = dir.join("app");
  assert_eq!(tgit(&clone, &["log", "-1", "--format=%s"]), "Use the sdk");
}
