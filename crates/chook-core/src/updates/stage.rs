//! Downloading a release and keeping it, checked, until it is put in
//! place: `<data>/updates/<version>/` holds `SHA256SUMS`,
//! `SHA256SUMS.minisig`, the files this installation needs and
//! `staged.json`. A download in progress is `<version>.part` and is
//! never used. Everything is checked again before it is put in place,
//! so nothing that lies in the folder is trusted on its own.

use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use super::install::Install;
use super::verify::{self, Sums, Trusted};

/// Where releases come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
  /// GitHub: the API for the latest release, github.com for the files.
  GitHub,
  /// A folder on a web server (`CHOOK_UPDATE_FEED`, for mirrors and
  /// tests): `latest.json` in GitHub's format, the files under
  /// `v<version>/`. The files must be signed with chook's key all the
  /// same.
  Feed(String),
}

/// Names a feed instead of GitHub.
pub const FEED_ENV: &str = "CHOOK_UPDATE_FEED";
/// Largest file chook downloads for an update.
const MAX_FILE: u64 = 512 * 1024 * 1024;
/// Largest `SHA256SUMS` or signature.
const MAX_SMALL: u64 = 1024 * 1024;

impl Source {
  pub fn from_env() -> Source {
    match std::env::var(FEED_ENV) {
      Ok(url) if !url.trim().is_empty() => {
        Source::Feed(url.trim().trim_end_matches('/').to_string())
      }
      _ => Source::GitHub,
    }
  }

  /// Where the latest release is described.
  pub fn latest_url(&self) -> String {
    match self {
      Source::GitHub => super::LATEST_URL.to_string(),
      Source::Feed(base) => format!("{base}/latest.json"),
    }
  }

  /// Where a file of release `version` is.
  pub fn file_url(&self, version: &str, name: &str) -> String {
    match self {
      Source::GitHub => format!(
        "https://github.com/KRuskowski/chook/releases/download/\
        v{version}/{name}"
      ),
      Source::Feed(base) => format!("{base}/v{version}/{name}"),
    }
  }

  /// A short name for the cache, so that a cache from another source is
  /// not taken for this one's.
  pub fn key(&self) -> String {
    match self {
      Source::GitHub => "github".into(),
      Source::Feed(base) => base.clone(),
    }
  }
}

/// A downloaded and checked release, ready to be put in place.
#[derive(Debug, Clone, PartialEq)]
pub struct Staged {
  pub version: String,
  pub dir: PathBuf,
  /// The files for this installation, in `dir`.
  pub files: Vec<String>,
  pub sums: Sums,
}

impl Staged {
  pub fn file(&self, name: &str) -> PathBuf {
    self.dir.join(name)
  }
}

#[derive(Serialize, Deserialize)]
struct Record {
  version: String,
  files: Vec<String>,
}

/// The folder for downloaded releases.
pub fn updates_dir(data_dir: &Path) -> PathBuf {
  data_dir.join("updates")
}

fn http() -> Result<reqwest::Client> {
  Ok(
    reqwest::Client::builder()
      .connect_timeout(Duration::from_secs(15))
      .read_timeout(Duration::from_secs(60))
      .user_agent("chook")
      .build()?,
  )
}

/// Downloads `url` to `dest`, at most `max` bytes.
async fn download(
  http: &reqwest::Client,
  url: &str,
  dest: &Path,
  max: u64,
  progress: &(dyn Fn(u64, Option<u64>) + Send + Sync),
) -> Result<()> {
  use tokio::io::AsyncWriteExt;
  let mut resp = http
    .get(url)
    .send()
    .await
    .with_context(|| format!("cannot download {url}"))?;
  if !resp.status().is_success() {
    bail!("cannot download {url}: {}", resp.status());
  }
  let total = resp.content_length();
  if total.is_some_and(|t| t > max) {
    bail!("{url} is larger than chook expects");
  }
  let mut file = tokio::fs::File::create(dest)
    .await
    .with_context(|| format!("cannot write {}", dest.display()))?;
  let mut got = 0u64;
  while let Some(chunk) = resp.chunk().await? {
    got += chunk.len() as u64;
    if got > max {
      bail!("{url} is larger than chook expects");
    }
    file.write_all(&chunk).await?;
    progress(got, total);
  }
  file.flush().await?;
  file.sync_all().await?;
  Ok(())
}

/// Downloads release `version` for `install`, checks it with `trusted`
/// and keeps it in the data folder. Downloads nothing it has already.
pub async fn stage(
  source: &Source,
  data_dir: &Path,
  version: &str,
  install: &Install,
  trusted: &Trusted,
  progress: &(dyn Fn(&str, u64, Option<u64>) + Send + Sync),
) -> Result<Staged> {
  let files = install.assets(version);
  if files.is_empty() {
    bail!("chook cannot update {} by itself", install.describe());
  }
  let root = updates_dir(data_dir);
  let done = root.join(version);
  if let Ok(staged) = load(data_dir, version, trusted)
    && staged.files == files
  {
    return Ok(staged);
  }
  let part = root.join(format!("{version}.part"));
  let _ = std::fs::remove_dir_all(&part);
  std::fs::create_dir_all(&part)
    .with_context(|| format!("cannot create {}", part.display()))?;
  let http = http()?;
  let quiet = |_: u64, _: Option<u64>| {};
  for small in ["SHA256SUMS", "SHA256SUMS.minisig"] {
    download(
      &http,
      &source.file_url(version, small),
      &part.join(small),
      MAX_SMALL,
      &quiet,
    )
    .await?;
  }
  let sums = check_sums(&part, version, trusted)?;
  for name in &files {
    if sums.sha256(name).is_none() {
      bail!("release {version} has no {name} for {}", install.describe());
    }
    let dest = part.join(name);
    download(
      &http,
      &source.file_url(version, name),
      &dest,
      MAX_FILE,
      &|got, total| progress(name, got, total),
    )
    .await?;
    verify::check_file(&sums, name, &dest)?;
    check_kind(name, &dest)?;
  }
  let record = Record {
    version: version.to_string(),
    files: files.clone(),
  };
  std::fs::write(part.join("staged.json"), serde_json::to_string(&record)?)?;
  let _ = std::fs::remove_dir_all(&done);
  std::fs::rename(&part, &done).with_context(|| {
    format!("cannot keep the download in {}", done.display())
  })?;
  Ok(Staged {
    version: version.to_string(),
    dir: done,
    files,
    sums,
  })
}

/// Reads and checks the signed list in `dir`.
fn check_sums(dir: &Path, version: &str, trusted: &Trusted) -> Result<Sums> {
  let sums = std::fs::read(dir.join("SHA256SUMS"))
    .context("the release has no SHA256SUMS")?;
  let sig = std::fs::read_to_string(dir.join("SHA256SUMS.minisig"))
    .context("the release is not signed (no SHA256SUMS.minisig)")?;
  verify::verify_sums(trusted, &sums, &sig, version)
}

/// Program files must be for this computer's CPU (an AppImage starts
/// with its runtime, an ELF program).
fn check_kind(name: &str, path: &Path) -> Result<()> {
  if name.ends_with(".AppImage") {
    verify::check_machine(path)?;
  }
  Ok(())
}

/// The kept release `version`, checked again from scratch: signature,
/// checksums and CPU.
pub fn load(
  data_dir: &Path,
  version: &str,
  trusted: &Trusted,
) -> Result<Staged> {
  let dir = updates_dir(data_dir).join(version);
  let record: Record = serde_json::from_str(
    &std::fs::read_to_string(dir.join("staged.json"))
      .with_context(|| format!("nothing downloaded for {version}"))?,
  )?;
  if record.version != version {
    bail!("the download in {} is not {version}", dir.display());
  }
  let sums = check_sums(&dir, version, trusted)?;
  for name in &record.files {
    verify::check_file(&sums, name, &dir.join(name))?;
    check_kind(name, &dir.join(name))?;
  }
  Ok(Staged {
    version: version.to_string(),
    dir,
    files: record.files,
    sums,
  })
}

/// The newest kept release that is newer than `current`, by its folder
/// name (not yet checked: see [`load`]).
pub fn newest(data_dir: &Path, current: &str) -> Option<String> {
  let entries = std::fs::read_dir(updates_dir(data_dir)).ok()?;
  entries
    .flatten()
    .filter(|e| e.path().join("staged.json").is_file())
    .filter_map(|e| e.file_name().to_str().map(str::to_string))
    .filter(|v| super::is_newer(v, current))
    .max_by(|a, b| {
      if super::is_newer(a, b) {
        std::cmp::Ordering::Greater
      } else if super::is_newer(b, a) {
        std::cmp::Ordering::Less
      } else {
        std::cmp::Ordering::Equal
      }
    })
}

/// Removes kept releases that are not newer than `current`.
pub fn prune(data_dir: &Path, current: &str) {
  let Ok(entries) = std::fs::read_dir(updates_dir(data_dir)) else {
    return;
  };
  for e in entries.flatten() {
    let name = e.file_name().to_string_lossy().into_owned();
    let version = name.trim_end_matches(".part");
    if !super::is_newer(version, current) && e.path().is_dir() {
      let _ = std::fs::remove_dir_all(e.path());
    }
  }
}

#[cfg(test)]
pub mod testing {
  //! A release on a local web server, signed with a throwaway key.
  use std::collections::HashMap;
  use std::io::{BufRead, BufReader, Write};
  use std::net::TcpListener;
  use std::sync::{Arc, Mutex};

  use sha2::{Digest, Sha256};

  use crate::updates::verify::testing::Signer;

  /// Files by URL path, and the paths requested.
  pub struct Server {
    pub base: String,
    pub files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    pub seen: Arc<Mutex<Vec<String>>>,
  }

  impl Server {
    pub fn start() -> Server {
      let listener = TcpListener::bind("127.0.0.1:0").unwrap();
      let base = format!("http://{}", listener.local_addr().unwrap());
      let files: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::default();
      let seen: Arc<Mutex<Vec<String>>> = Arc::default();
      let (f, s) = (Arc::clone(&files), Arc::clone(&seen));
      std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
          let mut reader = BufReader::new(stream.try_clone().unwrap());
          let mut first = String::new();
          let _ = reader.read_line(&mut first);
          loop {
            let mut h = String::new();
            if reader.read_line(&mut h).is_err() || h.trim().is_empty() {
              break;
            }
          }
          let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
          s.lock().unwrap().push(path.clone());
          let mut stream = stream;
          match f.lock().unwrap().get(&path) {
            Some(body) => {
              let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\
                 Connection: close\r\n\r\n",
                body.len()
              );
              let _ = stream.write_all(body);
            }
            None => {
              let _ = write!(
                stream,
                "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\
                 Connection: close\r\n\r\n"
              );
            }
          }
        }
      });
      Server { base, files, seen }
    }

    pub fn put(&self, path: &str, body: impl Into<Vec<u8>>) {
      self
        .files
        .lock()
        .unwrap()
        .insert(path.to_string(), body.into());
    }

    /// Publishes release `version` with `files`, signed by `signer` with
    /// the trusted comment `comment`, and names it the latest.
    pub fn release(
      &self,
      signer: &Signer,
      version: &str,
      comment: &str,
      files: &[(&str, &[u8])],
    ) {
      let mut sums = String::new();
      for (name, data) in files {
        let h: String = Sha256::digest(data)
          .iter()
          .map(|b| format!("{b:02x}"))
          .collect();
        sums.push_str(&format!("{h}  {name}\n"));
        self.put(&format!("/v{version}/{name}"), data.to_vec());
      }
      let sig = signer.sign(sums.as_bytes(), comment);
      self.put(&format!("/v{version}/SHA256SUMS"), sums.into_bytes());
      self.put(&format!("/v{version}/SHA256SUMS.minisig"), sig.into_bytes());
      self.put(
        "/latest.json",
        format!(
          "{{\"tag_name\":\"v{version}\",\"draft\":false,\
          \"prerelease\":false,\"html_url\":\
          \"https://github.com/KRuskowski/chook/releases/tag/v{version}\"}}"
        ),
      );
    }
  }
}

#[cfg(test)]
mod tests {
  use super::testing::Server;
  use super::*;
  use crate::updates::verify::testing::Signer;

  fn deb() -> Install {
    Install::Deb {
      gui: false,
      repo: false,
    }
  }

  fn deb_name(version: &str) -> String {
    deb().assets(version).remove(0)
  }

  fn none(_: &str, _: u64, _: Option<u64>) {}

  #[tokio::test]
  async fn a_signed_release_is_downloaded_once_and_checked_again() {
    let signer = Signer::new();
    let trusted = Trusted::from_base64(&[&signer.public]).unwrap();
    let server = Server::start();
    let name = deb_name("0.2.0");
    server.release(&signer, "0.2.0", "chook 0.2.0", &[(&name, b"package")]);
    let source = Source::Feed(server.base.clone());
    let data = tempfile::tempdir().unwrap();
    let staged = stage(&source, data.path(), "0.2.0", &deb(), &trusted, &none)
      .await
      .unwrap();
    assert_eq!(std::fs::read(staged.file(&name)).unwrap(), b"package");
    assert_eq!(newest(data.path(), "0.1.0").as_deref(), Some("0.2.0"));
    assert_eq!(newest(data.path(), "0.2.0"), None);
    // A second time: nothing is downloaded again.
    let before = server.seen.lock().unwrap().len();
    stage(&source, data.path(), "0.2.0", &deb(), &trusted, &none)
      .await
      .unwrap();
    assert_eq!(server.seen.lock().unwrap().len(), before);
    // Changed in the folder afterwards: refused when loaded.
    std::fs::write(staged.file(&name), b"other").unwrap();
    let e = load(data.path(), "0.2.0", &trusted)
      .unwrap_err()
      .to_string();
    assert!(e.contains("does not match"), "{e}");
    // Kept releases that are not newer go.
    prune(data.path(), "0.2.0");
    assert!(!updates_dir(data.path()).join("0.2.0").exists());
  }

  #[tokio::test]
  async fn unsigned_foreign_and_incomplete_releases_are_refused() {
    let signer = Signer::new();
    let trusted = Trusted::from_base64(&[&signer.public]).unwrap();
    let server = Server::start();
    let source = Source::Feed(server.base.clone());
    let data = tempfile::tempdir().unwrap();
    // Signed by someone else.
    let name = deb_name("0.2.0");
    server.release(&Signer::new(), "0.2.0", "chook 0.2.0", &[(&name, b"p")]);
    let e = stage(&source, data.path(), "0.2.0", &deb(), &trusted, &none)
      .await
      .unwrap_err()
      .to_string();
    assert!(e.contains("release key"), "{e}");
    // No signature at all.
    server
      .files
      .lock()
      .unwrap()
      .remove("/v0.2.0/SHA256SUMS.minisig");
    assert!(
      stage(&source, data.path(), "0.2.0", &deb(), &trusted, &none)
        .await
        .is_err()
    );
    // Signed, but without the file this installation needs.
    let name = deb_name("0.3.0");
    server.release(&signer, "0.3.0", "chook 0.3.0", &[("other.zip", b"z")]);
    let e = stage(&source, data.path(), "0.3.0", &deb(), &trusted, &none)
      .await
      .unwrap_err()
      .to_string();
    assert!(e.contains(&format!("has no {name}")), "{e}");
    // A file that is not what the list says.
    server.release(
      &signer,
      "0.4.0",
      "chook 0.4.0",
      &[(&deb_name("0.4.0"), b"p")],
    );
    server.put(&format!("/v0.4.0/{}", deb_name("0.4.0")), b"evil".to_vec());
    let e = stage(&source, data.path(), "0.4.0", &deb(), &trusted, &none)
      .await
      .unwrap_err()
      .to_string();
    assert!(e.contains("does not match"), "{e}");
    // Nothing of these is kept as ready.
    assert_eq!(newest(data.path(), "0.1.0"), None);
  }

  #[tokio::test]
  async fn an_appimage_for_another_cpu_is_refused() {
    let signer = Signer::new();
    let trusted = Trusted::from_base64(&[&signer.public]).unwrap();
    let server = Server::start();
    let source = Source::Feed(server.base.clone());
    let data = tempfile::tempdir().unwrap();
    let install = Install::AppImage { file: "/x".into() };
    let name = install.assets("0.2.0").remove(0);
    // An ELF header for the other CPU, under this computer's name.
    let mut elf = vec![0u8; 64];
    elf[..4].copy_from_slice(b"\x7fELF");
    elf[4] = 2;
    elf[5] = 1;
    let other: u16 = if std::env::consts::ARCH == "aarch64" {
      62
    } else {
      183
    };
    elf[18..20].copy_from_slice(&other.to_le_bytes());
    server.release(&signer, "0.2.0", "chook 0.2.0", &[(&name, &elf)]);
    let e = stage(&source, data.path(), "0.2.0", &install, &trusted, &none)
      .await
      .unwrap_err()
      .to_string();
    assert!(e.contains("this computer needs"), "{e}");
    assert_eq!(newest(data.path(), "0.1.0"), None);
  }
}
