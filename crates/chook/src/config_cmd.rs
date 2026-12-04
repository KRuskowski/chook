//! `chook config ...`: the user's settings one at a time, for scripts
//! and for the desktop app's Settings (see `chook_core::config_edit` and
//! docs/usage.md). Nothing here prints a key.

use std::io::Read;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use chook_core::client::KeyCheck;
use chook_core::{config, config_edit, login};
use chook_protocol::{LoginProblem, LoginReport, ProviderModels};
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
    /// Print what happened as JSON (docs/protocol/login-report.json)
    /// and exit 0 also when the key was not kept: `ok` says.
    #[arg(long)]
    json: bool,
  },
  /// Remove the key `chook --login` kept for a provider.
  Logout { provider: String },
  /// Remove a provider: its section of the config file (a built-in one
  /// is then as chook ships it), `default` when it names it, and the key
  /// chook keeps for it.
  Remove { provider: String },
  /// Try a provider's key, wherever it comes from, with its list of
  /// models; never prints the key.
  Check {
    provider: String,
    /// As JSON (docs/protocol/login-report.json); exits 0 also when the
    /// key does not work: `ok` says.
    #[arg(long)]
    json: bool,
  },
  /// The models a provider lists now (its key is used, never printed),
  /// with what chook knows about each; for the desktop app's model
  /// picker.
  Models {
    provider: String,
    /// As JSON (docs/protocol/provider-models.json); exits 0 also when
    /// the list cannot be read: `ok` says.
    #[arg(long)]
    json: bool,
  },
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
  const COMMANDS: [&str; 10] = [
    "show", "set", "unset", "login", "logout", "remove", "check", "models",
    "use-ant", "help",
  ];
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
  let show = matches!(command, ConfigCommand::Show { .. });
  let out = run_command(command);
  // A changed `default` or model wins over the provider and model chosen
  // last before (see chook_core::choice).
  if !show && let Ok(file) = config::load_file_config() {
    chook_core::choice::Choice::current(&file);
  }
  out
}

fn run_command(command: ConfigCommand) -> Result<String> {
  // What the config says about models, for the one chook recommends
  // (an unreadable config is reported by the command itself).
  if let Ok(file) = config::load_file_config() {
    chook_core::models::install(&file.models);
  }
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
      json,
    } => {
      let (report, text) = login(provider, url, model, default);
      if json {
        return Ok(serde_json::to_string_pretty(&report)? + "\n");
      }
      text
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
    ConfigCommand::Remove { provider } => {
      let path = path()?;
      let file = config::load_file_config()?;
      let known = config::all_providers(&file)
        .iter()
        .any(|d| d.name == provider);
      if !known {
        bail!("there is no provider `{provider}`");
      }
      let had = config_edit::remove_provider(&path, &provider)?;
      let env = login::Env::system(&file, false);
      let mut ui = login::Scripted::default();
      login::logout(&file, Some(&provider), &mut ui, &env, false)?;
      let mut out = String::new();
      if had {
        out.push_str(&format!(
          "Removed [providers.{provider}] from {}.\n",
          path.display()
        ));
      }
      for line in ui.said.iter().filter(|l| l.starts_with("Removed")) {
        out.push_str(&format!("{line}\n"));
      }
      if out.is_empty() {
        out = format!(
          "{provider} has no section in {} and no stored key; nothing to \
           remove.\n",
          path.display()
        );
      }
      Ok(out)
    }
    ConfigCommand::Check { provider, json } => {
      let report = check(&provider);
      if json {
        return Ok(serde_json::to_string_pretty(&report)? + "\n");
      }
      match (&report.problem, report.checked) {
        (Some(p), _) => bail!("{}: {}", p.kind, p.detail),
        (None, true) => Ok(format!(
          "The key of {provider} works ({} models).\n",
          report.models.len()
        )),
        (None, false) => Ok(format!(
          "{provider} lists no models, so its key cannot be tried this \
           way.\n"
        )),
      }
    }
    ConfigCommand::Models { provider, json } => {
      let report = models(&provider);
      if json {
        return Ok(serde_json::to_string_pretty(&report)? + "\n");
      }
      if let Some(p) = &report.problem {
        bail!("{}: {}", p.kind, p.detail);
      }
      if !report.listed {
        return Ok(format!("{provider} lists no models.\n"));
      }
      Ok(
        report
          .models
          .iter()
          .map(|m| format!("{}\n", m.id))
          .collect(),
      )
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

/// `chook config login`: what happened as a report, and as the text
/// (or the error) the command prints without `--json`.
fn login(
  provider: String,
  url: Option<String>,
  model: Option<String>,
  default: bool,
) -> (LoginReport, Result<String>) {
  let mut report = LoginReport {
    provider: provider.clone(),
    ..LoginReport::default()
  };
  let mut ui = login::Scripted {
    url,
    model,
    make_default: default,
    ..login::Scripted::default()
  };
  let outcome = run_login(&provider, &mut ui);
  report.messages = ui.said.clone();
  report.messages.extend(ui.warned.iter().cloned());
  if let Some((url, check)) = &ui.check {
    report.url = Some(url.clone());
    report.checked = matches!(check, KeyCheck::Works(_));
  }
  let problem = |kind: &str, detail: &str| LoginProblem {
    kind: kind.to_string(),
    detail: detail.trim_end_matches('.').to_string(),
  };
  match outcome {
    Ok((Some(done), was_default)) => {
      report.ok = true;
      report.url = Some(done.provider.url.clone());
      report.recommended = chook_core::models::pick_chat_model(&done.models);
      report.models = sorted(done.models);
      report.model = done.provider.model.clone();
      report.stored = done.stored.map(|p| p.label().to_string());
      report.default = done.made_default || was_default;
      let text = ui.said.iter().map(|l| format!("{l}\n")).collect();
      (report, Ok(text))
    }
    Ok((None, _)) => {
      let why = ui
        .warned
        .last()
        .or(ui.said.last())
        .cloned()
        .unwrap_or_else(|| "nothing was changed".into());
      report.problem = Some(match &ui.check {
        Some((_, KeyCheck::Rejected(d))) => problem("rejected", d),
        Some((_, KeyCheck::Unreachable(d))) => problem("unreachable", d),
        Some((_, KeyCheck::Unexpected(d))) => problem("unexpected", d),
        _ => problem("refused", &why),
      });
      (report, Err(anyhow::anyhow!("{why}")))
    }
    Err(e) => {
      report.problem = Some(problem("refused", &format!("{e:#}")));
      (report, Err(e))
    }
  }
}

/// `chook config check`: the provider's key tried with its model list.
fn check(provider: &str) -> LoginReport {
  let mut report = LoginReport {
    provider: provider.to_string(),
    ..LoginReport::default()
  };
  let refused = |why: String| LoginProblem {
    kind: "refused".into(),
    detail: why,
  };
  let def = match config::load_file_config() {
    Ok(file) => config::all_providers(&file)
      .into_iter()
      .find(|d| d.name == provider),
    Err(e) => {
      report.problem = Some(refused(format!("{e:#}")));
      return report;
    }
  };
  let Some(def) = def else {
    report.problem =
      Some(refused(format!("there is no provider `{provider}`")));
    return report;
  };
  report.url = Some(def.url.clone());
  report.model = def.model.clone();
  let checked = tokio::runtime::Builder::new_current_thread()
    .enable_all()
    .build()
    .map_err(anyhow::Error::from)
    .and_then(|rt| rt.block_on(login::check_provider(&def)));
  let problem = |kind: &str, detail: &str| LoginProblem {
    kind: kind.into(),
    detail: detail.trim_end_matches('.').to_string(),
  };
  match checked {
    Ok(KeyCheck::Works(models)) => {
      report.ok = true;
      report.checked = true;
      report.recommended = chook_core::models::pick_chat_model(&models);
      report.models = sorted(models);
    }
    Ok(KeyCheck::NoModelList) => report.ok = true,
    Ok(KeyCheck::Rejected(d)) => report.problem = Some(problem("rejected", &d)),
    Ok(KeyCheck::Unreachable(d)) => {
      report.problem = Some(problem("unreachable", &d))
    }
    Ok(KeyCheck::Unexpected(d)) => {
      report.problem = Some(problem("unexpected", &d))
    }
    Err(e) => report.problem = Some(refused(format!("{e:#}"))),
  }
  report
}

/// `names` by name.
fn sorted(mut names: Vec<String>) -> Vec<String> {
  names.sort();
  names
}

/// `chook config models`: the provider's models as its list says now,
/// with what chook knows about each ([models] of the config included).
fn models(provider: &str) -> ProviderModels {
  let checked = check(provider);
  ProviderModels {
    provider: checked.provider,
    ok: checked.ok,
    listed: checked.checked,
    models: checked
      .models
      .iter()
      .map(|id| {
        let mut info = chook_core::proto::model_info(id, false);
        info.recommended = checked.recommended.as_ref() == Some(id);
        info
      })
      .collect(),
    model: checked.model,
    problem: checked.problem,
  }
}

/// Reads the key from stdin and runs the login flow with `ui`; also
/// whether the provider was the default before.
fn run_login(
  provider: &str,
  ui: &mut login::Scripted,
) -> Result<(Option<login::LoggedIn>, bool)> {
  let mut key = String::new();
  std::io::stdin()
    .take(16 * 1024)
    .read_to_string(&mut key)
    .context("cannot read the key from stdin")?;
  let key = key.lines().next().unwrap_or("").trim().to_string();
  if key.is_empty() {
    bail!("no key on stdin");
  }
  ui.key = Some(key);
  let file = config::load_file_config()?;
  let was_default = file.default.as_deref() == Some(provider);
  let env = login::Env::system(&file, false);
  let runtime = tokio::runtime::Builder::new_current_thread()
    .enable_all()
    .build()
    .context("cannot start the async runtime")?;
  let done = runtime.block_on(login::login(&file, Some(provider), ui, &env))?;
  Ok((done, was_default))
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
  if let Some(c) = &r.last_choice {
    let model = c
      .model
      .as_deref()
      .map(|m| format!(" with {m}"))
      .unwrap_or_default();
    out.push_str(&format!(
      "chosen last: {}{model} (new sessions start with it)\n",
      c.provider
    ));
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
