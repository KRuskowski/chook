//! Files for the model: images, PDFs and text files that the user
//! attaches to a question, or that `read_file` hands back.
//!
//! [`from_bytes`] looks at a file's first bytes (not its name) and makes
//! an [`Attachment`] of it, the form that is kept with the conversation
//! and sent to the provider:
//!
//! - **Images** (PNG, JPEG, WebP, GIF) are decoded, turned upright by
//!   their EXIF orientation, scaled down to fit
//!   [`chook_protocol::attach::fit`] and written again as PNG (drawings,
//!   screenshots, anything with transparency) or JPEG (photos). Writing
//!   them again leaves every piece of metadata behind: EXIF with the
//!   camera and the GPS position, XMP, comments, colour profiles.
//! - **Text** (any UTF-8 without NUL bytes) is kept up to [`TEXT_LIMIT`],
//!   with a note when it was cut.
//! - **PDFs** keep the file (a document block for the Claude Messages
//!   API) and its text (for the others, which then lose the layout and
//!   the pictures).
//! - **Office documents** (Word, Excel, PowerPoint, OpenDocument) are
//!   converted to Markdown text ([`crate::office`]) and go on as text
//!   files do, with a first line that says what they were and that the
//!   text is the file as last saved.
//! - A text or PDF too large to send whole becomes a **document**
//!   ([`Content::Document`]) when the session can index it: the model
//!   gets an outline and searches the text with tools (see
//!   [`crate::documents`]). Until then [`Attachment::full`] holds the
//!   whole text, which is never saved.
//! - Anything else is refused with a message saying what can be attached.
//!
//! The functions at the end turn attachments into request content for
//! both protocols; a model that does not see images gets a line saying
//! that an image was left out instead.

use std::io::Cursor;

use anyhow::{Result, bail};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use chook_protocol as p;
use image::{
  DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, imageops,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub use chook_protocol::attach::{
  MAX_FILE_BYTES, MAX_FILES, THUMBNAIL_EDGE, fit, image_tokens, pdf_tokens,
  size_label, text_tokens,
};

/// Most bytes of a text file (or of a PDF's text) that are sent.
pub const TEXT_LIMIT: usize = 200 * 1024;
/// Largest encoded image that is sent: 5 MB once in base64, the smallest
/// limit of the providers chook talks to (the Claude API on Bedrock).
pub const IMAGE_BYTES: usize = 3_750_000;
/// JPEG quality of photos.
const JPEG_QUALITY: u8 = 85;
/// Largest image that is decoded at all, per edge.
const DECODE_EDGE: u32 = 24_000;
/// Most memory decoding one image may take.
const DECODE_ALLOC: u64 = 1024 * 1024 * 1024;

/// A file as it is kept with the conversation and sent to the model.
/// Two attachments are equal when what is kept of them is: their
/// [`Attachment::full`] text does not count.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Attachment {
  /// The file name, e.g. `plot.png`.
  pub name: String,
  /// Bytes of the file as it was attached.
  pub size: u64,
  #[serde(flatten)]
  pub content: Content,
  /// What the user should know about it (a cut text, a GIF's frames).
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub note: Option<String>,
  /// The whole text of a text file or PDF, for indexing it as a document
  /// ([`crate::documents::prepare`]): a text cut to [`TEXT_LIMIT`] (or
  /// shorter) has it all here. Only while the file is on its way; never
  /// saved.
  #[serde(skip)]
  pub full: Option<std::sync::Arc<Full>>,
}

impl PartialEq for Attachment {
  fn eq(&self, other: &Attachment) -> bool {
    self.name == other.name
      && self.size == other.size
      && self.content == other.content
      && self.note == other.note
  }
}

/// The whole text of a file, as [`Attachment::full`] holds it.
#[derive(Debug, Clone, PartialEq)]
pub enum Full {
  /// A text file, without its byte order mark.
  Text(String),
  /// A PDF's text, page by page.
  Pages(Vec<String>),
}

/// What an attachment holds.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum Content {
  /// An image as it is sent: PNG or JPEG, base64.
  Image {
    media_type: String,
    data: String,
    width: u32,
    height: u32,
  },
  /// A text file, cut to [`TEXT_LIMIT`].
  Text {
    text: String,
    #[serde(default)]
    truncated: bool,
  },
  /// A PDF: the file (base64) and its text, cut to [`TEXT_LIMIT`].
  Pdf {
    data: String,
    text: String,
    pages: u32,
    #[serde(default)]
    truncated: bool,
  },
  /// A text or PDF too large to send whole, indexed in the document
  /// store ([`crate::documents`]): the model gets `outline` and finds
  /// passages with `search_document` and `read_document`.
  Document {
    /// The document's id in the store.
    id: String,
    format: p::DocumentFormat,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pages: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lines: Option<u64>,
    /// Passages it was cut into.
    chunks: u32,
    /// About how many tokens the whole text is.
    text_tokens: u64,
    /// What the model gets instead of the text.
    outline: String,
  },
}

/// What the first bytes say a file is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Sniffed {
  Image(ImageFormat),
  Pdf,
  Text,
  /// Some other binary file.
  Other,
}

/// What `bytes` are, by their first bytes. Text is UTF-8 without NUL
/// bytes (a leading byte order mark is fine).
pub fn sniff(bytes: &[u8]) -> Sniffed {
  if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
    return Sniffed::Image(ImageFormat::Png);
  }
  if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
    return Sniffed::Image(ImageFormat::Jpeg);
  }
  if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
    return Sniffed::Image(ImageFormat::Gif);
  }
  if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
    return Sniffed::Image(ImageFormat::WebP);
  }
  // PDF readers accept the header anywhere in the first kilobyte.
  let head = &bytes[..bytes.len().min(1024)];
  if head.windows(5).any(|w| w == b"%PDF-") {
    return Sniffed::Pdf;
  }
  let body = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
  if !body.contains(&0) && std::str::from_utf8(body).is_ok() {
    return Sniffed::Text;
  }
  Sniffed::Other
}

/// Whether `bytes` look like an image chook can attach.
pub fn is_image(bytes: &[u8]) -> bool {
  matches!(sniff(bytes), Sniffed::Image(_))
}

/// Makes an attachment of a file called `name`; see the module.
pub fn from_bytes(name: &str, bytes: &[u8]) -> Result<Attachment> {
  let name = clean_name(name);
  if bytes.len() > MAX_FILE_BYTES {
    bail!(
      "`{name}` is {}; chook attaches files of up to {}",
      size_label(bytes.len() as u64),
      size_label(MAX_FILE_BYTES as u64)
    );
  }
  if crate::office::maybe(bytes)
    && crate::office::detect(&name, bytes).is_some()
  {
    return office(&name, bytes);
  }
  match sniff(bytes) {
    Sniffed::Image(format) => image(&name, bytes, format),
    Sniffed::Pdf => pdf(&name, bytes),
    Sniffed::Text => Ok(text(&name, bytes)),
    Sniffed::Other => bail!(
      "`{name}` is not a file chook can attach: images (PNG, JPEG, WebP, \
       GIF), PDFs, text files (UTF-8) and Office documents (Word, Excel, \
       PowerPoint, OpenDocument) can be attached"
    ),
  }
}

/// An Office document as its text, with the line that says what it was
/// ([`crate::office::Converted::banner`]); large ones are indexed like
/// any large text.
fn office(name: &str, bytes: &[u8]) -> Result<Attachment> {
  let c = crate::office::convert(name, bytes)?;
  let all = c.with_banner(name);
  let (text, truncated) = cut(&all, TEXT_LIMIT);
  let mut note = format!(
    "converted from {} (.{}) to text",
    c.format.label(),
    c.format.ext()
  );
  if truncated {
    note.push_str(&format!(
      "; only the first {} of {} of text are sent",
      size_label(text.len() as u64),
      size_label(all.len() as u64)
    ));
  }
  Ok(Attachment {
    name: name.to_string(),
    size: bytes.len() as u64,
    content: Content::Text {
      text: text.to_string(),
      truncated,
    },
    note: Some(note),
    full: Some(std::sync::Arc::new(Full::Text(all))),
  })
}

/// The base name of a path or URL, without control characters, at most
/// 120 characters; `file` when nothing is left.
pub fn clean_name(name: &str) -> String {
  let base = name
    .rsplit(['/', '\\'])
    .find(|s| !s.trim().is_empty())
    .unwrap_or("");
  let clean: String =
    base.chars().filter(|c| !c.is_control()).take(120).collect();
  match clean.trim() {
    "" => "file".to_string(),
    t => t.to_string(),
  }
}

fn image(name: &str, bytes: &[u8], format: ImageFormat) -> Result<Attachment> {
  let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
  let mut limits = Limits::default();
  limits.max_image_width = Some(DECODE_EDGE);
  limits.max_image_height = Some(DECODE_EDGE);
  limits.max_alloc = Some(DECODE_ALLOC);
  reader.limits(limits);
  let unreadable = |e: image::ImageError| {
    anyhow::anyhow!("cannot read the image `{name}`: {e}")
  };
  let mut decoder = reader.into_decoder().map_err(unreadable)?;
  let orientation = decoder
    .orientation()
    .unwrap_or(image::metadata::Orientation::NoTransforms);
  let mut img = DynamicImage::from_decoder(decoder).map_err(unreadable)?;
  img.apply_orientation(orientation);
  let mut notes = Vec::new();
  if format == ImageFormat::Gif && gif_frames(bytes) > 1 {
    notes.push("only the first frame of the animation is sent".to_string());
  }
  let (w, h) = (img.width(), img.height());
  let (fw, fh) = fit(w, h);
  if (fw, fh) != (w, h) {
    img = img.resize_exact(fw, fh, imageops::FilterType::Lanczos3);
    notes.push(format!("scaled down from {w}×{h}"));
  }
  let (media_type, data) = encode(&img, format)?;
  Ok(Attachment {
    name: name.to_string(),
    size: bytes.len() as u64,
    content: Content::Image {
      media_type: media_type.to_string(),
      data: STANDARD.encode(&data),
      width: img.width(),
      height: img.height(),
    },
    note: (!notes.is_empty()).then(|| notes.join("; ")),
    full: None,
  })
}

/// How many frames a GIF has (image blocks of the file), counted up to 2.
fn gif_frames(bytes: &[u8]) -> usize {
  let Ok(decoder) = image::codecs::gif::GifDecoder::new(Cursor::new(bytes))
  else {
    return 0;
  };
  use image::AnimationDecoder;
  decoder.into_frames().take(2).filter(|f| f.is_ok()).count()
}

/// Writes `img` as PNG (from PNG and GIF, and whenever it is
/// transparent) or JPEG, within [`IMAGE_BYTES`]. Nothing but the pixels
/// goes into the file.
fn encode(
  img: &DynamicImage,
  source: ImageFormat,
) -> Result<(&'static str, Vec<u8>)> {
  let transparent =
    img.color().has_alpha() && img.to_rgba8().pixels().any(|p| p.0[3] < 255);
  let lossless = matches!(source, ImageFormat::Png | ImageFormat::Gif);
  if lossless || transparent {
    let png = write_png(img)?;
    if png.len() <= IMAGE_BYTES {
      return Ok(("image/png", png));
    }
  }
  // Too big as PNG, or a photo: JPEG, on white where it was transparent.
  let rgb = if transparent {
    flatten_on_white(img)
  } else {
    DynamicImage::ImageRgb8(img.to_rgb8())
  };
  for quality in [JPEG_QUALITY, 70, 55] {
    let jpeg = write_jpeg(&rgb, quality)?;
    if jpeg.len() <= IMAGE_BYTES {
      return Ok(("image/jpeg", jpeg));
    }
  }
  bail!("the image is too large to send even as a JPEG")
}

fn write_png(img: &DynamicImage) -> Result<Vec<u8>> {
  use image::codecs::png::{CompressionType, FilterType, PngEncoder};
  let mut out = Vec::new();
  let encoder = PngEncoder::new_with_quality(
    &mut out,
    CompressionType::Best,
    FilterType::Adaptive,
  );
  // Grey and colour stay as they are; anything else becomes RGB(A).
  let img = match img {
    DynamicImage::ImageLuma8(_)
    | DynamicImage::ImageLumaA8(_)
    | DynamicImage::ImageRgb8(_)
    | DynamicImage::ImageRgba8(_) => img.clone(),
    other if other.color().has_alpha() => {
      DynamicImage::ImageRgba8(other.to_rgba8())
    }
    other => DynamicImage::ImageRgb8(other.to_rgb8()),
  };
  img.write_with_encoder(encoder)?;
  Ok(out)
}

fn write_jpeg(img: &DynamicImage, quality: u8) -> Result<Vec<u8>> {
  let mut out = Vec::new();
  let encoder =
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality);
  img.write_with_encoder(encoder)?;
  Ok(out)
}

fn flatten_on_white(img: &DynamicImage) -> DynamicImage {
  let rgba = img.to_rgba8();
  let mut rgb = image::RgbImage::new(rgba.width(), rgba.height());
  for (x, y, p) in rgba.enumerate_pixels() {
    let a = p.0[3] as u32;
    let mix = |c: u8| ((c as u32 * a + 255 * (255 - a)) / 255) as u8;
    rgb.put_pixel(x, y, image::Rgb([mix(p.0[0]), mix(p.0[1]), mix(p.0[2])]));
  }
  DynamicImage::ImageRgb8(rgb)
}

fn text(name: &str, bytes: &[u8]) -> Attachment {
  let body = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
  let all = String::from_utf8_lossy(body);
  let (text, truncated) = cut(&all, TEXT_LIMIT);
  let note = truncated.then(|| {
    format!(
      "only the first {} of {} are sent",
      size_label(text.len() as u64),
      size_label(body.len() as u64)
    )
  });
  let full = Full::Text(all.to_string());
  Attachment {
    name: name.to_string(),
    size: bytes.len() as u64,
    content: Content::Text {
      text: text.to_string(),
      truncated,
    },
    note,
    full: Some(std::sync::Arc::new(full)),
  }
}

/// The longest start of `s` of at most `max` bytes that ends at a line
/// break (or a character, when the first line is longer), and whether
/// anything was cut.
fn cut(s: &str, max: usize) -> (&str, bool) {
  if s.len() <= max {
    return (s, false);
  }
  let mut end = max;
  while !s.is_char_boundary(end) {
    end -= 1;
  }
  let at_line = s[..end].rfind('\n').map(|i| i + 1).filter(|&i| i > 0);
  (&s[..at_line.unwrap_or(end)], true)
}

/// The text of a PDF, page by page. The extractor is guarded: a PDF it
/// cannot handle gives an error, never a crash.
pub fn pdf_text(bytes: &[u8]) -> Result<Vec<String>> {
  let owned = bytes.to_vec();
  let pages = std::panic::catch_unwind(move || {
    pdf_extract::extract_text_from_mem_by_pages(&owned)
  });
  match pages {
    Ok(Ok(pages)) => Ok(pages),
    Ok(Err(e)) => bail!("{e}"),
    Err(_) => bail!("the PDF reader failed on this file"),
  }
}

fn pdf(name: &str, bytes: &[u8]) -> Result<Attachment> {
  let pages = match pdf_text(bytes) {
    Ok(pages) => pages,
    Err(e) => bail!("cannot read the PDF `{name}`: {e}"),
  };
  let count = u32::try_from(pages.len()).unwrap_or(u32::MAX);
  let all = join_pages(&pages);
  let (text, truncated) = cut(&all, TEXT_LIMIT);
  let text = text.to_string();
  let mut notes = Vec::new();
  if all.trim().is_empty() {
    notes.push("no text found (a scan?)".to_string());
  }
  if truncated {
    notes.push(format!(
      "only the first {} of its text are sent",
      size_label(text.len() as u64)
    ));
  }
  Ok(Attachment {
    name: name.to_string(),
    size: bytes.len() as u64,
    content: Content::Pdf {
      data: STANDARD.encode(bytes),
      text,
      pages: count,
      truncated,
    },
    note: (!notes.is_empty()).then(|| notes.join("; ")),
    full: Some(std::sync::Arc::new(Full::Pages(pages))),
  })
}

/// Pages one after the other, each under a `[page N]` line.
pub fn join_pages(pages: &[String]) -> String {
  let mut all = String::new();
  for (n, page) in pages.iter().enumerate() {
    let page = page.trim();
    if page.is_empty() {
      continue;
    }
    if !all.is_empty() {
      all.push_str("\n\n");
    }
    all.push_str(&format!("[page {}]\n{page}", n + 1));
  }
  all
}

impl Attachment {
  pub fn kind(&self) -> p::AttachmentKind {
    match self.content {
      Content::Image { .. } => p::AttachmentKind::Image,
      Content::Text { .. } => p::AttachmentKind::Text,
      Content::Pdf { .. } => p::AttachmentKind::Pdf,
      Content::Document { format, .. } => match format {
        p::DocumentFormat::Pdf => p::AttachmentKind::Pdf,
        _ => p::AttachmentKind::Text,
      },
    }
  }

  /// Whether this is an indexed document (see [`Content::Document`]).
  pub fn is_document(&self) -> bool {
    matches!(self.content, Content::Document { .. })
  }

  pub fn is_image(&self) -> bool {
    matches!(self.content, Content::Image { .. })
  }

  pub fn media_type(&self) -> &str {
    match &self.content {
      Content::Image { media_type, .. } => media_type,
      Content::Text { .. } => "text/plain",
      Content::Pdf { .. } => "application/pdf",
      Content::Document { format, .. } => match format {
        p::DocumentFormat::Pdf => "application/pdf",
        _ => "text/plain",
      },
    }
  }

  /// About how many prompt tokens it takes with `model` (`vision` false:
  /// the line that stands in for an image).
  pub fn tokens(&self, model: &str, vision: bool) -> u64 {
    match &self.content {
      Content::Image { width, height, .. } if vision => {
        image_tokens(model, *width, *height)
      }
      Content::Image { .. } => 20,
      Content::Text { text, .. } => text_tokens(text) + 20,
      Content::Pdf { text, pages, .. } => {
        if model.to_lowercase().contains("claude") {
          pdf_tokens(model, *pages, text)
        } else {
          text_tokens(text) + 40
        }
      }
      Content::Document { outline, .. } => text_tokens(outline) + 60,
    }
  }

  /// `plot.png, 1280×720, 1.2 MB`; `notes.md, 120 lines, 4 KB`;
  /// `paper.pdf, 12 pages, 2.0 MB`.
  pub fn describe(&self) -> String {
    let size = size_label(self.size);
    match &self.content {
      Content::Image { width, height, .. } => {
        format!("{}, {width}×{height}, {size}", self.name)
      }
      Content::Text { text, .. } => {
        let lines = text.lines().count();
        let s = if lines == 1 { "" } else { "s" };
        format!("{}, {lines} line{s}, {size}", self.name)
      }
      Content::Pdf { pages, .. } => {
        let s = if *pages == 1 { "" } else { "s" };
        format!("{}, {pages} page{s}, {size}", self.name)
      }
      Content::Document {
        pages,
        lines,
        chunks,
        ..
      } => {
        let what = match (pages, lines) {
          (Some(1), _) => "1 page".to_string(),
          (Some(n), _) => format!("{n} pages"),
          (None, Some(1)) => "1 line".to_string(),
          (None, Some(n)) => format!("{n} lines"),
          (None, None) => "text".to_string(),
        };
        format!(
          "{}, {what}, {size}, indexed in {chunks} passages",
          self.name
        )
      }
    }
  }

  /// The image's bytes (PNG or JPEG), for showing it.
  pub fn image_bytes(&self) -> Option<Vec<u8>> {
    match &self.content {
      Content::Image { data, .. } => STANDARD.decode(data).ok(),
      _ => None,
    }
  }

  /// A small PNG of an image, at most [`THUMBNAIL_EDGE`] on its long
  /// edge, for lists and chips.
  pub fn thumbnail(&self, edge: u32) -> Option<Vec<u8>> {
    let bytes = self.image_bytes()?;
    let img = image::load_from_memory(&bytes).ok()?;
    let (w, h) = (img.width(), img.height());
    let scale = (edge as f64 / w.max(h) as f64).min(1.0);
    let small = img.resize(
      ((w as f64 * scale).round() as u32).max(1),
      ((h as f64 * scale).round() as u32).max(1),
      imageops::FilterType::Triangle,
    );
    write_png(&small).ok()
  }

  /// The protocol's form: what clients show. `data` adds the image as
  /// sent, for a larger view.
  pub fn info(&self, model: &str, vision: bool, data: bool) -> p::Attachment {
    let (width, height, pages, lines, truncated) = match &self.content {
      Content::Image { width, height, .. } => {
        (Some(*width), Some(*height), None, None, false)
      }
      Content::Text { text, truncated } => (
        None,
        None,
        None,
        Some(text.lines().count() as u64),
        *truncated,
      ),
      Content::Pdf {
        pages, truncated, ..
      } => (None, None, Some(*pages), None, *truncated),
      Content::Document { pages, lines, .. } => {
        (None, None, *pages, *lines, false)
      }
    };
    let document = match &self.content {
      Content::Document {
        id,
        chunks,
        text_tokens,
        ..
      } => Some(p::DocumentRef {
        id: id.clone(),
        chunks: *chunks,
        text_tokens: *text_tokens,
      }),
      _ => None,
    };
    let thumbnail = self
      .thumbnail(THUMBNAIL_EDGE)
      .map(|png| STANDARD.encode(png));
    let data = match &self.content {
      Content::Image { data: d, .. } if data => Some(d.clone()),
      _ => None,
    };
    p::Attachment {
      name: self.name.clone(),
      kind: self.kind(),
      media_type: self.media_type().to_string(),
      size: self.size,
      width,
      height,
      pages,
      lines,
      tokens: self.tokens(model, vision),
      truncated,
      note: self.note.clone(),
      thumbnail,
      data,
      document,
    }
  }

  /// The attachment as text for the model: a text file or a PDF's text
  /// with its name, or the line that stands in for an image the model
  /// does not get.
  pub fn as_text(&self) -> String {
    match &self.content {
      Content::Image { width, height, .. } => format!(
        "[image `{}` ({width}×{height}) left out: this model does not see \
         images]",
        self.name
      ),
      Content::Text { text, truncated } => {
        let mut out = format!("<file name=\"{}\">\n{text}", self.name);
        if !text.ends_with('\n') {
          out.push('\n');
        }
        if *truncated {
          out.push_str(&format!(
            "[cut off here: the file is {}, only the first {} are \
             included]\n",
            size_label(self.size),
            size_label(text.len() as u64)
          ));
        }
        out.push_str("</file>");
        out
      }
      Content::Pdf {
        text,
        pages,
        truncated,
        ..
      } => {
        let mut out = format!(
          "<file name=\"{}\" pages=\"{pages}\">\n[the text of a PDF; its \
           layout, pictures and charts are lost]\n{text}",
          self.name
        );
        if !text.ends_with('\n') {
          out.push('\n');
        }
        if *truncated {
          out.push_str(&format!(
            "[cut off here: only the first {} of the text are included]\n",
            size_label(text.len() as u64)
          ));
        }
        out.push_str("</file>");
        out
      }
      Content::Document {
        id,
        pages,
        chunks,
        outline,
        ..
      } => {
        let pages =
          pages.map(|n| format!(" pages=\"{n}\"")).unwrap_or_default();
        let mut out = format!(
          "<document name=\"{}\" id=\"{id}\"{pages} passages=\"{chunks}\">\n\
           [too large to include: indexed instead; find what you need with \
           search_document and read it with read_document, and cite the \
           pages or sections you use]\n{outline}",
          self.name
        );
        if !out.ends_with('\n') {
          out.push('\n');
        }
        out.push_str("</document>");
        out
      }
    }
  }

  /// Content parts of the OpenAI chat completions format: an image as a
  /// data URL (or the line for a model without `vision`), anything else
  /// as text.
  pub fn openai_part(&self, vision: bool) -> Value {
    match &self.content {
      Content::Image {
        media_type, data, ..
      } if vision => json!({
        "type": "image_url",
        "image_url": {"url": format!("data:{media_type};base64,{data}")},
      }),
      _ => json!({"type": "text", "text": self.as_text()}),
    }
  }

  /// A content block of the Claude Messages API: an image block, a
  /// document block for a PDF, a text block for text (or for an image
  /// a model without `vision` does not get).
  pub fn anthropic_block(&self, vision: bool) -> Value {
    match &self.content {
      Content::Image {
        media_type, data, ..
      } if vision => json!({
        "type": "image",
        "source": {"type": "base64", "media_type": media_type, "data": data},
      }),
      Content::Pdf { data, .. } => json!({
        "type": "document",
        "source": {
          "type": "base64",
          "media_type": "application/pdf",
          "data": data,
        },
        "title": self.name,
      }),
      _ => json!({"type": "text", "text": self.as_text()}),
    }
  }
}

/// Decodes the base64 of a protocol attachment.
pub fn decode_base64(data: &str) -> Result<Vec<u8>> {
  // Some clients wrap long base64 in lines.
  let clean: String = data.chars().filter(|c| !c.is_whitespace()).collect();
  STANDARD
    .decode(clean)
    .map_err(|e| anyhow::anyhow!("the attachment is not valid base64: {e}"))
}

/// Encodes bytes as base64 for the protocol.
pub fn encode_base64(bytes: &[u8]) -> String {
  STANDARD.encode(bytes)
}

#[cfg(test)]
pub(crate) mod samples;
#[cfg(test)]
mod tests;
