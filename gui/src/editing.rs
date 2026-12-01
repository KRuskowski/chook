//! What the editor works out from a document's text, without a window:
//! the matches of a search (plain or a regular expression, with or
//! without case, whole words), replacing them, lines and columns, the
//! line a "go to" names, the bracket that matches the one at the caret,
//! and what the status bar says (line endings, indentation).

use regex::{Regex, RegexBuilder};

/// Most matches a search reports; the rest are not marked.
pub const MATCH_LIMIT: usize = 10_000;

/// How far a bracket's partner is looked for, in bytes each way.
const BRACKET_REACH: usize = 200_000;

/// What the find bar looks for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Query {
  pub text: String,
  /// `text` is a regular expression.
  pub regex: bool,
  /// Upper and lower case differ.
  pub case: bool,
  /// Only whole words.
  pub word: bool,
}

impl Query {
  /// The query as a regular expression, or why it is not one.
  fn compile(&self) -> Result<Regex, String> {
    let mut pattern = if self.regex {
      self.text.clone()
    } else {
      regex::escape(&self.text)
    };
    if self.word {
      pattern = format!(r"\b(?:{pattern})\b");
    }
    RegexBuilder::new(&pattern)
      .case_insensitive(!self.case)
      .multi_line(true)
      .size_limit(1 << 22)
      .build()
      .map_err(|e| match e {
        regex::Error::Syntax(s) => s
          .lines()
          .last()
          .unwrap_or("not a regular expression")
          .into(),
        other => other.to_string(),
      })
  }
}

/// The byte ranges `query` matches in `text`, in order (at most
/// [`MATCH_LIMIT`]; empty matches left out), or why the query is not a
/// valid regular expression.
pub fn find(text: &str, query: &Query) -> Result<Vec<(usize, usize)>, String> {
  if query.text.is_empty() {
    return Ok(Vec::new());
  }
  let re = query.compile()?;
  Ok(
    re.find_iter(text)
      .filter(|m| !m.is_empty())
      .map(|m| (m.start(), m.end()))
      .take(MATCH_LIMIT)
      .collect(),
  )
}

/// What replaces the match `range` of `text`: `with` itself, or for a
/// regular expression with `$1`, `${name}` filled in.
pub fn replacement(
  text: &str,
  range: (usize, usize),
  query: &Query,
  with: &str,
) -> String {
  if !query.regex {
    return with.to_string();
  }
  let Ok(re) = query.compile() else {
    return with.to_string();
  };
  // The match again, with its surroundings, for anchors and \b.
  match re.captures_at(text, range.0) {
    Some(c) if c.get(0).map(|m| m.start()) == Some(range.0) => {
      let mut out = String::new();
      c.expand(with, &mut out);
      out
    }
    _ => with.to_string(),
  }
}

/// `text` with every match of `query` replaced, and how many there
/// were.
pub fn replace_all(text: &str, query: &Query, with: &str) -> (String, usize) {
  let Ok(re) = query.compile() else {
    return (text.to_string(), 0);
  };
  if query.text.is_empty() {
    return (text.to_string(), 0);
  }
  let mut n = 0;
  let out = if query.regex {
    re.replace_all(text, |c: &regex::Captures| {
      n += 1;
      let mut s = String::new();
      c.expand(with, &mut s);
      s
    })
  } else {
    re.replace_all(text, |_: &regex::Captures| {
      n += 1;
      with.to_string()
    })
  };
  (out.into_owned(), n)
}

/// The match to go to from the caret at `at`: the first one starting at
/// or after it (`forward`), or the last one ending before it.
pub fn next_match(
  matches: &[(usize, usize)],
  at: usize,
  forward: bool,
) -> Option<usize> {
  if matches.is_empty() {
    return None;
  }
  if forward {
    let i = matches.partition_point(|m| m.0 < at);
    Some(if i == matches.len() { 0 } else { i })
  } else {
    let i = matches.partition_point(|m| m.1 < at);
    Some(if i == 0 { matches.len() - 1 } else { i - 1 })
  }
}

/// Line and column (both from 1; the column counts characters) of byte
/// `at`.
pub fn line_col(text: &str, at: usize) -> (usize, usize) {
  let at = floor(text, at);
  let before = &text[..at];
  let line = before.bytes().filter(|&b| b == b'\n').count() + 1;
  let start = before.rfind('\n').map_or(0, |i| i + 1);
  (line, text[start..at].chars().count() + 1)
}

/// How many lines `text` has.
pub fn line_count(text: &str) -> usize {
  text.bytes().filter(|&b| b == b'\n').count() + 1
}

/// The byte where line `line` (from 1) starts, column `col` (from 1, in
/// characters, clamped to the line) in; the last line for one beyond.
pub fn offset_of(text: &str, line: usize, col: usize) -> usize {
  let mut start = 0;
  for _ in 1..line.max(1) {
    match text[start..].find('\n') {
      Some(i) => start += i + 1,
      None => break,
    }
  }
  let end = text[start..].find('\n').map_or(text.len(), |i| start + i);
  text[start..end]
    .char_indices()
    .nth(col.max(1) - 1)
    .map_or(end, |(i, _)| start + i)
}

/// What "go to" was given: `12`, `12:5` or `12,5` (line and column).
pub fn parse_goto(input: &str) -> Option<(usize, usize)> {
  let input = input.trim().trim_start_matches(':');
  let (l, c) = match input.split_once([':', ',']) {
    Some((l, c)) => (l.trim(), Some(c.trim())),
    None => (input, None),
  };
  let line = l.parse::<usize>().ok().filter(|&n| n > 0)?;
  let col = match c {
    Some(c) if !c.is_empty() => c.parse::<usize>().ok().filter(|&n| n > 0)?,
    _ => 1,
  };
  Some((line, col))
}

/// The largest char boundary at or before `at`.
fn floor(text: &str, at: usize) -> usize {
  let mut at = at.min(text.len());
  while !text.is_char_boundary(at) {
    at -= 1;
  }
  at
}

fn partner(b: u8) -> Option<(u8, bool)> {
  match b {
    b'(' => Some((b')', true)),
    b'[' => Some((b']', true)),
    b'{' => Some((b'}', true)),
    b')' => Some((b'(', false)),
    b']' => Some((b'[', false)),
    b'}' => Some((b'{', false)),
    _ => None,
  }
}

/// The bracket next to the caret at `at` (the one after it, else the
/// one before) and the one that matches it, as byte offsets; none when
/// no bracket is there or it has no partner.
pub fn bracket_pair(text: &str, at: usize) -> Option<(usize, usize)> {
  let bytes = text.as_bytes();
  let at = at.min(bytes.len());
  let here = [Some(at), at.checked_sub(1)]
    .into_iter()
    .flatten()
    .find(|&i| i < bytes.len() && partner(bytes[i]).is_some())?;
  let (want, forward) = partner(bytes[here])?;
  let own = bytes[here];
  let mut depth = 0usize;
  if forward {
    let end = (here + BRACKET_REACH).min(bytes.len());
    for (i, &b) in bytes.iter().enumerate().take(end).skip(here + 1) {
      if b == own {
        depth += 1;
      } else if b == want {
        if depth == 0 {
          return Some((here, i));
        }
        depth -= 1;
      }
    }
  } else {
    let start = here.saturating_sub(BRACKET_REACH);
    for i in (start..here).rev() {
      let b = bytes[i];
      if b == own {
        depth += 1;
      } else if b == want {
        if depth == 0 {
          return Some((here, i));
        }
        depth -= 1;
      }
    }
  }
  None
}

/// How a text indents: `Spaces: 2`, `Spaces: 4`, `Tabs`.
pub fn indent_label(text: &str) -> String {
  let mut tabs = 0;
  let mut widths = [0usize; 9];
  for line in text.lines().take(5000) {
    if line.starts_with('\t') {
      tabs += 1;
    } else {
      let n = line.len() - line.trim_start_matches(' ').len();
      if n > 0 && line.len() > n {
        for (w, count) in widths.iter_mut().enumerate().skip(2) {
          if n % w == 0 {
            *count += 1;
          }
        }
      }
    }
  }
  let spaced: usize = widths[2];
  if tabs > spaced {
    return "Tabs".into();
  }
  // The widest unit that most indented lines are a multiple of.
  let unit = [8, 4, 2]
    .into_iter()
    .find(|&w| spaced > 0 && widths[w] * 10 >= spaced * 8)
    .unwrap_or(2);
  format!("Spaces: {unit}")
}

/// The characters (not bytes) of `text[s..e]`.
pub fn chars_between(text: &str, s: usize, e: usize) -> usize {
  let (s, e) = (floor(text, s.min(e)), floor(text, s.max(e)));
  text[s..e].chars().count()
}

#[cfg(test)]
mod tests {
  use super::*;

  fn q(text: &str) -> Query {
    Query {
      text: text.into(),
      ..Query::default()
    }
  }

  #[test]
  fn plain_search_ignores_case_unless_asked() {
    let text = "Foo foo FOO food";
    assert_eq!(find(text, &q("foo")).unwrap().len(), 4);
    let case = Query {
      case: true,
      ..q("foo")
    };
    assert_eq!(find(text, &case).unwrap(), [(4, 7), (12, 15)]);
    let word = Query {
      word: true,
      ..q("foo")
    };
    assert_eq!(find(text, &word).unwrap().len(), 3, "not food");
    // Regex characters are plain text without the regex switch.
    assert_eq!(find("a.b axb", &q("a.b")).unwrap(), [(0, 3)]);
  }

  #[test]
  fn regex_search_and_its_errors() {
    let re = Query {
      regex: true,
      ..q(r"fn (\w+)")
    };
    let text = "fn main() {}\nfn helper() {}\n";
    assert_eq!(find(text, &re).unwrap(), [(0, 7), (13, 22)]);
    let bad = Query {
      regex: true,
      ..q("fn (")
    };
    let why = find(text, &bad).unwrap_err();
    assert!(!why.is_empty());
    // Anchors work per line.
    let anchored = Query {
      regex: true,
      ..q("^fn")
    };
    assert_eq!(find(text, &anchored).unwrap().len(), 2);
  }

  #[test]
  fn replacing_one_or_all() {
    let re = Query {
      regex: true,
      ..q(r"fn (\w+)")
    };
    let text = "fn main() {}\nfn helper() {}\n";
    assert_eq!(
      replacement(text, (13, 22), &re, "fn new_$1"),
      "fn new_helper"
    );
    let (out, n) = replace_all(text, &re, "pub fn $1");
    assert_eq!(n, 2);
    assert_eq!(out, "pub fn main() {}\npub fn helper() {}\n");
    // Plain text: `$` is just a dollar.
    let (out, n) = replace_all("a b a", &q("a"), "$1");
    assert_eq!((out.as_str(), n), ("$1 b $1", 2));
  }

  #[test]
  fn next_and_previous_match_wrap_around() {
    let m = [(2, 4), (10, 12), (20, 22)];
    assert_eq!(next_match(&m, 0, true), Some(0));
    assert_eq!(next_match(&m, 5, true), Some(1));
    assert_eq!(next_match(&m, 21, true), Some(0), "wraps to the first");
    assert_eq!(next_match(&m, 15, false), Some(1));
    assert_eq!(next_match(&m, 1, false), Some(2), "wraps to the last");
    assert_eq!(next_match(&[], 1, false), None);
  }

  #[test]
  fn lines_columns_and_go_to() {
    let text = "one\ntwö\nthree";
    assert_eq!(line_col(text, 0), (1, 1));
    assert_eq!(line_col(text, 4), (2, 1));
    // `ö` is two bytes and one column.
    assert_eq!(line_col(text, 8), (2, 4));
    assert_eq!(line_count(text), 3);
    assert_eq!(offset_of(text, 2, 3), 6);
    assert_eq!(offset_of(text, 3, 99), text.len(), "clamped to the line");
    assert_eq!(offset_of(text, 99, 1), 9, "the last line");
    assert_eq!(parse_goto("12"), Some((12, 1)));
    assert_eq!(parse_goto(" 12:5 "), Some((12, 5)));
    assert_eq!(parse_goto("3,2"), Some((3, 2)));
    assert_eq!(parse_goto("0"), None);
    assert_eq!(parse_goto("x"), None);
  }

  #[test]
  fn brackets_find_their_partner_across_lines() {
    let text = "fn f(a: [u8; 2]) {\n  g(a);\n}";
    // The caret before `(`: its `)`.
    assert_eq!(bracket_pair(text, 4), Some((4, 15)));
    // The caret after `)`: back to its `(`.
    assert_eq!(bracket_pair(text, 16), Some((15, 4)));
    let close = text.rfind('}').unwrap();
    assert_eq!(bracket_pair(text, close + 1), Some((close, 17)));
    assert_eq!(bracket_pair(text, 1), None);
    assert_eq!(bracket_pair("(", 0), None, "no partner");
  }

  #[test]
  fn indentation_is_recognised() {
    assert_eq!(indent_label("a\n  b\n    c\n  d\n"), "Spaces: 2");
    assert_eq!(indent_label("a\n    b\n        c\n    d\n"), "Spaces: 4");
    assert_eq!(indent_label("a\n\tb\n\t\tc\n"), "Tabs");
    assert_eq!(indent_label("plain\n"), "Spaces: 2");
  }
}
