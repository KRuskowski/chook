//! The team board's view with hundreds of entries: a frame must stay
//! cheap however long the board gets, because the list builds only the
//! rows on show.

use std::path::Path;
use std::time::{Duration, Instant};

use chook_gui::app::App;
use chook_gui::model::Incoming;
use chook_gui::view::board::BOARD_LIST_ID;
use gloomy_core::virtual_list::find_list_mut;
use gloomy_core::{Vec2, Widget};
use serde_json::{Value, json};

fn line(v: Value) -> Incoming {
  Incoming::Line(v.to_string())
}

fn event(v: Value) -> Incoming {
  line(json!({"jsonrpc": "2.0", "method": "event", "params": v}))
}

fn session(size: Vec2) -> App {
  let mut app = App::session(size, Path::new("/home/me/calc"));
  app.outbox();
  app.pump([line(json!({"jsonrpc": "2.0", "id": 1, "result": {
    "protocol_version": 1, "server_version": "0.1.0",
    "capabilities": {"approvals": true, "helpers": true,
                     "reasoning": true, "helper_approvals": true},
    "models": [{"id": "local-model", "levels": [], "current": true}],
    "status": {"model": "local-model", "provider": "work", "mode": "ask",
               "tools": true, "busy": false, "helpers": []},
    "sandbox": {"root": "/home/me/calc", "locked": true,
                "lock": "Landlock fully enforced (ABI 7)", "helpers": true}
  }}))]);
  app.pump([event(json!({"type": "session_started", "resumed": false,
                         "messages": 0}))]);
  app.outbox();
  app
}

/// `n` entries of every kind, each a paragraph long.
fn post(app: &mut App, n: usize) {
  let kinds = ["decision", "interface", "claim", "question", "note"];
  let authors = ["orchestrator", "api", "web", "docs"];
  for i in 1..=n {
    let text = format!(
      "Entry {i}: prices are integer cents everywhere; `price()` returns \
       u32 cents and the web formats them with the currency of the shop. \
       Nobody changes src/lib.rs without a claim first. {}",
      "More words to make the entry long. ".repeat(6)
    );
    app.pump([event(json!({"type": "board_posted", "entry": {
      "id": i, "author": authors[i % 4], "kind": kinds[i % 5],
      "text": text, "paths": ["src/lib.rs"], "at": 1_700_000_000 + i}}))]);
  }
}

/// Rows of the list that are built (not empty space).
fn built(app: &mut App) -> (usize, usize) {
  match find_list_mut(&mut app.ui, BOARD_LIST_ID) {
    Some(Widget::VirtualList { items, .. }) => {
      let real = items
        .iter()
        .filter(|w| matches!(w, Widget::Container { children, .. } if !children.is_empty()))
        .count();
      (items.len(), real)
    }
    _ => (0, 0),
  }
}

/// Opens the board on `n` entries and returns the slowest of a few
/// frames, scrolling down.
fn slowest_frame(n: usize) -> Duration {
  let size = Vec2::new(1100.0, 700.0);
  let mut app = session(size);
  post(&mut app, n);
  assert!(app.click("board"));
  app.frame(size, 0.0);
  let mut worst = Duration::ZERO;
  for k in 0..6 {
    app.scroll(Vec2::new(500.0, 400.0), 300.0 * k as f32);
    let t = Instant::now();
    app.frame(size, 1.0 / 60.0);
    worst = worst.max(t.elapsed());
  }
  let (items, real) = built(&mut app);
  assert_eq!(items, n, "a place for every entry");
  if n >= 100 {
    // A window's worth of rows and a few beyond, not all of them.
    assert!(real < 60, "{real} rows built for {n} entries");
  }
  worst
}

#[test]
fn a_frame_of_the_board_stays_cheap_with_500_entries() {
  let small = slowest_frame(20);
  let large = slowest_frame(500);
  eprintln!("board frame: 20 entries {small:?}, 500 entries {large:?}");
  // As for the memory view: compared with the small board of the same
  // run, not with a fixed time.
  assert!(
    large < small * 4 + Duration::from_millis(40),
    "a frame with 500 entries took {large:?} (20 entries: {small:?})"
  );
}
