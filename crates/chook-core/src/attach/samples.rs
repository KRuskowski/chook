//! Files for the tests, made in code: images with and without metadata,
//! a PDF with a line of text.

use std::io::Cursor;

use image::{DynamicImage, ImageFormat, Rgb, RgbImage, Rgba, RgbaImage};

/// A `w` x `h` RGB gradient (no two neighbours alike, so it does not
/// compress to nothing).
pub fn gradient(w: u32, h: u32) -> RgbImage {
  RgbImage::from_fn(w, h, |x, y| {
    Rgb([(x * 255 / w.max(1)) as u8, (y * 255 / h.max(1)) as u8, 128])
  })
}

pub fn png(w: u32, h: u32) -> Vec<u8> {
  encode(DynamicImage::ImageRgb8(gradient(w, h)), ImageFormat::Png)
}

pub fn jpeg(w: u32, h: u32) -> Vec<u8> {
  encode(DynamicImage::ImageRgb8(gradient(w, h)), ImageFormat::Jpeg)
}

/// A PNG whose left half is transparent.
pub fn transparent_png(w: u32, h: u32) -> Vec<u8> {
  let img = RgbaImage::from_fn(w, h, |x, _| {
    Rgba([200, 30, 30, if x < w / 2 { 0 } else { 255 }])
  });
  encode(DynamicImage::ImageRgba8(img), ImageFormat::Png)
}

pub fn webp(w: u32, h: u32) -> Vec<u8> {
  encode(DynamicImage::ImageRgb8(gradient(w, h)), ImageFormat::WebP)
}

pub fn gif(w: u32, h: u32) -> Vec<u8> {
  encode(DynamicImage::ImageRgb8(gradient(w, h)), ImageFormat::Gif)
}

/// Two frames, red then blue.
pub fn animated_gif() -> Vec<u8> {
  use image::codecs::gif::GifEncoder;
  use image::{Delay, Frame};
  let mut out = Vec::new();
  {
    let mut enc = GifEncoder::new(&mut out);
    for c in [[255, 0, 0, 255], [0, 0, 255, 255]] {
      let img = RgbaImage::from_pixel(8, 8, Rgba(c));
      enc
        .encode_frame(Frame::from_parts(
          img,
          0,
          0,
          Delay::from_numer_denom_ms(100, 1),
        ))
        .unwrap();
    }
  }
  out
}

fn encode(img: DynamicImage, format: ImageFormat) -> Vec<u8> {
  let mut out = Cursor::new(Vec::new());
  img.write_to(&mut out, format).unwrap();
  out.into_inner()
}

/// The camera's secret: what must never reach the provider.
pub const GPS_MARK: &[u8] = b"GPS 52.5200N 13.4050E";

/// A `w` x `h` JPEG with an EXIF block that says "rotate 90° clockwise"
/// (orientation 6) and carries [`GPS_MARK`].
pub fn jpeg_with_exif(w: u32, h: u32) -> Vec<u8> {
  let plain = jpeg(w, h);
  // TIFF header (big-endian), IFD0 with one entry: Orientation = 6.
  let mut tiff: Vec<u8> = b"MM\x00\x2a\x00\x00\x00\x08".to_vec();
  tiff.extend_from_slice(&[0x00, 0x01]);
  tiff.extend_from_slice(&[0x01, 0x12, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01]);
  tiff.extend_from_slice(&[0x00, 0x06, 0x00, 0x00]);
  tiff.extend_from_slice(&[0x00, 0x00, 0x00, 0x00]);
  tiff.extend_from_slice(GPS_MARK);
  let mut app1 = b"Exif\x00\x00".to_vec();
  app1.extend_from_slice(&tiff);
  let len = (app1.len() + 2) as u16;
  let mut out = plain[..2].to_vec();
  out.extend_from_slice(&[0xFF, 0xE1]);
  out.extend_from_slice(&len.to_be_bytes());
  out.extend_from_slice(&app1);
  out.extend_from_slice(&plain[2..]);
  out
}

/// A PNG with a text chunk carrying [`GPS_MARK`].
pub fn png_with_text_chunk(w: u32, h: u32) -> Vec<u8> {
  let plain = png(w, h);
  let iend = plain.len() - 12;
  let mut data = b"Comment\x00".to_vec();
  data.extend_from_slice(GPS_MARK);
  let mut chunk = (data.len() as u32).to_be_bytes().to_vec();
  let mut typed = b"tEXt".to_vec();
  typed.extend_from_slice(&data);
  chunk.extend_from_slice(&typed);
  chunk.extend_from_slice(&crc32(&typed).to_be_bytes());
  let mut out = plain[..iend].to_vec();
  out.extend_from_slice(&chunk);
  out.extend_from_slice(&plain[iend..]);
  out
}

fn crc32(bytes: &[u8]) -> u32 {
  let mut crc = 0xFFFF_FFFFu32;
  for &b in bytes {
    crc ^= b as u32;
    for _ in 0..8 {
      let mask = (crc & 1).wrapping_neg();
      crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
    }
  }
  !crc
}

/// A one-page PDF (Helvetica) with the line `text` on each of `pages`
/// pages.
pub fn pdf(text: &str, pages: usize) -> Vec<u8> {
  let mut objects: Vec<String> = Vec::new();
  let kids: Vec<String> =
    (0..pages).map(|i| format!("{} 0 R", 4 + 2 * i)).collect();
  objects.push("<< /Type /Catalog /Pages 2 0 R >>".into());
  objects.push(format!(
    "<< /Type /Pages /Kids [{}] /Count {pages} >>",
    kids.join(" ")
  ));
  objects.push(
    "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding \
     /WinAnsiEncoding >>"
      .into(),
  );
  for i in 0..pages {
    let content = format!("BT /F1 24 Tf 72 712 Td ({text}) Tj ET");
    objects.push(format!(
      "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {} 0 \
       R /Resources << /Font << /F1 3 0 R >> >> >>",
      5 + 2 * i
    ));
    objects.push(format!(
      "<< /Length {} >>\nstream\n{content}\nendstream",
      content.len()
    ));
  }
  let mut out = b"%PDF-1.4\n".to_vec();
  let mut offsets = Vec::new();
  for (i, body) in objects.iter().enumerate() {
    offsets.push(out.len());
    out.extend_from_slice(
      format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes(),
    );
  }
  let xref = out.len();
  out.extend_from_slice(
    format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
  );
  for o in offsets {
    out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
  }
  out.extend_from_slice(
    format!(
      "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
      objects.len() + 1
    )
    .as_bytes(),
  );
  out
}
