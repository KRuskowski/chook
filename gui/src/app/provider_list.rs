//! Settings › Providers: the user's own providers as a short list (those
//! of the config file and those with a key from anywhere), each with
//! its status in words, the default to click, Edit, Check and Remove;
//! and "Add a provider", a chooser of the user's own server or one of
//! the services chook knows, which only then asks for a key.
//!
//! The list is always the last `chook config show --json`: every change
//! (added, changed, removed, a new default) reads it again, and the
//! row of a change in progress stays greyed until that report came in,
//! so the list never shows what the file no longer says.

use super::settings::{LoginForm, SET_EDIT_MODEL_ID};
use super::*;
use chook_protocol::{
  ConfigReport, LoginReport, ProviderModels, ProviderReport,
};

/// What is known of whether a provider answers with its key.
#[derive(Debug, Clone, PartialEq)]
pub enum Reach {
  /// Its key is being tried.
  Checking,
  /// It answered with its list of models (sorted), and the one chook
  /// recommends among them.
  Works(Vec<String>, Option<String>),
  /// It answered, but lists no models: the key could not be tried.
  Unlisted,
  /// It did not work: `rejected`, `unreachable`, `unexpected` or
  /// `refused`, and the details.
  Problem { kind: String, detail: String },
}

/// [`Reach`] as the app keeps it.
#[derive(Debug, Clone, PartialEq)]
pub struct ReachEntry {
  pub reach: Reach,
  /// Learnt from a login whose settings were not read back yet: the
  /// report that follows (with the provider changed) keeps it.
  fresh: bool,
}

/// How a status chip looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
  Good,
  Bad,
  Warn,
  Quiet,
  Busy,
}

/// A provider's row while a change of it runs: greyed, with what runs.
#[derive(Debug, Clone, PartialEq)]
pub struct RowBusy {
  /// "Removing…", "Saving…", "Checking…".
  pub what: String,
  /// The change was written: the row is freed by the report that
  /// follows.
  pub written: bool,
  /// Seconds it has run (a check that waits for a server says so).
  pub waited: f32,
}

/// A service chook knows (a built-in provider), for the chooser and the
/// list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Service {
  pub name: &'static str,
  /// What people call it.
  pub title: &'static str,
  /// One line under it in the chooser.
  pub blurb: &'static str,
}

/// The services chook knows, in the chooser's order.
pub const SERVICES: &[Service] = &[
  Service {
    name: "openai",
    title: "OpenAI",
    blurb: "GPT models · API key",
  },
  Service {
    name: "anthropic",
    title: "Anthropic",
    blurb: "Claude · API key or ant sign-in",
  },
  Service {
    name: "gemini",
    title: "Google Gemini",
    blurb: "API key from AI Studio",
  },
  Service {
    name: "mistral",
    title: "Mistral",
    blurb: "API key",
  },
  Service {
    name: "deepseek",
    title: "DeepSeek",
    blurb: "API key",
  },
  Service {
    name: "groq",
    title: "Groq",
    blurb: "fast open models · API key",
  },
  Service {
    name: "xai",
    title: "xAI",
    blurb: "Grok · API key",
  },
  Service {
    name: "openrouter",
    title: "OpenRouter",
    blurb: "many models, one key",
  },
  Service {
    name: "together",
    title: "Together AI",
    blurb: "open models · API key",
  },
  Service {
    name: "ollama",
    title: "Ollama",
    blurb: "on this computer · no key",
  },
];

/// The service `name` is, if chook knows it.
pub fn service(name: &str) -> Option<&'static Service> {
  SERVICES.iter().find(|s| s.name == name)
}

/// What a built-in provider is called next to its name in the list
/// ("anthropic  Claude"); none for the user's own.
pub fn service_title(p: &ProviderReport) -> Option<&'static str> {
  if !p.builtin {
    return None;
  }
  match p.name.as_str() {
    "anthropic" => Some("Claude"),
    name => service(name).map(|s| s.title),
  }
}

/// The user's providers, as the list shows them, in the order of the
/// report: those the config file has, the default, and the built-in
/// ones with a key from anywhere (a variable, a key file, a command,
/// the keyring). Built-in ones without a key are not the user's: they
/// are in the chooser.
pub fn listed(report: &ConfigReport) -> Vec<&ProviderReport> {
  report
    .providers
    .iter()
    .filter(|p| p.configured || p.default || (p.key.needed && p.key.available))
    .collect()
}

/// The services the chooser offers: the built-in providers that are not
/// in the list yet, in the order of [`SERVICES`] (others chook knows
/// after them).
pub fn chooser_services(report: &ConfigReport) -> Vec<&ProviderReport> {
  let mine = listed(report);
  let mut out: Vec<&ProviderReport> = report
    .providers
    .iter()
    .filter(|p| p.builtin && !mine.iter().any(|m| m.name == p.name))
    .collect();
  out.sort_by_key(|p| {
    SERVICES
      .iter()
      .position(|s| s.name == p.name)
      .unwrap_or(SERVICES.len())
  });
  out
}

/// Whether `p` can be made the default: it has a key (or needs none)
/// and a model, so that a new session can start with it.
pub fn can_be_default(p: &ProviderReport) -> bool {
  providers::has_key(p) && p.model.is_some()
}

/// The status chip of `p`: its words and how it looks. A provider
/// without a key says so whatever was learnt before.
pub fn status_chip(
  p: &ProviderReport,
  reach: Option<&Reach>,
) -> (String, Tone) {
  if p.key.needed && !p.key.available {
    return ("no key".into(), Tone::Warn);
  }
  match reach {
    Some(Reach::Checking) => ("checking…".into(), Tone::Busy),
    Some(Reach::Works(models, _)) => {
      let n = chat_models(models, "").len();
      let words = match n {
        0 => "works".to_string(),
        1 => "works · 1 model".to_string(),
        n => format!("works · {n} models"),
      };
      (words, Tone::Good)
    }
    Some(Reach::Unlisted) => ("answers · lists no models".into(), Tone::Quiet),
    Some(Reach::Problem { kind, .. }) => {
      let words = match kind.as_str() {
        "rejected" => "key rejected",
        "unreachable" => "unreachable",
        "unexpected" => "unexpected answer",
        _ => "does not work",
      };
      (words.into(), Tone::Bad)
    }
    None => ("not checked yet".into(), Tone::Quiet),
  }
}

/// What the row says under its status, when there is more to say: why
/// there is no key, or what went wrong.
pub fn status_detail(
  p: &ProviderReport,
  reach: Option<&Reach>,
) -> Option<String> {
  if p.key.needed && !p.key.available {
    return Some(format!(
      "{} has no key yet: Edit › New key… adds one.",
      p.name
    ));
  }
  match reach {
    Some(Reach::Problem { kind, detail }) => {
      let report = LoginReport {
        problem: Some(chook_protocol::LoginProblem {
          kind: kind.clone(),
          detail: detail.clone(),
        }),
        ..LoginReport::default()
      };
      Some(login_problem(&report))
    }
    Some(Reach::Unlisted) => Some(format!(
      "{} lists no models, so its key cannot be tried before the first \
       question.",
      p.name
    )),
    _ => None,
  }
}

/// The provider a `chook config` command changes, if one.
pub(super) fn provider_of(job: &ConfigJob) -> Option<String> {
  match job {
    ConfigJob::Remove(p)
    | ConfigJob::Logout(p)
    | ConfigJob::UseAnt(p)
    | ConfigJob::Check(p) => Some(p.clone()),
    ConfigJob::Login { provider, .. } => Some(provider.clone()),
    ConfigJob::Set { changes, .. } => changes.iter().find_map(|(k, v)| {
      if k == "default" {
        return v.clone();
      }
      let rest = k.strip_prefix("providers.")?;
      rest.split_once('.').map(|(name, _)| name.to_string())
    }),
    ConfigJob::Show => None,
  }
}

/// A stop of the keyboard's Tab order in the providers' part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
  /// A text field (its id).
  Field(&'static str),
  /// A button (its action).
  Action(String),
}

/// The fingerprint of one provider: its address, model and key.
fn print_of(p: &ProviderReport) -> String {
  format!(
    "{}|{:?}|{}|{}|{}",
    p.url, p.model, p.key.available, p.key.kind, p.key.source
  )
}

impl App {
  /// What is known of whether `name` answers.
  pub fn provider_reach(&self, name: &str) -> Option<&Reach> {
    self.provider_reach.get(name).map(|e| &e.reach)
  }

  pub(super) fn set_reach(&mut self, name: &str, reach: Reach, fresh: bool) {
    self
      .provider_reach
      .insert(name.to_string(), ReachEntry { reach, fresh });
  }

  /// The report came in after `old`: what was learnt of a provider that
  /// changed since (another key, address or model) is forgotten, unless
  /// a login just learnt it.
  pub(super) fn reach_reported(&mut self, old: Option<&ConfigReport>) {
    let (Some(old), Some(new)) = (old, &self.config.report) else {
      return;
    };
    let before: HashMap<&str, String> = old
      .providers
      .iter()
      .map(|p| (p.name.as_str(), print_of(p)))
      .collect();
    let now: HashMap<String, String> = new
      .providers
      .iter()
      .map(|p| (p.name.clone(), print_of(p)))
      .collect();
    self.provider_reach.retain(|name, e| {
      let same = before.get(name.as_str()) == now.get(name);
      let keep = (same && now.contains_key(name)) || e.fresh;
      e.fresh = false;
      keep
    });
  }

  /// The row of `name` greys while `what` runs.
  pub(super) fn row_busy(&mut self, name: &str, what: &str) {
    if let Some(v) = &mut self.settings_view {
      v.busy.insert(
        name.to_string(),
        RowBusy {
          what: what.to_string(),
          written: false,
          waited: 0.0,
        },
      );
    }
  }

  /// A change of `name` was written (or refused): its row is freed by
  /// the report that follows.
  pub(super) fn row_written(&mut self, name: &str) {
    if let Some(b) = self
      .settings_view
      .as_mut()
      .and_then(|v| v.busy.get_mut(name))
    {
      b.written = true;
    }
  }

  /// A report came in: the rows whose change was written show it now.
  pub(super) fn rows_settled(&mut self) {
    if let Some(v) = &mut self.settings_view {
      v.busy.retain(|_, b| !b.written);
    }
  }

  /// Whether the row of `name` waits for a change.
  pub fn row_is_busy(&self, name: &str) -> bool {
    self
      .settings_view
      .as_ref()
      .is_some_and(|v| v.busy.contains_key(name))
  }

  /// `name`'s key tried (`chook config check`), from its row.
  pub(super) fn check_provider(&mut self, name: &str) {
    if self.row_is_busy(name) {
      return;
    }
    self.row_busy(name, "Checking…");
    self.set_reach(name, Reach::Checking, false);
    let job = ConfigJob::Check(name.to_string());
    self.glue.push(GlueRequest::Config(job));
  }

  /// What `chook config check --json` found: the row's status, and the
  /// models for the edit form when it is open.
  pub(super) fn check_done(
    &mut self,
    provider: &str,
    result: Result<String, String>,
  ) {
    let report = result.and_then(|text| {
      serde_json::from_str::<LoginReport>(&text).map_err(|e| {
        format!("chook answered in a way this app cannot read ({e})")
      })
    });
    let reach = match report {
      Ok(r) if r.ok && r.checked => Reach::Works(r.models, r.recommended),
      Ok(r) if r.ok => Reach::Unlisted,
      Ok(r) => match r.problem {
        Some(p) => Reach::Problem {
          kind: p.kind,
          detail: p.detail,
        },
        None => Reach::Problem {
          kind: "refused".into(),
          detail: "chook kept no answer".into(),
        },
      },
      Err(why) => Reach::Problem {
        kind: "failed".into(),
        detail: why,
      },
    };
    if let Some(v) = &mut self.settings_view {
      v.busy.remove(provider);
      if let (Some(e), Reach::Works(models, recommended)) =
        (&mut v.edit, &reach)
        && e.provider == provider
      {
        e.models = models.clone();
        e.recommended = recommended.clone();
      }
    }
    self.set_reach(provider, reach, false);
  }

  /// What `chook config models NAME --json` said, for the list's status
  /// too (the model picker asks for it).
  pub(super) fn reach_from_models(&mut self, name: &str, r: &ProviderModels) {
    if self.provider_reach(name) == Some(&Reach::Checking) {
      return;
    }
    let reach = match &r.problem {
      Some(p) => Reach::Problem {
        kind: p.kind.clone(),
        detail: p.detail.clone(),
      },
      None if r.listed => Reach::Works(
        r.models.iter().map(|m| m.id.clone()).collect(),
        r.models
          .iter()
          .find(|m| m.recommended)
          .map(|m| m.id.clone()),
      ),
      None => Reach::Unlisted,
    };
    self.set_reach(name, reach, false);
  }

  /// `name` is to be the default but has no model: its edit form opens
  /// with its models to pick from (asked for when not known), and saving
  /// its model makes it the default.
  fn default_after_model(&mut self, name: &str) {
    let open = self
      .settings_view
      .as_ref()
      .and_then(|v| v.edit.as_ref())
      .is_some_and(|e| e.provider == name);
    if !open {
      self.settings_click("cfg-edit", name);
    }
    let mut ask = false;
    if let Some(e) = self.settings_view.as_mut().and_then(|v| v.edit.as_mut()) {
      e.then_default = true;
      ask = e.models.is_empty();
    }
    if ask {
      self.check_provider(name);
    }
  }

  /// The clicks of the list and the chooser; false when `verb` is not
  /// theirs.
  pub(super) fn provider_list_click(&mut self, verb: &str, arg: &str) -> bool {
    match verb {
      "cfg-default" => {
        // A key but no model: its model is asked for first, under its
        // row; saved, it becomes the default.
        let needs_model = self.config.report.as_ref().is_some_and(|r| {
          r.providers.iter().any(|p| {
            p.name == arg
              && !p.default
              && providers::has_key(p)
              && p.model.is_none()
          })
        });
        if needs_model {
          self.default_after_model(arg);
          return true;
        }
        let ok = self.config.report.as_ref().is_some_and(|r| {
          r.providers
            .iter()
            .any(|p| p.name == arg && !p.default && can_be_default(p))
        });
        if ok && !self.row_is_busy(arg) {
          self.row_busy(arg, "Making it the default…");
          let changes = vec![("default".to_string(), Some(arg.to_string()))];
          self.config_set("providers", changes);
        }
      }
      "cfg-check" => self.check_provider(arg),
      "cfg-remove" => {
        if let Some(v) = &mut self.settings_view {
          v.remove = Some(arg.to_string());
          v.edit = None;
          v.login = None;
          v.added = None;
        }
      }
      "cfg-remove-no" => {
        if let Some(v) = &mut self.settings_view {
          v.remove = None;
        }
      }
      "cfg-remove-yes" => {
        let asked = self
          .settings_view
          .as_ref()
          .is_some_and(|v| v.remove.as_deref() == Some(arg));
        if asked && !self.row_is_busy(arg) {
          if let Some(v) = &mut self.settings_view {
            v.remove = None;
            v.pending += 1;
            v.errors.remove(&format!("row:{arg}"));
            v.focus = None;
          }
          self.row_busy(arg, "Removing…");
          let job = ConfigJob::Remove(arg.to_string());
          self.glue.push(GlueRequest::Config(job));
        }
      }
      "cfg-add" => {
        if let Some(v) = &mut self.settings_view {
          v.chooser = !v.chooser;
          v.login = v.login.take().filter(|_| !v.chooser);
          v.added = None;
          v.edit = None;
          v.remove = None;
          v.reveal = v.chooser;
        }
        self.interaction.focused_id = None;
      }
      "cfg-add-close" => {
        if let Some(v) = &mut self.settings_view {
          v.chooser = false;
        }
      }
      "cfg-add-own" => self.open_login("", true),
      "cfg-add-service" => self.open_service(arg),
      _ => return false,
    }
    true
  }

  /// The form for a service picked in the chooser: its key (and its
  /// model when chook has none for it); for one that needs no key (a
  /// server on this computer) its address and model.
  pub(super) fn open_service(&mut self, name: &str) {
    let p = self
      .config
      .report
      .as_ref()
      .and_then(|r| r.providers.iter().find(|p| p.name == name))
      .cloned();
    let Some(p) = p else {
      return;
    };
    self.open_login(name, false);
    let keyless = !p.key.needed;
    if let Some(f) = self.login_form() {
      f.service = true;
      f.keyless = keyless;
      if keyless {
        f.url = p.url.clone();
      }
    }
    if keyless {
      self.interaction.focused_id = Some(super::settings::SET_URL_ID.into());
    }
  }

  /// The Tab order of the providers' part, as it is drawn: Add a
  /// provider and the chooser or form under it, then each row's buttons
  /// and what opened under it.
  pub fn provider_stops(&self) -> Vec<Stop> {
    let mut out = Vec::new();
    let (Some(v), Some(report)) = (&self.settings_view, &self.config.report)
    else {
      return out;
    };
    let act = |s: String| Stop::Action(s);
    let shown: Vec<&ProviderReport> = listed(report);
    let login_under = |name: &str| {
      v.login
        .as_ref()
        .is_some_and(|f| !f.new && !f.service && f.provider == name)
    };
    out.push(act("cfg-add".into()));
    if v.chooser {
      out.push(act("cfg-add-own".into()));
      for p in chooser_services(report) {
        out.push(act(format!("cfg-add-service:{}", p.name)));
      }
      out.push(act("cfg-add-close".into()));
    }
    if let Some(f) = &v.login
      && (f.new || f.service)
    {
      let no_model = report
        .providers
        .iter()
        .find(|p| p.name == f.provider)
        .is_none_or(|p| p.model.is_none());
      out.extend(login_stops(f, no_model));
    }
    if let Some(a) = &v.added
      && !shown.iter().any(|p| p.name == a.provider)
    {
      out.push(act("cfg-added-done".into()));
    }
    for p in &shown {
      let n = &p.name;
      if !v.busy.contains_key(n) {
        if !p.default && can_be_default(p) {
          out.push(act(format!("cfg-default:{n}")));
        }
        out.push(act(format!("cfg-edit:{n}")));
        if providers::has_key(p) {
          out.push(act(format!("cfg-check:{n}")));
        }
        out.push(act(format!("cfg-remove:{n}")));
      }
      if v.remove.as_deref() == Some(n) {
        out.push(act("cfg-remove-no".into()));
        out.push(act(format!("cfg-remove-yes:{n}")));
      }
      if let Some(e) = v.edit.as_ref().filter(|e| &e.provider == n) {
        if e.own {
          out.push(Stop::Field(super::settings::SET_EDIT_URL_ID));
        }
        out.push(Stop::Field(SET_EDIT_MODEL_ID));
        if p.key.needed {
          out.push(act("cfg-edit-key".into()));
        }
        if n == "anthropic" && !signs_in_with_ant(p) {
          out.push(act("cfg-ant:anthropic".into()));
        }
        out.push(act("cfg-edit-cancel".into()));
        out.push(act("cfg-edit-save".into()));
      }
      if login_under(n)
        && let Some(f) = &v.login
      {
        out.extend(login_stops(f, p.model.is_none()));
      }
      if v.added.as_ref().is_some_and(|a| &a.provider == n) {
        if p.model.is_none() {
          out.push(Stop::Field(super::settings::SET_ADDED_MODEL_ID));
        }
        out.push(act("cfg-added-done".into()));
      }
    }
    out
  }

  /// Tab and Shift+Tab through the providers' part, Enter and Space on
  /// the button that has the keys. Returns whether the key was used.
  pub(super) fn provider_list_key(&mut self, ev: &InputEvent) -> bool {
    let InputEvent::Key { key, mods, .. } = ev else {
      return false;
    };
    if mods.ctrl || mods.alt || mods.logo {
      return false;
    }
    let on_show = self.settings_view.as_ref().is_some_and(|v| {
      v.section == Section::Providers && v.query.trim().is_empty()
    });
    if !on_show {
      return false;
    }
    match key {
      Key::Tab => {
        let stops = self.provider_stops();
        if stops.is_empty() {
          return false;
        }
        let field = self.interaction.focused_id.clone();
        let focus = self.settings_view.as_ref().and_then(|v| v.focus.clone());
        let at = stops.iter().position(|s| match s {
          Stop::Field(id) => field.as_deref() == Some(*id),
          Stop::Action(a) => field.is_none() && focus.as_deref() == Some(a),
        });
        // From the search box Tab goes to the list; another field
        // that is not the list's keeps its Tab.
        let elsewhere = field.as_deref().is_some_and(|f| f != SET_SEARCH_ID);
        if at.is_none() && elsewhere {
          return false;
        }
        let n = stops.len();
        let next = match (at, mods.shift) {
          (None, false) => 0,
          (None, true) => n - 1,
          (Some(i), false) => (i + 1) % n,
          (Some(i), true) => (i + n - 1) % n,
        };
        self.focus_stop(&stops[next]);
        true
      }
      Key::Enter | Key::Space if self.interaction.focused_id.is_none() => {
        let Some(action) =
          self.settings_view.as_ref().and_then(|v| v.focus.clone())
        else {
          return false;
        };
        let asked = self.settings_view.as_ref().and_then(|v| v.remove.clone());
        self.click(&action);
        // Where the keys go next: into what opened, else they stay on
        // the button; one that is gone (a row removed, a form closed)
        // leaves them at the first stop.
        let into = match action.split_once(':') {
          Some(("cfg-remove", name)) => Some(format!("cfg-remove-yes:{name}")),
          Some(("cfg-remove-yes", name)) => Some(format!("cfg-remove:{name}")),
          Some(("cfg-add-service", _)) => None,
          None if action == "cfg-add" => Some("cfg-add-own".to_string()),
          None if action == "cfg-remove-no" => {
            asked.map(|n| format!("cfg-remove:{n}"))
          }
          None if action == "cfg-add-close" => Some("cfg-add".to_string()),
          _ => Some(action.clone()),
        };
        if let Some(v) = &mut self.settings_view {
          v.focus = into;
        }
        let stops = self.provider_stops();
        let still = self
          .settings_view
          .as_ref()
          .and_then(|v| v.focus.clone())
          .is_some_and(|f| stops.contains(&Stop::Action(f)));
        if !still
          && self.interaction.focused_id.is_none()
          && let Some(v) = &mut self.settings_view
        {
          v.focus = stops.iter().find_map(|s| match s {
            Stop::Action(a) => Some(a.clone()),
            Stop::Field(_) => None,
          });
        }
        true
      }
      _ => false,
    }
  }

  fn focus_stop(&mut self, stop: &Stop) {
    match stop {
      Stop::Field(id) => {
        self.interaction.focused_id = Some((*id).into());
        if let Some(v) = &mut self.settings_view {
          v.focus = None;
        }
      }
      Stop::Action(a) => {
        self.interaction.focused_id = None;
        if let Some(v) = &mut self.settings_view {
          v.focus = Some(a.clone());
          v.reveal_focus = true;
        }
      }
    }
  }

  /// After the layout: the button that has the keys scrolled into view.
  pub(super) fn reveal_focus(&mut self) {
    let Some(v) = &mut self.settings_view else {
      return;
    };
    if !v.reveal_focus {
      return;
    }
    v.reveal_focus = false;
    let Some(focus) = v.focus.clone() else {
      return;
    };
    self.scroll_into_view(&focus);
  }

  /// Scrolls the settings' content so that the widget `id` is in view,
  /// its top first when it is taller than the view; whether it moved.
  pub(super) fn scroll_into_view(&mut self, id: &str) -> bool {
    let pane_id = crate::view::settings::CONTENT_ID;
    let target = absolute_bounds(&self.ui, &self.interaction, id);
    let pane = absolute_bounds(&self.ui, &self.interaction, pane_id);
    let (Some(card), Some(pane)) = (target, pane) else {
      return false;
    };
    let margin = 16.0;
    let mut dy = 0.0;
    let bottom = card.y + card.height + margin;
    if bottom > pane.y + pane.height {
      dy = bottom - (pane.y + pane.height);
    }
    if card.y - dy < pane.y + margin {
      dy = card.y - pane.y - margin;
    }
    if dy.abs() < 1.0 {
      return false;
    }
    let off = self
      .interaction
      .scroll_offsets
      .entry(pane_id.to_string())
      .or_insert(Vec2::ZERO);
    off.y = (off.y + dy).max(0.0);
    self.build_tree();
    true
  }
}

/// The Tab stops of a login form: its fields, then its buttons.
fn login_stops(f: &LoginForm, no_model: bool) -> Vec<Stop> {
  use super::settings::{
    SET_KEY_ID, SET_LOGIN_MODEL_ID, SET_NAME_ID, SET_URL_ID,
  };
  let mut out = Vec::new();
  if f.new {
    out.push(Stop::Field(SET_NAME_ID));
  }
  if f.new || f.keyless {
    out.push(Stop::Field(SET_URL_ID));
  }
  if !f.keyless {
    out.push(Stop::Field(SET_KEY_ID));
    out.push(Stop::Action("cfg-key-paste".into()));
  }
  if f.new || f.keyless || no_model {
    out.push(Stop::Field(SET_LOGIN_MODEL_ID));
  }
  if f.provider == "anthropic" && f.service {
    out.push(Stop::Action("cfg-ant:anthropic".into()));
  }
  if f.new || f.service {
    out.push(Stop::Action("cfg-login-default".into()));
  }
  out.push(Stop::Action("cfg-login-cancel".into()));
  out.push(Stop::Action("cfg-login-go".into()));
  out
}
