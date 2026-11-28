//! Code blocks in answers, coloured by syntect with chook's own
//! psychotropic theme (themes/psychotropic.tmTheme, the one the terminal
//! uses), and diffs coloured line by line.

use std::io::Cursor;
use std::sync::{Arc, OnceLock};

use gloomy_core::markdown::CodeHighlighter;
use gloomy_core::rich_text::{TextSpan, TextStyle};
use gloomy_core::theme::srgb_to_linear;
use gloomy_core::widget::Color;
use gloomy_core::{Highlighter, PsychotropicPalette};
use syntect::easy::HighlightLines;
use syntect::highlighting::{FontStyle, Theme, ThemeSet};
use syntect::parsing::SyntaxSet;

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

  #[test]
  fn the_theme_file_is_the_one_that_loads() {
    assert_eq!(theme().name.as_deref(), Some("psychotropic"));
  }
}
