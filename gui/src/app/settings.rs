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

use super::provider_list::{self, RowBusy};
use super::*;
use chook_protocol::{
  ConfigReport, LoginReport, ProviderReport, provider_name,
};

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
  /// `chook config remove PROVIDER`: its section and its stored key.
  Remove(String),
  /// `chook config check PROVIDER --json`: its key tried.
  Check(String),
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
      ConfigJob::Remove(p) => f.debug_tuple("Remove").field(p).finish(),
      ConfigJob::Check(p) => f.debug_tuple("Check").field(p).finish(),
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
        // What happened as a report: the models, or why the key was
        // not kept (rejected, unreachable).
        args.push(s("--json"));
        (args, Some(key.clone()))
      }
      ConfigJob::Logout(p) => (vec![s("config"), s("logout"), p.clone()], None),
      ConfigJob::UseAnt(p) => {
        (vec![s("config"), s("use-ant"), p.clone()], None)
      }
      ConfigJob::Remove(p) => (vec![s("config"), s("remove"), p.clone()], None),
      ConfigJob::Check(p) => {
        (vec![s("config"), s("check"), p.clone(), s("--json")], None)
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
  /// Asked again while one was on its way: one more follows it.
  pub again: bool,
}

/// The form that logs in to a provider or adds one.
#[derive(Default, Clone, PartialEq)]
pub struct LoginForm {
  /// Empty while a new provider has no name yet.
  pub provider: String,
  /// A provider chook does not know yet: name and URL are asked.
  pub new: bool,
  /// A service chook knows, picked in the chooser: added, not changed.
  pub service: bool,
  /// One that needs no key (a server on this computer): its address
  /// and model are asked instead.
  pub keyless: bool,
  /// The key as typed; never drawn, gone once sent.
  pub key: String,
  pub url: String,
  pub model: String,
  /// Make it the default provider.
  pub default: bool,
  /// The login makes it the default at once, without a model: no
  /// provider was the default (a session then picks a model from its
  /// list).
  pub default_now: bool,
  /// `chook config login` runs.
  pub busy: bool,
  /// Seconds it has run: a server that was asleep can take a while.
  pub waited: f32,
  pub error: Option<String>,
}

/// The form that changes a provider, under its row: its address (one
/// of the config file's own), its model, a new key.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct EditForm {
  pub provider: String,
  /// Opened by a click on its default circle while it had no model: it
  /// becomes the default when its model is saved.
  pub then_default: bool,
  /// The config file defines it (not a built-in one): its address can
  /// change.
  pub own: bool,
  pub url: String,
  pub model: String,
  /// The models the provider listed when last asked, for its model.
  pub models: Vec<String>,
  /// The one of them chook recommends (shown first).
  pub recommended: Option<String>,
}

/// After this many seconds of a key's check, the form says that it
/// still waits for the server.
pub const STILL_WAITING: f32 = 5.0;

/// The words under a key's check that takes long.
pub fn still_waiting(waited: f32) -> String {
  format!(
    "Still waiting for the server ({} s). A server that was asleep can \
     take up to a minute to answer; chook waits 90 s.",
    waited as u32
  )
}

/// The chat models of `models` (not those for embeddings) whose name
/// has every word of `typed`, in order.
pub fn chat_models<'a>(models: &'a [String], typed: &str) -> Vec<&'a str> {
  let words: Vec<String> =
    typed.split_whitespace().map(str::to_lowercase).collect();
  models
    .iter()
    .filter(|m| !crate::model::embedding_model(m))
    .filter(|m| {
      let m = m.to_lowercase();
      words.iter().all(|w| m.contains(w.as_str()))
    })
    .map(String::as_str)
    .collect()
}

/// A key as pasted from somewhere: without the spaces, quotes or the
/// `Bearer ` around it.
pub fn clean_key(key: &str) -> String {
  let mut k = key.trim();
  for _ in 0..2 {
    k = k
      .strip_prefix("Bearer ")
      .or_else(|| k.strip_prefix("bearer "))
      .unwrap_or(k)
      .trim();
    for q in ['"', '\'', '`'] {
      if k.len() >= 2 && k.starts_with(q) && k.ends_with(q) {
        k = k[1..k.len() - 1].trim();
      }
    }
  }
  k.to_string()
}

/// What a login or a new provider came to, shown where its form was
/// until Done: how many models the provider lists, and what is left to
/// do (choosing its model, making it the default).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Added {
  pub provider: String,
  /// A new provider (else a new key for one chook knows).
  pub new: bool,
  /// The key was tried with the provider's list of models.
  pub checked: bool,
  /// A server without a key (a local one).
  pub keyless: bool,
  /// The provider's models, as its list said.
  pub models: Vec<String>,
  /// The one of them chook recommends (shown first).
  pub recommended: Option<String>,
  /// The model being typed: it narrows the list, Enter keeps it.
  pub filter: String,
  /// It becomes the default once its model is chosen (asked for in the
  /// form; a default without a model would keep sessions from starting
  /// with chook 0.2.7 and earlier).
  pub make_default: bool,
}

impl Added {
  /// The line that says what happened.
  pub fn headline(&self) -> String {
    let p = &self.provider;
    let did = if self.new {
      format!("Added {p}")
    } else {
      format!("Logged in to {p}")
    };
    // The models to chat with; those for embeddings are not counted.
    let n = chat_models(&self.models, "").len();
    if self.keyless {
      format!("{did} (no key needed)")
    } else if self.checked && n == 0 {
      did
    } else if self.checked {
      format!("{did} — {n} model{}", if n == 1 { "" } else { "s" })
    } else {
      format!(
        "{did} — the key is kept untried: {p} lists no models, so the \
         first question shows whether it works"
      )
    }
  }

  /// The chat models whose name has every word typed, in order.
  pub fn matching(&self) -> Vec<&str> {
    chat_models(&self.models, &self.filter)
  }
}

/// Why `chook config login` kept no key, in words for the form.
pub fn login_problem(r: &LoginReport) -> String {
  let Some(p) = &r.problem else {
    return "chook kept no key".into();
  };
  let detail = p.detail.trim_start_matches('✗').trim();
  match p.kind.as_str() {
    "rejected" => {
      format!("Key rejected ({detail}). Check the key and paste it again.")
    }
    "unreachable" => {
      format!("Address unreachable ({detail}). Check the address.")
    }
    "unexpected" => format!(
      "The server gave an unexpected answer ({detail}). Check the address."
    ),
    _ => detail.to_string(),
  }
}

/// The Claude API's host: its provider (`anthropic`) logs in on its row.
const CLAUDE_HOST: &str = "api.anthropic.com";

/// The host and port of an address (`https://h.example:8080/v1` →
/// `h.example:8080`), lower case.
fn host_of(url: &str) -> String {
  let rest = url.trim().split_once("://").map_or(url, |(_, r)| r);
  let host = rest.split(['/', '?', '#']).next().unwrap_or("");
  let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
  host.to_ascii_lowercase()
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
  /// What the last login or new provider came to, until Done.
  pub added: Option<Added>,
  /// Scroll the login form (or what it came to) into view once laid
  /// out: with many providers it opens below the fold.
  pub reveal: bool,
  /// A provider being changed.
  pub edit: Option<EditForm>,
  /// The chooser of Add a provider is open.
  pub chooser: bool,
  /// The provider whose removal is being asked about.
  pub remove: Option<String>,
  /// The rows whose change runs, by provider.
  pub busy: HashMap<String, RowBusy>,
  /// The button of the providers' part that has the keys (its action).
  pub focus: Option<String>,
  /// Scroll that button into view once laid out.
  pub reveal_focus: bool,
  /// What the last change of a provider came to, over the list.
  pub note: Option<String>,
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
      added: None,
      reveal: false,
      edit: None,
      chooser: false,
      remove: None,
      busy: HashMap::new(),
      focus: None,
      reveal_focus: false,
      note: None,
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
/// The model of a provider just added or logged in to.
pub const SET_ADDED_MODEL_ID: &str = "settings-added-model";
/// The address of the provider being changed.
pub const SET_EDIT_URL_ID: &str = "settings-edit-url";
/// The model of the provider being changed.
pub const SET_EDIT_MODEL_ID: &str = "settings-edit-model";
/// The login form, or what it came to: scrolled into view.
pub const LOGIN_CARD_ID: &str = "settings-login-card";

/// The login form's fields in Tab order.
fn form_fields(new: bool) -> Vec<&'static str> {
  if new {
    vec![SET_NAME_ID, SET_URL_ID, SET_KEY_ID, SET_LOGIN_MODEL_ID]
  } else {
    vec![SET_KEY_ID, SET_LOGIN_MODEL_ID]
  }
}

impl App {
  /// The forms of providers the report no longer has are closed: the
  /// list shows only what the file says.
  fn drop_gone_forms(&mut self) {
    let names: Vec<String> = self
      .config
      .report
      .as_ref()
      .map(|r| r.providers.iter().map(|p| p.name.clone()).collect())
      .unwrap_or_default();
    let Some(v) = &mut self.settings_view else {
      return;
    };
    let here = |n: &str| names.iter().any(|x| x == n);
    if v.edit.as_ref().is_some_and(|e| !here(&e.provider)) {
      v.edit = None;
    }
    if v.remove.as_deref().is_some_and(|n| !here(n)) {
      v.remove = None;
    }
    v.busy.retain(|n, _| here(n));
  }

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
      // The one on its way may have left before a change was written:
      // another follows it.
      self.config.again = true;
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
      if std::mem::take(&mut self.config.again) {
        self.load_config();
      }
      match result.map(|json| serde_json::from_str::<ConfigReport>(&json)) {
        Ok(Ok(report)) => {
          let old = self.config.report.replace(report);
          self.config.error = None;
          self.sync_default_mode();
          // The list is what the file says now: the rows of changes
          // written show them.
          self.rows_settled();
          self.drop_gone_forms();
          self.reach_reported(old.as_ref());
          self.providers_reported(old.as_ref());
        }
        Ok(Err(e)) => {
          self.config.error =
            Some(format!("chook printed settings this app cannot read ({e})"));
        }
        Err(why) => self.config.error = Some(why),
      }
      return;
    }
    if let ConfigJob::Check(provider) = &job {
      self.check_done(provider, result);
      return;
    }
    if matches!(&job, ConfigJob::Set { field, .. }
                if field == super::start_fix::FIX_FIELD)
    {
      self.start_fix_done(result);
      return;
    }
    if let Some(p) = provider_list::provider_of(&job) {
      self.row_written(&p);
    }
    if let ConfigJob::Login { provider, url, .. } = &job {
      self.login_done(provider.clone(), url.is_some(), result);
      self.load_config();
      return;
    }
    if let Some(v) = &mut self.settings_view {
      v.note = None;
    }
    let field = match &job {
      ConfigJob::Set { field, .. } => field.clone(),
      ConfigJob::Login { .. } => "login".to_string(),
      ConfigJob::Logout(p) => format!("logout:{p}"),
      ConfigJob::UseAnt(_) => "ant".to_string(),
      ConfigJob::Remove(p) => format!("row:{p}"),
      ConfigJob::Show | ConfigJob::Check(_) => {
        unreachable!("handled above")
      }
    };
    let what = match &job {
      ConfigJob::Login { provider, .. } => format!("Logged in to {provider}"),
      ConfigJob::Logout(p) => format!("The key of {p} is removed"),
      ConfigJob::UseAnt(p) => format!("{p} signs in with ant now"),
      ConfigJob::Remove(p) => {
        format!("{p} is removed from your config file")
      }
      ConfigJob::Set { field, changes } if field == "providers" => {
        match changes.iter().find(|(k, _)| k == "default") {
          Some((_, Some(p))) => format!("{p} is the default now"),
          _ => "Saved".to_string(),
        }
      }
      ConfigJob::Set { field, .. } if field == "edit" => {
        let p = self
          .settings_view
          .as_ref()
          .and_then(|v| v.edit.as_ref())
          .map(|e| e.provider.clone())
          .unwrap_or_default();
        format!("{p} is changed")
      }
      _ => "Saved".to_string(),
    };
    if let Some(v) = &mut self.settings_view {
      v.pending = v.pending.saturating_sub(1);
    }
    match result {
      Ok(_) => {
        if let Some(v) = &mut self.settings_view {
          v.errors.remove(&field);
          // A provider's key or address: the running sessions read
          // their provider again (`providers/reload`).
          let live = matches!(field.as_str(), "login" | "edit" | "ant")
            || field.starts_with("logout:");
          let applies = if live {
            "open sessions use it too"
          } else {
            "applies to new sessions"
          };
          v.saved = Some(format!("{what} · {applies}"));
          if provider_list::provider_of(&job).is_some() {
            v.note = Some(what.clone());
          }
          if field == "login" {
            // A server without a key: its settings are written.
            let form = v.login.take();
            if let Some(f) = form {
              let added = Added {
                provider: f.provider.trim().to_string(),
                new: f.new || f.service,
                keyless: true,
                make_default: f.default
                  && !f.default_now
                  && f.model.trim().is_empty(),
                ..Added::default()
              };
              v.saved =
                Some(format!("{} · applies to new sessions", added.headline()));
              v.added = Some(added);
              v.reveal = true;
            }
          }
          if field == "default-model" {
            v.model_text = None;
          }
          if field == "edit" {
            v.edit = None;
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
    // A click with the pointer: the keys' ring goes (Enter puts it back
    // where the keys go next).
    if let Some(v) = &mut self.settings_view {
      v.focus = None;
    }
    if self.provider_list_click(verb, arg) {
      return true;
    }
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
      "cfg-login" => self.open_login(arg, false),
      "cfg-edit" => self.open_edit(arg),
      "cfg-edit-cancel" => {
        if let Some(v) = &mut self.settings_view {
          v.edit = None;
          v.errors.remove("edit");
        }
      }
      "cfg-edit-save" => self.save_edit(),
      "cfg-edit-model" => {
        if let Some(e) =
          self.settings_view.as_mut().and_then(|v| v.edit.as_mut())
        {
          e.model = arg.to_string();
        }
      }
      "cfg-edit-key" => {
        let name = self
          .settings_view
          .as_ref()
          .and_then(|v| v.edit.as_ref())
          .map(|e| e.provider.clone());
        if let Some(name) = name {
          self.open_login(&name, false);
        }
      }
      "cfg-login-default" => {
        if let Some(f) = self.login_form() {
          f.default = !f.default;
        }
      }
      "cfg-login-cancel" => {
        if let Some(v) = &mut self.settings_view {
          // A service's form goes back to the chooser it came from.
          v.chooser = v.login.take().is_some_and(|f| f.service || f.new);
        }
        self.interaction.focused_id = None;
      }
      "cfg-login-go" => self.submit_login(),
      "cfg-added-model" => self.save_added_model(arg),
      "cfg-added-save" => {
        let typed = self
          .settings_view
          .as_ref()
          .and_then(|v| v.added.as_ref())
          .map(|a| a.filter.clone())
          .unwrap_or_default();
        self.save_added_model(&typed);
      }
      "cfg-added-done" => {
        // Not before its model is chosen (the button is greyed).
        let pending = self.settings_view.as_ref().and_then(|v| {
          let a = v.added.as_ref()?;
          let r = self.config.report.as_ref()?;
          let p = r.providers.iter().find(|p| p.name == a.provider)?;
          p.model.is_none().then_some(())
        });
        if pending.is_some() {
          return true;
        }
        if let Some(v) = &mut self.settings_view {
          v.added = None;
          v.errors.remove("added");
        }
      }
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
          v.login = None;
        }
        self.row_busy(arg, "Setting up the ant sign-in…");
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
    if typed.is_empty() {
      if let Some(v) = &mut self.settings_view {
        v.errors.insert(
          "default-model".into(),
          format!(
            "{name} is the default provider and needs a model; choose one \
             (or make another provider the default first)"
          ),
        );
      }
      return;
    }
    let key = format!("providers.{name}.model");
    self.config_set("default-model", vec![(key, Some(typed))]);
  }

  pub(super) fn login_form(&mut self) -> Option<&mut LoginForm> {
    self.settings_view.as_mut()?.login.as_mut()
  }

  /// Opens the login form for `provider` (or for a new one).
  pub(super) fn open_login(&mut self, provider: &str, new: bool) {
    let is_default = self
      .config
      .report
      .as_ref()
      .and_then(|r| r.providers.iter().find(|p| p.name == provider))
      .is_some_and(|p| p.default);
    // One that is not in the list (a service without a key, asked for
    // from elsewhere) gets the chooser's form, over the list.
    let unlisted = !new
      && self.config.report.as_ref().is_some_and(|r| {
        !provider_list::listed(r).iter().any(|p| p.name == provider)
      });
    // The first provider with a key becomes the default unless one is.
    let none_default = self
      .config
      .report
      .as_ref()
      .is_none_or(|r| !r.providers.iter().any(|p| p.default));
    if let Some(v) = &mut self.settings_view {
      v.section = Section::Providers;
      v.query.clear();
      v.added = None;
      v.edit = None;
      v.remove = None;
      v.chooser = false;
      v.focus = None;
      v.reveal = true;
      v.login = Some(LoginForm {
        provider: provider.to_string(),
        new,
        service: unlisted,
        default: is_default || none_default,
        ..LoginForm::default()
      });
    }
    self.interaction.focused_id =
      Some(if new { SET_NAME_ID } else { SET_KEY_ID }.into());
  }

  /// What `chook config login --json` came to: the form makes way for
  /// what was added, or says why the key was not kept.
  fn login_done(
    &mut self,
    provider: String,
    new: bool,
    result: Result<String, String>,
  ) {
    let outcome = match result {
      Ok(text) => match serde_json::from_str::<LoginReport>(&text) {
        Ok(r) if r.ok => Ok(Added {
          provider: r.provider,
          new,
          checked: r.checked,
          models: r.models,
          recommended: r.recommended,
          ..Added::default()
        }),
        Ok(r) => Err(login_problem(&r)),
        // A chook that answers in words: it kept the key.
        Err(_) => Ok(Added {
          provider,
          new,
          checked: true,
          ..Added::default()
        }),
      },
      Err(why) => Err(why),
    };
    // A service picked in the chooser is added, not logged in to.
    let new = new
      || self
        .settings_view
        .as_ref()
        .and_then(|v| v.login.as_ref())
        .is_some_and(|f| f.service);
    // Asked to be the default without a model: once it has one.
    let make_default = self
      .settings_view
      .as_ref()
      .and_then(|v| v.login.as_ref())
      .is_some_and(|f| {
        f.default && !f.default_now && f.model.trim().is_empty()
      });
    let outcome = outcome.map(|a| Added {
      new,
      make_default,
      ..a
    });
    let Some(v) = &mut self.settings_view else {
      if let Err(why) = outcome {
        self.toasts.push(
          format!("{}  {why}", ui_icon::TriangleAlert),
          ToastKind::Warning,
          8.0,
        );
      }
      return;
    };
    v.pending = v.pending.saturating_sub(1);
    v.reveal = true;
    match outcome {
      Ok(added) => {
        let reach = if added.checked {
          provider_list::Reach::Works(
            added.models.clone(),
            added.recommended.clone(),
          )
        } else {
          provider_list::Reach::Unlisted
        };
        let name = added.provider.clone();
        let line = added.headline();
        v.saved = Some(format!("{line} · applies to new sessions"));
        v.login = None;
        v.errors.remove("login");
        v.added = Some(added);
        v.focus = Some("cfg-added-done".into());
        self.interaction.focused_id = None;
        // Kept through the report that follows (the provider changed).
        self.set_reach(&name, reach, true);
        self.toasts.push(
          format!("{}  {line}", ui_icon::Check),
          ToastKind::Success,
          3.0,
        );
      }
      Err(why) => {
        if let Some(form) = &mut v.login {
          form.busy = false;
          form.error = Some(why);
        } else {
          v.errors.insert("login".into(), why);
        }
      }
    }
  }

  /// Opens the form that changes `provider`, under its row.
  fn open_edit(&mut self, provider: &str) {
    let Some(p) = self
      .config
      .report
      .as_ref()
      .and_then(|r| r.providers.iter().find(|p| p.name == provider))
      .cloned()
    else {
      return;
    };
    // Its pencil again closes it.
    let open = self
      .settings_view
      .as_ref()
      .and_then(|v| v.edit.as_ref())
      .is_some_and(|e| e.provider == provider);
    // The models it listed when last asked, to pick from.
    let (models, recommended) = match self.provider_reach(provider) {
      Some(provider_list::Reach::Works(m, r)) => (m.clone(), r.clone()),
      _ => (Vec::new(), None),
    };
    if let Some(v) = &mut self.settings_view {
      v.login = None;
      v.added = None;
      v.remove = None;
      v.chooser = false;
      v.errors.remove("edit");
      if open {
        v.edit = None;
        v.focus = Some(format!("cfg-edit:{provider}"));
        self.interaction.focused_id = None;
        return;
      }
      v.reveal = true;
      v.focus = None;
      v.edit = Some(EditForm {
        provider: p.name.clone(),
        then_default: false,
        own: p.configured && !p.builtin,
        url: p.url.clone(),
        model: p.model.clone().unwrap_or_default(),
        models,
        recommended,
      });
    }
    self.interaction.focused_id = Some(SET_EDIT_MODEL_ID.into());
  }

  /// Writes what changed in the edit form, one setting each.
  fn save_edit(&mut self) {
    let Some(e) = self.settings_view.as_ref().and_then(|v| v.edit.clone())
    else {
      return;
    };
    let Some(p) = self
      .config
      .report
      .as_ref()
      .and_then(|r| r.providers.iter().find(|p| p.name == e.provider))
      .cloned()
    else {
      return;
    };
    let name = &e.provider;
    let url = e.url.trim();
    let model = e.model.trim();
    let error = if e.own && url.is_empty() {
      Some("its address cannot be empty".to_string())
    } else if model.chars().any(char::is_whitespace) {
      Some("a model's name has no spaces".to_string())
    } else if model.is_empty() && e.then_default {
      Some(format!(
        "choose {name}'s model first: then it is the default"
      ))
    } else if model.is_empty() && p.default {
      Some(format!(
        "{name} is the default provider and needs a model (make another \
         provider the default first to leave it without one)"
      ))
    } else {
      None
    };
    if let Some(why) = error {
      if let Some(v) = &mut self.settings_view {
        v.errors.insert("edit".into(), why);
      }
      return;
    }
    let mut changes = Vec::new();
    if e.own && url != p.url {
      changes.push((format!("providers.{name}.url"), Some(url.to_string())));
    }
    if model != p.model.as_deref().unwrap_or("") {
      let value = (!model.is_empty()).then(|| model.to_string());
      changes.push((format!("providers.{name}.model"), value));
    }
    if e.then_default && !p.default {
      changes.push(("default".into(), Some(name.clone())));
    }
    if changes.is_empty() {
      if let Some(v) = &mut self.settings_view {
        v.edit = None;
      }
      return;
    }
    self.row_busy(name, "Saving…");
    self.config_set("edit", changes);
  }

  /// Seconds pass for a key's check that is under way (its note);
  /// true while one is.
  pub(super) fn settings_tick(&mut self, dt: f32) -> bool {
    let Some(v) = &mut self.settings_view else {
      return false;
    };
    let mut waiting = false;
    if let Some(f) = v.login.as_mut().filter(|f| f.busy) {
      f.waited += dt;
      waiting = true;
    }
    for b in v.busy.values_mut() {
      b.waited += dt;
      waiting = true;
    }
    waiting
  }

  /// The provider just added gets `model` as its default model.
  fn save_added_model(&mut self, model: &str) {
    let Some(v) = &mut self.settings_view else {
      return;
    };
    let Some(added) = &mut v.added else {
      return;
    };
    let model = model.trim().to_string();
    if model.is_empty() || model.chars().any(char::is_whitespace) {
      v.errors.insert(
        "added".into(),
        "choose a model above, or type its name (no spaces)".into(),
      );
      return;
    }
    added.filter = model.clone();
    let name = added.provider.clone();
    let key = format!("providers.{name}.model");
    let mut changes = vec![(key, Some(model))];
    if added.make_default {
      changes.push(("default".into(), Some(name.clone())));
    }
    self.row_busy(&name, "Saving…");
    self.config_set("added", changes);
  }

  /// The clipboard's text into the key field (its Paste button).
  pub fn paste_key(&mut self, clip: &mut dyn Clipboard) {
    let text = clip.get_text();
    self.interaction.focused_id = Some(SET_KEY_ID.into());
    if let (Some(text), Some(form)) = (text, self.login_form()) {
      form.key.push_str(text.trim());
    }
  }

  /// After the layout: the login form, the chooser (or what a login
  /// came to) scrolled into view, its top first when it is taller than
  /// the view.
  pub(super) fn reveal_login(&mut self) {
    if !self.settings_view.as_ref().is_some_and(|v| v.reveal) {
      return;
    }
    let laid_out =
      absolute_bounds(&self.ui, &self.interaction, LOGIN_CARD_ID).is_some();
    if !laid_out {
      return;
    }
    if let Some(v) = &mut self.settings_view {
      v.reveal = false;
    }
    self.scroll_into_view(LOGIN_CARD_ID);
  }

  /// Checks the form and hands the login to chook.
  fn submit_login(&mut self) {
    let known: Vec<String> = self
      .config
      .report
      .as_ref()
      .map(|r| r.providers.iter().map(|p| p.name.clone()).collect())
      .unwrap_or_default();
    // No provider is the default: this one becomes it at once, with or
    // without a model. Otherwise nothing chooses it when its key is out
    // of chook's reach (the Windows sandbox), and other programs reading
    // the config file see no provider at all.
    let none_default = self
      .config
      .report
      .as_ref()
      .is_some_and(|r| !r.providers.iter().any(|p| p.default));
    let Some(form) = self.login_form() else {
      return;
    };
    if form.busy {
      return;
    }
    let keyless = form.keyless;
    let name = form.provider.trim().to_string();
    let url = form.url.trim().to_string();
    let model = form.model.trim().to_string();
    let key = clean_key(&form.key);
    // The rule `chook config login` checks too, so that a name the
    // form takes can keep its key.
    let bad_name = provider_name::check(&name).err();
    let error = if name.is_empty() {
      Some("give the provider a short name, e.g. work".to_string())
    } else if let Some(why) = bad_name {
      Some(format!("{why} (e.g. work or OpenAI-Test)"))
    } else if form.new && known.contains(&name) {
      Some(format!(
        "there is a provider called {name} already: change it with Edit \
         on its row, or choose another name"
      ))
    } else if (form.new || keyless)
      && !(url.starts_with("http://") || url.starts_with("https://"))
    {
      Some("the address starts with http:// or https://".to_string())
    } else if form.new && host_of(&url) == CLAUDE_HOST {
      // The Claude API speaks a protocol of its own.
      Some(
        "that is the Claude API, which has a protocol of its own: choose \
         Anthropic under Add a provider, or give anthropic a new key with \
         Edit on its row (this form adds OpenAI-compatible servers)"
          .to_string(),
      )
    } else if !form.new && !keyless && key.is_empty() {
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
    form.waited = 0.0;
    let default = form.default;
    let new = form.new;
    // The key leaves the form for chook's stdin.
    form.key.clear();
    let model = (!model.is_empty()).then_some(model);
    // The default only with a model, unless there is none: chosen after
    // the login otherwise (see Added::make_default).
    let default = default && (model.is_some() || none_default);
    form.default_now = default && model.is_none();
    let job = if key.is_empty() {
      // A server without a key (a local one): only its settings.
      let mut changes = vec![(format!("providers.{name}.url"), Some(url))];
      if new {
        changes.push((format!("providers.{name}.auth"), Some("none".into())));
      }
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
    self.tooltips.set(
      "cfg-key-paste",
      "Paste the key from the clipboard (Ctrl+V, Shift+Insert)",
    );
    let Some(r) = &self.config.report else {
      return;
    };
    let names: Vec<(String, bool, bool, bool)> = r
      .providers
      .iter()
      .map(|p| {
        (
          p.name.clone(),
          p.key.available,
          provider_list::can_be_default(p),
          super::providers::has_key(p),
        )
      })
      .collect();
    for (name, keyed, can, usable) in names {
      let login = if keyed {
        format!("Enter a new key for {name}")
      } else {
        format!("Log in to {name} with an API key")
      };
      self.tooltips.set(format!("cfg-login:{name}"), login);
      let default = if can {
        format!("Make {name} the default: new sessions use it")
      } else if usable {
        format!("Choose {name}'s model and make it the default")
      } else {
        format!("{name} needs a key before it can be the default")
      };
      self.tooltips.set(format!("cfg-default:{name}"), default);
      self.tooltips.set(
        format!("cfg-edit:{name}"),
        format!("Change {name}: its address, model or key"),
      );
      self.tooltips.set(
        format!("cfg-check:{name}"),
        format!("Try {name}'s key now and count its models"),
      );
      self.tooltips.set(
        format!("cfg-remove:{name}"),
        format!("Remove {name} from your config file (asks first)"),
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
      let service = v.login.as_ref().is_some_and(|f| f.service || f.new);
      if v.login.take().is_some()
        || v.added.take().is_some()
        || v.edit.take().is_some()
        || v.remove.take().is_some()
        || std::mem::take(&mut v.chooser)
      {
        // A service's form goes back to the chooser.
        v.chooser = service;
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
    if self.provider_list_key(ev) {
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
    let pasted = key_paste_chord(ev).then(|| clip.get_text()).flatten();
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
      SET_EDIT_URL_ID | SET_EDIT_MODEL_ID => {
        if let Some(e) = &mut v.edit {
          if id == SET_EDIT_URL_ID {
            e.url = text;
          } else {
            e.model = text;
          }
        }
        if submitted {
          self.save_edit();
        }
      }
      SET_ADDED_MODEL_ID => {
        if let Some(a) = &mut v.added {
          a.filter = text.clone();
        }
        if submitted {
          self.save_added_model(&text);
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

/// Pastes into the key field: Ctrl+V (Cmd+V), Ctrl+Shift+V as in a
/// terminal, and Shift+Insert.
fn key_paste_chord(ev: &InputEvent) -> bool {
  match ev {
    InputEvent::Key { key, mods, .. } => match key {
      Key::Character(c) => {
        mods.command() && !mods.alt && c.eq_ignore_ascii_case("v")
      }
      Key::Insert => mods.shift && !mods.ctrl && !mods.alt,
      _ => false,
    },
    _ => false,
  }
}
