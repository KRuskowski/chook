//! Opening folders with the folder dialog and the Settings view, driven
//! through the glue's jobs with a scripted dialog and a scripted `chook`
//! (no desktop, no chook program): choosing, cancelling, no dialog at
//! all; reading and changing settings, a refused value, logging in with
//! a key that never shows.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use super::*;
use crate::glue::{ChookCli, Jobs};
use crate::picker::{Picked, Picker};
use gloomy_core::clipboard::MemoryClipboard;
use serde_json::{Value, json};

fn line(v: Value) -> Incoming {
  Incoming::Line(v.to_string())
}

fn event(v: Value) -> Incoming {
  line(json!({"jsonrpc": "2.0", "method": "event", "params": v}))
}

fn size() -> Vec2 {
  Vec2::new(1000.0, 720.0)
}

/// Answers the folder dialog from a script.
#[derive(Default)]
struct ScriptedPicker {
  folders: Mutex<VecDeque<Picked<PathBuf>>>,
  titles: Mutex<Vec<String>>,
}

impl Picker for ScriptedPicker {
  fn pick_folder(&self, title: &str, _: Option<&Path>) -> Picked<PathBuf> {
    self.titles.lock().unwrap().push(title.to_string());
    self
      .folders
      .lock()
      .unwrap()
      .pop_front()
      .unwrap_or(Picked::Cancelled)
  }

  fn pick_files(&self, _: &str) -> Picked<Vec<PathBuf>> {
    Picked::Cancelled
  }
}

/// A `chook` that records its arguments and stdin and answers from a
/// script: `config show` with `report`, everything else with the next
/// answer (ok by default).
#[derive(Default)]
struct ScriptedCli {
  report: Mutex<Value>,
  answers: Mutex<VecDeque<Result<String, String>>>,
  calls: Mutex<Vec<(Vec<String>, Option<String>)>>,
}

impl ChookCli for ScriptedCli {
  fn run(
    &self,
    args: &[String],
    stdin: Option<&str>,
  ) -> Result<String, String> {
    self
      .calls
      .lock()
      .unwrap()
      .push((args.to_vec(), stdin.map(str::to_string)));
    if args.get(1).map(String::as_str) == Some("show") {
      return Ok(self.report.lock().unwrap().to_string());
    }
    if args.first().map(String::as_str) == Some("project") {
      return Ok("[]".into());
    }
    self
      .answers
      .lock()
      .unwrap()
      .pop_front()
      .unwrap_or(Ok(String::new()))
  }
}

impl ScriptedCli {
  /// The calls other than `config show`.
  fn changes(&self) -> Vec<(Vec<String>, Option<String>)> {
    self
      .calls
      .lock()
      .unwrap()
      .iter()
      .filter(|(a, _)| {
        a.get(1).map(String::as_str) != Some("show") && a[0] != "project"
      })
      .cloned()
      .collect()
  }
}

struct Rig {
  picker: Arc<ScriptedPicker>,
  cli: Arc<ScriptedCli>,
  jobs: Jobs,
}

impl Rig {
  fn new() -> Rig {
    let picker = Arc::new(ScriptedPicker::default());
    let cli = Arc::new(ScriptedCli::default());
    *cli.report.lock().unwrap() = report(false);
    let jobs = Jobs::new(picker.clone(), cli.clone(), crate::rpc::no_wake());
    Rig { picker, cli, jobs }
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
}

/// A `chook config show --json` report: `work` with a key and the
/// default, or no key anywhere.
fn report(keyed: bool) -> Value {
  let key = |available: bool, kind: &str| {
    json!({"needed": true, "available": available, "kind": kind,
           "source": if available { "stored (keyring)" } else { "$K" },
           "note": if available { Value::Null } else { json!("not set") }})
  };
  json!({
    "file": "/home/me/.config/chook/config.toml", "exists": true,
    "selected": if keyed { json!("work") } else { Value::Null },
    "selection_error": if keyed { Value::Null }
                       else { json!("no provider has a key") },
    "providers": [
      {"name": "openai", "url": "https://api.openai.com/v1",
       "protocol": "openai", "builtin": true, "model": "gpt-x",
       "key": key(false, "none")},
      {"name": "work", "url": "https://llm.example.com/v1",
       "protocol": "openai", "configured": true, "default": keyed,
       "model": "big", "key": key(keyed, "keyring")}
    ],
    "settings": [
      {"key": "effort", "kind": "choice", "default": "",
       "choices": ["low", "medium", "high", "xhigh", "max"]},
      {"key": "permissions.mode", "kind": "choice", "default": "auto-edit",
       "value": "ask"},
      {"key": "memory.enabled", "kind": "bool", "default": "true"},
      {"key": "max_agents", "kind": "int", "default": "3", "min": 1.0,
       "max": 16.0},
      {"key": "agent.max_rounds", "kind": "int", "default": "200",
       "min": 0.0, "max": 100000.0},
      {"key": "context.threshold", "kind": "float", "default": "0.8"}
    ]
  })
}

fn ready(dir: &Path) -> App {
  let mut app = App::session(size(), dir);
  app.outbox();
  app.pump([
    line(json!({"jsonrpc": "2.0", "id": 1, "result": {
      "protocol_version": 1, "server_version": "0.1.0",
      "capabilities": {"approvals": true, "helpers": false,
                       "reasoning": false},
      "models": [{"id": "a", "levels": ["low", "high"], "current": true}],
      "status": {"model": "a", "provider": "p", "mode": "ask",
                 "tools": true, "busy": false, "helpers": [],
                 "folders": [{"name": "p", "path": dir, "writable": true}]},
      "sandbox": {"root": dir, "locked": true, "lock": "Landlock",
                  "helpers": false}}})),
    event(json!({"type": "session_started", "resumed": false,
                 "messages": 0})),
  ]);
  app.outbox();
  app.frame(size(), 0.0);
  app
}

fn ctrl(c: &str) -> InputEvent {
  InputEvent::key(Key::Character(c.into()), Modifiers::CTRL)
}

fn key(k: Key) -> InputEvent {
  InputEvent::key(k, Modifiers::NONE)
}

fn typed(app: &mut App, text: &str, clip: &mut MemoryClipboard) {
  for c in text.chars() {
    app.input(&InputEvent::typed(c), clip);
  }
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

/// The text of every label and button of the tree.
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
    Widget::TextArea { value, .. } => {
      out.push_str(value);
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

fn all_text(app: &App) -> String {
  let mut s = String::new();
  texts(&app.ui, &mut s);
  if let Some(o) = &app.overlay {
    texts(o, &mut s);
  }
  s
}

#[test]
fn open_folder_shows_the_dialog_and_opens_what_was_chosen() {
  let dir = tempfile::tempdir().unwrap();
  let mut rig = Rig::new();
  let mut app = App::choose(size(), Vec::new());
  app.frame(size(), 0.0);
  assert!(has_action(&app.ui, "open-folder"), "no Open folder… button");
  rig
    .picker
    .folders
    .lock()
    .unwrap()
    .extend([Picked::Cancelled, Picked::Chosen(dir.path().to_path_buf())]);
  // Cancelled: nothing happens, no error.
  assert!(app.click("open-folder"));
  assert_eq!(app.picking, Some(FolderPurpose::Open));
  rig.run(&mut app);
  assert_eq!(app.picking, None);
  assert!(app.open_request.is_none());
  assert!(matches!(
    &app.screen,
    Screen::Choose {
      error: None,
      notice: None,
      ..
    }
  ));
  // Ctrl+O on the start screen: chosen, and opened.
  let mut clip = MemoryClipboard::new();
  app.input(&ctrl("o"), &mut clip);
  rig.run(&mut app);
  assert_eq!(
    app.open_request,
    Some(Launch::folder(dir.path())),
    "the chosen folder opens"
  );
  assert_eq!(
    *rig.picker.titles.lock().unwrap(),
    ["Open a folder in chook", "Open a folder in chook"]
  );
}

#[test]
fn without_a_dialog_the_path_field_takes_over_and_says_why() {
  let dir = tempfile::tempdir().unwrap();
  let mut rig = Rig::new();
  let mut app = App::choose(size(), Vec::new());
  app.frame(size(), 0.0);
  rig
    .picker
    .folders
    .lock()
    .unwrap()
    .push_back(Picked::Unavailable(
      "the system's file dialog cannot open here (no portal)".into(),
    ));
  app.click("open-folder");
  rig.run(&mut app);
  let Screen::Choose {
    notice: Some(n), ..
  } = &app.screen
  else {
    panic!("no notice: {:?}", app.screen);
  };
  assert!(
    n.starts_with("The system's file dialog cannot open here"),
    "{n}"
  );
  assert!(n.contains("Type the folder's path"), "{n}");
  assert!(all_text(&app).contains("cannot open here"));
  assert_eq!(app.interaction.focused_id.as_deref(), Some(PATH_ID));
  // The fallback: type the path, Enter opens it.
  let mut clip = MemoryClipboard::new();
  typed(&mut app, &dir.path().to_string_lossy(), &mut clip);
  app.input(&key(Key::Enter), &mut clip);
  assert_eq!(app.open_request, Some(Launch::folder(dir.path())));
}

#[test]
fn a_new_project_takes_its_folders_from_the_dialog() {
  let a = tempfile::tempdir().unwrap();
  let b = tempfile::tempdir().unwrap();
  let mut rig = Rig::new();
  let mut app = App::choose(size(), Vec::new());
  app.frame(size(), 0.0);
  rig.picker.folders.lock().unwrap().extend([
    Picked::Chosen(a.path().to_path_buf()),
    Picked::Chosen(b.path().to_path_buf()),
    Picked::Chosen(a.path().to_path_buf()),
  ]);
  for _ in 0..3 {
    app.click("project-browse");
    rig.run(&mut app);
  }
  let folders: Vec<&PathBuf> = app.new_project.iter().map(|(d, _)| d).collect();
  assert_eq!(folders, [&a.path().to_path_buf(), &b.path().to_path_buf()]);
  assert!(matches!(
    &app.screen,
    Screen::Choose { error: Some(e), .. } if e.contains("in the list already")
  ));
  // The card has the dialog's button too.
  assert!(has_action(&app.ui, "project-browse"));
  assert_eq!(
    rig.picker.titles.lock().unwrap()[0],
    "Add a folder to the new project"
  );
}

#[test]
fn a_session_adds_a_folder_and_opens_another_in_a_new_tab() {
  let here = tempfile::tempdir().unwrap();
  let other = tempfile::tempdir().unwrap();
  let mut rig = Rig::new();
  let mut app = ready(here.path());
  rig.picker.folders.lock().unwrap().extend([
    Picked::Chosen(other.path().to_path_buf()),
    Picked::Chosen(other.path().to_path_buf()),
  ]);
  // The folders popover's dialog button: folders/add.
  app.click("folders");
  app.frame(size(), 0.0);
  assert!(
    app
      .overlay
      .as_ref()
      .is_some_and(|o| has_action(o, "folder-browse"))
  );
  app.click("folder-browse");
  rig.run(&mut app);
  let out = app.outbox();
  let add = out
    .iter()
    .find(|r| r.method == "folders/add")
    .expect("added");
  assert_eq!(add.params["path"], json!(other.path().to_string_lossy()));
  // The app's menu: Open folder… opens a new tab with the folder.
  app.model.folders_busy = false;
  let mut clip = MemoryClipboard::new();
  app.input(&key(Key::Escape), &mut clip);
  app.click("app-menu");
  let menu = app.menu.as_ref().expect("the menu");
  assert!(menu.contains("open-folder") && menu.contains("settings"));
  app.menu = None;
  app.input(
    &InputEvent::key(
      Key::Character("o".into()),
      Modifiers {
        ctrl: true,
        shift: true,
        ..Modifiers::NONE
      },
    ),
    &mut clip,
  );
  rig.run(&mut app);
  assert_eq!(app.session_count(), 2);
  assert_eq!(app.open_request, Some(Launch::folder(other.path())));
}

#[test]
fn settings_open_from_everywhere_and_close_with_esc() {
  let mut rig = Rig::new();
  let mut app = App::choose(size(), Vec::new());
  app.frame(size(), 0.0);
  assert!(has_action(&app.ui, "settings"), "no Settings button");
  let mut clip = MemoryClipboard::new();
  app.input(&ctrl(","), &mut clip);
  assert!(app.settings_view.is_some());
  rig.run(&mut app);
  // Read from chook: no provider has a key, so the view says so.
  assert!(app.config.report.is_some());
  assert!(app.provider_missing().is_some());
  let text = all_text(&app);
  assert!(text.contains("No provider can answer yet"), "{text}");
  assert!(text.contains("Providers & keys"));
  app.input(&key(Key::Escape), &mut clip);
  assert!(app.settings_view.is_none());
  app.frame(size(), 0.0);
  // The start screen's hint leads there.
  assert!(has_action(&app.ui, "settings:providers"));
  assert!(all_text(&app).contains("Set up a provider first"));
  app.click("settings:providers");
  assert_eq!(
    app.settings_view.as_ref().map(|v| v.section),
    Some(Section::Providers)
  );
  // With a key, no hint.
  *rig.cli.report.lock().unwrap() = report(true);
  app.close_settings();
  app.load_config();
  rig.run(&mut app);
  assert_eq!(app.provider_missing(), None);
  assert!(!has_action(&app.ui, "settings:providers"));
}

#[test]
fn a_change_is_written_by_chook_and_a_refusal_is_shown() {
  let dir = tempfile::tempdir().unwrap();
  let mut rig = Rig::new();
  let mut app = ready(dir.path());
  app.open_settings(Section::Behaviour);
  rig.run(&mut app);
  assert!(app.click("cfg-set:memory.enabled:false"));
  rig.run(&mut app);
  assert_eq!(
    rig.cli.changes().last().unwrap().0,
    ["config", "set", "memory.enabled", "false"]
  );
  assert!(
    app.settings_view.as_ref().unwrap().saved.is_some(),
    "says it saved"
  );
  // The threshold moves in steps of 5 %.
  let before = rig.cli.changes().len();
  app.click("cfg-step:context.threshold:up");
  rig.run(&mut app);
  assert_eq!(
    rig.cli.changes().last().unwrap().0,
    ["config", "set", "context.threshold", "0.85"]
  );
  assert_eq!(rig.cli.changes().len(), before + 1);
  // The rounds per question go in steps (from the default, 200).
  assert!(all_text(&app).contains("Tool rounds per question"));
  app.click("cfg-step:agent.max_rounds:up");
  rig.run(&mut app);
  assert_eq!(
    rig.cli.changes().last().unwrap().0,
    ["config", "set", "agent.max_rounds", "300"]
  );
  // chook refuses: the reason stays under the row.
  rig
    .cli
    .answers
    .lock()
    .unwrap()
    .push_back(Err("max_agents is a whole number from 1 to 16".into()));
  app.click("cfg-step:max_agents:up");
  rig.run(&mut app);
  let v = app.settings_view.as_ref().unwrap();
  assert!(v.errors["max_agents"].contains("from 1 to 16"));
  assert!(all_text(&app).contains("from 1 to 16"));
  // Effort and mode apply to the session on show as well.
  app.open_settings(Section::Model);
  rig.run(&mut app);
  app.click("cfg-set:effort:high");
  app.click("cfg-set:permissions.mode:plan");
  let sent: Vec<String> =
    app.outbox().iter().map(|r| r.method.clone()).collect();
  assert!(sent.contains(&"effort/set".to_string()), "{sent:?}");
  assert!(sent.contains(&"mode/set".to_string()), "{sent:?}");
  rig.run(&mut app);
  let changes = rig.cli.changes();
  assert!(
    changes
      .iter()
      .any(|(a, _)| a == &["config", "set", "permissions.mode", "plan"])
  );
  // "model's own" unsets the effort.
  app.click("cfg-set:effort:");
  rig.run(&mut app);
  assert_eq!(
    rig.cli.changes().last().unwrap().0,
    ["config", "unset", "effort"]
  );
}

#[test]
fn the_apps_own_settings_apply_at_once() {
  let mut app = App::choose(size(), Vec::new());
  app.open_settings(Section::Appearance);
  app.glue.clear();
  app.click("cfg-set:app.theme:dark");
  assert_eq!(app.settings.theme, crate::start::ThemeChoice::Dark);
  assert_eq!(app.theme.colors.background, Theme::dark().colors.background);
  app.click("cfg-set:app.motion:true");
  assert!(app.settings.reduced_motion && app.reduced_motion());
  app.click("cfg-set:app.tabs:always");
  assert_eq!(app.settings.tabs, TabsMode::Always);
  assert!(app.settings_changed);
  // Nothing of this goes to chook.
  assert!(app.glue.is_empty(), "{:?}", app.glue);
}

#[test]
fn the_search_finds_settings_in_every_section() {
  let mut rig = Rig::new();
  let mut app = App::choose(size(), Vec::new());
  app.open_settings(Section::Providers);
  rig.run(&mut app);
  let mut clip = MemoryClipboard::new();
  // Typing anywhere goes to the search.
  typed(&mut app, "web", &mut clip);
  assert_eq!(app.settings_view.as_ref().unwrap().query, "web");
  let keys: Vec<&str> = app.settings_rows().iter().map(|r| r.key).collect();
  assert_eq!(keys, ["web.enabled", "web.search"]);
  app.frame(size(), 0.0);
  assert!(all_text(&app).contains("Search results"));
  // Esc clears the search first, then closes.
  app.input(&key(Key::Escape), &mut clip);
  assert_eq!(app.settings_view.as_ref().unwrap().query, "");
  app.input(&key(Key::Escape), &mut clip);
  assert!(app.settings_view.is_none());
}

#[test]
fn a_key_is_typed_pasted_and_sent_to_chook_but_never_shown() {
  let mut rig = Rig::new();
  let mut app = App::choose(size(), Vec::new());
  app.open_settings(Section::Providers);
  rig.run(&mut app);
  // openai has no key: not in the list, in the chooser.
  assert!(!has_action(&app.ui, "cfg-login:openai"));
  app.click("cfg-add");
  app.frame(size(), 0.0);
  assert!(has_action(&app.ui, "cfg-add-service:openai"));
  app.click("cfg-add-service:openai");
  assert_eq!(app.interaction.focused_id.as_deref(), Some(SET_KEY_ID));
  let mut clip = MemoryClipboard::new();
  clip.set_text("  sk-pasted-SECRET \n");
  typed(&mut app, "sk-", &mut clip);
  app.input(&ctrl("v"), &mut clip);
  typed(&mut app, "x", &mut clip);
  app.input(&key(Key::Backspace), &mut clip);
  app.frame(size(), 0.0);
  let form = app.settings_view.as_ref().unwrap().login.clone().unwrap();
  assert_eq!(form.key, "sk-sk-pasted-SECRET");
  // Dots on screen, never the key; not in the form's Debug either.
  let text = all_text(&app);
  assert!(!text.contains("SECRET"), "{text}");
  assert!(text.contains("•••"), "{text}");
  assert!(!format!("{form:?}").contains("SECRET"));
  // A key chook does not accept: the form says why and stays.
  rig.cli.answers.lock().unwrap().push_back(Err(
    "✗ openai did not accept this key (Invalid API key).".into(),
  ));
  app.input(&key(Key::Enter), &mut clip);
  let job = app.glue.iter().find_map(|g| match g {
    GlueRequest::Config(j @ ConfigJob::Login { .. }) => Some(j.clone()),
    _ => None,
  });
  let job = job.expect("a login");
  assert!(!format!("{job:?}").contains("SECRET"));
  rig.run(&mut app);
  let (args, stdin) = rig.cli.changes().last().cloned().unwrap();
  assert_eq!(args[..3], ["config", "login", "openai"]);
  assert!(!args.iter().any(|a| a.contains("SECRET")), "{args:?}");
  assert_eq!(stdin.as_deref(), Some("sk-sk-pasted-SECRET"));
  let form = app.settings_view.as_ref().unwrap().login.clone().unwrap();
  assert!(form.error.unwrap().contains("did not accept"));
  assert!(form.key.is_empty() && !form.busy);
  // The right key: kept, the form closes, the list is read again.
  *rig.cli.report.lock().unwrap() = report(true);
  typed(&mut app, "sk-good", &mut clip);
  app.input(&key(Key::Enter), &mut clip);
  rig.run(&mut app);
  let v = app.settings_view.as_ref().unwrap();
  assert!(v.login.is_none());
  assert!(v.saved.as_ref().unwrap().contains("Added openai"));
  assert_eq!(app.provider_missing(), None);
}

/// [`report`] with `anthropic`, its key from `key_cmd`.
fn report_with_claude(key_cmd: &str) -> Value {
  let mut r = report(true);
  r["providers"].as_array_mut().unwrap().push(json!({
    "name": "anthropic", "url": "https://api.anthropic.com/v1",
    "protocol": "anthropic", "builtin": true, "configured": true,
    "model": "claude-x",
    "key": {"needed": true, "available": true, "kind": "command",
            "source": format!("`{key_cmd}`"), "note": "not run"}}));
  r
}

#[test]
fn making_a_provider_the_default_sends_that_change_only() {
  let ant = "~/opt/anthropic-cli/ant auth print-credentials --access-token";
  let mut rig = Rig::new();
  *rig.cli.report.lock().unwrap() = report_with_claude(ant);
  let mut app = App::choose(size(), Vec::new());
  app.open_settings(Section::Providers);
  rig.run(&mut app);
  assert!(has_action(&app.ui, "cfg-default:anthropic"));
  app.click("cfg-default:anthropic");
  rig.run(&mut app);
  assert_eq!(
    rig.cli.changes(),
    [(
      ["config", "set", "default", "anthropic"]
        .map(String::from)
        .to_vec(),
      None
    )]
  );
}

#[test]
fn an_ant_sign_in_that_is_set_up_is_not_offered_again() {
  let ant = "~/opt/anthropic-cli/ant auth print-credentials --access-token";
  let mut rig = Rig::new();
  *rig.cli.report.lock().unwrap() = report_with_claude(ant);
  let mut app = App::choose(size(), Vec::new());
  app.open_settings(Section::Providers);
  rig.run(&mut app);
  // Its row says so; the command it has stays: no button that would
  // write another, not in its form either.
  assert!(plain_text(&app).contains("key from your ant sign-in"));
  app.click("cfg-edit:anthropic");
  app.frame(size(), 0.0);
  assert!(!has_action(&app.ui, "cfg-ant:anthropic"));
  assert!(
    plain_text(&app).contains("anthropic signs in with your ant sign-in"),
    "{}",
    plain_text(&app)
  );
  // A key from another command: the button is there.
  *rig.cli.report.lock().unwrap() = report_with_claude("pass show claude");
  app.load_config();
  rig.run(&mut app);
  assert!(has_action(&app.ui, "cfg-ant:anthropic"));
}

#[test]
fn a_new_provider_is_checked_before_chook_is_asked() {
  let mut rig = Rig::new();
  let mut app = App::choose(size(), Vec::new());
  app.open_settings(Section::Providers);
  rig.run(&mut app);
  app.click("cfg-add");
  app.click("cfg-add-own");
  app.frame(size(), 0.0);
  let mut clip = MemoryClipboard::new();
  assert_eq!(app.interaction.focused_id.as_deref(), Some(SET_NAME_ID));
  typed(&mut app, "work", &mut clip);
  app.input(&key(Key::Tab), &mut clip);
  typed(&mut app, "llm.example.com", &mut clip);
  let form = app.settings_view.as_ref().unwrap().login.clone().unwrap();
  assert_eq!(
    (form.provider.as_str(), form.url.as_str()),
    ("work", "llm.example.com")
  );
  app.click("cfg-login-go");
  let form = app.settings_view.as_ref().unwrap().login.clone().unwrap();
  let e = form.error.unwrap();
  assert!(e.contains("called work already"), "{e}");
  assert!(e.contains("Edit on its row"), "{e}");
  app.input(&key(Key::Tab), &mut clip);
  assert_eq!(app.interaction.focused_id.as_deref(), Some(SET_KEY_ID));
  // A new name, still without http(s).
  if let Some(f) = app.login_form() {
    f.provider = "local".into();
  }
  app.click("cfg-login-go");
  let form = app.settings_view.as_ref().unwrap().login.clone().unwrap();
  assert!(form.error.unwrap().contains("http://"));
  assert!(rig.cli.changes().is_empty(), "nothing was sent");
  // A local server without a key: its settings only. No provider is
  // the default, so this one becomes it at once, also without a model
  // (a session picks one from its list).
  if let Some(f) = app.login_form() {
    f.url = "http://localhost:8080/v1".into();
  }
  app.click("cfg-login-go");
  rig.run(&mut app);
  let (args, stdin) = rig.cli.changes().last().cloned().unwrap();
  assert_eq!(
    args,
    [
      "config",
      "set",
      "providers.local.url",
      "http://localhost:8080/v1",
      "providers.local.auth",
      "none",
      "default",
      "local"
    ]
  );
  assert_eq!(stdin, None);
  // Said where the form was; its model is asked for there.
  let added = app.settings_view.as_ref().unwrap().added.clone().unwrap();
  assert_eq!(added.headline(), "Added local (no key needed)");
  assert!(!added.make_default, "the default already");
  let text = all_text(&app);
  assert!(text.contains("has no default model yet"), "{text}");
  if let Some(a) = app.settings_view.as_mut().and_then(|v| v.added.as_mut()) {
    a.filter = "llama-local".into();
  }
  app.click("cfg-added-save");
  rig.run(&mut app);
  let (args, _) = rig.cli.changes().last().cloned().unwrap();
  assert_eq!(
    args,
    ["config", "set", "providers.local.model", "llama-local"]
  );
}

/// The form takes the names chook can keep a key for, capital letters
/// too, and says why another one cannot be, before chook is asked: the
/// same rule as `chook config login NAME`.
#[test]
fn a_new_provider_takes_the_names_chook_takes() {
  let mut rig = Rig::new();
  let mut app = App::choose(size(), Vec::new());
  app.open_settings(Section::Providers);
  rig.run(&mut app);
  app.click("cfg-add");
  app.click("cfg-add-own");
  app.frame(size(), 0.0);
  let error_for = |app: &mut App, name: &str| {
    if let Some(f) = app.login_form() {
      f.provider = name.into();
      f.url = "https://llm.example.com/v1".into();
      f.key = "sk-test".into();
    }
    app.click("cfg-login-go");
    app
      .settings_view
      .as_ref()
      .unwrap()
      .login
      .clone()
      .unwrap()
      .error
  };
  for (name, why) in [
    ("-work", "must start with a letter or a digit"),
    ("my work", "use only letters, digits, - and _"),
    ("Con", "reserved file name on Windows"),
    ("a.b", "use only letters, digits, - and _"),
  ] {
    let e = error_for(&mut app, name).unwrap_or_default();
    assert!(e.contains(why), "{name}: {e}");
  }
  assert!(rig.cli.changes().is_empty(), "nothing was sent");
  // Capital letters are fine: the name goes to chook as typed.
  assert_eq!(error_for(&mut app, "OpenAI-Test"), None);
  rig.run(&mut app);
  let (args, _) = rig.cli.changes().last().cloned().unwrap();
  assert!(
    args.windows(2).any(|w| w == ["login", "OpenAI-Test"]),
    "{args:?}"
  );
}

#[test]
fn the_commands_settings_are_written_by_chook() {
  let mut rig = Rig::new();
  let list = r#"["git clone*", "git fetch*"]"#;
  // What the file says about the commands, as `chook config show` would.
  let file = |rig: &Rig, network: Option<&str>, commands: Option<&str>| {
    let mut r = rig.cli.report.lock().unwrap();
    let settings = r["settings"].as_array_mut().unwrap();
    settings.retain(|s| !s["key"].as_str().unwrap().starts_with("run."));
    settings.push(json!({"key": "run.network", "kind": "choice",
      "value": network, "default": "provider",
      "choices": ["none", "provider", "any"]}));
    settings.push(json!({"key": "run.network_commands", "kind": "list",
      "value": commands, "default": list}));
    settings.push(json!({"key": "run.timeout", "kind": "int",
      "default": "120"}));
    settings.push(json!({"key": "run.background", "kind": "int",
      "default": "4"}));
  };
  file(&rig, None, None);
  let mut app = App::choose(size(), Vec::new());
  app.open_settings(Section::Commands);
  rig.run(&mut app);
  let text = all_text(&app);
  assert!(text.contains("Commands with HTTPS"), "{text}");
  assert!(text.contains("git fetch*"), "{text}");
  assert_eq!(app.network_choice(), "provider");
  // Network off for every command: the list goes too.
  assert!(app.click("cfg-set:run.network:none"));
  rig.run(&mut app);
  assert_eq!(
    rig.cli.changes().last().unwrap().0,
    [
      "config",
      "set",
      "run.network",
      "none",
      "run.network_commands",
      "[]"
    ]
  );
  // "Listed" brings the defaults back.
  file(&rig, Some("none"), Some("[]"));
  app.load_config();
  rig.run(&mut app);
  assert_eq!(app.network_choice(), "none");
  assert!(app.click("cfg-set:run.network:listed"));
  rig.run(&mut app);
  assert_eq!(
    rig.cli.changes().last().unwrap().0,
    [
      "config",
      "set",
      "run.network",
      "none",
      "run.network_commands",
      list
    ]
  );
  // An entry typed and added; one taken out.
  file(&rig, Some("none"), Some(list));
  app.load_config();
  rig.run(&mut app);
  assert_eq!(app.network_choice(), "listed");
  app.settings_view.as_mut().unwrap().netcmd_text = "  npm   install* ".into();
  assert!(app.click("cfg-list-add"));
  rig.run(&mut app);
  assert_eq!(
    rig.cli.changes().last().unwrap().0,
    [
      "config",
      "set",
      "run.network_commands",
      r#"["git clone*", "git fetch*", "npm install*"]"#
    ]
  );
  assert!(app.click("cfg-list-del:0"));
  rig.run(&mut app);
  assert_eq!(
    rig.cli.changes().last().unwrap().0,
    ["config", "set", "run.network_commands", r#"["git fetch*"]"#]
  );
  // The time limit in steps of a minute; background commands one by one.
  assert!(app.click("cfg-step:run.timeout:up"));
  rig.run(&mut app);
  assert_eq!(
    rig.cli.changes().last().unwrap().0,
    ["config", "set", "run.timeout", "180"]
  );
  assert!(app.click("cfg-step:run.background:down"));
  rig.run(&mut app);
  assert_eq!(
    rig.cli.changes().last().unwrap().0,
    ["config", "set", "run.background", "3"]
  );
}

#[test]
fn the_mode_becomes_the_default_of_new_sessions_on_request() {
  let dir = tempfile::tempdir().unwrap();
  let mut rig = Rig::new();
  let mut app = ready(dir.path());
  // The file sets no mode: new sessions start in auto-edit.
  {
    let mut r = rig.cli.report.lock().unwrap();
    for s in r["settings"].as_array_mut().unwrap() {
      if s["key"] == "permissions.mode" {
        s["value"] = Value::Null;
      }
    }
  }
  app.load_config();
  rig.run(&mut app);
  // The session is in ask, new sessions start in auto-edit.
  assert_eq!(app.model.default_mode, Some(Mode::AutoEdit));
  let pieces = crate::view::status_pieces(&app.model, &app.theme);
  let text: String = pieces.iter().map(|p| p.rich.text().to_string()).collect();
  assert!(text.contains("ask · this session"), "{text}");
  assert!(app.click("status:mode"));
  app.frame(size(), 0.0);
  assert!(all_text(&app).contains("Use ask for new sessions too"));
  assert!(app.click("mode-default"));
  // Shown at once, before chook confirms it.
  assert_eq!(app.model.default_mode, Some(Mode::Ask));
  let pieces = crate::view::status_pieces(&app.model, &app.theme);
  let text: String = pieces.iter().map(|p| p.rich.text().to_string()).collect();
  assert!(!text.contains("this session"), "{text}");
  rig.run(&mut app);
  assert_eq!(
    rig.cli.changes().last().unwrap().0,
    ["config", "set", "permissions.mode", "ask"]
  );
}

#[test]
fn the_sandbox_popover_makes_its_settings_the_default_for_new_sessions() {
  let dir = tempfile::tempdir().unwrap();
  let mut rig = Rig::new();
  {
    let mut r = rig.cli.report.lock().unwrap();
    let settings = r["settings"].as_array_mut().unwrap();
    settings.push(json!({"key": "run.network", "kind": "choice",
      "default": "provider", "choices": ["none", "provider", "any"]}));
    settings.push(json!({"key": "run.network_commands", "kind": "list",
      "default": "[\"git clone*\"]"}));
    settings.push(json!({"key": "run.protect_git", "kind": "bool",
      "default": "true"}));
  }
  let mut app = ready(dir.path());
  app.load_config();
  rig.run(&mut app);
  // This session: the network off but for one command.
  let sandbox = json!({
    "locked": true, "lock": "Landlock fully enforced (ABI 7)",
    "folders": [], "commands": {
      "confined": true, "mechanism": "Landlock ABI 7",
      "layers": ["Landlock ABI 7"], "network": "listed",
      "network_text": "no network", "network_commands": ["npm ci"],
      "network_live": true, "protect_git": true, "git_protected": true,
      "timeout_secs": 120, "max_timeout_secs": 600}});
  app.model.status.as_mut().unwrap().sandbox =
    Some(serde_json::from_value(sandbox).unwrap());
  assert_eq!(app.sandbox_is_default(), Some(false));
  assert!(app.click("status:sandbox"));
  app.frame(size(), 0.0);
  assert!(all_text(&app).contains("Use for new sessions"));
  assert!(app.click("sandbox-default"));
  // Shown at once, before chook confirms it.
  assert_eq!(app.sandbox_is_default(), Some(true));
  app.frame(size(), 0.0);
  assert!(all_text(&app).contains("New sessions start with this too"));
  rig.run(&mut app);
  assert_eq!(
    rig.cli.changes().last().unwrap().0,
    [
      "config",
      "set",
      "run.network",
      "none",
      "run.network_commands",
      "[\"npm ci\"]",
      "run.protect_git",
      "true"
    ]
  );
  // Nothing went to the session: it has this already.
  assert!(!app.outbox().iter().any(|r| r.method == "sandbox/set"));
}

/// [`all_text`] without the colour markup of rich labels.
fn plain_text(app: &App) -> String {
  let mut out = String::new();
  let mut in_tag = false;
  for ch in all_text(app).chars() {
    match ch {
      '<' => in_tag = true,
      '>' if in_tag => in_tag = false,
      _ if !in_tag => out.push(ch),
      _ => {}
    }
  }
  out
}

/// An app build that does not change with every release or commit.
fn fixed_build(app: &mut App) {
  app.gui_build = crate::about::GuiBuild {
    version: "0.2.2".into(),
    commit: Some("abc1234".into()),
    date: Some("2026-11-30".into()),
    target: "x86_64-unknown-linux-gnu".into(),
    gloomy: Some("0.3.3".into()),
  };
}

/// What `chook version --json` prints: chook `version`, installed as
/// `kind`, and `latest` when a newer release is known.
fn version_report(version: &str, kind: &str, latest: Option<&str>) -> String {
  let mut update = json!({"check": true,
                          "checked_at": "2026-12-01T08:00:00+00:00"});
  if let Some(v) = latest {
    update["latest"] = json!(v);
    update["url"] = json!(format!(
      "https://github.com/KRuskowski/chook/releases/tag/v{v}"
    ));
    update["note"] = json!(
      "It is downloaded and will be installed the next \
                            time you start chook."
    );
  }
  json!({
    "version": version,
    "build": {"commit": "abc1234", "date": "2026-11-30",
              "target": "x86_64-unknown-linux-gnu"},
    "protocol_version": 1,
    "install": {"kind": kind, "label": "the AppImage", "automatic": true},
    "update": update,
    "data_dir": "/home/me/.local/share/chook",
    "config_file": "/home/me/.config/chook/config.toml"
  })
  .to_string()
}

/// The calls of `chook version`.
fn version_calls(cli: &ScriptedCli) -> Vec<Vec<String>> {
  cli
    .calls
    .lock()
    .unwrap()
    .iter()
    .filter(|(a, _)| a[0] == "version")
    .map(|(a, _)| a.clone())
    .collect()
}

#[test]
fn about_shows_both_versions_the_build_and_how_chook_was_installed() {
  let mut rig = Rig::new();
  let mut app = App::choose(size(), Vec::new());
  fixed_build(&mut app);
  rig
    .cli
    .answers
    .lock()
    .unwrap()
    .push_back(Ok(version_report("0.2.2", "appimage", None)));
  app.frame(size(), 0.0);
  // The start screen's footer: the version, a click away from About.
  let text = plain_text(&app);
  assert!(text.contains("chook 0.2.2  ·  abc1234"), "{text}");
  assert!(has_action(&app.ui, "settings:about"));
  app.click("settings:about");
  assert_eq!(
    app.settings_view.as_ref().map(|v| v.section),
    Some(Section::About)
  );
  rig.run(&mut app);
  assert_eq!(version_calls(&rig.cli), [vec!["version", "--json"]]);
  let text = plain_text(&app);
  for want in [
    "About chook",
    "Desktop app",
    "abc1234, 2026-11-30",
    "chook (engine)",
    "version 1",
    "the toolkit the app draws with",
    "x86_64-unknown-linux-gnu",
    "AppImage",
    "MIT",
    "You have the newest version",
    "installs a new version at the next start",
    "What's new in 0.2.2",
    "/home/me/.config/chook/config.toml",
  ] {
    assert!(text.contains(want), "{want} missing in:\n{text}");
  }
  assert!(!text.contains("different versions"), "{text}");
  assert!(has_action(&app.ui, "about-check"));
  assert!(has_action(&app.ui, "about-copy"));
  // The links open this version's pages in the browser.
  app.click("about-link:changelog");
  app.click("about-link:github");
  assert_eq!(
    app.glue,
    [
      GlueRequest::OpenUrl(
        "https://github.com/KRuskowski/chook/blob/v0.2.2/CHANGELOG.md".into()
      ),
      GlueRequest::OpenUrl("https://github.com/KRuskowski/chook".into()),
    ]
  );
  // Details for a bug report.
  let mut clip = MemoryClipboard::new();
  app.copy_about(&mut clip);
  let copied = clip.get_text().unwrap();
  assert!(
    copied.starts_with(
      "chook-gui 0.2.2 (abc1234, 2026-11-30)\n\
       chook 0.2.2 (abc1234, 2026-11-30)\nprotocol 1\ngloomy 0.3.3\n"
    ),
    "{copied}"
  );
  assert!(copied.contains("installed as AppImage"), "{copied}");
}

#[test]
fn a_chook_of_another_version_is_warned_about() {
  let mut rig = Rig::new();
  let mut app = App::choose(size(), Vec::new());
  fixed_build(&mut app);
  rig
    .cli
    .answers
    .lock()
    .unwrap()
    .push_back(Ok(version_report("0.2.1", "deb", None)));
  app.click("settings:about");
  rig.run(&mut app);
  assert!(app.version_mismatch().unwrap().contains("0.2.1"));
  let text = plain_text(&app);
  assert!(
    text.contains("The app and chook are different versions"),
    "{text}"
  );
  assert!(text.contains("This app is version 0.2.2, but the chook"));
  assert!(text.contains("Debian package"));
  // The start screen's footer says so too.
  app.close_settings();
  app.frame(size(), 0.0);
  assert!(plain_text(&app).contains("chook is another version"));
  // In a session the session's chook counts (its `initialize` answer).
  let dir = tempfile::tempdir().unwrap();
  let mut app = ready(dir.path());
  fixed_build(&mut app);
  let warning = app.version_mismatch().unwrap();
  assert!(warning.contains("talks to is 0.1.0"), "{warning}");
  app.click("app-menu");
  let menu = app.menu.clone().expect("the app's menu");
  let about = menu
    .items
    .iter()
    .find(|i| i.action == "settings:about")
    .expect("About in the menu");
  assert!(about.label.contains("About chook 0.2.2"), "{}", about.label);
  assert!(about.label.contains(&ui_icon::TriangleAlert.to_string()));
  // The same version: no mark, no warning.
  app.gui_build.version = "0.1.0".into();
  assert_eq!(app.version_mismatch(), None);
  app.click("app-menu");
  let menu = app.menu.clone().unwrap();
  let about = menu.items.iter().find(|i| i.action == "settings:about");
  assert!(
    !about
      .unwrap()
      .label
      .contains(&ui_icon::TriangleAlert.to_string())
  );
}

#[test]
fn check_for_updates_asks_chook_and_shows_the_new_release() {
  let mut rig = Rig::new();
  let mut app = App::choose(size(), Vec::new());
  fixed_build(&mut app);
  {
    let mut answers = rig.cli.answers.lock().unwrap();
    answers.push_back(Ok(version_report("0.2.2", "appimage", None)));
    answers.push_back(Ok(version_report("0.2.2", "appimage", Some("0.2.3"))));
  }
  app.click("settings:about");
  rig.run(&mut app);
  assert!(!plain_text(&app).contains("Release page"));
  app.click("about-check");
  assert!(app.about.checking);
  app.frame(size(), 0.0);
  assert!(plain_text(&app).contains("Looking for a new version"));
  // A second click while it asks does not ask twice.
  app.click("about-check");
  rig.run(&mut app);
  assert_eq!(
    version_calls(&rig.cli),
    [
      vec!["version", "--json"],
      vec!["version", "--json", "--check"]
    ]
  );
  assert!(!app.about.checking && app.about.checked);
  let text = plain_text(&app);
  assert!(text.contains("chook 0.2.3 is out"), "{text}");
  assert!(text.contains("will be installed the next time"), "{text}");
  assert!(has_action(&app.ui, "about-release"));
  app.glue.clear();
  app.click("about-release");
  assert_eq!(
    app.glue,
    [GlueRequest::OpenUrl(
      "https://github.com/KRuskowski/chook/releases/tag/v0.2.3".into()
    )]
  );
}

#[test]
fn a_chook_that_cannot_report_its_version_is_said() {
  let mut rig = Rig::new();
  let mut app = App::choose(size(), Vec::new());
  fixed_build(&mut app);
  rig
    .cli
    .answers
    .lock()
    .unwrap()
    .push_back(Ok("chook answered a question instead".into()));
  app.click("settings:about");
  rig.run(&mut app);
  let text = plain_text(&app);
  assert!(text.contains("chook could not be asked"), "{text}");
  assert!(text.contains("older than the app"), "{text}");
  // The app's own facts are there all the same.
  assert!(text.contains("abc1234, 2026-11-30"));
  assert!(app.version_mismatch().is_none());
}

#[test]
fn the_search_finds_about() {
  let mut app = App::choose(size(), Vec::new());
  app.open_settings(Section::Behaviour);
  app.settings_view.as_mut().unwrap().query = "version".into();
  let rows = app.settings_rows();
  assert!(rows.iter().any(|r| r.key == "about"), "no About row");
  app.frame(size(), 0.0);
  assert!(has_action(&app.ui, "cfg-go:about"));
  app.click("cfg-go:about");
  assert_eq!(
    app.settings_view.as_ref().map(|v| v.section),
    Some(Section::About)
  );
  assert!(app.about.loading);
}

/// [`report`] with ten more providers without a key, as a config with
/// every built-in one listed: the list is longer than the window.
fn report_many(keyed: bool) -> Value {
  let mut r = report(keyed);
  let list = r["providers"].as_array_mut().unwrap();
  for name in [
    "anthropic",
    "gemini",
    "mistral",
    "deepseek",
    "groq",
    "xai",
    "openrouter",
    "together",
    "local",
    "spare",
  ] {
    list.push(json!({"name": name, "url": "https://x.example/v1",
      "protocol": "openai", "builtin": true, "model": "m",
      "key": {"needed": true, "available": true, "kind": "env",
              "source": "$K"}}));
  }
  r
}

/// Where the pointer reaches `action` in the window, if anywhere.
fn spot(app: &App, action: &str) -> Option<Vec2> {
  let mut y = 2.0;
  while y < app.size.y {
    let mut x = 2.0;
    while x < app.size.x {
      let p = Vec2::new(x, y);
      if app.hit(p).as_deref() == Some(action) {
        return Some(p);
      }
      x += 4.0;
    }
    y += 4.0;
  }
  None
}

/// The middle of the text field `id`, when the pointer reaches it there.
fn field_spot(app: &App, id: &str) -> Option<Vec2> {
  let b = absolute_bounds(&app.ui, &app.interaction, id)?;
  let p = Vec2::new(b.x + b.width / 2.0, b.y + b.height / 2.0);
  (app.hit(p).as_deref() == Some(id)).then_some(p)
}

/// A click of the mouse at `p`, and the frame after it.
fn press_at(app: &mut App, p: Vec2, clip: &mut MemoryClipboard) {
  app.pointer_move(p);
  app.pointer_down(p, Modifiers::NONE, 1000, clip);
  app.pointer_up(p);
  app.frame(size(), 0.0);
}

/// A click on what `action` names, as a user would (it must be in view).
fn press(app: &mut App, action: &str, clip: &mut MemoryClipboard) {
  let p = spot(app, action).unwrap_or_else(|| {
    panic!("{action} cannot be reached:\n{}", all_text(app))
  });
  press_at(app, p, clip);
}

/// Add a provider › Your own server or gateway, with the pointer.
fn add_own(app: &mut App, clip: &mut MemoryClipboard) {
  press(app, "cfg-add", clip);
  press(app, "cfg-add-own", clip);
}

/// Add a provider › the service `name`, with the pointer.
fn add_service(app: &mut App, name: &str, clip: &mut MemoryClipboard) {
  press(app, "cfg-add", clip);
  press(app, &format!("cfg-add-service:{name}"), clip);
}

/// Whether the button `action` of the tree is greyed (None: no such
/// button).
fn disabled(w: &Widget, action: &str) -> Option<bool> {
  match w {
    Widget::Button {
      action: a,
      disabled,
      ..
    } if a == action => Some(*disabled),
    Widget::Container { children, .. } => {
      children.iter().find_map(|c| disabled(c, action))
    }
    _ => None,
  }
}

/// A click into the text field `id` (it must be in view).
fn click_field(app: &mut App, id: &str, clip: &mut MemoryClipboard) {
  let p = field_spot(app, id)
    .unwrap_or_else(|| panic!("{id} cannot be reached:\n{}", all_text(app)));
  press_at(app, p, clip);
  assert_eq!(app.interaction.focused_id.as_deref(), Some(id));
}

/// What `chook config login --json` prints.
fn login_answer(v: Value) -> Result<String, String> {
  Ok(v.to_string())
}

/// Settings › Providers with `report`, read and laid out.
fn providers_open(rig: &mut Rig, report: Value) -> App {
  *rig.cli.report.lock().unwrap() = report;
  let mut app = App::choose(size(), Vec::new());
  app.open_settings(Section::Providers);
  rig.run(&mut app);
  app.settle();
  app.frame(size(), 0.0);
  app
}

#[test]
fn the_add_form_opens_in_view_below_a_long_list_of_providers() {
  let mut rig = Rig::new();
  let mut app = providers_open(&mut rig, report_many(true));
  let mut clip = MemoryClipboard::new();
  add_own(&mut app, &mut clip);
  // Every part of the form can be reached with the pointer, not only
  // after scrolling.
  for id in [SET_NAME_ID, SET_URL_ID, SET_LOGIN_MODEL_ID] {
    assert!(field_spot(&app, id).is_some(), "{id}");
  }
  for action in ["cfg-key", "cfg-key-paste", "cfg-login-go"] {
    assert!(spot(&app, action).is_some(), "{action}");
  }
  assert_eq!(app.interaction.focused_id.as_deref(), Some(SET_NAME_ID));
  // The same for a new key of a provider near the end of the list.
  app.input(&key(Key::Escape), &mut clip);
  app.input(&key(Key::Escape), &mut clip);
  app.frame(size(), 0.0);
  app.scroll(Vec2::new(500.0, 400.0), 2000.0);
  app.frame(size(), 0.0);
  press(&mut app, "cfg-edit:spare", &mut clip);
  press(&mut app, "cfg-edit-key", &mut clip);
  for action in ["cfg-key", "cfg-key-paste", "cfg-login-go"] {
    assert!(spot(&app, action).is_some(), "{action}");
  }
}

#[test]
fn a_new_server_is_added_with_a_typed_and_pasted_key_then_its_model() {
  let mut rig = Rig::new();
  let mut app = providers_open(&mut rig, report(true));
  let mut clip = MemoryClipboard::new();
  add_own(&mut app, &mut clip);
  click_field(&mut app, SET_NAME_ID, &mut clip);
  typed(&mut app, "mytest", &mut clip);
  click_field(&mut app, SET_URL_ID, &mut clip);
  clip.set_text("http://127.0.0.1:9/v1");
  app.input(&ctrl("v"), &mut clip);
  // The key: typed, the Paste button, Shift+Insert.
  press(&mut app, "cfg-key", &mut clip);
  typed(&mut app, "sk-", &mut clip);
  clip.set_text("  good-SECRET \n");
  press(&mut app, "cfg-key-paste", &mut clip);
  clip.set_text("-2");
  app.input(
    &InputEvent::key(
      Key::Insert,
      Modifiers {
        shift: true,
        ..Modifiers::NONE
      },
    ),
    &mut clip,
  );
  app.frame(size(), 0.0);
  let form = app.settings_view.as_ref().unwrap().login.clone().unwrap();
  assert_eq!(
    (form.provider.as_str(), form.url.as_str(), form.key.as_str()),
    ("mytest", "http://127.0.0.1:9/v1", "sk-good-SECRET-2")
  );
  assert!(!all_text(&app).contains("SECRET"));
  let models: Vec<String> = (0..12).map(|i| format!("model-{i:02}")).collect();
  rig
    .cli
    .answers
    .lock()
    .unwrap()
    .push_back(login_answer(json!({
    "provider": "mytest", "ok": true, "checked": true,
    "url": "http://127.0.0.1:9/v1", "models": models, "stored": "file"})));
  let mut after = report(true);
  after["providers"].as_array_mut().unwrap().push(json!({
    "name": "mytest", "url": "http://127.0.0.1:9/v1", "protocol": "openai",
    "configured": true,
    "key": {"needed": true, "available": true, "kind": "stored-file",
            "source": "stored (file)"}}));
  *rig.cli.report.lock().unwrap() = after.clone();
  press(&mut app, "cfg-login-go", &mut clip);
  rig.run(&mut app);
  let (args, stdin) = rig.cli.changes().last().cloned().unwrap();
  // `work` is the default already: not asked for.
  assert_eq!(
    args,
    [
      "config",
      "login",
      "mytest",
      "--url",
      "http://127.0.0.1:9/v1",
      "--json"
    ]
  );
  assert_eq!(stdin.as_deref(), Some("sk-good-SECRET-2"));
  // Said where the form was, with the list read again.
  let text = all_text(&app);
  assert!(text.contains("Added mytest — 12 models"), "{text}");
  assert!(text.contains("has no default model yet"), "{text}");
  assert!(spot(&app, "cfg-added-done").is_some());
  assert!(app.settings_view.as_ref().unwrap().login.is_none());
  // Adding it ends with its model chosen: Done waits for it.
  assert_eq!(disabled(&app.ui, "cfg-added-done"), Some(true));
  press(&mut app, "cfg-added-done", &mut clip);
  assert!(app.settings_view.as_ref().unwrap().added.is_some());
  // Its circle can be clicked: it asks for the model first.
  assert_eq!(disabled(&app.ui, "cfg-default:mytest"), Some(false));
  // Its model from the list it gave, narrowed by typing.
  assert!(spot(&app, "cfg-added-model:model-00").is_some());
  assert!(text.contains("more; type to narrow the list"), "{text}");
  click_field(&mut app, SET_ADDED_MODEL_ID, &mut clip);
  typed(&mut app, "03", &mut clip);
  app.frame(size(), 0.0);
  assert!(spot(&app, "cfg-added-model:model-00").is_none());
  after["providers"][2]["model"] = json!("model-03");
  *rig.cli.report.lock().unwrap() = after.clone();
  press(&mut app, "cfg-added-model:model-03", &mut clip);
  rig.run(&mut app);
  let (args, _) = rig.cli.changes().last().cloned().unwrap();
  assert_eq!(
    args,
    ["config", "set", "providers.mytest.model", "model-03"]
  );
  // Now it can be the default: its circle in the list.
  assert_eq!(disabled(&app.ui, "cfg-default:mytest"), Some(false));
  assert_eq!(disabled(&app.ui, "cfg-added-done"), Some(false));
  after["providers"][1]["default"] = json!(false);
  after["providers"][2]["default"] = json!(true);
  *rig.cli.report.lock().unwrap() = after;
  press(&mut app, "cfg-default:mytest", &mut clip);
  rig.run(&mut app);
  let (args, _) = rig.cli.changes().last().cloned().unwrap();
  assert_eq!(args, ["config", "set", "default", "mytest"]);
  assert!(all_text(&app).contains("New sessions use "));
  press(&mut app, "cfg-added-done", &mut clip);
  assert!(app.settings_view.as_ref().unwrap().added.is_none());
}

/// The first provider added while none is the default becomes the
/// default at once, also without a model (a session then picks one from
/// its list): left without `default`, the Windows sandbox, which cannot
/// read the key store, once found no provider at all.
#[test]
fn the_first_provider_becomes_the_default_at_once_without_a_model() {
  let mut rig = Rig::new();
  let mut app = providers_open(&mut rig, report(false));
  let mut clip = MemoryClipboard::new();
  add_own(&mut app, &mut clip);
  click_field(&mut app, SET_NAME_ID, &mut clip);
  typed(&mut app, "gateway", &mut clip);
  click_field(&mut app, SET_URL_ID, &mut clip);
  typed(&mut app, "https://llm.example.org/v1", &mut clip);
  press(&mut app, "cfg-key", &mut clip);
  typed(&mut app, "sk-gw", &mut clip);
  rig
    .cli
    .answers
    .lock()
    .unwrap()
    .push_back(login_answer(json!({
    "provider": "gateway", "ok": true, "checked": true,
    "url": "https://llm.example.org/v1", "models": ["a", "b"],
    "stored": "keyring", "default": true})));
  press(&mut app, "cfg-login-go", &mut clip);
  rig.run(&mut app);
  let (args, stdin) = rig.cli.changes().last().cloned().unwrap();
  assert_eq!(
    args,
    [
      "config",
      "login",
      "gateway",
      "--url",
      "https://llm.example.org/v1",
      "--default",
      "--json"
    ]
  );
  assert_eq!(stdin.as_deref(), Some("sk-gw"));
  // It is the default already: choosing its model does not make it so
  // again.
  let added = app.settings_view.as_ref().unwrap().added.clone().unwrap();
  assert!(!added.make_default, "{added:?}");
}

#[test]
fn a_rejected_key_and_an_unreachable_address_are_said_at_the_form() {
  let mut rig = Rig::new();
  let mut app = providers_open(&mut rig, report_many(false));
  let mut clip = MemoryClipboard::new();
  add_own(&mut app, &mut clip);
  typed(&mut app, "mytest", &mut clip);
  app.input(&key(Key::Tab), &mut clip);
  typed(&mut app, "http://127.0.0.1:9/v1", &mut clip);
  let cases = [
    (
      json!({"kind": "rejected", "detail": "HTTP 401: Invalid API key"}),
      "Key rejected (HTTP 401: Invalid API key). Check the key",
    ),
    (
      json!({"kind": "unreachable",
             "detail": "error sending request: Connection refused"}),
      "Address unreachable (error sending request: Connection refused)",
    ),
    (
      json!({"kind": "unexpected", "detail": "HTTP 502: Bad Gateway"}),
      "unexpected answer (HTTP 502: Bad Gateway)",
    ),
  ];
  for (problem, said) in cases {
    rig
      .cli
      .answers
      .lock()
      .unwrap()
      .push_back(login_answer(json!({
      "provider": "mytest", "ok": false, "problem": problem})));
    press(&mut app, "cfg-key", &mut clip);
    typed(&mut app, "sk-x", &mut clip);
    press(&mut app, "cfg-login-go", &mut clip);
    rig.run(&mut app);
    let form = app.settings_view.as_ref().unwrap().login.clone().unwrap();
    assert!(!form.busy && form.key.is_empty());
    // Next to the form, in view.
    let text = all_text(&app);
    assert!(text.contains(said), "{text}");
    assert!(spot(&app, "cfg-login-go").is_some());
  }
  // A chook that fails in words: the words.
  rig
    .cli
    .answers
    .lock()
    .unwrap()
    .push_back(Err("no key on stdin".into()));
  press(&mut app, "cfg-key", &mut clip);
  typed(&mut app, "sk-x", &mut clip);
  press(&mut app, "cfg-login-go", &mut clip);
  rig.run(&mut app);
  assert!(all_text(&app).contains("no key on stdin"));
}

#[test]
fn the_claude_api_is_not_added_as_an_openai_compatible_server() {
  let ant = "pass show claude";
  let mut rig = Rig::new();
  let mut app = providers_open(&mut rig, report_with_claude(ant));
  let mut clip = MemoryClipboard::new();
  add_own(&mut app, &mut clip);
  typed(&mut app, "claude", &mut clip);
  app.input(&key(Key::Tab), &mut clip);
  typed(&mut app, "https://api.anthropic.com/v1", &mut clip);
  app.input(&key(Key::Tab), &mut clip);
  typed(&mut app, "sk-ant-x", &mut clip);
  press(&mut app, "cfg-login-go", &mut clip);
  let form = app.settings_view.as_ref().unwrap().login.clone().unwrap();
  let e = form.error.unwrap();
  assert!(e.contains("Anthropic under Add a provider"), "{e}");
  assert!(rig.cli.changes().is_empty());
}

#[test]
fn a_provider_is_changed_tried_and_removed_from_its_row() {
  let mut rig = Rig::new();
  let mut app = providers_open(&mut rig, report_many(true));
  let mut clip = MemoryClipboard::new();
  // A built-in one: its model and key only, nothing to remove but what
  // chook keeps.
  press(&mut app, "cfg-edit:gemini", &mut clip);
  assert!(field_spot(&app, SET_EDIT_MODEL_ID).is_some());
  assert!(field_spot(&app, SET_EDIT_URL_ID).is_none());
  press(&mut app, "cfg-edit-cancel", &mut clip);
  app.scroll(Vec2::new(500.0, 400.0), -5000.0);
  app.frame(size(), 0.0);
  // One of the file's own: address and model, one setting each.
  press(&mut app, "cfg-edit:work", &mut clip);
  click_field(&mut app, SET_EDIT_URL_ID, &mut clip);
  app.input(&ctrl("a"), &mut clip);
  typed(&mut app, "https://llm.example.org/v1", &mut clip);
  click_field(&mut app, SET_EDIT_MODEL_ID, &mut clip);
  app.input(&ctrl("a"), &mut clip);
  typed(&mut app, "bigger", &mut clip);
  press(&mut app, "cfg-edit-save", &mut clip);
  rig.run(&mut app);
  let (args, _) = rig.cli.changes().last().cloned().unwrap();
  assert_eq!(
    args,
    [
      "config",
      "set",
      "providers.work.url",
      "https://llm.example.org/v1",
      "providers.work.model",
      "bigger"
    ]
  );
  assert!(app.settings_view.as_ref().unwrap().edit.is_none());
  // The default provider's model cannot be emptied: sessions need
  // one (chook 0.2.7 and earlier did not start without it).
  let before = rig.cli.changes().len();
  press(&mut app, "cfg-edit:work", &mut clip);
  click_field(&mut app, SET_EDIT_MODEL_ID, &mut clip);
  app.input(&ctrl("a"), &mut clip);
  app.input(&key(Key::Backspace), &mut clip);
  press(&mut app, "cfg-edit-save", &mut clip);
  rig.run(&mut app);
  assert_eq!(rig.cli.changes().len(), before, "nothing was written");
  let text = all_text(&app);
  assert!(
    text.contains("is the default provider and needs a model"),
    "{text}"
  );
  press(&mut app, "cfg-edit-cancel", &mut clip);
  // Its key tried from its row: the note while the server takes its
  // time, then the status in words; the models for its form, those for
  // embeddings left out.
  press(&mut app, "cfg-check:work", &mut clip);
  app.frame(size(), 3.0);
  assert!(!all_text(&app).contains("Still waiting"));
  app.frame(size(), 3.0);
  assert!(all_text(&app).contains("Still waiting for the server (6 s)"));
  rig
    .cli
    .answers
    .lock()
    .unwrap()
    .push_back(login_answer(json!({
    "provider": "work", "ok": true, "checked": true,
    "models": ["a-big", "big", "bigger", "text-embedding-3"],
    "recommended": "bigger"})));
  rig.run(&mut app);
  let (args, _) = rig.cli.changes().last().cloned().unwrap();
  assert_eq!(args, ["config", "check", "work", "--json"]);
  let text = all_text(&app);
  assert!(text.contains("works · 3 models"), "{text}");
  press(&mut app, "cfg-edit:work", &mut clip);
  // The one chook recommends first, marked so.
  let bigger = spot(&app, "cfg-edit-model:bigger").expect("bigger");
  let other = spot(&app, "cfg-edit-model:a-big").expect("a-big");
  assert!(
    bigger.y <= other.y && bigger.x < other.x,
    "{bigger:?} {other:?}"
  );
  assert!(all_text(&app).contains("bigger · recommended"));
  assert!(!has_action(&app.ui, "cfg-edit-model:text-embedding-3"));
  press(&mut app, "cfg-edit-model:bigger", &mut clip);
  assert_eq!(
    app
      .settings_view
      .as_ref()
      .unwrap()
      .edit
      .as_ref()
      .unwrap()
      .model,
    "bigger"
  );
  press(&mut app, "cfg-edit-cancel", &mut clip);
  // A key that no longer works.
  press(&mut app, "cfg-check:work", &mut clip);
  rig
    .cli
    .answers
    .lock()
    .unwrap()
    .push_back(login_answer(json!({
    "provider": "work", "ok": false,
    "problem": {"kind": "rejected", "detail": "HTTP 401: key expired"}})));
  rig.run(&mut app);
  let text = all_text(&app);
  assert!(text.contains("key rejected"), "{text}");
  assert!(
    text.contains("Key rejected (HTTP 401: key expired)"),
    "{text}"
  );
  // Removed, after asking.
  press(&mut app, "cfg-remove:work", &mut clip);
  assert!(all_text(&app).contains("key chook keeps for it are deleted"));
  press(&mut app, "cfg-remove-yes:work", &mut clip);
  rig.run(&mut app);
  let (args, _) = rig.cli.changes().last().cloned().unwrap();
  assert_eq!(args, ["config", "remove", "work"]);
}

#[test]
fn a_long_key_check_says_that_it_still_waits() {
  let mut rig = Rig::new();
  let mut app = providers_open(&mut rig, report(true));
  let mut clip = MemoryClipboard::new();
  add_service(&mut app, "openai", &mut clip);
  typed(&mut app, "sk-x", &mut clip);
  press(&mut app, "cfg-login-go", &mut clip);
  // The glue has not answered yet: the window's frames go on.
  assert!(app.frame(size(), 2.0));
  assert!(!all_text(&app).contains("Still waiting"));
  app.frame(size(), 4.0);
  let text = all_text(&app);
  assert!(
    text.contains("Still waiting for the server (6 s)"),
    "{text}"
  );
  assert!(spot(&app, "cfg-login-go").is_some());
}

#[test]
fn a_pasted_key_loses_what_came_with_it() {
  assert_eq!(clean_key("  sk-abc \n"), "sk-abc");
  assert_eq!(clean_key("Bearer sk-abc"), "sk-abc");
  assert_eq!(clean_key("\"sk-abc\""), "sk-abc");
  assert_eq!(clean_key("'Bearer sk-abc'"), "sk-abc");
  assert_eq!(clean_key("sk-\"abc"), "sk-\"abc");
  // As sent to chook.
  let mut rig = Rig::new();
  let mut app = providers_open(&mut rig, report(true));
  let mut clip = MemoryClipboard::new();
  add_service(&mut app, "openai", &mut clip);
  clip.set_text("\"sk-quoted\"\n");
  press(&mut app, "cfg-key-paste", &mut clip);
  press(&mut app, "cfg-login-go", &mut clip);
  rig.run(&mut app);
  let (_, stdin) = rig.cli.changes().last().cloned().unwrap();
  assert_eq!(stdin.as_deref(), Some("sk-quoted"));
}

#[test]
fn a_server_without_a_model_list_keeps_the_key_untried_and_says_so() {
  let mut rig = Rig::new();
  let mut app = providers_open(&mut rig, report(true));
  let mut clip = MemoryClipboard::new();
  add_own(&mut app, &mut clip);
  typed(&mut app, "nolist", &mut clip);
  app.input(&key(Key::Tab), &mut clip);
  typed(&mut app, "http://127.0.0.1:9/v1", &mut clip);
  app.input(&key(Key::Tab), &mut clip);
  typed(&mut app, "sk-x", &mut clip);
  rig
    .cli
    .answers
    .lock()
    .unwrap()
    .push_back(login_answer(json!({
    "provider": "nolist", "ok": true, "checked": false, "stored": "file"})));
  press(&mut app, "cfg-login-go", &mut clip);
  rig.run(&mut app);
  let text = all_text(&app);
  assert!(
    text.contains("Added nolist — the key is kept untried: nolist lists no"),
    "{text}"
  );
}

/// The settings of a user who made `test` the default without a model
/// (Settings of 0.2.5 to 0.2.7 let that happen): `test` has a key but no
/// model, `work` is ready (key and model).
fn report_without_model() -> Value {
  let mut r = report(true);
  r["selected"] = json!("test");
  let providers = r["providers"].as_array_mut().unwrap();
  providers[1]["default"] = json!(false);
  providers.push(json!({
    "name": "test", "url": "https://gw.example.com/v1",
    "protocol": "openai", "configured": true, "default": true,
    "key": {"needed": true, "available": true, "kind": "config",
            "source": "config file"}}));
  r
}

/// chook 0.2.7's last words when the default provider has no model.
const NO_MODEL: &str =
  "error: provider `test` has no default model; pass -m (see `chook -l`)";

/// A session whose chook ended with `said`.
fn failed_with(rig: &mut Rig, dir: &Path, said: &str) -> App {
  let mut app = App::session(size(), dir);
  app.outbox();
  app.pump([
    Incoming::Log(said.into()),
    Incoming::Closed("chook serve ended: exit code: 1".into()),
  ]);
  app.frame(size(), 0.0);
  rig.run(&mut app);
  app
}

#[test]
fn a_start_without_a_model_offers_the_providers_models_and_starts_again() {
  let dir = tempfile::tempdir().unwrap();
  let mut rig = Rig::new();
  *rig.cli.report.lock().unwrap() = report_without_model();
  // `chook config models test --json`.
  rig.cli.answers.lock().unwrap().push_back(Ok(
    json!({
    "provider": "test", "ok": true, "listed": true,
    "models": [{"id": "chat-a"}, {"id": "chat-b"},
               {"id": "text-embedding-3"}]})
    .to_string(),
  ));
  let mut clip = MemoryClipboard::new();
  let mut app = failed_with(&mut rig, dir.path(), NO_MODEL);
  assert!(app.model.down());
  assert_eq!(
    app.start_problem(),
    Some(StartProblem::NoModel("test".into()))
  );
  let asked: Vec<Vec<String>> =
    rig.cli.changes().into_iter().map(|(a, _)| a).collect();
  assert!(
    asked.contains(
      &["config", "models", "test", "--json"]
        .map(String::from)
        .to_vec()
    ),
    "{asked:?}"
  );
  let text = all_text(&app);
  assert!(text.contains("chook did not start"), "{text}");
  assert!(text.contains("test has no default model"), "{text}");
  // Its chat models to pick from; Try again and Open Settings stay.
  assert!(spot(&app, "fix-model:chat-a").is_some(), "{text}");
  assert!(spot(&app, "fix-model:chat-b").is_some());
  assert!(!has_action(&app.ui, "fix-model:text-embedding-3"));
  assert!(spot(&app, "fix-use").is_some());
  assert!(spot(&app, "reopen").is_some());
  assert!(spot(&app, "fix-settings").is_some());
  // Nothing chosen: said, nothing written.
  press(&mut app, "fix-use", &mut clip);
  assert!(all_text(&app).contains("choose a model above"));
  assert_eq!(rig.cli.changes().len(), asked.len());
  // Picked, used and remembered: written, then chook starts again.
  press(&mut app, "fix-model:chat-b", &mut clip);
  assert_eq!(app.start_fix.model, "chat-b");
  assert!(app.open_request.is_none());
  press(&mut app, "fix-use", &mut clip);
  rig.run(&mut app);
  let (args, _) = rig.cli.changes().last().cloned().unwrap();
  assert_eq!(args, ["config", "set", "providers.test.model", "chat-b"]);
  let launch = app.open_request.clone().expect("chook starts again");
  assert_eq!(launch.dir, dir.path());
  // The new start shows the session, without the fix.
  app.start_session(dir.path());
  app.pump([line(json!({"jsonrpc": "2.0", "id": 1, "result": {
    "protocol_version": 1, "server_version": "0.2.8",
    "capabilities": {"approvals": true, "helpers": false,
                     "reasoning": false},
    "models": [],
    "status": {"model": "chat-b", "provider": "test", "mode": "ask",
               "tools": true, "busy": false, "helpers": []},
    "sandbox": {"root": dir.path(), "locked": true, "lock": "Landlock",
                "helpers": false}}}))]);
  app.frame(size(), 0.0);
  assert!(app.model.ready());
  assert_eq!(app.model.current_model(), Some("chat-b"));
  assert_eq!(app.start_problem(), None);
  assert!(!has_action(&app.ui, "fix-use"));
}

#[test]
fn the_start_fix_shows_the_recommended_model_first() {
  let dir = tempfile::tempdir().unwrap();
  let mut rig = Rig::new();
  *rig.cli.report.lock().unwrap() = report_without_model();
  rig.cli.answers.lock().unwrap().push_back(Ok(
    json!({
    "provider": "test", "ok": true, "listed": true,
    "models": [{"id": "chat-a"}, {"id": "chat-b", "recommended": true},
               {"id": "text-embedding-3"}]})
    .to_string(),
  ));
  let mut clip = MemoryClipboard::new();
  let mut app = failed_with(&mut rig, dir.path(), NO_MODEL);
  let text = all_text(&app);
  assert!(text.contains("chat-b · recommended"), "{text}");
  assert!(!text.contains("chat-a · recommended"), "{text}");
  let b = spot(&app, "fix-model:chat-b").expect("chat-b");
  let a = spot(&app, "fix-model:chat-a").expect("chat-a");
  assert!(b.y <= a.y && b.x < a.x, "chat-b first: {b:?} {a:?}");
  press(&mut app, "fix-model:chat-b", &mut clip);
  assert_eq!(app.start_fix.model, "chat-b");
}

#[test]
fn a_start_without_a_model_can_go_on_with_another_provider() {
  let dir = tempfile::tempdir().unwrap();
  let mut rig = Rig::new();
  *rig.cli.report.lock().unwrap() = report_without_model();
  // The list cannot be read: a name can still be typed.
  rig.cli.answers.lock().unwrap().push_back(Ok(
    json!({
    "provider": "test", "ok": false, "listed": false,
    "problem": {"kind": "unreachable", "detail": "connection refused"}})
    .to_string(),
  ));
  let mut clip = MemoryClipboard::new();
  let mut app = failed_with(&mut rig, dir.path(), NO_MODEL);
  let text = all_text(&app);
  assert!(text.contains("connection refused"), "{text}");
  assert!(spot(&app, "fix-use").is_some());
  // Another provider that is ready: work (key and model).
  press(&mut app, "fix-others", &mut clip);
  assert!(
    spot(&app, "fix-provider:work").is_some(),
    "{}",
    all_text(&app)
  );
  assert!(!has_action(&app.ui, "fix-provider:openai"), "no key");
  press(&mut app, "fix-provider:work", &mut clip);
  rig.run(&mut app);
  let (args, _) = rig.cli.changes().last().cloned().unwrap();
  assert_eq!(args, ["config", "set", "default", "work"]);
  assert!(app.open_request.is_some());
}

#[test]
fn a_start_with_an_unknown_default_provider_offers_another() {
  let dir = tempfile::tempdir().unwrap();
  let mut rig = Rig::new();
  *rig.cli.report.lock().unwrap() = report(true);
  let mut clip = MemoryClipboard::new();
  let said = "error: line 1: default names unknown provider `tset`; did you \
              mean `test`?";
  let mut app = failed_with(&mut rig, dir.path(), said);
  assert_eq!(
    app.start_problem(),
    Some(StartProblem::Provider(Some("tset".into())))
  );
  let text = all_text(&app);
  assert!(text.contains("The provider tset cannot be used"), "{text}");
  assert!(spot(&app, "fix-provider:work").is_some(), "{text}");
  assert!(spot(&app, "fix-settings").is_some());
  // Open Settings: at the providers.
  press(&mut app, "fix-settings", &mut clip);
  assert_eq!(
    app.settings_view.as_ref().map(|v| v.section),
    Some(Section::Providers)
  );
}

#[test]
fn a_failed_start_without_a_known_cause_keeps_its_buttons() {
  let dir = tempfile::tempdir().unwrap();
  let mut rig = Rig::new();
  let app = failed_with(&mut rig, dir.path(), "error: disk full");
  assert_eq!(app.start_problem(), None);
  assert!(!has_action(&app.ui, "fix-use"));
  assert!(has_action(&app.ui, "reopen"));
  assert!(has_action(&app.ui, "fix-settings"));
}

#[test]
fn making_a_provider_without_a_model_the_default_asks_for_its_model() {
  let mut rig = Rig::new();
  let mut r = report(true);
  r["providers"].as_array_mut().unwrap().push(json!({
    "name": "gw", "url": "https://gw.example.com/v1", "protocol": "openai",
    "configured": true,
    "key": {"needed": true, "available": true, "kind": "config",
            "source": "config file"}}));
  *rig.cli.report.lock().unwrap() = r;
  let mut app = App::choose(size(), Vec::new());
  app.open_settings(Section::Providers);
  rig.run(&mut app);
  // Its key is tried for its models when its circle is clicked.
  rig
    .cli
    .answers
    .lock()
    .unwrap()
    .push_back(login_answer(json!({
    "provider": "gw", "ok": true, "checked": true,
    "models": ["gw-chat", "gw-embed-1"]})));
  assert_eq!(disabled(&app.ui, "cfg-default:gw"), Some(false));
  click(&mut app, "cfg-default:gw");
  rig.run(&mut app);
  let edit = app.settings_view.as_ref().unwrap().edit.clone().unwrap();
  assert_eq!(edit.provider, "gw");
  assert!(edit.then_default);
  let text = all_text(&app);
  assert!(text.contains("Choose gw's model first"), "{text}");
  assert!(text.contains("Save and make default"), "{text}");
  // Not without a model.
  let before = rig.cli.changes().len();
  click(&mut app, "cfg-edit-save");
  rig.run(&mut app);
  assert_eq!(rig.cli.changes().len(), before);
  assert!(all_text(&app).contains("choose gw's model first"));
  // Picked from its list: model and default in one go.
  assert!(has_action(&app.ui, "cfg-edit-model:gw-chat"));
  click(&mut app, "cfg-edit-model:gw-chat");
  click(&mut app, "cfg-edit-save");
  rig.run(&mut app);
  let (args, _) = rig.cli.changes().last().cloned().unwrap();
  assert_eq!(
    args,
    [
      "config",
      "set",
      "providers.gw.model",
      "gw-chat",
      "default",
      "gw"
    ]
  );
}

/// A click on `action` without the pointer (the row may be out of
/// view), then a frame.
fn click(app: &mut App, action: &str) {
  assert!(app.click(action), "{action}");
  app.frame(size(), 0.0);
}
