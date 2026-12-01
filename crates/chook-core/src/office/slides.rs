//! PowerPoint presentations (.pptx, .pptm) as Markdown; see the module
//! docs of [`super`].
//!
//! The slides come in the order of the presentation's slide list. Each
//! becomes a `## Slide N: title` section (`(hidden)` when it is not
//! shown), with the text of its shapes in their order: body
//! placeholders as bullet lists indented by level, other text as
//! paragraphs, tables as Markdown tables, pictures by their alternative
//! text, and the speaker notes after it. Dates, footers and slide
//! numbers of the layout are left out.

use std::collections::HashMap;

use anyhow::{Result, bail};

use super::package::{Package, Rel};
use super::xml::Node;
use super::{Block, Converted, Format, join_blocks, md_table, tidy};

/// Converts the presentation in `pkg`.
pub fn convert(pkg: &mut Package) -> Result<Converted> {
  let main =
    super::main_part(pkg).unwrap_or_else(|| "ppt/presentation.xml".to_string());
  let Some(pres) = pkg.xml(&main)? else {
    bail!("the presentation ({main}) is missing");
  };
  let rels = pkg.rels(&main)?;
  // sldId has two attributes called `id` (its own number and r:id, the
  // relationship): the relationship is the one `rels` knows.
  let mut order: Vec<String> = Vec::new();
  if let Some(list) = pres.child("sldIdLst") {
    for s in list.children("sldId") {
      if let Some((_, v)) = s.attrs.iter().find(|(k, v)| {
        k == "id" && rels.get(v.as_str()).is_some_and(|r| r.kind == "slide")
      }) {
        order.push(v.clone());
      }
    }
  }
  let mut parts: Vec<String> = order
    .iter()
    .filter_map(|id| rels.get(id))
    .map(|r| r.target.clone())
    .collect();
  if parts.is_empty() {
    // No list: the slide parts by their number.
    let mut found: Vec<(u32, String)> = pkg
      .names()
      .into_iter()
      .filter_map(|n| {
        let num = n
          .strip_prefix("ppt/slides/slide")?
          .strip_suffix(".xml")?
          .parse::<u32>()
          .ok()?;
        Some((num, n))
      })
      .collect();
    found.sort();
    parts = found.into_iter().map(|(_, n)| n).collect();
  }
  let mut out = Vec::new();
  let mut hidden = 0;
  for (i, part) in parts.iter().enumerate() {
    let Some(slide) = pkg.xml(part)? else {
      continue;
    };
    let srels = pkg.rels(part)?;
    let is_hidden = slide.attr("show") == Some("0");
    if is_hidden {
      hidden += 1;
    }
    let mut title = String::new();
    let mut blocks = Vec::new();
    if let Some(tree) = slide.find("spTree") {
      shapes(tree, &srels, &mut title, &mut blocks);
    }
    let mut head = format!("## Slide {}", i + 1);
    if !title.is_empty() {
      head.push_str(&format!(": {}", title.replace('\n', " ")));
    }
    if is_hidden {
      head.push_str(" (hidden)");
    }
    let mut text = head;
    let body = join_blocks(&blocks);
    if !body.is_empty() {
      text.push_str("\n\n");
      text.push_str(&body);
    }
    // The speaker notes.
    if let Some(n) = srels.values().find(|r| r.kind == "notesSlide") {
      let target = n.target.clone();
      if let Some(notes) = pkg.xml(&target)? {
        let nrels = pkg.rels(&target)?;
        let lines = notes_text(&notes, &nrels);
        if !lines.is_empty() {
          text.push_str("\n\nSpeaker notes:\n");
          for l in lines.lines() {
            text.push_str(&format!("\n> {l}"));
          }
        }
      }
    }
    out.push(text);
  }
  let mut notes = Vec::new();
  if hidden > 0 {
    notes.push(format!(
      "{} hidden in the show, marked (hidden).",
      super::count(hidden, "slide is", "slides are")
    ));
  }
  Ok(Converted {
    format: Format::Pptx,
    text: out.join("\n\n"),
    notes,
    sheets: Vec::new(),
    slides: parts.len() as u32,
  })
}

/// The kind of placeholder a shape is, if one.
fn placeholder(sp: &Node) -> Option<String> {
  let nv = sp
    .nodes()
    .find(|n| n.name.starts_with("nv") && n.name.ends_with("Pr"))?;
  let ph = nv.child("nvPr")?.child("ph")?;
  Some(ph.attr("type").unwrap_or("body").to_string())
}

/// The shapes of a tree, in order.
fn shapes(
  tree: &Node,
  rels: &HashMap<String, Rel>,
  title: &mut String,
  out: &mut Vec<Block>,
) {
  for n in tree.nodes() {
    match n.name.as_str() {
      "sp" => {
        let ph = placeholder(n);
        let Some(body) = n.child("txBody") else {
          continue;
        };
        match ph.as_deref() {
          Some("title" | "ctrTitle") => {
            let t = paragraphs(body, rels)
              .into_iter()
              .map(|(_, t, _)| t)
              .collect::<Vec<_>>()
              .join(" ");
            if title.is_empty() {
              *title = t;
            } else if !t.is_empty() {
              out.push(Block::para(t));
            }
          }
          Some("dt" | "ftr" | "sldNum" | "hdr" | "sldImg") => {}
          Some("subTitle") | None => {
            for (_, t, _) in paragraphs(body, rels) {
              out.push(Block::para(t));
            }
          }
          Some(_) => {
            for (lvl, t, bullet) in paragraphs(body, rels) {
              if bullet {
                let indent = "  ".repeat(lvl as usize);
                out.push(Block::item(format!("{indent}- {t}")));
              } else {
                out.push(Block::para(t));
              }
            }
          }
        }
      }
      "grpSp" => shapes(n, rels, title, out),
      "graphicFrame" => {
        for tbl in n.find_all("tbl") {
          out.push(Block::para(table(tbl, rels)));
        }
      }
      "pic" => {
        let alt = n
          .find("cNvPr")
          .and_then(|c| c.attr("descr").or(c.attr("title")))
          .map(str::trim)
          .filter(|d| !d.is_empty());
        if let Some(alt) = alt {
          out.push(Block::para(format!("[image: {alt}]")));
        }
      }
      "AlternateContent" => {
        if let Some(c) = n.child("Choice") {
          shapes(c, rels, title, out);
        }
      }
      _ => {}
    }
  }
}

/// The paragraphs of a text body: (level, text, bulleted).
fn paragraphs(
  body: &Node,
  rels: &HashMap<String, Rel>,
) -> Vec<(u8, String, bool)> {
  let mut out = Vec::new();
  for p in body.children("p") {
    let ppr = p.child("pPr");
    let lvl = ppr
      .and_then(|x| x.attr("lvl"))
      .and_then(|v| v.parse::<u8>().ok())
      .unwrap_or(0)
      .min(8);
    let bullet = ppr.and_then(|x| x.child("buNone")).is_none();
    let mut text = String::new();
    for k in p.nodes() {
      match k.name.as_str() {
        "r" | "fld" => {
          let t = k.child("t").map(|t| t.text()).unwrap_or_default();
          let link = k
            .child("rPr")
            .and_then(|r| r.child("hlinkClick"))
            .and_then(|h| h.attr("id"))
            .and_then(|id| rels.get(id))
            .filter(|r| r.external);
          match link {
            Some(l) if !t.trim().is_empty() => {
              text.push_str(&format!("[{}]({})", t.trim(), l.target))
            }
            _ => text.push_str(&t),
          }
        }
        "br" => text.push('\n'),
        _ => {}
      }
    }
    let t = tidy(&text);
    if !t.is_empty() {
      out.push((lvl, t.replace('\n', " "), bullet));
    }
  }
  out
}

fn table(tbl: &Node, rels: &HashMap<String, Rel>) -> String {
  let mut rows = Vec::new();
  for tr in tbl.children("tr") {
    let mut row = Vec::new();
    for tc in tr.children("tc") {
      let merged =
        tc.attr("hMerge") == Some("1") || tc.attr("vMerge") == Some("1");
      let text = if merged {
        String::new()
      } else {
        tc.child("txBody")
          .map(|b| {
            paragraphs(b, rels)
              .into_iter()
              .map(|(_, t, _)| t)
              .collect::<Vec<_>>()
              .join("\n")
          })
          .unwrap_or_default()
      };
      row.push(text);
    }
    rows.push(row);
  }
  md_table(&rows)
}

/// The text of a notes slide: its body placeholder.
fn notes_text(notes: &Node, rels: &HashMap<String, Rel>) -> String {
  let mut lines = Vec::new();
  let Some(tree) = notes.find("spTree") else {
    return String::new();
  };
  for sp in tree.find_all("sp") {
    if placeholder(sp).as_deref() != Some("body") {
      continue;
    }
    if let Some(body) = sp.child("txBody") {
      for (_, t, _) in paragraphs(body, rels) {
        lines.push(t);
      }
    }
  }
  lines.join("\n")
}
