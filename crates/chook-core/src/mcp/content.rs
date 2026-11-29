//! What an MCP server answers, as the model gets it: the text of a
//! `tools/call` result, its images as attachments (the same machinery as
//! a `read_file` of an image, see [`crate::attach`]), resource links and
//! embedded resources as lines, all within the size limit.

use serde_json::Value;

use crate::attach::{self, Attachment};

/// Most images one result passes on.
const MAX_IMAGES: usize = 8;

/// A result for the model.
#[derive(Debug, Default)]
pub struct Output {
  pub text: String,
  pub attachments: Vec<Attachment>,
  /// The server said the call failed (`isError`).
  pub is_error: bool,
  /// The text was cut to the limit.
  pub cut: bool,
}

/// The size of `n` bytes for people.
fn size(n: usize) -> String {
  attach::size_label(n as u64)
}

/// Cuts `text` to `max` bytes at a line (or character) boundary, with a
/// note saying so.
pub fn cap(text: &str, max: usize) -> (String, bool) {
  if text.len() <= max {
    return (text.to_string(), false);
  }
  let mut end = max;
  while !text.is_char_boundary(end) {
    end -= 1;
  }
  if let Some(nl) = text[..end].rfind('\n')
    && nl > max / 2
  {
    end = nl + 1;
  }
  let mut out = text[..end].to_string();
  if !out.ends_with('\n') {
    out.push('\n');
  }
  out.push_str(&format!(
    "[Cut: the result has {} of text; chook passes on the first {} \
     (max_output in [mcp] of the config). Ask the tool for less, for \
     example a smaller range or a filter.]",
    size(text.len()),
    size(end)
  ));
  (out, true)
}

/// One image block or blob as an attachment, or why it cannot be one.
fn image(data: &str, name: &str, out: &mut Output) -> Result<String, String> {
  if out.attachments.len() >= MAX_IMAGES {
    return Err(format!("more than {MAX_IMAGES} images; left out"));
  }
  let bytes = attach::decode_base64(data).map_err(|e| format!("{e:#}"))?;
  let a = attach::from_bytes(name, &bytes).map_err(|e| format!("{e:#}"))?;
  let attach::Content::Image { width, height, .. } = &a.content else {
    return Err("not an image".into());
  };
  let line = format!(
    "[image {name} ({width}×{height}, {}) is attached to this result]",
    size(a.size as usize)
  );
  out.attachments.push(a);
  Ok(line)
}

/// The lines of one content block.
fn block(b: &Value, n: usize, out: &mut Output) -> String {
  let kind = b["type"].as_str().unwrap_or("");
  match kind {
    "text" => b["text"].as_str().unwrap_or("").to_string(),
    "image" => {
      let mime = b["mimeType"].as_str().unwrap_or("image/png");
      let ext = mime.rsplit('/').next().unwrap_or("png");
      let name = format!("image-{n}.{ext}");
      match image(b["data"].as_str().unwrap_or(""), &name, out) {
        Ok(line) => line,
        Err(e) => format!("[an image ({mime}) that cannot be shown: {e}]"),
      }
    }
    "audio" => {
      let mime = b["mimeType"].as_str().unwrap_or("audio");
      let bytes = b["data"].as_str().map_or(0, |d| d.len() * 3 / 4);
      format!(
        "[audio ({mime}, about {}) left out: chook does not pass audio on]",
        size(bytes)
      )
    }
    "resource_link" => {
      let uri = b["uri"].as_str().unwrap_or("");
      let name = b["name"].as_str().unwrap_or(uri);
      let mut line = format!("[resource link: {name} <{uri}>");
      if let Some(m) = b["mimeType"].as_str() {
        line.push_str(&format!(" ({m})"));
      }
      if let Some(d) = b["description"].as_str() {
        line.push_str(&format!(" — {d}"));
      }
      line.push_str("; mcp_read_resource reads it]");
      line
    }
    "resource" => resource(&b["resource"], n, out),
    other => format!("[content of type `{other}` left out]"),
  }
}

/// An embedded resource or one of `resources/read`'s contents.
fn resource(r: &Value, n: usize, out: &mut Output) -> String {
  let uri = r["uri"].as_str().unwrap_or("");
  let mime = r["mimeType"].as_str().unwrap_or("");
  if let Some(text) = r["text"].as_str() {
    return format!("[resource {uri}]\n{text}");
  }
  let Some(blob) = r["blob"].as_str() else {
    return format!("[resource {uri} without content]");
  };
  if mime.starts_with("image/") {
    let name = uri
      .rsplit('/')
      .next()
      .filter(|s| !s.is_empty())
      .map(str::to_string)
      .unwrap_or_else(|| format!("resource-{n}"));
    return match image(blob, &name, out) {
      Ok(line) => format!("[resource {uri}] {line}"),
      Err(e) => format!("[resource {uri}: an image that cannot be shown: {e}]"),
    };
  }
  // A text file the server sent as a blob.
  if let Ok(bytes) = attach::decode_base64(blob)
    && !bytes.contains(&0)
    && let Ok(text) = String::from_utf8(bytes.clone())
  {
    return format!("[resource {uri}]\n{text}");
  }
  format!(
    "[resource {uri} ({}, about {}) left out: binary content]",
    if mime.is_empty() { "no type" } else { mime },
    size(blob.len() * 3 / 4)
  )
}

/// A `tools/call` result.
pub fn tool_result(result: &Value, max_output: usize) -> Output {
  let mut out = Output {
    is_error: result["isError"].as_bool().unwrap_or(false),
    ..Output::default()
  };
  let mut parts = Vec::new();
  let blocks = result["content"].as_array().cloned().unwrap_or_default();
  for (i, b) in blocks.iter().enumerate() {
    parts.push(block(b, i + 1, &mut out));
  }
  let has_text = blocks.iter().any(|b| b["type"] == "text");
  if !has_text
    && let Some(s) = result.get("structuredContent").filter(|s| !s.is_null())
  {
    parts.push(serde_json::to_string_pretty(s).unwrap_or_default());
  }
  let text = parts.join("\n");
  let text = if text.trim().is_empty() {
    if out.is_error {
      "The tool failed without saying why.".to_string()
    } else {
      "(the tool returned nothing)".to_string()
    }
  } else {
    text
  };
  (out.text, out.cut) = cap(&text, max_output);
  out
}

/// A `resources/read` result.
pub fn resource_contents(result: &Value, max_output: usize) -> Output {
  let mut out = Output::default();
  let list = result["contents"].as_array().cloned().unwrap_or_default();
  let parts: Vec<String> = list
    .iter()
    .enumerate()
    .map(|(i, r)| resource(r, i + 1, &mut out))
    .collect();
  let text = if parts.is_empty() {
    "(the resource is empty)".to_string()
  } else {
    parts.join("\n")
  };
  (out.text, out.cut) = cap(&text, max_output);
  out
}

/// A `prompts/get` result as the text of a message: the messages' text,
/// in order, assistant parts marked.
pub fn prompt_text(result: &Value) -> String {
  let mut parts = Vec::new();
  let mut out = Output::default();
  for (i, m) in result["messages"]
    .as_array()
    .into_iter()
    .flatten()
    .enumerate()
  {
    let text = block(&m["content"], i + 1, &mut out);
    if m["role"] == "assistant" {
      parts.push(format!("(assistant) {text}"));
    } else {
      parts.push(text);
    }
  }
  parts.join("\n\n")
}

/// A short line for under the call: its first line, or what it holds.
pub fn summary(out: &Output) -> String {
  let first = out
    .text
    .lines()
    .map(str::trim)
    .find(|l| !l.is_empty())
    .unwrap_or("");
  let lines = out.text.lines().count();
  let mut s = if lines > 1 {
    let mut f: String = first.chars().take(80).collect();
    if f.len() < first.len() {
      f.push('…');
    }
    format!("{f} (+{} lines)", lines - 1)
  } else {
    let mut f: String = first.chars().take(120).collect();
    if f.len() < first.len() {
      f.push('…');
    }
    f
  };
  if !out.attachments.is_empty() {
    let n = out.attachments.len();
    s.push_str(&format!(" · {n} image{}", if n == 1 { "" } else { "s" }));
  }
  if out.cut {
    s.push_str(" · cut to the limit");
  }
  s
}

#[cfg(test)]
mod tests {
  use super::*;
  use serde_json::json;

  fn png() -> String {
    let img = image::RgbImage::from_pixel(4, 3, image::Rgb([200, 10, 10]));
    let mut bytes = Vec::new();
    img
      .write_to(
        &mut std::io::Cursor::new(&mut bytes),
        image::ImageFormat::Png,
      )
      .unwrap();
    attach::encode_base64(&bytes)
  }

  #[test]
  fn text_images_and_links_are_mapped() {
    let r = json!({"content": [
      {"type": "text", "text": "Found it."},
      {"type": "image", "data": png(), "mimeType": "image/png"},
      {"type": "resource_link", "uri": "file:///a/b.rs", "name": "b.rs",
       "mimeType": "text/x-rust"},
      {"type": "resource", "resource": {"uri": "mem://n", "text": "note"}},
      {"type": "audio", "data": "AAAA", "mimeType": "audio/wav"}
    ]});
    let out = tool_result(&r, 10_000);
    assert!(!out.is_error);
    assert_eq!(out.attachments.len(), 1);
    assert!(out.text.starts_with("Found it.\n[image image-2.png (4×3"));
    assert!(out.text.contains("[resource link: b.rs <file:///a/b.rs>"));
    assert!(out.text.contains("[resource mem://n]\nnote"));
    assert!(out.text.contains("audio (audio/wav"));
    assert!(summary(&out).ends_with("· 1 image"), "{}", summary(&out));
  }

  #[test]
  fn structured_content_stands_in_for_missing_text() {
    let r = json!({"content": [], "structuredContent": {"t": 22.5}});
    assert_eq!(tool_result(&r, 1000).text, "{\n  \"t\": 22.5\n}");
    let r = json!({"isError": true});
    let out = tool_result(&r, 1000);
    assert!(out.is_error && out.text.contains("failed"));
  }

  #[test]
  fn long_results_are_cut_with_a_note() {
    let long = "line of text\n".repeat(1000);
    let r = json!({"content": [{"type": "text", "text": long}]});
    let out = tool_result(&r, 2048);
    assert!(out.cut);
    assert!(out.text.len() < 2048 + 400);
    assert!(out.text.contains("[Cut: the result has 13"), "{}", out.text);
    // Cut at a line.
    assert!(out.text.contains("line of text\n[Cut"));
  }

  #[test]
  fn resources_and_prompts_become_text() {
    let r = json!({"contents": [
      {"uri": "file:///x.txt", "mimeType": "text/plain", "text": "hello"},
      {"uri": "file:///y.bin", "mimeType": "application/octet-stream",
       "blob": attach::encode_base64(&[0, 1, 2, 3])}
    ]});
    let out = resource_contents(&r, 1000);
    assert!(out.text.starts_with("[resource file:///x.txt]\nhello"));
    assert!(out.text.contains("binary content"));
    let p = json!({"messages": [
      {"role": "user", "content": {"type": "text", "text": "Review it."}},
      {"role": "assistant", "content": {"type": "text", "text": "Sure."}}
    ]});
    assert_eq!(prompt_text(&p), "Review it.\n\n(assistant) Sure.");
  }
}
