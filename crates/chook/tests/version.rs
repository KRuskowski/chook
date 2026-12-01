//! `chook --version`, `chook version` and `chook --version --verbose`
//! end to end: the commit next to the version when it is known, and the
//! details (install, updates, folders) in words and as JSON.

use std::path::Path;
use std::process::Command;

use chook_protocol::VersionReport;

fn chook(home: &Path, args: &[&str]) -> String {
  let out = Command::new(env!("CARGO_BIN_EXE_chook"))
    .args(args)
    .env("CHOOK_DATA_DIR", home.join("data"))
    .env("CHOOK_CONFIG", home.join("config.toml"))
    .env("CHOOK_NO_UPDATE_CHECK", "1")
    .env("NO_COLOR", "1")
    .env_remove("APPIMAGE")
    .env_remove("APPDIR")
    .output()
    .expect("run chook");
  assert!(out.status.success(), "{out:?}");
  String::from_utf8(out.stdout).unwrap()
}

/// `0.2.2 (abc1234)` with the commit build.rs found, else `0.2.2`.
fn expected_version() -> String {
  match option_env!("CHOOK_BUILD_COMMIT") {
    Some(c) => format!("{} ({c})", env!("CARGO_PKG_VERSION")),
    None => env!("CARGO_PKG_VERSION").to_string(),
  }
}

#[test]
fn version_names_the_commit_when_it_is_known() {
  let home = tempfile::tempdir().unwrap();
  let line = chook(home.path(), &["--version"]);
  assert_eq!(line, format!("chook {}\n", expected_version()));
  // In this repository's checkout the commit is known.
  if Path::new(env!("CARGO_MANIFEST_DIR"))
    .join("../../.git")
    .exists()
    && option_env!("CHOOK_BUILD_COMMIT").is_none()
  {
    panic!("built in a git checkout, but without the commit");
  }
  if let Some(c) = option_env!("CHOOK_BUILD_COMMIT") {
    assert!(c.len() >= 7 && c.chars().all(|ch| ch.is_ascii_hexdigit()));
  }
}

#[test]
fn version_verbose_and_the_command_print_the_details() {
  let home = tempfile::tempdir().unwrap();
  let words = chook(home.path(), &["version"]);
  assert_eq!(words, chook(home.path(), &["--version", "--verbose"]));
  let first = words.lines().next().unwrap();
  assert!(
    first.starts_with(&format!("chook {}", env!("CARGO_PKG_VERSION"))),
    "{words}"
  );
  for label in [
    "built for",
    "protocol     version 1",
    "installed as",
    "updates",
    "data folder",
  ] {
    assert!(words.contains(label), "{label} missing in:\n{words}");
  }
  assert!(words.contains("CHOOK_NO_UPDATE_CHECK is set"), "{words}");
}

#[test]
fn version_json_reports_a_newer_release_the_cache_knows() {
  let home = tempfile::tempdir().unwrap();
  let data = home.path().join("data");
  std::fs::create_dir_all(&data).unwrap();
  let url = "https://github.com/KRuskowski/chook/releases/tag/v99.0.0";
  let cache = serde_json::json!({
    "checked_at": "2026-11-30T08:00:00Z",
    "latest": {"version": "99.0.0", "url": url}
  });
  std::fs::write(data.join("update-check.json"), cache.to_string()).unwrap();
  let json = chook(home.path(), &["version", "--json"]);
  let r: VersionReport = serde_json::from_str(&json).unwrap();
  assert_eq!(r.version, env!("CARGO_PKG_VERSION"));
  assert_eq!(r.protocol_version, chook_protocol::PROTOCOL_VERSION);
  assert_eq!(r.build.commit.as_deref(), option_env!("CHOOK_BUILD_COMMIT"));
  assert!(!r.build.target.is_empty());
  // A test build in target/: on Windows a writable folder counts as the
  // zip, elsewhere it is a build of one's own.
  let (kind, note) = if cfg!(windows) {
    ("zip", "Run `chook update` to install it now.")
  } else {
    ("other", "Download it from the release page.")
  };
  assert_eq!(r.install.kind, kind);
  assert!(!r.update.check);
  assert_eq!(r.update.latest.as_deref(), Some("99.0.0"));
  assert_eq!(r.update.note.as_deref(), Some(note));
  assert!(
    r.update
      .checked_at
      .unwrap()
      .starts_with("2026-11-30T08:00:00")
  );
  // The same folder, whatever spelling (Windows reports the long form of
  // an 8.3 temp path).
  let reported = std::path::PathBuf::from(r.data_dir.as_deref().unwrap());
  assert_eq!(
    reported.canonicalize().unwrap(),
    data.canonicalize().unwrap()
  );
}
