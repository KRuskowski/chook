//! Tests of the recovery of tool calls written as text: the harmony
//! format of gpt-oss and the Python calls of Llama, fed in pieces cut at
//! every possible place.

use serde_json::{Value, json};

use super::*;

/// Tools as a chat completions request offers them.
fn tools() -> Value {
  json!([
    {"type": "function", "function": {
      "name": "search",
      "description": "Searches the files.",
      "parameters": {
        "type": "object",
        "properties": {
          "query": {"type": "string"},
          "path": {"type": "string"},
          "case_insensitive": {"type": "boolean"},
        },
        "required": ["query"],
      },
    }},
    {"type": "function", "function": {
      "name": "read_file",
      "description": "Reads a file.",
      "parameters": {
        "type": "object",
        "properties": {
          "path": {"type": "string"},
          "line_start": {"type": "integer"},
          "line_end": {"type": "integer"},
        },
        "required": ["path"],
      },
    }},
    {"type": "function", "function": {
      "name": "multi_edit",
      "description": "Several edits.",
      "parameters": {
        "type": "object",
        "properties": {
          "path": {"type": "string"},
          "edits": {"type": "array"},
        },
        "required": ["path", "edits"],
      },
    }},
  ])
}

/// What the user sees and what runs, with ids left out.
#[derive(Debug, Default, PartialEq)]
struct Seen {
  text: String,
  reasoning: String,
  started: Vec<String>,
  /// Name and arguments (as JSON values, so spacing does not matter).
  calls: Vec<(String, Value)>,
  /// Name and the reason.
  invalid: Vec<(String, String)>,
}

fn collect(events: Vec<Event>, seen: &mut Seen) {
  for e in events {
    match e {
      Event::Content(t) => seen.text.push_str(&t),
      Event::Reasoning(t) => seen.reasoning.push_str(&t),
      Event::ToolCallStarted(n) => seen.started.push(n),
      Event::ToolCall(c) => seen
        .calls
        .push((c.name, serde_json::from_str(&c.arguments).unwrap())),
      Event::InvalidToolCall { call, error } => {
        seen.invalid.push((call.name, error))
      }
      other => panic!("unexpected {other:?}"),
    }
  }
}

/// `text` streamed in the given pieces.
fn run_pieces(pieces: &[&str]) -> Seen {
  let tools = tools();
  let mut t = TextCalls::new(Some(&tools));
  let mut seen = Seen::default();
  for p in pieces {
    collect(t.push(Event::Content(p.to_string())), &mut seen);
  }
  collect(t.finish(&[]), &mut seen);
  seen
}

/// `text` cut into two pieces at every character boundary, and into
/// pieces of one character: all give the same as the whole text.
fn run_split(text: &str) -> Seen {
  let whole = run_pieces(&[text]);
  let bounds: Vec<usize> = text
    .char_indices()
    .map(|(i, _)| i)
    .chain([text.len()])
    .collect();
  for &cut in &bounds {
    let split = run_pieces(&[&text[..cut], &text[cut..]]);
    assert_eq!(split, whole, "cut at {cut}");
  }
  let chars: Vec<String> = text.chars().map(String::from).collect();
  let chars: Vec<&str> = chars.iter().map(String::as_str).collect();
  assert_eq!(run_pieces(&chars), whole, "one character at a time");
  whole
}

/// The answer from the report: two calls with "go" in between.
const LEAKED: &str = concat!(
  "<|start|>assistant<|channel|>commentary to=functions.search",
  "<|message|>{\"path\": \"\", \"query\": \"VERSION\", ",
  "\"case_insensitive\": true}<|call|>\n\ngo\n\n",
  "<|start|>assistant<|channel|>commentary to=functions.search",
  "<|message|>{\"path\": \"include\", \"query\": \"VERSION\", ",
  "\"case_insensitive\": true}<|call|>",
);

#[test]
fn harmony_calls_with_text_between() {
  let seen = run_split(LEAKED);
  assert_eq!(
    seen.calls,
    vec![
      (
        "search".into(),
        json!({"path": "", "query": "VERSION", "case_insensitive": true})
      ),
      (
        "search".into(),
        json!({"path": "include", "query": "VERSION", "case_insensitive": true})
      ),
    ]
  );
  assert_eq!(seen.started, vec!["search", "search"]);
  assert_eq!(seen.text, "go");
  assert!(seen.invalid.is_empty());
}

#[test]
fn harmony_channels_become_reasoning_and_text() {
  let seen = run_split(concat!(
    "<|channel|>analysis<|message|>Need the header.<|end|>",
    "<|start|>assistant<|channel|>analysis to=functions.read_file code",
    "<|message|>{\"path\":\"include/version.h\",\"line_start\":1}<|call|>",
    "<|start|>assistant<|channel|>final<|message|>Patch is 2 < 3.",
    "<|return|>",
  ));
  assert_eq!(seen.reasoning, "Need the header.");
  assert_eq!(
    seen.calls,
    vec![(
      "read_file".into(),
      json!({"path": "include/version.h", "line_start": 1})
    )]
  );
  // A `<` that starts no token is text.
  assert_eq!(seen.text, "Patch is 2 < 3.");
}

#[test]
fn harmony_header_with_recipient_first_and_constrain() {
  let seen = run_split(concat!(
    "<|start|>assistant to=functions.read_file<|channel|>commentary ",
    "<|constrain|>json<|message|>{\"path\":\"a.c\"}<|call|>",
  ));
  assert_eq!(
    seen.calls,
    vec![("read_file".into(), json!({"path": "a.c"}))]
  );
  assert_eq!(seen.text, "");
}

#[test]
fn harmony_call_without_end_token_at_the_end_of_the_answer() {
  let seen = run_split(
    "<|channel|>commentary to=functions.read_file<|message|>{\"path\":\"b\"}",
  );
  assert_eq!(seen.calls, vec![("read_file".into(), json!({"path": "b"}))]);
}

#[test]
fn harmony_malformed_json_and_unknown_tools_are_refused() {
  let seen = run_split(concat!(
    "<|channel|>commentary to=functions.search<|message|>{\"query\": ",
    "<|call|>",
    "<|channel|>commentary to=functions.grep<|message|>{}<|call|>",
    "<|channel|>commentary to=functions.search<|message|>",
    "{\"pattern\": \"x\"}<|call|>",
  ));
  assert!(seen.calls.is_empty(), "{seen:?}");
  assert_eq!(seen.invalid.len(), 3, "{seen:?}");
  assert_eq!(seen.invalid[0].0, "search");
  assert!(seen.invalid[0].1.contains("not valid JSON"), "{seen:?}");
  assert_eq!(seen.invalid[1].0, "grep");
  assert!(
    seen.invalid[1]
      .1
      .contains("no tool `grep`. The tools are: search, read_file"),
    "{seen:?}"
  );
  let schema_error = &seen.invalid[2].1;
  assert!(
    schema_error.contains("unknown argument `pattern`"),
    "{schema_error}"
  );
  assert!(
    schema_error.contains("`query` is missing"),
    "{schema_error}"
  );
  for part in [
    "`search` takes: ",
    "case_insensitive (boolean)",
    "path (string)",
    "query (string, required)",
  ] {
    assert!(schema_error.contains(part), "{schema_error}");
  }
}

#[test]
fn harmony_wrong_types_are_refused() {
  let seen = run_pieces(&[concat!(
    "<|channel|>commentary to=functions.read_file<|message|>",
    "{\"path\": \"a\", \"line_start\": \"ten\"}<|call|>",
  )]);
  assert!(seen.invalid[0].1.contains("`line_start` must be integer"));
}

#[test]
fn ordinary_answers_pass_unchanged() {
  for text in [
    "The version is defined in `include/version.h`.",
    "Use a < b, or <| if you must, and search(query=\"x\") finds it.",
    "search for VERSION in the headers",
    "```c\nint x = a < b;\n```",
    "[1] see the notes",
    "",
  ] {
    let seen = run_split(text);
    assert_eq!(seen.text, text);
    assert!(seen.calls.is_empty() && seen.invalid.is_empty(), "{text}");
  }
}

#[test]
fn pythonic_call_alone() {
  let seen = run_split(
    "search(path=\"include\", query=\"VERSION\", case_insensitive=True)",
  );
  assert_eq!(
    seen.calls,
    vec![(
      "search".into(),
      json!({"path": "include", "query": "VERSION", "case_insensitive": true})
    )]
  );
  assert_eq!(seen.text, "");
}

#[test]
fn pythonic_bracket_list_of_calls() {
  let seen = run_split(concat!(
    "[search(query='VERSION', path=\"include\"), ",
    "read_file(path='CMakeLists.txt', line_start=1, line_end=20)]",
  ));
  assert_eq!(
    seen.calls,
    vec![
      (
        "search".into(),
        json!({"query": "VERSION", "path": "include"})
      ),
      (
        "read_file".into(),
        json!({"path": "CMakeLists.txt", "line_start": 1, "line_end": 20})
      ),
    ]
  );
}

#[test]
fn pythonic_nested_values_and_escapes() {
  let seen = run_split(concat!(
    "```python\n",
    "multi_edit(path=\"src/a.c\", edits=[{\"old_text\": 'say \\'hi\\'\\n', ",
    "'new_text': \"tab\\there \\u00fc\", \"n\": -1.5e2, \"all\": False, ",
    "\"x\": None, 'list': [1, true, null, (2, 3)]}])\n",
    "```\n",
  ));
  assert_eq!(
    seen.calls,
    vec![(
      "multi_edit".into(),
      json!({"path": "src/a.c", "edits": [{
        "old_text": "say 'hi'\n",
        "new_text": "tab\there ü",
        "n": -150.0,
        "all": false,
        "x": null,
        "list": [1, true, null, [2, 3]],
      }]})
    )]
  );
  assert_eq!(seen.text, "");
}

#[test]
fn pythonic_calls_on_several_lines() {
  let seen = run_split("search(query=\"a\")\nread_file(path=\"b\")\n");
  assert_eq!(seen.calls.len(), 2);
}

#[test]
fn pythonic_call_with_prose_is_text() {
  for text in [
    "search(query=\"VERSION\")\nThis finds every definition.",
    "I will run:\nsearch(query=\"VERSION\")",
    "search(query=\"VERSION\") finds it",
    "search(\"VERSION\")",
    "unknown_tool(query=\"VERSION\")",
    "[search(query=\"VERSION\"), something else]",
  ] {
    let seen = run_split(text);
    assert_eq!(seen.text, text);
    assert!(seen.calls.is_empty() && seen.invalid.is_empty(), "{text}");
  }
}

#[test]
fn pythonic_wrong_argument_names_are_refused() {
  let seen = run_split("[search(path=\"include\", pattern=\"VERSION\")]");
  assert!(seen.calls.is_empty());
  let (name, error) = &seen.invalid[0];
  assert_eq!(name, "search");
  assert!(error.contains("unknown argument `pattern`"), "{error}");
  assert!(error.contains("query (string, required)"), "{error}");
}

#[test]
fn text_waits_only_while_it_could_be_a_call() {
  let tools = tools();
  let mut t = TextCalls::new(Some(&tools));
  let mut seen = Seen::default();
  // Could be the start of `search(...)`: held back.
  collect(t.push(Event::Content("sea".into())), &mut seen);
  assert_eq!(seen.text, "");
  // Not a call after all: everything comes out at once.
  collect(t.push(Event::Content("son two".into())), &mut seen);
  assert_eq!(seen.text, "season two");
  // A trailing `<` waits for the next piece.
  collect(t.push(Event::Content(" a <".into())), &mut seen);
  assert_eq!(seen.text, "season two a ");
  collect(t.finish(&[]), &mut seen);
  assert_eq!(seen.text, "season two a <");
}

#[test]
fn a_call_the_server_made_too_is_not_run_twice() {
  let tools = tools();
  let mut t = TextCalls::new(Some(&tools));
  let mut seen = Seen::default();
  collect(
    t.push(Event::Content(
      "search(case_insensitive=\"true\", query=\"x\")".into(),
    )),
    &mut seen,
  );
  // The same call, with the arguments in another order and format.
  let native =
    native_call("search", r#"{"query":"x","case_insensitive":true}"#);
  collect(t.finish(&[native]), &mut seen);
  assert_eq!(seen, Seen::default());
}

fn native_call(name: &str, arguments: &str) -> ToolCall {
  ToolCall {
    id: "n1".into(),
    name: name.into(),
    arguments: arguments.into(),
  }
}

/// As Llama 4 Maverick answered through Vertex AI (and LiteLLM), not
/// streamed: the call as text, a made-up next message, and the calls of
/// that message made real by the server. All three run, the text's
/// first; the server's come as they are, from the client.
#[test]
fn calls_in_the_text_run_besides_the_ones_the_server_made() {
  let tools = tools();
  let mut t = TextCalls::new(Some(&tools));
  let mut seen = Seen::default();
  collect(
    t.push(Event::Content(
      "(read_file(path=\"docs/api.md\"))<|header_start|>assistant\
       <|header_end|>\n\n"
        .into(),
    )),
    &mut seen,
  );
  let native = [
    native_call("search", r#"{"query":"add"}"#),
    native_call("read_file", r#"{"path":"src/main.cpp"}"#),
  ];
  collect(t.finish(&native), &mut seen);
  assert_eq!(
    seen.calls,
    vec![("read_file".into(), json!({"path": "docs/api.md"}))]
  );
  assert_eq!(seen.text, "");
}

#[test]
fn other_events_pass_and_ids_are_unique() {
  let tools = tools();
  let mut t = TextCalls::new(Some(&tools));
  assert_eq!(
    t.push(Event::Reasoning("hm".into())),
    vec![Event::Reasoning("hm".into())]
  );
  let mut ids = Vec::new();
  for e in t.push(Event::Content(LEAKED.into())) {
    if let Event::ToolCall(c) = e {
      ids.push(c.id);
    }
  }
  assert_eq!(ids.len(), 2);
  assert_ne!(ids[0], ids[1]);
  assert!(ids.iter().all(|id| id.starts_with("call_")));
}

#[test]
fn without_tools_harmony_is_still_taken_apart() {
  let mut t = TextCalls::new(None);
  let mut seen = Seen::default();
  collect(t.push(Event::Content(LEAKED.into())), &mut seen);
  collect(t.finish(&[]), &mut seen);
  assert_eq!(seen.text, "go");
  assert_eq!(seen.invalid.len(), 2);
  assert!(seen.invalid[0].1.contains("no tools are offered"));
  // Python-like text is text when no tools are offered.
  let mut t = TextCalls::new(None);
  let mut seen = Seen::default();
  collect(
    t.push(Event::Content("search(query=\"x\")".into())),
    &mut seen,
  );
  collect(t.finish(&[]), &mut seen);
  assert_eq!(seen.text, "search(query=\"x\")");
}

#[test]
fn llama_python_block_is_calls() {
  let seen = run_split(
    "<|python_start|>[search(query=\"VERSION\", case_insensitive=true)]\
     <|python_end|>",
  );
  assert_eq!(
    seen.calls,
    vec![(
      "search".into(),
      json!({"query": "VERSION", "case_insensitive": true})
    )]
  );
  assert_eq!(seen.text, "");
  // Code that is not calls of the tools is shown as code.
  let seen = run_split("<|python_start|>print(1)<|python_end|>");
  assert_eq!(seen.text, "print(1)");
  assert!(seen.calls.is_empty());
}

/// As Llama 4 answered through a gateway: the call, the end of a Python
/// block whose start the server took away, then a made-up result.
#[test]
fn llama_made_up_result_after_a_call_is_dropped() {
  let seen = run_split(concat!(
    "[read_file(path=\"include/version.h\")]<|python_end|>",
    "<|header_start|>assistant<|header_end|>\n\n",
    "\"{\\\"result\\\":\\\"#ifndef VERSION_H\\\"}\"",
  ));
  assert_eq!(
    seen.calls,
    vec![("read_file".into(), json!({"path": "include/version.h"}))]
  );
  assert_eq!(seen.text, "");
}

#[test]
fn llama_tail_after_calls_the_server_made_is_dropped() {
  let tools = tools();
  let mut t = TextCalls::new(Some(&tools));
  let mut seen = Seen::default();
  collect(
    t.push(Event::Content(
      "<|header_start|>assistant<|header_end|>\n\n\"{\\\"result\\\": 1}\""
        .into(),
    )),
    &mut seen,
  );
  collect(
    t.finish(&[native_call("read_file", r#"{"path":"a"}"#)]),
    &mut seen,
  );
  assert_eq!(seen, Seen::default());
}

#[test]
fn llama_answer_behind_its_own_header_is_kept() {
  let seen = run_split(
    "<|header_start|>assistant<|header_end|>\n\nThe patch is 3.<|eot|>",
  );
  assert_eq!(seen.text, "The patch is 3.");
  let seen = run_split(
    "<|header_start|>assistant<|header_end|>\n\nread_file(path=\"a\")",
  );
  assert_eq!(seen.calls, vec![("read_file".into(), json!({"path": "a"}))]);
  // Text after the end of the message, or a message of another role,
  // is made up.
  let seen =
    run_split("Done.<|eot|><|header_start|>user<|header_end|>\n\nthanks");
  assert_eq!(seen.text, "Done.");
  let seen =
    run_split("<|header_start|>ipython<|header_end|>\n\n{\"result\": 1}");
  assert_eq!(seen.text, "");
}

/// As Llama 4 Maverick answered through a gateway: the call in
/// parentheses, then a made-up message that repeats it.
#[test]
fn llama_call_in_parentheses() {
  let seen = run_split(concat!(
    "(multi_edit(path=\"a\", edits=[{\"old_text\": \"x\", ",
    "\"new_text\": \"y\"}]))<|header_start|>assistant<|header_end|>\n\n",
    "multi_edit(path=\"a\", edits=[])",
  ));
  assert_eq!(
    seen.calls,
    vec![(
      "multi_edit".into(),
      json!({"path": "a", "edits": [{"old_text": "x", "new_text": "y"}]})
    )]
  );
  assert_eq!(seen.text, "");
  let seen = run_split("( read_file(path=\"a\") )\n(search(query=\"b\"))");
  assert_eq!(seen.calls.len(), 2, "{seen:?}");
  // Prose in parentheses stays prose.
  for text in ["(see read_file(path=\"a\"))", "(read_file(path=\"a\") x)"] {
    let seen = run_split(text);
    assert!(seen.calls.is_empty(), "{text}: {seen:?}");
    assert_eq!(seen.text, text);
  }
}

/// Llama 4 sends a list as the text of a Python list; the call runs with
/// the list (see crate::arguments).
#[test]
fn llama_list_sent_as_text_is_repaired() {
  let seen = run_split(concat!(
    "multi_edit(path=\"a\", ",
    "edits=\"[{'old_text': 'x', 'new_text': 'y'}]\")",
  ));
  assert!(seen.invalid.is_empty(), "{seen:?}");
  assert_eq!(
    seen.calls,
    vec![(
      "multi_edit".into(),
      json!({"path": "a", "edits": [{"old_text": "x", "new_text": "y"}]})
    )]
  );
  let seen = run_split(concat!(
    "<|channel|>commentary to=functions.read_file<|message|>",
    "{\"path\": \"a\", \"line_start\": \"10\"}<|call|>",
  ));
  assert_eq!(
    seen.calls,
    vec![("read_file".into(), json!({"path": "a", "line_start": 10}))]
  );
}
