//! The full-screen chat on a real terminal: chook runs in a tmux server
//! of the test's own (`tmux -L`) against a scripted provider. The test
//! looks at the screen with `capture-pane` and types and clicks by
//! putting bytes into the pane (mouse reports in the SGR encoding, as a
//! terminal sends them): the tab bar is there, a long answer scrolls in
//! the pane and the wheel scrolls it back, a click on the Memory tab
//! opens the memory, and when chook ends the terminal is as before (no
//! alternate screen, no mouse reports, line editing on) with a line that
//! says how to go on with the conversation.
//!
//! Skipped (with a note) where tmux is not installed.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

const LIMIT: Duration = Duration::from_secs(90);

/// A provider that answers every question with 80 numbered lines.
fn provider() -> String {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let url = format!("http://{}/v1", listener.local_addr().unwrap());
  thread::spawn(move || {
    for stream in listener.incoming().flatten() {
      thread::spawn(move || answer(stream));
    }
  });
  url
}

fn answer(mut stream: TcpStream) {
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
  let text: String =
    (1..=80).map(|i| format!("Answer line {i}.\n\n")).collect();
  let _ = write!(
    stream,
    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
     Connection: close\r\n\r\n"
  );
  let chunk = json!({"choices": [{"index": 0, "delta": {"content": text}}]});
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

  fn flag(&self, name: &str) -> String {
    self
      .run(&[
        "display-message",
        "-p",
        "-t",
        "chat",
        &format!("#{{{name}}}"),
      ])
      .trim()
      .to_string()
  }

  /// Puts `bytes` into the pane, as if the terminal had sent them.
  fn send(&self, bytes: &[u8]) {
    let hex: Vec<String> = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let mut args = vec!["send-keys", "-t", "chat", "-H"];
    args.extend(hex.iter().map(String::as_str));
    self.run(&args);
  }

  /// A left click at column `x`, row `y` (0-based).
  fn click(&self, x: usize, y: usize) {
    let (x, y) = (x + 1, y + 1);
    self.send(format!("\x1b[<0;{x};{y}M\x1b[<0;{x};{y}m").as_bytes());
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

fn scratch() -> PathBuf {
  let dir = std::env::temp_dir()
    .join(format!("chook-tui-fullscreen-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(dir.join("project")).unwrap();
  std::fs::write(dir.join("config.toml"), "fun = false\n").unwrap();
  dir
}

/// chook in a shell that says how it ended and how the terminal is set
/// afterwards, then waits.
fn shell_command(home: &Path, url: &str) -> String {
  let mut env = String::from("env -i");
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
    env.push_str(&format!(" '{k}={v}'"));
  }
  format!(
    "{env} '{}' --url '{url}' -m m --mode auto-edit; \
     echo \"ENDED $?\"; stty -a | tr ' ;' '\\n\\n' | \
     grep -x -e icanon -e -icanon -e echo -e -echo | tr '\\n' ' '; \
     echo; sleep 60",
    env!("CARGO_BIN_EXE_chook")
  )
}

/// Column and row of `text` on `screen`.
fn find(screen: &[String], text: &str) -> Option<(usize, usize)> {
  screen.iter().enumerate().find_map(|(y, l)| {
    let i = l.find(text)?;
    Some((l[..i].chars().count(), y))
  })
}

#[test]
fn the_full_screen_scrolls_opens_tabs_with_the_mouse_and_cleans_up() {
  if !tmux_available() {
    eprintln!("tmux is not installed; the terminal test is skipped");
    return;
  }
  let home = scratch();
  let url = provider();
  let tmux = Tmux {
    socket: format!("chook-fs-test-{}", std::process::id()),
  };
  let project = home.join("project").display().to_string();
  let cmd = shell_command(&home, &url);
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

  // The tab bar on top, the chat's box in the pane.
  let screen = tmux.wait("the full screen", |s| {
    s.iter().any(|l| l.contains("Ask anything"))
      && s
        .first()
        .is_some_and(|l| l.contains("Chat") && l.contains("Memory"))
  });
  assert_eq!(tmux.flag("alternate_on"), "1", "{}", screen.join("\n"));
  assert_eq!(tmux.flag("mouse_sgr_flag"), "1");
  assert!(
    screen.last().unwrap().contains("Ctrl+T"),
    "{}",
    screen.join("\n")
  );

  // A long answer: its start scrolls out of the pane.
  tmux.run(&["send-keys", "-t", "chat", "-l", "count to eighty"]);
  tmux.run(&["send-keys", "-t", "chat", "Enter"]);
  let screen = tmux.wait("the end of the answer", |s| {
    s.iter().any(|l| l.contains("Answer line 80."))
      && s.iter().any(|l| l.contains("Ask anything"))
  });
  assert!(!screen.iter().any(|l| l.contains("Answer line 1.")));

  // The wheel scrolls the conversation back; the box stays.
  for _ in 0..10 {
    tmux.send(b"\x1b[<64;20;10M");
  }
  let screen = tmux.wait("the scrolled-back pane", |s| {
    s.iter().any(|l| l.contains("lines back"))
  });
  assert!(
    screen.iter().any(|l| l.contains("Ask anything")),
    "{}",
    screen.join("\n")
  );
  assert!(!screen.iter().any(|l| l.contains("Answer line 80.")));

  // A click on the Memory tab opens the memory's layers.
  let (x, y) = find(&screen, "Memory").expect("the Memory tab");
  assert_eq!(y, 0);
  tmux.click(x + 1, y);
  tmux.wait("the memory tab", |s| {
    s.iter().any(|l| l.contains("Memory · layers"))
  });
  // Esc: back to the chat, which follows its end again after a key.
  tmux.send(b"\x1b");
  tmux.wait("the chat again", |s| {
    s.iter().any(|l| l.contains("Chat"))
      && !s.iter().any(|l| l.contains("Memory · layers"))
  });

  // Ctrl+D ends chook: the terminal is as it was before.
  tmux.send(b"\x04");
  let screen = tmux.wait("the end", |s| s.iter().any(|l| l.contains("ENDED")));
  let text = screen.join("\n");
  assert!(text.contains("ENDED 0"), "{text}");
  assert!(
    text.contains("conversation saved: chook --resume"),
    "{text}"
  );
  assert!(
    text.contains("icanon") && !text.contains("-icanon"),
    "line editing is back on: {text}"
  );
  assert!(text.contains("echo") && !text.contains("-echo"), "{text}");
  assert_eq!(tmux.flag("alternate_on"), "0");
  assert_eq!(tmux.flag("mouse_any_flag"), "0");
  assert_eq!(tmux.flag("mouse_sgr_flag"), "0");
  drop(tmux);
  let _ = std::fs::remove_dir_all(&home);
}
