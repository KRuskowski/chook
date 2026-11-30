//! Short notes chook adds for the model where a tool would help but
//! models tend to forget it (see docs/memory.md and docs/subagents.md):
//!
//! - a question that states a lasting preference or corrects the model
//!   gets a note to save it with `remember`, when the memory may be
//!   written;
//! - a broad request (a change or review across many places) gets a note
//!   to plan it and hand its independent parts to named helpers, when the
//!   model orchestrates;
//! - a turn in which the model has made many calls itself (or calls in
//!   many rounds) without a helper gets one such note next to a tool
//!   result.
//!
//! The first two look at the words of the question (English and German)
//! and go after it as context; nothing is sent when they do not match,
//! so plain questions cost nothing. Each note says what to skip, so a
//! wrong match costs a few tokens, not a wrong call.

use super::Agent;
use crate::client::ToolCall;
use crate::helpers;
use crate::memory;

/// Calls of its own in one turn after which an orchestrating model that
/// started no helper is reminded of them, once per turn.
pub const DELEGATE_AFTER: usize = 12;
/// Rounds with calls of its own after which the same note comes, for
/// models that make one call per round.
pub const DELEGATE_ROUNDS: usize = 6;

/// What a question that states a preference or a correction gets.
pub const MEMORY_NOTE: &str = "[chook: memory] If the message above \
  states a preference or a correction that should still hold in later \
  conversations (how the user wants answers or code, a convention of \
  this project), save it now with remember (kind feedback or user; \
  region global when it is about the user everywhere, project when it \
  is about this project), then go on. Skip this for one-off \
  instructions.";

/// What a broad request gets when the model orchestrates.
pub const PLAN_NOTE: &str = "[chook: helpers] This looks like broad \
  work. If it splits into independent parts (different files or areas), \
  plan it with update_tasks and start a named helper for each part \
  (spawn_agent) after a quick look at the layout, then review their \
  results; do small or tightly coupled work yourself.";

/// Phrases that state a lasting wish or a correction, in lower case.
const PREFERENCE: &[&str] = &[
  "i prefer",
  "i'd prefer",
  "i would prefer",
  "i'd rather",
  "i would rather",
  "i don't like",
  "i do not like",
  "i dislike",
  "i hate it when",
  "please always",
  "please never",
  "please don't ever",
  "from now on",
  "going forward",
  "from here on",
  "in future",
  "in the future",
  "next time",
  "keep in mind",
  "remember that",
  "remember this",
  "make a note",
  "in this project we",
  "in this repo we",
  "we always",
  "we never",
  "our convention",
  "the convention here",
  "wrong place",
  "that's wrong",
  "that is wrong",
  "that's not what i",
  "not what i asked",
  "stop doing",
  "stop using",
  "every time you",
  "whenever you",
  // German.
  "ich bevorzuge",
  "ich möchte lieber",
  "ich hätte lieber",
  "mir ist lieber",
  "ich mag es nicht",
  "bitte immer",
  "bitte nie",
  "bitte keine",
  "ab jetzt",
  "ab sofort",
  "künftig",
  "in zukunft",
  "nächstes mal",
  "merk dir",
  "merke dir",
  "denk dran",
  "denke daran",
  "bei uns",
  "in diesem projekt",
  "das ist falsch",
  "falsche stelle",
  "hör auf",
  "jedes mal",
];

/// Words that make a statement a standing rule ("always use tabs"),
/// unless the sentence asks something.
const ALWAYS: &[&str] = &["always", "never", "immer", "nie", "niemals"];

/// Words that make a request broad: many places or the whole project.
const BROAD: &[&str] = &[
  "all ",
  "every ",
  "each ",
  "whole",
  "entire",
  "across",
  "everywhere",
  "throughout",
  "room for improvement",
  "codebase",
  "alle ",
  "jede",
  "überall",
  "ganze",
  "gesamte",
];

/// Words that ask for work (not only an answer): the start of a word,
/// or a phrase.
const WORK: &[&str] = &[
  "add",
  "fix",
  "change",
  "update",
  "refactor",
  "review",
  "improve",
  "improvement",
  "rename",
  "migrate",
  "implement",
  "write",
  "look at",
  "check",
  "clean",
  "füge",
  "ändere",
  "behebe",
  "verbesser",
  "überarbeite",
  "prüfe",
  "schau",
];

/// Lower case, with typographic apostrophes made plain.
fn normal(text: &str) -> String {
  text.to_lowercase().replace(['\u{2019}', '\u{2018}'], "'")
}

/// Whether `word` occurs in `text` as a whole word.
fn has_word(text: &str, word: &str) -> bool {
  text
    .split(|c: char| !c.is_alphanumeric() && c != '\'')
    .any(|w| w == word)
}

/// Whether a question states a lasting preference or corrects the
/// model: a phrase such as "I prefer" or "from now on", or a sentence
/// with "always" or "never" that is not a question.
pub fn states_preference(text: &str) -> bool {
  let text = normal(text);
  if PREFERENCE.iter().any(|p| text.contains(p)) {
    return true;
  }
  text
    .split_inclusive(['.', '!', '?', '\n', ';'])
    .filter(|s| !s.trim_end().ends_with('?'))
    .filter(|s| !s.contains("never mind"))
    .any(|s| ALWAYS.iter().any(|w| has_word(s, w)))
}

/// Whether a request is broad work: it names many places or the whole
/// project, and asks for a change or a review.
pub fn is_broad(text: &str) -> bool {
  let text = format!("{} ", normal(text));
  let words: Vec<&str> = text.split(|c: char| !c.is_alphanumeric()).collect();
  BROAD.iter().any(|w| text.contains(w))
    && WORK.iter().any(|w| {
      if w.contains(' ') {
        text.contains(w)
      } else {
        words.iter().any(|x| x.starts_with(w))
      }
    })
}

/// What a turn has done so far, for the note about helpers.
#[derive(Debug, Default)]
pub struct TurnCounts {
  /// Calls of the model's own work (files, commands, searches).
  pub own: usize,
  /// A helper was started or messaged in this turn.
  pub delegated: bool,
  /// The note was given in this turn.
  pub noted: bool,
  /// Rounds of tool calls in this turn, and those with calls of the
  /// model's own work.
  pub round: usize,
  pub own_rounds: usize,
  /// The last round counted in `own_rounds`.
  counted: usize,
}

impl TurnCounts {
  /// A new round of tool calls begins.
  pub fn begin_round(&mut self) {
    self.round += 1;
  }

  /// Counts a call; the number of the model's own calls when the note
  /// about helpers is due (`can_delegate`: the model orchestrates
  /// helpers that are available), once per turn.
  pub fn count(&mut self, tool: &str, can_delegate: bool) -> Option<usize> {
    if coordinates(tool) {
      self.delegated |= matches!(tool, "spawn_agent" | "message_agent");
      return None;
    }
    self.own += 1;
    if self.counted != self.round {
      self.counted = self.round;
      self.own_rounds += 1;
    }
    let due = self.own >= DELEGATE_AFTER || self.own_rounds >= DELEGATE_ROUNDS;
    if !can_delegate || self.delegated || self.noted || !due {
      return None;
    }
    self.noted = true;
    Some(self.own)
  }
}

/// The note about helpers after `own` calls of the model's own.
pub fn delegate_note(own: usize) -> String {
  format!(
    "[chook: helpers] You have made {own} calls yourself in this turn \
     without a helper. If the rest splits into independent parts \
     (different files or areas), hand them to named helpers now \
     (spawn_agent) and review their results; if it is one coupled change \
     or nearly done, go on."
  )
}

/// Whether a call is coordination rather than work of its own: helper,
/// team, task-list and memory calls.
fn coordinates(name: &str) -> bool {
  helpers::is_tool(name)
    || crate::tasks::is_tool(name)
    || memory::tools::is_memory_tool(name)
    || name.starts_with("board_")
}

/// The notes for a question: `remember` for a stated preference when
/// the memory may be written, helpers for broad work when the model can
/// delegate.
pub fn question_notes(
  question: &str,
  memory_writable: bool,
  can_delegate: bool,
) -> Option<String> {
  let mut notes = Vec::new();
  if memory_writable && states_preference(question) {
    notes.push(MEMORY_NOTE);
  }
  if can_delegate && is_broad(question) {
    notes.push(PLAN_NOTE);
  }
  (!notes.is_empty()).then(|| notes.join("\n\n"))
}

impl Agent {
  /// Whether the model orchestrates helpers it can start now.
  fn can_delegate(&self) -> bool {
    !helpers::is_helper() && self.helpers.is_ok() && self.orchestrating()
  }

  /// Starts a turn without a new question (a retry): the counts for the
  /// note about helpers start again.
  pub fn new_turn(&mut self) {
    self.turn = TurnCounts::default();
  }

  /// Starts a turn: the counts for the note about helpers start again,
  /// and the context chook adds after the question, if any. `custom`:
  /// the question is a custom command, whose text the user did not
  /// write now.
  pub fn begin_turn(&mut self, question: &str, custom: bool) -> Option<String> {
    self.new_turn();
    if custom || helpers::is_helper() {
      return None;
    }
    // A new project's memory may still be opening (see memory::session):
    // whether it can be written is known once it is open.
    if let Some(m) = self.memory_on() {
      m.wait_ready();
    }
    question_notes(question, self.memory_writable(), self.can_delegate())
  }

  /// Counts a call of the running turn: the note about helpers once the
  /// model has made [`DELEGATE_AFTER`] calls, or calls in
  /// [`DELEGATE_ROUNDS`] rounds, itself without one.
  pub(super) fn delegation_note(&mut self, call: &ToolCall) -> Option<String> {
    let can = self.can_delegate();
    self.turn.count(&call.name, can).map(delegate_note)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn preferences_and_corrections_are_recognised() {
    for text in [
      "I prefer short answers.",
      "Keep it short from now on, please.",
      "In this project every function must have type hints, please \
       always do that.",
      "No, wrong place: helpers go into util.py.",
      "Always use tabs here.",
      "Never push to main.",
      "That’s not what I asked for.",
      "Antworte bitte immer auf Deutsch.",
      "Ab jetzt keine Emojis mehr.",
      "Bei uns kommen Tests nach tests/.",
    ] {
      assert!(states_preference(text), "{text}");
    }
  }

  #[test]
  fn plain_questions_and_tasks_are_not_preferences() {
    for text in [
      "What does parse_line in inventory/parser.py return?",
      "Why does this test always fail?",
      "Add a total_quantity() method to Store.",
      "never mind, show me the README",
      "Is it immer noch kaputt?",
      "Look at the project: do you see any room for improvement?",
    ] {
      assert!(!states_preference(text), "{text}");
    }
  }

  #[test]
  fn broad_work_needs_many_places_and_a_request_for_work() {
    for text in [
      "Add input validation to all three modules and tests for each.",
      "Look at the project: do you see any room for improvement?",
      "Review the whole codebase for error handling.",
      "Rename `parse` to `parse_line` everywhere.",
      "Füge überall Tests hinzu.",
    ] {
      assert!(is_broad(text), "{text}");
    }
    for text in [
      "What do all these functions return?",
      "Add a method to Store.",
      "What does parse_line return?",
      "Fix the typo in README.md.",
    ] {
      assert!(!is_broad(text), "{text}");
    }
  }

  #[test]
  fn the_notes_say_what_to_skip_and_stay_short() {
    assert!(MEMORY_NOTE.contains("Skip this for one-off"));
    assert!(PLAN_NOTE.contains("do small or tightly coupled work yourself"));
    // They go into the conversation with the question: kept short.
    assert!(MEMORY_NOTE.len() < 420, "{}", MEMORY_NOTE.len());
    assert!(PLAN_NOTE.len() < 340, "{}", PLAN_NOTE.len());
  }

  #[test]
  fn coordination_is_not_counted_as_own_work() {
    for name in [
      "spawn_agent",
      "wait_agents",
      "update_tasks",
      "remember",
      "recall",
      "board_post",
    ] {
      assert!(coordinates(name), "{name}");
    }
    for name in ["read_file", "edit_file", "search", "run_command"] {
      assert!(!coordinates(name), "{name}");
    }
  }

  #[test]
  fn notes_go_only_where_they_can_be_followed() {
    let pref = "I prefer short answers. Add tests for all modules.";
    let both = question_notes(pref, true, true).unwrap();
    assert!(both.contains(MEMORY_NOTE) && both.contains(PLAN_NOTE));
    // No memory to write, no helpers to start.
    assert_eq!(question_notes(pref, false, true).unwrap(), PLAN_NOTE);
    assert_eq!(question_notes(pref, true, false).unwrap(), MEMORY_NOTE);
    assert!(question_notes(pref, false, false).is_none());
    assert!(question_notes("What does parse return?", true, true).is_none());
  }

  #[test]
  fn the_helper_note_comes_once_after_many_own_calls() {
    let mut t = TurnCounts::default();
    for _ in 1..DELEGATE_AFTER {
      assert_eq!(t.count("read_file", true), None);
    }
    // Coordination does not count.
    assert_eq!(t.count("update_tasks", true), None);
    assert_eq!(t.count("search", true), Some(DELEGATE_AFTER));
    assert_eq!(t.count("read_file", true), None, "once per turn");
    assert!(delegate_note(12).contains("12 calls yourself"));
    // Not when the model cannot delegate, nor after it did.
    let mut t = TurnCounts::default();
    for _ in 0..3 * DELEGATE_AFTER {
      assert_eq!(t.count("read_file", false), None);
    }
    // One call per round: the note after DELEGATE_ROUNDS rounds.
    let mut t = TurnCounts::default();
    for round in 1..=DELEGATE_ROUNDS {
      t.begin_round();
      let due = t.count("read_file", true);
      assert_eq!(due.is_some(), round == DELEGATE_ROUNDS, "{round}");
    }
    let mut t = TurnCounts::default();
    assert_eq!(t.count("spawn_agent", true), None);
    for _ in 0..3 * DELEGATE_AFTER {
      assert_eq!(t.count("read_file", true), None);
    }
  }
}
