//! The full screen as text: snapshots of whole frames at several sizes,
//! and what clicks and keys on its parts do.
//!
//! The snapshots are in `snapshots/`; `CHOOK_BLESS=1 cargo test -p chook
//! fullscreen` writes them anew (look at them before committing).

use std::time::Instant;

use chook_protocol as p;
use serde_json::json;

use super::grid::{BOLD, UNDERLINE};
use super::keys::{ALT, CTRL, SHIFT};
use super::keys::{BUTTON_LEFT, Code, Key, Mouse, MouseKind, Token};
use super::panels::{Effect, MemView, Tab, Want};
use super::ui::{Focus, Mode, Prefs, Ui, layout};
use super::vt::Term;

fn snapshot(name: &str, actual: &str) {
  let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
    .join("src/fullscreen/snapshots")
    .join(format!("{name}.txt"));
  if std::env::var_os("CHOOK_BLESS").is_some() {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, actual).unwrap();
    return;
  }
  let expected = std::fs::read_to_string(&path).unwrap_or_else(|_| {
    panic!(
      "no snapshot {}; CHOOK_BLESS=1 writes it. The frame:\n{actual}",
      path.display()
    )
  });
  assert_eq!(
    actual,
    expected,
    "the frame differs from {}:\n{actual}",
    path.display()
  );
}

/// A chat on its terminal of `w` by `h`: `n` lines of conversation
/// scrolling above a box and a status line, as the chat draws them.
fn chat(w: usize, h: usize, n: usize) -> Term {
  let mut t = Term::new(w, h);
  let foot = 4.min(h - 1);
  let top = h - foot;
  let rule = "─".repeat(w.saturating_sub(4));
  t.feed(format!("\x1b[1;{top}r").as_bytes());
  t.feed(format!("\x1b[{};1H ╭{rule}╮", top + 1).as_bytes());
  if foot >= 3 {
    let inner = w.saturating_sub(6);
    t.feed(
      format!(
        "\x1b[{};1H │ > {:<inner$} │",
        top + 2,
        "Ask anything · /help for commands",
        inner = inner.saturating_sub(2)
      )
      .as_bytes(),
    );
    t.feed(format!("\x1b[{};1H ╰{rule}╯", top + 3).as_bytes());
  }
  if foot >= 4 {
    t.feed(format!("\x1b[{};1H  (•> gemini · auto-edit", top + 4).as_bytes());
  }
  t.feed(b"\x1b[1;1H");
  for i in 0..n {
    if i > 0 {
      t.feed(b"\r\n");
    }
    if i % 3 == 0 {
      t.feed(format!(" › question {i}").as_bytes());
    } else {
      t.feed(format!(" ● answer line {i}").as_bytes());
    }
  }
  t.feed(b"\x1b[?25l");
  t
}

fn status() -> p::Status {
  serde_json::from_value(json!({
    "model": "gemini",
    "provider": "gemini",
    "mode": "auto-edit",
    "tools": true,
    "busy": false,
    "title": "Fix the login",
    "conversation": "c-42",
    "session_cost": 0.0123,
    "memory": {"enabled": true, "facts": 14, "instructions": ["CHOOK.md"]},
    "tasks": [
      {"id": "1", "title": "Read the login code", "state": "done"},
      {"id": "2", "title": "Review the session handling",
       "state": "in_progress", "helper": "login"},
      {"id": "3", "title": "Write the summary", "state": "open"}
    ]
  }))
  .unwrap()
}

fn helpers() -> Vec<p::HelperInfo> {
  serde_json::from_value(json!([
    {"workspace": "proj-login", "short_name": "login", "state": "running",
     "task": "review the session handling", "elapsed_secs": 41,
     "files_changed": 2},
    {"workspace": "proj-api", "short_name": "api", "state": "done",
     "task": "document the API", "elapsed_secs": 300,
     "question": {"id": 7, "question": "cents or euros?"}}
  ]))
  .unwrap()
}

fn setup(cols: usize, rows: usize, prefs: Prefs) -> (Ui, Term) {
  let mut ui = Ui::new(cols, rows, prefs, false);
  ui.place = "proj".into();
  // The same in every snapshot, whatever the release.
  ui.version = "chook 0.0.0 (abc1234)".into();
  let (w, h) = ui.inner_size();
  (ui, chat(w, h, 60))
}

fn frame(ui: &mut Ui, term: &Term) -> String {
  ui.render(term, Instant::now()).0.plain()
}

fn with_data(ui: &mut Ui) {
  ui.panels.data.status = Some(status());
  ui.panels.data.helpers = helpers();
}

/// Where `text` is on screen: column, row.
fn find(screen: &str, text: &str) -> (usize, usize) {
  for (y, line) in screen.lines().enumerate() {
    if let Some(i) = line.find(text) {
      return (super::grid::text_width(&line[..i]), y);
    }
  }
  panic!("{text:?} is not on screen:\n{screen}");
}

fn click(ui: &mut Ui, term: &Term, x: usize, y: usize) -> Vec<Effect> {
  let now = Instant::now();
  let press = Mouse {
    kind: MouseKind::Press(BUTTON_LEFT),
    x,
    y,
    mods: 0,
  };
  let mut e = ui.token(term, Token::Mouse(press), now);
  let release = Mouse {
    kind: MouseKind::Release(BUTTON_LEFT),
    ..press
  };
  e.extend(ui.token(term, Token::Mouse(release), now));
  e
}

fn key(
  ui: &mut Ui,
  term: &Term,
  code: Code,
  mods: u8,
  raw: &[u8],
) -> Vec<Effect> {
  ui.token(
    term,
    Token::Key(Key::new(code, mods), raw.to_vec()),
    Instant::now(),
  )
}

#[test]
fn layout_at_several_sizes() {
  let p = Prefs::default();
  // No frames: the chat has the whole width, between the tab bar and
  // the hint bar.
  let l = layout(100, 30, p);
  assert!(l.top.is_some() && l.hints.is_some());
  assert_eq!(
    (l.inner.x, l.inner.y, l.inner.w, l.inner.h),
    (0, 1, 100, 28)
  );
  // The side pane: a column of space, its line, a space, its content.
  let l = layout(100, 30, Prefs { side: true, ..p });
  let side = l.side.unwrap();
  assert_eq!((side.x, side.w), (74, 26));
  assert_eq!(l.inner.w, 73);
  assert_eq!(l.side_inner.unwrap().x, 76);
  // Too narrow for the side pane, too short for the hints.
  let l = layout(70, 13, Prefs { side: true, ..p });
  assert!(l.side.is_none() && l.hints.is_none());
  assert_eq!((l.inner.w, l.inner.h), (70, 12));
  // Tiny: the chat gets everything.
  let l = layout(30, 8, p);
  assert!(l.top.is_none());
  assert_eq!((l.inner.w, l.inner.h), (30, 8));
}

#[test]
fn snapshot_chat_100x30() {
  let (mut ui, term) = setup(100, 30, Prefs::default());
  with_data(&mut ui);
  snapshot("chat-100x30", &frame(&mut ui, &term));
}

/// The chat's own helper rows keep only what works or waits; a finished
/// helper stays in the side pane (and the Agents tab).
#[test]
fn finished_helpers_stay_in_the_side_pane() {
  let (mut ui, term) = setup(
    120,
    32,
    Prefs {
      side: true,
      ..Prefs::default()
    },
  );
  with_data(&mut ui);
  let screen = frame(&mut ui, &term);
  let side: Vec<&str> = screen
    .lines()
    .filter_map(|l| l.split_once('│').map(|(_, r)| r))
    .collect();
  assert!(side.iter().any(|l| l.contains("Agents · 2")), "{screen}");
  assert!(side.iter().any(|l| l.contains("api")), "{screen}");
}

#[test]
fn snapshot_chat_with_side_pane_120x32() {
  let (mut ui, term) = setup(
    120,
    32,
    Prefs {
      side: true,
      ..Prefs::default()
    },
  );
  with_data(&mut ui);
  snapshot("chat-side-120x32", &frame(&mut ui, &term));
}

#[test]
fn snapshot_small_windows() {
  let (mut ui, term) = setup(60, 16, Prefs::default());
  with_data(&mut ui);
  snapshot("chat-60x16", &frame(&mut ui, &term));
  let (mut ui, term) = setup(45, 12, Prefs::default());
  with_data(&mut ui);
  snapshot("chat-45x12", &frame(&mut ui, &term));
  let (mut ui, term) = setup(30, 8, Prefs::default());
  with_data(&mut ui);
  snapshot("chat-30x8", &frame(&mut ui, &term));
}

#[test]
fn snapshot_agents_and_memory_tabs() {
  let (mut ui, term) = setup(100, 24, Prefs::default());
  with_data(&mut ui);
  let _ = ui.show(Tab::Agents);
  snapshot("agents-100x24", &frame(&mut ui, &term));
  let _ = ui.show(Tab::Memory);
  let layers: p::MemoryLayers = serde_json::from_value(json!({
    "layers": [
      {"id": "agent:main", "kind": "agent", "label": "agent main",
       "facts": 2, "writable": true},
      {"id": "project:proj", "kind": "project", "label": "project proj",
       "facts": 14, "open_reminders": 1, "writable": true},
      {"id": "global", "kind": "global", "label": "global", "facts": 5,
       "writable": true}
    ],
    "meaning": {"mode": "off"}
  }))
  .unwrap();
  ui.panels.data.layers = Some(Ok(layers));
  snapshot("memory-100x24", &frame(&mut ui, &term));
}

/// Workspaces of every kind, last changed relative to now so that their
/// ages read the same on every run.
fn workspaces_list() -> p::WorkspaceList {
  let ago = |secs: i64| {
    (chrono::Local::now() - chrono::Duration::seconds(secs))
      .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
  };
  serde_json::from_value(json!({
    "workspaces": [
      {"name": "proj-old", "short_name": "old", "state": "done",
       "task": "try the parser rewrite", "branch": "proj-old",
       "created": ago(30 * 86_400), "updated": ago(20 * 86_400),
       "repos": [], "files_changed": 4, "added": 120, "removed": 30,
       "disk_bytes": 412_000_000, "stale": true},
      {"name": "proj-docs", "short_name": "docs", "state": "merged",
       "task": "document the flags", "branch": "proj-docs",
       "created": ago(3 * 3600), "updated": ago(2 * 3600), "repos": [],
       "files_changed": 1, "added": 12, "removed": 2,
       "disk_bytes": 300_000_000},
      {"name": "proj-login", "short_name": "login", "state": "running",
       "task": "review the session handling", "branch": "proj-login",
       "live": true, "created": ago(300), "updated": ago(300),
       "repos": [], "disk_pending": true}
    ],
    "workspaces_dir": "~/.local/share/chook/workspaces",
    "disk_bytes": 712_000_000, "disk_pending": true, "stale_days": 14
  }))
  .unwrap()
}

#[test]
fn snapshot_workspaces_tab_with_sizes_ages_and_stale_ones() {
  let (mut ui, term) = setup(110, 16, Prefs::default());
  with_data(&mut ui);
  let _ = ui.show(Tab::Workspaces);
  ui.panels.data.workspaces = Some(Ok(workspaces_list()));
  let screen = frame(&mut ui, &term);
  snapshot("workspaces-110x16", &screen);
  // The total, how many are stale, and per workspace its size and age.
  assert!(
    screen.contains("Workspaces · 3 · 712 MB… · 1 stale"),
    "{screen}"
  );
  assert!(screen.contains("done stale"), "{screen}");
  assert!(screen.contains("412 MB"), "{screen}");
  assert!(screen.contains("20d"), "{screen}");
}

#[test]
fn the_workspaces_folder_shows_the_home_folder_as_a_tilde() {
  let Some(home) = chook_core::paths::home_dir() else {
    return;
  };
  let dir = home.join("chook-data").join("workspaces");
  let (mut ui, term) = setup(110, 16, Prefs::default());
  with_data(&mut ui);
  let _ = ui.show(Tab::Workspaces);
  let mut list = workspaces_list();
  list.workspaces_dir = Some(dir.display().to_string());
  ui.panels.data.workspaces = Some(Ok(list));
  let screen = frame(&mut ui, &term);
  let shown = format!("~{}chook-data", std::path::MAIN_SEPARATOR);
  assert!(screen.contains(&shown), "{screen}");
  assert!(!screen.contains(&home.display().to_string()), "{screen}");
}

#[test]
fn stale_workspaces_are_pruned_after_a_yes() {
  let (mut ui, term) = setup(110, 16, Prefs::default());
  with_data(&mut ui);
  press(&mut ui, &term, Code::Char('4'), ALT);
  ui.panels.data.workspaces = Some(Ok(workspaces_list()));
  press(&mut ui, &term, Code::Char('P'), 0);
  let screen = frame(&mut ui, &term);
  assert!(
    screen.contains(
      "delete 1 stale (unmerged work, unchanged for 14 days or more)?"
    ),
    "{screen}"
  );
  let effects = press(&mut ui, &term, Code::Char('y'), 0);
  assert!(
    matches!(
      &effects[..],
      [Effect::Rpc(_, m, params)]
        if *m == p::method::WORKSPACES_PRUNE && params["stale"] == true
    ),
    "{effects:?}"
  );
  // The plain prune deletes the merged ones.
  press(&mut ui, &term, Code::Char('p'), 0);
  let screen = frame(&mut ui, &term);
  assert!(screen.contains("delete 1 merged?"), "{screen}");
  let effects = press(&mut ui, &term, Code::Char('y'), 0);
  assert!(
    matches!(
      &effects[..],
      [Effect::Rpc(_, m, params)]
        if *m == p::method::WORKSPACES_PRUNE && params["stale"] == false
    ),
    "{effects:?}"
  );
}

#[test]
fn clicking_the_memory_tab_opens_it_and_asks_for_the_layers() {
  let (mut ui, term) = setup(100, 30, Prefs::default());
  with_data(&mut ui);
  let screen = frame(&mut ui, &term);
  let (x, y) = find(&screen, "Memory");
  let effects = click(&mut ui, &term, x + 1, y);
  assert_eq!(ui.tab, Tab::Memory);
  assert!(
    effects.iter().any(|e| matches!(
      e,
      Effect::Rpc(Want::Layers, m, _) if *m == p::method::MEMORY_LAYERS
    )),
    "{effects:?}"
  );
  // Esc goes back to the chat.
  key(&mut ui, &term, Code::Esc, 0, b"\x1b");
  assert_eq!(ui.tab, Tab::Chat);
}

#[test]
fn rows_and_buttons_of_the_agents_tab_act_on_the_helper() {
  let (mut ui, term) = setup(100, 30, Prefs::default());
  with_data(&mut ui);
  let _ = ui.show(Tab::Agents);
  let screen = frame(&mut ui, &term);
  // A click selects the row of `api`; its key in the hint bar merges it
  // in the chat.
  let (x, y) = find(&screen, " api ");
  click(&mut ui, &term, x + 2, y);
  let screen = frame(&mut ui, &term);
  let (bx, by) = find(&screen, "M merge");
  assert_eq!(by, 29, "in the hint bar:\n{screen}");
  let effects = click(&mut ui, &term, bx, by);
  assert_eq!(effects, [Effect::Command("/merge api".into())]);
  assert_eq!(ui.tab, Tab::Chat, "the chat shows the merge");
  // Cancel goes to the engine directly (the selection stayed on api).
  let _ = ui.show(Tab::Agents);
  let effects = key(&mut ui, &term, Code::Char('c'), 0, b"c");
  assert!(matches!(
    &effects[..],
    [Effect::Rpc(Want::Done(_), m, params)]
      if *m == p::method::HELPERS_CANCEL && params["name"] == "api"
  ));
  // A message is typed into the line under the list, then sent.
  key(&mut ui, &term, Code::Char('m'), 0, b"m");
  for c in "hi".chars() {
    key(&mut ui, &term, Code::Char(c), 0, c.to_string().as_bytes());
  }
  let screen = frame(&mut ui, &term);
  assert!(screen.contains("message to api: hi"), "{screen}");
  let effects = key(&mut ui, &term, Code::Enter, 0, b"\r");
  assert!(matches!(
    &effects[..],
    [Effect::Rpc(Want::Done(_), m, params)]
      if *m == p::method::HELPERS_SEND && params["text"] == "hi"
  ));
  // Typing anything else goes to the chat's box, and the chat comes to
  // the front.
  let effects = key(&mut ui, &term, Code::Char('z'), 0, b"z");
  assert_eq!(effects, [Effect::Forward(b"z".to_vec())]);
  assert_eq!(ui.tab, Tab::Chat);
}

#[test]
fn a_helper_in_the_side_pane_is_watched_with_a_click() {
  let (mut ui, term) = setup(
    120,
    32,
    Prefs {
      side: true,
      ..Prefs::default()
    },
  );
  with_data(&mut ui);
  let _ = ui.show(Tab::Tasks);
  let screen = frame(&mut ui, &term);
  let side_x = 120 - 30;
  let (x, y) = screen
    .lines()
    .enumerate()
    .find_map(|(y, l)| {
      let col = super::grid::text_width(l.get(..l.rfind("login")?)?);
      (col > side_x).then_some((col, y))
    })
    .expect("login in the side pane");
  let effects = click(&mut ui, &term, x, y);
  assert_eq!(
    effects,
    [Effect::Command("/watch login".into())],
    "clicked {x},{y}:\n{screen}"
  );
  assert_eq!(ui.tab, Tab::Chat);
}

#[test]
fn the_wheel_scrolls_and_typing_follows_the_end_again() {
  let (mut ui, term) = setup(100, 30, Prefs::default());
  frame(&mut ui, &term);
  let wheel = Mouse {
    kind: MouseKind::WheelUp,
    x: 10,
    y: 5,
    mods: 0,
  };
  ui.token(&term, Token::Mouse(wheel), Instant::now());
  assert_eq!(ui.viewer.offset, 3);
  // How far back, in the tab bar: in short where the tabs need the room.
  let screen = frame(&mut ui, &term);
  let top = screen.lines().next().unwrap();
  assert!(top.contains("↑ 3/") && top.contains("Files"), "{screen}");
  ui.resize(140, 30);
  let screen = frame(&mut ui, &term);
  assert!(screen.contains("↑ 3 of 36 lines back"), "{screen}");
  // The chat's footer stays put while the conversation scrolls.
  assert!(screen.contains("Ask anything"), "{screen}");
  let effects = key(&mut ui, &term, Code::Char('x'), 0, b"x");
  assert_eq!(effects, [Effect::Forward(b"x".to_vec())]);
  assert!(ui.viewer.following());
}

#[test]
fn page_up_scrolls_and_search_finds_in_scroll_mode() {
  let (mut ui, term) = setup(100, 30, Prefs::default());
  frame(&mut ui, &term);
  key(&mut ui, &term, Code::PageUp, 0, b"\x1b[5~");
  assert_eq!(ui.mode, Mode::Scroll);
  assert!(ui.viewer.offset > 0);
  key(&mut ui, &term, Code::Home, 0, b"\x1b[H");
  assert_eq!(ui.viewer.offset, term.history_len());
  key(&mut ui, &term, Code::Char('/'), 0, b"/");
  assert_eq!(ui.mode, Mode::Search);
  for c in "question 57".chars() {
    key(&mut ui, &term, Code::Char(c), 0, c.to_string().as_bytes());
  }
  key(&mut ui, &term, Code::Enter, 0, b"\r");
  assert_eq!(ui.mode, Mode::Scroll);
  let screen = frame(&mut ui, &term);
  assert!(screen.contains("› question 57"), "{screen}");
  assert!(screen.contains("1/1"), "the search's status: {screen}");
  key(&mut ui, &term, Code::Esc, 0, b"\x1b");
  assert_eq!(ui.mode, Mode::Normal);
  assert!(ui.viewer.following());
  // While a list is open in the chat, PgUp is the list's.
  ui.picker = true;
  let effects = key(&mut ui, &term, Code::PageUp, 0, b"\x1b[5~");
  assert_eq!(effects, [Effect::Forward(b"\x1b[5~".to_vec())]);
}

#[test]
fn dragging_over_the_conversation_copies_it() {
  let (mut ui, term) = setup(100, 30, Prefs::default());
  let screen = frame(&mut ui, &term);
  let (x, y) = find(&screen, "answer line 58");
  let now = Instant::now();
  let at = |kind, x, y| {
    Token::Mouse(Mouse {
      kind,
      x,
      y,
      mods: 0,
    })
  };
  ui.token(&term, at(MouseKind::Press(BUTTON_LEFT), x, y), now);
  ui.token(&term, at(MouseKind::Drag(BUTTON_LEFT), x + 3, y + 1), now);
  let effects = ui.token(
    &term,
    at(MouseKind::Release(BUTTON_LEFT), x + 3, y + 1),
    now,
  );
  assert_eq!(effects, [Effect::Copy("answer line 58\n ● answ".into())]);
  let shown = frame(&mut ui, &term);
  assert!(shown.contains("copied 22 characters"), "{shown}");
  // A double click copies a word.
  let (wx, wy) = find(&shown, "question 57");
  ui.token(&term, at(MouseKind::Press(BUTTON_LEFT), wx + 2, wy), now);
  ui.token(&term, at(MouseKind::Release(BUTTON_LEFT), wx + 2, wy), now);
  let effects =
    ui.token(&term, at(MouseKind::Press(BUTTON_LEFT), wx + 2, wy), now);
  assert_eq!(effects, [Effect::Copy("question".into())]);
}

#[test]
fn clicks_on_the_chats_box_go_to_the_chat_when_it_asks_for_the_mouse() {
  let (mut ui, mut term) = setup(100, 30, Prefs::default());
  let screen = frame(&mut ui, &term);
  let (x, y) = find(&screen, "Ask anything");
  // Not asked for: nothing.
  assert!(click(&mut ui, &term, x, y).is_empty());
  term.feed(b"\x1b[?1000h\x1b[?1006h");
  let effects = click(&mut ui, &term, x, y);
  let inner = ui.layout().inner;
  let (cx, cy) = (x - inner.x + 1, y - inner.y + 1);
  assert_eq!(
    effects,
    [
      Effect::Forward(format!("\x1b[<0;{cx};{cy}M").into_bytes()),
      Effect::Forward(format!("\x1b[<0;{cx};{cy}m").into_bytes()),
    ]
  );
}

#[test]
fn tab_mode_picks_tabs_and_toggles_the_side_pane() {
  let (mut ui, term) = setup(100, 30, Prefs::default());
  key(&mut ui, &term, Code::Char('t'), super::keys::CTRL, b"\x14");
  assert_eq!(ui.mode, Mode::Tabs);
  let screen = frame(&mut ui, &term);
  assert!(screen.contains("side pane"), "the hints: {screen}");
  key(&mut ui, &term, Code::Char('w'), 0, b"w");
  assert_eq!((ui.tab, ui.mode), (Tab::Workspaces, Mode::Normal));
  key(&mut ui, &term, Code::Char('t'), super::keys::CTRL, b"\x14");
  key(&mut ui, &term, Code::Char('s'), 0, b"s");
  assert!(ui.prefs.side);
  // Ctrl+Z suspends from anywhere.
  let effects =
    key(&mut ui, &term, Code::Char('z'), super::keys::CTRL, b"\x1a");
  assert_eq!(effects, [Effect::Suspend]);
}

#[test]
fn forgetting_a_note_asks_first() {
  let (mut ui, term) = setup(100, 30, Prefs::default());
  let _ = ui.show(Tab::Memory);
  let fact: p::MemoryFact = serde_json::from_value(json!({
    "name": "prefers-short-answers", "kind": "user", "region": "global",
    "layer": "global", "region_label": "global",
    "description": "Karl likes it short", "importance": 2,
    "source": "user", "created": "2026-11-01T00:00:00Z",
    "updated": "2026-11-02T00:00:00Z"
  }))
  .unwrap();
  ui.panels.memory = MemView::Facts {
    layer: "global".into(),
    label: "global".into(),
    facts: Some(Ok(vec![fact])),
  };
  let effects = key(&mut ui, &term, Code::Char('x'), 0, b"x");
  assert!(effects.is_empty());
  let screen = frame(&mut ui, &term);
  assert!(screen.contains("forget prefers-short-answers?"), "{screen}");
  let effects = key(&mut ui, &term, Code::Char('y'), 0, b"y");
  assert!(matches!(
    &effects[..],
    [Effect::Rpc(Want::Done(_), m, params)]
      if *m == p::method::MEMORY_FORGET
        && params["name"] == "@global/prefers-short-answers"
  ));
}

#[test]
fn inline_is_kept_when_asked_for_or_without_a_terminal() {
  use chook_core::config::{TuiConfig, TuiMode};
  assert!(!super::wanted(true, None));
  let inline = TuiConfig {
    mode: Some(TuiMode::Inline),
    ..TuiConfig::default()
  };
  assert!(!super::wanted(false, Some(&inline)));
  // The tests' output is not a terminal.
  assert!(!super::wanted(false, None));
}

// ---- Keyboard only ----

fn press(ui: &mut Ui, term: &Term, code: Code, mods: u8) -> Vec<Effect> {
  // The bytes do not matter to the full screen's own keys; typed text
  // is checked by the tests that forward it.
  let raw = match code {
    Code::Char(c) if mods == 0 => c.to_string().into_bytes(),
    _ => b"\x1b[?".to_vec(),
  };
  key(ui, term, code, mods, &raw)
}

fn layers() -> p::MemoryLayers {
  serde_json::from_value(json!({
    "layers": [
      {"id": "agent:main", "kind": "agent", "label": "agent main",
       "facts": 2, "writable": true},
      {"id": "project:proj", "kind": "project", "label": "project proj",
       "facts": 14, "open_reminders": 1, "writable": true},
      {"id": "global", "kind": "global", "label": "global", "facts": 5,
       "writable": true}
    ],
    "meaning": {"mode": "off"}
  }))
  .unwrap()
}

fn fact(name: &str, reminder: bool) -> p::MemoryFact {
  let mut v = json!({
    "name": name, "kind": "user", "region": "global",
    "layer": "global", "region_label": "global",
    "description": format!("about {name}"), "importance": 2,
    "source": "user", "created": "2026-11-01T00:00:00Z",
    "updated": "2026-11-02T00:00:00Z"
  });
  if reminder {
    v["reminder"] = json!({});
  }
  serde_json::from_value(v).unwrap()
}

/// The facts the engine answers for `layer`.
fn give_facts(ui: &mut Ui, layer: &str, facts: Vec<p::MemoryFact>) {
  let list = json!({"facts": facts, "regions": [], "enabled": true});
  let label = layer.to_string();
  ui.panels.answer(
    Tab::Memory,
    Want::Facts {
      layer: layer.into(),
      label,
    },
    Ok(list),
  );
}

fn rpc_method(effects: &[Effect]) -> Option<&'static str> {
  effects.iter().find_map(|e| match e {
    Effect::Rpc(_, m, _) => Some(*m),
    _ => None,
  })
}

#[test]
fn alt_digits_and_function_keys_pick_the_tabs() {
  let (mut ui, term) = setup(100, 30, Prefs::default());
  for (i, tab) in Tab::ALL.iter().enumerate() {
    let digit = char::from(b'1' + i as u8);
    let effects = press(&mut ui, &term, Code::Char(digit), ALT);
    assert_eq!(ui.tab, *tab, "Alt+{digit}");
    // Nothing of it reaches the chat.
    assert!(
      !effects.iter().any(|e| matches!(e, Effect::Forward(_))),
      "{effects:?}"
    );
    press(&mut ui, &term, Code::F(1), 0);
    assert_eq!(ui.tab, Tab::Chat);
    press(&mut ui, &term, Code::F(i as u8 + 1), 0);
    assert_eq!(ui.tab, *tab, "F{}", i + 1);
    press(&mut ui, &term, Code::F(1), 0);
  }
  // Alt+8, Alt+9 and Alt+0 stay the chat's (watch a helper, the main
  // agent).
  let effects = key(&mut ui, &term, Code::Char('0'), ALT, b"\x1b0");
  assert_eq!(effects, [Effect::Forward(b"\x1b0".to_vec())]);
  let effects = key(&mut ui, &term, Code::Char('8'), ALT, b"\x1b8");
  assert_eq!(effects, [Effect::Forward(b"\x1b8".to_vec())]);
  assert_eq!(ui.tab, Tab::Chat);
}

#[test]
fn ctrl_page_keys_and_alt_arrows_go_to_the_tab_before_and_after() {
  let (mut ui, term) = setup(100, 30, Prefs::default());
  press(&mut ui, &term, Code::PageDown, CTRL);
  assert_eq!(ui.tab, Tab::Agents);
  press(&mut ui, &term, Code::PageDown, CTRL);
  assert_eq!(ui.tab, Tab::Memory);
  press(&mut ui, &term, Code::PageUp, CTRL);
  assert_eq!(ui.tab, Tab::Agents);
  // Outside the chat, Alt+Right and Alt+Left do the same.
  press(&mut ui, &term, Code::Right, ALT);
  assert_eq!(ui.tab, Tab::Memory);
  press(&mut ui, &term, Code::Left, ALT);
  press(&mut ui, &term, Code::Left, ALT);
  assert_eq!(ui.tab, Tab::Chat);
  // From the chat round to the last tab.
  press(&mut ui, &term, Code::PageUp, CTRL);
  assert_eq!(ui.tab, Tab::Files);
  press(&mut ui, &term, Code::PageDown, CTRL);
  assert_eq!(ui.tab, Tab::Chat);
  // In the chat, Alt+Left and Alt+Right move the box's cursor by words.
  let effects = key(&mut ui, &term, Code::Left, ALT, b"\x1b[1;3D");
  assert_eq!(effects, [Effect::Forward(b"\x1b[1;3D".to_vec())]);
  assert_eq!(ui.tab, Tab::Chat);
  // Esc in a tab: back to the chat.
  press(&mut ui, &term, Code::Char('4'), ALT);
  assert_eq!(ui.tab, Tab::Workspaces);
  press(&mut ui, &term, Code::Esc, 0);
  assert_eq!(ui.tab, Tab::Chat);
}

#[test]
fn the_tab_keys_work_in_scroll_mode_and_after_ctrl_t() {
  let (mut ui, term) = setup(100, 30, Prefs::default());
  frame(&mut ui, &term);
  press(&mut ui, &term, Code::PageUp, 0);
  assert_eq!(ui.mode, Mode::Scroll);
  press(&mut ui, &term, Code::Char('3'), ALT);
  assert_eq!((ui.tab, ui.mode), (Tab::Memory, Mode::Normal));
  key(&mut ui, &term, Code::Char('t'), CTRL, b"\x14");
  assert_eq!(ui.mode, Mode::Tabs);
  press(&mut ui, &term, Code::Char('2'), ALT);
  assert_eq!((ui.tab, ui.mode), (Tab::Agents, Mode::Normal));
  // While a search is typed, the keys are the search's.
  press(&mut ui, &term, Code::F(1), 0);
  press(&mut ui, &term, Code::PageUp, 0);
  press(&mut ui, &term, Code::Char('/'), 0);
  assert_eq!(ui.mode, Mode::Search);
  press(&mut ui, &term, Code::Char('3'), ALT);
  assert_eq!((ui.tab, ui.mode), (Tab::Chat, Mode::Search));
}

#[test]
fn the_agents_tab_by_keys() {
  let (mut ui, term) = setup(100, 30, Prefs::default());
  with_data(&mut ui);
  press(&mut ui, &term, Code::Char('2'), ALT);
  assert_eq!(ui.tab, Tab::Agents);
  // j and k, Down and Up, End and Home move the selection.
  press(&mut ui, &term, Code::Char('j'), 0);
  let selected = |ui: &Ui| ui.panels.sheet(Tab::Agents, 80, 10).selected;
  assert_eq!(selected(&ui), Some(1));
  press(&mut ui, &term, Code::Char('k'), 0);
  assert_eq!(selected(&ui), Some(0));
  press(&mut ui, &term, Code::End, 0);
  assert_eq!(selected(&ui), Some(1));
  press(&mut ui, &term, Code::Up, 0);
  press(&mut ui, &term, Code::Down, 0);
  assert_eq!(selected(&ui), Some(1));
  // Each action key on api, the selected helper.
  let cases: [(char, Effect); 3] = [
    ('w', Effect::Command("/watch api".into())),
    ('M', Effect::Command("/merge api".into())),
    ('d', Effect::Command("/drop api".into())),
  ];
  for (c, want) in cases {
    let effects = press(&mut ui, &term, Code::Char(c), 0);
    assert_eq!(effects, [want], "{c}");
    assert_eq!(ui.tab, Tab::Chat, "{c} shows the chat");
    press(&mut ui, &term, Code::Char('2'), ALT);
  }
  let effects = press(&mut ui, &term, Code::Enter, 0);
  assert_eq!(effects, [Effect::Command("/watch api".into())]);
  press(&mut ui, &term, Code::Char('2'), ALT);
  let effects = press(&mut ui, &term, Code::Char('r'), 0);
  assert_eq!(effects, [Effect::Type("/nick api ".into())]);
  press(&mut ui, &term, Code::Char('2'), ALT);
  let effects = press(&mut ui, &term, Code::Char('c'), 0);
  assert_eq!(rpc_method(&effects), Some(p::method::HELPERS_CANCEL));
  // a answers api's question, in the line under the list.
  press(&mut ui, &term, Code::Char('a'), 0);
  for c in "cents".chars() {
    press(&mut ui, &term, Code::Char(c), 0);
  }
  let screen = frame(&mut ui, &term);
  assert!(screen.contains("cents or euros?): cents"), "{screen}");
  assert!(screen.contains("Enter done"), "the hints: {screen}");
  let effects = press(&mut ui, &term, Code::Enter, 0);
  assert!(matches!(
    &effects[..],
    [Effect::Rpc(_, m, params)]
      if *m == p::method::HELPERS_ANSWER && params["id"] == 7
  ));
  // m: a message; Esc drops it, a second Esc goes to the chat.
  press(&mut ui, &term, Code::Char('m'), 0);
  press(&mut ui, &term, Code::Char('x'), 0);
  press(&mut ui, &term, Code::Esc, 0);
  assert_eq!(ui.tab, Tab::Agents);
  assert!(ui.panels.ask.is_none());
  press(&mut ui, &term, Code::Esc, 0);
  assert_eq!(ui.tab, Tab::Chat);
}

#[test]
fn shift_with_a_letter_through_the_keyboard_protocol_is_the_capital() {
  let (mut ui, term) = setup(100, 30, Prefs::default());
  with_data(&mut ui);
  press(&mut ui, &term, Code::Char('2'), ALT);
  let mut t = super::keys::Tokenizer::default();
  let tokens = t.feed(b"\x1b[109;2u");
  let effects = ui.token(&term, tokens[0].clone(), Instant::now());
  assert_eq!(effects, [Effect::Command("/merge login".into())]);
}

#[test]
fn the_memory_tab_by_keys() {
  let (mut ui, term) = setup(100, 30, Prefs::default());
  let effects = press(&mut ui, &term, Code::Char('3'), ALT);
  assert_eq!(rpc_method(&effects), Some(p::method::MEMORY_LAYERS));
  ui.panels.data.layers = Some(Ok(layers()));
  // Down, Enter: the project's facts.
  press(&mut ui, &term, Code::Down, 0);
  let effects = press(&mut ui, &term, Code::Enter, 0);
  assert!(matches!(
    &effects[..],
    [Effect::Rpc(_, m, params)]
      if *m == p::method::MEMORY_LIST && params["layer"] == "project:proj"
  ));
  give_facts(
    &mut ui,
    "project:proj",
    vec![fact("short-answers", false), fact("call-mum", true)],
  );
  let screen = frame(&mut ui, &term);
  assert!(screen.contains("Memory · project proj"), "{screen}");
  // Tab: the next layer, Shift+Tab the one before.
  let effects = press(&mut ui, &term, Code::Tab, 0);
  assert!(matches!(
    &effects[..],
    [Effect::Rpc(_, _, params)] if params["layer"] == "global"
  ));
  let effects = press(&mut ui, &term, Code::BackTab, SHIFT);
  assert!(matches!(
    &effects[..],
    [Effect::Rpc(_, _, params)] if params["layer"] == "project:proj"
  ));
  give_facts(
    &mut ui,
    "project:proj",
    vec![fact("short-answers", false), fact("call-mum", true)],
  );
  // t marks the reminder done; e changes the description; x forgets.
  press(&mut ui, &term, Code::Char('j'), 0);
  let effects = press(&mut ui, &term, Code::Char('t'), 0);
  assert!(matches!(
    &effects[..],
    [Effect::Rpc(_, m, params)]
      if *m == p::method::MEMORY_UPDATE && params["done"] == true
  ));
  press(&mut ui, &term, Code::Char('e'), 0);
  let screen = frame(&mut ui, &term);
  assert!(
    screen.contains("new description of call-mum: about call-mum"),
    "{screen}"
  );
  press(&mut ui, &term, Code::Esc, 0);
  press(&mut ui, &term, Code::Char('x'), 0);
  let screen = frame(&mut ui, &term);
  assert!(screen.contains("forget call-mum?"), "{screen}");
  press(&mut ui, &term, Code::Char('n'), 0);
  // Enter reads the fact, Esc goes back to the list, again to the
  // layers (with the project selected), again to the chat.
  let effects = press(&mut ui, &term, Code::Enter, 0);
  assert_eq!(rpc_method(&effects), Some(p::method::MEMORY_GET));
  assert!(matches!(ui.panels.memory, MemView::Fact { .. }));
  press(&mut ui, &term, Code::Esc, 0);
  assert!(matches!(ui.panels.memory, MemView::Facts { .. }));
  press(&mut ui, &term, Code::Esc, 0);
  assert!(matches!(ui.panels.memory, MemView::Layers));
  assert_eq!(ui.panels.sheet(Tab::Memory, 80, 10).selected, Some(1));
  // / searches.
  press(&mut ui, &term, Code::Char('/'), 0);
  for c in "mum".chars() {
    press(&mut ui, &term, Code::Char(c), 0);
  }
  let effects = press(&mut ui, &term, Code::Enter, 0);
  assert!(matches!(
    &effects[..],
    [Effect::Rpc(_, m, params)]
      if *m == p::method::MEMORY_RECALL && params["query"] == "mum"
  ));
  press(&mut ui, &term, Code::Esc, 0);
  press(&mut ui, &term, Code::Esc, 0);
  assert_eq!(ui.tab, Tab::Chat);
}

#[test]
fn the_other_tabs_by_keys() {
  let (mut ui, term) = setup(100, 30, Prefs::default());
  with_data(&mut ui);
  // Workspaces: M asks before it merges, w watches a live one.
  press(&mut ui, &term, Code::Char('4'), ALT);
  let list: p::WorkspaceList = serde_json::from_value(json!({
    "workspaces": [{
      "name": "proj-login", "short_name": "login", "state": "running",
      "task": "review", "branch": "chook/login", "live": true,
      "created": "2026-11-30T10:00:00Z", "repos": [], "files_changed": 2
    }]
  }))
  .unwrap();
  ui.panels.data.workspaces = Some(Ok(list));
  press(&mut ui, &term, Code::Char('M'), 0);
  let screen = frame(&mut ui, &term);
  assert!(screen.contains("merge login (2 files)"), "{screen}");
  let effects = press(&mut ui, &term, Code::Char('y'), 0);
  assert_eq!(rpc_method(&effects), Some(p::method::WORKSPACES_MERGE));
  let effects = press(&mut ui, &term, Code::Char('w'), 0);
  assert_eq!(effects, [Effect::Command("/watch login".into())]);
  // Tasks: Enter watches the helper on the step.
  press(&mut ui, &term, Code::Char('5'), ALT);
  press(&mut ui, &term, Code::Down, 0);
  let effects = press(&mut ui, &term, Code::Enter, 0);
  assert_eq!(effects, [Effect::Command("/watch login".into())]);
  // Board: Enter reads, k keeps (after asking), Esc back.
  press(&mut ui, &term, Code::Char('6'), ALT);
  let board: p::BoardList = serde_json::from_value(json!({
    "entries": [{"id": 3, "author": "api", "kind": "decision",
                 "text": "prices in cents", "at": 0}]
  }))
  .unwrap();
  ui.panels.data.board = Some(Ok(board));
  press(&mut ui, &term, Code::Enter, 0);
  assert_eq!(ui.panels.open_board, Some(3));
  press(&mut ui, &term, Code::Char('k'), 0);
  let effects = press(&mut ui, &term, Code::Enter, 0);
  assert_eq!(rpc_method(&effects), Some(p::method::BOARD_PROMOTE));
  press(&mut ui, &term, Code::Esc, 0);
  assert_eq!((ui.tab, ui.panels.open_board), (Tab::Board, None));
  // Files: Enter on a file asks for its diff, u undoes in the chat.
  press(&mut ui, &term, Code::Char('7'), ALT);
  let cps: p::CheckpointList = serde_json::from_value(json!({
    "turns": [{"turn": 1, "number": 1, "question": "fix it",
               "files": [{"path": "src/a.rs", "change": "modified"}]}]
  }))
  .unwrap();
  ui.panels.data.checkpoints = Some(Ok(cps));
  press(&mut ui, &term, Code::Char('j'), 0);
  let effects = press(&mut ui, &term, Code::Enter, 0);
  assert_eq!(effects, [Effect::Diff("src/a.rs".into())]);
  let effects = press(&mut ui, &term, Code::Char('u'), 0);
  assert_eq!(effects, [Effect::Command("/undo".into())]);
  assert_eq!(ui.tab, Tab::Chat);
}

#[test]
fn a_diff_on_show_follows_its_file_and_says_when_it_changed() {
  let (mut ui, _term) = setup(120, 32, Prefs::default());
  let cps = || {
    Ok(
      json!({"turns": [{"turn": 1, "number": 1, "question": "fix it",
      "files": [{"path": "src/a.rs", "change": "modified"}]}]}),
    )
  };
  // Without a diff on show, the list comes in and that is all.
  let effects = ui.panels.answer(Tab::Files, Want::Checkpoints, cps());
  assert!(effects.is_empty(), "{effects:?}");
  let heading = |ui: &Ui| -> String {
    let sheet = ui.panels.sheet(Tab::Files, 80, 10);
    sheet.heading.iter().map(|(t, _)| t.as_str()).collect()
  };
  ui.panels
    .data
    .show_diff("src/a.rs".into(), vec!["+one".into()]);
  assert_eq!(heading(&ui), "Diff · src/a.rs");
  // The list again (now and then while the tab is on show): the diff
  // is made again, as the turn may have changed the file.
  let effects = ui.panels.answer(Tab::Files, Want::Checkpoints, cps());
  assert_eq!(effects, [Effect::Diff("src/a.rs".into())]);
  ui.panels
    .data
    .show_diff("src/a.rs".into(), vec!["+one".into()]);
  assert_eq!(heading(&ui), "Diff · src/a.rs", "the same: no note");
  ui.panels
    .data
    .show_diff("src/a.rs".into(), vec!["+one".into(), "+two".into()]);
  assert_eq!(heading(&ui), "Diff · src/a.rs · changed while open");
  // Another file's diff starts without the note.
  ui.panels
    .data
    .show_diff("src/b.rs".into(), vec!["-x".into()]);
  assert_eq!(heading(&ui), "Diff · src/b.rs");
}

#[test]
fn the_side_pane_opens_takes_the_focus_and_gives_it_back() {
  let (mut ui, term) = setup(120, 32, Prefs::default());
  with_data(&mut ui);
  press(&mut ui, &term, Code::Char('s'), ALT);
  assert!(ui.prefs.side && ui.layout().side.is_some());
  assert_eq!(ui.focus, Focus::Main);
  // Alt+W: into it. The chat's cursor goes, a row is marked.
  press(&mut ui, &term, Code::Char('w'), ALT);
  assert_eq!(ui.focus, Focus::Side);
  let (_, cursor) = ui.render(&term, Instant::now());
  assert!(cursor.is_none());
  // Down to the helper api, Enter watches it.
  press(&mut ui, &term, Code::Down, 0);
  press(&mut ui, &term, Code::Char('j'), 0);
  let (grid, _) = ui.render(&term, Instant::now());
  let screen = grid.plain();
  assert!(screen.contains("Enter watch"), "the hints: {screen}");
  // The row of api is marked (reversed without colours), in the side
  // pane only.
  let side_x = ui.layout().side_inner.unwrap().x;
  let y = (0..32)
    .find(|&y| grid.text_of(y, side_x, 120).contains("api"))
    .expect("api in the side pane");
  let reversed =
    |x: usize| grid.get(x, y).unwrap().style.flags & super::grid::REVERSE != 0;
  assert!(reversed(side_x) && reversed(119) && !reversed(2));
  let effects = press(&mut ui, &term, Code::Enter, 0);
  assert_eq!(effects, [Effect::Command("/watch api".into())]);
  assert_eq!(ui.focus, Focus::Main);
  // A heading opens its tab.
  press(&mut ui, &term, Code::Char('w'), ALT);
  press(&mut ui, &term, Code::End, 0);
  press(&mut ui, &term, Code::Enter, 0);
  assert_eq!((ui.tab, ui.focus), (Tab::Memory, Focus::Main));
  // Right from a tab's list goes into it, Esc (or Left) back.
  press(&mut ui, &term, Code::Right, 0);
  assert_eq!(ui.focus, Focus::Side);
  press(&mut ui, &term, Code::Esc, 0);
  assert_eq!((ui.tab, ui.focus), (Tab::Memory, Focus::Main));
  // Typing in the side pane goes to the chat's box.
  press(&mut ui, &term, Code::Char('w'), ALT);
  let effects = press(&mut ui, &term, Code::Char('h'), 0);
  assert_eq!(effects, [Effect::Forward(b"h".to_vec())]);
  assert_eq!((ui.tab, ui.focus), (Tab::Chat, Focus::Main));
  // Alt+S closes it, with the focus.
  press(&mut ui, &term, Code::Char('w'), ALT);
  press(&mut ui, &term, Code::Char('s'), ALT);
  assert!(!ui.prefs.side);
  assert_eq!(ui.focus, Focus::Main);
}

#[test]
fn a_narrow_window_says_why_there_is_no_side_pane() {
  let (mut ui, term) = setup(70, 24, Prefs::default());
  press(&mut ui, &term, Code::Char('w'), ALT);
  assert_eq!(ui.focus, Focus::Main);
  let screen = frame(&mut ui, &term);
  assert!(screen.contains("needs a window of 80 columns"), "{screen}");
}

#[test]
fn the_current_tab_and_the_selection_are_marked() {
  let (mut ui, term) = setup(100, 30, Prefs::default());
  with_data(&mut ui);
  press(&mut ui, &term, Code::Char('2'), ALT);
  let (grid, _) = ui.render(&term, Instant::now());
  let screen = grid.plain();
  let (x, _) = find(&screen, "Agents");
  let style = grid.get(x, 0).unwrap().style;
  assert!(style.flags & UNDERLINE != 0 && style.flags & BOLD != 0);
  let (cx, _) = find(&screen, "Chat");
  assert_eq!(grid.get(cx, 0).unwrap().style.flags & UNDERLINE, 0);
  // Without colours the selected row is reversed, all the way across.
  let (_, y) = find(&screen, "login ");
  let row = grid.row(y);
  assert!(
    row
      .iter()
      .all(|c| c.style.flags & super::grid::REVERSE != 0)
  );
}

/// A task cut to its column in the Agents tab keeps two spaces before
/// the files and the time, and one file is "1 file".
#[test]
fn the_agents_tab_keeps_a_cut_task_off_the_files_and_time() {
  let (mut ui, term) = setup(60, 16, Prefs::default());
  with_data(&mut ui);
  ui.panels.data.helpers = serde_json::from_value(json!([
    {"workspace": "proj-docs", "short_name": "docs", "state": "done",
     "task": "Add a Usage section with one example to README.md",
     "elapsed_secs": 10, "files_changed": 1}
  ]))
  .unwrap();
  press(&mut ui, &term, Code::Char('2'), ALT);
  let screen = frame(&mut ui, &term);
  let row = screen.lines().find(|l| l.contains("docs ")).unwrap();
  assert!(row.contains("…  1 file  10s"), "{row:?}\n{screen}");
}

#[test]
fn a_tabs_keys_go_under_its_list_when_the_hint_bar_has_no_room() {
  // Wide enough: the keys are in the hint bar only.
  let (mut ui, term) = setup(100, 24, Prefs::default());
  with_data(&mut ui);
  press(&mut ui, &term, Code::Char('2'), ALT);
  let screen = frame(&mut ui, &term);
  assert_eq!(screen.matches("c cancel").count(), 1, "{screen}");
  assert_eq!(find(&screen, "c cancel").1, 23);
  // Narrow: those the hint bar has no room for are under the list, each
  // key once.
  let (mut ui, term) = setup(60, 16, Prefs::default());
  with_data(&mut ui);
  press(&mut ui, &term, Code::Char('2'), ALT);
  let screen = frame(&mut ui, &term);
  snapshot("agents-60x16", &screen);
  for k in ["w watch", "m message", "c cancel", "M merge", "r rename"] {
    assert_eq!(screen.matches(k).count(), 1, "{k}: {screen}");
  }
  // Without the hint bar too.
  let (mut ui, term) = setup(
    100,
    24,
    Prefs {
      hints: false,
      ..Prefs::default()
    },
  );
  with_data(&mut ui);
  press(&mut ui, &term, Code::Char('2'), ALT);
  let screen = frame(&mut ui, &term);
  assert!(screen.contains("r rename"), "{screen}");
}

#[test]
fn snapshot_memory_facts_with_the_side_pane_focused_90x24() {
  let (mut ui, term) = setup(
    90,
    24,
    Prefs {
      side: true,
      ..Prefs::default()
    },
  );
  with_data(&mut ui);
  press(&mut ui, &term, Code::Char('3'), ALT);
  ui.panels.data.layers = Some(Ok(layers()));
  press(&mut ui, &term, Code::Char('j'), 0);
  press(&mut ui, &term, Code::Enter, 0);
  give_facts(
    &mut ui,
    "project:proj",
    vec![fact("short-answers", false), fact("call-mum", true)],
  );
  snapshot("memory-facts-90x24", &frame(&mut ui, &term));
  press(&mut ui, &term, Code::Char('w'), ALT);
  press(&mut ui, &term, Code::Down, 0);
  snapshot("side-focus-90x24", &frame(&mut ui, &term));
}
