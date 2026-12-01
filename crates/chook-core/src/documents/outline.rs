//! The outline the model gets instead of a document's text: what it is,
//! how large, its table of contents with pages or lines, and how it
//! begins.

use super::chunk::{Format, Heading};
use crate::attach::size_label;

/// The most bytes of an outline (about 1,000 tokens).
pub const OUTLINE_BYTES: usize = 4000;
/// How much of the beginning is quoted.
const BEGINS_BYTES: usize = 300;

/// What the outline is made of.
pub struct Facts<'a> {
  pub format: Format,
  pub size: u64,
  pub pages: Option<u32>,
  pub lines: Option<u64>,
  pub chunks: u32,
  pub text_tokens: u64,
  pub headings: &'a [Heading],
  /// The first passage's text.
  pub begins: &'a str,
}

/// `2.3 Results (p. 12)` / `Install (line 40)`.
fn entry(h: &Heading, depth: u8) -> String {
  let at = match (h.page, h.line) {
    (Some(p), _) => format!(" (p. {p})"),
    (None, Some(l)) => format!(" (line {l})"),
    _ => String::new(),
  };
  let mut title: String = h.title.chars().take(100).collect();
  if title.len() < h.title.len() {
    title.push('…');
  }
  format!(
    "{}- {title}{at}",
    "  ".repeat(depth.saturating_sub(1) as usize)
  )
}

/// The outline; see the module docs. The headings shown are all those of
/// the deepest level whose whole list still fits.
pub fn outline(f: &Facts) -> String {
  let mut out = String::new();
  let what = match (f.format, f.pages, f.lines) {
    (Format::Pdf, Some(p), _) => format!("PDF, {p} page{}", plural(p as u64)),
    (format, _, Some(l)) => {
      format!("{}, {l} line{}", format.name(), plural(l))
    }
    (format, _, _) => format.name().to_string(),
  };
  out.push_str(&format!(
    "{what}, {}, about {} tokens; indexed in {} passage{}.\n",
    size_label(f.size),
    f.text_tokens,
    f.chunks,
    plural(f.chunks as u64)
  ));
  let room = OUTLINE_BYTES.saturating_sub(out.len() + BEGINS_BYTES + 200);
  let min_level = f.headings.iter().map(|h| h.level).min().unwrap_or(1);
  let mut shown: Vec<String> = Vec::new();
  let mut left_out = 0;
  if !f.headings.is_empty() {
    let mut best: Option<(Vec<String>, usize)> = None;
    for max in min_level..=min_level + 5 {
      let lines: Vec<String> = f
        .headings
        .iter()
        .filter(|h| h.level <= max)
        .map(|h| entry(h, h.level - min_level + 1))
        .collect();
      let bytes: usize = lines.iter().map(|l| l.len() + 1).sum();
      let rest = f.headings.iter().filter(|h| h.level > max).count();
      if bytes <= room {
        best = Some((lines, rest));
        if rest == 0 {
          break;
        }
      } else {
        break;
      }
    }
    match best {
      Some((lines, rest)) => {
        shown = lines;
        left_out = rest;
      }
      None => {
        // Even the outermost level is too long: its first entries.
        let mut bytes = 0;
        for h in f.headings.iter().filter(|h| h.level == min_level) {
          let line = entry(h, 1);
          if bytes + line.len() + 1 > room {
            break;
          }
          bytes += line.len() + 1;
          shown.push(line);
        }
        left_out = f.headings.len() - shown.len();
      }
    }
  }
  if !shown.is_empty() {
    let label = match f.format {
      Format::Code => "Items",
      Format::Spreadsheet => "Sheets and blocks of rows",
      Format::Presentation => "Slides",
      _ => "Contents",
    };
    out.push_str(&format!("{label}:\n"));
    for line in &shown {
      out.push_str(line);
      out.push('\n');
    }
    if left_out > 0 {
      out.push_str(&format!(
        "({left_out} more headings below these; read_document with a \
         section finds them)\n"
      ));
    }
  }
  let begins = f.begins.split_whitespace().collect::<Vec<_>>().join(" ");
  if !begins.is_empty() {
    let mut start: String = String::new();
    for c in begins.chars() {
      if start.len() + c.len_utf8() > BEGINS_BYTES {
        start.push('…');
        break;
      }
      start.push(c);
    }
    out.push_str(&format!("Begins: \"{start}\"\n"));
  }
  out
}

fn plural(n: u64) -> &'static str {
  if n == 1 { "" } else { "s" }
}
