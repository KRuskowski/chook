//! The container of an Office file: a ZIP of XML parts (Office Open XML,
//! OpenDocument), or an OLE compound file (Excel 97-2003, and every
//! password-protected Office Open XML file).
//!
//! A ZIP is read within [`Limits`]: how many entries, how many bytes one
//! entry and all of them may unpack to. The bytes are counted as they
//! are unpacked, not taken from the sizes the archive states, so a
//! "zip bomb" (a small file that unpacks to gigabytes) stops at the
//! limit whatever its headers say.

use std::collections::HashMap;
use std::io::{Cursor, Read};

use anyhow::{Result, anyhow, bail};
use zip::ZipArchive;

/// How much a ZIP may unpack to.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
  /// Entries of the archive.
  pub entries: usize,
  /// Bytes one entry unpacks to.
  pub entry_bytes: u64,
  /// Bytes all entries read unpack to together.
  pub total_bytes: u64,
}

/// The limits chook reads Office files with: far above any real
/// document (a 32 MB workbook unpacks to some 300 MB at most).
pub const LIMITS: Limits = Limits {
  entries: 20_000,
  entry_bytes: 384 * 1024 * 1024,
  total_bytes: 768 * 1024 * 1024,
};

/// The first bytes of a ZIP (a local file header).
pub fn is_zip(bytes: &[u8]) -> bool {
  bytes.starts_with(b"PK\x03\x04")
}

/// The first bytes of an OLE compound file.
pub fn is_cfb(bytes: &[u8]) -> bool {
  bytes.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1])
}

/// A ZIP package; see the module docs.
pub struct Package<'a> {
  zip: ZipArchive<Cursor<&'a [u8]>>,
  /// Entry names by their lower-case form (Office matches part names
  /// without regard to case).
  names: HashMap<String, String>,
  limits: Limits,
  used: u64,
}

impl<'a> Package<'a> {
  /// Opens a ZIP within `limits`. An archive with encrypted entries is
  /// refused (`encrypted` in the error).
  pub fn open(bytes: &'a [u8], limits: Limits) -> Result<Package<'a>> {
    let mut zip = ZipArchive::new(Cursor::new(bytes))
      .map_err(|e| anyhow!("the file is damaged (not a readable ZIP: {e})"))?;
    if zip.len() > limits.entries {
      bail!(
        "the file holds {} parts, more than the {} chook reads (a damaged \
         or hostile file?)",
        zip.len(),
        limits.entries
      );
    }
    let mut names = HashMap::new();
    for i in 0..zip.len() {
      let f = zip
        .by_index_raw(i)
        .map_err(|e| anyhow!("the file is damaged: {e}"))?;
      if f.encrypted() {
        bail!("encrypted: its parts are encrypted with a password");
      }
      let name = String::from_utf8_lossy(f.name_raw())
        .trim_start_matches('/')
        .to_string();
      names.insert(name.to_lowercase(), name);
    }
    Ok(Package {
      zip,
      names,
      limits,
      used: 0,
    })
  }

  /// Whether part `name` exists.
  pub fn has(&self, name: &str) -> bool {
    self.names.contains_key(&norm(name))
  }

  /// The names of the parts.
  pub fn names(&self) -> Vec<String> {
    let mut v: Vec<String> = self.names.values().cloned().collect();
    v.sort();
    v
  }

  /// The bytes of part `name` (none: there is no such part), within the
  /// limits.
  pub fn bytes(&mut self, name: &str) -> Result<Option<Vec<u8>>> {
    let Some(real) = self.names.get(&norm(name)).cloned() else {
      return Ok(None);
    };
    let left = self.limits.total_bytes.saturating_sub(self.used);
    let cap = self.limits.entry_bytes.min(left);
    let mut f = self
      .zip
      .by_name(&real)
      .map_err(|e| anyhow!("the file is damaged ({real}: {e})"))?;
    let mut out = Vec::new();
    (&mut f)
      .take(cap + 1)
      .read_to_end(&mut out)
      .map_err(|e| anyhow!("the file is damaged ({real}: {e})"))?;
    if out.len() as u64 > cap {
      bail!(too_large(&self.limits));
    }
    self.used += out.len() as u64;
    Ok(Some(out))
  }

  /// The text of part `name` (UTF-8; a byte order mark is dropped).
  pub fn text(&mut self, name: &str) -> Result<Option<String>> {
    Ok(self.bytes(name)?.map(|b| {
      let b = b.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&b);
      String::from_utf8_lossy(b).into_owned()
    }))
  }

  /// The XML tree of part `name`.
  pub fn xml(&mut self, name: &str) -> Result<Option<super::xml::Node>> {
    match self.text(name)? {
      Some(t) => super::xml::parse(&t)
        .map(Some)
        .map_err(|e| anyhow!("{name}: {e:#}")),
      None => Ok(None),
    }
  }

  /// Unpacks every entry once, counting, without keeping anything:
  /// whether the whole archive stays within the limits. For readers
  /// that unpack the archive themselves (calamine).
  pub fn check_all(&mut self) -> Result<()> {
    let mut total = 0u64;
    let mut sink = [0u8; 64 * 1024];
    for i in 0..self.zip.len() {
      let mut f = self
        .zip
        .by_index(i)
        .map_err(|e| anyhow!("the file is damaged: {e}"))?;
      let mut entry = 0u64;
      loop {
        let n = f
          .read(&mut sink)
          .map_err(|e| anyhow!("the file is damaged (entry {i}: {e})"))?;
        if n == 0 {
          break;
        }
        entry += n as u64;
        total += n as u64;
        if entry > self.limits.entry_bytes || total > self.limits.total_bytes {
          bail!(too_large(&self.limits));
        }
      }
    }
    Ok(())
  }

  /// The relationships of part `part` (`word/document.xml` →
  /// `word/_rels/document.xml.rels`): id → target, resolved against the
  /// part's folder unless external.
  pub fn rels(&mut self, part: &str) -> Result<HashMap<String, Rel>> {
    let (dir, file) = part.rsplit_once('/').unwrap_or(("", part));
    let rels_name = if dir.is_empty() {
      format!("_rels/{file}.rels")
    } else {
      format!("{dir}/_rels/{file}.rels")
    };
    let mut out = HashMap::new();
    let Some(root) = self.xml(&rels_name)? else {
      return Ok(out);
    };
    for r in root.children("Relationship") {
      let (Some(id), Some(target)) = (r.attr("Id"), r.attr("Target")) else {
        continue;
      };
      let external = r.attr("TargetMode") == Some("External");
      let target = if external {
        target.to_string()
      } else {
        resolve(dir, target)
      };
      out.insert(
        id.to_string(),
        Rel {
          kind: r
            .attr("Type")
            .unwrap_or("")
            .rsplit('/')
            .next()
            .unwrap_or("")
            .to_string(),
          target,
          external,
        },
      );
    }
    Ok(out)
  }
}

/// A relationship of a part.
#[derive(Debug, Clone, PartialEq)]
pub struct Rel {
  /// The last part of its type: `officeDocument`, `hyperlink`,
  /// `footnotes`, `slide`, `notesSlide`, `header`.
  pub kind: String,
  /// A part's name in the package, or an external address.
  pub target: String,
  pub external: bool,
}

fn too_large(l: &Limits) -> String {
  format!(
    "the file unpacks to more than {} (a zip bomb, or far larger than any \
     document chook reads)",
    crate::attach::size_label(l.entry_bytes.min(l.total_bytes))
  )
}

fn norm(name: &str) -> String {
  name.trim_start_matches('/').to_lowercase()
}

/// A relationship target relative to folder `dir`, as a part name:
/// `../media/a.png` from `word` is `media/a.png`; `/ppt/slides/s.xml`
/// is absolute.
pub fn resolve(dir: &str, target: &str) -> String {
  let mut parts: Vec<&str> = if target.starts_with('/') {
    Vec::new()
  } else {
    dir.split('/').filter(|s| !s.is_empty()).collect()
  };
  for seg in target.split('/') {
    match seg {
      "" | "." => {}
      ".." => {
        parts.pop();
      }
      s => parts.push(s),
    }
  }
  parts.join("/")
}

/// What an OLE compound file holds, as far as chook cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compound {
  /// A password-protected Office Open XML file (`EncryptedPackage`).
  Encrypted,
  /// An Excel 97-2003 workbook.
  Xls,
  /// A Word 97-2003 document.
  Doc,
  /// A PowerPoint 97-2003 presentation.
  Ppt,
  /// Something else.
  Other,
}

/// Looks into an OLE compound file.
pub fn compound(bytes: &[u8]) -> Compound {
  let Ok(cf) = cfb::CompoundFile::open(Cursor::new(bytes)) else {
    return Compound::Other;
  };
  let has = |name: &str| cf.exists(format!("/{name}"));
  if has("EncryptedPackage") {
    Compound::Encrypted
  } else if has("Workbook") || has("Book") {
    Compound::Xls
  } else if has("WordDocument") {
    Compound::Doc
  } else if has("PowerPoint Document") {
    Compound::Ppt
  } else {
    Compound::Other
  }
}

/// The stream `name` of an OLE compound file, at most `limit` bytes.
pub fn stream(bytes: &[u8], name: &str, limit: u64) -> Result<Vec<u8>> {
  let mut cf = cfb::CompoundFile::open(Cursor::new(bytes))
    .map_err(|e| anyhow!("the file is damaged: {e}"))?;
  let mut s = cf
    .open_stream(format!("/{name}"))
    .map_err(|e| anyhow!("the file is damaged: {e}"))?;
  let mut out = Vec::new();
  (&mut s).take(limit + 1).read_to_end(&mut out)?;
  if out.len() as u64 > limit {
    bail!("the file is too large to read");
  }
  Ok(out)
}
