//! Reminders: facts of kind `reminder` ("remember to do X"), surfaced by
//! themselves until they are marked done.
//!
//! Every open reminder is listed first in the memory index at the start
//! of a session. Its trigger also brings it up during the session, once,
//! as a short note for the model next to the result of the tool call
//! that set it off:
//!
//! | trigger | comes up |
//! |---------|----------|
//! | `session` | at the start of the next session (the index) |
//! | `path:<file, folder or glob>` | when a matching file is read or changed |
//! | `merge` | before a helper's work is merged |
//! | `date:YYYY-MM-DD` | on the first tool call on or after that day |
//!
//! The model marks one done with `remember` (`done: true`); the user in
//! `/memory` or through `memory/update`.

use std::collections::HashSet;
use std::sync::Mutex;

use anyhow::Result;

use super::engine::{Fact, Memory};
use super::store::FactId;
use super::types::Trigger;

/// Something that happened in a session that may bring reminders up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Event<'a> {
  /// A file was read or changed; the path relative to the project.
  Path(&'a str),
  /// Work is about to be merged.
  Merge,
  /// Any other tool call (dates are checked then).
  Tick,
}

/// Whether `path` (relative, `/`-separated) is the trigger's file, lies
/// below its folder, or matches its glob.
pub fn path_matches(pattern: &str, path: &str) -> bool {
  let pattern = pattern.trim_start_matches("./").trim_end_matches('/');
  let path = path.trim_start_matches("./");
  if pattern.is_empty() {
    return false;
  }
  if path == pattern || path.starts_with(&format!("{pattern}/")) {
    return true;
  }
  if path.ends_with(&format!("/{pattern}")) {
    return true;
  }
  if pattern.contains(['*', '?', '[']) {
    return globset::Glob::new(pattern)
      .map(|g| g.compile_matcher().is_match(path))
      .unwrap_or(false);
  }
  false
}

/// Whether `trigger` fires on `event` at `now`.
pub fn fires(trigger: &Trigger, event: Event<'_>, now: i64) -> bool {
  match (trigger, event) {
    (Trigger::Path(p), Event::Path(path)) => path_matches(p, path),
    (Trigger::Merge, Event::Merge) => true,
    (Trigger::Date(ts), _) => now >= *ts,
    _ => false,
  }
}

/// The reminders that came up in a session already.
#[derive(Debug, Default)]
pub struct Fired(Mutex<HashSet<FactId>>);

impl Fired {
  /// Records `id`; false if it came up before.
  fn first(&self, id: FactId) -> bool {
    self.0.lock().unwrap_or_else(|e| e.into_inner()).insert(id)
  }
}

/// The open reminders `event` brings up, each once per session.
pub fn due(
  memory: &Memory,
  event: Event<'_>,
  fired: &Fired,
) -> Result<Vec<Fact>> {
  let now = memory.now();
  let mut out = Vec::new();
  for f in memory.open_reminders()? {
    let Some(t) = f.reminder.as_ref().and_then(|r| r.trigger.as_ref()) else {
      continue;
    };
    if fires(t, event, now) && fired.first(f.id) {
      out.push(f);
    }
  }
  Ok(out)
}

/// The note for the model about reminders that came up.
pub fn note(facts: &[Fact]) -> Option<String> {
  if facts.is_empty() {
    return None;
  }
  let mut text = String::from(
    "[memory] Reminder (from earlier; act on it if it applies, then mark it \
     done with remember, done: true):",
  );
  for f in facts {
    let when = f
      .reminder
      .as_ref()
      .and_then(|r| r.trigger.as_ref())
      .map(|t| t.describe())
      .unwrap_or_default();
    text.push_str(&format!("\n- [{}] ({when}) — {}", f.name, f.description));
    if !f.body.is_empty() {
      let body: String = f.body.chars().take(300).collect();
      text.push_str(&format!("\n  {}", body.replace('\n', "\n  ")));
    }
  }
  Some(text)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn paths_match_files_folders_and_globs() {
    assert!(path_matches("src/agent.rs", "src/agent.rs"));
    assert!(path_matches("./src/", "src/memory/engine.rs"));
    assert!(path_matches("src", "src/x.rs"));
    assert!(path_matches("agent.rs", "crates/core/agent.rs"));
    assert!(path_matches("src/**/*.rs", "src/memory/engine.rs"));
    assert!(path_matches("*.md", "README.md"));
    assert!(!path_matches("src/agent.rs", "src/agent.rs.bak"));
    assert!(!path_matches("src", "srcs/x.rs"));
    assert!(!path_matches("*.md", "src/x.rs"));
  }

  #[test]
  fn triggers_fire_on_their_events() {
    let day = 1_800_000_000;
    let date = Trigger::Date(day);
    assert!(!fires(&date, Event::Tick, day - 1));
    assert!(fires(&date, Event::Tick, day));
    assert!(fires(&date, Event::Path("x"), day + 5));
    assert!(fires(&Trigger::Merge, Event::Merge, 0));
    assert!(!fires(&Trigger::Merge, Event::Tick, 0));
    let path = Trigger::Path("docs/".into());
    assert!(fires(&path, Event::Path("docs/memory.md"), 0));
    assert!(!fires(&path, Event::Merge, 0));
    assert!(!fires(&Trigger::Session, Event::Tick, 0));
  }
}
