//! Several sessions in one window. Each tab is a session: a project
//! folder with its own `chook serve` process, conversation, helpers,
//! sidebar and status line.
//!
//! The session on show lives in the app's own fields, so everything
//! else works on it as if it were the only one. The others are parked:
//! their fields are swapped out into a [`Parked`] and back in when they
//! are shown, or for a moment while they take in what their engine sent
//! ([`App::pump_session`]). A parked session's question becomes a badge
//! on its tab and a toast with a "Show" button.

use super::*;

/// What a session keeps while another one is on show: the per-session
/// fields of [`App`].
#[derive(Debug)]
pub(crate) struct Parked {
  id: u64,
  screen: Screen,
  model: Model,
  dir: Option<PathBuf>,
  lists: HashMap<Tab, ListCache>,
  list_tab: Option<Tab>,
  composer: String,
  reason: String,
  rename: String,
  sessions_query: String,
  helper_name: String,
  path_input: String,
  mem_name: String,
  mem_desc: String,
  mem_body: String,
  ws_text: String,
  instr_text: String,
  drafts: Vec<crate::attach::Draft>,
  editor: Option<super::EditorPane>,
  confirm_blind: bool,
  lightbox: Option<(String, String)>,
  popover_anchor: Option<String>,
  asked: Option<(u64, Option<String>)>,
  active_card: Option<(Tab, u64)>,
  unfolded: HashSet<(Tab, u64)>,
  last_tab: Tab,
  tab_direction: f32,
  turn_started: Option<f64>,
  helper_started: HashMap<String, f64>,
  resume_after_start: bool,
  auto_shown: bool,
  alerted: Option<(u64, Option<String>)>,
  open_request: Option<Launch>,
  launch: Option<Launch>,
  start_fix: super::StartFix,
  folder_input: String,
  folder_read_only: bool,
  close_request: bool,
  focused: Option<String>,
}

impl Parked {
  /// A session with nothing in it yet, showing `screen`.
  pub(crate) fn new(id: u64, screen: Screen) -> Parked {
    let focused = match screen {
      Screen::Choose { .. } => PATH_ID,
      Screen::Session => COMPOSER_ID,
    };
    Parked {
      id,
      screen,
      model: Model::new(),
      dir: None,
      lists: HashMap::new(),
      list_tab: None,
      composer: String::new(),
      reason: String::new(),
      rename: String::new(),
      sessions_query: String::new(),
      helper_name: String::new(),
      path_input: String::new(),
      mem_name: String::new(),
      mem_desc: String::new(),
      mem_body: String::new(),
      ws_text: String::new(),
      instr_text: String::new(),
      drafts: Vec::new(),
      editor: None,
      confirm_blind: false,
      lightbox: None,
      popover_anchor: None,
      asked: None,
      active_card: None,
      unfolded: HashSet::new(),
      last_tab: Tab::Main,
      tab_direction: 1.0,
      turn_started: None,
      helper_started: HashMap::new(),
      resume_after_start: false,
      auto_shown: false,
      alerted: None,
      open_request: None,
      launch: None,
      start_fix: super::StartFix::default(),
      folder_input: String::new(),
      folder_read_only: false,
      close_request: false,
      focused: Some(focused.into()),
    }
  }
}

/// One session: its id and, while it is not on show, its state.
#[derive(Debug)]
pub(crate) struct SessionSlot {
  pub(crate) id: u64,
  parked: Option<Box<Parked>>,
}

impl SessionSlot {
  /// The slot of the session on show.
  pub(crate) fn active(id: u64) -> SessionSlot {
    SessionSlot { id, parked: None }
  }
}

/// How a tab looks: its title, folder and state.
#[derive(Debug, Clone, PartialEq)]
pub struct TabInfo {
  pub id: u64,
  pub title: String,
  pub dir: Option<PathBuf>,
  /// A question waits in it.
  pub waiting: bool,
  /// A turn or a helper runs in it.
  pub busy: bool,
  /// Its engine stopped or did not start.
  pub failed: bool,
}

impl App {
  /// Exchanges the fields of the session on show with `p`'s.
  pub(crate) fn swap_session(&mut self, p: &mut Parked) {
    use std::mem::swap;
    swap(&mut self.session_id, &mut p.id);
    swap(&mut self.screen, &mut p.screen);
    swap(&mut self.model, &mut p.model);
    swap(&mut self.dir, &mut p.dir);
    swap(&mut self.lists, &mut p.lists);
    swap(&mut self.list_tab, &mut p.list_tab);
    swap(&mut self.composer, &mut p.composer);
    swap(&mut self.reason, &mut p.reason);
    swap(&mut self.rename, &mut p.rename);
    swap(&mut self.sessions_query, &mut p.sessions_query);
    swap(&mut self.helper_name, &mut p.helper_name);
    swap(&mut self.path_input, &mut p.path_input);
    swap(&mut self.mem_name, &mut p.mem_name);
    swap(&mut self.mem_desc, &mut p.mem_desc);
    swap(&mut self.mem_body, &mut p.mem_body);
    swap(&mut self.ws_text, &mut p.ws_text);
    swap(&mut self.instr_text, &mut p.instr_text);
    swap(&mut self.drafts, &mut p.drafts);
    swap(&mut self.editor, &mut p.editor);
    swap(&mut self.confirm_blind, &mut p.confirm_blind);
    swap(&mut self.lightbox, &mut p.lightbox);
    swap(&mut self.popover_anchor, &mut p.popover_anchor);
    swap(&mut self.asked, &mut p.asked);
    swap(&mut self.active_card, &mut p.active_card);
    swap(&mut self.unfolded, &mut p.unfolded);
    swap(&mut self.last_tab, &mut p.last_tab);
    swap(&mut self.tab_direction, &mut p.tab_direction);
    swap(&mut self.turn_started, &mut p.turn_started);
    swap(&mut self.helper_started, &mut p.helper_started);
    swap(&mut self.resume_after_start, &mut p.resume_after_start);
    swap(&mut self.auto_shown, &mut p.auto_shown);
    swap(&mut self.alerted, &mut p.alerted);
    swap(&mut self.open_request, &mut p.open_request);
    swap(&mut self.launch, &mut p.launch);
    swap(&mut self.start_fix, &mut p.start_fix);
    swap(&mut self.folder_input, &mut p.folder_input);
    swap(&mut self.folder_read_only, &mut p.folder_read_only);
    swap(&mut self.close_request, &mut p.close_request);
    swap(&mut self.interaction.focused_id, &mut p.focused);
  }

  /// The id of the session on show.
  pub fn session_id(&self) -> u64 {
    self.session_id
  }

  /// How many sessions (tabs) there are.
  pub fn session_count(&self) -> usize {
    self.sessions.len()
  }

  /// The index of the session on show in tab order.
  pub fn session_index(&self) -> usize {
    self
      .sessions
      .iter()
      .position(|s| s.id == self.session_id)
      .unwrap_or(0)
  }

  /// The ids of all sessions, in tab order.
  pub fn session_ids(&self) -> Vec<u64> {
    self.sessions.iter().map(|s| s.id).collect()
  }

  /// Runs `f` on session `id` as if it were on show, without showing it.
  /// None when there is no such session.
  pub fn with_session<R>(
    &mut self,
    id: u64,
    f: impl FnOnce(&mut App) -> R,
  ) -> Option<R> {
    if id == self.session_id {
      return Some(f(self));
    }
    let i = self.sessions.iter().position(|s| s.id == id)?;
    let mut p = self.sessions[i].parked.take()?;
    self.swap_session(&mut p);
    let out = f(self);
    self.swap_session(&mut p);
    self.sessions[i].parked = Some(p);
    Some(out)
  }

  /// The tabs, in order: titles and states.
  pub fn tabs(&self) -> Vec<TabInfo> {
    let current = self.session_id;
    let ids = self.session_ids();
    let mut out = Vec::new();
    for id in ids {
      let info = if id == current {
        tab_info(id, &self.screen, &self.model, self.dir.as_deref())
      } else {
        let slot = self.sessions.iter().find(|s| s.id == id);
        match slot.and_then(|s| s.parked.as_deref()) {
          Some(p) => tab_info(id, &p.screen, &p.model, p.dir.as_deref()),
          None => continue,
        }
      };
      out.push(info);
    }
    out
  }

  /// The tab bar shows: always, never, or with several sessions.
  pub fn tab_bar_shown(&self) -> bool {
    match self.settings.tabs {
      TabsMode::Always => true,
      TabsMode::Never => false,
      TabsMode::Auto => self.sessions.len() > 1,
    }
  }

  /// Opens a new tab with the folder choice: the recent folders, this
  /// tab's folder again, or one of its saved conversations. With the
  /// tab bar switched off there are no other tabs.
  pub fn new_tab(&mut self) {
    if self.settings.tabs == TabsMode::Never {
      self.toasts.push(
        format!(
          "{}  Tabs are switched off (menu, or `tabs` in the \
           settings file)",
          ui_icon::Info
        ),
        ToastKind::Info,
        5.0,
      );
      return;
    }
    let id = self.next_session_id;
    self.next_session_id += 1;
    let here = self.dir.clone().filter(|_| self.screen == Screen::Session);
    let screen = Screen::Choose {
      recent: self.recent.clone(),
      error: None,
      notice: None,
      here,
    };
    let at = self.session_index() + 1;
    let mut slot = SessionSlot::active(id);
    slot.parked = Some(Box::new(Parked::new(id, screen)));
    self.sessions.insert(at, slot);
    self.switch_session(at);
  }

  /// Shows session `i` (tab order).
  pub fn switch_session(&mut self, i: usize) {
    let Some(target) = self.sessions.get(i).map(|s| s.id) else {
      return;
    };
    if target == self.session_id {
      return;
    }
    let from = self.session_index();
    let Some(mut p) = self.sessions[i].parked.take() else {
      return;
    };
    self.menu = None;
    self.confirm_close = None;
    self.interaction.text_selections.clear();
    self.interaction.list_selections.clear();
    self.swap_session(&mut p);
    self.sessions[from].parked = Some(p);
    // Its question was announced; the toast is not needed any more.
    self
      .toasts
      .dismiss_action(&format!("session:show:{target}"));
    self.ui = Widget::container();
    self.overlay = None;
    self.sync_asked();
    // Built at once, so keys typed before the next frame find their
    // field.
    self.rebuild();
  }

  /// The next (or previous) session.
  pub fn cycle_session(&mut self, forward: bool) {
    let n = self.sessions.len();
    if n < 2 {
      return;
    }
    let i = self.session_index();
    self.switch_session(if forward {
      (i + 1) % n
    } else {
      (i + n - 1) % n
    });
  }

  /// Closes session `i`; asks first while a turn or helpers run in it.
  pub fn close_session(&mut self, i: usize) {
    let Some(id) = self.sessions.get(i).map(|s| s.id) else {
      return;
    };
    let busy = self
      .with_session(id, |a| {
        a.model.ready()
          && (a.model.busy() || a.model.helpers.iter().any(|h| h.active()))
      })
      .unwrap_or(false);
    if busy && self.confirm_close != Some(id) {
      self.confirm_close = Some(id);
      return;
    }
    self.close_session_now(id);
  }

  /// The session waiting for a yes to close, if any.
  pub fn close_asked(&self) -> Option<u64> {
    self.confirm_close
  }

  /// Closes session `id` at once: its engine is asked to stop (the glue
  /// sends what [`take_closed`](Self::take_closed) returns and then ends
  /// the process). The last session goes back to the folder choice.
  pub fn close_session_now(&mut self, id: u64) {
    self.confirm_close = None;
    let Some(i) = self.sessions.iter().position(|s| s.id == id) else {
      return;
    };
    let requests = self
      .with_session(id, |a| {
        a.model.shutdown();
        a.model.take_outbox()
      })
      .unwrap_or_default();
    let started = self
      .with_session(id, |a| a.screen == Screen::Session)
      .unwrap_or(false);
    if started {
      self.closed.push((id, requests));
    }
    self.toasts.dismiss_action(&format!("session:show:{id}"));
    if self.sessions.len() == 1 {
      // The window stays: the folder choice, in a fresh session.
      let fresh = self.next_session_id;
      self.next_session_id += 1;
      self.sessions[0].id = fresh;
      let recent = self.recent.clone();
      self.reset_session(Screen::Choose {
        recent,
        error: None,
        notice: None,
        here: None,
      });
      self.session_id = fresh;
      return;
    }
    if id == self.session_id {
      let next = if i + 1 < self.sessions.len() {
        i + 1
      } else {
        i - 1
      };
      self.switch_session(next);
    }
    self.sessions.retain(|s| s.id != id);
  }

  /// Takes in what session `id`'s engine delivered. A parked session's
  /// notices become toasts that name it, and its new question a toast
  /// that leads to it.
  pub fn pump_session(
    &mut self,
    id: u64,
    incoming: impl IntoIterator<Item = Incoming>,
  ) {
    if id == self.session_id {
      self.pump(incoming);
      return;
    }
    let incoming: Vec<Incoming> = incoming.into_iter().collect();
    let label = self
      .tabs()
      .into_iter()
      .find(|t| t.id == id)
      .map(|t| t.title)
      .unwrap_or_default();
    self.toast_prefix = Some(format!("**{label}**: "));
    let alert = self.with_session(id, |a| {
      a.pump(incoming);
      let now = a
        .model
        .approvals
        .front()
        .map(|x| (x.req.id, x.helper.clone()));
      if now.is_some() && now != a.alerted {
        a.alerted = now;
        let asked = a.model.approvals.front()?;
        let who = match &asked.helper {
          Some(h) => format!("helper **{h}**"),
          None => "chook".into(),
        };
        return Some(format!("{who} asks: {}", asked.req.title));
      }
      if now.is_none() {
        a.alerted = None;
      }
      None
    });
    self.toast_prefix = None;
    if let Some(Some(what)) = alert {
      self.toasts.push_with_action(
        format!("{}  **{label}**: {what}", ui_icon::ShieldAlert),
        ToastKind::Warning,
        15.0,
        "Show",
        format!("session:show:{id}"),
      );
    }
  }

  /// Takes the requests session `id` wants sent.
  pub fn take_outbox_of(&mut self, id: u64) -> Vec<Request> {
    self
      .with_session(id, |a| a.model.take_outbox())
      .unwrap_or_default()
  }

  /// Takes the folders and projects sessions asked to start chook in.
  pub fn take_open_requests(&mut self) -> Vec<(u64, Launch)> {
    let mut out = Vec::new();
    for id in self.session_ids() {
      if let Some(Some(l)) = self.with_session(id, |a| a.open_request.take()) {
        out.push((id, l));
      }
    }
    out
  }

  /// Takes the `chook project` commands the sessions asked for.
  pub fn take_project_ops(
    &mut self,
  ) -> Vec<(u64, Vec<String>, Option<Launch>)> {
    std::mem::take(&mut self.project_ops)
  }

  /// Takes the sessions that went back to the folder choice (their
  /// process is to be closed).
  pub fn take_close_requests(&mut self) -> Vec<u64> {
    let mut out = Vec::new();
    for id in self.session_ids() {
      let asked = self
        .with_session(id, |a| std::mem::take(&mut a.close_request))
        .unwrap_or(false);
      if asked {
        out.push(id);
      }
    }
    out
  }

  /// Takes the sessions closed since the last call, with their last
  /// requests.
  pub fn take_closed(&mut self) -> Vec<(u64, Vec<Request>)> {
    std::mem::take(&mut self.closed)
  }

  /// Session `id` runs chook as `launch` says now.
  pub fn session_started(&mut self, id: u64, launch: &Launch) {
    self.with_session(id, |a| {
      let resume = a.resume_after_start;
      a.start_session(&launch.dir);
      a.resume_after_start = resume;
      // With a restart's folders: "Restart chook" brings them back.
      a.launch = Some(launch.clone());
    });
  }

  /// Starting chook for session `id` failed: back to its folder choice.
  pub fn session_failed(&mut self, id: u64, why: String) {
    let recent = self.recent.clone();
    self.with_session(id, |a| a.back_to_choice(recent, Some(why)));
  }

  /// Every session asks its engine to stop (the window closes): their
  /// last requests, by session.
  pub fn shutdown_all(&mut self) -> Vec<(u64, Vec<Request>)> {
    let mut out = self.take_closed();
    for id in self.session_ids() {
      if let Some(r) = self.with_session(id, |a| {
        a.model.shutdown();
        a.model.take_outbox()
      }) {
        out.push((id, r));
      }
    }
    out
  }
}

fn tab_info(
  id: u64,
  screen: &Screen,
  model: &Model,
  dir: Option<&Path>,
) -> TabInfo {
  let title = match (screen, dir) {
    (Screen::Session, Some(d)) => d
      .file_name()
      .map(|n| n.to_string_lossy().into_owned())
      .unwrap_or_else(|| d.to_string_lossy().into_owned()),
    _ => "New tab".into(),
  };
  TabInfo {
    id,
    title,
    dir: dir.map(Path::to_path_buf),
    waiting: !model.approvals.is_empty(),
    busy: model.busy() || model.helpers.iter().any(|h| h.active()),
    failed: matches!(
      model.phase,
      crate::model::Phase::Failed(_) | crate::model::Phase::Exited(_)
    ) && *screen == Screen::Session,
  }
}
