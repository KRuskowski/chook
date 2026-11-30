//! The full screen as text: snapshots of whole frames at several sizes,
//! and what clicks and keys on its parts do.
//!
//! The snapshots are in `snapshots/`; `CHOOK_BLESS=1 cargo test -p chook
//! fullscreen` writes them anew (look at them before committing).

use std::time::Instant;

use chook_protocol as p;
use serde_json::json;

use super::keys::{BUTTON_LEFT, Code, Key, Mouse, MouseKind, Token};
use super::panels::{Effect, MemView, Tab, Want};
use super::ui::{Mode, Prefs, Ui, layout};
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
  let l = layout(100, 30, p);
  assert!(l.framed && l.top.is_some() && l.hints.is_some());
  assert_eq!((l.inner.w, l.inner.h), (98, 26));
  let l = layout(100, 30, Prefs { side: true, ..p });
  assert_eq!(l.side.unwrap().w, 26);
  assert_eq!(l.main.w, 74);
  // Too narrow for the side pane, too short for frames and hints.
  let l = layout(70, 13, Prefs { side: true, ..p });
  assert!(l.side.is_none() && !l.framed && l.hints.is_none());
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
  // A click selects the row of `api`, the button merges it in the chat.
  let (x, y) = find(&screen, " api ");
  click(&mut ui, &term, x + 2, y);
  let screen = frame(&mut ui, &term);
  let (bx, by) = find(&screen, "m merge");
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
  // A message is typed into the button row, then sent.
  key(&mut ui, &term, Code::Char('s'), 0, b"s");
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
  let screen = frame(&mut ui, &term);
  assert!(screen.contains("↑ 3 of"), "{screen}");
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
  let effects = key(&mut ui, &term, Code::Char('f'), 0, b"f");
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
