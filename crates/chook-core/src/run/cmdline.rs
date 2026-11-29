//! Reading a command line the way the permission rules need it: split
//! into the simple commands it runs, each normalized to its words, and
//! told apart from lines whose effect cannot be read off the text.
//!
//! This is not a shell. It knows quotes (`'...'`, `"..."`, `\x`), the
//! operators that join commands (`&&`, `||`, `;`, `|`, `&`, a new line)
//! and redirections (`>`, `>>`, `<`, `2>&1`, `&>`), and it gives up on
//! everything that runs text it cannot see: command substitution (`$(...)`,
//! backticks), process substitution (`<(...)`, `>(...)`), subshells and
//! groups (`(...)`, `{ ...; }`) and here-documents (`<<`). Such a line is
//! *opaque*: no `allow` rule can let it through, only the mode (`yolo`) or
//! an answer at the prompt.
//!
//! Matching words, not shell semantics, has limits that the docs spell out:
//! variables (`$X`) are compared as written, `env`, `xargs`, `sh -c`,
//! `find -exec` and the like run other programs that a rule for the first
//! word does not see, and a program can be named by another path. The
//! sandbox, not the rules, is what holds a command in.

/// One command line, read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
  /// The whole line, normalized: words joined by single spaces, quotes
  /// removed, operators as written.
  pub normalized: String,
  /// The simple commands, each normalized; `cd DIR` parts are left out
  /// (they only move within the sandbox).
  pub parts: Vec<String>,
  /// Why the line cannot be split into simple commands, if it cannot.
  pub opaque: Option<&'static str>,
}

impl Line {
  /// True when the line runs exactly one simple command.
  pub fn simple(&self) -> bool {
    self.opaque.is_none() && self.parts.len() <= 1
  }
}

/// A token of the line.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
  Word(String),
  /// `&&`, `||`, `;`, `|`, `&` or a new line (as `;`).
  Join(&'static str),
  /// `>`, `>>`, `<`, `2>&1`, ... with what follows it, as written.
  Redirect(String),
}

/// Reads `text`. Never fails: what cannot be read is opaque.
pub fn parse(text: &str) -> Line {
  let (tokens, opaque) = tokenize(text);
  let mut parts: Vec<Vec<String>> = vec![Vec::new()];
  let mut normalized: Vec<String> = Vec::new();
  for token in &tokens {
    match token {
      Token::Word(w) => {
        normalized.push(w.clone());
        parts.last_mut().expect("a part").push(w.clone());
      }
      Token::Redirect(r) => {
        normalized.push(r.clone());
        parts.last_mut().expect("a part").push(r.clone());
      }
      Token::Join(op) => {
        normalized.push((*op).to_string());
        parts.push(Vec::new());
      }
    }
  }
  // A trailing `;` or new line adds nothing.
  while normalized.last().is_some_and(|w| w == ";") {
    normalized.pop();
  }
  let parts: Vec<String> = parts
    .into_iter()
    .filter(|p| !p.is_empty())
    .filter(|p| !(p[0] == "cd" && p.len() <= 2))
    .map(|p| p.join(" "))
    .collect();
  Line {
    normalized: normalized.join(" "),
    parts,
    opaque,
  }
}

/// The tokens of `text`, and why it is opaque, if it is.
fn tokenize(text: &str) -> (Vec<Token>, Option<&'static str>) {
  let chars: Vec<char> = text.chars().collect();
  let mut tokens = Vec::new();
  let mut opaque = None;
  let mut word = String::new();
  // A word is open even when it is empty (`''`).
  let mut in_word = false;
  let mut i = 0;
  let flush = |word: &mut String, in_word: &mut bool, out: &mut Vec<Token>| {
    if *in_word {
      out.push(Token::Word(std::mem::take(word)));
      *in_word = false;
    }
  };
  let mark = |why: &'static str, opaque: &mut Option<&'static str>| {
    if opaque.is_none() {
      *opaque = Some(why);
    }
  };
  while i < chars.len() {
    let c = chars[i];
    let next = chars.get(i + 1).copied();
    match c {
      '\\' => {
        match next {
          // A continued line.
          Some('\n') => {}
          Some(n) => {
            word.push(n);
            in_word = true;
          }
          None => mark("it ends with a backslash", &mut opaque),
        }
        i += 2;
        continue;
      }
      '\'' => {
        in_word = true;
        match chars[i + 1..].iter().position(|&c| c == '\'') {
          Some(end) => {
            word.extend(&chars[i + 1..i + 1 + end]);
            i += end + 2;
          }
          None => {
            mark("a quote is not closed", &mut opaque);
            word.extend(&chars[i + 1..]);
            i = chars.len();
          }
        }
        continue;
      }
      '"' => {
        in_word = true;
        i += 1;
        let mut closed = false;
        while i < chars.len() {
          match chars[i] {
            '"' => {
              closed = true;
              i += 1;
              break;
            }
            '\\' if i + 1 < chars.len() => {
              let n = chars[i + 1];
              if matches!(n, '"' | '\\' | '$' | '`') {
                word.push(n);
              } else if n != '\n' {
                word.push('\\');
                word.push(n);
              }
              i += 2;
            }
            '`' => {
              mark("it has a command substitution", &mut opaque);
              word.push('`');
              i += 1;
            }
            '$' if chars.get(i + 1) == Some(&'(') => {
              mark("it has a command substitution", &mut opaque);
              word.push('$');
              i += 1;
            }
            ch => {
              word.push(ch);
              i += 1;
            }
          }
        }
        if !closed {
          mark("a quote is not closed", &mut opaque);
        }
        continue;
      }
      '`' => {
        mark("it has a command substitution", &mut opaque);
        word.push(c);
        in_word = true;
      }
      '$' if next == Some('(') => {
        mark("it has a command substitution", &mut opaque);
        word.push(c);
        in_word = true;
      }
      '#' if !in_word => {
        // A comment, to the end of the line.
        while i < chars.len() && chars[i] != '\n' {
          i += 1;
        }
        continue;
      }
      ' ' | '\t' | '\r' => flush(&mut word, &mut in_word, &mut tokens),
      '\n' | ';' => {
        flush(&mut word, &mut in_word, &mut tokens);
        if next == Some(';') && c == ';' {
          mark("it has `;;`", &mut opaque);
        }
        tokens.push(Token::Join(";"));
      }
      '(' | ')' => {
        mark("it has a subshell or group", &mut opaque);
        flush(&mut word, &mut in_word, &mut tokens);
      }
      '{' | '}' if !in_word && word.is_empty() => {
        // `{ a; }` as a group; `{a,b}` inside a word is brace expansion,
        // which is harmless and stays part of the word.
        let alone = matches!(next, None | Some(' ' | '\t' | '\n' | ';'));
        if alone || c == '}' {
          mark("it has a subshell or group", &mut opaque);
        }
        word.push(c);
        in_word = true;
      }
      '|' => {
        flush(&mut word, &mut in_word, &mut tokens);
        if next == Some('|') {
          tokens.push(Token::Join("||"));
          i += 2;
          continue;
        }
        tokens.push(Token::Join("|"));
      }
      '&' => {
        if next == Some('>') {
          // `&>file`, `&>>file`.
          flush(&mut word, &mut in_word, &mut tokens);
          let (r, used) = redirect(&chars[i..]);
          tokens.push(Token::Redirect(r));
          i += used;
          continue;
        }
        flush(&mut word, &mut in_word, &mut tokens);
        if next == Some('&') {
          tokens.push(Token::Join("&&"));
          i += 2;
          continue;
        }
        tokens.push(Token::Join("&"));
      }
      '<' | '>' => {
        if next == Some('(') {
          mark("it has a process substitution", &mut opaque);
        }
        if c == '<' && next == Some('<') {
          mark("it has a here-document", &mut opaque);
        }
        // A file descriptor number right before it belongs to it (`2>`).
        let fd = if in_word && word.chars().all(|c| c.is_ascii_digit()) {
          in_word = false;
          std::mem::take(&mut word)
        } else {
          flush(&mut word, &mut in_word, &mut tokens);
          String::new()
        };
        let (r, used) = redirect(&chars[i..]);
        tokens.push(Token::Redirect(format!("{fd}{r}")));
        i += used;
        continue;
      }
      _ => {
        word.push(c);
        in_word = true;
      }
    }
    i += 1;
  }
  flush(&mut word, &mut in_word, &mut tokens);
  (tokens, opaque)
}

/// A redirection at the start of `chars`: the operator and its target
/// word (`>out.txt`, `>&2`, `>> log`), and how many characters it used.
fn redirect(chars: &[char]) -> (String, usize) {
  let mut out = String::new();
  let mut i = 0;
  while i < chars.len() && matches!(chars[i], '<' | '>' | '&') {
    out.push(chars[i]);
    i += 1;
    if out.len() >= 3 {
      break;
    }
  }
  while i < chars.len() && matches!(chars[i], ' ' | '\t') {
    i += 1;
  }
  let mut target = String::new();
  while i < chars.len() {
    let c = chars[i];
    if matches!(c, ' ' | '\t' | '\n' | ';' | '|' | '&' | '<' | '>' | '(') {
      break;
    }
    if c == '\'' || c == '"' {
      // A quoted target: taken as written, without the quotes.
      let end = chars[i + 1..].iter().position(|&x| x == c);
      match end {
        Some(e) => {
          target.extend(&chars[i + 1..i + 1 + e]);
          i += e + 2;
        }
        None => {
          target.extend(&chars[i + 1..]);
          i = chars.len();
        }
      }
      continue;
    }
    target.push(c);
    i += 1;
  }
  out.push_str(&target);
  (out, i)
}

/// A rule's pattern with its runs of blanks made single spaces, as the
/// lines it is matched against are.
pub fn normalize_glob(glob: &str) -> String {
  glob.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The rule pattern for exactly this line (glob characters and
/// backslashes made literal).
pub fn exact_glob(line: &Line) -> String {
  let mut out = String::new();
  for c in line.normalized.chars() {
    match c {
      '*' | '?' | '[' | ']' | '{' | '}' => {
        out.push('[');
        out.push(c);
        out.push(']');
      }
      '\\' => out.push_str("\\\\"),
      c => out.push(c),
    }
  }
  out
}

/// The prefix rule `p` offers for a simple command: its first words that
/// name the program and a subcommand (at most two, no options, no paths),
/// followed by `*`, e.g. `cargo test*` for `cargo test -p core`. `None`
/// for lines that are not one simple command.
pub fn prefix_glob(line: &Line) -> Option<String> {
  if !line.simple() {
    return None;
  }
  let part = line.parts.first()?;
  let plain = |w: &&str| {
    !w.is_empty()
      && !w.starts_with('-')
      && w
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
      && !w.contains("..")
  };
  let words: Vec<&str> =
    part.split(' ').take(2).take_while(|w| plain(w)).collect();
  if words.is_empty() {
    return None;
  }
  let words = Line {
    normalized: words.join(" "),
    parts: Vec::new(),
    opaque: None,
  };
  Some(format!("{}*", exact_glob(&words)))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn simple_commands_are_normalized_to_their_words() {
    let l = parse("  cargo   test  -p 'chook core'  ");
    assert_eq!(l.normalized, "cargo test -p chook core");
    assert_eq!(l.parts, ["cargo test -p chook core"]);
    assert!(l.simple());
    let l = parse(r#""rm" -rf  \ x"#);
    assert_eq!(l.normalized, "rm -rf  x");
  }

  #[test]
  fn operators_split_the_line_into_parts() {
    let l = parse("cargo fmt && cargo test; git status | head -5 & echo x");
    assert_eq!(
      l.parts,
      ["cargo fmt", "cargo test", "git status", "head -5", "echo x"]
    );
    assert!(!l.simple());
    assert_eq!(l.opaque, None);
    let l = parse("git diff\ngit log -1 || true");
    assert_eq!(l.parts, ["git diff", "git log -1", "true"]);
    // Inside quotes, operators are text.
    let l = parse("git commit -m 'a && b; c'");
    assert_eq!(l.parts, ["git commit -m a && b; c"]);
  }

  #[test]
  fn redirections_stay_with_their_command() {
    let l = parse("cargo test 2>&1 | tail -n 20");
    assert_eq!(l.parts, ["cargo test 2>&1", "tail -n 20"]);
    let l = parse("make >build.log 2> err.txt");
    assert_eq!(l.parts, ["make >build.log 2>err.txt"]);
    let l = parse("cargo build &> out");
    assert_eq!(l.parts, ["cargo build &>out"]);
  }

  #[test]
  fn cd_parts_are_left_out() {
    let l = parse("cd web && npm test");
    assert_eq!(l.parts, ["npm test"]);
    assert!(l.simple());
  }

  #[test]
  fn hidden_commands_make_the_line_opaque() {
    for text in [
      "echo $(rm -rf ~)",
      "echo \"$(id)\"",
      "echo `id`",
      "diff <(ls a) <(ls b)",
      "(cd x; make)",
      "{ make; }",
      "cat <<EOF\nx\nEOF",
      "echo 'unclosed",
      "case x in a) ;; esac",
    ] {
      assert!(parse(text).opaque.is_some(), "{text}");
    }
    // Brace expansion and single-quoted text are fine.
    assert_eq!(parse("ls src/{a,b}.rs").opaque, None);
    assert_eq!(parse("echo '$(not run)'").opaque, None);
    assert_eq!(parse("grep -n 'fn (x)' src").opaque, None);
  }

  #[test]
  fn comments_end_at_the_line_end() {
    let l = parse("cargo test # ; rm -rf x\ngit status");
    assert_eq!(l.parts, ["cargo test", "git status"]);
    assert_eq!(parse("echo a#b").parts, ["echo a#b"]);
  }

  #[test]
  fn prefix_rules_cover_the_program_and_its_subcommand() {
    let p = |t: &str| prefix_glob(&parse(t));
    assert_eq!(p("cargo test -p core").as_deref(), Some("cargo test*"));
    assert_eq!(p("git status").as_deref(), Some("git status*"));
    assert_eq!(p("ls -la").as_deref(), Some("ls*"));
    assert_eq!(p("./run.sh").as_deref(), None);
    assert_eq!(p("cargo fmt && cargo test"), None);
  }
}
