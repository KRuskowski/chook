//! The task list in the interactive chat, on a real terminal: chook runs
//! in a tmux server of the test's own (`tmux -L`), against a scripted
//! provider whose model writes a task list and then thinks for as long
//! as the test wants. The screen is read with `capture-pane`: the list
//! sits above the input box while the model works, the box, its status
//! line and the list stay pinned to the bottom, and a short window folds
//! the list to one line.
//!
//! Skipped (with a note) where tmux is not installed.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// How long the screen may take to show what a test waits for.
const LIMIT: Duration = Duration::from_secs(90);

/// A provider whose first answer writes a task list and whose second
/// waits for `release` before it says something.
fn provider(release: Arc<AtomicBool>) -> (String, Arc<AtomicUsize>) {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let url = format!("http://{}/v1", listener.local_addr().unwrap());
  let asked = Arc::new(AtomicUsize::new(0));
  let count = Arc::clone(&asked);
  thread::spawn(move || {
    for stream in listener.incoming().flatten() {
      let release = Arc::clone(&release);
      let count = Arc::clone(&count);
      thread::spawn(move || answer(stream, &release, &count));
    }
  });
  (url, asked)
}

fn answer(mut stream: TcpStream, release: &AtomicBool, count: &AtomicUsize) {
  let mut reader = BufReader::new(stream.try_clone().unwrap());
  let mut first = String::new();
  if reader.read_line(&mut first).is_err() {
    return;
  }
  let mut len = 0;
  loop {
    let mut h = String::new();
    if reader.read_line(&mut h).unwrap_or(0) == 0 {
      return;
    }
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
  if reader.read_exact(&mut body).is_err() {
    return;
  }
  if first.starts_with("GET") {
    let body = r#"{"object":"list","data":[{"id":"m"}]}"#;
    let _ = write!(
      stream,
      "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
       Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
      body.len()
    );
    return;
  }
  let req: Value = serde_json::from_slice(&body).unwrap_or_default();
  let after_tool = req["messages"]
    .as_array()
    .and_then(|m| m.last())
    .is_some_and(|m| m["role"] == "tool");
  count.fetch_add(1, Ordering::SeqCst);
  let delta = if after_tool {
    // The model "thinks" until the test has looked at the screen.
    let deadline = Instant::now() + LIMIT;
    while !release.load(Ordering::SeqCst) && Instant::now() < deadline {
      thread::sleep(Duration::from_millis(20));
    }
    json!({"content": "Planned."})
  } else {
    let plan = json!({"tasks": [
      {"title": "Read the parser", "state": "done"},
      {"title": "Fix the off-by-one", "state": "in_progress"},
      {"title": "Run the tests", "state": "open", "helper": "tests"}
    ]});
    json!({"tool_calls": [{"index": 0, "id": "c1", "type": "function",
      "function": {"name": "update_tasks", "arguments": plan.to_string()}}]})
  };
  let _ = write!(
    stream,
    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
     Connection: close\r\n\r\n"
  );
  let chunk = json!({"choices": [{"index": 0, "delta": delta}]});
  let _ = write!(
    stream,
    "data: {chunk}\n\ndata: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":3,\
     \"completion_tokens\":4}}}}\n\ndata: [DONE]\n\n"
  );
}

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

/// The rows with text, from the last one up: the footer.
fn footer(screen: &[String]) -> Vec<&str> {
  let end = screen
    .iter()
    .rposition(|l| !l.trim().is_empty())
    .map_or(0, |i| i + 1);
  screen[..end].iter().map(|l| l.trim_end()).collect()
}

fn scratch() -> PathBuf {
  let dir = std::env::temp_dir()
    .join(format!("chook-tui-tasks-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(dir.join("project")).unwrap();
  std::fs::write(dir.join("config.toml"), "fun = false\n").unwrap();
  dir
}

fn chook_command(home: &Path, url: &str) -> Vec<String> {
  let mut cmd = vec!["env".to_string(), "-i".to_string()];
  for (k, v) in [
    ("PATH", std::env::var("PATH").unwrap_or_default()),
    ("HOME", home.display().to_string()),
    (
      "XDG_CONFIG_HOME",
      home.join("xdg-config").display().to_string(),
    ),
    ("XDG_DATA_HOME", home.join("xdg-data").display().to_string()),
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
    cmd.push(format!("{k}={v}"));
  }
  cmd.push(env!("CARGO_BIN_EXE_chook").to_string());
  // The inline layout: the task list pinned above the box on the
  // terminal itself (the full screen hosts the same layout in its pane).
  for a in ["--url", url, "-m", "m", "--mode", "auto-edit", "--inline"] {
    cmd.push(a.to_string());
  }
  cmd
}

#[test]
fn the_task_list_is_pinned_above_the_box_and_folds_when_short() {
  if !tmux_available() {
    eprintln!("tmux is not installed; the terminal test is skipped");
    return;
  }
  let home = scratch();
  let release = Arc::new(AtomicBool::new(false));
  let (url, asked) = provider(Arc::clone(&release));
  let tmux = Tmux {
    socket: format!("chook-test-{}", std::process::id()),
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
  args.extend(chook_command(&home, &url));
  let refs: Vec<&str> = args.iter().map(String::as_str).collect();
  tmux.run(&refs);
  tmux.wait("the input box", |s| {
    s.iter().any(|l| l.contains("Ask anything"))
  });
  tmux.run(&["send-keys", "-t", "chat", "plan the fix", "Enter"]);

  // While the model works: the list over the box, everything pinned to
  // the bottom rows.
  let screen = tmux.wait("the task list while the model works", |s| {
    asked.load(Ordering::SeqCst) == 2
      && s.iter().any(|l| l.contains("Tasks · 1/3 done"))
  });
  let rows = footer(&screen);
  let n = rows.len();
  assert_eq!(screen.len(), 40, "{}", screen.join("\n"));
  assert_eq!(n, 40, "the footer is at the bottom:\n{}", screen.join("\n"));
  let tail = &rows[n - 8..];
  assert!(tail[0].contains("Tasks · 1/3 done"), "{tail:#?}");
  assert!(tail[1].contains("✓ Read the parser"), "{tail:#?}");
  assert!(tail[2].contains("▸ Fix the off-by-one"), "{tail:#?}");
  assert!(tail[3].contains("○ Run the tests · tests"), "{tail:#?}");
  assert!(tail[4].trim_start().starts_with('╭'), "{tail:#?}");
  assert!(tail[5].trim_start().starts_with('│'), "{tail:#?}");
  assert!(tail[6].trim_start().starts_with('╰'), "{tail:#?}");
  assert!(tail[7].contains("auto-edit"), "the status line: {tail:#?}");
  // The tool's line is in the conversation above.
  let above = &rows[..n - 8];
  assert!(
    above.iter().any(|l| l.contains("● update tasks"))
      && above
        .iter()
        .any(|l| l.contains("⎿ 1/3 done · now: Fix the off-by-one")),
    "{}",
    screen.join("\n")
  );

  // A short window: one line, the box still right under it.
  tmux.run(&["resize-window", "-t", "chat", "-x", "100", "-y", "16"]);
  let screen = tmux.wait("the folded list", |s| {
    s.len() == 16 && s.iter().any(|l| l.contains("current: Fix the off-by-one"))
  });
  let rows = footer(&screen);
  let n = rows.len();
  assert_eq!(n, 16, "{}", screen.join("\n"));
  let tail = &rows[n - 5..];
  assert!(
    tail[0].contains("▸ 1/3 done · current: Fix the off-by-one"),
    "{tail:#?}"
  );
  assert!(tail[1].trim_start().starts_with('╭'), "{tail:#?}");
  assert!(tail[3].trim_start().starts_with('╰'), "{tail:#?}");
  assert!(tail[4].contains("auto-edit"), "{tail:#?}");
  assert!(!screen.iter().any(|l| l.contains("Tasks ·")));

  // Tall again, and the answer done: the list stays for the next
  // question, since it is not done.
  tmux.run(&["resize-window", "-t", "chat", "-x", "100", "-y", "40"]);
  // tmux shows the taller window before it tells chook the new size; an
  // answer printed in between is drawn for the old size. Wait until chook
  // has drawn the whole list again.
  tmux.wait("the whole list again", |s| {
    s.len() == 40 && s.iter().any(|l| l.contains("Tasks · 1/3 done"))
  });
  release.store(true, Ordering::SeqCst);
  let screen = tmux.wait("the answer with the list", |s| {
    s.iter().any(|l| l.contains("Planned."))
      && s.iter().any(|l| l.contains("Ask anything"))
      && s.iter().any(|l| l.contains("Tasks · 1/3 done"))
  });
  let rows = footer(&screen);
  let n = rows.len();
  assert!(rows[n - 8].contains("Tasks · 1/3 done"), "{rows:#?}");
  assert!(rows[n - 3].contains("Ask anything"), "{rows:#?}");
  tmux.run(&["send-keys", "-t", "chat", "C-d"]);
  drop(tmux);
  let _ = std::fs::remove_dir_all(&home);
}
