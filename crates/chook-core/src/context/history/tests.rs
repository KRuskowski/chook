use std::path::Path;
use std::sync::Arc;

use serde_json::json;

use super::*;
use crate::client::ToolCall;
use crate::store::{Entry, Store};

const MODEL: &str = "claude-opus-5-5";

fn project(name: &str) -> ProjectRef {
  ProjectRef::at(Path::new("/nowhere"))
    .with_remote(&format!("https://example.org/me/{name}.git"))
}

/// A planted detail: where it is said (`u` the question, `t` a line of a
/// tool output, `a` the answer), the sentence, and a question about it.
type Fact = (char, &'static str, &'static str);

/// Five earlier conversations, each about one thing, with four details
/// each.
const PAST: &[(&str, [Fact; 4])] = &[
  (
    "Set up the staging database",
    [
      (
        'u',
        "The staging database listens on port 6543.",
        "Which port does the staging database listen on?",
      ),
      ('t', "DB_POOL_SIZE = 48", "How large is the database pool?"),
      (
        'a',
        "We chose pgbouncer in transaction mode.",
        "Which connection pooler did we choose?",
      ),
      (
        'u',
        "The read replica is in Frankfurt.",
        "Where is the read replica?",
      ),
    ],
  ),
  (
    "Fix the flaky upload test",
    [
      (
        'a',
        "The upload limit is 75 MB.",
        "What is the upload limit?",
      ),
      (
        't',
        "UPLOAD_RETRY_DELAY_MS = 1800",
        "How long is the delay between upload retries?",
      ),
      (
        'a',
        "The flake came from a shared temp folder.",
        "What caused the flaky upload test?",
      ),
      (
        'u',
        "Uploads go to the bucket media-eu-7.",
        "Which bucket do uploads go to?",
      ),
    ],
  ),
  (
    "Release checklist",
    [
      (
        'u',
        "Releases are tagged from the branch release/2.x.",
        "From which branch are releases tagged?",
      ),
      (
        't',
        "SIGNING_KEY_ID = 0x5C3A",
        "What is the signing key id?",
      ),
      (
        'u',
        "The changelog is written in plain language for customers.",
        "How should the changelog be written?",
      ),
      (
        'a',
        "We publish on Thursdays.",
        "On which day do we publish?",
      ),
    ],
  ),
  (
    "Refactor the billing export",
    [
      (
        'a',
        "Invoices are exported as CSV with semicolons.",
        "In which format are invoices exported?",
      ),
      (
        't',
        "EXPORT_BATCH = 1250",
        "How many rows does one export batch have?",
      ),
      (
        'u',
        "VAT is rounded per line, not per invoice.",
        "How is VAT rounded?",
      ),
      (
        'u',
        "The export runs at 03:15.",
        "When does the export run?",
      ),
    ],
  ),
  (
    "Speed up the search page",
    [
      (
        'a',
        "The slow query was missing an index on orders.created_at.",
        "Why was the search query slow?",
      ),
      (
        't',
        "CACHE_TTL_SECONDS = 420",
        "How long are search results cached?",
      ),
      (
        'a',
        "We use Redis for the result cache.",
        "What do we use for the result cache?",
      ),
      (
        'u',
        "The page must load in under 300 ms.",
        "How fast must the search page load?",
      ),
    ],
  ),
];

/// Questions about nothing in the history.
const UNRELATED: &[&str] = &[
  "How do I bake sourdough bread?",
  "What does a quokka eat?",
  "Who wrote the Odyssey?",
  "Explain how tides work.",
  "Recommend a good hiking boot.",
];

fn call(id: &str, path: &str) -> ToolCall {
  ToolCall {
    id: id.into(),
    name: "read_file".into(),
    arguments: json!({ "path": path }).to_string(),
  }
}

/// Conversation `c` of [`PAST`] with `turns` questions, each reading a
/// file of code; returns it with the message number of each detail.
fn past(c: usize, turns: usize) -> (Conversation, Vec<usize>) {
  let (title, facts) = &PAST[c];
  let mut seed = 0x1157 + c as u64;
  let mut next = |n: u64| {
    seed = seed
      .wrapping_mul(6364136223846793005)
      .wrapping_add(1442695040888963407);
    (seed >> 33) % n
  };
  let words = [
    "parser", "cache", "worker", "frame", "queue", "config", "router", "token",
    "buffer", "schema", "index", "client", "batch", "stream",
  ];
  let mut conv = Conversation::new("mock", MODEL, None);
  conv.title = Some(title.to_string());
  conv.created = chrono::DateTime::parse_from_rfc3339(&format!(
    "2026-11-{:02}T10:00:00Z",
    10 + c
  ))
  .unwrap()
  .with_timezone(&Local);
  conv.updated = conv.created;
  conv.id = Some(format!("2026-11-{:02}_10-00-00", 10 + c));
  let mut at = vec![0; facts.len()];
  for t in 0..turns {
    let fact = (t % 3 == 1 && t / 3 < facts.len()).then_some(t / 3);
    let a = words[next(words.len() as u64) as usize];
    let b = words[next(words.len() as u64) as usize];
    let file = format!("src/{a}/{b}_{t}.rs");
    let mut question = format!("Look at {file} and check the {b} handling.");
    if let Some(i) = fact.filter(|&i| facts[i].0 == 'u') {
      question = format!("{} {question}", facts[i].1);
      at[i] = conv.messages.len() + 1;
    }
    conv.messages.push(Entry::user(question));
    let id = format!("call{t}");
    conv
      .messages
      .push(Entry::tool_calls("", MODEL, vec![call(&id, &file)]));
    let lines = 40 + next(200) as usize;
    let plant = next(lines as u64) as usize;
    let mut output = String::new();
    for l in 0..lines {
      if l == plant
        && let Some(i) = fact.filter(|&i| facts[i].0 == 't')
      {
        output.push_str(facts[i].1);
        output.push('\n');
        at[i] = conv.messages.len() + 1;
      }
      output.push_str(&format!(
        "    let {a}_{l} = {b}::step({l}, {}); // {b} {a}\n",
        next(1000)
      ));
    }
    conv.messages.push(Entry::tool_result(&id, output));
    let mut answer =
      format!("{file} handles the {b} correctly; the {a} path is covered.");
    if let Some(i) = fact.filter(|&i| facts[i].0 == 'a') {
      answer.push(' ');
      answer.push_str(facts[i].1);
      at[i] = conv.messages.len() + 1;
    }
    conv.messages.push(Entry::assistant(answer, MODEL, false));
  }
  (conv, at)
}

/// A data folder with the [`PAST`] conversations saved and put into the
/// history of project `a` as they end; returns it with their ids and the
/// message number of each detail.
fn data_with_past(
  embedder: Option<Arc<dyn Embedder>>,
  turns: usize,
) -> (tempfile::TempDir, History, Vec<(String, Vec<usize>)>) {
  let data = tempfile::tempdir().unwrap();
  let h = History::new(
    data.path(),
    &project("a"),
    Mode::Project,
    Turns::All,
    embedder,
  )
  .unwrap();
  let mut planted = Vec::new();
  for c in 0..PAST.len() {
    let (conv, at) = past(c, turns);
    save(data.path(), &conv);
    assert!(h.index_ended(&conv).unwrap() > 0);
    planted.push((conv.id.clone().unwrap(), at));
  }
  (data, h, planted)
}

/// Saves `conv` under its own id (and date).
fn save(data: &Path, conv: &Conversation) {
  let dir = data.join("conversations");
  std::fs::create_dir_all(&dir).unwrap();
  std::fs::write(
    dir.join(format!("{}.json", conv.id.as_ref().unwrap())),
    serde_json::to_string(conv).unwrap(),
  )
  .unwrap();
}

/// For each planted detail, the rank of its conversation and of its
/// message among the first `k` hits of its question.
fn ranks(
  h: &History,
  planted: &[(String, Vec<usize>)],
  k: usize,
  except: Option<&str>,
) -> Vec<(Option<usize>, Option<usize>)> {
  let mut out = Vec::new();
  for (c, (_, facts)) in PAST.iter().enumerate() {
    for (i, fact) in facts.iter().enumerate() {
      let found = h.search(fact.2, k, except).unwrap();
      let id = &planted[c].0;
      let conversation = found.iter().position(|f| &f.conversation == id);
      let message = found.iter().position(|f| {
        &f.conversation == id && f.passage.message == planted[c].1[i]
      });
      out.push((conversation, message));
    }
  }
  out
}

#[test]
fn earlier_conversations_are_found_with_their_title_date_and_message() {
  let (_data, h, planted) = data_with_past(None, 12);
  let found = ranks(&h, &planted, 5, None);
  // By words alone (docs/context.md): the right conversation always,
  // the right message for 18 of 20.
  let conversations = found.iter().filter(|(c, _)| c.is_some()).count();
  let messages = found.iter().filter(|(_, m)| m.is_some()).count();
  assert_eq!(conversations, 20, "{found:?}");
  assert!(messages >= 18, "{found:?}");
  let hits = h
    .search("Which port does the staging database listen on?", 3, None)
    .unwrap();
  let top = &hits[0];
  assert_eq!(top.title, "Set up the staging database");
  assert_eq!(top.conversation, "2026-11-10_10-00-00");
  assert_eq!(top.passage.message, planted[0].1[0]);
  assert!(top.passage.text.contains("6543"));
  assert!(
    top.heading().starts_with(
      "\"Set up the staging database\" (2026-11-10, 2026-11-10_10-00-00) #"
    ),
    "{}",
    top.heading()
  );
  // The current conversation is left out: it has its own archive.
  let hits = h
    .search(
      "Which port does the staging database listen on?",
      3,
      Some("2026-11-10_10-00-00"),
    )
    .unwrap();
  assert!(hits.iter().all(|x| x.conversation != "2026-11-10_10-00-00"));
  assert_eq!(h.conversations().len(), 5);
}

#[test]
fn a_project_sees_its_own_history_and_all_sees_every_project() {
  let (data, a, _) = data_with_past(None, 12);
  let b =
    History::new(data.path(), &project("b"), Mode::Project, Turns::All, None)
      .unwrap();
  assert!(
    b.search("staging database port", 5, None)
      .unwrap()
      .is_empty()
  );
  assert!(!b.knows("2026-11-10_10-00-00"));
  assert!(b.load("2026-11-10_10-00-00").is_err());
  let all =
    History::new(data.path(), &project("b"), Mode::All, Turns::All, None)
      .unwrap();
  let hits = all.search("staging database port", 5, None).unwrap();
  assert_eq!(hits[0].project, "a");
  assert!(all.load("2026-11-10_10-00-00").is_ok());
  assert!(a.knows("2026-11-10_10-00-00"));
  // Off: no history at all.
  assert!(
    History::new(data.path(), &project("a"), Mode::Off, Turns::All, None)
      .is_none()
  );
}

#[test]
fn a_changed_conversation_is_indexed_again_message_by_message() {
  let (data, h, planted) = data_with_past(None, 12);
  let (mut conv, _) = past(0, 12);
  // Nothing changed: nothing written.
  assert_eq!(h.index_ended(&conv).unwrap(), 0);
  // The first answer taken back and asked again, the last turn gone.
  let n = planted[0].1[2];
  conv.messages[n - 1].content = "We chose odyssey in session mode.".into();
  conv.messages.truncate(conv.messages.len() - 4);
  conv.updated = Local::now();
  save(data.path(), &conv);
  assert!(h.index_ended(&conv).unwrap() > 0);
  let hits = h.search("pgbouncer transaction mode", 5, None).unwrap();
  assert!(hits.iter().all(|x| !x.passage.text.contains("pgbouncer")));
  let hits = h.search("odyssey session mode", 5, None).unwrap();
  assert_eq!(hits[0].passage.message, n);
  let last = conv.messages.len();
  let o = open(&h.own_dir(), false).unwrap().unwrap();
  let max = o
    .store
    .scan(Some(&Filter::eq("c", "2026-11-10_10-00-00")))
    .unwrap()
    .iter()
    .map(|d| d.payload["n"].as_u64().unwrap() as usize)
    .max()
    .unwrap();
  assert_eq!(max, last);
}

#[test]
fn deleted_conversations_leave_the_history() {
  let (data, h, _) = data_with_past(None, 12);
  assert!(remove_conversation(data.path(), "2026-11-10_10-00-00").unwrap());
  assert!(!remove_conversation(data.path(), "2026-11-10_10-00-00").unwrap());
  assert_eq!(h.conversations().len(), 4);
  assert!(h.search("staging database", 5, None).unwrap().is_empty());
  // A conversation whose file is gone is swept, unless kept.
  std::fs::remove_file(
    data.path().join("conversations/2026-11-11_10-00-00.json"),
  )
  .unwrap();
  std::fs::remove_file(
    data.path().join("conversations/2026-11-12_10-00-00.json"),
  )
  .unwrap();
  assert_eq!(sweep(data.path(), &|id| id == "2026-11-12_10-00-00"), 1);
  assert_eq!(h.conversations().len(), 3);
  assert!(h.search("flaky upload test", 5, None).unwrap().is_empty());
  assert!(!h.search("release branch", 5, None).unwrap().is_empty());
}

#[test]
fn deleting_a_saved_conversation_takes_everything_with_it() {
  let (data, h, _) = data_with_past(None, 12);
  let store = Store::new(data.path());
  let id = "2026-11-13_10-00-00";
  // An archive and a document set of its own.
  let archive_dir = archive::dir_for(data.path(), id);
  {
    let conv = store.load(id).unwrap();
    let a = archive::Archive::open(&archive_dir, None).unwrap();
    a.index(&conv, &[0, 1, 2]).unwrap();
  }
  let docs = data.path().join("documents/conversations").join(id);
  std::fs::create_dir_all(&docs).unwrap();
  std::fs::write(docs.join("set.json"), "{}").unwrap();
  // Checkpoints, and a task list in its file.
  let checkpoints = crate::checkpoints::Recorder::dir_for(
    &data.path().join("conversations"),
    id,
  );
  std::fs::create_dir_all(checkpoints.join("blobs")).unwrap();
  std::fs::write(checkpoints.join("blobs/x"), "old content").unwrap();
  {
    let mut conv = store.load(id).unwrap();
    conv.tasks = vec![chook_protocol::TaskItem {
      id: "1".into(),
      title: "Round VAT per invoice".into(),
      state: chook_protocol::TaskState::InProgress,
      helper: None,
      note: None,
    }];
    store.save(&mut conv).unwrap();
  }
  let d = store.delete(id).unwrap();
  assert_eq!(d.title, "Refactor the billing export");
  assert!(d.archive && d.documents && d.history && d.checkpoints);
  assert!(!archive_dir.exists() && !docs.exists());
  assert!(!checkpoints.exists());
  assert!(store.load(id).is_err());
  // Nothing of it is left in the conversations folder (its task list
  // was in its file).
  let left: Vec<String> = std::fs::read_dir(data.path().join("conversations"))
    .unwrap()
    .flatten()
    .map(|e| e.file_name().to_string_lossy().into_owned())
    .filter(|n| n.starts_with(id))
    .collect();
  assert!(left.is_empty(), "{left:?}");
  let last = std::fs::read_to_string(data.path().join("last.json"));
  assert!(
    last.is_err() || !last.unwrap().contains("Round VAT"),
    "last.json keeps the list"
  );
  assert!(
    h.search("VAT rounded per line", 5, None)
      .unwrap()
      .is_empty()
  );
  assert!(store.delete(id).is_err());
  assert!(store.delete("../x").is_err());
  // Not while another session has it open.
  let other = "2026-11-14_10-00-00";
  let conv = store.load(other).unwrap();
  let open =
    archive::Archive::open(&archive::dir_for(data.path(), other), None)
      .unwrap();
  open.index(&conv, &[0]).unwrap();
  let e = store.delete(other).unwrap_err();
  assert!(e.to_string().contains("open in another chook"), "{e}");
}

#[test]
fn only_what_was_archived_goes_in_when_asked() {
  let data = tempfile::tempdir().unwrap();
  let h = History::new(
    data.path(),
    &project("a"),
    Mode::Project,
    Turns::Archived,
    None,
  )
  .unwrap();
  let (mut conv, at) = past(0, 12);
  save(data.path(), &conv);
  // Nothing archived yet: nothing goes in.
  assert_eq!(h.index_ended(&conv).unwrap(), 0);
  conv.compactions.push(crate::store::Compaction {
    upto: 20,
    at: conv.messages.len(),
    summary: Some("## Goals".into()),
    elided: Vec::new(),
    reason: crate::store::CompactReason::Auto,
    created: Local::now(),
    model: None,
    focus: None,
    tokens_before: 0,
    tokens_after: 0,
    archived: true,
    tasks: Vec::new(),
  });
  assert!(h.index_ended(&conv).unwrap() > 0);
  // The first detail (message 1) was summarized, the last (beyond 20)
  // was not.
  assert!(at[0] <= 20 && at[3] > 20, "{at:?}");
  let first = h.search(PAST[0].1[0].2, 5, None).unwrap();
  assert_eq!(first[0].passage.message, at[0]);
  let last = h.search("read replica Frankfurt", 5, None).unwrap();
  assert!(last.iter().all(|x| x.passage.message != at[3]));
}

/// Vectors of hashed words: texts that share words are close.
struct HashedWords(std::sync::atomic::AtomicBool);

impl Embedder for HashedWords {
  fn model(&self) -> Option<VectorModel> {
    Some(VectorModel {
      key: "test:hashed".into(),
      dims: 64,
    })
  }
  fn ready(&self) -> bool {
    self.0.load(std::sync::atomic::Ordering::SeqCst)
  }
  fn query(&self, text: &str) -> crate::memory::embed::QueryVector {
    crate::memory::embed::QueryVector {
      vector: self.ready().then(|| hashed(text)),
      note: None,
    }
  }
  fn passages(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
    Ok(texts.iter().map(|t| hashed(t)).collect())
  }
}

fn hashed(text: &str) -> Vec<f32> {
  let mut v = vec![0f32; 64];
  for w in text.split(|c: char| !c.is_alphanumeric()) {
    if w.len() >= 3 {
      v[crate::memory::store::text_hash(&w.to_lowercase()) as usize % 64] +=
        1.0;
    }
  }
  let n = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-6);
  v.iter().map(|x| x / n).collect()
}

#[test]
fn passages_get_their_vectors_when_the_model_comes() {
  let model = Arc::new(HashedWords(false.into()));
  let (_data, h, _) = data_with_past(Some(model.clone()), 12);
  assert!(!h.meaning());
  assert_eq!(h.fill_vectors().unwrap(), 0);
  let found = h.search("pgbouncer", 3, None).unwrap();
  assert!(found[0].passage.similarity.is_none());
  model.0.store(true, std::sync::atomic::Ordering::SeqCst);
  let n = h.fill_vectors().unwrap();
  assert!(n > 20, "{n}");
  assert_eq!(h.fill_vectors().unwrap(), 0, "once");
  assert!(h.meaning());
  let found = h.search("pgbouncer transaction mode", 5, None).unwrap();
  assert!(found.iter().any(|f| f.passage.similarity.is_some()));
}

#[test]
fn the_model_reads_and_searches_earlier_conversations() {
  use super::super::tools;
  let (_data, h, planted) = data_with_past(None, 12);
  let mut now = Conversation::new("mock", MODEL, None);
  now.id = Some("2026-11-30_09-00-00".into());
  now
    .messages
    .push(Entry::user("where was the replica again?"));
  let done = tools::run(
    tools::HISTORY,
    r#"{"query": "read replica"}"#,
    &now,
    None,
    Some(&h),
  );
  assert!(!done.failed, "{}", done.result);
  assert!(
    done
      .result
      .starts_with("\"Set up the staging database\" (2026-11-10"),
    "{}",
    done.result
  );
  // `5 passages from 2 conversations`: others share the word `read`
  // (the calls of read_file).
  assert!(done.detail.contains(" from "), "{}", done.detail);
  assert!(done.detail.contains(" conversation"), "{}", done.detail);
  let n = planted[0].1[3];
  let done = tools::run(
    tools::READ,
    &format!(r#"{{"n": {n}, "conversation": "2026-11-10_10-00-00"}}"#),
    &now,
    None,
    Some(&h),
  );
  assert!(!done.failed, "{}", done.result);
  assert!(done.result.contains("Frankfurt"), "{}", done.result);
  assert!(done.result.starts_with("Conversation \"Set up the staging"));
  // Without the history: an error that says why.
  let done =
    tools::run(tools::HISTORY, r#"{"query": "replica"}"#, &now, None, None);
  assert!(done.failed && done.result.contains("history is off"));
  // A conversation the history does not know.
  let done = tools::run(
    tools::READ,
    r#"{"n": 1, "conversation": "2026-01-01_00-00-00"}"#,
    &now,
    None,
    Some(&h),
  );
  assert!(done.failed, "{}", done.result);
  // The definitions: read_turn takes a conversation, search_history is
  // there; search_conversation only once compacted.
  let defs = tools::history_definitions(false);
  let names: Vec<&str> = defs
    .iter()
    .map(|d| d["function"]["name"].as_str().unwrap())
    .collect();
  assert_eq!(names, [tools::READ, tools::HISTORY]);
  assert!(
    defs[0]["function"]["parameters"]["properties"]["conversation"].is_object()
  );
  assert_eq!(tools::history_definitions(true).len(), 3);
}

#[test]
fn automatic_recall_brings_what_fits_from_earlier_conversations() {
  use super::super::tools;
  let (_data, h, planted) = data_with_past(None, 12);
  let mut now = Conversation::new("mock", MODEL, None);
  now.id = Some("2026-11-30_09-00-00".into());
  let r =
    tools::recall_history("Which bucket do uploads go to?", &now, &h, 3, 1_200)
      .unwrap();
  let want = format!("2026-11-11_10-00-00#{}", planted[1].1[3]);
  assert!(r.history.contains(&want), "{:?}", r.history);
  assert!(
    r.text.starts_with("[From earlier conversations"),
    "{}",
    r.text
  );
  assert!(r.messages.is_empty());
  for q in UNRELATED {
    assert!(
      tools::recall_history(q, &now, &h, 3, 1_200).is_none(),
      "{q}"
    );
  }
  // Not again once the request carries it.
  now
    .messages
    .push(Entry::user("Which bucket do uploads go to?"));
  now.messages.last_mut().unwrap().recalled = Some(r);
  let again =
    tools::recall_history("Which bucket do uploads go to?", &now, &h, 3, 1_200);
  assert!(again.is_none_or(|r| !r.history.contains(&want)));
}

/// The history experiment of docs/context.md: the five conversations of
/// [`PAST`] (30 turns each) in the history, then for each of the 20
/// details a question in a new conversation: is the right conversation,
/// and the right message, among the first five hits, and does automatic
/// recall bring it; and how many of the unrelated questions recall
/// something. With CHOOK_TEST_MEMORY_DIR (a memory folder with the local
/// model in `models/`) by meaning too. Run with `cargo test -p
/// chook-core --lib measure_history -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement; prints numbers"]
fn measure_history() {
  let mut runs: Vec<(&str, Option<Arc<dyn Embedder>>)> =
    vec![("words (BM25)", None)];
  if let Some(dir) = std::env::var_os("CHOOK_TEST_MEMORY_DIR") {
    let local = crate::memory::embed::LocalEmbedder::new(
      Path::new(&dir),
      crate::memory::embed::LOCAL_MODEL,
      false,
    );
    local.load_now().expect("the local model");
    runs.push(("words and meaning", Some(Arc::new(local))));
  }
  for (name, embedder) in runs {
    let started = std::time::Instant::now();
    let (_data, h, planted) = data_with_past(embedder, 30);
    let indexed = started.elapsed();
    let mut now = Conversation::new("mock", MODEL, None);
    now.id = Some("2026-11-30_09-00-00".into());
    let started = std::time::Instant::now();
    let found = ranks(&h, &planted, 5, now.id.as_deref());
    let searched = started.elapsed() / found.len() as u32;
    let conv5 = found.iter().filter(|(c, _)| c.is_some()).count();
    let conv1 = found.iter().filter(|(c, _)| *c == Some(0)).count();
    let msg5 = found.iter().filter(|(_, m)| m.is_some()).count();
    let msg1 = found.iter().filter(|(_, m)| *m == Some(0)).count();
    let mut recalled = 0;
    for (c, (_, facts)) in PAST.iter().enumerate() {
      for (i, fact) in facts.iter().enumerate() {
        let want = format!("{}#{}", planted[c].0, planted[c].1[i]);
        let r = super::super::tools::recall_history(fact.2, &now, &h, 3, 1200);
        if r.is_some_and(|r| r.history.contains(&want)) {
          recalled += 1;
        } else {
          println!("  not recalled: {}", fact.2);
        }
      }
    }
    let false_recalls = UNRELATED
      .iter()
      .filter(|q| {
        super::super::tools::recall_history(q, &now, &h, 3, 1200).is_some()
      })
      .count();
    let passages = open(&h.own_dir(), false).unwrap().unwrap().store.len();
    println!(
      "{name}: 5 conversations, {passages} passages, indexed in \
       {indexed:.2?}, {searched:.2?} a search; right conversation first \
       {conv1}/20, among the first 5 {conv5}/20; right message first \
       {msg1}/20, among the first 5 {msg5}/20; automatic recall brings it \
       {recalled}/20; recalls for unrelated questions {false_recalls}/5"
    );
  }
}
