//! The seccomp filter of the runner and its commands (Linux, x86-64 and
//! arm64). Landlock holds the files and TCP; this closes what Landlock
//! cannot hold on the kernels chook runs on:
//!
//! - **Unix sockets.** Landlock controls connecting to a named Unix socket
//!   only from ABI 9 (Linux 7.1). Without that, a command could talk to the
//!   session bus (and have systemd start a program outside the sandbox),
//!   the SSH or GnuPG agent, or a container daemon. So `socket(AF_UNIX)` is
//!   refused, and so is a datagram `socketpair`, which could send to a
//!   named socket. Stream socket pairs (pipes between a program and its
//!   children) still work.
//! - **The network without TCP.** With `network = "none"`, Internet
//!   sockets of any kind (UDP too) are refused. Other address families
//!   except netlink are always refused.
//! - **Ways around the filter or into the kernel**: new user namespaces
//!   (`clone`/`unshare` with `CLONE_NEWUSER`; `clone3`, whose flags a
//!   filter cannot read, answers "not implemented" and the C library falls
//!   back to `clone`), io_uring, kernel keyrings, BPF, perf events,
//!   userfaultfd, and system calls of another architecture (32-bit x86 on
//!   x86-64, the x32 ABI).
//!
//! The filter answers with an error (EACCES, EPERM or ENOSYS), never by
//! killing the process, so a program can report what it could not do.

#![allow(dead_code)]

/// Whether the filter can be built for this architecture.
pub fn supported() -> bool {
  arch().is_some()
}

const AF_UNIX: u32 = 1;
const AF_INET: u32 = 2;
const AF_INET6: u32 = 10;
const AF_NETLINK: u32 = 16;
const SOCK_DGRAM: u32 = 2;
const SOCK_TYPE_MASK: u32 = 0xf;
const CLONE_NEWUSER: u32 = 0x1000_0000;

const BPF_LD: u16 = 0x00;
const BPF_W: u16 = 0x00;
const BPF_ABS: u16 = 0x20;
const BPF_ALU: u16 = 0x04;
const BPF_AND: u16 = 0x50;
const BPF_JMP: u16 = 0x05;
const BPF_JEQ: u16 = 0x10;
const BPF_JGE: u16 = 0x30;
const BPF_JSET: u16 = 0x40;
const BPF_K: u16 = 0x00;
const BPF_RET: u16 = 0x06;

const RET_ALLOW: u32 = 0x7fff_0000;
const RET_ERRNO: u32 = 0x0005_0000;

/// Offsets in `struct seccomp_data`.
const NR: u32 = 0;
const ARCH: u32 = 4;
fn arg_low(n: u32) -> u32 {
  16 + 8 * n
}

struct Arch {
  audit: u32,
  socket: u32,
  socketpair: u32,
  clone: u32,
  unshare: u32,
  clone3: u32,
  /// io_uring_setup, _enter, _register.
  io_uring: [u32; 3],
  /// keyctl, add_key, request_key, bpf, perf_event_open, userfaultfd.
  refused: [u32; 6],
}

fn arch() -> Option<Arch> {
  if cfg!(target_arch = "x86_64") {
    Some(Arch {
      audit: 0xC000_003E,
      socket: 41,
      socketpair: 53,
      clone: 56,
      unshare: 272,
      clone3: 435,
      io_uring: [425, 426, 427],
      refused: [250, 248, 249, 321, 298, 323],
    })
  } else if cfg!(target_arch = "aarch64") {
    Some(Arch {
      audit: 0xC000_00B7,
      socket: 198,
      socketpair: 199,
      clone: 220,
      unshare: 97,
      clone3: 435,
      io_uring: [425, 426, 427],
      refused: [219, 217, 218, 280, 241, 282],
    })
  } else {
    None
  }
}

/// One BPF instruction (`struct sock_filter`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub struct Insn {
  code: u16,
  jt: u8,
  jf: u8,
  k: u32,
}

fn stmt(code: u16, k: u32) -> Insn {
  Insn {
    code,
    jt: 0,
    jf: 0,
    k,
  }
}

/// A program built with symbolic jump targets, resolved at the end.
struct Program {
  insns: Vec<Insn>,
  /// (instruction index, label of jt, label of jf).
  jumps: Vec<(usize, Option<&'static str>, Option<&'static str>)>,
  labels: Vec<(&'static str, usize)>,
}

impl Program {
  fn new() -> Program {
    Program {
      insns: Vec::new(),
      jumps: Vec::new(),
      labels: Vec::new(),
    }
  }

  fn push(&mut self, i: Insn) {
    self.insns.push(i);
  }

  fn load(&mut self, offset: u32) {
    self.push(stmt(BPF_LD | BPF_W | BPF_ABS, offset));
  }

  /// `if A <op> k goto jt else goto jf`; `None` is the next instruction.
  fn jump(
    &mut self,
    op: u16,
    k: u32,
    jt: Option<&'static str>,
    jf: Option<&'static str>,
  ) {
    self.jumps.push((self.insns.len(), jt, jf));
    self.push(Insn {
      code: BPF_JMP | op | BPF_K,
      jt: 0,
      jf: 0,
      k,
    });
  }

  fn label(&mut self, name: &'static str) {
    self.labels.push((name, self.insns.len()));
  }

  fn ret(&mut self, value: u32) {
    self.push(stmt(BPF_RET | BPF_K, value));
  }

  fn finish(mut self) -> Vec<Insn> {
    for (at, jt, jf) in std::mem::take(&mut self.jumps) {
      let target = |label: Option<&'static str>| -> u8 {
        let Some(label) = label else { return 0 };
        let to = self
          .labels
          .iter()
          .find(|(n, _)| *n == label)
          .map(|(_, i)| *i)
          .expect("known label");
        u8::try_from(to - at - 1).expect("a short jump")
      };
      self.insns[at].jt = target(jt);
      self.insns[at].jf = target(jf);
    }
    self.insns
  }
}

/// The filter. `inet`: Internet sockets are allowed (the network is not
/// switched off).
pub fn program(inet: bool) -> Option<Vec<Insn>> {
  let a = arch()?;
  let eacces = RET_ERRNO | libc_errno::EACCES;
  let eperm = RET_ERRNO | libc_errno::EPERM;
  let enosys = RET_ERRNO | libc_errno::ENOSYS;
  let mut p = Program::new();
  p.load(ARCH);
  p.jump(BPF_JEQ, a.audit, None, Some("enosys"));
  p.load(NR);
  if cfg!(target_arch = "x86_64") {
    // The x32 ABI: system call numbers with bit 30 set.
    p.jump(BPF_JGE, 0x4000_0000, Some("enosys"), None);
  }
  p.jump(BPF_JEQ, a.socket, Some("socket"), None);
  p.jump(BPF_JEQ, a.socketpair, Some("socketpair"), None);
  p.jump(BPF_JEQ, a.clone, Some("clone"), None);
  p.jump(BPF_JEQ, a.unshare, Some("clone"), None);
  p.jump(BPF_JEQ, a.clone3, Some("enosys"), None);
  for nr in a.io_uring {
    p.jump(BPF_JEQ, nr, Some("enosys"), None);
  }
  for nr in a.refused {
    p.jump(BPF_JEQ, nr, Some("eperm"), None);
  }
  p.ret(RET_ALLOW);
  // socket(family, type, protocol)
  p.label("socket");
  p.load(arg_low(0));
  p.jump(BPF_JEQ, AF_NETLINK, Some("allow"), None);
  if inet {
    p.jump(BPF_JEQ, AF_INET, Some("allow"), None);
    p.jump(BPF_JEQ, AF_INET6, Some("allow"), None);
  }
  p.ret(eacces);
  // socketpair(AF_UNIX, type, ...): no datagram pairs.
  p.label("socketpair");
  p.load(arg_low(1));
  p.push(stmt(BPF_ALU | BPF_AND | BPF_K, SOCK_TYPE_MASK));
  p.jump(BPF_JEQ, SOCK_DGRAM, Some("eacces"), Some("allow"));
  // clone(flags, ...) and unshare(flags): no new user namespace.
  p.label("clone");
  p.load(arg_low(0));
  p.jump(BPF_JSET, CLONE_NEWUSER, Some("eperm"), Some("allow"));
  p.label("allow");
  p.ret(RET_ALLOW);
  p.label("eacces");
  p.ret(eacces);
  p.label("eperm");
  p.ret(eperm);
  p.label("enosys");
  p.ret(enosys);
  Some(p.finish())
}

/// The errno values used, so that this compiles everywhere.
mod libc_errno {
  pub const EPERM: u32 = 1;
  pub const EACCES: u32 = 13;
  pub const ENOSYS: u32 = 38;
}

/// `struct sock_fprog`.
#[repr(C)]
pub struct Fprog {
  len: u16,
  filter: *const Insn,
}

/// A filter built ahead, for a process that installs it after a clone
/// (where nothing may be allocated): a command without network in a
/// runner with some.
pub struct Filter {
  _insns: Vec<Insn>,
  prog: Box<Fprog>,
}

// SAFETY: the program's pointer points into `_insns`, which the filter
// owns and never changes.
unsafe impl Send for Filter {}
unsafe impl Sync for Filter {}

impl Filter {
  /// The filter for `inet` (see [`program`]); `None` on architectures
  /// without one.
  pub fn new(inet: bool) -> Option<Filter> {
    let insns = program(inet)?;
    let prog = Box::new(Fprog {
      len: u16::try_from(insns.len()).expect("a short filter"),
      filter: insns.as_ptr(),
    });
    Some(Filter {
      _insns: insns,
      prog,
    })
  }

  /// What [`apply`] takes; valid as long as the filter lives.
  pub fn fprog(&self) -> *const Fprog {
    &*self.prog
  }
}

/// Installs the program `prog` points at on the calling thread (and what
/// it starts later). Async-signal-safe: one system call. Returns its
/// result (0, or -1 with errno set).
///
/// # Safety
/// `prog` must point at a valid program (see [`Filter::fprog`]), and
/// `no_new_privs` must be set.
#[cfg(target_os = "linux")]
pub unsafe fn apply(prog: *const Fprog) -> i32 {
  // SAFETY: as the caller promises; the kernel copies the filter.
  unsafe {
    libc::prctl(
      libc::PR_SET_SECCOMP,
      libc::SECCOMP_MODE_FILTER as libc::c_ulong,
      prog as libc::c_ulong,
      0,
      0,
    )
  }
}

/// Installs the filter on the calling thread and the threads and
/// processes it starts later; `no_new_privs` must be set already (Landlock
/// sets it).
#[cfg(target_os = "linux")]
pub fn install(inet: bool) -> std::io::Result<()> {
  let Some(insns) = program(inet) else {
    return Err(std::io::Error::other(
      "no seccomp filter for this architecture",
    ));
  };
  let prog = Fprog {
    len: u16::try_from(insns.len()).expect("a short filter"),
    filter: insns.as_ptr(),
  };
  // SAFETY: prog points at `insns`, which lives across the call; the
  // kernel copies the filter.
  let r = unsafe {
    libc::prctl(
      libc::PR_SET_SECCOMP,
      libc::SECCOMP_MODE_FILTER as libc::c_ulong,
      &prog as *const Fprog as libc::c_ulong,
      0,
      0,
    )
  };
  if r != 0 {
    return Err(std::io::Error::last_os_error());
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  /// Runs the filter on a fake `seccomp_data`.
  fn eval(prog: &[Insn], arch: u32, nr: u32, args: [u32; 6]) -> u32 {
    let mut data = [0u8; 64];
    data[0..4].copy_from_slice(&nr.to_le_bytes());
    data[4..8].copy_from_slice(&arch.to_le_bytes());
    for (i, a) in args.iter().enumerate() {
      let at = 16 + 8 * i;
      data[at..at + 4].copy_from_slice(&a.to_le_bytes());
    }
    let mut acc = 0u32;
    let mut pc = 0usize;
    loop {
      let i = prog[pc];
      match i.code {
        c if c == BPF_LD | BPF_W | BPF_ABS => {
          let k = i.k as usize;
          acc = u32::from_le_bytes(data[k..k + 4].try_into().unwrap());
        }
        c if c == BPF_ALU | BPF_AND | BPF_K => acc &= i.k,
        c if c & 0x07 == BPF_JMP => {
          let taken = match c & 0xf0 {
            BPF_JEQ => acc == i.k,
            BPF_JGE => acc >= i.k,
            BPF_JSET => acc & i.k != 0,
            _ => panic!("jump {c:x}"),
          };
          pc += usize::from(if taken { i.jt } else { i.jf });
        }
        c if c == BPF_RET | BPF_K => return i.k,
        c => panic!("op {c:x}"),
      }
      pc += 1;
    }
  }

  #[test]
  fn the_filter_refuses_what_it_should_and_nothing_else() {
    let Some(a) = arch() else { return };
    let errno = |e: u32| RET_ERRNO | e;
    for inet in [false, true] {
      let p = program(inet).unwrap();
      let call = |nr, args| eval(&p, a.audit, nr, args);
      assert_eq!(call(a.socket, [AF_UNIX, 1, 0, 0, 0, 0]), errno(13));
      assert_eq!(call(a.socket, [AF_NETLINK, 3, 0, 0, 0, 0]), RET_ALLOW);
      let inet_answer = if inet { RET_ALLOW } else { errno(13) };
      assert_eq!(call(a.socket, [AF_INET, 2, 0, 0, 0, 0]), inet_answer);
      assert_eq!(call(a.socket, [AF_INET6, 1, 0, 0, 0, 0]), inet_answer);
      assert_eq!(call(a.socket, [40, 1, 0, 0, 0, 0]), errno(13));
      // Stream pairs yes (with SOCK_CLOEXEC set), datagram pairs no.
      let cloexec = 0o2000000;
      assert_eq!(
        call(a.socketpair, [AF_UNIX, 1 | cloexec, 0, 0, 0, 0]),
        RET_ALLOW
      );
      assert_eq!(
        call(a.socketpair, [AF_UNIX, 2 | cloexec, 0, 0, 0, 0]),
        errno(13)
      );
      assert_eq!(call(a.clone, [0x11, 0, 0, 0, 0, 0]), RET_ALLOW);
      let newpid = 0x2000_0000;
      assert_eq!(call(a.clone, [newpid | 0x11, 0, 0, 0, 0, 0]), RET_ALLOW);
      assert_eq!(call(a.clone, [CLONE_NEWUSER, 0, 0, 0, 0, 0]), errno(1));
      assert_eq!(call(a.unshare, [CLONE_NEWUSER, 0, 0, 0, 0, 0]), errno(1));
      assert_eq!(call(a.clone3, [0; 6]), errno(38));
      assert_eq!(call(a.io_uring[0], [0; 6]), errno(38));
      assert_eq!(call(a.refused[0], [0; 6]), errno(1));
      // Ordinary calls, and other architectures.
      assert_eq!(call(0, [0; 6]), RET_ALLOW);
      assert_eq!(call(59, [0; 6]), RET_ALLOW);
      assert_eq!(eval(&p, 0x4000_0003, 102, [0; 6]), errno(38));
      if cfg!(target_arch = "x86_64") {
        assert_eq!(call(0x4000_0000 | 41, [1, 1, 0, 0, 0, 0]), errno(38));
      }
    }
  }
}
