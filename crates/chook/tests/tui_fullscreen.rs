//! The full-screen chat on a real terminal: chook runs in a tmux server
//! of the test's own (`tmux -L`) against a scripted provider. The tests
//! look at the screen with `capture-pane` and type and click by putting
//! bytes into the pane (mouse reports in the SGR encoding, as a terminal
//! sends them), or by naming keys to tmux (`M-3`, `C-PPage`), which
//! encodes them for the pane as it does for any program in it:
//!
//! - the tab bar is there, a long answer scrolls in the pane and the
//!   wheel scrolls it back, a click on the Memory tab opens the memory;
//! - everything by keyboard alone: tabs by Alt+digit, function keys and
//!   Ctrl+PgUp/PgDn, the Memory tab's list, the side pane, and typing a
//!   message afterwards;
//! - when chook ends, also when its chat is killed, the terminal is as
//!   before (no alternate screen, no mouse reports, line editing on),
//!   with a line that says how to go on with the conversation.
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

impl Tmux {
  /// Waits for the shell's lines after chook: how it ended and the
  /// terminal's settings (the whole `TTY ... END` line).
  fn ended(&self) -> String {
    let screen = self.wait("the end", |s| {
      s.iter()
        .any(|l| l.contains("TTY ") && l.trim_end().ends_with("END"))
    });
    screen.join("\n")
  }

  /// The terminal is as before chook: line editing and echo on, no
  /// alternate screen, no mouse reports, no scroll region, the cursor
  /// shown.
  fn assert_restored(&self, text: &str) {
    let tty = text
      .lines()
      .find_map(|l| l.split_once("TTY "))
      .expect("the terminal's settings")
      .1;
    let flags: Vec<&str> = tty.split_whitespace().collect();
    assert!(
      flags.contains(&"icanon") && flags.contains(&"echo"),
      "line editing and echo are back on: {text}"
    );
    assert_eq!(self.flag("alternate_on"), "0", "{text}");
    assert_eq!(self.flag("mouse_any_flag"), "0", "{text}");
    assert_eq!(self.flag("mouse_sgr_flag"), "0", "{text}");
    assert_eq!(self.flag("cursor_flag"), "1", "{text}");
    let height: usize = self.flag("pane_height").parse().unwrap();
    assert_eq!(self.flag("scroll_region_upper"), "0", "{text}");
    assert_eq!(
      self.flag("scroll_region_lower"),
      (height - 1).to_string(),
      "{text}"
    );
  }

  /// Names keys to tmux, which sends them as a terminal would.
  fn keys(&self, keys: &[&str]) {
    let mut args = vec!["send-keys", "-t", "chat"];
    args.extend_from_slice(keys);
    self.run(&args);
  }

  /// Types `text` literally.
  fn type_text(&self, text: &str) {
    self.run(&["send-keys", "-t", "chat", "-l", text]);
  }

  /// The process ids of the children of `pid`.
  fn children(pid: u32) -> Vec<u32> {
    std::fs::read_to_string(format!("/proc/{pid}/task/{pid}/children"))
      .unwrap_or_default()
      .split_whitespace()
      .filter_map(|p| p.parse().ok())
      .collect()
  }

  /// The chat: the child of chook's launcher, which is the child of the
  /// pane's shell.
  fn chat_pid(&self) -> u32 {
    let shell: u32 = self.flag("pane_pid").parse().unwrap();
    let deadline = Instant::now() + LIMIT;
    loop {
      let chat = Self::children(shell)
        .into_iter()
        .flat_map(Self::children)
        .next();
      if let Some(pid) = chat {
        return pid;
      }
      assert!(Instant::now() < deadline, "no chat under the launcher");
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

/// A folder of the test `name`'s own.
fn scratch(name: &str) -> PathBuf {
  let dir = std::env::temp_dir()
    .join(format!("chook-tui-{name}-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(dir.join("project")).unwrap();
  std::fs::write(dir.join("config.toml"), "fun = false\n").unwrap();
  dir
}

/// chook in a shell that says how it ended and how the terminal is set
/// afterwards, then waits.
fn shell_command(home: &Path, url: &str) -> String {
  shell_command_with(home, url, "")
}

fn env_vars(home: &Path) -> Vec<(&'static str, String)> {
  vec![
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
  ]
}

/// [`shell_command`] with more arguments for chook. The terminal's
/// settings come in one line, `TTY ... END`, after `ENDED`, so that a
/// test waits for that line rather than reading it half printed.
fn shell_command_with(home: &Path, url: &str, args: &str) -> String {
  let mut env = String::from("env -i");
  for (k, v) in env_vars(home) {
    env.push_str(&format!(" '{k}={v}'"));
  }
  format!(
    "{env} '{}' --url '{url}' -m m --mode auto-edit {args}; \
     echo \"ENDED $?\"; echo \"TTY $(stty -a | tr ' ;' '\\n\\n' | \
     grep -x -e icanon -e -icanon -e echo -e -echo | tr '\\n' ' ')END\"; \
     sleep 60",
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
  let home = scratch("mouse");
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
    screen.last().unwrap().contains("Alt+1…7 tabs"),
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
  // How far back is in the tab bar.
  let screen = tmux.wait("the scrolled-back pane", |s| {
    s.first().is_some_and(|l| l.contains("↑ 30"))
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
  let text = tmux.ended();
  assert!(text.contains("ENDED 0"), "{text}");
  assert!(
    text.contains("conversation saved: chook --resume"),
    "{text}"
  );
  tmux.assert_restored(&text);
  drop(tmux);
  let _ = std::fs::remove_dir_all(&home);
}

/// chook in a tmux server of the test's own, 100 by 30, with `args`;
/// waits until the chat's box is up.
fn start(name: &str, args: &str) -> Option<(Tmux, PathBuf)> {
  if !tmux_available() {
    eprintln!("tmux is not installed; the terminal test is skipped");
    return None;
  }
  let home = scratch(name);
  let url = provider();
  let tmux = Tmux {
    socket: format!("chook-{name}-test-{}", std::process::id()),
  };
  let project = home.join("project").display().to_string();
  let cmd = shell_command_with(&home, &url, args);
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
  tmux.wait("the chat's box", |s| {
    s.iter().any(|l| l.contains("Ask anything"))
  });
  Some((tmux, home))
}

fn shows(s: &[String], text: &str) -> bool {
  s.iter().any(|l| l.contains(text))
}

#[test]
fn the_full_screen_by_keyboard_only() {
  let Some((tmux, home)) = start("keys", "") else {
    return;
  };
  tmux.wait("the tab bar", |s| {
    s.first().is_some_and(|l| l.contains("Memory"))
  });
  // Alt+3: the Memory tab, its layers; Down and Enter open the second,
  // Esc goes back to the layers and again to the chat.
  tmux.keys(&["M-3"]);
  tmux.wait("the memory's layers", |s| {
    shows(s, "Memory · layers") && shows(s, "global")
  });
  tmux.keys(&["Down"]);
  tmux.keys(&["Enter"]);
  let screen = tmux.wait("a layer's facts", |s| {
    shows(s, "Memory · ") && !shows(s, "Memory · layers")
  });
  assert!(
    screen.last().unwrap().contains("Tab next layer"),
    "the tab's keys in the hint bar: {}",
    screen.join("\n")
  );
  tmux.keys(&["Escape"]);
  tmux.wait("the layers again", |s| shows(s, "Memory · layers"));
  tmux.keys(&["Escape"]);
  tmux.wait("the chat", |s| {
    !shows(s, "Memory · layers") && s.last().unwrap().contains("PgUp scroll")
  });
  // F2: the Agents tab; Ctrl+PgDn the next one, Ctrl+PgUp back.
  tmux.keys(&["F2"]);
  tmux.wait("the agents", |s| shows(s, "Helper agents"));
  tmux.keys(&["C-NPage"]);
  tmux.wait("the memory", |s| shows(s, "Memory · layers"));
  tmux.keys(&["C-PPage"]);
  tmux.wait("the agents again", |s| shows(s, "Helper agents"));
  // Alt+1: the chat. Alt+S opens the side pane, Alt+W goes into it.
  tmux.keys(&["M-1"]);
  tmux.keys(&["M-s"]);
  tmux.wait("the side pane", |s| shows(s, "│ Agents · 0"));
  tmux.keys(&["M-w"]);
  tmux.wait("the side pane's keys", |s| {
    s.last().unwrap().contains("Alt+S close")
  });
  // Enter on the Agents heading opens that tab; Esc back to the chat.
  tmux.keys(&["Enter"]);
  tmux.wait("the agents from the side pane", |s| {
    shows(s, "Helper agents")
  });
  tmux.keys(&["Escape"]);
  // Typing works as before: a message, and its answer.
  tmux.type_text("count to eighty");
  tmux.keys(&["Enter"]);
  tmux.wait("the answer", |s| shows(s, "Answer line 80."));
  // PgUp scrolls back, End follows the end again.
  tmux.keys(&["PPage"]);
  tmux.wait("the scrolled-back pane", |s| {
    s.first().unwrap().contains("↑ ")
  });
  tmux.keys(&["End"]);
  tmux.wait("the end again", |s| {
    shows(s, "Answer line 80.") && !s.first().unwrap().contains("↑ ")
  });
  tmux.send(b"\x04");
  let text = tmux.ended();
  assert!(text.contains("ENDED 0"), "{text}");
  tmux.assert_restored(&text);
  drop(tmux);
  let _ = std::fs::remove_dir_all(&home);
}

/// A chat killed outright cannot put the terminal back itself; its
/// launcher does.
fn killed(name: &str, args: &str) {
  let Some((tmux, home)) = start(name, args) else {
    return;
  };
  let chat = tmux.chat_pid();
  // SAFETY: kill on a process this test started.
  assert_eq!(unsafe { libc::kill(chat as libc::pid_t, libc::SIGKILL) }, 0);
  let text = tmux.ended();
  assert!(text.contains("ENDED 137"), "{name}: {text}");
  tmux.assert_restored(&text);
  drop(tmux);
  let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn the_terminal_is_put_back_when_the_inline_chat_is_killed() {
  killed("killinline", "--inline");
}

#[test]
fn the_terminal_is_put_back_when_the_full_screens_chat_is_killed() {
  killed("killfull", "");
}
