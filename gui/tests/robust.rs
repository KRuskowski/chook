//! A chook that is slow to start, ends early or dies in a tab not on
//! show, played by small shell scripts in place of `chook serve`,
//! through the same hub the window uses: the app keeps waiting without a
//! time limit (and offers to keep waiting or cancel), and when chook
//! goes away the window stays and says why, with chook's last words, its
//! log file and a way to try again.
//!
//! Unix only: the stand-ins are shell scripts.

#![cfg(unix)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

use chook_gui::app::{App, GlueRequest, Screen};
use chook_gui::hub::Hub;
use chook_gui::model::Phase;
use chook_gui::projects::Launch;
use chook_gui::rpc::{self, Connection};
use gloomy_core::{Vec2, Widget};

fn size() -> Vec2 {
  Vec2::new(1000.0, 700.0)
}

/// A stand-in for chook: `script` run by sh. Its stderr goes to a log
/// file next to it.
struct Fake {
  dir: tempfile::TempDir,
  scripts: Vec<(PathBuf, String)>,
}

impl Fake {
  fn new() -> Fake {
    Fake {
      dir: tempfile::tempdir().unwrap(),
      scripts: Vec::new(),
    }
  }

  /// A project folder; chook started there runs `script`.
  fn folder(&mut self, name: &str, script: &str) -> PathBuf {
    let dir = self.dir.path().join(name);
    std::fs::create_dir_all(&dir).unwrap();
    self.scripts.push((dir.clone(), script.to_string()));
    dir
  }

  fn spawn(&self, launch: &Launch) -> Result<Connection, String> {
    let script = self
      .scripts
      .iter()
      .find(|(d, _)| *d == launch.dir)
      .map(|(_, s)| s.clone())
      .ok_or("no script for this folder")?;
    let mut cmd = Command::new("sh");
    cmd.arg("-c").arg(script).current_dir(&launch.dir);
    let name = launch.dir.file_name().unwrap().to_string_lossy();
    let log = self.dir.path().join("logs").join(format!("{name}.log"));
    Connection::spawn_logged(cmd, rpc::no_wake(), Some(log))
      .map_err(|e| e.to_string())
  }
}

/// Runs the hub until `done` says so.
fn until(
  app: &mut App,
  hub: &mut Hub,
  fake: &Fake,
  what: &str,
  mut done: impl FnMut(&mut App) -> bool,
) {
  let deadline = Instant::now() + Duration::from_secs(20);
  let mut spawn = |l: &Launch| fake.spawn(l);
  let mut no_projects = |_: &[String]| Err("no projects here".to_string());
  loop {
    hub.exchange(app, &mut spawn, &mut no_projects);
    app.frame(size(), 0.016);
    if done(app) {
      return;
    }
    assert!(Instant::now() < deadline, "timed out waiting for {what}");
    thread::sleep(Duration::from_millis(20));
  }
}

fn has_action(w: &Widget, action: &str) -> bool {
  match w {
    Widget::Button { action: a, .. } => a == action,
    Widget::Container { children, .. } => {
      children.iter().any(|c| has_action(c, action))
    }
    _ => false,
  }
}

fn texts(w: &Widget, out: &mut String) {
  match w {
    Widget::Label { text, .. } | Widget::Button { text, .. } => {
      out.push_str(text);
      out.push('\n');
    }
    Widget::Markdown { source, .. } => {
      out.push_str(source);
      out.push('\n');
    }
    Widget::Container { children, .. } => {
      children.iter().for_each(|c| texts(c, out))
    }
    _ => {}
  }
}

fn text(app: &App) -> String {
  let mut s = String::new();
  texts(&app.ui, &mut s);
  s
}

/// Never answers: reads its input until it is closed, its output open.
const SILENT: &str = "while read -r _; do :; done";

#[test]
fn a_slow_start_is_waited_for_and_can_be_cancelled() {
  let mut fake = Fake::new();
  let dir = fake.folder("busy", &format!("sleep 1; {SILENT}"));
  let mut hub = Hub::new();
  let mut app = App::choose(size(), Vec::new());
  app.open_request = Some(Launch::folder(&dir));
  until(&mut app, &mut hub, &fake, "the start", |a| {
    a.screen == Screen::Session
  });
  // No answer for a long time: still starting, never given up.
  let started = app.model.started_at.expect("the start time");
  app.now_override = Some(started + 2);
  app.frame(size(), 0.0);
  assert_eq!(app.model.phase, Phase::Starting);
  assert!(text(&app).contains("2 s"), "{}", text(&app));
  assert!(!has_action(&app.ui, "start:wait"), "too early for the hint");
  app.now_override = Some(started + 200);
  until(&mut app, &mut hub, &fake, "a while", |_| true);
  assert_eq!(app.model.phase, Phase::Starting);
  let t = text(&app);
  assert!(t.contains("The computer seems busy"), "{t}");
  assert!(t.contains("no time limit"), "{t}");
  assert!(has_action(&app.ui, "start:wait"));
  assert!(app.click("start:wait"));
  app.frame(size(), 0.0);
  assert!(text(&app).contains("Still starting after 200 s"));
  assert!(!has_action(&app.ui, "start:wait"));
  // Cancel: back to the folder choice, the process stopped.
  assert!(app.click("start:cancel"));
  until(&mut app, &mut hub, &fake, "the cancel", |a| {
    matches!(a.screen, Screen::Choose { .. })
  });
  assert!(hub.is_empty());
}

#[test]
fn an_early_exit_keeps_the_window_and_says_why() {
  let mut fake = Fake::new();
  let dir = fake.folder(
    "broken",
    "echo 'error: config file: line 3: expected a value' >&2; \
     echo 'see docs/usage.md' >&2; exit 2",
  );
  let mut hub = Hub::new();
  let mut app = App::choose(size(), Vec::new());
  app.toasts.animate = false;
  app.open_request = Some(Launch::folder(&dir));
  until(&mut app, &mut hub, &fake, "the failure", |a| a.model.down());
  let Phase::Failed(why) = &app.model.phase else {
    panic!("{:?}", app.model.phase);
  };
  assert!(why.contains("exit status: 2"), "{why}");
  let t = text(&app);
  assert!(t.contains("chook did not start"), "{t}");
  assert!(t.contains("line 3: expected a value"), "{t}");
  assert!(has_action(&app.ui, "reopen"), "Try again");
  assert!(has_action(&app.ui, "log:open"), "Open log");
  // The log file has what chook wrote.
  let log = app.model.log_file.clone().expect("a log file");
  let deadline = Instant::now() + Duration::from_secs(5);
  while Instant::now() < deadline
    && !std::fs::read_to_string(&log).is_ok_and(|t| t.contains("docs/usage"))
  {
    thread::sleep(Duration::from_millis(20));
  }
  let logged = std::fs::read_to_string(&log).unwrap();
  assert!(logged.contains("line 3: expected a value"), "{logged}");
  // A notification with its last words leads to the log too.
  let toast = app
    .toasts
    .toasts()
    .iter()
    .find(|t| t.text.contains("chook stopped"))
    .expect("a notification");
  assert!(toast.text.contains("see docs/usage.md"), "{}", toast.text);
  assert_eq!(
    toast.action.as_ref().map(|a| a.1.as_str()),
    Some("log:open")
  );
  app.click("log:open");
  assert_eq!(app.glue, [GlueRequest::OpenFile(log)]);
  // Try again starts it once more.
  app.click("reopen");
  assert_eq!(app.open_request, Some(Launch::folder(&dir)));
}

#[test]
fn a_tab_not_on_show_whose_chook_dies_says_so() {
  let mut fake = Fake::new();
  let quiet = fake.folder("quiet", SILENT);
  let dying = fake.folder(
    "dying",
    "sleep 1; echo 'panicked at engine.rs:12' >&2; exit 101",
  );
  let mut hub = Hub::new();
  let mut app = App::choose(size(), Vec::new());
  app.toasts.animate = false;
  app.open_request = Some(Launch::folder(&quiet));
  until(&mut app, &mut hub, &fake, "the first tab", |a| {
    a.screen == Screen::Session
  });
  app.new_tab();
  let second = app.session_id();
  app.open_request = Some(Launch::folder(&dying));
  until(&mut app, &mut hub, &fake, "the second tab", |a| {
    a.screen == Screen::Session
  });
  // Back to the first tab while the second one's chook dies.
  app.switch_session(0);
  until(&mut app, &mut hub, &fake, "the death", |a| {
    a.tabs().iter().any(|t| t.id == second && t.failed)
  });
  let toast = app
    .toasts
    .toasts()
    .iter()
    .find(|t| t.text.contains("chook stopped"))
    .expect("a notification");
  assert!(toast.text.contains("**dying**"), "{}", toast.text);
  assert!(
    toast.text.contains("panicked at engine.rs:12"),
    "{}",
    toast.text
  );
  assert_eq!(
    toast.action.as_ref().map(|a| a.1.clone()),
    Some(format!("session:show:{second}"))
  );
  // The tab on show is untouched, the window is still there.
  assert_eq!(app.model.phase, Phase::Starting);
  assert_eq!(app.session_count(), 2);
  let dir_of = |p: &Path| p.to_path_buf();
  assert_eq!(app.dir.as_deref().map(dir_of), Some(quiet));
}
