//! The app between the model and the window: it keeps the widget trees
//! and what must survive rebuilding them (the lists' cards and scroll
//! positions, the text fields), turns keys, clicks and the wheel into
//! model calls, and turns notices into toasts.
//!
//! It owns no process and no window, so tests drive it headlessly with
//! scripted protocol lines; the window glue (`main.rs`) owns the
//! connection and sends what the model puts in its outbox.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use chook_protocol::{Decision, Effort, Mode, NoticeKind, Request};
use gloomy_core::clipboard::Clipboard;
use gloomy_core::input::{InputEvent, Key, Modifiers, Shortcuts};
use gloomy_core::overlay::{
  self, ContextMenu, MENU_DISMISS_ACTION, ToastKind, ToastQueue, Tooltips,
};
use gloomy_core::tab_bar::{self, TabBarAction};
use gloomy_core::text_area::{
  PointerEvent, TextEvent, handle_input_event, handle_pointer_event, scroll_at,
};
use gloomy_core::virtual_list::{find_list_mut, jump_action};
use gloomy_core::{
  InteractionState, Theme, Vec2, VirtualListState, Widget, compute_layout,
  hit_test,
};

use crate::model::{
  ApprovalStage, Dialog, Incoming, MODES, Model, Tab, WorkspaceStage,
};
use crate::transcript::Transcript;
use crate::view::{
  self, COMPOSER_ID, DIFF_ID, HELPER_NAME_ID, LIST_ID, MEM_BODY_ID,
  MEM_DESC_ID, MEM_NAME_ID, PATH_ID, REASON_ID, RENAME_ID, WS_FIELD_ID,
};

/// Which screen is up.
#[derive(Debug, Clone, PartialEq)]
pub enum Screen {
  /// Choosing a project folder.
  Choose {
    recent: Vec<PathBuf>,
    error: Option<String>,
  },
  /// A session with `chook serve` (starting, running or failed).
  Session,
}

/// A transcript's cards, kept between frames.
#[derive(Debug, Default)]
struct ListCache {
  items: Vec<Widget>,
  /// Entry id and revision of each card.
  keys: Vec<(u64, u64)>,
  state: VirtualListState,
}

/// The diff list of the approval on show.
#[derive(Debug)]
struct DiffCache {
  approval: u64,
  items: Vec<Widget>,
  state: VirtualListState,
}

/// The app.
pub struct App {
  pub screen: Screen,
  pub model: Model,
  /// The project folder of the session.
  pub dir: Option<PathBuf>,
  pub theme: Theme,
  pub size: Vec2,
  /// The main widget tree, as last built.
  pub ui: Widget,
  /// The overlay layer (dialogs, toasts), as last built.
  pub overlay: Option<Widget>,
  pub interaction: InteractionState,
  pub toasts: ToastQueue,
  shortcuts: Shortcuts,
  lists: HashMap<Tab, ListCache>,
  /// The tab whose list is in `ui`.
  list_tab: Option<Tab>,
  diff: Option<DiffCache>,
  /// The text fields' values.
  pub composer: String,
  pub reason: String,
  pub rename: String,
  pub helper_name: String,
  pub path_input: String,
  /// The note form's fields in the memory dialog.
  pub mem_name: String,
  pub mem_desc: String,
  pub mem_body: String,
  /// The workspace manager's text field (a new name, a message).
  pub ws_text: String,
  /// Seconds since 1970 to show ages against; the clock when `None`
  /// (snapshots pin it).
  pub now_override: Option<i64>,
  /// Tooltips of buttons and status line pieces.
  pub tooltips: Tooltips,
  /// The right-click menu, while open.
  pub menu: Option<ContextMenu>,
  /// A folder the user chose; the window glue starts chook there.
  pub open_request: Option<PathBuf>,
  /// The user went back to the folder choice; the glue stops chook.
  pub close_request: bool,
}

impl App {
  /// The start screen, with the recent folders.
  pub fn choose(size: Vec2, recent: Vec<PathBuf>) -> App {
    let mut app = App::empty(size);
    app.screen = Screen::Choose {
      recent,
      error: None,
    };
    app.interaction.focused_id = Some(PATH_ID.into());
    app
  }

  /// A session in `dir`; its model's `initialize` is in the outbox.
  pub fn session(size: Vec2, dir: &Path) -> App {
    let mut app = App::empty(size);
    app.start_session(dir);
    app
  }

  fn empty(size: Vec2) -> App {
    let mut shortcuts = Shortcuts::new();
    for (chord, action) in [
      ("escape", "escape"),
      ("ctrl+m", "models"),
      ("ctrl+o", "sessions"),
      ("ctrl+n", "new"),
      ("ctrl+shift+m", "memory"),
      ("ctrl+shift+w", "workspaces"),
      ("shift+tab", "mode"),
      ("ctrl+tab", "next-tab"),
      ("ctrl+shift+tab", "prev-tab"),
      ("ctrl+page_down", "next-tab"),
      ("ctrl+page_up", "prev-tab"),
    ] {
      shortcuts.bind(chord, action).expect("valid chord");
    }
    let mut toasts = ToastQueue::new();
    // Clear of the composer and the status line.
    toasts.margin = Vec2::new(20.0, 120.0);
    App {
      screen: Screen::Session,
      model: Model::new(),
      dir: None,
      theme: Theme::psychotropic(),
      size,
      ui: Widget::container(),
      overlay: None,
      interaction: InteractionState::default(),
      toasts,
      shortcuts,
      lists: HashMap::new(),
      list_tab: None,
      diff: None,
      composer: String::new(),
      reason: String::new(),
      rename: String::new(),
      helper_name: String::new(),
      path_input: String::new(),
      open_request: None,
      mem_name: String::new(),
      mem_desc: String::new(),
      mem_body: String::new(),
      ws_text: String::new(),
      now_override: None,
      tooltips: static_tooltips(),
      menu: None,
      close_request: false,
    }
  }

  /// Starts over with a fresh model for `dir`.
  pub fn start_session(&mut self, dir: &Path) {
    self.screen = Screen::Session;
    self.model = Model::new();
    self.dir = Some(dir.to_path_buf());
    self.lists.clear();
    self.list_tab = None;
    self.diff = None;
    self.ui = Widget::container();
    self.overlay = None;
    self.interaction = InteractionState::default();
    self.interaction.focused_id = Some(COMPOSER_ID.into());
  }

  /// Back to the folder choice, with `error` if starting failed.
  pub fn back_to_choice(
    &mut self,
    recent: Vec<PathBuf>,
    error: Option<String>,
  ) {
    let size = self.size;
    *self = App::choose(size, recent);
    if let Screen::Choose { error: e, .. } = &mut self.screen {
      *e = error;
    }
  }

  /// The requests to send to the server.
  pub fn outbox(&mut self) -> Vec<Request> {
    self.model.take_outbox()
  }

  /// Takes in what the reader threads delivered.
  pub fn pump(&mut self, incoming: impl IntoIterator<Item = Incoming>) {
    for i in incoming {
      self.model.handle(i);
    }
    for (kind, text) in self.model.take_notices() {
      let (k, secs) = match kind {
        NoticeKind::Note => (ToastKind::Info, 4.0),
        NoticeKind::Approval => (ToastKind::Success, 4.0),
        NoticeKind::Warning => (ToastKind::Warning, 7.0),
        NoticeKind::Error => (ToastKind::Error, 10.0),
      };
      self.toasts.push(text, k, secs);
    }
    if let Some(text) = self.model.composer_refill.take() {
      self.composer = text;
    }
    if self.model.approval_stage == ApprovalStage::Reason {
      self.interaction.focused_id = Some(REASON_ID.into());
    }
  }

  /// Advances time by `dt` seconds and rebuilds the trees for `size`.
  /// Returns true while something moves (eased scrolling) and needs the
  /// next frame.
  pub fn frame(&mut self, size: Vec2, dt: f32) -> bool {
    self.size = size;
    self.toasts.tick(dt);
    let mut moving = gloomy_core::tick(&mut self.ui, dt);
    if let Some(o) = &mut self.overlay {
      moving |= gloomy_core::tick(o, dt);
    }
    self.rebuild();
    moving
  }

  /// Seconds until the next toast goes away, if one is shown.
  pub fn next_expiry(&self) -> Option<f32> {
    self.toasts.next_expiry()
  }

  /// Rebuilds both trees from the state and lays them out.
  pub fn rebuild(&mut self) {
    self.harvest();
    for piece in view::status_pieces(&self.model, &self.theme) {
      if let (Some(action), Some(tip)) = (piece.action, piece.tip) {
        self.tooltips.set(action, tip);
      }
    }
    self.ui = match self.screen {
      Screen::Choose { .. } => view::chooser(self),
      Screen::Session => {
        let tab = self.model.tab.clone();
        let mut cache = self.lists.remove(&tab).unwrap_or_default();
        sync(&mut cache, self.model.shown(), &self.theme);
        let splash = tab == Tab::Main && !self.model.main.has_messages();
        let list = if splash {
          self.lists.insert(tab, cache);
          self.list_tab = None;
          view::splash(self)
        } else {
          let mut list = view::transcript_list(cache.items, &self.theme);
          if let Widget::VirtualList { state, .. } = &mut list {
            *state = cache.state;
          }
          self.lists.insert(
            tab.clone(),
            ListCache {
              items: Vec::new(),
              keys: cache.keys,
              state: VirtualListState::default(),
            },
          );
          self.list_tab = Some(tab);
          list
        };
        view::session(self, list)
      }
    };
    self.ui.mark_dirty();
    compute_layout(&mut self.ui, 0.0, 0.0, self.size.x, self.size.y);
    self.overlay = self.build_overlay();
    if let Some(o) = &mut self.overlay {
      o.mark_dirty();
      compute_layout(o, 0.0, 0.0, self.size.x, self.size.y);
    }
  }

  /// Moves the lists' cards and scroll state out of the old trees.
  fn harvest(&mut self) {
    if let Some(tab) = self.list_tab.take()
      && let Some(Widget::VirtualList { items, state, .. }) =
        find_list_mut(&mut self.ui, LIST_ID)
    {
      let cache = self.lists.entry(tab).or_default();
      cache.items = std::mem::take(items);
      cache.state = std::mem::take(state);
    }
    if let Some(o) = &mut self.overlay
      && let Some(d) = &mut self.diff
      && let Some(Widget::VirtualList { items, state, .. }) =
        find_list_mut(o, DIFF_ID)
    {
      d.items = std::mem::take(items);
      d.state = std::mem::take(state);
    }
  }

  fn build_overlay(&mut self) -> Option<Widget> {
    let size = self.size;
    let theme = self.theme.clone();
    let mut layers = Vec::new();
    if let Some(req) = self.model.approval().cloned() {
      let width = (size.x - 48.0).clamp(300.0, 820.0);
      let inner = width - 44.0;
      let cache = match self.diff.take() {
        Some(d) if d.approval == req.id => d,
        _ => DiffCache {
          approval: req.id,
          items: view::diff_items(&req.diff, inner, req.class == "memory"),
          state: VirtualListState::default(),
        },
      };
      let lines = cache.items.len() as f32;
      let height = (lines * 17.0 + 18.0).min(size.y * 0.45).max(60.0);
      let mut list = view::diff_list(cache.items, height, &theme);
      if let Widget::VirtualList { state, .. } = &mut list {
        *state = cache.state;
      }
      self.diff = Some(DiffCache {
        approval: req.id,
        items: Vec::new(),
        state: VirtualListState::default(),
      });
      let stage = self.model.approval_stage.clone();
      let dialog = view::approval_dialog(self, &req, &stage, list, inner);
      layers.push(overlay::modal_layer(
        dialog,
        size,
        &view::modal_style(&theme, width),
      ));
    } else {
      self.diff = None;
      let dialog = match &self.model.dialog {
        Some(Dialog::Models(_)) => {
          let width = (size.x - 48.0).clamp(300.0, 720.0);
          Some((view::models_dialog(self, width - 44.0), width))
        }
        Some(Dialog::Sessions { .. }) => {
          let width = (size.x - 48.0).clamp(300.0, 680.0);
          Some((view::sessions_dialog(self, width - 44.0), width))
        }
        Some(Dialog::RenameHelper(name)) => {
          Some((view::rename_helper_dialog(self, name), 440.0))
        }
        Some(Dialog::Workspaces(_)) => {
          let width = (size.x - 40.0).clamp(300.0, 940.0);
          Some((view::workspaces_dialog(self, width - 44.0), width))
        }
        Some(Dialog::Memory(_)) => {
          let width = (size.x - 48.0).clamp(300.0, 820.0);
          Some((view::memory_dialog(self, width - 44.0), width))
        }
        Some(Dialog::ConfirmDrop(name)) => Some((
          view::confirm(
            &format!("Drop “{name}”?"),
            "Its workspace and everything in it that was not merged is \
             deleted. This cannot be undone.",
            &[("Keep", "drop:keep"), ("Drop", "drop:confirm")],
            &theme,
          ),
          440.0,
        )),
        None => None,
      };
      if let Some((body, width)) = dialog {
        layers.push(overlay::modal_layer(
          body,
          size,
          &view::modal_style(&theme, width),
        ));
      }
    }
    if let Some(t) = self.toasts.layer(size, &theme) {
      layers.push(t);
    }
    if let Some(t) = self.tooltips.layer(Instant::now(), size, &theme) {
      layers.push(t);
    }
    if let Some(menu) = &self.menu {
      layers.push(menu.layer(size, &theme));
    }
    view::stack(layers, size)
  }

  /// Opens the right-click menu at `pos` over a message, a code block or
  /// a text field: Copy, Select all, Copy code block.
  pub fn right_click(&mut self, pos: Vec2) {
    self.tooltips.dismiss();
    if self.modal() || self.screen != Screen::Session {
      return;
    }
    let items = gloomy_core::text_area::context_menu_at(
      &self.ui,
      &mut self.interaction,
      pos,
    );
    self.menu = (!items.is_empty()).then(|| ContextMenu::new(pos, items));
  }

  /// A modal dialog is open (keys and clicks go to it).
  pub fn modal(&self) -> bool {
    self.screen == Screen::Session
      && (self.model.approval().is_some() || self.model.dialog.is_some())
  }

  // Input.

  /// A key press or IME text.
  pub fn input(&mut self, ev: &InputEvent, clip: &mut dyn Clipboard) {
    if let Screen::Choose { .. } = self.screen {
      self.interaction.focused_id = Some(PATH_ID.into());
      handle_input_event(&mut self.ui, &mut self.interaction, ev, clip);
      self.text_events();
      return;
    }
    if self.model.approval().is_some() {
      self.approval_key(ev, clip);
      return;
    }
    if self.model.dialog.is_some() {
      self.dialog_key(ev, clip);
      return;
    }
    if let Some(action) = self.shortcuts.action_for(ev).map(str::to_string) {
      self.shortcut(&action);
      return;
    }
    let used =
      handle_input_event(&mut self.ui, &mut self.interaction, ev, clip);
    if !used && typing(ev) {
      // Typing while a message has focus (after selecting text in it)
      // goes to the composer.
      self.interaction.focused_id = Some(COMPOSER_ID.into());
      self.interaction.text_selections.clear();
      self.interaction.list_selections.clear();
      handle_input_event(&mut self.ui, &mut self.interaction, ev, clip);
    }
    self.text_events();
  }

  fn approval_key(&mut self, ev: &InputEvent, clip: &mut dyn Clipboard) {
    let key = match ev {
      InputEvent::Key { key, mods, .. } if *mods == Modifiers::NONE => {
        Some(key.clone())
      }
      _ => None,
    };
    match self.model.approval_stage {
      ApprovalStage::Choose => {
        let decision = match key {
          Some(Key::Character(c)) => match c.as_str() {
            "y" => Some(Decision::Yes),
            "s" => Some(Decision::Session),
            "p" => Some(Decision::Permanent),
            "n" => Some(Decision::No),
            "d" => Some(Decision::Decline),
            digit => {
              // 1 to 9 pick a choice, where the request has choices.
              if let Ok(n @ 1..=9) = digit.parse::<usize>() {
                self.model.approval_pick(n - 1);
              }
              None
            }
          },
          Some(Key::Escape) => {
            // As Ctrl+C in the terminal: the engine answers `quit`.
            self.model.cancel_turn();
            None
          }
          _ => None,
        };
        if let Some(d) = decision {
          self.decide(d);
        }
      }
      ApprovalStage::ConfirmPermanent => match key {
        Some(Key::Enter) => self.model.approval_confirm(""),
        Some(Key::Character(c)) if c == "y" => self.model.approval_confirm(""),
        Some(Key::Escape) => self.model.approval_back(),
        Some(Key::Character(c)) if c == "n" => self.model.approval_back(),
        _ => {}
      },
      ApprovalStage::Reason => {
        if key == Some(Key::Escape) {
          self.model.approval_back();
          return;
        }
        let Some(o) = self.overlay.as_mut() else {
          return;
        };
        self.interaction.focused_id = Some(REASON_ID.into());
        handle_input_event(o, &mut self.interaction, ev, clip);
        self.text_events();
      }
    }
  }

  fn decide(&mut self, d: Decision) {
    if self.model.approval_choice(d) && d == Decision::Decline {
      self.reason.clear();
      self.interaction.focused_id = Some(REASON_ID.into());
    }
  }

  fn dialog_key(&mut self, ev: &InputEvent, clip: &mut dyn Clipboard) {
    let key = match ev {
      InputEvent::Key { key, mods, .. } if *mods == Modifiers::NONE => {
        Some(key.clone())
      }
      _ => None,
    };
    if key == Some(Key::Escape) {
      if let Some(Dialog::Workspaces(v)) = &self.model.dialog
        && v.stage != WorkspaceStage::List
      {
        // Out of the question, back to the list.
        self.model.workspace_stage(WorkspaceStage::List);
        return;
      }
      if self.model.memory_form().is_some() {
        // Out of the note form, back to the list.
        self.model.memory_cancel_edit();
        return;
      }
      self.model.close_dialog();
      self.interaction.focused_id = Some(COMPOSER_ID.into());
      return;
    }
    match &self.model.dialog {
      Some(Dialog::Models(_)) => match key {
        Some(Key::Up) => self.model.picker_move(-1),
        Some(Key::Down) => self.model.picker_move(1),
        Some(Key::Left) => self.model.picker_effort(-1),
        Some(Key::Right) => self.model.picker_effort(1),
        Some(Key::Enter) => self.model.picker_apply(),
        _ => {}
      },
      Some(Dialog::Sessions { .. }) => {
        let renaming =
          self.interaction.focused_id.as_deref() == Some(RENAME_ID);
        match key {
          Some(Key::Up) if !renaming => self.model.sessions_move(-1),
          Some(Key::Down) if !renaming => self.model.sessions_move(1),
          Some(Key::Enter) if !renaming => self.model.resume(None),
          _ => {
            if let Some(o) = self.overlay.as_mut() {
              self.interaction.focused_id = Some(RENAME_ID.into());
              handle_input_event(o, &mut self.interaction, ev, clip);
              self.text_events();
            }
          }
        }
      }
      Some(Dialog::RenameHelper(_)) => {
        if let Some(o) = self.overlay.as_mut() {
          self.interaction.focused_id = Some(HELPER_NAME_ID.into());
          handle_input_event(o, &mut self.interaction, ev, clip);
          self.text_events();
        }
      }
      Some(Dialog::Memory(_)) if self.model.memory_form().is_some() => {
        self.memory_form_key(ev, clip)
      }
      Some(Dialog::Memory(_)) => match key {
        Some(Key::Up) => self.model.memory_move(-1),
        Some(Key::Down) => self.model.memory_move(1),
        _ => {}
      },
      Some(Dialog::Workspaces(v)) => {
        let typing = matches!(
          v.stage,
          WorkspaceStage::Rename(_) | WorkspaceStage::Resume(_)
        );
        let asking = v.stage != WorkspaceStage::List;
        match key {
          _ if typing => {
            if let Some(o) = self.overlay.as_mut() {
              self.interaction.focused_id = Some(WS_FIELD_ID.into());
              handle_input_event(o, &mut self.interaction, ev, clip);
              self.text_events();
            }
          }
          Some(Key::Enter) if asking => {
            self.model.workspace_confirm("");
          }
          Some(Key::Up) => self.model.workspaces_move(-1),
          Some(Key::Down) => self.model.workspaces_move(1),
          Some(Key::Enter) => {
            self.model.workspace_watch();
          }
          _ => {}
        }
      }
      Some(Dialog::ConfirmDrop(_)) => {
        if key == Some(Key::Enter) {
          self.model.helper_drop_confirmed();
        }
      }
      None => {}
    }
  }

  fn shortcut(&mut self, action: &str) {
    match action {
      "escape" => {
        if self.menu.take().is_some() {
          return;
        }
        if !self.model.cancel_turn() {
          self.interaction.text_selections.clear();
          self.interaction.focused_id = Some(COMPOSER_ID.into());
        }
      }
      "models" => self.model.open_models(),
      "sessions" => {
        self.rename.clear();
        self.interaction.focused_id = None;
        self.model.open_sessions();
      }
      "new" => self.model.new_session(),
      "memory" => self.model.open_memory(),
      "workspaces" => self.model.open_workspaces(),
      "mode" => self.model.cycle_mode(),
      "next-tab" => self.model.cycle_tab(true),
      "prev-tab" => self.model.cycle_tab(false),
      _ => {}
    }
  }

  /// Applies the text fields' changes and submits.
  fn text_events(&mut self) {
    for e in self.interaction.drain_text_events() {
      match e {
        TextEvent::Changed { id, text } => match id.as_str() {
          COMPOSER_ID => self.composer = text,
          REASON_ID => self.reason = text,
          RENAME_ID => self.rename = text,
          MEM_NAME_ID => self.mem_name = text,
          WS_FIELD_ID => self.ws_text = text,
          MEM_DESC_ID => self.mem_desc = text,
          MEM_BODY_ID => self.mem_body = text,
          HELPER_NAME_ID => self.helper_name = text,
          PATH_ID => self.path_input = text,
          _ => {}
        },
        TextEvent::Submitted { id, text } => match id.as_str() {
          COMPOSER_ID => self.send(text),
          REASON_ID => {
            self.reason.clear();
            self.model.approval_confirm(&text);
          }
          RENAME_ID => {
            self.rename.clear();
            self.model.rename(&text);
          }
          HELPER_NAME_ID => {
            if self.model.helper_rename(&text) {
              self.helper_name.clear();
            }
          }
          WS_FIELD_ID => {
            if self.model.workspace_confirm(&text) {
              self.ws_text.clear();
            }
          }
          MEM_NAME_ID => {
            self.mem_name = text;
            self.interaction.focused_id = Some(MEM_DESC_ID.into());
          }
          MEM_DESC_ID => {
            self.mem_desc = text;
            self.interaction.focused_id = Some(MEM_BODY_ID.into());
          }
          MEM_BODY_ID => {
            self.mem_body = text;
            self.save_note();
          }
          PATH_ID => self.open(Path::new(text.trim())),
          _ => {}
        },
      }
    }
  }

  fn send(&mut self, text: String) {
    if self.model.submit(&text) {
      self.composer.clear();
    } else {
      // Not sent (empty, or not connected): keep it.
      self.composer = text;
    }
  }

  /// Keys of the memory dialog's note form: Tab moves between the
  /// fields, the rest goes to the focused one.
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
    if let Some(o) = self.overlay.as_mut() {
      handle_input_event(o, &mut self.interaction, ev, clip);
      self.text_events();
    }
  }

  /// Asks before a workspace action: a confirmation for drop and prune,
  /// a text for rename and resume.
  fn workspace_ask(&mut self, verb: &str) {
    let Some(Dialog::Workspaces(v)) = &self.model.dialog else {
      return;
    };
    let Some(w) = v.selected() else {
      if verb == "ws-prune" {
        self.model.workspace_stage(WorkspaceStage::ConfirmPrune);
      }
      return;
    };
    let name = w.name.clone();
    let short = w.display_name().to_string();
    let stage = match verb {
      "ws-drop" => WorkspaceStage::ConfirmDrop(name),
      "ws-prune" => WorkspaceStage::ConfirmPrune,
      "ws-rename" => {
        self.ws_text = short;
        WorkspaceStage::Rename(name)
      }
      _ => {
        self.ws_text.clear();
        WorkspaceStage::Resume(name)
      }
    };
    if matches!(stage, WorkspaceStage::Rename(_) | WorkspaceStage::Resume(_)) {
      self.interaction.focused_id = Some(WS_FIELD_ID.into());
    }
    self.model.workspace_stage(stage);
  }

  /// Seconds since 1970, for ages.
  pub fn now_secs(&self) -> i64 {
    self.now_override.unwrap_or_else(|| {
      std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
    })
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

  /// Asks the glue to start chook in `dir`, if it is a folder.
  pub fn open(&mut self, dir: &Path) {
    let dir = expand_home(dir);
    if dir.is_dir() {
      self.open_request = Some(dir);
    } else if let Screen::Choose { error, .. } = &mut self.screen {
      *error = Some(format!("not a folder: {}", dir.display()));
    }
  }

  /// A click on something that reported `action`. Returns whether it
  /// was used.
  pub fn click(&mut self, action: &str) -> bool {
    if self.toasts.handle_action(action) {
      return true;
    }
    let shown_helper = match &self.model.tab {
      Tab::Helper(n) => Some(n.clone()),
      Tab::Main => None,
    };
    let (verb, arg) = action.split_once(':').unwrap_or((action, ""));
    match (verb, arg) {
      ("modal", "scrim") => {
        if self.model.approval().is_none() {
          self.model.close_dialog();
        }
      }
      ("modal", "card") => {}
      ("send", _) => {
        let text = self.composer.clone();
        self.send(text);
      }
      ("cancel", _) => {
        self.model.cancel_turn();
      }
      ("models", _)
      | ("sessions", _)
      | ("new", _)
      | ("memory", _)
      | ("workspaces", _) => self.shortcut(verb),
      ("ws", i) => self.model.workspaces_select(arg_index(i)),
      ("ws-watch", _) => {
        self.model.workspace_watch();
      }
      ("ws-merge", _) => self.model.workspace_merge(),
      ("ws-drop", _)
      | ("ws-rename", _)
      | ("ws-resume", _)
      | ("ws-prune", _) => self.workspace_ask(verb),
      ("ws-back", _) => self.model.workspace_stage(WorkspaceStage::List),
      ("ws-confirm", _) => {
        let text = self.ws_text.clone();
        if self.model.workspace_confirm(&text) {
          self.ws_text.clear();
        }
      }
      ("mem", i) => self.model.memory_select(arg_index(i)),
      ("mem-forget", _) => self.model.memory_forget(),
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
      ("status", what) => match what {
        "model" | "effort" => self.model.open_models(),
        "mode" => self.model.cycle_mode(),
        "notes" => self.model.open_memory(),
        // The others only explain themselves in a tooltip.
        _ => {}
      },
      ("mem-project", _) => self
        .model
        .memory_promote(chook_protocol::MemoryRegionKind::Project),
      ("mem-global", _) => self
        .model
        .memory_promote(chook_protocol::MemoryRegionKind::Global),
      ("choice", i) => {
        self.model.approval_pick(arg_index(i));
      }
      ("pick", i) => {
        let i: usize = arg_index(i);
        let again = matches!(
          &self.model.dialog,
          Some(Dialog::Models(p)) if p.selected == i
        );
        if again {
          self.model.picker_apply();
        } else {
          self.model.picker_select(i);
        }
      }
      ("effort", e) => {
        if let Some(e) = parse_effort(e) {
          self.model.picker_set_effort(e);
        }
      }
      ("mode", m) => {
        if let Some(m) = MODES.iter().find(|x| view_mode(**x) == m) {
          self.model.set_mode(*m);
        }
      }
      ("apply-model", _) => self.model.picker_apply(),
      ("close-dialog", _) => self.model.close_dialog(),
      ("resume", "") => self.model.resume(None),
      ("resume", i) => {
        let i = arg_index(i);
        let again = matches!(
          &self.model.dialog,
          Some(Dialog::Sessions { selected, .. }) if *selected == i
        );
        if again {
          self.model.resume(None);
        } else if let Some(Dialog::Sessions { selected, .. }) =
          &mut self.model.dialog
        {
          *selected = i;
        }
      }
      ("rename", _) => {
        let name = std::mem::take(&mut self.rename);
        self.model.rename(&name);
      }
      ("approve", "confirm") => {
        let reason = std::mem::take(&mut self.reason);
        self.model.approval_confirm(&reason);
      }
      ("approve", "back") => self.model.approval_back(),
      ("approve", letter) => {
        let d: Option<Decision> =
          serde_json::from_value(serde_json::json!(letter)).ok();
        if let Some(d) = d {
          self.decide(d);
        }
      }
      ("helper", what) => {
        let Some(name) = shown_helper else {
          return false;
        };
        match what {
          "cancel" => self.model.helper_cancel(&name),
          "merge" => self.model.helper_merge(&name),
          "drop" => self.model.helper_drop(&name),
          "rename" => {
            self.helper_name = name.clone();
            self.interaction.focused_id = Some(HELPER_NAME_ID.into());
            self.model.helper_rename_open(&name);
          }
          _ => return false,
        }
      }
      ("drop", "confirm") => self.model.helper_drop_confirmed(),
      ("rename-helper", _) => {
        let name = self.helper_name.clone();
        if self.model.helper_rename(&name) {
          self.helper_name.clear();
        }
      }
      ("drop", "keep") => self.model.close_dialog(),
      ("reasoning", id) => {
        if let Ok(id) = id.parse() {
          self.model.shown_mut().toggle_reasoning(id);
        }
      }
      ("choose", _) => self.close_request = true,
      ("reopen", _) => self.open_request = self.dir.clone(),
      ("recent", i) => {
        let dir = match &self.screen {
          Screen::Choose { recent, .. } => recent.get(arg_index(i)).cloned(),
          Screen::Session => None,
        };
        if let Some(d) = dir {
          self.open(&d);
        }
      }
      ("open-path", _) => {
        let p = PathBuf::from(self.path_input.trim());
        self.open(&p);
      }
      _ => {
        if let Some((_, TabBarAction::Select(i))) =
          tab_bar::parse_action(action)
        {
          self.model.select_tab(i);
          return true;
        }
        if action == jump_action(LIST_ID) {
          if let Some(Widget::VirtualList { state, .. }) =
            find_list_mut(&mut self.ui, LIST_ID)
          {
            state.jump_to_latest();
          }
          return true;
        }
        return false;
      }
    }
    true
  }

  /// The action under `pos`: the overlay first, then (without a modal)
  /// the main tree.
  pub fn hit(&self, pos: Vec2) -> Option<String> {
    let over = self
      .overlay
      .as_ref()
      .and_then(|o| hit_test(o, pos, Some(&self.interaction)))
      .map(|h| h.action);
    if over.is_some() || self.modal() {
      return over;
    }
    hit_test(&self.ui, pos, Some(&self.interaction)).map(|h| h.action)
  }

  fn pointer_tree(&mut self) -> Option<&mut Widget> {
    if self.modal() {
      self.overlay.as_mut()
    } else {
      Some(&mut self.ui)
    }
  }

  pub fn pointer_move(&mut self, pos: Vec2) {
    self.interaction.update_mouse(pos);
    let hit = self.hit(pos);
    self.tooltips.hover(hit.as_deref(), pos, Instant::now());
    self.interaction.hovered_action = hit;
    let modal = self.modal();
    let tree = if modal {
      self.overlay.as_ref()
    } else {
      Some(&self.ui)
    };
    if let Some(t) = tree {
      handle_pointer_event(
        t,
        &mut self.interaction,
        PointerEvent::Move { pos },
      );
    }
  }

  /// The primary button went down at `pos`.
  pub fn pointer_down(
    &mut self,
    pos: Vec2,
    mods: Modifiers,
    time_ms: u64,
    clip: &mut dyn Clipboard,
  ) {
    self.interaction.update_mouse(pos);
    self.interaction.set_pressed(true);
    self.tooltips.dismiss();
    if let Some(menu) = self.menu.take() {
      // Any click closes the menu; an entry also runs.
      let action = self.hit(pos).unwrap_or_else(|| MENU_DISMISS_ACTION.into());
      gloomy_core::text_area::handle_context_action(
        &mut self.ui,
        &mut self.interaction,
        &action,
        menu.pos,
        clip,
      );
      return;
    }
    if let Some(action) = self.hit(pos)
      && self.click(&action)
    {
      return;
    }
    let modal = self.modal();
    let tree = if modal {
      self.overlay.as_ref()
    } else {
      Some(&self.ui)
    };
    if let Some(t) = tree {
      handle_pointer_event(
        t,
        &mut self.interaction,
        PointerEvent::Down { pos, mods, time_ms },
      );
    }
  }

  pub fn pointer_up(&mut self, pos: Vec2) {
    self.interaction.set_pressed(false);
    let modal = self.modal();
    let tree = if modal {
      self.overlay.as_ref()
    } else {
      Some(&self.ui)
    };
    if let Some(t) = tree {
      handle_pointer_event(t, &mut self.interaction, PointerEvent::Up { pos });
    }
  }

  /// The wheel at `pos`; positive `dy` scrolls towards the end.
  pub fn scroll(&mut self, pos: Vec2, dy: f32) {
    let mut interaction = std::mem::take(&mut self.interaction);
    if let Some(t) = self.pointer_tree() {
      scroll_at(t, &mut interaction, pos, Vec2::new(0.0, dy));
    }
    self.interaction = interaction;
  }

  /// The transcript of the tab on show.
  pub fn shown(&self) -> &Transcript {
    self.model.shown()
  }
}

/// The tooltips of the buttons that are always there.
fn static_tooltips() -> Tooltips {
  let mut t = Tooltips::new();
  for (action, text) in [
    ("send", "Send the message (**Enter**)"),
    ("cancel", "Stop the answer (**Esc**)"),
    ("models", "Model, effort and mode (**Ctrl+M**)"),
    (
      "sessions",
      "Saved conversations: resume, rename (**Ctrl+O**)",
    ),
    (
      "new",
      "A new conversation; this one stays saved (**Ctrl+N**)",
    ),
    ("memory", "What chook remembers (**Ctrl+Shift+M**)"),
    ("helper:cancel", "Stop this helper; its work so far is kept"),
    (
      "helper:merge",
      "Bring this helper's changes into the project",
    ),
    ("helper:drop", "Delete this helper's workspace"),
    ("helper:rename", "Give this helper another short name"),
    ("approve:y", "Yes, this once"),
    ("approve:s", "Yes, and to every such call for the session"),
    ("approve:p", "Yes, and add a permanent rule (asks first)"),
    ("approve:n", "No"),
    ("approve:d", "No, and tell the model why"),
    ("mem-new", "Write a note chook keeps"),
    (
      "workspaces",
      "Helper workspaces: watch, merge, drop (**Ctrl+Shift+W**)",
    ),
    ("ws-watch", "Show this helper's tab"),
    (
      "ws-merge",
      "Bring its changes into your repositories (asks first)",
    ),
    (
      "ws-resume",
      "Give the finished helper another task in its workspace",
    ),
    ("ws-rename", "Give the workspace another short name"),
    ("ws-drop", "Delete the workspace's folder (asks first)"),
    ("ws-prune", "Delete every merged workspace (asks first)"),
    ("mem-edit", "Change this note"),
    ("mem-forget", "Delete this note"),
    ("mem-project", "Keep this note for the whole project"),
    ("mem-global", "Keep this note for every project"),
  ] {
    t.set(action, text);
  }
  t
}

/// Brings the cards of `cache` up to date with `t`: new entries get
/// cards, changed ones are rebuilt keeping their Markdown caches (so a
/// streaming answer is parsed incrementally), removed ones go.
fn sync(cache: &mut ListCache, t: &Transcript, theme: &Theme) {
  let old_keys = std::mem::take(&mut cache.keys);
  let mut old: Vec<Option<Widget>> = std::mem::take(&mut cache.items)
    .into_iter()
    .map(Some)
    .collect();
  let at: HashMap<u64, usize> = old_keys
    .iter()
    .enumerate()
    .map(|(i, (id, _))| (*id, i))
    .collect();
  let mut kept = 0;
  let mut changed = Vec::new();
  for (i, item) in t.items().iter().enumerate() {
    let prev = at.get(&item.id).copied();
    let widget = match prev {
      Some(j) if old_keys[j].1 == item.rev => {
        kept += 1;
        old[j]
          .take()
          .unwrap_or_else(|| view::entry_widget(item, theme))
      }
      Some(j) => {
        kept += 1;
        changed.push(i);
        let mut new = view::entry_widget(item, theme);
        if let Some(o) = old[j].take() {
          keep_markdown(o, &mut new);
        }
        new
      }
      None => view::entry_widget(item, theme),
    };
    cache.items.push(widget);
    cache.keys.push((item.id, item.rev));
  }
  if kept < old_keys.len() {
    // Cards went away: the cached heights no longer line up.
    cache.state.invalidate_all();
  } else {
    for i in changed {
      cache.state.invalidate(i);
    }
  }
}

/// Moves the Markdown widgets of `old` into `new` where their ids
/// match, with `new`'s text and style: gloomy then re-parses only what
/// was appended.
fn keep_markdown(old: Widget, new: &mut Widget) {
  let mut by_id = HashMap::new();
  collect_markdown(old, &mut by_id);
  if !by_id.is_empty() {
    replace_markdown(new, &mut by_id);
  }
}

fn collect_markdown(w: Widget, out: &mut HashMap<String, Widget>) {
  match w {
    Widget::Markdown {
      id: Some(ref id), ..
    } => {
      out.insert(id.clone(), w);
    }
    Widget::Container { children, .. } => {
      for c in children {
        collect_markdown(c, out);
      }
    }
    _ => {}
  }
}

fn replace_markdown(w: &mut Widget, old: &mut HashMap<String, Widget>) {
  match w {
    Widget::Markdown {
      id: Some(id),
      source,
      style,
      ..
    } => {
      if let Some(mut o) = old.remove(id.as_str()) {
        if let Widget::Markdown {
          source: os,
          style: ost,
          ..
        } = &mut o
        {
          *os = std::mem::take(source);
          if ost != style {
            *ost = style.clone();
          }
        }
        *w = o;
      }
    }
    Widget::Container { children, .. } => {
      for c in children {
        replace_markdown(c, old);
      }
    }
    _ => {}
  }
}

/// True for key presses that type text.
fn typing(ev: &InputEvent) -> bool {
  match ev {
    InputEvent::Text(_) => true,
    InputEvent::Key {
      text: Some(_),
      mods,
      ..
    } => !mods.command() && !mods.alt,
    _ => false,
  }
}

fn arg_index(s: &str) -> usize {
  s.parse().unwrap_or(usize::MAX)
}

fn parse_effort(s: &str) -> Option<Effort> {
  serde_json::from_value(serde_json::json!(s)).ok()
}

fn view_mode(m: Mode) -> &'static str {
  crate::model::mode_name(m)
}

/// `~/x` as a path in the home folder.
fn expand_home(p: &Path) -> PathBuf {
  match p.strip_prefix("~") {
    Ok(rest) => dirs::home_dir()
      .map(|h| h.join(rest))
      .unwrap_or_else(|| p.to_path_buf()),
    Err(_) => p.to_path_buf(),
  }
}

#[cfg(test)]
mod tests;
