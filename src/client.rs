//! HTTP client for the LiteLLM gateway (OpenAI-compatible API).

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use futures_util::StreamExt;
use futures_util::stream::BoxStream;
use reqwest::RequestBuilder;
use reqwest::header::HeaderMap;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::config::{Auth, Provider};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Message {
  pub role: String,
  pub content: String,
}

impl Message {
  pub fn new(role: &str, content: impl Into<String>) -> Message {
    Message {
      role: role.to_string(),
      content: content.into(),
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
}

#[derive(Debug, Clone, PartialEq)]
pub enum Event {
  Content(String),
  Reasoning(String),
  Usage {
    prompt: u64,
    completion: u64,
    cost: Option<f64>,
  },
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
  pub temperature: Option<f32>,
  pub max_tokens: Option<u32>,
}

#[derive(Clone)]
pub struct Client {
  http: reqwest::Client,
  base: String,
  key: Option<String>,
  auth: Auth,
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
      key: provider.key.clone(),
      auth: provider.auth.clone(),
    })
  }

  /// Attaches the key the way the provider expects it.
  fn authed(&self, req: RequestBuilder) -> RequestBuilder {
    let Some(key) = &self.key else { return req };
    match &self.auth {
      Auth::Bearer => req.bearer_auth(key),
      Auth::Header(name) => req.header(name.as_str(), key.as_str()),
      Auth::Query(name) => req.query(&[(name.as_str(), key.as_str())]),
      Auth::None => req,
    }
  }

  /// Gateway root without the trailing /v1 (for LiteLLM's own endpoints).
  fn root(&self) -> &str {
    self.base.strip_suffix("/v1").unwrap_or(&self.base)
  }

  pub async fn models(&self) -> Result<Vec<String>> {
    let resp = self
      .authed(self.http.get(format!("{}/models", self.base)))
      .send()
      .await
      .context("cannot reach the provider")?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
      bail!(
        "this provider does not list its models (HTTP 404 for {}/models); \
         see its documentation for model names",
        self.base
      );
    }
    let body: Value = check(resp).await?.json().await?;
    let mut names: Vec<String> = body["data"]
      .as_array()
      .map(|a| {
        a.iter()
          .filter_map(|m| m["id"].as_str().map(str::to_string))
          .collect()
      })
      .unwrap_or_default();
    names.sort();
    Ok(names)
  }

  pub async fn key_info(&self) -> Result<KeyInfo> {
    let resp = self
      .authed(self.http.get(format!("{}/key/info", self.root())))
      .send()
      .await
      .context("cannot reach the provider")?;
    let body: Value = check(resp).await?.json().await?;
    serde_json::from_value(body["info"].clone())
      .context("unexpected /key/info response")
  }

  /// Starts a streaming chat completion. Resolves once the gateway has
  /// answered with headers (which can take ~40 s on a cold start).
  pub async fn chat(
    &self,
    model: &str,
    messages: &[Message],
    opts: &Options,
  ) -> Result<ChatStream> {
    let mut body = json!({
      "model": model,
      "messages": messages,
      "stream": true,
      "stream_options": {"include_usage": true},
    });
    if let Some(t) = opts.temperature {
      body["temperature"] = json!(t);
    }
    if let Some(n) = opts.max_tokens {
      body["max_tokens"] = json!(n);
    }
    let resp = self
      .authed(self.http.post(format!("{}/chat/completions", self.base)))
      .json(&body)
      .send()
      .await
      .context("cannot reach the provider")?;
    let resp = check(resp).await?;
    let budget = budget_from_headers(resp.headers());
    Ok(ChatStream {
      bytes: resp.bytes_stream().boxed(),
      parser: SseParser::default(),
      queue: Vec::new(),
      done: false,
      budget,
    })
  }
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

/// Turns a non-2xx response into a readable error.
async fn check(resp: reqwest::Response) -> Result<reqwest::Response> {
  let status = resp.status();
  if status.is_success() {
    return Ok(resp);
  }
  let text = resp.text().await.unwrap_or_default();
  Err(anyhow!(explain_error(status.as_u16(), &text)))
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
  if status == 401 || kind == "auth_error" {
    return "the provider rejected the key. Check the key source with \
            `chook --providers`."
      .to_string();
  }
  if message.contains("Invalid model name") {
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
  queue: Vec<Event>,
  done: bool,
  pub budget: Budget,
}

impl ChatStream {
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
            if payload == "[DONE]" {
              self.done = true;
              break;
            }
            self.queue.extend(parse_chunk(&payload)?);
          }
        }
        None => self.done = true,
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

pub fn parse_chunk(payload: &str) -> Result<Vec<Event>> {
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
  }
  if let Some(u) = v.get("usage").filter(|u| !u.is_null()) {
    let u: Usage = serde_json::from_value(u.clone()).unwrap_or_default();
    events.push(Event::Usage {
      prompt: u.prompt_tokens,
      completion: u.completion_tokens,
      cost: u.cost,
    });
  }
  Ok(events)
}

#[cfg(test)]
mod tests {
  use super::*;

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
    let ev = parse_chunk(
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
          cost: Some(0.01)
        },
      ]
    );
  }

  #[test]
  fn empty_delta_yields_nothing() {
    let ev = parse_chunk(r#"{"choices":[{"delta":{}}]}"#).unwrap();
    assert!(ev.is_empty());
  }

  #[test]
  fn error_chunk_is_an_error() {
    assert!(parse_chunk(r#"{"error":{"message":"boom"}}"#).is_err());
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
