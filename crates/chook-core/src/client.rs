//! HTTP client for the providers: OpenAI-compatible APIs (chat
//! completions, LiteLLM's key endpoints) and, for `protocol =
//! "anthropic"`, the Claude Messages API (see [`crate::anthropic`]).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use reqwest::RequestBuilder;
use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::anthropic;
use crate::attach::Attachment;
use crate::callids::{self, IdRule};
use crate::config::{Auth, Protocol, Provider};
use crate::effort::Effort;
use crate::textcalls::TextCalls;

/// One message of a request. Assistant messages may carry the tool calls
/// the model made; `role: "tool"` messages answer one call each.
#[derive(Debug, Clone, Deserialize, PartialEq)]
pub struct Message {
  pub role: String,
  /// Text of the message; empty for an assistant message that only calls
  /// tools (sent as `null` then).
  #[serde(default, deserialize_with = "null_as_empty")]
  pub content: String,
  #[serde(default)]
  pub tool_calls: Option<Vec<ToolCall>>,
  #[serde(default)]
  pub tool_call_id: Option<String>,
  /// For an assistant message from the Claude Messages API: its content
  /// blocks exactly as received, sent back unchanged instead of `content`
  /// and `tool_calls`. Not part of the OpenAI wire format.
  #[serde(skip)]
  pub blocks: Option<Value>,
  /// For `role: "tool"`: the call failed (sent as `is_error` to the
  /// Claude API; OpenAI has no such flag).
  #[serde(skip)]
  pub is_error: bool,
  /// Files of a question, or those a tool result gave the model (images
  /// from `read_file`). Sent as content parts; see [`openai_messages`]
  /// and [`crate::anthropic::convert_messages`].
  #[serde(skip)]
  pub attachments: Vec<Attachment>,
  /// For an assistant message: the reasoning the model gave with it,
  /// kept for models that want it back (gpt-oss, see
  /// [`openai_messages_for`]).
  #[serde(skip)]
  pub reasoning: Option<String>,
}

impl Message {
  pub fn new(role: &str, content: impl Into<String>) -> Message {
    Message {
      role: role.to_string(),
      content: content.into(),
      tool_calls: None,
      tool_call_id: None,
      blocks: None,
      is_error: false,
      attachments: Vec::new(),
      reasoning: None,
    }
  }
}

impl Serialize for Message {
  fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
    use serde::ser::SerializeMap;
    let mut map = s.serialize_map(None)?;
    map.serialize_entry("role", &self.role)?;
    if self.content.is_empty() && self.tool_calls.is_some() {
      map.serialize_entry("content", &Value::Null)?;
    } else {
      map.serialize_entry("content", &self.content)?;
    }
    if let Some(calls) = &self.tool_calls {
      map.serialize_entry("tool_calls", calls)?;
    }
    if let Some(id) = &self.tool_call_id {
      map.serialize_entry("tool_call_id", id)?;
    }
    map.end()
  }
}

/// The `messages` of a chat completions request. Attachments become
/// content parts: a question's files go in front of its text, images as
/// `image_url` parts with a data URL (or, for a model that does not see
/// images, a line saying so), text files and the text of PDFs as text
/// parts. Tool messages take only text, so the images a tool result gave
/// the model follow the run of tool messages in a user message of their
/// own, and the tool result says so.
pub fn openai_messages(messages: &[Message], vision: bool) -> Vec<Value> {
  openai_messages_for(messages, vision, false)
}

/// [`openai_messages`]; with `reasoning`, the assistant messages since
/// the last answer without tool calls carry their reasoning as
/// `reasoning_content`. gpt-oss expects the reasoning that led to its
/// tool calls back while it works through them; its chat template drops
/// that of earlier answers. Other servers may refuse the field.
pub fn openai_messages_for(
  messages: &[Message],
  vision: bool,
  reasoning: bool,
) -> Vec<Value> {
  let mut out = Vec::with_capacity(messages.len());
  let mut images: Vec<(String, &Attachment)> = Vec::new();
  let chain_from = messages
    .iter()
    .rposition(|m| m.role == "assistant" && m.tool_calls.is_none())
    .map_or(0, |i| i + 1);
  for (i, m) in messages.iter().enumerate() {
    let mut v = serde_json::to_value(m).unwrap_or(Value::Null);
    if reasoning
      && i >= chain_from
      && let Some(r) = m.reasoning.as_deref().filter(|r| !r.is_empty())
    {
      v["reasoning_content"] = json!(r);
    }
    if !m.attachments.is_empty() {
      if m.role == "tool" {
        let mut text = m.content.clone();
        for a in &m.attachments {
          if vision && a.is_image() {
            let id = m.tool_call_id.clone().unwrap_or_default();
            images.push((id, a));
            text.push_str(&format!(
              "\n[the image `{}` follows in the next message]",
              a.name
            ));
          } else {
            text.push_str(&format!("\n{}", a.as_text()));
          }
        }
        v["content"] = json!(text);
      } else {
        let mut parts: Vec<Value> = m
          .attachments
          .iter()
          .map(|a| a.openai_part(vision))
          .collect();
        if !m.content.is_empty() {
          parts.push(json!({"type": "text", "text": m.content}));
        }
        v["content"] = Value::Array(parts);
      }
    }
    out.push(v);
    let run_ends = messages.get(i + 1).is_none_or(|n| n.role != "tool");
    if m.role == "tool" && run_ends && !images.is_empty() {
      let mut parts = Vec::new();
      for (id, a) in images.drain(..) {
        parts.push(json!({
          "type": "text",
          "text": format!("[the image `{}` from tool call {id}]", a.name),
        }));
        parts.push(a.openai_part(true));
      }
      out.push(json!({"role": "user", "content": parts}));
    }
  }
  out
}

fn null_as_empty<'de, D: serde::Deserializer<'de>>(
  d: D,
) -> Result<String, D::Error> {
  Ok(Option::<String>::deserialize(d)?.unwrap_or_default())
}

/// A complete function call made by the model. Serialized in the OpenAI
/// wire format: `{"id", "type": "function", "function": {"name",
/// "arguments"}}`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "WireCall", into = "WireCall")]
pub struct ToolCall {
  pub id: String,
  pub name: String,
  /// Arguments as the JSON text the model produced.
  pub arguments: String,
}

#[derive(Serialize, Deserialize)]
struct WireCall {
  #[serde(default)]
  id: String,
  #[serde(rename = "type", default = "function_type")]
  kind: String,
  function: WireFunction,
}

#[derive(Serialize, Deserialize)]
struct WireFunction {
  #[serde(default)]
  name: String,
  #[serde(default)]
  arguments: String,
}

fn function_type() -> String {
  "function".to_string()
}

impl From<WireCall> for ToolCall {
  fn from(w: WireCall) -> ToolCall {
    ToolCall {
      id: w.id,
      name: w.function.name,
      arguments: w.function.arguments,
    }
  }
}

impl From<ToolCall> for WireCall {
  fn from(c: ToolCall) -> WireCall {
    WireCall {
      id: c.id,
      kind: function_type(),
      function: WireFunction {
        name: c.name,
        arguments: c.arguments,
      },
    }
  }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Usage {
  #[serde(default)]
  pub prompt_tokens: u64,
  #[serde(default)]
  pub completion_tokens: u64,
  #[serde(default)]
  pub cost: Option<f64>,
  #[serde(default)]
  pub prompt_tokens_details: Option<PromptDetails>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PromptDetails {
  /// Prompt tokens served from the provider's cache.
  #[serde(default)]
  pub cached_tokens: Option<u64>,
}

impl Usage {
  fn event(&self) -> Event {
    Event::Usage {
      prompt: self.prompt_tokens,
      completion: self.completion_tokens,
      cost: self.cost,
      cache_read: self
        .prompt_tokens_details
        .as_ref()
        .and_then(|d| d.cached_tokens)
        .unwrap_or(0),
      cache_write: 0,
    }
  }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
  Content(String),
  Reasoning(String),
  /// Token counts: `prompt` is the whole prompt, of which `cache_read`
  /// tokens came from the prompt cache and `cache_write` were added to it.
  Usage {
    prompt: u64,
    completion: u64,
    cost: Option<f64>,
    cache_read: u64,
    cache_write: u64,
  },
  /// The model started or continued a tool call (only the name is known
  /// for sure); the complete call follows as [`Event::ToolCall`].
  ToolCallStarted(String),
  /// A complete tool call, sent after the model has finished writing it.
  /// Calls come in the order the model numbered them.
  ToolCall(ToolCall),
  /// A call the model wrote as text (see [`crate::textcalls`]) that
  /// cannot run as it is: an unknown tool, arguments that are no JSON or
  /// do not fit the schema. It is not run; the model gets `error` as
  /// its failed result.
  InvalidToolCall {
    call: ToolCall,
    error: String,
  },
  /// The answer's content blocks as the Claude Messages API sent them, to
  /// be sent back unchanged (see [`Message::blocks`]).
  Blocks(Value),
  /// Something the user should know about the answer, e.g. that it was
  /// cut off by the token limit.
  Notice(String),
  /// The provider started a web search of its own inside the answer
  /// (Claude's `web_search` server tool), see [`crate::web::native`].
  ServerSearch {
    id: String,
    query: String,
  },
  /// That search's results, or why it failed.
  ServerSearchResults {
    id: String,
    hits: Vec<crate::web::search::Hit>,
    error: Option<String>,
  },
  /// The provider paused the answer (`pause_turn`, its own tools ran
  /// out of rounds): sending the conversation again lets it go on.
  Paused,
}

/// Spend and limit of the key, as reported when the request started.
#[derive(Debug, Clone, Default)]
pub struct Budget {
  pub spend: Option<f64>,
  pub max: Option<f64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct KeyInfo {
  pub key_alias: Option<String>,
  #[serde(default)]
  pub spend: f64,
  pub max_budget: Option<f64>,
  pub budget_duration: Option<String>,
  pub budget_reset_at: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct Options {
  /// Not sent to the Claude Messages API, which refuses it.
  pub temperature: Option<f32>,
  pub max_tokens: Option<u32>,
  /// How hard the model should think: `output_config.effort` for the
  /// Claude Messages API, `reasoning_effort` for the OpenAI protocol.
  /// Already moved to a level the model takes; None for models without
  /// one (nothing is sent then).
  pub effort: Option<Effort>,
  /// Ask for readable reasoning where the protocol has a switch for it
  /// (summarized thinking on the Claude Messages API).
  pub reasoning: bool,
  /// Ask for the whole answer at once instead of a stream. The result is
  /// still delivered as a [`ChatStream`].
  pub whole: bool,
}

/// How long checking a key may take: generous, since a gateway that
/// was asleep (Cloud Run scaled to zero) can need ~40 s to answer. Also
/// how long a session waits for the model list to choose a model when
/// its provider has none.
pub const KEY_CHECK_TIMEOUT: Duration = Duration::from_secs(90);

/// What [`Client::check_key`] found out.
#[derive(Debug, Clone, PartialEq)]
pub enum KeyCheck {
  /// The key works; these are the provider's models, in its order.
  Works(Vec<String>),
  /// 401 or 403: the provider refused the key.
  Rejected(String),
  /// 404 for /models: the provider has no model list, so the key could not
  /// be tried this way.
  NoModelList,
  /// Some other answer, such as a server error.
  Unexpected(String),
  /// No answer: wrong address, no network, a timeout.
  Unreachable(String),
}

/// The innermost cause of a failed request, e.g. "Connection refused".
fn describe_send_error(e: &reqwest::Error) -> String {
  let mut source: &dyn std::error::Error = e;
  while let Some(next) = source.source() {
    source = next;
  }
  let cause = source.to_string();
  if cause == e.to_string() {
    cause
  } else {
    format!("{e}: {cause}")
  }
}

#[derive(Clone)]
pub struct Client {
  http: reqwest::Client,
  base: String,
  protocol: Protocol,
  /// The key; replaced when `key_cmd` is run again after a rejection.
  key: Arc<Mutex<Option<String>>>,
  key_cmd: Option<String>,
  auth: Auth,
  /// Extra headers from the config file, sent with every request.
  headers: Vec<(String, String)>,
  /// The Claude API refused thinking blocks that no longer match the
  /// conversation; later requests ask for them to be dropped instead.
  drop_mismatched_thinking: Arc<AtomicBool>,
  /// Models that refused a tool call id the way Mistral's API does,
  /// though their name does not say Mistral (a gateway alias); later
  /// requests to them send Mistral's kind of ids.
  mistral_ids: Arc<Mutex<Vec<String>>>,
}

impl Client {
  pub fn new(provider: &Provider) -> Result<Client> {
    let http = reqwest::Client::builder()
      .connect_timeout(Duration::from_secs(20))
      .user_agent(concat!("chook/", env!("CARGO_PKG_VERSION")))
      .build()?;
    Ok(Client {
      http,
      base: provider.url.clone(),
      protocol: provider.protocol,
      key: Arc::new(Mutex::new(provider.key.clone())),
      key_cmd: provider.key_cmd.clone(),
      auth: provider.auth.clone(),
      headers: provider
        .headers
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect(),
      drop_mismatched_thinking: Arc::new(AtomicBool::new(false)),
      mistral_ids: Arc::new(Mutex::new(Vec::new())),
    })
  }

  fn current_key(&self) -> Option<String> {
    self.key.lock().ok().and_then(|k| k.clone())
  }

  /// Attaches the key the way the provider expects it, the configured
  /// extra headers and, for the Claude API, its version header and the
  /// beta flags (the configured ones joined with `betas`).
  fn authed_with(&self, req: RequestBuilder, betas: &[&str]) -> RequestBuilder {
    let mut req = match (self.current_key(), &self.auth) {
      (Some(key), Auth::Bearer) => req.bearer_auth(key),
      (Some(key), Auth::Header(name)) => req.header(name.as_str(), key),
      (Some(key), Auth::Query(name)) => {
        req.query(&[(name.as_str(), key.as_str())])
      }
      _ => req,
    };
    let mut beta: Vec<String> = Vec::new();
    let mut version_set = false;
    for (name, value) in &self.headers {
      if self.protocol == Protocol::Anthropic {
        if name.eq_ignore_ascii_case(anthropic::BETA_HEADER) {
          beta.extend(value.split(',').map(|b| b.trim().to_string()));
          continue;
        }
        version_set |= name.eq_ignore_ascii_case("anthropic-version");
      }
      req = req.header(name.as_str(), value.as_str());
    }
    if self.protocol == Protocol::Anthropic {
      if !version_set {
        req = req.header("anthropic-version", anthropic::API_VERSION);
      }
      for b in betas {
        if !beta.iter().any(|x| x == b) {
          beta.push(b.to_string());
        }
      }
      beta.retain(|b| !b.is_empty());
      if !beta.is_empty() {
        req = req.header(anthropic::BETA_HEADER, beta.join(","));
      }
    }
    req
  }

  fn authed(&self, req: RequestBuilder) -> RequestBuilder {
    self.authed_with(req, &[])
  }

  /// Sends the request `make` builds. When the provider rejects the key
  /// (401) and the key came from `key_cmd`, the command is run again for
  /// a fresh key (short-lived tokens) and the request is sent once more.
  async fn send(
    &self,
    make: impl Fn() -> RequestBuilder,
  ) -> Result<reqwest::Response> {
    let resp = make().send().await.context("cannot reach the provider")?;
    if resp.status() != reqwest::StatusCode::UNAUTHORIZED {
      return Ok(resp);
    }
    let Some(cmd) = self.key_cmd.clone() else {
      return Ok(resp);
    };
    let fresh =
      tokio::task::spawn_blocking(move || crate::config::run_key_cmd(&cmd))
        .await
        .map_err(|e| anyhow!("{e}"))
        .and_then(|r| r);
    match fresh {
      Ok(key) if Some(&key) != self.current_key().as_ref() => {
        if let Ok(mut slot) = self.key.lock() {
          *slot = Some(key);
        }
        make().send().await.context("cannot reach the provider")
      }
      Ok(_) => Ok(resp),
      Err(e) => Err(e.context(
        "the provider rejected the key from key_cmd, and fetching a new \
         one failed (a locked-down agent session cannot start programs; \
         restart chook, `chook -c` continues the conversation)",
      )),
    }
  }

  /// Gateway root without the trailing /v1 (for LiteLLM's own endpoints).
  fn root(&self) -> &str {
    self.base.strip_suffix("/v1").unwrap_or(&self.base)
  }

  /// Where the model list is: `<url>/models`, or for the Claude API
  /// `<url>/v1/models` (one page of up to 1000).
  fn models_url(&self) -> String {
    match self.protocol {
      Protocol::OpenAi => format!("{}/models", self.base),
      Protocol::Anthropic => format!("{}/v1/models?limit=1000", self.base),
    }
  }

  /// The provider's models, in the order it lists them.
  pub async fn models(&self) -> Result<Vec<String>> {
    if self.protocol == Protocol::Anthropic {
      return self.anthropic_models().await;
    }
    let resp = self
      .send(|| self.authed(self.http.get(self.models_url())))
      .await?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
      bail!(
        "this provider does not list its models (HTTP 404 for {}/models); \
         see its documentation for model names",
        self.base
      );
    }
    let body: Value = check(resp).await?.json().await?;
    Ok(unique(model_ids(&body)))
  }

  /// All pages of `GET /v1/models` of the Claude API.
  async fn anthropic_models(&self) -> Result<Vec<String>> {
    let mut names = Vec::new();
    let mut after: Option<String> = None;
    // A bound in case a server keeps saying there is more.
    for _ in 0..100 {
      let url = match &after {
        Some(id) => format!("{}&after_id={id}", self.models_url()),
        None => self.models_url(),
      };
      let resp = self.send(|| self.authed(self.http.get(&url))).await?;
      let body: Value = check(resp).await?.json().await?;
      names.extend(model_ids(&body));
      let last = body["last_id"].as_str().map(str::to_string);
      if body["has_more"].as_bool() != Some(true) || last.is_none() {
        break;
      }
      after = last;
    }
    Ok(unique(names))
  }

  /// Tries the key with the model list, the cheapest request every
  /// provider answers, without spending anything.
  pub async fn check_key(&self) -> KeyCheck {
    let sent = self
      .authed(self.http.get(self.models_url()))
      .timeout(KEY_CHECK_TIMEOUT)
      .send()
      .await;
    let resp = match sent {
      Ok(resp) => resp,
      Err(e) if e.is_timeout() => {
        return KeyCheck::Unreachable(format!(
          "no answer within {} s",
          KEY_CHECK_TIMEOUT.as_secs()
        ));
      }
      Err(e) => return KeyCheck::Unreachable(describe_send_error(&e)),
    };
    let status = resp.status().as_u16();
    let text = resp.text().await.unwrap_or_default();
    match status {
      200..=299 => {
        let models = serde_json::from_str::<Value>(&text)
          .map(|v| model_ids(&v))
          .unwrap_or_default();
        KeyCheck::Works(unique(models))
      }
      401 | 403 => KeyCheck::Rejected(status_line(status, &text)),
      404 => KeyCheck::NoModelList,
      _ => KeyCheck::Unexpected(status_line(status, &text)),
    }
  }

  pub async fn key_info(&self) -> Result<KeyInfo> {
    if self.protocol == Protocol::Anthropic {
      bail!(
        "the Claude API reports spend in the Claude Console \
         (platform.claude.com), not through the API"
      );
    }
    let url = format!("{}/key/info", self.root());
    let resp = self.send(|| self.authed(self.http.get(&url))).await?;
    let body: Value = check(resp).await?.json().await?;
    serde_json::from_value(body["info"].clone())
      .context("unexpected /key/info response")
  }

  /// Vectors for `inputs` from `POST <url>/embeddings`, OpenAI's API
  /// (which LiteLLM and the OpenAI-compatible endpoints of Gemini and
  /// Mistral speak), in the order of `inputs`, with the usage: tokens,
  /// and the cost when the answer or LiteLLM's header says.
  pub async fn embeddings(
    &self,
    model: &str,
    inputs: &[String],
    dimensions: Option<u32>,
  ) -> Result<(Vec<Vec<f32>>, crate::memory::embed::Usage)> {
    if self.protocol == Protocol::Anthropic {
      bail!("the Claude API has no embeddings endpoint");
    }
    let url = format!("{}/embeddings", self.base);
    let mut body = json!({ "model": model, "input": inputs });
    if let Some(d) = dimensions {
      body["dimensions"] = d.into();
    }
    let resp = self
      .send(|| self.authed(self.http.post(&url).json(&body)))
      .await?;
    let header_cost = header_f64(resp.headers(), "x-litellm-response-cost");
    let v: Value = check(resp).await?.json().await?;
    let mut data: Vec<(u64, Vec<f32>)> = Vec::new();
    for (i, item) in v["data"].as_array().into_iter().flatten().enumerate() {
      let index = item["index"].as_u64().unwrap_or(i as u64);
      let vector: Vec<f32> = item["embedding"]
        .as_array()
        .ok_or_else(|| anyhow!("an embedding answer without vectors"))?
        .iter()
        .map(|x| x.as_f64().unwrap_or(0.0) as f32)
        .collect();
      data.push((index, vector));
    }
    if data.len() != inputs.len() {
      bail!(
        "the provider returned {} embeddings for {} texts",
        data.len(),
        inputs.len()
      );
    }
    data.sort_by_key(|d| d.0);
    let usage = &v["usage"];
    let tokens = usage["prompt_tokens"]
      .as_u64()
      .or_else(|| usage["total_tokens"].as_u64())
      .unwrap_or(0);
    let cost = usage["cost"].as_f64().or(header_cost);
    Ok((
      data.into_iter().map(|d| d.1).collect(),
      crate::memory::embed::Usage { tokens, cost },
    ))
  }

  /// The rule for the tool call ids `model` takes.
  fn id_rule(&self, model: &str) -> IdRule {
    let learned = self
      .mistral_ids
      .lock()
      .is_ok_and(|m| m.iter().any(|x| x == model));
    IdRule::for_model(self.protocol, model, learned)
  }

  /// Starts a streaming chat completion. Resolves once the gateway has
  /// answered with headers (which can take ~40 s on a cold start).
  pub async fn chat(
    &self,
    model: &str,
    messages: &[Message],
    tools: Option<&Value>,
    opts: &Options,
  ) -> Result<ChatStream> {
    let described = tools.and_then(described);
    let tools = described.as_ref().or(tools);
    loop {
      let rule = self.id_rule(model);
      // The ids of other models' calls, made to fit this model.
      let fitted = callids::fit(messages, rule);
      let messages = fitted.as_deref().unwrap_or(messages);
      if self.protocol == Protocol::Anthropic {
        return self.chat_anthropic(model, messages, tools, opts).await;
      }
      match self.chat_openai(model, messages, tools, opts).await {
        // Mistral's API refused an id: from now on this model gets
        // Mistral's kind, and the request goes once more.
        Err(e)
          if rule != IdRule::Mistral
            && e.downcast_ref::<IdsRefused>().is_some() =>
        {
          if let Ok(mut m) = self.mistral_ids.lock() {
            m.push(model.to_string());
          }
        }
        result => return result,
      }
    }
  }

  /// [`Client::chat`] for the OpenAI protocol.
  async fn chat_openai(
    &self,
    model: &str,
    messages: &[Message],
    tools: Option<&Value>,
    opts: &Options,
  ) -> Result<ChatStream> {
    let vision = crate::models::info(model).vision != Some(false);
    let reasoning = crate::models::is_gpt_oss(model);
    let mut body = json!({
      "model": model,
      "messages": openai_messages_for(messages, vision, reasoning),
      "stream": !opts.whole,
    });
    if !opts.whole {
      body["stream_options"] = json!({"include_usage": true});
    }
    if let Some(tools) = tools {
      body["tools"] = tools.clone();
    }
    if let Some(t) = opts.temperature {
      body["temperature"] = json!(t);
    }
    if let Some(n) = opts.max_tokens {
      body["max_tokens"] = json!(n);
    }
    if let Some(effort) = opts.effort {
      body["reasoning_effort"] = json!(effort.name());
    }
    let url = format!("{}/chat/completions", self.base);
    let resp = self
      .send(|| self.authed(self.http.post(&url)).json(&body))
      .await?;
    if resp.status() == reqwest::StatusCode::BAD_REQUEST {
      let text = resp.text().await.unwrap_or_default();
      if callids::is_mistral_id_error(&text) {
        return Err(anyhow!(IdsRefused(explain_error(400, &text))));
      }
      return Err(http_error(400, &text));
    }
    let resp = check(resp).await?;
    let budget = budget_from_headers(resp.headers());
    let text_calls = TextCalls::new(tools);
    if opts.whole {
      let text = resp
        .text()
        .await
        .context("connection to the provider broke")?;
      let events = recover_calls(parse_whole(&text)?, text_calls);
      return Ok(ChatStream::finished(events, budget));
    }
    let mut stream = ChatStream::new(resp, None, budget);
    stream.text_calls = Some(text_calls);
    Ok(stream)
  }

  /// [`Client::chat`] for the Claude Messages API.
  async fn chat_anthropic(
    &self,
    model: &str,
    messages: &[Message],
    tools: Option<&Value>,
    opts: &Options,
  ) -> Result<ChatStream> {
    let url = format!("{}/v1/messages", self.base);
    let thinking = anthropic::adaptive_thinking(model);
    loop {
      let drop =
        thinking && self.drop_mismatched_thinking.load(Ordering::Relaxed);
      let params = anthropic::Params {
        model,
        tools,
        stream: !opts.whole,
        max_tokens: opts.max_tokens,
        effort: opts.effort,
        reasoning: opts.reasoning,
        drop_mismatched_thinking: drop,
        vision: crate::models::info(model).vision != Some(false),
      };
      let body = anthropic::request_body(messages, &params);
      let betas: &[&str] = if drop {
        &[anthropic::BINDING_BETA]
      } else {
        &[]
      };
      let resp = self
        .send(|| self.authed_with(self.http.post(&url), betas).json(&body))
        .await?;
      // Thinking blocks are bound to the system prompt, the tools and the
      // messages before them. When those changed (a mode switch changes
      // the tools), the API refuses the old blocks; from then on it is
      // asked to drop such blocks, as its documentation advises.
      if resp.status() == reqwest::StatusCode::BAD_REQUEST && thinking && !drop
      {
        let text = resp.text().await.unwrap_or_default();
        if anthropic::is_prefix_mismatch(&text) {
          self.drop_mismatched_thinking.store(true, Ordering::Relaxed);
          continue;
        }
        return Err(http_error(400, &text));
      }
      let resp = check(resp).await?;
      if opts.whole {
        let text = resp
          .text()
          .await
          .context("connection to the provider broke")?;
        let events = anthropic::Decoder::whole(model, &text)?;
        return Ok(ChatStream::finished(events, Budget::default()));
      }
      let decoder = anthropic::Decoder::new(model);
      return Ok(ChatStream::new(resp, Some(decoder), Budget::default()));
    }
  }
}

/// The provider refused a tool call id the way Mistral's API does; the
/// text is the explained error.
#[derive(Debug)]
struct IdsRefused(String);

impl std::fmt::Display for IdsRefused {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.write_str(&self.0)
  }
}

impl std::error::Error for IdsRefused {}

/// The `id`s of a model list (`{"data": [{"id": ...}, ...]}`).
/// `names` without repeats, in their order.
fn unique(names: Vec<String>) -> Vec<String> {
  let mut seen = std::collections::HashSet::new();
  names
    .into_iter()
    .filter(|n| seen.insert(n.clone()))
    .collect()
}

fn model_ids(body: &Value) -> Vec<String> {
  body["data"]
    .as_array()
    .map(|a| {
      a.iter()
        .filter_map(|m| m["id"].as_str().map(str::to_string))
        .collect()
    })
    .unwrap_or_default()
}

fn header_f64(headers: &HeaderMap, name: &str) -> Option<f64> {
  headers.get(name)?.to_str().ok()?.parse().ok()
}

fn budget_from_headers(headers: &HeaderMap) -> Budget {
  Budget {
    spend: header_f64(headers, "x-litellm-key-spend"),
    max: header_f64(headers, "x-litellm-key-max-budget"),
  }
}

/// Turns a non-2xx response into a readable error; a request refused as
/// too long for the model becomes a [`ContextOverflow`].
async fn check(resp: reqwest::Response) -> Result<reqwest::Response> {
  let status = resp.status();
  if status.is_success() {
    return Ok(resp);
  }
  let text = resp.text().await.unwrap_or_default();
  Err(http_error(status.as_u16(), &text))
}

/// The error for an answer with `status` and `body`.
fn http_error(status: u16, body: &str) -> anyhow::Error {
  if is_context_overflow(status, body) {
    return anyhow!(ContextOverflow(first_line(&error_message(body)).into()));
  }
  anyhow!(explain_error(status, body))
}

/// The provider refused a request because it does not fit the model's
/// context window. The engine compacts the conversation and tries once
/// more (see crate::context).
#[derive(Debug, Clone, PartialEq)]
pub struct ContextOverflow(pub String);

impl std::fmt::Display for ContextOverflow {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    write!(
      f,
      "the conversation does not fit the model's context window; \
       /compact makes it smaller.\n  provider said: {}",
      self.0
    )
  }
}

impl std::error::Error for ContextOverflow {}

/// True when `e` is (or was caused by) a [`ContextOverflow`].
pub fn is_overflow(e: &anyhow::Error) -> bool {
  e.downcast_ref::<ContextOverflow>().is_some()
}

/// The message of an error body: `error.message`, `message`, or the body.
fn error_message(body: &str) -> String {
  let parsed: Option<Value> = serde_json::from_str(body).ok();
  parsed
    .as_ref()
    .and_then(|v| {
      v["error"]["message"]
        .as_str()
        .or(v["message"].as_str())
        .or(v["detail"].as_str())
    })
    .unwrap_or(body)
    .trim()
    .to_string()
}

/// True when an error answer says the request is longer than the model's
/// context window, in the words of the Claude API (`prompt is too long`,
/// 413 `request_too_large`), OpenAI (`context_length_exceeded`), LiteLLM
/// (`ContextWindowExceededError`), Gemini, Mistral and vLLM-style
/// servers. Rate limits (429) never count, though they talk of tokens.
pub fn is_context_overflow(status: u16, body: &str) -> bool {
  if status == 429 || !(400..500).contains(&status) {
    return false;
  }
  let lower = body.to_lowercase();
  let says = |needle: &str| lower.contains(needle);
  (status == 413 && (says("request_too_large") || says("too large")))
    || says("prompt is too long")
    || says("context_length_exceeded")
    || says("contextwindowexceeded")
    || says("maximum context length")
    || says("context window") && (says("exceed") || says("too long"))
    || says("input token count") && says("exceeds the maximum")
    || says("too large for model with")
    || says("reduce the length of the messages")
}

pub fn explain_error(status: u16, body: &str) -> String {
  let parsed: Option<Value> = serde_json::from_str(body).ok();
  let err = parsed.as_ref().map(|v| &v["error"]);
  let message = err
    .and_then(|e| e["message"].as_str())
    .unwrap_or(body)
    .trim()
    .to_string();
  let kind = err.and_then(|e| e["type"].as_str()).unwrap_or("");
  if kind == "budget_exceeded" || message.contains("Budget has been exceeded") {
    return "the budget on this key is used up; it resets automatically, \
            or ask whoever issued the key. Check with `chook --usage`."
      .to_string();
  }
  if status == 401 || kind == "auth_error" || kind == "authentication_error" {
    return "the provider rejected the key. Check the key source with \
            `chook --providers`."
      .to_string();
  }
  if message.contains("credit balance is too low") {
    return format!(
      "the account has no credit left; buy credits in the provider's \
       console.\n  provider said: {}",
      first_line(&message)
    );
  }
  if status == 529 || kind == "overloaded_error" {
    return format!(
      "the provider is overloaded right now (HTTP {status}); try again in \
       a moment.\n  provider said: {}",
      first_line(&message)
    );
  }
  if message.contains("Invalid model name")
    || (kind == "not_found_error" && message.contains("model"))
  {
    return format!(
      "unknown model. See `chook --list-models`.\n  provider said: {}",
      first_line(&message)
    );
  }
  if status == 429 {
    return format!(
      "rate limited (HTTP 429); wait a minute or try another model.\n  \
       provider said: {}",
      first_line(&message)
    );
  }
  format!("provider error (HTTP {status}): {}", first_line(&message))
}

/// "HTTP 401: <the provider's message>", for the key check.
fn status_line(status: u16, body: &str) -> String {
  let parsed: Option<Value> = serde_json::from_str(body).ok();
  let message = parsed
    .as_ref()
    .and_then(|v| v["error"]["message"].as_str().or(v["message"].as_str()))
    .unwrap_or(body)
    .trim();
  match first_line(message) {
    "" => format!("HTTP {status}"),
    line => format!("HTTP {status}: {line}"),
  }
}

fn first_line(s: &str) -> &str {
  let line = s.lines().next().unwrap_or("");
  match line.char_indices().nth(300) {
    Some((i, _)) => &line[..i],
    None => line,
  }
}

pub struct ChatStream {
  bytes: BoxStream<'static, reqwest::Result<bytes::Bytes>>,
  parser: SseParser,
  calls: CallAssembler,
  /// Set for the Claude Messages API, which has its own events.
  decoder: Option<Box<anthropic::Decoder>>,
  /// Set for the OpenAI protocol: finds tool calls written as text.
  text_calls: Option<TextCalls>,
  queue: Vec<Event>,
  done: bool,
  pub budget: Budget,
}

impl ChatStream {
  fn new(
    resp: reqwest::Response,
    decoder: Option<anthropic::Decoder>,
    budget: Budget,
  ) -> ChatStream {
    ChatStream {
      bytes: resp.bytes_stream().boxed(),
      parser: SseParser::default(),
      calls: CallAssembler::default(),
      decoder: decoder.map(Box::new),
      text_calls: None,
      queue: Vec::new(),
      done: false,
      budget,
    }
  }

  /// A stream whose events are all known already (a whole answer).
  fn finished(events: Vec<Event>, budget: Budget) -> ChatStream {
    ChatStream {
      bytes: futures_util::stream::empty().boxed(),
      parser: SseParser::default(),
      calls: CallAssembler::default(),
      decoder: None,
      text_calls: None,
      queue: events,
      done: true,
      budget,
    }
  }

  pub async fn next(&mut self) -> Result<Option<Event>> {
    loop {
      if !self.queue.is_empty() {
        return Ok(Some(self.queue.remove(0)));
      }
      if self.done {
        return Ok(None);
      }
      match self.bytes.next().await {
        Some(chunk) => {
          let chunk = chunk.context("connection to the provider broke")?;
          for payload in self.parser.push(&chunk) {
            if let Some(decoder) = &mut self.decoder {
              self.queue.extend(decoder.push(&payload)?);
              if decoder.finished() {
                self.done = true;
                break;
              }
              continue;
            }
            if payload == "[DONE]" {
              self.done = true;
              break;
            }
            let events = parse_chunk(&payload, &mut self.calls)?;
            match &mut self.text_calls {
              Some(t) => {
                for e in events {
                  self.queue.extend(t.push(e));
                }
              }
              None => self.queue.extend(events),
            }
          }
        }
        None => self.done = true,
      }
      if self.done {
        match &mut self.decoder {
          Some(decoder) => self.queue.extend(decoder.finish()?),
          None => {
            let native = self.calls.finish();
            if let Some(t) = &mut self.text_calls {
              self.queue.extend(t.finish(&native));
            }
            self.queue.extend(native.into_iter().map(Event::ToolCall));
          }
        }
      }
    }
  }
}

/// Splits a server-sent-events byte stream into `data:` payloads.
/// Bytes are buffered until a full line arrives, so chunks that cut a line
/// or a multi-byte character in half are handled.
#[derive(Default)]
pub struct SseParser {
  buf: Vec<u8>,
}

impl SseParser {
  pub fn push(&mut self, chunk: &[u8]) -> Vec<String> {
    self.buf.extend_from_slice(chunk);
    let mut out = Vec::new();
    while let Some(pos) = self.buf.iter().position(|&b| b == b'\n') {
      let line: Vec<u8> = self.buf.drain(..=pos).collect();
      let line = String::from_utf8_lossy(&line);
      let line = line.trim_end_matches(['\n', '\r']);
      if let Some(data) = line.strip_prefix("data:") {
        out.push(data.trim_start().to_string());
      }
    }
    out
  }
}

/// Collects the fragments of streamed tool calls. Each fragment names the
/// call it belongs to by `index`; the id and the name usually come in the
/// first fragment and the arguments in pieces after it. Several calls can
/// be streamed interleaved.
#[derive(Debug, Default)]
pub struct CallAssembler {
  /// Calls in the order they were first seen.
  calls: Vec<ToolCall>,
  /// The server's index of each call, and where that call is in `calls`.
  /// The latest call with an index wins, see `push`.
  by_index: Vec<(u64, usize)>,
}

impl CallAssembler {
  /// Adds one entry of a `delta.tool_calls` array. Returns the call's name
  /// when this fragment named a call for the first time.
  pub fn push(&mut self, fragment: &Value) -> Option<String> {
    let id = fragment["id"].as_str().filter(|s| !s.is_empty());
    let name = fragment["function"]["name"]
      .as_str()
      .filter(|s| !s.is_empty());
    let args = fragment["function"]["arguments"].as_str().unwrap_or("");
    let known = match fragment["index"].as_u64() {
      Some(index) => self
        .by_index
        .iter()
        .find(|(i, _)| *i == index)
        .map(|(_, pos)| *pos),
      // Without an index, anything but a new id continues the last call.
      None => self.calls.len().checked_sub(1),
    };
    // A different id under a known index is a new call: some servers send
    // parallel calls all with the same index (or none).
    let pos = match known {
      Some(pos)
        if id.is_none_or(|id| {
          self.calls[pos].id.is_empty() || self.calls[pos].id == id
        }) =>
      {
        pos
      }
      _ => {
        self.calls.push(ToolCall::default());
        let pos = self.calls.len() - 1;
        if let Some(index) = fragment["index"].as_u64() {
          self.by_index.retain(|(i, _)| *i != index);
          self.by_index.push((index, pos));
        }
        pos
      }
    };
    let call = &mut self.calls[pos];
    let was_unnamed = call.name.is_empty();
    if let Some(id) = id
      && call.id.is_empty()
    {
      call.id = id.to_string();
    }
    // A repeated name is ignored; a name sent in pieces is joined.
    if let Some(name) = name
      && call.name != name
    {
      call.name.push_str(name);
    }
    call.arguments.push_str(args);
    (was_unnamed && !call.name.is_empty()).then(|| call.name.clone())
  }

  /// The complete calls in the order they started. Calls without an id get
  /// one; empty arguments become `{}`.
  pub fn finish(&mut self) -> Vec<ToolCall> {
    self.by_index.clear();
    std::mem::take(&mut self.calls)
      .into_iter()
      .enumerate()
      .filter(|(_, c)| !c.name.is_empty() || !c.arguments.is_empty())
      .map(|(n, mut c)| {
        if c.id.is_empty() {
          c.id = format!("call_{n}");
        }
        if c.arguments.trim().is_empty() {
          c.arguments = "{}".to_string();
        }
        c
      })
      .collect()
  }
}

/// `events` of a whole answer with the tool calls written as text taken
/// out of its text (see [`crate::textcalls`]).
fn recover_calls(events: Vec<Event>, mut text_calls: TextCalls) -> Vec<Event> {
  let native: Vec<ToolCall> = events
    .iter()
    .filter_map(|e| match e {
      Event::ToolCall(c) => Some(c.clone()),
      _ => None,
    })
    .collect();
  let mut out = Vec::new();
  for e in events {
    out.extend(text_calls.push(e));
  }
  out.extend(text_calls.finish(&native));
  out
}

/// The events of a complete (non-streamed) chat completion response.
pub fn parse_whole(text: &str) -> Result<Vec<Event>> {
  let v: Value = serde_json::from_str(text)
    .with_context(|| format!("unexpected data from provider: {text}"))?;
  if v.get("error").is_some_and(|e| !e.is_null()) {
    bail!(explain_error(500, text));
  }
  let message = &v["choices"][0]["message"];
  let mut events = Vec::new();
  for key in ["reasoning_content", "reasoning"] {
    if let Some(t) = message[key].as_str().filter(|t| !t.is_empty()) {
      events.push(Event::Reasoning(t.to_string()));
      break;
    }
  }
  if let Some(t) = message["content"].as_str().filter(|t| !t.is_empty()) {
    events.push(Event::Content(t.to_string()));
  }
  let mut calls = CallAssembler::default();
  for call in message["tool_calls"].as_array().into_iter().flatten() {
    calls.push(call);
  }
  events.extend(calls.finish().into_iter().map(Event::ToolCall));
  if let Some(u) = v.get("usage").filter(|u| !u.is_null()) {
    let u: Usage = serde_json::from_value(u.clone()).unwrap_or_default();
    events.push(u.event());
  }
  Ok(events)
}

pub fn parse_chunk(
  payload: &str,
  calls: &mut CallAssembler,
) -> Result<Vec<Event>> {
  let v: Value = serde_json::from_str(payload)
    .with_context(|| format!("unexpected data from provider: {payload}"))?;
  if v.get("error").is_some_and(|e| !e.is_null()) {
    bail!(explain_error(500, payload));
  }
  let mut events = Vec::new();
  if let Some(delta) = v["choices"].get(0).map(|c| &c["delta"]) {
    for key in ["reasoning_content", "reasoning"] {
      if let Some(t) = delta[key].as_str().filter(|t| !t.is_empty()) {
        events.push(Event::Reasoning(t.to_string()));
        break;
      }
    }
    if let Some(t) = delta["content"].as_str().filter(|t| !t.is_empty()) {
      events.push(Event::Content(t.to_string()));
    }
    for fragment in delta["tool_calls"].as_array().into_iter().flatten() {
      if let Some(name) = calls.push(fragment) {
        events.push(Event::ToolCallStarted(name));
      }
    }
  }
  if let Some(u) = v.get("usage").filter(|u| !u.is_null()) {
    let u: Usage = serde_json::from_value(u.clone()).unwrap_or_default();
    events.push(u.event());
  }
  Ok(events)
}

/// The tools (OpenAI function definitions) with a description each, for
/// every provider: one without, or with an empty one, gets "Tool `name`."
/// with its parameters' names. gpt-oss on Vertex refuses a request with
/// such a tool (400 "'dict object' has no attribute 'function'"). None
/// when every tool has one already.
pub fn described(tools: &Value) -> Option<Value> {
  let list = tools.as_array()?;
  let lacks = |t: &Value| {
    !crate::web::native::is_server_tool(t)
      && t["function"]["name"].is_string()
      && t["function"]["description"]
        .as_str()
        .is_none_or(|d| d.trim().is_empty())
  };
  if !list.iter().any(lacks) {
    return None;
  }
  let fixed = list
    .iter()
    .map(|t| {
      if !lacks(t) {
        return t.clone();
      }
      let f = &t["function"];
      let name = f["name"].as_str().unwrap_or_default();
      let mut t = t.clone();
      t["function"]["description"] = json!(format!(
        "Tool `{name}`.{}",
        parameters_note(&f["parameters"])
      ));
      t
    })
    .collect();
  Some(Value::Array(fixed))
}

/// " Parameters: `a`, `b`." for a schema with properties `a` and `b`;
/// empty without any.
pub fn parameters_note(schema: &Value) -> String {
  let Some(props) = schema["properties"].as_object() else {
    return String::new();
  };
  if props.is_empty() {
    return String::new();
  }
  let names: Vec<String> = props.keys().map(|k| format!("`{k}`")).collect();
  format!(" Parameters: {}.", names.join(", "))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn every_tool_offered_has_a_description() {
    let tools = json!([
      {"type": "function", "function": {"name": "read_file",
        "description": "Read a file.", "parameters": {"type": "object"}}},
      {"type": "function", "function": {"name": "bare",
        "parameters": {"type": "object", "properties": {
          "depth": {"type": "integer"}, "path": {"type": "string"}}}}},
      {"type": "function", "function": {"name": "blank",
        "description": "  ", "parameters": {"type": "object"}}},
      {"type": "function", "function": {"name": "nothing"}},
      {"type": "web_search_20250305", "name": "web_search"}
    ]);
    let fixed = described(&tools).unwrap();
    let about = |i: usize| fixed[i]["function"]["description"].clone();
    assert_eq!(about(0), "Read a file.");
    assert_eq!(about(1), "Tool `bare`. Parameters: `depth`, `path`.");
    assert_eq!(about(2), "Tool `blank`.");
    assert_eq!(about(3), "Tool `nothing`.");
    assert_eq!(
      fixed[1]["function"]["parameters"],
      tools[1]["function"]["parameters"]
    );
    // The provider's own tools go as they are.
    assert_eq!(fixed[4], tools[4]);
    // Nothing to do: no copy.
    let fine = json!([fixed[0].clone(), fixed[1].clone()]);
    assert!(described(&fine).is_none());
    // The Messages API gets the description too.
    let claude = anthropic::convert_tools(&fixed);
    assert_eq!(claude[3]["description"], "Tool `nothing`.");
  }

  /// Error answers as the providers send them when a request does not fit
  /// the window (and some that look alike but are not about it).
  #[test]
  fn context_overflow_errors_are_recognized() {
    let anthropic = concat!(
      r#"{"type":"error","error":{"type":"invalid_request_error","#,
      r#""message":"prompt is too long: 215034 tokens > 200000 maximum"}}"#
    );
    let anthropic_bytes = concat!(
      r#"{"type":"error","error":{"type":"request_too_large","#,
      r#""message":"Request exceeds the maximum size"}}"#
    );
    let openai = concat!(
      r#"{"error":{"message":"This model's maximum context length is "#,
      r#"128000 tokens. However, your messages resulted in 130211 tokens. "#,
      r#"Please reduce the length of the messages.","type":"#,
      r#""invalid_request_error","param":"messages","code":"#,
      r#""context_length_exceeded"}}"#
    );
    let litellm = concat!(
      r#"{"error":{"message":"litellm.ContextWindowExceededError: "#,
      r#"litellm.BadRequestError: ContextWindowExceededError: "#,
      r#"VertexAIException - The input token count (1200000) exceeds the "#,
      r#"maximum number of tokens allowed (1048576).","type":null,"#,
      r#""param":null,"code":"400"}}"#
    );
    let gemini = concat!(
      r#"[{"error":{"code":400,"message":"The input token count (1100000) "#,
      r#"exceeds the maximum number of tokens allowed (1048576).","#,
      r#""status":"INVALID_ARGUMENT"}}]"#
    );
    let mistral = concat!(
      r#"{"object":"error","message":"Prompt contains 140000 tokens and 0 "#,
      r#"draft tokens, too large for model with 131072 maximum context "#,
      r#"length","type":"invalid_request_invalid_args"}"#
    );
    for (status, body) in [
      (400, anthropic),
      (413, anthropic_bytes),
      (400, openai),
      (400, litellm),
      (400, gemini),
      (400, mistral),
    ] {
      assert!(is_context_overflow(status, body), "{body}");
      let e = http_error(status, body);
      assert!(is_overflow(&e), "{body}");
      assert!(is_overflow(&e.context("more")), "through context");
    }
    let rate = concat!(
      r#"{"error":{"message":"Request too large for gpt-5 on tokens per "#,
      r#"min (TPM): Limit 30000, Requested 50000.","type":"tokens","#,
      r#""code":"rate_limit_exceeded"}}"#
    );
    assert!(!is_context_overflow(429, rate));
    assert!(!is_context_overflow(400, r#"{"error":{"message":"bad"}}"#));
    assert!(!is_context_overflow(500, anthropic));
    let e = http_error(400, openai);
    assert!(e.to_string().contains("/compact"), "{e}");
    assert!(e.to_string().contains("maximum context"), "{e}");
  }

  fn parse_chunk_alone(payload: &str) -> Result<Vec<Event>> {
    parse_chunk(payload, &mut CallAssembler::default())
  }

  /// Feeds a whole SSE stream through the parser and the assembler, split
  /// into two network chunks at `cut`, the way `ChatStream` does.
  fn stream_events(stream: &[u8], cut: usize) -> Vec<Event> {
    let mut parser = SseParser::default();
    let mut calls = CallAssembler::default();
    let mut events = Vec::new();
    for part in [&stream[..cut], &stream[cut..]] {
      for payload in parser.push(part) {
        if payload == "[DONE]" {
          continue;
        }
        events.extend(parse_chunk(&payload, &mut calls).unwrap());
      }
    }
    events.extend(calls.finish().into_iter().map(Event::ToolCall));
    events
  }

  fn call(id: &str, name: &str, arguments: &str) -> ToolCall {
    ToolCall {
      id: id.into(),
      name: name.into(),
      arguments: arguments.into(),
    }
  }

  fn only_calls(events: Vec<Event>) -> Vec<ToolCall> {
    events
      .into_iter()
      .filter_map(|e| match e {
        Event::ToolCall(c) => Some(c),
        _ => None,
      })
      .collect()
  }

  /// One call streamed OpenAI style: id and name first, then the arguments
  /// in pieces (one of them cutting "ü" in half on the wire).
  const ONE_CALL: &str = concat!(
    r#"data: {"choices":[{"delta":{"role":"assistant","content":null,"#,
    r#""tool_calls":[{"index":0,"id":"call_a","type":"function","#,
    r#""function":{"name":"read_file","arguments":""}}]}}]}"#,
    "\n\n",
    r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"#,
    r#""function":{"arguments":"{\"path\": \"s"}}]}}]}"#,
    "\n\n",
    r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"#,
    r#""function":{"arguments":"rc/grüße.rs\"}"}}]}}]}"#,
    "\n\n",
    r#"data: {"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
    "\n\n",
    "data: [DONE]\n\n",
  );

  /// As Vertex AI (through LiteLLM) streams Llama 4 Maverick's call: the
  /// text and the whole call in one delta, one index. The call's name is
  /// taken as sent; a wrong one (seen: `spawn_agent` with the arguments of
  /// update_tasks) comes from the server, not from putting pieces
  /// together.
  #[test]
  fn text_and_a_whole_call_in_one_delta() {
    let stream = concat!(
      r#"data: {"id":"M4","object":"chat.completion.chunk","choices":[{"#,
      r#""index":0,"delta":{"content":"\n\n","tool_calls":[{"id":"#,
      r#""function-call-b151","function":{"arguments":"#,
      r#""{\"tasks\":\"[{'title': 'Build', 'state': 'done'}]\"}","#,
      r#""name":"spawn_agent"},"type":"function","index":0}]}}]}"#,
      "

",
      r#"data: {"id":"M4","choices":[{"finish_reason":"tool_calls","#,
      r#""index":0,"delta":{}}]}"#,
      "

",
      "data: [DONE]

",
    )
    .as_bytes();
    for cut in 0..=stream.len() {
      assert_eq!(
        stream_events(stream, cut),
        vec![
          Event::Content("\n\n".into()),
          Event::ToolCallStarted("spawn_agent".into()),
          Event::ToolCall(call(
            "function-call-b151",
            "spawn_agent",
            r#"{"tasks":"[{'title': 'Build', 'state': 'done'}]"}"#
          )),
        ],
        "cut at {cut}"
      );
    }
  }

  #[test]
  fn tool_call_split_at_every_byte_is_assembled() {
    let stream = ONE_CALL.as_bytes();
    for cut in 0..=stream.len() {
      let events = stream_events(stream, cut);
      assert_eq!(
        events,
        vec![
          Event::ToolCallStarted("read_file".into()),
          Event::ToolCall(call(
            "call_a",
            "read_file",
            r#"{"path": "src/grüße.rs"}"#
          )),
        ],
        "cut at {cut}"
      );
    }
  }

  #[test]
  fn parallel_calls_interleaved_by_index() {
    let stream = concat!(
      r#"data: {"choices":[{"delta":{"content":"Let me look.","#,
      r#""tool_calls":[{"index":0,"id":"c0","function":{"name":"read_file","#,
      r#""arguments":"{\"pa"}},{"index":1,"id":"c1","#,
      r#""function":{"name":"list_files","arguments":""}}]}}]}"#,
      "\n\n",
      r#"data: {"choices":[{"delta":{"tool_calls":[{"index":1,"#,
      r#""function":{"arguments":"{\"recursive\""}}]}}]}"#,
      "\n\n",
      r#"data: {"choices":[{"delta":{"tool_calls":[{"index":0,"#,
      r#""function":{"arguments":"th\":\"a\"}"}}]}}]}"#,
      "\n\n",
      r#"data: {"choices":[{"delta":{"tool_calls":[{"index":1,"#,
      r#""function":{"arguments":":true}"}}]}}]}"#,
      "\n\n",
      "data: [DONE]\n\n",
    )
    .as_bytes();
    for cut in 0..=stream.len() {
      let events = stream_events(stream, cut);
      assert_eq!(events[0], Event::Content("Let me look.".into()));
      assert_eq!(
        only_calls(events),
        vec![
          call("c0", "read_file", r#"{"path":"a"}"#),
          call("c1", "list_files", r#"{"recursive":true}"#),
        ],
        "cut at {cut}"
      );
    }
  }

  #[test]
  fn calls_without_index_or_with_a_shared_index() {
    // Complete calls in one fragment each, as some servers send them: all
    // with index 0, or with no index at all.
    for index in [r#""index":0,"#, ""] {
      let mut calls = CallAssembler::default();
      for (id, path) in [("x1", "a"), ("x2", "b")] {
        let fragment: Value = serde_json::from_str(&format!(
          r#"{{{index}"id":"{id}","function":{{"name":"read_file",
             "arguments":"{{\"path\":\"{path}\"}}"}}}}"#
        ))
        .unwrap();
        calls.push(&fragment);
      }
      assert_eq!(
        calls.finish(),
        vec![
          call("x1", "read_file", r#"{"path":"a"}"#),
          call("x2", "read_file", r#"{"path":"b"}"#),
        ],
        "{index}"
      );
    }
  }

  #[test]
  fn missing_ids_and_arguments_are_filled_in() {
    let mut calls = CallAssembler::default();
    let fragment = json!({"index": 3, "function": {"name": "list_files"}});
    calls.push(&fragment);
    // The same name sent again is not doubled.
    calls.push(&fragment);
    assert_eq!(calls.finish(), vec![call("call_0", "list_files", "{}")]);
  }

  #[test]
  fn whole_response_with_tool_calls() {
    let events = parse_whole(
      r#"{"choices":[{"finish_reason":"tool_calls","index":0,"message":{
          "role":"assistant","content":null,
          "reasoning_content":"We need to look.",
          "tool_calls":[{"index":0,"id":"c9","type":"function",
            "function":{"name":"list_files",
              "arguments":"{\"recursive\": true}"}}]}}],
          "usage":{"prompt_tokens":740,"completion_tokens":38}}"#,
    )
    .unwrap();
    assert_eq!(
      events,
      vec![
        Event::Reasoning("We need to look.".into()),
        Event::ToolCall(call("c9", "list_files", r#"{"recursive": true}"#)),
        Event::Usage {
          prompt: 740,
          completion: 38,
          cost: None,
          cache_read: 0,
          cache_write: 0,
        },
      ]
    );
  }

  #[test]
  fn messages_with_tool_calls_serialize_like_openai() {
    let mut msg = Message::new("assistant", "");
    msg.tool_calls = Some(vec![call("c1", "read_file", r#"{"path":"a"}"#)]);
    assert_eq!(
      serde_json::to_value(&msg).unwrap(),
      json!({
        "role": "assistant",
        "content": null,
        "tool_calls": [{
          "id": "c1",
          "type": "function",
          "function": {"name": "read_file", "arguments": "{\"path\":\"a\"}"}
        }]
      })
    );
    let mut result = Message::new("tool", "file text");
    result.tool_call_id = Some("c1".into());
    assert_eq!(
      serde_json::to_value(&result).unwrap(),
      json!({"role": "tool", "content": "file text", "tool_call_id": "c1"})
    );
    assert_eq!(
      serde_json::to_value(Message::new("user", "hi")).unwrap(),
      json!({"role": "user", "content": "hi"})
    );
    for m in [msg, result, Message::new("user", "hi")] {
      let back: Message =
        serde_json::from_value(serde_json::to_value(&m).unwrap()).unwrap();
      assert_eq!(back, m);
    }
  }

  #[test]
  fn sse_handles_split_lines_and_split_utf8() {
    let stream = "data: {\"a\":\"Grüße\"}\n\ndata: [DONE]\n\n".as_bytes();
    // Every possible split point, including inside the two-byte "ü".
    for cut in 0..stream.len() {
      let mut p = SseParser::default();
      let mut got = p.push(&stream[..cut]);
      got.extend(p.push(&stream[cut..]));
      assert_eq!(got, vec!["{\"a\":\"Grüße\"}", "[DONE]"], "cut at {cut}");
    }
  }

  #[test]
  fn sse_ignores_comments_and_crlf() {
    let mut p = SseParser::default();
    let got = p.push(b": keep-alive\r\ndata: x\r\n\r\n");
    assert_eq!(got, vec!["x"]);
  }

  #[test]
  fn chunk_with_content_reasoning_and_usage() {
    let ev = parse_chunk_alone(
      r#"{"choices":[{"delta":{"content":"Hi","reasoning_content":"hm"}}],
          "usage":{"prompt_tokens":3,"completion_tokens":5,"cost":0.01}}"#,
    )
    .unwrap();
    assert_eq!(
      ev,
      vec![
        Event::Reasoning("hm".into()),
        Event::Content("Hi".into()),
        Event::Usage {
          prompt: 3,
          completion: 5,
          cost: Some(0.01),
          cache_read: 0,
          cache_write: 0,
        },
      ]
    );
  }

  #[test]
  fn empty_delta_yields_nothing() {
    let ev = parse_chunk_alone(r#"{"choices":[{"delta":{}}]}"#).unwrap();
    assert!(ev.is_empty());
  }

  #[test]
  fn error_chunk_is_an_error() {
    assert!(parse_chunk_alone(r#"{"error":{"message":"boom"}}"#).is_err());
  }

  #[test]
  fn budget_error_is_explained() {
    let body = r#"{"error":{"message":"Budget has been exceeded! Key=x",
                  "type":"budget_exceeded","code":"422"}}"#;
    assert!(explain_error(422, body).contains("budget on this key is used up"));
  }

  #[test]
  fn auth_error_is_explained() {
    let body = r#"{"error":{"message":"Authentication Error",
                  "type":"auth_error"}}"#;
    assert!(explain_error(401, body).contains("rejected the key"));
  }
}
