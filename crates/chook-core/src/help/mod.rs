//! chook's help about itself: its user documentation, packed into the
//! program at build time (see build.rs), cut into sections by heading
//! ([`chunk`]) and searched on this computer.
//!
//! - The documents are those of `docs/` for users (not the ones for
//!   developers and programs) and the README, compressed with gzip
//!   (about a third of their size) and unpacked on first use; the slash
//!   commands and topics of `/help` ([`chook_protocol::commands`]) are
//!   sections too, under [`CATALOGUE`].
//! - The index lives in memory, built on first use (under 0.1 s even in
//!   a debug build): BM25 ([`muninn::text`], English stemming and stop
//!   words) over each section's heading, the headings above it and its
//!   text, plus the documentation's words for what people often call
//!   otherwise ([`SYNONYMS`]). A query takes about half a millisecond.
//! - When the memory's local model is loaded already, the sections get
//!   vectors too (once per process, some 20 ms for all of them) and the
//!   search fuses words and meaning as documents do
//!   ([`crate::retrieval`]).
//!   The help never loads or downloads the model itself.
//!
//! The help is read-only and separate from everything else: it is not
//! the user's memory, never shows among their facts, and nothing of it
//! is written to disk.
//!
//! Its users: `chook help QUESTION`, `/help QUESTION` in the chat
//! (when the words are not a command or topic) and the model's
//! `chook_help` tool ([`tool`]), which adds what is true of this
//! installation ([`install`]).

pub mod chunk;
pub mod install;
#[doc(hidden)]
pub mod quality;
pub mod tool;

#[cfg(test)]
mod tests;

use std::io::Read;
use std::sync::{Mutex, OnceLock};

use chook_protocol::commands as catalogue;
use muninn::text::{Analyzer, AnalyzerConfig, MemTextIndex, TextSearcher};

pub use chunk::Section;

use crate::memory::embed::Embedder;
use crate::retrieval::search::{self, MeaningCut, Tuning};
use crate::retrieval::store::Hits;

/// The document name of the slash commands and topics of `/help`.
pub const CATALOGUE: &str = "/help";

/// How much a match in a section's own heading weighs against one in
/// its text, and one in the headings above it (and the document's name).
/// Measured with `examples/help_search.rs --quality`, as the next two.
const HEADING_WEIGHT: f32 = 1.0;
const PLACE_WEIGHT: f32 = 0.5;

/// How much the words [`SYNONYMS`] adds weigh against the question's own.
const SYNONYM_WEIGHT: f32 = 0.7;

/// Candidates each search takes before they are fused.
const CANDIDATES: usize = 60;

/// Words and meaning: meaning weighs less than in documents (with more,
/// fewer questions found their section among the first three: 0.5 and
/// 0.7 were worse than 0.3), and only sections that stand out in meaning
/// take part.
const TUNING: Tuning = Tuning {
  meaning: 0.3,
  cut: MeaningCut::StandOut {
    z: crate::memory::recall::MEANING_Z,
  },
};

/// Headings whose sections are for the maintainer, not for users.
const SKIPPED: &[&str] = &[
  "Setting up the keys (for the maintainer)",
  "Why not Velopack (the evaluation, November 2026)",
  "How it is tested",
];

/// The packed documents (see build.rs).
static PACKED: &[u8] =
  include_bytes!(concat!(env!("OUT_DIR"), "/help-docs.gz"));

/// The documents packed into the program: name and text, in order.
pub fn documents() -> Vec<(String, String)> {
  let mut bytes = Vec::new();
  if flate2::read::GzDecoder::new(PACKED)
    .read_to_end(&mut bytes)
    .is_err()
  {
    return Vec::new();
  }
  let mut out = Vec::new();
  let mut rest = bytes.as_slice();
  let take = |rest: &mut &[u8]| -> Option<String> {
    let len = u32::from_le_bytes(rest.get(..4)?.try_into().ok()?) as usize;
    let text = rest.get(4..4 + len)?;
    let text = String::from_utf8_lossy(text).into_owned();
    *rest = &rest[4 + len..];
    Some(text)
  };
  while !rest.is_empty() {
    let (Some(name), Some(text)) = (take(&mut rest), take(&mut rest)) else {
      break;
    };
    out.push((name, text));
  }
  out
}

/// The sections of the command catalogue: one per visible command (its
/// usage, what it does, its long help, examples and related commands)
/// and one per topic of `/help TOPIC`.
fn catalogue_sections() -> Vec<Section> {
  let mut out = Vec::new();
  for c in catalogue::COMMANDS.iter().filter(|c| !c.hidden) {
    let mut text = format!("{}: {}.", c.usage(), c.about);
    if !c.help.is_empty() {
      text.push(' ');
      text.push_str(c.help);
    }
    if !c.aliases.is_empty() {
      text.push_str(&format!(" Also: {}.", c.aliases.join(", ")));
    }
    for (typed, what) in c.examples {
      text.push_str(&format!("\n- `{typed}` {what}"));
    }
    if !c.see.is_empty() {
      text.push_str(&format!("\nSee also: {}.", c.see));
    }
    out.push(Section {
      doc: CATALOGUE.to_string(),
      path: vec![
        "Slash commands".to_string(),
        format!("{} ({})", c.usage(), c.group.title()),
      ],
      anchor: format!("/help {}", c.name.trim_start_matches('/')),
      text,
      part: (1, 1),
    });
  }
  for t in catalogue::TOPICS.iter().filter(|t| !t.help.is_empty()) {
    out.push(Section {
      doc: CATALOGUE.to_string(),
      path: vec![
        "Help topics".to_string(),
        format!("{}: {}", t.name, t.about),
      ],
      anchor: format!("/help {}", t.name),
      text: t.help.to_string(),
      part: (1, 1),
    });
  }
  out
}

/// Every section of the help, documents first, then the catalogue.
pub fn all_sections() -> Vec<Section> {
  let mut out = Vec::new();
  for (name, text) in documents() {
    out.extend(chunk::sections(&name, &text, SKIPPED));
  }
  out.extend(catalogue_sections());
  out
}

/// A section found, with why.
#[derive(Debug, Clone)]
pub struct Found<'a> {
  pub section: &'a Section,
  /// For ordering only.
  pub score: f64,
  /// It is close to the question in meaning.
  pub meaning: bool,
}

/// The vectors of every section, by one model.
struct Vectors {
  model: String,
  list: Vec<Vec<f32>>,
}

/// The help's sections and their index; see the module docs.
pub struct Help {
  sections: Vec<Section>,
  headings: MemTextIndex,
  places: MemTextIndex,
  texts: MemTextIndex,
  vectors: Mutex<Option<Vectors>>,
}

/// The help, built on first use.
pub fn help() -> &'static Help {
  static HELP: OnceLock<Help> = OnceLock::new();
  HELP.get_or_init(|| Help::new(all_sections()))
}

fn analyzer() -> Analyzer {
  Analyzer::new(AnalyzerConfig::english())
    .unwrap_or_else(|_| Analyzer::new(AnalyzerConfig::default()).unwrap())
}

impl Help {
  /// The help over `sections`.
  pub fn new(sections: Vec<Section>) -> Help {
    let mut headings = MemTextIndex::new(analyzer());
    let mut places = MemTextIndex::new(analyzer());
    let mut texts = MemTextIndex::new(analyzer());
    for (i, s) in sections.iter().enumerate() {
      let id = i as u32;
      let doc_words = s.doc.trim_end_matches(".md").replace('-', " ");
      let (last, above) = s.path.split_last().expect("a section has a path");
      let _ = headings.add(id, last);
      let _ = places.add(id, &format!("{} {doc_words}", above.join(" ")));
      // Settings such as `subagent_model` are found by their words.
      let _ = texts.add(id, &s.text.replace('_', " "));
    }
    Help {
      sections,
      headings,
      places,
      texts,
      vectors: Mutex::new(None),
    }
  }

  pub fn sections(&self) -> &[Section] {
    &self.sections
  }

  /// The names of the documents, in order: what `topic` may name.
  pub fn topics(&self) -> Vec<&str> {
    let mut out: Vec<&str> = Vec::new();
    for s in &self.sections {
      if !out.contains(&s.doc.as_str()) {
        out.push(&s.doc);
      }
    }
    out
  }

  /// The documents `topic` names (`projects`, `projects.md`, `app`),
  /// none when it names none.
  pub fn topic_docs(&self, topic: &str) -> Vec<&str> {
    let t = topic.trim().trim_start_matches("docs/").to_lowercase();
    let t = t.trim_end_matches(".md");
    let t = match t {
      "" => return Vec::new(),
      "app" | "gui" | "desktop" | "chook-gui" | "desktop app" => "desktop-app",
      "slash" | "slash commands" | "help" | "/help" => CATALOGUE,
      "readme" => "README",
      t => t,
    };
    let all = self.topics();
    let exact: Vec<&str> = all
      .iter()
      .copied()
      .filter(|d| d.trim_end_matches(".md").eq_ignore_ascii_case(t))
      .collect();
    if !exact.is_empty() {
      return exact;
    }
    all
      .into_iter()
      .filter(|d| d.to_lowercase().starts_with(t))
      .collect()
  }

  /// Whether vectors of the sections exist for `embedder`'s model.
  pub fn has_vectors(&self, embedder: &dyn Embedder) -> bool {
    let Some(model) = embedder.model() else {
      return false;
    };
    let v = self.vectors.lock().unwrap_or_else(|e| e.into_inner());
    v.as_ref().is_some_and(|v| v.model == model.key)
  }

  /// Gives the sections vectors of `embedder` (a local model that is
  /// ready) if they have none of its model yet. False when that did not
  /// work.
  pub fn embed(&self, embedder: &dyn Embedder) -> bool {
    if self.has_vectors(embedder) {
      return true;
    }
    let Some(model) = embedder.model().filter(|_| embedder.ready()) else {
      return false;
    };
    let texts: Vec<String> = self
      .sections
      .iter()
      .map(|s| format!("{}\n{}", s.path.join(" › "), s.text))
      .collect();
    let Ok(list) = crate::retrieval::embed_all(embedder, &texts) else {
      return false;
    };
    *self.vectors.lock().unwrap_or_else(|e| e.into_inner()) = Some(Vectors {
      model: model.key,
      list,
    });
    true
  }

  /// The `k` sections that answer `query` best, best first; only those
  /// of the documents `topic` names, when it names any. Matches the
  /// words; with `embedder` (a local model that is ready) also the
  /// meaning, giving the sections their vectors first if needed.
  pub fn search(
    &self,
    query: &str,
    topic: Option<&str>,
    k: usize,
    embedder: Option<&dyn Embedder>,
  ) -> Vec<Found<'_>> {
    let docs: Vec<&str> = topic.map(|t| self.topic_docs(t)).unwrap_or_default();
    let keep = |id: u32| -> bool {
      docs.is_empty()
        || self
          .sections
          .get(id as usize)
          .is_some_and(|s| docs.contains(&s.doc.as_str()))
    };
    let filter = |id: u32| keep(id);
    let filter: &dyn muninn::core::DocFilter = &filter;
    let mut words: std::collections::HashMap<u64, f64> =
      std::collections::HashMap::new();
    let query = query.trim();
    let more = synonyms(query);
    let asked: [(&str, f32); 2] = [(query, 1.0), (&more, SYNONYM_WEIGHT)];
    for (q, factor) in asked {
      if q.trim().is_empty() {
        continue;
      }
      for (index, weight) in [
        (&self.texts, 1.0),
        (&self.headings, HEADING_WEIGHT),
        (&self.places, PLACE_WEIGHT),
      ] {
        let hits = index
          .search(q, CANDIDATES, Some(filter))
          .unwrap_or_default();
        for h in hits {
          *words.entry(u64::from(h.id)).or_insert(0.0) +=
            f64::from(h.score * weight * factor);
        }
      }
    }
    let mut text: Hits = words.into_iter().collect();
    search::sort(&mut text);
    text.truncate(CANDIDATES);
    let mut vector: Hits = Vec::new();
    let mut floor = 0.0;
    if let Some(e) = embedder.filter(|e| e.ready())
      && self.embed(e)
      && let Some(q) = e.query(query).vector
    {
      floor = e.min_similarity().unwrap_or(0.0);
      let v = self.vectors.lock().unwrap_or_else(|e| e.into_inner());
      if let Some(v) = v.as_ref() {
        for (i, s) in v.list.iter().enumerate() {
          if keep(i as u32) {
            vector.push((i as u64, cosine(&q, s)));
          }
        }
      }
      search::sort(&mut vector);
    }
    let ranked = search::fuse(text, vector, &TUNING, floor, CANDIDATES);
    // One part of a long section: the best (the others say where).
    let mut seen: Vec<(&str, &str)> = Vec::new();
    ranked
      .into_iter()
      .filter_map(|r| {
        let section = self.sections.get(r.id as usize)?;
        let key = (section.doc.as_str(), section.anchor.as_str());
        if seen.contains(&key) {
          return None;
        }
        seen.push(key);
        Some(Found {
          section,
          score: r.score,
          meaning: r.close,
        })
      })
      .take(k)
      .collect()
  }
}

/// Words people use for things chook's documentation calls otherwise,
/// and the documentation's words for them: a word of a question (in any
/// of the forms on the left) also looks for the words on the right.
const SYNONYMS: &[(&[&str], &str)] = &[
  (&["helper", "helpers"], "subagent agents"),
  (&["subagent", "subagents"], "helper"),
  (&["switch", "switching"], "choose change"),
  (
    &["stored", "store", "kept", "located", "location"],
    "saved folder",
  ),
  (&["font", "fonts"], "text size zoom"),
  (&["animation", "animations", "animated"], "motion"),
  (
    &["update", "updates", "upgrade", "upgrading"],
    "new version",
  ),
  (&["directory", "directories", "dir"], "folder"),
  (
    &["settings", "configuration", "preferences", "options"],
    "config",
  ),
  (&["app", "gui", "window"], "desktop"),
  (&["delete", "remove"], "rm"),
  (&["color", "colors", "colour", "colours"], "theme"),
  (&["undo", "revert", "restore"], "rewind checkpoints"),
  (
    &["shortcut", "shortcuts", "hotkey", "hotkeys", "keybinding"],
    "keys",
  ),
  (
    &["asking", "ask", "permission", "permissions", "prompts"],
    "mode yolo",
  ),
  (&["outside"], "extra folders add-dir"),
  (&["whenever", "automatically", "trigger"], "hooks event"),
  (
    &["cost", "costs", "spend", "spent", "money", "price"],
    "usage",
  ),
  (
    &["rejected", "error", "fails", "failed", "broken"],
    "troubleshooting",
  ),
  (&["mascot", "chicken", "chick", "chicks"], "fun"),
  (&["own", "custom", "my"], "custom"),
];

/// The words [`SYNONYMS`] adds to `query`.
fn synonyms(query: &str) -> String {
  let words: Vec<String> = query
    .split(|c: char| !c.is_alphanumeric() && c != '-')
    .map(str::to_lowercase)
    .collect();
  let mut out: Vec<&str> = Vec::new();
  for (forms, more) in SYNONYMS {
    if words.iter().any(|w| forms.contains(&w.as_str())) {
      for m in more.split(' ') {
        if !words.iter().any(|w| w == m) && !out.contains(&m) {
          out.push(m);
        }
      }
    }
  }
  out.join(" ")
}

fn cosine(a: &[f32], b: &[f32]) -> f64 {
  let (mut dot, mut na, mut nb) = (0.0f64, 0.0f64, 0.0f64);
  for (x, y) in a.iter().zip(b) {
    let (x, y) = (f64::from(*x), f64::from(*y));
    dot += x * y;
    na += x * x;
    nb += y * y;
  }
  if na == 0.0 || nb == 0.0 {
    0.0
  } else {
    dot / (na.sqrt() * nb.sqrt())
  }
}

/// `text` cut to about `max` bytes at the end of a paragraph, line or
/// sentence, with `…` when something was left out.
pub fn trimmed(text: &str, max: usize) -> String {
  if text.len() <= max {
    return text.to_string();
  }
  let mut end = max;
  while !text.is_char_boundary(end) {
    end -= 1;
  }
  let head = &text[..end];
  let late = |i: &usize| *i > max / 2;
  let cut = head
    .rfind("\n\n")
    .filter(late)
    .or_else(|| head.rfind('\n').filter(late))
    .or_else(|| head.rfind(". ").map(|i| i + 1).filter(late))
    .unwrap_or(end);
  format!("{} …", text[..cut].trim_end())
}

/// The sections found for `query`, as text for a person or the model:
/// for each its title, where to read it, and its text (cut to `max`
/// bytes each). None when nothing was found.
pub fn render(found: &[Found<'_>], max: usize) -> Option<String> {
  if found.is_empty() {
    return None;
  }
  let mut out = String::new();
  for (i, f) in found.iter().enumerate() {
    if i > 0 {
      out.push_str("\n\n");
    }
    out.push_str(&format!(
      "[{}] {} ({})\n{}",
      i + 1,
      f.section.title(),
      f.section.reference(),
      trimmed(&f.section.text, max)
    ));
  }
  Some(out)
}
