//! Kernel-enforced confinement on Windows: chook runs in an AppContainer,
//! inside a job object. The counterpart of [`crate::lockdown`]'s Landlock.
//!
//! Windows cannot lock a running process in, as Landlock does; the fence
//! has to be there when the process starts. So where chook locks itself
//! on Linux, the unconfined process becomes a *warden* instead: it starts
//! the same program again, with the same command line, inside the fence,
//! waits for it and passes on its exit code. The confined copy runs the
//! same startup again, finds that it is inside ([`inside`]) and carries
//! on as the session; what it may no longer reach itself (the config
//! file, the key, a `key_cmd`, the piped question, the supervisor it
//! cannot start) the warden hands it through an inherited pipe (see
//! [`Carry`]).
//!
//! # The fence
//!
//! - An AppContainer process can open no file of the user's unless the
//!   file's access list names its AppContainer SID (or a capability it
//!   holds). The warden adds such an entry, inherited by everything
//!   below, to exactly the folders Landlock allows on Linux: the project,
//!   chook's data folder, the memory and the extra folders of
//!   `[sandbox]`; to chook's own program (read and execute); and, read
//!   only, to the user's themes and global instructions when they are not
//!   inside one of those. Windows' own system files stay readable, as
//!   for every AppContainer program.
//! - Entries naming the AppContainer SID with *deny* are ignored by
//!   Windows. So the config file and the key folder, which on Windows lie
//!   in the data folder, are *sealed* instead: their access lists stop
//!   inheriting from the folder (keeping exactly the entries they had),
//!   so a grant on the data folder never reaches them. See [`seal`].
//! - The job kills the confined process when the warden goes, allows
//!   only one process in it (so nothing can be started, as Landlock
//!   forbids executing anything) and no breaking away.
//! - Each session gets its own AppContainer profile, named
//!   `chook.<kind>.<pid>.<random>`, so that two sessions, or a session and
//!   its helpers, cannot reach each other's folders. Windows needs the
//!   profile registered to start a process in it; it also gives the
//!   process a temporary folder of its own. The warden deletes the
//!   profile and removes every entry it added when the session ends.
//!   What a crashed warden left behind is listed in a record per session
//!   in the `sandbox` folder next to the config file (sealed as well), and
//!   the next chook that starts removes it ([`cleanup_stale`]).
//! - The network: the capabilities `internetClient` and
//!   `privateNetworkClientServer`, so the provider, a proxy or a gateway
//!   in the local network can be reached. An AppContainer gets the
//!   network as a whole or not at all, so `network = "provider"` cannot
//!   be enforced. Connections to this computer (localhost, and its own
//!   addresses) are blocked for AppContainers unless an administrator
//!   exempts one; a provider there means the session cannot be confined.
//! - Under a window station that does not admit AppContainers (an ssh
//!   login, a service), the process cannot even load `user32.dll`; the
//!   warden then adds an entry for the session's SID to the window
//!   station and desktop too, and removes it again.
//!
//! The access lists are changed on every file below a folder, which
//! takes about 60 microseconds per file: a second for 20 000 files,
//! when the session starts and again when it ends. Whole home folders and
//! drives are therefore refused.

use std::ffi::{OsStr, OsString, c_void};
use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{
  AsRawHandle, FromRawHandle, OwnedHandle, RawHandle,
};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::{
  CloseHandle, ERROR_INVALID_PARAMETER, FILETIME, GetLastError,
  HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE, LocalFree, STILL_ACTIVE,
  SetHandleInformation, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::Authorization::{
  ConvertSidToStringSidW, ConvertStringSidToSidW, EXPLICIT_ACCESS_W,
  GRANT_ACCESS, GetNamedSecurityInfoW, GetSecurityInfo, NO_MULTIPLE_TRUSTEE,
  SE_FILE_OBJECT, SE_OBJECT_TYPE, SE_WINDOW_OBJECT, SetEntriesInAclW,
  SetNamedSecurityInfoW, SetSecurityInfo, TRUSTEE_IS_SID,
  TRUSTEE_IS_WELL_KNOWN_GROUP, TRUSTEE_W,
};
use windows_sys::Win32::Security::Isolation::{
  CreateAppContainerProfile, DeleteAppContainerProfile,
  DeriveAppContainerSidFromAppContainerName,
};
use windows_sys::Win32::Security::{
  ACE_HEADER, ACL, ACL_REVISION_DS, AddAce, DACL_SECURITY_INFORMATION,
  EqualSid, FreeSid, GetAce, GetSecurityDescriptorControl, GetTokenInformation,
  INHERITED_ACE, InitializeAcl, PROTECTED_DACL_SECURITY_INFORMATION,
  PSECURITY_DESCRIPTOR, PSID, SE_DACL_PROTECTED, SECURITY_CAPABILITIES,
  SID_AND_ATTRIBUTES, TOKEN_QUERY, TokenIsAppContainer,
  UNPROTECTED_DACL_SECURITY_INFORMATION,
};
use windows_sys::Win32::System::Console::{
  GetConsoleCP, SetConsoleCtrlHandler,
};
use windows_sys::Win32::System::Environment::GetCommandLineW;
use windows_sys::Win32::System::JobObjects::{
  AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
  JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
  JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_UILIMIT_DESKTOP,
  JOB_OBJECT_UILIMIT_DISPLAYSETTINGS, JOB_OBJECT_UILIMIT_EXITWINDOWS,
  JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS, JOBOBJECT_BASIC_UI_RESTRICTIONS,
  JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicUIRestrictions,
  JobObjectExtendedLimitInformation, SetInformationJobObject,
  TerminateJobObject,
};
use windows_sys::Win32::System::StationsAndDesktops::{
  GetProcessWindowStation, GetThreadDesktop,
};
use windows_sys::Win32::System::Threading::{
  CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT,
  CreateProcessW, DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT,
  GetCurrentProcess, GetCurrentThreadId, GetExitCodeProcess, GetProcessTimes,
  INFINITE, InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST,
  OpenProcess, OpenProcessToken, PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
  PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, PROCESS_INFORMATION,
  PROCESS_QUERY_LIMITED_INFORMATION, ResumeThread, STARTF_USESTDHANDLES,
  STARTUPINFOEXW, TerminateProcess, UpdateProcThreadAttribute,
  WaitForSingleObject,
};

use crate::lockdown::{Level, Net, Report, Rules};
use crate::supervisor::{Client, Confinement};

/// The environment variable that tells the confined copy which inherited
/// handle carries the [`Handoff`].
pub const HANDOFF_ENV: &str = "CHOOK_SANDBOX_HANDOFF";
/// Profile names start with this; nothing else is ever deleted.
const PROFILE_PREFIX: &str = "chook.";
/// The folder next to the config file that keeps the records.
const LEDGER_DIR: &str = "sandbox";
/// `internetClient` and `privateNetworkClientServer`.
const NETWORK_CAPABILITIES: [&str; 2] = ["S-1-15-3-1", "S-1-15-3-3"];
/// How long a warden waits for the supervisor after the session ended.
const SUPERVISOR_WAIT: Duration = Duration::from_secs(12);

// File access rights (winnt.h), spelled out to keep the features small.
const FILE_READ_DATA: u32 = 0x1;
const FILE_WRITE_DATA: u32 = 0x2;
const FILE_APPEND_DATA: u32 = 0x4;
const FILE_READ_EA: u32 = 0x8;
const FILE_WRITE_EA: u32 = 0x10;
const FILE_EXECUTE: u32 = 0x20;
const FILE_READ_ATTRIBUTES: u32 = 0x80;
const FILE_WRITE_ATTRIBUTES: u32 = 0x100;
const DELETE: u32 = 0x1_0000;
const READ_CONTROL: u32 = 0x2_0000;
const SYNCHRONIZE: u32 = 0x10_0000;
/// Reading files and listing folders.
const READ: u32 = FILE_READ_DATA
  | FILE_READ_EA
  | FILE_READ_ATTRIBUTES
  | READ_CONTROL
  | SYNCHRONIZE;
/// Everything but changing access lists or owners and executing (a
/// folder's traverse right is the same bit; the process may pass through
/// folders anyway). Creating, replacing, renaming and deleting included,
/// through each object's own delete right: a folder's right to delete
/// its children whatever their access lists would let the process
/// replace a sealed file.
const READ_WRITE: u32 = READ
  | FILE_WRITE_DATA
  | FILE_APPEND_DATA
  | FILE_WRITE_EA
  | FILE_WRITE_ATTRIBUTES
  | DELETE;
// Window station and desktop rights (winuser.h): enough to load
// user32.dll and use the clipboard; no hooks, no journal, no switching.
const WINSTA_ENUMDESKTOPS: u32 = 0x1;
const WINSTA_READATTRIBUTES: u32 = 0x2;
const WINSTA_ACCESSCLIPBOARD: u32 = 0x4;
const WINSTA_ACCESSGLOBALATOMS: u32 = 0x20;
const WINSTA_ENUMERATE: u32 = 0x100;
const DESKTOP_READOBJECTS: u32 = 0x1;
const DESKTOP_CREATEWINDOW: u32 = 0x2;
const DESKTOP_CREATEMENU: u32 = 0x4;
const DESKTOP_WRITEOBJECTS: u32 = 0x80;
const DESKTOP_ENUMERATE: u32 = 0x40;
const WINSTA_RIGHTS: u32 = WINSTA_ENUMDESKTOPS
  | WINSTA_READATTRIBUTES
  | WINSTA_ACCESSCLIPBOARD
  | WINSTA_ACCESSGLOBALATOMS
  | WINSTA_ENUMERATE
  | READ_CONTROL;
const DESKTOP_RIGHTS: u32 = DESKTOP_READOBJECTS
  | DESKTOP_CREATEWINDOW
  | DESKTOP_CREATEMENU
  | DESKTOP_WRITEOBJECTS
  | DESKTOP_ENUMERATE
  | READ_CONTROL;
/// `OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE`.
const INHERIT_ALL: u32 = 0x3;
/// `SE_GROUP_ENABLED`.
const GROUP_ENABLED: u32 = 0x4;
/// HRESULT_FROM_WIN32(ERROR_ALREADY_EXISTS).
const HR_ALREADY_EXISTS: i32 = 0x8007_00B7_u32 as i32;

/// What a granted path may be used for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Access {
  /// Read, create, change, rename and delete; not execute.
  ReadWrite,
  /// Read and list.
  ReadOnly,
  /// Read and execute: chook's own program, the toolchains of commands.
  Execute,
  /// Everything of `ReadWrite` and executing: the project, for commands.
  ReadWriteExecute,
}

impl Access {
  fn rights(self) -> u32 {
    match self {
      Access::ReadWrite => READ_WRITE,
      Access::ReadOnly => READ,
      Access::Execute => READ | FILE_EXECUTE,
      Access::ReadWriteExecute => READ_WRITE | FILE_EXECUTE,
    }
  }

  /// True when `self` allows everything `other` does.
  fn covers(self, other: Access) -> bool {
    self == other
      || (self == Access::ReadWrite && other == Access::ReadOnly)
      || (self == Access::Execute && other == Access::ReadOnly)
      || self == Access::ReadWriteExecute
  }
}

/// One path the confined process may use.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Grant {
  pub path: PathBuf,
  pub access: Access,
}

impl Grant {
  pub fn new(path: impl Into<PathBuf>, access: Access) -> Grant {
    Grant {
      path: path.into(),
      access,
    }
  }
}

// Small wrappers around the Windows API.

/// `s` as a NUL-terminated UTF-16 string.
fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
  s.as_ref().encode_wide().chain(Some(0)).collect()
}

/// The string at `p` (NUL-terminated UTF-16).
///
/// # Safety
/// `p` must point to a NUL-terminated UTF-16 string.
unsafe fn from_wide(p: *const u16) -> OsString {
  let mut n = 0;
  // SAFETY: the caller promises a terminated string.
  unsafe {
    while *p.add(n) != 0 {
      n += 1;
    }
    OsString::from_wide(std::slice::from_raw_parts(p, n))
  }
}

fn last_error(what: &str) -> anyhow::Error {
  anyhow!("{what}: {}", std::io::Error::last_os_error())
}

fn win32(what: &str, code: u32) -> Result<()> {
  if code == 0 {
    Ok(())
  } else {
    Err(anyhow!(
      "{what}: {}",
      std::io::Error::from_raw_os_error(code as i32)
    ))
  }
}

fn hresult(what: &str, hr: i32) -> Result<()> {
  if hr >= 0 {
    Ok(())
  } else {
    // FACILITY_WIN32 errors carry the Win32 code in the low word.
    let text = if (hr as u32) >> 16 == 0x8007 {
      std::io::Error::from_raw_os_error((hr as u32 & 0xFFFF) as i32).to_string()
    } else {
      format!("error {hr:#010x}")
    };
    Err(anyhow!("{what}: {text}"))
  }
}

/// A SID allocated by Windows, freed with the function that matches.
struct Sid {
  ptr: PSID,
  /// From `ConvertStringSidToSidW` (LocalFree) rather than from the
  /// AppContainer functions (FreeSid).
  local: bool,
}

impl Sid {
  fn parse(text: &str) -> Result<Sid> {
    let mut ptr: PSID = null_mut();
    // SAFETY: a valid string in, a SID out that we free in Drop.
    let ok = unsafe { ConvertStringSidToSidW(wide(text).as_ptr(), &mut ptr) };
    if ok == 0 {
      return Err(last_error(&format!("cannot read SID {text}")));
    }
    Ok(Sid { ptr, local: true })
  }

  /// The SID Windows derives from an AppContainer name.
  fn of_container(name: &str) -> Result<Sid> {
    let mut ptr: PSID = null_mut();
    // SAFETY: a valid name in, a SID out that we free in Drop.
    let hr = unsafe {
      DeriveAppContainerSidFromAppContainerName(wide(name).as_ptr(), &mut ptr)
    };
    hresult("cannot derive the AppContainer SID", hr)?;
    Ok(Sid { ptr, local: false })
  }

  fn text(&self) -> String {
    sid_text(self.ptr).unwrap_or_default()
  }
}

// SAFETY: the SID is plain memory owned by this value; nothing else frees
// or changes it.
unsafe impl Send for Sid {}

impl Drop for Sid {
  fn drop(&mut self) {
    // SAFETY: allocated by the function that matches the free.
    unsafe {
      if self.local {
        LocalFree(self.ptr);
      } else {
        FreeSid(self.ptr);
      }
    }
  }
}

/// A SID as text, `S-1-15-2-...`.
fn sid_text(sid: PSID) -> Option<String> {
  let mut p: *mut u16 = null_mut();
  // SAFETY: `sid` is valid; the string is freed right after copying.
  unsafe {
    if ConvertSidToStringSidW(sid, &mut p) == 0 {
      return None;
    }
    let text = from_wide(p).to_string_lossy().into_owned();
    LocalFree(p as *mut c_void);
    Some(text)
  }
}

/// True for AppContainer SIDs (`S-1-15-2-...`), including "all
/// application packages".
fn is_container_sid(sid: PSID) -> bool {
  sid_text(sid).is_some_and(|t| t.starts_with("S-1-15-2-"))
}

/// True when this process runs in an AppContainer.
pub fn inside() -> bool {
  static INSIDE: OnceLock<bool> = OnceLock::new();
  *INSIDE.get_or_init(|| {
    let mut token = null_mut();
    let mut value = 0u32;
    let mut len = 0u32;
    // SAFETY: querying our own token into a u32-sized buffer.
    unsafe {
      if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
        return false;
      }
      let ok = GetTokenInformation(
        token,
        TokenIsAppContainer,
        &mut value as *mut u32 as *mut c_void,
        4,
        &mut len,
      );
      CloseHandle(token);
      ok != 0 && value != 0
    }
  })
}

// Access lists.

/// The DACL of a file or folder, or of a window station or desktop.
struct Dacl {
  dacl: *mut ACL,
  sd: PSECURITY_DESCRIPTOR,
}

impl Dacl {
  fn of_path(path: &Path) -> Result<Dacl> {
    let mut d = Dacl {
      dacl: null_mut(),
      sd: null_mut(),
    };
    // SAFETY: valid path; the descriptor is freed in Drop.
    let code = unsafe {
      GetNamedSecurityInfoW(
        wide(path).as_ptr(),
        SE_FILE_OBJECT,
        DACL_SECURITY_INFORMATION,
        null_mut(),
        null_mut(),
        &mut d.dacl,
        null_mut(),
        &mut d.sd,
      )
    };
    win32(
      &format!("cannot read the access list of {}", path.display()),
      code,
    )?;
    Ok(d)
  }

  fn of_handle(handle: *mut c_void, kind: SE_OBJECT_TYPE) -> Result<Dacl> {
    let mut d = Dacl {
      dacl: null_mut(),
      sd: null_mut(),
    };
    // SAFETY: valid handle; the descriptor is freed in Drop.
    let code = unsafe {
      GetSecurityInfo(
        handle,
        kind,
        DACL_SECURITY_INFORMATION,
        null_mut(),
        null_mut(),
        &mut d.dacl,
        null_mut(),
        &mut d.sd,
      )
    };
    win32("cannot read the access list of the window station", code)?;
    Ok(d)
  }

  /// Whether the list stops inheriting from the parent.
  fn protected(&self) -> bool {
    let mut control = 0u16;
    let mut revision = 0u32;
    // SAFETY: a descriptor from GetNamedSecurityInfoW.
    unsafe {
      GetSecurityDescriptorControl(self.sd, &mut control, &mut revision);
    }
    control & SE_DACL_PROTECTED != 0
  }

  /// The protection flag to pass back when setting a new list, so that
  /// it stays as it is.
  fn protection(&self) -> u32 {
    if self.protected() {
      PROTECTED_DACL_SECURITY_INFORMATION
    } else {
      UNPROTECTED_DACL_SECURITY_INFORMATION
    }
  }

  /// A copy without the allow and deny entries `drop` picks (it gets the
  /// SID and whether the entry is inherited), with inherited entries
  /// turned explicit when `explicit` is set; and how many were dropped.
  fn filtered(
    &self,
    explicit: bool,
    drop: impl Fn(PSID, bool) -> bool,
  ) -> Result<(Vec<u8>, usize)> {
    if self.dacl.is_null() {
      bail!("the object has no access list");
    }
    // SAFETY: walking the ACEs of a valid ACL into a buffer of its size.
    unsafe {
      let size = (*self.dacl).AclSize as usize;
      let mut out = vec![0u8; size.max(8)];
      if InitializeAcl(
        out.as_mut_ptr() as *mut ACL,
        out.len() as u32,
        ACL_REVISION_DS,
      ) == 0
      {
        return Err(last_error("cannot build an access list"));
      }
      let mut dropped = 0;
      for i in 0..(*self.dacl).AceCount as u32 {
        let mut ace: *mut c_void = null_mut();
        if GetAce(self.dacl, i, &mut ace) == 0 {
          return Err(last_error("cannot read an access list entry"));
        }
        let header = &mut *(ace as *mut ACE_HEADER);
        let inherited = header.AceFlags as u32 & INHERITED_ACE != 0;
        // ACCESS_ALLOWED_ACE_TYPE and ACCESS_DENIED_ACE_TYPE keep the SID
        // after the header and the mask.
        if header.AceType <= 1 {
          let sid = (ace as *mut u8).add(8) as PSID;
          if drop(sid, inherited) {
            dropped += 1;
            continue;
          }
        }
        let flags = header.AceFlags;
        if explicit {
          header.AceFlags &= !(INHERITED_ACE as u8);
        }
        let added = AddAce(
          out.as_mut_ptr() as *mut ACL,
          ACL_REVISION_DS,
          u32::MAX,
          ace,
          header.AceSize as u32,
        );
        header.AceFlags = flags;
        if added == 0 {
          return Err(last_error("cannot build an access list"));
        }
      }
      Ok((out, dropped))
    }
  }

  /// A copy with an allow entry for `sid` added.
  fn with_grant(&self, sid: PSID, rights: u32, inherit: u32) -> Result<Acl> {
    let entry = EXPLICIT_ACCESS_W {
      grfAccessPermissions: rights,
      grfAccessMode: GRANT_ACCESS,
      grfInheritance: inherit,
      Trustee: TRUSTEE_W {
        pMultipleTrustee: null_mut(),
        MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
        TrusteeForm: TRUSTEE_IS_SID,
        TrusteeType: TRUSTEE_IS_WELL_KNOWN_GROUP,
        ptstrName: sid as *mut u16,
      },
    };
    let mut new: *mut ACL = null_mut();
    // SAFETY: one entry, the old list, a new list freed by Acl.
    let code = unsafe { SetEntriesInAclW(1, &entry, self.dacl, &mut new) };
    win32("cannot add to the access list", code)?;
    Ok(Acl(new))
  }
}

impl Drop for Dacl {
  fn drop(&mut self) {
    // SAFETY: the descriptor came from Get(Named)SecurityInfoW.
    unsafe { LocalFree(self.sd) };
  }
}

/// An ACL allocated by `SetEntriesInAclW`.
struct Acl(*mut ACL);

impl Drop for Acl {
  fn drop(&mut self) {
    // SAFETY: allocated with LocalAlloc by SetEntriesInAclW.
    unsafe { LocalFree(self.0 as *mut c_void) };
  }
}

/// Sets `acl` on `path`; Windows then lets everything below inherit
/// from it again, keeping each object's own explicit entries.
/// (`TreeSetNamedSecurityInfoW` would report progress, but it also copies
/// the inherited entries of the top folder into the explicit entries of
/// the objects right below it.)
fn set_tree(path: &Path, acl: *const ACL, protection: u32) -> Result<()> {
  let info = DACL_SECURITY_INFORMATION | protection;
  // SAFETY: valid path and ACL.
  let code = unsafe {
    SetNamedSecurityInfoW(
      wide(path).as_ptr(),
      SE_FILE_OBJECT,
      info,
      null_mut(),
      null_mut(),
      acl,
      null(),
    )
  };
  win32(
    &format!("cannot change the access list of {}", path.display()),
    code,
  )
}

/// Gives `sid` `access` to `path` and, for a folder, everything below.
fn grant(path: &Path, sid: PSID, access: Access) -> Result<()> {
  let dacl = Dacl::of_path(path)?;
  let inherit = if path.is_dir() { INHERIT_ALL } else { 0 };
  let acl = dacl.with_grant(sid, access.rights(), inherit)?;
  set_tree(path, acl.0, dacl.protection())
}

/// Removes the entries for `sid` from `path` and from what inherited them.
/// Runs over the whole tree even when `path` itself has none left, so that
/// a removal that was cut short is finished.
fn revoke(path: &Path, sid: PSID) -> Result<()> {
  let dacl = Dacl::of_path(path)?;
  // SAFETY: both SIDs are valid for the duration of the call.
  let (acl, _) = dacl.filtered(false, |s, inherited| {
    !inherited && unsafe { EqualSid(s, sid) != 0 }
  })?;
  set_tree(path, acl.as_ptr() as *const ACL, dacl.protection())
}

/// Number of entries for `sid` in the access list of `path`, inherited
/// ones included (for checks and tests).
pub fn entries_for(path: &Path, sid_string: &str) -> Result<usize> {
  let sid = Sid::parse(sid_string)?;
  let dacl = Dacl::of_path(path)?;
  // SAFETY: both SIDs are valid for the duration of the call.
  let (_, n) =
    dacl.filtered(false, |s, _| unsafe { EqualSid(s, sid.ptr) != 0 })?;
  Ok(n)
}

/// Makes the access list of `path` stop inheriting from its folder,
/// keeping the entries it has but none for an AppContainer, so that no
/// grant on a folder above can reach it. Done to chook's config file,
/// key folder and records, which on Windows lie in the data folder; harmless
/// otherwise, as nobody loses or gains access by it. A no-op when it is
/// sealed already.
pub fn seal(path: &Path) -> Result<()> {
  let dacl = Dacl::of_path(path)?;
  let (acl, dropped) = dacl.filtered(true, |s, _| is_container_sid(s))?;
  if dacl.protected() && dropped == 0 {
    return Ok(());
  }
  set_tree(
    path,
    acl.as_ptr() as *const ACL,
    PROTECTED_DACL_SECURITY_INFORMATION,
  )
}

/// The window station and desktop of this process.
fn window_objects() -> [(*mut c_void, u32); 2] {
  // SAFETY: both return handles that must not be closed; no arguments
  // beyond our own thread id.
  unsafe {
    [
      (GetProcessWindowStation(), WINSTA_RIGHTS),
      (GetThreadDesktop(GetCurrentThreadId()), DESKTOP_RIGHTS),
    ]
  }
}

/// Lets `sid` use this process's window station and desktop (`add`), or
/// removes that again.
fn window_access(sid: PSID, add: bool) -> Result<()> {
  for (handle, rights) in window_objects() {
    if handle.is_null() {
      continue;
    }
    let dacl = Dacl::of_handle(handle, SE_WINDOW_OBJECT)?;
    let code = if add {
      let acl = dacl.with_grant(sid, rights, 0)?;
      // SAFETY: valid handle and ACL.
      unsafe {
        SetSecurityInfo(
          handle,
          SE_WINDOW_OBJECT,
          DACL_SECURITY_INFORMATION,
          null_mut(),
          null_mut(),
          acl.0,
          null(),
        )
      }
    } else {
      // SAFETY: both SIDs are valid for the duration of the call.
      let (acl, dropped) =
        dacl.filtered(false, |s, _| unsafe { EqualSid(s, sid) != 0 })?;
      if dropped == 0 {
        continue;
      }
      // SAFETY: valid handle and ACL.
      unsafe {
        SetSecurityInfo(
          handle,
          SE_WINDOW_OBJECT,
          DACL_SECURITY_INFORMATION,
          null_mut(),
          null_mut(),
          acl.as_ptr() as *const ACL,
          null(),
        )
      }
    };
    win32("cannot change the window station's access list", code)?;
  }
  Ok(())
}

// Profiles.

fn create_profile(name: &str) -> Result<Sid> {
  let mut ptr: PSID = null_mut();
  let display = wide("chook sandbox");
  // SAFETY: valid strings, no capabilities, a SID out freed by Sid.
  let hr = unsafe {
    CreateAppContainerProfile(
      wide(name).as_ptr(),
      display.as_ptr(),
      display.as_ptr(),
      null(),
      0,
      &mut ptr,
    )
  };
  if hr == HR_ALREADY_EXISTS {
    return Sid::of_container(name);
  }
  hresult("cannot create the AppContainer profile", hr)?;
  Ok(Sid { ptr, local: false })
}

/// Deletes a profile chook made; a missing one is fine.
fn delete_profile(name: &str) -> Result<()> {
  if !name.starts_with(PROFILE_PREFIX) {
    bail!("not a chook profile: {name}");
  }
  // SAFETY: a valid name.
  let hr = unsafe { DeleteAppContainerProfile(wide(name).as_ptr()) };
  // Not found (0x80070002) means there is nothing left to delete.
  if hr == 0x8007_0002_u32 as i32 {
    return Ok(());
  }
  hresult("cannot delete the AppContainer profile", hr)
}

/// The folder Windows keeps for a profile (it holds the process's
/// temporary folder), for checks and tests.
pub fn profile_folder(name: &str) -> Option<PathBuf> {
  crate::paths::local_data_base().map(|d| d.join("Packages").join(name))
}

// Records of what was granted, so that a crash leaves nothing behind for
// long.

/// What one warden set up.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Record {
  profile: String,
  sid: String,
  /// The computer, for a data folder that roams between computers.
  computer: String,
  /// The warden: its process id and start time, to tell whether it still
  /// runs.
  pid: u32,
  started: u64,
  grants: Vec<Grant>,
  /// The window station and desktop got an entry too.
  window: bool,
}

/// The folder of the records: `sandbox` next to the config file, sealed.
fn ledger_dir() -> Result<PathBuf> {
  let config = crate::config::config_path()
    .context("this system has no config folder for the sandbox records")?;
  let dir = config
    .parent()
    .context("the config file has no folder")?
    .join(LEDGER_DIR);
  std::fs::create_dir_all(&dir)
    .with_context(|| format!("cannot create {}", dir.display()))?;
  seal(&dir)?;
  Ok(dir)
}

/// Holds the lock that keeps two chook processes from changing access
/// lists at the same time (a read-modify-write of the same list).
struct LedgerLock(File);

impl LedgerLock {
  fn take(dir: &Path) -> Result<LedgerLock> {
    let file = std::fs::OpenOptions::new()
      .create(true)
      .truncate(false)
      .write(true)
      .open(dir.join("lock"))
      .with_context(|| format!("cannot open {}", dir.display()))?;
    file.lock().context("cannot lock the sandbox records")?;
    Ok(LedgerLock(file))
  }
}

impl Drop for LedgerLock {
  fn drop(&mut self) {
    let _ = self.0.unlock();
  }
}

fn computer() -> String {
  std::env::var("COMPUTERNAME").unwrap_or_default()
}

fn filetime(t: FILETIME) -> u64 {
  ((t.dwHighDateTime as u64) << 32) | t.dwLowDateTime as u64
}

/// The start time of a process, from its handle.
fn start_time(process: *mut c_void) -> Option<u64> {
  let zero = FILETIME {
    dwLowDateTime: 0,
    dwHighDateTime: 0,
  };
  let (mut created, mut exited, mut kernel, mut user) =
    (zero, zero, zero, zero);
  // SAFETY: a process handle with query rights and four FILETIMEs.
  let ok = unsafe {
    GetProcessTimes(process, &mut created, &mut exited, &mut kernel, &mut user)
  };
  (ok != 0).then(|| filetime(created))
}

/// Whether the process `pid` that started at `started` still runs.
fn alive(pid: u32, started: u64) -> bool {
  // SAFETY: opening, querying and closing a process handle.
  unsafe {
    let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
    if handle.is_null() {
      // Gone; anything else (access denied) counts as alive.
      return GetLastError() != ERROR_INVALID_PARAMETER;
    }
    let mut code = 0u32;
    let running = GetExitCodeProcess(handle, &mut code) != 0
      && code == STILL_ACTIVE as u32
      && start_time(handle) == Some(started);
    CloseHandle(handle);
    running
  }
}

/// Removes everything `record` lists: entries, profile, record file.
/// Errors are collected; the record file stays when something failed, so
/// that the next start tries again.
fn undo(record: &Record, file: &Path) -> Vec<String> {
  let mut errors = Vec::new();
  match Sid::parse(&record.sid) {
    Ok(sid) => {
      for g in &record.grants {
        if g.path.exists()
          && let Err(e) = revoke(&g.path, sid.ptr)
        {
          errors.push(format!("{e:#}"));
        }
      }
      if record.window
        && let Err(e) = window_access(sid.ptr, false)
      {
        errors.push(format!("{e:#}"));
      }
    }
    Err(e) => errors.push(format!("{e:#}")),
  }
  if let Err(e) = delete_profile(&record.profile) {
    errors.push(format!("{e:#}"));
  }
  if errors.is_empty() {
    let _ = std::fs::remove_file(file);
  }
  errors
}

/// Removes what wardens that no longer run left behind (a crash, a
/// killed process, a closed window). Returns how many sessions were
/// cleaned up. Called by every warden before it starts and by the
/// supervisor after a helper ended.
pub fn cleanup_stale() -> Result<usize> {
  let dir = ledger_dir()?;
  let _lock = LedgerLock::take(&dir)?;
  let here = computer();
  let mut cleaned = 0;
  for entry in std::fs::read_dir(&dir)?.flatten() {
    let path = entry.path();
    if path.extension().is_none_or(|e| e != "json") {
      continue;
    }
    let Ok(text) = std::fs::read_to_string(&path) else {
      continue;
    };
    let Ok(record) = serde_json::from_str::<Record>(&text) else {
      continue;
    };
    if record.computer != here || alive(record.pid, record.started) {
      continue;
    }
    if undo(&record, &path).is_empty() {
      cleaned += 1;
    }
  }
  Ok(cleaned)
}

// Sessions.

/// An AppContainer profile with its grants, recorded in the ledger. Made
/// by the warden (and by tests); [`Session::close`] takes everything back.
pub struct Session {
  record: Record,
  sid: Sid,
  file: PathBuf,
  dir: PathBuf,
  /// How long granting took.
  pub elapsed: Duration,
}

/// Sorts out grants that another one covers already: one folder inside
/// another with at least the same access. A grant on a sealed path (or
/// below one) is never covered, since sealing cut it off from above.
pub fn plan_grants(mut grants: Vec<Grant>, sealed: &[PathBuf]) -> Vec<Grant> {
  grants.retain(|g| g.path.exists());
  let mut out: Vec<Grant> = Vec::new();
  for g in &grants {
    let cut_off = sealed.iter().any(|s| g.path.starts_with(s));
    let covered = !cut_off
      && grants.iter().any(|o| {
        o != g
          && o.access.covers(g.access)
          && g.path.starts_with(&o.path)
          && (o.path != g.path || o.access != g.access)
      });
    if !covered && !out.contains(g) {
      out.push(g.clone());
    }
  }
  out
}

/// One of chook's own files or folders to seal (see [`seal`]) when a
/// grant would reach it; created first if missing, so that the sandboxed
/// process cannot create it itself.
#[derive(Debug, Clone)]
pub struct Seal {
  pub path: PathBuf,
  pub folder: bool,
}

impl Seal {
  pub fn file(path: impl Into<PathBuf>) -> Seal {
    Seal {
      path: path.into(),
      folder: false,
    }
  }

  pub fn folder(path: impl Into<PathBuf>) -> Seal {
    Seal {
      path: path.into(),
      folder: true,
    }
  }

  /// Creates and seals it when one of `grants` reaches it; returns
  /// whether it did.
  fn apply(&self, grants: &[Grant]) -> Result<bool> {
    let reachable = grants.iter().any(|g| self.path.starts_with(&g.path));
    if !reachable {
      return Ok(false);
    }
    let created = if self.folder {
      std::fs::create_dir_all(&self.path)
    } else {
      std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&self.path)
        .map(drop)
    };
    created
      .with_context(|| format!("cannot create {}", self.path.display()))?;
    seal(&self.path)
      .with_context(|| format!("cannot seal {}", self.path.display()))?;
    Ok(true)
  }
}

impl Session {
  /// Creates a profile named after `kind`, records it and grants it
  /// `grants`. `seals` are chook's own files to seal first when a grant
  /// would reach them; a grant on one of them still applies, explicitly.
  /// On failure everything is undone.
  pub fn create(
    kind: &str,
    grants: &[Grant],
    seals: &[Seal],
  ) -> Result<Session> {
    let started = Instant::now();
    let dir = ledger_dir()?;
    let _lock = LedgerLock::take(&dir)?;
    let mut sealed = Vec::new();
    for s in seals {
      if s.apply(grants)? {
        sealed.push(s.path.clone());
      }
    }
    let grants = plan_grants(grants.to_vec(), &sealed);
    let nanos = std::time::SystemTime::now()
      .duration_since(std::time::UNIX_EPOCH)
      .map(|d| d.subsec_nanos())
      .unwrap_or(0);
    let pid = std::process::id();
    let profile = format!("{PROFILE_PREFIX}{kind}.{pid}.{nanos:08x}");
    // SAFETY: our own process pseudo handle.
    let me = start_time(unsafe { GetCurrentProcess() }).unwrap_or(0);
    let sid = Sid::of_container(&profile)?;
    let record = Record {
      profile: profile.clone(),
      sid: sid.text(),
      computer: computer(),
      pid,
      started: me,
      grants: grants.clone(),
      window: true,
    };
    // Written before anything changes, so that a crash in the middle is
    // cleaned up too.
    let file = dir.join(format!("{profile}.json"));
    std::fs::write(&file, serde_json::to_vec_pretty(&record)?)
      .with_context(|| format!("cannot write {}", file.display()))?;
    let mut session = Session {
      record,
      sid,
      file,
      dir: dir.clone(),
      elapsed: Duration::ZERO,
    };
    let result = (|| -> Result<()> {
      session.sid = create_profile(&profile)?;
      for g in &grants {
        grant(&g.path, session.sid.ptr, g.access)?;
      }
      window_access(session.sid.ptr, true)
    })();
    if let Err(e) = result {
      let errors = undo(&session.record, &session.file);
      return Err(match errors.first() {
        None => e,
        Some(more) => e.context(format!("(and undoing it: {more})")),
      });
    }
    session.elapsed = started.elapsed();
    Ok(session)
  }

  pub fn profile(&self) -> &str {
    &self.record.profile
  }

  pub fn sid(&self) -> String {
    self.record.sid.clone()
  }

  pub fn grants(&self) -> &[Grant] {
    &self.record.grants
  }

  /// Starts `exe` with `command_line` (the whole line, program name
  /// included) in the AppContainer and a new job. The process inherits
  /// this one's standard handles and environment, plus `env`, and the
  /// handles in `inherit` (made inheritable for the call).
  pub fn spawn(
    &self,
    exe: &Path,
    command_line: &OsStr,
    env: &[(OsString, OsString)],
    inherit: &[RawHandle],
  ) -> Result<Confined> {
    let mut env: Vec<(OsString, OsString)> = env.to_vec();
    // The profile's own temporary folder: the user's is out of reach.
    if let Some(temp) = profile_folder(self.profile()) {
      let temp = temp.join("AC").join("Temp");
      env.push(("TEMP".into(), temp.clone().into()));
      env.push(("TMP".into(), temp.into()));
    }
    spawn(&self.sid, exe, command_line, &env, inherit)
  }

  /// Starts `exe` like [`Session::spawn`], with what `options` says
  /// instead of the defaults: its own standard handles, only the given
  /// environment, no network, and a job that lets it start processes.
  pub fn spawn_with(
    &self,
    exe: &Path,
    command_line: &OsStr,
    options: &SpawnOptions,
  ) -> Result<Confined> {
    let mut env: Vec<(OsString, OsString)> = options.env.clone();
    if let Some(temp) = profile_folder(self.profile()) {
      let temp = temp.join("AC").join("Temp");
      env.push(("TEMP".into(), temp.clone().into()));
      env.push(("TMP".into(), temp.into()));
    }
    spawn_inner(&self.sid, exe, command_line, &env, options)
  }

  /// Takes back every grant, deletes the profile and the record.
  pub fn close(self) -> Result<()> {
    let _lock = LedgerLock::take(&self.dir)?;
    let errors = undo(&self.record, &self.file);
    if errors.is_empty() {
      Ok(())
    } else {
      bail!(
        "the sandbox of this session was not fully removed (chook tries \
         again when it starts next): {}",
        errors.join("; ")
      )
    }
  }

  /// Leaves everything in place as a crash would (for tests of
  /// [`cleanup_stale`]).
  pub fn abandon(self) {
    std::mem::forget(self);
  }
}

/// How [`Session::spawn_with`] starts a process.
#[derive(Default)]
pub struct SpawnOptions {
  /// Standard input, output and error (default: this process's).
  pub stdio: Option<[RawHandle; 3]>,
  /// More handles to inherit.
  pub inherit: Vec<RawHandle>,
  /// The environment: only these with `clean`, else this process's plus
  /// these.
  pub env: Vec<(OsString, OsString)>,
  pub clean: bool,
  /// The network capabilities (internet, local network).
  pub network: bool,
  /// The job lets the process start others (most [`TREE_PROCESSES`]),
  /// still without breaking away.
  pub tree: bool,
}

/// Most processes in a command runner's job.
pub const TREE_PROCESSES: u32 = 512;

/// A process running in an AppContainer and its job.
pub struct Confined {
  process: OwnedHandle,
  job: OwnedHandle,
  pub pid: u32,
}

impl Confined {
  /// Waits for the end and returns the exit code.
  pub fn wait(&self) -> u32 {
    self.wait_timeout(None).unwrap_or(1)
  }

  /// Waits at most `limit`; `None` when it still runs.
  pub fn wait_timeout(&self, limit: Option<Duration>) -> Option<u32> {
    let ms = limit
      .map_or(INFINITE, |d| d.as_millis().min(u32::MAX as u128 - 1) as u32);
    // SAFETY: a process handle we own.
    unsafe {
      match WaitForSingleObject(self.process.as_raw_handle(), ms) {
        WAIT_OBJECT_0 => {
          let mut code = 1u32;
          GetExitCodeProcess(self.process.as_raw_handle(), &mut code);
          Some(code)
        }
        WAIT_TIMEOUT => None,
        _ => Some(1),
      }
    }
  }

  /// Ends the process (and anything in its job).
  pub fn kill(&self) {
    // SAFETY: a job handle we own.
    unsafe { TerminateJobObject(self.job.as_raw_handle(), 1) };
  }
}

/// Quotes one argument the way the C runtime splits command lines.
pub fn quote_arg(arg: &OsStr) -> OsString {
  let text: Vec<u16> = arg.encode_wide().collect();
  let special =
    |c: &u16| *c == b' ' as u16 || *c == b'\t' as u16 || *c == b'"' as u16;
  if !text.is_empty() && !text.iter().any(special) {
    return arg.to_os_string();
  }
  let mut out: Vec<u16> = vec![b'"' as u16];
  let mut slashes = 0;
  for &c in &text {
    if c == b'\\' as u16 {
      slashes += 1;
      continue;
    }
    if c == b'"' as u16 {
      out.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2 + 1));
    } else {
      out.extend(std::iter::repeat_n(b'\\' as u16, slashes));
    }
    slashes = 0;
    out.push(c);
  }
  out.extend(std::iter::repeat_n(b'\\' as u16, slashes * 2));
  out.push(b'"' as u16);
  OsString::from_wide(&out)
}

/// This process's environment with `extra` set, as a sorted block for
/// `CreateProcessW`.
fn environment_block(extra: &[(OsString, OsString)]) -> Vec<u16> {
  environment_block_from(std::env::vars_os(), extra)
}

/// `base` with `extra` set, as a sorted block for `CreateProcessW`.
pub fn environment_block_from(
  base: impl Iterator<Item = (OsString, OsString)>,
  extra: &[(OsString, OsString)],
) -> Vec<u16> {
  let mut vars: Vec<(OsString, OsString)> = base
    .filter(|(k, _)| {
      !extra.iter().any(|(e, _)| {
        e.to_string_lossy()
          .eq_ignore_ascii_case(&k.to_string_lossy())
      })
    })
    .collect();
  vars.extend(extra.iter().cloned());
  vars.sort_by_key(|(k, _)| k.to_string_lossy().to_uppercase());
  let mut block = Vec::new();
  for (k, v) in vars {
    block.extend(k.encode_wide());
    block.push(b'=' as u16);
    block.extend(v.encode_wide());
    block.push(0);
  }
  block.push(0);
  block
}

/// The process attribute list, freed when dropped.
struct Attributes(Vec<u8>);

impl Attributes {
  fn new(count: u32) -> Result<Attributes> {
    let mut size = 0usize;
    // SAFETY: the first call only asks for the size.
    unsafe {
      InitializeProcThreadAttributeList(null_mut(), count, 0, &mut size)
    };
    let mut buf = vec![0u8; size];
    // SAFETY: a buffer of the size asked for.
    let ok = unsafe {
      InitializeProcThreadAttributeList(
        buf.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST,
        count,
        0,
        &mut size,
      )
    };
    if ok == 0 {
      return Err(last_error("cannot set up the process attributes"));
    }
    Ok(Attributes(buf))
  }

  fn list(&mut self) -> LPPROC_THREAD_ATTRIBUTE_LIST {
    self.0.as_mut_ptr() as LPPROC_THREAD_ATTRIBUTE_LIST
  }

  /// # Safety
  /// `value` must stay valid until the process is created.
  unsafe fn set(
    &mut self,
    key: u32,
    value: *const c_void,
    size: usize,
  ) -> Result<()> {
    // SAFETY: as promised by the caller.
    let ok = unsafe {
      UpdateProcThreadAttribute(
        self.list(),
        0,
        key as usize,
        value,
        size,
        null_mut(),
        null(),
      )
    };
    if ok == 0 {
      return Err(last_error("cannot set a process attribute"));
    }
    Ok(())
  }
}

impl Drop for Attributes {
  fn drop(&mut self) {
    // SAFETY: initialized in `new`.
    unsafe { DeleteProcThreadAttributeList(self.list()) };
  }
}

/// A job that kills what is in it when closed, without breaking away,
/// with at most `processes` processes in it.
pub fn job_with(processes: u32) -> Result<OwnedHandle> {
  // SAFETY: an anonymous job; the handle is owned from here on.
  let job = unsafe { CreateJobObjectW(null(), null()) };
  if job.is_null() {
    return Err(last_error("cannot create a job object"));
  }
  // SAFETY: a handle we just created.
  let job = unsafe { OwnedHandle::from_raw_handle(job) };
  // SAFETY: zeroed is a valid empty limit structure.
  let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION =
    unsafe { std::mem::zeroed() };
  // No breakaway flag: whatever runs in the job stays in it.
  limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
    | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
    | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
  limits.BasicLimitInformation.ActiveProcessLimit = processes;
  let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS {
    UIRestrictionsClass: JOB_OBJECT_UILIMIT_DESKTOP
      | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS
      | JOB_OBJECT_UILIMIT_EXITWINDOWS
      | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS,
  };
  // SAFETY: valid job handle and structures of the stated sizes.
  unsafe {
    if SetInformationJobObject(
      job.as_raw_handle(),
      JobObjectExtendedLimitInformation,
      &limits as *const _ as *const c_void,
      std::mem::size_of_val(&limits) as u32,
    ) == 0
    {
      return Err(last_error("cannot set the job's limits"));
    }
    if SetInformationJobObject(
      job.as_raw_handle(),
      JobObjectBasicUIRestrictions,
      &ui as *const _ as *const c_void,
      std::mem::size_of_val(&ui) as u32,
    ) == 0
    {
      return Err(last_error("cannot set the job's limits"));
    }
  }
  Ok(job)
}

/// A job for one command inside the runner's job (nested): it only
/// kills what is in it when it is ended or closed. The runner's job
/// around it keeps its limits (no breaking away, the most processes, the
/// UI restrictions) for everything in it; Windows refuses to nest a job
/// with UI restrictions of its own.
pub fn command_job() -> Result<OwnedHandle> {
  // SAFETY: an anonymous job; the handle is owned from here on.
  let job = unsafe { CreateJobObjectW(null(), null()) };
  if job.is_null() {
    return Err(last_error("cannot create a job object"));
  }
  // SAFETY: a handle we just created.
  let job = unsafe { OwnedHandle::from_raw_handle(job) };
  // SAFETY: zeroed is a valid empty limit structure.
  let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION =
    unsafe { std::mem::zeroed() };
  limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
  // SAFETY: valid job handle and a structure of the stated size.
  if unsafe {
    SetInformationJobObject(
      job.as_raw_handle(),
      JobObjectExtendedLimitInformation,
      &limits as *const _ as *const c_void,
      std::mem::size_of_val(&limits) as u32,
    )
  } == 0
  {
    return Err(last_error("cannot set the job's limits"));
  }
  Ok(job)
}

/// The standard handles of this process.
fn std_handles() -> [RawHandle; 3] {
  [
    std::io::stdin().as_raw_handle(),
    std::io::stdout().as_raw_handle(),
    std::io::stderr().as_raw_handle(),
  ]
}

fn usable(h: RawHandle) -> bool {
  !h.is_null() && h != INVALID_HANDLE_VALUE
}

fn spawn(
  sid: &Sid,
  exe: &Path,
  command_line: &OsStr,
  env: &[(OsString, OsString)],
  inherit: &[RawHandle],
) -> Result<Confined> {
  spawn_inner(
    sid,
    exe,
    command_line,
    env,
    &SpawnOptions {
      inherit: inherit.to_vec(),
      network: true,
      ..SpawnOptions::default()
    },
  )
}

fn spawn_inner(
  sid: &Sid,
  exe: &Path,
  command_line: &OsStr,
  env: &[(OsString, OsString)],
  options: &SpawnOptions,
) -> Result<Confined> {
  let inherit = &options.inherit[..];
  let caps: Vec<Sid> = if options.network {
    NETWORK_CAPABILITIES
      .iter()
      .map(|c| Sid::parse(c))
      .collect::<Result<_>>()?
  } else {
    Vec::new()
  };
  let mut cap_attrs: Vec<SID_AND_ATTRIBUTES> = caps
    .iter()
    .map(|c| SID_AND_ATTRIBUTES {
      Sid: c.ptr,
      Attributes: GROUP_ENABLED,
    })
    .collect();
  let capabilities = SECURITY_CAPABILITIES {
    AppContainerSid: sid.ptr,
    Capabilities: if cap_attrs.is_empty() {
      null_mut()
    } else {
      cap_attrs.as_mut_ptr()
    },
    CapabilityCount: cap_attrs.len() as u32,
    Reserved: 0,
  };
  // Only these handles are inherited, whatever else is inheritable.
  let stdio = options.stdio.unwrap_or_else(std_handles);
  let mut handles: Vec<RawHandle> = Vec::new();
  for &h in stdio.iter().chain(inherit) {
    if usable(h) && !handles.contains(&h) {
      handles.push(h);
    }
  }
  let mut flags_before = Vec::new();
  for &h in &handles {
    let mut flags = 0u32;
    // SAFETY: valid handles of this process.
    unsafe {
      windows_sys::Win32::Foundation::GetHandleInformation(h, &mut flags);
      SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
    }
    flags_before.push((h, flags & HANDLE_FLAG_INHERIT));
  }
  let restore = || {
    for &(h, flags) in &flags_before {
      // SAFETY: valid handles of this process.
      unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, flags) };
    }
  };
  let mut attrs = Attributes::new(2)?;
  // SAFETY: `capabilities`, `cap_attrs`, `caps` and `handles` live until
  // CreateProcessW returns.
  unsafe {
    attrs.set(
      PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES,
      &capabilities as *const _ as *const c_void,
      std::mem::size_of::<SECURITY_CAPABILITIES>(),
    )?;
    if !handles.is_empty() {
      attrs.set(
        PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
        handles.as_ptr() as *const c_void,
        handles.len() * std::mem::size_of::<RawHandle>(),
      )?;
    }
  }
  // SAFETY: zeroed is a valid empty STARTUPINFOEXW.
  let mut si: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
  si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
  si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
  si.StartupInfo.hStdInput = stdio[0];
  si.StartupInfo.hStdOutput = stdio[1];
  si.StartupInfo.hStdError = stdio[2];
  si.lpAttributeList = attrs.list();
  let mut line = wide(command_line);
  let block = if options.clean {
    environment_block_from(std::iter::empty(), env)
  } else {
    environment_block(env)
  };
  let mut flags = EXTENDED_STARTUPINFO_PRESENT
    | CREATE_SUSPENDED
    | CREATE_UNICODE_ENVIRONMENT;
  // Without a console of our own, a console program would get a new
  // window; with one, it shares ours.
  // SAFETY: no arguments.
  if unsafe { GetConsoleCP() } == 0 {
    flags |= CREATE_NO_WINDOW;
  }
  // The current folder with its abbreviated parts spelled out (see
  // crate::paths::long): the process could not do that itself.
  let cwd = std::env::current_dir()
    .ok()
    .map(|d| (crate::paths::long(&d), d))
    .filter(|(long, given)| long != given)
    .map(|(long, _)| wide(long));
  // SAFETY: zeroed is a valid empty PROCESS_INFORMATION.
  let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
  // SAFETY: all pointers are valid for the call; the command line buffer
  // is writable as CreateProcessW requires.
  let ok = unsafe {
    CreateProcessW(
      wide(exe).as_ptr(),
      line.as_mut_ptr(),
      null(),
      null(),
      1,
      flags,
      block.as_ptr() as *const c_void,
      cwd.as_ref().map_or(null(), |c| c.as_ptr()),
      &si.StartupInfo,
      &mut pi,
    )
  };
  let error = (ok == 0).then(|| last_error("cannot start the sandboxed chook"));
  restore();
  drop(attrs);
  if let Some(e) = error {
    return Err(e);
  }
  // SAFETY: handles from CreateProcessW, owned from here on.
  let (process, thread) = unsafe {
    (
      OwnedHandle::from_raw_handle(pi.hProcess),
      OwnedHandle::from_raw_handle(pi.hThread),
    )
  };
  let job = match job_with(if options.tree { TREE_PROCESSES } else { 1 }) {
    Ok(job) => job,
    Err(e) => {
      // SAFETY: our suspended child.
      unsafe { TerminateProcess(process.as_raw_handle(), 1) };
      return Err(e);
    }
  };
  // SAFETY: valid job and process handles.
  if unsafe {
    AssignProcessToJobObject(job.as_raw_handle(), process.as_raw_handle())
  } == 0
  {
    let e = last_error("cannot put the sandboxed chook in a job");
    // SAFETY: our suspended child.
    unsafe { TerminateProcess(process.as_raw_handle(), 1) };
    return Err(e);
  }
  // SAFETY: the suspended main thread of our child.
  unsafe { ResumeThread(thread.as_raw_handle()) };
  Ok(Confined {
    process,
    job,
    pid: pi.dwProcessId,
  })
}

/// Starts `exe` with `command_line` in `cwd`, with exactly the
/// environment `env`, the standard handles `stdio` (and no other handle
/// inherited), suspended; puts it into `job` and lets it run. The process
/// gets this process's token: inside an AppContainer, the same one. Its
/// handle and id.
pub fn start_in_job(
  exe: &Path,
  command_line: &OsStr,
  cwd: &Path,
  env: &[(OsString, OsString)],
  stdio: [RawHandle; 3],
  job: &OwnedHandle,
) -> Result<(OwnedHandle, u32)> {
  let mut handles: Vec<RawHandle> = Vec::new();
  for &h in &stdio {
    if usable(h) && !handles.contains(&h) {
      handles.push(h);
    }
  }
  let mut flags_before = Vec::new();
  for &h in &handles {
    let mut flags = 0u32;
    // SAFETY: valid handles of this process.
    unsafe {
      windows_sys::Win32::Foundation::GetHandleInformation(h, &mut flags);
      SetHandleInformation(h, HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT);
    }
    flags_before.push((h, flags & HANDLE_FLAG_INHERIT));
  }
  let restore = || {
    for &(h, flags) in &flags_before {
      // SAFETY: valid handles of this process.
      unsafe { SetHandleInformation(h, HANDLE_FLAG_INHERIT, flags) };
    }
  };
  let mut attrs = Attributes::new(1)?;
  // SAFETY: `handles` lives until CreateProcessW returns.
  unsafe {
    attrs.set(
      PROC_THREAD_ATTRIBUTE_HANDLE_LIST,
      handles.as_ptr() as *const c_void,
      handles.len() * std::mem::size_of::<RawHandle>(),
    )?;
  }
  // SAFETY: zeroed is a valid empty STARTUPINFOEXW.
  let mut si: STARTUPINFOEXW = unsafe { std::mem::zeroed() };
  si.StartupInfo.cb = std::mem::size_of::<STARTUPINFOEXW>() as u32;
  si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
  si.StartupInfo.hStdInput = stdio[0];
  si.StartupInfo.hStdOutput = stdio[1];
  si.StartupInfo.hStdError = stdio[2];
  si.lpAttributeList = attrs.list();
  let mut line = wide(command_line);
  let block = environment_block_from(std::iter::empty(), env);
  let flags = EXTENDED_STARTUPINFO_PRESENT
    | CREATE_SUSPENDED
    | CREATE_UNICODE_ENVIRONMENT
    | CREATE_NO_WINDOW;
  let dir = wide(cwd);
  // SAFETY: zeroed is a valid empty PROCESS_INFORMATION.
  let mut pi: PROCESS_INFORMATION = unsafe { std::mem::zeroed() };
  // SAFETY: all pointers are valid for the call; the command line buffer
  // is writable as CreateProcessW requires.
  let ok = unsafe {
    CreateProcessW(
      wide(exe).as_ptr(),
      line.as_mut_ptr(),
      null(),
      null(),
      1,
      flags,
      block.as_ptr() as *const c_void,
      dir.as_ptr(),
      &si.StartupInfo,
      &mut pi,
    )
  };
  let error = (ok == 0).then(|| last_error("cannot start the command"));
  restore();
  drop(attrs);
  if let Some(e) = error {
    return Err(e);
  }
  // SAFETY: handles from CreateProcessW, owned from here on.
  let (process, thread) = unsafe {
    (
      OwnedHandle::from_raw_handle(pi.hProcess),
      OwnedHandle::from_raw_handle(pi.hThread),
    )
  };
  // SAFETY: valid job and process handles.
  if unsafe {
    AssignProcessToJobObject(job.as_raw_handle(), process.as_raw_handle())
  } == 0
  {
    let e = last_error("cannot put the command in its job");
    // SAFETY: our suspended child.
    unsafe { TerminateProcess(process.as_raw_handle(), 1) };
    return Err(e);
  }
  // SAFETY: the suspended main thread of our child.
  unsafe { ResumeThread(thread.as_raw_handle()) };
  Ok((process, pi.dwProcessId))
}

/// Ends everything in `job`.
pub fn kill_job(job: &OwnedHandle) {
  // SAFETY: a job handle we own.
  unsafe { TerminateJobObject(job.as_raw_handle(), 1) };
}

/// Waits for `process` to end; its exit code.
pub fn wait_process(process: &OwnedHandle) -> u32 {
  let mut code = 1u32;
  // SAFETY: a process handle we own.
  unsafe {
    WaitForSingleObject(process.as_raw_handle(), INFINITE);
    GetExitCodeProcess(process.as_raw_handle(), &mut code);
  }
  code
}

// The command runner, started by the warden in an AppContainer of its own.

/// What the warden started for the commands.
pub struct RunnerStarted {
  /// Its AppContainer; [`Session::close`] takes it back.
  pub session: Session,
  pub child: Confined,
  /// The runner's stdin and stdout, for [`crate::run::commands::handed`].
  pub stdin: File,
  pub stdout: File,
  pub report: crate::run::wire::Report,
}

/// The environment variable that tells the runner its profile's name.
pub const RUN_PROFILE_ENV: &str = "CHOOK_RUN_PROFILE";

/// Starts the runner of the model's commands in an AppContainer of its
/// own (profile `chook.run.…`), opened to the folders of `setup` and
/// nothing of chook's: the project read, write and execute, the
/// toolchains read and execute, a few files read only; in a job that lets
/// it start the commands' processes, without breaking away; with network
/// capabilities only when the commands' network is on. Hands it `setup`
/// and waits for its report.
pub fn start_runner(
  setup: &crate::run::wire::Setup,
  seals: &[Seal],
) -> Result<RunnerStarted> {
  use crate::run::wire::{Message, NetSetup};
  let exe = std::env::current_exe().context("cannot find chook itself")?;
  let mut grants: Vec<Grant> = Vec::new();
  for p in &setup.read_write {
    grants.push(Grant::new(p, Access::ReadWriteExecute));
  }
  for p in &setup.exec {
    grants.push(Grant::new(p, Access::Execute));
  }
  for p in setup.read_only.iter().chain(&setup.write_files) {
    grants.push(Grant::new(p, Access::ReadOnly));
  }
  grants.push(Grant::new(&exe, Access::Execute));
  let session = Session::create("run", &grants, seals)?;
  let (in_r, mut in_w) = std::io::pipe().context("cannot create a pipe")?;
  let (mut out_r, out_w) = std::io::pipe().context("cannot create a pipe")?;
  let nul = File::options()
    .write(true)
    .open("NUL")
    .context("cannot open NUL")?;
  // Only the system's own variables: the runner needs nothing of the
  // session's (keys included), and commands get theirs from the setup.
  // Windows itself needs the profile folders to start a process in an
  // AppContainer (it moves them into the container's folder).
  let mut env: Vec<(OsString, OsString)> = [
    "SystemRoot",
    "windir",
    "SystemDrive",
    "ComSpec",
    "PATH",
    "PATHEXT",
    "OS",
    "PROCESSOR_ARCHITECTURE",
    "NUMBER_OF_PROCESSORS",
    "USERPROFILE",
    "LOCALAPPDATA",
    "APPDATA",
    "HOMEDRIVE",
    "HOMEPATH",
    "USERNAME",
    "USERDOMAIN",
    "COMPUTERNAME",
    "ProgramData",
    "ProgramFiles",
    "ProgramFiles(x86)",
    "CommonProgramFiles",
  ]
  .iter()
  .filter_map(|k| std::env::var_os(k).map(|v| (OsString::from(k), v)))
  .collect();
  env.push((RUN_PROFILE_ENV.into(), session.profile().into()));
  let options = SpawnOptions {
    stdio: Some([
      in_r.as_raw_handle(),
      out_w.as_raw_handle(),
      nul.as_raw_handle(),
    ]),
    inherit: Vec::new(),
    env,
    clean: true,
    network: setup.network != NetSetup::None,
    tree: true,
  };
  let mut line = quote_arg(exe.as_os_str());
  line.push(" ");
  line.push(crate::run::runner::ARG);
  let child = match session.spawn_with(&exe, &line, &options) {
    Ok(c) => c,
    Err(e) => {
      let _ = session.close();
      return Err(e);
    }
  };
  drop((in_r, out_w, nul));
  let fail = |child: Confined, session: Session, e: anyhow::Error| {
    child.kill();
    let _ = session.close();
    Err(e)
  };
  let text = serde_json::to_string(setup)? + "\n";
  if let Err(e) = in_w.write_all(text.as_bytes()).and_then(|_| in_w.flush()) {
    return fail(
      child,
      session,
      anyhow!("the command runner did not start: {e}"),
    );
  }
  // Byte by byte: nothing after the first line may be taken from the pipe.
  let mut answer = Vec::new();
  let mut byte = [0u8; 1];
  loop {
    match out_r.read(&mut byte) {
      Ok(1) if byte[0] == b'\n' => break,
      Ok(1) => answer.push(byte[0]),
      _ => {
        return fail(
          child,
          session,
          anyhow!("the command runner ended at once"),
        );
      }
    }
  }
  let report = match serde_json::from_slice::<Message>(&answer) {
    Ok(Message::Ready { report }) => report,
    Ok(Message::Error { message }) => {
      return fail(child, session, anyhow!(message));
    }
    _ => {
      return fail(
        child,
        session,
        anyhow!("the command runner answered something else"),
      );
    }
  };
  Ok(RunnerStarted {
    session,
    child,
    stdin: File::from(OwnedHandle::from(in_w)),
    stdout: File::from(OwnedHandle::from(out_r)),
    report,
  })
}

static RUNNER_TAKEN: Mutex<bool> = Mutex::new(false);

/// In the confined copy, once: the runner the warden started (its stdin,
/// stdout and report), or why it did not start; `None` when the warden
/// started none.
#[allow(clippy::type_complexity)]
pub fn take_runner()
-> Option<Result<(File, File, crate::run::wire::Report), String>> {
  let handoff = HANDOFF.get()?;
  let mut taken = RUNNER_TAKEN.lock().ok()?;
  if *taken {
    return None;
  }
  *taken = true;
  if let Some(why) = &handoff.runner_error {
    return Some(Err(why.clone()));
  }
  let (stdin, stdout, report) = handoff.runner.clone()?;
  // SAFETY: inherited pipe handles the warden passed for us alone.
  let files = unsafe {
    (
      File::from_raw_handle(stdin as usize as RawHandle),
      File::from_raw_handle(stdout as usize as RawHandle),
    )
  };
  Some(Ok((files.0, files.1, report)))
}

// The warden and the hand-off.

/// What the confined copy needs from the warden: the reasons it cannot
/// get it itself are in the module docs.
#[derive(Debug, Default, Serialize, Deserialize)]
struct Handoff {
  /// The config file and its text.
  config: Option<(PathBuf, String)>,
  /// The provider chosen and its key.
  provider: Option<(String, Option<String>)>,
  /// The provider the warden's settings choose when nothing names one
  /// (no `-p`, `$CHOOK_PROVIDER` or `default`): the first with a key it
  /// could see.
  #[serde(default)]
  auto_provider: Option<String>,
  /// Piped input, read by the warden.
  stdin: Option<String>,
  /// The supervisor's pipes (inherited handles) and the helpers'
  /// confinement it reported.
  supervisor: Option<(u64, u64, Confinement)>,
  /// The MCP host's pipes (inherited handles), when it runs.
  #[serde(default)]
  mcp: Option<(u64, u64)>,
  helpers_error: Option<String>,
  /// The command runner's pipes (inherited handles) and its report.
  #[serde(default)]
  runner: Option<(u64, u64, crate::run::wire::Report)>,
  /// Why there is no command runner.
  #[serde(default)]
  runner_error: Option<String>,
  /// For the startup line.
  detail: String,
  /// chook's data folder as the warden found it: Windows does not tell
  /// the sandboxed copy where the AppData folder is (the config file's
  /// path comes with `config`).
  #[serde(default)]
  data_dir: Option<PathBuf>,
  /// Paths spelled out and made canonical (see [`crate::paths::long`]).
  #[serde(default)]
  paths: crate::paths::Known,
}

static HANDOFF: OnceLock<Handoff> = OnceLock::new();
static SUPERVISOR_TAKEN: Mutex<bool> = Mutex::new(false);
static MCP_TAKEN: Mutex<bool> = Mutex::new(false);

/// The MCP host the warden started, once.
pub fn take_mcp_host() -> Option<crate::mcp::host::Process> {
  let handoff = HANDOFF.get()?;
  let mut taken = MCP_TAKEN.lock().ok()?;
  if *taken {
    return None;
  }
  *taken = true;
  let (stdin, stdout) = handoff.mcp?;
  // SAFETY: inherited pipe handles the warden passed for us alone.
  let (stdin, stdout) = unsafe {
    (
      File::from_raw_handle(stdin as usize as RawHandle),
      File::from_raw_handle(stdout as usize as RawHandle),
    )
  };
  Some(crate::mcp::host::Process::from_pipes(stdin, stdout))
}

/// In the confined copy: reads what the warden handed over. Call it
/// first thing in `main`, while there is a single thread. Does nothing
/// elsewhere.
pub fn receive_handoff() {
  let Some(value) = std::env::var_os(HANDOFF_ENV) else {
    return;
  };
  // SAFETY: still single-threaded (see above).
  unsafe { std::env::remove_var(HANDOFF_ENV) };
  if !inside() {
    return;
  }
  let Some(handle) = value.to_str().and_then(|v| v.parse::<usize>().ok())
  else {
    return;
  };
  // SAFETY: the warden passed this inherited pipe handle for us alone.
  let mut pipe = unsafe { File::from_raw_handle(handle as RawHandle) };
  let mut text = String::new();
  if pipe.read_to_string(&mut text).is_ok()
    && let Ok(mut handoff) = serde_json::from_str::<Handoff>(&text)
  {
    crate::paths::add_known(std::mem::take(&mut handoff.paths));
    let _ = HANDOFF.set(handoff);
  }
}

/// The config file's text as the warden read it, if `path` is the file it
/// read.
pub fn handed_config(path: &Path) -> Option<String> {
  let (p, text) = HANDOFF.get()?.config.as_ref()?;
  (p == path).then(|| text.clone())
}

/// The config file the warden read, in the sandboxed copy.
pub fn handed_config_path() -> Option<PathBuf> {
  Some(HANDOFF.get()?.config.as_ref()?.0.clone())
}

/// chook's data folder as the warden found it, in the sandboxed copy.
pub fn handed_data_dir() -> Option<PathBuf> {
  HANDOFF.get()?.data_dir.clone()
}

/// The key the warden got for `provider`.
pub fn handed_key(provider: &str) -> Option<Option<String>> {
  let (name, key) = HANDOFF.get()?.provider.as_ref()?;
  (name == provider).then(|| key.clone())
}

/// The provider the warden's settings choose when nothing names one.
/// The confined copy chooses again from the same settings, but cannot
/// see the keys the warden saw (stored keys, key files): without `-p`,
/// `$CHOOK_PROVIDER` or `default`, it takes this one.
pub fn handed_provider() -> Option<String> {
  HANDOFF.get()?.auto_provider.clone()
}

/// The piped input the warden read (`Some(None)`: there was none).
pub fn handed_stdin() -> Option<Option<String>> {
  HANDOFF.get().map(|h| h.stdin.clone())
}

/// The supervisor the warden started, once: the connection and the
/// helpers' confinement (or none), and why helpers are not available.
#[allow(clippy::type_complexity)]
pub fn take_supervisor()
-> Option<(Option<(Client, Confinement)>, Option<String>)> {
  let handoff = HANDOFF.get()?;
  let mut taken = SUPERVISOR_TAKEN.lock().ok()?;
  if *taken {
    return None;
  }
  *taken = true;
  let client = handoff.supervisor.as_ref().map(|&(stdin, stdout, conf)| {
    // SAFETY: inherited pipe handles the warden passed for us alone.
    let (stdin, stdout) = unsafe {
      (
        File::from_raw_handle(stdin as usize as RawHandle),
        File::from_raw_handle(stdout as usize as RawHandle),
      )
    };
    (Client::from_pipes(stdin, stdout), conf)
  });
  Some((client, handoff.helpers_error.clone()))
}

/// What the warden needs to hand to the confined copy, and to decide
/// whether it can confine at all.
#[derive(Default)]
pub struct Carry {
  /// `session`, `engine` or `helper`: part of the profile name.
  pub kind: &'static str,
  pub config: Option<(PathBuf, String)>,
  pub provider: String,
  pub key: Option<String>,
  /// What the settings choose when nothing names a provider (see
  /// [`handed_provider`]).
  pub auto_provider: Option<String>,
  pub provider_url: String,
  /// Proxy URLs from the environment.
  pub proxies: Vec<String>,
  pub stdin: Option<String>,
  pub supervisor: Option<std::sync::Arc<Mutex<Client>>>,
  pub confinement: Option<Confinement>,
  /// The MCP host's pipes, for the confined copy.
  pub mcp_host: Option<(usize, usize)>,
  pub helpers_error: Option<String>,
  /// chook's own files, sealed when a grant would reach them.
  pub seal: Vec<Seal>,
  /// Folders readable from inside when they exist (themes, the global
  /// instructions).
  pub read_only: Vec<PathBuf>,
  /// The command runner to start (see [`start_runner`]), or why there is
  /// none.
  pub run: Option<Result<crate::run::wire::Setup, String>>,
}

/// The host of `url` when it is this computer.
pub fn loopback_host(url: &str) -> Option<String> {
  let with_scheme = if url.contains("://") {
    url.to_string()
  } else {
    format!("http://{url}")
  };
  let parsed = reqwest::Url::parse(&with_scheme).ok()?;
  let host = parsed.host_str()?.to_string();
  let bare = host.trim_start_matches('[').trim_end_matches(']');
  let local = match bare.parse::<std::net::IpAddr>() {
    Ok(ip) => ip.is_loopback() || ip.is_unspecified(),
    Err(_) => {
      let lower = bare.to_ascii_lowercase();
      lower == "localhost" || lower.ends_with(".localhost")
    }
  };
  local.then_some(host)
}

/// The report of the confined copy.
fn inner_report(rules: &Rules) -> Report {
  let handoff = HANDOFF.get();
  Report {
    level: Level::Full,
    detail: handoff
      .map(|h| h.detail.clone())
      .unwrap_or_else(|| "started inside an AppContainer".into()),
    rules: rules.clone(),
    skipped: Vec::new(),
    network: network(rules),
  }
}

fn network(rules: &Rules) -> Net {
  match &rules.connect {
    None => Net::Any,
    Some(_) => {
      Net::Unavailable(crate::lockdown::network_support().unwrap_or_default())
    }
  }
}

/// A report for a session that could not be confined.
fn not_enforced(rules: &Rules, why: String) -> Report {
  Report {
    level: Level::NotEnforced,
    detail: format!("{why}; chook's path checks still apply"),
    rules: rules.clone(),
    skipped: Vec::new(),
    network: match rules.connect {
      None => Net::Any,
      Some(_) => Net::Unavailable("not restricted".into()),
    },
  }
}

/// Why this session cannot be confined, before anything is changed.
fn refusal(rules: &Rules, carry: &Carry) -> Option<String> {
  for url in std::iter::once(&carry.provider_url).chain(&carry.proxies) {
    if let Some(host) = loopback_host(url) {
      return Some(format!(
        "{host} is this computer, and Windows does not let programs in an \
         AppContainer connect to it"
      ));
    }
  }
  if let Some(root) = rules.read_write.first()
    && let Some(what) = crate::settings::broad_root(root)
  {
    return Some(format!(
      "the folder is {what}; giving the sandbox all of it would change \
       the access list of every file in it"
    ));
  }
  None
}

/// The confined copy's state, for the console handler of the warden.
struct Warden {
  session: Option<Session>,
  child: Option<Confined>,
  /// The command runner's AppContainer and process.
  run_session: Option<Session>,
  runner: Option<Confined>,
}

static WARDEN: Mutex<Option<Warden>> = Mutex::new(None);

/// Ctrl+C and Ctrl+Break are for the confined copy, which gets them too;
/// a closed window or logoff ends it and takes the sandbox back.
unsafe extern "system" fn on_console_event(kind: u32) -> i32 {
  // CTRL_C_EVENT, CTRL_BREAK_EVENT.
  if kind <= 1 {
    return 1;
  }
  end_scratch();
  finish_warden();
  0
}

/// Removes this process's temporary folder and what the confined copy
/// left of its own (see [`crate::scratch`]); before the grants go, so
/// that taking them back has fewer files to visit.
fn end_scratch() {
  crate::scratch::cleanup();
  if let Some(data) = crate::config::data_dir() {
    crate::scratch::sweep(&data);
  }
}

/// Ends the confined copy if it still runs and takes everything back.
fn finish_warden() {
  let Ok(mut slot) = WARDEN.lock() else { return };
  let Some(warden) = slot.as_mut() else { return };
  // The child's handle stays open: the main thread may be waiting on it.
  if let Some(child) = &warden.child
    && child.wait_timeout(Some(Duration::ZERO)).is_none()
  {
    child.kill();
  }
  if let Some(runner) = warden.runner.take() {
    runner.kill();
    runner.wait_timeout(Some(Duration::from_secs(5)));
  }
  for session in [warden.session.take(), warden.run_session.take()]
    .into_iter()
    .flatten()
  {
    if let Err(e) = session.close() {
      eprintln!("chook: {e:#}");
    }
  }
}

/// The confinement step of a session (where Linux applies Landlock): in
/// the confined copy, the report; otherwise this process becomes the
/// warden and does not return unless the session cannot be confined, in
/// which case the report says why and the session goes on with the path
/// checks only.
pub fn confine(rules: &Rules, carry: Carry) -> Result<Report> {
  if inside() {
    return Ok(inner_report(rules));
  }
  if let Some(why) = refusal(rules, &carry) {
    return Ok(not_enforced(rules, why));
  }
  if let Err(e) = cleanup_stale() {
    return Ok(not_enforced(rules, format!("{e:#}")));
  }
  let exe = std::env::current_exe().context("cannot find chook itself")?;
  let mut grants: Vec<Grant> = rules
    .read_write
    .iter()
    .map(|p| Grant::new(p, Access::ReadWrite))
    .chain(
      rules
        .read_only
        .iter()
        .map(|p| Grant::new(p, Access::ReadOnly)),
    )
    .chain(
      carry
        .read_only
        .iter()
        .map(|p| Grant::new(p, Access::ReadOnly)),
    )
    .collect();
  grants.push(Grant::new(&exe, Access::Execute));
  let session = match Session::create(carry.kind, &grants, &carry.seal) {
    Ok(s) => s,
    Err(e) => return Ok(not_enforced(rules, format!("{e:#}"))),
  };
  let folders = session
    .grants()
    .iter()
    .filter(|g| g.access != Access::Execute && g.path.is_dir())
    .count();
  let mut detail = format!(
    "profile {}, {folders} folder{}",
    session.profile(),
    if folders == 1 { "" } else { "s" }
  );
  if session.elapsed > Duration::from_secs(1) {
    detail.push_str(&format!(
      "; preparing the folders took {:.1} s",
      session.elapsed.as_secs_f32()
    ));
  }
  let pipes = carry
    .supervisor
    .as_ref()
    .and_then(|c| c.lock().ok()?.pipes());
  let (runner, runner_error) = match &carry.run {
    None => (None, None),
    Some(Err(why)) => (None, Some(why.clone())),
    Some(Ok(setup)) => match start_runner(setup, &carry.seal) {
      Ok(r) => (Some(r), None),
      Err(e) => (
        None,
        Some(format!("the command sandbox could not be set up: {e:#}")),
      ),
    },
  };
  // Spelled out here, so that the long forms handed over include the
  // current folder (the copy starts in it, see `spawn_inner`) and the
  // folders the copy finds in its environment.
  if let Ok(cwd) = std::env::current_dir() {
    crate::paths::long(&cwd);
  }
  for var in [
    "TEMP",
    "TMP",
    "USERPROFILE",
    "APPDATA",
    "LOCALAPPDATA",
    crate::config::CONFIG_ENV,
    crate::config::DATA_DIR_ENV,
  ] {
    if let Some(value) = std::env::var_os(var).filter(|v| !v.is_empty()) {
      crate::paths::long(Path::new(&value));
    }
  }
  let handoff = Handoff {
    config: carry.config,
    provider: Some((carry.provider, carry.key)),
    auto_provider: carry.auto_provider,
    stdin: carry.stdin,
    supervisor: pipes
      .zip(carry.confinement)
      .map(|((i, o), conf)| (i as u64, o as u64, conf)),
    mcp: carry.mcp_host.map(|(i, o)| (i as u64, o as u64)),
    helpers_error: carry.helpers_error,
    runner: runner.as_ref().map(|r| {
      (
        r.stdin.as_raw_handle() as u64,
        r.stdout.as_raw_handle() as u64,
        r.report.clone(),
      )
    }),
    runner_error,
    detail,
    data_dir: crate::config::data_dir(),
    paths: crate::paths::known(),
  };
  let (reader, mut writer) = std::io::pipe().context("cannot create a pipe")?;
  let mut inherit = vec![reader.as_raw_handle()];
  if let Some((i, o)) = pipes {
    inherit.extend([i as RawHandle, o as RawHandle]);
  }
  if let Some((i, o)) = carry.mcp_host {
    inherit.extend([i as RawHandle, o as RawHandle]);
  }
  if let Some(r) = &runner {
    inherit.extend([r.stdin.as_raw_handle(), r.stdout.as_raw_handle()]);
  }
  // SAFETY: no arguments; the line stays valid for the process' life.
  let command_line = unsafe { from_wide(GetCommandLineW()) };
  let env = [(
    OsString::from(HANDOFF_ENV),
    OsString::from(format!("{}", reader.as_raw_handle() as usize)),
  )];
  let child = match session.spawn(&exe, &command_line, &env, &inherit) {
    Ok(child) => child,
    Err(e) => {
      let why = format!("{e:#}");
      let _ = session.close();
      if let Some(r) = runner {
        r.child.kill();
        let _ = r.session.close();
      }
      return Ok(not_enforced(rules, why));
    }
  };
  drop(reader);
  // The runner's pipes belong to the confined copy now: once it ends, the
  // runner sees them close and stops.
  let (run_session, runner_child) = match runner {
    Some(r) => {
      drop((r.stdin, r.stdout));
      (Some(r.session), Some(r.child))
    }
    None => (None, None),
  };
  // From here on this process only waits and cleans up.
  *WARDEN.lock().unwrap() = Some(Warden {
    session: Some(session),
    child: Some(child),
    run_session,
    runner: runner_child,
  });
  // SAFETY: a handler with the right signature, for the process' life.
  unsafe { SetConsoleCtrlHandler(Some(on_console_event), 1) };
  // The supervisor's pipes belong to the confined copy now: once it ends,
  // the supervisor sees them close and stops.
  if let Some(client) = &carry.supervisor
    && let Ok(mut c) = client.lock()
  {
    c.release_pipes();
  }
  // A failed write means the copy ended early; its exit code tells.
  let text = serde_json::to_string(&handoff)?;
  let _ = writer.write_all(text.as_bytes());
  drop(writer);
  let code = {
    // Wait without holding the lock, so that the console handler can
    // take over.
    let process = WARDEN.lock().unwrap().as_ref().and_then(|w| {
      w.child.as_ref().map(|c| c.process.as_raw_handle() as usize)
    });
    let mut code = 1u32;
    if let Some(p) = process {
      // SAFETY: the handle stays open while the warden state holds it.
      unsafe {
        WaitForSingleObject(p as RawHandle, INFINITE);
        GetExitCodeProcess(p as RawHandle, &mut code);
      }
    }
    code
  };
  if let Some(client) = &carry.supervisor
    && let Ok(mut c) = client.lock()
  {
    c.wait_exit(SUPERVISOR_WAIT);
  }
  end_scratch();
  finish_warden();
  std::process::exit(code as i32);
}
