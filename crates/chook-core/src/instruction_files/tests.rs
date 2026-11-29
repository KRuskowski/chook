use super::*;
use crate::memory::instructions::EXTRA_FILE;

/// A user folder, a project with a folder below it, and an editor for a
/// session started in that folder.
struct Fixture {
  _tmp: tempfile::TempDir,
  base: PathBuf,
  user: PathBuf,
  root: PathBuf,
  cwd: PathBuf,
  sources: Sources,
}

fn fixture() -> Fixture {
  let tmp = tempfile::tempdir().unwrap();
  let base = crate::paths::canonical(tmp.path()).unwrap();
  let user = base.join("cfg");
  let root = base.join("repo");
  let cwd = root.join("src");
  std::fs::create_dir_all(&cwd).unwrap();
  Fixture {
    _tmp: tmp,
    base,
    user,
    root,
    cwd,
    sources: Sources::default(),
  }
}

impl Fixture {
  fn editor(&self, global: GlobalAccess) -> Editor {
    self.editor_with(global, None)
  }

  fn editor_with(&self, global: GlobalAccess, project: Option<&str>) -> Editor {
    let live =
      Live::load(true, Some(&self.user), &self.sources, &self.root, &self.cwd);
    Editor::new(
      live,
      EditorSetup {
        root: self.root.clone(),
        cwd: self.cwd.clone(),
        user_dir: Some(self.user.clone()),
        sources: self.sources.clone(),
        global,
        project: project.map(str::to_string),
        off: None,
        audit: Some(AuditLog::in_dir(&self.base.join("data"))),
      },
    )
  }

  fn audit_lines(&self) -> Vec<serde_json::Value> {
    std::fs::read_to_string(self.base.join("data/audit.log"))
      .unwrap_or_default()
      .lines()
      .map(|l| serde_json::from_str(l).unwrap())
      .collect()
  }
}

#[test]
fn revisions_tell_contents_apart() {
  assert_eq!(revision(b""), "0-cbf29ce484222325");
  assert_ne!(revision(b"a"), revision(b"b"));
  assert_ne!(revision(b"ab"), revision(b"ba"));
  let temp = tempfile::tempdir().unwrap();
  let missing = read_state(&temp.path().join("CHOOK.md"));
  assert!(!missing.exists);
  assert_eq!(missing.revision, revision(b""));
  assert_eq!(missing.text.as_deref(), Some(""));
}

#[test]
fn only_plain_utf8_files_of_at_most_the_limit_are_read() {
  let temp = tempfile::tempdir().unwrap();
  let dir = temp.path();
  std::fs::write(dir.join("ok.md"), "Answer in German.\n").unwrap();
  let ok = read_state(&dir.join("ok.md"));
  assert_eq!(ok.text.as_deref(), Some("Answer in German.\n"));
  assert_eq!(ok.size, 18);
  assert_eq!(ok.revision, revision(b"Answer in German.\n"));
  assert!(ok.problem.is_none());

  std::fs::write(dir.join("long.md"), "x".repeat(MAX_FILE + 1)).unwrap();
  let long = read_state(&dir.join("long.md"));
  assert!(long.text.is_none());
  assert!(
    long.problem.unwrap().contains("too long"),
    "{:?}",
    long.text
  );
  assert!(!long.revision.is_empty());

  std::fs::write(dir.join("bin.md"), [0xff, 0xfe, 0x00]).unwrap();
  let bin = read_state(&dir.join("bin.md"));
  assert!(bin.text.is_none());
  assert_eq!(bin.problem.as_deref(), Some("it is not UTF-8 text"));

  let folder = read_state(dir);
  assert!(folder.text.is_none() && folder.problem.is_some());
}

#[cfg(unix)]
#[test]
fn symbolic_links_are_neither_read_nor_written() {
  let temp = tempfile::tempdir().unwrap();
  let dir = temp.path();
  std::fs::write(dir.join("secret"), "the key").unwrap();
  std::os::unix::fs::symlink(dir.join("secret"), dir.join("CHOOK.md")).unwrap();
  let state = read_state(&dir.join("CHOOK.md"));
  assert!(state.text.is_none());
  assert!(state.problem.unwrap().contains("symbolic link"));
  let rev = revision(b"the key");
  let e = write_checked(&dir.join("CHOOK.md"), "new", &rev, true).unwrap_err();
  assert!(format!("{e:#}").contains("symbolic link"), "{e:#}");
  assert_eq!(
    std::fs::read_to_string(dir.join("secret")).unwrap(),
    "the key"
  );
}

#[test]
fn writes_go_over_the_revision_they_were_based_on() {
  let temp = tempfile::tempdir().unwrap();
  let path = temp.path().join("cfg/CHOOK.md");
  // A new file, in a folder that is not there yet.
  let Written::Saved(first) =
    write_checked(&path, "one\n", &revision(b""), true).unwrap()
  else {
    panic!("not saved");
  };
  assert_eq!(std::fs::read_to_string(&path).unwrap(), "one\n");
  assert_eq!(first.revision, revision(b"one\n"));
  // Changed elsewhere meanwhile: nothing is written.
  std::fs::write(&path, "changed elsewhere\n").unwrap();
  let Written::Conflict(now) =
    write_checked(&path, "two\n", &first.revision, true).unwrap()
  else {
    panic!("no conflict");
  };
  assert_eq!(now.text.as_deref(), Some("changed elsewhere\n"));
  assert_eq!(
    std::fs::read_to_string(&path).unwrap(),
    "changed elsewhere\n"
  );
  // Overwriting it knowingly: with the revision of the conflict.
  let saved = write_checked(&path, "two\n", &now.revision, true).unwrap();
  assert!(matches!(saved, Written::Saved(_)));
  assert_eq!(std::fs::read_to_string(&path).unwrap(), "two\n");
  // No file next to it is left behind.
  let names: Vec<_> = std::fs::read_dir(path.parent().unwrap())
    .unwrap()
    .map(|e| e.unwrap().file_name())
    .collect();
  assert_eq!(names, ["CHOOK.md"]);
}

#[test]
fn texts_over_the_limit_or_with_nul_are_refused() {
  let temp = tempfile::tempdir().unwrap();
  let path = temp.path().join("CHOOK.md");
  let empty = revision(b"");
  assert!(write_checked(&path, &"x".repeat(MAX_FILE), &empty, false).is_ok());
  let rev = read_state(&path).revision;
  let e = write_checked(&path, &"x".repeat(MAX_FILE + 1), &rev, false);
  assert!(format!("{:#}", e.unwrap_err()).contains("too long"));
  let e = write_checked(&path, "a\0b", &rev, false).unwrap_err();
  assert!(format!("{e:#}").contains("NUL"));
}

#[cfg(unix)]
#[test]
fn a_rewritten_file_keeps_its_permissions() {
  use std::os::unix::fs::PermissionsExt;
  let temp = tempfile::tempdir().unwrap();
  let path = temp.path().join("CHOOK.md");
  std::fs::write(&path, "a").unwrap();
  std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
    .unwrap();
  write_checked(&path, "b", &revision(b"a"), true).unwrap();
  let mode = std::fs::metadata(&path).unwrap().permissions().mode();
  assert_eq!(mode & 0o777, 0o600);
}

#[test]
fn a_write_reaches_the_system_prompt_at_the_next_turn() {
  let f = fixture();
  std::fs::create_dir_all(&f.user).unwrap();
  std::fs::write(f.user.join(FILE_NAME), "Answer in German.").unwrap();
  // An untouched template says nothing.
  std::fs::write(
    f.root.join(FILE_NAME),
    template(p::InstructionScope::Project),
  )
  .unwrap();
  let live = Live::load(true, Some(&f.user), &f.sources, &f.root, &f.cwd);
  assert!(live.prompt().contains("Answer in German."));
  assert!(!live.prompt().contains("Standing instructions"));
  assert!(!live.loaded(&f.root.join(FILE_NAME)));
  live.update(&f.root.join(FILE_NAME), "Use tabs.");
  // Not in this turn ...
  assert!(!live.prompt().contains("Use tabs."));
  assert!(live.loaded(&f.root.join(FILE_NAME)));
  // ... but in the next.
  assert!(live.begin_turn());
  assert!(live.prompt().contains("Use tabs."));
  assert!(live.prompt().contains("from the repository (CHOOK.md)"));
  assert_eq!(live.shown().last().map(String::as_str), Some("CHOOK.md"));
  assert!(!live.begin_turn());
  // Off: nothing is loaded, and writes change nothing.
  let off = Live::load(false, Some(&f.user), &f.sources, &f.root, &f.cwd);
  off.update(&f.root.join(FILE_NAME), "Use tabs.");
  assert!(!off.begin_turn() && off.prompt().is_empty());
}

#[test]
fn the_list_names_every_file_that_applies() {
  let f = fixture();
  std::fs::create_dir_all(f.root.join(".chook")).unwrap();
  std::fs::write(f.root.join(EXTRA_FILE), "more").unwrap();
  std::fs::write(f.cwd.join(FILE_NAME), "src rules").unwrap();
  let editor = f.editor(GlobalAccess::Direct);
  let list = editor.list();
  let rows: Vec<_> = list
    .files
    .iter()
    .map(|i| (i.id.as_str(), i.scope, i.author, i.exists, i.loaded))
    .collect();
  use p::InstructionAuthor::{Repository, User};
  use p::InstructionScope::{Folder, Global, Project};
  assert_eq!(
    rows,
    [
      (GLOBAL, Global, User, false, false),
      ("CHOOK.md", Project, Repository, false, false),
      (".chook/instructions.md", Project, Repository, true, true),
      ("src/CHOOK.md", Folder, Repository, true, true),
    ]
  );
  assert!(list.files.iter().all(|i| i.editable));
  assert!(list.enabled);
  assert_eq!(list.limit, MAX_FILE as u64);
  assert_eq!(list.files[3].path, "src/CHOOK.md");
  assert_eq!(list.files[2].size, 4);
}

#[test]
fn project_files_are_written_by_the_engine_and_audited() {
  let f = fixture();
  let editor = f.editor(GlobalAccess::Unavailable("locked".into()));
  let read = editor.read("CHOOK.md").unwrap();
  assert_eq!(read.text, "");
  assert!(!read.file.exists);
  let done = editor
    .write("CHOOK.md", "Use tabs.\n", &read.revision)
    .unwrap();
  assert!(done.saved);
  assert!(done.file.exists && done.file.loaded);
  assert!(done.note.unwrap().contains("from your next message"));
  assert_eq!(
    std::fs::read_to_string(f.root.join(FILE_NAME)).unwrap(),
    "Use tabs.\n"
  );
  // Someone else changes it: a conflict, with the text as it is now.
  std::fs::write(f.root.join(FILE_NAME), "Use spaces.\n").unwrap();
  let clash = editor
    .write("CHOOK.md", "Use tabs!\n", &done.revision)
    .unwrap();
  assert!(!clash.saved);
  assert_eq!(clash.current.as_deref(), Some("Use spaces.\n"));
  assert_eq!(
    std::fs::read_to_string(f.root.join(FILE_NAME)).unwrap(),
    "Use spaces.\n"
  );
  // Overwriting it on purpose.
  let again = editor
    .write("CHOOK.md", "Use tabs!\n", &clash.revision)
    .unwrap();
  assert!(again.saved);
  // `.chook/instructions.md` gets its folder.
  editor
    .write(".chook/instructions.md", "more", &revision(b""))
    .unwrap();
  assert!(f.root.join(EXTRA_FILE).is_file());
  let audit = f.audit_lines();
  assert_eq!(audit.len(), 3, "{audit:?}");
  assert_eq!(audit[0]["tool"], "edit_instructions");
  assert_eq!(audit[0]["paths"][0], "CHOOK.md");
  assert_eq!(audit[0]["bytes"], 10);
  assert_eq!(audit[0]["source"], "user (instruction editor)");
  assert_eq!(audit[2]["paths"][0], ".chook/instructions.md");
}

#[test]
fn only_the_listed_files_can_be_named() {
  let f = fixture();
  std::fs::write(f.base.join("outside.md"), "x").unwrap();
  let editor = f.editor(GlobalAccess::Direct);
  let rev = revision(b"");
  for id in [
    "../outside.md",
    "/etc/passwd",
    "src/../CHOOK.md",
    "README.md",
    "src/lib/CHOOK.md",
    "",
  ] {
    assert!(editor.read(id).is_err(), "{id}");
    assert!(editor.write(id, "x", &rev).is_err(), "{id}");
  }
  assert_eq!(
    std::fs::read_to_string(f.base.join("outside.md")).unwrap(),
    "x"
  );
  assert!(f.audit_lines().is_empty());
}

#[cfg(unix)]
#[test]
fn a_project_file_that_leads_out_of_the_project_is_refused() {
  let f = fixture();
  std::fs::write(f.base.join("outside.md"), "x").unwrap();
  std::os::unix::fs::symlink(f.base.join("outside.md"), f.root.join(FILE_NAME))
    .unwrap();
  let editor = f.editor(GlobalAccess::Direct);
  let row = editor.list().files[1].clone();
  assert!(!row.editable);
  assert!(row.not_editable.unwrap().contains("out of the project"));
  assert!(editor.read("CHOOK.md").is_err());
  let e = editor.write("CHOOK.md", "y", &revision(b"x")).unwrap_err();
  assert!(format!("{e:#}").contains("out of the project"), "{e:#}");
  assert_eq!(
    std::fs::read_to_string(f.base.join("outside.md")).unwrap(),
    "x"
  );
  // A link inside the project is followed: the file it leads to is
  // written, and the link stays.
  std::fs::remove_file(f.root.join(FILE_NAME)).unwrap();
  std::fs::write(f.root.join("AGENTS.md"), "a").unwrap();
  std::os::unix::fs::symlink("AGENTS.md", f.root.join(FILE_NAME)).unwrap();
  let read = editor.read("CHOOK.md").unwrap();
  assert_eq!(read.text, "a");
  assert!(editor.write("CHOOK.md", "b", &read.revision).unwrap().saved);
  assert_eq!(
    std::fs::read_to_string(f.root.join("AGENTS.md")).unwrap(),
    "b"
  );
  assert!(
    std::fs::symlink_metadata(f.root.join(FILE_NAME))
      .unwrap()
      .file_type()
      .is_symlink()
  );
}

#[test]
fn the_users_file_without_the_lock_and_without_a_way_to_it() {
  let f = fixture();
  let editor = f.editor(GlobalAccess::Direct);
  let read = editor.read(GLOBAL).unwrap();
  assert_eq!(
    read.file.path,
    crate::config::tilde(&f.user.join(FILE_NAME))
  );
  let done = editor
    .write(GLOBAL, "Answer in German.\n", &read.revision)
    .unwrap();
  assert!(done.saved);
  assert_eq!(
    std::fs::read_to_string(f.user.join(FILE_NAME)).unwrap(),
    "Answer in German.\n"
  );
  assert!(editor.live.begin_turn());
  assert!(
    editor
      .live
      .prompt()
      .starts_with("# Instructions from the user")
  );

  let none = f.editor(GlobalAccess::Unavailable(
    "the supervisor is not running".into(),
  ));
  let row = none.list().files[0].clone();
  assert_eq!(row.id, GLOBAL);
  assert!(!row.editable);
  assert_eq!(
    row.not_editable.as_deref(),
    Some("the supervisor is not running")
  );
  assert!(none.read(GLOBAL).is_err());
  assert!(none.write(GLOBAL, "x", &done.revision).is_err());
}

#[test]
fn a_session_that_may_not_write_the_project_says_why() {
  let f = fixture();
  let editor = f.editor_with(GlobalAccess::Direct, Some("read-only session"));
  let row = editor.list().files[1].clone();
  assert!(!row.editable);
  assert_eq!(row.not_editable.as_deref(), Some("read-only session"));
  let e = editor.write("CHOOK.md", "x", &revision(b"")).unwrap_err();
  assert!(format!("{e:#}").contains("read-only session"));
  assert!(!f.root.join(FILE_NAME).exists());
}

#[test]
fn files_of_other_tools_are_listed_with_their_tool_and_why_unused() {
  let f = fixture();
  std::fs::write(f.root.join("AGENTS.md"), "Run make test.\n").unwrap();
  std::fs::write(f.root.join("CLAUDE.md"), "@AGENTS.md\n").unwrap();
  std::fs::write(f.cwd.join("GEMINI.md"), "Gemini rules.").unwrap();
  let claude = f.base.join("home/.claude/CLAUDE.md");
  std::fs::create_dir_all(claude.parent().unwrap()).unwrap();
  std::fs::write(&claude, "Answer in German.").unwrap();
  let mut f = f;
  f.sources.user_files = vec![claude.clone()];
  let editor = f.editor(GlobalAccess::Direct);
  let list = editor.list();
  let rows: Vec<_> = list
    .files
    .iter()
    .map(|i| (i.id.clone(), i.scope, i.author, i.tool, i.loaded))
    .collect();
  use p::InstructionAuthor::{Repository, User};
  use p::InstructionScope::{Folder, Global, Project};
  use p::InstructionTool::{Agents, Chook, ClaudeCode, Gemini};
  let claude_id = crate::config::tilde(&claude);
  assert_eq!(
    rows,
    [
      (GLOBAL.to_string(), Global, User, Chook, false),
      ("CHOOK.md".to_string(), Project, Repository, Chook, false),
      (claude_id.clone(), Global, User, ClaudeCode, true),
      ("AGENTS.md".to_string(), Project, Repository, Agents, true),
      (
        "CLAUDE.md".to_string(),
        Project,
        Repository,
        ClaudeCode,
        false
      ),
      (
        "src/GEMINI.md".to_string(),
        Folder,
        Repository,
        Gemini,
        true
      ),
    ]
  );
  assert_eq!(
    list.files[4].not_loaded.as_deref(),
    Some("it only imports files that are in use anyway")
  );
  assert!(list.files[3].not_loaded.is_none());
  // The project's files of other tools are project files: editable.
  assert!(list.files[3].editable && list.files[4].editable);
  // The user's file for another tool is read, not edited here.
  let theirs = &list.files[2];
  assert!(theirs.exists && !theirs.editable);
  assert_eq!(theirs.size, 17);
  assert!(
    theirs
      .not_editable
      .as_deref()
      .unwrap()
      .contains("another tool")
  );
  assert!(editor.read(&claude_id).is_err());
  let e = editor.write(&claude_id, "x", &revision(b"")).unwrap_err();
  assert!(format!("{e:#}").contains("another tool"), "{e:#}");
  assert!(!f.user.join(FILE_NAME).exists());
  assert_eq!(
    std::fs::read_to_string(&claude).unwrap(),
    "Answer in German."
  );
  assert!(editor.live.prompt().contains("written for Claude Code"));
  assert_eq!(
    editor.live.shown(),
    [claude_id.as_str(), "AGENTS.md", "src/GEMINI.md"]
  );

  // AGENTS.md, written through the editor: in the next turn.
  let read = editor.read("AGENTS.md").unwrap();
  let done = editor
    .write("AGENTS.md", "Run make check.\n", &read.revision)
    .unwrap();
  assert!(done.saved && done.file.loaded);
  assert_eq!(done.file.tool, Agents);
  assert!(editor.live.begin_turn());
  assert!(editor.live.prompt().contains("Run make check."));
  assert!(!editor.live.prompt().contains("Run make test."));
}

#[cfg(unix)]
#[test]
fn a_write_through_a_link_reaches_the_file_it_leads_to_once() {
  let f = fixture();
  std::fs::write(f.root.join("AGENTS.md"), "Run make test.\n").unwrap();
  std::os::unix::fs::symlink("AGENTS.md", f.root.join("CLAUDE.md")).unwrap();
  let editor = f.editor(GlobalAccess::Direct);
  let list = editor.list();
  let claude = list.files.iter().find(|i| i.id == "CLAUDE.md").unwrap();
  assert!(!claude.loaded && claude.editable);
  assert_eq!(
    claude.not_loaded.as_deref(),
    Some("it holds the same as AGENTS.md, which is in use")
  );
  let read = editor.read("CLAUDE.md").unwrap();
  assert!(
    editor
      .write("CLAUDE.md", "Run make check.\n", &read.revision)
      .unwrap()
      .saved
  );
  assert!(editor.live.begin_turn());
  let prompt = editor.live.prompt();
  assert!(prompt.contains("Run make check."), "{prompt}");
  assert!(!prompt.contains("Run make test."), "{prompt}");
  assert_eq!(prompt.matches("Run make check.").count(), 1);
}

#[test]
fn each_folder_of_a_project_brings_its_own_instructions() {
  use crate::projects::{Folder, FolderAccess};
  let f = fixture();
  let notes = f.base.join("notes");
  std::fs::create_dir_all(&notes).unwrap();
  std::fs::create_dir_all(&f.user).unwrap();
  std::fs::write(f.user.join(FILE_NAME), "Be brief.\n").unwrap();
  std::fs::write(f.root.join(FILE_NAME), "Run the tests.\n").unwrap();
  std::fs::write(f.cwd.join(FILE_NAME), "Mind the parser.\n").unwrap();
  std::fs::write(notes.join(FILE_NAME), "Notes are in German.\n").unwrap();
  let folders = [
    Folder {
      name: "api".into(),
      path: f.root.clone(),
      access: FolderAccess::Write,
    },
    Folder {
      name: "notes".into(),
      path: notes.clone(),
      access: FolderAccess::Read,
    },
  ];
  let live = Live::load_folders(
    true,
    Some(&f.user),
    &Sources::default(),
    &folders,
    &f.cwd,
  );
  let user_shown = crate::config::tilde(&f.user.join(FILE_NAME));
  assert_eq!(
    live.shown(),
    [
      user_shown.as_str(),
      "api/CHOOK.md",
      "api/src/CHOOK.md",
      "notes/CHOOK.md"
    ]
  );
  let prompt = live.prompt();
  for want in [
    "# Instructions from the repository (api/CHOOK.md)",
    "# Instructions from the repository (api/src/CHOOK.md)",
    "# Instructions from the repository (notes/CHOOK.md)\nWritten by",
    "Notes are in German.",
  ] {
    assert!(prompt.contains(want), "{want}: {prompt}");
  }
  // The editor names them the same way; a read-only folder's file is
  // not written.
  let editor = Editor::new(
    live,
    EditorSetup {
      root: f.root.clone(),
      cwd: f.cwd.clone(),
      user_dir: Some(f.user.clone()),
      sources: Sources::default(),
      global: GlobalAccess::Direct,
      project: None,
      off: None,
      audit: None,
    },
  );
  let list = editor.list();
  let ids: Vec<&str> = list.files.iter().map(|i| i.id.as_str()).collect();
  assert_eq!(
    ids,
    [GLOBAL, "api/CHOOK.md", "api/src/CHOOK.md", "notes/CHOOK.md"]
  );
  let notes_info = &list.files[3];
  assert_eq!(notes_info.scope, p::InstructionScope::Project);
  assert!(!notes_info.editable);
  assert!(
    notes_info
      .not_editable
      .as_deref()
      .unwrap()
      .contains("may only be read")
  );
  let text = editor.read("api/CHOOK.md").unwrap();
  let saved = editor
    .write("api/CHOOK.md", "Run all tests.\n", &text.revision)
    .unwrap();
  assert!(saved.saved);
  assert_eq!(
    std::fs::read_to_string(f.root.join(FILE_NAME)).unwrap(),
    "Run all tests.\n"
  );
  assert!(editor.write("notes/CHOOK.md", "x", &revision(b"")).is_err());
  // The files of other tools count per folder too, under its name.
  std::fs::write(notes.join("AGENTS.md"), "Agents: be careful.\n").unwrap();
  let live = Live::load_folders(
    true,
    Some(&f.user),
    &Sources::default(),
    &folders,
    &f.cwd,
  );
  assert!(live.shown().contains(&"notes/AGENTS.md".to_string()));
  assert!(
    live.prompt().contains("notes/AGENTS.md"),
    "{}",
    live.prompt()
  );
}

#[test]
fn one_folder_of_a_project_reads_as_before() {
  use crate::projects::{Folder, FolderAccess};
  let f = fixture();
  std::fs::write(f.root.join(FILE_NAME), "Run the tests.\n").unwrap();
  let folders = [Folder {
    name: "api".into(),
    path: f.root.clone(),
    access: FolderAccess::Write,
  }];
  let one =
    Live::load_folders(true, None, &Sources::default(), &folders, &f.cwd);
  let plain = Live::load(true, None, &Sources::default(), &f.root, &f.cwd);
  assert_eq!(one.shown(), ["CHOOK.md"]);
  assert_eq!(one.prompt(), plain.prompt());
}
