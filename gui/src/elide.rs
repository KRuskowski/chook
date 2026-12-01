//! One line of text fitted to a width in pixels, with an ellipsis: cut
//! at its end (a command, a sentence) or in its middle (a path, whose
//! file name stays). The transcript's titles use it, so that nothing
//! draws past the edge of its card; the whole text is a hover or a click
//! away.
//!
//! gloomy draws a label as one line at its full width, wherever its box
//! ends, and wraps Markdown instead of cutting it: the app fits the text
//! before it builds the widget.

use std::cmp::Reverse;

use gloomy_core::fonts::{self, FontFace};
use gloomy_core::markdown::{self, MarkdownStyle};
use gloomy_core::widget::Color;

use crate::ui::{self, Rich, Sign};

pub const ELLIPSIS: &str = "…";

/// Room left for rounding: a fitted line is at most this much narrower
/// than its box can hold, so that kerning and the zoom's pixel grid
/// never push its last glyph past the edge.
const SLACK: f32 = 1.0;

/// The first line of `text`, tabs as spaces, with ` …` when more
/// lines follow: one line for a title.
pub fn first_line(text: &str) -> String {
  let text = text.trim();
  let mut lines = text.lines();
  let first = lines.next().unwrap_or("").trim_end().replace('\t', "  ");
  if lines.any(|l| !l.trim().is_empty()) {
    format!("{first} {ELLIPSIS}")
  } else {
    first
  }
}

/// The byte offset of char `i` of `text` (its length past the end).
fn byte_at(text: &str, i: usize) -> usize {
  text.char_indices().nth(i).map_or(text.len(), |(b, _)| b)
}

/// `text` cut at its end to fit `max` pixels in `face` at `size`, with
/// an ellipsis; the text itself when it fits, empty when not even the
/// ellipsis does.
pub fn end(text: &str, face: FontFace, size: f32, max: f32) -> String {
  let pos = fonts::caret_positions(face, size, text);
  if pos.last().copied().unwrap_or(0.0) <= max {
    return text.to_string();
  }
  let e = fonts::measure(face, size, ELLIPSIS);
  // The longest start that leaves room for the ellipsis.
  let mut n = pos.partition_point(|&x| x + e <= max);
  while n > 0 {
    let out = format!("{}{ELLIPSIS}", text[..byte_at(text, n - 1)].trim_end());
    if fonts::measure(face, size, &out) <= max {
      return out;
    }
    n -= 1;
  }
  String::new()
}

/// `text` with its start cut off to fit `max` pixels: an ellipsis and
/// as much of its end as fits.
pub fn start(text: &str, face: FontFace, size: f32, max: f32) -> String {
  let pos = fonts::caret_positions(face, size, text);
  let full = pos.last().copied().unwrap_or(0.0);
  if full <= max {
    return text.to_string();
  }
  let e = fonts::measure(face, size, ELLIPSIS);
  // The first char of the longest end that fits.
  let mut j = pos.partition_point(|&x| full - x + e > max);
  let count = pos.len() - 1;
  while j <= count {
    let out = format!("{ELLIPSIS}{}", text[byte_at(text, j)..].trim_start());
    if fonts::measure(face, size, &out) <= max {
      return out;
    }
    j += 1;
  }
  String::new()
}

/// `path` shortened in its middle to fit `max` pixels: its file name
/// whole, as much of the folders before it as fits, from both ends
/// (`crates/chook-c…/tools/file.rs`). A file name too long even for
/// that keeps its end (`…ng_file_name.rs`). A text without a folder
/// keeps its start and its end.
pub fn middle(path: &str, face: FontFace, size: f32, max: f32) -> String {
  if fonts::measure(face, size, path) <= max {
    return path.to_string();
  }
  // The file name, with the separator before it.
  let (head, name) = match path.trim_end_matches(['/', '\\']).rfind(['/', '\\'])
  {
    Some(i) if i > 0 => path.split_at(i),
    _ => (path, ""),
  };
  let e = fonts::measure(face, size, ELLIPSIS);
  let name_w = fonts::measure(face, size, name);
  let pos = fonts::caret_positions(face, size, head);
  let head_w = pos.last().copied().unwrap_or(0.0);
  let mut budget = max - e - name_w;
  for _ in 0..4 {
    if budget < 0.0 {
      break;
    }
    // Half for the start, then the end of the folders, then whatever is
    // left again for the start.
    let p = pos
      .partition_point(|&x| x <= budget / 2.0)
      .saturating_sub(1);
    let rest = budget - pos[p];
    let j = pos.partition_point(|&x| head_w - x > rest).max(p);
    let tail = head_w - pos[j];
    let p = pos
      .partition_point(|&x| x <= budget - tail)
      .saturating_sub(1)
      .min(j);
    let out = format!(
      "{}{ELLIPSIS}{}{name}",
      &head[..byte_at(head, p)],
      &head[byte_at(head, j)..]
    );
    let w = fonts::measure(face, size, &out);
    if w <= max {
      return out;
    }
    budget -= w - max + 0.5;
  }
  start(path, face, size, max)
}

/// Whether a piece cut to `text` still shows a letter or a digit (a
/// lone ` · …` is left out instead).
fn says_something(text: &str) -> bool {
  text.chars().any(char::is_alphanumeric)
}

/// How a piece of a [`Line`] gives way when the line is too long.
/// Pieces with a lower number give way first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
  /// Always whole: an icon, how a command ended. Cut only when nothing
  /// else is left to cut.
  Keep,
  /// Whole or left out: the time a command took.
  Drop(u8),
  /// Cut at its end: a command, a title.
  End(u8),
  /// Cut in its middle, the file name kept: a path.
  Middle(u8),
}

impl Fit {
  fn order(self) -> u8 {
    match self {
      Fit::Keep => u8::MAX,
      Fit::Drop(p) | Fit::End(p) | Fit::Middle(p) => p,
    }
  }
}

#[derive(Debug, Clone)]
struct Piece {
  text: String,
  color: Color,
  bold: bool,
  fit: Fit,
}

impl Piece {
  fn face(&self) -> FontFace {
    if self.bold {
      FontFace::SansBold
    } else {
      FontFace::Sans
    }
  }

  fn rich(&self, text: &str) -> Rich {
    if self.bold {
      Rich::new().bold(text, self.color)
    } else {
      Rich::new().add(text, self.color)
    }
  }

  /// This piece's text in `max` pixels, by its [`Fit`].
  fn cut(&self, size: f32, max: f32) -> String {
    let face = self.face();
    match self.fit {
      Fit::Drop(_) => String::new(),
      Fit::Middle(_) => middle(&self.text, face, size, max),
      Fit::Keep | Fit::End(_) => end(&self.text, face, size, max),
    }
  }

  /// The narrowest this piece gets before pieces that should give way
  /// later do: an ellipsis, or an ellipsis and the file name.
  fn least(&self, size: f32) -> f32 {
    let face = self.face();
    match self.fit {
      Fit::Keep => f32::INFINITY,
      Fit::Drop(_) => 0.0,
      Fit::End(_) => fonts::measure(face, size, ELLIPSIS),
      Fit::Middle(_) => {
        let t = self.text.trim_end_matches(['/', '\\']);
        let name = t.rfind(['/', '\\']).map_or(t, |i| &t[i..]);
        fonts::measure(face, size, &format!("{ELLIPSIS}{name}"))
      }
    }
  }
}

/// A line of coloured pieces that fits itself to a width: the pieces
/// give way in the order of their [`Fit`], so that what matters most
/// (the command, the file name, how it ended) stays.
#[derive(Debug, Clone, Default)]
pub struct Line {
  pieces: Vec<Piece>,
}

/// A [`Line`] fitted to a width.
#[derive(Debug, Clone)]
pub struct Fitted {
  pub rich: Rich,
  /// Something was cut or left out.
  pub cut: bool,
}

impl Line {
  pub fn new() -> Line {
    Line::default()
  }

  fn push(mut self, text: &str, color: Color, bold: bool, fit: Fit) -> Line {
    self.pieces.push(Piece {
      text: ui::plain(text),
      color,
      bold,
      fit,
    });
    self
  }

  /// Appends `icon` (or a spinner) and a space, always whole.
  pub fn icon(self, icon: impl Into<Sign>, color: Color) -> Line {
    self.push(&format!("{} ", icon.into()), color, false, Fit::Keep)
  }

  /// Appends `text` in `color`.
  pub fn add(self, text: &str, color: Color, fit: Fit) -> Line {
    self.push(text, color, false, fit)
  }

  /// Appends `text` in `color`, bold.
  pub fn bold(self, text: &str, color: Color, fit: Fit) -> Line {
    self.push(text, color, true, fit)
  }

  /// The whole line, nothing cut.
  pub fn whole(&self) -> Rich {
    self
      .pieces
      .iter()
      .fold(Rich::new(), |r, p| r.append(p.rich(&p.text)))
  }

  /// The line in `max` pixels at `size`.
  pub fn fit(&self, size: f32, max: f32) -> Fitted {
    let whole = self.whole();
    if whole.width(size) <= max {
      return Fitted {
        rich: whole,
        cut: false,
      };
    }
    let mut room = max - SLACK;
    for _ in 0..4 {
      let rich = self.cut_to(size, room);
      let w = rich.width(size);
      if w <= max {
        return Fitted { rich, cut: true };
      }
      room -= w - max + 0.5;
    }
    // Nothing left to give: the plain text, cut at its end.
    let color = self
      .pieces
      .first()
      .map_or((1.0, 1.0, 1.0, 1.0), |p| p.color);
    let all: String = self.pieces.iter().map(|p| p.text.as_str()).collect();
    Fitted {
      rich: Rich::new().add(&end(&all, FontFace::Sans, size, max), color),
      cut: true,
    }
  }

  /// The pieces cut down to `room` pixels in all.
  fn cut_to(&self, size: f32, room: f32) -> Rich {
    let widths: Vec<f32> = self
      .pieces
      .iter()
      .map(|p| p.rich(&p.text).width(size))
      .collect();
    let mut target = widths.clone();
    let mut over = widths.iter().sum::<f32>() - room;
    // First as far as each piece's least, in their order (later pieces
    // first among equals); then, if that is not enough, to nothing, the
    // pieces that are always whole too, from the end.
    let mut order: Vec<usize> = (0..self.pieces.len())
      .filter(|&i| self.pieces[i].fit != Fit::Keep)
      .collect();
    order.sort_by_key(|&i| (self.pieces[i].fit.order(), Reverse(i)));
    for &i in &order {
      if over <= 0.0 {
        break;
      }
      let p = &self.pieces[i];
      let give = match p.fit {
        Fit::Drop(_) => widths[i],
        _ => (widths[i] - p.least(size)).clamp(0.0, over),
      };
      target[i] -= give;
      over -= give;
    }
    let mut last: Vec<usize> = (0..self.pieces.len()).rev().collect();
    last.sort_by_key(|&i| self.pieces[i].fit == Fit::Keep);
    for i in last {
      if over <= 0.0 {
        break;
      }
      let give = target[i].min(over);
      target[i] -= give;
      over -= give;
    }
    let mut rich = Rich::new();
    for (i, p) in self.pieces.iter().enumerate() {
      if target[i] >= widths[i] {
        rich = rich.append(p.rich(&p.text));
      } else if target[i] > 0.0 {
        let t = p.cut(size, target[i]);
        if says_something(&t) {
          rich = rich.append(p.rich(&t));
        }
      }
    }
    rich
  }
}

/// How wide `source` (Markdown) is set on one line in `style`.
pub fn markdown_width(source: &str, style: &MarkdownStyle) -> f32 {
  markdown::parse(source, style)
    .iter()
    .map(|b| markdown::natural_width(b, style))
    .fold(0.0, f32::max)
}

/// The start of `source` (Markdown, one line) with `chars` chars, an
/// ellipsis, and the backtick that closes a code span it cut into.
fn markdown_start(source: &str, chars: usize) -> String {
  let kept = source[..byte_at(source, chars)].trim_end();
  // A backslash at the end would escape what follows.
  let kept = kept.strip_suffix('\\').unwrap_or(kept);
  let mut out = format!("{kept}{ELLIPSIS}");
  if kept.matches('`').count() % 2 == 1 {
    out.push('`');
  }
  out
}

/// A piece of a [`MarkdownLine`].
#[derive(Debug, Clone)]
enum MdPiece {
  /// Markdown, cut at its end.
  Text { source: String, fit: Fit },
  /// A path cut in its middle, as a link to `url` if given.
  Path {
    text: String,
    url: Option<String>,
    fit: Fit,
  },
}

impl MdPiece {
  fn fit(&self) -> Fit {
    match self {
      MdPiece::Text { fit, .. } | MdPiece::Path { fit, .. } => *fit,
    }
  }

  fn source(&self) -> String {
    match self {
      MdPiece::Text { source, .. } => source.clone(),
      MdPiece::Path { text, url, .. } => path_source(text, url.as_deref()),
    }
  }
}

fn path_source(text: &str, url: Option<&str>) -> String {
  match url {
    Some(url) => format!("[{text}]({url})"),
    None => text.to_string(),
  }
}

/// One line of Markdown that fits itself to a width, as a [`Line`]
/// does: the lines of work, whose titles have `code` and file links.
#[derive(Debug, Clone, Default)]
pub struct MarkdownLine {
  pieces: Vec<MdPiece>,
}

impl MarkdownLine {
  pub fn new() -> MarkdownLine {
    MarkdownLine::default()
  }

  /// Appends Markdown.
  pub fn text(mut self, source: &str, fit: Fit) -> MarkdownLine {
    self.pieces.push(MdPiece::Text {
      source: source.to_string(),
      fit,
    });
    self
  }

  /// Appends a path (with no Markdown in it), a link to `url` if
  /// given; cut, it keeps its file name.
  pub fn path(
    mut self,
    text: &str,
    url: Option<&str>,
    fit: Fit,
  ) -> MarkdownLine {
    self.pieces.push(MdPiece::Path {
      text: text.to_string(),
      url: url.map(str::to_string),
      fit,
    });
    self
  }

  /// The whole line.
  pub fn whole(&self) -> String {
    self.pieces.iter().map(MdPiece::source).collect()
  }

  /// The line in `max` pixels in `style`, and whether something was cut.
  pub fn fit(&self, style: &MarkdownStyle, max: f32) -> (String, bool) {
    let whole = self.whole();
    if markdown_width(&whole, style) <= max {
      return (whole, false);
    }
    // Each piece's width where it stands: Markdown drops the spaces at
    // the start of a paragraph, so measure the line up to each piece.
    let mut widths = Vec::with_capacity(self.pieces.len());
    let mut before = 0.0;
    let mut so_far = String::new();
    for p in &self.pieces {
      so_far.push_str(&p.source());
      let w = markdown_width(&so_far, style);
      widths.push((w - before).max(0.0));
      before = w;
    }
    let mut room = max - SLACK;
    for _ in 0..4 {
      let out = self.cut_to(style, &widths, room);
      let w = markdown_width(&out, style);
      if w <= max {
        return (out, true);
      }
      room -= w - max + 0.5;
    }
    // Nothing left to give: the first piece, cut short.
    let first = self.pieces.first().map(MdPiece::source).unwrap_or_default();
    (markdown_end(&first, style, max), true)
  }

  fn cut_to(&self, style: &MarkdownStyle, widths: &[f32], room: f32) -> String {
    let size = style.font_size;
    let mut target = widths.to_vec();
    let mut over = widths.iter().sum::<f32>() - room;
    let mut order: Vec<usize> = (0..self.pieces.len())
      .filter(|&i| self.pieces[i].fit() != Fit::Keep)
      .collect();
    order.sort_by_key(|&i| (self.pieces[i].fit().order(), Reverse(i)));
    let e = fonts::measure(FontFace::Sans, size, ELLIPSIS);
    for &i in &order {
      if over <= 0.0 {
        break;
      }
      let least = match &self.pieces[i] {
        MdPiece::Path { text, .. } => {
          let t = text.trim_end_matches(['/', '\\']);
          let name = t.rfind(['/', '\\']).map_or(t, |i| &t[i..]);
          e + fonts::measure(FontFace::Sans, size, name)
        }
        _ if matches!(self.pieces[i].fit(), Fit::Drop(_)) => 0.0,
        _ => e,
      };
      let give = match self.pieces[i].fit() {
        Fit::Drop(_) => widths[i],
        _ => (widths[i] - least).clamp(0.0, over),
      };
      target[i] -= give;
      over -= give;
    }
    let mut last: Vec<usize> = (0..self.pieces.len()).rev().collect();
    last.sort_by_key(|&i| self.pieces[i].fit() == Fit::Keep);
    for i in last {
      if over <= 0.0 {
        break;
      }
      let give = target[i].min(over);
      target[i] -= give;
      over -= give;
    }
    let mut out = String::new();
    for (i, p) in self.pieces.iter().enumerate() {
      if target[i] >= widths[i] {
        out.push_str(&p.source());
        continue;
      }
      if target[i] <= 0.0 || matches!(p.fit(), Fit::Drop(_)) {
        continue;
      }
      match p {
        MdPiece::Path { text, url, .. } => {
          let t = middle(text, FontFace::Sans, size, target[i]);
          if says_something(&t) {
            out.push_str(&path_source(&t, url.as_deref()));
          }
        }
        MdPiece::Text { source, .. } => {
          let t = markdown_end(source, style, target[i]);
          if says_something(&t) {
            out.push_str(&t);
          }
        }
      }
    }
    out
  }
}

/// `source` (Markdown, one line) cut at its end to fit `max` pixels in
/// `style`, with an ellipsis; empty when not even that fits.
pub fn markdown_end(source: &str, style: &MarkdownStyle, max: f32) -> String {
  if markdown_width(source, style) <= max {
    return source.to_string();
  }
  // The most chars whose start fits, by halves.
  let (mut lo, mut hi) = (0, source.chars().count());
  while lo < hi {
    let mid = (lo + hi).div_ceil(2);
    if markdown_width(&markdown_start(source, mid), style) <= max {
      lo = mid;
    } else {
      hi = mid - 1;
    }
  }
  let out = markdown_start(source, lo);
  if markdown_width(&out, style) <= max {
    out
  } else {
    String::new()
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  const SIZE: f32 = 13.0;

  fn w(text: &str) -> f32 {
    fonts::measure(FontFace::Sans, SIZE, text)
  }

  #[test]
  fn a_text_that_fits_stays_whole() {
    assert_eq!(end("ls -la", FontFace::Sans, SIZE, 200.0), "ls -la");
    assert_eq!(middle("src/a.rs", FontFace::Sans, SIZE, 200.0), "src/a.rs");
  }

  #[test]
  fn the_end_is_cut_with_an_ellipsis_within_the_width() {
    let cmd = "git log --oneline | head -3; ls .git/MERGE_HEAD 2>&1 | less";
    for max in [40.0, 80.0, 150.0, 260.0] {
      let out = end(cmd, FontFace::Sans, SIZE, max);
      assert!(out.ends_with(ELLIPSIS), "{out}");
      assert!(w(&out) <= max, "{out}: {} > {max}", w(&out));
      let kept = out.trim_end_matches(ELLIPSIS);
      assert!(cmd.starts_with(kept), "{out}");
    }
    // Not even the ellipsis.
    assert_eq!(end(cmd, FontFace::Sans, SIZE, 2.0), "");
  }

  #[test]
  fn the_middle_of_a_path_goes_and_its_file_name_stays() {
    let path = "crates/chook-core/src/tools/a/very/deep/folder/calc_engine.rs";
    for max in [150.0, 200.0, 260.0] {
      let out = middle(path, FontFace::Sans, SIZE, max);
      assert!(w(&out) <= max, "{out}");
      assert!(out.ends_with("/calc_engine.rs"), "{out}");
      assert!(out.contains(ELLIPSIS), "{out}");
      // Something of the start is kept, too.
      assert!(out.starts_with("cr"), "{out}");
    }
    // A file name too long for the room keeps its end.
    let out = middle(path, FontFace::Sans, SIZE, 60.0);
    assert!(out.starts_with(ELLIPSIS) && out.ends_with(".rs"), "{out}");
    assert!(w(&out) <= 60.0, "{out}");
  }

  #[test]
  fn a_line_cuts_its_lowest_pieces_first() {
    let c = (1.0, 1.0, 1.0, 1.0);
    let line = Line::new()
      .icon(Sign::Icon(ui::Icon::Terminal), c)
      .bold(
        "$ cargo test --workspace --locked --all-targets",
        c,
        Fit::End(2),
      )
      .add("  exit 0", c, Fit::Keep)
      .add("  ·  12.0 s  ·  300 lines", c, Fit::Drop(1));
    let whole = line.whole().width(SIZE);
    // Room for all but the time: the time goes, the command stays.
    let room = whole - 20.0;
    let f = line.fit(SIZE, room);
    assert!(f.cut);
    assert!(f.rich.width(SIZE) <= room);
    assert!(f.rich.text().contains("--all-targets"), "{}", f.rich.text());
    assert!(!f.rich.text().contains("12.0 s"), "{}", f.rich.text());
    assert!(f.rich.text().ends_with("exit 0"), "{}", f.rich.text());
    // Little room: the command is cut, how it ended stays.
    let f = line.fit(SIZE, 160.0);
    assert!(f.rich.width(SIZE) <= 160.0);
    assert!(f.rich.text().contains(ELLIPSIS), "{}", f.rich.text());
    assert!(f.rich.text().ends_with("exit 0"), "{}", f.rich.text());
    // Too little for even that: still within the width.
    for room in [10.0, 30.0, 60.0] {
      assert!(line.fit(SIZE, room).rich.width(SIZE) <= room);
    }
    // Room enough: nothing cut.
    assert!(!line.fit(SIZE, whole + 1.0).cut);
  }

  #[test]
  fn a_markdown_line_keeps_its_link_and_code_spans_closed() {
    let style = MarkdownStyle {
      font_size: SIZE,
      ..MarkdownStyle::default()
    };
    let path = "crates/chook-core/src/tools/a/very/deep/folder/calc_engine.rs";
    let line = MarkdownLine::new()
      .text("**x** read ", Fit::Keep)
      .path(path, Some(&format!("chook-file:{path}")), Fit::Middle(2))
      .text(" (lines 1-9)", Fit::End(1))
      .text(" · 42 lines", Fit::Drop(0));
    for max in [200.0, 300.0, 420.0] {
      let (out, cut) = line.fit(&style, max);
      assert!(cut);
      assert!(markdown_width(&out, &style) <= max, "{out}");
      assert!(out.contains(&format!("](chook-file:{path})")), "{out}");
      assert!(out.contains("/calc_engine.rs]"), "{out}");
    }
    let code = MarkdownLine::new()
      .text("search `a very long pattern that goes on and on` in src", {
        Fit::End(1)
      });
    let (out, _) = code.fit(&style, 150.0);
    assert_eq!(out.matches('`').count() % 2, 0, "{out}");
    assert!(markdown_width(&out, &style) <= 150.0, "{out}");
  }

  #[test]
  fn first_lines() {
    assert_eq!(first_line("ls\n"), "ls");
    assert_eq!(first_line("cd a &&\n  make"), "cd a && …");
    assert_eq!(first_line("a\tb"), "a  b");
  }
}
