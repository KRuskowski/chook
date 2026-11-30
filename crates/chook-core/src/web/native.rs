//! The provider's own web search: Claude's `web_search` server tool.
//!
//! With `[web] search = "provider"` (the default for a provider that
//! speaks the Claude Messages API), the request carries the server tool
//! instead of chook's `web_search` function. The model searches inside
//! its answer; Anthropic runs the searches and sends the results back as
//! content blocks (`server_tool_use`, `web_search_tool_result`), which
//! chook keeps with the conversation and sends back unchanged, as the API
//! requires (their `encrypted_content` restores the results for later
//! requests).
//!
//! chook uses the basic version, [`TOOL_TYPE`]: it works with every
//! Claude model and platform, and the searches stay plain blocks. The
//! later versions (`web_search_20260209`, `_20260318`) filter results with
//! code the model runs on Anthropic's side, which adds code execution
//! blocks to the answer and is not covered by zero data retention.
//!
//! Each search costs [`PRICE_PER_SEARCH`] on top of the tokens (Claude
//! API price: 10 USD per 1,000 searches); results count as input tokens.

use serde_json::{Value, json};

use super::search::Hit;

/// The server tool's type.
pub const TOOL_TYPE: &str = "web_search_20250305";
/// Its name; the same as chook's own tool, which is not sent with it.
pub const TOOL_NAME: &str = "web_search";
/// Searches one answer may run.
pub const MAX_USES: u32 = 5;
/// USD per search on the Claude API.
pub const PRICE_PER_SEARCH: f64 = 0.01;
/// Most domains the API takes in `blocked_domains`.
const MAX_DOMAINS: usize = 64;

/// The tool definition. `blocked` are domains the user's deny rules
/// name, which the provider leaves out of the results (a domain covers
/// its subdomains).
pub fn tool(blocked: &[String]) -> Value {
  let mut t = json!({
    "type": TOOL_TYPE,
    "name": TOOL_NAME,
    "max_uses": MAX_USES,
  });
  let domains: Vec<&String> = blocked.iter().take(MAX_DOMAINS).collect();
  if !domains.is_empty() {
    t["blocked_domains"] = json!(domains);
  }
  t
}

/// Whether a tool definition is a provider's tool, sent as it is (not a
/// function).
pub fn is_server_tool(def: &Value) -> bool {
  def.get("function").is_none()
    && def["type"].as_str().is_some_and(|t| t != "function")
    && def["name"].is_string()
}

/// The domain a deny rule's glob names, as `blocked_domains` takes it:
/// `docs.rs`, or `example.com` for `*.example.com`; none for globs that
/// are more than that.
pub fn blocked_domain(glob: &str) -> Option<String> {
  let d = glob.strip_prefix("*.").unwrap_or(glob);
  let plain = d.contains('.')
    && !d.starts_with('.')
    && d
      .chars()
      .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
  plain.then(|| d.to_ascii_lowercase())
}

/// The query of a `server_tool_use` block of the search.
pub fn query_of(block: &Value) -> Option<String> {
  if block["type"] != "server_tool_use" || block["name"] != TOOL_NAME {
    return None;
  }
  block["input"]["query"].as_str().map(str::to_string)
}

/// The results of a `web_search_tool_result` block, or its error code.
pub fn results_of(block: &Value) -> Result<Vec<Hit>, String> {
  let content = &block["content"];
  if let Some(list) = content.as_array() {
    return Ok(
      list
        .iter()
        .filter(|r| r["type"] == "web_search_result")
        .filter_map(|r| {
          Some(Hit {
            title: r["title"].as_str().unwrap_or("").to_string(),
            url: r["url"].as_str()?.to_string(),
            snippet: r["page_age"]
              .as_str()
              .map(|a| format!("updated {a}"))
              .unwrap_or_default(),
          })
        })
        .collect(),
    );
  }
  Err(
    content["error_code"]
      .as_str()
      .unwrap_or("unavailable")
      .to_string(),
  )
}

/// An error code of the search, for people.
pub fn explain(code: &str) -> String {
  match code {
    "max_uses_exceeded" => {
      format!("the answer used its {MAX_USES} searches")
    }
    "too_many_requests" => "too many searches; the provider said wait".into(),
    "query_too_long" => "the query was too long".into(),
    "invalid_tool_input" => "the query was not valid".into(),
    "request_too_large" => "the request was too large".into(),
    other => format!("the provider's search failed ({other})"),
  }
}
