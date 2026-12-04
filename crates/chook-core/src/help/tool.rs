//! The model's `chook_help` tool: the help's best sections for a
//! question about chook, and what is true of this installation. It only
//! reads, never asks, and is offered in every mode, the plain chat too
//! (see `Engine::tools_now`).

use serde::Deserialize;
use serde_json::{Value, json};

use super::install::{self, Session};
use crate::context::tools::Done;
use crate::memory::embed::Embedder;

/// The tool's name.
pub const NAME: &str = "chook_help";

/// Sections a call returns.
const SECTIONS: usize = 4;

/// The most of a section's text a call returns, in bytes.
const SECTION_BYTES: usize = 1800;

/// The line of the system prompt that sends questions about chook to
/// the tool.
pub const PROMPT: &str = "You run inside chook, a terminal and desktop \
  app for talking to LLMs. For questions about chook itself (how do I…, \
  where is…, what does … mean, chook's own messages and errors) call \
  chook_help and answer with the exact command, menu path or file it \
  gives, for this installation; do not guess. You cannot change chook's \
  settings yourself: tell the user the command or menu to use.";

pub fn is_tool(name: &str) -> bool {
  name == NAME
}

/// The tool's definition.
pub fn definition() -> Value {
  json!({
    "type": "function",
    "function": {
      "name": NAME,
      "description": "Search chook's own documentation (this program: \
        its slash commands, settings, files and folders, the desktop app, \
        its messages) and get the facts of this installation: version, \
        config file, data folder, the session's project, folders, \
        provider, model, mode and sandbox. Read-only.",
      "parameters": {
        "type": "object",
        "properties": {
          "query": {
            "type": "string",
            "description": "The question in plain words, e.g. \"add a \
              folder to the project\"."
          },
          "topic": {
            "type": "string",
            "description": "Optional: only one document, e.g. projects, \
              providers, permissions, memory, mcp, tui, desktop-app, \
              /help (the slash commands)."
          }
        },
        "required": ["query"]
      }
    }
  })
}

#[derive(Deserialize)]
struct Args {
  query: String,
  #[serde(default)]
  topic: Option<String>,
}

/// Runs a call with `arguments` (the model's JSON) for `session`, with
/// meaning search when `embedder` (the memory's local model) is ready.
pub fn run(
  arguments: &str,
  session: Option<&Session>,
  embedder: Option<&dyn Embedder>,
) -> Done {
  let args: Args = match serde_json::from_str(arguments) {
    Ok(a) => a,
    Err(e) => {
      let text = format!(
        "chook_help needs {{\"query\": \"...\"}} (and optionally \
         \"topic\"): {e}"
      );
      return Done {
        title: "chook_help".into(),
        detail: text.clone(),
        result: format!("Error: {text}"),
        failed: true,
      };
    }
  };
  let help = super::help();
  let topic = args.topic.as_deref().filter(|t| !t.trim().is_empty());
  let mut notes = Vec::new();
  if let Some(t) = topic
    && help.topic_docs(t).is_empty()
  {
    notes.push(format!(
      "(No document is called {t:?}; searched all of them. Documents: {}.)",
      help.topics().join(", ")
    ));
  }
  let found = help.search(&args.query, topic, SECTIONS, embedder);
  let n = found.len();
  let mut result = match super::render(&found, SECTION_BYTES) {
    Some(text) => format!(
      "chook's documentation, best matches for {:?} first:\n\n{text}",
      args.query
    ),
    None => format!(
      "No section of chook's documentation matches {:?}. Try other words, \
       or answer from what is below and say that the documentation does \
       not cover it.",
      args.query
    ),
  };
  for note in notes {
    result.push_str("\n\n");
    result.push_str(&note);
  }
  result.push_str("\n\n");
  result.push_str(&install::render(session));
  let mut title = format!("chook_help {:?}", args.query);
  if let Some(t) = topic {
    title.push_str(&format!(" in {t}"));
  }
  let detail = match found.first() {
    Some(f) => format!(
      "{n} section{}: {}",
      if n == 1 { "" } else { "s" },
      f.section.reference()
    ),
    None => "nothing found".to_string(),
  };
  Done {
    title,
    detail,
    result,
    failed: false,
  }
}
