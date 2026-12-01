//! A helper's events as text for its view: what the main chat would have
//! printed for them, laid out the same way (`› message`, the `●` answer in
//! Markdown, `● tool` lines with `⎿ result`, diffs, the dim footer), but
//! built as a string instead of written to the terminal. The view replays
//! the helper's buffer through it when it opens, then feeds it each new
//! event, so the helper's output streams in while the input box is up.
//!
//! Nothing here animates: what a helper does right now is in its panel
//! row.

use std::io::Write;
use std::sync::{Arc, Mutex};

use chook_protocol::{Event, NoticeKind, Outcome};

use crate::render::Renderer;
use crate::theme;
use crate::ui::{self, paint};
use crate::wrap;

/// A `Write` whose bytes the transcript takes out after each event.
#[derive(Clone, Default)]
struct Sink(Arc<Mutex<Vec<u8>>>);

impl Write for Sink {
  fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
    self.0.lock().expect("sink").extend_from_slice(buf);
    Ok(buf.len())
  }

  fn flush(&mut self) -> std::io::Result<()> {
    Ok(())
  }
}

/// Turns one helper's events into the text of its view.
pub struct Transcript {
  columns: usize,
  colors: bool,
  sink: Sink,
  answer: Option<Renderer<Sink>>,
  /// The last line on screen is blank (or nothing was written yet).
  gap: bool,
  /// The text written so far ends inside a line.
  open_line: bool,
}

impl Transcript {
  pub fn new(columns: usize, colors: bool) -> Transcript {
    Transcript {
      columns,
      colors,
      sink: Sink::default(),
      answer: None,
      gap: true,
      open_line: false,
    }
  }

  fn take(&mut self) -> String {
    let bytes = std::mem::take(&mut *self.sink.0.lock().expect("sink"));
    String::from_utf8_lossy(&bytes).into_owned()
  }

  /// Text for the start of a block: a blank line before it.
  fn block(&mut self, out: &mut String) {
    self.end_answer(out);
    if self.open_line {
      out.push('\n');
      self.open_line = false;
    }
    if !self.gap {
      out.push('\n');
      self.gap = true;
    }
  }

  /// A finished line (or lines) that belong to the block before.
  fn line(&mut self, out: &mut String, text: &str) {
    self.end_answer(out);
    if self.open_line {
      out.push('\n');
      self.open_line = false;
    }
    out.push_str(text);
    if !text.ends_with('\n') {
      out.push('\n');
    }
    self.gap = false;
  }

  fn end_answer(&mut self, out: &mut String) {
    if let Some(mut r) = self.answer.take() {
      let _ = r.finish();
      out.push_str(&self.take());
      self.open_line = false;
      self.gap = false;
    }
  }

  /// A note of the view itself (not from the helper), dim.
  pub fn note(&mut self, text: &str) -> String {
    let mut out = String::new();
    let dim = theme::current().dim;
    let text = paint(dim, text, self.colors);
    let laid = wrap::block(&text, "", "", self.columns, self.colors);
    self.line(&mut out, &laid);
    out
  }

  /// The text one event adds.
  pub fn event(&mut self, event: &Event) -> String {
    let t = theme::current();
    let colors = self.colors;
    let columns = self.columns;
    let mut out = String::new();
    match event {
      Event::UserMessage { text, attachments } => {
        self.block(&mut out);
        let marker = paint(t.dim, &format!("{} ", ui::PROMPT), colors);
        let text = paint(t.dim, text, colors);
        let laid = wrap::block(&text, &marker, "  ", columns, colors);
        self.line(&mut out, &laid);
        // A helper's view shows its files as lines: no pictures there.
        for a in attachments {
          let line = paint(t.dim, &crate::attachments::text_line(a), colors);
          self.line(&mut out, &format!("  {line}\n"));
        }
      }
      Event::ToolAttachments { attachments, .. } => {
        for a in attachments {
          let line = paint(t.dim, &crate::attachments::text_line(a), colors);
          self.line(&mut out, &format!("  {line}\n"));
        }
      }
      Event::AssistantDelta { text } => {
        if self.answer.is_none() {
          self.block(&mut out);
          let cols = self.columns;
          let mut r = Renderer::with_layout(
            self.sink.clone(),
            Box::new(move || cols),
            colors,
          );
          let bullet = paint(t.heading, ui::BULLET, colors);
          r.set_block(&format!("{bullet} "), "  ");
          self.answer = Some(r);
        }
        if let Some(r) = &mut self.answer {
          let _ = r.feed(text);
        }
        let more = self.take();
        if !more.is_empty() {
          self.open_line = !more.ends_with('\n');
          self.gap = false;
        }
        out.push_str(&more);
      }
      Event::RequestFinished { .. } => self.end_answer(&mut out),
      Event::ToolFinished {
        outcome,
        title,
        detail,
        ..
      } => {
        if title.is_some() {
          self.block(&mut out);
        }
        let text = crate::anim::final_lines(
          anim_outcome(*outcome),
          title.as_deref(),
          detail.as_deref(),
          columns,
          colors,
        );
        if !text.is_empty() {
          self.line(&mut out, &text);
        }
      }
      Event::ChangeShown {
        title,
        summary,
        diff,
      } => {
        self.block(&mut out);
        let change = crate::approval::Change {
          title,
          summary,
          diff,
        };
        let text = crate::approval::change_text(&change, columns, colors);
        self.line(&mut out, &text);
      }
      // The question itself is put to the user above the box, with the
      // change; the transcript keeps one line for it, and the answer.
      Event::ApprovalRequested(r) => {
        self.block(&mut out);
        let text = format!(" ◆ asks: {} {}", r.verb, r.title);
        let text = wrap::truncate(&text, columns.saturating_sub(1));
        self.line(&mut out, &paint(t.inline_code.bold(), &text, colors));
      }
      Event::ApprovalResolved { decision, .. } => {
        let marker = paint(t.dim, ui::RESULT, colors);
        let word = paint(t.dim, decision_word(*decision), colors);
        self.line(&mut out, &format!("   {marker} answered: {word}"));
      }
      Event::TurnFinished(s) => {
        self.end_answer(&mut out);
        if let Some(e) = &s.error {
          let label = paint(t.diff_removed.bold(), "error:", colors);
          let text = format!("{label} {e}");
          let laid = wrap::block(&text, "", "", columns, colors);
          self.line(&mut out, &laid);
        }
        if s.added || s.interrupted {
          let text = crate::chat::footer_text(
            &s.model,
            &s.usage,
            &s.budget,
            s.interrupted,
          );
          let laid =
            wrap::block(&paint(t.dim, &text, colors), "", "", columns, colors);
          self.line(&mut out, &laid);
        }
      }
      Event::Notice { kind, text } => {
        let style = match kind {
          NoticeKind::Warning => t.inline_code,
          NoticeKind::Error => t.diff_removed,
          NoticeKind::Note | NoticeKind::Approval => t.dim,
        };
        let laid =
          wrap::block(&paint(style, text, colors), "", "", columns, colors);
        self.line(&mut out, &laid);
      }
      Event::Error { message } => {
        let label = paint(t.diff_removed.bold(), "error:", colors);
        let laid =
          wrap::block(&format!("{label} {message}"), "", "", columns, colors);
        self.line(&mut out, &laid);
      }
      _ => {}
    }
    out
  }
}

fn anim_outcome(o: Outcome) -> crate::anim::Outcome {
  match o {
    Outcome::Done => crate::anim::Outcome::Done,
    Outcome::Failed => crate::anim::Outcome::Failed,
    Outcome::Skipped => crate::anim::Outcome::Skipped,
  }
}

fn decision_word(d: chook_protocol::Decision) -> &'static str {
  use chook_protocol::Decision::*;
  match d {
    Yes => "yes",
    Session => "yes, for the session",
    Permanent => "yes, always",
    No => "no",
    Decline => "no, with a reason",
    Quit => "stop",
    Unavailable => "nobody could be asked",
  }
}

/// `text` with every line break as CR LF: the view writes it while the
/// terminal is in raw mode, where a bare line feed would not return to
/// the first column.
pub fn crlf(text: &str) -> String {
  let mut out = String::with_capacity(text.len() + text.len() / 32);
  let mut prev = '\0';
  for c in text.chars() {
    if c == '\n' && prev != '\r' {
      out.push('\r');
    }
    out.push(c);
    prev = c;
  }
  out
}

#[cfg(test)]
mod tests {
  use super::*;
  use chook_protocol::{TurnOutcome, TurnSummary, Usage};

  fn all(t: &mut Transcript, events: &[Event]) -> String {
    events.iter().map(|e| t.event(e)).collect()
  }

  #[test]
  fn a_turn_reads_like_the_main_chat() {
    let mut t = Transcript::new(40, false);
    let out = all(
      &mut t,
      &[
        Event::UserMessage {
          text: "fix the login".into(),
          attachments: Vec::new(),
        },
        Event::RequestStarted { model: "m".into() },
        Event::AssistantDelta {
          text: "Looking at ".into(),
        },
        Event::AssistantDelta { text: "it.".into() },
        Event::RequestFinished { interrupted: false },
        Event::ToolStarted {
          id: "1".into(),
          tool: "read_file".into(),
          label: "reading a.rs".into(),
          step: false,
        },
        Event::ToolFinished {
          id: "1".into(),
          outcome: Outcome::Done,
          title: Some("read a.rs".into()),
          detail: Some("3 lines".into()),
          tool: Some("read_file".into()),
        },
        Event::TurnFinished(TurnSummary {
          outcome: TurnOutcome::Answer,
          model: "m".into(),
          usage: Usage {
            prompt_tokens: Some(10),
            completion_tokens: Some(5),
            elapsed_ms: 1200,
            ..Usage::default()
          },
          budget: Default::default(),
          interrupted: false,
          added: true,
          nothing: false,
          returned: None,
          retry: false,
          max_rounds: 30,
          error: None,
          limit: None,
          summarized: false,
        }),
      ],
    );
    assert_eq!(
      out,
      " › fix the login\n\n ● Looking at it.\n\n ● read a.rs\n   ⎿ 3 lines\n \
       m · 10→5 tokens · 1.2s\n"
    );
  }

  #[test]
  fn streaming_in_pieces_gives_the_same_text() {
    let text = "One two three four five six seven eight nine ten.";
    let mut whole = Transcript::new(30, false);
    let a = all(
      &mut whole,
      &[
        Event::AssistantDelta { text: text.into() },
        Event::RequestFinished { interrupted: false },
      ],
    );
    let mut pieces = Transcript::new(30, false);
    let mut events: Vec<Event> = text
      .as_bytes()
      .chunks(3)
      .map(|c| Event::AssistantDelta {
        text: String::from_utf8_lossy(c).into_owned(),
      })
      .collect();
    events.push(Event::RequestFinished { interrupted: false });
    let b = all(&mut pieces, &events);
    assert_eq!(a, b);
    for line in a.lines() {
      assert!(wrap::width(line) < 30, "{line:?}");
    }
  }

  #[test]
  fn approvals_take_a_line_and_their_answer() {
    let mut t = Transcript::new(60, false);
    let request = chook_protocol::ApprovalRequest {
      id: 3,
      title: "edit_file README.md".into(),
      summary: "Edit README.md (+1 -1)".into(),
      diff: "-a\n+b\n".into(),
      verb: "apply?".into(),
      class: "edit".into(),
      target: "edit of README.md".into(),
      answers: vec![],
      session_rule: None,
      permanent_rule: None,
      permanent_file: None,
      choices: Vec::new(),
      unconfined: false,
    };
    let out = all(
      &mut t,
      &[
        Event::ApprovalRequested(request),
        Event::ApprovalResolved {
          id: 3,
          decision: chook_protocol::Decision::Session,
        },
      ],
    );
    assert_eq!(
      out,
      " ◆ asks: apply? edit_file README.md\n   ⎿ answered: yes, for the \
       session\n"
    );
  }

  #[test]
  fn notices_and_errors_and_notes() {
    let mut t = Transcript::new(40, false);
    let out = all(
      &mut t,
      &[
        Event::Notice {
          kind: NoticeKind::Warning,
          text: "careful".into(),
        },
        Event::Error {
          message: "boom".into(),
        },
      ],
    );
    assert_eq!(out, " careful\n error: boom\n");
    assert_eq!(
      t.note("earlier output not kept"),
      " earlier output not kept\n"
    );
  }

  #[test]
  fn raw_mode_line_breaks() {
    assert_eq!(crlf("a\nb\r\nc\n"), "a\r\nb\r\nc\r\n");
  }
}
