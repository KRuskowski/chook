//! End to end: the real `chook serve --stdio` of this repository, built
//! if needed, against a mock OpenAI-compatible provider on a local port.
//! The app (model and views, no window) sends a message from its
//! composer, answers the approval of a file write with the `y` key, and
//! sees the streamed answer; the file is written in the project. A
//! second test runs two sessions in tabs, each with its own process,
//! and answers a question that arrives in the tab that is not on show.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use chook_gui::app::App;
use chook_gui::hub::Hub;
use chook_gui::model::{Dialog, Phase};
use chook_gui::projects::Launch;
use chook_gui::rpc::{self, Connection};
use chook_gui::transcript::{Entry, ToolState};
use chook_protocol::Decision;
use gloomy_core::Vec2;
use gloomy_core::clipboard::MemoryClipboard;
use gloomy_core::input::InputEvent;
use serde_json::{Value, json};

const STEP: Duration = Duration::from_secs(60);

/// The chook binary of this repository: `CHOOK_BIN`, else built with
/// cargo into the repository's target folder.
fn chook_bin() -> PathBuf {
  if let Some(p) = std::env::var_os("CHOOK_BIN") {
    return PathBuf::from(p);
  }
  let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
  let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
  let status = Command::new(cargo)
    .args(["build", "--locked", "-p", "chook"])
    .current_dir(&repo)
    .status()
    .expect("run cargo build for chook");
  assert!(status.success(), "building chook failed");
  let target = std::env::var_os("CARGO_TARGET_DIR")
    .map(PathBuf::from)
    .unwrap_or_else(|| repo.join("target"));
  target
    .join("debug")
    .join(chook_gui::start::chook_file_name())
}

/// A mock provider: the first answer writes `notes.txt` with a tool
/// call, the one after the tool result is streamed text.
fn mock_provider() -> String {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let url = format!("http://{}/v1", listener.local_addr().unwrap());
  thread::spawn(move || {
    for stream in listener.incoming().flatten() {
      thread::spawn(move || serve(stream));
    }
  });
  url
}

fn serve(mut stream: TcpStream) {
  let mut reader = BufReader::new(stream.try_clone().unwrap());
  let mut first = String::new();
  if reader.read_line(&mut first).is_err() {
    return;
  }
  let mut len = 0;
  loop {
    let mut h = String::new();
    if reader.read_line(&mut h).is_err() {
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
  if first.starts_with("GET /v1/models") {
    let body = r#"{"object":"list","data":[{"id":"mock-a"},{"id":"mock-b"}]}"#;
    let _ = write!(
      stream,
      "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
       Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
      body.len()
    );
    return;
  }
  let req: Value = serde_json::from_slice(&body).unwrap_or_default();
  let last_role = req["messages"]
    .as_array()
    .and_then(|m| m.last())
    .map(|m| m["role"].as_str().unwrap_or("").to_string())
    .unwrap_or_default();
  let deltas: Vec<Value> = if last_role == "tool" {
    ["Wrote ", "the ", "file."]
      .map(|t| json!({"content": t}))
      .to_vec()
  } else {
    vec![json!({"tool_calls": [{
      "index": 0, "id": "call_w", "type": "function",
      "function": {"name": "write_file", "arguments": json!({
        "path": "notes.txt", "content": "from the gui\n"
      }).to_string()}
    }]})]
  };
  let _ = write!(
    stream,
    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
     Connection: close\r\n\r\n"
  );
  for d in deltas {
    let chunk = json!({"choices": [{"index": 0, "delta": d}]});
    let _ = write!(stream, "data: {chunk}\n\n");
    let _ = stream.flush();
    thread::sleep(Duration::from_millis(5));
  }
  let _ = write!(
    stream,
    "data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":3,\
     \"completion_tokens\":4}}}}\n\ndata: [DONE]\n\n"
  );
}

fn scratch(name: &str) -> PathBuf {
  let dir = std::env::temp_dir()
    .join(format!("chook-gui-e2e-{name}-{}", std::process::id()));
  let _ = std::fs::remove_dir_all(&dir);
  std::fs::create_dir_all(dir.join("project")).unwrap();
  dir
}

/// `chook serve --stdio` in `project` against the mock provider at
/// `url`, with a home, config and data folders of its own in `home`.
fn serve_command(
  chook: &Path,
  url: &str,
  project: &Path,
  home: &Path,
) -> Command {
  let mut cmd = Command::new(chook);
  cmd
    .args(["serve", "--stdio", "--url", url, "-m", "mock-a"])
    .args(["--mode", "ask"])
    .current_dir(project)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
  with_home(&mut cmd, home);
  cmd
}

/// Nothing of the user's: a home, config and data folders in `home`.
fn with_home(cmd: &mut Command, home: &Path) {
  cmd.env_clear();
  for var in ["PATH", "SYSTEMROOT", "WINDIR", "TEMP", "TMP"] {
    if let Some(v) = std::env::var_os(var) {
      cmd.env(var, v);
    }
  }
  cmd
    .env("HOME", home)
    .env("USERPROFILE", home)
    .env("APPDATA", home.join("appdata"))
    .env("XDG_CONFIG_HOME", home.join("xdg-config"))
    .env("XDG_DATA_HOME", home.join("xdg-data"))
    .env("CHOOK_CONFIG", home.join("config.toml"))
    .env("CHOOK_API_KEY", "sk-test")
    // Tests never download the local model.
    .env("CHOOK_NO_MODEL_DOWNLOAD", "1");
  // Windows finds no data folder in a cleared environment (it ignores
  // APPDATA there), and its programs need these to start.
  #[cfg(windows)]
  {
    cmd.env("CHOOK_DATA_DIR", home.join("data"));
    for var in [
      "SystemDrive",
      "ComSpec",
      "PATHEXT",
      "LOCALAPPDATA",
      "USERNAME",
      "USERDOMAIN",
      "COMPUTERNAME",
      "ProgramData",
    ] {
      if let Some(v) = std::env::var_os(var) {
        cmd.env(var, v);
      }
    }
  }
}

/// Sends what the app wants sent and takes in what arrived, until
/// `done` says so.
fn run_until(
  app: &mut App,
  conn: &mut Connection,
  what: &str,
  mut done: impl FnMut(&mut App) -> bool,
) {
  let deadline = Instant::now() + STEP;
  loop {
    for r in app.outbox() {
      conn.send(&r).expect("write to chook serve");
    }
    if done(app) {
      return;
    }
    assert!(Instant::now() < deadline, "timed out waiting for {what}");
    if let Some(first) = conn.recv_timeout(Duration::from_millis(200)) {
      let mut all = vec![first];
      all.extend(conn.drain());
      app.pump(all);
      // The views are rebuilt from real data on the way.
      app.frame(Vec2::new(1000.0, 700.0), 0.016);
    }
  }
}

#[test]
fn a_turn_with_an_approval_through_the_app() {
  let chook = chook_bin();
  assert!(chook.is_file(), "no chook at {}", chook.display());
  let url = mock_provider();
  let dir = scratch("one");
  let project = dir.join("project");

  let cmd = serve_command(&chook, &url, &project, &dir);
  let mut conn = Connection::spawn_command(cmd, rpc::no_wake()).unwrap();
  let mut app = App::session(Vec2::new(1000.0, 700.0), &project);

  run_until(&mut app, &mut conn, "initialize", |a| {
    assert!(
      !matches!(a.model.phase, Phase::Failed(_)),
      "{:?} {:?}",
      a.model.phase,
      a.model.log
    );
    a.model.ready() && !a.model.main.is_empty()
  });
  let server = app.model.server.clone().unwrap();
  assert!(server.fact.as_deref().is_some_and(|f| f.len() > 10));
  assert!(
    server.sandbox.root.as_deref().unwrap().ends_with("project"),
    "{server:?}"
  );
  assert_eq!(app.model.current_model(), Some("mock-a"));
  let ids: Vec<&str> = app.model.models.iter().map(|m| m.id.as_str()).collect();
  assert_eq!(ids, ["mock-a", "mock-b"]);

  // Type into the composer and press Enter.
  let mut clip = MemoryClipboard::new();
  for c in "write the notes".chars() {
    app.input(&InputEvent::typed(c), &mut clip);
  }
  app.input(
    &InputEvent::key(gloomy_core::Key::Enter, gloomy_core::Modifiers::NONE),
    &mut clip,
  );
  assert!(app.composer.is_empty(), "sent: {:?}", app.composer);

  run_until(&mut app, &mut conn, "the approval", |a| {
    a.model.approval().is_some()
  });
  let req = app.model.approval().unwrap().clone();
  assert_eq!(req.verb, "apply?");
  assert!(req.diff.contains("+from the gui"), "{req:?}");
  assert!(req.answers.contains(&Decision::Permanent));
  // A card in the transcript, with the keys.
  assert!(!app.modal(), "no dialog");
  assert!(app.approval_focused(), "the card has the keys");
  assert!(!project.join("notes.txt").exists(), "not before the yes");
  app.input(&InputEvent::typed('y'), &mut clip);
  assert!(app.model.approval().is_none());

  run_until(&mut app, &mut conn, "the answer", |a| {
    !a.model.busy()
      && a.model.main.items().iter().any(|i| {
        matches!(&i.entry, Entry::Assistant { text, .. }
                 if text == "Wrote the file.")
      })
  });
  assert_eq!(
    std::fs::read_to_string(project.join("notes.txt")).unwrap(),
    "from the gui\n"
  );
  let entries: Vec<&Entry> =
    app.model.main.items().iter().map(|i| &i.entry).collect();
  assert!(entries.iter().any(|e| matches!(
    e,
    Entry::Approval {
      decision: Some(Decision::Yes),
      ..
    }
  )));
  assert!(entries.iter().any(|e| matches!(
    e,
    Entry::Tool {
      state: ToolState::Done,
      ..
    }
  )));
  let status = app.model.status.clone().unwrap();
  assert_eq!(status.last.unwrap().prompt_tokens, Some(6));

  // A new conversation, then back to this one: it comes back in full.
  app.model.new_session();
  run_until(&mut app, &mut conn, "the new conversation", |a| {
    !a.model.main.has_messages()
  });
  app.model.open_sessions();
  run_until(&mut app, &mut conn, "the saved conversations", |a| {
    matches!(&a.model.dialog, Some(Dialog::Sessions { list: Some(l), .. })
             if !l.is_empty())
  });
  app.model.resume(None);
  run_until(&mut app, &mut conn, "the resumed conversation", |a| {
    a.model.main.items().iter().any(|i| {
      matches!(&i.entry, Entry::Assistant { text, .. }
               if text == "Wrote the file.")
    })
  });
  let entries: Vec<&Entry> =
    app.model.main.items().iter().map(|i| &i.entry).collect();
  assert!(matches!(entries[0], Entry::Session { resumed: true, .. }));
  assert!(entries.iter().any(
    |e| matches!(e, Entry::User { text, .. } if text == "write the notes")
  ));
  assert!(entries.iter().any(|e| matches!(
    e,
    Entry::Tool { title: Some(t), .. } if t.contains("notes.txt")
  )));

  // The sidebar's workspaces: a folder that is no git repository has
  // none, and says why.
  app.model.open_workspaces();
  run_until(&mut app, &mut conn, "the workspaces", |a| {
    a.model.workspaces.list.is_some()
  });
  let list = app.model.workspaces.list.as_ref().unwrap();
  assert!(list.workspaces.is_empty());
  assert!(list.unavailable.is_some(), "{list:?}");

  // Closing the window: shutdown, and the process ends.
  app.model.shutdown();
  for r in app.outbox() {
    conn.send(&r).unwrap();
  }
  let deadline = Instant::now() + STEP;
  while conn.exit_status().is_none() {
    assert!(Instant::now() < deadline, "chook serve did not exit");
    thread::sleep(Duration::from_millis(50));
  }
  let _ = std::fs::remove_dir_all(&dir);
}

/// Runs the hub until `done` says so.
fn hub_until(
  app: &mut App,
  hub: &mut Hub,
  spawn: &mut dyn FnMut(&Launch) -> Result<Connection, String>,
  what: &str,
  mut done: impl FnMut(&mut App) -> bool,
) {
  let deadline = Instant::now() + STEP;
  let mut no_projects = |_: &[String]| Err("no projects here".to_string());
  loop {
    hub.exchange(app, spawn, &mut no_projects);
    app.frame(Vec2::new(1000.0, 700.0), 0.016);
    if done(app) {
      return;
    }
    assert!(Instant::now() < deadline, "timed out waiting for {what}");
    thread::sleep(Duration::from_millis(20));
  }
}

fn press(app: &mut App, chord: &str, clip: &mut MemoryClipboard) {
  let c = gloomy_core::input::Chord::parse(chord).unwrap();
  let text = match &c.key {
    gloomy_core::Key::Character(s)
      if c.mods == gloomy_core::Modifiers::NONE =>
    {
      Some(s.clone())
    }
    _ => None,
  };
  app.input(
    &InputEvent::Key {
      key: c.key,
      mods: c.mods,
      text,
    },
    clip,
  );
}

#[test]
fn two_sessions_in_tabs_and_a_question_from_the_one_not_on_show() {
  let chook = chook_bin();
  let url = mock_provider();
  let dir = scratch("tabs");
  let (a_dir, b_dir) = (dir.join("project"), dir.join("other"));
  std::fs::create_dir_all(&b_dir).unwrap();
  let mut spawn = |launch: &Launch| {
    let cmd = serve_command(&chook, &url, &launch.dir, &dir);
    Connection::spawn_command(cmd, rpc::no_wake()).map_err(|e| e.to_string())
  };
  let mut hub = Hub::new();
  let mut clip = MemoryClipboard::new();
  let mut app = App::choose(Vec2::new(1000.0, 700.0), Vec::new());
  app.open_request = Some(Launch::folder(&a_dir));
  hub_until(&mut app, &mut hub, &mut spawn, "the first session", |a| {
    a.model.ready() && !a.model.main.is_empty()
  });
  let first = app.session_id();
  assert!(!app.tab_bar_shown(), "one session: no tab bar");

  // A second tab, in another folder, with its own process.
  press(&mut app, "ctrl+t", &mut clip);
  assert_eq!(app.session_count(), 2);
  assert!(app.tab_bar_shown());
  app.frame(Vec2::new(1000.0, 700.0), 0.016);
  for c in b_dir.to_string_lossy().chars() {
    app.input(&InputEvent::typed(c), &mut clip);
  }
  press(&mut app, "enter", &mut clip);
  hub_until(&mut app, &mut hub, &mut spawn, "the second session", |a| {
    a.model.ready() && !a.model.main.is_empty()
  });
  let second = app.session_id();
  assert_ne!(first, second);
  assert_eq!(hub.len(), 2);
  assert_eq!(app.dir.as_deref(), Some(b_dir.as_path()));

  // A message in the second tab, then back to the first before the
  // answer comes: the question arrives in the tab that is not on show.
  for c in "write the notes".chars() {
    app.input(&InputEvent::typed(c), &mut clip);
  }
  press(&mut app, "enter", &mut clip);
  press(&mut app, "ctrl+tab", &mut clip);
  assert_eq!(app.session_id(), first);
  let show = format!("session:show:{second}");
  hub_until(
    &mut app,
    &mut hub,
    &mut spawn,
    "the background question",
    |a| a.tabs().iter().any(|t| t.id == second && t.waiting),
  );
  assert_eq!(app.session_id(), first, "the first tab stays on show");
  assert!(app.model.approval().is_none(), "not this tab's question");
  let toast = app
    .toasts
    .toasts()
    .iter()
    .find(|t| t.action.as_ref().is_some_and(|(_, a)| *a == show))
    .cloned()
    .expect("a toast that leads to the question");
  assert!(toast.text.contains("other"), "{}", toast.text);
  assert!(toast.text.contains("write_file"), "{}", toast.text);

  // The toast's button shows the second tab, where the card has the
  // keys.
  assert!(app.click(&show));
  assert_eq!(app.session_id(), second);
  assert!(app.approval_focused());
  assert!(app.toasts.toasts().iter().all(|t| t.id != toast.id));
  app.input(&InputEvent::typed('y'), &mut clip);
  hub_until(&mut app, &mut hub, &mut spawn, "the answer", |a| {
    !a.model.busy()
      && a.model.main.items().iter().any(|i| {
        matches!(&i.entry, Entry::Assistant { text, .. }
                 if text == "Wrote the file.")
      })
  });
  assert_eq!(
    std::fs::read_to_string(b_dir.join("notes.txt")).unwrap(),
    "from the gui\n"
  );
  assert!(!a_dir.join("notes.txt").exists(), "only the second folder");

  // Closing the idle tab ends its process; the first one stays.
  press(&mut app, "ctrl+w", &mut clip);
  assert!(app.close_asked().is_none(), "nothing runs: no question");
  assert_eq!(app.session_id(), first);
  hub.exchange(&mut app, &mut spawn, &mut |_| Ok(String::new()));
  assert_eq!(hub.len(), 1);
  assert!(hub.has(first) && !hub.has(second));
  assert!(!app.tab_bar_shown());
  assert!(app.model.ready());

  hub.shutdown(&mut app, Duration::from_secs(10));
  assert!(hub.is_empty());
  let _ = std::fs::remove_dir_all(&dir);
}

/// `chook project ARGS` with the home of `serve_command`.
fn project_command(
  chook: &Path,
  home: &Path,
  args: &[String],
) -> Result<String, String> {
  let mut cmd = Command::new(chook);
  cmd.arg("project").args(args).current_dir(home);
  with_home(&mut cmd, home);
  let out = cmd.output().map_err(|e| e.to_string())?;
  if out.status.success() {
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
  } else {
    Err(String::from_utf8_lossy(&out.stderr).into_owned())
  }
}

#[test]
fn folders_added_in_the_app_restart_chook_in_the_same_conversation() {
  let chook = chook_bin();
  let url = mock_provider();
  let dir = scratch("folders");
  let project = dir.join("project");
  let notes = dir.join("notes");
  let web = dir.join("web");
  std::fs::create_dir_all(&notes).unwrap();
  std::fs::create_dir_all(&web).unwrap();
  let mut spawn = |launch: &Launch| {
    let mut cmd = serve_command(&chook, &url, &launch.dir, &dir);
    cmd.args(&launch.args);
    for (k, v) in &launch.env {
      cmd.env(k, v);
    }
    Connection::spawn_command(cmd, rpc::no_wake()).map_err(|e| e.to_string())
  };
  let mut projects = |args: &[String]| project_command(&chook, &dir, args);
  let mut hub = Hub::new();
  let mut clip = MemoryClipboard::new();
  let size = Vec2::new(1000.0, 700.0);
  let mut app = App::choose(size, Vec::new());
  app.open_request = Some(Launch::folder(&project));
  let mut run =
    |app: &mut App, hub: &mut Hub, what: &str, done: &dyn Fn(&App) -> bool| {
      let deadline = Instant::now() + STEP;
      loop {
        hub.exchange(app, &mut spawn, &mut projects);
        app.frame(size, 0.016);
        if done(app) {
          return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(20));
      }
    };
  run(&mut app, &mut hub, "the session", &|a| a.model.ready());
  assert_eq!(app.model.folders().len(), 1);
  for c in "write the notes".chars() {
    app.input(&InputEvent::typed(c), &mut clip);
  }
  press(&mut app, "enter", &mut clip);
  run(&mut app, &mut hub, "the question", &|a| {
    a.model.approval().is_some()
  });
  app.input(&InputEvent::typed('y'), &mut clip);
  let answered = |a: &App| {
    a.model.main.items().iter().any(|i| {
      matches!(&i.entry, Entry::Assistant { text, .. }
               if text == "Wrote the file.")
    })
  };
  run(&mut app, &mut hub, "the answer", &|a| {
    !a.model.busy() && answered(a)
  });
  let conversation = app.model.status.as_ref().unwrap().conversation.clone();
  assert!(conversation.is_some());

  // The folders popover adds a read-only folder: chook starts again with
  // it, and the conversation is back.
  assert!(app.click("folders"));
  assert!(matches!(app.model.dialog, Some(Dialog::Folders)));
  app.folder_input = notes.to_string_lossy().into_owned();
  assert!(app.click("folder-ro"));
  assert!(app.click("folder-add"));
  run(&mut app, &mut hub, "the restart", &|a| {
    a.model.ready() && a.model.folders().len() == 2 && answered(a)
  });
  let status = app.model.status.clone().unwrap();
  assert_eq!(status.conversation, conversation);
  let folders: Vec<(String, bool)> = status
    .folders
    .iter()
    .map(|f| (f.name.clone(), f.writable))
    .collect();
  assert_eq!(
    folders,
    [("project".to_string(), true), ("notes".to_string(), false)]
  );
  assert!(
    app
      .launch
      .as_ref()
      .unwrap()
      .env
      .iter()
      .any(|(k, _)| k == chook_gui::projects::RESTART_ENV)
  );
  assert_eq!(hub.len(), 1, "the old chook is gone");

  // A new tab makes a project of two folders and opens it.
  press(&mut app, "ctrl+t", &mut clip);
  app.frame(size, 0.016);
  for d in [&web, &notes] {
    app.path_input = d.to_string_lossy().into_owned();
    assert!(app.click("project-pick"));
  }
  assert!(app.click("project-ro:1"));
  app.project_name = "site".into();
  assert!(app.click("project-create"));
  run(&mut app, &mut hub, "the project", &|a| {
    a.model.ready() && a.model.project() == Some("site")
  });
  let folders: Vec<(String, bool)> = app
    .model
    .folders()
    .iter()
    .map(|f| (f.name.clone(), f.writable))
    .collect();
  assert_eq!(
    folders,
    [("web".to_string(), true), ("notes".to_string(), false)]
  );
  let listed = project_command(&chook, &dir, &["list".into()]).unwrap();
  assert!(listed.contains("site"), "{listed}");

  hub.shutdown(&mut app, Duration::from_secs(10));
  let _ = std::fs::remove_dir_all(&dir);
}

/// `chook memory import` of `n` notes (a flat folder of Markdown files,
/// as Claude Code keeps them), into the scratch home's global memory.
fn import_notes(chook: &Path, project: &Path, home: &Path, n: usize) {
  let words = ["lantern", "harbour", "quartz", "meadow", "zebra"];
  let folder = home.join("import");
  std::fs::create_dir_all(&folder).unwrap();
  for i in 0..n {
    let text = format!(
      "---\nname: note-{i:04}\ndescription: \"Note {i} about the {} \
       of the build\"\nkind: {}\nimportance: {}\n---\nBody of note {i}.\n",
      words[i % words.len()],
      ["note", "feedback", "project", "reference"][i % 4],
      i % 4
    );
    std::fs::write(folder.join(format!("note-{i:04}.md")), text).unwrap();
  }
  let mut cmd = Command::new(chook);
  cmd
    .args(["memory", "import"])
    .arg(&folder)
    .current_dir(project);
  with_home(&mut cmd, home);
  let out = cmd.output().expect("run chook memory import");
  assert!(
    out.status.success(),
    "{}",
    String::from_utf8_lossy(&out.stderr)
  );
}

#[test]
fn the_memory_view_pages_thousands_of_notes_from_chook() {
  const N: usize = 3000;
  let chook = chook_bin();
  let url = mock_provider();
  let dir = scratch("memory");
  let project = dir.join("project");
  import_notes(&chook, &project, &dir, N);
  let cmd = serve_command(&chook, &url, &project, &dir);
  let mut conn = Connection::spawn_command(cmd, rpc::no_wake()).unwrap();
  let size = Vec2::new(1000.0, 700.0);
  let mut app = App::session(size, &project);
  run_until(&mut app, &mut conn, "initialize", |a| a.model.ready());

  // The view opens on the first page, with the numbers of every layer.
  let started = Instant::now();
  assert!(app.click("memory"));
  run_until(&mut app, &mut conn, "the first page", |a| {
    a.model.memory().is_some_and(|v| v.total.is_some())
  });
  let first = started.elapsed();
  let v = app.model.memory().unwrap();
  assert_eq!(v.total, Some(N));
  assert!(v.loaded() < N, "a page, not everything: {}", v.loaded());
  assert_eq!(v.facets.as_ref().unwrap().total, N as u64);
  eprintln!("first page of {N} notes from chook in {first:?}");

  // End: the last note, from its own page.
  let mut clip = MemoryClipboard::new();
  app.interaction.focused_id = None;
  app.input(
    &InputEvent::key(gloomy_core::Key::End, gloomy_core::Modifiers::NONE),
    &mut clip,
  );
  run_until(&mut app, &mut conn, "the last note", |a| {
    a.model.memory().is_some_and(|v| {
      v.details
        .as_ref()
        .is_some_and(|d| d.fact.name == "note-2999")
    })
  });

  // A search: once typing pauses, the engine ranks; every hit is one of
  // the fifth of the notes about zebras.
  app.input(
    &InputEvent::key(
      gloomy_core::Key::Character("f".into()),
      gloomy_core::Modifiers::CTRL,
    ),
    &mut clip,
  );
  for c in "zebra".chars() {
    app.input(&InputEvent::typed(c), &mut clip);
  }
  app.frame(size, 0.5);
  run_until(&mut app, &mut conn, "the search", |a| {
    a.model
      .memory()
      .is_some_and(|v| v.query == "zebra" && v.total.is_some() && !v.loading())
  });
  let v = app.model.memory().unwrap();
  let found = v.total.unwrap();
  assert!(found >= 50, "{found} found");
  let row = v.row(0).unwrap();
  assert!(row.fact.description.contains("zebra"), "{:?}", row.fact);
  assert!(row.found.as_ref().is_some_and(|f| !f.reasons.is_empty()));

  // Three selected with the keys, forgotten after one question.
  app.input(
    &InputEvent::key(gloomy_core::Key::Escape, gloomy_core::Modifiers::NONE),
    &mut clip,
  );
  run_until(&mut app, &mut conn, "every note again", |a| {
    a.model
      .memory()
      .is_some_and(|v| v.query.is_empty() && v.total == Some(N))
  });
  app.interaction.focused_id = None;
  let down = |shift: bool| {
    let mods = if shift {
      gloomy_core::Modifiers::SHIFT
    } else {
      gloomy_core::Modifiers::NONE
    };
    InputEvent::key(gloomy_core::Key::Down, mods)
  };
  app.input(&down(false), &mut clip);
  app.input(&down(true), &mut clip);
  app.input(&down(true), &mut clip);
  assert_eq!(app.model.memory().unwrap().selected.len(), 3);
  app.input(
    &InputEvent::key(gloomy_core::Key::Delete, gloomy_core::Modifiers::NONE),
    &mut clip,
  );
  app.input(
    &InputEvent::key(gloomy_core::Key::Enter, gloomy_core::Modifiers::NONE),
    &mut clip,
  );
  run_until(&mut app, &mut conn, "three fewer", |a| {
    a.model.memory().is_some_and(|v| v.total == Some(N - 3))
  });
  let v = app.model.memory().unwrap();
  assert_eq!(v.row(0).unwrap().fact.name, "note-0003");
}
