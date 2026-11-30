use super::search::{self, MeaningCut, Tuning};
use super::sweep;

#[test]
fn without_vectors_the_words_decide() {
  let text = vec![(3, 9.0), (1, 4.0)];
  let fused = search::fuse(text, Vec::new(), &search::CONVERSATIONS, 0.0, 10);
  let ids: Vec<u64> = fused.iter().map(|r| r.id).collect();
  assert_eq!(ids, [3, 1]);
  assert!(fused.iter().all(|r| r.similarity.is_none() && !r.close));
  assert_eq!(fused[0].score, 9.0);
}

#[test]
fn the_meaning_weight_decides_between_words_and_meaning() {
  // Passage 1 matches the words best, passage 2 the meaning.
  let text = vec![(1, 10.0), (2, 1.0)];
  let vector = vec![(2, 0.9), (1, 0.1)];
  let order = |meaning: f32| -> Vec<u64> {
    let t = Tuning {
      meaning,
      cut: MeaningCut::All { close: 0.5 },
    };
    search::fuse(text.clone(), vector.clone(), &t, 0.0, 10)
      .iter()
      .map(|r| r.id)
      .collect()
  };
  assert_eq!(order(0.3), [1, 2]);
  assert_eq!(order(0.7), [2, 1]);
  let fused = search::fuse(
    text.clone(),
    vector.clone(),
    &search::CONVERSATIONS,
    0.0,
    10,
  );
  assert_eq!(fused[1].similarity, Some(0.9));
  assert!(fused[1].close && !fused[0].close);
}

#[test]
fn only_passages_that_stand_out_take_part_for_documents() {
  // Twenty passages about as similar, one far above them.
  let mut vector: Vec<(u64, f64)> =
    (0..20).map(|i| (i, 0.30 + i as f64 * 0.001)).collect();
  vector.push((99, 0.8));
  let fused = search::fuse(Vec::new(), vector, &search::DOCUMENTS, 0.25, 10);
  assert_eq!(fused.len(), 1);
  assert_eq!(fused[0].id, 99);
  assert!(fused[0].close);
  // Below the model's floor nothing counts.
  let vector = vec![(1, 0.2), (2, 0.1), (3, 0.1), (4, 0.1), (5, 0.1)];
  assert!(
    search::fuse(Vec::new(), vector, &search::DOCUMENTS, 0.25, 10).is_empty()
  );
}

#[test]
fn hits_explain_themselves() {
  let w = vec!["oil".to_string(), "km".to_string()];
  assert_eq!(search::explain(&w, false), ["words: oil, km"]);
  assert_eq!(
    search::explain(&[], true),
    ["similar in meaning".to_string()]
  );
  assert!(search::explain(&[], false).is_empty());
}

#[test]
fn plain_words_match_longer_forms_and_stemmed_ones_endings() {
  use super::words::{plain, stemmed};
  let terms = plain::words("failed accounts lock");
  assert_eq!(
    plain::matched(&terms, "Account locked after failed logons"),
    ["failed", "lock"]
  );
  let q = stemmed::words("How many shards are there?");
  assert_eq!(q, ["shard"]);
  assert_eq!(stemmed::matched(&q, "SHARD_COUNT = 96"), ["shard"]);
  let weights = stemmed::weights(&q, 10, &|_| 0);
  assert_eq!(weights, [0.0]);
}

#[test]
fn archives_of_conversations_that_are_gone_are_swept() {
  let tmp = tempfile::tempdir().unwrap();
  let dir = tmp.path().join("conversations");
  std::fs::create_dir_all(&dir).unwrap();
  std::fs::write(dir.join("kept.json"), "{}").unwrap();
  for id in ["kept", "gone", "open"] {
    let db = muninn::Database::open(
      dir.join(format!("{id}.archive")),
      muninn::Options::default(),
    )
    .unwrap();
    drop(db);
  }
  // One another process (here: this one) has open stays.
  let busy = muninn::Database::open(
    dir.join("open.archive"),
    muninn::Options::default(),
  )
  .unwrap();
  assert_eq!(sweep::archives(tmp.path(), &|_| false), 1);
  assert!(dir.join("kept.archive").exists());
  assert!(!dir.join("gone.archive").exists());
  assert!(dir.join("open.archive").exists());
  drop(busy);
  // `keep` keeps one that is not saved yet.
  assert_eq!(sweep::archives(tmp.path(), &|id| id == "open"), 0);
  assert_eq!(sweep::archives(tmp.path(), &|_| false), 1);
  assert!(!dir.join("open.archive").exists());
}
