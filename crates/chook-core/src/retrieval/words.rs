//! The words of a query and which of them a passage has: what explains
//! a hit, and for conversations how well it fits (automatic recall sends
//! a passage unasked only when it has most of a question's words).
//!
//! Two kinds, as the features were measured:
//!
//! - [`plain`]: the query's words as they are (the memory's
//!   [`crate::memory::recall::query_words`]); a passage has a word when
//!   it has it or a longer form of it (`account` finds `accounts`).
//!   Documents.
//! - [`stemmed`]: lower case with the common English endings stripped
//!   (`shards` is `shard`), split at everything but letters and digits
//!   (`max_upload_mb` is three words), without filler words; each word
//!   weighed by how rare it is among the passages. Conversations.

/// Plain words; see the module docs.
pub mod plain {
  /// The words of a query that are worth matching, lower case.
  pub fn words(query: &str) -> Vec<String> {
    crate::memory::recall::query_words(query)
      .into_iter()
      .map(|w| w.text)
      .collect()
  }

  /// Whether `text` (lower case) has a word that is `word` or starts with
  /// it (when `word` has at least four letters).
  pub fn has_word(text: &str, word: &str) -> bool {
    text
      .split(|c: char| !c.is_alphanumeric())
      .any(|w| w == word || (word.chars().count() >= 4 && w.starts_with(word)))
  }

  /// The words of `terms` that `text` has.
  pub fn matched(terms: &[String], text: &str) -> Vec<String> {
    let lower = text.to_lowercase();
    terms
      .iter()
      .filter(|w| has_word(&lower, w))
      .cloned()
      .collect()
  }
}

/// Stemmed English words; see the module docs.
pub mod stemmed {
  use std::collections::HashSet;

  /// Strips the common English plural and verb endings, so `shards`
  /// matches `shard` and `rotated` `rotate`d text (a rough stem, for
  /// telling how well a passage fits; search itself stems properly).
  pub fn stem(word: &str) -> String {
    let n = word.chars().count();
    for (suffix, keep) in [("ies", "y"), ("es", ""), ("s", ""), ("ing", "")] {
      if n > suffix.len() + 3
        && let Some(base) = word.strip_suffix(suffix)
      {
        return format!("{base}{keep}");
      }
    }
    match word.strip_suffix("ed") {
      Some(base) if n > 5 => base.to_string(),
      _ => word.to_string(),
    }
  }

  /// The words of `text`, lower case and stemmed, split at everything but
  /// letters and digits (so `max_upload_mb` is three words).
  pub fn tokens(text: &str) -> HashSet<String> {
    text
      .split(|c: char| !c.is_alphanumeric())
      .filter(|w| !w.is_empty())
      .map(|w| stem(&w.to_lowercase()))
      .collect()
  }

  /// The distinct words of a query that say something: stemmed, at least
  /// three characters (numbers two), not a common English or German
  /// filler word.
  pub fn words(text: &str) -> Vec<String> {
    const STOP: &[&str] = &[
      "the", "and", "for", "are", "was", "were", "that", "this", "with",
      "what", "which", "who", "how", "why", "when", "where", "did", "does",
      "has", "have", "had", "you", "your", "our", "its", "from", "into",
      "about", "there", "their", "them", "then", "than", "can", "could",
      "would", "should", "will", "not", "but", "all", "any", "one", "use",
      "used", "set", "get", "many", "much", "there", "der", "die", "das",
      "und", "ist", "wie", "wir", "ich", "mit", "von", "den", "dem", "des",
      "ein", "eine", "nicht", "auf",
    ];
    let mut seen = HashSet::new();
    text
      .split(|c: char| !c.is_alphanumeric())
      .map(str::to_lowercase)
      .filter(|w| {
        let digits = w.chars().all(|c| c.is_ascii_digit());
        w.chars().count() >= if digits { 2 } else { 3 }
          && !STOP.contains(&w.as_str())
      })
      .map(|w| stem(&w))
      .filter(|w| seen.insert(w.clone()))
      .collect()
  }

  /// How much each word says among `passages` passages, of which
  /// `frequency(word)` have it: its inverse document frequency (a word
  /// in every passage says nothing, a rare one a lot; one no passage has
  /// cannot tell passages apart and counts for nothing).
  pub fn weights(
    words: &[String],
    passages: usize,
    frequency: &dyn Fn(&str) -> usize,
  ) -> Vec<f64> {
    let n = passages.max(1) as f64;
    words
      .iter()
      .map(|w| {
        let df = frequency(w) as f64;
        if df == 0.0 {
          0.0
        } else {
          ((n + 1.0) / (df + 1.0)).ln().max(0.05)
        }
      })
      .collect()
  }

  /// How much of `query` (its words, each weighted by `weights`) `text`
  /// has, from 0 to 1.
  pub fn coverage(query: &[String], weights: &[f64], text: &str) -> f64 {
    let total: f64 = weights.iter().sum();
    if query.is_empty() || total <= 0.0 {
      return 0.0;
    }
    let have = tokens(text);
    let found: f64 = query
      .iter()
      .zip(weights)
      .filter(|(w, _)| have.contains(w.as_str()))
      .map(|(_, weight)| weight)
      .sum();
    found / total
  }

  /// The words of `query` that `text` has.
  pub fn matched(query: &[String], text: &str) -> Vec<String> {
    let have = tokens(text);
    query
      .iter()
      .filter(|w| have.contains(w.as_str()))
      .cloned()
      .collect()
  }
}
