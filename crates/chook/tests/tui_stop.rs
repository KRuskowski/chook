//! Esc on a real terminal while the main agent waits for its helpers:
//! the answer and the helper both stop, a line says so, and the model is
//! not asked again. Esc and Ctrl+C on the empty box after the answer,
//! while only the helper works, stop the helper. In the inline layout and in the full screen (which
//! hosts the same chat). chook runs in a tmux server of the test's own
//! (`tmux -L`) against a scripted provider whose helper never answers.
//!
//! Skipped (with a note) where tmux is not installed.

#![cfg(unix)]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// How long the screen may take to show what a test waits for (a helper
/// starts slowly on a busy machine).
const LIMIT: Duration = Duration::from_secs(300);

/// A tmux server of this test's own; only it is ever killed.
struct Tmux {
  socket: String,
}

impl Tmux {
  fn run(&self, args: &[&str]) -> String {
    let out = Command::new("tmux")
      .args(["-L", &self.socket, "-f", "/dev/null"])
      .args(args)
      .env_remove("TMUX")
      .output()
      .expect("tmux");
    assert!(
      out.status.success(),
      "tmux {args:?}: {}",
      String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
  }

  fn screen(&self) -> Vec<String> {
    self
      .run(&["capture-pane", "-p", "-t", "chat"])
      .lines()
      .map(|l| l.trim_end().to_string())
      .collect()
  }

  /// Waits until the screen fits `ok`; returns it.
  fn wait(&self, what: &str, ok: impl Fn(&[String]) -> bool) -> Vec<String> {
    let deadline = Instant::now() + LIMIT;
    loop {
      let screen = self.screen();
      if ok(&screen) {
        return screen;
      }
      assert!(
        Instant::now() < deadline,
        "the screen never showed {what}:\n{}",
        screen.join("\n")
      );
      thread::sleep(Duration::from_millis(100));
    }
  }
}

impl Drop for Tmux {
  fn drop(&mut self) {
    let _ = Command::new("tmux")
      .args(["-L", &self.socket, "kill-server"])
      .env_remove("TMUX")
      .output();
  }
}

fn tmux_available() -> bool {
  Command::new("tmux")
    .arg("-V")
    .output()
    .is_ok_and(|o| o.status.success())
}

fn tgit(dir: &Path, args: &[&str]) {
  let out = Command::new("git")
    .arg("-C")
    .arg(dir)
    .args(args)
    .env("GIT_CONFIG_GLOBAL", "/dev/null")
    .env("GIT_CONFIG_NOSYSTEM", "1")
    .output()
    .expect("git");
  assert!(out.status.success(), "git {args:?}");
}

/// A home with a git project and a config that keeps the workspaces in
/// the home.
fn scratch(name: &str) -> PathBuf {
  let dir = std::env::temp_dir()
    .join(format!("chook-tui-stop-{name}-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  let project = dir.join("project");
  std::fs::create_dir_all(&project).unwrap();
  tgit(&project, &["init", "-q", "-b", "main"]);
  tgit(&project, &["config", "user.name", "Test Person"]);
  tgit(&project, &["config", "user.email", "test@example.com"]);
  tgit(&project, &["config", "commit.gpgsign", "false"]);
  std::fs::write(project.join("a.txt"), "alpha\n").unwrap();
  tgit(&project, &["add", "-A"]);
  tgit(&project, &["commit", "-q", "-m", "initial"]);
  std::fs::write(
    dir.join("config.toml"),
    format!(
      "fun = false\nworkspaces_dir = '{}'\n",
      dir.join("ws").display()
    ),
  )
  .unwrap();
  dir
}

/// Who asked the model, and the gate that holds the helper's answer.
#[derive(Default)]
struct Script {
  asked: Mutex<Vec<&'static str>>,
  release: AtomicBool,
}

impl Script {
  fn count(&self, who: &str) -> usize {
    self
      .asked
      .lock()
      .unwrap()
      .iter()
      .filter(|w| **w == who)
      .count()
  }

  fn wait_for(&self, who: &str, n: usize) {
    let deadline = Instant::now() + LIMIT;
    while self.count(who) < n {
      assert!(Instant::now() < deadline, "{who} never asked the model");
      thread::sleep(Duration::from_millis(20));
    }
  }
}

fn call(id: &str, name: &str, args: Value) -> Vec<Value> {
  vec![
    json!({"tool_calls": [{"index": 0, "id": id, "type": "function",
    "function": {"name": name, "arguments": args.to_string()}}]}),
  ]
}

/// The main agent starts helper `alpha` and waits for it (`wait`), or
/// ends its answer with alpha at work; the helper's model never answers
/// while the test runs.
fn provider(script: &Arc<Script>, wait: bool) -> String {
  let s = Arc::clone(script);
  let (url, _) = common::provider(move |req| {
    let system = req["messages"][0]["content"].as_str().unwrap_or("");
    if system.contains("You are a helper agent") {
      s.asked.lock().unwrap().push("alpha");
      let deadline = Instant::now() + LIMIT;
      while !s.release.load(Ordering::SeqCst) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(50));
      }
      return common::text("done");
    }
    s.asked.lock().unwrap().push("main");
    match common::tool_results(req).len() {
      0 => call(
        "s1",
        "spawn_agent",
        json!({"task": "task alpha", "short_name": "alpha"}),
      ),
      1 if wait => call("w1", "wait_agents", json!({})),
      1 => common::text("Alpha is at work."),
      _ => common::text("I went on after the stop."),
    }
  });
  url
}

/// chook in a tmux window of 100 by 40, in the inline layout or the
/// full screen.
fn start(name: &str, home: &Path, url: &str, inline: bool) -> Tmux {
  let tmux = Tmux {
    socket: format!("chook-stop-{name}-{}", std::process::id()),
  };
  let mut args: Vec<String> = [
    "new-session",
    "-d",
    "-s",
    "chat",
    "-x",
    "100",
    "-y",
    "40",
    "-c",
  ]
  .iter()
  .map(|s| s.to_string())
  .collect();
  args.push(home.join("project").display().to_string());
  args.extend(["env".to_string(), "-i".to_string()]);
  for (k, v) in [
    ("PATH", std::env::var("PATH").unwrap_or_default()),
    ("HOME", home.display().to_string()),
    (
      "XDG_CONFIG_HOME",
      home.join("xdg-config").display().to_string(),
    ),
    ("XDG_DATA_HOME", home.join("xdg-data").display().to_string()),
    ("CHOOK_DATA_DIR", home.join("data").display().to_string()),
    (
      "CHOOK_CONFIG",
      home.join("config.toml").display().to_string(),
    ),
    ("CHOOK_API_KEY", "sk-test".to_string()),
    ("CHOOK_NO_MODEL_DOWNLOAD", "1".to_string()),
    ("CHOOK_ANIMATIONS", "off".to_string()),
    ("NO_COLOR", "1".to_string()),
    ("TERM", "xterm-256color".to_string()),
    ("LANG", "C.UTF-8".to_string()),
  ] {
    args.push(format!("{k}={v}"));
  }
  args.push(env!("CARGO_BIN_EXE_chook").to_string());
  for a in ["--url", url, "-m", "m", "--mode", "auto-edit"] {
    args.push(a.to_string());
  }
  args.extend(["--allow".to_string(), "spawn".to_string()]);
  if inline {
    args.push("--inline".to_string());
  }
  let refs: Vec<&str> = args.iter().map(String::as_str).collect();
  tmux.run(&refs);
  tmux.wait("the input box", |s| {
    s.iter().any(|l| l.contains("Ask anything"))
  });
  tmux
}

fn shows(s: &[String], text: &str) -> bool {
  s.iter().any(|l| l.contains(text))
}

/// Esc while the main agent waits for its helper stops both.
fn esc_stops_the_answer_and_the_helper(name: &str, inline: bool) {
  if !tmux_available() {
    eprintln!("tmux is not installed; the terminal test is skipped");
    return;
  }
  let home = scratch(name);
  let script = Arc::new(Script::default());
  let url = provider(&script, true);
  let tmux = start(name, &home, &url, inline);
  tmux.run(&["send-keys", "-t", "chat", "-l", "start a helper"]);
  tmux.run(&["send-keys", "-t", "chat", "Enter"]);
  // The main agent waits for alpha, which works.
  script.wait_for("main", 2);
  script.wait_for("alpha", 1);
  // The wait has no line of its own; it starts right after the answer.
  thread::sleep(Duration::from_millis(1500));

  tmux.run(&["send-keys", "-t", "chat", "Escape"]);
  let screen = tmux.wait("what was stopped", |s| {
    shows(s, "stopped: main agent + 1 helper (alpha)")
  });
  assert!(
    shows(&screen, "stays in their workspaces"),
    "{}",
    screen.join("\n")
  );
  tmux.wait("the idle box", |s| shows(s, "Ask anything"));
  // Nothing goes on by itself: the model is not asked again.
  thread::sleep(Duration::from_secs(3));
  assert_eq!(script.count("main"), 2, "the model went on after Esc");
  assert_eq!(script.count("alpha"), 1, "alpha started again");
  let screen = tmux.screen();
  assert!(
    !shows(&screen, "I went on after the stop."),
    "{}",
    screen.join("\n")
  );
  script.release.store(true, Ordering::SeqCst);
  tmux.run(&["send-keys", "-t", "chat", "C-d"]);
  drop(tmux);
  let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn esc_stops_the_answer_and_the_helper_inline() {
  esc_stops_the_answer_and_the_helper("inline", true);
}

#[test]
fn esc_stops_the_answer_and_the_helper_in_the_full_screen() {
  esc_stops_the_answer_and_the_helper("full", false);
}

/// The state of helper `alpha`'s workspace.
fn alpha_state(home: &Path) -> String {
  let meta = home.join("ws/project-task-alpha/workspace.json");
  std::fs::read_to_string(meta)
    .ok()
    .and_then(|t| serde_json::from_str::<Value>(&t).ok())
    .and_then(|m| m["state"].as_str().map(str::to_string))
    .unwrap_or_default()
}

/// The answer is done and only the helper works: `key` on the empty
/// box stops it.
fn key_stops_the_helpers_after_the_answer(name: &str, inline: bool, key: &str) {
  if !tmux_available() {
    eprintln!("tmux is not installed; the terminal test is skipped");
    return;
  }
  let home = scratch(name);
  let script = Arc::new(Script::default());
  let url = provider(&script, false);
  let tmux = start(name, &home, &url, inline);
  tmux.run(&["send-keys", "-t", "chat", "-l", "start a helper"]);
  tmux.run(&["send-keys", "-t", "chat", "Enter"]);
  tmux.wait("the answer", |s| shows(s, "Alpha is at work."));
  script.wait_for("alpha", 1);
  assert_eq!(alpha_state(&home), "running");
  tmux.wait("the idle box", |s| shows(s, "Ask anything"));

  tmux.run(&["send-keys", "-t", "chat", key]);
  let screen = tmux.wait("what was stopped", |s| {
    shows(s, "stopped: 1 helper (alpha)")
  });
  assert!(
    !shows(&screen, "main agent"),
    "the main agent did not work: {}",
    screen.join("\n")
  );
  let deadline = Instant::now() + LIMIT;
  while alpha_state(&home) != "interrupted" {
    assert!(
      Instant::now() < deadline,
      "alpha still works: {}",
      alpha_state(&home)
    );
    thread::sleep(Duration::from_millis(100));
  }
  // Nothing starts again; the chat stays open.
  thread::sleep(Duration::from_secs(3));
  assert_eq!(script.count("alpha"), 1, "alpha started again");
  assert_eq!(script.count("main"), 2, "the model was asked again");
  let screen = tmux.screen();
  assert!(shows(&screen, "Ask anything"), "{}", screen.join("\n"));
  script.release.store(true, Ordering::SeqCst);
  tmux.run(&["send-keys", "-t", "chat", "C-d"]);
  drop(tmux);
  let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn esc_stops_the_helpers_after_the_answer_inline() {
  key_stops_the_helpers_after_the_answer("idle-inline", true, "Escape");
}

#[test]
fn ctrl_c_stops_the_helpers_after_the_answer_in_the_full_screen() {
  key_stops_the_helpers_after_the_answer("idle-full", false, "C-c");
}
