//! The fence around a stdio MCP server.
//!
//! A server is someone else's program, started for the session. On Linux
//! it gets a Landlock domain of its own, applied between `fork` and
//! `exec`, so that it can reach only:
//!
//! - the system: `/usr`, `/bin`, `/lib`, `/opt`, `/etc`, `/nix` and the
//!   like, read and run;
//! - its own program: the folder its command is installed in (the prefix
//!   above a `bin` folder, else the command's folder), the interpreter of
//!   a script (`#!/usr/bin/env node`), the folders on its `PATH`, and the
//!   folders and files its arguments name, read and run;
//! - the usual toolchains below the home folder (`~/.cargo`, `~/.nvm`,
//!   `~/.pyenv`, `~/.deno`, `~/.local/bin`, ...), read and run, and the
//!   package managers' caches (`~/.npm`, `~/.cache/uv`, `~/.bun`, ...)
//!   and a temporary folder of its own (its `TMPDIR`; not the shared
//!   `/tmp`), read and write, since `npx` and `uvx` fetch the server
//!   there;
//! - the project folder only with `project = "read"` or `"write"`;
//! - the folders of its `read` and `write` settings;
//! - its own `/proc/self` and a few files of `/proc` and `/sys` that tell
//!   the CPU count and memory, and `/dev/null`, `/dev/urandom` and the
//!   like.
//!
//! Nothing else: not the rest of the home folder (`~/.ssh`, `~/.gnupg`,
//! the cloud tools' credentials, browser profiles), not chook's config,
//! keys and data, not other processes' `/proc` entries (their environment
//! holds keys too). A folder that would contain chook's own files or one
//! that looks like it holds keys is never granted, whatever names it.
//!
//! What it does not cover: the network (servers mostly need it; Landlock
//! could limit TCP but not UDP), Unix sockets (Landlock restricts them
//! only from ABI 9, Linux 7.1; a server is not told where the SSH or GPG
//! agent listens, but could find the socket), and what the server sends
//! where it may connect. On Windows and macOS servers run unconfined; the
//! startup line says so.

use std::path::{Path, PathBuf};

use crate::mcp::config::ProjectAccess;

/// System folders a server may read and run from.
const SYSTEM: &[&str] = &[
  "/usr", "/bin", "/sbin", "/lib", "/lib32", "/lib64", "/libx32", "/opt",
  "/etc", "/nix", "/snap", "/gnu",
];
/// Files of `/proc` and `/sys` that runtimes read for the CPU count and
/// memory.
const PROC: &[&str] = &[
  "/proc/cpuinfo",
  "/proc/meminfo",
  "/proc/stat",
  "/proc/loadavg",
  "/proc/version",
  "/proc/filesystems",
  "/proc/sys/kernel",
  "/proc/sys/vm",
  "/sys/devices/system/cpu",
  "/sys/fs/cgroup",
];
/// Read and run, below the home folder.
const HOME_READ: &[&str] = &[
  ".cargo",
  ".rustup",
  ".nvm",
  ".volta",
  ".fnm",
  ".local/share/fnm",
  ".deno",
  ".pyenv",
  ".rbenv",
  ".local/bin",
  ".local/lib",
  "go",
  ".sdkman",
  ".npm-global",
  ".asdf",
  ".local/share/mise",
  ".dotnet",
  ".local/share/pnpm",
  ".yarn",
];
/// Read and write, below the home folder: where package managers keep
/// what they fetch.
const HOME_WRITE: &[&str] = &[
  ".npm",
  ".bun",
  ".cache/uv",
  ".cache/pip",
  ".cache/deno",
  ".cache/node",
  ".cache/pnpm",
  ".cache/yarn",
  ".cache/go-build",
  ".local/share/uv",
  ".local/pipx",
  ".local/share/pipx",
];
/// Read and write anywhere: POSIX shared memory. The temporary folder is
/// the server's own (see [`Input::temp`]), not the shared `/tmp`, where
/// other programs keep their files.
const TEMP: &[&str] = &["/dev/shm"];
/// Devices: read and write.
const DEVICES: &[&str] = &[
  "/dev/null",
  "/dev/zero",
  "/dev/full",
  "/dev/random",
  "/dev/urandom",
];
/// Folder names that hold keys or logins: never granted, nor anything
/// above them.
const PRIVATE: &[&str] = &[
  ".ssh",
  ".gnupg",
  ".aws",
  ".azure",
  ".kube",
  ".docker",
  ".password-store",
  ".netrc",
  ".pki",
  ".mozilla",
  "gcloud",
  "google-chrome",
  "chromium",
  "keyrings",
];

/// What the fence is built from.
#[derive(Debug, Clone, Default)]
pub struct Input {
  /// The command as found on the server's `PATH`.
  pub command: Option<PathBuf>,
  /// The arguments, expanded.
  pub args: Vec<String>,
  /// The server's `PATH`.
  pub path_var: Option<String>,
  /// The working folder.
  pub cwd: Option<PathBuf>,
  pub project: ProjectAccess,
  pub root: PathBuf,
  /// `read` and `write` of the server's settings, expanded.
  pub read: Vec<PathBuf>,
  pub write: Vec<PathBuf>,
  pub home: Option<PathBuf>,
  /// chook's own files and folders: never reachable.
  pub protected: Vec<PathBuf>,
  /// The server's own temporary folder (its `TMPDIR`).
  pub temp: Option<PathBuf>,
  /// The session's folders (empty: the root alone), and whether each
  /// may be changed.
  pub folders: Vec<(PathBuf, bool)>,
}

/// The paths of the fence.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
  /// Read and run.
  pub read: Vec<PathBuf>,
  /// Read, write and run.
  pub write: Vec<PathBuf>,
  /// Device files.
  pub devices: Vec<PathBuf>,
  /// What was asked for and refused, with why.
  pub refused: Vec<(PathBuf, String)>,
}

impl Plan {
  /// For the log: how many folders, and what was refused.
  pub fn describe(&self) -> String {
    let mut s = format!(
      "{} folders to read, {} to write",
      self.read.len(),
      self.write.len()
    );
    for (p, why) in &self.refused {
      s.push_str(&format!("; not {}: {why}", p.display()));
    }
    s
  }
}

/// The program `command` names, found on `path_var` (or as given, when
/// it has a `/`).
pub fn which(
  command: &str,
  path_var: Option<&str>,
  cwd: &Path,
) -> Option<PathBuf> {
  let is_exe = |p: &Path| {
    let Ok(m) = std::fs::metadata(p) else {
      return false;
    };
    #[cfg(unix)]
    {
      use std::os::unix::fs::PermissionsExt;
      m.is_file() && m.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    m.is_file()
  };
  let given = Path::new(command);
  if command.contains('/') || command.contains('\\') {
    let p = if given.is_absolute() {
      given.to_path_buf()
    } else {
      cwd.join(given)
    };
    return is_exe(&p).then_some(p);
  }
  let exts: Vec<String> = if cfg!(windows) {
    std::env::var("PATHEXT")
      .unwrap_or_else(|_| ".EXE;.CMD;.BAT;.COM".into())
      .split(';')
      .map(|e| e.to_ascii_lowercase())
      .collect()
  } else {
    vec![String::new()]
  };
  for dir in std::env::split_paths(path_var.unwrap_or("")) {
    for ext in &exts {
      let p = dir.join(format!("{command}{ext}"));
      if is_exe(&p) {
        return Some(p);
      }
    }
  }
  None
}

/// The interpreter a script names in its first line (`#!/usr/bin/env
/// node`: node, found on `path_var`).
fn interpreter(script: &Path, path_var: Option<&str>) -> Option<PathBuf> {
  use std::io::Read;
  let mut head = [0u8; 256];
  let n = std::fs::File::open(script).ok()?.read(&mut head).ok()?;
  let text = std::str::from_utf8(&head[..n]).ok()?;
  let line = text.strip_prefix("#!")?.lines().next()?;
  let mut words = line.split_whitespace();
  let first = words.next()?;
  if first.ends_with("/env") {
    let name = words.find(|w| !w.starts_with('-'))?;
    return which(name, path_var, Path::new("/"));
  }
  Some(PathBuf::from(first))
}

/// Builds the fence for one server (see the module docs).
pub fn plan(input: &Input) -> Plan {
  let mut plan = Plan::default();
  let home = input
    .home
    .as_ref()
    .map(|h| crate::paths::canonical(h).unwrap_or_else(|_| h.clone()));
  let protected: Vec<PathBuf> = input
    .protected
    .iter()
    .map(|p| crate::paths::canonical(p).unwrap_or_else(|_| p.clone()))
    .collect();
  // Why `p` must not be granted, if it must not.
  let refuse = |p: &Path| -> Option<String> {
    if p.parent().is_none() {
      return Some("the whole file system".into());
    }
    if home.as_deref() == Some(p) {
      return Some("the whole home folder".into());
    }
    if let Some(h) = &home
      && h.starts_with(p)
    {
      return Some("it holds the home folder".into());
    }
    for own in &protected {
      if own.starts_with(p) {
        return Some("it holds chook's own files".into());
      }
    }
    let private = p.components().any(|c| {
      let n = c.as_os_str().to_string_lossy().to_ascii_lowercase();
      PRIVATE.contains(&n.as_str())
    });
    if private {
      return Some("it looks like it holds keys or logins".into());
    }
    if let Some(h) = &home
      && p.starts_with(h)
      && let Ok(rest) = p.strip_prefix(h)
      && rest
        .components()
        .next()
        .is_some_and(|c| c.as_os_str() == ".config")
      && rest.components().count() == 1
    {
      return Some("the whole config folder".into());
    }
    None
  };
  let add = |list: &mut Vec<PathBuf>,
             refused: &mut Vec<(PathBuf, String)>,
             p: PathBuf,
             asked: bool| {
    let Ok(real) = crate::paths::canonical(&p) else {
      return;
    };
    if let Some(why) = refuse(&real) {
      if asked {
        refused.push((p, why));
      }
      return;
    }
    if !list.contains(&real) {
      list.push(real);
    }
  };
  let mut read = Vec::new();
  let mut write = Vec::new();
  let refused = &mut plan.refused;
  for s in SYSTEM.iter().chain(PROC) {
    add(&mut read, refused, PathBuf::from(s), false);
  }
  // The real resolv.conf, when it lies outside /etc (systemd-resolved).
  if let Ok(real) = std::fs::canonicalize("/etc/resolv.conf")
    && let Some(dir) = real.parent()
  {
    add(&mut read, refused, dir.to_path_buf(), false);
  }
  for s in ["/var/lib/ca-certificates", "/var/cache/fontconfig"] {
    add(&mut read, refused, PathBuf::from(s), false);
  }
  for s in TEMP {
    add(&mut write, refused, PathBuf::from(s), false);
  }
  if let Some(h) = &home {
    for rel in HOME_READ {
      add(&mut read, refused, h.join(rel), false);
    }
    for rel in HOME_WRITE {
      add(&mut write, refused, h.join(rel), false);
    }
  }
  // The program: its install prefix (`<prefix>/bin/<command>`), or its
  // folder; the same for the real file behind a link, and for a script's
  // interpreter.
  let mut programs: Vec<PathBuf> = Vec::new();
  if let Some(cmd) = &input.command {
    programs.push(cmd.clone());
    if let Ok(real) = std::fs::canonicalize(cmd) {
      if let Some(interp) = interpreter(&real, input.path_var.as_deref()) {
        programs.push(interp.clone());
        if let Ok(r) = std::fs::canonicalize(&interp) {
          programs.push(r);
        }
      }
      programs.push(real);
    }
  }
  for prog in &programs {
    let Some(dir) = prog.parent() else { continue };
    let prefix = (dir.file_name().is_some_and(|n| n == "bin"))
      .then(|| dir.parent())
      .flatten();
    match prefix {
      Some(pre) if refuse(pre).is_none() => {
        add(&mut read, refused, pre.to_path_buf(), false)
      }
      _ => add(&mut read, refused, dir.to_path_buf(), true),
    }
  }
  for dir in std::env::split_paths(input.path_var.as_deref().unwrap_or("")) {
    if dir.is_absolute() {
      add(&mut read, refused, dir, false);
    }
  }
  // Arguments that name files or folders: what the server is meant to
  // work on (a script, a database, a repository).
  for arg in &input.args {
    let value = arg.split_once('=').map_or(arg.as_str(), |(_, v)| v);
    let p = Path::new(value);
    if !p.is_absolute() {
      continue;
    }
    match std::fs::metadata(p) {
      Ok(m) if m.is_dir() => add(&mut read, refused, p.to_path_buf(), true),
      Ok(_) => {
        if let Some(dir) = p.parent() {
          add(&mut read, refused, dir.to_path_buf(), true);
        }
      }
      Err(_) => {}
    }
  }
  if let Some(cwd) = &input.cwd
    && cwd != &input.root
  {
    add(&mut read, refused, cwd.clone(), true);
  }
  let folders = if input.folders.is_empty() {
    vec![(input.root.clone(), true)]
  } else {
    input.folders.clone()
  };
  for (folder, writable) in folders {
    match input.project {
      ProjectAccess::None => {}
      ProjectAccess::Write if writable => {
        add(&mut write, refused, folder, true)
      }
      ProjectAccess::Read | ProjectAccess::Write => {
        add(&mut read, refused, folder, true)
      }
    }
  }
  for p in &input.read {
    add(&mut read, refused, p.clone(), true);
  }
  for p in input.write.iter().chain(&input.temp) {
    add(&mut write, refused, p.clone(), true);
  }
  for d in DEVICES {
    let p = Path::new(d);
    if p.exists() {
      plan.devices.push(p.to_path_buf());
    }
  }
  read.retain(|p| !write.contains(p));
  plan.read = read;
  plan.write = write;
  plan
}

/// A Landlock domain ready to be entered by a child process.
#[cfg(target_os = "linux")]
pub struct Prepared {
  ruleset: std::os::fd::OwnedFd,
  /// e.g. `Landlock (ABI 7)`.
  pub summary: String,
}

/// Creates the Landlock ruleset for `plan` in this process, so that the
/// child only has to enter it (see [`enter_in_child`]). `None` with the
/// reason when this kernel has no Landlock.
#[cfg(target_os = "linux")]
pub fn prepare(plan: &Plan) -> Result<Prepared, String> {
  use landlock::{
    ABI, Access, AccessFs, BitFlags, PathBeneath, PathFd, Ruleset, RulesetAttr,
    RulesetCreatedAttr,
  };
  let Some(abi) = crate::lockdown::kernel_abi() else {
    return Err("this kernel has no Landlock".into());
  };
  // As for the session: everything up to ABI 8, so that Unix sockets
  // (ABI 9) stay usable.
  let handled = AccessFs::from_all(ABI::V8);
  let all: BitFlags<AccessFs> =
    handled & !(AccessFs::MakeChar | AccessFs::MakeBlock);
  let read: BitFlags<AccessFs> =
    AccessFs::ReadFile | AccessFs::ReadDir | AccessFs::Execute;
  let device: BitFlags<AccessFs> = AccessFs::ReadFile
    | AccessFs::WriteFile
    | AccessFs::Truncate
    | AccessFs::IoctlDev;
  let err = |e: &dyn std::fmt::Display| e.to_string();
  let mut ruleset = Ruleset::default()
    .handle_access(handled)
    .map_err(|e| err(&e))?
    .create()
    .map_err(|e| err(&e))?;
  for (paths, access) in [
    (&plan.write, all),
    (&plan.read, read),
    (&plan.devices, device),
  ] {
    for p in paths {
      let access = if p.is_dir() {
        access
      } else {
        access & AccessFs::from_file(ABI::V8)
      };
      if let Ok(fd) = PathFd::new(p) {
        ruleset = ruleset
          .add_rule(PathBeneath::new(fd, access))
          .map_err(|e| err(&e))?;
      }
    }
  }
  let fd: Option<std::os::fd::OwnedFd> = ruleset.into();
  let ruleset = fd.ok_or("Landlock is not enabled in this kernel")?;
  Ok(Prepared {
    ruleset,
    summary: format!("Landlock (ABI {})", abi.min(8)),
  })
}

/// Makes `cmd`'s child enter `prepared`'s domain before it runs the
/// server, with its own `/proc/self` readable. Only system calls happen
/// in the child (no allocation), as `pre_exec` requires.
#[cfg(target_os = "linux")]
pub fn enter_in_child(cmd: &mut std::process::Command, prepared: &Prepared) {
  use std::os::fd::AsRawFd;
  use std::os::unix::process::CommandExt;
  let fd = prepared.ruleset.as_raw_fd();
  // LANDLOCK_ACCESS_FS_READ_FILE | READ_DIR.
  const READ: u64 = (1 << 2) | (1 << 3);
  // LANDLOCK_RULE_PATH_BENEATH.
  const PATH_BENEATH: libc::c_int = 1;
  #[repr(C, packed)]
  struct PathBeneathAttr {
    allowed_access: u64,
    parent_fd: i32,
  }
  let proc_self = c"/proc/self";
  // SAFETY: the closure makes only async-signal-safe system calls on
  // values prepared before the fork; the descriptor stays open in the
  // child until exec (it is close-on-exec).
  unsafe {
    cmd.pre_exec(move || {
      let own = libc::open(
        proc_self.as_ptr(),
        libc::O_PATH | libc::O_CLOEXEC | libc::O_DIRECTORY,
      );
      if own >= 0 {
        let attr = PathBeneathAttr {
          allowed_access: READ,
          parent_fd: own,
        };
        libc::syscall(
          libc::SYS_landlock_add_rule,
          fd,
          PATH_BENEATH,
          &attr as *const PathBeneathAttr,
          0,
        );
        libc::close(own);
      }
      if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
        return Err(std::io::Error::last_os_error());
      }
      if libc::syscall(libc::SYS_landlock_restrict_self, fd, 0) != 0 {
        return Err(std::io::Error::last_os_error());
      }
      Ok(())
    });
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn the_home_folder_keys_and_chooks_files_are_never_granted() {
    let tmp = tempfile::tempdir().unwrap();
    let home = crate::paths::canonical(tmp.path()).unwrap();
    for d in [".ssh", ".cargo/bin", ".npm", "proj", "data/chook", "tools"] {
      std::fs::create_dir_all(home.join(d)).unwrap();
    }
    let input = Input {
      command: None,
      args: vec![
        home.display().to_string(),
        home.join(".ssh").display().to_string(),
        format!("--dir={}", home.join("tools").display()),
        home.join("data").display().to_string(),
      ],
      path_var: Some(home.join(".cargo/bin").display().to_string()),
      cwd: None,
      project: ProjectAccess::Read,
      root: home.join("proj"),
      read: vec![home.join(".ssh")],
      write: Vec::new(),
      home: Some(home.clone()),
      protected: vec![home.join("data/chook")],
      temp: None,
      folders: Vec::new(),
    };
    let plan = plan(&input);
    let all: Vec<&PathBuf> = plan.read.iter().chain(&plan.write).collect();
    assert!(all.contains(&&home.join("proj")));
    assert!(all.contains(&&home.join("tools")));
    assert!(all.contains(&&home.join(".cargo")));
    assert!(plan.write.contains(&home.join(".npm")));
    for p in &all {
      assert!(
        !home.join(".ssh").starts_with(p),
        "{} reaches ~/.ssh",
        p.display()
      );
      assert!(!home.starts_with(p), "{} reaches all of home", p.display());
      assert!(!home.join("data/chook").starts_with(p), "{}", p.display());
    }
    let refused: Vec<&PathBuf> = plan.refused.iter().map(|r| &r.0).collect();
    assert!(refused.contains(&&home.join(".ssh")), "{plan:?}");
    assert!(refused.contains(&&home), "{plan:?}");
    assert!(refused.contains(&&home.join("data")), "{plan:?}");
  }

  #[test]
  fn the_program_brings_its_prefix() {
    let tmp = tempfile::tempdir().unwrap();
    let base = crate::paths::canonical(tmp.path()).unwrap();
    let bin = base.join("node/bin");
    std::fs::create_dir_all(&bin).unwrap();
    let script = base.join("node/lib/cli.js");
    std::fs::create_dir_all(script.parent().unwrap()).unwrap();
    std::fs::write(&script, "#!/usr/bin/env node\n").unwrap();
    std::fs::write(bin.join("node"), "").unwrap();
    #[cfg(unix)]
    {
      use std::os::unix::fs::PermissionsExt;
      let exe = std::fs::Permissions::from_mode(0o755);
      std::fs::set_permissions(bin.join("node"), exe.clone()).unwrap();
      std::fs::set_permissions(&script, exe).unwrap();
      std::os::unix::fs::symlink(&script, bin.join("tool")).unwrap();
      let path = bin.display().to_string();
      let found = which("tool", Some(&path), Path::new("/")).unwrap();
      assert_eq!(found, bin.join("tool"));
      let plan = plan(&Input {
        command: Some(found),
        path_var: Some(path),
        root: base.join("proj"),
        ..Input::default()
      });
      assert!(plan.read.contains(&base.join("node")), "{plan:?}");
      assert!(plan.read.contains(&base.join("node/lib")), "{plan:?}");
      assert!(!plan.read.contains(&base.join("proj")));
    }
  }

  #[test]
  fn project_access_covers_every_folder_of_the_session() {
    let tmp = tempfile::tempdir().unwrap();
    let base = crate::paths::canonical(tmp.path()).unwrap();
    for d in ["api", "notes", "home"] {
      std::fs::create_dir_all(base.join(d)).unwrap();
    }
    let input = |project| Input {
      project,
      root: base.join("api"),
      folders: vec![(base.join("api"), true), (base.join("notes"), false)],
      home: Some(base.join("home")),
      ..Input::default()
    };
    let plan = plan(&input(ProjectAccess::Write));
    assert!(plan.write.contains(&base.join("api")), "{plan:?}");
    assert!(plan.read.contains(&base.join("notes")), "{plan:?}");
    assert!(!plan.write.contains(&base.join("notes")));
    let plan = plan_of(ProjectAccess::None, &input);
    assert!(!plan.read.contains(&base.join("api")));
    assert!(!plan.read.contains(&base.join("notes")));
  }

  fn plan_of(p: ProjectAccess, input: &dyn Fn(ProjectAccess) -> Input) -> Plan {
    plan(&input(p))
  }
}
