//! Saved conversations.
//!
//! Every conversation is written as JSON to
//! `<data dir>/conversations/<timestamp>.json` after each answer, and
//! `<data dir>/last.json` mirrors the most recently saved one so that
//! `chook -c` can pick it up. The data dir is `config::data_dir()` in normal
//! use and any directory in tests.

use std::fs::{self, OpenOptions};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

use crate::client::Message;
use crate::config;

/// Appended to an answer that was stopped with Ctrl+C, both in what the
/// model sees on later turns and in saved transcripts.
pub const STOPPED_MARK: &str = "[answer stopped by the user]";

/// One message of a conversation, with what chook knows about it beyond
/// what the API needs.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Entry {
  pub role: String,
  pub content: String,
  /// The model that wrote this answer (assistant messages only).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub model: Option<String>,
  /// The answer was stopped with Ctrl+C; `content` is the partial text.
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub interrupted: bool,
}

impl Entry {
  pub fn user(content: impl Into<String>) -> Entry {
    Entry {
      role: "user".into(),
      content: content.into(),
      model: None,
      interrupted: false,
    }
  }

  pub fn assistant(
    content: impl Into<String>,
    model: &str,
    interrupted: bool,
  ) -> Entry {
    Entry {
      role: "assistant".into(),
      content: content.into(),
      model: Some(model.to_string()),
      interrupted,
    }
  }

  /// The message as sent to the API. A stopped answer carries a marker so
  /// the model knows it was cut short.
  pub fn to_message(&self) -> Message {
    if self.interrupted {
      let sep = if self.content.ends_with('\n') {
        "\n"
      } else {
        "\n\n"
      };
      Message::new(&self.role, format!("{}{sep}{STOPPED_MARK}", self.content))
    } else {
      Message::new(&self.role, self.content.clone())
    }
  }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Conversation {
  /// File name without `.json`; assigned on the first save.
  #[serde(default)]
  pub id: Option<String>,
  pub created: DateTime<Local>,
  pub updated: DateTime<Local>,
  pub provider: String,
  /// The model used most recently.
  pub model: String,
  #[serde(default)]
  pub system: Option<String>,
  #[serde(default)]
  pub messages: Vec<Entry>,
}

impl Conversation {
  pub fn new(provider: &str, model: &str, system: Option<String>) -> Self {
    let now = Local::now();
    Conversation {
      id: None,
      created: now,
      updated: now,
      provider: provider.to_string(),
      model: model.to_string(),
      system,
      messages: Vec::new(),
    }
  }

  /// The full request: system prompt (if any) and all messages.
  pub fn request(&self) -> Vec<Message> {
    let mut out = Vec::with_capacity(self.messages.len() + 1);
    if let Some(system) = &self.system {
      out.push(Message::new("system", system.clone()));
    }
    out.extend(self.messages.iter().map(Entry::to_message));
    out
  }

  /// The most recent answer, if any.
  pub fn last_answer(&self) -> Option<&Entry> {
    self.messages.iter().rev().find(|e| e.role == "assistant")
  }

  /// The conversation as a Markdown document.
  pub fn to_markdown(&self) -> String {
    let mut md = format!("# Conversation with {}\n\n", self.model);
    md.push_str(&format!(
      "- Started: {}\n- Provider: {}\n",
      self.created.format("%Y-%m-%d %H:%M"),
      self.provider
    ));
    if let Some(system) = &self.system {
      md.push_str(&format!("- System prompt: {}\n", system.trim()));
    }
    for entry in &self.messages {
      let who = match (entry.role.as_str(), &entry.model) {
        ("user", _) => "You".to_string(),
        (_, Some(model)) => model.clone(),
        (role, None) => role.to_string(),
      };
      md.push_str(&format!("\n## {who}\n\n{}\n", entry.content.trim_end()));
      if entry.interrupted {
        md.push_str(&format!("\n*{STOPPED_MARK}*\n"));
      }
    }
    md
  }
}

/// Where conversations live.
pub struct Store {
  root: PathBuf,
}

impl Store {
  pub fn new(root: impl Into<PathBuf>) -> Store {
    Store { root: root.into() }
  }

  /// The store in chook's data dir, if the system has one.
  pub fn open() -> Option<Store> {
    config::data_dir().map(Store::new)
  }

  pub fn root(&self) -> &Path {
    &self.root
  }

  fn conversations(&self) -> PathBuf {
    self.root.join("conversations")
  }

  fn last_path(&self) -> PathBuf {
    self.root.join("last.json")
  }

  /// Picks a file name from the creation time and reserves it, so two
  /// chook processes started in the same second never share a file.
  fn reserve_id(&self, created: &DateTime<Local>) -> Result<String> {
    let base = created.format("%Y-%m-%d_%H-%M-%S").to_string();
    for n in 1..1000 {
      let id = if n == 1 {
        base.clone()
      } else {
        format!("{base}-{n}")
      };
      let path = self.conversations().join(format!("{id}.json"));
      match OpenOptions::new().write(true).create_new(true).open(&path) {
        Ok(_) => return Ok(id),
        Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
        Err(e) => {
          return Err(e)
            .with_context(|| format!("cannot create {}", path.display()));
        }
      }
    }
    anyhow::bail!("too many conversations started at {base}")
  }

  /// Writes the conversation and makes it the latest one. Assigns an id on
  /// the first save. Returns the file written.
  pub fn save(&self, conv: &mut Conversation) -> Result<PathBuf> {
    let dir = self.conversations();
    fs::create_dir_all(&dir)
      .with_context(|| format!("cannot create {}", dir.display()))?;
    conv.updated = Local::now();
    let id = match &conv.id {
      Some(id) => id.clone(),
      None => {
        let id = self.reserve_id(&conv.created)?;
        conv.id = Some(id.clone());
        id
      }
    };
    let json = serde_json::to_string_pretty(conv)?;
    let path = dir.join(format!("{id}.json"));
    write_atomic(&path, &json)?;
    write_atomic(&self.last_path(), &json)?;
    Ok(path)
  }

  /// The model of the latest conversation, if it was with `provider`.
  pub fn last_model(&self, provider: &str) -> Option<String> {
    let conv = self.load_last().ok()??;
    (conv.provider == provider).then_some(conv.model)
  }

  /// The most recently saved conversation: `last.json`, or if that is
  /// missing or unreadable, the newest file in `conversations/`.
  pub fn load_last(&self) -> Result<Option<Conversation>> {
    if let Ok(text) = fs::read_to_string(self.last_path())
      && let Ok(conv) = serde_json::from_str(&text)
    {
      return Ok(Some(conv));
    }
    let entries = match fs::read_dir(self.conversations()) {
      Ok(entries) => entries,
      Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
      Err(e) => return Err(e).context("cannot read saved conversations"),
    };
    let mut files: Vec<PathBuf> = entries
      .filter_map(|e| e.ok().map(|e| e.path()))
      .filter(|p| p.extension().is_some_and(|x| x == "json"))
      .collect();
    // Names are timestamps, so the newest sorts last.
    files.sort();
    for path in files.iter().rev() {
      let parsed = fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok());
      if let Some(conv) = parsed {
        return Ok(Some(conv));
      }
    }
    Ok(None)
  }
}

/// The model of the latest saved conversation, if it was with `provider`.
pub fn last_model(provider: &str) -> Option<String> {
  Store::open()?.last_model(provider)
}

/// Writes via a temporary file and a rename, so a crash never leaves a
/// half-written conversation behind.
fn write_atomic(path: &Path, text: &str) -> Result<()> {
  let tmp = path.with_extension("json.tmp");
  fs::write(&tmp, text)
    .with_context(|| format!("cannot write {}", tmp.display()))?;
  fs::rename(&tmp, path)
    .with_context(|| format!("cannot write {}", path.display()))
}

#[cfg(test)]
mod tests {
  use super::*;
  use std::sync::atomic::{AtomicUsize, Ordering};

  /// A fresh, empty directory under the system temp dir.
  struct TempDir(PathBuf);

  impl TempDir {
    fn new() -> TempDir {
      static N: AtomicUsize = AtomicUsize::new(0);
      let dir = std::env::temp_dir().join(format!(
        "chook-test-{}-{}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
      ));
      let _ = fs::remove_dir_all(&dir);
      fs::create_dir_all(&dir).unwrap();
      TempDir(dir)
    }
  }

  impl Drop for TempDir {
    fn drop(&mut self) {
      let _ = fs::remove_dir_all(&self.0);
    }
  }

  fn sample(model: &str) -> Conversation {
    let mut conv = Conversation::new("acme", model, Some("be brief".into()));
    conv.messages.push(Entry::user("hi"));
    conv.messages.push(Entry::assistant("hello", model, false));
    conv
  }

  #[test]
  fn save_and_load_round_trip() {
    let tmp = TempDir::new();
    let store = Store::new(&tmp.0);
    let mut conv = sample("gemini");
    let path = store.save(&mut conv).unwrap();
    assert!(path.starts_with(tmp.0.join("conversations")));
    assert!(conv.id.is_some());
    let back = store.load_last().unwrap().unwrap();
    assert_eq!(back, conv);
    let file: Conversation =
      serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(file, conv);
  }

  #[test]
  fn empty_store_has_no_last() {
    let tmp = TempDir::new();
    assert!(Store::new(&tmp.0).load_last().unwrap().is_none());
  }

  #[test]
  fn last_is_the_most_recently_saved() {
    let tmp = TempDir::new();
    let store = Store::new(&tmp.0);
    let mut a = sample("a");
    let mut b = sample("b");
    store.save(&mut a).unwrap();
    store.save(&mut b).unwrap();
    assert_eq!(store.load_last().unwrap().unwrap().model, "b");
    // Saving `a` again (a continued conversation) makes it the latest,
    // and keeps its file.
    let id = a.id.clone();
    a.messages.push(Entry::user("more"));
    store.save(&mut a).unwrap();
    assert_eq!(a.id, id);
    let last = store.load_last().unwrap().unwrap();
    assert_eq!(last.model, "a");
    assert_eq!(last.messages.len(), 3);
  }

  #[test]
  fn last_model_only_for_the_same_provider() {
    let tmp = TempDir::new();
    let store = Store::new(&tmp.0);
    assert_eq!(store.last_model("acme"), None);
    store.save(&mut sample("mistral-small")).unwrap();
    assert_eq!(store.last_model("acme").as_deref(), Some("mistral-small"));
    assert_eq!(store.last_model("openai"), None);
  }

  #[test]
  fn same_second_gets_distinct_files() {
    let tmp = TempDir::new();
    let store = Store::new(&tmp.0);
    let mut a = sample("a");
    let mut b = sample("b");
    b.created = a.created;
    store.save(&mut a).unwrap();
    store.save(&mut b).unwrap();
    assert_ne!(a.id, b.id);
    let count = fs::read_dir(tmp.0.join("conversations")).unwrap().count();
    assert_eq!(count, 2);
  }

  #[test]
  fn falls_back_to_newest_file_without_last_json() {
    let tmp = TempDir::new();
    let store = Store::new(&tmp.0);
    let mut old = sample("old");
    old.created -= chrono::Duration::hours(1);
    let mut new = sample("new");
    store.save(&mut new).unwrap();
    store.save(&mut old).unwrap();
    fs::remove_file(tmp.0.join("last.json")).unwrap();
    assert_eq!(store.load_last().unwrap().unwrap().model, "new");
  }

  #[test]
  fn stopped_answer_is_marked_for_the_model() {
    let entry = Entry::assistant("half an ans", "m", true);
    assert_eq!(
      entry.to_message().content,
      format!("half an ans\n\n{STOPPED_MARK}")
    );
    let mut conv = sample("m");
    conv.messages.push(entry);
    let req = conv.request();
    assert_eq!(req[0], Message::new("system", "be brief"));
    assert_eq!(req.len(), 4);
    assert!(conv.to_markdown().contains(&format!("*{STOPPED_MARK}*")));
  }

  #[test]
  fn markdown_names_who_said_what() {
    let md = sample("gemini").to_markdown();
    assert!(md.starts_with("# Conversation with gemini\n"));
    assert!(md.contains("- System prompt: be brief\n"));
    assert!(md.contains("\n## You\n\nhi\n"));
    assert!(md.contains("\n## gemini\n\nhello\n"));
  }
}
