//! The whole screen as a grid of cells, and the bytes that turn one frame
//! into the next. Like the footer's cells (`tui/cells.rs`), only what
//! changed is written; here a cell keeps its style as data rather than as
//! escape sequences, because the full screen and the conversation's
//! scrollback hold far more cells than the footer.

use unicode_width::UnicodeWidthChar;

/// A colour as the terminal was told it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Color {
  #[default]
  Default,
  /// One of the 256 indexed colours (0 to 15 are the terminal's own).
  Idx(u8),
  Rgb(u8, u8, u8),
}

pub const BOLD: u16 = 1;
pub const DIM: u16 = 1 << 1;
pub const ITALIC: u16 = 1 << 2;
pub const UNDERLINE: u16 = 1 << 3;
pub const BLINK: u16 = 1 << 4;
pub const REVERSE: u16 = 1 << 5;
pub const HIDDEN: u16 = 1 << 6;
pub const STRIKE: u16 = 1 << 7;

/// How a cell looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Style {
  pub fg: Color,
  pub bg: Color,
  pub flags: u16,
}

impl Style {
  pub const PLAIN: Style = Style {
    fg: Color::Default,
    bg: Color::Default,
    flags: 0,
  };

  #[cfg(test)]
  pub fn fg(mut self, c: Color) -> Style {
    self.fg = c;
    self
  }

  #[cfg(test)]
  pub fn bg(mut self, c: Color) -> Style {
    self.bg = c;
    self
  }

  pub fn with(mut self, flags: u16) -> Style {
    self.flags |= flags;
    self
  }

  /// The style of a theme's role (an `anstyle` style); without colours
  /// only the reverse and bold effects are kept, which carry meaning
  /// (a selection, a heading) also in plain text.
  pub fn from_anstyle(s: anstyle::Style, colors: bool) -> Style {
    use anstyle::Effects;
    let e = s.get_effects();
    let mut flags = 0;
    let pairs = [
      (Effects::BOLD, BOLD),
      (Effects::DIMMED, DIM),
      (Effects::ITALIC, ITALIC),
      (Effects::UNDERLINE, UNDERLINE),
      (Effects::BLINK, BLINK),
      (Effects::INVERT, REVERSE),
      (Effects::HIDDEN, HIDDEN),
      (Effects::STRIKETHROUGH, STRIKE),
    ];
    for (effect, flag) in pairs {
      if e.contains(effect) {
        flags |= flag;
      }
    }
    if !colors {
      return Style {
        flags: flags & (BOLD | REVERSE),
        ..Style::PLAIN
      };
    }
    let color = |c: Option<anstyle::Color>| match c {
      None => Color::Default,
      Some(anstyle::Color::Ansi(a)) => Color::Idx(a as u8),
      Some(anstyle::Color::Ansi256(a)) => Color::Idx(a.0),
      Some(anstyle::Color::Rgb(rgb)) => Color::Rgb(rgb.0, rgb.1, rgb.2),
    };
    Style {
      fg: color(s.get_fg_color()),
      bg: color(s.get_bg_color()),
      flags,
    }
  }

  /// The SGR sequence that sets exactly this style (from a reset).
  pub fn sgr(&self) -> String {
    let mut s = String::from("\x1b[0");
    let codes = [
      (BOLD, "1"),
      (DIM, "2"),
      (ITALIC, "3"),
      (UNDERLINE, "4"),
      (BLINK, "5"),
      (REVERSE, "7"),
      (HIDDEN, "8"),
      (STRIKE, "9"),
    ];
    for (flag, code) in codes {
      if self.flags & flag != 0 {
        s.push(';');
        s.push_str(code);
      }
    }
    push_color(&mut s, self.fg, 30);
    push_color(&mut s, self.bg, 40);
    s.push('m');
    s
  }
}

fn push_color(s: &mut String, c: Color, base: u8) {
  match c {
    Color::Default => {}
    Color::Idx(i) if i < 8 => s.push_str(&format!(";{}", base + i)),
    Color::Idx(i) if i < 16 => s.push_str(&format!(";{}", base + 60 + i - 8)),
    Color::Idx(i) => s.push_str(&format!(";{};5;{i}", base + 8)),
    Color::Rgb(r, g, b) => {
      s.push_str(&format!(";{};2;{r};{g};{b}", base + 8));
    }
  }
}

/// One cell: a character, how many columns it takes (2 for a wide one,
/// whose right half is a cell of width 0), and its style.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Cell {
  pub ch: char,
  pub width: u8,
  pub style: Style,
}

impl Default for Cell {
  fn default() -> Cell {
    Cell::BLANK
  }
}

impl Cell {
  pub const BLANK: Cell = Cell {
    ch: ' ',
    width: 1,
    style: Style::PLAIN,
  };

  /// A blank cell with a background (erasing keeps the background).
  pub fn blank(style: Style) -> Cell {
    Cell {
      ch: ' ',
      width: 1,
      style: Style {
        fg: Color::Default,
        bg: style.bg,
        flags: 0,
      },
    }
  }

  /// The right half of a wide character.
  pub fn is_continuation(&self) -> bool {
    self.width == 0
  }
}

/// The columns `c` takes on a terminal: 0 for combining marks and
/// control characters.
pub fn char_width(c: char) -> usize {
  c.width().unwrap_or(0)
}

/// The columns `text` takes.
pub fn text_width(text: &str) -> usize {
  text.chars().map(char_width).sum()
}

/// A rectangle of the screen, in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
  pub x: usize,
  pub y: usize,
  pub w: usize,
  pub h: usize,
}

impl Rect {
  pub fn new(x: usize, y: usize, w: usize, h: usize) -> Rect {
    Rect { x, y, w, h }
  }

  pub fn contains(&self, x: usize, y: usize) -> bool {
    x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
  }

  pub fn bottom(&self) -> usize {
    self.y + self.h
  }

  pub fn right(&self) -> usize {
    self.x + self.w
  }

  /// The inside of a frame around this rectangle.
  pub fn inner(&self) -> Rect {
    Rect {
      x: self.x + 1,
      y: self.y + 1,
      w: self.w.saturating_sub(2),
      h: self.h.saturating_sub(2),
    }
  }
}

/// A frame of the whole screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Grid {
  pub w: usize,
  pub h: usize,
  cells: Vec<Cell>,
}

impl Grid {
  pub fn new(w: usize, h: usize) -> Grid {
    Grid {
      w,
      h,
      cells: vec![Cell::BLANK; w * h],
    }
  }

  #[cfg(test)]
  pub fn get(&self, x: usize, y: usize) -> Option<&Cell> {
    if x < self.w && y < self.h {
      self.cells.get(y * self.w + x)
    } else {
      None
    }
  }

  pub fn row(&self, y: usize) -> &[Cell] {
    &self.cells[y * self.w..(y + 1) * self.w]
  }

  /// Sets one cell; a wide character also takes the cell to its right,
  /// and is not drawn when that is outside `clip`.
  pub fn set(&mut self, x: usize, y: usize, cell: Cell) {
    if x >= self.w || y >= self.h {
      return;
    }
    let i = y * self.w + x;
    // Writing over half of a wide character blanks its other half.
    if self.cells[i].width == 2 && x + 1 < self.w {
      self.cells[i + 1] = Cell::BLANK;
    }
    if self.cells[i].is_continuation() && x > 0 {
      self.cells[i - 1] = Cell::BLANK;
    }
    self.cells[i] = cell;
    if cell.width == 2 {
      if x + 1 < self.w {
        if self.cells[i + 1].width == 2 && x + 2 < self.w {
          self.cells[i + 2] = Cell::BLANK;
        }
        self.cells[i + 1] = Cell {
          ch: ' ',
          width: 0,
          style: cell.style,
        };
      } else {
        self.cells[i] = Cell {
          ch: ' ',
          width: 1,
          style: cell.style,
        };
      }
    }
  }

  /// Fills `r` with blanks in `style`.
  pub fn fill(&mut self, r: Rect, style: Style) {
    for y in r.y..r.bottom().min(self.h) {
      for x in r.x..r.right().min(self.w) {
        self.set(
          x,
          y,
          Cell {
            ch: ' ',
            width: 1,
            style,
          },
        );
      }
    }
  }

  /// Applies `f` to the style of every cell in `r`.
  pub fn restyle(&mut self, r: Rect, f: impl Fn(Style) -> Style) {
    for y in r.y..r.bottom().min(self.h) {
      for x in r.x..r.right().min(self.w) {
        let c = &mut self.cells[y * self.w + x];
        c.style = f(c.style);
      }
    }
  }

  /// Writes `text` at (`x`, `y`) in `style`, at most `max` columns;
  /// returns the columns written. Control characters are left out.
  pub fn text(
    &mut self,
    x: usize,
    y: usize,
    text: &str,
    style: Style,
    max: usize,
  ) -> usize {
    let mut col = 0;
    for ch in text.chars() {
      let w = char_width(ch);
      if w == 0 {
        continue;
      }
      if col + w > max {
        break;
      }
      self.set(
        x + col,
        y,
        Cell {
          ch,
          width: w as u8,
          style,
        },
      );
      col += w;
    }
    col
  }

  /// The text of row `y` from `x0` to `x1` (exclusive), trailing blanks
  /// kept.
  #[cfg(test)]
  pub fn text_of(&self, y: usize, x0: usize, x1: usize) -> String {
    let mut s = String::new();
    for x in x0..x1.min(self.w) {
      let c = self.cells[y * self.w + x];
      if !c.is_continuation() {
        s.push(c.ch);
      }
    }
    s
  }

  /// The screen as plain text, one line per row, trailing blanks cut:
  /// what the snapshot tests compare.
  #[cfg(test)]
  pub fn plain(&self) -> String {
    let mut out = String::new();
    for y in 0..self.h {
      out.push_str(self.text_of(y, 0, self.w).trim_end());
      out.push('\n');
    }
    out
  }
}

/// Unchanged cells between two changes that are rewritten anyway rather
/// than jumped over.
const JOIN: usize = 4;

/// The bytes that turn `old` into `new` on the terminal; everything when
/// `old` is None or of another size. The cursor is left wherever the
/// last write put it.
pub fn diff(old: Option<&Grid>, new: &Grid) -> String {
  let mut out = String::new();
  let old = old.filter(|o| o.w == new.w && o.h == new.h);
  if old.is_none() {
    out.push_str("\x1b[0m\x1b[2J");
  }
  let mut style: Option<Style> = None;
  for y in 0..new.h {
    let row = new.row(y);
    let before = old.map(|o| o.row(y));
    let changed = |i: usize| match before {
      Some(b) => b[i] != row[i],
      None => true,
    };
    let mut i = 0;
    while i < new.w {
      if !changed(i) {
        i += 1;
        continue;
      }
      let mut start = i;
      let mut end = i + 1;
      let mut j = end;
      while j < new.w && j - end <= JOIN {
        if changed(j) {
          end = j + 1;
        }
        j += 1;
      }
      // Never start on the right half of a wide character, and finish
      // a wide character that the run cuts in half.
      while start > 0 && row[start].is_continuation() {
        start -= 1;
      }
      if end < new.w && row[end].is_continuation() {
        end += 1;
      }
      out.push_str(&format!("\x1b[{};{}H", y + 1, start + 1));
      for cell in &row[start..end] {
        if cell.is_continuation() {
          continue;
        }
        if style != Some(cell.style) {
          out.push_str(&cell.style.sgr());
          style = Some(cell.style);
        }
        out.push(cell.ch);
      }
      i = end;
    }
  }
  if style.is_some() {
    out.push_str("\x1b[0m");
  }
  out
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn styles_turn_into_sgr() {
    assert_eq!(Style::PLAIN.sgr(), "\x1b[0m");
    let s = Style::PLAIN
      .fg(Color::Idx(1))
      .bg(Color::Rgb(1, 2, 3))
      .with(BOLD | REVERSE);
    assert_eq!(s.sgr(), "\x1b[0;1;7;31;48;2;1;2;3m");
    assert_eq!(Style::PLAIN.fg(Color::Idx(9)).sgr(), "\x1b[0;91m");
    assert_eq!(Style::PLAIN.bg(Color::Idx(200)).sgr(), "\x1b[0;48;5;200m");
  }

  #[test]
  fn anstyle_roles_convert_and_lose_colour_without_colours() {
    let s = anstyle::Style::new()
      .fg_color(Some(anstyle::Color::Rgb(anstyle::RgbColor(9, 8, 7))))
      .effects(anstyle::Effects::BOLD | anstyle::Effects::DIMMED);
    let c = Style::from_anstyle(s, true);
    assert_eq!(c.fg, Color::Rgb(9, 8, 7));
    assert_eq!(c.flags, BOLD | DIM);
    let plain = Style::from_anstyle(s, false);
    assert_eq!(plain, Style::PLAIN.with(BOLD));
  }

  #[test]
  fn text_is_clipped_and_wide_characters_take_two_cells() {
    let mut g = Grid::new(6, 2);
    assert_eq!(g.text(0, 0, "a你b", Style::PLAIN, 6), 4);
    assert_eq!(g.get(1, 0).unwrap().ch, '你');
    assert!(g.get(2, 0).unwrap().is_continuation());
    assert_eq!(g.text(0, 1, "abc你", Style::PLAIN, 4), 3);
    assert_eq!(g.plain(), "a你b\nabc\n");
    // Overwriting half of a wide character blanks the other half.
    g.set(2, 0, Cell::BLANK);
    assert_eq!(g.plain(), "a  b\nabc\n");
  }

  #[test]
  fn a_wide_character_in_the_last_column_becomes_a_blank() {
    let mut g = Grid::new(3, 1);
    g.text(0, 0, "ab", Style::PLAIN, 3);
    g.set(
      2,
      0,
      Cell {
        ch: '你',
        width: 2,
        style: Style::PLAIN,
      },
    );
    assert_eq!(g.plain(), "ab\n");
  }

  #[test]
  fn diff_writes_only_changed_runs() {
    let mut a = Grid::new(20, 2);
    a.text(0, 0, "hello world", Style::PLAIN, 20);
    let mut b = a.clone();
    b.text(6, 0, "W", Style::PLAIN, 20);
    assert_eq!(diff(Some(&a), &b), "\x1b[1;7H\x1b[0mW\x1b[0m");
    assert_eq!(diff(Some(&a), &a), "");
    // Another size: everything, from a cleared screen.
    let small = Grid::new(3, 1);
    let all = diff(Some(&a), &small);
    assert!(all.starts_with("\x1b[0m\x1b[2J"), "{all:?}");
  }

  #[test]
  fn diff_never_splits_a_wide_character() {
    let mut a = Grid::new(6, 1);
    a.text(0, 0, "ab你d", Style::PLAIN, 6);
    let mut b = a.clone();
    b.restyle(Rect::new(3, 0, 1, 1), |s| s.with(BOLD));
    let d = diff(Some(&a), &b);
    assert!(d.starts_with("\x1b[1;3H"), "{d:?}");
    assert!(d.contains('你'), "{d:?}");
  }

  #[test]
  fn rects_know_their_inside() {
    let r = Rect::new(2, 3, 10, 5);
    assert!(r.contains(2, 3) && r.contains(11, 7));
    assert!(!r.contains(12, 3) && !r.contains(2, 8));
    assert_eq!(r.inner(), Rect::new(3, 4, 8, 3));
  }
}
