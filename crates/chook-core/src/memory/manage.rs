//! The memory manager: what `chook memory`, `/memory` and the desktop
//! app's memory view need beyond the model's tools. Every layer with its
//! numbers, moving facts between layers (one or several at once),
//! forgetting several, searching with a kind, and the graph of how facts
//! link to each other and to the files they are about.
//!
//! Facts are named as everywhere else (`name`, `region/name`), or by
//! [`super::Fact::reference`], `@<layer id>/name`, which names a fact in
//! exactly one layer even when several layers of a kind are visible (the
//! projects of a workspace, the helpers' agent layers).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;

use anyhow::{Result, anyhow, bail};

use super::engine::{Fact, Memory, is_open_reminder};
use super::recall::{Recalled, prior};
use super::store::{FactId, RegionId, RegionRow};
use super::types::{Kind, RegionKind, RegionSet, Rel};

/// A layer with its numbers, for `chook memory stats`, `memory/layers`
/// and the memory view's columns.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LayerStats {
  pub id: RegionId,
  pub kind: RegionKind,
  /// `global`, `project chook`, `agent docs`.
  pub label: String,
  /// The project's or workspace's folder, as last seen.
  pub path: Option<String>,
  /// Current facts (not superseded).
  pub facts: usize,
  pub superseded: usize,
  pub open_reminders: usize,
  /// Bytes of its database on disk.
  pub bytes: u64,
  /// When its oldest fact was saved, and its newest last changed.
  pub oldest: Option<i64>,
  pub newest: Option<i64>,
  /// Current facts with a vector for meaning search, and without one.
  pub vectors: usize,
  pub missing_vectors: usize,
  /// This handle may save to it (and move facts into it).
  pub writable: bool,
  /// A helper's agent layer, which the main agent may look at and move
  /// notes out of, but not into.
  pub helper: bool,
  /// The folder of its database.
  pub dir: Option<PathBuf>,
}

/// What happened to each fact of a bulk operation.
#[derive(Debug, Clone, Default)]
pub struct Bulk {
  /// The facts as they are now (moved), or as they were (forgotten).
  pub done: Vec<Fact>,
  /// The names that failed, with why.
  pub failed: Vec<(String, String)>,
}

/// A node of the link graph: a fact, or what facts are about (a file, a
/// tool, a topic).
#[derive(Debug, Clone)]
pub struct GraphNode {
  /// `@<layer>/name` for a fact, the entity (`file:src/x.rs`) otherwise.
  pub key: String,
  pub label: String,
  pub fact: Option<Fact>,
}

/// An edge of the link graph, between two nodes by their index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GraphEdge {
  pub from: usize,
  pub to: usize,
  pub rel: Rel,
}

/// How the facts link to each other and to what they are about.
#[derive(Debug, Clone, Default)]
pub struct Graph {
  pub nodes: Vec<GraphNode>,
  pub edges: Vec<GraphEdge>,
  /// Facts left out to stay within the limit (the least connected and
  /// least important).
  pub left_out: usize,
}

impl Memory {
  /// Every layer this handle sees, in priority order (agent, workspace,
  /// projects, global, then the helpers' agent layers), with its numbers.
  pub fn layers(&self) -> Result<Vec<LayerStats>> {
    let _held = self.held()?;
    let mut out = Vec::new();
    for r in self.readable(RegionSet::ALL) {
      let all = self.store.facts_in(&[r.id], true)?;
      let current: Vec<_> =
        all.iter().filter(|f| f.superseded_by.is_none()).collect();
      let (vectors, missing_vectors) = self.store.vector_state(r.id)?;
      let dir = self.store.layer_dir(r.id);
      let helper = self.is_helper_layer(r.id);
      out.push(LayerStats {
        id: r.id,
        kind: r.kind,
        label: Memory::label(&r),
        path: r.path.clone(),
        facts: current.len(),
        superseded: all.len() - current.len(),
        open_reminders: current.iter().filter(|f| is_open_reminder(f)).count(),
        bytes: dir
          .as_deref()
          .map(super::muninn_store::dir_size)
          .unwrap_or(0),
        oldest: all.iter().map(|f| f.created_at).min(),
        newest: all.iter().map(|f| f.updated_at).max(),
        vectors,
        missing_vectors,
        writable: self.can_write_region(&r)
          && !self.store.is_read_only()
          && !helper,
        helper,
        dir,
      });
    }
    Ok(out)
  }

  /// The layer of id `id` among those this handle sees.
  fn layer_row(&self, id: RegionId) -> Result<RegionRow> {
    self
      .readable(RegionSet::ALL)
      .into_iter()
      .find(|r| r.id == id)
      .ok_or_else(|| anyhow!("this session has no layer {id:x}"))
  }

  /// The layer of a kind a fact moves to by default: for `project`, the
  /// project its workspace or agent layer belongs to (the session's own
  /// project), else the first of the kind.
  pub fn layer_of_kind(&self, kind: RegionKind) -> Result<RegionRow> {
    self
      .view_regions()
      .into_iter()
      .filter(|r| !self.is_helper_layer(r.id))
      .find(|r| r.kind == kind)
      .ok_or_else(|| anyhow!("this session has no {kind} layer"))
  }

  /// Moves a fact to layer `target`, keeping its id and links (a note
  /// kept for the project, a project fact made global, a global one
  /// narrowed to the project). Both layers must be writable; a helper's
  /// agent layer is never a target (its notes are the helper's own); a
  /// name already taken there is refused.
  pub fn move_to_layer(
    &mut self,
    name: &str,
    target: RegionId,
  ) -> Result<Fact> {
    let fact = self.find_writable(name)?;
    let target = self.layer_row(target)?;
    if self.is_helper_layer(target.id) {
      bail!(
        "{} belongs to that helper; move notes out of it, not into it",
        Memory::label(&target)
      );
    }
    if !self.can_write_region(&target) {
      return Err(self.write_error(&target));
    }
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
    self.fill_now();
    self.to_fact(row)
  }

  /// Where `demote` moves a fact: global facts to the session's project,
  /// project and workspace facts to the agent's own layer.
  pub fn demote_target(&self, name: &str) -> Result<RegionRow> {
    let fact = self.find(name)?;
    let kind = match fact.region {
      RegionKind::Global => RegionKind::Project,
      RegionKind::Project | RegionKind::Workspace => RegionKind::Agent,
      RegionKind::Agent => {
        bail!(
          "[{}] is in an agent layer already, the narrowest",
          fact.name
        )
      }
    };
    self.layer_of_kind(kind)
  }

  /// Moves several facts to layer `target`; each one that cannot move
  /// is reported with why, the others move.
  pub fn move_many(&mut self, names: &[String], target: RegionId) -> Bulk {
    let mut out = Bulk::default();
    for name in names {
      match self.move_to_layer(name, target) {
        Ok(f) => out.done.push(f),
        Err(e) => out.failed.push((name.clone(), format!("{e:#}"))),
      }
    }
    out
  }

  /// Forgets several facts; each one that cannot go is reported with why.
  pub fn forget_many(&mut self, names: &[String]) -> Bulk {
    let mut out = Bulk::default();
    for name in names {
      match self.forget(name) {
        Ok(f) => out.done.push(f),
        Err(e) => out.failed.push((name.clone(), format!("{e:#}"))),
      }
    }
    out
  }

  /// [`Memory::recall`] limited to facts of `kind`.
  pub fn search(
    &self,
    query: &str,
    filter: RegionSet,
    kind: Option<Kind>,
    limit: usize,
  ) -> Result<Vec<Recalled>> {
    let Some(kind) = kind else {
      return self.recall(query, filter, limit);
    };
    let mut found = self.recall(query, filter, 50)?;
    found.retain(|r| r.fact.kind == kind);
    found.truncate(limit);
    Ok(found)
  }

  /// The facts of `filter` (current ones) as a graph: each fact, what it
  /// links to (`[[name]]` in its text, explicit links) and the files,
  /// tools and topics it is about. With more than `limit` facts, the
  /// most connected and important stay. Things only one fact is about
  /// are left out when the graph is full.
  pub fn graph(&self, filter: RegionSet, limit: usize) -> Result<Graph> {
    let _held = self.held()?;
    let now = self.now();
    let regions = self.readable(filter);
    let kind_of: HashMap<RegionId, RegionKind> =
      regions.iter().map(|r| (r.id, r.kind)).collect();
    let ids: Vec<RegionId> = regions.iter().map(|r| r.id).collect();
    let rows = self.store.facts_in(&ids, false)?;
    let fact_ids: Vec<FactId> = rows.iter().map(|f| f.id).collect();
    let known: HashSet<FactId> = fact_ids.iter().copied().collect();
    let edges: Vec<_> = self
      .store
      .edges_touching(&fact_ids)?
      .into_iter()
      .filter(|e| known.contains(&e.src) && known.contains(&e.dst))
      .collect();
    let mut about: BTreeMap<String, Vec<FactId>> = BTreeMap::new();
    for f in &rows {
      for (e, _) in self.store.about(f.id)? {
        about.entry(e.to_string()).or_default().push(f.id);
      }
    }
    let mut degree: HashMap<FactId, usize> = HashMap::new();
    for e in &edges {
      *degree.entry(e.src).or_default() += 1;
      *degree.entry(e.dst).or_default() += 1;
    }
    for list in about.values().filter(|l| l.len() > 1) {
      for id in list {
        *degree.entry(*id).or_default() += 1;
      }
    }
    let mut ranked: Vec<_> = rows
      .into_iter()
      .map(|f| {
        let worth = prior(&f, kind_of[&f.region], now);
        (degree.get(&f.id).copied().unwrap_or(0), worth, f)
      })
      .collect();
    ranked.sort_by(|a, b| {
      b.0
        .cmp(&a.0)
        .then(b.1.total_cmp(&a.1))
        .then(a.2.name.cmp(&b.2.name))
    });
    let left_out = ranked.len().saturating_sub(limit);
    ranked.truncate(limit);
    // Back in the order of layers and names, so the graph is stable.
    ranked.sort_by(|a, b| {
      let ka = super::engine::region_rank(kind_of[&a.2.region]);
      let kb = super::engine::region_rank(kind_of[&b.2.region]);
      (ka, a.2.region, &a.2.name).cmp(&(kb, b.2.region, &b.2.name))
    });
    let mut graph = Graph {
      left_out,
      ..Graph::default()
    };
    let mut index: HashMap<FactId, usize> = HashMap::new();
    for (_, _, row) in ranked {
      index.insert(row.id, graph.nodes.len());
      let fact = self.to_fact(row)?;
      graph.nodes.push(GraphNode {
        key: fact.reference(),
        label: fact.name.clone(),
        fact: Some(fact),
      });
    }
    for e in edges {
      if let (Some(&from), Some(&to)) = (index.get(&e.src), index.get(&e.dst)) {
        graph.edges.push(GraphEdge {
          from,
          to,
          rel: e.rel,
        });
      }
    }
    let full = graph.nodes.len() >= limit;
    for (entity, facts) in about {
      let kept: Vec<usize> = facts
        .iter()
        .filter_map(|id| index.get(id).copied())
        .collect();
      if kept.is_empty() || (kept.len() < 2 && full) {
        continue;
      }
      let at = graph.nodes.len();
      let label = entity
        .split_once(':')
        .map_or(entity.as_str(), |(_, k)| k)
        .to_string();
      graph.nodes.push(GraphNode {
        key: entity,
        label,
        fact: None,
      });
      for from in kept {
        graph.edges.push(GraphEdge {
          from,
          to: at,
          rel: Rel::About,
        });
      }
    }
    Ok(graph)
  }
}
