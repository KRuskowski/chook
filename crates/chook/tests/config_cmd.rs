//! `chook config ...` end to end, as the desktop app runs it: settings
//! are changed one at a time with the file's comments kept, bad values
//! are refused without writing, the report names where keys come from
//! but never a key, and a key piped to `config login` is tried against a
//! mock server and kept only when it works.

use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};

use chook_protocol::{LoginReport, ProviderModels};

const GOOD: &str = "sk-config-good";
const BAD: &str = "sk-config-wrong";

/// Answers `GET /v1/models`: two models for [`GOOD`] (as a bearer token
/// or, as the Claude API takes it, in `x-api-key`), 401 otherwise; 404
/// for every other path.
fn mock() -> String {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let url = format!("http://{}/v1", listener.local_addr().unwrap());
  std::thread::spawn(move || {
    for mut stream in listener.incoming().flatten() {
      let mut reader = BufReader::new(stream.try_clone().unwrap());
      let mut first = String::new();
      let _ = reader.read_line(&mut first);
      let mut auth = String::new();
      loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
          break;
        }
        let lower = line.to_lowercase();
        if lower.starts_with("authorization:")
          || lower.starts_with("x-api-key:")
        {
          auth = line.trim().to_string();
        }
      }
      let (status, body) = if !first.starts_with("GET /v1/models") {
        ("404 Not Found", "not found")
      } else if auth.ends_with(&format!("Bearer {GOOD}"))
        || auth.ends_with(&format!(": {GOOD}"))
      {
        ("200 OK", r#"{"data":[{"id":"mock-a"},{"id":"mock-b"}]}"#)
      } else {
        (
          "401 Unauthorized",
          r#"{"error":{"message":"Invalid API key"}}"#,
        )
      };
      let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
      );
    }
  });
  url
}

struct Home {
  dir: tempfile::TempDir,
}

impl Home {
  fn new(config: &str) -> Home {
    let home = Home {
      dir: tempfile::tempdir().unwrap(),
    };
    std::fs::write(home.config(), config).unwrap();
    home
  }

  fn config(&self) -> PathBuf {
    self.dir.path().join("config.toml")
  }

  fn text(&self) -> String {
    std::fs::read_to_string(self.config()).unwrap()
  }

  /// chook with nothing from the developer's environment: no API keys,
  /// no session bus (so no system keyring), no real config folder.
  fn run(&self, args: &[&str], stdin: Option<&str>) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_chook"));
    cmd
      .args(args)
      .env_clear()
      .env("CHOOK_NO_MODEL_DOWNLOAD", "1");
    // Windows cannot open a network connection without SystemRoot ("The
    // requested service provider could not be loaded", os error 10106).
    for var in ["PATH", "SYSTEMROOT", "WINDIR"] {
      if let Some(v) = std::env::var_os(var) {
        cmd.env(var, v);
      }
    }
    let d = self.dir.path();
    cmd
      .env("HOME", d)
      .env("USERPROFILE", d)
      .env("APPDATA", d.join("appdata"))
      .env("LOCALAPPDATA", d.join("localappdata"))
      .env("XDG_CONFIG_HOME", d.join("xdg-config"))
      .env("XDG_DATA_HOME", d.join("xdg-data"))
      .env("CHOOK_CONFIG", self.config())
      .env("NO_COLOR", "1");
    cmd
      .stdin(Stdio::piped())
      .stdout(Stdio::piped())
      .stderr(Stdio::piped());
    let mut child = cmd.spawn().expect("run chook");
    let mut input = child.stdin.take().unwrap();
    if let Some(text) = stdin {
      input.write_all(text.as_bytes()).unwrap();
    }
    drop(input);
    child.wait_with_output().unwrap()
  }
}

fn out(o: &Output) -> String {
  format!(
    "{}{}",
    String::from_utf8_lossy(&o.stdout),
    String::from_utf8_lossy(&o.stderr)
  )
}

const FILE: &str = "\
# Test settings.
key_store = \"file\"

[memory]
# Remember things.
enabled = true
";

#[test]
fn settings_change_one_at_a_time_and_keep_the_comments() {
  let home = Home::new(FILE);
  let o = home.run(
    &["config", "set", "memory.enabled", "false", "effort", "high"],
    None,
  );
  assert!(o.status.success(), "{}", out(&o));
  let text = home.text();
  assert!(text.starts_with("# Test settings."), "{text}");
  assert!(
    text.contains("# Remember things.\nenabled = false"),
    "{text}"
  );
  assert!(text.contains("effort = \"high\""), "{text}");
  // Refused: nothing written, the reason on stderr.
  let o = home.run(&["config", "set", "effort", "huge"], None);
  assert!(!o.status.success());
  assert!(out(&o).contains("one of low, medium"), "{}", out(&o));
  assert_eq!(home.text(), text);
  let o = home.run(&["config", "unset", "effort"], None);
  assert!(o.status.success(), "{}", out(&o));
  assert!(!home.text().contains("effort"));
  // The report, as the desktop app reads it.
  let o = home.run(&["config", "show", "--json"], None);
  assert!(o.status.success(), "{}", out(&o));
  let r: chook_protocol::ConfigReport =
    serde_json::from_slice(&o.stdout).expect("a config report");
  assert!(r.exists && r.error.is_none());
  let memory = r.settings.iter().find(|s| s.key == "memory.enabled");
  assert_eq!(memory.unwrap().value.as_deref(), Some("false"));
  // No key anywhere: nothing can be used yet.
  assert!(r.selected.is_none() && r.selection_error.is_some());
  assert!(
    r.providers
      .iter()
      .all(|p| !p.key.available || !p.key.needed)
  );
}

/// Claude through `ant` from a folder of its own, the header's key
/// quoted, as written by hand.
const ANT_FILE: &str = "\
# Test settings.
key_store = \"file\"
default = \"work\"

[providers.work]
url = \"https://llm.example.com/v1\"
model = \"big\"

[providers.anthropic]
auth = \"bearer\"
key_cmd = \"~/opt/anthropic-cli/ant auth print-credentials --access-token\"
headers = { \"anthropic-beta\" = \"oauth-2025-04-20\" }
";

#[test]
fn a_new_default_provider_leaves_how_its_key_is_got_alone() {
  let home = Home::new(ANT_FILE);
  let o = home.run(&["config", "set", "default", "anthropic"], None);
  assert!(o.status.success(), "{}", out(&o));
  let changed =
    ANT_FILE.replace("default = \"work\"", "default = \"anthropic\"");
  assert_eq!(home.text(), changed);
  // Asking for the ant sign-in again keeps the command that has it.
  let o = home.run(&["config", "use-ant"], None);
  assert!(o.status.success(), "{}", out(&o));
  assert_eq!(home.text(), changed);
  assert!(out(&o).contains("signs in with ant already"), "{}", out(&o));
}

#[test]
fn a_piped_key_is_tried_and_kept_only_when_it_works() {
  let url = mock();
  let home = Home::new(FILE);
  let o = home.run(
    &["config", "login", "work", "--url", &url, "--default"],
    Some(&format!("{BAD}\n")),
  );
  assert!(!o.status.success());
  assert!(out(&o).contains("did not accept"), "{}", out(&o));
  assert!(!home.text().contains("[providers.work]"));
  let o = home.run(
    &[
      "config",
      "login",
      "work",
      "--url",
      &url,
      "--model",
      "mock-a",
      "--default",
    ],
    Some(&format!("{GOOD}\n")),
  );
  assert!(o.status.success(), "{}", out(&o));
  assert!(!out(&o).contains(GOOD), "{}", out(&o));
  let text = home.text();
  assert!(text.contains("default = \"work\""), "{text}");
  assert!(text.contains("model = \"mock-a\""), "{text}");
  assert!(!text.contains(GOOD), "{text}");
  let o = home.run(&["config", "show", "--json"], None);
  let r: chook_protocol::ConfigReport =
    serde_json::from_slice(&o.stdout).unwrap();
  assert!(!String::from_utf8_lossy(&o.stdout).contains(GOOD));
  let work = r.providers.iter().find(|p| p.name == "work").unwrap();
  assert!(work.default && work.key.available, "{work:?}");
  assert_eq!(work.key.kind, "stored-file");
  assert_eq!(r.selected.as_deref(), Some("work"));
  // And out again.
  let o = home.run(&["config", "logout", "work"], None);
  assert!(o.status.success(), "{}", out(&o));
  let o = home.run(&["config", "show", "--json"], None);
  let r: chook_protocol::ConfigReport =
    serde_json::from_slice(&o.stdout).unwrap();
  let work = r.providers.iter().find(|p| p.name == "work").unwrap();
  assert!(!work.key.available, "{work:?}");
}

/// `config login --json`, as the desktop app runs it.
fn login_json(home: &Home, args: &[&str], key: &str) -> LoginReport {
  let mut all = vec!["config", "login"];
  all.extend(args);
  all.push("--json");
  let o = home.run(&all, Some(&format!("{key}\n")));
  assert!(o.status.success(), "{}", out(&o));
  assert!(!out(&o).contains(GOOD), "{}", out(&o));
  serde_json::from_slice(&o.stdout).expect("a login report")
}

#[test]
fn a_login_reports_what_happened_as_json() {
  let url = mock();
  let root = url.trim_end_matches("/v1").to_string();
  let home = Home::new(FILE);
  // A wrong key: rejected, with the server's words; nothing kept.
  let r = login_json(&home, &["work", "--url", &url], BAD);
  assert!(!r.ok, "{r:?}");
  let p = r.problem.unwrap();
  assert_eq!(p.kind, "rejected");
  assert!(p.detail.contains("HTTP 401: Invalid API key"), "{p:?}");
  assert!(!home.text().contains("[providers.work]"));
  // Nothing answers: unreachable.
  let closed = TcpListener::bind("127.0.0.1:0").unwrap();
  let gone = format!("http://{}/v1", closed.local_addr().unwrap());
  drop(closed);
  let r = login_json(&home, &["work", "--url", &gone], GOOD);
  assert_eq!(r.problem.unwrap().kind, "unreachable");
  assert!(!home.text().contains("[providers.work]"));
  // The address without /v1: chook finds the models there and keeps
  // that address; the key is tried, the models are reported.
  let r = login_json(&home, &["work", "--url", &root], GOOD);
  assert!(r.ok && r.checked, "{r:?}");
  assert_eq!(r.url.as_deref(), Some(url.as_str()));
  assert_eq!(r.models, ["mock-a", "mock-b"]);
  assert_eq!(r.stored.as_deref(), Some("file"));
  assert_eq!((r.model, r.default), (None, false));
  assert!(home.text().contains(&format!("url = \"{url}\"")));
  // A name chook cannot keep a key for: refused.
  let r = login_json(&home, &["bad name", "--url", &url], GOOD);
  assert_eq!(r.problem.unwrap().kind, "refused");
}

#[test]
fn a_claude_key_is_tried_with_its_own_header() {
  let url = mock();
  let root = url.trim_end_matches("/v1").to_string();
  let file = format!("{FILE}\n[providers.anthropic]\nurl = \"{root}\"\n");
  let home = Home::new(&file);
  let r = login_json(&home, &["anthropic", "--default"], BAD);
  assert_eq!(r.problem.unwrap().kind, "rejected");
  let r = login_json(&home, &["anthropic", "--default"], GOOD);
  assert!(r.ok && r.checked && r.default, "{r:?}");
  assert_eq!(r.models, ["mock-a", "mock-b"]);
  // Its address stays as written.
  assert_eq!(r.url.as_deref(), Some(root.as_str()));
  assert!(home.dir.path().join("keys").join("anthropic").exists());
}

#[test]
fn a_provider_is_checked_changed_and_removed() {
  let url = mock();
  let home = Home::new(FILE);
  // A request's path pasted with the address: the base address is kept.
  let pasted = format!("{url}/chat/completions");
  let r = login_json(&home, &["work", "--url", &pasted, "--default"], GOOD);
  assert!(r.ok && r.checked, "{r:?}");
  assert!(home.text().contains(&format!("url = \"{url}\"")));
  // Its key tried, wherever it comes from.
  let o = home.run(&["config", "check", "work", "--json"], None);
  assert!(o.status.success(), "{}", out(&o));
  let r: LoginReport = serde_json::from_slice(&o.stdout).unwrap();
  assert!(r.ok && r.checked, "{r:?}");
  assert_eq!(r.models, ["mock-a", "mock-b"]);
  assert!(!out(&o).contains(GOOD));
  // Its models for the desktop app's picker, with what chook knows.
  let o = home.run(&["config", "models", "work", "--json"], None);
  assert!(o.status.success(), "{}", out(&o));
  assert!(!out(&o).contains(GOOD));
  let m: ProviderModels = serde_json::from_slice(&o.stdout).unwrap();
  assert!(m.ok && m.listed && m.problem.is_none(), "{m:?}");
  let ids: Vec<&str> = m.models.iter().map(|x| x.id.as_str()).collect();
  assert_eq!(ids, ["mock-a", "mock-b"]);
  assert!(m.models.iter().all(|x| !x.current));
  // A key that no longer works.
  let key_file = home.dir.path().join("keys").join("work");
  std::fs::write(&key_file, BAD).unwrap();
  let o = home.run(&["config", "check", "work", "--json"], None);
  let r: LoginReport = serde_json::from_slice(&o.stdout).unwrap();
  assert_eq!(r.problem.unwrap().kind, "rejected");
  let o = home.run(&["config", "models", "work", "--json"], None);
  assert!(o.status.success(), "{}", out(&o));
  let m: ProviderModels = serde_json::from_slice(&o.stdout).unwrap();
  assert!(!m.ok && m.models.is_empty(), "{m:?}");
  assert_eq!(m.problem.unwrap().kind, "rejected");
  let o = home.run(&["config", "check", "nobody", "--json"], None);
  let r: LoginReport = serde_json::from_slice(&o.stdout).unwrap();
  assert_eq!(r.problem.unwrap().kind, "refused");
  // Its address changed: only that line.
  let before = home.text();
  let o = home.run(
    &[
      "config",
      "set",
      "providers.work.url",
      "https://llm.example.org/v1/",
    ],
    None,
  );
  assert!(o.status.success(), "{}", out(&o));
  assert_eq!(
    home.text(),
    before.replace(&url, "https://llm.example.org/v1")
  );
  // Removed: its section, the default naming it, its stored key; the
  // rest of the file as it was.
  let o = home.run(&["config", "remove", "work"], None);
  assert!(o.status.success(), "{}", out(&o));
  let text = home.text();
  assert!(!text.contains("work"), "{text}");
  assert!(
    text.contains("# Remember things.\nenabled = true"),
    "{text}"
  );
  assert!(!key_file.exists());
  let o = home.run(&["config", "remove", "nobody"], None);
  assert!(!o.status.success());
}
