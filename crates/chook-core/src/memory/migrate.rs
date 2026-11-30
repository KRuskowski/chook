//! Converting the memory of earlier versions (one SQLite file,
//! `memory/memory.db`) into the layer databases, once, by the first chook
//! that opens it.
//!
//! Every global, project and workspace fact moves to its layer with its
//! id, kind, importance, source, times, use count, replacement, the
//! entities it is about and its dangling links; every link moves with its
//! origin, note and time. Session notes are not converted: they were
//! deleted when their session ended, so the ones left are scratch notes
//! of sessions that crashed (the count is reported). The old file is kept
//! next to the new layers as `memory.db.backup`.
//!
//! Safe if interrupted: the layers are built under `.converting/` and
//! moved into place only when complete (`.converting/DONE`); the old file
//! is renamed last. A conversion that stopped before `DONE` starts over,
//! one that stopped after it finishes the moves. Two processes starting
//! at once take turns on the creation lock; the second finds the work
//! done.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail};

use super::engine::DB_FILE;
use super::layers::{self, LayerMeta};
use super::muninn_store::{FactRec, write_raw};
use super::store::{EdgeRow, FactId, FactRow, Origin, RegionId};
use super::types::{Entity, RegionKind};

/// The folder a conversion is built in.
const STAGING: &str = ".converting";
/// Written into the staging folder once it is complete.
const DONE: &str = "DONE";
/// What the old file is renamed to.
pub const BACKUP: &str = "memory.db.backup";

/// What a conversion did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
  pub facts: usize,
  pub links: usize,
  pub layers: usize,
  /// Leftover notes of crashed sessions, not converted.
  pub session_notes: usize,
  /// Where the old file is now.
  pub backup: PathBuf,
}

impl std::fmt::Display for Report {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    write!(
      f,
      "the memory was converted to the new format: {} facts and {} links \
       in {} layers; the old file is kept as {}",
      self.facts,
      self.links,
      self.layers,
      self.backup.display()
    )?;
    if self.session_notes > 0 {
      write!(
        f,
        " ({} leftover session notes were not converted)",
        self.session_notes
      )?;
    }
    Ok(())
  }
}

/// Converts `<dir>/memory.db` when it is there and the new memory is not.
/// A read-only handle refuses a memory that still needs converting.
/// Whether [`run`] would convert something in `dir` (an older memory, or
/// a conversion that stopped half way).
pub fn pending(dir: &Path) -> bool {
  let staged = dir.join(STAGING).join(DONE).exists();
  let has_new = dir.join("global").join(layers::LAYER_FILE).exists();
  staged || (dir.join(DB_FILE).exists() && !has_new)
}

pub fn run(dir: &Path, read_only: bool) -> Result<Option<Report>> {
  let old = dir.join(DB_FILE);
  let staged = dir.join(STAGING).join(DONE).exists();
  if !old.exists() && !staged {
    return Ok(None);
  }
  let has_new = dir.join("global").join(layers::LAYER_FILE).exists();
  if has_new && !staged {
    // A memory in the new format exists already (made before the old
    // file came back, say): it is not overwritten; the old file stays.
    return Ok(None);
  }
  if read_only {
    bail!(
      "the memory at {} is in the format of an earlier chook; start chook \
       once normally to convert it",
      dir.display()
    );
  }
  layers::with_create_lock(dir, || convert(dir))
}

fn convert(dir: &Path) -> Result<Option<Report>> {
  let old = dir.join(DB_FILE);
  let staging = dir.join(STAGING);
  let staged = staging.join(DONE).exists();
  if !old.exists() && !staged {
    // Another process converted it meanwhile.
    return Ok(None);
  }
  let mut report = if staged {
    read_report(&staging)?
  } else {
    let _ = std::fs::remove_dir_all(&staging);
    layers::create_private_dir(&staging)?;
    let data = read_sqlite(&old)?;
    let report = build(&staging, &data)?;
    std::fs::write(staging.join(DONE), report_line(&report))?;
    report
  };
  move_into_place(&staging, dir)?;
  if old.exists() {
    let mut backup = dir.join(BACKUP);
    let mut n = 1;
    while backup.exists() {
      backup = dir.join(format!("{BACKUP}-{n}"));
      n += 1;
    }
    std::fs::rename(&old, &backup)
      .with_context(|| format!("cannot rename {}", old.display()))?;
    for suffix in ["-wal", "-shm"] {
      let side = dir.join(format!("{DB_FILE}{suffix}"));
      if side.exists() {
        let mut to = backup.clone().into_os_string();
        to.push(suffix);
        let _ = std::fs::rename(&side, PathBuf::from(to));
      }
    }
    report.backup = backup;
  } else {
    report.backup = dir.join(BACKUP);
  }
  let _ = std::fs::remove_dir_all(&staging);
  Ok(Some(report))
}

fn report_line(r: &Report) -> String {
  format!("{} {} {} {}\n", r.facts, r.links, r.layers, r.session_notes)
}

fn read_report(staging: &Path) -> Result<Report> {
  let text = std::fs::read_to_string(staging.join(DONE))?;
  let n: Vec<usize> = text
    .split_whitespace()
    .filter_map(|w| w.parse().ok())
    .collect();
  let get = |i: usize| n.get(i).copied().unwrap_or(0);
  Ok(Report {
    facts: get(0),
    links: get(1),
    layers: get(2),
    session_notes: get(3),
    backup: PathBuf::new(),
  })
}

/// Moves the staged layer folders to their places, skipping those a
/// stopped run moved already.
fn move_into_place(staging: &Path, dir: &Path) -> Result<()> {
  let global = staging.join("global");
  if global.exists() && !dir.join("global").exists() {
    std::fs::rename(&global, dir.join("global"))?;
  }
  for kind in ["projects", "workspaces", "agents"] {
    let from = staging.join(kind);
    let Ok(entries) = std::fs::read_dir(&from) else {
      continue;
    };
    let to = dir.join(kind);
    layers::create_private_dir(&to)?;
    for e in entries {
      let e = e?;
      let name = e.file_name();
      if name.to_string_lossy().starts_with('.') {
        continue;
      }
      let target = to.join(&name);
      if !target.exists() {
        std::fs::rename(e.path(), &target)?;
      }
    }
  }
  Ok(())
}

/// Everything in the old database.
#[derive(Debug, Default)]
pub(super) struct OldData {
  pub regions: Vec<LayerMeta>,
  pub facts: Vec<FactRow>,
  pub edges: Vec<EdgeRow>,
  pub about: Vec<(FactId, Entity, Origin)>,
  pub dangling: Vec<(FactId, String)>,
}

#[cfg(feature = "sqlite-migration")]
fn read_sqlite(path: &Path) -> Result<OldData> {
  use super::types::{EntityKind, Kind, Rel};
  use rusqlite::{Connection, OpenFlags};
  use std::collections::HashMap;
  let conn = Connection::open_with_flags(
    path,
    OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
  )
  .with_context(|| format!("cannot open {}", path.display()))?;
  conn.busy_timeout(std::time::Duration::from_secs(10))?;
  let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
  if !(1..=2).contains(&version) {
    bail!(
      "{} has schema version {version}, which this chook cannot convert",
      path.display()
    );
  }
  let mut out = OldData::default();
  let mut projects: HashMap<RegionId, Vec<RegionId>> = HashMap::new();
  {
    let mut stmt =
      conn.prepare("SELECT workspace, project FROM region_projects")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    for row in rows {
      let (w, p): (RegionId, RegionId) = row?;
      projects.entry(w).or_default().push(p);
    }
  }
  {
    let mut stmt = conn.prepare(
      "SELECT id, kind, key, name, path, remote, created_at FROM regions
       ORDER BY id",
    )?;
    let rows = stmt.query_map([], |r| {
      Ok(LayerMeta {
        id: r.get(0)?,
        kind: r.get(1)?,
        key: r.get(2)?,
        name: r.get(3)?,
        path: r.get(4)?,
        remote: r.get(5)?,
        created_at: r.get(6)?,
        projects: Vec::new(),
      })
    })?;
    for row in rows {
      let mut meta = row?;
      meta.projects = projects.remove(&meta.id).unwrap_or_default();
      meta.projects.sort();
      out.regions.push(meta);
    }
  }
  {
    let mut stmt = conn.prepare(
      "SELECT id, region, kind, name, description, body, source, importance,
         created_at, updated_at, last_used_at, use_count, superseded_by
       FROM facts ORDER BY id",
    )?;
    let rows = stmt.query_map([], |r| {
      let kind: String = r.get(2)?;
      let importance: i64 = r.get(7)?;
      Ok((
        kind,
        FactRow {
          id: r.get(0)?,
          region: r.get(1)?,
          kind: Kind::Note,
          name: r.get(3)?,
          description: r.get(4)?,
          body: r.get(5)?,
          source: r.get(6)?,
          importance: importance.clamp(0, 3) as u8,
          created_at: r.get(8)?,
          updated_at: r.get(9)?,
          last_used_at: r.get(10)?,
          use_count: r.get(11)?,
          superseded_by: r.get(12)?,
          reminder: None,
        },
      ))
    })?;
    for row in rows {
      let (kind, mut fact) = row?;
      fact.kind = Kind::parse(&kind)?;
      out.facts.push(fact);
    }
  }
  {
    let mut stmt = conn.prepare(
      "SELECT src, dst, rel, origin, note, created_at FROM edges
       ORDER BY src, dst, rel",
    )?;
    let rows = stmt.query_map([], |r| {
      let rel: String = r.get(2)?;
      let origin: String = r.get(3)?;
      Ok((rel, origin, r.get(0)?, r.get(1)?, r.get(4)?, r.get(5)?))
    })?;
    for row in rows {
      let (rel, origin, src, dst, note, created_at) = row?;
      out.edges.push(EdgeRow {
        src,
        dst,
        rel: Rel::parse(&rel)?,
        origin: Origin::parse(&origin),
        note,
        created_at,
      });
    }
  }
  if version >= 2 {
    let mut stmt = conn.prepare(
      "SELECT a.fact, e.kind, e.key, a.origin FROM about a
       JOIN entities e ON e.id = a.entity ORDER BY a.fact, e.kind, e.key",
    )?;
    let rows = stmt.query_map([], |r| {
      let kind: String = r.get(1)?;
      let key: String = r.get(2)?;
      let origin: String = r.get(3)?;
      Ok((r.get(0)?, kind, key, origin))
    })?;
    for row in rows {
      let (fact, kind, key, origin) = row?;
      let kind = EntityKind::parse(&kind).unwrap_or(EntityKind::Topic);
      out
        .about
        .push((fact, Entity { kind, key }, Origin::parse(&origin)));
    }
    let mut stmt =
      conn.prepare("SELECT src, target FROM dangling ORDER BY src, target")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    for row in rows {
      out.dangling.push(row?);
    }
  }
  Ok(out)
}

#[cfg(not(feature = "sqlite-migration"))]
fn read_sqlite(path: &Path) -> Result<OldData> {
  bail!(
    "{} is a memory of an earlier chook, and this build cannot convert it \
     (it was built without the `sqlite-migration` feature); convert it \
     once with a regular build",
    path.display()
  )
}

/// Builds the layers of `data` in `staging`.
pub(super) fn build(staging: &Path, data: &OldData) -> Result<Report> {
  let session_regions: HashSet<RegionId> = data
    .regions
    .iter()
    .filter(|r| r.kind == "session")
    .map(|r| r.id)
    .collect();
  // The global layer always has id 1 in the new layout.
  let global_old = data
    .regions
    .iter()
    .find(|r| r.kind == "global")
    .map(|r| r.id);
  let map_region = |id: RegionId| -> RegionId {
    if Some(id) == global_old {
      layers::GLOBAL_ID
    } else {
      id
    }
  };
  let mut recs: BTreeMap<FactId, FactRec> = BTreeMap::new();
  let mut session_notes = 0;
  for f in &data.facts {
    if session_regions.contains(&f.region) {
      session_notes += 1;
      continue;
    }
    let mut row = f.clone();
    row.region = map_region(f.region);
    recs.insert(
      f.id,
      FactRec {
        row,
        about: BTreeMap::new(),
        dangling: BTreeSet::new(),
      },
    );
  }
  for (fact, entity, origin) in &data.about {
    if let Some(r) = recs.get_mut(fact) {
      r.about.insert(entity.clone(), *origin);
    }
  }
  for (src, target) in &data.dangling {
    if let Some(r) = recs.get_mut(src) {
      r.dangling.insert(target.clone());
    }
  }
  // A replacement that was a session note is gone.
  let ids: HashSet<FactId> = recs.keys().copied().collect();
  for r in recs.values_mut() {
    if r.row.superseded_by.is_some_and(|s| !ids.contains(&s)) {
      r.row.superseded_by = None;
    }
  }
  let mut per_layer: BTreeMap<RegionId, (Vec<FactRec>, Vec<EdgeRow>)> =
    BTreeMap::new();
  for r in recs.values() {
    per_layer.entry(r.row.region).or_default().0.push(r.clone());
  }
  let mut links = 0;
  for e in &data.edges {
    let (Some(src), Some(_)) = (recs.get(&e.src), recs.get(&e.dst)) else {
      continue;
    };
    per_layer
      .entry(src.row.region)
      .or_default()
      .1
      .push(e.clone());
    links += 1;
  }
  let mut made = 0;
  for meta in &data.regions {
    if meta.kind == "session" {
      continue;
    }
    let kind = RegionKind::parse(&meta.kind)?;
    let mut meta = meta.clone();
    meta.id = map_region(meta.id);
    meta.projects = meta
      .projects
      .iter()
      .filter(|p| !session_regions.contains(p))
      .map(|p| map_region(*p))
      .collect();
    let info = layers::create(staging, kind, &meta, None)?;
    let (facts, edges) = per_layer.remove(&meta.id).unwrap_or_default();
    write_raw(&info.dir, &facts, &edges)?;
    made += 1;
  }
  Ok(Report {
    facts: recs.len(),
    links,
    layers: made,
    session_notes,
    backup: PathBuf::new(),
  })
}
