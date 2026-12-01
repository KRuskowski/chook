//! The memory view's keys, clicks, drags and its list's scrolling.
//!
//! The list is a mail client's: a click selects and shows a note, Ctrl
//! adds one to the selection, Shift selects a range; ↑ ↓, PgUp PgDn,
//! Home End move (with Shift the selection grows), Ctrl+A selects every
//! note, Space adds or removes the one under the cursor, typing a name
//! jumps to it, Del forgets the selection (after one question). The
//! search box searches once typing pauses ([`SEARCH_PAUSE`]); Enter at
//! once. Esc steps back: out of a form or a question, the selection,
//! the note on show, the search, the filters, then the view itself.
//!
//! A row pressed and moved a few pixels becomes a drag: its ghost
//! follows the pointer (with every selected row, when it is selected),
//! a layer on the left lights up when it takes notes, and letting go
//! there moves them (`memory/move`).
//!
//! Before each rebuild the list's scroll state is taken from the last
//! tree ([`App::memory_track`]): the view builds only the rows on show,
//! and the model asks for the pages they are on.

use super::*;
use crate::memgraph;
use crate::model::{MemoryMode, MemoryRow, fact_ref};
use crate::view::memory::{MEM_LIST_ID, MEM_SEARCH_ID};
use chook_protocol::{MemoryKind, MemoryReminderFilter};
use serde_json::json;

/// Rows (or a note) being dragged.
#[derive(Debug, Clone, PartialEq)]
pub struct MemDrag {
  /// The notes going: the dragged one, or every selected one.
  pub refs: Vec<String>,
  /// The layer the dragged row is in.
  pub from: String,
  /// The pointer.
  pub pos: Vec2,
  /// The layer under the pointer.
  pub over: Option<String>,
}

/// How far a pressed row moves before it is dragged.
const DRAG_START: f32 = 6.0;
/// Steps of the graph's layout per frame while it settles.
const GRAPH_STEPS: usize = 6;
/// Seconds of no typing before the search box searches.
pub const SEARCH_PAUSE: f64 = 0.18;
/// Seconds after which typed letters start a new type-ahead.
const TYPE_AHEAD: f64 = 1.0;

impl App {
  /// The rows (or note) being dragged, if any.
  pub fn mem_drag(&self) -> Option<&MemDrag> {
    self.mem_drag.as_ref()
  }

  /// The graph's layout, once there is a graph.
  pub fn mem_layout(&self) -> Option<&memgraph::Layout> {
    self.mem_layout.as_ref()
  }

  /// Whether note `r` just moved (its row flashes).
  pub fn mem_arriving(&self, r: &str) -> bool {
    self.mem_arriving.contains(r)
  }

  /// The list's scroll position and heights, from the last frame.
  pub fn mem_list_state(&self) -> VirtualListState {
    self.mem_list.clone()
  }

  /// Whether typed words wait for the pause before they are searched.
  pub fn mem_search_pending(&self) -> bool {
    self.mem_search_due.is_some()
  }

  /// Seconds until the typed words are searched.
  pub(super) fn memory_next_search(&self) -> Option<f32> {
    let now = self.anim.borrow().now();
    self.mem_search_due.map(|t| (t - now).max(0.0) as f32)
  }

  /// Opens the memory view, or closes it when it is open.
  pub(super) fn toggle_memory(&mut self) {
    if self.model.memory().is_some() {
      self.close_memory();
      return;
    }
    self.model.open_memory();
    if self.model.memory().is_some() {
      self.anim.get_mut().remove("mem-graph-in");
      self.mem_list = VirtualListState::default();
      self.interaction.focused_id = Some(MEM_SEARCH_ID.into());
    }
  }

  pub(super) fn close_memory(&mut self) {
    if self.model.memory().is_some() {
      self.model.close_dialog();
    }
    self.mem_drag = None;
    self.mem_press = None;
    self.mem_search_due = None;
    self.interaction.focused_id = Some(COMPOSER_ID.into());
  }

  /// Before a rebuild: the list's scroll state out of the last tree
  /// (scrolled to the top for a new list, to the cursor after a key),
  /// the pages of the rows on show asked for, what moved flashes, the
  /// graph's layout follows the graph.
  pub(super) fn memory_track(&mut self) {
    if self.model.memory().is_none() {
      self.mem_layout = None;
      self.mem_list = VirtualListState::default();
      return;
    }
    // A copy: the tree keeps its own until the next one replaces it
    // (a snapshot settles and rebuilds twice).
    if let Some(Widget::VirtualList { state, .. }) =
      find_list_mut(&mut self.ui, MEM_LIST_ID)
    {
      self.mem_list = state.clone();
    }
    self.memory_scroll();
    self.memory_arrivals();
    self.memory_graph_layout();
  }

  /// Keeps the list where the model wants it, and asks for the rows on
  /// show.
  fn memory_scroll(&mut self) {
    let Some(Dialog::Memory(v)) = &mut self.model.dialog else {
      return;
    };
    let h = crate::view::memory::row_height(v);
    let s = &mut self.mem_list;
    if std::mem::take(&mut v.scroll_top) {
      s.scroll_y = 0.0;
      s.target_y = 0.0;
    }
    if let Some(i) = v.scroll_to.take() {
      let top = i as f32 * h;
      let view = s.viewport_height().max(h);
      if top < s.target_y {
        s.target_y = top;
      } else if top + h > s.target_y + view {
        s.target_y = top + h - view;
      }
      // Keys move the view at once; the wheel eases.
      s.scroll_y = s.target_y;
    }
    let total = v.total.unwrap_or(0);
    if total == 0 {
      return;
    }
    let first = (s.scroll_y / h).floor().max(0.0) as usize;
    let rows = (s.viewport_height().max(600.0) / h).ceil() as usize;
    let last = (first + rows).min(total - 1);
    self.model.memory_need(first.min(total - 1), last);
  }

  fn memory_arrivals(&mut self) {
    let Some(Dialog::Memory(v)) = &mut self.model.dialog else {
      return;
    };
    if v.arrived.is_empty() {
      return;
    }
    let arrived = std::mem::take(&mut v.arrived);
    for r in &arrived {
      self.anim.get_mut().remove(&format!("arrive:{r}"));
    }
    self.mem_arriving = arrived.into_iter().collect();
  }

  fn memory_graph_layout(&mut self) {
    let Some(v) = self.model.memory() else {
      return;
    };
    let rev = v.graph_rev;
    let groups = v.graph.as_ref().map(|g| {
      let mut ids: Vec<String> = Vec::new();
      let groups: Vec<usize> = g
        .nodes
        .iter()
        .map(|n| {
          let key = n
            .fact
            .as_ref()
            .map_or("about".to_string(), |f| f.layer.clone());
          match ids.iter().position(|i| *i == key) {
            Some(i) => i,
            None => {
              ids.push(key);
              ids.len() - 1
            }
          }
        })
        .collect();
      let edges: Vec<(usize, usize)> = g
        .edges
        .iter()
        .map(|e| (e.from as usize, e.to as usize))
        .collect();
      (groups, edges)
    });
    match (groups, &self.mem_layout) {
      (Some((groups, edges)), l) if l.as_ref().is_none_or(|l| l.rev != rev) => {
        let mut layout = memgraph::Layout::new(&groups, &edges, rev);
        if self.reduced_motion() {
          layout.settle();
        }
        self.mem_layout = Some(layout);
      }
      (None, _) => self.mem_layout = None,
      _ => {}
    }
  }

  /// One frame: the typed words searched once typing paused, the graph
  /// settling. True while something moves.
  pub(super) fn memory_frame(&mut self) -> bool {
    if let Some(due) = self.mem_search_due
      && self.anim.get_mut().now() >= due
    {
      self.mem_search_due = None;
      let text = self.mem_search.clone();
      self.model.memory_search(&text);
    }
    let shown = self
      .model
      .memory()
      .is_some_and(|v| v.mode == MemoryMode::Graph);
    match &mut self.mem_layout {
      Some(l) if shown => {
        if self.anim.get_mut().reduced_motion() {
          l.settle();
          false
        } else {
          l.advance(GRAPH_STEPS)
        }
      }
      _ => false,
    }
  }

  /// Settles the graph at once (snapshots).
  pub(super) fn memory_settle(&mut self) {
    self.memory_track();
    if let Some(l) = &mut self.mem_layout {
      l.settle();
    }
  }

  /// Rows that fit the list on show (PgUp, PgDn).
  fn memory_page_rows(&self) -> i64 {
    let h = self
      .model
      .memory()
      .map_or(crate::view::memory::ROW_H, crate::view::memory::row_height);
    let view = self.mem_list.viewport_height();
    let view = if view > 0.0 { view } else { 400.0 };
    ((view / h).floor() as i64 - 1).max(1)
  }

  /// Keys while the memory view is open.
  pub(super) fn memory_key(
    &mut self,
    ev: &InputEvent,
    clip: &mut dyn Clipboard,
  ) {
    let plain = plain_key(ev);
    let editing = self.model.memory_form().is_some();
    if plain == Some(Key::Escape) {
      self.memory_escape();
      return;
    }
    if editing {
      self.memory_form_key(ev, clip);
      return;
    }
    let InputEvent::Key { key, mods, .. } = ev else {
      if !self.focus_is(MEM_SEARCH_ID) && typing(ev) {
        self.memory_typed(ev);
      } else {
        handle_input_event(&mut self.ui, &mut self.interaction, ev, clip);
        self.text_events();
      }
      return;
    };
    let (shift, command) = (mods.shift, mods.command());
    if command
      && let Key::Character(c) = key
      && c.eq_ignore_ascii_case("f")
    {
      self.interaction.focused_id = Some(MEM_SEARCH_ID.into());
      return;
    }
    if self.focus_is(MEM_SEARCH_ID) {
      match key {
        Key::Down | Key::PageDown if !command => {
          self.interaction.focused_id = None;
          self.model.memory_move_cursor(1, false);
        }
        _ => {
          handle_input_event(&mut self.ui, &mut self.interaction, ev, clip);
          self.text_events();
        }
      }
      return;
    }
    let page = self.memory_page_rows();
    let far = i64::MAX / 4;
    match key {
      Key::Up => self.model.memory_move_cursor(-1, shift),
      Key::Down => self.model.memory_move_cursor(1, shift),
      Key::PageUp => self.model.memory_move_cursor(-page, shift),
      Key::PageDown => self.model.memory_move_cursor(page, shift),
      Key::Home => self.model.memory_move_cursor(-far, shift),
      Key::End => self.model.memory_move_cursor(far, shift),
      Key::Character(c) if command && c.eq_ignore_ascii_case("a") => {
        self.model.memory_select_all();
      }
      Key::Space if !command => self.model.memory_toggle_cursor(),
      Key::Delete => self.model.memory_ask_forget(true),
      Key::Enter => {
        if self.model.memory().is_some_and(|v| v.confirm_forget) {
          self.model.memory_forget();
        }
      }
      Key::Character(c) if c == "/" && !command => {
        self.interaction.focused_id = Some(MEM_SEARCH_ID.into());
      }
      _ => {
        if typing(ev) {
          self.memory_typed(ev);
        }
      }
    }
  }

  /// Letters typed on the list: jumps to the note whose name starts
  /// with them.
  fn memory_typed(&mut self, ev: &InputEvent) {
    let text = match ev {
      InputEvent::Text(t) => t.clone(),
      InputEvent::Key { text: Some(t), .. } => t.clone(),
      _ => return,
    };
    let now = self.anim.get_mut().now();
    if now - self.mem_typed.1 > TYPE_AHEAD {
      self.mem_typed.0.clear();
    }
    self.mem_typed.0.push_str(&text);
    self.mem_typed.1 = now;
    let prefix = self.mem_typed.0.clone();
    self.model.memory_type_ahead(&prefix);
  }

  /// Esc: one step back.
  fn memory_escape(&mut self) {
    let Some(v) = self.model.memory() else {
      return;
    };
    let in_search = self.focus_is(MEM_SEARCH_ID)
      && (!self.mem_search.is_empty() || !v.query.is_empty());
    if self.mem_drag.take().is_some() {
      self.mem_press = None;
    } else if in_search {
      // In the search box Esc clears it first.
      self.mem_search.clear();
      self.mem_search_due = None;
      self.model.memory_search("");
    } else if v.edit.is_some() {
      self.model.memory_cancel_edit();
    } else if v.confirm_forget {
      self.model.memory_ask_forget(false);
    } else if v.selected.len() > 1 {
      self.model.memory_unselect();
    } else if v.shown.is_some() {
      self.model.memory_show(None);
      self.model.memory_unselect();
    } else if !self.mem_search.is_empty() || !v.query.is_empty() {
      self.mem_search.clear();
      self.mem_search_due = None;
      self.model.memory_search("");
    } else if v.filter != Default::default() {
      self.model.memory_filter(|f| *f = Default::default());
    } else {
      self.close_memory();
    }
  }

  /// Keys of the note form: Tab moves between the fields, Ctrl+Enter
  /// saves (from the body), the rest goes to the focused field.
  fn memory_form_key(&mut self, ev: &InputEvent, clip: &mut dyn Clipboard) {
    let fields: &[&str] =
      if self.model.memory_form().is_some_and(|e| e.name.is_none()) {
        &[MEM_NAME_ID, MEM_DESC_ID, MEM_BODY_ID]
      } else {
        &[MEM_DESC_ID, MEM_BODY_ID]
      };
    let at = fields
      .iter()
      .position(|f| self.interaction.focused_id.as_deref() == Some(*f));
    if let InputEvent::Key {
      key: Key::Tab,
      mods,
      ..
    } = ev
    {
      let n = fields.len();
      let i = at.unwrap_or(0);
      let next = if mods.shift {
        (i + n - 1) % n
      } else {
        (i + 1) % n
      };
      self.interaction.focused_id = Some(fields[next].into());
      return;
    }
    if at.is_none() {
      self.interaction.focused_id = Some(fields[0].into());
    }
    handle_input_event(&mut self.ui, &mut self.interaction, ev, clip);
    self.text_events();
  }

  fn save_note(&mut self) {
    let (name, desc, body) = (
      self.mem_name.clone(),
      self.mem_desc.clone(),
      self.mem_body.clone(),
    );
    if self.model.memory_save(&name, &desc, &body) {
      self.mem_name.clear();
      self.mem_desc.clear();
      self.mem_body.clear();
    }
  }

  /// The text fields of the view changed or were submitted.
  pub(super) fn memory_text(&mut self, id: &str, text: String, submit: bool) {
    match id {
      MEM_SEARCH_ID => {
        let changed = text != self.mem_search;
        self.mem_search = text;
        if submit {
          // Enter: at once, and the best hit on show.
          self.mem_search_due = None;
          let q = self.mem_search.clone();
          self.model.memory_search(&q);
          self.interaction.focused_id = None;
          self.model.memory_move_cursor(1, false);
        } else if changed {
          let now = self.anim.get_mut().now();
          self.mem_search_due = Some(now + SEARCH_PAUSE);
        }
      }
      MEM_NAME_ID => {
        self.mem_name = text;
        if submit {
          self.interaction.focused_id = Some(MEM_DESC_ID.into());
        }
      }
      MEM_DESC_ID => {
        self.mem_desc = text;
        if submit {
          self.interaction.focused_id = Some(MEM_BODY_ID.into());
        }
      }
      MEM_BODY_ID => {
        self.mem_body = text;
        if submit {
          self.save_note();
        }
      }
      _ => {}
    }
  }

  /// A left-column filter clicked: on, or off when it is the one in
  /// effect.
  fn memory_filter_click(&mut self, arg: &str) {
    let (what, value) = arg.split_once(':').unwrap_or((arg, ""));
    let value = value.to_string();
    match what {
      "layer" => self.model.memory_filter(|f| {
        f.layer = (!value.is_empty() && f.layer.as_deref() != Some(&value))
          .then_some(value);
      }),
      "kind" => {
        let Ok(k) = serde_json::from_value::<MemoryKind>(json!(value)) else {
          return;
        };
        self
          .model
          .memory_filter(|f| f.kind = (f.kind != Some(k)).then_some(k));
      }
      "imp" => {
        let Ok(n) = value.parse::<u8>() else {
          return;
        };
        self.model.memory_filter(|f| {
          f.min_importance = (f.min_importance != Some(n)).then_some(n);
        });
      }
      "rem" => {
        let Ok(r) =
          serde_json::from_value::<MemoryReminderFilter>(json!(value))
        else {
          return;
        };
        self.model.memory_filter(|f| {
          f.reminders = (f.reminders != Some(r)).then_some(r);
        });
      }
      "recent" => self.model.memory_filter(|f| f.recent = !f.recent),
      "about" => self.model.memory_filter(|f| {
        f.about = (f.about.as_deref() != Some(&value)).then_some(value);
      }),
      "clear" => self.model.memory_filter(|f| *f = Default::default()),
      _ => {}
    }
  }

  /// A click in the memory view; returns whether it was one.
  pub(super) fn memory_click(&mut self, verb: &str, arg: &str) -> bool {
    match (verb, arg) {
      ("memory-close", _) => self.close_memory(),
      ("memrow", i) => {
        self.memory_row_click(arg_index(i), Modifiers::default());
      }
      ("memsort", col) => {
        if let Some(s) = crate::view::memory::parse_sort(col) {
          self.model.memory_sort(s);
        }
      }
      ("memfilter", what) => self.memory_filter_click(what),
      ("memlink", name) => self.model.memory_show(Some(name)),
      ("memnode", i) => {
        let key = self.model.memory().and_then(|v| {
          let n = v.graph.as_ref()?.nodes.get(arg_index(i))?;
          n.fact.as_ref().map(crate::model::fact_ref)
        });
        if let Some(r) = key {
          self.model.memory_show(Some(&r));
        }
      }
      ("mem-mode", m) => {
        let mode = if m == "graph" {
          MemoryMode::Graph
        } else {
          MemoryMode::List
        };
        self.anim.get_mut().remove("mem-graph-in");
        self.model.memory_mode(mode);
      }
      ("mem-retry", _) => self.model.memory_retry(),
      ("mem-unselect", _) => self.model.memory_unselect(),
      ("mem-unselect-note", _) => self.model.memory_show(None),
      ("mem-promote", _) => self.model.memory_step_layer(true),
      ("mem-demote", _) => self.model.memory_step_layer(false),
      ("mem-done-selected", _) => self.model.memory_done_selected(),
      ("mem-move-one", id) => {
        let names = self.model.memory_shown_target();
        self.model.memory_move(names, id);
      }
      ("mem-forget", _) => self.model.memory_ask_forget(true),
      ("mem-forget-one", _) => {
        // The note on show alone, whatever else is selected.
        self.model.memory_unselect();
        self.model.memory_ask_forget(true);
      }
      ("mem-forget-yes", _) => self.model.memory_forget(),
      ("mem-forget-no", _) => self.model.memory_ask_forget(false),
      ("mem-done", r) => self.model.memory_done(r, true),
      ("mem-reopen", r) => self.model.memory_done(r, false),
      ("mem-new", _) => {
        self.mem_name.clear();
        self.mem_desc.clear();
        self.mem_body.clear();
        self.model.memory_new();
        self.interaction.focused_id = Some(MEM_NAME_ID.into());
      }
      ("mem-edit", _) => {
        if let Some((desc, body)) = self.model.memory_edit() {
          self.mem_desc = desc;
          self.mem_body = body;
          self.interaction.focused_id = Some(MEM_DESC_ID.into());
        }
      }
      ("mem-save", _) => self.save_note(),
      ("mem-editor", _) => {
        // The note's text in the editor (see `open_in_editor`).
        let d = self.model.memory().and_then(|v| v.details.clone());
        if let Some(d) = d {
          self.open_in_editor(super::EditorDoc::memory_note(
            &fact_ref(&d.fact),
            &d.fact.description,
            &d.body,
            d.fact.kind,
            d.fact.importance,
          ));
        }
      }
      ("mem-cancel", _) => self.model.memory_cancel_edit(),
      ("mem-imp", n) => {
        if let Ok(n) = n.parse() {
          self.model.memory_set_importance(n);
        }
      }
      ("mem-kind", k) => {
        if let Ok(k) = serde_json::from_value(serde_json::json!(k)) {
          self.model.memory_set_kind(k);
        }
      }
      _ => return false,
    }
    true
  }

  /// A row clicked: selected and shown; with Ctrl added to the
  /// selection, with Shift a range selected. The list takes the keys.
  fn memory_row_click(&mut self, i: usize, mods: Modifiers) {
    self.interaction.focused_id = None;
    self.model.memory_click_row(i, mods.command(), mods.shift);
  }

  /// The row under an action, `memrow:<i>`.
  fn memory_row_at(&self, action: &str) -> Option<(usize, MemoryRow)> {
    let i = arg_index(action.strip_prefix("memrow:")?);
    let row = self.model.memory()?.row(i)?.clone();
    Some((i, row))
  }

  /// The primary button went down on a row: a click or a drag, decided
  /// when it moves or comes up.
  pub(super) fn memory_press(
    &mut self,
    action: &str,
    pos: Vec2,
    mods: Modifiers,
  ) -> bool {
    if !action.starts_with("memrow:") || self.model.memory().is_none() {
      return false;
    }
    self.mem_press = Some((action.to_string(), pos, mods));
    true
  }

  /// The pointer moved with a row pressed: the drag starts, follows,
  /// and finds the layer under the pointer. Returns whether a drag
  /// runs.
  pub(super) fn memory_drag_move(&mut self, pos: Vec2) -> bool {
    if self.mem_drag.is_none() {
      let Some((action, start, _)) = &self.mem_press else {
        return false;
      };
      if !self.interaction.is_pressed || (pos - *start).length() < DRAG_START {
        return false;
      }
      let Some((_, row)) = self.memory_row_at(action) else {
        return false;
      };
      let Some(v) = self.model.memory() else {
        return false;
      };
      let refs = if v.selected.contains_key(&row.r) {
        v.targets()
      } else {
        vec![row.r.clone()]
      };
      self.mem_drag = Some(MemDrag {
        refs,
        from: row.fact.layer.clone(),
        pos,
        over: None,
      });
    }
    let over = self.memory_layer_at(pos);
    if let Some(d) = &mut self.mem_drag {
      d.pos = pos;
      d.over = over;
    }
    true
  }

  /// The layer (id) on the left under `pos`.
  fn memory_layer_at(&self, pos: Vec2) -> Option<String> {
    let v = self.model.memory()?;
    v.regions.iter().find_map(|r| {
      let b = absolute_bounds(
        &self.ui,
        &self.interaction,
        &format!("memcol:{}", r.id),
      )?;
      let inside = pos.x >= b.x
        && pos.x <= b.x + b.width
        && pos.y >= b.y
        && pos.y <= b.y + b.height;
      inside.then(|| r.id.clone())
    })
  }

  /// The button came up: a drop where a drag ends on a layer that takes
  /// notes, else the click of the press. Returns whether the memory view
  /// used it.
  pub(super) fn memory_release(&mut self, pos: Vec2) -> bool {
    let press = self.mem_press.take();
    if let Some(d) = self.mem_drag.take() {
      let over = self.memory_layer_at(pos).or(d.over);
      let takes = over.as_ref().is_some_and(|o| {
        *o != d.from && self.model.memory().is_some_and(|v| v.droppable(o))
      });
      if let (true, Some(o)) = (takes, over) {
        self.model.memory_move(d.refs, &o);
      }
      return true;
    }
    if let Some((action, _, mods)) = press {
      let i = action
        .strip_prefix("memrow:")
        .map(arg_index)
        .unwrap_or(usize::MAX);
      self.memory_row_click(i, mods);
      return true;
    }
    false
  }
}
