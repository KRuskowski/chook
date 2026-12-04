//! A terminal emulator, small but complete enough for chook itself: what
//! the chat writes to its terminal (a pseudo terminal in full-screen mode)
//! lands on a screen of cells here, the way a real terminal would show
//! it. Lines that scroll out of the top of the screen go into a
//! scrollback of chook's own, also while the scroll region ends above the
//! last row: that is how the chat keeps its input box at the bottom and
//! lets the conversation scroll above it.
//!
//! Understood: printable text (UTF-8, wide characters, automatic
//! wrapping), the C0 controls, cursor movement and saving, erasing,
//! inserting and deleting characters and lines, scroll regions, SGR
//! colours (16, 256 and RGB) and effects, the alternate screen, and the
//! modes the host needs to know (cursor visible, bracketed paste, mouse
//! reporting, application cursor keys). Queries about the cursor are
//! answered here ([`Term::take_replies`]); queries only the real terminal
//! can answer (its keyboard protocol, its colours, device attributes) and
//! the clipboard (OSC 52) are handed on ([`Term::take_passthrough`]).
//! Pictures (sixel, the kitty graphics protocol) and hyperlinks are left
//! out.

use std::collections::VecDeque;

use super::grid::{
  BLINK, BOLD, Cell, Color, DIM, HIDDEN, ITALIC, REVERSE, STRIKE, Style,
  UNDERLINE, char_width,
};

/// Lines kept above the screen, at most, by default.
pub const HISTORY: usize = 10_000;
/// The longest OSC string that is kept (an OSC 52 copy of a long text).
const MAX_OSC: usize = 4 << 20;
/// Tab stops: every 8 columns.
const TAB: usize = 8;

/// The mouse reports the program on the screen asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MouseModes {
  /// 1000: presses and releases.
  pub press: bool,
  /// 1002: and motion while a button is down.
  pub drag: bool,
  /// 1003: and any motion.
  pub motion: bool,
  /// 1006: in the SGR encoding.
  pub sgr: bool,
}

impl MouseModes {
  pub fn any(&self) -> bool {
    self.press || self.drag || self.motion
  }
}

/// One screen: its rows and what scrolled off its top.
#[derive(Debug, Clone)]
struct Screen {
  lines: Vec<Vec<Cell>>,
  history: VecDeque<Vec<Cell>>,
  /// Lines ever put into `history`, to anchor a view that is scrolled
  /// back while more output comes.
  pushed: u64,
}

impl Screen {
  fn new(cols: usize, rows: usize) -> Screen {
    Screen {
      lines: vec![vec![Cell::BLANK; cols]; rows],
      history: VecDeque::new(),
      pushed: 0,
    }
  }

  fn keep(&mut self, mut line: Vec<Cell>, max: usize) {
    while line.last().is_some_and(|c| *c == Cell::BLANK) {
      line.pop();
    }
    self.history.push_back(line);
    self.pushed += 1;
    while self.history.len() > max {
      self.history.pop_front();
    }
  }
}

#[derive(Debug, Clone, Copy, Default)]
struct Saved {
  x: usize,
  y: usize,
  style: Style,
  pending: bool,
  origin: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
  Ground,
  Esc,
  /// `ESC (`, `ESC #` and the like: one more byte, then done.
  EscArg,
  Csi(Vec<u8>),
  Osc(Vec<u8>),
  OscEsc(Vec<u8>),
  /// DCS, APC, PM, SOS: skipped up to the string terminator.
  Str,
  StrEsc,
}

/// The emulated terminal.
pub struct Term {
  cols: usize,
  rows: usize,
  main: Screen,
  alt: Screen,
  alt_on: bool,
  max_history: usize,
  x: usize,
  y: usize,
  /// The cursor is past the last column: the next character wraps.
  pending: bool,
  /// Spaces printed one after the other just now, with nothing else in
  /// between (see [`Term::wrap_indent`]).
  blanks: usize,
  style: Style,
  saved: Saved,
  saved_alt: Saved,
  top: usize,
  bottom: usize,
  origin: bool,
  autowrap: bool,
  pub cursor_visible: bool,
  pub bracketed_paste: bool,
  pub app_cursor: bool,
  pub mouse: MouseModes,
  /// The kitty keyboard protocol's flags the program pushed, innermost
  /// last.
  pub keyboard: Vec<u16>,
  /// The window title the program set (OSC 0 or 2).
  pub title: Option<String>,
  state: State,
  utf8: Vec<u8>,
  replies: Vec<u8>,
  passthrough: Vec<u8>,
  /// Something on the screen changed since [`Term::take_dirty`].
  dirty: bool,
  /// The line that stands for the earlier messages of a continued
  /// conversation (see `crate::past`), on the main screen.
  earlier: Option<Earlier>,
}

/// Where the earlier part of a continued conversation goes: the line
/// the chat marked (its absolute number, as [`Term::pushed`] counts),
/// and the mark's token, which asks the chat for that part.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Earlier {
  pub line: u64,
  pub token: String,
}

impl Term {
  pub fn new(cols: usize, rows: usize) -> Term {
    let cols = cols.max(1);
    let rows = rows.max(1);
    Term {
      cols,
      rows,
      main: Screen::new(cols, rows),
      alt: Screen::new(cols, rows),
      alt_on: false,
      max_history: HISTORY,
      x: 0,
      y: 0,
      pending: false,
      blanks: 0,
      style: Style::PLAIN,
      saved: Saved::default(),
      saved_alt: Saved::default(),
      top: 0,
      bottom: rows - 1,
      origin: false,
      autowrap: true,
      cursor_visible: true,
      bracketed_paste: false,
      app_cursor: false,
      mouse: MouseModes::default(),
      keyboard: Vec::new(),
      title: None,
      state: State::Ground,
      utf8: Vec::new(),
      replies: Vec::new(),
      passthrough: Vec::new(),
      dirty: true,
      earlier: None,
    }
  }

  pub fn size(&self) -> (usize, usize) {
    (self.cols, self.rows)
  }

  /// The cursor's column and row.
  pub fn cursor(&self) -> (usize, usize) {
    (self.x.min(self.cols - 1), self.y)
  }

  pub fn alt_screen(&self) -> bool {
    self.alt_on
  }

  /// The scroll region's first and last row.
  pub fn region(&self) -> (usize, usize) {
    (self.top, self.bottom)
  }

  fn screen(&self) -> &Screen {
    if self.alt_on { &self.alt } else { &self.main }
  }

  fn screen_mut(&mut self) -> &mut Screen {
    if self.alt_on {
      &mut self.alt
    } else {
      &mut self.main
    }
  }

  /// Row `y` of the screen.
  pub fn line(&self, y: usize) -> &[Cell] {
    &self.screen().lines[y]
  }

  /// Lines above the screen (of the screen in use).
  pub fn history_len(&self) -> usize {
    self.screen().history.len()
  }

  /// Line `i` of the scrollback, oldest first.
  pub fn history_line(&self, i: usize) -> &[Cell] {
    &self.screen().history[i]
  }

  /// Lines ever scrolled into the scrollback of the screen in use.
  pub fn pushed(&self) -> u64 {
    self.screen().pushed
  }

  /// The mark of the earlier messages, once its line is in the
  /// scrollback of the main screen (see [`Term::put_earlier`]).
  pub fn earlier(&self) -> Option<&Earlier> {
    let e = self.earlier.as_ref()?;
    let first = self.main.pushed - self.main.history.len() as u64;
    (e.line >= first && e.line < self.main.pushed).then_some(e)
  }

  /// Puts `text`, the earlier part the chat drew for the mark `token`,
  /// in place of the mark's line (in the scrollback). The part's own
  /// mark, if it has one, is the next. The lines after it keep their
  /// place on the screen ([`Term::pushed`] grows by the lines added),
  /// so a view scrolled back stays on what it shows. False when the
  /// mark is not there any more.
  pub fn put_earlier(&mut self, token: &str, text: &str) -> bool {
    let Some(e) = self.earlier().filter(|e| e.token == token).cloned() else {
      return false;
    };
    let mut part = Term::new(self.cols, 1);
    part.max_history = usize::MAX;
    part.feed(text.replace('\n', "\r\n").as_bytes());
    let mut rows: Vec<Vec<Cell>> = part.main.history.drain(..).collect();
    // What is left on its screen, unless the text ended with a newline.
    let last = part.main.lines.remove(0);
    if part.x > 0 || rows.is_empty() {
      rows.push(last);
    }
    for row in &mut rows {
      while row.last().is_some_and(|c| *c == Cell::BLANK) {
        row.pop();
      }
    }
    let next = part.earlier.map(|p| Earlier {
      line: e.line + p.line,
      token: p.token,
    });
    let first = self.main.pushed - self.main.history.len() as u64;
    let at = (e.line - first) as usize;
    let added = rows.len() as u64 - 1;
    let mut tail = self.main.history.split_off(at);
    tail.pop_front();
    self.main.history.extend(rows);
    self.main.history.append(&mut tail);
    self.main.pushed += added;
    // The conversation stays whole: the scrollback grows to hold it.
    self.max_history = self.max_history.max(self.main.history.len());
    self.earlier = next;
    self.dirty = true;
    true
  }

  /// The mark `token` leads nowhere (the chat went on to another
  /// conversation): its line is emptied.
  pub fn drop_earlier(&mut self, token: &str) {
    if self.earlier.as_ref().is_some_and(|e| e.token == token) {
      self.clear_earlier();
    }
  }

  fn clear_earlier(&mut self) {
    let Some(e) = self.earlier.take() else { return };
    let first = self.main.pushed - self.main.history.len() as u64;
    if e.line < first {
      return;
    }
    let i = (e.line - first) as usize;
    let h = self.main.history.len();
    if i < h {
      self.main.history[i].clear();
    } else if let Some(row) = self.main.lines.get_mut(i - h) {
      row.fill(Cell::BLANK);
    }
    self.dirty = true;
  }

  /// True once since the screen changed.
  pub fn take_dirty(&mut self) -> bool {
    std::mem::take(&mut self.dirty)
  }

  /// Bytes for the program: answers to its questions about the cursor.
  pub fn take_replies(&mut self) -> Vec<u8> {
    std::mem::take(&mut self.replies)
  }

  /// Bytes for the real terminal: questions only it can answer, and the
  /// clipboard.
  pub fn take_passthrough(&mut self) -> Vec<u8> {
    std::mem::take(&mut self.passthrough)
  }

  /// The screen as plain text, trailing blanks cut, for tests.
  pub fn text(&self) -> String {
    let mut out = String::new();
    for line in &self.screen().lines {
      out.push_str(&line_text(line));
      out.push('\n');
    }
    out
  }

  /// A new size. Rows that no longer fit go into the scrollback from the
  /// top (blank rows below the cursor go first), as terminals do; the
  /// scroll region moves with its rows (see below).
  pub fn resize(&mut self, cols: usize, rows: usize) {
    let cols = cols.max(1);
    let rows = rows.max(1);
    if cols == self.cols && rows == self.rows {
      return;
    }
    let max = self.max_history;
    let whole = self.top == 0 && self.bottom + 1 == self.rows;
    // Rows of the screen in use that left at the top.
    let mut gone = 0;
    for (alt, screen) in [(false, &mut self.main), (true, &mut self.alt)] {
      let in_use = alt == self.alt_on;
      for line in &mut screen.lines {
        fit_line(line, cols);
      }
      let mut y = if in_use { self.y } else { 0 };
      while screen.lines.len() > rows {
        let last_blank = screen
          .lines
          .last()
          .is_some_and(|l| l.iter().all(|c| *c == Cell::BLANK));
        if screen.lines.len() - 1 > y && last_blank {
          screen.lines.pop();
        } else {
          let line = screen.lines.remove(0);
          screen.keep(line, max);
          y = y.saturating_sub(1);
          if in_use {
            gone += 1;
          }
        }
      }
      while screen.lines.len() < rows {
        screen.lines.push(vec![Cell::BLANK; cols]);
      }
      if in_use {
        self.y = y;
      }
    }
    self.cols = cols;
    self.rows = rows;
    // The scroll region stays where its rows went (terminals reset it,
    // but then output that comes before the program has set it again
    // scrolls over what was below it); a whole screen stays whole.
    let top = self.top.saturating_sub(gone);
    let bottom = self.bottom.saturating_sub(gone).min(rows - 1);
    if whole || top >= bottom {
      self.top = 0;
      self.bottom = rows - 1;
    } else {
      self.top = top;
      self.bottom = bottom;
    }
    self.x = self.x.min(cols - 1);
    self.y = self.y.min(rows - 1);
    self.pending = false;
    self.blanks = 0;
    self.dirty = true;
  }

  /// Takes the program's output.
  pub fn feed(&mut self, bytes: &[u8]) {
    for &b in bytes {
      self.byte(b);
    }
  }

  fn byte(&mut self, b: u8) {
    let state = std::mem::replace(&mut self.state, State::Ground);
    self.state = match state {
      State::Ground => {
        self.ground(b);
        std::mem::replace(&mut self.state, State::Ground)
      }
      State::Esc => self.escape(b),
      State::EscArg => State::Ground,
      State::Csi(mut buf) => {
        if (0x40..=0x7e).contains(&b) {
          self.csi(&buf, b);
          State::Ground
        } else if b == 0x1b {
          State::Esc
        } else if b < 0x20 {
          // Controls inside a sequence take effect at once.
          self.control(b);
          State::Csi(buf)
        } else {
          if buf.len() < 256 {
            buf.push(b);
          }
          State::Csi(buf)
        }
      }
      State::Osc(mut buf) => match b {
        0x07 => {
          self.osc(&buf);
          State::Ground
        }
        0x1b => State::OscEsc(buf),
        _ => {
          if buf.len() < MAX_OSC {
            buf.push(b);
          }
          State::Osc(buf)
        }
      },
      State::OscEsc(buf) => {
        if b == b'\\' {
          self.osc(&buf);
          State::Ground
        } else {
          self.osc(&buf);
          self.escape(b)
        }
      }
      State::Str => match b {
        0x1b => State::StrEsc,
        0x07 => State::Ground,
        _ => State::Str,
      },
      State::StrEsc => match b {
        b'\\' => State::Ground,
        0x1b => State::StrEsc,
        _ => State::Str,
      },
    };
  }

  fn ground(&mut self, b: u8) {
    if !self.utf8.is_empty() || b >= 0x80 {
      self.utf8_byte(b);
      return;
    }
    match b {
      0x1b => self.state = State::Esc,
      0x20..=0x7e => self.print(b as char),
      _ => self.control(b),
    }
  }

  fn utf8_byte(&mut self, b: u8) {
    if self.utf8.is_empty() {
      if b & 0xc0 == 0x80 || b >= 0xf8 {
        // A stray continuation byte.
        self.print('\u{fffd}');
        return;
      }
      self.utf8.push(b);
      return;
    }
    if b & 0xc0 != 0x80 {
      // The character was cut short.
      self.utf8.clear();
      self.print('\u{fffd}');
      self.ground(b);
      return;
    }
    self.utf8.push(b);
    let need = match self.utf8[0] {
      0xc0..=0xdf => 2,
      0xe0..=0xef => 3,
      _ => 4,
    };
    if self.utf8.len() < need {
      return;
    }
    let bytes = std::mem::take(&mut self.utf8);
    let c = std::str::from_utf8(&bytes)
      .ok()
      .and_then(|s| s.chars().next())
      .unwrap_or('\u{fffd}');
    self.print(c);
  }

  fn control(&mut self, b: u8) {
    self.blanks = 0;
    match b {
      0x08 => {
        self.pending = false;
        self.x = self.x.saturating_sub(1);
      }
      0x09 => {
        self.pending = false;
        let next = (self.x / TAB + 1) * TAB;
        self.x = next.min(self.cols - 1);
      }
      0x0a..=0x0c => self.linefeed(),
      0x0d => {
        self.pending = false;
        self.x = 0;
      }
      _ => {}
    }
  }

  fn escape(&mut self, b: u8) -> State {
    self.blanks = 0;
    match b {
      b'[' => State::Csi(Vec::new()),
      b']' => State::Osc(Vec::new()),
      b'P' | b'_' | b'^' | b'X' => State::Str,
      b'(' | b')' | b'*' | b'+' | b'#' | b'%' | b' ' => State::EscArg,
      b'7' => {
        self.save_cursor();
        State::Ground
      }
      b'8' => {
        self.restore_cursor();
        State::Ground
      }
      b'D' => {
        self.linefeed();
        State::Ground
      }
      b'E' => {
        self.linefeed();
        self.x = 0;
        State::Ground
      }
      b'M' => {
        self.reverse_index();
        State::Ground
      }
      b'c' => {
        self.reset();
        State::Ground
      }
      _ => State::Ground,
    }
  }

  fn reset(&mut self) {
    let (cols, rows, max) = (self.cols, self.rows, self.max_history);
    let pushed = self.main.pushed;
    let history = std::mem::take(&mut self.main.history);
    *self = Term::new(cols, rows);
    self.max_history = max;
    self.main.history = history;
    self.main.pushed = pushed;
  }

  fn print(&mut self, c: char) {
    let w = char_width(c);
    if w == 0 {
      return;
    }
    if self.pending && self.autowrap {
      self.x = self.wrap_indent();
      self.linefeed();
    }
    self.pending = false;
    if w == 2 && self.x + 1 >= self.cols {
      if self.autowrap && self.cols > 1 {
        let indent = self.wrap_indent();
        self.blank_cells(self.y, self.x, self.cols);
        self.x = indent;
        self.linefeed();
      } else {
        return;
      }
    }
    let cell = Cell {
      ch: c,
      width: w as u8,
      style: self.style,
    };
    let (x, y, cols) = (self.x, self.y, self.cols);
    let line = &mut self.screen_mut().lines[y];
    // Writing over half of a wide character blanks the other half.
    if line[x].is_continuation() && x > 0 {
      line[x - 1] = Cell::BLANK;
    }
    let end = x + w;
    if end < cols && line[end].is_continuation() {
      line[end] = Cell::BLANK;
    }
    line[x] = cell;
    if w == 2 {
      line[x + 1] = Cell {
        ch: ' ',
        width: 0,
        style: cell.style,
      };
    }
    self.x += w;
    if self.x >= self.cols {
      self.x = self.cols - 1;
      self.pending = true;
    }
    if c == ' ' {
      self.blanks += 1;
    } else {
      self.blanks = 0;
    }
    self.dirty = true;
  }

  /// Where a line the terminal wraps goes on: under its own text (the
  /// blank cells it starts with, at most half the width). The chat lays
  /// out its lines itself, with a margin; a line wider than the screen
  /// was laid out for a wider pane (the side pane opened while it was
  /// written), and its rest stays out of the margin this way.
  ///
  /// A row that was just filled up to the edge with spaces (two or more
  /// printed one after the other) was padded on purpose: the animated
  /// lines (indicatif) pad each line with spaces to the width and let
  /// the terminal's wrap start the next line, which has to start in the
  /// first column, as on any terminal. One space is the one between two
  /// words of a line that was too long.
  fn wrap_indent(&self) -> usize {
    if self.blanks >= 2 {
      return 0;
    }
    let line = &self.screen().lines[self.y];
    let blank = line.iter().take_while(|c| c.ch == ' ' && c.width == 1);
    let n = blank.count();
    if n >= self.cols / 2 { 0 } else { n }
  }

  fn linefeed(&mut self) {
    self.pending = false;
    if self.y == self.bottom {
      self.scroll_up(1);
    } else if self.y + 1 < self.rows {
      self.y += 1;
    }
  }

  fn reverse_index(&mut self) {
    self.pending = false;
    if self.y == self.top {
      self.scroll_down(1);
    } else {
      self.y = self.y.saturating_sub(1);
    }
  }

  /// Moves the region's rows up by `n`; with the region at the top of
  /// the screen, the rows leaving it go into the scrollback.
  fn scroll_up(&mut self, n: usize) {
    let (top, bottom, cols, max) =
      (self.top, self.bottom, self.cols, self.max_history);
    let blank = Cell::blank(self.style);
    let n = n.min(bottom + 1 - top);
    let screen = self.screen_mut();
    for _ in 0..n {
      let line = screen.lines.remove(top);
      if top == 0 {
        screen.keep(line, max);
      }
      screen.lines.insert(bottom, vec![blank; cols]);
    }
    self.dirty = true;
  }

  fn scroll_down(&mut self, n: usize) {
    let (top, bottom, cols) = (self.top, self.bottom, self.cols);
    let blank = Cell::blank(self.style);
    let n = n.min(bottom + 1 - top);
    let screen = self.screen_mut();
    for _ in 0..n {
      screen.lines.remove(bottom);
      screen.lines.insert(top, vec![blank; cols]);
    }
    self.dirty = true;
  }

  fn blank_cells(&mut self, y: usize, from: usize, to: usize) {
    let blank = Cell::blank(self.style);
    let cols = self.cols;
    let line = &mut self.screen_mut().lines[y];
    let to = to.min(cols);
    if from < to {
      // Half of a wide character outside the range goes too.
      if from > 0 && line[from].is_continuation() {
        line[from - 1] = Cell::BLANK;
      }
      if to < cols && line[to].is_continuation() {
        line[to] = Cell::BLANK;
      }
      for c in &mut line[from..to] {
        *c = blank;
      }
    }
    self.dirty = true;
  }

  fn save_cursor(&mut self) {
    let s = Saved {
      x: self.x,
      y: self.y,
      style: self.style,
      pending: self.pending,
      origin: self.origin,
    };
    if self.alt_on {
      self.saved_alt = s;
    } else {
      self.saved = s;
    }
  }

  fn restore_cursor(&mut self) {
    let s = if self.alt_on {
      self.saved_alt
    } else {
      self.saved
    };
    self.x = s.x.min(self.cols - 1);
    self.y = s.y.min(self.rows - 1);
    self.style = s.style;
    self.pending = s.pending;
    self.origin = s.origin;
  }

  fn move_to(&mut self, x: usize, y: usize) {
    self.pending = false;
    let (lo, hi) = if self.origin {
      (self.top, self.bottom)
    } else {
      (0, self.rows - 1)
    };
    self.x = x.min(self.cols - 1);
    self.y = (y + lo).min(hi);
  }

  fn csi(&mut self, buf: &[u8], fin: u8) {
    self.blanks = 0;
    let private = buf.first().copied().filter(|b| b"<=>?".contains(b));
    let body = if private.is_some() { &buf[1..] } else { buf };
    let inter: Vec<u8> = body
      .iter()
      .copied()
      .filter(|b| (0x20..=0x2f).contains(b))
      .collect();
    let params = parse_params(body);
    let p = |i: usize, d: usize| -> usize {
      params
        .get(i)
        .and_then(|v| v.first())
        .map_or(d, |&v| if v == 0 { d } else { usize::from(v) })
    };
    let raw = |i: usize| -> usize {
      params
        .get(i)
        .and_then(|v| v.first())
        .map_or(0, |&v| usize::from(v))
    };
    if !inter.is_empty() {
      // DECSCUSR (cursor shape) and other rarities.
      return;
    }
    match (private, fin) {
      (None, b'@') => self.insert_chars(p(0, 1)),
      (None, b'A') => {
        self.pending = false;
        let lo = if self.y >= self.top { self.top } else { 0 };
        self.y = self.y.saturating_sub(p(0, 1)).max(lo);
      }
      (None, b'B' | b'e') => {
        self.pending = false;
        let hi = if self.y <= self.bottom {
          self.bottom
        } else {
          self.rows - 1
        };
        self.y = (self.y + p(0, 1)).min(hi);
      }
      (None, b'C' | b'a') => {
        self.pending = false;
        self.x = (self.x + p(0, 1)).min(self.cols - 1);
      }
      (None, b'D') => {
        self.pending = false;
        self.x = self.x.min(self.cols - 1).saturating_sub(p(0, 1));
      }
      (None, b'E') => {
        self.pending = false;
        self.y = (self.y + p(0, 1)).min(self.bottom.max(self.y));
        self.x = 0;
      }
      (None, b'F') => {
        self.pending = false;
        self.y = self.y.saturating_sub(p(0, 1));
        self.x = 0;
      }
      (None, b'G' | b'`') => {
        self.pending = false;
        self.x = (p(0, 1) - 1).min(self.cols - 1);
      }
      (None, b'H' | b'f') => self.move_to(p(1, 1) - 1, p(0, 1) - 1),
      (None, b'd') => {
        let x = self.x;
        self.move_to(x, p(0, 1) - 1);
      }
      (None, b'J') => self.erase_display(raw(0)),
      (None, b'K') => self.erase_line(raw(0)),
      (None, b'L') => self.insert_lines(p(0, 1)),
      (None, b'M') => self.delete_lines(p(0, 1)),
      (None, b'P') => self.delete_chars(p(0, 1)),
      (None, b'X') => {
        let (x, y) = (self.x, self.y);
        self.blank_cells(y, x, x + p(0, 1));
      }
      (None, b'S') => self.scroll_up(p(0, 1)),
      (None, b'T') => self.scroll_down(p(0, 1)),
      (None, b'm') => self.sgr(&params),
      (None, b'n') => self.report(raw(0), false),
      (Some(b'?'), b'n') => self.report(raw(0), true),
      (None, b'r') => {
        let top = p(0, 1) - 1;
        let bottom = p(1, self.rows).min(self.rows) - 1;
        if top < bottom {
          self.top = top;
          self.bottom = bottom;
          self.move_to(0, 0);
        }
      }
      (None, b's') => self.save_cursor(),
      (None, b'u') => self.restore_cursor(),
      (Some(b'?'), b'h') => self.modes(&params, true),
      (Some(b'?'), b'l') => self.modes(&params, false),
      // The kitty keyboard protocol's push and pop change how the real
      // terminal sends keys: passed on, and kept, to be undone while the
      // terminal is lent to the shell (Ctrl+Z) and done again after.
      (Some(b'>'), b'u') => {
        self
          .keyboard
          .push(params.first().and_then(|v| v.first()).copied().unwrap_or(0));
        self.pass_csi(buf, fin);
      }
      (Some(b'<'), b'u') => {
        let n = p(0, 1).min(self.keyboard.len());
        self.keyboard.truncate(self.keyboard.len() - n);
        self.pass_csi(buf, fin);
      }
      // Questions for the real terminal: device attributes, the keyboard
      // protocol's flags (`?u`), its version; and setting the flags.
      (_, b'c') | (Some(b'?' | b'='), b'u') | (Some(b'>'), b'q') => {
        self.pass_csi(buf, fin);
      }
      _ => {}
    }
  }

  fn pass_csi(&mut self, buf: &[u8], fin: u8) {
    self.passthrough.extend_from_slice(b"\x1b[");
    self.passthrough.extend_from_slice(buf);
    self.passthrough.push(fin);
  }

  /// What undoes the modes the program set on the real terminal, while
  /// the terminal is lent to someone else.
  pub fn modes_off(&self) -> String {
    let mut s = String::new();
    if !self.keyboard.is_empty() {
      s.push_str(&format!("\x1b[<{}u", self.keyboard.len()));
    }
    if self.app_cursor {
      s.push_str("\x1b[?1l");
    }
    s
  }

  /// What sets them again.
  pub fn modes_on(&self) -> String {
    let mut s = String::new();
    for f in &self.keyboard {
      s.push_str(&format!("\x1b[>{f}u"));
    }
    if self.app_cursor {
      s.push_str("\x1b[?1h");
    }
    s
  }

  /// DSR: 5 asks whether the terminal is fine, 6 where the cursor is.
  fn report(&mut self, what: usize, dec: bool) {
    match what {
      5 => self.replies.extend_from_slice(b"\x1b[0n"),
      6 => {
        let row = if self.origin {
          self.y.saturating_sub(self.top)
        } else {
          self.y
        };
        let col = self.x.min(self.cols - 1);
        let q = if dec { "?" } else { "" };
        self.replies.extend_from_slice(
          format!("\x1b[{q}{};{}R", row + 1, col + 1).as_bytes(),
        );
      }
      _ => {}
    }
  }

  fn modes(&mut self, params: &[Vec<u16>], on: bool) {
    for p in params {
      let Some(&mode) = p.first() else { continue };
      match mode {
        1 => {
          self.app_cursor = on;
          let seq = if on { "\x1b[?1h" } else { "\x1b[?1l" };
          self.passthrough.extend_from_slice(seq.as_bytes());
        }
        6 => {
          self.origin = on;
          self.move_to(0, 0);
        }
        7 => self.autowrap = on,
        25 => {
          self.cursor_visible = on;
          self.dirty = true;
        }
        47 | 1047 => self.alternate(on, false),
        1049 => self.alternate(on, true),
        1000 => self.mouse.press = on,
        1002 => self.mouse.drag = on,
        1003 => self.mouse.motion = on,
        1006 => self.mouse.sgr = on,
        2004 => self.bracketed_paste = on,
        _ => {}
      }
    }
  }

  fn alternate(&mut self, on: bool, cursor: bool) {
    if on == self.alt_on {
      return;
    }
    if on {
      if cursor {
        self.save_cursor();
      }
      let saved = self.saved;
      self.alt_on = true;
      self.saved_alt = saved;
      self.alt = Screen::new(self.cols, self.rows);
    } else {
      self.alt_on = false;
      self.alt = Screen::new(self.cols, self.rows);
      if cursor {
        self.restore_cursor();
      }
    }
    self.top = 0;
    self.bottom = self.rows - 1;
    self.pending = false;
    self.dirty = true;
  }

  fn erase_display(&mut self, how: usize) {
    let (x, y) = (self.x.min(self.cols - 1), self.y);
    match how {
      0 => {
        self.blank_cells(y, x, self.cols);
        for row in y + 1..self.rows {
          self.blank_cells(row, 0, self.cols);
        }
      }
      1 => {
        for row in 0..y {
          self.blank_cells(row, 0, self.cols);
        }
        self.blank_cells(y, 0, x + 1);
      }
      2 => {
        // Like many terminals, a cleared screen is kept in the
        // scrollback (up to its last line with text) rather than lost.
        if !self.alt_on {
          let last = self
            .main
            .lines
            .iter()
            .rposition(|l| l.iter().any(|c| *c != Cell::BLANK));
          if let Some(last) = last {
            let max = self.max_history;
            for i in 0..=last {
              let line = self.main.lines[i].clone();
              self.main.keep(line, max);
            }
          }
        }
        for row in 0..self.rows {
          self.blank_cells(row, 0, self.cols);
        }
      }
      3 => {
        self.screen_mut().history.clear();
        self.dirty = true;
      }
      _ => {}
    }
  }

  fn erase_line(&mut self, how: usize) {
    let (x, y) = (self.x.min(self.cols - 1), self.y);
    match how {
      0 => self.blank_cells(y, x, self.cols),
      1 => self.blank_cells(y, 0, x + 1),
      2 => self.blank_cells(y, 0, self.cols),
      _ => {}
    }
  }

  fn insert_chars(&mut self, n: usize) {
    let (x, y, cols) = (self.x.min(self.cols - 1), self.y, self.cols);
    let blank = Cell::blank(self.style);
    let line = &mut self.screen_mut().lines[y];
    let n = n.min(cols - x);
    for _ in 0..n {
      line.pop();
      line.insert(x, blank);
    }
    if line[cols - 1].width == 2 {
      line[cols - 1] = Cell::BLANK;
    }
    self.pending = false;
    self.dirty = true;
  }

  fn delete_chars(&mut self, n: usize) {
    let (x, y, cols) = (self.x.min(self.cols - 1), self.y, self.cols);
    let blank = Cell::blank(self.style);
    let line = &mut self.screen_mut().lines[y];
    let n = n.min(cols - x);
    for _ in 0..n {
      line.remove(x);
      line.push(blank);
    }
    if line[x].is_continuation() {
      line[x] = Cell::BLANK;
    }
    self.pending = false;
    self.dirty = true;
  }

  fn insert_lines(&mut self, n: usize) {
    if self.y < self.top || self.y > self.bottom {
      return;
    }
    let top = self.top;
    self.top = self.y;
    self.scroll_down(n);
    self.top = top;
    self.x = 0;
    self.pending = false;
  }

  fn delete_lines(&mut self, n: usize) {
    if self.y < self.top || self.y > self.bottom {
      return;
    }
    let (top, bottom, cols) = (self.top, self.bottom, self.cols);
    let blank = Cell::blank(self.style);
    let y = self.y;
    let n = n.min(bottom + 1 - y);
    let screen = self.screen_mut();
    for _ in 0..n {
      screen.lines.remove(y);
      screen.lines.insert(bottom, vec![blank; cols]);
    }
    let _ = top;
    self.x = 0;
    self.pending = false;
    self.dirty = true;
  }

  fn sgr(&mut self, params: &[Vec<u16>]) {
    if params.is_empty() {
      self.style = Style::PLAIN;
      return;
    }
    let mut i = 0;
    while i < params.len() {
      let p = &params[i];
      let code = p.first().copied().unwrap_or(0);
      let s = &mut self.style;
      match code {
        0 => *s = Style::PLAIN,
        1 => s.flags |= BOLD,
        2 => s.flags |= DIM,
        3 => s.flags |= ITALIC,
        4 => {
          if p.get(1) == Some(&0) {
            s.flags &= !UNDERLINE;
          } else {
            s.flags |= UNDERLINE;
          }
        }
        5 | 6 => s.flags |= BLINK,
        7 => s.flags |= REVERSE,
        8 => s.flags |= HIDDEN,
        9 => s.flags |= STRIKE,
        21 => s.flags |= UNDERLINE,
        22 => s.flags &= !(BOLD | DIM),
        23 => s.flags &= !ITALIC,
        24 => s.flags &= !UNDERLINE,
        25 => s.flags &= !BLINK,
        27 => s.flags &= !REVERSE,
        28 => s.flags &= !HIDDEN,
        29 => s.flags &= !STRIKE,
        30..=37 => s.fg = Color::Idx((code - 30) as u8),
        39 => s.fg = Color::Default,
        40..=47 => s.bg = Color::Idx((code - 40) as u8),
        49 => s.bg = Color::Default,
        90..=97 => s.fg = Color::Idx((code - 90 + 8) as u8),
        100..=107 => s.bg = Color::Idx((code - 100 + 8) as u8),
        38 | 48 | 58 => {
          let (color, used) = extended_color(params, i);
          i += used;
          match code {
            38 => s.fg = color,
            48 => s.bg = color,
            _ => {}
          }
        }
        _ => {}
      }
      i += 1;
    }
  }

  fn osc(&mut self, buf: &[u8]) {
    let text = String::from_utf8_lossy(buf);
    let (num, rest) = text.split_once(';').unwrap_or((&text, ""));
    match num {
      "0" | "2" => self.title = Some(rest.to_string()),
      // The clipboard, and the questions about the terminal's colours.
      "52" => self.pass_osc(buf),
      "4" | "10" | "11" | "12" if rest.contains('?') => self.pass_osc(buf),
      // The chat's mark of the earlier messages (`crate::past`): the
      // line the cursor is on. A new one replaces the one before, whose
      // line is emptied.
      crate::past::ANCHOR if !self.alt_on => {
        if let Some(token) = rest.strip_prefix("earlier;") {
          self.clear_earlier();
          self.earlier = Some(Earlier {
            line: self.main.pushed + self.y as u64,
            token: token.to_string(),
          });
        }
      }
      _ => {}
    }
  }

  fn pass_osc(&mut self, buf: &[u8]) {
    self.passthrough.extend_from_slice(b"\x1b]");
    self.passthrough.extend_from_slice(buf);
    self.passthrough.extend_from_slice(b"\x1b\\");
  }
}

/// A colour of SGR 38, 48 or 58 starting at `params[i]`, and how many of
/// the following parameters it used (0 in the colon form, where they are
/// sub-parameters).
fn extended_color(params: &[Vec<u16>], i: usize) -> (Color, usize) {
  let p = &params[i];
  let byte = |v: Option<&u16>| v.map_or(0, |&v| v.min(255) as u8);
  if p.len() > 1 {
    return match p[1] {
      5 => (Color::Idx(byte(p.get(2))), 0),
      2 => {
        // 38:2:r:g:b or 38:2:colourspace:r:g:b.
        let rgb = if p.len() >= 6 { &p[3..6] } else { &p[2..] };
        (
          Color::Rgb(byte(rgb.first()), byte(rgb.get(1)), byte(rgb.get(2))),
          0,
        )
      }
      _ => (Color::Default, 0),
    };
  }
  let next = |k: usize| params.get(i + k).and_then(|v| v.first());
  match next(1) {
    Some(5) => (Color::Idx(byte(next(2))), 2),
    Some(2) => (Color::Rgb(byte(next(2)), byte(next(3)), byte(next(4))), 4),
    _ => (Color::Default, 0),
  }
}

/// `1;2:3;;4` as `[[1], [2, 3], [0], [4]]`.
fn parse_params(body: &[u8]) -> Vec<Vec<u16>> {
  let mut out = Vec::new();
  if body.is_empty() {
    return out;
  }
  for group in body.split(|&b| b == b';') {
    let mut sub = Vec::new();
    for part in group.split(|&b| b == b':') {
      let mut v: u16 = 0;
      for &d in part {
        if d.is_ascii_digit() {
          v = v.saturating_mul(10).saturating_add(u16::from(d - b'0'));
        }
      }
      sub.push(v);
    }
    out.push(sub);
  }
  out
}

fn fit_line(line: &mut Vec<Cell>, cols: usize) {
  line.resize(cols, Cell::BLANK);
  if line.last().is_some_and(|c| c.width == 2) {
    *line.last_mut().expect("not empty") = Cell::BLANK;
  }
}

/// The text of a line of cells, trailing blanks cut.
pub fn line_text(line: &[Cell]) -> String {
  let mut s: String = line
    .iter()
    .filter(|c| !c.is_continuation())
    .map(|c| c.ch)
    .collect();
  s.truncate(s.trim_end().len());
  s
}

#[cfg(test)]
mod tests {
  use super::*;

  fn term(cols: usize, rows: usize, input: &str) -> Term {
    let mut t = Term::new(cols, rows);
    t.feed(input.as_bytes());
    t
  }

  fn history(t: &Term) -> Vec<String> {
    (0..t.history_len())
      .map(|i| line_text(t.history_line(i)))
      .collect()
  }

  #[test]
  fn text_wraps_and_scrolls_into_the_history() {
    let t = term(5, 2, "abcdefg\r\nxy\r\nz");
    assert_eq!(t.text(), "xy\nz\n");
    assert_eq!(history(&t), ["abcde", "fg"]);
    assert_eq!(t.pushed(), 2);
  }

  #[test]
  fn the_last_column_waits_before_wrapping() {
    let t = term(3, 2, "abc\r\nd");
    assert_eq!(t.text(), "abc\nd\n");
  }

  #[test]
  fn a_scroll_region_at_the_top_keeps_what_leaves_it() {
    // The chat's layout: rows 1-3 scroll, row 4 is the footer.
    let mut t = term(10, 4, "\x1b[1;3r\x1b[4;1Hfooter\x1b[1;1H");
    t.feed(b"one\r\ntwo\r\nthree\r\nfour\r\nfive");
    assert_eq!(t.text(), "three\nfour\nfive\nfooter\n");
    assert_eq!(history(&t), ["one", "two"]);
    assert_eq!(t.region(), (0, 2));
  }

  /// The chat's layout (rows 1-3 scroll, row 4 is the footer) after a
  /// continued conversation: a header, the line of the earlier messages
  /// with its mark, two questions and answers.
  fn continued() -> Term {
    let mut t = term(20, 4, "\x1b[1;3r\x1b[4;1Hfooter\x1b[1;1H");
    t.feed(b"header\r\n\x1b]7717;earlier;c:5\x07^ 5 earlier\r\n");
    t.feed(b"q1\r\na1\r\nq2\r\na2");
    t
  }

  #[test]
  fn the_earlier_part_goes_in_place_of_its_mark() {
    use super::super::scroll::Viewer;
    let mut t = continued();
    assert_eq!(history(&t), ["header", "^ 5 earlier", "q1"]);
    let mark = t.earlier().cloned().unwrap();
    assert_eq!(mark.token, "c:5");
    assert_eq!(
      line_text(Viewer::line(&t, mark.line).unwrap()),
      "^ 5 earlier"
    );
    // A view scrolled back to `q1` stays on it.
    let mut view = Viewer::default();
    view.sync(&t);
    view.scroll(&t, 1);
    let top = |v: &Viewer, t: &Term| {
      line_text(Viewer::line(t, v.line_at_row(t, 0)).unwrap())
    };
    assert_eq!(top(&view, &t), "q1");
    assert!(!t.put_earlier("c:4", "q0\n"), "not the latest mark");
    let part = "\x1b]7717;earlier;c:2\x07^ 2 earlier\n\nq0\na0\n";
    assert!(t.put_earlier("c:5", part));
    assert_eq!(history(&t), ["header", "^ 2 earlier", "", "q0", "a0", "q1"]);
    view.grew(&t);
    assert_eq!(top(&view, &t), "q1");
    assert_eq!(t.text(), "a1\nq2\na2\nfooter\n");
    // The part's own mark is next; the last part has none.
    let next = t.earlier().cloned().unwrap();
    assert_eq!(next.token, "c:2");
    assert_eq!(
      line_text(Viewer::line(&t, next.line).unwrap()),
      "^ 2 earlier"
    );
    assert!(t.put_earlier("c:2", "q-1\na-1\n"));
    assert_eq!(history(&t), ["header", "q-1", "a-1", "", "q0", "a0", "q1"]);
    assert_eq!(t.earlier(), None);
    assert_eq!(top(&view, &t), "q1", "the view keeps its distance");
  }

  #[test]
  fn a_mark_that_leads_nowhere_is_emptied() {
    let mut t = continued();
    // Another conversation: its mark replaces the one before.
    t.feed(b"\r\n\x1b]7717;earlier;d:9\x07^ 9 earlier\r\nx\r\ny\r\nz");
    assert_eq!(t.earlier().map(|e| e.token.as_str()), Some("d:9"));
    assert!(!history(&t).contains(&"^ 5 earlier".to_string()));
    t.drop_earlier("d:9");
    assert_eq!(t.earlier(), None);
    assert!(!history(&t).contains(&"^ 9 earlier".to_string()));
    // Gone with the scrollback (Ctrl+L).
    let mut t = continued();
    t.feed(b"\x1b[2J\x1b[3J");
    assert_eq!(t.earlier(), None);
  }

  #[test]
  fn a_region_below_the_top_does_not_feed_the_history() {
    let mut t = term(5, 3, "top\x1b[2;3r\x1b[2;1Ha\r\nb\r\nc");
    t.feed(b"");
    assert_eq!(t.text(), "top\nb\nc\n");
    assert!(history(&t).is_empty());
  }

  #[test]
  fn save_and_restore_draw_around_the_output() {
    // What the footer does: draw at the bottom, come back to the output.
    let t = term(10, 3, "out\x1b7\x1b[3;1Hbox\x1b8 more");
    assert_eq!(t.text(), "out more\n\nbox\n");
  }

  #[test]
  fn erasing_and_moving() {
    let t = term(8, 3, "abcdefgh\x1b[1;3H\x1b[K\x1b[2;1Hxyz\x1b[2D\x1b[1P");
    assert_eq!(t.text(), "ab\nxz\n\n");
    let t = term(6, 2, "abcdef\x1b[1;2H\x1b[2@");
    assert_eq!(t.text(), "a  bcd\n\n");
    let t = term(6, 2, "abcdef\x1b[1;2H\x1b[3X");
    assert_eq!(t.text(), "a   ef\n\n");
    let t = term(4, 3, "a\r\nb\r\nc\x1b[2;1H\x1b[L");
    assert_eq!(t.text(), "a\n\nb\n");
    let t = term(4, 3, "a\r\nb\r\nc\x1b[1;1H\x1b[M");
    assert_eq!(t.text(), "b\nc\n\n");
  }

  #[test]
  fn cursor_up_after_a_progress_line_rewrites_it() {
    // What indicatif does with a spinner line.
    let t = term(20, 3, "\x1b[2K\rwait 1\n\x1b[1A\x1b[2K\rwait 2\n");
    assert_eq!(t.text(), "wait 2\n\n\n");
  }

  #[test]
  fn colours_and_effects_are_kept_per_cell() {
    let t = term(
      10,
      1,
      "\x1b[1;31ma\x1b[38;2;1;2;3mb\x1b[0;48;5;42mc\x1b[0md",
    );
    let l = t.line(0);
    assert_eq!(l[0].style, Style::PLAIN.fg(Color::Idx(1)).with(BOLD));
    assert_eq!(l[1].style, Style::PLAIN.fg(Color::Rgb(1, 2, 3)).with(BOLD));
    assert_eq!(l[2].style, Style::PLAIN.bg(Color::Idx(42)));
    assert_eq!(l[3].style, Style::PLAIN);
    let t = term(4, 1, "\x1b[38:2::9:8:7mx\x1b[22;2;4:0my");
    assert_eq!(t.line(0)[0].style.fg, Color::Rgb(9, 8, 7));
    assert_eq!(t.line(0)[1].style.flags, DIM);
  }

  #[test]
  fn wide_characters_and_utf8() {
    let t = term(5, 2, "ü你好x");
    assert_eq!(t.text(), "ü你好\nx\n");
    assert!(t.line(0)[2].is_continuation());
    // Split across two reads.
    let mut t = Term::new(5, 1);
    t.feed(&"你".as_bytes()[..2]);
    t.feed(&"你".as_bytes()[2..]);
    assert_eq!(t.text(), "你\n");
  }

  #[test]
  fn the_alternate_screen_comes_and_goes() {
    let mut t = term(10, 3, "main\x1b[?1049h\x1b[H\x1b[2Jview");
    assert!(t.alt_screen());
    assert_eq!(t.text(), "view\n\n\n");
    t.feed(b"\x1b[?1049l");
    assert!(!t.alt_screen());
    assert_eq!(t.text(), "main\n\n\n");
    assert_eq!(t.cursor(), (4, 0));
  }

  #[test]
  fn the_alternate_screen_has_a_history_of_its_own() {
    let mut t = term(5, 2, "a\r\nb\x1b[?1049h\x1b[H1\r\n2\r\n3");
    assert_eq!(history(&t), ["1"]);
    t.feed(b"\x1b[?1049l");
    assert!(history(&t).is_empty());
  }

  #[test]
  fn questions_about_the_cursor_are_answered_and_others_passed_on() {
    let mut t = term(10, 5, "\x1b[3;4H\x1b[6n\x1b[?u\x1b[c\x1b[>1u");
    assert_eq!(t.take_replies(), b"\x1b[3;4R");
    assert_eq!(t.take_passthrough(), b"\x1b[?u\x1b[c\x1b[>1u");
    assert_eq!(t.keyboard, [1]);
    t.feed(b"\x1b[>3u\x1b[<u");
    assert_eq!(t.keyboard, [1]);
    t.feed(b"\x1b[<5u");
    assert!(t.keyboard.is_empty());
    let _ = t.take_passthrough();
    t.feed(b"\x1b]52;c;aGk=\x07\x1b]11;?\x1b\\\x1b]2;title\x07");
    assert_eq!(t.take_passthrough(), b"\x1b]52;c;aGk=\x1b\\\x1b]11;?\x1b\\");
    assert_eq!(t.title.as_deref(), Some("title"));
  }

  #[test]
  fn modes_are_tracked() {
    let t = term(4, 2, "\x1b[?1000h\x1b[?1006h\x1b[?2004h\x1b[?25l");
    assert!(t.mouse.press && t.mouse.sgr && !t.mouse.motion);
    assert!(t.bracketed_paste && !t.cursor_visible);
    let mut t = term(4, 2, "\x1b[?1h");
    assert!(t.app_cursor);
    assert_eq!(t.take_passthrough(), b"\x1b[?1h");
  }

  #[test]
  fn pictures_and_links_are_skipped() {
    let t = term(
      20,
      1,
      "a\x1b_Gf=100;AAAA\x1b\\b\x1bPq#0;2;0;0;0~-\x1b\\c\
       \x1b]8;;http://x\x1b\\d\x1b]8;;\x1b\\",
    );
    assert_eq!(t.text(), "abcd\n");
  }

  #[test]
  fn shrinking_keeps_the_cursor_row_and_drops_blank_rows_first() {
    let mut t = term(10, 5, "one\r\ntwo\r\nthree");
    t.resize(10, 3);
    assert_eq!(t.text(), "one\ntwo\nthree\n");
    t.resize(10, 2);
    assert_eq!(t.text(), "two\nthree\n");
    assert_eq!(history(&t), ["one"]);
    assert_eq!(t.cursor(), (5, 1));
    t.resize(4, 3);
    assert_eq!(t.text(), "two\nthre\n\n");
  }

  /// The chat keeps its input box below a scroll region. The side pane
  /// opening or closing resizes its screen; output that comes before
  /// the chat has drawn the box anew must stay in the region, never land
  /// in the rows of the box (they showed transcript text in the helper
  /// rows and lost the box's borders).
  #[test]
  fn a_resize_keeps_the_scroll_region_so_output_stays_above_the_box() {
    // Ten rows: output in rows 1 to 7, the box in rows 8 to 10.
    let mut t = term(30, 10, "\x1b[1;7r\x1b[8;1H BOX TOP\r\n BOX\r\n STATUS");
    t.feed(b"\x1b[7;1H");
    let footer = |t: &Term| -> Vec<String> {
      (7..10).map(|y| line_text(t.line(y))).collect()
    };
    for (cols, rows) in [(20, 10), (30, 10), (25, 10)] {
      t.resize(cols, rows);
      t.feed(b" more output\r\n more\r\n and more\r\n");
      assert_eq!(footer(&t), [" BOX TOP", " BOX", " STATUS"], "{cols}x{rows}");
      assert_eq!(t.region(), (0, 6), "{cols}x{rows}");
    }
    // Fewer rows: the box moves up with the rows that leave at the top,
    // and so does the region.
    t.resize(25, 8);
    t.feed(b" after\r\n after\r\n");
    let footer: Vec<String> = (5..8).map(|y| line_text(t.line(y))).collect();
    assert_eq!(footer, [" BOX TOP", " BOX", " STATUS"]);
    assert_eq!(t.region(), (0, 4));
    // A region of the whole screen stays the whole screen.
    let mut t = term(10, 5, "a");
    t.resize(12, 7);
    assert_eq!(t.region(), (0, 6));
  }

  /// A line that is longer than the screen (it was laid out for a wider
  /// pane just before the side pane opened) goes on in the next row
  /// under its own text, not in the margin.
  #[test]
  fn a_line_wrapped_by_the_terminal_keeps_its_indent() {
    let t = term(12, 4, "   one two three four\r\nnext");
    assert_eq!(t.text(), "   one two t\n   hree four\nnext\n\n");
    // Without an indent (or all of it blank), as before.
    let t = term(6, 3, "abcdefgh");
    assert_eq!(t.text(), "abcdef\ngh\n\n");
    let t = term(6, 3, "         x");
    assert_eq!(t.text(), "\n   x\n\n");
  }

  /// indicatif draws its lines (a running command and the last lines of
  /// its output) by padding each line with spaces to the width and
  /// letting the wrap start the next one. Each must start in the first
  /// column: under the indent, every redraw drifted to the right, wrapped
  /// once more than indicatif counted, and left a copy of the lines in
  /// the conversation.
  #[test]
  fn lines_padded_to_the_edge_wrap_to_the_first_column() {
    let pad = |s: &str| format!("{s:<12}");
    let lines = [pad(" * running"), pad("     out 1"), pad("     out 2")];
    let mut t = term(12, 5, &lines.concat());
    assert_eq!(
      t.text(),
      " * running\n     out 1\n     out 2\n\n\n",
      "{:?}",
      t.text()
    );
    // The next frame: up two rows, back to the start, the same again.
    t.feed(format!("\x1b[2A\r{}", lines.concat()).as_bytes());
    assert_eq!(t.text(), " * running\n     out 1\n     out 2\n\n\n");
    // A wide character that does not fit after the padding wraps the
    // same way; after text, it keeps the indent.
    let t = term(7, 3, "  ab  \u{4e00}x");
    assert_eq!(t.text(), "  ab\n\u{4e00}x\n\n");
    let t = term(6, 3, "  abc\u{4e00}x");
    assert_eq!(t.text(), "  abc\n  \u{4e00}x\n\n");
    // A line too long for the screen that breaks after a word keeps its
    // indent too (one blank is the space between two words), also where
    // the row ends in blanks written before (the screen got narrower).
    let t = term(10, 3, "   one tw three");
    assert_eq!(t.text(), "   one tw\n   three\n\n");
    let mut t = term(20, 3, "   one   two");
    t.resize(9, 3);
    t.feed(b" x");
    assert_eq!(t.text(), "   one\n   x\n\n");
  }

  #[test]
  fn clearing_the_screen_keeps_it_in_the_history() {
    let t = term(5, 3, "a\r\nb\x1b[2J\x1b[Hc");
    assert_eq!(history(&t), ["a", "b"]);
    assert_eq!(t.text(), "c\n\n\n");
    let t = term(5, 3, "a\r\nb\r\nc\r\nd\x1b[3J");
    assert!(history(&t).is_empty());
  }

  #[test]
  fn reverse_index_at_the_top_scrolls_down() {
    let t = term(3, 3, "a\r\nb\x1b[H\x1bMz");
    assert_eq!(t.text(), "z\na\nb\n");
  }

  #[test]
  fn tabs_backspace_and_controls_inside_sequences() {
    let t = term(20, 1, "a\tb\x08c\x1b[1\r;5Hx");
    assert_eq!(t.text(), "a   x   c\n");
  }
}
