//! A continued conversation in the chat (`/resume`, `chook -c`, `chook
//! --resume`, a restart): what was said before, drawn as it looked when
//! it happened. Questions with the `›` band, answers as Markdown, each
//! tool call as its final line with its result's summary (a command
//! with the last lines of its output), and where the conversation was
//! compacted: the summary the model got in place of the messages above
//! it, and the compaction's own line.
//!
//! A long conversation is not drawn whole at once: the most recent part
//! comes first (whole questions with their answers, a few screens of
//! them), with a line above it that says how many messages are earlier.
//! In the full screen that line carries a mark ([`ANCHOR`], an OSC
//! sequence of chook's own) that tells the full screen where it is; when
//! the view comes near it (scrolling up, Home, a search), the full
//! screen asks the chat for the part before ([`earlier`]) and puts it in
//! place of the line. Inline and without a terminal, the line says how
//! to get the whole conversation instead.

use std::sync::{Arc, Mutex};

use chook_core::store::{Conversation, Entry};
use chook_protocol as p;

use crate::anim::Outcome;
use crate::theme;
use crate::ui;
use crate::wrap;

/// The OSC number of the mark on the line of the earlier messages (see
/// the module's documentation): `ESC ] 7717 ; earlier ; TOKEN BEL`.
pub const ANCHOR: &str = "7717";

/// Lines of a command's output shown under its line, as live.
const TAIL: usize = 4;

/// A conversation as the chat draws it.
#[derive(Debug, Default)]
pub struct Past {
  /// The conversation's id.
  pub id: String,
  /// What is drawn, in order.
  pub items: Vec<Item>,
  /// The last command's line and its saved output (Ctrl+O shows it).
  pub last_output: Option<(String, String)>,
}

/// One block of the transcript, and the message it comes from.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
  pub msg: usize,
  pub kind: Kind,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
  /// A question (or a message sent while the model worked), its files,
  /// and the line about passages recalled for it.
  User {
    text: String,
    files: Vec<p::Attachment>,
    recalled: Option<String>,
  },
  /// The text of an answer.
  Answer { text: String, interrupted: bool },
  /// A tool call's final line: the call and its result's summary; a
  /// command's last lines under it, with how many more there were.
  Tool {
    outcome: Outcome,
    title: String,
    detail: Option<String>,
    tail: Vec<String>,
    more: u64,
    /// The conversation's last command (Ctrl+O shows its output).
    last: bool,
  },
  /// The summary the model got from here on in place of the messages
  /// above.
  Summary { summary: String, created: String },
  /// The line a compaction printed when it happened.
  Compacted { title: String, detail: String },
}

impl Kind {
  fn is_question(&self) -> bool {
    matches!(self, Kind::User { .. })
  }
}

/// The first `max` characters of `s`, with `…` when cut.
fn clip(s: &str, max: usize) -> String {
  match s.char_indices().nth(max) {
    Some((i, _)) => format!("{}…", &s[..i]),
    None => s.to_string(),
  }
}

/// What a tool call's line says once its result is in: the call
/// (`title`), how it went and the result's summary, as the live line
/// did; a command's last lines of output under it.
fn tool_item(
  call: &chook_core::client::ToolCall,
  result: Option<&Entry>,
) -> Kind {
  let Some(result) = result else {
    // The turn ended before the call ran.
    return Kind::Tool {
      outcome: Outcome::Skipped,
      title: chook_core::agent::describe(call, None),
      detail: Some("not run".into()),
      tail: Vec::new(),
      more: 0,
      last: false,
    };
  };
  if call.name == "run_command"
    && let Some(ran) = chook_core::run::read_result(&result.content)
  {
    let lines = ran.lines.unwrap_or(ran.output.len() as u64);
    let tail: Vec<String> = ran.output[ran.output.len().saturating_sub(TAIL)..]
      .iter()
      .map(|l| l.to_string())
      .collect();
    return Kind::Tool {
      outcome: if ran.success {
        Outcome::Done
      } else {
        Outcome::Failed
      },
      title: format!("ran `{}`", clip(ran.command, 70)),
      detail: Some(ran.status.to_string()),
      more: lines.saturating_sub(tail.len() as u64),
      tail,
      last: false,
    };
  }
  let title = chook_core::agent::describe(call, None);
  if result.is_error {
    let first = result.content.lines().next().unwrap_or("");
    return Kind::Tool {
      outcome: Outcome::Failed,
      title,
      detail: Some(clip(first, 160)),
      tail: Vec::new(),
      more: 0,
      last: false,
    };
  }
  let detail = chook_core::agent::result_summary(&call.name, &result.content)
    .unwrap_or_else(|| chook_core::engine::preview(&result.content, 160));
  Kind::Tool {
    outcome: Outcome::Done,
    title,
    detail: (!detail.is_empty()).then_some(detail),
    tail: Vec::new(),
    more: 0,
    last: false,
  }
}

/// The transcript of `conv`: every message, the compactions where they
/// happened.
pub fn build(conv: &Conversation) -> Past {
  use std::collections::HashMap;
  let msgs = &conv.messages;
  // Each call's result, by the call's id.
  let mut results: HashMap<&str, &Entry> = HashMap::new();
  for e in msgs.iter().filter(|e| e.role == "tool") {
    if let Some(id) = e.tool_call_id.as_deref() {
      results.insert(id, e);
    }
  }
  let vision = chook_core::models::info(&conv.model).vision != Some(false);
  let mut items = Vec::new();
  let mut last_output = None;
  let mut last_command = None;
  let mut summarized = 0;
  for i in 0..=msgs.len() {
    // In the order they happened: the divider of a summary before the
    // first message it left word for word, the compaction's line where
    // it ran.
    for c in &conv.compactions {
      if c.upto == i
        && let Some(summary) = &c.summary
      {
        items.push(Item {
          msg: i,
          kind: Kind::Summary {
            summary: summary.clone(),
            created: c.created.format("%Y-%m-%d %H:%M").to_string(),
          },
        });
      }
      if c.at == i {
        let newly = if c.summary.is_some() {
          c.upto.saturating_sub(summarized)
        } else {
          0
        };
        if c.summary.is_some() {
          summarized = c.upto;
        }
        let (title, detail) = crate::repl::compacted_lines(&p::Compacted {
          reason: c.reason.into(),
          tokens_before: c.tokens_before,
          tokens_after: c.tokens_after,
          summarized: newly as u64,
          elided: c.elided.len() as u64,
          at: c.upto as u64,
          archived: 0,
          summary: None,
          model: None,
          note: None,
        });
        items.push(Item {
          msg: i,
          kind: Kind::Compacted { title, detail },
        });
      }
    }
    let Some(e) = msgs.get(i) else { break };
    match e.role.as_str() {
      "user" => {
        let recalled = e
          .recalled
          .as_ref()
          .filter(|r| !r.messages.is_empty())
          .map(|r| {
            let numbers: Vec<u64> =
              r.messages.iter().map(|&n| n as u64).collect();
            let passages = if r.passages > 0 {
              r.passages
            } else {
              numbers.len()
            };
            crate::repl::recalled_line(passages as u32, &numbers, &[])
          });
        items.push(Item {
          msg: i,
          kind: Kind::User {
            text: e.content.clone(),
            files: e
              .attachments
              .iter()
              .map(|a| a.info(&conv.model, vision, false))
              .collect(),
            recalled,
          },
        });
      }
      "assistant" => {
        if !e.content.trim().is_empty() {
          items.push(Item {
            msg: i,
            kind: Kind::Answer {
              text: e.content.clone(),
              interrupted: e.interrupted,
            },
          });
        }
        for call in e.tool_calls.iter().flatten() {
          let result = results.get(call.id.as_str()).copied();
          if call.name == "run_command"
            && let Some(r) = result
          {
            let line = chook_core::run::read_result(&r.content)
              .map_or_else(|| call.name.clone(), |ran| ran.command.into());
            last_output = Some((line, r.content.clone()));
            last_command = Some(items.len());
          }
          items.push(Item {
            msg: i,
            kind: tool_item(call, result),
          });
        }
      }
      _ => {}
    }
  }
  if let Some(Item {
    kind: Kind::Tool { last, .. },
    ..
  }) = last_command.and_then(|n| items.get_mut(n))
  {
    *last = true;
  }
  Past {
    id: conv.id.clone().unwrap_or_default(),
    items,
    last_output,
  }
}

/// How the transcript is drawn.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Look {
  pub columns: usize,
  pub rows: usize,
  pub colors: bool,
  /// On a terminal: margins, wrapping, the band, Markdown. Without, plain
  /// text (`›` before a question, `✓` before a tool call).
  pub layout: bool,
  /// In the full screen, which loads earlier parts as the view comes near
  /// them.
  pub hosted: bool,
}

impl Look {
  /// The chat's terminal (stdout) as it is now.
  pub fn now() -> Look {
    Look {
      columns: ui::columns(),
      rows: ui::rows(),
      colors: crate::chat::stdout_colors(),
      layout: ui::stdout_layout(),
      hosted: crate::fullscreen::guest::hosted(),
    }
  }

  /// At least this many lines are drawn at once: a few screens.
  fn screens(&self) -> usize {
    (self.rows * 4).max(120)
  }
}

/// A dim line, laid out like the chat's notes.
fn note(text: &str, look: &Look) -> String {
  if !look.layout {
    return format!("{text}\n");
  }
  let th = theme::current();
  wrap::block(
    &ui::paint(th.dim, text, look.colors),
    "",
    "",
    look.columns,
    look.colors,
  )
}

/// Markdown laid out as the chat draws answers: `marker` on the first
/// line, `base` before the others.
fn markdown(text: &str, marker: &str, base: &str, look: &Look) -> String {
  let columns = look.columns;
  let mut r = crate::render::Renderer::with_layout(
    Vec::new(),
    Box::new(move || columns),
    look.colors,
  );
  r.set_block(marker, base);
  let _ = r.feed(text);
  let _ = r.finish();
  String::from_utf8_lossy(&r.into_inner()).into_owned()
}

/// One block as the chat drew it live; ends with a line break.
pub fn render_item(kind: &Kind, look: &Look) -> String {
  let th = theme::current();
  let colors = look.colors;
  match kind {
    Kind::User {
      text,
      files,
      recalled,
    } => {
      let mut out = if look.layout {
        let user = th.user(theme::Depth::of_terminal());
        ui::user_block(text, look.columns, colors, &user)
      } else {
        let mut s = String::new();
        for (n, line) in text.trim_end().lines().enumerate() {
          s.push_str(if n == 0 { "› " } else { "  " });
          s.push_str(line);
          s.push('\n');
        }
        if s.is_empty() {
          s.push_str("›\n");
        }
        s
      };
      for a in files {
        out.push_str(&crate::attachments::show(
          a,
          crate::attachments::Graphics::Text,
          look.columns,
          look.rows,
        ));
      }
      if let Some(line) = recalled {
        out.push_str(&note(line, look));
      }
      out
    }
    Kind::Answer { text, interrupted } => {
      let mut out = if look.layout {
        let bullet = ui::paint(th.heading, ui::BULLET, colors);
        markdown(text, &format!("{bullet} "), "  ", look)
      } else {
        format!("{}\n", text.trim_end())
      };
      if *interrupted {
        out.push_str(&note("(the answer was stopped here)", look));
      }
      out
    }
    Kind::Tool {
      outcome,
      title,
      detail,
      tail,
      more,
      last,
    } => {
      if !look.layout {
        let line =
          crate::anim::plain_lines(*outcome, Some(title), detail.as_deref());
        return format!("{line}\n");
      }
      let mut out = crate::anim::final_lines(
        *outcome,
        Some(title),
        detail.as_deref(),
        look.columns,
        colors,
      );
      let width = look.columns.saturating_sub(6);
      for line in tail {
        let line = wrap::truncate(&line.replace('\t', "  "), width);
        out.push_str(&ui::paint(th.dim, &format!("    {line}"), colors));
        out.push('\n');
      }
      if *more > 0 && !tail.is_empty() {
        let s = if *more == 1 { "" } else { "s" };
        let hint = if *last { " · Ctrl+O shows all" } else { "" };
        out.push_str(&ui::paint(
          th.dim,
          &format!("    … {more} more line{s}{hint}"),
          colors,
        ));
        out.push('\n');
      }
      out
    }
    Kind::Summary { summary, created } => {
      let mut out =
        note(&format!("── earlier part summarised · {created} ──"), look);
      out.push_str(&note(
        "from here on the model had this summary in place of the messages \
         above:",
        look,
      ));
      out.push('\n');
      if look.layout {
        out.push_str(&markdown(summary.trim(), "  ", "  ", look));
      } else {
        out.push_str(summary.trim());
        out.push('\n');
      }
      out.push('\n');
      out.push_str(&note("── end of the summary ──", look));
      out
    }
    Kind::Compacted { title, detail } => {
      if !look.layout {
        let line =
          crate::anim::plain_lines(Outcome::Done, Some(title), Some(detail));
        return format!("{line}\n");
      }
      crate::anim::final_lines(
        Outcome::Done,
        Some(title),
        Some(detail),
        look.columns,
        colors,
      )
    }
  }
}

/// The line above a part drawn while `n` messages come before it.
fn earlier_line(past: &Past, from: usize, look: &Look) -> String {
  let n = past.items.get(from).map_or(0, |i| i.msg);
  let what = if n == 1 {
    "1 earlier message".to_string()
  } else {
    format!("{} earlier messages", thousands(n))
  };
  let (text, mark) = if look.hosted {
    (
      format!("↑ {what} · scroll up to see them"),
      format!("\x1b]{ANCHOR};earlier;{}:{from}\x07", past.id),
    )
  } else {
    (
      format!(
        "↑ {what} are not shown here · /save writes the whole \
         conversation to a file"
      ),
      String::new(),
    )
  };
  format!("{mark}{}", note(&text, look))
}

/// `1,612`.
fn thousands(n: usize) -> String {
  let digits = n.to_string();
  let mut out = String::new();
  for (i, c) in digits.chars().enumerate() {
    if i > 0 && (digits.len() - i).is_multiple_of(3) {
      out.push(',');
    }
    out.push(c);
  }
  out
}

/// The items `from..end` drawn, a blank line between blocks (none after
/// the last); with the line about the earlier messages on top when
/// `from` is not the start.
fn draw(past: &Past, from: usize, blocks: Vec<String>, look: &Look) -> String {
  let mut out = String::new();
  if from > 0 {
    out.push_str(&earlier_line(past, from, look));
    if !blocks.is_empty() && look.layout {
      out.push('\n');
    }
  }
  // On a terminal a blank line comes before each block, as live.
  out.push_str(&blocks.join(if look.layout { "\n" } else { "" }));
  out
}

/// Where the part that ends before `end` starts, and its blocks: whole
/// questions with what followed them, at least `min` lines; a single
/// turn longer than four times that is cut.
fn part(
  past: &Past,
  end: usize,
  min: usize,
  look: &Look,
) -> (usize, Vec<String>) {
  let mut blocks = Vec::new();
  let mut lines = 0;
  let mut start = end;
  while start > 0 {
    start -= 1;
    let text = render_item(&past.items[start].kind, look);
    lines += text.matches('\n').count() + 1;
    blocks.push(text);
    if (lines >= min && past.items[start].kind.is_question())
      || lines >= min.saturating_mul(4)
    {
      break;
    }
  }
  blocks.reverse();
  (start, blocks)
}

/// The most recent part of `past` drawn, and the item it starts at (0:
/// all of it).
pub fn recent(past: &Past, look: &Look) -> (String, usize) {
  let (from, blocks) = part(past, past.items.len(), look.screens(), look);
  (draw(past, from, blocks, look), from)
}

/// What the full screen shows of the conversation drawn last.
struct Shown {
  past: Arc<Past>,
  /// The first item drawn so far.
  from: usize,
}

static SHOWN: Mutex<Option<Shown>> = Mutex::new(None);

/// The conversation just drawn from item `from` on, for [`earlier`].
pub fn set_shown(past: Arc<Past>, from: usize) {
  if let Ok(mut s) = SHOWN.lock() {
    *s = Some(Shown { past, from });
  }
}

/// The part before the one drawn last of the conversation (`token`, as
/// its mark said), at `columns`: a few screens of it, or with `all`
/// everything that is left. Err when the mark is not the latest one of
/// what is shown.
pub fn earlier(
  token: &str,
  columns: usize,
  rows: usize,
  all: bool,
) -> Result<String, String> {
  let mut guard = SHOWN.lock().map_err(|_| "busy".to_string())?;
  let shown = guard.as_mut().ok_or("nothing earlier to show")?;
  if token != format!("{}:{}", shown.past.id, shown.from) {
    return Err("that part is not shown any more".into());
  }
  let mut look = Look::now();
  look.columns = columns.max(wrap::MIN_COLUMNS);
  look.rows = rows.max(8);
  look.hosted = true;
  let past = Arc::clone(&shown.past);
  let min = if all { usize::MAX } else { look.screens() };
  let (from, blocks) = part(&past, shown.from, min, &look);
  shown.from = from;
  Ok(draw(&past, from, blocks, &look))
}

#[cfg(test)]
mod tests {
  use super::*;
  use chook_core::client::ToolCall;
  use chook_core::store::{CompactReason, Compaction};

  fn plain() -> Look {
    Look {
      columns: 80,
      rows: 24,
      colors: false,
      layout: false,
      hosted: false,
    }
  }

  fn laid() -> Look {
    Look {
      layout: true,
      ..plain()
    }
  }

  fn answer(text: &str, calls: &[(&str, &str, &str)]) -> Entry {
    if calls.is_empty() {
      return Entry::assistant(text, "m", false);
    }
    let calls = calls
      .iter()
      .map(|(id, name, args)| ToolCall {
        id: id.to_string(),
        name: name.to_string(),
        arguments: args.to_string(),
      })
      .collect();
    Entry::tool_calls(text, "m", calls)
  }

  fn result(id: &str, text: &str) -> Entry {
    Entry::tool_result(id, text)
  }

  fn conversation(messages: Vec<Entry>) -> Conversation {
    let mut c = Conversation::new("p", "m", None);
    c.id = Some("2026-12-01_15-43-40".into());
    c.messages = messages;
    c
  }

  fn text(past: &Past, look: &Look) -> String {
    let blocks = past
      .items
      .iter()
      .map(|i| render_item(&i.kind, look))
      .collect();
    wrap::strip_ansi(&draw(past, 0, blocks, look))
  }

  #[test]
  fn questions_answers_and_tool_calls_look_as_they_did() {
    let conv = conversation(vec![
      Entry::user("fix the build"),
      answer(
        "Let me look.",
        &[
          ("a", "read_file", r#"{"path":"src/main.rs"}"#),
          ("b", "run_command", r#"{"command":"cargo build"}"#),
        ],
      ),
      result("a", "fn main() {}\n// two\n"),
      result(
        "b",
        "$ cargo build\nexit 101 · 4.2 s · 38 lines, 1.2 KB\n```\none\ntwo\n\
         three\nfour\nerror: could not compile\n```",
      ),
      answer("It builds now: **fixed**.", &[]),
    ]);
    let past = build(&conv);
    assert_eq!(past.items.len(), 5);
    let out = text(&past, &laid());
    let lines: Vec<&str> = out.lines().map(str::trim_end).collect();
    assert_eq!(
      lines,
      [
        " › fix the build",
        "",
        " ● Let me look.",
        "",
        " ● read src/main.rs",
        "   ⎿ 2 lines",
        "",
        " ● ran `cargo build`",
        "   ⎿ exit 101 · 4.2 s · 38 lines, 1.2 KB",
        "    two",
        "    three",
        "    four",
        "    error: could not compile",
        "    … 34 more lines · Ctrl+O shows all",
        "",
        " ● It builds now: fixed.",
      ]
    );
    assert_eq!(past.last_output.as_ref().unwrap().0, "cargo build");
    // Without a terminal: plain lines.
    let out = text(&past, &plain());
    assert!(out.starts_with("› fix the build\nLet me look.\n"), "{out}");
    assert!(out.contains("✗ ran `cargo build`: exit 101"), "{out}");
  }

  #[test]
  fn compactions_show_the_summary_and_their_line() {
    let mut conv = conversation(vec![
      Entry::user("first question"),
      answer("first answer", &[]),
      Entry::user("second question"),
      answer("second answer", &[]),
    ]);
    conv.compactions.push(Compaction {
      upto: 2,
      at: 4,
      summary: Some("The user asked the first question.".into()),
      elided: Vec::new(),
      reason: CompactReason::Manual,
      created: chrono::Local::now(),
      model: None,
      focus: None,
      tokens_before: 145_000,
      tokens_after: 41_000,
      archived: true,
      tasks: Vec::new(),
    });
    let out = text(&build(&conv), &laid());
    let first = out.find("first answer").unwrap();
    let divider = out.find("earlier part summarised").unwrap();
    let summary = out.find("The user asked the first question.").unwrap();
    let second = out.find("second question").unwrap();
    let line = out
      .find("compacted the conversation: 145k tokens → 41k tokens")
      .unwrap();
    assert!(first < divider && divider < summary && summary < second);
    assert!(second < line, "{out}");
    assert!(out.contains("2 messages summarized"), "{out}");
  }

  #[test]
  fn a_long_conversation_starts_with_its_last_part() {
    let mut messages = Vec::new();
    for n in 0..200 {
      messages.push(Entry::user(format!("question {n}")));
      messages.push(answer(&format!("answer {n}\n\nmore\n\nand more"), &[]));
    }
    let past = build(&conversation(messages));
    let mut look = laid();
    look.hosted = true;
    let (out, from) = recent(&past, &look);
    assert!(from > 0 && from < past.items.len() - 2, "{from}");
    // It starts at a question, after the line about the earlier ones.
    assert!(past.items[from].kind.is_question());
    let mark = format!("\x1b]{ANCHOR};earlier;2026-12-01_15-43-40:{from}\x07");
    assert!(out.starts_with(&mark));
    let text = wrap::strip_ansi(&out[mark.len()..]);
    let first = text.lines().next().unwrap();
    assert_eq!(
      first.trim(),
      format!("↑ {from} earlier messages · scroll up to see them")
    );
    assert!(text.contains("question 199") && text.contains("answer 199"));
    // The earlier parts, until the start; a token that is not the latest
    // gets nothing.
    set_shown(Arc::new(past), from);
    let token = format!("2026-12-01_15-43-40:{from}");
    let before = earlier(&token, 80, 24, false).unwrap();
    assert!(
      wrap::strip_ansi(&before).contains(&format!("answer {}", from / 2 - 1))
    );
    assert!(earlier(&token, 80, 24, false).is_err());
    let next = before
      .split(";earlier;")
      .nth(1)
      .and_then(|r| r.split('\x07').next())
      .unwrap()
      .to_string();
    let rest = earlier(&next, 80, 24, true).unwrap();
    assert!(rest.contains("question 0"));
    assert!(!rest.contains(ANCHOR), "everything is there now");
  }

  #[test]
  fn numbers_have_separators() {
    assert_eq!(thousands(7), "7");
    assert_eq!(thousands(1612), "1,612");
    assert_eq!(thousands(1_234_567), "1,234,567");
  }
}
