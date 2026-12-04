//! The conversation pane's own scrollback: a view of the emulated
//! terminal that can be scrolled back while the chat's footer (the input
//! box, the status line, the helper panel) stays where it is, searched,
//! and selected with the mouse.
//!
//! The chat scrolls its output in the rows above its footer (the scroll
//! region); everything that left those rows is in the emulator's
//! history. Lines are addressed by an absolute number that does not
//! change while more output comes: the first line ever written is 0.

use super::grid::{Cell, Grid, REVERSE, Rect, Style, UNDERLINE};
use super::vt::Term;

/// A position in the conversation: absolute line and column.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Pos {
  pub line: u64,
  pub col: usize,
}

/// What the mouse selected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Selection {
  pub anchor: Pos,
  pub head: Pos,
}

impl Selection {
  /// Start and end, in order (the end is included).
  pub fn range(&self) -> (Pos, Pos) {
    if self.anchor <= self.head {
      (self.anchor, self.head)
    } else {
      (self.head, self.anchor)
    }
  }

  fn contains(&self, line: u64, col: usize) -> bool {
    let (a, b) = self.range();
    let p = Pos { line, col };
    a <= p && p <= b
  }
}

/// A match of the search.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hit {
  pub line: u64,
  pub start: usize,
  pub end: usize,
}

/// The search in scroll mode.
#[derive(Debug, Clone, Default)]
pub struct Search {
  pub query: String,
  /// Still typing the query.
  pub editing: bool,
  pub hits: Vec<Hit>,
  /// The hit shown, an index into `hits`.
  pub current: Option<usize>,
}

/// The view of the conversation.
#[derive(Debug, Default)]
pub struct Viewer {
  /// Lines scrolled back from the end; 0 follows the output.
  pub offset: usize,
  /// The scrollback count when last looked at, to keep a scrolled-back
  /// view still while output comes.
  pushed: u64,
  alt: bool,
  /// Output came while scrolled back.
  pub unseen: bool,
  pub selection: Option<Selection>,
  pub search: Option<Search>,
}

/// The rows of the screen that scroll (the conversation), the rest being
/// the footer.
pub fn split(term: &Term) -> usize {
  let (top, bottom) = term.region();
  let (_, rows) = term.size();
  if top == 0 { bottom + 1 } else { rows }
}

impl Viewer {
  /// Catches up with the terminal: a scrolled-back view stays on the
  /// same lines while new ones arrive.
  pub fn sync(&mut self, term: &Term) {
    let pushed = term.pushed();
    if term.alt_screen() != self.alt {
      self.alt = term.alt_screen();
      self.offset = 0;
      self.unseen = false;
      self.selection = None;
      self.search = None;
      self.pushed = pushed;
      return;
    }
    if pushed > self.pushed && self.offset > 0 {
      self.offset += (pushed - self.pushed) as usize;
      self.unseen = true;
    }
    self.pushed = pushed;
    self.offset = self.offset.min(term.history_len());
    if self.offset == 0 {
      self.unseen = false;
    }
  }

  /// Lines were put into the scrollback above what the view shows (the
  /// earlier part of a continued conversation): the view stays on the
  /// same lines, which are as far from the end as before. A new search
  /// or selection is up to the caller.
  pub fn grew(&mut self, term: &Term) {
    self.pushed = term.pushed();
    self.offset = self.offset.min(term.history_len());
  }

  pub fn following(&self) -> bool {
    self.offset == 0
  }

  /// Scrolls by `n` lines, back (positive) or forward.
  pub fn scroll(&mut self, term: &Term, n: isize) {
    let max = term.history_len() as isize;
    self.offset = (self.offset as isize + n).clamp(0, max) as usize;
    if self.offset == 0 {
      self.unseen = false;
    }
  }

  pub fn jump_top(&mut self, term: &Term) {
    self.offset = term.history_len();
  }

  pub fn jump_end(&mut self) {
    self.offset = 0;
    self.unseen = false;
  }

  /// The absolute number of the oldest line kept.
  fn first_line(term: &Term) -> u64 {
    term.pushed() - term.history_len() as u64
  }

  /// The line at absolute number `line`, if it is still kept.
  pub fn line(term: &Term, line: u64) -> Option<&[Cell]> {
    let first = Self::first_line(term);
    if line < first {
      return None;
    }
    let i = (line - first) as usize;
    let h = term.history_len();
    if i < h {
      Some(term.history_line(i))
    } else if i - h < split(term) {
      Some(term.line(i - h))
    } else {
      None
    }
  }

  /// The absolute line on row `y` of the conversation.
  pub fn line_at_row(&self, term: &Term, y: usize) -> u64 {
    term.pushed() + y as u64 - self.offset as u64
  }

  /// All lines of the conversation, oldest first.
  fn lines(term: &Term) -> std::ops::Range<u64> {
    let first = Self::first_line(term);
    first..term.pushed() + split(term) as u64
  }

  /// Draws the screen into `area` of `grid`: the conversation rows from
  /// the scrolled-back view, the footer rows as they are.
  pub fn draw(&self, term: &Term, grid: &mut Grid, area: Rect, accent: Style) {
    let (cols, rows) = term.size();
    let conv = split(term);
    for y in 0..rows.min(area.h) {
      let (line, abs) = if y < conv {
        let abs = self.line_at_row(term, y);
        (Self::line(term, abs), Some(abs))
      } else {
        (Some(term.line(y)), None)
      };
      let Some(line) = line else { continue };
      let mut x = 0;
      while x < cols.min(area.w) {
        let Some(&cell) = line.get(x) else { break };
        let mut cell = cell;
        if let Some(abs) = abs {
          if self.selection.is_some_and(|s| s.contains(abs, x)) {
            cell.style.flags ^= REVERSE;
          } else if let Some(hit) = self.hit_at(abs, x) {
            cell.style = if hit { accent.with(REVERSE) } else { accent };
            cell.style.flags |= UNDERLINE;
          }
        }
        if cell.width == 2 && x + 1 >= area.w {
          cell = Cell::BLANK;
        }
        grid.set(area.x + x, area.y + y, cell);
        x += usize::from(cell.width.max(1));
      }
    }
  }

  /// Whether (`line`, `col`) is in a search hit: Some(true) for the
  /// current one.
  fn hit_at(&self, line: u64, col: usize) -> Option<bool> {
    let s = self.search.as_ref()?;
    if s.query.is_empty() {
      return None;
    }
    s.hits.iter().enumerate().find_map(|(i, h)| {
      (h.line == line && col >= h.start && col < h.end)
        .then_some(s.current == Some(i))
    })
  }

  /// The selected text, lines joined with newlines and trailing blanks
  /// cut.
  pub fn selected_text(&self, term: &Term) -> Option<String> {
    let sel = self.selection?;
    let (a, b) = sel.range();
    let mut out = Vec::new();
    for line in a.line..=b.line {
      let Some(cells) = Self::line(term, line) else {
        continue;
      };
      let from = if line == a.line { a.col } else { 0 };
      let to = if line == b.line {
        (b.col + 1).min(cells.len())
      } else {
        cells.len()
      };
      let text: String = cells
        .get(from.min(cells.len())..to.max(from).min(cells.len()))
        .unwrap_or(&[])
        .iter()
        .filter(|c| !c.is_continuation())
        .map(|c| c.ch)
        .collect();
      out.push(text.trim_end().to_string());
    }
    let text = out.join("\n");
    (!text.trim().is_empty()).then_some(text)
  }

  /// Selects the word at (`line`, `col`): a double click.
  pub fn select_word(&mut self, term: &Term, line: u64, col: usize) {
    let Some(cells) = Self::line(term, line) else {
      return;
    };
    let word = |c: &Cell| {
      c.is_continuation()
        || c.ch.is_alphanumeric()
        || "_-./~:@#%+=".contains(c.ch)
    };
    if !cells.get(col).is_some_and(word) {
      return;
    }
    let mut start = col;
    while start > 0 && word(&cells[start - 1]) {
      start -= 1;
    }
    let mut end = col;
    while end + 1 < cells.len() && word(&cells[end + 1]) {
      end += 1;
    }
    self.selection = Some(Selection {
      anchor: Pos { line, col: start },
      head: Pos { line, col: end },
    });
  }

  /// Finds `query` (ignoring case) in the whole conversation and shows
  /// the hit nearest above the view's bottom.
  pub fn find(&mut self, term: &Term, query: &str) {
    let needle: Vec<char> = query.to_lowercase().chars().collect();
    let mut hits = Vec::new();
    if !needle.is_empty() {
      for line in Self::lines(term) {
        let Some(cells) = Self::line(term, line) else {
          continue;
        };
        // The columns of each character, to report hits in columns.
        let mut chars = Vec::new();
        let mut cols = Vec::new();
        for (i, c) in cells.iter().enumerate() {
          if c.is_continuation() {
            continue;
          }
          for l in c.ch.to_lowercase() {
            chars.push(l);
            cols.push(i);
          }
        }
        let mut i = 0;
        while i + needle.len() <= chars.len() {
          if chars[i..i + needle.len()] == needle[..] {
            let last = cols[i + needle.len() - 1];
            let end = last + usize::from(cells[last].width.max(1));
            hits.push(Hit {
              line,
              start: cols[i],
              end,
            });
            i += needle.len();
          } else {
            i += 1;
          }
        }
      }
    }
    let bottom = self.line_at_row(term, split(term).saturating_sub(1));
    let current = hits.iter().rposition(|h| h.line <= bottom);
    let current = current.or(if hits.is_empty() { None } else { Some(0) });
    let search = self.search.get_or_insert_with(Search::default);
    search.query = query.to_string();
    search.hits = hits;
    search.current = current;
    self.show_current(term);
  }

  /// The next hit (towards older lines with `back`).
  pub fn next_hit(&mut self, term: &Term, back: bool) {
    let Some(s) = &mut self.search else { return };
    if s.hits.is_empty() {
      return;
    }
    let n = s.hits.len();
    s.current = Some(match s.current {
      None => 0,
      Some(i) if back => (i + n - 1) % n,
      Some(i) => (i + 1) % n,
    });
    self.show_current(term);
  }

  /// Scrolls so that the current hit is on screen, a third from the top
  /// when it was not.
  fn show_current(&mut self, term: &Term) {
    let Some(hit) = self
      .search
      .as_ref()
      .and_then(|s| s.current.map(|i| s.hits[i]))
    else {
      return;
    };
    let rows = split(term);
    let top = self.line_at_row(term, 0);
    let bottom = top + rows as u64;
    if hit.line >= top && hit.line < bottom {
      return;
    }
    // Row of the hit after scrolling: a third down.
    let want = (rows / 3) as u64;
    let end = term.pushed();
    let offset = (end + want).saturating_sub(hit.line);
    self.offset = (offset as usize).min(term.history_len());
  }

  /// "3/12" for the status of the search.
  pub fn search_status(&self) -> Option<String> {
    let s = self.search.as_ref()?;
    if s.query.is_empty() {
      return None;
    }
    Some(match s.current {
      Some(i) => format!("{}/{}", i + 1, s.hits.len()),
      None => "no match".to_string(),
    })
  }
}

/// `text` for the clipboard, in an OSC 52 sequence the terminal copies
/// (also over ssh and inside tmux with `set-clipboard on`).
pub fn osc52(text: &str) -> String {
  format!("\x1b]52;c;{}\x07", base64(text.as_bytes()))
}

fn base64(bytes: &[u8]) -> String {
  const ABC: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
  let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
  for chunk in bytes.chunks(3) {
    let b = [
      chunk[0],
      chunk.get(1).copied().unwrap_or(0),
      chunk.get(2).copied().unwrap_or(0),
    ];
    let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
    for i in 0..4 {
      if i <= chunk.len() {
        out.push(ABC[((n >> (18 - 6 * i)) & 63) as usize] as char);
      } else {
        out.push('=');
      }
    }
  }
  out
}

#[cfg(test)]
mod tests {
  use super::*;

  /// A chat-like screen: `rows` high, the last two rows a footer, and
  /// `n` numbered lines of output.
  fn chat(n: usize) -> Term {
    let mut t = Term::new(20, 6);
    t.feed(b"\x1b[1;4r\x1b[5;1H[box]\x1b[6;1H[status]\x1b[1;1H");
    for i in 0..n {
      if i > 0 {
        t.feed(b"\r\n");
      }
      t.feed(format!("line {i}").as_bytes());
    }
    t
  }

  fn shown(v: &Viewer, t: &Term) -> String {
    let mut g = Grid::new(20, 6);
    v.draw(t, &mut g, Rect::new(0, 0, 20, 6), Style::PLAIN);
    g.plain()
  }

  #[test]
  fn scrolling_back_keeps_the_footer() {
    let t = chat(10);
    let mut v = Viewer::default();
    v.sync(&t);
    assert_eq!(
      shown(&v, &t),
      "line 6\nline 7\nline 8\nline 9\n[box]\n[status]\n"
    );
    v.scroll(&t, 3);
    assert_eq!(
      shown(&v, &t),
      "line 3\nline 4\nline 5\nline 6\n[box]\n[status]\n"
    );
    v.scroll(&t, 100);
    assert_eq!(v.offset, 6);
    assert!(shown(&v, &t).starts_with("line 0\n"));
    v.jump_end();
    assert!(v.following());
  }

  #[test]
  fn a_scrolled_back_view_stays_put_while_output_comes() {
    let mut t = chat(10);
    let mut v = Viewer::default();
    v.sync(&t);
    v.scroll(&t, 2);
    let before = shown(&v, &t);
    t.feed(b"\r\nline 10\r\nline 11");
    v.sync(&t);
    assert_eq!(shown(&v, &t), before);
    assert!(v.unseen, "the new output pill");
    v.jump_end();
    v.sync(&t);
    assert!(!v.unseen);
    assert!(shown(&v, &t).starts_with("line 8\n"));
  }

  #[test]
  fn search_finds_and_scrolls_to_hits() {
    let t = chat(30);
    let mut v = Viewer::default();
    v.sync(&t);
    v.find(&t, "LINE 1");
    let s = v.search.as_ref().unwrap();
    // line 1, line 10 ... line 19.
    assert_eq!(s.hits.len(), 11);
    assert_eq!(v.search_status().as_deref(), Some("11/11"));
    // The last hit (line 19) is shown a third from the top.
    let screen = shown(&v, &t);
    assert!(screen.contains("line 19"), "{screen}");
    v.next_hit(&t, true);
    assert_eq!(v.search_status().as_deref(), Some("10/11"));
    v.next_hit(&t, false);
    v.next_hit(&t, false);
    assert_eq!(v.search_status().as_deref(), Some("1/11"));
    assert!(shown(&v, &t).contains("line 1\n"));
    v.find(&t, "nothing like it");
    assert_eq!(v.search_status().as_deref(), Some("no match"));
  }

  #[test]
  fn selection_copies_text_across_lines_and_words() {
    let t = chat(10);
    let mut v = Viewer::default();
    v.sync(&t);
    let top = v.line_at_row(&t, 0);
    v.selection = Some(Selection {
      anchor: Pos {
        line: top + 1,
        col: 2,
      },
      head: Pos { line: top, col: 5 },
    });
    assert_eq!(v.selected_text(&t).as_deref(), Some("6\nlin"));
    v.select_word(&t, top + 2, 1);
    assert_eq!(v.selected_text(&t).as_deref(), Some("line"));
    // The selection is drawn reversed.
    let mut g = Grid::new(20, 6);
    v.draw(&t, &mut g, Rect::new(0, 0, 20, 6), Style::PLAIN);
    assert_ne!(g.get(0, 2).unwrap().style.flags & REVERSE, 0);
    assert_eq!(g.get(5, 2).unwrap().style.flags & REVERSE, 0);
  }

  #[test]
  fn osc52_carries_base64() {
    assert_eq!(osc52("hi"), "\x1b]52;c;aGk=\x07");
    assert_eq!(base64(b"chook"), "Y2hvb2s=");
    assert_eq!(base64(b"abc"), "YWJj");
    assert_eq!(base64(b""), "");
  }
}
