//! The app between the model and the window: it keeps the widget trees
//! and what must survive rebuilding them (the lists' cards and scroll
//! positions, the text fields, the animations), turns keys, clicks and
//! the wheel into model calls, and turns notices into toasts.
//!
//! It owns no process and no window, so tests drive it headlessly with
//! scripted protocol lines; the window glue (`main.rs`) owns the
//! connection and sends what the model puts in its outbox.
//!
//! Choices are made inline: an approval is a card in the transcript of
//! its tab, the model, effort, mode and conversations open as popovers
//! next to what opened them, the memory and the workspaces as a panel
//! beside the transcript, and a helper's new name in its header. Only
//! dropping a helper asks in a modal dialog.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use chook_protocol::{Decision, Effort, Mode, NoticeKind, Request};
use gloomy_core::animation::{Animator, Easing, Effect};
use gloomy_core::clipboard::Clipboard;
use gloomy_core::input::{InputEvent, Key, Modifiers, Shortcuts};
use gloomy_core::overlay::{
  self, ContextMenu, MENU_DISMISS_ACTION, POPOVER_CARD_ACTION,
  POPOVER_DISMISS_ACTION, ToastKind, ToastQueue, Tooltips,
};
use gloomy_core::tab_bar::{self, TabBarAction};
use gloomy_core::text_area::{
  PointerEvent, TextEvent, absolute_bounds, handle_input_event,
  handle_pointer_event, scroll_at,
};
use gloomy_core::virtual_list::{find_list_mut, jump_action};
use gloomy_core::{
  Icon as ui_icon, InteractionState, Theme, Vec2, VirtualListState, Widget,
  compute_layout, hit_test,
};

use crate::model::{
  ApprovalStage, Dialog, Incoming, MODES, Model, Tab, WorkspaceStage,
};
use crate::motion;
use crate::transcript::{Entry, Transcript};
use crate::view::{
  self, APPROVAL_ID, COMPOSER_ID, HELPER_NAME_ID, LIST_ID, MEM_BODY_ID,
  MEM_DESC_ID, MEM_NAME_ID, PATH_ID, REASON_ID, RENAME_ID, STATUS_ID,
  WS_FIELD_ID,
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
  /// The list on show ends with the "working" row, which is not an
  /// entry.
  working: bool,
}

/// Revision that no entry has: the card is rebuilt at the next sync.
const STALE: u64 = u64::MAX;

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
  /// The overlay layer (popovers, dialogs, toasts), as last built.
  pub overlay: Option<Widget>,
  pub interaction: InteractionState,
  pub toasts: ToastQueue,
  shortcuts: Shortcuts,
  lists: HashMap<Tab, ListCache>,
  /// The tab whose list is in `ui`.
  list_tab: Option<Tab>,
  /// The text fields' values.
  pub composer: String,
  pub reason: String,
  pub rename: String,
  pub helper_name: String,
  pub path_input: String,
  /// The note form's fields in the memory panel.
  pub mem_name: String,
  pub mem_desc: String,
  pub mem_body: String,
  /// The workspace panel's text field (a new name, a message).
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
  /// The animations. Views read them while building, hence the cell.
  pub anim: RefCell<Animator>,
  /// Fades and moves the views asked for while building, put into
  /// `interaction.effects` afterwards.
  effects: RefCell<Vec<(String, Effect)>>,
  /// The status line's pieces with actions: action, x and width in the
  /// line, recorded while building it (popovers open next to them).
  pub(crate) status_spots: RefCell<Vec<(String, f32, f32)>>,
  /// What the open popover is anchored to: a status line action
  /// (`status:model`) or a header button's action (`sessions`).
  popover_anchor: Option<String>,
  /// The approval on show when last looked: its request id and helper.
  asked: Option<(u64, Option<String>)>,
  /// The card of the approval on show: its tab and entry id.
  active_card: Option<(Tab, u64)>,
  /// Approvals whose diff is unfolded, by tab and entry id.
  pub(crate) unfolded: HashSet<(Tab, u64)>,
  /// The tab shown at the last rebuild, for the tab change animation.
  last_tab: Tab,
  /// The direction of the last tab change: 1 to the right, -1 left.
  tab_direction: f32,
  /// Seconds the clock showed when the running turn began.
  turn_started: Option<f64>,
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
    let anim = Animator::new();
    let mut toasts = ToastQueue::new();
    // Clear of the composer and the status line.
    toasts.margin = Vec2::new(20.0, 120.0);
    toasts.animate = !anim.reduced_motion();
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
      anim: RefCell::new(anim),
      effects: RefCell::new(Vec::new()),
      status_spots: RefCell::new(Vec::new()),
      popover_anchor: None,
      asked: None,
      active_card: None,
      unfolded: HashSet::new(),
      last_tab: Tab::Main,
      tab_direction: 1.0,
      turn_started: None,
    }
  }

  /// Switches animations off (or on again): every motion jumps to its
  /// end and loops stand still.
  pub fn set_reduced_motion(&mut self, reduced: bool) {
    self.anim.get_mut().set_reduced_motion(reduced);
    self.toasts.animate = !reduced;
  }

  /// Starts over with a fresh model for `dir`.
  pub fn start_session(&mut self, dir: &Path) {
    self.screen = Screen::Session;
    self.model = Model::new();
    self.dir = Some(dir.to_path_buf());
    self.lists.clear();
    self.list_tab = None;
    self.ui = Widget::container();
    self.overlay = None;
    self.interaction = InteractionState::default();
    self.interaction.focused_id = Some(COMPOSER_ID.into());
    self.asked = None;
    self.active_card = None;
    self.popover_anchor = None;
  }

  /// Back to the folder choice, with `error` if starting failed.
  pub fn back_to_choice(
    &mut self,
    recent: Vec<PathBuf>,
    error: Option<String>,
  ) {
    let size = self.size;
    let reduced = self.anim.get_mut().reduced_motion();
    *self = App::choose(size, recent);
    self.set_reduced_motion(reduced);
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
      let (k, secs, icon) = match kind {
        NoticeKind::Note => (ToastKind::Info, 4.0, ui_icon::Info),
        NoticeKind::Approval => (ToastKind::Success, 4.0, ui_icon::ShieldCheck),
        NoticeKind::Warning => {
          (ToastKind::Warning, 7.0, ui_icon::TriangleAlert)
        }
        NoticeKind::Error => (ToastKind::Error, 10.0, ui_icon::OctagonAlert),
      };
      self.toasts.push(format!("{icon}  {text}"), k, secs);
    }
    if let Some(text) = self.model.composer_refill.take() {
      self.composer = text;
    }
    self.sync_asked();
  }

  /// A new question takes the keys (y, s, p, n and d answer it); when
  /// the last one is answered they go back to the composer.
  fn sync_asked(&mut self) {
    let asked = self
      .model
      .approvals
      .front()
      .map(|a| (a.req.id, a.helper.clone()));
    if asked != self.asked {
      self.asked = asked.clone();
      if asked.is_some() {
        self.interaction.focused_id = Some(APPROVAL_ID.into());
      } else if self.focus_is(APPROVAL_ID) || self.focus_is(REASON_ID) {
        self.interaction.focused_id = Some(COMPOSER_ID.into());
      }
    }
    if self.model.approval_stage == ApprovalStage::Reason {
      self.interaction.focused_id = Some(REASON_ID.into());
    }
  }

  /// Advances time by `dt` seconds and rebuilds the trees for `size`.
  /// Returns true while something moves (eased scrolling, an animation)
  /// and needs the next frame.
  pub fn frame(&mut self, size: Vec2, dt: f32) -> bool {
    self.size = size;
    self.anim.get_mut().tick(dt);
    self.toasts.tick(dt);
    let mut moving = gloomy_core::tick(&mut self.ui, dt);
    if let Some(o) = &mut self.overlay {
      moving |= gloomy_core::tick(o, dt);
    }
    self.rebuild();
    moving || self.anim.get_mut().is_animating() || self.toasts.is_animating()
  }

  /// Ends every animation where it is going and rebuilds: what a
  /// snapshot shows.
  pub fn settle(&mut self) {
    self.anim.get_mut().settle();
    self.toasts.settle();
    self.rebuild();
  }

  /// Seconds until the next toast goes away, if one is shown.
  pub fn next_expiry(&self) -> Option<f32> {
    self.toasts.next_expiry()
  }

  /// Seconds until a stepped animation (the chick) shows its next pose.
  pub fn next_pose(&self) -> Option<f32> {
    self.anim.borrow().next_change()
  }

  // Helpers for the views.

  /// The value of the tween `id` going to `target` in `secs` seconds.
  pub(crate) fn tween(&self, id: &str, target: f32, secs: f32) -> f32 {
    self
      .anim
      .borrow_mut()
      .tween(id, target, secs, Easing::OutCubic)
  }

  /// As [`tween`](Self::tween), but a new `id` starts at `from`.
  pub(crate) fn tween_from(
    &self,
    id: &str,
    from: f32,
    target: f32,
    secs: f32,
  ) -> f32 {
    self
      .anim
      .borrow_mut()
      .tween_from(id, from, target, secs, Easing::OutCubic)
  }

  /// The hover fade of what reports `action`, from 0 to 1.
  pub(crate) fn hover(&self, action: &str) -> f32 {
    let on = self.interaction.hovered_action.as_deref() == Some(action);
    self.tween(&format!("hover:{action}"), on as u8 as f32, motion::HOVER)
  }

  /// The pose of a stepped loop: the chick, the shimmer.
  pub(crate) fn step(&self) -> usize {
    self
      .anim
      .borrow_mut()
      .steps(motion::STEPS_PER_SEC, usize::MAX / 2)
  }

  /// Seconds since the running turn began.
  pub(crate) fn turn_secs(&self) -> f64 {
    let now = self.anim.borrow().now();
    self.turn_started.map_or(0.0, |t| now - t)
  }

  /// Fades or moves the container `id` in this frame.
  pub(crate) fn effect(&self, id: &str, effect: Effect) {
    if !effect.is_identity() {
      self.effects.borrow_mut().push((id.to_string(), effect));
    }
  }

  /// The direction of the last tab change: 1 to the right, -1 left.
  pub(crate) fn tab_direction(&self) -> f32 {
    self.tab_direction
  }

  /// Whether reduced motion is on.
  pub fn reduced_motion(&self) -> bool {
    self.anim.borrow().reduced_motion()
  }

  fn focus_is(&self, id: &str) -> bool {
    self.interaction.focused_id.as_deref() == Some(id)
  }

  /// The approval card has the keys.
  pub fn approval_focused(&self) -> bool {
    self.model.approval().is_some()
      && (self.focus_is(APPROVAL_ID)
        || self.interaction.focused_id.is_none()
        || self.model.approval_stage != ApprovalStage::Choose)
  }

  /// Rebuilds both trees from the state and lays them out.
  pub fn rebuild(&mut self) {
    self.harvest();
    self.track_motion();
    self.effects.get_mut().clear();
    for piece in view::status_pieces(&self.model, &self.theme) {
      if let (Some(action), Some(tip)) = (piece.action, piece.tip) {
        self.tooltips.set(action, tip);
      }
    }
    self.ui = match self.screen {
      Screen::Choose { .. } => view::chooser(self),
      Screen::Session => {
        let list = self.transcript();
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
    self.interaction.effects = self.effects.get_mut().drain(..).collect();
  }

  /// Notices what moves: a tab change, a turn starting.
  fn track_motion(&mut self) {
    let tab = self.model.tab.clone();
    if tab != self.last_tab {
      let index = |t: &Tab| match t {
        Tab::Main => 0,
        Tab::Helper(n) => {
          self
            .model
            .helpers
            .iter()
            .position(|h| &h.name == n)
            .unwrap_or(0)
            + 1
        }
      };
      self.tab_direction = if index(&tab) >= index(&self.last_tab) {
        1.0
      } else {
        -1.0
      };
      self.anim.get_mut().start(
        "tab-switch",
        0.0,
        1.0,
        motion::TAB_SWITCH,
        Easing::OutCubic,
      );
      self.last_tab = tab;
    }
    let busy = self.shown_busy();
    let now = self.anim.get_mut().now();
    match (busy, self.turn_started) {
      (true, None) => self.turn_started = Some(now),
      (false, Some(_)) => self.turn_started = None,
      _ => {}
    }
  }

  /// The tab on show is at work: the main session's turn, or the
  /// helper of the tab.
  pub fn shown_busy(&self) -> bool {
    match &self.model.tab {
      Tab::Main => self.model.busy(),
      Tab::Helper(n) => self.model.helper(n).is_some_and(|h| h.active()),
    }
  }

  /// The transcript list (or the splash) of the tab on show, with the
  /// card of the approval on show and the "working" row.
  fn transcript(&mut self) -> Widget {
    let tab = self.model.tab.clone();
    let mut cache = self.lists.remove(&tab).unwrap_or_default();
    // The card that showed the approval before is built afresh, as an
    // answered line.
    let active = self.active_entry(&tab);
    if let Some((t, id)) = self.active_card.clone()
      && t == tab
      && active != Some(id)
      && let Some(k) = cache.keys.iter_mut().find(|k| k.0 == id)
    {
      k.1 = STALE;
    }
    sync(&mut cache, self.model.shown(), &self.theme);
    let splash =
      tab == Tab::Main && !self.model.main.has_messages() && active.is_none();
    if splash {
      self.lists.insert(tab, cache);
      self.list_tab = None;
      return view::splash(self);
    }
    let mut items = std::mem::take(&mut cache.items);
    if let Some(id) = active
      && let Some(i) = cache.keys.iter().position(|k| k.0 == id)
      && let Some(asked) = self.model.approvals.front().cloned()
    {
      items[i] = view::approval_card(self, &tab, id, &asked);
      cache.state.invalidate(i);
      // Built anew every frame: not kept as the entry's card.
      cache.keys[i].1 = STALE;
      self.active_card = Some((tab.clone(), id));
    } else if self.active_card.as_ref().is_some_and(|(t, _)| *t == tab) {
      self.active_card = None;
    }
    let working = self.shown_busy() && active.is_none();
    if working {
      items.push(view::working_row(self));
      cache.state.invalidate(items.len() - 1);
    } else if cache.working {
      cache.state.invalidate(items.len());
    }
    let mut list = view::transcript_list(items, &self.theme);
    if let Widget::VirtualList { state, .. } = &mut list {
      *state = std::mem::take(&mut cache.state);
    }
    cache.working = working;
    self.lists.insert(tab.clone(), cache);
    self.list_tab = Some(tab);
    list
  }

  /// The entry id of the card of the approval on show, if it is in
  /// `tab`'s transcript.
  fn active_entry(&self, tab: &Tab) -> Option<u64> {
    if self.model.approval_tab() != Some(tab) {
      return None;
    }
    let req = self.model.approval()?;
    self
      .model
      .shown()
      .items()
      .iter()
      .rev()
      .find(|i| {
        matches!(&i.entry, Entry::Approval { id, decision: None, .. }
                 if *id == req.id)
      })
      .map(|i| i.id)
  }

  /// Moves the lists' cards and scroll state out of the old tree.
  fn harvest(&mut self) {
    if let Some(tab) = self.list_tab.take()
      && let Some(Widget::VirtualList { items, state, .. }) =
        find_list_mut(&mut self.ui, LIST_ID)
    {
      let cache = self.lists.entry(tab).or_default();
      cache.items = std::mem::take(items);
      if cache.working {
        cache.items.pop();
      }
      cache.state = std::mem::take(state);
    }
  }

  /// Window rectangle (top-left, size) of the thing `anchor` names: a
  /// status line piece (`status:model`) or a header button.
  fn anchor_rect(&self, anchor: &str) -> Option<(Vec2, Vec2)> {
    if anchor.starts_with("status:") {
      let line = absolute_bounds(&self.ui, &self.interaction, STATUS_ID)?;
      let spots = self.status_spots.borrow();
      let (_, x, w) = spots.iter().find(|s| s.0 == anchor)?;
      return Some((
        Vec2::new(line.x + x - 3.0, line.y),
        Vec2::new(w + 6.0, line.height),
      ));
    }
    let b = absolute_bounds(&self.ui, &self.interaction, &view::hdr(anchor))?;
    Some((Vec2::new(b.x, b.y), Vec2::new(b.width, b.height)))
  }

  fn build_overlay(&mut self) -> Option<Widget> {
    let size = self.size;
    let theme = self.theme.clone();
    let mut layers = Vec::new();
    if let Some(Dialog::ConfirmDrop(name)) = &self.model.dialog {
      let body = view::confirm(
        &format!("{}  Drop “{name}”?", ui_icon::Trash2),
        "Its workspace and everything in it that was not merged is \
         deleted. This cannot be undone.",
        &[("Keep", "drop:keep"), ("Drop", "drop:confirm")],
        &theme,
      );
      layers.push(overlay::modal_layer(
        body,
        size,
        &view::modal_style(&theme, 440.0),
      ));
    } else if let Some((body, width, placement)) = view::popover(self) {
      let fallback = match &self.model.dialog {
        Some(Dialog::Sessions { .. }) => "sessions",
        Some(Dialog::Effort) => "status:effort",
        Some(Dialog::Mode { .. }) => "status:mode",
        _ => "status:model",
      };
      let anchor = self.popover_anchor.as_deref().unwrap_or(fallback);
      let rect = self
        .anchor_rect(anchor)
        .or_else(|| self.anchor_rect(fallback))
        .unwrap_or((Vec2::new(16.0, size.y - 30.0), Vec2::new(80.0, 20.0)));
      let mut style = overlay::PopoverStyle::from_theme(&theme);
      style.width = width;
      style.id = view::POPOVER_ID.into();
      let placement = if anchor.starts_with("status:") {
        overlay::Placement::Above
      } else {
        placement
      };
      // The card fades in and slides from its anchor.
      let shown = self.tween_from("popover-in", 0.0, 1.0, motion::POP);
      let away = if placement == overlay::Placement::Above {
        8.0
      } else {
        -8.0
      };
      self.effect(
        view::POPOVER_ID,
        Effect::fade(shown).shifted(0.0, (1.0 - shown) * away),
      );
      layers.push(overlay::popover_layer(body, rect, placement, size, &style));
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
    let mut items = gloomy_core::text_area::context_menu_at(
      &self.ui,
      &mut self.interaction,
      pos,
    );
    for item in &mut items {
      use gloomy_core::text_area::{
        COPY_ACTION, COPY_CODE_ACTION, SELECT_ALL_ACTION,
      };
      let icon = match item.action.as_str() {
        COPY_ACTION => ui_icon::Copy,
        SELECT_ALL_ACTION => ui_icon::ListChecks,
        COPY_CODE_ACTION => ui_icon::Terminal,
        _ => continue,
      };
      item.label = format!("{icon}  {}", item.label);
    }
    self.menu = (!items.is_empty()).then(|| ContextMenu::new(pos, items));
  }

  /// A modal dialog is open (keys and clicks go to it). Only the
  /// confirmation of a drop is modal.
  pub fn modal(&self) -> bool {
    self.screen == Screen::Session
      && matches!(self.model.dialog, Some(Dialog::ConfirmDrop(_)))
  }

  /// A popover is open: the model, effort, mode or conversations.
  pub fn popover_open(&self) -> bool {
    self.screen == Screen::Session
      && matches!(
        self.model.dialog,
        Some(
          Dialog::Models(_)
            | Dialog::Effort
            | Dialog::Mode { .. }
            | Dialog::Sessions { .. }
        )
      )
  }

  /// The side panel is open: the memory or the workspaces.
  pub fn panel_open(&self) -> bool {
    self.screen == Screen::Session
      && matches!(
        self.model.dialog,
        Some(Dialog::Memory(_) | Dialog::Workspaces(_))
      )
  }

  // Input.

  /// A key press or IME text.
  pub fn input(&mut self, ev: &InputEvent, clip: &mut dyn Clipboard) {
    self.route_input(ev, clip);
    self.sync_asked();
  }

  fn route_input(&mut self, ev: &InputEvent, clip: &mut dyn Clipboard) {
    if let Screen::Choose { .. } = self.screen {
      self.interaction.focused_id = Some(PATH_ID.into());
      handle_input_event(&mut self.ui, &mut self.interaction, ev, clip);
      self.text_events();
      return;
    }
    self.tooltips.dismiss();
    let key = plain_key(ev);
    if self.modal() {
      if key == Some(Key::Escape) {
        self.model.close_dialog();
      } else if key == Some(Key::Enter) {
        self.model.helper_drop_confirmed();
      }
      return;
    }
    if self.popover_open() {
      self.popover_key(ev, clip);
      return;
    }
    if matches!(self.model.dialog, Some(Dialog::RenameHelper(_))) {
      if key == Some(Key::Escape) {
        self.model.close_dialog();
        self.interaction.focused_id = Some(COMPOSER_ID.into());
        return;
      }
      self.interaction.focused_id = Some(HELPER_NAME_ID.into());
      handle_input_event(&mut self.ui, &mut self.interaction, ev, clip);
      self.text_events();
      return;
    }
    if self.panel_open() && !self.focus_is(COMPOSER_ID) {
      self.panel_key(ev, clip);
      return;
    }
    if self.panel_open() && key == Some(Key::Escape) && !self.model.busy() {
      self.model.close_dialog();
      return;
    }
    if self.approval_focused() && self.approval_key(ev, clip) {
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

  /// Keys of the approval card. Returns whether the key was used.
  fn approval_key(
    &mut self,
    ev: &InputEvent,
    clip: &mut dyn Clipboard,
  ) -> bool {
    let key = plain_key(ev);
    match self.model.approval_stage {
      ApprovalStage::Choose => {
        let decision = match &key {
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
            return true;
          }
          _ => return typing(ev),
        };
        if let Some(d) = decision {
          self.decide(d);
        }
        true
      }
      ApprovalStage::ConfirmPermanent => {
        match key {
          Some(Key::Enter) => self.model.approval_confirm(""),
          Some(Key::Character(c)) if c == "y" => {
            self.model.approval_confirm("")
          }
          Some(Key::Escape) => self.model.approval_back(),
          Some(Key::Character(c)) if c == "n" => self.model.approval_back(),
          _ => {}
        }
        true
      }
      ApprovalStage::Reason => {
        if key == Some(Key::Escape) {
          self.model.approval_back();
          self.interaction.focused_id = Some(APPROVAL_ID.into());
          return true;
        }
        self.interaction.focused_id = Some(REASON_ID.into());
        handle_input_event(&mut self.ui, &mut self.interaction, ev, clip);
        self.text_events();
        true
      }
    }
  }

  fn decide(&mut self, d: Decision) {
    if self.model.approval_choice(d) && d == Decision::Decline {
      self.reason.clear();
      self.interaction.focused_id = Some(REASON_ID.into());
    }
  }

  /// Keys of the open popover.
  fn popover_key(&mut self, ev: &InputEvent, clip: &mut dyn Clipboard) {
    let key = plain_key(ev);
    if key == Some(Key::Escape) {
      self.close_popover();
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
      Some(Dialog::Effort) => match key {
        Some(Key::Left | Key::Down) => self.model.effort_step(-1),
        Some(Key::Right | Key::Up) => self.model.effort_step(1),
        Some(Key::Enter) => self.close_popover(),
        _ => {}
      },
      Some(Dialog::Mode { selected }) => {
        let i = *selected;
        match key {
          Some(Key::Up) => self.model.mode_move(-1),
          Some(Key::Down) => self.model.mode_move(1),
          Some(Key::Enter) => self.model.mode_pick(i),
          _ => {}
        }
      }
      Some(Dialog::Sessions { .. }) => {
        let renaming = self.focus_is(RENAME_ID);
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
      _ => {}
    }
    if !self.popover_open() {
      self.popover_anchor = None;
      self.interaction.focused_id = Some(COMPOSER_ID.into());
    }
  }

  fn close_popover(&mut self) {
    self.model.close_dialog();
    self.popover_anchor = None;
    self.interaction.focused_id = Some(COMPOSER_ID.into());
  }

  /// Keys of the side panel (memory, workspaces) while it has focus.
  fn panel_key(&mut self, ev: &InputEvent, clip: &mut dyn Clipboard) {
    let key = plain_key(ev);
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
            self.interaction.focused_id = Some(WS_FIELD_ID.into());
            handle_input_event(&mut self.ui, &mut self.interaction, ev, clip);
            self.text_events();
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
      _ => {}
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
      "models" => self.open_popover("status:model", |m| m.open_models()),
      "sessions" => {
        self.rename.clear();
        self.interaction.focused_id = None;
        self.open_popover("sessions", |m| m.open_sessions());
      }
      "new" => self.model.new_session(),
      "memory" => {
        self.interaction.focused_id = None;
        self.model.open_memory();
      }
      "workspaces" => {
        self.interaction.focused_id = None;
        self.model.open_workspaces();
      }
      "mode" => self.model.cycle_mode(),
      "next-tab" => self.model.cycle_tab(true),
      "prev-tab" => self.model.cycle_tab(false),
      _ => {}
    }
  }

  /// Opens a popover with `open`, anchored to `anchor`; the same
  /// anchor again closes it.
  fn open_popover(&mut self, anchor: &str, open: impl FnOnce(&mut Model)) {
    if self.popover_open() && self.popover_anchor.as_deref() == Some(anchor) {
      self.close_popover();
      return;
    }
    open(&mut self.model);
    if self.popover_open() {
      self.popover_anchor = Some(anchor.to_string());
      self.anim.get_mut().remove("popover-in");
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
              self.interaction.focused_id = Some(COMPOSER_ID.into());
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

  /// What the button of the input row does now: `send`, or `cancel`
  /// while the tab on show is at work.
  pub fn send_or_stop(&self) -> &'static str {
    if self.shown_busy() { "cancel" } else { "send" }
  }

  /// Stops what the tab on show is doing: the turn, or the helper.
  fn stop(&mut self) {
    match self.model.tab.clone() {
      Tab::Main => {
        self.model.cancel_turn();
      }
      Tab::Helper(name) => self.model.helper_cancel(&name),
    }
  }

  /// Keys of the memory panel's note form: Tab moves between the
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
    handle_input_event(&mut self.ui, &mut self.interaction, ev, clip);
    self.text_events();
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
    } else {
      self.interaction.focused_id = None;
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
    let used = self.route_click(action);
    self.sync_asked();
    used
  }

  fn route_click(&mut self, action: &str) -> bool {
    if self.toasts.handle_action(action) {
      return true;
    }
    let shown_helper = match &self.model.tab {
      Tab::Helper(n) => Some(n.clone()),
      Tab::Main => None,
    };
    let (verb, arg) = action.split_once(':').unwrap_or((action, ""));
    match (verb, arg) {
      ("modal", "scrim") => self.model.close_dialog(),
      ("modal", "card") => {}
      _ if action == POPOVER_DISMISS_ACTION => self.close_popover(),
      _ if action == POPOVER_CARD_ACTION => {}
      ("send", _) => {
        let text = self.composer.clone();
        self.send(text);
      }
      ("cancel", _) => self.stop(),
      ("models", _) => {
        self.open_popover("models", |m| m.open_models());
      }
      ("sessions", _) => self.shortcut("sessions"),
      ("new", _) | ("memory", _) | ("workspaces", _) => self.shortcut(verb),
      ("panel", "close") => {
        self.model.close_dialog();
        self.interaction.focused_id = Some(COMPOSER_ID.into());
      }
      ("panel", "focus") => self.interaction.focused_id = None,
      ("ws", i) => {
        self.interaction.focused_id = None;
        self.model.workspaces_select(arg_index(i));
      }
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
      ("mem", i) => {
        self.interaction.focused_id = None;
        self.model.memory_select(arg_index(i));
      }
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
        "model" => self.open_popover(action, |m| m.open_models()),
        "effort" => self.open_popover(action, |m| m.open_effort()),
        "mode" => self.open_popover(action, |m| m.open_mode()),
        "notes" => self.shortcut("memory"),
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
        // One click picks a model: the highlighted one with the effort
        // shown for it, another with its own.
        let i: usize = arg_index(i);
        self.model.picker_select(i);
        self.model.picker_apply();
        self.popover_anchor = None;
      }
      ("effort", e) => {
        if let Some(e) = parse_effort(e) {
          self.model.picker_set_effort(e);
        }
      }
      ("effort-set", e) => {
        if let Some(e) = parse_effort(e) {
          self.set_effort(e);
        }
      }
      ("mode-pick", i) => {
        self.model.mode_pick(arg_index(i));
        self.popover_anchor = None;
      }
      ("mode", m) => {
        if let Some(m) = MODES.iter().find(|x| view_mode(**x) == m) {
          self.model.set_mode(*m);
        }
      }
      ("apply-model", _) => self.model.picker_apply(),
      ("close-dialog", _) => self.close_popover(),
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
      ("approval", "focus") => {
        self.interaction.focused_id = Some(APPROVAL_ID.into());
      }
      ("approval", "show") => {
        if let Some(tab) = self.model.approval_tab().cloned() {
          let i = match &tab {
            Tab::Main => 0,
            Tab::Helper(n) => self
              .model
              .helpers
              .iter()
              .position(|h| &h.name == n)
              .map_or(0, |i| i + 1),
          };
          self.model.select_tab(i);
          self.interaction.focused_id = Some(APPROVAL_ID.into());
        }
      }
      ("diff", "toggle") => {
        if let Some((tab, id)) = self.active_card.clone()
          && !self.unfolded.remove(&(tab.clone(), id))
        {
          self.unfolded.insert((tab, id));
        }
      }
      ("approve", "confirm") => {
        let reason = std::mem::take(&mut self.reason);
        self.model.approval_confirm(&reason);
      }
      ("approve", "back") => {
        self.model.approval_back();
        self.interaction.focused_id = Some(APPROVAL_ID.into());
      }
      ("approve", letter) => {
        let d: Option<Decision> =
          serde_json::from_value(serde_json::json!(letter)).ok();
        if let Some(d) = d {
          self.interaction.focused_id = Some(APPROVAL_ID.into());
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
      ("rename-helper", "cancel") => {
        self.model.close_dialog();
        self.interaction.focused_id = Some(COMPOSER_ID.into());
      }
      ("rename-helper", _) => {
        let name = self.helper_name.clone();
        if self.model.helper_rename(&name) {
          self.helper_name.clear();
          self.interaction.focused_id = Some(COMPOSER_ID.into());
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

  /// Sets the effort of the model in use from the effort meter.
  fn set_effort(&mut self, e: Effort) {
    let now = self.model.status.as_ref().and_then(|s| s.effort);
    if now != Some(e) {
      self.model.set_effort(e);
      if let Some(s) = &mut self.model.status {
        s.effort = Some(e);
      }
    }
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

  /// The tree pointer events go to: the overlay while a modal or a
  /// popover is open.
  fn pointer_tree(&mut self) -> Option<&mut Widget> {
    if self.modal() || self.popover_open() {
      self.overlay.as_mut()
    } else {
      Some(&mut self.ui)
    }
  }

  pub fn pointer_move(&mut self, pos: Vec2) {
    self.interaction.update_mouse(pos);
    let hit = self.hit(pos);
    self.tooltips.hover(hit.as_deref(), pos, Instant::now());
    // Dragging along the effort meter sets the effort under the pointer.
    if self.interaction.is_pressed
      && let Some(Dialog::Effort) = &self.model.dialog
      && let Some(e) = hit
        .as_deref()
        .and_then(|a| a.strip_prefix("effort-set:"))
        .and_then(parse_effort)
    {
      self.set_effort(e);
    }
    self.interaction.hovered_action = hit;
    let mut interaction = std::mem::take(&mut self.interaction);
    if let Some(t) = self.pointer_tree() {
      handle_pointer_event(t, &mut interaction, PointerEvent::Move { pos });
    }
    self.interaction = interaction;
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
    if let Some(action) = self.hit(pos) {
      // A pressed button dips for a moment.
      self.anim.get_mut().start(
        &format!("press:{action}"),
        1.0,
        0.0,
        0.18,
        Easing::OutQuad,
      );
      if self.click(&action) {
        return;
      }
    }
    let mut interaction = std::mem::take(&mut self.interaction);
    if let Some(t) = self.pointer_tree() {
      handle_pointer_event(
        t,
        &mut interaction,
        PointerEvent::Down { pos, mods, time_ms },
      );
    }
    self.interaction = interaction;
  }

  pub fn pointer_up(&mut self, pos: Vec2) {
    self.interaction.set_pressed(false);
    let mut interaction = std::mem::take(&mut self.interaction);
    if let Some(t) = self.pointer_tree() {
      handle_pointer_event(t, &mut interaction, PointerEvent::Up { pos });
    }
    self.interaction = interaction;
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
    ("cancel", "Stop (**Esc**); what is done so far is kept"),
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
      "Bring this helper's changes into the project (asks first)",
    ),
    ("helper:drop", "Delete this helper's workspace (asks first)"),
    ("helper:rename", "Give this helper another short name"),
    ("approve:y", "Yes, this once (**y**)"),
    (
      "approve:s",
      "Yes, and to every such call for the session (**s**)",
    ),
    (
      "approve:p",
      "Yes, and add a permanent rule (**p**, asks first)",
    ),
    ("approve:n", "No (**n**)"),
    ("approve:d", "No, and tell the model why (**d**)"),
    ("diff:toggle", "Show the whole change, or less of it"),
    ("approval:show", "Show the question in its tab"),
    ("mem-new", "Write a note chook keeps"),
    (
      "workspaces",
      "Helper workspaces: watch, merge, drop (**Ctrl+Shift+W**)",
    ),
    ("panel:close", "Close the panel (**Esc**)"),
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
    ("rename-helper", "Rename (**Enter**)"),
    ("rename-helper:cancel", "Keep the name (**Esc**)"),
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
        old
          .get_mut(j)
          .and_then(Option::take)
          .unwrap_or_else(|| view::entry_widget(item, theme))
      }
      Some(j) => {
        kept += 1;
        changed.push(i);
        let mut new = view::entry_widget(item, theme);
        if let Some(o) = old.get_mut(j).and_then(Option::take) {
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

/// The key of a press without modifiers.
fn plain_key(ev: &InputEvent) -> Option<Key> {
  match ev {
    InputEvent::Key { key, mods, .. } if *mods == Modifiers::NONE => {
      Some(key.clone())
    }
    _ => None,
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
