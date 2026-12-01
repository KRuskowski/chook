//! Tool calls written as Python function calls, the way Llama models
//! write them when the server does not turn them into real calls:
//!
//! ```text
//! [search(path="include", query="VERSION", case_insensitive=True)]
//! ```
//!
//! Llama 4 also puts a single call in parentheses:
//! `(search(query="VERSION"))`.
//!
//! An answer counts as such calls only when it is nothing else: calls of
//! offered tools with keyword arguments, one or more per line, each line
//! a call, a call in parentheses or a bracketed list of calls, maybe
//! inside a code fence. Prose
//! that mentions `search(...)` is left alone.
//!
//! [`Pythonic`] takes the text as it streams in. While the answer so far
//! could still be such calls it holds the text back; as soon as it
//! cannot, everything goes on as text, and so does the rest.

use serde_json::{Map, Number, Value};

/// One call: the tool's name and its arguments as a JSON object.
pub type Call = (String, Value);

#[derive(Debug, Default)]
pub struct Pythonic {
  /// The offered tools' names.
  names: Vec<String>,
  /// Text held back while it could be calls.
  held: String,
  /// The answer is known to be text.
  text: bool,
}

/// Why the text is not (yet) calls.
#[derive(Debug, PartialEq)]
enum Fail {
  /// It ended where more could follow.
  Short,
  /// It cannot be calls.
  No,
}

type Parsed<T> = Result<T, Fail>;

impl Pythonic {
  pub fn new(names: Vec<String>) -> Pythonic {
    Pythonic {
      names,
      ..Pythonic::default()
    }
  }

  /// Takes more text; returns the text that is known to be text.
  pub fn push(&mut self, text: &str) -> String {
    if self.text || self.names.is_empty() {
      return text.to_string();
    }
    self.held.push_str(text);
    if parse_calls(&self.held, &self.names) == Err(Fail::No) {
      self.text = true;
      return std::mem::take(&mut self.held);
    }
    String::new()
  }

  /// What is held back, as text: the answer is known not to be calls.
  pub fn take_text(&mut self) -> String {
    self.text = true;
    std::mem::take(&mut self.held)
  }

  /// The end of the answer: the calls, if the held text is calls, else
  /// the held text.
  pub fn finish(&mut self) -> Result<Vec<Call>, String> {
    let held = std::mem::take(&mut self.held);
    match parse_calls(&held, &self.names) {
      Ok(calls) if !calls.is_empty() => Ok(calls),
      _ => Err(held),
    }
  }
}

/// The calls of the tools `names` that `text` is, if it is nothing else.
pub fn calls_in(text: &str, names: &[String]) -> Option<Vec<Call>> {
  parse_calls(text, names).ok().filter(|c| !c.is_empty())
}

/// `text` as one Python (or JSON) list or dict, e.g. a list a model sent
/// as a string: `[{'title': 'Build', 'state': 'open'}]`.
pub fn literal(text: &str) -> Option<Value> {
  let mut p = Parser {
    s: text.as_bytes(),
    i: 0,
    names: &[],
  };
  p.space(true);
  if !matches!(p.peek(), Some(b'[' | b'{')) {
    return None;
  }
  let value = p.value().ok()?;
  p.space(true);
  p.peek().is_none().then_some(value)
}

/// Parses a whole answer as calls of the tools `names`.
fn parse_calls(text: &str, names: &[String]) -> Parsed<Vec<Call>> {
  let mut p = Parser {
    s: text.as_bytes(),
    i: 0,
    names,
  };
  p.calls()
}

struct Parser<'a> {
  s: &'a [u8],
  i: usize,
  names: &'a [String],
}

impl Parser<'_> {
  fn peek(&self) -> Option<u8> {
    self.s.get(self.i).copied()
  }

  fn rest(&self) -> &[u8] {
    &self.s[self.i..]
  }

  /// Skips spaces and tabs (and newlines when `lines`).
  fn space(&mut self, lines: bool) {
    while let Some(b) = self.peek() {
      if b == b' ' || b == b'\t' || b == b'\r' || (lines && b == b'\n') {
        self.i += 1;
      } else {
        break;
      }
    }
  }

  /// `literal` next, or the text ends inside it.
  fn expect(&mut self, literal: &[u8]) -> Parsed<()> {
    let rest = self.rest();
    if rest.starts_with(literal) {
      self.i += literal.len();
      Ok(())
    } else if literal.starts_with(rest) {
      Err(Fail::Short)
    } else {
      Err(Fail::No)
    }
  }

  /// The whole text: an optional code fence around lines of calls.
  fn calls(&mut self) -> Parsed<Vec<Call>> {
    let mut calls = Vec::new();
    self.space(true);
    let fenced = self.peek() == Some(b'`');
    if fenced {
      self.expect(b"```")?;
      // The fence's language, then the end of its line.
      while let Some(b) = self.peek() {
        if b == b'\n' {
          break;
        }
        if !b.is_ascii_alphanumeric() && b != b' ' {
          return Err(Fail::No);
        }
        self.i += 1;
      }
    }
    loop {
      self.space(true);
      match self.peek() {
        None if fenced || calls.is_empty() => return Err(Fail::Short),
        None => return Ok(calls),
        Some(b'`') if fenced => {
          self.expect(b"```")?;
          self.space(true);
          return match self.peek() {
            None if !calls.is_empty() => Ok(calls),
            None => Err(Fail::No),
            Some(_) => Err(Fail::No),
          };
        }
        Some(b'[') => {
          self.i += 1;
          loop {
            self.space(true);
            calls.push(self.call()?);
            self.space(true);
            match self.peek() {
              None => return Err(Fail::Short),
              Some(b',') => self.i += 1,
              Some(b']') => {
                self.i += 1;
                break;
              }
              Some(_) => return Err(Fail::No),
            }
            // A trailing comma before the bracket.
            self.space(true);
            if self.peek() == Some(b']') {
              self.i += 1;
              break;
            }
          }
        }
        // Llama 4 puts a call in parentheses: `(search(query="x"))`.
        Some(b'(') => {
          self.i += 1;
          self.space(true);
          calls.push(self.call()?);
          self.space(true);
          self.expect(b")")?;
        }
        Some(_) => calls.push(self.call()?),
      }
      // Calls on one line may be separated by commas or semicolons.
      self.space(false);
      if let Some(b',' | b';') = self.peek() {
        self.i += 1;
        continue;
      }
      match self.peek() {
        None | Some(b'\n') => {}
        Some(b'`') if fenced => {}
        Some(_) => return Err(Fail::No),
      }
    }
  }

  fn ident(&mut self) -> Parsed<String> {
    let start = self.i;
    while let Some(b) = self.peek() {
      if b.is_ascii_alphanumeric() || b == b'_' || (b == b'.' && self.i > start)
      {
        self.i += 1;
      } else {
        break;
      }
    }
    if self.i == start {
      return Err(if self.peek().is_none() {
        Fail::Short
      } else {
        Fail::No
      });
    }
    Ok(String::from_utf8_lossy(&self.s[start..self.i]).into_owned())
  }

  /// `name(key=value, ...)` for an offered tool.
  fn call(&mut self) -> Parsed<Call> {
    let name = self.ident()?;
    // A name cut short must be the start of an offered one.
    if self.peek().is_none() {
      let bare = name.strip_prefix("functions.").unwrap_or(&name);
      let started = "functions.".starts_with(&name)
        || self.names.iter().any(|n| n.starts_with(bare));
      return if started {
        Err(Fail::Short)
      } else {
        Err(Fail::No)
      };
    }
    let name = name.strip_prefix("functions.").unwrap_or(&name).to_string();
    if !self.names.contains(&name) {
      return Err(Fail::No);
    }
    self.expect(b"(")?;
    let mut args = Map::new();
    loop {
      self.space(true);
      match self.peek() {
        None => return Err(Fail::Short),
        Some(b')') => {
          self.i += 1;
          return Ok((name, Value::Object(args)));
        }
        Some(_) => {}
      }
      let key = self.ident()?;
      self.space(true);
      self.expect(b"=")?;
      self.space(true);
      let value = self.value()?;
      args.insert(key, value);
      self.space(true);
      match self.peek() {
        None => return Err(Fail::Short),
        Some(b',') => self.i += 1,
        Some(b')') => {}
        Some(_) => return Err(Fail::No),
      }
    }
  }

  /// A Python (or JSON) literal.
  fn value(&mut self) -> Parsed<Value> {
    match self.peek() {
      None => Err(Fail::Short),
      Some(b'"' | b'\'') => self.string().map(Value::String),
      Some(b'[' | b'(') => {
        let close = if self.peek() == Some(b'[') {
          b']'
        } else {
          b')'
        };
        self.i += 1;
        let mut items = Vec::new();
        loop {
          self.space(true);
          match self.peek() {
            None => return Err(Fail::Short),
            Some(b) if b == close => {
              self.i += 1;
              return Ok(Value::Array(items));
            }
            Some(_) => {}
          }
          items.push(self.value()?);
          self.space(true);
          match self.peek() {
            None => return Err(Fail::Short),
            Some(b',') => self.i += 1,
            Some(b) if b == close => {}
            Some(_) => return Err(Fail::No),
          }
        }
      }
      Some(b'{') => {
        self.i += 1;
        let mut map = Map::new();
        loop {
          self.space(true);
          match self.peek() {
            None => return Err(Fail::Short),
            Some(b'}') => {
              self.i += 1;
              return Ok(Value::Object(map));
            }
            Some(_) => {}
          }
          let key = match self.peek() {
            Some(b'"' | b'\'') => self.string()?,
            _ => self.ident()?,
          };
          self.space(true);
          self.expect(b":")?;
          self.space(true);
          map.insert(key, self.value()?);
          self.space(true);
          match self.peek() {
            None => return Err(Fail::Short),
            Some(b',') => self.i += 1,
            Some(b'}') => {}
            Some(_) => return Err(Fail::No),
          }
        }
      }
      Some(b'-' | b'+' | b'0'..=b'9') => self.number(),
      Some(_) => {
        let word = self.ident()?;
        if self.peek().is_none() {
          // `Tr` may become `True`.
          return Err(Fail::Short);
        }
        match word.as_str() {
          "True" | "true" => Ok(Value::Bool(true)),
          "False" | "false" => Ok(Value::Bool(false)),
          "None" | "null" | "none" => Ok(Value::Null),
          _ => Err(Fail::No),
        }
      }
    }
  }

  fn number(&mut self) -> Parsed<Value> {
    let start = self.i;
    if let Some(b'-' | b'+') = self.peek() {
      self.i += 1;
    }
    while let Some(b) = self.peek() {
      let sign_after_e = (b == b'-' || b == b'+')
        && matches!(self.s.get(self.i - 1), Some(b'e' | b'E'));
      if b.is_ascii_digit()
        || b == b'.'
        || b == b'e'
        || b == b'E'
        || sign_after_e
      {
        self.i += 1;
      } else {
        break;
      }
    }
    if self.peek().is_none() {
      return Err(Fail::Short);
    }
    let text = std::str::from_utf8(&self.s[start..self.i]).unwrap_or("");
    let text = text.strip_prefix('+').unwrap_or(text);
    if let Ok(n) = text.parse::<i64>() {
      return Ok(Value::Number(n.into()));
    }
    text
      .parse::<f64>()
      .ok()
      .and_then(Number::from_f64)
      .map(Value::Number)
      .ok_or(Fail::No)
  }

  /// A string in single, double or triple quotes, with Python's escapes.
  fn string(&mut self) -> Parsed<String> {
    let q = self.s[self.i];
    let triple = self.rest().starts_with(&[q, q, q]);
    let quote_len = if triple { 3 } else { 1 };
    self.i += quote_len;
    let mut out: Vec<u8> = Vec::new();
    loop {
      let Some(b) = self.peek() else {
        return Err(Fail::Short);
      };
      if b == q && (!triple || self.rest().starts_with(&[q, q, q])) {
        self.i += quote_len;
        return Ok(String::from_utf8_lossy(&out).into_owned());
      }
      if b == b'\n' && !triple {
        return Err(Fail::No);
      }
      if b != b'\\' {
        out.push(b);
        self.i += 1;
        continue;
      }
      let Some(e) = self.s.get(self.i + 1).copied() else {
        return Err(Fail::Short);
      };
      self.i += 2;
      match e {
        b'n' => out.push(b'\n'),
        b't' => out.push(b'\t'),
        b'r' => out.push(b'\r'),
        b'0' => out.push(0),
        b'\\' | b'\'' | b'"' | b'/' => out.push(e),
        b'\n' => {}
        b'x' | b'u' | b'U' => {
          let n = match e {
            b'x' => 2,
            b'u' => 4,
            _ => 8,
          };
          let Some(hex) = self.s.get(self.i..self.i + n) else {
            return Err(Fail::Short);
          };
          let code = std::str::from_utf8(hex)
            .ok()
            .and_then(|h| u32::from_str_radix(h, 16).ok())
            .ok_or(Fail::No)?;
          let c = char::from_u32(code).ok_or(Fail::No)?;
          let mut buf = [0u8; 4];
          out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
          self.i += n;
        }
        // Unknown escapes stay as they are, as in Python.
        _ => {
          out.push(b'\\');
          out.push(e);
        }
      }
    }
  }
}
