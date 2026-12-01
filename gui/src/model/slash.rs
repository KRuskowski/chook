//! Slash commands in the composer: the list above it while a `/name` is
//! typed, and what Enter does with a line that starts with a slash. The
//! built-in commands come from the catalogue the terminal chat uses
//! (`chook_protocol::commands`); the app runs those it has a view for
//! and never sends a command to the model as a message.

use chook_protocol::NoticeKind;
use chook_protocol::commands as catalogue;

use super::Model;

/// The built-in commands the app runs, and the app's action for each.
/// The rest of the catalogue works in the terminal chat; the app says
/// so instead of sending them.
pub const APP_COMMANDS: &[(&str, &str)] = &[
  ("/model", "models"),
  ("/effort", "effort"),
  ("/mode", "mode"),
  ("/context", "context"),
  ("/usage", "usage"),
  ("/clear", "new"),
  ("/resume", "sessions"),
  ("/sessions", "sessions"),
  ("/memory", "memory"),
  ("/board", "board"),
  ("/instructions", "instructions"),
  ("/documents", "documents"),
  ("/folders", "folders"),
  ("/workspaces", "workspaces"),
  ("/help", "help"),
  ("/version", "about"),
];

/// The app's action for the built-in command `name` (or an alias).
pub fn app_action(name: &str) -> Option<&'static str> {
  let c = catalogue::find(name)?;
  APP_COMMANDS.iter().find(|a| a.0 == c.name).map(|a| a.1)
}

/// A row of the list above the composer.
#[derive(Debug, Clone, PartialEq)]
pub struct SlashItem {
  /// Without the slash: `model`, `review`.
  pub name: String,
  /// The arguments: `[name] [effort]`, a custom command's hint.
  pub hint: String,
  pub about: String,
  /// `built-in`, `yours`, `project`, ...
  pub origin: &'static str,
  /// The app's action, for a built-in command.
  pub action: Option<&'static str>,
}

/// What Enter does with the composer's text.
#[derive(Debug, Clone, PartialEq)]
pub enum Slash {
  /// Send this text (a message, or a custom command).
  Send(String),
  /// A built-in command the app runs: its action.
  App(&'static str),
  /// Not sent: the notice says why. The text stays in the composer.
  Refuse(String),
}

impl Model {
  /// The commands that fit the `/name` being typed in the composer: the
  /// built-in ones the app runs, then the custom ones, best first. None
  /// once a space follows the name, and none for `//`.
  pub fn slash_matches(&self, composer: &str) -> Vec<SlashItem> {
    let Some(typed) = composer.strip_prefix('/') else {
      return Vec::new();
    };
    if typed.starts_with('/') || typed.contains(char::is_whitespace) {
      return Vec::new();
    }
    let mut found: Vec<(u8, usize, SlashItem)> = catalogue::ranked(typed)
      .into_iter()
      .enumerate()
      .filter_map(|(i, (score, c))| {
        let action = app_action(c.name)?;
        let item = SlashItem {
          name: c.name.trim_start_matches('/').to_string(),
          hint: c.args.to_string(),
          about: c.about.to_string(),
          origin: "built-in",
          action: Some(action),
        };
        Some((score, i, item))
      })
      .collect();
    for (i, c) in self.custom.iter().enumerate() {
      let about = c.description.clone().unwrap_or_default();
      let Some(score) = catalogue::score(typed, &c.name, &about) else {
        continue;
      };
      let origin = match c.origin.as_str() {
        "user" => "yours",
        "claude-user" => "yours (Claude Code)",
        "claude-project" => "project (Claude Code)",
        _ => "project",
      };
      let item = SlashItem {
        name: c.name.clone(),
        hint: c.argument_hint.clone().unwrap_or_default(),
        about,
        origin,
        action: None,
      };
      found.push((score, 1000 + i, item));
    }
    found.sort_by_key(|(score, i, _)| (*score, *i));
    found.into_iter().map(|(_, _, item)| item).collect()
  }

  /// What Enter does with `text`: a message or custom command is sent
  /// (`//text` as `/text`, a leading space as it is), a built-in command
  /// the app has a view for runs, and any other slash command is not
  /// sent: a mistyped or unknown command never reaches the model as a
  /// message.
  pub fn slash(&mut self, text: &str) -> Slash {
    let line = text.trim_end();
    if !line.starts_with('/') {
      return Slash::Send(text.to_string());
    }
    if let Some(rest) = line.strip_prefix("//") {
      return Slash::Send(format!("/{rest}"));
    }
    let name = line.split_whitespace().next().unwrap_or(line);
    if self.custom_call(line).is_some() {
      return Slash::Send(text.to_string());
    }
    if let Some(c) = catalogue::find(name) {
      return match app_action(c.name) {
        Some(action) => Slash::App(action),
        None => Slash::Refuse(format!(
          "{} works in the terminal chat (chook), not in the app yet. To \
           send it to the model as a message, write // or a space first.",
          c.name
        )),
      };
    }
    if !self.custom_loaded {
      self.want_custom();
      return Slash::Refuse(format!(
        "looking up the custom commands for {name}: press Enter again in \
         a moment"
      ));
    }
    Slash::Refuse(catalogue::unknown(name))
  }

  /// A refused line: the notice, once.
  pub(super) fn refuse(&mut self, why: String) {
    self.notice(NoticeKind::Warning, why);
  }

  /// `/usage`: what this conversation and the key cost, as a note.
  pub fn usage_note(&mut self) {
    let s = self.status.as_ref();
    let mut parts = Vec::new();
    if let Some(cost) = s.and_then(|s| s.session_cost) {
      parts.push(format!("this conversation: {}", dollars(cost)));
    }
    if let Some(spend) = s.and_then(|s| s.budget.spend) {
      let max = s.and_then(|s| s.budget.max);
      parts.push(match max {
        Some(max) => format!("the key: {} of {}", dollars(spend), dollars(max)),
        None => format!("the key: {} spent", dollars(spend)),
      });
    }
    let text = if parts.is_empty() {
      "the provider tells no costs for this key".to_string()
    } else {
      parts.join(" · ")
    };
    self.notice(NoticeKind::Note, text);
  }
}

fn dollars(v: f64) -> String {
  if v >= 1.0 {
    format!("${v:.2}")
  } else {
    format!("${v:.4}")
  }
}
