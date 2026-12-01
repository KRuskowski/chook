//! The Settings view (Ctrl+, the gear on the start screen, the app's
//! menu): chook's own settings, read and written through `chook config`
//! (which keeps the config file's comments, checks every value and
//! replaces the file in one step), the keys of the providers (`chook
//! config login`: tried, then kept in the keyring or a private file, as
//! `chook --login` does; the app never shows or stores a key itself),
//! and the app's own settings (theme, motion, tab bar, sidebar).
//!
//! Changes save at once. They apply to new sessions; effort, mode and
//! orchestration also to the session on show.

use std::collections::HashMap;

use super::*;
use chook_protocol::{ConfigReport, ProviderReport};

/// The sections of the view, in the rail's order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Section {
  Providers,
  Model,
  Appearance,
  Behaviour,
  Commands,
  More,
  About,
}

impl Section {
  pub const ALL: [Section; 7] = [
    Section::Providers,
    Section::Model,
    Section::Appearance,
    Section::Behaviour,
    Section::Commands,
    Section::More,
    Section::About,
  ];

  pub fn name(self) -> &'static str {
    match self {
      Section::Providers => "providers",
      Section::Model => "model",
      Section::Appearance => "appearance",
      Section::Behaviour => "behaviour",
      Section::Commands => "commands",
      Section::More => "more",
      Section::About => "about",
    }
  }

  pub fn parse(s: &str) -> Option<Section> {
    Section::ALL.into_iter().find(|x| x.name() == s)
  }

  pub fn title(self) -> &'static str {
    match self {
      Section::Providers => "Providers & keys",
      Section::Model => "Model defaults",
      Section::Appearance => "Appearance",
      Section::Behaviour => "Behaviour",
      Section::Commands => "Commands",
      Section::More => "Instructions & tools",
      Section::About => "About chook",
    }
  }

  pub fn icon(self) -> ui_icon {
    match self {
      Section::Providers => ui_icon::Lock,
      Section::Model => ui_icon::Sparkles,
      Section::Appearance => ui_icon::Sun,
      Section::Behaviour => ui_icon::SlidersHorizontal,
      Section::Commands => ui_icon::Terminal,
      Section::More => ui_icon::NotebookPen,
      Section::About => ui_icon::Info,
    }
  }
}

/// How a setting is changed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
  /// On / off.
  Switch,
  /// One of a few values, side by side.
  Choice,
  /// A number with − and +.
  Stepper,
  /// A text field with a Save button.
  Text,
  /// A button that leads elsewhere.
  Link,
  /// A list of entries, each with a button that takes it out, and a
  /// field that adds one.
  List,
}

/// One row of the view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Row {
  pub section: Section,
  /// chook's key (`memory.enabled`), the app's own (`app.theme`), or a
  /// link (`go.instructions`).
  pub key: &'static str,
  pub label: &'static str,
  /// What it does, in plain words.
  pub help: &'static str,
  pub control: Control,
}

const fn row(
  section: Section,
  key: &'static str,
  label: &'static str,
  help: &'static str,
  control: Control,
) -> Row {
  Row {
    section,
    key,
    label,
    help,
    control,
  }
}

use Control::*;
use Section::*;

/// Every row but the providers' list, in order.
pub const ROWS: &[Row] = &[
  row(
    Providers,
    "providers",
    "Providers and keys",
    "chook talks to an AI model through a provider. Log in with an API \
     key; chook tries it and keeps it in your system's keyring (or a file \
     only you can read). Keys are never shown.",
    Link,
  ),
  row(
    Model,
    "default-model",
    "Default model",
    "The model new sessions start with, for your default provider. Empty: \
     the provider's own default.",
    Text,
  ),
  row(
    Model,
    "effort",
    "Effort",
    "How hard the model thinks before it answers, for models that offer \
     it. More effort is slower and costs more.",
    Choice,
  ),
  row(
    Model,
    "permissions.mode",
    "Mode",
    "What chook may do without asking: chat (no files), plan (only \
     reads), ask (asks before every change), auto-edit (changes files, \
     asks before commands), yolo (asks nothing; the sandbox still holds).",
    Choice,
  ),
  row(
    Appearance,
    "app.theme",
    "Theme",
    "The colours of the app.",
    Choice,
  ),
  row(
    Appearance,
    "app.zoom",
    "Text size",
    "Makes everything in the window larger or smaller: text, buttons and \
     pictures. Ctrl+= and Ctrl+- (or Ctrl and the mouse wheel) change it \
     anywhere, Ctrl+0 resets it.",
    Stepper,
  ),
  row(
    Appearance,
    "app.code_size",
    "Code and editor font size",
    "Code in answers, command output and changes, and the text of the \
     editors (Ctrl+G, Instructions).",
    Stepper,
  ),
  row(
    Appearance,
    "app.conversation_size",
    "Conversation text size",
    "Your messages and chook's answers.",
    Stepper,
  ),
  row(
    Appearance,
    "app.motion",
    "Reduced motion",
    "Nothing slides, fades or pecks.",
    Switch,
  ),
  row(
    Appearance,
    "app.tabs",
    "Tab bar",
    "When the bar of tabs shows: with several sessions, always, or never \
     (then there is only one session).",
    Choice,
  ),
  row(
    Appearance,
    "app.sidebar",
    "Sidebar",
    "The list of chook and its helpers on the right (Ctrl+B); it comes out \
     by itself for the first helper.",
    Switch,
  ),
  row(
    Behaviour,
    "helpers.orchestrate",
    "Orchestrate helpers",
    "For larger work chook makes a plan and hands parts of it to helper \
     agents, each in its own copy of the project.",
    Switch,
  ),
  row(
    Behaviour,
    "max_agents",
    "Helpers at once",
    "How many helpers work at the same time; more wait their turn.",
    Stepper,
  ),
  row(
    Behaviour,
    "agent.max_rounds",
    "Tool rounds per question",
    "After this many rounds of tool calls on one question chook asks \
     whether to go on. Without a limit it still stops a model that goes \
     in circles.",
    Stepper,
  ),
  row(
    Behaviour,
    "memory.enabled",
    "Memory",
    "chook remembers facts, preferences and decisions across \
     conversations, on your computer.",
    Switch,
  ),
  row(
    Behaviour,
    "memory.embeddings",
    "Find notes by meaning",
    "local: a small model on your computer finds notes that mean the same \
     in other words. off: by their words only.",
    Choice,
  ),
  row(
    Behaviour,
    "web.enabled",
    "Web lookup",
    "The model may read web pages; it asks before each new site.",
    Switch,
  ),
  row(
    Behaviour,
    "web.search",
    "Web search",
    "Where searches go. Automatic: the provider's own search where it has \
     one (Claude). SearXNG, Brave and Tavily need their address or key in \
     the config file.",
    Choice,
  ),
  row(
    Behaviour,
    "context.auto_compact",
    "Compact long conversations",
    "When a conversation fills the model's window, chook shortens and \
     summarizes the older part by itself; nothing is lost.",
    Switch,
  ),
  row(
    Behaviour,
    "context.threshold",
    "Compact at",
    "How full the window is when chook compacts.",
    Stepper,
  ),
  row(
    Behaviour,
    "context.history",
    "Search earlier conversations",
    "The model may look up what was said before: in this project's \
     conversations or in all of them. They stay on your computer.",
    Choice,
  ),
  row(
    Behaviour,
    "updates.check",
    "Look for updates",
    "Once a day; chook says when there is a new version.",
    Switch,
  ),
  row(
    Behaviour,
    "updates.apply",
    "Install updates",
    "Download a new version in the background and put it in place at the \
     next start.",
    Switch,
  ),
  row(
    Commands,
    "run.enabled",
    "Commands",
    "The model may run commands (builds, tests, git) to check its work, \
     in a sandbox of their own: the project, your toolchains, nothing \
     else of your home folder.",
    Switch,
  ),
  row(
    Commands,
    "run.network",
    "Network",
    "What commands can reach. Off: nothing. Listed: only the commands \
     below get HTTPS. HTTPS (the default): every command, the same as \
     chook itself (port 443 and DNS). Everything: no limit. When a \
     command fails for want of the network, chook asks.",
    Choice,
  ),
  row(
    Commands,
    "run.network_commands",
    "Commands with HTTPS",
    "These commands get HTTPS even when the network is off; `*` matches \
     anything. `git push` is not listed: what goes out is yours to send. \
     SSH (`git@…` addresses) never works, use the https:// address.",
    List,
  ),
  row(
    Commands,
    "run.protect_git",
    "Protect git hooks and settings",
    "Commands can commit, check out, stash and merge, but cannot change \
     `.git/hooks` or `.git/config`, which git would run later outside the \
     sandbox (Linux).",
    Switch,
  ),
  row(
    Commands,
    "run.timeout",
    "Time limit",
    "How long a command may run before it is stopped, unless it asks for \
     longer.",
    Stepper,
  ),
  row(
    Commands,
    "run.max_timeout",
    "Longest time limit",
    "The most time a command may ask for.",
    Stepper,
  ),
  row(
    Commands,
    "run.background",
    "Background commands",
    "How many commands (servers, watchers) may keep running at once.",
    Stepper,
  ),
  row(
    More,
    "go.instructions",
    "Instructions",
    "How you like chook to work, in your CHOOK.md and the project's. Opens \
     the Instructions panel of the session on show.",
    Link,
  ),
  row(
    More,
    "go.menu",
    "MCP servers, hooks and commands",
    "Tool servers, your commands that run on events, and custom commands \
     are in the app's menu (≡) of a session, with what can be done with \
     each.",
    Link,
  ),
  row(
    More,
    "go.file",
    "Config file",
    "Everything else is set in chook's config file; its comments explain \
     each setting. Changes made here keep your comments.",
    Link,
  ),
  row(
    About,
    "about",
    "About chook",
    "The version of the app and of chook, the build, how chook was \
     installed, updates, the licence and links.",
    Link,
  ),
];

/// The choices of a choice row: (value, label). An empty value unsets
/// the setting (its default applies).
pub fn choices(key: &str) -> Vec<(&'static str, &'static str)> {
  match key {
    "effort" => vec![
      ("", "model's own"),
      ("low", "low"),
      ("medium", "medium"),
      ("high", "high"),
      ("xhigh", "xhigh"),
      ("max", "max"),
    ],
    "permissions.mode" => vec![
      ("chat", "chat"),
      ("plan", "plan"),
      ("ask", "ask"),
      ("auto-edit", "auto-edit"),
      ("yolo", "yolo"),
    ],
    "memory.embeddings" => vec![("local", "local"), ("off", "off")],
    "web.search" => vec![
      ("", "automatic"),
      ("provider", "provider"),
      ("searxng", "SearXNG"),
      ("brave", "Brave"),
      ("tavily", "Tavily"),
      ("off", "off"),
    ],
    "context.history" => {
      vec![("off", "off"), ("project", "this project"), ("all", "all")]
    }
    "app.theme" => crate::start::ThemeChoice::ALL
      .iter()
      .map(|t| (t.name(), t.label()))
      .collect(),
    "app.tabs" => vec![
      ("auto", "with several"),
      ("always", "always"),
      ("never", "never"),
    ],
    "run.network" => vec![
      ("none", "off"),
      ("listed", "listed"),
      ("provider", "HTTPS"),
      ("any", "everything"),
    ],
    _ => Vec::new(),
  }
}

/// The entries of a list setting as `chook config` shows it: a TOML
/// array of strings (`["git clone*", 'x']`).
pub fn parse_list(text: &str) -> Vec<String> {
  let mut out = Vec::new();
  let mut chars = text.trim().chars().peekable();
  while let Some(c) = chars.next() {
    let quote = match c {
      '"' | '\'' => c,
      _ => continue,
    };
    let mut entry = String::new();
    while let Some(c) = chars.next() {
      match c {
        '\\' if quote == '"' => {
          if let Some(n) = chars.next() {
            entry.push(n);
          }
        }
        c if c == quote => break,
        c => entry.push(c),
      }
    }
    out.push(entry);
  }
  out
}

/// `list` as a TOML array, for `chook config set`.
pub fn list_text(list: &[String]) -> String {
  let entries: Vec<String> = list
    .iter()
    .map(|e| format!("\"{}\"", e.replace('\\', "\\\\").replace('"', "\\\"")))
    .collect();
  format!("[{}]", entries.join(", "))
}

/// Whether `p` gets its key from an `ant` sign-in (`ant auth
/// print-credentials ...`, wherever that `ant` is): the report names
/// the command as `` `cmd` ``. As chook's `config_edit::is_ant_command`.
pub fn signs_in_with_ant(p: &ProviderReport) -> bool {
  if p.key.kind != "command" {
    return false;
  }
  let cmd = p.key.source.trim().trim_matches('`').trim();
  let (program, rest) = match cmd.chars().next() {
    Some(q @ ('"' | '\'')) => cmd[1..].split_once(q).unwrap_or((&cmd[1..], "")),
    _ => cmd.split_once(char::is_whitespace).unwrap_or((cmd, "")),
  };
  let name = program.rsplit(['/', '\\']).next().unwrap_or(program);
  let name = name.to_ascii_lowercase();
  let name = name
    .strip_suffix(".exe")
    .or_else(|| name.strip_suffix(".cmd"))
    .unwrap_or(&name);
  let mut words = rest.split_whitespace();
  name == "ant"
    && words.next() == Some("auth")
    && words.next() == Some("print-credentials")
}

/// A `chook config` command for the glue to run.
#[derive(Clone, PartialEq, Eq)]
pub enum ConfigJob {
  /// `chook config show --json`.
  Show,
  /// `chook config set/unset`: changes (key, value; none unsets), for
  /// the row `field`.
  Set {
    changes: Vec<(String, Option<String>)>,
    field: String,
  },
  /// `chook config login`, the key on stdin.
  Login {
    provider: String,
    url: Option<String>,
    model: Option<String>,
    default: bool,
    key: String,
  },
  Logout(String),
  /// `chook config use-ant PROVIDER`.
  UseAnt(String),
}

/// Never shows the key.
impl std::fmt::Debug for ConfigJob {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    match self {
      ConfigJob::Login { provider, url, .. } => f
        .debug_struct("Login")
        .field("provider", provider)
        .field("url", url)
        .finish_non_exhaustive(),
      ConfigJob::Show => f.write_str("Show"),
      ConfigJob::Set { changes, field } => f
        .debug_struct("Set")
        .field("changes", changes)
        .field("field", field)
        .finish(),
      ConfigJob::Logout(p) => f.debug_tuple("Logout").field(p).finish(),
      ConfigJob::UseAnt(p) => f.debug_tuple("UseAnt").field(p).finish(),
    }
  }
}

impl ConfigJob {
  /// The arguments of `chook`, and what goes to its stdin.
  pub fn command(&self) -> (Vec<String>, Option<String>) {
    let s = |x: &str| x.to_string();
    match self {
      ConfigJob::Show => (vec![s("config"), s("show"), s("--json")], None),
      ConfigJob::Set { changes, .. } => {
        let (sets, unsets): (Vec<_>, Vec<_>) =
          changes.iter().partition(|(_, v)| v.is_some());
        // One command: unsets are rare and alone.
        if sets.is_empty() {
          let mut args = vec![s("config"), s("unset")];
          args.extend(unsets.iter().map(|(k, _)| k.clone()));
          return (args, None);
        }
        let mut args = vec![s("config"), s("set")];
        for (k, v) in sets {
          args.push(k.clone());
          args.push(v.clone().unwrap_or_default());
        }
        (args, None)
      }
      ConfigJob::Login {
        provider,
        url,
        model,
        default,
        key,
      } => {
        let mut args = vec![s("config"), s("login"), provider.clone()];
        if let Some(u) = url {
          args.push(s("--url"));
          args.push(u.clone());
        }
        if let Some(m) = model {
          args.push(s("--model"));
          args.push(m.clone());
        }
        if *default {
          args.push(s("--default"));
        }
        (args, Some(key.clone()))
      }
      ConfigJob::Logout(p) => (vec![s("config"), s("logout"), p.clone()], None),
      ConfigJob::UseAnt(p) => {
        (vec![s("config"), s("use-ant"), p.clone()], None)
      }
    }
  }
}

/// chook's settings as `chook config show` last reported them.
#[derive(Debug, Default)]
pub struct ConfigState {
  pub report: Option<ConfigReport>,
  /// Why they could not be read (no chook, an old chook).
  pub error: Option<String>,
  /// A `show` is on its way.
  pub loading: bool,
}

/// The form that logs in to a provider or adds one.
#[derive(Default, Clone, PartialEq, Eq)]
pub struct LoginForm {
  /// Empty while a new provider has no name yet.
  pub provider: String,
  /// A provider chook does not know yet: name and URL are asked.
  pub new: bool,
  /// The key as typed; never drawn, gone once sent.
  pub key: String,
  pub url: String,
  pub model: String,
  /// Make it the default provider.
  pub default: bool,
  /// `chook config login` runs.
  pub busy: bool,
  pub error: Option<String>,
}

impl std::fmt::Debug for LoginForm {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("LoginForm")
      .field("provider", &self.provider)
      .field("new", &self.new)
      .field("key", &format!("<{} chars>", self.key.chars().count()))
      .field("url", &self.url)
      .finish_non_exhaustive()
  }
}

/// The view's state while it is open.
#[derive(Debug, Clone)]
pub struct SettingsView {
  pub section: Section,
  /// The search box: rows of every section that match.
  pub query: String,
  pub login: Option<LoginForm>,
  /// The default model being typed; none shows the saved one.
  pub model_text: Option<String>,
  /// Why a change was refused, by row key (`login` for the form).
  pub errors: HashMap<String, String>,
  /// `chook config` changes on their way.
  pub pending: usize,
  /// What the last change did.
  pub saved: Option<String>,
  /// The section the view had before, for its slide.
  pub came_from: Section,
  /// The command being typed for `run.network_commands`.
  pub netcmd_text: String,
  /// The size row (Appearance) that has the keys: Tab reaches it, the
  /// arrows change it.
  pub size_focus: Option<&'static str>,
}

impl SettingsView {
  pub fn new(section: Section) -> SettingsView {
    SettingsView {
      section,
      query: String::new(),
      login: None,
      model_text: None,
      errors: HashMap::new(),
      pending: 0,
      saved: None,
      came_from: section,
      netcmd_text: String::new(),
      size_focus: None,
    }
  }
}

/// The text fields of the view.
pub const SET_SEARCH_ID: &str = "settings-search";
pub const SET_MODEL_ID: &str = "settings-model";
pub const SET_KEY_ID: &str = "settings-key";
pub const SET_NAME_ID: &str = "settings-name";
pub const SET_URL_ID: &str = "settings-url";
pub const SET_LOGIN_MODEL_ID: &str = "settings-login-model";
/// The field that adds a command to `run.network_commands`.
pub const SET_NETCMD_ID: &str = "settings-netcmd";

/// The login form's fields in Tab order.
fn form_fields(new: bool) -> Vec<&'static str> {
  if new {
    vec![SET_NAME_ID, SET_URL_ID, SET_KEY_ID, SET_LOGIN_MODEL_ID]
  } else {
    vec![SET_KEY_ID, SET_LOGIN_MODEL_ID]
  }
}

impl App {
  /// Opens the view at `section` (or closes it when it is open there).
  pub fn open_settings(&mut self, section: Section) {
    self.menu = None;
    self.tooltips.dismiss();
    if self.screen == Screen::Session {
      self.close_popover();
    }
    let mut v = SettingsView::new(section);
    if let Some(old) = self.settings_view.take() {
      v.came_from = old.section;
    }
    self.settings_view = Some(v);
    self.interaction.focused_id = None;
    self.load_config();
    if section == Section::About {
      self.open_about();
    }
  }

  /// Settings › About came up: what chook reports, asked again.
  fn open_about(&mut self) {
    self.about.checked = false;
    self.load_version(false);
  }

  /// Back to the start screen or the session.
  pub fn close_settings(&mut self) {
    self.settings_view = None;
    self.interaction.focused_id = Some(match self.screen {
      Screen::Choose { .. } => PATH_ID.into(),
      Screen::Session => COMPOSER_ID.into(),
    });
  }

  /// Asks the glue to read chook's settings again.
  pub fn load_config(&mut self) {
    if self.config.loading {
      return;
    }
    self.config.loading = true;
    self.glue.push(GlueRequest::Config(ConfigJob::Show));
  }

  /// Why no provider can answer yet, when none can: the start screen's
  /// hint. None while that is not known.
  pub fn provider_missing(&self) -> Option<String> {
    let r = self.config.report.as_ref()?;
    match r.selected.as_deref() {
      None => Some(
        r.selection_error
          .clone()
          .unwrap_or_else(|| "no provider is set up".into()),
      ),
      Some(name) => {
        let p = r.providers.iter().find(|p| p.name == name)?;
        (!p.key.available).then(|| {
          format!(
            "{name} has no key yet ({})",
            p.key.note.as_deref().unwrap_or("missing")
          )
        })
      }
    }
  }

  /// The value chook's setting `key` has: what the file sets, else its
  /// default ("" when unknown).
  pub fn config_value(&self, key: &str) -> String {
    let Some(r) = &self.config.report else {
      return String::new();
    };
    r.settings
      .iter()
      .find(|s| s.key == key)
      .map(|s| s.value.clone().unwrap_or_else(|| s.default.clone()))
      .unwrap_or_default()
  }

  /// Whether the file sets `key` (else its default applies).
  pub fn config_is_set(&self, key: &str) -> bool {
    self.config.report.as_ref().is_some_and(|r| {
      r.settings.iter().any(|s| s.key == key && s.value.is_some())
    })
  }

  /// The default provider: the one the file names, else the one chook
  /// would use.
  pub fn default_provider(&self) -> Option<&ProviderReport> {
    let r = self.config.report.as_ref()?;
    r.providers.iter().find(|p| p.default).or_else(|| {
      r.providers
        .iter()
        .find(|p| Some(&p.name) == r.selected.as_ref())
    })
  }

  /// The rows shown now: the section's, or every match of the search.
  pub fn settings_rows(&self) -> Vec<&'static Row> {
    let Some(v) = &self.settings_view else {
      return Vec::new();
    };
    let q = v.query.trim().to_lowercase();
    if q.is_empty() {
      return ROWS.iter().filter(|r| r.section == v.section).collect();
    }
    ROWS
      .iter()
      .filter(|r| {
        let words =
          format!("{} {} {} {}", r.label, r.help, r.key, r.section.title())
            .to_lowercase();
        q.split_whitespace().all(|w| words.contains(w))
      })
      .collect()
  }

  /// Makes `mode` the mode new sessions start in (`permissions.mode`).
  pub(super) fn save_default_mode(&mut self, mode: &str) {
    self.config_set(
      "permissions.mode",
      vec![("permissions.mode".to_string(), Some(mode.to_string()))],
    );
  }

  /// The mode new sessions start in, as the config report says.
  fn sync_default_mode(&mut self) {
    let name = self.config_value("permissions.mode");
    self.model.default_mode =
      MODES.iter().copied().find(|m| view_mode(*m) == name);
  }

  /// A `chook config` change.
  pub(super) fn config_set(
    &mut self,
    field: &str,
    changes: Vec<(String, Option<String>)>,
  ) {
    if let Some(v) = &mut self.settings_view {
      v.errors.remove(field);
      v.pending += 1;
    }
    // Shown at once; `show` confirms it (or the error puts it back).
    if let Some(r) = &mut self.config.report {
      for (k, val) in &changes {
        if let Some(s) = r.settings.iter_mut().find(|s| &s.key == k) {
          s.value = val.clone();
        }
      }
    }
    self.sync_default_mode();
    self.glue.push(GlueRequest::Config(ConfigJob::Set {
      changes,
      field: field.to_string(),
    }));
  }

  /// What came of a `chook config` command.
  pub fn config_done(
    &mut self,
    job: ConfigJob,
    result: Result<String, String>,
  ) {
    if job == ConfigJob::Show {
      self.config.loading = false;
      match result.map(|json| serde_json::from_str::<ConfigReport>(&json)) {
        Ok(Ok(report)) => {
          self.config.report = Some(report);
          self.config.error = None;
          self.sync_default_mode();
        }
        Ok(Err(e)) => {
          self.config.error =
            Some(format!("chook printed settings this app cannot read ({e})"));
        }
        Err(why) => self.config.error = Some(why),
      }
      return;
    }
    let field = match &job {
      ConfigJob::Set { field, .. } => field.clone(),
      ConfigJob::Login { .. } => "login".to_string(),
      ConfigJob::Logout(p) => format!("logout:{p}"),
      ConfigJob::UseAnt(_) => "ant".to_string(),
      ConfigJob::Show => unreachable!("handled above"),
    };
    let what = match &job {
      ConfigJob::Login { provider, .. } => format!("Logged in to {provider}"),
      ConfigJob::Logout(p) => format!("The key of {p} is removed"),
      ConfigJob::UseAnt(p) => format!("{p} signs in with ant now"),
      _ => "Saved".to_string(),
    };
    if let Some(v) = &mut self.settings_view {
      v.pending = v.pending.saturating_sub(1);
    }
    match result {
      Ok(_) => {
        if let Some(v) = &mut self.settings_view {
          v.errors.remove(&field);
          v.saved = Some(format!("{what} · applies to new sessions"));
          if field == "login" {
            v.login = None;
          }
          if field == "default-model" {
            v.model_text = None;
          }
        }
        self.toasts.push(
          format!("{}  {what}", ui_icon::Check),
          ToastKind::Success,
          3.0,
        );
      }
      Err(why) => {
        if let Some(v) = &mut self.settings_view {
          if field == "login"
            && let Some(form) = &mut v.login
          {
            form.busy = false;
            form.error = Some(why.clone());
          } else {
            v.errors.insert(field, why.clone());
          }
        } else {
          self.toasts.push(
            format!("{}  {why}", ui_icon::TriangleAlert),
            ToastKind::Warning,
            8.0,
          );
        }
      }
    }
    // What the file says now, also after a refusal (which put nothing
    // in it).
    self.load_config();
  }

  /// A click in the view; false when `verb` is not the view's.
  pub(super) fn settings_click(&mut self, verb: &str, arg: &str) -> bool {
    match verb {
      "settings" => {
        // Settings toggles; a named place opens (or stays) there.
        if self.settings_view.is_some() && !matches!(arg, "providers" | "about")
        {
          self.close_settings();
        } else {
          let section = Section::parse(arg).unwrap_or(Section::Providers);
          self.open_settings(section);
        }
      }
      "cfg-close" => self.close_settings(),
      "cfg-section" => {
        if let (Some(s), Some(v)) =
          (Section::parse(arg), &mut self.settings_view)
        {
          v.came_from = v.section;
          v.section = s;
          v.query.clear();
          self.anim.get_mut().remove("settings-in");
          self.interaction.focused_id = None;
          if s == Section::About {
            self.open_about();
          }
        }
      }
      "cfg-search" => self.interaction.focused_id = Some(SET_SEARCH_ID.into()),
      "cfg-retry" => self.load_config(),
      "cfg-set" => {
        if let Some((key, value)) = arg.split_once(':') {
          self.settings_set(key, value);
        }
      }
      "cfg-step" => {
        if let Some((key, dir)) = arg.split_once(':')
          && !self.size_step(key, dir == "up")
        {
          self.settings_step(key, dir == "up");
        }
      }
      "cfg-reset" => self.size_reset(arg),
      "cfg-model" => self.save_default_model(),
      "cfg-list-del" => {
        if let Ok(i) = arg.parse::<usize>() {
          let mut list = self.network_commands();
          if i < list.len() {
            list.remove(i);
            self.save_network_commands(list);
          }
        }
      }
      "cfg-list-add" => self.add_network_command(),
      "cfg-netcmd" => self.interaction.focused_id = Some(SET_NETCMD_ID.into()),
      "cfg-default" => {
        let changes = vec![("default".to_string(), Some(arg.to_string()))];
        self.config_set("providers", changes);
      }
      "cfg-login" => self.open_login(arg, false),
      "cfg-add" => self.open_login("", true),
      "cfg-login-default" => {
        if let Some(f) = self.login_form() {
          f.default = !f.default;
        }
      }
      "cfg-login-cancel" => {
        if let Some(v) = &mut self.settings_view {
          v.login = None;
        }
      }
      "cfg-login-go" => self.submit_login(),
      "cfg-key" => self.interaction.focused_id = Some(SET_KEY_ID.into()),
      "cfg-logout" => {
        if let Some(v) = &mut self.settings_view {
          v.pending += 1;
        }
        let job = ConfigJob::Logout(arg.to_string());
        self.glue.push(GlueRequest::Config(job));
      }
      "cfg-ant" => {
        if let Some(v) = &mut self.settings_view {
          v.pending += 1;
        }
        let job = ConfigJob::UseAnt(arg.to_string());
        self.glue.push(GlueRequest::Config(job));
      }
      "cfg-go" => match arg {
        "about" => {
          if let Some(v) = &mut self.settings_view {
            v.query.clear();
            v.came_from = v.section;
            v.section = Section::About;
          }
          self.open_about();
        }
        "instructions" if self.screen == Screen::Session => {
          self.close_settings();
          self.open_instructions();
        }
        "menu" if self.screen == Screen::Session => {
          self.close_settings();
          self.open_app_menu();
        }
        "providers" => {
          if let Some(v) = &mut self.settings_view {
            v.query.clear();
            v.came_from = v.section;
            v.section = Section::Providers;
          }
        }
        _ => {}
      },
      _ => return false,
    }
    true
  }

  /// The commands that get HTTPS whatever the network (the file's, or
  /// the defaults).
  pub fn network_commands(&self) -> Vec<String> {
    parse_list(&self.config_value("run.network_commands"))
  }

  /// The network as the Commands section shows it: `none` (off for
  /// every command), `listed` (off but for the listed commands),
  /// `provider` or `any`.
  pub fn network_choice(&self) -> String {
    match self.config_value("run.network").as_str() {
      "none" if self.network_commands().is_empty() => "none".into(),
      "none" => "listed".into(),
      "" => "provider".into(),
      other => other.to_string(),
    }
  }

  /// Writes `run.network_commands`.
  fn save_network_commands(&mut self, list: Vec<String>) {
    let changes =
      vec![("run.network_commands".to_string(), Some(list_text(&list)))];
    self.config_set("run.network_commands", changes);
  }

  /// Adds the command typed in the Commands section to the list.
  fn add_network_command(&mut self) {
    let Some(v) = &mut self.settings_view else {
      return;
    };
    let typed = v.netcmd_text.split_whitespace().collect::<Vec<_>>();
    let typed = typed.join(" ");
    if typed.is_empty() {
      v.errors.insert(
        "run.network_commands".into(),
        "type a command first, e.g. npm install*".into(),
      );
      return;
    }
    v.netcmd_text.clear();
    let mut list = self.network_commands();
    if !list.contains(&typed) {
      list.push(typed);
    }
    self.save_network_commands(list);
  }

  /// Sets a row to `value` ("" unsets chook's settings).
  fn settings_set(&mut self, key: &str, value: &str) {
    if let Some(app_key) = key.strip_prefix("app.") {
      self.set_app_setting(app_key, value);
      return;
    }
    if key == "run.network" {
      // Off for every command empties the list; "listed" brings the
      // defaults back when the list is empty.
      let mut changes = vec![(
        key.to_string(),
        Some(if value == "listed" { "none" } else { value }.to_string()),
      )];
      let list = self.network_commands();
      match value {
        "none" if !list.is_empty() => {
          changes.push(("run.network_commands".into(), Some(list_text(&[]))))
        }
        "listed" if list.is_empty() => {
          let defaults = self
            .config
            .report
            .as_ref()
            .and_then(|r| {
              r.settings.iter().find(|s| s.key == "run.network_commands")
            })
            .map(|s| s.default.clone())
            .unwrap_or_default();
          changes.push(("run.network_commands".into(), Some(defaults)));
        }
        _ => {}
      }
      self.config_set(key, changes);
      return;
    }
    let change = (!value.is_empty()).then(|| value.to_string());
    self.config_set(key, vec![(key.to_string(), change)]);
    self.apply_to_session(key, value);
  }

  /// Effort, mode and orchestration change the session on show too.
  fn apply_to_session(&mut self, key: &str, value: &str) {
    if self.screen != Screen::Session || !self.model.ready() {
      return;
    }
    match key {
      "effort" => {
        if let Some(e) = parse_effort(value) {
          self.set_effort(e);
        }
      }
      "permissions.mode" => {
        if let Some(m) = MODES.iter().find(|m| view_mode(**m) == value) {
          self.model.set_mode(*m);
        }
      }
      "helpers.orchestrate" => {
        let has = self.model.status.as_ref().and_then(|s| s.orchestrate);
        if has.is_some() {
          self.model.set_orchestrate(value == "true");
        }
      }
      _ => {}
    }
  }

  /// The app's own settings (its settings file).
  fn set_app_setting(&mut self, key: &str, value: &str) {
    match key {
      "theme" => {
        if let Some(t) = crate::start::ThemeChoice::parse(value) {
          self.settings.theme = t;
          self.theme = t.theme();
        }
      }
      "motion" => {
        self.settings.reduced_motion = value == "true";
        self.set_reduced_motion(value == "true");
      }
      "tabs" => {
        if let Some(m) = TabsMode::parse(value) {
          self.settings.tabs = m;
        }
      }
      "sidebar" => {
        if (value == "true") != self.settings.sidebar {
          self.toggle_sidebar();
        }
      }
      _ => return,
    }
    self.settings_changed = true;
    if let Some(v) = &mut self.settings_view {
      v.saved = Some("Saved · the app's own setting, applies now".into());
    }
  }

  /// − and + of a number.
  fn settings_step(&mut self, key: &str, up: bool) {
    let now = self.config_value(key);
    let next = match key {
      "max_agents" => {
        let n: i64 = now.parse().unwrap_or(3);
        let n = if up { n + 1 } else { n - 1 };
        if !(1..=16).contains(&n) {
          return;
        }
        n.to_string()
      }
      "agent.max_rounds" => {
        // 0 is no limit, the step after the largest.
        const STEPS: [i64; 8] = [25, 50, 100, 200, 300, 500, 1000, 0];
        let rank = |v: i64| if v == 0 { i64::MAX } else { v };
        let n = rank(now.parse().unwrap_or(200));
        let next = if up {
          STEPS.iter().find(|s| rank(**s) > n)
        } else {
          STEPS.iter().rev().find(|s| rank(**s) < n)
        };
        match next {
          Some(s) => s.to_string(),
          None => return,
        }
      }
      "run.timeout" | "run.max_timeout" => {
        // Seconds, in steps of a minute (30 s below two minutes).
        let n: i64 = now.parse().unwrap_or(120);
        let step = if n < 120 || (n == 120 && !up) { 30 } else { 60 };
        let n = if up { n + step } else { n - step };
        let n = (n / 30) * 30;
        if !(30..=7200).contains(&n) {
          return;
        }
        n.to_string()
      }
      "run.background" => {
        let n: i64 = now.parse().unwrap_or(4);
        let n = if up { n + 1 } else { n - 1 };
        if !(0..=16).contains(&n) {
          return;
        }
        n.to_string()
      }
      "context.threshold" => {
        let v: f64 = now.parse().unwrap_or(0.8);
        let pct = (v * 100.0).round() as i64 + if up { 5 } else { -5 };
        if !(50..=95).contains(&pct) {
          return;
        }
        format!("{:.2}", pct as f64 / 100.0)
      }
      _ => return,
    };
    self.config_set(key, vec![(key.to_string(), Some(next))]);
  }

  /// Saves the default model typed for the default provider.
  fn save_default_model(&mut self) {
    let Some(name) = self.default_provider().map(|p| p.name.clone()) else {
      if let Some(v) = &mut self.settings_view {
        v.errors.insert(
          "default-model".into(),
          "set up a provider first (Providers & keys)".into(),
        );
      }
      return;
    };
    let typed = self
      .settings_view
      .as_ref()
      .and_then(|v| v.model_text.clone())
      .unwrap_or_default();
    let typed = typed.trim().to_string();
    if typed.chars().any(char::is_whitespace) {
      if let Some(v) = &mut self.settings_view {
        v.errors.insert(
          "default-model".into(),
          "a model's name has no spaces".into(),
        );
      }
      return;
    }
    let key = format!("providers.{name}.model");
    let value = (!typed.is_empty()).then_some(typed);
    self.config_set("default-model", vec![(key, value)]);
  }

  pub(super) fn login_form(&mut self) -> Option<&mut LoginForm> {
    self.settings_view.as_mut()?.login.as_mut()
  }

  /// Opens the login form for `provider` (or for a new one).
  fn open_login(&mut self, provider: &str, new: bool) {
    let is_default = self
      .config
      .report
      .as_ref()
      .and_then(|r| r.providers.iter().find(|p| p.name == provider))
      .is_some_and(|p| p.default);
    // The first provider with a key becomes the default unless one is.
    let none_default = self
      .config
      .report
      .as_ref()
      .is_none_or(|r| !r.providers.iter().any(|p| p.default));
    if let Some(v) = &mut self.settings_view {
      v.section = Section::Providers;
      v.query.clear();
      v.login = Some(LoginForm {
        provider: provider.to_string(),
        new,
        default: is_default || none_default,
        ..LoginForm::default()
      });
    }
    self.interaction.focused_id =
      Some(if new { SET_NAME_ID } else { SET_KEY_ID }.into());
  }

  /// Checks the form and hands the login to chook.
  fn submit_login(&mut self) {
    let known: Vec<String> = self
      .config
      .report
      .as_ref()
      .map(|r| r.providers.iter().map(|p| p.name.clone()).collect())
      .unwrap_or_default();
    let Some(form) = self.login_form() else {
      return;
    };
    if form.busy {
      return;
    }
    let name = form.provider.trim().to_string();
    let url = form.url.trim().to_string();
    let model = form.model.trim().to_string();
    let key = form.key.trim().to_string();
    let error = if name.is_empty() {
      Some("give the provider a short name, e.g. work".to_string())
    } else if !name
      .chars()
      .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
      || name.len() > 40
    {
      Some(
        "a provider's name has letters, digits, - and _ only (at most 40)"
          .to_string(),
      )
    } else if form.new && known.contains(&name) {
      Some(format!("there is a provider called {name} already"))
    } else if form.new
      && !(url.starts_with("http://") || url.starts_with("https://"))
    {
      Some("the address starts with http:// or https://".to_string())
    } else if !form.new && key.is_empty() {
      Some("paste the API key first".to_string())
    } else if key.chars().any(char::is_whitespace) {
      Some("an API key has no spaces in it".to_string())
    } else if model.chars().any(char::is_whitespace) {
      Some("a model's name has no spaces".to_string())
    } else {
      None
    };
    if let Some(e) = error {
      form.error = Some(e);
      return;
    }
    form.error = None;
    form.busy = true;
    let default = form.default;
    let new = form.new;
    // The key leaves the form for chook's stdin.
    form.key.clear();
    let model = (!model.is_empty()).then_some(model);
    let job = if key.is_empty() {
      // A server without a key (a local one): only its settings.
      let mut changes = vec![
        (format!("providers.{name}.url"), Some(url)),
        (format!("providers.{name}.auth"), Some("none".to_string())),
      ];
      if let Some(m) = model {
        changes.push((format!("providers.{name}.model"), Some(m)));
      }
      if default {
        changes.push(("default".into(), Some(name)));
      }
      ConfigJob::Set {
        changes,
        field: "login".into(),
      }
    } else {
      ConfigJob::Login {
        provider: name,
        url: new.then_some(url),
        model,
        default,
        key,
      }
    };
    if let Some(v) = &mut self.settings_view {
      v.pending += 1;
    }
    self.glue.push(GlueRequest::Config(job));
  }

  /// The tooltips of the providers' buttons.
  pub(super) fn settings_tooltips(&mut self) {
    let Some(r) = &self.config.report else {
      return;
    };
    let names: Vec<(String, bool)> = r
      .providers
      .iter()
      .map(|p| (p.name.clone(), p.key.available))
      .collect();
    for (name, keyed) in names {
      let login = if keyed {
        format!("Enter a new key for {name}")
      } else {
        format!("Log in to {name} with an API key")
      };
      self.tooltips.set(format!("cfg-login:{name}"), login);
      self.tooltips.set(
        format!("cfg-default:{name}"),
        format!("New sessions use {name}"),
      );
      self.tooltips.set(
        format!("cfg-logout:{name}"),
        format!("Remove the key chook keeps for {name}"),
      );
    }
  }

  /// Keys while the view is open.
  pub(super) fn settings_key(
    &mut self,
    ev: &InputEvent,
    clip: &mut dyn Clipboard,
  ) {
    if self.size_row_key(ev) {
      return;
    }
    let key = plain_key(ev);
    if key == Some(Key::Escape) {
      let Some(v) = &mut self.settings_view else {
        return;
      };
      if v.login.take().is_some() {
        self.interaction.focused_id = None;
      } else if !v.query.is_empty() {
        v.query.clear();
      } else {
        self.close_settings();
      }
      return;
    }
    if let Some(action) = self.shortcuts.action_for(ev).map(str::to_string)
      && matches!(
        action.as_str(),
        "settings" | "new-tab" | "close-tab" | "next-tab" | "prev-tab"
      )
    {
      self.shortcut(&action);
      return;
    }
    let form_open = self
      .settings_view
      .as_ref()
      .is_some_and(|v| v.login.is_some());
    if form_open && key == Some(Key::Tab) {
      let new = self
        .settings_view
        .as_ref()
        .and_then(|v| v.login.as_ref())
        .is_some_and(|f| f.new);
      let fields = form_fields(new);
      let at = fields
        .iter()
        .position(|f| self.focus_is(f))
        .map_or(0, |i| (i + 1) % fields.len());
      self.interaction.focused_id = Some(fields[at].into());
      return;
    }
    if self.focus_is(SET_KEY_ID) {
      self.secret_key(ev, clip);
      return;
    }
    if self.interaction.focused_id.is_none() && typing(ev) {
      // Typing anywhere searches.
      self.interaction.focused_id = Some(SET_SEARCH_ID.into());
    }
    handle_input_event(&mut self.ui, &mut self.interaction, ev, clip);
    self.text_events();
  }

  /// The key field: what is typed or pasted goes into the form, and the
  /// field shows only dots.
  fn secret_key(&mut self, ev: &InputEvent, clip: &mut dyn Clipboard) {
    let pasted = paste_chord(ev).then(|| clip.get_text()).flatten();
    let Some(form) = self.login_form() else {
      return;
    };
    if let Some(text) = pasted {
      form.key.push_str(text.trim());
      return;
    }
    match ev {
      InputEvent::Text(t) => form.key.push_str(t.trim()),
      InputEvent::Key { key, mods, text } => match key {
        Key::Enter => self.submit_login(),
        Key::Backspace if mods.ctrl => form.key.clear(),
        Key::Backspace => {
          form.key.pop();
        }
        Key::Delete => form.key.clear(),
        _ if !mods.ctrl && !mods.alt && !mods.logo => {
          if let Some(t) = text {
            form.key.push_str(t.trim());
          }
        }
        _ => {}
      },
      InputEvent::Preedit { .. } => {}
    }
  }

  /// A text field of the view changed (`submitted` on Enter).
  pub(super) fn settings_text(
    &mut self,
    id: &str,
    text: String,
    submitted: bool,
  ) {
    let Some(v) = &mut self.settings_view else {
      return;
    };
    match id {
      SET_SEARCH_ID => v.query = text,
      SET_MODEL_ID if submitted => {
        v.model_text = Some(text);
        self.save_default_model();
      }
      SET_MODEL_ID => v.model_text = Some(text),
      SET_NETCMD_ID => {
        v.netcmd_text = text;
        if submitted {
          self.add_network_command();
        }
      }
      SET_NAME_ID | SET_URL_ID | SET_LOGIN_MODEL_ID => {
        if let Some(f) = &mut v.login {
          match id {
            SET_NAME_ID => f.provider = text,
            SET_URL_ID => f.url = text,
            _ => f.model = text,
          }
        }
        if submitted {
          self.submit_login();
        }
      }
      _ => {}
    }
  }
}
