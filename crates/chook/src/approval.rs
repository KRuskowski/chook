//! Approvals in the terminal: the engine sends `approval_requested`, and
//! this module shows the change and asks on the terminal device
//! (`/dev/tty`, or `CONIN$` on Windows), so approval works with piped
//! stdin, in one-shot mode and inside the interactive chat alike. Without
//! a terminal the change is shown on stderr and the answer is
//! `unavailable`: the model is told to have the user allow such changes
//! beforehand.
//!
//! Changes that are applied without asking (`change_shown`) are drawn the
//! same way.

use std::io::Write;

use anstyle::{AnsiColor, Color, Effects, Reset, Style};
use chook_protocol::{ApprovalRequest, Decision};

use crate::anim;
use crate::chat::{colors_enabled, stderr_colors};
use crate::theme;
use crate::ui::{self, BULLET, RESULT};
use crate::wrap::{self, Wrap};

const BOLD: Style = Style::new().effects(Effects::BOLD);
const CYAN: Style = Style::new().fg_color(Some(Color::Ansi(AnsiColor::Cyan)));
/// In front of the prompt's lines.
const INDENT: &str = "   ";

/// The user's answer at an approval prompt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Answer {
  /// `y`: yes, this once.
  Yes,
  /// `s`: yes, and to this class on this file for the rest of the session.
  Session,
  /// `p`: yes, and add a permanent rule to the user config.
  Permanent,
  /// `n`: no (a reason may follow right away: `n: wrong file`).
  No(Option<String>),
  /// `d`: no, and tell the model why (asked for when not given).
  Reason(Option<String>),
  /// `q`: no, and stop the whole answer.
  Quit,
}

/// Reads an answer like `y`, `s`, `p`, `n`, `n: too risky`, `d use X`,
/// `q` (any case, also spelled out: `yes`, `session`, `always`, `no`,
/// `quit`). `None` when the answer is not one of them, including an empty
/// line.
pub fn parse_answer(line: &str) -> Option<Answer> {
  let line = line.trim();
  let split = line
    .find(|c: char| !c.is_alphabetic())
    .unwrap_or(line.len());
  let (word, rest) = line.split_at(split);
  let rest = rest
    .trim_start_matches(|c: char| c.is_whitespace() || ":,;-—".contains(c))
    .trim();
  let reason = (!rest.is_empty()).then(|| rest.to_string());
  match word.to_lowercase().as_str() {
    "y" | "yes" => Some(Answer::Yes),
    "s" | "session" => Some(Answer::Session),
    "p" | "always" | "permanent" => Some(Answer::Permanent),
    "q" | "quit" => Some(Answer::Quit),
    "n" | "no" => Some(Answer::No(reason)),
    "d" | "decline" => Some(Answer::Reason(reason)),
    _ => None,
  }
}

/// A change to show: the call, its summary and the diff.
pub struct Change<'a> {
  /// The call, e.g. `edit_file calc.py`.
  pub title: &'a str,
  /// e.g. `Edit calc.py (+1 -1)`.
  pub summary: &'a str,
  pub diff: &'a str,
}

/// Shows a change on stderr: laid out on a terminal, plain otherwise.
pub fn show_on_stderr(change: &Change) {
  let on_stderr = ui::stderr_layout().then(ui::columns);
  change.show(&mut std::io::stderr(), on_stderr, stderr_colors());
}

/// What the user answered: the decision, a reason for the model, and the
/// choice picked (for a request with `choices`).
pub type Answered = (Decision, Option<String>, Option<String>);

/// Asks the user about `request` on the terminal device. `legend_shown`
/// says whether the answer keys were explained already in this session.
pub fn ask(request: &ApprovalRequest, legend_shown: &mut bool) -> Answered {
  let change = Change {
    title: &request.title,
    summary: &request.summary,
    diff: &request.diff,
  };
  let Some(mut tty) = Terminal::open() else {
    show_on_stderr(&change);
    return (Decision::Unavailable, None, None);
  };
  let colors = colors_enabled();
  // The terminal device is a terminal, so it always gets the layout.
  change.show(&mut tty, Some(ui::columns()), colors);
  if !request.choices.is_empty() {
    return ask_choice(request, &mut tty, colors);
  }
  let (decision, reason) = ask_keys(request, legend_shown, &mut tty, colors);
  (decision, reason, None)
}

/// The keys for a request's choices: each choice's first letter, or its
/// number when letters repeat or clash with `n` and `q`.
pub fn choice_keys(request: &ApprovalRequest) -> Vec<String> {
  let letters: Vec<String> = request
    .choices
    .iter()
    .map(|c| {
      c.id
        .chars()
        .next()
        .unwrap_or('?')
        .to_lowercase()
        .to_string()
    })
    .collect();
  let unique = letters
    .iter()
    .enumerate()
    .all(|(i, l)| l != "n" && l != "q" && !letters[..i].contains(l));
  if unique {
    letters
  } else {
    (1..=letters.len()).map(|i| i.to_string()).collect()
  }
}

/// Reads an answer to a request with choices: a choice's key (or `y` for
/// the first), `n` or `q`. `None` for anything else.
pub fn parse_choice(
  line: &str,
  keys: &[String],
  request: &ApprovalRequest,
) -> Option<Answered> {
  let word = line.trim().to_lowercase();
  if let Some(i) = keys.iter().position(|k| *k == word) {
    return Some((Decision::Yes, None, Some(request.choices[i].id.clone())));
  }
  match word.as_str() {
    "y" | "yes" => Some((
      Decision::Yes,
      None,
      request.choices.first().map(|c| c.id.clone()),
    )),
    "n" | "no" => Some((Decision::No, None, None)),
    "q" | "quit" => Some((Decision::Quit, None, None)),
    _ => None,
  }
}

/// A question with several ways to say yes, e.g. keeping a helper's
/// memory notes for the project or for every project.
fn ask_choice(
  request: &ApprovalRequest,
  tty: &mut Terminal,
  colors: bool,
) -> Answered {
  let keys = choice_keys(request);
  let mut legend: Vec<String> = request
    .choices
    .iter()
    .zip(&keys)
    .map(|(c, k)| format!("{k} {}", c.label))
    .collect();
  legend.push("n no".to_string());
  let legend = ui::paint(theme::current().dim, &legend.join(" · "), colors);
  let text = wrap::block(&legend, INDENT, INDENT, ui::columns(), colors);
  let _ = write!(tty, "{text}");
  let letters = format!("{}/n", keys.join("/"));
  loop {
    let prompt = if colors {
      format!("{INDENT}{BOLD}{}{Reset} [{letters}] ", request.verb)
    } else {
      format!("{INDENT}{} [{letters}] ", request.verb)
    };
    match tty.read_line(&prompt) {
      Line::Text(text) => match parse_choice(&text, &keys, request) {
        Some(answer) => return answer,
        None => tty.say(&format!("{INDENT}please answer {letters}")),
      },
      Line::Interrupted | Line::Eof => return (Decision::Quit, None, None),
    }
  }
}

/// The keys of the usual question, from the answers the request offers:
/// `y/s/p/n/d/q`, or `y/n/d/q` for a command that runs without the
/// sandbox.
pub struct Keys {
  /// The answers offered, in prompt order.
  pub offered: Vec<Decision>,
  /// e.g. `y/s/p/n/d/q`.
  pub letters: String,
  /// What each key does, e.g. `y yes · s yes to every edit of a.rs this
  /// session · ...`.
  pub legend: String,
}

impl Keys {
  pub fn of(request: &ApprovalRequest) -> Keys {
    let all = [
      Decision::Yes,
      Decision::Session,
      Decision::Permanent,
      Decision::No,
      Decision::Decline,
      Decision::Quit,
    ];
    // A request without a list (an old engine) takes them all.
    let offered: Vec<Decision> = all
      .into_iter()
      .filter(|d| request.answers.is_empty() || request.answers.contains(d))
      .collect();
    let once = !offered.contains(&Decision::Session)
      && !offered.contains(&Decision::Permanent);
    let legend: Vec<String> = offered
      .iter()
      .map(|d| match d {
        Decision::Yes if once && request.class == "run" => {
          "y yes, run it this once".to_string()
        }
        Decision::Yes if once => "y yes, this once".to_string(),
        Decision::Yes => "y yes".to_string(),
        Decision::Session => {
          format!("s yes to every {} this session", request.target)
        }
        Decision::Permanent => {
          "p yes, and always (adds a rule to your config)".to_string()
        }
        Decision::No => "n no".to_string(),
        Decision::Decline => "d no, and tell the model why".to_string(),
        _ => "q stop this answer".to_string(),
      })
      .collect();
    let letters: Vec<&str> = offered.iter().map(|d| d.letter()).collect();
    Keys {
      letters: letters.join("/"),
      legend: legend.join(" · "),
      offered,
    }
  }

  /// Whether the legend is worth showing again: `s` or `p` is missing,
  /// which the usual legend, shown once a session, names.
  fn unusual(&self) -> bool {
    !self.offered.contains(&Decision::Session)
      || !self.offered.contains(&Decision::Permanent)
  }

  /// `please answer y, n, d or q`.
  fn please(&self) -> String {
    let letters: Vec<&str> = self.offered.iter().map(|d| d.letter()).collect();
    match letters.split_last() {
      Some((last, rest)) if !rest.is_empty() => {
        format!("please answer {} or {last}", rest.join(", "))
      }
      _ => format!("please answer {}", letters.join("")),
    }
  }

  /// An answer read with [`parse_answer`], if the request offers it.
  pub fn take(&self, answer: Option<Answer>) -> Option<Answer> {
    let decision = match answer.as_ref()? {
      Answer::Yes => Decision::Yes,
      Answer::Session => Decision::Session,
      Answer::Permanent => Decision::Permanent,
      Answer::No(_) => Decision::No,
      Answer::Reason(_) => Decision::Decline,
      Answer::Quit => Decision::Quit,
    };
    // Only `s` and `p` add rules; the ways to say no always work.
    let ok = self.offered.contains(&decision)
      || !matches!(decision, Decision::Session | Decision::Permanent);
    answer.filter(|_| ok)
  }
}

/// The usual question: `[y/s/p/n/d/q]`, or fewer keys where the request
/// offers fewer answers.
fn ask_keys(
  request: &ApprovalRequest,
  legend_shown: &mut bool,
  tty: &mut Terminal,
  colors: bool,
) -> (Decision, Option<String>) {
  let keys = Keys::of(request);
  if !*legend_shown || keys.unusual() {
    // The usual legend counts as shown only when it was.
    *legend_shown |= !keys.unusual();
    let legend = ui::paint(theme::current().dim, &keys.legend, colors);
    let text = wrap::block(&legend, INDENT, INDENT, ui::columns(), colors);
    let _ = write!(tty, "{text}");
  }
  let letters = &keys.letters;
  loop {
    let prompt = if colors {
      format!("{INDENT}{BOLD}{}{Reset} [{letters}] ", request.verb)
    } else {
      format!("{INDENT}{} [{letters}] ", request.verb)
    };
    let answer = match tty.read_line(&prompt) {
      Line::Text(text) => keys.take(parse_answer(&text)),
      Line::Interrupted | Line::Eof => return (Decision::Quit, None),
    };
    match answer {
      Some(Answer::Yes) => return (Decision::Yes, None),
      Some(Answer::Session) => return (Decision::Session, None),
      Some(Answer::Permanent) => {
        let file = request.permanent_file.as_deref().unwrap_or("the config");
        let rule = request.permanent_rule.as_deref().unwrap_or("?");
        let question = format!("{INDENT}add to {file}: {rule} - ok? [y/N] ");
        if let Line::Text(t) = tty.read_line(&question)
          && matches!(parse_answer(&t), Some(Answer::Yes))
        {
          return (Decision::Permanent, None);
        }
      }
      Some(Answer::No(reason)) => return (Decision::No, reason),
      Some(Answer::Reason(reason)) => {
        let reason = match reason {
          Some(r) => r,
          None => match tty.read_line(&format!("{INDENT}tell the model why: "))
          {
            Line::Text(r) => r,
            Line::Interrupted | Line::Eof => return (Decision::Quit, None),
          },
        };
        return (Decision::Decline, Some(reason));
      }
      Some(Answer::Quit) => return (Decision::Quit, None),
      None => tty.say(&format!("{INDENT}{}", keys.please())),
    }
  }
}

/// Reads the answer to "keep going?": Enter, `y` or `c` goes on; `n`,
/// `q` or `s` stops. `None` for anything else.
pub fn parse_continue(line: &str) -> Option<bool> {
  match line.trim().to_lowercase().as_str() {
    "" | "y" | "yes" | "c" | "continue" | "go" => Some(true),
    "n" | "no" | "q" | "quit" | "s" | "stop" => Some(false),
    _ => None,
  }
}

/// The answer to "keep going?" on the terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Continue {
  Go,
  /// Stop, and have the model sum up.
  Stop,
  /// Ctrl+C or the end of input: stop the turn at once.
  Cancel,
  /// There is no terminal to ask on.
  NoTerminal,
}

/// Asks on the terminal device whether a question that reached a limit
/// goes on (`more`: what that gives, e.g. `another 200 rounds`).
pub fn ask_continue(text: &str, more: &str) -> Continue {
  let Some(mut tty) = Terminal::open() else {
    return Continue::NoTerminal;
  };
  let colors = colors_enabled();
  let shown = if colors {
    format!("{BOLD}{text}{Reset}")
  } else {
    text.to_string()
  };
  let block = wrap::block(&shown, INDENT, INDENT, ui::columns(), colors);
  anim::suspend(|| {
    let _ = write!(tty, "{block}");
    let _ = tty.flush();
  });
  let prompt = format!("{INDENT}[Enter] {more} / [n] stop here ");
  loop {
    match tty.read_line(&prompt) {
      Line::Text(t) => match parse_continue(&t) {
        Some(true) => return Continue::Go,
        Some(false) => return Continue::Stop,
        None => tty.say(&format!(
          "{INDENT}press Enter to go on, or n to stop and get a summary"
        )),
      },
      Line::Interrupted | Line::Eof => return Continue::Cancel,
    }
  }
}

/// A short line from an approval (rule added, ...): on the terminal device
/// under the prompt, else on stderr.
pub fn say(text: &str) {
  match Terminal::open() {
    Some(mut tty) => tty.say(&format!("{INDENT}{text}")),
    None => anim::eprint_line(text),
  }
}

/// Asks a yes/no question on the terminal device; false without one.
pub fn confirm(question: &str) -> Option<bool> {
  let mut tty = Terminal::open()?;
  Some(matches!(
    tty.read_line(question),
    Line::Text(t) if matches!(parse_answer(&t), Some(Answer::Yes))
  ))
}

/// One visible line typed in the chat (the questions of `/login`, "start
/// your editor?"); None at the end of input or on Ctrl+C. On Windows it is
/// read key by key like the approval prompts, because the console's own
/// line input writes over the chat's footer (see [`Terminal::read_line`]);
/// elsewhere as the login reads it.
pub fn chat_line(prompt: &str) -> anyhow::Result<Option<String>> {
  #[cfg(windows)]
  if let Some(mut tty) = Terminal::open() {
    return Ok(chook_core::login::blocking(|| {
      match tty.read_line(prompt) {
        Line::Text(text) => Some(text),
        Line::Interrupted | Line::Eof => None,
      }
    }));
  }
  use chook_core::login::Prompter;
  chook_core::login::Terminal.line(prompt)
}

/// A yes/no question in the chat, read with [`chat_line`]; Enter means
/// `default`.
pub fn chat_confirm(question: &str, default: bool) -> anyhow::Result<bool> {
  #[cfg(windows)]
  {
    let hint = if default { "[Y/n]" } else { "[y/N]" };
    loop {
      let Some(answer) = chat_line(&format!("{question} {hint} "))? else {
        return Ok(false);
      };
      match answer.trim().to_lowercase().as_str() {
        "" => return Ok(default),
        "y" | "yes" => return Ok(true),
        "n" | "no" => return Ok(false),
        _ => say("Please answer y or n."),
      }
    }
  }
  #[cfg(not(windows))]
  {
    use chook_core::login::Prompter;
    chook_core::login::Terminal.confirm(question, default)
  }
}

impl Change<'_> {
  /// Writes the change, coloured when `colors`: laid out for a terminal
  /// `columns` wide, or as plain summary and diff lines.
  fn show(&self, out: &mut dyn Write, columns: Option<usize>, colors: bool) {
    let text = match columns {
      Some(columns) => {
        ui::gap();
        ui::wrote();
        render_change_layout(self, columns, colors)
      }
      None => render_change(self.summary, self.diff, colors),
    };
    anim::suspend(|| {
      let _ = write!(out, "{text}");
      let _ = out.flush();
    });
  }
}

/// A change laid out for a terminal `columns` wide, as a string (the
/// helper view draws it into its own transcript).
pub fn change_text(change: &Change, columns: usize, colors: bool) -> String {
  render_change_layout(change, columns, colors)
}

/// ` ● edit_file calc.py`, `   ⎿ Edit calc.py (+1 -1)` and the diff
/// indented below, its long lines cut at the edge.
fn render_change_layout(
  change: &Change,
  columns: usize,
  colors: bool,
) -> String {
  let t = theme::current();
  let marker = ui::paint(t.list_marker, &format!("{BULLET} "), colors);
  // The title on one line, its path cut in the middle if need be.
  let title = wrap::truncate_title(change.title, columns.saturating_sub(4));
  let mut out = wrap::block(&title, &marker, "  ", columns, colors);
  let marker = format!("  {} ", ui::paint(t.dim, RESULT, colors));
  let summary = ui::paint(BOLD, change.summary, colors);
  out.push_str(&wrap::block(&summary, &marker, "    ", columns, colors));
  let mut w = Wrap::fixed(Vec::new(), columns, colors);
  w.set_block("    ", "    ");
  let _ = w.set_hard(true);
  let _ = w.write_all(render_change("", change.diff, colors).as_bytes());
  let _ = w.finish();
  out.push_str(&String::from_utf8_lossy(&w.into_inner()));
  out
}

fn render_change(summary: &str, diff: &str, colors: bool) -> String {
  let t = theme::current();
  let mut out = String::new();
  if !summary.is_empty() {
    if colors {
      out.push_str(&format!("{BOLD}{summary}{Reset}\n"));
    } else {
      out.push_str(&format!("{summary}\n"));
    }
  }
  for line in diff.lines() {
    let style = if line.starts_with("+++") || line.starts_with("---") {
      BOLD
    } else if line.starts_with('+') {
      t.diff_added
    } else if line.starts_with('-') {
      t.diff_removed
    } else if line.starts_with("@@") {
      CYAN
    } else {
      t.dim
    };
    if colors {
      out.push_str(&format!("{style}{line}{Reset}\n"));
    } else {
      out.push_str(line);
      out.push('\n');
    }
  }
  out
}

/// A line read from the terminal.
#[derive(Debug, PartialEq, Eq)]
enum Line {
  Text(String),
  /// Ctrl+C.
  Interrupted,
  /// Ctrl+D on an empty line, or the terminal went away.
  Eof,
}

/// The controlling terminal, opened directly so that approval works even
/// when stdin is a pipe.
struct Terminal {
  #[cfg(unix)]
  file: std::fs::File,
  /// The console's input, held to know that there is one; the keys are
  /// read with crossterm, which opens it again.
  #[cfg(windows)]
  _console: std::fs::File,
}

impl Write for Terminal {
  fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
    #[cfg(unix)]
    return self.file.write(buf);
    #[cfg(not(unix))]
    return std::io::stderr().write(buf);
  }

  fn flush(&mut self) -> std::io::Result<()> {
    #[cfg(unix)]
    return self.file.flush();
    #[cfg(not(unix))]
    return std::io::stderr().flush();
  }
}

impl Terminal {
  fn say(&mut self, text: &str) {
    let _ = writeln!(self, "{text}");
  }
}

#[cfg(unix)]
impl Terminal {
  fn open() -> Option<Terminal> {
    let file = std::fs::OpenOptions::new()
      .read(true)
      .write(true)
      .open("/dev/tty")
      .ok()?;
    use std::os::fd::AsRawFd;
    // SAFETY: isatty only inspects the open descriptor.
    if unsafe { libc::isatty(file.as_raw_fd()) } != 1 {
      return None;
    }
    Some(Terminal { file })
  }

  /// Shows `prompt` and reads one line with simple editing (Backspace,
  /// Ctrl+U). The terminal is switched to non-canonical mode without
  /// signals for the duration, so Ctrl+C arrives here as a key and stops
  /// the answer right away instead of being swallowed by the runtime's
  /// signal handler.
  fn read_line(&mut self, prompt: &str) -> Line {
    use std::io::Read;
    use std::os::fd::AsRawFd;
    let fd = self.file.as_raw_fd();
    // SAFETY: termios is plain data, filled in by tcgetattr.
    let mut saved: libc::termios = unsafe { std::mem::zeroed() };
    // SAFETY: fd is an open terminal; saved is a valid termios.
    if unsafe { libc::tcgetattr(fd, &mut saved) } != 0 {
      return Line::Eof;
    }
    let mut raw = saved;
    raw.c_lflag &= !(libc::ICANON | libc::ECHO | libc::ISIG);
    raw.c_cc[libc::VMIN] = 1;
    raw.c_cc[libc::VTIME] = 0;
    // SAFETY: as above.
    unsafe { libc::tcsetattr(fd, libc::TCSANOW, &raw) };
    struct Restore(i32, libc::termios);
    impl Drop for Restore {
      fn drop(&mut self) {
        // SAFETY: restores the settings read above on the same fd.
        unsafe { libc::tcsetattr(self.0, libc::TCSANOW, &self.1) };
      }
    }
    let _restore = Restore(fd, saved);

    let _ = write!(self.file, "{prompt}");
    let _ = self.file.flush();
    let mut line: Vec<u8> = Vec::new();
    let mut byte = [0u8; 1];
    loop {
      match self.file.read(&mut byte) {
        Ok(1) => {}
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
        _ => return Line::Eof,
      }
      match byte[0] {
        b'\r' | b'\n' => {
          let _ = write!(self.file, "\r\n");
          return Line::Text(String::from_utf8_lossy(&line).into_owned());
        }
        0x03 => {
          let _ = write!(self.file, "^C\r\n");
          return Line::Interrupted;
        }
        0x04 if line.is_empty() => {
          let _ = write!(self.file, "\r\n");
          return Line::Eof;
        }
        0x7f | 0x08 => {
          if pop_char(&mut line) {
            let _ = write!(self.file, "\x08 \x08");
          }
        }
        0x15 => {
          while pop_char(&mut line) {
            let _ = write!(self.file, "\x08 \x08");
          }
        }
        0x1b => skip_escape(&mut self.file),
        b if b < 0x20 => {}
        b => {
          line.push(b);
          let _ = self.file.write_all(&[b]);
        }
      }
      let _ = self.file.flush();
    }
  }
}

/// An answer typed key by key, for consoles that deliver keys rather than
/// bytes (Windows). Behaves like the Unix reader: Enter ends the line,
/// Backspace and Ctrl+U edit it, Ctrl+C interrupts, Ctrl+D on an empty
/// line is the end.
#[derive(Default)]
#[cfg_attr(not(windows), allow(dead_code))]
struct LineKeys {
  line: String,
}

#[cfg_attr(not(windows), allow(dead_code))]
impl LineKeys {
  /// What to echo for `key`, and the line once it is complete.
  fn key(&mut self, key: crossterm::event::KeyEvent) -> (String, Option<Line>) {
    use crossterm::event::{KeyCode, KeyEventKind, KeyModifiers};
    if key.kind == KeyEventKind::Release {
      return (String::new(), None);
    }
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let erase = |n: usize| "\x08 \x08".repeat(n);
    match key.code {
      KeyCode::Enter => {
        let line = std::mem::take(&mut self.line);
        ("\r\n".into(), Some(Line::Text(line)))
      }
      KeyCode::Char('c') if ctrl => {
        self.line.clear();
        ("^C\r\n".into(), Some(Line::Interrupted))
      }
      KeyCode::Char('d') if ctrl && self.line.is_empty() => {
        ("\r\n".into(), Some(Line::Eof))
      }
      KeyCode::Char('u') if ctrl => {
        let n = self.line.chars().count();
        self.line.clear();
        (erase(n), None)
      }
      KeyCode::Backspace => match self.line.pop() {
        Some(_) => (erase(1), None),
        None => (String::new(), None),
      },
      // AltGr arrives as Ctrl+Alt with the character it makes.
      KeyCode::Char(c) if !c.is_control() && (ctrl == alt) => {
        self.line.push(c);
        (c.to_string(), None)
      }
      _ => (String::new(), None),
    }
  }
}

/// Removes the last UTF-8 character; false when `line` was empty.
#[cfg_attr(not(unix), allow(dead_code))]
fn pop_char(line: &mut Vec<u8>) -> bool {
  let Some(last) = line.iter().rposition(|&b| b & 0xc0 != 0x80) else {
    return !std::mem::take(line).is_empty();
  };
  line.truncate(last);
  true
}

/// Consumes the rest of an escape sequence (arrow keys and the like).
#[cfg(unix)]
fn skip_escape(file: &mut std::fs::File) {
  use std::io::Read;
  let mut byte = [0u8; 1];
  if file.read(&mut byte).ok() != Some(1) || byte[0] != b'[' {
    return;
  }
  while file.read(&mut byte).ok() == Some(1) {
    if (0x40..=0x7e).contains(&byte[0]) {
      return;
    }
  }
}

#[cfg(windows)]
impl Terminal {
  fn open() -> Option<Terminal> {
    let file = std::fs::OpenOptions::new()
      .read(true)
      .write(true)
      .open("CONIN$")
      .ok()?;
    Some(Terminal { _console: file })
  }

  /// Shows `prompt` and reads one line key by key, echoing it itself,
  /// like the Unix reader. The console's own line input must not do it:
  /// its echo of Enter ignores the scroll region of the chat's fixed
  /// footer and writes the rest of the answer over the input box. Raw
  /// mode also makes Ctrl+C a key here, so it stops the answer at once.
  fn read_line(&mut self, prompt: &str) -> Line {
    use crossterm::{event, terminal};
    let _ = write!(self, "{prompt}");
    let _ = self.flush();
    let was_raw = terminal::is_raw_mode_enabled().unwrap_or(false);
    if !was_raw && terminal::enable_raw_mode().is_err() {
      return Line::Eof;
    }
    let mut keys = LineKeys::default();
    let line = loop {
      match event::read() {
        Ok(event::Event::Key(key)) => {
          let (echo, done) = keys.key(key);
          let _ = write!(self, "{echo}");
          let _ = self.flush();
          if let Some(line) = done {
            break line;
          }
        }
        Ok(_) => {}
        Err(_) => break Line::Eof,
      }
    };
    if !was_raw {
      let _ = terminal::disable_raw_mode();
    }
    line
  }
}

#[cfg(not(any(unix, windows)))]
impl Terminal {
  fn open() -> Option<Terminal> {
    None
  }

  fn read_line(&mut self, _prompt: &str) -> Line {
    Line::Eof
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn keep_going_is_enter_and_stopping_is_n() {
    for go in ["", " ", "y", "Yes", "c", "continue"] {
      assert_eq!(parse_continue(go), Some(true), "{go:?}");
    }
    for stop in ["n", "No", "q", "stop"] {
      assert_eq!(parse_continue(stop), Some(false), "{stop:?}");
    }
    assert_eq!(parse_continue("maybe"), None);
  }

  fn with_choices(ids: &[&str]) -> ApprovalRequest {
    ApprovalRequest {
      id: 1,
      title: "keep the notes of p-docs".into(),
      summary: String::new(),
      diff: String::new(),
      verb: "keep them?".into(),
      class: "memory".into(),
      target: "notes of p-docs".into(),
      answers: vec![Decision::Yes, Decision::No],
      session_rule: None,
      permanent_rule: None,
      permanent_file: None,
      choices: ids
        .iter()
        .map(|id| chook_protocol::Choice {
          id: id.to_string(),
          label: format!("keep them for {id}"),
        })
        .collect(),
      unconfined: false,
    }
  }

  fn asking(answers: Vec<Decision>, unconfined: bool) -> ApprovalRequest {
    ApprovalRequest {
      id: 1,
      title: "run `cargo test`".into(),
      summary: "Run in .".into(),
      diff: "cargo test".into(),
      verb: "run?".into(),
      class: "run".into(),
      target: "run of this exact command".into(),
      answers,
      session_rule: None,
      permanent_rule: None,
      permanent_file: None,
      choices: Vec::new(),
      unconfined,
    }
  }

  #[test]
  fn the_usual_question_has_every_key() {
    use Decision::{Decline, No, Permanent, Quit, Session, Yes};
    let keys = Keys::of(&asking(
      vec![Yes, Session, Permanent, No, Decline, Quit],
      false,
    ));
    assert_eq!(keys.letters, "y/s/p/n/d/q");
    assert_eq!(
      keys.legend,
      "y yes · s yes to every run of this exact command this session · p \
       yes, and always (adds a rule to your config) · n no · d no, and tell \
       the model why · q stop this answer"
    );
    assert!(!keys.unusual());
    assert_eq!(keys.take(parse_answer("p")), Some(Answer::Permanent));
  }

  /// A command without the sandbox asks every time: no `s`, no `p`.
  #[test]
  fn an_unconfined_command_offers_only_yes_this_once() {
    use Decision::{Decline, No, Quit, Yes};
    let keys = Keys::of(&asking(vec![Yes, No, Decline, Quit], true));
    assert_eq!(keys.letters, "y/n/d/q");
    assert_eq!(
      keys.legend,
      "y yes, run it this once · n no · d no, and tell the model why · q \
       stop this answer"
    );
    // Shown every time, though the usual one was shown before.
    assert!(keys.unusual());
    for typed in ["p", "s", "always", "session"] {
      assert_eq!(keys.take(parse_answer(typed)), None, "{typed}");
    }
    assert_eq!(keys.please(), "please answer y, n, d or q");
    assert_eq!(keys.take(parse_answer("y")), Some(Answer::Yes));
    assert_eq!(
      keys.take(parse_answer("n: not now")),
      Some(Answer::No(Some("not now".into())))
    );
  }

  #[test]
  fn choices_get_keys_and_answers() {
    let r = with_choices(&["project", "global"]);
    let keys = choice_keys(&r);
    assert_eq!(keys, ["p", "g"]);
    let pick = |t: &str| parse_choice(t, &keys, &r);
    assert_eq!(
      pick("g"),
      Some((Decision::Yes, None, Some("global".into())))
    );
    assert_eq!(
      pick(" Y "),
      Some((Decision::Yes, None, Some("project".into())))
    );
    assert_eq!(pick("n"), Some((Decision::No, None, None)));
    assert_eq!(pick("q"), Some((Decision::Quit, None, None)));
    assert_eq!(pick("x"), None);
    // Letters that repeat, or clash with n and q, become numbers.
    let r = with_choices(&["none", "all"]);
    assert_eq!(choice_keys(&r), ["1", "2"]);
    let r = with_choices(&["alpha", "another"]);
    assert_eq!(choice_keys(&r), ["1", "2"]);
  }

  #[test]
  fn answers_parse() {
    assert_eq!(parse_answer("y"), Some(Answer::Yes));
    assert_eq!(parse_answer(" YES "), Some(Answer::Yes));
    assert_eq!(parse_answer("s"), Some(Answer::Session));
    assert_eq!(parse_answer("Session"), Some(Answer::Session));
    assert_eq!(parse_answer("p"), Some(Answer::Permanent));
    assert_eq!(parse_answer("always"), Some(Answer::Permanent));
    assert_eq!(parse_answer("q"), Some(Answer::Quit));
    assert_eq!(parse_answer("quit"), Some(Answer::Quit));
    assert_eq!(parse_answer("n"), Some(Answer::No(None)));
    assert_eq!(parse_answer("no"), Some(Answer::No(None)));
    assert_eq!(
      parse_answer("n: keep the old name"),
      Some(Answer::No(Some("keep the old name".into())))
    );
    assert_eq!(
      parse_answer("no, use tabs"),
      Some(Answer::No(Some("use tabs".into())))
    );
    assert_eq!(parse_answer("d"), Some(Answer::Reason(None)));
    assert_eq!(
      parse_answer("d wrong file"),
      Some(Answer::Reason(Some("wrong file".into())))
    );
  }
  #[test]
  fn unclear_answers_are_asked_again() {
    for line in ["", "   ", "maybe", "yep", "nope", "1", "?", "a", "all"] {
      assert_eq!(parse_answer(line), None, "{line:?}");
    }
  }
  #[test]
  fn pop_char_removes_whole_utf8_characters() {
    let mut line = "aü".as_bytes().to_vec();
    assert!(pop_char(&mut line));
    assert_eq!(line, b"a");
    assert!(pop_char(&mut line));
    assert!(line.is_empty());
    assert!(!pop_char(&mut line));
  }
  #[test]
  fn diffs_are_coloured_by_line_kind() {
    let diff = "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new\n same\n";
    let plain = render_change("Edit x (+1 -1)", diff, false);
    assert_eq!(plain, format!("Edit x (+1 -1)\n{diff}"));
    let coloured = render_change("Edit x (+1 -1)", diff, true);
    let t = theme::current();
    assert!(coloured.contains(&format!("{}+new{Reset}", t.diff_added)));
    assert!(coloured.contains(&format!("{}-old{Reset}", t.diff_removed)));
    assert!(coloured.contains(&format!("{BOLD}+++ b/x{Reset}")));
  }
  #[test]
  fn changes_are_laid_out_under_the_call() {
    let diff = "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new line that is a bit \
                too long\n";
    let change = Change {
      title: "edit_file x",
      summary: "Edit x (+1 -1)",
      diff,
    };
    let out = render_change_layout(&change, 30, false);
    assert_eq!(
      out,
      " ● edit_file x\n   ⎿ Edit x (+1 -1)\n     --- a/x\n     +++ b/x\n     \
       @@ -1 +1 @@\n     -old\n     +new line that is a bit \n       too \
       long\n"
    );
  }

  #[test]
  fn moves_and_deletes_are_laid_out_like_changes() {
    let change = Change {
      title: "move_file a.rs → b.rs",
      summary: "Move a.rs to b.rs",
      diff: "rename from a.rs\nrename to b.rs\n",
    };
    assert_eq!(
      render_change_layout(&change, 40, false),
      " ● move_file a.rs → b.rs\n   ⎿ Move a.rs to b.rs\n     rename from \
       a.rs\n     rename to b.rs\n"
    );
    let diff = "--- a/x\n+++ /dev/null\n@@ -1,50 +0,0 @@\n-gone\n… 49 more \
                lines not shown\n";
    let coloured = render_change("Delete x (50 lines)", diff, true);
    let t = theme::current();
    assert!(coloured.contains(&format!("{}-gone{Reset}", t.diff_removed)));
    assert!(coloured.contains(&format!("{}… 49 more", t.dim)));
  }

  fn type_keys(
    keys: &mut LineKeys,
    events: &[crossterm::event::KeyEvent],
  ) -> (String, Option<Line>) {
    let mut echoed = String::new();
    for &event in events {
      let (echo, done) = keys.key(event);
      echoed.push_str(&echo);
      if done.is_some() {
        return (echoed, done);
      }
    }
    (echoed, None)
  }

  #[test]
  fn keys_make_a_line_and_echo_it() {
    use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
    let plain = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
    let shift = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::SHIFT);
    let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
    let enter = KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE);
    let back = KeyEvent::new(KeyCode::Backspace, KeyModifiers::NONE);
    let mut keys = LineKeys::default();
    let (echo, line) = type_keys(
      &mut keys,
      &[
        plain('n'),
        plain(':'),
        plain(' '),
        shift('W'),
        plain('x'),
        back,
        plain('ü'),
        enter,
      ],
    );
    assert_eq!(echo, "n: Wx\x08 \x08ü\r\n");
    assert_eq!(line, Some(Line::Text("n: Wü".into())));

    // Ctrl+U clears what was typed, one erase per character.
    let (echo, line) =
      type_keys(&mut keys, &[plain('ä'), plain('b'), ctrl('u'), plain('y')]);
    assert_eq!(echo, "äb\x08 \x08\x08 \x08y");
    assert_eq!(line, None);
    assert_eq!(
      type_keys(&mut keys, &[enter]).1,
      Some(Line::Text("y".into()))
    );
  }

  #[test]
  fn ctrl_c_interrupts_and_ctrl_d_ends_an_empty_line() {
    use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
    let plain = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE);
    let ctrl = |c| KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL);
    let mut keys = LineKeys::default();
    assert_eq!(
      type_keys(&mut keys, &[plain('y'), ctrl('c')]),
      ("y^C\r\n".into(), Some(Line::Interrupted))
    );
    assert_eq!(
      type_keys(&mut keys, &[ctrl('d')]),
      ("\r\n".into(), Some(Line::Eof))
    );
    // Not on a line with text; nor do arrows, Alt+keys or releases type.
    let alt = KeyEvent::new(KeyCode::Char('x'), KeyModifiers::ALT);
    let up = KeyEvent::new(KeyCode::Up, KeyModifiers::NONE);
    let mut release = plain('z');
    release.kind = KeyEventKind::Release;
    let (echo, line) =
      type_keys(&mut keys, &[plain('s'), ctrl('d'), alt, up, release]);
    assert_eq!((echo.as_str(), line), ("s", None));
    // AltGr (Ctrl+Alt) still types its character.
    let altgr = KeyEvent::new(
      KeyCode::Char('@'),
      KeyModifiers::CONTROL | KeyModifiers::ALT,
    );
    assert_eq!(type_keys(&mut keys, &[altgr]).0, "@");
    assert_eq!(keys.line, "s@");
  }
}
