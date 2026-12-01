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

/// Which reminders [`Memory::browse`] keeps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReminderFilter {
  /// Not done.
  Open,
  /// Open, and up now: their day has come, or they come up at the start
  /// of a session.
  Due,
  Done,
}

/// The orders of [`Memory::browse`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum BrowseSort {
  /// Layers in priority order, then names.
  #[default]
  Layer,
  Name,
  Kind,
  Importance,
  Updated,
  Created,
  Used,
  Links,
  /// How well a fact matches the query, best first.
  Rank,
}

/// What [`Memory::browse`] lists: which facts, in which order, which
/// page of them.
#[derive(Debug, Clone, Default)]
pub struct Browse {
  /// The layer kinds; `None`: all.
  pub regions: Option<RegionSet>,
  /// Only this layer.
  pub layer: Option<RegionId>,
  pub superseded: bool,
  /// Only these kinds (empty: all).
  pub kinds: Vec<Kind>,
  pub min_importance: Option<u8>,
  pub reminders: Option<ReminderFilter>,
  /// Changed in the last this many days.
  pub changed_days: Option<u32>,
  /// About this entity (`topic:build`, `file:src/x.rs`).
  pub about: Option<String>,
  /// Only what [`Memory::recall_wide`] finds for it, ranked.
  pub query: Option<String>,
  /// Default: [`BrowseSort::Rank`] with a query, else
  /// [`BrowseSort::Layer`].
  pub sort: Option<BrowseSort>,
  pub desc: bool,
  pub offset: usize,
  /// The page's size; `None`: every fact from `offset` on.
  pub limit: Option<usize>,
  /// Count the facts by layer, kind, and so on ([`Facets`]).
  pub facets: bool,
}

/// Why [`Memory::browse`] found a fact for its query.
#[derive(Debug, Clone)]
pub struct Found {
  pub score: f64,
  pub via: super::recall::Via,
  pub reasons: Vec<String>,
  pub matched: Vec<String>,
}

/// A fact of a [`BrowsePage`].
#[derive(Debug, Clone)]
pub struct Browsed {
  pub fact: Fact,
  /// Links to and from other facts.
  pub links: usize,
  pub found: Option<Found>,
}

/// How the facts divide up (see [`Browse::facets`]): the layers over
/// every fact the handle sees, the rest over the facts of the layer
/// asked for (or of all of them).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Facets {
  pub total: usize,
  /// Per layer: its id, its label and its facts.
  pub layers: Vec<(RegionId, String, usize)>,
  pub kinds: Vec<(Kind, usize)>,
  pub importance: [usize; 4],
  pub open_reminders: usize,
  pub due_reminders: usize,
  /// Changed in the last 7 days.
  pub changed_week: usize,
  /// The entities most facts are about, most first.
  pub about: Vec<(String, usize)>,
}

/// One page of [`Memory::browse`].
#[derive(Debug, Clone, Default)]
pub struct BrowsePage {
  pub facts: Vec<Browsed>,
  /// The facts that match, on every page.
  pub total: usize,
  pub facets: Option<Facets>,
  /// Every layer the handle sees with its numbers, without what needs
  /// the disk (`bytes`, vectors).
  pub layers: Vec<LayerStats>,
}

/// Entities listed in [`Facets::about`].
const FACET_ABOUT: usize = 30;

/// Whether `f` is a reminder that comes up now.
fn is_due(f: &super::store::FactRow, now: i64) -> bool {
  use super::types::Trigger;
  is_open_reminder(f)
    && f
      .reminder
      .as_ref()
      .and_then(|r| r.trigger.as_ref())
      .is_some_and(|t| match t {
        Trigger::Session => true,
        Trigger::Date(day) => *day <= now,
        _ => false,
      })
}

impl Memory {
  /// The facts this handle sees for a list to browse: filtered, ordered
  /// and cut into a page, with their links counted and (for a query) why
  /// each was found. Thousands of facts take one pass; only the page is
  /// turned into [`Fact`]s.
  pub fn browse(&self, b: &Browse) -> Result<BrowsePage> {
    use super::store::FactRow;
    let _held = self.held()?;
    let now = self.now();
    let regions = self.readable(b.regions.unwrap_or(RegionSet::ALL));
    let order: HashMap<RegionId, usize> =
      regions.iter().enumerate().map(|(i, r)| (r.id, i)).collect();
    let all_ids: Vec<RegionId> = regions.iter().map(|r| r.id).collect();
    // One read for everything: the layers' numbers count superseded
    // facts too.
    let every = self.store.facts_in(&all_ids, true)?;
    let mut per_layer: HashMap<RegionId, Vec<&FactRow>> = HashMap::new();
    for f in &every {
      per_layer.entry(f.region).or_default().push(f);
    }
    let layers = regions
      .iter()
      .map(|r| {
        let rows = per_layer.get(&r.id).map_or(&[][..], |v| v.as_slice());
        self.layer_stats(r, rows, false)
      })
      .collect::<Result<Vec<_>>>()?;
    let all: Vec<&FactRow> = every
      .iter()
      .filter(|f| b.superseded || f.superseded_by.is_none())
      .collect();
    let in_layer = |f: &FactRow| b.layer.is_none_or(|l| f.region == l);
    let facets = b.facets.then(|| {
      let mut per_layer: HashMap<RegionId, usize> = HashMap::new();
      for f in &all {
        *per_layer.entry(f.region).or_default() += 1;
      }
      Facets {
        layers: regions
          .iter()
          .map(|r| {
            let n = per_layer.get(&r.id).copied().unwrap_or(0);
            (r.id, Memory::label(r), n)
          })
          .collect(),
        ..Facets::default()
      }
    });
    // The candidates in their first order: recall's, or the layers'.
    let mut found: HashMap<super::store::FactId, Found> = HashMap::new();
    let mut hit_rows: Vec<FactRow> = Vec::new();
    let searching = b.query.as_deref().is_some_and(|q| !q.trim().is_empty());
    if let Some(q) = b.query.as_deref().filter(|_| searching) {
      let hits = self.recall_wide(
        q.trim(),
        b.regions.unwrap_or(RegionSet::ALL),
        super::recall::WIDE_LIMIT,
      )?;
      for h in hits {
        found.insert(
          h.fact.id,
          Found {
            score: h.score,
            via: h.via,
            reasons: h.reasons,
            matched: h.matched,
          },
        );
        hit_rows.push(h.fact.row);
      }
    }
    let mut rows: Vec<&FactRow> = match searching {
      true => hit_rows.iter().filter(|f| in_layer(f)).collect(),
      false => all.iter().copied().filter(|f| in_layer(f)).collect(),
    };
    let ranked = searching;
    let base_ids: Vec<_> =
      all.iter().filter(|f| in_layer(f)).map(|f| f.id).collect();
    let need_about = b.about.is_some() || b.facets;
    let about = if need_about {
      self.store.about_many(&base_ids)?
    } else {
      HashMap::new()
    };
    let facets = facets.map(|mut fc| {
      let base: Vec<&FactRow> =
        all.iter().copied().filter(|f| in_layer(f)).collect();
      fc.total = base.len();
      let mut kinds: HashMap<Kind, usize> = HashMap::new();
      let mut entities: HashMap<String, usize> = HashMap::new();
      for f in &base {
        *kinds.entry(f.kind).or_default() += 1;
        fc.importance[usize::from(f.importance.min(3))] += 1;
        fc.open_reminders += usize::from(is_open_reminder(f));
        fc.due_reminders += usize::from(is_due(f, now));
        fc.changed_week += usize::from(now - f.updated_at <= 7 * 86_400);
        for e in about.get(&f.id).into_iter().flatten() {
          *entities.entry(e.to_string()).or_default() += 1;
        }
      }
      fc.kinds = Kind::ALL
        .iter()
        .filter_map(|k| kinds.get(k).map(|n| (*k, *n)))
        .collect();
      let mut entities: Vec<(String, usize)> = entities.into_iter().collect();
      entities.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
      entities.truncate(FACET_ABOUT);
      fc.about = entities;
      fc
    });
    let since = b.changed_days.map(|d| now - i64::from(d) * 86_400);
    rows.retain(|f| {
      (b.kinds.is_empty() || b.kinds.contains(&f.kind))
        && b.min_importance.is_none_or(|m| f.importance >= m)
        && since.is_none_or(|s| f.updated_at >= s)
        && match b.reminders {
          None => true,
          Some(ReminderFilter::Open) => is_open_reminder(f),
          Some(ReminderFilter::Due) => is_due(f, now),
          Some(ReminderFilter::Done) => {
            f.kind == Kind::Reminder && !is_open_reminder(f)
          }
        }
        && b.about.as_ref().is_none_or(|want| {
          about
            .get(&f.id)
            .is_some_and(|list| list.iter().any(|e| e.to_string() == *want))
        })
    });
    // Links, counted once for every candidate (a sort may need them).
    let ids: Vec<_> = rows.iter().map(|f| f.id).collect();
    let mut links: HashMap<super::store::FactId, usize> = HashMap::new();
    for e in self.store.edges_touching(&ids)? {
      *links.entry(e.src).or_default() += 1;
      *links.entry(e.dst).or_default() += 1;
    }
    let sort = b.sort.unwrap_or(if ranked {
      BrowseSort::Rank
    } else {
      BrowseSort::Layer
    });
    let rank: HashMap<super::store::FactId, usize> =
      rows.iter().enumerate().map(|(i, f)| (f.id, i)).collect();
    let layer_of = |f: &FactRow| order.get(&f.region).copied().unwrap_or(0);
    let n_links = |f: &FactRow| links.get(&f.id).copied().unwrap_or(0);
    rows.sort_by(|a, c| {
      use std::cmp::Ordering;
      let by = match sort {
        BrowseSort::Layer => layer_of(a).cmp(&layer_of(c)),
        BrowseSort::Name => Ordering::Equal,
        BrowseSort::Kind => a.kind.as_str().cmp(c.kind.as_str()),
        BrowseSort::Importance => a.importance.cmp(&c.importance),
        BrowseSort::Updated => a.updated_at.cmp(&c.updated_at),
        BrowseSort::Created => a.created_at.cmp(&c.created_at),
        BrowseSort::Used => a.use_count.cmp(&c.use_count),
        BrowseSort::Links => n_links(a).cmp(&n_links(c)),
        BrowseSort::Rank => rank[&a.id].cmp(&rank[&c.id]),
      };
      let by = if b.desc { by.reverse() } else { by };
      by.then_with(|| a.name.cmp(&c.name))
        .then_with(|| layer_of(a).cmp(&layer_of(c)))
    });
    let total = rows.len();
    let end = match b.limit {
      Some(l) => b.offset.saturating_add(l).min(total),
      None => total,
    };
    let start = b.offset.min(end);
    let mut facts = Vec::with_capacity(end - start);
    for row in &rows[start..end] {
      facts.push(Browsed {
        fact: self.to_fact((*row).clone())?,
        links: n_links(row),
        found: found.remove(&row.id),
      });
    }
    Ok(BrowsePage {
      facts,
      total,
      facets,
      layers,
    })
  }

  /// Every layer this handle sees, in priority order (agent, workspace,
  /// projects, global, then the helpers' agent layers), with its numbers.
  pub fn layers(&self) -> Result<Vec<LayerStats>> {
    let _held = self.held()?;
    let mut out = Vec::new();
    for r in self.readable(RegionSet::ALL) {
      let all = self.store.facts_in(&[r.id], true)?;
      let all: Vec<&super::store::FactRow> = all.iter().collect();
      out.push(self.layer_stats(&r, &all, true)?);
    }
    Ok(out)
  }

  /// The numbers of layer `r` from its facts `all` (superseded ones
  /// included); with `full` also its size on disk and its vectors, which
  /// take a look at the disk.
  fn layer_stats(
    &self,
    r: &RegionRow,
    all: &[&super::store::FactRow],
    full: bool,
  ) -> Result<LayerStats> {
    let current: Vec<_> =
      all.iter().filter(|f| f.superseded_by.is_none()).collect();
    let (vectors, missing_vectors) = match full {
      true => self.store.vector_state(r.id)?,
      false => (0, 0),
    };
    let dir = self.store.layer_dir(r.id);
    let helper = self.is_helper_layer(r.id);
    Ok(LayerStats {
      id: r.id,
      kind: r.kind,
      label: Memory::label(r),
      path: r.path.clone(),
      facts: current.len(),
      superseded: all.len() - current.len(),
      open_reminders: current.iter().filter(|f| is_open_reminder(f)).count(),
      bytes: dir
        .as_deref()
        .filter(|_| full)
        .map(super::muninn_store::dir_size)
        .unwrap_or(0),
      oldest: all.iter().map(|f| f.created_at).min(),
      newest: all.iter().map(|f| f.updated_at).max(),
      vectors,
      missing_vectors,
      writable: self.can_write_region(r)
        && !self.store.is_read_only()
        && !helper,
      helper,
      dir,
    })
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
