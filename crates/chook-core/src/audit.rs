//! Append-only audit log of file tool calls, one JSON object per line.
//!
//! Every call the model makes through [`crate::sandbox::Sandbox`] ends up
//! here: reads when they run, changes when they are applied, denied or fail.
//! The default location is `audit.log` in chook's data directory; tests and
//! callers can point it anywhere with [`AuditLog::new`].

#![allow(dead_code)]

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use serde::Serialize;

/// File name of the audit log inside chook's data directory.
pub const FILE_NAME: &str = "audit.log";

/// How a tool call ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
  /// Ran: reads automatically, changes after the user approved them.
  Approved,
  /// The user declined the change.
  Denied,
  /// Refused by the sandbox or failed while running.
  Error,
}

/// Why a call was allowed, asked about or refused.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Decision {
  /// `allow`, `ask` or `deny`.
  pub decision: String,
  /// The rule that decided, e.g. `deny read:secrets/**`; absent when the
  /// mode's default decided.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub rule: Option<String>,
  /// Where the rule came from (`user <file>:<line>`, `project ...`,
  /// `session`, `flag`), or the mode (`mode auto-edit (built-in default)`).
  pub source: String,
  /// The user's answer when they were asked: `y`, `s`, `p`, `n`, `d`, `q`.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub answer: Option<String>,
}

/// One line of the audit log.
#[derive(Debug, Serialize)]
pub struct Entry<'a> {
  /// UTC time in RFC 3339 format with milliseconds.
  pub time: String,
  pub tool: &'a str,
  /// Paths as the sandbox resolved them (relative to the root), or as the
  /// model sent them when resolving failed.
  pub paths: Vec<String>,
  pub outcome: Outcome,
  /// Bytes returned to the model (reads) or written to disk (changes).
  pub bytes: u64,
  /// Error message or the user's reason for declining.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub detail: Option<&'a str>,
  /// The permission decision, for calls that needed one.
  #[serde(flatten)]
  pub decision: Option<Decision>,
  /// For `run_command`: the command and how it ended.
  #[serde(flatten)]
  pub command: Option<CommandRecord>,
  /// For `web_fetch` and `web_search`: what went where.
  #[serde(flatten)]
  pub web: Option<WebRecord>,
}

/// What the audit log keeps of a web fetch or search.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct WebRecord {
  /// The address asked for.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub url: Option<String>,
  /// Where it led, when that is another address.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub final_url: Option<String>,
  /// The HTTP status of the last answer.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub status: Option<u16>,
  /// Bytes received from the server.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub received: Option<u64>,
  /// Taken from the cache.
  #[serde(skip_serializing_if = "std::ops::Not::not")]
  pub cached: bool,
  /// The document it was indexed as.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub document: Option<String>,
  /// A search's query.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub query: Option<String>,
  /// Where the search went: `provider`, `searxng`, `brave`, `tavily`.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub via: Option<String>,
  /// How many results it had.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub results: Option<usize>,
}

/// What the audit log keeps of a command (`run_command`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CommandRecord {
  /// The command line as the model sent it.
  pub command: String,
  /// The folder, relative to the project.
  pub cwd: String,
  /// The command's number in the session.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub id: Option<u64>,
  /// The exit code, when it ended with one.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub exit: Option<i32>,
  /// `exit 0`, `timed out`, `stopped`, `background`, ...
  #[serde(skip_serializing_if = "Option::is_none")]
  pub ended: Option<String>,
  #[serde(skip_serializing_if = "Option::is_none")]
  pub duration_ms: Option<u64>,
}

impl<'a> Entry<'a> {
  pub fn new(tool: &'a str, paths: Vec<String>, outcome: Outcome) -> Self {
    Entry {
      time: chrono::Utc::now()
        .to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
      tool,
      paths,
      outcome,
      bytes: 0,
      detail: None,
      decision: None,
      command: None,
      web: None,
    }
  }
}

/// Appends [`Entry`] lines to a file.
#[derive(Debug, Clone)]
pub struct AuditLog {
  path: PathBuf,
}

impl AuditLog {
  pub fn new(path: impl Into<PathBuf>) -> Self {
    AuditLog { path: path.into() }
  }

  /// The log at [`FILE_NAME`] inside `dir` (usually `config::data_dir()`).
  pub fn in_dir(dir: &Path) -> Self {
    AuditLog::new(dir.join(FILE_NAME))
  }

  pub fn path(&self) -> &Path {
    &self.path
  }

  /// Appends one line. The line is written with a single `write` call on a
  /// file opened for appending, so concurrent writers do not interleave.
  pub fn record(&self, entry: &Entry) -> io::Result<()> {
    let mut line = serde_json::to_vec(entry).map_err(io::Error::other)?;
    line.push(b'\n');
    if let Some(dir) = self.path.parent()
      && !dir.as_os_str().is_empty()
    {
      std::fs::create_dir_all(dir)?;
    }
    let mut file = OpenOptions::new()
      .create(true)
      .append(true)
      .open(&self.path)?;
    file.write_all(&line)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn writes_one_json_object_per_line() {
    let dir = tempfile::tempdir().unwrap();
    let log = AuditLog::in_dir(&dir.path().join("nested"));
    let mut entry =
      Entry::new("read_file", vec!["a.txt".into()], Outcome::Approved);
    entry.bytes = 12;
    log.record(&entry).unwrap();
    let mut entry = Entry::new("write_file", vec![], Outcome::Denied);
    entry.detail = Some("not now");
    log.record(&entry).unwrap();

    let text = std::fs::read_to_string(log.path()).unwrap();
    let lines: Vec<serde_json::Value> = text
      .lines()
      .map(|l| serde_json::from_str(l).unwrap())
      .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["tool"], "read_file");
    assert_eq!(lines[0]["outcome"], "approved");
    assert_eq!(lines[0]["bytes"], 12);
    assert_eq!(lines[0]["paths"][0], "a.txt");
    assert!(lines[0].get("detail").is_none());
    assert_eq!(lines[1]["outcome"], "denied");
    assert_eq!(lines[1]["detail"], "not now");
    assert!(lines[1]["time"].as_str().unwrap().ends_with('Z'));
    assert!(lines[0].get("decision").is_none());
  }

  #[test]
  fn decisions_name_rule_and_source() {
    let dir = tempfile::tempdir().unwrap();
    let log = AuditLog::in_dir(dir.path());
    let mut entry = Entry::new("read_file", vec!["k".into()], Outcome::Denied);
    entry.decision = Some(Decision {
      decision: "deny".into(),
      rule: Some("deny read:secrets/**".into()),
      source: "user /c/config.toml:3".into(),
      answer: None,
    });
    log.record(&entry).unwrap();
    let text = std::fs::read_to_string(log.path()).unwrap();
    let line: serde_json::Value = serde_json::from_str(text.trim()).unwrap();
    assert_eq!(line["decision"], "deny");
    assert_eq!(line["rule"], "deny read:secrets/**");
    assert_eq!(line["source"], "user /c/config.toml:3");
    assert!(line.get("answer").is_none());
  }
}
