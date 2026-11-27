//! Kernel-enforced confinement of the whole chook process with Landlock
//! (Linux 5.13 and later). Elsewhere this is a no-op that says so.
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
//! Nothing can be executed afterwards (no `Execute` right anywhere), so a
//! `key_cmd` must run before, and so must reading a key stored with
//! `chook --login`. The config folder, where stored key files live, stays
//! out of reach: `/login` in a locked session keeps the new key in memory
//! only (see `login.rs`). Network access is not restricted, and neither
//! are connections to Unix sockets (Landlock can restrict those only from
//! ABI 9, Linux 7.1; DNS through systemd-resolved or nscd and the Wayland
//! clipboard need them, and the file tools cannot open sockets anyway).
//!
//! # Call it before any thread starts
//!
//! On kernels before Linux 7.0 (Landlock ABI 8), a restriction applies only
//! to the calling thread and the threads it starts later. Threads that
//! already exist, such as tokio's worker threads, would stay unrestricted.
//! So [`restrict`] refuses to run when the process has more than one
//! thread, and `main` must call it before building the tokio runtime:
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
}

impl Rules {
  /// The rules for a chook session in `root` with data in `data_dir`:
  /// those two read-write, plus the existing [`SYSTEM_READ_ONLY`] paths,
  /// the folders named by `SSL_CERT_FILE` and `SSL_CERT_DIR`, the folder of
  /// the real `resolv.conf`, and [`DEVICES`].
  pub fn for_session(root: &Path, data_dir: &Path) -> Rules {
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
}

impl Report {
  /// One line for the user, e.g. `Landlock: fully enforced (ABI 7)`.
  pub fn summary(&self) -> String {
    let level = match self.level {
      Level::Full => "fully enforced",
      Level::Partial => "partially enforced",
      Level::NotEnforced => "not enforced",
    };
    format!("Landlock: {level} ({})", self.detail)
  }
}

impl fmt::Display for Report {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(&self.summary())
  }
}

/// Creates `data_dir` and restricts the process to
/// [`Rules::for_session`].
pub fn restrict_session(root: &Path, data_dir: &Path) -> Result<Report> {
  std::fs::create_dir_all(data_dir)
    .with_context(|| format!("cannot create {}", data_dir.display()))?;
  restrict(&Rules::for_session(root, data_dir))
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
    ABI, Access, AccessFs, BitFlags, LandlockStatus, PathBeneath, PathFd,
    Ruleset, RulesetAttr, RulesetCreatedAttr, RulesetStatus,
  };

  use super::{Level, Report, Rules};

  /// Highest ABI whose file system rights are handled. ABI 9 adds
  /// `ResolveUnix` (Unix socket connections), which is deliberately left
  /// unrestricted; see the module docs.
  const ABI_HANDLED: ABI = ABI::V8;

  pub fn restrict(rules: &Rules) -> Result<Report> {
    if let Some(threads) = thread_count()
      && threads > 1
    {
      bail!(
        "Landlock must be applied before any other thread starts, but this \
         process already has {threads} threads; restrictions would not \
         cover them. Call it before building the tokio runtime."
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

    let mut ruleset = Ruleset::default().handle_access(all)?.create()?;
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
    Ok(Report {
      level,
      detail,
      rules: rules.clone(),
      skipped,
    })
  }

  /// Number of threads in this process, if /proc can tell.
  fn thread_count() -> Option<usize> {
    std::fs::read_dir("/proc/self/task").ok().map(|d| d.count())
  }
}

#[cfg(not(target_os = "linux"))]
mod imp {
  use anyhow::Result;

  use super::{Level, Report, Rules};

  pub fn restrict(rules: &Rules) -> Result<Report> {
    Ok(Report {
      level: Level::NotEnforced,
      detail: "Landlock exists only on Linux".to_string(),
      rules: rules.clone(),
      skipped: Vec::new(),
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
