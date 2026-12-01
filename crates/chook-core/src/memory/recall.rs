//! Recall: finding the facts that matter for a query, and saying why.
//!
//! # Ranking
//!
//! Every candidate gets `score = base × prior`:
//!
//! - `base` says how it was found:
//!   - a full-text hit: its BM25 score (name weighted 4, description 2,
//!     body 1) divided by the best hit's, so the best hit has 1.0;
//!   - with meaning search (vectors from the embedding model): the
//!     full-text hits and the facts closest in meaning are fused by
//!     muninn's hybrid fusion (normalised scores, meaning weighted 0.7,
//!     words 0.3), and `base` is the fused score divided by the best one.
//!     A fact counts as close in meaning only when its similarity reaches
//!     the model's floor (0.25 for the local model) and stands out from
//!     the rest of the memory (see [`MEANING_Z`]), so a query about
//!     nothing in the memory finds nothing;
//!   - a fact about a file the query names: 0.9; about another entity
//!     (topic, tool, ...) named by a query word: 0.7;
//!   - a neighbour, one edge away from one of the top hits: that hit's
//!     base × 0.5 (`relates`, `part_of`), × 0.6 (`contradicts`, worth
//!     seeing) or × 0.3 (`supersedes`).
//! - `prior` is what the fact is worth on its own:
//!   `(1 + 0.25 × importance) × (0.5 + 0.5 × recency) ×
//!   (1 + 0.1 × ln(1 + use_count)) × region weight`, where `recency =
//!   0.5^(age / 30 days)` with the age taken from the later of the last
//!   update and the last use, and the layer weight is 1.4 for the agent's
//!   own layer, 1.3 for the workspace, 1.1 for a project and 1.0 for
//!   global, so on equal terms the closer layer comes first.
//!
//! So relevance decides first; importance can lift a fact by up to 1.75×,
//! staleness can halve it. The start-up index orders by `prior` alone.
//! Superseded facts never appear.

use std::collections::HashMap;

use anyhow::Result;

use super::engine::{Fact, Memory, paths_in};
use super::store::{FactId, FactRow, RegionId, SearchHit, Term};
use super::types::{RegionKind, RegionSet, Rel};

pub const HALF_LIFE_DAYS: f64 = 30.0;
/// Full-text candidates looked at before re-ranking.
const CANDIDATES: usize = 200;
/// At most this many facts in a [`Memory::recall_wide`].
pub const WIDE_LIMIT: usize = 1000;
/// A fact is close in meaning when its similarity to the query lies this
/// many standard deviations above the mean similarity of all facts (and
/// reaches the model's floor, when it has one).
pub const MEANING_Z: f64 = 1.5;
/// Without a floor (a provider's model) the similarity must stand out
/// this much instead.
pub const MEANING_Z_NO_FLOOR: f64 = 3.0;
/// Below this many facts with vectors, the spread says little: a fact
/// must be closer than halfway from the mean to the best.
const MEANING_MIN_FACTS: usize = 12;
/// At most this many facts are found by meaning alone.
const MEANING_CANDIDATES: usize = 20;

/// How a recalled fact was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
  /// Matched the query text.
  Text,
  /// About a file or entity the query names.
  Entity,
  /// Linked to a fact that matched.
  Link,
  /// Close in meaning to the query (vector search), without sharing its
  /// words.
  Meaning,
  /// No query: the most important and recent facts.
  Top,
}

/// A fact found by [`Memory::recall`].
#[derive(Debug, Clone)]
pub struct Recalled {
  pub fact: Fact,
  pub score: f64,
  pub via: Via,
  /// Why it was included, for the model and the user.
  pub reasons: Vec<String>,
  /// The words of the fact (lower case, as they appear in its name,
  /// description or body) that matched the query's words, so a client
  /// can highlight them; empty for a fact found otherwise.
  pub matched: Vec<String>,
}

const STOP_WORDS: &[&str] = &[
  "a", "an", "and", "are", "as", "at", "be", "by", "do", "does", "for", "from",
  "how", "i", "in", "is", "it", "of", "on", "or", "that", "the", "this", "to",
  "was", "we", "what", "when", "where", "which", "who", "why", "with", "you",
  "can", "could", "may", "might", "should", "would", "will", "shall", "must",
  "my", "me", "your", "our", "us", "its", "into", "there", "these", "those",
  "have", "has", "had", "been", "did", "am", "if", "so", "any", "some",
  // German.
  "der", "die", "das", "und", "ist", "ein", "eine", "einen", "einem", "einer",
  "eines", "den", "dem", "des", "für", "mit", "von", "zu", "zum", "zur", "im",
  "auf", "aus", "bei", "beim", "vom", "nicht", "wie", "wird", "werden", "wir",
  "ich", "du", "sie", "er", "es", "wer", "wo", "wann", "warum", "oder", "aber",
  "auch", "noch", "nur", "so", "dass", "als", "am", "bis", "nach", "über",
  "um", "sind", "hat", "haben", "kann", "soll", "darf", "muss", "man", "sich",
  "mich", "mir", "mein", "meine", "welche", "dürfen", "können", "sollen",
  "müssen", "sein", "ihr", "uns", "dies", "diese", "dieser", "wenn", "was",
];

/// Endings stripped from a word to find its stem, English and German,
/// longest first. A stem keeps at least [`MIN_STEM`] letters.
const ENDINGS: &[&str] = &[
  "ationen", "ations", "ungen", "heiten", "keiten", "ation", "ingen", "ings",
  "lich", "heit", "keit", "ung", "ing", "ies", "ers", "ern", "est", "ed", "es",
  "en", "er", "em", "ly", "e", "s", "n",
];
const MIN_STEM: usize = 4;

/// A word's stem: the word without a common English or German ending
/// (`rotated` → `rotat`, `starten` → `start`, `sicherungen` → `sicher`).
/// Short words stay as they are.
pub fn stem(word: &str) -> String {
  let n = word.chars().count();
  for ending in ENDINGS {
    if let Some(base) = word.strip_suffix(ending)
      && base.chars().count() >= MIN_STEM
      && n > MIN_STEM + 1
    {
      return base.to_string();
    }
  }
  word.to_string()
}

/// A word of a query: as typed (lower case) and its stem.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueryWord {
  pub text: String,
  pub stem: String,
}

/// The words of a query, lower case, without stop words and repeats, at
/// most 16.
pub fn query_words(query: &str) -> Vec<QueryWord> {
  let mut out: Vec<QueryWord> = Vec::new();
  for word in query
    .split(|c: char| !c.is_alphanumeric())
    .filter(|w| !w.is_empty())
  {
    let word = word.to_lowercase();
    if STOP_WORDS.contains(&word.as_str()) || out.iter().any(|t| t.text == word)
    {
      continue;
    }
    let stem = stem(&word);
    out.push(QueryWord { text: word, stem });
    if out.len() == 16 {
      break;
    }
  }
  out
}

/// The search terms of a query: every word (words of three or more
/// letters also match longer words, `land` → `landlock`), its stem when
/// that is shorter (`rotated` → `rotat`, matching `rotation`), and for
/// words of five or more letters the compounds that end with them
/// (`start` → `neustart`).
pub fn query_terms(query: &str) -> Vec<Term> {
  let mut out: Vec<Term> = Vec::new();
  for w in query_words(query) {
    let n = w.text.chars().count();
    out.push(Term {
      text: w.text.clone(),
      prefix: n >= 3,
      suffix: n >= 5,
    });
    if w.stem != w.text && !out.iter().any(|t| t.text == w.stem) {
      out.push(Term {
        text: w.stem.clone(),
        prefix: true,
        suffix: w.stem.chars().count() >= 5,
      });
    }
  }
  out
}

const EXTENSIONS: &[&str] = &[
  "rs", "toml", "md", "py", "js", "ts", "tsx", "jsx", "json", "yaml", "yml",
  "c", "h", "cc", "cpp", "hpp", "cs", "go", "java", "kt", "swift", "rb", "sh",
  "ps1", "txt", "lock", "html", "css", "scss", "sql", "proto", "xml", "ini",
  "cfg", "conf", "cmake", "gradle", "lua", "vim", "nix", "zig",
];

/// Whether a word looks like a file path: a known extension (with or
/// without folders), or a folder path ending in `/`. URLs are not paths.
pub fn looks_like_path(word: &str) -> bool {
  if word.is_empty() || word.len() > 200 || word.contains("://") {
    return false;
  }
  if !word.chars().all(|c| {
    c.is_alphanumeric() || matches!(c, '/' | '\\' | '.' | '_' | '-' | '~')
  }) {
    return false;
  }
  let word = word.replace('\\', "/");
  if let Some(dir) = word.strip_suffix('/') {
    return dir.contains('/') || dir.starts_with('.') && dir.len() > 1;
  }
  let last = word.rsplit('/').next().unwrap_or(&word);
  match last.rsplit_once('.') {
    Some((stem, ext)) => {
      !stem.is_empty()
        && EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str())
    }
    None => false,
  }
}

fn recency(fact: &FactRow, now: i64) -> f64 {
  let seen = fact.last_used_at.unwrap_or(0).max(fact.updated_at);
  let age_days = (now - seen).max(0) as f64 / 86_400.0;
  0.5f64.powf(age_days / HALF_LIFE_DAYS)
}

fn region_weight(kind: RegionKind) -> f64 {
  match kind {
    RegionKind::Agent => 1.4,
    RegionKind::Workspace => 1.3,
    RegionKind::Project => 1.1,
    RegionKind::Global => 1.0,
  }
}

/// The vector hits that stand out from the rest (`all`: every fact's
/// similarity, best first) and reach `floor`, the model's least
/// similarity worth counting.
pub(super) fn meaningful(
  all: &[SearchHit],
  floor: Option<f64>,
) -> Vec<SearchHit> {
  if all.is_empty() {
    return Vec::new();
  }
  let n = all.len() as f64;
  let mean = all.iter().map(|h| h.score).sum::<f64>() / n;
  let var = all.iter().map(|h| (h.score - mean).powi(2)).sum::<f64>() / n;
  let best = all[0].score;
  let z = if floor.is_some() {
    MEANING_Z
  } else {
    MEANING_Z_NO_FLOOR
  };
  let cut = if all.len() < MEANING_MIN_FACTS {
    mean + 0.5 * (best - mean)
  } else {
    mean + z * var.sqrt()
  };
  let floor = floor.unwrap_or(f64::MIN);
  all
    .iter()
    .filter(|h| h.score >= cut && h.score >= floor)
    // With one fact there is no spread: the floor decides.
    .filter(|h| all.len() == 1 || h.score > mean)
    .take(MEANING_CANDIDATES)
    .copied()
    .collect()
}

/// What a fact is worth regardless of the query (see the module docs).
pub fn prior(fact: &FactRow, region: RegionKind, now: i64) -> f64 {
  (1.0 + 0.25 * fact.importance as f64)
    * (0.5 + 0.5 * recency(fact, now))
    * (1.0 + 0.1 * (1.0 + fact.use_count.max(0) as f64).ln())
    * region_weight(region)
}

fn rel_weight(rel: Rel) -> f64 {
  match rel {
    Rel::Relates | Rel::PartOf | Rel::About => 0.5,
    Rel::Contradicts => 0.6,
    Rel::Supersedes => 0.3,
  }
}

struct Candidate {
  base: f64,
  via: Via,
  reasons: Vec<String>,
}

impl Memory {
  /// The facts that matter for `query` in the regions of `filter`, best
  /// first, at most `limit` (1 to 50). Includes full-text hits, facts
  /// about files or entities the query names, and facts linked to the top
  /// hits, each with the reasons it was included. An empty query returns
  /// the most important and recent facts. Does not mark facts as used;
  /// call [`Memory::touch`] for what reaches the conversation.
  pub fn recall(
    &self,
    query: &str,
    filter: RegionSet,
    limit: usize,
  ) -> Result<Vec<Recalled>> {
    self.recall_ranked(query, filter, limit.clamp(1, 50), CANDIDATES)
  }

  /// [`Memory::recall`] for a list to browse rather than a model's
  /// context: up to [`WIDE_LIMIT`] facts, from as many full-text
  /// candidates, ranked the same way.
  pub fn recall_wide(
    &self,
    query: &str,
    filter: RegionSet,
    limit: usize,
  ) -> Result<Vec<Recalled>> {
    let limit = limit.clamp(1, WIDE_LIMIT);
    self.recall_ranked(query, filter, limit, CANDIDATES.max(limit))
  }

  fn recall_ranked(
    &self,
    query: &str,
    filter: RegionSet,
    limit: usize,
    candidates: usize,
  ) -> Result<Vec<Recalled>> {
    let _held = self.held()?;
    let now = self.now();
    *self.recall_note.borrow_mut() = None;
    let regions: Vec<_> = self
      .readable(filter)
      .into_iter()
      .filter(|r| !self.is_helper_layer(r.id))
      .collect();
    let kind_of: HashMap<RegionId, RegionKind> =
      regions.iter().map(|r| (r.id, r.kind)).collect();
    let ids: Vec<RegionId> = regions.iter().map(|r| r.id).collect();
    // Paths are matched as entities; of a path only the file's stem is
    // also a search word (`src/agent.rs` → `agent`), not every folder.
    let paths = paths_in(query);
    let words: Vec<String> = query
      .split_whitespace()
      .map(|w| {
        let bare = w.trim_matches(|c: char| "`'\"()[]<>,;.:!?".contains(c));
        if looks_like_path(bare) {
          let file = bare.trim_end_matches('/').rsplit(['/', '\\']).next();
          let file = file.unwrap_or(bare);
          file.split('.').next().unwrap_or(file).to_string()
        } else {
          w.to_string()
        }
      })
      .collect();
    let terms = query_terms(&words.join(" "));
    let qwords = query_words(&words.join(" "));

    let mut found: HashMap<FactId, Candidate> = HashMap::new();
    let mut rows: HashMap<FactId, FactRow> = HashMap::new();
    let load = |rows: &mut HashMap<FactId, FactRow>, id: FactId| {
      if rows.contains_key(&id) {
        return Ok(true);
      }
      match self.store.fact(id)? {
        Some(row)
          if kind_of.contains_key(&row.region)
            && row.superseded_by.is_none() =>
        {
          rows.insert(id, row);
          Ok::<bool, anyhow::Error>(true)
        }
        _ => Ok(false),
      }
    };

    if terms.is_empty() && paths.is_empty() {
      let mut top: Vec<(f64, FactRow)> = self
        .store
        .facts_in(&ids, false)?
        .into_iter()
        .map(|f| {
          let kind = kind_of[&f.region];
          (prior(&f, kind, now), f)
        })
        .collect();
      top.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.name.cmp(&b.1.name)));
      return top
        .into_iter()
        .take(limit)
        .map(|(score, row)| {
          let reasons = vec![
            quality_reason(&row, now)
              .unwrap_or_else(|| "among the most important and recent".into()),
          ];
          Ok(Recalled {
            fact: self.to_fact(row)?,
            score,
            via: Via::Top,
            reasons,
            matched: Vec::new(),
          })
        })
        .collect();
    }

    // 1. Full-text hits, fused with the facts closest in meaning when
    // there are vectors.
    let hits = self.store.search(&terms, &ids, false, candidates)?;
    let (hits, lexical) = self.rerank(hits, &qwords)?;
    let close = self.meaning_hits(query, &ids)?;
    let text_ids: std::collections::HashSet<FactId> =
      hits.iter().map(|h| h.id).collect();
    let close_ids: std::collections::HashSet<FactId> =
      close.iter().map(|h| h.id).collect();
    let fused = if close.is_empty() {
      hits
    } else {
      super::muninn_store::fuse(&close, &hits, candidates)
    };
    let best = fused.first().map_or(1.0, |h| h.score).max(f64::EPSILON);
    for hit in fused {
      if !load(&mut rows, hit.id)? {
        continue;
      }
      let mut reasons = Vec::new();
      if text_ids.contains(&hit.id) {
        reasons.push(match_reason(lexical.get(&hit.id)));
      }
      if close_ids.contains(&hit.id) {
        reasons.push("similar in meaning".to_string());
      }
      let via = if text_ids.contains(&hit.id) {
        Via::Text
      } else {
        Via::Meaning
      };
      found.insert(
        hit.id,
        Candidate {
          base: (hit.score / best).clamp(0.0, 1.0),
          via,
          reasons,
        },
      );
    }

    // 2. Facts about the files and entities the query names.
    let mut entity_hits = Vec::new();
    for path in &paths {
      for (id, entity) in self.store.facts_about_file(path)? {
        entity_hits.push((id, 0.9, format!("about {entity}")));
      }
    }
    let mut keys: Vec<String> = terms.iter().map(|t| t.text.clone()).collect();
    let whole = query.trim().to_lowercase();
    if !whole.is_empty() && !keys.contains(&whole) {
      keys.push(whole);
    }
    for (id, entity) in self.store.facts_about_keys(&keys)? {
      entity_hits.push((id, 0.7, format!("about {entity}")));
    }
    for (id, base, reason) in entity_hits {
      if !load(&mut rows, id)? {
        continue;
      }
      let entry = found.entry(id).or_insert(Candidate {
        base,
        via: Via::Entity,
        reasons: Vec::new(),
      });
      // Naming the file or entity is the more specific explanation.
      entry.via = Via::Entity;
      entry.base = entry.base.max(base);
      if !entry.reasons.contains(&reason) {
        entry.reasons.push(reason);
      }
    }

    // 3. One hop along the links of the best direct hits.
    let score_of = |id: &FactId, c: &Candidate, rows: &HashMap<_, FactRow>| {
      let row = &rows[id];
      c.base * prior(row, kind_of[&row.region], now)
    };
    let mut seeds: Vec<(FactId, f64)> = found
      .iter()
      .map(|(id, c)| (*id, score_of(id, c, &rows)))
      .collect();
    seeds.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    seeds.truncate(limit);
    let seed_ids: Vec<FactId> = seeds.iter().map(|s| s.0).collect();
    for n in self.store.neighbours(&seed_ids, 1)? {
      if !load(&mut rows, n.id)? {
        continue;
      }
      let parent = &found[&n.via];
      let base = parent.base * rel_weight(n.rel);
      let parent_name = rows[&n.via].name.clone();
      let reason = if n.outgoing {
        format!("[{parent_name}] {} this", n.rel)
      } else {
        format!("{} [{parent_name}]", n.rel)
      };
      match found.get_mut(&n.id) {
        Some(c) => {
          if !c.reasons.contains(&reason) {
            c.reasons.push(reason);
          }
        }
        None => {
          found.insert(
            n.id,
            Candidate {
              base,
              via: Via::Link,
              reasons: vec![reason],
            },
          );
        }
      }
    }

    let mut ranked: Vec<(f64, FactId)> = found
      .iter()
      .map(|(id, c)| (score_of(id, c, &rows), *id))
      .collect();
    ranked.sort_by(|a, b| {
      b.0
        .total_cmp(&a.0)
        .then_with(|| rows[&a.1].name.cmp(&rows[&b.1].name))
    });
    ranked.truncate(limit);
    let mut out = Vec::new();
    for (score, id) in ranked {
      let mut c = found.remove(&id).expect("candidate");
      let row = rows.remove(&id).expect("row");
      if let Some(q) = quality_reason(&row, now) {
        c.reasons.push(q);
      }
      let matched = lexical
        .get(&id)
        .map(|l| l.tokens.clone())
        .unwrap_or_default();
      out.push(Recalled {
        fact: self.to_fact(row)?,
        score,
        via: c.via,
        reasons: c.reasons,
        matched,
      });
    }
    Ok(out)
  }
}

impl Memory {
  /// The facts that stand out as close in meaning to `query`, when there
  /// is an embedding model; otherwise none, with a note for the user
  /// when the model failed.
  fn meaning_hits(
    &self,
    query: &str,
    ids: &[RegionId],
  ) -> Result<Vec<SearchHit>> {
    let Some(embedder) = &self.embedder else {
      return Ok(Vec::new());
    };
    if self.store.vector_model().is_none() {
      return Ok(Vec::new());
    }
    let q = embedder.query(query);
    *self.recall_note.borrow_mut() = q.note;
    let Some(vector) = q.vector else {
      return Ok(Vec::new());
    };
    let all = self.store.search_vectors(&vector, ids, false, usize::MAX)?;
    Ok(meaningful(&all, embedder.min_similarity()))
  }

  /// A one-line note about the last recall for the user (meaning search
  /// failed and recall matched words only), at most once in a row.
  pub fn recall_note(&self) -> Option<String> {
    self.recall_note.borrow().clone()
  }
}

/// How well a fact's words match the query's words (see
/// [`Memory::rerank`]).
#[derive(Debug, Clone, Default)]
pub(super) struct Lexical {
  /// The share of the query's words found, each counted 1 for the word
  /// itself, less for its stem or a longer word (see [`word_match`]).
  pub coverage: f64,
  /// The same for the name alone.
  pub name: f64,
  /// The share of neighbouring query words that stand next to each other
  /// in the fact too.
  pub phrase: f64,
  /// The fact's words that matched, in order of the query's words.
  pub tokens: Vec<String>,
  /// The query words found, with the fields they were found in.
  pub found: Vec<(String, Vec<&'static str>)>,
}

/// How well `token`, a word of a fact, matches the query word `w`: 1 for
/// the word itself, 0.8 for its stem or a word up to three letters
/// longer that begins with the word or its stem (`rotated` and
/// `rotation`), 0.5 for a still longer one (`work` and `workstation`),
/// 0.6 for a compound that ends with it (`start` and `neustart`), else
/// 0.
pub(super) fn word_match(w: &QueryWord, token: &str) -> f64 {
  if token == w.text {
    return 1.0;
  }
  let n = w.text.chars().count();
  let stem_n = w.stem.chars().count();
  if token == w.stem {
    return 0.8;
  }
  if (n >= 3 && token.starts_with(&w.text))
    || (stem_n >= MIN_STEM && token.starts_with(&w.stem))
  {
    // A much longer word says less: `work` in `workstation`.
    let extra = token.chars().count().saturating_sub(n.max(stem_n));
    return if extra <= 3 { 0.8 } else { 0.5 };
  }
  let tail = |t: &str, len: usize| {
    len >= 5 && token.len() >= t.len() + 3 && token.ends_with(t)
  };
  if tail(&w.text, n) || tail(&w.stem, stem_n) {
    return 0.6;
  }
  0.0
}

fn tokens(text: &str) -> Vec<String> {
  text
    .split(|c: char| !c.is_alphanumeric())
    .filter(|w| !w.is_empty())
    .map(str::to_lowercase)
    .collect()
}

/// Matches the query's words against a fact's name, description and
/// body.
pub(super) fn lexical(row: &FactRow, words: &[QueryWord]) -> Lexical {
  let fields = [
    ("name", tokens(&row.name)),
    ("description", tokens(&row.description)),
    ("body", tokens(&row.body)),
  ];
  let mut out = Lexical::default();
  if words.is_empty() {
    return out;
  }
  // Per query word: the best match and where (field, position).
  let mut at: Vec<Vec<(usize, usize)>> = vec![Vec::new(); words.len()];
  let (mut total, mut name) = (0.0, 0.0);
  for (i, w) in words.iter().enumerate() {
    let mut best = 0.0f64;
    let mut in_fields = Vec::new();
    for (f, (field, toks)) in fields.iter().enumerate() {
      let mut here = 0.0f64;
      for (p, t) in toks.iter().enumerate() {
        let m = word_match(w, t);
        if m > 0.0 {
          here = here.max(m);
          at[i].push((f, p));
          if !out.tokens.contains(t) {
            out.tokens.push(t.clone());
          }
        }
      }
      if here > 0.0 {
        in_fields.push(*field);
        if f == 0 {
          name += here;
        }
      }
      best = best.max(here);
    }
    total += best;
    if !in_fields.is_empty() {
      out.found.push((w.text.clone(), in_fields));
    }
  }
  let n = words.len() as f64;
  out.coverage = total / n;
  out.name = name / n;
  if words.len() > 1 {
    let pairs = (0..words.len() - 1)
      .filter(|&i| at[i].iter().any(|&(f, p)| at[i + 1].contains(&(f, p + 1))))
      .count();
    out.phrase = pairs as f64 / (n - 1.0);
  }
  out
}

impl Memory {
  /// Orders the full-text hits by how well they match: the BM25 score
  /// (relative to the best hit) weighed with how many of the query's
  /// words the fact has ([`Lexical::coverage`]: a fact with every word
  /// beats one with a single rare word), lifted when the words are in
  /// its name or stand together as in the query. Returns the hits, best
  /// first, with the match of each.
  pub(super) fn rerank(
    &self,
    hits: Vec<SearchHit>,
    words: &[QueryWord],
  ) -> Result<(Vec<SearchHit>, HashMap<FactId, Lexical>)> {
    let best = hits.first().map_or(1.0, |h| h.score).max(f64::EPSILON);
    let mut out = Vec::with_capacity(hits.len());
    let mut matches = HashMap::new();
    for h in hits {
      let Some(row) = self.store.fact(h.id)? else {
        continue;
      };
      let l = lexical(&row, words);
      let score = (h.score / best)
        * (0.3 + 0.7 * l.coverage)
        * (1.0 + 0.3 * l.name)
        * (1.0 + 0.2 * l.phrase);
      out.push(SearchHit { id: h.id, score });
      matches.insert(h.id, l);
    }
    out.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.id.cmp(&b.id)));
    Ok((out, matches))
  }
}

/// `matches "landlock" in name, body`.
fn match_reason(l: Option<&Lexical>) -> String {
  let parts: Vec<String> = l
    .map(|l| {
      l.found
        .iter()
        .take(3)
        .map(|(w, fields)| format!("\"{w}\" in {}", fields.join(", ")))
        .collect()
    })
    .unwrap_or_default();
  if parts.is_empty() {
    "matches the query".to_string()
  } else {
    format!("matches {}", parts.join("; "))
  }
}

/// Importance, freshness or frequent use, when they lifted the score.
fn quality_reason(row: &FactRow, now: i64) -> Option<String> {
  let mut parts = Vec::new();
  if row.importance >= 2 {
    parts.push(format!("importance {}", row.importance));
  }
  if now - row.updated_at < 7 * 86_400 {
    parts.push("updated this week".to_string());
  }
  if row.use_count >= 3 {
    parts.push(format!("used {} times", row.use_count));
  }
  (!parts.is_empty()).then(|| parts.join(", "))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn terms() {
    let t = query_terms("How does the Landlock lock-down work? landlock");
    let words: Vec<&str> = t.iter().map(|t| t.text.as_str()).collect();
    assert_eq!(words, ["landlock", "lock", "down", "work"]);
    assert!(t[0].prefix);
  }

  #[test]
  fn stems_and_compounds() {
    assert_eq!(stem("rotated"), "rotat");
    assert_eq!(stem("starten"), "start");
    assert_eq!(stem("sicherungen"), "sicher");
    assert_eq!(stem("keys"), "keys");
    assert_eq!(stem("work"), "work");
    let t = query_terms("rotated keys");
    let words: Vec<(&str, bool, bool)> = t
      .iter()
      .map(|t| (t.text.as_str(), t.prefix, t.suffix))
      .collect();
    assert_eq!(
      words,
      [
        ("rotated", true, true),
        ("rotat", true, true),
        ("keys", true, false)
      ]
    );
    let w = &query_words("starten work")[..];
    assert_eq!(word_match(&w[0], "starten"), 1.0);
    assert_eq!(word_match(&w[0], "start"), 0.8);
    assert_eq!(word_match(&w[0], "neustart"), 0.6);
    assert_eq!(word_match(&w[1], "workflow"), 0.5);
    assert_eq!(word_match(&w[1], "works"), 0.8);
    assert_eq!(word_match(&w[1], "network"), 0.0);
  }

  #[test]
  fn coverage_names_and_phrases() {
    let row = FactRow {
      id: 1,
      region: 1,
      kind: super::super::types::Kind::Note,
      name: "push-only-to-origin".into(),
      description: "Push only to origin".into(),
      body: "Never to the public hosting service".into(),
      source: "main".into(),
      importance: 1,
      created_at: 0,
      updated_at: 0,
      last_used_at: None,
      use_count: 0,
      superseded_by: None,
      reminder: None,
    };
    let l = lexical(&row, &query_words("push origin hosting nothing"));
    assert_eq!(l.coverage, 0.75);
    assert_eq!(l.name, 0.5);
    assert_eq!(l.phrase, 0.0);
    assert_eq!(l.tokens, ["push", "origin", "hosting"]);
    assert_eq!(l.found[2], ("hosting".into(), vec!["body"]));
    let l = lexical(&row, &query_words("public hosting"));
    assert_eq!(l.phrase, 1.0);
  }

  #[test]
  fn paths() {
    for p in ["src/agent.rs", "Cargo.toml", "./src/memory/", "a\\b\\c.py"] {
      assert!(looks_like_path(p), "{p}");
    }
    for p in [
      "and/or",
      "https://x.org/a.rs",
      "e.g.",
      "v1.2",
      "hello",
      "1.5",
    ] {
      assert!(!looks_like_path(p), "{p}");
    }
  }
}
