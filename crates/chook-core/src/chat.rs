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
  /// The answer's content blocks as the Claude API sent them, to be kept
  /// with the conversation and sent back unchanged.
  pub blocks: Option<Value>,
  /// chook's estimate of the prompt tokens the attachments took (in the
  /// last request of the answer).
  pub attachment_tokens: Option<u64>,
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
      Chunk::Reasoning(text) => sink.emit(Event::ReasoningDelta { text }),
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
    }
  }
  sink.emit(Event::RequestFinished {
    interrupted: turn.interrupted,
  });
  for text in notices {
    sink.notice(NoticeKind::Warning, text);
  }
  turn.elapsed = started.elapsed();
  Ok(turn)
}
