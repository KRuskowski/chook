//! One request/response turn: spinner while waiting, streamed and rendered
//! answer, a footer with tokens and cost, and Ctrl+C to stop the answer.

use std::io::{IsTerminal, Write};
use std::time::{Duration, Instant};

use anstyle::Reset;
use anyhow::{Context, Result};
use indicatif::{ProgressBar, ProgressStyle};

use crate::client::{Budget, Client, Event, Message, Options};
use crate::config::Provider;
use crate::render::Renderer;
use crate::theme;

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
}

#[derive(Debug, Clone, Default)]
pub struct Turn {
  pub content: String,
  pub interrupted: bool,
  pub prompt_tokens: Option<u64>,
  pub completion_tokens: Option<u64>,
  pub cost: Option<f64>,
  pub budget: Budget,
  pub elapsed: Duration,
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
  Pretty(Box<Renderer<std::io::Stdout>>),
  Plain(std::io::Stdout),
}

impl Output {
  fn new(raw: bool) -> Output {
    let out = std::io::stdout();
    if !raw && stdout_colors() {
      Output::Pretty(Box::new(Renderer::new(out)))
    } else {
      Output::Plain(out)
    }
  }

  fn write(&mut self, text: &str) -> std::io::Result<()> {
    match self {
      Output::Pretty(r) => r.feed(text),
      Output::Plain(out) => {
        out.write_all(text.as_bytes())?;
        out.flush()
      }
    }
  }

  fn finish(&mut self, wrote: &str) -> std::io::Result<()> {
    match self {
      Output::Pretty(r) => r.finish(),
      Output::Plain(out) => {
        if !wrote.is_empty() && !wrote.ends_with('\n') {
          writeln!(out)?;
        }
        out.flush()
      }
    }
  }
}

struct Spinner(Option<ProgressBar>);

impl Spinner {
  fn start(model: &str, quiet: bool) -> Spinner {
    if quiet || !std::io::stderr().is_terminal() {
      return Spinner(None);
    }
    let pb = ProgressBar::new_spinner();
    pb.set_style(
      ProgressStyle::with_template("{spinner:.cyan} {msg:.dim} {elapsed:.dim}")
        .expect("valid template"),
    );
    pb.set_message(format!("{}… ({model})", crate::verbs::random()));
    pb.enable_steady_tick(Duration::from_millis(90));
    Spinner(Some(pb))
  }

  fn set_message(&self, msg: impl Into<String>) {
    if let Some(pb) = &self.0 {
      pb.set_message(msg.into());
    }
  }

  fn clear(&mut self) {
    if let Some(pb) = self.0.take() {
      pb.finish_and_clear();
    }
  }
}

impl Drop for Spinner {
  fn drop(&mut self) {
    self.clear();
  }
}

/// Sends `messages` and streams the answer to stdout.
pub async fn run_turn(session: &Session, messages: &[Message]) -> Result<Turn> {
  let opts = &session.turn;
  let started = Instant::now();
  let mut spinner = Spinner::start(&session.model, opts.quiet);
  let mut turn = Turn::default();

  let request = session.client.chat(&session.model, messages, &opts.request);
  tokio::pin!(request);
  let slow = tokio::time::sleep(SLOW_AFTER);
  tokio::pin!(slow);
  let mut stream = loop {
    tokio::select! {
      r = &mut request => break r?,
      _ = &mut slow => spinner.set_message(format!(
        "waiting for {} (a gateway that was idle can take ~40 s to wake)",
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
  let mut in_reasoning = false;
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
          let mut err = std::io::stderr();
          write!(err, "{}{text}{Reset}", theme::current().dim)?;
          err.flush()?;
        } else {
          spinner.set_message(format!("{} is thinking", session.model));
        }
      }
      Event::Content(text) => {
        spinner.clear();
        if in_reasoning {
          in_reasoning = false;
          eprintln!("\n");
        }
        out.write(&text)?;
        turn.content.push_str(&text);
      }
      Event::Usage {
        prompt,
        completion,
        cost,
      } => {
        turn.prompt_tokens = Some(prompt);
        turn.completion_tokens = Some(completion);
        turn.cost = cost;
      }
    }
  }
  spinner.clear();
  out.finish(&turn.content)?;
  turn.elapsed = started.elapsed();
  if !opts.quiet && std::io::stderr().is_terminal() {
    print_footer(&session.model, &turn);
  }
  Ok(turn)
}

/// Prints spend and budget of the key (`--usage` and `/usage`).
pub async fn print_usage(client: &Client) -> Result<()> {
  let info = client.key_info().await.context(
    "this provider does not report usage (only LiteLLM gateways do)",
  )?;
  let name = info.key_alias.as_deref().unwrap_or("this key");
  match info.max_budget {
    Some(max) if max > 0.0 => {
      let frac = (info.spend / max).clamp(0.0, 1.0);
      let filled = (frac * 20.0).round() as usize;
      let bar = format!("{}{}", "█".repeat(filled), "░".repeat(20 - filled));
      println!(
        "{name}: {} of ${max:.2}{}  {bar} {:.0}%",
        format_cost(info.spend),
        info
          .budget_duration
          .as_deref()
          .map(|d| format!(" per {d}"))
          .unwrap_or_default(),
        frac * 100.0
      );
    }
    _ => println!("{name}: {} spent, no budget limit", info.spend),
  }
  if let Some(reset) = info.budget_reset_at.as_deref() {
    println!("resets {}", reset.get(..10).unwrap_or(reset));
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

fn print_footer(model: &str, turn: &Turn) {
  let text = footer_text(model, turn);
  if stderr_colors() {
    eprintln!("{}{text}{Reset}", theme::current().dim);
  } else {
    eprintln!("{text}");
  }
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
}
