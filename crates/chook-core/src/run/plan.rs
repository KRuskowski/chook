//! What a session's commands may reach, put together by the unlocked chook
//! before its own lock: the folders, the environment and the network of
//! the runner's [`Setup`].
//!
//! - **Read, write and run programs:** the project (all of it, or, when
//!   chook's own files lie inside it, everything in it but those), the
//!   extra folders of `[sandbox] extra_write`, the folders of `[run]
//!   write`, and a temporary folder of the session (also the commands'
//!   home folder).
//! - **Read and run programs:** the system's folders (`/usr`, `/bin`,
//!   `/lib*`, `/opt`, ...), the usual toolchain folders in the home folder
//!   when they exist (`~/.cargo/bin`, `~/.rustup`, `~/.local/bin`,
//!   `~/.nvm`, `~/.pyenv`, ...), and the folders of `[run] read`.
//! - **Read only:** `/etc` but its secrets (`shadow`, `sudoers`, `ssh`,
//!   network and VPN credentials), `/proc`, the CPU and cgroup files of
//!   `/sys`, package caches (`~/.cargo/registry`, `~/go/pkg/mod`), the git
//!   config (`~/.gitconfig`), the extra folders of `[sandbox] extra_read`.
//! - Nothing else of the home folder: not `~/.ssh`, `~/.gnupg`, cloud
//!   credentials, `~/.cargo/credentials.toml`, `~/.npmrc`, chook's own
//!   config, keys and data.
//!
//! The environment is built from scratch: a list of harmless variables
//! (`PATH`, the locale, compilers' settings) taken from chook's own, the
//! toolchain homes, `HOME` and `TMPDIR` in the temporary folder, and
//! `[run] env`. Nothing that looks like a key, token or password, and
//! none of chook's own variables.

use std::path::{Path, PathBuf};

use super::wire::{NetSetup, Setup};

/// Bytes of a command's output the runner sends in full.
pub const FORWARD_MAX: u64 = 8 * 1024 * 1024;

/// `[run] network`.
#[derive(
  Debug,
  Clone,
  Copy,
  PartialEq,
  Eq,
  Default,
  serde::Deserialize,
  serde::Serialize,
  PartialOrd,
)]
#[serde(rename_all = "lowercase")]
pub enum Network {
  /// No network at all.
  None,
  /// TCP only to HTTPS (443), DNS and the provider's and the proxy's
  /// ports, like the session (the default).
  #[default]
  Provider,
  /// Not restricted.
  Any,
}

impl Network {
  pub fn name(self) -> &'static str {
    match self {
      Network::None => "none",
      Network::Provider => "provider",
      Network::Any => "any",
    }
  }
}

/// The shell commands run in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Shell {
  /// `/bin/sh -c` on Unix, `cmd.exe /d /s /c` on Windows.
  #[default]
  Default,
  Bash,
  PowerShell,
  Pwsh,
}

impl Shell {
  pub fn parse(name: &str) -> Option<Shell> {
    match name.trim().to_ascii_lowercase().as_str() {
      "" | "sh" | "cmd" | "default" => Some(Shell::Default),
      "bash" => Some(Shell::Bash),
      "powershell" => Some(Shell::PowerShell),
      "pwsh" => Some(Shell::Pwsh),
      _ => None,
    }
  }

  /// The program and its arguments before the command.
  pub fn argv(self) -> Vec<String> {
    let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect();
    if cfg!(windows) {
      let system = std::env::var("SystemRoot")
        .unwrap_or_else(|_| "C:\\Windows".to_string());
      match self {
        Shell::PowerShell | Shell::Pwsh => {
          let program = if self == Shell::Pwsh {
            "pwsh.exe".to_string()
          } else {
            format!(
              "{system}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe"
            )
          };
          vec![
            program,
            "-NoLogo".into(),
            "-NoProfile".into(),
            "-NonInteractive".into(),
            "-Command".into(),
          ]
        }
        _ => vec![
          format!("{system}\\System32\\cmd.exe"),
          "/d".into(),
          "/s".into(),
          "/c".into(),
        ],
      }
    } else {
      match self {
        Shell::Bash => v(&["/bin/bash", "-c"]),
        Shell::Pwsh | Shell::PowerShell => v(&[
          "pwsh",
          "-NoLogo",
          "-NoProfile",
          "-NonInteractive",
          "-Command",
        ]),
        Shell::Default => v(&["/bin/sh", "-c"]),
      }
    }
  }

  /// For the prompt: `sh`, `bash`, `cmd.exe`, `PowerShell`.
  pub fn describe(self) -> &'static str {
    match (self, cfg!(windows)) {
      (Shell::Default, true) => "cmd.exe",
      (Shell::Default, false) => "sh",
      (Shell::Bash, _) => "bash",
      (Shell::PowerShell | Shell::Pwsh, _) => "PowerShell",
    }
  }
}

/// What the plan is made from.
#[derive(Debug, Clone, Default)]
pub struct Inputs {
  /// The project (canonical): its first folder.
  pub root: PathBuf,
  /// The first folder may only be read.
  pub root_read_only: bool,
  /// The other folders of a project of several (canonical), and whether
  /// they may be changed.
  pub folders: Vec<(PathBuf, bool)>,
  /// `[sandbox] extra_read` and `extra_write` (canonical).
  pub extra_read: Vec<PathBuf>,
  pub extra_write: Vec<PathBuf>,
  /// `[run] read` and `write` (canonical).
  pub run_read: Vec<PathBuf>,
  pub run_write: Vec<PathBuf>,
  /// chook's own files: config, keys, data and memory folders.
  pub protected: Vec<PathBuf>,
  /// `[run] env` entries: `NAME` or `NAME=value`.
  pub env: Vec<String>,
  pub network: Network,
  /// The provider's TCP ports, for `network = "provider"`.
  pub provider_ports: Vec<u16>,
  /// Commands may be given more network than `network`, one at a time
  /// (`network_commands`, or a yes after a command failed without it):
  /// where the runner can hold each command to its own network (Linux).
  pub per_command: bool,
  pub shell: Shell,
  /// Keep the repositories' `.git` folders read only.
  pub protect_git: bool,
  /// Kernel confinement wanted.
  pub confine: bool,
  /// The home folder (canonical), for the toolchains.
  pub home: Option<PathBuf>,
  /// The session's temporary folder (created by the caller).
  pub temp: PathBuf,
}

/// System folders whose programs commands may run (those that exist).
const SYSTEM_EXEC: &[&str] = &[
  "/usr",
  "/bin",
  "/sbin",
  "/lib",
  "/lib32",
  "/lib64",
  "/libx32",
  "/opt",
  "/nix",
  "/snap",
  "/run/current-system",
];

/// Toolchain folders below the home folder, read and run.
const HOME_EXEC: &[&str] = &[
  ".cargo/bin",
  ".rustup",
  ".local/bin",
  ".local/lib",
  ".local/share/pnpm",
  ".nvm",
  ".volta",
  ".bun",
  ".deno",
  ".pyenv",
  ".rbenv",
  ".sdkman/candidates",
  "go/bin",
  ".dotnet",
  ".elan",
  ".ghcup/bin",
];

/// Read only below the home folder: package caches and the git config.
const HOME_READ: &[&str] = &[
  ".cargo/registry",
  ".cargo/git",
  ".cargo/config.toml",
  ".cargo/config",
  "go/pkg/mod",
  ".gitconfig",
  ".config/git/config",
  ".config/git/ignore",
  ".config/git/attributes",
];

/// Lock files package managers write even when they only read.
const HOME_WRITE_FILES: &[&str] = &[
  ".cargo/.package-cache",
  ".cargo/.package-cache-mutate",
  ".cargo/.global-cache",
];

/// What in `/etc` commands may not read.
const ETC_SECRETS: &[&str] = &[
  "shadow",
  "shadow-",
  "gshadow",
  "gshadow-",
  "sudoers",
  "sudoers.d",
  "ssh",
  "NetworkManager",
  "wpa_supplicant",
  "ppp",
  "openvpn",
  "wireguard",
  "ipsec.secrets",
  "ipsec.d",
  "krb5.keytab",
  "credstore",
  "credstore.encrypted",
  "security",
  "libvirt",
  "chook",
];

/// Read only outside /etc.
const SYSTEM_READ: &[&str] = &[
  "/proc",
  "/sys/devices/system/cpu",
  "/sys/fs/cgroup",
  "/var/lib/ca-certificates",
];

const DEVICES: &[&str] = &[
  "/dev/null",
  "/dev/zero",
  "/dev/full",
  "/dev/random",
  "/dev/urandom",
];

/// Environment variables taken from chook's own environment.
const ENV_KEEP: &[&str] = &[
  "PATH",
  "LANG",
  "LANGUAGE",
  "TZ",
  "USER",
  "LOGNAME",
  "CC",
  "CXX",
  "AR",
  "LD",
  "CFLAGS",
  "CXXFLAGS",
  "CPPFLAGS",
  "LDFLAGS",
  "PKG_CONFIG_PATH",
  "LD_LIBRARY_PATH",
  "LIBRARY_PATH",
  "CPATH",
  "MAKEFLAGS",
  "RUSTFLAGS",
  "RUSTDOCFLAGS",
  "RUSTUP_TOOLCHAIN",
  "CARGO_BUILD_JOBS",
  "CARGO_INCREMENTAL",
  "CARGO_TERM_COLOR",
  "JAVA_HOME",
  "GOROOT",
  "GOFLAGS",
  "VIRTUAL_ENV",
  "CONDA_PREFIX",
  "SSL_CERT_FILE",
  "SSL_CERT_DIR",
  "SOURCE_DATE_EPOCH",
  "NODE_ENV",
  // Windows.
  "SystemRoot",
  "windir",
  "ComSpec",
  "PATHEXT",
  "OS",
  "PROCESSOR_ARCHITECTURE",
  "PROCESSOR_IDENTIFIER",
  "PROCESSOR_LEVEL",
  "PROCESSOR_REVISION",
  "NUMBER_OF_PROCESSORS",
  "SystemDrive",
  "ProgramFiles",
  "ProgramFiles(x86)",
  "ProgramW6432",
  "CommonProgramFiles",
  "CommonProgramFiles(x86)",
  "CommonProgramW6432",
  "ProgramData",
  "USERNAME",
  "USERDOMAIN",
  "COMPUTERNAME",
  "DriverData",
];

/// Prefixes of variables taken along (the locale's categories).
const ENV_KEEP_PREFIX: &[&str] = &["LC_"];

/// Proxy variables, taken along only when the network is on.
const ENV_PROXY: &[&str] = &[
  "HTTPS_PROXY",
  "HTTP_PROXY",
  "ALL_PROXY",
  "NO_PROXY",
  "https_proxy",
  "http_proxy",
  "all_proxy",
  "no_proxy",
];

/// True for names that look like they hold a secret.
pub fn secret_name(name: &str) -> bool {
  let upper = name.to_ascii_uppercase();
  upper.starts_with("CHOOK")
    || [
      "KEY",
      "TOKEN",
      "SECRET",
      "PASSWORD",
      "PASSWD",
      "CREDENTIAL",
      "AUTH",
      "COOKIE",
      "SESSION",
    ]
    .iter()
    .any(|w| upper.contains(w))
}

/// Creates the session's temporary folder for commands (with `home` and
/// `tmp` in it) in chook's own temporary folder ([`crate::scratch`]),
/// readable only by the user. The runner empties it when it ends; the
/// session's folder goes with everything in it when the session ends,
/// and a later chook sweeps the folders of sessions that were killed.
pub fn make_temp() -> std::io::Result<PathBuf> {
  let dir = crate::scratch::dir("run")?.keep();
  for sub in ["home", "tmp"] {
    std::fs::create_dir(dir.join(sub))?;
  }
  crate::paths::canonical(&dir)
}

/// Why commands cannot run with these inputs, if they cannot.
pub fn refusal(inputs: &Inputs) -> Option<String> {
  for (path, _) in inputs.all_folders() {
    if let Some(what) = crate::settings::broad_root(&path) {
      return Some(format!(
        "the folder is {what}; commands would reach all of it (start chook \
         in a project folder)"
      ));
    }
  }
  None
}

impl Inputs {
  /// Every folder of the project with whether it may be changed, the
  /// first folder first.
  pub fn all_folders(&self) -> Vec<(PathBuf, bool)> {
    let mut all = vec![(self.root.clone(), !self.root_read_only)];
    all.extend(self.folders.iter().cloned());
    all
  }
}

/// The folders of the project commands may write: the project itself, or
/// when chook's own files lie inside it, everything in it except those
/// (recursively). The second value is true when the project itself
/// could not be granted whole.
fn project_grants(root: &Path, protected: &[PathBuf]) -> (Vec<PathBuf>, bool) {
  let inside: Vec<&PathBuf> =
    protected.iter().filter(|p| p.starts_with(root)).collect();
  if inside.is_empty() {
    return (vec![root.to_path_buf()], false);
  }
  let mut out = Vec::new();
  let mut stack = vec![root.to_path_buf()];
  while let Some(dir) = stack.pop() {
    let Ok(entries) = std::fs::read_dir(&dir) else {
      continue;
    };
    for entry in entries.flatten() {
      let path = entry.path();
      if inside.iter().any(|p| **p == path) {
        continue;
      }
      if inside.iter().any(|p| p.starts_with(&path)) {
        stack.push(path);
      } else {
        out.push(path);
      }
    }
  }
  out.sort();
  (out, true)
}

/// The TCP ports of `network = "provider"` for commands: HTTPS (443),
/// and the session's own (the provider's, DNS, a proxy's).
pub fn https_ports(provider_ports: &[u16]) -> Vec<u16> {
  let mut ports = vec![443];
  for p in provider_ports {
    if !ports.contains(p) {
      ports.push(*p);
    }
  }
  if !ports.contains(&53) {
    ports.push(53);
  }
  ports
}

/// What the runner makes of a network setting.
pub fn net_setup(network: Network, provider_ports: &[u16]) -> NetSetup {
  match network {
    Network::None => NetSetup::None,
    Network::Provider => NetSetup::Ports(https_ports(provider_ports)),
    Network::Any => NetSetup::Any,
  }
}

/// The runner's setup for `inputs`.
pub fn setup(inputs: &Inputs) -> Setup {
  let home = inputs.home.as_deref();
  let existing = |list: &[&str]| -> Vec<PathBuf> {
    list
      .iter()
      .map(PathBuf::from)
      .filter(|p| p.exists())
      .collect()
  };
  // Joined part by part, so that Windows gets its own separators.
  let in_home = |list: &[&str]| -> Vec<PathBuf> {
    home
      .map(|h| {
        list
          .iter()
          .map(|rel| rel.split('/').fold(h.to_path_buf(), |p, c| p.join(c)))
          .filter(|p| p.exists())
          .collect()
      })
      .unwrap_or_default()
  };
  let mut read_write = Vec::new();
  let mut exec = Vec::new();
  let mut read_only_inside = Vec::new();
  let mut git_dirs = Vec::new();
  for (folder, writable) in inputs.all_folders() {
    if writable {
      read_write.extend(project_grants(&folder, &inputs.protected).0);
      if inputs.protect_git {
        for git in repositories(&folder) {
          read_only_inside.extend(git_protected(&git));
          git_dirs.push(git);
        }
      }
    } else {
      // A read-only folder: its programs may run, nothing changes.
      exec.push(folder);
    }
  }
  read_write.extend(inputs.extra_write.iter().cloned());
  read_write.extend(inputs.run_write.iter().cloned());
  let mut read_only = Vec::new();
  let mut devices = Vec::new();
  let mut write_files = Vec::new();
  if !cfg!(windows) {
    exec.extend(existing(SYSTEM_EXEC));
    read_only.extend(existing(SYSTEM_READ));
    if let Ok(entries) = std::fs::read_dir("/etc") {
      for entry in entries.flatten() {
        let name = entry.file_name();
        if !ETC_SECRETS.iter().any(|s| name == *s) {
          read_only.push(entry.path());
        }
      }
    }
    for var in ["SSL_CERT_FILE", "SSL_CERT_DIR"] {
      if let Some(v) = std::env::var_os(var) {
        read_only.extend(std::env::split_paths(&v).filter(|p| p.exists()));
      }
    }
    devices.extend(existing(DEVICES));
  }
  exec.extend(in_home(HOME_EXEC));
  read_only.extend(in_home(HOME_READ));
  write_files.extend(in_home(HOME_WRITE_FILES));
  exec.extend(inputs.run_read.iter().cloned());
  read_only.extend(inputs.extra_read.iter().cloned());
  // Nothing of chook's own, whatever the lists say.
  let folders: Vec<PathBuf> =
    inputs.all_folders().into_iter().map(|(p, _)| p).collect();
  let own = |p: &PathBuf| {
    inputs
      .protected
      .iter()
      .any(|o| p.starts_with(o) || o.starts_with(p) && !folders.contains(p))
  };
  for list in [&mut exec, &mut read_only, &mut write_files] {
    list.retain(|p| !own(p));
  }
  read_write.retain(|p| !own(p) || folders.contains(p));
  // The commands' own temporary folder, after that filter: it lies in
  // chook's temporary folder, which can be below the data folder.
  read_write.push(inputs.temp.clone());
  let mut cwd_roots = folders.clone();
  cwd_roots.extend(inputs.extra_write.iter().cloned());
  cwd_roots.extend(inputs.extra_read.iter().cloned());
  cwd_roots.extend(inputs.run_write.iter().cloned());
  let network = net_setup(inputs.network, &inputs.provider_ports);
  // Each command gets its own network where the system can do that, so
  // that the session can change it while it runs (`sandbox/set`): the
  // runner holds every port, a command what it is given.
  let max_network = inputs.per_command.then_some(NetSetup::Any);
  Setup {
    read_only_inside,
    git_dirs,
    max_network,
    proxy_env: proxy_environment(std::env::vars_os()),
    shell: inputs.shell.argv(),
    env: environment(inputs),
    cwd_roots,
    read_write,
    exec,
    read_only,
    devices,
    write_files,
    network,
    confine: inputs.confine,
    forward_max: FORWARD_MAX,
    temp: Some(inputs.temp.clone()),
    no_user_namespaces: false,
  }
}

/// What of a repository's `.git` stays read only for commands: what git
/// runs programs from or takes settings from, so that a command cannot
/// leave something there that git would run later outside the sandbox,
/// when the user (or chook's merge of a helper) runs git:
///
/// - `hooks/`: the hooks themselves.
/// - `config` (and `config.worktree`): `core.hooksPath`, `core.fsmonitor`,
///   `core.sshCommand`, aliases, the filter, diff and merge drivers that
///   `.gitattributes` may name, credential helpers, `include.path`.
/// - `info/`: `info/attributes`, which names drivers like
///   `.gitattributes` does (they are only defined in a config, which
///   stays read only, so this is a second fence), and `info/exclude`.
/// - `commondir` where it exists (a linked worktree's pointer to the
///   repository whose config applies). One a command creates is taken
///   out again by the runner (see `runner`).
/// - The same in the repositories of submodules (`modules/*`, nested)
///   and of linked worktrees (`worktrees/*`).
///
/// Everything else (objects, refs, the index, `HEAD`, logs, the stash)
/// can be changed: commands can commit, check out, stash and merge. The
/// `hooks` and `info` folders are created (empty) when missing, as `git
/// init` does, so that they can be made read only.
pub fn git_protected(git: &Path) -> Vec<PathBuf> {
  let mut out = Vec::new();
  for dir in ["hooks", "info"] {
    let p = git.join(dir);
    if !p.exists() {
      let _ = std::fs::create_dir(&p);
    }
  }
  fn add(dir: &Path, out: &mut Vec<PathBuf>, depth: usize) {
    for name in ["hooks", "info", "config", "config.worktree", "commondir"] {
      let p = dir.join(name);
      if p.exists() {
        out.push(p);
      }
    }
    if depth > 4 {
      return;
    }
    for sub in ["modules", "worktrees"] {
      let Ok(entries) = std::fs::read_dir(dir.join(sub)) else {
        continue;
      };
      for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
          add(&p, out, depth + 1);
        }
      }
    }
  }
  add(git, &mut out, 0);
  out
}

/// The `.git` folders of the project: its own, and those of the folders
/// in it (a project of several repositories).
pub fn repositories(root: &Path) -> Vec<PathBuf> {
  let mut out = Vec::new();
  let mut candidates = vec![root.to_path_buf()];
  if let Ok(entries) = std::fs::read_dir(root) {
    candidates
      .extend(entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()));
  }
  for dir in candidates {
    let git = dir.join(".git");
    if git.is_dir() && !out.contains(&git) {
      out.push(git);
    }
  }
  out
}

/// The proxy variables of chook's own environment (none whose name
/// looks like a secret), for commands with the network on.
pub fn proxy_environment(
  vars: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> Vec<(String, String)> {
  vars
    .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
    .filter(|(k, _)| ENV_PROXY.contains(&k.as_str()) && !secret_name(k))
    .collect()
}

/// The commands' environment (see the module docs).
pub fn environment(inputs: &Inputs) -> Vec<(String, String)> {
  environment_from(inputs, std::env::vars_os())
}

fn environment_from(
  inputs: &Inputs,
  vars: impl Iterator<Item = (std::ffi::OsString, std::ffi::OsString)>,
) -> Vec<(String, String)> {
  let mut env: Vec<(String, String)> = Vec::new();
  let set = |env: &mut Vec<(String, String)>, k: &str, v: String| {
    env.retain(|(name, _)| !name.eq_ignore_ascii_case(k));
    env.push((k.to_string(), v));
  };
  let ours: Vec<(String, String)> = vars
    .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
    .collect();
  let get = |name: &str| {
    ours
      .iter()
      .find(|(k, _)| {
        if cfg!(windows) {
          k.eq_ignore_ascii_case(name)
        } else {
          k == name
        }
      })
      .map(|(_, v)| v.clone())
  };
  for (k, v) in &ours {
    let keep = ENV_KEEP.iter().any(|n| {
      if cfg!(windows) {
        n.eq_ignore_ascii_case(k)
      } else {
        n == k
      }
    }) || ENV_KEEP_PREFIX.iter().any(|p| k.starts_with(p))
      || inputs.network != Network::None && ENV_PROXY.contains(&k.as_str());
    if keep && !secret_name(k) {
      env.push((k.clone(), v.clone()));
    }
  }
  let temp = inputs.temp.display().to_string();
  let tmp = inputs.temp.join("tmp").display().to_string();
  let home = inputs.temp.join("home").display().to_string();
  if cfg!(windows) {
    for k in ["TEMP", "TMP"] {
      set(&mut env, k, tmp.clone());
    }
    set(&mut env, "USERPROFILE", home.clone());
    set(&mut env, "HOME", home.clone());
    set(&mut env, "APPDATA", format!("{home}\\AppData\\Roaming"));
    set(&mut env, "LOCALAPPDATA", format!("{home}\\AppData\\Local"));
  } else {
    set(&mut env, crate::scratch::TMPDIR_VAR, tmp.clone());
    set(&mut env, "HOME", home.clone());
    set(&mut env, "TERM", "dumb".to_string());
    set(&mut env, "SHELL", "/bin/sh".to_string());
  }
  let _ = temp;
  // The toolchains keep their homes where they are.
  if let Some(h) = &inputs.home {
    let dir = |rel: &str| {
      let p = h.join(rel);
      p.exists().then(|| p.display().to_string())
    };
    for (var, rel) in [
      ("CARGO_HOME", ".cargo"),
      ("RUSTUP_HOME", ".rustup"),
      ("GOPATH", "go"),
      ("PYENV_ROOT", ".pyenv"),
      ("NVM_DIR", ".nvm"),
      ("VOLTA_HOME", ".volta"),
      ("PYTHONUSERBASE", ".local"),
    ] {
      let value = get(var).or_else(|| dir(rel));
      if let Some(v) = value {
        set(&mut env, var, v);
      }
    }
    if let Some(g) = dir(".gitconfig") {
      set(&mut env, "GIT_CONFIG_GLOBAL", g);
    }
  }
  if inputs.network == Network::None {
    set(&mut env, super::wire::CARGO_OFFLINE, "true".to_string());
  }
  for entry in &inputs.env {
    match entry.split_once('=') {
      Some((k, v)) => set(&mut env, k.trim(), v.to_string()),
      None => {
        if let Some(v) = get(entry.trim()) {
          set(&mut env, entry.trim(), v);
        }
      }
    }
  }
  env.retain(|(k, _)| !k.to_ascii_uppercase().starts_with("CHOOK"));
  env.sort();
  env
}

/// Checks one `[run] env` entry.
pub fn check_env_entry(entry: &str) -> Result<(), String> {
  let name = entry.split_once('=').map_or(entry, |(k, _)| k).trim();
  if name.is_empty()
    || !name
      .chars()
      .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '(' | ')'))
  {
    return Err(format!(
      "`{entry}` is not `NAME` or `NAME=value` with a plain variable name"
    ));
  }
  if name.to_ascii_uppercase().starts_with("CHOOK") {
    return Err(format!("`{name}`: chook's own variables stay with chook"));
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  fn inputs(dir: &Path) -> Inputs {
    Inputs {
      root: dir.join("project"),
      temp: dir.join("temp"),
      home: Some(dir.join("home")),
      confine: true,
      ..Inputs::default()
    }
  }

  #[test]
  fn the_environment_keeps_no_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let mut i = inputs(dir.path());
    i.network = Network::None;
    i.env = vec!["MY_FLAG".into(), "EXTRA=1".into()];
    let vars = [
      ("PATH", "/usr/bin"),
      ("LANG", "C.UTF-8"),
      ("LC_ALL", "C"),
      ("OPENAI_API_KEY", "sk-1"),
      ("ANTHROPIC_API_KEY", "sk-2"),
      ("GITHUB_TOKEN", "t"),
      ("SSH_AUTH_SOCK", "/run/ssh"),
      ("DBUS_SESSION_BUS_ADDRESS", "unix:path=/run/bus"),
      ("CHOOK_DATA_DIR", "/x"),
      ("MY_FLAG", "on"),
      ("HTTPS_PROXY", "http://p:3128"),
      ("CARGO_TARGET_DIR", "/elsewhere"),
    ]
    .map(|(k, v)| (k.into(), v.into()));
    let online = environment_from(
      &Inputs {
        network: Network::Provider,
        ..i.clone()
      },
      vars.clone().into_iter(),
    );
    // The network is on (the default): the proxy, and cargo online.
    assert!(online.iter().any(|(k, _)| k == "HTTPS_PROXY"));
    assert!(!online.iter().any(|(k, _)| k == "CARGO_NET_OFFLINE"));
    let env = environment_from(&i, vars.into_iter());
    let get =
      |k: &str| env.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
    assert_eq!(get("PATH"), Some("/usr/bin"));
    assert_eq!(get("LC_ALL"), Some("C"));
    assert_eq!(get("MY_FLAG"), Some("on"));
    assert_eq!(get("EXTRA"), Some("1"));
    for gone in [
      "OPENAI_API_KEY",
      "ANTHROPIC_API_KEY",
      "GITHUB_TOKEN",
      "SSH_AUTH_SOCK",
      "DBUS_SESSION_BUS_ADDRESS",
      "CHOOK_DATA_DIR",
      "CARGO_TARGET_DIR",
    ] {
      assert_eq!(get(gone), None, "{gone}");
    }
    // The network is off: no proxies, cargo offline.
    assert_eq!(get("HTTPS_PROXY"), None);
    if !cfg!(windows) {
      assert_eq!(get("CARGO_NET_OFFLINE"), Some("true"));
      assert!(
        get("HOME")
          .unwrap()
          .starts_with(&*dir.path().to_string_lossy())
      );
    }
    assert!(check_env_entry("CHOOK_X").is_err());
    assert!(check_env_entry("A B").is_err());
    assert!(check_env_entry("RUST_LOG=debug").is_ok());
  }

  #[test]
  fn only_what_git_runs_programs_from_stays_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    let git = root.join(".git");
    for d in ["objects", "refs/heads", "modules/lib/hooks", "worktrees/wt"] {
      std::fs::create_dir_all(git.join(d)).unwrap();
    }
    for f in [
      "config",
      "HEAD",
      "index",
      "modules/lib/config",
      "worktrees/wt/commondir",
      "worktrees/wt/HEAD",
    ] {
      std::fs::write(git.join(f), "").unwrap();
    }
    let mut i = inputs(dir.path());
    i.root = root.clone();
    i.protect_git = true;
    let s = setup(&i);
    let ro = &s.read_only_inside;
    for p in [
      "hooks",
      "info",
      "config",
      "modules/lib/hooks",
      "modules/lib/config",
      "worktrees/wt/commondir",
    ] {
      assert!(ro.contains(&git.join(p)), "{p} not read only: {ro:?}");
    }
    for p in ["objects", "refs", "HEAD", "index", "worktrees/wt/HEAD"] {
      assert!(
        !ro.iter().any(|r| git.join(p).starts_with(r)),
        "{p} read only: {ro:?}"
      );
    }
    // The missing hooks and info folders were made, as git init does.
    assert!(git.join("hooks").is_dir() && git.join("info").is_dir());
    assert_eq!(s.git_dirs, std::slice::from_ref(&git));
    // Commands may be given more network one at a time.
    assert_eq!(s.max_network, None);
    i.per_command = true;
    i.network = Network::None;
    assert_eq!(setup(&i).max_network, Some(NetSetup::Any));
    assert_eq!(setup(&i).network, NetSetup::None);
    // Also when they start with every port: the session may take it away.
    i.network = Network::Any;
    assert_eq!(setup(&i).max_network, Some(NetSetup::Any));
  }

  #[test]
  fn https_is_port_443_dns_and_the_sessions_ports() {
    assert_eq!(https_ports(&[443, 53]), [443, 53]);
    assert_eq!(https_ports(&[8080, 53, 3128]), [443, 8080, 53, 3128]);
    assert_eq!(https_ports(&[]), [443, 53]);
  }

  #[test]
  fn the_commands_folder_is_private_and_in_chooks_temporary_folder() {
    let temp = make_temp().unwrap();
    let root =
      crate::paths::canonical(crate::scratch::root().unwrap()).unwrap();
    assert!(
      temp.starts_with(&root),
      "{} in {}",
      temp.display(),
      root.display()
    );
    assert!(temp.join("home").is_dir() && temp.join("tmp").is_dir());
    #[cfg(unix)]
    {
      use std::os::unix::fs::PermissionsExt;
      let mode = std::fs::metadata(&temp).unwrap().permissions().mode();
      assert_eq!(mode & 0o777, 0o700);
    }
    std::fs::remove_dir_all(&temp).unwrap();
  }

  /// chook's temporary folder can be below its data folder (no private
  /// runtime folder, and always on Windows): the commands' folder in it
  /// stays writable, the rest of the data folder stays out.
  #[test]
  fn the_commands_folder_stays_writable_below_chooks_data() {
    let dir = tempfile::tempdir().unwrap();
    let mut i = inputs(dir.path());
    let data = dir.path().join("data");
    i.temp = data.join("tmp/123-abc/run-def");
    i.protected = vec![data.clone()];
    let s = setup(&i);
    assert!(s.read_write.contains(&i.temp), "{:?}", s.read_write);
    assert!(!s.read_write.contains(&data), "{:?}", s.read_write);
  }

  #[test]
  fn chooks_own_files_inside_the_project_stay_out() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    for d in ["src", "data/chook", "data/other"] {
      std::fs::create_dir_all(root.join(d)).unwrap();
    }
    std::fs::write(root.join("Cargo.toml"), "").unwrap();
    let (grants, split) = project_grants(&root, &[root.join("data/chook")]);
    assert!(split);
    assert!(grants.contains(&root.join("src")));
    assert!(grants.contains(&root.join("Cargo.toml")));
    assert!(grants.contains(&root.join("data/other")));
    assert!(
      !grants
        .iter()
        .any(|g| g.starts_with(root.join("data/chook")))
    );
    assert!(!grants.contains(&root));
    let (grants, split) = project_grants(&root, &[dir.path().join("x")]);
    assert_eq!((grants, split), (vec![root.clone()], false));
  }

  #[test]
  fn the_home_folder_gives_only_its_toolchains() {
    let dir = tempfile::tempdir().unwrap();
    let mut i = inputs(dir.path());
    let home = dir.path().join("home");
    for d in [".cargo/bin", ".cargo/registry", ".ssh", ".config/chook"] {
      std::fs::create_dir_all(home.join(d)).unwrap();
    }
    std::fs::write(home.join(".cargo/credentials.toml"), "token").unwrap();
    i.protected = vec![home.join(".config/chook")];
    i.run_read = vec![home.join(".config/chook")];
    let s = setup(&i);
    let all: Vec<&PathBuf> = s
      .read_write
      .iter()
      .chain(&s.exec)
      .chain(&s.read_only)
      .chain(&s.write_files)
      .collect();
    assert!(s.exec.contains(&home.join(".cargo/bin")));
    assert!(s.read_only.contains(&home.join(".cargo/registry")));
    for p in &all {
      assert!(!p.starts_with(home.join(".ssh")), "{}", p.display());
      assert!(
        !p.starts_with(home.join(".config/chook")),
        "{}",
        p.display()
      );
      assert_ne!(**p, home.join(".cargo"));
      assert_ne!(**p, home.join(".cargo/credentials.toml"));
      assert_ne!(**p, home);
    }
    if !cfg!(windows) {
      assert!(!s.read_only.contains(&PathBuf::from("/etc/shadow")));
      assert!(s.exec.contains(&PathBuf::from("/usr")));
    }
  }
}
