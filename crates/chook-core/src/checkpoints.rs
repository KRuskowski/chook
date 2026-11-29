//! Checkpoints: what the files were before chook changed them, so that
//! the changes of a turn can be undone (`/undo`, `/rewind`, the protocol's
//! `session/rewind`).
//!
//! Before the file tools change anything (see [`crate::sandbox`]), the
//! sandbox hands the paths about to change to the [`Recorder`]. The first
//! time a path comes up in a turn, the recorder notes its state: missing,
//! a folder, or a file with its content and permission bits. The content
//! goes into a blob named after its SHA-256 and compressed, so the same
//! content is kept once however often it comes up. After the change it
//! notes the new state too (a hash only), which is how it tells later
//! whether something else changed the file since.
//!
//! Everything lies next to the conversation, independent of git:
//!
//! ```text
//! <data dir>/conversations/<id>.checkpoints/index.json
//! <data dir>/conversations/<id>.checkpoints/blobs/<sha-256>
//! ```
//!
//! A turn is the question at that index of the conversation's messages
//! and everything up to the next question. Rewinding to before a turn
//! puts every path that turn and the ones after it changed back as it was
//! before the first of them changed it: content and permission bits
//! again, a deleted file back, a created file or (empty) folder removed,
//! a moved file back where it was. A path whose state is not the one
//! chook left (something else changed it since, or between two of chook's
//! changes) is a conflict: it is not touched unless the caller says so.
//!
//! The index and the blobs are written through [`crate::scratch`]'s
//! atomic writes, readable only by the user.
//!
//! The blobs of a conversation take at most [`Settings::limit`] bytes;
//! beyond that the change is still made, but noted as one that cannot be
//! undone, with a notice. Changes made by other programs, and the merges
//! of helpers (which are git commits), are not recorded as content; a
//! merge is noted with its commit so `/rewind` can say how to revert it.

use std::collections::HashMap;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// How many bytes of blobs one conversation keeps by default.
pub const DEFAULT_LIMIT: u64 = 256 * 1024 * 1024;
/// The largest single file whose content is kept.
pub const FILE_LIMIT: u64 = 64 * 1024 * 1024;
/// The index file of a conversation's checkpoints.
const INDEX: &str = "index.json";
/// The format of the index.
const VERSION: u32 = 1;

/// The settings of `[checkpoints]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
  /// Off: nothing is recorded, and nothing can be undone.
  pub enabled: bool,
  /// Most bytes of blobs per conversation.
  pub limit: u64,
}

impl Default for Settings {
  fn default() -> Settings {
    Settings {
      enabled: true,
      limit: DEFAULT_LIMIT,
    }
  }
}

impl Settings {
  pub fn from_config(c: &crate::config::CheckpointsConfig) -> Settings {
    let d = Settings::default();
    Settings {
      enabled: c.enabled.unwrap_or(d.enabled),
      limit: c
        .max_mb
        .map(|mb| mb.saturating_mul(1024 * 1024))
        .unwrap_or(d.limit),
    }
  }
}

static INSTALLED: std::sync::RwLock<Option<Settings>> =
  std::sync::RwLock::new(None);

/// Uses `[checkpoints]` from the config file from now on.
pub fn install(config: Option<&crate::config::CheckpointsConfig>) {
  let settings = config.map(Settings::from_config).unwrap_or_default();
  *INSTALLED.write().unwrap_or_else(|e| e.into_inner()) = Some(settings);
}

/// The settings in force.
pub fn settings() -> Settings {
  INSTALLED
    .read()
    .unwrap_or_else(|e| e.into_inner())
    .clone()
    .unwrap_or_default()
}

/// What a path was (or is).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum State {
  Missing,
  Dir,
  /// A regular file: the SHA-256 of its content, its size and its
  /// permission bits (on Windows 0o444 for a read-only file, else
  /// 0o644).
  File {
    hash: String,
    size: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mode: Option<u32>,
  },
  /// Anything else (a link, a device): never restored to.
  Other,
}

impl State {
  /// The same thing: kind and content; permission bits do not count.
  fn same(&self, other: &State) -> bool {
    match (self, other) {
      (State::File { hash: a, .. }, State::File { hash: b, .. }) => a == b,
      (a, b) => std::mem::discriminant(a) == std::mem::discriminant(b),
    }
  }
}

/// One path a turn changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PathRecord {
  /// Canonical, absolute.
  pub path: PathBuf,
  /// As the model saw it.
  pub shown: String,
  /// Before chook's first change to it in the turn.
  pub before: State,
  /// After chook's last change to it in the turn.
  pub after: State,
  /// Something else changed it between two of chook's changes in the
  /// turn.
  #[serde(default, skip_serializing_if = "std::ops::Not::not")]
  pub outside: bool,
  /// A word about it, e.g. `moved to src/b.rs`.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub note: Option<String>,
}

/// A helper's work merged in a turn: a git merge commit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeRecord {
  pub helper: String,
  /// The repository's name in a project of several.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub repo: Option<String>,
  /// The repository's folder.
  pub dir: PathBuf,
  pub commit: String,
}

impl MergeRecord {
  /// The command that undoes the merge.
  pub fn revert_command(&self) -> String {
    format!(
      "git -C {} revert -m 1 {}",
      quote(&self.dir.display().to_string()),
      self.commit
    )
  }
}

fn quote(text: &str) -> String {
  if text
    .chars()
    .all(|c| c.is_ascii_alphanumeric() || "/._-:\\".contains(c))
  {
    text.to_string()
  } else {
    format!("\"{}\"", text.replace('"', "\\\""))
  }
}

/// The changes of one turn.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnRecord {
  /// The index of the turn's question in the conversation's messages.
  pub turn: usize,
  /// The start of the question.
  pub question: String,
  pub time: DateTime<Local>,
  pub paths: Vec<PathRecord>,
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub merges: Vec<MergeRecord>,
  /// Paths that changed without their earlier state being kept (too
  /// large, or the limit was reached), as shown.
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub unrecorded: Vec<String>,
}

impl TurnRecord {
  fn empty(&self) -> bool {
    self.paths.is_empty()
      && self.merges.is_empty()
      && self.unrecorded.is_empty()
  }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Index {
  version: u32,
  #[serde(default)]
  turns: Vec<TurnRecord>,
}

/// What [`Recorder::before`] could not keep.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotKept {
  /// For the user, once per turn.
  pub notice: String,
}

/// What rewinding does to one path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Step {
  pub path: PathBuf,
  pub shown: String,
  /// What it becomes.
  pub target: State,
  /// What chook left there.
  pub expected: State,
  /// What is there now.
  pub current: State,
  /// Why it is not as chook left it, if it is not.
  pub conflict: Option<String>,
}

impl Step {
  /// `restore`, `remove`, `recreate` and so on, for the user.
  pub fn action(&self) -> Action {
    match (&self.current, &self.target) {
      (_, State::Missing) if matches!(self.current, State::Dir) => {
        Action::RemoveFolder
      }
      (State::Missing, State::Missing) => Action::Nothing,
      (_, State::Missing) => Action::Remove,
      (State::Missing, State::File { .. }) => Action::Recreate,
      (_, State::File { .. }) => Action::Restore,
      (State::Dir, State::Dir) => Action::Nothing,
      (_, State::Dir) => Action::RecreateFolder,
      (_, State::Other) => Action::Nothing,
    }
  }
}

/// What a [`Step`] does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
  /// Puts the earlier content back.
  Restore,
  /// Brings a file back that is gone.
  Recreate,
  /// Removes a file that was not there.
  Remove,
  /// Removes a folder that was not there (only when empty).
  RemoveFolder,
  /// Makes a folder again.
  RecreateFolder,
  /// It already is as it was.
  Nothing,
}

impl Action {
  pub fn name(self) -> &'static str {
    match self {
      Action::Restore => "restore",
      Action::Recreate => "recreate",
      Action::Remove => "remove",
      Action::RemoveFolder => "remove_folder",
      Action::RecreateFolder => "recreate_folder",
      Action::Nothing => "nothing",
    }
  }
}

/// What rewinding to before a turn would do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
  /// The first turn undone.
  pub turn: usize,
  pub steps: Vec<Step>,
  pub merges: Vec<MergeRecord>,
  /// Paths that cannot be put back.
  pub unrecorded: Vec<String>,
}

impl Plan {
  pub fn conflicts(&self) -> usize {
    self.steps.iter().filter(|s| s.conflict.is_some()).count()
  }
}

/// What to do with paths that something else changed since.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OnConflict {
  /// Change nothing at all.
  Stop,
  /// Leave those paths alone, rewind the others.
  Skip,
  /// Put them back too, losing the other change.
  Overwrite,
}

/// How a step went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
  Done,
  /// Left alone: a conflict, skipped or not overwritten.
  Conflict(String),
  Failed(String),
}

/// What rewinding did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
  pub applied: bool,
  pub steps: Vec<(Step, Outcome)>,
  pub merges: Vec<MergeRecord>,
  pub unrecorded: Vec<String>,
}

/// Records the files' earlier states for one session, and rewinds them.
#[derive(Debug)]
pub struct Recorder {
  /// `<data dir>/conversations`.
  base: PathBuf,
  settings: Settings,
  inner: Mutex<Inner>,
}

#[derive(Debug, Default)]
struct Inner {
  /// The conversation recorded into.
  conv: Option<String>,
  /// The index of `conv`, once read.
  index: Option<Index>,
  /// Bytes of blobs of `conv`, once counted.
  used: Option<u64>,
  /// The turn running now: its question's index and text.
  turn: Option<(usize, String)>,
  /// The last turn that ran, for merges outside a turn.
  last: Option<(usize, String)>,
  /// The limit was reported in this turn.
  warned: bool,
}

impl Recorder {
  /// Records below `base` (`<data dir>/conversations`).
  pub fn new(base: impl Into<PathBuf>, settings: Settings) -> Recorder {
    Recorder {
      base: base.into(),
      settings,
      inner: Mutex::new(Inner::default()),
    }
  }

  pub fn enabled(&self) -> bool {
    self.settings.enabled
  }

  pub fn limit(&self) -> u64 {
    self.settings.limit
  }

  fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
    self.inner.lock().unwrap_or_else(|e| e.into_inner())
  }

  /// The folder of a conversation's checkpoints.
  pub fn dir_for(base: &Path, id: &str) -> PathBuf {
    base.join(format!("{id}.checkpoints"))
  }

  fn dir(&self, id: &str) -> PathBuf {
    Self::dir_for(&self.base, id)
  }

  /// Records into the conversation `id` from now on (`None`: one that
  /// is not saved, which records nothing).
  pub fn set_conversation(&self, id: Option<&str>) {
    let mut inner = self.lock();
    if inner.conv.as_deref() == id {
      return;
    }
    inner.conv = id.map(str::to_string);
    inner.index = None;
    inner.used = None;
    inner.last = None;
  }

  /// A turn starts: its question is message `turn`.
  pub fn begin_turn(&self, turn: usize, question: &str) {
    let mut inner = self.lock();
    inner.turn = Some((turn, preview(question)));
    inner.warned = false;
  }

  /// The turn running now: its question's index and start.
  pub fn current_turn(&self) -> Option<(usize, String)> {
    self.lock().turn.clone()
  }

  /// The turn is over. Returns the paths it changed, as shown.
  pub fn end_turn(&self) -> Vec<String> {
    let mut inner = self.lock();
    let Some((turn, question)) = inner.turn.take() else {
      return Vec::new();
    };
    inner.last = Some((turn, question));
    inner
      .index
      .as_ref()
      .and_then(|i| i.turns.iter().find(|t| t.turn == turn))
      .map(|t| t.paths.iter().map(|p| p.shown.clone()).collect())
      .unwrap_or_default()
  }

  /// Notes the state of `paths` (canonical, with what the model sees)
  /// before chook changes them, the first time each comes up in this
  /// turn. Paths whose state could not be kept are noted as such; the
  /// change may go ahead, but cannot be undone, which the returned
  /// notice says.
  pub fn before(&self, paths: &[(PathBuf, String)]) -> Result<(), NotKept> {
    if !self.settings.enabled {
      return Ok(());
    }
    let mut inner = self.lock();
    let Some((turn, question)) = inner.turn.clone().or(inner.last.clone())
    else {
      return Ok(());
    };
    let Some(id) = inner.conv.clone() else {
      return Err(NotKept {
        notice: "this conversation is not saved, so chook cannot keep what \
                 the files were before; these changes cannot be undone"
          .into(),
      });
    };
    let dir = self.dir(&id);
    self.load(&mut inner, &dir);
    let mut not_kept = Vec::new();
    for (path, shown) in paths {
      let this = inner
        .index
        .as_ref()
        .and_then(|i| i.turns.iter().find(|t| t.turn == turn));
      // Its state before the turn is lost; a later one would be wrong.
      if this.is_some_and(|t| t.unrecorded.contains(shown)) {
        continue;
      }
      let existing = inner
        .index
        .as_ref()
        .and_then(|i| i.turns.iter().find(|t| t.turn == turn))
        .and_then(|t| t.paths.iter().find(|p| p.path == *path))
        .map(|p| p.after.clone());
      if let Some(after) = existing {
        // Seen in this turn: only whether something else changed it.
        let now = state_of(path);
        if !now.same(&after) {
          let record = record_mut(&mut inner, turn, &question);
          if let Some(p) = record.paths.iter_mut().find(|p| p.path == *path) {
            p.outside = true;
            p.after = now;
          }
        }
        continue;
      }
      match self.keep(&mut inner, &dir, path) {
        Ok(state) => {
          let record = record_mut(&mut inner, turn, &question);
          record.paths.push(PathRecord {
            path: path.clone(),
            shown: shown.clone(),
            after: state.clone(),
            before: state,
            outside: false,
            note: None,
          });
        }
        Err(why) => {
          let record = record_mut(&mut inner, turn, &question);
          if !record.unrecorded.contains(shown) {
            record.unrecorded.push(shown.clone());
          }
          not_kept.push(format!("{shown} ({why})"));
        }
      }
    }
    self.save(&mut inner, &dir);
    if not_kept.is_empty() {
      return Ok(());
    }
    let first = !inner.warned;
    inner.warned = true;
    let notice = format!(
      "chook could not keep what {} {} before this change, so it cannot be \
       undone with /undo or /rewind: {}",
      if not_kept.len() == 1 {
        "this file"
      } else {
        "these files"
      },
      if not_kept.len() == 1 { "was" } else { "were" },
      not_kept.join(", ")
    );
    if first {
      Err(NotKept { notice })
    } else {
      Ok(())
    }
  }

  /// Notes what `paths` are after chook's change; `notes` adds a word to
  /// some of them (`moved to x`).
  pub fn after(&self, paths: &[PathBuf], notes: &[(PathBuf, String)]) {
    if !self.settings.enabled {
      return;
    }
    let mut inner = self.lock();
    let Some((turn, _)) = inner.turn.clone().or(inner.last.clone()) else {
      return;
    };
    let Some(id) = inner.conv.clone() else { return };
    let dir = self.dir(&id);
    let Some(record) = inner
      .index
      .as_mut()
      .and_then(|i| i.turns.iter_mut().find(|t| t.turn == turn))
    else {
      return;
    };
    for p in record.paths.iter_mut() {
      if paths.contains(&p.path) {
        p.after = state_of(&p.path);
      }
      if let Some((_, note)) = notes.iter().find(|(n, _)| *n == p.path) {
        p.note = Some(note.clone());
      }
    }
    self.save(&mut inner, &dir);
  }

  /// Notes a helper's merge in the turn running now (or the last one).
  pub fn note_merge(&self, merge: MergeRecord) {
    if !self.settings.enabled {
      return;
    }
    let mut inner = self.lock();
    let Some((turn, question)) = inner.turn.clone().or(inner.last.clone())
    else {
      return;
    };
    let Some(id) = inner.conv.clone() else { return };
    let dir = self.dir(&id);
    self.load(&mut inner, &dir);
    record_mut(&mut inner, turn, &question).merges.push(merge);
    self.save(&mut inner, &dir);
  }

  /// The turns of the current conversation that changed something,
  /// oldest first.
  pub fn turns(&self) -> Vec<TurnRecord> {
    let mut inner = self.lock();
    let Some(id) = inner.conv.clone() else {
      return Vec::new();
    };
    let dir = self.dir(&id);
    self.load(&mut inner, &dir);
    inner
      .index
      .as_ref()
      .map(|i| i.turns.clone())
      .unwrap_or_default()
  }

  /// Bytes of blobs the current conversation keeps.
  pub fn used(&self) -> u64 {
    let mut inner = self.lock();
    let Some(id) = inner.conv.clone() else {
      return 0;
    };
    let dir = self.dir(&id);
    self.load(&mut inner, &dir);
    inner.used.unwrap_or(0)
  }

  /// What rewinding to before `turn` would do, as things are now.
  pub fn plan(&self, turn: usize) -> Plan {
    let turns: Vec<TurnRecord> = self
      .turns()
      .into_iter()
      .filter(|t| t.turn >= turn)
      .collect();
    let mut plan = Plan {
      turn,
      ..Plan::default()
    };
    // Per path, in the order they first changed: the records of each
    // turn.
    let mut order: Vec<PathBuf> = Vec::new();
    let mut by_path: HashMap<PathBuf, Vec<&PathRecord>> = HashMap::new();
    for t in &turns {
      for p in &t.paths {
        if !by_path.contains_key(&p.path) {
          order.push(p.path.clone());
        }
        by_path.entry(p.path.clone()).or_default().push(p);
      }
      plan.merges.extend(t.merges.iter().cloned());
      for u in &t.unrecorded {
        if !plan.unrecorded.contains(u) {
          plan.unrecorded.push(u.clone());
        }
      }
    }
    for path in order {
      let records = &by_path[&path];
      let first = records[0];
      let last = records[records.len() - 1];
      let current = state_of(&path);
      let mut conflict = None;
      if records.iter().any(|r| r.outside) {
        conflict = Some("changed by something else while chook worked".into());
      }
      for pair in records.windows(2) {
        if !pair[1].before.same(&pair[0].after) {
          conflict = Some("changed by something else between two turns".into());
        }
      }
      if !current.same(&last.after) {
        conflict = Some(describe_change(&last.after, &current));
      }
      plan.steps.push(Step {
        shown: last.shown.clone(),
        path,
        target: first.before.clone(),
        expected: last.after.clone(),
        current,
        conflict,
      });
    }
    plan
  }

  /// Rewinds to before `turn`. `allowed` says whether a path may be
  /// written now (it is still in the session's folders). The records of
  /// the paths put back (or left alone on purpose) are dropped, so the
  /// turns that are then empty disappear from [`Recorder::turns`].
  pub fn rewind(
    &self,
    turn: usize,
    on_conflict: OnConflict,
    allowed: &dyn Fn(&Path) -> Result<(), String>,
  ) -> Report {
    let plan = self.plan(turn);
    let mut report = Report {
      applied: false,
      steps: Vec::new(),
      merges: plan.merges.clone(),
      unrecorded: plan.unrecorded.clone(),
    };
    if plan.conflicts() > 0 && on_conflict == OnConflict::Stop {
      report.steps = plan
        .steps
        .into_iter()
        .map(|s| {
          let o = match &s.conflict {
            Some(why) => Outcome::Conflict(why.clone()),
            None => Outcome::Done,
          };
          (s, o)
        })
        .collect();
      return report;
    }
    let Some(id) = self.lock().conv.clone() else {
      return report;
    };
    let dir = self.dir(&id);
    let mut outcomes: Vec<Option<Outcome>> = vec![None; plan.steps.len()];
    // Files first, then folders that come back, then the folders that
    // go, deepest first.
    let mut file_steps = Vec::new();
    let mut dirs_back = Vec::new();
    let mut dirs_gone = Vec::new();
    for (i, s) in plan.steps.iter().enumerate() {
      if let Some(why) = &s.conflict
        && on_conflict == OnConflict::Skip
      {
        outcomes[i] = Some(Outcome::Conflict(why.clone()));
        continue;
      }
      if let Err(why) = allowed(&s.path) {
        outcomes[i] = Some(Outcome::Failed(why));
        continue;
      }
      match s.action() {
        Action::Nothing => outcomes[i] = Some(Outcome::Done),
        Action::RemoveFolder => dirs_gone.push(i),
        Action::RecreateFolder => dirs_back.push(i),
        _ => file_steps.push(i),
      }
    }
    dirs_back.sort_by_key(|&i| plan.steps[i].path.components().count());
    dirs_gone.sort_by_key(|&i| {
      std::cmp::Reverse(plan.steps[i].path.components().count())
    });
    for &i in &dirs_back {
      let s = &plan.steps[i];
      outcomes[i] = Some(match fs::create_dir_all(&s.path) {
        Ok(()) => Outcome::Done,
        Err(e) => Outcome::Failed(e.to_string()),
      });
    }
    for &i in &file_steps {
      let s = &plan.steps[i];
      outcomes[i] = Some(match self.put_back(&dir, s) {
        Ok(()) => Outcome::Done,
        Err(e) => Outcome::Failed(e.to_string()),
      });
    }
    for &i in &dirs_gone {
      let s = &plan.steps[i];
      outcomes[i] = Some(match fs::remove_dir(&s.path) {
        Ok(()) => Outcome::Done,
        Err(e) if e.kind() == io::ErrorKind::NotFound => Outcome::Done,
        Err(_)
          if fs::read_dir(&s.path).is_ok_and(|mut d| d.next().is_some()) =>
        {
          Outcome::Failed(
            "the folder has files chook did not put there; it stays".into(),
          )
        }
        Err(e) => Outcome::Failed(e.to_string()),
      });
    }
    report.applied = true;
    report.steps = plan
      .steps
      .into_iter()
      .zip(outcomes)
      .map(|(s, o)| (s, o.unwrap_or(Outcome::Done)))
      .collect();
    // Forget what was put back or deliberately left alone.
    let settled: Vec<PathBuf> = report
      .steps
      .iter()
      .filter(|(_, o)| !matches!(o, Outcome::Failed(_)))
      .map(|(s, _)| s.path.clone())
      .collect();
    let mut inner = self.lock();
    self.load(&mut inner, &dir);
    if let Some(index) = inner.index.as_mut() {
      for t in index.turns.iter_mut().filter(|t| t.turn >= turn) {
        t.paths.retain(|p| !settled.contains(&p.path));
        // Merges and unkept files were reported; they are not undone
        // here and are not listed again.
        t.merges.clear();
        t.unrecorded.clear();
      }
      index.turns.retain(|t| !t.empty());
    }
    self.save(&mut inner, &dir);
    self.collect_garbage(&mut inner, &dir);
    report
  }

  /// Forgets the records of `turn` and the turns after it (the
  /// conversation was rewound without the files).
  pub fn forget_from(&self, turn: usize) {
    let mut inner = self.lock();
    let Some(id) = inner.conv.clone() else { return };
    let dir = self.dir(&id);
    self.load(&mut inner, &dir);
    if let Some(index) = inner.index.as_mut() {
      index.turns.retain(|t| t.turn < turn);
    }
    if inner.last.as_ref().is_some_and(|(t, _)| *t >= turn) {
      inner.last = None;
    }
    self.save(&mut inner, &dir);
    self.collect_garbage(&mut inner, &dir);
  }

  /// Writes one step's target state.
  fn put_back(&self, dir: &Path, s: &Step) -> io::Result<()> {
    match &s.target {
      State::Missing => match fs::symlink_metadata(&s.path) {
        Ok(m) if m.is_dir() => fs::remove_dir(&s.path),
        Ok(_) => fs::remove_file(&s.path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
      },
      State::File { hash, mode, .. } => {
        let bytes = read_blob(dir, hash)?;
        if fs::symlink_metadata(&s.path).is_ok_and(|m| m.is_dir()) {
          return Err(io::Error::other(
            "a folder is there now; chook does not replace it",
          ));
        }
        if let Some(parent) = s.path.parent() {
          fs::create_dir_all(parent)?;
        }
        write_with_mode(&s.path, &bytes, *mode)
      }
      State::Dir => fs::create_dir_all(&s.path),
      State::Other => Ok(()),
    }
  }

  /// Reads the index of the conversation (once) and counts its blobs.
  fn load(&self, inner: &mut Inner, dir: &Path) {
    if inner.index.is_none() {
      let index = fs::read_to_string(dir.join(INDEX))
        .ok()
        .and_then(|t| serde_json::from_str::<Index>(&t).ok())
        .filter(|i| i.version <= VERSION)
        .unwrap_or(Index {
          version: VERSION,
          turns: Vec::new(),
        });
      inner.index = Some(index);
    }
    if inner.used.is_none() {
      inner.used = Some(blob_bytes(dir));
    }
  }

  fn save(&self, inner: &mut Inner, dir: &Path) {
    let Some(index) = &inner.index else { return };
    if index.turns.is_empty() && !dir.join(INDEX).exists() {
      return;
    }
    if fs::create_dir_all(dir).is_err() {
      return;
    }
    if let Ok(text) = serde_json::to_string_pretty(index) {
      // Private: it names the project's files.
      let _ = crate::scratch::AtomicWrite::new(&dir.join(INDEX))
        .private()
        .write(text.as_bytes());
    }
  }

  /// Notes the state of `path`, keeping its content as a blob.
  fn keep(
    &self,
    inner: &mut Inner,
    dir: &Path,
    path: &Path,
  ) -> Result<State, String> {
    let meta = match fs::symlink_metadata(path) {
      Ok(m) => m,
      Err(e) if e.kind() == io::ErrorKind::NotFound => {
        return Ok(State::Missing);
      }
      Err(e) => return Err(e.to_string()),
    };
    if meta.is_dir() {
      return Ok(State::Dir);
    }
    if !meta.is_file() {
      return Ok(State::Other);
    }
    if meta.len() > FILE_LIMIT {
      return Err(format!("larger than {} MiB", FILE_LIMIT / (1024 * 1024)));
    }
    let mut bytes = Vec::new();
    crate::tools::open_for_read(path)
      .and_then(|mut f| f.read_to_end(&mut bytes))
      .map_err(|e| e.to_string())?;
    let hash = hex(&Sha256::digest(&bytes));
    let blob = dir.join("blobs").join(&hash);
    if !blob.exists() {
      let packed = pack(&bytes).map_err(|e| e.to_string())?;
      let used = inner.used.unwrap_or(0);
      if used + packed.len() as u64 > self.settings.limit {
        return Err(format!(
          "the conversation's checkpoints reached their limit of {} \
           ([checkpoints] max_mb)",
          crate::attach::size_label(self.settings.limit)
        ));
      }
      fs::create_dir_all(dir.join("blobs")).map_err(|e| e.to_string())?;
      // Private: copies of the project's files.
      crate::scratch::AtomicWrite::new(&blob)
        .private()
        .write(&packed)
        .map_err(|e| e.to_string())?;
      inner.used = Some(used + packed.len() as u64);
    }
    Ok(State::File {
      hash,
      size: bytes.len() as u64,
      mode: mode_of(&meta),
    })
  }

  /// Removes blobs no record needs any more.
  fn collect_garbage(&self, inner: &mut Inner, dir: &Path) {
    let Some(index) = &inner.index else { return };
    let mut needed = std::collections::HashSet::new();
    for t in &index.turns {
      for p in &t.paths {
        if let State::File { hash, .. } = &p.before {
          needed.insert(hash.clone());
        }
      }
    }
    if let Ok(entries) = fs::read_dir(dir.join("blobs")) {
      for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().into_owned();
        if !needed.contains(&name) {
          let _ = fs::remove_file(e.path());
        }
      }
    }
    inner.used = Some(blob_bytes(dir));
  }
}

/// The record of `turn`, made when there is none.
fn record_mut<'a>(
  inner: &'a mut Inner,
  turn: usize,
  question: &str,
) -> &'a mut TurnRecord {
  let index = inner.index.get_or_insert_with(|| Index {
    version: VERSION,
    turns: Vec::new(),
  });
  let at = match index.turns.iter().position(|t| t.turn == turn) {
    Some(at) => at,
    None => {
      index.turns.push(TurnRecord {
        turn,
        question: question.to_string(),
        time: Local::now(),
        paths: Vec::new(),
        merges: Vec::new(),
        unrecorded: Vec::new(),
      });
      index.turns.sort_by_key(|t| t.turn);
      index.turns.iter().position(|t| t.turn == turn).unwrap_or(0)
    }
  };
  &mut index.turns[at]
}

/// What is at `path` now.
pub fn state_of(path: &Path) -> State {
  let meta = match fs::symlink_metadata(path) {
    Ok(m) => m,
    Err(_) => return State::Missing,
  };
  if meta.is_dir() {
    return State::Dir;
  }
  if !meta.is_file() {
    return State::Other;
  }
  let mut hasher = Sha256::new();
  let mut buf = vec![0; 64 * 1024];
  let Ok(mut f) = crate::tools::open_for_read(path) else {
    return State::Other;
  };
  loop {
    match f.read(&mut buf) {
      Ok(0) => break,
      Ok(n) => hasher.update(&buf[..n]),
      Err(_) => return State::Other,
    }
  }
  State::File {
    hash: hex(&hasher.finalize()),
    size: meta.len(),
    mode: mode_of(&meta),
  }
}

/// Why `now` is not `then`, for the user.
fn describe_change(then: &State, now: &State) -> String {
  match (then, now) {
    (State::Missing, _) => "created by something else since".into(),
    (_, State::Missing) => "deleted by something else since".into(),
    _ => "changed by something else since".into(),
  }
}

#[cfg(unix)]
fn mode_of(meta: &fs::Metadata) -> Option<u32> {
  use std::os::unix::fs::PermissionsExt;
  Some(meta.permissions().mode() & 0o7777)
}

#[cfg(not(unix))]
fn mode_of(meta: &fs::Metadata) -> Option<u32> {
  Some(if meta.permissions().readonly() {
    0o444
  } else {
    0o644
  })
}

/// Writes `bytes` to `path` with the permission bits `mode`.
fn write_with_mode(
  path: &Path,
  bytes: &[u8],
  mode: Option<u32>,
) -> io::Result<()> {
  #[cfg(unix)]
  {
    use std::os::unix::fs::PermissionsExt;
    let keep = mode.map(fs::Permissions::from_mode);
    crate::sandbox::write_atomic(path, bytes, keep)
  }
  #[cfg(not(unix))]
  {
    crate::sandbox::write_atomic(path, bytes, None)?;
    if mode.is_some_and(|m| m & 0o200 == 0) {
      let mut p = fs::metadata(path)?.permissions();
      p.set_readonly(true);
      fs::set_permissions(path, p)?;
    }
    Ok(())
  }
}

fn hex(bytes: &[u8]) -> String {
  bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn pack(bytes: &[u8]) -> io::Result<Vec<u8>> {
  let mut e =
    flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(6));
  e.write_all(bytes)?;
  e.finish()
}

fn read_blob(dir: &Path, hash: &str) -> io::Result<Vec<u8>> {
  let packed = fs::read(dir.join("blobs").join(hash))?;
  let mut out = Vec::new();
  flate2::read::ZlibDecoder::new(&packed[..]).read_to_end(&mut out)?;
  let got = hex(&Sha256::digest(&out));
  if got != hash {
    return Err(io::Error::other("the kept copy is damaged"));
  }
  Ok(out)
}

fn blob_bytes(dir: &Path) -> u64 {
  fs::read_dir(dir.join("blobs"))
    .map(|entries| {
      entries
        .flatten()
        .filter_map(|e| e.metadata().ok())
        .map(|m| m.len())
        .sum()
    })
    .unwrap_or(0)
}

/// The start of a question, on one line.
fn preview(text: &str) -> String {
  let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
  match line.char_indices().nth(120) {
    Some((i, _)) => format!("{}…", &line[..i]),
    None => line,
  }
}

#[cfg(test)]
#[path = "checkpoints/tests.rs"]
mod tests;
