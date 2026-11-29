//! The memory view's state: the facts by layer (`memory/list`), the
//! layers' numbers (`memory/layers`), the link graph (`memory/graph`), a
//! live search (`memory/recall`), the note on show (`memory/get`), the
//! notes ticked for a bulk action, and a note being written or changed.
//! Moving notes to another layer (dragged, or several at once) goes
//! through `memory/move`, forgetting several through
//! `memory/forget_many`.
//!
//! Notes are named by [`fact_ref`], `@<layer>/<name>`, which is exact
//! even when several layers of a kind are visible (projects, helpers).

use std::collections::BTreeSet;

use chook_protocol::{
  MemoryBulkResult, MemoryFact, MemoryFactDetails, MemoryGraph, MemoryKind,
  MemoryLayers, MemoryList, MemoryRecallResult, MemoryRecalled, NoticeKind,
  method,
};
use serde_json::{Value, json};

use super::{Dialog, Model, Pending, parse};

/// The layers side by side, or the link graph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MemoryMode {
  #[default]
  Layers,
  Graph,
}

/// The memory view.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MemoryView {
  /// `None` while `memory/list` is on its way.
  pub list: Option<MemoryList>,
  /// The layers' numbers, once `memory/layers` answered.
  pub layers: Option<MemoryLayers>,
  /// The link graph, asked for when first shown.
  pub graph: Option<MemoryGraph>,
  pub mode: MemoryMode,
  /// The words searched for; empty: no search.
  pub query: String,
  /// What recall found for `query`, best first.
  pub results: Option<Vec<MemoryRecalled>>,
  /// The note on show ([`fact_ref`]).
  pub selected: Option<String>,
  /// The note on show in full, once `memory/get` answered.
  pub details: Option<MemoryFactDetails>,
  /// Notes ticked for a bulk action.
  pub checked: BTreeSet<String>,
  /// Where a shift-click range starts.
  pub anchor: Option<String>,
  /// A note being written or changed.
  pub edit: Option<MemoryEdit>,
  /// Forgetting the ticked notes (or the one on show) waits for a yes.
  pub confirm_forget: bool,
  /// The layer shown first when not every column fits.
  pub focus: Option<String>,
  /// Notes that just moved, to slide into their new column.
  pub arrived: Vec<String>,
  /// Bumped whenever the graph changes, for its layout.
  pub graph_rev: u64,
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
  List,
  Layers,
  Graph,
  Get(String),
  Search(String),
  /// A change of one note: the notice to give, then everything again.
  Changed(String),
  /// `memory/move` to a layer label, or `memory/forget_many`.
  Moved(String),
  Forgot,
}

/// `@<layer>/<name>`, or `region/name` from an engine without layer ids.
pub fn fact_ref(f: &MemoryFact) -> String {
  if !f.layer.is_empty() {
    return format!("@{}/{}", f.layer, f.name);
  }
  let region = serde_json::to_value(f.region)
    .ok()
    .and_then(|v| v.as_str().map(str::to_string))
    .unwrap_or_default();
  format!("{region}/{}", f.name)
}

/// A reminder that is not done yet.
pub fn open_reminder(f: &MemoryFact) -> bool {
  f.reminder.as_ref().is_some_and(|r| r.done.is_none())
}

impl MemoryView {
  /// The fact `r` ([`fact_ref`]), if listed.
  pub fn fact(&self, r: &str) -> Option<&MemoryFact> {
    self
      .list
      .as_ref()
      .and_then(|l| l.facts.iter().find(|f| fact_ref(f) == r))
  }

  /// The note on show.
  pub fn shown(&self) -> Option<&MemoryFact> {
    self.selected.as_deref().and_then(|r| self.fact(r))
  }

  /// The facts on show in order: every listed fact, or the search's hits
  /// best first.
  pub fn visible(&self) -> Vec<&MemoryFact> {
    let Some(list) = &self.list else {
      return Vec::new();
    };
    match &self.results {
      Some(hits) => hits
        .iter()
        .filter_map(|h| {
          let r = fact_ref(&h.fact);
          list.facts.iter().find(|f| fact_ref(f) == r)
        })
        .collect(),
      None => list.facts.iter().collect(),
    }
  }

  /// The search's hit for `r`, when searching.
  pub fn hit(&self, r: &str) -> Option<&MemoryRecalled> {
    self
      .results
      .as_ref()?
      .iter()
      .find(|h| fact_ref(&h.fact) == r)
  }

  /// The notes a bulk action works on: the ticked ones.
  pub fn targets(&self) -> Vec<String> {
    self.checked.iter().cloned().collect()
  }

  /// The label of layer `id`.
  pub fn layer_label(&self, id: &str) -> String {
    self
      .list
      .as_ref()
      .and_then(|l| l.regions.iter().find(|r| r.id == id))
      .map(|r| r.label.clone())
      .unwrap_or_else(|| "that layer".into())
  }

  /// Whether notes may be moved into layer `id`.
  pub fn droppable(&self, id: &str) -> bool {
    self
      .list
      .as_ref()
      .and_then(|l| l.regions.iter().find(|r| r.id == id))
      .is_some_and(|r| r.writable && !r.helper)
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

  /// Opens the memory view (or refreshes it): the facts, the layers'
  /// numbers, and the graph when it is on show.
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
  }

  /// Asks for everything the view shows again.
  fn memory_refresh(&mut self) {
    let Some(v) = self.memory() else {
      return;
    };
    let graph = v.mode == MemoryMode::Graph;
    let query = v.query.clone();
    let shown = v.selected.clone();
    self.memory_request(method::MEMORY_LIST, json!({}), MemoryPending::List);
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
    if !query.trim().is_empty() {
      self.memory_search(&query);
    }
    if let Some(r) = shown {
      self.memory_get(&r);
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

  /// The layers side by side, or the graph (asked for the first time).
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

  /// Searches as the user types; an empty query shows everything again.
  pub fn memory_search(&mut self, query: &str) {
    let Some(v) = self.memory_view() else {
      return;
    };
    v.query = query.to_string();
    if query.trim().is_empty() {
      v.results = None;
      return;
    }
    self.memory_request(
      method::MEMORY_RECALL,
      json!({"query": query, "limit": 50}),
      MemoryPending::Search(query.to_string()),
    );
  }

  /// Shows note `r` in full (`None` closes it).
  pub fn memory_select(&mut self, r: Option<&str>) {
    let Some(v) = self.memory_view() else {
      return;
    };
    if v.selected.as_deref() == r {
      return;
    }
    v.selected = r.map(str::to_string);
    v.details = None;
    v.edit = None;
    v.confirm_forget = false;
    if let Some(r) = r {
      v.anchor = Some(r.to_string());
      let r = r.to_string();
      self.memory_get(&r);
    }
  }

  /// Moves the note on show by `delta` in the order on show.
  pub fn memory_step(&mut self, delta: i32) {
    let Some(v) = self.memory() else {
      return;
    };
    let order: Vec<String> = v.visible().iter().map(|f| fact_ref(f)).collect();
    if order.is_empty() {
      return;
    }
    let at = v
      .selected
      .as_ref()
      .and_then(|s| order.iter().position(|r| r == s));
    let next = match at {
      Some(i) => (i as i64 + delta as i64).rem_euclid(order.len() as i64),
      None if delta < 0 => order.len() as i64 - 1,
      None => 0,
    };
    let r = order[next as usize].clone();
    self.memory_select(Some(&r));
  }

  /// Ticks or unticks note `r`.
  pub fn memory_toggle(&mut self, r: &str) {
    if let Some(v) = self.memory_view() {
      if !v.checked.remove(r) {
        v.checked.insert(r.to_string());
      }
      v.anchor = Some(r.to_string());
      v.confirm_forget = false;
    }
  }

  /// Ticks every note between the last one clicked and `r`, in `order`.
  pub fn memory_tick_range(&mut self, r: &str, order: &[String]) {
    let Some(v) = self.memory_view() else {
      return;
    };
    let to = order.iter().position(|x| x == r);
    let from = v
      .anchor
      .as_ref()
      .and_then(|a| order.iter().position(|x| x == a));
    match (from, to) {
      (Some(a), Some(b)) => {
        let (lo, hi) = (a.min(b), a.max(b));
        v.checked.extend(order[lo..=hi].iter().cloned());
      }
      _ => {
        v.checked.insert(r.to_string());
      }
    }
    v.anchor = Some(r.to_string());
    v.confirm_forget = false;
  }

  /// Unticks everything.
  pub fn memory_untick(&mut self) {
    if let Some(v) = self.memory_view() {
      v.checked.clear();
      v.confirm_forget = false;
    }
  }

  /// The column shown first when not all of them fit.
  pub fn memory_focus(&mut self, layer: &str) {
    if let Some(v) = self.memory_view() {
      v.focus = Some(layer.to_string());
    }
  }

  /// Moves notes to layer `layer` (dragged there, or the bulk bar).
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

  /// Asks before forgetting the ticked notes or the note on show.
  pub fn memory_ask_forget(&mut self, ask: bool) {
    if let Some(v) = self.memory_view() {
      v.confirm_forget = ask;
    }
  }

  /// Forgets the ticked notes, or the note on show when none is ticked.
  pub fn memory_forget(&mut self) {
    let Some(v) = self.memory_view() else {
      return;
    };
    v.confirm_forget = false;
    let names = if v.checked.is_empty() {
      v.selected.iter().cloned().collect()
    } else {
      v.targets()
    };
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
    let name = self
      .memory()
      .and_then(|v| v.fact(r))
      .map(|f| f.name.clone())
      .unwrap_or_default();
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

/// A `memory/*` request answered.
pub(super) fn answered(m: &mut Model, what: MemoryPending, result: Value) {
  match what {
    MemoryPending::List => {
      let Ok(mut list) = parse::<MemoryList>(result) else {
        return;
      };
      // Open reminders first within a layer, the rest in the engine's
      // order.
      list.facts.sort_by_key(|f| !open_reminder(f));
      let Some(v) = m.memory_view() else {
        return;
      };
      let known: BTreeSet<String> = list.facts.iter().map(fact_ref).collect();
      v.checked.retain(|r| known.contains(r));
      if v.selected.as_ref().is_some_and(|s| !known.contains(s)) {
        v.selected = None;
        v.details = None;
      }
      v.list = Some(list);
    }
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
        && v.selected.as_deref() == Some(r.as_str())
      {
        v.details = Some(d);
      }
    }
    MemoryPending::Search(q) => {
      if let (Ok(r), Some(v)) =
        (parse::<MemoryRecallResult>(result), m.memory_view())
        && v.query == q
      {
        v.results = Some(r.results);
      }
    }
    MemoryPending::Changed(text) => {
      m.notice(NoticeKind::Note, text);
      m.memory_refresh();
    }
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
        v.checked.clear();
        if moved {
          // The moved notes keep their names in their new layer.
          v.arrived = b.done.iter().map(fact_ref).collect();
          if let Some(s) = &v.selected
            && let Some(f) = b
              .done
              .iter()
              .find(|f| s.rsplit('/').next() == Some(f.name.as_str()))
          {
            v.selected = Some(fact_ref(f));
          }
        }
      }
      // The graph follows the facts.
      if let Some(v) = m.memory_view() {
        v.graph = None;
      }
      m.memory_refresh();
    }
  }
}

/// A `memory/*` request failed.
pub(super) fn failed(m: &mut Model, what: MemoryPending, message: String) {
  match what {
    MemoryPending::List => {
      // Shown in the view: no memory in a plain chat, say.
      if let Some(v) = m.memory_view() {
        v.list = Some(MemoryList {
          off: Some(message),
          ..MemoryList::default()
        });
      }
    }
    // Older engines lack them: the view does without.
    MemoryPending::Layers | MemoryPending::Graph => {}
    MemoryPending::Search(_) | MemoryPending::Get(_) => {}
    _ => m.notice(NoticeKind::Error, message),
  }
}

#[cfg(test)]
mod tests {
  use super::super::tests::{methods, ready};
  use super::*;

  fn fact(name: &str, layer: &str, region: &str) -> Value {
    json!({"name": name, "kind": "feedback", "region": region,
           "region_label": format!("{region} x"), "layer": layer,
           "description": "d", "importance": 2, "source": "main",
           "created": "2026-11-28T09:00:00Z",
           "updated": "2026-11-28T09:00:00Z", "use_count": 0,
           "superseded": false})
  }

  trait IdNumber {
    fn id_number(&self) -> u64;
  }

  impl IdNumber for chook_protocol::Request {
    fn id_number(&self) -> u64 {
      match self.id {
        chook_protocol::Id::Number(n) => n as u64,
        _ => 0,
      }
    }
  }

  fn answer(m: &mut Model, id: u64, result: Value) {
    m.line(&json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string());
  }

  /// A view with a fact in the agent layer `a` and two in project `p`.
  fn opened() -> Model {
    let mut m = ready(false);
    m.open_memory();
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["memory/list", "memory/layers"]);
    let mut reminder = fact("todo", "p", "project");
    reminder["kind"] = json!("reminder");
    reminder["reminder"] = json!({"trigger": "session",
                                  "when": "next session"});
    answer(
      &mut m,
      out[0].id_number(),
      json!({
        "facts": [fact("tabs", "a", "agent"), fact("short", "p", "project"),
                  reminder],
        "regions": [
          {"kind": "agent", "label": "agent main", "facts": 1,
           "writable": true, "id": "a"},
          {"kind": "project", "label": "project p", "facts": 2,
           "writable": true, "id": "p"},
          {"kind": "agent", "label": "agent docs", "facts": 0,
           "writable": false, "id": "d", "helper": true}],
        "enabled": true}),
    );
    m
  }

  #[test]
  fn the_view_lists_by_layer_shows_a_note_and_searches() {
    let mut m = opened();
    let v = m.memory().unwrap();
    // Open reminders first.
    let names: Vec<&str> =
      v.visible().iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["todo", "tabs", "short"]);
    assert!(v.droppable("p"));
    assert!(!v.droppable("d"), "a helper's layer takes no notes");
    m.memory_select(Some("@a/tabs"));
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["memory/get"]);
    assert_eq!(out[0].params["name"], "@a/tabs");
    answer(
      &mut m,
      out[0].id_number(),
      json!({"fact": fact("tabs", "a", "agent"), "body": "Use **tabs**."}),
    );
    assert_eq!(
      m.memory().unwrap().details.as_ref().unwrap().body,
      "Use **tabs**."
    );
    m.memory_step(1);
    assert_eq!(m.memory().unwrap().selected.as_deref(), Some("@p/short"));
    m.take_outbox();
    // A live search: only the latest answer counts.
    m.memory_search("ta");
    m.memory_search("tabs");
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["memory/recall", "memory/recall"]);
    assert_eq!(out[1].params, json!({"query": "tabs", "limit": 50}));
    let hit = |name: &str, layer: &str, region: &str| {
      json!({"fact": fact(name, layer, region), "score": 1.0, "via": "text",
             "reasons": ["matches \"tabs\" in name"], "matched": ["tabs"]})
    };
    answer(
      &mut m,
      out[0].id_number(),
      json!({"results": [hit("short", "p", "project")]}),
    );
    assert!(m.memory().unwrap().results.is_none(), "a stale answer");
    answer(
      &mut m,
      out[1].id_number(),
      json!({"results": [hit("tabs", "a", "agent")]}),
    );
    let v = m.memory().unwrap();
    let names: Vec<&str> =
      v.visible().iter().map(|f| f.name.as_str()).collect();
    assert_eq!(names, ["tabs"]);
    assert_eq!(v.hit("@a/tabs").unwrap().matched, ["tabs"]);
    m.memory_search("");
    assert_eq!(m.memory().unwrap().visible().len(), 3);
  }

  #[test]
  fn notes_move_by_drag_and_in_bulk_and_are_forgotten() {
    let mut m = opened();
    m.take_outbox();
    m.memory_move(vec!["@a/tabs".into()], "p");
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["memory/move"]);
    assert_eq!(out[0].params, json!({"names": ["@a/tabs"], "layer": "p"}));
    answer(
      &mut m,
      out[0].id_number(),
      json!({"done": [fact("tabs", "p", "project")], "failed": []}),
    );
    let notices = m.take_notices();
    assert_eq!(notices[0].1, "tabs kept in project p now");
    assert_eq!(m.memory().unwrap().arrived, ["@p/tabs"]);
    // Everything again.
    assert_eq!(methods(&m.take_outbox()), ["memory/list", "memory/layers"]);
    // Shift-click ticks a range in the order on show.
    let order: Vec<String> = ["@p/todo", "@a/tabs", "@p/short"]
      .map(String::from)
      .to_vec();
    m.memory_toggle("@p/todo");
    m.memory_tick_range("@p/short", &order);
    assert_eq!(m.memory().unwrap().checked.len(), 3);
    m.memory_toggle("@a/tabs");
    assert_eq!(m.memory().unwrap().targets(), ["@p/short", "@p/todo"]);
    m.memory_ask_forget(true);
    assert!(m.memory().unwrap().confirm_forget);
    m.memory_forget();
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["memory/forget_many"]);
    assert_eq!(out[0].params, json!({"names": ["@p/short", "@p/todo"]}));
    answer(
      &mut m,
      out[0].id_number(),
      json!({"done": [fact("short", "p", "project")],
             "failed": [{"name": "@p/todo", "error": "nope"}]}),
    );
    let notices = m.take_notices();
    assert_eq!(notices[0].1, "@p/todo: nope");
    assert_eq!(notices[1].1, "forgot short");
    assert!(m.memory().unwrap().checked.is_empty());
  }

  #[test]
  fn the_graph_is_asked_for_when_shown_and_reminders_are_done() {
    let mut m = opened();
    m.take_outbox();
    m.memory_mode(MemoryMode::Graph);
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["memory/graph"]);
    answer(
      &mut m,
      out[0].id_number(),
      json!({"nodes": [{"key": "@a/tabs", "label": "tabs"}], "edges": []}),
    );
    assert_eq!(m.memory().unwrap().graph_rev, 1);
    m.memory_mode(MemoryMode::Layers);
    m.memory_mode(MemoryMode::Graph);
    assert!(m.take_outbox().is_empty(), "the graph is kept");
    m.memory_done("@p/todo", true);
    let out = m.take_outbox();
    assert_eq!(out[0].params, json!({"name": "@p/todo", "done": true}));
  }

  #[test]
  fn notes_are_written_and_changed() {
    let mut m = opened();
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
    // Changing one needs its details.
    assert!(m.memory_edit().is_none());
    m.memory_select(Some("@a/tabs"));
    let out = m.take_outbox();
    answer(
      &mut m,
      out[0].id_number(),
      json!({"fact": fact("tabs", "a", "agent"), "body": "Use tabs."}),
    );
    let (desc, body) = m.memory_edit().unwrap();
    assert_eq!((desc.as_str(), body.as_str()), ("d", "Use tabs."));
    m.memory_set_importance(0);
    assert!(m.memory_save("", "tabs, always", "Use tabs."));
    let out = m.take_outbox();
    assert_eq!(methods(&out), ["memory/update"]);
    assert_eq!(out[0].params["name"], "@a/tabs");
    assert_eq!(out[0].params["importance"], 0);
  }

  #[test]
  fn a_memory_that_cannot_be_listed_says_why() {
    let mut m = ready(false);
    m.open_memory();
    let out = m.take_outbox();
    m.line(
      &json!({"jsonrpc": "2.0", "id": out[0].id_number(), "error":
      {"code": -32000, "message": "no memory in a plain chat"}})
      .to_string(),
    );
    let list = m.memory().unwrap().list.as_ref().unwrap();
    assert!(!list.enabled);
    assert_eq!(list.off.as_deref(), Some("no memory in a plain chat"));
  }
}
