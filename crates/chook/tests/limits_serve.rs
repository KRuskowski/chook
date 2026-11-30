//! How long one question may keep the tools busy, through `chook serve
//! --stdio` (docs/agent.md, "Limits and loops"): at `[agent] max_rounds`
//! a client that asked for it gets `continue_requested` and answers with
//! `turn/continue`; going on gives another as many rounds, stopping asks
//! the model once more for a summary. A client that cannot ask, and a
//! helper, get the summary at once. The same call again and again gets
//! the model a nudge, then the question. In `yolo` mode the rounds go on
//! by themselves up to five times the limit, and a loop ends with the
//! summary instead of the question. Every event is checked against its
//! JSON Schema in docs/protocol/.

mod common;

use std::path::Path;
use std::time::Instant;

use common::{LIMIT, Server, fits, text, tool_call, tool_names, tool_results};
use serde_json::{Value, json};

/// One test at a time: each starts a whole session (sandbox, supervisor,
/// memory), which is slow on a busy machine; one after the other keeps
/// the load of the run down.
static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn serial() -> std::sync::MutexGuard<'static, ()> {
  ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the model is told when the work stops for a summary.
const SUM_UP: &str = "Do not call any more tools";

fn world(
  config: &str,
  files: usize,
) -> (tempfile::TempDir, std::path::PathBuf) {
  let home = tempfile::tempdir().unwrap();
  let project = home.path().join("app");
  std::fs::create_dir_all(&project).unwrap();
  for i in 0..files {
    std::fs::write(project.join(format!("f{i}.txt")), format!("file {i}\n"))
      .unwrap();
  }
  std::fs::write(home.path().join("config.toml"), config).unwrap();
  (home, project)
}

/// Reads another file each round, like a model looking through a
/// project, until it is asked to sum up.
fn explores(req: &Value) -> Vec<Value> {
  let results = tool_results(req);
  if results.last().is_some_and(|r| r.contains(SUM_UP)) {
    return text("Summary: I read the files so far.");
  }
  let n = results.len();
  tool_call(
    &format!("c{n}"),
    "read_file",
    json!({"path": format!("f{n}.txt")}),
  )
}

/// Reads the same file again and again, until asked to sum up.
fn circles(req: &Value) -> Vec<Value> {
  let results = tool_results(req);
  if results.last().is_some_and(|r| r.contains(SUM_UP)) {
    return text("Summary: I kept reading f0.txt.");
  }
  let n = results.len();
  tool_call(&format!("c{n}"), "read_file", json!({"path": "f0.txt"}))
}

fn start(
  home: &Path,
  project: &Path,
  url: &str,
  env: &[(&str, &str)],
  init: Value,
) -> (Server, Value) {
  Server::launch(home, project, url, &["--mode", "auto-edit"], env, init)
}

/// Reads events until one of type `kind`; returns it. Every event is
/// checked against the schema and kept in `events`.
fn until(server: &mut Server, events: &mut Vec<Value>, kind: &str) -> Value {
  let deadline = Instant::now() + LIMIT;
  loop {
    assert!(Instant::now() < deadline, "no {kind}: {events:#?}");
    let msg = server.next();
    if msg["method"] != "event" {
      continue;
    }
    let event = msg["params"].clone();
    fits("event.json", &event);
    events.push(event.clone());
    if event["type"] == kind {
      return event;
    }
    assert_ne!(event["type"], "turn_finished", "no {kind}: {events:#?}");
  }
}

fn send(server: &mut Server, text: &str) {
  server.send("turn/send", json!({"text": text}));
}

#[test]
fn a_question_at_the_limit_asks_and_goes_on_or_sums_up() {
  let _serial = serial();
  let (home, project) = world("[agent]\nmax_rounds = 3\n", 12);
  let (url, seen) = common::provider(explores);
  let (mut server, init) = start(
    home.path(),
    &project,
    &url,
    &[],
    json!({"continue_prompts": true}),
  );
  fits("initialize-result.json", &init);
  assert_eq!(init["capabilities"]["continue_prompts"], true);
  let mut events = Vec::new();
  send(&mut server, "look at the project");
  let asked = until(&mut server, &mut events, "continue_requested");
  assert_eq!(asked["reason"], "rounds");
  assert_eq!(asked["rounds"], 3);
  assert!(
    asked["text"]
      .as_str()
      .unwrap()
      .contains("used 3 rounds of tools on this question"),
    "{asked}"
  );
  assert_eq!(asked["more"], "another 3 rounds");
  assert_eq!(seen.lock().unwrap().len(), 3);
  let r = server.ok(
    "turn/continue",
    json!({"id": asked["id"], "keep_going": true}),
  );
  assert_eq!(r, json!({}));
  let resolved = until(&mut server, &mut events, "continue_resolved");
  assert_eq!(resolved["keep_going"], true);
  // Another three rounds each time, then the question again.
  let again = until(&mut server, &mut events, "continue_requested");
  assert_eq!(again["rounds"], 6);
  assert_eq!(seen.lock().unwrap().len(), 6);
  server.ok(
    "turn/continue",
    json!({"id": again["id"], "keep_going": true}),
  );
  let again = until(&mut server, &mut events, "continue_requested");
  assert_eq!(again["rounds"], 9);
  assert_eq!(seen.lock().unwrap().len(), 9);
  server.ok(
    "turn/continue",
    json!({"id": again["id"], "keep_going": false}),
  );
  let done = until(&mut server, &mut events, "turn_finished");
  assert_eq!(done["outcome"], "rounds", "{done}");
  assert_eq!(done["summarized"], true, "{done}");
  assert!(done.get("limit").is_none(), "{done}");
  assert_eq!(done["max_rounds"], 3);
  // One more request: the summary, with the tools still offered.
  let seen = seen.lock().unwrap();
  assert_eq!(seen.len(), 10);
  let last = tool_results(&seen[9]).pop().unwrap();
  assert!(last.contains("The user stopped the work"), "{last}");
  assert!(last.contains("after 9 rounds"), "{last}");
  assert!(!tool_names(&seen[9]).is_empty());
  // Different calls are no loop: no nudge on the way.
  for req in seen.iter() {
    for r in tool_results(req) {
      assert!(!r.contains("[chook: You"), "{r}");
    }
  }
  let answer: String = events
    .iter()
    .filter(|e| e["type"] == "assistant_delta")
    .map(|e| e["text"].as_str().unwrap_or(""))
    .collect();
  assert!(answer.contains("Summary: I read the files"), "{answer}");
  // A late answer is refused: no question waits any more.
  let reply = server.call(
    "turn/continue",
    json!({"id": asked["id"], "keep_going": true}),
    &mut Vec::new(),
  );
  assert!(
    reply["error"]["message"]
      .as_str()
      .unwrap()
      .contains("no question")
  );
}

#[test]
fn a_cancel_at_the_question_stops_the_turn() {
  let _serial = serial();
  let (home, project) = world("[agent]\nmax_rounds = 2\n", 4);
  let (url, seen) = common::provider(explores);
  let (mut server, _) = start(
    home.path(),
    &project,
    &url,
    &[],
    json!({"continue_prompts": true}),
  );
  let mut events = Vec::new();
  send(&mut server, "look");
  until(&mut server, &mut events, "continue_requested");
  server.ok("turn/cancel", json!({}));
  let resolved = until(&mut server, &mut events, "continue_resolved");
  assert_eq!(resolved["keep_going"], false);
  let done = until(&mut server, &mut events, "turn_finished");
  assert_eq!(done["outcome"], "stopped", "{done}");
  assert_eq!(seen.lock().unwrap().len(), 2);
}

#[test]
fn a_client_that_cannot_ask_gets_the_summary() {
  let _serial = serial();
  let (home, project) = world("[agent]\nmax_rounds = 2\n", 4);
  let (url, seen) = common::provider(explores);
  let (mut server, init) = start(home.path(), &project, &url, &[], json!({}));
  assert_eq!(init["capabilities"]["continue_prompts"], false);
  let events = server.turn(json!({"text": "look"}));
  for e in &events {
    fits("event.json", e);
  }
  assert!(common::of(&events, "continue_requested").is_empty());
  let warned = common::of(&events, "notice").iter().any(|n| {
    n["text"]
      .as_str()
      .unwrap()
      .contains("stopped after 2 rounds")
  });
  assert!(warned, "{events:#?}");
  let done = common::of(&events, "turn_finished")[0].clone();
  assert_eq!(done["outcome"], "rounds");
  assert_eq!(done["summarized"], true);
  let seen = seen.lock().unwrap();
  assert_eq!(seen.len(), 3);
  let last = tool_results(&seen[2]).pop().unwrap();
  assert!(last.contains("chook stopped the work"), "{last}");
}

#[test]
fn tools_called_instead_of_the_summary_do_not_run() {
  let _serial = serial();
  let (home, project) = world("[agent]\nmax_rounds = 1\n", 4);
  // A model that wants to go on: asked without tools, it answers.
  let (url, seen) = common::provider(|req| {
    if tool_names(req).is_empty() {
      return text("Summary without tools.");
    }
    let n = tool_results(req).len();
    tool_call(&format!("c{n}"), "read_file", json!({"path": "f1.txt"}))
  });
  let (mut server, _) = start(home.path(), &project, &url, &[], json!({}));
  let events = server.turn(json!({"text": "look"}));
  let done = common::of(&events, "turn_finished")[0].clone();
  assert_eq!(done["summarized"], true, "{done}");
  let seen = seen.lock().unwrap();
  assert_eq!(seen.len(), 3);
  // The call made in place of the summary was not run.
  let results = tool_results(&seen[1]);
  assert_eq!(results.len(), 1);
  assert!(tool_names(&seen[2]).is_empty());
  let flat = serde_json::to_string(&seen[2]).unwrap();
  assert!(
    flat.contains("Not run: chook stopped the tool calls"),
    "{flat}"
  );
}

#[test]
fn the_same_call_again_gets_a_nudge_then_the_question() {
  let _serial = serial();
  let (home, project) = world("", 2);
  let (url, seen) = common::provider(circles);
  let (mut server, _) = start(
    home.path(),
    &project,
    &url,
    &[],
    json!({"continue_prompts": true}),
  );
  let mut events = Vec::new();
  send(&mut server, "look");
  let asked = until(&mut server, &mut events, "continue_requested");
  assert_eq!(asked["reason"], "loop", "{asked}");
  assert!(
    asked["text"].as_str().unwrap().contains("going in circles"),
    "{asked}"
  );
  {
    let seen = seen.lock().unwrap();
    // Three calls, the third with the nudge; the fourth asks.
    assert_eq!(seen.len(), 4);
    let results = tool_results(&seen[3]);
    assert!(!results[1].contains("[chook:"), "{results:?}");
    assert!(
      results[2].contains("You already made this exact call 2 times"),
      "{results:?}"
    );
    assert!(results[2].contains("same each time"), "{results:?}");
  }
  let nudged = common::of(&events, "notice")
    .iter()
    .any(|n| n["text"].as_str().unwrap().contains("told it to change"));
  assert!(nudged, "{events:#?}");
  server.ok(
    "turn/continue",
    json!({"id": asked["id"], "keep_going": false}),
  );
  let done = until(&mut server, &mut events, "turn_finished");
  assert_eq!(done["outcome"], "rounds", "{done}");
  assert_eq!(done["limit"], "loop", "{done}");
  assert_eq!(done["summarized"], true, "{done}");
  let seen = seen.lock().unwrap();
  assert_eq!(seen.len(), 5);
  let last = tool_results(&seen[4]).pop().unwrap();
  assert!(last.contains("kept making the same calls"), "{last}");
}

#[test]
fn a_helper_stops_with_a_summary_and_reports_it() {
  let _serial = serial();
  let (home, project) = world("[agent]\nmax_rounds = 2\n", 4);
  let (url, seen) = common::provider(explores);
  // A helper never asks, even for a client that would.
  let (mut server, init) = start(
    home.path(),
    &project,
    &url,
    &[("CHOOK_SUBAGENT", "1")],
    json!({"continue_prompts": true, "list_models": false}),
  );
  assert_eq!(init["capabilities"]["continue_prompts"], false);
  let events = server.turn(json!({"text": "look"}));
  for e in &events {
    fits("event.json", e);
  }
  assert!(common::of(&events, "continue_requested").is_empty());
  let report = common::of(&events, "team_call")
    .into_iter()
    .find(|c| c["tool"] == "report")
    .expect("a report to the orchestrator")
    .clone();
  let args: Value =
    serde_json::from_str(report["arguments"].as_str().unwrap()).unwrap();
  assert_eq!(args["kind"], "warning");
  assert!(
    args["text"].as_str().unwrap().contains("message_agent"),
    "{args}"
  );
  let done = common::of(&events, "turn_finished")[0].clone();
  assert_eq!(done["summarized"], true, "{done}");
  let seen = seen.lock().unwrap();
  assert_eq!(seen.len(), 3);
  let last = tool_results(&seen[2]).pop().unwrap();
  assert!(
    last.contains("the orchestrator can send you a message"),
    "{last}"
  );
}

#[test]
fn in_yolo_the_rounds_go_on_up_to_five_times_the_limit() {
  let _serial = serial();
  let (home, project) = world("[agent]\nmax_rounds = 2\n", 14);
  let (url, seen) = common::provider(explores);
  let (mut server, _) = Server::launch(
    home.path(),
    &project,
    &url,
    &["--mode", "yolo"],
    &[],
    json!({"continue_prompts": true}),
  );
  let mut events = Vec::new();
  send(&mut server, "look at the project");
  // No question at 2, 4, 6 or 8 rounds: the first comes at 10.
  let asked = until(&mut server, &mut events, "continue_requested");
  assert_eq!(asked["reason"], "rounds");
  assert_eq!(asked["rounds"], 10, "{asked}");
  assert_eq!(seen.lock().unwrap().len(), 10);
  let went_on: Vec<&str> = common::of(&events, "notice")
    .iter()
    .filter_map(|n| n["text"].as_str())
    .filter(|t| t.contains("going on without asking (yolo mode)"))
    .collect();
  assert_eq!(went_on.len(), 4, "{events:#?}");
  assert!(went_on[0].contains("up to 10 rounds"), "{went_on:?}");
  // Going on there: another ten rounds before the next question.
  server.ok(
    "turn/continue",
    json!({"id": asked["id"], "keep_going": true}),
  );
  until(&mut server, &mut events, "continue_resolved");
  // Only 14 files: the model reads past them and its calls fail, which
  // is no loop either; the next question comes at 20.
  let again = until(&mut server, &mut events, "continue_requested");
  assert_eq!(again["rounds"], 20, "{again}");
  server.ok(
    "turn/continue",
    json!({"id": again["id"], "keep_going": false}),
  );
  let done = until(&mut server, &mut events, "turn_finished");
  assert_eq!(done["outcome"], "rounds", "{done}");
  assert_eq!(done["summarized"], true, "{done}");
}

#[test]
fn in_yolo_going_in_circles_ends_with_a_summary_without_a_question() {
  let _serial = serial();
  let (home, project) = world("", 2);
  let (url, seen) = common::provider(circles);
  let (mut server, _) = Server::launch(
    home.path(),
    &project,
    &url,
    &["--mode", "yolo"],
    &[],
    json!({"continue_prompts": true}),
  );
  let mut events = Vec::new();
  send(&mut server, "look");
  let done = until(&mut server, &mut events, "turn_finished");
  assert!(common::of(&events, "continue_requested").is_empty());
  assert_eq!(done["outcome"], "rounds", "{done}");
  assert_eq!(done["limit"], "loop", "{done}");
  assert_eq!(done["summarized"], true, "{done}");
  let stopped = common::of(&events, "notice").iter().any(|n| {
    n["text"]
      .as_str()
      .unwrap()
      .contains("stopped: the model kept making the same calls")
  });
  assert!(stopped, "{events:#?}");
  let seen = seen.lock().unwrap();
  // The nudge first (third call), the stop at the next loop.
  assert_eq!(seen.len(), 5);
  let last = tool_results(&seen[4]).pop().unwrap();
  assert!(last.contains("chook stopped the work"), "{last}");
  assert!(last.contains("kept making the same calls"), "{last}");
}
