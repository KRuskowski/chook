//! Model quirks on the OpenAI-compatible interface, through `chook serve
//! --stdio` against a scripted provider:
//!
//! - gpt-oss sometimes writes its tool calls in its own "harmony" format
//!   into the text, and Llama models write Python calls: chook runs them
//!   as tool calls and never shows the format's tokens.
//! - gpt-oss gets the reasoning behind its earlier calls of the same
//!   answer back as `reasoning_content`; other models do not.
//! - Mistral's API takes only tool call ids of nine letters and digits:
//!   ids other models made are replaced in what is sent (the same way in
//!   calls and results), also for a model whose name does not say
//!   Mistral, once its provider refused an id.

mod common;

use std::sync::{Arc, Mutex};

use common::{Server, http_error, of, provider, text, tool_call, tool_results};
use serde_json::{Value, json};

/// A throw-away home with a project folder holding `a.txt`.
fn world() -> (tempfile::TempDir, std::path::PathBuf) {
  let home = tempfile::tempdir().unwrap();
  let project = home.path().join("app");
  std::fs::create_dir_all(&project).unwrap();
  std::fs::write(project.join("a.txt"), "alpha 1.4.2\n").unwrap();
  std::fs::write(home.path().join("config.toml"), "").unwrap();
  (home, project)
}

/// `text` as streamed content cut into pieces of `n` bytes (on character
/// boundaries), so that tokens arrive split.
fn pieces(text: &str, n: usize) -> Vec<Value> {
  let mut out = Vec::new();
  let mut cur = String::new();
  for c in text.chars() {
    cur.push(c);
    if cur.len() >= n {
      out.push(json!({"content": std::mem::take(&mut cur)}));
    }
  }
  if !cur.is_empty() {
    out.push(json!({"content": cur}));
  }
  out
}

fn shown_text(events: &[Value]) -> String {
  of(events, "assistant_delta")
    .iter()
    .map(|e| e["text"].as_str().unwrap_or(""))
    .collect()
}

fn shown_reasoning(events: &[Value]) -> String {
  of(events, "reasoning_delta")
    .iter()
    .map(|e| e["text"].as_str().unwrap_or(""))
    .collect()
}

/// The assistant messages of a request.
fn assistants(req: &Value) -> Vec<Value> {
  req["messages"]
    .as_array()
    .into_iter()
    .flatten()
    .filter(|m| m["role"] == "assistant")
    .cloned()
    .collect()
}

/// True when the last message of a request is a tool result: a round
/// after calls.
fn after_calls(req: &Value) -> bool {
  req["messages"]
    .as_array()
    .and_then(|m| m.last())
    .is_some_and(|m| m["role"] == "tool")
}

#[test]
fn gpt_oss_calls_written_in_harmony_run_as_tools() {
  let (home, project) = world();
  // The answer from the report: reasoning, then two calls as harmony
  // text with "go" in between; the second round answers.
  let leaked = concat!(
    "<|channel|>analysis<|message|> Check a.txt.<|end|>",
    "<|start|>assistant<|channel|>commentary to=functions.read_file",
    "<|message|>{\"path\": \"a.txt\"}<|call|>\n\ngo\n\n",
    "<|start|>assistant<|channel|>commentary to=functions.search",
    " <|constrain|>json<|message|>{\"pattern\": \"alpha\", \"path\": \"\"}",
    "<|call|>",
  );
  let (url, seen) = provider(move |req| {
    if common::answered(req) {
      return text("The version is 1.4.2.");
    }
    let mut deltas = vec![json!({"reasoning_content": "Need the file."})];
    deltas.extend(pieces(leaked, 7));
    deltas
  });
  let mut server = Server::start(home.path(), &project, &url, &["--yes"]);
  server.ok("model/set", json!({"model": "gpt-oss"}));
  let events = server.turn(json!({"text": "which version?"}));

  let shown = shown_text(&events);
  assert!(!shown.contains("<|"), "{shown}");
  assert!(!shown.contains("functions."), "{shown}");
  assert!(shown.ends_with("The version is 1.4.2."), "{shown}");
  // The analysis channel is reasoning.
  assert_eq!(shown_reasoning(&events), "Need the file. Check a.txt.");
  let tools: Vec<&str> = of(&events, "tool_finished")
    .iter()
    .map(|e| e["tool"].as_str().unwrap())
    .collect();
  assert_eq!(tools, ["read_file", "search"], "{events:#?}");

  let reqs = seen.lock().unwrap().clone();
  assert_eq!(reqs.len(), 2, "{reqs:#?}");
  let results = tool_results(&reqs[1]);
  assert!(results[0].contains("alpha 1.4.2"), "{results:?}");
  assert!(results[1].contains("a.txt"), "{results:?}");
  let calls = &assistants(&reqs[1])[0];
  assert_eq!(calls["tool_calls"][0]["function"]["name"], "read_file");
  assert_eq!(calls["tool_calls"][1]["function"]["name"], "search");
  // The calls' reasoning goes back to gpt-oss.
  assert_eq!(calls["reasoning_content"], "Need the file. Check a.txt.");
}

#[test]
fn reasoning_goes_back_only_to_gpt_oss_and_only_for_the_running_answer() {
  for (model, echoed) in [("gpt-oss-120b", true), ("gemini", false)] {
    let (home, project) = world();
    let (url, seen) = provider(|req| {
      if after_calls(req) {
        return vec![
          json!({"reasoning_content": "Done reading."}),
          json!({"content": "It says alpha."}),
        ];
      }
      let mut d = vec![json!({"reasoning_content": "Read a.txt first."})];
      d.extend(tool_call("c1", "read_file", json!({"path": "a.txt"})));
      d
    });
    let mut server = Server::start(home.path(), &project, &url, &["--yes"]);
    server.ok("model/set", json!({"model": model}));
    server.turn(json!({"text": "what is in a.txt?"}));
    server.turn(json!({"text": "and again?"}));
    let reqs = seen.lock().unwrap().clone();
    assert_eq!(reqs.len(), 4, "{model}: {reqs:#?}");
    // Round two of the first answer: the call's reasoning, for gpt-oss.
    let first = &assistants(&reqs[1])[0];
    assert_eq!(
      first.get("reasoning_content").is_some(),
      echoed,
      "{model}: {first}"
    );
    // The second question: the first answer is finished, its reasoning
    // is not sent again; the new call's is.
    let later = assistants(&reqs[3]);
    assert_eq!(later.len(), 3, "{model}: {later:#?}");
    assert!(later[0].get("reasoning_content").is_none(), "{model}");
    assert!(later[1].get("reasoning_content").is_none(), "{model}");
    assert_eq!(
      later[2].get("reasoning_content").is_some(),
      echoed,
      "{model}: {later:#?}"
    );
  }
}

#[test]
fn llama_python_calls_run_as_tools() {
  let (home, project) = world();
  let (url, seen) = provider(|req| {
    if common::answered(req) {
      return text("Found it.");
    }
    pieces(
      "[read_file(path=\"a.txt\"), search(pattern='alpha', \
       case_insensitive=True)]",
      5,
    )
  });
  let mut server = Server::start(home.path(), &project, &url, &["--yes"]);
  server.ok("model/set", json!({"model": "llama"}));
  let events = server.turn(json!({"text": "find alpha"}));
  assert_eq!(shown_text(&events), "Found it.");
  let reqs = seen.lock().unwrap().clone();
  let results = tool_results(&reqs[1]);
  assert_eq!(results.len(), 2, "{reqs:#?}");
  assert!(results[0].contains("alpha 1.4.2"), "{results:?}");
  let calls = &assistants(&reqs[1])[0]["tool_calls"];
  assert_eq!(
    serde_json::from_str::<Value>(
      calls[1]["function"]["arguments"].as_str().unwrap()
    )
    .unwrap(),
    json!({"pattern": "alpha", "case_insensitive": true})
  );
  // No reasoning is sent back to Llama.
  assert!(assistants(&reqs[1])[0].get("reasoning_content").is_none());
}

/// Llama 4 through a gateway: the server made the call, and the model
/// went on to make up its result behind a header of its own.
#[test]
fn llama_made_up_tool_results_are_not_shown() {
  let (home, project) = world();
  let (url, seen) = provider(|req| {
    if common::answered(req) {
      return text("It is alpha.");
    }
    let mut d = pieces(
      "<|header_start|>assistant<|header_end|>\n\n\"{\\\"result\\\":\
       \\\"made up\\\"}\"",
      6,
    );
    d.extend(tool_call("c1", "read_file", json!({"path": "a.txt"})));
    d
  });
  let mut server = Server::start(home.path(), &project, &url, &["--yes"]);
  server.ok("model/set", json!({"model": "llama"}));
  let events = server.turn(json!({"text": "what is in a.txt?"}));
  assert_eq!(shown_text(&events), "It is alpha.");
  let reqs = seen.lock().unwrap().clone();
  assert!(tool_results(&reqs[1])[0].contains("alpha 1.4.2"));
  // The made-up part is not sent back either.
  let call = &assistants(&reqs[1])[0];
  assert!(call["content"].is_null() || call["content"] == "", "{call}");
}

/// Llama 4 Maverick through Vertex AI (seen with and without LiteLLM):
/// the call written as text, then a made-up next message whose call the
/// server made real. Both run, the text's first, and the text is not
/// shown.
#[test]
fn llama_text_call_runs_besides_the_call_the_server_made() {
  let (home, project) = world();
  let (url, seen) = provider(|req| {
    if common::answered(req) {
      return text("Done.");
    }
    let mut d = pieces(
      "(read_file(path=\"a.txt\"))<|header_start|>assistant\
       <|header_end|>\n\n",
      7,
    );
    d.extend(tool_call("c1", "search", json!({"pattern": "alpha"})));
    d
  });
  let mut server = Server::start(home.path(), &project, &url, &["--yes"]);
  server.ok("model/set", json!({"model": "llama"}));
  let events = server.turn(json!({"text": "look at a.txt"}));
  assert_eq!(shown_text(&events), "Done.");
  let reqs = seen.lock().unwrap().clone();
  let calls = &assistants(&reqs[1])[0]["tool_calls"];
  let names: Vec<&str> = calls
    .as_array()
    .unwrap()
    .iter()
    .map(|c| c["function"]["name"].as_str().unwrap())
    .collect();
  assert_eq!(names, ["read_file", "search"], "{reqs:#?}");
  let results = tool_results(&reqs[1]);
  assert!(results[0].contains("alpha 1.4.2"), "{results:?}");
  assert!(results[1].contains("a.txt"), "{results:?}");
}

#[test]
fn a_text_call_with_wrong_arguments_is_explained_to_the_model() {
  let (home, project) = world();
  let (url, seen) = provider(|req| {
    if common::answered(req) {
      return text("Sorry.");
    }
    text("search(path=\"\", query=\"alpha\")")
  });
  let mut server = Server::start(home.path(), &project, &url, &["--yes"]);
  server.ok("model/set", json!({"model": "llama"}));
  let events = server.turn(json!({"text": "find alpha"}));
  assert!(of(&events, "tool_started").is_empty(), "{events:#?}");
  let notices: Vec<String> = of(&events, "notice")
    .iter()
    .map(|e| e["text"].as_str().unwrap().to_string())
    .collect();
  assert!(
    notices
      .iter()
      .any(|n| n.contains("search: not run, unknown argument `query`")),
    "{notices:?}"
  );
  let reqs = seen.lock().unwrap().clone();
  let result = &tool_results(&reqs[1])[0];
  assert!(
    result.starts_with("Not run: unknown argument `query`"),
    "{result}"
  );
  assert!(result.contains("pattern (string, required)"), "{result}");
}

/// True when every tool call id of a request is Mistral's kind, and every
/// result answers a call of the assistant message before it.
fn mistral_ids(req: &Value) -> bool {
  let ok = |id: &Value| {
    id.as_str().is_some_and(|id| {
      id.len() == 9 && id.bytes().all(|b| b.is_ascii_alphanumeric())
    })
  };
  let mut open: Vec<Value> = Vec::new();
  for m in req["messages"].as_array().into_iter().flatten() {
    if let Some(calls) = m["tool_calls"].as_array() {
      open = calls.iter().map(|c| c["id"].clone()).collect();
      if !open.iter().all(ok) {
        return false;
      }
    }
    if m["role"] == "tool"
      && !(ok(&m["tool_call_id"]) && open.contains(&m["tool_call_id"]))
    {
      return false;
    }
  }
  true
}

fn ids_of(req: &Value) -> Vec<String> {
  req["messages"]
    .as_array()
    .into_iter()
    .flatten()
    .flat_map(|m| {
      let calls: Vec<String> = m["tool_calls"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|c| c["id"].as_str().unwrap().to_string())
        .collect();
      calls
        .into_iter()
        .chain(m["tool_call_id"].as_str().map(String::from))
    })
    .collect()
}

/// A provider that answers like Gemini (ids `call_<digits>`) for
/// `gemini` and refuses foreign ids with Mistral's message for the
/// models in `strict`.
fn gateway(
  strict: &'static [&'static str],
) -> (String, Arc<Mutex<Vec<Value>>>) {
  provider(move |req| {
    let model = req["model"].as_str().unwrap_or("");
    if strict.contains(&model) && !mistral_ids(req) {
      let bad = ids_of(req).into_iter().find(|id| id.len() != 9).unwrap();
      return http_error(
        "400 Bad Request",
        json!({"error": {"message": format!(
          "litellm.BadRequestError: Vertex_aiException BadRequestError - \
           b'Tool call id was {bad} but must be a-z, A-Z, 0-9, with a \
           length of 9.'"), "type": null, "code": "400"}}),
      );
    }
    let last = req["messages"].as_array().unwrap().last().unwrap().clone();
    if last["role"] == "tool" {
      return text("done");
    }
    let id = if strict.contains(&model) {
      "Ab3dE6gH9"
    } else {
      "call_2135193814539691288"
    };
    tool_call(id, "read_file", json!({"path": "a.txt"}))
  })
}

#[test]
fn switching_between_gemini_and_mistral_sends_ids_each_accepts() {
  let (home, project) = world();
  let (url, seen) = gateway(&["mistral-medium"]);
  let mut server = Server::start(home.path(), &project, &url, &["--yes"]);
  server.ok("model/set", json!({"model": "gemini"}));
  server.turn(json!({"text": "read a.txt"}));
  server.ok("model/set", json!({"model": "mistral-medium"}));
  let events = server.turn(json!({"text": "and again"}));
  assert!(
    of(&events, "error").is_empty() && of(&events, "turn_failed").is_empty(),
    "{events:#?}"
  );
  server.ok("model/set", json!({"model": "gemini"}));
  server.turn(json!({"text": "once more"}));

  let reqs = seen.lock().unwrap().clone();
  // Two rounds per question, and no refused request.
  assert_eq!(reqs.len(), 6, "{reqs:#?}");
  for r in &reqs[2..4] {
    assert_eq!(r["model"], "mistral-medium");
    assert!(mistral_ids(r), "{r:#}");
  }
  // The Gemini call's id became the same nine characters in both
  // requests to Mistral.
  assert_eq!(ids_of(&reqs[2])[..2], ids_of(&reqs[3])[..2]);
  // Back on Gemini, its own ids go out unchanged, and Mistral's too.
  let ids = ids_of(&reqs[5]);
  assert_eq!(ids[0], "call_2135193814539691288");
  assert!(ids.contains(&"Ab3dE6gH9".to_string()), "{ids:?}");
}

#[test]
fn a_mistral_refusal_of_an_id_is_learned_and_retried_once() {
  let (home, project) = world();
  // A gateway alias that does not say Mistral.
  let (url, seen) = gateway(&["company-fast"]);
  let mut server = Server::start(home.path(), &project, &url, &["--yes"]);
  server.ok("model/set", json!({"model": "gemini"}));
  server.turn(json!({"text": "read a.txt"}));
  server.ok("model/set", json!({"model": "company-fast"}));
  let events = server.turn(json!({"text": "and again"}));
  assert_eq!(
    of(&events, "turn_finished")[0]["outcome"],
    "answer",
    "{events:#?}"
  );
  let reqs = seen.lock().unwrap().clone();
  // gemini: 2; company-fast: refused, sent again, then its tool round.
  assert_eq!(reqs.len(), 5, "{reqs:#?}");
  assert!(!mistral_ids(&reqs[2]));
  assert!(mistral_ids(&reqs[3]), "{:#}", reqs[3]);
  // Learned: the next request has the right ids at once.
  assert!(mistral_ids(&reqs[4]), "{:#}", reqs[4]);
}
