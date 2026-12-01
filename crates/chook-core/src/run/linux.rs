//! The runner on Linux: how it confines itself and how it starts and ends
//! command trees.
//!
//! # Confinement
//!
//! 1. A user namespace, where unprivileged ones are allowed (it maps the
//!    user to itself, so files look as before). It gives the runner the
//!    right to start each command in a pid namespace of its own.
//! 2. Landlock, with the setup's folders: the project and the temporary
//!    folder read, write and execute; the system and toolchain folders read
//!    and execute; a few more read only; nothing else. TCP per the network
//!    setting (ABI 4). Signals and abstract Unix sockets scoped to the
//!    runner's domain (ABI 6), so a command cannot signal or talk to the
//!    user's other programs.
//! 3. The seccomp filter of [`super::seccomp`].
//! 4. The runner is a child subreaper: what a command leaves behind comes
//!    back to it instead of to the user's session manager.
//!
//! # A command
//!
//! The runner clones a *reaper* (a copy of itself that runs nothing but
//! system calls): in a new pid namespace when it can, as process 1 there.
//! The reaper starts its own session, dies with the runner's main thread
//! (`PR_SET_PDEATHSIG`), enters a Landlock domain of its own (nested in the
//! runner's, so the command cannot signal the runner) and starts the shell
//! with the command. When the shell ends, the reaper exits with its code,
//! and the kernel kills everything left in the namespace: a command cannot
//! outlive itself, whatever it forks or detaches. Without a pid namespace
//! the same holds through the process group and the subreaper: the group
//! is killed, and processes that left it come back to the runner, which
//! kills whatever does not belong to a running command.

use std::ffi::CString;
use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::OsStrExt;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use landlock::{
  ABI, Access, AccessFs, AccessNet, BitFlags, NetPort, PathBeneath, PathFd,
  Ruleset, RulesetAttr, RulesetCreatedAttr, RulesetStatus, Scope,
};

use super::wire::{GIT_GAP, NetSetup, Report, Setup};

/// The highest Landlock ABI whose file rights are handled (ABI 9's Unix
/// socket right is left to seccomp, which covers older kernels too).
const ABI_HANDLED: ABI = ABI::V8;

type Done = Box<dyn FnOnce(Option<i32>, Option<i32>) + Send>;

/// The runner's confinement and its processes.
pub struct Confined {
  /// The nested domain each reaper enters (ABI 6 and later).
  nested: Option<OwnedFd>,
  /// The most network a command may get: the runner's own.
  ceiling: NetSetup,
  /// What a command's own domain needs to know: the Landlock ABI and the
  /// folders it may move files between.
  abi: i32,
  refer: Vec<std::path::PathBuf>,
  /// The seccomp filter of a command without network, when the runner
  /// itself has some; its program, which the reaper installs.
  offline: Option<super::seccomp::Filter>,
  /// New pid namespaces work (the runner has its user namespace).
  pidns: AtomicBool,
  /// Reapers being waited for, and exits that came before the wait.
  waits: Arc<Mutex<Waits>>,
}

#[derive(Default)]
struct Waits {
  pending: std::collections::HashMap<i32, Done>,
  early: std::collections::HashMap<i32, (Option<i32>, Option<i32>)>,
}

/// A running command: its reaper.
#[derive(Clone)]
pub struct Proc {
  pid: i32,
}

impl Proc {
  pub fn pid(&self) -> u32 {
    self.pid as u32
  }

  /// Asks the command to end: SIGTERM to its process group (the reaper
  /// ignores it and ends when the shell does).
  pub fn terminate(&self) {
    // SAFETY: plain system calls on a process group we created.
    unsafe {
      libc::kill(-self.pid, libc::SIGTERM);
    }
  }

  /// Kills the command's whole tree.
  pub fn kill(&self) {
    // SAFETY: as above. Killing the reaper ends its pid namespace.
    unsafe {
      libc::kill(-self.pid, libc::SIGKILL);
      libc::kill(self.pid, libc::SIGKILL);
    }
  }
}

/// Maps the user to itself in a new user namespace. False when the
/// system does not allow it.
fn enter_user_namespace() -> bool {
  // SAFETY: plain system calls.
  let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
  // SAFETY: as above; on success only this process is moved.
  if unsafe { libc::unshare(libc::CLONE_NEWUSER) } != 0 {
    return false;
  }
  std::fs::write("/proc/self/setgroups", "deny").is_ok()
    && std::fs::write("/proc/self/uid_map", format!("{uid} {uid} 1")).is_ok()
    && std::fs::write("/proc/self/gid_map", format!("{gid} {gid} 1")).is_ok()
}

/// Why the runner has no user namespace, and where it is told how to get
/// one.
fn no_user_namespace_why(setup: &Setup) -> String {
  if setup.no_user_namespaces {
    return "user namespaces are switched off".into();
  }
  // Ubuntu 23.10 and later: unprivileged programs get a user namespace
  // without any rights in it, unless an AppArmor profile allows them one.
  let apparmor = std::fs::read_to_string(
    "/proc/sys/kernel/apparmor_restrict_unprivileged_userns",
  )
  .is_ok_and(|v| v.trim() == "1");
  if apparmor {
    "AppArmor blocks user namespaces for chook (see \"Ubuntu and AppArmor\" \
     in chook's docs/commands.md)"
      .into()
  } else {
    "this system allows no user namespaces".into()
  }
}

/// Makes `dirs` read only in a mount namespace of the runner's own
/// (inside its user namespace), as bind mounts of themselves.
fn read_only_mounts(dirs: &[std::path::PathBuf]) -> Result<(), String> {
  let err = |what: &str| format!("{what}: {}", std::io::Error::last_os_error());
  // SAFETY: plain system calls on this process.
  unsafe {
    if libc::unshare(libc::CLONE_NEWNS) != 0 {
      return Err(err("no mount namespace"));
    }
    let root = CString::new("/").expect("no NUL");
    if libc::mount(
      std::ptr::null(),
      root.as_ptr(),
      std::ptr::null(),
      libc::MS_REC | libc::MS_PRIVATE,
      std::ptr::null(),
    ) != 0
    {
      return Err(err("cannot make the mounts private"));
    }
  }
  for dir in dirs {
    let path =
      cstr(dir.as_os_str().as_bytes(), "folder").map_err(|e| e.to_string())?;
    // The flags of the file system it lies on must stay (a namespace may
    // not drop nosuid, nodev or noexec).
    // SAFETY: a zeroed statvfs is valid; the path is NUL-terminated.
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(path.as_ptr(), &mut st) } != 0 {
      return Err(err("cannot look at .git"));
    }
    let mut keep: libc::c_ulong = 0;
    // The statvfs flags (as the kernel reports them; musl's libc does not
    // name them all) and the mount flags they stand for.
    let flags: [(libc::c_ulong, libc::c_ulong); 6] = [
      (2, libc::MS_NOSUID),
      (4, libc::MS_NODEV),
      (8, libc::MS_NOEXEC),
      (1024, libc::MS_NOATIME),
      (2048, libc::MS_NODIRATIME),
      (4096, libc::MS_RELATIME),
    ];
    for (st_flag, ms_flag) in flags {
      if st.f_flag & st_flag != 0 {
        keep |= ms_flag;
      }
    }
    // SAFETY: plain system calls with NUL-terminated paths.
    unsafe {
      if libc::mount(
        path.as_ptr(),
        path.as_ptr(),
        std::ptr::null(),
        libc::MS_BIND | libc::MS_REC,
        std::ptr::null(),
      ) != 0
      {
        return Err(err("cannot bind .git"));
      }
      if libc::mount(
        std::ptr::null(),
        path.as_ptr(),
        std::ptr::null(),
        libc::MS_BIND | libc::MS_REMOUNT | libc::MS_RDONLY | keep,
        std::ptr::null(),
      ) != 0
      {
        return Err(err("cannot make .git read only"));
      }
    }
  }
  Ok(())
}

fn kernel_abi() -> Option<i32> {
  crate::lockdown::kernel_abi()
}

/// Confines the runner (see the module docs).
pub fn confine(setup: &Setup) -> Result<(Confined, Report)> {
  let mut gaps = Vec::new();
  // SAFETY: a plain prctl on this process.
  unsafe {
    libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0);
  }
  let abi = kernel_abi();
  let Some(abi_n) = abi.filter(|_| setup.confine) else {
    let why = if setup.confine {
      "Landlock not enforced: this kernel has no Landlock"
    } else {
      "Landlock off"
    };
    return Ok((
      Confined {
        nested: None,
        ceiling: NetSetup::Any,
        abi: 0,
        refer: Vec::new(),
        offline: None,
        pidns: AtomicBool::new(false),
        waits: start_reaper(),
      },
      Report {
        confined: false,
        mechanism: why.into(),
        network: "network not restricted".into(),
        tree: "process group".into(),
        gaps,
        max_network: None,
      },
    ));
  };
  let userns = !setup.no_user_namespaces && enter_user_namespace();
  // The repositories' `.git` stay read only: a command must not leave a
  // hook or a config there that git runs later outside the sandbox.
  if !setup.read_only_inside.is_empty() {
    if !userns {
      gaps.push(format!("{GIT_GAP}: {}", no_user_namespace_why(setup)));
    } else if let Err(e) = read_only_mounts(&setup.read_only_inside) {
      gaps.push(format!("{GIT_GAP}: it could not be made read only ({e})"));
    }
  }
  let all = AccessFs::from_all(ABI_HANDLED);
  let rw: BitFlags<AccessFs> =
    all & !(AccessFs::MakeChar | AccessFs::MakeBlock);
  let rx: BitFlags<AccessFs> =
    AccessFs::ReadFile | AccessFs::ReadDir | AccessFs::Execute;
  let ro: BitFlags<AccessFs> = AccessFs::ReadFile | AccessFs::ReadDir;
  let dev: BitFlags<AccessFs> = AccessFs::ReadFile
    | AccessFs::WriteFile
    | AccessFs::Truncate
    | AccessFs::IoctlDev;
  let file_w: BitFlags<AccessFs> =
    AccessFs::ReadFile | AccessFs::WriteFile | AccessFs::Truncate;
  let net = abi_n >= crate::lockdown::NET_ABI;
  let scoped = abi_n >= 6;
  let mut ruleset = Ruleset::default().handle_access(all)?;
  let network = match &setup.network {
    NetSetup::Ports(_) if !net => {
      gaps.push(format!(
        "TCP not limited to the provider's ports (Landlock ABI {abi_n} has \
         no network rules)"
      ));
      "network: not limited to the provider's ports".to_string()
    }
    n => n.describe(),
  };
  // Commands with more network than the rest (`network_commands`): the
  // runner holds the most any command may get, and each command enters a
  // domain of its own with its share (see `Confined::spawn`). That needs
  // the seccomp filter, which holds a command without network.
  let ceiling = match &setup.max_network {
    Some(max) if super::seccomp::supported() && setup.network.within(max) => {
      max.clone()
    }
    _ => setup.network.clone(),
  };
  if net && ceiling != NetSetup::Any {
    ruleset = ruleset.handle_access(AccessNet::from_all(ABI::V4))?;
  }
  if scoped {
    ruleset = ruleset.scope(Scope::Signal | Scope::AbstractUnixSocket)?;
  } else {
    gaps.push(format!(
      "commands can send signals to your other programs (Landlock ABI \
       {abi_n}; scoping needs ABI 6, Linux 6.12)"
    ));
  }
  let mut ruleset = ruleset.create()?;
  if let (true, NetSetup::Ports(ports)) = (net, &ceiling) {
    for &port in ports {
      ruleset = ruleset.add_rule(NetPort::new(port, AccessNet::ConnectTcp))?;
    }
  }
  for (paths, access) in [
    (&setup.read_write, rw),
    (&setup.exec, rx),
    (&setup.read_only, ro),
    (&setup.devices, dev),
    (&setup.write_files, file_w),
  ] {
    for path in paths {
      let access = if path.is_dir() {
        access
      } else {
        access & AccessFs::from_file(ABI_HANDLED)
      };
      if let Ok(fd) = PathFd::new(path) {
        ruleset = ruleset.add_rule(PathBeneath::new(fd, access))?;
      }
    }
  }
  // /etc can be listed, but only its entries that were granted can be read.
  if let Ok(fd) = PathFd::new("/etc") {
    ruleset = ruleset.add_rule(PathBeneath::new(fd, AccessFs::ReadDir))?;
  }
  let status = ruleset.restrict_self().context("cannot apply Landlock")?;
  let level_full = status.ruleset == RulesetStatus::FullyEnforced;
  if status.ruleset == RulesetStatus::NotEnforced {
    bail!("Landlock is not enforced on this system");
  }
  if !level_full {
    gaps.push("Landlock only partly enforced".into());
  }
  // The reapers' own domain only scopes signals and abstract sockets, but
  // every Landlock domain refuses moving files between folders unless a
  // rule grants it (`Refer`), so it grants that again where the runner's
  // domain does.
  let nested = if scoped {
    let mut created = Ruleset::default()
      .handle_access(AccessFs::Refer)?
      .scope(Scope::Signal | Scope::AbstractUnixSocket)?
      .create()?;
    for path in setup.read_write.iter().filter(|p| p.is_dir()) {
      if let Ok(fd) = PathFd::new(path) {
        created = created.add_rule(PathBeneath::new(fd, AccessFs::Refer))?;
      }
    }
    Option::<OwnedFd>::from(created)
  } else {
    None
  };
  let inet = ceiling != NetSetup::None;
  let seccomp = match super::seccomp::install(inet) {
    Ok(()) => true,
    Err(e) => {
      gaps.push(format!(
        "no seccomp filter ({e}): commands can use Unix sockets"
      ));
      false
    }
  };
  if !seccomp && setup.network == NetSetup::None {
    gaps.push("UDP is not switched off".into());
  }
  if !userns {
    gaps.push(
      "no user namespaces here: a program that detaches itself is stopped \
       when any command ends"
        .into(),
    );
  }
  // Each command gets its own network (`max_network`): also less than
  // the runner's default, which the session may change while it runs.
  let per_command =
    seccomp && setup.max_network.as_ref().is_some_and(|m| *m == ceiling);
  let report = Report {
    confined: true,
    mechanism: format!("Landlock ABI {}", abi_n.min(8)),
    network,
    tree: if userns {
      "pid namespace".into()
    } else {
      "process group".into()
    },
    gaps,
    max_network: per_command.then(|| ceiling.clone()),
  };
  let offline = (seccomp && ceiling != NetSetup::None)
    .then(|| super::seccomp::Filter::new(false))
    .flatten();
  Ok((
    Confined {
      nested,
      ceiling,
      abi: abi_n,
      refer: setup
        .read_write
        .iter()
        .filter(|p| p.is_dir())
        .cloned()
        .collect(),
      offline,
      pidns: AtomicBool::new(userns),
      waits: start_reaper(),
    },
    report,
  ))
}

/// The thread that reaps every child of the runner and hands the exits of
/// reapers to their waiters.
fn start_reaper() -> Arc<Mutex<Waits>> {
  let waits = Arc::new(Mutex::new(Waits::default()));
  let w = Arc::clone(&waits);
  std::thread::spawn(move || {
    loop {
      let mut status = 0;
      // SAFETY: waits for any child; status is a valid int.
      let pid = unsafe { libc::waitpid(-1, &mut status, 0) };
      if pid < 0 {
        // No children right now.
        std::thread::sleep(Duration::from_millis(20));
        continue;
      }
      let (code, signal) = if libc::WIFEXITED(status) {
        (Some(libc::WEXITSTATUS(status)), None)
      } else if libc::WIFSIGNALED(status) {
        (None, Some(libc::WTERMSIG(status)))
      } else {
        continue;
      };
      let done = {
        let mut w = w.lock().expect("waits");
        match w.pending.remove(&pid) {
          Some(done) => Some(done),
          None => {
            w.early.insert(pid, (code, signal));
            None
          }
        }
      };
      if let Some(done) = done {
        done(code, signal);
      }
    }
  });
  waits
}

/// A NUL-terminated string for the child, or an error for text with NUL.
fn cstr(text: &[u8], what: &str) -> Result<CString> {
  CString::new(text).map_err(|_| anyhow!("the {what} contains a NUL byte"))
}

/// Everything the cloned processes use, prepared before the clone: after
/// it they run only system calls.
struct Prepared {
  shell: CString,
  // The strings behind the pointer arrays below.
  _argv: Vec<CString>,
  _envp: Vec<CString>,
  /// NULL-terminated pointer arrays for execve.
  argv: Vec<*const libc::c_char>,
  envp: Vec<*const libc::c_char>,
  cwd: CString,
  /// The command's stdin: /dev/null, or a file holding its input.
  devnull: OwnedFd,
  out_w: OwnedFd,
  /// The command's stdout when it is kept apart from its stderr.
  stdout_w: Option<OwnedFd>,
  err_w: OwnedFd,
  nested: RawFd,
  /// The command's own domain, when its network is less than the
  /// runner's (`nested` is its descriptor).
  _domain: Option<OwnedFd>,
  /// The seccomp program a command without network installs (null: none).
  filter: *const super::seccomp::Fprog,
  pidns: bool,
  parent: libc::pid_t,
}

fn pipe() -> Result<(OwnedFd, OwnedFd)> {
  let mut fds = [0; 2];
  // SAFETY: fds is an array of two ints.
  if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC) } != 0 {
    return Err(std::io::Error::last_os_error()).context("cannot make a pipe");
  }
  // SAFETY: two new descriptors owned from here on.
  Ok(unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) })
}

/// A file without a name holding `bytes`, read from the start: a
/// command's stdin. A memory file (no path a command could open and
/// change), else a pipe the bytes are written into first (they must fit
/// its buffer: nothing reads it before the command starts).
fn input_file(bytes: &[u8]) -> Result<File> {
  use std::io::{Seek, Write};
  // SAFETY: a plain system call with a NUL-terminated name.
  let fd =
    unsafe { libc::memfd_create(c"chook-input".as_ptr(), libc::MFD_CLOEXEC) };
  if fd >= 0 {
    // SAFETY: a new descriptor owned from here on.
    let mut file = File::from(unsafe { OwnedFd::from_raw_fd(fd) });
    file
      .write_all(bytes)
      .context("cannot write a command's input")?;
    file
      .seek(std::io::SeekFrom::Start(0))
      .context("cannot write a command's input")?;
    return Ok(file);
  }
  if bytes.len() > 4096 {
    bail!("the command's input is too long for a pipe");
  }
  let (r, w) = pipe()?;
  let mut w = File::from(w);
  w.write_all(bytes)
    .context("cannot write a command's input")?;
  drop(w);
  Ok(File::from(r))
}

/// clone(2) as fork, optionally into a new pid namespace.
///
/// # Safety
/// In the child only async-signal-safe calls may follow.
unsafe fn clone_fork(newpid: bool) -> libc::pid_t {
  let mut flags = libc::SIGCHLD as libc::c_ulong;
  if newpid {
    flags |= libc::CLONE_NEWPID as libc::c_ulong;
  }
  // SAFETY: with no new stack the child continues on a copy of this
  // stack, like fork(2).
  unsafe {
    libc::syscall(libc::SYS_clone, flags, 0usize, 0usize, 0usize, 0usize)
      as libc::pid_t
  }
}

/// Reports `stage` and errno to the parent and exits.
///
/// # Safety
/// Async-signal-safe only.
unsafe fn fail(err_w: RawFd, stage: u8) -> ! {
  // SAFETY: errno location and write/_exit are async-signal-safe.
  unsafe {
    let errno = *libc::__errno_location();
    let mut msg = [0u8; 5];
    msg[0] = stage;
    msg[1..].copy_from_slice(&errno.to_ne_bytes());
    libc::write(err_w, msg.as_ptr().cast(), msg.len());
    libc::_exit(127)
  }
}

/// The reaper (see the module docs).
///
/// # Safety
/// Runs in the cloned child: async-signal-safe calls only.
unsafe fn reaper(p: &Prepared) -> ! {
  // SAFETY: system calls only, on values prepared before the clone.
  unsafe {
    let err_w = p.err_w.as_raw_fd();
    libc::setsid();
    libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL, 0, 0, 0);
    // Without a pid namespace the parent is visible: if it is gone
    // already, the death signal will never come.
    if !p.pidns && libc::getppid() != p.parent {
      libc::_exit(1);
    }
    libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0);
    if p.nested >= 0
      && libc::syscall(libc::SYS_landlock_restrict_self, p.nested, 0) != 0
    {
      fail(err_w, 1);
    }
    if !p.filter.is_null() && super::seccomp::apply(p.filter) != 0 {
      fail(err_w, 1);
    }
    for sig in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP, libc::SIGQUIT] {
      libc::signal(sig, libc::SIG_IGN);
    }
    if libc::chdir(p.cwd.as_ptr()) != 0 {
      fail(err_w, 2);
    }
    let shell = clone_fork(false);
    if shell < 0 {
      fail(err_w, 3);
    }
    if shell == 0 {
      for sig in [
        libc::SIGTERM,
        libc::SIGINT,
        libc::SIGHUP,
        libc::SIGQUIT,
        libc::SIGPIPE,
      ] {
        libc::signal(sig, libc::SIG_DFL);
      }
      let mut empty: libc::sigset_t = std::mem::zeroed();
      libc::sigemptyset(&mut empty);
      libc::sigprocmask(libc::SIG_SETMASK, &empty, std::ptr::null_mut());
      libc::dup2(p.devnull.as_raw_fd(), 0);
      let stdout = p.stdout_w.as_ref().unwrap_or(&p.out_w);
      libc::dup2(stdout.as_raw_fd(), 1);
      libc::dup2(p.out_w.as_raw_fd(), 2);
      libc::execve(p.shell.as_ptr(), p.argv.as_ptr(), p.envp.as_ptr());
      fail(err_w, 4);
    }
    libc::close(p.out_w.as_raw_fd());
    if let Some(w) = &p.stdout_w {
      libc::close(w.as_raw_fd());
    }
    libc::close(p.err_w.as_raw_fd());
    libc::close(p.devnull.as_raw_fd());
    loop {
      let mut status = 0;
      let r = libc::waitpid(-1, &mut status, 0);
      if r == shell {
        let code = if libc::WIFEXITED(status) {
          libc::WEXITSTATUS(status)
        } else if libc::WIFSIGNALED(status) {
          128 + libc::WTERMSIG(status)
        } else {
          1
        };
        libc::_exit(code);
      }
      if r < 0 && *libc::__errno_location() != libc::EINTR {
        libc::_exit(1);
      }
    }
  }
}

impl Confined {
  /// Starts `command` with the shell of `setup` in `cwd`. The returned
  /// file is the read end of its output (stdout and stderr; with `split`
  /// stderr only, and the second file is the read end of its stdout).
  /// `input` is what it reads on stdin (else /dev/null).
  pub fn spawn(
    &self,
    setup: &Setup,
    command: &str,
    cwd: &Path,
    input: Option<&[u8]>,
    split: bool,
  ) -> Result<(Proc, File, Option<File>)> {
    let Some((program, args)) = setup.shell.split_first() else {
      bail!("no shell is set");
    };
    let mut argv = vec![cstr(program.as_bytes(), "shell")?];
    let shown = Path::new(program)
      .file_name()
      .map(|n| n.as_bytes().to_vec())
      .unwrap_or_else(|| program.as_bytes().to_vec());
    argv[0] = cstr(&shown, "shell")?;
    for a in args {
      argv.push(cstr(a.as_bytes(), "shell argument")?);
    }
    argv.push(cstr(command.as_bytes(), "command")?);
    let envp: Vec<CString> = setup
      .env
      .iter()
      .map(|(k, v)| cstr(format!("{k}={v}").as_bytes(), "environment"))
      .collect::<Result<_>>()?;
    let mut env_ptrs: Vec<*const libc::c_char> =
      envp.iter().map(|c| c.as_ptr()).collect();
    env_ptrs.push(std::ptr::null());
    let mut argv_ptrs: Vec<*const libc::c_char> =
      argv.iter().map(|c| c.as_ptr()).collect();
    argv_ptrs.push(std::ptr::null());
    let devnull = match input {
      Some(bytes) => input_file(bytes)?,
      None => File::open("/dev/null").context("cannot open /dev/null")?,
    };
    let (out_r, out_w) = pipe()?;
    let (stdout_r, stdout_w) = if split {
      let (r, w) = pipe()?;
      (Some(File::from(r)), Some(w))
    } else {
      (None, None)
    };
    let (err_r, err_w) = pipe()?;
    // The command's network: `setup.network` (the runner sets it per
    // command), at most the runner's own.
    let net = &setup.network;
    if !net.within(&self.ceiling) {
      bail!("this command cannot be given that network here");
    }
    // Without Landlock (`abi` 0: switched off, or a kernel without it)
    // nothing limits the network, and there is no domain to nest: a
    // command's own network setting changes nothing.
    let domain = if *net == self.ceiling || self.abi == 0 {
      None
    } else {
      Some(self.command_domain(net)?)
    };
    let filter = match (&self.offline, net) {
      (Some(f), NetSetup::None) => f.fprog(),
      _ => std::ptr::null(),
    };
    let nested = match &domain {
      Some(d) => d.as_raw_fd(),
      None => self.nested.as_ref().map_or(-1, |f| f.as_raw_fd()),
    };
    let prepared = Prepared {
      shell: cstr(program.as_bytes(), "shell")?,
      _argv: argv,
      _envp: envp,
      argv: argv_ptrs,
      envp: env_ptrs,
      cwd: cstr(cwd.as_os_str().as_bytes(), "folder")?,
      devnull: devnull.into(),
      out_w,
      stdout_w,
      err_w,
      nested,
      _domain: domain,
      filter,
      pidns: self.pidns.load(Ordering::Relaxed),
      // SAFETY: a plain system call.
      parent: unsafe { libc::getpid() },
    };
    // SAFETY: the child runs only `reaper`, system calls on `prepared`.
    let mut pid = unsafe { clone_fork(prepared.pidns) };
    if pid < 0 && prepared.pidns {
      // No pid namespaces after all (a policy that allows user namespaces
      // without their rights): process groups from now on.
      self.pidns.store(false, Ordering::Relaxed);
      let prepared = Prepared {
        pidns: false,
        ..prepared
      };
      // SAFETY: as above.
      pid = unsafe { clone_fork(false) };
      if pid == 0 {
        // SAFETY: in the child.
        unsafe { reaper(&prepared) };
      }
      return self
        .after_clone(pid, prepared, out_r, err_r)
        .map(|(p, f)| (p, f, stdout_r));
    }
    if pid == 0 {
      // SAFETY: in the child.
      unsafe { reaper(&prepared) };
    }
    self
      .after_clone(pid, prepared, out_r, err_r)
      .map(|(p, f)| (p, f, stdout_r))
  }

  /// The Landlock domain of a command with less network than the
  /// runner: its TCP ports (none without network, from ABI 4), and what
  /// every nested domain needs (moving files within the project, the
  /// scoped signals and sockets from ABI 6).
  fn command_domain(&self, net: &NetSetup) -> Result<OwnedFd> {
    let mut ruleset = Ruleset::default().handle_access(AccessFs::Refer)?;
    let tcp = self.abi >= crate::lockdown::NET_ABI;
    if tcp {
      ruleset = ruleset.handle_access(AccessNet::from_all(ABI::V4))?;
    }
    if self.abi >= 6 {
      ruleset = ruleset.scope(Scope::Signal | Scope::AbstractUnixSocket)?;
    }
    let mut created = ruleset.create()?;
    if let (true, NetSetup::Ports(ports)) = (tcp, net) {
      for &port in ports {
        created =
          created.add_rule(NetPort::new(port, AccessNet::ConnectTcp))?;
      }
    }
    for path in &self.refer {
      if let Ok(fd) = PathFd::new(path) {
        created = created.add_rule(PathBeneath::new(fd, AccessFs::Refer))?;
      }
    }
    Option::<OwnedFd>::from(created)
      .ok_or_else(|| anyhow!("Landlock gave no domain for the command"))
  }

  fn after_clone(
    &self,
    pid: libc::pid_t,
    prepared: Prepared,
    out_r: OwnedFd,
    err_r: OwnedFd,
  ) -> Result<(Proc, File)> {
    if pid < 0 {
      return Err(std::io::Error::last_os_error())
        .context("cannot start the command");
    }
    // Our copies of the child's ends: the reads below end when the
    // children have closed theirs.
    drop(prepared);
    let mut err = File::from(err_r);
    let mut msg = [0u8; 5];
    let mut got = 0;
    while got < msg.len() {
      match std::io::Read::read(&mut err, &mut msg[got..]) {
        Ok(0) => break,
        Ok(n) => got += n,
        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
        Err(_) => break,
      }
    }
    if got == msg.len() {
      let errno = i32::from_ne_bytes(msg[1..].try_into().expect("4 bytes"));
      let what = match msg[0] {
        1 => "cannot enter the command's sandbox",
        2 => "cannot change to the folder",
        3 => "cannot start the shell's process",
        _ => "cannot run the shell",
      };
      return Err(anyhow!(
        "{what}: {}",
        std::io::Error::from_raw_os_error(errno)
      ));
    }
    Ok((Proc { pid }, File::from(out_r)))
  }

  /// Calls `done` with the exit code (or signal) once the reaper `pid`
  /// ends.
  pub fn watch(&self, proc: &Proc, done: Done) {
    let pid = proc.pid;
    let early = {
      let mut w = self.waits.lock().expect("waits");
      match w.early.remove(&pid) {
        Some(e) => Some(e),
        None => {
          w.pending.insert(pid, done);
          return;
        }
      }
    };
    if let Some((code, signal)) = early {
      done(code, signal);
    }
  }

  /// Kills every process that came back to the runner and is not the
  /// reaper of a running command (`live`).
  pub fn sweep(&self, live: &[u32]) {
    for _ in 0..20 {
      let children = children();
      let strays: Vec<i32> = children
        .into_iter()
        .filter(|p| !live.contains(&(*p as u32)))
        .collect();
      if strays.is_empty() {
        return;
      }
      for p in strays {
        // SAFETY: a plain kill of our own child.
        unsafe {
          libc::kill(p, libc::SIGKILL);
        }
      }
      std::thread::sleep(Duration::from_millis(10));
    }
  }
}

/// The runner's own child processes, from /proc.
fn children() -> Vec<i32> {
  let mut out = Vec::new();
  let Ok(tasks) = std::fs::read_dir("/proc/self/task") else {
    return out;
  };
  for task in tasks.flatten() {
    if let Ok(text) = std::fs::read_to_string(task.path().join("children")) {
      out.extend(
        text
          .split_whitespace()
          .filter_map(|p| p.parse::<i32>().ok()),
      );
    }
  }
  out
}
