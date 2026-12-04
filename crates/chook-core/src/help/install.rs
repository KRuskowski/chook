//! What is true of this installation, for the help's answers: chook's
//! version, the system, where the settings and the data are on this
//! computer (as this system names its folders), and of a session its
//! provider and model, mode, folders and sandbox.
//!
//! Never a secret: no keys, nothing a key command prints, no provider
//! addresses (they may carry a token); the provider by its name only.
//! Paths below the home folder are written with `~`, which keeps the
//! user's name out of what goes to the provider.

use std::path::{Path, PathBuf};

use crate::config::{self, tilde};
use crate::projects::{Folder, FolderAccess};

/// What the help knows of a running session.
#[derive(Debug, Clone, Default)]
pub struct Session {
  /// The provider's name in the config file (never its address).
  pub provider: String,
  pub model: String,
  /// The permission mode (`auto-edit`); None without file tools
  /// (`--chat`, `agent = false`).
  pub mode: Option<String>,
  /// The named project, if the session opened one.
  pub project: Option<String>,
  /// The session's folders, the primary one first.
  pub folders: Vec<Folder>,
  /// The kernel sandbox, as the status line says it.
  pub sandbox: Option<String>,
}

fn os_name() -> &'static str {
  match std::env::consts::OS {
    "linux" => "Linux",
    "windows" => "Windows",
    "macos" => "macOS",
    other => other,
  }
}

fn shown(path: &Path) -> String {
  tilde(path)
}

fn exists(path: &Path) -> &'static str {
  if path.exists() {
    ""
  } else {
    " (not there yet)"
  }
}

/// `dir` and a file or folder in it, for display.
fn inside(dir: &Option<PathBuf>, name: &str) -> String {
  match dir {
    Some(d) => shown(&d.join(name)),
    None => format!("(no {name}: this system has no config folder)"),
  }
}

/// The block for the help: the installation, and `session` when there
/// is one.
pub fn render(session: Option<&Session>) -> String {
  let mut out = vec![
    "This installation (real values on this computer; use these, do not \
     guess others):"
      .to_string(),
    format!(
      "- chook {} on {} ({})",
      env!("CARGO_PKG_VERSION"),
      os_name(),
      std::env::consts::ARCH
    ),
  ];
  let config_file = config::config_path();
  let config_dir = config_file
    .as_ref()
    .and_then(|p| p.parent().map(Path::to_path_buf));
  match &config_file {
    Some(p) => {
      let note = if p.exists() {
        ""
      } else {
        " (not there yet: `chook --init-config` writes a commented one; \
         `chook config set` and the desktop app's Settings create it too)"
      };
      let env = if std::env::var_os(config::CONFIG_ENV)
        .is_some_and(|v| !v.is_empty())
      {
        " (chosen by CHOOK_CONFIG)"
      } else {
        ""
      };
      out.push(format!(
        "- Settings for every folder and project (the config file): \
         {}{env}{note}",
        shown(p)
      ));
    }
    None => out.push("- Config file: none (no config folder found)".into()),
  }
  out.push(format!(
    "- Saved projects of several folders: {}",
    inside(&config_dir, &format!("projects{}NAME.toml", sep()))
  ));
  out.push(format!(
    "- Your instructions for every project: {}; custom commands and \
     skills: {} and {}; themes: {}",
    inside(&config_dir, "CHOOK.md"),
    inside(&config_dir, "commands"),
    inside(&config_dir, "skills"),
    inside(&config_dir, "themes"),
  ));
  match config::data_dir() {
    Some(d) => {
      let env = if std::env::var_os(config::DATA_DIR_ENV)
        .is_some_and(|v| !v.is_empty())
      {
        " (chosen by CHOOK_DATA_DIR)"
      } else {
        ""
      };
      out.push(format!(
        "- Data folder: {}{env}; saved conversations in {}, the memory in \
         {}, helpers' workspaces in {} (unless workspaces_dir says \
         otherwise)",
        shown(&d),
        shown(&d.join("conversations")),
        shown(&d.join("memory")),
        shown(&d.join("workspaces")),
      ));
    }
    None => out.push("- Data folder: none (no data folder found)".into()),
  }
  let Some(s) = session else {
    return out.join("\n");
  };
  out.push(format!(
    "- This session: provider `{}`, model `{}`, {}",
    s.provider,
    s.model,
    match &s.mode {
      Some(m) => format!("mode {m}"),
      None => "no file tools (a plain chat)".to_string(),
    }
  ));
  if let Some(name) = &s.project {
    out.push(format!(
      "- Project `{name}`, defined in {}",
      inside(&config_dir, &format!("projects{}{name}.toml", sep()))
    ));
  }
  let folders: Vec<String> = s
    .folders
    .iter()
    .map(|f| {
      let access = match f.access {
        FolderAccess::Write => "read and write",
        FolderAccess::Read => "read only",
      };
      format!("`{}` = {} ({access})", f.name, shown(&f.path))
    })
    .collect();
  if !folders.is_empty() {
    out.push(format!("- Folders: {}", folders.join(", ")));
  }
  if let Some(primary) = s.folders.first() {
    let own = primary.path.join(".chook").join("config.toml");
    out.push(format!(
      "- This folder's own settings (may only tighten the rules): {}{}",
      shown(&own),
      exists(&own)
    ));
  }
  if let Some(sb) = &s.sandbox {
    out.push(format!("- Sandbox: {sb}"));
  }
  out.join("\n")
}

fn sep() -> char {
  std::path::MAIN_SEPARATOR
}

/// One line for a person: `This computer: config file … · data folder
/// …`, for the help's answers in the terminal.
pub fn paths_line() -> String {
  let mut parts = Vec::new();
  if let Some(p) = config::config_path() {
    parts.push(format!("config file {}{}", shown(&p), exists(&p)));
  }
  if let Some(d) = config::data_dir() {
    parts.push(format!("data folder {}", shown(&d)));
  }
  format!("This computer: {}", parts.join(" · "))
}
