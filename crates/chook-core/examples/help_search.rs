//! Prints the help's best sections for questions given as arguments,
//! for tuning the help's search: `cargo run --example help_search --
//! "how do I add a folder"`. `--quality` measures the questions of
//! `chook_core::help::quality` instead: where the answering section is
//! and how many are among the first three. With `CHOOK_HELP_MEMORY`
//! naming a memory folder that holds the local model, meaning takes part
//! too.

use chook_core::help::quality;
use chook_core::memory::embed::{Embedder, LOCAL_MODEL, LocalEmbedder};

fn main() {
  let built = std::time::Instant::now();
  let help = chook_core::help::help();
  eprintln!("index built in {:?}", built.elapsed());
  let embedder = std::env::var_os("CHOOK_HELP_MEMORY").map(|dir| {
    let e = LocalEmbedder::new(std::path::Path::new(&dir), LOCAL_MODEL, false);
    e.load_now().expect("load the model");
    e
  });
  let started = std::time::Instant::now();
  if let Some(e) = &embedder {
    help.embed(e);
    eprintln!("vectors: {:?}", started.elapsed());
  }
  eprintln!("{} sections", help.sections().len());
  let t = std::time::Instant::now();
  for (q, _) in quality::CASES {
    help.search(q, None, 4, None);
  }
  eprintln!(
    "a query by words: {:?}",
    t.elapsed() / quality::CASES.len() as u32
  );
  let e = embedder.as_ref().map(|e| e as &dyn Embedder);
  let args: Vec<String> = std::env::args().skip(1).collect();
  if args.first().is_some_and(|a| a == "--quality") {
    let mut hits = 0;
    let mut more = 0;
    let all = quality::CASES.iter().chain(quality::MORE_CASES);
    for (i, (q, answers)) in all.enumerate() {
      if i == quality::CASES.len() {
        println!("in the first three: {hits} of {}", quality::CASES.len());
        more = hits;
        hits = 0;
      }
      let found: Vec<String> = help
        .search(q, None, 10, e)
        .iter()
        .map(|f| f.section.reference())
        .collect();
      let rank = quality::rank(&found, answers);
      if rank.is_some_and(|r| r <= 3) {
        hits += 1;
      }
      println!(
        "{:>4}  {q}  [top: {}]",
        rank.map_or("-".to_string(), |r| r.to_string()),
        found.first().map(String::as_str).unwrap_or("")
      );
    }
    println!(
      "more questions, in the first three: {hits} of {}; all: {} of {}",
      quality::MORE_CASES.len(),
      hits + more,
      quality::CASES.len() + quality::MORE_CASES.len()
    );
    return;
  }
  for q in args {
    let t = std::time::Instant::now();
    let found = help.search(&q, None, 10, e);
    println!("== {q} ({:?})", t.elapsed());
    for f in found {
      println!(
        "  {:.3} {} {} | {}",
        f.score,
        if f.meaning { "M" } else { " " },
        f.section.reference(),
        f.section.title()
      );
    }
  }
}
