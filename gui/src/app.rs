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
//! its view, the model, effort, mode and conversations open as popovers
//! next to what opened them, the memory as a panel beside the
//! transcript, and a helper's new name in its header. The sidebar on
//! the right lists the session's agents and workspaces; a click shows
//! one. Only dropping a helper and closing a busy tab ask in a modal
//! dialog.
//!
//! Several sessions (tabs, each its own folder and `chook serve`) share
//! the window: the one on show lives in the app's fields, the others
//! are parked (`sessions.rs`) and keep taking in what their engines
//! send.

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
  ApprovalStage, Dialog, FolderChange, Incoming, MODES, Model, Slash, Tab,
  WorkspaceStage, app_action,
};
use crate::motion;
use crate::projects::{self, Launch, SavedProject};
use crate::start::Settings;
pub use crate::start::TabsMode;
use crate::transcript::{Entry, Transcript};
use crate::view::memory::MEM_SEARCH_ID;
use crate::view::{
  self, APPROVAL_ID, COMPOSER_ID, FOLDER_ID, HELPER_NAME_ID, LIST_ID,
  MEM_BODY_ID, MEM_DESC_ID, MEM_NAME_ID, OPEN_FILE_ID, PATH_ID,
  PROJECT_NAME_ID, REASON_ID, RENAME_ID, SESSIONS_SEARCH_ID, STATUS_ID,
  WS_FIELD_ID,
};
use chook_protocol::history::History;

mod about;
mod attach;
mod board;
mod editor;
mod instructions;
mod memory;
mod open;
mod provider_list;
mod providers;
mod sandbox;
mod sessions;
mod settings;
mod sizes;
mod start_fix;

pub use attach::GlueRequest;
pub use editor::{DocKind, EditorDoc, EditorPane, EditorTab, FindBar};
pub use memory::MemDrag;
pub use open::FolderPurpose;
pub use provider_list::{
  Reach, RowBusy, SERVICES, Service, Stop, Tone, can_be_default,
  chooser_services, listed as listed_providers, service, service_title,
  status_chip, status_detail,
};
pub use providers::{
  ModelsState, has_key as provider_has_key, key_text as provider_key_text,
  offered as offered_providers,
};
pub use sessions::TabInfo;
pub use settings::{
  Added, ConfigJob, ConfigState, Control, EditForm, LOGIN_CARD_ID, LoginForm,
  ROWS, Row, SET_ADDED_MODEL_ID, SET_EDIT_MODEL_ID, SET_EDIT_URL_ID,
  SET_KEY_ID, SET_LOGIN_MODEL_ID, SET_MODEL_ID, SET_NAME_ID, SET_NETCMD_ID,
  SET_SEARCH_ID, SET_URL_ID, STILL_WAITING, Section, SettingsView, chat_models,
  choices as settings_choices, clean_key, list_text, login_problem, parse_list,
  signs_in_with_ant, still_waiting,
};
pub use start_fix::{
  FIX_MODEL_ID, StartFix, StartProblem, diagnose as diagnose_start,
};

/// Which screen is up.
#[derive(Debug, Clone, PartialEq)]
pub enum Screen {
  /// Choosing a project folder: the recent ones, and for a new tab the
  /// folder of the tab it was opened from (`here`).
  Choose {
    recent: Vec<PathBuf>,
    error: Option<String>,
    /// Why the folder dialog did not open: the path field is the way.
    notice: Option<String>,
    here: Option<PathBuf>,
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
  /// The text sizes and theme the cards were built with: when they
  /// change, every card is built again.
  look: Option<(crate::sizes::TextSizes, String)>,
  /// The width the cards were built for: when it changes, the cards
  /// whose titles are cut to it are built again.
  width: f32,
}

/// Revision that no entry has: the card is rebuilt at the next sync.
const STALE: u64 = u64::MAX;

/// Seconds between asking for the workspaces while their sizes are still
/// being measured.
const WS_POLL: f64 = 1.5;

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
  /// The width of the transcript list's cards as the last layout had
  /// it (rounded down to `titles::STEP`), which the cards are built for.
  list_room: Option<f32>,
  /// The conversation's area as the last layout had it while the splash
  /// showed (the splash fits itself into it).
  pub splash_room: Option<Vec2>,
  /// The compact splash shows its whole report (Details).
  pub splash_details: bool,
  /// The compact splash shows the keys (?).
  pub splash_keys: bool,
  /// The text fields' values.
  pub composer: String,
  /// The command chosen in the list above the composer.
  pub slash_selected: usize,
  /// What was sent, for Up and Down in the composer: the terminal
  /// chat's history file, shared with it (set up by `main`; without a
  /// file in tests).
  pub history: History,
  /// Esc closed the list of commands for this text of the composer.
  pub slash_closed: Option<String>,
  pub reason: String,
  pub rename: String,
  /// The sessions popover's search field.
  pub sessions_query: String,
  pub helper_name: String,
  pub path_input: String,
  /// The memory view's search box.
  pub mem_search: String,
  /// When the words typed into it are searched (typing paused), in the
  /// animator's time.
  mem_search_due: Option<f64>,
  /// Letters typed on the memory list (type-ahead), and when.
  mem_typed: (String, f64),
  /// The memory list's scroll state, kept between frames.
  mem_list: VirtualListState,
  /// A row pressed in the memory view: its action, where, with which
  /// modifiers (a click or the start of a drag).
  mem_press: Option<(String, Vec2, Modifiers)>,
  /// Rows being dragged to another layer.
  mem_drag: Option<MemDrag>,
  /// The memory graph's layout, settling.
  mem_layout: Option<crate::memgraph::Layout>,
  /// Notes that just moved, sliding into their column.
  mem_arriving: HashSet<String>,
  /// The note form's fields in the memory view.
  pub mem_name: String,
  pub mem_desc: String,
  pub mem_body: String,
  /// The board view's search box.
  pub board_search: String,
  /// The board list's scroll state, kept between frames.
  board_list: VirtualListState,
  /// Entries that just came in, lighting up in the board's list.
  board_arriving: HashSet<u64>,
  /// The board entry whose author a question is typed for, and the
  /// question.
  board_asking: Option<u64>,
  pub board_ask: String,
  /// The workspace panel's text field (a new name, a message).
  pub ws_text: String,
  /// When to ask for the workspaces again, in the animator's time
  /// (sizes still being measured).
  ws_poll_at: Option<f64>,
  /// The text of the instruction file in the Instructions panel.
  pub instr_text: String,
  /// Seconds since 1970 to show ages against; the clock when `None`
  /// (snapshots pin it).
  pub now_override: Option<i64>,
  /// Tooltips of buttons and status line pieces.
  pub tooltips: Tooltips,
  /// The right-click menu, while open.
  pub menu: Option<ContextMenu>,
  /// A folder or project the user chose; the window glue starts chook
  /// so.
  pub open_request: Option<Launch>,
  /// How this session's chook was started (for a restart).
  pub launch: Option<Launch>,
  /// The fix the start-failed screen offers, as far as the user got.
  pub start_fix: StartFix,
  /// The folders popover's path field and its read-only switch.
  pub folder_input: String,
  /// The folders popover's field of a file to open in the editor.
  pub open_file_input: String,
  pub folder_read_only: bool,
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
  /// The task list's card is folded to its heading.
  pub tasks_collapsed: bool,
  /// The steps of the list on show at the last rebuild, and its tab: a
  /// step that is done now gets its tick animated.
  tasks_seen: (Tab, HashMap<String, chook_protocol::TaskState>),
  /// Seconds the clock showed when the running turn began.
  turn_started: Option<f64>,
  /// When each running helper of this session was first seen running.
  helper_started: HashMap<String, f64>,
  /// Open the saved conversations once chook is ready (a new tab that
  /// resumes one).
  resume_after_start: bool,
  /// The sidebar showed itself for this session's first helper.
  auto_shown: bool,
  /// The approval of this session last announced while it was parked.
  alerted: Option<(u64, Option<String>)>,
  /// The id of the session on show.
  session_id: u64,

  // Shared by every session.
  /// The sessions, in tab order; the one on show has nothing parked.
  sessions: Vec<sessions::SessionSlot>,
  next_session_id: u64,
  /// The app's settings (tab bar, sidebar); the glue saves them when
  /// `settings_changed` is set.
  pub settings: Settings,
  pub settings_changed: bool,
  /// The recently opened folders, for the start screen of a new tab.
  pub recent: Vec<PathBuf>,
  /// Sessions closed since the glue last looked: their last requests
  /// (shutdown) to send before their process is closed.
  closed: Vec<(u64, Vec<Request>)>,
  /// Closing this session waits for a yes (a turn or helpers run).
  confirm_close: Option<u64>,
  /// The sidebar's width when a drag of its edge began, and where.
  sidebar_drag: Option<(f32, f32)>,
  /// The user's saved projects, for the start screen; the glue lists
  /// them with chook when `projects_stale` is set.
  pub projects: Vec<SavedProject>,
  pub projects_stale: bool,
  /// `chook project ...` commands for the glue to run: the session that
  /// asked, the arguments, and what to open when it worked.
  pub project_ops: Vec<(u64, Vec<String>, Option<Launch>)>,
  /// The folders of a new project being put together on the start
  /// screen (path, read-only), and its name.
  pub new_project: Vec<(PathBuf, bool)>,
  pub project_name: String,
  /// The text the toasts of a parked session start with, while it takes
  /// in lines.
  toast_prefix: Option<String>,
  /// Files for the next message: the composer's chips.
  pub drafts: Vec<crate::attach::Draft>,
  /// What the window glue is asked to do (a file picker, a screenshot).
  pub glue: Vec<GlueRequest>,
  /// A file is dragged over the window.
  pub drop_hover: bool,
  /// A picture shown larger: its key among gloomy's pictures, and what
  /// it is.
  pub lightbox: Option<(String, String)>,
  /// The editor's tabs (the message of Ctrl+G, instructions, notes,
  /// project files), while any is open.
  pub editor: Option<EditorPane>,
  /// Images wait for a yes: the model does not see them.
  pub confirm_blind: bool,
  /// The Settings view, while open (in place of the screen).
  pub settings_view: Option<SettingsView>,
  /// chook's settings, as `chook config show` reported them.
  pub config: ConfigState,
  /// The models of the other providers, for the model picker, until the
  /// settings change (see `app/providers.rs`).
  provider_models: HashMap<String, providers::ModelsState>,
  /// What is known of whether each provider answers (Settings' status
  /// chips), from checks, logins and the model picker's lists.
  provider_reach: HashMap<String, provider_list::ReachEntry>,
  /// The provider picked on the start screen for new sessions; None:
  /// the default.
  pub start_provider: Option<String>,
  /// This app's version and build (tests set their own).
  pub gui_build: crate::about::GuiBuild,
  /// Settings › About: what `chook version` reported.
  pub about: crate::about::AboutState,
  /// The folder dialog is open, for this.
  pub picking: Option<FolderPurpose>,
  /// The toast that shows the zoom, updated by the next zoom key.
  zoom_toast: Option<u64>,
  /// Ctrl and the wheel: movement not yet a zoom step.
  wheel_zoom: crate::sizes::WheelZoom,
}

impl App {
  /// The start screen, with the recent folders.
  pub fn choose(size: Vec2, recent: Vec<PathBuf>) -> App {
    let mut app = App::empty(size);
    app.recent = recent.clone();
    app.screen = Screen::Choose {
      recent,
      error: None,
      notice: None,
      here: None,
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
    // All code in the window, in answers as in the editors, in Fira
    // Code (before any text is laid out).
    gloomy_core::fonts::set_mono_family(
      gloomy_core::fonts::MonoFamily::FiraCode,
    );
    let mut shortcuts = Shortcuts::new();
    for (chord, action) in [
      ("escape", "escape"),
      ("ctrl+m", "models"),
      ("ctrl+o", "sessions"),
      ("ctrl+n", "new"),
      ("ctrl+shift+m", "memory"),
      ("ctrl+shift+b", "board"),
      ("ctrl+shift+i", "instructions"),
      ("ctrl+s", "instructions-save"),
      ("ctrl+p", "instructions-preview"),
      ("ctrl+shift+w", "workspaces"),
      ("shift+tab", "mode"),
      ("ctrl+tab", "next-tab"),
      ("ctrl+shift+tab", "prev-tab"),
      ("ctrl+page_down", "next-tab"),
      ("ctrl+page_up", "prev-tab"),
      ("ctrl+t", "new-tab"),
      ("ctrl+w", "close-tab"),
      ("ctrl+b", "sidebar"),
      ("ctrl+g", "editor"),
      ("ctrl+e", "editor-toggle"),
      ("ctrl+shift+e", "editor-max"),
      ("ctrl+shift+o", "open-folder"),
      ("ctrl+,", "settings"),
    ] {
      shortcuts.bind(chord, action).expect("valid chord");
    }
    for n in 1..=9 {
      let action = format!("entry:{}", n - 1);
      for m in ["ctrl", "alt"] {
        shortcuts
          .bind(&format!("{m}+{n}"), &action)
          .expect("valid chord");
      }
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
      list_room: None,
      splash_room: None,
      splash_details: false,
      splash_keys: false,
      composer: String::new(),
      slash_selected: 0,
      history: History::default(),
      slash_closed: None,
      reason: String::new(),
      rename: String::new(),
      sessions_query: String::new(),
      helper_name: String::new(),
      path_input: String::new(),
      open_request: None,
      start_fix: StartFix::default(),
      mem_search: String::new(),
      mem_search_due: None,
      mem_typed: (String::new(), f64::MIN),
      mem_list: VirtualListState::default(),
      mem_press: None,
      mem_drag: None,
      mem_layout: None,
      mem_arriving: HashSet::new(),
      launch: None,
      folder_input: String::new(),
      open_file_input: String::new(),
      folder_read_only: false,
      mem_name: String::new(),
      mem_desc: String::new(),
      mem_body: String::new(),
      board_search: String::new(),
      board_list: VirtualListState::default(),
      board_arriving: HashSet::new(),
      board_asking: None,
      board_ask: String::new(),
      ws_text: String::new(),
      ws_poll_at: None,
      instr_text: String::new(),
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
      tasks_collapsed: false,
      tasks_seen: (Tab::Main, HashMap::new()),
      turn_started: None,
      helper_started: HashMap::new(),
      resume_after_start: false,
      auto_shown: false,
      alerted: None,
      session_id: 1,
      sessions: vec![sessions::SessionSlot::active(1)],
      next_session_id: 2,
      settings: Settings::default(),
      settings_changed: false,
      recent: Vec::new(),
      closed: Vec::new(),
      confirm_close: None,
      sidebar_drag: None,
      toast_prefix: None,
      projects: Vec::new(),
      projects_stale: true,
      project_ops: Vec::new(),
      new_project: Vec::new(),
      project_name: String::new(),
      drafts: Vec::new(),
      glue: Vec::new(),
      drop_hover: false,
      lightbox: None,
      editor: None,
      confirm_blind: false,
      settings_view: None,
      config: ConfigState::default(),
      provider_models: HashMap::new(),
      provider_reach: HashMap::new(),
      start_provider: None,
      gui_build: crate::about::GuiBuild::current(),
      about: Default::default(),
      picking: None,
      zoom_toast: None,
      wheel_zoom: Default::default(),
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
    self.model.started_at = Some(self.now_secs());
    self.dir = Some(dir.to_path_buf());
    self.lists.clear();
    self.list_tab = None;
    self.ui = Widget::container();
    self.overlay = None;
    // The interaction state is shared by the sessions: only what was
    // this session's goes.
    self.interaction.text_selections.clear();
    self.interaction.list_selections.clear();
    self.interaction.focused_id = Some(COMPOSER_ID.into());
    self.asked = None;
    self.active_card = None;
    self.popover_anchor = None;
    self.helper_started.clear();
    self.auto_shown = false;
    self.alerted = None;
    self.last_tab = Tab::Main;
    self.start_fix = StartFix::default();
  }

  /// Back to the folder choice in this session, with `error` if
  /// starting failed. The other sessions stay as they are.
  pub fn back_to_choice(
    &mut self,
    recent: Vec<PathBuf>,
    error: Option<String>,
  ) {
    self.recent = recent.clone();
    let here = None;
    self.reset_session(Screen::Choose {
      recent,
      error,
      notice: None,
      here,
    });
  }

  /// chook of this session stopped or did not start: a notification
  /// with its last words, which leads to the log (or, for a tab not on
  /// show, to the tab). The window stays; the session's view says the
  /// rest.
  fn announce_down(&mut self, prefix: &str) {
    let why = match &self.model.phase {
      crate::model::Phase::Failed(w) | crate::model::Phase::Exited(w) => {
        w.clone()
      }
      _ => return,
    };
    let last = self
      .model
      .log
      .iter()
      .rev()
      .find(|l| !l.trim().is_empty())
      .map(|l| {
        let l = l.trim();
        match l.char_indices().nth(140) {
          Some((at, _)) => format!(": {}…", &l[..at]),
          None => format!(": {l}"),
        }
      })
      .unwrap_or_default();
    let text = format!(
      "{}  {prefix}chook stopped ({why}){last}",
      ui_icon::OctagonAlert
    );
    if !prefix.is_empty() {
      self.toasts.push_with_action(
        text,
        ToastKind::Error,
        20.0,
        "Show",
        format!("session:show:{}", self.session_id),
      );
    } else if self.model.log_file.is_some() {
      self.toasts.push_with_action(
        text,
        ToastKind::Error,
        20.0,
        "Open log",
        "log:open".to_string(),
      );
    } else {
      self.toasts.push(text, ToastKind::Error, 20.0);
    }
  }

  /// Seconds until the view must be drawn again for a clock it shows
  /// (how long chook has been starting).
  pub fn next_second(&self) -> Option<f32> {
    (self.screen == Screen::Session
      && self.model.phase == crate::model::Phase::Starting)
      .then_some(1.0)
  }

  /// This session back to `screen` with nothing in it.
  fn reset_session(&mut self, screen: Screen) {
    let mut fresh = sessions::Parked::new(self.session_id, screen);
    self.swap_session(&mut fresh);
    self.interaction.focused_id = Some(PATH_ID.into());
    self.ui = Widget::container();
    self.overlay = None;
  }

  /// The requests to send to the server.
  pub fn outbox(&mut self) -> Vec<Request> {
    self.model.take_outbox()
  }

  /// Takes in what the reader threads delivered for the session on
  /// show (see [`pump_session`](Self::pump_session) for any session).
  pub fn pump(&mut self, incoming: impl IntoIterator<Item = Incoming>) {
    let was_ready = self.model.ready();
    let was_down = self.model.down();
    for i in incoming {
      self.model.handle(i);
    }
    let prefix = self.toast_prefix.clone().unwrap_or_default();
    if !was_down && self.model.down() {
      self.announce_down(&prefix);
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
      self.toasts.push(format!("{icon}  {prefix}{text}"), k, secs);
    }
    if let Some(text) = self.model.composer_refill.take() {
      // What was typed meanwhile stays, in front.
      self.composer = if self.composer.trim().is_empty() {
        text
      } else {
        format!("{}\n\n{text}", self.composer.trim_end())
      };
    }
    if let Some((change, changed)) = self.model.restart.take() {
      self.popover_anchor = None;
      self.restart_with_folders(change, changed.restart);
    }
    if let Some(restart) = self.model.sandbox_restart.take() {
      self.popover_anchor = None;
      self.restart_for_sandbox(&restart);
    }
    // A switch of the provider the engine cannot make in place: the
    // same restart, the conversation goes on.
    if let Some(restart) = self.model.provider_restart.take() {
      self.popover_anchor = None;
      self.restart_for_sandbox(&restart);
    }
    self.refill_files();
    self.instructions_fill();
    // The first helper of the session brings the sidebar out.
    if !self.model.helpers.is_empty() && !self.auto_shown {
      self.auto_shown = true;
      if !self.settings.sidebar {
        self.settings.sidebar = true;
        self.anim.get_mut().remove("sidebar-in");
      }
    }
    if !was_ready && self.model.ready() && self.resume_after_start {
      self.resume_after_start = false;
      self.shortcut("sessions");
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
    moving |= self.memory_frame();
    // A key's check under way: its note counts the seconds.
    moving |= self.settings_tick(dt);
    self.poll_workspaces();
    self.sync_start_fix();
    self.rebuild();
    moving || self.anim.get_mut().is_animating() || self.toasts.is_animating()
  }

  /// Ends every animation where it is going and rebuilds: what a
  /// snapshot shows.
  pub fn settle(&mut self) {
    self.anim.get_mut().settle();
    self.toasts.settle();
    self.memory_settle();
    self.rebuild();
  }

  /// Seconds until the next toast goes away, if one is shown.
  pub fn next_expiry(&self) -> Option<f32> {
    self.toasts.next_expiry()
  }

  /// Gives `renderer` the animation clock and the reduced motion switch,
  /// so the spinners it draws turn with the app's other animations (and
  /// stand still in snapshots, where the clock stands still).
  pub fn sync_renderer(&self, renderer: &mut gloomy_core::GloomyRenderer) {
    let anim = self.anim.borrow();
    renderer.set_animation_time(anim.now());
    renderer.set_reduced_motion(anim.reduced_motion());
  }

  /// Seconds until the workspaces are asked for again (sizes still
  /// being measured).
  pub fn next_poll(&self) -> Option<f32> {
    let now = self.anim.borrow().now();
    let ws = self.ws_poll_at.map(|t| (t - now).max(0.0) as f32);
    // The memory view's search, once typing paused.
    match (ws, self.memory_next_search()) {
      (Some(a), Some(b)) => Some(a.min(b)),
      (a, b) => a.or(b),
    }
  }

  /// While the workspaces are on show and some of their sizes are still
  /// being measured (in the background, by chook), asks for them again
  /// every [`WS_POLL`] seconds, so that the sizes fill in.
  fn poll_workspaces(&mut self) {
    let open =
      self.sidebar_shown() || matches!(self.model.tab, Tab::Workspace(_));
    if !(open && self.model.workspaces_measuring()) {
      self.ws_poll_at = None;
      return;
    }
    let now = self.anim.get_mut().now();
    match self.ws_poll_at {
      None => self.ws_poll_at = Some(now + WS_POLL),
      Some(t) if now >= t => {
        self.ws_poll_at = None;
        self.model.open_workspaces();
      }
      Some(_) => {}
    }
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
    // The sizes the views build with (Settings › Appearance).
    crate::ui::set_text_sizes(self.text_sizes());
    self.editor_replies();
    self.editor_recheck();
    self.harvest();
    self.track_motion();
    self.memory_track();
    self.board_track();
    self.effects.get_mut().clear();
    for piece in view::status_pieces(&self.model, &self.theme) {
      if let (Some(action), Some(tip)) = (piece.action, piece.tip) {
        self.tooltips.set(action, tip);
      }
    }
    self.tooltips.set("cancel", self.stop_tip());
    // The menu's button tells the version, so it is a hover away.
    self.tooltips.set(
      "app-menu",
      format!(
        "Tabs, the sidebar and your instructions  ·  chook {}",
        self.gui_build.version
      ),
    );
    if self.sidebar_shown() {
      // The entries' buttons and keys.
      for i in 0..self.model.targets().len() {
        if i < 9 {
          let key = format!("Show it <kbd>Ctrl+{}</kbd>", i + 1);
          self.tooltips.set(format!("side:{i}"), key);
        }
        for (verb, _) in self.entry_actions(i) {
          self
            .tooltips
            .set(format!("side-act:{verb}:{i}"), verb_tip(verb));
        }
      }
    }
    for (i, t) in self.tabs().into_iter().enumerate() {
      let dir = t
        .dir
        .map(|d| d.to_string_lossy().into_owned())
        .unwrap_or_else(|| "a folder to choose".into());
      self
        .tooltips
        .set(format!("{}:select:{i}", view::TABS_ID), format!("`{dir}`"));
    }
    if self.settings_view.is_some() {
      self.settings_tooltips();
    }
    self.build_ui();
    self.reveal_login();
    self.reveal_focus();
    // The splash fits itself into the conversation's area, which only
    // the layout knows: when that changed, once more with the new size
    // (the area does not depend on what it holds).
    if let Some(room) = self.splash_area()
      && self.splash_room != Some(room)
    {
      self.splash_room = Some(room);
      self.effects.get_mut().clear();
      self.build_ui();
    }
    self.overlay = self.build_overlay();
    if let Some(o) = &mut self.overlay {
      o.mark_dirty();
      compute_layout(o, 0.0, 0.0, self.size.x, self.size.y);
    }
    self.clamp_scrolling();
    self.interaction.effects = self.effects.get_mut().drain(..).collect();
  }

  /// Builds the main tree and lays it out, with the editor's marks over
  /// its text.
  fn build_ui(&mut self) {
    self.build_tree();
    // The cards' titles are cut to the list's width, which only the
    // layout knows: when that changed, once more with the new width.
    if let Some(w) = self.laid_out_list_width()
      && self.list_room != Some(w)
    {
      self.list_room = Some(w);
      self.harvest();
      self.effects.get_mut().clear();
      self.build_tree();
    }
    // A large file's coloured lines that moved with the scrolling need
    // the tree built once more.
    if self.editor_after_layout() {
      self.build_tree();
      self.editor_after_layout();
    }
  }

  fn build_tree(&mut self) {
    self.ui = match self.screen {
      _ if self.settings_view.is_some() => view::settings::page(self),
      Screen::Choose { .. } => view::chooser(self),
      Screen::Session => {
        let list = self.transcript();
        view::session(self, list)
      }
    };
    self.ui.mark_dirty();
    compute_layout(&mut self.ui, 0.0, 0.0, self.size.x, self.size.y);
  }

  /// The size of the conversation's area, while it shows the splash.
  fn splash_area(&self) -> Option<Vec2> {
    let b = absolute_bounds(&self.ui, &self.interaction, view::SPLASH_ID)?;
    Some(Vec2::new(b.width.round(), b.height.round()))
  }

  /// Keeps every scrolling column within what it holds: no further than
  /// its last child, and not at all when everything fits (the
  /// conversation's area, which only clips). gloomy stops scrolling at
  /// the top only.
  fn clamp_scrolling(&mut self) {
    fn walk(w: &Widget, out: &mut Vec<(String, f32)>) {
      if let Widget::Container {
        id,
        scrollable,
        bounds,
        padding,
        children,
        ..
      } = w
      {
        if *scrollable && let Some(id) = id {
          let end = children
            .iter()
            .map(|c| {
              let b = c.bounds();
              b.y + b.height
            })
            .fold(0.0, f32::max)
            + padding;
          out.push((id.clone(), (end - bounds.height).max(0.0)));
        }
        for c in children {
          walk(c, out);
        }
      }
    }
    let mut limits = Vec::new();
    walk(&self.ui, &mut limits);
    if let Some(o) = &self.overlay {
      walk(o, &mut limits);
    }
    for (id, max) in limits {
      if let Some(off) = self.interaction.scroll_offsets.get_mut(&id) {
        off.y = off.y.clamp(0.0, max);
        off.x = 0.0;
      }
    }
  }

  /// Notices what moves: a tab change, a turn starting.
  fn track_motion(&mut self) {
    let tab = self.model.tab.clone();
    let now = self.anim.get_mut().now();
    // When each helper began running, for the time in the sidebar.
    let running: Vec<String> = self
      .model
      .helpers
      .iter()
      .filter(|h| h.state == chook_protocol::HelperState::Running)
      .map(|h| h.name.clone())
      .collect();
    // The session's own turn goes under the empty name.
    let mut running = running;
    if self.model.busy() {
      running.push(String::new());
    }
    self.helper_started.retain(|n, _| running.contains(n));
    for n in running {
      self.helper_started.entry(n).or_insert(now);
    }
    if tab != self.last_tab {
      let targets = self.model.targets();
      let index = |t: &Tab| targets.iter().position(|x| x == t).unwrap_or(0);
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
    self.track_tasks();
    let busy = self.shown_busy();
    let now = self.anim.get_mut().now();
    match (busy, self.turn_started) {
      (true, None) => self.turn_started = Some(now),
      (false, Some(_)) => self.turn_started = None,
      _ => {}
    }
  }

  /// Starts the tick of each step of the list on show that is done
  /// since the last rebuild (not of a list that just came into view).
  fn track_tasks(&mut self) {
    use chook_protocol::TaskState;
    let tab = self.model.tab.clone();
    let now: HashMap<String, TaskState> = self
      .model
      .shown()
      .shown_tasks()
      .iter()
      .map(|t| (t.id.clone(), t.state))
      .collect();
    if self.tasks_seen.0 == tab {
      for (id, state) in &now {
        let before = self.tasks_seen.1.get(id);
        if *state == TaskState::Done
          && before.is_some_and(|b| *b != TaskState::Done)
        {
          self.anim.get_mut().start(
            &format!("task-done:{id}"),
            0.0,
            1.0,
            motion::TICK,
            Easing::OutBack,
          );
        }
      }
    }
    self.tasks_seen = (tab, now);
  }

  /// The tab on show is at work: the main session's turn, or the
  /// helper of the tab.
  /// Whether the line above the message field shows chook at work: the
  /// tab on show is busy and no approval card is waiting for an answer.
  pub fn verb_shown(&self) -> bool {
    self.shown_busy() && self.active_entry(&self.model.tab).is_none()
  }

  pub fn shown_busy(&self) -> bool {
    match &self.model.tab {
      Tab::Main => self.model.busy(),
      Tab::Helper(n) => self.model.helper(n).is_some_and(|h| h.active()),
      Tab::Workspace(_) => false,
    }
  }

  /// Seconds the session's running turn has taken so far.
  pub(crate) fn turn_secs_main(&self) -> f64 {
    self.helper_secs("").unwrap_or(0.0)
  }

  /// Seconds helper `name` has been running, as far as this window saw.
  pub(crate) fn helper_secs(&self, name: &str) -> Option<f64> {
    let now = self.anim.borrow().now();
    self.helper_started.get(name).map(|t| now - t)
  }

  /// The transcript list (or the splash) of the tab on show, with the
  /// card of the approval on show and the "working" row.
  fn transcript(&mut self) -> Widget {
    let tab = self.model.tab.clone();
    if self.model.memory().is_some() {
      // The memory view takes the conversation's place.
      self.list_tab = None;
      return view::memory::memory_page(self);
    }
    if self.model.board_open() {
      // So does the board's.
      self.list_tab = None;
      return view::board::board_page(self);
    }
    if let Tab::Workspace(_) = tab {
      // A workspace has no conversation: its view.
      self.list_tab = None;
      return view::workspace_page(self);
    }
    let mut cache = self.lists.remove(&tab).unwrap_or_default();
    // Other text sizes or colours: every card afresh.
    let look = Some((self.text_sizes(), self.theme.name.clone()));
    if cache.look != look {
      for k in &mut cache.keys {
        k.1 = STALE;
      }
      cache.look = look;
    }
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
    // Another width: the titles are cut to it afresh.
    let width = self.list_width();
    if cache.width != width {
      let t = self.model.shown();
      let cut: std::collections::HashSet<u64> = t
        .items()
        .iter()
        .filter(|i| view::titles::fits_width(&i.entry))
        .map(|i| i.id)
        .collect();
      for k in &mut cache.keys {
        if cut.contains(&k.0) {
          k.1 = STALE;
        }
      }
      cache.width = width;
    }
    sync(&mut cache, self.model.shown(), &self.theme, width);
    // Not while a resumed conversation's messages are on their way: the
    // list says so (an empty start page looked like a lost conversation).
    let splash = tab == Tab::Main
      && !self.model.main.has_messages()
      && !self.model.main.loading()
      && active.is_none();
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
    let mut list = view::transcript_list(items, &self.theme);
    if let Widget::VirtualList { state, .. } = &mut list {
      *state = std::mem::take(&mut cache.state);
    }
    self.lists.insert(tab.clone(), cache);
    self.list_tab = Some(tab);
    list
  }

  /// The width the transcript's cards are built for: the list's, as
  /// the last layout had it, or a guess before the first.
  pub(crate) fn list_width(&self) -> f32 {
    self.list_room.unwrap_or_else(|| {
      view::titles::room(
        view::main_width(self) - view::panel_width(self) - 40.0,
      )
    })
  }

  /// The width of the transcript list's cards in the tree as laid out.
  fn laid_out_list_width(&mut self) -> Option<f32> {
    self.list_tab.as_ref()?;
    match find_list_mut(&mut self.ui, LIST_ID) {
      Some(Widget::VirtualList {
        bounds, padding, ..
      }) if bounds.width > 0.0 => {
        // As the list lays its items out.
        let gutter = gloomy_core::virtual_list::LIST_SCROLLBAR_GUTTER;
        let inner = bounds.width - 2.0 * *padding - gutter;
        Some(view::titles::room(inner))
      }
      _ => None,
    }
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
    let in_session = self.screen == Screen::Session;
    if in_session && let Some(layer) = view::attach::drop_layer(self) {
      layers.push(layer);
    }
    if in_session && self.confirm_blind {
      let model = self
        .model
        .status
        .as_ref()
        .map(|s| s.model.clone())
        .unwrap_or_default();
      let n = self.drafts.iter().filter(|d| d.is_image()).count();
      let what = if n == 1 {
        "the image".to_string()
      } else {
        format!("the {n} images")
      };
      let body = view::confirm(
        &format!("{}  {model} does not see images", ui_icon::EyeOff),
        &format!(
          "Send the message without {what}? Or keep editing and pick a \
           model that sees images (Ctrl+M)."
        ),
        &[
          ("Keep editing", "blind:keep"),
          ("Send without", "blind:send"),
        ],
        &theme,
      );
      layers.push(overlay::modal_layer(
        body,
        size,
        &view::modal_style(&theme, 460.0),
      ));
    } else if in_session && self.lightbox.is_some() {
      layers.push(view::attach::lightbox(self));
    } else if let Some(id) = self.confirm_close {
      let title = self
        .tabs()
        .into_iter()
        .find(|t| t.id == id)
        .map(|t| t.title)
        .unwrap_or_default();
      let body = view::confirm(
        &format!("{}  Close “{title}”?", ui_icon::X),
        "A turn or helpers are still at work in this tab. Closing it \
         stops them; the conversation stays saved.",
        &[("Keep", "close:keep"), ("Close", "close:confirm")],
        &theme,
      );
      layers.push(overlay::modal_layer(
        body,
        size,
        &view::modal_style(&theme, 440.0),
      ));
    } else if matches!(self.model.dialog, Some(Dialog::Rewind(_))) {
      let width = (size.x - 80.0).clamp(380.0, 600.0);
      let body = view::rewind::rewind_dialog(self, width);
      layers.push(overlay::modal_layer(
        body,
        size,
        &view::modal_style(&theme, width),
      ));
    } else if let Some(Dialog::ConfirmMcp(name)) = &self.model.dialog {
      let text = self
        .model
        .mcp
        .iter()
        .find(|s| &s.name == name)
        .and_then(|s| s.approval.clone())
        .unwrap_or_default()
        // One paragraph per line: the dialog joins single line breaks.
        .replace('\n', "\n\n");
      let body = view::confirm(
        &format!("{}  Run the MCP server “{name}”?", ui_icon::Cpu),
        &format!(
          "The project's .mcp.json defines it. Approved, it runs in this \
           project from now on (until .mcp.json changes it):\n\n{text}"
        ),
        &[("Not now", "mcpok:keep"), ("Approve", "mcpok:confirm")],
        &theme,
      );
      layers.push(overlay::modal_layer(
        body,
        size,
        &view::modal_style(&theme, 520.0),
      ));
    } else if let Some(Dialog::ConfirmHook(name)) = &self.model.dialog {
      let text = self
        .model
        .hooks
        .iter()
        .find(|h| &h.name == name)
        .and_then(|h| h.approval.clone())
        .unwrap_or_default()
        .replace('\n', "\n\n");
      let body = view::confirm(
        &format!("{}  Run the project's hook “{name}”?", ui_icon::Zap),
        &format!(
          "The project's .chook/config.toml defines it. Approved, it runs \
           in this project from now on (until its definition changes):\n\n\
           {text}"
        ),
        &[("Not now", "hookok:keep"), ("Approve", "hookok:confirm")],
        &theme,
      );
      layers.push(overlay::modal_layer(
        body,
        size,
        &view::modal_style(&theme, 520.0),
      ));
    } else if let Some(Dialog::ConfirmSwitch(to)) = &self.model.dialog {
      let what = match to {
        None => "start a new conversation",
        Some(_) => "switch to the other conversation",
      };
      let body = view::confirm(
        &format!("{}  chook is still working", ui_icon::TriangleAlert),
        &format!(
          "To {what}, chook stops its work on this one first. The \
           conversation stays saved; the history button brings it back."
        ),
        &[
          ("Keep working", "switch:keep"),
          ("Stop and switch", "switch:confirm"),
        ],
        &theme,
      );
      layers.push(overlay::modal_layer(
        body,
        size,
        &view::modal_style(&theme, 460.0),
      ));
    } else if let Some(Dialog::ConfirmDrop(name)) = &self.model.dialog {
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
        Some(Dialog::Folders) => "folders",
        Some(Dialog::Effort) => "status:effort",
        Some(Dialog::Mode { .. }) => "status:mode",
        Some(Dialog::Context(_)) => "status:context",
        Some(Dialog::Sandbox(_)) => "status:sandbox",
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
    if let Some(ghost) = view::memory::drag_ghost(self) {
      layers.push(ghost);
    }
    view::stack(layers, size)
  }

  /// The app's menu, below its button in the header: tabs, the
  /// sidebar, and when the tab bar shows.
  pub fn open_app_menu(&mut self) {
    use gloomy_core::overlay::MenuItem;
    // The custom commands go in the menu; the next opening has them.
    self.model.want_custom();
    let pos = self
      .anchor_rect("app-menu")
      .map(|(p, s)| Vec2::new(p.x + s.x - 230.0, p.y + s.y + 4.0))
      .unwrap_or(Vec2::new(self.size.x - 240.0, 60.0));
    let mut items = vec![
      MenuItem::new(
        format!("{}  Open folder…", ui_icon::FolderOpen),
        "open-folder",
      )
      .with_keys("Ctrl+Shift+O"),
      MenuItem::new(format!("{}  Settings", ui_icon::Settings), "settings")
        .with_keys("Ctrl+,"),
    ];
    if self.settings.tabs != TabsMode::Never {
      items.push(
        MenuItem::new(format!("{}  New tab", ui_icon::Plus), "tab:new")
          .with_keys("Ctrl+T"),
      );
    }
    if self.sessions.len() > 1 || self.screen == Screen::Session {
      items.push(
        MenuItem::new(format!("{}  Close tab", ui_icon::X), "tab:close")
          .with_keys("Ctrl+W"),
      );
    }
    if self.screen == Screen::Session && self.model.ready() {
      items.push(
        MenuItem::new(format!("{}  Memory", ui_icon::Brain), "memory")
          .with_keys("Ctrl+Shift+M"),
      );
      items.push(
        MenuItem::new(
          format!("{}  Instructions", ui_icon::NotebookPen),
          "instructions",
        )
        .with_keys("Ctrl+Shift+I"),
      );
      if self.model.board_available() {
        items.push(
          MenuItem::new(
            format!("{}  Team board", ui_icon::StickyNote),
            "board",
          )
          .with_keys("Ctrl+Shift+B"),
        );
      }
      items.push(MenuItem::new(
        format!("{}  Rewind…", ui_icon::History),
        "rewind:open",
      ));
    }
    if self.screen == Screen::Session && self.model.ready() {
      items.extend(mcp_menu_items(&self.model.mcp));
      // Whether chook hands the work to helpers (`/orchestrate`).
      let on = self.model.status.as_ref().and_then(|s| s.orchestrate);
      if let Some(on) = on {
        let (mark, verb) = if on {
          (ui_icon::Check, "off")
        } else {
          (ui_icon::Minus, "on")
        };
        items.push(MenuItem::new(
          format!("{mark}  Orchestrate helpers"),
          format!("orchestrate:{verb}"),
        ));
      }
      items.extend(hook_menu_items(&self.model.hooks));
      items.extend(custom_menu_items(&self.model.custom));
    }
    let side = if self.settings.sidebar {
      "Hide the sidebar"
    } else {
      "Show the sidebar"
    };
    items.push(
      MenuItem::new(
        format!("{}  {side}", ui_icon::PanelRight),
        "sidebar:toggle",
      )
      .with_keys("Ctrl+B"),
    );
    for (mode, text) in [
      (TabsMode::Auto, "Tab bar: with several sessions"),
      (TabsMode::Always, "Tab bar: always"),
      (TabsMode::Never, "Tab bar: never"),
    ] {
      let mark = if self.settings.tabs == mode {
        ui_icon::Check
      } else {
        ui_icon::Minus
      };
      items.push(MenuItem::new(
        format!("{mark}  {text}"),
        format!("set-tabs:{}", mode.name()),
      ));
    }
    // Last: About, with the version, and a mark when chook is another
    // version than the app.
    let mark = if self.version_mismatch().is_some() {
      format!("  {}", ui_icon::TriangleAlert)
    } else {
      String::new()
    };
    items.push(MenuItem::new(
      format!(
        "{}  About chook {}{mark}",
        ui_icon::Info,
        self.gui_build.version
      ),
      "settings:about",
    ));
    self.tooltips.dismiss();
    self.menu = Some(ContextMenu::new(pos, items));
  }

  /// Opens the right-click menu at `pos` over a message, a code block or
  /// a text field: Copy, Select all, Copy code block. Over an entry of
  /// the sidebar: what can be done to it.
  pub fn right_click(&mut self, pos: Vec2) {
    self.tooltips.dismiss();
    if self.modal()
      || self.screen != Screen::Session
      || self.settings_view.is_some()
    {
      return;
    }
    let entry = self.hit(pos).and_then(|a| {
      let i = a.strip_prefix("side:")?;
      i.parse::<usize>().ok()
    });
    if let Some(i) = entry {
      use gloomy_core::overlay::MenuItem;
      let items = self
        .entry_actions(i)
        .into_iter()
        .map(|(verb, label)| {
          let icon = view::verb_icon(verb);
          MenuItem::new(
            format!("{icon}  {label}"),
            format!("side-act:{verb}:{i}"),
          )
        })
        .collect();
      self.menu = Some(ContextMenu::new(pos, items));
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

  /// A modal dialog is open (keys and clicks go to it): the
  /// approval of a project's MCP server,
  /// confirmation of a drop, or of closing a busy tab.
  pub fn modal(&self) -> bool {
    self.confirm_close.is_some()
      || (self.screen == Screen::Session
        && (matches!(
          self.model.dialog,
          Some(
            Dialog::ConfirmDrop(_)
              | Dialog::ConfirmSwitch(_)
              | Dialog::ConfirmMcp(_)
              | Dialog::ConfirmHook(_)
              | Dialog::Rewind(_)
          )
        ) || self.lightbox.is_some()
          || self.confirm_blind))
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
            | Dialog::Context(_)
            | Dialog::Folders
            | Dialog::Sandbox(_)
        )
      )
  }

  /// The side panel (the memory, the instructions) is open.
  pub fn panel_open(&self) -> bool {
    self.screen == Screen::Session
      && matches!(
        self.model.dialog,
        Some(
          Dialog::Memory(_) | Dialog::Instructions(_) | Dialog::Documents(_)
        )
      )
  }

  /// The sidebar is shown (in a session).
  pub fn sidebar_shown(&self) -> bool {
    self.screen == Screen::Session && self.settings.sidebar
  }

  /// Shows or hides the sidebar, and remembers it.
  pub fn toggle_sidebar(&mut self) {
    self.settings.sidebar = !self.settings.sidebar;
    self.settings_changed = true;
    // It slides in again next time.
    self.anim.get_mut().remove("sidebar-in");
  }

  // Input.

  /// A key press or IME text.
  pub fn input(&mut self, ev: &InputEvent, clip: &mut dyn Clipboard) {
    self.route_input(ev, clip);
    self.sync_asked();
  }

  fn route_input(&mut self, ev: &InputEvent, clip: &mut dyn Clipboard) {
    // Ctrl+= / Ctrl+- / Ctrl+0 zoom on every screen, in every field.
    if self.zoom_key(ev) {
      return;
    }
    let key = plain_key(ev);
    if let Some(id) = self.confirm_close {
      if key == Some(Key::Escape) {
        self.confirm_close = None;
      } else if key == Some(Key::Enter) {
        self.close_session_now(id);
      }
      return;
    }
    if self.settings_view.is_some() {
      self.settings_key(ev, clip);
      return;
    }
    if self.screen == Screen::Session {
      if self.lightbox.is_some() {
        if matches!(key, Some(Key::Escape | Key::Enter | Key::Space)) {
          self.lightbox = None;
        }
        return;
      }
      if self.confirm_blind {
        match key {
          Some(Key::Escape) => self.blind_answer(false),
          Some(Key::Enter) => self.blind_answer(true),
          _ => {}
        }
        return;
      }
    }
    if let Screen::Choose { .. } = self.screen {
      // The tabs' keys work here too: back to another session.
      if let Some(action) = self.shortcuts.action_for(ev)
        && matches!(
          action,
          "new-tab"
            | "close-tab"
            | "next-tab"
            | "prev-tab"
            | "open-folder"
            | "settings"
            | "sessions"
        )
      {
        // Ctrl+O, the saved conversations in a session, opens a folder
        // here.
        let action = action.replace("sessions", "open-folder");
        self.shortcut(&action);
        return;
      }
      // Tab completes the folder being typed.
      if key == Some(Key::Tab) && !self.focus_is(PROJECT_NAME_ID) {
        if let Some(done) = projects::complete_dir(&self.path_input) {
          self.path_input = done;
        }
        return;
      }
      if !self.focus_is(PROJECT_NAME_ID) || self.new_project.is_empty() {
        self.interaction.focused_id = Some(PATH_ID.into());
      }
      handle_input_event(&mut self.ui, &mut self.interaction, ev, clip);
      self.text_events();
      return;
    }
    self.tooltips.dismiss();
    if self.modal() {
      let rewinding = matches!(
        &self.model.dialog,
        Some(Dialog::Rewind(v)) if v.conflicts.is_none()
      );
      if key == Some(Key::Escape) {
        self.model.close_dialog();
      } else if key == Some(Key::Enter) && rewinding {
        self.model.rewind_go(chook_protocol::RewindConflicts::Stop);
      } else if key == Some(Key::Enter) {
        if matches!(self.model.dialog, Some(Dialog::ConfirmMcp(_))) {
          self.model.mcp_approve_confirmed();
        } else if matches!(self.model.dialog, Some(Dialog::ConfirmHook(_))) {
          self.model.hook_approve_confirmed();
        } else if matches!(self.model.dialog, Some(Dialog::ConfirmSwitch(_))) {
          self.model.switch_confirmed();
        } else {
          self.model.helper_drop_confirmed();
        }
      }
      return;
    }
    if self.popover_open() {
      self.popover_key(ev, clip);
      return;
    }
    if self.editor_focused() {
      self.editor_key(ev, clip);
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
    if self.model.memory().is_some() {
      // The app's own keys still work (but Esc is the view's).
      if let Some(action) = self.shortcuts.action_for(ev).map(str::to_string)
        && action != "escape"
        && !action.starts_with("instructions-")
      {
        self.shortcut(&action);
        return;
      }
      self.memory_key(ev, clip);
      return;
    }
    if self.model.board_open() {
      // As in the memory view: the app's keys, the view's Esc.
      if let Some(action) = self.shortcuts.action_for(ev).map(str::to_string)
        && action != "escape"
        && !action.starts_with("instructions-")
      {
        self.shortcut(&action);
        return;
      }
      self.board_key(ev, clip);
      return;
    }
    if self.panel_open() && !self.focus_is(COMPOSER_ID) {
      self.panel_key(ev, clip);
      return;
    }
    if matches!(self.model.tab, Tab::Workspace(_))
      && matches!(
        self.model.workspaces.stage,
        WorkspaceStage::Rename(_) | WorkspaceStage::Resume(_)
      )
      && !self.focus_is(COMPOSER_ID)
    {
      // The new name typed in the workspace's header.
      if key == Some(Key::Escape) {
        self.model.workspace_stage(WorkspaceStage::List);
        self.interaction.focused_id = Some(COMPOSER_ID.into());
        return;
      }
      self.interaction.focused_id = Some(WS_FIELD_ID.into());
      handle_input_event(&mut self.ui, &mut self.interaction, ev, clip);
      self.text_events();
      return;
    }
    if matches!(self.model.tab, Tab::Workspace(_))
      && matches!(
        self.model.workspaces.stage,
        WorkspaceStage::ConfirmDrop(_)
          | WorkspaceStage::ConfirmPrune
          | WorkspaceStage::ConfirmPruneStale
      )
    {
      match key {
        Some(Key::Enter) => {
          self.model.workspace_confirm("");
          return;
        }
        Some(Key::Escape) => {
          self.model.workspace_stage(WorkspaceStage::List);
          return;
        }
        _ => {}
      }
    }
    if self.panel_open() && key == Some(Key::Escape) && !self.model.busy() {
      self.model.close_dialog();
      return;
    }
    if self.approval_focused() && self.approval_key(ev, clip) {
      return;
    }
    if self.slash_key(ev) {
      return;
    }
    // Up on the empty composer takes the message queued last back.
    if plain_key(ev) == Some(Key::Up)
      && self.focus_is(COMPOSER_ID)
      && self.composer.is_empty()
      && self.model.withdraw_last()
    {
      return;
    }
    if self.history_key(ev) {
      return;
    }
    if let Some(action) = self.shortcuts.action_for(ev).map(str::to_string) {
      self.shortcut(&action);
      return;
    }
    // Ctrl+V with a picture or files on the clipboard attaches them.
    if paste_chord(ev)
      && (self.focus_is(COMPOSER_ID) || self.interaction.focused_id.is_none())
      && self.paste_files(clip)
    {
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

  /// Keys of the list of commands above the composer, while a `/name`
  /// is typed: ↑↓ (and Ctrl+P, Ctrl+N) choose, Tab or Enter take the
  /// chosen one (Enter sends a name typed in full as it is). Global
  /// shortcuts never see these keys while the list is open. Returns
  /// whether the key was used.
  fn slash_key(&mut self, ev: &InputEvent) -> bool {
    if !self.slash_open() {
      return false;
    }
    let found = self.model.slash_matches(&self.composer);
    let n = found.len();
    if n == 0 {
      self.slash_selected = 0;
      return false;
    }
    let chosen = found[self.slash_selected.min(n - 1)].name.clone();
    match list_key(ev) {
      Some(Key::Down) => {
        self.slash_selected = (self.slash_selected.min(n - 1) + 1) % n;
        true
      }
      Some(Key::Up) => {
        self.slash_selected = (self.slash_selected.min(n - 1) + n - 1) % n;
        true
      }
      Some(Key::Tab) => {
        self.slash_pick(&chosen);
        true
      }
      // Closes the list (and never stops the turn meanwhile).
      Some(Key::Escape) => {
        self.slash_closed = Some(self.composer.clone());
        true
      }
      Some(Key::Enter) => {
        let typed = self.composer.trim_start_matches('/');
        if found.iter().any(|c| c.name == typed) {
          // `/model` typed in full: Enter as usual.
          return false;
        }
        self.slash_pick(&chosen);
        true
      }
      _ => false,
    }
  }

  /// Whether the list of commands above the composer can show: the
  /// composer has the keys in the main tab, Up/Down are not going
  /// through the history, and Esc did not close it for this text.
  pub fn slash_open(&self) -> bool {
    self.focus_is(COMPOSER_ID)
      && self.model.tab == Tab::Main
      && !self.history.browsing()
      && self.slash_closed.as_deref() != Some(self.composer.as_str())
  }

  /// A command chosen in the list: a built-in one the app runs at once,
  /// a custom one goes into the composer as `/name `, for its arguments.
  fn slash_pick(&mut self, name: &str) {
    self.slash_selected = 0;
    self.interaction.focused_id = Some(COMPOSER_ID.into());
    if let Some(action) = app_action(name) {
      self.composer.clear();
      self.app_command(action);
      return;
    }
    self.composer = format!("/{name} ");
  }

  /// Runs a built-in command the app has a view for (see
  /// `model::APP_COMMANDS`).
  fn app_command(&mut self, action: &str) {
    match action {
      "effort" => self.open_popover("status:effort", |m| m.open_effort()),
      "mode" => self.open_popover("status:mode", |m| m.open_mode()),
      "context" => self.open_popover("status:context", |m| m.open_context()),
      "folders" => self.open_popover("folders", |m| m.open_folders()),
      "usage" => self.model.usage_note(),
      // `/version`, `/about`: Settings › About.
      "about" => self.open_settings(Section::About),
      // `/help`: the list of commands, as `/` shows it.
      "help" => {
        self.composer = "/".into();
        self.interaction.focused_id = Some(COMPOSER_ID.into());
      }
      other => self.shortcut(other),
    }
  }

  /// Up and Down in the composer go through what was sent before (the
  /// history the terminal chat keeps too): Up with the caret on the
  /// first line, Down on the last while going through it; the text that
  /// was being typed comes back after the newest. Returns whether the
  /// key was used.
  fn history_key(&mut self, ev: &InputEvent) -> bool {
    if !self.focus_is(COMPOSER_ID) {
      return false;
    }
    let key = plain_key(ev);
    let caret = self
      .interaction
      .text_edits
      .get(COMPOSER_ID)
      .map_or(self.composer.len(), |e| e.editor.cursor())
      .min(self.composer.len());
    let text = match key {
      Some(Key::Up) if !self.composer[..caret].contains('\n') => {
        let Some(entry) = self.history.prev(&self.composer) else {
          return false;
        };
        entry.to_string()
      }
      Some(Key::Down)
        if self.history.browsing()
          && !self.composer[caret..].contains('\n') =>
      {
        let Some(entry) = self.history.next() else {
          return false;
        };
        entry
      }
      _ => return false,
    };
    self.composer = text;
    // The caret goes to the end of the text put in.
    if let Some(e) = self.interaction.text_edits.get_mut(COMPOSER_ID) {
      e.editor.set_text(self.composer.clone());
    }
    true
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
    // Ctrl+N and Ctrl+P move in the lists, as ↓ and ↑.
    let key = list_key(ev);
    if key == Some(Key::Escape) {
      self.close_popover();
      return;
    }
    match &self.model.dialog {
      Some(Dialog::Models(_)) => match key {
        Some(Key::Up) => {
          self.model.picker_move(-1);
          self.model_into_view();
        }
        Some(Key::Down) => {
          self.model.picker_move(1);
          self.model_into_view();
        }
        Some(Key::PageUp) => {
          self.model.picker_move(-8);
          self.model_into_view();
        }
        Some(Key::PageDown) => {
          self.model.picker_move(8);
          self.model_into_view();
        }
        Some(Key::Left) => self.model.picker_effort(-1),
        Some(Key::Right) => self.model.picker_effort(1),
        Some(Key::Enter) => self.model.picker_apply(),
        _ => {
          // Everything else types into the search.
          if let Some(o) = self.overlay.as_mut() {
            self.interaction.focused_id = Some(view::MODELS_SEARCH_ID.into());
            handle_input_event(o, &mut self.interaction, ev, clip);
            self.text_events();
          }
        }
      },
      Some(Dialog::Context(_)) => {
        if key == Some(Key::Enter) {
          self.model.compact_now();
        }
      }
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
      Some(Dialog::Sandbox(_)) => self.sandbox_key(ev, clip),
      Some(Dialog::Folders) => {
        // Tab between the folder to add and the file to open.
        let on_file = self.focus_is(OPEN_FILE_ID);
        if key == Some(Key::Tab) {
          let to = if on_file { FOLDER_ID } else { OPEN_FILE_ID };
          self.interaction.focused_id = Some(to.into());
          return;
        }
        if let Some(o) = self.overlay.as_mut() {
          let to = if on_file { OPEN_FILE_ID } else { FOLDER_ID };
          self.interaction.focused_id = Some(to.into());
          handle_input_event(o, &mut self.interaction, ev, clip);
          self.text_events();
        }
      }
      Some(Dialog::Sessions { .. }) => {
        // Typing searches; Tab goes to the name field and back.
        let renaming = self.focus_is(RENAME_ID);
        match key {
          Some(Key::Up) if !renaming => self.model.sessions_move(-1),
          Some(Key::Down) if !renaming => self.model.sessions_move(1),
          Some(Key::Enter) if !renaming => self.model.resume(None),
          Some(Key::Tab) => {
            let to = if renaming {
              SESSIONS_SEARCH_ID
            } else {
              RENAME_ID
            };
            self.interaction.focused_id = Some(to.into());
          }
          _ => {
            if let Some(o) = self.overlay.as_mut() {
              let to = if renaming {
                RENAME_ID
              } else {
                SESSIONS_SEARCH_ID
              };
              self.interaction.focused_id = Some(to.into());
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
    if matches!(self.model.dialog, Some(Dialog::Instructions(_))) {
      self.instructions_key(ev, clip);
      return;
    }
    let key = plain_key(ev);
    if key == Some(Key::Escape) {
      self.model.close_dialog();
      self.interaction.focused_id = Some(COMPOSER_ID.into());
      return;
    }
    if matches!(self.model.dialog, Some(Dialog::Documents(_))) {
      match key {
        Some(Key::Up) => self.model.documents_move(-1),
        Some(Key::Down) => self.model.documents_move(1),
        _ => {}
      }
    }
  }

  fn shortcut(&mut self, action: &str) {
    match action {
      "escape" => {
        if self.menu.take().is_some() {
          return;
        }
        // With messages queued, Esc on the empty composer takes the last
        // one back for editing; otherwise it stops the turn.
        if self.composer.trim().is_empty() && self.model.withdraw_last() {
          return;
        }
        if !self.model.cancel_turn() {
          self.interaction.text_selections.clear();
          self.interaction.focused_id = Some(COMPOSER_ID.into());
          // Nothing to stop in a helper's or a workspace's view: back
          // to the conversation.
          if self.chat_hidden() {
            self.back_to_chat();
          }
        }
      }
      "models" => self.open_popover("status:model", |m| m.open_models()),
      "sessions" => {
        self.rename.clear();
        self.sessions_query.clear();
        self.interaction.focused_id = None;
        self.open_popover("sessions", |m| m.open_sessions());
      }
      "new" => self.model.new_session(),
      "memory" => self.toggle_memory(),
      "board" => self.toggle_board(),
      "instructions" => self.open_instructions(),
      "documents" => {
        self.interaction.focused_id = None;
        self.model.open_documents(None);
      }
      "instructions-save" | "instructions-preview" => {
        let verb = action.replace("instructions-", "instr-");
        self.instructions_click(&verb, "");
      }
      "workspaces" => {
        // The workspaces are in the sidebar: out with it, and the list
        // fresh.
        if !self.settings.sidebar {
          self.toggle_sidebar();
        }
        self.model.open_workspaces();
      }
      "sidebar" => self.toggle_sidebar(),
      "editor" => self.open_editor(),
      "editor-toggle" => self.editor_toggle(),
      "editor-max" => self.editor_maximize(),
      "mode" => self.model.cycle_mode(),
      // Several sessions: the tabs; one: its agents.
      "next-tab" if self.sessions.len() > 1 => self.cycle_session(true),
      "prev-tab" if self.sessions.len() > 1 => self.cycle_session(false),
      "next-tab" => self.model.cycle_tab(true),
      "prev-tab" => self.model.cycle_tab(false),
      "new-tab" => self.new_tab(),
      "close-tab" => self.close_session(self.session_index()),
      "open-folder" => self.open_folder_dialog(),
      "settings" => {
        if self.settings_view.is_some() {
          self.close_settings();
        } else {
          self.open_settings(Section::Providers);
        }
      }
      _ => {
        if let Some(i) = action.strip_prefix("entry:") {
          self.select_entry(arg_index(i));
        }
      }
    }
  }

  /// Shows entry `i` of the sidebar (the session, its helpers, the
  /// other workspaces).
  pub fn select_entry(&mut self, i: usize) {
    if let Some(tab) = self.model.targets().get(i).cloned() {
      self.select_target(tab);
    }
  }

  /// Shows `tab` in the main view.
  pub fn select_target(&mut self, tab: Tab) {
    if self.model.memory().is_some() {
      self.model.close_dialog();
    }
    self.model.select(tab);
    if self.popover_open() {
      self.close_popover();
    }
    self.interaction.focused_id = Some(COMPOSER_ID.into());
  }

  /// The main conversation is not on show: the memory, a helper's or a
  /// workspace's view, or the editor in its place. The header then has
  /// a button back to it.
  pub fn chat_hidden(&self) -> bool {
    self.screen == Screen::Session
      && self.settings_view.is_none()
      && (self.model.memory().is_some()
        || self.model.board_open()
        || self.model.tab != Tab::Main
        || (self.editor_shown() && self.editor_covers()))
  }

  /// Back to the main conversation from any view: Settings, the memory,
  /// a side panel, a helper's or a workspace's view, the editor in the
  /// conversation's place (beside it again when there is room, else out
  /// of the way). What each view holds stays for the next time.
  pub fn back_to_chat(&mut self) {
    if self.screen != Screen::Session {
      return;
    }
    if self.settings_view.is_some() {
      self.close_settings();
    }
    if self.popover_open() {
      self.close_popover();
    }
    self.menu = None;
    if self.model.memory().is_some() {
      self.close_memory();
    } else if self.model.board_open() {
      self.close_board();
    } else if self.panel_open() {
      self.model.close_dialog();
    }
    if self.model.tab != Tab::Main {
      self.select_target(Tab::Main);
    }
    if self.editor_shown() && self.editor_covers() {
      if let Some(p) = &mut self.editor {
        p.maximized = false;
      }
      if self.editor_covers()
        && let Some(p) = &mut self.editor
      {
        p.shown = false;
      }
    }
    self.interaction.focused_id = Some(COMPOSER_ID.into());
  }

  /// Does `verb` to sidebar entry `i`: shows it first, so what follows
  /// (an approval card, a question, the composer) is on show.
  pub fn entry_action(&mut self, verb: &str, i: usize) {
    let Some(tab) = self.model.targets().get(i).cloned() else {
      return;
    };
    self.select_target(tab.clone());
    match (&tab, verb) {
      (_, "show") => {}
      (Tab::Helper(name), "cancel") => self.model.helper_cancel(name),
      (Tab::Helper(name), "merge") => self.model.helper_merge(name),
      (Tab::Helper(name), "drop") => self.model.helper_drop(name),
      (Tab::Helper(name), "rename") => {
        self.helper_name = name.clone();
        self.interaction.focused_id = Some(HELPER_NAME_ID.into());
        self.model.helper_rename_open(name);
      }
      (Tab::Helper(_), "resume") => {
        // A helper of this session takes its next task in its view.
        self.interaction.focused_id = Some(COMPOSER_ID.into());
      }
      (Tab::Workspace(_), "merge") => self.model.workspace_merge(),
      (Tab::Workspace(_), "resume") => {
        self.interaction.focused_id = Some(COMPOSER_ID.into());
      }
      (Tab::Workspace(_), v) => self.workspace_ask(&format!("ws-{v}")),
      _ => {}
    }
  }

  /// What can be done to sidebar entry `i`, as (verb, label, icon), in
  /// the order the menu and the hover buttons show them.
  pub fn entry_actions(&self, i: usize) -> Vec<(&'static str, &'static str)> {
    use chook_protocol::HelperState as S;
    let Some(tab) = self.model.targets().get(i).cloned() else {
      return Vec::new();
    };
    let mut out = vec![("show", "Show")];
    match &tab {
      Tab::Main => {}
      Tab::Helper(name) => {
        let Some(h) = self.model.helper(name) else {
          return out;
        };
        if h.active() {
          out.push(("cancel", "Cancel"));
        }
        if matches!(h.state, S::Done | S::Interrupted) {
          out.push(("merge", "Merge"));
        }
        if !h.active() && h.state != S::Dropped && h.state != S::Merged {
          out.push(("resume", "Resume"));
        }
        out.push(("rename", "Rename"));
        if !h.active() && h.state != S::Dropped {
          out.push(("drop", "Drop"));
        }
      }
      Tab::Workspace(name) => {
        let Some(w) = self.model.workspaces.get(name) else {
          return out;
        };
        if matches!(w.state, S::Done | S::Interrupted) {
          out.push(("merge", "Merge"));
        }
        if self.model.workspace_resumable(name) {
          out.push(("resume", "Resume"));
        }
        if w.state != S::Dropped {
          out.push(("rename", "Rename"));
        }
        if !w.live && w.state != S::Dropped {
          out.push(("drop", "Drop"));
        }
      }
    }
    out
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
    if let Some(Dialog::Models(_)) = &self.model.dialog {
      // The other providers, as groups under the session's.
      self.sync_providers();
      // Typing finds a model; the list starts at the one in use.
      self.interaction.focused_id = Some(view::MODELS_SEARCH_ID.into());
      self.interaction.scroll_offsets.remove(view::MODEL_LIST_ID);
      self.model_into_view();
    }
  }

  /// Scrolls the model picker's list so that the highlighted model is
  /// in it.
  fn model_into_view(&mut self) {
    let Some(Dialog::Models(p)) = &self.model.dialog else {
      return;
    };
    let rows = self.model.picker_rows();
    let Some((top, bottom)) = view::model_row_span(&rows, p.selected) else {
      return;
    };
    let room = self
      .overlay
      .as_ref()
      .and_then(|o| absolute_bounds(o, &self.interaction, view::MODEL_LIST_ID))
      .map_or((self.size.y - 290.0).max(3.0 * view::MODEL_ROW_STEP), |b| {
        b.height
      });
    let off = self
      .interaction
      .scroll_offsets
      .entry(view::MODEL_LIST_ID.to_string())
      .or_insert(Vec2::ZERO);
    if top < off.y {
      off.y = top;
    } else if bottom > off.y + room {
      off.y = bottom - room;
    }
  }

  /// Applies the text fields' changes and submits.
  fn text_events(&mut self) {
    for e in self.interaction.drain_text_events() {
      match e {
        TextEvent::Changed { id, text } => match id.as_str() {
          // The field empties itself on Enter; while images wait for a
          // yes, the message stays.
          COMPOSER_ID if self.confirm_blind => {}
          COMPOSER_ID => {
            if text.starts_with('/') {
              self.model.want_custom();
            }
            // Typing ends going through the history.
            self.history.reset();
            self.composer = text;
          }
          REASON_ID => self.reason = text,
          RENAME_ID => self.rename = text,
          SESSIONS_SEARCH_ID => {
            self.model.sessions_search(&text);
            self.sessions_query = text;
          }
          view::MODELS_SEARCH_ID => {
            self.model.picker_filter(&text);
            self.interaction.scroll_offsets.remove(view::MODEL_LIST_ID);
            self.model_into_view();
          }
          WS_FIELD_ID => self.ws_text = text,
          MEM_NAME_ID | MEM_DESC_ID | MEM_BODY_ID | MEM_SEARCH_ID => {
            self.memory_text(&id, text, false)
          }
          view::board::BOARD_SEARCH_ID | view::board::BOARD_ASK_ID => {
            self.board_text(&id, text, false)
          }
          HELPER_NAME_ID => self.helper_name = text,
          PATH_ID => self.path_input = text,
          FOLDER_ID => self.folder_input = text,
          OPEN_FILE_ID => self.open_file_input = text,
          view::sandbox::SANDBOX_CMD_ID => self.model.sandbox_typed(text),
          SET_SEARCH_ID | SET_MODEL_ID | SET_NAME_ID | SET_URL_ID
          | SET_LOGIN_MODEL_ID | SET_NETCMD_ID | SET_ADDED_MODEL_ID
          | SET_EDIT_URL_ID | SET_EDIT_MODEL_ID => {
            self.settings_text(&id, text, false)
          }
          PROJECT_NAME_ID => self.project_name = text,
          FIX_MODEL_ID => self.start_fix_text(text, false),
          view::instructions::INSTR_ID => self.instr_text = text,
          view::editor::FIND_ID
          | view::editor::REPLACE_ID
          | view::editor::GOTO_ID => {
            self.editor_bar_text(&id, text, false, false)
          }
          _ if id.starts_with(view::editor::FIELD_PREFIX) => {
            self.editor_changed(&id, text)
          }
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
          MEM_NAME_ID | MEM_DESC_ID | MEM_BODY_ID | MEM_SEARCH_ID => {
            self.memory_text(&id, text, true)
          }
          view::board::BOARD_SEARCH_ID | view::board::BOARD_ASK_ID => {
            self.board_text(&id, text, true)
          }
          PATH_ID => self.open(Path::new(text.trim())),
          OPEN_FILE_ID => self.open_typed_file(),
          FIX_MODEL_ID => self.start_fix_text(text, true),
          view::editor::FIND_ID
          | view::editor::REPLACE_ID
          | view::editor::GOTO_ID => {
            self.editor_bar_text(&id, text, true, false)
          }
          SET_SEARCH_ID | SET_MODEL_ID | SET_NAME_ID | SET_URL_ID
          | SET_LOGIN_MODEL_ID | SET_NETCMD_ID | SET_ADDED_MODEL_ID
          | SET_EDIT_URL_ID | SET_EDIT_MODEL_ID => {
            self.settings_text(&id, text, true)
          }
          _ => {}
        },
      }
    }
  }

  fn send(&mut self, text: String) {
    if let Err(e) = self.history.add(&text) {
      log::warn!("cannot save the input history: {e}");
    }
    // A built-in command the app runs; never a message.
    if let Slash::App(action) = self.model.slash(&text) {
      self.composer.clear();
      if action == "board" {
        // `/board`, with a kind, words or `keep ID…`.
        let args = text.trim().split_once(' ').map_or("", |(_, a)| a);
        self.board_command(args);
        return;
      }
      self.app_command(action);
      return;
    }
    self.send_with_files(text);
  }

  /// The tooltip of the Stop button: on the main view with only the
  /// helpers at work, that it stops them.
  pub fn stop_tip(&self) -> String {
    let n = self.model.helpers_working();
    if matches!(self.model.tab, Tab::Main) && !self.model.busy() && n > 0 {
      format!("Stop the helpers ({n}) <kbd>Esc</kbd>")
    } else {
      "Stop (<kbd>Esc</kbd>)".to_string()
    }
  }

  /// What the button of the input row does now: `send`, or `cancel`
  /// while the tab on show is at work; on the main view also while only
  /// the session's helpers work, after its answer.
  pub fn send_or_stop(&self) -> &'static str {
    let helpers =
      matches!(self.model.tab, Tab::Main) && self.model.helpers_working() > 0;
    if self.shown_busy() || helpers {
      "cancel"
    } else {
      "send"
    }
  }

  /// Stops what the tab on show is doing: the turn, or the helper.
  fn stop(&mut self) {
    match self.model.tab.clone() {
      Tab::Main => {
        self.model.cancel_turn();
      }
      Tab::Helper(name) => self.model.helper_cancel(&name),
      Tab::Workspace(_) => {}
    }
  }

  /// Asks before an action on the workspace on show: a confirmation
  /// for drop and prune, a new name for rename (in its header).
  fn workspace_ask(&mut self, verb: &str) {
    let Some(w) = self.model.shown_workspace() else {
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

  /// Asks the glue to start chook in `dir`, if it is a folder.
  pub fn open(&mut self, dir: &Path) {
    let dir = expand_home(dir);
    if dir.is_dir() {
      self.open_request = Some(self.with_start_provider(Launch::folder(&dir)));
    } else {
      self.choose_error(format!("not a folder: {}", dir.display()));
    }
  }

  /// Shows `why` on the start screen.
  fn choose_error(&mut self, why: String) {
    if let Screen::Choose { error, .. } = &mut self.screen {
      *error = Some(why);
    }
  }

  /// Asks the glue to open the saved project at `i` of the list.
  pub fn open_project(&mut self, i: usize) {
    let Some(p) = self.projects.get(i) else {
      return;
    };
    match p.first_dir() {
      Some(dir) => {
        let launch = Launch::project(&p.name, &dir);
        self.open_request = Some(self.with_start_provider(launch));
      }
      None => self.choose_error(format!("project {} has no folder", p.name)),
    }
  }

  /// The typed path joins the new project's folders.
  fn pick_for_project(&mut self) {
    let typed = self.path_input.trim().to_string();
    if typed.is_empty() {
      self.choose_error("type a folder first, then add it".into());
      return;
    }
    let dir = expand_home(Path::new(&typed));
    let before = self.new_project.len();
    self.add_project_folder(dir);
    if self.new_project.len() > before {
      self.path_input.clear();
    }
  }

  /// Makes the new project with chook and opens it.
  fn create_project(&mut self) {
    let name = self.project_name.trim().to_string();
    if self.new_project.is_empty() {
      self.choose_error("add a folder to the project first".into());
      return;
    }
    if name.is_empty() {
      self.choose_error("give the project a name".into());
      return;
    }
    let args = projects::new_project_args(&name, &self.new_project);
    let first = self.new_project[0].0.clone();
    let then = self.with_start_provider(Launch::project(&name, &first));
    self.project_ops.push((self.session_id, args, Some(then)));
    self.new_project.clear();
    self.project_name.clear();
    self.projects_stale = true;
  }

  /// A `chook project` command of this session failed.
  pub fn project_failed(&mut self, why: String) {
    if matches!(self.screen, Screen::Choose { .. }) {
      self.choose_error(why);
    } else {
      self.toasts.push(
        format!("{}  {why}", ui_icon::TriangleAlert),
        ToastKind::Warning,
        8.0,
      );
    }
  }

  /// Adds the folders popover's path to the session.
  fn add_folder(&mut self) {
    let typed = self.folder_input.trim().to_string();
    if typed.is_empty() {
      return;
    }
    let path = expand_home(Path::new(&typed));
    let path = std::path::absolute(&path).unwrap_or(path);
    if self
      .model
      .folders_add(&path.to_string_lossy(), self.folder_read_only)
    {
      self.folder_input.clear();
      self.folder_read_only = false;
    }
  }

  /// The engine accepted a change of folders: save it to the project,
  /// when the session is one, and start chook again with it.
  fn restart_with_folders(&mut self, change: FolderChange, restart: String) {
    let launch = self
      .launch
      .clone()
      .or_else(|| self.dir.as_deref().map(Launch::folder));
    let Some(launch) = launch else {
      return;
    };
    if let Some(name) = launch.project_name().map(str::to_string) {
      let args = match change {
        FolderChange::Add(path, read_only) => {
          let mut a = vec!["add".to_string(), name, path];
          if read_only {
            a.push("--read-only".into());
          }
          a
        }
        FolderChange::Remove(folder) => vec!["rm".to_string(), name, folder],
      };
      self.project_ops.push((self.session_id, args, None));
      self.projects_stale = true;
    }
    self.open_request = Some(launch.restarted(&restart));
  }

  /// Starts chook again for a change of the sandbox (`sandbox/set`
  /// said `restart`), as for a change of the folders.
  fn restart_for_sandbox(&mut self, restart: &str) {
    let launch = self
      .launch
      .clone()
      .or_else(|| self.dir.as_deref().map(Launch::folder));
    if let Some(launch) = launch {
      self.open_request = Some(launch.restarted(restart));
    }
  }

  /// A click on something that reported `action`. Returns whether it
  /// was used.
  /// Starts chook of this session again (Try again), in the mode it
  /// was in.
  pub(crate) fn reopen(&mut self) {
    let launch = self
      .launch
      .clone()
      .or_else(|| self.dir.as_deref().map(Launch::folder));
    let mode = self.model.status.as_ref().map(|s| view_mode(s.mode));
    self.open_request = match (launch, mode) {
      (Some(l), Some(m)) => Some(l.with_mode(m)),
      (l, _) => l,
    };
  }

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
      Tab::Main | Tab::Workspace(_) => None,
    };
    // A link on a web card: only on the user's click, only the web.
    // A file named on a line of work: into the editor.
    if let Some((_, url)) = gloomy_core::markdown::parse_link_action(action)
      && let Some(path) = url.strip_prefix(view::FILE_LINK)
    {
      self.open_in_editor(EditorDoc::file(path));
      return true;
    }
    if let Some((widget, url)) =
      gloomy_core::markdown::parse_link_action(action)
      && widget.starts_with("web")
    {
      if url.starts_with("https://") || url.starts_with("http://") {
        self.glue.push(GlueRequest::OpenUrl(url.to_string()));
      }
      return true;
    }
    let (verb, arg) = action.split_once(':').unwrap_or((action, ""));
    if verb.starts_with("mem") && self.memory_click(verb, arg) {
      return true;
    }
    if verb.starts_with("board") && self.board_click(verb, arg) {
      return true;
    }
    if (verb == "settings" || verb.starts_with("cfg-"))
      && self.settings_click(verb, arg)
    {
      return true;
    }
    if (verb.starts_with("provider-") || verb == "start-provider")
      && self.providers_click(verb, arg)
    {
      return true;
    }
    if verb.starts_with("fix-") && self.start_fix_click(verb, arg) {
      return true;
    }
    if verb.starts_with("sandbox-") && self.sandbox_click(verb, arg) {
      return true;
    }
    if verb.starts_with("about-") && self.about_click(verb, arg) {
      return true;
    }
    match (verb, arg) {
      ("splash", "details") => self.splash_details = !self.splash_details,
      ("splash", "keys") => self.splash_keys = !self.splash_keys,
      ("modal", "scrim") if self.lightbox.is_some() => self.lightbox = None,
      ("modal", "scrim") if self.confirm_blind => self.blind_answer(false),
      ("modal", "scrim") => {
        self.confirm_close = None;
        self.model.close_dialog();
      }
      ("attach", "pick") => self.glue.push(GlueRequest::PickFiles),
      ("attach", "screenshot") => {
        self.glue.push(GlueRequest::Screenshot { area: true })
      }
      ("detach", i) => self.detach(arg_index(i)),
      ("picture", rest) => self.open_picture(rest),
      ("lightbox", _) => self.lightbox = None,
      ("blind", "send") => self.blind_answer(true),
      ("blind", "keep") => self.blind_answer(false),
      ("editor", _) if self.editor_click(action) => {}
      ("editor-opt", which) => self.editor_option(which),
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
      ("new", _)
      | ("memory", _)
      | ("workspaces", _)
      | ("instructions", _)
      | ("documents", _) => self.shortcut(verb),
      ("sidebar", "toggle") => self.toggle_sidebar(),
      ("tasks", "toggle") => self.tasks_collapsed = !self.tasks_collapsed,
      ("orchestrate", on) => self.model.set_orchestrate(on == "on"),
      ("sidebar", "resize") => {}
      // The question at a limit: go on, or stop and sum up.
      ("continue", rest) => {
        if let Some((id, go)) = rest.split_once(':')
          && let Ok(id) = id.parse::<u64>()
        {
          self.model.answer_continue(id, go == "go");
        }
      }
      // An option of a helper's question, in its view: the answer.
      ("question", rest) => {
        let picked = rest
          .split_once(':')
          .and_then(|(_, i)| i.parse::<usize>().ok());
        if let (Some(name), Some(i)) = (&shown_helper, picked) {
          let option = self
            .model
            .helper(name)
            .and_then(|h| h.question.as_ref())
            .and_then(|q| q.options.get(i).cloned());
          if let Some(o) = option {
            self.model.answer_question(name, &o);
          }
        }
      }
      ("side", i) => self.select_entry(arg_index(i)),
      ("side-act", rest) => {
        if let Some((verb, i)) = rest.split_once(':') {
          self.entry_action(verb, arg_index(i));
        }
      }
      ("prune", _) => {
        // From the sidebar: on a workspace's view, which asks.
        if !matches!(self.model.tab, Tab::Workspace(_))
          && let Some(w) = self.model.listed_workspaces().first()
        {
          let name = w.name.clone();
          self.model.select_workspace(&name);
        }
        self.model.workspace_stage(WorkspaceStage::ConfirmPrune);
      }
      ("tab", "new") => self.new_tab(),
      ("tab", "close") => self.close_session(self.session_index()),
      ("close", "confirm") => {
        if let Some(id) = self.confirm_close {
          self.close_session_now(id);
        }
      }
      ("close", "keep") => self.confirm_close = None,
      ("session", rest) => {
        if let Some(id) = rest.strip_prefix("show:") {
          let id: u64 = id.parse().unwrap_or(0);
          if let Some(i) = self.sessions.iter().position(|s| s.id == id) {
            self.switch_session(i);
          }
          self.toasts.dismiss_action(action);
        }
      }
      ("app-menu", _) => self.open_app_menu(),
      ("mcp", rest) => {
        if let Some((verb, name)) = rest.split_once(':') {
          self.model.mcp_action(verb, name);
        }
      }
      ("mcpok", "confirm") => self.model.mcp_approve_confirmed(),
      ("mcpok", "keep") => self.model.close_dialog(),
      ("hook", rest) => {
        if let Some((verb, name)) = rest.split_once(':') {
          self.model.hook_action(verb, name);
        }
      }
      ("hookok", "confirm") => self.model.hook_approve_confirmed(),
      ("hookok", "keep") => self.model.close_dialog(),
      ("slash", name) => self.slash_pick(name),
      ("set-tabs", mode) => {
        if let Some(m) = TabsMode::parse(mode) {
          self.settings.tabs = m;
          self.settings_changed = true;
        }
      }
      ("here", "open") => {
        if let Screen::Choose { here: Some(d), .. } = &self.screen {
          let d = d.clone();
          self.open(&d);
        }
      }
      ("here", "resume") => {
        if let Screen::Choose { here: Some(d), .. } = &self.screen {
          let d = d.clone();
          self.resume_after_start = true;
          self.open(&d);
        }
      }
      (view::GO_CHAT, _) | (view::BACK_CHAT, _) => self.back_to_chat(),
      ("panel", "close") => {
        self.model.close_dialog();
        self.interaction.focused_id = Some(COMPOSER_ID.into());
      }
      ("panel", "focus") => self.interaction.focused_id = None,
      ("ws-merge", _) => self.model.workspace_merge(),
      ("ws-resume", _) => {
        // The composer of a finished workspace's view gives its next
        // task.
        self.interaction.focused_id = Some(COMPOSER_ID.into());
      }
      ("ws-drop", _) | ("ws-rename", _) | ("ws-prune", _) => {
        self.workspace_ask(verb)
      }
      ("ws-prune-stale", _) => {
        // From the sidebar too: on a stale workspace's view, which asks.
        let first = self
          .model
          .stale_workspaces()
          .first()
          .map(|w| w.name.clone());
        if !matches!(self.model.tab, Tab::Workspace(_))
          && let Some(name) = first
        {
          self.model.select_workspace(&name);
        }
        self.interaction.focused_id = None;
        self
          .model
          .workspace_stage(WorkspaceStage::ConfirmPruneStale);
      }
      ("ws-back", _) => self.model.workspace_stage(WorkspaceStage::List),
      ("ws-confirm", _) => {
        let text = self.ws_text.clone();
        if self.model.workspace_confirm(&text) {
          self.ws_text.clear();
        }
      }
      (verb, arg) if verb.starts_with("instr-") => {
        self.instructions_click(verb, arg)
      }
      ("doc", i) => {
        self.interaction.focused_id = None;
        self.model.documents_select(arg_index(i));
      }
      ("doc-open", id) => {
        self.interaction.focused_id = None;
        self.model.open_documents(Some(id));
      }
      ("doc-project", _) => self
        .model
        .documents_keep(chook_protocol::DocumentScope::Project),
      ("doc-global", _) => self
        .model
        .documents_keep(chook_protocol::DocumentScope::Global),
      ("doc-forget", _) => self.model.documents_forget(),
      ("doc-cancel", _) => self.model.documents_cancel(),
      ("status", what) => match what {
        "model" => self.open_popover(action, |m| m.open_models()),
        "effort" => self.open_popover(action, |m| m.open_effort()),
        "mode" => self.open_popover(action, |m| m.open_mode()),
        "context" => self.open_popover(action, |m| m.open_context()),
        "sandbox" => self.open_popover(action, |m| m.open_sandbox()),
        "notes" => self.shortcut("memory"),
        "workspaces" => self.shortcut("workspaces"),
        // The others only explain themselves in a tooltip.
        _ => {}
      },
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
      ("mode-default", _) => {
        if let Some(now) = self.model.status.as_ref().map(|s| s.mode) {
          let name = view_mode(now).to_string();
          self.save_default_mode(&name);
          self.model.default_mode = Some(now);
        }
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
          self.model.select(tab);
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
      ("switch", "keep") => self.model.close_dialog(),
      ("switch", "confirm") => self.model.switch_confirmed(),
      ("rewind", what) => {
        use chook_protocol::RewindConflicts as C;
        match what {
          "open" => self
            .model
            .open_rewind(None, chook_protocol::RewindScope::Both),
          "go" => self.model.rewind_go(C::Stop),
          "skip" => self.model.rewind_go(C::Skip),
          "overwrite" => self.model.rewind_go(C::Overwrite),
          _ => self.model.close_dialog(),
        }
      }
      ("undo", turn) => {
        if let Ok(turn) = turn.parse::<u64>() {
          self
            .model
            .open_rewind(Some(turn), chook_protocol::RewindScope::Files);
        }
      }
      ("rewind-turn", turn) => {
        if let Ok(turn) = turn.parse::<u64>() {
          self.model.rewind_select(turn);
        }
      }
      ("rewind-scope", scope) => {
        use chook_protocol::RewindScope as S;
        let scope = match scope {
          "files" => S::Files,
          "conversation" => S::Conversation,
          _ => S::Both,
        };
        self.model.rewind_scope(scope);
      }
      ("reasoning", id) => {
        if let Ok(id) = id.parse() {
          self.model.shown_mut().toggle_reasoning(id);
        }
      }
      ("summary", id) => {
        if let Ok(id) = id.parse() {
          self.model.shown_mut().toggle_summary(id);
        }
      }
      ("compact", "now") => self.model.compact_now(),
      ("change", rest) => match rest.split_once(':') {
        Some(("toggle", id)) => {
          if let Ok(id) = id.parse() {
            self.model.shown_mut().toggle_change(id);
          }
        }
        _ => return false,
      },
      ("title", id) => {
        if let Ok(id) = id.parse() {
          self.model.shown_mut().toggle_title(id);
        }
      }
      ("command", rest) => match rest.split_once(':') {
        Some(("toggle", id)) => {
          if let Ok(id) = id.parse() {
            self.model.shown_mut().toggle_command(id);
          }
        }
        Some(("stop", id)) => {
          if let Ok(id) = id.parse() {
            self.model.command_stop(id);
          }
        }
        _ => return false,
      },
      ("choose", _) => self.close_request = true,
      // A chook that is slow to start: wait on, or give up on it.
      ("start", "wait") => self.model.keep_waiting = true,
      ("start", "cancel") => self.close_request = true,
      ("log", "open") => {
        self.toasts.dismiss_action(action);
        if let Some(f) = self.model.log_file.clone() {
          self.glue.push(GlueRequest::OpenFile(f));
        }
      }
      ("reopen", _) => self.reopen(),
      ("project", i) => self.open_project(arg_index(i)),
      ("project-pick", _) => self.pick_for_project(),
      ("open-folder", _) => self.open_folder_dialog(),
      ("project-browse", _) => self.pick_folder(FolderPurpose::AddToProject),
      ("folder-browse", _) => self.pick_folder(FolderPurpose::AddToSession),
      ("project-unpick", i) => {
        let i = arg_index(i);
        if i < self.new_project.len() {
          self.new_project.remove(i);
        }
      }
      ("project-ro", i) => {
        if let Some(f) = self.new_project.get_mut(arg_index(i)) {
          f.1 = !f.1;
        }
      }
      ("project-create", _) => self.create_project(),
      ("project-open", _) => {
        if let Some(l) = Launch::folders(&self.new_project) {
          self.new_project.clear();
          self.open_request = Some(self.with_start_provider(l));
        }
      }
      ("folders", _) => self.open_popover("folders", |m| m.open_folders()),
      ("folder-add", _) => self.add_folder(),
      ("folder-open-file", _) => self.open_typed_file(),
      ("folder-ro", _) => self.folder_read_only = !self.folder_read_only,
      ("folder-remove", i) => {
        let name = self
          .model
          .folders()
          .get(arg_index(i))
          .map(|f| f.name.clone());
        if let Some(name) = name {
          self.model.folders_remove(&name);
        }
      }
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
        match tab_bar::parse_action(action) {
          Some((view::TABS_ID, TabBarAction::Select(i))) => {
            self.switch_session(i);
            return true;
          }
          Some((view::TABS_ID, TabBarAction::Close(i))) => {
            self.close_session(i);
            return true;
          }
          _ => {}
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
    if let Some((x0, w0)) = self.sidebar_drag {
      // The edge follows the pointer; the sidebar grows to the left.
      let max = (self.size.x * 0.5).clamp(crate::start::SIDEBAR_MIN, 9999.0);
      let w = (w0 + x0 - pos.x).clamp(
        crate::start::SIDEBAR_MIN,
        crate::start::SIDEBAR_MAX.min(max),
      );
      self.settings.sidebar_width = w.round();
      return;
    }
    if self.memory_drag_move(pos) {
      return;
    }
    let hit = self.hit(pos);
    // A title cut to its card: the whole of it.
    if let Some(action) = hit.as_deref()
      && let Some(id) = view::titles::parse_action(action)
      && let Some(whole) = self
        .shown()
        .items()
        .iter()
        .find(|i| i.id == id)
        .and_then(|i| view::titles::whole(&i.entry))
    {
      self.tooltips.set(action, whole);
    }
    // A step of the task list cut to its row: the whole step.
    if let Some(action) = hit.as_deref()
      && let Some(whole) =
        view::tasks::whole(self.shown().shown_tasks(), action)
    {
      self.tooltips.set(action, whole);
    }
    // A file's link on a line of work: its whole path.
    if let Some(action) = hit.as_deref()
      && let Some((_, url)) = gloomy_core::markdown::parse_link_action(action)
      && let Some(path) = url.strip_prefix(view::FILE_LINK)
    {
      self.tooltips.set(
        action,
        format!(
          "{}  ·  opens in the editor",
          view::titles::plain_markdown(path)
        ),
      );
    }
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
      use gloomy_core::text_area::{
        COPY_ACTION, COPY_CODE_ACTION, SELECT_ALL_ACTION,
      };
      let text = [COPY_ACTION, COPY_CODE_ACTION, SELECT_ALL_ACTION];
      if menu.contains(&action) && !text.contains(&action.as_str()) {
        self.click(&action);
        return;
      }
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
      && self.memory_press(&action, pos, mods)
    {
      return;
    }
    if self.hit(pos).as_deref() == Some("sidebar:resize") {
      // Dragging the sidebar's edge changes its width.
      self.sidebar_drag = Some((pos.x, self.settings.sidebar_width));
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
      if action == "about-copy" {
        self.copy_about(clip);
        return;
      }
      if action == "cfg-key-paste" {
        self.paste_key(clip);
        return;
      }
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
    if self.sidebar_drag.take().is_some() {
      self.settings_changed = true;
      return;
    }
    if self.memory_release(pos) {
      self.sync_asked();
      return;
    }
    let mut interaction = std::mem::take(&mut self.interaction);
    if let Some(t) = self.pointer_tree() {
      handle_pointer_event(t, &mut interaction, PointerEvent::Up { pos });
    }
    self.interaction = interaction;
  }

  /// The wheel at `pos`; positive `dy` scrolls towards the end.
  pub fn scroll(&mut self, pos: Vec2, dy: f32) {
    self.scroll_by(pos, Vec2::new(0.0, dy));
  }

  /// The wheel at `pos`, both ways: positive `delta.x` scrolls right
  /// (an editor whose long lines do not wrap), positive `delta.y`
  /// towards the end.
  pub fn scroll_by(&mut self, pos: Vec2, delta: Vec2) {
    let field = self
      .editor
      .as_ref()
      .and_then(|e| e.tab())
      .map(|t| t.field())
      .unwrap_or_default();
    let mut interaction = std::mem::take(&mut self.interaction);
    if let Some(t) = self.pointer_tree() {
      // Sideways only in the editors: the rest of the window does not
      // scroll sideways, and a touchpad's slightly diagonal swipe must
      // not move it.
      let in_editor = [view::instructions::INSTR_ID, field.as_str()]
        .iter()
        .any(|id| {
          gloomy_core::text_area::absolute_bounds(t, &interaction, id)
            .is_some_and(|b| {
              pos.x >= b.x
                && pos.x <= b.x + b.width
                && pos.y >= b.y
                && pos.y <= b.y + b.height
            })
        });
      let dx = if in_editor { delta.x } else { 0.0 };
      if delta.y != 0.0 || dx != 0.0 {
        scroll_at(t, &mut interaction, pos, Vec2::new(dx, delta.y));
      }
    }
    self.interaction = interaction;
    self.clamp_scrolling();
  }

  /// The transcript of the tab on show.
  pub fn shown(&self) -> &Transcript {
    self.model.shown()
  }
}

/// The tooltips of the buttons that are always there. Keys show as
/// keycaps.
fn static_tooltips() -> Tooltips {
  let mut t = static_tooltips_base();
  for (action, tip) in view::attach::tooltips() {
    t.set(action, tip);
  }
  t
}

fn static_tooltips_base() -> Tooltips {
  let mut t = Tooltips::new();
  for (action, text) in [
    ("send", "Send (<kbd>Enter</kbd>)"),
    ("cancel", "Stop (<kbd>Esc</kbd>)"),
    ("models", "Model, effort and mode <kbd>Ctrl+M</kbd>"),
    ("settings", "Providers, keys and settings <kbd>Ctrl+,</kbd>"),
    (
      "open-folder",
      "Choose a folder with the system's dialog <kbd>Ctrl+O</kbd>",
    ),
    (
      "project-browse",
      "Choose a folder for a project of several folders",
    ),
    ("folder-browse", "Choose a folder with the system's dialog"),
    ("cfg-close", "Back <kbd>Esc</kbd>"),
    (
      "sessions",
      "Saved conversations: search, resume, rename <kbd>Ctrl+O</kbd>",
    ),
    (
      "new",
      "A new conversation; this one stays saved <kbd>Ctrl+N</kbd>",
    ),
    ("memory", "What chook remembers <kbd>Ctrl+Shift+M</kbd>"),
    (
      "board",
      "The team board: what the helpers and the orchestrator posted \
       <kbd>Ctrl+Shift+B</kbd>",
    ),
    ("board:open", "Open the team board <kbd>Ctrl+Shift+B</kbd>"),
    ("board-close", "Back to the conversation <kbd>Esc</kbd>"),
    ("board-read-all", "Mark every entry as read"),
    ("board-unshow", "Close the entry <kbd>Esc</kbd>"),
    ("mem-editor", "Open the note in the editor"),
    ("splash:keys", view::KEYS_HINT),
    (
      "splash:details",
      "The sandbox, the model and the session's notes",
    ),
    (
      "instructions",
      "Your standing instructions (CHOOK.md) <kbd>Ctrl+Shift+I</kbd>",
    ),
    ("instr-save", "Save the file <kbd>Ctrl+S</kbd>"),
    ("mem-editor", "Edit the note's text in the editor"),
    (
      "instr-editor",
      "Open it in the editor, beside the conversation",
    ),
    (
      "editor:preview",
      "Markdown's preview beside the text <kbd>Ctrl+P</kbd>",
    ),
    (
      "editor:max",
      "The editor in the conversation's place, or beside it \
       <kbd>Ctrl+Shift+E</kbd>",
    ),
    (
      "editor:hide",
      "Back to the conversation; the tabs stay <kbd>Esc</kbd> \
       (<kbd>Ctrl+E</kbd> shows them again)",
    ),
    ("editor:save", "Save <kbd>Ctrl+S</kbd>"),
    ("editor:goto", "Go to a line <kbd>Ctrl+L</kbd>"),
    ("editor:find-opt:case", "Match case <kbd>Alt+C</kbd>"),
    ("editor:find-opt:word", "Whole words <kbd>Alt+W</kbd>"),
    (
      "editor:find-opt:regex",
      "Regular expression <kbd>Alt+R</kbd>",
    ),
    (
      "editor:find-next",
      "Next match <kbd>Enter</kbd> <kbd>F3</kbd>",
    ),
    (
      "editor:find-prev",
      "Previous match <kbd>Shift+Enter</kbd> <kbd>Shift+F3</kbd>",
    ),
    ("editor:find-close", "Close the bar <kbd>Esc</kbd>"),
    ("editor:replace", "Replace <kbd>Ctrl+H</kbd>"),
    ("editor:replace-one", "Replace this match <kbd>Enter</kbd>"),
    (
      "editor:replace-all",
      "Replace every match <kbd>Ctrl+Enter</kbd>",
    ),
    ("editor:send", "Send the message <kbd>Ctrl+Enter</kbd>"),
    (
      "editor:apply",
      "The text back into the message field <kbd>Ctrl+S</kbd>",
    ),
    (
      "editor-opt:numbers",
      "Line numbers on the left; a click on one selects the line",
    ),
    (
      "editor-opt:wrap",
      "Long lines wrap at the edge, or run on and scroll sideways",
    ),
    ("instr-revert", "Back to the file as it is saved"),
    (
      "instr-preview",
      "The text, or how it reads <kbd>Ctrl+P</kbd>",
    ),
    (
      "instr-reload",
      "Take the version saved elsewhere; yours goes",
    ),
    (
      "instr-overwrite",
      "Save yours over the version saved elsewhere",
    ),
    ("helper:cancel", "Stop this helper; its work so far is kept"),
    (
      "helper:merge",
      "Bring this helper's changes into the project (asks first, except \
       in yolo mode)",
    ),
    ("helper:drop", "Delete this helper's workspace (asks first)"),
    ("helper:rename", "Give this helper another short name"),
    ("approve:y", "Yes, this once <kbd>Y</kbd>"),
    (
      "approve:s",
      "Yes, and to every such call for the session <kbd>S</kbd>",
    ),
    (
      "approve:p",
      "Yes, and add a permanent rule <kbd>P</kbd> (asks first)",
    ),
    ("approve:n", "No <kbd>N</kbd>"),
    ("approve:d", "No, and tell the model why <kbd>D</kbd>"),
    ("approve:confirm", "Go ahead <kbd>Enter</kbd>"),
    ("approve:back", "Back to the answers <kbd>Esc</kbd>"),
    ("diff:toggle", "Show the whole change, or less of it"),
    ("approval:show", "Show the question where it was asked"),
    ("mem-new", "Write a note chook keeps"),
    (
      "sidebar:toggle",
      "The agents and workspaces of this session <kbd>Ctrl+B</kbd>",
    ),
    (
      "sidebar:resize",
      "Drag to make the sidebar wider or narrower",
    ),
    ("app-menu", "Tabs, the sidebar and your instructions"),
    (view::GO_CHAT, "Back to the conversation"),
    (view::BACK_CHAT, "Back to the conversation <kbd>Esc</kbd>"),
    (
      "tab:new",
      "A new tab: another folder or conversation <kbd>Ctrl+T</kbd>",
    ),
    ("prune", "Delete every merged workspace (asks first)"),
    ("here:open", "This folder again, in a session of its own"),
    ("here:resume", "Pick a saved conversation of this folder"),
    ("panel:close", "Close the panel <kbd>Esc</kbd>"),
    (
      "ws-merge",
      "Bring its changes into your repositories (asks first, except in \
       yolo mode)",
    ),
    (
      "ws-resume",
      "Give it its next task: type it in the message field",
    ),
    ("ws-rename", "Give the workspace another short name"),
    ("ws-drop", "Delete the workspace's folder (asks first)"),
    ("ws-prune", "Delete every merged workspace (asks first)"),
    (
      "ws-prune-stale",
      "Delete the stale workspaces: finished, never merged, unchanged for \
       a while (asks first)",
    ),
    ("ws-confirm", "Go ahead <kbd>Enter</kbd>"),
    ("ws-back", "Keep it <kbd>Esc</kbd>"),
    ("mem-edit", "Change this note"),
    ("mem-forget", "Forget: delete for good <kbd>Del</kbd>"),
    (
      "mem-mode:layers",
      "The layers side by side; drag a note to another one",
    ),
    (
      "mem-mode:graph",
      "How the notes link to each other and to files",
    ),
    ("memory-close", "Back to the conversation <kbd>Esc</kbd>"),
    ("mem-untick", "Untick every note"),
    ("mem-unselect", "Close the note <kbd>Esc</kbd>"),
    (
      "documents",
      "Large files the model searches instead of reading whole",
    ),
    (
      "doc-project",
      "Let later conversations in this project search it",
    ),
    ("doc-global", "Let every later conversation search it"),
    (
      "doc-forget",
      "Delete this document and its index (asks first)",
    ),
    ("doc-cancel", "Keep it <kbd>Esc</kbd>"),
    ("rename-helper", "Rename <kbd>Enter</kbd>"),
    ("rename-helper:cancel", "Keep the name <kbd>Esc</kbd>"),
  ] {
    t.set(action, text);
  }
  t
}

/// The tooltip of an action on a sidebar entry.
fn verb_tip(verb: &str) -> &'static str {
  match verb {
    "cancel" => "Stop it; its work so far is kept",
    "merge" => {
      "Bring its changes into the project (asks first, except in yolo mode)"
    }
    "resume" => "Give it its next task, in the message field",
    "rename" => "Give it another short name",
    "drop" => "Delete its workspace (asks first)",
    _ => "Show it",
  }
}

/// Brings the cards of `cache` up to date with `t`: new entries get
/// cards, changed ones are rebuilt keeping their Markdown caches (so a
/// streaming answer is parsed incrementally), removed ones go.
fn sync(cache: &mut ListCache, t: &Transcript, theme: &Theme, width: f32) {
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
        old.get_mut(j).and_then(Option::take).unwrap_or_else(|| {
          view::entry_widget(item, theme, width, t.title_open(item.id))
        })
      }
      Some(j) => {
        kept += 1;
        changed.push(i);
        let mut new =
          view::entry_widget(item, theme, width, t.title_open(item.id));
        if let Some(o) = old.get_mut(j).and_then(Option::take) {
          keep_markdown(o, &mut new);
        }
        new
      }
      None => view::entry_widget(item, theme, width, t.title_open(item.id)),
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
      width,
      bounds,
      ..
    } => {
      if let Some(mut o) = old.remove(id.as_str()) {
        if let Widget::Markdown {
          source: os,
          style: ost,
          width: ow,
          bounds: ob,
          ..
        } = &mut o
        {
          *os = std::mem::take(source);
          if ost != style {
            *ost = style.clone();
          }
          // A title's line, placed by hand at the width it was cut to.
          if width.is_some() {
            *ow = *width;
            *ob = *bounds;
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

/// The key of a press in a list: as [`plain_key`], with Ctrl+N as ↓ and
/// Ctrl+P as ↑ (as in terminals).
fn list_key(ev: &InputEvent) -> Option<Key> {
  if let InputEvent::Key {
    key: Key::Character(c),
    mods,
    ..
  } = ev
    && mods.ctrl
    && !mods.alt
    && !mods.shift
  {
    return match c.as_str() {
      "n" | "N" => Some(Key::Down),
      "p" | "P" => Some(Key::Up),
      _ => None,
    };
  }
  plain_key(ev)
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

/// Ctrl+V (Cmd+V on macOS).
fn paste_chord(ev: &InputEvent) -> bool {
  match ev {
    InputEvent::Key {
      key: Key::Character(c),
      mods,
      ..
    } => {
      mods.command() && !mods.alt && !mods.shift && c.eq_ignore_ascii_case("v")
    }
    _ => false,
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
#[cfg(test)]
mod tests_attach;
#[cfg(test)]
mod tests_board;
#[cfg(test)]
mod tests_editor;
#[cfg(test)]
mod tests_open;
#[cfg(test)]
mod tests_provider_list;
#[cfg(test)]
mod tests_providers;
#[cfg(test)]
mod tests_sandbox;
#[cfg(test)]
mod tests_sizes;
#[cfg(test)]
mod tests_titles;

/// The app menu's lines for the project's hooks that wait for approval.
fn hook_menu_items(
  hooks: &[chook_protocol::HookInfo],
) -> Vec<gloomy_core::overlay::MenuItem> {
  use gloomy_core::overlay::MenuItem;
  hooks
    .iter()
    .filter(|h| h.state == chook_protocol::HookState::NeedsApproval)
    .map(|h| {
      MenuItem::new(
        format!(
          "{}  Approve hook {}…  ({}, project)",
          ui_icon::Zap,
          h.name,
          h.event
        ),
        format!("hook:approve:{}", h.name),
      )
    })
    .collect()
}

/// The app menu's lines for the custom commands: a click puts one in
/// the composer.
fn custom_menu_items(
  commands: &[chook_protocol::CustomCommandInfo],
) -> Vec<gloomy_core::overlay::MenuItem> {
  use gloomy_core::overlay::MenuItem;
  commands
    .iter()
    .take(12)
    .map(|c| {
      let what = c
        .description
        .as_deref()
        .map(|d| {
          let short: String = d.chars().take(48).collect();
          format!("  {short}")
        })
        .unwrap_or_default();
      MenuItem::new(
        format!("{}  /{}{what}", ui_icon::WandSparkles, c.name),
        format!("slash:{}", c.name),
      )
    })
    .collect()
}

/// The app menu's lines for the session's MCP servers: what can be done
/// with each, by its state.
fn mcp_menu_items(
  servers: &[chook_protocol::McpServerInfo],
) -> Vec<gloomy_core::overlay::MenuItem> {
  use chook_protocol::McpState;
  use gloomy_core::overlay::MenuItem;
  servers
    .iter()
    .map(|s| {
      let n = s.tools.len();
      let tools = format!("{n} tool{}", if n == 1 { "" } else { "s" });
      let (verb, text) = match s.state {
        McpState::NeedsApproval => {
          ("approve", format!("Approve MCP {}…  (project)", s.name))
        }
        McpState::Off => ("on", format!("Switch on MCP {}", s.name)),
        McpState::Failed => {
          ("restart", format!("Restart MCP {}  (failed)", s.name))
        }
        McpState::Starting => {
          ("off", format!("Switch off MCP {}  (starting)", s.name))
        }
        McpState::Ready => {
          ("off", format!("Switch off MCP {}  ({tools})", s.name))
        }
      };
      MenuItem::new(
        format!("{}  {text}", ui_icon::Cpu),
        format!("mcp:{verb}:{}", s.name),
      )
    })
    .collect()
}
