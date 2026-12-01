//! The memory view with thousands of notes, against a fake engine that
//! answers `memory/*` as `chook serve` does: a frame must stay cheap
//! however many notes there are.

use std::path::Path;
use std::time::{Duration, Instant};

use chook_gui::app::App;
use chook_gui::model::Incoming;
use chook_gui::view::memory::MEM_LIST_ID;
use gloomy_core::virtual_list::find_list_mut;
use gloomy_core::{Vec2, Widget};
use serde_json::{Value, json};

fn line(v: Value) -> Incoming {
  Incoming::Line(v.to_string())
}

fn session(size: Vec2) -> App {
  let mut app = App::session(size, Path::new("/home/me/calc"));
  app.outbox();
  app.pump([line(json!({"jsonrpc": "2.0", "id": 1, "result": {
    "protocol_version": 1, "server_version": "0.1.0",
    "capabilities": {"approvals": true, "helpers": false,
                     "reasoning": true, "helper_approvals": false,
                     "documents": true},
    "models": [{"id": "local-model", "levels": [], "current": true}],
    "status": {"model": "local-model", "effort": "high", "provider": "work",
               "mode": "ask", "tools": true, "busy": false, "helpers": [],
               "budget": {"spend": 0.0, "max": 50.0}, "session_cost": 0.0},
    "sandbox": {"root": "/home/me/calc", "locked": true,
                "lock": "Landlock fully enforced (ABI 7)",
                "network": "network: TCP only to the provider",
                "helpers": false}
  }}))]);
  app.pump([line(json!({"jsonrpc": "2.0", "method": "event", "params":
    {"type": "session_started", "resumed": false, "messages": 0}}))]);
  app.outbox();
  app
}

/// `n` synthetic notes over four layers.
fn facts(n: usize) -> Vec<Value> {
  let layers = [
    ("a", "agent", "agent main"),
    ("w", "workspace", "workspace calc-fix"),
    ("p", "project", "project calc"),
    ("g", "global", "global"),
  ];
  let kinds = ["user", "feedback", "project", "reference", "note"];
  (0..n)
    .map(|i| {
      let (id, region, label) = layers[i % 4];
      json!({"name": format!("note-{i:05}"), "kind": kinds[i % 5],
             "region": region, "region_label": label, "layer": id,
             "description": format!("Synthetic note number {i} about \
                                     the build and its tests"),
             "importance": (i % 4) as u8, "source": "main",
             "created": "2026-10-02T09:00:00Z",
             "updated": "2026-11-20T09:00:00Z", "use_count": i % 7,
             "superseded": false})
    })
    .collect()
}

/// Answers the app's `memory/*` requests from `all`, paging when asked
/// to (`offset`, `limit`), as the engine does.
fn serve(app: &mut App, all: &[Value]) {
  for _ in 0..4 {
    let out = app.outbox();
    if out.is_empty() {
      return;
    }
    for r in out {
      let id = serde_json::to_value(&r.id).unwrap();
      let regions = json!([
        {"kind": "agent", "label": "agent main", "facts": 0,
         "writable": true, "id": "a"},
        {"kind": "workspace", "label": "workspace calc-fix", "facts": 0,
         "writable": true, "id": "w"},
        {"kind": "project", "label": "project calc", "facts": 0,
         "writable": true, "id": "p"},
        {"kind": "global", "label": "global", "facts": 0,
         "writable": true, "id": "g"}]);
      let result = match r.method.as_str() {
        "memory/list" => {
          let offset = r.params["offset"].as_u64().unwrap_or(0) as usize;
          let limit = r.params["limit"].as_u64().map(|l| l as usize);
          let page: Vec<Value> = match limit {
            Some(l) => all.iter().skip(offset).take(l).cloned().collect(),
            None => all.to_vec(),
          };
          json!({"facts": page, "regions": regions, "enabled": true,
                 "total": all.len(), "offset": offset})
        }
        "memory/layers" => json!({"layers": [],
                                  "meaning": {"mode": "off"}}),
        _ => json!({}),
      };
      app.pump([line(json!({"jsonrpc": "2.0", "id": id,
                            "result": result}))]);
    }
  }
}

/// Opens the memory view on `n` notes and returns the slowest of a few
/// frames.
fn slowest_frame(n: usize) -> Duration {
  let size = Vec2::new(1100.0, 700.0);
  let mut app = session(size);
  let all = facts(n);
  app.model.open_memory();
  serve(&mut app, &all);
  assert!(app.model.memory().is_some(), "the memory view is open");
  app.frame(size, 0.0);
  serve(&mut app, &all);
  let mut worst = Duration::ZERO;
  for k in 0..6 {
    // Scrolled further down each frame: new rows come into view.
    app.scroll(Vec2::new(500.0, 400.0), 300.0 * k as f32);
    let t = Instant::now();
    app.frame(size, 1.0 / 60.0);
    worst = worst.max(t.elapsed());
    serve(&mut app, &all);
  }
  // Every note has its place in the list, and the rows on show are
  // there (not just empty space).
  let rows = |app: &mut App| match find_list_mut(&mut app.ui, MEM_LIST_ID) {
    Some(Widget::VirtualList { items, state, .. }) => {
      (items.len(), state.visible_range())
    }
    _ => (0, 0..0),
  };
  let (items, shown) = rows(&mut app);
  if n >= 1000 {
    assert_eq!(items, n, "a place for every note");
    assert!(shown.start > 0 && shown.len() > 10, "{shown:?}");
    let row = format!("memrow:{}", shown.start + 1);
    assert!(
      gloomy_core::text_area::absolute_bounds(&app.ui, &app.interaction, &row)
        .is_some(),
      "{row} is drawn"
    );
  }
  worst
}

#[test]
fn a_frame_of_the_memory_view_stays_cheap_with_thousands_of_notes() {
  let small = slowest_frame(20);
  let large = slowest_frame(10_000);
  eprintln!("memory view frame: 20 notes {small:?}, 10,000 notes {large:?}");
  // Debug builds on busy CI runners: compare with the 20-note frame of
  // the same run instead of a fixed time. Drawing every note took
  // 41.8 s here; a view that draws only what is on screen stays within a
  // few 20-note frames.
  assert!(
    large < small * 4 + Duration::from_millis(40),
    "a frame with 10,000 notes took {large:?} (20 notes: {small:?})"
  );
}

/// How a frame grows with the notes (`--ignored --nocapture`).
#[test]
#[ignore]
fn frame_times_by_number_of_notes() {
  for n in [20, 50, 200, 1000, 3000, 10_000] {
    eprintln!("{n:>6} notes: slowest frame {:?}", slowest_frame(n));
  }
}
