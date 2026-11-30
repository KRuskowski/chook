//! Keeping a long conversation inside the model's context window.
//!
//! - Accounting: how full the window is. The provider reports the prompt
//!   tokens of every request; between requests chook estimates (about four
//!   characters a token, scaled by how far the last estimate was off).
//! - Compaction (see [`compact`]): old, large tool outputs and files are
//!   cut down to a stub first (cheap, no model needed); when that is not
//!   enough, the model writes a structured summary of the older part, and
//!   the last few questions stay word for word. Never between a tool call
//!   and its result, so the request stays valid for both protocols.
//! - The archive (see [`archive`]): what a compaction leaves out is
//!   indexed in a muninn database next to the saved conversation, found
//!   again by `search_conversation`, `read_turn` and automatic recall.
//! - The history (see [`history`], opt-in): earlier conversations of the
//!   project, found by `search_history`, `read_turn` with a conversation
//!   and, when asked for, automatic recall.
//!
//! The saved conversation always keeps every message; a
//! [`crate::store::Compaction`] only changes what later requests send.
//! See docs/context.md.

pub mod archive;
pub mod compact;
pub mod history;
pub mod tools;

use std::sync::RwLock;

use serde_json::Value;

use crate::client::Message;
use crate::config::ContextConfig;
use crate::store::{Conversation, Entry};

/// The settings of `[context]`, with defaults filled in.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
  pub auto_compact: bool,
  /// The share of the window that starts a compaction.
  pub threshold: f64,
  pub compact_model: Option<String>,
  /// Questions kept word for word after a summary.
  pub keep_turns: usize,
  /// Tool outputs and files older than this many questions may become a
  /// stub.
  pub elide_after: usize,
  /// Outputs smaller than this many tokens are never elided.
  pub elide_min_tokens: u64,
  pub auto_recall: bool,
  /// Most tokens automatic recall adds to a question.
  pub recall_budget: u64,
  /// Most passages automatic recall adds to a question.
  pub recall_passages: usize,
  /// Earlier conversations searched (see [`history`]).
  pub history: history::Mode,
  pub history_turns: history::Turns,
  /// Automatic recall also looks in the history.
  pub history_recall: bool,
}

impl Default for Settings {
  fn default() -> Settings {
    Settings {
      auto_compact: true,
      threshold: 0.8,
      compact_model: None,
      keep_turns: 2,
      elide_after: 4,
      elide_min_tokens: 400,
      auto_recall: true,
      recall_budget: 1_200,
      recall_passages: 3,
      history: history::Mode::Off,
      history_turns: history::Turns::All,
      history_recall: false,
    }
  }
}

impl Settings {
  pub fn from_config(c: &ContextConfig) -> Settings {
    let d = Settings::default();
    Settings {
      auto_compact: c.auto_compact.unwrap_or(d.auto_compact),
      threshold: c
        .threshold
        .filter(|t| t.is_finite())
        .map(|t| t.clamp(0.1, 0.98))
        .unwrap_or(d.threshold),
      compact_model: c.compact_model.clone().filter(|m| !m.trim().is_empty()),
      keep_turns: c.keep_turns.unwrap_or(d.keep_turns).min(50),
      elide_after: c.elide_after.unwrap_or(d.elide_after).min(1_000),
      auto_recall: c.auto_recall.unwrap_or(d.auto_recall),
      history: c.history.unwrap_or(d.history),
      history_turns: c.history_turns.unwrap_or(d.history_turns),
      history_recall: c.history_recall.unwrap_or(d.history_recall),
      ..d
    }
  }
}

static INSTALLED: RwLock<Option<Settings>> = RwLock::new(None);

/// Uses `[context]` from the config file from now on.
pub fn install(config: Option<&ContextConfig>) {
  let settings = config.map(Settings::from_config).unwrap_or_default();
  *INSTALLED.write().unwrap_or_else(|e| e.into_inner()) = Some(settings);
}

/// The settings in force.
pub fn settings() -> Settings {
  INSTALLED
    .read()
    .unwrap_or_else(|e| e.into_inner())
    .clone()
    .unwrap_or_default()
}

/// chook's estimate of the tokens of `text`: about four characters each.
pub fn estimate_text(text: &str) -> u64 {
  (text.chars().count() as u64).div_ceil(4)
}

/// `950 tokens`, `4.2k tokens`, `38k tokens`, `1.2M tokens`.
pub fn short_tokens(n: u64) -> String {
  format!("{} tokens", short_count(n))
}

/// `950`, `4.2k`, `38k`, `1M`: a token count for a narrow place.
pub fn short_count(n: u64) -> String {
  let unit = |x: f64, suffix: &str| {
    if x < 10.0 {
      let text = format!("{x:.1}");
      format!("{}{suffix}", text.strip_suffix(".0").unwrap_or(&text))
    } else {
      format!("{x:.0}{suffix}")
    }
  };
  match n {
    n if n < 1_000 => n.to_string(),
    n if n < 999_500 => unit(n as f64 / 1_000.0, "k"),
    n => unit(n as f64 / 1_000_000.0, "M"),
  }
}

/// Each message costs a few tokens of framing.
const MESSAGE_OVERHEAD: u64 = 4;

/// The text part of a message as it is sent: content, tool calls and the
/// readable parts of content blocks.
fn message_text_tokens(m: &Message) -> u64 {
  let mut n = estimate_text(&m.content);
  for c in m.tool_calls.iter().flatten() {
    n += estimate_text(&c.name) + estimate_text(&c.arguments) + 8;
  }
  if let Some(Value::Array(blocks)) = &m.blocks {
    // The blocks replace content and calls; their thinking text counts
    // too (signatures do not).
    let mut b = 0;
    for block in blocks {
      for key in ["text", "thinking"] {
        if let Some(t) = block[key].as_str() {
          b += estimate_text(t);
        }
      }
      if let Some(input) = block.get("input") {
        b += estimate_text(&input.to_string()) + 8;
      }
    }
    n = n.max(b);
  }
  n + MESSAGE_OVERHEAD
}

/// The tokens of one message for `model`.
pub fn estimate_message(m: &Message, model: &str, vision: bool) -> u64 {
  message_text_tokens(m)
    + m
      .attachments
      .iter()
      .map(|a| a.tokens(model, vision))
      .sum::<u64>()
}

/// The tokens of the tool definitions.
pub fn estimate_tools(tools: Option<&Value>) -> u64 {
  tools.map(|t| estimate_text(&t.to_string())).unwrap_or(0)
}

/// What fills the window, part by part.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Breakdown {
  /// chook's own instructions for the file tools (and the user's system
  /// prompt).
  pub system: u64,
  /// The instruction files (CHOOK.md and friends).
  pub instructions: u64,
  /// The memory's index.
  pub memory: u64,
  pub tools: u64,
  /// The summary of a compaction.
  pub summary: u64,
  /// Questions and answers (with their tool calls).
  pub messages: u64,
  /// Tool outputs.
  pub tool_results: u64,
  /// Images, PDFs and files.
  pub attachments: u64,
  /// Passages automatic recall added to questions.
  pub recalled: u64,
}

impl Breakdown {
  pub fn total(&self) -> u64 {
    self.system
      + self.instructions
      + self.memory
      + self.tools
      + self.summary
      + self.messages
      + self.tool_results
      + self.attachments
      + self.recalled
  }

  /// The breakdown of `request` (system message first, as
  /// [`Conversation::request`] makes it) with `tools`; `instructions`
  /// and `memory` are the parts of the system prompt they took.
  pub fn of(
    request: &[Message],
    tools: Option<&Value>,
    model: &str,
    instructions: u64,
    memory: u64,
    summary: Option<&str>,
  ) -> Breakdown {
    let vision = crate::models::info(model).vision != Some(false);
    let mut b = Breakdown {
      tools: estimate_tools(tools),
      instructions,
      memory,
      ..Breakdown::default()
    };
    for m in request {
      let files: u64 =
        m.attachments.iter().map(|a| a.tokens(model, vision)).sum();
      b.attachments += files;
      let text = message_text_tokens(m);
      match m.role.as_str() {
        "system" => b.system += text,
        "tool" => b.tool_results += text,
        _ if summary.is_some_and(|s| m.content.contains(s)) => {
          b.summary += text;
        }
        _ => b.messages += text,
      }
    }
    b.system = b.system.saturating_sub(instructions + memory);
    b
  }
}

/// A prompt size from the provider and what chook estimated for the
/// same request, to scale later estimates by.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Reported {
  pub prompt: u64,
  pub estimated: u64,
  /// The compactions the conversation had then: a new one starts over.
  pub compactions: usize,
}

impl Reported {
  /// How far estimates are off, kept within reason.
  pub fn ratio(&self) -> f64 {
    if self.estimated == 0 {
      return 1.0;
    }
    (self.prompt as f64 / self.estimated as f64).clamp(0.5, 2.5)
  }
}

/// The estimate, scaled by the last report for the same compaction.
pub fn calibrated(
  estimate: u64,
  reported: Option<&Reported>,
  compactions: usize,
) -> u64 {
  match reported.filter(|r| r.compactions == compactions) {
    Some(r) => (estimate as f64 * r.ratio()).round() as u64,
    None => estimate,
  }
}

/// True when cutting the conversation before message `i` keeps every tool
/// call together with its result: the message is not a tool result, and
/// every call before it has its result before it.
pub fn valid_cut(messages: &[Entry], i: usize) -> bool {
  if i == 0 {
    return true;
  }
  if i < messages.len() && messages[i].role == "tool" {
    return false;
  }
  // The calls of the last answer with calls before `i` must all be
  // answered before `i`.
  let Some(last) = messages[..i].iter().rposition(|e| e.tool_calls.is_some())
  else {
    return true;
  };
  let calls = messages[last].tool_calls.as_deref().unwrap_or(&[]);
  calls.iter().all(|c| {
    messages[last + 1..i]
      .iter()
      .any(|e| e.tool_call_id.as_deref() == Some(c.id.as_str()))
  })
}

/// The indexes of the questions.
pub fn questions(messages: &[Entry]) -> Vec<usize> {
  messages
    .iter()
    .enumerate()
    .filter(|(_, e)| e.role == "user")
    .map(|(i, _)| i)
    .collect()
}

/// The tokens message `i` takes now, as it is sent.
pub fn entry_tokens(e: &Entry, model: &str) -> u64 {
  let vision = crate::models::info(model).vision != Some(false);
  estimate_message(&e.to_message(), model, vision)
}

/// The estimated tokens of what the conversation sends (without the
/// system prompt and tools).
pub fn conversation_tokens(conv: &Conversation, model: &str) -> u64 {
  conv.sent().iter().map(|e| entry_tokens(e, model)).sum()
}

/// The messages a compaction may cut down to a stub: tool outputs and
/// files from before the last `elide_after` questions, larger than
/// `min_tokens` (any size when `min_tokens` is 0), not yet elided, not
/// summarized.
pub fn elidable(
  conv: &Conversation,
  model: &str,
  elide_after: usize,
  min_tokens: u64,
) -> Vec<usize> {
  let messages = &conv.messages;
  let (upto, done) = match conv.compaction() {
    Some(c) => (c.upto, c.elided.as_slice()),
    None => (0, &[][..]),
  };
  let q = questions(messages);
  let before = if elide_after == 0 {
    messages.len()
  } else if q.len() > elide_after {
    q[q.len() - elide_after]
  } else {
    0
  };
  (upto..before)
    .filter(|i| !done.contains(i))
    .filter(|&i| {
      let e = &messages[i];
      let output = e.role == "tool"
        && crate::context::estimate_text(&e.content) >= min_tokens.max(1);
      let files = !e.attachments.is_empty()
        && e
          .attachments
          .iter()
          .map(|a| a.tokens(model, true))
          .sum::<u64>()
          >= min_tokens;
      output || files
    })
    .collect()
}

/// Where a summary should end: the start of the `keep`-th last question,
/// moved later (to the start of a later question or round of tool
/// calls) while what is kept takes more than `tail_budget` tokens; never
/// between a call and its result, always after the current summary.
/// None when there is nothing to summarize.
pub fn summary_end(
  conv: &Conversation,
  model: &str,
  keep: usize,
  tail_budget: u64,
) -> Option<usize> {
  let messages = &conv.messages;
  let len = messages.len();
  let done = conv.compaction().map(|c| c.upto).unwrap_or(0);
  let q = questions(messages);
  let wanted = match keep {
    0 => len,
    k if q.len() >= k => q[q.len() - k],
    _ => 0,
  };
  let sent = |from: usize| -> u64 {
    (from..len)
      .map(|i| {
        let e = match conv.compaction() {
          Some(c) if c.elided.contains(&i) => conv.elided(i),
          _ => messages[i].clone(),
        };
        entry_tokens(&e, model)
      })
      .sum()
  };
  // The question being answered always stays (the cut may go into its
  // rounds of tool calls, never past the question itself).
  let last = q.last().copied().map(|i| i + 1).unwrap_or(len);
  let candidates: Vec<usize> = (wanted.max(done + 1)..=len)
    .filter(|&i| valid_cut(messages, i))
    .filter(|&i| i < len || messages[len - 1].role != "user" || i < last)
    .collect();
  candidates
    .iter()
    .copied()
    .find(|&i| sent(i) <= tail_budget)
    .or_else(|| candidates.last().copied())
    .filter(|&c| c > done && c > 0)
}

#[cfg(test)]
mod tests;
