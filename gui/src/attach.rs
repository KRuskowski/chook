//! Files for the next message and the pictures of the conversation.
//!
//! A file the user attaches (the paperclip, a drop onto the window, a
//! paste, a screenshot) becomes a [`Draft`]: its bytes, as they go to
//! `chook serve` in `turn/send` (base64), what it is, and for an image a
//! thumbnail for its chip. chook itself makes the image smaller and drops
//! its metadata before the model gets it; the chip's estimate of the
//! tokens uses the same limits (`chook_protocol::attach`).
//!
//! The pictures (the chips' thumbnails, the images of the conversation,
//! the larger view) are kept in gloomy's table of pictures from memory
//! ([`gloomy_core::images`]) under the keys made here.

use std::path::Path;

use chook_protocol::{Attachment, AttachmentInput, AttachmentKind, attach};

/// Largest thumbnail edge of a chip, in pixels.
pub const CHIP_THUMB: u32 = 96;

/// What a draft is.
#[derive(Debug, Clone, PartialEq)]
pub enum Kind {
  /// An image of `width` x `height` pixels as attached.
  Image {
    width: u32,
    height: u32,
  },
  Text {
    lines: usize,
    chars: usize,
  },
  /// A PDF; `pages` as counted in the file (an estimate).
  Pdf {
    pages: u32,
  },
  /// An Office document (`Word document`, `Excel workbook`), which
  /// chook converts to text: told by its name and its container (a ZIP,
  /// an OLE file), as the app does not read it.
  Office {
    what: &'static str,
  },
}

/// A file waiting for the next message.
#[derive(Debug, Clone, PartialEq)]
pub struct Draft {
  pub name: String,
  pub bytes: Vec<u8>,
  pub kind: Kind,
  /// The key of its thumbnail in gloomy's pictures (images only).
  pub thumb: Option<String>,
}

/// PNG, JPEG, GIF, WebP.
fn is_image(b: &[u8]) -> bool {
  b.starts_with(b"\x89PNG\r\n\x1a\n")
    || b.starts_with(&[0xFF, 0xD8, 0xFF])
    || b.starts_with(b"GIF87a")
    || b.starts_with(b"GIF89a")
    || (b.len() >= 12 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP")
}

/// What an Office document called `name` is, by its extension, when its
/// bytes are a ZIP or an OLE compound file.
fn office(name: &str, b: &[u8]) -> Option<&'static str> {
  let container = b.starts_with(b"PK\x03\x04")
    || b.starts_with(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
  if !container {
    return None;
  }
  let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
  Some(match ext.as_str() {
    "docx" | "docm" | "dotx" | "dotm" => "Word document",
    "xlsx" | "xlsm" | "xltx" | "xltm" | "xlsb" | "xls" | "xlt" => {
      "Excel workbook"
    }
    "pptx" | "pptm" | "potx" | "ppsx" | "ppsm" => "PowerPoint presentation",
    "odt" | "ott" => "OpenDocument text",
    "ods" | "ots" => "OpenDocument spreadsheet",
    "odp" | "otp" => "OpenDocument presentation",
    _ => return None,
  })
}

/// Office's lock file beside an open document (`~$budget.xlsx`).
fn is_lock_file(name: &str) -> bool {
  name.starts_with("~$") || (name.starts_with(".~lock.") && name.ends_with('#'))
}

fn is_pdf(b: &[u8]) -> bool {
  b[..b.len().min(1024)].windows(5).any(|w| w == b"%PDF-")
}

/// Pages of a PDF, counted roughly (`/Type /Page` objects), at least 1.
fn pdf_pages(b: &[u8]) -> u32 {
  let mut n = 0u32;
  for (i, _) in b
    .windows(10)
    .enumerate()
    .filter(|(_, w)| w == b"/Type/Page" || *w == b"/Type /Pag")
  {
    let rest = &b[i + 10..b.len().min(i + 13)];
    // Not `/Pages`.
    if !rest.starts_with(b"s") && !rest.starts_with(b"es") {
      n += 1;
    }
  }
  n.max(1)
}

/// The base name of a path, at most 120 characters, without control
/// characters.
pub fn clean_name(name: &str) -> String {
  let base = name
    .rsplit(['/', '\\'])
    .find(|s| !s.trim().is_empty())
    .unwrap_or("file");
  let clean: String =
    base.chars().filter(|c| !c.is_control()).take(120).collect();
  if clean.trim().is_empty() {
    "file".into()
  } else {
    clean
  }
}

/// A counter for the keys of draft thumbnails.
fn next_key() -> String {
  use std::sync::atomic::{AtomicU64, Ordering};
  static N: AtomicU64 = AtomicU64::new(1);
  format!("chook-draft:{}", N.fetch_add(1, Ordering::Relaxed))
}

/// Makes a draft of a file called `name`; the error says why it cannot
/// be attached.
pub fn draft(name: &str, bytes: Vec<u8>) -> Result<Draft, String> {
  let name = clean_name(name);
  if bytes.len() > attach::MAX_FILE_BYTES {
    return Err(format!(
      "{name} is {}; chook attaches files of up to {}",
      attach::size_label(bytes.len() as u64),
      attach::size_label(attach::MAX_FILE_BYTES as u64)
    ));
  }
  if is_lock_file(&name) {
    return Err(format!(
      "{name} is the lock file Office keeps while a document is open, not \
       a document; attach the document itself"
    ));
  }
  let kind = if let Some(what) = office(&name, &bytes) {
    Kind::Office { what }
  } else if is_image(&bytes) {
    let img = image::load_from_memory(&bytes)
      .map_err(|e| format!("cannot read the image {name}: {e}"))?;
    Kind::Image {
      width: img.width(),
      height: img.height(),
    }
  } else if is_pdf(&bytes) {
    Kind::Pdf {
      pages: pdf_pages(&bytes),
    }
  } else {
    let body = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    match std::str::from_utf8(body) {
      Ok(text) if !text.contains('\0') => Kind::Text {
        lines: text.lines().count(),
        chars: text.len(),
      },
      _ => {
        return Err(format!(
          "{name} cannot be attached: images (PNG, JPEG, WebP, GIF), PDFs, \
           text files and Office documents (Word, Excel, PowerPoint, \
           OpenDocument) can"
        ));
      }
    }
  };
  let thumb = match kind {
    Kind::Image { .. } => thumbnail(&bytes, CHIP_THUMB).map(|small| {
      let key = next_key();
      gloomy_core::images::insert(&key, small);
      key
    }),
    _ => None,
  };
  Ok(Draft {
    name,
    bytes,
    kind,
    thumb,
  })
}

/// Reads a file to attach.
pub fn draft_of_file(path: &Path) -> Result<Draft, String> {
  let meta = std::fs::metadata(path)
    .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
  if !meta.is_file() {
    return Err(format!("{} is not a file", path.display()));
  }
  if meta.len() > attach::MAX_FILE_BYTES as u64 {
    return Err(format!(
      "{} is {}; chook attaches files of up to {}",
      path.display(),
      attach::size_label(meta.len()),
      attach::size_label(attach::MAX_FILE_BYTES as u64)
    ));
  }
  let bytes = std::fs::read(path)
    .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
  draft(&path.to_string_lossy(), bytes)
}

/// An image from the clipboard (RGBA) as a PNG draft.
pub fn draft_of_pixels(
  name: &str,
  width: usize,
  height: usize,
  rgba: Vec<u8>,
) -> Result<Draft, String> {
  let img = image::RgbaImage::from_raw(width as u32, height as u32, rgba)
    .ok_or("the clipboard's image is broken")?;
  let mut png = std::io::Cursor::new(Vec::new());
  image::DynamicImage::ImageRgba8(img)
    .write_to(&mut png, image::ImageFormat::Png)
    .map_err(|e| e.to_string())?;
  draft(name, png.into_inner())
}

/// A picture scaled to at most `edge` pixels on its long edge.
pub fn thumbnail(bytes: &[u8], edge: u32) -> Option<image::RgbaImage> {
  let img = image::load_from_memory(bytes).ok()?;
  let (w, h) = (img.width().max(1), img.height().max(1));
  let scale = (edge as f32 / w.max(h) as f32).min(1.0);
  let small = img.resize(
    ((w as f32 * scale).round() as u32).max(1),
    ((h as f32 * scale).round() as u32).max(1),
    image::imageops::FilterType::Triangle,
  );
  Some(small.to_rgba8())
}

impl Draft {
  /// About how many prompt tokens it takes with `model`.
  pub fn tokens(&self, model: &str, vision: Option<bool>) -> u64 {
    match self.kind {
      Kind::Image { width, height } => {
        if vision == Some(false) {
          return 20;
        }
        let (w, h) = attach::fit(width, height);
        attach::image_tokens(model, w, h)
      }
      Kind::Text { chars, .. } => {
        (chars.min(200 * 1024) as u64).div_ceil(4) + 20
      }
      Kind::Pdf { pages } => {
        // Text of a page: about 500 tokens.
        attach::pdf_tokens(model, pages, "") + pages as u64 * 500
      }
      Kind::Office { .. } => {
        (self.office_text_bytes().min(200 * 1024)).div_ceil(4) + 60
      }
    }
  }

  /// About how many bytes of text an Office document converts to, by
  /// its size (an estimate: the file is compressed XML, pictures
  /// included): a workbook grows, a presentation is mostly pictures.
  fn office_text_bytes(&self) -> u64 {
    let size = self.bytes.len() as u64;
    match self.kind {
      Kind::Office { what } if what.ends_with("workbook") => size * 2,
      Kind::Office { what } if what.ends_with("spreadsheet") => size * 2,
      Kind::Office { what } if what.ends_with("presentation") => size / 20,
      _ => size / 2,
    }
  }

  pub fn is_image(&self) -> bool {
    matches!(self.kind, Kind::Image { .. })
  }

  /// Whether chook indexes it instead of sending it whole, by the limits
  /// it uses (`chook_protocol::attach`), as far as the app can tell: a
  /// PDF's text is guessed at 2,000 bytes a page, and the Claude API (the
  /// one that reads PDFs) is told by the model's name. `documents`: the
  /// session indexes files at all.
  pub fn indexed(&self, model: &str, documents: bool) -> bool {
    if !documents {
      return false;
    }
    match self.kind {
      Kind::Image { .. } => false,
      Kind::Text { chars, .. } => attach::indexes_text(chars as u64),
      Kind::Pdf { pages } => attach::indexes_pdf(
        pages,
        self.bytes.len() as u64,
        pages as u64 * 2000,
        model.to_lowercase().contains("claude"),
      ),
      Kind::Office { .. } => attach::indexes_text(self.office_text_bytes()),
    }
  }

  /// `1280×720`, `12 lines`, `PDF, 3 pages`.
  pub fn what(&self) -> String {
    let s = |n: u64| if n == 1 { "" } else { "s" };
    match self.kind {
      Kind::Image { width, height } => format!("{width}×{height}"),
      Kind::Text { lines, .. } => format!("{lines} line{}", s(lines as u64)),
      Kind::Pdf { pages } => format!("PDF, {pages} page{}", s(pages as u64)),
      Kind::Office { what } => what.to_string(),
    }
  }

  /// What `turn/send` takes.
  pub fn input(&self) -> AttachmentInput {
    AttachmentInput {
      name: Some(self.name.clone()),
      data: Some(encode(&self.bytes)),
      path: None,
    }
  }

  /// Frees its thumbnail.
  pub fn forget(&self) {
    if let Some(key) = &self.thumb {
      gloomy_core::images::remove(key);
    }
  }
}

/// A draft back from what was sent (a question the engine handed back).
pub fn draft_of_input(input: &AttachmentInput) -> Option<Draft> {
  let bytes = decode(input.data.as_deref()?)?;
  draft(input.name.as_deref().unwrap_or("file"), bytes).ok()
}

const B64: &[u8; 64] =
  b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Base64, standard alphabet with padding.
pub fn encode(bytes: &[u8]) -> String {
  let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
  for c in bytes.chunks(3) {
    let n = (c[0] as u32) << 16
      | (*c.get(1).unwrap_or(&0) as u32) << 8
      | *c.get(2).unwrap_or(&0) as u32;
    for i in 0..4 {
      if i <= c.len() {
        out.push(B64[(n >> (18 - 6 * i) & 63) as usize] as char);
      } else {
        out.push('=');
      }
    }
  }
  out
}

/// Base64 back to bytes; None for anything that is not base64.
pub fn decode(text: &str) -> Option<Vec<u8>> {
  let mut out = Vec::with_capacity(text.len() / 4 * 3);
  let mut acc = 0u32;
  let mut bits = 0;
  for c in text.bytes() {
    let v = match c {
      b'A'..=b'Z' => c - b'A',
      b'a'..=b'z' => c - b'a' + 26,
      b'0'..=b'9' => c - b'0' + 52,
      b'+' => 62,
      b'/' => 63,
      b'=' => break,
      b'\n' | b'\r' | b' ' => continue,
      _ => return None,
    } as u32;
    acc = (acc << 6) | v;
    bits += 6;
    if bits >= 8 {
      bits -= 8;
      out.push((acc >> bits) as u8);
      acc &= (1 << bits) - 1;
    }
  }
  Some(out)
}

/// A short stable hash of an attachment's data, for its picture keys.
fn hash(text: &str) -> u64 {
  // FNV-1a.
  let mut h = 0xcbf2_9ce4_8422_2325u64;
  for b in text.bytes() {
    h ^= b as u64;
    h = h.wrapping_mul(0x0100_0000_01b3);
  }
  h
}

/// The key of an attachment's thumbnail among gloomy's pictures, put
/// there when it is not yet; with its size. None for files that are not
/// images, or without a thumbnail.
pub fn thumbnail_key(a: &Attachment) -> Option<(String, (u32, u32))> {
  if a.kind != AttachmentKind::Image {
    return None;
  }
  let data = a.thumbnail.as_deref()?;
  let key = format!("chook-thumb:{:016x}", hash(data));
  if let Some(size) = gloomy_core::images::size(&key) {
    return Some((key, size));
  }
  let size = gloomy_core::images::insert_encoded(&key, &decode(data)?).ok()?;
  Some((key, size))
}

/// The key of an attachment's full image (as the model got it), put
/// there when it is not yet; with its size.
pub fn full_key(a: &Attachment) -> Option<(String, (u32, u32))> {
  let data = a.data.as_deref().or(a.thumbnail.as_deref())?;
  let key = format!("chook-full:{:016x}", hash(data));
  if let Some(size) = gloomy_core::images::size(&key) {
    return Some((key, size));
  }
  let size = gloomy_core::images::insert_encoded(&key, &decode(data)?).ok()?;
  Some((key, size))
}

/// `plot.png · 1280×720 · 1.2 MB`, for a file of the conversation that
/// is not shown as a picture.
pub fn describe(a: &Attachment) -> String {
  if let Some(d) = &a.document {
    let what = match (a.pages, a.lines) {
      (Some(p), _) => format!("{p} page{}", if p == 1 { "" } else { "s" }),
      (None, Some(l)) => format!("{l} line{}", if l == 1 { "" } else { "s" }),
      _ => "text".into(),
    };
    return format!(
      "{} · indexed · {what} · {} · {} passages",
      a.name,
      attach::size_label(a.size),
      d.chunks
    );
  }
  let what = match a.kind {
    AttachmentKind::Image => {
      format!("{}×{}", a.width.unwrap_or(0), a.height.unwrap_or(0))
    }
    AttachmentKind::Text => {
      let n = a.lines.unwrap_or(0);
      format!("{n} line{}", if n == 1 { "" } else { "s" })
    }
    AttachmentKind::Pdf => {
      let n = a.pages.unwrap_or(0);
      format!("PDF, {n} page{}", if n == 1 { "" } else { "s" })
    }
  };
  format!("{} · {what} · {}", a.name, attach::size_label(a.size))
}

#[cfg(test)]
mod tests {
  use super::*;

  fn png(w: u32, h: u32) -> Vec<u8> {
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(image::RgbImage::new(w, h))
      .write_to(&mut out, image::ImageFormat::Png)
      .unwrap();
    out.into_inner()
  }

  #[test]
  fn base64_round_trips() {
    for n in 0..20 {
      let bytes: Vec<u8> = (0..n).map(|i| (i * 37 % 256) as u8).collect();
      assert_eq!(decode(&encode(&bytes)).unwrap(), bytes, "{n}");
    }
    assert_eq!(encode(b"hi"), "aGk=");
    assert_eq!(decode("a\nGk=").unwrap(), b"hi");
    assert!(decode("a*b").is_none());
  }

  #[test]
  fn drafts_know_what_they_are() {
    let img = draft("/home/me/Downloads/shot.png", png(3000, 1000)).unwrap();
    assert_eq!(img.name, "shot.png");
    assert_eq!(img.what(), "3000×1000");
    let key = img.thumb.clone().unwrap();
    assert_eq!(gloomy_core::images::size(&key), Some((96, 32)));
    // Sent at 1568 × 522: Claude counts its patches.
    assert_eq!(img.tokens("claude-opus-5-5", Some(true)), 56 * 19);
    assert_eq!(img.tokens("gpt-oss", Some(false)), 20);
    img.forget();
    assert!(!gloomy_core::images::contains(&key));
    let text = draft("notes.md", b"a\nb\n".to_vec()).unwrap();
    assert_eq!(text.kind, Kind::Text { lines: 2, chars: 4 });
    assert_eq!(text.what(), "2 lines");
    let pdf = draft(
      "x.pdf",
      b"%PDF-1.4 /Type /Pages /Type /Page x /Type /Page y".to_vec(),
    )
    .unwrap();
    assert_eq!(pdf.kind, Kind::Pdf { pages: 2 });
    let e = draft("a.bin", b"\x7fELF\x00\x01".to_vec()).unwrap_err();
    assert!(e.contains("cannot be attached"), "{e}");
    let input = text.input();
    assert_eq!(input.name.as_deref(), Some("notes.md"));
    assert_eq!(draft_of_input(&input).unwrap().bytes, b"a\nb\n");
  }

  #[test]
  fn office_documents_can_be_attached() {
    // The engine converts them; the app tells them by their name and
    // container (a ZIP, an OLE file).
    let zip = b"PK\x03\x04\x14\x00\x00\x00 the rest of a workbook".to_vec();
    let d = draft("C:\\Users\\me\\budget.xlsx", zip.clone()).unwrap();
    assert_eq!(d.name, "budget.xlsx");
    assert_eq!(
      d.kind,
      Kind::Office {
        what: "Excel workbook"
      }
    );
    assert_eq!(d.what(), "Excel workbook");
    assert!(d.tokens("claude-opus-5-5", None) > 0);
    let ole = b"\xD0\xCF\x11\xE0\xA1\xB1\x1A\xE1 old".to_vec();
    let d = draft("old.xls", ole).unwrap();
    assert_eq!(
      d.kind,
      Kind::Office {
        what: "Excel workbook"
      }
    );
    let d = draft("notes.odt", zip.clone()).unwrap();
    assert_eq!(d.what(), "OpenDocument text");
    let d = draft("deck.pptx", zip.clone()).unwrap();
    assert_eq!(d.what(), "PowerPoint presentation");
    // A ZIP that is not named as an Office document is not one.
    let e = draft("bundle.zip", zip).unwrap_err();
    assert!(e.contains("cannot be attached"), "{e}");
    assert!(e.contains("Office documents"), "{e}");
    // Office keeps a lock file beside an open document: not a document.
    let e = draft("~$budget.xlsx", b"owner".to_vec()).unwrap_err();
    assert!(e.contains("lock file"), "{e}");
  }

  #[test]
  fn pasted_pixels_become_a_png() {
    let d = draft_of_pixels("pasted.png", 2, 1, vec![255; 8]).unwrap();
    assert!(d.bytes.starts_with(b"\x89PNG"));
    assert_eq!(d.what(), "2×1");
    assert!(draft_of_pixels("x.png", 2, 2, vec![0; 3]).is_err());
  }
}
