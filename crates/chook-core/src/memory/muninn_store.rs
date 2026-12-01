//! The muninn implementation of [`MemoryStore`]: one muninn database per
//! knowledge layer instance (see [`super::layers`] for the folders and
//! how processes take turns).
//!
//! # Records
//!
//! A layer's `records` collection holds its facts and the links stored
//! with it, as documents:
//!
//! - `meta`: the layer's revision (raised by every change) and epoch (new
//!   when the layer is created), so a process sees at a glance whether
//!   another one changed it.
//! - `f/<id>`: a fact. Its name, description and body are the text fields
//!   recall searches (BM25, the name weighted 4, the description 2, the
//!   body 1); everything else is the payload, including the entities it
//!   is about and its dangling `[[links]]`, which only the fact's own
//!   writer changes. `kind`, `importance`, `superseded`, `paths`, `tags`,
//!   `created`, `updated`, a reminder's `trigger` and `state` are
//!   filterable.
//! - `e/<src>/<dst>/<rel>`: a link between two facts. It is stored in the
//!   layer of its source when the writer may write that, else in the
//!   layer of its target, so a helper can link its notes to project facts
//!   it may only read.
//!
//! Fact ids are random 52-bit numbers (they fit a JSON number), unique
//! across all layers, and stay the same when a fact moves to another
//! layer (copied there, then deleted here).
//!
//! # In memory
//!
//! A process keeps the records of the layers it uses in memory and reads
//! from there; muninn answers the searches. At the start of every scope
//! it opens the layers' databases (read-only where it may not write) and
//! reloads a layer only when its revision changed. A transaction changes
//! the copy in memory, recording how to undo each change per nesting
//! level (a rollback undoes only its own level), and at the end writes
//! every changed layer in one atomic muninn batch. A transaction that
//! touches several layers is atomic per layer: a move copies before it
//! deletes, so a crash in between leaves the fact in both layers, never
//! in none, and the copy with the later update time wins on the next
//! load.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::hash::{BuildHasher, Hasher};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context as _, Result, anyhow, bail};
use muninn::{Document, Filter, Id, Query};
use serde_json::{Value, json};

use super::layers::{self, LayerInfo, LayerMeta, Opened};
use super::store::{
  EdgeRow, FactId, FactRow, MemoryStore, Neighbour, Origin, RegionId,
  RegionRow, SearchHit, StoreStats, Term, VectorModel, VectorTodo, text_hash,
  vector_text,
};
use super::types::{
  Entity, EntityKind, Kind, RegionKind, Rel, Reminder, Trigger,
};

/// Ids stay below 2^52, so they survive JSON numbers in any language.
const ID_BITS: u32 = 52;
/// The error a read-only handle gives for any write.
const READ_ONLY: &str = "memory: this handle is readonly";
/// The error a confined handle gives for a write outside its layers.
const CONFINED: &str = "memory: this handle may not write that region";
/// The weight of meaning against words in hybrid recall.
const MEANING_WEIGHT: f32 = 0.7;
/// Most words one prefix of a query stands for.
const PREFIX_WORDS: usize = 24;
/// A layer's log is written into a segment beyond this many documents.
const FLUSH_DOCS: u64 = 400;
/// A layer's segments are merged beyond this many.
const MAX_SEGMENTS: usize = 6;

/// A random id below 2^52, never 0.
pub fn random_id() -> i64 {
  loop {
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(
      std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0),
    );
    let id = (h.finish() >> (64 - ID_BITS)) as i64;
    if id > layers::GLOBAL_ID {
      return id;
    }
  }
}

/// A fact as kept in memory: the row plus what is stored with it.
#[derive(Debug, Clone, PartialEq)]
pub(super) struct FactRec {
  pub row: FactRow,
  pub about: BTreeMap<Entity, Origin>,
  pub dangling: BTreeSet<String>,
}

type EdgeKey = (FactId, FactId, Rel);

/// What one layer holds.
#[derive(Debug, Default)]
struct State {
  facts: BTreeMap<FactId, FactRec>,
  names: HashMap<String, FactId>,
  edges: BTreeMap<EdgeKey, EdgeRow>,
  /// Fact id → hash of the text its current vector was made from.
  vectors: HashMap<FactId, u64>,
  /// The words of the facts with how often they occur, for prefixes;
  /// made when first needed, dropped when a fact changes.
  vocab: std::cell::OnceCell<BTreeMap<String, usize>>,
}

impl State {
  fn vocab(&self) -> &BTreeMap<String, usize> {
    self.vocab.get_or_init(|| {
      let mut words: BTreeMap<String, usize> = BTreeMap::new();
      for f in self.facts.values() {
        for text in [&f.row.name, &f.row.description, &f.row.body] {
          for w in text
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
          {
            *words.entry(w.to_lowercase()).or_default() += 1;
          }
        }
      }
      words
    })
  }
}

/// A layer this handle uses.
struct Layer {
  info: LayerInfo,
  /// `(rev, epoch)` of what is in memory; `None` before the first load.
  seen: Option<(u64, u64)>,
  state: State,
}

/// One change, with what was there before (for the undo log).
enum Undo {
  Fact(RegionId, FactId, Option<FactRec>),
  Edge(RegionId, EdgeKey, Option<EdgeRow>),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum DocKey {
  Fact(FactId),
  Edge(FactId, FactId, Rel),
}

impl DocKey {
  fn id(&self) -> Id {
    match self {
      DocKey::Fact(id) => Id::from(format!("f/{id}")),
      DocKey::Edge(s, d, r) => Id::from(format!("e/{s}/{d}/{}", r.as_str())),
    }
  }
}

#[derive(Default)]
struct Tx {
  /// Undo records per nesting level, oldest first.
  levels: Vec<Vec<Undo>>,
  dirty: BTreeMap<RegionId, BTreeSet<DocKey>>,
  /// Layers to delete once the transaction is written.
  doomed: Vec<RegionId>,
}

struct Inner {
  /// Layers on disk, by id, as last scanned.
  registry: BTreeMap<RegionId, LayerInfo>,
  layers: BTreeMap<RegionId, Layer>,
  /// `None`: every layer is writable (unless the store is read-only).
  writable: Option<BTreeSet<RegionId>>,
  /// Databases open for the current scope.
  open: BTreeMap<RegionId, Opened>,
  /// Whether the open databases were opened for writing.
  open_write: bool,
  holds: usize,
  tx: Option<Tx>,
}

pub struct MuninnStore {
  dir: PathBuf,
  read_only: bool,
  vectors: Option<VectorModel>,
  inner: RefCell<Inner>,
}

fn ids_set(ids: &[RegionId]) -> HashSet<RegionId> {
  ids.iter().copied().collect()
}

impl MuninnStore {
  /// Opens the memory in `dir`. A writable store creates the folder and
  /// the global layer; a read-only one refuses a memory that does not
  /// exist yet. `vectors` is the embedding model whose vectors this
  /// handle stores and searches.
  pub fn open(
    dir: &Path,
    read_only: bool,
    vectors: Option<VectorModel>,
  ) -> Result<MuninnStore> {
    let has_global = dir.join("global").join(layers::LAYER_FILE).is_file();
    if read_only && !has_global {
      bail!("there is no memory yet at {}", dir.display());
    }
    if !read_only && !has_global {
      layers::with_create_lock(dir, || {
        if dir.join("global").join(layers::LAYER_FILE).is_file() {
          return Ok(());
        }
        let meta = LayerMeta {
          id: layers::GLOBAL_ID,
          kind: "global".into(),
          key: String::new(),
          name: "global".into(),
          path: None,
          remote: None,
          created_at: 0,
          projects: Vec::new(),
        };
        layers::create(dir, RegionKind::Global, &meta, vectors.as_ref())?;
        Ok(())
      })?;
    }
    let store = MuninnStore {
      dir: dir.to_path_buf(),
      read_only,
      vectors,
      inner: RefCell::new(Inner {
        registry: BTreeMap::new(),
        layers: BTreeMap::new(),
        writable: None,
        open: BTreeMap::new(),
        open_write: false,
        holds: 0,
        tx: None,
      }),
    };
    store.rescan()?;
    Ok(store)
  }

  pub fn path(&self) -> &Path {
    &self.dir
  }

  fn rescan(&self) -> Result<()> {
    let found = layers::scan(&self.dir)?;
    let mut inner = self.inner.borrow_mut();
    inner.registry = found.into_iter().map(|i| (i.meta.id, i)).collect();
    Ok(())
  }

  fn can_write(&self, inner: &Inner, id: RegionId) -> bool {
    !self.read_only && inner.writable.as_ref().is_none_or(|w| w.contains(&id))
  }

  fn check_write(&self, inner: &Inner, id: RegionId) -> Result<()> {
    if self.read_only {
      bail!(READ_ONLY);
    }
    if !self.can_write(inner, id) {
      bail!(CONFINED);
    }
    Ok(())
  }

  /// Makes sure the layers `ids` are in use; inside a scope, opens them.
  fn attach_ids(&self, ids: &[RegionId]) -> Result<()> {
    let missing: Vec<RegionId> = {
      let inner = self.inner.borrow();
      ids
        .iter()
        .copied()
        .filter(|id| !inner.layers.contains_key(id))
        .collect()
    };
    if missing.is_empty() {
      return Ok(());
    }
    if missing
      .iter()
      .any(|id| !self.inner.borrow().registry.contains_key(id))
    {
      self.rescan()?;
    }
    let mut inner = self.inner.borrow_mut();
    let mut added = Vec::new();
    for id in missing {
      let Some(info) = inner.registry.get(&id).cloned() else {
        continue;
      };
      inner.layers.insert(
        id,
        Layer {
          info,
          seen: None,
          state: State::default(),
        },
      );
      added.push(id);
    }
    if inner.holds > 0 {
      let write = inner.open_write;
      let deadline = Instant::now() + layers::BUSY_TIMEOUT;
      for id in added {
        let dir = inner.layers[&id].info.dir.clone();
        let w = write && self.can_write(&inner, id);
        let opened = layers::open(&dir, w, deadline)?;
        inner.open.insert(id, opened);
        self.refresh_one(&mut inner, id)?;
      }
    }
    Ok(())
  }

  /// Opens every layer in use, for writing where allowed and asked, in
  /// the order of their folders, and reloads what changed.
  fn enter(&self, write: bool) -> Result<()> {
    let mut inner = self.inner.borrow_mut();
    if inner.holds > 0 {
      if write && !inner.open_write && !self.read_only {
        if inner.tx.is_some() {
          bail!("memory: a write inside a read scope");
        }
        // Upgrade: reopen for writing, then reload what changed.
        inner.open.clear();
        self.open_all(&mut inner, true)?;
      }
      inner.holds += 1;
      return Ok(());
    }
    self.open_all(&mut inner, write && !self.read_only)?;
    inner.holds = 1;
    Ok(())
  }

  fn open_all(&self, inner: &mut Inner, write: bool) -> Result<()> {
    let mut order: Vec<(PathBuf, RegionId)> = inner
      .layers
      .iter()
      .map(|(id, l)| (l.info.dir.clone(), *id))
      .collect();
    order.sort();
    let deadline = Instant::now() + layers::BUSY_TIMEOUT;
    let mut opened = BTreeMap::new();
    for (dir, id) in order {
      let w = write && self.can_write(inner, id);
      match layers::open(&dir, w, deadline) {
        Ok(o) => {
          opened.insert(id, o);
        }
        // A layer deleted meanwhile (a dropped workspace) is no error.
        Err(_) if !dir.join(layers::LAYER_FILE).exists() => {
          inner.layers.remove(&id);
        }
        Err(e) => return Err(e),
      }
    }
    inner.open = opened;
    inner.open_write = write;
    let ids: Vec<RegionId> = inner.open.keys().copied().collect();
    for id in ids {
      self.refresh_one(inner, id)?;
    }
    Ok(())
  }

  fn exit(&self) {
    let mut inner = self.inner.borrow_mut();
    inner.holds = inner.holds.saturating_sub(1);
    if inner.holds == 0 {
      inner.open.clear();
    }
  }

  /// Runs `f` in a read scope.
  fn with_read<T>(&self, f: impl FnOnce(&Inner) -> Result<T>) -> Result<T> {
    self.enter(false)?;
    let out = f(&self.inner.borrow());
    self.exit();
    out
  }

  /// Reloads layer `id` if another process changed it.
  fn refresh_one(&self, inner: &mut Inner, id: RegionId) -> Result<()> {
    let Some(opened) = inner.open.get(&id) else {
      return Ok(());
    };
    let meta = opened.records.get(&Id::from("meta"))?;
    let seen = meta.map(|d| {
      (
        d.payload["rev"].as_u64().unwrap_or(0),
        d.payload["epoch"].as_u64().unwrap_or(0),
      )
    });
    let seen = seen.unwrap_or((0, 0));
    let layer = inner.layers.get(&id).expect("attached");
    if layer.seen == Some(seen) {
      return Ok(());
    }
    let state = load(opened, self.vectors.as_ref(), id)
      .with_context(|| format!("cannot read {}", layer.info.dir.display()))?;
    let layer = inner.layers.get_mut(&id).expect("attached");
    layer.state = state;
    layer.seen = Some(seen);
    // The same fact in two layers (a move interrupted by a crash): the
    // later copy wins, see `layer_of`.
    Ok(())
  }

  /// Where fact `id` lives (the later copy if a crash left two).
  fn layer_of(inner: &Inner, id: FactId) -> Option<RegionId> {
    let mut best: Option<(i64, RegionId)> = None;
    for (lid, l) in &inner.layers {
      if let Some(f) = l.state.facts.get(&id) {
        let key = (f.row.updated_at, *lid);
        if best.is_none_or(|b| key > b) {
          best = Some(key);
        }
      }
    }
    best.map(|b| b.1)
  }

  fn get_fact(inner: &Inner, id: FactId) -> Option<&FactRec> {
    let lid = Self::layer_of(inner, id)?;
    inner.layers[&lid].state.facts.get(&id)
  }

  /// Runs `f` inside a transaction (the caller's, or one of its own).
  fn write<T>(&self, f: impl FnOnce(&mut Inner) -> Result<T>) -> Result<T> {
    if self.read_only {
      bail!(READ_ONLY);
    }
    let own = self.inner.borrow().tx.is_none();
    if own {
      self.begin_tx()?;
    }
    let out = f(&mut self.inner.borrow_mut());
    if own {
      match &out {
        Ok(_) => self.commit_tx()?,
        Err(_) => self.rollback_tx(0),
      }
    }
    out
  }

  fn begin_tx(&self) -> Result<()> {
    if self.read_only {
      bail!(READ_ONLY);
    }
    self.enter(true)?;
    let mut inner = self.inner.borrow_mut();
    inner.tx = Some(Tx {
      levels: vec![Vec::new()],
      ..Tx::default()
    });
    Ok(())
  }

  fn commit_tx(&self) -> Result<()> {
    let result = self.persist();
    {
      let mut inner = self.inner.borrow_mut();
      if result.is_err()
        && let Some(tx) = inner.tx.take()
      {
        // Nothing reached the disk for the layers that failed; what did
        // is reloaded at the next scope.
        undo_all(&mut inner, tx.levels);
        for l in inner.layers.values_mut() {
          l.seen = None;
        }
      }
      inner.tx = None;
    }
    self.exit();
    result
  }

  fn rollback_tx(&self, depth: usize) {
    {
      let mut inner = self.inner.borrow_mut();
      let Some(tx) = inner.tx.as_mut() else {
        return;
      };
      if depth > 0 {
        let level = tx.levels.pop().unwrap_or_default();
        undo_all(&mut inner, vec![level]);
        return;
      }
      let tx = inner.tx.take().expect("tx");
      undo_all(&mut inner, tx.levels);
    }
    self.exit();
  }

  /// Writes every changed layer: the ones that gain documents first, so
  /// a move copies before it deletes.
  fn persist(&self) -> Result<()> {
    let mut guard = self.inner.borrow_mut();
    let inner = &mut *guard;
    let Some(tx) = inner.tx.as_ref() else {
      return Ok(());
    };
    let dirty = tx.dirty.clone();
    let doomed = tx.doomed.clone();
    let mut batches: Vec<(bool, RegionId, Vec<Document>, Vec<Id>)> = Vec::new();
    for (lid, keys) in &dirty {
      if doomed.contains(lid) {
        continue;
      }
      let Some(layer) = inner.layers.get(lid) else {
        continue;
      };
      let mut upserts = Vec::new();
      let mut deletes = Vec::new();
      for key in keys {
        match key {
          DocKey::Fact(id) => match layer.state.facts.get(id) {
            Some(f) => upserts.push(fact_doc(f)),
            None => deletes.push(key.id()),
          },
          DocKey::Edge(s, d, r) => match layer.state.edges.get(&(*s, *d, *r)) {
            Some(e) => upserts.push(edge_doc(e)),
            None => deletes.push(key.id()),
          },
        }
      }
      let gains = !upserts.is_empty();
      batches.push((gains, *lid, upserts, deletes));
    }
    batches.sort_by_key(|b| (!b.0, b.1));
    for (_, lid, mut upserts, deletes) in batches {
      let (rev, epoch) = inner.layers[&lid].seen.unwrap_or((0, 0));
      let epoch = if epoch == 0 {
        random_id() as u64
      } else {
        epoch
      };
      upserts.push(meta_doc(rev + 1, epoch));
      let opened = inner
        .open
        .get(&lid)
        .ok_or_else(|| anyhow!("memory: layer {lid} is not open"))?;
      opened.records.write(&upserts, &deletes)?;
      maintain(&opened.records);
      inner.layers.get_mut(&lid).expect("layer").seen = Some((rev + 1, epoch));
    }
    // Dropped layers go once the scope has closed them.
    for lid in doomed {
      inner.open.remove(&lid);
      if let Some(layer) = inner.layers.remove(&lid) {
        layers::remove(&layer.info.dir)?;
      }
      inner.registry.remove(&lid);
    }
    Ok(())
  }

  /// Records a change of fact `id` in layer `lid`.
  fn set_fact(
    &self,
    inner: &mut Inner,
    lid: RegionId,
    id: FactId,
    new: Option<FactRec>,
  ) -> Result<()> {
    self.check_write(inner, lid)?;
    let layer = inner
      .layers
      .get_mut(&lid)
      .ok_or_else(|| anyhow!("memory: layer {lid} is not in use"))?;
    let st = &mut layer.state;
    st.vocab = std::cell::OnceCell::new();
    let old = match &new {
      Some(f) => st.facts.insert(id, f.clone()),
      None => st.facts.remove(&id),
    };
    if let Some(o) = &old {
      st.names.remove(&o.row.name);
    }
    if let Some(f) = &new {
      st.names.insert(f.row.name.clone(), id);
    }
    let tx = inner.tx.as_mut().expect("in a transaction");
    tx.levels
      .last_mut()
      .expect("a level")
      .push(Undo::Fact(lid, id, old));
    tx.dirty.entry(lid).or_default().insert(DocKey::Fact(id));
    Ok(())
  }

  fn set_edge(
    &self,
    inner: &mut Inner,
    lid: RegionId,
    key: EdgeKey,
    new: Option<EdgeRow>,
  ) -> Result<()> {
    self.check_write(inner, lid)?;
    let layer = inner
      .layers
      .get_mut(&lid)
      .ok_or_else(|| anyhow!("memory: layer {lid} is not in use"))?;
    let old = match &new {
      Some(e) => layer.state.edges.insert(key, e.clone()),
      None => layer.state.edges.remove(&key),
    };
    let tx = inner.tx.as_mut().expect("in a transaction");
    tx.levels
      .last_mut()
      .expect("a level")
      .push(Undo::Edge(lid, key, old));
    let (s, d, r) = key;
    tx.dirty
      .entry(lid)
      .or_default()
      .insert(DocKey::Edge(s, d, r));
    Ok(())
  }

  /// Changes a fact in place (it must be writable).
  fn modify(
    &self,
    inner: &mut Inner,
    id: FactId,
    f: impl FnOnce(&mut FactRec),
  ) -> Result<()> {
    let lid = Self::layer_of(inner, id)
      .ok_or_else(|| anyhow!("memory: no fact {id}"))?;
    let mut rec = inner.layers[&lid].state.facts[&id].clone();
    f(&mut rec);
    self.set_fact(inner, lid, id, Some(rec))
  }

  /// Every edge of every layer in use, with the layer it is stored in.
  fn all_edges(inner: &Inner) -> impl Iterator<Item = (RegionId, &EdgeRow)> {
    inner
      .layers
      .iter()
      .flat_map(|(lid, l)| l.state.edges.values().map(move |e| (*lid, e)))
  }

  /// Removes every edge touching `id` from the layers this handle may
  /// write.
  fn drop_edges_of(&self, inner: &mut Inner, id: FactId) -> Result<()> {
    let doomed: Vec<(RegionId, EdgeKey)> = Self::all_edges(inner)
      .filter(|(_, e)| e.src == id || e.dst == id)
      .map(|(lid, e)| (lid, (e.src, e.dst, e.rel)))
      .collect();
    for (lid, key) in doomed {
      if self.can_write(inner, lid) {
        self.set_edge(inner, lid, key, None)?;
      }
    }
    Ok(())
  }

  /// Whether the body link `target` of fact `src` is resolved by now: a
  /// `relates` edge from it to a fact of that name.
  fn resolved(inner: &Inner, src: FactId, target: &str) -> bool {
    let name = super::engine::split_ref(target).1;
    Self::all_edges(inner).any(|(_, e)| {
      e.src == src
        && e.rel == Rel::Relates
        && Self::get_fact(inner, e.dst).is_some_and(|f| f.row.name == name)
    })
  }

  /// The longer words of the facts of `regions` that begin with
  /// `prefix`, the most frequent first, at most `limit`.
  fn longer_words(
    inner: &Inner,
    regions: &[RegionId],
    prefix: &str,
    limit: usize,
  ) -> Vec<String> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for lid in regions {
      let Some(l) = inner.layers.get(lid) else {
        continue;
      };
      let range = l.state.vocab().range::<str, _>((
        std::ops::Bound::Excluded(prefix),
        std::ops::Bound::Unbounded,
      ));
      for (w, n) in range.take_while(|(w, _)| w.starts_with(prefix)) {
        *counts.entry(w.as_str()).or_default() += n;
      }
    }
    let mut longer: Vec<(&str, usize)> = counts.into_iter().collect();
    longer.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    longer
      .into_iter()
      .take(limit)
      .map(|(w, _)| w.to_string())
      .collect()
  }

  /// The words of the facts of `regions` that end with `tail` and are at
  /// least three letters longer (compounds: `neustart` for `start`), the
  /// most frequent first, at most `limit`.
  fn compounds(
    inner: &Inner,
    regions: &[RegionId],
    tail: &str,
    limit: usize,
  ) -> Vec<String> {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for lid in regions {
      let Some(l) = inner.layers.get(lid) else {
        continue;
      };
      for (w, n) in l.state.vocab() {
        if w.len() >= tail.len() + 3 && w.ends_with(tail) {
          *counts.entry(w.as_str()).or_default() += n;
        }
      }
    }
    let mut found: Vec<(&str, usize)> = counts.into_iter().collect();
    found.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(b.0)));
    found
      .into_iter()
      .take(limit)
      .map(|(w, _)| w.to_string())
      .collect()
  }
}

/// Undoes levels, newest change first.
fn undo_all(inner: &mut Inner, levels: Vec<Vec<Undo>>) {
  for level in levels.into_iter().rev() {
    for undo in level.into_iter().rev() {
      match undo {
        Undo::Fact(lid, id, old) => {
          if let Some(l) = inner.layers.get_mut(&lid) {
            let st = &mut l.state;
            st.vocab = std::cell::OnceCell::new();
            if let Some(cur) = st.facts.remove(&id) {
              st.names.remove(&cur.row.name);
            }
            if let Some(o) = old {
              st.names.insert(o.row.name.clone(), id);
              st.facts.insert(id, o);
            }
          }
        }
        Undo::Edge(lid, key, old) => {
          if let Some(l) = inner.layers.get_mut(&lid) {
            match old {
              Some(e) => {
                l.state.edges.insert(key, e);
              }
              None => {
                l.state.edges.remove(&key);
              }
            }
          }
        }
      }
    }
  }
}

/// Keeps the log short (it is replayed at every open) and the segments
/// few. Failures only cost speed.
fn maintain(c: &muninn::Collection) {
  let Ok(stats) = c.stats() else {
    return;
  };
  if stats.segments.len() > MAX_SEGMENTS {
    let _ = c.compact();
  } else if stats.memtable_docs > FLUSH_DOCS {
    let _ = c.flush();
  }
}

fn meta_doc(rev: u64, epoch: u64) -> Document {
  Document::new("meta").payload(json!({
    "t": "meta",
    "rev": rev,
    "epoch": epoch,
    "layout": layers::LAYOUT_VERSION,
  }))
}

fn fact_doc(f: &FactRec) -> Document {
  let r = &f.row;
  let about: Vec<Value> = f
    .about
    .iter()
    .map(|(e, o)| json!([e.kind.as_str(), e.key, o.as_str()]))
    .collect();
  let paths: Vec<&str> = f
    .about
    .keys()
    .filter(|e| e.kind == EntityKind::File)
    .map(|e| e.key.as_str())
    .collect();
  let tags: Vec<String> = f
    .about
    .keys()
    .filter(|e| e.kind != EntityKind::File)
    .map(|e| e.to_string())
    .collect();
  let mut p = json!({
    "t": "fact",
    "id": r.id,
    "kind": r.kind.as_str(),
    "source": r.source,
    "importance": r.importance,
    "created": r.created_at,
    "updated": r.updated_at,
    "last_used": r.last_used_at,
    "use_count": r.use_count,
    "superseded_by": r.superseded_by,
    "superseded": r.superseded_by.is_some(),
    "about": about,
    "paths": paths,
    "tags": tags,
    "dangling": f.dangling,
  });
  if let Some(rem) = &r.reminder {
    p["trigger"] = rem
      .trigger
      .as_ref()
      .map_or(Value::Null, |t| Value::from(t.spec()));
    p["state"] = Value::from(if rem.done_at.is_some() {
      "done"
    } else {
      "open"
    });
    p["done_at"] = rem.done_at.map_or(Value::Null, Value::from);
  }
  Document::new(format!("f/{}", r.id))
    .text("name", r.name.clone())
    .text("description", r.description.clone())
    .text("body", r.body.clone())
    .payload(p)
}

fn edge_doc(e: &EdgeRow) -> Document {
  Document::new(format!("e/{}/{}/{}", e.src, e.dst, e.rel.as_str())).payload(
    json!({
      "t": "edge",
      "src": e.src,
      "dst": e.dst,
      "rel": e.rel.as_str(),
      "origin": e.origin.as_str(),
      "note": e.note,
      "created": e.created_at,
    }),
  )
}

fn int(v: &Value, key: &str) -> Result<i64> {
  v[key]
    .as_i64()
    .ok_or_else(|| anyhow!("memory record without `{key}`"))
}

fn opt_int(v: &Value, key: &str) -> Option<i64> {
  v[key].as_i64()
}

fn fact_from(doc: &Document, region: RegionId) -> Result<FactRec> {
  let p = &doc.payload;
  let text = |k: &str| doc.text.get(k).cloned().unwrap_or_default();
  let mut about = BTreeMap::new();
  for a in p["about"].as_array().into_iter().flatten() {
    let (Some(kind), Some(key), Some(origin)) =
      (a[0].as_str(), a[1].as_str(), a[2].as_str())
    else {
      continue;
    };
    let kind = EntityKind::parse(kind).unwrap_or(EntityKind::Topic);
    about.insert(
      Entity {
        kind,
        key: key.to_string(),
      },
      Origin::parse(origin),
    );
  }
  let dangling = p["dangling"]
    .as_array()
    .into_iter()
    .flatten()
    .filter_map(|d| d.as_str().map(str::to_string))
    .collect();
  let reminder = p["state"].as_str().map(|_| Reminder {
    trigger: p["trigger"].as_str().and_then(|t| Trigger::parse(t).ok()),
    done_at: opt_int(p, "done_at"),
  });
  let kind = Kind::parse(p["kind"].as_str().unwrap_or("note"))?;
  Ok(FactRec {
    row: FactRow {
      id: int(p, "id")?,
      region,
      kind,
      name: text("name"),
      description: text("description"),
      body: text("body"),
      source: p["source"].as_str().unwrap_or("").to_string(),
      importance: int(p, "importance")?.clamp(0, 3) as u8,
      created_at: int(p, "created")?,
      updated_at: int(p, "updated")?,
      last_used_at: opt_int(p, "last_used"),
      use_count: opt_int(p, "use_count").unwrap_or(0),
      superseded_by: opt_int(p, "superseded_by"),
      reminder,
    },
    about,
    dangling,
  })
}

fn edge_from(p: &Value) -> Result<EdgeRow> {
  Ok(EdgeRow {
    src: int(p, "src")?,
    dst: int(p, "dst")?,
    rel: Rel::parse(p["rel"].as_str().unwrap_or(""))?,
    origin: Origin::parse(p["origin"].as_str().unwrap_or("")),
    note: p["note"].as_str().map(str::to_string),
    created_at: int(p, "created")?,
  })
}

/// Reads a whole layer into memory.
fn load(
  opened: &Opened,
  vectors: Option<&VectorModel>,
  region: RegionId,
) -> Result<State> {
  let mut st = State::default();
  for doc in opened.records.scan(None)? {
    let doc = doc?;
    match doc.payload["t"].as_str() {
      Some("fact") => {
        let f = fact_from(&doc, region)?;
        st.names.insert(f.row.name.clone(), f.row.id);
        st.facts.insert(f.row.id, f);
      }
      Some("edge") => {
        let e = edge_from(&doc.payload)?;
        st.edges.insert((e.src, e.dst, e.rel), e);
      }
      _ => {}
    }
  }
  if let Some(model) = vectors
    && let Ok(c) = opened.db.collection(&layers::vector_collection(model))
  {
    for doc in c.scan(None)? {
      let doc = doc?;
      if let (Id::U64(id), Some(h)) = (&doc.id, doc.payload["h"].as_u64()) {
        st.vectors.insert(*id as FactId, h);
      }
    }
  }
  Ok(st)
}

impl MuninnStore {
  /// Runs a text query on one layer.
  fn search_layer(
    opened: &Opened,
    text: &str,
    include_superseded: bool,
    limit: usize,
  ) -> Result<Vec<(FactId, f64)>> {
    let mut filter = Filter::eq("t", "fact");
    if !include_superseded {
      filter = filter & Filter::eq("superseded", false);
    }
    let q = Query::text(text)
      .fields(["name", "description", "body"])
      .boost("name", 4.0)
      .boost("description", 2.0)
      .k(limit)
      .filter(filter);
    let mut out = Vec::new();
    for hit in opened.records.search(&q)? {
      if let Id::Str(s) = &hit.id
        && let Some(id) = s.strip_prefix("f/").and_then(|n| n.parse().ok())
      {
        out.push((id, f64::from(hit.score)));
      }
    }
    Ok(out)
  }

  /// The visible, current facts of `regions` with an up-to-date vector.
  fn vector_hits(
    &self,
    inner: &Inner,
    query: &[f32],
    regions: &[RegionId],
    include_superseded: bool,
  ) -> Result<Vec<SearchHit>> {
    let Some(model) = &self.vectors else {
      return Ok(Vec::new());
    };
    if query.len() != model.dims {
      bail!(
        "memory: a query vector of {} dimensions for a model of {}",
        query.len(),
        model.dims
      );
    }
    let mut out = Vec::new();
    for lid in regions {
      let (Some(l), Some(opened)) =
        (inner.layers.get(lid), inner.open.get(lid))
      else {
        continue;
      };
      let Ok(c) = opened.db.collection(&layers::vector_collection(model))
      else {
        continue;
      };
      let n = l.state.vectors.len();
      if n == 0 {
        continue;
      }
      for hit in c.search(&Query::vector(query.to_vec()).k(n))? {
        let Id::U64(id) = hit.id else {
          continue;
        };
        let id = id as FactId;
        let Some(f) = l.state.facts.get(&id) else {
          continue;
        };
        let fresh =
          l.state.vectors.get(&id) == Some(&text_hash(&vector_text(&f.row)));
        if fresh && (include_superseded || f.row.superseded_by.is_none()) {
          out.push(SearchHit {
            id,
            score: f64::from(hit.score),
          });
        }
      }
    }
    out.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.id.cmp(&b.id)));
    Ok(out)
  }
}

impl MemoryStore for MuninnStore {
  fn is_read_only(&self) -> bool {
    self.read_only
  }

  fn hold(&self) -> Result<()> {
    self.enter(false)
  }

  fn release(&self) {
    self.exit();
  }

  fn begin(&mut self, depth: usize) -> Result<()> {
    if depth == 0 {
      return self.begin_tx();
    }
    let mut inner = self.inner.borrow_mut();
    let tx = inner
      .tx
      .as_mut()
      .ok_or_else(|| anyhow!("memory: savepoint outside a transaction"))?;
    tx.levels.push(Vec::new());
    Ok(())
  }

  fn commit(&mut self, depth: usize) -> Result<()> {
    if depth == 0 {
      return self.commit_tx();
    }
    let mut inner = self.inner.borrow_mut();
    let tx = inner
      .tx
      .as_mut()
      .ok_or_else(|| anyhow!("memory: release outside a transaction"))?;
    let level = tx.levels.pop().unwrap_or_default();
    tx.levels.last_mut().expect("outer level").extend(level);
    Ok(())
  }

  fn rollback(&mut self, depth: usize) {
    self.rollback_tx(depth);
  }

  fn restrict_writes(&mut self, writable: Option<&[RegionId]>) -> Result<()> {
    let mut inner = self.inner.borrow_mut();
    inner.writable = writable.map(|w| w.iter().copied().collect());
    // Layers already open for writing that this handle may no longer
    // write are reopened read-only at the next scope.
    if inner.holds == 0 {
      inner.open.clear();
    }
    Ok(())
  }

  fn attach(&mut self, ids: &[RegionId]) -> Result<()> {
    self.attach_ids(ids)
  }

  fn region(&self, id: RegionId) -> Result<Option<RegionRow>> {
    if !self.inner.borrow().registry.contains_key(&id) {
      self.rescan()?;
    }
    let inner = self.inner.borrow();
    inner.registry.get(&id).map(|i| i.meta.row()).transpose()
  }

  fn find_region(
    &self,
    kind: RegionKind,
    key: &str,
  ) -> Result<Option<RegionRow>> {
    self.rescan()?;
    let inner = self.inner.borrow();
    for info in inner.registry.values() {
      if info.meta.kind == kind.as_str() && info.meta.key == key {
        return Ok(Some(info.meta.row()?));
      }
    }
    Ok(None)
  }

  fn find_project_by_path(&self, path: &str) -> Result<Option<RegionRow>> {
    self.rescan()?;
    let inner = self.inner.borrow();
    for info in inner.registry.values() {
      if info.meta.kind == "project" && info.meta.path.as_deref() == Some(path)
      {
        return Ok(Some(info.meta.row()?));
      }
    }
    Ok(None)
  }

  fn put_region(&mut self, row: &RegionRow) -> Result<RegionId> {
    if self.read_only {
      bail!(READ_ONLY);
    }
    if row.id != 0 {
      let info = {
        let inner = self.inner.borrow();
        self.check_write(&inner, row.id)?;
        inner.registry.get(&row.id).cloned()
      };
      let info = match info {
        Some(i) => i,
        None => {
          self.rescan()?;
          self
            .inner
            .borrow()
            .registry
            .get(&row.id)
            .cloned()
            .ok_or_else(|| anyhow!("memory: no layer {}", row.id))?
        }
      };
      let meta = LayerMeta::from_row(row, info.meta.projects.clone());
      layers::write_meta(&info.dir, &meta)?;
      let mut inner = self.inner.borrow_mut();
      if let Some(i) = inner.registry.get_mut(&row.id) {
        i.meta = meta.clone();
      }
      if let Some(l) = inner.layers.get_mut(&row.id) {
        l.info.meta = meta;
      }
      return Ok(row.id);
    }
    let created = layers::with_create_lock(&self.dir, || {
      // Another process may have created it meanwhile.
      for info in layers::scan(&self.dir)? {
        if info.meta.kind == row.kind.as_str() && info.meta.key == row.key {
          return Ok(info);
        }
      }
      let id = if row.kind == RegionKind::Global {
        layers::GLOBAL_ID
      } else {
        random_id()
      };
      let mut new = row.clone();
      new.id = id;
      let meta = LayerMeta::from_row(&new, Vec::new());
      layers::create(&self.dir, row.kind, &meta, self.vectors.as_ref())
    })?;
    let id = created.meta.id;
    self.inner.borrow_mut().registry.insert(id, created);
    Ok(id)
  }

  fn regions(&self) -> Result<Vec<RegionRow>> {
    self.rescan()?;
    let inner = self.inner.borrow();
    inner.registry.values().map(|i| i.meta.row()).collect()
  }

  fn add_workspace_projects(
    &mut self,
    workspace: RegionId,
    projects: &[RegionId],
  ) -> Result<()> {
    let info = self
      .inner
      .borrow()
      .registry
      .get(&workspace)
      .cloned()
      .ok_or_else(|| anyhow!("memory: no workspace {workspace}"))?;
    let mut meta = info.meta.clone();
    let before = meta.projects.len();
    for p in projects {
      if !meta.projects.contains(p) {
        meta.projects.push(*p);
      }
    }
    if meta.projects.len() == before {
      return Ok(());
    }
    meta.projects.sort();
    {
      let inner = self.inner.borrow();
      self.check_write(&inner, workspace)?;
    }
    layers::write_meta(&info.dir, &meta)?;
    let mut inner = self.inner.borrow_mut();
    if let Some(i) = inner.registry.get_mut(&workspace) {
      i.meta = meta.clone();
    }
    if let Some(l) = inner.layers.get_mut(&workspace) {
      l.info.meta = meta;
    }
    Ok(())
  }

  fn workspace_projects(&self, workspace: RegionId) -> Result<Vec<RegionId>> {
    let inner = self.inner.borrow();
    Ok(
      inner
        .registry
        .get(&workspace)
        .map(|i| i.meta.projects.clone())
        .unwrap_or_default(),
    )
  }

  fn delete_region(&mut self, id: RegionId) -> Result<usize> {
    self.attach_ids(&[id])?;
    self.write(|inner| {
      self.check_write(inner, id)?;
      let ids: Vec<FactId> = inner
        .layers
        .get(&id)
        .map(|l| l.state.facts.keys().copied().collect())
        .unwrap_or_default();
      for fid in &ids {
        self.drop_edges_of(inner, *fid)?;
      }
      let tx = inner.tx.as_mut().expect("tx");
      tx.doomed.push(id);
      Ok(ids.len())
    })
  }

  fn fact(&self, id: FactId) -> Result<Option<FactRow>> {
    self.with_read(|inner| Ok(Self::get_fact(inner, id).map(|f| f.row.clone())))
  }

  fn find_fact(&self, region: RegionId, name: &str) -> Result<Option<FactRow>> {
    self.attach_ids(&[region])?;
    self.with_read(|inner| {
      let Some(l) = inner.layers.get(&region) else {
        return Ok(None);
      };
      // A stale copy left by an interrupted move is not there.
      Ok(
        l.state
          .names
          .get(name)
          .filter(|id| Self::layer_of(inner, **id) == Some(region))
          .and_then(|id| l.state.facts.get(id))
          .map(|f| f.row.clone()),
      )
    })
  }

  fn insert_fact(&mut self, row: &FactRow) -> Result<FactId> {
    self.attach_ids(&[row.region])?;
    self.write(|inner| {
      self.check_write(inner, row.region)?;
      let l = inner
        .layers
        .get(&row.region)
        .ok_or_else(|| anyhow!("memory: no layer {}", row.region))?;
      if l.state.names.contains_key(&row.name) {
        bail!("memory: `{}` exists in that region already", row.name);
      }
      let id = loop {
        let id = random_id();
        if Self::layer_of(inner, id).is_none() {
          break id;
        }
      };
      let mut new = row.clone();
      new.id = id;
      let rec = FactRec {
        row: new,
        about: BTreeMap::new(),
        dangling: BTreeSet::new(),
      };
      self.set_fact(inner, row.region, id, Some(rec))?;
      Ok(id)
    })
  }

  fn update_fact(&mut self, row: &FactRow) -> Result<()> {
    self.attach_ids(&[row.region])?;
    self.write(|inner| {
      let lid = Self::layer_of(inner, row.id)
        .ok_or_else(|| anyhow!("memory: no fact {}", row.id))?;
      let old = inner.layers[&lid].state.facts[&row.id].clone();
      let mut rec = old.clone();
      rec.row = FactRow {
        last_used_at: old.row.last_used_at,
        use_count: old.row.use_count,
        ..row.clone()
      };
      if lid == row.region {
        if rec.row.name != old.row.name
          && inner.layers[&lid].state.names.contains_key(&rec.row.name)
        {
          bail!("memory: `{}` exists in that region already", rec.row.name);
        }
        return self.set_fact(inner, lid, row.id, Some(rec));
      }
      // A move: copy to the new layer, then delete here; the fact's own
      // links move with it.
      self.check_write(inner, lid)?;
      self.check_write(inner, row.region)?;
      let target = inner
        .layers
        .get(&row.region)
        .ok_or_else(|| anyhow!("memory: no layer {}", row.region))?;
      if target.state.names.contains_key(&rec.row.name) {
        bail!("memory: `{}` exists in that region already", rec.row.name);
      }
      self.set_fact(inner, row.region, row.id, Some(rec))?;
      self.set_fact(inner, lid, row.id, None)?;
      let own: Vec<EdgeRow> = inner.layers[&lid]
        .state
        .edges
        .values()
        .filter(|e| e.src == row.id)
        .cloned()
        .collect();
      for e in own {
        let key = (e.src, e.dst, e.rel);
        self.set_edge(inner, lid, key, None)?;
        self.set_edge(inner, row.region, key, Some(e))?;
      }
      Ok(())
    })
  }

  fn delete_facts(&mut self, ids: &[FactId]) -> Result<usize> {
    self.write(|inner| {
      let mut n = 0;
      for id in ids {
        let Some(lid) = Self::layer_of(inner, *id) else {
          continue;
        };
        self.check_write(inner, lid)?;
        self.drop_edges_of(inner, *id)?;
        self.set_fact(inner, lid, *id, None)?;
        n += 1;
      }
      Ok(n)
    })
  }

  fn facts_in(
    &self,
    regions: &[RegionId],
    include_superseded: bool,
  ) -> Result<Vec<FactRow>> {
    self.attach_ids(regions)?;
    self.with_read(|inner| {
      // In the order of `regions`, then by name.
      let mut out = Vec::new();
      for lid in regions {
        let Some(l) = inner.layers.get(lid) else {
          continue;
        };
        let mut part: Vec<FactRow> = l
          .state
          .facts
          .values()
          .filter(|f| include_superseded || f.row.superseded_by.is_none())
          .filter(|f| Self::layer_of(inner, f.row.id) == Some(*lid))
          .map(|f| f.row.clone())
          .collect();
        part.sort_by(|a, b| a.name.cmp(&b.name));
        out.extend(part);
      }
      Ok(out)
    })
  }

  fn touch(&mut self, ids: &[FactId], now: i64) -> Result<()> {
    self.write(|inner| {
      for id in ids {
        let Some(lid) = Self::layer_of(inner, *id) else {
          continue;
        };
        // A helper's use of a project fact is not recorded: it may only
        // read that layer.
        if !self.can_write(inner, lid) {
          continue;
        }
        self.modify(inner, *id, |f| {
          f.row.last_used_at = Some(now);
          f.row.use_count += 1;
        })?;
      }
      Ok(())
    })
  }

  fn put_edge(&mut self, edge: &EdgeRow) -> Result<()> {
    self.write(|inner| {
      let src = Self::layer_of(inner, edge.src)
        .ok_or_else(|| anyhow!("memory: no fact {}", edge.src))?;
      let dst = Self::layer_of(inner, edge.dst)
        .ok_or_else(|| anyhow!("memory: no fact {}", edge.dst))?;
      let owner = if self.can_write(inner, src) {
        src
      } else if self.can_write(inner, dst) {
        dst
      } else {
        self.check_write(inner, src)?;
        unreachable!("check_write fails")
      };
      let key = (edge.src, edge.dst, edge.rel);
      for lid in [src, dst] {
        if lid != owner
          && inner.layers[&lid].state.edges.contains_key(&key)
          && self.can_write(inner, lid)
        {
          self.set_edge(inner, lid, key, None)?;
        }
      }
      self.set_edge(inner, owner, key, Some(edge.clone()))
    })
  }

  fn delete_edge(
    &mut self,
    src: FactId,
    dst: FactId,
    rel: Rel,
  ) -> Result<bool> {
    self.write(|inner| {
      let key = (src, dst, rel);
      let holders: Vec<RegionId> = inner
        .layers
        .iter()
        .filter(|(_, l)| l.state.edges.contains_key(&key))
        .map(|(lid, _)| *lid)
        .collect();
      let mut found = false;
      for lid in holders {
        self.set_edge(inner, lid, key, None)?;
        found = true;
      }
      Ok(found)
    })
  }

  fn delete_edges_from(&mut self, src: FactId, origin: Origin) -> Result<()> {
    self.write(|inner| {
      let doomed: Vec<(RegionId, EdgeKey)> = Self::all_edges(inner)
        .filter(|(_, e)| e.src == src && e.origin == origin)
        .map(|(lid, e)| (lid, (e.src, e.dst, e.rel)))
        .collect();
      for (lid, key) in doomed {
        if self.can_write(inner, lid) {
          self.set_edge(inner, lid, key, None)?;
        }
      }
      Ok(())
    })
  }

  fn edges_touching(&self, ids: &[FactId]) -> Result<Vec<EdgeRow>> {
    let set: HashSet<FactId> = ids.iter().copied().collect();
    self.with_read(|inner| {
      let mut out: Vec<EdgeRow> = Self::all_edges(inner)
        .map(|(_, e)| e)
        .filter(|e| set.contains(&e.src) || set.contains(&e.dst))
        .filter(|e| {
          Self::layer_of(inner, e.src).is_some()
            && Self::layer_of(inner, e.dst).is_some()
        })
        .cloned()
        .collect();
      out.sort_by_key(|e| (e.src, e.dst, e.rel));
      out.dedup_by_key(|e| (e.src, e.dst, e.rel));
      Ok(out)
    })
  }

  fn neighbours(&self, ids: &[FactId], depth: u32) -> Result<Vec<Neighbour>> {
    if ids.is_empty() || depth == 0 {
      return Ok(Vec::new());
    }
    self.with_read(|inner| {
      let mut edges: Vec<&EdgeRow> = Self::all_edges(inner)
        .map(|(_, e)| e)
        .filter(|e| {
          Self::layer_of(inner, e.src).is_some()
            && Self::layer_of(inner, e.dst).is_some()
        })
        .collect();
      edges.sort_by_key(|e| (e.src, e.dst, e.rel));
      let start: HashSet<FactId> = ids.iter().copied().collect();
      let mut seen: HashSet<FactId> = start.clone();
      let mut frontier: BTreeSet<FactId> = start.iter().copied().collect();
      let mut out = Vec::new();
      for d in 1..=depth {
        // The shortest path wins; among equals the smallest (via, rel).
        let mut found: BTreeMap<FactId, (FactId, Rel, bool)> = BTreeMap::new();
        for e in &edges {
          for (from, to, outgoing) in
            [(e.src, e.dst, true), (e.dst, e.src, false)]
          {
            if frontier.contains(&from) && !seen.contains(&to) {
              let cand = (from, e.rel, outgoing);
              let better = found
                .get(&to)
                .is_none_or(|cur| (cand.0, cand.1) < (cur.0, cur.1));
              if better {
                found.insert(to, cand);
              }
            }
          }
        }
        frontier.clear();
        for (id, (via, rel, outgoing)) in found {
          seen.insert(id);
          frontier.insert(id);
          out.push(Neighbour {
            id,
            via,
            rel,
            outgoing,
            depth: d,
          });
        }
      }
      Ok(out)
    })
  }

  fn set_dangling(&mut self, src: FactId, targets: &[String]) -> Result<()> {
    self.write(|inner| {
      self.modify(inner, src, |f| {
        f.dangling = targets.iter().cloned().collect();
      })
    })
  }

  fn add_dangling(&mut self, src: FactId, target: &str) -> Result<()> {
    self.write(|inner| {
      let Some(lid) = Self::layer_of(inner, src) else {
        return Ok(());
      };
      // A fact this handle may not write keeps its links as they are.
      if !self.can_write(inner, lid) {
        return Ok(());
      }
      self.modify(inner, src, |f| {
        f.dangling.insert(target.to_string());
      })
    })
  }

  fn dangling_from(&self, src: FactId) -> Result<Vec<String>> {
    self.with_read(|inner| {
      let Some(f) = Self::get_fact(inner, src) else {
        return Ok(Vec::new());
      };
      Ok(
        f.dangling
          .iter()
          .filter(|t| !Self::resolved(inner, src, t))
          .cloned()
          .collect(),
      )
    })
  }

  fn dangling_to(&self, target: &str) -> Result<Vec<FactId>> {
    self.with_read(|inner| {
      let mut out: Vec<FactId> = inner
        .layers
        .values()
        .flat_map(|l| l.state.facts.values())
        .filter(|f| f.dangling.contains(target))
        .filter(|f| !Self::resolved(inner, f.row.id, target))
        .map(|f| f.row.id)
        .collect();
      out.sort();
      out.dedup();
      Ok(out)
    })
  }

  fn remove_dangling(&mut self, src: FactId, target: &str) -> Result<()> {
    self.write(|inner| {
      let Some(lid) = Self::layer_of(inner, src) else {
        return Ok(());
      };
      if !self.can_write(inner, lid) {
        return Ok(());
      }
      self.modify(inner, src, |f| {
        f.dangling.remove(target);
      })
    })
  }

  fn set_about(
    &mut self,
    fact: FactId,
    entities: &[Entity],
    origin: Origin,
  ) -> Result<()> {
    self.write(|inner| {
      self.modify(inner, fact, |f| {
        f.about.retain(|_, o| *o != origin);
        for e in entities {
          let o = f.about.entry(e.clone()).or_insert(origin);
          if origin == Origin::Explicit {
            *o = Origin::Explicit;
          }
        }
      })
    })
  }

  fn add_about(
    &mut self,
    fact: FactId,
    entity: &Entity,
    origin: Origin,
  ) -> Result<()> {
    self.write(|inner| {
      self.modify(inner, fact, |f| {
        // An explicit link wins over the same one found in the body.
        let o = f.about.entry(entity.clone()).or_insert(origin);
        if origin == Origin::Explicit {
          *o = Origin::Explicit;
        }
      })
    })
  }

  fn about(&self, fact: FactId) -> Result<Vec<(Entity, Origin)>> {
    self.with_read(|inner| {
      Ok(
        Self::get_fact(inner, fact)
          .map(|f| f.about.iter().map(|(e, o)| (e.clone(), *o)).collect())
          .unwrap_or_default(),
      )
    })
  }

  fn about_many(
    &self,
    facts: &[FactId],
  ) -> Result<HashMap<FactId, Vec<Entity>>> {
    self.with_read(|inner| {
      Ok(
        facts
          .iter()
          .map(|id| {
            let about = Self::get_fact(inner, *id)
              .map(|f| f.about.keys().cloned().collect())
              .unwrap_or_default();
            (*id, about)
          })
          .collect(),
      )
    })
  }

  fn facts_about_file(&self, path: &str) -> Result<Vec<(FactId, Entity)>> {
    self.with_read(|inner| {
      let mut out = Vec::new();
      for l in inner.layers.values() {
        for f in l.state.facts.values() {
          for e in f.about.keys() {
            let k = &e.key;
            let hit = e.kind == EntityKind::File
              && (k == path
                || k.ends_with(&format!("/{path}"))
                || path.ends_with(&format!("/{k}")));
            if hit {
              out.push((f.row.id, e.clone()));
            }
          }
        }
      }
      out.sort_by_key(|(id, _)| *id);
      Ok(out)
    })
  }

  fn facts_about_keys(&self, keys: &[String]) -> Result<Vec<(FactId, Entity)>> {
    self.with_read(|inner| {
      let mut out = Vec::new();
      for key in keys {
        let mut part = Vec::new();
        for l in inner.layers.values() {
          for f in l.state.facts.values() {
            for e in f.about.keys() {
              if e.kind != EntityKind::File && &e.key == key {
                part.push((f.row.id, e.clone()));
              }
            }
          }
        }
        part.sort_by_key(|(id, _)| *id);
        out.extend(part);
      }
      Ok(out)
    })
  }

  fn search(
    &self,
    terms: &[Term],
    regions: &[RegionId],
    include_superseded: bool,
    limit: usize,
  ) -> Result<Vec<SearchHit>> {
    if terms.is_empty() || regions.is_empty() {
      return Ok(Vec::new());
    }
    self.attach_ids(regions)?;
    self.with_read(|inner| {
      // Prefixes stand for the words of the memory they begin, the most
      // frequent first (BM25 itself matches whole words).
      let mut words: Vec<String> = Vec::new();
      for t in terms {
        if !words.contains(&t.text) {
          words.push(t.text.clone());
        }
        if t.prefix {
          for w in Self::longer_words(inner, regions, &t.text, PREFIX_WORDS) {
            if !words.contains(&w) {
              words.push(w);
            }
          }
        }
        if t.suffix {
          for w in Self::compounds(inner, regions, &t.text, PREFIX_WORDS) {
            if !words.contains(&w) {
              words.push(w);
            }
          }
        }
      }
      let text = words.join(" ");
      let wanted = ids_set(regions);
      let mut hits = Vec::new();
      for (lid, opened) in &inner.open {
        if !wanted.contains(lid) {
          continue;
        }
        for (id, score) in
          Self::search_layer(opened, &text, include_superseded, limit)?
        {
          // Only facts this handle has loaded (and not stale copies).
          if Self::layer_of(inner, id) == Some(*lid) {
            hits.push(SearchHit { id, score });
          }
        }
      }
      hits.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.id.cmp(&b.id)));
      hits.truncate(limit);
      Ok(hits)
    })
  }

  fn stats(&self) -> Result<StoreStats> {
    let rows = self.regions()?;
    self.with_read(|inner| {
      let mut s = StoreStats {
        schema_version: layers::LAYOUT_VERSION,
        ..StoreStats::default()
      };
      for kind in RegionKind::ALL {
        let n = rows.iter().filter(|r| r.kind == kind).count() as i64;
        s.regions.push((kind, n));
      }
      let mut by_kind: HashMap<Kind, i64> = HashMap::new();
      let mut entities = BTreeSet::new();
      for l in inner.layers.values() {
        for f in l.state.facts.values() {
          s.facts += 1;
          if f.row.superseded_by.is_some() {
            s.superseded += 1;
          }
          *by_kind.entry(f.row.kind).or_default() += 1;
          s.edges += f.about.len() as i64;
          s.dangling += f.dangling.len() as i64;
          entities.extend(f.about.keys().cloned());
          if l.state.vectors.get(&f.row.id)
            == Some(&text_hash(&vector_text(&f.row)))
          {
            s.vectors += 1;
          }
        }
        s.edges += l.state.edges.len() as i64;
      }
      s.by_kind = Kind::ALL
        .iter()
        .map(|k| (*k, by_kind.get(k).copied().unwrap_or(0)))
        .collect();
      s.entities = entities.len() as i64;
      s.bytes = dir_size(&self.dir);
      Ok(s)
    })
  }

  fn vector_model(&self) -> Option<VectorModel> {
    self.vectors.clone()
  }

  fn set_vector_model(&mut self, model: Option<VectorModel>) {
    if self.vectors == model {
      return;
    }
    self.vectors = model;
    // Every layer's vectors are read again for the new model.
    for l in self.inner.borrow_mut().layers.values_mut() {
      l.seen = None;
    }
  }

  fn layer_dir(&self, id: RegionId) -> Option<PathBuf> {
    if !self.inner.borrow().registry.contains_key(&id) {
      let _ = self.rescan();
    }
    self.inner.borrow().registry.get(&id).map(|i| i.dir.clone())
  }

  fn search_vectors(
    &self,
    query: &[f32],
    regions: &[RegionId],
    include_superseded: bool,
    limit: usize,
  ) -> Result<Vec<SearchHit>> {
    if self.vectors.is_none() || regions.is_empty() {
      return Ok(Vec::new());
    }
    self.attach_ids(regions)?;
    self.with_read(|inner| {
      let mut hits =
        self.vector_hits(inner, query, regions, include_superseded)?;
      hits.truncate(limit);
      Ok(hits)
    })
  }

  fn vector_state(&self, region: RegionId) -> Result<(usize, usize)> {
    self.attach_ids(&[region])?;
    self.with_read(|inner| {
      let Some(l) = inner.layers.get(&region) else {
        return Ok((0, 0));
      };
      let (mut have, mut lack) = (0, 0);
      for f in l.state.facts.values() {
        if f.row.superseded_by.is_some()
          || Self::layer_of(inner, f.row.id) != Some(region)
        {
          continue;
        }
        let fresh = self.vectors.is_some()
          && l.state.vectors.get(&f.row.id)
            == Some(&text_hash(&vector_text(&f.row)));
        if fresh {
          have += 1;
        } else {
          lack += 1;
        }
      }
      Ok((have, lack))
    })
  }

  fn missing_vectors(
    &self,
    regions: &[RegionId],
    limit: usize,
  ) -> Result<Vec<VectorTodo>> {
    if self.vectors.is_none() || self.read_only {
      return Ok(Vec::new());
    }
    self.attach_ids(regions)?;
    self.with_read(|inner| {
      let mut out = Vec::new();
      for lid in regions {
        if !self.can_write(inner, *lid) {
          continue;
        }
        let Some(l) = inner.layers.get(lid) else {
          continue;
        };
        for f in l.state.facts.values() {
          if f.row.superseded_by.is_some() {
            continue;
          }
          let text = vector_text(&f.row);
          let hash = text_hash(&text);
          if l.state.vectors.get(&f.row.id) != Some(&hash) {
            out.push(VectorTodo {
              id: f.row.id,
              text,
              hash,
            });
            if out.len() == limit {
              return Ok(out);
            }
          }
        }
      }
      Ok(out)
    })
  }

  fn put_vectors(
    &mut self,
    vectors: &[(FactId, u64, Vec<f32>)],
  ) -> Result<usize> {
    let Some(model) = self.vectors.clone() else {
      return Ok(0);
    };
    if self.read_only || vectors.is_empty() {
      return Ok(0);
    }
    if self.inner.borrow().tx.is_some() {
      bail!("memory: vectors are stored outside transactions");
    }
    self.enter(true)?;
    let result = (|| -> Result<usize> {
      let mut guard = self.inner.borrow_mut();
      let inner = &mut *guard;
      let name = layers::vector_collection(&model);
      let mut per: BTreeMap<RegionId, Vec<Document>> = BTreeMap::new();
      for (id, hash, v) in vectors {
        if v.len() != model.dims {
          bail!(
            "memory: a vector of {} dimensions for a model of {}",
            v.len(),
            model.dims
          );
        }
        let Some(lid) = Self::layer_of(inner, *id) else {
          continue;
        };
        if !self.can_write(inner, lid) {
          continue;
        }
        let f = &inner.layers[&lid].state.facts[id];
        if text_hash(&vector_text(&f.row)) != *hash {
          continue;
        }
        per.entry(lid).or_default().push(
          Document::new(*id as u64)
            .vector(v.clone())
            .payload(json!({ "h": hash })),
        );
      }
      let mut stored = 0;
      for (lid, docs) in per {
        let opened = inner
          .open
          .get(&lid)
          .ok_or_else(|| anyhow!("memory: layer {lid} is not open"))?;
        let c = match opened.db.collection(&name) {
          Ok(c) => c,
          Err(_) => {
            // A new model: its collection replaces the old models'.
            for old in opened.db.list_collections()? {
              if old.starts_with("vec-") {
                opened.db.drop_collection(&old)?;
              }
            }
            opened
              .db
              .create_collection(&name, layers::vector_schema(&model))?
          }
        };
        // Vectors of facts that are gone go too.
        let st = &inner.layers[&lid].state;
        let gone: Vec<Id> = st
          .vectors
          .keys()
          .filter(|id| !st.facts.contains_key(id))
          .map(|id| Id::from(*id as u64))
          .collect();
        c.write(&docs, &gone)?;
        maintain(&c);
        let (rev, epoch) = inner.layers[&lid].seen.unwrap_or((0, 0));
        opened.records.upsert(&[meta_doc(rev + 1, epoch)])?;
        let layer = inner.layers.get_mut(&lid).expect("layer");
        layer.seen = Some((rev + 1, epoch));
        for doc in &docs {
          if let (Id::U64(id), Some(h)) = (&doc.id, doc.payload["h"].as_u64()) {
            layer.state.vectors.insert(*id as FactId, h);
          }
        }
        for id in &gone {
          if let Id::U64(id) = id {
            layer.state.vectors.remove(&(*id as FactId));
          }
        }
        stored += docs.len();
      }
      Ok(stored)
    })();
    self.exit();
    result
  }
}

/// Bytes of every file below `dir`.
pub(super) fn dir_size(dir: &Path) -> u64 {
  let mut total = 0;
  let mut stack = vec![dir.to_path_buf()];
  while let Some(d) = stack.pop() {
    let Ok(entries) = std::fs::read_dir(&d) else {
      continue;
    };
    for e in entries.flatten() {
      match e.metadata() {
        Ok(m) if m.is_dir() => stack.push(e.path()),
        Ok(m) => total += m.len(),
        Err(_) => {}
      }
    }
  }
  total
}

/// Writes facts and edges into a layer as they are, ids included, in one
/// batch (the migration from SQLite and imports of whole layers).
pub(super) fn write_raw(
  dir: &Path,
  facts: &[FactRec],
  edges: &[EdgeRow],
) -> Result<()> {
  let opened = layers::open(dir, true, Instant::now() + layers::BUSY_TIMEOUT)?;
  let mut docs: Vec<Document> = facts.iter().map(fact_doc).collect();
  docs.extend(edges.iter().map(edge_doc));
  docs.push(meta_doc(1, random_id() as u64));
  opened.records.write(&docs, &[])?;
  opened.records.flush()?;
  Ok(())
}

/// The facts closest in meaning and the full-text hits, fused by muninn's
/// hybrid fusion: a weighted sum of each list's min-max normalised scores,
/// meaning 0.7 and words 0.3 (on a German and English fixture this beat
/// reciprocal-rank fusion and other weights; see docs/memory.md). Best
/// first, at most `limit`.
pub(crate) fn fuse(
  vector: &[SearchHit],
  text: &[SearchHit],
  limit: usize,
) -> Vec<SearchHit> {
  let hits = |list: &[SearchHit]| -> Vec<muninn::SearchHit> {
    list
      .iter()
      .map(|h| muninn::SearchHit::new(h.id as u64, h.score as f32))
      .collect()
  };
  muninn::Fusion::Weighted {
    vector: MEANING_WEIGHT,
    text: 1.0 - MEANING_WEIGHT,
  }
  .fuse(&hits(vector), &hits(text), limit)
  .into_iter()
  .filter_map(|h| match h.id {
    Id::U64(id) => Some(SearchHit {
      id: id as FactId,
      score: f64::from(h.score),
    }),
    Id::Str(_) => None,
  })
  .collect()
}
