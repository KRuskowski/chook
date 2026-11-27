//! The supervisor: a second chook process that does what the locked
//! session may not: run git and start helper agents, start the user's
//! editor, and write the user's config and key store.
//!
//! With file tools, Landlock forbids executing anything and writing
//! outside the project (see [`crate::lockdown`]). So before the lock goes
//! on, `main` starts the same binary as `chook __supervisor` with piped
//! stdin and stdout, and keeps the pipes. The supervisor is not locked,
//! which is why it accepts only a small fixed set of requests, one JSON
//! object per line:
//!
//! ```text
//! {"op":"create_workspace","task":"...","name_hint":"..."}
//! {"op":"start_agent","workspace":"...","task":"...","model":"..."}
//! {"op":"status","workspace":null}
//! {"op":"diff","workspace":"..."}
//! {"op":"merge","workspace":"..."}
//! {"op":"delete","workspace":"..."}
//! {"op":"run_editor","text":"..."}
//! {"op":"save_login","provider":"...","url":null,"model":null,
//!  "key":"...","make_default":false}
//! {"op":"add_rule","class":"edit","glob":"src/main.rs","policy":"allow"}
//! {"op":"shutdown"}
//! ```
//!
//! and answers each with one [`Reply`] line, in order. The very first line
//! from the parent is the [`Setup`]; the supervisor answers it with
//! [`Reply::Ready`] or an error and then exits. The setup is sent before
//! the parent locks itself, so what it says (the project, whether helpers
//! exist, which programs may be started) is the unlocked chook's word.
//!
//! The supervisor never runs a shell or a command made from model text:
//! git gets argument vectors, workspace names and model names are checked
//! (see [`crate::workspace`]), every path is derived from a checked name
//! below the workspaces folder or from the root, and helpers get their task
//! on stdin. The editor is the user's own `$VISUAL`/`$EDITOR`, started only
//! when `[sandbox] exec` lists `editor`, with the text in a file. Logins
//! and rules are checked (provider and model names, URLs, rule syntax, no
//! `..`) and written only to the user's config file and key store, whose
//! locations the supervisor finds itself. It exits when the parent's end
//! of the pipe closes, stopping the helpers that still run.
//!
//! The helper requests need a project at the top of a git repository; the
//! others work in any folder.
//!
//! Helpers are started through a [`Launcher`]. On Linux the helper locks
//! itself in with Landlock at startup like any agent-mode chook, so the
//! launcher has nothing to add. Windows (AppContainer plus a job object)
//! and macOS (Seatbelt) can only confine a process from outside, at
//! launch; their launchers are where that goes. For now they start the
//! helper unconfined, with the path checks of the file tools only, and say
//! so.

use std::collections::{HashMap, VecDeque};
use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, ExitCode, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use chrono::Local;
use serde::{Deserialize, Serialize};

use crate::workspace::{self, Diff, Meta, State, Workspaces};

/// The hidden first argument that turns chook into the supervisor.
pub const ARG: &str = "__supervisor";
/// Set for helper processes: they offer no helpers of their own and are
/// told that they are a helper.
pub const HELPER_ENV: &str = "CHOOK_SUBAGENT";
/// Most bytes of a helper's final answer that are kept.
const SUMMARY_LIMIT: usize = 8 * 1024;
/// How often a waiting helper thread checks its process.
const POLL: Duration = Duration::from_millis(100);

/// What the parent tells the supervisor once, first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Setup {
  /// The project.
  pub root: PathBuf,
  /// Helper agents, when the project is the top of a git repository.
  #[serde(default)]
  pub helpers: Option<HelperSetup>,
  /// Programs the supervisor may start for the user (`[sandbox] exec`).
  #[serde(default)]
  pub exec: Vec<String>,
}

/// The helper part of [`Setup`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct HelperSetup {
  pub workspaces_dir: PathBuf,
  pub max_agents: usize,
  pub timeout_secs: u64,
  /// Provider selection passed to helpers: `--provider=` ...
  pub provider: Option<String>,
  /// ... or `--url=`.
  pub url: Option<String>,
  /// Model when a request names none.
  pub default_model: String,
}

/// A request from the parent. Fields it does not know make a request
/// invalid rather than being ignored.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub enum Request {
  CreateWorkspace {
    task: String,
    #[serde(default)]
    name_hint: Option<String>,
  },
  StartAgent {
    workspace: String,
    task: String,
    #[serde(default)]
    model: Option<String>,
  },
  Status {
    #[serde(default)]
    workspace: Option<String>,
  },
  Diff {
    workspace: String,
  },
  Merge {
    workspace: String,
  },
  Delete {
    workspace: String,
  },
  /// Ctrl+G: edit `text` in the user's editor, on the user's terminal.
  RunEditor {
    text: String,
  },
  /// `/login` in a locked session: keep the key and settings.
  SaveLogin {
    provider: String,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    model: Option<String>,
    key: String,
    #[serde(default)]
    make_default: bool,
  },
  /// `p` at an approval prompt: a permanent rule in the user config.
  AddRule {
    class: String,
    #[serde(default)]
    glob: Option<String>,
    policy: String,
  },
  Shutdown,
}

impl Request {
  /// True for the requests that need helper agents.
  fn needs_helpers(&self) -> bool {
    matches!(
      self,
      Request::CreateWorkspace { .. }
        | Request::StartAgent { .. }
        | Request::Status { .. }
        | Request::Diff { .. }
        | Request::Merge { .. }
        | Request::Delete { .. }
    )
  }
}

/// How helpers are confined on this system.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Confinement {
  /// Each helper locks itself in with Landlock when it starts.
  Landlock,
  /// Path checks only.
  None,
}

/// A workspace as reported to the parent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Info {
  #[serde(flatten)]
  pub meta: Meta,
  /// Seconds the helper ran (so far).
  pub elapsed_secs: Option<i64>,
  /// Folder of the clone.
  pub path: PathBuf,
  /// The helper's stderr log.
  pub log: PathBuf,
}

/// A workspace's changes, plus what would stop a merge.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiffInfo {
  pub workspace: String,
  #[serde(flatten)]
  pub diff: Diff,
  /// The root's current branch, which a merge would go into.
  pub into: Option<String>,
  /// Uncommitted files in the root that the merge would touch.
  pub blocking: Vec<String>,
  pub task: String,
  pub model: Option<String>,
}

/// The answer to a request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Reply {
  Ready {
    confinement: Confinement,
    /// git's version, when helpers are set up.
    #[serde(default)]
    git: Option<String>,
  },
  Created {
    workspace: String,
    branch: String,
    base_commit: String,
    base_branch: Option<String>,
  },
  Started {
    workspace: String,
    model: String,
    /// Waits for a free slot.
    queued: bool,
  },
  Status {
    workspaces: Vec<Info>,
  },
  Diff(DiffInfo),
  Merged {
    workspace: String,
    commit: String,
    branch: Option<String>,
    files: usize,
  },
  Deleted {
    workspace: String,
  },
  /// The editor ended: the new text, or why the input stays as it was.
  Edited {
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    note: Option<String>,
  },
  LoginSaved {
    /// What was done, one line each.
    messages: Vec<String>,
  },
  RuleAdded {
    /// As written, e.g. `allow = ["edit:src/main.rs"]`.
    rule: String,
    file: PathBuf,
    /// The rule was there already.
    already: bool,
  },
  Bye,
  Error {
    message: String,
  },
}

// Launching helpers.

/// Everything needed to start one helper.
#[derive(Debug, Clone)]
pub struct LaunchSpec {
  pub exe: PathBuf,
  pub args: Vec<OsString>,
  pub env: Vec<(OsString, OsString)>,
  /// The clone the helper works in (its `--root`).
  pub root: PathBuf,
  /// The helper's data folder.
  pub data_dir: PathBuf,
  /// Where its stderr goes.
  pub log: PathBuf,
}

/// Starts helper processes, confined as well as the system allows. The
/// one place where launch-time confinement (Windows AppContainer, macOS
/// Seatbelt) belongs.
pub trait Launcher: Send + Sync {
  fn confinement(&self) -> Confinement;

  /// Starts the helper with piped stdin and stdout and stderr in the log.
  fn launch(&self, spec: &LaunchSpec) -> std::io::Result<Child>;
}

/// The command shared by all launchers.
fn base_command(spec: &LaunchSpec) -> std::io::Result<Command> {
  let log = std::fs::OpenOptions::new()
    .create(true)
    .append(true)
    .open(&spec.log)?;
  let mut cmd = Command::new(&spec.exe);
  cmd
    .args(&spec.args)
    .env(crate::config::DATA_DIR_ENV, &spec.data_dir)
    .current_dir(&spec.root)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::from(log));
  for (k, v) in &spec.env {
    cmd.env(k, v);
  }
  Ok(cmd)
}

/// Linux: the helper applies Landlock to itself before it starts any
/// thread, exactly like chook itself does, confined to its clone and its
/// data folder.
#[cfg(target_os = "linux")]
struct SelfLandlock;

#[cfg(target_os = "linux")]
impl Launcher for SelfLandlock {
  fn confinement(&self) -> Confinement {
    Confinement::Landlock
  }

  fn launch(&self, spec: &LaunchSpec) -> std::io::Result<Child> {
    base_command(spec)?.spawn()
  }
}

/// Windows and macOS: no kernel confinement yet.
///
/// TODO(windows): create the helper in an AppContainer whose only file
/// grants are `spec.root` and `spec.data_dir`, inside a job object that
/// kills it with the supervisor (CreateProcessW with
/// PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES). TODO(macos): run it under
/// a Seatbelt profile allowing the same two folders.
#[cfg(not(target_os = "linux"))]
struct Unconfined;

#[cfg(not(target_os = "linux"))]
impl Launcher for Unconfined {
  fn confinement(&self) -> Confinement {
    Confinement::None
  }

  fn launch(&self, spec: &LaunchSpec) -> std::io::Result<Child> {
    base_command(spec)?.spawn()
  }
}

pub fn platform_launcher() -> Box<dyn Launcher> {
  #[cfg(target_os = "linux")]
  return Box::new(SelfLandlock);
  #[cfg(not(target_os = "linux"))]
  return Box::new(Unconfined);
}

// The supervisor process.

struct Run {
  /// Set by `shutdown` or `delete`: the helper thread kills the process.
  stop: bool,
}

struct Sched {
  runs: HashMap<String, Run>,
  queue: VecDeque<String>,
  running: usize,
  shutting_down: bool,
}

struct Supervisor {
  setup: Setup,
  /// The workspaces, when helpers are set up.
  ws_opt: Option<Workspaces>,
  launcher: Box<dyn Launcher>,
  exe: PathBuf,
  sched: Mutex<Sched>,
  wake: Condvar,
  /// Serialises metadata writes of the helper threads and the main loop.
  meta_lock: Mutex<()>,
  threads: Mutex<Vec<std::thread::JoinHandle<()>>>,
}

/// `chook __supervisor`: serves requests on stdin until it closes.
pub fn main() -> ExitCode {
  let stdin = std::io::stdin();
  let mut input = stdin.lock();
  let mut out = std::io::stdout().lock();
  let mut line = String::new();
  if input.read_line(&mut line).unwrap_or(0) == 0 {
    return ExitCode::FAILURE;
  }
  let sup = match serde_json::from_str::<Setup>(&line)
    .context("bad setup line")
    .and_then(Supervisor::new)
  {
    Ok(sup) => Arc::new(sup),
    Err(e) => {
      let _ = send(&mut out, &error(e));
      return ExitCode::FAILURE;
    }
  };
  let git = match sup.ws_opt.is_some().then(workspace::git_version) {
    None => None,
    Some(Ok(git)) => Some(git),
    Some(Err(e)) => {
      let _ = send(&mut out, &error(e));
      return ExitCode::FAILURE;
    }
  };
  let ready = Reply::Ready {
    confinement: sup.launcher.confinement(),
    git,
  };
  if send(&mut out, &ready).is_err() {
    return ExitCode::FAILURE;
  }
  if sup.ws_opt.is_some() {
    sup.mark_leftovers();
  }
  loop {
    line.clear();
    match input.read_line(&mut line) {
      Ok(0) | Err(_) => break,
      Ok(_) => {}
    }
    if line.trim().is_empty() {
      continue;
    }
    let reply = match serde_json::from_str::<Request>(&line) {
      Ok(Request::Shutdown) => {
        sup.shutdown();
        let _ = send(&mut out, &Reply::Bye);
        return ExitCode::SUCCESS;
      }
      Ok(request) => sup.handle(request),
      Err(e) => error(anyhow!("unknown request: {e}")),
    };
    if send(&mut out, &reply).is_err() {
      break;
    }
  }
  sup.shutdown();
  ExitCode::SUCCESS
}

fn send(out: &mut impl Write, reply: &Reply) -> std::io::Result<()> {
  let text = serde_json::to_string(reply).map_err(std::io::Error::other)?;
  writeln!(out, "{text}")?;
  out.flush()
}

fn error(e: anyhow::Error) -> Reply {
  Reply::Error {
    message: format!("{e:#}"),
  }
}

impl Supervisor {
  fn new(setup: Setup) -> Result<Supervisor> {
    for program in &setup.exec {
      if !crate::config::EXEC_PROGRAMS.contains(&program.as_str()) {
        bail!("chook cannot start `{program}`");
      }
    }
    let ws = match &setup.helpers {
      None => {
        if !setup.root.is_dir() {
          bail!("{} is not a folder", setup.root.display());
        }
        None
      }
      Some(h) => {
        if h.max_agents == 0 {
          bail!("max_agents must be at least 1");
        }
        if let Some(p) = &h.provider
          && (p.starts_with('-') || p.contains('\n'))
        {
          bail!("bad provider name");
        }
        if let Some(u) = &h.url
          && !(u.starts_with("http://") || u.starts_with("https://"))
        {
          bail!("bad url");
        }
        workspace::validate_model(&h.default_model)?;
        workspace::is_repo_top(&setup.root)?;
        Some(Workspaces::open(&setup.root, &h.workspaces_dir)?)
      }
    };
    let exe = std::env::current_exe().context("cannot find chook itself")?;
    Ok(Supervisor {
      setup,
      ws_opt: ws,
      launcher: platform_launcher(),
      exe,
      sched: Mutex::new(Sched {
        runs: HashMap::new(),
        queue: VecDeque::new(),
        running: 0,
        shutting_down: false,
      }),
      wake: Condvar::new(),
      meta_lock: Mutex::new(()),
      threads: Mutex::new(Vec::new()),
    })
  }

  /// The workspaces; only called once [`Request::needs_helpers`] passed.
  fn ws(&self) -> &Workspaces {
    self.ws_opt.as_ref().expect("helpers are set up")
  }

  fn hs(&self) -> &HelperSetup {
    self.setup.helpers.as_ref().expect("helpers are set up")
  }

  /// Workspaces left queued or running by an earlier session that ended
  /// abruptly are interrupted: no helper works in them any more.
  fn mark_leftovers(&self) {
    let _guard = self.meta_lock.lock().unwrap();
    for mut meta in self.ws().list() {
      if meta.state.active() {
        meta.state = State::Interrupted;
        meta.error = Some("chook stopped before the helper finished".into());
        let _ = self.ws().save(&meta);
      }
    }
  }

  fn handle(self: &Arc<Self>, request: Request) -> Reply {
    if request.needs_helpers() && self.ws_opt.is_none() {
      return error(anyhow!(
        "helper agents are not available in this session (the project is \
         not the top of a git repository)"
      ));
    }
    let result = match request {
      Request::CreateWorkspace { task, name_hint } => {
        self.create(&task, name_hint.as_deref())
      }
      Request::StartAgent {
        workspace,
        task,
        model,
      } => self.start(&workspace, &task, model),
      Request::Status { workspace } => self.status(workspace.as_deref()),
      Request::Diff { workspace } => self.diff(&workspace),
      Request::Merge { workspace } => self.merge(&workspace),
      Request::Delete { workspace } => self.delete(&workspace),
      Request::RunEditor { text } => self.run_editor(&text),
      Request::SaveLogin {
        provider,
        url,
        model,
        key,
        make_default,
      } => save_login(&crate::login::SaveLogin {
        provider,
        url,
        model,
        key,
        make_default,
      }),
      Request::AddRule {
        class,
        glob,
        policy,
      } => add_rule(&class, glob.as_deref(), &policy),
      Request::Shutdown => Ok(Reply::Bye),
    };
    result.unwrap_or_else(error)
  }

  /// Ctrl+G under the lock: the user's editor on the user's terminal.
  fn run_editor(&self, text: &str) -> Result<Reply> {
    if !self.setup.exec.iter().any(|p| p == "editor") {
      bail!("starting the editor is switched off ([sandbox] exec)");
    }
    if text.len() > EDIT_LIMIT {
      bail!("the text is too long for the editor");
    }
    let editor = crate::editor::editor();
    match edit_on_terminal(&editor, text)? {
      crate::editor::Edited::Text(text) => Ok(Reply::Edited {
        text: Some(text),
        note: None,
      }),
      crate::editor::Edited::Kept(note) => Ok(Reply::Edited {
        text: None,
        note: Some(note),
      }),
    }
  }

  fn create(&self, task: &str, hint: Option<&str>) -> Result<Reply> {
    if task.trim().is_empty() {
      bail!("the task is empty");
    }
    let meta = self.ws().create(task, hint)?;
    Ok(Reply::Created {
      workspace: meta.name,
      branch: meta.branch,
      base_commit: meta.base_commit,
      base_branch: meta.base_branch,
    })
  }

  fn start(
    self: &Arc<Self>,
    name: &str,
    task: &str,
    model: Option<String>,
  ) -> Result<Reply> {
    if task.trim().is_empty() {
      bail!("the task is empty");
    }
    let model = model
      .filter(|m| !m.trim().is_empty())
      .unwrap_or_else(|| self.hs().default_model.clone());
    workspace::validate_model(&model)?;
    let queued = {
      let _guard = self.meta_lock.lock().unwrap();
      let mut meta = self.ws().load(name)?;
      if meta.state != State::Created {
        bail!(
          "`{name}` already had a helper ({}); create a new workspace",
          meta.state.name()
        );
      }
      let mut sched = self.sched.lock().unwrap();
      if sched.shutting_down {
        bail!("chook is shutting down");
      }
      let queued =
        sched.running >= self.hs().max_agents || !sched.queue.is_empty();
      sched.queue.push_back(name.to_string());
      sched.runs.insert(name.to_string(), Run { stop: false });
      meta.task = task.to_string();
      meta.model = Some(model.clone());
      meta.state = State::Queued;
      self.ws().save(&meta)?;
      queued
    };
    let sup = Arc::clone(self);
    let name_owned = name.to_string();
    let handle = std::thread::spawn(move || sup.run_helper(&name_owned));
    self.threads.lock().unwrap().push(handle);
    Ok(Reply::Started {
      workspace: name.to_string(),
      model,
      queued,
    })
  }

  fn info(&self, meta: Meta) -> Info {
    let base = self.ws().dir.join(&meta.name);
    Info {
      elapsed_secs: meta.elapsed_secs(),
      path: base.join(&meta.repo),
      log: base.join(workspace::DATA_DIR).join(workspace::LOG_FILE),
      meta,
    }
  }

  fn status(&self, name: Option<&str>) -> Result<Reply> {
    let _guard = self.meta_lock.lock().unwrap();
    let metas = match name {
      Some(name) => vec![self.ws().load(name)?],
      None => self.ws().list(),
    };
    Ok(Reply::Status {
      workspaces: metas.into_iter().map(|m| self.info(m)).collect(),
    })
  }

  fn finished_meta(&self, name: &str, what: &str) -> Result<Meta> {
    let meta = {
      let _guard = self.meta_lock.lock().unwrap();
      self.ws().load(name)?
    };
    if meta.state.active() {
      bail!(
        "the helper in `{name}` is still {}; wait for it before {what}",
        meta.state.name()
      );
    }
    Ok(meta)
  }

  fn diff(&self, name: &str) -> Result<Reply> {
    let meta = self.finished_meta(name, "looking at its changes")?;
    let diff = self.ws().diff(&meta)?;
    let blocking = self.ws().blocking_files(&diff.files)?;
    Ok(Reply::Diff(DiffInfo {
      workspace: meta.name.clone(),
      diff,
      into: self.ws().root_branch(),
      blocking,
      task: meta.task,
      model: meta.model,
    }))
  }

  fn merge(&self, name: &str) -> Result<Reply> {
    let meta = self.finished_meta(name, "merging")?;
    if meta.state == State::Merged {
      bail!("`{name}` was merged already");
    }
    let merged = self.ws().merge(&meta)?;
    {
      let _guard = self.meta_lock.lock().unwrap();
      if let Ok(mut meta) = self.ws().load(name) {
        meta.state = State::Merged;
        let _ = self.ws().save(&meta);
      }
    }
    Ok(Reply::Merged {
      workspace: meta.name,
      commit: merged.commit,
      branch: merged.branch,
      files: merged.files,
    })
  }

  fn delete(&self, name: &str) -> Result<Reply> {
    let meta = {
      let _guard = self.meta_lock.lock().unwrap();
      self.ws().load(name)?
    };
    if meta.state.active() {
      bail!(
        "the helper in `{name}` is still {}; it cannot be deleted now",
        meta.state.name()
      );
    }
    self.ws().delete(name)?;
    Ok(Reply::Deleted {
      workspace: name.to_string(),
    })
  }

  /// Stops every helper and waits briefly for their threads, which record
  /// the interruption.
  fn shutdown(&self) {
    {
      let mut sched = self.sched.lock().unwrap();
      sched.shutting_down = true;
      for run in sched.runs.values_mut() {
        run.stop = true;
      }
    }
    self.wake.notify_all();
    let threads = std::mem::take(&mut *self.threads.lock().unwrap());
    let deadline = Instant::now() + Duration::from_secs(10);
    for t in threads {
      while !t.is_finished() && Instant::now() < deadline {
        std::thread::sleep(POLL);
      }
      if t.is_finished() {
        let _ = t.join();
      }
    }
  }

  fn update(&self, name: &str, change: impl FnOnce(&mut Meta)) {
    let _guard = self.meta_lock.lock().unwrap();
    if let Ok(mut meta) = self.ws().load(name) {
      change(&mut meta);
      let _ = self.ws().save(&meta);
    }
  }

  fn stopped(&self, name: &str) -> bool {
    let sched = self.sched.lock().unwrap();
    sched.shutting_down || sched.runs.get(name).is_none_or(|r| r.stop)
  }

  /// A helper's whole life: wait for a slot, run, commit, record.
  fn run_helper(&self, name: &str) {
    // Wait for a free slot, in order.
    {
      let mut sched = self.sched.lock().unwrap();
      loop {
        if sched.shutting_down {
          sched.queue.retain(|n| n != name);
          drop(sched);
          self.update(name, |m| {
            m.state = State::Interrupted;
            m.error = Some("chook stopped before the helper started".into());
          });
          return;
        }
        if sched.queue.front().map(String::as_str) == Some(name)
          && sched.running < self.hs().max_agents
        {
          sched.queue.pop_front();
          sched.running += 1;
          break;
        }
        sched = self.wake.wait(sched).unwrap();
      }
    }
    // The next in line may also fit.
    self.wake.notify_all();
    let outcome = self.execute(name);
    {
      let mut sched = self.sched.lock().unwrap();
      sched.running -= 1;
      sched.runs.remove(name);
    }
    self.wake.notify_all();
    self.finish(name, outcome);
  }

  fn spec(&self, meta: &Meta) -> Result<LaunchSpec> {
    let root = self.ws().repo_path(meta)?;
    let data_dir = self.ws().data_path(&meta.name)?;
    std::fs::create_dir_all(&data_dir)?;
    let model = meta.model.clone().unwrap_or_default();
    workspace::validate_model(&model)?;
    let mut args: Vec<OsString> = Vec::new();
    if let Some(url) = &self.hs().url {
      args.push(format!("--url={url}").into());
    } else if let Some(provider) = &self.hs().provider {
      args.push(format!("--provider={provider}").into());
    }
    args.push(format!("--model={model}").into());
    let mut root_arg = OsString::from("--root=");
    root_arg.push(&root);
    args.push(root_arg);
    args.push("--yes".into());
    args.push("--quiet".into());
    let env = vec![
      (HELPER_ENV.into(), "1".into()),
      ("CHOOK_ANIMATIONS".into(), "off".into()),
      ("NO_COLOR".into(), "1".into()),
    ];
    Ok(LaunchSpec {
      exe: self.exe.clone(),
      args,
      env,
      log: data_dir.join(workspace::LOG_FILE),
      root,
      data_dir,
    })
  }

  /// Runs the helper process to its end.
  fn execute(&self, name: &str) -> Outcome {
    let meta = {
      let _guard = self.meta_lock.lock().unwrap();
      match self.ws().load(name) {
        Ok(meta) => meta,
        Err(e) => return Outcome::failed(format!("{e:#}")),
      }
    };
    let spec = match self.spec(&meta) {
      Ok(spec) => spec,
      Err(e) => return Outcome::failed(format!("{e:#}")),
    };
    let mut child = match self.launcher.launch(&spec) {
      Ok(child) => child,
      Err(e) => return Outcome::failed(format!("cannot start chook: {e}")),
    };
    self.update(name, |m| {
      m.state = State::Running;
      m.started = Some(Local::now());
    });
    // The task goes in on stdin, never on the command line.
    if let Some(mut stdin) = child.stdin.take() {
      let task = meta.task.clone();
      std::thread::spawn(move || {
        let _ = stdin.write_all(task.as_bytes());
      });
    }
    let reader = child.stdout.take().map(|mut stdout| {
      std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        text
      })
    });
    let deadline =
      Instant::now() + Duration::from_secs(self.hs().timeout_secs.max(1));
    let status = loop {
      match child.try_wait() {
        Ok(Some(status)) => break Some(status),
        Ok(None) => {}
        Err(_) => break None,
      }
      if self.stopped(name) {
        let _ = child.kill();
        let _ = child.wait();
        return Outcome {
          state: State::Interrupted,
          summary: None,
          error: Some("stopped when chook ended".into()),
        };
      }
      if Instant::now() >= deadline {
        let _ = child.kill();
        let _ = child.wait();
        let mins = self.hs().timeout_secs.div_ceil(60);
        return Outcome {
          state: State::Timeout,
          summary: None,
          error: Some(format!("stopped after {mins} min (subagent_timeout)")),
        };
      }
      std::thread::sleep(POLL);
    };
    let answer = reader
      .and_then(|r| r.join().ok())
      .unwrap_or_default()
      .trim()
      .to_string();
    let summary = (!answer.is_empty()).then(|| clip(&answer, SUMMARY_LIMIT));
    match status {
      Some(s) if s.success() => Outcome {
        state: State::Done,
        summary,
        error: None,
      },
      other => Outcome {
        state: State::Failed,
        summary,
        error: Some(format!(
          "{}{}",
          match other {
            Some(s) => format!("chook exited with {s}"),
            None => "lost track of the helper process".into(),
          },
          last_error(&spec.log)
            .map(|e| format!(": {e}"))
            .unwrap_or_default()
        )),
      },
    }
  }

  /// Commits what the helper changed and records the outcome.
  fn finish(&self, name: &str, outcome: Outcome) {
    let meta = {
      let _guard = self.meta_lock.lock().unwrap();
      self.ws().load(name).ok()
    };
    let Some(meta) = meta else { return };
    let model = meta.model.clone().unwrap_or_default();
    let mut message = format!(
      "{} (chook subagent, {model})",
      workspace::task_summary(&meta.task)
    );
    if outcome.state != State::Done {
      message
        .push_str(&format!("\n\nThe helper ended: {}.", outcome.state.name()));
    }
    let commit_error = self.ws().commit_changes(&meta, &message).err();
    let files = self.ws().changed_files(&meta).ok().map(|f| f.len());
    let lock = lock_line(&self.ws().data_path(name).unwrap_or_default());
    self.update(name, |m| {
      m.state = outcome.state;
      m.finished = Some(Local::now());
      m.summary = outcome.summary;
      m.error = match (outcome.error, commit_error) {
        (Some(e), _) => Some(e),
        (None, Some(c)) => {
          Some(format!("committing its changes failed: {c:#}"))
        }
        (None, None) => None,
      };
      if m.error.is_some() && m.state == State::Done {
        m.state = State::Failed;
      }
      m.files_changed = files;
      m.lock = lock;
    });
  }
}

struct Outcome {
  state: State,
  summary: Option<String>,
  error: Option<String>,
}

impl Outcome {
  fn failed(error: String) -> Outcome {
    Outcome {
      state: State::Failed,
      summary: None,
      error: Some(error),
    }
  }
}

fn clip(text: &str, max: usize) -> String {
  if text.len() <= max {
    return text.to_string();
  }
  let mut end = max;
  while !text.is_char_boundary(end) {
    end -= 1;
  }
  format!("{}\n[… cut after {max} bytes]", &text[..end])
}

/// The last `error:` line of a helper's log.
fn last_error(log: &Path) -> Option<String> {
  let text = std::fs::read_to_string(log).ok()?;
  text
    .lines()
    .rev()
    .find_map(|l| l.strip_prefix("error: "))
    .map(|e| clip(e.trim(), 300))
}

/// Most bytes of text that go to the editor.
const EDIT_LIMIT: usize = 4 * 1024 * 1024;

/// Runs the editor with the terminal as its stdin, stdout and stderr, in
/// the parent's process group, which is the one in the foreground: the
/// supervisor's own group is in the background, where reading the
/// terminal or switching it to raw mode would stop the editor.
#[cfg(unix)]
fn edit_on_terminal(editor: &str, text: &str) -> Result<crate::editor::Edited> {
  use std::os::unix::process::CommandExt;
  let tty = std::fs::OpenOptions::new()
    .read(true)
    .write(true)
    .open("/dev/tty")
    .context("there is no terminal for the editor")?;
  // SAFETY: getppid and getpgid only read process information.
  let group = unsafe { libc::getpgid(libc::getppid()) };
  crate::editor::edit_with(editor, text, |cmd| {
    cmd
      .stdin(Stdio::from(tty.try_clone()?))
      .stdout(Stdio::from(tty.try_clone()?))
      .stderr(Stdio::from(tty.try_clone()?));
    if group > 0 {
      cmd.process_group(group);
    }
    Ok(())
  })
}

#[cfg(not(unix))]
fn edit_on_terminal(editor: &str, text: &str) -> Result<crate::editor::Edited> {
  crate::editor::edit(editor, text)
}

/// Keeps a login: the key in the key store, the settings in the user
/// config. Everything is checked first.
fn save_login(req: &crate::login::SaveLogin) -> Result<Reply> {
  crate::keystore::check_name(&req.provider)
    .map_err(|why| anyhow!("bad provider name: {why}"))?;
  if let Some(url) = &req.url {
    crate::login::check_url(url).map_err(|why| anyhow!("bad url: {why}"))?;
    if url.chars().any(|c| c.is_whitespace() || c.is_control()) {
      bail!("bad url");
    }
  }
  if let Some(model) = &req.model {
    workspace::validate_model(model)?;
  }
  if req.key.trim().is_empty()
    || req.key.len() > 8192
    || req.key.chars().any(char::is_control)
  {
    bail!("bad key");
  }
  let file = crate::config::load_file_config()?;
  let store = crate::keystore::Store::from_config(&file);
  let path = crate::config::config_path();
  let messages =
    crate::login::save_login_now(&store, path.as_deref(), &file, req)?;
  Ok(Reply::LoginSaved { messages })
}

/// Appends a permanent rule to the user config, after checking it.
fn add_rule(class: &str, glob: Option<&str>, policy: &str) -> Result<Reply> {
  use crate::permissions::{Policy, Source, parse_rule};
  let policy = Policy::parse(policy)
    .ok_or_else(|| anyhow!("unknown policy `{policy}`"))?;
  let text = match glob {
    Some(g) => format!("{class}:{g}"),
    None => class.to_string(),
  };
  if let Some(g) = glob
    && g.split(['/', '\\']).any(|c| c == "..")
  {
    bail!("`..` is not allowed in a rule");
  }
  let rule =
    parse_rule(&text, policy, Source::Session, dirs::home_dir().as_deref())
      .map_err(|e| anyhow!("{e}"))?;
  let path =
    crate::config::config_path().context("this system has no config folder")?;
  let already = !crate::config::add_rule_at(&path, &rule)?;
  Ok(Reply::RuleAdded {
    rule: rule.as_toml(),
    file: path,
    already,
  })
}

/// How the helper says it was confined, from its startup line
/// (`agent mode · root ... · Landlock fully enforced (ABI 7)`).
fn lock_line(data_dir: &Path) -> Option<String> {
  let text =
    std::fs::read_to_string(data_dir.join(workspace::LOG_FILE)).ok()?;
  let line = text.lines().find(|l| l.starts_with("agent mode"))?;
  line
    .split(" · ")
    .find(|p| p.starts_with("Landlock"))
    .map(str::to_string)
}

// The parent's side.

/// The parent's connection to its supervisor. Requests are answered in
/// order, one at a time.
pub struct Client {
  child: Child,
  stdin: Option<ChildStdin>,
  stdout: BufReader<ChildStdout>,
}

impl Client {
  /// Starts `chook __supervisor` and hands it `setup`. Must run before the
  /// Landlock lock (which forbids starting programs). The supervisor gets
  /// its own process group, so Ctrl+C in the terminal stops the answer but
  /// not the helpers.
  pub fn spawn(setup: &Setup) -> Result<(Client, Reply)> {
    let exe = std::env::current_exe().context("cannot find chook itself")?;
    let mut cmd = Command::new(exe);
    cmd
      .arg(ARG)
      .stdin(Stdio::piped())
      .stdout(Stdio::piped())
      .stderr(Stdio::null());
    #[cfg(unix)]
    {
      use std::os::unix::process::CommandExt;
      cmd.process_group(0);
    }
    #[cfg(windows)]
    {
      use std::os::windows::process::CommandExt;
      // CREATE_NEW_PROCESS_GROUP: Ctrl+C is not passed on.
      cmd.creation_flags(0x0000_0200);
    }
    let mut child =
      cmd.spawn().context("cannot start the helper supervisor")?;
    let stdin = child.stdin.take().expect("piped");
    let stdout = BufReader::new(child.stdout.take().expect("piped"));
    let mut client = Client {
      child,
      stdin: Some(stdin),
      stdout,
    };
    let line = serde_json::to_string(setup)?;
    let ready = client.exchange(&line)?;
    Ok((client, ready))
  }

  fn exchange(&mut self, line: &str) -> Result<Reply> {
    let stdin = self
      .stdin
      .as_mut()
      .ok_or_else(|| anyhow!("the helper supervisor has stopped"))?;
    writeln!(stdin, "{line}")
      .and_then(|_| stdin.flush())
      .map_err(|_| anyhow!("the helper supervisor has stopped"))?;
    let mut answer = String::new();
    if self.stdout.read_line(&mut answer).unwrap_or(0) == 0 {
      bail!("the helper supervisor has stopped");
    }
    serde_json::from_str(&answer).context("bad answer from the supervisor")
  }

  /// Sends a request; an error reply becomes `Err`.
  pub fn call(&mut self, request: &Request) -> Result<Reply> {
    let line = serde_json::to_string(request)?;
    match self.exchange(&line)? {
      Reply::Error { message } => Err(anyhow!(message)),
      reply => Ok(reply),
    }
  }

  /// Ctrl+G: the edited text, or why the input stays as it was.
  pub fn run_editor(&mut self, text: &str) -> Result<Result<String, String>> {
    match self.call(&Request::RunEditor {
      text: text.to_string(),
    })? {
      Reply::Edited {
        text: Some(text), ..
      } => Ok(Ok(text)),
      Reply::Edited { note, .. } => Ok(Err(
        note.unwrap_or_else(|| "your input is unchanged".into()),
      )),
      _ => bail!("unexpected answer from the supervisor"),
    }
  }

  /// Keeps a login; the lines say what was done.
  pub fn save_login(
    &mut self,
    req: &crate::login::SaveLogin,
  ) -> Result<Vec<String>> {
    match self.call(&Request::SaveLogin {
      provider: req.provider.clone(),
      url: req.url.clone(),
      model: req.model.clone(),
      key: req.key.clone(),
      make_default: req.make_default,
    })? {
      Reply::LoginSaved { messages } => Ok(messages),
      _ => bail!("unexpected answer from the supervisor"),
    }
  }

  /// Appends a rule to the user config: (the rule as written, the file,
  /// whether it was there already).
  pub fn add_rule(
    &mut self,
    rule: &crate::permissions::Rule,
  ) -> Result<(String, PathBuf, bool)> {
    match self.call(&Request::AddRule {
      class: rule.class.name().to_string(),
      glob: rule.glob.clone(),
      policy: rule.policy.name().to_string(),
    })? {
      Reply::RuleAdded {
        rule,
        file,
        already,
      } => Ok((rule, file, already)),
      _ => bail!("unexpected answer from the supervisor"),
    }
  }

  /// Asks the supervisor to stop its helpers and exit, and waits a little
  /// for it.
  pub fn shutdown(&mut self) {
    if self.stdin.is_some() {
      let _ =
        self.exchange(&serde_json::to_string(&Request::Shutdown).unwrap());
    }
    self.stdin = None;
    let deadline = Instant::now() + Duration::from_secs(12);
    while Instant::now() < deadline {
      if !matches!(self.child.try_wait(), Ok(None)) {
        return;
      }
      std::thread::sleep(POLL);
    }
  }
}

impl Drop for Client {
  fn drop(&mut self) {
    self.shutdown();
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn requests_round_trip_as_json_lines() {
    let requests = [
      Request::CreateWorkspace {
        task: "fix it".into(),
        name_hint: Some("fix".into()),
      },
      Request::StartAgent {
        workspace: "p-fix".into(),
        task: "fix it".into(),
        model: None,
      },
      Request::Status { workspace: None },
      Request::Diff {
        workspace: "p-fix".into(),
      },
      Request::Merge {
        workspace: "p-fix".into(),
      },
      Request::Delete {
        workspace: "p-fix".into(),
      },
      Request::RunEditor {
        text: "draft\nmore".into(),
      },
      Request::SaveLogin {
        provider: "gw".into(),
        url: Some("https://gw.example/v1".into()),
        model: None,
        key: "sk-x".into(),
        make_default: true,
      },
      Request::AddRule {
        class: "edit".into(),
        glob: Some("src/main.rs".into()),
        policy: "allow".into(),
      },
      Request::Shutdown,
    ];
    for r in requests {
      let line = serde_json::to_string(&r).unwrap();
      assert!(!line.contains('\n'));
      assert_eq!(serde_json::from_str::<Request>(&line).unwrap(), r);
    }
    let line = r#"{"op":"status"}"#;
    assert_eq!(
      serde_json::from_str::<Request>(line).unwrap(),
      Request::Status { workspace: None }
    );
  }

  #[test]
  fn anything_else_is_not_a_request() {
    for line in [
      r#"{"op":"run","command":"rm -rf /"}"#,
      r#"{"op":"shell"}"#,
      r#"{"task":"x"}"#,
      "not json",
    ] {
      assert!(serde_json::from_str::<Request>(line).is_err(), "{line}");
    }
  }

  #[test]
  fn lock_line_is_read_from_the_helper_log() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
      dir.path().join(workspace::LOG_FILE),
      "agent mode · root /x · read-write · Landlock fully enforced (ABI 7) \
       · changes applied without asking\n",
    )
    .unwrap();
    assert_eq!(
      lock_line(dir.path()).as_deref(),
      Some("Landlock fully enforced (ABI 7)")
    );
  }

  #[test]
  fn long_answers_are_clipped_on_a_char_boundary() {
    let text = "ä".repeat(10);
    let out = clip(&text, 5);
    assert!(out.starts_with("ää"));
    assert!(out.contains("cut after 5 bytes"));
  }
}
