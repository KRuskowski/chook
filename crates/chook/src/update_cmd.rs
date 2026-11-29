//! `chook update`: look for a new release now, download and check it,
//! and put it in place, or say what to do for installations chook does
//! not update itself. And the automatic part: a release downloaded in the
//! background is put in place when chook next starts on a terminal (see
//! [`apply_at_start`]). The work is in `chook_core::updates`.

use std::ffi::OsString;
use std::io::{IsTerminal, Write};
use std::process::ExitCode;

use anyhow::{Context, Result};
use chook_core::config;
use chook_core::updates::{
  self, Cache, Install, Source, apply, lock, stage, verify,
};
use clap::Parser;

/// The command word.
pub const ARG: &str = "update";

/// `chook update` or `chook update --option`, not a question that starts
/// with the word.
pub fn wanted(args: &[OsString]) -> bool {
  args.get(1).is_some_and(|a| a == ARG)
    && args
      .iter()
      .skip(2)
      .all(|a| a.to_string_lossy().starts_with('-'))
}

#[derive(Parser, Debug)]
#[command(
  name = "chook update",
  about = "Install the newest chook release",
  long_about = "Looks for a newer chook release now, downloads the file \
                for this installation, checks its signature and puts it \
                in place. Debian packages are installed with apt; \
                installations for all users of a Windows computer are \
                left to the administrator."
)]
struct UpdateArgs {
  /// Only look and say what would be done.
  #[arg(long)]
  check: bool,
  /// For the desktop app: put a release that is already downloaded in
  /// place, quietly, if nothing else runs; prints `updated VERSION`.
  #[arg(long, hide = true)]
  apply_staged: bool,
}

pub fn main(args: Vec<OsString>) -> ExitCode {
  let mut all = vec![OsString::from("chook update")];
  all.extend(args);
  let parsed = match UpdateArgs::try_parse_from(all) {
    Ok(a) => a,
    Err(e) => e.exit(),
  };
  let result = if parsed.apply_staged {
    apply_staged()
  } else {
    run(parsed.check)
  };
  match result {
    Ok(code) => code,
    Err(e) => {
      eprintln!("error: {e:#}");
      ExitCode::FAILURE
    }
  }
}

fn data_dir() -> Result<std::path::PathBuf> {
  config::data_dir().context("this system has no data folder for chook")
}

fn run(check_only: bool) -> Result<ExitCode> {
  let data = data_dir()?;
  let current = updates::current_version();
  let install = Install::detect();
  let source = Source::from_env();
  if check_only {
    println!("This chook is {}.", install.describe());
  }
  let runtime = crate::runtime()?;
  // Asked now, whatever the daily look said.
  let mut cache = Cache::load(&data);
  cache.checked_at = None;
  let _ = cache.save(&data);
  let latest = runtime.block_on(updates::refresh(
    &data,
    current,
    &source.latest_url(),
    chrono::Utc::now(),
  ))?;
  let Some(release) = latest else {
    println!("chook {current} is the newest release.");
    stage::prune(&data, current);
    apply::clean_up(&install);
    return Ok(ExitCode::SUCCESS);
  };
  let v = &release.version;
  println!("chook {v} is out (you have {current}): {}", release.url);
  match &install {
    Install::MsiMachine | Install::Other | Install::Deb { repo: true, .. } => {
      println!("{}", install.how());
      return Ok(ExitCode::SUCCESS);
    }
    _ => {}
  }
  if check_only {
    println!(
      "{}",
      if install.automatic() {
        "`chook update` downloads, checks and installs it."
      } else {
        "`chook update` downloads and checks it."
      }
    );
    return Ok(ExitCode::SUCCESS);
  }
  let trusted = verify::Trusted::release()?;
  let staged = runtime.block_on(stage::stage(
    &source, &data, v, &install, &trusted, &progress,
  ));
  if std::io::stderr().is_terminal() {
    eprint!("\r{:72}\r", "");
  }
  let staged = staged?;
  println!("Downloaded and checked: signed by chook's release key.");
  if let Install::Deb { .. } = install {
    let files: Vec<String> = staged
      .files
      .iter()
      .map(|f| shell_quote(&staged.file(f).to_string_lossy()))
      .collect();
    println!(
      "Install it with:\n\n  sudo apt install {}\n",
      files.join(" ")
    );
    println!(
      "Or set up chook's apt repository once, and apt keeps chook up to \
       date (see the install guide)."
    );
    return Ok(ExitCode::SUCCESS);
  }
  let Some(alone) = lock::alone(&data)? else {
    println!(
      "Another chook is running (a session, the desktop app or a helper), \
       so the new version is installed the next time chook starts while \
       no other chook runs, or with `chook update` then."
    );
    return Ok(ExitCode::SUCCESS);
  };
  match apply::put_in_place(&install, &staged) {
    Ok(()) => {
      drop(alone);
      apply::set_failed(&data, None);
      stage::prune(&data, v);
      println!("chook {v} is installed.");
      Ok(ExitCode::SUCCESS)
    }
    Err(e) => {
      apply::set_failed(
        &data,
        Some(&apply::Failed {
          version: v.clone(),
          error: format!("{e:#}"),
        }),
      );
      Err(e).context(format!("installing chook {v} failed"))
    }
  }
}

fn progress(name: &str, got: u64, total: Option<u64>) {
  if !std::io::stderr().is_terminal() {
    return;
  }
  let mb = |b: u64| b as f64 / 1_048_576.0;
  let line = match total {
    Some(t) => format!("downloading {name}: {:.1} of {:.1} MB", mb(got), mb(t)),
    None => format!("downloading {name}: {:.1} MB", mb(got)),
  };
  // Plain spaces over the last line: no escape sequences, which older
  // Windows consoles print as text.
  eprint!("\r{line:72}");
  let _ = std::io::stderr().flush();
}

fn shell_quote(s: &str) -> String {
  if s
    .bytes()
    .all(|b| b.is_ascii_alphanumeric() || b"/._-+~".contains(&b))
  {
    s.to_string()
  } else {
    format!("'{}'", s.replace('\'', "'\\''"))
  }
}

/// `chook update --apply-staged`, for the desktop app at its start.
fn apply_staged() -> Result<ExitCode> {
  let data = data_dir()?;
  let file = config::load_file_config()?;
  let settings = file.updates.as_ref();
  if settings.and_then(|u| u.apply) == Some(false)
    || updates::switched_off(settings.and_then(|u| u.check), |n| {
      std::env::var(n).ok()
    })
    .is_some()
  {
    return Ok(ExitCode::SUCCESS);
  }
  if let Some(v) = put_pending_in_place(&data, &Install::detect())? {
    println!("updated {v}");
  }
  Ok(ExitCode::SUCCESS)
}

/// Puts a downloaded, checked release in place when one is waiting and
/// no other chook runs. The version it installed, if any.
fn put_pending_in_place(
  data: &std::path::Path,
  install: &Install,
) -> Result<Option<String>> {
  if !install.automatic() {
    return Ok(None);
  }
  let current = updates::current_version();
  let Ok(trusted) = verify::Trusted::release() else {
    return Ok(None);
  };
  let staged = match apply::pending(data, current, &trusted) {
    apply::Pending::Nothing => {
      apply::clean_up(install);
      return Ok(None);
    }
    apply::Pending::Refused(why) => {
      eprintln!("chook: a downloaded update was thrown away: {why}");
      return Ok(None);
    }
    apply::Pending::Ready(s) => s,
  };
  let Some(alone) = lock::alone(data)? else {
    return Ok(None);
  };
  let v = staged.version.clone();
  eprintln!("chook: installing chook {v} (you had {current})…");
  match apply::put_in_place(install, &staged) {
    Ok(()) => {
      drop(alone);
      apply::set_failed(data, None);
      stage::prune(data, &v);
      Ok(Some(v))
    }
    Err(e) => {
      apply::set_failed(
        data,
        Some(&apply::Failed {
          version: v.clone(),
          error: format!("{e:#}"),
        }),
      );
      eprintln!(
        "chook: installing chook {v} failed: {e:#}\nchook {current} goes on; \
         `chook update` tries again."
      );
      Ok(None)
    }
  }
}

/// At the start of a chat on a terminal: puts a downloaded update in
/// place and runs the new chook with the same arguments instead of this
/// one. Never while another chook runs, never for scripts or pipes, not
/// with `[updates] apply = false`.
pub fn apply_at_start(file: &config::FileConfig) -> Option<ExitCode> {
  let terminal = std::io::stdin().is_terminal()
    && std::io::stdout().is_terminal()
    && std::io::stderr().is_terminal();
  let settings = file.updates.as_ref();
  if !terminal
    || settings.and_then(|u| u.apply) == Some(false)
    || updates::switched_off(settings.and_then(|u| u.check), |n| {
      std::env::var(n).ok()
    })
    .is_some()
  {
    return None;
  }
  let data = config::data_dir()?;
  let install = Install::detect();
  let v = put_pending_in_place(&data, &install).ok()??;
  eprintln!("chook: chook {v} is installed; starting it.");
  let program = apply::program(&install)?;
  let args: Vec<OsString> = std::env::args_os().skip(1).collect();
  Some(apply::run_new(&program, &args))
}

#[cfg(test)]
mod tests {
  use super::*;

  fn os(args: &[&str]) -> Vec<OsString> {
    args.iter().map(Into::into).collect()
  }

  #[test]
  fn only_the_bare_word_and_options_are_the_command() {
    assert!(wanted(&os(&["chook", "update"])));
    assert!(wanted(&os(&["chook", "update", "--check"])));
    assert!(!wanted(&os(&["chook", "update", "the", "readme"])));
    assert!(!wanted(&os(&["chook", "what", "is", "an", "update"])));
    assert!(!wanted(&os(&["chook"])));
  }

  #[test]
  fn paths_are_quoted_for_the_shell_only_when_needed() {
    assert_eq!(
      shell_quote("/home/a/x_1.0-1_amd64.deb"),
      "/home/a/x_1.0-1_amd64.deb"
    );
    assert_eq!(shell_quote("/home/a b/x.deb"), "'/home/a b/x.deb'");
    assert_eq!(shell_quote("/it's/x.deb"), "'/it'\\''s/x.deb'");
  }
}
