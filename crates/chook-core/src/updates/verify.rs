//! Checking a release before anything of it is used: the minisign
//! signature of its `SHA256SUMS` with the public key built into chook,
//! then the SHA-256 of each file against the signed list.
//!
//! The release workflow signs `SHA256SUMS` with the trusted comment
//! `chook <version>`. A signature is accepted only with exactly that
//! comment for the version being installed, so the signed list of an
//! older release cannot be passed off as a newer one.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use sha2::{Digest, Sha256};

/// The public key built into this chook: the second line of
/// `packaging/chook-release.pub` (see build.rs), when the build has one.
pub fn release_key() -> Option<&'static str> {
  option_env!("CHOOK_RELEASE_KEY")
    .map(str::trim)
    .filter(|k| !k.is_empty())
}

/// The keys a release may be signed with.
pub struct Trusted {
  keys: Vec<minisign_verify::PublicKey>,
}

impl Trusted {
  /// The key built into chook. Debug builds (the tests) also trust the
  /// key in `CHOOK_UPDATE_TEST_KEY`; release builds never read it.
  pub fn release() -> Result<Trusted> {
    let keys: Vec<String> =
      release_key().map(str::to_string).into_iter().collect();
    #[cfg(debug_assertions)]
    let keys = {
      let mut keys = keys;
      if let Ok(k) = std::env::var("CHOOK_UPDATE_TEST_KEY")
        && !k.trim().is_empty()
      {
        keys.push(k.trim().to_string());
      }
      keys
    };
    if keys.is_empty() {
      bail!(
        "this chook was built without the release signing key, so it \
         cannot check an update; download the new version from {}",
        super::RELEASES_URL
      );
    }
    let refs: Vec<&str> = keys.iter().map(String::as_str).collect();
    Trusted::from_base64(&refs)
  }

  /// Keys as minisign prints them (the line after the comment).
  pub fn from_base64(keys: &[&str]) -> Result<Trusted> {
    let keys = keys
      .iter()
      .map(|k| {
        minisign_verify::PublicKey::from_base64(k.trim())
          .map_err(|e| anyhow!("bad release key: {e}"))
      })
      .collect::<Result<Vec<_>>>()?;
    Ok(Trusted { keys })
  }
}

/// A release's checked list of files and their SHA-256.
#[derive(Debug, Clone, PartialEq)]
pub struct Sums {
  pub version: String,
  files: BTreeMap<String, String>,
}

impl Sums {
  /// The SHA-256 (lower-case hex) of `name`, if the list has it.
  pub fn sha256(&self, name: &str) -> Option<&str> {
    self.files.get(name).map(String::as_str)
  }
}

/// The trusted comment the release workflow signs with.
pub fn trusted_comment(version: &str) -> String {
  format!("chook {version}")
}

/// Checks `signature` (the text of `SHA256SUMS.minisig`) over `sums`
/// (the bytes of `SHA256SUMS`) for release `version` and reads the list.
pub fn verify_sums(
  trusted: &Trusted,
  sums: &[u8],
  signature: &str,
  version: &str,
) -> Result<Sums> {
  let sig = minisign_verify::Signature::decode(signature)
    .map_err(|e| anyhow!("the release signature is not readable: {e}"))?;
  let good = trusted
    .keys
    .iter()
    .any(|k| k.verify(sums, &sig, false).is_ok());
  if !good {
    bail!(
      "the release signature does not match chook's release key: the \
       files were not published by chook's release process, or were \
       changed afterwards"
    );
  }
  let want = trusted_comment(version);
  if sig.trusted_comment() != want {
    bail!(
      "the release signature is for `{}`, not `{want}`",
      sig.trusted_comment()
    );
  }
  let text =
    std::str::from_utf8(sums).context("SHA256SUMS is not plain text")?;
  let mut files = BTreeMap::new();
  for line in text.lines().filter(|l| !l.trim().is_empty()) {
    let (hash, name) = line
      .split_once(' ')
      .with_context(|| format!("unexpected line in SHA256SUMS: {line}"))?;
    let name = name.trim_start_matches([' ', '*']);
    let hash = hash.to_ascii_lowercase();
    if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
      bail!("unexpected line in SHA256SUMS: {line}");
    }
    if name.is_empty() || name.contains(['/', '\\']) || name.starts_with('.') {
      bail!("unexpected file name in SHA256SUMS: {name}");
    }
    files.insert(name.to_string(), hash);
  }
  Ok(Sums {
    version: version.to_string(),
    files,
  })
}

/// The SHA-256 of a file, lower-case hex.
pub fn sha256_file(path: &Path) -> Result<String> {
  let mut file = std::fs::File::open(path)
    .with_context(|| format!("cannot read {}", path.display()))?;
  let mut hasher = Sha256::new();
  let mut buf = vec![0u8; 64 * 1024];
  loop {
    let n = file.read(&mut buf)?;
    if n == 0 {
      break;
    }
    hasher.update(&buf[..n]);
  }
  Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
  bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Checks that the file at `path` is `name` of the signed list.
pub fn check_file(sums: &Sums, name: &str, path: &Path) -> Result<()> {
  let want = sums.sha256(name).with_context(|| {
    format!("{name} is not among the signed files of {}", sums.version)
  })?;
  let got = sha256_file(path)?;
  if got != want {
    bail!("{name} does not match its signed checksum");
  }
  Ok(())
}

/// The CPU a program file is for, from its ELF or PE header:
/// `x86_64`, `aarch64`, or what the header says otherwise.
pub fn machine_of(path: &Path) -> Result<String> {
  let mut head = vec![0u8; 4096];
  let n = std::fs::File::open(path)
    .and_then(|mut f| f.read(&mut head))
    .with_context(|| format!("cannot read {}", path.display()))?;
  head.truncate(n);
  if head.starts_with(b"\x7fELF") && head.len() >= 20 {
    let little = head[5] == 1;
    let m = if little {
      u16::from_le_bytes([head[18], head[19]])
    } else {
      u16::from_be_bytes([head[18], head[19]])
    };
    return Ok(match m {
      62 => "x86_64".into(),
      183 => "aarch64".into(),
      other => format!("ELF machine {other}"),
    });
  }
  if head.starts_with(b"MZ") && head.len() >= 0x40 {
    let pe =
      u32::from_le_bytes([head[0x3c], head[0x3d], head[0x3e], head[0x3f]])
        as usize;
    if head.len() >= pe + 6 && &head[pe..pe + 4] == b"PE\0\0" {
      let m = u16::from_le_bytes([head[pe + 4], head[pe + 5]]);
      return Ok(match m {
        0x8664 => "x86_64".into(),
        0xaa64 => "aarch64".into(),
        other => format!("PE machine {other:#x}"),
      });
    }
  }
  bail!("{} is not a program", path.display())
}

/// Checks that the program file at `path` is for this computer's CPU.
pub fn check_machine(path: &Path) -> Result<()> {
  let got = machine_of(path)?;
  let want = std::env::consts::ARCH;
  if got != want {
    bail!(
      "{} is a program for {got}, this computer needs {want}",
      path.file_name().unwrap_or_default().to_string_lossy()
    );
  }
  Ok(())
}

/// Throwaway keys and signatures for tests, made at test time.
#[cfg(test)]
pub mod testing {
  use std::io::Cursor;

  /// A new key pair: the public key as base64, and a signer.
  pub struct Signer {
    pub public: String,
    pk: minisign::PublicKey,
    sk: minisign::SecretKey,
  }

  impl Default for Signer {
    fn default() -> Self {
      Signer::new()
    }
  }

  impl Signer {
    pub fn new() -> Signer {
      let minisign::KeyPair { pk, sk } =
        minisign::KeyPair::generate_unencrypted_keypair().unwrap();
      let public = pk.to_base64();
      Signer { public, pk, sk }
    }

    /// The text of a `.minisig` for `data` with `comment` trusted.
    pub fn sign(&self, data: &[u8], comment: &str) -> String {
      minisign::sign(
        Some(&self.pk),
        &self.sk,
        Cursor::new(data),
        Some(comment),
        None,
      )
      .unwrap()
      .to_string()
    }
  }
}

#[cfg(test)]
mod tests {
  use super::testing::Signer;
  use super::*;

  fn sums_for(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = String::new();
    for (name, data) in files {
      out.push_str(&format!("{}  {name}\n", hex(&Sha256::digest(data))));
    }
    out.into_bytes()
  }

  #[test]
  fn a_signed_list_is_read_and_files_are_checked() {
    let s = Signer::new();
    let sums = sums_for(&[("a.msi", b"msi"), ("b.deb", b"deb")]);
    let sig = s.sign(&sums, "chook 0.2.0");
    let trusted = Trusted::from_base64(&[&s.public]).unwrap();
    let list = verify_sums(&trusted, &sums, &sig, "0.2.0").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("a.msi");
    std::fs::write(&file, b"msi").unwrap();
    check_file(&list, "a.msi", &file).unwrap();
    // Changed after signing.
    std::fs::write(&file, b"msi!").unwrap();
    let e = check_file(&list, "a.msi", &file).unwrap_err().to_string();
    assert!(e.contains("does not match"), "{e}");
    // Not in the list.
    assert!(check_file(&list, "c.zip", &file).is_err());
  }

  /// Made by the minisign program itself, as scripts/sign-release.sh
  /// signs releases, with a throwaway key whose secret half is gone.
  const CLI_KEY: &str =
    "RWSAKPlR52HB4YHvpB7I4WeQtAJndkEvIPdvqkYDErQZh4x3fpdriETw";
  const CLI_SUMS: &str = "00000000000000000000000000000000\
                          00000000000000000000000000000000  \
                          chook-9.9.9-x86_64.AppImage\n";
  const CLI_SIG: &str = concat!(
    "untrusted comment: signature from minisign secret key\n",
    "RUSAKPlR52HB4U1Ny7eeaLL+krvgGwxmRmlsrUefnX0tnV4eray1XCNZbmyD",
    "BrHd7FE9OihNUsT81/d0WxK57eb0dSLtwrbXzAk=\n",
    "trusted comment: chook 9.9.9\n",
    "aSyc4RBIWAtktxSlUiqqTBXRhPcnljZDZ4Qbijk04toe25nL8tEhSiPRYGvJ",
    "MZ1WJSAW1BMRyXOZKYQzw5zwAQ==\n",
  );

  #[test]
  fn a_signature_made_by_the_minisign_program_is_accepted() {
    let trusted = Trusted::from_base64(&[CLI_KEY]).unwrap();
    let list =
      verify_sums(&trusted, CLI_SUMS.as_bytes(), CLI_SIG, "9.9.9").unwrap();
    assert_eq!(
      list.sha256("chook-9.9.9-x86_64.AppImage"),
      Some("0".repeat(64).as_str())
    );
    assert!(
      verify_sums(&trusted, CLI_SUMS.as_bytes(), CLI_SIG, "9.9.8").is_err()
    );
  }

  #[test]
  fn tampered_unsigned_and_foreign_lists_are_refused() {
    let s = Signer::new();
    let trusted = Trusted::from_base64(&[&s.public]).unwrap();
    let sums = sums_for(&[("a.msi", b"msi")]);
    let sig = s.sign(&sums, "chook 0.2.0");
    // A changed list.
    let mut tampered = sums.clone();
    tampered[0] = if tampered[0] == b'0' { b'1' } else { b'0' };
    assert!(verify_sums(&trusted, &tampered, &sig, "0.2.0").is_err());
    // No signature at all.
    assert!(verify_sums(&trusted, &sums, "", "0.2.0").is_err());
    // Signed with another key.
    let other = Signer::new();
    let foreign = other.sign(&sums, "chook 0.2.0");
    let e = verify_sums(&trusted, &sums, &foreign, "0.2.0")
      .unwrap_err()
      .to_string();
    assert!(e.contains("does not match chook's release key"), "{e}");
  }

  #[test]
  fn a_signature_for_another_version_is_refused() {
    let s = Signer::new();
    let trusted = Trusted::from_base64(&[&s.public]).unwrap();
    let sums = sums_for(&[("a.msi", b"msi")]);
    // The genuine list of 0.1.0 offered as 0.3.0.
    let sig = s.sign(&sums, "chook 0.1.0");
    let e = verify_sums(&trusted, &sums, &sig, "0.3.0")
      .unwrap_err()
      .to_string();
    assert!(e.contains("not `chook 0.3.0`"), "{e}");
  }

  #[test]
  fn odd_lines_and_names_are_refused() {
    let s = Signer::new();
    let trusted = Trusted::from_base64(&[&s.public]).unwrap();
    for bad in [
      "nothex  a.msi\n".to_string(),
      format!("{}  ../evil.exe\n", "0".repeat(64)),
      format!("{}  .hidden\n", "0".repeat(64)),
    ] {
      let sig = s.sign(bad.as_bytes(), "chook 0.2.0");
      assert!(
        verify_sums(&trusted, bad.as_bytes(), &sig, "0.2.0").is_err(),
        "{bad}"
      );
    }
  }

  #[test]
  fn program_files_name_their_cpu() {
    let dir = tempfile::tempdir().unwrap();
    let elf = |m: u16| {
      let mut h = vec![0u8; 64];
      h[..4].copy_from_slice(b"\x7fELF");
      h[4] = 2;
      h[5] = 1;
      h[18..20].copy_from_slice(&m.to_le_bytes());
      h
    };
    let pe = |m: u16| {
      let mut h = vec![0u8; 256];
      h[..2].copy_from_slice(b"MZ");
      h[0x3c] = 0x80;
      h[0x80..0x84].copy_from_slice(b"PE\0\0");
      h[0x84..0x86].copy_from_slice(&m.to_le_bytes());
      h
    };
    for (name, bytes, want) in [
      ("x", elf(62), "x86_64"),
      ("a", elf(183), "aarch64"),
      ("w", pe(0x8664), "x86_64"),
      ("wa", pe(0xaa64), "aarch64"),
    ] {
      let p = dir.path().join(name);
      std::fs::write(&p, bytes).unwrap();
      assert_eq!(machine_of(&p).unwrap(), want);
    }
    let p = dir.path().join("text");
    std::fs::write(&p, "#!/bin/sh\n").unwrap();
    assert!(machine_of(&p).is_err());
    // This test's own program is for this computer.
    check_machine(&std::env::current_exe().unwrap()).unwrap();
    let other = if std::env::consts::ARCH == "aarch64" {
      62
    } else {
      183
    };
    let p = dir.path().join("other");
    std::fs::write(&p, elf(other)).unwrap();
    let e = check_machine(&p).unwrap_err().to_string();
    assert!(e.contains("this computer needs"), "{e}");
  }
}
