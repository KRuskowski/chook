//! The list of commands under the input box, on a real terminal: chook
//! runs in a tmux server of the test's own (`tmux -L`) against a scripted
//! provider, once in the full screen (the default) and once inline. `/mo`
//! opens the list with `/model` first and the hint for its help, Tab puts
//! `/model ` in and the list turns to the provider's models, Esc closes
//! it; while the model works the list still opens, and `/model` says it
//! waits for the end of the turn. First the start line names the
//! version, and `/version` prints the details.
//!
//! Skipped (with a note) where tmux is not installed.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::json;

const LIMIT: Duration = Duration::from_secs(120);

/// A provider with three models whose answers wait for `go`.
fn provider(go: Arc<AtomicBool>) -> String {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let url = format!("http://{}/v1", listener.local_addr().unwrap());
  thread::spawn(move || {
    for stream in listener.incoming().flatten() {
      let go = Arc::clone(&go);
      thread::spawn(move || answer(stream, &go));
    }
  });
  url
}

fn answer(mut stream: TcpStream, go: &AtomicBool) {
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
    let body = r#"{"object":"list","data":[{"id":"m"},
      {"id":"gemini-pro"},{"id":"gpt-oss"}]}"#;
    let _ = write!(
      stream,
      "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
       Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
      body.len()
    );
    return;
  }
  let deadline = Instant::now() + LIMIT;
  while !go.load(Ordering::SeqCst) && Instant::now() < deadline {
    thread::sleep(Duration::from_millis(20));
  }
  let _ = write!(
    stream,
    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
     Connection: close\r\n\r\n"
  );
  let chunk =
    json!({"choices": [{"index": 0, "delta": {"content": "Done here."}}]});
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

  fn keys(&self, keys: &[&str]) {
    let mut args = vec!["send-keys", "-t", "chat"];
    args.extend_from_slice(keys);
    self.run(&args);
  }

  fn type_text(&self, text: &str) {
    self.run(&["send-keys", "-t", "chat", "-l", text]);
  }

  fn screen(&self) -> Vec<String> {
    self
      .run(&["capture-pane", "-p", "-t", "chat"])
      .lines()
      .map(|l| l.trim_end().to_string())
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

fn scratch(name: &str) -> PathBuf {
  let dir = std::env::temp_dir()
    .join(format!("chook-tui-slash-{name}-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(dir.join("project")).unwrap();
  std::fs::write(dir.join("config.toml"), "fun = false\n").unwrap();
  dir
}

/// Starts chook in a tmux window of 100 by 36, in the full screen or
/// `inline`.
fn start(name: &str, home: &Path, url: &str, inline: bool) -> Tmux {
  let tmux = Tmux {
    socket: format!("chook-slash-{name}-{}", std::process::id()),
  };
  let project = home.join("project").display().to_string();
  let mut args: Vec<String> = [
    "new-session",
    "-d",
    "-s",
    "chat",
    "-x",
    "100",
    "-y",
    "36",
    "-c",
  ]
  .iter()
  .map(|s| s.to_string())
  .collect();
  args.push(project);
  args.extend(["env".to_string(), "-i".to_string()]);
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
    args.push(format!("{k}={v}"));
  }
  args.push(env!("CARGO_BIN_EXE_chook").to_string());
  for a in ["--url", url, "-m", "m", "--mode", "auto-edit"] {
    args.push(a.to_string());
  }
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

fn has(screen: &[String], text: &str) -> bool {
  screen.iter().any(|l| l.contains(text))
}

/// The row of the list that shows `label`, chosen (`›`) or not.
fn row<'a>(screen: &'a [String], label: &str) -> Option<&'a String> {
  screen.iter().find(|l| {
    let t = l.trim_start().trim_start_matches(['›', '│', ' ']);
    t.starts_with(label) && !l.contains("> ")
  })
}

const HINT: &str = "/help model for details";

fn the_list(name: &str, inline: bool) {
  if !tmux_available() {
    eprintln!("tmux is not installed; the terminal test is skipped");
    return;
  }
  let home = scratch(name);
  let go = Arc::new(AtomicBool::new(false));
  let url = provider(Arc::clone(&go));
  let tmux = start(name, &home, &url, inline);

  // The header's first line begins with the version.
  let version = format!(" chook {}  ", env!("CARGO_PKG_VERSION"));
  tmux.wait("the version on the start line", |s| has(s, &version));
  // `/version`: the details, at once.
  tmux.type_text("/version");
  tmux.keys(&["Enter"]);
  let screen = tmux.wait("the version's details", |s| {
    has(s, "installed as") && has(s, "protocol     version 1")
  });
  assert!(has(&screen, "data folder"), "{}", screen.join("\n"));

  // `/mo`: the list, `/model` chosen, its arguments and the help hint.
  tmux.type_text("/mo");
  let screen = tmux.wait("the list of commands", |s| {
    has(s, HINT) && row(s, "/models").is_some()
  });
  eprintln!("{name}, /mo:\n{}", screen.join("\n"));
  let model = row(&screen, "/model ").expect("the /model row");
  assert!(model.contains('›'), "chosen first: {model}");
  assert!(model.contains("[name] [effort]"), "{model}");
  assert!(model.contains("switch the model"), "{model}");
  assert!(row(&screen, "/mode ").is_some(), "{}", screen.join("\n"));
  assert!(!has(&screen, "(after this turn)"), "nothing runs");

  // Tab: `/model ` in the box, the list shows the provider's models.
  tmux.keys(&["Tab"]);
  let screen = tmux.wait("the models in the list", |s| {
    has(s, "> /model") && row(s, "gpt-oss").is_some()
  });
  eprintln!("{name}, /model :\n{}", screen.join("\n"));
  assert!(row(&screen, "gemini-pro").is_some());
  assert!(row(&screen, "gemini-pro").unwrap().contains("frontier"));
  // The model in use is marked and chosen.
  let current = row(&screen, "● m").expect("the model in use");
  assert!(current.contains('›'), "{current}");
  assert!(has(&screen, HINT));

  // Esc closes the list; the text stays.
  tmux.keys(&["Escape"]);
  let screen = tmux.wait("the list closed", |s| {
    !has(s, HINT) && row(s, "gpt-oss").is_none()
  });
  assert!(has(&screen, "> /model"), "{}", screen.join("\n"));

  // While the model works: the list still opens, and `/model` waits.
  tmux.keys(&["C-u"]);
  tmux.type_text("say something");
  tmux.keys(&["Enter"]);
  tmux.wait("the turn running", |s| has(s, "Type ahead"));
  tmux.type_text("/mo");
  let screen = tmux.wait("the list during the turn", |s| {
    row(s, "/model ").is_some_and(|r| r.contains("(after this turn)"))
  });
  eprintln!("{name}, /mo while busy:\n{}", screen.join("\n"));
  // Typing goes on in the box meanwhile; Esc closes the list only.
  tmux.keys(&["Escape"]);
  tmux.wait("the list closed again", |s| !has(s, HINT));
  tmux.keys(&["C-u"]);
  go.store(true, Ordering::SeqCst);
  let screen = tmux.wait("the answer", |s| {
    has(s, "Done here.") && has(s, "Ask anything")
  });
  assert!(!has(&screen, "Interrupted"), "{}", screen.join("\n"));
  let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn the_list_of_commands_in_the_full_screen() {
  the_list("full", false);
}

#[test]
fn the_list_of_commands_inline() {
  the_list("inline", true);
}
