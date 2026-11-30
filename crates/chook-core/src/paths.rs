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
/// folder were in two different homes); without it, and elsewhere,
/// `dirs::home_dir` (`HOME` on Unix).
pub fn home_dir() -> Option<PathBuf> {
  #[cfg(windows)]
  if let Some(home) = std::env::var_os("USERPROFILE").filter(|h| !h.is_empty())
  {
    return Some(PathBuf::from(home));
  }
  dirs::home_dir()
}

/// `std::fs::canonicalize`, on Windows without the verbatim prefix where
/// the path names the same file without it. Elsewhere exactly
/// `std::fs::canonicalize`.
pub fn canonical(path: impl AsRef<Path>) -> io::Result<PathBuf> {
  let path = std::fs::canonicalize(path)?;
  #[cfg(windows)]
  if let Some(plain) = path.to_str().and_then(simplified) {
    return Ok(PathBuf::from(plain));
  }
  Ok(path)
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
