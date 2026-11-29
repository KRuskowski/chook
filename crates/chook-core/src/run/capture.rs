//! What a command printed: kept as its first and its last bytes, with the
//! count of everything, so that a command printing gigabytes costs a
//! fixed amount of memory. Colour and cursor codes are taken out on the
//! way in (the model does not need them, and neither client draws them).

/// Bytes kept from the start of the output.
pub const HEAD: usize = 64 * 1024;
/// Bytes kept from the end of the output.
pub const TAIL: usize = 192 * 1024;

/// The output of one command (stdout and stderr together, in the order
/// they came).
#[derive(Debug, Default, Clone)]
pub struct Capture {
  head: String,
  /// The last bytes, starting at byte `tail_start` of the whole output.
  tail: String,
  tail_start: u64,
  /// Bytes of the whole output (after the codes were taken out).
  total: u64,
  /// Lines of the whole output.
  lines: u64,
  /// The start of an escape sequence cut off at the end of a chunk.
  partial: String,
}

impl Capture {
  /// Adds `text`; `skipped` bytes the runner did not forward came before
  /// it. Returns the text as added (codes taken out).
  pub fn push(&mut self, text: &str, skipped: u64) -> String {
    let mut input = std::mem::take(&mut self.partial);
    input.push_str(text);
    let (clean, rest) = strip_codes(&input);
    self.partial = rest;
    if skipped > 0 {
      self.total += skipped;
      // What was skipped lies between head and tail: the tail starts anew.
      self.tail.clear();
      self.tail_start = self.total;
    }
    self.lines += clean.matches('\n').count() as u64;
    let mut rest: &str = &clean;
    if self.total < HEAD as u64 {
      let room = HEAD - self.total as usize;
      let take = floor_char(rest, room.min(rest.len()));
      self.head.push_str(&rest[..take]);
      self.total += take as u64;
      rest = &rest[take..];
      self.tail_start = self.total;
    }
    if !rest.is_empty() {
      self.tail.push_str(rest);
      self.total += rest.len() as u64;
      if self.tail.len() > TAIL {
        let cut = ceil_char(&self.tail, self.tail.len() - TAIL);
        self.tail.drain(..cut);
        self.tail_start += cut as u64;
      }
    }
    clean
  }

  /// Bytes of the whole output.
  pub fn total(&self) -> u64 {
    self.total
  }

  /// Lines of the whole output (a last line without a newline counts).
  pub fn lines(&self) -> u64 {
    let open = !self.tail.is_empty() && !self.tail.ends_with('\n')
      || self.tail.is_empty()
        && !self.head.is_empty()
        && !self.head.ends_with('\n');
    self.lines + u64::from(open)
  }

  /// Everything kept, with a note where bytes are missing.
  pub fn text(&self) -> String {
    self.window(0, usize::MAX / 4, usize::MAX / 4)
  }

  /// The output from byte `since` on, at most `head + tail` bytes of it:
  /// its first `head` and last `tail` bytes with a note in between when
  /// it is longer, and a note in front where the start of it is no longer
  /// kept.
  pub fn window(&self, since: u64, head: usize, tail: usize) -> String {
    let since = since.min(self.total);
    // The kept pieces as (start offset, text).
    let pieces = [(0u64, self.head.as_str()), (self.tail_start, &self.tail)];
    let mut parts: Vec<(u64, &str)> = Vec::new();
    for (start, text) in pieces {
      let end = start + text.len() as u64;
      if end <= since || text.is_empty() {
        continue;
      }
      let from = since.saturating_sub(start) as usize;
      let from = ceil_char(text, from);
      parts.push((start + from as u64, &text[from..]));
    }
    let mut out = String::new();
    let mut at = since;
    let wanted: usize = parts.iter().map(|(_, t)| t.len()).sum();
    let long = wanted > head.saturating_add(tail);
    let mut budget_head = if long { head } else { usize::MAX };
    let tail_from = if long {
      self.total.saturating_sub(tail as u64)
    } else {
      0
    };
    let mut left_out = 0u64;
    for (start, text) in parts {
      if start > at {
        left_out += start - at;
      }
      // The part of this piece before tail_from goes to the head budget.
      let split = if tail_from > start {
        ((tail_from - start) as usize).min(text.len())
      } else {
        0
      };
      let split = ceil_char(text, split);
      let (front, back) = text.split_at(split);
      let take = floor_char(front, budget_head.min(front.len()));
      if left_out > 0 && take > 0 {
        out.push_str(&gap(left_out));
        left_out = 0;
      }
      out.push_str(&front[..take]);
      budget_head = budget_head.saturating_sub(take);
      left_out += (front.len() - take) as u64;
      if !back.is_empty() {
        if left_out > 0 {
          out.push_str(&gap(left_out));
          left_out = 0;
        }
        out.push_str(back);
      }
      at = start + text.len() as u64;
    }
    if at < self.total {
      left_out += self.total - at;
    }
    if left_out > 0 {
      out.push_str(&gap(left_out));
    }
    out
  }

  /// The last `n` lines kept, for a live view.
  pub fn last_lines(&self, n: usize) -> Vec<String> {
    let source = if self.tail.is_empty() {
      &self.head
    } else {
      &self.tail
    };
    let mut lines: Vec<String> = source
      .trim_end_matches('\n')
      .rsplit('\n')
      .take(n)
      .map(str::to_string)
      .collect();
    lines.reverse();
    if lines.len() == 1 && lines[0].is_empty() {
      lines.clear();
    }
    lines
  }
}

/// The note for bytes that are not shown.
fn gap(bytes: u64) -> String {
  format!("\n[… {} left out …]\n", size(bytes))
}

/// `512 bytes`, `3.4 KB`, `12 MB`.
pub fn size(bytes: u64) -> String {
  match bytes {
    b if b < 1000 => format!("{b} bytes"),
    b if b < 1_000_000 => format!("{:.1} KB", b as f64 / 1000.0),
    b => format!("{:.1} MB", b as f64 / 1_000_000.0),
  }
}

/// The largest char boundary at or below `i`.
fn floor_char(s: &str, i: usize) -> usize {
  let mut i = i.min(s.len());
  while !s.is_char_boundary(i) {
    i -= 1;
  }
  i
}

/// The smallest char boundary at or above `i`.
fn ceil_char(s: &str, i: usize) -> usize {
  let mut i = i.min(s.len());
  while !s.is_char_boundary(i) {
    i += 1;
  }
  i
}

/// `text` without terminal codes (CSI `ESC [ ... final`, OSC `ESC ] ...
/// BEL|ESC \`, other `ESC x`), with `\r\n` as `\n` and a lone `\r` (a
/// progress line drawn over) as a new line; other control characters
/// except tab go too. The second value is an escape sequence cut off at
/// the end, to be put in front of the next chunk.
pub fn strip_codes(text: &str) -> (String, String) {
  let mut out = String::with_capacity(text.len());
  let mut chars = text.char_indices().peekable();
  while let Some((i, c)) = chars.next() {
    match c {
      '\u{1b}' => {
        let Some(&(_, kind)) = chars.peek() else {
          return (out, text[i..].to_string());
        };
        chars.next();
        match kind {
          '[' => {
            let mut done = false;
            for (_, c) in chars.by_ref() {
              if ('\u{40}'..='\u{7e}').contains(&c) {
                done = true;
                break;
              }
            }
            if !done {
              return (out, text[i..].to_string());
            }
          }
          ']' => {
            let mut done = false;
            while let Some((_, c)) = chars.next() {
              if c == '\u{7}' {
                done = true;
                break;
              }
              if c == '\u{1b}' && chars.peek().map(|p| p.1) == Some('\\') {
                chars.next();
                done = true;
                break;
              }
            }
            if !done {
              return (out, text[i..].to_string());
            }
          }
          _ => {}
        }
      }
      '\r' => match chars.peek() {
        Some((_, '\n')) => {}
        None => return (out, "\r".to_string()),
        Some(_) => out.push('\n'),
      },
      '\n' | '\t' => out.push(c),
      c if c.is_control() => {}
      c => out.push(c),
    }
  }
  (out, String::new())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn codes_are_taken_out() {
    let (t, rest) = strip_codes("\u{1b}[1;32mok\u{1b}[0m\r\nnext\rover");
    assert_eq!(t, "ok\nnext\nover");
    assert_eq!(rest, "");
    let (t, rest) = strip_codes("a\u{1b}]0;title\u{7}b\u{1b}[3");
    assert_eq!(t, "ab");
    assert_eq!(rest, "\u{1b}[3");
    let mut c = Capture::default();
    c.push("x\u{1b}[3", 0);
    c.push("1mred\u{1b}[0m\n", 0);
    assert_eq!(c.text(), "xred\n");
  }

  #[test]
  fn short_output_is_kept_whole() {
    let mut c = Capture::default();
    c.push("line 1\nline 2\n", 0);
    assert_eq!(c.text(), "line 1\nline 2\n");
    assert_eq!(c.total(), 14);
    assert_eq!(c.lines(), 2);
    assert_eq!(c.last_lines(1), ["line 2"]);
    assert_eq!(c.window(7, 10, 10), "line 2\n");
  }

  #[test]
  fn long_output_keeps_head_and_tail() {
    let mut c = Capture::default();
    let line = "0123456789abcdef\n";
    for _ in 0..40_000 {
      c.push(line, 0);
    }
    assert_eq!(c.total(), 40_000 * 17);
    assert_eq!(c.lines(), 40_000);
    let t = c.text();
    assert!(t.starts_with(line));
    assert!(t.ends_with(line));
    assert!(t.contains("left out"), "{}", &t[..100]);
    // The model's view: 100 bytes from the start, 50 from the end.
    let w = c.window(0, 100, 50);
    assert!(w.len() < 250, "{}", w.len());
    assert!(w.contains("left out"));
    assert!(w.ends_with(line));
    // From an offset that is no longer kept.
    let w = c.window(100_000, 1000, 1000);
    assert!(w.starts_with("\n[…"), "{}", &w[..50]);
  }

  #[test]
  fn skipped_bytes_are_counted_and_noted() {
    let mut c = Capture::default();
    c.push("start\n", 0);
    c.push("end\n", 1_000_000);
    assert_eq!(c.total(), 1_000_010);
    let t = c.text();
    assert!(t.starts_with("start\n"));
    assert!(t.contains("1.0 MB left out"), "{t}");
    assert!(t.ends_with("end\n"));
  }
}
