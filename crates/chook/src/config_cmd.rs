//! `chook config ...`: the user's settings one at a time, for scripts
//! and for the desktop app's Settings (see `chook_core::config_edit` and
//! docs/usage.md). Nothing here prints a key.

use std::io::Read;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use chook_core::{config, config_edit, login};
use clap::{Parser, Subcommand};

/// The first argument of the command.
pub const ARG: &str = "config";

#[derive(Debug, Parser)]
#[command(
  name = "chook config",
  about = "Show and change your settings (the config file) one at a time; \
           comments in the file stay as they are"
)]
struct ConfigArgs {
  #[command(subcommand)]
  command: ConfigCommand,
}

#[derive(Debug, Subcommand)]
enum ConfigCommand {
  /// The config file, the providers with where their keys come from,
  /// and the settings this command changes.
  Show {
    /// As JSON, for other programs (docs/protocol/config-report.json).
    #[arg(long)]
    json: bool,
  },
  /// Set settings: KEY VALUE [KEY VALUE ...], all or none.
  Set {
    #[arg(value_name = "KEY VALUE", num_args = 2.., required = true)]
    pairs: Vec<String>,
  },
  /// Remove settings from the file: their defaults apply again.
  Unset {
    #[arg(value_name = "KEY", required = true)]
    keys: Vec<String>,
  },
  /// Keep an API key for a provider, read from stdin (one line), after
  /// trying it; a key that does not work is not kept. `chook --login`
  /// asks on a terminal instead.
  Login {
    provider: String,
    /// The base URL, to add a provider chook does not know yet.
    #[arg(long)]
    url: Option<String>,
    /// The default model, for a provider without one.
    #[arg(long)]
    model: Option<String>,
    /// Make it the default provider.
    #[arg(long)]
    default: bool,
  },
  /// Remove the key `chook --login` kept for a provider.
  Logout { provider: String },
  /// Use your sign-in with Anthropic's `ant` CLI (`ant auth login`) for
  /// the Claude API instead of an API key.
  UseAnt {
    #[arg(default_value = "anthropic")]
    provider: String,
  },
}

/// True when the command line asks for `chook config`: `config`
/// followed by one of its commands or an option.
pub fn wanted(args: &[std::ffi::OsString]) -> bool {
  const COMMANDS: [&str; 7] =
    ["show", "set", "unset", "login", "logout", "use-ant", "help"];
  args.get(1).is_some_and(|a| a == ARG)
    && args.get(2).is_some_and(|a| {
      let a = a.to_string_lossy();
      a.starts_with('-') || COMMANDS.contains(&a.as_ref())
    })
}

/// `chook config ...`; `args` are the arguments after `config`.
pub fn main(args: Vec<std::ffi::OsString>) -> ExitCode {
  let mut all = vec![std::ffi::OsString::from("chook config")];
  all.extend(args);
  let parsed = match ConfigArgs::try_parse_from(all) {
    Ok(a) => a,
    Err(e) => e.exit(),
  };
  match run(parsed.command) {
    Ok(text) => {
      print!("{text}");
      ExitCode::SUCCESS
    }
    Err(e) => {
      eprintln!("error: {e:#}");
      ExitCode::FAILURE
    }
  }
}

fn path() -> Result<std::path::PathBuf> {
  config::config_path().context("this system has no config folder")
}

fn run(command: ConfigCommand) -> Result<String> {
  match command {
    ConfigCommand::Show { json } => {
      let report = config_edit::report(config::config_path().as_deref());
      if json {
        return Ok(serde_json::to_string_pretty(&report)? + "\n");
      }
      Ok(show_text(&report))
    }
    ConfigCommand::Set { pairs } => {
      if pairs.len() % 2 != 0 {
        bail!("give a value for each key: KEY VALUE [KEY VALUE ...]");
      }
      let changes: Vec<(String, Option<String>)> = pairs
        .chunks(2)
        .map(|p| (p[0].clone(), Some(p[1].clone())))
        .collect();
      let path = path()?;
      config_edit::apply(&path, &changes)?;
      Ok(format!("updated {}\n", path.display()))
    }
    ConfigCommand::Unset { keys } => {
      let changes: Vec<(String, Option<String>)> =
        keys.into_iter().map(|k| (k, None)).collect();
      let path = path()?;
      config_edit::apply(&path, &changes)?;
      Ok(format!("updated {}\n", path.display()))
    }
    ConfigCommand::Login {
      provider,
      url,
      model,
      default,
    } => {
      let mut key = String::new();
      std::io::stdin()
        .take(16 * 1024)
        .read_to_string(&mut key)
        .context("cannot read the key from stdin")?;
      let key = key.lines().next().unwrap_or("").trim().to_string();
      if key.is_empty() {
        bail!("no key on stdin");
      }
      let file = config::load_file_config()?;
      let env = login::Env::system(&file, false);
      let mut ui = login::Scripted {
        url,
        key: Some(key),
        model,
        make_default: default,
        ..login::Scripted::default()
      };
      let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("cannot start the async runtime")?;
      let done = runtime.block_on(login::login(
        &file,
        Some(&provider),
        &mut ui,
        &env,
      ))?;
      if done.is_none() {
        let why = ui
          .warned
          .last()
          .or(ui.said.last())
          .cloned()
          .unwrap_or_else(|| "nothing was changed".into());
        bail!("{why}");
      }
      Ok(ui.said.iter().map(|l| format!("{l}\n")).collect())
    }
    ConfigCommand::Logout { provider } => {
      let file = config::load_file_config()?;
      let env = login::Env::system(&file, false);
      let mut ui = login::Scripted::default();
      let removed =
        login::logout(&file, Some(&provider), &mut ui, &env, false)?;
      let mut out: String = ui.said.iter().map(|l| format!("{l}\n")).collect();
      if !removed && out.is_empty() {
        out = format!("No key is stored for {provider}.\n");
      }
      Ok(out)
    }
    ConfigCommand::UseAnt { provider } => {
      let path = path()?;
      if !config_edit::use_ant(&path, &provider)? {
        return Ok(format!(
          "{provider} signs in with ant already; {} is unchanged\n",
          path.display()
        ));
      }
      Ok(format!(
        "updated {}: {provider} now signs in with ant (run `ant auth \
         login` first if you have not)\n",
        path.display()
      ))
    }
  }
}

/// The report as text.
fn show_text(r: &chook_protocol::ConfigReport) -> String {
  let mut out = String::new();
  match (&r.file, r.exists) {
    (Some(f), true) => out.push_str(&format!("config file: {f}\n")),
    (Some(f), false) => out.push_str(&format!("config file: {f} (none yet)\n")),
    (None, _) => out.push_str("no config folder on this system\n"),
  }
  if let Some(e) = &r.error {
    out.push_str(&format!("error: {e}\n"));
  }
  match (&r.selected, &r.selection_error) {
    (Some(p), _) => out.push_str(&format!("provider in use: {p}\n")),
    (None, Some(e)) => out.push_str(&format!("no provider: {e}\n")),
    _ => {}
  }
  out.push_str("\nproviders:\n");
  for p in &r.providers {
    let mark = if p.default { "*" } else { " " };
    let key = if !p.key.needed {
      "no key needed".to_string()
    } else if p.key.available {
      format!("key: {}", p.key.source)
    } else {
      format!("no key ({})", p.key.note.as_deref().unwrap_or("missing"))
    };
    out.push_str(&format!(
      "{mark} {:<12} {:<26} {key}\n",
      p.name,
      p.model.as_deref().unwrap_or("-")
    ));
  }
  out.push_str("\nsettings:\n");
  for s in &r.settings {
    let shown = match (&s.value, s.default.as_str()) {
      (Some(v), _) => v.clone(),
      (None, "") => "(not set)".into(),
      (None, d) => format!("{d} (default)"),
    };
    out.push_str(&format!("  {:<22} {shown}\n", s.key));
  }
  out
}
