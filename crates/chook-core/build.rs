//! Builds into chook what it carries:
//!
//! - The release signing key (see src/updates/verify.rs). The key is the
//!   public half of the minisign key the release workflow signs
//!   `SHA256SUMS` with, in `packaging/chook-release.pub` (two lines: a
//!   comment and the key). `CHOOK_RELEASE_KEY_FILE` names another file,
//!   for test builds with a throwaway key. Without either, chook is built
//!   without a key and `chook update` says that it cannot check updates.
//! - The user documentation for its help (`chook help`, `/help` with a
//!   question, the model's `chook_help` tool; see src/help). Every
//!   Markdown file in `docs/` goes in, and the README, except the
//!   documents for developers and programs listed in [`LEFT_OUT`]. They
//!   are written one after the other (name and text, each with its length
//!   in front) and compressed with gzip into `$OUT_DIR/help-docs.gz`,
//!   which src/help/mod.rs includes. Without the `docs/` folder (a build
//!   from a source archive without it) the help has no documents.

use std::io::Write;
use std::path::{Path, PathBuf};

/// Documents for developers and for programs that drive chook, not for
/// its users.
const LEFT_OUT: &[&str] = &["architecture.md", "evals.md", "protocol.md"];

fn main() {
  release_key();
  help_docs();
}

/// Sets `CHOOK_RELEASE_KEY` (empty without a key).
fn release_key() {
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

/// Writes `$OUT_DIR/help-docs.gz`.
fn help_docs() {
  let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
  let root = dir.join("..").join("..");
  let docs = root.join("docs");
  println!("cargo:rerun-if-changed={}", docs.display());
  let mut files: Vec<(String, PathBuf)> = Vec::new();
  if let Ok(entries) = std::fs::read_dir(&docs) {
    for entry in entries.flatten() {
      let path = entry.path();
      let name = entry.file_name().to_string_lossy().into_owned();
      if path.extension().is_some_and(|e| e == "md")
        && !LEFT_OUT.contains(&name.as_str())
      {
        files.push((name, path));
      }
    }
  } else {
    println!(
      "cargo:warning=no docs folder at {}: the help has no documents",
      docs.display()
    );
  }
  files.sort();
  let readme = root.join("README.md");
  if readme.is_file() {
    files.push(("README.md".to_string(), readme));
  }
  let mut packed = Vec::new();
  for (name, path) in &files {
    println!("cargo:rerun-if-changed={}", path.display());
    let text = std::fs::read(path).unwrap_or_else(|e| {
      panic!("cannot read {}: {e}", path.display());
    });
    put(&mut packed, name.as_bytes());
    put(&mut packed, &text);
  }
  let out = PathBuf::from(std::env::var("OUT_DIR").unwrap());
  write_gz(&out.join("help-docs.gz"), &packed);
}

/// `bytes` with its length in front (four bytes, little-endian).
fn put(out: &mut Vec<u8>, bytes: &[u8]) {
  let len = u32::try_from(bytes.len()).expect("a document under 4 GB");
  out.extend_from_slice(&len.to_le_bytes());
  out.extend_from_slice(bytes);
}

fn write_gz(path: &Path, bytes: &[u8]) {
  let file = std::fs::File::create(path).expect("create help-docs.gz");
  let mut gz = flate2::write::GzEncoder::new(file, flate2::Compression::best());
  gz.write_all(bytes).expect("write help-docs.gz");
  gz.finish().expect("finish help-docs.gz");
}
