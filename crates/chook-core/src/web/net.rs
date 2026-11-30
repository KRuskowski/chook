//! Fetching one web address, and nothing the user did not mean.
//!
//! [`Fetcher::fetch`] gets exactly one address: no redirect is followed
//! (the caller decides about the next address, as it does about the
//! first, see [`super::Web::fetch`]), the answer is cut at
//! [`MAX_BYTES`], and the whole exchange at [`TIMEOUT`].
//!
//! Before it connects, the fetcher resolves the host itself and refuses
//! addresses on this computer or in a private network (loopback,
//! `10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`, link-local
//! `169.254.0.0/16` with the cloud metadata services, carrier-grade NAT,
//! unique-local and link-local IPv6, IPv4 inside IPv6 forms, multicast,
//! reserved and documentation ranges), unless `[web] allow_private` is
//! set. It then connects to exactly the addresses it checked, never
//! resolving the name a second time, so a name that answers with a
//! public address first and a private one later (DNS rebinding) cannot
//! lead it inside. With a proxy (`HTTPS_PROXY`, ...) the proxy connects;
//! the fetcher still refuses names that resolve to private addresses
//! here, and addresses written as numbers.
//!
//! The same code runs in the supervisor for a locked session (see
//! [`crate::supervisor`]) and in the session itself otherwise.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context as _, Result, anyhow, bail};
use futures_util::StreamExt;
use reqwest::Url;
use serde::{Deserialize, Serialize};

/// Most bytes of a page read.
pub const MAX_BYTES: usize = 8 * 1024 * 1024;
/// The whole exchange, from connecting to the last byte.
pub const TIMEOUT: Duration = Duration::from_secs(30);
/// Connecting alone.
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest address accepted.
pub const URL_MAX: usize = 4096;
/// What chook says it is.
pub const USER_AGENT: &str = concat!(
  "Mozilla/5.0 (compatible; chook/",
  env!("CARGO_PKG_VERSION"),
  "; +https://github.com/KRuskowski/chook)"
);
/// What chook asks for, best first.
pub const ACCEPT: &str = "text/html,application/xhtml+xml,text/markdown;q=0.9,\
                          text/plain;q=0.9,application/json;q=0.8,\
                          application/pdf;q=0.8,*/*;q=0.1";

/// Resolves a host and port to addresses.
pub type Lookup =
  Arc<dyn Fn(&str, u16) -> std::io::Result<Vec<SocketAddr>> + Send + Sync>;

/// The system's resolver.
pub fn system_lookup() -> Lookup {
  Arc::new(|host, port| Ok((host, port).to_socket_addrs()?.collect()))
}

/// One fetch, as the supervisor's `web_fetch` request carries it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Request {
  pub url: String,
  /// Validators of a copy in the cache, for a conditional request.
  #[serde(default)]
  pub etag: Option<String>,
  #[serde(default)]
  pub last_modified: Option<String>,
}

/// The answer to one fetch.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Response {
  /// The address fetched.
  pub url: String,
  pub status: u16,
  #[serde(default)]
  pub content_type: Option<String>,
  #[serde(default)]
  pub etag: Option<String>,
  #[serde(default)]
  pub last_modified: Option<String>,
  /// Where a redirect leads (as the server wrote it).
  #[serde(default)]
  pub location: Option<String>,
  /// The body, at most [`MAX_BYTES`].
  #[serde(default, with = "b64")]
  pub body: Vec<u8>,
  /// The body was longer and is cut.
  #[serde(default)]
  pub truncated: bool,
}

mod b64 {
  use base64::Engine as _;
  use serde::{Deserialize, Deserializer, Serializer};

  pub fn serialize<S: Serializer>(v: &[u8], s: S) -> Result<S::Ok, S::Error> {
    s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(v))
  }

  pub fn deserialize<'de, D: Deserializer<'de>>(
    d: D,
  ) -> Result<Vec<u8>, D::Error> {
    let text = String::deserialize(d)?;
    base64::engine::general_purpose::STANDARD
      .decode(text)
      .map_err(serde::de::Error::custom)
  }
}

/// Why an address may not be fetched, if it may not: one on this
/// computer or in a private or special network.
pub fn blocked(ip: IpAddr) -> Option<&'static str> {
  match ip {
    IpAddr::V4(v4) => blocked_v4(v4),
    IpAddr::V6(v6) => blocked_v6(v6),
  }
}

fn blocked_v4(ip: Ipv4Addr) -> Option<&'static str> {
  let o = ip.octets();
  Some(match o {
    [0, ..] => "a reserved address (0.0.0.0/8)",
    [127, ..] => "this computer (loopback)",
    [10, ..] => "a private network (10.0.0.0/8)",
    [172, b, ..] if (16..32).contains(&b) => {
      "a private network (172.16.0.0/12)"
    }
    [192, 168, ..] => "a private network (192.168.0.0/16)",
    [169, 254, ..] => "a link-local address (169.254.0.0/16)",
    [100, b, ..] if (64..128).contains(&b) => {
      "a carrier-grade NAT network (100.64.0.0/10)"
    }
    [192, 0, 0, _] => "an IETF protocol address (192.0.0.0/24)",
    [192, 0, 2, _] | [198, 51, 100, _] | [203, 0, 113, _] => {
      "a documentation address"
    }
    [198, b, ..] if b == 18 || b == 19 => "a benchmarking network",
    [a, ..] if (224..240).contains(&a) => "a multicast address",
    [a, ..] if a >= 240 => "a reserved address (240.0.0.0/4)",
    _ => return None,
  })
}

fn blocked_v6(ip: Ipv6Addr) -> Option<&'static str> {
  if let Some(v4) = ip.to_ipv4_mapped() {
    return blocked_v4(v4);
  }
  let s = ip.segments();
  Some(match s {
    [0, 0, 0, 0, 0, 0, 0, 0] => "the unspecified address",
    [0, 0, 0, 0, 0, 0, 0, 1] => "this computer (loopback)",
    // IPv4-compatible (deprecated) addresses.
    [0, 0, 0, 0, 0, 0, _, _] => {
      return blocked_v4(Ipv4Addr::from(((s[6] as u32) << 16) | s[7] as u32))
        .or(Some("an IPv4-compatible address"));
    }
    // NAT64 carries an IPv4 address in its last 32 bits.
    [0x64, 0xff9b, 0, 0, 0, 0, _, _] => {
      return blocked_v4(Ipv4Addr::from(((s[6] as u32) << 16) | s[7] as u32));
    }
    // 6to4 carries one in bits 16 to 48.
    [0x2002, a, b, ..] => {
      return blocked_v4(Ipv4Addr::from(((a as u32) << 16) | b as u32));
    }
    [0x2001, 0, ..] => "a Teredo address (2001::/32)",
    [0x2001, 0xdb8, ..] => "a documentation address (2001:db8::/32)",
    [0x100, 0, 0, 0, ..] => "a discard address (100::/64)",
    [a, ..] if a & 0xfe00 == 0xfc00 => "a private network (fc00::/7)",
    [a, ..] if a & 0xffc0 == 0xfe80 => "a link-local address (fe80::/10)",
    [a, ..] if a & 0xffc0 == 0xfec0 => "a site-local address (fec0::/10)",
    [a, ..] if a & 0xff00 == 0xff00 => "a multicast address",
    _ => return None,
  })
}

/// Checks an address the model asked for: `http` or `https`, a host, no
/// user name or password, not too long.
pub fn check_url(text: &str) -> Result<Url> {
  let text = text.trim();
  if text.len() > URL_MAX {
    bail!("the address is longer than {URL_MAX} characters");
  }
  if text.chars().any(char::is_control) {
    bail!("the address contains a control character");
  }
  let url = Url::parse(text).map_err(|e| anyhow!("not a web address: {e}"))?;
  if !matches!(url.scheme(), "http" | "https") {
    bail!(
      "only http and https addresses can be fetched, not {}:",
      url.scheme()
    );
  }
  if url.host_str().is_none_or(str::is_empty) {
    bail!("the address has no host");
  }
  if !url.username().is_empty() || url.password().is_some() {
    bail!("addresses with a user name or password are not fetched");
  }
  Ok(url)
}

/// The host of `url` as permission rules see it: lowercase, without the
/// brackets of an IPv6 address and without a trailing dot.
pub fn host_of(url: &Url) -> String {
  url
    .host_str()
    .unwrap_or("")
    .trim_start_matches('[')
    .trim_end_matches(']')
    .trim_end_matches('.')
    .to_ascii_lowercase()
}

/// Gets single web addresses; see the module docs.
#[derive(Clone)]
pub struct Fetcher {
  /// `[web] allow_private`: private and local addresses are fetched too.
  pub allow_private: bool,
  /// Addresses fetched although they are private: the search server the
  /// user set up (`[web] searxng_url`), test servers.
  pub exempt: Vec<SocketAddr>,
  pub lookup: Lookup,
  pub timeout: Duration,
  pub max_bytes: usize,
  /// Proxies from the environment are used (tests switch them off).
  pub proxies: bool,
}

impl Default for Fetcher {
  fn default() -> Fetcher {
    Fetcher {
      allow_private: false,
      exempt: Vec::new(),
      lookup: system_lookup(),
      timeout: TIMEOUT,
      max_bytes: MAX_BYTES,
      proxies: true,
    }
  }
}

impl std::fmt::Debug for Fetcher {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    f.debug_struct("Fetcher")
      .field("allow_private", &self.allow_private)
      .field("exempt", &self.exempt)
      .finish()
  }
}

/// Whether a proxy from the environment would carry a request to `url`.
fn proxied(url: &Url) -> bool {
  let set = |name: &str| {
    std::env::var(name)
      .or_else(|_| std::env::var(name.to_ascii_lowercase()))
      .is_ok_and(|v| !v.trim().is_empty())
  };
  let any = set("ALL_PROXY");
  let scheme = match url.scheme() {
    "https" => set("HTTPS_PROXY"),
    _ => set("HTTP_PROXY"),
  };
  (any || scheme) && !no_proxy(url)
}

/// `NO_PROXY` names the host (or a domain it is in).
fn no_proxy(url: &Url) -> bool {
  let Ok(list) =
    std::env::var("NO_PROXY").or_else(|_| std::env::var("no_proxy"))
  else {
    return false;
  };
  let host = host_of(url);
  list.split(',').map(str::trim).any(|entry| {
    let e = entry.trim_start_matches('.').to_ascii_lowercase();
    entry == "*"
      || (!e.is_empty() && (host == e || host.ends_with(&format!(".{e}"))))
  })
}

impl Fetcher {
  /// The addresses `url` may be fetched from: its host resolved and
  /// checked (see the module docs). Through a proxy, an empty list when
  /// the name cannot be resolved here (the proxy resolves it).
  pub fn addresses(&self, url: &Url) -> Result<Vec<SocketAddr>> {
    let port = url.port_or_known_default().unwrap_or(443);
    let host = host_of(url);
    let literal: Option<IpAddr> = host.parse().ok();
    let found = match literal {
      Some(ip) => vec![SocketAddr::new(ip, port)],
      None => match (self.lookup)(&host, port) {
        Ok(found) => found,
        Err(_) if proxied(url) => return Ok(Vec::new()),
        Err(e) => bail!("cannot find {host}: {e}"),
      },
    };
    if found.is_empty() {
      bail!("cannot find {host}: no address");
    }
    if !self.allow_private {
      for addr in &found {
        if self.exempt.contains(addr) {
          continue;
        }
        if let Some(why) = blocked(addr.ip()) {
          bail!(
            "{host} is {why} ({}); chook does not fetch addresses on this \
             computer or in private networks ([web] allow_private = true \
             allows it)",
            addr.ip()
          );
        }
      }
    }
    Ok(found)
  }

  /// Fetches `req.url` once; see the module docs.
  pub async fn fetch(&self, req: &Request) -> Result<Response> {
    let url = check_url(&req.url)?;
    let addrs = self.addresses(&url)?;
    let host = host_of(&url);
    let mut builder = reqwest::Client::builder()
      .user_agent(USER_AGENT)
      .redirect(reqwest::redirect::Policy::none())
      .timeout(self.timeout)
      .connect_timeout(CONNECT_TIMEOUT);
    if !self.proxies {
      builder = builder.no_proxy();
    }
    // Connect to the addresses checked, not to what a second look-up
    // might say. (An address written as numbers needs nothing.)
    if host.parse::<IpAddr>().is_err() && !addrs.is_empty() {
      builder = builder.resolve_to_addrs(&host, &addrs);
    }
    let http = builder.build().context("cannot set up the web client")?;
    let mut request = http.get(url.clone()).header("accept", ACCEPT);
    if let Some(e) = &req.etag {
      request = request.header("if-none-match", e);
    }
    if let Some(m) = &req.last_modified {
      request = request.header("if-modified-since", m);
    }
    let resp = request
      .send()
      .await
      .map_err(|e| anyhow!("cannot fetch {url}: {}", error_text(&e)))?;
    let header = |name: &str| {
      resp
        .headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.chars().take(2048).collect::<String>())
    };
    let mut out = Response {
      url: url.to_string(),
      status: resp.status().as_u16(),
      content_type: header("content-type"),
      etag: header("etag"),
      last_modified: header("last-modified"),
      location: header("location"),
      body: Vec::new(),
      truncated: false,
    };
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
      let chunk = chunk
        .map_err(|e| anyhow!("reading {url} failed: {}", error_text(&e)))?;
      let room = self.max_bytes.saturating_sub(out.body.len());
      if chunk.len() > room {
        out.body.extend_from_slice(&chunk[..room]);
        out.truncated = true;
        break;
      }
      out.body.extend_from_slice(&chunk);
    }
    Ok(out)
  }

  /// [`Fetcher::fetch`] from code that does not run async.
  pub fn fetch_blocking(&self, req: &Request) -> Result<Response> {
    block_on(self.fetch(req))
  }
}

/// A reqwest error with its causes, without the noise.
pub fn error_text(e: &reqwest::Error) -> String {
  if e.is_timeout() {
    return "no answer in time".into();
  }
  let mut parts = Vec::new();
  let mut source: Option<&dyn std::error::Error> = Some(e);
  while let Some(s) = source {
    let text = s.to_string();
    if !parts.iter().any(|p: &String| p.contains(&text)) {
      parts.push(text);
    }
    source = s.source();
  }
  parts.join(": ")
}

/// Runs `f` to the end from blocking code: on the runtime the caller is
/// in (from a blocking section of a multi-threaded one), or on a small
/// one of its own.
pub fn block_on<F>(f: F) -> F::Output
where
  F: std::future::Future + Send,
  F::Output: Send,
{
  match tokio::runtime::Handle::try_current() {
    Ok(h)
      if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread =>
    {
      tokio::task::block_in_place(|| h.block_on(f))
    }
    _ => std::thread::scope(|s| {
      s.spawn(|| {
        tokio::runtime::Builder::new_current_thread()
          .enable_all()
          .build()
          .expect("a runtime")
          .block_on(f)
      })
      .join()
      .expect("the fetch thread")
    }),
  }
}
