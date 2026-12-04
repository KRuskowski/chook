//! `chook --login`, `/login` (alias `/api`), `chook --logout` and
//! `/logout`: enter an API key once instead of exporting a variable.
//!
//! Logging in picks a provider (a built-in one, one from the config file,
//! or a new OpenAI-compatible server), reads the key without showing it,
//! tries it with `GET <url>/models`, stores it (see `keystore.rs`) and
//! offers to make the provider the default. The config file is only
//! changed for a new server, a default model, or the default provider, and
//! never gets the key.
//!
//! All questions go through [`Prompter`], so the flow runs the same in the
//! shell, in the chat, and in tests; a full-screen interface can bring its
//! own picker by implementing it.
//!
//! In a locked-down session (Landlock), chook can neither write the
//! config folder nor run programs, so `/login` hands the key and the
//! settings to the supervisor, which keeps them (see `supervisor.rs`).
//! Without a supervisor the key is used for the rest of the session only,
//! and the user is told to run `chook --login` in a terminal to keep it.

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anstyle::{AnsiColor, Color, Effects, Reset, Style};
use anyhow::{Context, Result, bail};

use crate::client::{Client, KeyCheck};
use crate::config::{self, Auth, FileConfig, ProviderDef, StoredKey};
use crate::config::{KeySource, Provider};
use crate::keystore::{self, Place, Store};
use crate::term::stderr_colors;

/// The last entry of the provider list.
pub const OTHER_SERVER: &str = "another OpenAI-compatible server…";

/// One entry of a list to pick from.
#[derive(Debug, Clone, PartialEq)]
pub struct Choice {
  pub name: String,
  /// Shown after the name, e.g. where the key comes from now.
  pub about: String,
}

impl Choice {
  pub fn new(name: &str, about: &str) -> Choice {
    Choice {
      name: name.to_string(),
      about: about.to_string(),
    }
  }
}

/// The questions the login flow asks. [`Terminal`] asks them on the
/// terminal; a full-screen interface can implement its own.
pub trait Prompter {
  /// Offers `choices` under `title`; the index of the one picked, or
  /// `None` when the user cancels.
  fn pick(&mut self, title: &str, choices: &[Choice]) -> Result<Option<usize>>;
  /// One line of visible input; `None` at end of input.
  fn line(&mut self, prompt: &str) -> Result<Option<String>>;
  /// One line typed without being shown; `None` at end of input.
  fn secret(&mut self, prompt: &str) -> Result<Option<String>>;
  /// A yes/no question; Enter means `default`.
  fn confirm(&mut self, question: &str, default: bool) -> Result<bool>;
  /// A message.
  fn say(&mut self, text: &str);
  /// A message about something that went wrong.
  fn warn(&mut self, text: &str) {
    self.say(text);
  }
  /// What trying a key at `url` (the provider's base address) found;
  /// for interfaces that show it in their own way.
  fn checked(&mut self, _url: &str, _check: &KeyCheck) {}
}

/// A login to keep: what `/login` in a locked session hands to the
/// supervisor.
#[derive(Clone, PartialEq, Eq)]
pub struct SaveLogin {
  pub provider: String,
  /// For a new server.
  pub url: Option<String>,
  /// The default model, when the provider had none.
  pub model: Option<String>,
  pub key: String,
  pub make_default: bool,
}

impl std::fmt::Debug for SaveLogin {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("SaveLogin")
      .field("provider", &self.provider)
      .field("url", &self.url)
      .field("model", &self.model)
      .field("make_default", &self.make_default)
      .finish_non_exhaustive()
  }
}

/// The function behind a [`Saver`].
pub type SaveFn = dyn Fn(&SaveLogin) -> Result<Vec<String>> + Send + Sync;

/// Keeps a login on behalf of a locked session; returns what was done.
#[derive(Clone)]
pub struct Saver(pub Arc<SaveFn>);

impl std::fmt::Debug for Saver {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.write_str("Saver")
  }
}

/// Where keys and settings go.
#[derive(Debug, Clone)]
pub struct Env {
  pub store: Store,
  /// The config file, if the system has a config folder.
  pub config: Option<PathBuf>,
  /// The session is locked down: chook cannot save anything itself.
  pub locked: bool,
  /// Saves for a locked session (the supervisor).
  pub saver: Option<Saver>,
}

impl Env {
  /// The real key store and config file.
  pub fn system(file: &FileConfig, locked: bool) -> Env {
    Env {
      store: Store::from_config(file),
      config: config::config_path(),
      locked,
      saver: None,
    }
  }

  /// With `saver` keeping logins while locked.
  pub fn with_saver(mut self, saver: Option<Saver>) -> Env {
    self.saver = saver;
    self
  }

  /// `source`, with the stored key looked up in this environment's store.
  fn with_store(&self, def: &ProviderDef) -> KeySource {
    KeySource {
      stored: Some(StoredKey {
        account: def.name.clone(),
        store: self.store.clone(),
      }),
      ..def.key.configured()
    }
  }
}

/// A successful login.
pub struct LoggedIn {
  /// The provider with the new key, ready for a [`Client`].
  pub provider: Provider,
  /// The provider is now the default in the config file.
  pub made_default: bool,
  /// The provider's models, as its list said, in its order (empty when
  /// it lists none or the key was kept untried).
  pub models: Vec<String>,
  /// Where chook kept the key; none when it was not kept (a locked
  /// session) or a supervisor kept it.
  pub stored: Option<Place>,
}

enum Target {
  Known(Box<ProviderDef>),
  /// A new server, possibly with the name already given.
  New(Option<String>),
}

/// Runs the login flow. `wanted` is the provider named on the command
/// line, if any. `Ok(None)` means the user cancelled; nothing was changed.
pub async fn login(
  file: &FileConfig,
  wanted: Option<&str>,
  ui: &mut dyn Prompter,
  env: &Env,
) -> Result<Option<LoggedIn>> {
  let defs = config::all_providers(file);
  let target = match wanted {
    Some(name) => match defs.iter().find(|d| d.name == name) {
      Some(def) => Target::Known(Box::new(def.clone())),
      None => {
        let names = defs.iter().map(|d| d.name.as_str());
        if let Some(close) = config::closest(name, names) {
          ui.say(&format!(
            "There is no provider `{name}`; did you mean `{close}`?"
          ));
        }
        if let Err(why) = keystore::check_name(name) {
          bail!("`{name}` is not a provider chook knows ({why})");
        }
        let question = format!(
          "`{name}` is not a provider chook knows. Set it up as another \
           OpenAI-compatible server?"
        );
        if !ui.confirm(&question, true)? {
          return Ok(None);
        }
        Target::New(Some(name.to_string()))
      }
    },
    None => match pick_provider(&defs, ui, env)? {
      Some(target) => target,
      None => return Ok(None),
    },
  };
  let (def, new) = match target {
    Target::Known(def) if def.auth == Auth::None => {
      ui.say(&format!(
        "{} needs no key; use it with `chook -p {}`.",
        def.name, def.name
      ));
      return Ok(None);
    }
    Target::Known(def) if def.url.is_empty() => {
      bail!("provider `{}` has no url in the config file", def.name);
    }
    Target::Known(def) => (*def, false),
    Target::New(name) => match ask_new_server(&defs, name, ui)? {
      Some(def) => (def, true),
      None => return Ok(None),
    },
  };
  if !env.locked
    && let Err(why) = keystore::check_name(&def.name)
  {
    bail!(
      "chook cannot store a key for `{}` ({why}); rename its section in \
       the config file",
      def.name
    );
  }
  let configured = def.key.configured().status();
  if !new && configured.available {
    ui.say(&format!(
      "Note: {} already gets a key from {}, which is used before a \
       stored key.",
      def.name, configured.source
    ));
  }
  let mut def = def;
  // A new server's address without a path may need `/v1`.
  let Some((key, models)) = ask_key(&mut def, ui, new).await? else {
    return Ok(None);
  };
  let model = match &def.model {
    Some(m) => Some(m.clone()),
    None => ask_model(&def.name, &models, ui)?,
  };
  let provider = Provider {
    name: def.name.clone(),
    url: def.url.trim_end_matches('/').to_string(),
    protocol: def.protocol,
    auth: def.auth.clone(),
    headers: def.headers.clone(),
    key: Some(key),
    key_cmd: None,
    model: model.clone(),
    system: def.system.clone().or(file.system.clone()),
    embedding_model: def.embedding_model.clone(),
    embedding_dimensions: def.embedding_dimensions,
  };
  if env.locked {
    let Some(saver) = &env.saver else {
      ui.say(&format!(
        "This session is locked down, so chook cannot save the key: it is \
         used until you leave this chat. To keep it, run `chook --login {}` \
         in a terminal.",
        def.name
      ));
      return Ok(Some(LoggedIn {
        provider,
        made_default: false,
        models,
        stored: None,
      }));
    };
    if let Err(why) = keystore::check_name(&def.name) {
      ui.warn(&format!(
        "chook cannot store a key for `{}` ({why}); it is used until you \
         leave this chat",
        def.name
      ));
      return Ok(Some(LoggedIn {
        provider,
        made_default: false,
        models,
        stored: None,
      }));
    }
    let make_default = file.default.as_deref() != Some(def.name.as_str())
      && ui
        .confirm(&format!("Use {} by default from now on?", def.name), true)?;
    let request = SaveLogin {
      provider: def.name.clone(),
      url: new.then(|| provider.url.clone()),
      model: if def.model.is_none() {
        model.clone()
      } else {
        None
      },
      key: provider.key.clone().expect("set above"),
      make_default,
    };
    match (saver.0)(&request) {
      Ok(messages) => {
        for m in messages {
          ui.say(&m);
        }
      }
      Err(e) => {
        ui.warn(&format!(
          "{e:#}; the key is used until you leave this chat (`chook --login \
           {}` in a terminal keeps it)",
          def.name
        ));
        return Ok(Some(LoggedIn {
          provider,
          made_default: false,
          models,
          stored: None,
        }));
      }
    }
    return Ok(Some(LoggedIn {
      provider,
      made_default: make_default,
      models,
      stored: None,
    }));
  }
  let key = provider.key.as_deref().expect("set above");
  let place = match env.store.save(&def.name, key) {
    Ok(place) => place,
    // A keyring that is running but refuses (locked, dismissed unlock
    // window): with `auto`, a file will do.
    Err(e) if env.store.mode == keystore::Mode::Auto => {
      ui.warn(&format!("{e:#}; keeping the key in a file instead"));
      env.store.save_to_file(&def.name, key)?
    }
    Err(e) => return Err(e),
  };
  ui.say(&match &place {
    Place::Keyring => format!("Key saved in {}.", place.location()),
    Place::File(_) if env.store.mode == keystore::Mode::File => {
      format!("Key saved to {} (only you can read it).", place.location())
    }
    Place::File(_) => format!(
      "Key saved to {} (only you can read it; {}).",
      place.location(),
      if cfg!(windows) {
        "the Windows Credential Manager cannot be reached in this session"
      } else {
        "no system keyring is running"
      }
    ),
  });
  let mut fields: Vec<(&str, String)> = Vec::new();
  if new {
    fields.push(("url", provider.url.clone()));
  }
  if def.model.is_none()
    && let Some(m) = &model
  {
    fields.push(("model", m.clone()));
  }
  let make_default = file.default.as_deref() != Some(def.name.as_str())
    && ui
      .confirm(&format!("Use {} by default from now on?", def.name), true)?;
  if !fields.is_empty() || make_default {
    let path = env
      .config
      .as_ref()
      .context("this system has no config folder for the settings")?;
    config::edit_config_at(path, |doc| {
      if !fields.is_empty() {
        let fields: Vec<(&str, &str)> =
          fields.iter().map(|(k, v)| (*k, v.as_str())).collect();
        config::set_provider_fields(doc, &def.name, &fields)?;
      }
      if make_default {
        config::set_default(doc, &def.name);
      }
      Ok(())
    })?;
    ui.say(&format!("Updated {}.", path.display()));
  }
  Ok(Some(LoggedIn {
    provider,
    made_default: make_default,
    models,
    stored: Some(place),
  }))
}

/// Keeps a login without asking anything: the key in `store` (a file
/// when a running keyring refuses and the mode is `auto`), the url, model
/// and default in the config file at `path`. Used by the supervisor for
/// locked sessions; returns what was done, one line each.
pub fn save_login_now(
  store: &Store,
  path: Option<&Path>,
  file: &FileConfig,
  req: &SaveLogin,
) -> Result<Vec<String>> {
  let mut messages = Vec::new();
  let place = match store.save(&req.provider, &req.key) {
    Ok(place) => place,
    Err(e) if store.mode == keystore::Mode::Auto => {
      messages.push(format!("{e:#}; keeping the key in a file instead"));
      store.save_to_file(&req.provider, &req.key)?
    }
    Err(e) => return Err(e),
  };
  messages.push(match &place {
    Place::Keyring => format!("Key saved in {}.", place.location()),
    Place::File(_) => {
      format!("Key saved to {} (only you can read it).", place.location())
    }
  });
  let mut fields: Vec<(&str, &str)> = Vec::new();
  if let Some(url) = &req.url {
    fields.push(("url", url));
  }
  if let Some(model) = &req.model {
    fields.push(("model", model));
  }
  let make_default =
    req.make_default && file.default.as_deref() != Some(req.provider.as_str());
  if !fields.is_empty() || make_default {
    let path =
      path.context("this system has no config folder for the settings")?;
    config::edit_config_at(path, |doc| {
      if !fields.is_empty() {
        config::set_provider_fields(doc, &req.provider, &fields)?;
      }
      if make_default {
        config::set_default(doc, &req.provider);
      }
      Ok(())
    })?;
    messages.push(format!("Updated {}.", path.display()));
  }
  Ok(messages)
}

/// One line per provider for the picker: its name and where its key
/// comes from now.
fn provider_choices(defs: &[&ProviderDef], env: &Env) -> Vec<Choice> {
  defs
    .iter()
    .map(|def| {
      let status = env.with_store(def).status();
      let key = if status.available {
        format!("key: {}", status.source)
      } else {
        "no key yet".to_string()
      };
      Choice::new(&def.name, &key)
    })
    .collect()
}

fn pick_provider(
  defs: &[ProviderDef],
  ui: &mut dyn Prompter,
  env: &Env,
) -> Result<Option<Target>> {
  let keyed: Vec<&ProviderDef> =
    defs.iter().filter(|d| d.auth != Auth::None).collect();
  let mut choices = provider_choices(&keyed, env);
  choices.push(Choice::new(OTHER_SERVER, ""));
  Ok(match ui.pick("Log in to which provider?", &choices)? {
    None => None,
    Some(i) if i >= keyed.len() => Some(Target::New(None)),
    Some(i) => Some(Target::Known(Box::new(keyed[i].clone()))),
  })
}

/// Checks a base URL typed by the user; returns it without a trailing `/`.
pub fn check_url(url: &str) -> Result<String, String> {
  let url = url.trim();
  if !url.starts_with("http://") && !url.starts_with("https://") {
    return Err("the address must start with http:// or https://".into());
  }
  match reqwest::Url::parse(url) {
    Ok(u) if u.host_str().is_some_and(|h| !h.is_empty()) => {
      Ok(url.trim_end_matches('/').to_string())
    }
    _ => Err(format!("`{url}` is not a valid address")),
  }
}

/// The paths of single requests that a pasted address may end in: the
/// provider's base address is what comes before them.
const ENDPOINTS: [&str; 6] = [
  "/chat/completions",
  "/completions",
  "/models",
  "/embeddings",
  "/responses",
  "/messages",
];

/// A provider's base address from what was typed or pasted: checked as
/// [`check_url`], without a trailing `/` and without the path of one
/// request (`.../v1/chat/completions` → `.../v1`).
pub fn provider_url(url: &str) -> Result<String, String> {
  let mut url = check_url(url)?;
  let bare = url.split(['?', '#']).next().unwrap_or(&url).to_string();
  if let Some(end) = ENDPOINTS
    .iter()
    .find(|e| bare.to_ascii_lowercase().ends_with(*e))
  {
    url = bare[..bare.len() - end.len()]
      .trim_end_matches('/')
      .to_string();
    check_url(&url)?;
  }
  Ok(url)
}

/// A name for a new server, from the first part of its host name.
fn suggest_name(url: &str, defs: &[ProviderDef]) -> Option<String> {
  let host = reqwest::Url::parse(url).ok()?.host_str()?.to_lowercase();
  let first = host.split('.').next()?.to_string();
  let taken = defs.iter().any(|d| d.name == first);
  (keystore::check_name(&first).is_ok()
    && !taken
    && host.parse::<std::net::IpAddr>().is_err()
    && first != "localhost")
    .then_some(first)
}

fn ask_new_server(
  defs: &[ProviderDef],
  name: Option<String>,
  ui: &mut dyn Prompter,
) -> Result<Option<ProviderDef>> {
  let url = loop {
    let Some(answer) = ui.line(
      "Base URL of the server (for example https://llm.example.com/v1): ",
    )?
    else {
      return Ok(None);
    };
    if answer.trim().is_empty() {
      return Ok(None);
    }
    match provider_url(&answer) {
      Ok(url) => {
        if url != answer.trim().trim_end_matches('/') {
          ui.say(&format!("Using {url}, the server's base address."));
        }
        break url;
      }
      Err(why) => ui.warn(&why),
    }
  };
  let name = match name {
    Some(name) => name,
    None => loop {
      let suggestion = suggest_name(&url, defs);
      let prompt = match &suggestion {
        Some(s) => format!("Short name for it, used with -p [{s}]: "),
        None => "Short name for it, used with -p (for example work): ".into(),
      };
      let Some(answer) = ui.line(&prompt)? else {
        return Ok(None);
      };
      let answer = answer.trim().to_string();
      let answer = match (&suggestion, answer.is_empty()) {
        (Some(s), true) => s.clone(),
        (None, true) => return Ok(None),
        (_, false) => answer,
      };
      if defs.iter().any(|d| d.name == answer) {
        ui.warn(&format!("`{answer}` is taken; choose another name"));
        continue;
      }
      match keystore::check_name(&answer) {
        Ok(()) => break answer,
        Err(why) => ui.warn(&why),
      }
    },
  };
  Ok(Some(ProviderDef {
    name,
    url,
    protocol: Default::default(),
    auth: Auth::Bearer,
    headers: Default::default(),
    model: None,
    system: None,
    key: KeySource::default(),
    embedding_model: None,
    embedding_dimensions: None,
  }))
}

/// Asks for the key until it works or the user gives up. Returns the key
/// and the provider's models (empty when unknown). With `guess_v1` (a
/// new server), an address without a path that has no model list gets
/// `/v1` when the server answers there, as most OpenAI-compatible
/// servers do; `def.url` then has it.
async fn ask_key(
  def: &mut ProviderDef,
  ui: &mut dyn Prompter,
  guess_v1: bool,
) -> Result<Option<(String, Vec<String>)>> {
  let name = def.name.clone();
  loop {
    let prompt =
      format!("API key for {name} (typing is hidden; Enter alone cancels): ");
    let Some(key) = ui.secret(&prompt)? else {
      return Ok(None);
    };
    let key = key.trim().to_string();
    if key.is_empty() {
      return Ok(None);
    }
    if key.chars().any(|c| c.is_whitespace() || c.is_control()) {
      ui.warn("An API key has no spaces in it; please enter it again.");
      continue;
    }
    ui.say(&format!("Checking the key with {}/models …", def.url));
    let mut check = try_key(def, &key).await?;
    if guess_v1
      && matches!(check, KeyCheck::NoModelList | KeyCheck::Unexpected(_))
      && let Some(with_v1) = with_v1(&def.url)
    {
      let mut other = def.clone();
      other.url = with_v1;
      let there = try_key(&other, &key).await?;
      if matches!(there, KeyCheck::Works(_) | KeyCheck::Rejected(_)) {
        ui.say(&format!(
          "{} answers at {}; using that address.",
          name, other.url
        ));
        def.url = other.url;
        check = there;
      }
    }
    // Over http a server that sends everyone to https loses the key on
    // the way (the redirect drops it): https, when that works.
    if guess_v1
      && matches!(check, KeyCheck::Rejected(_))
      && let Some(rest) = def.url.strip_prefix("http://")
      && redirects_to_https(&def.url).await
    {
      let mut other = def.clone();
      other.url = format!("https://{rest}");
      let there = try_key(&other, &key).await?;
      if matches!(there, KeyCheck::Works(_)) {
        ui.say(&format!(
          "{} answers at {}; using that address.",
          name, other.url
        ));
        def.url = other.url;
        check = there;
      }
    }
    ui.checked(&def.url, &check);
    match check {
      KeyCheck::Works(models) => {
        let n = models.len();
        ui.say(&format!(
          "✓ The key works ({n} model{} available).",
          if n == 1 { "" } else { "s" }
        ));
        return Ok(Some((key, models)));
      }
      KeyCheck::NoModelList => {
        ui.say(&format!(
          "{name} does not list its models, so the key could not be tried \
           yet; keeping it. The first question will show whether it works."
        ));
        return Ok(Some((key, Vec::new())));
      }
      KeyCheck::Rejected(why) => {
        let why = why.trim_end_matches('.');
        ui.warn(&format!("✗ {name} did not accept this key ({why})."));
        if ui.confirm("Enter it again?", true)? {
          continue;
        }
        return Ok(None);
      }
      KeyCheck::Unexpected(why) | KeyCheck::Unreachable(why) => {
        let why = why.trim_end_matches('.');
        ui.warn(&format!("✗ Could not check the key: {why}."));
        if ui.confirm("Save it anyway?", false)? {
          return Ok(Some((key, Vec::new())));
        }
        if ui.confirm("Enter it again?", true)? {
          continue;
        }
        return Ok(None);
      }
    }
  }
}

/// Tries the key `def` has now (from wherever it comes: the file, a
/// variable, a key file or command, a stored key) with its model list.
pub async fn check_provider(def: &ProviderDef) -> Result<KeyCheck> {
  let key = if def.auth == Auth::None {
    String::new()
  } else {
    match def.key.resolve()? {
      Some(key) => key,
      None => bail!("{} has no key yet", def.name),
    }
  };
  try_key(def, &key).await
}

/// Whether the server at `url` (http) sends requests on to https, as
/// hosted servers do; asked without a key.
async fn redirects_to_https(url: &str) -> bool {
  let Ok(client) = reqwest::Client::builder()
    .redirect(reqwest::redirect::Policy::none())
    .connect_timeout(std::time::Duration::from_secs(10))
    .timeout(std::time::Duration::from_secs(30))
    .build()
  else {
    return false;
  };
  let models = format!("{}/models", url.trim_end_matches('/'));
  match client.get(models).send().await {
    Ok(r) => {
      r.status().is_redirection()
        && r
          .headers()
          .get(reqwest::header::LOCATION)
          .and_then(|v| v.to_str().ok())
          .is_some_and(|l| l.starts_with("https://"))
    }
    Err(_) => false,
  }
}

/// Tries `key` with the model list of `def`.
async fn try_key(def: &ProviderDef, key: &str) -> Result<KeyCheck> {
  let client = Client::new(&Provider {
    name: def.name.clone(),
    url: def.url.trim_end_matches('/').to_string(),
    protocol: def.protocol,
    auth: def.auth.clone(),
    headers: def.headers.clone(),
    key: (!key.is_empty()).then(|| key.to_string()),
    ..Provider::default()
  })?;
  Ok(client.check_key().await)
}

/// `url` with `/v1`, when it has no path of its own
/// (`http://localhost:8080` but not `https://host/api`).
fn with_v1(url: &str) -> Option<String> {
  let parsed = reqwest::Url::parse(url).ok()?;
  (parsed.path().trim_matches('/').is_empty() && parsed.query().is_none())
    .then(|| format!("{}/v1", url.trim_end_matches('/')))
}

/// Asks for a default model, for providers without one.
fn ask_model(
  name: &str,
  models: &[String],
  ui: &mut dyn Prompter,
) -> Result<Option<String>> {
  let prompt = if models.is_empty() {
    format!("Default model for {name} (Enter to skip): ")
  } else {
    // The one chook recommends first, then by name.
    let first = crate::models::pick_chat_model(models);
    let mut others: Vec<&str> = models
      .iter()
      .map(String::as_str)
      .filter(|m| Some(*m) != first.as_deref())
      .collect();
    others.sort();
    let some: Vec<&str> = first
      .iter()
      .map(String::as_str)
      .chain(others)
      .take(3)
      .collect();
    format!(
      "Default model for {name}, e.g. {} (Enter to skip): ",
      some.join(", ")
    )
  };
  loop {
    let Some(answer) = ui.line(&prompt)? else {
      return Ok(None);
    };
    let answer = answer.trim().to_string();
    if answer.is_empty() {
      ui.say(&format!(
        "No default model: a chat with {name} chooses one from its list \
         and says which; `chook config set providers.{name}.model NAME` \
         keeps one (`chook -p {name} -l` lists them)."
      ));
      return Ok(None);
    }
    if models.is_empty() || models.contains(&answer) {
      return Ok(Some(answer));
    }
    let close = models
      .iter()
      .filter(|m| m.contains(answer.as_str()))
      .take(5)
      .cloned()
      .collect::<Vec<_>>();
    ui.warn(&match close.as_slice() {
      [] => format!("{name} does not list a model called `{answer}`."),
      some => format!(
        "{name} does not list `{answer}`; did you mean {}?",
        some.join(", ")
      ),
    });
    if ui.confirm("Use it anyway?", false)? {
      return Ok(Some(answer));
    }
  }
}

/// Removes a stored key. `wanted` is the provider named on the command
/// line; without one, the user picks among the stored keys. With
/// `ask_first`, the user confirms first. Returns whether a key was
/// removed.
pub fn logout(
  file: &FileConfig,
  wanted: Option<&str>,
  ui: &mut dyn Prompter,
  env: &Env,
  ask_first: bool,
) -> Result<bool> {
  if env.locked {
    bail!(
      "this session is locked down (the sandbox lock), so chook cannot change \
       stored keys; run `chook --logout{}` in a terminal",
      wanted.map(|n| format!(" {n}")).unwrap_or_default()
    );
  }
  let defs = config::all_providers(file);
  let name = match wanted {
    Some(name) => name.to_string(),
    None => {
      let stored: Vec<(String, Place)> = defs
        .iter()
        .filter_map(|d| env.store.locate(&d.name).map(|p| (d.name.clone(), p)))
        .collect();
      if stored.is_empty() {
        ui.say("No keys are stored.");
        return Ok(false);
      }
      let choices: Vec<Choice> = stored
        .iter()
        .map(|(n, p)| Choice::new(n, &format!("stored ({})", p.label())))
        .collect();
      match ui.pick("Remove the stored key of which provider?", &choices)? {
        Some(i) if i < stored.len() => stored[i].0.clone(),
        _ => return Ok(false),
      }
    }
  };
  let Some(place) = keystore::check_name(&name)
    .ok()
    .and_then(|_| env.store.locate(&name))
  else {
    ui.say(&format!("No key is stored for {name}."));
    if let Some(def) = defs.iter().find(|d| d.name == name) {
      let status = def.key.configured().status();
      if status.available {
        ui.say(&format!(
          "Its key comes from {}, which chook does not manage.",
          status.source
        ));
      }
    }
    return Ok(false);
  };
  if ask_first {
    let question =
      format!("Remove the key for {name} from {}?", place.location());
    if !ui.confirm(&question, false)? {
      ui.say("Kept.");
      return Ok(false);
    }
  }
  for place in env.store.delete(&name)? {
    ui.say(&format!(
      "Removed the key for {name} from {}.",
      place.location()
    ));
  }
  Ok(true)
}

// The terminal implementation.

const DIM: Style = Style::new().effects(Effects::DIMMED);
const YELLOW: Style =
  Style::new().fg_color(Some(Color::Ansi(AnsiColor::Yellow)));

/// Runs blocking terminal input without stalling the async runtime.
pub fn blocking<T>(f: impl FnOnce() -> T) -> T {
  use tokio::runtime::{Handle, RuntimeFlavor};
  match Handle::try_current() {
    Ok(h) if h.runtime_flavor() == RuntimeFlavor::MultiThread => {
      tokio::task::block_in_place(f)
    }
    _ => f(),
  }
}

/// Answers the login flow without asking anyone, from what was given
/// up front: `chook config login` for the desktop app, whose own form
/// asked already. The provider is named (a new one with its `url`), the
/// key is tried once, and a key that does not work is not kept.
#[derive(Default)]
pub struct Scripted {
  /// The base URL, for a provider chook does not know yet.
  pub url: Option<String>,
  pub key: Option<String>,
  /// The default model, for a provider without one (none skips it).
  pub model: Option<String>,
  /// Make the provider the default.
  pub make_default: bool,
  /// What the flow said, in order.
  pub said: Vec<String>,
  /// What went wrong; the last one is why it stopped.
  pub warned: Vec<String>,
  /// The address the key was last tried at, and what that found.
  pub check: Option<(String, KeyCheck)>,
}

impl std::fmt::Debug for Scripted {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("Scripted")
      .field("url", &self.url)
      .field("model", &self.model)
      .field("make_default", &self.make_default)
      .finish_non_exhaustive()
  }
}

impl Prompter for Scripted {
  fn pick(&mut self, _: &str, _: &[Choice]) -> Result<Option<usize>> {
    Ok(None)
  }

  fn line(&mut self, prompt: &str) -> Result<Option<String>> {
    Ok(if prompt.starts_with("Base URL") {
      self.url.take()
    } else if prompt.starts_with("Default model") {
      Some(self.model.take().unwrap_or_default())
    } else {
      None
    })
  }

  fn secret(&mut self, _: &str) -> Result<Option<String>> {
    Ok(self.key.take())
  }

  fn confirm(&mut self, question: &str, _default: bool) -> Result<bool> {
    Ok(if question.contains("Set it up as another") {
      self.url.is_some()
    } else if question.starts_with("Use it anyway") {
      // The model the user typed, though the provider does not list it.
      true
    } else if question.starts_with("Use ") {
      self.make_default
    } else {
      // "Enter it again?", "Save it anyway?": no one to ask, so no.
      false
    })
  }

  fn say(&mut self, text: &str) {
    self.said.push(text.to_string());
  }

  fn warn(&mut self, text: &str) {
    self.warned.push(text.to_string());
  }

  fn checked(&mut self, url: &str, check: &KeyCheck) {
    self.check = Some((url.to_string(), check.clone()));
  }
}

/// Asks on the terminal: prompts on stderr, answers from stdin (or from
/// the terminal itself when stdin is not one), keys read with echo off.
pub struct Terminal;

impl Terminal {
  fn print(style: Style, text: &str) {
    if stderr_colors() {
      eprintln!("{style}{text}{Reset}");
    } else {
      eprintln!("{text}");
    }
  }
}

impl Prompter for Terminal {
  fn pick(&mut self, title: &str, choices: &[Choice]) -> Result<Option<usize>> {
    eprintln!("{title}");
    let width = choices
      .iter()
      .map(|c| c.name.chars().count())
      .max()
      .unwrap_or(0);
    for (i, c) in choices.iter().enumerate() {
      let line = format!("{:<width$}  {}", c.name, c.about);
      eprintln!("  {:>2}) {}", i + 1, line.trim_end());
    }
    let n = choices.len();
    loop {
      let Some(answer) =
        self.line(&format!("Number (1-{n}; Enter alone cancels): "))?
      else {
        return Ok(None);
      };
      let answer = answer.trim();
      if answer.is_empty() {
        return Ok(None);
      }
      match answer.parse::<usize>() {
        Ok(i) if (1..=n).contains(&i) => return Ok(Some(i - 1)),
        // The name works too.
        _ => match choices.iter().position(|c| c.name == answer) {
          Some(i) => return Ok(Some(i)),
          None => self.warn(&format!("Type a number from 1 to {n}.")),
        },
      }
    }
  }

  fn line(&mut self, prompt: &str) -> Result<Option<String>> {
    blocking(|| {
      // The chat's input box leaves echo off between messages.
      let _echo = hidden::EchoOn::stdin();
      eprint!("{prompt}");
      let _ = std::io::stderr().flush();
      read_visible_line()
    })
  }

  fn secret(&mut self, prompt: &str) -> Result<Option<String>> {
    blocking(|| hidden::read(prompt))
  }

  fn confirm(&mut self, question: &str, default: bool) -> Result<bool> {
    let hint = if default { "[Y/n]" } else { "[y/N]" };
    loop {
      let Some(answer) = self.line(&format!("{question} {hint} "))? else {
        return Ok(false);
      };
      match answer.trim().to_lowercase().as_str() {
        "" => return Ok(default),
        "y" | "yes" => return Ok(true),
        "n" | "no" => return Ok(false),
        _ => self.warn("Please answer y or n."),
      }
    }
  }

  fn say(&mut self, text: &str) {
    Terminal::print(DIM, text);
  }

  fn warn(&mut self, text: &str) {
    Terminal::print(YELLOW, text);
  }
}

/// One line from stdin, or from the terminal when stdin is not one (a
/// pipe or a socket), so that answers always come from the person.
fn read_visible_line() -> Result<Option<String>> {
  let mut line = String::new();
  let n = if std::io::stdin().is_terminal() || cfg!(not(unix)) {
    std::io::stdin().lock().read_line(&mut line)
  } else {
    let tty = std::fs::File::open("/dev/tty")
      .context("logging in needs a terminal to type into")?;
    std::io::BufReader::new(tty).read_line(&mut line)
  }
  .context("cannot read the answer")?;
  Ok((n > 0).then(|| line.trim_end_matches(['\r', '\n']).to_string()))
}

/// Restores the terminal if Ctrl+C comes while a key is being typed, then
/// leaves (`exit`) or explains how to cancel. Abort the task when the
/// login is over.
pub fn watch_ctrl_c(exit: bool) -> tokio::task::JoinHandle<()> {
  tokio::spawn(async move {
    while tokio::signal::ctrl_c().await.is_ok() {
      hidden::restore();
      if exit {
        eprintln!();
        crate::scratch::cleanup();
        std::process::exit(130);
      }
      eprintln!();
      Terminal::print(DIM, "(press Enter on an empty line to cancel)");
    }
  })
}

/// Reading a line without echo.
mod hidden {
  use anyhow::Result;

  #[cfg(unix)]
  use std::sync::Mutex;

  /// The terminal settings to put back, while echo is off.
  #[cfg(unix)]
  static SAVED: Mutex<Option<(i32, libc::termios)>> = Mutex::new(None);

  /// Echo switched on for stdin (when it is a terminal) until dropped,
  /// then put back as it was.
  pub struct EchoOn {
    #[cfg(unix)]
    old: Option<libc::termios>,
  }

  impl EchoOn {
    pub fn stdin() -> EchoOn {
      #[cfg(unix)]
      {
        // SAFETY: termios is plain data, filled in by tcgetattr; fd 0 is
        // only changed when it is a terminal.
        unsafe {
          let mut t: libc::termios = std::mem::zeroed();
          if libc::isatty(0) != 1 || libc::tcgetattr(0, &mut t) != 0 {
            return EchoOn { old: None };
          }
          let old = t;
          t.c_lflag |= libc::ECHO | libc::ICANON;
          libc::tcsetattr(0, libc::TCSANOW, &t);
          EchoOn { old: Some(old) }
        }
      }
      #[cfg(not(unix))]
      EchoOn {}
    }
  }

  impl Drop for EchoOn {
    fn drop(&mut self) {
      #[cfg(unix)]
      if let Some(old) = &self.old {
        // SAFETY: old came from tcgetattr on fd 0.
        unsafe { libc::tcsetattr(0, libc::TCSANOW, old) };
      }
    }
  }

  /// Puts the terminal back as it was (after Ctrl+C).
  pub fn restore() {
    #[cfg(unix)]
    if let Some((fd, old)) = SAVED.lock().unwrap().take() {
      // SAFETY: fd is the open terminal and old came from tcgetattr.
      unsafe { libc::tcsetattr(fd, libc::TCSANOW, &old) };
    }
  }

  /// Reads a line from the terminal with echo off; the prompt goes to
  /// stderr. Echo is switched off before the prompt appears, so nothing
  /// typed right after it can show.
  #[cfg(unix)]
  pub fn read(prompt: &str) -> Result<Option<String>> {
    use std::io::{BufRead, Write};
    use std::os::fd::AsRawFd;

    use anyhow::{Context, bail};

    let tty = std::fs::OpenOptions::new()
      .read(true)
      .write(true)
      .open("/dev/tty")
      .context("logging in needs a terminal to type the key into")?;
    let fd = tty.as_raw_fd();
    // SAFETY: termios is plain data, filled in by tcgetattr.
    let mut old: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: fd is open for the duration of the call.
    if unsafe { libc::tcgetattr(fd, &mut old) } != 0 {
      bail!("cannot switch off echo on this terminal");
    }
    let mut quiet = old;
    quiet.c_lflag &= !libc::ECHO;
    quiet.c_lflag |= libc::ECHONL;
    *SAVED.lock().unwrap() = Some((fd, old));
    // SAFETY: as above; quiet is a modified copy of valid settings.
    if unsafe { libc::tcsetattr(fd, libc::TCSAFLUSH, &quiet) } != 0 {
      SAVED.lock().unwrap().take();
      bail!("cannot switch off echo on this terminal");
    }
    eprint!("{prompt}");
    let _ = std::io::stderr().flush();
    let mut line = String::new();
    let read = std::io::BufReader::new(&tty).read_line(&mut line);
    restore();
    let n = read.context("cannot read the key")?;
    Ok((n > 0).then(|| line.trim_end_matches(['\r', '\n']).to_string()))
  }

  #[cfg(windows)]
  pub fn read(prompt: &str) -> Result<Option<String>> {
    use std::io::Write;

    use anyhow::Context;

    eprint!("{prompt}");
    let _ = std::io::stderr().flush();
    match rpassword::read_password() {
      Ok(line) => Ok(Some(line)),
      Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(None),
      Err(e) => Err(e).context("cannot read the key"),
    }
  }

  #[cfg(not(any(unix, windows)))]
  pub fn read(_prompt: &str) -> Result<Option<String>> {
    anyhow::bail!("reading a key without echo is not supported here")
  }
}

#[cfg(test)]
mod tests {
  use std::collections::VecDeque;
  use std::io::{BufRead, BufReader, Write};
  use std::net::TcpListener;

  use super::*;

  /// What the scripted user answers, in order.
  #[derive(Debug)]
  enum Answer {
    Pick(Option<usize>),
    Line(String),
    Secret(String),
    Yes,
    No,
  }

  /// Answers from a script and records everything shown.
  struct Script {
    answers: VecDeque<Answer>,
    shown: Vec<String>,
  }

  impl Script {
    fn new(answers: Vec<Answer>) -> Script {
      Script {
        answers: answers.into(),
        shown: Vec::new(),
      }
    }

    fn next(&mut self, asked: &str) -> Answer {
      self.shown.push(asked.to_string());
      self
        .answers
        .pop_front()
        .unwrap_or_else(|| panic!("no answer left for {asked:?}"))
    }

    fn text(&self) -> String {
      self.shown.join("\n")
    }

    fn done(&self) {
      assert!(self.answers.is_empty(), "unused: {:?}", self.answers);
    }
  }

  impl Prompter for Script {
    fn pick(
      &mut self,
      title: &str,
      choices: &[Choice],
    ) -> Result<Option<usize>> {
      let lines: Vec<String> = choices
        .iter()
        .map(|c| format!("{}  {}", c.name, c.about))
        .collect();
      match self.next(&format!("{title}\n{}", lines.join("\n"))) {
        Answer::Pick(i) => Ok(i),
        other => panic!("pick {title:?} got {other:?}"),
      }
    }

    fn line(&mut self, prompt: &str) -> Result<Option<String>> {
      match self.next(prompt) {
        Answer::Line(s) => Ok(Some(s)),
        other => panic!("line {prompt:?} got {other:?}"),
      }
    }

    fn secret(&mut self, prompt: &str) -> Result<Option<String>> {
      match self.next(prompt) {
        Answer::Secret(s) => Ok(Some(s)),
        other => panic!("secret {prompt:?} got {other:?}"),
      }
    }

    fn confirm(&mut self, question: &str, _default: bool) -> Result<bool> {
      match self.next(question) {
        Answer::Yes => Ok(true),
        Answer::No => Ok(false),
        other => panic!("confirm {question:?} got {other:?}"),
      }
    }

    fn say(&mut self, text: &str) {
      self.shown.push(text.to_string());
    }
  }

  const GOOD: &str = "sk-good-key";
  const BAD: &str = "sk-bad-key";

  /// A server that answers `GET /v1/models`: 200 with two models for
  /// [`GOOD`], 401 for anything else; or 404 for every request with
  /// `no_list`.
  fn mock(no_list: bool) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    std::thread::spawn(move || {
      for mut stream in listener.incoming().flatten() {
        let mut auth = String::new();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        loop {
          let mut line = String::new();
          if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
            break;
          }
          if line.to_lowercase().starts_with("authorization:") {
            auth = line.trim().to_string();
          }
        }
        let (status, body) = if no_list {
          ("404 Not Found", "not found".to_string())
        } else if auth.ends_with(&format!("Bearer {GOOD}")) {
          (
            "200 OK",
            r#"{"data":[{"id":"model-b"},{"id":"model-a"}]}"#.to_string(),
          )
        } else {
          (
            "401 Unauthorized",
            r#"{"error":{"message":"Invalid API key"}}"#.to_string(),
          )
        };
        let _ = write!(
          stream,
          "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
           Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
          body.len()
        );
      }
    });
    url
  }

  /// A URL where nothing listens.
  fn dead_url() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    format!("http://{addr}/v1")
  }

  struct Setup {
    dir: tempfile::TempDir,
    env: Env,
  }

  impl Setup {
    fn new(config: &str, locked: bool) -> Setup {
      let dir = tempfile::tempdir().unwrap();
      let path = dir.path().join("config.toml");
      if !config.is_empty() {
        std::fs::write(&path, config).unwrap();
      }
      let env = Env {
        store: Store::files(&dir.path().join("keys")),
        config: Some(path),
        locked,
        saver: None,
      };
      Setup { dir, env }
    }

    fn file(&self) -> FileConfig {
      match std::fs::read_to_string(self.dir.path().join("config.toml")) {
        Ok(text) => config::parse_file_config(&text).unwrap(),
        Err(_) => FileConfig::default(),
      }
    }

    fn config_text(&self) -> String {
      std::fs::read_to_string(self.dir.path().join("config.toml"))
        .unwrap_or_default()
    }

    fn stored(&self, name: &str) -> Option<String> {
      self.env.store.get(name).unwrap().map(|(k, _)| k)
    }
  }

  fn assert_no_key(text: &str) {
    assert!(!text.contains(GOOD) && !text.contains(BAD), "{text}");
  }

  #[tokio::test]
  async fn wrong_key_is_asked_again_and_the_right_one_stored() {
    let url = mock(false);
    let s = Setup::new(
      &format!(
        "# mine\n[providers.gw]\nurl = \"{url}\"\nmodel = \"model-a\"\n"
      ),
      false,
    );
    let mut ui = Script::new(vec![
      Answer::Secret(BAD.into()),
      Answer::Yes, // enter it again
      Answer::Secret(GOOD.into()),
      Answer::Yes, // make it the default
    ]);
    let done = login(&s.file(), Some("gw"), &mut ui, &s.env)
      .await
      .unwrap()
      .expect("logged in");
    ui.done();
    let text = ui.text();
    assert!(
      text.contains("did not accept this key (HTTP 401: Invalid API key)")
    );
    assert!(
      text.contains("✓ The key works (2 models available)."),
      "{text}"
    );
    assert!(text.contains("Key saved to"), "{text}");
    assert_no_key(&text);
    assert_eq!(s.stored("gw").as_deref(), Some(GOOD));
    assert_eq!(done.provider.key.as_deref(), Some(GOOD));
    assert_eq!(done.provider.model.as_deref(), Some("model-a"));
    assert!(done.made_default);
    let config = s.config_text();
    assert!(
      config.starts_with("default = \"gw\"\n# mine\n[providers.gw]"),
      "{config}"
    );
    assert_no_key(&config);
    // Now the provider resolves without anything else configured.
    let def = config::all_providers(&s.file())
      .into_iter()
      .find(|d| d.name == "gw")
      .unwrap();
    assert_eq!(
      s.env.with_store(&def).resolve().unwrap().as_deref(),
      Some(GOOD)
    );
  }

  #[tokio::test]
  async fn giving_up_after_a_rejected_key_changes_nothing() {
    let url = mock(false);
    let s = Setup::new(&format!("[providers.gw]\nurl = \"{url}\"\n"), false);
    let before = s.config_text();
    let mut ui = Script::new(vec![Answer::Secret(BAD.into()), Answer::No]);
    let done = login(&s.file(), Some("gw"), &mut ui, &s.env).await.unwrap();
    ui.done();
    assert!(done.is_none());
    assert_eq!(s.stored("gw"), None);
    assert_eq!(s.config_text(), before);
  }

  #[tokio::test]
  async fn new_server_from_the_picker() {
    let url = mock(false);
    let s = Setup::new("", false);
    // The last entry is "another server".
    let keyed = config::all_providers(&s.file())
      .into_iter()
      .filter(|d| d.auth != Auth::None)
      .count();
    let mut ui = Script::new(vec![
      Answer::Pick(Some(keyed)),
      Answer::Line("localhost:1/v1".into()), // rejected: no scheme
      Answer::Line(url.clone()),
      Answer::Line("Work Box".into()), // rejected: not a valid name
      Answer::Line("openai".into()),   // rejected: taken
      Answer::Line("work".into()),
      Answer::Secret(GOOD.into()),
      Answer::Line("model-c".into()), // not listed
      Answer::No,                     // don't use it anyway
      Answer::Line("model-a".into()),
      Answer::No, // not the default
    ]);
    let done = login(&s.file(), None, &mut ui, &s.env)
      .await
      .unwrap()
      .expect("logged in");
    ui.done();
    let text = ui.text();
    assert!(text.contains(OTHER_SERVER), "{text}");
    assert!(text.contains("must start with http://"), "{text}");
    assert!(
      text.contains("use only letters, digits, - and _ in the name"),
      "{text}"
    );
    assert!(text.contains("`openai` is taken"), "{text}");
    assert!(
      text.contains("does not list a model called `model-c`"),
      "{text}"
    );
    assert_no_key(&text);
    assert!(!done.made_default);
    assert_eq!(done.provider.name, "work");
    assert_eq!(done.provider.url, url);
    assert_eq!(s.stored("work").as_deref(), Some(GOOD));
    let file = s.file();
    assert_eq!(file.default, None);
    assert_eq!(file.providers["work"].url.as_deref(), Some(url.as_str()));
    assert_eq!(file.providers["work"].model.as_deref(), Some("model-a"));
    let config = s.config_text();
    assert!(config.starts_with("# chook configuration."), "{config}");
    assert_no_key(&config);
  }

  #[tokio::test]
  async fn unknown_name_becomes_a_new_server() {
    let url = mock(false);
    let s = Setup::new("", false);
    let mut ui = Script::new(vec![
      Answer::Yes, // set it up as a new server
      Answer::Line(url.clone()),
      Answer::Secret(GOOD.into()),
      Answer::Line("".into()), // no default model
      Answer::Yes,             // default
    ]);
    let done = login(&s.file(), Some("lab"), &mut ui, &s.env)
      .await
      .unwrap()
      .expect("logged in");
    ui.done();
    assert_eq!(done.provider.model, None);
    let file = s.file();
    assert_eq!(file.default.as_deref(), Some("lab"));
    assert_eq!(file.providers["lab"].model, None);
    let e = login(
      &s.file(),
      Some("Bad Name"),
      &mut Script::new(vec![]),
      &s.env,
    )
    .await
    .err()
    .unwrap();
    assert!(e.to_string().contains("not a provider chook knows"), "{e}");
  }

  #[tokio::test]
  async fn provider_without_a_model_list_is_accepted_with_a_note() {
    let url = mock(true);
    let s = Setup::new(
      &format!(
        "default = \"nl\"\n[providers.nl]\nurl = \"{url}\"\nmodel = \"m\"\n"
      ),
      false,
    );
    let mut ui = Script::new(vec![Answer::Secret(GOOD.into())]);
    let done = login(&s.file(), Some("nl"), &mut ui, &s.env)
      .await
      .unwrap()
      .expect("logged in");
    ui.done();
    assert!(
      ui.text().contains("does not list its models"),
      "{}",
      ui.text()
    );
    assert!(!done.made_default, "already the default: not asked");
    assert_eq!(s.stored("nl").as_deref(), Some(GOOD));
  }

  #[tokio::test]
  async fn unreachable_server_can_be_saved_anyway() {
    let url = dead_url();
    let s = Setup::new(
      &format!("[providers.off]\nurl = \"{url}\"\nmodel = \"m\"\n"),
      false,
    );
    let mut ui = Script::new(vec![
      Answer::Secret(GOOD.into()),
      Answer::Yes, // save anyway
      Answer::No,  // not the default
    ]);
    login(&s.file(), Some("off"), &mut ui, &s.env)
      .await
      .unwrap()
      .expect("logged in");
    ui.done();
    assert!(
      ui.text().contains("Could not check the key"),
      "{}",
      ui.text()
    );
    assert_eq!(s.stored("off").as_deref(), Some(GOOD));
  }

  #[tokio::test]
  async fn locked_session_uses_the_key_without_saving() {
    let url = mock(false);
    let config = format!("[providers.gw]\nurl = \"{url}\"\n");
    let s = Setup::new(&config, true);
    let mut ui = Script::new(vec![
      Answer::Secret(GOOD.into()),
      Answer::Line("model-b".into()),
    ]);
    let done = login(&s.file(), Some("gw"), &mut ui, &s.env)
      .await
      .unwrap()
      .expect("logged in");
    ui.done();
    assert!(ui.text().contains("chook --login gw"), "{}", ui.text());
    assert_eq!(done.provider.key.as_deref(), Some(GOOD));
    assert_eq!(done.provider.model.as_deref(), Some("model-b"));
    assert_eq!(s.stored("gw"), None);
    assert_eq!(s.config_text(), config);
    assert!(!s.dir.path().join("keys").exists());
  }

  #[tokio::test]
  async fn locked_session_saves_through_the_saver() {
    let url = mock(false);
    let config = format!("[providers.gw]\nurl = \"{url}\"\n");
    let mut s = Setup::new(&config, true);
    let seen: Arc<std::sync::Mutex<Vec<SaveLogin>>> = Arc::default();
    let log = Arc::clone(&seen);
    s.env.saver = Some(Saver(Arc::new(move |req| {
      log.lock().unwrap().push(req.clone());
      Ok(vec!["Key saved by the supervisor.".to_string()])
    })));
    let mut ui = Script::new(vec![
      Answer::Secret(GOOD.into()),
      Answer::Line("model-b".into()),
      Answer::Yes,
    ]);
    let done = login(&s.file(), Some("gw"), &mut ui, &s.env)
      .await
      .unwrap()
      .expect("logged in");
    ui.done();
    assert!(done.made_default);
    assert!(
      ui.text().contains("Key saved by the supervisor."),
      "{}",
      ui.text()
    );
    let seen = seen.lock().unwrap();
    assert_eq!(
      *seen,
      [SaveLogin {
        provider: "gw".into(),
        url: None,
        model: Some("model-b".into()),
        key: GOOD.into(),
        make_default: true,
      }]
    );
    // chook itself wrote nothing.
    assert_eq!(s.stored("gw"), None);
    assert_eq!(s.config_text(), config);
    assert!(
      !format!("{:?}", seen[0]).contains(GOOD),
      "Debug hides the key"
    );
  }

  #[tokio::test]
  async fn a_scripted_login_keeps_a_working_key_and_refuses_a_bad_one() {
    let url = mock(false);
    let s = Setup::new("# Mine.\n", false);
    // A new server with a model it lists, made the default.
    let mut ui = Scripted {
      url: Some(url.clone()),
      key: Some(GOOD.into()),
      model: Some("model-a".into()),
      make_default: true,
      ..Scripted::default()
    };
    let done = login(&s.file(), Some("work"), &mut ui, &s.env).await;
    assert!(done.unwrap().is_some_and(|d| d.made_default));
    assert_eq!(s.stored("work").as_deref(), Some(GOOD));
    let cfg = s.file();
    assert_eq!(cfg.default.as_deref(), Some("work"));
    assert_eq!(cfg.providers["work"].url.as_deref(), Some(url.as_str()));
    assert_eq!(cfg.providers["work"].model.as_deref(), Some("model-a"));
    assert!(ui.said.iter().any(|l| l.contains("The key works")));
    assert_no_key(&ui.said.join("\n"));
    // A wrong key: tried once, not kept, and the reason is the last
    // warning.
    let mut ui = Scripted {
      key: Some(BAD.into()),
      ..Scripted::default()
    };
    let done = login(&s.file(), Some("work"), &mut ui, &s.env).await;
    assert!(done.unwrap().is_none());
    assert_eq!(s.stored("work").as_deref(), Some(GOOD));
    assert!(ui.warned.last().unwrap().contains("did not accept"));
    // An unknown name without a URL is not set up.
    let mut ui = Scripted {
      key: Some(GOOD.into()),
      ..Scripted::default()
    };
    let done = login(&s.file(), Some("other"), &mut ui, &s.env).await;
    assert!(done.unwrap().is_none());
    assert_eq!(s.stored("other"), None);
    // An unreachable server: the key is not kept without a yes.
    let s = Setup::new("", false);
    let mut ui = Scripted {
      url: Some(dead_url()),
      key: Some(GOOD.into()),
      ..Scripted::default()
    };
    let done = login(&s.file(), Some("gone"), &mut ui, &s.env).await;
    assert!(done.unwrap().is_none());
    assert_eq!(s.stored("gone"), None);
    assert!(ui.warned.last().unwrap().contains("Could not check"));
  }

  #[tokio::test]
  async fn a_name_with_capital_letters_is_logged_in_and_keeps_its_key() {
    let url = mock(false);
    let s = Setup::new("# Mine.\n", false);
    // A new server named with capitals, as `chook config login Work`.
    let mut ui = Scripted {
      url: Some(url.clone()),
      key: Some(GOOD.into()),
      model: Some("model-a".into()),
      ..Scripted::default()
    };
    let done = login(&s.file(), Some("Work"), &mut ui, &s.env).await;
    assert!(done.unwrap().is_some(), "{:?}", ui.warned);
    assert_eq!(s.stored("Work").as_deref(), Some(GOOD));
    assert_eq!(s.stored("work"), None);
    let cfg = s.file();
    assert_eq!(cfg.providers["Work"].url.as_deref(), Some(url.as_str()));
    // The same through the name prompt of `chook --login`.
    let mut ui = Script::new(vec![
      Answer::Yes, // set it up as a new server
      Answer::Line(url.clone()),
      Answer::Secret(GOOD.into()),
      Answer::Line("".into()), // no default model
      Answer::No,              // not the default
    ]);
    let done = login(&s.file(), Some("OpenAI-Test"), &mut ui, &s.env)
      .await
      .unwrap();
    ui.done();
    assert!(done.is_some());
    assert_eq!(s.stored("OpenAI-Test").as_deref(), Some(GOOD));
    // A provider of the config file with capitals that has its key
    // from a file of its own keeps it; a new key is stored beside it.
    let key_file = s.dir.path().join("lab-key");
    std::fs::write(&key_file, "sk-from-file\n").unwrap();
    let text = format!(
      "[providers.Lab]\nurl = \"{url}\"\nmodel = \"model-a\"\n\
       key_file = '{}'\n",
      key_file.display()
    );
    std::fs::write(s.dir.path().join("config.toml"), text).unwrap();
    let lab = config::all_providers(&s.file())
      .into_iter()
      .find(|d| d.name == "Lab")
      .unwrap();
    assert_eq!(lab.key.resolve().unwrap().as_deref(), Some("sk-from-file"));
    let mut ui = Scripted {
      key: Some(GOOD.into()),
      ..Scripted::default()
    };
    let done = login(&s.file(), Some("Lab"), &mut ui, &s.env).await;
    assert!(done.unwrap().is_some(), "{:?}", ui.warned);
    assert_eq!(s.stored("Lab").as_deref(), Some(GOOD));
  }

  #[test]
  fn saving_a_login_now_writes_key_and_settings() {
    let s = Setup::new("# Mine.\n", false);
    let req = SaveLogin {
      provider: "work".into(),
      url: Some("https://llm.example.com/v1".into()),
      model: Some("m-1".into()),
      key: GOOD.into(),
      make_default: true,
    };
    let messages =
      save_login_now(&s.env.store, s.env.config.as_deref(), &s.file(), &req)
        .unwrap();
    assert_eq!(messages.len(), 2, "{messages:?}");
    assert_eq!(s.stored("work").as_deref(), Some(GOOD));
    let cfg = s.file();
    assert_eq!(cfg.default.as_deref(), Some("work"));
    assert_eq!(cfg.providers["work"].model.as_deref(), Some("m-1"));
    assert!(s.config_text().starts_with("# Mine."));
  }

  #[tokio::test]
  async fn keyless_providers_and_cancelling() {
    let s = Setup::new("", false);
    let mut ui = Script::new(vec![]);
    let done = login(&s.file(), Some("ollama"), &mut ui, &s.env)
      .await
      .unwrap();
    assert!(done.is_none());
    assert!(ui.text().contains("needs no key"));
    let mut ui = Script::new(vec![Answer::Pick(None)]);
    assert!(
      login(&s.file(), None, &mut ui, &s.env)
        .await
        .unwrap()
        .is_none()
    );
    let mut ui = Script::new(vec![Answer::Secret("".into())]);
    let done = login(&s.file(), Some("mistral"), &mut ui, &s.env).await;
    assert!(done.unwrap().is_none());
    assert_eq!(s.stored("mistral"), None);
  }

  #[test]
  fn logout_asks_and_removes_the_key() {
    let s = Setup::new("", false);
    s.env.store.save("mistral", GOOD).unwrap();
    // Declined: kept.
    let mut ui = Script::new(vec![Answer::No]);
    assert!(
      !logout(&s.file(), Some("mistral"), &mut ui, &s.env, true).unwrap()
    );
    assert!(s.stored("mistral").is_some());
    // Picked from the list of stored keys, confirmed.
    let mut ui = Script::new(vec![Answer::Pick(Some(0)), Answer::Yes]);
    assert!(logout(&s.file(), None, &mut ui, &s.env, true).unwrap());
    ui.done();
    assert!(
      ui.text().contains("mistral  stored (file)"),
      "{}",
      ui.text()
    );
    assert_eq!(s.stored("mistral"), None);
    // Nothing left.
    let mut ui = Script::new(vec![]);
    assert!(!logout(&s.file(), None, &mut ui, &s.env, true).unwrap());
    assert!(ui.text().contains("No keys are stored."));
    let mut ui = Script::new(vec![]);
    assert!(
      !logout(&s.file(), Some("mistral"), &mut ui, &s.env, false).unwrap()
    );
    // A locked session refuses.
    let locked = Env {
      locked: true,
      ..s.env.clone()
    };
    let e = logout(&s.file(), Some("x"), &mut ui, &locked, true).unwrap_err();
    assert!(e.to_string().contains("chook --logout x"), "{e}");
  }

  #[test]
  fn urls_and_suggested_names() {
    assert_eq!(
      check_url(" https://h.example/v1/ "),
      Ok("https://h.example/v1".into())
    );
    assert!(check_url("h.example/v1").is_err());
    assert!(check_url("https://").is_err());
    // A request's path pasted with the address goes.
    assert_eq!(
      provider_url("https://h.example/v1/chat/completions"),
      Ok("https://h.example/v1".into())
    );
    assert_eq!(
      provider_url("https://h.example/v1/models/ "),
      Ok("https://h.example/v1".into())
    );
    assert_eq!(
      provider_url("https://h.example/v1/"),
      Ok("https://h.example/v1".into())
    );
    assert!(provider_url("https://h.example/chat/completions").is_ok());
    // Only an address without a path gets /v1 tried.
    assert_eq!(
      with_v1("http://localhost:8080/").as_deref(),
      Some("http://localhost:8080/v1")
    );
    assert_eq!(with_v1("https://h.example/api"), None);
    assert_eq!(with_v1("https://h.example/v1"), None);
    let defs = config::all_providers(&FileConfig::default());
    assert_eq!(
      suggest_name("https://llm.example.com/v1", &defs).as_deref(),
      Some("llm")
    );
    assert_eq!(
      suggest_name("https://api.openai.com/v1", &defs).as_deref(),
      Some("api")
    );
    assert_eq!(suggest_name("https://openai.example/v1", &defs), None);
    assert_eq!(suggest_name("http://127.0.0.1:8080/v1", &defs), None);
    assert_eq!(suggest_name("http://localhost:8080/v1", &defs), None);
  }
}
