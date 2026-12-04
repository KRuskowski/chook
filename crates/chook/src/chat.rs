//! How a turn looks in the terminal: the spinner while waiting, the
//! streamed and rendered answer, the reasoning on stderr, and the footer
//! with tokens and cost. Driven by the engine's events (see
//! [`crate::repl`]).

use std::io::{IsTerminal, Write};
use std::time::{Duration, Instant};

use anstyle::Reset;
use anyhow::Result;
use chook_core::client::KeyInfo;
use chook_protocol::{Budget, Usage};

use crate::anim;
use crate::render::Renderer;
use crate::theme;
use crate::ui;
use crate::wrap::Wrap;

pub use chook_core::term::{colors_enabled, stderr_colors, stdout_colors};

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

/// How answers are shown.
#[derive(Debug, Clone, Default)]
pub struct TurnOptions {
  /// Print the answer exactly as received, without Markdown styling.
  pub raw: bool,
  /// Show the model's reasoning (for models that send it).
  pub show_reasoning: bool,
  /// Hide spinner and footer.
  pub quiet: bool,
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

/// One request's answer on the terminal, from `request_started` to
/// `request_finished`.
pub struct Request {
  opts: TurnOptions,
  provider: String,
  spinner: Option<anim::Spinner>,
  out: Output,
  content: String,
  in_reasoning: bool,
  reasoning: Option<Wrap<std::io::Stderr>>,
  started: Instant,
  /// Something came back already (the slow note is pointless then).
  heard: bool,
  slow_noted: bool,
}

impl Request {
  /// A request of a turn that started at `turn` (the working line
  /// counts the turn's time).
  pub fn start(
    opts: &TurnOptions,
    model: &str,
    provider: &str,
    turn: Instant,
  ) -> Request {
    Request {
      opts: opts.clone(),
      provider: provider.to_string(),
      spinner: Some(anim::Spinner::start(model, opts.quiet, turn)),
      out: Output::new(opts.raw),
      content: String::new(),
      in_reasoning: false,
      reasoning: None,
      started: Instant::now(),
      heard: false,
      slow_noted: false,
    }
  }

  /// Called now and then while waiting: the spinner explains a long wait.
  pub fn tick(&mut self) {
    if !self.heard
      && !self.slow_noted
      && self.started.elapsed() >= SLOW_AFTER
      && let Some(s) = &self.spinner
    {
      self.slow_noted = true;
      s.set_note(format!(
        "{} may be waking up, that can take ~40 s",
        self.provider
      ));
    }
  }

  /// The model started a tool call (shown while the spinner still runs).
  pub fn preparing(&mut self, name: &str) {
    self.heard = true;
    if let Some(s) = &self.spinner {
      s.set_note(format!("preparing {name}"));
    }
  }

  pub fn reasoning(&mut self, text: &str) -> Result<()> {
    self.heard = true;
    if !self.opts.show_reasoning {
      if let Some(s) = &self.spinner {
        s.set_note("thinking");
      }
      return Ok(());
    }
    self.clear_spinner();
    self.in_reasoning = true;
    let dim = theme::current().dim;
    let err = self.reasoning.get_or_insert_with(|| {
      if ui::stderr_layout() {
        ui::gap();
        ui::wrote();
        let mut w =
          Wrap::new(std::io::stderr(), Box::new(ui::columns), stderr_colors());
        w.set_block("  ", "  ");
        w
      } else {
        Wrap::passthrough(std::io::stderr())
      }
    });
    write!(err, "{dim}{text}{Reset}")?;
    err.flush()?;
    Ok(())
  }

  pub fn content(&mut self, text: &str) -> Result<()> {
    self.heard = true;
    self.clear_spinner();
    if self.in_reasoning {
      self.in_reasoning = false;
      match self.reasoning.take() {
        Some(mut w) if w.active() => {
          w.write_all(b"\n")?;
          w.finish()?;
        }
        _ => eprintln!("\n"),
      }
    }
    self.out.write(text)?;
    self.content.push_str(text);
    Ok(())
  }

  fn clear_spinner(&mut self) {
    if let Some(mut s) = self.spinner.take() {
      s.clear();
    }
  }

  /// The request ended: the answer is complete.
  pub fn finish(mut self) -> Result<()> {
    self.clear_spinner();
    self.out.finish(&self.content)?;
    Ok(())
  }
}

/// Prints spend and budget of the key (`--usage` and `/usage`).
pub async fn print_usage(
  info: impl Future<Output = Result<KeyInfo>>,
) -> Result<()> {
  let task = anim::Task::start("looking up spend and budget");
  let info = match info.await {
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

/// `model · 71→30 tokens · 64 cached · $0.00002 · 2.3s · $1.50 of $50.00
/// used`. `budget` already includes this turn's cost.
pub fn footer_text(
  model: &str,
  usage: &Usage,
  budget: &Budget,
  interrupted: bool,
) -> String {
  let mut parts = vec![model.to_string()];
  if let (Some(p), Some(c)) = (usage.prompt_tokens, usage.completion_tokens) {
    parts.push(format!("{p}→{c} tokens"));
  }
  if let Some(n) = usage.cache_read.filter(|n| *n > 0) {
    parts.push(format!("{n} cached"));
  }
  // chook's estimate of what the pictures and files took of the prompt.
  if let Some(n) = usage.attachment_tokens.filter(|n| *n > 0) {
    parts.push(format!("~{n} for files"));
  }
  if let Some(cost) = usage.cost {
    parts.push(format_cost(cost));
  }
  parts.push(format!("{:.1}s", usage.elapsed_ms as f64 / 1000.0));
  if let (Some(spend), Some(max)) = (budget.spend, budget.max) {
    parts.push(format!("{} of ${max:.2} used", format_cost(spend)));
  }
  if interrupted {
    parts.push("stopped".into());
  }
  parts.join(" · ")
}

/// The running turn's tokens so far, for the chat's status line while
/// the model works: `this turn 36M in (34M cached) → 15k out`. They are
/// all its requests together, updated after each of them; every request
/// of a round of tool calls sends the whole conversation again, so the
/// tokens in add up over a long turn (most of them from the provider's
/// prompt cache, which costs less).
pub fn turn_text(usage: &Usage) -> String {
  use chook_core::context::short_count;
  match (usage.prompt_tokens, usage.completion_tokens) {
    (Some(p), Some(c)) => {
      let cached = match usage.cache_read.filter(|n| *n > 0) {
        Some(n) => format!(" ({} cached)", short_count(n)),
        None => String::new(),
      };
      format!(
        "this turn {} in{cached} → {} out",
        short_count(p),
        short_count(c)
      )
    }
    _ => "this turn".to_string(),
  }
}

/// What the session cost: its own requests and its helpers' together.
pub fn total_cost(own: Option<f64>, helpers: Option<f64>) -> Option<f64> {
  match (own, helpers) {
    (Some(a), Some(b)) => Some(a + b),
    (a, b) => a.or(b),
  }
}

/// Tokens and time of an answer, short, for the chat's status line:
/// `last 211→108 · 1.5s`, with `· 180 cached` when part of the prompt came
/// from the provider's prompt cache.
pub fn last_text(usage: &Usage) -> String {
  let mut parts = Vec::new();
  if let (Some(p), Some(c)) = (usage.prompt_tokens, usage.completion_tokens) {
    parts.push(format!("last {p}→{c}"));
  } else {
    parts.push("last".to_string());
  }
  if let Some(n) = usage.cache_read.filter(|n| *n > 0) {
    parts.push(format!("{n} cached"));
  }
  parts.push(format!("{:.1}s", usage.elapsed_ms as f64 / 1000.0));
  parts.join(" · ")
}

/// In the chat, instead of the footer: a short dim `stopped` line when an
/// answer was cut off (with a BAWK when the poultry is on).
pub fn print_stopped(opts: &TurnOptions) {
  if opts.quiet || !std::io::stderr().is_terminal() {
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
pub fn print_footer(
  opts: &TurnOptions,
  model: &str,
  usage: &Usage,
  budget: &Budget,
  interrupted: bool,
) {
  if opts.quiet || !std::io::stderr().is_terminal() {
    return;
  }
  let mut text = footer_text(model, usage, budget, interrupted);
  if interrupted && crate::fun::enabled() && ui::stderr_layout() {
    text.push_str("  BAWK!");
  }
  ui::eline(theme::current().dim, &text);
}

#[cfg(test)]
mod tests {
  use super::*;

  fn usage(prompt: Option<u64>, completion: Option<u64>, ms: u64) -> Usage {
    Usage {
      prompt_tokens: prompt,
      completion_tokens: completion,
      elapsed_ms: ms,
      ..Usage::default()
    }
  }

  #[test]
  fn footer_counts_the_files() {
    let u = Usage {
      attachment_tokens: Some(1206),
      ..usage(Some(2950), Some(31), 2100)
    };
    assert_eq!(
      footer_text("claude-opus-5-5", &u, &Budget::default(), false),
      "claude-opus-5-5 · 2950→31 tokens · ~1206 for files · 2.1s"
    );
  }

  #[test]
  fn footer_with_everything() {
    let u = Usage {
      cost: Some(0.00001719),
      ..usage(Some(71), Some(30), 2340)
    };
    // The budget includes this turn's cost: 1.5 + 0.00001719.
    let budget = Budget {
      spend: Some(1.5 + 0.00001719),
      max: Some(50.0),
    };
    assert_eq!(
      footer_text("gpt-oss", &u, &budget, false),
      "gpt-oss · 71→30 tokens · $0.00002 · 2.3s · $1.50 of $50.00 used"
    );
    let cached = Usage {
      cache_read: Some(64),
      ..u
    };
    assert_eq!(
      footer_text("m", &cached, &budget, false),
      "m · 71→30 tokens · 64 cached · $0.00002 · 2.3s · $1.50 of $50.00 used"
    );
  }

  #[test]
  fn footer_without_usage() {
    let u = usage(None, None, 1000);
    assert_eq!(
      footer_text("m", &u, &Budget::default(), true),
      "m · 1.0s · stopped"
    );
  }

  #[test]
  fn last_answer_for_the_status_line() {
    let u = usage(Some(211), Some(108), 1500);
    assert_eq!(last_text(&u), "last 211→108 · 1.5s");
    let cached = Usage {
      cache_read: Some(180),
      ..u.clone()
    };
    assert_eq!(last_text(&cached), "last 211→108 · 180 cached · 1.5s");
    let none_cached = Usage {
      cache_read: Some(0),
      ..u.clone()
    };
    assert_eq!(last_text(&none_cached), "last 211→108 · 1.5s");
    assert_eq!(last_text(&usage(None, None, 300)), "last · 0.3s");
  }
}
