//! Tests of the recorder on its own: what it keeps, how it rewinds, what
//! it refuses. The file tools' use of it is tested in tools/tests.rs.

use std::fs;
use std::path::{Path, PathBuf};

use super::*;

struct Fixture {
  _dir: tempfile::TempDir,
  root: PathBuf,
  rec: Recorder,
}

fn fixture(limit: u64) -> Fixture {
  let dir = tempfile::tempdir().unwrap();
  let base = crate::paths::canonical(dir.path()).unwrap();
  let root = base.join("project");
  fs::create_dir_all(&root).unwrap();
  let rec = Recorder::new(
    base.join("data/conversations"),
    Settings {
      enabled: true,
      limit,
    },
  );
  rec.set_conversation(Some("c1"));
  Fixture {
    _dir: dir,
    root,
    rec,
  }
}

fn all(_: &Path) -> Result<(), String> {
  Ok(())
}

impl Fixture {
  fn p(&self, rel: &str) -> PathBuf {
    self.root.join(rel)
  }

  /// One change as the sandbox makes it: before, the change, after.
  fn change(&self, rel: &str, f: impl FnOnce(&Path)) {
    let path = self.p(rel);
    self.rec.before(&[(path.clone(), rel.to_string())]).unwrap();
    f(&path);
    self.rec.after(&[path], &[]);
  }
}

#[cfg(unix)]
fn mode(path: &Path) -> u32 {
  use std::os::unix::fs::PermissionsExt;
  fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

#[test]
fn rewinding_a_turn_puts_content_back_and_removes_what_it_created() {
  let f = fixture(DEFAULT_LIMIT);
  fs::write(f.p("a.txt"), "one\n").unwrap();
  fs::write(f.p("gone.txt"), "keep me\n").unwrap();
  f.rec.begin_turn(0, "first question");
  f.change("a.txt", |p| fs::write(p, "two\n").unwrap());
  f.change("new.txt", |p| fs::write(p, "fresh\n").unwrap());
  f.change("gone.txt", |p| fs::remove_file(p).unwrap());
  assert_eq!(f.rec.end_turn(), ["a.txt", "new.txt", "gone.txt"]);
  // A second turn changes a.txt again.
  f.rec.begin_turn(2, "second");
  f.change("a.txt", |p| fs::write(p, "three\n").unwrap());
  f.rec.end_turn();

  // Rewinding the second turn only goes back to its start.
  let r = f.rec.rewind(2, OnConflict::Stop, &all);
  assert!(r.applied);
  assert_eq!(fs::read_to_string(f.p("a.txt")).unwrap(), "two\n");
  assert!(f.p("new.txt").exists());
  assert_eq!(f.rec.turns().len(), 1);

  // Then the first: everything as it was.
  let plan = f.rec.plan(0);
  let actions: Vec<_> = plan.steps.iter().map(|s| s.action()).collect();
  assert_eq!(
    actions,
    [Action::Restore, Action::Remove, Action::Recreate],
    "{plan:?}"
  );
  let r = f.rec.rewind(0, OnConflict::Stop, &all);
  assert!(r.applied, "{r:?}");
  assert_eq!(fs::read_to_string(f.p("a.txt")).unwrap(), "one\n");
  assert!(!f.p("new.txt").exists());
  assert_eq!(fs::read_to_string(f.p("gone.txt")).unwrap(), "keep me\n");
  assert!(f.rec.turns().is_empty());
  // Nothing is kept that no record needs.
  assert_eq!(f.rec.used(), 0);
}

#[cfg(unix)]
#[test]
fn permission_bits_come_back_with_the_content() {
  use std::os::unix::fs::PermissionsExt;
  let f = fixture(DEFAULT_LIMIT);
  let script = f.p("run.sh");
  fs::write(&script, "#!/bin/sh\necho hi\n").unwrap();
  fs::set_permissions(&script, fs::Permissions::from_mode(0o750)).unwrap();
  f.rec.begin_turn(0, "q");
  f.change("run.sh", |p| fs::remove_file(p).unwrap());
  f.rec.end_turn();
  let r = f.rec.rewind(0, OnConflict::Stop, &all);
  assert!(r.applied);
  assert_eq!(mode(&script), 0o750);
  assert_eq!(fs::read_to_string(&script).unwrap(), "#!/bin/sh\necho hi\n");
}

#[test]
fn created_folders_go_and_deleted_ones_come_back() {
  let f = fixture(DEFAULT_LIMIT);
  fs::create_dir(f.p("old")).unwrap();
  f.rec.begin_turn(0, "q");
  // A file in two new folders: the folders are recorded as missing.
  let paths = vec![
    (f.p("x"), "x".to_string()),
    (f.p("x/y"), "x/y".to_string()),
    (f.p("x/y/z.txt"), "x/y/z.txt".to_string()),
  ];
  f.rec.before(&paths).unwrap();
  fs::create_dir_all(f.p("x/y")).unwrap();
  fs::write(f.p("x/y/z.txt"), "z").unwrap();
  let abs: Vec<PathBuf> = paths.iter().map(|(p, _)| p.clone()).collect();
  f.rec.after(&abs, &[]);
  f.change("old", |p| fs::remove_dir(p).unwrap());
  f.rec.end_turn();
  let r = f.rec.rewind(0, OnConflict::Stop, &all);
  assert!(r.applied, "{r:?}");
  assert!(!f.p("x").exists());
  assert!(f.p("old").is_dir());
}

#[test]
fn a_file_changed_elsewhere_since_is_a_conflict() {
  let f = fixture(DEFAULT_LIMIT);
  fs::write(f.p("a.txt"), "one\n").unwrap();
  fs::write(f.p("b.txt"), "b1\n").unwrap();
  f.rec.begin_turn(0, "q");
  f.change("a.txt", |p| fs::write(p, "two\n").unwrap());
  f.change("b.txt", |p| fs::write(p, "b2\n").unwrap());
  f.rec.end_turn();
  // The user edits a.txt afterwards.
  fs::write(f.p("a.txt"), "the user's\n").unwrap();

  let plan = f.rec.plan(0);
  assert_eq!(plan.conflicts(), 1);
  assert_eq!(
    plan.steps[0].conflict.as_deref(),
    Some("changed by something else since")
  );
  // Stop: nothing at all changes.
  let r = f.rec.rewind(0, OnConflict::Stop, &all);
  assert!(!r.applied);
  assert_eq!(fs::read_to_string(f.p("a.txt")).unwrap(), "the user's\n");
  assert_eq!(fs::read_to_string(f.p("b.txt")).unwrap(), "b2\n");
  // Skip: the others go back, the changed one stays.
  let r = f.rec.rewind(0, OnConflict::Skip, &all);
  assert!(r.applied);
  assert_eq!(fs::read_to_string(f.p("a.txt")).unwrap(), "the user's\n");
  assert_eq!(fs::read_to_string(f.p("b.txt")).unwrap(), "b1\n");
  assert!(f.rec.turns().is_empty(), "{:?}", f.rec.turns());
}

#[test]
fn overwrite_puts_back_a_file_changed_elsewhere_too() {
  let f = fixture(DEFAULT_LIMIT);
  fs::write(f.p("a.txt"), "one\n").unwrap();
  f.rec.begin_turn(0, "q");
  f.change("a.txt", |p| fs::write(p, "two\n").unwrap());
  f.rec.end_turn();
  fs::remove_file(f.p("a.txt")).unwrap();
  let plan = f.rec.plan(0);
  assert_eq!(
    plan.steps[0].conflict.as_deref(),
    Some("deleted by something else since")
  );
  let r = f.rec.rewind(0, OnConflict::Overwrite, &all);
  assert!(r.applied);
  assert_eq!(fs::read_to_string(f.p("a.txt")).unwrap(), "one\n");
}

#[test]
fn a_change_between_two_turns_is_a_conflict_too() {
  let f = fixture(DEFAULT_LIMIT);
  fs::write(f.p("a.txt"), "one\n").unwrap();
  f.rec.begin_turn(0, "q1");
  f.change("a.txt", |p| fs::write(p, "two\n").unwrap());
  f.rec.end_turn();
  // Something else, then chook again.
  fs::write(f.p("a.txt"), "theirs\n").unwrap();
  f.rec.begin_turn(2, "q2");
  f.change("a.txt", |p| fs::write(p, "three\n").unwrap());
  f.rec.end_turn();
  let plan = f.rec.plan(0);
  assert_eq!(
    plan.steps[0].conflict.as_deref(),
    Some("changed by something else between two turns")
  );
  // Within one turn as well.
  fs::write(f.p("b.txt"), "1").unwrap();
  f.rec.begin_turn(4, "q3");
  f.change("b.txt", |p| fs::write(p, "2").unwrap());
  fs::write(f.p("b.txt"), "a command wrote this").unwrap();
  f.change("b.txt", |p| fs::write(p, "3").unwrap());
  f.rec.end_turn();
  let plan = f.rec.plan(4);
  assert_eq!(
    plan.steps[0].conflict.as_deref(),
    Some("changed by something else while chook worked")
  );
}

#[test]
fn the_limit_is_kept_and_said() {
  // Room for about one small file.
  let f = fixture(64);
  fs::write(f.p("small.txt"), "x").unwrap();
  let big: String =
    (0..4000).map(|i| format!("line {i} {}\n", i * 7)).collect();
  fs::write(f.p("big.txt"), &big).unwrap();
  f.rec.begin_turn(0, "q");
  f.change("small.txt", |p| fs::write(p, "y").unwrap());
  let e = f
    .rec
    .before(&[(f.p("big.txt"), "big.txt".to_string())])
    .unwrap_err();
  assert!(e.notice.contains("cannot be undone"), "{}", e.notice);
  assert!(e.notice.contains("big.txt"), "{}", e.notice);
  assert!(e.notice.contains("reached their limit"), "{}", e.notice);
  fs::write(f.p("big.txt"), "short now").unwrap();
  f.rec.after(&[f.p("big.txt")], &[]);
  // Said once per turn.
  assert!(
    f.rec
      .before(&[(f.p("big.txt"), "big.txt".to_string())])
      .is_ok()
  );
  f.rec.end_turn();
  assert!(f.rec.used() <= 64);
  let plan = f.rec.plan(0);
  assert_eq!(plan.unrecorded, ["big.txt"]);
  let r = f.rec.rewind(0, OnConflict::Stop, &all);
  assert!(r.applied);
  assert_eq!(fs::read_to_string(f.p("small.txt")).unwrap(), "x");
  // The one not kept stays as it is.
  assert_eq!(fs::read_to_string(f.p("big.txt")).unwrap(), "short now");
}

#[test]
fn the_same_content_is_kept_once_and_compressed() {
  let f = fixture(DEFAULT_LIMIT);
  let text: String = "the same line over and over\n".repeat(2000);
  fs::write(f.p("a.txt"), &text).unwrap();
  fs::write(f.p("b.txt"), &text).unwrap();
  f.rec.begin_turn(0, "q");
  f.change("a.txt", |p| fs::write(p, "a").unwrap());
  f.change("b.txt", |p| fs::write(p, "b").unwrap());
  f.rec.end_turn();
  let dir = Recorder::dir_for(&f.rec.base, "c1");
  assert_eq!(fs::read_dir(dir.join("blobs")).unwrap().count(), 1);
  assert!(f.rec.used() < text.len() as u64 / 10, "{}", f.rec.used());
}

#[test]
fn records_belong_to_their_conversation_and_survive_a_restart() {
  let f = fixture(DEFAULT_LIMIT);
  fs::write(f.p("a.txt"), "one").unwrap();
  f.rec.begin_turn(0, "q");
  f.change("a.txt", |p| fs::write(p, "two").unwrap());
  f.rec.end_turn();
  // Another conversation sees nothing of it.
  f.rec.set_conversation(Some("c2"));
  assert!(f.rec.turns().is_empty());
  // A new recorder (chook started again) reads it back.
  let again = Recorder::new(f.rec.base.clone(), Settings::default());
  again.set_conversation(Some("c1"));
  assert_eq!(again.turns().len(), 1);
  assert!(again.rewind(0, OnConflict::Stop, &all).applied);
  assert_eq!(fs::read_to_string(f.p("a.txt")).unwrap(), "one");
}

#[test]
fn forgetting_drops_the_turns_and_their_blobs() {
  let f = fixture(DEFAULT_LIMIT);
  fs::write(f.p("a.txt"), "one").unwrap();
  f.rec.begin_turn(0, "q");
  f.change("a.txt", |p| fs::write(p, "two").unwrap());
  f.rec.end_turn();
  assert!(f.rec.used() > 0);
  f.rec.forget_from(0);
  assert!(f.rec.turns().is_empty());
  assert_eq!(f.rec.used(), 0);
  assert_eq!(fs::read_to_string(f.p("a.txt")).unwrap(), "two");
}

#[test]
fn a_path_out_of_reach_now_is_not_touched() {
  let f = fixture(DEFAULT_LIMIT);
  fs::write(f.p("a.txt"), "one").unwrap();
  f.rec.begin_turn(0, "q");
  f.change("a.txt", |p| fs::write(p, "two").unwrap());
  f.rec.end_turn();
  let r = f
    .rec
    .rewind(0, OnConflict::Stop, &|_| Err("not in this session".into()));
  assert_eq!(r.steps[0].1, Outcome::Failed("not in this session".into()));
  assert_eq!(fs::read_to_string(f.p("a.txt")).unwrap(), "two");
  // Still listed, to try again.
  assert_eq!(f.rec.turns().len(), 1);
}

#[test]
fn merges_are_listed_with_how_to_revert_them() {
  let f = fixture(DEFAULT_LIMIT);
  f.rec.begin_turn(0, "q");
  f.rec.note_merge(MergeRecord {
    helper: "fix-x".into(),
    repo: None,
    dir: PathBuf::from("/srv/my project"),
    commit: "abc123".into(),
  });
  f.rec.end_turn();
  let plan = f.rec.plan(0);
  assert_eq!(
    plan.merges[0].revert_command(),
    "git -C \"/srv/my project\" revert -m 1 abc123"
  );
  // A merge after the turn (/merge) belongs to the last turn.
  f.rec.note_merge(MergeRecord {
    helper: "fix-y".into(),
    repo: None,
    dir: PathBuf::from("/srv/p"),
    commit: "def".into(),
  });
  assert_eq!(f.rec.turns()[0].merges.len(), 2);
}

#[test]
fn nothing_is_recorded_when_switched_off_or_unsaved() {
  let f = fixture(DEFAULT_LIMIT);
  let off = Recorder::new(
    f.rec.base.clone(),
    Settings {
      enabled: false,
      limit: DEFAULT_LIMIT,
    },
  );
  off.set_conversation(Some("c1"));
  off.begin_turn(0, "q");
  assert!(off.before(&[(f.p("a"), "a".into())]).is_ok());
  off.end_turn();
  assert!(off.turns().is_empty());
  let unsaved = Recorder::new(f.rec.base.clone(), Settings::default());
  unsaved.begin_turn(0, "q");
  let e = unsaved.before(&[(f.p("a"), "a".into())]).unwrap_err();
  assert!(e.notice.contains("not saved"), "{}", e.notice);
}
