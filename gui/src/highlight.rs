//! Code blocks in answers, coloured by syntect with chook's own
//! psychotropic theme (themes/psychotropic.tmTheme, the one the terminal
//! uses), and diffs coloured line by line; and the Markdown colours of
//! the editors (Instructions, Ctrl+G), whose code blocks syntect colours
//! line by line in their language.

use std::collections::HashMap;
use std::io::Cursor;
use std::sync::{Arc, Mutex, OnceLock};

use gloomy_core::markdown::CodeHighlighter;
use gloomy_core::rich_text::{TextSpan, TextStyle};
use gloomy_core::text_highlight::{
  FenceHighlighter, LineHighlighter, MarkdownHighlighter, MarkdownSyntaxColors,
  SpanStyle, StyledRange, TextHighlighter,
};
use gloomy_core::theme::srgb_to_linear;
use gloomy_core::widget::Color;
use gloomy_core::{Highlighter, PsychotropicPalette};
use syntect::easy::HighlightLines;
use syntect::highlighting::{
  FontStyle, HighlightState, Highlighter as Styler, RangedHighlightIterator,
  Theme, ThemeSet,
};
use syntect::parsing::{ParseState, ScopeStack, SyntaxReference, SyntaxSet};

/// The terminal's theme, compiled in.
const THEME: &str = include_str!("../../themes/psychotropic.tmTheme");

fn syntaxes() -> &'static SyntaxSet {
  static SET: OnceLock<SyntaxSet> = OnceLock::new();
  SET.get_or_init(SyntaxSet::load_defaults_newlines)
}

fn theme() -> &'static Theme {
  static THEME_SET: OnceLock<Theme> = OnceLock::new();
  THEME_SET.get_or_init(|| {
    ThemeSet::load_from_reader(&mut Cursor::new(THEME)).unwrap_or_else(|_| {
      ThemeSet::load_defaults()
        .themes
        .remove("base16-mocha.dark")
        .unwrap_or_default()
    })
  })
}

/// One highlighter for every Markdown widget: gloomy compares
/// highlighters by identity, so sharing it keeps streaming answers
/// incremental.
pub fn shared() -> Highlighter {
  static SHARED: OnceLock<Highlighter> = OnceLock::new();
  SHARED
    .get_or_init(|| Highlighter(Some(Arc::new(Syntax))))
    .clone()
}

/// The highlighter: syntect for languages it knows, line colours for
/// diffs, nothing (plain code) otherwise.
pub struct Syntax;

fn color(c: syntect::highlighting::Color) -> Color {
  (
    srgb_to_linear(c.r as f32 / 255.0),
    srgb_to_linear(c.g as f32 / 255.0),
    srgb_to_linear(c.b as f32 / 255.0),
    c.a as f32 / 255.0,
  )
}

/// What a diff line is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffLine {
  Added,
  Removed,
  Hunk,
  Header,
  Context,
}

/// Classifies a line of a unified diff.
pub fn diff_line(line: &str) -> DiffLine {
  if line.starts_with("+++") || line.starts_with("---") {
    DiffLine::Header
  } else if line.starts_with('+') {
    DiffLine::Added
  } else if line.starts_with('-') {
    DiffLine::Removed
  } else if line.starts_with("@@") {
    DiffLine::Hunk
  } else {
    DiffLine::Context
  }
}

/// The colour of a diff line in the psychotropic palette.
pub fn diff_color(kind: DiffLine) -> Color {
  let p = PsychotropicPalette::new();
  match kind {
    DiffLine::Added => p.lime,
    DiffLine::Removed => p.coral,
    DiffLine::Hunk => p.turquoise,
    DiffLine::Header => p.grey62,
    DiffLine::Context => p.grey70,
  }
}

fn diff(code: &str) -> Vec<Vec<TextSpan>> {
  code
    .split('\n')
    .map(|line| {
      let kind = diff_line(line);
      vec![TextSpan {
        text: line.to_string(),
        style: TextStyle {
          color: diff_color(kind),
          bold: kind == DiffLine::Header,
          ..Default::default()
        },
      }]
    })
    .collect()
}

impl CodeHighlighter for Syntax {
  fn highlight(
    &self,
    lang: Option<&str>,
    code: &str,
  ) -> Option<Vec<Vec<TextSpan>>> {
    let lang = lang?;
    if matches!(lang, "diff" | "patch") {
      return Some(diff(code));
    }
    let set = syntaxes();
    let syntax = set
      .find_syntax_by_token(lang)
      .or_else(|| set.find_syntax_by_extension(lang))?;
    let mut lines = HighlightLines::new(syntax, theme());
    let mut out = Vec::new();
    for line in code.split('\n') {
      let with_newline = format!("{line}\n");
      let ranges = lines.highlight_line(&with_newline, set).ok()?;
      let spans = ranges
        .into_iter()
        .filter_map(|(style, text)| {
          let text = text.trim_end_matches('\n');
          (!text.is_empty()).then(|| TextSpan {
            text: text.to_string(),
            style: TextStyle {
              color: color(style.foreground),
              bold: style.font_style.contains(FontStyle::BOLD),
              italic: style.font_style.contains(FontStyle::ITALIC),
              underline: style.font_style.contains(FontStyle::UNDERLINE),
              ..Default::default()
            },
          })
        })
        .collect();
      out.push(spans);
    }
    Some(out)
  }
}

/// The language of a fence: what syntect knows it by (`rust`, `rs`,
/// `py`), or none.
fn fence_syntax(
  lang: &str,
) -> Option<&'static syntect::parsing::SyntaxReference> {
  let set = syntaxes();
  set
    .find_syntax_by_token(lang)
    .or_else(|| set.find_syntax_by_extension(lang))
}

/// Code fences in the editors, coloured by syntect line by line. Its
/// state is syntect's parse and highlight state, so an edit inside a
/// long code block colours again only until the states meet.
pub struct SyntectFences;

/// Where syntect is between the lines of a code fence.
#[derive(Debug, Clone, PartialEq)]
pub enum FenceState {
  Syntax(ParseState, HighlightState),
  Diff,
}

impl FenceHighlighter for SyntectFences {
  type State = FenceState;

  fn start(&self, lang: &str) -> Option<FenceState> {
    if matches!(lang, "diff" | "patch") {
      return Some(FenceState::Diff);
    }
    let syntax = fence_syntax(lang)?;
    let styler = Styler::new(theme());
    let highlight = HighlightState::new(&styler, ScopeStack::new());
    Some(FenceState::Syntax(ParseState::new(syntax), highlight))
  }

  fn highlight_line(
    &self,
    line: &str,
    state: &mut FenceState,
    out: &mut Vec<StyledRange>,
  ) {
    let (parse, highlight) = match state {
      FenceState::Diff => {
        out.push(StyledRange {
          start: 0,
          end: line.len(),
          style: SpanStyle::color(diff_color(diff_line(line))),
        });
        return;
      }
      FenceState::Syntax(p, h) => (p, h),
    };
    let styler = Styler::new(theme());
    syntect_line(line, parse, highlight, &styler, out);
  }
}

/// The editors' colours for Markdown in theme `theme_name`: the
/// psychotropic palette for chook's own theme, the theme's colours for
/// the others. One highlighter per theme, made once: text areas compare
/// highlighters by identity and keep their colours while it stays the
/// same.
pub fn markdown_editor(theme_name: &str) -> TextHighlighter {
  static PSYCHOTROPIC: OnceLock<TextHighlighter> = OnceLock::new();
  static DARK: OnceLock<TextHighlighter> = OnceLock::new();
  static CONTRAST: OnceLock<TextHighlighter> = OnceLock::new();
  let make = |colors: MarkdownSyntaxColors| {
    TextHighlighter::new(
      MarkdownHighlighter::new(colors).with_fences(SyntectFences),
    )
  };
  let (cell, theme) = match theme_name {
    "Dark" => (&DARK, gloomy_core::Theme::dark()),
    "High Contrast" => (&CONTRAST, gloomy_core::Theme::high_contrast()),
    _ => {
      return PSYCHOTROPIC
        .get_or_init(|| make(MarkdownSyntaxColors::psychotropic()))
        .clone();
    }
  };
  cell
    .get_or_init(|| make(MarkdownSyntaxColors::from_theme(&theme)))
    .clone()
}

/// Files with more lines than this are coloured only around the lines
/// on show (see [`file_editor`]), so opening and typing stay quick.
pub const WINDOW_FROM: usize = 4000;

/// What syntect knows the file at `path` by: its extension, else its
/// name (`Makefile`).
fn file_syntax(path: &str) -> Option<&'static SyntaxReference> {
  let set = syntaxes();
  let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
  let ext = name.rsplit_once('.').map(|(_, e)| e);
  ext
    .and_then(|e| set.find_syntax_by_extension(e))
    .or_else(|| set.find_syntax_by_extension(name))
    .filter(|s| s.name != "Plain Text")
}

/// The file at `path` is Markdown.
pub fn is_markdown(path: &str) -> bool {
  let lower = path.to_ascii_lowercase();
  [".md", ".markdown", ".mdx", ".mkd"]
    .iter()
    .any(|e| lower.ends_with(e))
    || is_office(path)
}

/// An Office document, which chook opens as its text converted to
/// Markdown (read-only).
pub fn is_office(path: &str) -> bool {
  let lower = path.to_ascii_lowercase();
  [
    ".docx", ".docm", ".dotx", ".odt", ".xlsx", ".xlsm", ".xlsb", ".xls",
    ".ods", ".pptx", ".pptm", ".odp",
  ]
  .iter()
  .any(|e| lower.ends_with(e))
}

/// The name of the file's language for the status bar: `Rust`,
/// `Markdown`, `Plain Text`.
pub fn language_name(path: &str) -> String {
  if is_markdown(path) {
    return "Markdown".into();
  }
  file_syntax(path).map_or_else(|| "Plain Text".into(), |s| s.name.clone())
}

/// A whole file coloured by syntect in its language, line by line.
/// With a `window` (first and last line, from 0), only those lines
/// are coloured, starting afresh at the first: the rest is plain text.
struct SyntectFile {
  syntax: &'static SyntaxReference,
  styler: Styler<'static>,
  window: Option<(usize, usize)>,
}

/// Where syntect is between two lines of a file; `line` counts lines
/// only for a window (else every state would differ, and an edit would
/// colour everything after it again).
#[derive(Debug, Clone, PartialEq)]
pub struct FileState {
  line: usize,
  inner: Option<(ParseState, HighlightState)>,
}

impl SyntectFile {
  fn fresh(&self) -> (ParseState, HighlightState) {
    let highlight = HighlightState::new(&self.styler, ScopeStack::new());
    (ParseState::new(self.syntax), highlight)
  }
}

/// Colours `line` with syntect, moving `parse` and `highlight` past it.
fn syntect_line(
  line: &str,
  parse: &mut ParseState,
  highlight: &mut HighlightState,
  styler: &Styler,
  out: &mut Vec<StyledRange>,
) {
  // syntect's grammars expect each line with its newline.
  let with_newline = format!("{line}\n");
  let Ok(ops) = parse.parse_line(&with_newline, syntaxes()) else {
    return;
  };
  let ranges =
    RangedHighlightIterator::new(highlight, &ops, &with_newline, styler);
  for (style, _, range) in ranges {
    let end = range.end.min(line.len());
    if end <= range.start {
      continue;
    }
    let f = style.font_style;
    out.push(StyledRange {
      start: range.start,
      end,
      style: SpanStyle {
        color: color(style.foreground),
        bold: f.contains(FontStyle::BOLD),
        italic: f.contains(FontStyle::ITALIC),
        underline: f.contains(FontStyle::UNDERLINE),
        strikethrough: false,
      },
    });
  }
}

impl LineHighlighter for SyntectFile {
  type State = FileState;

  fn start(&self) -> FileState {
    let inner = match self.window {
      Some((first, _)) if first > 0 => None,
      _ => Some(self.fresh()),
    };
    FileState { line: 0, inner }
  }

  fn highlight_line(
    &self,
    line: &str,
    state: &mut FileState,
    out: &mut Vec<StyledRange>,
  ) {
    if let Some((first, last)) = self.window {
      let n = state.line;
      state.line += 1;
      if n == first {
        state.inner = Some(self.fresh());
      }
      if n < first || n > last {
        state.inner = None;
        return;
      }
    }
    if let Some((parse, highlight)) = &mut state.inner {
      syntect_line(line, parse, highlight, &self.styler, out);
    }
  }
}

/// The colours of the file at `path` in the editor: Markdown's for a
/// Markdown file (in theme `theme_name`), else syntect's for its
/// language, none for a language syntect does not know. `window` (the
/// first and last line to colour) for a large file. Made once per
/// language and window: text areas keep their colours while the
/// highlighter stays the same.
pub fn file_editor(
  path: &str,
  theme_name: &str,
  window: Option<(usize, usize)>,
) -> TextHighlighter {
  if is_markdown(path) {
    return markdown_editor(theme_name);
  }
  let Some(syntax) = file_syntax(path) else {
    return TextHighlighter::none();
  };
  type Key = (String, Option<(usize, usize)>);
  static MADE: OnceLock<Mutex<HashMap<Key, TextHighlighter>>> = OnceLock::new();
  let mut made = MADE
    .get_or_init(Default::default)
    .lock()
    .unwrap_or_else(|e| e.into_inner());
  // Windows come and go while scrolling a large file.
  if made.len() > 64 {
    made.retain(|(_, w), _| w.is_none());
  }
  made
    .entry((syntax.name.clone(), window))
    .or_insert_with(|| {
      TextHighlighter::new(SyntectFile {
        syntax,
        styler: Styler::new(theme()),
        window,
      })
    })
    .clone()
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn rust_is_coloured_with_the_psychotropic_theme() {
    let lines = Syntax
      .highlight(Some("rust"), "fn main() {\n  let x = 1;\n}")
      .expect("rust is known");
    assert_eq!(lines.len(), 3);
    let text: String = lines[1].iter().map(|s| s.text.as_str()).collect();
    assert_eq!(text, "  let x = 1;");
    let colours: std::collections::HashSet<String> = lines[1]
      .iter()
      .map(|s| format!("{:?}", s.style.color))
      .collect();
    assert!(colours.len() > 1, "keywords and numbers differ: {lines:?}");
  }

  #[test]
  fn unknown_languages_and_plain_fences_are_left_alone() {
    assert!(Syntax.highlight(None, "x").is_none());
    assert!(Syntax.highlight(Some("no-such-language"), "x").is_none());
  }

  #[test]
  fn diffs_are_coloured_by_line() {
    let lines = Syntax
      .highlight(
        Some("diff"),
        "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new\n same",
      )
      .unwrap();
    let p = PsychotropicPalette::new();
    assert_eq!(lines[3][0].style.color, p.coral);
    assert_eq!(lines[4][0].style.color, p.lime);
    assert_eq!(lines[2][0].style.color, p.turquoise);
    assert!(lines[0][0].style.bold);
  }

  /// The colour of the text at byte `at` of line `line` in the editor's
  /// colours of `text` (the last range there wins, as when drawn).
  fn editor_color(text: &str, line: usize, at: usize) -> Option<Color> {
    let lines = markdown_editor("Psychotropic").highlight_all(text);
    lines[line]
      .iter()
      .rev()
      .find(|r| r.start <= at && at < r.end)
      .map(|r| r.style.color)
  }

  const CHOOK_MD: &str = "# Project\n\
    <!-- chook reads this before every session -->\n\
    Use **2-space** indents and `cargo fmt`.\n\
    ```rust\n\
    fn main() { let x = 42; }\n\
    ```\n\
    - [link](https://example.org)\n";

  #[test]
  fn the_editor_colours_markdown_in_the_psychotropic_palette() {
    let c = MarkdownSyntaxColors::psychotropic();
    let at = |line: usize, s: &str| {
      let l = CHOOK_MD.lines().nth(line).unwrap();
      editor_color(CHOOK_MD, line, l.find(s).unwrap())
    };
    assert_eq!(at(0, "Project"), Some(c.heading));
    assert_eq!(at(1, "chook"), Some(c.comment));
    assert_eq!(at(2, "2-space"), Some(c.strong));
    assert_eq!(at(2, "cargo"), Some(c.code));
    assert_eq!(at(2, "Use"), None);
    assert_eq!(at(3, "rust"), Some(c.fence_info));
    assert_eq!(at(6, "-"), Some(c.list));
    assert_eq!(at(6, "link"), Some(c.link));
  }

  #[test]
  fn code_fences_in_the_editor_are_coloured_in_their_language() {
    let c = MarkdownSyntaxColors::psychotropic();
    let l = "fn main() { let x = 42; }";
    let fence = |s: &str| editor_color(CHOOK_MD, 4, l.find(s).unwrap());
    // syntect's colours, not the plain code colour, and not all alike.
    let (kw, num, name) = (fence("fn"), fence("42"), fence("main"));
    assert!(kw.is_some() && kw != Some(c.code_block), "{kw:?}");
    assert!(kw != num || kw != name, "{kw:?} {num:?} {name:?}");
    // Same colours as code blocks in answers.
    let spans = Syntax.highlight(Some("rust"), l).unwrap();
    let answer_kw = spans[0].iter().find(|s| s.text.contains("fn"));
    assert_eq!(kw, answer_kw.map(|s| s.style.color));
    // An unknown language: the plain code colour.
    let other = "```nosuchlang\nfn x\n```";
    assert_eq!(editor_color(other, 1, 0), Some(c.code_block));
    // A diff fence: line colours.
    let diff = "```diff\n+new\n-old\n```";
    assert_eq!(editor_color(diff, 1, 0), Some(diff_color(DiffLine::Added)));
    assert_eq!(
      editor_color(diff, 2, 0),
      Some(diff_color(DiffLine::Removed))
    );
  }

  #[test]
  fn editors_share_one_highlighter_per_theme() {
    assert_eq!(
      markdown_editor("Psychotropic"),
      markdown_editor("Psychotropic")
    );
    assert_eq!(markdown_editor("Dark"), markdown_editor("Dark"));
    assert_ne!(markdown_editor("Dark"), markdown_editor("Psychotropic"));
  }

  #[test]
  fn the_theme_file_is_the_one_that_loads() {
    assert_eq!(theme().name.as_deref(), Some("psychotropic"));
  }
}
