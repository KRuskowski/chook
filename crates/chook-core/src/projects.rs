//! Projects made of several folders (multi-root projects).
//!
//! A session works in one folder (the root) unless it is given more: a
//! named project from the user's own config folder (`chook -P NAME`), or
//! folders added for the session (`--add-dir`, `/add-dir`). Each folder
//! is a member of its own: the model sees it under its name (`api/...`),
//! it may be read-only, its instruction files and its git repository
//! count, and the kernel sandbox grants exactly these folders.
//!
//! Project definitions live in `<config dir>/projects/<name>.toml`, the
//! user's own config folder, because they widen what a session may reach
//! and only the user may do that (a project's own `.chook/config.toml`
//! may only tighten):
//!
//! ```toml
//! folders = [
//!   { path = "~/dev/api", name = "api", access = "write" },
//!   { path = "~/notes", access = "read" },
//! ]
//! model = "gpt-5"        # optional: the model of the project's sessions
//! mode = "ask"           # optional: their permission mode
//! order = ["api", "web"] # optional: merge order of helpers' work
//! ```
//!
//! Every folder is checked like an extra folder of `[sandbox]`: it must
//! exist, may be neither the whole file system nor the whole home folder,
//! must not hold (or lie in) chook's config, keys or project definitions,
//! and folders may not overlap: a folder inside one of the session's is
//! reachable already, and one that holds some takes their place (see
//! [`Folders::adding`]).
//!
//! The kernel lock can only narrow what a process reaches, never widen it,
//! so a session whose folders change is restarted with the new set and
//! goes on with the same conversation; [`RESTART_ENV`] carries the set and
//! the conversation into the new process.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};

use crate::permissions::Mode;

/// The folder of the project definitions, in chook's config folder.
pub const DIR: &str = "projects";
/// The environment variable that hands a restarted session its folders
/// and conversation (JSON of [`Restart`]).
pub const RESTART_ENV: &str = "CHOOK_RESTART";
/// The environment variable that names the project of a helper's parent,
/// so that the helper shares the project's memory.
pub const PROJECT_ENV: &str = "CHOOK_PROJECT_NAME";
/// Longest project or folder name.
const MAX_NAME: usize = 64;
/// The environment variable that hands a helper its folders when it
/// reads some of the project's repositories where they are instead of a
/// copy (JSON of a list of [`Folder`]: its clones, writable, then those
/// repositories, read-only; see
/// [`crate::workspace::Workspaces::helper_folders`]). Only the
/// supervisor sets it, and only a helper reads it.
pub const HELPER_FOLDERS_ENV: &str = "CHOOK_HELPER_FOLDERS";

/// A helper's folders from [`HELPER_FOLDERS_ENV`], not checked yet;
/// `None` outside a helper or without the variable.
pub fn helper_folders() -> Option<Result<Folders>> {
  if !crate::helpers::is_helper() {
    return None;
  }
  let text = std::env::var(HELPER_FOLDERS_ENV)
    .ok()
    .filter(|t| !t.trim().is_empty())?;
  Some(
    serde_json::from_str::<Vec<Folder>>(&text)
      .map(|list| Folders {
        project: None,
        list,
      })
      .with_context(|| format!("{HELPER_FOLDERS_ENV} is not a folder list")),
  )
}

/// What the model may do in a folder.
#[derive(
  Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "lowercase")]
pub enum FolderAccess {
  /// Read and change files (each change decided by the permissions).
  #[default]
  Write,
  /// Only read: the tools refuse changes and the kernel lock too.
  Read,
}

impl FolderAccess {
  /// `rw` or `ro`, for the status line.
  pub fn short(self) -> &'static str {
    match self {
      FolderAccess::Write => "rw",
      FolderAccess::Read => "ro",
    }
  }
}

/// One folder of a session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
  /// What the model calls it: the first part of its paths.
  pub name: String,
  /// The folder, canonical once checked.
  pub path: PathBuf,
  #[serde(default)]
  pub access: FolderAccess,
}

impl Folder {
  pub fn writable(&self) -> bool {
    self.access == FolderAccess::Write
  }
}

/// The folders of a session. The first one is the *primary* folder: the
/// root of a session with one folder, where the project's own config
/// (`.chook/config.toml`) and the helpers' workspace records are found.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folders {
  /// The named project, when the session opened one.
  #[serde(default)]
  pub project: Option<String>,
  pub list: Vec<Folder>,
}

impl Folders {
  /// A session in one folder, named after it.
  pub fn single(root: &Path) -> Folders {
    Folders {
      project: None,
      list: vec![Folder {
        name: default_name(root),
        path: root.to_path_buf(),
        access: FolderAccess::Write,
      }],
    }
  }

  /// More than one folder: paths start with the folder's name.
  pub fn multi(&self) -> bool {
    self.list.len() > 1
  }

  /// The primary folder.
  pub fn primary(&self) -> Option<&Folder> {
    self.list.first()
  }

  /// The folder named `name`.
  pub fn get(&self, name: &str) -> Option<&Folder> {
    self.list.iter().find(|f| f.name == name)
  }

  /// `api (rw) · web (rw) · notes (ro)`.
  pub fn summary(&self) -> String {
    self
      .list
      .iter()
      .map(|f| format!("{} ({})", f.name, f.access.short()))
      .collect::<Vec<_>>()
      .join(" · ")
  }

  /// Adds `path` (absolute), named `name` or after the folder (made
  /// unique), the way the user means it when it lies in a folder of the
  /// session or holds some (folders never overlap):
  ///
  /// - the same folder again, or one inside a folder of the session:
  ///   reachable already, nothing changes ([`Addition::Reachable`]);
  ///   asked writable while that folder is read-only, the same folder
  ///   becomes writable, and a folder inside it is refused with how to
  ///   make the whole folder writable (a part of a read-only folder
  ///   cannot be writable on its own);
  /// - a folder that holds folders of the session takes their place,
  ///   with a note for each; refused when that would take away the
  ///   access to change files there (asked read-only), or replace the
  ///   folder a session without a named project was started in.
  ///
  /// Folders are compared as the disk names them where it can tell, as
  /// written elsewhere; [`Folders::checked`] does the other checks, at the
  /// start or restart. `via` says how the user adds folders, for the
  /// hints.
  pub fn adding(
    &self,
    path: &Path,
    access: FolderAccess,
    name: Option<&str>,
    via: Via,
  ) -> Result<Addition> {
    if !path.is_absolute() {
      bail!("{} is not an absolute path", path.display());
    }
    let path = lexical(path);
    let shown = crate::config::tilde(&path);
    let key = compared(&path);
    let keys: Vec<PathBuf> =
      self.list.iter().map(|f| compared(&f.path)).collect();
    let described =
      |f: &Folder| format!("{} (`{}`)", crate::config::tilde(&f.path), f.name);
    // The same folder, or one inside a folder of the session.
    let outer = self
      .list
      .iter()
      .zip(&keys)
      .find(|(_, k)| crate::paths::below(&key, k).is_some());
    if let Some((f, k)) = outer {
      let same = crate::paths::below(&key, k)
        .is_some_and(|rest| rest.as_os_str().is_empty());
      let can = match f.access {
        FolderAccess::Write => "which chook can read and change",
        FolderAccess::Read => "which chook can only read",
      };
      if same {
        if access == FolderAccess::Write && !f.writable() {
          let mut next = self.clone();
          if let Some(g) = next.list.iter_mut().find(|g| g.name == f.name) {
            g.access = FolderAccess::Write;
          }
          return Ok(Addition::Changed {
            folders: next,
            notes: vec![format!(
              "{} was read-only; chook can now change files in it too",
              described(f)
            )],
          });
        }
        let stays = if access == FolderAccess::Read && f.writable() {
          " (it stays writable)"
        } else {
          ""
        };
        return Ok(Addition::Reachable(format!(
          "{shown} is already a folder of this session, `{}`, {can}{stays}; \
           nothing to add",
          f.name
        )));
      }
      if access == FolderAccess::Write && !f.writable() {
        bail!(
          "{shown} is inside {}, which chook can only read, and a part of \
           a read-only folder cannot be made writable on its own. To let \
           chook change files there, make the whole folder writable: {}",
          described(f),
          via.add(&f.path)
        );
      }
      return Ok(Addition::Reachable(format!(
        "{shown} is already inside {}, {can}; nothing to add",
        described(f)
      )));
    }
    // Folders of the session inside this one.
    let inner: Vec<usize> = keys
      .iter()
      .enumerate()
      .filter(|(_, k)| crate::paths::below(k, &key).is_some())
      .map(|(i, _)| i)
      .collect();
    if let Some(&first) = inner.first() {
      let names = inner
        .iter()
        .map(|&i| described(&self.list[i]))
        .collect::<Vec<_>>()
        .join(", ");
      if first == 0 && self.project.is_none() {
        bail!(
          "{shown} holds {names}, the folder chook was started in, which \
           stays the session's main folder. To work in all of {shown}, {}",
          via.start_in(&path)
        );
      }
      if access == FolderAccess::Read
        && let Some(&w) = inner.iter().find(|&&i| self.list[i].writable())
      {
        bail!(
          "{shown} holds {}, which chook can change; read-only, it would \
           take that away. To let chook change all of {shown}, add it \
           writable: {}",
          described(&self.list[w]),
          via.add(&path)
        );
      }
      let mut next = self.clone();
      let left: Vec<Folder> = self
        .list
        .iter()
        .enumerate()
        .filter(|(i, _)| !inner.contains(i))
        .map(|(_, f)| f.clone())
        .collect();
      let taken: Vec<&str> = left.iter().map(|f| f.name.as_str()).collect();
      let name = pick_name(name, &path, &taken)?;
      let mut notes = Vec::new();
      for &i in &inner {
        let f = &self.list[i];
        let rest = crate::paths::below(&keys[i], &key).unwrap_or_default();
        let at = Path::new(&name).join(rest);
        let mut line = format!(
          "{} is inside {shown}, which takes its place: its files are \
           now at {}",
          described(f),
          at.display()
        );
        if !f.writable() && access == FolderAccess::Write {
          line.push_str(" (it was read-only; chook can now change them)");
        }
        notes.push(line);
      }
      next.list = left;
      next.list.insert(first, Folder { name, path, access });
      return Ok(Addition::Changed {
        folders: next,
        notes,
      });
    }
    let taken: Vec<&str> = self.list.iter().map(|f| f.name.as_str()).collect();
    let name = pick_name(name, &path, &taken)?;
    let mut next = self.clone();
    next.list.push(Folder { name, path, access });
    Ok(Addition::Changed {
      folders: next,
      notes: Vec::new(),
    })
  }

  /// Leaves the folder `name` out for this session. The primary folder
  /// of a session without a named project is its root and stays.
  pub fn without(&self, name: &str) -> Result<Folders> {
    let Some(i) = self.list.iter().position(|f| f.name == name) else {
      bail!(
        "there is no folder named `{name}` (the folders: {})",
        self.names().join(", ")
      );
    };
    if self.list.len() == 1 {
      bail!("`{name}` is the only folder of the session");
    }
    if i == 0 && self.project.is_none() {
      bail!(
        "`{name}` is the folder chook was started in; start chook in \
         another folder instead"
      );
    }
    let mut next = self.clone();
    next.list.remove(i);
    Ok(next)
  }

  pub fn names(&self) -> Vec<String> {
    self.list.iter().map(|f| f.name.clone()).collect()
  }

  /// Checks every folder (see the module docs) and makes its path
  /// canonical. `lenient_primary`: the primary folder is the folder the
  /// session was started in, which (as without other folders) only has to
  /// exist.
  pub fn checked(
    &self,
    guard: &Guard,
    lenient_primary: bool,
  ) -> Result<Folders> {
    if self.list.is_empty() {
      bail!("the session has no folder");
    }
    if let Some(p) = &self.project {
      validate_project_name(p)?;
    }
    let mut out: Vec<Folder> = Vec::new();
    for (i, f) in self.list.iter().enumerate() {
      validate_folder_name(&f.name)?;
      if let Some(o) = out.iter().find(|o| o.name.eq_ignore_ascii_case(&f.name))
      {
        bail!(
          "two folders are called `{}` ({} and {})",
          f.name,
          o.path.display(),
          f.path.display()
        );
      }
      let path = if i == 0 && lenient_primary {
        let canonical = crate::paths::canonical(&f.path)
          .with_context(|| format!("cannot use {}", f.path.display()))?;
        if !canonical.is_dir() {
          bail!("{} is not a folder", f.path.display());
        }
        canonical
      } else {
        guard.check(&f.path)?
      };
      if let Some(o) = out
        .iter()
        .find(|o| o.path.starts_with(&path) || path.starts_with(&o.path))
      {
        bail!(
          "the folders `{}` ({}) and `{}` ({}) overlap: one lies inside \
           the other (leave out the inner one; the outer one covers it)",
          o.name,
          o.path.display(),
          f.name,
          path.display()
        );
      }
      out.push(Folder {
        name: f.name.clone(),
        path,
        access: f.access,
      });
    }
    Ok(Folders {
      project: self.project.clone(),
      list: out,
    })
  }
}

/// What adding a folder comes to (see [`Folders::adding`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Addition {
  /// The folders from now on, and what to tell the user about them (a
  /// folder the new one took the place of, one that became writable).
  Changed {
    folders: Folders,
    notes: Vec<String>,
  },
  /// The folder can be reached already; nothing changes. Says so.
  Reachable(String),
}

/// How the user adds folders, for the hints of [`Folders::adding`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Via<'a> {
  /// In a chat (`/add-dir`, the desktop app's folders).
  Chat,
  /// On the command line, at the start (`--add-dir`).
  CommandLine,
  /// To the project named so (`chook project add`).
  Project(&'a str),
}

impl Via<'_> {
  /// How to add `path` writable.
  fn add(self, path: &Path) -> String {
    let path = crate::config::tilde(path);
    match self {
      Via::Chat => format!("add {path} itself, writable (/add-dir {path})"),
      Via::CommandLine => format!("start chook with --add-dir {path}"),
      Via::Project(name) => format!("chook project add {name} {path}"),
    }
  }

  /// How to work in `path` as the main folder.
  fn start_in(self, path: &Path) -> String {
    let path = crate::config::tilde(path);
    match self {
      Via::Chat => format!("leave and start chook there: chook --root {path}"),
      _ => format!("start chook there: chook --root {path}"),
    }
  }
}

/// `path` as folders are compared: as the disk names it where it can
/// tell (a locked session may not look everywhere), else as written.
fn compared(path: &Path) -> PathBuf {
  crate::paths::canonical(path).unwrap_or_else(|_| lexical(path))
}

/// The name of a folder added at `path`: `name` when free, else the
/// folder's own name made unique among `taken`.
fn pick_name(
  name: Option<&str>,
  path: &Path,
  taken: &[&str],
) -> Result<String> {
  match name {
    Some(n) => {
      validate_folder_name(n)?;
      if taken.iter().any(|t| t.eq_ignore_ascii_case(n)) {
        bail!("there is a folder named `{n}` already");
      }
      Ok(n.to_string())
    }
    None => Ok(unique_name(&default_name(path), taken)),
  }
}

/// The places a folder may not be or hold: chook's config file, its key
/// folder and the project definitions; and the home folder itself.
#[derive(Debug, Clone, Default)]
pub struct Guard {
  pub home: Option<PathBuf>,
  pub own: Vec<PathBuf>,
}

impl Guard {
  /// The guard for this user: their home folder and chook's config.
  pub fn system() -> Guard {
    let own = crate::config::config_path()
      .into_iter()
      .flat_map(|p| {
        let dir = p.parent().map(Path::to_path_buf).unwrap_or_default();
        [p, dir.join("keys"), dir.join(DIR)]
      })
      .map(|p| canonical_or_parent(&p))
      .collect();
    Guard {
      home: crate::paths::home_dir()
        .map(|h| crate::paths::canonical(&h).unwrap_or(h)),
      own,
    }
  }

  /// The canonical form of `path`, or why it cannot be a folder of a
  /// session.
  pub fn check(&self, path: &Path) -> Result<PathBuf> {
    let shown = crate::config::tilde(path);
    let canonical = crate::paths::canonical(path)
      .map_err(|e| anyhow!("{shown} cannot be used: {e}"))?;
    if !canonical.is_dir() {
      bail!("{shown} is not a folder");
    }
    if canonical.parent().is_none() {
      bail!("{shown} is the whole file system");
    }
    if self.home.as_deref() == Some(canonical.as_path()) {
      bail!("{shown} is your whole home folder; name a folder in it");
    }
    if let Some(own) = self
      .own
      .iter()
      .find(|o| o.starts_with(&canonical) || canonical.starts_with(o))
    {
      bail!(
        "{shown} would include {}, chook's own config, keys or projects",
        crate::config::tilde(own)
      );
    }
    Ok(canonical)
  }
}

fn canonical_or_parent(p: &Path) -> PathBuf {
  crate::paths::canonical(p).unwrap_or_else(|_| {
    match (p.parent().map(crate::paths::canonical), p.file_name()) {
      (Some(Ok(dir)), Some(name)) => dir.join(name),
      _ => crate::paths::long(p),
    }
  })
}

/// `path` with a leading `~/` (also `~\\` on Windows) for the home folder.
pub fn expand(path: &str) -> PathBuf {
  let rest = path
    .strip_prefix("~/")
    .or_else(|| path.strip_prefix("~\\").filter(|_| cfg!(windows)));
  match (rest, home_dir()) {
    // Part by part, so that Windows gets its own separators.
    (Some(rest), Some(home)) => rest
      .split(|c| c == '/' || (cfg!(windows) && c == '\\'))
      .filter(|p| !p.is_empty())
      .fold(home, |acc, p| acc.join(p)),
    _ => PathBuf::from(path),
  }
}

/// The home folder. In a Windows AppContainer the profile folder
/// cannot be looked up, so the environment says it there.
fn home_dir() -> Option<PathBuf> {
  crate::paths::home_dir().or_else(|| {
    ["USERPROFILE", "HOME"]
      .iter()
      .filter_map(std::env::var_os)
      .map(PathBuf::from)
      .find(|p| p.is_absolute())
  })
}

/// `.` and `..` resolved without the file system.
fn lexical(path: &Path) -> PathBuf {
  use std::path::Component;
  let mut out = PathBuf::new();
  for c in path.components() {
    match c {
      Component::CurDir => {}
      Component::ParentDir => {
        out.pop();
      }
      other => out.push(other.as_os_str()),
    }
  }
  out
}

// Names.

/// A folder's default name: its own name, with characters other than
/// letters, digits, `.`, `_` and `-` made `-`.
pub fn default_name(path: &Path) -> String {
  let raw = path
    .file_name()
    .map(|n| n.to_string_lossy().into_owned())
    .unwrap_or_default();
  let mut name: String = raw
    .chars()
    .map(|c| {
      if c.is_ascii_alphanumeric() || "._-".contains(c) {
        c
      } else {
        '-'
      }
    })
    .collect();
  name = name.trim_start_matches(['.', '-']).to_string();
  name.truncate(MAX_NAME);
  if name.is_empty() {
    "folder".to_string()
  } else {
    name
  }
}

/// `base`, or `base-2`, `base-3`, ... when it is taken (in any case).
pub fn unique_name(base: &str, taken: &[&str]) -> String {
  let free = |n: &str| !taken.iter().any(|t| t.eq_ignore_ascii_case(n));
  if free(base) {
    return base.to_string();
  }
  (2..)
    .map(|i| format!("{base}-{i}"))
    .find(|n| free(n))
    .unwrap_or_else(|| base.to_string())
}

fn valid_name(name: &str) -> bool {
  !name.is_empty()
    && name.len() <= MAX_NAME
    && name.starts_with(|c: char| c.is_ascii_alphanumeric())
    && name
      .chars()
      .all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

/// Checks a folder's name: ASCII letters, digits, `.`, `_` and `-`,
/// starting with a letter or digit, at most 64 characters. So a name is
/// always exactly one path component, never `.`, `..` or a path.
pub fn validate_folder_name(name: &str) -> Result<()> {
  if !valid_name(name) {
    bail!(
      "`{}` is not a valid folder name (letters, digits, `.`, `_` and `-`, \
       starting with a letter or digit, at most {MAX_NAME} characters)",
      name.chars().take(80).collect::<String>()
    );
  }
  Ok(())
}

/// Checks a project's name, which is also its file name.
pub fn validate_project_name(name: &str) -> Result<()> {
  if !valid_name(name) {
    bail!(
      "`{}` is not a valid project name (letters, digits, `.`, `_` and \
       `-`, starting with a letter or digit, at most {MAX_NAME} characters)",
      name.chars().take(80).collect::<String>()
    );
  }
  Ok(())
}

// Project files.

/// One entry of `folders` in a project file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct FolderEntry {
  path: String,
  #[serde(default)]
  name: Option<String>,
  #[serde(default)]
  access: Option<FolderAccess>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct ProjectToml {
  #[serde(default)]
  folders: Vec<FolderEntry>,
  #[serde(default)]
  model: Option<String>,
  #[serde(default)]
  mode: Option<Mode>,
  #[serde(default)]
  order: Vec<String>,
}

/// A project definition, read.
#[derive(Debug, Clone, PartialEq)]
pub struct Project {
  pub name: String,
  pub file: PathBuf,
  /// As written, `~` expanded; not checked yet (see [`Folders::checked`]).
  pub folders: Folders,
  /// The model of the project's sessions, unless `-m` names one.
  pub model: Option<String>,
  /// Their permission mode, unless a flag sets one.
  pub mode: Option<Mode>,
  /// Folder names whose helpers' work is merged first, in this order.
  pub order: Vec<String>,
}

/// `<config dir>/projects`, next to the config file.
pub fn projects_dir() -> Option<PathBuf> {
  crate::config::config_path().and_then(|p| p.parent().map(|d| d.join(DIR)))
}

/// The file of project `name` in `dir`.
pub fn file_of(dir: &Path, name: &str) -> Result<PathBuf> {
  validate_project_name(name)?;
  Ok(dir.join(format!("{name}.toml")))
}

/// Parses a project file's text.
pub fn parse(name: &str, file: &Path, text: &str) -> Result<Project> {
  let at = |e: &dyn std::fmt::Display| anyhow!("{}: {e}", file.display());
  let parsed: ProjectToml = toml::from_str(text).map_err(|e| {
    let line = e
      .span()
      .map(|s| format!("line {}: ", text[..s.start].matches('\n').count() + 1))
      .unwrap_or_default();
    at(&format!("{line}{}", e.message().trim()))
  })?;
  if parsed.folders.is_empty() {
    return Err(at(&"`folders` names no folder"));
  }
  let mut folders = Folders {
    project: Some(name.to_string()),
    list: Vec::new(),
  };
  for entry in &parsed.folders {
    let given = entry.path.trim();
    let path = expand(given);
    if !path.is_absolute() {
      return Err(at(&format!(
        "folder `{given}` must be an absolute path or start with ~/"
      )));
    }
    let taken: Vec<&str> =
      folders.list.iter().map(|f| f.name.as_str()).collect();
    let name = match &entry.name {
      Some(n) => {
        validate_folder_name(n).map_err(|e| at(&e))?;
        if taken.iter().any(|t| t.eq_ignore_ascii_case(n)) {
          return Err(at(&format!("two folders are called `{n}`")));
        }
        n.clone()
      }
      None => {
        let n = default_name(&path);
        if taken.iter().any(|t| t.eq_ignore_ascii_case(&n)) {
          return Err(at(&format!(
            "two folders would be called `{n}`; give one a `name`"
          )));
        }
        n
      }
    };
    folders.list.push(Folder {
      name,
      path,
      access: entry.access.unwrap_or_default(),
    });
  }
  for o in &parsed.order {
    if folders.get(o).is_none() {
      return Err(at(&format!(
        "`order` names `{o}`, which is not one of the folders ({})",
        folders.names().join(", ")
      )));
    }
  }
  if let Some(m) = &parsed.model {
    crate::workspace::validate_model(m).map_err(|e| at(&e))?;
  }
  Ok(Project {
    name: name.to_string(),
    file: file.to_path_buf(),
    folders,
    model: parsed.model,
    mode: parsed.mode,
    order: parsed.order,
  })
}

/// Reads project `name` from `dir`.
pub fn load(dir: &Path, name: &str) -> Result<Project> {
  let file = file_of(dir, name)?;
  let text = match std::fs::read_to_string(&file) {
    Ok(t) => t,
    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
      let known = list(dir).unwrap_or_default();
      let hint = if known.is_empty() {
        "there are no projects yet; `chook project new NAME DIR...` makes \
         one"
          .to_string()
      } else {
        let names: Vec<&str> = known.iter().map(|p| p.name.as_str()).collect();
        format!("the projects: {}", names.join(", "))
      };
      bail!("there is no project `{name}` ({hint})");
    }
    Err(e) => {
      return Err(e).with_context(|| format!("cannot read {}", file.display()));
    }
  };
  parse(name, &file, &text)
}

/// Every project in `dir`, by name. Files that cannot be read are left
/// out; [`load`] says what is wrong with one.
pub fn list(dir: &Path) -> Result<Vec<Project>> {
  let entries = match std::fs::read_dir(dir) {
    Ok(e) => e,
    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
      return Ok(Vec::new());
    }
    Err(e) => {
      return Err(e).with_context(|| format!("cannot read {}", dir.display()));
    }
  };
  let mut out: Vec<Project> = entries
    .flatten()
    .filter_map(|e| {
      let path = e.path();
      let name = path.file_stem()?.to_string_lossy().into_owned();
      (path.extension()? == "toml" && valid_name(&name))
        .then(|| load(dir, &name).ok())
        .flatten()
    })
    .collect();
  out.sort_by(|a, b| a.name.cmp(&b.name));
  Ok(out)
}

/// A path as a project file keeps it: `~/...` below the home folder,
/// with `/` separators, else as it is.
fn stored_path(path: &Path) -> String {
  if let Some(home) = crate::paths::home_dir() {
    let home = crate::paths::canonical(&home).unwrap_or(home);
    if let Ok(rest) = path.strip_prefix(&home)
      && rest.components().next().is_some()
    {
      let parts: Vec<String> = rest
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
      return format!("~/{}", parts.join("/"));
    }
  }
  path.display().to_string()
}

fn inline_entry(f: &Folder) -> toml_edit::InlineTable {
  let mut t = toml_edit::InlineTable::new();
  t.insert("path", stored_path(&f.path).into());
  t.insert("name", f.name.clone().into());
  t.insert(
    "access",
    match f.access {
      FolderAccess::Write => "write",
      FolderAccess::Read => "read",
    }
    .into(),
  );
  t
}

/// Writes `doc` to `file` through a temporary file, after checking that
/// it still parses as a project.
fn write_doc(
  name: &str,
  file: &Path,
  doc: &toml_edit::DocumentMut,
) -> Result<()> {
  let text = doc.to_string();
  parse(name, file, &text).map_err(|e| {
    anyhow!("the project would be invalid ({e:#}); not written")
  })?;
  if let Some(dir) = file.parent() {
    std::fs::create_dir_all(dir)
      .with_context(|| format!("cannot create {}", dir.display()))?;
  }
  // Not sealed one by one (as the config file is): on Windows the
  // sandbox seals the whole folder and grants it reading, which a sealed
  // file would not inherit, so a locked session could not read its own
  // project.
  crate::scratch::atomic_write(file, text.as_bytes())
    .with_context(|| format!("cannot write {}", file.display()))
}

/// Sets the `folders` array of `doc` to `list`, one folder per line.
fn set_folders(doc: &mut toml_edit::DocumentMut, list: &[Folder]) {
  let mut array = toml_edit::Array::new();
  for f in list {
    let mut value = toml_edit::Value::InlineTable(inline_entry(f));
    value.decor_mut().set_prefix("\n  ");
    array.push_formatted(value);
  }
  array.set_trailing_comma(true);
  array.set_trailing("\n");
  doc.remove("folders");
  doc.insert("folders", toml_edit::Item::Value(array.into()));
}

/// `chook project new`: a project of `folders` (checked) in `dir`, and
/// what to tell about them (a folder inside another one given, see
/// [`Folders::adding`]).
pub fn create(
  dir: &Path,
  name: &str,
  folders: &[(PathBuf, FolderAccess)],
  guard: &Guard,
) -> Result<(Project, Vec<String>)> {
  let file = file_of(dir, name)?;
  if file.exists() {
    bail!(
      "there is a project `{name}` already ({}); `chook project add` adds \
       folders to it",
      file.display()
    );
  }
  if folders.is_empty() {
    bail!("name at least one folder for the project");
  }
  let mut set = Folders {
    project: Some(name.to_string()),
    list: Vec::new(),
  };
  let mut notes = Vec::new();
  for (path, access) in folders {
    let path = std::path::absolute(path)
      .with_context(|| format!("cannot use {}", path.display()))?;
    let base = default_name(&path);
    // What may not be a folder at all says so first.
    guard.check(&path)?;
    let addition = set.adding(&path, *access, None, Via::Project(name))?;
    match addition {
      Addition::Changed { folders, notes: n } => {
        // Named otherwise than after itself: another folder has its name.
        if new_folder(&set, &folders).is_some_and(|f| f.name != base) {
          bail!(
            "two folders would be called `{base}`; add the second with \
             `chook project add {name} DIR --name OTHER`"
          );
        }
        set = folders;
        notes.extend(n);
      }
      Addition::Reachable(n) => notes.push(n),
    }
  }
  let set = set.checked(guard, false)?;
  let mut doc = toml_edit::DocumentMut::new();
  doc.decor_mut().set_prefix(format!(
    "# chook project `{name}`: its folders, each with the name the model \
     sees\n# and whether it may change files there (access = \"write\" or \
     \"read\").\n# Optional: model = \"...\", mode = \"ask\", order = \
     [\"<folder>\", ...]\n# (the order helpers' work is merged in). See \
     docs/projects.md.\n"
  ));
  set_folders(&mut doc, &set.list);
  write_doc(name, &file, &doc)?;
  Ok((load(dir, name)?, notes))
}

/// The project's file as a document, and the project.
fn open_doc(
  dir: &Path,
  name: &str,
) -> Result<(Project, toml_edit::DocumentMut)> {
  let project = load(dir, name)?;
  let text = std::fs::read_to_string(&project.file)
    .with_context(|| format!("cannot read {}", project.file.display()))?;
  let doc: toml_edit::DocumentMut = text
    .parse()
    .map_err(|e| anyhow!("{}: {e}", project.file.display()))?;
  Ok((project, doc))
}

/// The folder of `after` that `before` does not have.
fn new_folder<'a>(before: &Folders, after: &'a Folders) -> Option<&'a Folder> {
  after.list.iter().find(|f| {
    !before
      .list
      .iter()
      .any(|g| g.name == f.name && g.path == f.path)
  })
}

/// `chook project add`: adds a folder to project `name` (see
/// [`Folders::adding`]); returns the project and what to tell about it.
/// A folder the project reaches already leaves the file as it is.
pub fn add(
  dir: &Path,
  name: &str,
  path: &Path,
  access: FolderAccess,
  folder_name: Option<&str>,
  guard: &Guard,
) -> Result<(Project, Vec<String>)> {
  let (project, mut doc) = open_doc(dir, name)?;
  let path = std::path::absolute(path)
    .with_context(|| format!("cannot use {}", path.display()))?;
  // What may not be a folder at all says so first.
  guard.check(&path)?;
  let (next, notes) = match project.folders.adding(
    &path,
    access,
    folder_name,
    Via::Project(name),
  )? {
    Addition::Changed { folders, notes } => (folders, notes),
    Addition::Reachable(note) => return Ok((project, vec![note])),
  };
  // Named otherwise than after itself: another folder has its name.
  let base = default_name(&path);
  if folder_name.is_none()
    && new_folder(&project.folders, &next).is_some_and(|f| f.name != base)
  {
    bail!(
      "the project has a folder named `{base}` already; give this one \
       another name with --name"
    );
  }
  let next = next.checked(guard, false)?;
  set_folders(&mut doc, &next.list);
  // The folders the new one took the place of leave the merge order.
  if let Some(order) = doc.get_mut("order").and_then(|o| o.as_array_mut()) {
    order.retain(|v| v.as_str().is_some_and(|n| next.get(n).is_some()));
  }
  write_doc(name, &project.file, &doc)?;
  Ok((load(dir, name)?, notes))
}

/// `chook project rm`: removes a folder (by name or path) from project
/// `name`; a project keeps at least one folder.
pub fn remove(dir: &Path, name: &str, which: &str) -> Result<Project> {
  let (project, mut doc) = open_doc(dir, name)?;
  let by_path = std::path::absolute(which).ok().map(|p| lexical(&p));
  let found = project.folders.list.iter().find(|f| {
    f.name == which
      || by_path.as_ref().is_some_and(|p| {
        *p == lexical(&f.path)
          || crate::paths::canonical(p).ok()
            == crate::paths::canonical(&f.path).ok()
      })
  });
  let Some(found) = found else {
    bail!(
      "project `{name}` has no folder `{which}` (its folders: {})",
      project.folders.names().join(", ")
    );
  };
  if project.folders.list.len() == 1 {
    bail!(
      "`{}` is the only folder of project `{name}`; delete {} to remove \
       the project",
      found.name,
      project.file.display()
    );
  }
  let removed = found.name.clone();
  let list: Vec<Folder> = project
    .folders
    .list
    .iter()
    .filter(|f| f.name != removed)
    .cloned()
    .collect();
  set_folders(&mut doc, &list);
  if let Some(order) = doc.get_mut("order").and_then(|o| o.as_array_mut()) {
    order.retain(|v| v.as_str() != Some(removed.as_str()));
  }
  write_doc(name, &project.file, &doc)?;
  load(dir, name)
}

// The restart of a session with other folders.

/// What a restarted session takes over from the one before (see
/// [`RESTART_ENV`]).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Restart {
  /// The conversation to go on with; none when it was still empty.
  #[serde(default)]
  pub resume: Option<String>,
  /// The session's folders from now on; none: those of the command line.
  #[serde(default)]
  pub folders: Option<Folders>,
  /// The mode the session was in (`yolo`, ...): a restart keeps it, as a
  /// `--mode` would. None: the settings decide.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub mode: Option<String>,
  /// What the session changed of its commands' sandbox (`sandbox/set`):
  /// a restart keeps it, as far as the project's file allows.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub run: Option<crate::run::SessionRun>,
  /// The provider the session switched to (`provider/set`): a restart
  /// goes on with it, whatever the command line says.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub provider: Option<String>,
  /// The model the session used: a restart keeps it.
  #[serde(default, skip_serializing_if = "Option::is_none")]
  pub model: Option<String>,
  /// What the restarted session tells first, with its other notes: what
  /// became of the folders, or why they are the ones before (the
  /// launcher writes nothing on the terminal itself, which the full
  /// screen owns).
  #[serde(default, skip_serializing_if = "Vec::is_empty")]
  pub notices: Vec<String>,
}

impl Restart {
  /// The value of [`RESTART_ENV`].
  pub fn to_env(&self) -> String {
    serde_json::to_string(self).unwrap_or_default()
  }

  pub fn from_env(text: &str) -> Result<Restart> {
    serde_json::from_str(text)
      .map_err(|e| anyhow!("{RESTART_ENV} is not a valid restart: {e}"))
  }

  /// The folders, checked: a session without a named project keeps the
  /// lenient check of the folder it was started in.
  pub fn checked(&self, guard: &Guard) -> Result<Option<Folders>> {
    self
      .folders
      .as_ref()
      .map(|f| f.checked(guard, f.project.is_none()))
      .transpose()
  }
}

// The project's identity for the memory.

/// Sessions of named projects in this process: their primary folder
/// (canonical) and name.
static NAMED: Mutex<Vec<(PathBuf, String)>> = Mutex::new(Vec::new());

/// Records that the session with primary folder `primary` belongs to the
/// named project `name`, so that the memory keeps its project knowledge
/// under the project rather than under the folder ([`memory_key`]).
pub fn register_named(primary: &Path, name: &str) {
  let primary =
    crate::paths::canonical(primary).unwrap_or_else(|_| primary.to_path_buf());
  if let Ok(mut named) = NAMED.lock()
    && !named.iter().any(|(p, n)| *p == primary && n == name)
  {
    named.push((primary, name.to_string()));
  }
}

/// The named project whose primary folder is `root`, if this process
/// opened one.
pub fn named_project(root: &Path) -> Option<String> {
  let root =
    crate::paths::canonical(root).unwrap_or_else(|_| root.to_path_buf());
  let named = NAMED.lock().ok()?;
  named
    .iter()
    .find(|(p, _)| *p == root)
    .map(|(_, n)| n.clone())
}

/// The key of the memory's project region for the project at `root`
/// when it is a named project (`project:<name>`); `None` keeps the
/// memory's own key (the git remote, else the folder). Sessions with
/// folders added ad hoc (`--add-dir`) keep the root folder's project.
pub fn memory_key(root: &Path) -> Option<String> {
  named_project(root).map(|n| format!("project:{n}"))
}

#[cfg(test)]
#[path = "projects/tests.rs"]
mod tests;
