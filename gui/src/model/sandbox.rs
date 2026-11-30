//! The sandbox popover of the status line: what holds the session and
//! its commands in (`Status::sandbox`), and the controls for this
//! session: the commands' network, the commands that get HTTPS with it
//! off, the protection of `.git` (`sandbox/set`). A change that needs
//! chook to start again comes back with `restart`, which the app handles
//! like a change of the folders.

use chook_protocol::{
  CommandNetwork, NoticeKind, SandboxChanged, SandboxStatus, method,
};
use serde_json::{Value, json};

use super::{Dialog, Model, Pending, parse};

/// The network levels, from none to all of it, as the popover lists
/// them.
pub const NETWORKS: [CommandNetwork; 4] = [
  CommandNetwork::None,
  CommandNetwork::Listed,
  CommandNetwork::Provider,
  CommandNetwork::Any,
];

/// A row the keys move through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SandboxRow {
  /// A network level for the commands.
  Net(CommandNetwork),
  /// Protect the hooks and settings of `.git`.
  Git,
  /// Add a folder (the folders popover).
  Folder,
  /// Use the network and the `.git` protection for new sessions too.
  Default,
}

/// The name of a level on the wire and in the window.
pub fn network_name(n: CommandNetwork) -> &'static str {
  match n {
    CommandNetwork::None => "none",
    CommandNetwork::Listed => "listed",
    CommandNetwork::Provider => "provider",
    CommandNetwork::Any => "any",
  }
}

pub fn parse_network(name: &str) -> Option<CommandNetwork> {
  NETWORKS.into_iter().find(|n| network_name(*n) == name)
}

/// The sandbox popover.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct SandboxView {
  /// The highlighted row (see [`Model::sandbox_rows`]).
  pub selected: usize,
  /// The command typed for the list.
  pub input: String,
  /// `sandbox/set` is on its way.
  pub busy: bool,
}

impl Model {
  /// What holds the session in, as the engine reported it last.
  pub fn sandbox(&self) -> Option<&SandboxStatus> {
    self.status.as_ref()?.sandbox.as_deref()
  }

  /// The rows of the popover, in order.
  pub fn sandbox_rows(&self) -> Vec<SandboxRow> {
    let mut rows = Vec::new();
    if self.sandbox().and_then(|s| s.commands.as_ref()).is_some() {
      rows.extend(NETWORKS.map(SandboxRow::Net));
      rows.push(SandboxRow::Git);
    }
    if !self.folders().is_empty() {
      rows.push(SandboxRow::Folder);
    }
    if self.sandbox().is_some_and(|s| s.commands.is_some()) {
      rows.push(SandboxRow::Default);
    }
    rows
  }

  /// Opens the popover with the network in use highlighted.
  pub fn open_sandbox(&mut self) {
    if !self.ready() || self.server.is_none() {
      return;
    }
    let now = self
      .sandbox()
      .and_then(|s| s.commands.as_ref())
      .map(|c| SandboxRow::Net(c.network));
    let selected = self
      .sandbox_rows()
      .iter()
      .position(|r| Some(*r) == now)
      .unwrap_or(0);
    self.dialog = Some(Dialog::Sandbox(Box::new(SandboxView {
      selected,
      ..SandboxView::default()
    })));
  }

  /// The open popover.
  pub fn sandbox_view(&self) -> Option<&SandboxView> {
    match &self.dialog {
      Some(Dialog::Sandbox(v)) => Some(v),
      _ => None,
    }
  }

  fn sandbox_view_mut(&mut self) -> Option<&mut SandboxView> {
    match &mut self.dialog {
      Some(Dialog::Sandbox(v)) => Some(v),
      _ => None,
    }
  }

  /// Moves the highlight.
  pub fn sandbox_move(&mut self, delta: i32) {
    let n = self.sandbox_rows().len() as i64;
    if let Some(v) = self.sandbox_view_mut()
      && n > 0
    {
      v.selected = (v.selected as i64 + delta as i64).rem_euclid(n) as usize;
    }
  }

  /// The highlighted row.
  pub fn sandbox_selected(&self) -> Option<SandboxRow> {
    let i = self.sandbox_view()?.selected;
    self.sandbox_rows().get(i).copied()
  }

  /// What was typed for the list.
  pub fn sandbox_typed(&mut self, text: String) {
    if let Some(v) = self.sandbox_view_mut() {
      v.input = text;
    }
  }

  /// Why `n` cannot be chosen in this session, if it cannot.
  pub fn network_blocked(&self, n: CommandNetwork) -> Option<String> {
    let c = self.sandbox()?.commands.as_ref()?;
    if !c.confined {
      return Some(
        "commands are not sandboxed here, so their network is not \
         restricted"
          .into(),
      );
    }
    match (c.network_max, &c.network_max_why) {
      (Some(max), why) if n > max => Some(format!(
        "{}, and a project's file can only tighten",
        why.as_deref().unwrap_or("the project's file limits it")
      )),
      _ => None,
    }
  }

  /// Why the `.git` protection cannot be switched, if it cannot.
  pub fn git_blocked(&self) -> Option<String> {
    let c = self.sandbox()?.commands.as_ref()?;
    c.protect_git_fixed.clone()
  }

  /// Asks the engine for a change (see the module docs).
  fn sandbox_set(&mut self, params: Value) -> bool {
    if !self.ready() || self.sandbox().is_none() {
      return false;
    }
    if let Some(v) = self.sandbox_view_mut() {
      if v.busy {
        return false;
      }
      v.busy = true;
    }
    self.request(method::SANDBOX_SET, params, Pending::Sandbox);
    true
  }

  /// The commands' network for this session.
  pub fn set_command_network(&mut self, n: CommandNetwork) -> bool {
    let now = self
      .sandbox()
      .and_then(|s| s.commands.as_ref())
      .map(|c| c.network);
    if now == Some(n) || self.network_blocked(n).is_some() {
      return false;
    }
    self.sandbox_set(json!({ "network": n }))
  }

  /// The commands that get HTTPS with the network off.
  pub fn set_network_commands(&mut self, list: Vec<String>) -> bool {
    self.sandbox_set(json!({ "network_commands": list }))
  }

  /// Adds what was typed to the list; false when nothing was typed.
  pub fn add_network_command(&mut self) -> bool {
    let typed = self
      .sandbox_view()
      .map(|v| v.input.split_whitespace().collect::<Vec<_>>().join(" "))
      .unwrap_or_default();
    if typed.is_empty() {
      return false;
    }
    let mut list = self.network_commands();
    if !list.contains(&typed) {
      list.push(typed);
    }
    if let Some(v) = self.sandbox_view_mut() {
      v.input.clear();
    }
    self.set_network_commands(list)
  }

  /// Takes command `i` off the list.
  pub fn remove_network_command(&mut self, i: usize) -> bool {
    let mut list = self.network_commands();
    if i >= list.len() {
      return false;
    }
    list.remove(i);
    self.set_network_commands(list)
  }

  /// The commands that get HTTPS with the network off.
  pub fn network_commands(&self) -> Vec<String> {
    self
      .sandbox()
      .and_then(|s| s.commands.as_ref())
      .map(|c| c.network_commands.clone())
      .unwrap_or_default()
  }

  /// Switches the protection of `.git` (chook starts again for it).
  pub fn toggle_protect_git(&mut self) -> bool {
    let Some(on) = self
      .sandbox()
      .and_then(|s| s.commands.as_ref())
      .map(|c| c.protect_git)
    else {
      return false;
    };
    if self.git_blocked().is_some() {
      return false;
    }
    self.sandbox_set(json!({ "protect_git": !on }))
  }
}

pub(super) fn answered(m: &mut Model, result: Value) {
  if let Some(v) = m.sandbox_view_mut() {
    v.busy = false;
  }
  match parse::<SandboxChanged>(result) {
    Ok(changed) => {
      for n in changed.notices {
        m.notice(n.kind, n.text);
      }
      match changed.restart {
        Some(restart) => {
          m.dialog = None;
          m.sandbox_restart = Some(restart);
        }
        None => {
          if let Some(s) = &mut m.status {
            s.sandbox = Some(Box::new(changed.sandbox));
          }
        }
      }
    }
    Err(e) => m.notice(NoticeKind::Error, format!("sandbox: {e}")),
  }
}

pub(super) fn failed(m: &mut Model, message: String) {
  if let Some(v) = m.sandbox_view_mut() {
    v.busy = false;
  }
  m.notice(NoticeKind::Warning, message);
}
