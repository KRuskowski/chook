//! The model's way back into a compacted conversation
//! (`search_conversation`, `read_turn`) and into earlier ones
//! (`search_history`, `read_turn` with a conversation), and automatic
//! recall: the passages of the archive (and of the history, when asked
//! for) that fit a new question, sent with it.

use serde_json::{Value, json};

use super::archive::{Archive, Passage, entry_text};
use super::history::{self, History};
use super::{Settings, estimate_text};
use crate::store::{Conversation, Recall};

pub const SEARCH: &str = "search_conversation";
pub const READ: &str = "read_turn";
pub const HISTORY: &str = "search_history";

/// Most passages one search returns.
const MAX_LIMIT: usize = 10;
/// Most characters `read_turn` returns at once.
const READ_CHARS: usize = 12_000;

pub fn is_tool(name: &str) -> bool {
  name == SEARCH || name == READ || name == HISTORY
}

/// The definitions with the conversation history on: `search_history`
/// and `read_turn` that also reads earlier conversations, with
/// `search_conversation` once the conversation was compacted.
pub fn history_definitions(compacted: bool) -> Vec<Value> {
  let mut list: Vec<Value> = if compacted {
    definitions().into_iter().take(1).collect()
  } else {
    Vec::new()
  };
  list.push(json!({
    "type": "function",
    "function": {
      "name": READ,
      "description": "Show message #N of this conversation in full, as it \
        was (a question, an answer, or a tool output, also one that was \
        elided to save context). With `conversation`, message #N of that \
        earlier conversation (its id from search_history).",
      "parameters": {
        "type": "object",
        "properties": {
          "n": {
            "type": "integer",
            "description": "The message number, from 1."
          },
          "from_line": {
            "type": "integer",
            "description": "Start at this line of a long message \
              (default 1)."
          },
          "conversation": {
            "type": "string",
            "description": "An earlier conversation's id (from \
              search_history); this conversation when left out."
          }
        },
        "required": ["n"]
      }
    }
  }));
  list.push(json!({
    "type": "function",
    "function": {
      "name": HISTORY,
      "description": "Search the user's earlier conversations with you \
        (in this project, or in all projects when the user chose so; not \
        this conversation, not the project's files): their questions, your \
        answers and the outputs of tool calls, by words and meaning. \
        Returns the best passages, each with its conversation (title, \
        date, id) and message number; read_turn with that conversation \
        shows a whole message. Use it when the user refers to something \
        discussed before.",
      "parameters": {
        "type": "object",
        "properties": {
          "query": {
            "type": "string",
            "description": "What to look for, in words likely to occur \
              in it."
          },
          "limit": {
            "type": "integer",
            "description": "Most passages (default 5, at most 10)."
          }
        },
        "required": ["query"]
      }
    }
  }));
  list
}

/// The definitions, offered once a conversation was compacted.
pub fn definitions() -> Vec<Value> {
  vec![
    json!({
      "type": "function",
      "function": {
        "name": SEARCH,
        "description": "Search the earlier part of this conversation (not \
          the project's files) that was summarized or cut down to save \
          context: the user's questions, your answers and the outputs of \
          tool calls, by words and meaning. Returns the best passages with \
          their message numbers (#N); read_turn shows a whole message. Use \
          it whenever the summary lacks a detail the user refers to, \
          before saying it was not mentioned.",
        "parameters": {
          "type": "object",
          "properties": {
            "query": {
              "type": "string",
              "description": "What to look for, in words likely to occur \
                in it."
            },
            "limit": {
              "type": "integer",
              "description": "Most passages (default 5, at most 10)."
            }
          },
          "required": ["query"]
        }
      }
    }),
    json!({
      "type": "function",
      "function": {
        "name": READ,
        "description": "Show message #N of this conversation in full, as \
          it was (a question, an answer, or a tool output, also one that \
          was elided to save context).",
        "parameters": {
          "type": "object",
          "properties": {
            "n": {
              "type": "integer",
              "description": "The message number, from 1."
            },
            "from_line": {
              "type": "integer",
              "description": "Start at this line of a long message \
                (default 1)."
            }
          },
          "required": ["n"]
        }
      }
    }),
  ]
}

/// The passages as a tool result.
pub fn format_passages(passages: &[Passage]) -> String {
  passages
    .iter()
    .map(|p| format!("{}\n{}", p.heading(), p.text.trim_end()))
    .collect::<Vec<_>>()
    .join("\n\n")
}

/// Passages of earlier conversations as a tool result.
pub fn format_history(hits: &[history::Hit]) -> String {
  hits
    .iter()
    .map(|h| format!("{}\n{}", h.heading(), h.passage.text.trim_end()))
    .collect::<Vec<_>>()
    .join("\n\n")
}

/// A line and a result for one call: (the line's title, its detail, the
/// result for the model).
pub struct Done {
  pub title: String,
  pub detail: String,
  pub result: String,
  pub failed: bool,
}

fn failed(title: String, text: String) -> Done {
  Done {
    title,
    detail: text.clone(),
    result: format!("Error: {text}"),
    failed: true,
  }
}

/// Runs `search_conversation`, `search_history` or `read_turn`.
pub fn run(
  name: &str,
  arguments: &str,
  conv: &Conversation,
  archive: Option<&Archive>,
  history: Option<&History>,
) -> Done {
  let args: Value = serde_json::from_str(arguments).unwrap_or(Value::Null);
  match name {
    HISTORY => {
      let query = args["query"].as_str().unwrap_or("").trim().to_string();
      let title = format!("search history \"{query}\"");
      if query.is_empty() {
        return failed(title, "give a query".into());
      }
      let limit = args["limit"]
        .as_u64()
        .map(|n| n as usize)
        .unwrap_or(5)
        .clamp(1, MAX_LIMIT);
      let Some(h) = history else {
        return failed(
          title,
          "the conversation history is off ([context] history in the \
           config)"
            .into(),
        );
      };
      match h.search(&query, limit, conv.id.as_deref()) {
        Ok(found) if found.is_empty() => Done {
          title,
          detail: "nothing found".into(),
          result: "Nothing in earlier conversations matches.".into(),
          failed: false,
        },
        Ok(found) => {
          let mut seen: Vec<&str> = Vec::new();
          for f in &found {
            if !seen.contains(&f.conversation.as_str()) {
              seen.push(&f.conversation);
            }
          }
          Done {
            detail: format!(
              "{} passage{} from {} conversation{}",
              found.len(),
              if found.len() == 1 { "" } else { "s" },
              seen.len(),
              if seen.len() == 1 { "" } else { "s" }
            ),
            title,
            result: format_history(&found),
            failed: false,
          }
        }
        Err(e) => failed(title, format!("{e:#}")),
      }
    }
    READ
      if args["conversation"].as_str().is_some_and(|c| {
        !c.trim().is_empty() && Some(c.trim()) != conv.id.as_deref()
      }) =>
    {
      let id = args["conversation"].as_str().unwrap_or("").trim();
      let n = args["n"].as_u64().unwrap_or(0) as usize;
      let title = format!("read message #{n} of {id}");
      let Some(h) = history else {
        return failed(
          title,
          "the conversation history is off, so only this conversation can \
           be read"
            .into(),
        );
      };
      match h.load(id) {
        Ok(other) => {
          let mut done = read(&other, Some(id), &args, n, title);
          if !done.failed {
            done.result = format!(
              "Conversation \"{}\" ({}, {id})\n{}",
              other.title(),
              other.created.format("%Y-%m-%d"),
              done.result
            );
          }
          done
        }
        Err(e) => failed(title, format!("{e:#}")),
      }
    }
    SEARCH => {
      let query = args["query"].as_str().unwrap_or("").trim().to_string();
      let title = format!("search conversation \"{query}\"");
      if query.is_empty() {
        return failed(title, "give a query".into());
      }
      let limit = args["limit"]
        .as_u64()
        .map(|n| n as usize)
        .unwrap_or(5)
        .clamp(1, MAX_LIMIT);
      let Some(a) = archive else {
        return failed(
          title,
          "this conversation has no archive (nothing was summarized yet, \
           or it could not be opened)"
            .into(),
        );
      };
      match a.search(conv, &query, limit) {
        Ok(found) if found.is_empty() => Done {
          title,
          detail: "nothing found".into(),
          result: "Nothing in the earlier conversation matches.".into(),
          failed: false,
        },
        Ok(found) => Done {
          detail: format!(
            "{} passage{}",
            found.len(),
            if found.len() == 1 { "" } else { "s" }
          ),
          title,
          result: format_passages(&found),
          failed: false,
        },
        Err(e) => failed(title, format!("{e:#}")),
      }
    }
    _ => {
      let n = args["n"].as_u64().unwrap_or(0) as usize;
      read(conv, None, &args, n, format!("read message #{n}"))
    }
  }
}

/// `read_turn` of message `n` of `conv`.
fn read(
  conv: &Conversation,
  other: Option<&str>,
  args: &Value,
  n: usize,
  title: String,
) -> Done {
  if n == 0 || n > conv.messages.len() {
    return failed(
      title,
      format!(
        "there is no message #{n}; this conversation has {}",
        conv.messages.len()
      ),
    );
  }
  let text = entry_text(conv, n - 1);
  let from = args["from_line"].as_u64().unwrap_or(1).max(1) as usize;
  let lines: Vec<&str> = text.lines().collect();
  let total = lines.len().max(1);
  let mut out = String::new();
  let mut last = from - 1;
  for (i, line) in lines.iter().enumerate().skip(from - 1) {
    if out.len() + line.len() > READ_CHARS && !out.is_empty() {
      break;
    }
    out.push_str(line);
    out.push('\n');
    last = i + 1;
  }
  let e = &conv.messages[n - 1];
  let who = match (e.role.as_str(), super::archive::call_of(conv, e)) {
    ("tool", Some(call)) => format!("output of {call}"),
    (role, _) => role.to_string(),
  };
  let mut head = format!("#{n} · {who}");
  if last < total || from > 1 {
    head.push_str(&format!(" · lines {from}-{last} of {total}"));
  }
  if last < total {
    let of = other
      .map(|c| format!(" conversation={c}"))
      .unwrap_or_default();
    out.push_str(&format!(
      "[… read_turn n={n} from_line={}{of} for more]",
      last + 1
    ));
  }
  Done {
    title,
    detail: format!("{} lines", last + 1 - from.min(last + 1)),
    result: format!("{head}\n{out}"),
    failed: false,
  }
}

/// Whether `p` is relevant enough to send unasked: most of the question's
/// words in it, or close in meaning.
pub fn relevant(p: &Passage, best: bool) -> bool {
  let floor = if best {
    MIN_COVERAGE_BEST
  } else {
    MIN_COVERAGE
  };
  let by_words = p.coverage >= floor;
  let by_meaning = p.similarity.is_some_and(|s| s >= MIN_SIMILARITY);
  by_words || by_meaning
}

/// The share of a question's words (weighted by how rare they are) a
/// passage must have to be sent unasked; measured on a synthetic session
/// with 30 planted details and 10 unrelated questions (docs/context.md).
const MIN_COVERAGE: f64 = 0.5;
/// The same for the best match of the search, which already ranked first
/// among all passages.
const MIN_COVERAGE_BEST: f64 = 0.3;
/// The cosine similarity of meaning that is enough on its own.
pub const MIN_SIMILARITY: f64 = 0.45;

/// The passages of the archive that fit `question`, for automatic recall:
/// relevant ones, from messages the request does not carry word for
/// word, not recalled already in what the request carries, within the
/// budget. None when nothing fits.
pub fn recall(
  question: &str,
  conv: &Conversation,
  archive: &Archive,
  s: &Settings,
) -> Option<Recall> {
  let c = conv.compaction()?;
  let words = super::archive::words(question).len();
  if words == 0 {
    return None;
  }
  let found = archive.search(conv, question, s.recall_passages * 4).ok()?;
  // What the request has already: the kept messages (unless elided) and
  // what was recalled for them.
  let mut present: Vec<usize> = (c.upto..conv.messages.len())
    .filter(|i| !c.elided.contains(i))
    .map(|i| i + 1)
    .collect();
  for e in &conv.messages[c.upto..] {
    if let Some(r) = &e.recalled {
      present.extend(&r.messages);
    }
  }
  let mut chosen: Vec<Passage> = Vec::new();
  let mut used = 0;
  for (rank, p) in found.into_iter().enumerate() {
    if chosen.len() >= s.recall_passages {
      break;
    }
    if present.contains(&p.message) || !relevant(&p, rank == 0) {
      continue;
    }
    if chosen
      .iter()
      .any(|q| q.message == p.message && q.lines == p.lines)
    {
      continue;
    }
    let mut p = p;
    let room = s.recall_budget.saturating_sub(used);
    if room < 60 {
      break;
    }
    let tokens = estimate_text(&p.text);
    if tokens > room {
      let chars = (room as usize) * 4;
      let cut = p
        .text
        .char_indices()
        .nth(chars)
        .map(|(i, _)| i)
        .unwrap_or(p.text.len());
      p.text = format!("{} […]", &p.text[..cut]);
    }
    used += estimate_text(&p.text);
    chosen.push(p);
  }
  if chosen.is_empty() {
    return None;
  }
  let mut messages: Vec<usize> = chosen.iter().map(|p| p.message).collect();
  messages.sort_unstable();
  messages.dedup();
  let text = format!(
    "[From earlier in this conversation (found by chook in the summarized \
     part; it may help with the question below):\n\n{}\n]",
    format_passages(&chosen)
  );
  Some(Recall {
    text,
    messages,
    passages: chosen.len(),
    history: Vec::new(),
  })
}

/// Passages of earlier conversations that fit `question`, for automatic
/// recall when `[context] history_recall` asks for it: relevant ones as
/// for the archive, not recalled already in what the request carries, at
/// most `passages` within `budget` tokens. None when nothing fits.
pub fn recall_history(
  question: &str,
  conv: &Conversation,
  history: &History,
  passages: usize,
  budget: u64,
) -> Option<Recall> {
  if super::archive::words(question).is_empty() || passages == 0 {
    return None;
  }
  let found = history
    .search(question, passages * 4, conv.id.as_deref())
    .ok()?;
  let since = conv.compaction().map(|c| c.upto).unwrap_or(0);
  let present: Vec<&String> = conv.messages[since.min(conv.messages.len())..]
    .iter()
    .filter_map(|e| e.recalled.as_ref())
    .flat_map(|r| r.history.iter())
    .collect();
  let mut chosen: Vec<history::Hit> = Vec::new();
  let mut used = 0;
  for (rank, h) in found.into_iter().enumerate() {
    if chosen.len() >= passages {
      break;
    }
    let at = format!("{}#{}", h.conversation, h.passage.message);
    if present.contains(&&at) || !relevant(&h.passage, rank == 0) {
      continue;
    }
    let mut h = h;
    let room = budget.saturating_sub(used);
    if room < 60 {
      break;
    }
    if estimate_text(&h.passage.text) > room {
      let chars = (room as usize) * 4;
      let cut = h
        .passage
        .text
        .char_indices()
        .nth(chars)
        .map(|(i, _)| i)
        .unwrap_or(h.passage.text.len());
      h.passage.text = format!("{} […]", &h.passage.text[..cut]);
    }
    used += estimate_text(&h.passage.text);
    chosen.push(h);
  }
  if chosen.is_empty() {
    return None;
  }
  let mut refs: Vec<String> = chosen
    .iter()
    .map(|h| format!("{}#{}", h.conversation, h.passage.message))
    .collect();
  refs.dedup();
  let text = format!(
    "[From earlier conversations with the user (found by chook in the \
     conversation history; it may help with the question below):\n\n{}\n]",
    format_history(&chosen)
  );
  Some(Recall {
    text,
    messages: Vec::new(),
    passages: chosen.len(),
    history: refs,
  })
}

/// One recall of both: the archive's passages first, the history's after
/// them within what is left of the budget.
pub fn merge(
  archive: Option<Recall>,
  history: Option<Recall>,
) -> Option<Recall> {
  match (archive, history) {
    (Some(a), Some(h)) => Some(Recall {
      text: format!("{}\n\n{}", a.text, h.text),
      messages: a.messages,
      passages: a.passages + h.passages,
      history: h.history,
    }),
    (a, h) => a.or(h),
  }
}
