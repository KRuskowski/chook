//! Writes the JSON Schemas of the protocol types to a folder (default
//! `docs/protocol`):
//!
//! ```text
//! cargo run -p chook-protocol --features schema --example schema
//! ```

fn main() -> std::io::Result<()> {
  let dir = std::env::args()
    .nth(1)
    .unwrap_or_else(|| "docs/protocol".to_string());
  std::fs::create_dir_all(&dir)?;
  for (name, schema) in chook_protocol::schemas() {
    let text = serde_json::to_string_pretty(&schema)? + "\n";
    std::fs::write(std::path::Path::new(&dir).join(name), text)?;
  }
  println!("wrote the schemas to {dir}");
  Ok(())
}
