//! Attachments in the terminal: `@path` in a message, `/attach`, `-a`
//! and images piped on stdin go to the model with the next message (see
//! `chook_core::attach`); the input box shows them as chips above the
//! text; images in the conversation are drawn in the scrollback with the
//! kitty graphics protocol or as sixels where the terminal has them,
//! else as a line `[image: plot.png, 1280×720, 1.2 MB]`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use chook_core::attach::{self, Attachment, Content};
use chook_protocol as p;
use image::{DynamicImage, imageops::FilterType};

/// Files waiting for the next message.
#[derive(Debug, Clone, Default)]
pub struct Pending(Arc<Mutex<Vec<Attachment>>>);

impl Pending {
  pub fn push(&self, a: Attachment) {
    self.0.lock().expect("pending").push(a);
  }

  pub fn take(&self) -> Vec<Attachment> {
    std::mem::take(&mut *self.0.lock().expect("pending"))
  }

  /// Puts files back (a message that came back unanswered).
  pub fn restore(&self, files: Vec<Attachment>) {
    let mut list = self.0.lock().expect("pending");
    let later = std::mem::take(&mut *list);
    *list = files;
    list.extend(later);
  }

  pub fn list(&self) -> Vec<Attachment> {
    self.0.lock().expect("pending").clone()
  }

  pub fn len(&self) -> usize {
    self.0.lock().expect("pending").len()
  }

  /// Removes the file at `index` (from 0), or the last one.
  pub fn remove(&self, index: Option<usize>) -> Option<Attachment> {
    let mut list = self.0.lock().expect("pending");
    match index {
      Some(i) if i < list.len() => Some(list.remove(i)),
      Some(_) => None,
      None => list.pop(),
    }
  }

  pub fn clear(&self) -> usize {
    let mut list = self.0.lock().expect("pending");
    let n = list.len();
    list.clear();
    n
  }
}

/// `1.2k`, `640`.
fn tokens_label(n: u64) -> String {
  if n >= 1000 {
    format!("{:.1}k", n as f64 / 1000.0)
  } else {
    n.to_string()
  }
}

/// A chip for the input box: `plot.png · 1280×720 · 1.2 MB · ~1.6k
/// tokens`, with a warning when the model does not see images.
pub fn chip(
  a: &Attachment,
  model: &str,
  vision: Option<bool>,
  index: bool,
) -> String {
  let sees = vision != Some(false);
  let tokens = tokens_label(a.tokens(model, sees));
  if index {
    let what = match &a.content {
      Content::Pdf { pages, .. } => {
        format!("PDF, {pages} page{}", if *pages == 1 { "" } else { "s" })
      }
      _ => {
        let n = match a.full.as_deref() {
          Some(attach::Full::Text(t)) => t.lines().count(),
          _ => 0,
        };
        format!("{n} line{}", if n == 1 { "" } else { "s" })
      }
    };
    let whole: u64 = match a.full.as_deref() {
      Some(attach::Full::Text(t)) => attach::text_tokens(t),
      Some(attach::Full::Pages(p)) => {
        p.iter().map(|s| attach::text_tokens(s)).sum()
      }
      None => a.tokens(model, sees),
    };
    return format!(
      "{} · {what} · {} · will be indexed: the model searches it instead \
       of reading ~{} tokens",
      a.name,
      attach::size_label(a.size),
      crate::documents_cmd::tokens_label(whole)
    );
  }
  let what = match &a.content {
    Content::Image { width, height, .. } => format!("{width}×{height}"),
    Content::Text { text, .. } => {
      let n = text.lines().count();
      format!("{n} line{}", if n == 1 { "" } else { "s" })
    }
    Content::Pdf { pages, .. } => {
      format!("PDF, {pages} page{}", if *pages == 1 { "" } else { "s" })
    }
    Content::Document { pages, lines, .. } => match (pages, lines) {
      (Some(p), _) => format!("indexed, {p} pages"),
      (None, Some(l)) => format!("indexed, {l} lines"),
      _ => "indexed".to_string(),
    },
  };
  let mut chip = format!(
    "{} · {what} · {} · ~{tokens} tokens",
    a.name,
    attach::size_label(a.size)
  );
  if a.is_image() && vision == Some(false) {
    chip.push_str(" · this model does not see images");
  }
  chip
}

/// The `@path` words of a message: `@` at the start of a word, then
/// anything but white space; trailing punctuation is not part of it.
pub fn at_words(text: &str) -> Vec<String> {
  let mut out = Vec::new();
  for word in text.split_whitespace() {
    let Some(rest) = word.strip_prefix('@') else {
      continue;
    };
    let rest = rest.trim_end_matches([',', ';', ':', '!', '?', ')', '"', '\'']);
    // A sentence's full stop, not a file's: `@notes.md.`
    let rest = rest.strip_suffix('.').unwrap_or(rest);
    if !rest.is_empty() {
      out.push(rest.to_string());
    }
  }
  out
}

/// The folders of a session with several (name, folder), for `@name/...`
/// (see [`set_folders`]).
static FOLDERS: std::sync::Mutex<Vec<(String, PathBuf)>> =
  std::sync::Mutex::new(Vec::new());

/// The session's folders, when it has several: `@api/x` then means `x`
/// in the folder `api`, as the model's paths do, unless the current
/// folder has an `api` of its own.
pub fn set_folders(folders: Vec<(String, PathBuf)>) {
  if let Ok(mut f) = FOLDERS.lock() {
    *f = folders;
  }
}

/// The folder of the session named by the first part of `word`, and the
/// rest, when the current folder has nothing of that name.
fn in_folder(word: &str, cwd: &Path) -> Option<PathBuf> {
  let (first, rest) = word.split_once('/').unwrap_or((word, ""));
  if first.is_empty() || cwd.join(first).exists() {
    return None;
  }
  let folders = FOLDERS.lock().ok()?;
  let (_, path) = folders.iter().find(|(n, _)| n == first)?;
  Some(if rest.is_empty() {
    path.clone()
  } else {
    path.join(rest)
  })
}

/// Where a typed path leads: `~/` is the home folder, a relative path is
/// relative to `cwd`, or (with several folders) to the folder it names.
pub fn resolve(word: &str, cwd: &Path, home: Option<&Path>) -> PathBuf {
  if let Some(p) = in_folder(word, cwd) {
    return p;
  }
  if let (Some(rest), Some(home)) = (word.strip_prefix("~/"), home) {
    return home.join(rest);
  }
  if word == "~"
    && let Some(home) = home
  {
    return home.to_path_buf();
  }
  let p = Path::new(word);
  if p.is_absolute() {
    p.to_path_buf()
  } else {
    cwd.join(p)
  }
}

/// Completions for the path being typed (`word`, without the `@`):
/// entries of its folder that start with what follows the last `/`, with
/// `/` after folders. Hidden entries only when the part starts with `.`.
pub fn complete_path(
  word: &str,
  cwd: &Path,
  home: Option<&Path>,
) -> Vec<String> {
  let (dir_part, prefix) = match word.rfind('/') {
    Some(i) => (&word[..=i], &word[i + 1..]),
    None => ("", word),
  };
  let dir = if dir_part.is_empty() {
    cwd.to_path_buf()
  } else {
    resolve(dir_part, cwd, home)
  };
  // With several folders, their names come first at the top.
  let mut out: Vec<String> = Vec::new();
  if dir_part.is_empty()
    && let Ok(folders) = FOLDERS.lock()
  {
    for (name, _) in folders.iter() {
      if name.starts_with(prefix) && !cwd.join(name).exists() {
        out.push(format!("{name}/"));
      }
    }
  }
  let Ok(entries) = std::fs::read_dir(&dir) else {
    out.sort();
    return out;
  };
  out.extend(entries.flatten().filter_map(|e| {
    let name = e.file_name().to_string_lossy().to_string();
    if !name.starts_with(prefix)
      || (name.starts_with('.') && !prefix.starts_with('.'))
    {
      return None;
    }
    let slash = if e.file_type().is_ok_and(|t| t.is_dir()) {
      "/"
    } else {
      ""
    };
    Some(format!("{dir_part}{name}{slash}"))
  }));
  out.sort();
  out.truncate(200);
  out
}

/// How the terminal can show images.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Graphics {
  Kitty,
  Sixel,
  /// A line of text per image.
  Text,
}

/// What the terminal can show, from the environment: `CHOOK_IMAGES`
/// (`kitty`, `sixel`, `text`) decides when set; inside tmux or screen
/// (which pass neither protocol on by default) text; kitty, WezTerm and
/// Ghostty speak the kitty protocol; foot, mlterm and contour sixels.
pub fn graphics(env: &dyn Fn(&str) -> Option<String>) -> Graphics {
  match env("CHOOK_IMAGES").as_deref() {
    Some("kitty") => return Graphics::Kitty,
    Some("sixel") => return Graphics::Sixel,
    Some("text" | "off" | "no") => return Graphics::Text,
    _ => {}
  }
  let term = env("TERM").unwrap_or_default();
  let program = env("TERM_PROGRAM").unwrap_or_default();
  if env("TMUX").is_some()
    || term.starts_with("screen")
    || term.starts_with("tmux")
  {
    return Graphics::Text;
  }
  if env("KITTY_WINDOW_ID").is_some()
    || term == "xterm-kitty"
    || term == "xterm-ghostty"
    || program == "WezTerm"
    || program == "ghostty"
  {
    return Graphics::Kitty;
  }
  if term.starts_with("foot")
    || term.starts_with("mlterm")
    || term.contains("sixel")
    || program == "contour"
  {
    return Graphics::Sixel;
  }
  Graphics::Text
}

/// The graphics of this terminal.
pub fn this_terminal() -> Graphics {
  graphics(&|k| std::env::var(k).ok())
}

/// `[image: plot.png, 1280×720, 1.2 MB]`, `[file: notes.md, 12 lines,
/// 340 B]`, `[pdf: paper.pdf, 3 pages, 1.1 MB]`.
pub fn text_line(a: &p::Attachment) -> String {
  let size = attach::size_label(a.size);
  let plural =
    |n: u64, one: &str| format!("{n} {one}{}", if n == 1 { "" } else { "s" });
  let (kind, what) = match a.kind {
    p::AttachmentKind::Image => (
      "image",
      format!("{}×{}", a.width.unwrap_or(0), a.height.unwrap_or(0)),
    ),
    p::AttachmentKind::Text => ("file", plural(a.lines.unwrap_or(0), "line")),
    p::AttachmentKind::Pdf => {
      ("pdf", plural(a.pages.unwrap_or(0) as u64, "page"))
    }
  };
  if let Some(d) = &a.document {
    return format!(
      "[document: {}, {what}, {size} · indexed in {} passages, searched by \
       the model]",
      a.name, d.chunks
    );
  }
  format!("[{kind}: {}, {what}, {size}]", a.name)
}

/// The size of a terminal cell in pixels: from the terminal where it
/// says, else 8 × 16.
pub fn cell_pixels() -> (u32, u32) {
  if let Ok(s) = crossterm::terminal::window_size()
    && s.columns > 0
    && s.rows > 0
    && s.width > 0
    && s.height > 0
  {
    return (
      (s.width / s.columns).max(1) as u32,
      (s.height / s.rows).max(1) as u32,
    );
  }
  (8, 16)
}

/// How many columns and rows an image of `w` × `h` pixels takes when it
/// is at most `max_cols` wide and `max_rows` high, keeping its shape.
pub fn cells_for(
  w: u32,
  h: u32,
  cell: (u32, u32),
  max_cols: u16,
  max_rows: u16,
) -> (u16, u16) {
  let (cw, ch) = (cell.0.max(1) as f64, cell.1.max(1) as f64);
  let (w, h) = (w.max(1) as f64, h.max(1) as f64);
  // Not larger than the image itself.
  let mut cols = (w / cw).ceil().min(max_cols as f64).max(1.0);
  let mut rows = (cols * cw * h / w / ch).ceil().max(1.0);
  if rows > max_rows as f64 {
    rows = max_rows.max(1) as f64;
    cols = (rows * ch * w / h / cw).floor().max(1.0);
  }
  (cols as u16, rows as u16)
}

/// What to print for an image: `rows` blank lines to make room, then the
/// image drawn into them, the cursor back under it. Never moves the
/// cursor anywhere else, so the input box below stays where it is.
pub fn draw(
  img: &DynamicImage,
  g: Graphics,
  cell: (u32, u32),
  max_cols: u16,
  max_rows: u16,
) -> Option<String> {
  let (cols, rows) =
    cells_for(img.width(), img.height(), cell, max_cols, max_rows);
  let body = match g {
    Graphics::Kitty => {
      // A PNG of at most the pixels it fills, so that little is sent.
      let fit = img.resize(
        cols as u32 * cell.0,
        rows as u32 * cell.1,
        FilterType::Triangle,
      );
      let mut png = std::io::Cursor::new(Vec::new());
      fit.write_to(&mut png, image::ImageFormat::Png).ok()?;
      kitty(&png.into_inner(), cols, rows)
    }
    Graphics::Sixel => {
      let fit = img.resize(
        cols as u32 * cell.0,
        rows as u32 * cell.1,
        FilterType::Triangle,
      );
      // Save and restore the cursor: terminals leave it in different
      // places after a sixel image.
      format!("\x1b7{}\x1b8", sixel(&fit))
    }
    Graphics::Text => return None,
  };
  let mut out = "\n".repeat(rows as usize);
  out.push_str(&format!("\x1b[{rows}A\r  {body}\x1b[{rows}B\r"));
  Some(out)
}

/// The kitty graphics protocol: transmit and show the PNG `png` over
/// `cols` × `rows` cells at the cursor, without moving the cursor (C=1)
/// and without answers (q=2), in chunks of 4096 base64 bytes.
pub fn kitty(png: &[u8], cols: u16, rows: u16) -> String {
  let data = attach::encode_base64(png);
  let chunks: Vec<&str> = data
    .as_bytes()
    .chunks(4096)
    .map(|c| std::str::from_utf8(c).unwrap_or(""))
    .collect();
  let mut out = String::new();
  for (i, chunk) in chunks.iter().enumerate() {
    let more = u8::from(i + 1 < chunks.len());
    if i == 0 {
      out.push_str(&format!(
        "\x1b_Ga=T,f=100,t=d,c={cols},r={rows},C=1,q=2,m={more};{chunk}\x1b\\"
      ));
    } else {
      out.push_str(&format!("\x1b_Gm={more};{chunk}\x1b\\"));
    }
  }
  out
}

/// An image as sixels: a palette of 216 colours (6 × 6 × 6), the image
/// in bands of six rows, runs compressed.
pub fn sixel(img: &DynamicImage) -> String {
  let rgb = img.to_rgb8();
  let (w, h) = rgb.dimensions();
  let level = |c: u8| ((c as u32 * 5 + 127) / 255) as usize;
  let index =
    |p: &image::Rgb<u8>| level(p.0[0]) * 36 + level(p.0[1]) * 6 + level(p.0[2]);
  let mut out = format!("\x1bP0;1;0q\"1;1;{w};{h}");
  for i in 0..216 {
    let (r, g, b) = (i / 36, i / 6 % 6, i % 6);
    let pct = |v: usize| v * 100 / 5;
    out.push_str(&format!("#{i};2;{};{};{}", pct(r), pct(g), pct(b)));
  }
  let mut band = 0;
  while band < h {
    let mut used = [false; 216];
    for y in band..(band + 6).min(h) {
      for x in 0..w {
        used[index(rgb.get_pixel(x, y))] = true;
      }
    }
    let mut first = true;
    for (color, _) in used.iter().enumerate().filter(|(_, u)| **u) {
      if !first {
        // Back to the start of the band for the next colour.
        out.push('$');
      }
      first = false;
      out.push_str(&format!("#{color}"));
      let mut run_char = '\0';
      let mut run = 0usize;
      let flush = |out: &mut String, c: char, n: usize| {
        if n == 0 {
          return;
        }
        if n > 3 {
          out.push_str(&format!("!{n}{c}"));
        } else {
          for _ in 0..n {
            out.push(c);
          }
        }
      };
      for x in 0..w {
        let mut bits = 0u8;
        for dy in 0..6 {
          let y = band + dy;
          if y < h && index(rgb.get_pixel(x, y)) == color {
            bits |= 1 << dy;
          }
        }
        let c = (63 + bits) as char;
        if c == run_char {
          run += 1;
        } else {
          flush(&mut out, run_char, run);
          run_char = c;
          run = 1;
        }
      }
      flush(&mut out, run_char, run);
    }
    // The next band.
    out.push('-');
    band += 6;
  }
  out.push_str("\x1b\\");
  out
}

/// What to print for an attachment in the conversation: the image where
/// the terminal can draw it, else the text line; for other files the
/// line.
pub fn show(
  a: &p::Attachment,
  g: Graphics,
  columns: usize,
  rows: usize,
) -> String {
  let bytes = a.data.as_deref().or(a.thumbnail.as_deref());
  if a.kind == p::AttachmentKind::Image
    && g != Graphics::Text
    && let Some(bytes) = bytes.and_then(|d| attach::decode_base64(d).ok())
    && let Ok(img) = image::load_from_memory(&bytes)
  {
    // Room for the box and a few lines of the conversation.
    let max_rows = (rows / 3).clamp(3, 14) as u16;
    let max_cols = columns.saturating_sub(6).clamp(8, 80) as u16;
    if let Some(drawn) = draw(&img, g, cell_pixels(), max_cols, max_rows) {
      return drawn;
    }
  }
  format!("  {}\n", text_line(a))
}

#[cfg(test)]
mod tests {
  use super::*;

  fn env(
    pairs: &'static [(&'static str, &'static str)],
  ) -> impl Fn(&str) -> Option<String> {
    move |k| {
      pairs
        .iter()
        .find(|(n, _)| *n == k)
        .map(|(_, v)| v.to_string())
    }
  }

  #[test]
  fn the_terminal_decides_how_images_look() {
    assert_eq!(graphics(&env(&[("KITTY_WINDOW_ID", "3")])), Graphics::Kitty);
    assert_eq!(graphics(&env(&[("TERM", "xterm-kitty")])), Graphics::Kitty);
    assert_eq!(
      graphics(&env(&[("TERM_PROGRAM", "WezTerm")])),
      Graphics::Kitty
    );
    assert_eq!(graphics(&env(&[("TERM", "foot")])), Graphics::Sixel);
    assert_eq!(
      graphics(&env(&[("TERM", "xterm-256color")])),
      Graphics::Text
    );
    // tmux passes neither on: text, even inside kitty.
    assert_eq!(
      graphics(&env(&[("KITTY_WINDOW_ID", "3"), ("TMUX", "/tmp/t,1,0")])),
      Graphics::Text
    );
    assert_eq!(
      graphics(&env(&[("TERM", "screen-256color")])),
      Graphics::Text
    );
    assert_eq!(
      graphics(&env(&[("TERM", "xterm"), ("CHOOK_IMAGES", "sixel")])),
      Graphics::Sixel
    );
    assert_eq!(
      graphics(&env(&[("KITTY_WINDOW_ID", "1"), ("CHOOK_IMAGES", "text")])),
      Graphics::Text
    );
  }

  #[test]
  fn kitty_sends_the_png_in_chunks_without_moving_the_cursor() {
    let png = vec![7u8; 9000];
    let out = kitty(&png, 20, 6);
    assert!(out.starts_with("\x1b_Ga=T,f=100,t=d,c=20,r=6,C=1,q=2,m=1;"));
    let parts: Vec<&str> =
      out.split("\x1b\\").filter(|p| !p.is_empty()).collect();
    // 12000 base64 bytes: three chunks, the last with m=0.
    assert_eq!(parts.len(), 3, "{}", parts.len());
    assert!(parts[1].starts_with("\x1b_Gm=1;"));
    assert!(parts[2].starts_with("\x1b_Gm=0;"));
    for p in &parts {
      let data = p.split(';').next_back().unwrap();
      assert!(data.len() <= 4096);
    }
    let joined: String = parts
      .iter()
      .map(|p| p.split(';').next_back().unwrap())
      .collect();
    assert_eq!(attach::decode_base64(&joined).unwrap(), png);
  }

  #[test]
  fn an_image_takes_its_rows_and_leaves_the_cursor_under_it() {
    let img = DynamicImage::ImageRgb8(image::RgbImage::new(160, 80));
    let out = draw(&img, Graphics::Kitty, (8, 16), 40, 10).unwrap();
    // 20 columns wide (its own size), 5 rows high (cells are 1:2).
    assert!(out.starts_with("\n\n\n\n\n\x1b[5A\r  \x1b_Ga=T"), "{out:?}");
    assert!(out.contains("c=20,r=5,"), "{out:?}");
    assert!(out.ends_with("\x1b[5B\r"), "{out:?}");
    // A tall image is held to the rows it may take.
    assert_eq!(cells_for(100, 1000, (8, 16), 40, 10), (2, 10));
    assert_eq!(cells_for(4000, 1000, (8, 16), 40, 10), (40, 5));
    let sixel = draw(&img, Graphics::Sixel, (8, 16), 40, 10).unwrap();
    assert!(sixel.contains("\x1b7\x1bP0;1;0q"), "{sixel:?}");
    assert!(sixel.ends_with("\x1b\\\x1b8\x1b[5B\r"), "{sixel:?}");
    assert!(draw(&img, Graphics::Text, (8, 16), 40, 10).is_none());
  }

  #[test]
  fn sixels_have_a_palette_bands_and_runs() {
    let img = DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
      10,
      7,
      image::Rgb([255, 0, 0]),
    ));
    let s = sixel(&img);
    assert!(s.starts_with("\x1bP0;1;0q\"1;1;10;7#0;2;0;0;0"), "{s:?}");
    // Pure red is colour 5 * 36 = 180; one band of 10 full columns, then
    // one row in the second band.
    assert!(s.contains("#180;2;100;0;0"));
    assert!(s.contains("#180!10~-"), "{s:?}");
    assert!(s.contains("#180!10@-"), "{s:?}");
    assert!(s.ends_with("-\x1b\\"));
  }

  #[test]
  fn without_graphics_an_image_is_a_line() {
    let a = attach::from_bytes("plot.png", &{
      let mut c = std::io::Cursor::new(Vec::new());
      DynamicImage::ImageRgb8(image::RgbImage::new(64, 32))
        .write_to(&mut c, image::ImageFormat::Png)
        .unwrap();
      c.into_inner()
    })
    .unwrap();
    let line = show(&a.info("m", true, true), Graphics::Text, 80, 40);
    assert_eq!(
      line,
      format!(
        "  [image: plot.png, 64×32, {}]\n",
        attach::size_label(a.size)
      )
    );
    let chip = chip(&a, "claude-opus-5-5", Some(true), false);
    assert!(chip.starts_with("plot.png · 64×32 · "), "{chip}");
    assert!(chip.ends_with("· ~6 tokens"), "{chip}");
    let blind = super::chip(&a, "gpt-oss", Some(false), false);
    assert!(blind.ends_with("this model does not see images"), "{blind}");
  }

  #[test]
  fn a_large_file_says_it_will_be_indexed_and_then_that_it_was() {
    let text = "a line of the handbook\n".repeat(5000);
    let a = attach::from_bytes("handbook.md", text.as_bytes()).unwrap();
    let chip = chip(&a, "m", None, true);
    assert_eq!(
      chip,
      "handbook.md · 5000 lines · 115 KB · will be indexed: the model \
       searches it instead of reading ~28k tokens"
    );
    let mut info = a.info("m", true, false);
    info.document = Some(p::DocumentRef {
      id: "d1".into(),
      chunks: 41,
      text_tokens: 28_750,
    });
    info.lines = Some(5000);
    assert_eq!(
      text_line(&info),
      "[document: handbook.md, 5000 lines, 115 KB · indexed in 41 passages, \
       searched by the model]"
    );
  }

  #[test]
  fn at_words_and_paths() {
    assert_eq!(
      at_words("look at @shot.png, and @~/Downloads/a b @src/main.rs."),
      ["shot.png", "~/Downloads/a", "src/main.rs"]
    );
    assert!(at_words("mail me@example.com").is_empty());
    let cwd = Path::new("/p");
    let home = Path::new("/h");
    assert_eq!(resolve("~/x.png", cwd, Some(home)), Path::new("/h/x.png"));
    assert_eq!(resolve("a/b", cwd, Some(home)), Path::new("/p/a/b"));
    assert_eq!(resolve("/abs", cwd, Some(home)), Path::new("/abs"));
  }

  /// The tests that see the session's folders take turns.
  static FOLDERS_TEST: std::sync::Mutex<()> = std::sync::Mutex::new(());

  #[test]
  fn paths_complete_from_their_folder() {
    let _turn = FOLDERS_TEST.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join("img")).unwrap();
    std::fs::write(dir.path().join("img/plot.png"), b"x").unwrap();
    std::fs::write(dir.path().join("img/pie.png"), b"x").unwrap();
    std::fs::write(dir.path().join(".hidden"), b"x").unwrap();
    std::fs::write(dir.path().join("notes.md"), b"x").unwrap();
    let c = |w: &str| complete_path(w, dir.path(), None);
    assert_eq!(c(""), ["img/", "notes.md"]);
    assert_eq!(c("i"), ["img/"]);
    assert_eq!(c("img/p"), ["img/pie.png", "img/plot.png"]);
    assert_eq!(c("."), [".hidden"]);
    assert!(c("nothing/").is_empty());
  }

  #[test]
  fn paths_of_a_session_with_several_folders_start_with_a_name() {
    let _turn = FOLDERS_TEST.lock().unwrap_or_else(|e| e.into_inner());
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().join("api");
    let web = dir.path().join("elsewhere/web");
    std::fs::create_dir_all(cwd.join("src")).unwrap();
    std::fs::create_dir_all(web.join("img")).unwrap();
    std::fs::write(web.join("img/logo.png"), b"x").unwrap();
    set_folders(vec![
      ("api".into(), cwd.clone()),
      ("web".into(), web.clone()),
    ]);
    let c = |w: &str| complete_path(w, &cwd, None);
    assert_eq!(c(""), ["api/", "src/", "web/"]);
    assert_eq!(c("w"), ["web/"]);
    assert_eq!(c("web/img/"), ["web/img/logo.png"]);
    assert_eq!(
      resolve("web/img/logo.png", &cwd, None),
      web.join("img/logo.png")
    );
    // The current folder's own `src` wins over a folder name.
    assert_eq!(resolve("src", &cwd, None), cwd.join("src"));
    set_folders(Vec::new());
    assert_eq!(c("w"), Vec::<String>::new());
  }

  #[test]
  fn pending_files_come_and_go() {
    let p = Pending::default();
    let a = attach::from_bytes("a.txt", b"a").unwrap();
    let b = attach::from_bytes("b.txt", b"b").unwrap();
    p.push(a.clone());
    p.push(b.clone());
    assert_eq!(p.len(), 2);
    assert_eq!(p.remove(Some(0)).unwrap().name, "a.txt");
    assert_eq!(p.remove(Some(5)), None);
    let taken = p.take();
    assert_eq!(taken.len(), 1);
    p.push(a.clone());
    p.restore(taken);
    assert_eq!(
      p.list().iter().map(|x| x.name.as_str()).collect::<Vec<_>>(),
      ["b.txt", "a.txt"]
    );
    assert_eq!(p.clear(), 2);
  }
}
