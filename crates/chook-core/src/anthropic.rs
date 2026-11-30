//! The Claude Messages API (`POST /v1/messages`), spoken by providers with
//! `protocol = "anthropic"`.
//!
//! The rest of chook works with OpenAI-shaped [`Message`]s; this module
//! turns them into a Messages API request and turns the server-sent events
//! of the answer back into [`Event`]s.
//!
//! - System messages become the top-level `system`. Tool calls become
//!   `tool_use` blocks with their arguments parsed into `input`, tool
//!   results become `tool_result` blocks, and consecutive messages of the
//!   same role are joined, so the results of parallel calls go back in one
//!   user message as the API requires.
//! - An answer's content blocks are kept exactly as the API sent them
//!   ([`Event::Blocks`], stored with the conversation) and sent back
//!   unchanged on later requests: thinking blocks carry a signature that
//!   binds them to what came before them, so they must not be rebuilt.
//! - Prompt caching: one breakpoint on the system prompt (with the tools in
//!   front of it, the part that never changes) plus automatic caching of
//!   the growing conversation. Both depend on `tools` and `system` being
//!   the same bytes on every request of a conversation, which they are as
//!   long as the file tools and their mode stay the same.
//! - Sampling parameters (`temperature`) are never sent: API version
//!   2026-10-21 rejects them.
//!
//! Reference: the Messages API, streaming, tool use, prompt caching and
//! preserved thinking pages of platform.claude.com/docs.

use anyhow::{Result, anyhow, bail};
use serde_json::{Map, Value, json};

use crate::client::{Event, Message, ToolCall};
use crate::effort::Effort;

/// The `anthropic-version` header sent with every request.
pub const API_VERSION: &str = "2026-10-21";
/// The header that turns on beta features, comma-separated.
pub const BETA_HEADER: &str = "anthropic-beta";
/// Beta that lets a request ask for thinking blocks that no longer match
/// the conversation to be dropped instead of refused.
pub const BINDING_BETA: &str = "thinking-binding-controls-2026-08-01";
/// `max_tokens` of a streamed request without `--max-tokens`; the API
/// docs advise a generous limit when streaming.
pub const STREAM_MAX_TOKENS: u32 = 64_000;
/// `max_tokens` of a request for the whole answer at once.
pub const WHOLE_MAX_TOKENS: u32 = 16_000;

/// What a request needs besides the conversation.
#[derive(Debug, Clone, Default)]
pub struct Params<'a> {
  pub model: &'a str,
  pub tools: Option<&'a Value>,
  pub stream: bool,
  pub max_tokens: Option<u32>,
  pub effort: Option<Effort>,
  /// Ask for readable summaries of the model's thinking (`--reasoning`).
  pub reasoning: bool,
  /// Drop thinking blocks that no longer match the conversation instead
  /// of failing (needs [`BINDING_BETA`]).
  pub drop_mismatched_thinking: bool,
  /// The model sees images; without, attached images are sent as a line
  /// saying they were left out.
  pub vision: bool,
}

/// Whether `thinking: {type: "adaptive"}` may be sent to `model`. Current
/// models take it (most run adaptive thinking anyway when it is left out);
/// older ones, such as Claude Haiku 4.5, need a token budget instead, so
/// nothing is sent to them or to models chook does not know.
pub fn adaptive_thinking(model: &str) -> bool {
  const PREFIXES: [&str; 9] = [
    "claude-fable-",
    "claude-mythos-",
    "claude-opus-5",
    "claude-opus-4-8",
    "claude-opus-4-7",
    "claude-opus-4-6",
    "claude-sonnet-5",
    "claude-sonnet-4-6",
    "claude-haiku-5",
  ];
  PREFIXES.iter().any(|p| model.starts_with(p))
}

/// The JSON body of a Messages API request.
pub fn request_body(messages: &[Message], p: &Params) -> Value {
  let (system, messages) = convert_messages_for(messages, p.vision);
  let mut body = Map::new();
  body.insert("model".into(), json!(p.model));
  let default_max = if p.stream {
    STREAM_MAX_TOKENS
  } else {
    WHOLE_MAX_TOKENS
  };
  body.insert(
    "max_tokens".into(),
    json!(p.max_tokens.unwrap_or(default_max)),
  );
  if let Some(system) = system {
    // The explicit breakpoint caches tools and system together, however
    // the conversation after them goes on.
    body.insert(
      "system".into(),
      json!([{
        "type": "text",
        "text": system,
        "cache_control": {"type": "ephemeral"},
      }]),
    );
  }
  body.insert("messages".into(), Value::Array(messages));
  if let Some(tools) = p.tools {
    let tools = convert_tools(tools);
    if !tools.is_empty() {
      body.insert("tools".into(), Value::Array(tools));
    }
  }
  // Automatic caching: the breakpoint moves along with the conversation.
  body.insert("cache_control".into(), json!({"type": "ephemeral"}));
  if adaptive_thinking(p.model) {
    let mut thinking = json!({"type": "adaptive"});
    if p.reasoning {
      thinking["display"] = json!("summarized");
    }
    if p.drop_mismatched_thinking {
      thinking["block_binding"] =
        json!({"prefix_mismatch_behavior": "drop_block"});
    }
    body.insert("thinking".into(), thinking);
  }
  if let Some(effort) = p.effort {
    body.insert("output_config".into(), json!({"effort": effort.as_str()}));
  }
  if p.stream {
    body.insert("stream".into(), json!(true));
  }
  Value::Object(body)
}

/// Splits chook's messages into the top-level system prompt and the
/// Messages API `messages`, every message with a list of content blocks,
/// for a model that sees images.
pub fn convert_messages(messages: &[Message]) -> (Option<String>, Vec<Value>) {
  convert_messages_for(messages, true)
}

/// [`convert_messages`]; a question's files become blocks in front of its
/// text (images, PDFs as documents, text files as text), a tool result's
/// images go into the `tool_result`. Without `vision`, images become a
/// line saying they were left out.
pub fn convert_messages_for(
  messages: &[Message],
  vision: bool,
) -> (Option<String>, Vec<Value>) {
  let mut system: Vec<&str> = Vec::new();
  let mut out: Vec<(&'static str, Vec<Value>)> = Vec::new();
  for msg in messages {
    let (role, blocks) = match msg.role.as_str() {
      "system" => {
        if !msg.content.trim().is_empty() {
          system.push(&msg.content);
        }
        continue;
      }
      "assistant" => ("assistant", assistant_blocks(msg)),
      "tool" => {
        let content = if msg.attachments.is_empty() {
          json!(msg.content)
        } else {
          let mut parts: Vec<Value> =
            text_block(&msg.content).into_iter().collect();
          for a in &msg.attachments {
            parts.push(if a.is_image() {
              a.anthropic_block(vision)
            } else {
              json!({"type": "text", "text": a.as_text()})
            });
          }
          Value::Array(parts)
        };
        let mut result = json!({
          "type": "tool_result",
          "tool_use_id": msg.tool_call_id.clone().unwrap_or_default(),
          "content": content,
        });
        if msg.is_error {
          result["is_error"] = json!(true);
        }
        ("user", vec![result])
      }
      _ => {
        let mut blocks: Vec<Value> = msg
          .attachments
          .iter()
          .map(|a| a.anthropic_block(vision))
          .collect();
        blocks.extend(text_block(&msg.content));
        ("user", blocks)
      }
    };
    if blocks.is_empty() {
      continue;
    }
    match out.last_mut() {
      Some((last, existing)) if *last == role => existing.extend(blocks),
      _ => out.push((role, blocks)),
    }
  }
  let system = (!system.is_empty()).then(|| system.join("\n\n"));
  let messages = out
    .into_iter()
    .map(|(role, content)| json!({"role": role, "content": content}))
    .collect();
  (system, messages)
}

fn text_block(text: &str) -> Option<Value> {
  // The API refuses empty text blocks.
  (!text.is_empty()).then(|| json!({"type": "text", "text": text}))
}

/// An answer as content blocks: the blocks the API sent, unchanged, when
/// chook has them; otherwise rebuilt from the text and the tool calls (an
/// answer from another provider, or one that was stopped).
fn assistant_blocks(msg: &Message) -> Vec<Value> {
  if let Some(Value::Array(blocks)) = &msg.blocks {
    return blocks.clone();
  }
  let mut blocks: Vec<Value> = text_block(&msg.content).into_iter().collect();
  for call in msg.tool_calls.iter().flatten() {
    let input = match serde_json::from_str::<Value>(&call.arguments) {
      Ok(v @ Value::Object(_)) => v,
      _ => json!({}),
    };
    blocks.push(json!({
      "type": "tool_use",
      "id": call.id,
      "name": call.name,
      "input": input,
    }));
  }
  blocks
}

/// OpenAI-style tool definitions (`{"type": "function", "function":
/// {name, description, parameters}}`) as Messages API tools (`{name,
/// description, input_schema}`).
pub fn convert_tools(tools: &Value) -> Vec<Value> {
  tools
    .as_array()
    .into_iter()
    .flatten()
    .filter_map(|t| {
      // The provider's own tools (web search) go as they are.
      if crate::web::native::is_server_tool(t) {
        return Some(t.clone());
      }
      let f = t.get("function").unwrap_or(t);
      let name = f["name"].as_str()?;
      let mut tool = Map::new();
      tool.insert("name".into(), json!(name));
      if let Some(d) = f["description"].as_str() {
        tool.insert("description".into(), json!(d));
      }
      let schema = f
        .get("parameters")
        .or_else(|| f.get("input_schema"))
        .cloned()
        .unwrap_or_else(|| json!({"type": "object", "properties": {}}));
      tool.insert("input_schema".into(), schema);
      Some(Value::Object(tool))
    })
    .collect()
}

/// True when a 400 answer says that thinking blocks no longer match the
/// conversation (the prefix check of preserved thinking), which happens
/// after the system prompt or the tools changed, e.g. on a mode switch.
pub fn is_prefix_mismatch(body: &str) -> bool {
  body.contains("bound to a different conversation")
}

/// Token counts of one answer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
  /// Input tokens processed at the full price.
  pub input: u64,
  pub output: u64,
  /// Input tokens served from the prompt cache.
  pub cache_read: u64,
  /// Input tokens written to the prompt cache.
  pub cache_write: u64,
  /// Web searches the provider ran (its `web_search` server tool).
  pub web_searches: u64,
}

impl Usage {
  /// The whole prompt: uncached, cached and newly cached tokens.
  pub fn prompt(&self) -> u64 {
    self.input + self.cache_read + self.cache_write
  }

  fn update(&mut self, u: &Value) {
    let field = |name: &str| u.get(name).and_then(Value::as_u64);
    if let Some(n) = field("input_tokens") {
      self.input = n;
    }
    if let Some(n) = field("output_tokens") {
      self.output = n;
    }
    if let Some(n) = field("cache_read_input_tokens") {
      self.cache_read = n;
    }
    if let Some(n) = field("cache_creation_input_tokens") {
      self.cache_write = n;
    }
    if let Some(n) = u["server_tool_use"]["web_search_requests"].as_u64() {
      self.web_searches = n;
    }
  }
}

/// Prices in USD per million tokens. Cache writes are the 5-minute ones,
/// the only kind chook asks for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Price {
  pub input: f64,
  pub cache_write: f64,
  pub cache_read: f64,
  pub output: f64,
}

const fn price(
  input: f64,
  cache_write: f64,
  cache_read: f64,
  output: f64,
) -> Price {
  Price {
    input,
    cache_write,
    cache_read,
    output,
  }
}

/// Claude API list prices (platform.claude.com/docs/en/about-claude/
/// pricing, November 2026). More specific names come first.
const PRICES: &[(&str, Price)] = &[
  ("claude-fable-5-2", price(8.0, 10.0, 0.20, 40.0)),
  ("claude-mythos-5-2", price(8.0, 10.0, 0.20, 40.0)),
  ("claude-fable-5-1", price(10.0, 12.5, 0.25, 50.0)),
  ("claude-mythos-5-1", price(10.0, 12.5, 0.25, 50.0)),
  ("claude-fable-5", price(10.0, 12.5, 1.0, 50.0)),
  ("claude-mythos-5", price(10.0, 12.5, 1.0, 50.0)),
  ("claude-opus-5-5", price(4.0, 5.0, 0.20, 20.0)),
  ("claude-opus-5", price(5.0, 6.25, 0.50, 25.0)),
  ("claude-opus-4-8", price(5.0, 6.25, 0.50, 25.0)),
  ("claude-opus-4-7", price(5.0, 6.25, 0.50, 25.0)),
  ("claude-opus-4-6", price(5.0, 6.25, 0.50, 25.0)),
  ("claude-opus-4-5", price(5.0, 6.25, 0.50, 25.0)),
  ("claude-opus-4-1", price(15.0, 18.75, 1.50, 75.0)),
  ("claude-opus-4", price(15.0, 18.75, 1.50, 75.0)),
  ("claude-sonnet-5-5", price(2.0, 2.5, 0.10, 10.0)),
  ("claude-sonnet-5", price(2.0, 2.5, 0.20, 10.0)),
  ("claude-sonnet-4-6", price(3.0, 3.75, 0.30, 15.0)),
  ("claude-sonnet-4-5", price(3.0, 3.75, 0.30, 15.0)),
  ("claude-sonnet-4", price(3.0, 3.75, 0.30, 15.0)),
  ("claude-haiku-4-5", price(1.0, 1.25, 0.10, 5.0)),
];

/// Claude Haiku 5.5 costs more once the prompt is over this many tokens.
const HAIKU_5_5_TIER: u64 = 100_000;

/// The price of `model` for a prompt of `prompt_tokens`, if chook knows
/// the model. Dated ids (`claude-haiku-4-5-20251001`) count as their
/// model.
pub fn price_of(model: &str, prompt_tokens: u64) -> Option<Price> {
  let is = |name: &str| {
    model == name
      || model
        .strip_prefix(name)
        .is_some_and(|rest| rest.starts_with("-20") || rest.starts_with('@'))
  };
  if is("claude-haiku-5-5") {
    return Some(if prompt_tokens > HAIKU_5_5_TIER {
      price(0.50, 0.625, 0.05, 2.50)
    } else {
      price(0.10, 0.125, 0.01, 0.50)
    });
  }
  PRICES.iter().find(|(name, _)| is(name)).map(|(_, p)| *p)
}

/// What an answer cost in USD, for models in the price table.
pub fn cost(model: &str, u: &Usage) -> Option<f64> {
  let p = price_of(model, u.prompt())?;
  let per = |tokens: u64, usd: f64| tokens as f64 * usd / 1_000_000.0;
  Some(
    per(u.input, p.input)
      + per(u.cache_write, p.cache_write)
      + per(u.cache_read, p.cache_read)
      + per(u.output, p.output)
      + u.web_searches as f64 * crate::web::native::PRICE_PER_SEARCH,
  )
}

/// Builds the answer from the stream's events: forwards text and thinking
/// as they come, collects the content blocks, and hands out tool calls,
/// the blocks and the usage at the end.
#[derive(Debug, Default)]
pub struct Decoder {
  /// The model asked for; `message_start` may name the one that served.
  model: String,
  /// The content blocks by their index.
  blocks: Vec<Value>,
  /// The `input_json_delta` fragments of tool calls, by block index.
  json: Vec<String>,
  usage: Usage,
  stop_reason: Option<String>,
  stop_details: Option<Value>,
  /// `message_stop` arrived.
  stopped: bool,
}

impl Decoder {
  pub fn new(model: &str) -> Decoder {
    Decoder {
      model: model.to_string(),
      ..Decoder::default()
    }
  }

  /// The message is complete.
  pub fn finished(&self) -> bool {
    self.stopped
  }

  fn slot(&mut self, index: usize) -> &mut Value {
    if self.blocks.len() <= index {
      self.blocks.resize(index + 1, Value::Null);
      self.json.resize(index + 1, String::new());
    }
    &mut self.blocks[index]
  }

  /// Handles one event (the `data:` of a server-sent event).
  pub fn push(&mut self, payload: &str) -> Result<Vec<Event>> {
    let v: Value = serde_json::from_str(payload)
      .map_err(|_| anyhow!("unexpected data from provider: {payload}"))?;
    let mut events = Vec::new();
    let index = v["index"].as_u64().unwrap_or(0) as usize;
    match v["type"].as_str().unwrap_or("") {
      "message_start" => {
        let message = &v["message"];
        if let Some(model) = message["model"].as_str() {
          self.model = model.to_string();
        }
        self.usage.update(&message["usage"]);
      }
      "content_block_start" => {
        let block = v["content_block"].clone();
        match block["type"].as_str().unwrap_or("") {
          "tool_use" | "server_tool_use" => {
            if let Some(name) = block["name"].as_str() {
              events.push(Event::ToolCallStarted(name.to_string()));
            }
          }
          "text" => {
            if let Some(t) = block["text"].as_str().filter(|t| !t.is_empty()) {
              events.push(Event::Content(t.to_string()));
            }
          }
          "thinking" => {
            if let Some(t) =
              block["thinking"].as_str().filter(|t| !t.is_empty())
            {
              events.push(Event::Reasoning(t.to_string()));
            }
          }
          "web_search_tool_result" => events.push(search_results(&block)),
          _ => {}
        }
        *self.slot(index) = block;
      }
      "content_block_delta" => {
        let delta = &v["delta"];
        let append = |block: &mut Value, key: &str, piece: &str| {
          let old = block[key].as_str().unwrap_or("");
          block[key] = Value::String(format!("{old}{piece}"));
        };
        let text = |key: &str| delta[key].as_str().unwrap_or("");
        match delta["type"].as_str().unwrap_or("") {
          "text_delta" => {
            append(self.slot(index), "text", text("text"));
            if !text("text").is_empty() {
              events.push(Event::Content(text("text").to_string()));
            }
          }
          "thinking_delta" => {
            append(self.slot(index), "thinking", text("thinking"));
            if !text("thinking").is_empty() {
              events.push(Event::Reasoning(text("thinking").to_string()));
            }
          }
          "signature_delta" => {
            append(self.slot(index), "signature", text("signature"));
          }
          "input_json_delta" => {
            self.slot(index);
            self.json[index].push_str(text("partial_json"));
          }
          "citations_delta" => {
            let block = self.slot(index);
            if !block["citations"].is_array() {
              block["citations"] = json!([]);
            }
            if let Some(list) = block["citations"].as_array_mut() {
              list.push(delta["citation"].clone());
            }
          }
          _ => {}
        }
      }
      "content_block_stop" => {
        self.slot(index);
        let kind = self.blocks[index]["type"].as_str().unwrap_or("");
        if kind.ends_with("tool_use") && !self.json[index].trim().is_empty() {
          // An unparsable input stays empty in the block; the raw text
          // goes to the tool, which reports the problem to the model.
          if let Ok(input) = serde_json::from_str::<Value>(&self.json[index]) {
            self.blocks[index]["input"] = input;
          }
        }
        if let Some(query) = crate::web::native::query_of(&self.blocks[index]) {
          events.push(Event::ServerSearch {
            id: self.blocks[index]["id"].as_str().unwrap_or("").to_string(),
            query,
          });
        }
      }
      "message_delta" => {
        let delta = &v["delta"];
        if let Some(reason) = delta["stop_reason"].as_str() {
          self.stop_reason = Some(reason.to_string());
        }
        for details in [&delta["stop_details"], &v["stop_details"]] {
          if details.is_object() {
            self.stop_details = Some(details.clone());
          }
        }
        // These counts are cumulative.
        self.usage.update(&v["usage"]);
      }
      "message_stop" => self.stopped = true,
      "error" => bail!(explain_stream_error(&v["error"])),
      // `ping`, and event types added after this was written.
      _ => {}
    }
    Ok(events)
  }

  /// The end of the answer: tool calls, the content blocks to keep, the
  /// usage, and a note when the answer is incomplete. A refusal, or a
  /// stream that ended before `message_stop`, is an error.
  pub fn finish(&mut self) -> Result<Vec<Event>> {
    if !self.stopped {
      bail!(
        "the connection to the provider closed before the answer was \
         complete"
      );
    }
    let mut events = Vec::new();
    let reason = self.stop_reason.as_deref().unwrap_or("");
    if reason == "refusal" {
      bail!(refusal_text(self.stop_details.as_ref(), &self.model));
    }
    let cut_off =
      matches!(reason, "max_tokens" | "model_context_window_exceeded");
    let mut blocks = Vec::new();
    for (block, json) in std::mem::take(&mut self.blocks)
      .into_iter()
      .zip(std::mem::take(&mut self.json))
    {
      if block.is_null() {
        continue;
      }
      if block["type"] == "tool_use" {
        // A call cut off by the token limit is incomplete: neither run
        // nor kept (a kept call would need a result).
        if cut_off {
          continue;
        }
        let arguments = if json.trim().is_empty() {
          block["input"].to_string()
        } else {
          json
        };
        events.push(Event::ToolCall(ToolCall {
          id: block["id"].as_str().unwrap_or("").to_string(),
          name: block["name"].as_str().unwrap_or("").to_string(),
          arguments,
        }));
      }
      blocks.push(block);
    }
    if !blocks.is_empty() {
      events.push(Event::Blocks(Value::Array(blocks)));
    }
    events.push(Event::Usage {
      prompt: self.usage.prompt(),
      completion: self.usage.output,
      cost: cost(&self.model, &self.usage),
      cache_read: self.usage.cache_read,
      cache_write: self.usage.cache_write,
    });
    match reason {
      "max_tokens" => events.push(Event::Notice(format!(
        "the answer was cut off at the limit of {} output tokens; \
         --max-tokens raises it",
        self.usage.output
      ))),
      "model_context_window_exceeded" => events.push(Event::Notice(
        "the answer was cut off: the conversation filled the model's \
         context window; /new starts a fresh one"
          .into(),
      )),
      // The provider's own tools ran out of rounds: sending the answer
      // back lets them go on.
      "pause_turn" => events.push(Event::Paused),
      _ => {}
    }
    Ok(events)
  }

  /// The events of a whole (not streamed) Messages API response.
  pub fn whole(model: &str, text: &str) -> Result<Vec<Event>> {
    let v: Value = serde_json::from_str(text)
      .map_err(|_| anyhow!("unexpected data from provider: {text}"))?;
    if v["type"] == "error" {
      bail!(explain_stream_error(&v["error"]));
    }
    let mut d = Decoder::new(v["model"].as_str().unwrap_or(model));
    let mut events = Vec::new();
    for block in v["content"].as_array().into_iter().flatten() {
      let field = |key: &str| block[key].as_str().filter(|t| !t.is_empty());
      match block["type"].as_str().unwrap_or("") {
        "thinking" => {
          if let Some(t) = field("thinking") {
            events.push(Event::Reasoning(t.to_string()));
          }
        }
        "text" => {
          if let Some(t) = field("text") {
            events.push(Event::Content(t.to_string()));
          }
        }
        "server_tool_use" => {
          if let Some(query) = crate::web::native::query_of(block) {
            events.push(Event::ServerSearch {
              id: block["id"].as_str().unwrap_or("").to_string(),
              query,
            });
          }
        }
        "web_search_tool_result" => events.push(search_results(block)),
        _ => {}
      }
      d.blocks.push(block.clone());
      d.json.push(String::new());
    }
    d.usage.update(&v["usage"]);
    d.stop_reason = v["stop_reason"].as_str().map(str::to_string);
    d.stop_details = v.get("stop_details").filter(|s| s.is_object()).cloned();
    d.stopped = true;
    events.extend(d.finish()?);
    Ok(events)
  }
}

/// The event for a `web_search_tool_result` block.
fn search_results(block: &Value) -> Event {
  let (hits, error) = match crate::web::native::results_of(block) {
    Ok(hits) => (hits, None),
    Err(code) => (Vec::new(), Some(crate::web::native::explain(&code))),
  };
  Event::ServerSearchResults {
    id: block["tool_use_id"].as_str().unwrap_or("").to_string(),
    hits,
    error,
  }
}

/// A refusal (`stop_reason: "refusal"`) as a message for the user.
fn refusal_text(details: Option<&Value>, model: &str) -> String {
  let field = |key: &str| {
    details
      .and_then(|d| d[key].as_str())
      .filter(|s| !s.is_empty())
  };
  let mut text = format!("{model} declined to answer");
  if let Some(category) = field("category") {
    text.push_str(&format!(" (category: {category})"));
  }
  if let Some(explanation) = field("explanation") {
    text.push_str(&format!(": {explanation}"));
  }
  if field("category") == Some("reasoning_extraction") {
    text.push_str(
      "\n  reword the question: ask for a short explanation instead of \
       the model's reasoning (--reasoning shows a summary of it)",
    );
  } else {
    text.push_str(
      "\n  another model may answer it: /model in the chat, or -m on the \
       command line",
    );
  }
  text
}

/// An `error` event (or error body) of the Messages API.
pub fn explain_stream_error(error: &Value) -> String {
  let kind = error["type"].as_str().unwrap_or("error");
  let message = error["message"].as_str().unwrap_or("").trim();
  match kind {
    "overloaded_error" => format!(
      "the provider is overloaded right now; try again in a moment \
       ({message})"
    ),
    "rate_limit_error" => {
      format!("rate limited; wait a minute or try another model ({message})")
    }
    _ => format!("provider error ({kind}): {message}"),
  }
}

#[cfg(test)]
mod tests;
