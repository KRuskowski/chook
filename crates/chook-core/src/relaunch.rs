//! Restarting an interactive session with other folders.
//!
//! The kernel lock (Landlock, an AppContainer) only ever narrows what a
//! process may reach; once on, nothing can widen it again, and the locked
//! process cannot even start a program. So when the user adds a folder
//! to a running terminal session (`/add-dir`), the session has to start
//! over in a new process that is locked to the larger set of folders,
//! going on with the same conversation.
//!
//! For that, an interactive terminal session does not run in the process
//! the user started: that process becomes a *launcher*, which starts the
//! session as a child (the same program and arguments, with
//! [`RELAUNCH_ENV`] naming a file in chook's data folder) and waits for
//! it. The child works as before: it loads the config, locks itself in,
//! talks to the user on the terminal. To change its folders it writes
//! what the next session takes over ([`crate::projects::Restart`]) to that
//! file and exits with [`RESTART_CODE`]; the launcher checks the folders
//! (as at any start: they must exist, may not be the whole home folder,
//! ...) and starts the child again with [`crate::projects::RESTART_ENV`]
//! set. Any other exit code ends the launcher with it.
//!
//! The launcher holds no key and never locks itself: it reads the config
//! file only to tell whether the session is interactive, never runs a
//! `key_cmd`, and does nothing but start and wait. Ctrl+C reaches the
//! child, which shares the terminal; the launcher ignores it. A `SIGTERM`
//! or `SIGHUP` for the launcher is passed on to the child.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result};

use crate::projects::{Guard, RESTART_ENV, Restart};

/// The environment variable that tells a session where to write its
/// restart, and that a launcher waits for it.
pub const RELAUNCH_ENV: &str = "CHOOK_RELAUNCH";
/// The exit code of a session that asks its launcher to start it again.
pub const RESTART_CODE: u8 = 75;

/// The file a session under a launcher writes its restart to, when it
/// has one (and is not a helper).
pub fn restart_file() -> Option<PathBuf> {
  if crate::helpers::is_helper() {
    return None;
  }
  std::env::var_os(RELAUNCH_ENV)
    .filter(|v| !v.is_empty())
    .map(PathBuf::from)
}

/// True when this process runs under a launcher.
pub fn available() -> bool {
  restart_file().is_some()
}

/// What a restarted session takes over (from [`RESTART_ENV`]); none in a
/// helper, which never restarts and must not take its parent's.
pub fn restart_state() -> Option<Result<Restart>> {
  if crate::helpers::is_helper() {
    return None;
  }
  let text = std::env::var(RESTART_ENV).ok().filter(|t| !t.is_empty())?;
  Some(Restart::from_env(&text))
}

/// Asks the launcher for a restart: writes `restart` to the file it
/// named. The caller then ends the session with [`RESTART_CODE`].
pub fn request(restart: &Restart) -> Result<()> {
  let file = restart_file()
    .context("this session was not started by a launcher; restart chook")?;
  std::fs::write(&file, restart.to_env())
    .with_context(|| format!("cannot write {}", file.display()))
}

/// Runs the session as a child of this process, again for every restart
/// it asks for, and returns its exit code. `data_dir` is chook's data
/// folder, where the restart file lies.
///
/// The terminal's settings are taken when the launcher starts and put
/// back each time the session ends, so that a session that could not do
/// it itself (killed, or stopped by a signal it does not handle) leaves
/// line editing and echo on; after one that a signal ended, the modes it
/// may have switched on (bracketed paste, the mouse, the keyboard
/// protocol, its scroll region, a hidden cursor) are switched off too.
pub fn run(data_dir: &Path) -> Result<i32> {
  let tty = imp::Tty::save();
  run_with(data_dir, &mut |cmd| {
    let mut child = cmd.spawn().context("cannot start the session")?;
    watch(child.id());
    let status = child.wait().context("cannot wait for the session");
    watch(0);
    if let Ok(s) = &status {
      tty.restore(s);
    }
    status
  })
}

/// [`run`], with `start` starting the session from the command it is
/// given and waiting for it to end (the full-screen terminal UI hosts it
/// on a terminal of its own). `start` calls [`watch`] with the child's
/// process id while it runs, so that signals for the launcher reach it.
pub fn run_with(
  data_dir: &Path,
  start: &mut dyn FnMut(&mut Command) -> Result<std::process::ExitStatus>,
) -> Result<i32> {
  std::fs::create_dir_all(data_dir)
    .with_context(|| format!("cannot create {}", data_dir.display()))?;
  let file = data_dir.join(format!("restart-{}.json", std::process::id()));
  let exe = std::env::current_exe().context("cannot find chook itself")?;
  let args: Vec<std::ffi::OsString> = std::env::args_os().skip(1).collect();
  imp::ignore_interrupts();
  let mut restart: Option<String> = None;
  loop {
    let _ = std::fs::remove_file(&file);
    let mut cmd = Command::new(&exe);
    cmd.args(&args).env(RELAUNCH_ENV, &file);
    match &restart {
      Some(text) => cmd.env(RESTART_ENV, text),
      None => cmd.env_remove(RESTART_ENV),
    };
    let status = start(&mut cmd)?;
    // What the session could not remove itself: its folder under the
    // lock, or all of it when it was killed (see crate::scratch).
    crate::scratch::sweep(data_dir);
    let code = imp::code(&status);
    if code != i32::from(RESTART_CODE) {
      let _ = std::fs::remove_file(&file);
      return Ok(code);
    }
    let Ok(text) = std::fs::read_to_string(&file) else {
      // Not a restart after all; the exit code is the session's.
      return Ok(code);
    };
    let _ = std::fs::remove_file(&file);
    restart = Some(next(&text, restart.as_deref()));
  }
}

/// The session's process id, for passing on `SIGTERM` and `SIGHUP`; 0
/// once it ended.
pub fn watch(pid: u32) {
  imp::watch(pid);
}

/// The restart to start with after a session asked for `asked`: as asked
/// when its folders pass the checks of a start; otherwise the folders of
/// `before` (none: those of the command line) with the conversation
/// asked for, and a notice that says why. The launcher never writes on
/// the terminal: the full screen owns it while the session runs, and
/// anything written there would land over it. The new session tells
/// the notice with its notes instead, where it belongs.
fn next(asked: &str, before: Option<&str>) -> String {
  let asked = match Restart::from_env(asked) {
    Ok(r) => r,
    Err(e) => {
      let mut again = before
        .and_then(|b| Restart::from_env(b).ok())
        .unwrap_or_default();
      again.notices = vec![format!("{e:#}; started again as before")];
      return again.to_env();
    }
  };
  match asked.checked(&Guard::system()) {
    Ok(_) => asked.to_env(),
    Err(e) => {
      let folders = before
        .and_then(|b| Restart::from_env(b).ok())
        .and_then(|b| b.folders);
      // What the session said about the folders it asked for is void.
      let notices = vec![format!(
        "the folders cannot be used ({e:#}); going on with the ones before"
      )];
      Restart {
        resume: asked.resume,
        folders,
        mode: asked.mode,
        run: asked.run,
        provider: asked.provider,
        model: asked.model,
        notices,
      }
      .to_env()
    }
  }
}

#[cfg(unix)]
mod imp {
  use std::sync::atomic::{AtomicI32, Ordering};

  /// The child to pass signals on to; 0 while none runs.
  static CHILD: AtomicI32 = AtomicI32::new(0);

  extern "C" fn ignore(_: libc::c_int) {}

  extern "C" fn pass_on(sig: libc::c_int) {
    let pid = CHILD.load(Ordering::SeqCst);
    if pid > 0 {
      // SAFETY: kill is async-signal-safe.
      unsafe { libc::kill(pid, sig) };
    }
  }

  /// Ctrl+C and Ctrl+\ are for the child, which gets them from the
  /// terminal too. A handler, not SIG_IGN: the child must not inherit
  /// the ignoring (handlers are reset by exec).
  pub fn ignore_interrupts() {
    // SAFETY: plain handlers that only call async-signal-safe functions.
    unsafe {
      libc::signal(libc::SIGINT, ignore as libc::sighandler_t);
      libc::signal(libc::SIGQUIT, ignore as libc::sighandler_t);
      libc::signal(libc::SIGTERM, pass_on as libc::sighandler_t);
      libc::signal(libc::SIGHUP, pass_on as libc::sighandler_t);
    }
  }

  pub fn watch(pid: u32) {
    CHILD.store(i32::try_from(pid).unwrap_or(0), Ordering::SeqCst);
  }

  pub fn code(status: &std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status
      .code()
      .or_else(|| status.signal().map(|s| 128 + s))
      .unwrap_or(1)
  }

  /// Off again: bracketed paste, the mouse reports, one level of the
  /// kitty keyboard protocol; the scroll region (the cursor kept where
  /// it is) and the cursor shown.
  const MODES_OFF: &str = "\x1b[?2004l\x1b[?1000l\x1b[?1002l\x1b[?1003l\
    \x1b[?1006l\x1b[<u\x1b7\x1b[r\x1b8\x1b[?25h";

  /// The terminal's settings as the launcher found them.
  pub struct Tty(Option<libc::termios>);

  impl Tty {
    pub fn save() -> Tty {
      // SAFETY: termios is plain data, filled in by tcgetattr.
      unsafe {
        let mut t: libc::termios = std::mem::zeroed();
        if libc::isatty(0) != 1 || libc::tcgetattr(0, &mut t) != 0 {
          return Tty(None);
        }
        Tty(Some(t))
      }
    }

    /// Puts them back after the session ended with `status`.
    pub fn restore(&self, status: &std::process::ExitStatus) {
      use std::io::Write;
      use std::os::unix::process::ExitStatusExt;
      let Some(t) = self.0 else {
        return;
      };
      // SAFETY: plain calls on the standard descriptors.
      unsafe {
        // Only in the foreground: in the background, changing the
        // terminal would stop the launcher (SIGTTOU), and the terminal
        // is someone else's then.
        if libc::tcgetpgrp(0) != libc::getpgrp() {
          return;
        }
        if status.signal().is_some() && libc::isatty(1) == 1 {
          let mut out = std::io::stdout().lock();
          let _ = out.write_all(MODES_OFF.as_bytes());
          let _ = out.flush();
        }
        libc::tcsetattr(0, libc::TCSANOW, &t);
      }
    }
  }
}

#[cfg(windows)]
mod imp {
  use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;

  /// Ctrl+C and Ctrl+Break are for the child, which shares the console.
  unsafe extern "system" fn on_console_event(kind: u32) -> i32 {
    // CTRL_C_EVENT, CTRL_BREAK_EVENT: handled (ignored) here.
    i32::from(kind <= 1)
  }

  /// A handler routine, not the "ignore" flag, which children inherit.
  pub fn ignore_interrupts() {
    // SAFETY: a handler with the right signature, for the process' life.
    unsafe { SetConsoleCtrlHandler(Some(on_console_event), 1) };
  }

  pub fn watch(_: u32) {}

  pub fn code(status: &std::process::ExitStatus) -> i32 {
    status.code().unwrap_or(1)
  }

  /// The console puts itself back; nothing to keep.
  pub struct Tty;

  impl Tty {
    pub fn save() -> Tty {
      Tty
    }

    pub fn restore(&self, _status: &std::process::ExitStatus) {}
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::projects::{Folder, FolderAccess, Folders};

  #[test]
  fn a_restart_with_unusable_folders_keeps_the_ones_before() {
    let tmp = tempfile::tempdir().unwrap();
    let base = crate::paths::canonical(tmp.path()).unwrap();
    std::fs::create_dir_all(base.join("api")).unwrap();
    std::fs::create_dir_all(base.join("web")).unwrap();
    let folders = |names: &[&str]| Folders {
      project: None,
      list: names
        .iter()
        .map(|n| Folder {
          name: n.to_string(),
          path: base.join(n),
          access: FolderAccess::Write,
        })
        .collect(),
    };
    let restart = |resume: &str, f: Option<Folders>| Restart {
      resume: Some(resume.into()),
      folders: f,
      ..Restart::default()
    };
    let good = restart("c1", Some(folders(&["api", "web"]))).to_env();
    assert_eq!(next(&good, None), good);
    // A folder that does not exist: the conversation goes on, with the
    // folders it had; the new session says why (the launcher itself
    // writes nothing on the terminal, which the full screen owns).
    let mut bad = restart("c2", Some(folders(&["api", "gone"])));
    bad.notices = vec!["`gone` is new".into()];
    let bad = bad.to_env();
    let after = Restart::from_env(&next(&bad, Some(&good))).unwrap();
    let said = |r: &Restart| r.notices.join("\n");
    assert_eq!(after.folders, Some(folders(&["api", "web"])));
    assert_eq!(after.resume.as_deref(), Some("c2"));
    assert_eq!(after.notices.len(), 1, "{}", said(&after));
    assert!(
      said(&after).contains("cannot be used")
        && said(&after).contains("going on with the ones before"),
      "{}",
      said(&after)
    );
    let after = Restart::from_env(&next(&bad, None)).unwrap();
    assert_eq!(after.folders, None);
    assert_eq!(after.resume.as_deref(), Some("c2"));
    assert_eq!(after.notices.len(), 1);
    // Not a restart at all: as before, and why.
    let after = Restart::from_env(&next("{", Some(&good))).unwrap();
    assert_eq!(after.folders, Some(folders(&["api", "web"])));
    assert!(said(&after).contains("started again as before"));
  }
}
