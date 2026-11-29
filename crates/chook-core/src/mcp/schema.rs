//! MCP tools for the model: their names and their input schemas in a
//! form both kinds of provider accept.
//!
//! MCP servers describe their tools' arguments in JSON Schema 2020-12 (or
//! an older draft they name), with everything the dialect has: `$ref`
//! into `$defs`, `oneOf` at the top, `type` lists, `const`, formats.
//! Providers take much less. The same tool list goes to whichever model
//! the session uses, so [`sanitize`] keeps only the subset that the
//! OpenAI chat completions API (and the gateways and Gemini's compatible
//! endpoint behind it) and the Claude Messages API both take:
//!
//! - the top is `{"type": "object", "properties": {...}}`, never
//!   `oneOf`/`anyOf`/`allOf`/`enum`/`not` (both refuse those there): the
//!   alternatives are merged into one object, with their required fields
//!   only where every alternative has them;
//! - local `$ref`s are inlined and `$defs`/`definitions` dropped; a
//!   recursive reference becomes an object without properties;
//! - `oneOf` becomes `anyOf`, `allOf` is merged, `const` becomes a
//!   one-value `enum`, a `type` list becomes its type without `null` (or
//!   an `anyOf` of the types);
//! - an array gets `items` (OpenAI refuses arrays without);
//! - `required` names only properties that exist;
//! - keywords outside the subset (`$schema`, `$id`, `format`, `default`,
//!   `examples`, `pattern` flags, `if`/`then`/`else`, ...) go; a format, a
//!   default and the examples are kept for the model in the description;
//! - depth and size are bounded (MCP asks clients to bound composition
//!   keywords anyway).
//!
//! [`check_portable`] states those rules as a test of the result.

use std::collections::BTreeSet;

use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// Keywords kept as they are (after their values are sanitized).
const KEPT: &[&str] = &[
  "type",
  "description",
  "properties",
  "required",
  "items",
  "enum",
  "anyOf",
  "minimum",
  "maximum",
  "minLength",
  "maxLength",
  "minItems",
  "maxItems",
  "pattern",
  "additionalProperties",
];
/// Types JSON Schema has.
const TYPES: &[&str] = &[
  "object", "array", "string", "number", "integer", "boolean", "null",
];
/// Deepest nesting kept; below, a schema becomes `{}` plus a note.
const MAX_DEPTH: usize = 12;
/// Most subschemas of one tool's schema.
const MAX_NODES: usize = 2000;
/// Longest description kept.
const DESCRIPTION_MAX: usize = 2048;
/// Longest tool name both providers take.
pub const NAME_MAX: usize = 64;

/// The name the model sees for `tool` of the server with `key`:
/// `mcp__<key>__<tool>`, only `[A-Za-z0-9_-]`, at most [`NAME_MAX`]
/// characters (cut with a hash of the whole when longer), unique among
/// `taken`.
pub fn tool_name(key: &str, tool: &str, taken: &BTreeSet<String>) -> String {
  let clean: String = tool
    .chars()
    .map(|c| {
      if c.is_ascii_alphanumeric() || c == '_' || c == '-' {
        c
      } else {
        '_'
      }
    })
    .collect();
  let full = format!("mcp__{key}__{clean}");
  let mut name = if full.len() <= NAME_MAX {
    full.clone()
  } else {
    let hash = short_hash(&format!("{key}\0{tool}"));
    format!("{}_{hash}", &full[..NAME_MAX - hash.len() - 1])
  };
  let mut n = 2;
  while taken.contains(&name) {
    let suffix = format!("_{n}");
    let base = &full[..full.len().min(NAME_MAX - suffix.len())];
    name = format!("{base}{suffix}");
    n += 1;
  }
  name
}

fn short_hash(text: &str) -> String {
  let d = Sha256::digest(text.as_bytes());
  d.iter().take(3).map(|b| format!("{b:02x}")).collect()
}

/// A copy of `schema` that both providers accept (see the module docs).
pub fn sanitize(schema: &Value) -> Value {
  let mut s = Sanitizer {
    root: schema,
    nodes: 0,
    refs: Vec::new(),
  };
  let mut top = s.node(schema, 0);
  // The top must be one object.
  let mut obj = match top.as_object_mut() {
    Some(o) => std::mem::take(o),
    None => Map::new(),
  };
  if let Some(Value::Array(alts)) = obj.remove("anyOf") {
    merge_alternatives(&mut obj, &alts);
  }
  obj.remove("enum");
  obj.insert("type".into(), json!("object"));
  if !obj.get("properties").is_some_and(Value::is_object) {
    obj.insert("properties".into(), json!({}));
  }
  fix_required(&mut obj);
  Value::Object(obj)
}

/// Folds the alternatives of a top-level `anyOf` into one object: every
/// property of any of them; required only what all of them require.
fn merge_alternatives(obj: &mut Map<String, Value>, alts: &[Value]) {
  let mut props = obj
    .remove("properties")
    .and_then(|p| p.as_object().cloned())
    .unwrap_or_default();
  let mut required: Option<BTreeSet<String>> = None;
  let mut notes = Vec::new();
  for (i, alt) in alts.iter().enumerate() {
    let Some(a) = alt.as_object() else { continue };
    if let Some(p) = a.get("properties").and_then(Value::as_object) {
      for (k, v) in p {
        props.entry(k.clone()).or_insert_with(|| v.clone());
      }
    }
    let req: BTreeSet<String> = a
      .get("required")
      .and_then(Value::as_array)
      .into_iter()
      .flatten()
      .filter_map(|v| v.as_str().map(str::to_string))
      .collect();
    if !req.is_empty() {
      let list: Vec<&str> = req.iter().map(String::as_str).collect();
      notes.push(format!("form {}: {}", i + 1, list.join(", ")));
    }
    required = Some(match required {
      None => req,
      Some(r) => r.intersection(&req).cloned().collect(),
    });
  }
  let mut req: Vec<Value> = obj
    .remove("required")
    .and_then(|r| r.as_array().cloned())
    .unwrap_or_default();
  for r in required.unwrap_or_default() {
    if !req.iter().any(|v| v.as_str() == Some(&r)) {
      req.push(json!(r));
    }
  }
  if !req.is_empty() {
    obj.insert("required".into(), Value::Array(req));
  }
  obj.insert("properties".into(), Value::Object(props));
  if notes.len() > 1 {
    add_note(
      obj,
      &format!(
        "Give the fields of one of these forms: {}.",
        notes.join("; ")
      ),
    );
  }
}

/// `required` without duplicates and only with existing properties.
fn fix_required(obj: &mut Map<String, Value>) {
  let names: BTreeSet<String> = obj
    .get("properties")
    .and_then(Value::as_object)
    .map(|p| p.keys().cloned().collect())
    .unwrap_or_default();
  let Some(Value::Array(list)) = obj.remove("required") else {
    return;
  };
  let mut kept: Vec<Value> = Vec::new();
  for v in list {
    if let Some(n) = v.as_str()
      && names.contains(n)
      && !kept.iter().any(|k| k.as_str() == Some(n))
    {
      kept.push(v);
    }
  }
  if !kept.is_empty() {
    obj.insert("required".into(), Value::Array(kept));
  }
}

fn add_note(obj: &mut Map<String, Value>, note: &str) {
  let text = match obj.get("description").and_then(Value::as_str) {
    Some(d) if !d.trim().is_empty() => format!("{} {note}", d.trim_end()),
    _ => note.to_string(),
  };
  obj.insert("description".into(), json!(clip(&text, DESCRIPTION_MAX)));
}

fn clip(s: &str, max: usize) -> String {
  match s.char_indices().nth(max) {
    Some((i, _)) => format!("{}…", &s[..i]),
    None => s.to_string(),
  }
}

struct Sanitizer<'a> {
  root: &'a Value,
  nodes: usize,
  /// The `$ref`s being inlined, to stop at recursion.
  refs: Vec<String>,
}

impl Sanitizer<'_> {
  fn node(&mut self, schema: &Value, depth: usize) -> Value {
    self.nodes += 1;
    let obj = match schema {
      // `true` accepts anything, `false` nothing: neither has a portable
      // form, and an empty schema is the closest.
      Value::Bool(_) => return json!({}),
      Value::Object(o) => o,
      _ => return json!({}),
    };
    if depth > MAX_DEPTH || self.nodes > MAX_NODES {
      let mut out = Map::new();
      add_note(&mut out, "(details left out: the schema is too deep)");
      return Value::Object(out);
    }
    if let Some(r) = obj.get("$ref").and_then(Value::as_str) {
      return self.reference(r, obj, depth);
    }
    let mut out = Map::new();
    let mut notes: Vec<String> = Vec::new();
    // Composition first: allOf is merged into this schema, oneOf is
    // anyOf.
    let mut base = obj.clone();
    if let Some(Value::Array(all)) = base.remove("allOf") {
      for part in all {
        let part = self.node(&part, depth + 1);
        if let Value::Object(p) = part {
          merge_into(&mut base, p);
        }
      }
    }
    let alts = match (base.remove("anyOf"), base.remove("oneOf")) {
      (Some(Value::Array(mut a)), Some(Value::Array(b))) => {
        a.extend(b);
        Some(a)
      }
      (Some(Value::Array(a)), _) | (_, Some(Value::Array(a))) => Some(a),
      _ => None,
    };
    for (k, v) in &base {
      match k.as_str() {
        "type" => {
          if let Some(t) = self.types(v, &mut out) {
            out.insert("type".into(), json!(t));
          }
        }
        "properties" => {
          let mut props = Map::new();
          if let Some(p) = v.as_object() {
            for (name, sub) in p {
              props.insert(name.clone(), self.node(sub, depth + 1));
            }
          }
          out.insert("properties".into(), Value::Object(props));
        }
        "items" => {
          // A list of schemas (tuple validation, draft 7) has no portable
          // form; the first is the best guess.
          let item = match v {
            Value::Array(list) => list.first().cloned().unwrap_or(json!({})),
            other => other.clone(),
          };
          out.insert("items".into(), self.node(&item, depth + 1));
        }
        "prefixItems" if !base.contains_key("items") => {
          let first = v
            .as_array()
            .and_then(|l| l.first())
            .cloned()
            .unwrap_or_default();
          out.insert("items".into(), self.node(&first, depth + 1));
        }
        "additionalProperties" => match v {
          Value::Bool(b) => {
            out.insert(k.clone(), json!(b));
          }
          // A schema here means "more properties of this kind": the
          // kind goes into the description.
          Value::Object(o) => {
            if let Some(t) = o.get("type").and_then(Value::as_str) {
              notes.push(format!("(any keys, each value a {t})"));
            }
          }
          _ => {}
        },
        "enum" => {
          if let Value::Array(values) = v {
            let kept: Vec<Value> =
              values.iter().filter(|x| !x.is_null()).cloned().collect();
            if !kept.is_empty() {
              out.insert("enum".into(), Value::Array(kept));
            }
          }
        }
        "const" if !v.is_null() => {
          out.insert("enum".into(), json!([v]));
        }
        "required" => {
          if let Value::Array(list) = v {
            let names: Vec<Value> =
              list.iter().filter(|x| x.is_string()).cloned().collect();
            out.insert("required".into(), Value::Array(names));
          }
        }
        "description" => {
          if let Some(d) = v.as_str() {
            out.insert(k.clone(), json!(clip(d, DESCRIPTION_MAX)));
          }
        }
        "title" if !base.contains_key("description") => {
          if let Some(t) = v.as_str() {
            out.insert("description".into(), json!(clip(t, 200)));
          }
        }
        "format" => {
          if let Some(f) = v.as_str() {
            notes.push(format!("(format: {f})"));
          }
        }
        "default" if !v.is_null() => {
          let text = serde_json::to_string(v).unwrap_or_default();
          notes.push(format!("(default: {})", clip(&text, 100)));
        }
        "examples" => {
          if let Some(first) = v.as_array().and_then(|l| l.first()) {
            let text = serde_json::to_string(first).unwrap_or_default();
            notes.push(format!("(example: {})", clip(&text, 100)));
          }
        }
        "minimum" | "maximum" | "minLength" | "maxLength" | "minItems"
        | "maxItems" => {
          if v.is_number() {
            out.insert(k.clone(), v.clone());
          }
        }
        "exclusiveMinimum" | "exclusiveMaximum" => {
          // Draft 4 has booleans here; 2020-12 numbers.
          if let Some(n) = v.as_f64() {
            let what = if k == "exclusiveMinimum" {
              "more than"
            } else {
              "less than"
            };
            notes.push(format!("({what} {n})"));
          }
        }
        "pattern" => {
          if let Some(p) = v.as_str()
            && p.len() <= 500
          {
            out.insert(k.clone(), json!(p));
          }
        }
        _ => {}
      }
    }
    if let Some(alts) = alts {
      let list: Vec<Value> =
        alts.iter().map(|a| self.node(a, depth + 1)).collect();
      // `null` alternatives are what `anyOf: [{...}, {type: null}]`
      // (an optional value) says; leaving the field out says the same.
      let list: Vec<Value> = list
        .into_iter()
        .filter(|a| a.get("type").and_then(Value::as_str) != Some("null"))
        .collect();
      match list.len() {
        0 => {}
        1 if out.get("type").is_none() => {
          if let Value::Object(only) = list.into_iter().next().unwrap() {
            for (k, v) in only {
              out.entry(k).or_insert(v);
            }
          }
        }
        _ => {
          out.insert("anyOf".into(), Value::Array(list));
        }
      }
    }
    // An enum without a type gets the type of its values.
    if !out.contains_key("type")
      && !out.contains_key("anyOf")
      && let Some(Value::Array(values)) = out.get("enum")
    {
      let kind = |v: &Value| match v {
        Value::String(_) => "string",
        Value::Bool(_) => "boolean",
        Value::Number(n) if n.is_i64() || n.is_u64() => "integer",
        Value::Number(_) => "number",
        _ => "",
      };
      let first = values.first().map(kind).unwrap_or("");
      if !first.is_empty() && values.iter().all(|v| kind(v) == first) {
        out.insert("type".into(), json!(first));
      }
    }
    // Arrays need items; objects their properties' required list fixed.
    if out.get("type").and_then(Value::as_str) == Some("array")
      && !out.contains_key("items")
    {
      out.insert("items".into(), json!({}));
    }
    if out.get("type").and_then(Value::as_str) == Some("object")
      || out.contains_key("properties")
    {
      fix_required(&mut out);
    } else {
      out.remove("required");
    }
    if !notes.is_empty() {
      add_note(&mut out, &notes.join(" "));
    }
    out.retain(|k, _| KEPT.contains(&k.as_str()));
    Value::Object(out)
  }

  /// `type`, which may be a list: the one type, `null` left out; several
  /// become an `anyOf` (written into `out`) and no `type`.
  fn types(&self, v: &Value, out: &mut Map<String, Value>) -> Option<String> {
    let list: Vec<&str> = match v {
      Value::String(s) => vec![s.as_str()],
      Value::Array(l) => l.iter().filter_map(Value::as_str).collect(),
      _ => Vec::new(),
    };
    let list: Vec<&str> = list
      .into_iter()
      .filter(|t| TYPES.contains(t) && *t != "null")
      .collect();
    match list.as_slice() {
      [] => match v {
        Value::String(s) if s == "null" => Some("null".into()),
        _ => None,
      },
      [one] => Some(one.to_string()),
      many => {
        let alts: Vec<Value> =
          many.iter().map(|t| json!({ "type": t })).collect();
        out.insert("anyOf".into(), Value::Array(alts));
        None
      }
    }
  }

  /// A `$ref`: local ones (`#/$defs/X`, `#/definitions/X`, `#`) are
  /// inlined, with the referring schema's own description winning;
  /// anything else (another document, a network address, which MCP
  /// forbids fetching) becomes an empty schema with a note.
  fn reference(
    &mut self,
    r: &str,
    obj: &Map<String, Value>,
    depth: usize,
  ) -> Value {
    let target = r
      .strip_prefix('#')
      .and_then(|pointer| self.root.pointer(&unescape_pointer(pointer)));
    let mut out = match target {
      Some(_) if self.refs.iter().any(|x| x == r) => {
        let mut o = Map::new();
        o.insert("type".into(), json!("object"));
        add_note(&mut o, "(the same structure again, nested)");
        Value::Object(o)
      }
      Some(t) => {
        self.refs.push(r.to_string());
        let t = t.clone();
        let v = self.node(&t, depth + 1);
        self.refs.pop();
        v
      }
      None => {
        let mut o = Map::new();
        add_note(&mut o, "(its structure is not described)");
        Value::Object(o)
      }
    };
    if let (Some(d), Some(o)) = (
      obj.get("description").and_then(Value::as_str),
      out.as_object_mut(),
    ) {
      o.insert("description".into(), json!(clip(d, DESCRIPTION_MAX)));
    }
    out
  }
}

/// JSON pointer escapes stay; percent-encoding of a URI fragment is
/// undone.
fn unescape_pointer(p: &str) -> String {
  let bytes = p.as_bytes();
  let mut out = Vec::with_capacity(bytes.len());
  let mut i = 0;
  while i < bytes.len() {
    if bytes[i] == b'%'
      && i + 2 < bytes.len()
      && let Some(b) = std::str::from_utf8(&bytes[i + 1..i + 3])
        .ok()
        .and_then(|h| u8::from_str_radix(h, 16).ok())
    {
      out.push(b);
      i += 3;
      continue;
    }
    out.push(bytes[i]);
    i += 1;
  }
  String::from_utf8_lossy(&out).into_owned()
}

/// `part`'s keywords into `base`: properties joined, required lists
/// joined, anything else only where `base` has none.
fn merge_into(base: &mut Map<String, Value>, part: Map<String, Value>) {
  for (k, v) in part {
    match (k.as_str(), base.get_mut(&k)) {
      ("properties", Some(Value::Object(mine))) => {
        if let Value::Object(theirs) = v {
          for (pk, pv) in theirs {
            mine.entry(pk).or_insert(pv);
          }
        }
      }
      ("required", Some(Value::Array(mine))) => {
        if let Value::Array(theirs) = v {
          for r in theirs {
            if !mine.contains(&r) {
              mine.push(r);
            }
          }
        }
      }
      (_, Some(_)) => {}
      (_, None) => {
        base.insert(k, v);
      }
    }
  }
}

/// Whether `schema` keeps to what both providers accept: the rules of the
/// module docs. The error names the first problem and where.
pub fn check_portable(schema: &Value) -> Result<(), String> {
  let obj = schema.as_object().ok_or("the schema is not an object")?;
  if obj.get("type").and_then(Value::as_str) != Some("object") {
    return Err("the top is not type object".into());
  }
  for k in ["anyOf", "oneOf", "allOf", "enum", "not"] {
    if obj.contains_key(k) {
      return Err(format!("`{k}` at the top"));
    }
  }
  if !obj.get("properties").is_some_and(Value::is_object) {
    return Err("the top has no properties".into());
  }
  check_node(schema, "#", 0)
}

fn check_node(v: &Value, at: &str, depth: usize) -> Result<(), String> {
  let obj = v
    .as_object()
    .ok_or_else(|| format!("{at}: not an object"))?;
  if depth > MAX_DEPTH + 2 {
    return Err(format!("{at}: nested too deep"));
  }
  for k in obj.keys() {
    if !KEPT.contains(&k.as_str()) {
      return Err(format!("{at}: keyword `{k}`"));
    }
  }
  if let Some(t) = obj.get("type") {
    match t.as_str() {
      Some(s) if TYPES.contains(&s) => {}
      _ => return Err(format!("{at}: type {t} is not a single type")),
    }
    if t == "array" && !obj.contains_key("items") {
      return Err(format!("{at}: an array without items"));
    }
  }
  if let Some(ap) = obj.get("additionalProperties")
    && !ap.is_boolean()
  {
    return Err(format!("{at}: additionalProperties is not a boolean"));
  }
  if let Some(req) = obj.get("required") {
    let props = obj.get("properties").and_then(Value::as_object);
    for r in req.as_array().ok_or(format!("{at}: required is no list"))? {
      let name = r.as_str().ok_or(format!("{at}: required {r}"))?;
      if !props.is_some_and(|p| p.contains_key(name)) {
        return Err(format!("{at}: required `{name}` is not a property"));
      }
    }
  }
  if let Some(e) = obj.get("enum") {
    let list = e.as_array().ok_or(format!("{at}: enum is no list"))?;
    if list.is_empty() || list.iter().any(Value::is_null) {
      return Err(format!("{at}: enum empty or with null"));
    }
  }
  if let Some(p) = obj.get("properties") {
    let p = p.as_object().ok_or(format!("{at}: properties"))?;
    for (k, sub) in p {
      check_node(sub, &format!("{at}/properties/{k}"), depth + 1)?;
    }
  }
  if let Some(i) = obj.get("items") {
    check_node(i, &format!("{at}/items"), depth + 1)?;
  }
  if let Some(a) = obj.get("anyOf") {
    for (n, sub) in a
      .as_array()
      .ok_or(format!("{at}: anyOf"))?
      .iter()
      .enumerate()
    {
      check_node(sub, &format!("{at}/anyOf/{n}"), depth + 1)?;
    }
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  /// The schemas in testdata/mcp-schemas.json (shapes real servers send:
  /// zod-to-json-schema, pydantic, hand-written ones) and what
  /// [`sanitize`] makes of them, in testdata/mcp-schemas.golden.json.
  /// `CHOOK_BLESS=1` writes the golden file anew.
  #[test]
  fn schemas_are_sanitized_as_the_golden_file_says() {
    let dir =
      std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/testdata");
    let input: Value = serde_json::from_str(
      &std::fs::read_to_string(dir.join("mcp-schemas.json")).unwrap(),
    )
    .unwrap();
    let mut got = Map::new();
    for (name, schema) in input.as_object().unwrap() {
      let clean = sanitize(schema);
      if let Err(e) = check_portable(&clean) {
        panic!("{name}: not portable: {e}\n{clean:#}");
      }
      got.insert(name.clone(), clean);
    }
    let got = serde_json::to_string_pretty(&Value::Object(got)).unwrap() + "\n";
    let golden = dir.join("mcp-schemas.golden.json");
    if std::env::var_os("CHOOK_BLESS").is_some() {
      std::fs::write(&golden, &got).unwrap();
    }
    let want = std::fs::read_to_string(&golden).unwrap_or_default();
    assert_eq!(got, want, "run with CHOOK_BLESS=1 after checking the diff");
  }

  #[test]
  fn every_input_schema_is_refused_by_the_checker_as_it_comes() {
    // The inputs are chosen to need sanitizing: each breaks a rule.
    let dir =
      std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/testdata");
    let input: Value = serde_json::from_str(
      &std::fs::read_to_string(dir.join("mcp-schemas.json")).unwrap(),
    )
    .unwrap();
    for (name, schema) in input.as_object().unwrap() {
      assert!(check_portable(schema).is_err(), "{name} passes as it is");
    }
  }

  #[test]
  fn names_are_prefixed_clean_short_and_unique() {
    let mut taken = BTreeSet::new();
    let n = tool_name("github", "get_issue", &taken);
    assert_eq!(n, "mcp__github__get_issue");
    taken.insert(n);
    assert_eq!(tool_name("fs", "dir.list", &taken), "mcp__fs__dir_list");
    let long = "x".repeat(100);
    let a = tool_name("srv", &long, &taken);
    assert_eq!(a.len(), NAME_MAX);
    let b = tool_name("srv", &format!("{long}y"), &taken);
    assert_ne!(a, b, "different tools, different names");
    assert_eq!(
      tool_name("github", "get_issue", &taken),
      "mcp__github__get_issue_2"
    );
    for name in [&a, &b] {
      assert!(
        name
          .chars()
          .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
      );
    }
  }

  #[test]
  fn an_empty_or_odd_schema_becomes_an_empty_object() {
    for s in [
      json!(null),
      json!(true),
      json!({}),
      json!({"type": "string"}),
    ] {
      let clean = sanitize(&s);
      assert_eq!(clean, json!({"type": "object", "properties": {}}), "{s}");
    }
  }
}
