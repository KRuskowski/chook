//! chook starts with the provider and model the user chose last, and a
//! conversation goes on with the provider and model it was saved with,
//! against a scripted gateway that serves several providers on one port
//! (`/<provider>/v1/...`), each with a list of models that a test can
//! change or delay:
//!
//! - a model picked with `provider/set` or `model/set` is what the next
//!   `chook serve` and `chook "question"` start with; `-m`, `-p` and a
//!   project's `model` win over it, and are not kept themselves;
//! - a provider taken out of the settings, or a model its provider no
//!   longer lists, gives way to the settings with a note;
//! - a switch of the provider by a restart is saved with the
//!   conversation, and continuing it (`--continue`, `session/resume`)
//!   brings that provider and model back; a conversation that an older
//!   chook saved with the wrong provider goes on with the provider that
//!   offers its model;
//! - `initialize` reports the remembered model at once, also while the
//!   provider's list is still on its way.

mod common;

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use common::Server;
use serde_json::{Value, json};

/// The chat requests the gateway got: the provider (first part of the
/// path) and the model.
type Log = Arc<Mutex<Vec<(String, String)>>>;

/// Each provider's model list, and how long it takes to send it.
type Lists = Arc<Mutex<HashMap<String, (Vec<String>, Duration)>>>;

struct Gateway {
  base: String,
  log: Log,
  lists: Lists,
}

impl Gateway {
  fn start() -> Gateway {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let log: Log = Arc::default();
    let lists: Lists = Arc::default();
    let (seen, known) = (Arc::clone(&log), Arc::clone(&lists));
    std::thread::spawn(move || {
      for stream in listener.incoming().flatten() {
        let (seen, known) = (Arc::clone(&seen), Arc::clone(&known));
        std::thread::spawn(move || serve(stream, &seen, &known));
      }
    });
    Gateway { base, log, lists }
  }

  fn list(&self, provider: &str, models: &[&str]) {
    self.slow_list(provider, models, Duration::ZERO);
  }

  fn slow_list(&self, provider: &str, models: &[&str], delay: Duration) {
    let models = models.iter().map(|m| m.to_string()).collect();
    self
      .lists
      .lock()
      .unwrap()
      .insert(provider.to_string(), (models, delay));
  }

  /// The provider and model of the last chat request.
  fn last(&self) -> (String, String) {
    self.log.lock().unwrap().last().cloned().expect("a request")
  }

  /// A config section for `name`.
  fn section(&self, name: &str, model: Option<&str>) -> String {
    let model = model
      .map(|m| format!("model = \"{m}\"\n"))
      .unwrap_or_default();
    format!(
      "\n[providers.{name}]\nurl = \"{}/{name}/v1\"\nkey = \"sk-{name}\"\n\
       {model}",
      self.base
    )
  }
}

fn serve(
  mut stream: std::net::TcpStream,
  log: &Mutex<Vec<(String, String)>>,
  lists: &Mutex<HashMap<String, (Vec<String>, Duration)>>,
) {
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
  let path = first.split_whitespace().nth(1).unwrap_or("");
  let provider = path.trim_start_matches('/').split('/').next().unwrap_or("");
  if first.starts_with("GET") {
    let (models, delay) = lists
      .lock()
      .unwrap()
      .get(provider)
      .cloned()
      .unwrap_or_default();
    std::thread::sleep(delay);
    let data: Vec<Value> = models.iter().map(|m| json!({"id": m})).collect();
    let body = json!({"object": "list", "data": data}).to_string();
    let _ = write!(
      stream,
      "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
       Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
      body.len()
    );
    return;
  }
  let req: Value = serde_json::from_slice(&body).unwrap_or_default();
  let model = req["model"].as_str().unwrap_or("").to_string();
  log
    .lock()
    .unwrap()
    .push((provider.to_string(), model.clone()));
  let _ = write!(
    stream,
    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
     Connection: close\r\n\r\n"
  );
  let chunk = json!({"choices": [{"index": 0,
                     "delta": {"content": format!("{provider} {model}")}}]});
  let _ = write!(stream, "data: {chunk}\n\n");
  let _ = write!(
    stream,
    "data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":3,\
     \"completion_tokens\":4}}}}\n\ndata: [DONE]\n\n"
  );
}

/// A throw-away home with a project folder.
fn world() -> (tempfile::TempDir, PathBuf) {
  let home = tempfile::tempdir().unwrap();
  let project = home.path().join("app");
  std::fs::create_dir_all(&project).unwrap();
  (home, project)
}

fn write_config(home: &Path, text: &str) {
  std::fs::write(home.join("config.toml"), text).unwrap();
}

/// `default = "one"` with `one` (model m1) and `two` (model m2).
fn two_providers(gw: &Gateway) -> String {
  gw.list("one", &["m1", "m2"]);
  gw.list("two", &["m2", "mf"]);
  format!(
    "default = \"one\"\n{}{}",
    gw.section("one", Some("m1")),
    gw.section("two", Some("m2"))
  )
}

fn launch(home: &Path, project: &Path, args: &[&str]) -> (Server, Value) {
  Server::launch_args(home, project, args, &[], json!({}))
}

/// The provider and model a `chook serve ARGS` starts with.
fn starts_with(home: &Path, project: &Path, args: &[&str]) -> (String, String) {
  let (server, init) = launch(home, project, args);
  drop(server);
  provider_model(&init["status"])
}

fn provider_model(status: &Value) -> (String, String) {
  (
    status["provider"].as_str().unwrap_or("").to_string(),
    status["model"].as_str().unwrap_or("").to_string(),
  )
}

fn pm(p: &str, m: &str) -> (String, String) {
  (p.to_string(), m.to_string())
}

/// Reads events until one of type `kind` for which `done` holds; returns
/// all read on the way, that one last.
fn events_until(
  server: &Server,
  kind: &str,
  done: impl Fn(&Value) -> bool,
) -> Vec<Value> {
  let deadline = Instant::now() + Duration::from_secs(120);
  let mut events = Vec::new();
  while Instant::now() < deadline {
    let Some(msg) = server.next_within(Duration::from_secs(1)) else {
      continue;
    };
    if msg["method"] != "event" {
      continue;
    }
    let event = msg["params"].clone();
    let found = event["type"] == kind && done(&event);
    events.push(event);
    if found {
      return events;
    }
  }
  panic!("no {kind} event: {events:?}");
}

fn notices(events: &[Value]) -> String {
  common::of(events, "notice")
    .iter()
    .map(|n| n["text"].as_str().unwrap_or("").to_string())
    .collect::<Vec<_>>()
    .join("\n")
}

/// `chook ARGS` (a question on the command line) in the same home.
fn ask(home: &Path, project: &Path, args: &[&str]) -> String {
  let mut cmd = Command::new(env!("CARGO_BIN_EXE_chook"));
  cmd
    .args(args)
    .env_clear()
    .env("CHOOK_NO_MODEL_DOWNLOAD", "1")
    .current_dir(project)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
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
    .env("CHOOK_DATA_DIR", home.join("data"))
    .env("CHOOK_CONFIG", home.join("config.toml"));
  let out = cmd.output().expect("run chook");
  let text = String::from_utf8_lossy(&out.stdout).to_string();
  assert!(
    out.status.success(),
    "{text}{}",
    String::from_utf8_lossy(&out.stderr)
  );
  text
}

/// The saved conversation `id` as JSON once it has `messages` (it is
/// written in the background).
fn saved(home: &Path, id: &str, messages: usize) -> Value {
  let path = home.join("data/conversations").join(format!("{id}.json"));
  let deadline = Instant::now() + Duration::from_secs(60);
  loop {
    let conv: Value = std::fs::read_to_string(&path)
      .ok()
      .and_then(|t| serde_json::from_str(&t).ok())
      .unwrap_or_default();
    let n = conv["messages"].as_array().map_or(0, Vec::len);
    if n >= messages || Instant::now() > deadline {
      return conv;
    }
    std::thread::sleep(Duration::from_millis(100));
  }
}

fn choice_file(home: &Path) -> Value {
  let path = home.join("data/choice.json");
  std::fs::read_to_string(path)
    .ok()
    .and_then(|t| serde_json::from_str(&t).ok())
    .unwrap_or_default()
}

#[test]
fn a_new_session_starts_with_the_provider_and_model_chosen_last() {
  let (home, project) = world();
  let gw = Gateway::start();
  write_config(home.path(), &two_providers(&gw));
  let (mut server, init) = launch(home.path(), &project, &[]);
  assert_eq!(provider_model(&init["status"]), pm("one", "m1"), "{init}");
  server.ok("provider/set", json!({"provider": "two", "model": "mf"}));
  drop(server);

  // The next session starts with it, and asks with it.
  let (mut server, init) = launch(home.path(), &project, &[]);
  assert_eq!(provider_model(&init["status"]), pm("two", "mf"), "{init}");
  server.turn(json!({"text": "hello"}));
  assert_eq!(gw.last(), pm("two", "mf"));
  // Another model of the same provider, at an effort level.
  server.ok("model/set", json!({"model": "m2", "effort": "low"}));
  drop(server);
  assert_eq!(starts_with(home.path(), &project, &[]), pm("two", "m2"));
  let choice = choice_file(home.path());
  assert_eq!(choice["provider"], "two", "{choice}");
  assert_eq!(choice["models"]["two"]["model"], "m2", "{choice}");

  // A question on the command line too.
  let answer = ask(home.path(), &project, &["hi"]);
  assert!(answer.contains("two m2"), "{answer}");
  assert_eq!(gw.last(), pm("two", "m2"));

  // `chook config show` says what new sessions start with.
  let shown = ask(home.path(), &project, &["config", "show", "--json"]);
  let report: Value = serde_json::from_str(&shown).unwrap();
  common::fits("config-report.json", &report);
  assert_eq!(
    report["last_choice"],
    json!({"provider": "two", "model": "m2"}),
    "{report}"
  );
}

#[test]
fn the_command_line_and_a_project_win_over_the_choice() {
  let (home, project) = world();
  let gw = Gateway::start();
  write_config(home.path(), &two_providers(&gw));
  let (mut server, _) = launch(home.path(), &project, &[]);
  server.ok("provider/set", json!({"provider": "two", "model": "mf"}));
  drop(server);

  // `-m`: the provider chosen last with that model.
  let (h, p) = (home.path(), project.as_path());
  assert_eq!(starts_with(h, p, &["-m", "m2"]), pm("two", "m2"));
  // `-p`: that provider with its own model.
  assert_eq!(starts_with(h, p, &["-p", "one"]), pm("one", "m1"));
  // A project's model.
  let projects = h.join("projects");
  std::fs::create_dir_all(&projects).unwrap();
  let folder = project.to_string_lossy().replace('\\', "/");
  std::fs::write(
    projects.join("proj.toml"),
    format!("model = \"m1\"\nfolders = [{{ path = \"{folder}\" }}]\n"),
  )
  .unwrap();
  assert_eq!(starts_with(h, p, &["-P", "proj"]), pm("two", "m1"));
  // On the command line.
  let answer = ask(h, p, &["-m", "m2", "hi"]);
  assert!(answer.contains("two m2"), "{answer}");
  let answer = ask(h, p, &["-p", "one", "hi"]);
  assert!(answer.contains("one m1"), "{answer}");
  // None of them is kept.
  assert_eq!(starts_with(h, p, &[]), pm("two", "mf"));
}

#[test]
fn a_provider_gone_from_the_settings_gives_way_with_a_note() {
  let (home, project) = world();
  let gw = Gateway::start();
  write_config(home.path(), &two_providers(&gw));
  let (mut server, _) = launch(home.path(), &project, &[]);
  server.ok("provider/set", json!({"provider": "two", "model": "mf"}));
  drop(server);
  // `two` taken out of the settings.
  write_config(
    home.path(),
    &format!("default = \"one\"\n{}", gw.section("one", Some("m1"))),
  );
  let (server, init) = launch(home.path(), &project, &[]);
  assert_eq!(provider_model(&init["status"]), pm("one", "m1"), "{init}");
  let events = events_until(&server, "session_started", |_| true);
  let notes = events.last().unwrap()["notes"].to_string();
  assert!(
    notes.contains("two, the provider you chose last, is not in your settings"),
    "{notes}"
  );
}

#[test]
fn a_model_no_longer_listed_gives_way_to_the_providers_own_with_a_note() {
  let (home, project) = world();
  let gw = Gateway::start();
  write_config(home.path(), &two_providers(&gw));
  let (mut server, _) = launch(home.path(), &project, &[]);
  server.ok("provider/set", json!({"provider": "two", "model": "mf"}));
  drop(server);
  // The next start finds it in the list and notes that.
  let (server, init) = launch(home.path(), &project, &[]);
  assert_eq!(provider_model(&init["status"]), pm("two", "mf"), "{init}");
  let deadline = Instant::now() + Duration::from_secs(60);
  while choice_file(home.path())["models"]["two"]["listed"] != true {
    assert!(Instant::now() < deadline, "{}", choice_file(home.path()));
    std::thread::sleep(Duration::from_millis(200));
  }
  drop(server);

  // Then the provider drops it: its own model takes over.
  gw.list("two", &["m2"]);
  let (server, init) = launch(home.path(), &project, &[]);
  assert_eq!(provider_model(&init["status"]), pm("two", "mf"), "{init}");
  let events = events_until(&server, "status_changed", |e| e["model"] == "m2");
  let said = notices(&events);
  assert!(
    said.contains("mf, the model you chose last, is not offered by two"),
    "{said}"
  );
  assert!(said.contains("now using m2"), "{said}");
}

#[test]
fn a_provider_switch_by_a_restart_is_saved_and_brought_back() {
  let (home, project) = world();
  let gw = Gateway::start();
  write_config(home.path(), &two_providers(&gw));
  let (mut server, _) = launch(home.path(), &project, &[]);
  server.turn(json!({"text": "hello"}));
  let id = server.ok("status", json!({}))["conversation"]
    .as_str()
    .expect("saved")
    .to_string();
  drop(server);

  // The engine switched the provider by a restart (`provider/set` out of
  // the sandbox's reach): the conversation goes on with two and m2.
  let restart = json!({"resume": id, "provider": "two", "model": "m2"});
  let (mut server, init) = Server::launch_args(
    home.path(),
    &project,
    &[],
    &[("CHOOK_RESTART", &restart.to_string())],
    json!({}),
  );
  assert_eq!(provider_model(&init["status"]), pm("two", "m2"), "{init}");
  server.turn(json!({"text": "and now?"}));
  assert_eq!(gw.last(), pm("two", "m2"));
  let conv = saved(home.path(), &id, 4);
  assert_eq!(conv["provider"], "two", "{}", conv["provider"]);
  assert_eq!(conv["model"], "m2");
  drop(server);

  // Continued: with its provider and model, not the default's.
  let (mut server, init) = launch(home.path(), &project, &["--continue"]);
  assert_eq!(provider_model(&init["status"]), pm("two", "m2"), "{init}");
  server.turn(json!({"text": "third"}));
  assert_eq!(gw.last(), pm("two", "m2"));
  drop(server);
  assert_eq!(
    starts_with(home.path(), &project, &["--resume", &id]),
    pm("two", "m2")
  );

  // Resumed in a session of the default provider.
  let (mut server, init) = launch(home.path(), &project, &[]);
  assert_eq!(provider_model(&init["status"]), pm("one", "m1"), "{init}");
  server.ok("session/resume", json!({"id": id}));
  let status = server.ok("status", json!({}));
  assert_eq!(provider_model(&status), pm("two", "m2"), "{status}");
  server.turn(json!({"text": "fourth"}));
  assert_eq!(gw.last(), pm("two", "m2"));
}

#[test]
fn a_conversation_saved_with_the_wrong_provider_goes_where_its_model_is() {
  let (home, project) = world();
  let gw = Gateway::start();
  // Like a gateway without a default model next to a provider of its
  // own: `gw` offers argon, `ant` only claude.
  gw.list("gw", &["argon", "gem"]);
  gw.list("ant", &["claude"]);
  write_config(
    home.path(),
    &format!(
      "default = \"gw\"\n{}{}",
      gw.section("gw", None),
      gw.section("ant", Some("claude"))
    ),
  );
  let (mut server, _) = launch(home.path(), &project, &["-m", "argon"]);
  server.turn(json!({"text": "hello"}));
  let id = server.ok("status", json!({}))["conversation"]
    .as_str()
    .expect("saved")
    .to_string();
  drop(server);
  // As chook 0.2.9 saved it after a switch: provider ant, model argon.
  for path in [
    home
      .path()
      .join("data/conversations")
      .join(format!("{id}.json")),
    home.path().join("data/last.json"),
  ] {
    let mut conv: Value =
      serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    conv["provider"] = json!("ant");
    std::fs::write(&path, conv.to_string()).unwrap();
  }

  let (mut server, init) = launch(home.path(), &project, &["--continue"]);
  assert_eq!(
    provider_model(&init["status"]),
    pm("ant", "argon"),
    "{init}"
  );
  // ant does not list argon; gw, the default, does: it goes on there.
  let events =
    events_until(&server, "status_changed", |e| e["provider"] == "gw");
  let said = notices(&events);
  assert!(
    said.contains("argon, this conversation's model, is not offered by ant")
      && said.contains("via gw"),
    "{said}"
  );
  let status = server.ok("status", json!({}));
  assert_eq!(provider_model(&status), pm("gw", "argon"), "{status}");
  server.turn(json!({"text": "and now?"}));
  assert_eq!(gw.last(), pm("gw", "argon"));
  assert_eq!(saved(home.path(), &id, 4)["provider"], "gw");
}

#[test]
fn initialize_reports_the_remembered_model_while_the_list_is_on_its_way() {
  let (home, project) = world();
  let gw = Gateway::start();
  write_config(home.path(), &two_providers(&gw));
  let (mut server, _) = launch(home.path(), &project, &[]);
  server.ok("provider/set", json!({"provider": "two", "model": "mf"}));
  drop(server);
  // two wakes up slowly.
  gw.slow_list("two", &["m2", "mf"], Duration::from_secs(20));
  let (server, init) = launch(home.path(), &project, &[]);
  assert!(
    server.init_took < Duration::from_secs(10),
    "{:?}",
    server.init_took
  );
  assert_eq!(provider_model(&init["status"]), pm("two", "mf"), "{init}");
  assert_eq!(init["models_pending"], true, "{init}");
}
