//! Streaming Markdown renderer for the terminal.
//!
//! Text is printed as it arrives. Only a few characters are ever held back:
//! the start of a line until it is clear whether it is a heading, list item,
//! quote or code fence, and a single `*` until it is clear whether it opens
//! `**bold**`. Code blocks are buffered per line and syntax-highlighted.
//! Feeding the same text in any chunking produces identical output.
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
  code_span: bool,
  pending_star: bool,
  code: Option<HighlightLines<'static>>,
  at_line_start: bool,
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
      code_span: false,
      pending_star: false,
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
    if self.pending_star {
      self.pending_star = false;
      self.emit('*')?;
    }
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
    self.code_span = false;
    self.pending_star = false;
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
    if self.bold {
      s = s.effects(s.get_effects() | Effects::BOLD);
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

  fn inline(&mut self, c: char) -> io::Result<()> {
    if c == '\n' {
      if self.pending_star {
        self.pending_star = false;
        self.emit('*')?;
      }
      return self.newline();
    }
    if self.code_span {
      if c == '`' {
        self.code_span = false;
        return self.restyle();
      }
      return self.emit(c);
    }
    if self.pending_star {
      self.pending_star = false;
      if c == '*' {
        self.bold = !self.bold;
        return self.restyle();
      }
      self.emit('*')?;
    }
    match c {
      '`' => {
        self.code_span = true;
        self.restyle()
      }
      '*' => {
        self.pending_star = true;
        Ok(())
      }
      _ => self.emit(c),
    }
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
       │ quoted *x*\n\n```rust\nfn main() {\n    println!(\"hi\");\n}\n```\n\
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
