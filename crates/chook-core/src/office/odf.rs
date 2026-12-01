//! OpenDocument text (.odt) and presentations (.odp) as Markdown, like
//! their Word and PowerPoint counterparts ([`super::word`],
//! [`super::slides`]). Spreadsheets (.ods) go through calamine
//! ([`super::sheet`]).
//!
//! Text: `text:h` are headings by their outline level, lists are lists
//! (numbered when their list style numbers that level), tables are
//! Markdown tables, notes become `[^1]`, annotations `[comment 1]` with
//! their author and the text they are on. Tracked changes are kept apart
//! from the text in ODF (`text:tracked-changes`): the text is shown as it
//! reads with them accepted, and they are counted. Headers and footers
//! come from the master pages, once.

use std::collections::HashMap;

use anyhow::{Result, bail};

use super::package::Package;
use super::xml::{Kid, Node};
use super::{Block, Converted, Format, count, join_blocks, md_table, tidy};

const MAX_NEST: usize = 8;
/// The most times a repeated row or cell of a table is written out.
const MAX_REPEAT: usize = 50;

#[derive(Default)]
struct Ctx {
  /// List style → numbered, per level (from 1).
  lists: HashMap<String, HashMap<u8, bool>>,
  /// Notes referenced so far: (label, body text).
  notes: Vec<(String, String)>,
  endnotes: usize,
  comments: Vec<String>,
  /// Annotation ranges open now: name, comment number, the text so far.
  open: Vec<(String, usize, String)>,
  on: HashMap<usize, String>,
  changes: (usize, usize, usize),
  /// Deleted text, for the list at the end: `Ann deleted "text"`.
  deleted: Vec<String>,
  nest: usize,
  /// Lists so far, to keep each one's items together.
  list_no: usize,
}

/// Converts the text document in `pkg`.
pub fn convert_text(pkg: &mut Package) -> Result<Converted> {
  let Some(content) = pkg.xml("content.xml")? else {
    bail!("the document's text (content.xml) is missing");
  };
  let styles = pkg.xml("styles.xml")?;
  let mut cx = Ctx::default();
  cx.read_lists(&content);
  if let Some(s) = &styles {
    cx.read_lists(s);
  }
  let body = content
    .child("body")
    .and_then(|b| b.child("text"))
    .unwrap_or(&content);
  let mut blocks = Vec::new();
  cx.blocks(body, &mut blocks, 0, None);

  let mut heads: Vec<(bool, String)> = Vec::new();
  if let Some(s) = &styles {
    for page in s.find_all("master-page") {
      for k in page.nodes() {
        let footer = k.name.starts_with("footer");
        if !(footer || k.name.starts_with("header")) {
          continue;
        }
        let mut inner = Vec::new();
        cx.nest += 1;
        cx.blocks(k, &mut inner, 0, None);
        cx.nest -= 1;
        let text = inner
          .iter()
          .map(|b| b.text.replace('\n', " "))
          .collect::<Vec<_>>()
          .join(" / ");
        let text = text.trim().to_string();
        if text.is_empty()
          || text
            .chars()
            .all(|c| c.is_ascii_digit() || c.is_whitespace())
          || heads.iter().any(|(f, t)| *f == footer && *t == text)
        {
          continue;
        }
        heads.push((footer, text));
      }
    }
  }

  let mut out = String::new();
  for (footer, text) in &heads {
    let what = if *footer { "Footer" } else { "Header" };
    out.push_str(&format!("{what}: {text}\n"));
  }
  if !out.is_empty() {
    out.push('\n');
  }
  out.push_str(&join_blocks(&blocks));
  if !cx.notes.is_empty() {
    out.push_str("\n\nNotes:\n");
    for (label, text) in &cx.notes {
      out.push_str(&format!("\n[^{label}]: {text}"));
    }
  }
  if !cx.comments.is_empty() {
    out.push_str("\n\nComments:\n");
    for (i, c) in cx.comments.iter().enumerate() {
      out.push_str(&format!("\n- [comment {}] {c}", i + 1));
      if let Some(on) = cx.on.get(&(i + 1)).map(|s| tidy(s)) {
        let on: String = on.replace('\n', " ").chars().take(200).collect();
        if !on.is_empty() {
          out.push_str(&format!(" (on \"{on}\")"));
        }
      }
    }
  }
  if !cx.deleted.is_empty() {
    out.push_str("\n\nTracked changes (shown accepted in the text above):\n\n");
    out.push_str(&cx.deleted.join("\n"));
  }
  let mut notes = Vec::new();
  let (ins, del, fmt) = cx.changes;
  if ins + del + fmt > 0 {
    let mut parts = Vec::new();
    if ins > 0 {
      parts.push(count(ins, "insertion", "insertions"));
    }
    if del > 0 {
      parts.push(count(del, "deletion", "deletions"));
    }
    if fmt > 0 {
      parts.push(count(fmt, "format change", "format changes"));
    }
    notes.push(format!(
      "It has tracked changes ({}) that are not accepted yet: the text \
       shows them accepted (inserted text in, deleted text left out); \
       deleted text is listed at the end.",
      parts.join(", ")
    ));
  }
  if !cx.comments.is_empty() {
    notes.push(format!(
      "It has {}, marked [comment N] in the text and listed at the end.",
      count(cx.comments.len(), "comment", "comments")
    ));
  }
  if !heads.is_empty() {
    notes.push("Its headers and footers are given once, at the top.".into());
  }
  Ok(Converted {
    format: Format::Odt,
    text: out,
    notes,
    sheets: Vec::new(),
    slides: 0,
  })
}

/// Converts the presentation in `pkg`.
pub fn convert_slides(pkg: &mut Package) -> Result<Converted> {
  let Some(content) = pkg.xml("content.xml")? else {
    bail!("the presentation (content.xml) is missing");
  };
  let mut cx = Ctx::default();
  cx.read_lists(&content);
  // Page styles that hide a slide.
  let mut hidden_styles = Vec::new();
  for s in content.find_all("style") {
    if s
      .child("drawing-page-properties")
      .and_then(|p| p.attr("visibility"))
      == Some("hidden")
      && let Some(n) = s.attr("name")
    {
      hidden_styles.push(n.to_string());
    }
  }
  let pres = content
    .child("body")
    .and_then(|b| b.child("presentation"))
    .unwrap_or(&content);
  let mut out = Vec::new();
  let mut hidden = 0;
  let pages: Vec<&Node> = pres.children("page").collect();
  for (i, page) in pages.iter().enumerate() {
    let is_hidden = page
      .attr("style-name")
      .is_some_and(|s| hidden_styles.iter().any(|h| h == s));
    if is_hidden {
      hidden += 1;
    }
    let mut title = String::new();
    let mut blocks = Vec::new();
    let mut note_blocks = Vec::new();
    for k in page.nodes() {
      if k.is("notes") {
        for f in k.nodes() {
          if f.attr("class") == Some("notes") || f.is("frame") {
            cx.blocks(f, &mut note_blocks, 0, None);
          }
        }
        continue;
      }
      if k.attr("class") == Some("title") && title.is_empty() {
        let mut inner = Vec::new();
        cx.blocks(k, &mut inner, 0, None);
        title = inner
          .iter()
          .map(|b| b.text.replace('\n', " "))
          .collect::<Vec<_>>()
          .join(" ");
        continue;
      }
      cx.blocks(k, &mut blocks, 0, None);
    }
    let mut text = format!("## Slide {}", i + 1);
    if !title.trim().is_empty() {
      text.push_str(&format!(": {}", title.trim()));
    }
    if is_hidden {
      text.push_str(" (hidden)");
    }
    let body = join_blocks(&blocks);
    if !body.is_empty() {
      text.push_str("\n\n");
      text.push_str(&body);
    }
    let notes = join_blocks(&note_blocks);
    if !notes.is_empty() {
      text.push_str("\n\nSpeaker notes:\n");
      for l in notes.lines().filter(|l| !l.trim().is_empty()) {
        text.push_str(&format!("\n> {l}"));
      }
    }
    out.push(text);
  }
  let mut notes = Vec::new();
  if hidden > 0 {
    notes.push(format!(
      "{} hidden in the show, marked (hidden).",
      count(hidden, "slide is", "slides are")
    ));
  }
  Ok(Converted {
    format: Format::Odp,
    text: out.join("\n\n"),
    notes,
    sheets: Vec::new(),
    slides: pages.len() as u32,
  })
}

impl Ctx {
  fn read_lists(&mut self, root: &Node) {
    for ls in root.find_all("list-style") {
      let Some(name) = ls.attr("name") else {
        continue;
      };
      let mut levels = HashMap::new();
      for l in ls.nodes() {
        let Some(level) = l.attr("level").and_then(|v| v.parse::<u8>().ok())
        else {
          continue;
        };
        let numbered = l.is("list-level-style-number")
          && l.attr("num-format").is_some_and(|f| !f.is_empty());
        levels.insert(level, numbered);
      }
      self.lists.insert(name.to_string(), levels);
    }
  }

  /// Block-level content of `n`. `depth`: list nesting; `style`: the
  /// list style of the list around.
  fn blocks(
    &mut self,
    n: &Node,
    out: &mut Vec<Block>,
    depth: u8,
    style: Option<&str>,
  ) {
    for k in n.nodes() {
      match k.name.as_str() {
        "h" => {
          let level = k
            .attr("outline-level")
            .and_then(|v| v.parse::<u8>().ok())
            .unwrap_or(1)
            .clamp(1, 6);
          let t = self.para_text(k);
          if !t.is_empty() {
            out.push(Block::para(format!(
              "{} {}",
              "#".repeat(level as usize),
              t.replace('\n', " ")
            )));
          }
        }
        "p" => {
          let t = self.para_text(k);
          if !t.is_empty() {
            out.push(Block::para(t));
          }
        }
        "list" => {
          if depth == 0 {
            self.list_no += 1;
          }
          let st = k.attr("style-name").or(style).map(str::to_string);
          self.list(k, out, depth + 1, st.as_deref());
        }
        "table" => out.push(Block::para(self.table(k))),
        "tracked-changes" => {
          for r in k.children("changed-region") {
            for c in r.nodes() {
              match c.name.as_str() {
                "insertion" => self.changes.0 += 1,
                "deletion" => {
                  self.changes.1 += 1;
                  let who = c
                    .find("creator")
                    .map(|n| n.text())
                    .filter(|a| !a.trim().is_empty());
                  let text: Vec<String> = c
                    .children("p")
                    .chain(c.children("h"))
                    .map(|p| tidy(&p.text()))
                    .filter(|t| !t.is_empty())
                    .collect();
                  let text = text.join(" ");
                  if !text.is_empty() && self.deleted.len() < 100 {
                    let mut short: String = text.chars().take(200).collect();
                    if short.len() < text.len() {
                      short.push('…');
                    }
                    self.deleted.push(match who {
                      Some(a) => format!("- {} deleted \"{short}\"", a.trim()),
                      None => format!("- deleted \"{short}\""),
                    });
                  }
                }
                "format-change" => self.changes.2 += 1,
                _ => {}
              }
            }
          }
        }
        "sequence-decls" | "variable-decls" | "user-field-decls" | "forms"
        | "soft-page-break" | "bookmark" | "bookmark-start"
        | "bookmark-end" | "change" | "change-start" | "change-end"
        | "image" | "notes" => {}
        "annotation" => {
          let mut s = String::new();
          self.inline(k, &mut s);
          if !s.trim().is_empty() {
            out.push(Block::para(s.trim().to_string()));
          }
        }
        // section, frame, text-box, index bodies, shapes, ...
        _ => {
          if self.nest <= MAX_NEST {
            self.nest += 1;
            self.blocks(k, out, depth, style);
            self.nest -= 1;
          }
        }
      }
    }
  }

  fn list(
    &mut self,
    l: &Node,
    out: &mut Vec<Block>,
    depth: u8,
    style: Option<&str>,
  ) {
    let numbered = style
      .and_then(|s| self.lists.get(s))
      .and_then(|lv| lv.get(&depth))
      .copied()
      .unwrap_or(false);
    let mut n = 0;
    for item in l
      .nodes()
      .filter(|i| i.is("list-item") || i.is("list-header"))
    {
      n += 1;
      let marker = if numbered && item.is("list-item") {
        format!("{n}.")
      } else {
        "-".to_string()
      };
      let indent = "  ".repeat(depth.saturating_sub(1).min(8) as usize);
      let mut first = true;
      for k in item.nodes() {
        if k.is("list") {
          let st = k.attr("style-name").or(style).map(str::to_string);
          self.list(k, out, depth + 1, st.as_deref());
          continue;
        }
        let mut inner = Vec::new();
        let wrapper = Node {
          name: "x".into(),
          attrs: Vec::new(),
          kids: vec![Kid::Node(k.clone())],
        };
        self.blocks(&wrapper, &mut inner, depth, style);
        for b in inner {
          let t = b.text.replace('\n', " ");
          let group = self.list_no.to_string();
          if first {
            out.push(Block::item_in(format!("{indent}{marker} {t}"), &group));
            first = false;
          } else {
            out.push(Block::item_in(format!("{indent}  {t}"), &group));
          }
        }
      }
    }
  }

  fn put(&mut self, out: &mut String, s: &str) {
    out.push_str(s);
    for (_, _, c) in &mut self.open {
      c.push_str(s);
    }
  }

  fn para_text(&mut self, p: &Node) -> String {
    let mut s = String::new();
    self.inline(p, &mut s);
    tidy(&s)
  }

  /// The text of a paragraph's content into `out`.
  fn inline(&mut self, n: &Node, out: &mut String) {
    for k in &n.kids {
      let k = match k {
        Kid::Text(t) => {
          let t: String = t
            .chars()
            .map(|c| if c.is_whitespace() { ' ' } else { c })
            .collect();
          self.put(out, &t);
          continue;
        }
        Kid::Node(k) => k,
      };
      match k.name.as_str() {
        "s" => {
          let c = k
            .attr("c")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(1)
            .min(16);
          self.put(out, &" ".repeat(c));
        }
        "tab" => self.put(out, " "),
        "line-break" => self.put(out, "\n"),
        "a" => {
          let mut inner = String::new();
          self.inline(k, &mut inner);
          let href = k.attr("href").filter(|h| !h.starts_with('#'));
          let text = inner.trim();
          match href {
            Some(h) if !text.is_empty() && text != h => {
              out.push_str(&format!("[{text}]({h})"))
            }
            Some(h) => out.push_str(&format!("<{h}>")),
            None => out.push_str(&inner),
          }
        }
        "note" => {
          if self.nest > MAX_NEST {
            continue;
          }
          let endnote = k.attr("note-class") == Some("endnote");
          let label = if endnote {
            self.endnotes += 1;
            format!("e{}", self.endnotes)
          } else {
            format!("{}", self.notes.len() + 1 - self.endnotes)
          };
          let mut inner = Vec::new();
          if let Some(b) = k.child("note-body") {
            self.nest += 1;
            self.blocks(b, &mut inner, 0, None);
            self.nest -= 1;
          }
          let text = inner
            .iter()
            .map(|b| b.text.clone())
            .collect::<Vec<_>>()
            .join(" ");
          self.notes.push((label.clone(), text));
          self.put(out, &format!("[^{label}]"));
        }
        "annotation" => {
          let author = k.child("creator").map(|c| c.text()).unwrap_or_default();
          let date = k.child("date").map(|c| c.text()).unwrap_or_default();
          let body = k
            .children("p")
            .map(|p| tidy(&p.text()))
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
          let mut entry = String::new();
          if !author.trim().is_empty() {
            entry.push_str(author.trim());
          }
          if let Some(day) = date.get(..10).filter(|d| d.len() == 10) {
            entry.push_str(&format!(" ({day})"));
          }
          if entry.is_empty() {
            entry = body;
          } else {
            entry = format!("{entry}: {body}");
          }
          self.comments.push(entry.trim().to_string());
          let number = self.comments.len();
          if let Some(name) = k.attr("name") {
            self.open.push((name.to_string(), number, String::new()));
          }
          out.push_str(&format!(" [comment {number}] "));
        }
        "annotation-end" => {
          if let Some(name) = k.attr("name")
            && let Some(i) = self.open.iter().position(|o| o.0 == name)
          {
            let (_, number, text) = self.open.remove(i);
            self.on.insert(number, text);
          }
        }
        "soft-page-break"
        | "bookmark"
        | "bookmark-start"
        | "bookmark-end"
        | "change"
        | "change-start"
        | "change-end"
        | "reference-mark"
        | "reference-mark-start"
        | "reference-mark-end" => {}
        "frame" => {
          let alt = k
            .child("title")
            .or(k.child("desc"))
            .map(|t| t.text())
            .filter(|t| !t.trim().is_empty());
          let mut inner = Vec::new();
          if self.nest <= MAX_NEST {
            self.nest += 1;
            for b in k.children("text-box") {
              self.blocks(b, &mut inner, 0, None);
            }
            self.nest -= 1;
          }
          let text = inner
            .iter()
            .map(|b| b.text.replace('\n', " "))
            .collect::<Vec<_>>()
            .join(" / ");
          if !text.trim().is_empty() {
            out.push_str(&format!(" [text box: {}] ", text.trim()));
          } else if let Some(alt) = alt {
            self.put(out, &format!(" [image: {}] ", alt.trim()));
          }
        }
        _ => self.inline(k, out),
      }
    }
  }

  fn table(&mut self, t: &Node) -> String {
    let mut rows = Vec::new();
    self.rows(t, &mut rows);
    // Repeated empty cells at the ends of rows are layout: drop the
    // columns no row uses.
    let used = rows
      .iter()
      .map(|r: &Vec<String>| {
        r.iter()
          .rposition(|c| !c.trim().is_empty())
          .map_or(0, |i| i + 1)
      })
      .max()
      .unwrap_or(0);
    let mut rows: Vec<Vec<String>> = rows
      .into_iter()
      .map(|mut r| {
        r.truncate(used);
        r
      })
      .collect();
    while rows
      .last()
      .is_some_and(|r| r.iter().all(|c| c.trim().is_empty()))
    {
      rows.pop();
    }
    md_table(&rows)
  }

  fn rows(&mut self, t: &Node, rows: &mut Vec<Vec<String>>) {
    for k in t.nodes() {
      match k.name.as_str() {
        "table-row" => {
          let mut row = Vec::new();
          for c in k.nodes() {
            let repeat = c
              .attr("number-columns-repeated")
              .and_then(|v| v.parse::<usize>().ok())
              .unwrap_or(1)
              .clamp(1, MAX_REPEAT);
            let text = if c.is("table-cell") {
              let mut inner = Vec::new();
              self.blocks(c, &mut inner, 0, None);
              inner
                .iter()
                .map(|b| b.text.clone())
                .collect::<Vec<_>>()
                .join("\n")
            } else if c.is("covered-table-cell") {
              String::new()
            } else {
              continue;
            };
            for _ in 0..repeat {
              row.push(text.clone());
            }
          }
          let repeat = k
            .attr("number-rows-repeated")
            .and_then(|v| v.parse::<usize>().ok())
            .unwrap_or(1)
            .clamp(1, MAX_REPEAT);
          for _ in 0..repeat {
            rows.push(row.clone());
          }
        }
        "table-header-rows" | "table-rows" | "table-row-group" => {
          self.rows(k, rows)
        }
        _ => {}
      }
    }
  }
}
