//! The session's sandbox for clients: what holds chook and its commands
//! in, in words for the user (`Status::sandbox`), and `sandbox/set`,
//! which changes the commands' network, their `network_commands` and the
//! protection of `.git` while the session runs.
//!
//! The network is decided for each command (see `run::RunTools`), so on
//! a system where the runner gives each command its own (Linux, with the
//! seccomp filter) a change holds from the next command on. Everything
//! else is fixed when the runner starts: the `.git` protection is a
//! mount namespace of the runner's, and on Windows one AppContainer has
//! the network or not. Those changes need chook to start again, which the
//! answer says with `restart` (as `folders/add` does).

use std::sync::Arc;
use std::sync::atomic::Ordering;

use anyhow::{Result, anyhow, bail};
use chook_protocol::{self as p, CommandNetwork, Event, NoticeKind};
use futures_util::FutureExt;
use futures_util::future::BoxFuture;

use super::{Engine, State};
use crate::agent::{Agent, Lock};
use crate::helpers;
use crate::run::{
  DEFAULT_NETWORK_COMMANDS, LiveNet, Network, RunTools, SessionRun,
};

/// The level of a network for the user.
pub fn level(live: &LiveNet) -> CommandNetwork {
  match live.network {
    Network::None if live.listed().is_empty() => CommandNetwork::None,
    Network::None => CommandNetwork::Listed,
    Network::Provider => CommandNetwork::Provider,
    Network::Any => CommandNetwork::Any,
  }
}

/// The most network a project's file lets the session give, as a
/// level, and why.
fn level_max(tools: &RunTools) -> Option<(CommandNetwork, String)> {
  let (network, file) = tools.settings.limits.network.as_ref()?;
  // With `none` the listed commands still get HTTPS, as with the
  // project's file alone.
  let max = match network {
    Network::None => CommandNetwork::Listed,
    Network::Provider => CommandNetwork::Provider,
    Network::Any => return None,
  };
  Some((
    max,
    format!(
      "{} sets [run] network = \"{}\"",
      file.display(),
      network.name()
    ),
  ))
}

/// Why the protection of `.git` cannot be switched here, if it cannot.
fn git_fixed(tools: &RunTools) -> Option<String> {
  let r = &tools.commands.report;
  if let Some(file) = &tools.settings.limits.protect_git {
    return Some(format!("{} sets [run] protect_git = true", file.display()));
  }
  if !r.confined {
    return Some("commands are not sandboxed here".into());
  }
  if cfg!(windows) {
    return Some("Windows cannot make .git read only for commands".into());
  }
  None
}

/// The commands' part of [`sandbox_status`].
pub fn command_sandbox(tools: &RunTools) -> p::CommandSandbox {
  let r = &tools.commands.report;
  let live = tools.live();
  let mut layers = Vec::new();
  if r.confined {
    layers.push(r.mechanism.clone());
    if cfg!(target_os = "linux")
      && !r.gaps.iter().any(|g| g.starts_with("no seccomp filter"))
    {
      layers.push("seccomp filter".to_string());
    }
    match r.tree.as_str() {
      "pid namespace" => layers.push("user namespace".to_string()),
      "job object" => layers.push("job object".to_string()),
      _ => {}
    }
  }
  let (network_max, network_max_why) = match level_max(tools) {
    Some((max, why)) => (Some(max), Some(why)),
    None => (None, None),
  };
  p::CommandSandbox {
    confined: r.confined,
    mechanism: r.mechanism.clone(),
    layers,
    network: level(&live),
    network_text: tools.network_text(),
    network_commands: live.commands.clone(),
    network_live: tools.network_live(),
    network_max,
    network_max_why,
    protect_git: tools.settings.protect_git,
    git_protected: r.confined
      && tools.settings.protect_git
      && r.git_gap().is_none(),
    protect_git_fixed: git_fixed(tools),
    timeout_secs: tools.settings.timeout.as_secs(),
    max_timeout_secs: tools.settings.max_timeout.as_secs(),
    gaps: r.gaps.clone(),
  }
}

/// What holds a session with file tools in, as it is now.
pub fn sandbox_status(agent: &Agent) -> p::SandboxStatus {
  let mut folders: Vec<p::SandboxFolder> = agent
    .folders
    .list
    .iter()
    .map(|f| p::SandboxFolder {
      path: f.path.display().to_string(),
      writable: f.writable(),
      kind: p::SandboxFolderKind::Project,
    })
    .collect();
  for (path, writable) in agent.sandbox.extra() {
    folders.push(p::SandboxFolder {
      path: path.display().to_string(),
      writable: *writable,
      kind: p::SandboxFolderKind::Extra,
    });
  }
  let (commands, commands_off) = match &agent.run {
    Ok(tools) if tools.settings.enabled => {
      for (list, writable) in
        [(&tools.settings.write, true), (&tools.settings.read, false)]
      {
        for path in list {
          folders.push(p::SandboxFolder {
            path: path.display().to_string(),
            writable,
            kind: p::SandboxFolderKind::Commands,
          });
        }
      }
      (Some(command_sandbox(tools)), None)
    }
    Ok(tools) => (
      None,
      Some(
        tools
          .settings
          .off
          .clone()
          .unwrap_or_else(|| "switched off".into()),
      ),
    ),
    Err(why) => (None, Some(why.clone())),
  };
  p::SandboxStatus {
    locked: agent.lock.active(),
    lock: agent.lock.describe(),
    network: match &agent.lock {
      Lock::Applied(r) if agent.lock.active() => Some(r.network.describe()),
      _ => None,
    },
    folders,
    commands,
    commands_off,
  }
}

/// A change `sandbox/set` asked for, checked.
struct Planned {
  /// The network from now on.
  live: LiveNet,
  /// The protection of `.git` after a restart, when it changes.
  git: Option<bool>,
  /// The change needs chook to start again.
  restart: bool,
  notices: Vec<p::NoticeLine>,
}

/// A command for `network_commands` as `run` rules write it: words
/// joined by one space.
fn tidy(glob: &str) -> String {
  glob.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn notice(kind: NoticeKind, text: impl Into<String>) -> p::NoticeLine {
  p::NoticeLine {
    kind,
    text: text.into(),
  }
}

/// What commands get, in a line for the user.
fn network_line(live: &LiveNet) -> String {
  match level(live) {
    CommandNetwork::None => "commands have no network".to_string(),
    CommandNetwork::Listed => format!(
      "commands have no network, except HTTPS for {}",
      live.listed().join(", ")
    ),
    CommandNetwork::Provider => {
      "commands have HTTPS and DNS (port 443 of any site)".to_string()
    }
    CommandNetwork::Any => {
      "commands can reach every host and port (SSH, local servers too)"
        .to_string()
    }
  }
}

/// Checks `params` against the session's commands and the project's
/// limits.
fn plan(tools: &RunTools, params: &p::SandboxSetParams) -> Result<Planned> {
  let r = &tools.commands.report;
  let before = tools.live();
  let mut live = before.clone();
  if let Some(list) = &params.network_commands {
    let mut tidied: Vec<String> = Vec::new();
    for glob in list {
      let glob = tidy(glob);
      crate::run::network_glob(&glob)
        .map_err(|e| anyhow!("network_commands: `{glob}`: {e}"))?;
      if !tidied.contains(&glob) {
        tidied.push(glob);
      }
    }
    live.commands = tidied;
  }
  match params.network {
    Some(CommandNetwork::None) => {
      live.network = Network::None;
      live.listed = false;
    }
    Some(CommandNetwork::Listed) => {
      live.network = Network::None;
      live.listed = true;
      if live.commands.is_empty() {
        live.commands = DEFAULT_NETWORK_COMMANDS
          .iter()
          .map(|s| s.to_string())
          .collect();
      }
    }
    Some(CommandNetwork::Provider) => live.network = Network::Provider,
    Some(CommandNetwork::Any) => live.network = Network::Any,
    None => {}
  }
  let mut notices = Vec::new();
  let mut restart = false;
  if live != before {
    if !r.confined {
      bail!(
        "commands are not sandboxed here ({}), so their network is not \
         restricted; chook asks before each one",
        r.mechanism
      );
    }
    if level(&live) > level(&before)
      && let Err(why) = tools.settings.network_allowed(live.network)
    {
      bail!("{why}: this session cannot give commands more network");
    }
    restart = !tools.network_live();
    if level(&live) != level(&before) || live.listed() != before.listed() {
      let kind = if live.network == Network::Any {
        NoticeKind::Warning
      } else {
        NoticeKind::Note
      };
      let when = if restart {
        "after the restart"
      } else {
        "from the next command on"
      };
      notices.push(notice(kind, format!("{} {when}", network_line(&live))));
    }
  }
  let mut git = None;
  if let Some(on) = params.protect_git
    && on != tools.settings.protect_git
  {
    tools.settings.protect_git_allowed(on).map_err(|why| {
      anyhow!("{why}: this session cannot let commands change .git")
    })?;
    if let Some(why) = git_fixed(tools) {
      bail!("the protection of .git cannot be switched here: {why}");
    }
    git = Some(on);
    restart = true;
    notices.push(if on {
      notice(
        NoticeKind::Note,
        "the hooks and settings of .git are read only for commands after \
         the restart",
      )
    } else {
      notice(
        NoticeKind::Warning,
        "after the restart commands can change the hooks and settings of \
         .git, which git runs outside the sandbox: look at .git/hooks and \
         .git/config after work you did not watch",
      )
    });
  }
  if restart {
    notices.push(notice(
      NoticeKind::Note,
      "chook starts again for this; the conversation goes on",
    ));
  }
  Ok(Planned {
    live,
    git,
    restart,
    notices,
  })
}

/// What the session changed, with `planned` on top.
fn session_with(tools: &RunTools, planned: &Planned) -> SessionRun {
  let mut s = tools.session_run();
  if planned.live != tools.live() {
    s.network = Some(planned.live.network);
    s.network_commands = Some(planned.live.listed().to_vec());
  }
  if let Some(on) = planned.git {
    s.protect_git = Some(on);
  }
  s
}

impl Engine {
  /// `sandbox/set`: a change of the network holds from the next command
  /// on, also while a turn runs, where the runner gives each command its
  /// own; the rest is planned as a restart (only while nothing runs).
  pub fn set_sandbox(
    &self,
    params: p::SandboxSetParams,
  ) -> BoxFuture<'static, Result<p::SandboxChanged>> {
    let tools = match &self.shared.commands {
      Ok(t) => Arc::clone(t),
      Err(why) => {
        let e = anyhow!("this session has no commands ({why})");
        return futures_util::future::ready(Err(e)).boxed();
      }
    };
    let planned = match plan(&tools, &params) {
      Ok(p) => p,
      Err(e) => return futures_util::future::ready(Err(e)).boxed(),
    };
    if !planned.restart {
      return futures_util::future::ready(Ok(self.apply_live(&tools, planned)))
        .boxed();
    }
    let busy = self.shared.turns.load(Ordering::SeqCst) > 0
      || self.shared.busy.load(Ordering::SeqCst);
    let helpers = self
      .shared
      .helpers
      .as_ref()
      .map(|h| h.busy())
      .unwrap_or_default();
    if busy {
      let e = anyhow!(
        "chook is working on an answer; this needs a restart, which can \
         be done when it is done (or stopped)"
      );
      return futures_util::future::ready(Err(e)).boxed();
    }
    if !helpers.is_empty() {
      let e = anyhow!(
        "helpers are working ({}); this needs a restart, which can be \
         done when they are done or cancelled",
        helpers.join(", ")
      );
      return futures_util::future::ready(Err(e)).boxed();
    }
    let run = session_with(&tools, &planned);
    let notices = planned.notices;
    let job = self.call_sync(move |st| st.sandbox_restart(run, notices));
    async move { job.await? }.boxed()
  }

  /// Changes the network of the commands from now on and reports the new
  /// status.
  fn apply_live(
    &self,
    tools: &RunTools,
    planned: Planned,
  ) -> p::SandboxChanged {
    let run = session_with(tools, &planned);
    if planned.live != tools.live() {
      tools.set_live(planned.live);
      tools.note_session(|s| *s = run);
    }
    let commands = command_sandbox(tools);
    let status = {
      let mut stored = self.shared.status.lock().expect("status");
      if let Some(sb) = &mut stored.sandbox {
        sb.commands = Some(commands);
      }
      stored.busy = self.shared.busy.load(Ordering::SeqCst);
      stored.clone()
    };
    self
      .shared
      .sink
      .emit(Event::StatusChanged(Box::new(status.clone())));
    p::SandboxChanged {
      notices: planned.notices,
      sandbox: status.sandbox.map(|s| *s).unwrap_or_default(),
      restart: None,
    }
  }
}

impl State {
  /// The restart for a change of the sandbox: the conversation saved,
  /// the folders and the mode as they are, `run` on top of the config.
  fn sandbox_restart(
    &mut self,
    run: SessionRun,
    notices: Vec<p::NoticeLine>,
  ) -> Result<p::SandboxChanged> {
    use crate::projects::Restart;
    let Some(agent) = &self.session.agent else {
      bail!("this chat has no file tools, so it has no sandbox to change");
    };
    if helpers::is_helper() {
      bail!("a helper keeps the sandbox it was started with");
    }
    let sandbox = sandbox_status(agent);
    let folders = agent.folders.clone();
    let mode = agent.mode().name().to_string();
    if !self.conv.messages.is_empty() {
      self.save();
    }
    let resume = self
      .conv
      .id
      .clone()
      .filter(|_| !self.conv.messages.is_empty());
    let (provider, model) = self.restart_provider();
    let restart = Restart {
      resume,
      folders: Some(folders),
      mode: Some(mode),
      run: Some(run),
      provider,
      model,
      notices: Vec::new(),
    };
    Ok(p::SandboxChanged {
      notices,
      sandbox,
      restart: Some(restart.to_env()),
    })
  }
}
