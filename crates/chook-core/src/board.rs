//! The team board: what the orchestrator and its helpers tell each other
//! while they work. Each entry has an author (the helper's name, or
//! `orchestrator`), a kind ([`BoardKind`]: decision, interface, claim,
//! question, note), a text, the paths it is about and a time.
//!
//! # Where it lives
//!
//! One muninn database per project, beside the memory's knowledge
//! layers: `<memory>/boards/<project>-<hash of the project key>/`, keyed
//! like the project layer ([`crate::memory::project::project_key`]), so
//! every clone and every helper of a project finds the same one. It is
//! not a layer: recall, the memory index and `chook --memory` never see
//! it. Its `records` collection holds the entries (`b/<id>`) and a
//! counter (`meta`); a `vec-...` collection per embedding model holds
//! their vectors, as in the layers.
//!
//! Each conversation of the main agent has a board of its own inside
//! that database (entries are tagged with the conversation's id), kept as
//! long as the conversation: resuming it brings the board back. Entries
//! older than [`MAX_AGE_DAYS`] are dropped when a session opens the
//! board. Ids count up per project, so `#12` names one entry for good.
//!
//! Only the main session writes the board: helpers post through their
//! orchestrator (see [`crate::team`]), which knows who they are. Several
//! main sessions of one project take turns like the memory's processes
//! do ([`crate::memory::layers::open`]).
//!
//! # Claims
//!
//! A `claim` says "I am changing these files". Posting one compares its
//! paths with the claims other authors posted on the same board: a path
//! overlaps another when they are the same file, one is a folder of the
//! other, or one is a glob (`src/api/*.rs`, `docs/**`) that matches the
//! other. [`Board::post`] returns the overlaps; the team tells both
//! sides and the orchestrator.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{Context as _, Result, anyhow, bail};
use chook_protocol::{BoardEntry, BoardKind};
use muninn::{Document, Filter, Id, Query};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::memory::embed::Embedder;
use crate::memory::layers;
use crate::memory::project::{project_key, project_name};
use crate::memory::store::{VectorModel, text_hash};
use crate::memory::types::ProjectRef;

/// The folder of the boards, in the memory folder.
pub const DIR_NAME: &str = "boards";
/// The board's identity, in its folder.
const META_FILE: &str = "board.json";
/// The id of the document that counts the entries.
const COUNTER: &str = "meta";
/// Entries older than this are dropped when the board is opened.
pub const MAX_AGE_DAYS: i64 = 90;
/// Most characters of an entry's text.
pub const MAX_TEXT: usize = 2000;
/// Most paths of an entry.
pub const MAX_PATHS: usize = 50;
/// The weight of meaning against words in a search, as in recall.
const MEANING_WEIGHT: f32 = 0.7;
/// How long a write waits for another process's turn.
const BUSY: Duration = layers::BUSY_TIMEOUT;

/// `board.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Meta {
  key: String,
  name: String,
  created_at: i64,
}

/// A claim of someone else that overlaps a new one.
#[derive(Debug, Clone, PartialEq)]
pub struct Overlap {
  /// The other claim.
  pub entry: BoardEntry,
  /// The paths that overlap: (the new claim's, the other's).
  pub paths: Vec<(String, String)>,
}

/// What [`Board::post`] did.
#[derive(Debug, Clone, PartialEq)]
pub struct Posted {
  pub entry: BoardEntry,
  /// For a claim: the claims of others it overlaps.
  pub overlaps: Vec<Overlap>,
}

/// The team boards of one project.
pub struct Board {
  dir: PathBuf,
  embedder: Mutex<Option<Arc<dyn Embedder>>>,
}

/// Seconds since 1970.
pub fn now() -> i64 {
  std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .map(|d| d.as_secs() as i64)
    .unwrap_or(0)
}

/// The folder of `project`'s boards in the memory folder `memory`.
pub fn folder(memory: &Path, project: &ProjectRef) -> PathBuf {
  let key = project_key(project);
  let slug: String = project_name(project)
    .chars()
    .map(|c| {
      if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
        c.to_ascii_lowercase()
      } else {
        '-'
      }
    })
    .take(40)
    .collect();
  let slug = slug.trim_matches('-');
  let slug = if slug.is_empty() { "project" } else { slug };
  memory
    .join(DIR_NAME)
    .join(format!("{slug}-{:016x}", text_hash(&key)))
}

/// The schema of the entries: the text searched (the text, and what it
/// is about: paths, author, kind) and the fields filters use.
fn schema() -> muninn::Schema {
  use muninn::FieldSpec;
  muninn::Schema::text(["text", "about"])
    .analyzer(muninn::AnalyzerConfig::default().fold_diacritics(true))
    .filterable(FieldSpec::keyword("t"))
    .filterable(FieldSpec::keyword("board"))
    .filterable(FieldSpec::keyword("kind"))
    .filterable(FieldSpec::keyword("author"))
    .filterable(FieldSpec::integer("id"))
    .filterable(FieldSpec::integer("at"))
}

fn doc_id(id: u64) -> Id {
  Id::from(format!("b/{id}"))
}

/// A path as claims compare it: forward slashes, no `./` in front, no
/// `/` at the end.
pub fn normalize_path(path: &str) -> String {
  let mut p = path.trim().replace('\\', "/");
  while let Some(rest) = p.strip_prefix("./") {
    p = rest.to_string();
  }
  while p.contains("//") {
    p = p.replace("//", "/");
  }
  p.trim_end_matches('/').to_string()
}

fn is_glob(path: &str) -> bool {
  path.contains(['*', '?', '['])
}

fn glob_matches(pattern: &str, path: &str) -> bool {
  globset::GlobBuilder::new(pattern)
    .literal_separator(true)
    .build()
    .map(|g| g.compile_matcher().is_match(path))
    .unwrap_or(false)
}

/// Whether two claimed paths overlap (see the module docs).
pub fn overlaps(a: &str, b: &str) -> bool {
  let (a, b) = (normalize_path(a), normalize_path(b));
  if a.is_empty() || b.is_empty() {
    return false;
  }
  if a == b
    || a.starts_with(&format!("{b}/"))
    || b.starts_with(&format!("{a}/"))
  {
    return true;
  }
  (is_glob(&a) && glob_matches(&a, &b))
    || (is_glob(&b) && glob_matches(&b, &a))
    || (is_glob(&a) && is_glob(&b) && a == b)
}

/// The overlapping pairs of two lists of paths.
fn overlapping(mine: &[String], theirs: &[String]) -> Vec<(String, String)> {
  let mut out = Vec::new();
  for a in mine {
    for b in theirs {
      if overlaps(a, b) {
        out.push((a.clone(), b.clone()));
      }
    }
  }
  out
}

fn entry_of(doc: &Document) -> Option<BoardEntry> {
  let p = &doc.payload;
  if p["t"] != "entry" {
    return None;
  }
  Some(BoardEntry {
    id: p["id"].as_u64()?,
    author: p["author"].as_str()?.to_string(),
    workspace: p["workspace"].as_str().map(str::to_string),
    kind: BoardKind::parse(p["kind"].as_str()?)?,
    text: p["text"].as_str()?.to_string(),
    paths: p["paths"]
      .as_array()
      .map(|a| {
        a.iter()
          .filter_map(|v| v.as_str().map(str::to_string))
          .collect()
      })
      .unwrap_or_default(),
    at: p["at"].as_i64().unwrap_or(0),
    promoted: p["promoted"].as_str().map(str::to_string),
  })
}

fn entry_doc(board: &str, e: &BoardEntry) -> Document {
  let about = format!("{} {} {}", e.paths.join(" "), e.author, e.kind.name());
  Document::new(doc_id(e.id))
    .text("text", e.text.clone())
    .text("about", about)
    .payload(json!({
      "t": "entry",
      "board": board,
      "id": e.id,
      "author": e.author,
      "workspace": e.workspace,
      "kind": e.kind.name(),
      "text": e.text,
      "paths": e.paths,
      "at": e.at,
      "promoted": e.promoted,
    }))
}

fn board_filter(board: &str, kind: Option<BoardKind>) -> Filter {
  let mut f = Filter::eq("t", "entry") & Filter::eq("board", board);
  if let Some(k) = kind {
    f = f & Filter::eq("kind", k.name());
  }
  f
}

impl Board {
  /// Opens (and on first use creates) the boards of `project` in the
  /// memory folder `memory`, dropping entries older than
  /// [`MAX_AGE_DAYS`].
  pub fn open(memory: &Path, project: &ProjectRef) -> Result<Board> {
    let dir = folder(memory, project);
    if !dir.join(META_FILE).is_file() {
      let meta = Meta {
        key: project_key(project),
        name: project_name(project),
        created_at: now(),
      };
      layers::with_create_lock(memory, || create(&dir, &meta))?;
    }
    let board = Board {
      dir,
      embedder: Mutex::new(None),
    };
    board.prune(now() - MAX_AGE_DAYS * 24 * 3600)?;
    Ok(board)
  }

  /// Where it is.
  pub fn path(&self) -> &Path {
    &self.dir
  }

  /// Uses `embedder` for meaning search and gives new entries vectors.
  pub fn set_embedder(&self, embedder: Option<Arc<dyn Embedder>>) {
    *self.embedder.lock().unwrap_or_else(|e| e.into_inner()) = embedder;
  }

  fn embedder(&self) -> Option<Arc<dyn Embedder>> {
    self
      .embedder
      .lock()
      .unwrap_or_else(|e| e.into_inner())
      .clone()
  }

  fn open_db(&self, write: bool) -> Result<layers::Opened> {
    layers::open(&self.dir, write, Instant::now() + BUSY)
  }

  /// Posts an entry on `board` (a conversation's id). For a claim, also
  /// finds the claims of other authors on that board it overlaps.
  pub fn post(
    &self,
    board: &str,
    author: &str,
    workspace: Option<&str>,
    kind: BoardKind,
    text: &str,
    paths: &[String],
  ) -> Result<Posted> {
    let text = text.trim();
    if text.is_empty() {
      bail!("the text is empty");
    }
    if text.chars().count() > MAX_TEXT {
      bail!("the text is longer than {MAX_TEXT} characters; keep it short");
    }
    if paths.len() > MAX_PATHS {
      bail!("more than {MAX_PATHS} paths; name folders or globs instead");
    }
    let paths: Vec<String> = paths
      .iter()
      .map(|p| normalize_path(p))
      .filter(|p| !p.is_empty())
      .collect();
    if kind == BoardKind::Claim && paths.is_empty() {
      bail!("a claim needs the paths it is about");
    }
    // The vector before the database is taken: a provider may be slow.
    let vector = self.embedder().filter(|e| e.ready()).and_then(|e| {
      let model = e.model()?;
      let v = e.passages(&[text.to_string()]).ok()?.pop()?;
      Some((model, v))
    });
    let opened = self.open_db(true)?;
    let records = &opened.records;
    let next = records
      .get(&Id::from(COUNTER))?
      .and_then(|d| d.payload["next"].as_u64())
      .unwrap_or(1);
    let entry = BoardEntry {
      id: next,
      author: author.to_string(),
      workspace: workspace.map(str::to_string),
      kind,
      text: text.to_string(),
      paths,
      at: now(),
      promoted: None,
    };
    let mut overlaps = Vec::new();
    if kind == BoardKind::Claim {
      let filter = board_filter(board, Some(BoardKind::Claim));
      for doc in records.scan(Some(&filter))? {
        let Some(other) = entry_of(&doc?) else {
          continue;
        };
        if other.author == author {
          continue;
        }
        let pairs = overlapping(&entry.paths, &other.paths);
        if !pairs.is_empty() {
          overlaps.push(Overlap {
            entry: other,
            paths: pairs,
          });
        }
      }
    }
    records.write(
      &[
        entry_doc(board, &entry),
        Document::new(COUNTER).payload(json!({"t": "meta", "next": next + 1})),
      ],
      &[],
    )?;
    if let Some((model, v)) = vector
      && v.len() == model.dims
    {
      // Without a vector the entry is still found by its words.
      let _ = vectors(&opened, &model, true)
        .and_then(|c| Ok(c.upsert(&[Document::new(next).vector(v)])?));
    }
    Ok(Posted { entry, overlaps })
  }

  /// The entries of `board` after id `since`, of `kind`, oldest first.
  pub fn list(
    &self,
    board: &str,
    since: Option<u64>,
    kind: Option<BoardKind>,
  ) -> Result<Vec<BoardEntry>> {
    let opened = self.open_db(false)?;
    let mut out: Vec<BoardEntry> = Vec::new();
    for doc in opened.records.scan(Some(&board_filter(board, kind)))? {
      if let Some(e) = entry_of(&doc?)
        && since.is_none_or(|s| e.id > s)
      {
        out.push(e);
      }
    }
    out.sort_by_key(|e| e.id);
    Ok(out)
  }

  /// The entries of `board` that match `query` best, by their words and
  /// (with an embedding model) their meaning; at most `limit`.
  pub fn search(
    &self,
    board: &str,
    query: &str,
    kind: Option<BoardKind>,
    limit: usize,
  ) -> Result<Vec<BoardEntry>> {
    let query = query.trim();
    if query.is_empty() {
      return Ok(
        self
          .list(board, None, kind)?
          .into_iter()
          .rev()
          .take(limit)
          .collect(),
      );
    }
    let limit = limit.max(1);
    let opened = self.open_db(false)?;
    let entries: HashMap<u64, BoardEntry> = {
      let mut map = HashMap::new();
      for doc in opened.records.scan(Some(&board_filter(board, kind)))? {
        if let Some(e) = entry_of(&doc?) {
          map.insert(e.id, e);
        }
      }
      map
    };
    if entries.is_empty() {
      return Ok(Vec::new());
    }
    let mut text_hits = Vec::new();
    let q = Query::text(query)
      .fields(["text", "about"])
      .boost("text", 2.0)
      .k(limit * 3)
      .filter(board_filter(board, kind));
    for hit in opened.records.search(&q)? {
      if let Id::Str(s) = &hit.id
        && let Some(id) = s.strip_prefix("b/").and_then(|n| n.parse().ok())
        && entries.contains_key(&id)
      {
        text_hits.push(muninn::SearchHit::new(id, hit.score));
      }
    }
    let mut vector_hits = Vec::new();
    if let Some(e) = self.embedder()
      && let (Some(model), Some(v)) = (e.model(), e.query(query).vector)
      && v.len() == model.dims
      && let Ok(c) = vectors(&opened, &model, false)
    {
      let floor = e.min_similarity().unwrap_or(0.0) as f32;
      let n = entries.len().max(1);
      for hit in c.search(&Query::vector(v).k(n))? {
        if let Id::U64(id) = hit.id
          && entries.contains_key(&id)
          && hit.score >= floor
        {
          vector_hits.push(muninn::SearchHit::new(id, hit.score));
        }
      }
      vector_hits.truncate(limit * 3);
    }
    let fused = if vector_hits.is_empty() {
      text_hits.truncate(limit);
      text_hits
    } else {
      muninn::Fusion::Weighted {
        vector: MEANING_WEIGHT,
        text: 1.0 - MEANING_WEIGHT,
      }
      .fuse(&vector_hits, &text_hits, limit)
    };
    Ok(
      fused
        .into_iter()
        .filter_map(|h| match h.id {
          Id::U64(id) => entries.get(&id).cloned(),
          Id::Str(_) => None,
        })
        .collect(),
    )
  }

  /// The entries of `board` with these ids, in that order; unknown ids
  /// are left out.
  pub fn get(&self, board: &str, ids: &[u64]) -> Result<Vec<BoardEntry>> {
    let opened = self.open_db(false)?;
    let mut out = Vec::new();
    for id in ids {
      if let Some(doc) = opened.records.get(&doc_id(*id))?
        && doc.payload["board"] == board
        && let Some(e) = entry_of(&doc)
      {
        out.push(e);
      }
    }
    Ok(out)
  }

  /// Records that entry `id` of `board` was kept as the memory note
  /// `note`.
  pub fn mark_promoted(&self, board: &str, id: u64, note: &str) -> Result<()> {
    let opened = self.open_db(true)?;
    let doc = opened
      .records
      .get(&doc_id(id))?
      .filter(|d| d.payload["board"] == board)
      .ok_or_else(|| anyhow!("there is no entry #{id} on this board"))?;
    let mut entry =
      entry_of(&doc).ok_or_else(|| anyhow!("entry #{id} is damaged"))?;
    entry.promoted = Some(note.to_string());
    opened.records.upsert(&[entry_doc(board, &entry)])?;
    Ok(())
  }

  /// Drops the entries posted before `before` (and their vectors).
  fn prune(&self, before: i64) -> Result<usize> {
    let old: Vec<u64> = {
      let opened = self.open_db(false)?;
      let filter = Filter::eq("t", "entry") & Filter::lt("at", before);
      let mut ids = Vec::new();
      for doc in opened.records.scan(Some(&filter))? {
        if let Some(e) = entry_of(&doc?) {
          ids.push(e.id);
        }
      }
      ids
    };
    if old.is_empty() {
      return Ok(0);
    }
    let opened = self.open_db(true)?;
    let docs: Vec<Id> = old.iter().map(|id| doc_id(*id)).collect();
    opened.records.delete(&docs)?;
    for name in opened.db.list_collections()? {
      if name.starts_with("vec-")
        && let Ok(c) = opened.db.collection(&name)
      {
        let ids: Vec<Id> = old.iter().map(|id| Id::from(*id)).collect();
        let _ = c.delete(&ids);
      }
    }
    Ok(old.len())
  }
}

/// The vector collection of `model`, created when `write` allows.
fn vectors(
  opened: &layers::Opened,
  model: &VectorModel,
  write: bool,
) -> Result<muninn::Collection> {
  let name = layers::vector_collection(model);
  match opened.db.collection(&name) {
    Ok(c) => Ok(c),
    Err(_) if write => Ok(
      opened
        .db
        .create_collection(&name, layers::vector_schema(model))?,
    ),
    Err(e) => Err(anyhow!(e)),
  }
}

/// Creates the board's folder with its database, under a temporary name
/// that is renamed, so a half-made board is never opened. Call it holding
/// the memory's creation lock.
fn create(dir: &Path, meta: &Meta) -> Result<()> {
  if dir.join(META_FILE).is_file() {
    return Ok(());
  }
  let parent = dir
    .parent()
    .ok_or_else(|| anyhow!("bad board folder {}", dir.display()))?;
  layers::create_private_dir(parent)?;
  let name = dir
    .file_name()
    .map(|n| n.to_string_lossy().into_owned())
    .unwrap_or_default();
  let tmp = parent.join(format!(".creating-{name}"));
  let _ = std::fs::remove_dir_all(&tmp);
  std::fs::create_dir_all(&tmp)
    .with_context(|| format!("cannot create {}", tmp.display()))?;
  layers::make_private(&tmp);
  {
    let db = muninn::Database::open(&tmp, layers::options())
      .with_context(|| format!("cannot create {}", tmp.display()))?;
    db.create_collection(layers::RECORDS, schema())?;
  }
  let text = serde_json::to_string_pretty(meta)? + "\n";
  std::fs::write(tmp.join(META_FILE), text)
    .with_context(|| format!("cannot write {}", tmp.display()))?;
  std::fs::rename(&tmp, dir).with_context(|| {
    format!("cannot move {} to {}", tmp.display(), dir.display())
  })?;
  Ok(())
}

/// One line per entry, for the models: `#12 [interface] api: text
/// (paths: a, b)`, with `· kept as note x` for promoted ones.
pub fn describe(entries: &[BoardEntry]) -> String {
  entries
    .iter()
    .map(describe_one)
    .collect::<Vec<_>>()
    .join("\n")
}

pub fn describe_one(e: &BoardEntry) -> String {
  let mut line =
    format!("#{} [{}] {}: {}", e.id, e.kind.name(), e.author, e.text);
  if !e.paths.is_empty() {
    line.push_str(&format!(" (paths: {})", e.paths.join(", ")));
  }
  if let Some(note) = &e.promoted {
    line.push_str(&format!(" · kept as note [{note}]"));
  }
  line
}

#[cfg(test)]
mod tests {
  use super::*;

  fn open() -> (tempfile::TempDir, Board) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("shop");
    std::fs::create_dir_all(&root).unwrap();
    let project = ProjectRef::at(&root).with_remote("git@host:me/shop.git");
    let board = Board::open(&tmp.path().join("memory"), &project).unwrap();
    (tmp, board)
  }

  fn paths(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
  }

  #[test]
  fn paths_overlap_as_files_folders_and_globs() {
    assert!(overlaps("lib.rs", "./lib.rs"));
    assert!(overlaps("src", "src/api/x.rs"));
    assert!(overlaps("src/api/x.rs", "src/"));
    assert!(overlaps("src\\api\\x.rs", "src/api/x.rs"));
    assert!(overlaps("src/api/*.rs", "src/api/x.rs"));
    assert!(overlaps("docs/**", "docs/a/b.md"));
    assert!(!overlaps("src/api/*.rs", "src/api/v2/x.rs"));
    assert!(!overlaps("src/a.rs", "src/ab.rs"));
    assert!(!overlaps("src/a", "src/ab/c.rs"));
    assert!(!overlaps("", "x"));
    assert_eq!(normalize_path(" ./a//b/ "), "a/b");
  }

  #[test]
  fn entries_are_posted_listed_searched_and_kept_per_board() {
    let (_tmp, board) = open();
    let a = board
      .post(
        "s1",
        "api",
        Some("shop-api"),
        BoardKind::Interface,
        "price() returns u32 cents",
        &paths(&["src/lib.rs"]),
      )
      .unwrap();
    assert_eq!(a.entry.id, 1);
    assert!(a.overlaps.is_empty());
    board
      .post(
        "s1",
        "orchestrator",
        None,
        BoardKind::Decision,
        "Prices are integer cents everywhere",
        &[],
      )
      .unwrap();
    // Another conversation's board shares the counter, not the entries.
    let other = board
      .post("s2", "web", None, BoardKind::Note, "unrelated", &[])
      .unwrap();
    assert_eq!(other.entry.id, 3);
    let all = board.list("s1", None, None).unwrap();
    assert_eq!(all.iter().map(|e| e.id).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(all[0].workspace.as_deref(), Some("shop-api"));
    assert_eq!(board.list("s1", Some(1), None).unwrap().len(), 1);
    assert_eq!(
      board.list("s1", None, Some(BoardKind::Decision)).unwrap()[0].id,
      2
    );
    // Words find entries, also by path and author.
    let found = board.search("s1", "cents", None, 5).unwrap();
    assert_eq!(found.len(), 2, "{found:?}");
    let by_path = board.search("s1", "lib.rs", None, 5).unwrap();
    assert_eq!(by_path[0].id, 1, "{by_path:?}");
    assert!(board.search("s1", "unrelated", None, 5).unwrap().is_empty());
    assert_eq!(board.get("s1", &[2, 3, 1]).unwrap().len(), 2);
    board.mark_promoted("s1", 1, "price-in-cents").unwrap();
    let kept = board.get("s1", &[1]).unwrap();
    assert_eq!(kept[0].promoted.as_deref(), Some("price-in-cents"));
    assert!(describe(&kept).contains("kept as note [price-in-cents]"));
    assert!(board.mark_promoted("s2", 1, "x").is_err());
    // Bad entries are refused.
    assert!(
      board
        .post("s1", "a", None, BoardKind::Note, " ", &[])
        .is_err()
    );
    assert!(
      board
        .post("s1", "a", None, BoardKind::Claim, "x", &[])
        .is_err()
    );
  }

  #[test]
  fn claims_of_others_that_overlap_are_found() {
    let (_tmp, board) = open();
    let api = board
      .post(
        "s1",
        "api",
        None,
        BoardKind::Claim,
        "changing price()",
        &paths(&["src/lib.rs", "src/money/"]),
      )
      .unwrap();
    assert!(api.overlaps.is_empty());
    // Its own claims never overlap.
    let again = board
      .post(
        "s1",
        "api",
        None,
        BoardKind::Claim,
        "more",
        &paths(&["src"]),
      )
      .unwrap();
    assert!(again.overlaps.is_empty());
    let web = board
      .post(
        "s1",
        "web",
        None,
        BoardKind::Claim,
        "adding the currency",
        &paths(&["./src/money/fmt.rs", "web/index.html"]),
      )
      .unwrap();
    assert_eq!(web.overlaps.len(), 2, "{:?}", web.overlaps);
    assert_eq!(
      web.overlaps[0].paths,
      [("src/money/fmt.rs".to_string(), "src/money".to_string())]
    );
    assert_eq!(web.overlaps[1].entry.text, "more");
    // Other boards do not count.
    let elsewhere = board
      .post("s2", "docs", None, BoardKind::Claim, "x", &paths(&["src"]))
      .unwrap();
    assert!(elsewhere.overlaps.is_empty());
  }

  #[test]
  fn old_entries_go_when_the_board_is_opened() {
    let tmp = tempfile::tempdir().unwrap();
    let project = ProjectRef::at(tmp.path());
    let memory = tmp.path().join("memory");
    let board = Board::open(&memory, &project).unwrap();
    board
      .post("s1", "a", None, BoardKind::Note, "fresh", &[])
      .unwrap();
    board
      .post("s1", "a", None, BoardKind::Note, "old", &[])
      .unwrap();
    assert_eq!(board.prune(now() + 10).unwrap(), 2);
    assert!(board.list("s1", None, None).unwrap().is_empty());
    // The counter goes on: an id never names two entries.
    let next = board
      .post("s1", "a", None, BoardKind::Note, "new", &[])
      .unwrap();
    assert_eq!(next.entry.id, 3);
    drop(board);
    let again = Board::open(&memory, &project).unwrap();
    assert_eq!(again.list("s1", None, None).unwrap().len(), 1);
    assert!(again.path().starts_with(memory.join(DIR_NAME)));
  }
}
