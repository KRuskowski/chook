//! Input history: what was sent, for Up/Down and Ctrl+R in the terminal
//! chat's input box and in the desktop app's composer, which share the
//! file (`history.txt` in chook's data folder): what is sent in one comes
//! back with Up in the other.
//!
//! The file is the one the earlier line editor (rustyline) wrote, in the
//! same format, so history carries over: a first line `#V2`, then one entry
//! per line with line breaks written as `\n` and backslashes as `\\`.

use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::PathBuf;

const HEADER: &str = "#V2";
/// Entries kept; older ones are dropped when the file is loaded.
const MAX: usize = 5000;

#[derive(Debug, Default)]
pub struct History {
  entries: Vec<String>,
  path: Option<PathBuf>,
  /// While browsing with Up/Down: the entry shown, and the text that was
  /// in the box before browsing started.
  pos: Option<usize>,
  draft: String,
}

impl History {
  /// The history in `path`; empty when there is no file yet.
  pub fn load(path: Option<PathBuf>) -> History {
    let entries = path
      .as_ref()
      .and_then(|p| std::fs::read_to_string(p).ok())
      .map(|text| parse(&text))
      .unwrap_or_default();
    let mut h = History {
      entries,
      path,
      ..History::default()
    };
    let len = h.entries.len();
    if len > MAX {
      h.entries.drain(..len - MAX);
      // Rewrite the file now and then so it does not grow forever.
      if len > MAX + 1000
        && let Some(p) = &h.path
      {
        let _ = std::fs::write(p, format_file(&h.entries));
      }
    }
    h
  }

  /// A history of `entries` without a file.
  pub fn from(entries: &[&str]) -> History {
    History {
      entries: entries.iter().map(|e| e.to_string()).collect(),
      ..History::default()
    }
  }

  pub fn entries(&self) -> &[String] {
    &self.entries
  }

  /// Adds what the user sent and appends it to the file. Blank entries,
  /// entries starting with a space (a way to send something that is not
  /// kept) and repeats of the last one are not kept.
  pub fn add(&mut self, entry: &str) -> io::Result<()> {
    self.pos = None;
    if entry.trim().is_empty()
      || entry.starts_with(' ')
      || self.entries.last().is_some_and(|l| l == entry)
    {
      return Ok(());
    }
    self.entries.push(entry.to_string());
    let Some(path) = &self.path else {
      return Ok(());
    };
    if let Some(dir) = path.parent() {
      std::fs::create_dir_all(dir)?;
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    let mut text = String::new();
    if file.metadata()?.len() == 0 {
      text.push_str(HEADER);
      text.push('\n');
    }
    text.push_str(&escape(entry));
    text.push('\n');
    file.write_all(text.as_bytes())
  }

  /// The entry before the one shown (Up). `current` is the box's text,
  /// kept to come back to.
  pub fn prev(&mut self, current: &str) -> Option<&str> {
    let pos = match self.pos {
      None if self.entries.is_empty() => return None,
      None => {
        self.draft = current.to_string();
        self.entries.len() - 1
      }
      Some(0) => return None,
      Some(p) => p - 1,
    };
    self.pos = Some(pos);
    Some(&self.entries[pos])
  }

  /// The entry after the one shown (Down); after the newest, the text that
  /// was in the box before browsing. The pair of [`History::prev`], not
  /// an iterator: it moves a cursor that the box's edits reset.
  #[allow(clippy::should_implement_trait)]
  pub fn next(&mut self) -> Option<String> {
    let pos = self.pos?;
    if pos + 1 < self.entries.len() {
      self.pos = Some(pos + 1);
      Some(self.entries[pos + 1].clone())
    } else {
      self.pos = None;
      Some(std::mem::take(&mut self.draft))
    }
  }

  /// Whether Up/Down are going through the entries.
  pub fn browsing(&self) -> bool {
    self.pos.is_some()
  }

  /// Stops browsing (the user edited the text).
  pub fn reset(&mut self) {
    self.pos = None;
  }

  /// The newest entry older than `before` (all entries when None) that
  /// contains `query`.
  pub fn search(&self, query: &str, before: Option<usize>) -> Option<usize> {
    let end = before.unwrap_or(self.entries.len()).min(self.entries.len());
    self.entries[..end].iter().rposition(|e| e.contains(query))
  }
}

fn escape(entry: &str) -> String {
  entry.replace('\\', "\\\\").replace('\n', "\\n")
}

fn unescape(line: &str) -> String {
  let mut out = String::new();
  let mut chars = line.chars();
  while let Some(c) = chars.next() {
    if c != '\\' {
      out.push(c);
      continue;
    }
    match chars.next() {
      Some('n') => out.push('\n'),
      Some('\\') => out.push('\\'),
      Some(other) => {
        out.push('\\');
        out.push(other);
      }
      None => out.push('\\'),
    }
  }
  out
}

fn parse(text: &str) -> Vec<String> {
  let mut lines = text.lines();
  let mut entries = Vec::new();
  let v2 = match lines.next() {
    Some(HEADER) => true,
    Some(first) => {
      entries.push(first.to_string());
      false
    }
    None => return entries,
  };
  for line in lines.filter(|l| !l.is_empty()) {
    entries.push(if v2 { unescape(line) } else { line.to_string() });
  }
  entries
}

fn format_file(entries: &[String]) -> String {
  let mut text = format!("{HEADER}\n");
  for e in entries {
    text.push_str(&escape(e));
    text.push('\n');
  }
  text
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn reads_and_writes_the_rustyline_format() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("history.txt");
    std::fs::write(&path, "#V2\nfirst\nmulti\\nline \\\\ slash\n").unwrap();
    let mut h = History::load(Some(path.clone()));
    assert_eq!(h.entries(), ["first", "multi\nline \\ slash"]);
    h.add("new\none").unwrap();
    h.add("new\none").unwrap();
    h.add(" secret").unwrap();
    h.add("   ").unwrap();
    let text = std::fs::read_to_string(&path).unwrap();
    assert_eq!(text, "#V2\nfirst\nmulti\\nline \\\\ slash\nnew\\none\n");
    assert_eq!(History::load(Some(path)).entries().len(), 3);
  }

  #[test]
  fn a_new_file_gets_the_header() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("sub/history.txt");
    let mut h = History::load(Some(path.clone()));
    h.add("hello").unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "#V2\nhello\n");
    // Files from before the format version are read line by line.
    assert_eq!(parse("old\nlines\n"), ["old", "lines"]);
  }

  #[test]
  fn browsing_comes_back_to_the_draft() {
    let mut h = History::from(&["one", "two"]);
    assert_eq!(h.prev("draft"), Some("two"));
    assert_eq!(h.prev("ignored"), Some("one"));
    assert_eq!(h.prev("ignored"), None);
    assert_eq!(h.next().as_deref(), Some("two"));
    assert_eq!(h.next().as_deref(), Some("draft"));
    assert_eq!(h.next(), None);
    assert_eq!(History::default().prev("x"), None);
  }

  #[test]
  fn search_finds_newest_first() {
    let h = History::from(&["cargo test", "ls", "cargo build"]);
    assert_eq!(h.search("cargo", None), Some(2));
    assert_eq!(h.search("cargo", Some(2)), Some(0));
    assert_eq!(h.search("cargo", Some(0)), None);
    assert_eq!(h.search("nope", None), None);
  }
}
