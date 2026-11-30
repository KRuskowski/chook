//! The special tokens of gpt-oss and Llama models, as they show up in the
//! text of an answer when the server did not take them apart.
//!
//! gpt-oss writes OpenAI's "harmony" format:
//!
//! ```text
//! <|start|>assistant<|channel|>commentary to=functions.search json
//! <|message|>{"query": "VERSION"}<|call|>
//! ```
//!
//! Each message has a header (role, `<|channel|>` and its name, maybe a
//! recipient `to=functions.NAME` and a content type) and, after
//! `<|message|>`, a body that ends with `<|end|>`, `<|call|>` or
//! `<|return|>` (or where the next message starts). A body addressed to
//! a recipient is a tool call; the `analysis` channel is reasoning; the
//! `final` and `commentary` channels are text for the user. Text outside
//! any message is text too.
//!
//! Llama models put tool calls between `<|python_start|>` and
//! `<|python_end|>` (Llama 3: after `<|python_tag|>`), end a message
//! with `<|eom|>` or `<|eot|>`, and sometimes go on to write a message
//! the model should never write, behind `<|header_start|>ROLE
//! <|header_end|>`: a made-up tool result, or the answer once more. What
//! follows such a header or the end of the message is kept apart as the
//! [`Piece::Tail`].
//!
//! [`Tokens`] takes the text as it streams in. Until a token is seen it
//! passes everything on and holds back only what could be the start of
//! one (`<`, `<|cha`), so other models' answers are not changed.

/// The tokens that are taken apart. Others (`<|foo|>`) are text.
const TOKENS: &[&str] = &[
  // Harmony.
  "<|start|>",
  "<|end|>",
  "<|message|>",
  "<|channel|>",
  "<|constrain|>",
  "<|return|>",
  "<|call|>",
  // Llama 4.
  "<|python_start|>",
  "<|python_end|>",
  "<|header_start|>",
  "<|header_end|>",
  "<|eom|>",
  "<|eot|>",
  "<|begin_of_text|>",
  "<|end_of_text|>",
  // Llama 3.
  "<|python_tag|>",
  "<|start_header_id|>",
  "<|end_header_id|>",
  "<|eom_id|>",
  "<|eot_id|>",
];

/// What the text turned out to be.
#[derive(Debug, Clone, PartialEq)]
pub enum Piece {
  Text(String),
  Reasoning(String),
  /// A tool call's header was read; its body follows.
  CallStarted(String),
  /// A whole harmony tool call: the recipient without `functions.`, and
  /// the body (JSON arguments, if the model kept to the format).
  Call {
    name: String,
    body: String,
  },
  /// What a Llama model wrote between `<|python_start|>` and
  /// `<|python_end|>`: Python calls, if it kept to the format.
  Python(String),
  /// What came after a message the model should not have written began
  /// (`role` from its header), or after the end of the model's message
  /// (`role` empty), with any tokens in it as they were.
  Tail {
    role: String,
    text: String,
  },
}

#[derive(Debug)]
enum State {
  /// Between messages.
  Outside,
  /// Reading a harmony header (the token names are kept as markers).
  Header(String),
  Body {
    channel: String,
    recipient: Option<String>,
    text: String,
  },
  /// Inside `<|python_start|>`.
  Python(String),
  /// Reading the role of a Llama header.
  Role(String),
  /// Everything from here on is the tail.
  Tail { role: String, text: String },
}

#[derive(Debug)]
pub struct Tokens {
  /// Text not yet decided on (a token may be cut in half).
  buf: String,
  state: State,
  /// A token was seen: from now on the format is taken apart.
  active: bool,
  /// Text between messages, sent on once it is known to be more than
  /// the white space around messages.
  between: String,
}

impl Default for Tokens {
  fn default() -> Tokens {
    Tokens {
      buf: String::new(),
      state: State::Outside,
      active: false,
      between: String::new(),
    }
  }
}

impl Tokens {
  pub fn push(&mut self, text: &str) -> Vec<Piece> {
    if let State::Tail { text: tail, .. } = &mut self.state {
      tail.push_str(text);
      return Vec::new();
    }
    self.buf.push_str(text);
    let mut out = Vec::new();
    loop {
      if let State::Tail { text: tail, .. } = &mut self.state {
        tail.push_str(&std::mem::take(&mut self.buf));
        break;
      }
      let Some(at) = self.buf.find("<|") else {
        // Everything but a trailing `<`, which may start a token.
        let keep = usize::from(self.buf.ends_with('<'));
        let upto = self.buf.len() - keep;
        let text: String = self.buf.drain(..upto).collect();
        self.text(&text, &mut out);
        break;
      };
      let before: String = self.buf.drain(..at).collect();
      self.text(&before, &mut out);
      if let Some(token) = TOKENS.iter().find(|t| self.buf.starts_with(*t)) {
        self.buf.drain(..token.len());
        self.token(token, &mut out);
        continue;
      }
      if TOKENS.iter().any(|t| t.starts_with(self.buf.as_str())) {
        // Cut in half: wait for the rest.
        break;
      }
      // `<|` that starts no token is text.
      self.buf.drain(..2);
      self.text("<|", &mut out);
    }
    out
  }

  /// The end of the answer: what is held back is text, an open tool
  /// call counts as written.
  pub fn finish(&mut self) -> Vec<Piece> {
    let mut out = Vec::new();
    let rest = std::mem::take(&mut self.buf);
    self.text(&rest, &mut out);
    self.end_message(&mut out);
    self.flush_between(&mut out);
    if let State::Tail { role, text } =
      std::mem::replace(&mut self.state, State::Outside)
    {
      out.push(Piece::Tail { role, text });
    }
    out
  }

  fn text(&mut self, text: &str, out: &mut Vec<Piece>) {
    if text.is_empty() {
      return;
    }
    match &mut self.state {
      State::Outside if !self.active => out.push(Piece::Text(text.into())),
      State::Outside => self.between.push_str(text),
      State::Header(h) | State::Python(h) | State::Role(h) => h.push_str(text),
      State::Tail { text: tail, .. } => tail.push_str(text),
      State::Body {
        channel,
        recipient,
        text: body,
      } => {
        if recipient.is_some() {
          body.push_str(text);
        } else if channel == "analysis" {
          out.push(Piece::Reasoning(text.into()));
        } else {
          out.push(Piece::Text(text.into()));
        }
      }
    }
  }

  /// Text between messages goes on without the white space around it.
  fn flush_between(&mut self, out: &mut Vec<Piece>) {
    let between = std::mem::take(&mut self.between);
    let trimmed = between.trim();
    if !trimmed.is_empty() {
      out.push(Piece::Text(trimmed.to_string()));
    }
  }

  /// Ends what is open and goes on to `next`.
  fn switch(&mut self, next: State, out: &mut Vec<Piece>) {
    self.end_message(out);
    self.flush_between(out);
    self.state = next;
  }

  fn token(&mut self, token: &str, out: &mut Vec<Piece>) {
    self.active = true;
    match token {
      "<|start|>" => self.switch(State::Header(String::new()), out),
      "<|channel|>" => match &mut self.state {
        State::Header(h) => h.push_str(" channel="),
        // A message without `<|start|>`.
        _ => self.switch(State::Header(" channel=".into()), out),
      },
      "<|constrain|>" => {
        if let State::Header(h) = &mut self.state {
          h.push(' ');
        }
      }
      "<|message|>" => match &self.state {
        State::Header(h) => {
          let (channel, recipient) = parse_header(h);
          if let Some(name) = &recipient {
            out.push(Piece::CallStarted(name.clone()));
          }
          self.state = State::Body {
            channel,
            recipient,
            text: String::new(),
          };
        }
        State::Outside => {
          let body = State::Body {
            channel: "final".into(),
            recipient: None,
            text: String::new(),
          };
          self.switch(body, out);
        }
        _ => {}
      },
      "<|python_start|>" | "<|python_tag|>" => {
        self.switch(State::Python(String::new()), out)
      }
      "<|header_start|>" | "<|start_header_id|>" => {
        self.switch(State::Role(String::new()), out)
      }
      "<|header_end|>" | "<|end_header_id|>" => {
        if let State::Role(role) = &self.state {
          let role = role.trim().to_string();
          self.switch(
            State::Tail {
              role,
              text: String::new(),
            },
            out,
          );
        }
      }
      "<|eom|>" | "<|eot|>" | "<|eom_id|>" | "<|eot_id|>"
      | "<|end_of_text|>" => self.switch(
        State::Tail {
          role: String::new(),
          text: String::new(),
        },
        out,
      ),
      // `<|python_end|>` with no start (the server took the start away),
      // `<|begin_of_text|>`: nothing to do but end a Python block.
      "<|python_end|>" => {
        if matches!(self.state, State::Python(_)) {
          self.switch(State::Outside, out);
        }
      }
      "<|begin_of_text|>" => {}
      // `<|end|>`, `<|call|>`, `<|return|>`.
      _ => self.switch(State::Outside, out),
    }
  }

  /// Ends the message being read; a tool call is complete with it.
  fn end_message(&mut self, out: &mut Vec<Piece>) {
    match std::mem::replace(&mut self.state, State::Outside) {
      State::Body {
        recipient: Some(name),
        text,
        ..
      } => out.push(Piece::Call { name, body: text }),
      State::Python(code) => out.push(Piece::Python(code)),
      tail @ State::Tail { .. } => self.state = tail,
      _ => {}
    }
  }
}

/// The channel and the recipient (without `functions.`) of a header such
/// as `assistant channel=commentary to=functions.search json`.
fn parse_header(header: &str) -> (String, Option<String>) {
  let words: Vec<&str> = header.split_whitespace().collect();
  let mut channel = String::new();
  let mut recipient = None;
  for (i, w) in words.iter().enumerate() {
    if let Some(c) = w.strip_prefix("channel=") {
      channel = if c.is_empty() {
        words.get(i + 1).copied().unwrap_or("").to_string()
      } else {
        c.to_string()
      };
    } else if let Some(to) = w.strip_prefix("to=") {
      let name = to.strip_prefix("functions.").unwrap_or(to);
      recipient = Some(name.to_string());
    }
  }
  (channel, recipient)
}

/// `text` up to its first token, without the white space around it.
pub fn first_part(text: &str) -> &str {
  let end = TOKENS
    .iter()
    .filter_map(|t| text.find(t))
    .min()
    .unwrap_or(text.len());
  text[..end].trim()
}
