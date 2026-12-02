//! The jobs the window glue does for the app that take a while or need
//! the desktop: the folder and file dialogs, `chook config` commands
//! (reading and changing the settings, keeping a key), `chook version`
//! (Settings › About), `chook project` commands (listing and
//! changing the saved projects) and `chook config models` (another
//! provider's models for the model picker). Each runs off the window's thread and
//! reports back through a channel; the window is woken when one
//! finishes. The window's thread never waits
//! for chook: on a busy computer starting chook can take many seconds,
//! and a window that stops answering for long is closed by the desktop.
//!
//! The dialogs and chook are behind traits ([`Picker`], [`ChookCli`]), so
//! tests run the same jobs with scripted ones, without a desktop or a
//! chook program.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use crate::app::{App, ConfigJob, FolderPurpose, GlueRequest};
use crate::picker::{Picked, Picker};
use crate::projects::Launch;
use crate::rpc::Wake;

/// Runs the `chook` program.
pub trait ChookCli: Send + Sync {
  /// `chook ARGS...` with `stdin`; what it printed, or why it failed.
  fn run(&self, args: &[String], stdin: Option<&str>)
  -> Result<String, String>;
}

/// The chook program found next to the app, on PATH, or chosen with
/// `--chook`.
pub struct SystemCli {
  pub chosen: Option<PathBuf>,
}

impl ChookCli for SystemCli {
  fn run(
    &self,
    args: &[String],
    stdin: Option<&str>,
  ) -> Result<String, String> {
    let chook =
      crate::start::find_chook(self.chosen.as_deref()).ok_or_else(|| {
        "chook was not found next to chook-gui or on PATH".to_string()
      })?;
    run_chook(&chook, args, stdin)
  }
}

/// Runs `chook ARGS...`, `stdin` written to it (a key: it never goes on
/// the command line).
pub fn run_chook(
  chook: &Path,
  args: &[String],
  stdin: Option<&str>,
) -> Result<String, String> {
  run_command(Command::new(chook), args, stdin)
}

/// [`run_chook`] with `cmd`, a `chook` command whose environment is set
/// (tests give it a home of its own).
pub fn run_command(
  mut cmd: Command,
  args: &[String],
  stdin: Option<&str>,
) -> Result<String, String> {
  let chook = PathBuf::from(cmd.get_program());
  cmd
    .args(args)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
  #[cfg(windows)]
  {
    use std::os::windows::process::CommandExt;
    // No console window.
    cmd.creation_flags(0x0800_0000);
  }
  let mut child = cmd
    .spawn()
    .map_err(|e| format!("cannot start {}: {e}", chook.display()))?;
  // Written and closed (dropped) before chook is waited for: it reads
  // stdin to its end.
  if let Some(mut input) = child.stdin.take() {
    use std::io::Write;
    if let Some(text) = stdin {
      let _ = input.write_all(text.as_bytes());
      let _ = input.write_all(b"\n");
    }
  }
  let out = child
    .wait_with_output()
    .map_err(|e| format!("{} did not finish: {e}", chook.display()))?;
  if out.status.success() {
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
  } else {
    let err = String::from_utf8_lossy(&out.stderr);
    let err = err.trim();
    let err = err.strip_prefix("error: ").unwrap_or(err);
    Err(if err.is_empty() {
      format!("chook {} failed", args.first().map_or("", |a| a.as_str()))
    } else {
      err.to_string()
    })
  }
}

/// What a job came to.
enum Done {
  Folder {
    session: u64,
    purpose: FolderPurpose,
    picked: Picked<PathBuf>,
  },
  Files(Picked<Vec<PathBuf>>),
  Config(ConfigJob, Result<String, String>),
  /// `chook version --json [--check]`: whether it checked, its answer.
  Version(bool, Result<String, String>),
  Project {
    session: u64,
    then: Option<Launch>,
    result: Result<String, String>,
  },
  Projects(Result<String, String>),
  /// `chook config models NAME --json`: the provider, its answer.
  ProviderModels(String, Result<String, String>),
}

/// A command of the `chook` program, run in order with the others.
enum CliJob {
  Config(ConfigJob),
  /// `chook version --json`, with `--check` when true.
  Version(bool),
  /// `chook project ARGS`, for session `session`; what to open after.
  Project {
    session: u64,
    args: Vec<String>,
    then: Option<Launch>,
  },
  /// `chook project list --json`.
  ListProjects,
}

/// The glue's jobs: started from the app's requests, finished into it.
pub struct Jobs {
  picker: Arc<dyn Picker>,
  /// `chook` commands run one after the other on one thread, so a
  /// change is read back only after it was written.
  cli_tx: Sender<CliJob>,
  /// For the jobs that run on threads of their own (another provider's
  /// models: a slow provider holds up neither the others nor Settings).
  cli: Arc<dyn ChookCli>,
  tx: Sender<Done>,
  rx: Receiver<Done>,
  wake: Wake,
  /// Jobs started and not yet handed back.
  running: usize,
}

impl Jobs {
  pub fn new(
    picker: Arc<dyn Picker>,
    cli: Arc<dyn ChookCli>,
    wake: Wake,
  ) -> Jobs {
    let (tx, rx) = channel();
    let (cli_tx, cli_rx) = channel::<CliJob>();
    let done = tx.clone();
    let woken = wake.clone();
    let shared = Arc::clone(&cli);
    std::thread::spawn(move || {
      for job in cli_rx {
        let out = match job {
          CliJob::Config(job) => {
            let (args, stdin) = job.command();
            Done::Config(job, cli.run(&args, stdin.as_deref()))
          }
          CliJob::Version(check) => {
            let mut args = vec!["version".to_string(), "--json".into()];
            if check {
              args.push("--check".into());
            }
            Done::Version(check, cli.run(&args, None))
          }
          CliJob::Project {
            session,
            mut args,
            then,
          } => {
            args.insert(0, "project".into());
            Done::Project {
              session,
              then,
              result: cli.run(&args, None),
            }
          }
          CliJob::ListProjects => {
            let args = ["project", "list", "--json"].map(String::from);
            Done::Projects(cli.run(&args, None))
          }
        };
        if done.send(out).is_err() {
          break;
        }
        woken();
      }
    });
    Jobs {
      picker,
      cli_tx,
      cli: shared,
      tx,
      rx,
      wake,
      running: 0,
    }
  }

  /// Whether every job started has been handed back.
  pub fn idle(&self) -> bool {
    self.running == 0
  }

  /// Starts the app's requests that are jobs (dialogs, `chook config`);
  /// leaves the others in `app.glue` for the window glue.
  pub fn start(&mut self, app: &mut App) {
    for (session, args, then) in app.take_project_ops() {
      self.running += 1;
      let _ = self.cli_tx.send(CliJob::Project {
        session,
        args,
        then,
      });
    }
    if std::mem::take(&mut app.projects_stale) {
      self.running += 1;
      let _ = self.cli_tx.send(CliJob::ListProjects);
    }
    let mut rest = Vec::new();
    for req in std::mem::take(&mut app.glue) {
      match req {
        GlueRequest::PickFolder { session, purpose } => {
          self.running += 1;
          let picker = Arc::clone(&self.picker);
          let tx = self.tx.clone();
          let wake = self.wake.clone();
          let start = dirs::home_dir();
          std::thread::spawn(move || {
            let picked = picker.pick_folder(purpose.title(), start.as_deref());
            let _ = tx.send(Done::Folder {
              session,
              purpose,
              picked,
            });
            wake();
          });
        }
        GlueRequest::PickFiles => {
          self.running += 1;
          let picker = Arc::clone(&self.picker);
          let tx = self.tx.clone();
          let wake = self.wake.clone();
          std::thread::spawn(move || {
            let picked = picker.pick_files("Attach files to the message");
            let _ = tx.send(Done::Files(picked));
            wake();
          });
        }
        // A key's check writes nothing and can wait 90 s for a server
        // that is asleep: on a thread of its own, so that the changes
        // and the reads of the settings do not wait for it.
        GlueRequest::Config(job @ ConfigJob::Check(_)) => {
          self.running += 1;
          let cli = Arc::clone(&self.cli);
          let tx = self.tx.clone();
          let wake = self.wake.clone();
          std::thread::spawn(move || {
            let (args, stdin) = job.command();
            let result = cli.run(&args, stdin.as_deref());
            let _ = tx.send(Done::Config(job, result));
            wake();
          });
        }
        GlueRequest::Config(job) => {
          self.running += 1;
          let _ = self.cli_tx.send(CliJob::Config(job));
        }
        GlueRequest::Version(check) => {
          self.running += 1;
          let _ = self.cli_tx.send(CliJob::Version(check));
        }
        GlueRequest::ProviderModels(name) => {
          self.running += 1;
          let cli = Arc::clone(&self.cli);
          let tx = self.tx.clone();
          let wake = self.wake.clone();
          std::thread::spawn(move || {
            let args =
              ["config", "models", name.as_str(), "--json"].map(String::from);
            let result = cli.run(&args, None);
            let _ = tx.send(Done::ProviderModels(name, result));
            wake();
          });
        }
        other => rest.push(other),
      }
    }
    app.glue = rest;
  }

  /// One turn of the window's loop: hands what finished to the app,
  /// then starts what it asked for, also what the finished jobs asked
  /// for in turn (a change done asks to read the settings again).
  /// Returns the requests that are the window's own (opening a link or
  /// a file, a screenshot).
  ///
  /// The order matters: started first and finished after, the requests
  /// a finished job made were left for the window, which dropped them
  /// (0.2.6: after a provider was removed or added, the settings were
  /// never read again and Settings kept showing the old list).
  pub fn pump(&mut self, app: &mut App) -> Vec<GlueRequest> {
    self.finish(app);
    self.start(app);
    std::mem::take(&mut app.glue)
  }

  /// Hands what finished to the app; returns how many jobs did.
  pub fn finish(&mut self, app: &mut App) -> usize {
    let mut n = 0;
    while let Ok(done) = self.rx.try_recv() {
      self.running = self.running.saturating_sub(1);
      deliver(app, done);
      n += 1;
    }
    n
  }

  /// Waits up to `timeout` for a job to finish and hands it to the app
  /// (for tests); false when none did.
  pub fn wait(&mut self, app: &mut App, timeout: Duration) -> bool {
    match self.rx.recv_timeout(timeout) {
      Ok(done) => {
        self.running = self.running.saturating_sub(1);
        deliver(app, done);
        true
      }
      Err(_) => false,
    }
  }
}

fn deliver(app: &mut App, done: Done) {
  match done {
    Done::Folder {
      session,
      purpose,
      picked,
    } => app.folder_picked(session, purpose, picked),
    Done::Files(Picked::Chosen(files)) => app.attach_files(&files),
    Done::Files(Picked::Cancelled) => {}
    Done::Files(Picked::Unavailable(why)) => app.glue_failed(&why),
    Done::Config(job, result) => app.config_done(job, result),
    Done::Version(check, result) => app.version_done(check, result),
    Done::Project {
      session,
      then,
      result,
    } => match result {
      Ok(_) => {
        if let Some(launch) = then {
          app.with_session(session, |a| a.open_request = Some(launch));
        }
      }
      Err(why) => {
        app.with_session(session, |a| a.project_failed(why));
      }
    },
    Done::Projects(Ok(json)) => {
      app.projects = crate::projects::parse_projects(&json)
    }
    // No chook, or an old one: no saved projects to show.
    Done::Projects(Err(_)) => {}
    Done::ProviderModels(name, result) => {
      app.provider_models_done(name, result)
    }
  }
}
