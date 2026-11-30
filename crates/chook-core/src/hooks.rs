//! Hooks: commands the user configures to run when something happens in a
//! session (see docs/hooks.md).
//!
//! A hook names an [`Event`] (`PreToolUse`, `PostToolUse`,
//! `UserPromptSubmit`, `SessionStart`, `Stop`, `HelperStart`,
//! `HelperStop`), optionally a matcher (`edit|write:**/*.rs`), and a
//! command line. Hooks come from the user's config (`[[hooks]]`) and from
//! the project's `.chook/config.toml`; a project's hooks run only after the
//! user approved exactly that definition (kept in `hooks/state.json` of
//! the data folder, like the approvals of a project's MCP servers), since
//! a project must never run programs just by being opened.
//!
//! Hooks run through the session's command runner ([`crate::run`]): the
//! same sandbox as the model's commands (the project, the toolchains, no
//! network unless `[run] network` says otherwise), with a time limit. Each
//! gets the event as JSON on stdin and may answer with its exit code and
//! JSON on stdout (see [`interpret`]). They never change what the model
//! may do beyond refusing: a hook can deny a call or a prompt, add text to
//! the model's context and report problems, but it cannot allow anything
//! the mode and rules would ask about or refuse.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use chook_protocol::{self as p, Event as ProtoEvent, NoticeKind, Outcome};
use globset::{GlobBuilder, GlobMatcher};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::audit::{self, AuditLog, CommandRecord};
use crate::events::{Interrupt, SharedSink, Task};
use crate::permissions::Class;
use crate::run::commands::{Commands, StartOptions};
use crate::run::plan::Shell;

/// The state file, below the data folder.
pub const STATE_FILE: &str = "hooks/state.json";
/// A hook's time limit without one of its own, in seconds.
pub const DEFAULT_TIMEOUT: u64 = 60;
/// The longest time limit a hook may have, in seconds.
pub const MAX_TIMEOUT: u64 = 600;
/// The most of a hook's text (context, reason) that is used.
const TEXT_MAX: usize = 10_000;
/// The most of a tool's result a hook gets in its input.
const RESULT_MAX: usize = 4_000;

/// When a hook runs.
#[derive(
  Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize,
)]
pub enum Event {
  /// Before a tool call is decided and run; may refuse it.
  PreToolUse,
  /// After a tool call ran; may add a note for the model.
  PostToolUse,
  /// A question goes to the model; may refuse it or add context.
  UserPromptSubmit,
  /// A conversation starts (also a new or resumed one); may add context.
  SessionStart,
  /// A turn ended.
  Stop,
  /// A helper agent started.
  HelperStart,
  /// A helper agent ended (done, failed, timed out, interrupted).
  HelperStop,
}

impl Event {
  pub const ALL: [Event; 7] = [
    Event::PreToolUse,
    Event::PostToolUse,
    Event::UserPromptSubmit,
    Event::SessionStart,
    Event::Stop,
    Event::HelperStart,
    Event::HelperStop,
  ];

  pub fn name(self) -> &'static str {
    match self {
      Event::PreToolUse => "PreToolUse",
      Event::PostToolUse => "PostToolUse",
      Event::UserPromptSubmit => "UserPromptSubmit",
      Event::SessionStart => "SessionStart",
      Event::Stop => "Stop",
      Event::HelperStart => "HelperStart",
      Event::HelperStop => "HelperStop",
    }
  }

  pub fn parse(text: &str) -> Option<Event> {
    Event::ALL
      .into_iter()
      .find(|e| e.name().eq_ignore_ascii_case(text.trim()))
  }

  /// Events whose matcher names tools.
  fn about_tools(self) -> bool {
    matches!(self, Event::PreToolUse | Event::PostToolUse)
  }

  /// Events whose matcher names helpers.
  fn about_helpers(self) -> bool {
    matches!(self, Event::HelperStart | Event::HelperStop)
  }

  /// Events a hook can refuse.
  pub fn can_deny(self) -> bool {
    matches!(self, Event::PreToolUse | Event::UserPromptSubmit)
  }

  /// Events whose hooks can add text to the model's context.
  pub fn takes_context(self) -> bool {
    matches!(
      self,
      Event::UserPromptSubmit | Event::SessionStart | Event::PostToolUse
    )
  }
}

impl std::fmt::Display for Event {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.write_str(self.name())
  }
}

/// `[[hooks]]` of a config file, as written.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookConfig {
  /// A name for lists and lines (default: the event and the number).
  pub name: Option<String>,
  pub event: String,
  /// Which calls (or helpers) it is about: `edit|write:**/*.rs`.
  #[serde(rename = "match")]
  pub matcher: Option<String>,
  /// The command line; `{path}`, `{tool}` and `{event}` are filled in.
  pub run: String,
  /// Seconds before it is stopped (default 60, at most 600).
  pub timeout: Option<u64>,
  /// What a hook that fails or times out means for an event it could
  /// refuse: `"open"` (default: nothing) or `"closed"` (refused).
  pub fail: Option<String>,
}

/// Where a hook comes from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
  /// The user's config file.
  User,
  /// A project's `.chook/config.toml`: runs only once approved.
  Project,
}

impl Origin {
  pub fn name(self) -> &'static str {
    match self {
      Origin::User => "user",
      Origin::Project => "project",
    }
  }
}

/// One part of a matcher: a permission class or a tool name (a glob).
#[derive(Debug, Clone)]
enum Selector {
  Any,
  Class(Class),
  Tool(GlobMatcher),
}

/// Which calls a hook is about.
#[derive(Debug, Clone)]
pub struct Matcher {
  selectors: Vec<Selector>,
  /// Against the call's path, command line or `<server>:<tool>` (or a
  /// helper's name).
  glob: Option<(GlobMatcher, bool)>,
  /// As written.
  pub text: String,
}

impl Matcher {
  /// Parses `SELECTORS[:GLOB]` for `event`.
  pub fn parse(text: &str, event: Event) -> Result<Matcher> {
    let text = text.trim();
    if text.is_empty() {
      bail!("`match` is empty");
    }
    if event.about_helpers() {
      let glob = compile(text, false)?;
      return Ok(Matcher {
        selectors: vec![Selector::Any],
        glob: Some((glob, false)),
        text: text.to_string(),
      });
    }
    if !event.about_tools() {
      bail!("{event} hooks take no `match`: they are not about a tool call");
    }
    let (sel, glob) = match text.split_once(':') {
      Some((s, g)) => (s, Some(g.trim())),
      None => (text, None),
    };
    let mut selectors = Vec::new();
    let mut paths = true;
    for part in sel.split('|').map(str::trim) {
      if part.is_empty() {
        bail!("`{text}`: an empty part before `:`");
      }
      if part == "*" {
        selectors.push(Selector::Any);
        continue;
      }
      if let Some(class) = Class::ALL.into_iter().find(|c| c.name() == part) {
        if !class.has_paths() {
          paths = false;
        }
        selectors.push(Selector::Class(class));
        continue;
      }
      if part
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "_-*?".contains(c))
        && (part.contains('_') || part.contains('*') || part.contains('?'))
      {
        selectors.push(Selector::Tool(compile(part, false)?));
        paths = false;
        continue;
      }
      bail!(
        "`{part}` is neither a permission class ({}) nor a tool name such \
         as edit_file or mcp__github__*",
        Class::ALL.map(|c| c.name()).join(", ")
      );
    }
    let glob = match glob {
      None => None,
      Some("") => bail!("`{text}`: nothing after `:`"),
      Some(g) => {
        if g.split(['/', '\\']).any(|part| part == "..") {
          bail!("`{text}`: `..` is not allowed in the glob");
        }
        Some((compile(g, paths)?, paths))
      }
    };
    Ok(Matcher {
      selectors,
      glob,
      text: text.to_string(),
    })
  }

  /// Whether a call (or a helper) fits.
  pub fn fits(&self, s: &Subject) -> bool {
    let named = self.selectors.iter().any(|sel| match sel {
      Selector::Any => true,
      Selector::Class(c) => s.class == Some(*c),
      Selector::Tool(g) => s.tool.as_deref().is_some_and(|t| g.is_match(t)),
    });
    if !named {
      return false;
    }
    let Some((glob, paths)) = &self.glob else {
      return true;
    };
    let mut targets: Vec<String> = s.target.iter().cloned().collect();
    if *paths && let Some(abs) = &s.path {
      targets.push(abs.to_string_lossy().replace('\\', "/"));
    }
    targets.iter().any(|t| {
      glob.is_match(t)
        || (*paths
          && Path::new(t)
            .ancestors()
            .skip(1)
            .any(|a| !a.as_os_str().is_empty() && glob.is_match(a)))
    })
  }
}

fn compile(glob: &str, paths: bool) -> Result<GlobMatcher> {
  GlobBuilder::new(glob)
    .literal_separator(paths)
    .build()
    .map(|g| g.compile_matcher())
    .map_err(|e| anyhow!("bad glob `{glob}`: {}", e.kind()))
}

/// What a hook's matcher is checked against.
#[derive(Debug, Clone, Default)]
pub struct Subject {
  /// The tool, as the model calls it.
  pub tool: Option<String>,
  pub class: Option<Class>,
  /// The path as the model sees it, the command line, `<server>:<tool>`
  /// or a helper's name.
  pub target: Option<String>,
  /// The absolute path of a file tool's call.
  pub path: Option<PathBuf>,
}

/// One hook, checked.
#[derive(Debug, Clone)]
pub struct Hook {
  pub name: String,
  pub event: Event,
  pub matcher: Option<Matcher>,
  pub run: String,
  pub timeout: Duration,
  /// Failing (or timing out) refuses, for events that can refuse.
  pub fail_closed: bool,
  pub origin: Origin,
  /// `<file>:<line>`.
  pub source: String,
  /// The definition's fingerprint (what an approval is for).
  pub fingerprint: String,
}

impl Hook {
  /// Checks one `[[hooks]]` entry. `n` is its number among the file's
  /// hooks of the same event (for the default name).
  pub fn from_config(
    c: &HookConfig,
    origin: Origin,
    source: String,
    n: usize,
  ) -> Result<Hook> {
    let event = Event::parse(&c.event).ok_or_else(|| {
      anyhow!(
        "event `{}` is not one of {}",
        c.event,
        Event::ALL.map(|e| e.name()).join(", ")
      )
    })?;
    let run = c.run.trim();
    if run.is_empty() {
      bail!("`run` is empty");
    }
    if run.contains('\0') {
      bail!("`run` contains a NUL byte");
    }
    let matcher = c
      .matcher
      .as_deref()
      .map(|m| Matcher::parse(m, event))
      .transpose()?;
    let timeout = c.timeout.unwrap_or(DEFAULT_TIMEOUT);
    if !(1..=MAX_TIMEOUT).contains(&timeout) {
      bail!("timeout must be between 1 and {MAX_TIMEOUT} seconds");
    }
    let fail_closed = match c.fail.as_deref().map(str::trim) {
      None | Some("open") => false,
      Some("closed") => true,
      Some(other) => bail!("fail is \"open\" or \"closed\", not `{other}`"),
    };
    let name = match c.name.as_deref().map(str::trim) {
      Some("") => bail!("`name` is empty"),
      Some(n) => n.to_string(),
      None => format!("{event}-{n}"),
    };
    let text = serde_json::to_string(&(
      event.name(),
      c.matcher.as_deref().map(str::trim),
      run,
      timeout,
      fail_closed,
    ))
    .unwrap_or_default();
    let digest = Sha256::digest(text.as_bytes());
    Ok(Hook {
      name,
      event,
      matcher,
      run: run.to_string(),
      timeout: Duration::from_secs(timeout),
      fail_closed,
      origin,
      source,
      fingerprint: digest.iter().map(|b| format!("{b:02x}")).collect(),
    })
  }

  /// What approving a project's hook lets it do, for a dialog.
  pub fn approval_text(&self) -> String {
    let mut out = format!("runs: {}\nwhen: {}", self.run, self.event);
    if let Some(m) = &self.matcher {
      out.push_str(&format!(" matching {}", m.text));
    }
    out.push_str(&format!(
      "\nin the command sandbox (the project, the toolchains; the network \
       as [run] network says), at most {} s",
      self.timeout.as_secs()
    ));
    out
  }
}

/// Reads the `[[hooks]]` array of a config file's text. `origin` and
/// `file` say where they come from. Bad entries are errors with the
/// line.
pub fn parse_list(
  text: &str,
  file: &Path,
  origin: Origin,
) -> Result<Vec<Hook>> {
  #[derive(Deserialize)]
  struct Only {
    #[serde(default)]
    hooks: Vec<toml::Spanned<toml::Value>>,
  }
  let named = !file.as_os_str().is_empty();
  let only: Only = toml::from_str(text)
    .map_err(|e| anyhow!("{}: {}", file.display(), e.message().trim()))?;
  let mut out = Vec::new();
  let mut counts = std::collections::BTreeMap::new();
  for entry in only.hooks {
    let line = line_of(text, entry.span().start);
    let at = |e: &dyn std::fmt::Display| {
      if named {
        anyhow!("{}, line {line}, in [[hooks]]: {e}", file.display())
      } else {
        anyhow!("line {line}, in [[hooks]]: {e}")
      }
    };
    let cfg: HookConfig = entry
      .into_inner()
      .try_into()
      .map_err(|e: toml::de::Error| at(&e.message().trim()))?;
    let n = {
      let c = counts
        .entry(cfg.event.to_ascii_lowercase())
        .or_insert(0usize);
      *c += 1;
      *c
    };
    let hook =
      Hook::from_config(&cfg, origin, format!("{}:{line}", file.display()), n)
        .map_err(|e| at(&e))?;
    if out.iter().any(|h: &Hook| h.name == hook.name) {
      return Err(at(&format!("a second hook named `{}`", hook.name)));
    }
    out.push(hook);
  }
  Ok(out)
}

fn line_of(text: &str, pos: usize) -> usize {
  text[..pos.min(text.len())].matches('\n').count() + 1
}

/// The approvals of a project's hooks, in `<data dir>/hooks/state.json`.
#[derive(Debug, Clone)]
pub struct State {
  path: Option<PathBuf>,
  project: String,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct StateData {
  /// Project → the fingerprints of its approved hooks.
  #[serde(default)]
  approved: std::collections::BTreeMap<String, BTreeSet<String>>,
}

impl State {
  pub fn new(data_dir: Option<&Path>, project: &Path) -> State {
    State {
      path: data_dir.map(|d| d.join(STATE_FILE)),
      project: project.to_string_lossy().into_owned(),
    }
  }

  fn read(&self) -> StateData {
    self
      .path
      .as_ref()
      .and_then(|p| std::fs::read_to_string(p).ok())
      .and_then(|t| serde_json::from_str(&t).ok())
      .unwrap_or_default()
  }

  pub fn approved(&self, fingerprint: &str) -> bool {
    self
      .read()
      .approved
      .get(&self.project)
      .is_some_and(|s| s.contains(fingerprint))
  }

  pub fn approve(&self, fingerprint: &str) -> Result<()> {
    let Some(path) = &self.path else {
      bail!("this system has no data folder to keep the approval in");
    };
    let mut data = self.read();
    data
      .approved
      .entry(self.project.clone())
      .or_default()
      .insert(fingerprint.to_string());
    if let Some(dir) = path.parent() {
      std::fs::create_dir_all(dir)
        .with_context(|| format!("cannot create {}", dir.display()))?;
    }
    let text = serde_json::to_string_pretty(&data)? + "\n";
    crate::scratch::atomic_write(path, text.as_bytes())
      .with_context(|| format!("cannot write {}", path.display()))
  }
}

/// A hook's answer, read from its exit code and output.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Answer {
  /// It refuses (exit 2, or `"decision": "deny"`), with why.
  pub deny: Option<String>,
  /// Text for the model's context (`"context"`, or plain stdout of a
  /// `UserPromptSubmit` or `SessionStart` hook).
  pub context: Option<String>,
  /// It failed: why (an exit code other than 0 and 2, a timeout, bad
  /// JSON).
  pub error: Option<String>,
  /// For the user: `"message"`, or the first line of stderr.
  pub message: Option<String>,
}

/// Reads a hook's answer:
///
/// - exit 0: stdout may be a JSON object `{"decision": "deny" | "allow",
///   "reason": "...", "context": "...", "message": "..."}` (Claude Code's
///   `"block"`, `"approve"` and `additionalContext`, also inside
///   `hookSpecificOutput`, are taken too); any other stdout of a
///   `UserPromptSubmit` or `SessionStart` hook is context for the model.
/// - exit 2: a refusal; stderr is the reason (for `PostToolUse`, a note
///   for the model).
/// - anything else: the hook failed; stderr says why.
pub fn interpret(
  event: Event,
  code: Option<i32>,
  stdout: &str,
  stderr: &str,
) -> Answer {
  let clip = |s: &str| -> String {
    let s = s.trim();
    if s.len() <= TEXT_MAX {
      return s.to_string();
    }
    let mut end = TEXT_MAX;
    while !s.is_char_boundary(end) {
      end -= 1;
    }
    format!("{}…", &s[..end])
  };
  let first = |s: &str| s.lines().find(|l| !l.trim().is_empty()).map(clip);
  let mut a = Answer::default();
  match code {
    Some(0) => {}
    Some(2) => {
      let why = clip(stderr);
      let why = if why.is_empty() { clip(stdout) } else { why };
      let why = if why.is_empty() {
        "no reason given".to_string()
      } else {
        why
      };
      if event.can_deny() {
        a.deny = Some(why);
      } else if event == Event::PostToolUse {
        a.context = Some(why);
      } else {
        a.message = Some(why);
      }
      return a;
    }
    Some(c) => {
      a.error = Some(match first(stderr) {
        Some(line) => format!("exit {c}: {line}"),
        None => format!("exit {c}"),
      });
      return a;
    }
    None => {
      a.error = Some("ended by a signal".into());
      return a;
    }
  }
  a.message = first(stderr);
  let out = stdout.trim();
  if out.is_empty() {
    return a;
  }
  let parsed: Option<serde_json::Map<String, Value>> = out
    .starts_with('{')
    .then(|| serde_json::from_str(out).ok())
    .flatten();
  let Some(obj) = parsed else {
    if out.starts_with('{') {
      a.error = Some("its stdout starts like JSON but is not".into());
    } else if matches!(event, Event::UserPromptSubmit | Event::SessionStart) {
      a.context = Some(clip(out));
    }
    return a;
  };
  let specific = obj.get("hookSpecificOutput").and_then(Value::as_object);
  let field = |names: &[&str]| -> Option<String> {
    for n in names {
      for o in [Some(&obj), specific].into_iter().flatten() {
        if let Some(v) = o.get(*n).and_then(Value::as_str)
          && !v.trim().is_empty()
        {
          return Some(clip(v));
        }
      }
    }
    None
  };
  let decision =
    field(&["decision", "permissionDecision"]).map(|d| d.to_ascii_lowercase());
  let reason = field(&["reason", "permissionDecisionReason"]);
  match decision.as_deref() {
    Some("deny") | Some("block") if event.can_deny() => {
      a.deny = Some(reason.unwrap_or_else(|| "no reason given".into()));
    }
    Some("deny") | Some("block") if event == Event::PostToolUse => {
      a.context = reason;
    }
    // `allow` (and anything else) leaves the call to the normal
    // decision: hooks only ever tighten.
    _ => {}
  }
  if let Some(ctx) = field(&["context", "additionalContext"])
    && event.takes_context()
  {
    a.context = Some(match a.context.take() {
      Some(before) => format!("{before}\n{ctx}"),
      None => ctx,
    });
  }
  if let Some(m) = field(&["message", "systemMessage"]) {
    a.message = Some(m);
  }
  a
}

/// Quotes `word` for `shell`.
pub fn quote(word: &str, shell: Shell) -> String {
  let windows = cfg!(windows);
  match shell {
    Shell::PowerShell | Shell::Pwsh => {
      format!("'{}'", word.replace('\'', "''"))
    }
    Shell::Default if windows => format!("\"{}\"", word.replace('"', "")),
    _ => {
      if !word.is_empty()
        && word
          .chars()
          .all(|c| c.is_ascii_alphanumeric() || "/._-+=:,@".contains(c))
      {
        word.to_string()
      } else {
        format!("'{}'", word.replace('\'', "'\\''"))
      }
    }
  }
}

/// The command line with `{path}`, `{tool}` and `{event}` filled in
/// (quoted for the shell; `{{` and `}}` stand for braces).
pub fn expand(run: &str, values: &[(&str, &str)], shell: Shell) -> String {
  let mut out = String::new();
  let mut rest = run;
  while let Some(i) = rest.find(['{', '}']) {
    out.push_str(&rest[..i]);
    let tail = &rest[i..];
    if tail.starts_with("{{") || tail.starts_with("}}") {
      out.push_str(&tail[..1]);
      rest = &tail[2..];
      continue;
    }
    if tail.starts_with('{')
      && let Some(end) = tail.find('}')
      && let Some((_, v)) = values.iter().find(|(k, _)| *k == &tail[1..end])
    {
      out.push_str(&quote(v, shell));
      rest = &tail[end + 1..];
      continue;
    }
    out.push_str(&tail[..1]);
    rest = &tail[1..];
  }
  out.push_str(rest);
  out
}

/// What the hooks of one event came to.
#[derive(Debug, Clone, Default)]
pub struct Fired {
  /// A hook refused: its name and why.
  pub deny: Option<(String, String)>,
  /// Text for the model: (hook, text), in order.
  pub context: Vec<(String, String)>,
  /// How many hooks ran.
  pub ran: usize,
}

impl Fired {
  /// The context as one block for the model.
  pub fn context_block(&self) -> Option<String> {
    if self.context.is_empty() {
      return None;
    }
    let parts: Vec<String> = self
      .context
      .iter()
      .map(|(name, text)| format!("[from the hook `{name}`]\n{text}"))
      .collect();
    Some(parts.join("\n\n"))
  }
}

/// What a hook gets on stdin besides the event's own fields.
#[derive(Debug, Clone, Default)]
pub struct Input {
  pub subject: Subject,
  /// The event's fields (tool, arguments, result, prompt, ...).
  pub fields: serde_json::Map<String, Value>,
}

/// The hooks of a session and what runs them.
pub struct Hooks {
  hooks: Vec<Hook>,
  /// Problems with the definitions (a project's bad file), said once.
  pub problems: Vec<String>,
  state: State,
  /// The runner, or why hooks cannot run.
  runner: Mutex<Result<(Commands, Shell, bool), String>>,
  cwd: PathBuf,
  events: Mutex<SharedSink>,
  interrupt: Mutex<Arc<Interrupt>>,
  audit: Option<AuditLog>,
  session: Mutex<Option<String>>,
  /// Said already: hooks cannot run, project hooks wait.
  told: Mutex<BTreeSet<String>>,
  /// Off for this session (`--no-hooks`).
  off: Option<String>,
}

/// The hooks of a session, from the user's config and the project files.
pub struct Setup {
  pub hooks: Vec<Hook>,
  pub problems: Vec<String>,
  /// The folder hooks run in (the project's first folder).
  pub cwd: PathBuf,
  /// What approvals are kept for (the project's first folder; for a
  /// helper, its project's).
  pub project: PathBuf,
  pub data_dir: Option<PathBuf>,
  pub audit: Option<AuditLog>,
  /// Why hooks are off, when they are.
  pub off: Option<String>,
}

impl Setup {
  /// The hooks of the user's config (`user`, read from `user_file`) and
  /// of the project files of `folders` (unless `project_hooks` is false).
  /// Errors in the user's config fail; a project file's are problems.
  pub fn load(
    user: Option<(&str, &Path)>,
    folders: &[PathBuf],
    project_hooks: bool,
  ) -> Result<(Vec<Hook>, Vec<String>)> {
    let mut hooks = match user {
      Some((text, file)) => parse_list(text, file, Origin::User)?,
      None => Vec::new(),
    };
    let mut problems = Vec::new();
    if !project_hooks {
      return Ok((hooks, problems));
    }
    for folder in folders {
      let file = folder.join(crate::settings::PROJECT_FILE);
      let Ok(text) = std::fs::read_to_string(&file) else {
        continue;
      };
      match parse_list(&text, &file, Origin::Project) {
        Ok(list) => {
          for mut h in list {
            if hooks.iter().any(|o| o.name == h.name) {
              h.name =
                format!("{} ({})", h.name, h.fingerprint[..6].to_owned());
            }
            hooks.push(h);
          }
        }
        Err(e) => problems.push(format!("{e:#}; its hooks do not run")),
      }
    }
    Ok((hooks, problems))
  }
}

impl Hooks {
  pub fn new(setup: Setup) -> Hooks {
    Hooks {
      state: State::new(setup.data_dir.as_deref(), &setup.project),
      hooks: setup.hooks,
      problems: setup.problems,
      runner: Mutex::new(Err("hooks are not connected yet".into())),
      cwd: setup.cwd,
      events: Mutex::new(SharedSink::default()),
      interrupt: Mutex::new(Arc::new(Interrupt::default())),
      audit: setup.audit,
      session: Mutex::new(None),
      told: Mutex::new(BTreeSet::new()),
      off: setup.off,
    }
  }

  /// Where hooks run (`Err`: why they cannot), and where they report.
  pub fn connect(
    &self,
    runner: Result<(Commands, Shell, bool), String>,
    events: SharedSink,
    interrupt: Arc<Interrupt>,
  ) {
    *self.runner.lock().expect("runner") = runner;
    *self.events.lock().expect("events") = events;
    *self.interrupt.lock().expect("interrupt") = interrupt;
  }

  /// The conversation's id, for the hooks' input.
  pub fn set_session(&self, id: Option<String>) {
    *self.session.lock().expect("session") = id;
  }

  pub fn is_empty(&self) -> bool {
    self.hooks.is_empty()
  }

  pub fn all(&self) -> &[Hook] {
    &self.hooks
  }

  /// Whether hooks of `event` exist (cheap; before building an input).
  pub fn wants(&self, event: Event) -> bool {
    self.off.is_none() && self.hooks.iter().any(|h| h.event == event)
  }

  fn events(&self) -> SharedSink {
    self.events.lock().expect("events").clone()
  }

  fn tell_once(&self, key: &str, kind: NoticeKind, text: String) {
    if self.told.lock().expect("told").insert(key.to_string()) {
      self.events().notice(kind, text);
    }
  }

  /// Why `h` does not run now, if it does not.
  fn blocked(&self, h: &Hook, confined: Option<bool>) -> Option<String> {
    if let Some(why) = &self.off {
      return Some(why.clone());
    }
    if h.origin == Origin::Project {
      if !self.state.approved(&h.fingerprint) {
        return Some("a project's hook, not approved (/hooks)".into());
      }
      if confined == Some(false) {
        return Some(
          "a project's hook, and commands are not sandboxed on this system"
            .into(),
        );
      }
    }
    None
  }

  /// The hooks for the protocol and `/hooks`.
  pub fn list(&self) -> p::HookList {
    let confined = match &*self.runner.lock().expect("runner") {
      Ok((_, _, c)) => Some(*c),
      Err(_) => None,
    };
    let unavailable = self
      .off
      .clone()
      .or_else(|| self.runner.lock().expect("runner").as_ref().err().cloned());
    p::HookList {
      hooks: self
        .hooks
        .iter()
        .map(|h| {
          let approved =
            h.origin == Origin::User || self.state.approved(&h.fingerprint);
          let state = match self.blocked(h, confined) {
            None if unavailable.is_some() => p::HookState::Off,
            None => p::HookState::Ready,
            Some(_) if !approved => p::HookState::NeedsApproval,
            Some(_) => p::HookState::Off,
          };
          p::HookInfo {
            name: h.name.clone(),
            event: h.event.name().to_string(),
            matcher: h.matcher.as_ref().map(|m| m.text.clone()),
            run: h.run.clone(),
            timeout_secs: h.timeout.as_secs(),
            fail_closed: h.fail_closed,
            origin: h.origin.name().to_string(),
            source: h.source.clone(),
            approved,
            state,
            approval: (h.origin == Origin::Project).then(|| h.approval_text()),
          }
        })
        .collect(),
      problems: self.problems.clone(),
      unavailable,
    }
  }

  /// Approves a project's hook by name (`all`: every one waiting).
  pub fn approve(&self, name: &str) -> Result<String> {
    let wanted: Vec<&Hook> = self
      .hooks
      .iter()
      .filter(|h| h.origin == Origin::Project)
      .filter(|h| name == "all" || h.name == name)
      .collect();
    if wanted.is_empty() {
      let known: Vec<&str> = self
        .hooks
        .iter()
        .filter(|h| h.origin == Origin::Project)
        .map(|h| h.name.as_str())
        .collect();
      if known.is_empty() {
        bail!("this project has no hooks of its own");
      }
      bail!("no project hook `{name}`; there are {}", known.join(", "));
    }
    for h in &wanted {
      self.state.approve(&h.fingerprint)?;
    }
    let names: Vec<&str> = wanted.iter().map(|h| h.name.as_str()).collect();
    Ok(format!(
      "approved {} for this project; {} from now on",
      names.join(", "),
      if names.len() == 1 {
        "it runs"
      } else {
        "they run"
      }
    ))
  }

  /// A line at the start about the project's hooks that wait.
  pub fn startup_note(&self) -> Option<String> {
    let waiting: Vec<&str> = self
      .hooks
      .iter()
      .filter(|h| {
        h.origin == Origin::Project && !self.state.approved(&h.fingerprint)
      })
      .map(|h| h.name.as_str())
      .collect();
    let mut notes = self.problems.clone();
    if !waiting.is_empty() && self.off.is_none() {
      notes.push(format!(
        "the project has {} hook{} that do{} not run until you approve {}: \
         {} (/hooks)",
        waiting.len(),
        if waiting.len() == 1 { "" } else { "s" },
        if waiting.len() == 1 { "es" } else { "" },
        if waiting.len() == 1 { "it" } else { "them" },
        waiting.join(", ")
      ));
    }
    (!notes.is_empty()).then(|| notes.join("; "))
  }

  /// Runs the hooks of `event` that fit `input`, in order (the user's
  /// first, then the project's), and stops at the first refusal.
  pub fn fire(&self, event: Event, input: &Input) -> Fired {
    let mut fired = Fired::default();
    if !self.wants(event) {
      return fired;
    }
    let chosen: Vec<&Hook> = self
      .hooks
      .iter()
      .filter(|h| h.event == event)
      .filter(|h| h.matcher.as_ref().is_none_or(|m| m.fits(&input.subject)))
      .collect();
    if chosen.is_empty() {
      return fired;
    }
    let runner = self.runner.lock().expect("runner").clone();
    let (commands, shell, confined) = match runner {
      Ok(r) => r,
      Err(why) => {
        self.tell_once(
          "no runner",
          NoticeKind::Warning,
          format!("hooks cannot run in this session: {why}"),
        );
        return fired;
      }
    };
    for h in chosen {
      if let Some(why) = self.blocked(h, Some(confined)) {
        self.tell_once(
          &format!("blocked {}", h.fingerprint),
          NoticeKind::Note,
          format!("hook `{}` did not run: {why}", h.name),
        );
        continue;
      }
      fired.ran += 1;
      let answer = self.run_one(h, input, &commands, shell);
      if let Some(ctx) = answer.context {
        fired.context.push((h.name.clone(), ctx));
      }
      if let Some(why) = answer.deny {
        fired.deny = Some((h.name.clone(), why));
        break;
      }
      if answer.error.is_some() && h.fail_closed && event.can_deny() {
        fired.deny = Some((
          h.name.clone(),
          format!(
            "the hook failed ({}), and it is set to refuse when it fails",
            answer.error.unwrap_or_default()
          ),
        ));
        break;
      }
    }
    fired
  }

  /// Runs one hook and reads its answer.
  fn run_one(
    &self,
    h: &Hook,
    input: &Input,
    commands: &Commands,
    shell: Shell,
  ) -> Answer {
    let events = self.events();
    let label = format!("hook {} · {}", h.name, h.event);
    let task = Task::start(&events, "hook", &label);
    let title = format!("hook `{}` ({})", h.name, h.event);
    let path = input
      .subject
      .path
      .as_ref()
      .map(|p| p.to_string_lossy().into_owned())
      .unwrap_or_default();
    let tool = input.subject.tool.clone().unwrap_or_default();
    let line = expand(
      &h.run,
      &[("path", &path), ("tool", &tool), ("event", h.event.name())],
      shell,
    );
    let mut payload = input.fields.clone();
    payload.insert("event".into(), json!(h.event.name()));
    payload.insert("hook".into(), json!(h.name));
    payload.insert("cwd".into(), json!(self.cwd.to_string_lossy()));
    if let Some(id) = &*self.session.lock().expect("session") {
      payload.insert("session_id".into(), json!(id));
    }
    let mut text = Value::Object(payload.clone()).to_string();
    // A call's arguments can be a whole file: what does not fit the
    // runner's limit for stdin is left out, with a note.
    if text.len() > crate::run::wire::MAX_INPUT - 1024 {
      payload.insert(
        "arguments".into(),
        json!({"left_out": "longer than a hook's input may be"}),
      );
      text = Value::Object(payload).to_string();
    }
    let payload = text;
    let started = Instant::now();
    let opts = StartOptions {
      timeout: Some(h.timeout),
      input: Some(payload),
      split: true,
      hidden: true,
      ..StartOptions::default()
    };
    let mut record = CommandRecord {
      command: line.clone(),
      cwd: ".".into(),
      ..CommandRecord::default()
    };
    let answer = match commands.start_with(&line, &self.cwd, ".", opts) {
      Err(e) => Answer {
        error: Some(format!("could not start: {e:#}")),
        ..Answer::default()
      },
      Ok(id) => {
        record.id = Some(id);
        let interrupted = self.wait(commands, id, h.timeout);
        if interrupted {
          let _ = commands.stop(id);
          commands.wait(id, Some(Duration::from_secs(4)));
        }
        let info = commands.info(id);
        commands.forget(id);
        match info.and_then(|i| i.finish.clone().map(|f| (i, f))) {
          None => Answer {
            error: Some("did not end".into()),
            ..Answer::default()
          },
          Some((info, f)) => {
            record.exit = f.code;
            record.ended = Some(f.describe());
            record.duration_ms = Some(f.duration.as_millis() as u64);
            if let Some(why) = &f.failed {
              Answer {
                error: Some(format!("could not start: {why}")),
                ..Answer::default()
              }
            } else if f.timed_out {
              Answer {
                error: Some(format!(
                  "timed out after {} s",
                  h.timeout.as_secs()
                )),
                ..Answer::default()
              }
            } else if interrupted || f.stopped {
              // Stopping the answer never lets the call through.
              Answer {
                deny: h
                  .event
                  .can_deny()
                  .then(|| "the user stopped the answer".to_string()),
                error: Some("stopped".into()),
                ..Answer::default()
              }
            } else {
              let stdout = info.stdout.clone().unwrap_or_default();
              interpret(h.event, f.code, &stdout, &info.output.text())
            }
          }
        }
      }
    };
    let secs = crate::run::seconds(started.elapsed());
    let (outcome, detail, audit_outcome, kind) = if let Some(why) = &answer.deny
    {
      (
        Outcome::Failed,
        format!("refused: {}", first_line(why)),
        audit::Outcome::Denied,
        "denied",
      )
    } else if let Some(e) = &answer.error {
      (
        Outcome::Failed,
        format!("failed: {e}"),
        audit::Outcome::Error,
        "failed",
      )
    } else {
      let mut d = format!("ok · {secs}");
      if answer.context.is_some() {
        d.push_str(" · added context");
      }
      if let Some(m) = &answer.message {
        d.push_str(&format!(" · {}", first_line(m)));
      }
      (Outcome::Done, d, audit::Outcome::Approved, "ok")
    };
    task.finish(outcome, Some(&title), Some(&detail));
    events.emit(ProtoEvent::HookFinished {
      name: h.name.clone(),
      event: h.event.name().to_string(),
      origin: h.origin.name().to_string(),
      outcome: kind.to_string(),
      reason: answer.deny.clone().or(answer.error.clone()),
      context: answer.context.is_some(),
      message: answer.message.clone(),
      exit_code: record.exit,
      duration_ms: started.elapsed().as_millis() as u64,
      tool: input.subject.tool.clone(),
    });
    if let Some(log) = &self.audit {
      let tool = format!("hook:{}", h.event);
      let paths = input.subject.target.iter().cloned().collect();
      let mut entry = audit::Entry::new(&tool, paths, audit_outcome);
      let why = answer.deny.clone().or(answer.error.clone());
      entry.detail = why.as_deref();
      entry.decision = Some(audit::Decision {
        decision: kind.to_string(),
        rule: Some(format!("hook {}", h.name)),
        source: format!("{} {}", h.origin.name(), h.source),
        answer: None,
      });
      entry.command = Some(record);
      if let Err(e) = log.record(&entry) {
        self.tell_once(
          "audit",
          NoticeKind::Warning,
          format!("cannot write the audit log: {e}"),
        );
      }
    }
    answer
  }

  /// Waits for hook `id`; true when the user interrupted.
  fn wait(&self, commands: &Commands, id: u64, limit: Duration) -> bool {
    let interrupt = Arc::clone(&self.interrupt.lock().expect("interrupt"));
    let limit = limit + Duration::from_secs(5);
    let deadline = Instant::now() + limit;
    let done = || commands.info(id).is_none_or(|i| i.finish.is_some());
    match tokio::runtime::Handle::try_current() {
      Ok(handle)
        if handle.runtime_flavor()
          == tokio::runtime::RuntimeFlavor::MultiThread =>
      {
        tokio::task::block_in_place(|| {
          handle.block_on(async {
            let watch = async {
              while !done() && Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(20)).await;
              }
            };
            tokio::select! {
              _ = watch => false,
              _ = interrupt.wait() => true,
            }
          })
        })
      }
      _ => {
        commands.wait(id, Some(limit));
        false
      }
    }
  }
}

fn first_line(s: &str) -> String {
  let line = s.lines().next().unwrap_or("").trim();
  if line.chars().count() > 120 {
    let cut: String = line.chars().take(119).collect();
    format!("{cut}…")
  } else {
    line.to_string()
  }
}

/// A tool's result, shortened for a hook's input.
pub fn result_for_input(result: &str) -> String {
  if result.len() <= RESULT_MAX {
    return result.to_string();
  }
  let mut end = RESULT_MAX;
  while !result.is_char_boundary(end) {
    end -= 1;
  }
  format!("{}…", &result[..end])
}

#[cfg(test)]
mod tests {
  use super::*;

  fn hook(event: &str, matcher: Option<&str>) -> Result<Hook> {
    Hook::from_config(
      &HookConfig {
        event: event.into(),
        matcher: matcher.map(String::from),
        run: "true".into(),
        ..HookConfig::default()
      },
      Origin::User,
      "c:1".into(),
      1,
    )
  }

  fn edit(rel: &str) -> Subject {
    Subject {
      tool: Some("edit_file".into()),
      class: Some(Class::Edit),
      target: Some(rel.into()),
      path: Some(PathBuf::from("/p").join(rel)),
    }
  }

  #[test]
  fn matchers_name_classes_tools_and_globs() {
    let m = |t: &str| Matcher::parse(t, Event::PostToolUse).unwrap();
    let rs = m("edit|write:**/*.rs");
    assert!(rs.fits(&edit("src/main.rs")));
    assert!(rs.fits(&edit("main.rs")));
    assert!(!rs.fits(&edit("README.md")));
    let write = Subject {
      tool: Some("write_file".into()),
      class: Some(Class::Write),
      ..edit("a.rs")
    };
    assert!(rs.fits(&write));
    let read = Subject {
      tool: Some("read_file".into()),
      class: Some(Class::Read),
      ..edit("a.rs")
    };
    assert!(!rs.fits(&read));
    // A folder glob covers what is inside.
    assert!(m("edit:src").fits(&edit("src/a/b.rs")));
    // Absolute globs match the absolute path.
    assert!(m("edit:/p/src/*.rs").fits(&edit("src/x.rs")));
    // Tool names and globs of them.
    assert!(m("edit_file").fits(&edit("x")));
    let mcp = Subject {
      tool: Some("mcp__github__create_issue".into()),
      class: Some(Class::Mcp),
      target: Some("github:create_issue".into()),
      path: None,
    };
    assert!(m("mcp__github__*").fits(&mcp));
    assert!(m("mcp:github:create_*").fits(&mcp));
    assert!(!m("mcp:github:delete_*").fits(&mcp));
    // Command lines: `*` spans spaces and slashes.
    let run = Subject {
      tool: Some("run_command".into()),
      class: Some(Class::Run),
      target: Some("git push origin main".into()),
      path: None,
    };
    assert!(m("run:git push*").fits(&run));
    assert!(!m("run:cargo*").fits(&run));
    assert!(m("*").fits(&run));
    // Mistakes are named.
    for bad in ["", "wirte", "edit:", "edit:../x", "|edit"] {
      assert!(Matcher::parse(bad, Event::PreToolUse).is_err(), "{bad}");
    }
    assert!(Matcher::parse("x", Event::Stop).is_err());
    assert!(Matcher::parse("docs-*", Event::HelperStart).is_ok());
  }

  #[test]
  fn definitions_are_checked_and_fingerprinted() {
    let a = hook("PostToolUse", Some("edit")).unwrap();
    let b = hook("posttooluse", Some("edit")).unwrap();
    assert_eq!(a.event, Event::PostToolUse);
    assert_eq!(a.fingerprint, b.fingerprint);
    assert_eq!(a.name, "PostToolUse-1");
    let c = hook("PostToolUse", Some("write")).unwrap();
    assert_ne!(a.fingerprint, c.fingerprint);
    assert!(hook("AfterEdit", None).is_err());
    let text = "[[hooks]]\nevent = \"Stop\"\nrun = \"x\"\n\n[[hooks]]\n\
                event = \"Stop\"\nrun = \"y\"\ntimeout = 0\n";
    let e = parse_list(text, Path::new("/c.toml"), Origin::User)
      .unwrap_err()
      .to_string();
    assert!(e.contains("/c.toml, line 5"), "{e}");
    assert!(e.contains("timeout"), "{e}");
    let text = "[[hooks]]\nevent = \"Stop\"\nrun = \"x\"\nwhat = 1\n";
    let e = parse_list(text, Path::new("/c.toml"), Origin::User)
      .unwrap_err()
      .to_string();
    assert!(e.contains("what"), "{e}");
  }

  #[test]
  fn answers_are_read_from_exit_codes_and_json() {
    use Event::*;
    let a = interpret(PreToolUse, Some(2), "", "no edits on Fridays\n");
    assert_eq!(a.deny.as_deref(), Some("no edits on Fridays"));
    let a = interpret(
      PreToolUse,
      Some(0),
      r#"{"decision":"deny","reason":"lock file"}"#,
      "",
    );
    assert_eq!(a.deny.as_deref(), Some("lock file"));
    // Claude Code's shape.
    let a = interpret(
      PreToolUse,
      Some(0),
      r#"{"hookSpecificOutput":{"permissionDecision":"deny",
          "permissionDecisionReason":"nope"}}"#,
      "",
    );
    assert_eq!(a.deny.as_deref(), Some("nope"));
    // Allow changes nothing.
    let a = interpret(PreToolUse, Some(0), r#"{"decision":"allow"}"#, "");
    assert_eq!(a, Answer::default());
    // Plain stdout is context only where context is expected.
    let a = interpret(UserPromptSubmit, Some(0), "branch: main\n", "");
    assert_eq!(a.context.as_deref(), Some("branch: main"));
    let a = interpret(PreToolUse, Some(0), "chatter", "");
    assert_eq!(a.context, None);
    let a = interpret(
      SessionStart,
      Some(0),
      r#"{"additionalContext":"ticket 42"}"#,
      "",
    );
    assert_eq!(a.context.as_deref(), Some("ticket 42"));
    // PostToolUse: exit 2 is a note for the model.
    let a = interpret(PostToolUse, Some(2), "", "rustfmt: bad syntax");
    assert_eq!(a.deny, None);
    assert_eq!(a.context.as_deref(), Some("rustfmt: bad syntax"));
    // A deny where nothing can be refused is no refusal.
    let a = interpret(Stop, Some(0), r#"{"decision":"deny"}"#, "");
    assert_eq!(a.deny, None);
    let a = interpret(PreToolUse, Some(1), "", "boom\nmore");
    assert_eq!(a.error.as_deref(), Some("exit 1: boom"));
    assert_eq!(a.deny, None);
    let a = interpret(PreToolUse, Some(0), "{oops", "");
    assert!(a.error.is_some());
  }

  #[test]
  fn placeholders_are_quoted_for_the_shell() {
    let sh = Shell::Bash;
    assert_eq!(
      expand("rustfmt {path}", &[("path", "/p/a b.rs")], sh),
      "rustfmt '/p/a b.rs'"
    );
    assert_eq!(
      expand("x {path}", &[("path", "/p/it's.rs")], sh),
      "x '/p/it'\\''s.rs'"
    );
    assert_eq!(
      expand("x {path} {{literal}} {other}", &[("path", "/p/a.rs")], sh),
      "x /p/a.rs {literal} {other}"
    );
    assert_eq!(
      expand("x {path}", &[("path", "a'b")], Shell::PowerShell),
      "x 'a''b'"
    );
    assert_eq!(expand("x {path}", &[("path", "")], sh), "x ''");
  }

  #[test]
  fn project_hooks_need_their_exact_definition_approved() {
    let tmp = tempfile::tempdir().unwrap();
    let st = State::new(Some(tmp.path()), Path::new("/p/a"));
    let other = State::new(Some(tmp.path()), Path::new("/p/b"));
    assert!(!st.approved("f1"));
    st.approve("f1").unwrap();
    assert!(st.approved("f1"));
    assert!(!st.approved("f2"));
    assert!(!other.approved("f1"));
  }
}
