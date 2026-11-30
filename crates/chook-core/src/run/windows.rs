//! The runner on Windows. The warden starts it in an AppContainer of its
//! own, opened to the commands' folders only, inside a job that kills
//! everything in it when the session ends and that nothing can leave
//! (see `appcontainer::start_runner`). Each command runs in a job of its
//! own, nested in that one: when the command's shell ends, when it is
//! stopped or times out, the job is ended with everything the command
//! started.

use std::ffi::OsString;
use std::fs::File;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};

use super::wire::{GIT_GAP, NUL_GAP, NetSetup, Report, Setup};
use crate::appcontainer;

type Done = Box<dyn FnOnce(Option<i32>, Option<i32>) + Send>;

pub struct Confined;

#[derive(Clone)]
pub struct Proc {
  pid: u32,
  process: Arc<OwnedHandle>,
  job: Arc<OwnedHandle>,
}

impl Proc {
  pub fn pid(&self) -> u32 {
    self.pid
  }

  /// Windows has no polite way to ask a program without a console to
  /// end: the same as [`Proc::kill`].
  pub fn terminate(&self) {
    self.kill();
  }

  pub fn kill(&self) {
    appcontainer::kill_job(&self.job);
  }
}

pub fn confine(setup: &Setup) -> Result<(Confined, Report)> {
  let inside = appcontainer::inside();
  let profile = std::env::var(appcontainer::RUN_PROFILE_ENV).ok();
  let mut gaps = Vec::new();
  let network = match (&setup.network, inside) {
    (_, false) => "network not restricted".to_string(),
    (NetSetup::None, true) => "no network".to_string(),
    (NetSetup::Ports(_), true) => {
      gaps.push(
        "the network is not limited to the provider (an AppContainer gets \
         all of it or none)"
          .into(),
      );
      "network not limited to the provider".to_string()
    }
    (NetSetup::Any, true) => "network not restricted".to_string(),
  };
  if let Some(gap) = git_gap(setup, inside) {
    gaps.push(gap);
  }
  // The null device lets Everyone in, which does not take in
  // AppContainers; some systems open it to them as well.
  if inside && File::options().write(true).open("NUL").is_err() {
    gaps.push(NUL_GAP.into());
  }
  let mechanism = match (inside, profile) {
    (true, Some(p)) => format!("AppContainer {p}"),
    (true, None) => "AppContainer".to_string(),
    (false, _) if setup.confine => {
      "not confined: the AppContainer could not be set up".to_string()
    }
    (false, _) => "AppContainer off".to_string(),
  };
  Ok((
    Confined,
    Report {
      confined: inside,
      mechanism,
      network,
      tree: "job object".into(),
      gaps,
      max_network: None,
    },
  ))
}

/// Why the repositories' `.git` are not read only for confined commands:
/// an AppContainer is opened to the whole project folder, and an entry
/// that denies part of it is ignored for the container (see
/// `appcontainer`). So a command could leave a hook or a git setting
/// there that git runs later outside the sandbox. None when no `.git` was
/// to be protected, or when the commands are not confined (each one asks
/// then).
fn git_gap(setup: &Setup, inside: bool) -> Option<String> {
  (inside && !setup.read_only_inside.is_empty()).then(|| {
    format!(
      "{GIT_GAP}: Windows cannot make it read only for commands (see \
       \"What it does not cover\" in chook's docs/commands.md)"
    )
  })
}

/// The command line for `CreateProcessW`: `cmd.exe /d /s /c "<command>"`
/// (with `/s`, cmd takes everything between the outer quotes as it is),
/// or the shell's arguments and the command quoted as one argument.
pub fn command_line(shell: &[String], command: &str) -> OsString {
  let mut line = OsString::new();
  for (i, part) in shell.iter().enumerate() {
    if i > 0 {
      line.push(" ");
    }
    line.push(appcontainer::quote_arg(part.as_ref()));
  }
  let cmd = shell
    .first()
    .is_some_and(|p| p.to_ascii_lowercase().ends_with("cmd.exe"));
  line.push(" ");
  if cmd {
    line.push(format!("\"{command}\""));
  } else {
    line.push(appcontainer::quote_arg(command.as_ref()));
  }
  line
}

impl Confined {
  pub fn spawn(
    &self,
    setup: &Setup,
    command: &str,
    cwd: &Path,
    input: Option<&[u8]>,
    split: bool,
  ) -> Result<(Proc, File, Option<File>)> {
    let Some(program) = setup.shell.first() else {
      bail!("no shell is set");
    };
    let (reader, writer) = std::io::pipe().context("cannot make a pipe")?;
    // stdin: a pipe a thread writes the input into, or one that is at its
    // end at once (its writing end is dropped here). Not NUL: the runner
    // is in an AppContainer, and a stock Windows does not let one open the
    // null device (Access is denied).
    let (stdin, feed) = match input {
      Some(bytes) => {
        let (r, w) = std::io::pipe().context("cannot make a pipe")?;
        (File::from(OwnedHandle::from(r)), Some((w, bytes.to_vec())))
      }
      None => {
        let (r, _) = std::io::pipe().context("cannot make a pipe")?;
        (File::from(OwnedHandle::from(r)), None)
      }
    };
    let (stdout_r, stdout_w) = if split {
      let (r, w) = std::io::pipe().context("cannot make a pipe")?;
      (Some(File::from(OwnedHandle::from(r))), Some(w))
    } else {
      (None, None)
    };
    let job = appcontainer::command_job()?;
    let env: Vec<(OsString, OsString)> = setup
      .env
      .iter()
      .map(|(k, v)| (OsString::from(k), OsString::from(v)))
      .collect();
    let line = command_line(&setup.shell, command);
    let (process, pid) = appcontainer::start_in_job(
      Path::new(program),
      &line,
      cwd,
      &env,
      [
        stdin.as_raw_handle(),
        stdout_w
          .as_ref()
          .map_or(writer.as_raw_handle(), |w| w.as_raw_handle()),
        writer.as_raw_handle(),
      ],
      &job,
    )?;
    drop(writer);
    drop(stdout_w);
    drop(stdin);
    if let Some((mut w, bytes)) = feed {
      std::thread::spawn(move || {
        use std::io::Write;
        let _ = w.write_all(&bytes);
      });
    }
    Ok((
      Proc {
        pid,
        process: Arc::new(process),
        job: Arc::new(job),
      },
      File::from(OwnedHandle::from(reader)),
      stdout_r,
    ))
  }

  pub fn watch(&self, proc: &Proc, done: Done) {
    let p = proc.clone();
    std::thread::spawn(move || {
      let code = appcontainer::wait_process(&p.process);
      // Nothing outlives the command's shell.
      p.kill();
      done(Some(code as i32), None);
    });
  }

  pub fn sweep(&self, _live: &[u32]) {}
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn cmd_gets_the_command_as_it_is() {
    let shell: Vec<String> =
      ["C:\\Windows\\System32\\cmd.exe", "/d", "/s", "/c"]
        .map(String::from)
        .to_vec();
    let line = command_line(&shell, "echo \"a b\" && dir");
    assert_eq!(
      line.to_string_lossy(),
      "C:\\Windows\\System32\\cmd.exe /d /s /c \"echo \"a b\" && dir\""
    );
  }

  #[test]
  fn the_startup_line_says_that_git_is_not_protected() {
    let mut setup = Setup::default();
    assert_eq!(git_gap(&setup, true), None, "no .git to protect");
    setup.read_only_inside = vec!["C:\\p\\.git".into()];
    // Not confined: each command asks anyway.
    assert_eq!(git_gap(&setup, false), None);
    let report = Report {
      confined: true,
      mechanism: "AppContainer".into(),
      network: "no network".into(),
      gaps: git_gap(&setup, true).into_iter().collect(),
      ..Report::default()
    };
    let line = super::super::describe(&report);
    assert!(
      line.starts_with(
        "commands: AppContainer, no network, .git is not protected: \
         Windows cannot make it read only"
      ),
      "{line}"
    );
  }
}
