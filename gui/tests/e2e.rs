//! End to end: the real `chook serve --stdio` of this repository, built
//! if needed, against a mock OpenAI-compatible provider on a local port.
//! The app (model and views, no window) sends a message from its
//! composer, answers the approval of a file write with the `y` key, and
//! sees the streamed answer; the file is written in the project. A
//! second test runs two sessions in tabs, each with its own process,
//! and answers a question that arrives in the tab that is not on show.
//! Another adds providers in Settings through the real `chook config`
//! against a local model server.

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
use gloomy_core::clipboard::{Clipboard, MemoryClipboard};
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
  // The model list follows the initialize answer (`models_changed`).
  run_until(&mut app, &mut conn, "the model list", |a| {
    !a.model.models.is_empty()
  });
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

/// The key the model server takes.
const GOOD_KEY: &str = "sk-good";

/// The key the model server answers slowly for, as a gateway that was
/// asleep does.
const SLOW_KEY: &str = "sk-slow";

/// A server of models at `http://127.0.0.1:PORT` (returned), shaped like
/// a LiteLLM gateway: `GET /v1/models` lists twelve models and one for
/// embeddings for [`GOOD_KEY`], sent as a bearer token or, as the Claude
/// API takes it, in `x-api-key`; the same after 7 s for [`SLOW_KEY`];
/// 401 for any other key; 404 for every other path (an address without
/// `/v1`).
fn models_server() -> String {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let url = format!("http://{}", listener.local_addr().unwrap());
  thread::spawn(move || {
    for stream in listener.incoming().flatten() {
      thread::spawn(move || answer_models(stream));
    }
  });
  url
}

/// One request to [`models_server`].
fn answer_models(mut stream: TcpStream) {
  let mut reader = BufReader::new(stream.try_clone().unwrap());
  let mut first = String::new();
  let _ = reader.read_line(&mut first);
  let mut key = String::new();
  loop {
    let mut h = String::new();
    if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" {
      break;
    }
    let lower = h.to_lowercase();
    let value = h.split_once(':').map_or("", |(_, v)| v.trim());
    if lower.starts_with("authorization:") {
      key = value.strip_prefix("Bearer ").unwrap_or("").to_string();
    } else if lower.starts_with("x-api-key:") {
      key = value.to_string();
    }
  }
  if key == SLOW_KEY {
    thread::sleep(Duration::from_secs(7));
  }
  let mut models: Vec<Value> = (0..12)
    .map(|i| json!({"id": format!("model-{i:02}"), "type": "model"}))
    .collect();
  models.push(json!({"id": "text-embedding-3", "type": "model"}));
  let (status, body) = if !first.starts_with("GET /v1/models") {
    ("404 Not Found", "not found".to_string())
  } else if key == GOOD_KEY || key == SLOW_KEY {
    (
      "200 OK",
      json!({"object": "list", "data": models}).to_string(),
    )
  } else {
    (
      "401 Unauthorized",
      json!({"error": {"message": "Invalid API key"}}).to_string(),
    )
  };
  let _ = write!(
    stream,
    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
     Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
    body.len()
  );
}

/// This repository's `chook` with a home of its own and no session bus
/// (so no system keyring): `chook config` as the window runs it.
struct HomeCli {
  chook: PathBuf,
  home: PathBuf,
}

impl chook_gui::glue::ChookCli for HomeCli {
  fn run(
    &self,
    args: &[String],
    stdin: Option<&str>,
  ) -> Result<String, String> {
    let mut cmd = Command::new(&self.chook);
    with_home(&mut cmd, &self.home);
    // No key from the environment: only what is logged in.
    cmd.env_remove("CHOOK_API_KEY");
    chook_gui::glue::run_command(cmd, args, stdin)
  }
}

/// No folder dialogs here.
struct NoPicker;

impl chook_gui::picker::Picker for NoPicker {
  fn pick_folder(
    &self,
    _: &str,
    _: Option<&Path>,
  ) -> chook_gui::picker::Picked<PathBuf> {
    chook_gui::picker::Picked::Cancelled
  }

  fn pick_files(&self, _: &str) -> chook_gui::picker::Picked<Vec<PathBuf>> {
    chook_gui::picker::Picked::Cancelled
  }
}

const WINDOW: Vec2 = Vec2 {
  x: 1000.0,
  y: 700.0,
};

/// Runs the app's `chook config` commands until none is on its way.
fn settle_jobs(app: &mut App, jobs: &mut chook_gui::glue::Jobs) {
  settle_seeing(app, jobs, "");
}

/// [`settle_jobs`], the window's frames with the time that passed;
/// whether `words` showed on the way.
fn settle_seeing(
  app: &mut App,
  jobs: &mut chook_gui::glue::Jobs,
  words: &str,
) -> bool {
  let deadline = Instant::now() + STEP;
  let mut seen = false;
  let mut last = Instant::now();
  loop {
    // As the window does it.
    let _ = jobs.pump(app);
    std::thread::sleep(Duration::from_millis(20));
    let now = Instant::now();
    app.frame(WINDOW, (now - last).as_secs_f32());
    last = now;
    seen |= !words.is_empty() && shown(app).contains(words);
    if jobs.idle() && app.glue.is_empty() {
      break;
    }
    assert!(Instant::now() < deadline, "chook config did not finish");
  }
  app.settle();
  app.frame(WINDOW, 0.0);
  seen
}

/// Settings › Providers & keys of an app started anew, read from
/// `chook config` with the home `home`.
fn settings_app(chook: &Path, home: &Path) -> (App, chook_gui::glue::Jobs) {
  use chook_gui::app::Section;
  let cli = HomeCli {
    chook: chook.to_path_buf(),
    home: home.to_path_buf(),
  };
  let mut jobs = chook_gui::glue::Jobs::new(
    std::sync::Arc::new(NoPicker),
    std::sync::Arc::new(cli),
    rpc::no_wake(),
  );
  let mut app = App::choose(WINDOW, Vec::new());
  app.open_settings(Section::Providers);
  settle_jobs(&mut app, &mut jobs);
  (app, jobs)
}

/// Every text of the window's tree.
fn ui_text(w: &gloomy_core::Widget, out: &mut String) {
  use gloomy_core::Widget;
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
      for c in children {
        ui_text(c, out);
      }
    }
    _ => {}
  }
}

/// Whether a button of the tree reports `action`.
fn has_button(w: &gloomy_core::Widget, action: &str) -> bool {
  use gloomy_core::Widget;
  match w {
    Widget::Button { action: a, .. } => a == action,
    Widget::Container { children, .. } => {
      children.iter().any(|c| has_button(c, action))
    }
    _ => false,
  }
}

fn shown(app: &App) -> String {
  let mut s = String::new();
  ui_text(&app.ui, &mut s);
  s
}

/// A click where the pointer reaches `action` (it must be in view).
fn click_on(app: &mut App, action: &str, clip: &mut MemoryClipboard) {
  let mut at = None;
  let mut y = 2.0;
  while at.is_none() && y < WINDOW.y {
    let mut x = 2.0;
    while x < WINDOW.x {
      let p = Vec2::new(x, y);
      if app.hit(p).as_deref() == Some(action) {
        at = Some(p);
        break;
      }
      x += 4.0;
    }
    y += 4.0;
  }
  let p =
    at.unwrap_or_else(|| panic!("{action} cannot be reached:\n{}", shown(app)));
  click_at(app, p, clip);
}

fn click_at(app: &mut App, p: Vec2, clip: &mut MemoryClipboard) {
  app.pointer_move(p);
  app.pointer_down(p, gloomy_core::Modifiers::NONE, 1000, clip);
  app.pointer_up(p);
  app.frame(WINDOW, 0.0);
}

/// A click into the text field `id` (it must be in view), then `text`
/// typed into it.
fn type_into(app: &mut App, id: &str, text: &str, clip: &mut MemoryClipboard) {
  let b =
    gloomy_core::text_area::absolute_bounds(&app.ui, &app.interaction, id)
      .unwrap_or_else(|| panic!("no field {id}:\n{}", shown(app)));
  let p = Vec2::new(b.x + b.width / 2.0, b.y + b.height / 2.0);
  assert_eq!(app.hit(p).as_deref(), Some(id), "{id} is not in view");
  click_at(app, p, clip);
  for c in text.chars() {
    app.input(&InputEvent::typed(c), clip);
  }
  app.frame(WINDOW, 0.0);
}

/// Settings › Providers & keys against the real `chook config`: a new
/// server added with its address without `/v1` and a key typed and
/// pasted, kept in a file (no keyring runs), its model chosen from the
/// list the server gave and made the default; a wrong key and an
/// address nothing answers at said at the form; and a key for the
/// Claude API, tried with its own header.
#[test]
fn providers_are_added_and_logged_in_from_the_settings() {
  use chook_gui::app::{SET_ADDED_MODEL_ID, SET_NAME_ID, SET_URL_ID};
  let chook = chook_bin();
  let server = models_server();
  let dir = scratch("providers");
  let home = dir.join("home");
  std::fs::create_dir_all(&home).unwrap();
  let config = home.join("config.toml");
  std::fs::write(
    &config,
    format!("# Mine.\n\n[providers.anthropic]\nurl = \"{server}\"\n"),
  )
  .unwrap();
  let (mut app, mut jobs) = settings_app(&chook, &home);
  let mut clip = MemoryClipboard::new();
  assert!(shown(&app).contains("No provider can answer yet"));

  // A new server: its address pasted without /v1, the key typed and
  // pasted with the Paste button.
  click_on(&mut app, "cfg-add", &mut clip);
  click_on(&mut app, "cfg-add-own", &mut clip);
  type_into(&mut app, SET_NAME_ID, "mytest", &mut clip);
  type_into(&mut app, SET_URL_ID, "", &mut clip);
  clip.set_text(&server);
  press(&mut app, "ctrl+v", &mut clip);
  click_on(&mut app, "cfg-key", &mut clip);
  for c in "sk-".chars() {
    app.input(&InputEvent::typed(c), &mut clip);
  }
  clip.set_text("good\n");
  click_on(&mut app, "cfg-key-paste", &mut clip);
  // Not the default yet: that comes once it has a model.
  click_on(&mut app, "cfg-login-default", &mut clip);
  click_on(&mut app, "cfg-login-go", &mut clip);
  settle_jobs(&mut app, &mut jobs);
  let text = shown(&app);
  assert!(text.contains("Added mytest — 12 models"), "{text}");
  let file = std::fs::read_to_string(&config).unwrap();
  assert!(file.starts_with("# Mine."), "{file}");
  assert!(
    file.contains(&format!("[providers.mytest]\nurl = \"{server}/v1\"")),
    "{file}"
  );
  let kept = std::fs::read_to_string(home.join("keys").join("mytest"));
  assert_eq!(kept.unwrap().trim(), GOOD_KEY);
  assert!(!file.contains(GOOD_KEY));
  // The list has it, with its key in a private file.
  assert!(text.contains("key in a private file"), "{text}");
  // Its model, from the list the server gave, narrowed by typing.
  type_into(&mut app, SET_ADDED_MODEL_ID, "03", &mut clip);
  click_on(&mut app, "cfg-added-model:model-03", &mut clip);
  settle_jobs(&mut app, &mut jobs);
  let file = std::fs::read_to_string(&config).unwrap();
  assert!(file.contains("model = \"model-03\""), "{file}");
  // And the default, right there.
  click_on(&mut app, "cfg-default:mytest", &mut clip);
  settle_jobs(&mut app, &mut jobs);
  let file = std::fs::read_to_string(&config).unwrap();
  assert!(file.contains("default = \"mytest\""), "{file}");
  assert_eq!(app.provider_missing(), None);
  let r = app.config.report.as_ref().unwrap();
  assert_eq!(r.selected.as_deref(), Some("mytest"));
  click_on(&mut app, "cfg-added-done", &mut clip);

  // A wrong key, then an address nothing answers at: said at the form,
  // nothing kept.
  click_on(&mut app, "cfg-add", &mut clip);
  click_on(&mut app, "cfg-add-own", &mut clip);
  type_into(&mut app, SET_NAME_ID, "other", &mut clip);
  type_into(&mut app, SET_URL_ID, &format!("{server}/v1"), &mut clip);
  click_on(&mut app, "cfg-key", &mut clip);
  for c in "sk-wrong".chars() {
    app.input(&InputEvent::typed(c), &mut clip);
  }
  click_on(&mut app, "cfg-login-go", &mut clip);
  settle_jobs(&mut app, &mut jobs);
  let text = shown(&app);
  assert!(
    text.contains("Key rejected (HTTP 401: Invalid API key)"),
    "{text}"
  );
  let closed = TcpListener::bind("127.0.0.1:0").unwrap();
  let nobody = format!("http://{}/v1", closed.local_addr().unwrap());
  drop(closed);
  if let Some(f) = app.settings_view.as_mut().and_then(|v| v.login.as_mut()) {
    f.url = nobody;
  }
  click_on(&mut app, "cfg-key", &mut clip);
  for c in GOOD_KEY.chars() {
    app.input(&InputEvent::typed(c), &mut clip);
  }
  click_on(&mut app, "cfg-login-go", &mut clip);
  settle_jobs(&mut app, &mut jobs);
  let text = shown(&app);
  assert!(text.contains("Address unreachable ("), "{text}");
  assert!(!home.join("keys").join("other").exists());
  assert!(!std::fs::read_to_string(&config).unwrap().contains("other"));
  press(&mut app, "escape", &mut clip);

  // The Claude API (its address set in the file): a new key for it,
  // from its row.
  app.scroll(Vec2::new(500.0, 400.0), -5000.0);
  app.frame(WINDOW, 0.0);
  click_on(&mut app, "cfg-edit:anthropic", &mut clip);
  click_on(&mut app, "cfg-edit-key", &mut clip);
  for c in GOOD_KEY.chars() {
    app.input(&InputEvent::typed(c), &mut clip);
  }
  press(&mut app, "enter", &mut clip);
  settle_jobs(&mut app, &mut jobs);
  let text = shown(&app);
  assert!(
    text.contains("Logged in to anthropic — 12 models"),
    "{text}"
  );
  assert!(home.join("keys").join("anthropic").exists());
  let _ = std::fs::remove_dir_all(&dir);
}

/// Providers managed in Settings against the real `chook config`: one
/// added (its key answered slowly, as by a gateway that was asleep: the
/// form says it still waits) stays after the app starts anew, since the
/// app reads the file its child commands write; its address changed
/// touches only that line; its key tried from its row; removed with its
/// key.
#[test]
fn providers_stay_and_are_changed_tried_and_removed_in_the_settings() {
  use chook_gui::app::{SET_EDIT_URL_ID, SET_NAME_ID, SET_URL_ID};
  let chook = chook_bin();
  let server = models_server();
  let dir = scratch("manage");
  let home = dir.join("home");
  std::fs::create_dir_all(&home).unwrap();
  let config = home.join("config.toml");
  std::fs::write(&config, "# Mine.\n").unwrap();
  let (mut app, mut jobs) = settings_app(&chook, &home);
  let mut clip = MemoryClipboard::new();
  click_on(&mut app, "cfg-add", &mut clip);
  click_on(&mut app, "cfg-add-own", &mut clip);
  type_into(&mut app, SET_NAME_ID, "gateway", &mut clip);
  type_into(&mut app, SET_URL_ID, &format!("{server}/v1/"), &mut clip);
  click_on(&mut app, "cfg-key", &mut clip);
  clip.set_text(&format!("  {SLOW_KEY}\n"));
  click_on(&mut app, "cfg-key-paste", &mut clip);
  type_into(&mut app, "settings-login-model", "model-01", &mut clip);
  click_on(&mut app, "cfg-login-go", &mut clip);
  let note = "Still waiting for the server";
  let saw = settle_seeing(&mut app, &mut jobs, note);
  assert!(saw, "no note while the server took its time");
  let text = shown(&app);
  assert!(text.contains("Added gateway — 12 models"), "{text}");
  // Started anew: still there, as the file says.
  drop((app, jobs));
  let (mut app, mut jobs) = settings_app(&chook, &home);
  let r = app.config.report.as_ref().unwrap();
  let gw = r.providers.iter().find(|p| p.name == "gateway").unwrap();
  assert_eq!(gw.url, format!("{server}/v1"));
  assert_eq!(gw.model.as_deref(), Some("model-01"));
  assert!(gw.key.available && gw.default, "{gw:?}");
  assert!(shown(&app).contains("key in a private file"));
  // Its address changed, a request's path pasted with it: that line
  // only, without the path.
  let before = std::fs::read_to_string(&config).unwrap();
  click_on(&mut app, "cfg-edit:gateway", &mut clip);
  type_into(&mut app, SET_EDIT_URL_ID, "", &mut clip);
  press(&mut app, "ctrl+a", &mut clip);
  let moved = server.replace("127.0.0.1", "localhost");
  for c in format!("{moved}/v1/chat/completions").chars() {
    app.input(&InputEvent::typed(c), &mut clip);
  }
  click_on(&mut app, "cfg-edit-save", &mut clip);
  settle_jobs(&mut app, &mut jobs);
  let after = std::fs::read_to_string(&config).unwrap();
  assert_eq!(
    after,
    before.replace(
      &format!("url = \"{server}/v1\""),
      &format!("url = \"{moved}/v1\"")
    )
  );
  // Its key tried from its row: its status, the models to chat with.
  click_on(&mut app, "cfg-check:gateway", &mut clip);
  assert!(settle_seeing(&mut app, &mut jobs, note));
  let text = shown(&app);
  assert!(text.contains("works · 12 models"), "{text}");
  click_on(&mut app, "cfg-edit:gateway", &mut clip);
  let text = shown(&app);
  assert!(!text.contains("text-embedding-3"), "{text}");
  click_on(&mut app, "cfg-edit-model:model-00", &mut clip);
  click_on(&mut app, "cfg-edit-save", &mut clip);
  settle_jobs(&mut app, &mut jobs);
  let file = std::fs::read_to_string(&config).unwrap();
  assert!(file.contains("model = \"model-00\""), "{file}");
  // Removed, after asking: the section, the default, the key file,
  // and its row.
  click_on(&mut app, "cfg-remove:gateway", &mut clip);
  click_on(&mut app, "cfg-remove-yes:gateway", &mut clip);
  settle_jobs(&mut app, &mut jobs);
  assert!(!has_button(&app.ui, "cfg-edit:gateway"), "{}", shown(&app));
  assert!(shown(&app).contains("gateway is removed from your config file"));
  let file = std::fs::read_to_string(&config).unwrap();
  assert!(!file.contains("gateway"), "{file}");
  assert!(file.starts_with("# Mine."), "{file}");
  assert!(!home.join("keys").join("gateway").exists());
  let r = app.config.report.as_ref().unwrap();
  assert!(r.providers.iter().all(|p| p.name != "gateway"));
  let _ = std::fs::remove_dir_all(&dir);
}

/// A provider named with capital letters, against the real `chook
/// config`: added with its key (kept in a file of its own, apart from
/// one named the same in lowercase), its model changed, removed with
/// its key.
#[test]
fn a_provider_named_with_capitals_is_added_changed_and_removed() {
  use chook_gui::app::{SET_NAME_ID, SET_URL_ID};
  let chook = chook_bin();
  let server = models_server();
  let dir = scratch("capitals");
  let home = dir.join("home");
  std::fs::create_dir_all(&home).unwrap();
  let config = home.join("config.toml");
  std::fs::write(&config, "# Mine.\n").unwrap();
  let (mut app, mut jobs) = settings_app(&chook, &home);
  let mut clip = MemoryClipboard::new();
  click_on(&mut app, "cfg-add", &mut clip);
  click_on(&mut app, "cfg-add-own", &mut clip);
  type_into(&mut app, SET_NAME_ID, "OpenAI-Test", &mut clip);
  type_into(&mut app, SET_URL_ID, &format!("{server}/v1"), &mut clip);
  click_on(&mut app, "cfg-key", &mut clip);
  for c in GOOD_KEY.chars() {
    app.input(&InputEvent::typed(c), &mut clip);
  }
  type_into(&mut app, "settings-login-model", "model-01", &mut clip);
  click_on(&mut app, "cfg-login-go", &mut clip);
  settle_jobs(&mut app, &mut jobs);
  let text = shown(&app);
  assert!(text.contains("Added OpenAI-Test — 12 models"), "{text}");
  let file = std::fs::read_to_string(&config).unwrap();
  assert!(file.contains("[providers.OpenAI-Test]"), "{file}");
  let keys = home.join("keys");
  let kept = std::fs::read_to_string(keys.join("+open+a+i-+test"));
  assert_eq!(kept.unwrap().trim(), GOOD_KEY);
  assert!(text.contains("key in a private file"), "{text}");
  click_on(&mut app, "cfg-added-done", &mut clip);
  // Its model changed from its row.
  click_on(&mut app, "cfg-edit:OpenAI-Test", &mut clip);
  click_on(&mut app, "cfg-edit-model:model-00", &mut clip);
  click_on(&mut app, "cfg-edit-save", &mut clip);
  settle_jobs(&mut app, &mut jobs);
  let file = std::fs::read_to_string(&config).unwrap();
  assert!(file.contains("model = \"model-00\""), "{file}");
  // Removed, with its key.
  click_on(&mut app, "cfg-remove:OpenAI-Test", &mut clip);
  click_on(&mut app, "cfg-remove-yes:OpenAI-Test", &mut clip);
  settle_jobs(&mut app, &mut jobs);
  let file = std::fs::read_to_string(&config).unwrap();
  assert!(!file.contains("OpenAI-Test"), "{file}");
  assert!(!keys.join("+open+a+i-+test").exists());
  let _ = std::fs::remove_dir_all(&dir);
}

/// What chook 0.2.7 and earlier did when the default provider had no
/// model: one line on stderr, exit code 1, before `initialize`.
fn chook_of_0_2_7() -> Command {
  let said = "error: provider `test` has no default model; pass -m (see \
              `chook -l`)";
  #[cfg(windows)]
  {
    use std::os::windows::process::CommandExt;
    let mut cmd = Command::new("cmd");
    cmd.raw_arg(format!("/C echo {said} 1>&2 & exit 1"));
    cmd
  }
  #[cfg(not(windows))]
  {
    let mut cmd = Command::new("sh");
    cmd.args(["-c", &format!("echo '{said}' >&2; exit 1")]);
    cmd
  }
}

/// A colleague made a provider the default in Settings without a model,
/// and chook did not start any more ("chook did not start … has no
/// default model; pass -m"): the start screen offers the provider's
/// models, read by the real `chook config models`; "Use and remember"
/// writes the model with the real `chook config set`, and the real
/// `chook serve` then starts with it.
#[test]
fn a_start_without_a_model_is_fixed_on_the_start_screen() {
  let chook = chook_bin();
  let server = models_server();
  let dir = scratch("no-model");
  let project = dir.join("project");
  let home = dir.join("home");
  std::fs::create_dir_all(&home).unwrap();
  let config = home.join("config.toml");
  std::fs::write(
    &config,
    format!(
      "default = \"test\"\n\n[providers.test]\nurl = \"{server}/v1\"\nkey \
       = \"{GOOD_KEY}\"\n"
    ),
  )
  .unwrap();
  let cli = HomeCli {
    chook: chook.clone(),
    home: home.clone(),
  };
  let mut jobs = chook_gui::glue::Jobs::new(
    std::sync::Arc::new(NoPicker),
    std::sync::Arc::new(cli),
    rpc::no_wake(),
  );
  let mut starts = 0;
  let mut spawn = |launch: &Launch| {
    starts += 1;
    let mut cmd = if starts == 1 {
      chook_of_0_2_7()
    } else {
      let mut cmd = Command::new(&chook);
      cmd.args(["serve", "--stdio"]).args(&launch.args);
      with_home(&mut cmd, &home);
      // Only the key of the config file.
      cmd.env_remove("CHOOK_API_KEY");
      cmd
    };
    cmd.current_dir(&launch.dir);
    for (k, v) in &launch.env {
      cmd.env(k, v);
    }
    Connection::spawn_command(cmd, rpc::no_wake()).map_err(|e| e.to_string())
  };
  let mut no_projects = |_: &[String]| Err("no projects here".to_string());
  let mut hub = Hub::new();
  let mut clip = MemoryClipboard::new();
  let mut app = App::choose(WINDOW, Vec::new());
  app.open_request = Some(Launch::folder(&project));
  let mut run = |app: &mut App, what: &str, done: &dyn Fn(&App) -> bool| {
    let deadline = Instant::now() + STEP;
    loop {
      hub.exchange(app, &mut spawn, &mut no_projects);
      let _ = jobs.pump(app);
      app.frame(WINDOW, 0.016);
      if done(app) {
        return;
      }
      assert!(Instant::now() < deadline, "timed out waiting for {what}");
      thread::sleep(Duration::from_millis(20));
    }
  };
  run(&mut app, "the models to choose from", &|a| {
    a.model.down() && has_button(&a.ui, "fix-model:model-03")
  });
  let text = shown(&app);
  assert!(text.contains("chook did not start"), "{text}");
  assert!(text.contains("test has no default model"), "{text}");
  assert!(!has_button(&app.ui, "fix-model:text-embedding-3"), "{text}");
  assert!(has_button(&app.ui, "reopen"));
  assert!(has_button(&app.ui, "fix-settings"));
  click_on(&mut app, "fix-model:model-03", &mut clip);
  click_on(&mut app, "fix-use", &mut clip);
  run(&mut app, "chook started again", &|a| a.model.ready());
  let file = std::fs::read_to_string(&config).unwrap();
  assert!(file.contains("model = \"model-03\""), "{file}");
  assert_eq!(app.model.current_model(), Some("model-03"));
  assert_eq!(app.start_problem(), None);
  hub.shutdown(&mut app, Duration::from_secs(10));
  assert_eq!(starts, 2);
  let _ = std::fs::remove_dir_all(&dir);
}
