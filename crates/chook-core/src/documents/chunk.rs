//! Cutting a document into passages ("chunks") that keep where they come
//! from, so search finds the part that matters and the model can cite it.
//!
//! The cut follows the document's structure:
//!
//! - **Markdown**: by heading, then by paragraph; a fenced code block
//!   stays whole as long as it fits. Every chunk knows its heading path
//!   (`Install › Linux`) and its lines.
//! - **Plain text**: by paragraph, with lines that look like headings
//!   (`CHAPTER IV.`, `2.3 Results`, a short line in capitals) starting a
//!   new section.
//! - **Code**: by top-level item (a function, a class, with the comments
//!   above it), long items by windows of lines.
//! - **PDF**: by page, then by paragraph. The headings are the PDF's
//!   bookmarks with their pages, or, without bookmarks, lines that look
//!   like headings. Running headers and footers (the same line at the top
//!   or bottom of many pages) are left out.
//!
//! Chunks aim at [`TARGET_BYTES`] (about 700 tokens) and stay below
//! [`MAX_BYTES`] (about 1,000); a section or page shorter than
//! [`MIN_BYTES`] joins the next one. Where a chunk ends inside a section
//! or page, the next one repeats its last paragraph when that is short
//! (at most [`OVERLAP_BYTES`]), and a long paragraph or item split into
//! windows repeats a few lines, so a sentence at a boundary is found
//! whole. Chunks never overlap across a heading or a page.
//!
//! Everything here is a pure function of the text: the same document is
//! always cut the same way.

use serde::{Deserialize, Serialize};

/// What a chunk aims at, in bytes (about four bytes a token).
pub const TARGET_BYTES: usize = 2800;
/// The most a chunk takes (a single unit of up to [`TARGET_BYTES`] plus
/// the overlap may go a little over).
pub const MAX_BYTES: usize = 4000;
/// A section or page shorter than this joins the next one.
pub const MIN_BYTES: usize = 800;
/// The most a chunk repeats of the one before it.
pub const OVERLAP_BYTES: usize = 320;
/// Headings deeper than this are not part of the outline.
const MAX_LEVEL: u8 = 6;

/// How a document is cut.
#[derive(
  Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum Format {
  Pdf,
  Markdown,
  Code,
  #[default]
  Text,
  /// A Word or OpenDocument text, converted to Markdown
  /// ([`crate::office`]): cut by heading like Markdown.
  Word,
  /// A workbook, converted: cut by sheet and block of rows (each block
  /// its own heading, `Sales!A1:F40`).
  Spreadsheet,
  /// A presentation, converted: cut by slide.
  Presentation,
}

impl Format {
  /// By the file's name, for a text file: Markdown and code by their
  /// extension, Markdown also by a first heading line; anything else is
  /// plain text.
  pub fn of_text(name: &str, text: &str) -> Format {
    let ext = name
      .rsplit_once('.')
      .map(|(_, e)| e.to_ascii_lowercase())
      .unwrap_or_default();
    if matches!(ext.as_str(), "md" | "markdown" | "mdx" | "mkd") {
      return Format::Markdown;
    }
    if let Some(f) = crate::office::Format::of_name(name) {
      return match f.kind() {
        crate::office::Kind::Word => Format::Word,
        crate::office::Kind::Spreadsheet => Format::Spreadsheet,
        crate::office::Kind::Presentation => Format::Presentation,
      };
    }
    if CODE_EXTENSIONS.contains(&ext.as_str()) {
      return Format::Code;
    }
    let first = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
    if (ext.is_empty() || ext == "txt") && atx_heading(first).is_some() {
      return Format::Markdown;
    }
    Format::Text
  }

  pub fn name(self) -> &'static str {
    match self {
      Format::Pdf => "PDF",
      Format::Markdown => "Markdown",
      Format::Code => "code",
      Format::Text => "text",
      Format::Word => "Word document",
      Format::Spreadsheet => "spreadsheet",
      Format::Presentation => "presentation",
    }
  }
}

const CODE_EXTENSIONS: &[&str] = &[
  "rs", "py", "js", "mjs", "cjs", "ts", "tsx", "jsx", "c", "h", "cc", "cpp",
  "cxx", "hpp", "hh", "cs", "go", "java", "kt", "kts", "swift", "rb", "php",
  "sh", "bash", "zsh", "ps1", "lua", "scala", "sql", "proto", "zig", "nim",
  "ex", "exs", "erl", "hs", "ml", "mli", "fs", "dart", "r", "jl", "pl", "pm",
  "vue", "svelte", "m", "mm", "toml", "yaml", "yml", "json", "xml", "css",
  "scss", "less", "html", "htm", "gradle", "cmake", "mk", "nix", "tf",
];

/// A heading of the document: its level (1 the outermost), its title,
/// and where it is (a PDF's page, a text's line).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Heading {
  pub level: u8,
  pub title: String,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub page: Option<u32>,
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub line: Option<u32>,
}

/// One passage of a document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chunk {
  /// Its place in the document, from 0.
  pub n: u32,
  pub text: String,
  /// The headings it is under, outermost first; for code, the item it
  /// starts with.
  pub heading: Vec<String>,
  /// First and last page (PDFs), from 1.
  pub pages: Option<(u32, u32)>,
  /// First and last line (text), from 1.
  pub lines: Option<(u32, u32)>,
}

/// A document cut into chunks, with the headings for its outline.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Cut {
  pub chunks: Vec<Chunk>,
  pub headings: Vec<Heading>,
}

/// A bookmark of a PDF: level (1 the outermost), title, page (from 1).
pub type Bookmark = (u8, String, u32);

/// Cuts a text file of `format` (anything but [`Format::Pdf`]).
pub fn cut_text(format: Format, text: &str) -> Cut {
  let lines: Vec<&str> = text.lines().collect();
  let (units, headings) = match format {
    Format::Markdown
    | Format::Word
    | Format::Spreadsheet
    | Format::Presentation => markdown_units(&lines),
    Format::Code => code_units(&lines),
    Format::Text | Format::Pdf => text_units(&lines),
  };
  Cut {
    chunks: pack(units, format == Format::Code),
    headings,
  }
}

/// Cuts a PDF's text, page by page (`pages[0]` is page 1), under its
/// bookmarks (none: headings are guessed from the text).
pub fn cut_pdf(pages: &[String], bookmarks: &[Bookmark]) -> Cut {
  let running = running_lines(pages);
  let mut units = Vec::new();
  let mut headings: Vec<Heading> = bookmarks
    .iter()
    .filter(|(level, title, _)| *level <= MAX_LEVEL && !title.is_empty())
    .map(|(level, title, page)| Heading {
      level: *level,
      title: title.clone(),
      page: Some(*page),
      line: None,
    })
    .collect();
  let guess = headings.is_empty();
  let mut path: Vec<(u8, String)> = Vec::new();
  let mut next_mark = 0;
  for (i, page) in pages.iter().enumerate() {
    let number = i as u32 + 1;
    // The bookmarks up to this page set the headings it is under.
    while next_mark < headings.len()
      && headings[next_mark].page.is_some_and(|p| p <= number)
      && !guess
    {
      let h = &headings[next_mark];
      enter(&mut path, h.level, &h.title);
      next_mark += 1;
    }
    let lines: Vec<&str> = page
      .lines()
      .map(str::trim_end)
      .filter(|l| l.trim().is_empty() || !running.contains(&normalized(l)))
      .collect();
    let mut first = true;
    for para in paragraphs(&lines) {
      let joined = para.join("\n");
      if guess
        && para.len() == 1
        && let Some(level) = heading_like(para[0])
      {
        let title = clean_title(para[0]);
        headings.push(Heading {
          level,
          title: title.clone(),
          page: Some(number),
          line: None,
        });
        enter(&mut path, level, &title);
      }
      for piece in split_long(&para_lines(&joined)) {
        units.push(Unit {
          text: piece.text,
          lines: None,
          page: Some(number),
          heading: path_titles(&path),
          boundary: first,
        });
        first = false;
      }
    }
  }
  Cut {
    chunks: pack(units, false),
    headings,
  }
}

/// A piece the packer works with: a paragraph, a heading line, a code
/// item, or a window of a longer one.
#[derive(Debug, Clone)]
struct Unit {
  text: String,
  /// First and last line, from 1 (text formats).
  lines: Option<(u32, u32)>,
  page: Option<u32>,
  heading: Vec<String>,
  /// A section or page starts here: the chunk before ends here unless it
  /// is shorter than [`MIN_BYTES`], and nothing overlaps across it.
  boundary: bool,
}

/// Enters a heading of `level` into the path of headings.
fn enter(path: &mut Vec<(u8, String)>, level: u8, title: &str) {
  while path.last().is_some_and(|(l, _)| *l >= level) {
    path.pop();
  }
  path.push((level, title.to_string()));
}

fn path_titles(path: &[(u8, String)]) -> Vec<String> {
  path.iter().map(|(_, t)| t.clone()).collect()
}

/// Runs of non-blank lines.
fn paragraphs<'a>(lines: &[&'a str]) -> Vec<Vec<&'a str>> {
  let mut out = Vec::new();
  let mut cur = Vec::new();
  for l in lines {
    if l.trim().is_empty() {
      if !cur.is_empty() {
        out.push(std::mem::take(&mut cur));
      }
    } else {
      cur.push(*l);
    }
  }
  if !cur.is_empty() {
    out.push(cur);
  }
  out
}

/// The lines of a paragraph (no line numbers).
fn para_lines(text: &str) -> Vec<(Option<u32>, &str)> {
  text.lines().map(|l| (None, l)).collect()
}

/// A unit's lines with their numbers (from 1).
fn numbered<'a>(
  lines: &[&'a str],
  start: usize,
  end: usize,
) -> Vec<(Option<u32>, &'a str)> {
  (start..end)
    .map(|i| (Some(i as u32 + 1), lines[i]))
    .collect()
}

/// A piece of a unit, as [`split_long`] makes it.
struct Piece {
  text: String,
  lines: Option<(u32, u32)>,
}

/// Lines as one piece when they fit [`TARGET_BYTES`], else windows of
/// whole lines that overlap by up to [`OVERLAP_BYTES`]; a single line
/// longer than that is cut between words.
fn split_long(lines: &[(Option<u32>, &str)]) -> Vec<Piece> {
  let total: usize = lines
    .iter()
    .map(|(_, l)| l.len() + 1)
    .sum::<usize>()
    .saturating_sub(1);
  let span = |a: usize, b: usize| -> Option<(u32, u32)> {
    match (lines[a].0, lines[b].0) {
      (Some(x), Some(y)) => Some((x, y)),
      _ => None,
    }
  };
  if lines.is_empty() {
    return Vec::new();
  }
  if total <= TARGET_BYTES {
    let text: Vec<&str> = lines.iter().map(|(_, l)| *l).collect();
    return vec![Piece {
      text: text.join("\n"),
      lines: span(0, lines.len() - 1),
    }];
  }
  let mut out = Vec::new();
  let mut start = 0;
  while start < lines.len() {
    // One line too long by itself: cut it between words.
    if lines[start].1.len() > TARGET_BYTES {
      let number = lines[start].0;
      for part in split_line(lines[start].1) {
        out.push(Piece {
          text: part,
          lines: number.map(|n| (n, n)),
        });
      }
      start += 1;
      continue;
    }
    let mut end = start;
    let mut size = lines[start].1.len();
    while end + 1 < lines.len()
      && lines[end + 1].1.len() <= TARGET_BYTES
      && size + 1 + lines[end + 1].1.len() <= TARGET_BYTES
    {
      end += 1;
      size += 1 + lines[end].1.len();
    }
    let text: Vec<&str> = lines[start..=end].iter().map(|(_, l)| *l).collect();
    out.push(Piece {
      text: text.join("\n"),
      lines: span(start, end),
    });
    if end + 1 >= lines.len() {
      break;
    }
    // The next window repeats the last lines of this one, up to the
    // overlap, but always moves on by at least one line.
    let mut back = end + 1;
    let mut repeated = 0;
    while back > start + 1 {
      let len = lines[back - 1].1.len() + 1;
      if repeated + len > OVERLAP_BYTES || lines[end + 1].1.len() > TARGET_BYTES
      {
        break;
      }
      repeated += len;
      back -= 1;
    }
    start = back;
  }
  out
}

/// A line longer than [`TARGET_BYTES`] in parts of at most that size,
/// cut after a sentence where one ends late enough, else between words,
/// each part after the first repeating up to [`OVERLAP_BYTES`] of the
/// one before.
fn split_line(line: &str) -> Vec<String> {
  let mut out = Vec::new();
  let mut start = 0;
  while start < line.len() {
    if line.len() - start <= TARGET_BYTES {
      out.push(line[start..].to_string());
      break;
    }
    let mut end = floor_char(line, start + TARGET_BYTES);
    let window = &line[start..end];
    let sentence = window
      .rmatch_indices(". ")
      .map(|(i, _)| start + i + 1)
      .find(|&i| i > start + TARGET_BYTES / 2);
    let word = window.rfind(' ').map(|i| start + i).filter(|&i| i > start);
    end = sentence.or(word).unwrap_or(end);
    out.push(line[start..end].trim_end().to_string());
    // Back up by the overlap, to a word's start.
    let back =
      floor_char(line, end.saturating_sub(OVERLAP_BYTES).max(start + 1));
    let next = line[back..end]
      .find(' ')
      .map(|i| back + i + 1)
      .filter(|&i| i < end)
      .unwrap_or(end);
    start = if next > start { next } else { end };
    while start < line.len() && line.as_bytes()[start] == b' ' {
      start += 1;
    }
  }
  out
}

fn floor_char(s: &str, mut i: usize) -> usize {
  i = i.min(s.len());
  while !s.is_char_boundary(i) {
    i -= 1;
  }
  i
}

/// Packs units into chunks; see the module docs. `code`: a chunk's
/// heading is the item it starts with.
fn pack(units: Vec<Unit>, code: bool) -> Vec<Chunk> {
  let mut chunks: Vec<Chunk> = Vec::new();
  let mut cur: Vec<Unit> = Vec::new();
  // Whether the first unit of `cur` repeats the last chunk's end.
  let mut repeated = false;
  let size = |units: &[Unit]| -> usize {
    units.iter().map(|u| u.text.len() + 2).sum::<usize>()
  };
  for u in units {
    if !cur.is_empty() {
      let have = size(&cur);
      let fresh = !(repeated && cur.len() == 1);
      let close = fresh
        && (have + u.text.len() > MAX_BYTES
          || (have >= MIN_BYTES
            && (u.boundary || have + u.text.len() > TARGET_BYTES)));
      if close {
        let last = cur.last().cloned();
        chunks.push(make_chunk(chunks.len(), &cur, repeated, code));
        cur.clear();
        repeated = false;
        if !u.boundary
          && let Some(last) = last
          && last.text.len() <= OVERLAP_BYTES
          && last.text.len() < u.text.len() + OVERLAP_BYTES
          && !is_heading_unit(&last)
        {
          cur.push(last);
          repeated = true;
        }
      } else if !fresh && u.boundary {
        // Only the repeated paragraph so far, and a new section starts:
        // nothing to repeat into it.
        cur.clear();
        repeated = false;
      }
    }
    cur.push(u);
  }
  let only_repeated = repeated && cur.len() == 1;
  if !cur.is_empty() && !only_repeated {
    chunks.push(make_chunk(chunks.len(), &cur, repeated, code));
  }
  chunks
}

fn is_heading_unit(u: &Unit) -> bool {
  u.boundary
    && u
      .heading
      .last()
      .is_some_and(|h| u.text.contains(h.as_str()))
    && u.text.lines().count() == 1
}

fn make_chunk(n: usize, units: &[Unit], repeated: bool, code: bool) -> Chunk {
  // A chunk over several pages marks where each starts (`[p. 12]`), so
  // the model can cite the page itself.
  let first_page = units.iter().find_map(|u| u.page);
  let several = units
    .iter()
    .any(|u| u.page.is_some() && u.page != first_page);
  let mut text = String::new();
  let mut prev: Option<&Unit> = None;
  for u in units {
    if let Some(p) = prev {
      let sep = match (p.lines, u.lines) {
        (Some((_, a)), Some((b, _))) if b == a => " ".to_string(),
        (Some((_, a)), Some((b, _))) if b > a => "\n".repeat((b - a) as usize),
        _ => "\n\n".to_string(),
      };
      text.push_str(&sep);
    }
    let new_page = prev.is_none_or(|p| p.page != u.page);
    if several
      && new_page
      && let Some(page) = u.page
    {
      text.push_str(&format!("[p. {page}] "));
    }
    text.push_str(&u.text);
    prev = Some(u);
  }
  let pages = {
    let ps: Vec<u32> = units.iter().filter_map(|u| u.page).collect();
    match (ps.iter().min(), ps.iter().max()) {
      (Some(a), Some(b)) => Some((*a, *b)),
      _ => None,
    }
  };
  let lines = {
    let ls: Vec<(u32, u32)> = units.iter().filter_map(|u| u.lines).collect();
    match (ls.iter().map(|l| l.0).min(), ls.iter().map(|l| l.1).max()) {
      (Some(a), Some(b)) => Some((a, b)),
      _ => None,
    }
  };
  let heading = if code {
    // The first item it starts (not one it repeats), else any line.
    let own_units = if repeated && units.len() > 1 {
      &units[1..]
    } else {
      units
    };
    let sigs: Vec<String> = own_units
      .iter()
      .filter_map(|u| signature(&u.text))
      .collect();
    sigs
      .iter()
      .find(|s| is_item(s))
      .or(sigs.first())
      .cloned()
      .into_iter()
      .collect()
  } else {
    // The headings of most of its own text (not what it repeats).
    let own_units = if repeated && units.len() > 1 {
      &units[1..]
    } else {
      units
    };
    let mut shares: Vec<(&Vec<String>, usize)> = Vec::new();
    for u in own_units {
      match shares.iter_mut().find(|(h, _)| **h == u.heading) {
        Some(s) => s.1 += u.text.len(),
        None => shares.push((&u.heading, u.text.len())),
      }
    }
    let mut best = shares.first().map(|s| s.0.clone()).unwrap_or_default();
    let mut most = 0;
    for (h, n) in shares {
      if n > most {
        most = n;
        best = h.clone();
      }
    }
    best
  };
  Chunk {
    n: n as u32,
    text,
    heading,
    pages,
    lines,
  }
}

// Markdown.

/// `## Title` → (2, "Title").
fn atx_heading(line: &str) -> Option<(u8, String)> {
  let t = line.trim_start();
  if line.len() - t.len() > 3 {
    return None;
  }
  let hashes = t.bytes().take_while(|b| *b == b'#').count();
  if hashes == 0 || hashes > 6 {
    return None;
  }
  let rest = &t[hashes..];
  if !rest.is_empty() && !rest.starts_with([' ', '\t']) {
    return None;
  }
  let title = rest.trim().trim_end_matches('#').trim();
  (!title.is_empty()).then(|| (hashes as u8, title.to_string()))
}

fn fence(line: &str) -> Option<&str> {
  let t = line.trim_start();
  if t.starts_with("```") {
    Some("```")
  } else if t.starts_with("~~~") {
    Some("~~~")
  } else {
    None
  }
}

fn markdown_units(lines: &[&str]) -> (Vec<Unit>, Vec<Heading>) {
  let mut units = Vec::new();
  let mut headings = Vec::new();
  let mut path: Vec<(u8, String)> = Vec::new();
  let mut i = 0;
  let mut boundary = false;
  while i < lines.len() {
    let line = lines[i];
    if line.trim().is_empty() {
      i += 1;
      continue;
    }
    // A heading: `# Title`, or a line underlined with `===` or `---`.
    let setext = lines.get(i + 1).and_then(|next| {
      let n = next.trim();
      let para_end = i == 0 || lines[i - 1].trim().is_empty();
      if para_end && n.len() >= 2 && fence(line).is_none() {
        if n.bytes().all(|b| b == b'=') {
          return Some(1u8);
        }
        if n.bytes().all(|b| b == b'-') && !line.trim_start().starts_with('-') {
          return Some(2);
        }
      }
      None
    });
    let heading = atx_heading(line)
      .or_else(|| setext.map(|l| (l, line.trim().to_string())));
    if let Some((level, title)) = heading {
      let end = if setext.is_some() && atx_heading(line).is_none() {
        i + 2
      } else {
        i + 1
      };
      enter(&mut path, level, &title);
      headings.push(Heading {
        level,
        title,
        page: None,
        line: Some(i as u32 + 1),
      });
      units.push(Unit {
        text: lines[i..end].join("\n"),
        lines: Some((i as u32 + 1, end as u32)),
        page: None,
        heading: path_titles(&path),
        boundary: true,
      });
      boundary = false;
      i = end;
      continue;
    }
    // A fenced block, whole; else a paragraph.
    let start = i;
    if let Some(marker) = fence(line) {
      i += 1;
      while i < lines.len() && !lines[i].trim_start().starts_with(marker) {
        i += 1;
      }
      i = (i + 1).min(lines.len());
    } else {
      while i < lines.len()
        && !lines[i].trim().is_empty()
        && (i == start
          || (atx_heading(lines[i]).is_none() && fence(lines[i]).is_none()))
      {
        i += 1;
      }
    }
    for piece in split_long(&numbered(lines, start, i)) {
      units.push(Unit {
        text: piece.text,
        lines: piece.lines,
        page: None,
        heading: path_titles(&path),
        boundary,
      });
      boundary = false;
    }
  }
  (units, headings)
}

// Plain text.

/// Whether a line on its own looks like a heading, and its level:
/// `CHAPTER IV.`, `Part Two`, `2.3 Results`, a short line in capitals.
pub fn heading_like(line: &str) -> Option<u8> {
  let t = line.trim();
  if t.len() < 3 || t.len() > 80 || t.ends_with([',', ';', ':']) {
    return None;
  }
  let first = t.split_whitespace().next().unwrap_or("");
  let word = first.trim_end_matches(['.', ':']).to_lowercase();
  if matches!(
    word.as_str(),
    "chapter" | "part" | "book" | "appendix" | "kapitel" | "teil" | "anhang"
  ) && t.split_whitespace().count() <= 8
  {
    return Some(1);
  }
  // `2.3 Results`, `2.3. Results`: one level per number.
  let numbers: Vec<&str> = first.trim_end_matches('.').split('.').collect();
  if numbers.len() <= 4
    && numbers.iter().all(|n| !n.is_empty() && n.len() <= 3)
    && numbers
      .iter()
      .all(|n| n.bytes().all(|b| b.is_ascii_digit()))
    && t.split_whitespace().count() >= 2
    && t.split_whitespace().count() <= 12
    && t[first.len()..]
      .trim_start()
      .starts_with(char::is_uppercase)
    && !t.ends_with('.')
  {
    return Some(numbers.len() as u8);
  }
  let letters: Vec<char> = t.chars().filter(|c| c.is_alphabetic()).collect();
  if letters.len() >= 4
    && letters.iter().all(|c| c.is_uppercase())
    && t.split_whitespace().count() <= 8
  {
    return Some(1);
  }
  None
}

fn clean_title(line: &str) -> String {
  line.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn text_units(lines: &[&str]) -> (Vec<Unit>, Vec<Heading>) {
  let mut units = Vec::new();
  let mut headings = Vec::new();
  let mut path: Vec<(u8, String)> = Vec::new();
  let mut i = 0;
  while i < lines.len() {
    if lines[i].trim().is_empty() {
      i += 1;
      continue;
    }
    let start = i;
    while i < lines.len() && !lines[i].trim().is_empty() {
      i += 1;
    }
    let mut boundary = false;
    if i - start == 1
      && let Some(level) = heading_like(lines[start])
    {
      let title = clean_title(lines[start]);
      enter(&mut path, level, &title);
      headings.push(Heading {
        level,
        title,
        page: None,
        line: Some(start as u32 + 1),
      });
      boundary = true;
    }
    for piece in split_long(&numbered(lines, start, i)) {
      units.push(Unit {
        text: piece.text,
        lines: piece.lines,
        page: None,
        heading: path_titles(&path),
        boundary,
      });
      boundary = false;
    }
  }
  (units, headings)
}

// Code.

/// A line that closes a block rather than starting an item.
fn closes(line: &str) -> bool {
  let t = line.trim();
  t.starts_with(['}', ')', ']'])
    || matches!(t, "end" | "fi" | "done" | "esac" | "endif" | "endfunction")
}

/// Keywords that start a top-level item worth naming in the outline.
const ITEM_WORDS: &[&str] = &[
  "fn",
  "pub",
  "struct",
  "enum",
  "impl",
  "trait",
  "mod",
  "type",
  "const",
  "static",
  "class",
  "def",
  "async",
  "function",
  "interface",
  "export",
  "func",
  "package",
  "module",
  "namespace",
  "public",
  "private",
  "protected",
  "object",
  "record",
  "union",
  "macro_rules!",
  "template",
  "local",
  "abstract",
  "final",
  "sealed",
  "data",
  "val",
  "var",
  "let",
  "unsafe",
];

/// The first line of an item, when the unit starts one: not a comment or
/// attribute, with no indentation.
fn signature(text: &str) -> Option<String> {
  for line in text.lines() {
    let t = line.trim_end();
    if t.trim().is_empty() {
      continue;
    }
    let comment = ["//", "#", "/*", "*", "--", ";", "@", "\"\"\"", "'''"]
      .iter()
      .any(|c| t.trim_start().starts_with(c));
    if comment || t.starts_with([' ', '\t']) || closes(t) {
      continue;
    }
    let mut s: String = t.chars().take(100).collect();
    if s.len() < t.len() {
      s.push('…');
    }
    return Some(s.trim_end_matches('{').trim_end().to_string());
  }
  None
}

fn is_item(sig: &str) -> bool {
  let first = sig.split_whitespace().next().unwrap_or("");
  let first = first.split('(').next().unwrap_or(first);
  ITEM_WORDS.contains(&first)
}

fn code_units(lines: &[&str]) -> (Vec<Unit>, Vec<Heading>) {
  let mut units = Vec::new();
  let mut headings = Vec::new();
  // Blocks: a new one starts at an unindented line after a blank line
  // (comments and attributes right above an item belong to it).
  let mut starts = Vec::new();
  for i in 0..lines.len() {
    let l = lines[i];
    if l.trim().is_empty() {
      continue;
    }
    let after_blank = i == 0 || lines[i - 1].trim().is_empty();
    if after_blank && !l.starts_with([' ', '\t']) && !closes(l) {
      starts.push(i);
    }
  }
  if starts.first() != Some(&0) {
    starts.insert(0, 0);
  }
  for (k, &start) in starts.iter().enumerate() {
    let mut end = starts.get(k + 1).copied().unwrap_or(lines.len());
    while end > start && lines[end - 1].trim().is_empty() {
      end -= 1;
    }
    if end == start {
      continue;
    }
    let block = lines[start..end].join("\n");
    if let Some(sig) = signature(&block)
      && is_item(&sig)
    {
      let at = (start..end)
        .find(|&i| lines[i].trim_end().starts_with(sig.trim_end_matches('…')))
        .unwrap_or(start);
      headings.push(Heading {
        level: 1,
        title: sig,
        page: None,
        line: Some(at as u32 + 1),
      });
    }
    for piece in split_long(&numbered(lines, start, end)) {
      units.push(Unit {
        text: piece.text,
        lines: piece.lines,
        page: None,
        heading: Vec::new(),
        boundary: false,
      });
    }
  }
  (units, headings)
}

// PDFs.

/// A line with its digits taken out and spaces squeezed, so running
/// headers with page numbers compare equal.
fn normalized(line: &str) -> String {
  line
    .chars()
    .filter(|c| !c.is_ascii_digit())
    .collect::<String>()
    .split_whitespace()
    .collect::<Vec<_>>()
    .join(" ")
}

/// Lines that stand at the top or bottom of many pages (running headers
/// and footers, page numbers), normalized: short lines among the first
/// or last two of a page of at least five lines, on at least half of the
/// pages (and three) of a document of at least four.
fn running_lines(pages: &[String]) -> std::collections::HashSet<String> {
  use std::collections::{HashMap, HashSet};
  let mut out = HashSet::new();
  if pages.len() < 4 {
    return out;
  }
  let mut counts: HashMap<String, usize> = HashMap::new();
  for page in pages {
    let lines: Vec<&str> =
      page.lines().filter(|l| !l.trim().is_empty()).collect();
    let mut seen = HashSet::new();
    let n = lines.len();
    // A header goes with a body: a page of a few lines has neither (and
    // its lines may all look alike, numbers aside).
    if n < 5 {
      continue;
    }
    for (i, l) in lines.iter().enumerate() {
      // Running headers are short lines at the very top or bottom.
      if (i < 2 || i + 2 >= n) && l.trim().len() <= 100 {
        let key = normalized(l);
        if seen.insert(key.clone()) {
          *counts.entry(key).or_default() += 1;
        }
      }
    }
  }
  let need = pages.len().div_ceil(2).max(3);
  for (line, n) in counts {
    if n >= need {
      out.insert(line);
    }
  }
  // The empty key stands for lines of digits only: page numbers.
  out
}
