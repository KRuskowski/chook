//! Unit tests of the Messages API conversion, the stream decoder and the
//! price table. The SSE samples follow the raw streams on the streaming
//! page of the Claude API documentation.

use super::*;
use crate::client::SseParser;

fn call(id: &str, name: &str, arguments: &str) -> ToolCall {
  ToolCall {
    id: id.into(),
    name: name.into(),
    arguments: arguments.into(),
  }
}

fn tool_result(id: &str, text: &str, failed: bool) -> Message {
  Message {
    tool_call_id: Some(id.into()),
    is_error: failed,
    ..Message::new("tool", text)
  }
}

/// Feeds a raw SSE stream, cut into two network chunks at `cut`, through
/// the parser and the decoder, the way `ChatStream` does.
fn decode(stream: &[u8], cut: usize) -> Result<Vec<Event>> {
  let mut parser = SseParser::default();
  let mut d = Decoder::new("claude-opus-5-5");
  let mut events = Vec::new();
  for part in [&stream[..cut], &stream[cut..]] {
    for payload in parser.push(part) {
      events.extend(d.push(&payload)?);
    }
  }
  events.extend(d.finish()?);
  Ok(events)
}

/// The events of an SSE stream, each with its blank line.
fn events_of(stream: &str) -> Vec<String> {
  stream.split_inclusive("\n\n").map(str::to_string).collect()
}

/// One event as the server sends it.
fn sse_event(data: &Value) -> String {
  format!(
    "event: {}\ndata: {data}\n\n",
    data["type"].as_str().unwrap()
  )
}

fn blocks_of(events: &[Event]) -> Value {
  events
    .iter()
    .find_map(|e| match e {
      Event::Blocks(b) => Some(b.clone()),
      _ => None,
    })
    .expect("blocks")
}

fn calls_of(events: &[Event]) -> Vec<ToolCall> {
  events
    .iter()
    .filter_map(|e| match e {
      Event::ToolCall(c) => Some(c.clone()),
      _ => None,
    })
    .collect()
}

fn text_of(events: &[Event]) -> String {
  events
    .iter()
    .filter_map(|e| match e {
      Event::Content(t) => Some(t.as_str()),
      _ => None,
    })
    .collect()
}

// --- Messages ---------------------------------------------------------

#[test]
fn system_messages_are_hoisted_and_joined() {
  let (system, messages) = convert_messages(&[
    Message::new("system", "agent rules"),
    Message::new("system", "be brief"),
    Message::new("user", "hi"),
  ]);
  assert_eq!(system.as_deref(), Some("agent rules\n\nbe brief"));
  assert_eq!(
    Value::Array(messages),
    json!([{"role": "user", "content": [{"type": "text", "text": "hi"}]}])
  );
}

#[test]
fn tool_calls_and_parallel_results_become_blocks() {
  let mut answer = Message::new("assistant", "Let me look.");
  answer.tool_calls = Some(vec![
    call("toolu_1", "read_file", r#"{"path":"a.txt"}"#),
    call("toolu_2", "list_files", ""),
  ]);
  let (system, messages) = convert_messages(&[
    Message::new("user", "what is in a.txt?"),
    answer,
    tool_result("toolu_1", "hello", false),
    tool_result("toolu_2", "no such folder", true),
    Message::new("user", "and now?"),
  ]);
  assert_eq!(system, None);
  assert_eq!(
    Value::Array(messages),
    json!([
      {"role": "user", "content": [
        {"type": "text", "text": "what is in a.txt?"}]},
      {"role": "assistant", "content": [
        {"type": "text", "text": "Let me look."},
        {"type": "tool_use", "id": "toolu_1", "name": "read_file",
         "input": {"path": "a.txt"}},
        {"type": "tool_use", "id": "toolu_2", "name": "list_files",
         "input": {}}]},
      // Both results, and the next question, in one user message, the
      // results first.
      {"role": "user", "content": [
        {"type": "tool_result", "tool_use_id": "toolu_1",
         "content": "hello"},
        {"type": "tool_result", "tool_use_id": "toolu_2",
         "content": "no such folder", "is_error": true},
        {"type": "text", "text": "and now?"}]},
    ])
  );
}

#[test]
fn received_blocks_are_sent_back_unchanged() {
  let blocks = json!([
    {"type": "thinking", "thinking": "", "signature": "sig-1"},
    {"type": "text", "text": "Checking."},
    {"type": "tool_use", "id": "toolu_9", "name": "search",
     "input": {"pattern": "x"}},
  ]);
  let mut answer = Message::new("assistant", "Checking.");
  answer.tool_calls = Some(vec![call("toolu_9", "search", "{}")]);
  answer.blocks = Some(blocks.clone());
  let (_, messages) = convert_messages(&[Message::new("user", "q"), answer]);
  assert_eq!(messages[1]["content"], blocks);
}

#[test]
fn empty_messages_are_left_out_and_same_roles_joined() {
  let (_, messages) = convert_messages(&[
    Message::new("user", "one"),
    Message::new("user", "two"),
    Message::new("assistant", ""),
    Message::new("user", ""),
  ]);
  assert_eq!(
    Value::Array(messages),
    json!([{"role": "user", "content": [
      {"type": "text", "text": "one"},
      {"type": "text", "text": "two"}]}])
  );
}

#[test]
fn tools_are_converted_to_input_schema() {
  let tools = json!([{
    "type": "function",
    "function": {
      "name": "read_file",
      "description": "Read a file",
      "parameters": {"type": "object",
        "properties": {"path": {"type": "string"}}, "required": ["path"]}
    }
  }]);
  assert_eq!(
    Value::Array(convert_tools(&tools)),
    json!([{
      "name": "read_file",
      "description": "Read a file",
      "input_schema": {"type": "object",
        "properties": {"path": {"type": "string"}}, "required": ["path"]}
    }])
  );
}

// --- Request body -----------------------------------------------------

fn params(model: &str) -> Params<'_> {
  Params {
    model,
    stream: true,
    ..Params::default()
  }
}

#[test]
fn request_has_caching_thinking_and_no_sampling_parameters() {
  let tools = json!([{"type": "function", "function": {"name": "t",
    "parameters": {"type": "object"}}}]);
  let p = Params {
    tools: Some(&tools),
    effort: Some(Effort::High),
    ..params("claude-opus-5-5")
  };
  let body = request_body(
    &[Message::new("system", "rules"), Message::new("user", "hi")],
    &p,
  );
  assert_eq!(body["model"], "claude-opus-5-5");
  assert_eq!(body["max_tokens"], STREAM_MAX_TOKENS);
  assert_eq!(body["stream"], true);
  assert_eq!(body["cache_control"], json!({"type": "ephemeral"}));
  assert_eq!(
    body["system"],
    json!([{"type": "text", "text": "rules",
      "cache_control": {"type": "ephemeral"}}])
  );
  assert_eq!(body["thinking"], json!({"type": "adaptive"}));
  assert_eq!(body["output_config"], json!({"effort": "high"}));
  assert_eq!(body["tools"][0]["name"], "t");
  for absent in ["temperature", "top_p", "top_k", "stream_options"] {
    assert!(body.get(absent).is_none(), "{absent} in {body:#}");
  }
}

#[test]
fn thinking_options_follow_the_model_and_flags() {
  let user = [Message::new("user", "hi")];
  // Older models take a token budget instead: nothing is sent.
  let body = request_body(&user, &params("claude-haiku-4-5"));
  assert!(body.get("thinking").is_none());
  assert!(body.get("output_config").is_none());
  let p = Params {
    reasoning: true,
    drop_mismatched_thinking: true,
    ..params("claude-sonnet-5-5")
  };
  assert_eq!(
    request_body(&user, &p)["thinking"],
    json!({"type": "adaptive", "display": "summarized",
      "block_binding": {"prefix_mismatch_behavior": "drop_block"}})
  );
  let whole = Params {
    stream: false,
    ..params("claude-opus-5-5")
  };
  let body = request_body(&user, &whole);
  assert_eq!(body["max_tokens"], WHOLE_MAX_TOKENS);
  assert!(body.get("stream").is_none());
  let limited = Params {
    max_tokens: Some(500),
    ..params("claude-opus-5-5")
  };
  assert_eq!(request_body(&user, &limited)["max_tokens"], 500);
}

#[test]
fn tools_and_system_stay_byte_identical_as_the_conversation_grows() {
  let tools = json!([{"type": "function", "function": {"name": "t",
    "description": "d", "parameters": {"type": "object",
    "properties": {"b": {"type": "string"}, "a": {"type": "string"}}}}}]);
  let p = Params {
    tools: Some(&tools),
    ..params("claude-opus-5-5")
  };
  let mut conv =
    vec![Message::new("system", "rules"), Message::new("user", "1")];
  let first = request_body(&conv, &p);
  conv.push(Message::new("assistant", "one"));
  conv.push(Message::new("user", "2"));
  let second = request_body(&conv, &p);
  for key in ["tools", "system"] {
    assert_eq!(
      serde_json::to_string(&first[key]).unwrap(),
      serde_json::to_string(&second[key]).unwrap(),
      "{key}"
    );
  }
  // The earlier messages are an unchanged prefix of the later request.
  let a = first["messages"].as_array().unwrap();
  let b = second["messages"].as_array().unwrap();
  assert_eq!(a[..], b[..a.len()]);
}

// --- Stream decoder ---------------------------------------------------

/// The basic stream of the streaming docs, with a ping in it.
const TEXT_STREAM: &str = include_str!("testdata/text.sse");

#[test]
fn text_stream_with_usage_and_cache_tokens() {
  let events = decode(TEXT_STREAM.as_bytes(), 0).unwrap();
  let u = Usage {
    input: 25,
    output: 15,
    cache_read: 3000,
    cache_write: 1000,
    ..Usage::default()
  };
  assert_eq!(
    events,
    vec![
      Event::Content("Hello".into()),
      Event::Content("!".into()),
      Event::Blocks(json!([{"type": "text", "text": "Hello!"}])),
      Event::Usage {
        prompt: 4025,
        completion: 15,
        cost: cost("claude-opus-5-5", &u),
        cache_read: 3000,
        cache_write: 1000,
      },
    ]
  );
}

/// The thinking stream of the streaming docs: thinking text, then its
/// signature, then the answer.
const THINKING_STREAM: &str = include_str!("testdata/thinking.sse");

#[test]
fn thinking_is_shown_and_kept_with_its_signature() {
  let events = decode(THINKING_STREAM.as_bytes(), 0).unwrap();
  assert_eq!(
    events[..3],
    [
      Event::Reasoning("I need to find the GCD of 1071 and 462.".into()),
      Event::Reasoning("\n462 = 3 × 147 + 21".into()),
      Event::Content("The GCD is **21**.".into()),
    ]
  );
  assert_eq!(
    blocks_of(&events),
    json!([
      {"type": "thinking",
       "thinking":
         "I need to find the GCD of 1071 and 462.\n462 = 3 × 147 + 21",
       "signature": "EqQBCgIYAhIM1gbcDa9GJwZA2b3hGgxBdjrkzLoky3dl1pkiMOYds"},
      {"type": "text", "text": "The GCD is **21**."},
    ])
  );
}

/// The tool use stream of the streaming docs, the location with an "ü"
/// so that some cuts fall inside a character.
const TOOL_STREAM: &str = include_str!("testdata/tool_use.sse");

#[test]
fn tool_call_split_at_every_byte_is_assembled() {
  let stream = TOOL_STREAM.as_bytes();
  for cut in 0..=stream.len() {
    let events = decode(stream, cut).unwrap();
    assert_eq!(events[0], Event::Content("Okay, let's check:".into()));
    assert_eq!(events[1], Event::ToolCallStarted("get_weather".into()));
    assert_eq!(
      calls_of(&events),
      vec![call(
        "toolu_01T1",
        "get_weather",
        r#"{"location": "Zürich"}"#
      )],
      "cut at {cut}"
    );
    assert_eq!(
      blocks_of(&events),
      json!([
        {"type": "thinking", "thinking": "", "signature": "c2lnbmF0dXJl"},
        {"type": "text", "text": "Okay, let's check:"},
        {"type": "tool_use", "id": "toolu_01T1", "name": "get_weather",
         "input": {"location": "Zürich"}},
      ]),
      "cut at {cut}"
    );
  }
}

#[test]
fn parallel_tool_calls_come_in_block_order() {
  let stream = include_str!("testdata/parallel.sse");
  let events = decode(stream.as_bytes(), 0).unwrap();
  assert_eq!(
    calls_of(&events),
    vec![
      call("toolu_a", "read_file", r#"{"path":"a"}"#),
      call("toolu_b", "list_files", "{}"),
    ]
  );
  assert_eq!(blocks_of(&events)[1]["input"], json!({}));
}

#[test]
fn refusal_is_an_error_naming_the_category() {
  let stream = include_str!("testdata/refusal.sse");
  let err = decode(stream.as_bytes(), 0).unwrap_err().to_string();
  assert!(err.contains("claude-opus-5-5 declined to answer"), "{err}");
  assert!(err.contains("(category: cyber)"), "{err}");
  assert!(err.contains("could enable cyber harm"), "{err}");
  assert!(err.contains("another model"), "{err}");
}

#[test]
fn refusal_without_category_still_explains() {
  let mut d = Decoder::new("claude-haiku-5-5");
  let delta = json!({"type": "message_delta", "delta": {
    "stop_reason": "refusal",
    "stop_details": {"type": "refusal", "category": null, "explanation": null}
  }});
  d.push(&delta.to_string()).unwrap();
  d.push(r#"{"type":"message_stop"}"#).unwrap();
  let err = d.finish().unwrap_err().to_string();
  assert!(
    err.starts_with("claude-haiku-5-5 declined to answer\n"),
    "{err}"
  );
}

#[test]
fn error_event_is_an_error() {
  let mut d = Decoder::new("m");
  let err = d
    .push(
      &json!({"type": "error",
        "error": {"type": "overloaded_error", "message": "Overloaded"}})
      .to_string(),
    )
    .unwrap_err()
    .to_string();
  assert!(err.contains("overloaded"), "{err}");
}

#[test]
fn stream_that_ends_early_is_an_error() {
  let stream = events_of(TEXT_STREAM)[..5].concat();
  assert!(decode(stream.as_bytes(), 0).is_err());
}

#[test]
fn unknown_events_and_deltas_are_ignored() {
  let mut events = events_of(TEXT_STREAM);
  events.insert(
    3,
    sse_event(&json!({"type": "content_block_delta", "index": 0,
      "delta": {"type": "future_delta", "x": 1}})),
  );
  events.insert(1, sse_event(&json!({"type": "future_event", "data": {}})));
  let got = decode(events.concat().as_bytes(), 0).unwrap();
  assert_eq!(text_of(&got), "Hello!");
}

#[test]
fn max_tokens_drops_the_unfinished_call_and_says_so() {
  let stream = include_str!("testdata/max_tokens.sse");
  let events = decode(stream.as_bytes(), 0).unwrap();
  assert!(calls_of(&events).is_empty());
  assert_eq!(
    blocks_of(&events),
    json!([{"type": "text", "text": "Writing it."}])
  );
  assert!(events.iter().any(|e| matches!(e,
    Event::Notice(t) if t.contains("500 output tokens"))));
}

#[test]
fn whole_response_is_decoded_like_a_stream() {
  let events = Decoder::whole(
    "claude-opus-5-5",
    r#"{"id":"msg_1","type":"message","role":"assistant",
        "model":"claude-opus-5-5",
        "content":[
          {"type":"thinking","thinking":"","signature":"s"},
          {"type":"tool_use","id":"toolu_x","name":"read_file",
           "input":{"path":"b"}}],
        "stop_reason":"tool_use","stop_details":null,
        "usage":{"input_tokens":7,"output_tokens":9,
          "cache_read_input_tokens":0,"cache_creation_input_tokens":0}}"#,
  )
  .unwrap();
  assert_eq!(
    calls_of(&events),
    vec![call("toolu_x", "read_file", r#"{"path":"b"}"#)]
  );
  assert_eq!(blocks_of(&events)[0]["signature"], "s");
}

#[test]
fn prefix_mismatch_is_recognized() {
  let error = |message: &str| {
    json!({"type": "error",
      "error": {"type": "invalid_request_error", "message": message}})
    .to_string()
  };
  assert!(is_prefix_mismatch(&error(
    "messages.1.content.0: Invalid signature in thinking block: the block \
     is bound to a different conversation"
  )));
  assert!(!is_prefix_mismatch(&error("max_tokens: too large")));
}

// --- Prices -----------------------------------------------------------

#[test]
fn cost_counts_cache_reads_and_writes_at_their_prices() {
  // Claude Opus 5.5: $4 in, $5 cache write, $0.20 cache read, $20 out.
  let u = Usage {
    input: 1_000_000,
    output: 1_000_000,
    cache_read: 1_000_000,
    cache_write: 1_000_000,
    ..Usage::default()
  };
  let c = cost("claude-opus-5-5", &u).unwrap();
  assert!((c - 29.20).abs() < 1e-9, "{c}");
  let reads_only = Usage {
    cache_read: 10_000,
    ..Usage::default()
  };
  let c = cost("claude-opus-5-5", &reads_only).unwrap();
  assert!((c - 0.002).abs() < 1e-12, "{c}");
}

#[test]
fn prices_know_dated_ids_and_haiku_tiers() {
  assert_eq!(
    price_of("claude-haiku-4-5-20251001", 0),
    price_of("claude-haiku-4-5", 0)
  );
  // Not mistaken for its neighbours.
  assert_eq!(price_of("claude-opus-5", 0).unwrap().input, 5.0);
  assert_eq!(price_of("claude-opus-5-5", 0).unwrap().input, 4.0);
  assert_eq!(price_of("claude-opus-4-20250514", 0).unwrap().input, 15.0);
  assert_eq!(price_of("claude-haiku-5-5", 100_000).unwrap().input, 0.10);
  assert_eq!(price_of("claude-haiku-5-5", 100_001).unwrap().input, 0.50);
  assert_eq!(price_of("claude-opus-5-5-fast", 0), None);
  assert_eq!(price_of("gpt-5", 0), None);
  assert_eq!(cost("some-model", &Usage::default()), None);
}

#[test]
fn adaptive_thinking_only_where_documented() {
  for m in [
    "claude-opus-5-5",
    "claude-opus-5",
    "claude-sonnet-5-5",
    "claude-haiku-5-5",
    "claude-fable-5-2",
    "claude-opus-4-6",
  ] {
    assert!(adaptive_thinking(m), "{m}");
  }
  for m in ["claude-haiku-4-5", "claude-sonnet-4-5", "claude-opus-4-5"] {
    assert!(!adaptive_thinking(m), "{m}");
  }
}

// --- The provider's web search --------------------------------------

#[test]
fn the_web_search_server_tool_goes_as_the_api_documents_it() {
  let tools = json!([
    {"type": "function", "function": {
      "name": "read_file", "description": "Read a file.",
      "parameters": {"type": "object",
                     "properties": {"path": {"type": "string"}}}}},
    crate::web::native::tool(&[
      "ads.example.com".to_string(),
      "tracker.example".to_string(),
    ]),
  ]);
  let messages = vec![
    Message::new("system", "Be brief."),
    Message::new("user", "How long do eggs take?"),
  ];
  let body = request_body(
    &messages,
    &Params {
      model: "claude-opus-5-5",
      tools: Some(&tools),
      stream: true,
      ..Params::default()
    },
  );
  let golden: Value =
    serde_json::from_str(include_str!("testdata/web_search_request.json"))
      .unwrap();
  assert_eq!(body, golden);
  // Deny rules become blocked domains where they are plain domains.
  assert_eq!(
    crate::web::native::blocked_domain("*.example.com").as_deref(),
    Some("example.com")
  );
  assert_eq!(crate::web::native::blocked_domain("*"), None);
  assert_eq!(crate::web::native::blocked_domain("ex*.com"), None);
  assert_eq!(crate::web::native::blocked_domain("search"), None);
}

const SEARCH_STREAM: &str = include_str!("testdata/web_search.sse");

#[test]
fn a_search_in_the_answer_is_reported_and_kept_unchanged() {
  for cut in [0, 700, SEARCH_STREAM.len() / 2] {
    let events = decode(SEARCH_STREAM.as_bytes(), cut).unwrap();
    let search = events
      .iter()
      .find_map(|e| match e {
        Event::ServerSearch { id, query } => Some((id.clone(), query.clone())),
        _ => None,
      })
      .expect("the search");
    assert_eq!(
      search,
      ("srvtoolu_01".into(), "chicken egg incubation days".into())
    );
    let (hits, error) = events
      .iter()
      .find_map(|e| match e {
        Event::ServerSearchResults { id, hits, error } => {
          assert_eq!(id, "srvtoolu_01");
          Some((hits.clone(), error.clone()))
        }
        _ => None,
      })
      .expect("the results");
    assert_eq!(error, None);
    assert_eq!(hits.len(), 2);
    assert_eq!(hits[0].url, "https://poultry.example.org/incubation");
    assert_eq!(hits[0].snippet, "updated March 3, 2026");
    // Not a call for chook to run.
    assert!(!events.iter().any(|e| matches!(e, Event::ToolCall(_))));
    // The blocks go back exactly as they came: the results' encrypted
    // content, the query, the citation.
    let blocks = blocks_of(&events);
    assert_eq!(blocks[1]["type"], "server_tool_use");
    assert_eq!(blocks[1]["input"]["query"], "chicken egg incubation days");
    assert_eq!(
      blocks[2]["content"][0]["encrypted_content"],
      "EqgfCioIARgB..."
    );
    assert_eq!(blocks[3]["citations"][0]["encrypted_index"], "Eo8BCio...");
    // The search is paid for: 10 USD per 1,000.
    let cost = events
      .iter()
      .find_map(|e| match e {
        Event::Usage { cost, .. } => *cost,
        _ => None,
      })
      .unwrap();
    let tokens = 3120.0 * 4.0 / 1e6 + 42.0 * 20.0 / 1e6;
    assert!((cost - (tokens + 0.01)).abs() < 1e-9, "{cost}");
  }
  // Sent back, the blocks are what came.
  let events = decode(SEARCH_STREAM.as_bytes(), 0).unwrap();
  let mut answer =
    Message::new("assistant", "Chicken eggs hatch after 21 days.");
  answer.blocks = Some(blocks_of(&events));
  let (_, sent) =
    convert_messages(&[Message::new("user", "How long?"), answer]);
  assert_eq!(sent[1]["content"], blocks_of(&events));
}

#[test]
fn a_failed_search_and_a_paused_answer() {
  let block = json!({"type": "web_search_tool_result", "tool_use_id": "s1",
    "content": {"type": "web_search_tool_result_error",
                "error_code": "max_uses_exceeded"}});
  let events = Decoder::whole(
    "claude-opus-5-5",
    &json!({"type": "message", "model": "claude-opus-5-5",
      "content": [
        {"type": "server_tool_use", "id": "s1", "name": "web_search",
         "input": {"query": "eggs"}},
        block,
      ],
      "stop_reason": "pause_turn",
      "usage": {"input_tokens": 10, "output_tokens": 2}})
    .to_string(),
  )
  .unwrap();
  assert!(events.contains(&Event::ServerSearch {
    id: "s1".into(),
    query: "eggs".into()
  }));
  assert!(events.iter().any(|e| matches!(
    e,
    Event::ServerSearchResults { error: Some(why), hits, .. }
      if why.contains("used its 5 searches") && hits.is_empty()
  )));
  // A pause is not an answer: chook sends it back to go on.
  assert!(events.contains(&Event::Paused));
  assert!(!events.iter().any(|e| matches!(e, Event::Notice(_))));
}
