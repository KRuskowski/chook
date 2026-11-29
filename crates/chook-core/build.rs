//! Builds the release signing key into chook (see src/updates/verify.rs).
//!
//! The key is the public half of the minisign key the release workflow
//! signs `SHA256SUMS` with, in `packaging/chook-release.pub` (two lines: a
//! comment and the key). `CHOOK_RELEASE_KEY_FILE` names another file, for
//! test builds with a throwaway key. Without either, chook is built
//! without a key and `chook update` says that it cannot check updates.

use std::path::PathBuf;

fn main() {
  println!("cargo:rerun-if-env-changed=CHOOK_RELEASE_KEY_FILE");
  let manifest = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
  let default = manifest.join("../../packaging/chook-release.pub");
  let file = std::env::var_os("CHOOK_RELEASE_KEY_FILE")
    .filter(|f| !f.is_empty())
    .map(PathBuf::from)
    .unwrap_or(default);
  println!("cargo:rerun-if-changed={}", file.display());
  let Ok(text) = std::fs::read_to_string(&file) else {
    println!("cargo:rustc-env=CHOOK_RELEASE_KEY=");
    return;
  };
  let key = text
    .lines()
    .map(str::trim)
    .rfind(|l| !l.is_empty() && !l.starts_with("untrusted comment:"))
    .unwrap_or_default();
  let valid = key.len() == 56
    && key.bytes().all(|b| {
      b.is_ascii_alphanumeric() || b == b'+' || b == b'/' || b == b'='
    });
  if !valid {
    panic!(
      "{} does not hold a minisign public key (expected a comment line and \
       a line of 56 base64 characters)",
      file.display()
    );
  }
  println!("cargo:rustc-env=CHOOK_RELEASE_KEY={key}");
}
