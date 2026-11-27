//! Words for the spinner while chook waits for a model. A chook is a
//! chicken, hence the poultry.

use std::collections::hash_map::RandomState;
use std::hash::BuildHasher;

pub const VERBS: &[&str] = &[
  "Clucking",
  "Pecking",
  "Brooding",
  "Roosting",
  "Scratching",
  "Hatching",
  "Preening",
  "Strutting",
  "Foraging",
  "Nesting",
  "Fluffing",
  "Flapping",
  "Bawking",
  "Crowing",
  "Incubating",
  "Henpecking",
  "Dust-bathing",
  "Free-ranging",
  "Scrambling",
  "Poaching",
  "Coddling",
  "Whisking",
  "Feathering",
  "Winging it",
  "Noodling",
  "Percolating",
  "Marinating",
  "Simmering",
  "Ruminating",
  "Cogitating",
  "Dillydallying",
  "Faffing",
  "Tinkering",
  "Rummaging",
  "Kerfuffling",
  "Bamboozling",
  "Hornswoggling",
  "Discombobulating",
  "Lollygagging",
  "Galumphing",
  "Wibbling",
  "Bumbling",
  "Puttering",
  "Schlepping",
  "Canoodling",
  "Gallivanting",
  "Moseying",
  "Boondoggling",
  "Finagling",
  "Waffling",
  "Zhuzhing",
  "Wrangling",
  "Conjuring",
  "Brewing",
  "Concocting",
  "Fermenting",
  "Doodling",
  "Mulling",
  "Befuddling",
  "Shenaniganing",
];

/// A verb chosen at random (std's per-process random hash seed is enough;
/// no need for a random-number crate).
pub fn random() -> &'static str {
  VERBS[pick(VERBS.len())]
}

/// A random index below `n`. With `CHOOK_SEED` set (for demos and
/// recordings), the same sequence of picks every run.
pub fn pick(n: usize) -> usize {
  use std::sync::atomic::{AtomicU64, Ordering};
  static CALLS: AtomicU64 = AtomicU64::new(0);
  let seed = std::env::var("CHOOK_SEED")
    .ok()
    .and_then(|s| s.trim().parse::<u64>().ok());
  match seed {
    Some(seed) => seeded(seed, CALLS.fetch_add(1, Ordering::Relaxed), n),
    None => {
      let x = RandomState::new().hash_one(std::time::SystemTime::now());
      (x % n.max(1) as u64) as usize
    }
  }
}

/// The `call`-th pick below `n` of a run with `CHOOK_SEED=seed`.
pub fn seeded(seed: u64, call: u64, n: usize) -> usize {
  // splitmix64: a fixed, well-spread sequence from the seed.
  let mut z =
    seed.wrapping_add(call.wrapping_add(1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
  z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
  z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
  z ^= z >> 31;
  (z % n.max(1) as u64) as usize
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn sixty_unique_verbs() {
    let mut v: Vec<&str> = VERBS.to_vec();
    v.sort_unstable();
    v.dedup();
    assert_eq!(v.len(), 60);
  }

  #[test]
  fn random_picks_vary() {
    let picks: std::collections::HashSet<&str> =
      (0..200).map(|_| random()).collect();
    assert!(picks.len() > 20, "only {} distinct picks", picks.len());
  }
}
