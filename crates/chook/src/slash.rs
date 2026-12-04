//! The slash commands in the terminal chat: the list under the input box
//! while one is typed, and `/help`. The commands themselves, their help
//! and which of them run during a turn come from the catalogue the
//! desktop app uses too (`chook_protocol::commands`).

use chook_protocol::commands::{self as catalogue, Command, Group, Values};

use crate::effort::Effort;
use crate::permissions::Mode;
use crate::tui::menu::{Entry, Menu};

/// The keys of the input box, for `/help keys` and `/help all`.
pub const KEYS: &[(&str, &str)] = &[
  (
    "/",
    "at the start of the box: a list of the commands under it; type to \
     filter, Up and Down (or Ctrl+P and Ctrl+N) choose, Tab completes, \
     Enter runs, Esc closes. After a command's name the list shows its \
     arguments (models, modes, themes, helpers, ...)",
  ),
  (
    "Alt+Enter",
    "new line (also Shift+Enter where the terminal tells them apart, and \
     Ctrl+J); or start a block with \"\"\" and end it with \"\"\"",
  ),
  (
    "Tab",
    "complete the command or value chosen in the list; file paths after \
     @ and /attach",
  ),
  (
    "Left, Right",
    "in the /model list: the effort level of the highlighted model",
  ),
  (
    "Shift+Tab",
    "next mode: auto-edit, ask, plan, chat, yolo (shown in the status line)",
  ),
  (
    "Ctrl+G",
    "edit the input in your text editor ($VISUAL or $EDITOR)",
  ),
  (
    "@path, Tab",
    "attach a file to the message; Tab completes the path; Backspace in \
     the empty box removes the last attached file",
  ),
  ("Up, Ctrl+R", "earlier input; Ctrl+R searches it"),
  (
    "Alt+Down, Alt+Up",
    "select a helper in the panel under the status line (also Ctrl+Down \
     and Ctrl+Up); then Enter watches it, c cancels, m merges, d drops, r \
     renames, Esc goes back to the box",
  ),
  (
    "Alt+1 … Alt+9",
    "watch helper 1 to 9; Alt+0, Esc on an empty box or /main go back to \
     the main agent (in the full screen, Alt+1 … Alt+7 pick its tabs: \
     watch helpers from the Agents tab, Alt+2)",
  ),
  ("Ctrl+C", "clear the box, or stop an answer"),
  (
    "Enter while working",
    "queue the message: it goes to the model after its current step (or \
     starts the next turn); Up or Esc in the empty box takes the last one \
     back; Esc with nothing queued stops the answer",
  ),
  ("Ctrl+L", "clear the screen"),
  ("Ctrl+O", "the whole output of the last command (/output)"),
  ("Ctrl+D", "leave"),
  (
    "//text, \" /text\"",
    "send a message that starts with a slash: // sends one /, a space \
     first sends it as it is",
  ),
];

/// A custom command: name (without the slash), argument hint,
/// description.
pub type Custom = (String, String, String);

/// What the list needs from the chat. The closures are asked only for
/// the list being shown.
pub struct Sources<'a> {
  /// The provider's models: None while they are still coming.
  pub models: &'a dyn Fn() -> Option<Result<Vec<String>, String>>,
  /// The model, mode and theme in use.
  pub model: String,
  pub mode: String,
  pub theme: String,
  /// The saved conversations, newest first: id, title, details.
  pub sessions: &'a dyn Fn() -> Vec<(String, String, String)>,
  /// The helpers of the session: name, what they do.
  pub helpers: &'a dyn Fn() -> Vec<(String, String)>,
  /// The configured providers: name, what model they use.
  pub providers: &'a dyn Fn() -> Vec<(String, String)>,
  pub custom: Vec<Custom>,
}

/// Words of a command after which more has to follow.
const NEEDS_MORE: &[&str] =
  &["rm", "search", "keep", "forget", "approve", "--read-only"];

/// The list under the box for `text` (the whole box, the cursor at its
/// end); `busy` while the model works. None for a message, `//text`, a
/// text of several lines, and where nothing can be offered.
pub fn suggest(text: &str, busy: bool, src: &Sources) -> Option<Menu> {
  if !text.starts_with('/') || text.starts_with("//") || text.contains('\n') {
    return None;
  }
  match text.split_once(char::is_whitespace) {
    None => Some(names(text, busy, src)),
    Some((name, _)) => arguments(text, name, busy, src),
  }
}

/// The commands that fit the name being typed, and the custom ones.
fn names(text: &str, busy: bool, src: &Sources) -> Menu {
  let query = &text[1..];
  let mut ranked: Vec<(u8, usize, Entry)> = catalogue::ranked(query)
    .into_iter()
    .enumerate()
    .map(|(i, (score, c))| (score, i, command_entry(c, busy)))
    .collect();
  for (i, (name, hint, about)) in src.custom.iter().enumerate() {
    if let Some(score) = catalogue::score(query, name, about) {
      let entry = Entry {
        insert: if hint.is_empty() {
          format!("/{name}")
        } else {
          format!("/{name} ")
        },
        label: format!("/{name}"),
        args: hint.clone(),
        about: if about.is_empty() {
          "custom command".into()
        } else {
          about.clone()
        },
        after_turn: busy,
        runs: true,
        current: false,
      };
      ranked.push((score, 1000 + i, entry));
    }
  }
  ranked.sort_by_key(|(score, i, _)| (*score, *i));
  let exact =
    catalogue::find(text).is_some() || src.custom.iter().any(|c| c.0 == query);
  Menu {
    entries: ranked.into_iter().map(|(_, _, e)| e).collect(),
    names: true,
    exact,
    ..Menu::default()
  }
}

fn command_entry(c: &Command, busy: bool) -> Entry {
  Entry {
    insert: if c.args.is_empty() {
      c.name.to_string()
    } else {
      format!("{} ", c.name)
    },
    label: c.name.to_string(),
    args: c.args.to_string(),
    about: c.about.to_string(),
    after_turn: busy && !c.busy.runs_now(false),
    runs: !c.required(),
    current: false,
  }
}

/// A value of an argument: what is put in, the label, the dim column,
/// what it is, whether it is in use, and whether more has to follow it.
struct Value {
  insert: String,
  label: String,
  args: String,
  about: String,
  current: bool,
  more: bool,
}

impl Value {
  fn new(name: &str, about: &str) -> Value {
    Value {
      insert: name.to_string(),
      label: name.to_string(),
      args: String::new(),
      about: about.to_string(),
      current: false,
      more: NEEDS_MORE.contains(&name),
    }
  }
}

/// The values of the argument being typed after the command `name`.
fn arguments(
  text: &str,
  name: &str,
  busy: bool,
  src: &Sources,
) -> Option<Menu> {
  let command = catalogue::find(name)?;
  // The word being typed and the whole words before it.
  let start = text.rfind(char::is_whitespace).map_or(0, |i| i + 1);
  let typed = &text[start..];
  let before: Vec<&str> = text[name.len()..start].split_whitespace().collect();
  let mut menu = Menu {
    start,
    command: Some(command.name.trim_start_matches('/').to_string()),
    ..Menu::default()
  };
  let values = match (command.values, before.as_slice()) {
    (Values::Models, []) => match (src.models)() {
      None => {
        menu.note = Some("loading models…".into());
        menu.loading = true;
        return Some(menu);
      }
      Some(Err(e)) => {
        menu.note = Some(e);
        return Some(menu);
      }
      Some(Ok(names)) => model_values(&names, &src.model),
    },
    (Values::Models, [model]) => effort_values(model),
    (Values::Effort, []) => effort_values(&src.model),
    (Values::Modes, []) => Mode::ALL
      .iter()
      .map(|m| Value {
        current: m.name() == src.mode,
        ..Value::new(m.name(), m.about())
      })
      .collect(),
    (Values::Modes, [_]) => {
      vec![Value::new("--default", "for new sessions too")]
    }
    (Values::Themes, []) => crate::theme::choices()
      .into_iter()
      .map(|(n, about)| Value {
        current: n == src.theme,
        ..Value::new(&n, &about)
      })
      .collect(),
    (Values::Sessions, []) => session_values(src),
    (Values::Words(_), ["rm"]) if command.name == "/sessions" => {
      session_values(src)
    }
    (Values::Helpers, []) => {
      // `/answer NAME TEXT`, `/nick NAME NEW`: more follows the name.
      let more = command.args.split_whitespace().count() > 1;
      (src.helpers)()
        .into_iter()
        .map(|(n, about)| Value {
          more,
          ..Value::new(&n, &about)
        })
        .collect()
    }
    (Values::Providers, []) => (src.providers)()
      .into_iter()
      .map(|(n, about)| Value::new(&n, &about))
      .collect(),
    (Values::Words(words), []) => words
      .iter()
      .map(|(w, about)| Value::new(w, about))
      .collect(),
    (Values::Help, []) => help_values(src),
    _ => return None,
  };
  let mut ranked: Vec<(u8, usize, Value)> = values
    .into_iter()
    .enumerate()
    .filter_map(|(i, v)| {
      let by_label = catalogue::score(typed, &v.label, &v.about);
      let by_insert = catalogue::score(typed, &v.insert, "");
      let score = by_label.into_iter().chain(by_insert).min()?;
      Some((score, i, v))
    })
    .collect();
  ranked.sort_by_key(|(score, i, _)| (*score, *i));
  let after_turn = busy && !command.busy.runs_now(true);
  menu.exact = !typed.is_empty()
    && ranked.iter().any(|(_, _, v)| v.insert == typed && !v.more);
  menu.entries = ranked
    .into_iter()
    .map(|(_, _, v)| Entry {
      insert: if v.more {
        format!("{} ", v.insert)
      } else {
        v.insert
      },
      label: v.label,
      args: v.args,
      about: v.about,
      after_turn,
      runs: !v.more,
      current: v.current,
    })
    .collect();
  if menu.entries.is_empty() {
    return None;
  }
  // The one in use first in view: chosen, unless something is typed.
  if typed.is_empty()
    && let Some(i) = menu.entries.iter().position(|e| e.current)
  {
    menu.selected = i;
  }
  Some(menu)
}

fn model_values(names: &[String], current: &str) -> Vec<Value> {
  let mut names: Vec<&String> = names
    .iter()
    .filter(|n| !n.to_ascii_lowercase().contains("embed"))
    .collect();
  names.sort_by_key(|n| n.to_lowercase());
  names
    .into_iter()
    .map(|name| {
      let info = crate::models::info(name);
      let mut about = Vec::new();
      if let Some(p) = info.price {
        about.push(p.short());
      }
      if let Some(n) = info.context {
        about.push(format!("{} ctx", chook_core::context::short_count(n)));
      }
      if !info.levels.is_empty() {
        let levels: Vec<&str> = info.levels.iter().map(|l| l.name()).collect();
        about.push(format!("effort {}", levels.join(" ")));
      }
      Value {
        args: info.tier.map_or("–", |t| t.badge()).to_string(),
        current: name == current,
        ..Value::new(name, &about.join(" · "))
      }
    })
    .collect()
}

/// The effort levels `model` takes (all of them for a model chook does
/// not know).
fn effort_values(model: &str) -> Vec<Value> {
  let info = crate::models::info(model);
  let levels = if info.levels.is_empty() {
    Effort::ALL.to_vec()
  } else {
    info.levels.clone()
  };
  levels
    .into_iter()
    .map(|l| Value {
      args: l.meter(),
      ..Value::new(l.name(), "")
    })
    .collect()
}

fn session_values(src: &Sources) -> Vec<Value> {
  (src.sessions)()
    .into_iter()
    .map(|(id, title, details)| Value {
      insert: id.clone(),
      label: title,
      args: String::new(),
      about: details,
      current: false,
      more: false,
    })
    .collect()
}

/// The commands and topics `/help` explains.
fn help_values(src: &Sources) -> Vec<Value> {
  let mut out: Vec<Value> = catalogue::TOPICS
    .iter()
    .map(|t| Value::new(t.name, &format!("topic: {}", t.about)))
    .collect();
  out.push(Value::new("all", "every command with what it does"));
  for c in catalogue::COMMANDS.iter().filter(|c| !c.hidden) {
    out.push(Value::new(c.name.trim_start_matches('/'), c.about));
  }
  for (name, _, about) in &src.custom {
    out.push(Value::new(name, about));
  }
  out
}

// `/help`.

/// The lines `/help ARG` prints, each with the indent its wrapped rows
/// get; an error for a name that is neither a command nor a topic.
/// `paint` styles the names of commands and keys.
pub fn help(
  arg: Option<&str>,
  custom: &[Custom],
  paint: &dyn Fn(&str) -> String,
) -> Result<Vec<(String, usize)>, String> {
  let arg = arg.map(str::trim).filter(|a| !a.is_empty());
  match arg {
    None => Ok(overview(custom, paint)),
    Some("all") => Ok(everything(custom, paint)),
    Some(name) => one(name, custom, paint),
  }
}

/// A line of `width` columns: `text` padded with spaces.
fn padded(text: &str, width: usize) -> String {
  let w = crate::wrap::width(text);
  format!("{text}{}", " ".repeat(width.saturating_sub(w).max(1)))
}

/// `/help`: the commands by group, names only.
fn overview(
  custom: &[Custom],
  paint: &dyn Fn(&str) -> String,
) -> Vec<(String, usize)> {
  const W: usize = 16;
  let mut out = Vec::new();
  for g in Group::ALL {
    let names: Vec<String> = catalogue::COMMANDS
      .iter()
      .filter(|c| c.group == g && !c.hidden)
      .map(|c| paint(c.name))
      .collect();
    out.push((
      format!("  {}{}", padded(g.title(), W), names.join(" ")),
      W + 2,
    ));
  }
  if !custom.is_empty() {
    let names: Vec<String> =
      custom.iter().map(|c| paint(&format!("/{}", c.0))).collect();
    out.push((
      format!("  {}{}", padded("Custom", W), names.join(" ")),
      W + 2,
    ));
  }
  let topics: Vec<&str> = catalogue::TOPICS.iter().map(|t| t.name).collect();
  out.push((
    format!("  {}{}", padded("Topics", W), topics.join(" ")),
    W + 2,
  ));
  out.push((String::new(), 0));
  out.push((
    format!(
      "  {} for a command or topic · {} for every command with what it \
       does · / in the box lists them to choose from",
      paint("/help NAME"),
      paint("/help all"),
    ),
    2,
  ));
  out
}

/// `/help all`: every command with what it does, the custom ones, the
/// keys.
fn everything(
  custom: &[Custom],
  paint: &dyn Fn(&str) -> String,
) -> Vec<(String, usize)> {
  const W: usize = 20;
  let mut out = Vec::new();
  for c in catalogue::COMMANDS.iter().filter(|c| !c.hidden) {
    let usage = padded(&c.usage(), W);
    out.push((format!("  {}{}", paint(&usage), c.about), W + 2));
  }
  if !custom.is_empty() {
    out.push((String::new(), 0));
    out.push(("  Custom commands (Markdown files; see /skills):".into(), 2));
    for (name, hint, about) in custom {
      let usage = padded(format!("/{name} {hint}").trim_end(), W);
      out.push((format!("  {}{about}", paint(&usage)), W + 2));
    }
  }
  out.push((String::new(), 0));
  out.extend(keys(paint));
  out
}

fn keys(paint: &dyn Fn(&str) -> String) -> Vec<(String, usize)> {
  const W: usize = 20;
  KEYS
    .iter()
    .map(|(key, what)| (format!("  {}{what}", paint(&padded(key, W))), W + 2))
    .collect()
}

/// `/help NAME`: a command (or custom command), a topic, or both for
/// `commands`.
fn one(
  name: &str,
  custom: &[Custom],
  paint: &dyn Fn(&str) -> String,
) -> Result<Vec<(String, usize)>, String> {
  let mut out = Vec::new();
  let bare = name.trim_start_matches('/');
  if let Some(t) = catalogue::topic(bare).filter(|_| !name.starts_with('/')) {
    out.push((format!("{} · {}", paint(t.name), t.about), 2));
    out.push((String::new(), 0));
    if t.name == "keys" {
      out.extend(keys(paint));
    } else {
      for line in t.help.lines() {
        let hang = line.len() - line.trim_start().len();
        // A table row hangs under its text.
        let hang = if hang > 0 { hang + 16 } else { 0 };
        out.push((line.to_string(), hang));
      }
    }
  }
  if let Some(c) = catalogue::find(bare) {
    if !out.is_empty() {
      out.push((String::new(), 0));
    }
    out.extend(command_help(c, paint));
  } else if let Some((n, hint, about)) = custom.iter().find(|c| c.0 == bare) {
    let usage = format!("/{n} {hint}");
    out.push((paint(usage.trim_end()), 2));
    if !about.is_empty() {
      out.push((format!("  {about}"), 2));
    }
    out.push((
      "  A custom command: a Markdown file whose text becomes the \
       message (see /skills). While the model works, it waits for the end \
       of the turn."
        .into(),
      2,
    ));
  }
  if out.is_empty() {
    let close = catalogue::closest(bare);
    // Not a command or topic: words to look up in the documentation,
    // unless a single word looks like a mistyped command.
    let one_word = !name.trim().contains(char::is_whitespace);
    if (!one_word || close.is_empty())
      && let Some(lines) = search(name, paint)
    {
      return Ok(lines);
    }
    let hint = if close.is_empty() {
      String::new()
    } else {
      format!(" Did you mean {}?", close.join(" or "))
    };
    let topics: Vec<&str> = catalogue::TOPICS.iter().map(|t| t.name).collect();
    return Err(format!(
      "no command or topic {name}.{hint} /help lists the commands; the \
       topics are {}.",
      topics.join(", ")
    ));
  }
  Ok(out)
}

/// How many sections `/help QUESTION` shows, and how much of each.
const SEARCH_SECTIONS: usize = 3;
const SEARCH_BYTES: usize = 900;

/// `/help QUESTION` (and `chook help QUESTION`): the documentation's
/// best sections for it, each with its title, where to read on and the
/// start of its text, then where this computer keeps chook's files. By
/// words, offline, without the model; None when nothing matches.
pub fn search(
  question: &str,
  paint: &dyn Fn(&str) -> String,
) -> Option<Vec<(String, usize)>> {
  let help = chook_core::help::help();
  let found = help.search(question, None, SEARCH_SECTIONS, None);
  if found.is_empty() {
    return None;
  }
  let mut out = vec![(
    format!(
      "chook's documentation on {:?}, best first:",
      question.trim()
    ),
    0,
  )];
  for (i, f) in found.iter().enumerate() {
    out.push((String::new(), 0));
    out.push((
      format!("{} {}", paint(&format!("[{}]", i + 1)), f.section.title()),
      4,
    ));
    out.push((format!("    {}", f.section.reference()), 4));
    let text = chook_core::help::trimmed(&f.section.text, SEARCH_BYTES);
    for line in text.lines() {
      let lead = line.len() - line.trim_start().len();
      out.push((format!("    {line}"), 4 + lead));
    }
  }
  out.push((String::new(), 0));
  out.push((chook_core::help::install::paths_line(), 2));
  out.push((
    format!(
      "Ask the model about chook too: it looks things up with chook_help. \
       {} lists the commands.",
      paint("/help")
    ),
    0,
  ));
  Some(out)
}

fn command_help(
  c: &Command,
  paint: &dyn Fn(&str) -> String,
) -> Vec<(String, usize)> {
  let mut out = vec![(paint(&c.usage()), 2), (format!("  {}", c.about), 2)];
  let mut body = Vec::new();
  if !c.help.is_empty() {
    body.push((format!("  {}", c.help), 2));
  }
  let values = match c.values {
    Values::Words(words) => {
      let w = words.iter().map(|(w, _)| w.len()).max().unwrap_or(0) + 2;
      for (word, about) in words {
        body.push((format!("    {}{about}", paint(&padded(word, w))), 4 + w));
      }
      None
    }
    Values::Models => Some("the provider's models; Tab completes them"),
    Values::Effort => Some("low, medium, high, xhigh, max"),
    Values::Modes => Some("chat, plan, ask, auto-edit, yolo (/help modes)"),
    Values::Themes => Some("the built-in themes and those you installed"),
    Values::Sessions => Some("the saved conversations"),
    Values::Helpers => Some("the helpers' names (/helpers)"),
    Values::Providers => Some("the providers you set up (chook --providers)"),
    Values::Paths => Some("a file; Tab completes the path"),
    Values::Help => Some("a command or a topic"),
    Values::None => None,
  };
  if let Some(v) = values {
    body.push((format!("  Takes: {v}."), 4));
  }
  if !c.examples.is_empty() {
    body.push(("  Examples:".into(), 2));
    let w = c.examples.iter().map(|e| e.0.len()).max().unwrap_or(0) + 2;
    for (typed, what) in c.examples {
      body.push((format!("    {}{what}", paint(&padded(typed, w))), 4 + w));
    }
  }
  let mut when = format!("  {}.", capitalized(c.when()));
  if !c.aliases.is_empty() {
    when.push_str(&format!(" Also: {}.", c.aliases.join(", ")));
  }
  body.push((when, 2));
  if !c.see.is_empty() {
    body.push((format!("  See also: {}.", c.see), 2));
  }
  out.push((String::new(), 0));
  out.extend(body);
  out
}

fn capitalized(text: &str) -> String {
  let mut chars = text.chars();
  match chars.next() {
    Some(first) => first.to_uppercase().chain(chars).collect(),
    None => String::new(),
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn models() -> Option<Result<Vec<String>, String>> {
    Some(Ok(vec![
      "gemini-pro".into(),
      "claude-opus-5-5".into(),
      "text-embedding-3".into(),
    ]))
  }

  fn none<T>() -> Vec<T> {
    Vec::new()
  }

  fn sources() -> Sources<'static> {
    Sources {
      models: &models,
      model: "gemini-pro".into(),
      mode: "auto-edit".into(),
      theme: crate::theme::active_name(),
      sessions: &|| {
        vec![(
          "2026-11-30_10-00-00".into(),
          "Parser refactoring".into(),
          "2 hours ago".into(),
        )]
      },
      helpers: &|| vec![("api".into(), "running · reading src".into())],
      providers: &none,
      custom: vec![("review".into(), "FILE".into(), "Review a file".into())],
    }
  }

  fn labels(menu: &Menu) -> Vec<&str> {
    menu.entries.iter().map(|e| e.label.as_str()).collect()
  }

  #[test]
  fn the_list_of_commands_filters_and_ranks() {
    let src = sources();
    let m = suggest("/", false, &src).unwrap();
    assert!(m.names);
    let visible = catalogue::COMMANDS.iter().filter(|c| !c.hidden).count();
    assert_eq!(m.entries.len(), visible + 1, "with the custom command");
    let m = suggest("/mo", false, &src).unwrap();
    assert_eq!(labels(&m)[..3], ["/model", "/models", "/mode"]);
    let model = &m.entries[0];
    assert_eq!(model.insert, "/model ");
    assert_eq!(model.args, "[name] [effort]");
    assert!(model.runs, "/model runs without a name");
    assert!(!model.after_turn, "only while busy");
    let m = suggest("/re", false, &src).unwrap();
    assert!(labels(&m).contains(&"/review"), "{:?}", labels(&m));
    let review = m.entries.iter().find(|e| e.label == "/review").unwrap();
    assert_eq!(review.about, "Review a file");
    // Required arguments: Enter puts it in for them.
    let m = suggest("/ren", false, &src).unwrap();
    assert_eq!(m.entries[0].label, "/rename");
    assert!(!m.entries[0].runs);
    // A whole name is exact: Enter sends it as typed.
    assert!(suggest("/model", false, &src).unwrap().exact);
    assert!(suggest("/effort", false, &src).unwrap().exact);
    assert!(!suggest("/mod", false, &src).unwrap().exact);
    // Not for messages, `//` or several lines.
    assert!(suggest("hello", false, &src).is_none());
    assert!(suggest("//x", false, &src).is_none());
    assert!(suggest("/x\ny", false, &src).is_none());
  }

  #[test]
  fn while_busy_commands_that_wait_say_so() {
    let src = sources();
    let m = suggest("/mo", true, &src).unwrap();
    let get = |n: &str| m.entries.iter().find(|e| e.label == n).unwrap();
    assert!(get("/model").after_turn);
    // `/mode` without a name (its list) waits too.
    assert!(get("/mode").after_turn);
    let m = suggest("/he", true, &src).unwrap();
    assert_eq!(labels(&m)[..2], ["/helpers", "/help"]);
    assert!(!m.entries[0].after_turn && !m.entries[1].after_turn);
    // `/mode NAME` runs at once.
    let m = suggest("/mode ", true, &src).unwrap();
    assert!(m.entries.iter().all(|e| !e.after_turn));
    let m = suggest("/model ", true, &src).unwrap();
    assert!(m.entries.iter().all(|e| e.after_turn));
  }

  #[test]
  fn model_names_with_tier_then_their_effort_levels() {
    let src = sources();
    let m = suggest("/model ", false, &src).unwrap();
    assert!(!m.names);
    assert_eq!(m.start, "/model ".len());
    assert_eq!(labels(&m), ["claude-opus-5-5", "gemini-pro"], "no embed");
    assert_eq!(m.entries[1].args, "frontier");
    assert!(m.entries[1].current);
    assert_eq!(m.selected, 1, "the model in use is chosen");
    assert!(m.entries[1].about.contains("effort low medium high"));
    assert_eq!(m.command.as_deref(), Some("model"));
    let m = suggest("/model gem", false, &src).unwrap();
    assert_eq!(labels(&m), ["gemini-pro"]);
    assert_eq!(m.start, "/model ".len());
    let m = suggest("/model gemini-pro ", false, &src).unwrap();
    assert_eq!(labels(&m), ["low", "medium", "high"]);
    assert_eq!(m.start, "/model gemini-pro ".len());
    // Still loading: a note, and asked again.
    let loading = Sources {
      models: &|| None,
      ..sources()
    };
    let m = suggest("/model ", false, &loading).unwrap();
    assert!(m.loading);
    assert_eq!(m.note.as_deref(), Some("loading models…"));
  }

  #[test]
  fn modes_with_their_meaning_and_themes() {
    let src = sources();
    let m = suggest("/mode ", false, &src).unwrap();
    assert_eq!(labels(&m), ["chat", "plan", "ask", "auto-edit", "yolo"]);
    assert_eq!(m.entries[1].about, "read-only: list, read and search");
    assert!(m.entries[3].current);
    let m = suggest("/mode plan ", false, &src).unwrap();
    assert_eq!(labels(&m), ["--default"]);
    let m = suggest("/theme ", false, &src).unwrap();
    let names: Vec<String> =
      crate::theme::choices().into_iter().map(|c| c.0).collect();
    assert_eq!(labels(&m), names);
    assert!(m.entries.iter().any(|e| e.current));
  }

  #[test]
  fn sessions_helpers_words_and_help() {
    let src = sources();
    let m = suggest("/resume par", false, &src).unwrap();
    assert_eq!(labels(&m), ["Parser refactoring"]);
    assert_eq!(m.entries[0].insert, "2026-11-30_10-00-00");
    let m = suggest("/answer ", false, &src).unwrap();
    assert_eq!(m.entries[0].insert, "api ", "the text follows");
    assert!(!m.entries[0].runs);
    let m = suggest("/watch ", false, &src).unwrap();
    assert_eq!(m.entries[0].insert, "api");
    let m = suggest("/memory ", false, &src).unwrap();
    assert_eq!(labels(&m), ["search", "reminders"]);
    assert_eq!(m.entries[0].insert, "search ");
    let m = suggest("/help mo", false, &src).unwrap();
    assert_eq!(labels(&m)[..3], ["modes", "model", "models"]);
    // Free text and unknown commands: no list.
    assert!(suggest("/rename x", false, &src).is_none());
    assert!(suggest("/nope x", false, &src).is_none());
    assert!(suggest("/answer api ", false, &src).is_none());
  }

  fn plain(text: &str) -> String {
    text.to_string()
  }

  fn joined(lines: &[(String, usize)]) -> String {
    let rows: Vec<&str> = lines.iter().map(|l| l.0.as_str()).collect();
    rows.join("\n")
  }

  #[test]
  fn help_model_explains_the_command() {
    let text = joined(&help(Some("model"), &[], &plain).unwrap());
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "/model [name] [effort]");
    assert!(lines[1].contains("switch the model and its effort"));
    assert!(text.contains("←→ its effort"), "{text}");
    assert!(text.contains("Takes: the provider's models"));
    assert!(text.contains("/model gemini-pro high"), "an example");
    assert!(text.contains("waits for the end of the turn"));
    assert!(text.contains("See also: /models, /effort"));
    // With or without the slash; aliases too.
    let slashed = joined(&help(Some("/model"), &[], &plain).unwrap());
    assert_eq!(slashed, text);
    let quit = joined(&help(Some("quit"), &[], &plain).unwrap());
    assert!(quit.starts_with("/exit"), "{quit}");
  }

  #[test]
  fn help_overview_topics_and_unknown_names() {
    let custom = vec![("review".into(), "FILE".into(), "Review".into())];
    let text = joined(&help(None, &custom, &plain).unwrap());
    for g in Group::ALL {
      assert!(text.contains(g.title()), "{text}");
    }
    assert!(text.contains("Custom"));
    assert!(text.contains("/review"));
    assert!(text.contains("/help NAME"));
    assert!(!text.contains("/egg"));
    let keys = joined(&help(Some("keys"), &[], &plain).unwrap());
    assert!(keys.contains("Ctrl+N"), "{keys}");
    // Every mode's line of the catalogue matches the permission modes.
    let modes = joined(&help(Some("modes"), &[], &plain).unwrap());
    for m in Mode::ALL {
      assert!(modes.contains(m.about()), "{}: {modes}", m.name());
    }
    // `commands` is a topic and a command: both.
    let both = joined(&help(Some("commands"), &[], &plain).unwrap());
    assert!(both.contains("network_commands"));
    assert!(both.contains("/commands"));
    let review = joined(&help(Some("review"), &custom, &plain).unwrap());
    assert!(review.contains("/review FILE"));
    let err = help(Some("modle"), &[], &plain).unwrap_err();
    assert!(err.contains("Did you mean /mode"), "{err}");
    // Words that are no command or topic: the documentation's sections.
    let found = joined(
      &help(Some("how do I add a folder to the project"), &[], &plain).unwrap(),
    );
    assert!(
      found.contains("docs/projects.md#folders-for-one-session"),
      "{found}"
    );
    assert!(found.contains("This computer: config file"), "{found}");
    let yolo = joined(&help(Some("yolo"), &[], &plain).unwrap());
    assert!(yolo.contains("docs/permissions.md"), "{yolo}");
    // Nothing matches: the old answer.
    let none = help(Some("xylophone zebra"), &[], &plain).unwrap_err();
    assert!(none.starts_with("no command or topic"), "{none}");
    let all = joined(&help(Some("all"), &custom, &plain).unwrap());
    assert!(all.contains("/add-dir [--read-only] PATH"));
    assert!(all.contains("Ctrl+D"));
  }
}
