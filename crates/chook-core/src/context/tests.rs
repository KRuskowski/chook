//! Tests of context accounting, compaction and the archive.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use chrono::Local;
use serde_json::{Value, json};

use super::archive::Archive;
use super::compact::{self, Job};
use super::*;
use crate::client::{Client, ToolCall};
use crate::config::{Auth, Protocol, Provider};
use crate::events::Interrupt;
use crate::store::{CompactReason, Compaction, Conversation, Entry, Store};

/// A fresh, empty directory under the system temp dir.
struct TempDir(PathBuf);

impl TempDir {
  fn new() -> TempDir {
    static N: AtomicUsize = AtomicUsize::new(0);
    let dir = std::env::temp_dir().join(format!(
      "chook-context-{}-{}",
      std::process::id(),
      N.fetch_add(1, Ordering::Relaxed)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    TempDir(dir)
  }
}

impl Drop for TempDir {
  fn drop(&mut self) {
    let _ = std::fs::remove_dir_all(&self.0);
  }
}

const MODEL: &str = "claude-opus-5-5";

fn call(id: &str, path: &str) -> ToolCall {
  ToolCall {
    id: id.into(),
    name: "read_file".into(),
    arguments: json!({ "path": path }).to_string(),
  }
}

/// A long file's text: `lines` lines of code.
fn listing(name: &str, lines: usize) -> String {
  (1..=lines)
    .map(|i| format!("fn {name}_{i}() -> u32 {{ {i} }} // line {i}\n"))
    .collect()
}

/// Content blocks as the Claude API sends them: thinking with its
/// signature, then the text.
fn blocks(text: &str, signature: &str) -> Value {
  json!([
    {"type": "thinking", "thinking": "", "signature": signature},
    {"type": "text", "text": text},
  ])
}

/// Five questions, each answered after reading a file (the third reads
/// two in parallel), the answers with Claude content blocks.
fn agent_conversation() -> Conversation {
  let mut conv = Conversation::new("anthropic", MODEL, Some("be brief".into()));
  for q in 1..=5 {
    conv
      .messages
      .push(Entry::user(format!("question {q}: look at q{q}.rs")));
    let mut calls = vec![call(&format!("c{q}"), &format!("q{q}.rs"))];
    if q == 3 {
      calls.push(call("c3b", "extra.rs"));
    }
    let ids: Vec<String> = calls.iter().map(|c| c.id.clone()).collect();
    conv.messages.push(
      Entry::tool_calls("", MODEL, calls)
        .with_blocks(Some(json!([{"type": "thinking", "thinking": "",
          "signature": format!("sig-call-{q}")}]))),
    );
    for id in ids {
      let size = if q <= 2 { 600 } else { 12 };
      conv
        .messages
        .push(Entry::tool_result(&id, listing(&format!("q{q}"), size)));
    }
    let answer = format!("answer {q}: q{q}.rs is fine");
    conv.messages.push(
      Entry::assistant(&answer, MODEL, false)
        .with_blocks(Some(blocks(&answer, &format!("sig-answer-{q}")))),
    );
  }
  conv
}

#[test]
fn tokens_are_estimated_and_written_short() {
  assert_eq!(estimate_text(""), 0);
  assert_eq!(estimate_text("abcd"), 1);
  assert_eq!(estimate_text("abcde"), 2);
  for (n, text) in [
    (950, "950"),
    (4_200, "4.2k"),
    (10_000, "10k"),
    (38_000, "38k"),
    (131_072, "131k"),
    (1_000_000, "1M"),
    (1_048_576, "1M"),
    (1_500_000, "1.5M"),
  ] {
    assert_eq!(short_count(n), text, "{n}");
  }
  assert_eq!(short_tokens(4_200), "4.2k tokens");
}

#[test]
fn reported_usage_scales_the_estimate() {
  let r = Reported {
    prompt: 1_500,
    estimated: 1_000,
    compactions: 0,
  };
  assert_eq!(calibrated(2_000, Some(&r), 0), 3_000);
  // After a compaction the old ratio no longer applies.
  assert_eq!(calibrated(2_000, Some(&r), 1), 2_000);
  assert_eq!(calibrated(2_000, None, 0), 2_000);
  // A mock that reports 3 tokens does not make it absurd.
  let tiny = Reported {
    prompt: 3,
    estimated: 1_000,
    compactions: 0,
  };
  assert_eq!(calibrated(2_000, Some(&tiny), 0), 1_000);
}

#[test]
fn the_breakdown_adds_up_by_part() {
  let conv = agent_conversation();
  let mut request = conv.request();
  let instructions = "# CHOOK.md\nuse two spaces";
  let memory = "## Memory index\n- fact";
  request[0].content =
    format!("agent prompt\n\n{instructions}\n\n{memory}\n\nbe brief");
  let tools = json!([{"type": "function", "function": {"name": "read_file",
    "description": "Read a file", "parameters": {"type": "object"}}}]);
  let b = Breakdown::of(
    &request,
    Some(&tools),
    MODEL,
    estimate_text(instructions),
    estimate_text(memory),
    None,
  );
  assert_eq!(b.tools, estimate_tools(Some(&tools)));
  assert!(b.tool_results > b.messages, "{b:?}");
  assert_eq!(b.instructions, estimate_text(instructions));
  assert!(b.system > 0);
  let vision = true;
  let all: u64 = request
    .iter()
    .map(|m| estimate_message(m, MODEL, vision))
    .sum::<u64>()
    + b.tools;
  assert_eq!(b.total(), all);
}

#[test]
fn cuts_never_split_a_call_from_its_result() {
  let conv = agent_conversation();
  let m = &conv.messages;
  for i in 0..=m.len() {
    let ok = valid_cut(m, i);
    if i < m.len() && m[i].role == "tool" {
      assert!(!ok, "cut before the tool result {i}");
    }
  }
  // Question 3's answer calls two tools: cutting between their results
  // is not allowed, after both it is.
  let q3_call = m
    .iter()
    .position(|e| e.tool_calls.as_ref().is_some_and(|c| c.len() == 2))
    .unwrap();
  assert!(!valid_cut(m, q3_call + 2));
  assert!(valid_cut(m, q3_call + 3));
  // Before a question, after an answer.
  for q in questions(m) {
    assert!(valid_cut(m, q));
  }
  // A call still waiting for its result: no cut after it.
  let mut waiting = conv.clone();
  waiting.messages.push(Entry::tool_calls(
    "",
    MODEL,
    vec![call("late", "x.rs")],
  ));
  assert!(!valid_cut(&waiting.messages, waiting.messages.len()));
}

#[test]
fn a_summary_keeps_the_last_questions_word_for_word() {
  let conv = agent_conversation();
  let q = questions(&conv.messages);
  // Generous budget: the last two questions stay.
  assert_eq!(summary_end(&conv, MODEL, 2, 1_000_000), Some(q[3]));
  assert_eq!(summary_end(&conv, MODEL, 1, 1_000_000), Some(q[4]));
  // A budget too small for the last question: the cut moves into it,
  // after its round of tool calls (never between a call and its result).
  let end = summary_end(&conv, MODEL, 1, 30).unwrap();
  assert!(end > q[4]);
  assert!(valid_cut(&conv.messages, end));
  // Nothing new to summarize after a summary up to the end.
  let mut done = conv.clone();
  done.compactions.push(Compaction {
    upto: done.messages.len(),
    at: done.messages.len(),
    summary: Some("all of it".into()),
    elided: Vec::new(),
    reason: CompactReason::Manual,
    created: Local::now(),
    model: None,
    focus: None,
    tokens_before: 0,
    tokens_after: 0,
    archived: false,
    tasks: Vec::new(),
  });
  assert_eq!(summary_end(&done, MODEL, 2, 1_000_000), None);
}

#[test]
fn old_large_outputs_are_elided_first() {
  let conv = agent_conversation();
  // Questions 1 and 2 read 600-line files; with the last 3 questions
  // kept whole, only those are old enough and large enough.
  let elided = elidable(&conv, MODEL, 3, 400);
  let results: Vec<usize> = elided
    .iter()
    .map(|&i| {
      assert_eq!(conv.messages[i].role, "tool");
      i
    })
    .collect();
  assert_eq!(results.len(), 2, "{elided:?}");
  // Small outputs stay; everything is too recent with elide_after = 5.
  assert!(elidable(&conv, MODEL, 5, 400).is_empty());
  assert_eq!(elidable(&conv, MODEL, 0, 1).len(), 6);

  let mut compacted = conv.clone();
  compacted.compactions.push(Compaction {
    upto: 0,
    at: conv.messages.len(),
    summary: None,
    elided: elided.clone(),
    reason: CompactReason::Auto,
    created: Local::now(),
    model: None,
    focus: None,
    tokens_before: 0,
    tokens_after: 0,
    archived: true,
    tasks: Vec::new(),
  });
  let sent = compacted.sent();
  assert_eq!(sent.len(), conv.messages.len());
  let stub = &sent[elided[0]];
  let n = elided[0] + 1;
  assert!(
    stub
      .content
      .starts_with("[output of `read q1.rs` (600 lines")
  );
  assert!(stub.content.contains(&format!("read_turn {n} shows it")));
  assert!(stub.content.len() < 200, "{}", stub.content);
  // The call itself stays, with its id.
  assert_eq!(sent[elided[0] - 1].tool_calls, conv.messages[1].tool_calls);
  assert_eq!(stub.tool_call_id.as_deref(), Some("c1"));
  // Content blocks before the first stub stay (their prefix is the
  // same); after it, they go.
  assert!(sent[1].blocks.is_some(), "the call before the first stub");
  assert!(sent[3].blocks.is_none());
  assert!(sent.last().unwrap().blocks.is_none());
  // Fewer tokens.
  assert!(
    conversation_tokens(&compacted, MODEL)
      < conversation_tokens(&conv, MODEL) / 3
  );
  // A message added after the compaction keeps its blocks.
  compacted.messages.push(
    Entry::assistant("later", MODEL, false)
      .with_blocks(Some(blocks("later", "sig-later"))),
  );
  assert!(compacted.sent().last().unwrap().blocks.is_some());
}

/// The conversation after a summary up to question 4 and a stub for an
/// output in what is kept, as later requests send it.
fn summarized() -> Conversation {
  let mut conv = agent_conversation();
  conv
    .messages
    .push(Entry::user("question 6: and now the big one"));
  conv
    .messages
    .push(Entry::tool_calls("", MODEL, vec![call("c6", "big.rs")]));
  conv
    .messages
    .push(Entry::tool_result("c6", listing("big", 300)));
  conv
    .messages
    .push(Entry::assistant("big.rs is big", MODEL, false));
  conv.messages.push(Entry::user("question 7: thanks"));
  let q = questions(&conv.messages);
  let big = conv.messages.len() - 3;
  conv.compactions.push(Compaction {
    upto: q[3],
    at: conv.messages.len(),
    summary: Some("## Goals\n- review q1.rs to q3.rs".into()),
    elided: vec![big],
    reason: CompactReason::Auto,
    created: Local::now(),
    model: Some(MODEL.into()),
    focus: None,
    tokens_before: 0,
    tokens_after: 0,
    archived: true,
    tasks: Vec::new(),
  });
  conv
}

/// Compares `actual` with the golden file `name`; `CHOOK_BLESS=1`
/// rewrites it.
fn golden(name: &str, actual: &Value) {
  let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
    .join("src/testdata")
    .join(name);
  let text = serde_json::to_string_pretty(actual).unwrap() + "\n";
  if std::env::var_os("CHOOK_BLESS").is_some() || !path.exists() {
    std::fs::write(&path, &text).unwrap();
  }
  let want = std::fs::read_to_string(&path).unwrap();
  assert_eq!(text, want, "{name} differs; CHOOK_BLESS=1 rewrites it");
}

#[test]
fn a_compacted_request_keeps_the_claude_protocol_valid() {
  let conv = summarized();
  let params = crate::anthropic::Params {
    model: MODEL,
    stream: true,
    vision: true,
    ..Default::default()
  };
  let body = crate::anthropic::request_body(&conv.request(), &params);
  golden("compacted-anthropic.json", &body["messages"]);
  let messages = body["messages"].as_array().unwrap();
  assert_eq!(messages[0]["role"], "user");
  let first = messages[0]["content"][0]["text"].as_str().unwrap();
  assert!(first.starts_with("[The earlier part of this conversation"));
  assert!(first.contains("search_conversation"), "{first}");
  // Roles alternate, every tool_use has its tool_result in the next
  // message and every result its call in the one before.
  for pair in messages.windows(2) {
    assert_ne!(pair[0]["role"], pair[1]["role"]);
  }
  for (i, m) in messages.iter().enumerate() {
    for block in m["content"].as_array().unwrap() {
      match block["type"].as_str().unwrap() {
        "tool_use" => {
          let id = &block["id"];
          let next = messages[i + 1]["content"].as_array().unwrap();
          assert!(
            next.iter().any(|b| b["tool_use_id"] == *id),
            "{id} has no result"
          );
        }
        "tool_result" => {
          let id = &block["tool_use_id"];
          let before = messages[i - 1]["content"].as_array().unwrap();
          assert!(before.iter().any(|b| b["id"] == *id), "{id}");
        }
        // No thinking block from before the compaction: they are bound
        // to the conversation as it was.
        "thinking" => panic!("a stale thinking block was sent: {block}"),
        _ => {}
      }
    }
  }
  let text = body["messages"].to_string();
  assert!(!text.contains("question 1:"), "summarized away");
  assert!(text.contains("question 4:"), "kept word for word");
  assert!(!text.contains("fn big_150"), "elided");
  assert!(text.contains("elided to save context"));
}

#[test]
fn a_compacted_request_keeps_the_openai_protocol_valid() {
  let conv = summarized();
  let messages = crate::client::openai_messages(&conv.request(), true);
  golden("compacted-openai.json", &Value::Array(messages.clone()));
  assert_eq!(messages[0]["role"], "system");
  assert_eq!(messages[1]["role"], "user");
  let mut open: Vec<String> = Vec::new();
  for m in &messages {
    match m["role"].as_str().unwrap() {
      "assistant" => {
        assert!(open.is_empty(), "calls without results: {open:?}");
        for c in m["tool_calls"].as_array().into_iter().flatten() {
          open.push(c["id"].as_str().unwrap().to_string());
        }
      }
      "tool" => {
        let id = m["tool_call_id"].as_str().unwrap();
        let at = open.iter().position(|o| o == id);
        assert!(at.is_some(), "result {id} without its call");
        open.remove(at.unwrap());
      }
      _ => assert!(open.is_empty(), "calls without results: {open:?}"),
    }
  }
  assert!(open.is_empty());
  // Without tools (chat mode) the history becomes text, summary first.
  let plain = conv.request_without_tools();
  assert_eq!(plain[1].role, "user");
  assert!(plain[1].content.contains("## Goals"));
  // No tools in the request: no word of tools in the summary either.
  assert!(!plain[1].content.contains("search_conversation"));
  assert!(plain[1].content.contains("chook adds passages"));
  assert!(plain.iter().all(|m| m.role != "tool" && m.blocks.is_none()));
}

#[test]
fn the_summary_prompt_asks_for_every_section() {
  let request = compact::summary_request(
    Some("## Goals\n- earlier goal"),
    "### #1 user\nhi",
    Some("the open bug in parser.rs"),
    true,
  );
  assert_eq!(request[0].role, "system");
  assert!(request[0].content.contains("do not call tools"));
  let text = &request[1].content;
  for section in [
    "## Goals",
    "## Decisions",
    "## Files",
    "## Open tasks",
    "## Important results",
    "## Errors and fixes",
    "## User preferences",
  ] {
    assert!(text.contains(section), "{section}");
  }
  assert!(text.contains("<previous_summary>\n## Goals\n- earlier goal"));
  assert!(text.contains("<conversation>\n### #1 user\nhi\n</conversation>"));
  assert!(text.contains("keep this in mind: the open bug in parser.rs"));
  assert!(text.contains("search_conversation"), "archived: be brief");
  assert!(text.contains("exactly as written"));
  let plain = compact::summary_request(None, "x", None, false);
  assert!(!plain[1].content.contains("previous_summary"));
  assert!(!plain[1].content.contains("search_conversation"));
  assert!(!plain[1].content.contains("keep this in mind"));
}

#[test]
fn the_transcript_numbers_messages_and_clips_outputs() {
  let conv = agent_conversation();
  let t = compact::transcript(&conv, 0, 4);
  assert!(t.starts_with("### #1 user\nquestion 1"));
  assert!(t.contains("### #2 assistant\n\n[calls read q1.rs]"));
  assert!(t.contains("### #3 result of read q1.rs\n"));
  assert!(t.contains("more lines, archived]"));
  assert!(!t.contains("line 600"), "clipped");
  assert!(t.contains("### #4 assistant\nanswer 1"));
}

#[test]
fn compactions_and_recalls_round_trip_through_the_store() {
  let dir = TempDir::new();
  let store = Store::new(&dir.0);
  let mut conv = summarized();
  conv.messages.last_mut().unwrap().recalled = Some(crate::store::Recall {
    text: "[From earlier ...]".into(),
    messages: vec![3, 9],
    passages: 2,
    history: Vec::new(),
  });
  store.save(&mut conv).unwrap();
  let back = store.load(conv.id.as_ref().unwrap()).unwrap();
  assert_eq!(back, conv);
  assert_eq!(back.request(), conv.request());
  // The file keeps every message, the compaction says where.
  let text = std::fs::read_to_string(
    dir
      .0
      .join(format!("conversations/{}.json", conv.id.unwrap())),
  )
  .unwrap();
  assert!(text.contains("question 1: look at q1.rs"));
  assert!(text.contains("\"compactions\""));
  assert!(text.contains("\"upto\""));
}

#[test]
fn a_retry_drops_what_summarized_the_answer_it_takes_back() {
  let mut conv = summarized();
  let upto = conv.compaction().unwrap().upto;
  conv.messages.truncate(upto - 1);
  conv.fit_compactions();
  assert!(conv.compactions.is_empty());
  let mut conv = summarized();
  let len = conv.messages.len();
  conv.messages.truncate(len - 1);
  conv.fit_compactions();
  assert_eq!(conv.compactions.len(), 1);
  assert_eq!(conv.compaction().unwrap().at, len - 1);
}

/// A mock of an OpenAI-compatible server: every chat request is answered
/// with `answer`, streamed; the bodies are kept.
fn mock(answer: &str) -> (String, Arc<Mutex<Vec<Value>>>) {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let url = format!("http://{}/v1", listener.local_addr().unwrap());
  let seen = Arc::new(Mutex::new(Vec::new()));
  let log = Arc::clone(&seen);
  let answer = answer.to_string();
  std::thread::spawn(move || {
    for stream in listener.incoming().flatten() {
      let mut reader = BufReader::new(stream.try_clone().unwrap());
      let mut len = 0;
      loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
          break;
        }
        let line = line.trim_end();
        if line.is_empty() {
          break;
        }
        if let Some((k, v)) = line.split_once(':')
          && k.eq_ignore_ascii_case("content-length")
        {
          len = v.trim().parse().unwrap_or(0);
        }
      }
      let mut body = vec![0; len];
      let _ = reader.read_exact(&mut body);
      log
        .lock()
        .unwrap()
        .push(serde_json::from_slice(&body).unwrap_or(Value::Null));
      let mut stream = stream;
      let chunk = json!({"choices": [{"index": 0,
        "delta": {"content": answer}}]});
      let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
         Connection: close\r\n\r\ndata: {chunk}\n\n\
         data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":900,\
         \"completion_tokens\":60}}}}\n\ndata: [DONE]\n\n"
      );
    }
  });
  (url, seen)
}

fn client(url: &str) -> Client {
  Client::new(&Provider {
    name: "mock".into(),
    url: url.into(),
    protocol: Protocol::OpenAi,
    auth: Auth::None,
    ..Provider::default()
  })
  .unwrap()
}

#[tokio::test]
async fn compact_summarizes_with_the_model_and_archives_what_it_left_out() {
  let (url, seen) = mock("## Goals\n- review the q files");
  let dir = TempDir::new();
  let archive = Archive::open(&dir.0.join("a.archive"), None).unwrap();
  let mut conv = agent_conversation();
  // A detail that only the summarized part has.
  conv.messages[0]
    .content
    .push_str(" (the staging port is 5433)");
  let settings = Settings::default();
  let counts = std::sync::Mutex::new(Vec::new());
  let counted = |t: &crate::chat::Turn| {
    counts
      .lock()
      .unwrap()
      .push((t.prompt_tokens, t.completion_tokens));
  };
  let job = Job {
    reason: CompactReason::Manual,
    focus: Some("the q files".into()),
    settings: &settings,
    model: "mock-model",
    summarizer: "mock-cheap",
    window: Some(200_000),
    fixed: 500,
    archive: Some(&archive),
    scale: 1.0,
    started: &|| {},
    counted: Some(&counted),
  };
  let before = conversation_tokens(&conv, "mock-model");
  let o =
    compact::compact(&job, &mut conv, &client(&url), &Interrupt::default())
      .await
      .unwrap()
      .expect("compacted");
  let q = questions(&conv.messages);
  assert_eq!(o.compaction.upto, q[3], "two questions kept");
  assert_eq!(o.summarized, q[3]);
  assert_eq!(
    o.compaction.summary.as_deref(),
    Some("## Goals\n- review the q files")
  );
  assert_eq!(o.compaction.model.as_deref(), Some("mock-cheap"));
  assert!(o.compaction.archived);
  assert!(o.archived > q[3], "{} passages", o.archived);
  assert!(o.compaction.tokens_after < o.compaction.tokens_before);
  assert!(conversation_tokens(&conv, "mock-model") < before / 3);
  // The summary request: the cheaper model, the transcript of what is
  // summarized, the focus; nothing of what is kept.
  let bodies = seen.lock().unwrap().clone();
  assert_eq!(bodies.len(), 1);
  // Its tokens were counted as soon as it ended.
  assert_eq!(*counts.lock().unwrap(), vec![(Some(900), Some(60))]);
  assert_eq!(bodies[0]["model"], "mock-cheap");
  assert!(bodies[0].get("tools").is_none());
  let prompt = bodies[0]["messages"][1]["content"].as_str().unwrap();
  assert!(prompt.contains("### #1 user\nquestion 1"));
  assert!(prompt.contains("keep this in mind: the q files"));
  assert!(!prompt.contains("question 4"));
  // What was summarized is found again, and read back whole.
  let found = archive.search(&conv, "staging port", 3).unwrap();
  assert_eq!(found[0].message, 1, "{found:?}");
  assert!(found[0].text.contains("5433"));
  let done = tools::run(READ, r#"{"n": 3}"#, &conv, Some(&archive), None);
  assert!(!done.failed);
  assert!(
    done
      .result
      .starts_with("#3 · output of read q1.rs · lines 1-")
  );
  assert!(done.result.contains("fn q1_1()"));
  let next = done
    .result
    .rsplit("from_line=")
    .next()
    .and_then(|r| r.split(' ').next())
    .unwrap()
    .to_string();
  let rest = tools::run(
    READ,
    &format!(r#"{{"n": 3, "from_line": {next}}}"#),
    &conv,
    Some(&archive),
    None,
  );
  assert!(
    rest.result.contains("fn q1_600()"),
    "the rest: {}",
    rest.title
  );
  assert!(!rest.result.contains("for more"));
  let search = tools::run(
    SEARCH,
    r#"{"query": "staging port"}"#,
    &conv,
    Some(&archive),
    None,
  );
  assert!(search.result.contains("#1 · user"), "{}", search.result);
  assert!(search.result.contains("5433"));
}

use super::tools::{READ, SEARCH};

#[tokio::test]
async fn automatic_compaction_cuts_outputs_down_before_it_summarizes() {
  let (url, seen) = mock("never asked");
  let mut conv = agent_conversation();
  let settings = Settings {
    elide_after: 3,
    ..Settings::default()
  };
  let job = Job {
    reason: CompactReason::Auto,
    focus: None,
    settings: &settings,
    model: MODEL,
    summarizer: MODEL,
    // Stubs alone bring it far below the threshold.
    window: Some(20_000),
    fixed: 0,
    archive: None,
    scale: 1.0,
    started: &|| {},
    counted: None,
  };
  let o =
    compact::compact(&job, &mut conv, &client(&url), &Interrupt::default())
      .await
      .unwrap()
      .expect("compacted");
  assert_eq!(o.elided, 2);
  assert_eq!(o.summarized, 0);
  assert!(o.compaction.summary.is_none());
  assert!(seen.lock().unwrap().is_empty(), "no model needed");
  // Nothing more to do right after.
  let again =
    compact::compact(&job, &mut conv, &client(&url), &Interrupt::default())
      .await
      .unwrap();
  assert!(again.is_none());
  // A small window: the stubs are not enough, so a summary follows.
  let elided = conversation_tokens(&conv, MODEL);
  let small = Job {
    window: Some(elided),
    ..job
  };
  let mut conv = agent_conversation();
  let o =
    compact::compact(&small, &mut conv, &client(&url), &Interrupt::default())
      .await
      .unwrap()
      .unwrap();
  assert!(o.summarized > 0);
  assert_eq!(seen.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn an_archive_survives_a_reopen_and_ignores_changed_messages() {
  let dir = TempDir::new();
  let path = dir.0.join("c.archive");
  let conv = agent_conversation();
  {
    let a = Archive::open(&path, None).unwrap();
    let n = a.index(&conv, &[0, 1, 2, 3]).unwrap();
    assert!(n >= 4);
    // Indexing again writes nothing.
    assert_eq!(a.index(&conv, &[0, 1, 2, 3]).unwrap(), 0);
  }
  let a = Archive::open(&path, None).unwrap();
  assert_eq!(a.messages().unwrap(), vec![1, 2, 3, 4]);
  let found = a.search(&conv, "q1_17", 5).unwrap();
  assert_eq!(found[0].message, 3, "{found:?}");
  assert_eq!(found[0].call.as_deref(), Some("read q1.rs"));
  // A retry gave message 1 other text: its old passage is not served.
  let mut changed = conv.clone();
  changed.messages[0].content = "question 1: something else".into();
  assert!(
    a.search(&changed, "look at q1.rs", 5)
      .unwrap()
      .iter()
      .all(|p| p.message != 1)
  );
}

/// A process started while an archive is open holds a copy of its lock
/// until it starts its program (on Unix; moments). Reopening right after
/// a close waits for that instead of failing, while other threads (other
/// tests, chook's own commands) start processes all the time.
#[test]
fn an_archive_reopens_at_once_while_processes_start() {
  use std::sync::atomic::AtomicBool;
  let dir = TempDir::new();
  let path = dir.0.join("c.archive");
  let conv = agent_conversation();
  let stop = Arc::new(AtomicBool::new(false));
  let exe = std::env::current_exe().unwrap();
  let starters: Vec<_> = (0..4)
    .map(|_| {
      let (stop, exe) = (Arc::clone(&stop), exe.clone());
      std::thread::spawn(move || {
        while !stop.load(Ordering::SeqCst) {
          // Lists no test: starts and ends at once.
          let _ = std::process::Command::new(&exe)
            .args(["--list", "no-such-test-at-all"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        }
      })
    })
    .collect();
  let mut failed = None;
  for i in 0..200 {
    match Archive::open(&path, None) {
      Ok(a) => {
        if i == 0 {
          a.index(&conv, &[0, 1]).unwrap();
        }
      }
      Err(e) => {
        failed = Some(format!("reopen {i}: {e:#}"));
        break;
      }
    }
  }
  stop.store(true, Ordering::SeqCst);
  for t in starters {
    t.join().unwrap();
  }
  assert!(failed.is_none(), "{}", failed.unwrap_or_default());
  let a = Archive::open(&path, None).unwrap();
  assert_eq!(a.messages().unwrap(), vec![1, 2]);
}

#[test]
fn recall_picks_relevant_passages_from_the_summarized_part_only() {
  let dir = TempDir::new();
  let archive = Archive::open(&dir.0.join("r.archive"), None).unwrap();
  let mut conv = summarized();
  conv.messages[0]
    .content
    .push_str("\nThe staging database listens on port 5433.");
  let upto = conv.compaction().unwrap().upto;
  let all: Vec<usize> = (0..conv.messages.len()).collect();
  archive.index(&conv, &all).unwrap();
  let s = Settings::default();
  let r = tools::recall(
    "Which port does the staging database use?",
    &conv,
    &archive,
    &s,
  )
  .expect("recalled");
  assert_eq!(r.messages, vec![1]);
  assert!(r.text.starts_with("[From earlier in this conversation"));
  assert!(r.text.contains("5433"));
  assert!(estimate_text(&r.text) <= s.recall_budget + 60);
  // Something only the kept part has is not recalled: it is there.
  let kept = tools::recall("question 6 big one", &conv, &archive, &s);
  assert!(kept.is_none_or(|r| r.messages.iter().all(|&n| n <= upto)));
  // Nothing relevant: nothing added.
  assert!(tools::recall("weather in Lisbon", &conv, &archive, &s).is_none());
}

/// 30 details planted in a long session: where they are said (`u` the
/// user, `a` an answer, `t` deep inside a tool output), the sentence, the
/// question about it and the words a right answer contains.
const PLANTED: &[(char, &str, &str, &str)] = &[
  (
    'u',
    "The staging database listens on port 5433.",
    "Which port does the staging database listen on?",
    "5433",
  ),
  (
    't',
    "const RETRY_LIMIT: u32 = 17;",
    "What is RETRY_LIMIT set to?",
    "17",
  ),
  (
    'a',
    "I renamed parse_header to read_frame_header in src/net/frame.rs.",
    "What did parse_header get renamed to?",
    "read_frame_header",
  ),
  (
    'u',
    "Please never use unwrap in library code, use expect with a reason.",
    "What did I say about unwrap in library code?",
    "expect",
  ),
  (
    't',
    "timeout_ms = 2750 # the gateway's read timeout",
    "What read timeout does the gateway use, in milliseconds?",
    "2750",
  ),
  (
    'a',
    "We decided to keep the cache in sled rather than in rocksdb.",
    "Which storage did we pick for the cache instead of rocksdb?",
    "sled",
  ),
  (
    'u',
    "The release branch is called release/2026-q4-hawk.",
    "What is the release branch called?",
    "hawk",
  ),
  (
    't',
    "// OWNER: marta.vogel handles the billing module",
    "Who handles the billing module?",
    "marta",
  ),
  (
    'a',
    "The flaky test was tests/sync_window.rs, fixed by a 200 ms grace period.",
    "Which test was flaky?",
    "sync_window",
  ),
  (
    'u',
    "Our customer id for the pilot is CUST-88412.",
    "What is the customer id of the pilot?",
    "88412",
  ),
  (
    't',
    "max_upload_mb: 640",
    "What is the maximum upload size in MB?",
    "640",
  ),
  (
    'a',
    "The memory leak came from the unbounded channel in src/worker/pool.rs.",
    "Where did the memory leak come from?",
    "pool.rs",
  ),
  (
    'u',
    "Use the colour #1e6f5c for the primary buttons.",
    "Which colour did I want for the primary buttons?",
    "1e6f5c",
  ),
  (
    't',
    "LICENSE_SERVER=lic.example.internal:27000",
    "Which port does the licence server use?",
    "27000",
  ),
  (
    'a',
    "I moved the feature flag check into src/flags/gate.rs.",
    "Which file has the feature flag check now?",
    "gate.rs",
  ),
  (
    'u',
    "Benchmarks must run with RUSTFLAGS=-Ctarget-cpu=x86-64-v3.",
    "Which target cpu do the benchmarks use?",
    "x86-64-v3",
  ),
  (
    't',
    "schema_version = 41",
    "What schema version is the database at?",
    "41",
  ),
  (
    'a',
    "We agreed to drop support for Python 3.8 in the bindings.",
    "Which Python version are we dropping in the bindings?",
    "3.8",
  ),
  (
    'u',
    "The demo for the board is on the 14th at 9:30.",
    "When is the demo for the board?",
    "9:30",
  ),
  (
    't',
    "pub const SHARD_COUNT: usize = 96;",
    "How many shards are there?",
    "96",
  ),
  (
    'a',
    "The crash was a double free in ffi/decoder.c line 212.",
    "What caused the crash?",
    "double free",
  ),
  (
    'u',
    "Keep commit messages under 72 characters per line.",
    "How long may commit message lines be?",
    "72",
  ),
  (
    't',
    "# vendor: libpng 1.6.43 (patched for CVE-2024-25062)",
    "Which libpng version is vendored?",
    "1.6.43",
  ),
  (
    'a',
    "The new endpoint is /v2/reports/export and needs the reports:read scope.",
    "Which scope does the export endpoint need?",
    "reports:read",
  ),
  (
    'u',
    "My test account is pelican-qa-07.",
    "What is my test account called?",
    "pelican",
  ),
  (
    't',
    "worker_threads = 12",
    "How many worker threads are configured?",
    "12",
  ),
  (
    'a',
    "I replaced chrono with jiff in the scheduler crate.",
    "What replaced chrono in the scheduler crate?",
    "jiff",
  ),
  (
    'u',
    "The API key rotation happens every 45 days.",
    "How often are the API keys rotated?",
    "45",
  ),
  (
    't',
    "log_retention_days: 400",
    "For how many days are logs kept?",
    "400",
  ),
  (
    'a',
    "The slow query was the join on invoices.customer_ref without an index.",
    "Which column was missing an index for the slow query?",
    "customer_ref",
  ),
];

/// Ten of the planted details asked in other words (two in German):
/// the index into [`PLANTED`] and the question.
const PARAPHRASED: &[(usize, &str)] = &[
  (
    0,
    "On what port does the pre-production DB accept connections?",
  ),
  (5, "Which embedded key-value store keeps the cache now?"),
  (7, "Who is responsible for the invoicing code?"),
  (
    12,
    "What hex code should the main call-to-action buttons have?",
  ),
  (19, "Into how many partitions is the data split?"),
  (20, "What made the program fall over in the C decoder?"),
  (24, "Wie heißt mein Konto zum Testen?"),
  (
    26,
    "Which date and time library does the scheduler use now?",
  ),
  (27, "Wie oft werden die API-Schlüssel erneuert?"),
  (28, "How long do we keep the log files around?"),
];

/// Questions about nothing in the session, for false recalls.
const UNRELATED: &[&str] = &[
  "What is the capital of Portugal?",
  "How do I bake sourdough bread?",
  "Which moon of Jupiter is the largest?",
  "Recommend a good hiking boot.",
  "What does a quokka eat?",
  "Who wrote the Odyssey?",
  "How tall is Mount Kilimanjaro?",
  "What is the best way to learn the violin?",
  "Explain how tides work.",
  "Which football club won the most titles?",
];

/// Questions in the session's own words about things it never said, for
/// false recalls that are harder to avoid.
const NEAR_MISSES: &[&str] = &[
  "What is the default retry backoff in seconds?",
  "Which port does the production database use?",
  "Who handles the shipping module?",
  "Which colour did I want for the error banners?",
  "What did we decide about the logging format?",
];

/// A long agent session: `turns` questions, each reading a file of 40 to
/// 300 lines of code and answering, with [`PLANTED`] spread over the
/// first 180. Returns it with the message number of each planted detail.
fn long_session(turns: usize) -> (Conversation, Vec<usize>) {
  let mut seed: u64 = 0x5eed;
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
  let mut where_ = vec![0; PLANTED.len()];
  for t in 0..turns {
    let fact = (t >= 5 && (t - 5) % 6 == 0 && (t - 5) / 6 < PLANTED.len())
      .then(|| (t - 5) / 6);
    let a = words[next(words.len() as u64) as usize];
    let b = words[next(words.len() as u64) as usize];
    let file = format!("src/{a}/{b}_{t}.rs");
    let mut question =
      format!("Step {t}: look at {file} and check the {b} handling.");
    if let Some(i) = fact.filter(|&i| PLANTED[i].0 == 'u') {
      question.push(' ');
      question.push_str(PLANTED[i].1);
      where_[i] = conv.messages.len() + 1;
    }
    conv.messages.push(Entry::user(question));
    let id = format!("call{t}");
    conv
      .messages
      .push(Entry::tool_calls("", MODEL, vec![call(&id, &file)]));
    let lines = 40 + next(260) as usize;
    let plant_at = next(lines as u64) as usize;
    let mut output = String::new();
    for l in 0..lines {
      if l == plant_at
        && let Some(i) = fact.filter(|&i| PLANTED[i].0 == 't')
      {
        output.push_str(PLANTED[i].1);
        output.push('\n');
        where_[i] = conv.messages.len() + 1;
      }
      output.push_str(&format!(
        "    let {a}_{l} = {b}::step({l}, {}); // {b} {a}\n",
        next(1000)
      ));
    }
    conv.messages.push(Entry::tool_result(&id, output));
    let mut answer =
      format!("{file} handles the {b} correctly; the {a} path is covered.");
    if let Some(i) = fact.filter(|&i| PLANTED[i].0 == 'a') {
      answer.push(' ');
      answer.push_str(PLANTED[i].1);
      where_[i] = conv.messages.len() + 1;
    }
    conv.messages.push(Entry::assistant(answer, MODEL, false));
  }
  (conv, where_)
}

/// Compacts the long session the way chook would (stubs, a summary of
/// all but the last two questions), archives what left, and measures:
/// tokens before and after, and for the 30 planted details whether the
/// archive brings back the right message (recall@1, @3, @5) and whether
/// automatic recall adds it, plus false recalls on 10 unrelated
/// questions. With CHOOK_TEST_MEMORY_DIR (a memory folder with the local
/// model in `models/`) it measures meaning search too. Run with
/// `cargo test -p chook-core --lib measure_long_session -- --ignored
/// --nocapture`.
#[test]
#[ignore = "a measurement; prints numbers"]
fn measure_long_session() {
  let (mut conv, where_) = long_session(200);
  // For a live run with a model (docs/context.md): the session as a saved
  // conversation, and the questions with what a right answer contains.
  if let Some(dir) = std::env::var_os("CHOOK_TEST_WRITE_SESSION") {
    let dir = PathBuf::from(dir);
    let mut saved = conv.clone();
    Store::new(&dir).save(&mut saved).unwrap();
    let questions: Vec<Value> = PLANTED
      .iter()
      .map(|(_, _, q, a)| json!({"question": q, "answer": a}))
      .collect();
    std::fs::write(
      dir.join("questions.json"),
      serde_json::to_string_pretty(&questions).unwrap(),
    )
    .unwrap();
    println!("wrote {}", saved.id.unwrap());
  }
  let fixed = 6_000;
  let before = fixed + conversation_tokens(&conv, MODEL);
  let chars: usize = conv.messages.iter().map(|e| e.content.len()).sum();
  let s = Settings::default();
  let elided = elidable(&conv, MODEL, s.elide_after, s.elide_min_tokens);
  let q = questions(&conv.messages);
  let upto = q[q.len() - s.keep_turns];
  let summary = "## Goals\n- review every module\n".repeat(60);
  conv.compactions.push(Compaction {
    upto,
    at: conv.messages.len(),
    summary: Some(summary),
    elided: elided.into_iter().filter(|&i| i >= upto).collect(),
    reason: CompactReason::Auto,
    created: Local::now(),
    model: None,
    focus: None,
    tokens_before: before,
    tokens_after: 0,
    archived: true,
    tasks: Vec::new(),
  });
  let after = fixed + conversation_tokens(&conv, MODEL);
  println!(
    "session: {} messages, {} chars; tokens before {before}, after {after} \
     ({:.1} %)",
    conv.messages.len(),
    chars,
    after as f64 * 100.0 / before as f64
  );
  let mut runs: Vec<(&str, Option<Arc<dyn crate::memory::embed::Embedder>>)> =
    vec![("words (BM25)", None)];
  if let Some(dir) = std::env::var_os("CHOOK_TEST_MEMORY_DIR") {
    let local = crate::memory::embed::LocalEmbedder::new(
      std::path::Path::new(&dir),
      crate::memory::embed::LOCAL_MODEL,
      false,
    );
    local.load_now().expect("the local model");
    runs.push(("words and meaning", Some(Arc::new(local))));
  }
  for (name, embedder) in runs {
    let dir = TempDir::new();
    let archive = Archive::open(&dir.0.join("m.archive"), embedder).unwrap();
    let started = std::time::Instant::now();
    let all: Vec<usize> = (0..upto).collect();
    let passages = archive.index(&conv, &all).unwrap();
    let indexed = started.elapsed();
    let (mut at1, mut at3, mut at5, mut recalled) = (0, 0, 0, 0);
    let mut asked_short = 0;
    let started = std::time::Instant::now();
    for (i, (_, _, question, _)) in PLANTED.iter().enumerate() {
      let found = archive.search(&conv, question, 5).unwrap();
      let rank = found.iter().position(|p| p.message == where_[i]);
      at1 += usize::from(rank == Some(0));
      at3 += usize::from(rank.is_some_and(|r| r < 3));
      at5 += usize::from(rank.is_some());
      let asked = format!("{question} Answer in one short line.");
      if tools::recall(&asked, &conv, &archive, &s)
        .is_some_and(|r| r.messages.contains(&where_[i]))
      {
        asked_short += 1;
      }
      if tools::recall(question, &conv, &archive, &s)
        .is_some_and(|r| r.messages.contains(&where_[i]))
      {
        recalled += 1;
      } else if let Some(p) = found.iter().find(|p| p.message == where_[i]) {
        println!(
          "  not recalled: {question} (coverage {:.2}, similarity {:?})",
          p.coverage, p.similarity
        );
      }
      if rank != Some(0) {
        println!("  miss ({rank:?}): {question}");
      }
    }
    let searched = started.elapsed() / PLANTED.len() as u32;
    let mut other = 0;
    for (i, question) in PARAPHRASED {
      let found = archive.search(&conv, question, 3).unwrap();
      other += usize::from(found.iter().any(|p| p.message == where_[*i]));
    }
    let false_recalls = UNRELATED
      .iter()
      .filter(|q| tools::recall(q, &conv, &archive, &s).is_some())
      .count();
    let near = NEAR_MISSES
      .iter()
      .filter(|q| tools::recall(q, &conv, &archive, &s).is_some())
      .count();
    println!(
      "{name}: {passages} passages, indexed in {indexed:.2?}, {searched:.2?} \
       a search; recall@1 {at1}/30, @3 {at3}/30, @5 {at5}/30; automatic \
       recall brings the right message for {recalled}/30 ({asked_short}/30 \
       with \"Answer in one short line.\" added); in other words \
       recall@3 {other}/10; recalls for \
       unrelated questions {false_recalls}/10, for near misses {near}/5"
    );
  }
}

/// Six details planted after the first compaction (two in each of the
/// first three later phases), as [`PLANTED`].
const LATER: &[(char, &str, &str, &str)] = &[
  (
    'u',
    "The nightly backup runs at 02:40 UTC.",
    "When does the nightly backup run?",
    "02:40",
  ),
  (
    't',
    "MAX_BATCH_ROWS = 2500",
    "What is MAX_BATCH_ROWS set to?",
    "2500",
  ),
  (
    'a',
    "We switched the CSV import to the csv-async crate.",
    "Which crate does the CSV import use now?",
    "csv-async",
  ),
  (
    'u',
    "Invoices must be archived for 11 years here.",
    "For how many years must invoices be archived?",
    "11",
  ),
  (
    't',
    "region = \"eu-central-2\"",
    "Which cloud region is configured?",
    "eu-central-2",
  ),
  (
    'a',
    "The refund bug was an off-by-one in src/refund/split.rs.",
    "In which file was the refund bug?",
    "split.rs",
  ),
];

/// A word or two that names what each planted detail is about (for
/// telling whether a summary mentions it without its value): the 30 of
/// [`PLANTED`], then the 6 of [`LATER`].
const SUBJECTS: &[&str] = &[
  "staging",
  "RETRY_LIMIT",
  "parse_header",
  "unwrap",
  "timeout",
  "rocksdb",
  "release branch",
  "billing",
  "sync_window",
  "customer id",
  "upload",
  "leak",
  "button",
  "licen",
  "feature flag",
  "target-cpu",
  "schema",
  "Python",
  "demo",
  "SHARD_COUNT",
  "crash",
  "commit message",
  "libpng",
  "reports",
  "test account",
  "worker_threads",
  "chrono",
  "rotat",
  "retention",
  "slow query",
  "backup",
  "MAX_BATCH_ROWS",
  "CSV",
  "nvoice",
  "region",
  "refund",
];

/// `n` turns of an agent session added to `conv`, numbered from `first`:
/// each a question about a file built from `words`, the call reading it
/// (40 to 300 lines of code) and the answer. `plants` are (turn offset,
/// where, sentence); returns the message number of each.
fn add_turns(
  conv: &mut Conversation,
  seed: &mut u64,
  words: &[&str],
  first: usize,
  n: usize,
  plants: &[(usize, char, &str)],
) -> Vec<usize> {
  let mut next = |m: u64| {
    *seed = seed
      .wrapping_mul(6364136223846793005)
      .wrapping_add(1442695040888963407);
    (*seed >> 33) % m
  };
  let mut where_ = vec![0; plants.len()];
  for k in 0..n {
    let t = first + k;
    let here: Vec<usize> =
      (0..plants.len()).filter(|&i| plants[i].0 == k).collect();
    let planted =
      |kind: char| here.iter().copied().find(|&i| plants[i].1 == kind);
    let a = words[next(words.len() as u64) as usize];
    let b = words[next(words.len() as u64) as usize];
    let file = format!("src/{a}/{b}_{t}.rs");
    let mut question =
      format!("Step {t}: look at {file} and check the {b} handling.");
    if let Some(i) = planted('u') {
      question.push(' ');
      question.push_str(plants[i].2);
      where_[i] = conv.messages.len() + 1;
    }
    conv.messages.push(Entry::user(question));
    let id = format!("call{t}");
    conv
      .messages
      .push(Entry::tool_calls("", MODEL, vec![call(&id, &file)]));
    let lines = 40 + next(260) as usize;
    let plant_at = next(lines as u64) as usize;
    let mut output = String::new();
    for l in 0..lines {
      if l == plant_at
        && let Some(i) = planted('t')
      {
        output.push_str(plants[i].2);
        output.push('\n');
        where_[i] = conv.messages.len() + 1;
      }
      output.push_str(&format!(
        "    let {a}_{l} = {b}::step({l}, {}); // {b} {a}\n",
        next(1000)
      ));
    }
    conv.messages.push(Entry::tool_result(&id, output));
    let mut answer =
      format!("{file} handles the {b} correctly; the {a} path is covered.");
    if let Some(i) = planted('a') {
      answer.push(' ');
      answer.push_str(plants[i].2);
      where_[i] = conv.messages.len() + 1;
    }
    conv.messages.push(Entry::assistant(answer, MODEL, false));
  }
  where_
}

/// Turns of the first phase and of each later one.
const FIRST_PHASE: usize = 60;
const LATER_PHASE: usize = 20;

/// A session for repeated compactions: a first phase of 60 turns with the
/// 30 details of [`PLANTED`], then `later` phases of 20 turns about other
/// things (billing code), the first three with two details of [`LATER`]
/// each. Returns the first phase as a conversation, the later phases'
/// messages, and for each detail (PLANTED, then LATER) its message
/// number in the whole session and its phase.
fn phased_session(
  later: usize,
) -> (Conversation, Vec<Vec<Entry>>, Vec<(usize, usize)>) {
  let mut seed: u64 = 0xdeca7;
  let code = [
    "parser", "cache", "worker", "frame", "queue", "config", "router", "token",
    "buffer", "schema", "index", "client", "batch", "stream",
  ];
  let billing = [
    "invoice",
    "ledger",
    "payment",
    "customer",
    "order",
    "receipt",
    "tax",
    "export",
    "account",
    "statement",
  ];
  let mut conv = Conversation::new("mock", MODEL, None);
  let plants: Vec<(usize, char, &str)> = PLANTED
    .iter()
    .enumerate()
    .map(|(i, p)| (i * 55 / PLANTED.len(), p.0, p.1))
    .collect();
  let mut facts: Vec<(usize, usize)> =
    add_turns(&mut conv, &mut seed, &code, 0, FIRST_PHASE, &plants)
      .into_iter()
      .map(|n| (n, 0))
      .collect();
  let mut phases = Vec::new();
  let mut whole = conv.clone();
  for p in 1..=later {
    let plants: Vec<(usize, char, &str)> = LATER
      .iter()
      .enumerate()
      .filter(|(i, _)| i / 2 + 1 == p)
      .map(|(i, f)| (3 + (i % 2) * 6, f.0, f.1))
      .collect();
    let before = whole.messages.len();
    let first = FIRST_PHASE + (p - 1) * LATER_PHASE;
    let found =
      add_turns(&mut whole, &mut seed, &billing, first, LATER_PHASE, &plants);
    facts.extend(found.into_iter().map(|n| (n, p)));
    phases.push(whole.messages[before..].to_vec());
  }
  (conv, phases, facts)
}

/// The archive across repeated compactions: the phased session compacted
/// after its first phase and after each later one (as chook would: the
/// outputs of all but the last questions cut down, a summary up to the
/// last two questions), the left-out messages archived each time. After
/// each compaction it measures, for every detail planted so far, whether
/// the archive brings back the right message first and among the first
/// five, and how big the archive and the request are. No model. With
/// CHOOK_TEST_WRITE_PHASES set to a folder, it writes the session for the
/// live run (scripts/measure/compaction-decay.py): the first phase as a
/// saved conversation, the later phases, and the questions.
#[test]
#[ignore = "a measurement; prints numbers"]
fn measure_repeated_compactions() {
  let cycles = 8;
  let (first, phases, facts) = phased_session(cycles - 1);
  let questions: Vec<(&str, &str)> =
    PLANTED.iter().chain(LATER).map(|f| (f.2, f.3)).collect();
  if let Some(dir) = std::env::var_os("CHOOK_TEST_WRITE_PHASES") {
    let dir = PathBuf::from(dir);
    let mut saved = first.clone();
    Store::new(&dir).save(&mut saved).unwrap();
    std::fs::write(
      dir.join("phases.json"),
      serde_json::to_string(&phases).unwrap(),
    )
    .unwrap();
    let list: Vec<Value> = questions
      .iter()
      .zip(&facts)
      .zip(SUBJECTS)
      .map(|(((q, a), (n, phase)), subject)| {
        json!({"question": q, "answer": a, "subject": subject,
               "message": n, "phase": phase})
      })
      .collect();
    std::fs::write(
      dir.join("questions.json"),
      serde_json::to_string_pretty(&list).unwrap(),
    )
    .unwrap();
    println!("wrote {}", saved.id.unwrap());
  }
  let s = Settings::default();
  let tmp = TempDir::new();
  let archive = Archive::open(&tmp.0.join("d.archive"), None).unwrap();
  let mut conv = first;
  println!("cycle | messages | before | after | passages | facts | @1 | @5");
  for cycle in 1..=cycles {
    if cycle > 1 {
      conv.messages.extend(phases[cycle - 2].iter().cloned());
    }
    let before = conversation_tokens(&conv, MODEL);
    let prev = conv.compaction().map(|c| c.upto).unwrap_or(0);
    let q = questions_of(&conv);
    let upto = q[q.len() - s.keep_turns];
    let elided: Vec<usize> =
      elidable(&conv, MODEL, s.elide_after, s.elide_min_tokens)
        .into_iter()
        .filter(|&i| i >= upto)
        .collect();
    let which: Vec<usize> = (prev..upto).collect();
    archive.index(&conv, &which).unwrap();
    conv.compactions.push(Compaction {
      upto,
      at: conv.messages.len(),
      summary: Some("## Goals\n- review the code\n".repeat(30)),
      elided,
      reason: CompactReason::Auto,
      created: Local::now(),
      model: None,
      focus: None,
      tokens_before: before,
      tokens_after: 0,
      archived: true,
      tasks: Vec::new(),
    });
    let after = conversation_tokens(&conv, MODEL);
    let asked: Vec<usize> = (0..facts.len())
      .filter(|&i| facts[i].0 > 0 && facts[i].0 <= upto)
      .collect();
    let (mut at1, mut at5) = (0, 0);
    for &i in &asked {
      let found = archive.search(&conv, questions[i].0, 5).unwrap();
      let rank = found.iter().position(|p| p.message == facts[i].0);
      at1 += usize::from(rank == Some(0));
      at5 += usize::from(rank.is_some());
    }
    println!(
      "{cycle} | {} | {before} | {after} | {} | {} | {at1} | {at5}",
      conv.messages.len(),
      archive.len(),
      asked.len()
    );
  }
}

fn questions_of(conv: &Conversation) -> Vec<usize> {
  questions(&conv.messages)
}

fn tasks_of(titles: &[(&str, chook_protocol::TaskState)]) -> Vec<TaskItem> {
  titles
    .iter()
    .enumerate()
    .map(|(i, (title, state))| TaskItem {
      id: (i + 1).to_string(),
      title: title.to_string(),
      state: *state,
      helper: (*title == "write the tests").then(|| "tests".to_string()),
      note: None,
    })
    .collect()
}

use chook_protocol::{TaskItem, TaskState};

#[tokio::test]
async fn a_summary_keeps_the_task_list_and_later_requests_carry_it() {
  let (url, _seen) = mock("## Goals\n- review the q files");
  let mut conv = agent_conversation();
  conv.tasks = tasks_of(&[
    ("read the q files", TaskState::Done),
    ("write the tests", TaskState::InProgress),
    ("tidy up", TaskState::Open),
  ]);
  let settings = Settings::default();
  let job = Job {
    reason: CompactReason::Manual,
    focus: None,
    settings: &settings,
    model: "mock-model",
    summarizer: "mock-cheap",
    window: Some(200_000),
    fixed: 500,
    archive: None,
    scale: 1.0,
    started: &|| {},
    counted: None,
  };
  let o =
    compact::compact(&job, &mut conv, &client(&url), &Interrupt::default())
      .await
      .unwrap()
      .expect("compacted");
  assert!(o.summarized > 0);
  // The list stays the conversation's, and the summary carries it as
  // it was.
  assert_eq!(conv.tasks.len(), 3);
  assert_eq!(o.compaction.tasks, conv.tasks);
  let text = conv.compaction().unwrap().summary_text().unwrap();
  assert!(text.contains("## Your task list"), "{text}");
  assert!(
    text.contains(
      "[x] 1. read the q files\n[>] 2. write the tests (helper tests)\n\
       [ ] 3. tidy up"
    ),
    "{text}"
  );
  // What the model gets next: the summary, list included.
  let request = conv.request();
  let first = request
    .iter()
    .find(|m| m.role == "user")
    .map(|m| m.content.clone())
    .unwrap();
  assert!(first.contains("[>] 2. write the tests"), "{first}");
  // A chat without tools is not told of a tool it lacks.
  let plain = conv.compaction().unwrap().summary_for(false).unwrap();
  assert!(!plain.contains("update_tasks"), "{plain}");
}

#[test]
fn the_task_list_round_trips_through_the_store() {
  let dir = TempDir::new();
  let store = Store::new(&dir.0);
  let mut conv = summarized();
  conv.tasks = tasks_of(&[
    ("read the q files", TaskState::Done),
    ("write the tests", TaskState::Blocked),
  ]);
  conv.tasks[1].note = Some("waiting for the fixture".into());
  store.save(&mut conv).unwrap();
  let back = store.load(conv.id.as_ref().unwrap()).unwrap();
  assert_eq!(back.tasks, conv.tasks);
  assert_eq!(back, conv);
  // Older files without a list load with none.
  let mut old = agent_conversation();
  store.save(&mut old).unwrap();
  let path = dir
    .0
    .join(format!("conversations/{}.json", old.id.clone().unwrap()));
  assert!(!std::fs::read_to_string(path).unwrap().contains("\"tasks\""));
  assert!(
    store
      .load(old.id.as_ref().unwrap())
      .unwrap()
      .tasks
      .is_empty()
  );
}

/// A model of meaning for tests: a vector of hashed words, so texts that
/// share words are close (deterministic, nothing to download).
struct HashedWords;

const HASHED_DIMS: usize = 128;

impl crate::memory::embed::Embedder for HashedWords {
  fn model(&self) -> Option<crate::memory::store::VectorModel> {
    Some(crate::memory::store::VectorModel {
      key: "test:hashed-words".into(),
      dims: HASHED_DIMS,
    })
  }
  fn ready(&self) -> bool {
    true
  }
  fn query(&self, text: &str) -> crate::memory::embed::QueryVector {
    crate::memory::embed::QueryVector {
      vector: Some(hashed_words(text)),
      note: None,
    }
  }
  fn passages(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f32>>> {
    Ok(texts.iter().map(|t| hashed_words(t)).collect())
  }
}

fn hashed_words(text: &str) -> Vec<f32> {
  let mut v = vec![0f32; HASHED_DIMS];
  for w in text.split(|c: char| !c.is_alphanumeric()) {
    if w.len() < 3 {
      continue;
    }
    let h = crate::memory::store::text_hash(&w.to_lowercase()) as usize;
    v[h % HASHED_DIMS] += 1.0;
  }
  let n = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-6);
  v.iter().map(|x| x / n).collect()
}

/// Each passage as `[message, first line, last line, score, coverage,
/// similarity]`.
fn passages_json(found: &[super::archive::Passage]) -> Value {
  Value::Array(
    found
      .iter()
      .map(|p| {
        json!([
          p.message,
          p.lines.0,
          p.lines.1,
          format!("{:.6}", p.score),
          format!("{:.6}", p.coverage),
          p.similarity.map(|s| format!("{s:.6}")),
        ])
      })
      .collect(),
  )
}

fn recall_json(r: Option<crate::store::Recall>) -> Value {
  match r {
    None => Value::Null,
    Some(r) => json!({
      "messages": r.messages,
      "passages": r.passages,
      "text": format!("{:016x}", crate::memory::store::text_hash(&r.text)),
    }),
  }
}

/// The archive's search and automatic recall give exactly the results
/// they gave before the retrieval layer was shared with the documents:
/// the first 80 turns of the long session of [`measure_long_session`] by
/// words and by words and meaning (a model of hashed words), every
/// question asked there, and four repeated compactions of
/// [`measure_repeated_compactions`].
#[test]
fn archive_results_match_the_golden_file() {
  let test = "context::tests::archive_results_match_the_golden_file";
  if crate::documents::tests::with_scalar_kernels(test) {
    return;
  }
  let (mut conv, _) = long_session(80);
  let s = Settings::default();
  let elided = elidable(&conv, MODEL, s.elide_after, s.elide_min_tokens);
  let q = questions(&conv.messages);
  let upto = q[q.len() - s.keep_turns];
  conv.compactions.push(Compaction {
    upto,
    at: conv.messages.len(),
    summary: Some("## Goals\n- review every module\n".to_string()),
    elided: elided.into_iter().filter(|&i| i >= upto).collect(),
    reason: CompactReason::Auto,
    created: Local::now(),
    model: None,
    focus: None,
    tokens_before: 0,
    tokens_after: 0,
    archived: true,
    tasks: Vec::new(),
  });
  let mut asked: Vec<String> =
    PLANTED.iter().map(|p| p.2.to_string()).collect();
  asked.extend(
    PLANTED
      .iter()
      .map(|p| format!("{} Answer in one line.", p.2)),
  );
  asked.extend(PARAPHRASED.iter().map(|(_, q)| q.to_string()));
  asked.extend(UNRELATED.iter().map(|q| q.to_string()));
  asked.extend(NEAR_MISSES.iter().map(|q| q.to_string()));
  let runs: Vec<(&str, Option<Arc<dyn crate::memory::embed::Embedder>>)> =
    vec![("words", None), ("meaning", Some(Arc::new(HashedWords)))];
  let mut out: Vec<(String, Value)> = Vec::new();
  for (name, embedder) in runs {
    let dir = TempDir::new();
    let archive = Archive::open(&dir.0.join("g.archive"), embedder).unwrap();
    let all: Vec<usize> = (0..upto).collect();
    let written = archive.index(&conv, &all).unwrap();
    out.push((
      format!("{name}: archive"),
      json!({"passages": written, "len": archive.len()}),
    ));
    for question in &asked {
      let found = archive.search(&conv, question, 5).unwrap();
      out.push((
        format!("{name}: {question}"),
        json!({
          "found": passages_json(&found),
          "recall": recall_json(tools::recall(question, &conv, &archive, &s)),
        }),
      ));
    }
  }
  // Repeated compactions, by words.
  let (first, phases, facts) = phased_session(3);
  let questions_all: Vec<&str> =
    PLANTED.iter().chain(LATER).map(|f| f.2).collect();
  let tmp = TempDir::new();
  let archive = Archive::open(&tmp.0.join("p.archive"), None).unwrap();
  let mut conv = first;
  for cycle in 1..=4 {
    if cycle > 1 {
      conv.messages.extend(phases[cycle - 2].iter().cloned());
    }
    let prev = conv.compaction().map(|c| c.upto).unwrap_or(0);
    let q = questions_of(&conv);
    let upto = q[q.len() - s.keep_turns];
    let which: Vec<usize> = (prev..upto).collect();
    archive.index(&conv, &which).unwrap();
    conv.compactions.push(Compaction {
      upto,
      at: conv.messages.len(),
      summary: Some("## Goals\n- review the code\n".to_string()),
      elided: Vec::new(),
      reason: CompactReason::Auto,
      created: Local::now(),
      model: None,
      focus: None,
      tokens_before: 0,
      tokens_after: 0,
      archived: true,
      tasks: Vec::new(),
    });
    out.push((format!("cycle {cycle}: archive"), json!(archive.len())));
    for i in 0..facts.len() {
      if facts[i].0 > 0 && facts[i].0 <= upto {
        let found = archive.search(&conv, questions_all[i], 5).unwrap();
        out.push((
          format!("cycle {cycle}: {}", questions_all[i]),
          passages_json(&found),
        ));
      }
    }
  }
  crate::documents::tests::golden("archive-search.txt", &out);
}

/// An archive written before the retrieval layer was shared
/// (`src/testdata/retrieval/v1-archive`): the first 14 turns of the long
/// session saved as a conversation, its first 12 turns archived with
/// vectors of [`HashedWords`], and what search found in it then.
const V1_ARCHIVE: &str = "src/testdata/retrieval/v1-archive";

fn v1_archive_results(conv: &Conversation, archive: &Archive) -> Value {
  let s = Settings::default();
  let asked: Vec<&str> = PLANTED.iter().take(5).map(|p| p.2).collect();
  let results: Vec<Value> = asked
    .iter()
    .map(|q| {
      json!({"q": q, "found": passages_json(&archive.search(conv, q, 3)
        .unwrap()),
        "recall": recall_json(tools::recall(q, conv, archive, &s))})
    })
    .collect();
  json!({"len": archive.len(), "messages": archive.messages().unwrap(),
         "results": results})
}

fn v1_conversation(turns: usize) -> Conversation {
  let (mut conv, _) = long_session(turns);
  conv.created = chrono::DateTime::parse_from_rfc3339("2026-11-01T10:00:00Z")
    .unwrap()
    .with_timezone(&Local);
  conv.updated = conv.created;
  conv
}

/// Writes [`V1_ARCHIVE`] (run once, with the code before the change).
#[test]
#[ignore = "writes the fixture"]
fn write_v1_archive_fixture() {
  let test = "context::tests::write_v1_archive_fixture";
  if crate::documents::tests::with_scalar_kernels(test) {
    return;
  }
  let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(V1_ARCHIVE);
  let _ = std::fs::remove_dir_all(&root);
  let mut conv = v1_conversation(14);
  conv.id = Some("2026-11-01_10-00-00".into());
  let upto = 12 * 4;
  conv.compactions.push(Compaction {
    upto,
    at: conv.messages.len(),
    summary: Some("## Goals\n- review every module\n".to_string()),
    elided: Vec::new(),
    reason: CompactReason::Auto,
    created: conv.created,
    model: None,
    focus: None,
    tokens_before: 0,
    tokens_after: 0,
    archived: true,
    tasks: Vec::new(),
  });
  let data = root.join("data");
  let dir = data.join("conversations");
  std::fs::create_dir_all(&dir).unwrap();
  std::fs::write(
    dir.join("2026-11-01_10-00-00.json"),
    serde_json::to_string_pretty(&conv).unwrap(),
  )
  .unwrap();
  let archive = Archive::open(
    &super::archive::dir_for(&data, "2026-11-01_10-00-00"),
    Some(Arc::new(HashedWords)),
  )
  .unwrap();
  let which: Vec<usize> = (0..upto).collect();
  archive.index(&conv, &which).unwrap();
  let results = v1_archive_results(&conv, &archive);
  std::fs::write(
    root.join("expected.json"),
    serde_json::to_string_pretty(&results).unwrap() + "\n",
  )
  .unwrap();
}

/// An archive written before the retrieval layer was shared keeps
/// working: searched with the same results, and written to.
#[test]
fn an_archive_stored_before_still_works() {
  let test = "context::tests::an_archive_stored_before_still_works";
  if crate::documents::tests::with_scalar_kernels(test) {
    return;
  }
  let fixture = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(V1_ARCHIVE);
  let tmp = TempDir::new();
  copy_tree(&fixture.join("data"), &tmp.0);
  let store = Store::new(&tmp.0);
  let mut conv = store.load("2026-11-01_10-00-00").unwrap();
  let dir = super::archive::dir_for(&tmp.0, "2026-11-01_10-00-00");
  let want: Value = serde_json::from_str(
    &std::fs::read_to_string(fixture.join("expected.json")).unwrap(),
  )
  .unwrap();
  {
    let archive = Archive::open(&dir, Some(Arc::new(HashedWords))).unwrap();
    assert_eq!(v1_archive_results(&conv, &archive), want);
  }
  // Written to: the rest of the session archived.
  let longer = v1_conversation(14);
  conv.messages = longer.messages;
  let archive = Archive::open(&dir, Some(Arc::new(HashedWords))).unwrap();
  let all: Vec<usize> = (0..conv.messages.len()).collect();
  assert!(archive.index(&conv, &all).unwrap() > 0);
  assert_eq!(archive.messages().unwrap().len(), conv.messages.len());
  let found = archive.search(&conv, PLANTED[0].2, 3).unwrap();
  assert!(!found.is_empty());
}

fn copy_tree(from: &std::path::Path, to: &std::path::Path) {
  std::fs::create_dir_all(to).unwrap();
  for e in std::fs::read_dir(from).unwrap() {
    let e = e.unwrap();
    let target = to.join(e.file_name());
    if e.file_type().unwrap().is_dir() {
      copy_tree(&e.path(), &target);
    } else {
      std::fs::copy(e.path(), &target).unwrap();
    }
  }
}
