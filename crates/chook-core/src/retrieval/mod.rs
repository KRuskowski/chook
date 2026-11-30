//! The retrieval layer shared by everything chook looks up in passages
//! of text: large documents ([`crate::documents`], also the pages the web
//! tools keep), the archive of a compacted conversation
//! ([`crate::context::archive`]) and the history of past conversations
//! ([`crate::context::history`]).
//!
//! - [`store`]: passages in a muninn database, one collection of their
//!   text (searched with BM25) and one of vectors per embedding model
//!   (cosine similarity), with the [`store::Layout`] each feature keeps
//!   on disk; giving passages their vectors later, when the model
//!   appears ([`store::Store::missing_vectors`], [`embed`]).
//! - [`search`]: hybrid search, the two lists fused by muninn's weighted
//!   fusion, with each feature's [`search::Tuning`] (how much meaning
//!   weighs against words, which passages count as close in meaning).
//! - [`words`]: the words of a query and which of them a passage has,
//!   for explaining a hit ("words: oil, km", "similar in meaning"):
//!   plain words (documents) or stemmed English (conversations).
//! - [`sweep`]: deleting the stores of conversations that are gone.
//!
//! Nothing here leaves the computer: the vectors come from the memory's
//! local model ([`crate::memory::embed::LocalEmbedder`]).

pub mod search;
pub mod store;
pub mod sweep;
pub mod words;

use anyhow::Result;

use crate::memory::embed::Embedder;

/// Passages given vectors per call of the model.
pub const VECTOR_BATCH: usize = 64;

/// The vectors of `texts`, computed in batches of [`VECTOR_BATCH`];
/// `progress` hears how many are done after each batch. Stops at the
/// first batch that fails: what was done before it is returned with the
/// error, so a caller can keep it or not.
pub fn embed(
  embedder: &dyn Embedder,
  texts: &[String],
  progress: &dyn Fn(usize),
) -> (Vec<Vec<f32>>, Option<anyhow::Error>) {
  let mut out = Vec::with_capacity(texts.len());
  for batch in texts.chunks(VECTOR_BATCH) {
    match embedder.passages(batch) {
      Ok(v) => out.extend(v),
      Err(e) => return (out, Some(e)),
    }
    progress(out.len());
  }
  (out, None)
}

/// [`embed`], all or nothing.
pub fn embed_all(
  embedder: &dyn Embedder,
  texts: &[String],
) -> Result<Vec<Vec<f32>>> {
  match embed(embedder, texts, &|_| {}) {
    (v, None) => Ok(v),
    (_, Some(e)) => Err(e),
  }
}

#[cfg(test)]
mod tests;
