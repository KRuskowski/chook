//! How well recall finds the right facts, measured on a fixed memory of
//! 200 facts in German and English with 62 questions
//! (`testdata/recall/`), most of them asked in other words than the
//! facts use, some in the other language.
//!
//! Three numbers per run: the share of the relevant facts among the
//! first five (of at most five relevant ones), the mean reciprocal rank
//! of the first relevant fact, and the share of questions whose best
//! answer comes first.
//!
//! The words-only run is a normal test with floors under the numbers.
//! The run with the local model needs the model files: set
//! `CHOOK_TEST_MODEL_DIR` to a memory folder whose `models/` holds them
//! (`CHOOK_MEMORY_DIR=DIR chook memory fetch-model` downloads them) and
//! run `cargo test -p chook-core recall_quality -- --ignored
//! --nocapture`.

use std::path::Path;
use std::sync::Arc;

use super::embed::{self, Embedder};
use super::engine::{Memory, RememberInput};
use super::types::{Context, Kind, MemoryAccess, ProjectRef, RegionSet};

const FACTS: &str = include_str!("testdata/recall/facts.tsv");
const QUERIES: &str = include_str!("testdata/recall/queries.tsv");
const NOW: i64 = 1_800_000_000;

/// The three numbers of a run.
#[derive(Debug, Clone, Copy)]
pub(super) struct Quality {
  pub at5: f64,
  pub mrr: f64,
  pub best_first: f64,
}

fn rows(text: &str) -> impl Iterator<Item = Vec<&str>> {
  text
    .lines()
    .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
    .map(|l| l.split('\t').collect())
}

/// Loads the fixture's facts into a fresh memory in `dir`.
fn load(dir: &Path, project: &Path) -> Memory {
  let ctx = Context::project(ProjectRef::at(project));
  let mut m = Memory::open(dir, &ctx, MemoryAccess::main(), "main").unwrap();
  m.set_clock(Some(NOW));
  m.batch(|m| {
    for r in rows(FACTS) {
      m.remember(RememberInput {
        name: r[0].into(),
        kind: Some(Kind::parse(r[1]).unwrap()),
        importance: Some(r[2].parse().unwrap()),
        description: r[3].into(),
        body: r[4].into(),
        ..RememberInput::default()
      })?;
    }
    Ok(())
  })
  .unwrap();
  m
}

/// Runs every question through recall.
fn measure(m: &Memory, verbose: bool) -> Quality {
  let (mut at5, mut mrr, mut best, mut n) = (0.0, 0.0, 0.0, 0.0);
  for r in rows(QUERIES) {
    let relevant: Vec<&str> = r[1].split(',').collect();
    let found: Vec<String> = m
      .recall(r[0], RegionSet::ALL, 10)
      .unwrap()
      .into_iter()
      .map(|f| f.fact.name.clone())
      .collect();
    let top5 = found
      .iter()
      .take(5)
      .filter(|f| relevant.contains(&f.as_str()));
    at5 += top5.count() as f64 / relevant.len().min(5) as f64;
    let first = found.iter().position(|f| relevant.contains(&f.as_str()));
    mrr += first.map_or(0.0, |i| 1.0 / (i + 1) as f64);
    let top = found.first().is_some_and(|f| f == relevant[0]);
    best += f64::from(u8::from(top));
    n += 1.0;
    if verbose && !top {
      println!("  {:<48} -> {:?}", r[0], &found[..found.len().min(3)]);
    }
  }
  Quality {
    at5: at5 / n,
    mrr: mrr / n,
    best_first: best / n,
  }
}

fn print(label: &str, q: Quality) {
  println!(
    "{label}: relevant among the first 5 {:.3}, MRR {:.3}, best first {:.3}",
    q.at5, q.mrr, q.best_first
  );
}

/// The words-only numbers on the fixture.
pub(super) fn words_only() -> Quality {
  let temp = tempfile::tempdir().unwrap();
  let m = load(&temp.path().join("memory"), temp.path());
  measure(&m, std::env::var_os("CHOOK_TEST_VERBOSE").is_some())
}

#[test]
fn recall_quality_words_only() {
  let q = words_only();
  print("words only", q);
  // Before stems, compounds and the re-ranking by coverage: 0.707,
  // 0.744 and 0.597.
  assert!(q.at5 >= 0.73, "{q:?}");
  assert!(q.mrr >= 0.80, "{q:?}");
  assert!(q.best_first >= 0.69, "{q:?}");
}

#[test]
#[ignore = "needs the local model: set CHOOK_TEST_MODEL_DIR"]
fn recall_quality_with_meaning() {
  let Some(models) = std::env::var_os("CHOOK_TEST_MODEL_DIR") else {
    panic!("set CHOOK_TEST_MODEL_DIR to a memory folder with models/");
  };
  let temp = tempfile::tempdir().unwrap();
  let dir = temp.path().join("memory");
  let mut m = load(&dir, temp.path());
  let local =
    embed::LocalEmbedder::new(Path::new(&models), embed::LOCAL_MODEL, false);
  local.load_now().unwrap();
  let e: Arc<dyn Embedder> = Arc::new(local);
  m.set_embedder(Some(Arc::clone(&e)));
  loop {
    let todo = m.vector_todo(256).unwrap();
    if todo.is_empty() {
      break;
    }
    let texts: Vec<String> = todo.iter().map(|t| t.text.clone()).collect();
    let vectors = e.passages(&texts).unwrap();
    let items: Vec<_> = todo
      .iter()
      .zip(vectors)
      .map(|(t, v)| (t.id, t.hash, v))
      .collect();
    m.store_vectors(&*e, &items).unwrap();
  }
  let verbose = std::env::var_os("CHOOK_TEST_VERBOSE").is_some();
  let q = measure(&m, verbose);
  print("words and meaning", q);
  // Before: 0.831, 0.895 and 0.742.
  assert!(q.at5 >= 0.82, "{q:?}");
  assert!(q.mrr >= 0.89, "{q:?}");
  assert!(q.best_first >= 0.73, "{q:?}");
}
