use std::sync::Arc;

use super::chunk::{
  Format, MAX_BYTES, OVERLAP_BYTES, cut_pdf, cut_text, heading_like,
};
use super::search::At;
use super::store::Scope;
use super::*;
use crate::attach::from_bytes;
use crate::memory::embed::{Embedder, QueryVector};
use crate::memory::store::VectorModel;
use serde_json::{Value, json};

/// Paragraphs of `words` words each, numbered so every one differs.
fn prose(paragraphs: usize, words: usize, topic: &str) -> String {
  (0..paragraphs)
    .map(|p| {
      let body: Vec<String> = (0..words)
        .map(|w| format!("{topic}{}", (p * 7 + w) % 13))
        .collect();
      format!("Paragraph {p} about {topic}: {}.", body.join(" "))
    })
    .collect::<Vec<_>>()
    .join("\n\n")
}

#[test]
fn markdown_is_cut_by_heading_with_lines_and_paths() {
  let mut md = String::from("# Guide\n\nShort intro.\n\n## Install\n\n");
  md.push_str(&prose(12, 60, "install"));
  md.push_str("\n\n```sh\ncargo install chook\n\nchook --help\n```\n\n");
  md.push_str("### Linux\n\nUse the package.\n\n## Usage\n\n");
  md.push_str(&prose(3, 30, "usage"));
  md.push('\n');
  let cut = cut_text(Format::Markdown, &md);
  let titles: Vec<(u8, &str, Option<u32>)> = cut
    .headings
    .iter()
    .map(|h| (h.level, h.title.as_str(), h.line))
    .collect();
  assert_eq!(
    titles,
    [
      (1, "Guide", Some(1)),
      (2, "Install", Some(5)),
      (3, "Linux", Some(37)),
      (2, "Usage", Some(41)),
    ]
  );
  let lines: Vec<&str> = md.lines().collect();
  for c in &cut.chunks {
    assert!(
      c.text.len() <= MAX_BYTES + OVERLAP_BYTES,
      "{}",
      c.text.len()
    );
    // The text is exactly the lines it says it is.
    let (a, b) = c.lines.unwrap();
    let want = lines[a as usize - 1..b as usize].join("\n");
    assert_eq!(c.text, want, "chunk {}", c.n);
  }
  let numbers: Vec<u32> = cut.chunks.iter().map(|c| c.n).collect();
  assert_eq!(numbers, (0..cut.chunks.len() as u32).collect::<Vec<_>>());
  // The fenced block stays whole, under Install.
  let fenced = cut
    .chunks
    .iter()
    .find(|c| c.text.contains("cargo install chook"))
    .unwrap();
  assert!(fenced.text.contains("chook --help"));
  assert_eq!(fenced.heading, ["Guide", "Install"]);
  let linux = cut
    .chunks
    .iter()
    .find(|c| c.text.contains("Use the package"))
    .unwrap();
  assert!(linux.heading.starts_with(&["Guide".to_string()]));
  // The short Linux section joins Usage, under the heading of most of
  // its text.
  let usage = cut.chunks.last().unwrap();
  assert_eq!(usage.heading, ["Guide", "Usage"]);
  assert!(usage.text.starts_with("### Linux"), "{}", usage.text);
  // The long Install section takes several chunks, which overlap by a
  // paragraph at most and never across a heading.
  let install: Vec<_> = cut
    .chunks
    .iter()
    .filter(|c| c.heading == ["Guide", "Install"])
    .collect();
  assert!(install.len() >= 3, "{}", install.len());
  for pair in install.windows(2) {
    let (a, b) = (pair[0].lines.unwrap(), pair[1].lines.unwrap());
    assert!(b.0 > a.0 && b.0 <= a.1 + 2, "{a:?} {b:?}");
  }
  // The same text is always cut the same way.
  assert_eq!(cut_text(Format::Markdown, &md), cut);
}

#[test]
fn plain_text_finds_chapters_and_cuts_long_lines_between_words() {
  let long_line = (0..900)
    .map(|i| format!("word{i}"))
    .collect::<Vec<_>>()
    .join(" ");
  let text = format!(
    "CHAPTER I.\n\n{}\n\nCHAPTER II.\n\n{long_line}\n\n2.3 Results of the \
     trial\n\nThe results were good.\n",
    prose(4, 40, "whale")
  );
  let cut = cut_text(Format::Text, &text);
  let titles: Vec<&str> =
    cut.headings.iter().map(|h| h.title.as_str()).collect();
  assert_eq!(
    titles,
    ["CHAPTER I.", "CHAPTER II.", "2.3 Results of the trial"]
  );
  assert_eq!(cut.headings[2].level, 2);
  let pieces: Vec<_> = cut
    .chunks
    .iter()
    .filter(|c| c.text.contains("word1 "))
    .collect();
  assert!(!pieces.is_empty());
  let at =
    text.lines().position(|l| l.starts_with("word0 ")).unwrap() as u32 + 1;
  let long: Vec<_> = cut
    .chunks
    .iter()
    .filter(|c| c.lines == Some((at, at)))
    .collect();
  assert!(long.len() >= 2, "a long line is split: {}", long.len());
  for c in &long {
    assert!(!c.text.starts_with(' ') && !c.text.ends_with(' '));
    assert!(
      c.text.split(' ').all(|w| w.starts_with("word")),
      "whole words"
    );
    assert_eq!(c.heading, ["CHAPTER II."]);
  }
  // Consecutive parts of the line share a little text.
  let a: Vec<&str> = long[0].text.split(' ').collect();
  let b: Vec<&str> = long[1].text.split(' ').collect();
  assert!(a.contains(&b[0]), "overlap");
  assert!(
    cut.chunks.last().unwrap().heading
      == ["CHAPTER II.", "2.3 Results of the trial"]
  );
  for (line, level) in [
    ("CHAPTER IV.", Some(1)),
    ("Part Two", Some(1)),
    ("2.3 Results", Some(2)),
    ("1 Introduction", Some(1)),
    ("THE END OF THE BEGINNING", Some(1)),
    ("It was a dark and stormy night.", None),
    ("2.3 is more than 2.", None),
    ("Call me Ishmael,", None),
  ] {
    assert_eq!(heading_like(line), level, "{line}");
  }
}

#[test]
fn code_is_cut_by_item_with_signatures() {
  let mut code = String::from("//! A module.\n\nuse std::io;\n\n");
  for i in 0..30 {
    code.push_str(&format!(
      "/// Does thing {i}.\npub fn thing_{i}(x: u32) -> u32 {{\n  let y = x \
       + {i};\n  y * 2\n}}\n\n"
    ));
  }
  code.push_str("impl Big {\n");
  for i in 0..200 {
    code.push_str(&format!("  fn line_{i}(&self) -> u32 {{ {i} }}\n"));
  }
  code.push_str("}\n");
  let cut = cut_text(Format::of_text("lib.rs", &code), &code);
  let items: Vec<&str> =
    cut.headings.iter().map(|h| h.title.as_str()).collect();
  assert_eq!(items[0], "pub fn thing_0(x: u32) -> u32");
  assert_eq!(cut.headings[0].line, Some(6));
  assert_eq!(*items.last().unwrap(), "impl Big");
  let lines: Vec<&str> = code.lines().collect();
  for c in &cut.chunks {
    let (a, b) = c.lines.unwrap();
    assert_eq!(c.text, lines[a as usize - 1..b as usize].join("\n"));
  }
  // The long impl is cut into windows that overlap by a few lines.
  let big: Vec<_> = cut
    .chunks
    .iter()
    .filter(|c| c.text.contains("fn line_"))
    .collect();
  assert!(big.len() >= 3);
  for pair in big.windows(2) {
    let (a, b) = (pair[0].lines.unwrap(), pair[1].lines.unwrap());
    assert!(b.0 <= a.1 && b.0 > a.0, "{a:?} {b:?}");
  }
  let first = cut
    .chunks
    .iter()
    .find(|c| c.text.contains("thing_3"))
    .unwrap();
  assert!(
    first.heading[0].starts_with("pub fn thing_"),
    "{:?}",
    first.heading
  );
}

#[test]
fn formats_are_told_by_name_and_first_line() {
  assert_eq!(Format::of_text("a.md", "x"), Format::Markdown);
  assert_eq!(Format::of_text("notes", "# Title\n"), Format::Markdown);
  assert_eq!(Format::of_text("notes.txt", "# Title\n"), Format::Markdown);
  assert_eq!(Format::of_text("main.py", "# comment\n"), Format::Code);
  assert_eq!(
    Format::of_text("moby.txt", "Call me Ishmael."),
    Format::Text
  );
}

/// Pages of a book: a running header, a chapter heading on some pages,
/// paragraphs, the page number at the bottom.
fn book_pages(n: usize) -> Vec<String> {
  (0..n)
    .map(|i| {
      let mut p = String::from("THE TEST BOOK OF THINGS\n\n");
      if i % 5 == 0 {
        p.push_str(&format!("CHAPTER {}\n\n", i / 5 + 1));
      }
      p.push_str(&prose(3, 70, &format!("page{i}x")));
      p.push_str(&format!("\n\n{}\n", i + 1));
      p
    })
    .collect()
}

#[test]
fn pdfs_are_cut_by_page_under_their_bookmarks() {
  let pages = book_pages(12);
  let marks = vec![
    (1, "Part One".to_string(), 1),
    (2, "Early things".to_string(), 2),
    (1, "Part Two".to_string(), 7),
  ];
  let cut = cut_pdf(&pages, &marks);
  assert_eq!(cut.headings.len(), 3);
  for c in &cut.chunks {
    let (a, b) = c.pages.unwrap();
    assert!(a <= b && b <= 12);
    // Running headers and page numbers are left out.
    assert!(!c.text.contains("THE TEST BOOK"), "{}", c.text);
    assert!(c.text.contains(&format!("page{}x", a - 1)));
    let want: &[&str] = match a {
      1 => &["Part One"],
      2..=6 => &["Part One", "Early things"],
      _ => &["Part Two"],
    };
    assert_eq!(c.heading, want, "page {a}");
  }
  // Every page is in some chunk; chunks stay within their page.
  for p in 1..=12u32 {
    assert!(
      cut.chunks.iter().any(|c| c.pages == Some((p, p))),
      "page {p}"
    );
  }
  // Without bookmarks the chapter lines become the headings.
  let guessed = cut_pdf(&pages, &[]);
  let titles: Vec<(String, Option<u32>)> = guessed
    .headings
    .iter()
    .map(|h| (h.title.clone(), h.page))
    .collect();
  assert_eq!(
    titles,
    [
      ("CHAPTER 1".to_string(), Some(1)),
      ("CHAPTER 2".to_string(), Some(6)),
      ("CHAPTER 3".to_string(), Some(11)),
    ]
  );
  assert_eq!(cut_pdf(&pages, &marks), cut);
}

#[test]
fn small_files_are_sent_and_large_ones_indexed() {
  let small = from_bytes("a.md", b"# A\n\nsmall\n").unwrap();
  assert_eq!(plan(&small, true), Plan::Send);
  // 20,000 tokens is about 80 KB of text.
  let edge = "x".repeat(80_000);
  assert_eq!(
    plan(&from_bytes("e.txt", edge.as_bytes()).unwrap(), false),
    Plan::Send
  );
  let big = "line of text\n".repeat(7000);
  let big = from_bytes("big.txt", big.as_bytes()).unwrap();
  assert_eq!(plan(&big, true), Plan::Index);
  // Over the 200 KB the text is cut to, the whole text decides.
  let huge = "y".repeat(99) + "\n";
  let huge = from_bytes("huge.log", huge.repeat(5000).as_bytes()).unwrap();
  assert_eq!(plan(&huge, false), Plan::Index);
  let image =
    from_bytes("p.png", &crate::attach::samples::png(40, 20)).unwrap();
  assert_eq!(plan(&image, false), Plan::Send);
  // A PDF: the Claude API reads it up to 100 pages; the others get its
  // text, which here is short.
  let short =
    from_bytes("s.pdf", &crate::attach::samples::pdf("Hi", 2)).unwrap();
  assert_eq!(plan(&short, true), Plan::Send);
  assert_eq!(plan(&short, false), Plan::Send);
  let long =
    from_bytes("l.pdf", &crate::attach::samples::pdf("Hi", 101)).unwrap();
  assert_eq!(plan(&long, true), Plan::Index);
  assert_eq!(plan(&long, false), Plan::Send, "its text is short");
  let wordy = book_pdf(&book_pages(60), &[]);
  let wordy = from_bytes("w.pdf", &wordy).unwrap();
  assert_eq!(plan(&wordy, true), Plan::Send);
  assert_eq!(plan(&wordy, false), Plan::Index, "its text is long");
}

// A PDF with pages of several lines and bookmarks, for the tests.

fn escape(s: &str) -> String {
  s.replace('\\', "\\\\")
    .replace('(', "\\(")
    .replace(')', "\\)")
}

/// A PDF whose pages hold `pages` (lines; a blank line makes a gap) and
/// whose bookmarks are `marks` (level 1 or 2, title, page from 1).
pub fn book_pdf(pages: &[String], marks: &[(u8, &str, usize)]) -> Vec<u8> {
  let n = pages.len();
  // Objects: 1 catalog, 2 pages, 3 font, then a page and its content per
  // page, then the outline root and one object per bookmark.
  let page_obj = |i: usize| 4 + 2 * i;
  let outline_root = 4 + 2 * n;
  let mark_obj = |k: usize| outline_root + 1 + k;
  let mut objects: Vec<String> = Vec::new();
  let outlines = if marks.is_empty() {
    String::new()
  } else {
    format!(" /Outlines {outline_root} 0 R")
  };
  objects.push(format!("<< /Type /Catalog /Pages 2 0 R{outlines} >>"));
  let kids: Vec<String> =
    (0..n).map(|i| format!("{} 0 R", page_obj(i))).collect();
  objects.push(format!(
    "<< /Type /Pages /Kids [{}] /Count {n} >>",
    kids.join(" ")
  ));
  objects.push(
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding \
     /WinAnsiEncoding >>"
      .into(),
  );
  for (i, page) in pages.iter().enumerate() {
    let mut content = String::from("BT /F1 9 Tf 40 760 Td 11 TL ");
    for line in page.lines() {
      // Long lines wrap, roughly as a typesetter would.
      let mut rest = line;
      loop {
        let cut = if rest.len() > 110 {
          rest[..110].rfind(' ').unwrap_or(110)
        } else {
          rest.len()
        };
        content.push_str(&format!("({}) Tj T* ", escape(&rest[..cut])));
        rest = rest[cut..].trim_start();
        if rest.is_empty() {
          break;
        }
      }
    }
    content.push_str("ET");
    objects.push(format!(
      "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {} 0 \
       R /Resources << /Font << /F1 3 0 R >> >> >>",
      page_obj(i) + 1
    ));
    objects.push(format!(
      "<< /Length {} >>\nstream\n{content}\nendstream",
      content.len()
    ));
  }
  if !marks.is_empty() {
    // Top-level bookmarks in a list; level 2 ones under the one before.
    let top: Vec<usize> =
      (0..marks.len()).filter(|&k| marks[k].0 == 1).collect();
    let children = |p: usize| -> Vec<usize> {
      let next = top.iter().copied().find(|&t| t > p).unwrap_or(marks.len());
      (p + 1..next).collect()
    };
    objects.push(format!(
      "<< /Type /Outlines /First {} 0 R /Last {} 0 R /Count {} >>",
      mark_obj(top[0]),
      mark_obj(*top.last().unwrap()),
      top.len()
    ));
    for (k, (level, title, page)) in marks.iter().enumerate() {
      let siblings = if *level == 1 {
        top.clone()
      } else {
        let parent = top.iter().copied().rfind(|&t| t < k).unwrap();
        children(parent)
      };
      let at = siblings.iter().position(|&s| s == k).unwrap();
      let parent = if *level == 1 {
        outline_root
      } else {
        mark_obj(top.iter().copied().rfind(|&t| t < k).unwrap())
      };
      let mut d = format!(
        "<< /Title ({}) /Parent {parent} 0 R /Dest [{} 0 R /XYZ 0 792 0]",
        escape(title),
        page_obj(page - 1)
      );
      if at > 0 {
        d.push_str(&format!(" /Prev {} 0 R", mark_obj(siblings[at - 1])));
      }
      if at + 1 < siblings.len() {
        d.push_str(&format!(" /Next {} 0 R", mark_obj(siblings[at + 1])));
      }
      if *level == 1 {
        let kids = children(k);
        if !kids.is_empty() {
          d.push_str(&format!(
            " /First {} 0 R /Last {} 0 R /Count {}",
            mark_obj(kids[0]),
            mark_obj(*kids.last().unwrap()),
            kids.len()
          ));
        }
      }
      d.push_str(" >>");
      objects.push(d);
    }
  }
  let mut out = b"%PDF-1.4\n".to_vec();
  let mut offsets = Vec::new();
  for (i, body) in objects.iter().enumerate() {
    offsets.push(out.len());
    out.extend_from_slice(
      format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes(),
    );
  }
  let xref = out.len();
  out.extend_from_slice(
    format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
  );
  for o in offsets {
    out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
  }
  out.extend_from_slice(
    format!(
      "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
      objects.len() + 1
    )
    .as_bytes(),
  );
  out
}

#[test]
fn a_pdfs_bookmarks_and_pages_are_read() {
  let pages = book_pages(8);
  let file = book_pdf(
    &pages,
    &[
      (1, "Part One", 1),
      (2, "Early things", 2),
      (1, "Part Two", 6),
    ],
  );
  let marks = bookmarks(&file);
  assert_eq!(
    marks,
    [
      (1, "Part One".to_string(), 1),
      (2, "Early things".to_string(), 2),
      (1, "Part Two".to_string(), 6),
    ]
  );
  let text = crate::attach::pdf_text(&file).unwrap();
  assert_eq!(text.len(), 8);
  assert!(text[3].contains("page3x"), "{}", text[3]);
  assert!(bookmarks(b"%PDF-1.4 broken").is_empty());
}

// Meaning search with a stand-in model: a bag of words where some words
// mean the same.

struct Words {
  ready: std::sync::atomic::AtomicBool,
}

const DIMS: usize = 256;

fn word_vector(text: &str) -> Vec<f32> {
  let mut v = vec![0f32; DIMS];
  for w in text.split(|c: char| !c.is_alphanumeric()) {
    let w = w.to_lowercase();
    // Filler words carry no meaning here.
    if w.contains(|c: char| c.is_ascii_digit())
      || matches!(w.as_str(), "paragraph" | "about" | "the" | "a" | "my")
    {
      continue;
    }
    let w = match w.as_str() {
      "automobile" | "vehicle" | "cars" => "car",
      "feline" | "kitten" | "cats" => "cat",
      other => other,
    };
    if w.is_empty() {
      continue;
    }
    let h = crate::memory::store::text_hash(w) as usize;
    v[h % DIMS] += 1.0;
  }
  let n = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-6);
  v.iter().map(|x| x / n).collect()
}

impl Embedder for Words {
  fn model(&self) -> Option<VectorModel> {
    Some(VectorModel {
      key: "test:words".into(),
      dims: DIMS,
    })
  }
  fn ready(&self) -> bool {
    self.ready.load(std::sync::atomic::Ordering::SeqCst)
  }
  fn query(&self, text: &str) -> QueryVector {
    QueryVector {
      vector: self.ready().then(|| word_vector(text)),
      note: None,
    }
  }
  fn passages(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
    Ok(texts.iter().map(|t| word_vector(t)).collect())
  }
  fn min_similarity(&self) -> Option<f64> {
    Some(0.2)
  }
}

fn words_model(ready: bool) -> Arc<Words> {
  Arc::new(Words {
    ready: std::sync::atomic::AtomicBool::new(ready),
  })
}

/// A Markdown manual with one fact per section.
fn manual() -> String {
  let mut md = String::from("# Manual\n\n");
  let sections = [
    ("Engines", "The car needs oil every 10000 km."),
    ("Pets", "The cat sleeps sixteen hours a day."),
    ("Weather", "Rain falls mostly in November here."),
    ("Money", "Invoices are paid within thirty days."),
  ];
  for (i, (title, fact)) in sections.iter().enumerate() {
    md.push_str(&format!("## {title}\n\n"));
    md.push_str(&prose(20, 50, &format!("filler{i}n")));
    md.push_str(&format!("\n\n{fact}\n\n"));
    md.push_str(&prose(20, 50, &format!("padding{i}n")));
    md.push_str("\n\n");
  }
  md
}

fn data_dir() -> tempfile::TempDir {
  tempfile::tempdir().unwrap()
}

fn project(root: &Path) -> ProjectRef {
  ProjectRef::at(root).with_remote("https://example.org/me/manual.git")
}

/// A saved conversation file, so the sweep keeps its documents.
fn save_conversation(data: &Path, id: &str) {
  std::fs::create_dir_all(data.join("conversations")).unwrap();
  std::fs::write(data.join("conversations").join(format!("{id}.json")), "{}")
    .unwrap();
}

fn index_manual(docs: &Documents, conv: &str) -> Attachment {
  let a = from_bytes("manual.md", manual().as_bytes()).unwrap();
  assert_eq!(plan(&a, true), Plan::Index);
  let seen = std::cell::RefCell::new(Vec::new());
  let indexed = docs
    .index(conv, &a, &|stage, done, total| {
      seen.borrow_mut().push((stage.to_string(), done, total))
    })
    .unwrap();
  let stages: Vec<String> = seen.borrow().iter().map(|s| s.0.clone()).collect();
  assert!(stages.contains(&"chunking".to_string()), "{stages:?}");
  assert!(stages.contains(&"indexing".to_string()), "{stages:?}");
  indexed
}

#[test]
fn an_indexed_document_is_searched_by_words_without_a_model() {
  let data = data_dir();
  let docs = Documents::open(data.path(), None);
  assert!(!docs.any());
  assert_eq!(docs.prompt(), "");
  let a = index_manual(&docs, "c1");
  let Content::Document {
    ref id,
    chunks,
    ref outline,
    text_tokens,
    ..
  } = a.content
  else {
    panic!("{a:?}")
  };
  assert!(chunks > 8, "{chunks}");
  assert!(text_tokens > 20_000);
  assert!(outline.contains("- Engines (line"), "{outline}");
  assert!(outline.contains("indexed in"), "{outline}");
  // What the model gets: the outline, a fraction of the text.
  let sent = a.as_text();
  assert!(sent.starts_with("<document name=\"manual.md\""), "{sent}");
  assert!(sent.contains("search_document"));
  assert!(
    a.tokens("claude-x", true) < 1000,
    "{}",
    a.tokens("claude-x", true)
  );
  assert!(docs.any());
  assert!(docs.prompt().contains("## Documents"));
  let found = docs.search("oil every km", None, 3).unwrap();
  assert!(!found.meaning);
  let top = &found.hits[0];
  assert_eq!(top.doc.id, *id);
  assert!(
    top.passage.text.contains("needs oil"),
    "{}",
    top.passage.text
  );
  assert_eq!(top.passage.heading, ["Manual", "Engines"]);
  assert_eq!(top.words, ["oil", "every", "km"]);
  assert!(!top.meaning);
  assert!((top.score - 1.0).abs() < 1e-9);
  // Words it does not contain: nothing.
  assert!(docs.search("automobile", None, 3).unwrap().hits.is_empty());
  // The tool's text cites the lines and the section.
  let text = tools::call(&docs, "search_document", r#"{"query": "oil km"}"#);
  assert!(
    text.starts_with("2 passages for \"oil km\" (by words only)"),
    "{text}"
  );
  assert!(text.contains("manual.md · lines "), "{text}");
  assert!(text.contains("Manual › Engines · passage "), "{text}");
  assert!(text.contains("(words: oil, km)"), "{text}");
  assert!(text.contains("Cite the pages or sections"), "{text}");
  assert!(
    tools::summary(&text).starts_with("2 passages: lines "),
    "{}",
    tools::summary(&text)
  );
}

#[test]
fn meaning_search_finds_other_words_and_says_so() {
  let data = data_dir();
  let docs = Documents::open(data.path(), None);
  docs.set_embedder(words_model(true));
  index_manual(&docs, "c1");
  let listed = docs.list().unwrap();
  assert_eq!(listed[0].doc.vectors.as_deref(), Some("test:words"));
  let found = docs.search("my automobile", None, 3).unwrap();
  assert!(found.meaning);
  let top = &found.hits[0];
  assert!(
    top.passage.text.contains("The car needs oil"),
    "{}",
    top.passage.text
  );
  assert!(top.meaning && top.words.is_empty());
  let text = tools::search_text("my automobile", &found);
  assert!(text.contains("(by words and meaning)"), "{text}");
  assert!(text.contains("(similar in meaning)"), "{text}");
  // Both at once.
  let found = docs.search("kitten sleeps", None, 1).unwrap();
  assert!(found.hits[0].passage.text.contains("cat sleeps"));
  assert!(found.hits[0].meaning);
  assert_eq!(found.hits[0].words, ["sleeps"]);
}

#[test]
fn vectors_are_filled_in_once_the_model_is_ready() {
  let data = data_dir();
  let docs = Documents::open(data.path(), None);
  let model = words_model(false);
  docs.set_embedder(model.clone());
  index_manual(&docs, "c1");
  assert_eq!(docs.list().unwrap()[0].doc.vectors, None);
  assert_eq!(docs.fill_vectors().unwrap(), 0, "not ready");
  assert!(docs.search("automobile", None, 3).unwrap().hits.is_empty());
  model.ready.store(true, std::sync::atomic::Ordering::SeqCst);
  assert_eq!(docs.fill_vectors().unwrap(), 1);
  assert_eq!(docs.fill_vectors().unwrap(), 0, "once");
  assert!(docs.list().unwrap()[0].doc.vectors.is_some());
  let found = docs.search("automobile", None, 3).unwrap();
  assert!(found.hits[0].passage.text.contains("car needs oil"));
}

#[test]
fn passages_pages_and_sections_are_read_with_their_neighbours() {
  let data = data_dir();
  let docs = Documents::open(data.path(), None);
  let pdf = book_pdf(
    &book_pages(45),
    &[
      (1, "Part One", 1),
      (2, "Early things", 3),
      (1, "Part Two", 11),
    ],
  );
  let a = from_bytes("book.pdf", &pdf).unwrap();
  assert_eq!(plan(&a, false), Plan::Index);
  let a = docs.index("c1", &a, &|_, _, _| {}).unwrap();
  let Content::Document {
    pages, ref outline, ..
  } = a.content
  else {
    panic!()
  };
  assert_eq!(pages, Some(45));
  assert!(outline.starts_with("PDF, 45 pages"), "{outline}");
  assert!(
    outline.contains(
      "- Part One (p. 1)\n  - Early things (p. 3)\n- Part Two (p. 11)"
    ),
    "{outline}"
  );
  let r = docs.read("book.pdf", At::Page(12), 0).unwrap();
  assert!(r.passages.iter().all(|s| s.pages == Some((12, 12))));
  assert!(r.passages[0].text.contains("page11x"));
  let text = tools::read_text(&r);
  assert!(
    text.contains("[book.pdf · p. 12 · Part Two · passage "),
    "{text}"
  );
  let r = docs
    .read("book", At::Section("part two".into()), 0)
    .unwrap();
  assert_eq!(r.section.as_deref(), Some("Part Two"));
  assert_eq!(r.passages[0].pages.unwrap().0, 11);
  let n = r.passages[0].n();
  let r = docs.read("book.pdf", At::Chunk(n), 1).unwrap();
  let ns: Vec<u32> = r.passages.iter().map(|s| s.n()).collect();
  assert_eq!(ns, [n - 1, n, n + 1]);
  // Early things runs from page 3 up to Part Two.
  let r = docs
    .read("book.pdf", At::Section("Early".into()), 0)
    .unwrap();
  let last = r.passages.last().unwrap().pages.unwrap().1;
  assert!(last <= 10 || r.more.is_some(), "{last}");
  // Mistakes say what is there.
  let e = docs
    .read("book.pdf", At::Page(99), 0)
    .unwrap_err()
    .to_string();
  assert!(e.contains("pages 1 to 45"), "{e}");
  let e = docs
    .read("book.pdf", At::Section("Nope".into()), 0)
    .unwrap_err();
  assert!(e.to_string().contains("headings include: Part One"), "{e}");
  let e = docs
    .read("other.pdf", At::Start, 0)
    .unwrap_err()
    .to_string();
  assert!(e.contains("there are: book.pdf"), "{e}");
  let out = tools::call(
    &docs,
    "read_document",
    r#"{"document":"book.pdf","page":3}"#,
  );
  assert!(out.contains("Part One › Early things"), "{out}");
  let out = tools::call(&docs, "read_document", r#"{"page":3}"#);
  assert!(out.starts_with("Error: invalid arguments"), "{out}");
}

#[test]
fn the_same_file_is_indexed_once() {
  let data = data_dir();
  let docs = Documents::open(data.path(), None);
  let a = index_manual(&docs, "c1");
  let again = from_bytes("manual.md", manual().as_bytes()).unwrap();
  let b = docs.index("c1", &again, &|_, _, _| {}).unwrap();
  assert_eq!(a, b);
  assert_eq!(docs.list().unwrap().len(), 1);
}

#[test]
fn a_kept_document_is_found_by_later_conversations_of_the_project() {
  let data = data_dir();
  let work = tempfile::tempdir().unwrap();
  let proj = project(work.path());
  let docs = Documents::open(data.path(), Some(&proj));
  save_conversation(data.path(), "c1");
  index_manual(&docs, "c1");
  let kept = docs.keep("manual.md", p::DocumentScope::Project).unwrap();
  assert!(
    matches!(kept.scope, Scope::Project { ref name, .. } if name == "manual")
  );
  let e = docs
    .keep("manual.md", p::DocumentScope::Project)
    .unwrap_err();
  assert!(
    e.to_string().contains("kept for project manual already"),
    "{e}"
  );
  // The conversation's own set is empty now and gone.
  assert!(!data.path().join("documents/conversations/c1").exists());
  // A later conversation in another clone of the project finds it.
  let clone = tempfile::tempdir().unwrap();
  let later = Documents::open(data.path(), Some(&project(clone.path())));
  later.set_conversation(Some("c2".into()));
  let listed = later.list().unwrap();
  assert_eq!(listed.len(), 1);
  assert!(!listed[0].in_conversation);
  assert_eq!(listed[0].info().scope, p::DocumentScope::Project);
  assert!(
    later.prompt().contains("- manual.md (id d"),
    "{}",
    later.prompt()
  );
  let found = later.search("invoices paid thirty days", None, 1).unwrap();
  assert!(found.hits[0].passage.text.contains("Invoices are paid"));
  // Another project does not.
  let other = Documents::open(
    data.path(),
    Some(
      &ProjectRef::at(clone.path()).with_remote("https://example.org/x.git"),
    ),
  );
  assert!(other.list().unwrap().is_empty());
  // Kept globally, every project sees it; forgotten, nobody.
  later.keep("manual.md", p::DocumentScope::Global).unwrap();
  assert_eq!(other.list().unwrap().len(), 1);
  let gone = other.forget("manual.md").unwrap();
  assert_eq!(gone.doc.name, "manual.md");
  assert!(other.list().unwrap().is_empty());
  assert!(later.search("invoices", None, 3).unwrap().hits.is_empty());
}

#[test]
fn vectors_move_with_a_kept_document() {
  let data = data_dir();
  let work = tempfile::tempdir().unwrap();
  let docs = Documents::open(data.path(), Some(&project(work.path())));
  docs.set_embedder(words_model(true));
  index_manual(&docs, "c1");
  docs.keep("manual.md", p::DocumentScope::Project).unwrap();
  let found = docs.search("automobile", None, 1).unwrap();
  assert!(found.meaning && found.hits[0].passage.text.contains("car needs"));
}

#[test]
fn documents_of_deleted_conversations_are_swept() {
  let data = data_dir();
  let docs = Documents::open(data.path(), None);
  save_conversation(data.path(), "kept");
  index_manual(&docs, "kept");
  index_manual_named(&docs, "gone", "other.md");
  docs.set_conversation(None);
  assert_eq!(docs.sweep(), 1);
  assert!(data.path().join("documents/conversations/kept").exists());
  assert!(!data.path().join("documents/conversations/gone").exists());
}

fn index_manual_named(docs: &Documents, conv: &str, name: &str) {
  let text = manual() + "\nAnother copy.\n";
  let a = from_bytes(name, text.as_bytes()).unwrap();
  docs.index(conv, &a, &|_, _, _| {}).unwrap();
}

#[test]
fn prepare_indexes_large_files_and_sends_the_rest() {
  let data = data_dir();
  let docs = Documents::open(data.path(), None);
  let files = vec![
    from_bytes("small.txt", b"hello\n").unwrap(),
    from_bytes("manual.md", manual().as_bytes()).unwrap(),
  ];
  let events = std::cell::RefCell::new(Vec::new());
  let out = prepare(
    files.clone(),
    Some((&docs, "c1")),
    true,
    &|name, stage, _, _| events.borrow_mut().push(format!("{name}:{stage}")),
  );
  assert!(out.warnings.is_empty());
  assert!(matches!(out.files[0].content, Content::Text { .. }));
  assert!(out.files[0].full.is_none(), "the whole text is not kept");
  assert!(out.files[1].is_document());
  assert!(events.borrow().iter().all(|e| e.starts_with("manual.md:")));
  // Without a document store: as before, cut to the limit.
  let out = prepare(files, None, true, &|_, _, _, _| {});
  assert!(matches!(out.files[1].content, Content::Text { .. }));
  // The saved form keeps the outline, not the text.
  let docs_saved = serde_json::to_string(
    &prepare(
      vec![from_bytes("manual.md", manual().as_bytes()).unwrap()],
      Some((&docs, "c1")),
      true,
      &|_, _, _, _| {},
    )
    .files,
  )
  .unwrap();
  assert!(docs_saved.contains("\"kind\":\"document\""), "{docs_saved}");
  assert!(!docs_saved.contains("padding3n"), "no passage text");
}

#[test]
fn pages_of_one_line_that_look_alike_are_all_kept() {
  // Not running headers: there is nothing else on the pages.
  let pages: Vec<String> = (1..=30)
    .map(|i| format!("Page {i} is about tree number {i}."))
    .collect();
  let cut = cut_pdf(&pages, &[]);
  let text: String = cut.chunks.iter().map(|c| c.text.clone()).collect();
  for i in 1..=30 {
    assert!(text.contains(&format!("tree number {i}.")), "page {i}");
  }
  // Short pages share a chunk, which marks where each page starts.
  let first = &cut.chunks[0];
  assert!(first.pages.unwrap().1 > 1, "{:?}", first.pages);
  assert!(first.text.starts_with("[p. 1] Page 1 is"), "{}", first.text);
  assert!(
    first.text.contains("\n\n[p. 2] Page 2 is"),
    "{}",
    first.text
  );
}

/// Questions about [`HANDBOOK`], mostly in other words than it uses.
const HANDBOOK_QUESTIONS: &[&str] = &[
  "which folders may the model change without asking",
  "how do I stop the model from reading secrets",
  "what happens when a helper wants to ask me something",
  "how are the changes of a helper merged back",
  "how many helpers run at the same time",
  "how does chook check that an update is genuine",
  "what does the sandbox do on Windows",
  "is the network blocked by the sandbox",
  "where is the audit log kept",
  "why was Velopack not chosen",
  "the apt repository signing key",
  "approve a call once or always",
  "Landlock kernel version needed",
  "plan mode only reads",
  "rules in the project's config file override mine",
  "minisign public key",
  "Wie lange darf ein Helfer arbeiten?",
  "nothing in here: quokka recipes for dinner",
];

/// The handbook of the golden test: three chapters of chook's docs, kept
/// as they were so the results stay comparable.
const HANDBOOK: &str = include_str!("../testdata/retrieval/handbook.md");

/// The search results for [`HANDBOOK_QUESTIONS`], one line each: the
/// passages (document, number, score, words, meaning) in order.
fn handbook_results(docs: &Documents, run: &str) -> Vec<(String, Value)> {
  let mut out = Vec::new();
  for q in HANDBOOK_QUESTIONS {
    let found = docs.search(q, None, 8).unwrap();
    let hits: Vec<Value> = found
      .hits
      .iter()
      .map(|h| {
        json!([
          h.doc.name,
          h.passage.n(),
          format!("{:.6}", h.score),
          h.words,
          h.meaning
        ])
      })
      .collect();
    out.push((
      format!("{run}: {q}"),
      json!({"meaning": found.meaning, "hits": hits}),
    ));
  }
  out
}

/// Runs the test `name` (its path below the crate, e.g.
/// `documents::tests::x`) again in a process of its own with muninn's
/// scalar distance kernels, unless this is that process; true when the
/// caller is done. Results recorded to the last digit must not depend on
/// the CPU: muninn picks AVX-512, AVX2 or NEON kernels by what the CPU
/// has, and their sums differ in the last bits (so a similarity of
/// 0.602939 on one is 0.602940 on another, and a tie falls the other
/// way). It reads `MUNINN_ISA` once per process, hence the new one.
pub(crate) fn with_scalar_kernels(name: &str) -> bool {
  const CHILD: &str = "CHOOK_TEST_SCALAR_KERNELS";
  if std::env::var_os(CHILD).is_some() {
    assert_eq!(muninn::simd::kernels().isa, muninn::simd::Isa::Scalar);
    return false;
  }
  let out = std::process::Command::new(std::env::current_exe().unwrap())
    .args(["--exact", name, "--include-ignored", "--test-threads", "1"])
    .arg("--nocapture")
    .env(CHILD, "1")
    .env("MUNINN_ISA", "scalar")
    .output()
    .unwrap();
  let text = String::from_utf8_lossy(&out.stdout).to_string()
    + &String::from_utf8_lossy(&out.stderr);
  assert!(out.status.success(), "{name} with scalar kernels:\n{text}");
  // It ran, and not as filtered out.
  assert!(text.contains("1 passed"), "{text}");
  true
}

/// Compares `lines` (a name and a value each) with the golden file
/// `name` in `src/testdata/retrieval/`, one line each;
/// `CHOOK_BLESS_RETRIEVAL=1` writes it.
pub(crate) fn golden(name: &str, lines: &[(String, Value)]) {
  let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
    .join("src/testdata/retrieval")
    .join(name);
  let text: String = lines.iter().map(|(k, v)| format!("{k}\t{v}\n")).collect();
  if std::env::var_os("CHOOK_BLESS_RETRIEVAL").is_some() {
    std::fs::write(&path, &text).unwrap();
    return;
  }
  let want = std::fs::read_to_string(&path)
    .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
  if want != text {
    let got = path.with_extension("actual");
    std::fs::write(&got, &text).unwrap();
    let first = want
      .lines()
      .zip(text.lines())
      .position(|(a, b)| a != b)
      .unwrap_or(want.lines().count().min(text.lines().count()));
    panic!(
      "search results differ from {} from line {} on (all of them are in \
       {})",
      path.display(),
      first + 1,
      got.display()
    );
  }
}

/// Search gives exactly the results it gave before the retrieval layer
/// was shared with the conversation archive: by words, and by words and
/// meaning (a model of hashed words), on a real handbook and the manual,
/// with a kept document in a second set.
#[test]
fn search_results_match_the_golden_file() {
  let test = "documents::tests::search_results_match_the_golden_file";
  if with_scalar_kernels(test) {
    return;
  }
  let data = data_dir();
  let work = tempfile::tempdir().unwrap();
  let docs = Documents::open(data.path(), Some(&project(work.path())));
  save_conversation(data.path(), "c1");
  let a = from_bytes("handbook.md", HANDBOOK.as_bytes()).unwrap();
  docs.index("c1", &a, &|_, _, _| {}).unwrap();
  index_manual(&docs, "c1");
  docs.keep("manual.md", p::DocumentScope::Project).unwrap();
  let mut lines = handbook_results(&docs, "words");
  let model = words_model(true);
  docs.set_embedder(model);
  assert_eq!(docs.fill_vectors().unwrap(), 2);
  lines.extend(handbook_results(&docs, "meaning"));
  golden("documents-search.txt", &lines);
}

/// The document store written by chook 0.x before the retrieval layer
/// was shared (`src/testdata/retrieval/v1-documents`): a data folder with
/// the manual in conversation `c1` (vectors of [`words_model`]) and the
/// handbook's first chapter kept for the project, and what search found
/// in it then.
const V1_DOCUMENTS: &str = "src/testdata/retrieval/v1-documents";
const V1_QUESTIONS: &[&str] = &[
  "oil every km",
  "my automobile",
  "kitten sleeps",
  "invoices paid thirty days",
  "which folders may the model change without asking",
  "the audit log",
];

fn v1_results(docs: &Documents) -> Value {
  let list: Vec<Value> = docs
    .list()
    .unwrap()
    .iter()
    .map(|l| {
      json!({"name": l.doc.name, "scope": l.scope.label(),
                    "vectors": l.doc.vectors})
    })
    .collect();
  let found: Vec<Value> = V1_QUESTIONS
    .iter()
    .map(|q| {
      let found = docs.search(q, None, 3).unwrap();
      let hits: Vec<Value> = found
        .hits
        .iter()
        .map(|h| {
          json!({"doc": h.doc.name, "n": h.passage.n(),
                 "score": format!("{:.9}", h.score), "words": h.words,
                 "meaning": h.meaning})
        })
        .collect();
      json!({"q": q, "meaning": found.meaning, "hits": hits})
    })
    .collect();
  json!({"list": list, "found": found})
}

fn copy_dir(from: &Path, to: &Path) {
  std::fs::create_dir_all(to).unwrap();
  for e in std::fs::read_dir(from).unwrap() {
    let e = e.unwrap();
    let target = to.join(e.file_name());
    if e.file_type().unwrap().is_dir() {
      copy_dir(&e.path(), &target);
    } else {
      std::fs::copy(e.path(), &target).unwrap();
    }
  }
}

/// Writes [`V1_DOCUMENTS`] (run once, with the code before the change).
#[test]
#[ignore = "writes the fixture"]
fn write_v1_documents_fixture() {
  let test = "documents::tests::write_v1_documents_fixture";
  if with_scalar_kernels(test) {
    return;
  }
  let root = Path::new(env!("CARGO_MANIFEST_DIR")).join(V1_DOCUMENTS);
  let _ = std::fs::remove_dir_all(&root);
  let data = root.join("data");
  let docs = Documents::open(&data, Some(&project(Path::new("/nowhere"))));
  docs.set_embedder(words_model(true));
  save_conversation(&data, "c1");
  save_conversation(&data, "c2");
  let first = HANDBOOK.split("\n# Helper agents").next().unwrap();
  let a = from_bytes("permissions.md", first.as_bytes()).unwrap();
  docs.index("c2", &a, &|_, _, _| {}).unwrap();
  docs
    .keep("permissions.md", p::DocumentScope::Project)
    .unwrap();
  index_manual(&docs, "c1");
  let results = v1_results(&docs);
  std::fs::write(
    root.join("expected.json"),
    serde_json::to_string_pretty(&results).unwrap() + "\n",
  )
  .unwrap();
}

/// Document sets written before the retrieval layer was shared keep
/// working: listed, searched with the same results, and written to.
#[test]
fn documents_stored_before_still_work() {
  let test = "documents::tests::documents_stored_before_still_work";
  if with_scalar_kernels(test) {
    return;
  }
  let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join(V1_DOCUMENTS);
  let tmp = tempfile::tempdir().unwrap();
  copy_dir(&fixture.join("data"), tmp.path());
  let docs = Documents::open(tmp.path(), Some(&project(Path::new("/x"))));
  docs.set_embedder(words_model(true));
  docs.set_conversation(Some("c1".into()));
  let want: Value = serde_json::from_str(
    &std::fs::read_to_string(fixture.join("expected.json")).unwrap(),
  )
  .unwrap();
  assert_eq!(v1_results(&docs), want);
  // Written to: one more document, the manual kept and forgotten.
  index_manual_named(&docs, "c1", "other.md");
  assert_eq!(docs.list().unwrap().len(), 3);
  docs.forget("other.md").unwrap();
  // The same passages (BM25 counts the deleted ones until muninn merges
  // its segments, so scores may move a little).
  let places = |v: &Value| -> Vec<Vec<(Value, Value)>> {
    v["found"]
      .as_array()
      .unwrap()
      .iter()
      .map(|f| {
        f["hits"]
          .as_array()
          .unwrap()
          .iter()
          .map(|h| (h["doc"].clone(), h["n"].clone()))
          .collect()
      })
      .collect()
  };
  assert_eq!(places(&v1_results(&docs)), places(&want));
  docs.keep("manual.md", p::DocumentScope::Global).unwrap();
  let found = docs.search("automobile", None, 1).unwrap();
  assert!(found.meaning && found.hits[0].passage.text.contains("car needs"));
}

#[test]
fn a_large_workbook_is_indexed_by_sheet_and_read_by_range() {
  let data = data_dir();
  let docs = Documents::open(data.path(), None);
  let a = from_bytes("orders.xlsx", &crate::office::fixtures::xlsx_large(4000))
    .unwrap();
  assert_eq!(plan(&a, true), Plan::Index);
  let indexed = docs.index("c1", &a, &|_, _, _| {}).unwrap();
  let Content::Document {
    format,
    ref outline,
    ..
  } = indexed.content
  else {
    panic!("{indexed:?}")
  };
  assert_eq!(format, chook_protocol::DocumentFormat::Spreadsheet);
  // The outline names the sheets with their ranges and header rows.
  assert!(outline.starts_with("spreadsheet, "), "{outline}");
  assert!(
    outline.contains("Sheet \"Sales\" (A1:C4000; header row 1: Region,"),
    "{outline}"
  );
  // Search finds a cell by its value, in its block of rows.
  let found = docs.search("39990", None, 3).unwrap();
  let top = &found.hits[0];
  assert!(top.passage.text.contains("| 3999 | South | 39990 |"));
  assert!(top.passage.heading[0].starts_with("Sheet \"Sales\""));
  assert!(top.passage.heading[1].starts_with("Sales!A"));
  // A range, through the tool.
  let text = tools::call(
    &docs,
    "read_document",
    r#"{"document": "orders.xlsx", "range": "Sales!B2000:C2001"}"#,
  );
  assert!(
    text.contains("Sales!B2000:C2001: rows 2000-2001, columns B-C"),
    "{text}"
  );
  assert!(
    text.contains("| 2001 | 20010 | =B2001*2 → 40020 |"),
    "{text}"
  );
  assert!(!text.contains("North"), "{text}");
  assert_eq!(
    tools::title("read_document", r#"{"document": "o", "range": "A1:B2"}"#),
    "read_document o A1:B2"
  );
  // A section is a sheet or a block.
  let text = tools::call(
    &docs,
    "read_document",
    r#"{"document": "orders.xlsx", "section": "Sales!A1:"}"#,
  );
  assert!(text.contains("| 2 | North | 20 |"), "{text}");
}

#[test]
fn a_large_word_document_is_indexed_by_heading() {
  let data = data_dir();
  let docs = Documents::open(data.path(), None);
  let mut body = String::new();
  for (i, topic) in ["Engines", "Brakes", "Tyres"].iter().enumerate() {
    body.push_str(&format!(
      "<w:p><w:pPr><w:pStyle w:val=\"Heading1\"/></w:pPr><w:r><w:t>{topic}\
       </w:t></w:r></w:p>"
    ));
    for p in 0..400 {
      body.push_str(&format!(
        "<w:p><w:r><w:t>Paragraph {p} of section {i}: the {} need care \
         every {p} km, checked by the crew.</w:t></w:r></w:p>",
        topic.to_lowercase()
      ));
    }
  }
  let a = from_bytes(
    "manual.docx",
    &crate::office::fixtures::docx_with_body(&body),
  )
  .unwrap();
  assert_eq!(plan(&a, true), Plan::Index);
  let indexed = docs.index("c1", &a, &|_, _, _| {}).unwrap();
  let Content::Document { ref outline, .. } = indexed.content else {
    panic!()
  };
  assert!(outline.starts_with("Word document, "), "{outline}");
  assert!(outline.contains("- Brakes (line"), "{outline}");
  let found = docs.search("brakes care", None, 3).unwrap();
  assert_eq!(found.hits[0].passage.heading, ["Brakes"]);
}
