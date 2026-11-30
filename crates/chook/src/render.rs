//! Streaming Markdown renderer for the terminal.
//!
//! Text is printed as it arrives. Only a little is ever held back: the
//! start of a line until it is clear whether it is a heading, list item,
//! quote or code fence; a run of `*` or `_` until the next character says
//! what it is; and, after a `*` or `_` that may open *italic* text, the
//! text up to the matching closer (or the end of the line, when there is
//! none and the marker is shown as typed). Emphasis follows CommonMark's
//! rules for delimiter runs, so `5 * 3`, `snake_case_names` and `2*3 = 6`
//! stay as they are. Code blocks are buffered per line and
//! syntax-highlighted. Feeding the same text in any chunking produces
//! identical output.
//!
//! On a terminal, the output goes through [`Wrap`], which keeps a margin,
//! wraps between words and indents continuation lines; the renderer tells
//! it about list items and quotes (hanging indents) and code (cut, not
//! wrapped).

use std::io::{self, Write};
use std::sync::LazyLock;

use anstyle::{Effects, Reset, Style};
use syntect::easy::HighlightLines;
use syntect::parsing::SyntaxSet;

use crate::theme::{self, Theme};
use crate::wrap::{Columns, Wrap};

static SYNTAXES: LazyLock<SyntaxSet> =
  LazyLock::new(SyntaxSet::load_defaults_newlines);

enum Line {
  /// At the start of a line, collecting characters until it is clear what
  /// kind of line this is.
  Start(String),
  /// A ``` line; buffered until its end.
  Fence(String),
  /// Ordinary text (or a heading/list item after its marker).
  Text,
}

pub struct Renderer<W: Write> {
  out: Wrap<W>,
  theme: &'static Theme,
  line: Line,
  heading: bool,
  quote: bool,
  bold: bool,
  /// Emphasis opened inside a held segment (see [`Hold`]).
  em: usize,
  strong: usize,
  code_span: bool,
  /// A run of `*` or `_` waiting for the character after it: the marker,
  /// how many, and the character before the run.
  run: Option<(char, usize, Option<char>)>,
  /// The last character of the line handled so far.
  prev: Option<char>,
  /// Text held back after a marker that may open emphasis.
  hold: Option<Hold>,
  code: Option<HighlightLines<'static>>,
  at_line_start: bool,
}

/// Text after a possible emphasis opener, held until it is clear what the
/// opener is: it starts with the opening run.
struct Hold {
  text: String,
  /// The character before the opening run.
  before: Option<char>,
}

impl<W: Write> Renderer<W> {
  /// A renderer in the active theme (see `theme::current`), without
  /// layout.
  #[cfg(test)]
  pub fn new(out: W) -> Renderer<W> {
    Renderer::with_wrap(Wrap::passthrough(out), theme::current())
  }

  /// A renderer for a terminal `columns` wide: margins, word wrapping, and
  /// colour only when `colors`.
  pub fn with_layout(out: W, columns: Columns, colors: bool) -> Renderer<W> {
    Renderer::with_wrap(Wrap::new(out, columns, colors), theme::current())
  }

  fn with_wrap(out: Wrap<W>, theme: &'static Theme) -> Renderer<W> {
    Renderer {
      out,
      theme,
      line: Line::Start(String::new()),
      heading: false,
      quote: false,
      bold: false,
      em: 0,
      strong: 0,
      code_span: false,
      run: None,
      prev: None,
      hold: None,
      code: None,
      at_line_start: true,
    }
  }

  /// Starts the block with `marker` and indents its other lines by
  /// `base` (only with layout).
  pub fn set_block(&mut self, marker: &str, base: &str) {
    self.out.set_block(marker, base);
  }

  #[cfg(test)]
  pub fn into_inner(self) -> W {
    self.out.into_inner()
  }

  #[cfg(test)]
  pub fn out_ref(&self) -> &W {
    self.out.get_ref()
  }

  pub fn feed(&mut self, text: &str) -> io::Result<()> {
    for c in text.chars() {
      self.push(c)?;
    }
    self.out.flush()
  }

  /// Flushes anything held back and leaves the cursor on a fresh line.
  pub fn finish(&mut self) -> io::Result<()> {
    match std::mem::replace(&mut self.line, Line::Text) {
      Line::Start(head) if self.code.is_some() => {
        if head.trim_start().starts_with("```") {
          self.fence(&head)?;
        } else if !head.is_empty() {
          self.code_line(&head)?;
        }
      }
      Line::Start(head) => {
        for c in head.chars() {
          self.inline(c)?;
        }
      }
      Line::Fence(buf) => write!(self.out, "{}{buf}{Reset}", self.theme.dim)?,
      Line::Text => {}
    }
    self.end_of_line()?;
    write!(self.out, "{Reset}")?;
    if !self.at_line_start {
      writeln!(self.out)?;
    }
    self.line = Line::Start(String::new());
    self.reset_inline();
    self.code = None;
    self.at_line_start = true;
    self.out.set_hard(false)?;
    self.out.finish()
  }

  fn reset_inline(&mut self) {
    self.heading = false;
    self.quote = false;
    self.bold = false;
    self.em = 0;
    self.strong = 0;
    self.code_span = false;
    self.run = None;
    self.prev = None;
    self.hold = None;
  }

  fn style(&self) -> Style {
    let t = self.theme;
    if self.code_span {
      return t.inline_code;
    }
    let mut s = if self.heading {
      t.heading
    } else if self.quote {
      t.quote
    } else {
      Style::new()
    };
    if self.bold || self.strong > 0 {
      s = s.effects(s.get_effects() | Effects::BOLD);
    }
    if self.em > 0 {
      s = s.effects(s.get_effects() | Effects::ITALIC);
    }
    s
  }

  fn restyle(&mut self) -> io::Result<()> {
    write!(self.out, "{Reset}{}", self.style())
  }

  fn emit(&mut self, c: char) -> io::Result<()> {
    self.at_line_start = c == '\n';
    write!(self.out, "{c}")
  }

  fn newline(&mut self) -> io::Result<()> {
    self.end_of_line()?;
    write!(self.out, "{Reset}")?;
    self.emit('\n')?;
    self.out.set_hard(false)?;
    self.reset_inline();
    self.line = Line::Start(String::new());
    Ok(())
  }

  fn push(&mut self, c: char) -> io::Result<()> {
    match &mut self.line {
      Line::Fence(buf) => {
        if c == '\n' {
          let buf = std::mem::take(buf);
          self.fence(&buf)?;
          self.newline()
        } else {
          buf.push(c);
          Ok(())
        }
      }
      Line::Text => self.inline(c),
      Line::Start(head) => {
        if c == '\n' {
          let head = std::mem::take(head);
          if self.code.is_some() {
            if head.trim_start().starts_with("```") {
              self.fence(&head)?;
            } else {
              self.code_line(&head)?;
            }
          } else {
            for ch in head.chars() {
              self.inline(ch)?;
            }
          }
          return self.newline();
        }
        head.push(c);
        if self.code.is_some() {
          return Ok(());
        }
        let head = head.clone();
        self.classify(&head)
      }
    }
  }

  /// Decides what kind of line `head` begins, once that is knowable.
  fn classify(&mut self, head: &str) -> io::Result<()> {
    let body = head.trim_start_matches(' ');
    let indent = &head[..head.len() - body.len()];
    if body.is_empty() {
      return Ok(());
    }
    if body.starts_with("```") {
      self.line = Line::Fence(head.to_string());
      return Ok(());
    }
    if "```".starts_with(body) {
      return Ok(());
    }
    let hashes = body.chars().take_while(|&c| c == '#').count();
    if hashes > 0 && hashes <= 6 {
      match body[hashes..].chars().next() {
        None => return Ok(()),
        Some(' ') => {
          write!(self.out, "{indent}")?;
          self.out.set_hang(indent);
          self.at_line_start = false;
          self.heading = true;
          self.line = Line::Text;
          return self.restyle();
        }
        Some(_) => {}
      }
    }
    if matches!(body, "-" | "*" | "+") {
      return Ok(());
    }
    if let Some(rest) =
      ["- ", "* ", "+ "].iter().find_map(|m| body.strip_prefix(m))
    {
      write!(self.out, "{indent}{}•{Reset} ", self.theme.list_marker)?;
      self.out.set_hang(&" ".repeat(indent.len() + 2));
      self.at_line_start = false;
      self.line = Line::Text;
      for c in rest.chars() {
        self.inline(c)?;
      }
      return Ok(());
    }
    if body == ">" {
      return Ok(());
    }
    if let Some(rest) = body.strip_prefix("> ").or(body.strip_prefix('>')) {
      let bar = format!("{indent}{}│{Reset} ", self.theme.dim);
      write!(self.out, "{bar}")?;
      self.out.set_hang(&bar);
      self.at_line_start = false;
      self.quote = true;
      self.line = Line::Text;
      self.restyle()?;
      for c in rest.chars() {
        self.inline(c)?;
      }
      return Ok(());
    }
    self.line = Line::Text;
    self.out.set_hang(indent);
    for c in head.chars() {
      self.inline(c)?;
    }
    Ok(())
  }

  /// Settles what is pending at the end of a line: a marker run, and
  /// held text (its opener shown as typed if nothing closed it).
  fn end_of_line(&mut self) -> io::Result<()> {
    if let Some(hold) = self.hold.take() {
      let pieces =
        emphasis(&hold.text, hold.before, true).expect("complete at the end");
      return self.draw(&pieces);
    }
    self.resolve_run(None)
  }

  fn inline(&mut self, c: char) -> io::Result<()> {
    if c == '\n' {
      return self.newline();
    }
    if let Some(hold) = &mut self.hold {
      hold.text.push(c);
      let (text, before) = (hold.text.clone(), hold.before);
      if let Some(pieces) = emphasis(&text, before, false) {
        // Settled: everything opened in it was closed.
        self.hold = None;
        self.prev = text.chars().last();
        return self.draw(&pieces);
      }
      return Ok(());
    }
    if self.code_span {
      if c == '`' {
        self.code_span = false;
        self.prev = Some(c);
        return self.restyle();
      }
      self.prev = Some(c);
      return self.emit(c);
    }
    if let Some((m, n, before)) = self.run {
      if c == m {
        self.run = Some((m, n + 1, before));
        return Ok(());
      }
      self.resolve_run(Some(c))?;
      if let Some(hold) = &mut self.hold {
        // The run opened a hold: this character is part of it.
        hold.text.push(c);
        return Ok(());
      }
    }
    match c {
      '`' => {
        self.prev = Some(c);
        self.code_span = true;
        self.restyle()
      }
      '*' | '_' => {
        self.run = Some((c, 1, self.prev));
        Ok(())
      }
      _ => {
        self.prev = Some(c);
        self.emit(c)
      }
    }
  }

  /// Decides what the pending run is, now that the character after it is
  /// known (None: the end of the line). `**` switches bold right away, as
  /// it always did; a run that may open emphasis starts a hold; anything
  /// else is shown as typed.
  fn resolve_run(&mut self, after: Option<char>) -> io::Result<()> {
    let Some((m, n, before)) = self.run.take() else {
      return Ok(());
    };
    let f = flanking(m, before, after);
    if m == '*' && n == 2 {
      self.bold = !self.bold;
      self.prev = Some(m);
      return self.restyle();
    }
    if f.open {
      self.hold = Some(Hold {
        text: m.to_string().repeat(n),
        before,
      });
      return Ok(());
    }
    if m == '*' && n >= 3 && f.close && self.bold {
      // `***` closing an earlier `**`: bold ends, one star is left over.
      self.bold = false;
      self.restyle()?;
      for _ in 0..n - 2 {
        self.emit(m)?;
      }
      self.prev = Some(m);
      return Ok(());
    }
    for _ in 0..n {
      self.emit(m)?;
    }
    self.prev = Some(m);
    Ok(())
  }

  /// Writes `pieces` in the styles they switch on and off.
  fn draw(&mut self, pieces: &[Piece]) -> io::Result<()> {
    for piece in pieces {
      match *piece {
        Piece::Char(c) => self.emit(c)?,
        Piece::Tick => {
          self.code_span = !self.code_span;
          self.restyle()?;
        }
        Piece::Open(Kind::Em) => {
          self.em += 1;
          self.restyle()?;
        }
        Piece::Open(Kind::Strong) => {
          self.strong += 1;
          self.restyle()?;
        }
        Piece::Close(Kind::Em) => {
          self.em = self.em.saturating_sub(1);
          self.restyle()?;
        }
        Piece::Close(Kind::Strong) => {
          self.strong = self.strong.saturating_sub(1);
          self.restyle()?;
        }
        Piece::EndBold if self.bold => {
          self.bold = false;
          self.restyle()?;
        }
        Piece::EndBold => {
          self.emit('*')?;
          self.emit('*')?;
        }
      }
    }
    Ok(())
  }

  /// Prints a ``` line dimmed and opens or closes a code block.
  fn fence(&mut self, line: &str) -> io::Result<()> {
    self.out.set_hard(true)?;
    write!(self.out, "{}{line}{Reset}", self.theme.dim)?;
    self.at_line_start = false;
    if self.code.take().is_none() {
      let lang = line.trim().trim_start_matches('`').trim();
      let syntax = SYNTAXES
        .find_syntax_by_token(lang)
        .unwrap_or_else(|| SYNTAXES.find_syntax_plain_text());
      self.code = Some(HighlightLines::new(syntax, &self.theme.code));
    }
    Ok(())
  }

  fn code_line(&mut self, line: &str) -> io::Result<()> {
    self.out.set_hard(true)?;
    let hl = self.code.as_mut().expect("inside a code block");
    let with_nl = format!("{line}\n");
    match hl.highlight_line(&with_nl, &SYNTAXES) {
      Ok(ranges) => {
        for (style, text) in ranges {
          let text = text.trim_end_matches('\n');
          if !text.is_empty() {
            let style = self.theme.code_style(&style);
            write!(self.out, "{style}{text}{Reset}")?;
          }
        }
      }
      Err(_) => write!(self.out, "{line}")?,
    }
    self.at_line_start = line.is_empty();
    Ok(())
  }
}

/// Emphasis kinds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
  Em,
  Strong,
}

/// Held text, taken apart: characters to show and style switches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Piece {
  Char(char),
  /// A backtick: code starts or ends.
  Tick,
  Open(Kind),
  Close(Kind),
  /// A `**` that closes bold opened before the held text.
  EndBold,
}

/// Whether a delimiter run can open and close emphasis (CommonMark's
/// left- and right-flanking rules; `_` also may not open or close inside
/// a word).
struct Flanking {
  open: bool,
  close: bool,
}

fn flanking(m: char, before: Option<char>, after: Option<char>) -> Flanking {
  let space = |c: Option<char>| c.is_none_or(char::is_whitespace);
  let punct = |c: Option<char>| {
    c.is_some_and(|c| {
      c.is_ascii_punctuation() || (!c.is_alphanumeric() && !c.is_whitespace())
    })
  };
  let left = !space(after) && (!punct(after) || space(before) || punct(before));
  let right =
    !space(before) && (!punct(before) || space(after) || punct(after));
  if m == '_' {
    Flanking {
      open: left && (!right || punct(before)),
      close: right && (!left || punct(after)),
    }
  } else {
    Flanking {
      open: left,
      close: right,
    }
  }
}

/// A delimiter run inside held text.
struct Run {
  m: char,
  /// Characters not used up by a match yet.
  left: usize,
  /// The original length (for the rule of three).
  len: usize,
  open: bool,
  close: bool,
  /// Matches as opener and closer, innermost first.
  opens: Vec<Kind>,
  closes: Vec<Kind>,
}

/// Held text as pieces, with emphasis matched the CommonMark way (the
/// closer takes the nearest opener of the same marker). `before` is the
/// character before the text. Unless `at_end`, None while the text is not
/// settled: a run at its very end (the next character decides), an open
/// code span, or an opener still without a closer.
fn emphasis(
  text: &str,
  before: Option<char>,
  at_end: bool,
) -> Option<Vec<Piece>> {
  enum Tok {
    Char(char),
    Tick,
    Run(usize),
  }
  let chars: Vec<char> = text.chars().collect();
  let mut toks = Vec::new();
  let mut runs: Vec<Run> = Vec::new();
  let mut code = false;
  let mut i = 0;
  while i < chars.len() {
    let c = chars[i];
    if c == '`' {
      code = !code;
      toks.push(Tok::Tick);
      i += 1;
      continue;
    }
    if code || (c != '*' && c != '_') {
      toks.push(Tok::Char(c));
      i += 1;
      continue;
    }
    let start = i;
    while i < chars.len() && chars[i] == c {
      i += 1;
    }
    let prev = if start == 0 {
      before
    } else {
      Some(chars[start - 1])
    };
    let next = chars.get(i).copied();
    if next.is_none() && !at_end {
      return None;
    }
    let f = flanking(c, prev, next);
    toks.push(Tok::Run(runs.len()));
    runs.push(Run {
      m: c,
      left: i - start,
      len: i - start,
      open: f.open,
      close: f.close,
      opens: Vec::new(),
      closes: Vec::new(),
    });
  }
  if code && !at_end {
    return None;
  }
  // Match closers with openers.
  let mut stack: Vec<usize> = Vec::new();
  for k in 0..runs.len() {
    if runs[k].close {
      while runs[k].left > 0 {
        let found = stack.iter().rposition(|&j| {
          let (o, c) = (&runs[j], &runs[k]);
          o.m == c.m
            && o.left > 0
            && !((o.close || c.open)
              && (o.len + c.len) % 3 == 0
              && !(o.len % 3 == 0 && c.len % 3 == 0))
        });
        let Some(pos) = found else { break };
        let j = stack[pos];
        let used = if runs[j].left >= 2 && runs[k].left >= 2 {
          2
        } else {
          1
        };
        let kind = if used == 2 { Kind::Strong } else { Kind::Em };
        runs[j].left -= used;
        runs[k].left -= used;
        runs[j].opens.push(kind);
        runs[k].closes.push(kind);
        // Openers between the two can no longer match.
        stack.truncate(pos + 1);
        if runs[j].left == 0 {
          stack.pop();
        }
      }
    }
    if runs[k].left > 0 && runs[k].open {
      stack.push(k);
    }
  }
  if !at_end && !stack.is_empty() {
    return None;
  }
  let mut pieces = Vec::new();
  for tok in toks {
    match tok {
      Tok::Char(c) => pieces.push(Piece::Char(c)),
      Tok::Tick => pieces.push(Piece::Tick),
      Tok::Run(k) => {
        let r = &runs[k];
        if r.closes.is_empty() && !r.opens.is_empty() {
          // Opener: the rest as typed outside, then the styles.
          pieces.extend(std::iter::repeat_n(Piece::Char(r.m), r.left));
          pieces.extend(r.opens.iter().rev().map(|&k| Piece::Open(k)));
        } else {
          pieces.extend(r.closes.iter().map(|&k| Piece::Close(k)));
          let mut left = r.left;
          if r.m == '*' && left >= 2 && r.close && r.opens.is_empty() {
            // Closes bold opened before the held text.
            pieces.push(Piece::EndBold);
            left -= 2;
          }
          pieces.extend(std::iter::repeat_n(Piece::Char(r.m), left));
        }
      }
    }
  }
  Some(pieces)
}

/// Removes ANSI escape sequences (for tests).
#[cfg(test)]
fn strip_ansi(s: &str) -> String {
  let mut out = String::new();
  let mut chars = s.chars().peekable();
  while let Some(c) = chars.next() {
    if c == '\x1b' && chars.peek() == Some(&'[') {
      for d in chars.by_ref() {
        if d.is_ascii_alphabetic() {
          break;
        }
      }
    } else {
      out.push(c);
    }
  }
  out
}

#[cfg(test)]
mod tests {
  use super::*;

  fn render_chunks(chunks: &[&str]) -> String {
    let mut r = Renderer::new(Vec::new());
    for c in chunks {
      r.feed(c).unwrap();
    }
    r.finish().unwrap();
    String::from_utf8(r.into_inner()).unwrap()
  }

  fn render(s: &str) -> String {
    render_chunks(&[s])
  }

  const SAMPLE: &str = "# Title\nSome **bold** and `code` text, 5 * 3.\n\n\
    - item one\n  * nested **b**\n> quoted *x*\n\n```rust\nfn main() {\n    \
    println!(\"hi\");\n}\n```\nAfter ünïcödé ✓ end";

  /// A long answer as models write them: headings, paragraphs with
  /// markup, lists and code blocks, about `kb` KB.
  fn long_answer(kb: usize) -> String {
    let mut out = String::new();
    let mut n = 0;
    while out.len() < kb * 1000 {
      n += 1;
      out.push_str(&format!("## Part {n}\n\nThe parser reads **each line** "));
      out.push_str("of the input and keeps a `buffer` so that *tokens* split ");
      out.push_str("across reads are joined again before the next stage.\n\n");
      out.push_str("- first point about `buffer_size`\n- second point\n\n");
      out.push_str("```rust\n");
      for i in 0..12 {
        out.push_str(&format!(
          "fn step_{n}_{i}(input: &[u8]) -> usize {{\n    \
           input.len().min(64) // copy\n}}\n"
        ));
      }
      out.push_str("```\n\n");
    }
    out
  }

  /// The fastest of three runs of streaming `text` in deltas of four
  /// characters into a laid-out, coloured renderer.
  fn stream_time(text: &str) -> std::time::Duration {
    let chars: Vec<char> = text.chars().collect();
    let pieces: Vec<String> =
      chars.chunks(4).map(|c| c.iter().collect()).collect();
    (0..3)
      .map(|_| {
        let start = std::time::Instant::now();
        let mut r = Renderer::with_layout(Vec::new(), Box::new(|| 100), true);
        for p in &pieces {
          r.feed(p).unwrap();
        }
        r.finish().unwrap();
        start.elapsed()
      })
      .min()
      .unwrap()
  }

  #[test]
  fn streaming_a_long_answer_is_fast_and_linear() {
    let small = stream_time(&long_answer(20));
    let large = stream_time(&long_answer(100));
    // Generous for a debug build on a busy machine: some 5,000 deltas
    // take a few milliseconds in a release build.
    assert!(
      small < std::time::Duration::from_secs(2),
      "20 KB took {small:?}"
    );
    // Five times the text, about five times the time; work that grows
    // with what was written already would make it twenty-five.
    assert!(large < small * 12, "20 KB {small:?}, 100 KB {large:?}");
  }

  #[test]
  fn output_is_independent_of_chunking() {
    let whole = render(SAMPLE);
    let chars: Vec<char> = SAMPLE.chars().collect();
    for size in 1..=7 {
      let pieces: Vec<String> =
        chars.chunks(size).map(|c| c.iter().collect()).collect();
      let refs: Vec<&str> = pieces.iter().map(String::as_str).collect();
      assert_eq!(render_chunks(&refs), whole, "chunk size {size}");
    }
  }

  #[test]
  fn text_survives_apart_from_markup() {
    let plain = strip_ansi(&render(SAMPLE));
    assert_eq!(
      plain,
      "Title\nSome bold and code text, 5 * 3.\n\n• item one\n  • nested b\n\
       │ quoted x\n\n```rust\nfn main() {\n    println!(\"hi\");\n}\n```\n\
       After ünïcödé ✓ end\n"
    );
  }

  #[test]
  fn bold_and_code_are_styled() {
    let out = render("a **b** `c`");
    assert!(out.contains(&format!("{}", Style::new().bold())));
    assert!(out.contains(&format!("{}", theme::current().inline_code)));
  }

  #[test]
  fn colours_come_from_the_theme() {
    // The default theme is psychotropic.
    let out = render("# T\n- i\n```python\nreturn 1  # c\n```");
    let t = theme::current();
    assert!(out.contains(&format!("{}T", t.heading)));
    assert!(out.contains(&format!("{}•", t.list_marker)));
    // Code keeps the theme's bold and italics, not just its colours.
    assert!(
      out.contains("\x1b[1m\x1b[38;2;153;218;61mreturn"),
      "{out:?}"
    );
    assert!(out.contains("\x1b[3m\x1b[38;2;158;158;158m c"), "{out:?}");
    // A closing fence at the very end is a fence, not code.
    assert!(out.ends_with(&format!("{}```{Reset}{Reset}\n", t.dim)));
    assert!(!out.contains("\x1b[48;"), "no backgrounds: {out:?}");
  }

  /// Italic text, edge cases and look-alikes that must stay as typed.
  const EMPHASIS: &str = "Some *italic* and _also italic_ text.\n\
    5 * 3 = 15, snake_case_names, 2*3 = 6 and a * b * c.\n\
    * a list item with *em* inside\n\
    **bold** then ***both*** and **bold *em* bold**.\n\
    Globs *.rs and *.toml, a lone *star, __init__ and _x_y.\n\
    *see `a*b` here* and *unclosed `code*\n\
    > quoted _words_ here\n\
    # A *heading*\n\
    *a *b* c* then *x**y*";

  /// The parts of `out` that are in italic, as plain text.
  fn italic_parts(out: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut italic = false;
    let mut chars = out.chars().peekable();
    while let Some(c) = chars.next() {
      if c == '\x1b' {
        let mut seq = String::new();
        for d in chars.by_ref() {
          seq.push(d);
          if d.is_ascii_alphabetic() {
            break;
          }
        }
        // `[3m` (or a combination with 3) switches italic on; a reset
        // switches it off until the next 3.
        let codes: Vec<&str> = seq
          .trim_start_matches('[')
          .trim_end_matches('m')
          .split(';')
          .collect();
        if codes == ["0"] || codes == [""] {
          if italic && !current.is_empty() {
            parts.push(std::mem::take(&mut current));
          }
          italic = false;
        } else if codes.contains(&"3") {
          italic = true;
        }
        continue;
      }
      if italic {
        current.push(c);
      }
    }
    if !current.is_empty() {
      parts.push(current);
    }
    // Spans split by restyling (e.g. around code) are joined back.
    parts
  }

  #[test]
  fn italic_with_stars_and_underscores() {
    let out = render(EMPHASIS);
    let plain = strip_ansi(&out);
    assert_eq!(
      plain,
      "Some italic and also italic text.\n\
       5 * 3 = 15, snake_case_names, 2*3 = 6 and a * b * c.\n\
       • a list item with em inside\n\
       bold then both and bold em bold.\n\
       Globs *.rs and *.toml, a lone *star, init and _x_y.\n\
       see a*b here and *unclosed code*\n\
       │ quoted words here\n\
       A heading\n\
       a b c then x**y\n"
    );
    let italic = italic_parts(&out).join("|");
    for part in ["italic", "also italic", "em", "both", "words", "heading"] {
      assert!(
        italic.split('|').any(|p| p.contains(part)),
        "{part}: {italic}"
      );
    }
    assert!(!italic.contains("3 = 15"), "{italic}");
    assert!(!italic.contains("case"), "{italic}");
    assert!(!italic.contains(".rs"), "{italic}");
    assert!(!italic.contains("star"), "{italic}");
    assert!(!italic.contains("unclosed"), "{italic}");
    assert!(italic.contains("see "), "{italic}");
    assert!(italic.contains(" here"), "{italic}");
  }

  #[test]
  fn bold_still_works_and_combines_with_italic() {
    let t = theme::current();
    let out = render("**b** and ***bi***");
    let bold = format!("{}", Style::new().bold());
    assert!(out.contains(&format!("{bold}b")), "{out:?}");
    let both = Style::new().effects(Effects::BOLD | Effects::ITALIC);
    assert!(out.contains(&format!("{both}bi")), "{out:?}");
    // Inside a heading, italic keeps the heading colour.
    let out = render("# A *b*");
    let h = t.heading.effects(t.heading.get_effects() | Effects::ITALIC);
    assert!(out.contains(&format!("{h}b")), "{out:?}");
  }

  #[test]
  fn emphasis_is_independent_of_chunking() {
    let whole = render(EMPHASIS);
    let chars: Vec<char> = EMPHASIS.chars().collect();
    for size in 1..=9 {
      let pieces: Vec<String> =
        chars.chunks(size).map(|c| c.iter().collect()).collect();
      let refs: Vec<&str> = pieces.iter().map(String::as_str).collect();
      assert_eq!(render_chunks(&refs), whole, "chunk size {size}");
      assert_eq!(
        render_layout(&refs, 30),
        render_layout(&[EMPHASIS], 30),
        "layout, chunk size {size}"
      );
    }
  }

  #[test]
  fn held_text_waits_only_for_its_closer() {
    // After `*it`, nothing past the opener is shown yet; the closer and
    // the next character release it.
    let mut r = Renderer::new(Vec::new());
    r.feed("a *it").unwrap();
    assert_eq!(
      strip_ansi(&String::from_utf8(r.out_ref().clone()).unwrap()),
      "a "
    );
    r.feed("* b").unwrap();
    let shown = strip_ansi(&String::from_utf8(r.out_ref().clone()).unwrap());
    assert_eq!(shown, "a it b");
  }

  #[test]
  fn hash_without_space_is_not_a_heading() {
    assert_eq!(strip_ansi(&render("#hashtag")), "#hashtag\n");
    assert_eq!(strip_ansi(&render("####### seven")), "####### seven\n");
  }

  #[test]
  fn rules_and_lone_markers_stay_literal() {
    assert_eq!(strip_ansi(&render("---\n-")), "---\n-\n");
  }

  #[test]
  fn code_block_content_is_not_markdown() {
    let plain = strip_ansi(&render("```\n# not a heading **x**\n```"));
    assert_eq!(plain, "```\n# not a heading **x**\n```\n");
  }

  #[test]
  fn unterminated_code_block_flushes() {
    let plain = strip_ansi(&render("```py\nprint(1)\nx = 2"));
    assert_eq!(plain, "```py\nprint(1)\nx = 2\n");
  }

  fn render_layout(chunks: &[&str], columns: usize) -> String {
    let mut r =
      Renderer::with_layout(Vec::new(), Box::new(move || columns), true);
    r.set_block("● ", "  ");
    for c in chunks {
      r.feed(c).unwrap();
    }
    r.finish().unwrap();
    String::from_utf8(r.into_inner()).unwrap()
  }

  const WRAPPING: &str = "Intro text that is long enough to wrap.\n\n\
    - a list item that wraps onto a second line\n\
    > quoted words that wrap onto more lines\n\
    ```\nlet value = compute_something_long(1, 2, 3);\n```\n";

  #[test]
  fn layout_keeps_margins_and_hanging_indents() {
    let out = strip_ansi(&render_layout(&[WRAPPING], 30));
    assert_eq!(
      out,
      " ● Intro text that is long\n   enough to wrap.\n\n   • a list item \
       that wraps\n     onto a second line\n   │ quoted words that wrap\n   \
       │ onto more lines\n   ```\n   let value = compute_someth\n     \
       ing_long(1, 2, 3);\n   ```\n"
    );
    for line in out.lines().filter(|l| !l.is_empty()) {
      assert!(line.starts_with(' '), "{line:?}");
      assert!(crate::wrap::width(line) < 30, "{line:?}");
    }
  }

  #[test]
  fn layout_is_independent_of_chunking() {
    for text in [SAMPLE, WRAPPING] {
      let whole = render_layout(&[text], 24);
      let chars: Vec<char> = text.chars().collect();
      for size in 1..=7 {
        let pieces: Vec<String> =
          chars.chunks(size).map(|c| c.iter().collect()).collect();
        let refs: Vec<&str> = pieces.iter().map(String::as_str).collect();
        assert_eq!(render_layout(&refs, 24), whole, "chunk size {size}");
      }
    }
  }

  #[test]
  fn finish_adds_exactly_one_newline() {
    assert_eq!(strip_ansi(&render("hi\n")), "hi\n");
    assert_eq!(strip_ansi(&render("hi")), "hi\n");
    assert_eq!(strip_ansi(&render("")), "");
  }
}
