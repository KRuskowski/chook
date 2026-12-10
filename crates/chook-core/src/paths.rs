//! Canonical paths in the form other programs and people expect.
//!
//! On Windows `std::fs::canonicalize` returns verbatim paths such as
//! `\\?\D:\src\app`. git cannot work in them ("could not create work tree
//! dir ...: Invalid argument"), so helpers could not get their clone, and
//! they look odd in every message. [`canonical`] gives the ordinary form
//! wherever it names the same file. Everything in chook that compares
//! canonical paths takes them from here, so both sides of a comparison
//! always have the same form.

use std::io;
use std::path::{Path, PathBuf};

/// The user's home folder, which `~` stands for. On Windows
/// `USERPROFILE`, as Windows itself takes it for the AppData folders
/// that chook's config and data live in (`dirs::home_dir` asks the
/// registry instead, so with `USERPROFILE` set elsewhere `~` and the data
/// folder were in two different homes), spelled out (see [`long`]);
/// without it, and elsewhere, `dirs::home_dir` (`HOME` on Unix).
pub fn home_dir() -> Option<PathBuf> {
  #[cfg(windows)]
  if let Some(home) = std::env::var_os("USERPROFILE").filter(|h| !h.is_empty())
  {
    return Some(long(Path::new(&home)));
  }
  dirs::home_dir().map(|h| long(&h))
}

/// The folder for settings (`dirs::config_dir`). On Windows the roaming
/// AppData folder; when Windows does not say where that is (it does not
/// inside chook's sandbox), `%APPDATA%`, else `AppData\Roaming` in the
/// home folder.
pub fn config_base() -> Option<PathBuf> {
  if cfg!(windows) {
    windows_folder(dirs::config_dir(), "APPDATA", r"AppData\Roaming")
  } else {
    dirs::config_dir()
  }
}

/// The folder for data (`dirs::data_dir`). On Windows the roaming
/// AppData folder, found as for [`config_base`].
pub fn data_base() -> Option<PathBuf> {
  if cfg!(windows) {
    windows_folder(dirs::data_dir(), "APPDATA", r"AppData\Roaming")
  } else {
    dirs::data_dir()
  }
}

/// The folder for data that stays on this computer
/// (`dirs::data_local_dir`). On Windows the local AppData folder, else
/// `%LOCALAPPDATA%`, else `AppData\Local` in the home folder.
pub fn local_data_base() -> Option<PathBuf> {
  if cfg!(windows) {
    windows_folder(dirs::data_local_dir(), "LOCALAPPDATA", r"AppData\Local")
  } else {
    dirs::data_local_dir()
  }
}

fn windows_folder(
  known: Option<PathBuf>,
  var: &str,
  in_home: &str,
) -> Option<PathBuf> {
  folder_or(
    known,
    std::env::var_os(var).map(PathBuf::from),
    home_dir(),
    in_home,
  )
}

/// `known` if Windows said where the folder is, else the variable's
/// value if it is an absolute path, else `in_home` in the home folder.
fn folder_or(
  known: Option<PathBuf>,
  var: Option<PathBuf>,
  home: Option<PathBuf>,
  in_home: &str,
) -> Option<PathBuf> {
  known
    .or_else(|| var.filter(|v| v.is_absolute()))
    .or_else(|| home.map(|h| h.join(in_home)))
}

/// `std::fs::canonicalize`, on Windows without the verbatim prefix where
/// the path names the same file without it, and with abbreviated parts
/// spelled out first (see [`long`]). Elsewhere exactly
/// `std::fs::canonicalize`.
///
/// On Windows, in chook's sandbox, a path that the unconfined chook made
/// canonical before it started the sandbox is that again when Windows
/// refuses: the sandboxed copy repeats the same startup, and the folders
/// it was given must not fail there for a name it cannot look up. Any
/// other absolute path without abbreviated parts is then taken as it is:
/// the sandbox itself still decides what can be opened.
pub fn canonical(path: impl AsRef<Path>) -> io::Result<PathBuf> {
  #[cfg(windows)]
  let given = long(path.as_ref());
  #[cfg(windows)]
  let path = &given;
  let path = match std::fs::canonicalize(path) {
    Ok(p) => p,
    #[cfg(windows)]
    Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
      return known_canonical(&given)
        .or_else(|| refused_as_given(&given))
        .ok_or(e);
    }
    Err(e) => return Err(e),
  };
  #[cfg(windows)]
  let path = path
    .to_str()
    .and_then(simplified)
    .map(PathBuf::from)
    .unwrap_or(path);
  #[cfg(windows)]
  remember_canonical(&given, &path);
  Ok(path)
}

/// Paths this process has spelled out or made canonical, which the
/// sandboxed copy cannot always do itself (see [`long`] and
/// [`canonical`]): pairs of the path as given and its result.
#[cfg(windows)]
#[derive(Debug, Default, Clone, serde::Serialize, serde::Deserialize)]
pub struct Known {
  /// A path ending in an abbreviated part (`C:\Users\RUNNER~1`) and its
  /// long form (`C:\Users\runneradmin`).
  #[serde(default)]
  pub long: Vec<(PathBuf, PathBuf)>,
  /// A path (long, absolute) and its canonical form.
  #[serde(default)]
  pub canonical: Vec<(PathBuf, PathBuf)>,
}

#[cfg(windows)]
static KNOWN: std::sync::Mutex<Known> = std::sync::Mutex::new(Known {
  long: Vec::new(),
  canonical: Vec::new(),
});

/// At most this many pairs of each kind are kept: a session's startup
/// meets a handful.
#[cfg(windows)]
const KNOWN_MAX: usize = 256;

/// `path` with its abbreviated parts spelled out. Windows can give a
/// file an abbreviated second name (an "8.3" name such as `RUNNER~1`
/// for `runneradmin`), and `TEMP` and some programs use them. Spelling
/// one out means looking into the folder that holds it, which chook's
/// sandbox (an AppContainer) may not do (`GetLongPathNameW` is refused
/// there); on some systems (seen on Windows Server 2025) the sandbox
/// cannot even make such a path canonical. So the unconfined chook
/// spells out what it meets, remembers it, and hands that to the
/// sandboxed copy ([`known`], [`add_known`]), which uses it where Windows
/// would refuse. Paths without a `~` are returned as they are, without
/// asking Windows; so is everything elsewhere than on Windows. Parts that
/// do not exist yet stay as they are.
pub fn long(path: &Path) -> PathBuf {
  #[cfg(windows)]
  if let Some(long) = long_windows(path) {
    return long;
  }
  path.to_path_buf()
}

/// What follows `dir` in `path`, when `path` lies in `dir` (empty for
/// `dir` itself). On Windows both with abbreviated parts spelled out
/// (see [`long`]) and compared part by part ignoring case, as Windows
/// names files: the home folder `C:\Users\RUNNER~1` holds
/// `C:\Users\runneradmin\CHOOK.md`, and the other way round. Elsewhere
/// `Path::strip_prefix`.
pub fn below(path: &Path, dir: &Path) -> Option<PathBuf> {
  #[cfg(windows)]
  {
    let (path, dir) = (long(path), long(dir));
    behind(&path, &dir).map(|rest| rest.iter().collect())
  }
  #[cfg(not(windows))]
  path.strip_prefix(dir).ok().map(Path::to_path_buf)
}

/// What this process has spelled out and made canonical, for the
/// sandboxed copy.
#[cfg(windows)]
pub fn known() -> Known {
  KNOWN.lock().map(|k| k.clone()).unwrap_or_default()
}

/// Takes what the unconfined chook spelled out and made canonical.
#[cfg(windows)]
pub fn add_known(known: Known) {
  for (short, long) in known.long {
    remember(short, long);
  }
  for (given, canonical) in known.canonical {
    remember_canonical(&given, &canonical);
  }
}

#[cfg(windows)]
fn remember(short: PathBuf, long: PathBuf) {
  let Ok(mut known) = KNOWN.lock() else {
    return;
  };
  if known.long.len() < KNOWN_MAX
    && !known.long.iter().any(|(s, _)| same_path(s, &short))
  {
    known.long.push((short, long));
  }
}

#[cfg(windows)]
fn remember_canonical(given: &Path, canonical: &Path) {
  let Ok(given) = std::path::absolute(given) else {
    return;
  };
  let Ok(mut known) = KNOWN.lock() else {
    return;
  };
  // Cheap, as this runs for every path made canonical: the same spelling
  // twice is the same path.
  if known.canonical.len() < KNOWN_MAX
    && !known.canonical.iter().any(|(g, _)| *g == given)
  {
    known.canonical.push((given, canonical.to_path_buf()));
  }
}

/// The canonical form of `given` that this process found, or was handed,
/// before.
#[cfg(windows)]
fn known_canonical(given: &Path) -> Option<PathBuf> {
  let given = std::path::absolute(given).ok()?;
  let known = KNOWN.lock().ok()?;
  known
    .canonical
    .iter()
    .find(|(g, _)| same_path(g, &given))
    .map(|(_, c)| c.clone())
}

/// In chook's sandbox, `given` made absolute (as Windows does it, by
/// its text) as its own canonical form, when it has no abbreviated
/// parts: Windows refused to look it up, though it may well name a folder
/// the sandbox may use.
#[cfg(windows)]
fn refused_as_given(given: &Path) -> Option<PathBuf> {
  if !crate::appcontainer::inside() {
    return None;
  }
  let given = std::path::absolute(given).ok()?;
  (!may_be_short(&given)).then_some(given)
}

/// Whether a part of a path could be an abbreviated name.
#[cfg(windows)]
fn may_be_short(path: &Path) -> bool {
  path.components().any(|c| match c {
    std::path::Component::Normal(part) => {
      part.as_encoded_bytes().contains(&b'~')
    }
    _ => false,
  })
}

/// Whether two parts of a path name the same thing: Windows ignores case.
#[cfg(windows)]
fn same_part(a: &std::ffi::OsStr, b: &std::ffi::OsStr) -> bool {
  a == b
    || a.to_string_lossy().to_lowercase() == b.to_string_lossy().to_lowercase()
}

#[cfg(windows)]
fn same_path(a: &Path, b: &Path) -> bool {
  let (a, b): (Vec<_>, Vec<_>) =
    (a.components().collect(), b.components().collect());
  a.len() == b.len()
    && a
      .iter()
      .zip(&b)
      .all(|(x, y)| same_part(x.as_os_str(), y.as_os_str()))
}

/// `path` behind `prefix`, if it lies there (compared part by part).
#[cfg(windows)]
fn behind<'a>(
  path: &'a Path,
  prefix: &Path,
) -> Option<Vec<&'a std::ffi::OsStr>> {
  let mut parts = path.components();
  for p in prefix.components() {
    let q = parts.next()?;
    if !same_part(p.as_os_str(), q.as_os_str()) {
      return None;
    }
  }
  Some(parts.map(|c| c.as_os_str()).collect())
}

#[cfg(windows)]
fn long_windows(path: &Path) -> Option<PathBuf> {
  if !may_be_short(path) {
    return None;
  }
  let given = std::path::absolute(path).ok()?;
  // What is known already: the longest pair that `given` lies behind.
  let known = KNOWN.lock().ok().and_then(|known| {
    known
      .long
      .iter()
      .filter_map(|(short, long)| {
        let rest = behind(&given, short)?;
        let depth = short.components().count();
        Some((depth, rest.iter().fold(long.clone(), |p, r| p.join(r))))
      })
      .max_by_key(|(depth, _)| *depth)
      .map(|(_, p)| p)
  });
  if let Some(start) = &known
    && !may_be_short(start)
  {
    return Some(start.clone());
  }
  let start = known.unwrap_or_else(|| given.clone());
  let Some(spelled) = spelled_out(&start) else {
    return (start != given).then_some(start);
  };
  // A `~` that is part of an ordinary name: the path stays as given.
  if same_path(&spelled, &given) {
    return None;
  }
  record(&given, &spelled);
  Some(spelled)
}

/// Remembers the shortest prefix of `given` that holds all its
/// abbreviated parts, with its long form; nothing when `long` is not
/// `given` part by part.
#[cfg(windows)]
fn record(given: &Path, long: &Path) {
  let g: Vec<_> = given.components().collect();
  let l: Vec<_> = long.components().collect();
  if g.len() != l.len() {
    return;
  }
  let Some(last) = (0..g.len())
    .rev()
    .find(|&i| !same_part(g[i].as_os_str(), l[i].as_os_str()))
  else {
    return;
  };
  let prefix =
    |parts: &[std::path::Component]| -> PathBuf { parts.iter().collect() };
  remember(prefix(&g[..=last]), prefix(&l[..=last]));
}

/// `path` (absolute) as `GetLongPathNameW` spells it out; a part that
/// does not exist (and what follows it) as it is. None when Windows
/// refuses, as it does in the sandbox for folders it may not look into.
#[cfg(windows)]
fn spelled_out(path: &Path) -> Option<PathBuf> {
  use std::os::windows::ffi::{OsStrExt, OsStringExt};
  use windows_sys::Win32::Foundation::{
    ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, GetLastError,
  };
  use windows_sys::Win32::Storage::FileSystem::GetLongPathNameW;
  let mut existing = path.to_path_buf();
  let mut rest: Vec<std::ffi::OsString> = Vec::new();
  loop {
    let wide: Vec<u16> = existing
      .as_os_str()
      .encode_wide()
      .chain(std::iter::once(0))
      .collect();
    let mut buf = vec![0u16; 512];
    // SAFETY: `wide` is NUL-terminated; `buf` holds `buf.len()` units.
    let mut n = unsafe {
      GetLongPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32)
    };
    if n as usize > buf.len() {
      buf = vec![0u16; n as usize];
      // SAFETY: as above, with the size Windows asked for.
      n = unsafe {
        GetLongPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32)
      };
    }
    if n != 0 && (n as usize) < buf.len() {
      let found =
        PathBuf::from(std::ffi::OsString::from_wide(&buf[..n as usize]));
      return Some(rest.iter().rev().fold(found, |p, r| p.join(r)));
    }
    // SAFETY: no arguments.
    let error = unsafe { GetLastError() };
    if error != ERROR_FILE_NOT_FOUND && error != ERROR_PATH_NOT_FOUND {
      return None;
    }
    let name = existing.file_name()?.to_os_string();
    existing = existing.parent()?.to_path_buf();
    rest.push(name);
  }
}

/// The ordinary form of the verbatim Windows path `text`, if it has one
/// that names the same file: `\\?\C:\a` is `C:\a`, `\\?\UNC\srv\share\a`
/// is `\\srv\share\a`. None for other paths, and where dropping the prefix
/// would change the meaning: a part that is a reserved device name (`NUL`,
/// `com1.txt`), ends in a dot or a space, is `.` or `..`, or holds a
/// character that ordinary paths do not allow.
pub fn simplified(text: &str) -> Option<String> {
  let rest = text.strip_prefix(r"\\?\")?;
  let (plain, parts) = if let Some(unc) = rest.strip_prefix(r"UNC\") {
    let mut parts = unc.split('\\');
    let server = parts.next().filter(|s| !s.is_empty())?;
    let share = parts.next().filter(|s| !s.is_empty())?;
    if !ordinary_part(server) || !ordinary_part(share) {
      return None;
    }
    (format!(r"\\{unc}"), parts)
  } else {
    let bytes = rest.as_bytes();
    let drive = bytes.len() >= 3
      && bytes[0].is_ascii_alphabetic()
      && bytes[1] == b':'
      && bytes[2] == b'\\';
    if !drive {
      return None;
    }
    let mut parts = rest.split('\\');
    parts.next();
    (rest.to_string(), parts)
  };
  let parts: Vec<&str> = parts.collect();
  for (i, part) in parts.iter().enumerate() {
    // Only the root itself (`C:\`) ends in a separator.
    let last_of_root = part.is_empty() && i + 1 == parts.len() && i == 0;
    if !last_of_root && !ordinary_part(part) {
      return None;
    }
  }
  Some(plain)
}

/// Whether `part` means the same in an ordinary path as in a verbatim one.
fn ordinary_part(part: &str) -> bool {
  if part.is_empty() || part == "." || part == ".." {
    return false;
  }
  if part.ends_with('.') || part.ends_with(' ') {
    return false;
  }
  let bad = |c: char| (c as u32) < 0x20 || r#"<>:"/|?*"#.contains(c);
  if part.chars().any(bad) {
    return false;
  }
  !reserved_name(part)
}

/// Whether `part` is a DOS device name, which an ordinary path would turn
/// into the device: `CON`, `nul.txt`, `COM1`, `lpt¹.log`.
fn reserved_name(part: &str) -> bool {
  let stem = part.split('.').next().unwrap_or(part).trim_end();
  let upper = stem.to_ascii_uppercase();
  if matches!(
    upper.as_str(),
    "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
  ) {
    return true;
  }
  let Some(number) = upper
    .strip_prefix("COM")
    .or_else(|| upper.strip_prefix("LPT"))
  else {
    return false;
  };
  let mut chars = number.chars();
  match (chars.next(), chars.next()) {
    (Some(c), None) => c.is_ascii_digit() || "¹²³".contains(c),
    _ => false,
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn a_folder_windows_does_not_name_comes_from_the_variable_or_home() {
    let known = PathBuf::from(r"C:\Users\u\AppData\Roaming");
    let var = PathBuf::from(r"D:\Profiles\u\Roaming");
    let home = PathBuf::from(r"C:\Users\u");
    let pick =
      |k: &Option<PathBuf>, v: &Option<PathBuf>, h: &Option<PathBuf>| {
        folder_or(k.clone(), v.clone(), h.clone(), "AppData")
      };
    assert_eq!(
      pick(&Some(known.clone()), &Some(var.clone()), &None),
      Some(known)
    );
    if cfg!(windows) {
      assert_eq!(pick(&None, &Some(var.clone()), &None), Some(var));
    }
    // A relative value is not a folder to keep settings in.
    assert_eq!(
      pick(&None, &Some(PathBuf::from("Roaming")), &Some(home.clone())),
      Some(home.join("AppData"))
    );
    assert_eq!(pick(&None, &None, &None), None);
  }

  #[test]
  fn drive_paths_lose_the_prefix() {
    assert_eq!(
      simplified(r"\\?\D:\chook-check\proj").as_deref(),
      Some(r"D:\chook-check\proj")
    );
    assert_eq!(simplified(r"\\?\C:\").as_deref(), Some(r"C:\"));
    assert_eq!(
      simplified(r"\\?\c:\Program Files\x y\a.b.txt").as_deref(),
      Some(r"c:\Program Files\x y\a.b.txt")
    );
  }

  #[test]
  fn network_shares_become_unc_paths() {
    assert_eq!(
      simplified(r"\\?\UNC\server\share\dir").as_deref(),
      Some(r"\\server\share\dir")
    );
    assert_eq!(simplified(r"\\?\UNC\server"), None);
    assert_eq!(simplified(r"\\?\UNC\\share"), None);
  }

  #[test]
  fn paths_that_would_change_meaning_keep_it() {
    for path in [
      r"\\?\C:\work\nul",
      r"\\?\C:\work\NUL.txt",
      r"\\?\C:\work\com1",
      r"\\?\C:\work\Lpt9.log",
      r"\\?\C:\work\com¹",
      r"\\?\C:\work\CON \x",
      r"\\?\C:\work\dot.",
      r"\\?\C:\work\space ",
      r"\\?\C:\work\..\x",
      r"\\?\C:\work\.\x",
      r"\\?\C:\work\a/b",
      r"\\?\C:\work\a:b",
      r"\\?\C:\work\\x",
      r"\\?\C:\work\",
    ] {
      assert_eq!(simplified(path), None, "{path}");
    }
  }

  #[test]
  fn names_that_only_look_reserved_are_fine() {
    for path in [
      r"\\?\C:\work\console",
      r"\\?\C:\work\nully.txt",
      r"\\?\C:\work\com10",
      r"\\?\C:\work\lpt",
      r"\\?\C:\work\auxiliary",
    ] {
      assert!(simplified(path).is_some(), "{path}");
    }
  }

  #[test]
  fn other_paths_are_left_alone() {
    for path in [
      r"C:\already\plain",
      r"\\server\share",
      r"\\?\GLOBALROOT\Device\x",
      r"\\?\Volume{0000}\x",
      r"\\.\C:\x",
      "/home/me/src",
      r"\\?\",
      r"\\?\C:",
    ] {
      assert_eq!(simplified(path), None, "{path}");
    }
  }

  #[test]
  fn canonical_resolves_like_the_standard_library_here() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("a")).unwrap();
    let got = canonical(dir.path().join("a").join("..").join("a")).unwrap();
    let want = std::fs::canonicalize(dir.path().join("a")).unwrap();
    if cfg!(windows) {
      let got = got.to_str().unwrap();
      assert!(!got.starts_with(r"\\?\"), "{got}");
      assert_eq!(simplified(want.to_str().unwrap()).as_deref(), Some(got));
    } else {
      assert_eq!(got, want);
    }
    assert!(canonical(dir.path().join("missing")).is_err());
  }
}
