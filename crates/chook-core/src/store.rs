//! Saved conversations.
//!
//! Every conversation is written as JSON to
//! `<data dir>/conversations/<timestamp>.json` after each answer, and
//! `<data dir>/last.json` mirrors the most recently saved one so that
//! `chook -c` can pick it up; `chook --resume` lists them all (see
//! [`Store::list`]). The data dir is `config::data_dir()` in normal use and
//! any directory in tests.
//!
//! A session saves through a [`Saver`]: the files are written and flushed
//! to disk on a thread of its own, so that a busy disk, where one flush
//! can take seconds, never holds up the conversation. Its [`Saves`] view
//! lets other threads list the conversations with the newest states
//! handed over (not written yet) and wait for one conversation's write,
//! so listing never waits for the disk or for a running turn.

use std::collections::HashMap;
use std::fs::{self, OpenOptions};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

use crate::attach::Attachment;
use crate::client::{Message, ToolCall};
use crate::config;

/// Appended to an answer that was stopped with Ctrl+C, both in what the
/// model sees on later turns and in saved transcripts.
pub const STOPPED_MARK: &str = "[answer stopped by the user]";

/// Put in front of a message the user sent while the model worked, which
/// went in between a round's tool results and the next request (see
/// [`Entry::steered`]), so the model takes it as news for the task at
/// hand rather than a new question.
pub const STEERED_MARK: &str = "[The user added this while you were working; take it into account for \
   the current task:]";

/// One message of a conversation, with what chook knows about it beyond
/// what the API needs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Entry {
  pub role: String,
  pub content: String,
  /// The model that wrote this answer (assistant messages only).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub model: Option<String>,
  /// The answer was stopped with Ctrl+C; `content` is the partial text.
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub interrupted: bool,
  /// Tools the model called in this answer (agent mode).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub tool_calls: Option<Vec<ToolCall>>,
  /// For `role: "tool"`: the call this message is the result of.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub tool_call_id: Option<String>,
  /// For `role: "tool"`: the call failed.
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub is_error: bool,
  /// An answer from the Claude Messages API: its content blocks exactly
  /// as received (thinking included), sent back unchanged on later turns.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub blocks: Option<serde_json::Value>,
  /// The files of a question, or those a tool result gave the model, as
  /// they were sent (an image scaled down and without its metadata), so
  /// that a continued conversation still has them when the files are
  /// gone.
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub attachments: Vec<Attachment>,
  /// For a question after a compaction: the passages of the summarized
  /// part that chook found for it and sent in front of it.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub recalled: Option<Recall>,
  /// For a question: what hooks added for the model (`UserPromptSubmit`,
  /// `SessionStart`; see docs/hooks.md), sent after the question.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub context: Option<String>,
  /// A message the user sent while the turn ran, put in between a
  /// round's tool results and the next request; the model gets it with
  /// [`STEERED_MARK`] in front.
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub steered: bool,
  /// For an answer that calls tools: the model's reasoning, kept for
  /// models that want it back while they work (gpt-oss).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub reasoning: Option<String>,
}

/// Passages of the summarized part of a conversation (and of earlier
/// conversations), sent with a question (see docs/context.md, automatic
/// recall).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Recall {
  /// The block as the model gets it.
  pub text: String,
  /// The messages the passages come from, numbered from 1.
  pub messages: Vec<usize>,
  /// How many passages it holds.
  #[serde(default)]
  pub passages: usize,
  /// The passages of earlier conversations it holds, as
  /// `<conversation>#<message>` (see [`crate::context::history`]).
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub history: Vec<String>,
}

/// Why a conversation was compacted.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CompactReason {
  /// `/compact` (or `session/compact`).
  Manual,
  /// It filled the window past the threshold.
  Auto,
  /// The provider refused a request as too long.
  Overflow,
}

impl CompactReason {
  pub fn name(self) -> &'static str {
    match self {
      CompactReason::Manual => "manual",
      CompactReason::Auto => "auto",
      CompactReason::Overflow => "overflow",
    }
  }
}

/// A point where the conversation was made smaller for the model. The
/// messages themselves stay as they were (the saved file keeps the whole
/// conversation); what changes is what later requests send: the summary
/// instead of the messages before `upto`, stubs instead of the tool
/// outputs and files of `elided`. The last compaction is the one in
/// force; each one carries everything of the ones before it.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Compaction {
  /// The messages before this index are left out of requests; `summary`
  /// stands for them. 0 with no summary.
  pub upto: usize,
  /// How many messages there were then. Their content blocks are no
  /// longer sent: the Claude API binds thinking blocks to everything
  /// before them, which has changed.
  pub at: usize,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub summary: Option<String>,
  /// Messages (indexes) sent as a stub instead of their tool output or
  /// files.
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub elided: Vec<usize>,
  pub reason: CompactReason,
  pub created: DateTime<Local>,
  /// The model that wrote the summary.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub model: Option<String>,
  /// What `/compact` was asked to keep in mind.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub focus: Option<String>,
  /// The prompt's size before and after, as chook estimated it.
  #[serde(default)]
  pub tokens_before: u64,
  #[serde(default)]
  pub tokens_after: u64,
  /// The left-out messages are in the conversation's archive, so the
  /// model can look them up.
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub archived: bool,
  /// The model's task list when the summary was written: the summary
  /// carries it, since the calls that made it are summarized away.
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub tasks: Vec<chook_protocol::TaskItem>,
}

impl Compaction {
  /// The index from which content blocks are dropped: the first message
  /// whose prefix changed.
  pub fn changed_from(&self) -> usize {
    if self.summary.is_some() {
      return 0;
    }
    self.elided.iter().copied().min().unwrap_or(self.at)
  }

  /// The summary as the model gets it, in front of what follows, in a
  /// request with the tools that look back into the archive.
  pub fn summary_text(&self) -> Option<String> {
    self.summary_for(true)
  }

  /// The summary for a request with the look-back tools (`tools`), or
  /// without any (a chat: the model is not told of tools it lacks).
  pub fn summary_for(&self, tools: bool) -> Option<String> {
    let summary = self.summary.as_deref()?;
    let n = self.upto;
    let range = if n == 1 {
      "message 1".to_string()
    } else {
      format!("messages 1-{n}")
    };
    let lookup = if self.archived && !tools {
      " Their full text is kept, and chook adds passages of it that fit a \
       new question."
    } else if self.archived {
      " Their full text is archived: search_conversation finds details \
       in it (tool outputs, numbers, names and decisions the summary \
       leaves out) and read_turn shows a message by its number. Before \
       you say something was not mentioned, or look for it in the \
       project's files, search the conversation."
    } else {
      ""
    };
    let mut text = format!(
      "[The earlier part of this conversation ({range}) was summarized by \
       chook to stay within the context window.{lookup}]\n\n{}",
      summary.trim()
    );
    if !self.tasks.is_empty() && tools {
      text.push_str(&format!(
        "\n\n## Your task list\nAs you left it with update_tasks (send \
         the whole list again to change it):\n{}",
        crate::tasks::render(&self.tasks)
      ));
    }
    Some(text)
  }
}

impl Entry {
  pub fn user(content: impl Into<String>) -> Entry {
    Entry {
      role: "user".into(),
      content: content.into(),
      model: None,
      interrupted: false,
      tool_calls: None,
      tool_call_id: None,
      is_error: false,
      blocks: None,
      attachments: Vec::new(),
      recalled: None,
      context: None,
      steered: false,
      reasoning: None,
    }
  }

  /// A question with files.
  pub fn user_with(
    content: impl Into<String>,
    attachments: Vec<Attachment>,
  ) -> Entry {
    Entry {
      attachments,
      ..Entry::user(content)
    }
  }

  /// An answer that calls tools, with the text that came before the calls
  /// (often empty).
  pub fn tool_calls(
    content: impl Into<String>,
    model: &str,
    calls: Vec<ToolCall>,
  ) -> Entry {
    Entry {
      tool_calls: Some(calls),
      ..Entry::assistant(content, model, false)
    }
  }

  /// The result of the tool call `id`.
  pub fn tool_result(id: &str, content: impl Into<String>) -> Entry {
    Entry {
      role: "tool".into(),
      tool_call_id: Some(id.to_string()),
      ..Entry::user(content)
    }
  }

  pub fn assistant(
    content: impl Into<String>,
    model: &str,
    interrupted: bool,
  ) -> Entry {
    Entry {
      role: "assistant".into(),
      content: content.into(),
      model: Some(model.to_string()),
      interrupted,
      tool_calls: None,
      tool_call_id: None,
      is_error: false,
      blocks: None,
      attachments: Vec::new(),
      recalled: None,
      context: None,
      steered: false,
      reasoning: None,
    }
  }

  /// The same answer with the content blocks the provider sent for it.
  /// A stopped answer keeps none: its blocks are incomplete.
  pub fn with_blocks(self, blocks: Option<serde_json::Value>) -> Entry {
    Entry {
      blocks: blocks.filter(|_| !self.interrupted),
      ..self
    }
  }

  /// The same answer with the reasoning that led to it (none if empty).
  pub fn with_reasoning(self, reasoning: String) -> Entry {
    Entry {
      reasoning: Some(reasoning).filter(|r| !r.trim().is_empty()),
      ..self
    }
  }

  /// The same message with files.
  pub fn with_attachments(self, attachments: Vec<Attachment>) -> Entry {
    Entry {
      attachments,
      ..self
    }
  }

  /// The same tool result, marked as a failed call when `failed`.
  pub fn failed(self, failed: bool) -> Entry {
    Entry {
      is_error: failed,
      ..self
    }
  }

  /// The message as sent to the API. A stopped answer carries a marker so
  /// the model knows it was cut short; a question the archive had
  /// passages for carries them in front.
  pub fn to_message(&self) -> Message {
    let content = if self.interrupted {
      let sep = if self.content.ends_with('\n') {
        "\n"
      } else {
        "\n\n"
      };
      format!("{}{sep}{STOPPED_MARK}", self.content)
    } else if let Some(r) = &self.recalled {
      format!("{}\n\n{}", r.text.trim_end(), self.content)
    } else if self.steered {
      format!("{STEERED_MARK}\n{}", self.content)
    } else {
      self.content.clone()
    };
    let content = match &self.context {
      Some(c) if !self.interrupted => format!("{content}\n\n{c}"),
      _ => content,
    };
    Message {
      tool_calls: self.tool_calls.clone(),
      tool_call_id: self.tool_call_id.clone(),
      is_error: self.is_error,
      blocks: if self.interrupted {
        None
      } else {
        self.blocks.clone()
      },
      attachments: self.attachments.clone(),
      reasoning: self.reasoning.clone(),
      ..Message::new(&self.role, content)
    }
  }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Conversation {
  /// File name without `.json`; assigned on the first save.
  #[serde(default)]
  pub id: Option<String>,
  pub created: DateTime<Local>,
  pub updated: DateTime<Local>,
  pub provider: String,
  /// The model used most recently.
  pub model: String,
  /// A name for lists: the first question, or what `/rename` set. Files
  /// from before titles existed have none; see [`Conversation::title`].
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub title: Option<String>,
  /// The folder chook was started in (the root of the file tools).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub root: Option<String>,
  #[serde(default)]
  pub system: Option<String>,
  #[serde(default)]
  pub messages: Vec<Entry>,
  /// Where the conversation was made smaller for the model, oldest
  /// first; see [`Compaction`].
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub compactions: Vec<Compaction>,
  /// The model's task list (`update_tasks`), as it is now.
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub tasks: Vec<chook_protocol::TaskItem>,
}

impl Conversation {
  pub fn new(provider: &str, model: &str, system: Option<String>) -> Self {
    let now = Local::now();
    Conversation {
      id: None,
      created: now,
      updated: now,
      provider: provider.to_string(),
      model: model.to_string(),
      title: None,
      root: None,
      system,
      messages: Vec::new(),
      compactions: Vec::new(),
      tasks: Vec::new(),
    }
  }

  /// The compaction in force, if any.
  pub fn compaction(&self) -> Option<&Compaction> {
    self.compactions.last()
  }

  /// Drops the compactions that summarized messages that are gone (after
  /// a retry took an answer back).
  pub fn fit_compactions(&mut self) {
    let len = self.messages.len();
    self.compactions.retain(|c| c.upto <= len);
    for c in &mut self.compactions {
      c.at = c.at.min(len);
      c.elided.retain(|&i| i < len);
    }
  }

  /// The messages as later requests send them: the summary (as a
  /// question) in place of the summarized ones, stubs in place of elided
  /// outputs and files, and no content blocks where what came before
  /// them changed.
  pub fn sent(&self) -> Vec<Entry> {
    self.sent_for(true)
  }

  /// [`Conversation::sent`] for a request with tools or without any.
  fn sent_for(&self, tools: bool) -> Vec<Entry> {
    let Some(c) = self.compaction() else {
      return self.messages.clone();
    };
    let mut out = Vec::with_capacity(self.messages.len() + 1);
    if let Some(text) = c.summary_for(tools) {
      out.push(Entry::user(text));
    }
    let from = c.changed_from();
    for (i, e) in self.messages.iter().enumerate().skip(c.upto) {
      let mut e = if c.elided.contains(&i) {
        self.elided(i)
      } else {
        e.clone()
      };
      if i >= from && i < c.at {
        e.blocks = None;
      }
      out.push(e);
    }
    out
  }

  /// Message `i` with its tool output or files replaced by a stub that
  /// says where to find them.
  pub fn elided(&self, i: usize) -> Entry {
    let e = &self.messages[i];
    let n = i + 1;
    let mut out = e.clone();
    let lookup =
      format!("read_turn {n} shows it, search_conversation finds it");
    if e.tool_call_id.is_some() {
      let what = self
        .tool_call(e.tool_call_id.as_deref().unwrap_or(""))
        .map(|c| format!("`{}`", crate::agent::describe(c, None)))
        .unwrap_or_else(|| "a tool".to_string());
      let lines = e.content.lines().count();
      let tokens = crate::context::estimate_text(&e.content);
      out.content = format!(
        "[output of {what} ({}, ~{}) elided to save context; {lookup}]",
        plural(lines, "line"),
        crate::context::short_tokens(tokens)
      );
    }
    if !e.attachments.is_empty() {
      let names: Vec<String> = e
        .attachments
        .iter()
        .map(|a| format!("`{}`", a.name))
        .collect();
      let note = format!(
        "[{} {} elided to save context; {lookup}]",
        if names.len() == 1 { "file" } else { "files" },
        names.join(", ")
      );
      out.attachments.clear();
      out.content = if out.content.is_empty() {
        note
      } else {
        format!("{}\n{note}", out.content)
      };
    }
    out.blocks = None;
    out
  }

  /// The call with the id `id`.
  pub fn tool_call(&self, id: &str) -> Option<&ToolCall> {
    self
      .messages
      .iter()
      .filter_map(|e| e.tool_calls.as_ref())
      .flatten()
      .find(|c| c.id == id)
  }

  /// The name shown in lists: the stored title, else the first question
  /// (conversations saved before titles existed), else a placeholder.
  pub fn title(&self) -> String {
    if let Some(title) = self.title.as_deref().filter(|t| !t.trim().is_empty())
    {
      return title.trim().to_string();
    }
    self
      .messages
      .iter()
      .find(|e| {
        e.role == "user"
          && (!e.content.trim().is_empty() || !e.attachments.is_empty())
      })
      .map_or_else(
        || UNTITLED.to_string(),
        |e| match e.content.trim() {
          "" => title_from(&e.attachments[0].name),
          text => title_from(text),
        },
      )
  }

  /// The full request: system prompt (if any) and all messages.
  pub fn request(&self) -> Vec<Message> {
    let mut out = Vec::with_capacity(self.messages.len() + 1);
    if let Some(system) = &self.system {
      out.push(Message::new("system", system.clone()));
    }
    out.extend(self.sent().iter().map(Entry::to_message));
    out
  }

  /// Like [`Conversation::request`], for a request that offers no tools:
  /// earlier tool calls and their results become ordinary text, since many
  /// providers refuse tool messages in a request without tool definitions.
  /// Once anything was rewritten that way, the Claude API's content blocks
  /// are left out everywhere: its thinking blocks are bound to the exact
  /// conversation before them, which has changed.
  pub fn request_without_tools(&self) -> Vec<Message> {
    let sent = self.sent_for(false);
    let rewritten = sent
      .iter()
      .any(|e| e.tool_calls.is_some() || e.tool_call_id.is_some());
    let mut out = self.flatten_tools(&sent);
    if rewritten {
      for m in &mut out {
        m.blocks = None;
      }
    }
    out
  }

  fn flatten_tools(&self, sent: &[Entry]) -> Vec<Message> {
    let mut out: Vec<Message> = Vec::with_capacity(sent.len() + 1);
    if let Some(system) = &self.system {
      out.push(Message::new("system", system.clone()));
    }
    for entry in sent {
      let (role, text) = match (&entry.tool_calls, &entry.tool_call_id) {
        (Some(calls), _) => {
          let mut text = entry.to_message().content;
          for call in calls {
            if !text.is_empty() {
              text.push('\n');
            }
            text.push_str(&format!(
              "[called tool {} with {}]",
              call.name, call.arguments
            ));
          }
          ("assistant", text)
        }
        (None, Some(id)) => {
          let name = self.tool_name(id).unwrap_or("a tool");
          ("user", format!("[result of {name}]\n{}", entry.content))
        }
        (None, None) => {
          out.push(entry.to_message());
          continue;
        }
      };
      // Results of parallel calls follow each other; join them so the
      // request keeps alternating between user and assistant.
      match out.last_mut() {
        Some(last)
          if last.role == role
            && entry.tool_call_id.is_some()
            && last.content.starts_with("[result of ") =>
        {
          last.content.push_str("\n\n");
          last.content.push_str(&text);
          last.attachments.extend(entry.attachments.iter().cloned());
        }
        _ => {
          let mut m = Message::new(role, text);
          if entry.tool_call_id.is_some() {
            m.attachments = entry.attachments.clone();
          }
          out.push(m);
        }
      }
    }
    out
  }

  /// The name of the tool whose call had the id `id`.
  fn tool_name(&self, id: &str) -> Option<&str> {
    self.tool_call(id).map(|c| c.name.as_str())
  }

  /// The most recent answer with text, if any.
  pub fn last_answer(&self) -> Option<&Entry> {
    self
      .messages
      .iter()
      .rev()
      .find(|e| e.role == "assistant" && !e.content.trim().is_empty())
  }

  /// The conversation as a Markdown document.
  pub fn to_markdown(&self) -> String {
    let mut md = format!("# Conversation with {}\n\n", self.model);
    md.push_str(&format!(
      "- Started: {}\n- Provider: {}\n",
      self.created.format("%Y-%m-%d %H:%M"),
      self.provider
    ));
    if let Some(system) = &self.system {
      md.push_str(&format!("- System prompt: {}\n", system.trim()));
    }
    for entry in &self.messages {
      if let Some(id) = &entry.tool_call_id {
        let name = self.tool_name(id).unwrap_or("tool");
        let fence = fence_for(&entry.content);
        md.push_str(&format!(
          "\n### Result of {name}\n\n{fence}\n{}\n{fence}\n",
          entry.content.trim_end()
        ));
        for a in &entry.attachments {
          md.push_str(&format!("\n*Attached:* {}\n", a.describe()));
        }
        continue;
      }
      let who = match (entry.role.as_str(), &entry.model) {
        ("user", _) => "You".to_string(),
        (_, Some(model)) => model.clone(),
        (role, None) => role.to_string(),
      };
      md.push_str(&format!("\n## {who}\n"));
      if !entry.content.trim().is_empty() {
        md.push_str(&format!("\n{}\n", entry.content.trim_end()));
      }
      for a in &entry.attachments {
        md.push_str(&format!("\n*Attached:* {}\n", a.describe()));
      }
      if entry.interrupted {
        md.push_str(&format!("\n*{STOPPED_MARK}*\n"));
      }
      for call in entry.tool_calls.iter().flatten() {
        md.push_str(&format!(
          "\n*Called {}* `{}`\n",
          call.name,
          call.arguments.replace('`', "'")
        ));
      }
    }
    md
  }
}

/// `1 line`, `12 lines`.
fn plural(n: usize, what: &str) -> String {
  if n == 1 {
    format!("1 {what}")
  } else {
    format!("{n} {what}s")
  }
}

/// The title of a conversation without a question yet.
pub const UNTITLED: &str = "(no question yet)";

/// Longest title made from a question, in characters.
const TITLE_CHARS: usize = 60;

/// A title made from a question: its first line with text, trimmed, with
/// runs of spaces made one, and cut to [`TITLE_CHARS`] with `…`.
pub fn title_from(question: &str) -> String {
  let line = question
    .lines()
    .find(|l| !l.trim().is_empty())
    .unwrap_or("");
  let words: Vec<&str> = line.split_whitespace().collect();
  let line = words.join(" ");
  match line.char_indices().nth(TITLE_CHARS) {
    Some((i, _)) => format!("{}…", line[..i].trim_end()),
    None => line,
  }
}

/// When something happened, from `now`'s point of view: `just now`,
/// `5 min ago`, `2 h ago`, `yesterday`, or the date.
pub fn relative_time(then: DateTime<Local>, now: DateTime<Local>) -> String {
  let secs = (now - then).num_seconds();
  if secs < 60 {
    return "just now".to_string();
  }
  let mins = secs / 60;
  if mins < 60 {
    return format!("{mins} min ago");
  }
  let hours = mins / 60;
  let today = now.date_naive();
  if hours < 6 || then.date_naive() == today {
    return format!("{hours} h ago");
  }
  if today.pred_opt() == Some(then.date_naive()) {
    return "yesterday".to_string();
  }
  then.format("%Y-%m-%d").to_string()
}

/// A saved conversation as `chook --resume` lists it.
#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
  /// The file name without `.json`; what `chook --resume ID` takes.
  pub id: String,
  pub title: String,
  pub updated: DateTime<Local>,
  pub model: String,
  pub provider: String,
  pub messages: usize,
  pub root: Option<String>,
}

impl Summary {
  fn of(id: String, conv: &Conversation) -> Summary {
    Summary {
      id,
      title: conv.title(),
      updated: conv.updated,
      model: conv.model.clone(),
      provider: conv.provider.clone(),
      messages: conv.messages.len(),
      root: conv.root.clone(),
    }
  }

  /// The folder for display, with the home folder as `~`.
  pub fn folder(&self) -> String {
    let Some(root) = &self.root else {
      return String::new();
    };
    crate::config::tilde(Path::new(root))
  }

  /// `2 h ago · gemini · work · 4 messages · ~/src/app`.
  pub fn details(&self, now: DateTime<Local>) -> String {
    let n = self.messages;
    let mut parts = vec![
      relative_time(self.updated, now),
      self.model.clone(),
      self.provider.clone(),
      format!("{n} message{}", if n == 1 { "" } else { "s" }),
    ];
    let folder = self.folder();
    if !folder.is_empty() {
      parts.push(folder);
    }
    parts.join(" · ")
  }

  /// What a filter looks at besides the title: the folder, both as shown
  /// and in full.
  pub fn search_text(&self) -> String {
    format!("{} {}", self.folder(), self.root.as_deref().unwrap_or(""))
  }
}

/// A code fence longer than any run of backticks in `text`.
fn fence_for(text: &str) -> String {
  let mut longest = 0;
  let mut run = 0;
  for c in text.chars() {
    run = if c == '`' { run + 1 } else { 0 };
    longest = longest.max(run);
  }
  "`".repeat((longest + 1).max(3))
}

/// What [`Store::delete`] deleted besides the conversation.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Deleted {
  pub title: String,
  /// Its archive (what compactions left out).
  pub archive: bool,
  /// Its documents.
  pub documents: bool,
  /// Its passages in the conversation history.
  pub history: bool,
  /// Its checkpoints (what `/undo` and `/rewind` put back).
  pub checkpoints: bool,
}

/// Where conversations live.
pub struct Store {
  root: PathBuf,
}

impl Store {
  pub fn new(root: impl Into<PathBuf>) -> Store {
    Store { root: root.into() }
  }

  /// The store in chook's data dir, if the system has one.
  pub fn open() -> Option<Store> {
    config::data_dir().map(Store::new)
  }

  pub fn root(&self) -> &Path {
    &self.root
  }

  fn conversations(&self) -> PathBuf {
    self.root.join("conversations")
  }

  fn last_path(&self) -> PathBuf {
    self.root.join("last.json")
  }

  /// Picks a file name from the creation time and reserves it, so two
  /// chook processes started in the same second never share a file.
  fn reserve_id(&self, created: &DateTime<Local>) -> Result<String> {
    let base = created.format("%Y-%m-%d_%H-%M-%S").to_string();
    for n in 1..1000 {
      let id = if n == 1 {
        base.clone()
      } else {
        format!("{base}-{n}")
      };
      let path = self.conversations().join(format!("{id}.json"));
      match OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(_) => return Ok(id),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
        Err(e) => {
          return Err(e)
            .with_context(|| format!("cannot create {}", path.display()));
        }
      }
    }
    anyhow::bail!("too many conversations started at {base}")
  }

  /// Gives a conversation that has none its id now, before its first
  /// save (its documents are stored under it), without writing it.
  pub fn reserve(&self, conv: &mut Conversation) -> Result<String> {
    if let Some(id) = &conv.id {
      return Ok(id.clone());
    }
    let dir = self.conversations();
    fs::create_dir_all(&dir)
      .with_context(|| format!("cannot create {}", dir.display()))?;
    let id = self.reserve_id(&conv.created)?;
    conv.id = Some(id.clone());
    Ok(id)
  }

  /// Writes the conversation and makes it the latest one. Assigns an id on
  /// the first save. Returns the file written.
  pub fn save(&self, conv: &mut Conversation) -> Result<PathBuf> {
    let id = self.prepare(conv)?;
    self.write(&id, conv)
  }

  /// What [`Store::save`] does before writing: the time of the save, and
  /// the id on the first save.
  fn prepare(&self, conv: &mut Conversation) -> Result<String> {
    let dir = self.conversations();
    fs::create_dir_all(&dir)
      .with_context(|| format!("cannot create {}", dir.display()))?;
    conv.updated = Local::now();
    match &conv.id {
      Some(id) => Ok(id.clone()),
      None => {
        let id = self.reserve_id(&conv.created)?;
        conv.id = Some(id.clone());
        Ok(id)
      }
    }
  }

  /// Writes conversation `id` and makes it the latest one.
  fn write(&self, id: &str, conv: &Conversation) -> Result<PathBuf> {
    let json = serde_json::to_string_pretty(conv)?;
    let path = self.conversations().join(format!("{id}.json"));
    write_atomic(&path, &json)?;
    write_atomic(&self.last_path(), &json)?;
    Ok(path)
  }

  /// All saved conversations, the most recently saved first. Files that
  /// cannot be read are left out.
  pub fn list(&self) -> Result<Vec<Summary>> {
    self.list_with(&HashMap::new())
  }

  /// [`Store::list`], with `newer` in place of what the files say: the
  /// newest states a [`Saver`] was handed (see [`Saves::summaries`]),
  /// which need not be on disk yet. Only conversations with a file are
  /// listed, so a deleted one does not come back.
  pub fn list_with(
    &self,
    newer: &HashMap<String, Summary>,
  ) -> Result<Vec<Summary>> {
    let entries = match fs::read_dir(self.conversations()) {
      Ok(entries) => entries,
      Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
      Err(e) => return Err(e).context("cannot read saved conversations"),
    };
    let mut list: Vec<Summary> = entries
      .filter_map(|e| e.ok().map(|e| e.path()))
      .filter(|p| p.extension().is_some_and(|x| x == "json"))
      .filter_map(|path| {
        let id = path.file_stem()?.to_str()?.to_string();
        if let Some(s) = newer.get(&id) {
          return Some(s.clone());
        }
        let text = fs::read_to_string(&path).ok()?;
        let conv: Conversation = serde_json::from_str(&text).ok()?;
        Some(Summary::of(id, &conv))
      })
      .collect();
    // Newest first; the id (a timestamp) breaks ties.
    list.sort_by(|a, b| b.updated.cmp(&a.updated).then(b.id.cmp(&a.id)));
    Ok(list)
  }

  /// The conversation saved as `<id>.json`. Later saves go to the same
  /// file.
  pub fn load(&self, id: &str) -> Result<Conversation> {
    if !plain_id(id) {
      anyhow::bail!(
        "`{id}` is not the ID of a saved conversation; `chook --resume` \
         lists them"
      );
    }
    let path = self.conversations().join(format!("{id}.json"));
    let text = match fs::read_to_string(&path) {
      Ok(text) => text,
      Err(e) if e.kind() == ErrorKind::NotFound => anyhow::bail!(
        "there is no saved conversation `{id}`; `chook --resume` lists them"
      ),
      Err(e) => {
        return Err(e)
          .with_context(|| format!("cannot read {}", path.display()));
      }
    };
    let mut conv: Conversation =
      serde_json::from_str(&text).with_context(|| {
        format!("{} is not a saved conversation", path.display())
      })?;
    conv.id = Some(id.to_string());
    Ok(conv)
  }

  /// Deletes the saved conversation `id` with everything that belongs to
  /// it: its archive, its documents, its passages in the conversation
  /// history and its checkpoints (its task list is part of its file).
  /// Fails when another chook process has it open.
  pub fn delete(&self, id: &str) -> Result<Deleted> {
    // The same check as for loading: an id, not a path.
    let conv = self.load(id)?;
    let archive = crate::context::archive::dir_for(&self.root, id);
    if archive.is_dir() {
      let open = crate::retrieval::store::open_database(
        &archive,
        true,
        std::time::Duration::from_millis(200),
      );
      if open.is_err() {
        anyhow::bail!(
          "conversation `{id}` is open in another chook session; end it \
           there first"
        );
      }
    }
    let path = self.conversations().join(format!("{id}.json"));
    fs::remove_file(&path)
      .with_context(|| format!("cannot delete {}", path.display()))?;
    // `chook -c` must not bring it back.
    if let Ok(text) = fs::read_to_string(self.last_path())
      && let Ok(last) = serde_json::from_str::<Conversation>(&text)
      && last.created == conv.created
      && last.messages == conv.messages
    {
      let _ = fs::remove_file(self.last_path());
    }
    let mut out = Deleted {
      title: conv.title(),
      ..Deleted::default()
    };
    if archive.is_dir() {
      out.archive = crate::retrieval::sweep::remove(&archive).is_ok();
    }
    let docs = self
      .root
      .join(crate::documents::store::DIR_NAME)
      .join("conversations")
      .join(id);
    if docs.is_dir() {
      out.documents = crate::retrieval::sweep::remove(&docs).is_ok();
    }
    out.history = crate::context::history::remove_conversation(&self.root, id)
      .unwrap_or(false);
    let checkpoints =
      crate::checkpoints::Recorder::dir_for(&self.conversations(), id);
    if checkpoints.is_dir() {
      out.checkpoints = crate::retrieval::sweep::remove(&checkpoints).is_ok();
    }
    Ok(out)
  }

  /// The provider and model of saved conversation `id`. Reads only
  /// those two fields: a long conversation is megabytes.
  pub fn head(&self, id: &str) -> Option<(String, String)> {
    if !plain_id(id) {
      return None;
    }
    let path = self.conversations().join(format!("{id}.json"));
    read_head(&path)
  }

  /// The provider and model of the latest conversation (see
  /// [`Store::load_last`]).
  pub fn last_head(&self) -> Option<(String, String)> {
    if let Some(head) = read_head(&self.last_path()) {
      return Some(head);
    }
    let conv = self.load_last().ok()??;
    Some((conv.provider, conv.model))
  }

  /// The most recently saved conversation: `last.json`, or if that is
  /// missing or unreadable, the newest file in `conversations/`.
  pub fn load_last(&self) -> Result<Option<Conversation>> {
    if let Ok(text) = fs::read_to_string(self.last_path())
      && let Ok(conv) = serde_json::from_str(&text)
    {
      return Ok(Some(conv));
    }
    let entries = match fs::read_dir(self.conversations()) {
      Ok(entries) => entries,
      Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
      Err(e) => return Err(e).context("cannot read saved conversations"),
    };
    let mut files: Vec<PathBuf> = entries
      .filter_map(|e| e.ok().map(|e| e.path()))
      .filter(|p| p.extension().is_some_and(|x| x == "json"))
      .collect();
    // Names are timestamps, so the newest sorts last.
    files.sort();
    for path in files.iter().rev() {
      let parsed = fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok());
      if let Some(conv) = parsed {
        return Ok(Some(conv));
      }
    }
    Ok(None)
  }
}

/// An id of a saved conversation, not a path.
fn plain_id(id: &str) -> bool {
  !id.is_empty()
    && !id.starts_with('.')
    && !id.contains(['/', '\\', ':'])
    && !id.contains(char::is_whitespace)
}

/// Saves conversations on a thread of its own (see the module docs). Of
/// the states of a conversation handed over while an earlier one was
/// written, only the newest is written. Dropping it waits until
/// everything handed over is on disk.
pub struct Saver {
  root: PathBuf,
  queue: std::sync::Arc<SaveQueue>,
  thread: Option<std::thread::JoinHandle<()>>,
  /// Runs before each write in the background (tests: a slow disk).
  before_write: Option<std::sync::Arc<dyn Fn() + Send + Sync>>,
}

#[derive(Default)]
struct SaveQueue {
  state: std::sync::Mutex<SaveState>,
  changed: std::sync::Condvar,
}

#[derive(Default)]
struct SaveState {
  /// Conversations waiting to be written, by id, oldest first.
  waiting: Vec<(String, Box<Conversation>)>,
  /// The one being written.
  writing: Option<String>,
  /// The newest state handed over of each conversation, as listed.
  handed: HashMap<String, Summary>,
  /// The saver is dropped: the thread ends once nothing waits.
  closing: bool,
  /// The last failure, not reported yet.
  failed: Option<String>,
}

impl Saver {
  pub fn new(store: &Store) -> Saver {
    Saver {
      root: store.root.clone(),
      queue: Default::default(),
      thread: None,
      before_write: None,
    }
  }

  /// Gives the conversation its save time (and on its first save its id)
  /// and has it written. Fails when the id cannot be reserved, or with
  /// what an earlier write in the background failed with.
  pub fn save(&mut self, conv: &mut Conversation) -> Result<()> {
    let store = Store::new(&self.root);
    let id = store.prepare(conv)?;
    let copy = Box::new(conv.clone());
    let summary = Summary::of(id.clone(), conv);
    let failed = {
      let mut st = self.lock();
      st.handed.insert(id.clone(), summary);
      match st.waiting.iter_mut().find(|(w, _)| *w == id) {
        Some((_, waiting)) => *waiting = copy,
        None => st.waiting.push((id, copy)),
      }
      st.failed.take()
    };
    self.queue.changed.notify_all();
    if self.thread.is_none() {
      let queue = std::sync::Arc::clone(&self.queue);
      let before = self.before_write.clone();
      let spawned = std::thread::Builder::new()
        .name("chook-save".into())
        .spawn(move || write_forever(&store, &queue, before.as_deref()));
      match spawned {
        Ok(t) => self.thread = Some(t),
        // No thread: written here, as before.
        Err(_) => self.write_waiting(&Store::new(&self.root)),
      }
    }
    match failed {
      Some(why) => Err(anyhow::anyhow!(why)),
      None => Ok(()),
    }
  }

  /// Waits until everything handed over is written (before the files are
  /// read, and at the end).
  pub fn flush(&self) {
    if self.thread.is_none() {
      return;
    }
    let mut st = self.lock();
    while !st.waiting.is_empty() || st.writing.is_some() {
      st = self
        .queue
        .changed
        .wait(st)
        .unwrap_or_else(|e| e.into_inner());
    }
  }

  fn lock(&self) -> std::sync::MutexGuard<'_, SaveState> {
    self.queue.state.lock().unwrap_or_else(|e| e.into_inner())
  }

  /// A view for other threads: what was handed over, and a wait for one
  /// conversation's write.
  pub fn view(&self) -> Saves {
    Saves {
      queue: std::sync::Arc::clone(&self.queue),
    }
  }

  fn write_waiting(&self, store: &Store) {
    let waiting = std::mem::take(&mut self.lock().waiting);
    for (id, conv) in waiting {
      if let Err(e) = store.write(&id, &conv) {
        self.lock().failed = Some(format!("{e:#}"));
      }
    }
  }
}

/// What a [`Saver`] was handed, seen from another thread (see
/// [`Saver::view`]). Cheap to clone.
#[derive(Clone)]
pub struct Saves {
  queue: std::sync::Arc<SaveQueue>,
}

impl Saves {
  fn lock(&self) -> std::sync::MutexGuard<'_, SaveState> {
    self.queue.state.lock().unwrap_or_else(|e| e.into_inner())
  }

  /// The newest state handed over of each conversation this session
  /// saved, as [`Store::list_with`] takes it; never waits for the disk.
  pub fn summaries(&self) -> HashMap<String, Summary> {
    self.lock().handed.clone()
  }

  /// Waits until no state of conversation `id` waits to be written or is
  /// being written (before its files are deleted). Other conversations'
  /// writes are not waited for.
  pub fn flush_id(&self, id: &str) {
    let mut st = self.lock();
    while st.writing.as_deref() == Some(id)
      || st.waiting.iter().any(|(w, _)| w == id)
    {
      st = self
        .queue
        .changed
        .wait(st)
        .unwrap_or_else(|e| e.into_inner());
    }
  }

  /// Forgets what was handed over of `id` (it was deleted).
  pub fn forget(&self, id: &str) {
    self.lock().handed.remove(id);
  }
}

impl Drop for Saver {
  fn drop(&mut self) {
    self.lock().closing = true;
    self.queue.changed.notify_all();
    if let Some(t) = self.thread.take() {
      let _ = t.join();
    }
  }
}

/// The saver's thread: writes what waits, oldest first, until the saver
/// is dropped and nothing waits any more.
fn write_forever(
  store: &Store,
  queue: &SaveQueue,
  before: Option<&(dyn Fn() + Send + Sync)>,
) {
  let lock = || queue.state.lock().unwrap_or_else(|e| e.into_inner());
  loop {
    let next = {
      let mut st = lock();
      loop {
        if !st.waiting.is_empty() {
          let next = st.waiting.remove(0);
          st.writing = Some(next.0.clone());
          break Some(next);
        }
        if st.closing {
          break None;
        }
        st = queue.changed.wait(st).unwrap_or_else(|e| e.into_inner());
      }
    };
    let Some((id, conv)) = next else {
      return;
    };
    if let Some(f) = before {
      f();
    }
    let result = store.write(&id, &conv);
    let mut st = lock();
    st.writing = None;
    if let Err(e) = result {
      st.failed = Some(format!("{e:#}"));
    }
    drop(st);
    queue.changed.notify_all();
  }
}

/// The provider and model of the latest saved conversation.
pub fn last_head() -> Option<(String, String)> {
  Store::open()?.last_head()
}

/// The provider and model of the saved conversation `id`.
pub fn head_of(id: &str) -> Option<(String, String)> {
  Store::open()?.head(id)
}

/// The provider and model of the conversation file at `path`.
fn read_head(path: &Path) -> Option<(String, String)> {
  #[derive(Deserialize)]
  struct Head {
    provider: String,
    model: String,
  }
  let text = fs::read_to_string(path).ok()?;
  let head: Head = serde_json::from_str(&text).ok()?;
  Some((head.provider, head.model))
}

/// Writes via a temporary file and a rename, so a crash never leaves a
/// half-written conversation behind.
fn write_atomic(path: &Path, text: &str) -> Result<()> {
  crate::scratch::atomic_write(path, text.as_bytes())
    .with_context(|| format!("cannot write {}", path.display()))
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::sync::atomic::{AtomicUsize, Ordering};

  /// A fresh, empty directory under the system temp dir.
  struct TempDir(PathBuf);

  impl TempDir {
    fn new() -> TempDir {
      static N: AtomicUsize = AtomicUsize::new(0);
      let dir = std::env::temp_dir().join(format!(
        "chook-test-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
      ));
      let _ = fs::remove_dir_all(&dir);
      fs::create_dir_all(&dir).unwrap();
      TempDir(dir)
    }
  }

  impl Drop for TempDir {
    fn drop(&mut self) {
      let _ = fs::remove_dir_all(&self.0);
    }
  }

  fn sample(model: &str) -> Conversation {
    let mut conv = Conversation::new("acme", model, Some("be brief".into()));
    conv.messages.push(Entry::user("hi"));
    conv.messages.push(Entry::assistant("hello", model, false));
    conv
  }

  #[test]
  fn save_and_load_round_trip() {
    let tmp = TempDir::new();
    let store = Store::new(&tmp.0);
    let mut conv = sample("gemini");
    let path = store.save(&mut conv).unwrap();
    assert!(path.starts_with(tmp.0.join("conversations")));
    assert!(conv.id.is_some());
    let back = store.load_last().unwrap().unwrap();
    assert_eq!(back, conv);
    let file: Conversation =
      serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(file, conv);
  }

  #[test]
  fn a_slow_disk_does_not_hold_up_saving() {
    use std::sync::mpsc;
    let tmp = TempDir::new();
    let store = Store::new(&tmp.0);
    // Each write waits for a go, as on a disk where a flush takes
    // seconds; a save used to wait for both files to be flushed.
    let (go, wait) = mpsc::channel::<()>();
    let (entered, writing) = mpsc::channel::<()>();
    let wait = std::sync::Mutex::new(wait);
    let entered = std::sync::Mutex::new(entered);
    let writes = std::sync::Arc::new(AtomicUsize::new(0));
    let counted = std::sync::Arc::clone(&writes);
    let mut saver = Saver::new(&store);
    saver.before_write = Some(std::sync::Arc::new(move || {
      entered.lock().unwrap().send(()).unwrap();
      wait.lock().unwrap().recv().unwrap();
      counted.fetch_add(1, Ordering::SeqCst);
    }));
    let mut conv = sample("m1");
    let start = std::time::Instant::now();
    saver.save(&mut conv).unwrap();
    let id = conv.id.clone().expect("an id at once");
    writing.recv().unwrap();
    // While the first write waits, two more saves: only the newest of
    // them is written.
    conv.messages.push(Entry::user("second"));
    saver.save(&mut conv).unwrap();
    conv.messages.push(Entry::user("third"));
    saver.save(&mut conv).unwrap();
    assert!(start.elapsed() < std::time::Duration::from_secs(5));
    go.send(()).unwrap();
    writing.recv().unwrap();
    go.send(()).unwrap();
    saver.flush();
    assert_eq!(writes.load(Ordering::SeqCst), 2);
    let back = store.load(&id).unwrap();
    assert_eq!(back.messages.len(), conv.messages.len());
    assert_eq!(store.load_last().unwrap().unwrap().messages.len(), 4);
    // Dropping it writes what waits.
    let mut saver = Saver::new(&store);
    conv.messages.push(Entry::user("fourth"));
    saver.save(&mut conv).unwrap();
    drop(saver);
    assert_eq!(store.load(&id).unwrap().messages.len(), 5);
  }

  #[test]
  fn a_list_shows_what_waits_for_a_slow_disk() {
    use std::sync::mpsc;
    let tmp = TempDir::new();
    let store = Store::new(&tmp.0);
    let mut other = sample("m0");
    store.save(&mut other).unwrap();
    let (go, wait) = mpsc::channel::<()>();
    let wait = std::sync::Mutex::new(wait);
    let mut saver = Saver::new(&store);
    saver.before_write = Some(std::sync::Arc::new(move || {
      wait.lock().unwrap().recv().unwrap();
    }));
    let saves = saver.view();
    let mut conv = sample("m1");
    conv.title = Some("first".into());
    saver.save(&mut conv).unwrap();
    let id = conv.id.clone().unwrap();
    conv.title = Some("renamed".into());
    conv.messages.push(Entry::user("more"));
    saver.save(&mut conv).unwrap();
    // Nothing is written yet: the list has the newest state anyway,
    // without waiting.
    let list = store.list_with(&saves.summaries()).unwrap();
    let found = list.iter().find(|s| s.id == id).expect("listed");
    assert_eq!(found.title, "renamed");
    assert_eq!(found.messages, 3);
    assert!(list.iter().any(|s| Some(&s.id) == other.id.as_ref()));
    // A conversation whose file is gone is not listed again.
    let mut gone = saves.summaries();
    gone.insert("2000-01-01_00-00-00".into(), found.clone());
    let again = store.list_with(&gone).unwrap();
    assert!(!again.iter().any(|s| s.id == "2000-01-01_00-00-00"));
    // Waiting for one conversation's write waits for that one only.
    let other_id = other.id.clone().unwrap();
    saves.flush_id(&other_id);
    let waited = std::thread::spawn(move || saves.flush_id(&id));
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert!(!waited.is_finished(), "flush_id did not wait for the write");
    go.send(()).unwrap();
    go.send(()).unwrap();
    waited.join().unwrap();
    drop(saver);
  }

  #[test]
  fn the_model_of_a_conversation_is_read_without_the_rest() {
    let tmp = TempDir::new();
    let store = Store::new(&tmp.0);
    let mut conv = sample("m1");
    store.save(&mut conv).unwrap();
    let id = conv.id.unwrap();
    let head = Some(("acme".to_string(), "m1".to_string()));
    assert_eq!(store.head(&id), head);
    assert_eq!(store.head("../x"), None);
    assert_eq!(store.head("missing"), None);
  }

  #[test]
  fn empty_store_has_no_last() {
    let tmp = TempDir::new();
    assert!(Store::new(&tmp.0).load_last().unwrap().is_none());
  }

  #[test]
  fn last_is_the_most_recently_saved() {
    let tmp = TempDir::new();
    let store = Store::new(&tmp.0);
    let mut a = sample("a");
    let mut b = sample("b");
    store.save(&mut a).unwrap();
    store.save(&mut b).unwrap();
    assert_eq!(store.load_last().unwrap().unwrap().model, "b");
    // Saving `a` again (a continued conversation) makes it the latest,
    // and keeps its file.
    let id = a.id.clone();
    a.messages.push(Entry::user("more"));
    store.save(&mut a).unwrap();
    assert_eq!(a.id, id);
    let last = store.load_last().unwrap().unwrap();
    assert_eq!(last.model, "a");
    assert_eq!(last.messages.len(), 3);
  }

  #[test]
  fn the_head_of_the_latest_conversation() {
    let tmp = TempDir::new();
    let store = Store::new(&tmp.0);
    assert_eq!(store.last_head(), None);
    store.save(&mut sample("mistral-small")).unwrap();
    let head = Some(("acme".to_string(), "mistral-small".to_string()));
    assert_eq!(store.last_head(), head);
    // Without last.json: the newest conversation file.
    std::fs::remove_file(store.last_path()).unwrap();
    assert_eq!(store.last_head(), head);
  }

  #[test]
  fn same_second_gets_distinct_files() {
    let tmp = TempDir::new();
    let store = Store::new(&tmp.0);
    let mut a = sample("a");
    let mut b = sample("b");
    b.created = a.created;
    store.save(&mut a).unwrap();
    store.save(&mut b).unwrap();
    assert_ne!(a.id, b.id);
    let count = fs::read_dir(tmp.0.join("conversations")).unwrap().count();
    assert_eq!(count, 2);
  }

  /// How many conversations each racer starts.
  const RACE_EACH: usize = 20;

  /// Starts [`RACE_EACH`] conversations created at `at` in `root`, the
  /// models named `{tag}-{n}`, all at once with whoever else does.
  fn race(root: &Path, at: DateTime<Local>, tag: &str) {
    let store = Store::new(root);
    for n in 0..RACE_EACH {
      let mut conv = sample(&format!("{tag}-{n}"));
      conv.created = at;
      store.save(&mut conv).unwrap();
    }
  }

  /// Every conversation started in `root` has a file of its own: none was
  /// lost to another started in the same second.
  fn check_race(root: &Path, tags: &[String]) {
    let store = Store::new(root);
    let list = store.list().unwrap();
    let mut models: Vec<String> = list
      .iter()
      .map(|s| store.load(&s.id).unwrap().model)
      .collect();
    models.sort();
    let mut want: Vec<String> = tags
      .iter()
      .flat_map(|t| (0..RACE_EACH).map(move |n| format!("{t}-{n}")))
      .collect();
    want.sort();
    assert_eq!(models, want);
  }

  #[test]
  fn threads_starting_in_the_same_second_lose_nothing() {
    let tmp = TempDir::new();
    let at = Local::now();
    let tags: Vec<String> = (0..8).map(|t| format!("t{t}")).collect();
    let start = std::sync::Arc::new(std::sync::Barrier::new(tags.len()));
    let racers: Vec<_> = tags
      .iter()
      .map(|tag| {
        let (root, tag) = (tmp.0.clone(), tag.clone());
        let start = std::sync::Arc::clone(&start);
        std::thread::spawn(move || {
          start.wait();
          race(&root, at, &tag);
        })
      })
      .collect();
    for r in racers {
      r.join().unwrap();
    }
    check_race(&tmp.0, &tags);
  }

  /// The other side of the test below: a separate process that races
  /// when it is given a store to race in, and does nothing otherwise.
  #[test]
  fn race_in_another_process() {
    let (Ok(root), Ok(at), Ok(tag), Ok(go)) = (
      std::env::var("CHOOK_TEST_RACE_ROOT"),
      std::env::var("CHOOK_TEST_RACE_AT"),
      std::env::var("CHOOK_TEST_RACE_TAG"),
      std::env::var("CHOOK_TEST_RACE_GO"),
    ) else {
      return;
    };
    let at = DateTime::parse_from_rfc3339(&at).unwrap();
    // Both processes start at the same moment, not when each got going.
    let go = std::time::UNIX_EPOCH
      + std::time::Duration::from_millis(go.parse().unwrap());
    while std::time::SystemTime::now() < go {
      std::hint::spin_loop();
    }
    race(Path::new(&root), at.with_timezone(&Local), &tag);
  }

  #[test]
  fn processes_starting_in_the_same_second_lose_nothing() {
    let tmp = TempDir::new();
    let at = Local::now().to_rfc3339();
    let go = std::time::SystemTime::now()
      .duration_since(std::time::UNIX_EPOCH)
      .unwrap()
      + std::time::Duration::from_millis(500);
    let tags: Vec<String> = (0..2).map(|p| format!("p{p}")).collect();
    let me = std::env::current_exe().unwrap();
    let racers: Vec<_> = tags
      .iter()
      .map(|tag| {
        std::process::Command::new(&me)
          .args(["--exact", "store::tests::race_in_another_process"])
          .args(["--test-threads", "1"])
          .env("CHOOK_TEST_RACE_ROOT", &tmp.0)
          .env("CHOOK_TEST_RACE_AT", &at)
          .env("CHOOK_TEST_RACE_TAG", tag)
          .env("CHOOK_TEST_RACE_GO", go.as_millis().to_string())
          .stdout(std::process::Stdio::null())
          .spawn()
          .unwrap()
      })
      .collect();
    for mut r in racers {
      assert!(r.wait().unwrap().success());
    }
    check_race(&tmp.0, &tags);
  }

  #[test]
  fn falls_back_to_newest_file_without_last_json() {
    let tmp = TempDir::new();
    let store = Store::new(&tmp.0);
    let mut old = sample("old");
    old.created -= chrono::Duration::hours(1);
    let mut new = sample("new");
    store.save(&mut new).unwrap();
    store.save(&mut old).unwrap();
    fs::remove_file(tmp.0.join("last.json")).unwrap();
    assert_eq!(store.load_last().unwrap().unwrap().model, "new");
  }

  #[test]
  fn stopped_answer_is_marked_for_the_model() {
    let entry = Entry::assistant("half an ans", "m", true);
    assert_eq!(
      entry.to_message().content,
      format!("half an ans\n\n{STOPPED_MARK}")
    );
    let mut conv = sample("m");
    conv.messages.push(entry);
    let req = conv.request();
    assert_eq!(req[0], Message::new("system", "be brief"));
    assert_eq!(req.len(), 4);
    assert!(conv.to_markdown().contains(&format!("*{STOPPED_MARK}*")));
  }

  #[test]
  fn attachments_are_saved_with_the_conversation() {
    use crate::attach::{Content, from_bytes, samples};
    let tmp = TempDir::new();
    let store = Store::new(&tmp.0);
    let mut conv = Conversation::new("acme", "claude-opus-5-5", None);
    let image = from_bytes("shot.png", &samples::png(40, 30)).unwrap();
    let text = from_bytes("notes.md", b"# hi\n").unwrap();
    conv
      .messages
      .push(Entry::user_with("look", vec![image.clone(), text]));
    conv.messages.push(Entry::tool_calls(
      "",
      "m",
      vec![ToolCall {
        id: "c1".into(),
        name: "read_file".into(),
        arguments: r#"{"path":"a.png"}"#.into(),
      }],
    ));
    conv.messages.push(
      Entry::tool_result("c1", "`a.png` is an image.")
        .with_attachments(vec![image.clone()]),
    );
    store.save(&mut conv).unwrap();
    // The file holds the image itself, not a path that may be gone.
    let id = conv.id.clone().unwrap();
    let saved = fs::read_to_string(
      tmp.0.join("conversations").join(format!("{id}.json")),
    )
    .unwrap();
    let Content::Image { data, .. } = &image.content else {
      panic!()
    };
    assert!(saved.contains(data.as_str()));
    assert!(!saved.contains("/tmp"), "no paths are kept");
    let back = store.load(&id).unwrap();
    assert_eq!(back, conv);
    assert_eq!(back.messages[0].attachments.len(), 2);
    // ... and they go to the model again on the next request.
    let req = back.request();
    assert_eq!(req[0].attachments, back.messages[0].attachments);
    assert_eq!(req[2].attachments, vec![image.clone()]);
    // Without tools the tool result's image goes with its text.
    let flat = back.request_without_tools();
    assert_eq!(flat[2].role, "user");
    assert_eq!(flat[2].attachments, vec![image]);
    let md = back.to_markdown();
    assert!(md.contains("*Attached:* shot.png, 40×30"), "{md}");
    assert!(md.contains("*Attached:* notes.md, 1 line"), "{md}");
  }

  #[test]
  fn a_question_of_only_files_is_named_after_the_first() {
    let mut conv = Conversation::new("acme", "m", None);
    let text = crate::attach::from_bytes("report.csv", b"a,b\n").unwrap();
    conv.messages.push(Entry::user_with("", vec![text]));
    assert_eq!(conv.title(), "report.csv");
  }

  fn agent_conversation() -> Conversation {
    let mut conv = Conversation::new("acme", "m", None);
    conv.messages.push(Entry::user("fix it"));
    let calls = vec![
      ToolCall {
        id: "c1".into(),
        name: "read_file".into(),
        arguments: r#"{"path":"a.txt"}"#.into(),
      },
      ToolCall {
        id: "c2".into(),
        name: "list_files".into(),
        arguments: "{}".into(),
      },
    ];
    conv.messages.push(Entry::tool_calls("", "m", calls));
    conv.messages.push(Entry::tool_result("c1", "hello"));
    conv.messages.push(Entry::tool_result("c2", "a.txt"));
    conv.messages.push(Entry::assistant("done", "m", false));
    conv
  }

  #[test]
  fn tool_calls_round_trip_through_the_store() {
    let tmp = TempDir::new();
    let store = Store::new(&tmp.0);
    let mut conv = agent_conversation();
    store.save(&mut conv).unwrap();
    let back = store.load_last().unwrap().unwrap();
    assert_eq!(back, conv);
    let req = back.request();
    assert_eq!(req[1].tool_calls.as_ref().unwrap()[1].name, "list_files");
    assert_eq!(req[2].role, "tool");
    assert_eq!(req[2].tool_call_id.as_deref(), Some("c1"));
    assert_eq!(back.last_answer().unwrap().content, "done");
  }

  #[test]
  fn claude_blocks_and_failed_results_round_trip() {
    let blocks = serde_json::json!([
      {"type": "thinking", "thinking": "", "signature": "s1"},
      {"type": "tool_use", "id": "t1", "name": "read_file",
       "input": {"path": "x"}},
    ]);
    let tmp = TempDir::new();
    let store = Store::new(&tmp.0);
    let mut conv = Conversation::new("anthropic", "claude-opus-5-5", None);
    conv.messages.push(Entry::user("go"));
    let call = ToolCall {
      id: "t1".into(),
      name: "read_file".into(),
      arguments: r#"{"path":"x"}"#.into(),
    };
    conv.messages.push(
      Entry::tool_calls("", "claude-opus-5-5", vec![call])
        .with_blocks(Some(blocks.clone())),
    );
    conv
      .messages
      .push(Entry::tool_result("t1", "no such file").failed(true));
    let answer = serde_json::json!([{"type": "text", "text": "done"}]);
    conv.messages.push(
      Entry::assistant("done", "claude-opus-5-5", false)
        .with_blocks(Some(answer)),
    );
    store.save(&mut conv).unwrap();
    let back = store.load_last().unwrap().unwrap();
    assert_eq!(back, conv);
    let req = back.request();
    assert_eq!(req[1].blocks.as_ref(), Some(&blocks));
    assert!(req[2].is_error);
    assert!(req[3].blocks.is_some());
    // Rewriting tool calls as text changes what the thinking was bound
    // to, so no blocks at all go out then.
    assert!(
      back
        .request_without_tools()
        .iter()
        .all(|m| m.blocks.is_none())
    );
    // A stopped answer keeps no (incomplete) blocks.
    let stopped = Entry::assistant("half", "m", true)
      .with_blocks(Some(serde_json::json!([])));
    assert_eq!(stopped.blocks, None);
  }

  #[test]
  fn plain_chat_keeps_its_blocks_without_tools() {
    let mut conv = Conversation::new("anthropic", "claude-opus-5-5", None);
    conv.messages.push(Entry::user("hi"));
    let blocks = serde_json::json!([
      {"type": "thinking", "thinking": "", "signature": "s"},
      {"type": "text", "text": "hello"},
    ]);
    conv.messages.push(
      Entry::assistant("hello", "claude-opus-5-5", false)
        .with_blocks(Some(blocks.clone())),
    );
    let req = conv.request_without_tools();
    assert_eq!(req[1].blocks.as_ref(), Some(&blocks));
  }

  #[test]
  fn old_conversations_still_load() {
    // Written before agent mode existed: plain role and content only.
    let old = r#"{
      "id": "2026-01-02_03-04-05",
      "created": "2026-01-02T03:04:05+01:00",
      "updated": "2026-01-02T03:05:00+01:00",
      "provider": "acme",
      "model": "m",
      "system": null,
      "messages": [
        {"role": "user", "content": "hi"},
        {"role": "assistant", "content": "hello", "model": "m"},
        {"role": "assistant", "content": "half", "model": "m",
         "interrupted": true}
      ]
    }"#;
    let conv: Conversation = serde_json::from_str(old).unwrap();
    assert_eq!(conv.messages.len(), 3);
    assert!(conv.messages.iter().all(|e| e.tool_calls.is_none()));
    let json = serde_json::to_value(&conv).unwrap();
    assert!(json["messages"][0].get("tool_calls").is_none());
    assert!(json["messages"][0].get("tool_call_id").is_none());
    let req = serde_json::to_value(conv.request()).unwrap();
    assert_eq!(req[0], serde_json::json!({"role": "user", "content": "hi"}));
  }

  #[test]
  fn tool_history_becomes_text_without_tools() {
    let req = agent_conversation().request_without_tools();
    let roles: Vec<&str> = req.iter().map(|m| m.role.as_str()).collect();
    assert_eq!(roles, ["user", "assistant", "user", "assistant"]);
    assert!(req.iter().all(|m| m.tool_calls.is_none()));
    assert!(req.iter().all(|m| m.tool_call_id.is_none()));
    assert!(
      req[1]
        .content
        .contains(r#"[called tool read_file with {"path":"a.txt"}]"#)
    );
    assert_eq!(
      req[2].content,
      "[result of read_file]\nhello\n\n[result of list_files]\na.txt"
    );
    let md = agent_conversation().to_markdown();
    assert!(
      md.contains("*Called read_file* `{\"path\":\"a.txt\"}`"),
      "{md}"
    );
    assert!(
      md.contains("### Result of read_file\n\n```\nhello\n```"),
      "{md}"
    );
  }

  #[test]
  fn titles_come_from_the_first_question() {
    assert_eq!(
      title_from("  how do  I\tparse TOML?  "),
      "how do I parse TOML?"
    );
    assert_eq!(
      title_from("\n\nreview this\n\ndiff --git a b"),
      "review this"
    );
    let long = "word ".repeat(30);
    let t = title_from(&long);
    assert!(t.ends_with('…'), "{t}");
    assert_eq!(t.chars().count(), 60, "{t}");
    assert!(!t.contains(" …"), "no space before the ellipsis: {t}");
    assert_eq!(title_from("äöü ".repeat(40).as_str()).chars().count(), 60);
    assert_eq!(title_from(""), "");
    let mut conv = Conversation::new("acme", "m", None);
    assert_eq!(conv.title(), UNTITLED);
    conv.messages.push(Entry::user("  first question\nmore"));
    conv.messages.push(Entry::user("second"));
    assert_eq!(conv.title(), "first question");
    conv.title = Some("Renamed".into());
    assert_eq!(conv.title(), "Renamed");
    conv.title = Some("  ".into());
    assert_eq!(conv.title(), "first question");
  }

  #[test]
  fn relative_times() {
    use chrono::TimeZone;
    let now = Local.with_ymd_and_hms(2026, 11, 27, 15, 30, 0).unwrap();
    let ago = |m: i64| relative_time(now - chrono::Duration::minutes(m), now);
    assert_eq!(ago(0), "just now");
    assert_eq!(ago(-5), "just now", "a clock that went back");
    assert_eq!(ago(1), "1 min ago");
    assert_eq!(ago(59), "59 min ago");
    assert_eq!(ago(60), "1 h ago");
    assert_eq!(ago(15 * 60), "15 h ago", "earlier today");
    assert_eq!(ago(16 * 60), "yesterday");
    assert_eq!(ago(38 * 60), "yesterday");
    assert_eq!(ago(40 * 60), "2026-11-25");
    // Shortly after midnight, a few hours back is still "h ago".
    let early = Local.with_ymd_and_hms(2026, 11, 27, 1, 0, 0).unwrap();
    let late = Local.with_ymd_and_hms(2026, 11, 26, 22, 0, 0).unwrap();
    assert_eq!(relative_time(late, early), "3 h ago");
    let evening = Local.with_ymd_and_hms(2026, 11, 26, 18, 0, 0).unwrap();
    assert_eq!(relative_time(evening, early), "yesterday");
    let older = Local.with_ymd_and_hms(2026, 11, 26, 9, 0, 0).unwrap();
    assert_eq!(relative_time(older, early), "yesterday");
  }

  #[test]
  fn list_is_newest_first_with_titles_and_folders() {
    let tmp = TempDir::new();
    let store = Store::new(&tmp.0);
    assert!(store.list().unwrap().is_empty(), "no folder yet");
    let mut a = sample("old-model");
    a.title = Some("Parsing TOML".into());
    a.root = Some("/src/parser".into());
    let mut b = sample("new-model");
    b.root = Some("/src/web".into());
    store.save(&mut a).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(5));
    store.save(&mut b).unwrap();
    // A file from before titles and folders existed.
    let old = r#"{"id": "2020-01-01_00-00-00",
      "created": "2020-01-01T00:00:00+00:00",
      "updated": "2020-01-01T00:00:00+00:00",
      "provider": "acme", "model": "m",
      "messages": [{"role": "user", "content": "an old question"}]}"#;
    fs::write(tmp.0.join("conversations/2020-01-01_00-00-00.json"), old)
      .unwrap();
    fs::write(tmp.0.join("conversations/broken.json"), "{").unwrap();
    let list = store.list().unwrap();
    let ids: Vec<&str> = list.iter().map(|s| s.id.as_str()).collect();
    assert_eq!(
      ids,
      [
        b.id.as_deref().unwrap(),
        a.id.as_deref().unwrap(),
        "2020-01-01_00-00-00"
      ]
    );
    assert_eq!(list[0].title, "hi");
    assert_eq!(list[1].title, "Parsing TOML");
    assert_eq!(list[1].messages, 2);
    assert_eq!(list[1].model, "old-model");
    assert_eq!(list[2].title, "an old question");
    assert_eq!(list[2].root, None);
    assert_eq!(list[2].folder(), "");
    // Saving `a` again moves it to the top.
    a.messages.push(Entry::user("more"));
    std::thread::sleep(std::time::Duration::from_millis(5));
    store.save(&mut a).unwrap();
    assert_eq!(store.list().unwrap()[0].id, a.id.clone().unwrap());
    let list = store.list().unwrap();
    assert_eq!(list[1].search_text(), "/src/web /src/web");
  }

  #[test]
  fn details_line() {
    use chrono::TimeZone;
    let now = Local.with_ymd_and_hms(2026, 11, 27, 15, 30, 0).unwrap();
    let mut s = Summary {
      id: "x".into(),
      title: "t".into(),
      updated: now - chrono::Duration::hours(2),
      model: "gemini".into(),
      provider: "work".into(),
      messages: 1,
      root: Some("/srv/app".into()),
    };
    assert_eq!(
      s.details(now),
      "2 h ago · gemini · work · 1 message · /srv/app"
    );
    s.root = None;
    s.messages = 4;
    assert_eq!(s.details(now), "2 h ago · gemini · work · 4 messages");
    if let Some(home) = crate::paths::home_dir() {
      s.root = Some(home.join("proj").display().to_string());
      let sep = std::path::MAIN_SEPARATOR;
      assert_eq!(s.folder(), format!("~{sep}proj"));
      s.root = Some(home.display().to_string());
      assert_eq!(s.folder(), "~");
    }
  }

  #[test]
  fn load_by_id_keeps_saving_to_the_same_file() {
    let tmp = TempDir::new();
    let store = Store::new(&tmp.0);
    let mut a = sample("a");
    store.save(&mut a).unwrap();
    let mut b = sample("b");
    store.save(&mut b).unwrap();
    let id = a.id.clone().unwrap();
    let mut back = store.load(&id).unwrap();
    assert_eq!(back, a);
    back.messages.push(Entry::user("again"));
    let path = store.save(&mut back).unwrap();
    assert_eq!(path, tmp.0.join("conversations").join(format!("{id}.json")));
    assert_eq!(store.load_last().unwrap().unwrap().messages.len(), 3);
    for bad in ["../last", "a/b", "", ".hidden", "two words", "c:x"] {
      let e = store.load(bad).unwrap_err().to_string();
      assert!(e.contains("not the ID"), "{bad}: {e}");
    }
    let e = store.load("2001-01-01_00-00-00").unwrap_err().to_string();
    assert!(e.contains("no saved conversation"), "{e}");
  }

  #[test]
  fn markdown_names_who_said_what() {
    let md = sample("gemini").to_markdown();
    assert!(md.starts_with("# Conversation with gemini\n"));
    assert!(md.contains("- System prompt: be brief\n"));
    assert!(md.contains("\n## You\n\nhi\n"));
    assert!(md.contains("\n## gemini\n\nhello\n"));
  }
}
