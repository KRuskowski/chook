//! Finding and reading passages.
//!
//! [`Documents::search`] ranks passages like recall ranks facts: the BM25
//! hits over the passages' words (headings weighted 2) and, with the
//! local model, the passages closest in meaning are fused by the
//! memory's hybrid fusion ([`crate::memory::muninn_store::fuse`]:
//! normalised scores, meaning 0.7, words 0.3). A passage counts as close
//! in meaning only when its similarity reaches the model's floor (0.25
//! for the local model) and stands out from the other passages (1.5
//! standard deviations above their mean), so a question about something
//! the documents do not contain finds little by meaning. Without the
//! model, search matches words only.
//!
//! [`Documents::read`] returns a passage, a page or a section with its
//! neighbours, up to [`READ_BYTES`].

use std::collections::{HashMap, HashSet};

use anyhow::{Context as _, Result, bail};

use super::store::{self, DocMeta, Scope, Stored};
use super::{Documents, Listed};
use crate::memory::store::SearchHit;

/// Candidates taken from each list before fusion.
const CANDIDATES: usize = 100;
/// The most bytes of a passage shown in a search result.
pub const EXCERPT_BYTES: usize = 1200;
/// The most bytes [`Documents::read`] returns.
pub const READ_BYTES: usize = 12_000;

/// A passage found by [`Documents::search`].
#[derive(Debug, Clone)]
pub struct Hit {
  pub doc: DocMeta,
  pub scope: Scope,
  pub passage: Stored,
  /// The fused score divided by the best one: 1.0 for the best.
  pub score: f64,
  /// Query words the passage contains.
  pub words: Vec<String>,
  /// Close in meaning to the query.
  pub meaning: bool,
}

/// What search found, and how.
#[derive(Debug, Clone, Default)]
pub struct Found {
  pub hits: Vec<Hit>,
  /// Meaning search took part (the model was ready and the documents
  /// have vectors).
  pub meaning: bool,
}

/// Where [`Documents::read`] starts.
#[derive(Debug, Clone, PartialEq)]
pub enum At {
  Page(u32),
  Section(String),
  Chunk(u32),
  /// The beginning.
  Start,
}

/// What [`Documents::read`] returns.
#[derive(Debug, Clone)]
pub struct Read {
  pub doc: DocMeta,
  pub passages: Vec<Stored>,
  /// The heading a section read started at.
  pub section: Option<String>,
  /// The next passage, when the budget ended the read before the end of
  /// what was asked for or the document.
  pub more: Option<u32>,
}

/// The words of a query that are worth matching, lower case (the words
/// themselves: [`has_word`] matches longer forms).
pub fn words(query: &str) -> Vec<String> {
  crate::memory::recall::query_words(query)
    .into_iter()
    .map(|w| w.text)
    .collect()
}

/// Whether `text` (lower case) has a word that is `word` or starts with
/// it (`account` finds `accounts`).
fn has_word(text: &str, word: &str) -> bool {
  text
    .split(|c: char| !c.is_alphanumeric())
    .any(|w| w == word || (word.chars().count() >= 4 && w.starts_with(word)))
}

impl Documents {
  /// The passages that matter for `query`, best first, at most `limit`
  /// (1 to 20), in the document `document` (a name or id) or all.
  pub fn search(
    &self,
    query: &str,
    document: Option<&str>,
    limit: usize,
  ) -> Result<Found> {
    let limit = limit.clamp(1, 20);
    let only = document
      .filter(|d| !d.trim().is_empty())
      .map(|d| self.find(d))
      .transpose()?;
    let mut sets: Vec<(Scope, std::path::PathBuf)> = Vec::new();
    for l in self.list()? {
      if only.as_ref().is_some_and(|o| o.dir != l.dir) {
        continue;
      }
      if !sets.iter().any(|(_, d)| *d == l.dir) {
        sets.push((l.scope.clone(), l.dir.clone()));
      }
    }
    let ids: Vec<&str> = only.iter().map(|o| o.doc.id.as_str()).collect();
    let embedder = self.embedder().filter(|e| e.ready());
    let model = embedder.as_ref().and_then(|e| e.model());
    let floor = embedder
      .as_ref()
      .and_then(|e| e.min_similarity())
      .unwrap_or(0.0);
    let vector = match &embedder {
      Some(e) if !query.trim().is_empty() => e.query(query).vector,
      _ => None,
    };
    let mut text_hits = Vec::new();
    let mut vector_hits = Vec::new();
    let mut origin: HashMap<u64, usize> = HashMap::new();
    let mut metas: Vec<Option<(Scope, store::SetMeta)>> =
      vec![None; sets.len()];
    let mut meaning = false;
    // Every passage's similarity, to tell which stand out.
    let mut similarities: Vec<f64> = Vec::new();
    for (i, (scope, dir)) in sets.iter().enumerate() {
      let Some(open) = store::open(dir, false)? else {
        continue;
      };
      for (id, score) in open.search_text(query, &ids, CANDIDATES)? {
        origin.insert(id, i);
        text_hits.push(SearchHit {
          id: id as i64,
          score,
        });
      }
      if let (Some(model), Some(v)) = (&model, &vector) {
        let has = open
          .meta
          .documents
          .iter()
          .any(|d| d.vectors.as_deref() == Some(model.key.as_str()));
        if has {
          meaning = true;
        }
        let all: usize =
          open.meta.documents.iter().map(|d| d.chunks as usize).sum();
        for (id, score) in open.search_vectors(model, v, &ids, all.max(1))? {
          similarities.push(score);
          if score < floor {
            continue;
          }
          origin.insert(id, i);
          vector_hits.push(SearchHit {
            id: id as i64,
            score,
          });
        }
      }
      metas[i] = Some((scope.clone(), open.meta.clone()));
    }
    let by_score = |a: &SearchHit, b: &SearchHit| {
      b.score.total_cmp(&a.score).then(a.id.cmp(&b.id))
    };
    text_hits.sort_by(by_score);
    vector_hits.sort_by(by_score);
    let stand = stand_out(&similarities).max(floor);
    let close: HashSet<i64> = vector_hits
      .iter()
      .filter(|h| h.score >= stand)
      .map(|h| h.id)
      .collect();
    // Only passages that stand out take part (as in recall): on the test
    // set this put the right page first more often than every passage
    // above the floor (59% against 56%, recall@5 the same).
    vector_hits.retain(|h| h.score >= stand);
    vector_hits.truncate(CANDIDATES);
    let fused = if vector_hits.is_empty() {
      text_hits.clone()
    } else {
      crate::memory::muninn_store::fuse(&vector_hits, &text_hits, CANDIDATES)
    };
    let best = fused.first().map_or(1.0, |h| h.score).max(f64::EPSILON);
    let terms = words(query);
    let mut hits = Vec::new();
    // Opened again for the passages' text, one set at a time.
    let mut open_sets: HashMap<usize, store::Open> = HashMap::new();
    for h in fused.into_iter().take(limit) {
      let id = h.id as u64;
      let Some(&set) = origin.get(&id) else {
        continue;
      };
      let (key, n) = store::split_id(id);
      let Some(Some((scope, meta))) = metas.get(set) else {
        continue;
      };
      let Some(doc) = meta.documents.iter().find(|d| d.key == key) else {
        continue;
      };
      if let std::collections::hash_map::Entry::Vacant(slot) =
        open_sets.entry(set)
      {
        let Some(open) = store::open(&sets[set].1, false)? else {
          continue;
        };
        slot.insert(open);
      }
      let Some(passage) = open_sets[&set].passage(doc, n)? else {
        continue;
      };
      let lower = format!("{} {}", passage.heading.join(" "), passage.text)
        .to_lowercase();
      let matched: Vec<String> = terms
        .iter()
        .filter(|w| has_word(&lower, w))
        .cloned()
        .collect();
      hits.push(Hit {
        doc: doc.clone(),
        scope: scope.clone(),
        passage,
        score: (h.score / best).clamp(0.0, 1.0),
        words: matched,
        meaning: close.contains(&h.id),
      });
    }
    Ok(Found { hits, meaning })
  }

  /// A passage, page or section of `document` with `around` neighbouring
  /// passages on each side (0 to 3), up to [`READ_BYTES`].
  pub fn read(&self, document: &str, at: At, around: u32) -> Result<Read> {
    let around = around.min(3);
    let Listed { dir, doc, .. } = self.find(document)?;
    let open = store::open(&dir, false)?
      .with_context(|| format!("{} is gone", doc.name))?;
    let all = open.passages(&doc)?;
    drop(open);
    if all.is_empty() {
      bail!("{} has no passages", doc.name);
    }
    let last = all.len() - 1;
    let pos = |n: u32| all.iter().position(|s| s.n() == n);
    // The passages asked for (first, last), before the neighbours.
    let mut section = None;
    let mut stop: Option<usize> = None;
    let (first, end) = match &at {
      At::Start => (0, 0),
      At::Chunk(n) => {
        let i = pos(*n).with_context(|| {
          format!(
            "{} has passages 0 to {}; there is no passage {n}",
            doc.name,
            all.len() - 1
          )
        })?;
        (i, i)
      }
      At::Page(p) => {
        let on: Vec<usize> = all
          .iter()
          .enumerate()
          .filter(|(_, s)| s.pages.is_some_and(|(a, b)| a <= *p && *p <= b))
          .map(|(i, _)| i)
          .collect();
        match (on.first(), on.last()) {
          (Some(a), Some(b)) => (*a, *b),
          _ => match doc.pages {
            Some(n) if *p > n || *p == 0 => {
              bail!("{} has pages 1 to {n}; there is no page {p}", doc.name)
            }
            Some(_) => {
              // A page without text: the next passage after it.
              let i = all
                .iter()
                .position(|s| s.pages.is_some_and(|(a, _)| a > *p))
                .unwrap_or(last);
              (i, i)
            }
            None => bail!(
              "{} has no pages (it is a text file); read it by section or \
               passage",
              doc.name
            ),
          },
        }
      }
      At::Section(name) => {
        let (h, next) = find_heading(&doc, name)?;
        section = Some(h.title.clone());
        let starts = |s: &Stored| -> bool {
          match (h.page, h.line) {
            (Some(p), _) => s.pages.is_some_and(|(_, b)| b >= p),
            (None, Some(l)) => s.lines.is_some_and(|(_, b)| b >= l),
            _ => s.heading.iter().any(|t| t == &h.title),
          }
        };
        let i = all.iter().position(starts).unwrap_or(0);
        // Up to where the next heading of the same or a higher level
        // starts.
        let j = match next {
          Some(n) => all
            .iter()
            .rposition(|s| match (n.page, n.line) {
              (Some(p), _) => s.pages.is_some_and(|(a, _)| a < p),
              (None, Some(l)) => s.lines.is_some_and(|(a, _)| a < l),
              _ => false,
            })
            .unwrap_or(i)
            .max(i),
          None => last,
        };
        stop = Some(j);
        (i, i)
      }
    };
    let from = first.saturating_sub(around as usize);
    let to = match stop {
      Some(j) => (j + around as usize).min(last),
      None => (end + around as usize).min(last),
    };
    let mut passages = Vec::new();
    let mut bytes = 0;
    let mut more = None;
    for s in all.iter().take(to + 1).skip(from) {
      if bytes + s.text.len() > READ_BYTES && !passages.is_empty() {
        more = Some(s.n());
        break;
      }
      bytes += s.text.len();
      passages.push(s.clone());
    }
    Ok(Read {
      doc,
      passages,
      section,
      more,
    })
  }
}

/// The similarity from which a passage counts as close in meaning: this
/// many standard deviations above the mean of all passages (as recall
/// does for facts, [`crate::memory::recall::MEANING_Z`]).
fn stand_out(all: &[f64]) -> f64 {
  if all.len() < 4 {
    return f64::MIN;
  }
  let n = all.len() as f64;
  let mean = all.iter().sum::<f64>() / n;
  let var = all.iter().map(|s| (s - mean).powi(2)).sum::<f64>() / n;
  mean + crate::memory::recall::MEANING_Z * var.sqrt()
}

/// The heading `name` stands for (exactly, at its start, or anywhere in
/// it, ignoring case), with the next heading of the same or a higher
/// level.
fn find_heading<'a>(
  doc: &'a DocMeta,
  name: &str,
) -> Result<(&'a super::chunk::Heading, Option<&'a super::chunk::Heading>)> {
  let want = name.trim().to_lowercase();
  let hs = &doc.headings;
  let pick = hs
    .iter()
    .position(|h| h.title.to_lowercase() == want)
    .or_else(|| {
      hs.iter()
        .position(|h| h.title.to_lowercase().starts_with(&want))
    })
    .or_else(|| {
      hs.iter()
        .position(|h| h.title.to_lowercase().contains(&want))
    });
  let Some(i) = pick else {
    if hs.is_empty() {
      bail!(
        "{} has no headings; read it by page or passage, or search it",
        doc.name
      );
    }
    let some: Vec<&str> =
      hs.iter().take(12).map(|h| h.title.as_str()).collect();
    bail!(
      "{} has no section `{name}`; its headings include: {}",
      doc.name,
      some.join("; ")
    );
  };
  let h = &hs[i];
  let next = hs[i + 1..].iter().find(|n| n.level <= h.level);
  Ok((h, next))
}

/// `p. 12`, `pp. 12-13`, `lines 40-60`.
pub fn position(s: &Stored) -> String {
  match (s.pages, s.lines) {
    (Some((a, b)), _) if a == b => format!("p. {a}"),
    (Some((a, b)), _) => format!("pp. {a}-{b}"),
    (None, Some((a, b))) if a == b => format!("line {a}"),
    (None, Some((a, b))) => format!("lines {a}-{b}"),
    _ => String::new(),
  }
}

/// The part of a passage around the query's words: the whole passage
/// when it is short, else the window of [`EXCERPT_BYTES`] with the most
/// matches, cut at words.
pub fn excerpt(text: &str, words: &[String]) -> String {
  let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
  if flat.len() <= EXCERPT_BYTES + EXCERPT_BYTES / 5 {
    return flat;
  }
  let lower = flat.to_lowercase();
  // Positions of matches (lower-casing may move bytes; clamp later).
  let mut at: Vec<usize> = Vec::new();
  for w in words {
    let mut from = 0;
    while let Some(i) = lower[from..].find(w.as_str()) {
      at.push(from + i);
      from += i + w.len();
    }
  }
  at.sort_unstable();
  let mut start = 0;
  let mut best = 0;
  for &a in &at {
    let begin = a.saturating_sub(EXCERPT_BYTES / 4);
    let count = at
      .iter()
      .filter(|&&b| b >= begin && b < begin + EXCERPT_BYTES)
      .count();
    if count > best {
      best = count;
      start = begin;
    }
  }
  let start = floor(&flat, start.min(flat.len()));
  let start = if start == 0 {
    0
  } else {
    flat[start..]
      .find(' ')
      .map(|i| start + i + 1)
      .unwrap_or(start)
  };
  let mut end = floor(&flat, (start + EXCERPT_BYTES).min(flat.len()));
  if end < flat.len()
    && let Some(i) = flat[start..end].rfind(' ')
  {
    end = start + i;
  }
  let mut out = String::new();
  if start > 0 {
    out.push('…');
  }
  out.push_str(&flat[start..end]);
  if end < flat.len() {
    out.push('…');
  }
  out
}

fn floor(s: &str, mut i: usize) -> usize {
  while !s.is_char_boundary(i) {
    i -= 1;
  }
  i
}
