//! The sandbox popover's clicks and keys (see `model/sandbox.rs` and
//! `view/sandbox.rs`), and "Use for new sessions", which writes `[run]
//! network`, `network_commands` and `protect_git` with `chook config
//! set`, as the mode popover does for the mode.

use super::*;
use crate::model::{SandboxRow, network_name, parse_network};
use crate::view::sandbox::SANDBOX_CMD_ID;
use chook_protocol::CommandNetwork;

impl App {
  /// A click in the sandbox popover; false when `verb` is not one of it.
  pub(super) fn sandbox_click(&mut self, verb: &str, arg: &str) -> bool {
    match verb {
      "sandbox-net" => {
        if let Some(n) = parse_network(arg) {
          self.model.set_command_network(n);
        }
      }
      "sandbox-cmd-add" => {
        self.model.add_network_command();
      }
      "sandbox-cmd-remove" => {
        self.model.remove_network_command(arg_index(arg));
      }
      "sandbox-git" => {
        self.model.toggle_protect_git();
      }
      "sandbox-folder" => {
        // The folders popover, with its field and its folder dialog.
        self.model.open_folders();
        if self.popover_open() {
          self.popover_anchor = Some("status:sandbox".into());
          self.interaction.focused_id = Some(FOLDER_ID.into());
        }
      }
      "sandbox-default" => self.save_default_sandbox(),
      _ => return false,
    }
    true
  }

  /// Keys of the sandbox popover: the arrows move through its rows,
  /// Enter takes the highlighted one (or adds the command typed),
  /// everything else types into the field for the list.
  pub(super) fn sandbox_key(
    &mut self,
    ev: &InputEvent,
    clip: &mut dyn Clipboard,
  ) {
    match plain_key(ev) {
      Some(Key::Up) => self.model.sandbox_move(-1),
      Some(Key::Down) => self.model.sandbox_move(1),
      Some(Key::Enter) => {
        if !self.model.add_network_command()
          && let Some(row) = self.model.sandbox_selected()
        {
          let action = match row {
            SandboxRow::Net(n) => format!("sandbox-net:{}", network_name(n)),
            SandboxRow::Git => "sandbox-git".into(),
            SandboxRow::Folder => "sandbox-folder".into(),
            SandboxRow::Default => "sandbox-default".into(),
          };
          let (verb, arg) = action.split_once(':').unwrap_or((&action, ""));
          let (verb, arg) = (verb.to_string(), arg.to_string());
          self.sandbox_click(&verb, &arg);
        }
      }
      _ => {
        // Only while the list (and its field) is on show.
        if self.sandbox_listed()
          && let Some(o) = self.overlay.as_mut()
        {
          self.interaction.focused_id = Some(SANDBOX_CMD_ID.into());
          handle_input_event(o, &mut self.interaction, ev, clip);
          self.text_events();
        }
      }
    }
  }

  /// The commands' network is off but for the listed commands: the list
  /// is on show.
  pub fn sandbox_listed(&self) -> bool {
    self
      .model
      .sandbox()
      .and_then(|s| s.commands.as_ref())
      .is_some_and(|c| c.network == CommandNetwork::Listed)
  }

  /// The network and the `.git` protection new sessions start with, as
  /// the config report says; none before it was read.
  pub fn default_sandbox(&self) -> Option<(CommandNetwork, Vec<String>, bool)> {
    self.config.report.as_ref()?;
    let network = parse_network(&self.network_choice())?;
    let git = self.config_value("run.protect_git") != "false";
    Some((network, self.network_commands(), git))
  }

  /// The session's sandbox is what new sessions start with.
  pub fn sandbox_is_default(&self) -> Option<bool> {
    let (network, list, git) = self.default_sandbox()?;
    let c = self.model.sandbox()?.commands.as_ref()?;
    let same_list =
      network != CommandNetwork::Listed || c.network_commands == list;
    Some(c.network == network && same_list && c.protect_git == git)
  }

  /// "Use for new sessions": the session's network, its list and the
  /// `.git` protection go into the config file.
  fn save_default_sandbox(&mut self) {
    let Some(c) = self.model.sandbox().and_then(|s| s.commands.clone()) else {
      return;
    };
    let network = match c.network {
      CommandNetwork::None | CommandNetwork::Listed => "none",
      CommandNetwork::Provider => "provider",
      CommandNetwork::Any => "any",
    };
    let list = match c.network {
      CommandNetwork::None => Vec::new(),
      _ => c.network_commands.clone(),
    };
    let changes = vec![
      ("run.network".to_string(), Some(network.to_string())),
      (
        "run.network_commands".to_string(),
        Some(super::settings::list_text(&list)),
      ),
      (
        "run.protect_git".to_string(),
        Some(c.protect_git.to_string()),
      ),
    ];
    self.config_set("run.network", changes);
  }
}
