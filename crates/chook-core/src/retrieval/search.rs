//! Hybrid search: the passages that match a query's words (BM25) and
//! those closest to it in meaning (cosine similarity of the local
//! model's vectors), fused by muninn's weighted fusion: each list's
//! scores normalised to 0..1, then `meaning × similarity + (1 − meaning)
//! × words`.
//!
//! What differs between features is their [`Tuning`], each measured on
//! its own material:
//!
//! - documents ([`DOCUMENTS`]): meaning 0.7, as the memory; only passages
//!   whose similarity reaches the model's floor and stands out from the
//!   other passages take part (on the test documents of docs/documents.md
//!   this put the right page first more often);
//! - conversations ([`CONVERSATIONS`], the archive and the history):
//!   meaning 0.3; every passage the vector search returns takes part
//!   (passages of a conversation are long and full of code, where words
//!   find a detail and meaning blurs it; see docs/context.md).

use std::collections::{HashMap, HashSet};

use super::store::Hits;

/// Which passages found by meaning take part in the fusion, and which
/// count as close in meaning when a hit is explained.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum MeaningCut {
  /// Those whose similarity reaches the model's floor and stands `z`
  /// standard deviations above the mean of all compared.
  StandOut { z: f64 },
  /// All of them; close in meaning from a similarity of `close`.
  All { close: f64 },
}

/// How a feature searches; see the module docs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tuning {
  /// The weight of meaning against words (words weigh `1 − meaning`).
  pub meaning: f32,
  pub cut: MeaningCut,
}

/// Documents: as the memory's recall.
pub const DOCUMENTS: Tuning = Tuning {
  meaning: 0.7,
  cut: MeaningCut::StandOut {
    z: crate::memory::recall::MEANING_Z,
  },
};

/// The archive of a conversation and the history of conversations.
pub const CONVERSATIONS: Tuning = Tuning {
  meaning: 0.3,
  cut: MeaningCut::All { close: 0.45 },
};

/// One passage of a fused list.
#[derive(Debug, Clone, PartialEq)]
pub struct Ranked {
  pub id: u64,
  /// The fused score (only for ordering).
  pub score: f64,
  /// Its similarity of meaning, when the vector search returned it.
  pub similarity: Option<f64>,
  /// Close in meaning to the query (see [`MeaningCut`]).
  pub close: bool,
}

/// The similarity from which a passage stands out: `z` standard
/// deviations above the mean of `all` (nothing stands out among fewer
/// than four).
pub fn stand_out(all: &[f64], z: f64) -> f64 {
  if all.len() < 4 {
    return f64::MIN;
  }
  let n = all.len() as f64;
  let mean = all.iter().sum::<f64>() / n;
  let var = all.iter().map(|s| (s - mean).powi(2)).sum::<f64>() / n;
  mean + z * var.sqrt()
}

fn muninn_hits(list: &[(u64, f64)]) -> Vec<muninn::SearchHit> {
  list
    .iter()
    .map(|(id, s)| muninn::SearchHit::new(*id, *s as f32))
    .collect()
}

/// Fuses the text hits (best first) and the vector hits (all that were
/// compared, for the spread of similarities; best first, except with
/// [`MeaningCut::StandOut`], which sorts those that stand out) by
/// `tuning`, with `floor` the model's least useful similarity: at most
/// `candidates`, best first.
pub fn fuse(
  text: Hits,
  mut vector: Hits,
  tuning: &Tuning,
  floor: f64,
  candidates: usize,
) -> Vec<Ranked> {
  let similarity: HashMap<u64, f64> = vector.iter().copied().collect();
  let close: HashSet<u64> = match tuning.cut {
    MeaningCut::StandOut { z } => {
      let all: Vec<f64> = vector.iter().map(|(_, s)| *s).collect();
      let stand = stand_out(&all, z).max(floor);
      vector.retain(|(_, s)| *s >= stand);
      sort(&mut vector);
      vector.iter().map(|(id, _)| *id).collect()
    }
    MeaningCut::All { close } => vector
      .iter()
      .filter(|(_, s)| *s >= close)
      .map(|(id, _)| *id)
      .collect(),
  };
  vector.truncate(candidates);
  let fused: Hits = if vector.is_empty() {
    text
  } else {
    let w = tuning.meaning;
    muninn::Fusion::Weighted {
      vector: w,
      text: 1.0 - w,
    }
    .fuse(&muninn_hits(&vector), &muninn_hits(&text), candidates)
    .into_iter()
    .filter_map(|h| match h.id {
      muninn::Id::U64(id) => Some((id, f64::from(h.score))),
      muninn::Id::Str(_) => None,
    })
    .collect()
  };
  fused
    .into_iter()
    .map(|(id, score)| Ranked {
      id,
      score,
      similarity: similarity.get(&id).copied(),
      close: close.contains(&id),
    })
    .collect()
}

/// Best first, the higher id last among equals: the order of hits
/// gathered from several stores.
pub fn sort(hits: &mut Hits) {
  hits.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
}

/// Why a passage was found, for the model and the user: `words: oil,
/// km`, `similar in meaning`, both, or nothing.
pub fn explain(words: &[String], meaning: bool) -> Vec<String> {
  let mut why = Vec::new();
  if !words.is_empty() {
    why.push(format!("words: {}", words.join(", ")));
  }
  if meaning {
    why.push("similar in meaning".to_string());
  }
  why
}
