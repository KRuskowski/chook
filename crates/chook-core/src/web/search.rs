//! Web search through a search service's API: SearXNG (its JSON
//! format), Brave Search or Tavily. Results are titles, addresses and
//! short snippets; the model fetches the pages it needs with `web_fetch`.
//! Search engines' HTML pages are never scraped.
//!
//! The search a provider runs itself (Claude's server tool) is not here:
//! it happens inside the model's answer (see [`super::native`]).

use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use reqwest::Url;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Longest query sent.
pub const QUERY_MAX: usize = 400;
/// Most results one search returns.
pub const LIMIT_MAX: usize = 10;
/// Results when the model asks for no number.
pub const LIMIT_DEFAULT: usize = 5;
/// Longest snippet kept.
const SNIPPET_MAX: usize = 400;
const TIMEOUT: Duration = Duration::from_secs(20);

/// Brave Search's web search endpoint.
pub const BRAVE_URL: &str = "https://api.search.brave.com/res/v1/web/search";
/// Tavily's search endpoint.
pub const TAVILY_URL: &str = "https://api.tavily.com/search";

/// A search service.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Backend {
  Searxng,
  Brave,
  Tavily,
}

impl Backend {
  pub fn name(self) -> &'static str {
    match self {
      Backend::Searxng => "searxng",
      Backend::Brave => "brave",
      Backend::Tavily => "tavily",
    }
  }

  /// Its own name, for people.
  pub fn label(self) -> &'static str {
    match self {
      Backend::Searxng => "SearXNG",
      Backend::Brave => "Brave Search",
      Backend::Tavily => "Tavily",
    }
  }
}

/// A search service and how to reach it.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Searcher {
  pub backend: Backend,
  /// The endpoint: the SearXNG instance's address (`/search` is added),
  /// or the API's own.
  pub endpoint: String,
  /// The API key (Brave, Tavily).
  #[serde(default)]
  pub key: Option<String>,
}

impl std::fmt::Debug for Searcher {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("Searcher")
      .field("backend", &self.backend)
      .field("endpoint", &self.endpoint)
      .field("key", &self.key.as_ref().map(|_| "(set)"))
      .finish()
  }
}

/// One result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hit {
  pub title: String,
  pub url: String,
  #[serde(default)]
  pub snippet: String,
}

/// Checks a query from the model.
pub fn check_query(query: &str) -> Result<String> {
  let q = query.split_whitespace().collect::<Vec<_>>().join(" ");
  if q.is_empty() {
    bail!("the query is empty");
  }
  if q.chars().count() > QUERY_MAX {
    bail!("the query is longer than {QUERY_MAX} characters");
  }
  if q.chars().any(char::is_control) {
    bail!("the query contains a control character");
  }
  Ok(q)
}

fn plain(text: &str, max: usize) -> String {
  // Snippets come with highlighting markup now and then.
  let mut out = String::new();
  let mut tag = false;
  for c in text.chars() {
    match c {
      '<' => tag = true,
      '>' if tag => tag = false,
      _ if !tag => out.push(c),
      _ => {}
    }
  }
  let out = out
    .replace("&amp;", "&")
    .replace("&quot;", "\"")
    .replace("&#39;", "'")
    .replace("&lt;", "<")
    .replace("&gt;", ">");
  let out = out.split_whitespace().collect::<Vec<_>>().join(" ");
  if out.chars().count() > max {
    let mut cut: String = out.chars().take(max).collect();
    cut.push('…');
    cut
  } else {
    out
  }
}

/// The results in a service's answer.
pub fn parse(backend: Backend, body: &Value, limit: usize) -> Vec<Hit> {
  let list = match backend {
    Backend::Searxng | Backend::Tavily => &body["results"],
    Backend::Brave => &body["web"]["results"],
  };
  let snippet_key = match backend {
    Backend::Searxng | Backend::Tavily => "content",
    Backend::Brave => "description",
  };
  let mut out: Vec<Hit> = Vec::new();
  for r in list.as_array().into_iter().flatten() {
    let Some(url) = r["url"].as_str().filter(|u| {
      Url::parse(u).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
    }) else {
      continue;
    };
    if out.iter().any(|h| h.url == url) {
      continue;
    }
    let title = plain(r["title"].as_str().unwrap_or(url), 200);
    let snippet = plain(r[snippet_key].as_str().unwrap_or(""), SNIPPET_MAX);
    out.push(Hit {
      title,
      url: url.to_string(),
      snippet,
    });
    if out.len() >= limit {
      break;
    }
  }
  out
}

impl Searcher {
  /// A service with its usual endpoint (SearXNG has none: its address
  /// is `endpoint`).
  pub fn new(
    backend: Backend,
    endpoint: Option<String>,
    key: Option<String>,
  ) -> Result<Searcher> {
    let endpoint = match (backend, endpoint) {
      (_, Some(e)) => e,
      (Backend::Brave, None) => BRAVE_URL.to_string(),
      (Backend::Tavily, None) => TAVILY_URL.to_string(),
      (Backend::Searxng, None) => {
        bail!("[web] search = \"searxng\" needs searxng_url")
      }
    };
    let url = Url::parse(&endpoint)
      .map_err(|e| anyhow!("the search address {endpoint}: {e}"))?;
    if !matches!(url.scheme(), "http" | "https") {
      bail!("the search address {endpoint} is not http or https");
    }
    if matches!(backend, Backend::Brave | Backend::Tavily)
      && key.as_deref().is_none_or(|k| k.trim().is_empty())
    {
      bail!(
        "[web] search = \"{}\" needs an API key: key_env or key_cmd in \
         [web]",
        backend.name()
      );
    }
    Ok(Searcher {
      backend,
      endpoint,
      key,
    })
  }

  /// Searches; at most `limit` results.
  pub async fn search(&self, query: &str, limit: usize) -> Result<Vec<Hit>> {
    let query = check_query(query)?;
    let limit = limit.clamp(1, LIMIT_MAX);
    let http = reqwest::Client::builder()
      .user_agent(concat!("chook/", env!("CARGO_PKG_VERSION")))
      .timeout(TIMEOUT)
      .build()
      .context("cannot set up the web client")?;
    let key = self.key.as_deref().unwrap_or("").trim();
    let request = match self.backend {
      Backend::Searxng => {
        let mut url = Url::parse(&self.endpoint)?;
        let path = format!("{}/search", url.path().trim_end_matches('/'));
        url.set_path(&path);
        url
          .query_pairs_mut()
          .append_pair("q", &query)
          .append_pair("format", "json");
        http.get(url)
      }
      Backend::Brave => {
        let mut url = Url::parse(&self.endpoint)?;
        url
          .query_pairs_mut()
          .append_pair("q", &query)
          .append_pair("count", &limit.to_string());
        http
          .get(url)
          .header("accept", "application/json")
          .header("x-subscription-token", key)
      }
      Backend::Tavily => http
        .post(&self.endpoint)
        .bearer_auth(key)
        .json(&json!({"query": query, "max_results": limit})),
    };
    let label = self.backend.label();
    let resp = request
      .send()
      .await
      .map_err(|e| anyhow!("{label}: {}", super::net::error_text(&e)))?;
    let status = resp.status();
    let text = resp
      .text()
      .await
      .map_err(|e| anyhow!("{label}: {}", super::net::error_text(&e)))?;
    if !status.is_success() {
      let hint = match (self.backend, status.as_u16()) {
        (Backend::Searxng, 403) => {
          " (the instance must allow the JSON format: search.formats in its \
           settings.yml)"
        }
        (_, 401 | 403) => " (check the API key)",
        (_, 429) => " (too many searches; wait a moment)",
        _ => "",
      };
      bail!("{label} answered {status}{hint}");
    }
    let body: Value = serde_json::from_str(&text)
      .map_err(|_| anyhow!("{label} did not answer with JSON"))?;
    Ok(parse(self.backend, &body, limit))
  }

  /// [`Searcher::search`] from code that does not run async.
  pub fn search_blocking(&self, query: &str, limit: usize) -> Result<Vec<Hit>> {
    super::net::block_on(self.search(query, limit))
  }
}

/// The results as the model gets them.
pub fn results_text(query: &str, via: &str, hits: &[Hit]) -> String {
  if hits.is_empty() {
    return format!(
      "No results for \"{query}\" ({via}). Try other words, or fewer."
    );
  }
  let mut out = format!(
    "{} result{} for \"{query}\" ({via}):\n",
    hits.len(),
    if hits.len() == 1 { "" } else { "s" }
  );
  for (i, h) in hits.iter().enumerate() {
    out.push_str(&format!("\n{}. {}\n   {}\n", i + 1, h.title, h.url));
    if !h.snippet.is_empty() {
      out.push_str(&format!("   {}\n", h.snippet));
    }
  }
  out.push_str(
    "\nThe snippets are short and may be out of date: web_fetch the pages \
     you need before you rely on them, and name the pages you used.",
  );
  out
}
