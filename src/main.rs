//! chook: talk to LLMs from the terminal through any OpenAI-compatible API.

mod agent;
mod anim;
mod audit;
mod chat;
mod client;
mod config;
mod editor;
mod fun;
mod helpers;
mod keystore;
mod lockdown;
mod login;
mod nvim_theme;
mod presets;
mod providers;
mod render;
mod repl;
mod sandbox;
mod store;
mod supervisor;
mod theme;
mod tools;
mod trace;
mod tui;
mod ui;
mod verbs;
mod workspace;
mod wrap;

use std::io::{IsTerminal, Read};
use std::path::PathBuf;
use std::process::ExitCode;

use anstyle::{AnsiColor, Effects, Style};
use anyhow::{Context, Result, bail};
use clap::{CommandFactory, Parser};
use clap_complete::Shell;

use agent::{Agent, Lock};
use audit::AuditLog;
use chat::{Session, TurnOptions, stderr_colors, stdout_colors};
use client::{Client, Options};
use config::{Overrides, Provider};
use sandbox::{Access, Sandbox};

const EXAMPLES: &str = "\
Examples:
  chook                              interactive chat
  chook \"why is the sky blue?\"       one question, one answer
  chook -m mistral-medium \"hi\"       pick a model
  chook -p openai \"hi\"               pick a provider
  git diff | chook \"review this\"     piped input is added to the question
  chook -c \"and in German?\"          continue the last conversation
  chook -a \"fix the failing test\"    let the model read and edit files here
  chook --providers                  what is configured, and which keys exist
  chook --login                      enter an API key and keep it";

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

  /// Enter an API key for a provider (asks which one if not given), check
  /// it and keep it in the system keyring or a private file.
  #[arg(long, value_name = "PROVIDER", conflicts_with = "logout")]
  pub login: Option<Option<String>>,

  /// Remove a key stored with --login.
  #[arg(long, value_name = "PROVIDER")]
  pub logout: Option<Option<String>>,

  /// Print shell completions (bash, zsh, fish, powershell, elvish).
  #[arg(long, value_name = "SHELL")]
  pub completions: Option<Shell>,

  #[command(flatten)]
  pub theme: theme::ThemeArgs,

  /// Write the man page chook.1 into this directory (for packaging).
  #[arg(long, value_name = "DIR", hide = true)]
  pub generate_man: Option<std::path::PathBuf>,

  /// Agent mode: the model may read files in the current folder and
  /// change them after you approve each change.
  #[arg(short, long, help_heading = "Agent mode")]
  pub agent: bool,

  /// The folder the model works in (implies --agent; default: the
  /// current folder).
  #[arg(long, value_name = "DIR", help_heading = "Agent mode")]
  pub root: Option<PathBuf>,

  /// The model may only read files (implies --agent).
  #[arg(long, help_heading = "Agent mode")]
  pub read_only: bool,

  /// Apply the model's file changes without asking.
  #[arg(short, long, help_heading = "Agent mode")]
  pub yes: bool,

  /// Let the model read files that look like secrets (.env, keys, ...).
  #[arg(long, help_heading = "Agent mode")]
  pub allow_secrets: bool,

  /// Do not apply the Linux kernel lock (Landlock); for debugging. The
  /// path checks still apply.
  #[arg(long, help_heading = "Agent mode")]
  pub no_lockdown: bool,

  /// List the workspaces of helper agents (all projects) and exit.
  #[arg(long, help_heading = "Agent mode")]
  pub workspaces: bool,
}

impl Cli {
  fn agent_mode(&self) -> bool {
    self.agent || self.root.is_some() || self.read_only
  }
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

/// Not async: in agent mode the process locks itself down with Landlock,
/// which must happen before the tokio runtime starts its threads (see
/// [`lockdown`]). Everything that needs files outside the project folder,
/// such as the config and the key, is done first.
fn main() -> ExitCode {
  // The helper supervisor (see `supervisor`) is this binary too, started
  // by chook itself; it is not a command for people, so not in --help.
  if std::env::args_os()
    .nth(1)
    .is_some_and(|a| a == supervisor::ARG)
  {
    return supervisor::main();
  }
  // Older Windows consoles print colour codes as text unless asked to
  // interpret them. If that cannot be switched on, fall back to plain
  // output. Still single-threaded here, so changing the environment is safe.
  #[cfg(windows)]
  if enable_ansi_support::enable_ansi_support().is_err() {
    unsafe { std::env::set_var("NO_COLOR", "1") };
  }
  let cli = Cli::parse();
  trace::init();
  match start(cli) {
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

fn runtime() -> Result<tokio::runtime::Runtime> {
  tokio::runtime::Builder::new_multi_thread()
    .enable_all()
    .build()
    .context("cannot start the async runtime")
}

fn start(cli: Cli) -> Result<ExitCode> {
  if let Some(dir) = &cli.generate_man {
    let path = dir.join("chook.1");
    let mut file = std::fs::File::create(&path)
      .with_context(|| format!("cannot write {}", path.display()))?;
    clap_mangen::Man::new(Cli::command()).render(&mut file)?;
    return Ok(ExitCode::SUCCESS);
  }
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
  if let Some(wanted) = &cli.login {
    return runtime()?.block_on(login_command(wanted.as_deref()));
  }
  if let Some(wanted) = &cli.logout {
    let file = config::load_file_config()?;
    let env = login::Env::system(&file, false);
    login::logout(&file, wanted.as_deref(), &mut login::Terminal, &env, false)?;
    return Ok(ExitCode::SUCCESS);
  }
  if cli.providers {
    providers::print(
      cli.provider.as_deref(),
      cli.url.as_deref(),
      stdout_colors(),
    )?;
    return Ok(ExitCode::SUCCESS);
  }
  if cli.workspaces {
    let file = config::load_file_config()?;
    match file.subagents().workspaces_dir {
      Some(dir) => helpers::print_workspaces(&dir),
      None => bail!("this system has no data folder; set workspaces_dir"),
    }
    return Ok(ExitCode::SUCCESS);
  }
  if !cli.agent_mode() {
    for (given, flag) in [
      (cli.yes, "--yes"),
      (cli.allow_secrets, "--allow-secrets"),
      (cli.no_lockdown, "--no-lockdown"),
    ] {
      if given {
        bail!("{flag} only applies in agent mode; add -a");
      }
    }
  }

  // Reads theme files, and may run Neovim for --import-theme: before the
  // lockdown, like everything else that needs files outside the folder.
  if theme::run(&cli.theme)? {
    return Ok(ExitCode::SUCCESS);
  }
  let file_config = config::load_file_config()?;
  fun::set_enabled(file_config.fun != Some(false));
  chat::set_footer_mode(file_config.footer.unwrap_or_default());

  // Runs key_cmd, if any: impossible after the lockdown.
  let provider = Provider::load(Overrides {
    provider: cli.provider.clone(),
    url: cli.url.clone(),
    model: cli.model.clone(),
    system: cli.system.clone(),
  })?;
  if cli.list_models || cli.usage {
    return runtime()?.block_on(info(cli, provider));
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
  let interactive = cli.interactive
    || (prompt.trim().is_empty() && std::io::stdin().is_terminal());
  if !interactive && !cli.continue_last && prompt.trim().is_empty() {
    bail!("nothing to ask: give a question or pipe some text in");
  }
  let agent = if cli.agent_mode() {
    Some(start_agent(&cli, &provider, &model)?)
  } else {
    None
  };
  runtime()?.block_on(run(cli, provider, model, prompt, interactive, agent))
}

/// Sets up the sandbox, starts the helper supervisor (in a git repository)
/// and, unless --no-lockdown, restricts the whole process to the project
/// folder and chook's data folder. Must run while the process has a single
/// thread.
fn start_agent(cli: &Cli, provider: &Provider, model: &str) -> Result<Agent> {
  let root = match &cli.root {
    Some(dir) => dir.clone(),
    None => {
      std::env::current_dir().context("cannot find the current folder")?
    }
  };
  let data = config::data_dir().context(
    "this system has no data folder for chook; agent mode needs one for \
     its audit log",
  )?;
  let access = if cli.read_only {
    Access::ReadOnly
  } else {
    Access::ReadWrite
  };
  let sandbox = Sandbox::new(&root, access)
    .with_context(|| format!("cannot use {} as the folder", root.display()))?
    .with_audit_log(AuditLog::in_dir(&data))
    .allow_secrets(cli.allow_secrets);
  // Starting the supervisor runs a program, which the lock forbids.
  let helpers = if cli.read_only {
    Err(helpers::Unavailable(
      "this session is read-only, so nothing could be merged".into(),
    ))
  } else {
    helpers::start(helpers::Plan {
      root: sandbox.root().to_path_buf(),
      settings: config::load_file_config()?.subagents(),
      provider: cli.url.is_none().then(|| provider.name.clone()),
      url: cli.url.as_ref().map(|_| provider.url.clone()),
      model: model.to_string(),
    })
  };
  if let Ok(h) = &helpers
    && h.confinement == supervisor::Confinement::None
  {
    let dim = Style::new().effects(Effects::DIMMED);
    if stderr_colors() {
      eprintln!(
        "{}helpers are not kernel-sandboxed on this system{}",
        dim.render(),
        dim.render_reset()
      );
    } else {
      eprintln!("helpers are not kernel-sandboxed on this system");
    }
  }
  let lock = if cli.no_lockdown {
    Lock::Skipped
  } else {
    Lock::Applied(lockdown::restrict_session(sandbox.root(), &data)?)
  };
  Ok(Agent::new(sandbox, cli.yes, lock, helpers))
}

/// `chook --login [PROVIDER]`.
async fn login_command(wanted: Option<&str>) -> Result<ExitCode> {
  let file = config::load_file_config()?;
  let env = login::Env::system(&file, false);
  // Ctrl+C while the key is typed must not leave the terminal silent.
  let watch = login::watch_ctrl_c(true);
  let result = login::login(&file, wanted, &mut login::Terminal, &env).await;
  watch.abort();
  let Some(done) = result? else {
    eprintln!("Nothing was changed.");
    return Ok(ExitCode::from(1));
  };
  let name = &done.provider.name;
  let chosen_anyway =
    done.made_default || file.default.as_deref() == Some(name);
  if chosen_anyway {
    eprintln!("Ready: chook \"your question\"");
  } else {
    eprintln!("Ready: chook -p {name} \"your question\"");
  }
  Ok(ExitCode::SUCCESS)
}

/// `--list-models` and `--usage`.
async fn info(cli: Cli, provider: Provider) -> Result<ExitCode> {
  let client = Client::new(&provider)?;
  if cli.list_models {
    let task =
      anim::Task::start(&format!("asking {} for its models", provider.name));
    match client.models().await {
      Ok(names) => {
        task.done(&format!("{} models from {}", names.len(), provider.name));
        for name in names {
          ui::print_text(&name, "");
        }
      }
      Err(e) => {
        task.fail(&format!("{} did not list its models", provider.name));
        return Err(e);
      }
    }
  } else {
    chat::print_usage(&client).await?;
  }
  Ok(ExitCode::SUCCESS)
}

async fn run(
  cli: Cli,
  provider: Provider,
  model: String,
  prompt: String,
  interactive: bool,
  agent: Option<Agent>,
) -> Result<ExitCode> {
  let client = Client::new(&provider)?;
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
        whole: false,
      },
    },
    model_given: cli.model.is_some(),
    system_given: cli.system.is_some(),
    agent,
  };
  // One-shot questions go through the chat loop too, so they are saved and
  // `chook -c` can continue them.
  repl::run(session, prompt, interactive, cli.continue_last).await
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn cli_definition_is_valid() {
    Cli::command().debug_assert();
  }

  #[test]
  fn man_page_renders_without_hidden_flags() {
    let mut page = Vec::new();
    clap_mangen::Man::new(Cli::command())
      .render(&mut page)
      .unwrap();
    let page = String::from_utf8(page).unwrap();
    assert!(page.contains("completions"));
    assert!(!page.contains("generate\\-man"));
    assert!(!page.contains("generate-man"));
    assert!(!page.contains("supervisor"));
    assert!(page.contains("workspaces"));
  }

  #[test]
  fn prompt_composition() {
    let args = vec!["review".to_string(), "this".to_string()];
    assert_eq!(compose_prompt(&args, None), "review this");
    assert_eq!(compose_prompt(&[], Some("diff")), "diff");
    assert_eq!(compose_prompt(&args, Some("diff")), "review this\n\ndiff");
  }
}
