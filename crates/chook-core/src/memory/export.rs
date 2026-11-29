//! Export to, and import from, a folder of Markdown files: the shape of
//! Claude Code's auto-memory, one folder per region, so the memory can be
//! read, edited and kept in git.
//!
//! ```text
//! <dir>/
//!   global/
//!     MEMORY.md                 the index: - [name](name.md) — description
//!     prefers-short-answers.md
//!   project-chook/
//!     MEMORY.md                 frontmatter: region, name, key, path, remote
//!     landlock-needs-wal-dir.md
//!   workspace-chook-fix-readme/
//!     MEMORY.md                 frontmatter also lists its projects
//!     ...
//! ```
//!
//! A fact file:
//!
//! ```text
//! ---
//! name: landlock-needs-wal-dir
//! description: "A helper reads the project layer read-only"
//! kind: project
//! region: project
//! project: "chook"
//! importance: 2
//! source: main
//! created: 2026-11-27T10:00:00Z
//! updated: 2026-11-27T10:00:00Z
//! about: ["file:src/lockdown.rs"]
//! links: ["contradicts global/old-idea"]
//! ---
//! The body, with [[links]].
//! ```
//!
//! Strings that could confuse a YAML reader are written as JSON strings
//! (which YAML accepts), lists as JSON arrays. Only explicit links and
//! `about` entries are listed: those in the body are found again on
//! import. A reminder also has `trigger:` (when it has one) and `done:`
//! (when it is done). Every layer is exported: global, projects,
//! workspaces and agents. Exporting the same memory twice gives the same
//! bytes, and so does export → import → export.
//!
//! Import is idempotent: a fact that exists with the same content is left
//! alone, one that differs is reported as a conflict and not changed. It
//! also reads a flat folder of Markdown files (Claude Code's
//! `memory/` folder), accepting `type:` for `kind:` and `user` for the
//! global region.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::Value;

use super::engine::{
  FactDetails, FactEdit, Memory, RememberInput, slugify, validate_name,
};
use super::store::{EdgeRow, FactId, FactRow, Origin, RegionId, RegionRow};
use super::types::{Entity, Kind, RegionKind, RegionSet, Rel, Trigger};

pub const INDEX_FILE: &str = "MEMORY.md";

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ExportReport {
  pub regions: usize,
  pub facts: usize,
}

impl fmt::Display for ExportReport {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(
      f,
      "exported {} facts in {} regions",
      self.facts, self.regions
    )
  }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ImportReport {
  pub added: usize,
  pub unchanged: usize,
  /// `region-dir/name: why`, for facts that differ from the stored ones.
  pub conflicts: Vec<String>,
  /// Files that could not be imported (secrets, invalid), with why.
  pub refused: Vec<String>,
  pub links: usize,
  /// Links whose target is not in the memory.
  pub missing_links: Vec<String>,
}

impl fmt::Display for ImportReport {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    write!(
      f,
      "imported {} facts, {} unchanged, {} links restored",
      self.added, self.unchanged, self.links
    )?;
    for c in &self.conflicts {
      write!(f, "\nconflict: {c}")?;
    }
    for r in &self.refused {
      write!(f, "\nrefused: {r}")?;
    }
    for m in &self.missing_links {
      write!(f, "\nmissing link target: {m}")?;
    }
    Ok(())
  }
}

/// The folder names of the exported regions, stable and unique.
fn region_dirs(regions: &[RegionRow]) -> HashMap<RegionId, String> {
  let mut sorted: Vec<&RegionRow> = regions.iter().collect();
  sorted
    .sort_by(|a, b| (a.kind, &a.name, &a.key).cmp(&(b.kind, &b.name, &b.key)));
  let mut taken: HashMap<String, ()> = HashMap::new();
  let mut out = HashMap::new();
  for r in sorted {
    let base = match r.kind {
      RegionKind::Global => "global".to_string(),
      kind => {
        let slug = slugify(&r.name);
        let slug = if slug.is_empty() {
          "unnamed".into()
        } else {
          slug
        };
        format!("{kind}-{slug}")
      }
    };
    let name = if taken.contains_key(&base) {
      format!("{base}-{:08x}", fnv(&r.key))
    } else {
      base
    };
    taken.insert(name.clone(), ());
    out.insert(r.id, name);
  }
  out
}

/// FNV-1a, 32 bits: a short stable suffix for colliding folder names.
fn fnv(text: &str) -> u32 {
  let mut hash: u32 = 0x811c_9dc5;
  for b in text.bytes() {
    hash ^= b as u32;
    hash = hash.wrapping_mul(0x0100_0193);
  }
  hash
}

fn json(text: &str) -> String {
  Value::String(text.to_string()).to_string()
}

fn json_list(items: &[String]) -> String {
  let list: Vec<String> = items.iter().map(|i| json(i)).collect();
  format!("[{}]", list.join(", "))
}

/// A frontmatter value: plain when it is a safe word, else a JSON string.
fn scalar(text: &str) -> String {
  let plain = !text.is_empty()
    && text
      .chars()
      .all(|c| c.is_ascii_alphanumeric() || "-_.".contains(c));
  if plain { text.to_string() } else { json(text) }
}

fn timestamp(ts: i64) -> String {
  chrono::DateTime::from_timestamp(ts, 0)
    .map(|d| d.format("%Y-%m-%dT%H:%M:%SZ").to_string())
    .unwrap_or_else(|| ts.to_string())
}

fn parse_timestamp(text: &str) -> Option<i64> {
  chrono::DateTime::parse_from_rfc3339(text.trim())
    .map(|d| d.timestamp())
    .ok()
    .or_else(|| text.trim().parse().ok())
}

/// Writes the regions this handle sees (an admin handle: all of them) to
/// `out`. Existing `.md` files in the region folders are replaced, so a
/// re-export into the same folder drops forgotten facts.
pub fn export(memory: &Memory, out: &Path) -> Result<ExportReport> {
  let _held = memory.held()?;
  let regions: Vec<RegionRow> = memory.readable(RegionSet::ALL);
  let dirs = region_dirs(&regions);
  let mut names: HashMap<FactId, String> = HashMap::new();
  let mut per_region: Vec<(RegionRow, Vec<FactRow>)> = Vec::new();
  for region in &regions {
    let mut facts = memory.store.facts_in(&[region.id], true)?;
    facts.sort_by(|a, b| a.name.cmp(&b.name));
    for f in &facts {
      names.insert(f.id, format!("{}/{}", dirs[&region.id], f.name));
    }
    per_region.push((region.clone(), facts));
  }
  let mut report = ExportReport::default();
  for (region, facts) in &per_region {
    let dir = out.join(&dirs[&region.id]);
    std::fs::create_dir_all(&dir)
      .with_context(|| format!("cannot create {}", dir.display()))?;
    for entry in std::fs::read_dir(&dir)? {
      let path = entry?.path();
      if path.extension().is_some_and(|e| e == "md") {
        std::fs::remove_file(&path)?;
      }
    }
    let mut index = String::from("---\n");
    index.push_str(&format!("region: {}\n", region.kind));
    index.push_str(&format!("name: {}\n", json(&region.name)));
    index.push_str(&format!("key: {}\n", json(&region.key)));
    if let Some(path) = &region.path {
      index.push_str(&format!("path: {}\n", json(path)));
    }
    if let Some(remote) = &region.remote {
      index.push_str(&format!("remote: {}\n", json(remote)));
    }
    if region.kind == RegionKind::Workspace {
      let mut projects: Vec<String> = memory
        .store
        .workspace_projects(region.id)?
        .iter()
        .filter_map(|id| dirs.get(id).cloned())
        .collect();
      projects.sort();
      index.push_str(&format!("projects: {}\n", json_list(&projects)));
    }
    index.push_str("---\n");
    let title = match region.kind {
      RegionKind::Global => "Global memory".to_string(),
      kind => format!("Memory of {kind} {}", region.name),
    };
    index.push_str(&format!("# {title}\n\n"));
    for f in facts {
      let mut file = String::from("---\n");
      file.push_str(&format!("name: {}\n", f.name));
      file.push_str(&format!("description: {}\n", json(&f.description)));
      file.push_str(&format!("kind: {}\n", f.kind));
      file.push_str(&format!("region: {}\n", region.kind));
      if region.kind == RegionKind::Project {
        file.push_str(&format!("project: {}\n", json(&region.name)));
      }
      file.push_str(&format!("importance: {}\n", f.importance));
      file.push_str(&format!("source: {}\n", scalar(&f.source)));
      file.push_str(&format!("created: {}\n", timestamp(f.created_at)));
      file.push_str(&format!("updated: {}\n", timestamp(f.updated_at)));
      if let Some(rem) = &f.reminder {
        if let Some(t) = &rem.trigger {
          file.push_str(&format!("trigger: {}\n", json(&t.spec())));
        }
        if let Some(done) = rem.done_at {
          file.push_str(&format!("done: {}\n", timestamp(done)));
        }
      }
      let about: Vec<String> = memory
        .store
        .about(f.id)?
        .into_iter()
        .filter(|(_, o)| *o == Origin::Explicit)
        .map(|(e, _)| e.to_string())
        .collect();
      if !about.is_empty() {
        file.push_str(&format!("about: {}\n", json_list(&about)));
      }
      let mut links: Vec<String> = Vec::new();
      let mut superseded: Option<(String, Option<String>)> = None;
      for edge in memory.store.edges_touching(&[f.id])? {
        if edge.rel == Rel::Supersedes && edge.dst == f.id {
          if let Some(new) = names.get(&edge.src) {
            superseded = Some((new.clone(), edge.note.clone()));
          }
          continue;
        }
        if edge.src != f.id
          || edge.origin != Origin::Explicit
          || edge.rel == Rel::Supersedes
        {
          continue;
        }
        if let Some(target) = names.get(&edge.dst) {
          links.push(format!("{} {target}", edge.rel));
        }
      }
      if superseded.is_none()
        && let Some(id) = f.superseded_by
        && let Some(new) = names.get(&id)
      {
        superseded = Some((new.clone(), None));
      }
      links.sort();
      if !links.is_empty() {
        file.push_str(&format!("links: {}\n", json_list(&links)));
      }
      if let Some((new, reason)) = &superseded {
        file.push_str(&format!("superseded_by: {}\n", json(new)));
        if let Some(reason) = reason {
          file.push_str(&format!("superseded_reason: {}\n", json(reason)));
        }
      }
      file.push_str("---\n");
      if !f.body.is_empty() {
        file.push_str(&f.body);
        file.push('\n');
      }
      std::fs::write(dir.join(format!("{}.md", f.name)), file)?;
      let mark = if superseded.is_some() {
        " (superseded)"
      } else {
        ""
      };
      index.push_str(&format!(
        "- [{}]({}.md) — {}{mark}\n",
        f.name, f.name, f.description
      ));
      report.facts += 1;
    }
    std::fs::write(dir.join(INDEX_FILE), index)?;
    report.regions += 1;
  }
  Ok(report)
}

/// One fact as Markdown with frontmatter, to edit in an editor
/// (`chook memory edit`): what can be changed (description, kind,
/// importance, a reminder's trigger and whether it is done, the body),
/// and for orientation its name and layer, which stay as they are.
pub fn editable(d: &FactDetails) -> String {
  let f = &d.fact;
  let mut out = String::from("---\n");
  out.push_str(
    "# Change what you like and save; the name and the layer stay. An \
     empty file changes nothing.\n",
  );
  out.push_str(&format!("name: {}\n", f.name));
  out.push_str(&format!("layer: {}\n", json(&f.region_label)));
  out.push_str(&format!("description: {}\n", json(&f.description)));
  out.push_str(&format!("kind: {}\n", f.kind));
  out.push_str(&format!("importance: {}\n", f.importance));
  if let Some(rem) = &f.reminder {
    let trigger = rem.trigger.as_ref().map(|t| t.spec()).unwrap_or_default();
    out.push_str(&format!("trigger: {}\n", json(&trigger)));
    out.push_str(&format!("done: {}\n", rem.done_at.is_some()));
  }
  out.push_str("---\n");
  if !f.body.is_empty() {
    out.push_str(&f.body);
    out.push('\n');
  }
  out
}

/// Reads back what [`editable`] wrote, after the user edited it: the
/// changes to make. A `trigger:` line makes the fact a reminder; an
/// empty one takes a reminder's trigger away.
pub fn parse_editable(text: &str) -> Result<FactEdit> {
  let Some(doc) = Doc::parse(text) else {
    bail!(
      "the text has no frontmatter (it must start with a line `---` and \
       end it with another)"
    );
  };
  let importance = match doc.get("importance") {
    Some(i) => match i.parse::<u8>() {
      Ok(i) if i <= 3 => Some(i),
      _ => bail!("importance must be 0, 1, 2 or 3, not `{i}`"),
    },
    None => None,
  };
  let kind = doc.get("kind").map(|k| Kind::parse(&k)).transpose()?;
  let done = match doc.get("done").as_deref() {
    None => None,
    Some("true" | "yes") => Some(true),
    Some("false" | "no") => Some(false),
    Some(other) => bail!("done must be true or false, not `{other}`"),
  };
  let trigger = match doc.meta.get("trigger") {
    None => None,
    Some(_) => match doc.get("trigger") {
      Some(t) if !t.trim().is_empty() => Some(Some(Trigger::parse(&t)?)),
      _ => Some(None),
    },
  };
  Ok(FactEdit {
    description: Some(doc.get("description").unwrap_or_default()),
    body: Some(doc.body.clone()),
    kind,
    importance,
    done,
    trigger,
  })
}

/// A parsed Markdown file with frontmatter.
struct Doc {
  meta: BTreeMap<String, String>,
  body: String,
}

impl Doc {
  fn parse(text: &str) -> Option<Doc> {
    let text = text.replace("\r\n", "\n");
    let rest = text.strip_prefix("---\n")?;
    let (head, body) = match rest.find("\n---\n") {
      Some(i) => (&rest[..i], &rest[i + 5..]),
      None => (rest.strip_suffix("\n---")?, ""),
    };
    let mut meta = BTreeMap::new();
    for line in head.lines() {
      if line.trim_start().starts_with('#') {
        continue;
      }
      if let Some((key, value)) = line.split_once(':') {
        meta.insert(key.trim().to_ascii_lowercase(), value.trim().to_string());
      }
    }
    Some(Doc {
      meta,
      body: body.trim_end_matches('\n').to_string(),
    })
  }

  fn get(&self, key: &str) -> Option<String> {
    let value = self.meta.get(key)?;
    if value.starts_with('"') {
      return serde_json::from_str::<String>(value).ok();
    }
    let value = value.trim_matches('\'');
    Some(value.to_string()).filter(|v| !v.is_empty())
  }

  fn list(&self, key: &str) -> Vec<String> {
    let Some(value) = self.meta.get(key) else {
      return Vec::new();
    };
    if let Ok(list) = serde_json::from_str::<Vec<String>>(value) {
      return list;
    }
    value
      .trim_matches(['[', ']'])
      .split(',')
      .map(|s| s.trim().trim_matches(['"', '\'']).to_string())
      .filter(|s| !s.is_empty())
      .collect()
  }
}

/// Reads a folder written by [`export`] (an admin handle is needed, since
/// it creates regions), or a flat folder of Markdown files, which goes to
/// the handle's default region.
pub fn import(memory: &mut Memory, dir: &Path) -> Result<ImportReport> {
  let mut region_dirs: Vec<(PathBuf, Doc)> = Vec::new();
  let index = |d: &Path| -> Option<Doc> {
    let doc = Doc::parse(&std::fs::read_to_string(d.join(INDEX_FILE)).ok()?)?;
    doc.get("region").is_some().then_some(doc)
  };
  if let Some(doc) = index(dir) {
    region_dirs.push((dir.to_path_buf(), doc));
  } else {
    let mut subdirs: Vec<PathBuf> = std::fs::read_dir(dir)
      .with_context(|| format!("cannot read {}", dir.display()))?
      .filter_map(|e| e.ok().map(|e| e.path()))
      .filter(|p| p.is_dir())
      .collect();
    subdirs.sort();
    for sub in subdirs {
      if let Some(doc) = index(&sub) {
        region_dirs.push((sub, doc));
      }
    }
  }
  if region_dirs.is_empty() {
    return import_flat(memory, dir);
  }
  if !memory.view.all {
    bail!("importing regions needs the admin handle (Memory::open_admin)");
  }
  // Projects before the workspaces that belong to them.
  region_dirs.sort_by_key(|(path, doc)| {
    let kind = doc
      .get("region")
      .and_then(|r| RegionKind::parse(&r).ok())
      .unwrap_or(RegionKind::Global);
    (kind, path.clone())
  });
  memory.batch(|m| import_regions(m, &region_dirs))
}

fn import_regions(
  memory: &mut Memory,
  region_dirs: &[(PathBuf, Doc)],
) -> Result<ImportReport> {
  let mut report = ImportReport::default();
  let now = memory.now();
  let mut regions: HashMap<String, RegionRow> = HashMap::new();
  // Pass 1: regions and facts.
  let mut pending: Vec<(String, FactId, Doc)> = Vec::new();
  for (path, doc) in region_dirs {
    let dir_name = path
      .file_name()
      .map(|n| n.to_string_lossy().into_owned())
      .unwrap_or_default();
    let kind = RegionKind::parse(&doc.get("region").unwrap_or_default())?;
    let region = import_region(memory, kind, doc, &regions, now)
      .with_context(|| format!("{}: bad {INDEX_FILE}", path.display()))?;
    regions.insert(dir_name.clone(), region.clone());
    for file in md_files(path)? {
      let label = format!(
        "{dir_name}/{}",
        file.file_name().unwrap_or_default().to_string_lossy()
      );
      match import_fact(memory, &region, &file, &mut report) {
        Ok(Some((id, doc))) => pending.push((dir_name.clone(), id, doc)),
        Ok(None) => {}
        Err(e) => report.refused.push(format!("{label}: {e:#}")),
      }
    }
  }
  // Pass 2: explicit links and replacements, now that every fact exists.
  let lookup = |m: &Memory, target: &str| -> Result<Option<FactRow>> {
    let Some((dir, name)) = target.rsplit_once('/') else {
      return Ok(None);
    };
    match regions.get(dir) {
      Some(region) => m.store.find_fact(region.id, name),
      None => Ok(None),
    }
  };
  for (dir, id, doc) in pending {
    for link in doc.list("links") {
      let Some((rel, target)) = link.split_once(' ') else {
        continue;
      };
      let Ok(rel) = Rel::parse(rel) else { continue };
      if rel == Rel::Supersedes || rel == Rel::About {
        continue;
      }
      match lookup(memory, target.trim())? {
        Some(dst) if dst.id != id => {
          memory.store.put_edge(&EdgeRow {
            src: id,
            dst: dst.id,
            rel,
            origin: Origin::Explicit,
            note: None,
            created_at: now,
          })?;
          report.links += 1;
        }
        Some(_) => {}
        None => report.missing_links.push(format!("{dir}: {link}")),
      }
    }
    if let Some(new) = doc.get("superseded_by") {
      match lookup(memory, &new)? {
        Some(new_row) if new_row.id != id => {
          if let Some(mut old) = memory.store.fact(id)?
            && old.superseded_by != Some(new_row.id)
          {
            old.superseded_by = Some(new_row.id);
            memory.store.update_fact(&old)?;
          }
          memory.store.put_edge(&EdgeRow {
            src: new_row.id,
            dst: id,
            rel: Rel::Supersedes,
            origin: Origin::Explicit,
            note: doc.get("superseded_reason"),
            created_at: now,
          })?;
          report.links += 1;
        }
        Some(_) => {}
        None => report
          .missing_links
          .push(format!("{dir}: superseded_by {new}")),
      }
    }
  }
  Ok(report)
}

/// Finds or creates the region an exported folder describes.
fn import_region(
  memory: &mut Memory,
  kind: RegionKind,
  doc: &Doc,
  imported: &HashMap<String, RegionRow>,
  now: i64,
) -> Result<RegionRow> {
  let key = doc.get("key").unwrap_or_default();
  if kind == RegionKind::Global {
    return memory
      .store
      .find_region(RegionKind::Global, "")?
      .context("no global region");
  }
  if key.is_empty() {
    bail!("no key");
  }
  let region = match memory.store.find_region(kind, &key)? {
    Some(region) => region,
    None => {
      let mut row = RegionRow {
        id: 0,
        kind,
        key: key.clone(),
        name: doc.get("name").unwrap_or_else(|| key.clone()),
        path: doc.get("path"),
        remote: doc.get("remote"),
        created_at: now,
      };
      row.id = memory.store.put_region(&row)?;
      row
    }
  };
  if kind == RegionKind::Workspace {
    let projects: Vec<RegionId> = doc
      .list("projects")
      .iter()
      .filter_map(|d| imported.get(d).map(|r| r.id))
      .collect();
    memory.store.add_workspace_projects(region.id, &projects)?;
  }
  Ok(region)
}

fn md_files(dir: &Path) -> Result<Vec<PathBuf>> {
  let mut files: Vec<PathBuf> = std::fs::read_dir(dir)?
    .filter_map(|e| e.ok().map(|e| e.path()))
    .filter(|p| {
      p.is_file()
        && p.extension().is_some_and(|e| e == "md")
        && p.file_name().is_some_and(|n| n != INDEX_FILE)
    })
    .collect();
  files.sort();
  Ok(files)
}

/// Imports one fact file into `region`. Returns the fact and its document
/// for the second pass, or `None` when it was a conflict.
fn import_fact(
  memory: &mut Memory,
  region: &RegionRow,
  file: &Path,
  report: &mut ImportReport,
) -> Result<Option<(FactId, Doc)>> {
  let text = std::fs::read_to_string(file)?;
  let stem = file
    .file_stem()
    .map(|s| s.to_string_lossy().into_owned())
    .unwrap_or_default();
  let doc = match Doc::parse(&text) {
    Some(doc) => doc,
    None => Doc {
      meta: BTreeMap::new(),
      body: text.trim_end().to_string(),
    },
  };
  let name = match doc.get("name") {
    Some(n) if validate_name(&n).is_ok() => n,
    _ => slugify(&stem),
  };
  validate_name(&name)?;
  let kind = match doc.get("kind").or_else(|| doc.get("type")) {
    Some(k) => Kind::parse(&k)?,
    None => Kind::Note,
  };
  let description = doc
    .get("description")
    .or_else(|| doc.get("name").filter(|n| *n != name))
    .unwrap_or_else(|| name.replace('-', " "));
  let importance = match doc.get("importance") {
    Some(i) => Some(i.parse::<u8>().context("bad importance")?),
    None => None,
  };
  let about = doc.list("about");
  let trigger = match doc.get("trigger") {
    Some(t) => Some(Trigger::parse(&t)?),
    None => None,
  };
  let done_at = doc.get("done").and_then(|t| parse_timestamp(&t));
  if let Some(existing) = memory.store.find_fact(region.id, &name)? {
    let mut stored_about: Vec<String> = memory
      .store
      .about(existing.id)?
      .into_iter()
      .filter(|(_, o)| *o == Origin::Explicit)
      .map(|(e, _)| e.to_string())
      .collect();
    stored_about.sort();
    let mut wanted_about: Vec<String> = about
      .iter()
      .filter_map(|a| Entity::parse(a).ok().map(|e| e.to_string()))
      .collect();
    wanted_about.sort();
    let same = existing.kind == kind
      && existing.description == description.trim()
      && existing.body == doc.body.trim_end()
      && existing.importance == importance.unwrap_or(existing.importance)
      && stored_about == wanted_about
      && existing.reminder.as_ref().and_then(|r| r.trigger.clone()) == trigger
      && existing.reminder.as_ref().and_then(|r| r.done_at) == done_at;
    if same {
      report.unchanged += 1;
      return Ok(Some((existing.id, doc)));
    }
    report.conflicts.push(format!(
      "{}/{name}: differs from the stored memory; kept the stored one",
      region_label(region)
    ));
    return Ok(None);
  }
  let input = RememberInput {
    name,
    description,
    body: doc.body.clone(),
    kind: Some(kind),
    importance,
    region: None,
    about: (!about.is_empty()).then_some(about),
    source: Some(doc.get("source").unwrap_or_else(|| "import".into())),
    created_at: doc.get("created").and_then(|t| parse_timestamp(&t)),
    updated_at: doc.get("updated").and_then(|t| parse_timestamp(&t)),
    trigger,
    done_at,
  };
  let done = memory.remember_in(region, input)?;
  report.added += 1;
  Ok(Some((done.fact.id, doc)))
}

fn region_label(region: &RegionRow) -> String {
  match region.kind {
    RegionKind::Global => "global".to_string(),
    kind => format!("{kind}-{}", slugify(&region.name)),
  }
}

/// A flat folder of Markdown files (e.g. Claude Code's memory folder):
/// every file becomes a fact in the handle's default region; a
/// frontmatter `region:` (or `scope:`) picks another one the handle sees.
fn import_flat(memory: &mut Memory, dir: &Path) -> Result<ImportReport> {
  let mut report = ImportReport::default();
  let files = md_files(dir)?;
  if files.is_empty() {
    bail!("{} has no memory files", dir.display());
  }
  memory.batch(|m| {
    for file in files {
      let label = file
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned();
      let text = std::fs::read_to_string(&file)?;
      let wanted = Doc::parse(&text)
        .and_then(|d| d.get("region").or_else(|| d.get("scope")))
        .and_then(|r| RegionKind::parse(&r).ok());
      let region = match m.import_target(wanted) {
        Ok(region) => region,
        Err(e) => {
          report.refused.push(format!("{label}: {e:#}"));
          continue;
        }
      };
      if let Err(e) = import_fact(m, &region, &file, &mut report) {
        report.refused.push(format!("{label}: {e:#}"));
      }
    }
    Ok(())
  })?;
  Ok(report)
}

impl Memory {
  fn import_target(&self, wanted: Option<RegionKind>) -> Result<RegionRow> {
    if self.view.all {
      // The admin handle: global, or the only region of that kind.
      let kind = wanted.unwrap_or(RegionKind::Global);
      let matching: Vec<RegionRow> = self
        .view_regions()
        .into_iter()
        .filter(|r| r.kind == kind)
        .collect();
      return match matching.as_slice() {
        [one] => Ok(one.clone()),
        [] => bail!("there is no {kind} region to import into"),
        _ => bail!("several {kind} regions; export format needed"),
      };
    }
    self.target_region(wanted)
  }
}
