//! Word documents (.docx, .docm, .dotx) as Markdown; see the module docs
//! of [`super`].
//!
//! The body (`word/document.xml`) is walked paragraph by paragraph:
//!
//! - a paragraph's heading level comes from its outline level or its
//!   style's (followed through `basedOn`), or from the style's name
//!   (`heading 1`, `Title`), which Word keeps in English whatever the
//!   language of the style's display name;
//! - a numbered paragraph is a list item, `-` or `1.` by the numbering
//!   definition's format, indented by its level;
//! - a table is a Markdown table (merged cells left empty, a table of one
//!   cell its text);
//! - footnote and endnote references become `[^1]` and `[^e1]`, with the
//!   notes at the end; comment references `[comment 1]`, listed at the
//!   end with their author and the text they are on;
//! - links keep their address; text boxes their text;
//! - tracked changes are accepted: insertions and moved-in text are read,
//!   deletions and moved-out text are not, and they are counted.
//!
//! Headers and footers are given once, at the top.

use std::collections::HashMap;

use anyhow::{Result, bail};

use super::package::{Package, Rel};
use super::xml::{Kid, Node};
use super::{Block, Converted, Format, count, join_blocks, md_table, tidy};

/// How deep notes and text boxes nest within each other before the
/// reader stops following them.
const MAX_NEST: usize = 8;

#[derive(Debug, Default, Clone)]
struct Style {
  name: String,
  outline: Option<u8>,
  based_on: Option<String>,
  num: Option<(String, u8)>,
}

#[derive(Debug, Default)]
struct Changes {
  inserted: usize,
  deleted: usize,
  moved: usize,
  /// What changed, for the list at the end: `Bob inserted "text"`.
  list: Vec<String>,
}

/// The most tracked changes listed at the end.
const MAX_CHANGES_LISTED: usize = 100;

#[derive(Default)]
struct Ctx {
  rels: HashMap<String, Rel>,
  styles: HashMap<String, Style>,
  /// numId → abstractNumId.
  nums: HashMap<String, String>,
  /// abstractNumId → level → (format, start).
  levels: HashMap<String, HashMap<u8, (String, u32)>>,
  counters: HashMap<(String, u8), u32>,
  footnotes: HashMap<String, Node>,
  endnotes: HashMap<String, Node>,
  /// id → (author, date, body).
  comments: HashMap<String, (String, String, Node)>,
  /// Notes referenced so far: (label, kind, id), in order.
  notes_used: Vec<(String, bool, String)>,
  comments_used: Vec<String>,
  /// Comment ranges open now: id, the text so far.
  open: Vec<(String, String)>,
  /// What each comment is on.
  on: HashMap<String, String>,
  changes: Changes,
  nest: usize,
}

/// Converts the Word document in `pkg`.
pub fn convert(pkg: &mut Package) -> Result<Converted> {
  let main =
    super::main_part(pkg).unwrap_or_else(|| "word/document.xml".to_string());
  let Some(doc) = pkg.xml(&main)? else {
    bail!("the document's text ({main}) is missing");
  };
  let mut cx = Ctx {
    rels: pkg.rels(&main)?,
    ..Ctx::default()
  };
  let dir = main.rsplit_once('/').map_or("", |(d, _)| d).to_string();
  let part = |kind: &str, rels: &HashMap<String, Rel>| -> Option<String> {
    rels
      .values()
      .find(|r| r.kind == kind && !r.external)
      .map(|r| r.target.clone())
  };
  let doc_rels = cx.rels.clone();
  let styles_part =
    part("styles", &doc_rels).unwrap_or_else(|| format!("{dir}/styles.xml"));
  if let Some(s) = pkg.xml(&styles_part)? {
    cx.read_styles(&s);
  }
  let numbering = part("numbering", &doc_rels)
    .unwrap_or_else(|| format!("{dir}/numbering.xml"));
  if let Some(n) = pkg.xml(&numbering)? {
    cx.read_numbering(&n);
  }
  let mut note_rels = HashMap::new();
  for (kind, endnote) in [("footnotes", false), ("endnotes", true)] {
    let Some(name) = part(kind, &doc_rels) else {
      continue;
    };
    let rels = pkg.rels(&name)?;
    if let Some(root) = pkg.xml(&name)? {
      for n in root.nodes() {
        let Some(id) = n.attr("id") else { continue };
        if matches!(
          n.attr("type"),
          Some("separator" | "continuationSeparator" | "continuationNotice")
        ) {
          continue;
        }
        if endnote {
          cx.endnotes.insert(id.to_string(), n.clone());
        } else {
          cx.footnotes.insert(id.to_string(), n.clone());
        }
      }
    }
    note_rels.insert(endnote, rels);
  }
  let mut comment_rels = HashMap::new();
  if let Some(name) = part("comments", &doc_rels) {
    comment_rels = pkg.rels(&name)?;
    if let Some(root) = pkg.xml(&name)? {
      for c in root.children("comment") {
        let Some(id) = c.attr("id") else { continue };
        cx.comments.insert(
          id.to_string(),
          (
            c.attr("author").unwrap_or("").to_string(),
            c.attr("date").unwrap_or("").to_string(),
            c.clone(),
          ),
        );
      }
    }
  }

  // Headers and footers, each text once.
  let mut heads: Vec<(bool, String)> = Vec::new();
  let mut hf: Vec<&Rel> = doc_rels
    .values()
    .filter(|r| (r.kind == "header" || r.kind == "footer") && !r.external)
    .collect();
  // Headers first.
  hf.sort_by_key(|r| (r.kind != "header", r.target.clone()));
  for r in hf {
    let rels = pkg.rels(&r.target)?;
    let Some(root) = pkg.xml(&r.target)? else {
      continue;
    };
    let saved = std::mem::replace(&mut cx.rels, rels);
    let mut blocks = Vec::new();
    cx.blocks(&root, &mut blocks);
    cx.rels = saved;
    let text = blocks
      .iter()
      .map(|b| b.text.replace('\n', " "))
      .filter(|t| !t.trim().is_empty())
      .collect::<Vec<_>>()
      .join(" / ");
    let text = text.trim().to_string();
    let footer = r.kind == "footer";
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

  let body = doc.child("body").unwrap_or(&doc);
  let mut blocks = Vec::new();
  cx.blocks(body, &mut blocks);

  // The notes and comments, at the end.
  let mut tail = Vec::new();
  let mut i = 0;
  while i < cx.notes_used.len() {
    let (label, endnote, id) = cx.notes_used[i].clone();
    i += 1;
    let node = if endnote {
      cx.endnotes.get(&id).cloned()
    } else {
      cx.footnotes.get(&id).cloned()
    };
    let Some(node) = node else { continue };
    let rels = note_rels.get(&endnote).cloned().unwrap_or_default();
    let saved = std::mem::replace(&mut cx.rels, rels);
    let mut inner = Vec::new();
    cx.nest += 1;
    cx.blocks(&node, &mut inner);
    cx.nest -= 1;
    cx.rels = saved;
    let text = inner
      .iter()
      .map(|b| b.text.clone())
      .collect::<Vec<_>>()
      .join(" ");
    tail.push(Block::item(format!("[^{label}]: {}", text.trim())));
  }
  let mut comment_lines = Vec::new();
  let used = cx.comments_used.clone();
  for (n, id) in used.iter().enumerate() {
    let Some((author, date, node)) = cx.comments.get(id).cloned() else {
      continue;
    };
    let saved = std::mem::replace(&mut cx.rels, comment_rels.clone());
    let mut inner = Vec::new();
    cx.nest += 1;
    cx.blocks(&node, &mut inner);
    cx.nest -= 1;
    cx.rels = saved;
    let text = inner
      .iter()
      .map(|b| b.text.clone())
      .collect::<Vec<_>>()
      .join(" ");
    let mut line = format!("- [comment {}]", n + 1);
    if !author.is_empty() {
      line.push_str(&format!(" {author}"));
    }
    if let Some(day) = date.get(..10).filter(|d| d.len() == 10) {
      line.push_str(&format!(" ({day})"));
    }
    line.push_str(&format!(": {}", text.trim()));
    if let Some(on) = cx.on.get(id).map(|s| tidy(s)).filter(|s| !s.is_empty()) {
      let on: String = on.replace('\n', " ").chars().take(200).collect();
      line.push_str(&format!(" (on \"{on}\")"));
    }
    comment_lines.push(Block::item(line));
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
  if !tail.is_empty() {
    out.push_str("\n\nNotes:\n\n");
    out.push_str(&join_blocks(&tail));
  }
  if !comment_lines.is_empty() {
    out.push_str("\n\nComments:\n\n");
    out.push_str(&join_blocks(&comment_lines));
  }
  if !cx.changes.list.is_empty() {
    out.push_str("\n\nTracked changes (shown accepted in the text above):\n\n");
    out.push_str(&cx.changes.list.join("\n"));
    if cx.changes.list.len() >= MAX_CHANGES_LISTED {
      out.push_str("\n(more changes are not listed)");
    }
  }

  let mut notes = Vec::new();
  let c = &cx.changes;
  if c.inserted + c.deleted + c.moved > 0 {
    let mut parts = Vec::new();
    if c.inserted > 0 {
      parts.push(count(c.inserted, "insertion", "insertions"));
    }
    if c.deleted > 0 {
      parts.push(count(c.deleted, "deletion", "deletions"));
    }
    if c.moved > 0 {
      parts.push(count(c.moved, "move", "moves"));
    }
    notes.push(format!(
      "It has tracked changes ({}) that are not accepted yet: the text \
       shows them accepted (inserted text in, deleted text left out), and \
       they are listed at the end.",
      parts.join(", ")
    ));
  }
  if !cx.comments_used.is_empty() {
    notes.push(format!(
      "It has {}, marked [comment N] in the text and listed at the end.",
      count(cx.comments_used.len(), "comment", "comments")
    ));
  }
  if !heads.is_empty() {
    notes.push("Its headers and footers are given once, at the top.".into());
  }
  Ok(Converted {
    format: Format::Docx,
    text: out,
    notes,
    sheets: Vec::new(),
    slides: 0,
  })
}

impl Ctx {
  fn read_styles(&mut self, root: &Node) {
    for s in root.children("style") {
      let Some(id) = s.attr("styleId") else {
        continue;
      };
      let ppr = s.child("pPr");
      let num = ppr.and_then(|p| p.child("numPr")).and_then(num_pr);
      self.styles.insert(
        id.to_string(),
        Style {
          name: s
            .child("name")
            .and_then(|n| n.attr("val"))
            .unwrap_or("")
            .to_string(),
          outline: ppr
            .and_then(|p| p.child("outlineLvl"))
            .and_then(|o| o.attr("val"))
            .and_then(|v| v.parse::<u8>().ok()),
          based_on: s
            .child("basedOn")
            .and_then(|b| b.attr("val"))
            .map(str::to_string),
          num,
        },
      );
    }
  }

  fn read_numbering(&mut self, root: &Node) {
    for a in root.children("abstractNum") {
      let Some(id) = a.attr("abstractNumId") else {
        continue;
      };
      let mut lv = HashMap::new();
      for l in a.children("lvl") {
        let Some(i) = l.attr("ilvl").and_then(|v| v.parse::<u8>().ok()) else {
          continue;
        };
        let fmt = l
          .child("numFmt")
          .and_then(|f| f.attr("val"))
          .unwrap_or("decimal")
          .to_string();
        let start = l
          .child("start")
          .and_then(|f| f.attr("val"))
          .and_then(|v| v.parse().ok())
          .unwrap_or(1);
        lv.insert(i, (fmt, start));
      }
      self.levels.insert(id.to_string(), lv);
    }
    for n in root.children("num") {
      if let (Some(id), Some(a)) = (
        n.attr("numId"),
        n.child("abstractNumId").and_then(|a| a.attr("val")),
      ) {
        self.nums.insert(id.to_string(), a.to_string());
      }
    }
  }

  /// A style's heading level (1 the highest), followed through basedOn.
  fn style_level(&self, id: &str) -> Option<u8> {
    let mut cur = Some(id.to_string());
    for _ in 0..16 {
      let s = self.styles.get(cur.as_deref()?)?;
      if let Some(o) = s.outline {
        return (o < 9).then_some(o + 1);
      }
      let name = s.name.to_lowercase();
      if name == "title" {
        return Some(1);
      }
      if let Some(n) = name.strip_prefix("heading ") {
        return n.trim().parse::<u8>().ok().filter(|n| (1..=9).contains(n));
      }
      cur = s.based_on.clone();
    }
    None
  }

  fn style_num(&self, id: &str) -> Option<(String, u8)> {
    let mut cur = Some(id.to_string());
    for _ in 0..16 {
      let s = self.styles.get(cur.as_deref()?)?;
      if s.num.is_some() {
        return s.num.clone();
      }
      cur = s.based_on.clone();
    }
    None
  }

  fn style_name(&self, id: &str) -> String {
    self
      .styles
      .get(id)
      .map(|s| s.name.to_lowercase())
      .unwrap_or_default()
  }

  /// The block-level content of `n` (a body, a cell, a note).
  fn blocks(&mut self, n: &Node, out: &mut Vec<Block>) {
    for k in n.nodes() {
      match k.name.as_str() {
        "p" => {
          if let Some(b) = self.paragraph(k) {
            out.push(b);
          }
        }
        "tbl" => out.push(Block::para(self.table(k))),
        "sectPr" | "tblPr" | "tblGrid" | "trPr" | "tcPr" | "pPr" | "rPr"
        | "bookmarkStart" | "bookmarkEnd" | "proofErr" | "permStart"
        | "permEnd" => {}
        "del" | "moveFrom" => self.count_change(k),
        "AlternateContent" => {
          if let Some(c) = k.child("Choice") {
            self.blocks(c, out);
          }
        }
        // sdt, sdtContent, customXml, ins, moveTo, smartTag, ...
        _ => {
          if k.is("ins") || k.is("moveTo") {
            self.count_change(k);
          }
          self.blocks(k, out);
        }
      }
    }
  }

  /// Lists a change of run text for the end: who, what, the text.
  fn list_change(&mut self, n: &Node, verb: &str, text: &str) {
    let text = tidy(text).replace('\n', " ");
    if text.is_empty() || self.changes.list.len() >= MAX_CHANGES_LISTED {
      return;
    }
    let mut short: String = text.chars().take(200).collect();
    if short.len() < text.len() {
      short.push('…');
    }
    let who = n.attr("author").filter(|a| !a.trim().is_empty());
    self.changes.list.push(match who {
      Some(a) => format!("- {a} {verb} \"{short}\""),
      None => format!("- {verb} \"{short}\""),
    });
  }

  fn count_change(&mut self, k: &Node) {
    match k.name.as_str() {
      "ins" => self.changes.inserted += 1,
      "del" => self.changes.deleted += 1,
      "moveFrom" => self.changes.moved += 1,
      _ => {}
    }
  }

  fn paragraph(&mut self, p: &Node) -> Option<Block> {
    let ppr = p.child("pPr");
    let style = ppr
      .and_then(|x| x.child("pStyle"))
      .and_then(|s| s.attr("val"))
      .map(str::to_string);
    let mut text = String::new();
    for k in p.nodes() {
      if k.is("pPr") {
        continue;
      }
      self.inline(k, &mut text);
    }
    let text = tidy(&text);
    if text.is_empty() {
      return None;
    }
    let outline = ppr
      .and_then(|x| x.child("outlineLvl"))
      .and_then(|o| o.attr("val"))
      .and_then(|v| v.parse::<u8>().ok())
      .map(|o| if o < 9 { Some(o + 1) } else { None });
    let level = match outline {
      Some(l) => l,
      None => style.as_deref().and_then(|s| self.style_level(s)),
    };
    if let Some(level) = level {
      return Some(Block::para(format!(
        "{} {}",
        "#".repeat(level.clamp(1, 6) as usize),
        text.replace('\n', " ")
      )));
    }
    let num = ppr
      .and_then(|x| x.child("numPr"))
      .and_then(num_pr)
      .or_else(|| style.as_deref().and_then(|s| self.style_num(s)));
    if let Some((id, lvl)) = num.filter(|(id, _)| id != "0") {
      let marker = self.marker(&id, lvl);
      let indent = "  ".repeat(lvl.min(8) as usize);
      return Some(Block::item_in(
        format!("{indent}{marker} {}", text.replace('\n', " ")),
        &id,
      ));
    }
    let name = style.as_deref().map(|s| self.style_name(s));
    if name
      .as_deref()
      .is_some_and(|n| n.contains("quote") || n == "block text")
    {
      let quoted: Vec<String> =
        text.lines().map(|l| format!("> {l}")).collect();
      return Some(Block::para(quoted.join("\n")));
    }
    Some(Block::para(text))
  }

  /// `-` or `3.` for the next item of list `id` at level `lvl`.
  fn marker(&mut self, id: &str, lvl: u8) -> String {
    let (fmt, start) = self
      .nums
      .get(id)
      .and_then(|a| self.levels.get(a))
      .and_then(|l| l.get(&lvl))
      .cloned()
      .unwrap_or_else(|| ("bullet".into(), 1));
    // A higher level item restarts the deeper levels.
    self.counters.retain(|(i, l), _| !(i == id && *l > lvl));
    let n = self
      .counters
      .entry((id.to_string(), lvl))
      .and_modify(|n| *n += 1)
      .or_insert(start);
    let n = *n;
    match fmt.as_str() {
      "bullet" | "none" => "-".into(),
      "lowerLetter" => format!("{}.", letters(n, false)),
      "upperLetter" => format!("{}.", letters(n, true)),
      "lowerRoman" => format!("{}.", roman(n).to_lowercase()),
      "upperRoman" => format!("{}.", roman(n)),
      _ => format!("{n}."),
    }
  }

  fn put(&mut self, out: &mut String, s: &str) {
    out.push_str(s);
    for (_, c) in &mut self.open {
      c.push_str(s);
    }
  }

  /// The text of a run-level element into `out`.
  fn inline(&mut self, n: &Node, out: &mut String) {
    match n.name.as_str() {
      "t" => {
        let t = n.text();
        self.put(out, &t);
      }
      "tab" | "ptab" => self.put(out, " "),
      "br" | "cr" => {
        if n.attr("type") != Some("page") {
          self.put(out, "\n");
        } else {
          self.put(out, " ");
        }
      }
      "noBreakHyphen" => self.put(out, "-"),
      "delText"
      | "instrText"
      | "delInstrText"
      | "rPr"
      | "pPr"
      | "fldChar"
      | "softHyphen"
      | "lastRenderedPageBreak"
      | "bookmarkStart"
      | "bookmarkEnd"
      | "proofErr"
      | "sym"
      | "annotationRef"
      | "footnoteRef"
      | "endnoteRef"
      | "separator"
      | "continuationSeparator"
      | "Fallback" => {}
      "del" | "moveFrom" => {
        self.count_change(n);
        let gone: String = n
          .find_all("delText")
          .into_iter()
          .chain(n.find_all("t"))
          .map(|t| t.text())
          .collect();
        let verb = if n.is("del") { "deleted" } else { "moved away" };
        self.list_change(n, verb, &gone);
      }
      "ins" | "moveTo" => {
        self.count_change(n);
        let mut inner = String::new();
        for k in n.nodes() {
          self.inline(k, &mut inner);
        }
        out.push_str(&inner);
        let verb = if n.is("ins") {
          "inserted"
        } else {
          "moved here"
        };
        self.list_change(n, verb, &inner);
      }
      "footnoteReference" | "endnoteReference" => {
        let endnote = n.is("endnoteReference");
        let Some(id) = n.attr("id") else { return };
        let known = if endnote {
          self.endnotes.contains_key(id)
        } else {
          self.footnotes.contains_key(id)
        };
        if !known || self.nest > MAX_NEST {
          return;
        }
        let count = self.notes_used.iter().filter(|u| u.1 == endnote).count();
        let label = if endnote {
          format!("e{}", count + 1)
        } else {
          format!("{}", count + 1)
        };
        self
          .notes_used
          .push((label.clone(), endnote, id.to_string()));
        self.put(out, &format!("[^{label}]"));
      }
      "commentRangeStart" => {
        if let Some(id) = n.attr("id") {
          self.open.push((id.to_string(), String::new()));
        }
      }
      "commentRangeEnd" => {
        if let Some(id) = n.attr("id")
          && let Some(i) = self.open.iter().position(|(o, _)| o == id)
        {
          let (id, text) = self.open.remove(i);
          self.on.insert(id, text);
        }
      }
      "commentReference" => {
        let Some(id) = n.attr("id") else { return };
        if !self.comments.contains_key(id) || self.nest > 0 {
          return;
        }
        let number = match self.comments_used.iter().position(|c| c == id) {
          Some(i) => i + 1,
          None => {
            self.comments_used.push(id.to_string());
            self.comments_used.len()
          }
        };
        // Its range ends here at the latest.
        if let Some(i) = self.open.iter().position(|(o, _)| o == id) {
          let (id, text) = self.open.remove(i);
          self.on.insert(id, text);
        }
        self.put(out, &format!(" [comment {number}]"));
      }
      "hyperlink" => {
        let mut inner = String::new();
        for k in n.nodes() {
          self.inline(k, &mut inner);
        }
        let url = n
          .attr("id")
          .and_then(|id| self.rels.get(id))
          .filter(|r| r.external)
          .map(|r| r.target.clone());
        let text = inner.trim();
        match url {
          Some(u) if !text.is_empty() && text != u => {
            out.push_str(&format!("[{text}]({u})"));
          }
          Some(u) => out.push_str(&format!("<{u}>")),
          None => out.push_str(&inner),
        }
      }
      "AlternateContent" => {
        if let Some(c) = n.child("Choice") {
          for k in c.nodes() {
            self.inline(k, out);
          }
        }
      }
      "txbxContent" => {
        if self.nest > MAX_NEST {
          return;
        }
        let mut inner = Vec::new();
        self.nest += 1;
        self.blocks(n, &mut inner);
        self.nest -= 1;
        let text = inner
          .iter()
          .map(|b| b.text.replace('\n', " "))
          .collect::<Vec<_>>()
          .join(" / ");
        if !text.trim().is_empty() {
          out.push_str(&format!(" [text box: {}] ", text.trim()));
        }
      }
      "docPr" => {
        let alt = n
          .attr("descr")
          .or(n.attr("title"))
          .map(str::trim)
          .filter(|d| !d.is_empty());
        if let Some(alt) = alt {
          self.put(out, &format!(" [image: {alt}] "));
        }
      }
      "p" => {
        // A paragraph inside a run (a text box drawn the old way).
        if let Some(b) = self.paragraph(n) {
          out.push_str(&format!(" {} ", b.text));
        }
      }
      "tbl" => {
        let t = self.table(n);
        out.push_str(&format!("\n{t}\n"));
      }
      _ => {
        for k in &n.kids {
          if let Kid::Node(k) = k {
            self.inline(k, out);
          }
        }
      }
    }
  }

  fn table(&mut self, t: &Node) -> String {
    let mut rows: Vec<Vec<String>> = Vec::new();
    for tr in rows_of(t) {
      if tr.child("trPr").and_then(|p| p.child("del")).is_some() {
        self.changes.deleted += 1;
        continue;
      }
      let mut row = Vec::new();
      for tc in cells_of(tr) {
        let pr = tc.child("tcPr");
        let span = pr
          .and_then(|p| p.child("gridSpan"))
          .and_then(|g| g.attr("val"))
          .and_then(|v| v.parse::<usize>().ok())
          .unwrap_or(1)
          .clamp(1, 64);
        let merged = pr
          .and_then(|p| p.child("vMerge"))
          .is_some_and(|v| v.attr("val") != Some("restart"));
        let text = if merged {
          String::new()
        } else {
          let mut inner = Vec::new();
          self.blocks(tc, &mut inner);
          inner
            .iter()
            .map(|b| b.text.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
        };
        row.push(text);
        for _ in 1..span {
          row.push(String::new());
        }
      }
      if !row.is_empty() {
        rows.push(row);
      }
    }
    md_table(&rows)
  }
}

/// The rows of a table, also inside content controls.
fn rows_of(t: &Node) -> Vec<&Node> {
  let mut out = Vec::new();
  for k in t.nodes() {
    match k.name.as_str() {
      "tr" => out.push(k),
      "sdt" | "sdtContent" | "customXml" | "ins" => out.extend(rows_of(k)),
      _ => {}
    }
  }
  out
}

fn cells_of(tr: &Node) -> Vec<&Node> {
  let mut out = Vec::new();
  for k in tr.nodes() {
    match k.name.as_str() {
      "tc" => out.push(k),
      "sdt" | "sdtContent" | "customXml" => out.extend(cells_of(k)),
      _ => {}
    }
  }
  out
}

/// A numPr's (numId, ilvl).
fn num_pr(n: &Node) -> Option<(String, u8)> {
  let id = n.child("numId")?.attr("val")?.to_string();
  let lvl = n
    .child("ilvl")
    .and_then(|l| l.attr("val"))
    .and_then(|v| v.parse::<u8>().ok())
    .unwrap_or(0);
  Some((id, lvl))
}

/// 1 → `a`, 27 → `aa`.
fn letters(n: u32, upper: bool) -> String {
  let n = n.max(1) - 1;
  let c = (b'a' + (n % 26) as u8) as char;
  let s = c.to_string().repeat((n / 26 + 1) as usize);
  if upper { s.to_uppercase() } else { s }
}

/// 14 → `XIV`.
fn roman(mut n: u32) -> String {
  if n == 0 || n >= 4000 {
    return n.to_string();
  }
  let table = [
    (1000, "M"),
    (900, "CM"),
    (500, "D"),
    (400, "CD"),
    (100, "C"),
    (90, "XC"),
    (50, "L"),
    (40, "XL"),
    (10, "X"),
    (9, "IX"),
    (5, "V"),
    (4, "IV"),
    (1, "I"),
  ];
  let mut s = String::new();
  for (v, r) in table {
    while n >= v {
      s.push_str(r);
      n -= v;
    }
  }
  s
}
