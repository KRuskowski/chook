//! chook: talk to LLMs from the terminal through any OpenAI-compatible API.

mod chat;
mod client;
mod config;
mod presets;
mod render;
mod repl;
mod store;

use std::io::{IsTerminal, Read};
use std::process::ExitCode;

use anstyle::{AnsiColor, Effects, Style};
use anyhow::{Context, Result, bail};
use clap::{CommandFactory, Parser};
use clap_complete::Shell;

use chat::{Session, TurnOptions, stderr_colors, stdout_colors};
use client::{Client, Options};
use config::{Overrides, Provider};

const EXAMPLES: &str = "\
Examples:
  chook                              interactive chat
  chook \"why is the sky blue?\"       one question, one answer
  chook -m mistral-medium \"hi\"       pick a model
  chook -p openai \"hi\"               pick a provider
  git diff | chook \"review this\"     piped input is added to the question
  chook -c \"and in German?\"          continue the last conversation
  chook --providers                  what is configured, and which keys exist";

#[derive(Debug, Parser)]
#[command(
  name = "chook",
  version,
  about = "Talk to LLMs from the terminal through any OpenAI-compatible API",
  after_help = EXAMPLES
)]
pub struct Cli {
  /// The question. Without one, chook starts an interactive chat.
  pub prompt: Vec<String>,

  /// Model to use (default: the provider's default model).
  #[arg(short, long, env = "CHOOK_MODEL")]
  pub model: Option<String>,

  /// Provider to use (see --providers).
  #[arg(short, long)]
  pub provider: Option<String>,

  /// System prompt: instructions for the whole conversation.
  #[arg(short, long)]
  pub system: Option<String>,

  /// Continue the most recent conversation.
  #[arg(short = 'c', long = "continue")]
  pub continue_last: bool,

  /// Stay in interactive chat after answering the question.
  #[arg(short, long)]
  pub interactive: bool,

  /// Print answers exactly as received, without Markdown styling.
  #[arg(long)]
  pub raw: bool,

  /// Show the model's reasoning, for models that send it.
  #[arg(long)]
  pub reasoning: bool,

  /// No spinner and no footer line.
  #[arg(short, long)]
  pub quiet: bool,

  /// Sampling temperature (0 = most predictable).
  #[arg(short, long)]
  pub temperature: Option<f32>,

  /// Upper limit for the length of the answer, in tokens.
  #[arg(long)]
  pub max_tokens: Option<u32>,

  /// List the provider's models.
  #[arg(short = 'l', long)]
  pub list_models: bool,

  /// List providers, their models and whether a key is available.
  #[arg(long)]
  pub providers: bool,

  /// Show spend and budget of the key (LiteLLM gateways only).
  #[arg(long)]
  pub usage: bool,

  /// Use this OpenAI-compatible URL directly; the key comes from
  /// CHOOK_API_KEY.
  #[arg(long, env = "CHOOK_URL")]
  pub url: Option<String>,

  /// Write a commented config file to start from.
  #[arg(long)]
  pub init_config: bool,

  /// Print shell completions (bash, zsh, fish, powershell, elvish).
  #[arg(long, value_name = "SHELL")]
  pub completions: Option<Shell>,
}

fn error_style() -> Style {
  if stderr_colors() {
    Style::new()
      .fg_color(Some(anstyle::Color::Ansi(AnsiColor::Red)))
      .effects(Effects::BOLD)
  } else {
    Style::new()
  }
}

#[tokio::main]
async fn main() -> ExitCode {
  let cli = Cli::parse();
  match run(cli).await {
    Ok(code) => code,
    Err(e) => {
      let style = error_style();
      eprintln!("{}error:{} {e:#}", style.render(), style.render_reset());
      ExitCode::FAILURE
    }
  }
}

/// True when stdin is a pipe (`cmd | chook`) or a file (`chook < f`).
/// Anything else (a terminal, a socket from an IDE or agent harness,
/// /dev/null) is not input: reading it could block forever.
#[cfg(unix)]
fn stdin_has_input() -> bool {
  use std::os::fd::AsFd;
  use std::os::unix::fs::FileTypeExt;
  let Ok(fd) = std::io::stdin().as_fd().try_clone_to_owned() else {
    return false;
  };
  let Ok(meta) = std::fs::File::from(fd).metadata() else {
    return false;
  };
  let kind = meta.file_type();
  kind.is_fifo() || kind.is_file()
}

#[cfg(not(unix))]
fn stdin_has_input() -> bool {
  !std::io::stdin().is_terminal()
}

/// Reads piped stdin, if any.
fn read_stdin() -> Result<Option<String>> {
  let mut stdin = std::io::stdin();
  if !stdin_has_input() {
    return Ok(None);
  }
  let mut text = String::new();
  stdin
    .read_to_string(&mut text)
    .context("cannot read stdin")?;
  Ok(Some(text).filter(|t| !t.trim().is_empty()))
}

/// Joins the question from the arguments with piped input.
pub fn compose_prompt(args: &[String], stdin: Option<&str>) -> String {
  let question = args.join(" ");
  match (question.trim().is_empty(), stdin) {
    (true, Some(input)) => input.to_string(),
    (false, Some(input)) => format!("{question}\n\n{input}"),
    (_, None) => question,
  }
}

async fn run(cli: Cli) -> Result<ExitCode> {
  if let Some(shell) = cli.completions {
    clap_complete::generate(
      shell,
      &mut Cli::command(),
      "chook",
      &mut std::io::stdout(),
    );
    return Ok(ExitCode::SUCCESS);
  }
  if cli.init_config {
    let path = config::init_config()?;
    println!("wrote {}", path.display());
    return Ok(ExitCode::SUCCESS);
  }
  if cli.providers {
    print_providers(&cli)?;
    return Ok(ExitCode::SUCCESS);
  }

  let provider = Provider::load(Overrides {
    provider: cli.provider.clone(),
    url: cli.url.clone(),
    model: cli.model.clone(),
    system: cli.system.clone(),
  })?;
  let client = Client::new(&provider)?;

  if cli.list_models {
    for name in client.models().await? {
      println!("{name}");
    }
    return Ok(ExitCode::SUCCESS);
  }
  if cli.usage {
    chat::print_usage(&client).await?;
    return Ok(ExitCode::SUCCESS);
  }

  // A continued conversation brings its own model.
  let model = provider.model.clone().or_else(|| {
    cli
      .continue_last
      .then(|| store::last_model(&provider.name))
      .flatten()
  });
  let Some(model) = model else {
    bail!(
      "provider `{}` has no default model; pass -m (see `chook -l`)",
      provider.name
    );
  };
  let stdin = read_stdin()?;
  let prompt = compose_prompt(&cli.prompt, stdin.as_deref());
  let session = Session {
    client,
    system: provider.system.clone(),
    provider,
    model,
    turn: TurnOptions {
      raw: cli.raw,
      show_reasoning: cli.reasoning,
      quiet: cli.quiet,
      request: Options {
        temperature: cli.temperature,
        max_tokens: cli.max_tokens,
      },
    },
    model_given: cli.model.is_some(),
    system_given: cli.system.is_some(),
  };

  let interactive = cli.interactive
    || (prompt.trim().is_empty() && std::io::stdin().is_terminal());
  if !interactive && !cli.continue_last && prompt.trim().is_empty() {
    bail!("nothing to ask: give a question or pipe some text in");
  }
  // One-shot questions go through the chat loop too, so they are saved and
  // `chook -c` can continue them.
  repl::run(session, prompt, interactive, cli.continue_last).await
}

fn print_providers(cli: &Cli) -> Result<()> {
  let file = config::load_file_config()?;
  let chosen = config::select_provider(
    &file,
    &Overrides {
      provider: cli.provider.clone(),
      url: cli.url.clone(),
      ..Overrides::default()
    },
  )
  .ok()
  .map(|d| d.name);
  let (ok, missing) = if stdout_colors() {
    ("\x1b[32m✓\x1b[0m", "\x1b[2m✗\x1b[0m")
  } else {
    ("✓", "✗")
  };
  for def in config::all_providers(&file) {
    let mark = if chosen.as_deref() == Some(def.name.as_str()) {
      "*"
    } else {
      " "
    };
    let key = if def.auth == config::Auth::None {
      format!("{ok} no key needed")
    } else if def.key.looks_available() {
      format!("{ok} {}", describe_key(&def.key))
    } else {
      format!("{missing} {}", describe_key(&def.key))
    };
    println!(
      "{mark} {:<11} {:<22} {}  {}",
      def.name,
      def.model.as_deref().unwrap_or("-"),
      key,
      def.url
    );
  }
  if let Some(path) = config::config_path() {
    println!("\nconfig: {}", path.display());
  }
  Ok(())
}

fn describe_key(src: &config::KeySource) -> String {
  if src.key.is_some() {
    "key in config".into()
  } else if let Some(var) = &src.key_env {
    format!("${var}")
  } else if let Some(file) = &src.key_file {
    file.clone()
  } else if let Some(cmd) = &src.key_cmd {
    format!("`{cmd}`")
  } else {
    "no key configured".into()
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn cli_definition_is_valid() {
    Cli::command().debug_assert();
  }

  #[test]
  fn prompt_composition() {
    let args = vec!["review".to_string(), "this".to_string()];
    assert_eq!(compose_prompt(&args, None), "review this");
    assert_eq!(compose_prompt(&[], Some("diff")), "diff");
    assert_eq!(compose_prompt(&args, Some("diff")), "review this\n\ndiff");
  }
}
