//! The providers of the settings outside Settings, with a scripted
//! `chook` (no chook program) and scripted engine lines: a settings file
//! like a user's with a dozen providers (one added with its key in a
//! private file on the same gateway as the default, one without a key,
//! one whose key comes from a command) shows each provider in the model
//! popover, on the start screen and in Settings; picking a model of
//! another provider switches the running session; a provider added or
//! removed in Settings while a session runs shows in (or leaves) the
//! popover, and the session reads its provider again.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::*;
use crate::glue::{ChookCli, Jobs};
use crate::picker::{Picked, Picker};
use serde_json::{Value, json};

fn line(v: Value) -> Incoming {
  Incoming::Line(v.to_string())
}

fn event(v: Value) -> Incoming {
  line(json!({"jsonrpc": "2.0", "method": "event", "params": v}))
}

fn size() -> Vec2 {
  Vec2::new(1100.0, 900.0)
}

struct NoPicker;

impl Picker for NoPicker {
  fn pick_folder(&self, _: &str, _: Option<&Path>) -> Picked<PathBuf> {
    Picked::Cancelled
  }

  fn pick_files(&self, _: &str) -> Picked<Vec<PathBuf>> {
    Picked::Cancelled
  }
}

/// A `chook` answering `config show` with `report` and `config models
/// NAME` from `models` (a provider without an entry: unreachable).
#[derive(Default)]
struct ScriptedCli {
  report: Mutex<Value>,
  models: Mutex<HashMap<String, Vec<&'static str>>>,
  calls: Mutex<Vec<Vec<String>>>,
}

impl ChookCli for ScriptedCli {
  fn run(&self, args: &[String], _: Option<&str>) -> Result<String, String> {
    self.calls.lock().unwrap().push(args.to_vec());
    match args.get(1).map(String::as_str) {
      Some("show") => Ok(self.report.lock().unwrap().to_string()),
      Some("models") => {
        let name = &args[2];
        let report = match self.models.lock().unwrap().get(name) {
          Some(ids) => json!({
            "provider": name, "ok": true, "listed": true,
            "models": ids.iter().map(|id| json!({"id": id, "levels": []}))
              .collect::<Vec<_>>()}),
          None => json!({
            "provider": name, "ok": false,
            "problem": {"kind": "unreachable",
                        "detail": "no answer within 20 s"}}),
        };
        Ok(report.to_string())
      }
      _ => Ok(String::new()),
    }
  }
}

impl ScriptedCli {
  /// The providers `config models` was asked about, in order.
  fn asked(&self) -> Vec<String> {
    self
      .calls
      .lock()
      .unwrap()
      .iter()
      .filter(|a| a.get(1).map(String::as_str) == Some("models"))
      .map(|a| a[2].clone())
      .collect()
  }
}

struct Rig {
  cli: Arc<ScriptedCli>,
  jobs: Jobs,
}

impl Rig {
  fn new(report: Value) -> Rig {
    let cli = Arc::new(ScriptedCli::default());
    *cli.report.lock().unwrap() = report;
    cli.models.lock().unwrap().extend([
      ("office".to_string(), vec!["gemini", "gpt-oss"]),
      ("a2".to_string(), vec!["gemini", "llama"]),
      ("anthropic".to_string(), vec!["claude-opus"]),
    ]);
    let jobs =
      Jobs::new(Arc::new(NoPicker), cli.clone(), crate::rpc::no_wake());
    Rig { cli, jobs }
  }

  /// Starts what the app asked for and hands back what finished, until
  /// nothing more comes.
  fn run(&mut self, app: &mut App) {
    loop {
      self.jobs.start(app);
      if !self.jobs.wait(app, Duration::from_millis(400)) {
        break;
      }
    }
    app.frame(size(), 0.0);
  }

  fn set_report(&self, report: Value) {
    *self.cli.report.lock().unwrap() = report;
  }
}

fn key(available: bool, kind: &str, source: &str) -> Value {
  json!({"needed": true, "available": available, "kind": kind,
         "source": source,
         "note": if available { Value::Null } else { json!("not set") }})
}

fn gateway() -> &'static str {
  "https://gateway.example.org/v1"
}

/// A settings report like a user's: the default `office` and `a2` on the
/// same gateway (a2's key in a private file), `a1` without key or
/// model, `anthropic` with a key command, and the built-in providers
/// without keys.
fn user_like(with_a2: bool) -> Value {
  let mut providers = vec![
    json!({"name": "office", "url": gateway(), "protocol": "openai",
           "configured": true, "default": true, "model": "gemini",
           "key": key(true, "stored-file", "stored (file)")}),
    json!({"name": "a1", "url": "https://other.example.org/v1",
           "protocol": "openai", "configured": true,
           "key": key(false, "none", "none")}),
    json!({"name": "anthropic", "url": "https://api.anthropic.com",
           "protocol": "anthropic", "builtin": true, "configured": true,
           "model": "claude-opus",
           "key": key(true, "command", "ant auth print-credentials")}),
  ];
  if with_a2 {
    providers.push(
      json!({"name": "a2", "url": gateway(), "protocol": "openai",
             "configured": true, "model": "gemini",
             "key": key(true, "stored-file", "stored (file)")}),
    );
  }
  for name in [
    "openai",
    "gemini",
    "mistral",
    "deepseek",
    "groq",
    "xai",
    "openrouter",
    "together",
  ] {
    providers.push(json!({
      "name": name, "url": format!("https://{name}.example.com/v1"),
      "protocol": "openai", "builtin": true, "model": "x",
      "key": key(false, "none", "$KEY")}));
  }
  json!({
    "file": "/home/me/.config/chook/config.toml", "exists": true,
    "selected": "office",
    "providers": providers,
    "settings": []
  })
}

/// A session of provider `office` with its models, ready.
fn ready(app_dir: &Path) -> App {
  let mut app = App::session(size(), app_dir);
  app.outbox();
  app.pump([
    line(json!({"jsonrpc": "2.0", "id": 1, "result": {
      "protocol_version": 1, "server_version": "0.2.5",
      "capabilities": {"approvals": true, "helpers": false,
                       "reasoning": false},
      "models": [{"id": "gemini", "levels": ["low", "high"],
                  "current": true},
                 {"id": "gpt-oss", "levels": [], "current": false}],
      "status": {"model": "gemini", "provider": "office", "mode": "ask",
                 "tools": true, "busy": false, "helpers": [],
                 "folders": [{"name": "p", "path": app_dir,
                              "writable": true}]},
      "sandbox": {"root": app_dir, "locked": true, "lock": "Landlock",
                  "helpers": false}}})),
    event(json!({"type": "session_started", "resumed": false,
                 "messages": 0})),
  ]);
  app.outbox();
  app.frame(size(), 0.0);
  app
}

/// Whether a button of the tree reports `action`.
fn has_action(w: &Widget, action: &str) -> bool {
  match w {
    Widget::Button { action: a, .. } => a == action,
    Widget::Container { children, .. } => {
      children.iter().any(|c| has_action(c, action))
    }
    _ => false,
  }
}

/// `text` without the markup of rich labels (`<b>`, `<color=..>`).
fn plain(text: &str) -> String {
  let mut out = String::new();
  let mut tag = false;
  for c in text.chars() {
    match c {
      '<' => tag = true,
      '>' if tag => tag = false,
      _ if !tag => out.push(c),
      _ => {}
    }
  }
  out
}

/// The text of every label and button of the tree.
fn texts(w: &Widget, out: &mut String) {
  match w {
    Widget::Label { text, .. } | Widget::Button { text, .. } => {
      out.push_str(&plain(text));
      out.push('\n');
    }
    Widget::Markdown { source, .. } => {
      out.push_str(source);
      out.push('\n');
    }
    Widget::Container { children, .. } => {
      for c in children {
        texts(c, out);
      }
    }
    _ => {}
  }
}

fn overlay_text(app: &App) -> String {
  let mut s = String::new();
  if let Some(o) = &app.overlay {
    texts(o, &mut s);
  }
  s
}

fn overlay_has(app: &App, action: &str) -> bool {
  app.overlay.as_ref().is_some_and(|o| has_action(o, action))
}

/// The `pick:N` action of the popover's line that shows `model` under
/// `provider`'s heading.
fn pick_of(app: &App, provider: &str, model: &str) -> Option<String> {
  let mut lines = Vec::new();
  fn walk(w: &Widget, out: &mut Vec<(Option<String>, String)>) {
    match w {
      Widget::Button { action, .. } if action.starts_with("pick:") => {
        out.push((Some(action.clone()), String::new()))
      }
      Widget::Label { text, .. } => out.push((None, plain(text))),
      Widget::Container { children, .. } => {
        for c in children {
          walk(c, out);
        }
      }
      _ => {}
    }
  }
  walk(app.overlay.as_ref()?, &mut lines);
  // A heading names the provider ("a2  ·  key in a private file"); a
  // model's line is its button followed by its labels.
  let mut under = String::new();
  let mut last: Option<String> = None;
  for (action, text) in lines {
    if let Some(a) = action {
      last = Some(a);
      continue;
    }
    if text.contains("  ·  ") {
      under = text.split("  ·  ").next().unwrap_or("").to_string();
      last = None;
      continue;
    }
    if text == model
      && under.ends_with(provider)
      && let Some(a) = last.take()
    {
      return Some(a);
    }
  }
  None
}

#[test]
fn a_provider_of_the_settings_shows_in_the_popover_start_screen_and_settings() {
  let dir = tempfile::tempdir().unwrap();
  let mut rig = Rig::new(user_like(true));

  // The start screen offers it for new sessions.
  let mut start = App::choose(size(), Vec::new());
  start.load_config();
  rig.run(&mut start);
  assert!(
    has_action(&start.ui, "start-provider:a2"),
    "no a2 to start with"
  );
  assert!(has_action(&start.ui, "start-provider:office"));
  assert!(has_action(&start.ui, "start-provider:anthropic"));
  // Built-in providers without a key are not offered.
  assert!(!has_action(&start.ui, "start-provider:openai"));
  // Picked, a folder opens with it.
  assert!(start.click("start-provider:a2"));
  start.open(dir.path());
  let launch = start.open_request.take().expect("a launch");
  assert_eq!(launch.args, ["-p", "a2"], "{launch:?}");

  // Settings lists it, and it can become the default.
  start.click("settings:providers");
  rig.run(&mut start);
  assert!(has_action(&start.ui, "cfg-default:a2"));

  // The model popover of a running session: a2's models in a group of
  // their own, though a2 has the same address as the session's provider.
  let mut app = ready(dir.path());
  app.load_config();
  rig.run(&mut app);
  assert!(app.click("models"));
  app.outbox();
  rig.run(&mut app);
  let shown = overlay_text(&app);
  assert!(shown.contains("a2  ·  key in a private file"), "{shown}");
  assert!(
    shown.contains("anthropic  ·  key from a command"),
    "{shown}"
  );
  // Only the providers with a key are asked for their models.
  let mut asked = rig.cli.asked();
  asked.sort();
  assert_eq!(asked, ["a2", "anthropic"]);
  // Picked: the session goes on through a2.
  let pick = pick_of(&app, "a2", "llama").expect("a2's llama in the list");
  assert!(app.click(&pick));
  let out = app.outbox();
  assert_eq!(out.len(), 1, "{out:?}");
  assert_eq!(out[0].method, "provider/set");
  assert_eq!(out[0].params["provider"], "a2");
  assert_eq!(out[0].params["model"], "llama");
}

#[test]
fn the_start_screen_starts_with_the_provider_chosen_last() {
  let dir = tempfile::tempdir().unwrap();
  let mut report = user_like(true);
  report["last_choice"] = json!({"provider": "a2", "model": "llama"});
  let mut rig = Rig::new(report);
  let mut start = App::choose(size(), Vec::new());
  start.load_config();
  rig.run(&mut start);
  // a2 is marked as the provider new sessions start with, and a folder
  // opens without `-p`: chook starts with it by itself.
  assert_eq!(start.start_provider_name().as_deref(), Some("a2"));
  start.open(dir.path());
  let launch = start.open_request.take().expect("a launch");
  assert!(launch.args.is_empty(), "{launch:?}");
  // The default picked on the start screen is passed on, since chook
  // would otherwise start with a2.
  assert!(start.click("start-provider:office"));
  assert_eq!(start.start_provider_name().as_deref(), Some("office"));
  start.open(dir.path());
  let launch = start.open_request.take().expect("a launch");
  assert_eq!(launch.args, ["-p", "office"], "{launch:?}");
  // Back to a2: nothing to pass.
  assert!(start.click("start-provider:a2"));
  start.open(dir.path());
  let launch = start.open_request.take().expect("a launch");
  assert!(launch.args.is_empty(), "{launch:?}");
  // A provider chosen last that lost its key: the default again.
  let mut report = user_like(true);
  report["last_choice"] = json!({"provider": "a1"});
  rig.set_report(report);
  let mut start = App::choose(size(), Vec::new());
  start.load_config();
  rig.run(&mut start);
  assert_eq!(start.start_provider_name().as_deref(), Some("office"));
}

#[test]
fn a_provider_without_a_key_is_greyed_and_leads_to_settings() {
  let dir = tempfile::tempdir().unwrap();
  let mut rig = Rig::new(user_like(true));
  let mut app = ready(dir.path());
  app.load_config();
  rig.run(&mut app);
  assert!(app.click("models"));
  rig.run(&mut app);
  let shown = overlay_text(&app);
  assert!(shown.contains("a1  ·  no key yet"), "{shown}");
  assert!(shown.contains("Add a key"), "{shown}");
  assert!(pick_of(&app, "a1", "x").is_none());
  assert!(app.click("provider-key:a1"));
  rig.run(&mut app);
  let form = app.settings_view.as_ref().and_then(|v| v.login.as_ref());
  assert_eq!(form.map(|f| f.provider.as_str()), Some("a1"));
  // The start screen greys it too: a click leads to Settings.
  let mut start = App::choose(size(), Vec::new());
  start.load_config();
  rig.run(&mut start);
  assert!(has_action(&start.ui, "start-provider:a1"));
  start.click("start-provider:a1");
  assert!(start.settings_view.is_some());
  // Not picked: a folder opens with the default.
  start.open(dir.path());
  let launch = start.open_request.take().expect("a launch");
  assert!(launch.args.is_empty(), "{launch:?}");
}

#[test]
fn a_provider_added_in_settings_appears_in_the_running_sessions_popover() {
  let dir = tempfile::tempdir().unwrap();
  let mut rig = Rig::new(user_like(false));
  let mut app = ready(dir.path());
  app.load_config();
  rig.run(&mut app);
  assert!(app.click("models"));
  rig.run(&mut app);
  assert!(!overlay_text(&app).contains("a2  ·"));
  app.close_popover();

  // Settings adds a2: the next report has it.
  rig.set_report(user_like(true));
  app.load_config();
  rig.run(&mut app);
  // The session reads its provider again.
  let out = app.outbox();
  assert!(
    out.iter().any(|r| r.method == "providers/reload"),
    "{out:?}"
  );
  assert!(app.click("models"));
  app.outbox();
  rig.run(&mut app);
  assert!(overlay_text(&app).contains("a2  ·  key in a private file"));
  let pick = pick_of(&app, "a2", "gemini").expect("a2's gemini");
  assert!(app.click(&pick));
  let out = app.outbox();
  assert_eq!(out[0].method, "provider/set");
  assert_eq!(out[0].params["provider"], "a2");
  assert_eq!(out[0].params["model"], "gemini");
  // Switched in place: the status says so, and the popover lists a2's
  // models as the session's and office as another provider.
  app.pump([
    line(json!({"jsonrpc": "2.0", "id": out[0].id, "result": {
      "notices": [{"kind": "note", "text": "now using gemini via a2"}],
      "provider": "a2", "model": "gemini"}})),
    event(json!({"type": "status_changed", "model": "gemini",
                 "provider": "a2", "mode": "ask", "tools": true,
                 "busy": false, "helpers": []})),
  ]);
  let out = app.outbox();
  assert!(out.iter().any(|r| r.method == "model/list"), "{out:?}");
  assert!(app.click("models"));
  rig.run(&mut app);
  let shown = overlay_text(&app);
  assert!(shown.contains("a2  ·  this session's provider"), "{shown}");
  assert!(
    shown.contains("office  ·  key in a private file"),
    "{shown}"
  );

  // Removed again in Settings: gone from the popover.
  app.close_popover();
  rig.set_report(user_like(false));
  app.load_config();
  rig.run(&mut app);
  assert!(app.click("models"));
  rig.run(&mut app);
  // a2 stays only as the session's own provider.
  let shown = overlay_text(&app);
  assert!(!shown.contains("a2  ·  key in"), "{shown}");
}

#[test]
fn a_switch_the_engine_cannot_make_in_place_restarts_with_the_conversation() {
  let dir = tempfile::tempdir().unwrap();
  let mut rig = Rig::new(user_like(true));
  let mut app = ready(dir.path());
  app.load_config();
  rig.run(&mut app);
  assert!(app.click("models"));
  app.outbox();
  rig.run(&mut app);
  let pick = pick_of(&app, "anthropic", "claude-opus").expect("claude");
  assert!(app.click(&pick));
  let out = app.outbox();
  assert_eq!(out[0].method, "provider/set");
  let restart = "{\"resume\":\"c1\",\"provider\":\"anthropic\"}";
  app.pump([line(json!({"jsonrpc": "2.0", "id": out[0].id, "result": {
    "notices": [{"kind": "note", "text": "chook starts again"}],
    "provider": "anthropic", "model": "claude-opus",
    "restart": restart}}))]);
  let launch = app.open_request.take().expect("a restart");
  assert!(
    launch
      .env
      .iter()
      .any(|(k, v)| k == "CHOOK_RESTART" && v == restart),
    "{launch:?}"
  );
}

#[test]
fn a_provider_that_does_not_answer_says_so_and_is_asked_again_on_a_click() {
  let dir = tempfile::tempdir().unwrap();
  let mut rig = Rig::new(user_like(true));
  rig.cli.models.lock().unwrap().remove("anthropic");
  let mut app = ready(dir.path());
  app.load_config();
  rig.run(&mut app);
  assert!(app.click("models"));
  rig.run(&mut app);
  let shown = overlay_text(&app);
  assert!(shown.contains("no answer within 20 s"), "{shown}");
  // a2 answered meanwhile: its models are there.
  assert!(pick_of(&app, "a2", "llama").is_some());
  rig
    .cli
    .models
    .lock()
    .unwrap()
    .insert("anthropic".into(), vec!["claude-opus"]);
  assert!(overlay_has(&app, "provider-retry:anthropic"));
  assert!(app.click("provider-retry:anthropic"));
  rig.run(&mut app);
  assert!(pick_of(&app, "anthropic", "claude-opus").is_some());
}
