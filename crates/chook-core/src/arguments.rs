//! Tool call arguments against the tool's parameter schema: a repair of
//! their format, and what is wrong with them.
//!
//! Some models get the *format* of arguments wrong while the content is
//! right. Llama 4 (Maverick, behind OpenAI-compatible servers) sends a
//! list as the text of a Python list (`"tasks": "[{'title': 'Build',
//! 'state': 'open'}]"`); others send JSON text, numbers and booleans in
//! quotes, or put the arguments inside `{"parameters": {...}}`.
//! [`repair`] fixes exactly these, guided by the schema:
//!
//! 1. a string where the schema wants a list or an object is read as
//!    JSON (or a Python literal), also inside a code fence;
//! 2. `"true"`, `"false"` and numbers in a string where the schema wants
//!    a boolean, a number or an integer become those;
//! 3. a single object where a list of objects is expected becomes a list
//!    of one;
//! 4. one level of `{"parameters" | "arguments" | "input": {...}}` around
//!    the arguments is taken off when what is inside fits the schema.
//!
//! Nothing else is guessed: an unknown or a missing argument stays as it
//! is, and [`refusal`] (before a call runs) or [`problem`] (for calls
//! written as text) says what is wrong, with the tool's parameters, their
//! types and a minimal valid example, so the model can fix the call in
//! one try.

use serde_json::{Map, Value, json};

use crate::textcalls::pythonic;

/// Keys a model may wrap the arguments in.
const WRAPPERS: [&str; 3] = ["parameters", "arguments", "input"];

/// The arguments text of a call, repaired against `schema` (the tool's
/// `parameters`): the new text and what was fixed, or `None` when nothing
/// needed fixing (or the text is not arguments at all).
pub fn repair_text(
  arguments: &str,
  schema: &Value,
) -> Option<(String, Vec<String>)> {
  let mut fixes = Vec::new();
  let mut args = match serde_json::from_str::<Value>(arguments) {
    Ok(v) => v,
    Err(_) if arguments.trim().is_empty() => return None,
    Err(_) => {
      let v = structured(arguments).filter(Value::is_object)?;
      fixes.push("the arguments: read as JSON".to_string());
      v
    }
  };
  fixes.extend(repair(&mut args, schema));
  (!fixes.is_empty()).then(|| (args.to_string(), fixes))
}

/// Repairs `args` in place against `schema`; what was fixed, in a few
/// words each (empty when nothing was).
pub fn repair(args: &mut Value, schema: &Value) -> Vec<String> {
  let mut fixes = Vec::new();
  unwrap(args, schema, &mut fixes);
  fix(args, schema, "the arguments", &mut fixes);
  fixes
}

/// Rule 4: `{"parameters": {...}}` around arguments that fit.
fn unwrap(args: &mut Value, schema: &Value, fixes: &mut Vec<String>) {
  let Some(map) = args.as_object() else { return };
  let Some((key, inner)) = map.iter().next().filter(|_| map.len() == 1) else {
    return;
  };
  let props = schema["properties"].as_object();
  if !WRAPPERS.contains(&key.as_str())
    || props.is_some_and(|p| p.contains_key(key))
  {
    return;
  }
  let inner = match inner {
    Value::String(s) => match structured(s) {
      Some(v) => v,
      None => return,
    },
    v => v.clone(),
  };
  if inner.is_object() && fits_keys(&inner, schema) {
    fixes.push(format!("the arguments: taken out of `{key}`"));
    *args = inner;
  }
}

/// Every key of `args` is a parameter (or the schema takes any), and
/// every required one is there.
fn fits_keys(args: &Value, schema: &Value) -> bool {
  let Some(given) = args.as_object() else {
    return false;
  };
  let known = |k: &String| {
    open(schema)
      || schema["properties"]
        .as_object()
        .is_none_or(|p| p.contains_key(k))
  };
  given.keys().all(known)
    && required(schema).iter().all(|r| given.contains_key(*r))
}

/// Rules 1 to 3 for `value` and everything in it.
fn fix(value: &mut Value, schema: &Value, at: &str, fixes: &mut Vec<String>) {
  let wanted = types(schema);
  if !wanted.is_empty()
    && !wanted.iter().any(|t| fits(t, value))
    && let Some((new, how)) = convert(value, schema, &wanted)
  {
    fixes.push(format!("{at}: {how}"));
    *value = new;
  }
  match value {
    Value::Object(map) => {
      let Some(props) = schema["properties"].as_object() else {
        return;
      };
      for (key, sub) in props {
        if let Some(v) = map.get_mut(key) {
          let at = if at == "the arguments" {
            format!("`{key}`")
          } else {
            format!("{at}.{key}")
          };
          fix(v, sub, &at, fixes);
        }
      }
    }
    Value::Array(items) => {
      let Some(item) = schema.get("items").filter(|i| i.is_object()) else {
        return;
      };
      for (i, v) in items.iter_mut().enumerate() {
        fix(v, item, &format!("{at}[{i}]"), fixes);
      }
    }
    _ => {}
  }
}

/// `value` in a type the schema wants, and how it was changed.
fn convert(
  value: &Value,
  schema: &Value,
  wanted: &[&str],
) -> Option<(Value, &'static str)> {
  let wants = |t: &str| wanted.contains(&t);
  let items_are_objects = || {
    let item = &schema["items"];
    types(item).contains(&"object")
  };
  match value {
    Value::String(s) if wants("array") || wants("object") => {
      let parsed = structured(s)?;
      if wanted.iter().any(|t| fits(t, &parsed)) {
        return Some((parsed, "text read as JSON"));
      }
      if parsed.is_object() && wants("array") && items_are_objects() {
        return Some((Value::Array(vec![parsed]), "text read as a list"));
      }
      None
    }
    Value::String(s) if wants("boolean") => {
      match s.trim().to_ascii_lowercase().as_str() {
        "true" => Some((Value::Bool(true), "text read as a boolean")),
        "false" => Some((Value::Bool(false), "text read as a boolean")),
        _ => None,
      }
    }
    Value::String(s) if wants("integer") => {
      let s = s.trim();
      if let Ok(n) = s.parse::<i64>() {
        return Some((json!(n), "text read as a number"));
      }
      let f = s.parse::<f64>().ok().filter(|f| f.is_finite())?;
      let whole = f.fract() == 0.0 && f.abs() < 9.0e15;
      whole.then(|| (json!(f as i64), "text read as a number"))
    }
    Value::String(s) if wants("number") => {
      let s = s.trim();
      if let Ok(n) = s.parse::<i64>() {
        return Some((json!(n), "text read as a number"));
      }
      let f = s.parse::<f64>().ok().filter(|f| f.is_finite())?;
      Some((json!(f), "text read as a number"))
    }
    Value::Object(_) if wants("array") && items_are_objects() => {
      Some((Value::Array(vec![value.clone()]), "made a list of one"))
    }
    _ => None,
  }
}

/// A list or an object written as text: JSON, or a Python literal, maybe
/// inside a code fence.
fn structured(text: &str) -> Option<Value> {
  let mut text = text.trim();
  if let Some(rest) = text.strip_prefix("```") {
    // The fence's language up to the end of its line, and the end fence.
    let body = rest.split_once('\n').map_or("", |(_, b)| b);
    text = body.trim_end().strip_suffix("```").unwrap_or(body).trim();
  }
  if !text.starts_with(['[', '{']) {
    return None;
  }
  serde_json::from_str::<Value>(text)
    .ok()
    .or_else(|| pythonic::literal(text))
    .filter(|v| v.is_array() || v.is_object())
}

/// The JSON types a schema allows; empty for any.
fn types(schema: &Value) -> Vec<&str> {
  match &schema["type"] {
    Value::String(t) => vec![t.as_str()],
    Value::Array(list) => list.iter().filter_map(Value::as_str).collect(),
    _ if schema.get("properties").is_some() => vec!["object"],
    _ if schema.get("items").is_some() => vec!["array"],
    _ => Vec::new(),
  }
}

/// True when `value` is of the JSON schema type `t`.
fn fits(t: &str, value: &Value) -> bool {
  match t {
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
  }
}

/// True when `value` is of a type `schema` allows (any, when it names
/// none).
pub fn type_fits(schema: &Value, value: &Value) -> bool {
  let wanted = types(schema);
  wanted.is_empty() || wanted.iter().any(|t| fits(t, value))
}

/// The schema takes arguments it does not name.
fn open(schema: &Value) -> bool {
  matches!(
    &schema["additionalProperties"],
    Value::Bool(true) | Value::Object(_)
  )
}

fn required(schema: &Value) -> Vec<&str> {
  schema["required"]
    .as_array()
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .collect()
}

/// What is wrong with the arguments of a call, in the order the checks
/// found it: unknown arguments, missing ones, wrong types.
struct Findings {
  unknown: Vec<String>,
  missing: Vec<String>,
  wrong: Vec<String>,
  /// Arguments the tool knows among those given.
  known: usize,
}

fn findings(args: &Map<String, Value>, schema: &Value) -> Findings {
  let props = schema["properties"].as_object();
  let mut f = Findings {
    unknown: Vec::new(),
    missing: Vec::new(),
    wrong: Vec::new(),
    known: 0,
  };
  for (key, value) in args {
    match props.and_then(|p| p.get(key)) {
      None if props.is_some() && !open(schema) => f.unknown.push(key.clone()),
      None => {}
      Some(p) => {
        f.known += 1;
        if !type_fits(p, value) {
          f.wrong.push(format!(
            "`{key}` must be {}",
            type_name(p).unwrap_or_else(|| "something else".into())
          ));
        }
      }
    }
  }
  for r in required(schema) {
    if !args.contains_key(r) {
      f.missing.push(r.to_string());
    }
  }
  f
}

impl Findings {
  fn text(&self) -> Vec<String> {
    let mut out: Vec<String> = self
      .unknown
      .iter()
      .map(|k| format!("unknown argument `{k}`"))
      .collect();
    out.extend(self.missing.iter().map(|k| format!("`{k}` is missing")));
    out.extend(self.wrong.iter().cloned());
    out
  }
}

/// What is wrong with calling `name` with `args`, checked strictly (for
/// calls a model wrote as text, which chook only runs when they fit):
/// unknown arguments too, unless the schema takes any. `tools` are all
/// offered tools, with their schemas, for a hint when the arguments fit
/// another one.
pub fn problem(
  name: &str,
  args: &Value,
  schema: &Value,
  tools: &[(String, Value)],
) -> Option<String> {
  let Some(given) = args.as_object() else {
    return Some(format!(
      "the arguments of `{name}` must be an object. {}",
      describe(name, schema)
    ));
  };
  let found = findings(given, schema);
  let wrong = found.text();
  if wrong.is_empty() {
    return None;
  }
  Some(message(name, &wrong, args, schema, tools))
}

/// Why a call the model made must not run as it is, if so. Unlike
/// [`problem`] it lets an unknown argument pass next to known ones (the
/// tools ignore it, as they always did); it refuses arguments that are
/// not an object, missing required ones, values of the wrong type, and
/// arguments of which the tool knows none.
pub fn refusal(
  name: &str,
  args: &Value,
  schema: &Value,
  tools: &[(String, Value)],
) -> Option<String> {
  let given = match args {
    Value::Object(map) => map,
    Value::Null => &Map::new(),
    _ => {
      return Some(format!(
        "the arguments of `{name}` must be a JSON object. {}",
        describe(name, schema)
      ));
    }
  };
  let found = findings(given, schema);
  let strange = found.known == 0 && !found.unknown.is_empty();
  if found.missing.is_empty() && found.wrong.is_empty() && !strange {
    return None;
  }
  Some(message(name, &found.text(), args, schema, tools))
}

/// The problems, the tool's parameters with an example, and the other
/// tool the arguments fit, if exactly one does.
fn message(
  name: &str,
  wrong: &[String],
  args: &Value,
  schema: &Value,
  tools: &[(String, Value)],
) -> String {
  let mut text = format!("{}. {}", wrong.join(", "), describe(name, schema));
  let given = args.as_object().filter(|m| !m.is_empty());
  if let Some(given) = given {
    let fitting: Vec<&str> = tools
      .iter()
      .filter(|(n, s)| {
        let f = findings(given, s);
        n != name
          && f.unknown.is_empty()
          && f.missing.is_empty()
          && f.wrong.is_empty()
      })
      .map(|(n, _)| n.as_str())
      .collect();
    match fitting.as_slice() {
      [] => {}
      [other] => text.push_str(&format!(
        " These arguments are the ones `{other}` takes: if you meant \
         `{other}`, call it by that name."
      )),
      // A gateway may give a call the wrong name: say which tools the
      // arguments fit, without picking one.
      several if several.len() <= 4 => {
        let names: Vec<String> =
          several.iter().map(|n| format!("`{n}`")).collect();
        text.push_str(&format!(
          " These arguments fit {} instead: call the tool you meant by its \
           name.",
          names.join(", ")
        ));
      }
      _ => {}
    }
  }
  text
}

/// "`search` takes: query (string, required), path (string). Example:
/// {"query":"…"}"
pub fn describe(name: &str, schema: &Value) -> String {
  let args = parameters(schema);
  if args.is_empty() {
    return format!("`{name}` takes no arguments.");
  }
  format!(
    "`{name}` takes: {}. Example: {}",
    args.join(", "),
    example(schema)
  )
}

/// Each parameter with its type, whether it is required, its choices,
/// and the fields of a list of objects; the required ones first.
fn parameters(schema: &Value) -> Vec<String> {
  let required = required(schema);
  let mut props: Vec<(&String, &Value)> = schema["properties"]
    .as_object()
    .into_iter()
    .flatten()
    .collect();
  props.sort_by_key(|(key, _)| {
    required
      .iter()
      .position(|r| r == key)
      .unwrap_or(required.len())
  });
  props
    .into_iter()
    .map(|(key, p)| {
      let mut parts: Vec<String> = Vec::new();
      if let Some(t) = type_name(p) {
        parts.push(t);
      }
      if required.contains(&key.as_str()) {
        parts.push("required".into());
      }
      if let Some(choices) = choices(p) {
        parts.push(choices);
      }
      let item = &p["items"];
      if types(item).contains(&"object") {
        let fields = parameters(item);
        if !fields.is_empty() {
          parts.push(format!("each with: {}", fields.join(", ")));
        }
      }
      if parts.is_empty() {
        key.clone()
      } else {
        format!("{key} ({})", parts.join(", "))
      }
    })
    .collect()
}

/// "one of open, done", for a parameter with an `enum`.
fn choices(p: &Value) -> Option<String> {
  let list: Vec<String> = p["enum"]
    .as_array()?
    .iter()
    .map(|v| match v {
      Value::String(s) => s.clone(),
      other => other.to_string(),
    })
    .collect();
  (!list.is_empty()).then(|| format!("one of {}", list.join(", ")))
}

/// "string", "list of objects", "list of strings".
fn type_name(schema: &Value) -> Option<String> {
  let t = types(schema).into_iter().find(|t| *t != "null")?;
  if t == "array" {
    return Some(match types(&schema["items"]).first() {
      Some(&"object") => "list of objects".into(),
      Some(item) => format!("list of {item}s"),
      None => "list".into(),
    });
  }
  Some(t.to_string())
}

/// A minimal valid value for `schema`: the required arguments only, with
/// a placeholder or the first choice.
pub fn example(schema: &Value) -> Value {
  example_of(schema, None)
}

fn example_of(schema: &Value, key: Option<&str>) -> Value {
  if let Some(first) = schema["enum"].as_array().and_then(|e| e.first()) {
    return first.clone();
  }
  let placeholder = || Value::String(format!("<{}>", key.unwrap_or("text")));
  match types(schema).first().copied() {
    Some("object") => {
      let props = schema["properties"].as_object();
      let mut map = Map::new();
      for r in required(schema) {
        let sub = props.and_then(|p| p.get(r)).unwrap_or(&Value::Null);
        map.insert(r.to_string(), example_of(sub, Some(r)));
      }
      Value::Object(map)
    }
    Some("array") => Value::Array(vec![example_of(&schema["items"], key)]),
    Some("boolean") => Value::Bool(false),
    Some("integer" | "number") => json!(1),
    _ => placeholder(),
  }
}

#[cfg(test)]
mod tests;
