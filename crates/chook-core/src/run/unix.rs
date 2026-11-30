//! The runner on Unix systems other than Linux (macOS): no kernel
//! confinement yet, so every command asks first (see `run::decide`).
//! Each command runs in a process group of its own, which is killed when
//! the command ends, is stopped, or the runner goes.

use std::fs::File;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};

use super::wire::{Report, Setup};

type Done = Box<dyn FnOnce(Option<i32>, Option<i32>) + Send>;

pub struct Confined;

#[derive(Clone)]
pub struct Proc {
  pid: i32,
  child: Arc<Mutex<Option<std::process::Child>>>,
}

impl Proc {
  pub fn pid(&self) -> u32 {
    self.pid as u32
  }

  pub fn terminate(&self) {
    // SAFETY: a plain kill of our own process group.
    unsafe {
      libc::kill(-self.pid, libc::SIGTERM);
    }
  }

  pub fn kill(&self) {
    // SAFETY: as above.
    unsafe {
      libc::kill(-self.pid, libc::SIGKILL);
    }
  }
}

pub fn confine(_setup: &Setup) -> Result<(Confined, Report)> {
  Ok((
    Confined,
    Report {
      confined: false,
      mechanism: "not confined: this system has no sandbox for chook yet"
        .into(),
      network: "network not restricted".into(),
      tree: "process group".into(),
      gaps: Vec::new(),
      max_network: None,
    },
  ))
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
    let Some((program, args)) = setup.shell.split_first() else {
      bail!("no shell is set");
    };
    let (reader, writer) = std::io::pipe().context("cannot make a pipe")?;
    let mut cmd = Command::new(program);
    cmd
      .args(args)
      .arg(command)
      .current_dir(cwd)
      .env_clear()
      .envs(setup.env.iter().map(|(k, v)| (k, v)))
      .stdin(if input.is_some() {
        Stdio::piped()
      } else {
        Stdio::null()
      })
      .process_group(0);
    if split {
      cmd.stdout(Stdio::piped()).stderr(writer);
    } else {
      cmd.stdout(writer.try_clone()?).stderr(writer);
    }
    let mut child = cmd.spawn().context("cannot start the shell")?;
    // Dropped (closed) as soon as the input is written.
    if let (Some(bytes), Some(mut stdin)) = (input, child.stdin.take()) {
      let bytes = bytes.to_vec();
      std::thread::spawn(move || {
        use std::io::Write;
        let _ = stdin.write_all(&bytes);
      });
    }
    let stdout = child
      .stdout
      .take()
      .map(|s| File::from(std::os::fd::OwnedFd::from(s)));
    let pid = child.id() as i32;
    Ok((
      Proc {
        pid,
        child: Arc::new(Mutex::new(Some(child))),
      },
      File::from(std::os::fd::OwnedFd::from(reader)),
      stdout,
    ))
  }

  pub fn watch(&self, proc: &Proc, done: Done) {
    let child = Arc::clone(&proc.child);
    std::thread::spawn(move || {
      use std::os::unix::process::ExitStatusExt;
      let taken = child.lock().expect("child").take();
      let status = taken.and_then(|mut c| c.wait().ok());
      done(
        status.and_then(|s| s.code()),
        status.and_then(|s| s.signal()),
      );
    });
  }

  pub fn sweep(&self, _live: &[u32]) {}
}
