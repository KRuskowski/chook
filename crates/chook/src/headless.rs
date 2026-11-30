//! chook for scripts and CI (see docs/scripting.md): `--output json`
//! prints one [`RunResult`] at the end, `--output stream-json` every event
//! of the engine as one JSON line (the protocol's `Event`, the same as the
//! params of `chook serve`'s `event` notifications) and the result as the
//! last line, and `--input stream-json` takes one message per line on
//! stdin (the protocol's `SendParams`).
//!
//! Nobody can be asked here: every approval is answered `unavailable`, so
//! a call that needs a yes is refused (the model is told) unless the mode
//! (`--yes`) or a rule allows it. The exit code says how the run ended.

use std::io::{BufRead, Write};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Instant;

use anyhow::{Result, anyhow};
use chook_core::chat::Session;
use chook_core::engine::{Engine, Opening, Start};
use chook_protocol::{
  self as p, Decision, Event, NoticeKind, Outcome, RunResult, SendParams,
  ToolCallSummary, TurnOutcome, TurnSummary, Usage,
};
use clap::ValueEnum;
use tokio::sync::mpsc;

/// `--output`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum OutputFormat {
  /// The answer as text, as usual.
  #[default]
  Text,
  /// One JSON object at the end.
  Json,
  /// Every event as one JSON line, and the result as the last.
  StreamJson,
}

/// `--input`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum InputFormat {
  /// The question from the arguments and stdin.
  #[default]
  Text,
  /// One message per line on stdin: `{"text": "..."}`.
  StreamJson,
}

/// Exit codes (docs/scripting.md).
pub mod code {
  /// The model answered.
  pub const OK: i32 = 0;
  /// Something failed: the provider, the network, the setup, a message.
  pub const ERROR: i32 = 1;
  /// A call needed a yes nobody could give, or a hook refused the
  /// question.
  pub const REFUSED: i32 = 3;
  /// `--max-turns`, `--max-cost`, or a limit of `[agent]`: its rounds
  /// (`max_rounds`), a loop, its cost per question (`max_turn_cost`).
  pub const LIMIT: i32 = 4;
  /// Stopped (Ctrl+C, `q`).
  pub const STOPPED: i32 = 130;
}

/// What the run is about.
pub struct Run {
  pub output: OutputFormat,
  pub input: InputFormat,
  /// The question of the command line (may be empty with stream input).
  pub first: String,
  /// Files for the first question.
  pub files: Vec<chook_core::attach::Attachment>,
  /// Files of `-a`, read through the engine.
  pub paths: Vec<std::path::PathBuf>,
  pub start: Start,
  pub max_rounds: Option<usize>,
  pub max_cost: Option<f64>,
}

/// What a run gathers from the events.
#[derive(Default)]
struct Tally {
  /// The text of the request that runs.
  answer: String,
  requests: u64,
  refused: Vec<String>,
  usage: Usage,
  cost: Option<f64>,
  turns: u64,
  /// The question a hook refused.
  hook_refused: bool,
}

impl Tally {
  fn add(&mut self, s: &TurnSummary) {
    let sum = |a: Option<u64>, b: Option<u64>| match (a, b) {
      (None, None) => None,
      (a, b) => Some(a.unwrap_or(0) + b.unwrap_or(0)),
    };
    let u = &s.usage;
    self.usage.prompt_tokens = sum(self.usage.prompt_tokens, u.prompt_tokens);
    self.usage.completion_tokens =
      sum(self.usage.completion_tokens, u.completion_tokens);
    self.usage.cache_read = sum(self.usage.cache_read, u.cache_read);
    self.usage.cache_write = sum(self.usage.cache_write, u.cache_write);
    self.usage.elapsed_ms += u.elapsed_ms;
    if let Some(c) = u.cost {
      self.cost = Some(self.cost.unwrap_or(0.0) + c);
      self.usage.cost = self.cost;
    }
  }
}

/// A line for stdout: JSON, compact.
fn print_line(v: &impl serde::Serialize) {
  if let Ok(text) = serde_json::to_string(v) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{text}");
    let _ = out.flush();
  }
}

/// Prints a result for a run that could not start (`--output json`
/// and `stream-json` always end with one).
pub fn print_failure(output: OutputFormat, error: &str) {
  if output == OutputFormat::Text {
    return;
  }
  print_line(&RunResult {
    kind: "result".into(),
    outcome: "error".into(),
    exit_code: code::ERROR,
    answer: String::new(),
    session_id: None,
    model: String::new(),
    provider: String::new(),
    turns: 0,
    requests: 0,
    tool_calls: Vec::new(),
    usage: Usage::default(),
    cost: None,
    refused: Vec::new(),
    error: Some(error.to_string()),
    duration_ms: 0,
  });
}

/// Runs the questions and prints what `run.output` says.
pub async fn run(session: Session, run: Run) -> Result<ExitCode> {
  let started = Instant::now();
  let provider = session.provider.name.clone();
  let (tx, mut rx) = mpsc::unbounded_channel::<Event>();
  let sink: chook_core::events::Sink = Arc::new(move |e| {
    let _ = tx.send(e);
  });
  let opening = Opening {
    start: run.start.clone(),
    one_shot: true,
    quiet: true,
    max_rounds: run.max_rounds,
    max_cost: run.max_cost,
    hard_limits: true,
  };
  let (engine, task) = Engine::start(session, opening, sink)?;
  let stream = run.output == OutputFormat::StreamJson;
  let mut first_files = run.files;
  let cwd = std::env::current_dir().unwrap_or_default();
  for path in &run.paths {
    let (name, bytes) = engine
      .read_attachment(cwd.join(path))
      .await
      .map_err(|e| e.context(format!("cannot attach {}", path.display())))?;
    first_files.push(chook_core::attach::from_bytes(&name, &bytes)?);
  }
  let before = engine
    .history()
    .await
    .map(|h| h.messages.len())
    .unwrap_or(0);
  // Messages: the command line's first, then stdin's lines.
  let (lines_tx, mut lines) = mpsc::unbounded_channel::<Result<SendParams>>();
  if !run.first.trim().is_empty() || !first_files.is_empty() {
    let _ = lines_tx.send(Ok(SendParams {
      text: run.first.clone(),
      attachments: Vec::new(),
      command: None,
    }));
  }
  if run.input == InputFormat::StreamJson {
    let tx = lines_tx.clone();
    std::thread::spawn(move || {
      for (n, line) in std::io::stdin().lock().lines().enumerate() {
        let Ok(line) = line else { break };
        if line.trim().is_empty() {
          continue;
        }
        let parsed = serde_json::from_str::<SendParams>(&line).map_err(|e| {
          anyhow!("line {} of stdin is not a message: {e}", n + 1)
        });
        if tx.send(parsed).is_err() {
          break;
        }
      }
    });
  }
  drop(lines_tx);
  let mut tally = Tally::default();
  let mut files = Some(first_files);
  let mut last: Option<TurnSummary> = None;
  let mut failure: Option<String> = None;
  while let Some(next) = lines.recv().await {
    let params = match next {
      Ok(p) => p,
      Err(e) => {
        failure = Some(format!("{e:#}"));
        break;
      }
    };
    let mut attached = files.take().unwrap_or_default();
    match engine.attachments_of(&params.attachments) {
      Ok(more) => attached.extend(more),
      Err(e) => {
        failure = Some(format!("{e:#}"));
        break;
      }
    }
    // `/name args` of a custom command, as in the chat.
    let call = params
      .command
      .clone()
      .or_else(|| custom_call(&engine, &params.text));
    let sent = match call {
      Some(call) => engine.send_command(call, attached).map(|_| ()),
      None => {
        engine.send_with(params.text, attached);
        Ok(())
      }
    };
    if let Err(e) = sent {
      failure = Some(format!("{e:#}"));
      break;
    }
    tally.turns += 1;
    let summary = follow(&engine, &mut rx, &mut tally, stream).await;
    tally.add(&summary);
    let go_on = summary.outcome == TurnOutcome::Answer && !tally.hook_refused;
    last = Some(summary);
    if !go_on {
      break;
    }
  }
  let history = engine.history().await.ok();
  let status = engine.status();
  let _ = engine.shutdown().await;
  // What the engine says while it ends.
  while let Ok(e) = rx.try_recv() {
    if stream {
      print_line(&e);
    }
  }
  drop(engine);
  let _ = task.await;
  let (outcome, exit) = verdict(last.as_ref(), &tally, failure.is_some());
  let tool_calls = history
    .as_ref()
    .map(|h| tool_calls(&h.messages[before.min(h.messages.len())..]))
    .unwrap_or_default();
  let error = failure
    .or_else(|| last.as_ref().and_then(|s| s.error.clone()))
    .or_else(|| match outcome.as_str() {
      "max_turns" => Some(format!(
        "stopped after {} rounds of tool calls",
        last.as_ref().map(|s| s.max_rounds).unwrap_or(0)
      )),
      "max_cost" => Some("the cost limit was reached".into()),
      "rounds" => Some(format!(
        "stopped after {} rounds of tool calls ([agent] max_rounds)",
        last.as_ref().map(|s| s.max_rounds).unwrap_or(0)
      )),
      "loop" => {
        Some("stopped: the model kept making the same tool calls".into())
      }
      "max_turn_cost" => Some(
        "the cost limit per question ([agent] max_turn_cost) was reached"
          .into(),
      ),
      _ => None,
    });
  // The provider's word on the cost, else the model's price.
  let cost = tally.cost.or_else(|| {
    let price = chook_core::models::info(&status.model).price?;
    let u = &tally.usage;
    Some(price.cost(
      u.prompt_tokens.unwrap_or(0),
      u.completion_tokens.unwrap_or(0),
    ))
    .filter(|_| u.prompt_tokens.is_some())
  });
  let result = RunResult {
    kind: "result".into(),
    outcome,
    exit_code: exit,
    answer: tally.answer.trim().to_string(),
    session_id: status.conversation.clone(),
    model: status.model.clone(),
    provider,
    turns: tally.turns,
    requests: tally.requests,
    tool_calls,
    usage: tally.usage.clone(),
    cost,
    refused: tally.refused.clone(),
    error,
    duration_ms: started.elapsed().as_millis() as u64,
  };
  print_line(&result);
  Ok(ExitCode::from(u8::try_from(exit).unwrap_or(1)))
}

/// The custom command `/name args` of a text, when it names one.
fn custom_call(engine: &Engine, text: &str) -> Option<p::CustomCommandCall> {
  let t = text.trim();
  let rest = t.strip_prefix('/').filter(|r| !r.starts_with('/'))?;
  let (name, args) = match rest.split_once(char::is_whitespace) {
    Some((n, a)) => (n, a.trim()),
    None => (rest, ""),
  };
  engine
    .custom_commands()
    .commands
    .iter()
    .any(|c| c.name == name)
    .then(|| p::CustomCommandCall {
      name: name.to_string(),
      arguments: args.to_string(),
    })
}

/// Follows a turn's events until it ends: prints them (`stream`), answers
/// approvals `unavailable`, keeps the answer.
async fn follow(
  engine: &Engine,
  rx: &mut mpsc::UnboundedReceiver<Event>,
  tally: &mut Tally,
  stream: bool,
) -> TurnSummary {
  loop {
    let event = tokio::select! {
      e = rx.recv() => e,
      _ = tokio::signal::ctrl_c() => {
        engine.cancel();
        continue;
      }
    };
    let Some(event) = event else {
      return TurnSummary {
        outcome: TurnOutcome::Error,
        model: String::new(),
        usage: Usage::default(),
        budget: p::Budget::default(),
        interrupted: false,
        added: false,
        nothing: true,
        returned: None,
        retry: false,
        max_rounds: 0,
        error: Some("the session ended".into()),
        limit: None,
        summarized: false,
      };
    };
    if stream {
      print_line(&event);
    }
    match &event {
      Event::RequestStarted { .. } => {
        tally.requests += 1;
        tally.answer.clear();
      }
      Event::AssistantDelta { text } => tally.answer.push_str(text),
      Event::ApprovalRequested(r) => {
        tally.refused.push(r.title.clone());
        let _ = engine.answer_approval(r.id, Decision::Unavailable, None, None);
      }
      Event::HookFinished { event, outcome, .. }
        if event == "UserPromptSubmit" && outcome == "denied" =>
      {
        tally.hook_refused = true;
      }
      Event::Notice { kind, text } if !stream => {
        let what = match kind {
          NoticeKind::Error => "error",
          NoticeKind::Warning => "warning",
          _ => "note",
        };
        eprintln!("{what}: {text}");
      }
      Event::TurnFinished(s) => return s.clone(),
      _ => {}
    }
  }
}

/// The outcome and exit code of the run.
fn verdict(
  last: Option<&TurnSummary>,
  tally: &Tally,
  failed: bool,
) -> (String, i32) {
  if failed {
    return ("error".into(), code::ERROR);
  }
  if tally.hook_refused {
    return ("refused".into(), code::REFUSED);
  }
  let Some(s) = last else {
    return ("error".into(), code::ERROR);
  };
  match (s.outcome, s.limit.as_deref()) {
    (_, Some("max_cost")) => ("max_cost".into(), code::LIMIT),
    (_, Some("max_turn_cost")) => ("max_turn_cost".into(), code::LIMIT),
    (_, Some("loop")) => ("loop".into(), code::LIMIT),
    (TurnOutcome::Rounds, Some(_)) => ("max_turns".into(), code::LIMIT),
    (TurnOutcome::Rounds, None) => ("rounds".into(), code::LIMIT),
    (TurnOutcome::Answer, _) if !tally.refused.is_empty() => {
      ("refused".into(), code::REFUSED)
    }
    (TurnOutcome::Answer, _) => ("answer".into(), code::OK),
    (TurnOutcome::Stopped, _) => ("stopped".into(), code::STOPPED),
    (TurnOutcome::Quit, _) => ("quit".into(), code::STOPPED),
    (TurnOutcome::Error, _) => ("error".into(), code::ERROR),
  }
}

/// The tool calls of the messages of the run, with what came of them.
fn tool_calls(messages: &[p::HistoryMessage]) -> Vec<ToolCallSummary> {
  let mut out = Vec::new();
  for (i, m) in messages.iter().enumerate() {
    for c in &m.tool_calls {
      let result = messages[i..]
        .iter()
        .find(|r| r.tool_call_id.as_deref() == Some(c.id.as_str()));
      let outcome = match result {
        Some(r) if r.is_error => Outcome::Failed,
        Some(r)
          if r.text.starts_with("Not ")
            || r.text.starts_with("The user declined") =>
        {
          Outcome::Skipped
        }
        Some(_) => Outcome::Done,
        None => Outcome::Skipped,
      };
      out.push(ToolCallSummary {
        tool: c.name.clone(),
        title: Some(c.title.clone()),
        outcome,
        detail: result.map(|r| r.text.clone()),
      });
    }
  }
  out
}

#[cfg(test)]
mod tests {
  use super::*;

  fn summary(outcome: TurnOutcome, limit: Option<&str>) -> TurnSummary {
    TurnSummary {
      outcome,
      model: "m".into(),
      usage: Usage::default(),
      budget: p::Budget::default(),
      interrupted: false,
      added: true,
      nothing: false,
      returned: None,
      retry: false,
      max_rounds: 3,
      error: None,
      limit: limit.map(String::from),
      summarized: false,
    }
  }

  #[test]
  fn exit_codes_follow_the_outcome() {
    let t = Tally::default();
    let v = |s: TurnSummary, t: &Tally| verdict(Some(&s), t, false);
    assert_eq!(v(summary(TurnOutcome::Answer, None), &t).1, code::OK);
    assert_eq!(v(summary(TurnOutcome::Error, None), &t).1, code::ERROR);
    assert_eq!(
      v(summary(TurnOutcome::Rounds, Some("max_rounds")), &t),
      ("max_turns".to_string(), code::LIMIT)
    );
    assert_eq!(
      v(summary(TurnOutcome::Stopped, Some("max_cost")), &t),
      ("max_cost".to_string(), code::LIMIT)
    );
    assert_eq!(v(summary(TurnOutcome::Stopped, None), &t).1, code::STOPPED);
    assert_eq!(
      v(summary(TurnOutcome::Rounds, None), &t),
      ("rounds".to_string(), code::LIMIT)
    );
    assert_eq!(
      v(summary(TurnOutcome::Rounds, Some("loop")), &t),
      ("loop".to_string(), code::LIMIT)
    );
    assert_eq!(
      v(summary(TurnOutcome::Stopped, Some("max_turn_cost")), &t),
      ("max_turn_cost".to_string(), code::LIMIT)
    );
    let refused = Tally {
      refused: vec!["edit_file a".into()],
      ..Tally::default()
    };
    assert_eq!(
      v(summary(TurnOutcome::Answer, None), &refused),
      ("refused".to_string(), code::REFUSED)
    );
    assert_eq!(verdict(None, &t, true).1, code::ERROR);
  }
}
