//! chook: talk to LLMs from the terminal through any OpenAI-compatible API
//! or the Claude Messages API.

use chook_core::{
  agent, audit, choice, client, config, editor, effort, helpers,
  instruction_files, keystore, lockdown, login, models, permissions, providers,
  sandbox, settings, store, supervisor, trace, updates,
};

mod anim;
mod appimage_setup;
mod approval;
mod attachments;
mod chat;
mod config_cmd;
mod documents_cmd;
mod fullscreen;
mod fun;
mod header;
mod headless;
mod help_cmd;
mod instructions_cmd;
mod mcp_dialog;
mod memory_cli;
mod memory_dialog;
mod nvim_theme;
mod past;
mod project_cmd;
mod render;
mod repl;
mod serve;
mod sessions_cmd;
mod slash;
mod theme;
mod tui;
mod ui;
mod update_cmd;
mod verbs;
mod version_cmd;
mod workspaces_dialog;
mod wrap;

use std::io::{IsTerminal, Read};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, Mutex};

use anstyle::{AnsiColor, Effects, Style};
use anyhow::{Context, Result, bail};
use clap::{CommandFactory, Parser};
use clap_complete::Shell;

use agent::{Agent, Lock};
use audit::AuditLog;
use chat::{TurnOptions, stderr_colors, stdout_colors};
use chook_core::chat::Session;
use chook_core::engine::Start;
use chook_core::memory::session::SessionMemory;
use client::{Client, Options};
use config::{FileConfig, Network, Overrides, Provider};
use permissions::Mode;
use sandbox::{Access, Sandbox};

const EXAMPLES: &str = "\
Examples:
  chook                              interactive chat
  chook \"why is the sky blue?\"       one question, one answer
  chook -m mistral-medium \"hi\"       pick a model
  chook -p openai \"hi\"               pick a provider
  git diff | chook \"review this\"     piped input is added to the question
  chook -a plot.png \"what is odd?\"   attach an image, a PDF or a text file
  grim - | chook \"what is this?\"     a piped image goes along as an image
  chook -c \"and in German?\"          continue the last conversation
  chook \"fix the failing test\"       the model reads and edits files here
  chook --mode ask \"tidy up\"         ... asking before every change
  chook --chat \"hi\"                  a plain chat without file tools
  chook -P shop                      open the project `shop` (several folders)
  chook --add-dir ~/notes            ... or add a folder for this session
  chook project new shop ~/api ~/web make a project of several folders
  chook sessions rm ID               delete a saved conversation
  chook --permissions                what the model may do in this folder
  chook --providers                  what is configured, and which keys exist
  chook memory search \"tabs\"         what chook remembers (memory --help)
  chook help \"add a folder\"          look it up in chook's documentation
  chook --login                      enter an API key and keep it
  chook config set effort high       change a setting (config --help)";

#[derive(Debug, Parser)]
#[command(
  name = "chook",
  version = version_cmd::VERSION_TEXT,
  about = "Talk to LLMs from the terminal through OpenAI-compatible APIs and \
           the Claude API",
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
  #[arg(short = 'c', long = "continue", conflicts_with = "resume")]
  pub continue_last: bool,

  /// Resume an earlier conversation: pick one from a list, or give its ID
  /// (the file name in the conversations folder). Without a terminal, the
  /// list is printed.
  #[arg(short = 'r', long, value_name = "ID", num_args = 0..=1)]
  pub resume: Option<Option<String>>,

  /// How hard the model thinks: low, medium, high, xhigh or max (for
  /// models that offer it; others ignore it).
  #[arg(short, long, value_enum, value_name = "LEVEL")]
  pub effort: Option<effort::Effort>,

  /// Stay in interactive chat after answering the question.
  #[arg(short, long)]
  pub interactive: bool,

  /// Keep the chat below your shell's output, in the terminal's own
  /// scrollback, instead of the full-screen view (also `[tui] mode =
  /// "inline"`).
  #[arg(long)]
  pub inline: bool,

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

  /// A plain chat: the model gets no file tools (like `agent = false` in
  /// the config).
  #[arg(long, help_heading = "Files and permissions")]
  pub chat: bool,

  /// File tools; the default, kept for compatibility (it overrides
  /// `agent = false` in the config).
  #[arg(long, help_heading = "Files and permissions")]
  pub agent: bool,

  /// Attach a file to the question: an image (PNG, JPEG, WebP, GIF), a
  /// PDF or a text file (repeatable). Images are scaled down and sent
  /// without their metadata.
  #[arg(short = 'a', long = "attach", value_name = "FILE")]
  pub attach: Vec<PathBuf>,

  /// What the model may do without asking: chat, plan, ask, auto-edit
  /// (the default) or yolo. Shift+Tab switches it in the chat.
  #[arg(
    long,
    value_enum,
    value_name = "MODE",
    help_heading = "Files and permissions",
    conflicts_with_all = ["read_only", "yes"]
  )]
  pub mode: Option<Mode>,

  /// The folder the model works in (default: the current folder).
  #[arg(
    long,
    value_name = "DIR",
    help_heading = "Files and permissions",
    conflicts_with = "project"
  )]
  pub root: Option<PathBuf>,

  /// Open a project made of several folders (see `chook project list`).
  #[arg(
    short = 'P',
    long,
    value_name = "NAME",
    help_heading = "Files and permissions"
  )]
  pub project: Option<String>,

  /// Add a folder for this session; the model sees it under its name
  /// (repeatable).
  #[arg(long, value_name = "DIR", help_heading = "Files and permissions")]
  pub add_dir: Vec<PathBuf>,

  /// Add a folder the model may only read (repeatable).
  #[arg(long, value_name = "DIR", help_heading = "Files and permissions")]
  pub add_dir_read_only: Vec<PathBuf>,

  /// The model may only read files: the same as --mode plan.
  #[arg(long, help_heading = "Files and permissions", conflicts_with = "yes")]
  pub read_only: bool,

  /// Nothing asks: the same as --mode yolo (deny rules and the sandbox
  /// still apply).
  #[arg(short, long, help_heading = "Files and permissions")]
  pub yes: bool,

  /// Allow without asking, e.g. `edit:src/**` (repeatable).
  #[arg(
    long = "allow",
    value_name = "RULE",
    help_heading = "Files and permissions"
  )]
  pub allow_rules: Vec<String>,

  /// Ask first, e.g. `write` (repeatable).
  #[arg(
    long = "ask",
    value_name = "RULE",
    help_heading = "Files and permissions"
  )]
  pub ask_rules: Vec<String>,

  /// Never allow, e.g. `read:secrets/**` (repeatable).
  #[arg(
    long = "deny",
    value_name = "RULE",
    help_heading = "Files and permissions"
  )]
  pub deny_rules: Vec<String>,

  /// Print the effective permissions and sandbox settings for the folder
  /// and exit.
  #[arg(long, help_heading = "Files and permissions")]
  pub permissions: bool,

  /// Let the model read files that look like secrets (.env, keys, ...).
  #[arg(long, help_heading = "Files and permissions")]
  pub allow_secrets: bool,

  /// Do not apply the kernel sandbox (Landlock on Linux, an AppContainer
  /// on Windows); for debugging. The path checks still apply.
  #[arg(long, help_heading = "Files and permissions")]
  pub no_lockdown: bool,

  /// List the workspaces of helper agents (all projects) with what they
  /// take on disk, and exit; with --output json as one JSON object.
  #[arg(long, help_heading = "Files and permissions")]
  pub workspaces: bool,

  /// What to print: text (the default), json (one object when done) or
  /// stream-json (every event as a JSON line, the result last). For
  /// scripts and CI; see docs/scripting.md.
  #[arg(
    long,
    value_enum,
    value_name = "FORMAT",
    default_value_t,
    help_heading = "Scripting"
  )]
  pub output: headless::OutputFormat,

  /// text (the question from the arguments and stdin; the default) or
  /// stream-json (one message per line on stdin, `{"text": "..."}`).
  #[arg(
    long,
    value_enum,
    value_name = "FORMAT",
    default_value_t,
    help_heading = "Scripting"
  )]
  pub input: headless::InputFormat,

  /// Most rounds of tool calls per question (default 30).
  #[arg(long, value_name = "N", help_heading = "Scripting")]
  pub max_turns: Option<usize>,

  /// Stop once the answers cost this many dollars (needs the model's
  /// price; see `chook -l`).
  #[arg(long, value_name = "DOLLARS", help_heading = "Scripting")]
  pub max_cost: Option<f64>,

  /// Run no hooks this session (see docs/hooks.md).
  #[arg(long, help_heading = "Files and permissions")]
  pub no_hooks: bool,

  /// Start without memory: no remembered facts, no memory tools, no
  /// CHOOK.md instruction files.
  #[arg(long, help_heading = "Memory")]
  pub no_memory: bool,

  /// The memory from the shell: `stats`, `export DIR` (a folder of
  /// Markdown files), `import DIR`, or `fetch-model` (downloads the local
  /// model for meaning search once). `chook memory --help` has more:
  /// search, list, show, forget, promote, edit, reminders.
  #[arg(
    long,
    value_name = "CMD",
    num_args = 1..=2,
    help_heading = "Memory"
  )]
  pub memory: Vec<String>,
}

impl Cli {
  /// The mode the command line asks for.
  fn mode_flag(&self) -> Option<Mode> {
    self
      .mode
      .or(self.read_only.then_some(Mode::Plan))
      .or(self.yes.then_some(Mode::Yolo))
  }

  /// No file tools at all: `--chat`, or `agent = false` without `-a`.
  fn chat_only(&self, file: &FileConfig) -> bool {
    self.chat || (file.agent_off() && !self.agent)
  }

  fn settings_flags(&self) -> settings::Flags {
    settings::Flags {
      mode: self.mode_flag(),
      allow: self.allow_rules.clone(),
      ask: self.ask_rules.clone(),
      deny: self.deny_rules.clone(),
      no_lockdown: self.no_lockdown,
      no_memory: self.no_memory,
      default_mode: None,
    }
  }

  /// The folder the tools work in.
  fn root_dir(&self) -> Result<PathBuf> {
    match &self.root {
      Some(dir) => Ok(dir.clone()),
      None => std::env::current_dir().context("cannot find the current folder"),
    }
  }
}

pub(crate) fn error_style() -> Style {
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
  // An update starts the new program once with this, to see that it runs
  // (see chook_core::updates::apply).
  if std::env::args_os()
    .nth(1)
    .is_some_and(|a| a == updates::apply::SELFTEST_ARG)
  {
    println!("{}", updates::apply::selftest_reply());
    return ExitCode::SUCCESS;
  }
  // Hosted by the full screen: take the link it handed over, before any
  // thread starts and before anything else is started (see fullscreen).
  fullscreen::guest::adopt();
  // This process's temporary folder (chook_core::scratch) goes when main
  // returns, whichever way: the session, the supervisor, serve, the
  // memory commands.
  let _scratch = chook_core::scratch::guard();
  // Windows: in the sandboxed copy of a session, take what the unconfined
  // chook that started it hands over (see chook_core::appcontainer).
  #[cfg(windows)]
  chook_core::appcontainer::receive_handoff();
  // The helper supervisor (see `supervisor`) is this binary too, started
  // by chook itself; it is not a command for people, so not in --help.
  if std::env::args_os()
    .nth(1)
    .is_some_and(|a| a == supervisor::ARG)
  {
    mark_running();
    return supervisor::main();
  }
  // The MCP host (see chook_core::mcp::host), also started by chook.
  if std::env::args_os()
    .nth(1)
    .is_some_and(|a| a == chook_core::mcp::host::ARG)
  {
    return chook_core::mcp::host::main();
  }
  // The runner of the model's commands (see chook_core::run), started by
  // the session itself.
  if std::env::args_os()
    .nth(1)
    .is_some_and(|a| a == chook_core::run::runner::ARG)
  {
    return chook_core::run::runner::main();
  }
  // `chook __screenshot [--area]`: the desktop app's screenshot button.
  if std::env::args_os()
    .nth(1)
    .is_some_and(|a| a == chook_core::capture::ARG)
  {
    let args: Vec<String> = std::env::args().skip(2).collect();
    return chook_core::capture::main(&args);
  }
  // `chook serve --stdio`: the engine for other programs (see `serve`).
  let args: Vec<std::ffi::OsString> = std::env::args_os().collect();
  if serve::wanted(&args) {
    mark_running();
    return serve::main(args[2..].to_vec());
  }
  // `chook update` (see `update_cmd`).
  if update_cmd::wanted(&args) {
    return update_cmd::main(args[2..].to_vec());
  }
  // `chook version`, `chook --version --verbose` (see `version_cmd`).
  if version_cmd::wanted(&args) {
    return version_cmd::main(args[1..].to_vec());
  }
  // `chook memory ...`: the memory from the shell (see `memory_cli`).
  if memory_cli::wanted(&args) {
    return memory_cli::main(args[2..].to_vec());
  }
  // `chook project ...`: the project definitions.
  if project_cmd::wanted(&args) {
    return project_cmd::main(args[2..].to_vec());
  }
  // `chook config ...`: the settings one at a time.
  if config_cmd::wanted(&args) {
    return config_cmd::main(args[2..].to_vec());
  }
  // `chook sessions ...`: the saved conversations.
  if sessions_cmd::wanted(&args) {
    return sessions_cmd::main(args[2..].to_vec());
  }
  // `chook help [NAME|QUESTION]`: the help, as `/help` (see `help_cmd`).
  if help_cmd::wanted(&args) {
    return help_cmd::main(args[2..].to_vec());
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
  // What `/version` tells, found before a session locks itself in.
  version_cmd::prepare();
  if !in_sandbox() {
    // A downloaded update is put in place before anything else runs (and
    // before the lock), and the new chook runs instead of this one.
    if let Ok(file) = config::load_file_config()
      && let Some(code) = update_cmd::apply_at_start(&file)
    {
      return code;
    }
    mark_running();
    appimage_setup::offer();
  }
  let output = cli.output;
  match start(cli) {
    Ok(code) => code,
    Err(e) => {
      let style = error_style();
      eprintln!("{}error:{} {e:#}", style.render(), style.render_reset());
      headless::print_failure(output, &format!("{e:#}"));
      ExitCode::FAILURE
    }
  }
}

/// Marks this process as a running chook for as long as it runs, so that
/// no update is put in place under it (see chook_core::updates::lock).
/// Not in the sandboxed copy on Windows: the chook outside holds the mark.
fn mark_running() {
  if in_sandbox() {
    return;
  }
  if let Some(data) = config::data_dir() {
    updates::lock::hold(&data, std::time::Duration::from_secs(60));
  }
}

/// True in the sandboxed copy of a session on Windows.
fn in_sandbox() -> bool {
  #[cfg(windows)]
  {
    chook_core::appcontainer::inside()
  }
  #[cfg(not(windows))]
  {
    false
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

/// What came in on stdin.
#[derive(Debug, Clone, PartialEq)]
pub enum Piped {
  /// Text for the question.
  Text(String),
  /// An image or a PDF: an attachment.
  File(Vec<u8>),
}

/// How a piped file travels to the Windows sandbox, which takes stdin as
/// text: this mark, then the bytes in base64.
const PIPED_FILE: &str = "\u{0}chook-piped-file:";

impl Piped {
  /// The form handed to the Windows sandbox.
  fn carried(&self) -> String {
    match self {
      Piped::Text(t) => t.clone(),
      Piped::File(b) => {
        format!("{PIPED_FILE}{}", chook_core::attach::encode_base64(b))
      }
    }
  }

  #[cfg(windows)]
  fn from_carried(text: String) -> Piped {
    match text.strip_prefix(PIPED_FILE) {
      Some(b64) => chook_core::attach::decode_base64(b64)
        .map(Piped::File)
        .unwrap_or(Piped::Text(String::new())),
      None => Piped::Text(text),
    }
  }

  fn text(&self) -> Option<&str> {
    match self {
      Piped::Text(t) => Some(t),
      Piped::File(_) => None,
    }
  }
}

/// Reads piped stdin, if any: an image or a PDF (told by its first
/// bytes) as a file, anything else as text.
fn read_stdin() -> Result<Option<Piped>> {
  // In the Windows sandbox the unconfined chook has read it already.
  #[cfg(windows)]
  if let Some(text) = chook_core::appcontainer::handed_stdin() {
    return Ok(text.map(Piped::from_carried));
  }
  let mut stdin = std::io::stdin();
  if !stdin_has_input() {
    return Ok(None);
  }
  let limit = chook_core::attach::MAX_FILE_BYTES as u64;
  let mut bytes = Vec::new();
  (&mut stdin)
    .take(limit + 1)
    .read_to_end(&mut bytes)
    .context("cannot read stdin")?;
  piped_of(bytes)
}

/// Sorts piped bytes into a file or text.
pub fn piped_of(bytes: Vec<u8>) -> Result<Option<Piped>> {
  use chook_core::attach::{Sniffed, sniff};
  match sniff(&bytes) {
    Sniffed::Image(_) | Sniffed::Pdf => Ok(Some(Piped::File(bytes))),
    _ => {
      let text = String::from_utf8(bytes).map_err(|_| {
        anyhow::anyhow!(
          "stdin is neither text (UTF-8) nor an image or a PDF; attach \
           files with -a"
        )
      })?;
      Ok(Some(Piped::Text(text)).filter(|t| match t {
        Piped::Text(t) => !t.trim().is_empty(),
        Piped::File(_) => true,
      }))
    }
  }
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
    let stale_days = file
      .helpers
      .as_ref()
      .and_then(|h| h.stale_days)
      .filter(|d| *d > 0)
      .unwrap_or(chook_core::settings::DEFAULT_STALE_DAYS);
    let json = cli.output != headless::OutputFormat::Text;
    match file.subagents().workspaces_dir {
      Some(dir) => helpers::print_workspaces(&dir, stale_days, json),
      None => bail!("this system has no data folder; set workspaces_dir"),
    }
    return Ok(ExitCode::SUCCESS);
  }
  if cli.permissions {
    return print_permissions(&cli);
  }
  if !cli.memory.is_empty() {
    let data = config::data_dir().context("this system has no data folder")?;
    println!("{}", memory_cli::run(&cli.memory, &data)?);
    return Ok(ExitCode::SUCCESS);
  }
  if matches!(cli.resume, Some(None))
    && !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal())
  {
    return print_conversations();
  }
  let file_config = config::load_file_config()?;
  if cli.chat_only(&file_config) {
    let why = if cli.chat {
      "drop --chat"
    } else {
      "agent = false in the config file turns them off; add -a"
    };
    for (given, flag) in [
      (cli.yes, "--yes"),
      (cli.read_only, "--read-only"),
      (cli.mode.is_some_and(|m| m != Mode::Chat), "--mode"),
      (cli.root.is_some(), "--root"),
      (cli.project.is_some(), "--project"),
      (!cli.add_dir.is_empty(), "--add-dir"),
      (!cli.add_dir_read_only.is_empty(), "--add-dir-read-only"),
      (!cli.allow_rules.is_empty(), "--allow"),
      (!cli.ask_rules.is_empty(), "--ask"),
      (!cli.deny_rules.is_empty(), "--deny"),
      (cli.allow_secrets, "--allow-secrets"),
      (cli.no_lockdown, "--no-lockdown"),
    ] {
      if given {
        bail!("{flag} needs the file tools; {why}");
      }
    }
  }

  // Reads theme files, and may run Neovim for --import-theme: before the
  // lockdown, like everything else that needs files outside the folder.
  if theme::run(&cli.theme)? {
    return Ok(ExitCode::SUCCESS);
  }
  fun::set_enabled(file_config.fun != Some(false));
  chat::set_footer_mode(file_config.footer.unwrap_or_default());
  // A full temporary folder is told like chook's other notes.
  chook_core::scratch::set_notice(|text| {
    crate::ui::eline(Style::new().effects(Effects::DIMMED), text)
  });
  models::install(&file_config.models);
  chook_core::context::install(file_config.context.as_ref());
  chook_core::checkpoints::install(file_config.checkpoints.as_ref());

  // The folders: a restart's, the project's, the root and --add-dir.
  let folders = if cli.chat_only(&file_config) || cli.list_models || cli.usage {
    None
  } else {
    Some(project_cmd::resolve(&cli)?)
  };
  // An interactive session runs under a launcher that can start it again
  // with other folders (see chook_core::relaunch).
  if relaunch_wanted(&cli, &file_config)
    && let Some(data) = config::data_dir()
  {
    let tui = file_config.tui.as_ref();
    let code = if fullscreen::wanted(cli.inline, tui) {
      fullscreen::run(&data, tui)?
    } else {
      chook_core::relaunch::run(&data)?
    };
    return Ok(ExitCode::from(u8::try_from(code).unwrap_or(1)));
  }

  let project_model = folders
    .as_ref()
    .and_then(|f| f.project.as_ref())
    .and_then(|p| p.model.clone());
  let restarted = folders.as_ref().is_some_and(|f| f.restarted);
  // The files of the command line went with the first start's question.
  let mut cli = cli;
  if restarted {
    cli.attach.clear();
  }
  let start = if restarted {
    match folders.as_ref().and_then(|f| f.resume.clone()) {
      Some(id) => Start::Id(id),
      None => Start::New,
    }
  } else if cli.continue_last {
    Start::Last
  } else {
    match &cli.resume {
      None => Start::New,
      Some(None) => Start::Pick,
      Some(Some(id)) => Start::Id(id.clone()),
    }
  };
  // Runs key_cmd, if any: impossible after the lockdown.
  let (provider, plan, chosen) =
    start_provider(&mut cli, &file_config, project_model, &start)?;
  if cli.list_models || cli.usage {
    return runtime()?.block_on(info(cli, provider));
  }
  let model = provider.model.clone();
  // A restarted session goes on with its conversation; the question and
  // piped input of the command line were for the first start.
  let stream_in = cli.input == headless::InputFormat::StreamJson;
  let piped = if restarted || stream_in {
    None
  } else {
    read_stdin()?
  };
  let stdin = piped.as_ref().and_then(Piped::text).map(str::to_string);
  let prompt = if restarted {
    String::new()
  } else {
    compose_prompt(&cli.prompt, stdin.as_deref())
  };
  let mut files = Vec::new();
  if let Some(Piped::File(bytes)) = &piped {
    let ext = match chook_core::attach::sniff(bytes) {
      chook_core::attach::Sniffed::Pdf => "pdf",
      chook_core::attach::Sniffed::Image(f) => {
        f.extensions_str().first().copied().unwrap_or("png")
      }
      _ => "bin",
    };
    files.push(chook_core::attach::from_bytes(
      &format!("stdin.{ext}"),
      bytes,
    )?);
  }
  let headless = cli.output != headless::OutputFormat::Text || stream_in;
  if headless && cli.interactive {
    bail!("--output and --input are for scripts; they do not go with -i");
  }
  if let Some(max) = cli.max_cost
    && !(max > 0.0 && max.is_finite())
  {
    bail!("--max-cost takes a number of dollars above 0, e.g. 0.50");
  }
  if cli.max_turns == Some(0) {
    bail!("--max-turns takes a number above 0");
  }
  let interactive = !headless
    && (restarted
      || cli.interactive
      || (prompt.trim().is_empty()
        && std::io::stdin().is_terminal()
        && files.is_empty()));
  // Without a model, an interactive session chooses one from the
  // provider's list (see chook_core's engine/no_model.rs); a question on
  // the command line has nobody to ask.
  let model = match model {
    Some(m) => m,
    None if interactive => String::new(),
    None => bail!("{}", no_model_text(&provider.name)),
  };
  if cli.max_cost.is_some()
    && !model.is_empty()
    && chook_core::models::info(&model).price.is_none()
  {
    bail!(
      "--max-cost needs the price of {model}, which chook does not know; \
       set it under [models] in the config file (see docs/providers.md)"
    );
  }
  if !interactive
    && !stream_in
    && matches!(start, Start::New)
    && prompt.trim().is_empty()
    && files.is_empty()
    && cli.attach.is_empty()
  {
    bail!("nothing to ask: give a question or pipe some text in");
  }
  let carried = piped.as_ref().map(Piped::carried);
  let custom = Arc::new(load_catalog(&file_config, folders.as_ref()));
  let agent = match folders {
    None => None,
    Some(folders) => Some(
      start_tools(
        &cli,
        &provider,
        &model,
        &file_config,
        carried.as_deref(),
        folders,
      )?
      .with_catalog(Arc::clone(&custom)),
    ),
  };
  let effort = cli.effort.or(plan.effort).or_else(|| {
    file_config
      .providers
      .get(&provider.name)
      .and_then(|p| p.effort)
      .or(file_config.effort)
  });
  // The daily look for a new release: only for a chat on a terminal,
  // never for piped or redirected output.
  let terminal = std::io::stdin().is_terminal()
    && std::io::stdout().is_terminal()
    && std::io::stderr().is_terminal();
  let update = if interactive && terminal {
    updates::Check::for_session(
      update_setting(&file_config),
      apply_setting(&file_config),
      agent.as_ref(),
    )
  } else {
    None
  };
  let opening = Opening {
    prompt,
    interactive,
    start,
    effort,
    files,
    update,
    custom,
    chosen,
  };
  runtime()?.block_on(run(cli, provider, model, opening, agent))
}

/// The provider of a start with its model, and how they were chosen
/// (see chook_core::choice): a restart's provider and model, else the
/// command line's, the continued conversation's, the project's model,
/// the provider and model the user chose last, the settings'. Runs
/// key_cmd, if any: before the lockdown.
pub(crate) fn start_provider(
  cli: &mut Cli,
  file: &FileConfig,
  project_model: Option<String>,
  start: &Start,
) -> Result<(Provider, choice::Plan, choice::StartModel)> {
  // A restart goes on with the provider the session switched to and the
  // model it used (`provider/set`), whatever the command line says.
  if let Some(r) = chook_core::relaunch::restart_state().and_then(Result::ok) {
    if let Some(name) = r.provider {
      cli.provider = Some(name);
      cli.url = None;
    }
    if r.model.is_some() {
      cli.model = r.model;
    }
  }
  let asked = choice::Asked {
    provider: cli.provider.clone(),
    url: cli.url.clone(),
    model: cli.model.clone(),
    project_model,
    system: cli.system.clone(),
    conversation: match start {
      Start::Last => store::last_head(),
      Start::Id(id) => store::head_of(id),
      Start::New | Start::Pick => None,
    },
  };
  let kept = choice::Choice::current(file);
  choice::load(&asked, file, &kept)
}

/// Why a question on the command line cannot go out: `provider` has no
/// default model. Says how to give one now and how to keep one.
fn no_model_text(provider: &str) -> String {
  if provider == "custom" {
    return "the server of --url has no default model; pass -m NAME \
            (`chook --url URL -l` lists its models)"
      .to_string();
  }
  format!(
    "provider `{provider}` has no default model: pass -m NAME for this \
     question (`chook -p {provider} -l` lists its models), or keep one \
     with `chook config set providers.{provider}.model NAME`"
  )
}

/// True when this start should become the launcher of an interactive
/// terminal session (see [`chook_core::relaunch`]): the session will talk
/// to the user on the terminal, has file tools, and is not under a
/// launcher already. `CHOOK_LAUNCHER=never` keeps chook in one process
/// (then `/add-dir` says how to start again instead); `always` makes a
/// launcher also without a terminal (scripts, tests).
fn relaunch_wanted(cli: &Cli, file: &FileConfig) -> bool {
  let choice = std::env::var("CHOOK_LAUNCHER").unwrap_or_default();
  let terminal =
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
  let wanted = match choice.as_str() {
    "never" => false,
    "always" => true,
    _ => terminal,
  };
  // Under a launcher already (also a helper, which has none).
  let launched = helpers::is_helper()
    || std::env::var_os(chook_core::relaunch::RELAUNCH_ENV).is_some();
  wanted
    && !launched
    && !cli.chat_only(file)
    && !cli.list_models
    && !cli.usage
    && cli.output == headless::OutputFormat::Text
    && cli.input == headless::InputFormat::Text
    && (cli.interactive || cli.prompt.is_empty())
}

/// `chook --resume` without a terminal: the saved conversations as plain
/// text, newest first.
fn print_conversations() -> Result<ExitCode> {
  let Some(store) = store::Store::open() else {
    bail!("this system has no data folder, so there are no conversations");
  };
  let list = store.list()?;
  if list.is_empty() {
    eprintln!("no saved conversations yet");
    return Ok(ExitCode::SUCCESS);
  }
  let now = chrono::Local::now();
  for s in list {
    println!("{}  {}  {}", s.id, s.title, s.details(now));
  }
  Ok(ExitCode::SUCCESS)
}

/// How the conversation starts.
struct Opening {
  prompt: String,
  interactive: bool,
  start: Start,
  /// The effort level asked for (flag or config), before it is fitted to
  /// the model.
  effort: Option<effort::Effort>,
  /// A file piped on stdin, for the first question.
  files: Vec<chook_core::attach::Attachment>,
  /// The daily look for a newer release, when it is on.
  update: Option<updates::Check>,
  /// Custom commands and skills.
  custom: Arc<chook_core::custom_commands::Catalog>,
  /// How the provider and model were chosen.
  chosen: choice::StartModel,
}

/// The custom commands and skills of the session, read now (the config
/// folder is out of reach once the session is locked).
fn load_catalog(
  file: &FileConfig,
  folders: Option<&project_cmd::SessionFolders>,
) -> chook_core::custom_commands::Catalog {
  use chook_core::custom_commands::{Catalog, Sources};
  let paths = folders
    .map(|f| f.folders.list.iter().map(|f| f.path.clone()).collect())
    .unwrap_or_default();
  Catalog::load(
    Sources::from_config(
      file.custom_commands.as_ref(),
      config::config_path().as_deref(),
      paths,
    )
    .tighten(),
  )
}

/// `[updates] check` of the config file.
pub fn update_setting(file: &FileConfig) -> Option<bool> {
  file.updates.as_ref().and_then(|u| u.check)
}

/// `[updates] apply` of the config file.
pub fn apply_setting(file: &FileConfig) -> Option<bool> {
  file.updates.as_ref().and_then(|u| u.apply)
}

fn dim_note(text: &str) {
  let dim = Style::new().effects(Effects::DIMMED);
  if stderr_colors() {
    eprintln!("{}{text}{}", dim.render(), dim.render_reset());
  } else {
    eprintln!("{text}");
  }
}

/// `chook --permissions`: the effective rules and sandbox settings for the
/// folder, as plain text.
fn print_permissions(cli: &Cli) -> Result<ExitCode> {
  let file = config::load_file_config()?;
  let session = project_cmd::resolve(cli)?;
  let root = session
    .folders
    .primary()
    .map(|f| f.path.clone())
    .context("the session has no folder")?;
  let user_path = config::config_path();
  let mut flags = cli.settings_flags();
  flags.default_mode = session.project.as_ref().and_then(|p| p.mode);
  let s = settings::resolve_folders(
    &file,
    user_path.as_deref(),
    &session.folders.list,
    &flags,
  )?;
  if let Some(name) = &session.folders.project {
    println!("project: {name}");
  }
  if session.folders.multi() {
    println!("folders: {}", session.folders.summary());
    for f in &session.folders.list {
      println!("  {}: {}", f.name, f.path.display());
    }
  }
  let overrides = Overrides {
    provider: cli.provider.clone(),
    url: cli.url.clone(),
    ..Overrides::default()
  };
  let url = config::choose_provider(&file, &overrides)
    .ok()
    .map(|sel| sel.def.url);
  print!(
    "{}",
    settings::report(&s, &root, url.as_deref(), cli.chat_only(&file))
  );
  Ok(ExitCode::SUCCESS)
}

/// Starts the supervisor for `setup`; without helpers when it refuses
/// them and `fallback` (the editor and the config still need it). The
/// connection and the helpers' confinement, and why helpers are not
/// available, if they are not.
type Started = (
  Option<(Arc<Mutex<supervisor::Client>>, supervisor::Confinement)>,
  Option<String>,
);

fn start_supervisor(mut setup: supervisor::Setup, fallback: bool) -> Started {
  // In the Windows sandbox: the supervisor the unconfined chook started.
  #[cfg(windows)]
  if let Some((client, helpers_error)) =
    chook_core::appcontainer::take_supervisor()
  {
    let client =
      client.map(|(client, conf)| (Arc::new(Mutex::new(client)), conf));
    return (client, helpers_error);
  }
  let mut helpers_error = None;
  loop {
    match supervisor::Client::spawn(&setup) {
      Ok((client, supervisor::Reply::Ready { confinement, .. })) => {
        return (
          Some((Arc::new(Mutex::new(client)), confinement)),
          helpers_error,
        );
      }
      Ok((_, reply)) => {
        let why = match reply {
          supervisor::Reply::Error { message } => message,
          other => format!("unexpected answer {other:?}"),
        };
        if setup.helpers.take().is_some() {
          helpers_error = Some(why);
          if fallback {
            continue;
          }
        } else {
          dim_note(&format!("the supervisor did not start: {why}"));
        }
        return (None, helpers_error);
      }
      Err(e) => {
        dim_note(&format!("the supervisor did not start: {e:#}"));
        return (None, Some(format!("{e:#}")));
      }
    }
  }
}

/// Whether a session leaves a missing local model alone (see
/// [`chook_core::memory::embed::auto_download_off`]).
fn model_downloads_off() -> bool {
  chook_core::memory::embed::auto_download_off(|v| std::env::var(v).ok())
    .is_some()
}

/// Sets up the sandbox and the permissions, starts the supervisor (when
/// the lock goes on, or for helpers in a git repository) and, unless
/// switched off, restricts the whole process to the project folder,
/// chook's data folder and the extra folders. Must run while the process
/// has a single thread.
fn start_tools(
  cli: &Cli,
  provider: &Provider,
  model: &str,
  file: &FileConfig,
  piped: Option<&str>,
  session: project_cmd::SessionFolders,
) -> Result<Agent> {
  // Only the Windows sandbox needs the piped input again.
  #[cfg(not(windows))]
  let _ = piped;
  let folders = session.folders;
  let root = folders
    .primary()
    .map(|f| f.path.clone())
    .context("the session has no folder")?;
  let data = config::data_dir().context(
    "this system has no data folder for chook; the file tools need one for \
     their audit log",
  )?;
  let sandbox = Sandbox::new(&root, Access::ReadWrite)
    .and_then(|s| s.with_folders(&folders.list))
    .with_context(|| format!("cannot use {} as the folder", root.display()))?;
  let root = sandbox.root().to_path_buf();
  // The memory keeps a named project's knowledge under its name.
  if let Some(name) = &folders.project {
    chook_core::projects::register_named(&root, name);
  } else if helpers::is_helper()
    && let Some(name) = std::env::var_os(chook_core::projects::PROJECT_ENV)
    && let Some(primary) =
      std::env::var_os(chook_core::memory::session::PROJECT_ENV)
  {
    chook_core::projects::register_named(
      std::path::Path::new(&primary),
      &name.to_string_lossy(),
    );
  }
  let user_path = config::config_path();
  let mut flags = cli.settings_flags();
  flags.default_mode = session.project.as_ref().and_then(|p| p.mode);
  // A restart keeps the mode the session was in, as `--mode` would.
  if flags.mode.is_none() {
    flags.mode = session.mode;
  }
  let mut settings = settings::resolve_folders(
    file,
    user_path.as_deref(),
    &folders.list,
    &flags,
  )?;
  // A restart keeps what the session changed of its commands' sandbox.
  if let Some(run) = &session.run {
    for why in settings.run.apply_session(run) {
      dim_note(&format!("not kept from before the restart: {why}"));
    }
  }
  // Windows: this process is about to start the sandboxed copy of
  // itself, which says all of this itself (see the lock below).
  let warden = settings.kernel_sandbox() && starts_confined_copy();
  if !warden && let Some(warning) = settings.ignored_warning() {
    dim_note(&warning);
  }
  // The memory and the instruction files: read now, while the config
  // folder can still be read.
  let cwd = std::env::current_dir().unwrap_or_else(|_| root.clone());
  let memory = SessionMemory::open(&settings.memory, &root, &cwd, &data);
  let user_dir = chook_core::memory::instructions::user_dir();
  let live = instruction_files::Live::load_folders(
    settings.memory.instructions,
    user_dir.as_deref(),
    &settings.memory.sources,
    &folders.list,
    &cwd,
  );
  // chook's own files: the config (rules), stored keys, the data folder
  // (audit log, conversations), the memory (which a helper keeps outside
  // its data folder).
  let mut protected = vec![data.clone()];
  protected.extend(user_path.clone());
  protected.extend(keystore::default_dir());
  protected.extend(chook_core::projects::projects_dir());
  protected.extend(memory.dir.clone());
  let sandbox = sandbox
    .with_extra(&settings.extra_read, &settings.extra_write)
    .protect(&protected)
    .with_audit_log(AuditLog::in_dir(&data))
    .allow_secrets(cli.allow_secrets);

  // The hooks: the user's config and the project files are read now,
  // before the lock.
  let hooks = session_hooks(cli, file, user_path.as_deref(), &folders, &data)?;

  // The temporary folder, made now so that the lock includes it; this
  // also removes what crashed sessions left there.
  if let Err(e) = chook_core::scratch::init(&data) {
    dim_note(&format!("no temporary folder: {e}"));
  }

  // The supervisor: started before the lock, which forbids starting
  // programs.
  let lock_planned = settings.kernel_sandbox() && lockdown::available();
  let helper_setup = helpers::setup(&helpers::Plan {
    root: root.clone(),
    settings: file.subagents(),
    provider: cli.url.is_none().then(|| provider.name.clone()),
    url: cli.url.as_ref().map(|_| provider.url.clone()),
    model: model.to_string(),
    memory_dir: memory.dir.clone(),
    workspace: settings.workspace.clone(),
    folders: folders.clone(),
    order: session
      .project
      .as_ref()
      .map(|p| p.order.clone())
      .unwrap_or_default(),
  });
  // The web: the search service's key is read now, before the lock.
  let web_plan = web_plan(&settings, provider, file);
  let (supervisor, helpers_error) =
    if !helpers::is_helper() && (lock_planned || helper_setup.is_ok()) {
      start_supervisor(
        supervisor::Setup {
          root: root.clone(),
          helpers: helper_setup.as_ref().ok().cloned(),
          exec: settings.exec.clone(),
          events: true,
          web: web_plan.as_ref().map(|w| supervisor::WebSetup {
            allow_private: w.allow_private,
            search: w.searcher.clone(),
          }),
        },
        lock_planned,
      )
    } else {
      (None, None)
    };
  #[cfg(windows)]
  let carried_error = helpers_error.clone();
  let helpers = match (&helper_setup, &supervisor, helpers_error) {
    (Err(u), _, _) => Err(u.clone()),
    (Ok(_), _, Some(why)) => Err(helpers::Unavailable(why)),
    (Ok(hs), Some((client, confinement)), None) => Ok(Arc::new(
      helpers::connect(Arc::clone(client), hs, *confinement)
        .with_hygiene(settings.helpers.keep_merged, settings.helpers.stale_days)
        .with_stop_with_main(settings.helpers.stop_with_main),
    )),
    (Ok(_), None, None) => {
      Err(helpers::Unavailable("the supervisor is not running".into()))
    }
  };
  if let Ok(h) = &helpers
    && h.confinement == supervisor::Confinement::None
    && !warden
  {
    dim_note("helpers are not kernel-sandboxed on this system");
  }
  // MCP servers: their host is started now, before the lock (which
  // forbids starting programs), or runs in this process without one.
  let mcp = settings
    .mcp
    .then(|| {
      chook_core::mcp::session(file.mcp.as_ref(), &root, Some(&data), true)
    })
    .flatten();
  let mcp_plan = mcp.as_ref().map(|m| {
    let mut setup = m.host_setup(protected.clone());
    setup.folders = folders
      .list
      .iter()
      .map(|f| (f.path.clone(), f.writable()))
      .collect();
    mcp_plan(setup, lock_planned, warden)
  });
  #[cfg(windows)]
  let mcp_pipes = match &mcp_plan {
    Some(chook_core::mcp::Plan::Process(p)) if warden => p.pipes(),
    _ => None,
  };
  let configured = file.mcp.as_ref().is_some_and(|m| !m.servers.is_empty())
    || root.join(chook_core::mcp::config::MCP_JSON).is_file();
  if !warden
    && configured
    && !helpers::is_helper()
    && let Some(why) = &settings.mcp_off
  {
    dim_note(&format!("MCP servers off: {why}"));
  }
  // The runner of the model's commands: started before the lock, which
  // forbids starting programs. On Windows the warden starts it in an
  // AppContainer of its own, and the sandboxed copy takes it over after
  // the lock below.
  let provider_ports =
    lockdown::connect_ports(&provider.url, &settings::proxy_urls());
  #[cfg(not(windows))]
  let run = chook_core::run::start(
    &settings,
    &sandbox,
    &protected,
    provider_ports.clone(),
  );
  #[cfg(windows)]
  let run_setup = (warden && settings.kernel_sandbox()).then(|| {
    chook_core::run::prepare(
      &settings,
      &sandbox,
      &protected,
      provider_ports.clone(),
    )
    .map(|p| p.setup)
  });
  // Meaning search with a provider's embeddings (opt-in): its key is
  // fetched now, before the lock.
  let (embedder, embed_url) = provider_embedder(&settings, provider, file);
  // Large files, indexed for search; started after the lock, like the
  // memory's meaning search.
  let documents;
  let lock = if settings.kernel_sandbox() {
    let ports = (settings.network == Network::Provider).then(|| {
      let mut ports =
        lockdown::connect_ports(&provider.url, &settings::proxy_urls());
      if let Some(url) = &embed_url {
        for p in lockdown::connect_ports(url, &[]) {
          if !ports.contains(&p) {
            ports.push(p);
          }
        }
      }
      ports
    });
    // The memory: the main session may write all of it (it creates
    // layers for projects and moves notes between them); a helper writes
    // only its workspace and agent layers and reads the global and project
    // layers and the local model, read-only.
    let (memory_ro, memory_rw): (Vec<PathBuf>, Vec<PathBuf>) =
      if helpers::is_helper() {
        (memory.read_dirs.clone(), memory.write_dirs.clone())
      } else {
        (Vec::new(), memory.dir.iter().cloned().collect())
      };
    let rules = lockdown::Rules::for_folders(&folders.list, &data)
      .with_extra(&settings.extra_read, &settings.extra_write)
      .with_extra(&memory_ro, &memory_rw)
      .with_connect(ports.clone());
    #[cfg(not(windows))]
    let report = lockdown::restrict_with(&rules)?;
    // Returns only in the sandboxed copy, or when the session cannot be
    // sandboxed; otherwise this process waits for the copy and exits.
    #[cfg(windows)]
    let report = {
      std::fs::create_dir_all(&data)
        .with_context(|| format!("cannot create {}", data.display()))?;
      let mut carry = carry(
        file,
        provider,
        piped,
        supervisor.as_ref(),
        carried_error,
        &settings.memory.sources.user_files,
      );
      carry.mcp_host = mcp_pipes;
      // The warden's temporary folder for commands, if it comes back here
      // (no sandbox after all): a new one follows below.
      let run_temp = run_setup
        .as_ref()
        .and_then(|r| r.as_ref().ok())
        .and_then(|s| s.temp.clone());
      carry.run = run_setup;
      let report = lockdown::confine(&rules, carry)?;
      if !chook_core::appcontainer::inside()
        && let Some(t) = run_temp
      {
        let _ = std::fs::remove_dir_all(t);
      }
      report
    };
    if warden && let Some(warning) = settings.ignored_warning() {
      dim_note(&warning);
    }
    // Inside the sandbox now: the threads meaning search starts are
    // confined too. The local model is downloaded by the session where
    // the lock lets connections to its server through (HTTPS, port 443),
    // else by the supervisor, outside the lock, in the background; not
    // at all when downloads are switched off (tests, CI).
    let direct = ports.as_ref().is_none_or(|p| p.contains(&443));
    let fetch = match (&supervisor, direct) {
      _ if model_downloads_off() => chook_core::memory::embed::Fetch::Never,
      (_, true) => chook_core::memory::embed::Fetch::Direct,
      (Some((client, _)), false) => {
        let client = Arc::clone(client);
        chook_core::memory::embed::Fetch::Via(Arc::new(move || {
          client.lock().expect("supervisor").fetch_model()
        }))
      }
      (None, false) => chook_core::memory::embed::Fetch::Never,
    };
    memory.start_with(fetch.clone(), embedder);
    documents = chook_core::documents::Documents::for_session(
      &data,
      &root,
      &memory,
      &settings.memory.embeddings,
      fetch,
    );
    Lock::Applied(report)
  } else {
    let fetch = if model_downloads_off() {
      chook_core::memory::embed::Fetch::Never
    } else {
      chook_core::memory::embed::Fetch::Direct
    };
    memory.start_with(fetch.clone(), embedder);
    documents = chook_core::documents::Documents::for_session(
      &data,
      &root,
      &memory,
      &settings.memory.embeddings,
      fetch,
    );
    Lock::Skipped(
      settings
        .kernel_sandbox_off()
        .cloned()
        .unwrap_or_else(|| "switched off".into()),
    )
  };
  #[cfg(windows)]
  let run =
    chook_core::run::start(&settings, &sandbox, &protected, provider_ports);
  // The user's own instruction file: under the lock only the supervisor
  // can reach it.
  let global = if helpers::is_helper() {
    instruction_files::GlobalAccess::Unavailable(
      "a helper does not change your own instructions".into(),
    )
  } else if !lock.active() {
    instruction_files::GlobalAccess::Direct
  } else if let Some((client, _)) = &supervisor {
    instruction_files::GlobalAccess::Supervisor(Arc::clone(client))
  } else {
    instruction_files::GlobalAccess::Unavailable(
      "the sandbox keeps chook from your config folder, and the supervisor \
       that writes there for it is not running"
        .into(),
    )
  };
  let off = (!settings.memory.instructions).then(|| {
    settings.memory.off.clone().unwrap_or_else(|| {
      "switched off in the config ([memory] instructions = false)".into()
    })
  });
  let editor = instruction_files::Editor::new(
    live,
    instruction_files::EditorSetup {
      root: root.clone(),
      cwd,
      user_dir,
      sources: settings.memory.sources.clone(),
      global,
      project: None,
      off,
      audit: Some(AuditLog::in_dir(&data)),
    },
  );
  let web = web_plan.and_then(|plan| {
    let route = if lock.active() {
      // The locked network reaches only the provider: the supervisor
      // fetches.
      let (client, _) = supervisor.as_ref()?;
      chook_core::web::Route::Supervisor(Arc::clone(client))
    } else {
      chook_core::web::Route::Direct {
        fetcher: chook_core::web::net::Fetcher {
          allow_private: plan.allow_private,
          ..Default::default()
        },
        searcher: plan.searcher,
      }
    };
    Some(Arc::new(chook_core::web::Web::new(
      route,
      plan.via,
      Some(chook_core::web::cache::Cache::in_data_dir(&data)),
    )))
  });
  let mut agent = Agent::new(
    sandbox,
    &settings,
    lock,
    helpers,
    supervisor.map(|(client, _)| client),
  )
  .with_hooks(hooks)
  .with_memory(memory)
  .with_instructions(editor)
  .with_documents(documents)
  .with_web(web)
  .with_folders(folders)
  .with_folder_notes(session.notes)
  .with_run(run);
  if let (Some(m), Some(plan)) = (mcp, mcp_plan) {
    // Inside the Windows sandbox: the host the unconfined chook started.
    #[cfg(windows)]
    let plan = match chook_core::appcontainer::take_mcp_host() {
      Some(p) => chook_core::mcp::Plan::Process(p),
      None => plan,
    };
    agent = agent.with_mcp(m, plan);
  }
  Ok(agent)
}

/// The web of a session, before the lock.
struct WebPlan {
  via: chook_core::web::SearchVia,
  searcher: Option<chook_core::web::search::Searcher>,
  allow_private: bool,
}

/// What the settings say about the web (see docs/web.md): none when it
/// is off or the session is a helper's; the search service with its key
/// (read now, before the lock), or the provider's own search for a
/// provider that speaks the Claude Messages API.
fn web_plan(
  settings: &settings::Settings,
  provider: &Provider,
  file: &FileConfig,
) -> Option<WebPlan> {
  use chook_core::settings::SearchChoice;
  use chook_core::web::SearchVia;
  if !settings.web.enabled || helpers::is_helper() {
    return None;
  }
  let claude = provider.protocol == config::Protocol::Anthropic;
  let mut searcher = None;
  let via = match settings.web.search {
    SearchChoice::Off => SearchVia::Off,
    SearchChoice::Auto if claude => SearchVia::Provider,
    SearchChoice::Auto => SearchVia::Off,
    SearchChoice::Provider if claude => SearchVia::Provider,
    SearchChoice::Provider => {
      dim_note(&format!(
        "[web] search = \"provider\": {} has no search of its own that \
         works with chook's tools; web_search is off (docs/web.md)",
        provider.name
      ));
      SearchVia::Off
    }
    SearchChoice::Service(backend) => {
      let web = file.web.clone().unwrap_or_default();
      // In the Windows sandbox the supervisor has the key already.
      let key = if inside_confined_copy() {
        Ok(None)
      } else {
        web.key_source().resolve()
      };
      match key.and_then(|key| {
        let endpoint = settings
          .web
          .searxng_url
          .clone()
          .filter(|_| backend == chook_core::web::search::Backend::Searxng);
        chook_core::web::search::Searcher::new(backend, endpoint, key)
      }) {
        Ok(s) => {
          searcher = Some(s);
          SearchVia::Service(backend)
        }
        Err(_) if inside_confined_copy() => SearchVia::Service(backend),
        Err(e) => {
          dim_note(&format!("web search is off: {e:#}"));
          SearchVia::Off
        }
      }
    }
  };
  Some(WebPlan {
    via,
    searcher,
    allow_private: settings.web.allow_private,
  })
}

/// True inside the sandboxed copy of chook (Windows).
#[cfg(windows)]
fn inside_confined_copy() -> bool {
  chook_core::appcontainer::inside()
}

#[cfg(not(windows))]
fn inside_confined_copy() -> bool {
  false
}

/// The session's hooks (see chook_core::hooks): the user's `[[hooks]]`
/// and the project files' (each waiting for approval).
fn session_hooks(
  cli: &Cli,
  file: &FileConfig,
  user_path: Option<&std::path::Path>,
  folders: &chook_core::projects::Folders,
  data: &std::path::Path,
) -> Result<chook_core::hooks::Hooks> {
  use chook_core::hooks::{Hooks, Setup};
  let paths: Vec<PathBuf> =
    folders.list.iter().map(|f| f.path.clone()).collect();
  let user = match (&file.text, user_path) {
    (Some(text), Some(path)) if !file.hooks.is_empty() => {
      Some((text.as_ref(), path))
    }
    _ => None,
  };
  let (hooks, problems) =
    Setup::load(user, &paths, file.project_hooks != Some(false))?;
  let cwd = paths.first().cloned().unwrap_or_default();
  // A helper's approvals are its project's.
  let project = if helpers::is_helper() {
    std::env::var_os(chook_core::memory::session::PROJECT_ENV)
      .map(PathBuf::from)
      .unwrap_or_else(|| cwd.clone())
  } else {
    cwd.clone()
  };
  Ok(Hooks::new(Setup {
    hooks,
    problems,
    cwd,
    project,
    data_dir: Some(data.to_path_buf()),
    audit: Some(AuditLog::in_dir(data)),
    off: cli
      .no_hooks
      .then(|| "switched off with --no-hooks".to_string()),
  }))
}

/// How the session's MCP servers are reached: a host process when the
/// lock goes on (started now, before it), else a host in this process.
fn mcp_plan(
  setup: chook_core::mcp::host::Setup,
  lock_planned: bool,
  warden: bool,
) -> chook_core::mcp::Plan {
  use chook_core::mcp::{Plan, host};
  // The sandboxed copy on Windows gets the warden's host instead.
  #[cfg(windows)]
  if chook_core::appcontainer::inside() {
    return Plan::None;
  }
  if !lock_planned && !warden {
    return Plan::InProcess(setup);
  }
  match host::Process::spawn(&setup) {
    Ok(p) => Plan::Process(p),
    Err(e) => {
      dim_note(&format!("MCP servers cannot start: {e:#}"));
      Plan::None
    }
  }
}

/// True when the kernel sandbox means starting a sandboxed copy of this
/// process (Windows, outside the AppContainer).
#[cfg(windows)]
fn starts_confined_copy() -> bool {
  !chook_core::appcontainer::inside()
}

#[cfg(not(windows))]
fn starts_confined_copy() -> bool {
  false
}

/// What the sandboxed copy gets from this process (Windows).
#[cfg(windows)]
fn carry(
  file: &FileConfig,
  provider: &Provider,
  piped: Option<&str>,
  supervisor: Option<&(
    Arc<Mutex<supervisor::Client>>,
    supervisor::Confinement,
  )>,
  helpers_error: Option<String>,
  user_instruction_files: &[PathBuf],
) -> chook_core::appcontainer::Carry {
  let kind = if helpers::is_helper() {
    "helper"
  } else if std::env::args_os().nth(1).is_some_and(|a| a == serve::ARG) {
    "engine"
  } else {
    "session"
  };
  // chook's own files in the config folder, which on Windows is the data
  // folder: sealed, so that the sandbox can neither read nor change them.
  // The themes and the global instructions stay readable inside.
  use chook_core::appcontainer::Seal;
  let config_path = config::config_path();
  let mut seal = Vec::new();
  let mut read_only = Vec::new();
  if let Some(dir) = config_path.as_ref().and_then(|p| p.parent()) {
    seal.push(Seal::file(dir.join("config.toml")));
    seal.push(Seal::folder(dir.join("keys")));
    // The project definitions stay readable but not writable: they
    // decide what the next session may reach.
    for (path, folder) in [
      (dir.join("themes"), true),
      (dir.join("CHOOK.md"), false),
      (dir.join(chook_core::projects::DIR), true),
      // Custom commands and skills (see chook_core::custom_commands).
      (dir.join("commands"), true),
      (dir.join("skills"), true),
    ] {
      read_only.push(path.clone());
      seal.push(Seal { path, folder });
    }
  }
  if let Some(path) = &config_path {
    seal.push(Seal::file(path));
  }
  seal.extend(keystore::default_dir().map(Seal::folder));
  // The user's files for other tools that the config names
  // (`~/.claude/CLAUDE.md`): readable inside, since the sandboxed copy
  // reads the instruction files again.
  read_only.extend(user_instruction_files.iter().cloned());
  // Claude Code's own commands and skills, when the user asked for them.
  if file
    .custom_commands
    .as_ref()
    .and_then(|c| c.claude_user)
    .unwrap_or(false)
    && let Some(home) = chook_core::paths::home_dir()
  {
    read_only.push(home.join(".claude/commands"));
    read_only.push(home.join(".claude/skills"));
  }
  chook_core::appcontainer::Carry {
    kind,
    // Without a config file the warden hands over an empty one: the
    // sandboxed copy cannot tell a missing file from the sealed, empty
    // one the warden made in its place (and may not read that).
    config: config_path
      .map(|p| (p, file.text.as_deref().unwrap_or_default().to_string())),
    provider: provider.name.clone(),
    key: provider.key.clone(),
    // The sandboxed copy cannot see stored keys and key files: what the
    // settings choose with them, for when nothing names a provider.
    auto_provider: config::choose_provider(file, &config::Overrides::default())
      .ok()
      .map(|s| s.def.name),
    provider_url: provider.url.clone(),
    proxies: settings::proxy_urls(),
    stdin: piped.map(str::to_string),
    supervisor: supervisor.map(|(client, _)| Arc::clone(client)),
    confinement: supervisor.map(|(_, conf)| *conf),
    mcp_host: None,
    helpers_error,
    seal,
    read_only,
    run: None,
  }
}

/// The provider embedder for `[memory] embeddings = { provider = ... }`,
/// with its URL (for the network rules); none for the local model, or
/// when it cannot be set up (said once).
fn provider_embedder(
  settings: &settings::Settings,
  active: &Provider,
  file: &FileConfig,
) -> (
  Option<std::sync::Arc<dyn chook_core::memory::embed::Embedder>>,
  Option<String>,
) {
  let settings::Embeddings::Provider {
    provider,
    model,
    dimensions,
  } = &settings.memory.embeddings
  else {
    return (None, None);
  };
  let loaded = match provider.as_deref() {
    None => Ok(active.clone()),
    Some(name) if name == active.name => Ok(active.clone()),
    Some(name) => Provider::load(config::Overrides {
      provider: Some(name.to_string()),
      ..config::Overrides::default()
    }),
  };
  let p = match loaded {
    Ok(p) => p,
    Err(e) => {
      dim_note(&format!("meaning search off: {e:#}"));
      return (None, None);
    }
  };
  let Some(model) = model.clone().or_else(|| p.embedding_model.clone()) else {
    dim_note(&format!(
      "meaning search off: provider `{}` names no embedding model; set \
       embedding_model in its section or model in [memory] embeddings",
      p.name
    ));
    return (None, None);
  };
  let _ = file;
  let dims = dimensions.or(p.embedding_dimensions);
  let url = p.url.clone();
  let e = chook_core::memory::embed::ProviderEmbedder::new(p, &model, dims);
  (Some(std::sync::Arc::new(e)), Some(url))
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
      Ok(mut names) => {
        names.sort();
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
    chat::print_usage(client.key_info()).await?;
  }
  Ok(ExitCode::SUCCESS)
}

/// The session the engine runs: client, model, options, file tools.
fn build_session(
  cli: &Cli,
  provider: Provider,
  model: String,
  effort: Option<effort::Effort>,
  agent: Option<Agent>,
  custom: Arc<chook_core::custom_commands::Catalog>,
  chosen: choice::StartModel,
) -> Result<Session> {
  let client = Client::new(&provider)?;
  if cli.temperature.is_some()
    && provider.protocol == config::Protocol::Anthropic
  {
    eprintln!(
      "note: --temperature is not sent to {}: the Claude API no longer \
       accepts it",
      provider.name
    );
  }
  // `-m`, or a restart's model.
  let model_given =
    chosen.origin == choice::Origin::Command && !model.is_empty();
  Ok(Session {
    client,
    system: provider.system.clone(),
    provider,
    model,
    request: Options {
      temperature: cli.temperature,
      max_tokens: cli.max_tokens,
      effort: None,
      reasoning: cli.reasoning,
      whole: false,
    },
    model_given,
    system_given: cli.system.is_some(),
    effort_wanted: effort,
    effort: None,
    agent,
    custom: Some(custom),
    chosen,
  })
}

async fn run(
  cli: Cli,
  provider: Provider,
  model: String,
  opening: Opening,
  agent: Option<Agent>,
) -> Result<ExitCode> {
  let session = build_session(
    &cli,
    provider,
    model,
    opening.effort,
    agent,
    Arc::clone(&opening.custom),
    opening.chosen.clone(),
  )?;
  let opts = TurnOptions {
    raw: cli.raw,
    show_reasoning: cli.reasoning,
    quiet: cli.quiet,
  };
  if cli.output != headless::OutputFormat::Text
    || cli.input == headless::InputFormat::StreamJson
  {
    return headless::run(
      session,
      headless::Run {
        output: cli.output,
        input: cli.input,
        first: opening.prompt,
        files: opening.files,
        paths: cli.attach.clone(),
        start: opening.start,
        max_rounds: cli.max_turns,
        max_cost: cli.max_cost,
      },
    )
    .await;
  }
  // One-shot questions go through the chat loop too, so they are saved and
  // `chook -c` can continue them.
  let first = repl::First {
    text: opening.prompt,
    files: opening.files,
    paths: cli.attach.clone(),
  };
  repl::run(
    session,
    opts,
    first,
    opening.interactive,
    opening.start,
    opening.update,
    (cli.max_turns, cli.max_cost),
  )
  .await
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
