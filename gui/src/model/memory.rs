//! The memory view's state: a list of the notes as a mail client lists
//! mail, however many there are.
//!
//! The engine pages the list (`memory/list` with `offset` and `limit`,
//! filtered, sorted and searched on its side); the view keeps the pages
//! it was given, by row, and asks for the ones that come into view
//! ([`Model::memory_need`]). A new filter, order or search starts a new
//! *generation*: answers for an older one are dropped. A change to the
//! memory (made here, or the model's, announced by `memory_changed`)
//! starts a new *revision*: the rows on show stay until their fresh
//! page arrives, so nothing flickers, and changes that come in quick
//! succession are fetched once.
//!
//! Next to the list: the layers and filters with their numbers
//! (`facets`), the layers' sizes (`memory/layers`), the link graph
//! (`memory/graph`), the note on show (`memory/get`), the selected notes
//! (for forgetting, promoting, demoting, marking done or moving several
//! at once) and a note being written or changed.
//!
//! Notes are named by [`fact_ref`], `@<layer>/<name>`, which is exact
//! even when several layers of a kind are visible (projects, helpers).

use std::collections::{BTreeMap, HashMap, HashSet};

use chook_protocol::{
  MemoryBulkResult, MemoryFacets, MemoryFact, MemoryFactDetails, MemoryFound,
  MemoryGraph, MemoryKind, MemoryLayers, MemoryList, MemoryRegion,
  MemoryRegionKind, MemoryReminderFilter, MemorySort, NoticeKind, method,
};
use serde_json::{Map, Value, json};

use super::{Dialog, Model, Pending, parse};

/// Rows per `memory/list` page.
pub const PAGE: usize = 200;
/// Days that count as "changed recently".
pub const RECENT_DAYS: u32 = 7;

/// The list, or the link graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MemoryMode {
  #[default]
  List,
  Graph,
}

/// What the list is narrowed to (the left column).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MemoryFilter {
  /// One layer (its id).
  pub layer: Option<String>,
  pub kind: Option<MemoryKind>,
  pub min_importance: Option<u8>,
  pub reminders: Option<MemoryReminderFilter>,
  /// Changed in the last [`RECENT_DAYS`] days.
  pub recent: bool,
  /// About this file, tool or topic (`topic:build`).
  pub about: Option<String>,
}

impl MemoryFilter {
  /// Whether anything but the layer narrows the list.
  pub fn narrows(&self) -> bool {
    self.kind.is_some()
      || self.min_importance.is_some()
      || self.reminders.is_some()
      || self.recent
      || self.about.is_some()
  }

  fn params(&self, p: &mut Map<String, Value>) {
    if let Some(l) = &self.layer {
      p.insert("layer".into(), json!(l));
    }
    if let Some(k) = self.kind {
      p.insert("kinds".into(), json!([k]));
    }
    if let Some(i) = self.min_importance {
      p.insert("min_importance".into(), json!(i));
    }
    if let Some(r) = self.reminders {
      p.insert("reminders".into(), json!(r));
    }
    if self.recent {
      p.insert("changed_days".into(), json!(RECENT_DAYS));
    }
    if let Some(a) = &self.about {
      p.insert("about".into(), json!(a));
    }
  }
}

/// A row of the list: a note, and why a search found it.
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryRow {
  pub fact: MemoryFact,
  /// [`fact_ref`] of the note.
  pub r: String,
  pub found: Option<MemoryFound>,
}

#[derive(Debug, Clone, PartialEq)]
struct Page {
  rows: Vec<MemoryRow>,
  /// Of the current revision (else shown until the fresh one comes).
  fresh: bool,
}

/// What a bulk action needs to know of a selected note, kept when its
/// row is no longer loaded.
#[derive(Debug, Clone, PartialEq)]
pub struct Picked {
  pub region: MemoryRegionKind,
  pub layer: String,
  /// An open reminder (it can be marked done).
  pub open_reminder: bool,
}

/// The memory view.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MemoryView {
  /// The layers the session sees, once the list answered.
  pub regions: Vec<MemoryRegion>,
  /// Why there is no memory here (a plain chat, `--no-memory`).
  pub off: Option<String>,
  /// Why the list could not be had.
  pub error: Option<String>,
  /// The layers' sizes, once `memory/layers` answered.
  pub layers: Option<MemoryLayers>,
  /// The numbers of the left column.
  pub facets: Option<MemoryFacets>,
  pub filter: MemoryFilter,
  /// The order; none: by layer, or by rank while searching.
  pub sort: Option<MemorySort>,
  pub desc: bool,
  /// The words searched for (empty: no search).
  pub query: String,
  pub generation: u64,
  pub revision: u64,
  /// Rows that match, once the first page of this generation came.
  pub total: Option<usize>,
  pages: HashMap<usize, Page>,
  /// Pages asked for in this generation and revision.
  asked: HashSet<usize>,
  facets_asked: bool,
  /// A change came while a refresh was on its way: once more after it.
  refresh_again: bool,
  /// Row of each loaded note.
  index: HashMap<String, usize>,
  /// The row the keys move from.
  pub cursor: Option<usize>,
  /// Where a Shift range starts.
  pub anchor: Option<usize>,
  /// The selected notes.
  pub selected: BTreeMap<String, Picked>,
  /// A range selected over rows not loaded yet: they join when they
  /// come.
  pending_range: Option<(usize, usize)>,
  /// The note in the pane on the right ([`fact_ref`], or a name from a
  /// link until its details come).
  pub shown: Option<String>,
  /// The note on show in full, once `memory/get` answered.
  pub details: Option<MemoryFactDetails>,
  /// A note being written or changed.
  pub edit: Option<MemoryEdit>,
  /// Forgetting the selected notes waits for a yes.
  pub confirm_forget: bool,
  pub mode: MemoryMode,
  /// The link graph, asked for when first shown.
  pub graph: Option<MemoryGraph>,
  /// Bumped whenever the graph changes, for its layout.
  pub graph_rev: u64,
  /// A row the list should scroll to (taken by the app).
  pub scroll_to: Option<usize>,
  /// A new list: back to its top (taken by the app).
  pub scroll_top: bool,
  /// Notes that just moved (moved rows flash in the list).
  pub arrived: Vec<String>,
}

/// A note being written (no `name`) or changed. Its texts live in the
/// app's text fields.
#[derive(Debug, Clone, PartialEq)]
pub struct MemoryEdit {
  /// The note being changed ([`fact_ref`]); none for a new one.
  pub name: Option<String>,
  pub kind: MemoryKind,
  /// 0 trivia, 1 normal, 2 important, 3 never to be forgotten.
  pub importance: u8,
}

/// What a `memory/*` request was for.
#[derive(Debug, Clone, PartialEq)]
pub enum MemoryPending {
  /// A page of the list.
  Page {
    generation: u64,
    revision: u64,
    page: usize,
  },
  Layers,
  Graph,
  Get(String),
  /// A change of one note: the notice to give, then everything again.
  Changed(String),
  /// One of several changes: no notice of its own.
  Quiet,
  /// `memory/move` to a layer label, or `memory/forget_many`.
  Moved(String),
  Forgot,
}

/// `@<layer>/<name>`, or `region/name` from an engine without layer ids.
pub fn fact_ref(f: &MemoryFact) -> String {
  if !f.layer.is_empty() {
    return format!("@{}/{}", f.layer, f.name);
  }
  format!("{}/{}", region_name(f.region), f.name)
}

fn region_name(k: MemoryRegionKind) -> &'static str {
  match k {
    MemoryRegionKind::Global => "global",
    MemoryRegionKind::Project => "project",
    MemoryRegionKind::Workspace => "workspace",
    MemoryRegionKind::Agent => "agent",
  }
}

/// A reminder that is not done yet.
pub fn open_reminder(f: &MemoryFact) -> bool {
  f.reminder.as_ref().is_some_and(|r| r.done.is_none())
}

/// The layer kinds from the narrowest to the widest.
const WIDENING: [MemoryRegionKind; 4] = [
  MemoryRegionKind::Agent,
  MemoryRegionKind::Workspace,
  MemoryRegionKind::Project,
  MemoryRegionKind::Global,
];

impl MemoryView {
  /// Row `i`, when its page is loaded.
  pub fn row(&self, i: usize) -> Option<&MemoryRow> {
    self.pages.get(&(i / PAGE))?.rows.get(i % PAGE)
  }

  /// The row of note `r`, when loaded.
  pub fn row_of(&self, r: &str) -> Option<usize> {
    self.index.get(r).copied()
  }

  /// Note `r`, when its row is loaded.
  pub fn fact(&self, r: &str) -> Option<&MemoryFact> {
    self
      .row_of(r)
      .and_then(|i| self.row(i))
      .map(|row| &row.fact)
  }

  /// The rows loaded, in no particular order.
  pub fn loaded(&self) -> usize {
    self.index.len()
  }

  /// Whether a page of the current generation is on its way.
  pub fn loading(&self) -> bool {
    !self.asked.is_empty()
  }

  /// The order in effect.
  pub fn order(&self) -> MemorySort {
    self.sort.unwrap_or(if self.query.trim().is_empty() {
      MemorySort::Layer
    } else {
      MemorySort::Rank
    })
  }

  /// The selected notes, in order of their names.
  pub fn targets(&self) -> Vec<String> {
    self.selected.keys().cloned().collect()
  }

  /// The label of layer `id`.
  pub fn layer_label(&self, id: &str) -> String {
    self
      .regions
      .iter()
      .find(|r| r.id == id)
      .map(|r| r.label.clone())
      .unwrap_or_else(|| "that layer".into())
  }

  /// Whether notes may be moved into layer `id`.
  pub fn droppable(&self, id: &str) -> bool {
    self
      .regions
      .iter()
      .find(|r| r.id == id)
      .is_some_and(|r| r.writable && !r.helper)
  }

  /// The kind one step wider (`up`) or narrower than `from` that the
  /// session can save to.
  pub fn step_kind(
    &self,
    from: MemoryRegionKind,
    up: bool,
  ) -> Option<MemoryRegionKind> {
    let at = WIDENING.iter().position(|k| *k == from)?;
    let open = |k: &MemoryRegionKind| {
      self
        .regions
        .iter()
        .any(|r| r.kind == *k && r.writable && !r.helper)
    };
    if up {
      WIDENING[at + 1..].iter().find(|k| open(k)).copied()
    } else {
      WIDENING[..at].iter().rev().find(|k| open(k)).copied()
    }
  }

  fn picked(&self, f: &MemoryFact) -> Picked {
    Picked {
      region: f.region,
      layer: f.layer.clone(),
      open_reminder: open_reminder(f),
    }
  }

  fn clear_rows(&mut self) {
    self.pages.clear();
    self.asked.clear();
    self.index.clear();
    self.total = None;
    self.facets_asked = false;
    self.pending_range = None;
  }

  /// Selects the loaded rows `lo..=hi`; the others join when they come.
  fn select_range(&mut self, lo: usize, hi: usize) {
    let (lo, hi) = (lo.min(hi), lo.max(hi));
    self.selected.clear();
    let mut missing = false;
    for i in lo..=hi {
      match self.row(i) {
        Some(row) => {
          let p = self.picked(&row.fact);
          self.selected.insert(row.r.clone(), p);
        }
        None => missing = true,
      }
    }
    self.pending_range = missing.then_some((lo, hi));
  }
}

impl Model {
  fn memory_view(&mut self) -> Option<&mut MemoryView> {
    match &mut self.dialog {
      Some(Dialog::Memory(v)) => Some(v),
      _ => None,
    }
  }

  /// The memory view, if it is open.
  pub fn memory(&self) -> Option<&MemoryView> {
    match &self.dialog {
      Some(Dialog::Memory(v)) => Some(v),
      _ => None,
    }
  }

  /// Opens the memory view (or refreshes it): the first page with the
  /// numbers, the layers' sizes, and the graph when it is on show.
  pub fn open_memory(&mut self) {
    if !self.ready() {
      return;
    }
    let view = match self.dialog.take() {
      Some(Dialog::Memory(v)) => *v,
      _ => MemoryView::default(),
    };
    self.dialog = Some(Dialog::Memory(Box::new(view)));
    self.memory_refresh();
    // The first page at once; the rest as they come into view.
    self.memory_need(0, 0);
  }

  /// The memory changed: everything on show again, the rows kept until
  /// their fresh pages come. Changes while that is on its way are
  /// fetched once more after it.
  pub fn memory_refresh(&mut self) {
    let Some(v) = self.memory_view() else {
      return;
    };
    if v.loading() && v.total.is_some() {
      v.refresh_again = true;
      return;
    }
    v.revision += 1;
    v.refresh_again = false;
    v.facets_asked = false;
    v.asked.clear();
    for p in v.pages.values_mut() {
      p.fresh = false;
    }
    let graph = v.mode == MemoryMode::Graph;
    let shown = v.shown.clone().filter(|_| v.edit.is_none());
    self.memory_request(
      method::MEMORY_LAYERS,
      json!({}),
      MemoryPending::Layers,
    );
    if graph {
      self.memory_request(
        method::MEMORY_GRAPH,
        json!({}),
        MemoryPending::Graph,
      );
    }
    if let Some(r) = shown {
      self.memory_get(&r);
    }
  }

  /// Something changed the memory (the model, another window): the view
  /// follows.
  pub(super) fn memory_changed(&mut self) {
    if self.memory().is_some() {
      self.memory_refresh();
      if let Some(v) = self.memory_view() {
        // The graph follows the facts.
        if v.mode != MemoryMode::Graph {
          v.graph = None;
        }
      }
    }
  }

  fn memory_request(&mut self, name: &str, params: Value, p: MemoryPending) {
    self.request(name, params, Pending::Memory(p));
  }

  fn memory_get(&mut self, r: &str) {
    self.memory_request(
      method::MEMORY_GET,
      json!({"name": r}),
      MemoryPending::Get(r.to_string()),
    );
  }

  /// The rows `first..=last` are (about to be) on show: asks for their
  /// pages and the next ones that are missing or stale.
  pub fn memory_need(&mut self, first: usize, last: usize) {
    let Some(v) = self.memory_view() else {
      return;
    };
    if v.off.is_some() || v.error.is_some() {
      return;
    }
    let lo = first.saturating_sub(PAGE / 2) / PAGE;
    let mut hi = (last + PAGE / 2) / PAGE;
    if let Some(t) = v.total {
      hi = hi.min(t.saturating_sub(1) / PAGE);
    } else {
      // The first page tells how many there are.
      hi = lo;
    }
    let pages: Vec<usize> = (lo..=hi)
      .filter(|p| {
        !v.asked.contains(p) && v.pages.get(p).is_none_or(|pg| !pg.fresh)
      })
      .collect();
    for p in pages {
      self.memory_page(p);
    }
  }

  /// Asks for page `page` of the current list.
  fn memory_page(&mut self, page: usize) {
    let Some(v) = self.memory_view() else {
      return;
    };
    let mut params = Map::new();
    v.filter.params(&mut params);
    if !v.query.trim().is_empty() {
      params.insert("query".into(), json!(v.query.trim()));
    }
    if let Some(s) = v.sort {
      params.insert("sort".into(), json!(s));
    }
    if v.desc {
      params.insert("desc".into(), json!(true));
    }
    params.insert("offset".into(), json!(page * PAGE));
    params.insert("limit".into(), json!(PAGE));
    if !v.facets_asked {
      v.facets_asked = true;
      params.insert("facets".into(), json!(true));
    }
    v.asked.insert(page);
    let pending = MemoryPending::Page {
      generation: v.generation,
      revision: v.revision,
      page,
    };
    self.memory_request(method::MEMORY_LIST, Value::Object(params), pending);
  }

  /// A new list (filter, order, search): from its top, nothing selected.
  fn memory_new_list(&mut self) {
    let Some(v) = self.memory_view() else {
      return;
    };
    v.generation += 1;
    v.clear_rows();
    v.cursor = None;
    v.anchor = None;
    v.selected.clear();
    v.confirm_forget = false;
    v.scroll_top = true;
    self.memory_need(0, 0);
  }

  /// The list or the graph (asked for the first time).
  pub fn memory_mode(&mut self, mode: MemoryMode) {
    let Some(v) = self.memory_view() else {
      return;
    };
    v.mode = mode;
    if mode == MemoryMode::Graph && v.graph.is_none() {
      self.memory_request(
        method::MEMORY_GRAPH,
        json!({}),
        MemoryPending::Graph,
      );
    }
  }

  /// Searches (the app waits until typing pauses); an empty query lists
  /// everything again.
  pub fn memory_search(&mut self, query: &str) {
    let Some(v) = self.memory_view() else {
      return;
    };
    if v.query.trim() == query.trim() {
      v.query = query.to_string();
      return;
    }
    v.query = query.to_string();
    // A search orders by rank unless a column was chosen.
    if v.sort == Some(MemorySort::Rank) && query.trim().is_empty() {
      v.sort = None;
    }
    self.memory_new_list();
  }

  /// Narrows the list (the left column); the same filter again widens
  /// it.
  pub fn memory_filter(&mut self, f: impl FnOnce(&mut MemoryFilter)) {
    let Some(v) = self.memory_view() else {
      return;
    };
    let before = v.filter.clone();
    f(&mut v.filter);
    if v.filter != before {
      self.memory_new_list();
    }
  }

  /// Orders by `col`; the same column again turns the order around.
  pub fn memory_sort(&mut self, col: MemorySort) {
    let Some(v) = self.memory_view() else {
      return;
    };
    if v.order() == col {
      v.desc = !v.desc;
    } else {
      v.sort = Some(col);
      // Dates, importance and links: the most first.
      v.desc = matches!(
        col,
        MemorySort::Updated
          | MemorySort::Created
          | MemorySort::Importance
          | MemorySort::Links
          | MemorySort::Used
      );
    }
    self.memory_new_list();
  }

  /// Shows note `r` in the pane (`None` closes it).
  pub fn memory_show(&mut self, r: Option<&str>) {
    let Some(v) = self.memory_view() else {
      return;
    };
    if v.shown.as_deref() == r && (r.is_none() || v.details.is_some()) {
      return;
    }
    v.shown = r.map(str::to_string);
    v.details = None;
    v.edit = None;
    if let Some(r) = r {
      let r = r.to_string();
      self.memory_get(&r);
    }
  }

  /// A row clicked: plain selects and shows it, Ctrl adds or removes
  /// it, Shift selects the range from the last one clicked.
  pub fn memory_click_row(&mut self, i: usize, ctrl: bool, shift: bool) {
    let Some(v) = self.memory_view() else {
      return;
    };
    let Some(row) = v.row(i).cloned() else {
      return;
    };
    v.confirm_forget = false;
    v.cursor = Some(i);
    if shift {
      let from = v.anchor.unwrap_or(i);
      v.select_range(from, i);
      return;
    }
    v.anchor = Some(i);
    if ctrl {
      if v.selected.remove(&row.r).is_none() {
        let p = v.picked(&row.fact);
        v.selected.insert(row.r.clone(), p);
      }
      return;
    }
    v.selected.clear();
    v.pending_range = None;
    let p = v.picked(&row.fact);
    v.selected.insert(row.r.clone(), p);
    self.memory_show(Some(&row.r));
  }

  /// Moves the cursor by `delta` rows (PgUp/PgDn by a screen, Home/End
  /// by everything); with `extend` the selection grows from where it
  /// started, else the row under the cursor is selected and shown.
  pub fn memory_move_cursor(&mut self, delta: i64, extend: bool) {
    let Some(v) = self.memory_view() else {
      return;
    };
    let Some(total) = v.total.filter(|t| *t > 0) else {
      return;
    };
    // Without a cursor, Down starts at the first row, Up at the last.
    let from = match v.cursor {
      Some(c) => c as i64,
      None if delta > 0 => -1,
      None => total as i64,
    };
    let to = from.saturating_add(delta).clamp(0, total as i64 - 1) as usize;
    v.cursor = Some(to);
    v.scroll_to = Some(to);
    v.confirm_forget = false;
    if extend {
      let from = v.anchor.unwrap_or(to);
      v.anchor = Some(from);
      v.select_range(from, to);
      self.memory_need(to, to);
      return;
    }
    v.anchor = Some(to);
    v.selected.clear();
    v.pending_range = None;
    match v.row(to).cloned() {
      Some(row) => {
        let p = v.picked(&row.fact);
        v.selected.insert(row.r.clone(), p);
        self.memory_show(Some(&row.r));
      }
      // Selected and shown when its page comes.
      None => {
        v.pending_range = Some((to, to));
        self.memory_need(to, to);
      }
    }
  }

  /// Space: adds the row under the cursor to the selection, or takes it
  /// out.
  pub fn memory_toggle_cursor(&mut self) {
    if let Some(i) = self.memory().and_then(|v| v.cursor) {
      self.memory_click_row(i, true, false);
    }
  }

  /// Ctrl+A: every row of the list (the pages not loaded yet join as
  /// they come).
  pub fn memory_select_all(&mut self) {
    let Some(v) = self.memory_view() else {
      return;
    };
    let Some(total) = v.total.filter(|t| *t > 0) else {
      return;
    };
    v.select_range(0, total - 1);
    v.confirm_forget = false;
    if v.pending_range.is_some() {
      let missing: Vec<usize> = (0..=(total - 1) / PAGE)
        .filter(|p| !v.pages.contains_key(p) && !v.asked.contains(p))
        .collect();
      for p in missing {
        self.memory_page(p);
      }
    }
  }

  /// Unselects everything.
  pub fn memory_unselect(&mut self) {
    if let Some(v) = self.memory_view() {
      v.selected.clear();
      v.pending_range = None;
      v.confirm_forget = false;
    }
  }

  /// Type-ahead: the next loaded row after the cursor whose name starts
  /// with `prefix` (or contains it, when none starts with it). Returns
  /// whether one was found.
  pub fn memory_type_ahead(&mut self, prefix: &str) -> bool {
    let Some(v) = self.memory() else {
      return false;
    };
    let Some(total) = v.total.filter(|t| *t > 0) else {
      return false;
    };
    let prefix = prefix.to_lowercase();
    // A new letter looks further; more letters refine where it is.
    let start = match (v.cursor, prefix.chars().count() > 1) {
      (Some(c), true) => c,
      (Some(c), false) => c + 1,
      (None, _) => 0,
    };
    let order = (0..total).map(|k| (start + k) % total);
    let name = |i: usize| v.row(i).map(|r| r.fact.name.to_lowercase());
    let hit = order
      .clone()
      .find(|&i| name(i).is_some_and(|n| n.starts_with(&prefix)))
      .or_else(|| {
        order
          .clone()
          .find(|&i| name(i).is_some_and(|n| n.contains(&prefix)))
      });
    let Some(to) = hit else {
      return false;
    };
    let from = v.cursor.unwrap_or(0) as i64;
    self.memory_move_cursor(to as i64 - from, false);
    true
  }

  /// Moves notes to layer `layer` (dragged there, or from the pane).
  pub fn memory_move(&mut self, names: Vec<String>, layer: &str) {
    let Some(v) = self.memory() else {
      return;
    };
    if names.is_empty() {
      return;
    }
    let label = v.layer_label(layer);
    self.memory_request(
      method::MEMORY_MOVE,
      json!({"names": names, "layer": layer}),
      MemoryPending::Moved(label),
    );
  }

  /// Moves the selected notes one layer wider (`up`) or narrower: each
  /// to the session's layer of the next kind it can save to.
  pub fn memory_step_layer(&mut self, up: bool) {
    let Some(v) = self.memory() else {
      return;
    };
    let mut groups: BTreeMap<&'static str, (MemoryRegionKind, Vec<String>)> =
      BTreeMap::new();
    let mut stuck = 0;
    for (r, p) in &v.selected {
      match v.step_kind(p.region, up) {
        Some(k) => groups
          .entry(region_name(k))
          .or_insert((k, Vec::new()))
          .1
          .push(r.clone()),
        None => stuck += 1,
      }
    }
    if stuck > 0 {
      let way = if up { "wider" } else { "narrower" };
      self.notice(
        NoticeKind::Warning,
        format!(
          "{stuck} note{} cannot go {way}: there is no layer for it",
          if stuck == 1 { "" } else { "s" }
        ),
      );
    }
    for (name, (kind, names)) in groups {
      self.memory_request(
        method::MEMORY_MOVE,
        json!({"names": names, "to": kind}),
        MemoryPending::Moved(name.to_string()),
      );
    }
  }

  /// Asks before forgetting the selected notes (or the one on show).
  pub fn memory_ask_forget(&mut self, ask: bool) {
    if let Some(v) = self.memory_view() {
      v.confirm_forget = ask && (!v.selected.is_empty() || v.shown.is_some());
    }
  }

  /// The notes a Forget works on: the selected ones, else the one on
  /// show.
  pub fn memory_forget_targets(&self) -> Vec<String> {
    let Some(v) = self.memory() else {
      return Vec::new();
    };
    if v.selected.is_empty() {
      v.details
        .as_ref()
        .map(|d| fact_ref(&d.fact))
        .or_else(|| v.shown.clone())
        .into_iter()
        .collect()
    } else {
      v.targets()
    }
  }

  /// The note on show, for a move from the pane.
  pub fn memory_shown_target(&self) -> Vec<String> {
    self
      .memory()
      .and_then(|v| {
        v.details
          .as_ref()
          .map(|d| fact_ref(&d.fact))
          .or_else(|| v.shown.clone())
      })
      .into_iter()
      .collect()
  }

  /// Forgets the selected notes, or the note on show when none is
  /// selected: one request, however many.
  pub fn memory_forget(&mut self) {
    let names = self.memory_forget_targets();
    let Some(v) = self.memory_view() else {
      return;
    };
    v.confirm_forget = false;
    if names.is_empty() {
      return;
    }
    self.memory_request(
      method::MEMORY_FORGET_MANY,
      json!({"names": names}),
      MemoryPending::Forgot,
    );
  }

  /// Marks reminder `r` done, or open again.
  pub fn memory_done(&mut self, r: &str, done: bool) {
    let name = r.rsplit('/').next().unwrap_or(r).to_string();
    let what = if done {
      format!("{name} is done")
    } else {
      format!("{name} is open again")
    };
    self.memory_request(
      method::MEMORY_UPDATE,
      json!({"name": r, "done": done}),
      MemoryPending::Changed(what),
    );
  }

  /// Marks the selected open reminders done.
  pub fn memory_done_selected(&mut self) {
    let Some(v) = self.memory() else {
      return;
    };
    let open: Vec<String> = v
      .selected
      .iter()
      .filter(|(_, p)| p.open_reminder)
      .map(|(r, _)| r.clone())
      .collect();
    if open.is_empty() {
      self.notice(
        NoticeKind::Note,
        "none of the selected notes is an open reminder",
      );
      return;
    }
    let n = open.len();
    for (i, r) in open.into_iter().enumerate() {
      let pending = if i + 1 == n {
        MemoryPending::Changed(format!(
          "{n} reminder{} done",
          if n == 1 { "" } else { "s" }
        ))
      } else {
        MemoryPending::Quiet
      };
      self.memory_request(
        method::MEMORY_UPDATE,
        json!({"name": r, "done": true}),
        pending,
      );
    }
  }

  /// Starts a new note.
  pub fn memory_new(&mut self) {
    if let Some(v) = self.memory_view() {
      v.edit = Some(MemoryEdit {
        name: None,
        kind: MemoryKind::Note,
        importance: 1,
      });
    }
  }

  /// Starts changing the note on show. Returns its description and body
  /// for the fields; none while its details are not there.
  pub fn memory_edit(&mut self) -> Option<(String, String)> {
    let v = self.memory_view()?;
    let d = v.details.clone()?;
    v.edit = Some(MemoryEdit {
      name: Some(fact_ref(&d.fact)),
      kind: d.fact.kind,
      importance: d.fact.importance,
    });
    Some((d.fact.description.clone(), d.body.clone()))
  }

  /// The note form, if one is open.
  pub fn memory_form(&self) -> Option<&MemoryEdit> {
    self.memory().and_then(|v| v.edit.as_ref())
  }

  pub fn memory_set_importance(&mut self, importance: u8) {
    if let Some(e) = self.memory_view().and_then(|v| v.edit.as_mut()) {
      e.importance = importance.min(3);
    }
  }

  pub fn memory_set_kind(&mut self, kind: MemoryKind) {
    if let Some(e) = self.memory_view().and_then(|v| v.edit.as_mut()) {
      e.kind = kind;
    }
  }

  /// Closes the note form without saving.
  pub fn memory_cancel_edit(&mut self) {
    if let Some(v) = self.memory_view() {
      v.edit = None;
    }
  }

  /// Saves the note form: `memory/remember` for a new note,
  /// `memory/update` for a changed one. Returns false (the form stays)
  /// when a name or description is missing.
  pub fn memory_save(
    &mut self,
    name: &str,
    description: &str,
    body: &str,
  ) -> bool {
    let Some(e) = self.memory_form().cloned() else {
      return false;
    };
    let description = description.trim();
    if description.is_empty() {
      self.notice(NoticeKind::Warning, "a note needs a description");
      return false;
    }
    match e.name {
      None => {
        let name = name.trim();
        if name.is_empty() {
          self.notice(NoticeKind::Warning, "a note needs a name");
          return false;
        }
        self.memory_request(
          method::MEMORY_REMEMBER,
          json!({"name": name, "description": description, "body": body,
                 "kind": e.kind, "importance": e.importance}),
          MemoryPending::Changed(format!("remembered {name}")),
        );
      }
      Some(r) => {
        let short = r.rsplit('/').next().unwrap_or("").to_string();
        self.memory_request(
          method::MEMORY_UPDATE,
          json!({"name": r, "description": description, "body": body,
                 "kind": e.kind, "importance": e.importance}),
          MemoryPending::Changed(format!("saved {short}")),
        );
      }
    }
    if let Some(v) = self.memory_view() {
      v.edit = None;
    }
    true
  }
}

/// A page of the list arrived.
fn page_answered(
  m: &mut Model,
  generation: u64,
  revision: u64,
  page: usize,
  result: Value,
) {
  let Ok(list) = parse::<MemoryList>(result) else {
    return;
  };
  let mut show: Option<String> = None;
  let again = {
    let Some(v) = m.memory_view() else {
      return;
    };
    if generation != v.generation {
      return;
    }
    let current = revision == v.revision;
    if current {
      v.asked.remove(&page);
    }
    if !list.enabled {
      v.off = Some(list.off.unwrap_or_else(|| "switched off".into()));
      v.asked.clear();
      return;
    }
    v.regions = list.regions;
    if let Some(f) = list.facets {
      v.facets = Some(f);
    }
    let total = list
      .total
      .map(|t| t as usize)
      .unwrap_or(page * PAGE + list.facts.len());
    v.total = Some(total);
    let rows: Vec<MemoryRow> = list
      .facts
      .into_iter()
      .enumerate()
      .map(|(k, fact)| MemoryRow {
        r: fact_ref(&fact),
        found: list.found.get(k).cloned(),
        fact,
      })
      .collect();
    // The rows of this page replace those it had.
    if let Some(old) = v.pages.get(&page) {
      for row in &old.rows {
        if v.index.get(&row.r).is_some_and(|i| i / PAGE == page) {
          v.index.remove(&row.r);
        }
      }
    }
    for (k, row) in rows.iter().enumerate() {
      v.index.insert(row.r.clone(), page * PAGE + k);
    }
    v.pages.insert(
      page,
      Page {
        rows,
        fresh: current,
      },
    );
    // Pages past the end are gone (notes were forgotten).
    let last = total.saturating_sub(1) / PAGE;
    let gone: Vec<usize> = v
      .pages
      .keys()
      .copied()
      .filter(|p| *p > last || (total == 0 && *p > 0))
      .collect();
    for p in gone {
      if let Some(old) = v.pages.remove(&p) {
        for row in old.rows {
          v.index.remove(&row.r);
        }
      }
    }
    if let Some(c) = v.cursor
      && c >= total
    {
      v.cursor = total.checked_sub(1);
    }
    // A range selected over rows that were not there yet.
    if let Some((lo, hi)) = v.pending_range {
      let hi = hi.min(total.saturating_sub(1));
      let mut missing = false;
      for i in lo..=hi {
        match v.row(i) {
          Some(row) => {
            let p = v.picked(&row.fact);
            v.selected.insert(row.r.clone(), p);
          }
          None => missing = true,
        }
      }
      if !missing {
        v.pending_range = None;
        // A single row reached by the keys: shown too.
        if lo == hi && v.selected.len() == 1 {
          show = v.selected.keys().next().cloned();
        }
      }
    }
    // Selected notes that are gone.
    if current && v.asked.is_empty() && v.pending_range.is_none() {
      let loaded_all = v.index.len() >= total;
      if loaded_all {
        let index = &v.index;
        v.selected.retain(|r, _| index.contains_key(r));
      }
    }
    v.refresh_again && v.asked.is_empty()
  };
  if let Some(r) = show {
    m.memory_show(Some(&r));
  }
  if again {
    m.memory_refresh();
  }
}

/// A `memory/*` request answered.
pub(super) fn answered(m: &mut Model, what: MemoryPending, result: Value) {
  match what {
    MemoryPending::Page {
      generation,
      revision,
      page,
    } => page_answered(m, generation, revision, page, result),
    MemoryPending::Layers => {
      if let (Ok(l), Some(v)) = (parse::<MemoryLayers>(result), m.memory_view())
      {
        v.layers = Some(l);
      }
    }
    MemoryPending::Graph => {
      if let (Ok(g), Some(v)) = (parse::<MemoryGraph>(result), m.memory_view())
      {
        if v.graph.as_ref() != Some(&g) {
          v.graph_rev += 1;
        }
        v.graph = Some(g);
      }
    }
    MemoryPending::Get(r) => {
      if let (Ok(d), Some(v)) =
        (parse::<MemoryFactDetails>(result), m.memory_view())
        && v.shown.as_deref() == Some(r.as_str())
      {
        // A link names a note loosely: from now on by its exact name.
        v.shown = Some(fact_ref(&d.fact));
        v.details = Some(d);
      }
    }
    MemoryPending::Changed(text) => {
      m.notice(NoticeKind::Note, text);
      m.memory_refresh();
    }
    MemoryPending::Quiet => m.memory_refresh(),
    MemoryPending::Moved(_) | MemoryPending::Forgot => {
      let (moved, label) = match &what {
        MemoryPending::Moved(l) => (true, l.clone()),
        _ => (false, String::new()),
      };
      let Ok(b) = parse::<MemoryBulkResult>(result) else {
        return;
      };
      for f in &b.failed {
        m.notice(NoticeKind::Warning, format!("{}: {}", f.name, f.error));
      }
      if !b.done.is_empty() {
        let n = b.done.len();
        let what = if n == 1 {
          b.done[0].name.clone()
        } else {
          format!("{n} notes")
        };
        let text = if moved {
          format!("{what} kept in {label} now")
        } else {
          format!("forgot {what}")
        };
        m.notice(NoticeKind::Note, text);
      }
      if let Some(v) = m.memory_view() {
        v.selected.clear();
        v.pending_range = None;
        if moved {
          // The moved notes keep their names in their new layer.
          v.arrived = b.done.iter().map(fact_ref).collect();
          if let Some(s) = &v.shown
            && let Some(f) = b
              .done
              .iter()
              .find(|f| s.rsplit('/').next() == Some(f.name.as_str()))
          {
            v.shown = Some(fact_ref(f));
          }
        } else {
          let gone: HashSet<String> = b.done.iter().map(fact_ref).collect();
          if v.shown.as_ref().is_some_and(|s| gone.contains(s)) {
            v.shown = None;
            v.details = None;
          }
        }
        // The graph follows the facts.
        v.graph = None;
      }
      m.memory_refresh();
    }
  }
}

/// A `memory/*` request failed.
pub(super) fn failed(m: &mut Model, what: MemoryPending, message: String) {
  match what {
    MemoryPending::Page { generation, .. } => {
      // Shown in the view, with a way to try again.
      if let Some(v) = m.memory_view()
        && v.generation == generation
      {
        v.asked.clear();
        if v.total.is_none() {
          v.error = Some(message);
        }
      }
    }
    // Older engines lack it: the view does without.
    MemoryPending::Layers | MemoryPending::Graph => {}
    MemoryPending::Get(r) => {
      if let Some(v) = m.memory_view()
        && v.shown.as_deref() == Some(r.as_str())
      {
        // Gone meanwhile (forgotten by the model, say).
        v.shown = None;
        v.details = None;
      }
    }
    _ => m.notice(NoticeKind::Error, message),
  }
}

impl Model {
  /// Try again after the list failed.
  pub fn memory_retry(&mut self) {
    if let Some(v) = self.memory_view() {
      v.error = None;
    }
    self.memory_new_list();
  }
}

#[cfg(test)]
mod tests {
  use super::super::tests::{methods, ready};
  use super::*;
  use chook_protocol::Request;

  fn fact(name: &str, layer: &str, region: &str) -> Value {
    json!({"name": name, "kind": "feedback", "region": region,
           "region_label": format!("{region} x"), "layer": layer,
           "description": "d", "importance": 2, "source": "main",
           "created": "2026-11-28T09:00:00Z",
           "updated": "2026-11-28T09:00:00Z", "use_count": 0,
           "superseded": false})
  }

  fn id_of(r: &Request) -> u64 {
    match r.id {
      chook_protocol::Id::Number(n) => n as u64,
      _ => 0,
    }
  }

  fn answer(m: &mut Model, id: u64, result: Value) {
    m.line(&json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string());
  }

  fn regions() -> Value {
    json!([
      {"kind": "agent", "label": "agent main", "facts": 0,
       "writable": true, "id": "a"},
      {"kind": "project", "label": "project p", "facts": 0,
       "writable": true, "id": "p"},
      {"kind": "global", "label": "global", "facts": 0,
       "writable": true, "id": "g"},
      {"kind": "agent", "label": "agent docs", "facts": 0,
       "writable": false, "id": "d", "helper": true}])
  }

  /// `n` notes, `note-0000` on, spread over the agent, project and
  /// global layers.
  fn notes(n: usize) -> Vec<Value> {
    let layers = [("a", "agent"), ("p", "project"), ("g", "global")];
    (0..n)
      .map(|i| {
        let (l, r) = layers[i % 3];
        fact(&format!("note-{i:04}"), l, r)
      })
      .collect()
  }

  /// Answers every `memory/list` in `out` from `all` (paged as asked);
  /// returns the other requests.
  fn serve(m: &mut Model, out: Vec<Request>, all: &[Value]) -> Vec<Request> {
    let mut rest = Vec::new();
    for r in out {
      if r.method != "memory/list" {
        rest.push(r);
        continue;
      }
      let offset = r.params["offset"].as_u64().unwrap_or(0) as usize;
      let limit = r.params["limit"].as_u64().unwrap_or(10_000) as usize;
      let page: Vec<Value> =
        all.iter().skip(offset).take(limit).cloned().collect();
      answer(
        m,
        id_of(&r),
        json!({"facts": page, "regions": regions(), "enabled": true,
               "total": all.len(), "offset": offset}),
      );
    }
    rest
  }

  /// The view open on `n` notes, the first page in.
  fn opened(n: usize) -> (Model, Vec<Value>) {
    let mut m = ready(false);
    m.open_memory();
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["memory/layers", "memory/list"]);
    assert_eq!(
      out[1].params,
      json!({"offset": 0, "limit": PAGE, "facets": true}),
      "a page, never everything"
    );
    let all = notes(n);
    serve(&mut m, out, &all);
    (m, all)
  }

  #[test]
  fn the_list_comes_in_pages_as_it_scrolls() {
    let (mut m, all) = opened(1000);
    let v = m.memory().unwrap();
    assert_eq!(v.total, Some(1000));
    assert_eq!(v.loaded(), PAGE);
    assert_eq!(v.row(0).unwrap().r, "@a/note-0000");
    assert!(v.row(PAGE).is_none());
    // Rows 450 to 480 on show: their pages (and the next), once.
    m.memory_need(450, 480);
    m.memory_need(450, 480);
    let out = m.take_outbox();
    let offsets: Vec<u64> = out
      .iter()
      .map(|r| r.params["offset"].as_u64().unwrap())
      .collect();
    assert_eq!(offsets, [200, 400], "{out:?}");
    assert!(out.iter().all(|r| r.params.get("facets").is_none()));
    serve(&mut m, out, &all);
    let v = m.memory().unwrap();
    assert_eq!(v.row(479).unwrap().fact.name, "note-0479");
    assert_eq!(v.row_of("@a/note-0201"), Some(201));
    assert!(v.row(600).is_none());
    assert!(m.take_outbox().is_empty());
  }

  #[test]
  fn filters_orders_and_searches_start_a_new_list() {
    let (mut m, all) = opened(300);
    m.memory_filter(|f| f.layer = Some("p".into()));
    m.memory_filter(|f| f.kind = Some(MemoryKind::Reminder));
    m.memory_sort(MemorySort::Updated);
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["memory/list", "memory/list", "memory/list"]);
    assert_eq!(
      out[2].params,
      json!({"layer": "p", "kinds": ["reminder"], "sort": "updated",
             "desc": true, "offset": 0, "limit": PAGE, "facets": true})
    );
    // The answers of the lists before are dropped.
    answer(
      &mut m,
      id_of(&out[0]),
      json!({"facts": [fact("old", "p", "project")], "regions": regions(),
             "enabled": true, "total": 1, "offset": 0}),
    );
    assert_eq!(m.memory().unwrap().total, None);
    serve(&mut m, vec![out[2].clone()], &all[..3]);
    assert_eq!(m.memory().unwrap().total, Some(3));
    // The same column again turns the order round.
    m.memory_sort(MemorySort::Updated);
    let out = m.take_outbox();
    assert!(out[0].params.get("desc").is_none(), "{}", out[0].params);
    // A search, ranked, with why each was found.
    m.memory_search("tabs");
    let out = m.take_outbox();
    assert_eq!(out[0].params["query"], "tabs");
    answer(
      &mut m,
      id_of(&out[0]),
      json!({"facts": [fact("tabs", "a", "agent")], "regions": regions(),
             "enabled": true, "total": 1, "offset": 0,
             "found": [{"score": 1.0, "via": "text",
                        "reasons": ["matches \"tabs\" in name"],
                        "matched": ["tabs"]}]}),
    );
    let v = m.memory().unwrap();
    assert_eq!(v.order(), MemorySort::Updated, "a chosen column stays");
    let row = v.row(0).unwrap();
    assert_eq!(row.found.as_ref().unwrap().matched, ["tabs"]);
    // The same words again ask nothing.
    m.memory_search("tabs ");
    assert!(m.take_outbox().is_empty());
  }

  #[test]
  fn keys_move_select_and_show() {
    let (mut m, all) = opened(1000);
    m.memory_move_cursor(1, false);
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["memory/get"]);
    assert_eq!(out[0].params["name"], "@a/note-0000");
    m.memory_move_cursor(1, false);
    let v = m.memory().unwrap();
    assert_eq!(v.cursor, Some(1));
    assert_eq!(v.targets(), ["@p/note-0001"]);
    assert_eq!(v.shown.as_deref(), Some("@p/note-0001"));
    m.take_outbox();
    // Shift+Down twice: three selected.
    m.memory_move_cursor(1, true);
    m.memory_move_cursor(1, true);
    assert_eq!(m.memory().unwrap().selected.len(), 3);
    // End: the last row, not loaded yet, selected when it comes.
    m.memory_move_cursor(i64::MAX / 2, false);
    let v = m.memory().unwrap();
    assert_eq!(v.cursor, Some(999));
    assert_eq!(v.scroll_to, Some(999));
    assert!(v.selected.is_empty());
    let out = m.take_outbox();
    serve(&mut m, out, &all);
    let v = m.memory().unwrap();
    assert_eq!(v.targets(), ["@a/note-0999"]);
    assert_eq!(v.shown.as_deref(), Some("@a/note-0999"));
    // Home.
    m.memory_move_cursor(-(i64::MAX / 2), false);
    assert_eq!(m.memory().unwrap().cursor, Some(0));
    // Type-ahead among the loaded rows.
    assert!(m.memory_type_ahead("note-0005"));
    assert_eq!(m.memory().unwrap().cursor, Some(5));
    assert!(!m.memory_type_ahead("zzz"));
  }

  #[test]
  fn clicks_select_one_a_few_or_a_range() {
    let (mut m, _) = opened(50);
    m.memory_click_row(3, false, false);
    m.memory_click_row(5, true, false);
    m.memory_click_row(9, false, true);
    let v = m.memory().unwrap();
    assert_eq!(v.selected.len(), 5, "5 to 9, from the last click");
    m.memory_click_row(7, true, false);
    assert_eq!(m.memory().unwrap().selected.len(), 4);
    m.memory_select_all();
    assert_eq!(m.memory().unwrap().selected.len(), 50);
    m.memory_unselect();
    assert!(m.memory().unwrap().selected.is_empty());
  }

  #[test]
  fn many_notes_are_forgotten_with_one_question_and_one_request() {
    let (mut m, all) = opened(1000);
    m.take_outbox();
    // Everything: the pages not loaded yet are asked for and join.
    m.memory_select_all();
    let out = m.take_outbox();
    assert_eq!(out.len(), 4, "pages 1 to 4");
    serve(&mut m, out, &all);
    assert_eq!(m.memory().unwrap().selected.len(), 1000);
    m.memory_ask_forget(true);
    assert!(m.memory().unwrap().confirm_forget);
    assert!(m.take_outbox().is_empty(), "nothing goes before the yes");
    m.memory_forget();
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["memory/forget_many"]);
    assert_eq!(out[0].params["names"].as_array().unwrap().len(), 1000);
    assert!(!m.memory().unwrap().confirm_forget);
    let done: Vec<Value> = all.clone();
    answer(&mut m, id_of(&out[0]), json!({"done": done, "failed": []}));
    assert_eq!(m.take_notices()[0].1, "forgot 1000 notes");
    let v = m.memory().unwrap();
    assert!(v.selected.is_empty());
    // Everything on show again.
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["memory/layers"]);
    m.memory_need(0, 30);
    let out = m.take_outbox();
    assert_eq!(out[0].params["facets"], true);
    serve(&mut m, out, &[]);
    let v = m.memory().unwrap();
    assert_eq!(v.total, Some(0));
    assert_eq!(v.loaded(), 0);
  }

  #[test]
  fn promoting_and_demoting_go_one_layer_each() {
    let (mut m, _) = opened(6);
    // Rows 0 (agent), 1 (project), 2 (global).
    m.memory_click_row(0, false, false);
    m.memory_click_row(2, false, true);
    m.take_outbox();
    m.memory_step_layer(true);
    let out = m.take_outbox();
    let moves: Vec<&Value> = out.iter().map(|r| &r.params).collect();
    assert_eq!(
      moves,
      [
        &json!({"names": ["@p/note-0001"], "to": "global"}),
        &json!({"names": ["@a/note-0000"], "to": "project"}),
      ]
    );
    assert!(m.take_notices()[0].1.contains("cannot go wider"));
    m.memory_step_layer(false);
    let out = m.take_outbox();
    let moves: Vec<&Value> = out.iter().map(|r| &r.params).collect();
    assert_eq!(
      moves,
      [
        &json!({"names": ["@p/note-0001"], "to": "agent"}),
        &json!({"names": ["@g/note-0002"], "to": "project"}),
      ]
    );
  }

  #[test]
  fn changes_refresh_what_is_on_show_once() {
    let (mut m, all) = opened(500);
    m.memory_click_row(2, false, false);
    m.take_outbox();
    // The model saved a note.
    m.line(
      &json!({"jsonrpc": "2.0", "method": "event", "params":
        {"type": "memory_changed", "change": "saved", "names": ["x"],
         "by": "model"}})
      .to_string(),
    );
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["memory/layers", "memory/get"]);
    // The rows stay on show until their fresh page comes.
    assert!(m.memory().unwrap().row(0).is_some());
    m.memory_need(0, 30);
    let out = m.take_outbox();
    assert_eq!(out.len(), 1);
    // Two more changes while it is on its way: one more refresh.
    m.memory_changed();
    m.memory_changed();
    assert!(m.take_outbox().is_empty());
    serve(&mut m, out, &all);
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["memory/layers", "memory/get"]);
  }

  #[test]
  fn a_link_shows_the_note_it_names() {
    let (mut m, _) = opened(5);
    m.memory_show(Some("project/other"));
    let out = m.take_outbox();
    assert_eq!(out[0].params["name"], "project/other");
    answer(
      &mut m,
      id_of(&out[0]),
      json!({"fact": fact("other", "p", "project"), "body": "b"}),
    );
    assert_eq!(m.memory().unwrap().shown.as_deref(), Some("@p/other"));
  }

  #[test]
  fn notes_are_written_and_changed() {
    let (mut m, _) = opened(3);
    m.take_outbox();
    m.memory_new();
    m.memory_set_kind(MemoryKind::User);
    m.memory_set_importance(3);
    assert!(!m.memory_save("", "short answers", ""));
    assert!(!m.memory_save("short", "  ", ""));
    assert_eq!(m.take_notices().len(), 2);
    assert!(m.memory_save("short", "short answers", "No preamble."));
    let out = m.take_outbox();
    assert_eq!(
      out[0].params,
      json!({"name": "short", "description": "short answers",
             "body": "No preamble.", "kind": "user", "importance": 3})
    );
    assert!(m.memory_form().is_none());
    assert!(m.memory_edit().is_none(), "changing one needs its details");
    m.memory_click_row(0, false, false);
    let out = m.take_outbox();
    answer(
      &mut m,
      id_of(&out[0]),
      json!({"fact": fact("note-0000", "a", "agent"), "body": "Use tabs."}),
    );
    let (desc, body) = m.memory_edit().unwrap();
    assert_eq!((desc.as_str(), body.as_str()), ("d", "Use tabs."));
    m.memory_set_importance(0);
    assert!(m.memory_save("", "tabs, always", "Use tabs."));
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["memory/update"]);
    assert_eq!(out[0].params["name"], "@a/note-0000");
    assert_eq!(out[0].params["importance"], 0);
  }

  #[test]
  fn a_memory_that_cannot_be_listed_says_why() {
    let mut m = ready(false);
    m.open_memory();
    let out = m.take_outbox();
    m.line(
      &json!({"jsonrpc": "2.0", "id": id_of(&out[1]), "error":
      {"code": -32000, "message": "no memory in a plain chat"}})
      .to_string(),
    );
    let v = m.memory().unwrap();
    assert_eq!(v.error.as_deref(), Some("no memory in a plain chat"));
    m.memory_retry();
    assert_eq!(methods(&m.take_outbox()), ["memory/list"]);
    // Switched off.
    let mut m = ready(false);
    m.open_memory();
    let out = m.take_outbox();
    answer(
      &mut m,
      id_of(&out[1]),
      json!({"facts": [], "regions": [], "enabled": false,
             "off": "--no-memory"}),
    );
    assert_eq!(m.memory().unwrap().off.as_deref(), Some("--no-memory"));
  }

  #[test]
  fn the_graph_is_asked_for_when_shown_and_reminders_are_done() {
    let (mut m, _) = opened(3);
    m.take_outbox();
    m.memory_mode(MemoryMode::Graph);
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["memory/graph"]);
    answer(
      &mut m,
      id_of(&out[0]),
      json!({"nodes": [{"key": "@a/tabs", "label": "tabs"}], "edges": []}),
    );
    assert_eq!(m.memory().unwrap().graph_rev, 1);
    m.memory_mode(MemoryMode::List);
    m.memory_mode(MemoryMode::Graph);
    assert!(m.take_outbox().is_empty(), "the graph is kept");
    m.memory_done("@p/todo", true);
    let out = m.take_outbox();
    assert_eq!(out[0].params, json!({"name": "@p/todo", "done": true}));
  }
}
