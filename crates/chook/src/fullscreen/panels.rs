//! The tabs beside the conversation: the helper agents, the workspaces,
//! the memory, the task list, the team board and the files the session
//! changed. Each is a list with a selection and a row of buttons, filled
//! from the chat's engine over the link (the methods the desktop app
//! uses), and acting through it: either directly (cancel a helper, forget
//! a note) or by running the chat's own command (`/merge NAME`), so that
//! its questions and its output stay in the conversation.

use chook_core::config::tilde;
use chook_protocol as p;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::grid::text_width;
use super::keys::{CTRL, Code, Key};

/// The tabs, in the order of the tab bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tab {
  Chat,
  Agents,
  Memory,
  Workspaces,
  Tasks,
  Board,
  Files,
}

impl Tab {
  pub const ALL: [Tab; 7] = [
    Tab::Chat,
    Tab::Agents,
    Tab::Memory,
    Tab::Workspaces,
    Tab::Tasks,
    Tab::Board,
    Tab::Files,
  ];

  pub fn title(self) -> &'static str {
    match self {
      Tab::Chat => "Chat",
      Tab::Agents => "Agents",
      Tab::Memory => "Memory",
      Tab::Workspaces => "Workspaces",
      Tab::Tasks => "Tasks",
      Tab::Board => "Board",
      Tab::Files => "Files",
    }
  }

  /// The key that picks it in tab mode.
  pub fn letter(self) -> char {
    match self {
      Tab::Chat => 'c',
      Tab::Agents => 'a',
      Tab::Memory => 'm',
      Tab::Workspaces => 'w',
      Tab::Tasks => 't',
      Tab::Board => 'b',
      Tab::Files => 'f',
    }
  }

  pub fn index(self) -> usize {
    Tab::ALL.iter().position(|t| *t == self).unwrap_or(0)
  }

  pub fn next(self, back: bool) -> Tab {
    let n = Tab::ALL.len();
    let i = self.index();
    Tab::ALL[if back { (i + n - 1) % n } else { (i + 1) % n }]
  }
}

/// What an answer from the engine is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Want {
  Status,
  Helpers,
  Workspaces,
  Board,
  Layers,
  Facts {
    layer: String,
    label: String,
  },
  Fact(String),
  Recall(String),
  Checkpoints,
  /// An action: say this when it worked, then look again.
  Done(String),
}

/// What the full screen is to do.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
  /// Bytes for the chat, as if typed.
  Forward(Vec<u8>),
  /// Ask the engine.
  Rpc(Want, &'static str, Value),
  /// Run a line in the chat (`/merge login`).
  Command(String),
  /// Put text into the chat's box.
  Type(String),
  /// Copy to the clipboard.
  Copy(String),
  /// A short note in the hint bar.
  Toast(String),
  /// Show this tab.
  Show(Tab),
  /// The diff of a file, for the Files tab.
  Diff(String),
  /// Ctrl+Z.
  Suspend,
}

/// What a span of text means, for its colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
  Text,
  Dim,
  Accent,
  Good,
  Bad,
  Warn,
  Bold,
}

pub type Span = (String, Role);

/// A button of a tab: the key that does the same (`Enter/w`: either),
/// and its word. They are shown in the hint bar (or under the list).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Button {
  pub key: &'static str,
  pub label: &'static str,
  pub act: Act,
}

/// The actions of the buttons and keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
  Open,
  Back,
  Watch,
  Cancel,
  Merge,
  Drop,
  Rename,
  Message,
  Answer,
  Resume,
  Forget,
  Done,
  Describe,
  Search,
  Keep,
  Undo,
  Rewind,
  Refresh,
  /// Delete the merged workspaces (asks first).
  Prune,
  /// Delete the stale workspaces, unmerged work included (asks first).
  PruneStale,
  /// The facts of the next knowledge layer (Tab in the Memory tab).
  NextLayer,
  PrevLayer,
}

/// A tab's content, ready to be drawn.
#[derive(Debug, Clone, Default)]
pub struct Sheet {
  pub heading: Vec<Span>,
  pub rows: Vec<Vec<Span>>,
  /// The highlighted row; None for a text view.
  pub selected: Option<usize>,
  /// For a text view: the first row shown.
  pub scroll: usize,
  pub buttons: Vec<Button>,
  /// Shown instead of rows when there are none.
  pub empty: Option<String>,
}

/// A question in the button row: `drop api? y/n`, or a line to type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Ask {
  Confirm {
    text: String,
    then: Pending,
  },
  Line {
    label: String,
    text: String,
    then: Pending,
  },
}

/// What a confirmed question or a typed line does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pending {
  Message(String),
  Answer(String, u64),
  WsMerge(String),
  WsDrop(String),
  WsRename(String),
  WsResume(String),
  /// `workspaces/prune`; true with the stale ones.
  WsPrune(bool),
  Forget(String),
  Describe(String),
  Recall,
  Keep(u64),
}

/// The memory tab's place.
#[derive(Debug, Clone, Default)]
pub enum MemView {
  #[default]
  Layers,
  Facts {
    layer: String,
    label: String,
    facts: Option<Result<Vec<p::MemoryFact>, String>>,
  },
  Recall {
    query: String,
    results: Option<Result<Vec<p::MemoryRecalled>, String>>,
  },
  Fact {
    name: String,
    details: Option<Result<Box<p::MemoryFactDetails>, String>>,
    /// Where to go back to.
    back: Box<MemView>,
  },
}

/// What the engine said, as last asked.
#[derive(Debug, Clone, Default)]
pub struct Data {
  pub status: Option<p::Status>,
  pub helpers: Vec<p::HelperInfo>,
  pub helpers_note: Option<String>,
  pub workspaces: Option<Result<p::WorkspaceList, String>>,
  pub board: Option<Result<p::BoardList, String>>,
  pub layers: Option<Result<p::MemoryLayers, String>>,
  pub checkpoints: Option<Result<p::CheckpointList, String>>,
  /// A file's diff for the Files tab.
  pub diff: Option<(String, Vec<String>)>,
  /// The file of the diff on show changed while it was shown.
  pub diff_changed: bool,
}

impl Data {
  /// Shows `lines` as the diff of `path`; when it was on show already
  /// with other lines, the file changed meanwhile, which the heading
  /// says.
  pub fn show_diff(&mut self, path: String, lines: Vec<String>) {
    let same_file = self.diff.as_ref().is_some_and(|(p, _)| *p == path);
    let changed =
      same_file && self.diff.as_ref().is_some_and(|(_, old)| *old != lines);
    self.diff_changed = changed || (same_file && self.diff_changed);
    self.diff = Some((path, lines));
  }
}

/// The selections and places of the tabs.
#[derive(Debug, Clone, Default)]
pub struct Panels {
  pub data: Data,
  sel: [usize; 7],
  pub memory: MemView,
  /// A text view's scroll (a fact, a diff, a board entry).
  text_scroll: usize,
  /// The board entry or file shown in full.
  pub open_board: Option<u64>,
  pub ask: Option<Ask>,
}

/// One row of the Files tab: a question, or a file it changed.
#[derive(Debug, Clone, PartialEq, Eq)]
enum FileRow {
  Turn(u32, String),
  File(String, p::FileChange),
}

fn word<T: Serialize>(t: &T) -> String {
  match serde_json::to_value(t) {
    Ok(Value::String(s)) => s.replace('_', " "),
    _ => String::new(),
  }
}

fn decode<T: DeserializeOwned>(v: Result<Value, String>) -> Result<T, String> {
  v.and_then(|v| serde_json::from_value(v).map_err(|e| e.to_string()))
}

/// `text` cut to `w` columns, with `…` when cut.
pub fn fit(text: &str, w: usize) -> String {
  if text_width(text) <= w {
    return text.to_string();
  }
  let mut out = String::new();
  let mut used = 0;
  for c in text.chars() {
    let cw = super::grid::char_width(c);
    if used + cw + 1 > w {
      break;
    }
    out.push(c);
    used += cw;
  }
  if w > 0 {
    out.push('…');
  }
  out
}

/// `text` padded or cut to exactly `w` columns.
pub fn pad(text: &str, w: usize) -> String {
  let mut s = fit(text, w);
  let n = text_width(&s);
  s.push_str(&" ".repeat(w.saturating_sub(n)));
  s
}

/// `line` broken at spaces into pieces at most `w` columns wide (a word
/// longer than that is cut).
pub fn wrap_text(line: &str, w: usize) -> Vec<String> {
  let w = w.max(1);
  let mut out = Vec::new();
  let mut cur = String::new();
  for word in line.split(' ') {
    let need =
      text_width(&cur) + usize::from(!cur.is_empty()) + text_width(word);
    if need > w && !cur.is_empty() {
      out.push(std::mem::take(&mut cur));
    }
    if !cur.is_empty() {
      cur.push(' ');
    }
    cur.push_str(word);
    while text_width(&cur) > w {
      let mut used = 0;
      let mut cut = 0;
      for (i, c) in cur.char_indices() {
        let cw = super::grid::char_width(c);
        if used + cw > w && i > 0 {
          break;
        }
        used += cw;
        cut = i + c.len_utf8();
      }
      let rest = cur.split_off(cut);
      out.push(std::mem::replace(&mut cur, rest));
    }
  }
  out.push(cur);
  out
}

fn one_line(text: &str) -> String {
  text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn secs(s: i64) -> String {
  match s {
    s if s < 60 => format!("{s}s"),
    s if s < 3600 => format!("{}m{:02}s", s / 60, s % 60),
    s => format!("{}h{:02}m", s / 3600, (s % 3600) / 60),
  }
}

/// The dot and role of a helper's state.
pub fn state_dot(state: p::HelperState) -> (&'static str, Role) {
  use p::HelperState as S;
  match state {
    S::Created | S::Queued => ("○", Role::Dim),
    S::Running => ("●", Role::Accent),
    S::Done => ("✓", Role::Good),
    S::Merged => ("✓", Role::Dim),
    S::Failed | S::Timeout => ("✗", Role::Bad),
    S::Interrupted | S::Dropped => ("■", Role::Dim),
  }
}

/// The mark and role of a task's state.
pub fn task_mark(state: p::TaskState) -> (&'static str, Role) {
  match state {
    p::TaskState::Done => ("✓", Role::Good),
    p::TaskState::InProgress => ("▸", Role::Accent),
    p::TaskState::Open => ("○", Role::Dim),
    p::TaskState::Blocked => ("!", Role::Bad),
  }
}

const B_BACK: Button = Button {
  key: "Esc",
  label: "back",
  act: Act::Back,
};

const B_WATCH: Button = Button {
  key: "Enter/w",
  label: "watch",
  act: Act::Watch,
};

const B_LAYER: Button = Button {
  key: "Tab",
  label: "next layer",
  act: Act::NextLayer,
};

const B_FORGET: Button = Button {
  key: "x",
  label: "forget",
  act: Act::Forget,
};

const B_DONE: Button = Button {
  key: "t",
  label: "done/open",
  act: Act::Done,
};

impl Button {
  /// True when the letter `c` is (one of) its key(s).
  fn has_letter(&self, c: char) -> bool {
    let mut buf = [0; 4];
    let c: &str = c.encode_utf8(&mut buf);
    self.key == c || self.key.split('/').any(|k| k == c)
  }
}

impl Panels {
  fn sel(&self, tab: Tab) -> usize {
    self.sel[tab.index()]
  }

  fn set_sel(&mut self, tab: Tab, i: usize) {
    self.sel[tab.index()] = i;
  }

  /// What to ask the engine when `tab` is shown (and again now and then
  /// while it is).
  pub fn refresh(&self, tab: Tab) -> Vec<Effect> {
    let mut out = Vec::new();
    match tab {
      Tab::Chat | Tab::Agents | Tab::Tasks => {}
      Tab::Workspaces => out.push(Effect::Rpc(
        Want::Workspaces,
        p::method::WORKSPACES_LIST,
        json!({}),
      )),
      Tab::Board => {
        out.push(Effect::Rpc(Want::Board, p::method::BOARD_LIST, json!({})))
      }
      Tab::Files => out.push(Effect::Rpc(
        Want::Checkpoints,
        p::method::SESSION_CHECKPOINTS,
        json!({}),
      )),
      Tab::Memory => out.extend(self.memory_refresh()),
    }
    out
  }

  fn memory_refresh(&self) -> Vec<Effect> {
    match &self.memory {
      MemView::Layers => vec![Effect::Rpc(
        Want::Layers,
        p::method::MEMORY_LAYERS,
        json!({}),
      )],
      MemView::Facts { layer, label, .. } => vec![Effect::Rpc(
        Want::Facts {
          layer: layer.clone(),
          label: label.clone(),
        },
        p::method::MEMORY_LIST,
        json!({"layer": layer}),
      )],
      MemView::Recall { query, .. } => vec![Effect::Rpc(
        Want::Recall(query.clone()),
        p::method::MEMORY_RECALL,
        json!({"query": query, "limit": 30}),
      )],
      MemView::Fact { name, .. } => vec![Effect::Rpc(
        Want::Fact(name.clone()),
        p::method::MEMORY_GET,
        json!({"name": name}),
      )],
    }
  }

  /// Takes an answer of the engine; effects to follow (a toast, a new
  /// look after an action).
  pub fn answer(
    &mut self,
    tab: Tab,
    want: Want,
    result: Result<Value, String>,
  ) -> Vec<Effect> {
    let d = &mut self.data;
    match want {
      Want::Status => {
        if let Ok(s) = decode::<p::Status>(result) {
          d.status = Some(s);
        }
      }
      Want::Helpers => match decode::<p::HelperList>(result) {
        Ok(l) => {
          d.helpers = l.helpers;
          d.helpers_note = l.unavailable;
        }
        Err(e) => d.helpers_note = Some(e),
      },
      Want::Workspaces => d.workspaces = Some(decode(result)),
      Want::Board => d.board = Some(decode(result)),
      Want::Layers => d.layers = Some(decode(result)),
      Want::Checkpoints => {
        d.checkpoints = Some(decode(result));
        // The diff on show follows the file: the turn may change it.
        if let Some((path, _)) = &d.diff {
          return vec![Effect::Diff(path.clone())];
        }
      }
      Want::Facts { layer, .. } => {
        if let MemView::Facts {
          layer: l, facts, ..
        } = &mut self.memory
          && *l == layer
        {
          *facts = Some(decode::<p::MemoryList>(result).map(|m| m.facts));
        }
      }
      Want::Recall(q) => {
        if let MemView::Recall { query, results } = &mut self.memory
          && *query == q
        {
          *results =
            Some(decode::<p::MemoryRecallResult>(result).map(|r| r.results));
        }
      }
      Want::Fact(n) => {
        if let MemView::Fact { name, details, .. } = &mut self.memory
          && *name == n
        {
          *details = Some(decode(result).map(Box::new));
        }
      }
      Want::Done(note) => {
        let mut out = vec![Effect::Toast(match result {
          Ok(v) => match v.get("note").and_then(Value::as_str) {
            Some(n) if !n.is_empty() => format!("{note} · {n}"),
            _ => note,
          },
          Err(e) => format!("failed: {e}"),
        })];
        out.extend(self.refresh(tab));
        out.push(Effect::Rpc(
          Want::Helpers,
          p::method::HELPERS_LIST,
          json!({}),
        ));
        return out;
      }
    }
    Vec::new()
  }

  /// The tab's content for a list `rows` high and `width` wide.
  pub fn sheet(&self, tab: Tab, width: usize, rows: usize) -> Sheet {
    let mut s = match tab {
      Tab::Chat => Sheet::default(),
      Tab::Agents => self.agents(width),
      Tab::Workspaces => self.workspaces(width),
      Tab::Memory => self.memory(width),
      Tab::Tasks => self.tasks(width),
      Tab::Board => self.board(width),
      Tab::Files => self.files(width),
    };
    if s.selected.is_some() {
      s.selected = Some(self.sel(tab).min(s.rows.len().saturating_sub(1)));
    } else {
      let max = s.rows.len().saturating_sub(rows.max(1));
      s.scroll = self.text_scroll.min(max);
    }
    s
  }

  fn agents(&self, width: usize) -> Sheet {
    let d = &self.data;
    let mut s = Sheet {
      heading: vec![(
        format!("Helper agents · {}", d.helpers.len()),
        Role::Bold,
      )],
      selected: Some(0),
      ..Sheet::default()
    };
    let name_w = d
      .helpers
      .iter()
      .map(|h| text_width(h.name()))
      .max()
      .unwrap_or(0)
      .clamp(6, 16);
    for h in &d.helpers {
      let (dot, role) = state_dot(h.state);
      let mut what = word(&h.state);
      if let Some(q) = &h.question {
        what = format!("asks: {}", one_line(&q.question));
      } else if let Some(e) = &h.error {
        what = format!("{what}: {}", one_line(e));
      }
      let mut right = String::new();
      match h.files_changed {
        Some(1) => right.push_str("1 file  "),
        Some(n) if n > 0 => right.push_str(&format!("{n} files  ")),
        _ => {}
      }
      if let Some(t) = h.elapsed_secs {
        right.push_str(&secs(t));
      }
      // The task is cut to its column; two spaces keep it off the right
      // part.
      let fixed = 2 + name_w + 2 + 20 + 2 + 2 + text_width(&right);
      let task_w = width.saturating_sub(fixed).max(8);
      s.rows.push(vec![
        (format!("{dot} "), role),
        (pad(h.name(), name_w), Role::Bold),
        ("  ".into(), Role::Text),
        (pad(&what, 20), role),
        ("  ".into(), Role::Text),
        (pad(&one_line(&h.task), task_w), Role::Text),
        ("  ".into(), Role::Text),
        (right, Role::Dim),
      ]);
    }
    if d.helpers.is_empty() {
      s.empty = Some(d.helpers_note.clone().unwrap_or_else(|| {
        "no helper agents in this session yet; ask for one in the chat \
         (\"hatch a helper that …\")"
          .into()
      }));
    }
    s.buttons = vec![
      B_WATCH,
      Button {
        key: "m",
        label: "message",
        act: Act::Message,
      },
      Button {
        key: "a",
        label: "answer",
        act: Act::Answer,
      },
      Button {
        key: "c",
        label: "cancel",
        act: Act::Cancel,
      },
      Button {
        key: "M",
        label: "merge",
        act: Act::Merge,
      },
      Button {
        key: "d",
        label: "drop",
        act: Act::Drop,
      },
      Button {
        key: "r",
        label: "rename",
        act: Act::Rename,
      },
    ];
    s
  }

  fn workspaces(&self, width: usize) -> Sheet {
    let mut s = Sheet {
      heading: vec![("Workspaces".into(), Role::Bold)],
      selected: Some(0),
      ..Sheet::default()
    };
    match &self.data.workspaces {
      None => s.empty = Some("looking…".into()),
      Some(Err(e)) => s.empty = Some(e.clone()),
      Some(Ok(list)) => {
        let stale = list.workspaces.iter().filter(|w| w.stale).count();
        s.heading = vec![
          (
            format!(
              "Workspaces · {}{}",
              list.workspaces.len(),
              crate::workspaces_dialog::total_title(list)
            ),
            Role::Bold,
          ),
          (
            if stale > 0 {
              format!(" · {stale} stale")
            } else {
              String::new()
            },
            Role::Warn,
          ),
          (
            list
              .workspaces_dir
              .as_deref()
              .map(|d| format!("  {}", tilde(std::path::Path::new(d))))
              .unwrap_or_default(),
            Role::Dim,
          ),
        ];
        let now = chrono::Local::now();
        let name_w = list
          .workspaces
          .iter()
          .map(|w| text_width(w.short_name.as_deref().unwrap_or(&w.name)))
          .max()
          .unwrap_or(0)
          .clamp(6, 24);
        for w in list.workspaces.iter().rev() {
          let (dot, role) = state_dot(w.state);
          let ahead: u64 = w.repos.iter().filter_map(|r| r.ahead).sum();
          let behind: u64 = w.repos.iter().filter_map(|r| r.behind).sum();
          let mut facts = format!("↑{ahead} ↓{behind}");
          if let Some(n) = w.files_changed {
            facts.push_str(&format!(
              " · {n} files +{} -{}",
              w.added.unwrap_or(0),
              w.removed.unwrap_or(0)
            ));
          }
          if w.live {
            facts.push_str(" · live");
          }
          let cols = crate::workspaces_dialog::columns(w, now);
          let (state, state_role) = if w.stale {
            (format!("{} stale", word(&w.state)), Role::Warn)
          } else {
            (word(&w.state), role)
          };
          let fixed = 2 + name_w + 2 + 14 + 2 + 8 + 2 + 4 + 2 + 30;
          let task_w = width.saturating_sub(fixed).max(8);
          s.rows.push(vec![
            (format!("{dot} "), role),
            (
              pad(w.short_name.as_deref().unwrap_or(&w.name), name_w),
              Role::Bold,
            ),
            ("  ".into(), Role::Text),
            (pad(&state, 14), state_role),
            ("  ".into(), Role::Text),
            (pad(&cols[5], 8), Role::Text),
            ("  ".into(), Role::Text),
            (pad(&cols[6], 4), Role::Dim),
            ("  ".into(), Role::Text),
            (pad(&facts, 30), Role::Dim),
            (fit(&one_line(&w.task), task_w), Role::Text),
          ]);
        }
        if list.workspaces.is_empty() {
          s.empty = Some(list.unavailable.clone().unwrap_or_else(|| {
            "no workspaces: helpers make them when they start".into()
          }));
        }
      }
    }
    s.buttons = vec![
      B_WATCH,
      Button {
        key: "M",
        label: "merge",
        act: Act::Merge,
      },
      Button {
        key: "u",
        label: "resume",
        act: Act::Resume,
      },
      Button {
        key: "r",
        label: "rename",
        act: Act::Rename,
      },
      Button {
        key: "d",
        label: "drop",
        act: Act::Drop,
      },
      Button {
        key: "p",
        label: "prune",
        act: Act::Prune,
      },
      Button {
        key: "P",
        label: "prune stale",
        act: Act::PruneStale,
      },
      Button {
        key: "g",
        label: "refresh",
        act: Act::Refresh,
      },
    ];
    s
  }

  fn memory(&self, width: usize) -> Sheet {
    let mut s = Sheet::default();
    match &self.memory {
      MemView::Layers => {
        s.heading = vec![("Memory · layers".into(), Role::Bold)];
        s.selected = Some(0);
        match &self.data.layers {
          None => s.empty = Some("looking…".into()),
          Some(Err(e)) => s.empty = Some(e.clone()),
          Some(Ok(l)) => {
            for layer in &l.layers {
              let mut facts = format!("{} facts", layer.facts);
              if layer.open_reminders > 0 {
                facts.push_str(&format!(
                  " · {} reminders open",
                  layer.open_reminders
                ));
              }
              if layer.helper {
                facts.push_str(" · a helper's own notes");
              }
              s.rows.push(vec![
                (pad(&layer.label, 24), Role::Bold),
                ("  ".into(), Role::Text),
                (fit(&facts, width.saturating_sub(26)), Role::Dim),
              ]);
            }
            if l.layers.is_empty() {
              s.empty = Some("the memory is off in this session".into());
            }
          }
        }
        s.buttons = vec![
          Button {
            key: "Enter",
            label: "open",
            act: Act::Open,
          },
          B_LAYER,
          Button {
            key: "/",
            label: "search",
            act: Act::Search,
          },
          Button {
            key: "g",
            label: "refresh",
            act: Act::Refresh,
          },
        ];
      }
      MemView::Facts { label, facts, .. } => {
        s.heading = vec![(format!("Memory · {label}"), Role::Bold)];
        s.selected = Some(0);
        match facts {
          None => s.empty = Some("looking…".into()),
          Some(Err(e)) => s.empty = Some(e.clone()),
          Some(Ok(list)) => {
            for f in list {
              s.rows.push(fact_row(f, width));
            }
            if list.is_empty() {
              s.empty = Some("no facts in this layer".into());
            }
          }
        }
        s.buttons = fact_list_buttons();
      }
      MemView::Recall { query, results } => {
        s.heading = vec![(format!("Memory · search \"{query}\""), Role::Bold)];
        s.selected = Some(0);
        match results {
          None => s.empty = Some("searching…".into()),
          Some(Err(e)) => s.empty = Some(e.clone()),
          Some(Ok(list)) => {
            for r in list {
              let mut row = fact_row(&r.fact, width.saturating_sub(8));
              row.push((format!("  {}", word(&r.via)), Role::Dim));
              s.rows.push(row);
            }
            if list.is_empty() {
              s.empty = Some("nothing found".into());
            }
          }
        }
        s.buttons = fact_list_buttons();
      }
      MemView::Fact { name, details, .. } => {
        s.heading = vec![(format!("Memory · {name}"), Role::Bold)];
        match details {
          None => s.empty = Some("looking…".into()),
          Some(Err(e)) => s.empty = Some(e.clone()),
          Some(Ok(d)) => {
            let f = &d.fact;
            s.rows.push(vec![(f.description.clone(), Role::Bold)]);
            let mut meta = format!(
              "{} · {} · importance {} · by {} · updated {}",
              word(&f.kind),
              f.region_label,
              f.importance,
              f.source,
              f.updated.get(..10).unwrap_or(&f.updated)
            );
            if let Some(r) = &f.reminder {
              meta.push_str(match r.done {
                Some(_) => " · done",
                None => " · open",
              });
              if let Some(w) = &r.when {
                meta.push_str(&format!(" · {w}"));
              }
            }
            s.rows.push(vec![(meta, Role::Dim)]);
            s.rows.push(Vec::new());
            for line in d.body.lines() {
              for piece in wrap_text(line, width.max(10)) {
                s.rows.push(vec![(piece, Role::Text)]);
              }
            }
            if !d.about.is_empty() {
              s.rows.push(Vec::new());
              s.rows.push(vec![(
                format!("about: {}", d.about.join(", ")),
                Role::Dim,
              )]);
            }
            for l in &d.links_out {
              s.rows
                .push(vec![(format!("{} → {}", l.rel, l.name), Role::Dim)]);
            }
          }
        }
        s.buttons = vec![
          Button {
            key: "e",
            label: "describe",
            act: Act::Describe,
          },
          B_FORGET,
          B_DONE,
          B_BACK,
        ];
      }
    }
    s
  }

  fn tasks(&self, width: usize) -> Sheet {
    let list = self
      .data
      .status
      .as_ref()
      .map(|s| s.tasks.clone())
      .unwrap_or_default();
    let done = list
      .iter()
      .filter(|t| t.state == p::TaskState::Done)
      .count();
    let mut s = Sheet {
      heading: vec![(
        format!("Tasks · {done}/{} done", list.len()),
        Role::Bold,
      )],
      selected: Some(0),
      ..Sheet::default()
    };
    for t in &list {
      let (mark, role) = task_mark(t.state);
      let mut extra = String::new();
      if let Some(h) = &t.helper {
        extra.push_str(&format!(" · {h}"));
      }
      if let Some(n) = &t.note {
        extra.push_str(&format!(" — {}", one_line(n)));
      }
      let title_role = if t.state == p::TaskState::InProgress {
        Role::Accent
      } else {
        Role::Text
      };
      s.rows.push(vec![
        (format!("{mark} "), role),
        (fit(&t.title, width.saturating_sub(4)), title_role),
        (
          fit(&extra, width.saturating_sub(4 + text_width(&t.title))),
          Role::Dim,
        ),
      ]);
    }
    if list.is_empty() {
      s.empty = Some(
        "no task list: the model writes one for a request of several steps"
          .into(),
      );
    }
    s.buttons = vec![Button {
      key: "Enter/w",
      label: "watch its helper",
      act: Act::Watch,
    }];
    s
  }

  fn board(&self, width: usize) -> Sheet {
    let mut s = Sheet {
      heading: vec![("Team board".into(), Role::Bold)],
      selected: Some(0),
      ..Sheet::default()
    };
    let entries = match &self.data.board {
      None => {
        s.empty = Some("looking…".into());
        return s;
      }
      Some(Err(e)) => {
        s.empty = Some(e.clone());
        return s;
      }
      Some(Ok(b)) => {
        if b.entries.is_empty() {
          s.empty = Some(b.unavailable.clone().unwrap_or_else(|| {
            "nothing on the board: helpers post decisions, interfaces, \
             claims and questions here"
              .into()
          }));
        }
        &b.entries
      }
    };
    if let Some(id) = self.open_board
      && let Some(e) = entries.iter().find(|e| e.id == id)
    {
      s.selected = None;
      s.heading = vec![(
        format!("Board · #{} {} by {}", e.id, word(&e.kind), e.author),
        Role::Bold,
      )];
      for line in e.text.lines() {
        for piece in wrap_text(line, width.max(10)) {
          s.rows.push(vec![(piece, Role::Text)]);
        }
      }
      if !e.paths.is_empty() {
        s.rows.push(Vec::new());
        s.rows
          .push(vec![(format!("files: {}", e.paths.join(", ")), Role::Dim)]);
      }
      if let Some(n) = &e.promoted {
        s.rows
          .push(vec![(format!("kept as the note {n}"), Role::Dim)]);
      }
      s.buttons = vec![
        Button {
          key: "k",
          label: "keep as a project note",
          act: Act::Keep,
        },
        B_BACK,
      ];
      return s;
    }
    s.heading = vec![(format!("Team board · {}", entries.len()), Role::Bold)];
    for e in entries.iter().rev() {
      let kind = word(&e.kind);
      let role = match e.kind {
        p::BoardKind::Decision | p::BoardKind::Interface => Role::Accent,
        p::BoardKind::Question => Role::Warn,
        _ => Role::Dim,
      };
      let head = format!("#{:<3} ", e.id);
      let who = format!("{}: ", e.author);
      let w = width
        .saturating_sub(text_width(&head) + 10 + text_width(&who))
        .max(8);
      s.rows.push(vec![
        (head, Role::Dim),
        (pad(&kind, 10), role),
        (who, Role::Bold),
        (fit(&one_line(&e.text), w), Role::Text),
      ]);
    }
    s.buttons = vec![
      Button {
        key: "Enter",
        label: "read",
        act: Act::Open,
      },
      Button {
        key: "k",
        label: "keep as a project note",
        act: Act::Keep,
      },
      Button {
        key: "g",
        label: "refresh",
        act: Act::Refresh,
      },
    ];
    s
  }

  fn file_rows(&self) -> Vec<FileRow> {
    let mut rows = Vec::new();
    if let Some(Ok(list)) = &self.data.checkpoints {
      for t in list.turns.iter().rev() {
        if t.files.is_empty() && t.merges.is_empty() {
          continue;
        }
        rows.push(FileRow::Turn(t.number, one_line(&t.question)));
        for f in &t.files {
          rows.push(FileRow::File(f.path.clone(), f.change));
        }
      }
    }
    rows
  }

  fn files(&self, width: usize) -> Sheet {
    let mut s = Sheet {
      heading: vec![("Files the session changed".into(), Role::Bold)],
      selected: Some(0),
      ..Sheet::default()
    };
    if let Some((path, lines)) = &self.data.diff {
      s.selected = None;
      s.heading = vec![(format!("Diff · {path}"), Role::Bold)];
      if self.data.diff_changed {
        s.heading
          .push((" · changed while open".into(), Role::Accent));
      }
      for l in lines {
        let role = if l.starts_with('+') && !l.starts_with("+++") {
          Role::Good
        } else if l.starts_with('-') && !l.starts_with("---") {
          Role::Bad
        } else if l.starts_with("@@") {
          Role::Accent
        } else {
          Role::Dim
        };
        s.rows.push(vec![(fit(l, width), role)]);
      }
      if lines.is_empty() {
        s.empty = Some("no difference to the last commit".into());
      }
      s.buttons = vec![B_BACK];
      return s;
    }
    match &self.data.checkpoints {
      None => s.empty = Some("looking…".into()),
      Some(Err(e)) => s.empty = Some(e.clone()),
      Some(Ok(list)) => {
        if let Some(why) = &list.unavailable {
          s.empty = Some(why.clone());
        }
      }
    }
    for row in self.file_rows() {
      s.rows.push(match row {
        FileRow::Turn(n, q) => vec![
          (format!("question {n} · "), Role::Dim),
          (fit(&q, width.saturating_sub(14)), Role::Bold),
        ],
        FileRow::File(path, change) => {
          let (mark, role) = match change {
            p::FileChange::Created | p::FileChange::FolderCreated => {
              ("A", Role::Good)
            }
            p::FileChange::Deleted | p::FileChange::FolderDeleted => {
              ("D", Role::Bad)
            }
            _ => ("M", Role::Warn),
          };
          vec![
            (format!("  {mark} "), role),
            (fit(&path, width.saturating_sub(4)), Role::Text),
          ]
        }
      });
    }
    if s.rows.is_empty() && s.empty.is_none() {
      s.empty = Some("no files changed in this conversation yet".into());
    }
    s.buttons = vec![
      Button {
        key: "Enter",
        label: "diff",
        act: Act::Open,
      },
      Button {
        key: "u",
        label: "undo last turn",
        act: Act::Undo,
      },
      Button {
        key: "r",
        label: "rewind",
        act: Act::Rewind,
      },
      Button {
        key: "g",
        label: "refresh",
        act: Act::Refresh,
      },
    ];
    s
  }

  /// The number of rows of the tab's list (for moving the selection).
  fn row_count(&self, tab: Tab) -> usize {
    match tab {
      Tab::Agents => self.data.helpers.len(),
      Tab::Workspaces => match &self.data.workspaces {
        Some(Ok(l)) => l.workspaces.len(),
        _ => 0,
      },
      Tab::Tasks => self.data.status.as_ref().map_or(0, |s| s.tasks.len()),
      Tab::Board => match &self.data.board {
        Some(Ok(b)) if self.open_board.is_none() => b.entries.len(),
        _ => 0,
      },
      Tab::Files => self.file_rows().len(),
      Tab::Memory => match &self.memory {
        MemView::Layers => match &self.data.layers {
          Some(Ok(l)) => l.layers.len(),
          _ => 0,
        },
        MemView::Facts {
          facts: Some(Ok(f)), ..
        } => f.len(),
        MemView::Recall {
          results: Some(Ok(r)),
          ..
        } => r.len(),
        _ => 0,
      },
      Tab::Chat => 0,
    }
  }

  /// True while the tab shows a text rather than a list.
  fn text_view(&self, tab: Tab) -> bool {
    match tab {
      Tab::Memory => matches!(self.memory, MemView::Fact { .. }),
      Tab::Board => self.open_board.is_some(),
      Tab::Files => self.data.diff.is_some(),
      _ => false,
    }
  }

  /// Moves the selection (or scrolls a text) by `n`.
  pub fn move_by(&mut self, tab: Tab, n: isize) {
    if self.text_view(tab) {
      self.text_scroll = (self.text_scroll as isize + n).max(0) as usize;
      return;
    }
    let count = self.row_count(tab);
    if count == 0 {
      return;
    }
    let i = (self.sel(tab) as isize + n).clamp(0, count as isize - 1);
    self.set_sel(tab, i as usize);
  }

  /// Selects row `i` (a click).
  pub fn select(&mut self, tab: Tab, i: usize) {
    if !self.text_view(tab) && i < self.row_count(tab) {
      self.set_sel(tab, i);
    }
  }

  /// A key on the tab; None when it is not one of the tab's.
  pub fn key(
    &mut self,
    tab: Tab,
    key: Key,
    page: usize,
  ) -> Option<Vec<Effect>> {
    if self.ask.is_some() {
      return Some(self.ask_key(tab, key));
    }
    let page = page.max(1) as isize;
    match key.code {
      Code::Up => self.move_by(tab, -1),
      Code::Down => self.move_by(tab, 1),
      Code::PageUp => self.move_by(tab, -page),
      Code::PageDown => self.move_by(tab, page),
      Code::Home => self.move_by(tab, -100_000),
      Code::End => self.move_by(tab, 100_000),
      Code::Char('k') if key.mods == 0 && tab != Tab::Board => {
        self.move_by(tab, -1)
      }
      Code::Char('j') if key.mods == 0 => self.move_by(tab, 1),
      Code::Enter if key.mods == 0 => {
        let act = self.default_act(tab);
        return Some(self.act(tab, act));
      }
      Code::Esc => return Some(self.act(tab, Act::Back)),
      Code::Tab if tab == Tab::Memory && key.mods == 0 => {
        return Some(self.act(tab, Act::NextLayer));
      }
      Code::BackTab if tab == Tab::Memory => {
        return Some(self.act(tab, Act::PrevLayer));
      }
      Code::Char(c) if key.mods == 0 => {
        let sheet = self.sheet(tab, 80, 10);
        let act = sheet
          .buttons
          .iter()
          .find(|b| b.has_letter(c))
          .map(|b| b.act)?;
        return Some(self.act(tab, act));
      }
      _ => return None,
    }
    Some(Vec::new())
  }

  fn default_act(&self, tab: Tab) -> Act {
    match tab {
      Tab::Agents | Tab::Tasks => Act::Watch,
      Tab::Workspaces => Act::Watch,
      _ if self.text_view(tab) => Act::Back,
      _ => Act::Open,
    }
  }

  fn selected_helper(&self, tab: Tab) -> Option<&p::HelperInfo> {
    match tab {
      Tab::Agents => self.data.helpers.get(self.sel(tab)),
      Tab::Tasks => {
        let t = self.data.status.as_ref()?.tasks.get(self.sel(tab))?;
        let h = t.helper.as_deref()?;
        self
          .data
          .helpers
          .iter()
          .find(|x| x.name() == h || x.workspace == h)
      }
      _ => None,
    }
  }

  fn selected_workspace(&self) -> Option<&p::WorkspaceInfo> {
    let Some(Ok(l)) = &self.data.workspaces else {
      return None;
    };
    // Newest first on screen.
    let i = self.sel(Tab::Workspaces);
    l.workspaces.iter().rev().nth(i)
  }

  fn selected_fact(&self) -> Option<&p::MemoryFact> {
    let i = self.sel(Tab::Memory);
    match &self.memory {
      MemView::Facts {
        facts: Some(Ok(f)), ..
      } => f.get(i),
      MemView::Recall {
        results: Some(Ok(r)),
        ..
      } => r.get(i).map(|r| &r.fact),
      MemView::Fact {
        details: Some(Ok(d)),
        ..
      } => Some(&d.fact),
      _ => None,
    }
  }

  fn selected_board(&self) -> Option<&p::BoardEntry> {
    let Some(Ok(b)) = &self.data.board else {
      return None;
    };
    match self.open_board {
      Some(id) => b.entries.iter().find(|e| e.id == id),
      None => b.entries.iter().rev().nth(self.sel(Tab::Board)),
    }
  }

  /// Does what a button or key stands for.
  pub fn act(&mut self, tab: Tab, act: Act) -> Vec<Effect> {
    let toast = |t: String| vec![Effect::Toast(t)];
    let rpc = |note: String, method: &'static str, params: Value| {
      vec![Effect::Rpc(Want::Done(note), method, params)]
    };
    let chat =
      |line: String| vec![Effect::Show(Tab::Chat), Effect::Command(line)];
    if act == Act::Refresh {
      return self.refresh(tab);
    }
    if act == Act::Back {
      self.text_scroll = 0;
      match tab {
        Tab::Memory if matches!(self.memory, MemView::Layers) => {
          return vec![Effect::Show(Tab::Chat)];
        }
        Tab::Memory => {
          let (back, sel) = match std::mem::take(&mut self.memory) {
            MemView::Fact { back, .. } => (*back, 0),
            // Back on the layers, the one just left stays selected.
            MemView::Facts { layer, .. } => (
              MemView::Layers,
              self.layer_index(&layer).unwrap_or_default(),
            ),
            _ => (MemView::Layers, 0),
          };
          self.memory = back;
          self.set_sel(tab, sel);
          return self.memory_refresh();
        }
        Tab::Board if self.open_board.is_some() => {
          self.open_board = None;
          return Vec::new();
        }
        Tab::Files if self.data.diff.is_some() => {
          self.data.diff = None;
          self.data.diff_changed = false;
          return Vec::new();
        }
        _ => return vec![Effect::Show(Tab::Chat)],
      }
    }
    match tab {
      Tab::Agents | Tab::Tasks => {
        let Some(h) = self.selected_helper(tab) else {
          return if tab == Tab::Tasks {
            toast("no helper works on that step".into())
          } else {
            Vec::new()
          };
        };
        let name = h.name().to_string();
        match act {
          Act::Watch => chat(format!("/watch {name}")),
          Act::Cancel => rpc(
            format!("stopped {name}"),
            p::method::HELPERS_CANCEL,
            json!({"name": name}),
          ),
          Act::Merge => chat(format!("/merge {name}")),
          Act::Drop => chat(format!("/drop {name}")),
          Act::Rename => {
            vec![
              Effect::Show(Tab::Chat),
              Effect::Type(format!("/nick {name} ")),
            ]
          }
          Act::Message => {
            self.ask = Some(Ask::Line {
              label: format!("message to {name}"),
              text: String::new(),
              then: Pending::Message(name),
            });
            Vec::new()
          }
          Act::Answer => match &h.question {
            Some(q) => {
              self.ask = Some(Ask::Line {
                label: format!("answer {name} ({})", one_line(&q.question)),
                text: String::new(),
                then: Pending::Answer(name, q.id),
              });
              Vec::new()
            }
            None => toast(format!("{name} has no open question")),
          },
          _ => Vec::new(),
        }
      }
      Tab::Workspaces if matches!(act, Act::Prune | Act::PruneStale) => {
        let Some(Ok(list)) = &self.data.workspaces else {
          return Vec::new();
        };
        let stale = act == Act::PruneStale;
        let about = if stale {
          crate::workspaces_dialog::stale_about(list)
        } else {
          crate::workspaces_dialog::prune_about(&list.workspaces)
        };
        match about {
          Some(about) => {
            self.ask = Some(Ask::Confirm {
              text: format!("{about}?"),
              then: Pending::WsPrune(stale),
            });
            Vec::new()
          }
          None if stale => toast("no stale workspaces".into()),
          None => toast("nothing to prune".into()),
        }
      }
      Tab::Workspaces => {
        let Some(w) = self.selected_workspace() else {
          return Vec::new();
        };
        let name = w.name.clone();
        let short = w.short_name.clone().unwrap_or_else(|| name.clone());
        match act {
          Act::Watch if w.live => chat(format!("/watch {short}")),
          Act::Watch => toast(format!(
            "{short} is not running; u resumes it with a new message"
          )),
          Act::Merge => {
            let into = w
              .repos
              .first()
              .and_then(|r| r.into.clone())
              .unwrap_or_else(|| "the project".into());
            self.ask = Some(Ask::Confirm {
              text: format!(
                "merge {short} ({} files) into {into}?",
                w.files_changed.unwrap_or(0)
              ),
              then: Pending::WsMerge(name),
            });
            Vec::new()
          }
          Act::Drop => {
            self.ask = Some(Ask::Confirm {
              text: format!("drop {short}, deleting its folder?"),
              then: Pending::WsDrop(name),
            });
            Vec::new()
          }
          Act::Rename => {
            self.ask = Some(Ask::Line {
              label: format!("new name for {short}"),
              text: String::new(),
              then: Pending::WsRename(name),
            });
            Vec::new()
          }
          Act::Resume => {
            self.ask = Some(Ask::Line {
              label: format!("resume {short} with"),
              text: String::new(),
              then: Pending::WsResume(name),
            });
            Vec::new()
          }
          _ => Vec::new(),
        }
      }
      Tab::Memory => self.memory_act(act),
      Tab::Board => {
        let Some(e) = self.selected_board() else {
          return Vec::new();
        };
        let id = e.id;
        match act {
          Act::Open => {
            self.open_board = Some(id);
            self.text_scroll = 0;
            Vec::new()
          }
          Act::Keep => {
            self.ask = Some(Ask::Confirm {
              text: format!("keep #{id} as a note in the project's memory?"),
              then: Pending::Keep(id),
            });
            Vec::new()
          }
          _ => Vec::new(),
        }
      }
      Tab::Files => match act {
        Act::Undo => chat("/undo".into()),
        Act::Rewind => chat("/rewind".into()),
        Act::Open => {
          let rows = self.file_rows();
          match rows.get(self.sel(tab)) {
            Some(FileRow::File(path, _)) => {
              self.text_scroll = 0;
              vec![Effect::Diff(path.clone())]
            }
            _ => Vec::new(),
          }
        }
        _ => Vec::new(),
      },
      Tab::Chat => Vec::new(),
    }
  }

  /// Where the layer `id` is in the list of layers.
  fn layer_index(&self, id: &str) -> Option<usize> {
    match &self.data.layers {
      Some(Ok(l)) => l.layers.iter().position(|x| x.id == id),
      _ => None,
    }
  }

  /// Tab and Shift+Tab: the facts of the next (or the previous) layer;
  /// from the list of layers, the selected one's.
  fn step_layer(&mut self, back: bool) -> Vec<Effect> {
    let Some(Ok(l)) = &self.data.layers else {
      return Vec::new();
    };
    let n = l.layers.len();
    if n == 0 {
      return Vec::new();
    }
    let i = match &self.memory {
      MemView::Layers => self.sel(Tab::Memory).min(n - 1),
      MemView::Facts { layer, .. } => match self.layer_index(layer) {
        Some(i) if back => (i + n - 1) % n,
        Some(i) => (i + 1) % n,
        None => 0,
      },
      _ => 0,
    };
    let layer = &l.layers[i];
    self.memory = MemView::Facts {
      layer: layer.id.clone(),
      label: layer.label.clone(),
      facts: None,
    };
    self.set_sel(Tab::Memory, 0);
    self.text_scroll = 0;
    self.memory_refresh()
  }

  fn memory_act(&mut self, act: Act) -> Vec<Effect> {
    match act {
      Act::NextLayer => return self.step_layer(false),
      Act::PrevLayer => return self.step_layer(true),
      Act::Search => {
        self.ask = Some(Ask::Line {
          label: "search the memory for".into(),
          text: String::new(),
          then: Pending::Recall,
        });
        return Vec::new();
      }
      Act::Open => {
        if let MemView::Layers = self.memory {
          let Some(Ok(l)) = &self.data.layers else {
            return Vec::new();
          };
          let Some(layer) = l.layers.get(self.sel(Tab::Memory)) else {
            return Vec::new();
          };
          self.memory = MemView::Facts {
            layer: layer.id.clone(),
            label: layer.label.clone(),
            facts: None,
          };
          self.set_sel(Tab::Memory, 0);
          return self.memory_refresh();
        }
        let Some(f) = self.selected_fact() else {
          return Vec::new();
        };
        let name = format!("@{}/{}", f.layer, f.name);
        let back = std::mem::take(&mut self.memory);
        self.memory = MemView::Fact {
          name,
          details: None,
          back: Box::new(back),
        };
        self.text_scroll = 0;
        return self.memory_refresh();
      }
      _ => {}
    }
    let Some(f) = self.selected_fact() else {
      return Vec::new();
    };
    let name = format!("@{}/{}", f.layer, f.name);
    let short = f.name.clone();
    match act {
      Act::Forget => {
        self.ask = Some(Ask::Confirm {
          text: format!("forget {short}?"),
          then: Pending::Forget(name),
        });
        Vec::new()
      }
      Act::Describe => {
        self.ask = Some(Ask::Line {
          label: format!("new description of {short}"),
          text: f.description.clone(),
          then: Pending::Describe(name),
        });
        Vec::new()
      }
      Act::Done => {
        let Some(r) = &f.reminder else {
          return vec![Effect::Toast(format!("{short} is not a reminder"))];
        };
        let done = r.done.is_none();
        let note = if done {
          format!("{short} is done")
        } else {
          format!("{short} is open again")
        };
        vec![Effect::Rpc(
          Want::Done(note),
          p::method::MEMORY_UPDATE,
          json!({"name": name, "done": done}),
        )]
      }
      _ => Vec::new(),
    }
  }

  /// A key while a question or a line waits in the button row.
  fn ask_key(&mut self, tab: Tab, key: Key) -> Vec<Effect> {
    let Some(ask) = self.ask.take() else {
      return Vec::new();
    };
    match ask {
      Ask::Confirm { text, then } => match key.code {
        Code::Char('y' | 'Y') | Code::Enter => {
          self.run(tab, then, String::new())
        }
        Code::Char('n' | 'N') | Code::Esc => Vec::new(),
        _ => {
          self.ask = Some(Ask::Confirm { text, then });
          Vec::new()
        }
      },
      Ask::Line {
        label,
        mut text,
        then,
      } => {
        match key.code {
          Code::Enter => return self.run(tab, then, text),
          Code::Esc => return Vec::new(),
          Code::Char('c') if key.mods & CTRL != 0 => return Vec::new(),
          Code::Char('u') if key.mods & CTRL != 0 => text.clear(),
          Code::Backspace => {
            text.pop();
          }
          Code::Char(c) if key.mods & CTRL == 0 => text.push(c),
          _ => {}
        }
        self.ask = Some(Ask::Line { label, text, then });
        Vec::new()
      }
    }
  }

  /// Pasted text goes into a line being typed.
  pub fn paste(&mut self, text: &str) -> bool {
    if let Some(Ask::Line { text: t, .. }) = &mut self.ask {
      t.push_str(&one_line(text));
      return true;
    }
    false
  }

  /// Does what was confirmed or typed.
  fn run(&mut self, tab: Tab, then: Pending, text: String) -> Vec<Effect> {
    let text = text.trim().to_string();
    let rpc = |note: String, method: &'static str, params: Value| {
      vec![Effect::Rpc(Want::Done(note), method, params)]
    };
    let needs_text = !matches!(
      then,
      Pending::WsMerge(_)
        | Pending::WsDrop(_)
        | Pending::WsPrune(_)
        | Pending::Forget(_)
        | Pending::Keep(_)
    );
    if needs_text && text.is_empty() {
      return Vec::new();
    }
    match then {
      Pending::Message(name) => rpc(
        format!("sent to {name}"),
        p::method::HELPERS_SEND,
        json!({"name": name, "text": text}),
      ),
      Pending::Answer(name, id) => rpc(
        format!("answered {name}"),
        p::method::HELPERS_ANSWER,
        json!({"name": name, "id": id, "text": text}),
      ),
      Pending::WsMerge(name) => rpc(
        format!("merged {name}"),
        p::method::WORKSPACES_MERGE,
        json!({"name": name}),
      ),
      Pending::WsDrop(name) => rpc(
        format!("dropped {name}"),
        p::method::WORKSPACES_DROP,
        json!({"name": name}),
      ),
      Pending::WsPrune(stale) => rpc(
        "pruned".into(),
        p::method::WORKSPACES_PRUNE,
        json!({"stale": stale}),
      ),
      Pending::WsRename(name) => rpc(
        format!("{name} is now {text}"),
        p::method::WORKSPACES_RENAME,
        json!({"name": name, "new_name": text}),
      ),
      Pending::WsResume(name) => rpc(
        format!("resumed {name}"),
        p::method::WORKSPACES_RESUME,
        json!({"name": name, "text": text}),
      ),
      Pending::Forget(name) => {
        if let MemView::Fact { back, .. } = &mut self.memory {
          self.memory = std::mem::take(back);
        }
        let _ = tab;
        rpc(
          "forgotten".into(),
          p::method::MEMORY_FORGET,
          json!({"name": name}),
        )
      }
      Pending::Describe(name) => rpc(
        "saved".into(),
        p::method::MEMORY_UPDATE,
        json!({"name": name, "description": text}),
      ),
      Pending::Recall => {
        self.memory = MemView::Recall {
          query: text,
          results: None,
        };
        self.set_sel(Tab::Memory, 0);
        self.memory_refresh()
      }
      Pending::Keep(id) => rpc(
        format!("kept #{id} as a project note"),
        p::method::BOARD_PROMOTE,
        json!({"ids": [id]}),
      ),
    }
  }
}

fn fact_row(f: &p::MemoryFact, width: usize) -> Vec<Span> {
  let mark = match &f.reminder {
    Some(r) if r.done.is_none() => ("! ", Role::Warn),
    Some(_) => ("✓ ", Role::Dim),
    None => ("  ", Role::Text),
  };
  let imp = "★".repeat(usize::from(f.importance.min(3)));
  let name_w = 28.min(width / 3);
  vec![
    (mark.0.to_string(), mark.1),
    (pad(&f.name, name_w), Role::Bold),
    (" ".into(), Role::Text),
    (pad(&imp, 3), Role::Accent),
    (" ".into(), Role::Text),
    (
      fit(&f.description, width.saturating_sub(name_w + 7)),
      Role::Text,
    ),
  ]
}

fn fact_list_buttons() -> Vec<Button> {
  vec![
    Button {
      key: "Enter",
      label: "read",
      act: Act::Open,
    },
    Button {
      key: "/",
      label: "search",
      act: Act::Search,
    },
    Button {
      key: "e",
      label: "describe",
      act: Act::Describe,
    },
    B_FORGET,
    B_DONE,
    B_LAYER,
    B_BACK,
  ]
}
