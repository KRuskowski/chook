//! Kernel-enforced confinement of the whole chook process with Landlock
//! (Linux 5.13 and later). On Windows the same rules go to an
//! AppContainer instead (see [`confine`] and `appcontainer.rs`); elsewhere
//! this is a no-op that says so.
//!
//! The userspace checks in [`crate::sandbox`] decide what the model's tools
//! may touch; this module makes the kernel enforce a slightly wider fence
//! around the entire process, so a bug in those checks, a race with another
//! process, or a bug anywhere else in chook cannot reach other files.
//!
//! After [`restrict`], the process can only:
//!
//! - read and write below the sandbox root and chook's data directory
//!   (history, conversations, audit log);
//! - read the system files listed in [`SYSTEM_READ_ONLY`]: TLS root
//!   certificates, name resolution, the shared libraries glibc loads for
//!   name resolution, time zones and the CPU count;
//! - use `/dev/null`, `/dev/tty`, `/dev/urandom` and `/dev/random`.
//!
//! - read the extra folders of `[sandbox] extra_read`, and read and write
//!   those of `extra_write`;
//! - with `network = "provider"` and Landlock ABI 4 (Linux 6.7) or later,
//!   open TCP connections only to the ports from [`connect_ports`]: the
//!   provider's, DNS over TCP (53) and a configured proxy's. Binding TCP
//!   ports is refused. UDP is not restricted (Landlock has no UDP rules
//!   before ABI 10), so ordinary DNS lookups keep working.
//!
//! Nothing can be executed afterwards (no `Execute` right anywhere), so a
//! `key_cmd` must run before, and so must reading a key stored with
//! `chook --login`. The config folder, where stored key files live, stays
//! out of reach: `/login`, Ctrl+G and permanent rules go through the
//! supervisor (see `supervisor.rs`). Connections to Unix sockets are not
//! restricted (Landlock can restrict those only from ABI 9, Linux 7.1; DNS
//! through systemd-resolved or nscd and the Wayland clipboard need them,
//! and the file tools cannot open sockets anyway).
//!
//! # Call it before any thread starts
//!
//! On kernels before Linux 7.0 (Landlock ABI 8), a restriction applies only
//! to the calling thread and the threads it starts later. Threads that
//! already exist, such as tokio's worker threads, would stay unrestricted.
//! So [`restrict`] refuses to run when the process has more than one
//! thread, and `main` must call it before building the tokio runtime.
//! A thread that was started and joined before (the memory database's
//! writer, for one) is still listed for a moment after `join` returned,
//! while the kernel finishes its exit; [`restrict`] waits briefly for it
//! to go instead of failing on it.
//!
//! ```ignore
//! fn main() -> ExitCode {
//!   let cli = Cli::parse();
//!   let provider = Provider::load(overrides)?; // runs key_cmd if any
//!   let report = lockdown::restrict_session(&root, &data_dir)?;
//!   tokio::runtime::Builder::new_multi_thread()
//!     .enable_all()
//!     .build()?
//!     .block_on(run(cli, provider))
//! }
//! ```
//!
//! Landlock rules hold on to inodes. When a file listed here is replaced
//! by a rename (NetworkManager rewriting `/etc/resolv.conf`, for example),
//! the new file is not covered. For `resolv.conf` the folder holding the
//! real file is allowed too when it is not `/etc` itself (systemd-resolved,
//! NetworkManager and resolvconf keep it under `/run`).

#![allow(dead_code)]

use std::fmt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

/// System paths that stay readable, with the reason for each group.
pub const SYSTEM_READ_ONLY: &[&str] = &[
  // TLS root certificates. rustls-platform-verifier loads them lazily, on
  // the first HTTPS connection, from the distribution's bundle or folder.
  // Debian, Ubuntu, Arch, openSUSE: /etc/ssl/certs, /etc/ssl/cert.pem.
  "/etc/ssl",
  // Fedora, RHEL: /etc/pki/tls/certs/ca-bundle.crt, /etc/pki/ca-trust.
  "/etc/pki",
  // Arch: /etc/ca-certificates/extracted.
  "/etc/ca-certificates",
  // Debian: what the links in /etc/ssl/certs point to.
  "/usr/share/ca-certificates",
  "/usr/local/share/ca-certificates",
  // Fedora: ca-trust sources.
  "/usr/share/pki",
  // openSUSE: the bundle /etc/ssl links into.
  "/var/lib/ca-certificates",
  // Name resolution through glibc's getaddrinfo, which reqwest uses.
  "/etc/resolv.conf",
  "/etc/hosts",
  "/etc/host.conf",
  "/etc/nsswitch.conf",
  "/etc/gai.conf",
  "/etc/services",
  // glibc loads NSS modules (mdns, myhostname, resolve, mymachines, ...)
  // named in nsswitch.conf at the first lookup, through the loader cache.
  "/etc/ld.so.cache",
  "/lib",
  "/lib64",
  "/usr/lib",
  "/usr/lib64",
  // Local time for timestamps.
  "/etc/localtime",
  "/usr/share/zoneinfo",
  // CPU count, read when the tokio runtime starts after the restriction:
  // std's available_parallelism honors cgroup CPU quotas, glibc's
  // get_nprocs reads cpu/online. Both fall back without them, but would
  // then ignore a container's CPU limit.
  "/proc/self/cgroup",
  "/proc/self/mountinfo",
  "/sys/fs/cgroup",
  "/sys/devices/system/cpu",
];

/// Device files that stay usable (read, write, truncate, ioctl).
pub const DEVICES: &[&str] =
  &["/dev/null", "/dev/tty", "/dev/urandom", "/dev/random"];

/// How much of the restriction the kernel enforces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
  /// Every requested restriction is in force.
  Full,
  /// The kernel supports only some of them (an older Landlock ABI).
  Partial,
  /// No restriction: not Linux, Landlock missing or disabled.
  NotEnforced,
}

/// The paths a session may use after the restriction.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Rules {
  /// Full access except executing: the sandbox root and the data folder.
  pub read_write: Vec<PathBuf>,
  /// Reading files and listing folders.
  pub read_only: Vec<PathBuf>,
  /// Device files: read, write, truncate and ioctl.
  pub devices: Vec<PathBuf>,
  /// TCP ports that may be connected to; `None` leaves the network alone.
  pub connect: Option<Vec<u16>>,
  /// chook's data folder, created before the restriction; `None`: the
  /// second entry of `read_write`, as [`Rules::for_session`] puts it.
  pub data: Option<PathBuf>,
}

impl Rules {
  /// The rules for a chook session in `root` with data in `data_dir`:
  /// those two read-write, plus the existing [`SYSTEM_READ_ONLY`] paths,
  /// the folders named by `SSL_CERT_FILE` and `SSL_CERT_DIR`, the folder of
  /// the real `resolv.conf`, and [`DEVICES`].
  pub fn for_session(root: &Path, data_dir: &Path) -> Rules {
    // Windows: the system files an AppContainer needs are readable for
    // every AppContainer anyway, and the Unix paths mean nothing there.
    if cfg!(windows) {
      return Rules {
        read_write: vec![root.to_path_buf(), data_dir.to_path_buf()],
        ..Rules::default()
      };
    }
    let mut read_only: Vec<PathBuf> =
      SYSTEM_READ_ONLY.iter().map(PathBuf::from).collect();
    if let Some(file) = std::env::var_os("SSL_CERT_FILE") {
      read_only.push(PathBuf::from(file));
    }
    if let Some(dirs) = std::env::var_os("SSL_CERT_DIR") {
      read_only.extend(std::env::split_paths(&dirs));
    }
    if let Ok(real) = std::fs::canonicalize("/etc/resolv.conf")
      && let Some(dir) = real.parent()
      && dir != Path::new("/etc")
    {
      read_only.push(dir.to_path_buf());
    }
    read_only.retain(|p| p.exists());
    read_only.dedup();
    Rules {
      read_write: vec![root.to_path_buf(), data_dir.to_path_buf()],
      read_only,
      devices: DEVICES
        .iter()
        .map(PathBuf::from)
        .filter(|p| p.exists())
        .collect(),
      connect: None,
      data: None,
    }
  }

  /// The rules for a session with several folders (a multi-root
  /// project): [`Rules::for_session`] for the first one, with each folder
  /// read-write or read-only as the session may use it.
  pub fn for_folders(
    folders: &[crate::projects::Folder],
    data_dir: &Path,
  ) -> Rules {
    let Some(first) = folders.first() else {
      return Rules::for_session(data_dir, data_dir);
    };
    let mut rules = Rules::for_session(&first.path, data_dir);
    if !first.writable() {
      rules.read_write.retain(|p| p != &first.path);
      rules.read_only.push(first.path.clone());
    }
    for f in &folders[1..] {
      if f.writable() {
        rules.read_write.push(f.path.clone());
      } else {
        rules.read_only.push(f.path.clone());
      }
    }
    rules.data = Some(data_dir.to_path_buf());
    rules
  }

  /// Adds the extra folders of `[sandbox]`.
  pub fn with_extra(mut self, read: &[PathBuf], write: &[PathBuf]) -> Rules {
    self.read_only.extend(read.iter().cloned());
    self.read_write.extend(write.iter().cloned());
    self
  }

  /// Restricts TCP connections to `ports` (where the kernel can).
  pub fn with_connect(mut self, ports: Option<Vec<u16>>) -> Rules {
    self.connect = ports;
    self
  }
}

/// The TCP ports a session talking to `url` needs: the provider's port
/// (from the URL, else 443 for https and 80 for http), 53 for DNS
/// lookups that fall back to TCP, and the port of every proxy in
/// `proxies` (HTTPS_PROXY and friends).
pub fn connect_ports(url: &str, proxies: &[String]) -> Vec<u16> {
  let port = |u: &str| {
    let with_scheme = if u.contains("://") {
      u.to_string()
    } else {
      format!("http://{u}")
    };
    reqwest::Url::parse(&with_scheme)
      .ok()
      .and_then(|u| u.port_or_known_default())
  };
  let mut ports = vec![port(url).unwrap_or(443), 53];
  for p in proxies.iter().filter_map(|p| port(p)) {
    if !ports.contains(&p) {
      ports.push(p);
    }
  }
  ports
}

/// The Landlock ABI of the running kernel, if it has Landlock.
pub fn kernel_abi() -> Option<i32> {
  imp::kernel_abi()
}

/// The kernel sandbox of this system, for reports.
pub fn mechanism() -> &'static str {
  if cfg!(windows) {
    "AppContainer"
  } else {
    "Landlock"
  }
}

/// Whether this system can confine sessions at all (Landlock in the
/// kernel, or Windows).
pub fn available() -> bool {
  cfg!(windows) || kernel_abi().is_some()
}

/// Whether this kernel can restrict the network, for reports.
pub fn network_support() -> Option<String> {
  if cfg!(windows) {
    return Some(
      "not limited to the provider: an AppContainer gets the whole network \
       or none"
        .into(),
    );
  }
  if !cfg!(target_os = "linux") {
    return Some("not restricted: Landlock exists only on Linux".into());
  }
  match kernel_abi() {
    Some(abi) if abi >= NET_ABI => None,
    Some(abi) => Some(format!(
      "not restricted on this kernel: Landlock ABI {abi} has no network \
       rules (ABI {NET_ABI}, Linux 6.7, has)"
    )),
    None => Some("not restricted: this kernel has no Landlock".into()),
  }
}

/// The first Landlock ABI with TCP rules.
pub const NET_ABI: i32 = 4;

/// What became of the network restriction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Net {
  /// Not asked for (`network = "any"`).
  Any,
  /// TCP connections only to these ports.
  Restricted(Vec<u16>),
  /// Asked for, but not possible here; the text says why.
  Unavailable(String),
}

impl Net {
  /// For the status line: `network: TCP only to ports 443, 53`.
  pub fn describe(&self) -> String {
    match self {
      Net::Any => "network not restricted (network = \"any\")".to_string(),
      Net::Restricted(ports) => format!(
        "network: TCP only to port{} {}",
        if ports.len() == 1 { "" } else { "s" },
        ports
          .iter()
          .map(u16::to_string)
          .collect::<Vec<_>>()
          .join(", ")
      ),
      Net::Unavailable(why) => format!("network {why}"),
    }
  }
}

/// What [`restrict`] achieved.
#[derive(Debug, Clone)]
pub struct Report {
  pub level: Level,
  /// Why the level is not [`Level::Full`], or the Landlock ABI in use.
  pub detail: String,
  pub rules: Rules,
  /// Paths that could not be opened and got no rule (so they are
  /// inaccessible), with the reason.
  pub skipped: Vec<(PathBuf, String)>,
  /// The network restriction.
  pub network: Net,
}

impl Report {
  /// One line for the user, e.g. `Landlock: fully enforced (ABI 7)` or
  /// `AppContainer: fully enforced (profile ...)`.
  pub fn summary(&self) -> String {
    let level = match self.level {
      Level::Full => "fully enforced",
      Level::Partial => "partially enforced",
      Level::NotEnforced => "not enforced",
    };
    format!("{}: {level} ({})", mechanism(), self.detail)
  }
}

impl fmt::Display for Report {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(&self.summary())
  }
}

/// Creates `data_dir` and restricts the process to
/// [`Rules::for_session`] and its temporary folder (see
/// [`restrict_with`]).
pub fn restrict_session(root: &Path, data_dir: &Path) -> Result<Report> {
  restrict_with(&Rules::for_session(root, data_dir))
}

/// Creates the data folder in `rules` ([`Rules::data`], else its second
/// read-write entry) and restricts the process to `rules` and its own
/// temporary folder ([`crate::scratch`], created now if it was not yet),
/// which so stays usable under the lock.
pub fn restrict_with(rules: &Rules) -> Result<Report> {
  let mut rules = rules.clone();
  if let Some(data_dir) =
    rules.data.clone().or(rules.read_write.get(1).cloned())
  {
    std::fs::create_dir_all(&data_dir)
      .with_context(|| format!("cannot create {}", data_dir.display()))?;
    // Without one, temporary files fail later, with their own message.
    if let Ok(scratch) = crate::scratch::init(&data_dir)
      && !rules.read_write.iter().any(|p| scratch.starts_with(p))
    {
      rules.read_write.push(scratch);
    }
  }
  let report = restrict(&rules)?;
  if report.level != Level::NotEnforced {
    crate::scratch::note_lock(&report.rules.read_write);
  }
  Ok(report)
}

/// Windows: confines the session to `rules` in an AppContainer. This
/// process starts a confined copy of itself, hands it `carry` and exits
/// with its exit code, so the call returns only in that copy (with the
/// report) or when the session cannot be confined (with a report that
/// says why; the session then goes on with the path checks).
#[cfg(windows)]
pub fn confine(
  rules: &Rules,
  carry: crate::appcontainer::Carry,
) -> Result<Report> {
  crate::appcontainer::confine(rules, carry)
}

/// How long [`restrict`] waits for threads that already ended to leave
/// the process. Joining a thread returns once it stopped running code of
/// the process; the kernel removes it a moment later, which on a busy
/// machine can take milliseconds.
pub const THREAD_EXIT_WAIT: std::time::Duration =
  std::time::Duration::from_secs(2);

/// Waits at most `wait` until the calling thread is the only one in this
/// process. On failure, the other threads by name (or number, when they
/// have none). Where the threads cannot be listed (no /proc), it
/// succeeds.
pub fn sole_thread(wait: std::time::Duration) -> Result<(), Vec<String>> {
  let deadline = std::time::Instant::now() + wait;
  loop {
    let others = other_threads();
    if others.is_empty() {
      return Ok(());
    }
    if std::time::Instant::now() >= deadline {
      return Err(others);
    }
    std::thread::sleep(std::time::Duration::from_millis(1));
  }
}

/// The threads of this process besides the calling one, by name.
#[cfg(target_os = "linux")]
fn other_threads() -> Vec<String> {
  // SAFETY: gettid takes no arguments and cannot fail.
  let me = unsafe { libc::gettid() }.to_string();
  let Ok(tasks) = std::fs::read_dir("/proc/self/task") else {
    return Vec::new();
  };
  tasks
    .filter_map(|t| t.ok())
    .map(|t| t.file_name().to_string_lossy().into_owned())
    .filter(|tid| *tid != me)
    .map(|tid| {
      let comm = std::fs::read_to_string(format!("/proc/self/task/{tid}/comm"))
        .map(|c| c.trim().to_string())
        .unwrap_or_default();
      if comm.is_empty() {
        format!("thread {tid}")
      } else {
        comm
      }
    })
    .collect()
}

#[cfg(not(target_os = "linux"))]
fn other_threads() -> Vec<String> {
  Vec::new()
}

/// Restricts the whole process to `rules`, irreversibly. Fails when the
/// process already has more than one thread (see the module docs). On
/// systems without Landlock this returns a report with
/// [`Level::NotEnforced`] instead of an error.
pub fn restrict(rules: &Rules) -> Result<Report> {
  imp::restrict(rules)
}

#[cfg(target_os = "linux")]
mod imp {
  use anyhow::{Result, bail};
  use landlock::{
    ABI, Access, AccessFs, AccessNet, BitFlags, LandlockStatus, NetPort,
    PathBeneath, PathFd, Ruleset, RulesetAttr, RulesetCreatedAttr,
    RulesetStatus,
  };

  use super::{Level, NET_ABI, Net, Report, Rules};

  /// Asks the kernel for its Landlock ABI version.
  pub fn kernel_abi() -> Option<i32> {
    // LANDLOCK_CREATE_RULESET_VERSION: no ruleset, just the version.
    const VERSION: libc::c_uint = 1;
    // SAFETY: with a null attribute pointer, size 0 and the version flag,
    // the call only returns a number; it touches no memory.
    let v = unsafe {
      libc::syscall(
        libc::SYS_landlock_create_ruleset,
        std::ptr::null::<libc::c_void>(),
        0usize,
        VERSION,
      )
    };
    (v > 0).then_some(v as i32)
  }

  /// Highest ABI whose file system rights are handled. ABI 9 adds
  /// `ResolveUnix` (Unix socket connections), which is deliberately left
  /// unrestricted; see the module docs.
  const ABI_HANDLED: ABI = ABI::V8;

  pub fn restrict(rules: &Rules) -> Result<Report> {
    if let Err(others) = super::sole_thread(super::THREAD_EXIT_WAIT) {
      bail!(
        "Landlock must be applied before any other thread starts, but this \
         process already has {} threads ({}); restrictions would not cover \
         them. Call it before building the tokio runtime.",
        others.len() + 1,
        others.join(", ")
      );
    }
    let all = AccessFs::from_all(ABI_HANDLED);
    let read_write: BitFlags<AccessFs> =
      all & !(AccessFs::Execute | AccessFs::MakeChar | AccessFs::MakeBlock);
    let read_only: BitFlags<AccessFs> = AccessFs::ReadFile | AccessFs::ReadDir;
    let device: BitFlags<AccessFs> = AccessFs::ReadFile
      | AccessFs::WriteFile
      | AccessFs::Truncate
      | AccessFs::IoctlDev;

    // Network rules only where the kernel has them, so that an older
    // kernel does not turn the file system lock into a partial one.
    let abi = kernel_abi();
    let network = match &rules.connect {
      None => Net::Any,
      Some(_) if abi.is_some_and(|a| a >= NET_ABI) => {
        Net::Restricted(Vec::new())
      }
      Some(_) => Net::Unavailable(
        super::network_support()
          .unwrap_or_else(|| "not restricted on this kernel".into()),
      ),
    };
    let mut ruleset = Ruleset::default().handle_access(all)?;
    if matches!(network, Net::Restricted(_)) {
      ruleset = ruleset.handle_access(AccessNet::from_all(ABI::V4))?;
    }
    let mut ruleset = ruleset.create()?;
    let network = match (network, &rules.connect) {
      (Net::Restricted(_), Some(ports)) => {
        for &port in ports {
          ruleset =
            ruleset.add_rule(NetPort::new(port, AccessNet::ConnectTcp))?;
        }
        Net::Restricted(ports.clone())
      }
      (other, _) => other,
    };
    let mut skipped = Vec::new();
    for (paths, access) in [
      (&rules.read_write, read_write),
      (&rules.read_only, read_only),
      (&rules.devices, device),
    ] {
      for path in paths {
        // Folder-only rights (listing, creating) on a file would make the
        // crate drop them and report partial enforcement.
        let access = if path.is_dir() {
          access
        } else {
          access & AccessFs::from_file(ABI_HANDLED)
        };
        match PathFd::new(path) {
          Ok(fd) => ruleset = ruleset.add_rule(PathBeneath::new(fd, access))?,
          Err(e) => skipped.push((path.clone(), e.to_string())),
        }
      }
    }
    let status = ruleset.restrict_self()?;
    let level = match status.ruleset {
      RulesetStatus::FullyEnforced => Level::Full,
      RulesetStatus::PartiallyEnforced => Level::Partial,
      _ => Level::NotEnforced,
    };
    let detail = match status.landlock {
      LandlockStatus::Available {
        effective_abi,
        kernel_abi,
      } => {
        let abi = format!("{effective_abi:?}")
          .trim_start_matches('V')
          .to_string();
        match kernel_abi {
          Some(k) => format!("ABI {abi}; the kernel has ABI {k}"),
          None => format!("ABI {abi}"),
        }
      }
      LandlockStatus::NotEnabled => "Landlock is built into this kernel but \
                                     not enabled; add it to the lsm= boot \
                                     parameter"
        .to_string(),
      LandlockStatus::NotImplemented => {
        "this kernel has no Landlock support".to_string()
      }
    };
    let network = match (level, network) {
      (Level::NotEnforced, Net::Restricted(_)) => {
        Net::Unavailable("not restricted: Landlock is not enforced".into())
      }
      (_, n) => n,
    };
    Ok(Report {
      level,
      detail,
      rules: rules.clone(),
      skipped,
      network,
    })
  }
}

#[cfg(not(target_os = "linux"))]
mod imp {
  use anyhow::Result;

  use super::{Level, Net, Report, Rules};

  pub fn kernel_abi() -> Option<i32> {
    None
  }

  pub fn restrict(rules: &Rules) -> Result<Report> {
    let detail = if cfg!(windows) {
      "Windows confines a process only when it starts".to_string()
    } else {
      "Landlock exists only on Linux".to_string()
    };
    Ok(Report {
      level: Level::NotEnforced,
      detail,
      rules: rules.clone(),
      skipped: Vec::new(),
      network: match rules.connect {
        None => Net::Any,
        Some(_) => {
          Net::Unavailable(super::network_support().unwrap_or_default())
        }
      },
    })
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn session_rules_contain_root_and_data_read_write() {
    let rules = Rules::for_session(Path::new("/r"), Path::new("/d"));
    assert_eq!(rules.read_write, [PathBuf::from("/r"), PathBuf::from("/d")]);
    assert!(rules.read_only.iter().all(|p| p.exists()));
    assert!(!rules.read_only.iter().any(|p| p == Path::new("/home")));
  }

  #[test]
  fn folder_rules_follow_each_folders_access() {
    use crate::projects::{Folder, FolderAccess};
    let f = |name: &str, access| Folder {
      name: name.into(),
      path: PathBuf::from(format!("/p/{name}")),
      access,
    };
    let rules = Rules::for_folders(
      &[
        f("notes", FolderAccess::Read),
        f("api", FolderAccess::Write),
        f("docs", FolderAccess::Read),
      ],
      Path::new("/d"),
    );
    assert_eq!(rules.read_write, [PathBuf::from("/d"), "/p/api".into()]);
    assert!(rules.read_only.contains(&"/p/notes".into()));
    assert!(rules.read_only.contains(&"/p/docs".into()));
    assert_eq!(rules.data.as_deref(), Some(Path::new("/d")));
  }

  #[test]
  fn connect_ports_come_from_the_provider_url_and_proxies() {
    assert_eq!(connect_ports("https://api.openai.com/v1", &[]), [443, 53]);
    assert_eq!(connect_ports("http://localhost:11434/v1", &[]), [11434, 53]);
    assert_eq!(connect_ports("http://gw.example/v1", &[]), [80, 53]);
    assert_eq!(connect_ports("https://gw.example:8443", &[]), [8443, 53]);
    assert_eq!(
      connect_ports(
        "https://api.example.com/v1",
        &["http://proxy.local:3128".into(), "proxy2:8080".into()]
      ),
      [443, 53, 3128, 8080]
    );
    // Duplicates are listed once; nonsense falls back to 443.
    assert_eq!(
      connect_ports("not a url", &["https://p.example".into()]),
      [443, 53]
    );
  }

  #[test]
  fn extra_folders_and_ports_join_the_rules() {
    let rules = Rules::for_session(Path::new("/r"), Path::new("/d"))
      .with_extra(&[PathBuf::from("/x")], &[PathBuf::from("/w")])
      .with_connect(Some(vec![443]));
    assert_eq!(
      rules.read_write,
      [
        PathBuf::from("/r"),
        PathBuf::from("/d"),
        PathBuf::from("/w")
      ]
    );
    assert!(rules.read_only.contains(&PathBuf::from("/x")));
    assert_eq!(rules.connect, Some(vec![443]));
    assert_eq!(
      Net::Restricted(vec![443, 53]).describe(),
      "network: TCP only to ports 443, 53"
    );
  }

  #[test]
  fn refuses_to_restrict_a_multithreaded_process() {
    // A helper thread guarantees a second thread even if the harness ran
    // this test on the main thread. The call must refuse, and must not
    // restrict anything: an empty rule set would lock out every file.
    if !cfg!(target_os = "linux") {
      return;
    }
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let helper = std::thread::spawn(move || rx.recv().ok());
    let result = restrict(&Rules::default());
    tx.send(()).ok();
    helper.join().ok();
    let err = result.unwrap_err().to_string();
    assert!(err.contains("before any other thread"), "{err}");
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.toml");
    assert!(
      std::fs::read(manifest).is_ok(),
      "the process got restricted"
    );
  }
}
