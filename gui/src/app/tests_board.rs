//! The team board's view: it stays inside its own box (nothing of it
//! draws over the task list, the composer or the status line), its list
//! works with the keyboard, filters and search narrow it, and entries
//! posted while it is open come in without losing the one on show.

use super::*;
use gloomy_core::widget::WidgetBounds;
use serde_json::{Value, json};

fn line(v: Value) -> Incoming {
  Incoming::Line(v.to_string())
}

fn event(v: Value) -> Incoming {
  line(json!({"jsonrpc": "2.0", "method": "event", "params": v}))
}

/// A tall window, where the old side panel spilled its entries over
/// the task list, the composer and the status line.
fn tall() -> Vec2 {
  Vec2::new(1221.0, 1069.0)
}

/// A session with helpers, at `size`.
fn team_app(size: Vec2) -> App {
  let mut app = App::session(size, Path::new("/p"));
  app.outbox();
  app.pump([
    line(json!({"jsonrpc": "2.0", "id": 1, "result": {
      "protocol_version": 1, "server_version": "0.1.0",
      "capabilities": {"approvals": true, "helpers": true,
                       "reasoning": false, "helper_approvals": true},
      "models": [{"id": "a", "levels": [], "current": true}],
      "status": {"model": "a", "provider": "p", "mode": "ask",
                 "tools": true, "busy": false, "helpers": []},
      "sandbox": {"root": "/p", "locked": true, "lock": "Landlock",
                  "helpers": true}}})),
    event(json!({"type": "session_started", "resumed": false,
                 "messages": 0})),
    line(json!({"jsonrpc": "2.0", "id": 3, "result": {
      "workspaces": [], "repos": []}})),
    event(json!({"type": "helper_update", "name": "api",
      "workspace": "p-api", "state": "running", "model": "a"})),
    event(json!({"type": "helper_update", "name": "web",
      "workspace": "p-web", "state": "running", "model": "a"})),
    event(json!({"type": "tasks_updated", "tasks": [
      {"id": "1", "title": "Checkpoint: commit so helpers can start",
       "state": "blocked", "note": "no signing key"},
      {"id": "2", "title": "Rust: safe crate parity and tests",
       "state": "in_progress"},
      {"id": "3", "title": "C# parity and tests", "state": "open"},
      {"id": "4", "title": "CLI subcommands", "state": "open"},
      {"id": "5", "title": "Docs", "state": "open"},
      {"id": "6", "title": "Desktop backend", "state": "open"},
      {"id": "7", "title": "Release flow", "state": "open"}
    ]})),
  ]);
  app.outbox();
  app.frame(size, 0.0);
  app
}

const LONG: &str = "Ownership rules for parallel helpers: each helper \
  edits ONLY its own area. Nobody edits bindings/c/, src/, include/, \
  cmake/, tests/** (owned by main), or CHANGELOG.md (main writes one entry \
  at the end). Do not reformat files you do not change. Code style: \
  Google, 2-space indent, 80 columns for code, comments on their own line \
  above the code. No CI files. Never commit (the sandbox cannot sign); \
  leave changes in the working tree for agent_diff. Report what you ran \
  and what you could NOT verify (no hardware attached; never claim \
  hardware verification).";

/// Entry `id`: kinds, authors and files in turn.
fn entry(id: u64, text: &str) -> Value {
  let kinds = ["decision", "interface", "claim", "question", "note"];
  let authors = ["orchestrator", "api", "web"];
  let author = authors[id as usize % 3];
  let mut e = json!({"id": id, "author": author,
    "kind": kinds[id as usize % 5], "text": text,
    "paths": [format!("src/file{id}.rs")], "at": 1_700_000_000 + id as i64});
  if author != "orchestrator" {
    e["workspace"] = json!(format!("p-{author}"));
  }
  e
}

fn post(app: &mut App, e: Value) {
  app.pump([event(json!({"type": "board_posted", "entry": e}))]);
}

/// `n` long entries on the board.
fn with_entries(app: &mut App, n: u64) {
  for id in 1..=n {
    post(app, entry(id, &format!("{LONG} (entry {id})")));
  }
}

fn settled(app: &mut App, size: Vec2) {
  app.frame(size, 0.0);
  app.settle();
  app.frame(size, 0.0);
}

fn rect(app: &App, id: &str) -> Option<WidgetBounds> {
  gloomy_core::text_area::absolute_bounds(&app.ui, &app.interaction, id)
}

fn inside(inner: &WidgetBounds, outer: &WidgetBounds) -> bool {
  let e = 1.0;
  inner.x >= outer.x - e
    && inner.y >= outer.y - e
    && inner.x + inner.width <= outer.x + outer.width + e
    && inner.y + inner.height <= outer.y + outer.height + e
}

fn overlap(a: &WidgetBounds, b: &WidgetBounds) -> bool {
  a.x < b.x + b.width
    && b.x < a.x + a.width
    && a.y < b.y + b.height
    && b.y < a.y + a.height
}

/// Whether a widget clips what it holds.
fn clips(w: &Widget) -> bool {
  matches!(
    w,
    Widget::Container {
      scrollable: true,
      ..
    } | Widget::VirtualList { .. }
  )
}

/// Walks `w` at `origin` (its parent's corner) as the renderer places
/// it, calling `f` with each widget, its window rectangle and whether
/// an ancestor below the start clips it.
fn walk_placed(
  w: &Widget,
  origin: Vec2,
  clipped: bool,
  ia: &InteractionState,
  f: &mut dyn FnMut(&Widget, WidgetBounds, bool),
) {
  let b = w.bounds();
  let placed = WidgetBounds {
    x: origin.x + b.x,
    y: origin.y + b.y,
    width: b.width,
    height: b.height,
  };
  f(w, placed, clipped);
  let inner = clipped || clips(w);
  match w {
    Widget::Container {
      children, bounds, ..
    } => {
      let mut o = origin + Vec2::new(bounds.x, bounds.y);
      if clips(w) {
        o -= gloomy_core::scrollbar::container_offset(w, Some(ia));
      }
      for c in children {
        walk_placed(c, o, inner, ia, f);
      }
    }
    Widget::VirtualList {
      items,
      bounds,
      state,
      ..
    } => {
      let o = origin + Vec2::new(bounds.x, bounds.y);
      for i in state.visible_range() {
        if let Some(c) = items.get(i) {
          walk_placed(c, o, true, ia, f);
        }
      }
    }
    _ => {}
  }
}

/// The widget with `id` and the corner of its parent.
fn find_placed<'a>(
  w: &'a Widget,
  origin: Vec2,
  id: &str,
  ia: &InteractionState,
) -> Option<(&'a Widget, Vec2)> {
  if w.id() == Some(id) {
    return Some((w, origin));
  }
  match w {
    Widget::Container {
      children, bounds, ..
    } => {
      let mut o = origin + Vec2::new(bounds.x, bounds.y);
      if clips(w) {
        o -= gloomy_core::scrollbar::container_offset(w, Some(ia));
      }
      children.iter().find_map(|c| find_placed(c, o, id, ia))
    }
    Widget::VirtualList {
      items,
      bounds,
      state,
      ..
    } => {
      let o = origin + Vec2::new(bounds.x, bounds.y);
      state
        .visible_range()
        .filter_map(|i| items.get(i))
        .find_map(|c| find_placed(c, o, id, ia))
    }
    _ => None,
  }
}

/// The board on show: the view in the conversation's place, or the old
/// side panel.
const BOARD_IDS: [&str; 2] = [crate::view::board::PAGE_ID, view::PANEL_ID];

/// Asserts that nothing of the board draws outside its box: every
/// piece of it lies inside it, or inside a part of it that clips (and
/// that part inside the box); and that the box leaves the header, the
/// task list, the composer and the status line alone.
fn assert_board_contained(app: &App) {
  let id = BOARD_IDS
    .iter()
    .find(|id| rect(app, id).is_some())
    .expect("the board is on show");
  assert_contained(app, id);
}

/// Asserts that nothing of widget `id` draws outside its box (see
/// [`assert_board_contained`]).
fn assert_contained(app: &App, id: &str) {
  let (root, origin) =
    find_placed(&app.ui, Vec2::ZERO, id, &app.interaction).expect("on show");
  let b = root.bounds();
  let boxed = WidgetBounds {
    x: origin.x + b.x,
    y: origin.y + b.y,
    width: b.width,
    height: b.height,
  };
  assert!(
    inside(
      &boxed,
      &WidgetBounds {
        x: 0.0,
        y: 0.0,
        width: app.size.x,
        height: app.size.y
      }
    ),
    "{id} {boxed:?} lies inside the window"
  );
  let mut outside = Vec::new();
  walk_placed(root, origin, false, &app.interaction, &mut |w, r, clip| {
    if clip || r.width <= 0.0 || r.height <= 0.0 {
      return;
    }
    if !inside(&r, &boxed) {
      let what = match w {
        Widget::Label { text, .. } => text.chars().take(30).collect(),
        Widget::Markdown { source, .. } => source.chars().take(30).collect(),
        _ => w.id().unwrap_or("?").to_string(),
      };
      outside.push(format!("{what} at {r:?}"));
    }
  });
  assert!(
    outside.is_empty(),
    "drawn outside {id} {boxed:?}: {outside:#?}"
  );
  for other in [view::TASKS_ID, view::COMPOSER_ID, view::STATUS_ID] {
    if let Some(r) = rect(app, other) {
      assert!(!overlap(&r, &boxed), "{id} {boxed:?} covers {other} {r:?}");
    }
  }
}

#[test]
fn the_board_stays_inside_its_box_with_many_long_entries() {
  let size = tall();
  let mut app = team_app(size);
  with_entries(&mut app, 24);
  assert!(app.click("board:open"));
  settled(&mut app, size);
  assert_board_contained(&app);
  // Narrower and shorter windows too, with an entry on show.
  for s in [Vec2::new(1100.0, 700.0), Vec2::new(900.0, 600.0)] {
    app.frame(s, 0.0);
    settled(&mut app, s);
    assert_board_contained(&app);
  }
}

/// Opens the Instructions panel on a long file, answering its
/// requests as chook does.
fn open_instructions(app: &mut App) {
  app.click("instructions");
  let text = "# How I like to work\n\n".to_string()
    + &"- Answer briefly and run the tests before saying it works.\n"
      .repeat(60);
  for _ in 0..4 {
    for r in app.outbox() {
      let id = serde_json::to_value(&r.id).unwrap();
      let file = json!({"id": "global", "scope": "global", "author": "user",
        "path": "~/.config/chook/CHOOK.md", "exists": true,
        "size": text.len(), "loaded": true, "editable": true,
        "not_editable": null});
      let result = match r.method.as_str() {
        "instructions/list" => {
          json!({"files": [file], "enabled": true, "limit": 32768})
        }
        "instructions/read" => {
          json!({"file": file, "text": text, "revision": "r1"})
        }
        _ => json!({}),
      };
      app.pump([line(json!({"jsonrpc": "2.0", "id": id,
                            "result": result}))]);
    }
  }
}

#[test]
fn a_side_panel_never_covers_the_task_list() {
  for size in [tall(), Vec2::new(1100.0, 760.0), Vec2::new(1000.0, 640.0)] {
    let mut app = team_app(size);
    open_instructions(&mut app);
    // The preview: Markdown as long as the file.
    app.click("instr-preview");
    settled(&mut app, size);
    assert!(rect(&app, view::PANEL_ID).is_some(), "the panel is open");
    assert!(rect(&app, view::TASKS_ID).is_some(), "the task list shows");
    assert_contained(&app, view::PANEL_ID);
  }
}

fn key(k: Key) -> InputEvent {
  InputEvent::key(k, Modifiers::NONE)
}

fn press(app: &mut App, k: Key) {
  let mut clip = gloomy_core::clipboard::MemoryClipboard::default();
  app.input(&key(k), &mut clip);
  app.frame(app.size, 0.0);
}

fn typed(app: &mut App, text: &str) {
  let mut clip = gloomy_core::clipboard::MemoryClipboard::default();
  for ch in text.chars() {
    app.input(&InputEvent::Text(ch.to_string()), &mut clip);
  }
  app.frame(app.size, 0.0);
}

/// Frames until the wheel's easing has arrived.
fn eased(app: &mut App) {
  let s = app.size;
  for _ in 0..90 {
    app.frame(s, 1.0 / 60.0);
  }
  settled(app, s);
}

fn shown(app: &App) -> Option<u64> {
  app.model.board.shown
}

/// The ids of the rows the list holds, in order.
fn listed(app: &App) -> Vec<u64> {
  app.model.board.rows().iter().map(|e| e.id).collect()
}

fn small_app(n: u64) -> App {
  let size = Vec2::new(1100.0, 700.0);
  let mut app = team_app(size);
  for id in 1..=n {
    post(
      &mut app,
      entry(id, &format!("Entry {id}: something to share")),
    );
  }
  app.frame(size, 0.0);
  app
}

#[test]
fn the_board_opens_from_the_sidebar_heading_the_header_and_the_menu() {
  for how in ["board:open", "board", "menu", "keys", "slash", "row"] {
    let mut app = small_app(5);
    match how {
      "menu" => {
        app.click("app-menu");
        app.frame(app.size, 0.0);
        assert!(
          app.menu.as_ref().is_some_and(|m| m.contains("board")),
          "the menu has the board"
        );
        app.click("board");
      }
      "keys" => {
        let mut clip = gloomy_core::clipboard::MemoryClipboard::default();
        let mods = Modifiers {
          ctrl: true,
          shift: true,
          ..Modifiers::NONE
        };
        app.input(&InputEvent::key(Key::char('b'), mods), &mut clip);
      }
      "slash" => {
        app.composer = "/board".into();
        app.click("send");
      }
      "row" => {
        app.click("board-show:3");
      }
      action => {
        assert!(app.click(action), "{action}");
      }
    }
    app.frame(app.size, 0.0);
    assert!(app.model.board_open(), "opened by {how}");
    assert!(
      app.chat_hidden(),
      "the board takes the conversation's place"
    );
    assert!(
      rect(&app, crate::view::board::PAGE_ID).is_some(),
      "{how}: the view is on show"
    );
    let want = if how == "row" { 3 } else { 5 };
    assert_eq!(shown(&app), Some(want), "{how}: the entry on show");
    // No composer, no task list under the view.
    assert!(rect(&app, view::COMPOSER_ID).is_none());
    assert!(rect(&app, view::TASKS_ID).is_none());
    // The project's name leads back.
    app.click(view::GO_CHAT);
    app.frame(app.size, 0.0);
    assert!(!app.model.board_open(), "{how}: back to the chat");
    assert!(rect(&app, view::COMPOSER_ID).is_some());
  }
  // The header's own button back, too.
  let mut app = small_app(2);
  app.click("board");
  app.frame(app.size, 0.0);
  assert!(rect(&app, &view::hdr(view::BACK_CHAT)).is_some());
  app.click(view::BACK_CHAT);
  assert!(!app.model.board_open());
}

#[test]
fn the_board_list_works_with_the_keyboard() {
  let mut app = small_app(40);
  app.click("board");
  app.frame(app.size, 0.0);
  assert_eq!(listed(&app)[..3], [40, 39, 38], "newest first");
  assert_eq!(shown(&app), Some(40));
  press(&mut app, Key::Down);
  press(&mut app, Key::Down);
  assert_eq!(shown(&app), Some(38));
  press(&mut app, Key::Up);
  assert_eq!(shown(&app), Some(39));
  press(&mut app, Key::End);
  assert_eq!(shown(&app), Some(1));
  // The last row is scrolled into view, and drawn.
  let s = app.size;
  settled(&mut app, s);
  assert!(
    rect(&app, "boardrow:1").is_some(),
    "the last row is on show"
  );
  press(&mut app, Key::Home);
  assert_eq!(shown(&app), Some(40));
  press(&mut app, Key::PageDown);
  let after_page = shown(&app).unwrap();
  assert!(after_page < 30, "a page down moves a page: {after_page}");
  // `/` goes to the search, ↓ back to the list.
  press(&mut app, Key::Character("/".into()));
  assert!(app.focus_is(crate::view::board::BOARD_SEARCH_ID));
  typed(&mut app, "#7");
  assert_eq!(listed(&app), [7]);
  press(&mut app, Key::Down);
  assert_eq!(shown(&app), Some(7));
  // Esc steps back: the entry, the search, then the view.
  press(&mut app, Key::Escape);
  assert_eq!(shown(&app), None);
  press(&mut app, Key::Escape);
  assert!(app.model.board.query.is_empty());
  assert_eq!(listed(&app).len(), 40);
  press(&mut app, Key::Escape);
  assert!(!app.model.board_open());
}

#[test]
fn filters_narrow_the_board_and_a_chip_clears_them() {
  let mut app = small_app(15);
  app.click("board");
  app.frame(app.size, 0.0);
  // Kind: entries 5, 10, 15 are decisions.
  app.click("boardfilter:kind:decision");
  app.frame(app.size, 0.0);
  assert_eq!(listed(&app), [15, 10, 5]);
  // Author too: of those, api wrote 10.
  app.click("boardfilter:author:api");
  app.frame(app.size, 0.0);
  assert_eq!(listed(&app), [10]);
  // The chip of the kind takes that filter away.
  assert!(find_action(&app.ui, "boardfilter:kind:decision"));
  app.click("boardfilter:kind:decision");
  app.frame(app.size, 0.0);
  assert_eq!(listed(&app), [13, 10, 7, 4, 1]);
  // All helpers: api's and web's, not the orchestrator's.
  app.click("boardfilter:helpers");
  app.frame(app.size, 0.0);
  assert_eq!(listed(&app).len(), 10);
  assert!(listed(&app).iter().all(|id| id % 3 != 0));
  app.click("boardfilter:clear");
  app.frame(app.size, 0.0);
  assert_eq!(listed(&app).len(), 15);
  // Nothing matches: the view says so and offers to clear.
  app.click("boardfilter:kept");
  app.frame(app.size, 0.0);
  assert!(listed(&app).is_empty());
  assert!(find_action(&app.ui, "boardfilter:clear"));
}

fn find_action(w: &Widget, action: &str) -> bool {
  let mut found = false;
  walk_placed(
    w,
    Vec2::ZERO,
    false,
    &InteractionState::default(),
    &mut |w, _, _| {
      if let Widget::Button { action: a, .. } = w
        && a == action
      {
        found = true;
      }
    },
  );
  found
}

#[test]
fn entries_posted_while_the_board_is_open_come_in_unread() {
  let mut app = small_app(30);
  // Posted while the window runs: unread, until shown.
  assert_eq!(app.model.board.unread.len(), 30);
  app.click("board");
  app.frame(app.size, 0.0);
  // The newest is on show, so read.
  assert_eq!(app.model.board.unread.len(), 29);
  app.click("boardrow:20");
  let s = app.size;
  settled(&mut app, s);
  assert!(!app.model.board.is_unread(20));
  // Scrolled down a little: a new entry on top keeps the rows in place.
  app.scroll(Vec2::new(400.0, 400.0), 200.0);
  eased(&mut app);
  let before = rect(&app, "boardrow:20").expect("row 20 on show");
  assert!(app.board_list_state().scroll_y > 100.0, "scrolled");
  post(&mut app, entry(31, "A new claim"));
  post(&mut app, entry(32, "Another one"));
  eased(&mut app);
  assert_eq!(listed(&app)[..2], [32, 31], "on top");
  assert_eq!(shown(&app), Some(20), "the entry on show stays");
  let after = rect(&app, "boardrow:20").expect("row 20 still on show");
  assert!(
    (after.y - before.y).abs() < 1.0,
    "row 20 stays put: {before:?} → {after:?}"
  );
  assert!(app.model.board.is_unread(31) && app.model.board.is_unread(32));
  // The unread filter and "mark all read".
  app.click("boardfilter:unread");
  app.frame(app.size, 0.0);
  assert!(listed(&app).contains(&32));
  app.click("board-read-all");
  app.frame(app.size, 0.0);
  assert!(app.model.board.unread.is_empty());
  assert_eq!(listed(&app).len(), 32, "the unread filter goes with them");
}

#[test]
fn an_entry_is_kept_and_its_author_asked() {
  let mut app = small_app(6);
  app.click("board-show:5");
  app.frame(app.size, 0.0);
  app.outbox();
  // A decision: kept as a project note.
  assert!(find_action(&app.ui, "board-keep:5"));
  app.click("board-keep:5");
  let out = app.outbox();
  assert_eq!(out[0].method, "board/promote");
  assert_eq!(out[0].params, json!({"ids": [5]}));
  // Entry 4 is api's, a helper at work: the question goes to it.
  app.click("board-show:4");
  app.frame(app.size, 0.0);
  assert!(find_action(&app.ui, "board-ask:4"));
  app.click("board-ask:4");
  app.frame(app.size, 0.0);
  assert!(app.focus_is(crate::view::board::BOARD_ASK_ID));
  typed(&mut app, "Which unit?");
  press(&mut app, Key::Enter);
  let out = app.outbox();
  assert_eq!(out[0].method, "helpers/send");
  assert_eq!(out[0].params["name"], "api");
  assert_eq!(
    out[0].params["text"],
    "About board entry #4 (note): Which unit?"
  );
  // The orchestrator's entry: the question goes to the conversation.
  app.click("board-show:6");
  app.click("board-ask:6");
  app.frame(app.size, 0.0);
  assert!(!app.model.board_open());
  assert_eq!(app.composer, "About board entry #6 (interface): ");
  assert!(app.focus_is(view::COMPOSER_ID));
}

#[test]
fn the_sidebar_shows_the_latest_three_with_their_unread_marks() {
  let app = small_app(5);
  for id in [5, 4, 3] {
    assert!(find_action(&app.ui, &format!("board-show:{id}")), "{id}");
  }
  assert!(!find_action(&app.ui, "board-show:2"));
  assert!(find_action(&app.ui, "board:open"), "the heading opens it");
}
