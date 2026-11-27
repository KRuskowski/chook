//! One request/response turn: spinner while waiting, streamed and rendered
//! answer, a footer with tokens and cost, and Ctrl+C to stop the answer.

use std::io::{IsTerminal, Write};
use std::time::{Duration, Instant};

use crate::anim;
use anstyle::Reset;
use anyhow::Result;

use serde_json::Value;

use crate::client::{Budget, Client, Event, Message, Options, ToolCall};
use crate::config::Provider;
use crate::render::Renderer;
use crate::theme;
use crate::ui;
use crate::wrap::Wrap;

static FOOTER: std::sync::OnceLock<crate::config::FooterMode> =
  std::sync::OnceLock::new();

/// `footer = ...` from the config file.
pub fn set_footer_mode(mode: crate::config::FooterMode) {
  let _ = FOOTER.set(mode);
}

pub fn footer_mode() -> crate::config::FooterMode {
  FOOTER.get().copied().unwrap_or_default()
}

/// After this long without an answer, the spinner explains why.
const SLOW_AFTER: Duration = Duration::from_secs(6);

#[derive(Debug, Clone, Default)]
pub struct TurnOptions {
  /// Print the answer exactly as received, without Markdown styling.
  pub raw: bool,
  /// Show the model's reasoning (for models that send it).
  pub show_reasoning: bool,
  /// Hide spinner and footer.
  pub quiet: bool,
  pub request: Options,
}

/// Everything a conversation needs, shared by one-shot and interactive use.
pub struct Session {
  pub client: Client,
  pub provider: Provider,
  pub model: String,
  pub system: Option<String>,
  pub turn: TurnOptions,
  /// The model was chosen on the command line (-m or CHOOK_MODEL), so a
  /// continued conversation keeps it instead of its own.
  pub model_given: bool,
  /// Like `model_given`, for the system prompt (-s).
  pub system_given: bool,
  /// The effort level asked for with `--effort` or in the config file,
  /// before it is fitted to a model.
  pub effort_wanted: Option<crate::effort::Effort>,
  /// The effort level in use: one the model takes, or None when the model
  /// takes none (nothing is sent then).
  pub effort: Option<crate::effort::Effort>,
  /// File tools, unless chook was started with `--chat`.
  pub agent: Option<crate::agent::Agent>,
}

impl Session {
  /// Fits the effort to the current model (after a start or a model
  /// switch): the level in use, else the one asked for, moved to a level
  /// the model takes; None for a model without levels.
  pub fn fit_effort(&mut self) {
    let levels = crate::models::info(&self.model).levels;
    self.effort = self
      .effort
      .or(self.effort_wanted)
      .and_then(|e| crate::effort::Effort::clamp(e, &levels));
  }

  /// The request options with the effort in use.
  pub fn request_options(&self) -> Options {
    Options {
      effort: self.effort,
      ..self.turn.request.clone()
    }
  }
}

#[derive(Debug, Clone, Default)]
pub struct Turn {
  pub content: String,
  pub interrupted: bool,
  pub prompt_tokens: Option<u64>,
  pub completion_tokens: Option<u64>,
  pub cost: Option<f64>,
  /// Prompt tokens that came from the provider's prompt cache.
  pub cache_read: Option<u64>,
  pub budget: Budget,
  pub elapsed: Duration,
  /// Tools the model called; the answer is not finished until they ran.
  pub tool_calls: Vec<ToolCall>,
  /// The answer's content blocks as the Claude API sent them, to be kept
  /// with the conversation and sent back unchanged.
  pub blocks: Option<Value>,
}

impl Turn {
  /// Adds the tokens, cost and time of a later request of the same answer
  /// (agent mode sends one request per round of tool calls).
  pub fn add(&mut self, later: &Turn) {
    fn sum<T: std::ops::Add<Output = T>>(
      a: Option<T>,
      b: Option<T>,
    ) -> Option<T> {
      match (a, b) {
        (Some(a), Some(b)) => Some(a + b),
        (a, b) => a.or(b),
      }
    }
    self.prompt_tokens = sum(self.prompt_tokens, later.prompt_tokens);
    self.completion_tokens =
      sum(self.completion_tokens, later.completion_tokens);
    self.cost = sum(self.cost, later.cost);
    self.cache_read = sum(self.cache_read, later.cache_read);
    self.elapsed += later.elapsed;
    self.interrupted |= later.interrupted;
    if self.budget.spend.is_none() {
      self.budget = later.budget.clone();
    }
  }
}

pub fn colors_enabled() -> bool {
  std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty())
}

/// Colors on stdout: a terminal, and NO_COLOR not set.
pub fn stdout_colors() -> bool {
  colors_enabled() && std::io::stdout().is_terminal()
}

/// Colors on stderr: a terminal, and NO_COLOR not set.
pub fn stderr_colors() -> bool {
  colors_enabled() && std::io::stderr().is_terminal()
}

enum Output {
  /// On a terminal: Markdown styling, margins and the `● ` marker.
  /// `started` once the first text arrived.
  Pretty {
    renderer: Box<Renderer<std::io::Stdout>>,
    started: bool,
  },
  /// Exactly as received.
  Plain(std::io::Stdout),
}

impl Output {
  fn new(raw: bool) -> Output {
    let out = std::io::stdout();
    if raw || !ui::stdout_layout() {
      return Output::Plain(out);
    }
    let colors = stdout_colors();
    let mut renderer =
      Renderer::with_layout(out, Box::new(ui::columns), colors);
    let bullet = ui::paint(theme::current().heading, ui::BULLET, colors);
    renderer.set_block(&format!("{bullet} "), "  ");
    Output::Pretty {
      renderer: Box::new(renderer),
      started: false,
    }
  }

  fn write(&mut self, text: &str) -> std::io::Result<()> {
    match self {
      Output::Pretty { renderer, started } => {
        if !*started {
          *started = true;
          ui::gap();
          ui::wrote();
        }
        renderer.feed(text)
      }
      Output::Plain(out) => {
        out.write_all(text.as_bytes())?;
        out.flush()
      }
    }
  }

  fn finish(&mut self, wrote: &str) -> std::io::Result<()> {
    match self {
      Output::Pretty { renderer, .. } => renderer.finish(),
      Output::Plain(out) => {
        if !wrote.is_empty() && !wrote.ends_with('\n') {
          writeln!(out)?;
        }
        out.flush()
      }
    }
  }
}

/// Sends `messages` (offering `tools`, if any) and streams the answer to
/// stdout. Tool calls are collected in the returned turn. The footer is left
/// to the caller ([`print_footer`]), which may add up several requests.
pub async fn run_turn(
  session: &Session,
  messages: &[Message],
  tools: Option<&Value>,
) -> Result<Turn> {
  run_turn_with(session, messages, tools, &session.request_options()).await
}

/// Like [`run_turn`], with other request options.
pub async fn run_turn_with(
  session: &Session,
  messages: &[Message],
  tools: Option<&Value>,
  request_opts: &Options,
) -> Result<Turn> {
  let opts = &session.turn;
  let started = Instant::now();
  let mut spinner = anim::Spinner::start(&session.model, opts.quiet);
  let mut turn = Turn::default();

  let request =
    session
      .client
      .chat(&session.model, messages, tools, request_opts);
  tokio::pin!(request);
  let slow = tokio::time::sleep(SLOW_AFTER);
  tokio::pin!(slow);
  let mut stream = loop {
    tokio::select! {
      r = &mut request => break r?,
      _ = &mut slow => spinner.set_note(format!(
        "{} may be waking up, that can take ~40 s",
        session.provider.name
      )),
      _ = tokio::signal::ctrl_c() => {
        spinner.clear();
        turn.interrupted = true;
        turn.elapsed = started.elapsed();
        return Ok(turn);
      }
    }
  };
  turn.budget = stream.budget.clone();

  let mut out = Output::new(opts.raw);
  let mut notices: Vec<String> = Vec::new();
  let mut in_reasoning = false;
  let mut reasoning: Option<Wrap<std::io::Stderr>> = None;
  loop {
    let event = tokio::select! {
      e = stream.next() => e,
      _ = tokio::signal::ctrl_c() => {
        turn.interrupted = true;
        break;
      }
    };
    let event = match event {
      Ok(Some(e)) => e,
      Ok(None) => break,
      Err(e) => {
        spinner.clear();
        out.finish(&turn.content)?;
        return Err(e);
      }
    };
    match event {
      Event::Reasoning(text) => {
        if opts.show_reasoning {
          spinner.clear();
          in_reasoning = true;
          let dim = theme::current().dim;
          let err = reasoning.get_or_insert_with(|| {
            if ui::stderr_layout() {
              ui::gap();
              ui::wrote();
              let mut w = Wrap::new(
                std::io::stderr(),
                Box::new(ui::columns),
                stderr_colors(),
              );
              w.set_block("  ", "  ");
              w
            } else {
              Wrap::passthrough(std::io::stderr())
            }
          });
          write!(err, "{dim}{text}{Reset}")?;
          err.flush()?;
        } else {
          spinner.set_note("thinking");
        }
      }
      Event::Content(text) => {
        spinner.clear();
        if in_reasoning {
          in_reasoning = false;
          match reasoning.take() {
            Some(mut w) if w.active() => {
              w.write_all(b"\n")?;
              w.finish()?;
            }
            _ => eprintln!("\n"),
          }
        }
        out.write(&text)?;
        turn.content.push_str(&text);
      }
      Event::Usage {
        prompt,
        completion,
        cost,
        cache_read,
        cache_write: _,
      } => {
        turn.prompt_tokens = Some(prompt);
        turn.completion_tokens = Some(completion);
        turn.cost = cost;
        turn.cache_read = Some(cache_read);
      }
      Event::Blocks(blocks) => turn.blocks = Some(blocks),
      Event::Notice(text) => notices.push(text),
      // Shown only while the spinner still runs (no text streamed yet).
      Event::ToolCallStarted(name) => {
        spinner.set_note(format!("preparing {name}"))
      }
      Event::ToolCall(call) => turn.tool_calls.push(call),
    }
  }
  spinner.clear();
  out.finish(&turn.content)?;
  for text in notices {
    ui::eline(anstyle::AnsiColor::Yellow.on_default(), &text);
  }
  turn.elapsed = started.elapsed();
  Ok(turn)
}

/// Prints spend and budget of the key (`--usage` and `/usage`).
pub async fn print_usage(client: &Client) -> Result<()> {
  let task = anim::Task::start("looking up spend and budget");
  let info = match client.key_info().await {
    Ok(info) => {
      task.done("spend and budget");
      info
    }
    Err(e) => {
      task.fail("no usage information");
      return Err(e.context(
        "this provider does not report usage (only LiteLLM gateways do)",
      ));
    }
  };
  let name = info.key_alias.as_deref().unwrap_or("this key");
  match info.max_budget {
    Some(max) if max > 0.0 => {
      let frac = (info.spend / max).clamp(0.0, 1.0);
      let filled = (frac * 20.0).round() as usize;
      let bar = format!("{}{}", "█".repeat(filled), "░".repeat(20 - filled));
      ui::print_text(
        &format!(
          "{name}: {} of ${max:.2}{}  {bar} {:.0}%",
          format_cost(info.spend),
          info
            .budget_duration
            .as_deref()
            .map(|d| format!(" per {d}"))
            .unwrap_or_default(),
          frac * 100.0
        ),
        "",
      );
    }
    _ => ui::print_text(
      &format!("{name}: {} spent, no budget limit", info.spend),
      "",
    ),
  }
  if let Some(reset) = info.budget_reset_at.as_deref() {
    ui::print_text(&format!("resets {}", reset.get(..10).unwrap_or(reset)), "");
  }
  Ok(())
}

pub fn format_cost(usd: f64) -> String {
  if usd < 0.01 {
    format!("${usd:.5}")
  } else {
    format!("${usd:.2}")
  }
}

fn footer_text(model: &str, turn: &Turn) -> String {
  let mut parts = vec![model.to_string()];
  if let (Some(p), Some(c)) = (turn.prompt_tokens, turn.completion_tokens) {
    parts.push(format!("{p}→{c} tokens"));
  }
  if let Some(n) = turn.cache_read.filter(|n| *n > 0) {
    parts.push(format!("{n} cached"));
  }
  if let Some(cost) = turn.cost {
    parts.push(format_cost(cost));
  }
  parts.push(format!("{:.1}s", turn.elapsed.as_secs_f64()));
  if let (Some(spend), Some(max)) = (turn.budget.spend, turn.budget.max) {
    let spent = spend + turn.cost.unwrap_or(0.0);
    parts.push(format!("{} of ${max:.2} used", format_cost(spent)));
  }
  if turn.interrupted {
    parts.push("stopped".into());
  }
  parts.join(" · ")
}

/// Tokens and time of an answer, short, for the chat's status line:
/// `last 211→108 · 1.5s`, with `· 180 cached` when part of the prompt came
/// from the provider's prompt cache.
pub fn last_text(turn: &Turn) -> String {
  let mut parts = Vec::new();
  if let (Some(p), Some(c)) = (turn.prompt_tokens, turn.completion_tokens) {
    parts.push(format!("last {p}→{c}"));
  } else {
    parts.push("last".to_string());
  }
  if let Some(n) = turn.cache_read.filter(|n| *n > 0) {
    parts.push(format!("{n} cached"));
  }
  parts.push(format!("{:.1}s", turn.elapsed.as_secs_f64()));
  parts.join(" · ")
}

/// In the chat, instead of the footer: a short dim `stopped` line when an
/// answer was cut off (with a BAWK when the poultry is on).
pub fn print_stopped(session: &Session) {
  if session.turn.quiet || !std::io::stderr().is_terminal() {
    return;
  }
  let text = if crate::fun::enabled() {
    "stopped · BAWK!"
  } else {
    "stopped"
  };
  ui::eline(theme::current().dim, text);
}

/// Prints the line with model, tokens, cost and time, unless quiet or
/// stderr is not a terminal.
pub fn print_footer(session: &Session, turn: &Turn) {
  if session.turn.quiet || !std::io::stderr().is_terminal() {
    return;
  }
  let mut text = footer_text(&session.model, turn);
  if turn.interrupted && crate::fun::enabled() && ui::stderr_layout() {
    text.push_str("  BAWK!");
  }
  ui::eline(theme::current().dim, &text);
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn footer_with_everything() {
    let turn = Turn {
      prompt_tokens: Some(71),
      completion_tokens: Some(30),
      cost: Some(0.00001719),
      budget: Budget {
        spend: Some(1.5),
        max: Some(50.0),
      },
      elapsed: Duration::from_millis(2340),
      ..Turn::default()
    };
    assert_eq!(
      footer_text("gpt-oss", &turn),
      "gpt-oss · 71→30 tokens · $0.00002 · 2.3s · $1.50 of $50.00 used"
    );
    let cached = Turn {
      cache_read: Some(64),
      ..turn
    };
    assert_eq!(
      footer_text("m", &cached),
      "m · 71→30 tokens · 64 cached · $0.00002 · 2.3s · $1.50 of $50.00 used"
    );
  }

  #[test]
  fn footer_without_usage() {
    let turn = Turn {
      interrupted: true,
      elapsed: Duration::from_secs(1),
      ..Turn::default()
    };
    assert_eq!(footer_text("m", &turn), "m · 1.0s · stopped");
  }

  #[test]
  fn last_answer_for_the_status_line() {
    let turn = Turn {
      prompt_tokens: Some(211),
      completion_tokens: Some(108),
      elapsed: Duration::from_millis(1500),
      ..Turn::default()
    };
    assert_eq!(last_text(&turn), "last 211→108 · 1.5s");
    let cached = Turn {
      cache_read: Some(180),
      ..turn.clone()
    };
    assert_eq!(last_text(&cached), "last 211→108 · 180 cached · 1.5s");
    let none_cached = Turn {
      cache_read: Some(0),
      ..turn.clone()
    };
    assert_eq!(last_text(&none_cached), "last 211→108 · 1.5s");
    let turn = Turn {
      elapsed: Duration::from_millis(300),
      ..Turn::default()
    };
    assert_eq!(last_text(&turn), "last · 0.3s");
  }
}
