//! Long conversations stay quick: `chook serve --resume` answers
//! `initialize` and `session/history` of a synthetic conversation shaped
//! like a long agent session (hundreds of tool calls with big file
//! contents) within generous bounds, and a turn with many tool rounds on
//! top of it takes about as long per round as in a new conversation.
//!
//! The bounds are loose (debug build, busy CI machines); what they catch
//! is work that grows with the conversation where it should not, which
//! took a minute and more.

mod common;

use std::path::Path;
use std::time::{Duration, Instant};

use common::{Server, provider, text, tool_call};
use serde_json::{Value, json};

/// A saved conversation of `messages` messages, about `bytes` long: a
/// question, then rounds of `read_file` with a file's text as the result,
/// now and then an answer, the next question.
fn synthetic(messages: usize, bytes: usize) -> Value {
  let calls = messages / 2;
  let per_result = bytes / calls.max(1);
  let line = "    let value = compute(input, &mut state); // a line of code\n";
  let file: String = line.repeat(per_result / line.len() + 1);
  let mut out = Vec::new();
  let mut n = 0;
  while out.len() < messages {
    if out.len() % 60 == 0 {
      out.push(json!({"role": "user",
        "content": format!("look at part {n} and fix what is wrong")}));
      continue;
    }
    n += 1;
    let id = format!("call_{n}");
    out.push(json!({"role": "assistant", "content": "", "model": "m",
      "tool_calls": [{"id": id, "type": "function", "function": {
        "name": "read_file",
        "arguments": format!("{{\"path\": \"src/part_{n}.rs\"}}")}}]}));
    out.push(json!({"role": "tool", "tool_call_id": id,
      "content": file.clone()}));
    if n % 25 == 0 {
      out.push(json!({"role": "assistant", "model": "m",
        "content": format!("Part {n} reads fine; **next** the tests.")}));
    }
  }
  out.truncate(messages);
  json!({
    "id": "2026-01-02_03-04-05",
    "created": "2026-01-02T03:04:05+01:00",
    "updated": "2026-01-02T04:04:05+01:00",
    "provider": "custom",
    "model": "m",
    "title": "a long session",
    "root": null,
    "system": null,
    "messages": out,
    "tasks": []
  })
}

/// Writes `conv` where `chook serve` in `home` finds it; returns its id.
fn store(home: &Path, conv: &Value) -> String {
  let dir = home.join("data").join("conversations");
  std::fs::create_dir_all(&dir).unwrap();
  let id = conv["id"].as_str().unwrap().to_string();
  let text = serde_json::to_string_pretty(conv).unwrap();
  std::fs::write(dir.join(format!("{id}.json")), text).unwrap();
  id
}

/// Starts `chook serve --resume` on a conversation of `messages` messages
/// and `bytes`; returns the time to `initialize` and to the history.
fn resume(messages: usize, bytes: usize) -> (Duration, Duration, usize) {
  let tmp = tempfile::tempdir().unwrap();
  let home = tmp.path().join("home");
  let project = tmp.path().join("project");
  std::fs::create_dir_all(&project).unwrap();
  let conv = synthetic(messages, bytes);
  let size = serde_json::to_string_pretty(&conv).unwrap().len();
  let id = store(&home, &conv);
  let (url, _) = provider(|_| text("ok"));
  let start = Instant::now();
  let mut s = Server::start(&home, &project, &url, &["--resume", &id]);
  let init = start.elapsed();
  let start = Instant::now();
  let history = s.ok("session/history", Value::Null);
  let shown = start.elapsed();
  assert_eq!(history["messages"].as_array().unwrap().len(), messages);
  eprintln!(
    "{messages} messages, {:.1} MB: initialize {init:?}, history {shown:?}",
    size as f64 / 1e6
  );
  (init, shown, size)
}

#[test]
fn a_long_conversation_resumes_quickly() {
  let (init, history, size) = resume(300, 1_500_000);
  assert!(size > 1_400_000, "{size}");
  assert!(init < Duration::from_secs(2), "initialize took {init:?}");
  assert!(history < Duration::from_secs(2), "history took {history:?}");
}

#[test]
fn a_very_long_conversation_stays_usable() {
  let (init, history, size) = resume(2000, 20_000_000);
  assert!(size > 19_000_000, "{size}");
  assert!(init < Duration::from_secs(10), "initialize took {init:?}");
  assert!(
    history < Duration::from_secs(10),
    "history took {history:?}"
  );
}

/// A turn of `rounds` tool rounds on top of `conv` (or a new
/// conversation); its time.
fn rounds(conv: Option<&Value>, rounds: usize) -> Duration {
  let tmp = tempfile::tempdir().unwrap();
  let home = tmp.path().join("home");
  let project = tmp.path().join("project");
  std::fs::create_dir_all(&project).unwrap();
  // A different file each round: the same call over and over would be
  // stopped as a loop, which is not what this test measures.
  for i in 0..rounds {
    std::fs::write(project.join(format!("a{i}.txt")), "x\n").unwrap();
  }
  let mut extra = vec!["--yes".to_string()];
  if let Some(c) = conv {
    extra.extend(["--resume".to_string(), store(&home, c)]);
  }
  let (url, _) = provider(move |req| {
    let since = req["messages"]
      .as_array()
      .unwrap()
      .iter()
      .rev()
      .take_while(|m| m["role"] != "user")
      .filter(|m| m["role"] == "tool")
      .count();
    if since < rounds {
      tool_call(
        &format!("r{since}"),
        "read_file",
        json!({"path": format!("a{since}.txt")}),
      )
    } else {
      text("done")
    }
  });
  let extra: Vec<&str> = extra.iter().map(String::as_str).collect();
  let mut s = Server::start(&home, &project, &url, &extra);
  let start = Instant::now();
  let events = s.turn(json!({"text": "go"}));
  let took = start.elapsed();
  let requests = common::of(&events, "request_started").len();
  assert_eq!(requests, rounds + 1);
  took
}

#[test]
fn tool_rounds_in_a_long_conversation_stay_quick() {
  let conv = synthetic(300, 1_500_000);
  let fresh = rounds(None, 10);
  let long = rounds(Some(&conv), 10);
  eprintln!("10 tool rounds: new conversation {fresh:?}, long one {long:?}");
  // Each round sends the whole conversation, so some more time is fair;
  // waiting for the disk or re-reading everything per round is not.
  assert!(
    long < fresh * 4 + Duration::from_secs(3),
    "new {fresh:?}, long {long:?}"
  );
}
