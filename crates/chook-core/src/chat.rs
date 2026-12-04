//! One request to the model: the answer is streamed as events
//! (`request_started`, `reasoning_delta`, `assistant_delta`,
//! `request_finished`), the tool calls and token counts are collected in
//! the returned [`Turn`]. How it looks is up to the client.

use std::time::{Duration, Instant};

use anyhow::Result;
use chook_protocol::{Event, NoticeKind};
use serde_json::Value;

use crate::client::{
  Budget, Client, Event as Chunk, Message, Options, ToolCall,
};
use crate::config::Provider;
use crate::events::{Interrupt, SharedSink};

/// Everything a conversation needs, shared by one-shot and interactive use.
pub struct Session {
  pub client: Client,
  pub provider: Provider,
  pub model: String,
  pub system: Option<String>,
  /// Temperature, token limit, reasoning; the effort comes from
  /// [`Session::effort`].
  pub request: Options,
  /// The model was chosen on the command line (-m or CHOOK_MODEL), so a
  /// continued conversation keeps it instead of its own.
  pub model_given: bool,
  /// Like `model_given`, for the system prompt (-s).
  pub system_given: bool,
  /// The effort level asked for with `--effort` or in the config file,
  /// before it is fitted to a model.
  pub effort_wanted: Option<crate::effort::Effort>,
  /// The effort level in use: one the model takes, or None when the model
  /// takes none (nothing is sent then).
  pub effort: Option<crate::effort::Effort>,
  /// File tools, unless chook was started with `--chat`.
  pub agent: Option<crate::agent::Agent>,
  /// Custom commands and skills (see [`crate::custom_commands`]).
  pub custom: Option<std::sync::Arc<crate::custom_commands::Catalog>>,
  /// How the provider and model of the start were chosen (see
  /// [`crate::choice`]).
  pub chosen: crate::choice::StartModel,
}

impl Session {
  /// Fits the effort to the current model (after a start or a model
  /// switch): the level in use, else the one asked for, moved to a level
  /// the model takes; None for a model without levels.
  pub fn fit_effort(&mut self) {
    let levels = crate::models::info(&self.model).levels;
    self.effort = self
      .effort
      .or(self.effort_wanted)
      .and_then(|e| crate::effort::Effort::clamp(e, &levels));
  }

  /// The request options with the effort in use.
  pub fn request_options(&self) -> Options {
    Options {
      effort: self.effort,
      ..self.request.clone()
    }
  }
}

#[derive(Debug, Clone, Default)]
pub struct Turn {
  pub content: String,
  /// The reasoning the model showed, as text (OpenAI protocol).
  pub reasoning: String,
  pub interrupted: bool,
  pub prompt_tokens: Option<u64>,
  pub completion_tokens: Option<u64>,
  pub cost: Option<f64>,
  /// Prompt tokens that came from the provider's prompt cache.
  pub cache_read: Option<u64>,
  /// Prompt tokens written to the provider's prompt cache.
  pub cache_write: Option<u64>,
  pub budget: Budget,
  pub elapsed: Duration,
  /// Tools the model called; the answer is not finished until they ran.
  pub tool_calls: Vec<ToolCall>,
  /// Calls of `tool_calls` that cannot run (written as text and not
  /// fitting the tools): their ids and what the model is told instead.
  pub invalid: Vec<(String, String)>,
  /// The answer's content blocks as the Claude API sent them, to be kept
  /// with the conversation and sent back unchanged.
  pub blocks: Option<Value>,
  /// chook's estimate of the prompt tokens the attachments took (in the
  /// last request of the answer).
  pub attachment_tokens: Option<u64>,
  /// Web searches the provider ran inside the answer.
  pub searches: Vec<ProviderSearch>,
  /// The provider paused the answer (`pause_turn`); sending it back lets
  /// it go on.
  pub paused: bool,
}

/// A web search the provider ran inside an answer (Claude's server
/// tool, see [`crate::web::native`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProviderSearch {
  pub query: String,
  pub results: Vec<crate::web::search::Hit>,
  pub error: Option<String>,
}

impl Turn {
  /// Adds the tokens, cost and time of a later request of the same answer
  /// (agent mode sends one request per round of tool calls).
  pub fn add(&mut self, later: &Turn) {
    fn sum<T: std::ops::Add<Output = T>>(
      a: Option<T>,
      b: Option<T>,
    ) -> Option<T> {
      match (a, b) {
        (Some(a), Some(b)) => Some(a + b),
        (a, b) => a.or(b),
      }
    }
    self.prompt_tokens = sum(self.prompt_tokens, later.prompt_tokens);
    self.completion_tokens =
      sum(self.completion_tokens, later.completion_tokens);
    self.cost = sum(self.cost, later.cost);
    self.cache_read = sum(self.cache_read, later.cache_read);
    self.cache_write = sum(self.cache_write, later.cache_write);
    self.elapsed += later.elapsed;
    if later.attachment_tokens.is_some() {
      self.attachment_tokens = later.attachment_tokens;
    }
    self.interrupted |= later.interrupted;
    if self.budget.spend.is_none() {
      self.budget = later.budget.clone();
    }
  }

  /// Tokens, cost and time in the protocol's form.
  pub fn usage(&self) -> chook_protocol::Usage {
    chook_protocol::Usage {
      prompt_tokens: self.prompt_tokens,
      completion_tokens: self.completion_tokens,
      cache_read: self.cache_read,
      cache_write: self.cache_write,
      cost: self.cost,
      elapsed_ms: u64::try_from(self.elapsed.as_millis()).unwrap_or(u64::MAX),
      attachment_tokens: self.attachment_tokens,
    }
  }
}

/// A search the provider ran, as a tool line with its results.
fn show_provider_search(sink: &SharedSink, s: &ProviderSearch) {
  let title = crate::web::title(
    crate::web::SEARCH,
    &serde_json::json!({ "query": s.query }).to_string(),
  );
  let task = crate::events::Task::start(sink, crate::web::SEARCH, &title);
  sink.emit(Event::WebSearched {
    tool_id: Some(task.id().to_string()),
    query: s.query.clone(),
    via: "provider".into(),
    results: crate::web::results(&s.results),
    error: s.error.clone(),
  });
  let summary = provider_search_summary(&s.results, s.error.as_deref());
  task.finish(
    if s.error.is_some() {
      chook_protocol::Outcome::Failed
    } else {
      chook_protocol::Outcome::Done
    },
    Some(&title),
    Some(&format!("{summary} (by the provider)")),
  );
}

/// The line under a search: `5 results: docs.rs, github.com, ...`.
pub fn provider_search_summary(
  hits: &[crate::web::search::Hit],
  error: Option<&str>,
) -> String {
  if let Some(e) = error {
    return e.to_string();
  }
  let mut domains: Vec<String> = Vec::new();
  for r in crate::web::results(hits) {
    if !domains.contains(&r.domain) {
      domains.push(r.domain);
    }
  }
  let n = hits.len();
  let mut text = format!("{n} result{}", if n == 1 { "" } else { "s" });
  if !domains.is_empty() {
    let shown: Vec<&str> = domains.iter().take(4).map(String::as_str).collect();
    text.push_str(&format!(": {}", shown.join(", ")));
    if domains.len() > 4 {
      text.push_str(", …");
    }
  }
  text
}

/// chook's estimate of the prompt tokens the attachments of `messages`
/// take with `model`; None without attachments.
pub fn attachment_tokens(messages: &[Message], model: &str) -> Option<u64> {
  let vision = crate::models::info(model).vision != Some(false);
  let files: Vec<_> = messages.iter().flat_map(|m| &m.attachments).collect();
  (!files.is_empty())
    .then(|| files.iter().map(|a| a.tokens(model, vision)).sum())
}

/// Sends `messages` (offering `tools`, if any) with `request_opts` and
/// streams the answer to `sink`. Tool calls are collected in the returned
/// turn. `interrupt` stops the request; what arrived until then is kept.
pub async fn run_turn(
  session: &Session,
  messages: &[Message],
  tools: Option<&Value>,
  request_opts: &Options,
  sink: &SharedSink,
  interrupt: &Interrupt,
) -> Result<Turn> {
  let started = Instant::now();
  let mut turn = Turn::default();
  sink.emit(Event::RequestStarted {
    model: session.model.clone(),
  });
  let request =
    session
      .client
      .chat(&session.model, messages, tools, request_opts);
  tokio::pin!(request);
  let mut stream = tokio::select! {
    r = &mut request => match r {
      Ok(stream) => stream,
      Err(e) => {
        sink.emit(Event::RequestFinished { interrupted: false });
        return Err(e);
      }
    },
    _ = interrupt.wait() => {
      turn.interrupted = true;
      turn.elapsed = started.elapsed();
      sink.emit(Event::RequestFinished { interrupted: true });
      return Ok(turn);
    }
  };
  turn.budget = stream.budget.clone();
  turn.attachment_tokens = attachment_tokens(messages, &session.model);

  let mut notices: Vec<String> = Vec::new();
  // The provider's searches, open until their results come.
  let mut searching: Vec<(String, String)> = Vec::new();
  loop {
    let chunk = tokio::select! {
      c = stream.next() => c,
      _ = interrupt.wait() => {
        turn.interrupted = true;
        break;
      }
    };
    let chunk = match chunk {
      Ok(Some(c)) => c,
      Ok(None) => break,
      Err(e) => {
        sink.emit(Event::RequestFinished { interrupted: false });
        return Err(e);
      }
    };
    match chunk {
      Chunk::Reasoning(text) => {
        turn.reasoning.push_str(&text);
        sink.emit(Event::ReasoningDelta { text });
      }
      Chunk::Content(text) => {
        turn.content.push_str(&text);
        sink.emit(Event::AssistantDelta { text });
      }
      Chunk::Usage {
        prompt,
        completion,
        cost,
        cache_read,
        cache_write,
      } => {
        turn.prompt_tokens = Some(prompt);
        turn.completion_tokens = Some(completion);
        turn.cost = cost;
        turn.cache_read = Some(cache_read);
        turn.cache_write = Some(cache_write);
      }
      Chunk::Blocks(blocks) => turn.blocks = Some(blocks),
      Chunk::Notice(text) => notices.push(text),
      Chunk::ToolCallStarted(name) => sink.emit(Event::ToolPreparing { name }),
      Chunk::ToolCall(call) => turn.tool_calls.push(call),
      Chunk::InvalidToolCall { call, error } => {
        turn.invalid.push((call.id.clone(), error));
        turn.tool_calls.push(call);
      }
      // Shown once the answer's text is through (see below).
      Chunk::ServerSearch { id, query } => searching.push((id, query)),
      Chunk::ServerSearchResults { id, hits, error } => {
        let query = searching
          .iter()
          .position(|(i, _)| *i == id)
          .map(|i| searching.remove(i).1)
          .unwrap_or_default();
        turn.searches.push(ProviderSearch {
          query,
          results: hits,
          error,
        });
      }
      Chunk::Paused => turn.paused = true,
    }
  }
  sink.emit(Event::RequestFinished {
    interrupted: turn.interrupted,
  });
  // The provider's searches get their lines after the text, which was
  // streamed around them.
  for s in &turn.searches {
    show_provider_search(sink, s);
  }
  for text in notices {
    sink.notice(NoticeKind::Warning, text);
  }
  turn.elapsed = started.elapsed();
  Ok(turn)
}
