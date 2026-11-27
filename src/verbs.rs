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
  let n = RandomState::new().hash_one(std::time::SystemTime::now());
  VERBS[(n % VERBS.len() as u64) as usize]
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
