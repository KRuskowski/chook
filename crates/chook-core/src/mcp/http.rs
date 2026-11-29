//! The Streamable HTTP transport, for the host (see [`super::host`]):
//! one POST per message, answered with JSON or with a stream of
//! server-sent events scoped to the request. The client side decides the
//! protocol (which headers, which era); this module moves the bytes,
//! keeps a legacy server's `Mcp-Session-Id`, sends the token, and reports
//! HTTP failures as such, never as the server's JSON-RPC errors.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::Value;

/// Most bytes of one message or of an error body that are read.
const MESSAGE_LIMIT: usize = 32 * 1024 * 1024;
/// Most bytes of an error body that are passed on.
const BODY_SHOWN: usize = 4096;

/// What a request ended with, besides messages.
#[derive(Debug, Clone, PartialEq)]
pub enum Failure {
  /// The server answered with this status and body.
  Status(u16, String),
  /// No answer: the connection failed.
  Network(String),
}

/// A connection to one HTTP server.
pub struct Http {
  client: reqwest::Client,
  url: String,
  headers: BTreeMap<String, String>,
  /// `Authorization: Bearer ...`, when the server takes a token.
  token: Mutex<Option<String>>,
  key_cmd: Option<String>,
  /// The legacy session (`Mcp-Session-Id`), once the server gave one.
  session: Mutex<Option<String>>,
  /// Requests in flight, by JSON-RPC id, to cancel them.
  inflight: Mutex<HashMap<String, tokio::task::AbortHandle>>,
}

/// Parses a stream of server-sent events: the `data` of each event, in
/// order. Comment lines and other fields are skipped.
#[derive(Default)]
pub struct SseParser {
  line: Vec<u8>,
  data: Vec<u8>,
  has_data: bool,
}

impl SseParser {
  /// Feeds bytes; returns the events completed by them.
  pub fn feed(&mut self, bytes: &[u8]) -> Vec<String> {
    let mut out = Vec::new();
    for &b in bytes {
      if b == b'\n' {
        let mut line = std::mem::take(&mut self.line);
        if line.last() == Some(&b'\r') {
          line.pop();
        }
        self.field(&line, &mut out);
      } else if self.line.len() < MESSAGE_LIMIT {
        self.line.push(b);
      }
    }
    out
  }

  /// The event still open when the stream ended, if any.
  pub fn finish(&mut self) -> Vec<String> {
    let mut out = Vec::new();
    if !self.line.is_empty() {
      let line = std::mem::take(&mut self.line);
      self.field(&line, &mut out);
    }
    self.field(b"", &mut out);
    out
  }

  fn field(&mut self, line: &[u8], out: &mut Vec<String>) {
    if line.is_empty() {
      if self.has_data {
        let data = std::mem::take(&mut self.data);
        out.push(String::from_utf8_lossy(&data).into_owned());
        self.has_data = false;
      }
      return;
    }
    if line.starts_with(b":") {
      return;
    }
    let (name, value) = match line.iter().position(|&b| b == b':') {
      Some(i) => {
        let v = &line[i + 1..];
        (&line[..i], v.strip_prefix(b" ").unwrap_or(v))
      }
      None => (line, &b""[..]),
    };
    if name == b"data" {
      if self.has_data {
        self.data.push(b'\n');
      }
      if self.data.len() + value.len() <= MESSAGE_LIMIT {
        self.data.extend_from_slice(value);
      }
      self.has_data = true;
    }
  }
}

fn id_key(id: &Value) -> String {
  id.to_string()
}

impl Http {
  /// A connection; `token` is the bearer token, if any.
  pub fn new(
    url: String,
    headers: BTreeMap<String, String>,
    token: Option<String>,
    key_cmd: Option<String>,
  ) -> Result<Http, String> {
    let client = reqwest::Client::builder()
      .connect_timeout(Duration::from_secs(20))
      .build()
      .map_err(|e| format!("{e}"))?;
    Ok(Http {
      client,
      url,
      headers,
      token: Mutex::new(token),
      key_cmd,
      session: Mutex::new(None),
      inflight: Mutex::new(HashMap::new()),
    })
  }

  /// Posts `message` with `extra` headers; every message of the answer
  /// goes to `on_message`, a failure to `on_failure` (with the request's
  /// id). Runs on `rt`.
  pub fn post(
    self: &Arc<Self>,
    rt: &tokio::runtime::Handle,
    message: Value,
    extra: BTreeMap<String, String>,
    on_message: Arc<dyn Fn(Value) + Send + Sync>,
    on_failure: Arc<dyn Fn(Option<Value>, Failure) + Send + Sync>,
  ) {
    let id = message
      .get("id")
      .filter(|_| message.get("method").is_some())
      .cloned();
    let this = Arc::clone(self);
    let key = id.as_ref().map(id_key);
    // Held while the task is spawned and recorded, so that a task that
    // ends at once removes its own entry only after it was put there.
    let mut inflight = self.inflight.lock().expect("inflight");
    let task_key = key.clone();
    let task = rt.spawn(async move {
      let result = this.exchange(&message, &extra, &on_message, true).await;
      if let Some(k) = &task_key {
        this.inflight.lock().expect("inflight").remove(k);
      }
      if let Err(f) = result {
        on_failure(id, f);
      }
    });
    if let Some(k) = key {
      inflight.insert(k, task.abort_handle());
    }
  }

  /// Stops waiting for the answer to request `id` (closing its stream is
  /// how Streamable HTTP cancels).
  pub fn cancel(&self, id: &Value) {
    if let Some(h) = self.inflight.lock().expect("inflight").remove(&id_key(id))
    {
      h.abort();
    }
  }

  /// Ends everything: requests in flight, and a legacy session (DELETE).
  pub async fn close(&self) {
    for (_, h) in self.inflight.lock().expect("inflight").drain() {
      h.abort();
    }
    let session = self.session.lock().expect("session").take();
    if let Some(s) = session {
      let _ = self
        .client
        .delete(&self.url)
        .header("Mcp-Session-Id", s)
        .timeout(Duration::from_secs(3))
        .send()
        .await;
    }
  }

  fn request(
    &self,
    message: &Value,
    extra: &BTreeMap<String, String>,
  ) -> reqwest::RequestBuilder {
    let mut req = self
      .client
      .post(&self.url)
      .header("Content-Type", "application/json")
      .header("Accept", "application/json, text/event-stream");
    for (k, v) in self.headers.iter().chain(extra) {
      req = req.header(k, v);
    }
    if let Some(t) = self.token.lock().expect("token").as_deref() {
      req = req.header("Authorization", format!("Bearer {t}"));
    }
    if let Some(s) = self.session.lock().expect("session").as_deref() {
      req = req.header("Mcp-Session-Id", s);
    }
    req.body(serde_json::to_vec(message).unwrap_or_default())
  }

  async fn exchange(
    &self,
    message: &Value,
    extra: &BTreeMap<String, String>,
    on_message: &Arc<dyn Fn(Value) + Send + Sync>,
    may_retry: bool,
  ) -> Result<(), Failure> {
    let resp = self
      .request(message, extra)
      .send()
      .await
      .map_err(|e| Failure::Network(network_error(&e)))?;
    let status = resp.status().as_u16();
    if let Some(s) = resp
      .headers()
      .get("mcp-session-id")
      .and_then(|v| v.to_str().ok())
    {
      *self.session.lock().expect("session") = Some(s.to_string());
    }
    if status == 401
      && may_retry
      && let Some(cmd) = self.key_cmd.clone()
    {
      let fresh =
        tokio::task::spawn_blocking(move || crate::config::run_key_cmd(&cmd))
          .await;
      if let Ok(Ok(t)) = fresh {
        *self.token.lock().expect("token") = Some(t);
        return Box::pin(self.exchange(message, extra, on_message, false))
          .await;
      }
    }
    if status == 404
      && message["method"] != "initialize"
      && self.session.lock().expect("session").take().is_some()
    {
      // The legacy session is gone; the client starts a new one.
      return Err(Failure::Status(404, "the session expired".into()));
    }
    let kind = resp
      .headers()
      .get("content-type")
      .and_then(|v| v.to_str().ok())
      .unwrap_or("")
      .to_ascii_lowercase();
    if !(200..300).contains(&status) {
      let body = read_limited(resp, BODY_SHOWN).await;
      return Err(Failure::Status(status, body));
    }
    if status == 202 || status == 204 {
      return Ok(());
    }
    if kind.starts_with("text/event-stream") {
      let mut parser = SseParser::default();
      let mut stream = resp.bytes_stream();
      while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|e| Failure::Network(network_error(&e)))?;
        for data in parser.feed(&chunk) {
          emit_json(&data, on_message);
        }
      }
      for data in parser.finish() {
        emit_json(&data, on_message);
      }
      return Ok(());
    }
    let body = read_limited(resp, MESSAGE_LIMIT).await;
    if body.trim().is_empty() {
      return Ok(());
    }
    emit_json(&body, on_message);
    Ok(())
  }
}

/// One message, or a batch of them (2025-03-26 allowed batches).
fn emit_json(text: &str, on_message: &Arc<dyn Fn(Value) + Send + Sync>) {
  match serde_json::from_str::<Value>(text) {
    Ok(Value::Array(list)) => list.into_iter().for_each(|m| on_message(m)),
    Ok(m) => on_message(m),
    Err(_) => {}
  }
}

async fn read_limited(resp: reqwest::Response, max: usize) -> String {
  let mut out = Vec::new();
  let mut stream = resp.bytes_stream();
  while let Some(Ok(chunk)) = stream.next().await {
    out.extend_from_slice(&chunk);
    if out.len() >= max {
      out.truncate(max);
      break;
    }
  }
  String::from_utf8_lossy(&out).into_owned()
}

fn network_error(e: &reqwest::Error) -> String {
  let mut text = e.to_string();
  let mut source = std::error::Error::source(e);
  while let Some(s) = source {
    text.push_str(&format!(": {s}"));
    source = s.source();
  }
  text
}

/// A header value as Streamable HTTP wants it: as it is when it is plain
/// visible ASCII without surrounding spaces, else `=?base64?...?=`.
pub fn header_value(value: &str) -> String {
  let plain = !value.is_empty()
    && value
      .bytes()
      .all(|b| (0x20..=0x7e).contains(&b) || b == b'\t')
    && value.trim() == value
    && !(value.starts_with("=?base64?") && value.ends_with("?="));
  if plain {
    value.to_string()
  } else {
    format!(
      "=?base64?{}?=",
      crate::attach::encode_base64(value.as_bytes())
    )
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn sse_events_are_split_and_joined() {
    let mut p = SseParser::default();
    let mut got = p.feed(b": keep-alive\r\nevent: message\r\ndata: {\"a\"");
    assert!(got.is_empty());
    got.extend(p.feed(b":1}\r\n\r\ndata: x\ndata: y\n\nid: 3\n"));
    got.extend(p.feed(b"data:z"));
    got.extend(p.finish());
    assert_eq!(got, ["{\"a\":1}", "x\ny", "z"]);
  }

  #[test]
  fn header_values_are_encoded_when_not_plain() {
    assert_eq!(header_value("us-west1"), "us-west1");
    assert_eq!(
      header_value("Hello, 世界"),
      "=?base64?SGVsbG8sIOS4lueVjA==?="
    );
    assert_eq!(header_value(" padded "), "=?base64?IHBhZGRlZCA=?=");
    assert_eq!(header_value("line1\nline2"), "=?base64?bGluZTEKbGluZTI=?=");
    assert_eq!(
      header_value("=?base64?literal?="),
      "=?base64?PT9iYXNlNjQ/bGl0ZXJhbD89?="
    );
  }
}
