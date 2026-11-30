//! The full-screen terminal UI, the chat's default look on a terminal:
//! a tab bar on top (Chat, Agents, Memory, Workspaces, Tasks, Board,
//! Files), the conversation in a pane with a scrollback of chook's own
//! (mouse wheel, PgUp, search), an optional side pane, and a bar with the
//! keys of the moment at the bottom, like zellij. Mouse everywhere:
//! tabs, rows and buttons are clicked, dragging over the conversation
//! copies it.
//!
//! How it works: the launcher process, which already starts the chat as
//! its child (`chook_core::relaunch`), hosts it on a pseudo terminal
//! ([`host`]), emulates that terminal ([`vt`]) and draws the screen
//! around it ([`ui`], [`panels`], [`grid`]). The chat itself keeps
//! drawing its inline layout (`crate::tui`), into the pane; it talks to
//! the full screen over a socket ([`link`]).
//!
//! The inline layout on the terminal itself stays: with `--inline`,
//! `[tui] mode = "inline"`, without a terminal, on a tiny window, with
//! `TERM=dumb`, and where the launcher is not used. Windows has no
//! pseudo terminals for this yet and stays inline.

#[cfg(unix)]
mod grid;
#[cfg(unix)]
mod host;
#[cfg(unix)]
mod keys;
#[cfg(unix)]
pub mod link;
#[cfg(unix)]
mod panels;
#[cfg(unix)]
mod scroll;
#[cfg(all(unix, test))]
mod tests;
#[cfg(unix)]
mod ui;
#[cfg(unix)]
mod vt;

use std::path::Path;

/// Whether this start of an interactive chat gets the full screen:
/// asked for (not `--inline` or `[tui] mode = "inline"`), on Unix, with
/// a terminal for input and output that is not `dumb` and not tiny.
pub fn wanted(
  inline_flag: bool,
  config: Option<&chook_core::config::TuiConfig>,
) -> bool {
  if inline_flag {
    return false;
  }
  if config.and_then(|c| c.mode) == Some(chook_core::config::TuiMode::Inline) {
    return false;
  }
  if std::env::var("CHOOK_TUI").is_ok_and(|v| v == "inline") {
    return false;
  }
  possible()
}

#[cfg(unix)]
fn possible() -> bool {
  use std::io::IsTerminal;
  if !(std::io::stdin().is_terminal() && std::io::stdout().is_terminal()) {
    return false;
  }
  if std::env::var("TERM").is_ok_and(|t| t == "dumb" || t.is_empty()) {
    return false;
  }
  host::size_of(1).is_some_and(|(c, r)| c >= ui::MIN_COLS && r >= ui::MIN_ROWS)
}

#[cfg(not(unix))]
fn possible() -> bool {
  false
}

/// Runs the chat in the full screen (see [`wanted`]); returns its exit
/// code.
#[cfg(unix)]
pub fn run(
  data_dir: &Path,
  config: Option<&chook_core::config::TuiConfig>,
) -> anyhow::Result<i32> {
  let defaults = ui::Prefs::default();
  let prefs = ui::Prefs {
    side: config.and_then(|c| c.side).unwrap_or(defaults.side),
    hints: config.and_then(|c| c.hints).unwrap_or(defaults.hints),
    frames: config.and_then(|c| c.frames).unwrap_or(defaults.frames),
  };
  host::run(data_dir, prefs, crate::chat::stdout_colors())
}

#[cfg(not(unix))]
pub fn run(
  data_dir: &Path,
  _config: Option<&chook_core::config::TuiConfig>,
) -> anyhow::Result<i32> {
  chook_core::relaunch::run(data_dir)
}

/// The chat's side of the link: no-ops where there is none.
pub mod guest {
  /// Takes the link from the environment; first thing in `main`.
  pub fn adopt() {
    #[cfg(unix)]
    super::link::adopt();
  }

  /// True when the chat runs inside the full screen.
  pub fn hosted() -> bool {
    #[cfg(unix)]
    return super::link::hosted();
    #[cfg(not(unix))]
    return false;
  }

  /// Starts answering the full screen's questions.
  pub fn serve(engine: chook_core::engine::Engine) {
    #[cfg(unix)]
    super::link::serve(engine);
    #[cfg(not(unix))]
    let _ = engine;
  }

  /// Stops answering the full screen (the chat ends), so that the
  /// engine the link holds goes.
  pub fn stop() {
    #[cfg(unix)]
    super::link::stop();
  }

  /// What the full screen asked the box to do, if anything.
  #[cfg_attr(not(unix), allow(dead_code))]
  pub enum Command {
    Line(String),
    Type(String),
  }

  pub fn take_command() -> Option<Command> {
    #[cfg(unix)]
    return super::link::take_command().map(|c| match c {
      super::link::Command::Line(l) => Command::Line(l),
      super::link::Command::Type(t) => Command::Type(t),
    });
    #[cfg(not(unix))]
    return None;
  }

  /// The helper the full screen asked to watch, if that is its next
  /// request (see [`take_command`]).
  pub fn take_watch() -> Option<String> {
    #[cfg(unix)]
    return super::link::take_watch();
    #[cfg(not(unix))]
    return None;
  }

  /// Gives the whole terminal to the program the chat starts next (the
  /// editor, a shell), or takes it back. Blocks for a moment: call it
  /// outside the async runtime's workers (`block_in_place`).
  pub fn exclusive(on: bool) {
    #[cfg(unix)]
    super::link::exclusive(on);
    #[cfg(not(unix))]
    let _ = on;
  }

  /// Tells the full screen that a list (`/model`) is open in the chat,
  /// so that PgUp and PgDn go to it.
  pub fn picker(open: bool) {
    #[cfg(unix)]
    super::link::picker(open);
    #[cfg(not(unix))]
    let _ = open;
  }
}
