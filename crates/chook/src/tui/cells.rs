//! The footer as a grid of cells, and the bytes that turn one frame into
//! the next: only the cells that changed are written, so typing a letter
//! costs a few dozen bytes instead of a whole box.

use unicode_width::UnicodeWidthChar;

const RESET: &str = "\x1b[0m";
const REVERSE: &str = "\x1b[7m";

/// One terminal cell: its character and the escape sequences in effect.
/// The right half of a wide character is a cell with an empty `text`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Cell {
  pub text: String,
  pub style: String,
}

/// Splits a line of styled text into cells.
pub fn cells(line: &str) -> Vec<Cell> {
  let mut out = Vec::new();
  let mut style = String::new();
  let mut chars = line.chars().peekable();
  while let Some(c) = chars.next() {
    if c == '\x1b' {
      let mut seq = String::from(c);
      if chars.peek() == Some(&'[') {
        seq.push(chars.next().expect("peeked"));
        for d in chars.by_ref() {
          seq.push(d);
          if ('@'..='~').contains(&d) {
            break;
          }
        }
      } else if let Some(d) = chars.next() {
        seq.push(d);
      }
      if seq == RESET {
        style.clear();
      } else if seq.ends_with('m') {
        style.push_str(&seq);
      }
      continue;
    }
    let w = c.width().unwrap_or(0);
    if w == 0 {
      // A combining mark joins the cell before it.
      if let Some(last) = out.last_mut() {
        let last: &mut Cell = last;
        last.text.push(c);
      }
      continue;
    }
    out.push(Cell {
      text: c.to_string(),
      style: style.clone(),
    });
    if w == 2 {
      out.push(Cell {
        text: String::new(),
        style: style.clone(),
      });
    }
  }
  out
}

/// Shows the cursor as a reversed cell at `col` (a space past the end).
pub fn put_cursor(row: &mut Vec<Cell>, col: usize) {
  while row.len() <= col {
    row.push(Cell {
      text: " ".into(),
      style: String::new(),
    });
  }
  // On the right half of a wide character, reverse the whole character.
  let col = if row[col].text.is_empty() && col > 0 {
    col - 1
  } else {
    col
  };
  row[col].style.push_str(REVERSE);
  if row.get(col + 1).is_some_and(|c| c.text.is_empty()) {
    row[col + 1].style.push_str(REVERSE);
  }
}

/// Unchanged cells between two changes that are rewritten anyway rather
/// than jumped over (a jump costs about as much).
const JOIN: usize = 4;

/// The bytes that turn row `old` into row `new` on screen row `y` (0
/// based); empty when nothing changed.
pub fn diff_row(y: usize, old: &[Cell], new: &[Cell]) -> String {
  let len = old.len().max(new.len());
  let blank = Cell::default();
  let changed =
    |i: usize| old.get(i).unwrap_or(&blank) != new.get(i).unwrap_or(&blank);
  let mut out = String::new();
  let mut i = 0;
  while i < len {
    if !changed(i) {
      i += 1;
      continue;
    }
    // A run of changes, with short unchanged stretches included.
    let mut start = i;
    let mut end = i + 1;
    let mut j = end;
    while j < len && j - end <= JOIN {
      if changed(j) {
        end = j + 1;
      }
      j += 1;
    }
    // Never start on the right half of a wide character.
    while start > 0 && new.get(start).is_some_and(|c| c.text.is_empty()) {
      start -= 1;
    }
    out.push_str(&format!("\x1b[{};{}H", y + 1, start + 1));
    let mut style = None::<&str>;
    let mut clear_rest = false;
    for k in start..end {
      match new.get(k) {
        Some(cell) => {
          if style != Some(cell.style.as_str()) {
            out.push_str(RESET);
            out.push_str(&cell.style);
            style = Some(&cell.style);
          }
          out.push_str(&cell.text);
        }
        None => {
          clear_rest = true;
          break;
        }
      }
    }
    out.push_str(RESET);
    if clear_rest {
      out.push_str("\x1b[K");
      break;
    }
    i = end;
  }
  out
}

#[cfg(test)]
mod tests {
  use super::*;

  fn text(row: &[Cell]) -> String {
    row.iter().map(|c| c.text.as_str()).collect()
  }

  #[test]
  fn cells_keep_styles_and_widths() {
    let row = cells("a\x1b[1mb\x1b[0m你");
    assert_eq!(text(&row), "ab你");
    assert_eq!(row.len(), 4);
    assert_eq!(row[1].style, "\x1b[1m");
    assert_eq!(row[2].style, "");
    assert!(row[3].text.is_empty(), "right half of the wide character");
  }

  #[test]
  fn one_new_letter_writes_one_cell() {
    let old = cells(" │ > hello  │");
    let new = cells(" │ > hellox │");
    assert_eq!(diff_row(4, &old, &new), "\x1b[5;11H\x1b[0mx\x1b[0m");
    assert_eq!(diff_row(4, &old, &old), "");
  }

  #[test]
  fn nearby_changes_are_joined_and_far_ones_jumped() {
    let old = cells("abcdefghijklmnopqrst");
    let new = cells("Xbcdefghijklmnopqrs!");
    let d = diff_row(0, &old, &new);
    assert_eq!(d, "\x1b[1;1H\x1b[0mX\x1b[0m\x1b[1;20H\x1b[0m!\x1b[0m");
    let new = cells("XbYdefghijklmnopqrst");
    assert_eq!(diff_row(0, &old, &new), "\x1b[1;1H\x1b[0mXbY\x1b[0m");
  }

  #[test]
  fn shorter_rows_clear_the_rest() {
    let d = diff_row(1, &cells("hello world"), &cells("hello"));
    assert_eq!(d, "\x1b[2;6H\x1b[0m\x1b[K");
  }

  #[test]
  fn the_cursor_is_a_reversed_cell() {
    let mut row = cells("ab");
    put_cursor(&mut row, 1);
    assert_eq!(row[1].style, REVERSE);
    put_cursor(&mut row, 4);
    assert_eq!(text(&row), "ab   ");
    let mut wide = cells("你");
    put_cursor(&mut wide, 1);
    assert_eq!(wide[0].style, REVERSE);
    assert_eq!(wide[1].style, REVERSE);
    // Moving the cursor rewrites just the two cells involved.
    let mut a = cells("hello");
    let mut b = cells("hello");
    put_cursor(&mut a, 2);
    put_cursor(&mut b, 3);
    assert_eq!(
      diff_row(0, &a, &b),
      format!("\x1b[1;3H\x1b[0ml{RESET}{REVERSE}l\x1b[0m")
    );
  }
}
