//! Measures the document store on a real document: indexing time, index
//! size, search latency, retrieval quality and tokens per question.
//!
//! ```text
//! cargo run --release -p chook-core --example documents_bench -- \
//!   FILE QUESTIONS.json [MEMORY_DIR]
//! ```
//!
//! `QUESTIONS.json` is a list of `{"q": "...", "pages": [12, 13]}` (for a
//! PDF) or `{"q": "...", "lines": [400, 460]}` (for a text: the answer
//! lies in that range of lines). `MEMORY_DIR` is a memory folder whose
//! `models/` holds the local model; without it search matches words
//! only. Everything is written to a temporary folder, which goes at the
//! end.

use std::sync::Arc;
use std::time::Instant;

use chook_core::attach::{Full, from_bytes, text_tokens};
use chook_core::documents::{Documents, tools};
use chook_core::memory::embed::{Embedder, LOCAL_MODEL, LocalEmbedder};

#[derive(serde::Deserialize)]
struct Question {
  q: String,
  #[serde(default)]
  pages: Vec<u32>,
  #[serde(default)]
  lines: Vec<u32>,
}

fn main() -> anyhow::Result<()> {
  let args: Vec<String> = std::env::args().skip(1).collect();
  let [file, questions, rest @ ..] = args.as_slice() else {
    anyhow::bail!("usage: documents_bench FILE QUESTIONS.json [MEMORY_DIR]");
  };
  let bytes = std::fs::read(file)?;
  let questions: Vec<Question> =
    serde_json::from_str(&std::fs::read_to_string(questions)?)?;
  // The index lives in chook's temporary folder until the run ends.
  let _scratch = chook_core::scratch::guard();
  let data = chook_core::scratch::dir("documents-bench")?;
  let docs = Documents::open(data.path(), None);
  let mode = if let Some(memory) = rest.first() {
    let e = Arc::new(LocalEmbedder::new(
      std::path::Path::new(memory),
      LOCAL_MODEL,
      false,
    ));
    let t = Instant::now();
    e.load_now()?;
    println!("model loaded in {} ms", t.elapsed().as_millis());
    docs.set_embedder(e as Arc<dyn Embedder>);
    "words and meaning"
  } else {
    "words only"
  };
  let name = std::path::Path::new(file)
    .file_name()
    .map(|n| n.to_string_lossy().into_owned())
    .unwrap_or_else(|| "file".into());
  let t = Instant::now();
  let a = from_bytes(&name, &bytes)?;
  let read_ms = t.elapsed().as_millis();
  let whole = match a.full.as_deref() {
    Some(Full::Text(t)) => text_tokens(t),
    Some(Full::Pages(p)) => p.iter().map(|s| text_tokens(s)).sum(),
    None => 0,
  };
  let pages = match a.full.as_deref() {
    Some(Full::Pages(p)) => p.len(),
    _ => 0,
  };
  let t = Instant::now();
  let indexed = docs.index("bench", &a, &|_, _, _| {})?;
  let index_ms = t.elapsed().as_millis();
  let listed = docs.list()?;
  let doc = &listed[0];
  let size = chook_core::documents::store::dir_bytes(&doc.dir);
  let outline = indexed.as_text();
  println!("file: {name}, {} bytes, {pages} pages", bytes.len());
  println!(
    "text extraction: {read_ms} ms ({:.1} ms/page)",
    read_ms as f64 / pages.max(1) as f64
  );
  println!(
    "indexing ({mode}): {index_ms} ms ({:.2} ms/page), {} passages, {} \
     headings",
    index_ms as f64 / pages.max(1) as f64,
    doc.doc.chunks,
    doc.doc.headings.len()
  );
  println!(
    "index on disk: {} bytes ({:.0} bytes/page); text {} bytes",
    size,
    size as f64 / pages.max(1) as f64,
    whole * 4
  );
  println!(
    "whole text: ~{whole} tokens; outline: ~{} tokens",
    text_tokens(&outline)
  );
  let mut hit1 = 0;
  let mut hit5 = 0;
  let mut rr = 0.0;
  let mut lat = Vec::new();
  let mut tokens_search = Vec::new();
  let mut tokens_read = Vec::new();
  for (i, q) in questions.iter().enumerate() {
    let t = Instant::now();
    let found = docs.search(&q.q, None, 5)?;
    lat.push(t.elapsed().as_secs_f64() * 1000.0);
    let text = tools::search_text(&q.q, &found);
    tokens_search.push(text_tokens(&text) + text_tokens(&outline));
    let right = |h: &chook_core::documents::search::Hit| -> bool {
      if !q.pages.is_empty() {
        let (a, b) = h.passage.pages.unwrap_or((0, 0));
        q.pages.iter().any(|p| a <= *p && *p <= b)
      } else if q.lines.len() == 2 {
        let (a, b) = h.passage.lines.unwrap_or((0, 0));
        a <= q.lines[1] && b >= q.lines[0]
      } else {
        false
      }
    };
    let rank = found.hits.iter().position(right);
    if rank == Some(0) {
      hit1 += 1;
    }
    if let Some(r) = rank {
      hit5 += 1;
      rr += 1.0 / (r as f64 + 1.0);
    }
    let read = found
      .hits
      .first()
      .map(|h| {
        tools::call(
          &docs,
          tools::READ,
          &format!(
            r#"{{"document": "{}", "chunk": {}, "around": 1}}"#,
            h.doc.id,
            h.passage.n()
          ),
        )
      })
      .unwrap_or_default();
    tokens_read.push(tokens_search[i] + text_tokens(&read));
    let at: Vec<String> = found
      .hits
      .iter()
      .map(|h| {
        let mark = if h.meaning && h.words.is_empty() {
          "m"
        } else if h.meaning {
          "b"
        } else {
          "w"
        };
        format!(
          "{}{mark}",
          chook_core::documents::search::position(&h.passage)
        )
      })
      .collect();
    println!(
      "{:>2} {} {:<60} want {:?}{:?} got {}",
      i + 1,
      match rank {
        Some(0) => "1 ",
        Some(_) => "5 ",
        None => "- ",
      },
      q.q.chars().take(60).collect::<String>(),
      q.pages,
      q.lines,
      at.join(", ")
    );
  }
  let n = questions.len().max(1) as f64;
  lat.sort_by(f64::total_cmp);
  let median = lat.get(lat.len() / 2).copied().unwrap_or(0.0);
  let max = lat.last().copied().unwrap_or(0.0);
  let avg = |v: &[u64]| v.iter().sum::<u64>() as f64 / v.len().max(1) as f64;
  println!(
    "recall@1 {:.0}%  recall@5 {:.0}%  MRR {:.2}  ({} questions)",
    100.0 * hit1 as f64 / n,
    100.0 * hit5 as f64 / n,
    rr / n,
    questions.len()
  );
  println!("search latency: median {median:.1} ms, max {max:.1} ms");
  println!(
    "tokens per question: outline + search {:.0}, + reading the best \
     passage with neighbours {:.0}; whole text {whole} ({:.1}% / {:.1}%)",
    avg(&tokens_search),
    avg(&tokens_read),
    100.0 * avg(&tokens_search) / whole.max(1) as f64,
    100.0 * avg(&tokens_read) / whole.max(1) as f64
  );
  Ok(())
}
