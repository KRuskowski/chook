//! The model's tools for documents: `search_document` and
//! `read_document`. Both only read, so they are offered in every mode
//! with tools (plan mode too), but only while the session has documents.

use serde::Deserialize;
use serde_json::{Value, json};

use super::Documents;
use super::search::{At, Found, Read, excerpt, position, words};

pub const SEARCH: &str = "search_document";
pub const READ: &str = "read_document";

pub fn is_tool(name: &str) -> bool {
  matches!(name, SEARCH | READ)
}

/// The tool definitions (OpenAI function format).
pub fn definitions() -> Vec<Value> {
  vec![
    json!({
      "type": "function",
      "function": {
        "name": SEARCH,
        "description": "Search the documents the user gave you (large \
          files that are indexed instead of included). Returns the best \
          passages with their page or lines, section, passage number, \
          score and why they were found. Cite pages or sections in your \
          answer.",
        "parameters": {
          "type": "object",
          "properties": {
            "query": {
              "type": "string",
              "description": "What to look for: words or a question."
            },
            "document": {
              "type": "string",
              "description": "Only this document (name or id); all when \
                left out."
            },
            "limit": {
              "type": "integer",
              "description": "How many passages, 1 to 20 (default 5)."
            }
          },
          "required": ["query"]
        }
      }
    }),
    json!({
      "type": "function",
      "function": {
        "name": READ,
        "description": "Read part of a document: a page, a section (by \
          heading) or a passage (by number), with neighbouring passages \
          for context; or cells of a spreadsheet by sheet and range.",
        "parameters": {
          "type": "object",
          "properties": {
            "document": {
              "type": "string",
              "description": "The document's name or id."
            },
            "page": {"type": "integer", "description": "A page (PDFs)."},
            "section": {
              "type": "string",
              "description": "A heading, or the start of one."
            },
            "chunk": {
              "type": "integer",
              "description": "A passage number from search_document."
            },
            "sheet": {
              "type": "string",
              "description": "Spreadsheets: the sheet to read."
            },
            "range": {
              "type": "string",
              "description": "Spreadsheets: the cells, e.g. \
                `Sales!A1:F200`, `A1:F200` with sheet, `A:C` or `5:10`."
            },
            "around": {
              "type": "integer",
              "description": "Neighbouring passages on each side, 0 to 3 \
                (default 1 for a passage, 0 otherwise)."
            }
          },
          "required": ["document"]
        }
      }
    }),
  ]
}

#[derive(Deserialize)]
struct SearchArgs {
  query: String,
  #[serde(default)]
  document: Option<String>,
  #[serde(default)]
  limit: Option<u64>,
}

#[derive(Deserialize)]
struct ReadArgs {
  document: String,
  #[serde(default)]
  page: Option<u32>,
  #[serde(default)]
  section: Option<String>,
  #[serde(default)]
  chunk: Option<u32>,
  #[serde(default)]
  around: Option<u32>,
  #[serde(default)]
  sheet: Option<String>,
  #[serde(default)]
  range: Option<String>,
}

/// Runs a document tool; the text for the model (`Error: ...` when it
/// failed).
pub fn call(docs: &Documents, name: &str, arguments: &str) -> String {
  let args = if arguments.trim().is_empty() {
    "{}"
  } else {
    arguments
  };
  let out = match name {
    SEARCH => serde_json::from_str::<SearchArgs>(args)
      .map_err(|e| anyhow::anyhow!("invalid arguments for {SEARCH}: {e}"))
      .and_then(|a| {
        let limit = a.limit.unwrap_or(5).clamp(1, 20) as usize;
        let found = docs.search(&a.query, a.document.as_deref(), limit)?;
        Ok(search_text(&a.query, &found))
      }),
    READ => serde_json::from_str::<ReadArgs>(args)
      .map_err(|e| anyhow::anyhow!("invalid arguments for {READ}: {e}"))
      .and_then(|a| {
        if a.range.is_some() || a.sheet.is_some() {
          return docs.read_range(
            &a.document,
            a.sheet.as_deref(),
            a.range.as_deref(),
          );
        }
        let (at, default_around) = match (a.chunk, a.page, &a.section) {
          (Some(n), _, _) => (At::Chunk(n), 1),
          (None, Some(p), _) => (At::Page(p), 0),
          (None, None, Some(s)) if !s.trim().is_empty() => {
            (At::Section(s.clone()), 0)
          }
          _ => (At::Start, 0),
        };
        let read =
          docs.read(&a.document, at, a.around.unwrap_or(default_around))?;
        Ok(read_text(&read))
      }),
    _ => Err(anyhow::anyhow!("{name} is not a document tool")),
  };
  out.unwrap_or_else(|e| format!("Error: {e:#}"))
}

/// `[report.pdf · p. 12 · 2 Controls › AC-2 · passage 41]`.
fn label(name: &str, s: &super::store::Stored) -> String {
  let mut parts = vec![name.to_string()];
  let at = position(s);
  if !at.is_empty() {
    parts.push(at);
  }
  if !s.heading.is_empty() {
    parts.push(s.heading.join(" › "));
  }
  parts.push(format!("passage {}", s.n()));
  format!("[{}]", parts.join(" · "))
}

/// The search result for the model.
pub fn search_text(query: &str, found: &Found) -> String {
  if found.hits.is_empty() {
    return format!(
      "No passage matches \"{query}\"{}. Try other words, or read_document \
       by page or section.",
      if found.meaning {
        ""
      } else {
        " (search matched words only)"
      }
    );
  }
  let n = found.hits.len();
  let how = if found.meaning {
    "by words and meaning"
  } else {
    "by words only"
  };
  let mut out = format!(
    "{n} passage{} for \"{query}\" ({how}), best first:\n",
    if n == 1 { "" } else { "s" }
  );
  let terms = words(query);
  for (i, h) in found.hits.iter().enumerate() {
    let mut why = Vec::new();
    if !h.words.is_empty() {
      why.push(format!("words: {}", h.words.join(", ")));
    }
    if h.meaning {
      why.push("similar in meaning".to_string());
    }
    if why.is_empty() {
      why.push("matches the query".into());
    }
    out.push_str(&format!(
      "\n{}. {} score {:.2} ({})\n{}\n",
      i + 1,
      label(&h.doc.name, &h.passage),
      h.score,
      why.join("; "),
      excerpt(&h.passage.text, &terms)
    ));
  }
  out.push_str(
    "\nread_document with a passage number (and around) reads one whole \
     with its neighbours. Cite the pages or sections you use.",
  );
  out
}

/// The read result for the model.
pub fn read_text(r: &Read) -> String {
  let Some((first, last)) = r.passages.first().zip(r.passages.last()) else {
    return format!("{} has nothing there.", r.doc.name);
  };
  let range = if first.n() == last.n() {
    format!("passage {}", first.n())
  } else {
    format!("passages {}-{}", first.n(), last.n())
  };
  let mut head = format!("{}, {range} of {}", r.doc.name, r.doc.chunks);
  if let Some(s) = &r.section {
    head.push_str(&format!(", section \"{s}\""));
  }
  let mut out = format!("{head}:\n");
  for s in &r.passages {
    out.push_str(&format!("\n{}\n{}\n", label(&r.doc.name, s), s.text));
  }
  match r.more {
    Some(n) => out.push_str(&format!(
      "\n(cut here to keep it short; passage {n} follows: read_document \
       with chunk {n})"
    )),
    None if last.n() + 1 < r.doc.chunks => {
      out.push_str(&format!("\n(passage {} follows)", last.n() + 1))
    }
    None => out.push_str("\n(the end of the document)"),
  }
  out
}

/// A short title for the call's line: `search_document "account
/// lockout" in report.pdf`.
pub fn title(name: &str, arguments: &str) -> String {
  let v: Value = serde_json::from_str(arguments).unwrap_or(Value::Null);
  let s = |k: &str| v.get(k).and_then(Value::as_str).map(str::to_string);
  match name {
    SEARCH => {
      let mut t = format!("{SEARCH} \"{}\"", s("query").unwrap_or_default());
      if let Some(d) = s("document") {
        t.push_str(&format!(" in {d}"));
      }
      t
    }
    READ => {
      let doc = s("document").unwrap_or_default();
      let at = if let Some(r) = s("range") {
        format!(" {r}")
      } else if let Some(sheet) = s("sheet") {
        format!(" sheet {sheet}")
      } else if let Some(n) = v.get("chunk").and_then(Value::as_u64) {
        format!(" passage {n}")
      } else if let Some(p) = v.get("page").and_then(Value::as_u64) {
        format!(" p. {p}")
      } else if let Some(sec) = s("section") {
        format!(" § {sec}")
      } else {
        String::new()
      };
      format!("{READ} {doc}{at}")
    }
    _ => name.to_string(),
  }
}

/// The line under the call: `5 passages: p. 12, p. 40, pp. 41-42`.
pub fn summary(result: &str) -> String {
  if let Some(e) = result.strip_prefix("Error: ") {
    return e.lines().next().unwrap_or("").to_string();
  }
  let first = result.lines().next().unwrap_or("");
  let mut places: Vec<String> = Vec::new();
  for line in result.lines() {
    let Some(rest) = line
      .split_once(". [")
      .map(|(_, r)| r)
      .or_else(|| line.strip_prefix('['))
    else {
      continue;
    };
    let Some(inner) = rest.split(']').next() else {
      continue;
    };
    let parts: Vec<&str> = inner.split(" · ").collect();
    if let Some(at) = parts.get(1).filter(|p| {
      p.starts_with("p.") || p.starts_with("pp.") || p.starts_with("line")
    }) && !places.contains(&at.to_string())
    {
      places.push(at.to_string());
    }
  }
  if first.starts_with("No passage") {
    return "no passage found".into();
  }
  let head = first.split(" for \"").next().unwrap_or(first);
  let head = head.trim_end_matches(':');
  if places.is_empty() {
    head.to_string()
  } else {
    let shown: Vec<String> = places.iter().take(6).cloned().collect();
    let more = if places.len() > 6 { ", …" } else { "" };
    format!("{head}: {}{more}", shown.join(", "))
  }
}
