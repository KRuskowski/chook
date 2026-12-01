//! Word wrapping for terminal output.
//!
//! [`Wrap`] sits between a writer of styled text (ANSI colour codes and
//! all) and the terminal. It keeps one column free on either side, breaks
//! lines between words, and starts every line with a prefix: a marker such
//! as `● ` on the first line of a block and spaces below it, plus a hanging
//! indent so that the continuation lines of a list item or quote line up
//! with its text. Widths are display widths (CJK and emoji take two
//! columns); escape sequences take none.
//!
//! It works while text streams in: only the current word is held back until
//! the next space shows whether it still fits, and every decision is made
//! per character, so the output does not depend on how the text was split
//! into chunks. In hard mode (code) lines are cut at the edge instead of
//! between words.
//!
//! Without a width ([`Wrap::passthrough`]) everything goes through
//! untouched.

use std::io::{self, Write};

use unicode_width::UnicodeWidthChar;

/// Narrowest terminal that is laid out; anything narrower is treated as
/// this wide.
pub const MIN_COLUMNS: usize = 20;

/// Columns kept free left and right of all output.
pub const MARGIN: usize = 1;

/// Text always gets at least this many columns after the prefixes.
const MIN_TEXT: usize = 10;

const RESET: &str = "\x1b[0m";

/// Where the terminal width comes from.
pub type Columns = Box<dyn Fn() -> usize + Send>;

#[derive(Debug, Clone)]
enum Tok {
  Esc(String),
  Space,
  Char(char, usize),
}

/// A prefix and its display width.
#[derive(Debug, Clone, Default)]
struct Prefix {
  text: String,
  width: usize,
}

impl Prefix {
  fn new(text: &str, colors: bool) -> Prefix {
    let text = if colors {
      text.to_string()
    } else {
      strip_ansi(text)
    };
    Prefix {
      width: width(&text),
      text,
    }
  }
}

pub struct Wrap<W: Write> {
  out: W,
  /// None: pass everything through.
  columns: Option<Columns>,
  colors: bool,
  /// Columns available after the left margin on the current line.
  width: usize,
  /// The margin and prefix of the current line are written.
  started: bool,
  /// The current line continues a wrapped one.
  continued: bool,
  /// Columns used on the current line, prefixes included.
  col: usize,
  /// Where text starts on the current line, after the prefixes.
  floor: usize,
  /// For the first line of the block, instead of `base`.
  marker: Option<Prefix>,
  /// At the start of every line (e.g. two spaces under a marker).
  base: Prefix,
  /// Before the continuation lines of the current line only.
  hang: Prefix,
  /// For continuation lines in hard mode.
  hard_hang: Prefix,
  hard: bool,
  /// Held back: spaces before the current word, and the word so far.
  pending: Vec<Tok>,
  space_w: usize,
  word_w: usize,
  /// An escape sequence being read.
  esc: Option<String>,
  /// The escape sequences in effect since the last reset, replayed after a
  /// prefix.
  sgr: String,
  /// Line breaks not written yet: blank lines at the start are dropped and
  /// runs of them shortened to one blank line.
  newlines: usize,
  /// Anything visible was written.
  any: bool,
  /// Bytes of an incomplete UTF-8 character.
  utf8: Vec<u8>,
}

impl<W: Write> Wrap<W> {
  /// Writes everything to `out` unchanged.
  pub fn passthrough(out: W) -> Wrap<W> {
    Wrap::make(out, None, true)
  }

  /// Lays text out in the width `columns` returns (asked again at every
  /// line start, so a resized terminal is followed). Without `colors`,
  /// escape sequences are dropped.
  pub fn new(out: W, columns: Columns, colors: bool) -> Wrap<W> {
    Wrap::make(out, Some(columns), colors)
  }

  /// A fixed width, for tests and for text laid out once.
  pub fn fixed(out: W, columns: usize, colors: bool) -> Wrap<W> {
    Wrap::new(out, Box::new(move || columns), colors)
  }

  fn make(out: W, columns: Option<Columns>, colors: bool) -> Wrap<W> {
    Wrap {
      out,
      columns,
      colors,
      width: 0,
      started: false,
      continued: false,
      col: 0,
      floor: 0,
      marker: None,
      base: Prefix::default(),
      hang: Prefix::default(),
      hard_hang: Prefix::new("  ", false),
      hard: false,
      pending: Vec::new(),
      space_w: 0,
      word_w: 0,
      esc: None,
      sgr: String::new(),
      newlines: 0,
      any: false,
      utf8: Vec::new(),
    }
  }

  /// True when text is laid out (not passed through).
  pub fn active(&self) -> bool {
    self.columns.is_some()
  }

  pub fn into_inner(self) -> W {
    self.out
  }

  #[cfg(test)]
  pub fn get_ref(&self) -> &W {
    &self.out
  }

  /// Starts the next line with `marker` and every later line with `base`
  /// (both may contain escape sequences).
  pub fn set_block(&mut self, marker: &str, base: &str) {
    self.marker = Some(Prefix::new(marker, self.colors));
    self.base = Prefix::new(base, self.colors);
  }

  /// The prefix for continuation lines of the current line, e.g. spaces as
  /// wide as a list marker. Reset at the next line break.
  pub fn set_hang(&mut self, hang: &str) {
    self.hang = Prefix::new(hang, self.colors);
  }

  /// Hard mode: cut lines at the edge instead of between words (for code).
  pub fn set_hard(&mut self, hard: bool) -> io::Result<()> {
    if hard != self.hard && self.active() {
      self.flush_word()?;
    }
    self.hard = hard;
    Ok(())
  }

  /// Writes what is held back, except trailing spaces and blank lines; a
  /// pending line break is written as one.
  pub fn finish(&mut self) -> io::Result<()> {
    if !self.active() {
      return self.out.flush();
    }
    self.flush_word()?;
    self.drop_spaces();
    for t in std::mem::take(&mut self.pending) {
      self.emit(t)?;
    }
    if self.newlines > 0 {
      self.out.write_all(b"\n")?;
      self.newlines = 0;
    }
    self.out.flush()
  }

  fn columns(&self) -> usize {
    self.columns.as_ref().map_or(80, |c| c()).max(MIN_COLUMNS)
  }

  fn push(&mut self, c: char) -> io::Result<()> {
    if let Some(esc) = &mut self.esc {
      esc.push(c);
      let done = match esc.len() {
        0..=1 => false,
        2 => c != '[',
        _ => ('@'..='~').contains(&c),
      };
      if done {
        let seq = self.esc.take().expect("reading an escape");
        if self.hard {
          self.emit(Tok::Esc(seq))?;
        } else {
          self.pending.push(Tok::Esc(seq));
        }
      }
      return Ok(());
    }
    match c {
      '\x1b' => self.esc = Some(String::from(c)),
      '\n' => {
        self.flush_word()?;
        self.drop_spaces();
        for t in std::mem::take(&mut self.pending) {
          self.emit(t)?;
        }
        if self.started || self.any {
          self.newlines += 1;
        }
        self.started = false;
        self.continued = false;
        self.hang = Prefix::default();
      }
      '\r' => {}
      '\t' => {
        let n = 4 - (self.col.saturating_sub(self.floor) + self.space_w) % 4;
        for _ in 0..n {
          self.push(' ')?;
        }
      }
      ' ' if !self.hard => {
        if self.word_w > 0 {
          self.flush_word()?;
        }
        self.pending.push(Tok::Space);
        self.space_w += 1;
      }
      c => {
        let w = c.width().unwrap_or(0);
        if self.hard {
          self.start_line()?;
          if self.col + w > self.width && self.col > self.floor {
            self.break_line()?;
            self.start_line()?;
          }
          self.emit(Tok::Char(c, w))?;
        } else {
          self.pending.push(Tok::Char(c, w));
          self.word_w += w;
          self.fit()?;
        }
      }
    }
    Ok(())
  }

  /// Makes the held-back spaces and word fit on the current line.
  fn fit(&mut self) -> io::Result<()> {
    self.start_line()?;
    while self.col + self.space_w + self.word_w > self.width {
      if self.col > self.floor {
        self.drop_spaces();
        self.break_line()?;
        self.start_line()?;
      } else if self.space_w > 0 {
        self.drop_spaces();
      } else {
        // A word wider than the line: cut it before its last character.
        let last = self.pending.pop().expect("a character was just added");
        let Tok::Char(_, w) = last else {
          unreachable!("the last token is the character just added")
        };
        for t in std::mem::take(&mut self.pending) {
          self.emit(t)?;
        }
        self.pending.push(last);
        self.word_w = w;
        self.break_line()?;
        self.start_line()?;
      }
    }
    Ok(())
  }

  /// Writes the held-back spaces and word (they fit, see [`fit`]).
  fn flush_word(&mut self) -> io::Result<()> {
    if self.word_w == 0 {
      return Ok(());
    }
    self.start_line()?;
    for t in std::mem::take(&mut self.pending) {
      self.emit(t)?;
    }
    self.space_w = 0;
    self.word_w = 0;
    Ok(())
  }

  /// Forgets held-back spaces, keeping escape sequences between them.
  fn drop_spaces(&mut self) {
    if self.space_w == 0 {
      return;
    }
    let mut seen_char = false;
    self.pending.retain(|t| match t {
      Tok::Space => seen_char,
      Tok::Char(..) => {
        seen_char = true;
        true
      }
      Tok::Esc(_) => true,
    });
    self.space_w = self
      .pending
      .iter()
      .filter(|t| matches!(t, Tok::Space))
      .count();
  }

  /// Ends the current line; the next one is a continuation line.
  fn break_line(&mut self) -> io::Result<()> {
    if self.colors && !self.sgr.is_empty() {
      self.out.write_all(RESET.as_bytes())?;
    }
    self.out.write_all(b"\n")?;
    self.started = false;
    self.continued = true;
    Ok(())
  }

  /// Writes the margin and prefix, unless the line has them already.
  fn start_line(&mut self) -> io::Result<()> {
    if self.started {
      return Ok(());
    }
    self.width = self.columns() - 2 * MARGIN;
    let max_prefix = self.width.saturating_sub(MIN_TEXT);
    let mut text = String::new();
    let mut prefix_w = 0;
    let mut add = |p: &Prefix| {
      if prefix_w + p.width <= max_prefix {
        text.push_str(&p.text);
        prefix_w += p.width;
      }
    };
    if self.continued {
      add(&self.base.clone());
      let hang = if self.hard {
        self.hard_hang.clone()
      } else {
        self.hang.clone()
      };
      add(&hang);
    } else if let Some(marker) = self.marker.take() {
      add(&marker);
    } else {
      add(&self.base.clone());
    }
    let mut out = String::new();
    // Blank lines at the start are dropped, runs of them shortened.
    if self.any {
      out.push_str(&"\n".repeat(self.newlines.min(2)));
    }
    self.newlines = 0;
    let styled = self.colors && !self.sgr.is_empty();
    if styled {
      out.push_str(RESET);
    }
    out.extend(std::iter::repeat_n(' ', MARGIN));
    out.push_str(&text);
    if styled {
      out.push_str(&self.sgr);
    }
    self.out.write_all(out.as_bytes())?;
    self.col = prefix_w;
    self.floor = prefix_w;
    self.started = true;
    self.any = true;
    Ok(())
  }

  fn emit(&mut self, t: Tok) -> io::Result<()> {
    match t {
      Tok::Esc(seq) => {
        if seq == RESET {
          self.sgr.clear();
        } else if seq.ends_with('m') {
          self.sgr.push_str(&seq);
        }
        if self.colors {
          self.out.write_all(seq.as_bytes())?;
        }
      }
      Tok::Space => {
        self.start_line()?;
        self.out.write_all(b" ")?;
        self.col += 1;
      }
      Tok::Char(c, w) => {
        self.start_line()?;
        let mut buf = [0; 4];
        self.out.write_all(c.encode_utf8(&mut buf).as_bytes())?;
        self.col += w;
      }
    }
    Ok(())
  }
}

impl<W: Write> Write for Wrap<W> {
  fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
    if !self.active() {
      return self.out.write(buf);
    }
    self.utf8.extend_from_slice(buf);
    let bytes = std::mem::take(&mut self.utf8);
    let (text, rest) = match std::str::from_utf8(&bytes) {
      Ok(text) => (text.to_string(), &[][..]),
      Err(e) if e.error_len().is_none() => {
        let (good, rest) = bytes.split_at(e.valid_up_to());
        (String::from_utf8_lossy(good).into_owned(), rest)
      }
      Err(_) => (String::from_utf8_lossy(&bytes).into_owned(), &[][..]),
    };
    self.utf8 = rest.to_vec();
    for c in text.chars() {
      self.push(c)?;
    }
    Ok(buf.len())
  }

  fn flush(&mut self) -> io::Result<()> {
    self.out.flush()
  }
}

/// Display width of `text`, ignoring escape sequences.
pub fn width(text: &str) -> usize {
  strip_ansi(text)
    .chars()
    .map(|c| c.width().unwrap_or(0))
    .sum()
}

/// `text` without escape sequences.
pub fn strip_ansi(text: &str) -> String {
  let mut out = String::new();
  let mut chars = text.chars().peekable();
  while let Some(c) = chars.next() {
    if c != '\x1b' {
      out.push(c);
      continue;
    }
    if chars.peek() == Some(&'[') {
      chars.next();
      for d in chars.by_ref() {
        if ('@'..='~').contains(&d) {
          break;
        }
      }
    } else {
      chars.next();
    }
  }
  out
}

/// Cuts plain `text` to at most `max` columns, ending in `…` when cut.
pub fn truncate(text: &str, max: usize) -> String {
  if width(text) <= max {
    return text.to_string();
  }
  let mut out = String::new();
  let mut used = 0;
  for c in text.chars() {
    let w = c.width().unwrap_or(0);
    if used + w + 1 > max {
      break;
    }
    out.push(c);
    used += w;
  }
  if max > 0 {
    out.push('…');
  }
  out
}

/// Cuts plain `path` to at most `max` columns in its middle: its file
/// name whole and as much of the folders before it as fits, from both
/// ends (`crates/chook-c…/tools/file.rs`). A file name too long even for
/// that keeps its end (`…ng_file_name.rs`).
pub fn truncate_middle(path: &str, max: usize) -> String {
  if width(path) <= max {
    return path.to_string();
  }
  let (head, name) = match path.trim_end_matches('/').rfind('/') {
    Some(i) if i > 0 => path.split_at(i),
    _ => (path, ""),
  };
  let name_w = width(name);
  if name_w + 1 > max || (name.is_empty() && max < 3) {
    // The end that fits after the ellipsis.
    let mut out: Vec<char> = Vec::new();
    let mut used = 1;
    for c in path.chars().rev() {
      let w = c.width().unwrap_or(0);
      if used + w > max {
        break;
      }
      out.push(c);
      used += w;
    }
    if max == 0 {
      return String::new();
    }
    out.push('…');
    return out.into_iter().rev().collect();
  }
  let budget = max - 1 - name_w;
  let chars: Vec<char> = head.chars().collect();
  // Half (rounded up) for the start, the rest for the end of the
  // folders.
  let mut start = String::new();
  let mut used = 0;
  let mut i = 0;
  while i < chars.len() {
    let w = chars[i].width().unwrap_or(0);
    if used + w > budget.div_ceil(2) {
      break;
    }
    start.push(chars[i]);
    used += w;
    i += 1;
  }
  let mut end: Vec<char> = Vec::new();
  let mut j = chars.len();
  while j > i {
    let w = chars[j - 1].width().unwrap_or(0);
    if used + w > budget {
      break;
    }
    end.push(chars[j - 1]);
    used += w;
    j -= 1;
  }
  let end: String = end.into_iter().rev().collect();
  format!("{start}…{end}{name}")
}

/// One line of plain `text` (its first, with ` …` when more follow) in
/// at most `max` columns, ending in `…` when cut; the longest word with
/// a `/` in it (a path) gives way first, in its middle, so that its
/// file name stays.
pub fn truncate_title(text: &str, max: usize) -> String {
  let mut lines = text.trim().lines();
  let mut text = lines.next().unwrap_or("").replace('\t', "  ");
  if lines.any(|l| !l.trim().is_empty()) {
    text.push_str(" …");
  }
  let full = width(&text);
  if full <= max {
    return text;
  }
  let over = full - max;
  let path = text
    .split(' ')
    .filter(|w| w.contains('/'))
    .max_by_key(|w| width(w));
  if let Some(path) = path {
    let name = path.trim_end_matches('/');
    let name = name.rfind('/').map_or(name, |i| &name[i..]);
    let pw = width(path);
    if pw >= over + width(name) + 1 {
      let cut = truncate_middle(path, pw - over);
      return text.replacen(path, &cut, 1);
    }
  }
  truncate(&text, max)
}

/// Lays out a whole text at once: `marker` on the first line, `base` on
/// the others, wrapped to `columns`.
pub fn block(
  text: &str,
  marker: &str,
  base: &str,
  columns: usize,
  colors: bool,
) -> String {
  let mut w = Wrap::fixed(Vec::new(), columns, colors);
  w.set_block(marker, base);
  let _ = w.write_all(text.as_bytes());
  let _ = w.write_all(b"\n");
  let _ = w.finish();
  String::from_utf8_lossy(&w.into_inner()).into_owned()
}

#[cfg(test)]
mod tests {
  use super::*;

  fn wrap(text: &str, columns: usize) -> String {
    let mut w = Wrap::fixed(Vec::new(), columns, true);
    w.write_all(text.as_bytes()).unwrap();
    if !text.ends_with('\n') {
      w.write_all(b"\n").unwrap();
    }
    w.finish().unwrap();
    String::from_utf8(w.into_inner()).unwrap()
  }

  /// Every line keeps column 0 and the last column free.
  fn assert_margins(out: &str, columns: usize) {
    for line in strip_ansi(out).lines() {
      if line.is_empty() {
        continue;
      }
      assert!(line.starts_with(' '), "no left margin: {line:?}");
      assert!(width(line) < columns, "too wide: {line:?}");
    }
  }

  #[test]
  fn long_titles_are_cut_to_one_line() {
    let path = "crates/chook-core/src/tools/a/very/deep/folder/calc.rs";
    let title = format!("read {path} (lines 1-90)");
    for max in [30, 40, 60] {
      let out = truncate_title(&title, max);
      assert!(width(&out) <= max, "{out}");
      assert!(out.starts_with("read cr"), "{out}");
      assert!(out.contains("…") && out.contains("/calc.rs"), "{out}");
    }
    // A command: cut at its end.
    let cmd = "ran `git log --oneline | head -3; ls .git/MERGE_HEAD 2>&1`";
    let out = truncate_title(cmd, 30);
    assert_eq!(width(&out), 30, "{out}");
    assert!(
      out.starts_with("ran `git log") && out.ends_with('…'),
      "{out}"
    );
    // A file name too long for the room keeps its end.
    assert_eq!(truncate_middle("a/very_long_name.rs", 8), "…name.rs");
    assert_eq!(truncate_middle("src/tools/x.rs", 11), "src…ls/x.rs");
    // More lines: the first, marked.
    assert_eq!(truncate_title("cd a &&\n make", 40), "cd a && …");
    assert_eq!(truncate_title("fits", 40), "fits");
  }

  #[test]
  fn words_wrap_inside_the_margins() {
    let out = wrap("the quick brown fox jumps over the lazy dog", 20);
    assert_eq!(out, " the quick brown\n fox jumps over the\n lazy dog\n");
    assert_margins(&out, 20);
  }

  #[test]
  fn passthrough_changes_nothing() {
    let mut w = Wrap::passthrough(Vec::new());
    w.write_all(b"\n\nsome  text  \x1b[1mbold\n\n\n").unwrap();
    w.finish().unwrap();
    assert_eq!(w.into_inner(), b"\n\nsome  text  \x1b[1mbold\n\n\n");
  }

  #[test]
  fn wide_characters_take_two_columns() {
    // 18 columns of room: nine CJK characters fit, the tenth not.
    let out = wrap("你好你好你好你好你好", 20);
    assert_eq!(out, " 你好你好你好你好你\n 好\n");
    let out = wrap("ok 👍👍👍👍👍👍👍👍 done", 20);
    assert_eq!(out, " ok\n 👍👍👍👍👍👍👍👍\n done\n");
    assert_margins(&out, 20);
  }

  #[test]
  fn escape_sequences_take_no_room() {
    let text = "\x1b[1mbold\x1b[0m words \x1b[33mthat\x1b[0m wrap here";
    let out = wrap(text, 20);
    assert_eq!(strip_ansi(&out), " bold words that\n wrap here\n");
    // The style in effect is closed before the break and replayed after
    // the margin.
    let out = wrap("\x1b[3maaaa bbbb cccc dddd eeee\x1b[0m", 20);
    assert_eq!(
      out,
      " \x1b[3maaaa bbbb cccc\x1b[0m\n\x1b[0m \x1b[3mdddd eeee\x1b[0m\n"
    );
  }

  #[test]
  fn colours_can_be_dropped() {
    let mut w = Wrap::fixed(Vec::new(), 40, false);
    w.set_block("\x1b[1m●\x1b[0m ", "  ");
    w.write_all(b"\x1b[33mhi\x1b[0m there\n").unwrap();
    w.finish().unwrap();
    assert_eq!(w.into_inner(), " ● hi there\n".as_bytes());
  }

  #[test]
  fn markers_and_hanging_indents() {
    let mut w = Wrap::fixed(Vec::new(), 24, true);
    w.set_block("● ", "  ");
    w.write_all(b"one two three four five\n").unwrap();
    w.write_all(b"- ").unwrap();
    w.set_hang("  ");
    w.write_all(b"item with words that wrap\n> ").unwrap();
    w.set_hang("> ");
    w.write_all(b"a quote that wraps too\n").unwrap();
    w.finish().unwrap();
    let out = String::from_utf8(w.into_inner()).unwrap();
    assert_eq!(
      out,
      " ● one two three four\n   five\n   - item with words\n     that wrap\n   \
       > a quote that wraps\n   > too\n"
    );
    assert_margins(&out, 24);
  }

  #[test]
  fn long_words_are_cut() {
    let out = wrap("see https://example.com/a/very/long/path ok", 20);
    assert_eq!(out, " see\n https://example.co\n m/a/very/long/path\n ok\n");
  }

  #[test]
  fn hard_mode_cuts_at_the_edge() {
    let mut w = Wrap::fixed(Vec::new(), 20, true);
    w.set_hard(true).unwrap();
    w.write_all(b"let x = some_function(arg);\n").unwrap();
    w.set_hard(false).unwrap();
    w.finish().unwrap();
    let out = String::from_utf8(w.into_inner()).unwrap();
    assert_eq!(out, " let x = some_funct\n   ion(arg);\n");
  }

  #[test]
  fn blank_lines_are_tidied() {
    assert_eq!(wrap("\n\nhi\n\n\n\nthere\n\n\n", 20), " hi\n\n there\n");
    assert_eq!(wrap("trailing   \n", 20), " trailing\n");
  }

  #[test]
  fn chunking_does_not_matter() {
    let text = "Some \x1b[1mwords\x1b[0m, 你好 and 👍 that wrap across \
                several lines of a narrow terminal, with averyveryverylongword \
                in it.\n\n- a list item that is long enough to wrap\n";
    let whole = wrap(text, 22);
    let bytes = text.as_bytes();
    for size in 1..=7 {
      let mut w = Wrap::fixed(Vec::new(), 22, true);
      for chunk in bytes.chunks(size) {
        w.write_all(chunk).unwrap();
      }
      w.finish().unwrap();
      let got = String::from_utf8(w.into_inner()).unwrap();
      assert_eq!(got, whole, "chunk size {size}");
    }
    assert_margins(&whole, 22);
  }

  #[test]
  fn tiny_terminals_count_as_twenty_columns() {
    let out = wrap("a few words to wrap", 5);
    assert_eq!(out, " a few words to\n wrap\n");
  }

  #[test]
  fn truncation() {
    assert_eq!(truncate("hello", 10), "hello");
    assert_eq!(truncate("hello world", 6), "hello…");
    assert_eq!(truncate("你好你好", 5), "你好…");
  }

  #[test]
  fn blocks() {
    assert_eq!(
      block("why is the sky blue at noon", "› ", "  ", 20, false),
      " › why is the sky\n   blue at noon\n"
    );
  }
}
