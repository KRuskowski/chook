//! Tests of the file tools and the sandbox's path confinement, each in its
//! own temporary folder.

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tempfile::TempDir;

use super::*;
use crate::audit::AuditLog;
use crate::sandbox::{Access, Sandbox};

/// A sandbox root next to a folder outside of it.
struct Fixture {
  _dir: TempDir,
  root: PathBuf,
  outside: PathBuf,
  log: PathBuf,
  sb: Sandbox,
}

fn fixture(access: Access) -> Fixture {
  let dir = tempfile::tempdir().unwrap();
  let base = crate::paths::canonical(dir.path()).unwrap();
  let root = base.join("root");
  let outside = base.join("outside");
  fs::create_dir_all(&root).unwrap();
  fs::create_dir_all(&outside).unwrap();
  fs::write(outside.join("secret.txt"), "outside data\n").unwrap();
  fs::write(base.join("x"), "parent data\n").unwrap();
  let log = base.join("data").join("audit.log");
  let sb = Sandbox::new(&root, access)
    .unwrap()
    .with_audit_log(AuditLog::new(&log));
  Fixture {
    _dir: dir,
    root,
    outside,
    log,
    sb,
  }
}

fn call(name: &str, args: Value) -> ToolCall {
  ToolCall {
    id: "call_1".to_string(),
    name: name.to_string(),
    arguments: args.to_string(),
  }
}

/// Plans and, if that works, applies (approving any change).
fn run(sb: &Sandbox, name: &str, args: Value) -> Result<String, String> {
  sb.plan(&call(name, args))
    .map(|plan| sb.apply(plan))
    .map_err(|e| e.to_string())
}

fn plan(sb: &Sandbox, name: &str, args: Value) -> Result<Plan, String> {
  sb.plan(&call(name, args)).map_err(|e| e.to_string())
}

fn read(sb: &Sandbox, path: &str) -> Result<String, String> {
  run(sb, "read_file", json!({ "path": path }))
}

fn audit_lines(path: &Path) -> Vec<Value> {
  fs::read_to_string(path)
    .unwrap_or_default()
    .lines()
    .map(|l| serde_json::from_str(l).unwrap())
    .collect()
}

#[cfg(unix)]
fn symlink(target: &Path, link: &Path) {
  std::os::unix::fs::symlink(target, link).unwrap();
}

// Path confinement.

#[test]
fn parent_escape_is_refused() {
  let f = fixture(Access::ReadWrite);
  let err = read(&f.sb, "../x").unwrap_err();
  assert!(err.contains("outside the project folder"), "{err}");
  let err = read(&f.sb, "../outside/secret.txt").unwrap_err();
  assert!(err.contains("outside the project folder"), "{err}");
}

#[test]
fn absolute_path_outside_is_refused() {
  let f = fixture(Access::ReadWrite);
  let err = read(&f.sb, "/etc/passwd").unwrap_err();
  assert!(err.contains("outside the project folder"), "{err}");
  let outside = f.outside.join("secret.txt");
  let err = read(&f.sb, outside.to_str().unwrap()).unwrap_err();
  assert!(err.contains("outside the project folder"), "{err}");
}

#[test]
fn dot_dot_through_a_subfolder_is_refused() {
  let f = fixture(Access::ReadWrite);
  fs::create_dir(f.root.join("a")).unwrap();
  fs::write(f.root.join("b.txt"), "b\n").unwrap();
  let err = read(&f.sb, "a/../../x").unwrap_err();
  assert!(err.contains("outside the project folder"), "{err}");
  // Staying inside is fine.
  assert_eq!(read(&f.sb, "a/../b.txt").unwrap(), "b\n");
  let err = run(
    &f.sb,
    "write_file",
    json!({"path": "a/../../y", "content": "y"}),
  )
  .unwrap_err();
  assert!(err.contains("outside the project folder"), "{err}");
  assert!(!f.root.parent().unwrap().join("y").exists());
}

#[test]
fn absolute_path_inside_is_allowed() {
  let f = fixture(Access::ReadWrite);
  fs::write(f.root.join("a.txt"), "hello\n").unwrap();
  let abs = f.root.join("a.txt");
  assert_eq!(read(&f.sb, abs.to_str().unwrap()).unwrap(), "hello\n");
}

#[cfg(unix)]
#[test]
fn symlink_to_a_file_outside_is_refused() {
  let f = fixture(Access::ReadWrite);
  symlink(&f.outside.join("secret.txt"), &f.root.join("link.txt"));
  let err = read(&f.sb, "link.txt").unwrap_err();
  assert!(err.contains("symbolic link"), "{err}");
  let err = run(
    &f.sb,
    "edit_file",
    json!({"path": "link.txt", "old_text": "outside", "new_text": "x"}),
  )
  .unwrap_err();
  assert!(err.contains("symbolic link"), "{err}");
  let err = run(
    &f.sb,
    "write_file",
    json!({"path": "link.txt", "content": ""}),
  )
  .unwrap_err();
  assert!(err.contains("symbolic link"), "{err}");
  assert_eq!(
    fs::read_to_string(f.outside.join("secret.txt")).unwrap(),
    "outside data\n"
  );
}

#[cfg(unix)]
#[test]
fn writing_through_a_symlinked_folder_to_outside_is_refused() {
  let f = fixture(Access::ReadWrite);
  symlink(&f.outside, &f.root.join("ldir"));
  let err = run(
    &f.sb,
    "write_file",
    json!({"path": "ldir/new.txt", "content": "planted"}),
  )
  .unwrap_err();
  assert!(err.contains("symbolic link"), "{err}");
  let err = run(
    &f.sb,
    "write_file",
    json!({"path": "ldir/deeper/new.txt", "content": "planted"}),
  )
  .unwrap_err();
  assert!(err.contains("symbolic link"), "{err}");
  assert!(!f.outside.join("new.txt").exists());
  assert!(!f.outside.join("deeper").exists());
  let err = read(&f.sb, "ldir/secret.txt").unwrap_err();
  assert!(err.contains("symbolic link"), "{err}");
  let err = run(&f.sb, "list_files", json!({"path": "ldir"})).unwrap_err();
  assert!(err.contains("symbolic link"), "{err}");
  let err = run(&f.sb, "search", json!({"pattern": "data", "path": "ldir"}))
    .unwrap_err();
  assert!(err.contains("symbolic link"), "{err}");
}

#[cfg(unix)]
#[test]
fn symlink_inside_is_followed_and_kept() {
  let f = fixture(Access::ReadWrite);
  fs::write(f.root.join("real.txt"), "one\n").unwrap();
  symlink(Path::new("real.txt"), &f.root.join("alias.txt"));
  assert_eq!(read(&f.sb, "alias.txt").unwrap(), "one\n");
  run(
    &f.sb,
    "edit_file",
    json!({"path": "alias.txt", "old_text": "one", "new_text": "two"}),
  )
  .unwrap();
  assert_eq!(
    fs::read_to_string(f.root.join("real.txt")).unwrap(),
    "two\n"
  );
  let meta = fs::symlink_metadata(f.root.join("alias.txt")).unwrap();
  assert!(
    meta.file_type().is_symlink(),
    "the link must survive the write"
  );
}

#[cfg(unix)]
#[test]
fn dangling_symlink_is_refused() {
  let f = fixture(Access::ReadWrite);
  symlink(&f.outside.join("missing"), &f.root.join("dangling"));
  let err = run(
    &f.sb,
    "write_file",
    json!({"path": "dangling", "content": "x"}),
  )
  .unwrap_err();
  assert!(err.contains("does not exist"), "{err}");
  assert!(!f.outside.join("missing").exists());
}

#[cfg(unix)]
#[test]
fn fifo_is_not_read() {
  let f = fixture(Access::ReadWrite);
  let fifo = f.root.join("pipe");
  let c = std::ffi::CString::new(fifo.to_str().unwrap()).unwrap();
  assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
  let err = read(&f.sb, "pipe").unwrap_err();
  assert!(err.contains("not a regular file"), "{err}");
}

#[test]
fn missing_files_and_folders_are_reported() {
  let f = fixture(Access::ReadWrite);
  let err = read(&f.sb, "nope.txt").unwrap_err();
  assert!(err.contains("does not exist"), "{err}");
  fs::create_dir(f.root.join("dir")).unwrap();
  let err = read(&f.sb, "dir").unwrap_err();
  assert!(err.contains("is a folder"), "{err}");
  fs::write(f.root.join("file"), "").unwrap();
  let err = read(&f.sb, "file/inner").unwrap_err();
  assert!(err.contains("is a file"), "{err}");
}

// Policy: secrets, .git, read-only access.

#[test]
fn secrets_are_not_read_or_changed() {
  let f = fixture(Access::ReadWrite);
  fs::write(f.root.join(".env"), "TOKEN=hunter2\n").unwrap();
  fs::create_dir(f.root.join("certs")).unwrap();
  fs::write(f.root.join("certs/server.pem"), "-----BEGIN-----\n").unwrap();
  fs::write(f.root.join("id_rsa"), "PRIVATE\n").unwrap();
  fs::write(f.root.join("id_rsa.pub"), "ssh-rsa AAAA\n").unwrap();
  for path in [".env", "certs/server.pem", "id_rsa", "./certs/../.env"] {
    let err = read(&f.sb, path).unwrap_err();
    assert!(err.contains("secrets"), "{path}: {err}");
  }
  let err = run(
    &f.sb,
    "edit_file",
    json!({"path": ".env", "old_text": "hunter2", "new_text": "x"}),
  )
  .unwrap_err();
  assert!(err.contains("secrets"), "{err}");
  assert!(read(&f.sb, "id_rsa.pub").is_ok());

  // Search skips them and says so; listing shows the names only.
  let out = run(&f.sb, "search", json!({"pattern": "hunter2"})).unwrap();
  assert!(!out.contains("TOKEN"), "{out}");
  assert!(out.contains("look like secrets"), "{out}");
  let out = run(&f.sb, "list_files", json!({})).unwrap();
  assert!(out.contains(".env"), "{out}");

  // Explicitly allowed.
  let sb = Sandbox::new(&f.root, Access::ReadOnly)
    .unwrap()
    .allow_secrets(true);
  assert_eq!(read(&sb, ".env").unwrap(), "TOKEN=hunter2\n");
}

#[cfg(unix)]
#[test]
fn harmless_link_to_a_secret_is_refused() {
  let f = fixture(Access::ReadWrite);
  fs::write(f.root.join(".env"), "TOKEN=hunter2\n").unwrap();
  symlink(Path::new(".env"), &f.root.join("notes.txt"));
  let err = read(&f.sb, "notes.txt").unwrap_err();
  assert!(err.contains("secrets"), "{err}");
}

#[test]
fn git_internals_are_not_written() {
  let f = fixture(Access::ReadWrite);
  fs::create_dir(f.root.join(".git")).unwrap();
  fs::write(f.root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
  for path in [".git/config", ".git/hooks/pre-commit", ".GIT/HEAD"] {
    let err = run(&f.sb, "write_file", json!({"path": path, "content": "x"}))
      .unwrap_err();
    assert!(err.contains(".git"), "{path}: {err}");
  }
  let err = run(
    &f.sb,
    "edit_file",
    json!({"path": ".git/HEAD", "old_text": "main", "new_text": "evil"}),
  )
  .unwrap_err();
  assert!(err.contains(".git"), "{err}");
  assert!(!f.root.join(".git/hooks").exists());
  // Reading is fine.
  assert!(read(&f.sb, ".git/HEAD").is_ok());
}

#[test]
fn read_only_access_offers_and_runs_no_write_tools() {
  let f = fixture(Access::ReadOnly);
  let names = |defs: Value| -> Vec<String> {
    defs
      .as_array()
      .unwrap()
      .iter()
      .map(|d| d["function"]["name"].as_str().unwrap().to_string())
      .collect()
  };
  assert_eq!(
    names(definitions(Access::ReadOnly)),
    ["list_files", "read_file", "search"]
  );
  assert_eq!(
    names(definitions(Access::ReadWrite)),
    [
      "list_files",
      "read_file",
      "search",
      "write_file",
      "edit_file"
    ]
  );
  assert_eq!(f.sb.definitions(), definitions(Access::ReadOnly));

  fs::write(f.root.join("a.txt"), "a\n").unwrap();
  let err = run(
    &f.sb,
    "write_file",
    json!({"path": "b.txt", "content": "b"}),
  )
  .unwrap_err();
  assert!(err.contains("read-only"), "{err}");
  let err = run(
    &f.sb,
    "edit_file",
    json!({"path": "a.txt", "old_text": "a", "new_text": "b"}),
  )
  .unwrap_err();
  assert!(err.contains("read-only"), "{err}");
  assert!(!f.root.join("b.txt").exists());
  assert_eq!(fs::read_to_string(f.root.join("a.txt")).unwrap(), "a\n");
}

#[test]
fn definitions_are_valid_function_schemas() {
  for def in definitions(Access::ReadWrite).as_array().unwrap() {
    assert_eq!(def["type"], "function");
    let params = &def["function"]["parameters"];
    assert_eq!(params["type"], "object");
    for required in params["required"].as_array().unwrap() {
      let name = required.as_str().unwrap();
      assert!(params["properties"].get(name).is_some(), "{name}");
    }
  }
}

#[test]
fn bad_calls_get_readable_errors() {
  let f = fixture(Access::ReadWrite);
  let err = run(&f.sb, "run_shell", json!({"cmd": "rm -rf /"})).unwrap_err();
  assert!(err.contains("Unknown tool"), "{err}");
  assert!(err.contains("edit_file"), "{err}");
  let bad = ToolCall {
    id: String::new(),
    name: "read_file".to_string(),
    arguments: "{not json".to_string(),
  };
  let err = f.sb.plan(&bad).unwrap_err().to_string();
  assert!(err.contains("Invalid arguments for read_file"), "{err}");
  let err = run(&f.sb, "read_file", json!({})).unwrap_err();
  assert!(err.contains("missing field `path`"), "{err}");
  // No arguments at all is fine for list_files.
  let empty = ToolCall {
    id: String::new(),
    name: "list_files".to_string(),
    arguments: String::new(),
  };
  assert!(f.sb.plan(&empty).is_ok());
}

// read_file.

#[test]
fn binary_files_are_refused() {
  let f = fixture(Access::ReadWrite);
  fs::write(f.root.join("blob.bin"), b"\x7fELF\x00\x01\x02").unwrap();
  let err = read(&f.sb, "blob.bin").unwrap_err();
  assert!(err.contains("binary"), "{err}");
  let err = run(
    &f.sb,
    "edit_file",
    json!({"path": "blob.bin", "old_text": "ELF", "new_text": "x"}),
  )
  .unwrap_err();
  assert!(err.contains("binary"), "{err}");
  fs::write(f.root.join("latin1.txt"), b"caf\xe9 au lait\n").unwrap();
  assert!(read(&f.sb, "latin1.txt").unwrap_err().contains("binary"));
}

#[test]
fn images_come_back_as_an_image_with_the_result() {
  use crate::attach::{Content, samples};
  let f = fixture(Access::ReadOnly);
  fs::create_dir_all(f.root.join("img")).unwrap();
  fs::write(f.root.join("img/plot.png"), samples::png(2000, 1000)).unwrap();
  let out = read(&f.sb, "img/plot.png").unwrap();
  assert!(out.starts_with("`img/plot.png` is an image ("), "{out}");
  assert!(out.contains("1568×784 as sent as PNG"), "{out}");
  assert!(out.contains("scaled down from 2000×1000"), "{out}");
  assert!(out.ends_with("it is attached to this result."), "{out}");
  let files = f.sb.take_attachments();
  assert_eq!(files.len(), 1);
  assert!(matches!(
    files[0].content,
    Content::Image {
      width: 1568,
      height: 784,
      ..
    }
  ));
  assert!(f.sb.take_attachments().is_empty(), "taken once");
  assert_eq!(
    crate::agent::result_summary("read_file", &out).as_deref(),
    Some("image 1568×784")
  );
  // Still only inside the sandbox.
  fs::write(f.outside.join("o.png"), samples::png(4, 4)).unwrap();
  assert!(read(&f.sb, "../outside/o.png").is_err());
  assert!(f.sb.take_attachments().is_empty());
}

#[test]
fn pdfs_come_back_as_their_text() {
  let f = fixture(Access::ReadOnly);
  let pdf = crate::attach::samples::pdf("Quarterly numbers", 2);
  fs::write(f.root.join("report.pdf"), pdf).unwrap();
  let out = read(&f.sb, "report.pdf").unwrap();
  assert!(
    out.starts_with("[`report.pdf`: the text of a PDF of 2 pages"),
    "{out}"
  );
  assert!(
    out.contains("layout, pictures and charts are lost"),
    "{out}"
  );
  assert!(out.contains("Quarterly numbers"), "{out}");
  assert!(
    f.sb.take_attachments().is_empty(),
    "no document for the model"
  );
  assert_eq!(
    crate::agent::result_summary("read_file", &out).as_deref(),
    Some("text of a PDF, 2 pages")
  );
}

#[test]
fn line_ranges() {
  let f = fixture(Access::ReadWrite);
  fs::write(f.root.join("l.txt"), "1\n2\n3\n4\n5\n").unwrap();
  let out = run(
    &f.sb,
    "read_file",
    json!({"path": "l.txt", "start_line": 2, "end_line": 3}),
  )
  .unwrap();
  assert_eq!(out, "[l.txt: lines 2-3 of 5]\n2\n3\n");
  let err = run(
    &f.sb,
    "read_file",
    json!({"path": "l.txt", "start_line": 9}),
  )
  .unwrap_err();
  assert!(err.contains("has 5 lines"), "{err}");
  let err = run(
    &f.sb,
    "read_file",
    json!({"path": "l.txt", "start_line": 3, "end_line": 2}),
  )
  .unwrap_err();
  assert!(err.contains("before start_line"), "{err}");
  fs::write(f.root.join("empty.txt"), "").unwrap();
  assert!(read(&f.sb, "empty.txt").unwrap().contains("is empty"));
}

#[test]
fn large_files_are_truncated_with_a_notice() {
  let f = fixture(Access::ReadWrite);
  let line = format!("{}\n", "x".repeat(99));
  let text = line.repeat(3000); // 300 000 bytes
  fs::write(f.root.join("big.txt"), &text).unwrap();
  let out = read(&f.sb, "big.txt").unwrap();
  assert!(out.len() < READ_LIMIT + 300, "{}", out.len());
  assert!(
    out.starts_with("[big.txt: lines 1-2621 of 3000]\n"),
    "{}",
    &out[..60]
  );
  assert!(
    out.contains("Continue with start_line=2622"),
    "{}",
    &out[out.len() - 200..]
  );
  let rest = run(
    &f.sb,
    "read_file",
    json!({"path": "big.txt", "start_line": 2622}),
  )
  .unwrap();
  assert!(rest.starts_with("[big.txt: lines 2622-3000 of 3000]\n"));
  assert!(!rest.contains("Truncated"));

  // One enormous line is cut, not dropped.
  fs::write(f.root.join("min.js"), "y".repeat(400 * 1024)).unwrap();
  let out = read(&f.sb, "min.js").unwrap();
  assert!(
    out.contains("line 1 is longer than 256 KiB"),
    "{}",
    &out[out.len() - 100..]
  );
  assert!(out.len() < READ_LIMIT + 300);
}

// list_files and search.

fn ignore_fixture() -> Fixture {
  let f = fixture(Access::ReadWrite);
  let r = &f.root;
  fs::write(r.join(".gitignore"), "ignored/\n*.log\n").unwrap();
  for dir in ["src", "ignored", "target/debug", "node_modules/pkg", ".git"] {
    fs::create_dir_all(r.join(dir)).unwrap();
  }
  fs::write(r.join("src/main.rs"), "fn main() { needle(); }\n").unwrap();
  fs::write(r.join("src/lib.rs"), "// Needle in lower case\n").unwrap();
  fs::write(r.join("keep.txt"), "needle\n").unwrap();
  fs::write(r.join("debug.log"), "needle\n").unwrap();
  fs::write(r.join("ignored/x.txt"), "needle\n").unwrap();
  fs::write(r.join("target/debug/out.txt"), "needle\n").unwrap();
  fs::write(r.join("node_modules/pkg/index.js"), "needle\n").unwrap();
  fs::write(r.join(".git/config"), "needle\n").unwrap();
  f
}

#[test]
fn listing_respects_gitignore_and_skips_build_folders() {
  let f = ignore_fixture();
  let out = run(&f.sb, "list_files", json!({"recursive": true})).unwrap();
  let lines: Vec<&str> = out.lines().collect();
  assert_eq!(
    lines,
    [
      ".gitignore",
      "keep.txt",
      "src/",
      "src/lib.rs",
      "src/main.rs"
    ],
    "{out}"
  );
  let out = run(&f.sb, "list_files", json!({})).unwrap();
  assert_eq!(
    out.lines().collect::<Vec<_>>(),
    [".gitignore", "keep.txt", "src/"]
  );
  let out = run(&f.sb, "list_files", json!({"path": "src"})).unwrap();
  assert_eq!(out, "src/lib.rs\nsrc/main.rs");
  // Asking for an ignored folder by name still lists it.
  let out = run(&f.sb, "list_files", json!({"path": "ignored"})).unwrap();
  assert_eq!(out, "ignored/x.txt");
}

#[test]
fn listing_with_a_glob() {
  let f = ignore_fixture();
  let out = run(&f.sb, "list_files", json!({"glob": "*.rs"})).unwrap();
  assert_eq!(out, "src/lib.rs\nsrc/main.rs");
  let out = run(&f.sb, "list_files", json!({"glob": "*.py"})).unwrap();
  assert!(out.contains("No files"), "{out}");
  let err = run(&f.sb, "list_files", json!({"glob": "a[b"})).unwrap_err();
  assert!(err.contains("Invalid glob"), "{err}");
}

#[test]
fn listing_is_capped() {
  let f = fixture(Access::ReadWrite);
  for i in 0..(LIST_LIMIT + 5) {
    fs::write(f.root.join(format!("f{i:04}")), "").unwrap();
  }
  let out = run(&f.sb, "list_files", json!({})).unwrap();
  assert_eq!(out.lines().count(), LIST_LIMIT + 1);
  assert!(out.contains(&format!("showing {LIST_LIMIT} of {}", LIST_LIMIT + 5)));
}

#[test]
fn search_respects_gitignore_and_reports_lines() {
  let f = ignore_fixture();
  let out = run(&f.sb, "search", json!({"pattern": "needle"})).unwrap();
  assert_eq!(
    out,
    "keep.txt:1: needle\nsrc/main.rs:1: fn main() { needle(); }\n\
     [2 matching lines in 2 files]"
  );
  let out = run(
    &f.sb,
    "search",
    json!({"pattern": "needle", "case_insensitive": true, "glob": "*.rs"}),
  )
  .unwrap();
  assert!(out.contains("src/lib.rs:1: // Needle"), "{out}");
  assert!(!out.contains("keep.txt"), "{out}");
  let out = run(
    &f.sb,
    "search",
    json!({"pattern": "needle", "path": "src/main.rs"}),
  )
  .unwrap();
  assert!(out.starts_with("src/main.rs:1:"), "{out}");
  let out = run(&f.sb, "search", json!({"pattern": "absent"})).unwrap();
  assert!(out.contains("No matches"), "{out}");
  let err = run(&f.sb, "search", json!({"pattern": "(unclosed"})).unwrap_err();
  assert!(err.contains("Invalid regular expression"), "{err}");
}

#[test]
fn search_is_capped() {
  let f = fixture(Access::ReadWrite);
  fs::write(f.root.join("many.txt"), "hit\n".repeat(SEARCH_LIMIT + 50))
    .unwrap();
  let out = run(&f.sb, "search", json!({"pattern": "hit"})).unwrap();
  assert_eq!(
    out.lines().filter(|l| l.starts_with("many.txt:")).count(),
    SEARCH_LIMIT
  );
  assert!(out.contains("Stopped after"), "{out}");
}

// write_file and edit_file.

#[test]
fn edit_must_match_exactly_once() {
  let f = fixture(Access::ReadWrite);
  fs::write(f.root.join("e.txt"), "alpha\n  beta\nalpha\n").unwrap();
  let edit = |old: &str, new: &str| {
    run(
      &f.sb,
      "edit_file",
      json!({"path": "e.txt", "old_text": old, "new_text": new}),
    )
  };
  let err = edit("gamma", "x").unwrap_err();
  assert!(err.contains("not found"), "{err}");
  // Wrong indentation gets a hint with the line number.
  let err = edit("    beta\nalpha", "x").unwrap_err();
  assert!(err.contains("at line 2"), "{err}");
  let err = edit("alpha", "x").unwrap_err();
  assert!(err.contains("occurs 2 times"), "{err}");
  assert!(err.contains("lines 1, 3"), "{err}");
  let err = edit("", "x").unwrap_err();
  assert!(err.contains("empty"), "{err}");
  let err = edit("beta", "beta").unwrap_err();
  assert!(err.contains("identical"), "{err}");
  assert_eq!(
    fs::read_to_string(f.root.join("e.txt")).unwrap(),
    "alpha\n  beta\nalpha\n"
  );
  let out = edit("  beta\nalpha", "  BETA\nomega").unwrap();
  assert!(out.contains("Edited `e.txt`"), "{out}");
  assert_eq!(
    fs::read_to_string(f.root.join("e.txt")).unwrap(),
    "alpha\n  BETA\nomega\n"
  );
  let err = run(
    &f.sb,
    "edit_file",
    json!({"path": "nope.txt", "old_text": "a", "new_text": "b"}),
  )
  .unwrap_err();
  assert!(err.contains("write_file"), "{err}");
}

#[test]
fn crlf_line_endings_are_kept() {
  let f = fixture(Access::ReadWrite);
  fs::write(f.root.join("w.txt"), "one\r\ntwo\r\nthree\r\n").unwrap();
  run(
    &f.sb,
    "edit_file",
    json!({"path": "w.txt", "old_text": "one\ntwo", "new_text": "1\n2\n2b"}),
  )
  .unwrap();
  assert_eq!(
    fs::read(f.root.join("w.txt")).unwrap(),
    b"1\r\n2\r\n2b\r\nthree\r\n"
  );
  run(
    &f.sb,
    "write_file",
    json!({"path": "w.txt", "content": "new\nlines\n"}),
  )
  .unwrap();
  assert_eq!(fs::read(f.root.join("w.txt")).unwrap(), b"new\r\nlines\r\n");
  // LF files stay LF; new files are written as given.
  fs::write(f.root.join("u.txt"), "a\nb\n").unwrap();
  run(
    &f.sb,
    "write_file",
    json!({"path": "u.txt", "content": "c\nd\n"}),
  )
  .unwrap();
  assert_eq!(fs::read(f.root.join("u.txt")).unwrap(), b"c\nd\n");
}

#[test]
fn plan_computes_a_diff_without_touching_the_disk() {
  let f = fixture(Access::ReadWrite);
  fs::write(f.root.join("p.txt"), "keep\nold line\nkeep too\n").unwrap();
  let p = plan(
    &f.sb,
    "edit_file",
    json!({"path": "p.txt", "old_text": "old line", "new_text": "new line"}),
  )
  .unwrap();
  assert!(p.needs_approval());
  assert_eq!(p.tool(), "edit_file");
  assert_eq!(p.call_id(), "call_1");
  assert_eq!(p.paths(), ["p.txt"]);
  assert_eq!(p.summary(), "Edit p.txt (+1 -1)");
  let diff = p.diff().unwrap();
  assert!(diff.contains("--- a/p.txt\n+++ b/p.txt\n"), "{diff}");
  assert!(diff.contains("\n-old line\n+new line\n"), "{diff}");
  assert_eq!(
    fs::read_to_string(f.root.join("p.txt")).unwrap(),
    "keep\nold line\nkeep too\n"
  );
  let out = f.sb.apply(p);
  assert_eq!(out, "Edited `p.txt` (+1 -1 lines).");
  assert_eq!(
    fs::read_to_string(f.root.join("p.txt")).unwrap(),
    "keep\nnew line\nkeep too\n"
  );
}

#[test]
fn new_files_and_folders_are_created_on_apply_only() {
  let f = fixture(Access::ReadWrite);
  let p = plan(
    &f.sb,
    "write_file",
    json!({"path": "a/b/new.txt", "content": "x\ny\n"}),
  )
  .unwrap();
  assert_eq!(p.summary(), "Create a/b/new.txt (+2 lines)");
  assert!(
    p.diff()
      .unwrap()
      .starts_with("--- /dev/null\n+++ b/a/b/new.txt\n")
  );
  assert!(!f.root.join("a").exists());
  let out = f.sb.apply(p);
  assert!(out.starts_with("Created `a/b/new.txt`"), "{out}");
  assert_eq!(
    fs::read_to_string(f.root.join("a/b/new.txt")).unwrap(),
    "x\ny\n"
  );
  // No temporary files are left behind.
  let names: Vec<_> = fs::read_dir(f.root.join("a/b")).unwrap().collect();
  assert_eq!(names.len(), 1);
}

#[test]
fn read_tools_run_at_plan_time() {
  let f = fixture(Access::ReadWrite);
  fs::write(f.root.join("r.txt"), "content\n").unwrap();
  let p = plan(&f.sb, "read_file", json!({"path": "r.txt"})).unwrap();
  assert!(!p.needs_approval());
  assert!(p.diff().is_none());
  assert_eq!(p.output(), Some("content\n"));
  assert_eq!(f.sb.apply(p), "content\n");
}

#[test]
fn denied_changes_are_not_written() {
  let f = fixture(Access::ReadWrite);
  let p = plan(
    &f.sb,
    "write_file",
    json!({"path": "d.txt", "content": "x"}),
  )
  .unwrap();
  let out = f.sb.deny(p, Some("not that file"));
  assert!(out.contains("declined"), "{out}");
  assert!(out.contains("not that file"), "{out}");
  assert!(!f.root.join("d.txt").exists());
}

#[test]
fn edits_planned_together_apply_one_after_another() {
  let f = fixture(Access::ReadWrite);
  fs::write(f.root.join("m.txt"), "a\nb\nc\n").unwrap();
  let edit = |old: &str, new: &str| {
    plan(
      &f.sb,
      "edit_file",
      json!({"path": "m.txt", "old_text": old, "new_text": new}),
    )
    .unwrap()
  };
  let first = edit("a", "A");
  let second = edit("c", "C");
  let stale_write = plan(
    &f.sb,
    "write_file",
    json!({"path": "m.txt", "content": "z\n"}),
  )
  .unwrap();
  f.sb.apply(first);
  let out = f.sb.apply(second);
  assert!(out.starts_with("Edited"), "{out}");
  assert_eq!(
    fs::read_to_string(f.root.join("m.txt")).unwrap(),
    "A\nb\nC\n"
  );
  let out = f.sb.apply(stale_write);
  assert!(
    out.contains("changed after this change was proposed"),
    "{out}"
  );
  assert_eq!(
    fs::read_to_string(f.root.join("m.txt")).unwrap(),
    "A\nb\nC\n"
  );
}

#[cfg(unix)]
#[test]
fn permissions_are_kept() {
  use std::os::unix::fs::PermissionsExt;
  let f = fixture(Access::ReadWrite);
  let path = f.root.join("run.sh");
  fs::write(&path, "echo hi\n").unwrap();
  fs::set_permissions(&path, fs::Permissions::from_mode(0o750)).unwrap();
  run(
    &f.sb,
    "edit_file",
    json!({"path": "run.sh", "old_text": "hi", "new_text": "ho"}),
  )
  .unwrap();
  let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
  assert_eq!(mode, 0o750);
}

// Audit log.

#[test]
fn every_call_leaves_an_audit_line() {
  let f = fixture(Access::ReadWrite);
  fs::write(f.root.join("a.txt"), "hello\n").unwrap();
  read(&f.sb, "a.txt").unwrap();
  read(&f.sb, "../x").unwrap_err();
  let p = plan(
    &f.sb,
    "write_file",
    json!({"path": "b.txt", "content": "bb"}),
  )
  .unwrap();
  f.sb.apply(p);
  let p = plan(
    &f.sb,
    "write_file",
    json!({"path": "c.txt", "content": "c"}),
  )
  .unwrap();
  f.sb.deny(p, Some("no"));
  assert!(f.sb.take_audit_error().is_none());

  let lines = audit_lines(&f.log);
  assert_eq!(lines.len(), 4, "{lines:?}");
  assert_eq!(lines[0]["tool"], "read_file");
  assert_eq!(lines[0]["outcome"], "approved");
  assert_eq!(lines[0]["paths"], json!(["a.txt"]));
  assert_eq!(lines[0]["bytes"], 6);
  assert_eq!(lines[1]["outcome"], "error");
  assert_eq!(lines[1]["paths"], json!(["../x"]));
  assert!(lines[1]["detail"].as_str().unwrap().contains("outside"));
  assert_eq!(lines[2]["tool"], "write_file");
  assert_eq!(lines[2]["outcome"], "approved");
  assert_eq!(lines[2]["bytes"], 2);
  assert_eq!(lines[3]["outcome"], "denied");
  assert_eq!(lines[3]["detail"], "no");
  for line in &lines {
    assert!(line["time"].as_str().unwrap().ends_with('Z'));
  }
}

#[test]
fn audit_failures_do_not_break_tool_calls() {
  let f = fixture(Access::ReadWrite);
  fs::write(f.root.join("a.txt"), "hello\n").unwrap();
  // The log's "folder" is a file, so it cannot be written.
  let blocker = f.root.join("blocker");
  fs::write(&blocker, "").unwrap();
  let sb = Sandbox::new(&f.root, Access::ReadOnly)
    .unwrap()
    .with_audit_log(AuditLog::new(blocker.join("audit.log")));
  assert_eq!(read(&sb, "a.txt").unwrap(), "hello\n");
  assert!(
    sb.take_audit_error()
      .unwrap()
      .contains("cannot write audit log")
  );
  assert!(sb.take_audit_error().is_none());
}

// Sessions with several folders (multi-root projects).

/// `api` (read-write), `web` (read-write) and `notes` (read-only) next to
/// a folder outside of them.
struct Multi {
  _dir: TempDir,
  base: PathBuf,
  sb: Sandbox,
}

fn multi_with(names: &[(&str, &str, bool)]) -> Multi {
  use crate::projects::{Folder, FolderAccess};
  let dir = tempfile::tempdir().unwrap();
  let base = crate::paths::canonical(dir.path()).unwrap();
  let mut folders = Vec::new();
  for (name, rel, writable) in names {
    let path = base.join(rel);
    fs::create_dir_all(&path).unwrap();
    folders.push(Folder {
      name: name.to_string(),
      path,
      access: if *writable {
        FolderAccess::Write
      } else {
        FolderAccess::Read
      },
    });
  }
  fs::create_dir_all(base.join("outside")).unwrap();
  fs::write(base.join("outside/secret.txt"), "outside\n").unwrap();
  let sb = Sandbox::new(&folders[0].path, Access::ReadWrite)
    .unwrap()
    .with_folders(&folders)
    .unwrap();
  Multi {
    _dir: dir,
    base,
    sb,
  }
}

fn multi() -> Multi {
  let m = multi_with(&[
    ("api", "api", true),
    ("web", "web", true),
    ("notes", "notes", false),
  ]);
  fs::create_dir_all(m.base.join("api/src")).unwrap();
  fs::write(m.base.join("api/src/main.rs"), "fn main() {}\n").unwrap();
  fs::write(m.base.join("web/index.html"), "<p>hi</p>\n").unwrap();
  fs::write(m.base.join("notes/todo.md"), "- ship\n").unwrap();
  m
}

#[test]
fn multi_root_paths_start_with_the_folder_name() {
  let m = multi();
  let sb = &m.sb;
  let top = run(sb, "list_files", json!({})).unwrap();
  assert_eq!(
    top,
    "api/\nweb/\nnotes/\n[Read-only folders (no changes possible): notes]"
  );
  assert_eq!(run(sb, "list_files", json!({"path": "."})).unwrap(), top);
  assert_eq!(read(sb, "api/src/main.rs").unwrap(), "fn main() {}\n");
  assert_eq!(read(sb, "./web/index.html").unwrap(), "<p>hi</p>\n");
  assert_eq!(
    run(sb, "list_files", json!({"path": "api"})).unwrap(),
    "api/src/"
  );
  // Without a folder name there is no such path.
  let e = read(sb, "src/main.rs").unwrap_err();
  assert!(e.contains("api, web, notes"), "{e}");
  let e = read(sb, ".").unwrap_err();
  assert!(e.contains("stands for the project's folders"), "{e}");
  // Absolute paths are shown under their folder's name.
  let abs = m.base.join("web/index.html");
  let p = plan(sb, "read_file", json!({"path": abs})).unwrap();
  assert_eq!(p.paths(), ["web/index.html"]);
  // Changes in a writable folder land there.
  let out = run(
    sb,
    "write_file",
    json!({"path": "api/src/lib.rs", "content": "x\n"}),
  )
  .unwrap();
  assert!(out.contains("`api/src/lib.rs`"), "{out}");
  assert_eq!(
    fs::read_to_string(m.base.join("api/src/lib.rs")).unwrap(),
    "x\n"
  );
  for path in [".", "", "api", "notes"] {
    let e =
      run(sb, "write_file", json!({"path": path, "content": "x"})).unwrap_err();
    let refused = ["not a file", "empty", "may only read"];
    assert!(refused.iter().any(|r| e.contains(r)), "{path}: {e}");
  }
}

#[test]
fn multi_root_read_only_folders_refuse_changes() {
  let m = multi();
  let sb = &m.sb;
  assert_eq!(read(sb, "notes/todo.md").unwrap(), "- ship\n");
  let e = run(
    sb,
    "write_file",
    json!({"path": "notes/new.md", "content": "x"}),
  )
  .unwrap_err();
  assert!(
    e.contains("the folder `notes`, which this session may"),
    "{e}"
  );
  let e = run(
    sb,
    "edit_file",
    json!({"path": "notes/todo.md", "old_text": "ship", "new_text": "x"}),
  )
  .unwrap_err();
  assert!(e.contains("may only read"), "{e}");
  // Not through `..` either.
  let e = run(
    sb,
    "write_file",
    json!({"path": "api/../notes/new.md", "content": "x"}),
  )
  .unwrap_err();
  assert!(e.contains("may only read"), "{e}");
  assert!(!m.base.join("notes/new.md").exists());
  assert_eq!(sb.locate("notes/x", false).unwrap().shown, "notes/x");
  assert!(sb.locate("notes/x", true).is_err());
}

#[test]
fn multi_root_dot_dot_stays_inside_the_folders() {
  let m = multi();
  let sb = &m.sb;
  // `..` moves between the folders by name ...
  assert_eq!(read(sb, "api/../web/index.html").unwrap(), "<p>hi</p>\n");
  let p = plan(
    sb,
    "read_file",
    json!({"path": "api/src/../../web/index.html"}),
  )
  .unwrap();
  assert_eq!(p.paths(), ["web/index.html"]);
  // ... but never above them, to the folders' real parent.
  for path in [
    "..",
    "../outside/secret.txt",
    "api/../../outside/secret.txt",
  ] {
    let e = read(sb, path).unwrap_err();
    assert!(
      e.contains("leads above the project's folders"),
      "{path}: {e}"
    );
  }
  let abs = m.base.join("outside/secret.txt");
  let e = read(sb, &abs.to_string_lossy()).unwrap_err();
  assert!(e.contains("outside the project folder"), "{e}");
}

#[cfg(unix)]
#[test]
fn multi_root_links_across_folders_take_the_target_folders_access() {
  let m = multi();
  symlink(&m.base.join("notes"), &m.base.join("api/notes-link"));
  symlink(&m.base.join("web"), &m.base.join("api/web-link"));
  symlink(&m.base.join("outside"), &m.base.join("api/out"));
  let sb = &m.sb;
  // Through a link into another folder: shown and decided as that folder.
  let p =
    plan(sb, "read_file", json!({"path": "api/notes-link/todo.md"})).unwrap();
  assert_eq!(p.paths(), ["notes/todo.md"]);
  let e = run(
    sb,
    "write_file",
    json!({"path": "api/notes-link/planted.md", "content": "x"}),
  )
  .unwrap_err();
  assert!(e.contains("may only read"), "{e}");
  assert!(!m.base.join("notes/planted.md").exists());
  let out = run(
    sb,
    "write_file",
    json!({"path": "api/web-link/new.html", "content": "x"}),
  )
  .unwrap();
  assert!(out.contains("`web/new.html`"), "{out}");
  let e = read(sb, "api/out/secret.txt").unwrap_err();
  assert!(e.contains("symbolic link"), "{e}");
}

#[test]
fn multi_root_folder_names_are_not_subpaths() {
  // A folder called `src` next to `api`, which has a `src` of its own.
  let m = multi_with(&[("api", "api", true), ("src", "other/src", true)]);
  fs::create_dir_all(m.base.join("api/src")).unwrap();
  fs::write(m.base.join("api/src/main.rs"), "api\n").unwrap();
  fs::write(m.base.join("other/src/main.rs"), "other\n").unwrap();
  assert_eq!(read(&m.sb, "api/src/main.rs").unwrap(), "api\n");
  assert_eq!(read(&m.sb, "src/main.rs").unwrap(), "other\n");
  let p = plan(&m.sb, "read_file", json!({"path": "src/main.rs"})).unwrap();
  assert_eq!(p.paths(), ["src/main.rs"]);
  // The folder's real parent is not reachable through its name.
  let e = read(&m.sb, "src/../../api/src/main.rs").unwrap_err();
  assert!(e.contains("above the project's folders"), "{e}");
}

#[test]
fn multi_root_search_spans_the_folders_with_their_own_ignore_files() {
  let m = multi();
  fs::write(m.base.join("api/.gitignore"), "*.log\n").unwrap();
  fs::write(m.base.join("api/debug.log"), "needle\n").unwrap();
  fs::write(m.base.join("api/src/lib.rs"), "// needle\n").unwrap();
  fs::write(m.base.join("web/debug.log"), "needle\n").unwrap();
  fs::write(m.base.join("notes/needle.md"), "a needle\n").unwrap();
  let out = run(&m.sb, "search", json!({"pattern": "needle"})).unwrap();
  let lines: Vec<&str> = out.lines().collect();
  assert_eq!(
    lines,
    [
      "api/src/lib.rs:1: // needle",
      "web/debug.log:1: needle",
      "notes/needle.md:1: a needle",
      "[3 matching lines in 3 files]",
    ],
    "{out}"
  );
  let out =
    run(&m.sb, "search", json!({"pattern": "needle", "path": "web"})).unwrap();
  assert!(out.starts_with("web/debug.log:1:"), "{out}");
  let out = run(
    &m.sb,
    "search",
    json!({"pattern": "needle", "glob": "*.md"}),
  )
  .unwrap();
  assert!(out.starts_with("notes/needle.md:1:"), "{out}");
  let all = run(&m.sb, "list_files", json!({"recursive": true})).unwrap();
  assert!(all.contains("api/src/lib.rs"), "{all}");
  assert!(!all.contains("api/debug.log"), "{all}");
  assert!(all.contains("web/debug.log"), "{all}");
  let rs = run(&m.sb, "list_files", json!({"glob": "api/**/*.rs"})).unwrap();
  assert_eq!(rs, "api/src/lib.rs\napi/src/main.rs");
}

#[test]
fn one_folder_keeps_paths_relative_to_it() {
  use crate::projects::{Folder, FolderAccess};
  let f = fixture(Access::ReadWrite);
  fs::write(f.root.join("a.txt"), "a\n").unwrap();
  let folders = [Folder {
    name: "root".into(),
    path: f.root.clone(),
    access: FolderAccess::Write,
  }];
  let sb = Sandbox::new(&f.root, Access::ReadWrite)
    .unwrap()
    .with_folders(&folders)
    .unwrap();
  assert!(!sb.multi());
  assert_eq!(read(&sb, "a.txt").unwrap(), "a\n");
  assert_eq!(run(&sb, "list_files", json!({})).unwrap(), "a.txt");
  // A project of one read-only folder.
  let ro = [Folder {
    access: FolderAccess::Read,
    ..folders[0].clone()
  }];
  let sb = Sandbox::new(&f.root, Access::ReadWrite)
    .unwrap()
    .with_folders(&ro)
    .unwrap();
  assert_eq!(read(&sb, "a.txt").unwrap(), "a\n");
  let e = run(&sb, "write_file", json!({"path": "b.txt", "content": "x"}))
    .unwrap_err();
  assert!(e.contains("may only read"), "{e}");
}
