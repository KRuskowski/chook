//! Recall: finding the facts that matter for a query, and saying why.
//!
//! # Ranking
//!
//! Every candidate gets `score = base × prior`:
//!
//! - `base` says how it was found:
//!   - a full-text hit: its BM25 score (name weighted 4, description 2,
//!     body 1) divided by the best hit's, so the best hit has 1.0;
//!   - a fact about a file the query names: 0.9; about another entity
//!     (topic, tool, ...) named by a query word: 0.7;
//!   - a neighbour, one edge away from one of the top hits: that hit's
//!     base × 0.5 (`relates`, `part_of`), × 0.6 (`contradicts`, worth
//!     seeing) or × 0.3 (`supersedes`).
//! - `prior` is what the fact is worth on its own:
//!   `(1 + 0.25 × importance) × (0.5 + 0.5 × recency) ×
//!   (1 + 0.1 × ln(1 + use_count)) × region weight`, where `recency =
//!   0.5^(age / 30 days)` with the age taken from the later of the last
//!   update and the last use, and the region weight is 1.3 for the
//!   workspace, 1.2 for the session, 1.1 for a project and 1.0 for global.
//!
//! So relevance decides first; importance can lift a fact by up to 1.75×,
//! staleness can halve it. The start-up index orders by `prior` alone.
//! Superseded facts never appear.

use std::collections::HashMap;

use anyhow::Result;

use super::engine::{Fact, Memory, paths_in};
use super::store::{FactId, FactRow, RegionId, Term};
use super::types::{RegionKind, RegionSet, Rel};

pub const HALF_LIFE_DAYS: f64 = 30.0;
/// Full-text candidates looked at before re-ranking.
const CANDIDATES: usize = 200;

/// How a recalled fact was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via {
  /// Matched the query text.
  Text,
  /// About a file or entity the query names.
  Entity,
  /// Linked to a fact that matched.
  Link,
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
}

const STOP_WORDS: &[&str] = &[
  "a", "an", "and", "are", "as", "at", "be", "by", "do", "does", "for", "from",
  "how", "i", "in", "is", "it", "of", "on", "or", "that", "the", "this", "to",
  "was", "we", "what", "when", "where", "which", "who", "why", "with", "you",
  "der", "die", "das", "und", "ist",
];

/// The words of a query, lower case, without stop words and repeats; words
/// of three or more letters also match longer words (`land` → `landlock`).
pub fn query_terms(query: &str) -> Vec<Term> {
  let mut out: Vec<Term> = Vec::new();
  for word in query
    .split(|c: char| !c.is_alphanumeric())
    .filter(|w| !w.is_empty())
  {
    let word = word.to_lowercase();
    if STOP_WORDS.contains(&word.as_str()) || out.iter().any(|t| t.text == word)
    {
      continue;
    }
    let prefix = word.chars().count() >= 3;
    out.push(Term { text: word, prefix });
    if out.len() == 16 {
      break;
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
    RegionKind::Workspace => 1.3,
    RegionKind::Session => 1.2,
    RegionKind::Project => 1.1,
    RegionKind::Global => 1.0,
  }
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
    let limit = limit.clamp(1, 50);
    let now = self.now();
    let regions = self.readable(filter);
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
          })
        })
        .collect();
    }

    // 1. Full-text hits.
    let hits = self.store.search(&terms, &ids, false, CANDIDATES)?;
    let best = hits.first().map_or(1.0, |h| h.score).max(f64::EPSILON);
    for hit in hits {
      if !load(&mut rows, hit.id)? {
        continue;
      }
      let reason = match_reason(&rows[&hit.id], &terms);
      found.insert(
        hit.id,
        Candidate {
          base: (hit.score / best).clamp(0.0, 1.0),
          via: Via::Text,
          reasons: vec![reason],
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
      out.push(Recalled {
        fact: self.to_fact(row)?,
        score,
        via: c.via,
        reasons: c.reasons,
      });
    }
    Ok(out)
  }
}

/// `matches "landlock" in name, body`.
fn match_reason(row: &FactRow, terms: &[Term]) -> String {
  let fields = [
    ("name", row.name.replace('-', " ").to_lowercase()),
    ("description", row.description.to_lowercase()),
    ("body", row.body.to_lowercase()),
  ];
  let mut parts = Vec::new();
  for term in terms {
    let found: Vec<&str> = fields
      .iter()
      .filter(|(_, text)| contains_word(text, &term.text, term.prefix))
      .map(|(name, _)| *name)
      .collect();
    if !found.is_empty() {
      parts.push(format!("\"{}\" in {}", term.text, found.join(", ")));
    }
    if parts.len() == 3 {
      break;
    }
  }
  if parts.is_empty() {
    "matches the query".to_string()
  } else {
    format!("matches {}", parts.join("; "))
  }
}

fn contains_word(text: &str, word: &str, prefix: bool) -> bool {
  text
    .split(|c: char| !c.is_alphanumeric())
    .any(|w| w == word || (prefix && w.starts_with(word)))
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
