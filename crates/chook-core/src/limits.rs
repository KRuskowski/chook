//! How long one question may keep the tools busy (see docs/agent.md,
//! "Limits and loops").
//!
//! A question may take many rounds of tool calls: a broad look through a
//! project reads dozens of files. A fixed small cap stops such honest
//! work, so the limits here are points where chook asks the user whether
//! to go on ([`Limits::max_rounds`], [`Limits::max_turn_cost`]); scripts
//! stop there and helpers stop with a summary. What really guards against
//! a model that goes in circles is [`LoopGuard`]: the same call with the
//! same arguments again and again, with no change to the files in
//! between, gets the model a nudge first, and the question to the user if
//! it goes on.

use std::collections::VecDeque;

use serde_json::Value;

/// Rounds of tool calls for one question before chook asks whether to go
/// on, unless `[agent] max_rounds` says otherwise.
pub const DEFAULT_MAX_ROUNDS: usize = 200;
/// The largest `[agent] max_rounds` accepted (0 means no limit).
pub const MAX_ROUNDS_SETTING: usize = 100_000;

/// Calls looked back on for a repeat.
const WINDOW: usize = 10;
/// The same call this often in the window is a loop.
const REPEATS: usize = 3;

/// Tools whose repeats are expected: waiting for helpers and looking at a
/// command that runs in the background.
const POLLING: &[&str] = &["wait_agents", "agent_status", "command_output"];

/// The limits of one question.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Limits {
  /// Rounds of tool calls before chook asks; `None`: no limit.
  pub max_rounds: Option<usize>,
  /// Dollars a question may cost before chook asks; `None`: no limit.
  pub max_turn_cost: Option<f64>,
}

impl Default for Limits {
  fn default() -> Limits {
    Limits {
      max_rounds: Some(DEFAULT_MAX_ROUNDS),
      max_turn_cost: None,
    }
  }
}

impl Limits {
  /// The limits a user config sets.
  pub fn from_config(agent: Option<&crate::config::AgentConfig>) -> Limits {
    let mut limits = Limits::default();
    if let Some(a) = agent {
      if let Some(n) = a.max_rounds {
        limits.max_rounds = (n > 0).then_some(n);
      }
      if let Some(c) = a.max_turn_cost {
        limits.max_turn_cost = (c > 0.0).then_some(c);
      }
    }
    limits
  }

  /// Applies a project's `[agent]`, which may only lower the limits.
  /// Returns what was ignored, as `key = value`.
  pub fn lower(
    &mut self,
    max_rounds: Option<usize>,
    max_turn_cost: Option<f64>,
  ) -> Vec<String> {
    let mut ignored = Vec::new();
    if let Some(n) = max_rounds {
      match (n, self.max_rounds) {
        (0, None) => {}
        (0, Some(_)) => ignored.push("agent.max_rounds = 0".to_string()),
        (n, Some(now)) if n > now => {
          ignored.push(format!("agent.max_rounds = {n}"))
        }
        (n, _) => self.max_rounds = Some(n),
      }
    }
    if let Some(c) = max_turn_cost {
      match (c, self.max_turn_cost) {
        (c, None) if c <= 0.0 => {}
        (c, Some(_)) if c <= 0.0 => {
          ignored.push("agent.max_turn_cost = 0".to_string())
        }
        (c, Some(now)) if c > now => {
          ignored.push(format!("agent.max_turn_cost = {c}"))
        }
        (c, _) => self.max_turn_cost = Some(c),
      }
    }
    ignored
  }

  /// For `chook --permissions` and the status: `200 rounds, $2.00 per
  /// question`.
  pub fn describe(&self) -> String {
    let rounds = match self.max_rounds {
      Some(n) => format!("asks after {n} rounds of tool calls"),
      None => "no limit of rounds".to_string(),
    };
    match self.max_turn_cost {
      Some(c) => format!("{rounds} and at ${c:.2} per question"),
      None => rounds,
    }
  }
}

/// A call made again and again (see [`LoopGuard::record`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Repeat {
  /// The call, e.g. `read_file {"path":"a.txt"}`.
  pub call: String,
  /// How often it was made since the last change to the files.
  pub times: usize,
  /// It gave the same result every time.
  pub same_result: bool,
  /// It takes turns with this other call (A, B, A, B).
  pub with: Option<String>,
}

impl Repeat {
  /// What the model is told, after the call's result.
  pub fn nudge(&self) -> String {
    let what = match &self.with {
      Some(other) => format!(
        "You are alternating between the same two calls ({} and {other}) \
         without changing anything in between",
        self.call
      ),
      None => format!(
        "You already made this exact call {} times since the files last \
         changed ({})",
        self.times - 1,
        self.call
      ),
    };
    let result = if self.same_result {
      "; the result was the same each time"
    } else {
      ""
    };
    format!(
      "[chook: {what}{result}. Doing it again will not tell you anything \
       new. Change your approach, or stop and answer with what you have \
       found so far.]"
    )
  }

  /// For the user, e.g. `read_file {"path":"a.txt"} 3 times`.
  pub fn describe(&self) -> String {
    match &self.with {
      Some(other) => format!("{} and {other} over and over", self.call),
      None => format!("{} {} times", self.call, self.times),
    }
  }
}

#[derive(Debug, Clone)]
struct Seen {
  name: String,
  args: Value,
  /// The arguments as given, for a call whose arguments are not JSON.
  raw: String,
  result: u64,
}

impl Seen {
  fn same(&self, other: &Seen) -> bool {
    self.name == other.name
      && if self.args.is_null() && other.args.is_null() {
        self.raw == other.raw
      } else {
        self.args == other.args
      }
  }

  fn title(&self) -> String {
    let args = if self.args.is_null() {
      self.raw.clone()
    } else {
      self.args.to_string()
    };
    let args: String = if args.chars().count() > 120 {
      args.chars().take(117).chain("...".chars()).collect()
    } else {
      args
    };
    format!("{} {args}", self.name)
  }
}

/// Watches a question's tool calls for loops: the same call with the same
/// arguments [`REPEATS`] times within the last [`WINDOW`] calls, or two
/// calls taking turns (A, B, A, B), with no change to the files in
/// between. A successful change to a file starts over; so does a command
/// (it may change files), except that the same command again and again
/// still counts.
#[derive(Debug, Default)]
pub struct LoopGuard {
  recent: VecDeque<Seen>,
  /// The model was told about a loop already.
  nudged: bool,
}

impl LoopGuard {
  /// Records a call with its result, in the order the calls were made.
  /// `changed`: the call changed files (a successful edit, say). Returns
  /// the repeat when this call makes one.
  pub fn record(
    &mut self,
    name: &str,
    arguments: &str,
    result: &str,
    changed: bool,
  ) -> Option<Repeat> {
    if changed {
      self.recent.clear();
      self.nudged = false;
      return None;
    }
    if POLLING.contains(&name) {
      return None;
    }
    let seen = Seen {
      name: name.to_string(),
      args: serde_json::from_str(arguments).unwrap_or(Value::Null),
      raw: arguments.trim().to_string(),
      result: hash(result),
    };
    // A command may change files: only the same command again counts.
    if name == "run_command" {
      self.recent.retain(|s| s.same(&seen));
    }
    let earlier: Vec<&Seen> =
      self.recent.iter().filter(|s| s.same(&seen)).collect();
    let times = earlier.len() + 1;
    let same_result = earlier.iter().all(|s| s.result == seen.result);
    self.recent.push_back(seen.clone());
    while self.recent.len() > WINDOW {
      self.recent.pop_front();
    }
    if times >= REPEATS {
      return Some(Repeat {
        call: seen.title(),
        times,
        same_result,
        with: None,
      });
    }
    // A, B, A, B.
    let n = self.recent.len();
    if n >= 4 {
      let (a1, b1, a2, b2) = (
        &self.recent[n - 4],
        &self.recent[n - 3],
        &self.recent[n - 2],
        &self.recent[n - 1],
      );
      if a1.same(a2) && b1.same(b2) && !a1.same(b1) {
        return Some(Repeat {
          call: b2.title(),
          times: 2,
          same_result: a1.result == a2.result && b1.result == b2.result,
          with: Some(a2.title()),
        });
      }
    }
    None
  }

  /// True once the model was told about a loop; the next one asks the
  /// user.
  pub fn nudged(&self) -> bool {
    self.nudged
  }

  pub fn set_nudged(&mut self) {
    self.nudged = true;
  }

  /// Starts over (the user said to go on).
  pub fn clear(&mut self) {
    self.recent.clear();
    self.nudged = false;
  }
}

fn hash(text: &str) -> u64 {
  use std::hash::{Hash, Hasher};
  let mut h = std::collections::hash_map::DefaultHasher::new();
  text.hash(&mut h);
  h.finish()
}

#[cfg(test)]
mod tests {
  use super::*;

  fn read(guard: &mut LoopGuard, path: &str) -> Option<Repeat> {
    let args = format!("{{\"path\": \"{path}\"}}");
    guard.record("read_file", &args, &format!("text of {path}"), false)
  }

  #[test]
  fn the_same_call_three_times_is_a_loop() {
    let mut g = LoopGuard::default();
    assert_eq!(read(&mut g, "a"), None);
    assert_eq!(read(&mut g, "b"), None);
    assert_eq!(read(&mut g, "a"), None);
    let r = read(&mut g, "a").expect("a loop");
    assert_eq!(r.times, 3);
    assert!(r.same_result);
    assert!(r.call.starts_with("read_file "), "{}", r.call);
    assert!(r.nudge().contains("2 times"), "{}", r.nudge());
    // Arguments in another order are the same call.
    let mut g = LoopGuard::default();
    for _ in 0..2 {
      g.record("search", r#"{"q": "x", "path": "src"}"#, "", false);
    }
    assert!(
      g.record("search", r#"{"path":"src","q":"x"}"#, "", false)
        .is_some()
    );
  }

  #[test]
  fn different_calls_are_no_loop() {
    let mut g = LoopGuard::default();
    // A broad look through a project: many files, each once or twice.
    for i in 0..113 {
      let path = format!("src/file{}.cpp", i / 2);
      assert_eq!(read(&mut g, &path), None, "{path}");
      let tasks = format!("{{\"tasks\": [{i}]}}");
      assert_eq!(g.record("update_tasks", &tasks, "ok", false), None);
    }
    // Polling the helpers is expected.
    for _ in 0..5 {
      assert_eq!(g.record("wait_agents", "{}", "still working", false), None);
    }
  }

  #[test]
  fn two_calls_taking_turns_are_a_loop() {
    let mut g = LoopGuard::default();
    assert_eq!(read(&mut g, "a"), None);
    assert_eq!(read(&mut g, "b"), None);
    assert_eq!(read(&mut g, "a"), None);
    let r = read(&mut g, "b").expect("a pair");
    assert!(r.with.is_some());
    assert!(r.nudge().contains("alternating"), "{}", r.nudge());
  }

  #[test]
  fn a_change_to_the_files_starts_over() {
    let mut g = LoopGuard::default();
    read(&mut g, "a");
    read(&mut g, "a");
    g.set_nudged();
    g.record("edit_file", r#"{"path": "a"}"#, "edited", true);
    assert!(!g.nudged());
    assert_eq!(read(&mut g, "a"), None);
    // The same failing edit is a loop: it changes nothing.
    let edit = r#"{"path": "a", "old": "x", "new": "y"}"#;
    g.record("edit_file", edit, "Error: not found", false);
    g.record("edit_file", edit, "Error: not found", false);
    assert!(
      g.record("edit_file", edit, "Error: not found", false)
        .is_some()
    );
  }

  #[test]
  fn commands_count_only_when_the_same_one_repeats() {
    let mut g = LoopGuard::default();
    let run = |g: &mut LoopGuard, c: &str| {
      let args = format!("{{\"command\": \"{c}\"}}");
      g.record("run_command", &args, "failed", false)
    };
    // Build, fix with a command, build again: work, not a loop.
    for i in 0..4 {
      assert_eq!(run(&mut g, "make"), None);
      assert_eq!(run(&mut g, &format!("sed -i s/{i}/x/ a.c")), None);
    }
    // The same command three times in a row is.
    run(&mut g, "make test");
    run(&mut g, "make test");
    assert!(run(&mut g, "make test").is_some());
  }

  #[test]
  fn limits_from_the_config_and_a_project_that_only_lowers() {
    use crate::config::AgentConfig;
    assert_eq!(Limits::default().max_rounds, Some(DEFAULT_MAX_ROUNDS));
    let user = |r, c| AgentConfig {
      enabled: None,
      max_rounds: r,
      max_turn_cost: c,
    };
    let l = Limits::from_config(Some(&user(Some(0), Some(0.0))));
    assert_eq!(l.max_rounds, None);
    assert_eq!(l.max_turn_cost, None);
    let mut l = Limits::from_config(Some(&user(Some(50), Some(1.0))));
    assert_eq!((l.max_rounds, l.max_turn_cost), (Some(50), Some(1.0)));
    let ignored = l.lower(Some(500), Some(5.0));
    assert_eq!((l.max_rounds, l.max_turn_cost), (Some(50), Some(1.0)));
    assert_eq!(ignored.len(), 2, "{ignored:?}");
    assert!(l.lower(Some(20), Some(0.5)).is_empty());
    assert_eq!((l.max_rounds, l.max_turn_cost), (Some(20), Some(0.5)));
    // 0 (no limit) is looser than any limit.
    assert_eq!(l.lower(Some(0), None), vec!["agent.max_rounds = 0"]);
    assert_eq!(l.max_rounds, Some(20));
    // Without a limit of the user's, a project may set one.
    let mut l = Limits::from_config(Some(&user(Some(0), None)));
    assert!(l.lower(Some(80), Some(3.0)).is_empty());
    assert_eq!((l.max_rounds, l.max_turn_cost), (Some(80), Some(3.0)));
  }
}
