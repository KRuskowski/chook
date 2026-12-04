//! How the chat looks on a real terminal: chook runs in a tmux server of
//! the test's own (`tmux -L`) against a scripted provider, and the tests
//! read the screen with `capture-pane` (with `-e` where colours matter):
//!
//! - the start is a short header of aligned rows (name and version, the
//!   provider, the model and the folder, then `mode`, `sandbox`, ...),
//!   not one long line, also on a window 40 columns wide;
//! - the user's own messages stand out: a blank line before them, the
//!   `›` mark, and a tint behind the whole row;
//! - the working line counts the time of the whole turn, not of its
//!   current round;
//! - with `CHOOK_ANIMATIONS=off` the screen does not change while
//!   nothing happens;
//! - in the full screen, opening and closing the side pane while an
//!   answer streams in leaves nothing behind: the chat's left margin
//!   stays empty and the input box keeps its borders;
//! - in the full screen, a command's working line and its last lines
//!   of output are drawn in place (one copy, each line in its column),
//!   and no cursor shows in the conversation while the box has the keys.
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

/// One answer of the scripted model: wait `delay`, then stream `chunks`
/// (each after `pace`), then maybe a tool call.
#[derive(Clone, Default)]
struct Step {
  delay: Duration,
  chunks: Vec<String>,
  pace: Duration,
  call: Option<(String, Value)>,
  /// Held until the test lets it go.
  hold: bool,
}

struct Script {
  steps: Vec<Step>,
  asked: AtomicUsize,
  go: AtomicBool,
}

impl Script {
  fn new(steps: Vec<Step>) -> Arc<Script> {
    Arc::new(Script {
      steps,
      asked: AtomicUsize::new(0),
      go: AtomicBool::new(false),
    })
  }

  fn asked(&self) -> usize {
    self.asked.load(Ordering::SeqCst)
  }
}

fn provider(script: Arc<Script>) -> String {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let url = format!("http://{}/v1", listener.local_addr().unwrap());
  thread::spawn(move || {
    for stream in listener.incoming().flatten() {
      let script = Arc::clone(&script);
      thread::spawn(move || answer(stream, &script));
    }
  });
  url
}

fn answer(mut stream: TcpStream, script: &Script) {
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
  let n = script.asked.fetch_add(1, Ordering::SeqCst);
  let step = script.steps.get(n).cloned().unwrap_or(Step {
    chunks: vec!["Done.".into()],
    ..Step::default()
  });
  thread::sleep(step.delay);
  if step.hold {
    let deadline = Instant::now() + LIMIT;
    while !script.go.load(Ordering::SeqCst) && Instant::now() < deadline {
      thread::sleep(Duration::from_millis(20));
    }
  }
  let _ = write!(
    stream,
    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
     Connection: close\r\n\r\n"
  );
  let send = |stream: &mut TcpStream, delta: Value| {
    let chunk = json!({"choices": [{"index": 0, "delta": delta}]});
    let _ = write!(stream, "data: {chunk}\n\n");
    let _ = stream.flush();
  };
  for c in &step.chunks {
    send(&mut stream, json!({"content": c}));
    thread::sleep(step.pace);
  }
  if let Some((name, args)) = &step.call {
    send(
      &mut stream,
      json!({"tool_calls": [{"index": 0, "id": format!("c{n}"),
        "type": "function",
        "function": {"name": name, "arguments": args.to_string()}}]}),
    );
  }
  let _ = write!(
    stream,
    "data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":3,\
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

  fn type_text(&self, text: &str) {
    self.run(&["send-keys", "-t", "chat", "-l", text]);
  }

  fn keys(&self, keys: &[&str]) {
    let mut args = vec!["send-keys", "-t", "chat"];
    args.extend_from_slice(keys);
    self.run(&args);
  }

  fn screen(&self) -> Vec<String> {
    self
      .run(&["capture-pane", "-p", "-t", "chat"])
      .lines()
      .map(|l| l.trim_end().to_string())
      .collect()
  }

  /// The screen with its colours (SGR sequences).
  fn screen_colored(&self) -> Vec<String> {
    self
      .run(&["capture-pane", "-p", "-e", "-t", "chat"])
      .lines()
      .map(str::to_string)
      .collect()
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

/// A home of the test `name`'s own, with a project folder that is no
/// git repository (so helpers are off and the header says why).
fn scratch(name: &str, config: &str) -> PathBuf {
  let dir = std::env::temp_dir()
    .join(format!("chook-tui-look-{name}-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(dir.join("project")).unwrap();
  std::fs::write(dir.join("project").join("a.txt"), "alpha\n").unwrap();
  std::fs::write(dir.join("config.toml"), config).unwrap();
  dir
}

/// How a test starts chook.
struct Start<'a> {
  name: &'a str,
  home: &'a Path,
  url: &'a str,
  cols: usize,
  rows: usize,
  /// Extra arguments (`--inline`).
  args: &'a [&'a str],
  /// Colours: `NO_COLOR` is set unless true.
  colors: bool,
  animations: bool,
}

fn start(s: &Start) -> Tmux {
  let tmux = Tmux {
    socket: format!("chook-look-{}-{}", s.name, std::process::id()),
  };
  let (cols, rows) = (s.cols.to_string(), s.rows.to_string());
  let mut args: Vec<String> = [
    "new-session",
    "-d",
    "-s",
    "chat",
    "-x",
    &cols,
    "-y",
    &rows,
    "-c",
  ]
  .iter()
  .map(|s| s.to_string())
  .collect();
  args.push(s.home.join("project").display().to_string());
  args.extend(["env".to_string(), "-i".to_string()]);
  let mut env = vec![
    ("PATH", std::env::var("PATH").unwrap_or_default()),
    ("HOME", s.home.display().to_string()),
    (
      "XDG_CONFIG_HOME",
      s.home.join("xdg-config").display().to_string(),
    ),
    (
      "XDG_DATA_HOME",
      s.home.join("xdg-data").display().to_string(),
    ),
    (
      "CHOOK_CONFIG",
      s.home.join("config.toml").display().to_string(),
    ),
    ("CHOOK_API_KEY", "sk-test".to_string()),
    ("CHOOK_NO_MODEL_DOWNLOAD", "1".to_string()),
    ("TERM", "xterm-256color".to_string()),
    ("LANG", "C.UTF-8".to_string()),
  ];
  if s.colors {
    env.push(("COLORTERM", "truecolor".to_string()));
  } else {
    env.push(("NO_COLOR", "1".to_string()));
  }
  if !s.animations {
    env.push(("CHOOK_ANIMATIONS", "off".to_string()));
  }
  for (k, v) in env {
    args.push(format!("{k}={v}"));
  }
  args.push(env!("CARGO_BIN_EXE_chook").to_string());
  for a in ["--url", s.url, "-m", "m", "--mode", "yolo"] {
    args.push(a.to_string());
  }
  args.extend(s.args.iter().map(|a| a.to_string()));
  let refs: Vec<&str> = args.iter().map(String::as_str).collect();
  tmux.run(&refs);
  tmux.wait("the input box", |s| {
    s.iter().any(|l| l.contains("Ask anything"))
  });
  tmux
}

fn print_screen(title: &str, screen: &[String]) {
  println!("--- {title} ---");
  for l in screen {
    println!("{l}");
  }
}

#[test]
fn the_start_is_a_short_header_of_aligned_rows() {
  if !tmux_available() {
    eprintln!("tmux is not installed; the terminal test is skipped");
    return;
  }
  for (cols, name) in [(100, "header100"), (40, "header40")] {
    let home = scratch(name, "fun = false\n");
    let url = provider(Script::new(Vec::new()));
    let tmux = start(&Start {
      name,
      home: &home,
      url: &url,
      cols,
      rows: 24,
      args: &["--inline"],
      colors: false,
      animations: false,
    });
    let screen = tmux.wait("the header's last row", |s| {
      s.iter().any(|l| l.contains("/status for details"))
    });
    print_screen(&format!("start, {cols} columns"), &screen);
    let version = format!("chook {}", env!("CARGO_PKG_VERSION"));
    assert!(screen[0].starts_with(&format!(" {version}")), "{screen:#?}");
    // No more run-on line, and its parts each on a row of their own.
    assert!(
      !screen.iter().any(|l| l.contains("agent mode ·")),
      "{screen:#?}"
    );
    for label in ["mode", "sandbox", "helpers"] {
      let row = screen
        .iter()
        .find(|l| l.starts_with(&format!("     {label} ")))
        .unwrap_or_else(|| panic!("no {label} row: {screen:#?}"));
      // The values start in one column.
      assert_eq!(&row[5 + label.len()..15], &" ".repeat(10 - label.len()));
    }
    let helpers = screen.iter().position(|l| l.starts_with("     helpers "));
    let helpers = helpers.unwrap();
    assert!(
      screen[helpers..].join(" ").contains("they need a git"),
      "{screen:#?}"
    );
    // The long explanations are not in the header.
    let text = screen.join("\n");
    assert!(!text.contains("no questions for changes"), "{text}");
    for l in &screen {
      assert!(l.chars().count() < cols, "{cols}: {l:?}");
    }
    // They are in /status.
    tmux.type_text("/status");
    tmux.keys(&["Enter"]);
    let words = |s: &[String]| {
      s.join(" ").split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let screen = tmux.wait("the details", |s| {
      words(s).contains("no questions for changes")
    });
    assert!(words(&screen).contains("git init"), "{screen:#?}");
    drop(tmux);
    let _ = std::fs::remove_dir_all(&home);
  }
}

/// The user's rows on a screen captured with colours: the row with `›`
/// and `text`.
fn user_row<'a>(screen: &'a [String], text: &str) -> Option<&'a String> {
  screen.iter().find(|l| {
    let plain = strip(l);
    plain.trim_start().starts_with('›') && plain.contains(text)
  })
}

fn strip(s: &str) -> String {
  let mut out = String::new();
  let mut chars = s.chars().peekable();
  while let Some(c) = chars.next() {
    if c == '\x1b' {
      if chars.peek() == Some(&'[') {
        chars.next();
        for d in chars.by_ref() {
          if ('@'..='~').contains(&d) {
            break;
          }
        }
      }
      continue;
    }
    out.push(c);
  }
  out
}

#[test]
fn the_users_messages_stand_out_from_answers_and_tool_lines() {
  if !tmux_available() {
    eprintln!("tmux is not installed; the terminal test is skipped");
    return;
  }
  let home = scratch("user", "fun = false\n");
  let read = ("read_file".to_string(), json!({"path": "a.txt"}));
  let script = Script::new(vec![
    Step {
      chunks: vec!["Let me look.".into()],
      call: Some(read),
      ..Step::default()
    },
    Step {
      chunks: vec!["The file says alpha.".into()],
      ..Step::default()
    },
    Step {
      chunks: vec!["Nothing else in it.".into()],
      ..Step::default()
    },
  ]);
  let url = provider(Arc::clone(&script));
  let tmux = start(&Start {
    name: "user",
    home: &home,
    url: &url,
    cols: 100,
    rows: 30,
    args: &["--inline"],
    colors: true,
    animations: false,
  });
  tmux.type_text("what is in a.txt?");
  tmux.keys(&["Enter"]);
  tmux.wait("the first answer", |s| {
    s.iter().any(|l| l.contains("The file says alpha."))
  });
  tmux.type_text("anything else?");
  tmux.keys(&["Enter"]);
  let screen = tmux.wait("the second answer", |s| {
    s.iter().any(|l| l.contains("Nothing else in it."))
  });
  print_screen("a conversation", &screen);
  let colored = tmux.screen_colored();
  for text in ["what is in a.txt?", "anything else?"] {
    let row = user_row(&colored, text)
      .unwrap_or_else(|| panic!("no row for {text:?}: {colored:#?}"));
    // A tint behind the row (an RGB background), not dim text.
    assert!(row.contains("48;2;"), "{row:?}");
    assert!(!row.contains("\x1b[2m"), "{row:?}");
    // The tint reaches the far side of the window.
    let plain = strip(row);
    assert!(plain.chars().count() >= 98, "{plain:?}");
  }
  // A blank row before each of the user's messages.
  for text in ["what is in a.txt?", "anything else?"] {
    let y = screen
      .iter()
      .position(|l| l.trim_start().starts_with('›') && l.contains(text))
      .unwrap();
    assert!(screen[y - 1].trim().is_empty(), "{screen:#?}");
  }
  // Answers and tool lines have no tint.
  for text in ["The file says alpha.", "read a.txt"] {
    let row = colored
      .iter()
      .find(|l| strip(l).contains(text))
      .unwrap_or_else(|| panic!("no {text:?}: {colored:#?}"));
    assert!(!row.contains("48;2;"), "{row:?}");
  }
  drop(tmux);
  let _ = std::fs::remove_dir_all(&home);
}

/// The seconds on the working line (`… (m) 3s`).
fn working_seconds(screen: &[String]) -> Option<u64> {
  let line = screen.iter().find(|l| l.contains("(m) "))?;
  let rest = line.split("(m) ").nth(1)?;
  let n: String = rest.chars().take_while(char::is_ascii_digit).collect();
  n.parse().ok()
}

#[test]
fn the_working_line_counts_the_whole_turn() {
  if !tmux_available() {
    eprintln!("tmux is not installed; the terminal test is skipped");
    return;
  }
  let home = scratch("timer", "fun = false\n");
  let read = ("read_file".to_string(), json!({"path": "a.txt"}));
  let script = Script::new(vec![
    Step {
      delay: Duration::from_millis(3000),
      call: Some(read),
      ..Step::default()
    },
    Step {
      hold: true,
      chunks: vec!["Done.".into()],
      ..Step::default()
    },
  ]);
  let url = provider(Arc::clone(&script));
  let tmux = start(&Start {
    name: "timer",
    home: &home,
    url: &url,
    cols: 100,
    rows: 30,
    args: &["--inline"],
    colors: false,
    animations: false,
  });
  tmux.type_text("read it");
  tmux.keys(&["Enter"]);
  let deadline = Instant::now() + LIMIT;
  while script.asked() < 2 {
    assert!(Instant::now() < deadline, "the second round never came");
    thread::sleep(Duration::from_millis(20));
  }
  thread::sleep(Duration::from_millis(600));
  // The second round runs: the time goes on from the first.
  let screen = tmux.wait("the working line", |s| working_seconds(s).is_some());
  let secs = working_seconds(&screen).unwrap();
  assert!(secs >= 3, "{secs}s: {screen:#?}");
  script.go.store(true, Ordering::SeqCst);
  tmux.wait("the answer", |s| s.iter().any(|l| l.contains("Done.")));
  drop(tmux);
  let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn without_animations_nothing_moves_while_nothing_happens() {
  if !tmux_available() {
    eprintln!("tmux is not installed; the terminal test is skipped");
    return;
  }
  let home = scratch("still", "fun = true\n");
  let url = provider(Script::new(Vec::new()));
  let tmux = start(&Start {
    name: "still",
    home: &home,
    url: &url,
    cols: 100,
    rows: 24,
    args: &[],
    colors: true,
    animations: false,
  });
  let first = tmux.wait("the header", |s| {
    s.iter().any(|l| l.contains("/status for details"))
  });
  let colored = tmux.screen_colored();
  for _ in 0..12 {
    thread::sleep(Duration::from_millis(250));
    assert_eq!(tmux.screen_colored(), colored);
  }
  // No poultry: no face in front of the name.
  assert!(first[1].starts_with(" chook "), "{first:#?}");
  drop(tmux);
  let _ = std::fs::remove_dir_all(&home);
}

/// Rows of the full screen's chat pane that break its layout: text in
/// the left margin (column 0), or an input box without its borders.
fn broken(screen: &[String]) -> Vec<String> {
  let mut bad = Vec::new();
  let body = &screen[1..screen.len().saturating_sub(1)];
  for l in body {
    if l.chars().next().is_some_and(|c| c != ' ') {
      bad.push(format!("margin: {l:?}"));
    }
  }
  let Some(top) = body.iter().rposition(|l| l.starts_with(" ╭")) else {
    bad.push("no box".into());
    return bad;
  };
  let row = |k: usize| -> Vec<char> { body[top + k].chars().collect() };
  match row(0).iter().position(|c| *c == '╮') {
    Some(w) => {
      let (mid, bot) = (row(1), row(2));
      let ok = mid.len() > w
        && bot.len() > w
        && mid[1] == '│'
        && mid[w] == '│'
        && bot[w] == '╯';
      if !ok {
        bad.push(format!("box: {:?}", &body[top..top + 3]));
      }
    }
    None => bad.push(format!("box: {:?}", &body[top..top + 3])),
  }
  bad
}

#[test]
fn the_side_pane_leaves_nothing_behind_while_an_answer_streams() {
  if !tmux_available() {
    eprintln!("tmux is not installed; the terminal test is skipped");
    return;
  }
  let home = scratch("pane", "fun = false\n");
  // Long rows (laid out for the whole width), slowly, over a few rounds
  // of tool calls.
  let line = "It goes on: a long line of an answer, long enough to be cut \
              or wrapped when the pane gets narrow, drinking coffee always";
  let chunks: Vec<String> = format!("{line}\n\n{line}\n\n{line}\n\n")
    .chars()
    .collect::<Vec<_>>()
    .chunks(9)
    .map(|c| c.iter().collect())
    .collect();
  let write = |i: usize| {
    let body: Vec<String> = (0..12)
      .map(|k| format!("#include <stdio.h> // line {k} of file {i}"))
      .collect();
    (
      "write_file".to_string(),
      json!({"path": format!("f{i}.c"), "content": body.join("\n")}),
    )
  };
  let mut steps = Vec::new();
  for i in 0..4 {
    steps.push(Step {
      delay: Duration::from_millis(300),
      chunks: chunks.clone(),
      pace: Duration::from_millis(40),
      call: Some(write(i)),
      ..Step::default()
    });
  }
  steps.push(Step {
    chunks: vec!["All written.".into()],
    ..Step::default()
  });
  let script = Script::new(steps);
  let url = provider(Arc::clone(&script));
  let tmux = start(&Start {
    name: "pane",
    home: &home,
    url: &url,
    cols: 120,
    rows: 36,
    args: &[],
    colors: false,
    animations: false,
  });
  tmux.type_text("write the files");
  tmux.keys(&["Enter"]);
  let mut seen = Vec::new();
  let deadline = Instant::now() + LIMIT;
  let mut i = 0;
  loop {
    i += 1;
    tmux.keys(&["M-s"]);
    // Sometimes twice within one of the chat's frames.
    if i % 3 == 0 {
      thread::sleep(Duration::from_millis(30));
      tmux.keys(&["M-s"]);
    }
    // The chat draws again within its next frames.
    thread::sleep(Duration::from_millis(450));
    let screen = tmux.screen();
    let bad = broken(&screen);
    if !bad.is_empty() {
      seen.push(format!("{bad:#?}\n{}", screen.join("\n")));
    }
    let done = screen.iter().any(|l| l.contains("All written."));
    if done || Instant::now() > deadline {
      break;
    }
  }
  assert!(
    seen.is_empty(),
    "{} broken screens:\n{}",
    seen.len(),
    seen[0]
  );
  drop(tmux);
  let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn a_running_command_is_drawn_in_place_without_a_cursor() {
  if !tmux_available() {
    eprintln!("tmux is not installed; the terminal test is skipped");
    return;
  }
  let home = scratch("tail", "fun = false\n");
  let command = "for i in 1 2 3 4 5 6 7 8 9 10; do echo \"  out $i\"; \
                 sleep 0.4; done";
  let script = Script::new(vec![
    Step {
      delay: Duration::from_millis(300),
      chunks: vec!["Running it.".into()],
      call: Some(("run_command".into(), json!({"command": command}))),
      ..Step::default()
    },
    Step {
      chunks: vec!["All ran.".into()],
      ..Step::default()
    },
  ]);
  let url = provider(Arc::clone(&script));
  let tmux = start(&Start {
    name: "tail",
    home: &home,
    url: &url,
    cols: 100,
    rows: 30,
    args: &[],
    colors: false,
    animations: true,
  });
  tmux.type_text("run it");
  tmux.keys(&["Enter"]);
  tmux.wait("the command", |s| s.iter().any(|l| l.contains("running `")));
  let mut seen = Vec::new();
  let deadline = Instant::now() + LIMIT;
  loop {
    let screen = tmux.screen();
    if screen.iter().any(|l| l.contains("All ran.")) {
      break;
    }
    let running = screen.iter().filter(|l| l.contains("running `")).count();
    // The last lines of the output under the working line, each where
    // the chat put it: five columns in, plus the two of the output.
    let drifted: Vec<&String> = screen
      .iter()
      .skip_while(|l| !l.contains("running `"))
      .skip(1)
      .take_while(|l| l.contains("out "))
      .filter(|l| !l.starts_with("       out "))
      .collect();
    // The full screen shows the chat's cursor only where it has one.
    let cursor = tmux.run(&["display", "-p", "-t", "chat", "#{cursor_flag}"]);
    if running > 1 || !drifted.is_empty() || cursor.trim() != "0" {
      seen.push(format!(
        "{running} working lines, drifted {drifted:?}, cursor {}:\n{}",
        cursor.trim(),
        screen.join("\n")
      ));
    }
    assert!(Instant::now() < deadline, "the answer never came");
    thread::sleep(Duration::from_millis(150));
  }
  assert!(
    seen.is_empty(),
    "{} broken screens:\n{}",
    seen.len(),
    seen[0]
  );
  drop(tmux);
  let _ = std::fs::remove_dir_all(&home);
}
