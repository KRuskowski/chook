//! Editing the instruction files (`CHOOK.md`, see
//! [`crate::memory::instructions`], and the files of other tools, see
//! [`crate::instruction_sources`]): which of them apply to a session,
//! reading and writing them for the desktop app's editor and
//! `/instructions`, and the set the system prompt is built from, which a
//! write changes from the next turn on.
//!
//! - The user's own file lies in chook's config folder. Under the kernel
//!   lock the engine cannot reach it: Landlock hides the config folder,
//!   and on Windows the file is sealed so that the confined process
//!   cannot change what the next unconfined start reads. So the engine
//!   reads and writes it through the supervisor
//!   ([`crate::supervisor::Request::ReadInstructions`] and
//!   `WriteInstructions`), which finds the path itself, takes no path at
//!   all, refuses a symbolic link there, and seals what it writes again.
//!   Without the lock the engine does the same itself.
//! - The project's files and the folders' lie in the project, which the
//!   engine may write. It writes them itself, only at the places
//!   [`sources::candidates`] names and only when they resolve to a
//!   place inside the project, and records each write in the audit log
//!   as the user's own action. No approval is asked: the user typed it.
//!   The files of other tools in the project (`AGENTS.md`, `CLAUDE.md`)
//!   are project files like these.
//! - The user's own files for other tools (`~/.claude/CLAUDE.md`, only
//!   when the config names them) are read at the start and listed, but
//!   not edited here: they belong to that tool, outside the project.
//!
//! Every write names the revision it was based on ([`revision`]); when
//! the file changed elsewhere meanwhile, nothing is written and the
//! caller gets the file as it is now ([`Written::Conflict`]).

use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, anyhow, bail};
use chook_protocol as p;
use serde::{Deserialize, Serialize};

use crate::audit::{AuditLog, Decision, Entry, Outcome};
use crate::instruction_sources::{self as sources, Collected, Content, Found};
use crate::instruction_sources::{Sources, Tool};
use crate::memory::instructions::{self, FILE_NAME, MAX_FILE, Trust};
use crate::supervisor;

/// The id of the user's own file in the protocol.
pub const GLOBAL: &str = "global";
/// Most bytes read to tell a file's revision; a longer file cannot be
/// edited anyway.
const READ_CAP: u64 = 4 * 1024 * 1024;

/// What a new file starts with in the editor of `/instructions`. A file
/// that still holds nothing but this comment is left out of the system
/// prompt.
pub fn template(scope: p::InstructionScope) -> String {
  let applies = match scope {
    p::InstructionScope::Global => "in every session, in every project",
    p::InstructionScope::Project => {
      "in this project; it is part of the repository, so everyone who \
       uses it gets them"
    }
    p::InstructionScope::Folder => "in sessions started in this folder",
  };
  format!(
    "<!--\n\
     Standing instructions for chook, followed {applies}.\n\
     Write them as you would tell a colleague, for example:\n\
     \n\
     - Answer in German.\n\
     - Keep answers short; no summary at the end.\n\
     - This project indents Python with tabs.\n\
     \n\
     Comments like this one are for you: chook does not send them to the\n\
     model. Write your instructions below it.\n\
     -->\n"
  )
}

/// The user's own instruction file: `CHOOK.md` in chook's config folder.
pub fn global_path() -> Option<PathBuf> {
  instructions::user_dir().map(|d| d.join(FILE_NAME))
}

/// A short fingerprint of a file's content: its length and a 64-bit
/// FNV-1a hash. A missing file has the revision of an empty one.
pub fn revision(bytes: &[u8]) -> String {
  let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
  for b in bytes {
    hash ^= u64::from(*b);
    hash = hash.wrapping_mul(0x0100_0000_01b3);
  }
  format!("{}-{hash:016x}", bytes.len())
}

/// An instruction file as it is on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileState {
  pub exists: bool,
  pub size: u64,
  /// See [`revision`]; empty when the file could not be read.
  pub revision: String,
  /// The text, when it can be edited: UTF-8, at most [`MAX_FILE`] bytes.
  #[serde(default)]
  pub text: Option<String>,
  /// Why it cannot be edited.
  #[serde(default)]
  pub problem: Option<String>,
}

impl FileState {
  fn missing() -> FileState {
    FileState {
      exists: false,
      size: 0,
      revision: revision(b""),
      text: Some(String::new()),
      problem: None,
    }
  }

  fn refused(size: u64, why: impl Into<String>) -> FileState {
    FileState {
      exists: true,
      size,
      revision: String::new(),
      text: None,
      problem: Some(why.into()),
    }
  }
}

/// Reads the file at `path` for editing. A symbolic link or anything but
/// a plain file is not read (see the module docs).
pub fn read_state(path: &Path) -> FileState {
  let meta = match std::fs::symlink_metadata(path) {
    Ok(m) => m,
    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
      return FileState::missing();
    }
    Err(e) => return FileState::refused(0, format!("cannot read it: {e}")),
  };
  if meta.file_type().is_symlink() {
    return FileState::refused(
      0,
      "it is a symbolic link; edit the file it leads to in your editor",
    );
  }
  if !meta.is_file() {
    return FileState::refused(0, "it is not a file");
  }
  let mut bytes = Vec::new();
  let read = open_plain(path)
    .and_then(|f| f.take(READ_CAP).read_to_end(&mut bytes).map(drop));
  if let Err(e) = read {
    return FileState::refused(meta.len(), format!("cannot read it: {e}"));
  }
  let size = bytes.len() as u64;
  let mut state = FileState {
    exists: true,
    size,
    revision: revision(&bytes),
    text: None,
    problem: None,
  };
  if bytes.len() > MAX_FILE {
    state.problem = Some(format!(
      "it is too long to edit here ({} KiB; the limit is {} KiB)",
      bytes.len().div_ceil(1024),
      MAX_FILE / 1024
    ));
  } else {
    match String::from_utf8(bytes) {
      Ok(text) => state.text = Some(text),
      Err(_) => state.problem = Some("it is not UTF-8 text".to_string()),
    }
  }
  state
}

/// Opens `path` for reading without following a symbolic link (on Unix;
/// elsewhere [`read_state`] checked before).
fn open_plain(path: &Path) -> std::io::Result<std::fs::File> {
  let mut options = std::fs::OpenOptions::new();
  options.read(true);
  #[cfg(unix)]
  {
    use std::os::unix::fs::OpenOptionsExt;
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
  }
  options.open(path)
}

/// Checks a new text: at most [`MAX_FILE`] bytes, no NUL characters.
pub fn check_text(text: &str) -> Result<()> {
  if text.len() > MAX_FILE {
    bail!(
      "the text is too long ({} bytes; an instruction file may have at \
       most {MAX_FILE})",
      text.len()
    );
  }
  if text.contains('\0') {
    bail!("the text contains a NUL character");
  }
  Ok(())
}

/// What [`write_checked`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Written {
  /// Written; the file as it is now.
  Saved(FileState),
  /// The file changed since the expected revision; nothing was written.
  Conflict(FileState),
}

/// Writes `text` to `path` when the file is still at revision `expected`
/// (the revision of an empty file for one that is not there yet). The
/// text goes to a file next to it that is renamed over it, keeping its
/// permissions, so an interrupted write leaves the old file whole. With
/// `seal`, the new file is sealed on Windows before the rename (see
/// `appcontainer::seal`), as chook's other files in the config folder.
pub fn write_checked(
  path: &Path,
  text: &str,
  expected: &str,
  seal: bool,
) -> Result<Written> {
  check_text(text)?;
  if let Ok(meta) = std::fs::symlink_metadata(path)
    && (meta.file_type().is_symlink() || !meta.is_file())
  {
    let why = read_state(path).problem.unwrap_or_default();
    bail!("{} cannot be written: {why}", path.display());
  }
  let now = read_state(path);
  if now.revision != expected {
    return Ok(Written::Conflict(now));
  }
  let dir = path
    .parent()
    .filter(|d| !d.as_os_str().is_empty())
    .context("the file has no folder")?;
  std::fs::create_dir_all(dir)
    .with_context(|| format!("cannot create {}", dir.display()))?;
  let name = path
    .file_name()
    .map(|n| n.to_string_lossy().into_owned())
    .unwrap_or_default();
  let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
  let _ = std::fs::remove_file(&tmp);
  let written = (|| -> std::io::Result<()> {
    let mut file = std::fs::OpenOptions::new()
      .write(true)
      .create_new(true)
      .open(&tmp)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()?;
    drop(file);
    if let Ok(meta) = std::fs::metadata(path) {
      std::fs::set_permissions(&tmp, meta.permissions())?;
    }
    if seal {
      crate::config::seal_on_windows(&tmp)?;
    }
    std::fs::rename(&tmp, path)
  })();
  if written.is_err() {
    let _ = std::fs::remove_file(&tmp);
  }
  written.with_context(|| format!("cannot write {}", path.display()))?;
  Ok(Written::Saved(read_state(path)))
}

/// The instruction files the system prompt is built from. Read once at
/// the start (before the lock); a write through the editor changes the
/// file's text here, and the new set is used from the next turn on
/// ([`Live::begin_turn`]).
pub struct Live {
  enabled: bool,
  root: PathBuf,
  state: Mutex<LiveState>,
}

struct LiveState {
  /// Every candidate, read.
  sources: Vec<Found>,
  current: Collected,
  /// The set after a write, for the next turn.
  pending: Option<Collected>,
}

impl Live {
  /// Reads chook's own files and those `sources` names for a session in
  /// `root` (canonical), started in `cwd`; none when `enabled` is false.
  pub fn load(
    enabled: bool,
    user_dir: Option<&Path>,
    sources: &Sources,
    root: &Path,
    cwd: &Path,
  ) -> Live {
    let found = if enabled {
      sources::read_all(user_dir, sources, root, cwd)
    } else {
      Vec::new()
    };
    let current = sources::limit(&found);
    Live {
      enabled,
      root: root.to_path_buf(),
      state: Mutex::new(LiveState {
        sources: found,
        current,
        pending: None,
      }),
    }
  }

  fn lock(&self) -> std::sync::MutexGuard<'_, LiveState> {
    self.state.lock().unwrap_or_else(|e| e.into_inner())
  }

  /// The files as one block for the system prompt (empty without any).
  pub fn prompt(&self) -> String {
    instructions::render(&self.lock().current, &self.root)
  }

  /// The files in the system prompt, as shown to the user.
  pub fn shown(&self) -> Vec<String> {
    self
      .lock()
      .current
      .files
      .iter()
      .map(|f| shown(&f.path, f.trust, &self.root))
      .collect()
  }

  /// Whether `path` is in the system prompt, or will be from the next
  /// turn on.
  pub fn loaded(&self, path: &Path) -> bool {
    let st = self.lock();
    st.pending
      .as_ref()
      .unwrap_or(&st.current)
      .files
      .iter()
      .any(|f| f.path == path)
  }

  /// Why the file at `path` is there but not in the system prompt (now,
  /// or from the next turn on).
  pub fn not_loaded(&self, path: &Path) -> Option<String> {
    let st = self.lock();
    let set = st.pending.as_ref().unwrap_or(&st.current);
    set.skip_of(path).map(|why| why.describe(&self.root))
  }

  /// The size of the file at `path` as read at the start, when it was
  /// there.
  pub fn size_at_start(&self, path: &Path) -> Option<u64> {
    self.lock().sources.iter().find_map(|f| match &f.content {
      Content::Bytes(b) if f.candidate.path == path => Some(b.len() as u64),
      _ => None,
    })
  }

  /// The file at `path` now holds `text`: from the next turn on, the
  /// system prompt takes it, also where another name leads to the same
  /// file (a symbolic link).
  pub fn update(&self, path: &Path, text: &str) {
    if !self.enabled {
      return;
    }
    let real = crate::paths::canonical(path).ok();
    let mut st = self.lock();
    let mut any = false;
    for f in st.sources.iter_mut() {
      let same = f.candidate.path == path || (real.is_some() && f.real == real);
      if !same || f.content == Content::Outside {
        continue;
      }
      f.content = Content::Bytes(text.as_bytes().to_vec());
      if f.real.is_none() {
        f.real.clone_from(&real);
      }
      any = true;
    }
    if !any {
      return;
    }
    let next = sources::limit(&st.sources);
    st.pending = Some(next);
  }

  /// Takes the set written since the last turn, if any. Returns whether
  /// the system prompt changes.
  pub fn begin_turn(&self) -> bool {
    let mut st = self.lock();
    match st.pending.take() {
      Some(next) => {
        let changed = next != st.current;
        st.current = next;
        changed
      }
      None => false,
    }
  }
}

/// A file as the user sees it: a repository's relative to the project
/// (with `/`), the user's with the home folder as `~`.
fn shown(path: &Path, trust: Trust, root: &Path) -> String {
  if trust == Trust::Repository
    && let Ok(rel) = path.strip_prefix(root)
  {
    return slashed(rel);
  }
  crate::config::tilde(path)
}

fn slashed(rel: &Path) -> String {
  rel
    .components()
    .map(|c| c.as_os_str().to_string_lossy())
    .collect::<Vec<_>>()
    .join("/")
}

/// How the engine gets at the user's own file.
pub enum GlobalAccess {
  /// It reads and writes it itself (no kernel lock).
  Direct,
  /// Through the supervisor (under the lock).
  Supervisor(Arc<Mutex<supervisor::Client>>),
  /// Not at all; why.
  Unavailable(String),
}

/// What [`Editor`] needs to know about the session.
pub struct EditorSetup {
  /// The project folder, canonical.
  pub root: PathBuf,
  /// The folder the session started in.
  pub cwd: PathBuf,
  /// chook's config folder, where the user's file lies.
  pub user_dir: Option<PathBuf>,
  /// Which files of other tools the session reads.
  pub sources: Sources,
  pub global: GlobalAccess,
  /// Why the project's files cannot be written, if they cannot.
  pub project: Option<String>,
  /// Why the instruction files are not used in this session.
  pub off: Option<String>,
  /// Where writes are recorded.
  pub audit: Option<AuditLog>,
}

/// The instruction files of a session for the editors: listing, reading
/// and writing them (the `instructions/*` protocol methods and
/// `/instructions`), and the set in the system prompt ([`Live`]).
pub struct Editor {
  pub live: Live,
  setup: EditorSetup,
}

/// One candidate file.
struct Candidate {
  id: String,
  path: PathBuf,
  trust: Trust,
  tool: Tool,
  scope: p::InstructionScope,
}

impl Candidate {
  /// The user's own file for another tool: read, not edited here.
  fn users_other(&self) -> bool {
    self.trust == Trust::User && self.tool != Tool::Chook
  }
}

/// Why the user's files for other tools are not edited here.
const USERS_OTHER: &str = "it is your file for another tool, outside the \
                           project: chook reads it at the start but does \
                           not change it; open it in your editor";

impl Editor {
  pub fn new(live: Live, setup: EditorSetup) -> Editor {
    Editor { live, setup }
  }

  fn root(&self) -> &Path {
    &self.setup.root
  }

  fn candidates(&self) -> Vec<Candidate> {
    let root = self.root();
    sources::candidates(
      self.setup.user_dir.as_deref(),
      &self.setup.sources,
      root,
      &self.setup.cwd,
    )
    .into_iter()
    .map(|c| {
      let (id, scope) = match (c.trust, c.tool) {
        (Trust::User, Tool::Chook) => {
          (GLOBAL.to_string(), p::InstructionScope::Global)
        }
        (Trust::User, _) => {
          (crate::config::tilde(&c.path), p::InstructionScope::Global)
        }
        (Trust::Repository, _) => {
          let rel = c.path.strip_prefix(root).map(slashed).unwrap_or_default();
          let scope = if c.in_folder {
            p::InstructionScope::Folder
          } else {
            p::InstructionScope::Project
          };
          (rel, scope)
        }
      };
      Candidate {
        id,
        path: c.path,
        trust: c.trust,
        tool: c.tool,
        scope,
      }
    })
    .collect()
  }

  fn find(&self, id: &str) -> Result<Candidate> {
    self
      .candidates()
      .into_iter()
      .find(|c| c.id == id)
      .ok_or_else(|| {
        anyhow!(
          "`{id}` is not an instruction file of this session (see \
           instructions/list)"
        )
      })
  }

  /// Where the user's file lies.
  fn global_file(&self) -> Result<PathBuf> {
    let dir = self.setup.user_dir.as_ref();
    Ok(
      dir
        .context("this system has no config folder")?
        .join(FILE_NAME),
    )
  }

  /// The user's file as it is, or why it cannot be had.
  fn global_state(&self) -> Result<FileState> {
    match &self.setup.global {
      GlobalAccess::Direct => Ok(read_state(&self.global_file()?)),
      GlobalAccess::Supervisor(client) => {
        let reply = client
          .lock()
          .map_err(|_| anyhow!("the supervisor is not available"))?
          .call(&supervisor::Request::ReadInstructions {})?;
        match reply {
          supervisor::Reply::Instructions { file } => Ok(file),
          supervisor::Reply::Error { message } => Err(anyhow!(message)),
          other => Err(anyhow!("unexpected answer: {other:?}")),
        }
      }
      GlobalAccess::Unavailable(why) => Err(anyhow!("{why}")),
    }
  }

  /// Where a project file is written: the file, or the file a symbolic
  /// link leads to, which must lie in the project; for a missing file,
  /// its place below the nearest folder that exists.
  fn project_target(&self, path: &Path) -> Result<PathBuf> {
    let root = self.root();
    let mut existing = path.to_path_buf();
    let mut rest = Vec::new();
    while std::fs::symlink_metadata(&existing).is_err() {
      let Some(name) = existing.file_name() else {
        bail!("{} cannot be found", path.display());
      };
      rest.push(name.to_os_string());
      if !existing.pop() {
        bail!("{} cannot be found", path.display());
      }
    }
    let mut target = crate::paths::canonical(&existing)
      .with_context(|| format!("cannot follow {}", existing.display()))?;
    if !target.starts_with(root) {
      bail!("it leads out of the project folder");
    }
    for name in rest.iter().rev() {
      target.push(name);
    }
    Ok(target)
  }

  /// A candidate's state, and why it cannot be edited.
  fn state_of(&self, c: &Candidate) -> (FileState, Option<String>) {
    if c.users_other() {
      // Read at the start; under the lock it cannot be reached now.
      let state = match self.live.size_at_start(&c.path) {
        Some(size) => FileState::refused(size, USERS_OTHER),
        None => FileState::missing(),
      };
      return (state, Some(USERS_OTHER.to_string()));
    }
    if c.trust == Trust::User {
      return match self.global_state() {
        Ok(state) => {
          let why = state.problem.clone();
          (state, why)
        }
        Err(e) => (FileState::refused(0, ""), Some(format!("{e:#}"))),
      };
    }
    match self.project_target(&c.path) {
      Ok(target) => {
        let state = read_state(&target);
        let why = state.problem.clone().or(self.setup.project.clone());
        (state, why)
      }
      Err(e) => (FileState::refused(0, ""), Some(format!("{e:#}"))),
    }
  }

  fn info(
    &self,
    c: &Candidate,
    state: &FileState,
    why: Option<String>,
  ) -> p::InstructionFileInfo {
    p::InstructionFileInfo {
      id: c.id.clone(),
      scope: c.scope,
      author: match c.trust {
        Trust::User => p::InstructionAuthor::User,
        Trust::Repository => p::InstructionAuthor::Repository,
      },
      tool: c.tool.protocol(),
      path: shown(&c.path, c.trust, self.root()),
      exists: state.exists,
      size: state.size,
      loaded: self.live.loaded(&c.path),
      not_loaded: self.live.not_loaded(&c.path),
      editable: why.is_none(),
      not_editable: why,
    }
  }

  /// `instructions/list`: the user's file, the project's `CHOOK.md`
  /// (also when they are not there yet, so that they can be written),
  /// and the other files where they exist, those of other tools too.
  pub fn list(&self) -> p::InstructionsList {
    let root_file = self.root().join(FILE_NAME);
    let files = self
      .candidates()
      .iter()
      .filter_map(|c| {
        let (state, why) = self.state_of(c);
        let always = (c.trust == Trust::User && c.tool == Tool::Chook)
          || c.path == root_file;
        (always || state.exists).then(|| self.info(c, &state, why))
      })
      .collect();
    p::InstructionsList {
      files,
      enabled: self.setup.off.is_none(),
      off: self.setup.off.clone(),
      limit: MAX_FILE as u64,
    }
  }

  /// `instructions/read`: one file's text and revision.
  pub fn read(&self, id: &str) -> Result<p::InstructionsText> {
    let c = self.find(id)?;
    let (state, why) = self.state_of(&c);
    let shown_path = shown(&c.path, c.trust, self.root());
    if let Some(why) = &why {
      bail!("{shown_path} cannot be edited here: {why}");
    }
    let text = state.text.clone().unwrap_or_default();
    Ok(p::InstructionsText {
      file: self.info(&c, &state, why),
      text,
      revision: state.revision,
    })
  }

  /// `instructions/write`: saves `text` when the file is still at
  /// `revision`; see [`Written`].
  pub fn write(
    &self,
    id: &str,
    text: &str,
    revision: &str,
  ) -> Result<p::InstructionsWritten> {
    let c = self.find(id)?;
    let shown_path = shown(&c.path, c.trust, self.root());
    check_text(text)?;
    let result = self.write_candidate(&c, text, revision);
    let written = match result {
      Ok(w) => w,
      Err(e) => {
        self.audit(&shown_path, Outcome::Error, 0, Some(&format!("{e:#}")));
        return Err(e.context(format!("cannot save {shown_path}")));
      }
    };
    let (saved, state) = match written {
      Written::Saved(state) => (true, state),
      Written::Conflict(state) => (false, state),
    };
    let note = if saved {
      self.live.update(&c.path, text);
      self.audit(&shown_path, Outcome::Approved, text.len() as u64, None);
      Some(match &self.setup.off {
        None => format!(
          "Saved {shown_path}. chook follows it from your next message."
        ),
        Some(why) => format!(
          "Saved {shown_path}. Instruction files are off in this session \
           ({why}), so it applies in sessions that use them."
        ),
      })
    } else {
      None
    };
    let why = state.problem.clone();
    Ok(p::InstructionsWritten {
      saved,
      file: self.info(&c, &state, why),
      revision: state.revision.clone(),
      current: (!saved).then(|| state.text.clone().unwrap_or_default()),
      note,
    })
  }

  fn write_candidate(
    &self,
    c: &Candidate,
    text: &str,
    revision: &str,
  ) -> Result<Written> {
    if c.users_other() {
      bail!("{USERS_OTHER}");
    }
    if c.trust == Trust::User {
      return match &self.setup.global {
        GlobalAccess::Direct => {
          write_checked(&self.global_file()?, text, revision, true)
        }
        GlobalAccess::Supervisor(client) => {
          let reply = client
            .lock()
            .map_err(|_| anyhow!("the supervisor is not available"))?
            .call(&supervisor::Request::WriteInstructions {
              text: text.to_string(),
              revision: revision.to_string(),
            })?;
          match reply {
            supervisor::Reply::InstructionsWritten { saved: true, file } => {
              Ok(Written::Saved(file))
            }
            supervisor::Reply::InstructionsWritten { file, .. } => {
              Ok(Written::Conflict(file))
            }
            supervisor::Reply::Error { message } => Err(anyhow!(message)),
            other => Err(anyhow!("unexpected answer: {other:?}")),
          }
        }
        GlobalAccess::Unavailable(why) => Err(anyhow!("{why}")),
      };
    }
    if let Some(why) = &self.setup.project {
      bail!("{why}");
    }
    let target = self.project_target(&c.path)?;
    write_checked(&target, text, revision, false)
  }

  fn audit(
    &self,
    shown_path: &str,
    outcome: Outcome,
    bytes: u64,
    detail: Option<&str>,
  ) {
    let Some(log) = &self.setup.audit else {
      return;
    };
    let mut entry =
      Entry::new("edit_instructions", vec![shown_path.to_string()], outcome);
    entry.bytes = bytes;
    entry.detail = detail;
    entry.decision = Some(Decision {
      decision: "allow".to_string(),
      rule: None,
      source: "user (instruction editor)".to_string(),
      answer: None,
    });
    let _ = log.record(&entry);
  }
}

#[cfg(test)]
mod tests;
