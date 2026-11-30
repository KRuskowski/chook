//! The text in the input box: editing, and its layout in rows.
//!
//! The text is one string with a cursor (a byte offset). Logical lines are
//! separated by `\n`; for display they are wrapped into rows between words.
//! Up and Down move between rows, keeping the column.

use std::ops::Range;

use unicode_width::UnicodeWidthChar;

#[derive(Debug, Clone, Default)]
pub struct TextBox {
  text: String,
  cursor: usize,
  /// Column that Up/Down aim for, kept while they repeat.
  goal: Option<usize>,
}

fn char_width(c: char) -> usize {
  c.width().unwrap_or(0)
}

fn str_width(s: &str) -> usize {
  s.chars().map(char_width).sum()
}

fn is_word(c: char) -> bool {
  c.is_alphanumeric() || c == '_'
}

impl TextBox {
  pub fn new(text: &str) -> TextBox {
    let mut b = TextBox::default();
    b.set(text);
    b
  }

  pub fn text(&self) -> &str {
    &self.text
  }

  pub fn cursor(&self) -> usize {
    self.cursor
  }

  pub fn is_empty(&self) -> bool {
    self.text.is_empty()
  }

  /// Replaces the text; the cursor goes to the end.
  pub fn set(&mut self, text: &str) {
    self.text = clean(text);
    self.cursor = self.text.len();
    self.goal = None;
  }

  /// Replaces `range` with `with`; the cursor goes after it.
  pub fn replace(&mut self, range: Range<usize>, with: &str) {
    let with = clean(with);
    self.text.replace_range(range.clone(), &with);
    self.cursor = range.start + with.len();
    self.goal = None;
  }

  pub fn insert(&mut self, text: &str) {
    self.replace(self.cursor..self.cursor, text);
  }

  fn before(&self) -> Option<char> {
    self.text[..self.cursor].chars().next_back()
  }

  fn after(&self) -> Option<char> {
    self.text[self.cursor..].chars().next()
  }

  pub fn backspace(&mut self) {
    if let Some(c) = self.before() {
      let start = self.cursor - c.len_utf8();
      self.replace(start..self.cursor, "");
    }
  }

  pub fn delete(&mut self) {
    if let Some(c) = self.after() {
      self.replace(self.cursor..self.cursor + c.len_utf8(), "");
    }
  }

  pub fn left(&mut self) {
    if let Some(c) = self.before() {
      self.cursor -= c.len_utf8();
    }
    self.goal = None;
  }

  pub fn right(&mut self) {
    if let Some(c) = self.after() {
      self.cursor += c.len_utf8();
    }
    self.goal = None;
  }

  fn line_start(&self) -> usize {
    self.text[..self.cursor].rfind('\n').map_or(0, |i| i + 1)
  }

  fn line_end(&self) -> usize {
    self.text[self.cursor..]
      .find('\n')
      .map_or(self.text.len(), |i| self.cursor + i)
  }

  /// Start of the logical line.
  pub fn home(&mut self) {
    self.cursor = self.line_start();
    self.goal = None;
  }

  /// End of the logical line.
  pub fn end(&mut self) {
    self.cursor = self.line_end();
    self.goal = None;
  }

  fn word_start(&self) -> usize {
    let before = &self.text[..self.cursor];
    let trimmed = before.trim_end_matches(|c: char| !is_word(c));
    trimmed
      .char_indices()
      .rev()
      .find(|&(_, c)| !is_word(c))
      .map_or(0, |(i, c)| i + c.len_utf8())
  }

  fn word_end(&self) -> usize {
    let after = &self.text[self.cursor..];
    let skip = after.len() - after.trim_start_matches(|c| !is_word(c)).len();
    let rest = &after[skip..];
    let word = rest.find(|c| !is_word(c)).unwrap_or(rest.len());
    self.cursor + skip + word
  }

  pub fn word_left(&mut self) {
    self.cursor = self.word_start();
    self.goal = None;
  }

  pub fn word_right(&mut self) {
    self.cursor = self.word_end();
    self.goal = None;
  }

  /// Ctrl+W, Alt+Backspace.
  pub fn delete_word_before(&mut self) {
    self.replace(self.word_start()..self.cursor, "");
  }

  /// Alt+D.
  pub fn delete_word_after(&mut self) {
    self.replace(self.cursor..self.word_end(), "");
  }

  /// Ctrl+U: to the start of the logical line, or the line break before
  /// it when the cursor is already there.
  pub fn kill_to_start(&mut self) {
    let start = self.line_start();
    if start == self.cursor {
      self.backspace();
    } else {
      self.replace(start..self.cursor, "");
    }
  }

  /// Ctrl+K: to the end of the logical line, or the line break after it.
  pub fn kill_to_end(&mut self) {
    let end = self.line_end();
    if end == self.cursor {
      self.delete();
    } else {
      self.replace(self.cursor..end, "");
    }
  }

  /// The text broken into rows at most `width` columns wide (a space at a
  /// break may hang one column over), as byte ranges.
  pub fn rows(&self, width: usize) -> Vec<Range<usize>> {
    let width = width.max(2);
    let mut rows = Vec::new();
    let mut base = 0;
    for line in self.text.split('\n') {
      let mut start = 0;
      let mut col = 0;
      // Where the word after the last space starts.
      let mut brk: Option<usize> = None;
      for (i, c) in line.char_indices() {
        let w = char_width(c);
        if c == ' ' {
          if col > width && i > start {
            rows.push(base + start..base + i);
            start = i;
            col = 0;
          }
          col += w;
          brk = Some(i + 1);
          continue;
        }
        if col + w > width && i > start {
          match brk.filter(|&b| b > start && b <= i) {
            Some(b) => {
              rows.push(base + start..base + b);
              start = b;
              col = str_width(&line[b..i]);
            }
            None => {
              rows.push(base + start..base + i);
              start = i;
              col = 0;
            }
          }
          brk = None;
        }
        col += w;
      }
      rows.push(base + start..base + line.len());
      base += line.len() + 1;
    }
    rows
  }

  /// Row and column of the cursor in [`rows`](Self::rows).
  pub fn cursor_pos(&self, width: usize) -> (usize, usize) {
    let rows = self.rows(width);
    let row = rows
      .iter()
      .rposition(|r| r.start <= self.cursor)
      .unwrap_or(0);
    let col = str_width(&self.text[rows[row].start..self.cursor]);
    (row, col.min(width.max(2)))
  }

  /// Puts the cursor at `col` of row `row` (of [`rows`](Self::rows) at
  /// `width`), as near as the text there allows: a click into the box.
  pub fn click(&mut self, width: usize, row: usize, col: usize) {
    let rows = self.rows(width);
    let Some(r) = rows.get(row.min(rows.len().saturating_sub(1))) else {
      return;
    };
    let soft = rows.get(row + 1).is_some_and(|n| n.start == r.end);
    let mut pos = r.start;
    let mut used = 0;
    for (i, c) in self.text[r.clone()].char_indices() {
      let w = char_width(c);
      if used + w > col || (soft && r.start + i + c.len_utf8() == r.end) {
        break;
      }
      used += w;
      pos = r.start + i + c.len_utf8();
    }
    self.cursor = pos;
    self.goal = None;
  }

  /// Moves one row up; false when already on the first.
  pub fn up(&mut self, width: usize) -> bool {
    self.vertical(width, -1)
  }

  /// Moves one row down; false when already on the last.
  pub fn down(&mut self, width: usize) -> bool {
    self.vertical(width, 1)
  }

  fn vertical(&mut self, width: usize, by: isize) -> bool {
    let rows = self.rows(width);
    let (row, col) = self.cursor_pos(width);
    let Some(target) = row.checked_add_signed(by).filter(|&r| r < rows.len())
    else {
      return false;
    };
    let goal = self.goal.unwrap_or(col);
    let r = &rows[target];
    // A soft-wrapped row ends where the next one starts; the cursor stays
    // before that point.
    let soft = rows.get(target + 1).is_some_and(|n| n.start == r.end);
    let mut pos = r.start;
    let mut used = 0;
    for (i, c) in self.text[r.clone()].char_indices() {
      let w = char_width(c);
      if used + w > goal || (soft && r.start + i + c.len_utf8() == r.end) {
        break;
      }
      used += w;
      pos = r.start + i + c.len_utf8();
    }
    self.cursor = pos;
    self.goal = Some(goal);
    true
  }
}

/// Text as the box keeps it: line breaks as `\n`, tabs as spaces, no
/// other control characters.
fn clean(text: &str) -> String {
  text
    .replace("\r\n", "\n")
    .replace('\r', "\n")
    .replace('\t', "    ")
    .chars()
    .filter(|&c| c == '\n' || !c.is_control())
    .collect()
}

#[cfg(test)]
mod tests {
  use super::*;

  fn at(text: &str, cursor: usize) -> TextBox {
    let mut b = TextBox::new(text);
    b.cursor = cursor;
    b
  }

  #[test]
  fn a_click_puts_the_cursor_where_it_is() {
    // Rows of 10: "hello " / "wonderful " / "wörld".
    let mut b = TextBox::new("hello wonderful wörld");
    b.click(10, 1, 3);
    assert_eq!(&b.text()[..b.cursor()], "hello won");
    // Past the end of a row: its end (before a soft break's space).
    b.click(10, 0, 9);
    assert_eq!(&b.text()[..b.cursor()], "hello");
    b.click(10, 2, 2);
    assert_eq!(&b.text()[..b.cursor()], "hello wonderful wö");
    // Below the last row: the last row.
    b.click(10, 7, 99);
    assert_eq!(b.cursor(), b.text().len());
  }

  #[test]
  fn editing() {
    let mut b = TextBox::new("hello");
    b.insert(" wörld");
    assert_eq!(b.text(), "hello wörld");
    b.backspace();
    b.backspace();
    assert_eq!(b.text(), "hello wör");
    b.left();
    b.left();
    b.delete();
    assert_eq!(b.text(), "hello wr");
    b.home();
    b.insert(">");
    assert_eq!(b.text(), ">hello wr");
    b.end();
    b.delete_word_before();
    assert_eq!(b.text(), ">hello ");
    b.word_left();
    assert_eq!(b.cursor(), 1);
    b.kill_to_end();
    assert_eq!(b.text(), ">");
    b.set("a\r\nb\tc\x07");
    assert_eq!(b.text(), "a\nb    c");
  }

  #[test]
  fn kills_work_per_logical_line() {
    let mut b = at("one\ntwo three", 8);
    b.kill_to_start();
    assert_eq!(b.text(), "one\nthree");
    b.kill_to_start();
    assert_eq!(b.text(), "onethree");
    let mut b = at("one\ntwo", 3);
    b.kill_to_end();
    assert_eq!(b.text(), "onetwo");
  }

  #[test]
  fn words() {
    let mut b = at("foo bar_baz, qux", 0);
    b.word_right();
    assert_eq!(b.cursor(), 3);
    b.word_right();
    assert_eq!(b.cursor(), 11);
    b.delete_word_after();
    assert_eq!(b.text(), "foo bar_baz");
    b.word_left();
    assert_eq!(b.cursor(), 4);
  }

  fn rows(b: &TextBox, width: usize) -> Vec<&str> {
    b.rows(width).into_iter().map(|r| &b.text()[r]).collect()
  }

  #[test]
  fn rows_wrap_between_words() {
    let b = TextBox::new("the quick brown fox\n\njumps");
    assert_eq!(rows(&b, 10), ["the quick ", "brown fox", "", "jumps"]);
    let b = TextBox::new("abcdefghijklmnop");
    assert_eq!(rows(&b, 6), ["abcdef", "ghijkl", "mnop"]);
    let b = TextBox::new("你好你好你好");
    assert_eq!(rows(&b, 5), ["你好", "你好", "你好"]);
    assert_eq!(rows(&TextBox::new(""), 5), [""]);
  }

  #[test]
  fn cursor_positions() {
    let b = TextBox::new("the quick brown");
    // At the end of the text: on the second row.
    assert_eq!(b.cursor_pos(10), (1, 5));
    // Right at a soft break: the start of the next row.
    assert_eq!(at("the quick brown", 10).cursor_pos(10), (1, 0));
    // At the end of a logical line: the end of its row.
    assert_eq!(at("ab\ncd", 2).cursor_pos(10), (0, 2));
    assert_eq!(at("ab\ncd", 3).cursor_pos(10), (1, 0));
  }

  #[test]
  fn up_and_down_keep_the_column() {
    let mut b = TextBox::new("first line\nab\nthird line");
    assert!(b.up(20));
    assert_eq!(b.cursor_pos(20), (1, 2));
    assert!(b.up(20));
    // The goal column (10) survives the short row in between.
    assert_eq!(b.cursor_pos(20), (0, 10));
    assert!(!b.up(20));
    assert!(b.down(20));
    assert!(b.down(20));
    assert_eq!(b.cursor_pos(20), (2, 10));
    assert!(!b.down(20));
    // Across a soft wrap.
    let mut b = at("the quick brown", 2);
    assert!(b.down(10));
    assert_eq!(b.cursor_pos(10), (1, 2));
    assert!(b.up(10));
    assert_eq!(b.cursor(), 2);
  }
}
