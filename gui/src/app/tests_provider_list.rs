//! Settings › Providers against a fake `chook` that keeps a config file
//! of its own (shaped like a real user's: a company gateway as the
//! default with a key file, Claude with a key command, a server without
//! key or model, one with a stored key; no keys in the environment),
//! driven through the same loop as the window (`Jobs::pump`): what the
//! list shows always comes from `chook config show --json` after the
//! change.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::*;
use crate::glue::{ChookCli, Jobs};
use crate::picker::{Picked, Picker};
use gloomy_core::clipboard::MemoryClipboard;
use serde_json::{Value, json};

fn size() -> Vec2 {
  Vec2::new(1100.0, 700.0)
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

/// A provider of the fake config.
#[derive(Debug, Clone)]
struct Prov {
  name: String,
  url: String,
  model: Option<String>,
  builtin: bool,
  /// The config file has its section.
  configured: bool,
  /// Where its key comes from (kind, source); none: no key.
  key: Option<(String, String)>,
  /// It takes a key.
  needed: bool,
}

impl Prov {
  fn builtin(name: &str, url: &str, model: Option<&str>) -> Prov {
    Prov {
      name: name.into(),
      url: url.into(),
      model: model.map(Into::into),
      builtin: true,
      configured: false,
      key: None,
      needed: name != "ollama",
    }
  }
}

/// The fake's config file and stored keys.
#[derive(Debug, Clone)]
struct Config {
  providers: Vec<Prov>,
  default: Option<String>,
}

/// A `chook` that keeps its config in memory and answers `config show`,
/// `set`, `unset`, `login`, `remove`, `check` and `models` from it.
struct FakeChook {
  config: Mutex<Config>,
  calls: Mutex<Vec<Vec<String>>>,
  /// Providers whose check fails: the kind and the details.
  failing: Mutex<HashMap<String, (String, String)>>,
}

/// The built-in providers, none set up.
fn builtins() -> Vec<Prov> {
  [
    ("openai", "https://api.openai.com/v1", Some("gpt-6-luna")),
    (
      "anthropic",
      "https://api.anthropic.com",
      Some("claude-opus-5-5"),
    ),
    (
      "gemini",
      "https://generativelanguage.googleapis.com/v1beta/openai",
      Some("gemini-flash-latest"),
    ),
    (
      "mistral",
      "https://api.mistral.ai/v1",
      Some("mistral-small-latest"),
    ),
    (
      "deepseek",
      "https://api.deepseek.com",
      Some("deepseek-flash"),
    ),
    (
      "groq",
      "https://api.groq.com/openai/v1",
      Some("openai/gpt-oss-120b"),
    ),
    ("xai", "https://api.x.ai/v1", Some("grok-4.3")),
    ("openrouter", "https://openrouter.ai/api/v1", None),
    ("together", "https://api.together.ai/v1", None),
    ("ollama", "http://localhost:11434/v1", None),
  ]
  .into_iter()
  .map(|(n, u, m)| Prov::builtin(n, u, m))
  .collect()
}

/// A config like a real user's: `work` (the default, key file),
/// `anthropic` (key command), `a1` (no key, no model) and `a2` (a key
/// chook keeps in a file).
fn users_config() -> Config {
  let mut providers = builtins();
  let claude = providers
    .iter_mut()
    .find(|p| p.name == "anthropic")
    .unwrap();
  claude.configured = true;
  claude.key = Some((
    "command".into(),
    "`ant auth print-credentials --format key`".into(),
  ));
  let own = |name: &str, url: &str, model: Option<&str>, key| Prov {
    name: name.into(),
    url: url.into(),
    model: model.map(Into::into),
    builtin: false,
    configured: true,
    key,
    needed: true,
  };
  providers.push(own(
    "work",
    "https://llm.example.com/v1",
    Some("big-model"),
    Some(("file".into(), "~/keys/work.txt".into())),
  ));
  providers.push(own("a1", "https://a1.example.net/v1", None, None));
  providers.push(own(
    "a2",
    "https://a2.example.net/v1",
    Some("m2"),
    Some(("stored-file".into(), "stored (file)".into())),
  ));
  Config {
    providers,
    default: Some("work".into()),
  }
}

fn models_of(name: &str) -> Vec<String> {
  let n = if name == "work" { 19 } else { 3 };
  (0..n).map(|i| format!("{name}-model-{i:02}")).collect()
}

impl FakeChook {
  fn new(config: Config) -> Arc<FakeChook> {
    Arc::new(FakeChook {
      config: Mutex::new(config),
      calls: Mutex::new(Vec::new()),
      failing: Mutex::new(HashMap::new()),
    })
  }

  fn config(&self) -> Config {
    self.config.lock().unwrap().clone()
  }

  /// The providers the config file has a section for.
  fn sections(&self) -> Vec<String> {
    self
      .config()
      .providers
      .iter()
      .filter(|p| p.configured)
      .map(|p| p.name.clone())
      .collect()
  }

  /// The calls other than `config show`.
  fn changes(&self) -> Vec<Vec<String>> {
    self
      .calls
      .lock()
      .unwrap()
      .iter()
      .filter(|a| a.get(1).map(String::as_str) != Some("show"))
      .cloned()
      .collect()
  }

  fn shows(&self) -> usize {
    self
      .calls
      .lock()
      .unwrap()
      .iter()
      .filter(|a| a.get(1).map(String::as_str) == Some("show"))
      .count()
  }

  fn report(c: &Config) -> Value {
    let providers: Vec<Value> = c
      .providers
      .iter()
      .map(|p| {
        let available = !p.needed || p.key.is_some();
        let (kind, source) = match (&p.key, p.needed) {
          (_, false) => ("none".to_string(), "no key needed".to_string()),
          (Some((k, s)), true) => (k.clone(), s.clone()),
          (None, true) => ("none".into(), "$KEY".into()),
        };
        json!({
          "name": p.name, "url": p.url,
          "protocol": if p.name == "anthropic" { "anthropic" }
                      else { "openai" },
          "builtin": p.builtin, "configured": p.configured,
          "model": p.model,
          "default": c.default.as_deref() == Some(p.name.as_str()),
          "key": {"needed": p.needed, "available": available,
                  "kind": kind, "source": source,
                  "note": if available { Value::Null }
                          else { json!("not set") }}
        })
      })
      .collect();
    json!({
      "file": "/home/me/.config/chook/config.toml", "exists": true,
      "selected": c.default, "providers": providers,
      "settings": [{"key": "default", "kind": "text",
                    "value": c.default}]
    })
  }

  fn set(c: &mut Config, key: &str, value: Option<&str>) {
    if key == "default" {
      c.default = value.map(Into::into);
      return;
    }
    let mut parts = key.splitn(3, '.');
    let (Some("providers"), Some(name), Some(field)) =
      (parts.next(), parts.next(), parts.next())
    else {
      return;
    };
    if !c.providers.iter().any(|p| p.name == name) {
      c.providers.push(Prov {
        name: name.into(),
        url: String::new(),
        model: None,
        builtin: false,
        configured: true,
        key: None,
        needed: true,
      });
    }
    let p = c.providers.iter_mut().find(|p| p.name == name).unwrap();
    p.configured = true;
    match field {
      "url" => p.url = value.unwrap_or_default().into(),
      "model" => p.model = value.map(Into::into),
      "auth" => p.needed = value != Some("none"),
      _ => {}
    }
  }
}

impl ChookCli for FakeChook {
  fn run(
    &self,
    args: &[String],
    stdin: Option<&str>,
  ) -> Result<String, String> {
    self.calls.lock().unwrap().push(args.to_vec());
    let a: Vec<&str> = args.iter().map(String::as_str).collect();
    let mut c = self.config.lock().unwrap();
    match a.as_slice() {
      ["config", "show", "--json"] => Ok(Self::report(&c).to_string()),
      ["config", "set", rest @ ..] => {
        for kv in rest.chunks(2) {
          Self::set(&mut c, kv[0], Some(kv[1]));
        }
        Ok(String::new())
      }
      ["config", "unset", keys @ ..] => {
        for k in keys {
          Self::set(&mut c, k, None);
        }
        Ok(String::new())
      }
      ["config", "remove", name] => {
        let Some(i) = c.providers.iter().position(|p| p.name == *name) else {
          return Err(format!("there is no provider `{name}`"));
        };
        if c.providers[i].builtin {
          let fresh = builtins().into_iter().find(|p| p.name == *name);
          c.providers[i] = fresh.unwrap();
        } else {
          c.providers.remove(i);
        }
        if c.default.as_deref() == Some(*name) {
          c.default = None;
        }
        Ok(format!("Removed [providers.{name}]\n"))
      }
      ["config", "login", name, rest @ ..] => {
        let key = stdin.unwrap_or("").trim();
        if key == "bad" {
          return Ok(
            json!({"provider": name, "ok": false,
                   "problem": {"kind": "rejected",
                               "detail": "HTTP 401: invalid key"}})
            .to_string(),
          );
        }
        let mut url = None;
        let mut model = None;
        let mut default = false;
        let mut it = rest.iter();
        while let Some(x) = it.next() {
          match *x {
            "--url" => url = it.next().copied(),
            "--model" => model = it.next().copied(),
            "--default" => default = true,
            _ => {}
          }
        }
        if let Some(u) = url {
          Self::set(&mut c, &format!("providers.{name}.url"), Some(u));
        }
        if let Some(m) = model {
          Self::set(&mut c, &format!("providers.{name}.model"), Some(m));
        }
        if default {
          c.default = Some(name.to_string());
        }
        let p = c.providers.iter_mut().find(|p| p.name == *name);
        let Some(p) = p else {
          return Err(format!("there is no provider `{name}`"));
        };
        p.key = Some(("stored-file".into(), "stored (file)".into()));
        Ok(
          json!({"provider": name, "ok": true, "checked": true,
                 "models": models_of(name), "stored": "file",
                 "url": p.url, "model": p.model})
          .to_string(),
        )
      }
      ["config", "check", name, "--json"] => {
        if let Some((kind, detail)) = self.failing.lock().unwrap().get(*name) {
          return Ok(
            json!({"provider": name, "ok": false,
                   "problem": {"kind": kind, "detail": detail}})
            .to_string(),
          );
        }
        let p = c.providers.iter().find(|p| p.name == *name);
        Ok(
          match p {
            Some(p) if p.key.is_some() || !p.needed => {
              json!({"provider": name, "ok": true, "checked": true,
                   "models": models_of(name)})
            }
            _ => json!({"provider": name, "ok": false,
                      "problem": {"kind": "refused",
                                  "detail": "no key"}}),
          }
          .to_string(),
        )
      }
      ["config", "models", name, "--json"] => Ok(
        json!({"provider": name, "ok": true, "listed": true,
               "models": models_of(name)
                 .iter().map(|m| json!({"id": m})).collect::<Vec<_>>()})
        .to_string(),
      ),
      _ => Err(format!("unexpected: {args:?}")),
    }
  }
}

/// The window: the app, its jobs, the fake chook.
struct Window {
  app: App,
  jobs: Jobs,
  chook: Arc<FakeChook>,
  size: Vec2,
  clip: MemoryClipboard,
}

impl Window {
  /// Settings › Providers open on `chook`'s config at 1100 × 700, read
  /// and laid out.
  fn open(config: Config) -> Window {
    Window::on(
      FakeChook::new(config),
      App::choose(size(), Vec::new()),
      size(),
    )
  }

  /// [`Window::open`] with `app` in a window of `size`.
  fn on(chook: Arc<FakeChook>, app: App, size: Vec2) -> Window {
    let jobs =
      Jobs::new(Arc::new(NoPicker), chook.clone(), crate::rpc::no_wake());
    let mut w = Window {
      app,
      jobs,
      chook,
      size,
      clip: MemoryClipboard::new(),
    };
    w.app.load_config();
    w.app.open_settings(Section::Providers);
    w.settle();
    w
  }

  /// The app started anew on the same config.
  fn restart(self) -> Window {
    Window::on(self.chook, App::choose(size(), Vec::new()), size())
  }

  /// What the window's loop does until every job came back: pump the
  /// jobs (requests that are the window's own are dropped here, none
  /// are expected), lay out.
  fn settle(&mut self) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
      let _ = self.jobs.pump(&mut self.app);
      self.app.frame(self.size, 0.0);
      if self.jobs.idle() && self.app.glue.is_empty() {
        break;
      }
      assert!(Instant::now() < deadline, "the jobs never finished");
      std::thread::sleep(Duration::from_millis(2));
    }
    self.app.settle();
    self.app.frame(self.size, 0.0);
  }

  /// Where the pointer reaches `action`, if anywhere in the window.
  fn spot(&self, action: &str) -> Option<Vec2> {
    let mut y = 2.0;
    while y < self.size.y {
      let mut x = 2.0;
      while x < self.size.x {
        let p = Vec2::new(x, y);
        if self.app.hit(p).as_deref() == Some(action) {
          return Some(p);
        }
        x += 4.0;
      }
      y += 4.0;
    }
    None
  }

  /// A click on what `action` names, as a user would: it must be drawn
  /// and in view.
  fn press(&mut self, action: &str) {
    let p = self.spot(action).unwrap_or_else(|| {
      panic!("{action} cannot be reached:\n{}", self.text())
    });
    self.app.pointer_move(p);
    self
      .app
      .pointer_down(p, Modifiers::NONE, 1000, &mut self.clip);
    self.app.pointer_up(p);
    self.app.frame(self.size, 0.0);
  }

  /// A click into the text field `id` (in view), then `text` typed.
  fn type_into(&mut self, id: &str, text: &str) {
    let b = absolute_bounds(&self.app.ui, &self.app.interaction, id)
      .unwrap_or_else(|| panic!("no field {id}:\n{}", self.text()));
    let p = Vec2::new(b.x + b.width / 2.0, b.y + b.height / 2.0);
    assert_eq!(self.app.hit(p).as_deref(), Some(id), "{id} not in view");
    self.app.pointer_move(p);
    self
      .app
      .pointer_down(p, Modifiers::NONE, 1000, &mut self.clip);
    self.app.pointer_up(p);
    for c in text.chars() {
      self.app.input(&InputEvent::typed(c), &mut self.clip);
    }
    self.app.frame(self.size, 0.0);
  }

  fn key(&mut self, k: Key, mods: Modifiers) {
    self.app.input(&InputEvent::key(k, mods), &mut self.clip);
    self.app.frame(self.size, 0.0);
  }

  /// The names of the providers the report has.
  fn reported(&self) -> Vec<String> {
    let r = self.app.config.report.as_ref().expect("a report");
    r.providers.iter().map(|p| p.name.clone()).collect()
  }

  /// The providers the list shows as rows, top to bottom.
  fn rows(&self) -> Vec<String> {
    let mut out = Vec::new();
    ids(&self.app.ui, "provider-row:", &mut out);
    out
  }

  /// The text of the row of `name`.
  fn row_text(&self, name: &str) -> String {
    let id = format!("provider-row:{name}");
    let mut s = String::new();
    if let Some(w) = find_id(&self.app.ui, &id) {
      texts(w, &mut s);
    }
    s
  }

  fn text(&self) -> String {
    let mut s = String::new();
    texts(&self.app.ui, &mut s);
    s
  }

  fn has(&self, action: &str) -> bool {
    has_action(&self.app.ui, action)
  }

  /// The button that has the keys.
  fn focus(&self) -> Option<String> {
    self
      .app
      .settings_view
      .as_ref()
      .and_then(|v| v.focus.clone())
  }
}

/// The ids under `prefix` of the tree's containers, in order.
fn ids(w: &Widget, prefix: &str, out: &mut Vec<String>) {
  if let Widget::Container { id, children, .. } = w {
    if let Some(rest) = id.as_deref().and_then(|i| i.strip_prefix(prefix)) {
      out.push(rest.to_string());
    }
    for c in children {
      ids(c, prefix, out);
    }
  }
}

fn find_id<'a>(w: &'a Widget, want: &str) -> Option<&'a Widget> {
  match w {
    Widget::Container { id, .. } if id.as_deref() == Some(want) => Some(w),
    Widget::Container { children, .. } => {
      children.iter().find_map(|c| find_id(c, want))
    }
    _ => None,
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

/// The text of every label, button, field and Markdown of the tree.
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

/// The providers the list should show for the fake's config now: those
/// of the file, the default and those with a key.
fn expected_rows(chook: &FakeChook) -> Vec<String> {
  let c = chook.config();
  c.providers
    .iter()
    .filter(|p| {
      p.configured
        || c.default.as_deref() == Some(p.name.as_str())
        || (p.needed && p.key.is_some())
    })
    .map(|p| p.name.clone())
    .collect()
}

#[test]
fn only_the_users_providers_are_listed_the_others_are_in_the_chooser() {
  let mut w = Window::open(users_config());
  assert_eq!(w.rows(), ["anthropic", "work", "a1", "a2"]);
  // No row, no button for a built-in provider without a key.
  for name in ["openai", "gemini", "mistral", "groq", "ollama"] {
    assert!(!w.has(&format!("cfg-edit:{name}")), "{name}");
    assert!(!w.has(&format!("cfg-login:{name}")), "{name}");
  }
  // Claude is named as the service it is.
  assert!(w.row_text("anthropic").contains("Claude"));
  assert!(
    w.row_text("anthropic")
      .contains("key from your ant sign-in")
  );
  assert!(w.row_text("work").contains("llm.example.com/v1"));
  assert!(w.row_text("work").contains("big-model"));
  assert!(w.row_text("work").contains("· default"));
  assert!(w.row_text("a1").contains("no model yet"));
  // The chooser: the own server, and the services not in the list.
  assert!(!w.has("cfg-add-own"));
  w.press("cfg-add");
  assert!(w.spot("cfg-add-own").is_some());
  for name in [
    "openai",
    "gemini",
    "mistral",
    "deepseek",
    "groq",
    "xai",
    "openrouter",
    "together",
    "ollama",
  ] {
    let action = format!("cfg-add-service:{name}");
    assert!(w.has(&action), "{action}:\n{}", w.text());
  }
  assert!(!w.has("cfg-add-service:anthropic"));
  let text = w.text();
  assert!(text.contains("Your own server or gateway"), "{text}");
  assert!(text.contains("Google Gemini"), "{text}");
  // Still only his rows.
  assert_eq!(w.rows(), ["anthropic", "work", "a1", "a2"]);
  // Esc closes the chooser.
  w.key(Key::Escape, Modifiers::NONE);
  assert!(!w.has("cfg-add-own"));
  assert!(w.app.settings_view.is_some());
}

#[test]
fn a_removed_provider_leaves_the_file_and_the_list() {
  let mut w = Window::open(users_config());
  assert!(w.rows().contains(&"a2".to_string()));
  w.press("cfg-remove:a2");
  let text = w.text();
  assert!(text.contains("Remove **a2**?"), "{text}");
  // Asked first: nothing is removed yet.
  assert!(w.chook.sections().contains(&"a2".to_string()));
  w.press("cfg-remove-yes:a2");
  // While chook works the row is greyed, its buttons gone.
  assert!(
    w.row_text("a2").contains("Removing…"),
    "{}",
    w.row_text("a2")
  );
  assert!(!w.has("cfg-edit:a2"));
  w.settle();
  assert!(!w.chook.sections().contains(&"a2".to_string()));
  assert!(
    !w.reported().contains(&"a2".to_string()),
    "the report still has a2 after {} reads: {:?}",
    w.chook.shows(),
    w.chook.changes()
  );
  assert_eq!(w.rows(), ["anthropic", "work", "a1"]);
  assert!(!w.has("cfg-edit:a2"));
  assert!(w.text().contains("a2 is removed from your config file"));
  // And it stays gone after the app starts anew.
  let w = w.restart();
  assert_eq!(w.rows(), ["anthropic", "work", "a1"]);
}

#[test]
fn keep_it_keeps_the_provider() {
  let mut w = Window::open(users_config());
  w.press("cfg-remove:a1");
  w.press("cfg-remove-no");
  w.settle();
  assert_eq!(w.rows(), ["anthropic", "work", "a1", "a2"]);
  assert!(w.chook.changes().iter().all(|c| c[1] != "remove"));
}

#[test]
fn an_added_server_appears_at_once_and_after_a_restart() {
  let mut w = Window::open(users_config());
  w.press("cfg-add");
  w.press("cfg-add-own");
  w.type_into(SET_NAME_ID, "a3");
  w.type_into(SET_URL_ID, "https://a3.example.net/v1");
  w.press("cfg-key");
  w.clip.set_text("  sk-a3-0123456789\n");
  w.press("cfg-key-paste");
  w.type_into(SET_LOGIN_MODEL_ID, "a3-model-01");
  w.press("cfg-login-go");
  w.settle();
  let login = w.chook.changes().last().cloned().unwrap();
  assert_eq!(
    login,
    [
      "config",
      "login",
      "a3",
      "--url",
      "https://a3.example.net/v1",
      "--model",
      "a3-model-01",
      "--json"
    ]
  );
  assert_eq!(w.rows(), ["anthropic", "work", "a1", "a2", "a3"]);
  let row = w.row_text("a3");
  assert!(row.contains("works · 3 models"), "{row}");
  assert!(row.contains("key in a private file"), "{row}");
  assert!(w.text().contains("Added a3 — 3 models"));
  let w = w.restart();
  assert_eq!(w.rows(), ["anthropic", "work", "a1", "a2", "a3"]);
}

#[test]
fn a_known_service_asks_only_for_its_key() {
  let mut w = Window::open(users_config());
  w.press("cfg-add");
  w.press("cfg-add-service:openai");
  let text = w.text();
  assert!(text.contains("Add OpenAI"), "{text}");
  // No name, no address: chook knows them.
  assert!(
    absolute_bounds(&w.app.ui, &w.app.interaction, SET_NAME_ID).is_none()
  );
  assert!(absolute_bounds(&w.app.ui, &w.app.interaction, SET_URL_ID).is_none());
  assert_eq!(w.app.interaction.focused_id.as_deref(), Some(SET_KEY_ID));
  for c in "sk-openai-0123".chars() {
    w.app.input(&InputEvent::typed(c), &mut w.clip);
  }
  w.press("cfg-login-go");
  w.settle();
  assert_eq!(
    w.chook.changes().last().unwrap(),
    &["config", "login", "openai", "--json"]
  );
  assert_eq!(w.rows(), ["openai", "anthropic", "work", "a1", "a2"]);
  assert!(w.row_text("openai").contains("OpenAI"));
  // No longer offered in the chooser.
  w.press("cfg-added-done");
  w.press("cfg-add");
  assert!(!w.has("cfg-add-service:openai"));
  assert!(w.has("cfg-add-service:gemini"));
}

#[test]
fn anthropic_from_the_chooser_offers_the_ant_sign_in() {
  let mut config = users_config();
  let claude = config
    .providers
    .iter_mut()
    .find(|p| p.name == "anthropic")
    .unwrap();
  *claude = Prov::builtin(
    "anthropic",
    "https://api.anthropic.com",
    Some("claude-opus-5-5"),
  );
  let mut w = Window::open(config);
  assert_eq!(w.rows(), ["work", "a1", "a2"]);
  w.press("cfg-add");
  w.press("cfg-add-service:anthropic");
  assert!(w.text().contains("Add Anthropic (Claude)"));
  assert!(w.spot("cfg-ant:anthropic").is_some());
  assert!(w.spot("cfg-key").is_some());
}

#[test]
fn a_local_server_needs_its_address_not_a_key() {
  let mut w = Window::open(users_config());
  w.press("cfg-add");
  w.press("cfg-add-service:ollama");
  assert!(w.spot("cfg-key").is_none());
  let url = absolute_bounds(&w.app.ui, &w.app.interaction, SET_URL_ID);
  assert!(url.is_some());
  w.press("cfg-login-go");
  w.settle();
  assert_eq!(
    w.chook.changes().last().unwrap(),
    &[
      "config",
      "set",
      "providers.ollama.url",
      "http://localhost:11434/v1"
    ]
  );
  assert!(w.rows().contains(&"ollama".to_string()));
  assert!(w.row_text("ollama").contains("no key needed"));
}

#[test]
fn the_default_is_set_by_clicking_its_circle() {
  let mut w = Window::open(users_config());
  w.press("cfg-default:a2");
  assert!(w.row_text("a2").contains("Making it the default…"));
  w.settle();
  assert_eq!(w.chook.config().default.as_deref(), Some("a2"));
  assert!(w.row_text("a2").contains("· default"));
  assert!(!w.row_text("work").contains("· default"));
  assert!(w.text().contains("a2 is the default now"), "{}", w.text());
  let r = w.app.config.report.as_ref().unwrap();
  assert_eq!(r.selected.as_deref(), Some("a2"));
  // a1 has neither a key nor a model: its circle does nothing, and
  // says why.
  let before = w.chook.changes().len();
  w.press("cfg-default:a1");
  w.settle();
  assert_eq!(w.chook.changes().len(), before);
  assert_eq!(w.chook.config().default.as_deref(), Some("a2"));
  w.app.settings_tooltips();
  assert!(
    w.app
      .tooltips
      .text_for("cfg-default:a1")
      .is_some_and(|t| t.contains("needs a key and a model"))
  );
}

#[test]
fn status_chips_say_in_words_what_is_known() {
  let mut w = Window::open(users_config());
  assert!(w.row_text("work").contains("not checked yet"));
  assert!(w.row_text("a1").contains("no key"));
  assert!(w.row_text("a1").contains("Edit › New key"));
  // a1 has nothing to try.
  assert!(!w.has("cfg-check:a1"));
  w.press("cfg-check:work");
  assert!(w.row_text("work").contains("checking…"));
  w.settle();
  assert!(w.row_text("work").contains("works · 19 models"));
  w.chook.failing.lock().unwrap().insert(
    "a2".into(),
    ("rejected".into(), "HTTP 401: key expired".into()),
  );
  w.press("cfg-check:a2");
  w.settle();
  let row = w.row_text("a2");
  assert!(row.contains("key rejected"), "{row}");
  assert!(
    row.contains("Key rejected (HTTP 401: key expired)"),
    "{row}"
  );
  w.chook.failing.lock().unwrap().insert(
    "anthropic".into(),
    ("unreachable".into(), "connection refused".into()),
  );
  w.press("cfg-check:anthropic");
  w.settle();
  let row = w.row_text("anthropic");
  assert!(row.contains("unreachable"), "{row}");
  assert!(
    row.contains("Address unreachable (connection refused)"),
    "{row}"
  );
  // A changed address forgets what was known of the old one.
  w.press("cfg-edit:work");
  w.type_into(SET_EDIT_URL_ID, "");
  w.key(Key::Character("a".into()), Modifiers::CTRL);
  for c in "https://llm2.example.com/v1".chars() {
    w.app.input(&InputEvent::typed(c), &mut w.clip);
  }
  w.press("cfg-edit-save");
  w.settle();
  assert!(w.row_text("work").contains("llm2.example.com"));
  assert!(w.row_text("work").contains("not checked yet"));
}

/// A change made in the window.
type Step = Box<dyn Fn(&mut Window)>;

#[test]
fn the_list_is_rebuilt_from_the_report_after_every_change() {
  let mut w = Window::open(users_config());
  let mut shows = w.chook.shows();
  // Each change, whatever it is, is followed by a read of the settings,
  // and the list is what that read says, also about what changed
  // behind the app's back (another program wrote the file).
  let steps: Vec<(&str, Step)> = vec![
    (
      "default",
      Box::new(|w: &mut Window| w.press("cfg-default:a2")),
    ),
    (
      "edit",
      Box::new(|w: &mut Window| {
        w.press("cfg-edit:a1");
        w.type_into(SET_EDIT_MODEL_ID, "m1");
        w.press("cfg-edit-save");
      }),
    ),
    (
      "remove",
      Box::new(|w: &mut Window| {
        w.press("cfg-remove:a1");
        w.press("cfg-remove-yes:a1");
      }),
    ),
    (
      "add",
      Box::new(|w: &mut Window| {
        w.press("cfg-add");
        w.press("cfg-add-own");
        w.type_into(SET_NAME_ID, "a4");
        w.type_into(SET_URL_ID, "https://a4.example.net/v1");
        w.press("cfg-key");
        for c in "sk-4".chars() {
          w.app.input(&InputEvent::typed(c), &mut w.clip);
        }
        w.press("cfg-login-go");
      }),
    ),
  ];
  for (i, (what, step)) in steps.iter().enumerate() {
    // Another program adds a provider to the file meanwhile.
    {
      let mut c = w.chook.config.lock().unwrap();
      c.providers.push(Prov {
        name: format!("other{i}"),
        url: "https://other.example.net/v1".into(),
        model: Some("x".into()),
        builtin: false,
        configured: true,
        key: None,
        needed: true,
      });
    }
    step(&mut w);
    w.settle();
    assert!(
      w.chook.shows() > shows,
      "{what}: the settings were not read"
    );
    shows = w.chook.shows();
    assert_eq!(w.rows(), expected_rows(&w.chook), "{what}");
    assert!(
      w.app.settings_view.as_ref().unwrap().busy.is_empty(),
      "{what}: a row stayed greyed"
    );
  }
  assert_eq!(w.chook.config().default.as_deref(), Some("a2"));
}

#[test]
fn the_list_is_used_with_the_keyboard() {
  let mut w = Window::open(users_config());
  // Tab goes through the rows' buttons in order.
  // Add a provider first, then the rows' buttons in order.
  w.key(Key::Tab, Modifiers::NONE);
  assert_eq!(w.focus().as_deref(), Some("cfg-add"));
  w.key(Key::Tab, Modifiers::NONE);
  assert_eq!(w.focus().as_deref(), Some("cfg-default:anthropic"));
  w.key(Key::Tab, Modifiers::NONE);
  assert_eq!(w.focus().as_deref(), Some("cfg-edit:anthropic"));
  w.key(Key::Tab, Modifiers::SHIFT);
  assert_eq!(w.focus().as_deref(), Some("cfg-default:anthropic"));
  // Shift+Tab from the first goes round to the last.
  w.key(Key::Tab, Modifiers::SHIFT);
  w.key(Key::Tab, Modifiers::SHIFT);
  assert_eq!(w.focus().as_deref(), Some("cfg-remove:a2"));
  // To a2's Remove, Enter asks, Enter removes.
  for _ in 0..40 {
    if w.focus().as_deref() == Some("cfg-remove:a2") {
      break;
    }
    w.key(Key::Tab, Modifiers::NONE);
  }
  assert_eq!(w.focus().as_deref(), Some("cfg-remove:a2"));
  w.key(Key::Enter, Modifiers::NONE);
  assert_eq!(w.focus().as_deref(), Some("cfg-remove-yes:a2"));
  w.key(Key::Enter, Modifiers::NONE);
  w.settle();
  assert_eq!(w.rows(), ["anthropic", "work", "a1"]);
  // The chooser from the keyboard; Esc closes it.
  for _ in 0..40 {
    if w.focus().as_deref() == Some("cfg-add") {
      break;
    }
    w.key(Key::Tab, Modifiers::NONE);
  }
  w.key(Key::Enter, Modifiers::NONE);
  assert_eq!(w.focus().as_deref(), Some("cfg-add-own"));
  w.key(Key::Tab, Modifiers::NONE);
  assert_eq!(w.focus().as_deref(), Some("cfg-add-service:openai"));
  w.key(Key::Enter, Modifiers::NONE);
  assert_eq!(w.app.interaction.focused_id.as_deref(), Some(SET_KEY_ID));
  // Esc: back to the chooser, then closed.
  w.key(Key::Escape, Modifiers::NONE);
  assert!(w.has("cfg-add-own"));
  w.key(Key::Escape, Modifiers::NONE);
  assert!(!w.has("cfg-add-own"));
  assert!(w.app.settings_view.is_some());
  // The edit form: Esc closes it.
  w.press("cfg-edit:work");
  assert_eq!(
    w.app.interaction.focused_id.as_deref(),
    Some(SET_EDIT_MODEL_ID)
  );
  w.key(Key::Escape, Modifiers::NONE);
  assert!(w.app.settings_view.as_ref().unwrap().edit.is_none());
}

#[test]
fn in_a_small_window_the_form_scrolls_into_view() {
  let small = Vec2::new(760.0, 480.0);
  let mut w = Window::on(
    FakeChook::new(users_config()),
    App::choose(small, Vec::new()),
    small,
  );
  w.press("cfg-add");
  assert!(w.spot("cfg-add-own").is_some());
  w.press("cfg-add-own");
  for id in [SET_NAME_ID, SET_URL_ID, SET_LOGIN_MODEL_ID] {
    let b = absolute_bounds(&w.app.ui, &w.app.interaction, id).unwrap();
    let p = Vec2::new(b.x + b.width / 2.0, b.y + b.height / 2.0);
    assert_eq!(w.app.hit(p).as_deref(), Some(id), "{id}");
  }
  assert!(w.spot("cfg-login-go").is_some());
  // A row's buttons are icons there, still reachable.
  w.key(Key::Escape, Modifiers::NONE);
  w.key(Key::Escape, Modifiers::NONE);
  w.app.scroll(Vec2::new(500.0, 200.0), -5000.0);
  w.app.frame(small, 0.0);
  w.press("cfg-edit:a2");
  let b =
    absolute_bounds(&w.app.ui, &w.app.interaction, SET_EDIT_MODEL_ID).unwrap();
  let p = Vec2::new(b.x + b.width / 2.0, b.y + b.height / 2.0);
  assert_eq!(w.app.hit(p).as_deref(), Some(SET_EDIT_MODEL_ID));
}

#[test]
fn running_sessions_read_their_providers_again_after_a_removal() {
  let dir = tempfile::tempdir().unwrap();
  let mut app = App::session(size(), dir.path());
  app.outbox();
  let init = json!({"jsonrpc": "2.0", "id": 1, "result": {
    "protocol_version": 1, "server_version": "0.2.6",
    "capabilities": {"approvals": true, "helpers": false,
                     "reasoning": false},
    "models": [{"id": "big-model", "levels": [], "current": true}],
    "status": {"model": "big-model", "provider": "work", "mode": "ask",
               "tools": true, "busy": false, "helpers": [],
               "folders": [{"name": "p", "path": dir.path(),
                            "writable": true}]},
    "sandbox": {"root": dir.path(), "locked": true, "lock": "Landlock",
                "helpers": false}}});
  app.pump([
    Incoming::Line(init.to_string()),
    Incoming::Line(
      json!({"jsonrpc": "2.0", "method": "event",
             "params": {"type": "session_started", "resumed": false,
                        "messages": 0}})
      .to_string(),
    ),
  ]);
  app.outbox();
  let mut w = Window::on(FakeChook::new(users_config()), app, size());
  w.app.outbox();
  w.press("cfg-remove:a2");
  w.press("cfg-remove-yes:a2");
  w.settle();
  let out = w.app.outbox();
  assert!(
    out.iter().any(|r| r.method == "providers/reload"),
    "{out:?}"
  );
}
