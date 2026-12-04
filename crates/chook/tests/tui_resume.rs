//! A continued conversation on a real terminal: chook runs in a tmux
//! server of the test's own (`tmux -L`) with saved conversations made
//! for the test, and the tests read the screen with `capture-pane`:
//!
//! - `chook --resume ID` in the full screen shows the conversation as it
//!   looked: the last question with its `›`, the tool calls of its turn
//!   and the last answer, and where it was compacted, the summary and
//!   the compaction's line (scrolled back to);
//! - of a long conversation the most recent part comes first; scrolling
//!   up brings the earlier parts, one after the other, without the view
//!   jumping; a search finds text from the very start;
//! - `/resume` of a conversation of 7 MB and 1,700 messages shows its
//!   last answer within the time budget (300 ms in an optimized build);
//! - inline, `chook -c` shows the recent part and says how to get the
//!   rest.
//!
//! Skipped (with a note) where tmux is not installed.

#![cfg(unix)]

mod common;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use common::{long_conversation, provider, save_conversation, text};

const LIMIT: Duration = Duration::from_secs(90);

const ID: &str = "2026-12-01_15-43-40";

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
      .map(str::to_string)
      .collect()
  }

  /// The pane with the terminal's own scrollback (the inline look).
  fn scrollback(&self) -> String {
    self.run(&["capture-pane", "-p", "-S", "-", "-t", "chat"])
  }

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
      thread::sleep(Duration::from_millis(50));
    }
  }

  fn keys(&self, keys: &[&str]) {
    let mut args = vec!["send-keys", "-t", "chat"];
    args.extend_from_slice(keys);
    self.run(&args);
  }

  fn type_text(&self, text: &str) {
    self.run(&["send-keys", "-t", "chat", "-l", text]);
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

/// A home of the test `name`'s own, with `conversation` saved in it.
fn scratch(name: &str, conversation: &serde_json::Value) -> PathBuf {
  let dir = std::env::temp_dir()
    .join(format!("chook-resume-{name}-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(dir.join("project")).unwrap();
  std::fs::write(dir.join("config.toml"), "fun = false\n").unwrap();
  save_conversation(&dir.join("data"), conversation);
  dir
}

/// chook with `args` in a window of 100 by 30, against a provider that
/// is never asked; None without tmux.
fn start(name: &str, home: &Path, args: &str) -> Option<Tmux> {
  if !tmux_available() {
    eprintln!("tmux is not installed; the terminal test is skipped");
    return None;
  }
  let (url, _) = provider(|_| text("not asked"));
  let tmux = Tmux {
    socket: format!("chook-resume-{name}-{}", std::process::id()),
  };
  let vars = [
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
  ];
  let mut env = String::from("env -i");
  for (k, v) in vars {
    env.push_str(&format!(" '{k}={v}'"));
  }
  let cmd = format!(
    "{env} '{}' --url '{url}' -m m --mode auto-edit {args}; sleep 60",
    env!("CARGO_BIN_EXE_chook")
  );
  let project = home.join("project").display().to_string();
  tmux.run(&[
    "new-session",
    "-d",
    "-s",
    "chat",
    "-x",
    "100",
    "-y",
    "30",
    "-c",
    &project,
    "sh",
    "-c",
    &cmd,
  ]);
  tmux.wait("the chat's box", |s| shows(s, "Ask anything"));
  Some(tmux)
}

fn shows(s: &[String], text: &str) -> bool {
  s.iter().any(|l| l.contains(text))
}

#[test]
fn the_full_screen_shows_a_resumed_conversation_as_it_looked() {
  let conv = long_conversation(ID, 3, 2, 0, true);
  let home = scratch("look", &conv);
  let Some(tmux) = start("look", &home, &format!("--resume {ID}")) else {
    return;
  };
  let screen = tmux.wait("the last answer", |s| {
    shows(s, "Final answer of turn 2: part 2 is done.")
  });
  let text = screen.join("\n");
  // The last turn: its calls as their lines with the end of their
  // output, the answer as Markdown, the recap's line under it.
  let call = text.find("● ran `cargo test -p part1`");
  let answer = text.find("Final answer of turn 2");
  assert!(call.is_some() && answer.is_some(), "{text}");
  assert!(call < answer, "{text}");
  assert!(text.contains("⎿ exit 0 · 1.2 s · 11 lines"), "{text}");
  assert!(text.contains("test case_10 ... ok"), "{text}");
  assert!(text.contains("● Turn 2"), "the heading, drawn: {text}");
  assert!(text.contains("continuing “a long session”"), "{text}");
  // Further up: its question with the mark, and where it was compacted,
  // the summary and the compaction's line.
  let mut seen = text;
  for _ in 0..12 {
    if seen.contains("The summary of turn 0.")
      && seen.contains("› Question 0: what about part 0?")
    {
      break;
    }
    tmux.keys(&["PPage"]);
    thread::sleep(Duration::from_millis(200));
    seen.push_str(&tmux.screen().join("\n"));
  }
  assert!(seen.contains("› Question 2: what about part 2?"), "{seen}");
  assert!(
    seen.contains("compacted the conversation: 145k tokens → 41k tokens"),
    "{seen}"
  );
  assert!(seen.contains("earlier part summarised"), "{seen}");
  assert!(seen.contains("The summary of turn 0."), "{seen}");
  assert!(seen.contains("› Question 0: what about part 0?"), "{seen}");
}

#[test]
fn scrolling_up_brings_the_earlier_parts_of_a_long_conversation() {
  let conv = long_conversation(ID, 38, 22, 0, false);
  let home = scratch("scroll", &conv);
  let Some(tmux) = start("scroll", &home, &format!("--resume {ID}")) else {
    return;
  };
  tmux.wait("the last answer", |s| shows(s, "Final answer of turn 37"));
  // Up a page at a time: each turn comes into view in its order, the
  // newer ones first, with no jump to the start.
  tmux.keys(&["PPage"]);
  let mut turn = 37;
  let deadline = Instant::now() + LIMIT;
  while turn > 33 {
    let screen = tmux.screen();
    let text = screen.join("\n");
    assert!(!text.contains("Question 0:"), "jumped to the start: {text}");
    if text.contains(&format!("Final answer of turn {}:", turn - 1)) {
      turn -= 1;
    }
    assert!(
      Instant::now() < deadline,
      "turn {} never came:\n{text}",
      turn - 1
    );
    tmux.keys(&["PPage"]);
    thread::sleep(Duration::from_millis(100));
  }
  // A search finds the first question, which is then loaded.
  tmux.keys(&["/"]);
  tmux.type_text("Question 0:");
  tmux.keys(&["Enter"]);
  tmux.wait("the first question", |s| {
    shows(s, "› Question 0: what about part 0?")
  });
}

#[test]
fn resuming_a_large_conversation_is_fast() {
  // About 7 MB and 1,750 messages, most of them tool calls.
  let conv = long_conversation(ID, 38, 22, 7_300, false);
  let home = scratch("fast", &conv);
  let size =
    std::fs::metadata(home.join(format!("data/conversations/{ID}.json")))
      .unwrap()
      .len();
  assert!(size > 6_500_000, "{size} bytes");
  let Some(tmux) = start("fast", &home, "") else {
    return;
  };
  tmux.type_text("/resume");
  tmux.keys(&["Enter"]);
  tmux.wait("the list", |s| shows(s, "a long session"));
  let started = Instant::now();
  tmux.keys(&["Enter"]);
  tmux.wait("the last answer", |s| shows(s, "Final answer of turn 37"));
  let took = started.elapsed();
  // The budget is for an optimized build; a debug build is several times
  // slower in everything (reading 7 MB of JSON most of all).
  let budget = if cfg!(debug_assertions) {
    Duration::from_millis(3_000)
  } else {
    Duration::from_millis(300)
  };
  eprintln!("Enter to the last answer: {} ms", took.as_millis());
  assert!(took < budget, "took {} ms", took.as_millis());
}

#[test]
fn inline_the_recent_part_is_shown_with_a_note_on_the_rest() {
  let conv = long_conversation(ID, 38, 22, 0, false);
  let home = scratch("inline", &conv);
  let Some(tmux) = start("inline", &home, "--inline -c") else {
    return;
  };
  tmux.wait("the last answer", |s| shows(s, "Final answer of turn 37"));
  let all = tmux.scrollback();
  assert!(all.contains("› Question 37: what about part 37?"), "{all}");
  assert!(all.contains("earlier messages are not shown here"), "{all}");
  assert!(!all.contains("Question 0:"), "{all}");
}
