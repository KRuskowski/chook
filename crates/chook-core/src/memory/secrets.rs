//! Refusing to store secrets. Memory is plain text that lives for years,
//! is exported to Markdown and may end up in git, so anything that looks
//! like a credential is refused before it reaches the database.
//!
//! The checks look for well-known key formats, private key blocks,
//! passwords in URLs, `password = ...` style assignments with a real
//! looking value, and long random-looking tokens. They are tuned against
//! false positives on ordinary prose and code: commit hashes, UUIDs,
//! paths, identifiers and `token = config.token` are fine.

use std::sync::LazyLock;

use regex::Regex;

/// What was found, without the secret itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SecretHit {
  /// What it looks like, e.g. "an API key (`sk-...`)".
  pub what: &'static str,
  /// The first few characters, for finding it again.
  pub start: String,
}

struct Pattern {
  what: &'static str,
  re: Regex,
}

static PATTERNS: LazyLock<Vec<Pattern>> = LazyLock::new(|| {
  let p = |what, re: &str| Pattern {
    what,
    re: Regex::new(re).expect("secret pattern"),
  };
  vec![
    p(
      "a private key block",
      r"-----BEGIN ([A-Z0-9]+ )*PRIVATE KEY( BLOCK)?-----",
    ),
    p(
      "an API key (`sk-...`)",
      r"\bsk-(?:ant-|proj-|live-|test-)?[A-Za-z0-9_\-]{20,}",
    ),
    p("a Google API key (`AIza...`)", r"\bAIza[0-9A-Za-z_\-]{35}"),
    p(
      "a GitHub token",
      r"\b(?:gh[pousr]_[A-Za-z0-9]{36,}|github_pat_[A-Za-z0-9_]{22,})",
    ),
    p(
      "a GitLab token (`glpat-...`)",
      r"\bglpat-[A-Za-z0-9_\-]{20,}",
    ),
    p("a Slack token", r"\bxox[abposr]-[A-Za-z0-9\-]{10,}"),
    p("an AWS access key", r"\b(?:AKIA|ASIA)[0-9A-Z]{16}\b"),
    p(
      "a JSON web token",
      r"\beyJ[A-Za-z0-9_\-]{10,}\.eyJ[A-Za-z0-9_\-]{10,}\.[A-Za-z0-9_\-]{10,}",
    ),
    p(
      "a password in a URL",
      r"\b[a-zA-Z][a-zA-Z0-9+.\-]*://[^\s/:@]+:[^\s/@]{3,}@",
    ),
  ]
});

/// `password: ...`, `api_key = "..."` and friends.
static ASSIGNMENT: LazyLock<Regex> = LazyLock::new(|| {
  Regex::new(concat!(
    r"(?i)\b(?:password|passwd|passphrase|pwd|secret|client[_-]?secret",
    r"|api[_-]?key|access[_-]?key|access[_-]?token|auth[_-]?token|bearer",
    r#"|token)\b["']?\s*[:=]\s*["']?([^\s"'`,;]{8,})"#,
  ))
  .expect("assignment pattern")
});

/// Candidates for the randomness check.
static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
  Regex::new(r"[A-Za-z0-9+/=_\-]{32,}").expect("token pattern")
});

/// The first thing in `text` that looks like a secret.
pub fn find(text: &str) -> Option<SecretHit> {
  for pattern in PATTERNS.iter() {
    if let Some(m) = pattern.re.find(text) {
      return Some(hit(pattern.what, m.as_str()));
    }
  }
  for caps in ASSIGNMENT.captures_iter(text) {
    let value = &caps[1];
    if real_looking_value(value) {
      return Some(hit("a password or token after `=` or `:`", value));
    }
  }
  for m in TOKEN.find_iter(text) {
    if random_looking(m.as_str()) {
      return Some(hit("a long random token", m.as_str()));
    }
  }
  None
}

fn hit(what: &'static str, found: &str) -> SecretHit {
  SecretHit {
    what,
    start: found.chars().take(4).collect(),
  }
}

/// Whether the value of a `password = value` assignment looks like a real
/// secret rather than a placeholder, a variable or an expression.
fn real_looking_value(value: &str) -> bool {
  let first = value.chars().next().unwrap_or(' ');
  if matches!(first, '<' | '$' | '{' | '%' | '[' | '(' | '*') {
    return false;
  }
  if value.contains("::") || value.contains('(') || value.contains("..") {
    return false;
  }
  let lower = value.to_ascii_lowercase();
  let placeholder = ["xxxx", "****", "changeme", "example", "placeholder"];
  if placeholder.iter().any(|p| lower.contains(p)) {
    return false;
  }
  // A dotted or snake_case identifier (`config.api_key`, `env_token`).
  if value
    .chars()
    .all(|c| c.is_ascii_lowercase() || c == '_' || c == '.' || c == '-')
  {
    return false;
  }
  let digits = value.chars().filter(char::is_ascii_digit).count();
  let upper = value.chars().filter(char::is_ascii_uppercase).count();
  let other = value.chars().filter(|c| !c.is_ascii_alphanumeric()).count();
  digits > 0 || other > 0 || upper > 1
}

/// Long, high-entropy and mixed: what random keys look like. Hex (commit
/// hashes, checksums) and UUIDs stay below the entropy limit; identifiers
/// lack the digits.
fn random_looking(token: &str) -> bool {
  if token.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
    return false;
  }
  let count = |f: fn(&char) -> bool| token.chars().filter(f).count();
  let digits = count(char::is_ascii_digit);
  let upper = count(char::is_ascii_uppercase);
  let lower = count(char::is_ascii_lowercase);
  if digits < 2 || upper < 2 || lower < 2 {
    return false;
  }
  // Path-like tokens (`a/b/c`) are not keys.
  if token.matches('/').count() >= 2 {
    return false;
  }
  entropy(token) >= 4.2
}

/// Shannon entropy in bits per character.
fn entropy(text: &str) -> f64 {
  let mut counts = std::collections::HashMap::new();
  for c in text.chars() {
    *counts.entry(c).or_insert(0usize) += 1;
  }
  let len = text.chars().count() as f64;
  counts
    .values()
    .map(|&n| {
      let p = n as f64 / len;
      -p * p.log2()
    })
    .sum()
}

#[cfg(test)]
mod tests {
  use super::*;

  // Test secrets are put together at run time, so that no scanner (ours
  // or a hosting service's) mistakes this file for a leak.
  fn fake_secrets() -> Vec<(String, &'static str)> {
    let a40 = "a1B2c3D4e5".repeat(4);
    let begin = ["-----BEGIN", " OPENSSH", " PRIVATE", " KEY-----"].concat();
    let begin_rsa = ["-----BEGIN", " RSA PRIVATE", " KEY-----"].concat();
    vec![
      (format!("my key is {}{}", "sk-", a40), "sk-"),
      (format!("key {}{}", "sk-ant-", "x".repeat(10) + &a40), "sk-"),
      (
        format!("{}{}", "AIza", "B".repeat(20) + &"c".repeat(15)),
        "Google",
      ),
      (format!("token {}{}", "ghp_", "Z9".repeat(18)), "GitHub"),
      (format!("{}{}", "github_pat_", "A1".repeat(15)), "GitHub"),
      (format!("{}{}", "glpat-", "q".repeat(20)), "GitLab"),
      (format!("{}{}", "xoxb-", "1234567890-abc"), "Slack"),
      (format!("{}{}", "AKIA", "ABCDEFGHIJKLMNOP"), "AWS"),
      (format!("{begin}\nb3BlbnNzaC1rZXk=\n"), "private key"),
      (format!("{begin_rsa}\nMIIE\n"), "private key"),
      (
        [
          ["eyJhbGci", "OiJIUzI1"].concat(),
          ["eyJzdWIi", "OiIxMjM0"].concat(),
          ["SflKxwRJ", "SMeKKF2QT4"].concat(),
        ]
        .join("."),
        "JSON web token",
      ),
      (
        format!("db at postgres://{}:{}@db.local/x", "admin", "hunter22"),
        "URL",
      ),
      (
        format!("password = {}", ["Tr0", "ub4dor&3"].concat()),
        "after",
      ),
      (
        format!("export API_KEY=\"{}\"", "9f8e7d6c".repeat(2)),
        "after",
      ),
      (
        format!("client_secret: {}", ["Ab12", "Cd34Ef56"].concat()),
        "after",
      ),
      (format!("random {}", pseudo_random(40)), "random"),
    ]
  }

  /// Characters from the base64 alphabet picked by a fixed LCG: random
  /// looking, and the same on every run.
  fn pseudo_random(len: usize) -> String {
    let alphabet: Vec<char> = ('A'..='Z')
      .chain('a'..='z')
      .chain('0'..='9')
      .chain(['+', '_'])
      .collect();
    let mut state: u64 = 0x2545_f491;
    (0..len)
      .map(|_| {
        state = state
          .wrapping_mul(6_364_136_223_846_793_005)
          .wrapping_add(1);
        alphabet[(state >> 33) as usize % alphabet.len()]
      })
      .collect()
  }

  #[test]
  fn finds_secrets() {
    for (text, what) in fake_secrets() {
      let hit = find(&text).unwrap_or_else(|| panic!("missed: {text}"));
      assert!(hit.what.contains(what), "{text}: {}", hit.what);
      assert!(hit.start.chars().count() <= 4);
    }
  }

  #[test]
  fn ordinary_text_is_fine() {
    let fine = [
      "The user prefers short answers and Google style.",
      "The password is kept in the system keyring under provider `gw`.",
      "Run `gpg-ready` before committing; if it fails, stop.",
      "fixed in commit 7b85e75f3c2a9d4e1b0f6a8c5d7e9f1a2b3c4d5e",
      concat!(
        "sha256: e3b0c44298fc1c149afbf4c8996fb924",
        "27ae41e4649b934ca495991b7852b855"
      ),
      "id 123e4567-e89b-12d3-a456-426614174000 in the log",
      "see src/memory/sqlite.rs and docs/subagents.md",
      "let token = config.api_token; // from the config",
      "api_key = std::env::var(\"CHOOK_API_KEY\")?",
      "password: <your password here>",
      "token = ${GITHUB_TOKEN}",
      "secret = changeme123 is only in the example config",
      "https://github.com/KRuskowski/chook/blob/main/README.md",
      "MemoryAccessReadWriteHandleFactory is the type",
      "std::collections::HashMap<String, Vec<FactId>>",
      "the sk-learn library and sk-ant prefixes are mentioned here",
      "token: refreshes every hour",
      "base dir /home/user/.local/share/chook/memory/memory.db",
    ];
    for text in fine {
      assert_eq!(find(text), None, "false positive: {text}");
    }
  }
}
