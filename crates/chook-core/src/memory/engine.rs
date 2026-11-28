//! [`Memory`]: the operations on facts, with validation, access checks and
//! region visibility. Storage is behind [`MemoryStore`]; ranking is in
//! [`super::recall`], the tools in [`super::tools`].

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

use anyhow::{Context as _, Result, anyhow, bail};
use regex::Regex;

use super::project::{canonical, project_key, project_name, workspace_key};
use super::recall::{self, looks_like_path};
use super::secrets;
use super::sqlite::SqliteStore;
use super::store::{
  EdgeRow, FactId, FactRow, MemoryStore, Origin, RegionId, RegionRow,
  StoreStats,
};
use super::types::{
  Context, Entity, EntityKind, Kind, MemoryAccess, ProjectRef, RegionKind,
  RegionSet, Rel, WorkspaceRef,
};

/// The folder inside chook's data folder that holds the memory.
pub const DIR_NAME: &str = "memory";
/// The database file in that folder.
pub const DB_FILE: &str = "memory.db";
/// Overrides the memory folder; the supervisor sets it for helpers, whose
/// own data folder is inside their workspace.
pub const DIR_ENV: &str = "CHOOK_MEMORY_DIR";

pub const MAX_NAME: usize = 64;
pub const MAX_DESCRIPTION: usize = 200;
pub const MAX_BODY: usize = 8 * 1024;

/// The memory folder for chook's data folder, honouring [`DIR_ENV`].
pub fn dir(data_dir: &Path) -> PathBuf {
  match std::env::var_os(DIR_ENV).filter(|d| !d.is_empty()) {
    Some(dir) => PathBuf::from(dir),
    None => data_dir.join(DIR_NAME),
  }
}

/// A fact with the region it lives in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fact {
  pub row: FactRow,
  pub region: RegionKind,
  /// `global`, `project chook`, `workspace chook-fix-readme`.
  pub region_label: String,
}

impl Deref for Fact {
  type Target = FactRow;
  fn deref(&self) -> &FactRow {
    &self.row
  }
}

/// What `remember` stores. Only `name` and `description` are required.
#[derive(Debug, Clone, Default)]
pub struct RememberInput {
  /// Kebab-case, unique per region: `prefers-short-answers`.
  pub name: String,
  /// One line that says when the fact is relevant.
  pub description: String,
  /// Markdown; `[[other-name]]` links to another fact.
  pub body: String,
  /// Default: `note` for a new fact, unchanged for an update.
  pub kind: Option<Kind>,
  /// 0 to 3; default 1 for a new fact, unchanged for an update.
  pub importance: Option<u8>,
  /// Default: the workspace when in one, else the project, else global.
  pub region: Option<RegionKind>,
  /// Entities the fact is about (`file:src/agent.rs`, `tool:cargo`).
  /// `None` keeps those of an update; file paths in the text are found
  /// automatically.
  pub about: Option<Vec<String>>,
  /// Who wrote it; default: the handle's source.
  pub source: Option<String>,
  /// For imports: keep these times instead of now.
  pub created_at: Option<i64>,
  pub updated_at: Option<i64>,
}

/// What `remember` did.
#[derive(Debug, Clone)]
pub struct Remembered {
  pub fact: Fact,
  /// False when an existing fact of that name was updated.
  pub created: bool,
  /// Names the body links to that exist.
  pub links: Vec<String>,
  /// Names the body links to that do not exist (yet).
  pub dangling: Vec<String>,
  /// The same name in other visible regions.
  pub also_in: Vec<String>,
  /// Existing facts that look much like this new one (name, description);
  /// only filled for a `remember` outside [`Memory::batch`].
  pub similar: Vec<(String, String)>,
}

/// Everything about one fact, for `memory_get` and the `/memory` view.
#[derive(Debug, Clone)]
pub struct FactDetails {
  pub fact: Fact,
  /// `(rel, target)` for edges from this fact.
  pub links_out: Vec<(Rel, String)>,
  /// `(rel, source)` for edges to this fact.
  pub links_in: Vec<(Rel, String)>,
  pub about: Vec<Entity>,
  pub dangling: Vec<String>,
  /// The fact that replaced this one, with the reason.
  pub superseded_by: Option<(String, Option<String>)>,
}

/// What [`Memory::edit`] changes; `None` keeps a field.
#[derive(Debug, Clone, Default)]
pub struct FactEdit {
  pub description: Option<String>,
  pub body: Option<String>,
  pub kind: Option<Kind>,
  pub importance: Option<u8>,
}

/// Where `promote` moves workspace facts.
#[derive(Debug, Clone)]
pub enum PromoteTo {
  Global,
  /// A project of the workspace; `None` when it belongs to exactly one.
  Project(Option<ProjectRef>),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PromoteReport {
  pub moved: Vec<String>,
  /// Names already taken in the target region, with that fact's region.
  pub conflicts: Vec<String>,
  pub missing: Vec<String>,
}

/// Counts for `/memory` and `--memory stats`.
#[derive(Debug, Clone)]
pub struct Stats {
  pub store: StoreStats,
  /// Facts this handle sees, per region label.
  pub visible: Vec<(String, usize)>,
  pub path: Option<PathBuf>,
}

impl fmt::Display for Stats {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    let s = &self.store;
    if let Some(path) = &self.path {
      writeln!(f, "memory: {}", path.display())?;
    }
    writeln!(
      f,
      "{} facts ({} superseded), {} links, {} dangling links, {} entities",
      s.facts, s.superseded, s.edges, s.dangling, s.entities
    )?;
    let kinds: Vec<String> = s
      .by_kind
      .iter()
      .filter(|(_, n)| *n > 0)
      .map(|(k, n)| format!("{k} {n}"))
      .collect();
    if !kinds.is_empty() {
      writeln!(f, "kinds: {}", kinds.join(", "))?;
    }
    let regions: Vec<String> = s
      .regions
      .iter()
      .filter(|(_, n)| *n > 0)
      .map(|(k, n)| format!("{k} {n}"))
      .collect();
    writeln!(f, "regions: {}", regions.join(", "))?;
    for (label, n) in &self.visible {
      writeln!(f, "  {label}: {n} facts")?;
    }
    write!(
      f,
      "schema version {}, {} KiB on disk",
      s.schema_version,
      s.bytes.div_ceil(1024)
    )
  }
}

/// The regions a handle sees.
#[derive(Debug, Clone, Default)]
pub(super) struct View {
  /// Every region in the database (export, import, `--memory`).
  pub all: bool,
  pub global: Option<RegionRow>,
  /// The session's own project first.
  pub projects: Vec<RegionRow>,
  pub workspace: Option<RegionRow>,
  pub session: Option<RegionRow>,
}

/// A memory handle: one database, seen from one context, with one access.
/// Not `Sync`; share it behind a `Mutex`.
pub struct Memory {
  pub(super) store: Box<dyn MemoryStore>,
  pub(super) access: MemoryAccess,
  pub(super) view: View,
  pub(super) source: String,
  path: Option<PathBuf>,
  depth: usize,
  clock: Option<i64>,
}

static NAME: LazyLock<Regex> =
  LazyLock::new(|| Regex::new(r"^[a-z0-9]+(?:-[a-z0-9]+)*$").expect("name"));
static LINK: LazyLock<Regex> =
  LazyLock::new(|| Regex::new(r"\[\[([^\[\]\n]{1,100})\]\]").expect("link"));

/// Turns any text into a valid name: `User prefers X!` → `user-prefers-x`.
pub fn slugify(text: &str) -> String {
  let mut out = String::new();
  for c in text.chars().flat_map(char::to_lowercase) {
    if c.is_ascii_alphanumeric() {
      out.push(c);
    } else if !out.ends_with('-') && !out.is_empty() {
      out.push('-');
    }
  }
  let out = out.trim_end_matches('-');
  let mut cut: String = out.chars().take(MAX_NAME).collect();
  while cut.ends_with('-') {
    cut.pop();
  }
  cut
}

pub fn validate_name(name: &str) -> Result<()> {
  if name.len() > MAX_NAME || !NAME.is_match(name) {
    let suggestion = slugify(name);
    if suggestion.is_empty() {
      bail!(
        "`{name}` is not a valid memory name: use lower-case words joined \
         by `-`, at most {MAX_NAME} characters"
      );
    }
    bail!(
      "`{name}` is not a valid memory name: use lower-case words joined by \
       `-`, at most {MAX_NAME} characters, e.g. `{suggestion}`"
    );
  }
  Ok(())
}

fn check_secret(field: &str, text: &str) -> Result<()> {
  if let Some(hit) = secrets::find(text) {
    bail!(
      "refused: the {field} contains what looks like {} (starting `{}…`). \
       Memory must never hold secrets; record where the secret is kept \
       instead (e.g. `the key is in the system keyring`), never its value",
      hit.what,
      hit.start
    );
  }
  Ok(())
}

/// `region/name` or `name`.
pub(super) fn split_ref(text: &str) -> (Option<RegionKind>, &str) {
  let text = text.trim();
  if let Some((region, name)) = text.split_once('/')
    && let Ok(kind) = RegionKind::parse(region)
  {
    return (Some(kind), name.trim());
  }
  (None, text)
}

/// File paths mentioned in a text.
pub(super) fn paths_in(text: &str) -> Vec<String> {
  let mut out = BTreeSet::new();
  for word in
    text.split(|c: char| c.is_whitespace() || "`'\"()[]<>,;".contains(c))
  {
    let word = word.trim_end_matches(['.', ':', '!', '?']);
    if looks_like_path(word) {
      out.insert(Entity::new(EntityKind::File, word).key);
    }
  }
  out.into_iter().collect()
}

/// The `[[links]]` in a body, in order, without repeats.
pub(super) fn links_in(body: &str) -> Vec<String> {
  let mut out: Vec<String> = Vec::new();
  for caps in LINK.captures_iter(body) {
    let target = caps[1].trim();
    let (_, name) = split_ref(target);
    if NAME.is_match(name) && !out.iter().any(|t| t == target) {
      out.push(target.to_string());
    }
  }
  out
}

impl Memory {
  /// Opens the memory in `dir` (see [`dir`]) for a session in `ctx`.
  /// `source` is recorded on what this handle writes: `main`, or the
  /// helper's name.
  pub fn open(
    dir: &Path,
    ctx: &Context,
    access: MemoryAccess,
    source: &str,
  ) -> Result<Memory> {
    let read_only = access.write.is_empty();
    let path = dir.join(DB_FILE);
    let store = SqliteStore::open(&path, read_only)?;
    let mut memory = Memory::with_store(Box::new(store), ctx, access, source)?;
    memory.path = Some(path);
    Ok(memory)
  }

  /// A handle that sees every region, with full access: for export,
  /// import, statistics and maintenance, never for the model.
  pub fn open_admin(dir: &Path) -> Result<Memory> {
    let path = dir.join(DB_FILE);
    let store = SqliteStore::open(&path, false)?;
    let mut memory = Memory::with_store(
      Box::new(store),
      &Context::global(),
      MemoryAccess::main(),
      "user",
    )?;
    memory.view.all = true;
    memory.path = Some(path);
    Ok(memory)
  }

  /// Like [`Memory::open`], on any [`MemoryStore`].
  pub fn with_store(
    store: Box<dyn MemoryStore>,
    ctx: &Context,
    access: MemoryAccess,
    source: &str,
  ) -> Result<Memory> {
    let mut memory = Memory {
      store,
      access,
      view: View::default(),
      source: source.to_string(),
      path: None,
      depth: 0,
      clock: None,
    };
    memory.view = memory.resolve_view(ctx)?;
    if !memory.access.is_full() && !memory.store.is_read_only() {
      let writable: Vec<RegionId> = memory
        .view_regions()
        .iter()
        .filter(|r| memory.access.can_write(r.kind))
        .map(|r| r.id)
        .collect();
      memory.store.restrict_writes(Some(&writable))?;
    }
    Ok(memory)
  }

  pub fn access(&self) -> MemoryAccess {
    self.access
  }

  pub fn path(&self) -> Option<&Path> {
    self.path.as_deref()
  }

  /// For tests: a fixed "now" in seconds since the epoch.
  pub fn set_clock(&mut self, now: Option<i64>) {
    self.clock = now;
  }

  pub(super) fn now(&self) -> i64 {
    self.clock.unwrap_or_else(|| chrono::Utc::now().timestamp())
  }

  /// Runs `f` in a (nested) transaction; an error undoes what it wrote.
  pub fn batch<T>(
    &mut self,
    f: impl FnOnce(&mut Memory) -> Result<T>,
  ) -> Result<T> {
    let depth = self.depth;
    self.store.begin(depth)?;
    self.depth += 1;
    let result = f(self);
    self.depth -= 1;
    match result {
      Ok(value) => {
        self.store.commit(depth)?;
        Ok(value)
      }
      Err(e) => {
        self.store.rollback(depth);
        Err(e)
      }
    }
  }

  // ----- Regions -----

  fn resolve_view(&mut self, ctx: &Context) -> Result<View> {
    let create = !self.store.is_read_only();
    let now = self.now();
    let global = self.store.find_region(RegionKind::Global, "")?;
    let mut projects: Vec<RegionRow> = Vec::new();
    let add = |projects: &mut Vec<RegionRow>, row: RegionRow| {
      if !projects.iter().any(|p| p.id == row.id) {
        projects.push(row);
      }
    };
    if let Some(p) = &ctx.project
      && let Some(row) = self.resolve_project(p, create, now)?
    {
      add(&mut projects, row);
    }
    let mut workspace = None;
    if let Some(ws) = &ctx.workspace {
      let mut members = Vec::new();
      for p in &ws.projects {
        if let Some(row) = self.resolve_project(p, create, now)? {
          members.push(row.id);
          add(&mut projects, row);
        }
      }
      let key = workspace_key(ws);
      let mut row = self.store.find_region(RegionKind::Workspace, &key)?;
      if row.is_none() && create {
        let mut new = RegionRow {
          id: 0,
          kind: RegionKind::Workspace,
          key: key.clone(),
          name: ws.name.clone(),
          path: Some(canonical(&ws.dir).to_string_lossy().into_owned()),
          remote: None,
          created_at: now,
        };
        new.id = self.store.put_region(&new)?;
        row = Some(new);
      }
      if let Some(row) = &row {
        if create {
          self.store.add_workspace_projects(row.id, &members)?;
        }
        for id in self.store.workspace_projects(row.id)? {
          if let Some(p) = self.store.region(id)? {
            add(&mut projects, p);
          }
        }
      }
      workspace = row;
    }
    let mut session = None;
    if let Some(id) = &ctx.session {
      session = self.store.find_region(RegionKind::Session, id)?;
      if session.is_none() && create {
        let mut new = RegionRow {
          id: 0,
          kind: RegionKind::Session,
          key: id.clone(),
          name: id.clone(),
          path: None,
          remote: None,
          created_at: now,
        };
        new.id = self.store.put_region(&new)?;
        session = Some(new);
      }
    }
    Ok(View {
      all: false,
      global,
      projects,
      workspace,
      session,
    })
  }

  /// Finds (and, when `create`, adds or updates) a project's region: by
  /// its key, else by its folder (a repository that got or changed its
  /// remote keeps its memory).
  fn resolve_project(
    &mut self,
    p: &ProjectRef,
    create: bool,
    now: i64,
  ) -> Result<Option<RegionRow>> {
    let key = project_key(p);
    let path = canonical(&p.root).to_string_lossy().into_owned();
    let name = project_name(p);
    let found = match self.store.find_region(RegionKind::Project, &key)? {
      Some(row) => Some(row),
      None => self.store.find_project_by_path(&path)?,
    };
    match found {
      Some(mut row) => {
        let wanted = (key, name, Some(path), p.remote.clone());
        let have = (
          row.key.clone(),
          row.name.clone(),
          row.path.clone(),
          row.remote.clone(),
        );
        if create && wanted != have {
          (row.key, row.name, row.path, row.remote) = wanted;
          self.store.put_region(&row)?;
        }
        Ok(Some(row))
      }
      None if create => {
        let mut row = RegionRow {
          id: 0,
          kind: RegionKind::Project,
          key,
          name,
          path: Some(path),
          remote: p.remote.clone(),
          created_at: now,
        };
        row.id = self.store.put_region(&row)?;
        Ok(Some(row))
      }
      None => Ok(None),
    }
  }

  /// The regions of the view in priority order: workspace, session,
  /// projects, global. In an admin handle: every region, by the same order.
  pub(super) fn view_regions(&self) -> Vec<RegionRow> {
    if self.view.all {
      let mut all = self.store.regions().unwrap_or_default();
      all.sort_by_key(|r| (region_rank(r.kind), r.id));
      return all;
    }
    let v = &self.view;
    let mut out = Vec::new();
    out.extend(v.workspace.clone());
    out.extend(v.session.clone());
    out.extend(v.projects.iter().cloned());
    out.extend(v.global.clone());
    out
  }

  /// The regions this handle may read, limited to `filter`.
  pub(super) fn readable(&self, filter: RegionSet) -> Vec<RegionRow> {
    let set = self.access.read.intersect(filter);
    self
      .view_regions()
      .into_iter()
      .filter(|r| set.contains(r.kind))
      .collect()
  }

  pub(super) fn region_map(&self) -> HashMap<RegionId, RegionRow> {
    self
      .readable(RegionSet::ALL)
      .into_iter()
      .map(|r| (r.id, r))
      .collect()
  }

  pub(super) fn label(row: &RegionRow) -> String {
    match row.kind {
      RegionKind::Global => "global".to_string(),
      RegionKind::Session => "session".to_string(),
      kind => format!("{kind} {}", row.name),
    }
  }

  /// The kinds of region this handle can write to in its context.
  pub fn writable_regions(&self) -> RegionSet {
    let kinds: Vec<RegionKind> = self
      .view_regions()
      .iter()
      .map(|r| r.kind)
      .filter(|k| self.access.can_write(*k))
      .collect();
    RegionSet::of(&kinds)
  }

  /// The kinds of region this handle can read in its context.
  pub fn readable_regions(&self) -> RegionSet {
    let kinds: Vec<RegionKind> = self
      .readable(RegionSet::ALL)
      .iter()
      .map(|r| r.kind)
      .collect();
    RegionSet::of(&kinds)
  }

  /// The regions this handle sees, in priority order: kind, label, facts
  /// (superseded ones included), and whether it may write there.
  pub fn region_summary(
    &self,
  ) -> Result<Vec<(RegionKind, String, usize, bool)>> {
    let mut out = Vec::new();
    for r in self.readable(RegionSet::ALL) {
      let n = self.store.facts_in(&[r.id], true)?.len();
      out.push((r.kind, Memory::label(&r), n, self.can_write_region(&r)));
    }
    Ok(out)
  }

  /// Whether this handle runs in a workspace.
  pub fn in_workspace(&self) -> bool {
    self.view.workspace.is_some()
  }

  fn can_write_region(&self, row: &RegionRow) -> bool {
    self.access.can_write(row.kind)
      && (self.view.all || self.view_regions().iter().any(|r| r.id == row.id))
  }

  fn write_error(&self, row: &RegionRow) -> anyhow::Error {
    let allowed: Vec<&str> = self
      .writable_regions()
      .kinds()
      .iter()
      .map(|k| k.as_str())
      .collect();
    if allowed.is_empty() {
      anyhow!("this session may only read memories")
    } else {
      anyhow!(
        "this session may not change memories in {}; it may write: {}",
        Memory::label(row),
        allowed.join(", ")
      )
    }
  }

  /// The region a new fact goes to.
  pub(super) fn target_region(
    &self,
    wanted: Option<RegionKind>,
  ) -> Result<RegionRow> {
    let kind = match wanted {
      Some(kind) => kind,
      None => {
        let order = [
          RegionKind::Workspace,
          RegionKind::Project,
          RegionKind::Global,
        ];
        let writable = self.writable_regions();
        match order.into_iter().find(|k| writable.contains(*k)) {
          Some(kind) => kind,
          None => bail!("this session may only read memories"),
        }
      }
    };
    let row = self
      .view_regions()
      .into_iter()
      .find(|r| r.kind == kind)
      .ok_or_else(|| anyhow!("this session has no {kind} memory"))?;
    if !self.can_write_region(&row) {
      return Err(self.write_error(&row));
    }
    Ok(row)
  }

  pub(super) fn to_fact(&self, row: FactRow) -> Result<Fact> {
    let region =
      match self.view_regions().into_iter().find(|r| r.id == row.region) {
        Some(r) => r,
        None => self
          .store
          .region(row.region)?
          .ok_or_else(|| anyhow!("fact {} has no region", row.name))?,
      };
    Ok(Fact {
      region: region.kind,
      region_label: Memory::label(&region),
      row,
    })
  }

  // ----- Reading -----

  /// Finds a visible fact by `name` or `region/name`; the workspace wins
  /// over the session, the projects and global.
  pub fn get(&self, name: &str) -> Result<Option<Fact>> {
    let (kind, name) = split_ref(name);
    for region in self.readable(RegionSet::ALL) {
      if kind.is_some_and(|k| k != region.kind) {
        continue;
      }
      if let Some(row) = self.store.find_fact(region.id, name)? {
        return Ok(Some(self.to_fact(row)?));
      }
    }
    Ok(None)
  }

  /// Like [`Memory::get`], with an error that suggests similar names.
  pub(super) fn find(&self, name: &str) -> Result<Fact> {
    if let Some(fact) = self.get(name)? {
      return Ok(fact);
    }
    let (_, bare) = split_ref(name);
    let similar: Vec<String> = self
      .recall(&bare.replace('-', " "), RegionSet::ALL, 3)
      .unwrap_or_default()
      .into_iter()
      .map(|r| format!("[{}]", r.fact.name))
      .collect();
    if similar.is_empty() {
      bail!("there is no memory named `{name}`")
    }
    bail!(
      "there is no memory named `{name}`; similar: {}",
      similar.join(", ")
    )
  }

  fn find_writable(&self, name: &str) -> Result<Fact> {
    let fact = self.find(name)?;
    let region = self
      .view_regions()
      .into_iter()
      .find(|r| r.id == fact.row.region)
      .ok_or_else(|| anyhow!("no region for {name}"))?;
    if !self.can_write_region(&region) {
      return Err(self.write_error(&region));
    }
    Ok(fact)
  }

  /// A fact with its links, entities and replacement.
  pub fn details(&self, name: &str) -> Result<FactDetails> {
    let fact = self.find(name)?;
    let visible = self.region_map();
    let mut links_out = Vec::new();
    let mut links_in = Vec::new();
    let mut superseded_by = None;
    for edge in self.store.edges_touching(&[fact.id])? {
      let other_id = if edge.src == fact.id {
        edge.dst
      } else {
        edge.src
      };
      let Some(other) = self.store.fact(other_id)? else {
        continue;
      };
      if !visible.contains_key(&other.region) {
        continue;
      }
      let other = self.ref_name(&other, &fact);
      if edge.src == fact.id {
        links_out.push((edge.rel, other));
      } else {
        if edge.rel == Rel::Supersedes {
          superseded_by = Some((other.clone(), edge.note.clone()));
        }
        links_in.push((edge.rel, other));
      }
    }
    if superseded_by.is_none()
      && let Some(id) = fact.superseded_by
      && let Some(new) = self.store.fact(id)?
    {
      superseded_by = Some((self.ref_name(&new, &fact), None));
    }
    let about = self
      .store
      .about(fact.id)?
      .into_iter()
      .map(|(e, _)| e)
      .collect();
    let dangling = self.store.dangling_from(fact.id)?;
    Ok(FactDetails {
      fact,
      links_out,
      links_in,
      about,
      dangling,
      superseded_by,
    })
  }

  /// `name`, or `region/name` when it is in another region than `from`.
  fn ref_name(&self, row: &FactRow, from: &FactRow) -> String {
    if row.region == from.region {
      return row.name.clone();
    }
    match self.store.region(row.region) {
      Ok(Some(r)) => format!("{}/{}", r.kind, row.name),
      _ => row.name.clone(),
    }
  }

  /// The visible facts of some regions, ordered by region then name.
  pub fn list(&self, filter: RegionSet, superseded: bool) -> Result<Vec<Fact>> {
    let ids: Vec<RegionId> =
      self.readable(filter).iter().map(|r| r.id).collect();
    let rows = self.store.facts_in(&ids, superseded)?;
    rows.into_iter().map(|r| self.to_fact(r)).collect()
  }

  /// Marks facts as used (recalled into the conversation, read in full).
  /// Read-only handles skip it.
  pub fn touch(&mut self, ids: &[FactId]) -> Result<()> {
    if self.store.is_read_only() || ids.is_empty() {
      return Ok(());
    }
    let now = self.now();
    self.store.touch(ids, now)
  }

  pub fn stats(&self) -> Result<Stats> {
    let mut visible = Vec::new();
    for region in self.readable(RegionSet::ALL) {
      let n = self.store.facts_in(&[region.id], true)?.len();
      visible.push((Memory::label(&region), n));
    }
    Ok(Stats {
      store: self.store.stats()?,
      visible,
      path: self.path.clone(),
    })
  }

  // ----- Writing -----

  /// Stores a fact, or updates the fact of that name in the target region
  /// (keeping its id and creation time). `[[name]]` links in the body
  /// become `relates` edges; links to names that do not exist are kept as
  /// dangling and connected when such a fact appears.
  pub fn remember(&mut self, input: RememberInput) -> Result<Remembered> {
    let region = self.target_region(input.region)?;
    self.remember_in(&region, input)
  }

  /// [`Memory::remember`] into a given region (import).
  pub(super) fn remember_in(
    &mut self,
    region: &RegionRow,
    input: RememberInput,
  ) -> Result<Remembered> {
    if !self.can_write_region(region) {
      return Err(self.write_error(region));
    }
    let name = input.name.trim().to_string();
    validate_name(&name)?;
    let description = input.description.trim().to_string();
    if description.is_empty() {
      bail!("a memory needs a one-line description");
    }
    if description.contains('\n') {
      bail!("the description must be one line; put details in the body");
    }
    if description.chars().count() > MAX_DESCRIPTION {
      bail!(
        "the description has {} characters, at most {MAX_DESCRIPTION} are \
         allowed; put details in the body",
        description.chars().count()
      );
    }
    let body = input.body.trim_end().to_string();
    if body.len() > MAX_BODY {
      bail!(
        "the body has {} bytes, at most {MAX_BODY} are allowed; keep one \
         fact per memory",
        body.len()
      );
    }
    if input.importance.is_some_and(|i| i > 3) {
      bail!("importance goes from 0 to 3");
    }
    check_secret("name", &name)?;
    check_secret("description", &description)?;
    check_secret("body", &body)?;
    let explicit_about = match &input.about {
      Some(list) => {
        let mut out = Vec::new();
        for text in list {
          check_secret("entity", text)?;
          out.push(Entity::parse(text)?);
        }
        Some(out)
      }
      None => None,
    };
    let region = region.clone();
    let now = self.now();
    let source = input.source.clone().unwrap_or_else(|| self.source.clone());

    self.batch(|m| {
      let existing = m.store.find_fact(region.id, &name)?;
      let created = existing.is_none();
      let row = match existing {
        Some(mut row) => {
          row.description = description.clone();
          row.body = body.clone();
          if let Some(kind) = input.kind {
            row.kind = kind;
          }
          if let Some(importance) = input.importance {
            row.importance = importance;
          }
          row.source = source.clone();
          row.updated_at = input.updated_at.unwrap_or(now);
          m.store.update_fact(&row)?;
          row
        }
        None => {
          let mut row = FactRow {
            id: 0,
            region: region.id,
            kind: input.kind.unwrap_or(Kind::Note),
            name: name.clone(),
            description: description.clone(),
            body: body.clone(),
            source: source.clone(),
            importance: input.importance.unwrap_or(1),
            created_at: input.created_at.unwrap_or(now),
            updated_at: input.updated_at.or(input.created_at).unwrap_or(now),
            last_used_at: None,
            use_count: 0,
            superseded_by: None,
          };
          row.id = m.store.insert_fact(&row)?;
          row
        }
      };
      let (links, dangling) = m.relink_body(&row, &region, now)?;
      let mut paths: Vec<Entity> = paths_in(&format!("{description}\n{body}"))
        .iter()
        .map(|p| Entity::new(EntityKind::File, p))
        .collect();
      paths.sort();
      m.store.set_about(row.id, &paths, Origin::Body)?;
      if let Some(entities) = &explicit_about {
        m.store.set_about(row.id, entities, Origin::Explicit)?;
      }
      if created {
        m.resolve_dangling_to(&row, &region, now)?;
      }
      let mut also_in = Vec::new();
      for other in m.readable(RegionSet::ALL) {
        if other.id != region.id
          && m.store.find_fact(other.id, &name)?.is_some()
        {
          also_in.push(Memory::label(&other));
        }
      }
      // Not inside a larger batch (an import, a bulk load): the search
      // costs time there and nobody reads the answer.
      let similar = if created && m.depth == 1 {
        m.similar_to(&row)?
      } else {
        Vec::new()
      };
      Ok(Remembered {
        fact: m.to_fact(row)?,
        created,
        links,
        dangling,
        also_in,
        similar,
      })
    })
  }

  /// Recomputes the `relates` edges and dangling links of a body.
  fn relink_body(
    &mut self,
    row: &FactRow,
    region: &RegionRow,
    now: i64,
  ) -> Result<(Vec<String>, Vec<String>)> {
    self.store.delete_edges_from(row.id, Origin::Body)?;
    let mut links = Vec::new();
    let mut dangling = Vec::new();
    for target in links_in(&row.body) {
      match self.resolve_link(region, &target)? {
        Some(dst) if dst.id == row.id => {}
        Some(dst) => {
          // An explicit edge of the same kind stays explicit.
          let explicit =
            self.store.edges_touching(&[row.id])?.iter().any(|e| {
              e.src == row.id && e.dst == dst.id && e.rel == Rel::Relates
            });
          if !explicit {
            self.store.put_edge(&EdgeRow {
              src: row.id,
              dst: dst.id,
              rel: Rel::Relates,
              origin: Origin::Body,
              note: None,
              created_at: now,
            })?;
          }
          links.push(target);
        }
        None => dangling.push(target),
      }
    }
    self.store.set_dangling(row.id, &dangling)?;
    Ok((links, dangling))
  }

  /// What `[[target]]` in a fact of `from` points at: the same region
  /// first, then (for a workspace) its projects, then the view's order.
  fn resolve_link(
    &self,
    from: &RegionRow,
    target: &str,
  ) -> Result<Option<FactRow>> {
    let (kind, name) = split_ref(target);
    let mut order: Vec<RegionRow> = vec![from.clone()];
    if from.kind == RegionKind::Workspace {
      for id in self.store.workspace_projects(from.id)? {
        if let Some(p) = self.store.region(id)? {
          order.push(p);
        }
      }
    }
    order.extend(self.readable(RegionSet::ALL));
    let mut seen = BTreeSet::new();
    for region in order {
      if !seen.insert(region.id) || kind.is_some_and(|k| k != region.kind) {
        continue;
      }
      if let Some(row) = self.store.find_fact(region.id, name)? {
        return Ok(Some(row));
      }
    }
    Ok(None)
  }

  /// Connects dangling links that now point at the new fact `row`.
  fn resolve_dangling_to(
    &mut self,
    row: &FactRow,
    region: &RegionRow,
    now: i64,
  ) -> Result<()> {
    let visible = self.region_map();
    let targets = [row.name.clone(), format!("{}/{}", region.kind, row.name)];
    for target in targets {
      for src in self.store.dangling_to(&target)? {
        let Some(src_row) = self.store.fact(src)? else {
          continue;
        };
        let Some(src_region) = visible.get(&src_row.region) else {
          continue;
        };
        if !self.can_write_region(src_region) && !self.can_write_region(region)
        {
          continue;
        }
        if self
          .resolve_link(src_region, &target)?
          .is_some_and(|f| f.id == row.id)
        {
          self.store.put_edge(&EdgeRow {
            src,
            dst: row.id,
            rel: Rel::Relates,
            origin: Origin::Body,
            note: None,
            created_at: now,
          })?;
          self.store.remove_dangling(src, &target)?;
        }
      }
    }
    Ok(())
  }

  /// Facts whose description shares most words with the new one's.
  fn similar_to(&self, row: &FactRow) -> Result<Vec<(String, String)>> {
    let words = |text: &str| -> BTreeSet<String> {
      recall::query_terms(text)
        .into_iter()
        .map(|t| t.text)
        .collect()
    };
    let mine = words(&row.description);
    if mine.is_empty() {
      return Ok(Vec::new());
    }
    let ids: Vec<RegionId> =
      self.readable(RegionSet::ALL).iter().map(|r| r.id).collect();
    let terms = recall::query_terms(&row.description);
    let mut out = Vec::new();
    for hit in self.store.search(&terms, &ids, false, 6)? {
      if hit.id == row.id {
        continue;
      }
      let Some(other) = self.store.fact(hit.id)? else {
        continue;
      };
      let theirs = words(&other.description);
      let shared = mine.intersection(&theirs).count() as f64;
      let union = mine.union(&theirs).count() as f64;
      if union > 0.0 && shared / union >= 0.5 {
        out.push((other.name, other.description));
      }
      if out.len() == 2 {
        break;
      }
    }
    Ok(out)
  }

  /// Links two facts (`a rel b`). With [`Rel::About`], `b` is an entity
  /// such as `file:src/agent.rs`. `a` must be writable.
  pub fn link(&mut self, a: &str, b: &str, rel: Rel) -> Result<String> {
    let src = self.find_writable(a)?;
    let now = self.now();
    match rel {
      Rel::Supersedes => {
        bail!("use supersede to replace a memory with another")
      }
      Rel::About => {
        check_secret("entity", b)?;
        let entity = Entity::parse(b)?;
        self.store.add_about(src.id, &entity, Origin::Explicit)?;
        Ok(format!("[{}] is about {entity}", src.name))
      }
      _ => {
        let dst = self.find(b)?;
        if dst.id == src.id {
          bail!("a memory cannot be linked to itself");
        }
        self.store.put_edge(&EdgeRow {
          src: src.id,
          dst: dst.id,
          rel,
          origin: Origin::Explicit,
          note: None,
          created_at: now,
        })?;
        Ok(format!("[{}] {rel} [{}]", src.name, dst.name))
      }
    }
  }

  /// Removes an explicit link.
  pub fn unlink(&mut self, a: &str, b: &str, rel: Rel) -> Result<bool> {
    let src = self.find_writable(a)?;
    if rel == Rel::About {
      let entity = Entity::parse(b)?;
      let keep: Vec<Entity> = self
        .store
        .about(src.id)?
        .into_iter()
        .filter(|(e, o)| *o == Origin::Explicit && *e != entity)
        .map(|(e, _)| e)
        .collect();
      self.store.set_about(src.id, &keep, Origin::Explicit)?;
      return Ok(true);
    }
    let dst = self.find(b)?;
    self.store.delete_edge(src.id, dst.id, rel)
  }

  /// Deletes a fact with its links. Body links pointing at it become
  /// dangling again (the text still names it).
  pub fn forget(&mut self, name: &str) -> Result<Fact> {
    let fact = self.find_writable(name)?;
    self.batch(|m| {
      m.redangle(&[fact.id])?;
      m.store.delete_facts(&[fact.id])?;
      Ok(())
    })?;
    Ok(fact)
  }

  /// Before deleting `ids`: body edges from other facts into them turn
  /// back into dangling links.
  fn redangle(&mut self, ids: &[FactId]) -> Result<()> {
    let doomed: BTreeSet<FactId> = ids.iter().copied().collect();
    for edge in self.store.edges_touching(ids)? {
      if edge.origin != Origin::Body
        || !doomed.contains(&edge.dst)
        || doomed.contains(&edge.src)
      {
        continue;
      }
      let (Some(src), Some(dst)) =
        (self.store.fact(edge.src)?, self.store.fact(edge.dst)?)
      else {
        continue;
      };
      for target in links_in(&src.body) {
        if split_ref(&target).1 == dst.name {
          self.store.add_dangling(src.id, &target)?;
        }
      }
    }
    Ok(())
  }

  /// Marks `old` as replaced by `new`, keeping it for the record: it
  /// leaves recall and the index, and `memory_get` shows the reason.
  pub fn supersede(
    &mut self,
    old: &str,
    new: &str,
    reason: &str,
  ) -> Result<(Fact, Fact)> {
    let reason = reason.trim();
    if reason.contains('\n') || reason.chars().count() > MAX_DESCRIPTION {
      bail!(
        "the reason must be one line of at most {MAX_DESCRIPTION} characters"
      );
    }
    check_secret("reason", reason)?;
    let mut old_fact = self.find_writable(old)?;
    let new_fact = self.find(new)?;
    if old_fact.id == new_fact.id {
      bail!("a memory cannot supersede itself");
    }
    if new_fact.superseded_by == Some(old_fact.id) {
      bail!(
        "[{}] is already superseded by [{}]",
        new_fact.name,
        old_fact.name
      );
    }
    let now = self.now();
    self.batch(|m| {
      old_fact.row.superseded_by = Some(new_fact.id);
      old_fact.row.updated_at = now;
      m.store.update_fact(&old_fact.row)?;
      m.store.put_edge(&EdgeRow {
        src: new_fact.id,
        dst: old_fact.id,
        rel: Rel::Supersedes,
        origin: Origin::Explicit,
        note: Some(reason.to_string()).filter(|r| !r.is_empty()),
        created_at: now,
      })?;
      Ok(())
    })?;
    Ok((old_fact, new_fact))
  }

  /// Moves a fact to another region of this session (`/memory` and
  /// `memory/promote`: a session note or a workspace fact kept for the
  /// project, a project fact made global), keeping its id and links. Both
  /// regions must be writable; a name already taken there is refused.
  pub fn move_to(&mut self, name: &str, to: RegionKind) -> Result<Fact> {
    let fact = self.find_writable(name)?;
    let target = self.target_region(Some(to))?;
    if target.id == fact.row.region {
      bail!("[{}] is already in {}", fact.name, Memory::label(&target));
    }
    if self.store.find_fact(target.id, &fact.name)?.is_some() {
      bail!(
        "{} already has a memory named `{}`; forget or rename one first",
        Memory::label(&target),
        fact.name
      );
    }
    let now = self.now();
    let mut row = fact.row.clone();
    row.region = target.id;
    row.updated_at = now;
    self.batch(|m| m.store.update_fact(&row))?;
    self.to_fact(row)
  }

  /// Changes some fields of a fact in place (the user editing it in
  /// `/memory` or through `memory/update`); `None` keeps a field. Checked
  /// like [`Memory::remember`]; the fact keeps who wrote it.
  pub fn edit(&mut self, name: &str, change: FactEdit) -> Result<Fact> {
    let fact = self.find_writable(name)?;
    let region = self
      .view_regions()
      .into_iter()
      .find(|r| r.id == fact.row.region)
      .ok_or_else(|| anyhow!("no region for {name}"))?;
    let input = RememberInput {
      name: fact.name.clone(),
      description: change.description.unwrap_or(fact.description.clone()),
      body: change.body.unwrap_or(fact.body.clone()),
      kind: Some(change.kind.unwrap_or(fact.kind)),
      importance: Some(change.importance.unwrap_or(fact.importance)),
      source: Some(fact.source.clone()),
      ..RememberInput::default()
    };
    Ok(self.remember_in(&region, input)?.fact)
  }

  // ----- Lifecycle -----

  /// The facts of a workspace (for "keep these N notes for the project?"
  /// after a merge). Needs a full-access handle.
  pub fn workspace_facts(&self, ws: &WorkspaceRef) -> Result<Vec<Fact>> {
    let Some(region) = self.find_workspace(ws)? else {
      return Ok(Vec::new());
    };
    let rows = self.store.facts_in(&[region.id], true)?;
    rows.into_iter().map(|r| self.to_fact(r)).collect()
  }

  fn find_workspace(&self, ws: &WorkspaceRef) -> Result<Option<RegionRow>> {
    if !self.access.is_full() {
      bail!("only the main session manages workspace memories");
    }
    self
      .store
      .find_region(RegionKind::Workspace, &workspace_key(ws))
  }

  /// Moves facts of a workspace up to a project or to global, keeping
  /// their ids and links. Names already taken there are reported, not
  /// overwritten.
  pub fn promote(
    &mut self,
    ws: &WorkspaceRef,
    names: &[&str],
    to: PromoteTo,
  ) -> Result<PromoteReport> {
    let Some(from) = self.find_workspace(ws)? else {
      bail!("there is no memory for workspace `{}`", ws.name);
    };
    let now = self.now();
    let target = match to {
      PromoteTo::Global => self
        .store
        .find_region(RegionKind::Global, "")?
        .context("no global region")?,
      PromoteTo::Project(Some(p)) => {
        self.resolve_project(&p, true, now)?.context("no project")?
      }
      PromoteTo::Project(None) => {
        let members = self.store.workspace_projects(from.id)?;
        match members.as_slice() {
          [one] => self.store.region(*one)?.context("no project")?,
          [] => bail!("workspace `{}` belongs to no project", ws.name),
          _ => bail!(
            "workspace `{}` belongs to several projects; name one",
            ws.name
          ),
        }
      }
    };
    self.batch(|m| {
      let mut report = PromoteReport::default();
      for name in names {
        let Some(mut row) = m.store.find_fact(from.id, name)? else {
          report.missing.push(name.to_string());
          continue;
        };
        if m.store.find_fact(target.id, name)?.is_some() {
          report.conflicts.push(name.to_string());
          continue;
        }
        row.region = target.id;
        row.updated_at = now;
        m.store.update_fact(&row)?;
        report.moved.push(name.to_string());
      }
      Ok(report)
    })
  }

  /// Deletes a workspace's region and its facts (when the workspace is
  /// dropped); returns how many facts went.
  pub fn drop_workspace(&mut self, ws: &WorkspaceRef) -> Result<usize> {
    let Some(region) = self.find_workspace(ws)? else {
      return Ok(0);
    };
    self.drop_region(region.id)
  }

  /// Deletes this session's notes; returns how many.
  pub fn end_session(&mut self) -> Result<usize> {
    let Some(session) = self.view.session.take() else {
      return Ok(0);
    };
    if self.store.is_read_only() {
      return Ok(0);
    }
    self.drop_region(session.id)
  }

  fn drop_region(&mut self, id: RegionId) -> Result<usize> {
    self.batch(|m| {
      let ids: Vec<FactId> = m
        .store
        .facts_in(&[id], true)?
        .iter()
        .map(|f| f.id)
        .collect();
      m.redangle(&ids)?;
      m.store.delete_region(id)
    })
  }

  // ----- The start-up index -----

  /// The compact index for the start of a session: one line per fact,
  /// `- [name] (kind) — description`, grouped by region (workspace,
  /// projects, global; never session), the most important and recent
  /// first, within `budget_chars`. Superseded facts are left out.
  pub fn index(&self, budget_chars: usize) -> Result<String> {
    let now = self.now();
    let regions: Vec<RegionRow> = self
      .readable(RegionSet::ALL)
      .into_iter()
      .filter(|r| r.kind != RegionKind::Session)
      .collect();
    let ids: Vec<RegionId> = regions.iter().map(|r| r.id).collect();
    let mut facts = self.store.facts_in(&ids, false)?;
    let kind_of: HashMap<RegionId, RegionKind> =
      regions.iter().map(|r| (r.id, r.kind)).collect();
    facts.sort_by(|a, b| {
      let key = |f: &FactRow| {
        let kind = kind_of
          .get(&f.region)
          .copied()
          .unwrap_or(RegionKind::Global);
        recall::prior(f, kind, now)
      };
      key(b).total_cmp(&key(a)).then_with(|| a.name.cmp(&b.name))
    });
    let line = |f: &FactRow| {
      format!("- [{}] ({}) — {}\n", f.name, f.kind, f.description)
    };
    let header = |r: &RegionRow| match r.kind {
      RegionKind::Global => "## global\n".to_string(),
      kind => format!("## {kind} {}\n", r.name),
    };
    // Room for the note about what did not fit.
    const MORE: usize = 64;
    let cost_of = |fact: &FactRow, new_region: bool| {
      let region = regions.iter().find(|r| r.id == fact.region);
      let head = match region {
        Some(r) if new_region => header(r).chars().count() + 1,
        _ => 0,
      };
      line(fact).chars().count() + head
    };
    // Everything fits: no room needed for the note.
    let mut seen = BTreeSet::new();
    let total: usize = facts
      .iter()
      .map(|f| cost_of(f, seen.insert(f.region)))
      .sum();
    let reserve = if total <= budget_chars { 0 } else { MORE };
    let mut used = 0;
    let mut chosen: HashMap<RegionId, Vec<&FactRow>> = HashMap::new();
    let mut left_out = 0;
    for fact in &facts {
      let Some(region) = regions.iter().find(|r| r.id == fact.region) else {
        continue;
      };
      let cost = cost_of(fact, !chosen.contains_key(&region.id));
      if used + cost + reserve <= budget_chars {
        used += cost;
        chosen.entry(region.id).or_default().push(fact);
      } else {
        left_out += 1;
      }
    }
    let mut out = String::new();
    for region in &regions {
      let Some(lines) = chosen.get(&region.id) else {
        continue;
      };
      if !out.is_empty() {
        out.push('\n');
      }
      out.push_str(&header(region));
      for fact in lines {
        out.push_str(&line(fact));
      }
    }
    if left_out > 0 {
      let sep = if out.is_empty() { "" } else { "\n" };
      let note = format!(
        "{sep}({left_out} more not listed; use recall to search them)\n"
      );
      if out.chars().count() + note.chars().count() <= budget_chars {
        out.push_str(&note);
      }
    }
    Ok(out)
  }
}

/// Order of regions: workspace first, global last.
pub(super) fn region_rank(kind: RegionKind) -> u8 {
  match kind {
    RegionKind::Workspace => 0,
    RegionKind::Session => 1,
    RegionKind::Project => 2,
    RegionKind::Global => 3,
  }
}
