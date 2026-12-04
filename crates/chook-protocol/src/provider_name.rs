//! The rule for a provider's name, shared by the terminal (`chook
//! --login`, `chook config login NAME`) and the desktop app's Settings ›
//! Providers form, so that a name one of them accepts is one chook can
//! keep a key for.
//!
//! A name has letters (capital or not), digits, `-` and `_`, starts with
//! a letter or a digit and has at most [`MAX`] characters. Such a name is
//! a plain TOML key. The key store turns it into an account name that is
//! a safe file name on every system, also where file names ignore case.

/// Longest provider name.
pub const MAX: usize = 40;

/// Names that Windows keeps for devices, in any case.
const RESERVED: &[&str] = &["con", "prn", "aux", "nul"];

/// Checks `name`; `Err` says what is wrong with it, in words for the
/// user.
pub fn check(name: &str) -> Result<(), String> {
  if name.is_empty() {
    return Err("the name is empty".into());
  }
  if name.chars().count() > MAX {
    return Err(format!("the name is longer than {MAX} characters"));
  }
  let ok = |c: char| c.is_ascii_alphanumeric();
  if !name.chars().next().is_some_and(ok) {
    return Err("the name must start with a letter or a digit".into());
  }
  if !name.chars().all(|c| ok(c) || c == '-' || c == '_') {
    return Err("use only letters, digits, - and _ in the name".into());
  }
  let lower = name.to_ascii_lowercase();
  let device = |prefix: &str| {
    lower
      .strip_prefix(prefix)
      .is_some_and(|n| n.len() == 1 && n.as_bytes()[0].is_ascii_digit())
  };
  if RESERVED.contains(&lower.as_str()) || device("com") || device("lpt") {
    return Err(format!("`{name}` is a reserved file name on Windows"));
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn names() {
    for good in [
      "work",
      "my-gateway",
      "llm_2",
      "0x",
      "Work",
      "OpenAI-Test",
      "LM_Studio",
      "com10",
      "Console",
    ] {
      assert_eq!(check(good), Ok(()), "{good}");
    }
    for bad in [
      "", "-x", "_x", "a b", "a/b", "..", "a.b", "ä", "Ärger", "con", "CON",
      "Nul", "com1", "LPT9", "a+b",
    ] {
      assert!(check(bad).is_err(), "{bad:?} accepted");
    }
    assert!(check(&"A".repeat(MAX)).is_ok());
    assert!(check(&"a".repeat(MAX + 1)).is_err());
  }

  #[test]
  fn the_reason_is_said() {
    let why = check("my work").unwrap_err();
    assert_eq!(why, "use only letters, digits, - and _ in the name");
    let why = check("-work").unwrap_err();
    assert_eq!(why, "the name must start with a letter or a digit");
  }
}
