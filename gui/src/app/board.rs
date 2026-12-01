//! The board view's keys, clicks, fields and its list's scrolling.
//!
//! ↑ ↓, PgUp PgDn, Home End move through the entries and show each one;
//! `/` or Ctrl+F go to the search box, ↓ or Enter from there back to
//! the list. Esc steps back: out of a question to an author, the search,
//! the entry on show, the filters, then the view itself.
//!
//! Before each rebuild the list's scroll state is taken from the last
//! tree ([`App::board_track`]): the view builds only the rows on show.
//! Entries posted while the view is open come in on top; the list moves
//! down by as many rows so that what is read stays where it is.

use super::*;
use crate::model::ORCHESTRATOR;
use crate::view::board::{BOARD_ASK_ID, BOARD_LIST_ID, BOARD_SEARCH_ID, ROW_H};
use chook_protocol::BoardKind;

impl App {
  /// The list's scroll position and heights, from the last frame.
  pub fn board_list_state(&self) -> VirtualListState {
    self.board_list.clone()
  }

  /// Whether entry `id` just came in (its row lights up).
  pub fn board_arriving(&self, id: u64) -> bool {
    self.board_arriving.contains(&id)
  }

  /// The entry whose author a question is being typed for.
  pub fn board_asking(&self) -> Option<u64> {
    self.board_asking
  }

  /// Opens the board view, or closes it when it is open.
  pub(super) fn toggle_board(&mut self) {
    if self.model.board_open() {
      self.close_board();
    } else {
      self.open_board();
    }
  }

  pub(super) fn open_board(&mut self) {
    if self.model.memory().is_some() {
      self.close_memory();
    } else if self.panel_open() {
      self.model.close_dialog();
    }
    self.model.open_board();
    if self.model.board_open() {
      self.anim.get_mut().remove("board-pane-in");
      self.board_list = VirtualListState::default();
      self.board_asking = None;
      self.interaction.focused_id = None;
    }
  }

  pub(super) fn close_board(&mut self) {
    if self.model.board_open() {
      self.model.close_dialog();
    }
    self.board_asking = None;
    self.interaction.focused_id = Some(COMPOSER_ID.into());
  }

  /// Before a rebuild: the list's scroll state out of the last tree,
  /// moved where the model wants it.
  pub(super) fn board_track(&mut self) {
    if !self.model.board_open() {
      self.board_list = VirtualListState::default();
      return;
    }
    if let Some(Widget::VirtualList { state, .. }) =
      find_list_mut(&mut self.ui, BOARD_LIST_ID)
    {
      self.board_list = state.clone();
    }
    let b = &mut self.model.board;
    let s = &mut self.board_list;
    let added = std::mem::take(&mut b.added_above);
    if added > 0 && s.scroll_y > 0.0 {
      // New entries on top: what is on show stays put.
      let by = added as f32 * ROW_H;
      s.scroll_y += by;
      s.target_y += by;
    }
    if std::mem::take(&mut b.scroll_top) {
      s.scroll_y = 0.0;
      s.target_y = 0.0;
    }
    if let Some(i) = b.scroll_to.take() {
      let top = i as f32 * ROW_H;
      let view = s.viewport_height().max(ROW_H);
      if top < s.target_y {
        s.target_y = top;
      } else if top + ROW_H > s.target_y + view {
        s.target_y = top + ROW_H - view;
      }
      s.scroll_y = s.target_y;
    }
    if !b.arrived.is_empty() {
      let arrived = std::mem::take(&mut b.arrived);
      for id in &arrived {
        self.anim.get_mut().remove(&format!("board-arrive:{id}"));
      }
      self.board_arriving = arrived.into_iter().collect();
    }
  }

  /// Rows that fit the list on show (PgUp, PgDn).
  fn board_page_rows(&self) -> i64 {
    let view = self.board_list.viewport_height();
    let view = if view > 0.0 { view } else { 400.0 };
    ((view / ROW_H).floor() as i64 - 1).max(1)
  }

  /// Keys while the board view is open.
  pub(super) fn board_key(
    &mut self,
    ev: &InputEvent,
    clip: &mut dyn Clipboard,
  ) {
    if plain_key(ev) == Some(Key::Escape) {
      self.board_escape();
      return;
    }
    if self.focus_is(BOARD_ASK_ID) {
      handle_input_event(&mut self.ui, &mut self.interaction, ev, clip);
      self.text_events();
      return;
    }
    let InputEvent::Key { key, mods, .. } = ev else {
      if self.focus_is(BOARD_SEARCH_ID) {
        handle_input_event(&mut self.ui, &mut self.interaction, ev, clip);
        self.text_events();
      }
      return;
    };
    let command = mods.command();
    if command
      && let Key::Character(c) = key
      && c.eq_ignore_ascii_case("f")
    {
      self.interaction.focused_id = Some(BOARD_SEARCH_ID.into());
      return;
    }
    if self.focus_is(BOARD_SEARCH_ID) {
      match key {
        Key::Down | Key::PageDown if !command => {
          self.interaction.focused_id = None;
          self.model.board_move(0);
        }
        _ => {
          handle_input_event(&mut self.ui, &mut self.interaction, ev, clip);
          self.text_events();
        }
      }
      return;
    }
    let page = self.board_page_rows();
    let far = i64::MAX / 4;
    match key {
      Key::Up => self.model.board_move(-1),
      Key::Down => self.model.board_move(1),
      Key::PageUp => self.model.board_move(-page),
      Key::PageDown => self.model.board_move(page),
      Key::Home => self.model.board_move(-far),
      Key::End => self.model.board_move(far),
      Key::Character(c) if c == "/" && !command => {
        self.interaction.focused_id = Some(BOARD_SEARCH_ID.into());
      }
      _ => {}
    }
  }

  /// Esc: one step back.
  fn board_escape(&mut self) {
    let b = &self.model.board;
    let searching = !self.board_search.is_empty() || !b.query.is_empty();
    if self.board_asking.take().is_some() {
      self.interaction.focused_id = None;
    } else if self.focus_is(BOARD_SEARCH_ID) && searching {
      self.board_search.clear();
      self.model.board_search("");
    } else if self.focus_is(BOARD_SEARCH_ID) {
      self.interaction.focused_id = None;
    } else if b.shown.is_some() {
      self.model.board_show(None);
    } else if searching {
      self.board_search.clear();
      self.model.board_search("");
    } else if b.filter.narrows() {
      self.model.board_filter(|f| *f = Default::default());
    } else {
      self.close_board();
    }
  }

  /// The view's text fields changed or were submitted.
  pub(super) fn board_text(&mut self, id: &str, text: String, submit: bool) {
    match id {
      BOARD_SEARCH_ID => {
        self.model.board_search(&text);
        self.board_search = text;
        if submit {
          // Enter: the best hit on show, the keys to the list.
          self.interaction.focused_id = None;
          let first = self.model.board.rows().first().map(|e| e.id);
          if first.is_some() {
            self.model.board_show(first);
          }
        }
      }
      BOARD_ASK_ID => {
        self.board_ask = text;
        if submit {
          self.board_ask_send();
        }
      }
      _ => {}
    }
  }

  /// Sends the question typed for the author of the entry on show.
  fn board_ask_send(&mut self) {
    let Some(id) = self.board_asking else {
      return;
    };
    let text = self.board_ask.clone();
    if self.model.board_ask(id, &text) {
      self.board_ask.clear();
      self.board_asking = None;
      self.interaction.focused_id = None;
      let to = self
        .model
        .board
        .entry(id)
        .map(|e| e.author.clone())
        .unwrap_or_default();
      self.toasts.push(
        format!("{}  Sent to {to}; it answers in its view", ui_icon::Check),
        ToastKind::Success,
        3.0,
      );
    }
  }

  /// `/board [KIND|WORDS|keep ID…]`: the view, showing one kind or
  /// what the words find; `keep` keeps the entries as project notes
  /// first.
  pub(super) fn board_command(&mut self, args: &str) {
    let args = args.trim();
    let mut words = args.split_whitespace();
    if words.next() == Some("keep") {
      for id in words.filter_map(|w| w.trim_start_matches('#').parse().ok()) {
        self.model.keep_board_entry(id);
      }
      self.open_board();
      return;
    }
    self.open_board();
    if let Some(k) = BoardKind::parse(args) {
      self.model.board_filter(|f| {
        *f = Default::default();
        f.kind = Some(k);
      });
    } else if !args.is_empty() {
      self.board_search = args.to_string();
      self.model.board_search(args);
    }
    let first = self.model.board.rows().first().map(|e| e.id);
    if first.is_some() {
      self.model.board_show(first);
    }
  }

  /// A filter clicked: on, or off when it is the one in effect.
  fn board_filter_click(&mut self, arg: &str) {
    let (what, value) = arg.split_once(':').unwrap_or((arg, ""));
    let value = value.to_string();
    match what {
      "kind" => {
        let Some(k) = BoardKind::parse(&value) else {
          return;
        };
        self
          .model
          .board_filter(|f| f.kind = (f.kind != Some(k)).then_some(k));
      }
      // One author, or all helpers: one of them at a time.
      "author" => self.model.board_filter(|f| {
        f.author = (f.author.as_deref() != Some(&value)).then_some(value);
        f.helpers = false;
      }),
      "helpers" => self.model.board_filter(|f| {
        f.helpers = !f.helpers;
        f.author = None;
      }),
      "unread" => self.model.board_filter(|f| f.unread = !f.unread),
      "kept" => self.model.board_filter(|f| f.kept = !f.kept),
      "clear" => self.model.board_filter(|f| *f = Default::default()),
      _ => {}
    }
  }

  /// A click in the board view (or on the way to it); returns whether
  /// it was one.
  pub(super) fn board_click(&mut self, verb: &str, arg: &str) -> bool {
    let id = || arg.parse::<u64>().ok();
    match verb {
      "board" if arg == "open" => self.open_board(),
      "board" if arg == "close" => self.close_board(),
      "board" => self.toggle_board(),
      "board-close" => self.close_board(),
      "boardrow" | "board-show" => {
        if let Some(id) = id() {
          if !self.model.board_open() {
            self.open_board();
          }
          self.interaction.focused_id = None;
          self.board_asking = None;
          self.model.board_show(Some(id));
        }
      }
      "board-unshow" => {
        self.board_asking = None;
        self.model.board_show(None);
      }
      "boardfilter" => self.board_filter_click(arg),
      "board-read-all" => self.model.board_read_all(),
      "board-keep" => {
        if let Some(id) = id() {
          self.model.keep_board_entry(id);
        }
      }
      "board-file" => {
        self.open_in_editor(EditorDoc::file(arg));
      }
      "board-ask" => {
        let Some(id) = id() else {
          return true;
        };
        let Some(e) = self.model.board.entry(id) else {
          return true;
        };
        if e.author == ORCHESTRATOR {
          // The orchestrator is the conversation: the question goes
          // there, with what it is about.
          let line = format!("About board entry #{id} ({}): ", e.kind.name());
          self.close_board();
          self.back_to_chat();
          self.composer = line;
          if let Some(e) = self.interaction.text_edits.get_mut(COMPOSER_ID) {
            e.editor.set_text(self.composer.clone());
          }
          self.interaction.focused_id = Some(COMPOSER_ID.into());
        } else {
          self.board_asking = Some(id);
          self.board_ask.clear();
          self.interaction.focused_id = Some(BOARD_ASK_ID.into());
        }
      }
      "board-ask-send" => self.board_ask_send(),
      "board-ask-cancel" => {
        self.board_asking = None;
        self.interaction.focused_id = None;
      }
      _ => return false,
    }
    true
  }
}
