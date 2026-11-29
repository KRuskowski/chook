//! `chook update` end to end, as an AppImage would run it: a release on a
//! local web server (`CHOOK_UPDATE_FEED`), signed with a throwaway key
//! that only debug builds accept (`CHOOK_UPDATE_TEST_KEY`), and the
//! AppImage played by a copy of this chook: the runtime's `APPIMAGE` and
//! `APPDIR` point at a file and at the folder the program runs from.

#![cfg(target_os = "linux")]

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Cursor, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use sha2::{Digest, Sha256};

type Files = Arc<Mutex<HashMap<String, Vec<u8>>>>;

fn serve() -> (String, Files) {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let base = format!("http://{}", listener.local_addr().unwrap());
  let files: Files = Arc::default();
  let f = Arc::clone(&files);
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
  (base, files)
}

struct Key {
  public: String,
  pk: minisign::PublicKey,
  sk: minisign::SecretKey,
}

impl Key {
  fn new() -> Key {
    let minisign::KeyPair { pk, sk } =
      minisign::KeyPair::generate_unencrypted_keypair().unwrap();
    Key {
      public: pk.to_base64(),
      pk,
      sk,
    }
  }

  fn sign(&self, data: &[u8], comment: &str) -> String {
    minisign::sign(
      Some(&self.pk),
      &self.sk,
      Cursor::new(data),
      Some(comment),
      None,
    )
    .unwrap()
    .to_string()
  }
}

/// Publishes `version` with `files` on the server, signed by `key`.
fn release(
  files: &Files,
  key: &Key,
  version: &str,
  assets: &[(String, Vec<u8>)],
) {
  let mut sums = String::new();
  let mut f = files.lock().unwrap();
  for (name, data) in assets {
    let h: String = Sha256::digest(data)
      .iter()
      .map(|b| format!("{b:02x}"))
      .collect();
    sums.push_str(&format!("{h}  {name}\n"));
    f.insert(format!("/v{version}/{name}"), data.clone());
  }
  let sig = key.sign(sums.as_bytes(), &format!("chook {version}"));
  f.insert(format!("/v{version}/SHA256SUMS"), sums.into_bytes());
  f.insert(format!("/v{version}/SHA256SUMS.minisig"), sig.into_bytes());
  f.insert(
    "/latest.json".into(),
    format!(
      "{{\"tag_name\":\"v{version}\",\"draft\":false,\
      \"prerelease\":false,\"html_url\":\
      \"https://github.com/KRuskowski/chook/releases/tag/v{version}\"}}"
    )
    .into_bytes(),
  );
}

/// A home with the "AppImage" (a copy of chook) and the "mount" chook
/// runs from.
struct Setup {
  _dir: tempfile::TempDir,
  home: PathBuf,
  appimage: PathBuf,
  program: PathBuf,
  data: PathBuf,
  base: String,
  files: Files,
  key: Key,
}

const MARK: &[u8] = b"\0this is the new release\0";

fn chook_bytes() -> Vec<u8> {
  std::fs::read(env!("CARGO_BIN_EXE_chook")).unwrap()
}

fn setup() -> Setup {
  let dir = tempfile::tempdir().unwrap();
  let home = dir.path().join("home");
  let mount = dir.path().join("mount");
  std::fs::create_dir_all(home.join("Apps")).unwrap();
  std::fs::create_dir_all(mount.join("usr/bin")).unwrap();
  let appimage = home.join("Apps/chook.AppImage");
  let program = mount.join("usr/bin/chook");
  for p in [&appimage, &program] {
    std::fs::copy(env!("CARGO_BIN_EXE_chook"), p).unwrap();
  }
  let (base, files) = serve();
  Setup {
    data: home.join("data"),
    _dir: dir,
    home,
    appimage,
    program,
    base,
    files,
    key: Key::new(),
  }
}

impl Setup {
  fn asset(&self, version: &str) -> String {
    format!("chook-{version}-{}.AppImage", std::env::consts::ARCH)
  }

  fn run(&self, args: &[&str]) -> Output {
    Command::new(&self.program)
      .args(args)
      // Tests never download the local model.
      .env_clear()
      .env("CHOOK_NO_MODEL_DOWNLOAD", "1")
      .env("PATH", std::env::var_os("PATH").unwrap_or_default())
      .env("HOME", &self.home)
      .env("CHOOK_CONFIG", self.home.join("config.toml"))
      .env("CHOOK_DATA_DIR", &self.data)
      .env("CHOOK_UPDATE_FEED", &self.base)
      .env("CHOOK_UPDATE_TEST_KEY", &self.key.public)
      .env("APPIMAGE", &self.appimage)
      .env(
        "APPDIR",
        self
          .program
          .parent()
          .unwrap()
          .parent()
          .unwrap()
          .parent()
          .unwrap(),
      )
      .output()
      .unwrap()
  }

  fn new_release(&self) -> Vec<u8> {
    let mut b = chook_bytes();
    b.extend_from_slice(MARK);
    b
  }

  fn updated(&self) -> bool {
    std::fs::read(&self.appimage).unwrap().ends_with(MARK)
  }

  fn leftovers(&self) -> Vec<String> {
    std::fs::read_dir(self.appimage.parent().unwrap())
      .unwrap()
      .flatten()
      .map(|e| e.file_name().to_string_lossy().into_owned())
      .filter(|n| n != "chook.AppImage")
      .collect()
  }
}

fn text(o: &Output) -> String {
  format!(
    "{}{}",
    String::from_utf8_lossy(&o.stdout),
    String::from_utf8_lossy(&o.stderr)
  )
}

#[test]
fn update_installs_a_signed_release_in_place_of_the_appimage() {
  let s = setup();
  release(
    &s.files,
    &s.key,
    "9.9.9",
    &[(s.asset("9.9.9"), s.new_release())],
  );
  let check = s.run(&["update", "--check"]);
  assert!(
    text(&check).contains("chook 9.9.9 is out"),
    "{}",
    text(&check)
  );
  assert!(text(&check).contains("the AppImage"), "{}", text(&check));
  assert!(!s.updated());
  let out = s.run(&["update"]);
  assert!(out.status.success(), "{}", text(&out));
  assert!(
    text(&out).contains("chook 9.9.9 is installed"),
    "{}",
    text(&out)
  );
  assert!(s.updated());
  assert!(s.leftovers().is_empty(), "{:?}", s.leftovers());
}

#[test]
fn update_refuses_tampered_foreign_and_wrong_cpu_releases() {
  let s = setup();
  // Changed after signing.
  release(
    &s.files,
    &s.key,
    "9.9.9",
    &[(s.asset("9.9.9"), s.new_release())],
  );
  s.files
    .lock()
    .unwrap()
    .insert(format!("/v9.9.9/{}", s.asset("9.9.9")), b"evil".to_vec());
  let out = s.run(&["update"]);
  assert!(!out.status.success());
  assert!(
    text(&out).contains("does not match its signed checksum"),
    "{}",
    text(&out)
  );
  assert!(!s.updated());
  // Signed by somebody else.
  let other = Key::new();
  release(
    &s.files,
    &other,
    "9.9.8",
    &[(s.asset("9.9.8"), s.new_release())],
  );
  let out = s.run(&["update"]);
  assert!(text(&out).contains("release key"), "{}", text(&out));
  assert!(!s.updated());
  // Not signed at all.
  release(
    &s.files,
    &s.key,
    "9.9.7",
    &[(s.asset("9.9.7"), s.new_release())],
  );
  s.files.lock().unwrap().remove("/v9.9.7/SHA256SUMS.minisig");
  let out = s.run(&["update"]);
  assert!(!out.status.success(), "{}", text(&out));
  assert!(!s.updated());
  // Signed, under this computer's name, but for the other CPU.
  let mut foreign = s.new_release();
  let other_cpu: u16 = if std::env::consts::ARCH == "aarch64" {
    62
  } else {
    183
  };
  foreign[18..20].copy_from_slice(&other_cpu.to_le_bytes());
  release(&s.files, &s.key, "9.9.6", &[(s.asset("9.9.6"), foreign)]);
  let out = s.run(&["update"]);
  assert!(text(&out).contains("this computer needs"), "{}", text(&out));
  assert!(!s.updated());
  assert!(s.leftovers().is_empty(), "{:?}", s.leftovers());
}

#[test]
fn update_never_goes_back_to_an_older_release() {
  let s = setup();
  release(
    &s.files,
    &s.key,
    "0.0.1",
    &[(s.asset("0.0.1"), s.new_release())],
  );
  let out = s.run(&["update"]);
  assert!(out.status.success(), "{}", text(&out));
  assert!(
    text(&out).contains("is the newest release"),
    "{}",
    text(&out)
  );
  assert!(!s.updated());
}

#[test]
fn update_waits_while_another_chook_runs() {
  let s = setup();
  release(
    &s.files,
    &s.key,
    "9.9.9",
    &[(s.asset("9.9.9"), s.new_release())],
  );
  std::fs::create_dir_all(&s.data).unwrap();
  // Another chook: holds the shared lock, as every chook process does.
  let other = File::create(s.data.join("running.lock")).unwrap();
  other.lock_shared().unwrap();
  let out = s.run(&["update"]);
  assert!(out.status.success(), "{}", text(&out));
  assert!(
    text(&out).contains("Another chook is running"),
    "{}",
    text(&out)
  );
  assert!(!s.updated());
  // Downloaded already: once nothing else runs, it goes in place.
  drop(other);
  let out = s.run(&["update", "--apply-staged"]);
  assert!(out.status.success(), "{}", text(&out));
  assert!(
    String::from_utf8_lossy(&out.stdout).contains("updated 9.9.9"),
    "{}",
    text(&out)
  );
  assert!(s.updated());
  // Nothing left to do.
  let out = s.run(&["update", "--apply-staged"]);
  assert!(
    String::from_utf8_lossy(&out.stdout).trim().is_empty(),
    "{}",
    text(&out)
  );
}

#[test]
fn a_download_changed_in_the_data_folder_is_thrown_away() {
  let s = setup();
  release(
    &s.files,
    &s.key,
    "9.9.9",
    &[(s.asset("9.9.9"), s.new_release())],
  );
  std::fs::create_dir_all(&s.data).unwrap();
  let other = File::create(s.data.join("running.lock")).unwrap();
  other.lock_shared().unwrap();
  s.run(&["update"]);
  drop(other);
  // Somebody swaps the downloaded file.
  let kept: PathBuf = s.data.join("updates/9.9.9").join(s.asset("9.9.9"));
  assert!(kept.is_file());
  let mut swapped = chook_bytes();
  swapped.extend_from_slice(b"swapped");
  std::fs::write(&kept, swapped).unwrap();
  let out = s.run(&["update", "--apply-staged"]);
  assert!(text(&out).contains("thrown away"), "{}", text(&out));
  assert!(!s.updated());
  assert!(!Path::new(&kept).exists());
}

#[test]
fn apply_false_leaves_a_downloaded_release_alone() {
  let s = setup();
  release(
    &s.files,
    &s.key,
    "9.9.9",
    &[(s.asset("9.9.9"), s.new_release())],
  );
  std::fs::create_dir_all(&s.data).unwrap();
  let other = File::create(s.data.join("running.lock")).unwrap();
  other.lock_shared().unwrap();
  s.run(&["update"]);
  drop(other);
  std::fs::write(s.home.join("config.toml"), "[updates]\napply = false\n")
    .unwrap();
  let out = s.run(&["update", "--apply-staged"]);
  assert!(out.status.success(), "{}", text(&out));
  assert!(
    String::from_utf8_lossy(&out.stdout).trim().is_empty(),
    "{}",
    text(&out)
  );
  assert!(!s.updated());
  // `chook update` itself still installs it.
  let out = s.run(&["update"]);
  assert!(
    text(&out).contains("chook 9.9.9 is installed"),
    "{}",
    text(&out)
  );
  assert!(s.updated());
}
