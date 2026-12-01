//! The memory view's keys, clicks and drags.
//!
//! A card pressed and moved a few pixels becomes a drag: its ghost
//! follows the pointer (with every ticked card, when it is ticked), the
//! column under the pointer lights up when it takes notes, and letting
//! go there moves them (`memory/move`). A press without a move is a
//! click: it shows the note, Ctrl ticks it, Shift ticks the range from
//! the last one clicked. Esc steps back: out of a form or a question,
//! the note on show, the ticks, the search, then the view itself.

use super::*;
use crate::memgraph;
use crate::model::{MemoryMode, fact_ref};
use crate::view::memory::MEM_SEARCH_ID;

/// A card (or several) being dragged.
#[derive(Debug, Clone, PartialEq)]
pub struct MemDrag {
  /// The notes going: the dragged one, or every ticked one.
  pub refs: Vec<String>,
  /// The layer the dragged card is in.
  pub from: String,
  /// The pointer.
  pub pos: Vec2,
  /// The column under the pointer.
  pub over: Option<String>,
}

/// How far a pressed card moves before it is dragged.
const DRAG_START: f32 = 6.0;
/// Steps of the graph's layout per frame while it settles.
const GRAPH_STEPS: usize = 6;

impl App {
  /// The card being dragged, if any.
  pub fn mem_drag(&self) -> Option<&MemDrag> {
    self.mem_drag.as_ref()
  }

  /// The graph's layout, once there is a graph.
  pub fn mem_layout(&self) -> Option<&memgraph::Layout> {
    self.mem_layout.as_ref()
  }

  /// Whether note `r` just arrived in its column (it slides in).
  pub fn mem_arriving(&self, r: &str) -> bool {
    self.mem_arriving.contains(r)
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
      self.interaction.focused_id = Some(MEM_SEARCH_ID.into());
    }
  }

  pub(super) fn close_memory(&mut self) {
    if self.model.memory().is_some() {
      self.model.close_dialog();
    }
    self.mem_drag = None;
    self.mem_press = None;
    self.interaction.focused_id = Some(COMPOSER_ID.into());
  }

  /// Before a rebuild: what moved starts sliding, the graph's layout
  /// follows the graph.
  pub(super) fn memory_track(&mut self) {
    let Some(v) = self.model.memory() else {
      self.mem_layout = None;
      return;
    };
    let arrived = v.arrived.clone();
    let rev = v.graph_rev;
    let graph = v.graph.clone();
    let groups = graph.as_ref().map(|g| {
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
    if !arrived.is_empty() {
      for r in &arrived {
        self.anim.get_mut().remove(&format!("arrive:{r}"));
      }
      self.mem_arriving = arrived.into_iter().collect();
      if let Some(Dialog::Memory(v)) = &mut self.model.dialog {
        v.arrived.clear();
      }
    }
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

  /// One frame of the graph settling; true while it moves.
  pub(super) fn memory_frame(&mut self) -> bool {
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

  /// Keys while the memory view is open.
  pub(super) fn memory_key(
    &mut self,
    ev: &InputEvent,
    clip: &mut dyn Clipboard,
  ) {
    let key = plain_key(ev);
    let editing = self.model.memory_form().is_some();
    if key == Some(Key::Escape) {
      self.memory_escape();
      return;
    }
    if editing {
      self.memory_form_key(ev, clip);
      return;
    }
    if let InputEvent::Key { key, mods, .. } = ev
      && mods.command()
      && let Key::Character(c) = key
      && c.eq_ignore_ascii_case("f")
    {
      self.interaction.focused_id = Some(MEM_SEARCH_ID.into());
      return;
    }
    if self.focus_is(MEM_SEARCH_ID) {
      match key {
        Some(Key::Down) => {
          self.interaction.focused_id = None;
          self.model.memory_step(1);
        }
        _ => {
          handle_input_event(&mut self.ui, &mut self.interaction, ev, clip);
          self.text_events();
        }
      }
      return;
    }
    match key {
      Some(Key::Up) => self.model.memory_step(-1),
      Some(Key::Down) => self.model.memory_step(1),
      Some(Key::Delete) => self.model.memory_ask_forget(true),
      Some(Key::Enter) => {
        if self.model.memory().is_some_and(|v| v.confirm_forget) {
          self.model.memory_forget();
        }
      }
      Some(Key::Character(c)) if c == "/" => {
        self.interaction.focused_id = Some(MEM_SEARCH_ID.into());
      }
      _ => {
        if typing(ev) {
          // Typing anywhere searches.
          self.interaction.focused_id = Some(MEM_SEARCH_ID.into());
          handle_input_event(&mut self.ui, &mut self.interaction, ev, clip);
          self.text_events();
        }
      }
    }
  }

  /// Esc: one step back.
  fn memory_escape(&mut self) {
    let Some(v) = self.model.memory() else {
      return;
    };
    if self.mem_drag.take().is_some() {
      self.mem_press = None;
    } else if v.edit.is_some() {
      self.model.memory_cancel_edit();
    } else if v.confirm_forget {
      self.model.memory_ask_forget(false);
    } else if v.selected.is_some() {
      self.model.memory_select(None);
    } else if !v.checked.is_empty() {
      self.model.memory_untick();
    } else if !self.mem_search.is_empty() {
      self.mem_search.clear();
      self.model.memory_search("");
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
        if text != self.mem_search || submit {
          self.model.memory_search(&text);
        }
        self.mem_search = text;
        if submit {
          // Enter shows the best hit.
          self.interaction.focused_id = None;
          let first = self
            .model
            .memory()
            .and_then(|v| v.visible().first().map(|f| fact_ref(f)));
          if let Some(r) = first {
            self.model.memory_select(Some(&r));
          }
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

  /// A click in the memory view; returns whether it was one.
  pub(super) fn memory_click(&mut self, verb: &str, arg: &str) -> bool {
    match (verb, arg) {
      ("memory-close", _) => self.close_memory(),
      ("memcard", r) => self.memory_card_click(r, Modifiers::default()),
      ("memcheck", r) => {
        self.model.memory_toggle(r);
      }
      ("memnode", i) => {
        let key = self.model.memory().and_then(|v| {
          let n = v.graph.as_ref()?.nodes.get(arg_index(i))?;
          n.fact.as_ref().map(fact_ref)
        });
        if let Some(r) = key {
          self.model.memory_select(Some(&r));
        }
      }
      ("mem-mode", m) => {
        let mode = if m == "graph" {
          MemoryMode::Graph
        } else {
          MemoryMode::Layers
        };
        self.anim.get_mut().remove("mem-graph-in");
        self.model.memory_mode(mode);
      }
      ("mem-focus", id) => self.model.memory_focus(id),
      ("mem-unselect", _) => self.model.memory_select(None),
      ("mem-untick", _) => self.model.memory_untick(),
      ("mem-move", id) => {
        let names =
          self.model.memory().map(|v| v.targets()).unwrap_or_default();
        self.model.memory_move(names, id);
      }
      ("mem-forget", _) => self.model.memory_ask_forget(true),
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

  /// A card clicked: shown; with Ctrl ticked, with Shift a range ticked.
  fn memory_card_click(&mut self, r: &str, mods: Modifiers) {
    if mods.shift {
      let order: Vec<String> = self
        .model
        .memory()
        .map(|v| v.visible().iter().map(|f| fact_ref(f)).collect())
        .unwrap_or_default();
      self.model.memory_tick_range(r, &order);
    } else if mods.command() {
      self.model.memory_toggle(r);
    } else {
      self.interaction.focused_id = None;
      self.model.memory_select(Some(r));
    }
  }

  /// The primary button went down on a card: a click or a drag, decided
  /// when it moves or comes up.
  pub(super) fn memory_press(
    &mut self,
    action: &str,
    pos: Vec2,
    mods: Modifiers,
  ) -> bool {
    let Some(r) = action.strip_prefix("memcard:") else {
      return false;
    };
    if self.model.memory().is_none() {
      return false;
    }
    self.mem_press = Some((r.to_string(), pos, mods));
    true
  }

  /// The pointer moved with a card pressed: the drag starts, follows,
  /// and finds the column under the pointer. Returns whether a drag
  /// runs.
  pub(super) fn memory_drag_move(&mut self, pos: Vec2) -> bool {
    if self.mem_drag.is_none() {
      let Some((r, start, _)) = &self.mem_press else {
        return false;
      };
      if !self.interaction.is_pressed || (pos - *start).length() < DRAG_START {
        return false;
      }
      let Some(v) = self.model.memory() else {
        return false;
      };
      let Some(f) = v.fact(r) else {
        return false;
      };
      let refs = if v.checked.contains(r) {
        v.targets()
      } else {
        vec![r.clone()]
      };
      self.mem_drag = Some(MemDrag {
        refs,
        from: f.layer.clone(),
        pos,
        over: None,
      });
    }
    let over = self.memory_column_at(pos);
    if let Some(d) = &mut self.mem_drag {
      d.pos = pos;
      d.over = over;
    }
    true
  }

  /// The column (layer id) under `pos`.
  fn memory_column_at(&self, pos: Vec2) -> Option<String> {
    let v = self.model.memory()?;
    let list = v.list.as_ref()?;
    list.regions.iter().find_map(|r| {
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

  /// The button came up: a drop where a drag ends on a column that
  /// takes notes, else the click of the press. Returns whether the
  /// memory view used it.
  pub(super) fn memory_release(&mut self, pos: Vec2) -> bool {
    let press = self.mem_press.take();
    if let Some(d) = self.mem_drag.take() {
      let over = self.memory_column_at(pos).or(d.over);
      let takes = over.as_ref().is_some_and(|o| {
        *o != d.from && self.model.memory().is_some_and(|v| v.droppable(o))
      });
      if let (true, Some(o)) = (takes, over) {
        self.model.memory_move(d.refs, &o);
      }
      return true;
    }
    if let Some((r, _, mods)) = press {
      self.memory_card_click(&r, mods);
      return true;
    }
    false
  }
}
