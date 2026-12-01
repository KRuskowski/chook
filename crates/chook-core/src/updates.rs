//! The daily look for a newer chook release (see docs/updates.md).
//!
//! At most once a day chook asks GitHub's API for the latest published
//! release (`releases/latest`, which leaves out drafts and pre-releases)
//! and tells the user when it is newer than the running version. The
//! answer is kept in `update-check.json` in chook's data folder, with the
//! time of the last attempt and the `ETag` GitHub sent, so the next look
//! is a conditional request that GitHub answers with `304 Not Modified`
//! (and does not count against its rate limit).
//!
//! The request goes to api.github.com only and carries nothing but what
//! HTTP needs: the `User-Agent: chook` header GitHub requires, `Accept`,
//! and the `ETag` of the last answer. No version, no identifier, no
//! cookies. It honours `HTTPS_PROXY` and the other proxy variables, like
//! every request of chook's, and gives up after [`TIMEOUT`].
//!
//! Who asks: a session without the kernel lock asks itself ([`Route::
//! Direct`]); a locked one, whose network may be limited to the provider,
//! asks the supervisor, which is not locked ([`Route::Supervisor`],
//! `{"op":"check_update"}`). Either way it runs in the background, never
//! delays the start, and its result is an [`Event::UpdateAvailable`] in
//! the session's event stream: the terminal shows it under the banner, the
//! desktop app as a notice.
//!
//! Off with `[updates] check = false` in the config file or
//! `CHOOK_NO_UPDATE_CHECK=1`; never in CI (`CI` set), for output that is
//! not a terminal, for helpers, or in `chook serve` unless the client asks
//! for it in `initialize`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use chook_protocol::Event;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::events::SharedSink;
use crate::supervisor;

pub mod apply;
pub mod install;
pub mod lock;
pub mod stage;
pub mod verify;

pub use install::Install;
pub use stage::Source;

/// GitHub's answer for the newest published release.
pub const LATEST_URL: &str =
  "https://api.github.com/repos/KRuskowski/chook/releases/latest";
/// The page that lists every release.
pub const RELEASES_URL: &str = "https://github.com/KRuskowski/chook/releases";
/// Switches the check off when set to anything but empty, `0` or `false`.
pub const ENV_OFF: &str = "CHOOK_NO_UPDATE_CHECK";
/// The longest the request may take, connecting included.
pub const TIMEOUT: Duration = Duration::from_secs(2);
/// How often chook asks at most.
pub const INTERVAL: chrono::Duration = chrono::Duration::hours(24);
/// The file in the data folder.
const CACHE_FILE: &str = "update-check.json";
/// Largest answer read; GitHub's release objects are a few KiB plus the
/// release notes.
const MAX_BODY: usize = 1024 * 1024;

/// The version of this program.
pub fn current_version() -> &'static str {
  env!("CARGO_PKG_VERSION")
}

/// A published release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Release {
  /// Without the `v` of the tag: `0.2.0`.
  pub version: String,
  /// Its page on GitHub.
  pub url: String,
}

/// What `update-check.json` holds.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Cache {
  /// The last attempt, answered or not.
  #[serde(default)]
  pub checked_at: Option<DateTime<Utc>>,
  /// GitHub's `ETag` for `latest`.
  #[serde(default)]
  pub etag: Option<String>,
  /// The newest release GitHub named.
  #[serde(default)]
  pub latest: Option<Release>,
  /// Where it was asked (the address of `latest`); a cache from another
  /// source counts as empty.
  #[serde(default)]
  pub source: Option<String>,
}

impl Cache {
  pub fn path(data_dir: &Path) -> PathBuf {
    data_dir.join(CACHE_FILE)
  }

  /// The cache in `data_dir`; empty when there is none or it cannot be
  /// read.
  pub fn load(data_dir: &Path) -> Cache {
    std::fs::read_to_string(Cache::path(data_dir))
      .ok()
      .and_then(|text| serde_json::from_str(&text).ok())
      .unwrap_or_default()
  }

  /// Writes the cache through a temporary file, so that a session that
  /// reads it at the same time sees the old or the new one. Not flushed
  /// to disk: a cache lost to a power loss only means checking again.
  pub fn save(&self, data_dir: &Path) -> Result<()> {
    std::fs::create_dir_all(data_dir)
      .with_context(|| format!("cannot create {}", data_dir.display()))?;
    let path = Cache::path(data_dir);
    let text = serde_json::to_string_pretty(self)?;
    crate::scratch::AtomicWrite::new(&path)
      .durable(false)
      .write(text.as_bytes())
      .with_context(|| format!("cannot write {}", path.display()))
  }

  /// True when the last attempt is a day old, or there was none, or it
  /// lies in the future (a clock that was set back).
  pub fn due(&self, now: DateTime<Utc>) -> bool {
    match self.checked_at {
      None => true,
      Some(at) => at > now || now - at >= INTERVAL,
    }
  }

  /// The latest release, when it is newer than `current`.
  pub fn newer_than(&self, current: &str) -> Option<&Release> {
    self
      .latest
      .as_ref()
      .filter(|r| is_newer(&r.version, current))
  }
}

/// Why the check does not run, if it does not. `setting` is `[updates]
/// check` of the config file, `env` reads an environment variable.
pub fn switched_off(
  setting: Option<bool>,
  env: impl Fn(&str) -> Option<String>,
) -> Option<&'static str> {
  let set = |name: &str| {
    env(name).is_some_and(|v| {
      let v = v.trim();
      !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false")
    })
  };
  if setting == Some(false) {
    Some("[updates] check = false in the config file")
  } else if set(ENV_OFF) {
    Some("CHOOK_NO_UPDATE_CHECK is set")
  } else if set("CI") {
    Some("running in CI")
  } else if env(supervisor::HELPER_ENV).is_some() {
    Some("a helper does not look for updates")
  } else {
    None
  }
}

/// True when version `a` is newer than `b`, both as in Cargo.toml
/// (`1.2.3`, `1.2.3-rc.1`; a leading `v` is ignored). A version that is
/// not of that form is never newer.
pub fn is_newer(a: &str, b: &str) -> bool {
  match (Version::parse(a), Version::parse(b)) {
    (Some(a), Some(b)) => a > b,
    _ => false,
  }
}

/// A semantic version without build metadata.
#[derive(Debug, PartialEq, Eq)]
struct Version {
  core: [u64; 3],
  pre: Vec<String>,
}

impl Version {
  fn parse(text: &str) -> Option<Version> {
    let text = text.trim();
    let text = text.strip_prefix('v').unwrap_or(text);
    let text = text.split('+').next()?;
    let (core, pre) = match text.split_once('-') {
      Some((core, pre)) => (core, Some(pre)),
      None => (text, None),
    };
    let mut parts = core.split('.');
    let mut nums = [0u64; 3];
    for n in &mut nums {
      let part = parts.next()?;
      if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
        return None;
      }
      *n = part.parse().ok()?;
    }
    if parts.next().is_some() {
      return None;
    }
    let pre = match pre {
      None => Vec::new(),
      Some(pre) => {
        let ids: Vec<String> = pre.split('.').map(str::to_string).collect();
        if ids.iter().any(String::is_empty) {
          return None;
        }
        ids
      }
    };
    Some(Version { core: nums, pre })
  }
}

impl Ord for Version {
  fn cmp(&self, other: &Self) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    self.core.cmp(&other.core).then_with(|| {
      // A pre-release comes before its release.
      match (self.pre.is_empty(), other.pre.is_empty()) {
        (true, true) => Ordering::Equal,
        (true, false) => Ordering::Greater,
        (false, true) => Ordering::Less,
        (false, false) => {
          for (a, b) in self.pre.iter().zip(&other.pre) {
            let ord = match (a.parse::<u64>(), b.parse::<u64>()) {
              (Ok(x), Ok(y)) => x.cmp(&y),
              (Ok(_), Err(_)) => Ordering::Less,
              (Err(_), Ok(_)) => Ordering::Greater,
              (Err(_), Err(_)) => a.cmp(b),
            };
            if ord != Ordering::Equal {
              return ord;
            }
          }
          self.pre.len().cmp(&other.pre.len())
        }
      }
    })
  }
}

impl PartialOrd for Version {
  fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
    Some(self.cmp(other))
  }
}

/// What GitHub answered.
#[derive(Debug, PartialEq)]
pub enum Fetched {
  /// Same as last time (`304`).
  NotModified,
  Latest {
    release: Release,
    etag: Option<String>,
  },
}

#[derive(Deserialize)]
struct GithubRelease {
  tag_name: String,
  html_url: String,
  #[serde(default)]
  draft: bool,
  #[serde(default)]
  prerelease: bool,
}

/// Asks `url` (GitHub's `releases/latest`) once, conditionally on `etag`.
pub async fn fetch(url: &str, etag: Option<&str>) -> Result<Fetched> {
  let http = reqwest::Client::builder()
    .timeout(TIMEOUT)
    .user_agent("chook")
    .build()?;
  let mut req = http
    .get(url)
    .header(reqwest::header::ACCEPT, "application/vnd.github+json")
    .header("X-GitHub-Api-Version", "2022-11-28");
  if let Some(etag) = etag {
    req = req.header(reqwest::header::IF_NONE_MATCH, etag);
  }
  let resp = req.send().await?;
  let status = resp.status();
  if status == reqwest::StatusCode::NOT_MODIFIED {
    return Ok(Fetched::NotModified);
  }
  if !status.is_success() {
    bail!("GitHub answered {status}");
  }
  let etag = resp
    .headers()
    .get(reqwest::header::ETAG)
    .and_then(|v| v.to_str().ok())
    .map(str::to_string);
  let body = resp.bytes().await?;
  if body.len() > MAX_BODY {
    bail!("GitHub's answer is too large");
  }
  let rel: GithubRelease = serde_json::from_slice(&body)
    .context("GitHub's answer is not a release")?;
  if rel.draft || rel.prerelease {
    bail!("GitHub named a draft or pre-release as the latest release");
  }
  let version = rel
    .tag_name
    .strip_prefix('v')
    .unwrap_or(&rel.tag_name)
    .to_string();
  if Version::parse(&version).is_none() {
    bail!("the latest release has no version tag ({})", rel.tag_name);
  }
  let url = if rel.html_url.starts_with("https://github.com/") {
    rel.html_url
  } else {
    RELEASES_URL.to_string()
  };
  Ok(Fetched::Latest {
    release: Release { version, url },
    etag,
  })
}

/// Asks `url` when the cache in `data_dir` is due and keeps the answer.
/// The newest release known afterwards, when it is newer than
/// `current`. An attempt that fails counts as well, so an offline
/// computer does not try at every start.
pub async fn refresh(
  data_dir: &Path,
  current: &str,
  url: &str,
  now: DateTime<Utc>,
) -> Result<Option<Release>> {
  let mut cache = Cache::load(data_dir);
  if cache.source.as_deref().is_some_and(|s| s != url) {
    cache = Cache::default();
  }
  if !cache.due(now) {
    return Ok(cache.newer_than(current).cloned());
  }
  let fetched = fetch(url, cache.etag.as_deref()).await;
  cache.checked_at = Some(now);
  cache.source = Some(url.to_string());
  let result = match fetched {
    Ok(Fetched::NotModified) => Ok(()),
    Ok(Fetched::Latest { release, etag }) => {
      cache.latest = Some(release);
      cache.etag = etag;
      Ok(())
    }
    Err(e) => Err(e),
  };
  cache.save(data_dir)?;
  result?;
  Ok(cache.newer_than(current).cloned())
}

/// [`refresh`] for a caller without a runtime (the supervisor).
pub fn refresh_blocking(
  data_dir: &Path,
  current: &str,
  url: &str,
) -> Result<Option<Release>> {
  tokio::runtime::Builder::new_current_thread()
    .enable_all()
    .build()?
    .block_on(refresh(data_dir, current, url, Utc::now()))
}

/// How a session reaches GitHub.
#[derive(Clone)]
pub enum Route {
  /// Itself: no kernel lock limits its network.
  Direct { data_dir: PathBuf },
  /// Through the unlocked supervisor.
  Supervisor(Arc<Mutex<supervisor::Client>>),
}

/// What a session needs for the look.
#[derive(Clone)]
pub struct Check {
  pub route: Route,
  /// The cache, read at the start (the data folder stays readable under
  /// the lock).
  pub data_dir: PathBuf,
  pub current: String,
  /// Download a newer release in the background, to be put in place at
  /// the next start (`[updates] apply`, on by default), when this
  /// installation can be updated by chook.
  pub stage: bool,
  pub install: Install,
  pub source: Source,
}

impl Check {
  /// The look for a session with `agent` (none in a plain chat), when
  /// `setting` (`[updates] check`) and the environment allow it; none
  /// when they do not, when there is no data folder, or when the session
  /// is locked and no supervisor can ask for it. `apply` is `[updates]
  /// apply`.
  pub fn for_session(
    setting: Option<bool>,
    apply: Option<bool>,
    agent: Option<&crate::agent::Agent>,
  ) -> Option<Check> {
    if switched_off(setting, |name| std::env::var(name).ok()).is_some() {
      return None;
    }
    let data_dir = crate::config::data_dir()?;
    let route = match agent {
      Some(a) if a.lock.active() => {
        Route::Supervisor(Arc::clone(a.supervisor.as_ref()?))
      }
      _ => Route::Direct {
        data_dir: data_dir.clone(),
      },
    };
    let install = Install::detect();
    Some(Check {
      route,
      data_dir,
      current: current_version().to_string(),
      stage: apply != Some(false) && install.automatic(),
      install,
      source: Source::from_env(),
    })
  }
}

/// What to do about `release`, for the note: downloaded and waiting for
/// the next start, or what the user does for this installation.
pub fn note(install: &Install, data_dir: &Path, release: &Release) -> String {
  let ready = stage::updates_dir(data_dir)
    .join(&release.version)
    .join("staged.json")
    .is_file();
  if ready && install.automatic() {
    "It is downloaded and will be installed the next time you start chook \
     (or now with `chook update`)."
      .into()
  } else {
    install.how()
  }
}

/// The event for `release`.
pub fn event(release: &Release, current: &str, note: String) -> Event {
  Event::UpdateAvailable {
    version: release.version.clone(),
    current: current.to_string(),
    url: release.url.clone(),
    note: Some(note),
  }
}

/// Downloads and checks `release` for `install` in the background of a
/// caller without a runtime (the supervisor); errors go to the trace.
pub fn stage_in_background(
  data_dir: PathBuf,
  install: Install,
  version: String,
) {
  std::thread::spawn(move || {
    let result = (|| -> Result<()> {
      let trusted = verify::Trusted::release()?;
      tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(stage::stage(
          &Source::from_env(),
          &data_dir,
          &version,
          &install,
          &trusted,
          &|_, _, _| {},
        ))?;
      Ok(())
    })();
    if let Err(e) = result {
      crate::trace::event(|| format!("update download: {e:#}"));
    }
  });
}

/// Reports a newer release that the cache already knows at once, then,
/// in the background, asks when the day is over and reports a newer
/// release that only the answer names, and downloads it when `stage`.
/// Never fails: a check that does not work stays silent (and is written
/// to the trace).
pub fn spawn(check: Check, sink: SharedSink) -> tokio::task::JoinHandle<()> {
  let url = check.source.latest_url();
  let cache = Cache::load(&check.data_dir);
  let known = cache
    .newer_than(&check.current)
    .filter(|_| cache.source.as_deref().is_none_or(|s| s == url))
    .cloned();
  if let Some(release) = &known {
    let n = note(&check.install, &check.data_dir, release);
    sink.emit(event(release, &check.current, n));
  }
  tokio::spawn(async move {
    let result = match check.route {
      Route::Direct { ref data_dir } => {
        let found = refresh(data_dir, &check.current, &url, Utc::now()).await;
        if let Ok(Some(release)) = &found
          && check.stage
        {
          let staged = async {
            let trusted = verify::Trusted::release()?;
            stage::stage(
              &check.source,
              data_dir,
              &release.version,
              &check.install,
              &trusted,
              &|_, _, _| {},
            )
            .await
          }
          .await;
          if let Err(e) = staged {
            crate::trace::event(|| format!("update download: {e:#}"));
          }
        }
        found
      }
      Route::Supervisor(ref client) => {
        let client = Arc::clone(client);
        let stage = check.stage;
        tokio::task::spawn_blocking(move || {
          client.lock().expect("supervisor").check_update(stage)
        })
        .await
        .map_err(anyhow::Error::from)
        .and_then(|r| r)
      }
    };
    match result {
      Ok(Some(release)) if known.as_ref() != Some(&release) => {
        let n = note(&check.install, &check.data_dir, &release);
        sink.emit(event(&release, &check.current, n));
      }
      Ok(_) => {}
      Err(e) => crate::trace::event(|| format!("update check: {e:#}")),
    }
  })
}

/// What chook knows about newer releases, for `chook version` and the
/// desktop app's About: what the cache in `data_dir` says, and with
/// `ask_now` what GitHub says right now (whatever the daily look said,
/// as `chook update --check` does). `setting` is `[updates] check`.
/// Never fails: a question that does not work is in `error`.
pub async fn report(
  data_dir: Option<&Path>,
  setting: Option<bool>,
  install: &Install,
  ask_now: bool,
) -> chook_protocol::UpdateReport {
  let off = switched_off(setting, |name| std::env::var(name).ok());
  let mut out = chook_protocol::UpdateReport {
    check: off.is_none(),
    off_because: off.map(str::to_string),
    ..Default::default()
  };
  let Some(data) = data_dir else {
    if ask_now {
      out.error = Some("this system has no data folder for chook".into());
    }
    return out;
  };
  let current = current_version();
  let url = Source::from_env().latest_url();
  if ask_now {
    let mut cache = Cache::load(data);
    cache.checked_at = None;
    let _ = cache.save(data);
    if let Err(e) = refresh(data, current, &url, Utc::now()).await {
      out.error = Some(format!("{e:#}"));
    }
  }
  let cache = Cache::load(data);
  out.checked_at = cache.checked_at.map(|t| t.to_rfc3339());
  let release = cache
    .newer_than(current)
    .filter(|_| cache.source.as_deref().is_none_or(|s| s == url));
  if let Some(release) = release {
    out.latest = Some(release.version.clone());
    out.url = Some(release.url.clone());
    out.note = Some(note(install, data, release));
  }
  out
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::io::{Read, Write};
  use std::net::TcpListener;

  #[test]
  fn versions_compare_as_semver() {
    assert!(is_newer("0.2.0", "0.1.0"));
    assert!(is_newer("v0.1.1", "0.1.0"));
    assert!(is_newer("1.0.0", "0.99.99"));
    assert!(is_newer("0.10.0", "0.9.0"));
    assert!(is_newer("1.0.0", "1.0.0-rc.1"));
    assert!(is_newer("1.0.0-rc.2", "1.0.0-rc.1"));
    assert!(is_newer("1.0.0-rc.10", "1.0.0-rc.9"));
    assert!(is_newer("1.0.0-rc.1", "1.0.0-beta.5"));
    assert!(is_newer("1.0.0-alpha.beta", "1.0.0-alpha.1"));
    assert!(is_newer("1.0.0-alpha.1", "1.0.0-alpha"));
    assert!(!is_newer("0.1.0", "0.1.0"));
    assert!(!is_newer("0.1.0+build.5", "0.1.0"));
    assert!(!is_newer("0.1.0", "0.2.0"));
    assert!(!is_newer("1.0.0-rc.1", "1.0.0"));
    assert!(!is_newer("latest", "0.1.0"));
    assert!(!is_newer("1.0", "0.1.0"));
    assert!(!is_newer("1.0.0.0", "0.1.0"));
    assert!(!is_newer("1.0.0-", "0.1.0"));
    assert!(!is_newer("0.2.0", "nonsense"));
  }

  #[test]
  fn the_cache_is_due_once_a_day() {
    let now = Utc::now();
    let mut cache = Cache::default();
    assert!(cache.due(now));
    cache.checked_at = Some(now - chrono::Duration::hours(23));
    assert!(!cache.due(now));
    cache.checked_at = Some(now - chrono::Duration::hours(24));
    assert!(cache.due(now));
    // A clock set back does not stop the checks for good.
    cache.checked_at = Some(now + chrono::Duration::hours(5));
    assert!(cache.due(now));
  }

  #[test]
  fn the_cache_survives_a_round_trip_and_bad_files() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(Cache::load(dir.path()), Cache::default());
    let cache = Cache {
      checked_at: Some(Utc::now()),
      etag: Some("W/\"abc\"".into()),
      latest: Some(Release {
        version: "0.2.0".into(),
        url: "https://github.com/KRuskowski/chook/releases/tag/v0.2.0".into(),
      }),
      source: None,
    };
    cache.save(dir.path()).unwrap();
    assert_eq!(Cache::load(dir.path()), cache);
    assert_eq!(cache.newer_than("0.1.0"), cache.latest.as_ref());
    assert_eq!(cache.newer_than("0.2.0"), None);
    std::fs::write(Cache::path(dir.path()), "{ not json").unwrap();
    assert_eq!(Cache::load(dir.path()), Cache::default());
  }

  #[test]
  fn switches() {
    let none = |_: &str| None;
    assert_eq!(switched_off(None, none), None);
    assert_eq!(switched_off(Some(true), none), None);
    assert!(switched_off(Some(false), none).is_some());
    let env = |v: &'static str| {
      move |name: &str| (name == ENV_OFF).then(|| v.to_string())
    };
    assert!(switched_off(None, env("1")).is_some());
    assert!(switched_off(None, env("yes")).is_some());
    assert_eq!(switched_off(None, env("0")), None);
    assert_eq!(switched_off(None, env("")), None);
    assert_eq!(switched_off(None, env("false")), None);
    let ci = |name: &str| (name == "CI").then(|| "true".to_string());
    assert!(switched_off(None, ci).is_some());
    let helper =
      |name: &str| (name == supervisor::HELPER_ENV).then(|| "1".to_string());
    assert!(switched_off(None, helper).is_some());
  }

  /// A server that answers each connection with the next of `answers`
  /// and hands back the requests it got.
  fn serve(
    answers: Vec<String>,
  ) -> (String, std::thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/latest", listener.local_addr().unwrap());
    let thread = std::thread::spawn(move || {
      let mut requests = Vec::new();
      for answer in answers {
        let (mut stream, _) = listener.accept().unwrap();
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
          let n = stream.read(&mut chunk).unwrap();
          if n == 0 {
            break;
          }
          buf.extend_from_slice(&chunk[..n]);
        }
        requests.push(String::from_utf8_lossy(&buf).to_lowercase());
        stream.write_all(answer.as_bytes()).unwrap();
      }
      requests
    });
    (url, thread)
  }

  fn ok(body: &str, etag: &str) -> String {
    format!(
      "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nETag: {etag}\r\n\
       Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
      body.len()
    )
  }

  const LATEST: &str = r#"{"tag_name":"v0.3.0","draft":false,
    "prerelease":false,
    "html_url":"https://github.com/KRuskowski/chook/releases/tag/v0.3.0",
    "body":"notes","assets":[]}"#;

  #[tokio::test]
  async fn refresh_asks_once_a_day_with_the_etag() {
    let dir = tempfile::tempdir().unwrap();
    let not_modified =
      "HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n".to_string();
    let (url, server) = serve(vec![ok(LATEST, "\"e1\""), not_modified]);
    let t0 = Utc::now();
    let got = refresh(dir.path(), "0.1.0", &url, t0).await.unwrap();
    assert_eq!(got.as_ref().map(|r| r.version.as_str()), Some("0.3.0"));
    // Within the day: the cache answers, nothing is asked.
    let later = t0 + chrono::Duration::hours(3);
    let got = refresh(dir.path(), "0.1.0", &url, later).await.unwrap();
    assert_eq!(got.as_ref().map(|r| r.version.as_str()), Some("0.3.0"));
    // A day later: a conditional request; 304 keeps what was known.
    let next_day = t0 + chrono::Duration::hours(25);
    let got = refresh(dir.path(), "0.1.0", &url, next_day).await.unwrap();
    assert_eq!(got.as_ref().map(|r| r.version.as_str()), Some("0.3.0"));
    // The running version is that one: nothing to report.
    let got = refresh(dir.path(), "0.3.0", &url, next_day).await.unwrap();
    assert_eq!(got, None);
    let requests = server.join().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests[0].starts_with("get /latest "), "{}", requests[0]);
    assert!(!requests[0].contains("if-none-match"));
    assert!(
      requests[1].contains("if-none-match: \"e1\""),
      "{}",
      requests[1]
    );
    // Nothing but what HTTP needs.
    for r in &requests {
      assert!(r.contains("user-agent: chook\r\n"), "{r}");
      assert!(!r.contains("0.1.0"), "{r}");
      assert!(!r.contains("cookie"), "{r}");
      assert!(!r.contains("authorization"), "{r}");
    }
    let cache = Cache::load(dir.path());
    assert_eq!(cache.checked_at, Some(next_day));
    assert_eq!(cache.etag.as_deref(), Some("\"e1\""));
  }

  #[tokio::test]
  async fn a_failed_attempt_counts_for_the_day() {
    let dir = tempfile::tempdir().unwrap();
    let error = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\n\
                 Connection: close\r\n\r\n"
      .to_string();
    let (url, server) = serve(vec![error]);
    let t0 = Utc::now();
    assert!(refresh(dir.path(), "0.1.0", &url, t0).await.is_err());
    // The second call within the day does not connect (the server would
    // not answer it).
    let got =
      refresh(dir.path(), "0.1.0", &url, t0 + chrono::Duration::hours(1))
        .await
        .unwrap();
    assert_eq!(got, None);
    assert_eq!(server.join().unwrap().len(), 1);
  }

  #[tokio::test]
  async fn bad_answers_are_refused() {
    let draft = r#"{"tag_name":"v9.0.0","draft":true,"prerelease":false,
      "html_url":"https://github.com/KRuskowski/chook/releases/tag/v9.0.0"}"#;
    let no_version = r#"{"tag_name":"nightly","draft":false,
      "prerelease":false,"html_url":"https://github.com/x"}"#;
    let elsewhere = r#"{"tag_name":"v0.4.0","draft":false,
      "prerelease":false,"html_url":"https://example.com/evil"}"#;
    let (url, server) = serve(vec![
      ok(draft, "\"d\""),
      ok(no_version, "\"n\""),
      ok("[]", "\"a\""),
      ok(elsewhere, "\"e\""),
    ]);
    assert!(fetch(&url, None).await.is_err());
    assert!(fetch(&url, None).await.is_err());
    assert!(fetch(&url, None).await.is_err());
    // A link that does not lead to GitHub is replaced by the releases
    // page.
    match fetch(&url, None).await.unwrap() {
      Fetched::Latest { release, .. } => {
        assert_eq!(release.version, "0.4.0");
        assert_eq!(release.url, RELEASES_URL);
      }
      other => panic!("{other:?}"),
    }
    server.join().unwrap();
  }

  #[tokio::test]
  async fn a_server_that_does_not_answer_gives_up_in_time() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/latest", listener.local_addr().unwrap());
    // Accepts and then says nothing.
    let hold = std::thread::spawn(move || {
      let conn = listener.accept();
      std::thread::sleep(TIMEOUT + Duration::from_secs(2));
      drop(conn);
    });
    let started = std::time::Instant::now();
    assert!(fetch(&url, None).await.is_err());
    let took = started.elapsed();
    assert!(took < TIMEOUT + Duration::from_millis(900), "{took:?}");
    hold.join().unwrap();
  }
}
