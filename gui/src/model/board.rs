//! The team board as the app keeps it: every entry of the session's
//! board (from `board/list` and `board_posted`), which ones arrived
//! while you were not looking (unread), and the board view's state:
//! its filters, its search, the entry on show.
//!
//! The view lists the entries newest first. Filters and the search
//! work on the entries the app has, so they answer at once and keep
//! working while helpers post.

use std::collections::BTreeSet;

use chook_protocol::{BoardEntry, BoardKind, method};
use serde_json::json;

use super::{Dialog, Model, Pending};

/// Which entries the board view lists.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BoardFilter {
  pub kind: Option<BoardKind>,
  /// One author: `orchestrator` or a helper's name.
  pub author: Option<String>,
  /// Only the helpers' entries (not the orchestrator's).
  pub helpers: bool,
  /// Only entries not read yet.
  pub unread: bool,
  /// Only entries kept as project notes.
  pub kept: bool,
}

impl BoardFilter {
  /// Whether `e` passes.
  pub fn passes(&self, e: &BoardEntry, unread: bool) -> bool {
    self.kind.is_none_or(|k| k == e.kind)
      && self.author.as_ref().is_none_or(|a| *a == e.author)
      && (!self.helpers || e.author != ORCHESTRATOR)
      && (!self.unread || unread)
      && (!self.kept || e.promoted.is_some())
  }

  /// Whether any filter is in effect.
  pub fn narrows(&self) -> bool {
    *self != BoardFilter::default()
  }
}

/// The author name of the session's own model.
pub const ORCHESTRATOR: &str = "orchestrator";

/// The session's team board, kept up to date by `board_posted`.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct BoardView {
  /// Oldest first.
  pub entries: Vec<BoardEntry>,
  /// Why the session has no board, if it has none.
  pub unavailable: Option<String>,
  /// Entries posted while the window ran that were not shown yet.
  pub unread: BTreeSet<u64>,
  pub filter: BoardFilter,
  /// The words searched for (all of them must occur).
  pub query: String,
  /// The entry on show in the view's pane (and the list's cursor).
  pub shown: Option<u64>,
  /// A row the list should scroll into view (an index of [`rows`]).
  ///
  /// [`rows`]: BoardView::rows
  pub scroll_to: Option<usize>,
  /// The list starts at its top again (another filter or search).
  pub scroll_top: bool,
  /// Rows that came in above the ones on show since the last frame: the
  /// list moves down by as many, so what you read stays put.
  pub added_above: usize,
  /// Entries that came in since the last frame (they light up).
  pub arrived: Vec<u64>,
}

impl BoardView {
  /// Adds or replaces an entry; one `posted` while the window runs
  /// counts as unread.
  pub(super) fn add(&mut self, entry: BoardEntry, posted: bool) {
    match self.entries.iter_mut().find(|e| e.id == entry.id) {
      Some(e) => *e = entry,
      None => {
        let id = entry.id;
        let newest = self.entries.last().is_none_or(|e| e.id < id);
        if posted {
          self.unread.insert(id);
          self.arrived.push(id);
        }
        // Newest first: a new entry that is listed goes on top.
        if newest && self.listed(&entry) && self.shown.is_some() {
          self.added_above += 1;
        }
        self.entries.push(entry);
        if !newest {
          self.entries.sort_by_key(|e| e.id);
        }
      }
    }
  }

  pub fn is_unread(&self, id: u64) -> bool {
    self.unread.contains(&id)
  }

  /// Whether `e` passes the filters and the search.
  pub fn listed(&self, e: &BoardEntry) -> bool {
    self.filter.passes(e, self.is_unread(e.id)) && matches(e, &self.query)
  }

  /// The entries the view lists, newest first.
  pub fn rows(&self) -> Vec<&BoardEntry> {
    self
      .entries
      .iter()
      .rev()
      .filter(|e| self.listed(e))
      .collect()
  }

  pub fn entry(&self, id: u64) -> Option<&BoardEntry> {
    self.entries.iter().find(|e| e.id == id)
  }

  /// The authors on the board, the orchestrator first, then the
  /// helpers by name, each with how many entries.
  pub fn authors(&self) -> Vec<(String, usize)> {
    let mut out: Vec<(String, usize)> = Vec::new();
    for e in &self.entries {
      match out.iter_mut().find(|(a, _)| *a == e.author) {
        Some((_, n)) => *n += 1,
        None => out.push((e.author.clone(), 1)),
      }
    }
    out.sort_by(|a, b| {
      (a.0 != ORCHESTRATOR, a.0.as_str()).cmp(&(b.0 != ORCHESTRATOR, &b.0))
    });
    out
  }

  /// How many entries of kind `k`.
  pub fn count_kind(&self, k: BoardKind) -> usize {
    self.entries.iter().filter(|e| e.kind == k).count()
  }

  /// Other entries about the same files as `e` (a file, or a folder it
  /// is in), newest first.
  pub fn same_files(&self, e: &BoardEntry) -> Vec<&BoardEntry> {
    self
      .entries
      .iter()
      .rev()
      .filter(|o| o.id != e.id)
      .filter(|o| {
        o.paths
          .iter()
          .any(|a| e.paths.iter().any(|b| paths_meet(a, b)))
      })
      .collect()
  }
}

/// Whether two paths of the board name the same file, or one is a
/// folder of the other (`src/` and `src/lib.rs`).
pub fn paths_meet(a: &str, b: &str) -> bool {
  let a = a.trim_end_matches('/');
  let b = b.trim_end_matches('/');
  a == b
    || b.strip_prefix(a).is_some_and(|r| r.starts_with('/'))
    || a.strip_prefix(b).is_some_and(|r| r.starts_with('/'))
}

/// Whether every word of `query` occurs in the entry: its text, author,
/// kind, files or `#id` (case does not matter).
pub fn matches(e: &BoardEntry, query: &str) -> bool {
  let query = query.trim();
  if query.is_empty() {
    return true;
  }
  let words: Vec<String> =
    query.split_whitespace().map(str::to_lowercase).collect();
  let id = format!("#{}", e.id);
  let hay = |w: &str| {
    contains_ci(&e.text, w)
      || contains_ci(&e.author, w)
      || e.kind.name() == w
      || e.paths.iter().any(|p| contains_ci(p, w))
      || id == w
  };
  words.iter().all(|w| hay(w))
}

/// `hay` contains `needle` (already lower case), ignoring case.
fn contains_ci(hay: &str, needle: &str) -> bool {
  if hay.is_ascii() && needle.is_ascii() {
    let (h, n) = (hay.as_bytes(), needle.as_bytes());
    return n.is_empty()
      || h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n));
  }
  hay.to_lowercase().contains(needle)
}

/// The first line of an entry, as plain text: Markdown marks and runs
/// of spaces gone, at most 300 characters.
pub fn summary(text: &str) -> String {
  let first = text
    .lines()
    .map(str::trim)
    .find(|l| !l.is_empty())
    .unwrap_or("");
  let first = first.trim_start_matches(['#', '>', '-', '*', ' ']);
  let mut out = String::with_capacity(first.len());
  // A row shows far less than this; more only costs measuring.
  for ch in first.chars().take(300) {
    // Code and emphasis marks; `_` stays, it is part of names.
    if matches!(ch, '`' | '*') {
      continue;
    }
    if ch.is_whitespace() && out.ends_with(' ') {
      continue;
    }
    out.push(if ch.is_whitespace() { ' ' } else { ch });
  }
  out
}

impl Model {
  /// Whether the board view is open.
  pub fn board_open(&self) -> bool {
    matches!(self.dialog, Some(Dialog::Board))
  }

  /// Whether this session has a board to show: helpers can run, or
  /// something is on it.
  pub fn board_available(&self) -> bool {
    !self.board.entries.is_empty()
      || !self.helpers.is_empty()
      || self.server.as_ref().is_some_and(|s| s.capabilities.helpers)
  }

  /// Opens the board view, with the board read again. The entry on
  /// show stays (it is read now); else the newest one is on show.
  pub fn open_board(&mut self) {
    if !self.ready() {
      return;
    }
    self.dialog = Some(Dialog::Board);
    self.request(method::BOARD_LIST, json!({}), Pending::Board);
    let b = &mut self.board;
    b.added_above = 0;
    b.arrived.clear();
    let shown = b
      .shown
      .filter(|id| b.entry(*id).is_some_and(|e| b.listed(e)));
    let shown = shown.or_else(|| b.rows().first().map(|e| e.id));
    self.board_show(shown);
  }

  /// Shows entry `id` in the pane (none: the pane closes); it counts as
  /// read, and the list scrolls to it.
  pub fn board_show(&mut self, id: Option<u64>) {
    let b = &mut self.board;
    b.shown = id;
    if let Some(id) = id {
      b.unread.remove(&id);
      b.scroll_to = b.rows().iter().position(|e| e.id == id);
    }
  }

  /// Moves the cursor (and the entry on show) `by` rows; far beyond
  /// the ends stops at them.
  pub fn board_move(&mut self, by: i64) {
    let rows: Vec<u64> = self.board.rows().iter().map(|e| e.id).collect();
    if rows.is_empty() {
      return;
    }
    let at = self
      .board
      .shown
      .and_then(|id| rows.iter().position(|r| *r == id));
    let next = match at {
      None if by < 0 => rows.len() - 1,
      None => 0,
      Some(i) => (i as i64 + by).clamp(0, rows.len() as i64 - 1) as usize,
    };
    self.board_show(Some(rows[next]));
  }

  /// Changes the filters; the list starts at the top, and the entry on
  /// show stays only when it is still listed.
  pub fn board_filter(&mut self, f: impl FnOnce(&mut BoardFilter)) {
    f(&mut self.board.filter);
    self.board_relisted();
  }

  /// Searches for `query` among the entries.
  pub fn board_search(&mut self, query: &str) {
    if self.board.query == query {
      return;
    }
    self.board.query = query.to_string();
    self.board_relisted();
  }

  fn board_relisted(&mut self) {
    let b = &mut self.board;
    b.scroll_top = true;
    b.added_above = 0;
    let still = b
      .shown
      .and_then(|id| b.entry(id))
      .is_some_and(|e| b.listed(e));
    if !still {
      b.shown = None;
    }
  }

  /// Marks every entry read.
  pub fn board_read_all(&mut self) {
    self.board.unread.clear();
    if self.board.filter.unread {
      self.board_filter(|f| f.unread = false);
    }
  }

  /// Keeps board entry `id` (a decision or interface) as a project note.
  pub fn keep_board_entry(&mut self, id: u64) {
    if self.ready() {
      self.request(
        method::BOARD_PROMOTE,
        json!({"ids": [id]}),
        Pending::BoardPromoted,
      );
    }
  }

  /// Sends `text` about entry `id` to its author, a running helper
  /// (`helpers/send`). False when the author cannot take it.
  pub fn board_ask(&mut self, id: u64, text: &str) -> bool {
    let text = text.trim();
    let Some(e) = self.board.entry(id) else {
      return false;
    };
    let author = e.author.clone();
    let line = format!("About board entry #{id} ({}): {text}", e.kind.name());
    if text.is_empty() || !self.helper(&author).is_some_and(|h| h.active()) {
      return false;
    }
    let name = self.helper(&author).map(|h| h.name.clone()).unwrap();
    self.request(
      method::HELPERS_SEND,
      json!({"name": name, "text": line}),
      Pending::HelperSend(line),
    );
    true
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn e(id: u64, author: &str, kind: BoardKind, text: &str) -> BoardEntry {
    BoardEntry {
      id,
      author: author.into(),
      workspace: None,
      kind,
      text: text.into(),
      paths: vec![format!("src/f{id}.rs")],
      at: 0,
      promoted: None,
    }
  }

  #[test]
  fn filters_and_search_narrow_the_rows_newest_first() {
    let mut b = BoardView::default();
    b.add(e(1, "orchestrator", BoardKind::Decision, "Cents"), false);
    b.add(e(2, "api", BoardKind::Claim, "changing `price()`"), true);
    b.add(e(3, "web", BoardKind::Note, "Currency sign"), true);
    let ids =
      |b: &BoardView| -> Vec<u64> { b.rows().iter().map(|e| e.id).collect() };
    assert_eq!(ids(&b), [3, 2, 1]);
    b.filter.helpers = true;
    assert_eq!(ids(&b), [3, 2]);
    b.filter = BoardFilter {
      author: Some("api".into()),
      ..Default::default()
    };
    assert_eq!(ids(&b), [2]);
    b.filter = BoardFilter {
      unread: true,
      ..Default::default()
    };
    assert_eq!(ids(&b), [3, 2]);
    b.filter = Default::default();
    b.query = "PRICE".into();
    assert_eq!(ids(&b), [2]);
    b.query = "#3".into();
    assert_eq!(ids(&b), [3]);
    b.query = "claim src/f2".into();
    assert_eq!(ids(&b), [2]);
    b.query = "claim cents".into();
    assert!(ids(&b).is_empty());
  }

  #[test]
  fn a_summary_is_the_first_line_without_marks() {
    assert_eq!(
      summary("\n## `format_price()`  returns **cents**\nmore"),
      "format_price() returns cents"
    );
    assert_eq!(summary(""), "");
  }

  #[test]
  fn paths_meet_on_the_same_file_or_a_folder_of_it() {
    assert!(paths_meet("src/lib.rs", "src/lib.rs"));
    assert!(paths_meet("src/", "src/lib.rs"));
    assert!(paths_meet("src/lib.rs", "src"));
    assert!(!paths_meet("src/lib.rs", "src/lib.rs.bak"));
    assert!(!paths_meet("sr", "src/lib.rs"));
  }
}
