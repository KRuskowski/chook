//! Tests of the attachments: what files become, scaling down, metadata,
//! limits, and the request content of both protocols.

use super::samples::pdf;
use super::samples::*;
use super::*;

fn decoded(a: &Attachment) -> DynamicImage {
  image::load_from_memory(&a.image_bytes().expect("an image")).unwrap()
}

fn contains(haystack: &[u8], needle: &[u8]) -> bool {
  haystack.windows(needle.len()).any(|w| w == needle)
}

#[test]
fn files_are_told_apart_by_their_bytes() {
  assert_eq!(sniff(&png(2, 2)), Sniffed::Image(ImageFormat::Png));
  assert_eq!(sniff(&jpeg(2, 2)), Sniffed::Image(ImageFormat::Jpeg));
  assert_eq!(sniff(&gif(2, 2)), Sniffed::Image(ImageFormat::Gif));
  assert_eq!(sniff(&webp(2, 2)), Sniffed::Image(ImageFormat::WebP));
  assert_eq!(sniff(&pdf("x", 1)), Sniffed::Pdf);
  assert_eq!(sniff("grüße\n".as_bytes()), Sniffed::Text);
  assert_eq!(sniff(b"\xEF\xBB\xBFwith a BOM"), Sniffed::Text);
  assert_eq!(sniff(b""), Sniffed::Text);
  assert_eq!(sniff(b"ELF\x00\x01\x02"), Sniffed::Other);
  assert_eq!(sniff(&[0xC3, 0x28]), Sniffed::Other);
  // The name does not count: a PNG called .txt is an image.
  assert!(from_bytes("notes.txt", &png(4, 4)).unwrap().is_image());
}

#[test]
fn big_images_are_scaled_down_keeping_their_shape() {
  let a = from_bytes("shot.png", &png(3200, 1800)).unwrap();
  let Content::Image {
    width,
    height,
    ref media_type,
    ..
  } = a.content
  else {
    panic!("not an image")
  };
  assert!(width <= 1568 && height <= 1568, "{width}x{height}");
  assert!(chook_protocol::attach::patches(width, height) <= 1568);
  let ratio = width as f64 / height as f64;
  assert!((ratio - 16.0 / 9.0).abs() < 0.01, "{ratio}");
  // A drawing stays lossless.
  assert_eq!(media_type, "image/png");
  let img = decoded(&a);
  assert_eq!((img.width(), img.height()), (width, height));
  assert_eq!(a.note.as_deref(), Some("scaled down from 3200×1800"));
  assert_eq!(a.size, png(3200, 1800).len() as u64);
}

#[test]
fn small_images_keep_their_size() {
  let a = from_bytes("icon.png", &png(64, 48)).unwrap();
  assert_eq!(decoded(&a).width(), 64);
  assert_eq!(a.note, None);
  assert_eq!(
    a.describe(),
    format!("icon.png, 64×48, {}", size_label(a.size))
  );
}

#[test]
fn exif_and_gps_are_stripped_and_the_photo_turned_upright() {
  let file = jpeg_with_exif(40, 20);
  assert!(contains(&file, b"Exif") && contains(&file, GPS_MARK));
  let a = from_bytes("IMG_0001.JPG", &file).unwrap();
  let out = a.image_bytes().unwrap();
  assert_eq!(a.media_type(), "image/jpeg");
  assert!(!contains(&out, b"Exif"), "EXIF left in the image");
  assert!(!contains(&out, GPS_MARK), "the position left in the image");
  // Orientation 6: the stored 40 x 20 is shown 20 x 40.
  let img = decoded(&a);
  assert_eq!((img.width(), img.height()), (20, 40));
}

#[test]
fn png_text_chunks_are_stripped() {
  let file = png_with_text_chunk(30, 30);
  assert!(contains(&file, GPS_MARK));
  let a = from_bytes("map.png", &file).unwrap();
  let out = a.image_bytes().unwrap();
  assert!(!contains(&out, GPS_MARK));
  assert!(!contains(&out, b"tEXt"));
}

#[test]
fn transparency_stays_png_and_photos_stay_jpeg() {
  let t = from_bytes("logo.webp", &transparent_png(20, 10)).unwrap();
  assert_eq!(t.media_type(), "image/png");
  assert_eq!(decoded(&t).to_rgba8().get_pixel(0, 0).0[3], 0);
  let photo = from_bytes("photo.webp", &webp(20, 10)).unwrap();
  assert_eq!(photo.media_type(), "image/jpeg");
  let g = from_bytes("chart.gif", &gif(12, 12)).unwrap();
  assert_eq!(g.media_type(), "image/png");
  assert_eq!(g.note, None);
}

#[test]
fn an_animation_sends_its_first_frame_and_says_so() {
  let a = from_bytes("dance.gif", &animated_gif()).unwrap();
  let px = decoded(&a).to_rgb8().get_pixel(0, 0).0;
  assert!(px[0] > 200 && px[2] < 50, "{px:?}");
  assert_eq!(
    a.note.as_deref(),
    Some("only the first frame of the animation is sent")
  );
}

#[test]
fn text_files_are_cut_at_a_line_with_a_note() {
  let short = from_bytes("a.md", b"\xEF\xBB\xBF# Title\nbody\n").unwrap();
  assert_eq!(
    short.content,
    Content::Text {
      text: "# Title\nbody\n".into(),
      truncated: false
    }
  );
  assert_eq!(
    short.as_text(),
    "<file name=\"a.md\">\n# Title\nbody\n</file>"
  );
  let line = "x".repeat(99) + "\n";
  let long = line.repeat(3000);
  let a = from_bytes("big.log", long.as_bytes()).unwrap();
  let Content::Text {
    ref text,
    truncated,
  } = a.content
  else {
    panic!()
  };
  assert!(truncated);
  assert!(text.len() <= TEXT_LIMIT && text.ends_with('\n'));
  assert_eq!(text.len() % 100, 0, "cut at a line");
  let shown = a.as_text();
  assert!(
    shown.contains("[cut off here: the file is 300 KB"),
    "{shown}"
  );
  assert!(a.note.as_deref().unwrap().starts_with("only the first"));
}

#[test]
fn other_binaries_and_huge_files_are_refused() {
  let e = from_bytes("app.exe", b"MZ\x90\x00\x03\x00").unwrap_err();
  assert!(e.to_string().contains("not a file chook can attach"), "{e}");
  let huge = vec![b'a'; MAX_FILE_BYTES + 1];
  let e = from_bytes("huge.txt", &huge).unwrap_err();
  assert!(e.to_string().contains("attaches files of up to"), "{e}");
  let e = from_bytes("broken.png", b"\x89PNG\r\n\x1a\nnot really").unwrap_err();
  assert!(e.to_string().contains("cannot read the image"), "{e}");
}

#[test]
fn pdfs_keep_the_file_and_their_text() {
  let file = pdf("Hello attachments", 2);
  let a = from_bytes("paper.pdf", &file).unwrap();
  let Content::Pdf {
    ref data,
    ref text,
    pages,
    truncated,
  } = a.content
  else {
    panic!("not a pdf: {a:?}")
  };
  assert_eq!(pages, 2);
  assert!(!truncated);
  assert_eq!(decode_base64(data).unwrap(), file);
  assert!(
    text.contains("[page 1]") && text.contains("[page 2]"),
    "{text}"
  );
  assert!(text.contains("Hello attachments"), "{text}");
  assert!(
    a.as_text()
      .contains("its layout, pictures and charts are lost")
  );
  assert!(from_bytes("bad.pdf", b"%PDF-1.4 garbage").is_err());
}

#[test]
fn names_are_base_names_without_control_characters() {
  assert_eq!(clean_name("/home/u/Downloads/plot.png"), "plot.png");
  assert_eq!(clean_name("C:\\Users\\u\\x.txt"), "x.txt");
  assert_eq!(clean_name("a\u{1b}[31mb"), "a[31mb");
  assert_eq!(clean_name(""), "file");
  assert_eq!(clean_name("dir/"), "dir");
}

#[test]
fn request_parts_for_both_protocols() {
  let img = Attachment {
    name: "p.png".into(),
    size: 10,
    content: Content::Image {
      media_type: "image/png".into(),
      data: "AAAA".into(),
      width: 2,
      height: 1,
    },
    note: None,
    full: None,
  };
  assert_eq!(
    img.openai_part(true),
    json!({"type": "image_url",
           "image_url": {"url": "data:image/png;base64,AAAA"}})
  );
  assert_eq!(
    img.anthropic_block(true),
    json!({"type": "image", "source":
      {"type": "base64", "media_type": "image/png", "data": "AAAA"}})
  );
  let left_out = json!({"type": "text", "text":
    "[image `p.png` (2×1) left out: this model does not see images]"});
  assert_eq!(img.openai_part(false), left_out);
  assert_eq!(img.anthropic_block(false), left_out);
  let doc = Attachment {
    name: "d.pdf".into(),
    size: 10,
    content: Content::Pdf {
      data: "JVBE".into(),
      text: "words".into(),
      pages: 1,
      truncated: false,
    },
    note: None,
    full: None,
  };
  assert_eq!(
    doc.anthropic_block(true),
    json!({"type": "document", "title": "d.pdf", "source":
      {"type": "base64", "media_type": "application/pdf", "data": "JVBE"}})
  );
  assert_eq!(doc.openai_part(true)["type"], "text");
}

#[test]
fn attachments_round_trip_as_json() {
  for a in [
    from_bytes("a.png", &png(3, 3)).unwrap(),
    from_bytes("a.txt", b"hi").unwrap(),
    from_bytes("a.pdf", &pdf("x", 1)).unwrap(),
  ] {
    let v = serde_json::to_value(&a).unwrap();
    assert_eq!(v["name"], a.name);
    let back: Attachment = serde_json::from_value(v).unwrap();
    assert_eq!(back, a);
  }
  let v = serde_json::to_value(from_bytes("t.txt", b"hi").unwrap()).unwrap();
  assert_eq!(
    v,
    json!({"name": "t.txt", "size": 2, "kind": "text", "text": "hi",
           "truncated": false})
  );
}

#[test]
fn protocol_info_has_a_thumbnail_and_an_estimate() {
  let a = from_bytes("wide.png", &png(1000, 500)).unwrap();
  let info = a.info("claude-opus-5-5", true, true);
  assert_eq!(info.kind, p::AttachmentKind::Image);
  assert_eq!((info.width, info.height), (Some(1000), Some(500)));
  assert_eq!(info.tokens, 36 * 18);
  let thumb = decode_base64(info.thumbnail.as_deref().unwrap()).unwrap();
  let t = image::load_from_memory(&thumb).unwrap();
  assert_eq!((t.width(), t.height()), (256, 128));
  assert!(info.data.is_some());
  assert!(a.info("m", true, false).data.is_none());
  // Without vision the image costs only its line.
  assert_eq!(a.tokens("gpt-oss", false), 20);
}

// --- Request bodies (golden files in src/testdata) ---------------------

/// A conversation with every kind of attachment: a question with an
/// image, a text file and a PDF, then a `read_file` of an image.
fn conversation() -> Vec<crate::client::Message> {
  use crate::client::{Message, ToolCall};
  let image = |name: &str| Attachment {
    name: name.into(),
    size: 1234,
    content: Content::Image {
      media_type: "image/png".into(),
      data: "iVBORw0KGgo=".into(),
      width: 640,
      height: 480,
    },
    note: None,
    full: None,
  };
  let text = Attachment {
    name: "notes.md".into(),
    size: 12,
    content: Content::Text {
      text: "# Notes\nhi\n".into(),
      truncated: false,
    },
    note: None,
    full: None,
  };
  let pdf = Attachment {
    name: "paper.pdf".into(),
    size: 900,
    content: Content::Pdf {
      data: "JVBERi0xLjQ=".into(),
      text: "[page 1]\nHello".into(),
      pages: 1,
      truncated: false,
    },
    note: None,
    full: None,
  };
  let mut question = Message::new("user", "What do these show?");
  question.attachments = vec![image("plot.png"), text, pdf];
  let mut call = Message::new("assistant", "");
  call.tool_calls = Some(vec![
    ToolCall {
      id: "call_1".into(),
      name: "read_file".into(),
      arguments: r#"{"path":"img/logo.png"}"#.into(),
    },
    ToolCall {
      id: "call_2".into(),
      name: "read_file".into(),
      arguments: r#"{"path":"README.md"}"#.into(),
    },
  ]);
  let mut result = Message::new("tool", "`img/logo.png` is an image.");
  result.tool_call_id = Some("call_1".into());
  result.attachments = vec![image("img/logo.png")];
  let mut plain = Message::new("tool", "# Readme");
  plain.tool_call_id = Some("call_2".into());
  vec![
    Message::new("system", "be brief"),
    question,
    call,
    result,
    plain,
  ]
}

/// Compares `actual` with the golden file `name`; `CHOOK_BLESS=1`
/// rewrites it.
fn golden(name: &str, actual: &Value) {
  let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
    .join("src/testdata")
    .join(name);
  let text = serde_json::to_string_pretty(actual).unwrap() + "\n";
  if std::env::var_os("CHOOK_BLESS").is_some() || !path.exists() {
    std::fs::write(&path, &text).unwrap();
  }
  let want = std::fs::read_to_string(&path).unwrap();
  assert_eq!(text, want, "{name} differs; CHOOK_BLESS=1 rewrites it");
}

#[test]
fn openai_request_with_attachments() {
  let messages = crate::client::openai_messages(&conversation(), true);
  golden("attachments-openai.json", &Value::Array(messages.clone()));
  // The tool message stays text; its image follows as a user message.
  assert_eq!(messages[3]["role"], "tool");
  assert!(messages[3]["content"].is_string());
  assert_eq!(messages[4]["role"], "tool");
  assert_eq!(messages[5]["role"], "user");
  assert_eq!(messages[5]["content"][1]["type"], "image_url");
  assert_eq!(messages.len(), 6);
}

#[test]
fn openai_request_for_a_model_without_vision() {
  let messages = crate::client::openai_messages(&conversation(), false);
  golden(
    "attachments-openai-no-vision.json",
    &Value::Array(messages.clone()),
  );
  let all = serde_json::to_string(&messages).unwrap();
  assert!(!all.contains("image_url"), "{all}");
  assert!(all.contains("left out: this model does not see images"));
  assert_eq!(messages.len(), 5, "no extra message without images");
}

#[test]
fn anthropic_request_with_attachments() {
  let params = crate::anthropic::Params {
    model: "claude-opus-5-5",
    stream: true,
    vision: true,
    ..Default::default()
  };
  let body = crate::anthropic::request_body(&conversation(), &params);
  golden("attachments-anthropic.json", &body["messages"]);
  let question = &body["messages"][0]["content"];
  assert_eq!(question[0]["type"], "image");
  assert_eq!(question[1]["type"], "text");
  assert_eq!(question[2]["type"], "document");
  assert_eq!(question[3]["text"], "What do these show?");
  // The image goes into the tool_result, both results in one message.
  let results = &body["messages"][2]["content"];
  assert_eq!(results[0]["content"][1]["type"], "image");
  assert_eq!(results[1]["content"], "# Readme");
}

#[test]
fn office_files_are_attached_as_their_text() {
  let a = from_bytes("report.docx", &crate::office::fixtures::docx()).unwrap();
  let Content::Text {
    ref text,
    truncated,
  } = a.content
  else {
    panic!("not text: {a:?}")
  };
  assert!(!truncated);
  assert!(
    text.starts_with("[report.docx: a Word document (.docx), converted"),
    "{text}"
  );
  assert!(text.contains("# Introduction"), "{text}");
  assert_eq!(a.kind(), chook_protocol::AttachmentKind::Text);
  assert_eq!(
    a.note.as_deref(),
    Some("converted from a Word document (.docx) to text")
  );
  // The model sees the text in the file's name.
  assert!(
    a.as_text()
      .starts_with("<file name=\"report.docx\">\n[report")
  );
  // A password: said plainly.
  let enc = crate::office::fixtures::cfb_of(&[
    ("EncryptionInfo", vec![4, 0, 4, 0]),
    ("EncryptedPackage", vec![0; 64]),
  ]);
  let e = from_bytes("secret.docx", &enc).unwrap_err().to_string();
  assert!(e.contains("protected with a password"), "{e}");
}
