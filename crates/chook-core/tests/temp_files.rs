//! Temporary files go through `chook_core::scratch` only: a private
//! folder per process, cleaned up at the end. This fails when program
//! code (not tests) reaches for the shared system temporary folder or
//! the `tempfile` crate anywhere else. Test code (`tests/` folders,
//! `tests*.rs` files, items and modules under `#[cfg(test)]`) may.

use std::path::{Path, PathBuf};

/// What must not appear outside the scratch module.
const FORBIDDEN: &[&str] = &["temp_dir(", "tempfile::", "\"TMPDIR\""];

/// The scratch module itself, the only place allowed to decide where
/// temporary files go.
const ALLOWED: &[&str] = &["crates/chook-core/src/scratch.rs"];

fn repo() -> PathBuf {
  Path::new(env!("CARGO_MANIFEST_DIR"))
    .join("../..")
    .canonicalize()
    .unwrap()
}

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
  let Ok(entries) = std::fs::read_dir(dir) else {
    return;
  };
  for e in entries.flatten() {
    let path = e.path();
    let name = e.file_name().to_string_lossy().into_owned();
    if path.is_dir() {
      // Test code, fixtures and build output.
      if !matches!(name.as_str(), "tests" | "testdata" | "target") {
        rust_files(&path, out);
      }
    } else if name.ends_with(".rs") && !name.starts_with("tests") {
      out.push(path);
    }
  }
}

fn is_test_attribute(line: &str) -> bool {
  let t = line.trim_start();
  t.starts_with("#[cfg(test)]") || t.starts_with("#[cfg(all(test")
}

/// The program code of a file, without comments and without the items
/// under `#[cfg(test)]` (or `#[cfg(all(test, ...))]`): a `mod x { ... }`
/// block is skipped to its closing brace, and the name of a `mod x;` goes
/// to `test_mods`, so that its file is left out too.
fn program_lines<'a>(
  text: &'a str,
  test_mods: &mut Vec<String>,
) -> Vec<(usize, &'a str)> {
  let mut lines = Vec::new();
  let mut iter = text.lines().enumerate();
  while let Some((n, line)) = iter.next() {
    let t = line.trim_start();
    if is_test_attribute(line) {
      // Further attributes, then the item.
      let mut depth = 0i32;
      let mut opened = false;
      for (_, item) in iter.by_ref() {
        let it = item.trim();
        if it.starts_with("#[") && !opened {
          continue;
        }
        if !opened
          && let Some(name) = it
            .strip_prefix("pub ")
            .unwrap_or(it)
            .strip_prefix("mod ")
            .and_then(|r| r.strip_suffix(';'))
        {
          test_mods.push(name.trim().to_string());
          break;
        }
        depth += item.matches('{').count() as i32;
        depth -= item.matches('}').count() as i32;
        opened |= item.contains('{');
        if (opened && depth <= 0) || (!opened && it.ends_with(';')) {
          break;
        }
      }
      continue;
    }
    if t.starts_with("//") {
      continue;
    }
    lines.push((n + 1, line));
  }
  lines
}

/// The file of module `name` declared in `file`.
fn module_file(file: &Path, name: &str) -> Vec<PathBuf> {
  let dir = file.parent().unwrap();
  let stem = file.file_stem().unwrap().to_string_lossy();
  let base = if matches!(stem.as_ref(), "mod" | "lib" | "main") {
    dir.to_path_buf()
  } else {
    dir.join(stem.as_ref())
  };
  vec![
    base.join(format!("{name}.rs")),
    base.join(name).join("mod.rs"),
  ]
}

#[test]
fn no_temporary_files_outside_the_scratch_module() {
  let repo = repo();
  let mut files = Vec::new();
  for dir in ["crates", "gui/src", "gui/examples"] {
    rust_files(&repo.join(dir), &mut files);
  }
  assert!(files.len() > 50, "found only {} files", files.len());
  // Files of modules that exist only in tests.
  let mut test_files = Vec::new();
  for file in &files {
    let mut mods = Vec::new();
    program_lines(&std::fs::read_to_string(file).unwrap(), &mut mods);
    for m in mods {
      test_files.extend(module_file(file, &m));
    }
  }
  let mut found = Vec::new();
  for file in &files {
    let rel = file.strip_prefix(&repo).unwrap().to_string_lossy();
    let rel = rel.replace('\\', "/");
    if ALLOWED.contains(&rel.as_str()) || test_files.contains(file) {
      continue;
    }
    let text = std::fs::read_to_string(file).unwrap();
    for (n, line) in program_lines(&text, &mut Vec::new()) {
      if FORBIDDEN.iter().any(|f| line.contains(f)) {
        found.push(format!("{rel}:{n}: {}", line.trim()));
      }
    }
  }
  assert!(
    found.is_empty(),
    "temporary files outside chook_core::scratch (use scratch::file, \
     scratch::dir or scratch::atomic_write):\n{}",
    found.join("\n")
  );
}

#[test]
fn the_check_sees_what_it_looks_for() {
  let text = [
    "fn a() {",
    "  let d = std::env::temp_dir();",
    "}",
    "// std::env::temp_dir() in a comment",
    "#[cfg(test)]",
    "mod tests {",
    "  fn b() {",
    "    tempfile::tempdir();",
    "  }",
    "}",
    "#[cfg(test)]",
    "mod quality;",
    "#[cfg(all(test, unix))]",
    "#[test]",
    "fn c() { tempfile::tempdir(); }",
    "fn d() { let x = tempfile::tempdir(); }",
  ]
  .join("\n");
  let mut mods = Vec::new();
  let lines = program_lines(&text, &mut mods);
  let hits: Vec<usize> = lines
    .iter()
    .filter(|(_, l)| FORBIDDEN.iter().any(|f| l.contains(f)))
    .map(|(n, _)| *n)
    .collect();
  // Line 2, and the program code after the test items.
  assert_eq!(hits, [2, 16], "{lines:?}");
  assert_eq!(mods, ["quality"]);
  let f = Path::new("/r/src/memory/mod.rs");
  assert!(
    module_file(f, "quality").contains(&"/r/src/memory/quality.rs".into())
  );
  let f = Path::new("/r/src/scratch.rs");
  let tests = PathBuf::from("/r/src/scratch/tests.rs");
  assert!(module_file(f, "tests").contains(&tests));
}
