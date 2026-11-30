//! Tool calls a model wrote into the text of its answer instead of
//! making them. Servers turn a model's own call format into the
//! `tool_calls` of the OpenAI interface; now and then that fails and the
//! raw format arrives as text:
//!
//! - gpt-oss writes OpenAI's harmony format (see [`tokens`]):
//!   `<|channel|>commentary to=functions.search<|message|>{...}<|call|>`.
//! - Llama models write Python calls (see [`pythonic`]), alone or between
//!   their own tokens: `[search(pattern="VERSION", path="include")]`,
//!   and sometimes go on to make up the tool's result.
//!
//! [`TextCalls`] sits on the text of an OpenAI-compatible answer as it
//! streams in. It never shows the format's tokens; the calls become real
//! tool calls, checked against the offered tools' schemas: a call of an
//! unknown tool, or with arguments the schema does not have, becomes a
//! [`Event::InvalidToolCall`], which the model gets back as a failed
//! result that says what is wrong. An answer without such text passes
//! unchanged (at most a trailing `<`, or the start of an answer that
//! could still become a call, waits for the next piece).

pub mod pythonic;
pub mod tokens;

#[cfg(test)]
mod tests;

use serde_json::Value;

use crate::client::{Event, ToolCall};
use pythonic::Pythonic;
use tokens::{Piece, Tokens};

pub struct TextCalls {
  /// The offered tools: name and parameter schema.
  tools: Vec<(String, Value)>,
  tokens: Tokens,
  pythonic: Pythonic,
  /// What came after the model's message should have ended (see
  /// [`Piece::Tail`]): the role of the message it began, and its text.
  tail: Option<(String, String)>,
  /// Makes the ids of the calls found here unique across answers.
  stamp: String,
  made: usize,
}

impl TextCalls {
  /// For a request that offered `tools` (the `tools` of a chat
  /// completions request).
  pub fn new(tools: Option<&Value>) -> TextCalls {
    let tools: Vec<(String, Value)> = tools
      .and_then(Value::as_array)
      .into_iter()
      .flatten()
      .filter_map(|t| {
        let f = &t["function"];
        let name = f["name"].as_str()?.to_string();
        Some((name, f["parameters"].clone()))
      })
      .collect();
    let names = tools.iter().map(|(n, _)| n.clone()).collect();
    let nanos = std::time::SystemTime::now()
      .duration_since(std::time::UNIX_EPOCH)
      .map(|d| d.as_nanos())
      .unwrap_or(0);
    TextCalls {
      tools,
      tokens: Tokens::default(),
      pythonic: Pythonic::new(names),
      tail: None,
      stamp: format!("{:08x}", nanos % 0xffff_ffff),
      made: 0,
    }
  }

  /// Filters one event of the answer: text is taken apart, everything
  /// else passes.
  pub fn push(&mut self, event: Event) -> Vec<Event> {
    match event {
      Event::Content(text) => {
        let pieces = self.tokens.push(&text);
        self.pieces(pieces)
      }
      other => vec![other],
    }
  }

  /// The end of the answer. `native_calls`: the server sent real tool
  /// calls, so text that looks like calls stays text.
  pub fn finish(&mut self, native_calls: bool) -> Vec<Event> {
    let pieces = self.tokens.finish();
    let mut out = self.pieces(pieces);
    let held = if native_calls {
      Err(self.pythonic.take_text())
    } else {
      self.pythonic.finish()
    };
    self.held(held, &mut out);
    // After the end of its message the model only makes things up; a
    // message it began itself counts only when it is the answer: as the
    // assistant, and nothing was called before.
    if let Some((role, text)) = self.tail.take()
      && role == "assistant"
      && !native_calls
      && self.made == 0
    {
      let mut again = Pythonic::new(self.names());
      let shown = again.push(tokens::first_part(&text));
      if !shown.is_empty() {
        out.push(Event::Content(shown));
      }
      let held = again.finish();
      self.held(held, &mut out);
    }
    out
  }

  /// The end of what [`Pythonic`] held back: calls or text.
  fn held(
    &mut self,
    held: Result<Vec<pythonic::Call>, String>,
    out: &mut Vec<Event>,
  ) {
    match held {
      Ok(calls) => {
        for (name, args) in calls {
          out.push(Event::ToolCallStarted(name.clone()));
          out.push(self.checked(name, Ok(args)));
        }
      }
      Err(text) if !text.is_empty() => out.push(Event::Content(text)),
      Err(_) => {}
    }
  }

  fn names(&self) -> Vec<String> {
    self.tools.iter().map(|(n, _)| n.clone()).collect()
  }

  fn pieces(&mut self, pieces: Vec<Piece>) -> Vec<Event> {
    let mut out = Vec::new();
    for piece in pieces {
      match piece {
        Piece::Text(text) => {
          let text = self.pythonic.push(&text);
          if !text.is_empty() {
            out.push(Event::Content(text));
          }
        }
        Piece::Reasoning(text) => out.push(Event::Reasoning(text)),
        Piece::CallStarted(name) => out.push(Event::ToolCallStarted(name)),
        Piece::Call { name, body } => {
          let args = serde_json::from_str::<Value>(body.trim())
            .map_err(|e| (body, e.to_string()));
          out.push(self.checked(name, args));
        }
        Piece::Python(code) => {
          match pythonic::calls_in(&code, &self.names()) {
            Some(calls) => {
              for (name, args) in calls {
                out.push(Event::ToolCallStarted(name.clone()));
                out.push(self.checked(name, Ok(args)));
              }
            }
            // Not calls of the tools: shown as the code it is.
            None if !code.trim().is_empty() => {
              out.push(Event::Content(code.trim().to_string()))
            }
            None => {}
          }
        }
        Piece::Tail { role, text } => self.tail = Some((role, text)),
      }
    }
    out
  }

  /// The call as a tool call, or as an invalid one with the reason.
  fn checked(
    &mut self,
    name: String,
    args: Result<Value, (String, String)>,
  ) -> Event {
    self.made += 1;
    let id = format!("call_{}{}", self.stamp, self.made);
    let problem = match &args {
      Err((body, e)) => Some(format!(
        "the arguments are not valid JSON ({e}): {}",
        clip(body.trim(), 200)
      )),
      Ok(args) => self.problem(&name, args),
    };
    let arguments = match &args {
      Ok(v) => v.to_string(),
      Err(_) => "{}".to_string(),
    };
    let call = ToolCall {
      id,
      name,
      arguments,
    };
    match problem {
      None => Event::ToolCall(call),
      Some(error) => Event::InvalidToolCall { call, error },
    }
  }

  /// What is wrong with calling `name` with `args`, if anything.
  fn problem(&self, name: &str, args: &Value) -> Option<String> {
    let Some((_, schema)) = self.tools.iter().find(|(n, _)| n == name) else {
      let names: Vec<&str> =
        self.tools.iter().map(|(n, _)| n.as_str()).collect();
      return Some(if names.is_empty() {
        format!("there is no tool `{name}`: no tools are offered")
      } else {
        format!(
          "there is no tool `{name}`. The tools are: {}",
          names.join(", ")
        )
      });
    };
    let Some(given) = args.as_object() else {
      return Some(format!(
        "the arguments of `{name}` must be an object. {}",
        describe(name, schema)
      ));
    };
    let props = schema["properties"].as_object();
    // Arguments the schema does not name are refused unless it allows
    // them outright.
    let open = matches!(
      &schema["additionalProperties"],
      Value::Bool(true) | Value::Object(_)
    );
    let mut wrong: Vec<String> = Vec::new();
    if let Some(props) = props {
      for (key, value) in given {
        match props.get(key) {
          None if !open => wrong.push(format!("unknown argument `{key}`")),
          None => {}
          Some(p) => {
            if !type_fits(&p["type"], value) {
              wrong.push(format!(
                "`{key}` must be {}",
                type_name(&p["type"]).unwrap_or("something else")
              ));
            }
          }
        }
      }
    }
    for req in schema["required"].as_array().into_iter().flatten() {
      if let Some(req) = req.as_str()
        && !given.contains_key(req)
      {
        wrong.push(format!("`{req}` is missing"));
      }
    }
    if wrong.is_empty() {
      return None;
    }
    Some(format!("{}. {}", wrong.join(", "), describe(name, schema)))
  }
}

/// "`search` takes: query (string, required), path (string)."
fn describe(name: &str, schema: &Value) -> String {
  let required: Vec<&str> = schema["required"]
    .as_array()
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .collect();
  let args: Vec<String> = schema["properties"]
    .as_object()
    .into_iter()
    .flatten()
    .map(|(key, p)| {
      let mut parts: Vec<&str> = Vec::new();
      if let Some(t) = type_name(&p["type"]) {
        parts.push(t);
      }
      if required.contains(&key.as_str()) {
        parts.push("required");
      }
      if parts.is_empty() {
        key.clone()
      } else {
        format!("{key} ({})", parts.join(", "))
      }
    })
    .collect();
  if args.is_empty() {
    format!("`{name}` takes no arguments.")
  } else {
    format!("`{name}` takes: {}.", args.join(", "))
  }
}

fn type_name(t: &Value) -> Option<&str> {
  match t {
    Value::String(s) => Some(s.as_str()),
    Value::Array(a) => a.iter().find_map(Value::as_str),
    _ => None,
  }
}

/// True when `value` is of the JSON schema type `t` (any type when the
/// schema names none).
fn type_fits(t: &Value, value: &Value) -> bool {
  let one = |t: &str| match t {
    "string" => value.is_string(),
    "boolean" => value.is_boolean(),
    "number" => value.is_number(),
    "integer" => {
      value.is_i64()
        || value.is_u64()
        || value.as_f64().is_some_and(|f| f.fract() == 0.0)
    }
    "array" => value.is_array(),
    "object" => value.is_object(),
    "null" => value.is_null(),
    _ => true,
  };
  match t {
    Value::String(s) => one(s),
    Value::Array(a) => a.iter().filter_map(Value::as_str).any(one),
    _ => true,
  }
}

fn clip(s: &str, n: usize) -> String {
  match s.char_indices().nth(n) {
    Some((i, _)) => format!("{}…", &s[..i]),
    None => s.to_string(),
  }
}
