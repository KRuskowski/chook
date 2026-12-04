//! Snapshots of the main screens, rendered headlessly on a software
//! adapter (lavapipe/llvmpipe through `force_fallback_adapter`, or the
//! adapter `WGPU_ADAPTER_NAME` names) from scripted protocol lines. No
//! window is opened.
//!
//! The golden images are the screenshots in `docs/` (shown in the
//! README); a missing one is written on the first run, and
//! `CHOOK_GUI_BLESS=1` rewrites them all. When no
//! adapter exists the tests print a note and pass: the model tests cover
//! the logic. With `CHOOK_GUI_REQUIRE_ADAPTER=1` (as in CI) a missing
//! adapter fails them instead, so they cannot be skipped unnoticed.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use chook_gui::app::App;
use chook_gui::model::{Dialog, Incoming, Tab};
use gloomy_core::input::{Key, Modifiers};
use gloomy_core::{HeadlessConfig, HeadlessRenderer, Vec2};
use gloomy_driver::diff::{DiffConfig, compare_images};
use serde_json::{Value, json};

const W: u32 = 1100;
const H: u32 = 760;

/// Per-channel difference below which pixels count as equal.
const THRESHOLD: u8 = 24;
/// Share of pixels allowed to differ (glyph edges vary a little between
/// runs; a layout change moves far more).
const MAX_DIFF_RATIO: f64 = 0.004;

fn snapshots() -> PathBuf {
  Path::new(env!("CARGO_MANIFEST_DIR")).join("docs")
}

fn line(v: Value) -> Incoming {
  Incoming::Line(v.to_string())
}

fn event(v: Value) -> Incoming {
  line(json!({"jsonrpc": "2.0", "method": "event", "params": v}))
}

fn init(helpers: bool) -> Incoming {
  line(json!({"jsonrpc": "2.0", "id": 1, "result": {
    "protocol_version": 1, "server_version": "0.1.0",
    "capabilities": {"approvals": true, "helpers": helpers,
                     "reasoning": true, "helper_approvals": helpers,
                     "documents": true},
    "models": [
      {"id": "gemini-flash", "tier": "light", "levels": ["low", "high"],
       "price": {"input": 0.3, "output": 2.5}, "vision": true,
       "current": false},
      {"id": "gpt-oss-120b", "tier": "standard",
       "levels": ["low", "medium", "high"],
       "price": {"input": 0.15, "output": 0.6}, "vision": false,
       "current": false},
      {"id": "claude-opus", "tier": "frontier",
       "levels": ["low", "medium", "high", "xhigh", "max"],
       "start_level": "high", "price": {"input": 5.0, "output": 25.0},
       "vision": true, "current": true},
      {"id": "local-model", "levels": [], "current": false}
    ],
    "status": {"model": "claude-opus", "effort": "high", "provider": "work",
               "mode": "ask", "tools": true, "busy": false, "helpers": [],
               "budget": {"spend": 12.5, "max": 50.0}, "session_cost": 0.042,
               "last": {"prompt_tokens": 1630, "completion_tokens": 212,
                        "cache_read": 1200, "elapsed_ms": 2310}},
    "sandbox": {"root": "/home/me/projects/calc", "locked": true,
                "lock": "Landlock fully enforced (ABI 7)",
                "network": "network: TCP only to the provider",
                "helpers": helpers},
    "fact": "A hen turns her egg about fifty times a day. Code review is \
             similar."
  }}))
}

fn started() -> Incoming {
  event(
    json!({"type": "session_started", "resumed": false, "messages": 0,
    "notes": ["agent mode · root /home/me/projects/calc · ask · Landlock \
               fully enforced (ABI 7)"]}),
  )
}

/// A session in a project folder, initialized. Its requests so far:
/// `initialize` (1), `helpers/list` (2) and `workspaces/list` (3).
fn session(helpers: bool) -> App {
  session_at(Vec2::new(W as f32, H as f32), helpers)
}

/// [`session`] in a window of `size` logical pixels.
fn session_at(size: Vec2, helpers: bool) -> App {
  let mut app = App::session(size, Path::new("/home/me/calc"));
  app.outbox();
  app.pump([init(helpers), started()]);
  app.outbox();
  if helpers {
    // No helper workspaces in this project yet.
    app.pump([line(json!({"jsonrpc": "2.0", "id": 3, "result": {
      "workspaces": [], "repos": []}}))]);
  }
  app
}

const ANSWER: &str = concat!(
  "The bug is in `add`: it subtracts. Here is the fix:\n\n",
  "```rust\n",
  "/// Adds two numbers.\n",
  "pub fn add(a: i64, b: i64) -> i64 {\n",
  "    // Was `a - b`.\n",
  "    a + b\n",
  "}\n",
  "```\n\n",
  "I also checked the callers:\n\n",
  "- `main.rs` uses it **twice**\n",
  "- the tests in `calc_test.rs` expect `add(2, 3) == 5`\n\n",
  "Next I will run",
);

fn transcript_lines() -> Vec<Incoming> {
  let mut out = vec![
    event(json!({"type": "user_message",
                 "text": "Why does `add(2, 3)` give -1? Fix it."})),
    event(json!({"type": "request_started", "model": "claude-opus"})),
    event(json!({"type": "reasoning_delta",
                 "text": "The user says add returns -1 for 2 and 3, so \
                          it probably subtracts. Read calc.rs first."})),
    event(json!({"type": "request_finished", "interrupted": false})),
    event(json!({"type": "tools_started", "count": 2})),
    event(json!({"type": "tool_started", "id": "t1", "tool": "read",
                 "label": "reading src/calc.rs"})),
    event(
      json!({"type": "tool_finished", "id": "t1", "outcome": "done",
                 "title": "read src/calc.rs", "detail": "42 lines"}),
    ),
    event(json!({"type": "tool_started", "id": "t2", "tool": "search",
                 "label": "searching for add("})),
    event(
      json!({"type": "tool_finished", "id": "t2", "outcome": "done",
                 "title": "search `add(`", "detail": "3 matches in 2 files"}),
    ),
    event(json!({"type": "tools_finished"})),
    event(json!({"type": "request_started", "model": "claude-opus"})),
  ];
  // The answer streams in pieces.
  let chars: Vec<char> = ANSWER.chars().collect();
  for chunk in chars.chunks(17) {
    let text: String = chunk.iter().collect();
    out.push(event(json!({"type": "assistant_delta", "text": text})));
  }
  out
}

fn approval() -> Incoming {
  event(json!({"type": "approval_requested", "id": 1,
    "title": "edit_file src/calc.rs", "summary": "Edit src/calc.rs (+2 -2)",
    "diff": "--- a/src/calc.rs\n+++ b/src/calc.rs\n@@ -1,6 +1,6 @@\n \
             /// Adds two numbers.\n pub fn add(a: i64, b: i64) -> i64 {\n\
             -  a - b\n+  // Was `a - b`.\n+  a + b\n }\n \n\
             -pub fn sub(a: i64, b: i64) -> i64 { a + b }\n\
             +pub fn sub(a: i64, b: i64) -> i64 { a - b }\n",
    "verb": "apply?", "class": "edit", "target": "edit of src/calc.rs",
    "answers": ["yes", "session", "permanent", "no", "decline", "quit"],
    "session_rule": "allow edit:src/calc.rs",
    "permanent_rule": "allow = [\"edit:~/calc/src/calc.rs\"]",
    "permanent_file": "/home/me/.config/chook/config.toml"}))
}

/// The variable that turns a missing adapter into a failure.
const REQUIRE_ADAPTER: &str = "CHOOK_GUI_REQUIRE_ADAPTER";

/// Whether the value of `REQUIRE_ADAPTER` asks for an adapter: set to
/// anything but empty or "0".
fn adapter_required(value: Option<&OsStr>) -> bool {
  value.is_some_and(|v| !v.is_empty() && v != "0")
}

/// Reports a missing adapter: a skipped snapshot, or a panic when an
/// adapter is `required`.
fn no_adapter(name: &str, e: &anyhow::Error, required: bool) {
  if required {
    panic!("snapshot {name}: no adapter ({e}), and {REQUIRE_ADAPTER} is set");
  }
  eprintln!("no adapter, snapshot {name} skipped: {e}");
}

/// One renderer at a time: software adapters have crashed (SIGSEGV) when
/// several tests created their devices at once.
fn gpu() -> std::sync::MutexGuard<'static, ()> {
  static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
  LOCK.lock().unwrap_or_else(|e| e.into_inner())
}

/// Renders the app's trees, or returns None without an adapter.
fn render(name: &str, app: &mut App) -> Option<image::RgbaImage> {
  render_zoomed(name, app, 1.0)
}

/// Renders the app's trees zoomed by `zoom`, as the window does: the
/// app lays out in its logical size, the picture has `zoom` times as
/// many pixels each way.
fn render_zoomed(
  name: &str,
  app: &mut App,
  zoom: f32,
) -> Option<image::RgbaImage> {
  render_counted(name, app, zoom).map(|(image, _)| image)
}

/// [`render_zoomed`] on the app's animation clock, with the number of
/// spinners drawn, or None without an adapter.
fn render_counted(
  name: &str,
  app: &mut App,
  zoom: f32,
) -> Option<(image::RgbaImage, usize)> {
  let _gpu = gpu();
  // The embedded fonts only, whatever the machine has installed.
  gloomy_core::fonts::set_system_fallback(false);
  // The window's size is the app's (most are W × H) times the zoom.
  let (w, h) = (
    (app.size.x * zoom).round() as u32,
    (app.size.y * zoom).round() as u32,
  );
  let mut r = match HeadlessRenderer::new(HeadlessConfig {
    width: w,
    height: h,
    force_fallback_adapter: true,
    scale_factor: zoom,
  }) {
    Ok(r) => r,
    Err(e) => {
      let required =
        adapter_required(std::env::var_os(REQUIRE_ADAPTER).as_deref());
      no_adapter(name, &e, required);
      return None;
    }
  };
  // The same version and build whatever the release or commit.
  fixed_build(app);
  app.frame(app.size, 0.0);
  // Everything that slides or fades in has arrived.
  app.settle();
  // Spinners where the app's clock says, as in the window.
  app.sync_renderer(r.renderer_mut());
  let image = r
    .render_with_overlay(
      &mut app.ui,
      app.overlay.as_mut(),
      Some(&app.interaction),
      None,
    )
    .expect("render");
  Some((image, r.renderer_mut().spinners_drawn()))
}

/// The app's version and build in every snapshot: the version of the
/// scripted chook (0.1.0), so that nothing warns about a mismatch.
fn fixed_build(app: &mut App) {
  app.gui_build = chook_gui::about::GuiBuild {
    version: "0.1.0".into(),
    commit: Some("abc1234".into()),
    date: Some("2026-11-30".into()),
    target: "x86_64-unknown-linux-gnu".into(),
    gloomy: Some("0.3.3".into()),
  };
}

/// Compares with the golden `name`, writing it when missing.
fn check(name: &str, app: &mut App) {
  check_zoomed(name, app, 1.0);
}

/// [`check`] for the app zoomed by `zoom` (see [`render_zoomed`]).
fn check_zoomed(name: &str, app: &mut App, zoom: f32) {
  let Some(actual) = render_zoomed(name, app, zoom) else {
    return;
  };
  let dir = snapshots();
  let golden = dir.join(format!("{name}.png"));
  let bless = std::env::var_os("CHOOK_GUI_BLESS").is_some();
  if bless || !golden.exists() {
    std::fs::create_dir_all(&dir).unwrap();
    actual.save(&golden).unwrap();
    eprintln!("wrote {}", golden.display());
    return;
  }
  let want = image::open(&golden).unwrap().to_rgba8();
  let report = compare_images(
    &want,
    &actual,
    &DiffConfig {
      threshold: THRESHOLD,
      ..Default::default()
    },
    None,
  );
  let size_ok = want.dimensions() == actual.dimensions();
  if !size_ok || report.diff_ratio > MAX_DIFF_RATIO {
    let path = dir.join(format!("{name}_actual.png"));
    actual.save(&path).unwrap();
    panic!(
      "snapshot {name}: {:.3}% of pixels differ (size ok: {size_ok}); see {}",
      report.diff_ratio * 100.0,
      path.display()
    );
  }
}

#[test]
fn the_adapter_is_required_only_when_asked() {
  assert!(!adapter_required(None));
  assert!(!adapter_required(Some(OsStr::new(""))));
  assert!(!adapter_required(Some(OsStr::new("0"))));
  assert!(adapter_required(Some(OsStr::new("1"))));
  assert!(adapter_required(Some(OsStr::new("yes"))));
}

#[test]
fn a_missing_adapter_is_skipped_unless_required() {
  no_adapter("test", &anyhow::anyhow!("none here"), false);
}

#[test]
#[should_panic(expected = "CHOOK_GUI_REQUIRE_ADAPTER is set")]
fn a_missing_adapter_fails_when_required() {
  no_adapter("test", &anyhow::anyhow!("none here"), true);
}

#[test]
fn splash() {
  let mut app = session(true);
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  // The tooltip of the mode in the status line, as after a rest.
  let at = find(&app, "status:mode").expect("the mode");
  let rested = Instant::now() - app.tooltips.delay - Duration::from_millis(5);
  app.tooltips.hover(Some("status:mode"), at, rested);
  check("splash", &mut app);
}

/// A point that reports `action`, searched on a grid.
fn find(app: &App, action: &str) -> Option<Vec2> {
  (0..W as i32)
    .step_by(2)
    .flat_map(|x| (0..H as i32).step_by(2).map(move |y| (x, y)))
    .map(|(x, y)| Vec2::new(x as f32, y as f32))
    .find(|p| app.hit(*p).as_deref() == Some(action))
}

/// The start screen with the providers of the settings to start with:
/// one picked, one without a key (greyed).
#[test]
fn start_screen_with_providers() {
  let mut app = App::choose(
    Vec2::new(W as f32, H as f32),
    vec![
      PathBuf::from("/home/me/projects/calc"),
      PathBuf::from("/home/me/notes"),
    ],
  );
  let key = |available: bool| {
    json!({"needed": true, "available": available,
           "kind": if available { "stored-file" } else { "none" },
           "source": "stored (file)"})
  };
  let report = json!({
    "file": "/home/me/.config/chook/config.toml", "exists": true,
    "selected": "work",
    "providers": [
      {"name": "work", "url": "https://llm.example.com/v1",
       "protocol": "openai", "configured": true, "default": true,
       "model": "gemini", "key": key(true)},
      {"name": "team", "url": "https://llm.example.com/v1",
       "protocol": "openai", "configured": true, "model": "gemini",
       "key": key(true)},
      {"name": "anthropic", "url": "https://api.anthropic.com",
       "protocol": "anthropic", "builtin": true, "configured": true,
       "key": key(true)},
      {"name": "spare", "url": "https://spare.example.org/v1",
       "protocol": "openai", "configured": true, "key": key(false)}
    ],
    "settings": []
  });
  app.config_done(chook_gui::app::ConfigJob::Show, Ok(report.to_string()));
  assert!(app.click("start-provider:team"));
  check("start-providers", &mut app);
}

#[test]
fn start_screen() {
  let mut app = App::choose(
    Vec2::new(W as f32, H as f32),
    vec![
      PathBuf::from("/home/me/projects/calc"),
      PathBuf::from("/home/me/projects/website"),
      PathBuf::from("/home/me/notes"),
    ],
  );
  check("start", &mut app);
}

/// The start screen with saved projects and a new project being put
/// together from two folders, one of them read-only.
#[test]
fn start_screen_with_projects() {
  use chook_gui::projects::SavedProject;
  let folder =
    |name: &str, path: &str, writable: bool| chook_protocol::FolderInfo {
      name: name.into(),
      path: path.into(),
      writable,
    };
  let mut app = App::choose(
    Vec2::new(W as f32, H as f32),
    vec![
      PathBuf::from("/home/me/projects/calc"),
      PathBuf::from("/home/me/notes"),
    ],
  );
  app.projects = vec![
    SavedProject {
      name: "shop".into(),
      folders: vec![
        folder("api", "/home/me/dev/api", true),
        folder("web", "/srv/www/shop", true),
        folder("notes", "/home/me/notes", false),
      ],
    },
    SavedProject {
      name: "thesis".into(),
      folders: vec![
        folder("text", "/home/me/thesis", true),
        folder("data", "/mnt/lab/measurements", false),
      ],
    },
  ];
  app.new_project = vec![
    (PathBuf::from("/home/me/dev/calc-core"), false),
    (PathBuf::from("/home/me/specs"), true),
  ];
  app.project_name = "calc".into();
  app.path_input = "/home/me/dev/calc-ui".into();
  check("start-projects", &mut app);
}

/// A session of a saved project with its folders popover open.
#[test]
fn the_folders_of_a_project() {
  let mut app =
    App::session(Vec2::new(W as f32, H as f32), Path::new("/home/me/dev/api"));
  app.outbox();
  let mut init = match init(false) {
    Incoming::Line(l) => serde_json::from_str::<Value>(&l).unwrap(),
    other => panic!("{other:?}"),
  };
  let folders = json!([
    {"name": "api", "path": "/home/me/dev/api", "writable": true},
    {"name": "web", "path": "/srv/www/shop", "writable": true},
    {"name": "notes", "path": "/home/me/notes", "writable": false}
  ]);
  let sandbox = &mut init["result"]["sandbox"];
  sandbox["root"] = json!("/home/me/dev/api");
  sandbox["project"] = json!("shop");
  sandbox["folders"] = folders.clone();
  init["result"]["status"]["project"] = json!("shop");
  init["result"]["status"]["folders"] = folders;
  let started = event(json!({
    "type": "session_started", "resumed": false, "messages": 0,
    "notes": ["agent mode · project shop · folders: api (rw) · web (rw) · \
               notes (ro) · ask · Landlock fully enforced (ABI 7)"]}));
  app.pump([line(init), started]);
  app.outbox();
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  assert!(app.click("folders"));
  app.folder_input = "/home/me/dev/shared-ui".into();
  assert!(app.click("folder-ro"));
  check("folders", &mut app);
}

#[test]
fn streaming_transcript_with_code() {
  let mut app = transcript_app(Vec2::new(W as f32, H as f32));
  check("transcript", &mut app);
}

/// The transcript of a turn that read files and is writing its answer,
/// in a window of `size` logical pixels.
fn transcript_app(size: Vec2) -> App {
  let mut app = session_at(size, true);
  app.pump(transcript_lines());
  // The reasoning unfolded.
  let id = app
    .shown()
    .items()
    .iter()
    .find(|i| matches!(i.entry, chook_gui::transcript::Entry::Assistant { .. }))
    .map(|i| i.id)
    .unwrap();
  app.frame(size, 0.0);
  assert!(app.click(&format!("reasoning:{id}")));
  app.composer = "Also add a test for negative numbers".into();
  app.toasts.push(
    "mode: ask (every change asks first)",
    gloomy_core::overlay::ToastKind::Info,
    10.0,
  );
  app
}

/// A turn that reads the web: a search, a page indexed, a page given
/// whole, and a new site waiting for the user's yes.
fn web_lines() -> Vec<Incoming> {
  vec![
    event(json!({"type": "user_message",
                 "text": "How long do duck eggs take to hatch?"})),
    event(json!({"type": "request_started", "model": "claude-opus"})),
    event(json!({"type": "request_finished", "interrupted": false})),
    event(json!({"type": "tools_started", "count": 1})),
    event(
      json!({"type": "tool_started", "id": "w1", "tool": "web_search",
                 "label": "web_search \"duck egg incubation\""}),
    ),
    event(json!({"type": "web_searched", "tool_id": "w1",
      "query": "duck egg incubation", "via": "searxng",
      "results": [
        {"title": "Incubating duck eggs", "domain": "poultry.example.org",
         "url": "https://poultry.example.org/ducks"},
        {"title": "Hatching chart for waterfowl",
         "domain": "hens.example.com",
         "url": "https://hens.example.com/chart"},
        {"title": "Muscovy ducks", "domain": "en.wikipedia.org",
         "url": "https://en.wikipedia.org/wiki/Muscovy_duck"}]})),
    event(
      json!({"type": "tool_finished", "id": "w1", "outcome": "done",
      "title": "web_search \"duck egg incubation\"",
      "detail": "3 results: poultry.example.org, hens.example.com, \
                 en.wikipedia.org",
      "tool": "web_search"}),
    ),
    event(json!({"type": "tools_finished"})),
    event(json!({"type": "request_started", "model": "claude-opus"})),
    event(json!({"type": "request_finished", "interrupted": false})),
    event(json!({"type": "tools_started", "count": 2})),
    event(
      json!({"type": "tool_started", "id": "w2", "tool": "web_fetch",
                 "label": "web_fetch en.wikipedia.org/wiki/Muscovy_duck"}),
    ),
    event(json!({"type": "web_fetched", "tool_id": "w2", "page": {
      "requested": "https://en.wikipedia.org/wiki/Muscovy_duck",
      "url": "https://en.wikipedia.org/wiki/Muscovy_duck",
      "domain": "en.wikipedia.org", "title": "Muscovy duck - Wikipedia",
      "status": 200, "kind": "html", "bytes": 412000, "kept": 61000,
      "tokens": 15250, "indexed": true, "document": "d00c0ffee",
      "chunks": 21}})),
    event(
      json!({"type": "tool_finished", "id": "w2", "outcome": "done",
      "title": "web_fetch en.wikipedia.org/wiki/Muscovy_duck",
      "detail": "en.wikipedia.org · \"Muscovy duck - Wikipedia\" · 402 KB → \
                 60 KB · indexed, 21 passages",
      "tool": "web_fetch"}),
    ),
    event(
      json!({"type": "tool_started", "id": "w3", "tool": "web_fetch",
                 "label": "web_fetch poultry.example.org/ducks"}),
    ),
    event(json!({"type": "web_fetched", "tool_id": "w3", "page": {
      "requested": "https://poultry.example.org/ducks",
      "url": "https://poultry.example.org/ducks",
      "domain": "poultry.example.org", "title": "Incubating duck eggs",
      "status": 200, "kind": "html", "bytes": 38000, "kept": 7400,
      "tokens": 1850, "cached": true}})),
    event(
      json!({"type": "tool_finished", "id": "w3", "outcome": "done",
      "title": "web_fetch poultry.example.org/ducks",
      "detail": "poultry.example.org · \"Incubating duck eggs\" · 37 KB → \
                 7 KB · cached",
      "tool": "web_fetch"}),
    ),
    event(json!({"type": "approval_requested", "id": 2,
      "title": "web_fetch hens.example.com/chart",
      "summary": "Fetch https://hens.example.com/chart from hens.example.com",
      "diff": "", "verb": "fetch?", "class": "web",
      "target": "fetch from hens.example.com",
      "answers": ["yes", "session", "permanent", "no", "decline", "quit"],
      "session_rule": "allow web:hens.example.com",
      "permanent_rule": "allow = [\"web:hens.example.com\"]",
      "permanent_file": "/home/me/.config/chook/config.toml"})),
  ]
}

#[test]
fn web_cards_and_a_new_site() {
  let mut app = session(true);
  app.pump(web_lines());
  check("web", &mut app);
  // The page's title is a link, opened only by a click, by the browser.
  let id = app
    .shown()
    .items()
    .iter()
    .find(|i| {
      matches!(&i.entry, chook_gui::transcript::Entry::Tool { id: Some(t), .. }
        if t == "w2")
    })
    .map(|i| i.id)
    .unwrap();
  assert!(app.glue.is_empty());
  let action =
    format!("web{id}:link:https://en.wikipedia.org/wiki/Muscovy_duck");
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  app.settle();
  assert!(
    find(&app, &action).is_some(),
    "the link is not on the screen"
  );
  assert!(app.click(&action));
  assert_eq!(
    app.glue,
    [chook_gui::app::GlueRequest::OpenUrl(
      "https://en.wikipedia.org/wiki/Muscovy_duck".into()
    )]
  );
  // Anything but the web is not opened.
  app.glue.clear();
  assert!(app.click(&format!("web{id}:link:file:///etc/passwd")));
  assert!(app.glue.is_empty());
}

#[test]
fn approval_card_with_diff() {
  let mut app = session(true);
  app.pump(transcript_lines().into_iter().take(10));
  app.pump([approval()]);
  check("approval", &mut app);
}

#[test]
fn model_picker() {
  let mut app = model_picker_at(Vec2::new(W as f32, H as f32));
  check("models", &mut app);
}

/// The model picker open, in a window of `size` logical pixels.
fn model_picker_at(size: Vec2) -> App {
  let mut app = session_at(size, true);
  app.model.open_models();
  app.outbox();
  if let Some(Dialog::Models(p)) = &mut app.model.dialog {
    p.loading = false;
  }
  app.model.picker_move(-1);
  app
}

/// A key report of `chook config show --json`.
fn key_report(available: bool, kind: &str) -> Value {
  json!({"needed": true, "available": available, "kind": kind,
         "source": if available { "stored (file)" } else { "none" }})
}

/// The model picker with the other providers of the settings as groups:
/// one with its models, one still waking up, one that did not answer
/// and one without a key.
#[test]
fn model_picker_with_providers() {
  let mut app = session_at(Vec2::new(W as f32, H as f32), true);
  let report = json!({
    "file": "/home/me/.config/chook/config.toml", "exists": true,
    "selected": "work",
    "providers": [
      {"name": "work", "url": "https://llm.example.com/v1",
       "protocol": "openai", "configured": true, "default": true,
       "model": "claude-opus", "key": key_report(true, "keyring")},
      {"name": "team", "url": "https://llm.example.com/v1",
       "protocol": "openai", "configured": true, "model": "gemini-flash",
       "key": key_report(true, "stored-file")},
      {"name": "anthropic", "url": "https://api.anthropic.com",
       "protocol": "anthropic", "builtin": true, "configured": true,
       "key": key_report(true, "command")},
      {"name": "lab", "url": "https://lab.example.org/v1",
       "protocol": "openai", "configured": true, "model": "m",
       "key": key_report(true, "config")},
      {"name": "spare", "url": "https://spare.example.org/v1",
       "protocol": "openai", "configured": true,
       "key": key_report(false, "none")}
    ],
    "settings": []
  });
  app.config_done(chook_gui::app::ConfigJob::Show, Ok(report.to_string()));
  assert!(app.click("models"));
  app.outbox();
  if let Some(Dialog::Models(p)) = &mut app.model.dialog {
    p.loading = false;
  }
  // The answers of `chook config models`: team's list, lab unreachable;
  // anthropic still on its way.
  app.glue.clear();
  app.provider_models_done(
    "team".into(),
    Ok(
      json!({"provider": "team", "ok": true, "listed": true,
              "models": [
                {"id": "gemini-flash", "tier": "light",
                 "levels": ["low", "high"],
                 "price": {"input": 0.3, "output": 2.5}, "vision": true},
                {"id": "llama-4", "tier": "standard", "levels": []}]})
      .to_string(),
    ),
  );
  app.provider_models_done(
    "lab".into(),
    Ok(
      json!({"provider": "lab", "ok": false,
              "problem": {"kind": "unreachable",
                          "detail": "no answer within 20 s"}})
      .to_string(),
    ),
  );
  check("models-providers", &mut app);
}

#[test]
fn helper_tab() {
  let mut app = session(true);
  app.pump([
    event(json!({"type": "user_message",
                 "text": "Write the docs for calc in a helper."})),
    event(json!({"type": "helper_update", "name": "docs",
      "workspace": "calc-docs", "state": "running", "model": "gpt-oss-120b"})),
    event(json!({"type": "helper_update", "name": "tests",
      "workspace": "calc-tests", "state": "done",
      "text": "calc-tests finished · 1 file changed", "outcome": "done"})),
  ]);
  for e in [
    json!({"type": "session_started", "resumed": false, "messages": 0}),
    json!({"type": "user_message",
           "text": "Document every public function in src/calc.rs."}),
    json!({"type": "request_started", "model": "gpt-oss-120b"}),
    json!({"type": "tool_started", "id": "h1", "tool": "read",
           "label": "reading src/calc.rs"}),
    json!({"type": "tool_finished", "id": "h1", "outcome": "done",
           "title": "read src/calc.rs", "detail": "42 lines"}),
    json!({"type": "tool_started", "id": "h2", "tool": "edit",
           "label": "editing src/calc.rs"}),
    json!({"type": "tool_finished", "id": "h2", "outcome": "done",
           "title": "edit src/calc.rs",
           "detail": "Edited `src/calc.rs` (+6 -0 lines)."}),
    json!({"type": "assistant_delta",
           "text": "I added doc comments to `add`, `sub` and `mul`. Next: \
                    the module overview."}),
  ] {
    app.pump([event(json!({"type": "helper", "name": "docs",
                           "workspace": "calc-docs", "event": e}))]);
  }
  app.model.select_tab(1);
  check("helper", &mut app);
}

// A helper that runs shows a spinner in the sidebar and in the line
// under its name: it turns from frame to frame, and nothing else moves.

/// The pixels where `a` and `b` differ clearly.
fn changes(a: &image::RgbaImage, b: &image::RgbaImage) -> Vec<(u32, u32)> {
  a.enumerate_pixels()
    .filter(|(x, y, p)| {
      let q = b.get_pixel(*x, *y);
      (0..3).any(|i| p[i].abs_diff(q[i]) > 40)
    })
    .map(|(x, y, _)| (x, y))
    .collect()
}

#[test]
fn a_running_helpers_spinner_turns_between_two_frames() {
  let mut app = session(true);
  app.pump([event(json!({"type": "helper_update", "name": "docs",
    "workspace": "calc-docs", "state": "running", "model": "gpt-oss-120b"}))]);
  let size = Vec2::new(W as f32, H as f32);
  app.frame(size, 0.0);
  app.settle();
  let Some((first, spinners)) = render_counted("spinner-1", &mut app, 1.0)
  else {
    return;
  };
  assert!(spinners >= 1, "the running helper shows a spinner");
  // A quarter of a second later, as the window draws it.
  app.frame(size, 0.25);
  let (second, _) = render_counted("spinner-2", &mut app, 1.0).unwrap();
  let changed = changes(&first, &second);
  assert!(changed.len() >= 8, "the spinner did not turn: {changed:?}");
  // Only the spinner moved: the changes lie in a spinner's square
  // around their middle. The software renderer can shade a stray glyph
  // edge pixel differently between two renders; a few of those may lie
  // elsewhere.
  let median = |mut v: Vec<u32>| {
    v.sort();
    v[v.len() / 2]
  };
  let cx = median(changed.iter().map(|p| p.0).collect());
  let cy = median(changed.iter().map(|p| p.1).collect());
  let inside =
    |p: &&(u32, u32)| p.0.abs_diff(cx) <= 12 && p.1.abs_diff(cy) <= 12;
  let ring = changed.iter().filter(inside).count();
  let stray = changed.len() - ring;
  assert!(ring >= 8, "the spinner did not turn: {changed:?}");
  assert!(stray <= 4, "more than the spinner changed: {changed:?}");
  if let Some(dir) = std::env::var_os("CHOOK_GUI_DUMP") {
    let dir = PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    let (cx, cy) = (cx.saturating_sub(250), cy.saturating_sub(24));
    for (name, img) in [("spinner-1", &first), ("spinner-2", &second)] {
      let crop = image::imageops::crop_imm(img, cx, cy, 300, 48).to_image();
      crop.save(dir.join(format!("{name}.png"))).unwrap();
    }
  }
}

#[test]
fn a_screen_without_spinners_asks_for_no_frames() {
  let mut app = session(true);
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  let Some((_, spinners)) = render_counted("no-spinner", &mut app, 1.0) else {
    return;
  };
  assert_eq!(spinners, 0);
}

#[test]
fn approval_with_choices() {
  let mut app = session(true);
  app.pump([event(json!({"type": "approval_requested", "id": 2,
    "title": "keep the notes of the helper docs",
    "summary": "docs saved 3 notes in its workspace",
    "diff": "- [uses-tokio] (project) — the async runtime is tokio\n\
             - [docs-style] (feedback) — doc comments say what, not how\n\
             - [no-unwrap] (feedback) — no unwrap outside tests\n",
    "verb": "keep them?", "class": "memory", "target": "memory",
    "answers": ["yes", "no"],
    "choices": [{"id": "project", "label": "Keep them for the project calc"},
                {"id": "global", "label": "Keep them for every project"}]}))]);
  check("approval-choices", &mut app);
}

/// Answers the app's latest request of `method` with `result`.
fn answer(
  app: &mut App,
  out: &[chook_protocol::Request],
  method: &str,
  result: Value,
) {
  let req = out
    .iter()
    .rev()
    .find(|r| r.method == method)
    .unwrap_or_else(|| panic!("no {method} request"));
  let id = serde_json::to_value(&req.id).unwrap();
  app.pump([line(json!({"jsonrpc": "2.0", "id": id, "result": result}))]);
}

#[allow(clippy::too_many_arguments)]
fn note(
  name: &str,
  kind: &str,
  region: &str,
  label: &str,
  layer: &str,
  imp: u8,
  desc: &str,
  updated: &str,
) -> Value {
  json!({"name": name, "kind": kind, "region": region,
         "region_label": label, "layer": layer, "description": desc,
         "importance": imp, "source": "main",
         "created": "2026-11-02T09:00:00Z", "updated": updated,
         "use_count": 3, "superseded": false})
}

/// The layers of the memory snapshots: the main agent's, the project,
/// global and a helper's.
fn memory_regions() -> Value {
  json!([
    {"kind": "agent", "label": "agent main", "facts": 1,
     "writable": true, "id": "a"},
    {"kind": "project", "label": "project calc", "facts": 3,
     "writable": true, "id": "p"},
    {"kind": "global", "label": "global", "facts": 2, "writable": true,
     "id": "g"},
    {"kind": "agent", "label": "agent docs", "facts": 1,
     "writable": false, "id": "d", "helper": true}])
}

/// The seven notes of the small memory, an open reminder among them.
fn small_memory() -> Vec<Value> {
  let mut reminder = note(
    "update-screenshots",
    "reminder",
    "project",
    "project calc",
    "p",
    1,
    "Update the screenshots before the next release",
    "2026-11-27T09:00:00Z",
  );
  reminder["reminder"] = json!({"trigger": "session", "when": "next session"});
  vec![
    note(
      "run-tests-first",
      "feedback",
      "agent",
      "agent main",
      "a",
      2,
      "Run the tests before saying something works",
      "2026-11-26T09:00:00Z",
    ),
    reminder,
    note(
      "uses-tokio",
      "project",
      "project",
      "project calc",
      "p",
      2,
      "The async runtime is tokio; no async-std",
      "2026-11-20T09:00:00Z",
    ),
    note(
      "bench-folder",
      "reference",
      "project",
      "project calc",
      "p",
      1,
      "Benchmarks live in benches/, run with cargo bench",
      "2026-10-01T09:00:00Z",
    ),
    note(
      "short-answers",
      "user",
      "global",
      "global",
      "g",
      3,
      "The user wants short answers without preamble",
      "2026-11-15T09:00:00Z",
    ),
    note(
      "never-reboot",
      "feedback",
      "global",
      "global",
      "g",
      3,
      "Never reboot the shared workstation",
      "2026-11-25T09:00:00Z",
    ),
    note(
      "docs-style",
      "feedback",
      "agent",
      "agent docs",
      "d",
      1,
      "Doc comments say what a function does, not how",
      "2026-11-27T09:00:00Z",
    ),
  ]
}

/// A memory of thousands of notes, as a busy project collects them.
fn large_memory(n: usize) -> Vec<Value> {
  let topics = [
    "build",
    "tests",
    "release",
    "sandbox",
    "memory",
    "providers",
    "gui",
    "docs",
    "windows",
    "network",
  ];
  let verbs = ["run", "check", "keep", "avoid", "prefer", "watch", "use"];
  let kinds = ["feedback", "project", "reference", "note", "user"];
  let layers = [
    ("p", "project", "project calc"),
    ("p", "project", "project calc"),
    ("g", "global", "global"),
    ("a", "agent", "agent main"),
  ];
  (0..n)
    .map(|i| {
      let t = topics[i % topics.len()];
      let v = verbs[(i / 3) % verbs.len()];
      let (id, region, label) = layers[(i / 7) % layers.len()];
      let mut f = note(
        &format!("{t}-{v}-{i:04}"),
        kinds[(i / 2) % kinds.len()],
        region,
        label,
        id,
        ((i * 7) % 4) as u8,
        &format!("{} the {t} rules when touching src/{t}.rs", {
          let mut c = v.chars();
          c.next().unwrap().to_uppercase().collect::<String>() + c.as_str()
        }),
        &format!("2026-{:02}-{:02}T09:00:00Z", 11 - (i % 9), 1 + (i % 27)),
      );
      f["links"] = json!((i * 13) % 6);
      if i % 37 == 0 {
        f["kind"] = json!("reminder");
        f["reminder"] = json!({"trigger": "session", "when": "next session"});
      }
      f
    })
    .collect()
}

/// The numbers of the left column for `all`.
fn facets_of(all: &[Value]) -> Value {
  let count =
    |pred: &dyn Fn(&Value) -> bool| all.iter().filter(|f| pred(f)).count();
  let layer = |id: &str, label: &str| {
    json!({"key": id, "label": label,
           "count": count(&|f| f["layer"] == id)})
  };
  let kinds: Vec<Value> = [
    "user",
    "feedback",
    "project",
    "reference",
    "note",
    "reminder",
  ]
  .iter()
  .map(|k| json!({"key": k, "label": k, "count": count(&|f| f["kind"] == *k)}))
  .collect();
  let imp: Vec<usize> =
    (0..4).map(|i| count(&|f| f["importance"] == i)).collect();
  let reminders = count(&|f| f["kind"] == "reminder");
  json!({"total": all.len(),
         "layers": [layer("a", "agent main"), layer("p", "project calc"),
                    layer("g", "global"), layer("d", "agent docs")],
         "kinds": kinds, "importance": imp,
         "open_reminders": reminders, "due_reminders": reminders,
         "changed_week": all.len() / 9,
         "about": [
           {"key": "topic:build", "label": "build", "count": all.len() / 10},
           {"key": "file:src/tests.rs", "label": "src/tests.rs",
            "count": all.len() / 12},
           {"key": "topic:release", "label": "release",
            "count": all.len() / 14},
           {"key": "tool:cargo", "label": "cargo", "count": all.len() / 20}]})
}

/// Answers the app's `memory/*` requests from `all`, paging as the
/// engine does; `found` marks a search's hits by name.
fn serve_memory(app: &mut App, all: &[Value], found: &[(&str, Value)]) {
  for _ in 0..6 {
    let out = app.outbox();
    if out.is_empty() {
      return;
    }
    for r in out {
      let id = serde_json::to_value(&r.id).unwrap();
      let result = match r.method.as_str() {
        "memory/list" => {
          let q = r.params["query"].as_str().unwrap_or("");
          let hits: Vec<Value> = if q.is_empty() {
            all.to_vec()
          } else {
            found
              .iter()
              .filter_map(|(n, _)| all.iter().find(|f| f["name"] == *n))
              .cloned()
              .collect()
          };
          let offset = r.params["offset"].as_u64().unwrap_or(0) as usize;
          let limit = r.params["limit"].as_u64().unwrap_or(500) as usize;
          let page: Vec<Value> =
            hits.iter().skip(offset).take(limit).cloned().collect();
          let why: Vec<Value> = if q.is_empty() {
            Vec::new()
          } else {
            found.iter().map(|(_, w)| w.clone()).collect()
          };
          let mut res = json!({"facts": page, "regions": memory_regions(),
                               "enabled": true, "total": hits.len(),
                               "offset": offset});
          if !why.is_empty() {
            res["found"] = json!(why);
          }
          if r.params["facets"] == true {
            res["facets"] = facets_of(all);
          }
          res
        }
        "memory/layers" => {
          let layer = |id: &str, kind: &str, label: &str, bytes: u64| {
            json!({"id": id, "kind": kind, "label": label, "facts": 1,
                   "bytes": bytes, "newest": "2026-11-27T09:00:00Z",
                   "vectors": 1, "missing_vectors": 0,
                   "writable": id != "d", "helper": id == "d"})
          };
          json!({
          "layers": [layer("a", "agent", "agent main", 9216 * 40),
                     layer("p", "project", "project calc", 41_984 * 40),
                     layer("g", "global", "global", 23_552 * 40),
                     layer("d", "agent", "agent docs", 8192)],
          "meaning": {"mode": "local", "ready": true}})
        }
        _ => continue,
      };
      app.pump([line(json!({"jsonrpc": "2.0", "id": id, "result": result}))]);
    }
    app.frame(app.size, 0.0);
  }
}

/// The memory view open in a window of `size` on `all`.
fn memory_view_of(size: Vec2, all: &[Value]) -> App {
  let mut app = session_at(size, true);
  app.now_override = Some(1_795_856_400);
  app.model.open_memory();
  app.interaction.focused_id =
    Some(chook_gui::view::memory::MEM_SEARCH_ID.into());
  serve_memory(&mut app, all, &[]);
  app.frame(size, 0.0);
  serve_memory(&mut app, all, &[]);
  app
}

/// The small memory in the snapshots' usual window.
fn memory_view() -> App {
  memory_view_of(Vec2::new(W as f32, H as f32), &small_memory())
}

#[test]
fn memory() {
  // 1100 × 700: a search, its hits with why they were found, one of
  // them on show.
  let size = Vec2::new(1100.0, 700.0);
  let all = small_memory();
  let mut app = memory_view_of(size, &all);
  let mut clip = gloomy_core::clipboard::MemoryClipboard::new();
  for c in "restart machine".chars() {
    app.input(&gloomy_core::input::InputEvent::typed(c), &mut clip);
  }
  app.frame(size, 0.5);
  let why = |via: &str, matched: Value, why: &str| {
    json!({"score": 1.0, "via": via, "reasons": [why],
           "matched": matched})
  };
  let found = [
    (
      "never-reboot",
      why("meaning", json!([]), "similar in meaning"),
    ),
    (
      "run-tests-first",
      why("text", json!(["works"]), "matches \"works\" in description"),
    ),
  ];
  serve_memory(&mut app, &all, &found);
  assert_eq!(app.model.memory().unwrap().total, Some(2));
  assert!(app.click("memrow:0"));
  let out = app.outbox();
  answer(
    &mut app,
    &out,
    "memory/get",
    json!({
    "fact": note("never-reboot", "feedback", "global", "global", "g", 3,
                 "Never reboot the shared workstation",
                 "2026-11-25T09:00:00Z"),
    "body": "Other agents run VMs and builds on it; a reboot kills their \
             work. **Ask** instead.",
    "about": ["topic:workstation"],
    "links_in": [{"rel": "relates", "name": "run-tests-first"}]}),
  );
  check("memory", &mut app);
}

#[test]
fn memory_with_thousands_of_notes() {
  // 1600 × 1000: 2,400 notes, scrolled into the middle, several
  // selected, one on show.
  let size = Vec2::new(1600.0, 1000.0);
  let all = large_memory(2400);
  let mut app = memory_view_of(size, &all);
  app.scroll(Vec2::new(800.0, 500.0), 30.0 * 1200.0);
  // The wheel eases: a few long frames get there.
  for _ in 0..4 {
    app.frame(size, 1.0);
    serve_memory(&mut app, &all, &[]);
  }
  let shown = app.model.memory().unwrap().total;
  assert_eq!(shown, Some(2400));
  let first = {
    let b = |i: usize| {
      gloomy_core::text_area::absolute_bounds(
        &app.ui,
        &app.interaction,
        &format!("memrow:{i}"),
      )
    };
    (1100..1300)
      .find(|i| b(*i).is_some_and(|b| b.y > 150.0))
      .unwrap()
  };
  assert!(app.click(&format!("memrow:{}", first + 2)));
  let out = app.outbox();
  let shown = all[first + 2].clone();
  answer(
    &mut app,
    &out,
    "memory/get",
    json!({"fact": shown, "body":
      "## Why\n\nThe **build** breaks in odd ways when this is skipped:\n\n\
       - `cargo build --locked`\n- then `cargo test`\n\n\
       See [[build-run-0010]] for the release side.",
      "links_out": [{"rel": "relates", "name": "build-run-0010"}],
      "links_in": [{"rel": "part_of", "name": "release-check-0012"}],
      "about": ["topic:build", "file:src/build.rs"]}),
  );
  app.frame(size, 0.0);
  let mut clip = gloomy_core::clipboard::MemoryClipboard::new();
  for _ in 0..3 {
    app.input(
      &gloomy_core::input::InputEvent::key(Key::Down, Modifiers::SHIFT),
      &mut clip,
    );
  }
  app.outbox();
  assert_eq!(app.model.memory().unwrap().selected.len(), 4);
  check("memory-large", &mut app);
}

#[test]
fn memory_layers_and_a_drag() {
  let mut app = memory_view();
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  app.settle();
  // Select one, then drag another: it goes alone (it was not selected).
  assert!(app.click("memrow:3"));
  app.model.memory_show(None);
  app.outbox();
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  app.settle();
  let from = card_center(&app, "memrow:2");
  let to = card_center(&app, "memcol:g");
  let mut clip = gloomy_core::clipboard::MemoryClipboard::new();
  app.pointer_move(from);
  app.pointer_down(from, Default::default(), 0, &mut clip);
  app.pointer_move(Vec2::new(from.x + 30.0, from.y + 10.0));
  app.pointer_move(to);
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  assert_eq!(app.mem_drag().unwrap().over.as_deref(), Some("g"));
  check("memory-drag", &mut app);
  app.pointer_up(to);
  let out = app.outbox();
  let mv = out.iter().find(|r| r.method == "memory/move").unwrap();
  assert_eq!(
    mv.params,
    json!({"names": ["@p/uses-tokio"], "layer": "g"}),
    "the dragged row was not selected: it goes alone"
  );
}

/// The middle of the widget `id` on screen.
fn card_center(app: &App, id: &str) -> Vec2 {
  let b =
    gloomy_core::text_area::absolute_bounds(&app.ui, &app.interaction, id)
      .unwrap_or_else(|| panic!("no {id}"));
  Vec2::new(b.x + b.width / 2.0, b.y + b.height / 2.0)
}

#[test]
fn memory_graph() {
  let mut app = memory_view();
  assert!(app.click("mem-mode:graph"));
  let out = app.outbox();
  let n = |k: &str, l: &str, f: Option<Value>| match f {
    Some(f) => json!({"key": k, "label": l, "fact": f}),
    None => json!({"key": k, "label": l}),
  };
  let f = |name: &str, region: &str, label: &str, layer: &str, imp: u8| {
    note(
      name,
      "feedback",
      region,
      label,
      layer,
      imp,
      "d",
      "2026-11-25T09:00:00Z",
    )
  };
  answer(
    &mut app,
    &out,
    "memory/graph",
    json!({
    "nodes": [
      n("@a/run-tests-first", "run-tests-first",
        Some(f("run-tests-first", "agent", "agent main", "a", 2))),
      n("@p/uses-tokio", "uses-tokio",
        Some(f("uses-tokio", "project", "project calc", "p", 2))),
      n("@p/bench-folder", "bench-folder",
        Some(f("bench-folder", "project", "project calc", "p", 1))),
      n("@p/update-screenshots", "update-screenshots",
        Some(f("update-screenshots", "project", "project calc", "p", 1))),
      n("@g/short-answers", "short-answers",
        Some(f("short-answers", "global", "global", "g", 3))),
      n("@g/never-reboot", "never-reboot",
        Some(f("never-reboot", "global", "global", "g", 3))),
      n("file:Cargo.toml", "Cargo.toml", None),
      n("file:benches/", "benches/", None)],
    "edges": [
      {"from": 1, "to": 6, "rel": "about"},
      {"from": 2, "to": 6, "rel": "about"},
      {"from": 2, "to": 7, "rel": "about"},
      {"from": 0, "to": 5, "rel": "relates"},
      {"from": 3, "to": 1, "rel": "relates"},
      {"from": 4, "to": 5, "rel": "contradicts"}],
    "left_out": 0}),
  );
  check("memory-graph", &mut app);
}

#[test]
fn a_note_being_edited() {
  let mut app = memory_view();
  assert!(app.click("memrow:2"));
  let out = app.outbox();
  answer(
    &mut app,
    &out,
    "memory/get",
    json!({
    "fact": note("uses-tokio", "project", "project", "project calc", "p", 2,
                 "The async runtime is tokio; no async-std",
                 "2026-11-20T09:00:00Z"),
    "body": "Every async function runs on **tokio** (multi-thread \
             runtime). Do not add `async-std`."}),
  );
  assert!(app.click("mem-edit"));
  check("memory-edit", &mut app);
}
#[test]
fn a_helpers_question() {
  let mut app = session(true);
  app.pump([
    event(json!({"type": "helper_update", "name": "deps",
      "workspace": "calc-deps", "state": "running"})),
    event(json!({"type": "helper", "name": "deps",
      "workspace": "calc-deps", "event": {
        "type": "approval_requested", "id": 1,
        "title": "edit_file Cargo.toml",
        "summary": "Edit Cargo.toml (+1 -0)",
        "diff": "--- a/Cargo.toml\n+++ b/Cargo.toml\n@@ -6,3 +6,4 @@\n \
                  [dependencies]\n serde = \"1\"\n+tokio = \"1\"\n",
        "verb": "apply?", "class": "edit",
        "target": "edit of Cargo.toml",
        "answers": ["yes", "session", "permanent", "no", "decline",
                    "quit"]}})),
  ]);
  // The question is a card in the helper's tab.
  app.model.select_tab(1);
  check("approval-helper", &mut app);
}

/// Two helpers at work: api asks a question the orchestrator passed on
/// to the user, web reported a warning; four entries on the board.
fn team() -> App {
  team_at(Vec2::new(W as f32, H as f32))
}

/// [`team`] in a window of `size` logical pixels.
fn team_at(size: Vec2) -> App {
  let mut app = session_at(size, true);
  // Ages on the board are counted from here.
  let now: i64 = 1_795_856_400;
  app.now_override = Some(now);
  app.pump([
    event(json!({"type": "user_message",
                 "text": "Show prices in cents, with the currency."})),
    event(json!({"type": "helper_update", "name": "api",
      "workspace": "calc-api", "state": "running", "model": "gpt-oss-120b"})),
    event(json!({"type": "helper_update", "name": "web",
      "workspace": "calc-web", "state": "running", "model": "gpt-oss-120b"})),
  ]);
  for e in [
    json!({"type": "session_started", "resumed": false, "messages": 0}),
    json!({"type": "user_message",
           "text": "Make price() in src/lib.rs return cents."}),
    json!({"type": "request_started", "model": "gpt-oss-120b"}),
    json!({"type": "tool_started", "id": "a1", "tool": "board_post",
           "label": "posting a claim on the board"}),
    json!({"type": "tool_finished", "id": "a1", "outcome": "done",
           "title": "posted #2 [claim] changing price()"}),
    json!({"type": "tool_started", "id": "a2", "tool": "ask_orchestrator",
           "label": "asking the orchestrator"}),
  ] {
    app.pump([event(json!({"type": "helper", "name": "api",
                           "workspace": "calc-api", "event": e}))]);
  }
  let entries = [
    json!({"id": 1, "author": "orchestrator", "kind": "decision",
           "text": "Prices are integer cents everywhere.",
           "at": now - 900}),
    json!({"id": 2, "author": "api", "workspace": "calc-api",
           "kind": "claim", "text": "changing price()",
           "paths": ["src/lib.rs"], "at": now - 600}),
    json!({"id": 3, "author": "api", "workspace": "calc-api",
           "kind": "interface", "text": "`price() -> u32` returns cents",
           "paths": ["src/lib.rs"], "at": now - 420}),
    json!({"id": 4, "author": "web", "workspace": "calc-web",
           "kind": "claim", "text": "adding the currency",
           "paths": ["src/lib.rs", "web/index.html"], "at": now - 30}),
  ];
  for e in entries {
    app.pump([event(json!({"type": "board_posted", "entry": e}))]);
  }
  app.pump([
    event(json!({"type": "helper_report", "name": "web",
      "workspace": "calc-web", "report": {"kind": "warning",
      "text": "claims overlap on src/lib.rs", "at": 4}})),
    event(json!({"type": "helper_question", "name": "api",
      "workspace": "calc-api", "question": {"id": 1,
      "question": "Should prices below one euro show as `0.99 €` or \
                   `99 ct`?",
      "options": ["0.99 €", "99 ct"], "escalated": true,
      "note": "A question of how the shop looks: yours to decide."}})),
  ]);
  // The pop-ups of the question and the warning would cover the view.
  app.model.take_notices();
  app
}

#[test]
fn a_question_passed_on_to_the_user() {
  let mut app = team();
  app.model.select_tab(1);
  check("question", &mut app);
}

/// More on the board of [`team`]: a long decision, a question, notes
/// that name other entries.
fn busy_board(app: &mut App) {
  // The pop-ups of the question and the warning would cover the view.
  let ids: Vec<u64> = app.toasts.toasts().iter().map(|t| t.id).collect();
  for id in ids {
    app.toasts.dismiss(id);
  }
  let now = app.now_override.unwrap_or(0);
  let more = [
    json!({"id": 5, "author": "orchestrator", "kind": "decision",
           "text": "Ownership while the helpers work: **api** edits only \
                    `src/lib.rs` and `src/price/`, **web** only `web/`. \
                    Nobody reformats files they do not change.\n\n\
                    - tests stay with the module they test\n\
                    - one CHANGELOG entry at the end, by the orchestrator\n\n\
                    Report what you ran and what you could not verify.",
           "paths": ["src/lib.rs", "src/price/", "web/"], "at": now - 300}),
    json!({"id": 6, "author": "web", "workspace": "calc-web",
           "kind": "question",
           "text": "Does #3 round down or to the nearest cent?",
           "paths": ["src/lib.rs"], "at": now - 200}),
    json!({"id": 7, "author": "api", "workspace": "calc-api",
           "kind": "note",
           "text": "To the nearest cent, see #3; tests in \
                    `src/price/tests.rs`.",
           "paths": ["src/price/tests.rs"], "at": now - 120}),
    json!({"id": 8, "author": "orchestrator", "kind": "interface",
           "text": "`format_price(cents: u32, currency: &str) -> String` \
                    lives in `web/format.rs`.",
           "paths": ["web/format.rs"], "at": now - 60,
           "promoted": "interface-format-price"}),
  ];
  for e in more {
    app.pump([event(json!({"type": "board_posted", "entry": e}))]);
  }
}

#[test]
fn the_team_board() {
  let mut app = team_at(Vec2::new(1100.0, 700.0));
  busy_board(&mut app);
  app.click("board");
  app.outbox();
  // The orchestrator's ownership rules on show.
  app.click("boardrow:5");
  check("board", &mut app);
}

#[test]
fn the_team_board_in_a_large_window() {
  let mut app = team_at(Vec2::new(1600.0, 1000.0));
  busy_board(&mut app);
  app.click("board");
  app.outbox();
  // The filters on the left beside the entry; a helper's question on
  // show, the entries about the same files below it.
  app.click("boardrow:6");
  check("board-wide", &mut app);
}

#[test]
fn a_resumed_conversation() {
  let mut app = session(true);
  app.pump([event(json!({"type": "session_started", "id": "c1",
    "title": "Why does add(2, 3) give -1?", "resumed": true, "messages": 6,
    "notes": ["continuing “Why does add(2, 3) give -1?” from 2026-11-27 \
               18:02 · 6 earlier messages · claude-opus"]}))]);
  app.outbox();
  app.pump([line(json!({"jsonrpc": "2.0", "id": 4, "result": {
    "id": "c1", "title": "Why does add(2, 3) give -1?", "messages": [
      {"role": "user", "text": "Why does `add(2, 3)` give -1? Fix it."},
      {"role": "assistant", "text": "",
       "tool_calls": [{"id": "a", "name": "read_file",
                       "title": "read src/calc.rs"}]},
      {"role": "tool", "text": "42 lines", "tool_call_id": "a"},
      {"role": "assistant", "text": "",
       "tool_calls": [{"id": "b", "name": "edit_file",
                       "title": "edit src/calc.rs"}]},
      {"role": "tool", "text": "Edited `src/calc.rs` (+2 -2 lines).",
       "tool_call_id": "b"},
      {"role": "assistant", "model": "claude-opus",
       "text": "`add` subtracted. It adds now:\n\n```rust\npub fn \
                add(a: i64, b: i64) -> i64 {\n    a + b\n}\n```"},
      {"role": "user", "text": "Thanks. Run the tests?"},
      {"role": "assistant", "model": "claude-opus",
       "text": "All **12** tests pass."}]}}))]);
  check("resumed", &mut app);
}

#[test]
fn a_context_menu_on_a_code_block() {
  let mut app = session(true);
  app.pump(transcript_lines());
  app.pump([
    event(json!({"type": "request_finished", "interrupted": false})),
    event(json!({"type": "turn_finished", "outcome": "answer",
      "model": "claude-opus", "usage": {"elapsed_ms": 900},
      "interrupted": false, "added": true, "nothing": false,
      "retry": false, "max_rounds": 30})),
  ]);
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  // Right-click on the code block's first line.
  let mut at = None;
  for y in (100..640).step_by(4) {
    let p = Vec2::new(200.0, y as f32);
    if gloomy_core::text_area::code_block_at(&app.ui, &app.interaction, p)
      .is_some()
    {
      at = Some(p);
      break;
    }
  }
  app.right_click(at.expect("a code block on screen"));
  assert!(
    app
      .menu
      .as_ref()
      .unwrap()
      .contains(gloomy_core::text_area::COPY_CODE_ACTION)
  );
  check("menu", &mut app);
}

/// The status of a session with file tools, whose memory and
/// instruction files are on.
fn with_memory() -> Incoming {
  event(json!({"type": "status_changed", "model": "claude-opus",
    "effort": "high", "provider": "work", "mode": "ask", "tools": true,
    "busy": false, "helpers": [], "budget": {"spend": 12.5, "max": 50.0},
    "session_cost": 0.042,
    "memory": {"enabled": true, "facts": 4,
               "instructions": ["~/.config/chook/CHOOK.md"]}}))
}

fn instruction_file(id: &str, exists: bool, size: u64) -> Value {
  let (scope, author, path) = match id {
    "global" => ("global", "user", "~/.config/chook/CHOOK.md"),
    "CHOOK.md" => ("project", "repository", "CHOOK.md"),
    _ => ("folder", "repository", id),
  };
  json!({"id": id, "scope": scope, "author": author, "path": path,
         "exists": exists, "size": size, "loaded": exists,
         "editable": true, "not_editable": null})
}

const MY_INSTRUCTIONS: &str = "# How I like to work\n\n\
  - Answer in German, code comments in English.\n\
  - Keep answers short; no summary at the end.\n\
  - Run the tests before you say something works.\n\n\
  ## Rust\n\n\
  - 2-space indents, 80 columns.\n\
  - Comments above the code, never at the end of a line.\n";

/// The Instructions panel, open on `id` with `text` (requests 4 and 5).
fn instructions(id: &str, text: &str) -> App {
  let mut app = session(true);
  app.pump([with_memory()]);
  app.click("instructions");
  app.outbox();
  app.pump([line(json!({"jsonrpc": "2.0", "id": 4, "result": {
    "files": [instruction_file("global", true, 312),
              instruction_file("CHOOK.md", true, 64),
              instruction_file("src/CHOOK.md", true, 40)],
    "enabled": true, "limit": 32768}}))]);
  let out = app.outbox();
  let mut next = 5;
  if id != "global" {
    // The user's own file is read first; then the one asked for.
    app.pump([line(json!({"jsonrpc": "2.0", "id": 5, "result": {
      "file": instruction_file("global", true, 312),
      "text": MY_INSTRUCTIONS, "revision": "312-a"}}))]);
    app.click(&format!("instr-scope:{id}"));
    app.outbox();
    next = 6;
  }
  let _ = out;
  app.pump([line(json!({"jsonrpc": "2.0", "id": next, "result": {
    "file": instruction_file(id, true, text.len() as u64),
    "text": text, "revision": "r1"}}))]);
  app
}

#[test]
fn the_instructions_panel() {
  let mut app = instructions("global", MY_INSTRUCTIONS);
  // An unsaved line at the end: the dot in the title, Revert.
  app
    .instr_text
    .push_str("- Prefer `anyhow` for errors in binaries.");
  check("instructions", &mut app);
}

#[test]
fn the_instructions_preview() {
  let mut app = instructions("global", MY_INSTRUCTIONS);
  assert!(app.click("instr-preview"));
  check("instructions-preview", &mut app);
}

/// A file of another tool, in the list (see `instruction_file`).
fn other_tool_file(id: &str, tool: &str, author: &str, loaded: bool) -> Value {
  let scope = match (author, id.contains('/')) {
    ("user", _) => "global",
    (_, true) => "folder",
    _ => "project",
  };
  json!({"id": id, "scope": scope, "author": author, "tool": tool,
         "path": id, "exists": true, "size": 120, "loaded": loaded,
         "not_loaded": if loaded { Value::Null } else {
           json!("it holds the same as AGENTS.md, which is in use")
         },
         "editable": author != "user",
         "not_editable": if author == "user" {
           json!("it is your file for another tool, outside the project: \
                  chook reads it at the start but does not change it; open \
                  it in your editor")
         } else { Value::Null }})
}

/// The Instructions panel in a project that also has files for other
/// tools, open on its `CLAUDE.md`: the scope switch takes two rows.
#[test]
fn the_instructions_of_other_tools() {
  let mut app = session(true);
  app.pump([with_memory()]);
  app.click("instructions");
  app.outbox();
  let claude = other_tool_file("CLAUDE.md", "claude_code", "repository", true);
  app.pump([line(json!({"jsonrpc": "2.0", "id": 4, "result": {
    "files": [
      instruction_file("global", true, 312),
      instruction_file("CHOOK.md", true, 64),
      other_tool_file("~/.claude/CLAUDE.md", "claude_code", "user", true),
      other_tool_file("AGENTS.md", "agents", "repository", true),
      claude.clone(),
      other_tool_file("GEMINI.md", "gemini", "repository", false),
      other_tool_file(".github/copilot-instructions.md", "copilot",
                      "repository", true),
    ],
    "enabled": true, "limit": 32768}}))]);
  app.outbox();
  app.pump([line(json!({"jsonrpc": "2.0", "id": 5, "result": {
    "file": instruction_file("global", true, 312),
    "text": MY_INSTRUCTIONS, "revision": "312-a"}}))]);
  assert!(app.click("instr-scope:CLAUDE.md"));
  app.outbox();
  app.pump([line(json!({"jsonrpc": "2.0", "id": 6, "result": {
    "file": claude,
    "text": "@AGENTS.md\n\n## Claude Code\n\n- Use the Bash tool for \
             `make lint`.\n- Run /review before a commit.\n",
    "revision": "r1"}}))]);
  check("instructions-other-tools", &mut app);
}

#[test]
fn a_project_file_changed_elsewhere() {
  let project = "Use tabs in Python.\nThe build is `make all`.\n";
  let mut app = instructions("CHOOK.md", project);
  app.instr_text = format!("{project}Never edit generated/.\n");
  assert!(app.click("instr-save"));
  app.outbox();
  app.pump([line(json!({"jsonrpc": "2.0", "id": 7, "result": {
    "saved": false, "file": instruction_file("CHOOK.md", true, 70),
    "revision": "r2",
    "current": "Use spaces in Python.\nThe build is `make all`.\n"}}))]);
  check("instructions-conflict", &mut app);
}

/// Three workspaces: one of two repositories, done, with its files; one
/// at work; one dropped.
fn workspaces() -> Value {
  let repo =
    |name: &str, ahead: u64, behind: u64, add: u64, rm: u64, files: Value| {
      json!({"name": name, "source": format!("/home/me/shop/{name}"),
      "path": format!("/w/shop-price/{name}"), "base_commit": "b154f73b95e4",
      "base_branch": "main", "into": "main", "ahead": ahead,
      "behind": behind, "files_changed": files.as_array().unwrap().len(),
      "added": add, "removed": rm, "files": files})
    };
  json!([
    {"name": "shop-price", "short_name": "price", "state": "done",
     "task": "Show the new price in api and web", "model": "gemini",
     "branch": "shop-price", "this_session": false, "live": false,
     "created": "2026-11-28T08:03:40+01:00", "disk_bytes": 64678,
     "multi": true, "files_changed": 3, "added": 14, "removed": 3,
     "repos": [
       repo("web", 1, 0, 6, 2, json!([
         {"path": "src/price.ts", "added": 5, "removed": 2},
         {"path": "public/logo.png"}])),
       repo("api", 2, 1, 8, 1, json!([
         {"path": "src/routes/price.rs", "added": 8, "removed": 1}]))]},
    {"name": "shop-docs", "short_name": "docs", "state": "running",
     "task": "Document the price API", "model": "gpt-oss-120b",
     "branch": "shop-docs", "this_session": true, "live": true,
     "created": "2026-11-28T09:40:00+01:00", "disk_bytes": 1250000,
     "multi": false, "files_changed": 1, "added": 40, "removed": 0,
     "repos": [repo("api", 0, 0, 40, 0, json!([]))]},
    {"name": "shop-css", "short_name": "css", "state": "dropped",
     "task": "Try a darker theme", "branch": "shop-css",
     "this_session": false, "live": false,
     "created": "2026-11-25T14:00:00+01:00", "multi": false,
     "repos": [{"name": "web", "source": "/home/me/shop/web",
                "path": "/w/shop-css/web", "base_commit": "aa"}]}
  ])
}

/// A session whose sidebar lists the workspaces of `workspaces()`.
fn with_workspaces() -> App {
  let mut app =
    App::session(Vec2::new(W as f32, H as f32), Path::new("/home/me/shop"));
  app.outbox();
  app.pump([init(true), started()]);
  let out = app.outbox();
  let list = out
    .iter()
    .find(|r| r.method == "workspaces/list")
    .expect("the workspaces are asked for")
    .id
    .clone();
  app.pump([line(json!({"jsonrpc": "2.0", "id": list, "result": {
    "workspaces": workspaces(), "repos": ["web", "api"],
    "workspaces_dir": "/home/me/.local/share/chook/workspaces"}}))]);
  app.outbox();
  // 2026-11-28 10:00 +01:00, for the ages.
  app.now_override = Some(1_795_856_400);
  app
}

#[test]
fn a_workspace_of_an_earlier_session() {
  let mut app = with_workspaces();
  app.settings.sidebar = true;
  app.model.select(Tab::Workspace("shop-price".into()));
  let out = app.outbox();
  assert_eq!(out[0].method, "workspaces/get");
  let first = workspaces()[0].clone();
  app.pump([line(
    json!({"jsonrpc": "2.0", "id": out[0].id, "result": first}),
  )]);
  check("workspaces", &mut app);
}

#[test]
fn a_merge_of_two_repositories() {
  let mut app = session(true);
  // Merged from the helper's tab: the question shows there.
  app.pump([
    event(json!({"type": "helper_update", "name": "price",
      "workspace": "shop-price", "state": "done", "model": "gemini"})),
    event(json!({"type": "helper", "name": "price",
      "workspace": "shop-price", "event": {"type": "user_message",
        "text": "Show the new price in api and web"}})),
    event(json!({"type": "helper", "name": "price",
      "workspace": "shop-price", "event": {"type": "assistant_delta",
        "text": "Both show 12 EUR now."}})),
  ]);
  app.model.select_tab(1);
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  assert!(app.click("helper:merge"));
  app.outbox();
  app.pump([event(json!({"type": "approval_requested", "id": 4,
    "title": "merge helper shop-price",
    "summary": "Merge helper shop-price into web (main), api (main) \
                (3 files, +14 -3)",
    "diff": "# repository web (2 files, +6 -2)\n\
             diff --git a/web/src/price.ts b/web/src/price.ts\n\
             @@ -3,4 +3,7 @@\n-export const price = 10;\n\
             +export const price = 12;\n\
             +export const currency = \"EUR\";\n\
             # repository api (1 file, +8 -1)\n\
             diff --git a/api/src/routes/price.rs b/api/src/routes/price.rs\n\
             @@ -10,2 +10,9 @@\n-    10\n+    12\n",
    "verb": "merge?", "class": "merge", "target": "merge call",
    "answers": ["yes", "no", "decline"]}))]);
  check("merge-repos", &mut app);
}

#[test]
fn the_effort_meter() {
  let mut app = session(true);
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  assert!(app.click("status:effort"));
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  // The pointer rests on "xhigh".
  app.interaction.hovered_action = Some("effort-set:xhigh".into());
  check("effort", &mut app);
}

#[test]
fn the_mode_picker() {
  let mut app = session(true);
  app.pump(transcript_lines().into_iter().take(10));
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  assert!(app.click("status:mode"));
  app.model.mode_move(1);
  check("modes", &mut app);
}

/// What the glue does for session `id` of `app`: chook runs in `dir`
/// and answered `initialize`.
fn start_engine(app: &mut App, id: u64, dir: &Path) {
  app.session_started(id, &chook_gui::projects::Launch::folder(dir));
  app.take_outbox_of(id);
  app.pump_session(id, [init(true), started()]);
  app.take_outbox_of(id);
}

#[test]
fn two_sessions_in_tabs() {
  // The first tab at work on calc; a second on the website asks a
  // question while it is not on show.
  let mut app = session(true);
  app.pump(transcript_lines());
  app.toasts.animate = false;
  app.new_tab();
  let second = app.session_id();
  start_engine(&mut app, second, Path::new("/home/me/website"));
  app.switch_session(0);
  app.pump_session(second, [approval()]);
  check("tabs", &mut app);
}

#[test]
fn a_new_tab() {
  let mut app = session(true);
  app.recent = vec![
    PathBuf::from("/home/me/projects/website"),
    PathBuf::from("/home/me/notes"),
  ];
  app.new_tab();
  check("new-tab", &mut app);
}

#[test]
fn the_app_menu_and_a_sidebar_entry() {
  let mut app = session(true);
  app.pump([event(json!({"type": "helper_update", "name": "docs",
      "workspace": "calc-docs", "state": "done",
      "text": "calc-docs finished · 2 files changed"}))]);
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  app.settle();
  // The pointer on the helper's entry brings out its actions.
  let entry = find(&app, "side:1").expect("the helper's entry");
  app.pointer_move(entry);
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  fixed_build(&mut app);
  assert!(app.click("app-menu"));
  check("app-menu", &mut app);
}

/// The box (x0, y0, x1, y1) of the pixels in `r` that differ from the
/// colour at its corner (the button's fill).
fn ink(
  img: &image::RgbaImage,
  r: (u32, u32, u32, u32),
) -> (f32, f32, f32, f32) {
  let fill = *img.get_pixel(r.0 + 4, r.1 + r.3 / 2);
  let far = |p: &image::Rgba<u8>| {
    (0..3)
      .map(|i| (p[i] as i32 - fill[i] as i32).abs())
      .max()
      .unwrap_or(0)
      > 90
  };
  let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
  // Inside the button's corners, clear of its border.
  for y in r.1 + 3..r.1 + r.3 - 3 {
    for x in r.0 + 3..r.0 + r.2 - 3 {
      if far(img.get_pixel(x, y)) {
        x0 = x0.min(x);
        y0 = y0.min(y);
        x1 = x1.max(x + 1);
        y1 = y1.max(y + 1);
      }
    }
  }
  assert!(x1 > x0, "no icon in {r:?}");
  (x0 as f32, y0 as f32, x1 as f32, y1 as f32)
}

/// Asserts that the icon in the button at `b` is centred to within a
/// pixel.
fn assert_centred(
  what: &str,
  img: &image::RgbaImage,
  b: gloomy_core::WidgetBounds,
) {
  let r = (b.x as u32, b.y as u32, b.width as u32, b.height as u32);
  let (x0, y0, x1, y1) = ink(img, r);
  let dx = (x0 + x1) * 0.5 - (b.x + b.width * 0.5);
  let dy = (y0 + y1) * 0.5 - (b.y + b.height * 0.5);
  assert!(
    dx.abs() <= 1.0 && dy.abs() <= 1.0,
    "{what}: the icon is off centre by ({dx:+.1}, {dy:+.1})"
  );
}

#[test]
fn icons_sit_in_the_middle_of_their_buttons() {
  use gloomy_core::text_area::absolute_bounds;
  let mut app = session(true);
  app.settings.sidebar = true;
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  let Some(img) = render("icon-centring", &mut app) else {
    return;
  };
  let send = absolute_bounds(&app.ui, &app.interaction, "send-stop").unwrap();
  assert_centred("send", &img, send);
  for action in ["models", "sessions", "new", "sidebar:toggle", "app-menu"] {
    let id = format!("hdr:{action}");
    let b = absolute_bounds(&app.ui, &app.interaction, &id).unwrap();
    assert_centred(action, &img, b);
  }
  // Stop, while a turn runs.
  app.pump([event(json!({"type": "user_message", "text": "q"}))]);
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  let img = render("icon-centring", &mut app).unwrap();
  assert_centred("stop", &img, send);
}

// Attachments.

/// A small picture made in code: a gradient with a circle.
fn picture_png(w: u32, h: u32) -> Vec<u8> {
  let img = image::RgbImage::from_fn(w, h, |x, y| {
    let (cx, cy) = (w as f32 * 0.6, h as f32 * 0.45);
    let d = ((x as f32 - cx).powi(2) + (y as f32 - cy).powi(2)).sqrt();
    if d < h as f32 * 0.25 {
      image::Rgb([240, 200, 60])
    } else {
      image::Rgb([
        (40 + x * 120 / w) as u8,
        (60 + y * 100 / h) as u8,
        (140 + (x + y) * 60 / (w + h)) as u8,
      ])
    }
  });
  let mut out = std::io::Cursor::new(Vec::new());
  image::DynamicImage::ImageRgb8(img)
    .write_to(&mut out, image::ImageFormat::Png)
    .unwrap();
  out.into_inner()
}

/// A question with a picture and a text file, a `read_file` of an
/// image, and two files waiting in the composer.
fn with_attachments() -> App {
  let mut app = session(true);
  let thumb = chook_gui::attach::encode(&picture_png(256, 144));
  let full = chook_gui::attach::encode(&picture_png(1280, 720));
  let logo = chook_gui::attach::encode(&picture_png(96, 96));
  app.pump([
    event(json!({"type": "user_message",
      "text": "The chart in the screenshot looks wrong; the notes say why.",
      "attachments": [
        {"name": "screenshot.png", "kind": "image", "media_type": "image/png",
         "size": 412000, "width": 1280, "height": 720, "tokens": 1190,
         "thumbnail": thumb, "data": full},
        {"name": "notes.md", "kind": "text", "media_type": "text/plain",
         "size": 2100, "lines": 48, "tokens": 540}]})),
    event(json!({"type": "request_started", "model": "claude-opus"})),
    event(json!({"type": "request_finished", "interrupted": false})),
    event(json!({"type": "tools_started", "count": 1})),
    event(json!({"type": "tool_started", "id": "t1", "tool": "read",
                 "label": "reading assets/logo.png"})),
    event(
      json!({"type": "tool_finished", "id": "t1", "outcome": "done",
                 "title": "read assets/logo.png", "detail": "image 96×96"}),
    ),
    event(
      json!({"type": "tool_attachments", "id": "t1", "attachments": [
      {"name": "logo.png", "kind": "image", "media_type": "image/png",
       "size": 5300, "width": 96, "height": 96, "tokens": 16,
       "thumbnail": logo}]}),
    ),
    event(json!({"type": "tools_finished"})),
    event(json!({"type": "request_started", "model": "claude-opus"})),
    event(json!({"type": "assistant_delta",
      "text": "The y axis starts at 40, not 0, so the bars look three times \
               as different as they are."})),
    event(json!({"type": "request_finished", "interrupted": false})),
    event(json!({"type": "turn_finished", "outcome": "answer",
      "model": "claude-opus", "usage": {"prompt_tokens": 2950,
      "completion_tokens": 31, "attachment_tokens": 1206,
      "elapsed_ms": 2100}, "interrupted": false, "added": true,
      "nothing": false, "retry": false, "max_rounds": 30})),
  ]);
  app.attach_bytes("pie.png", picture_png(800, 600));
  app.attach_bytes("report.csv", b"month,sales\njan,10\nfeb,12\n".to_vec());
  app.composer = "And this one?".into();
  app
}

#[test]
fn attachments_in_the_conversation_and_the_composer() {
  let mut app = with_attachments();
  check("attachments", &mut app);
}

#[test]
fn a_picture_opened_larger() {
  let mut app = with_attachments();
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  let id = app
    .shown()
    .items()
    .iter()
    .find(|i| matches!(i.entry, chook_gui::transcript::Entry::User { .. }))
    .map(|i| i.id)
    .unwrap();
  assert!(app.click(&format!("picture:{id}:0")));
  check("lightbox", &mut app);
}

#[test]
fn files_dragged_over_the_window() {
  let mut app = with_attachments();
  app.file_drop(gloomy_app::FileDrop::Hovered("/tmp/x.png".into()));
  check("drop", &mut app);
}

#[test]
fn the_larger_editor() {
  let mut app = session(true);
  app.attach_bytes("pie.png", picture_png(800, 600));
  app.composer = "# Review\n\nPlease look at:\n\n- the **chart** in the \
                  screenshot\n- the `sales` column\n\nand tell me what is \
                  off."
    .into();
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  assert!(app.click("editor:open"));
  check("editor", &mut app);
}

#[test]
fn a_model_that_does_not_see_images_asks() {
  let mut app = with_attachments();
  app.pump([event(
    json!({"type": "status_changed", "model": "gpt-oss-120b",
    "effort": "medium", "provider": "work", "mode": "ask", "tools": true,
    "busy": false, "helpers": []}),
  )]);
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  assert!(app.click("send"));
  assert!(app.confirm_blind);
  check("no-vision", &mut app);
}

fn document(
  id: &str,
  name: &str,
  scope: &str,
  pages: u32,
  vectors: bool,
) -> Value {
  json!({"id": id, "name": name, "format": "pdf", "size": 6073678,
         "pages": pages, "chunks": 795, "text_tokens": 418110,
         "headings": 357, "scope": scope, "scope_label": "calc",
         "vectors": vectors, "added": "2026-11-29T17:10:00+01:00",
         "in_conversation": scope == "conversation"})
}

/// A question about an indexed PDF, the model's searches with the pages
/// they found, a large file waiting in the composer, and the Documents
/// panel.
#[test]
fn documents() {
  let mut app = session(true);
  app.pump([
    event(json!({"type": "document_indexed",
      "document": document("d3fa2c1b0", "security-controls.pdf",
                           "conversation", 492, true)})),
    event(json!({"type": "user_message",
      "text": "After how many failed logons is an account locked?",
      "attachments": [
        {"name": "security-controls.pdf", "kind": "pdf",
         "media_type": "application/pdf", "size": 6073678, "pages": 492,
         "tokens": 660, "truncated": false,
         "document": {"id": "d3fa2c1b0", "chunks": 795,
                      "text_tokens": 418110}}]})),
    event(json!({"type": "request_started", "model": "claude-opus"})),
    event(json!({"type": "request_finished", "interrupted": false})),
    event(json!({"type": "tools_started", "count": 2})),
    event(json!({"type": "tool_started", "id": "t1",
                 "tool": "search_document",
                 "label": "search_document \"failed logon attempts\""})),
    event(
      json!({"type": "tool_finished", "id": "t1", "outcome": "done",
                 "title": "search_document \"failed logon attempts\"",
                 "detail": "5 passages: p. 66, p. 67, p. 68"}),
    ),
    event(json!({"type": "tool_started", "id": "t2",
                 "tool": "read_document",
                 "label": "read_document security-controls.pdf p. 66"})),
    event(
      json!({"type": "tool_finished", "id": "t2", "outcome": "done",
                 "title": "read_document security-controls.pdf p. 66",
                 "detail": "security-controls.pdf, passages 111-112 of 795"}),
    ),
    event(json!({"type": "tools_finished"})),
    event(json!({"type": "request_started", "model": "claude-opus"})),
    event(json!({"type": "assistant_delta",
      "text": "The document leaves the number to you: AC-7 asks to enforce \
               *a limit of [an organization-defined number] consecutive \
               invalid logon attempts* and then to lock the account or \
               delay the next prompt (p. 66, § AC-7)."})),
    event(json!({"type": "request_finished", "interrupted": false})),
    event(json!({"type": "turn_finished", "outcome": "answer",
      "model": "claude-opus", "usage": {"prompt_tokens": 4120,
      "completion_tokens": 64, "elapsed_ms": 3100}, "interrupted": false,
      "added": true, "nothing": false, "retry": false, "max_rounds": 30})),
  ]);
  app.attach_bytes(
    "handbook.md",
    "# Handbook\n\nA long paragraph of text.\n"
      .repeat(4000)
      .into_bytes(),
  );
  app.model.open_documents(Some("d3fa2c1b0"));
  let id = match app.outbox().pop().map(|r| r.id) {
    Some(chook_protocol::Id::Number(n)) => n,
    other => panic!("{other:?}"),
  };
  app.pump([line(json!({"jsonrpc": "2.0", "id": id, "result": {
    "documents": [
      document("d3fa2c1b0", "security-controls.pdf", "conversation", 492,
               true),
      document("d10ab22c3", "release-checklist.pdf", "project", 38, false),
      document("d77aa0f19", "style-guide.pdf", "global", 120, true)],
    "enabled": true, "meaning": true}}))]);
  check("documents", &mut app);
}

/// A session whose window is 71 % full, with models that know theirs.
fn with_context() -> App {
  let mut app = session(true);
  app.pump([event(
    json!({"type": "status_changed", "model": "claude-opus",
    "effort": "high", "provider": "work", "mode": "ask", "tools": true,
    "busy": false, "helpers": [], "session_cost": 0.042,
    "context": {"window": 1000000, "used": 712000, "reported": true,
                "auto_compact": true, "threshold": 0.8,
                "compactions": 1}}),
  )]);
  app
}

#[test]
fn the_context_meter_and_its_popover() {
  let mut app = with_context();
  app.pump(transcript_lines().into_iter().take(10));
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  assert!(app.click("status:context"));
  let out = app.outbox();
  assert_eq!(out.last().unwrap().method, "session/context");
  let id = match out.last().unwrap().id {
    chook_protocol::Id::Number(n) => n,
    _ => panic!(),
  };
  app.pump([line(json!({"jsonrpc": "2.0", "id": id, "result": {
    "model": "claude-opus", "window": 1000000, "used": 712000,
    "reported": true,
    "parts": [
      {"name": "system prompt", "tokens": 2100},
      {"name": "instructions", "tokens": 900},
      {"name": "memory index", "tokens": 1400},
      {"name": "tools", "tokens": 5200},
      {"name": "summary", "tokens": 1800},
      {"name": "messages", "tokens": 180000},
      {"name": "tool results", "tokens": 512000},
      {"name": "attachments", "tokens": 8400},
      {"name": "recalled", "tokens": 600}],
    "compactions": 1, "summary": "## Goals",
    "archived_messages": 84, "archived_passages": 412, "meaning": true,
    "auto_compact": true, "threshold": 0.8, "auto_recall": true}}))]);
  assert!(app.click("compact:now"));
  let out = app.outbox();
  assert_eq!(out.last().unwrap().method, "session/compact");
  let id = match out.last().unwrap().id {
    chook_protocol::Id::Number(n) => n,
    _ => panic!(),
  };
  // It ran; the line says what it did.
  app.pump([line(json!({"jsonrpc": "2.0", "id": id, "result": {
    "reason": "manual", "tokens_before": 712000, "tokens_after": 41000,
    "summarized": 84, "elided": 6, "at": 90, "archived": 412,
    "summary": "## Goals"}}))]);
  app.outbox();
  check("context", &mut app);
}

#[test]
fn a_conversation_summarized_here() {
  let mut app = with_context();
  app.pump([event(json!({"type": "session_started", "id": "c1",
    "title": "Release notes", "resumed": true, "messages": 6,
    "notes": ["continuing “Release notes” · 6 earlier messages"]}))]);
  app.outbox();
  app.pump([line(json!({"jsonrpc": "2.0", "id": 4, "result": {
    "id": "c1", "title": "Release notes", "messages": [
      {"role": "user", "text": "Collect the changes since 0.3 for the \
                               release notes."},
      {"role": "assistant", "text": "", "tool_calls": [{"id": "a",
        "name": "read_file", "title": "read CHANGELOG.md"}]},
      {"role": "tool", "text": "412 lines", "tool_call_id": "a",
       "elided": true},
      {"role": "assistant", "text": "There are 23 changes since 0.3."},
      {"role": "user", "text": "Which port did we settle on for staging?",
       "recalled": [2]},
      {"role": "assistant", "text": "**5433**, as decided at the start."}],
    "compactions": [{"at": 4, "reason": "auto",
      "created": "2026-11-29T10:00:00+01:00",
      "tokens_before": 712000, "tokens_after": 41000,
      "summary": "## Goals\n- write the release notes for 0.4\n\n\
                  ## Decisions\n- staging uses port **5433**\n\n\
                  ## Open tasks\n- group the 23 changes by area"}]}}))]);
  let id = app
    .shown()
    .items()
    .iter()
    .find(|i| matches!(i.entry, chook_gui::transcript::Entry::Summary { .. }))
    .map(|i| i.id)
    .expect("a divider");
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  assert!(app.click(&format!("summary:{id}")));
  check("summarized", &mut app);
}

#[test]
fn the_model_picker_with_context_windows() {
  let mut app = session(true);
  app.model.models = serde_json::from_value(json!([
    {"id": "gemini-flash", "tier": "light", "levels": ["low", "high"],
     "price": {"input": 0.3, "output": 2.5}, "vision": true,
     "context": 1048576, "current": false},
    {"id": "gpt-oss-120b", "tier": "standard",
     "levels": ["low", "medium", "high"],
     "price": {"input": 0.15, "output": 0.6}, "vision": false,
     "context": 131072, "current": false},
    {"id": "claude-opus", "tier": "frontier",
     "levels": ["low", "medium", "high", "xhigh", "max"],
     "start_level": "high", "price": {"input": 5.0, "output": 25.0},
     "vision": true, "context": 1000000, "current": true},
    {"id": "local-model", "levels": [], "current": false}
  ]))
  .unwrap();
  app.model.open_models();
  app.outbox();
  if let Some(Dialog::Models(p)) = &mut app.model.dialog {
    p.loading = false;
  }
  check("models-context", &mut app);
}

/// A refactor that moved, changed and deleted files, then a question
/// about it; the first question offers to undo its changes.
fn refactored() -> App {
  let mut app = session(true);
  app.pump([
    event(json!({"type": "user_message",
                 "text": "Rename `util` to `helpers` and drop NOTES.md"})),
    event(json!({"type": "request_started", "model": "claude-opus"})),
    event(json!({"type": "tool_started", "id": "t1", "tool": "move_file",
                 "label": "preparing to move src/util.rs",
                 "step": false})),
    event(json!({"type": "tool_cleared", "id": "t1"})),
    event(json!({"type": "change_shown",
                 "title": "move_file src/util.rs → src/helpers.rs",
                 "summary": "Move src/util.rs to src/helpers.rs",
                 "diff": "rename from src/util.rs\nrename to src/helpers.rs\n"})),
    event(json!({"type": "change_shown", "title": "delete_file NOTES.md",
                 "summary": "Delete NOTES.md (2 lines)",
                 "diff": "--- a/NOTES.md\n+++ /dev/null\n@@ -1,2 +0,0 @@\n\
                          -# Notes\n-remove me\n"})),
    event(json!({"type": "request_finished", "interrupted": false})),
    event(json!({"type": "assistant_delta",
                 "text": "Renamed the module and deleted `NOTES.md`."})),
    event(json!({"type": "request_finished", "interrupted": false})),
    event(json!({"type": "checkpoint_recorded", "turn": 0,
                 "files": ["src/util.rs", "src/helpers.rs", "src/lib.rs",
                           "NOTES.md"]})),
    event(json!({"type": "turn_finished", "outcome": "answer",
                 "model": "claude-opus", "usage": {"elapsed_ms": 4100},
                 "budget": {}, "interrupted": false, "added": true,
                 "nothing": false, "retry": false, "max_rounds": 30})),
  ]);
  app
}

#[test]
fn a_question_whose_changes_can_be_undone() {
  let mut app = refactored();
  check("undo-changes", &mut app);
}

#[test]
fn the_rewind_dialog() {
  let mut app = refactored();
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  assert!(app.click("undo:0"));
  app.outbox();
  app.pump([line(json!({"jsonrpc": "2.0", "id": 4, "result": {
    "turns": [
      {"turn": 0, "number": 1,
       "question": "Rename `util` to `helpers` and drop NOTES.md",
       "files": [
         {"path": "src/util.rs", "change": "deleted",
          "note": "moved to src/helpers.rs"},
         {"path": "src/helpers.rs", "change": "created",
          "note": "moved from src/util.rs"},
         {"path": "src/lib.rs", "change": "modified"},
         {"path": "NOTES.md", "change": "deleted"}],
       "merges": [], "unrecorded": []},
      {"turn": 7, "number": 2, "question": "Does anything still use util?",
       "files": [], "merges": [], "unrecorded": []}],
    "bytes": 2100, "limit": 268435456}}))]);
  app.outbox();
  app.pump([line(json!({"jsonrpc": "2.0", "id": 5, "result": {
    "turn": 0, "dry_run": true, "applied": false,
    "files": [
      {"path": "src/util.rs", "action": "recreate", "outcome": "done"},
      {"path": "src/helpers.rs", "action": "remove", "outcome": "done"},
      {"path": "src/lib.rs", "action": "restore", "outcome": "conflict",
       "detail": "changed by something else since"},
      {"path": "NOTES.md", "action": "recreate", "outcome": "done"}],
    "conflicts": 1, "conversation": false, "messages": 9}}))]);
  check("rewind", &mut app);
}

/// A session with a server of the user's that is ready, a project's
/// that waits for approval (from `mcp/list`, which the session's note
/// about it asks for), and one that failed (from its event).
fn with_mcp() -> App {
  let mut app = session(false);
  app.pump([event(json!({"type": "session_started", "resumed": false,
    "messages": 0, "notes": ["the project's .mcp.json has 1 MCP server \
      that does not run until you approve it: db (/mcp)"]}))]);
  let id = app
    .outbox()
    .iter()
    .find(|r| r.method == "mcp/list")
    .map(|r| r.id.clone())
    .expect("mcp/list");
  app.pump([line(json!({"jsonrpc": "2.0", "id": id, "result": {
    "servers": [
      {"name": "github", "origin": "user", "transport": "stdio",
       "command": "npx -y @modelcontextprotocol/server-github",
       "state": "ready", "detail": "github-mcp-server 0.6.2",
       "confinement": "Landlock (ABI 7): its program, toolchains and \
                       caches; no access to the project; network allowed",
       "protocol": "2026-07-28", "enabled": true, "approved": true,
       "tools": [{"name": "get_issue", "model_name": "mcp__github__get_issue",
                  "description": "Get an issue", "read_only": true}],
       "resources": 0, "prompts": []},
      {"name": "db", "origin": "project", "transport": "stdio",
       "command": "uvx mcp-server-sqlite --db-path data/app.db",
       "approval": "runs: uvx mcp-server-sqlite --db-path data/app.db\n\
                    environment: DB_TOKEN (from $DB_TOKEN)\nproject folder: \
                    read\ngets these of your environment variables: DB_TOKEN",
       "state": "needs_approval", "enabled": true, "approved": false,
       "tools": [], "resources": 0, "prompts": []}
    ], "problems": []}}))]);
  app.pump([event(json!({"type": "mcp_server", "name": "tracker",
    "origin": "user", "transport": "http",
    "command": "https://tracker.example.com/mcp", "state": "failed",
    "detail": "cannot reach it: connection refused", "enabled": true,
    "approved": true, "tools": [], "resources": 0, "prompts": []}))]);
  app.pump([event(json!({"type": "user_message",
    "text": "What does issue 42 of octo/calc say?"}))]);
  app.pump([event(json!({"type": "tool_started", "id": "t1",
      "tool": "mcp__github__get_issue", "label": "calling get_issue on github"})),
    event(json!({"type": "tool_finished", "id": "t1", "outcome": "done",
      "title": "github · get_issue {owner: \"octo\", repo: \"calc\", \
                issue_number: 42}",
      "detail": "#42: add() subtracts (+18 lines)",
      "tool": "mcp__github__get_issue"}))]);
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  app.settle();
  app
}

#[test]
fn mcp_servers_in_the_app_menu() {
  let mut app = with_mcp();
  assert_eq!(app.model.mcp.len(), 3);
  fixed_build(&mut app);
  assert!(app.click("app-menu"));
  check("mcp-menu", &mut app);
}

#[test]
fn approving_a_projects_mcp_server() {
  let mut app = with_mcp();
  app.outbox();
  assert!(app.click("mcp:approve:db"));
  assert!(
    matches!(app.model.dialog, Some(Dialog::ConfirmMcp(ref n)) if n == "db")
  );
  // Nothing is approved before the dialog's yes.
  assert!(!app.outbox().iter().any(|r| r.method == "mcp/approve"));
  check("mcp-approve", &mut app);
  assert!(app.click("mcpok:confirm"));
  let sent = app.outbox();
  let approve = sent
    .iter()
    .find(|r| r.method == "mcp/approve")
    .expect("sent");
  assert_eq!(approve.params["server"], "db");
}

/// A session whose custom commands are listed (asked for when `/` is
/// typed), with a hook's line in the conversation.
fn with_custom_commands() -> App {
  let mut app = session(false);
  app.pump([event(json!({"type": "user_message",
    "text": "Fix add() in src/calc.rs"}))]);
  app.pump([
    event(
      json!({"type": "tool_started", "id": "t1", "tool": "edit_file",
      "label": "editing src/calc.rs"}),
    ),
    event(
      json!({"type": "tool_finished", "id": "t1", "outcome": "done",
      "title": "edit src/calc.rs", "detail": "+1 -1", "tool": "edit_file"}),
    ),
    event(json!({"type": "tool_started", "id": "t2", "tool": "hook",
      "label": "hook rustfmt · PostToolUse"})),
    event(
      json!({"type": "tool_finished", "id": "t2", "outcome": "done",
      "title": "hook `rustfmt` (PostToolUse)", "detail": "ok · 0.2 s",
      "tool": "hook"}),
    ),
    event(json!({"type": "tool_started", "id": "t3", "tool": "hook",
      "label": "hook no-lock-files · PreToolUse"})),
    event(
      json!({"type": "tool_finished", "id": "t3", "outcome": "failed",
      "title": "hook `no-lock-files` (PreToolUse)",
      "detail": "refused: lock files are generated; change the manifest",
      "tool": "hook"}),
    ),
    event(json!({"type": "assistant_delta",
      "text": "Fixed: `add` adds now. The formatter ran over the file."})),
    event(json!({"type": "request_finished", "interrupted": false})),
    event(json!({"type": "turn_finished", "outcome": "answer",
      "model": "claude-opus", "usage": {"elapsed_ms": 900},
      "interrupted": false, "added": true, "nothing": false,
      "retry": false, "max_rounds": 30})),
  ]);
  app.model.want_custom();
  let id = app
    .outbox()
    .iter()
    .find(|r| r.method == "custom_commands/list")
    .map(|r| r.id.clone())
    .expect("custom_commands/list");
  app.pump([line(json!({"jsonrpc": "2.0", "id": id, "result": {
    "commands": [
      {"name": "release-notes", "description": "Draft the release notes \
        from the changelog", "argument_hint": "VERSION",
       "origin": "project", "path": "/p/.chook/commands/release-notes.md",
       "allowed_tools": ["Read"]},
      {"name": "review", "description": "Review a file for bugs and \
        unclear names", "argument_hint": "FILE [FOCUS]", "origin": "user",
       "path": "/c/commands/review.md", "allowed_tools": []},
      {"name": "fix-issue", "description": "Fix an issue by its number",
       "argument_hint": "NUMBER", "origin": "claude-project",
       "path": "/p/.claude/commands/fix-issue.md", "allowed_tools": []}
    ], "skills": [], "problems": []}}))]);
  app
}

/// The orchestrator at work: its task list with the helpers on their
/// steps, the helpers in the sidebar, and the tool lines of the helper
/// and team tools, each with its own icon.
fn orchestrating() -> App {
  let mut app = session(true);
  app.pump([
    event(json!({"type": "status_changed", "model": "claude-opus",
      "effort": "high", "provider": "work", "mode": "ask", "tools": true,
      "busy": true, "helpers": ["tests", "docs"],
      "budget": {"spend": 12.5, "max": 50.0}, "orchestrate": true})),
    event(json!({"type": "user_message",
                 "text": "Fix `add`, with tests and docs."})),
    event(json!({"type": "request_started", "model": "claude-opus"})),
    event(json!({"type": "tools_started", "count": 3})),
  ]);
  let lines = [
    (
      "t1",
      "update_tasks",
      "update tasks",
      "0/4 done · now: Read calc.rs",
    ),
    ("t2", "spawn_agent", "spawn_agent tests", "started tests"),
    (
      "t3",
      "message_agent",
      "sent helper tests more instructions",
      "sent",
    ),
    (
      "t4",
      "wait_agents",
      "waited for helpers",
      "docs asks a question",
    ),
    (
      "t5",
      "board_post",
      "posted #1 [decision] add stays i64",
      "#1",
    ),
    ("t6", "board_read", "read the board", "1 entry"),
    (
      "t7",
      "agent_diff",
      "looked at the changes of tests",
      "1 file",
    ),
  ];
  for (id, tool, title, detail) in lines {
    app.pump([
      event(json!({"type": "tool_started", "id": id, "tool": tool,
                   "label": title})),
      event(json!({"type": "tool_finished", "id": id, "outcome": "done",
                   "title": title, "detail": detail, "tool": tool})),
    ]);
  }
  app.pump([
    event(json!({"type": "helper_update", "name": "tests",
      "workspace": "calc-tests", "state": "running",
      "model": "gpt-oss-120b"})),
    event(json!({"type": "helper_update", "name": "docs",
      "workspace": "calc-docs", "state": "running",
      "model": "gpt-oss-120b"})),
    event(json!({"type": "tasks_updated", "tasks": [
      {"id": "1", "title": "Read calc.rs", "state": "done"},
      {"id": "2", "title": "Fix add()", "state": "done"},
      {"id": "3", "title": "Tests for add and sub", "state": "in_progress",
       "helper": "tests"},
      {"id": "4", "title": "Document the module", "state": "in_progress",
       "helper": "docs", "note": "waits for the answer on units"},
      {"id": "5", "title": "Review and merge", "state": "open"}
    ]})),
  ]);
  for (name, tool, label) in [
    ("tests", "ask_orchestrator", "asking the orchestrator"),
    ("docs", "report", "reporting progress"),
  ] {
    app.pump([event(json!({"type": "helper", "name": name,
      "workspace": format!("calc-{name}"), "event": {"type":
      "tool_started", "id": "h1", "tool": tool, "label": label}}))]);
  }
  app
}

#[test]
fn custom_commands_above_the_composer() {
  let mut app = with_custom_commands();
  app.composer = "/re".into();
  app.interaction.focused_id = Some("composer".into());
  let found: Vec<String> = app
    .model
    .slash_matches("/re")
    .into_iter()
    .map(|c| c.name)
    .collect();
  // The built-in commands the app runs, then the custom ones.
  assert_eq!(found, ["resume", "release-notes", "review"]);
  check("slash", &mut app);
  // A click puts the command in the composer for its arguments.
  assert!(app.click("slash:review"));
  assert_eq!(app.composer, "/review ");
}

#[test]
fn approving_a_projects_hook() {
  let mut app = session(false);
  app.pump([event(json!({"type": "session_started", "resumed": false,
    "messages": 0, "notes": ["the project has 1 hook that does not run \
      until you approve it: fmt (/hooks)"]}))]);
  let id = app
    .outbox()
    .iter()
    .find(|r| r.method == "hooks/list")
    .map(|r| r.id.clone())
    .expect("hooks/list");
  app.pump([line(json!({"jsonrpc": "2.0", "id": id, "result": {
    "hooks": [{"name": "fmt", "event": "PostToolUse",
      "matcher": "write|edit:**/*.rs", "run": "rustfmt {path}",
      "timeout_secs": 60, "fail_closed": false, "origin": "project",
      "source": "/home/me/calc/.chook/config.toml:1", "approved": false,
      "state": "needs_approval",
      "approval": "runs: rustfmt {path}\nwhen: PostToolUse matching \
        write|edit:**/*.rs\nin the command sandbox (the project, the \
        toolchains; the network as [run] network says), at most 60 s"}],
    "problems": []}}))]);
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  app.settle();
  // The app menu offers it; a click on the entry closes the menu.
  fixed_build(&mut app);
  assert!(app.click("app-menu"));
  let menu = app.menu.take().expect("the menu");
  assert!(
    menu.items.iter().any(|i| i.action == "hook:approve:fmt"),
    "the hook in the menu"
  );
  assert!(app.click("hook:approve:fmt"));
  assert!(!app.outbox().iter().any(|r| r.method == "hooks/approve"));
  check("hook-approve", &mut app);
  assert!(app.click("hookok:confirm"));
  let sent = app.outbox();
  let approve = sent
    .iter()
    .find(|r| r.method == "hooks/approve")
    .expect("sent");
  assert_eq!(approve.params["name"], "fmt");
}

#[test]
fn a_task_list_with_helpers_on_its_steps() {
  let mut app = orchestrating();
  check("tasks", &mut app);
}

#[test]
fn a_folded_task_list_and_orchestration_in_the_menu() {
  let mut app = orchestrating();
  app.tasks_collapsed = true;
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  app.settle();
  fixed_build(&mut app);
  assert!(app.click("app-menu"));
  check("tasks-menu", &mut app);
}

/// chook's settings as `chook config show --json` reports them: `work`
/// as the default with a key in the keyring when `keyed`, else no key
/// anywhere.
fn config_report(keyed: bool) -> chook_protocol::ConfigReport {
  let key = |available: bool, kind: &str, source: &str| {
    json!({"needed": true, "available": available, "kind": kind,
           "source": source,
           "note": if available { Value::Null } else { json!("not set") }})
  };
  let v = json!({
    "file": "/home/me/.config/chook/config.toml", "exists": true,
    "selected": if keyed { json!("work") } else { Value::Null },
    "selection_error": if keyed { Value::Null } else {
      json!("no provider has a key: set one up with chook --login")
    },
    "providers": [
      {"name": "work", "url": "https://llm.example.com/v1",
       "protocol": "openai", "configured": true, "default": keyed,
       "model": "big-model",
       "key": key(keyed, "keyring", "stored (keyring)")},
      {"name": "openai", "url": "https://api.openai.com/v1",
       "protocol": "openai", "builtin": true, "model": "gpt-6-luna",
       "key": key(keyed, "env", "$OPENAI_API_KEY")},
      {"name": "anthropic", "url": "https://api.anthropic.com",
       "protocol": "anthropic", "builtin": true,
       "model": "claude-opus-5-5",
       "key": key(false, "none", "$ANTHROPIC_API_KEY")},
      {"name": "gemini", "url": "https://generativelanguage.googleapis.com",
       "protocol": "openai", "builtin": true,
       "model": "gemini-flash-latest",
       "key": key(false, "none", "$GEMINI_API_KEY")},
      {"name": "ollama", "url": "http://localhost:11434/v1",
       "protocol": "openai", "builtin": true,
       "key": {"needed": false, "available": true, "kind": "none",
               "source": "no key needed"}}
    ],
    "settings": [
      {"key": "default", "kind": "text", "value": "work"},
      {"key": "effort", "kind": "choice", "value": "high",
       "choices": ["low", "medium", "high", "xhigh", "max"]},
      {"key": "permissions.mode", "kind": "choice", "default": "auto-edit"},
      {"key": "helpers.orchestrate", "kind": "bool", "default": "true"},
      {"key": "max_agents", "kind": "int", "default": "3"},
      {"key": "agent.max_rounds", "kind": "int", "default": "200"},
      {"key": "memory.enabled", "kind": "bool", "default": "true"},
      {"key": "memory.embeddings", "kind": "choice", "default": "local"},
      {"key": "web.enabled", "kind": "bool", "default": "true"},
      {"key": "web.search", "kind": "choice", "default": ""},
      {"key": "context.auto_compact", "kind": "bool", "default": "true"},
      {"key": "context.threshold", "kind": "float", "value": "0.75",
       "default": "0.8"},
      {"key": "context.history", "kind": "choice", "default": "off"},
      {"key": "updates.check", "kind": "bool", "default": "true"},
      {"key": "updates.apply", "kind": "bool", "value": "false",
       "default": "true"},
      {"key": "run.enabled", "kind": "bool", "default": "true"},
      {"key": "run.network", "kind": "choice", "value": "none",
       "default": "provider", "choices": ["none", "provider", "any"]},
      {"key": "run.network_commands", "kind": "list",
       "value": "[\"git clone*\", \"git fetch*\", \"git pull*\", \"npm install*\"]",
       "default": "[\"git clone*\", \"git fetch*\", \"git pull*\", \"git ls-remote*\", \"git submodule update*\"]"},
      {"key": "run.protect_git", "kind": "bool", "default": "true"},
      {"key": "run.timeout", "kind": "int", "default": "120"},
      {"key": "run.max_timeout", "kind": "int", "value": "1200",
       "default": "600"},
      {"key": "run.background", "kind": "int", "default": "4"}
    ]
  });
  serde_json::from_value(v).unwrap()
}

fn recent() -> Vec<PathBuf> {
  vec![
    PathBuf::from("/home/me/projects/calc"),
    PathBuf::from("/home/me/projects/website"),
    PathBuf::from("/home/me/notes"),
  ]
}

/// The start screen when no provider has a key yet: the hint leads to
/// Settings › Providers.
#[test]
fn the_start_screen_without_a_provider() {
  let mut app = App::choose(Vec2::new(W as f32, H as f32), recent());
  app.config.report = Some(config_report(false));
  check("start-no-provider", &mut app);
}

/// The folder dialog could not open: the start screen says why and the
/// path field takes over.
#[test]
fn the_start_screen_without_a_folder_dialog() {
  use chook_gui::picker::Picked;
  let mut app = App::choose(Vec2::new(W as f32, H as f32), recent());
  app.config.report = Some(config_report(true));
  assert!(app.click("open-folder"));
  let id = app.session_id();
  app.folder_picked(
    id,
    chook_gui::app::FolderPurpose::Open,
    Picked::Unavailable(
      "the system's file dialog cannot open here (Can't connect to a \
       portal: libdbus-1.so not found; zenity is not installed either)"
        .into(),
    ),
  );
  app.path_input = "~/projects/ca".into();
  check("start-no-dialog", &mut app);
}

fn settings_at(section: chook_gui::app::Section, keyed: bool) -> App {
  settings_sized(section, keyed, Vec2::new(W as f32, H as f32))
}

/// [`settings_at`] in a window of `size` logical pixels.
fn settings_sized(
  section: chook_gui::app::Section,
  keyed: bool,
  size: Vec2,
) -> App {
  let mut app = App::choose(size, recent());
  app.config.report = Some(config_report(keyed));
  app.open_settings(section);
  app.glue.clear();
  app.config.loading = false;
  app
}

/// Settings as a user with a gateway of their own sees them: `work`
/// (the default, a key file), Claude through the ant sign-in, `a1`
/// (no key, no model), `a2` (a key chook keeps), the built-in services
/// without keys; in a window of 1100 × 700.
fn users_settings() -> App {
  let key = |available: bool, kind: &str, source: &str| {
    json!({"needed": true, "available": available, "kind": kind,
           "source": source,
           "note": if available { Value::Null } else { json!("not set") }})
  };
  let mut providers = vec![json!({
    "name": "anthropic", "url": "https://api.anthropic.com",
    "protocol": "anthropic", "builtin": true, "configured": true,
    "model": "claude-opus-5-5",
    "key": key(true, "command",
               "`ant auth print-credentials --format key`")})];
  for (name, url, model) in [
    ("openai", "https://api.openai.com/v1", Some("gpt-6-luna")),
    ("gemini", "https://generativelanguage.googleapis.com", None),
    ("mistral", "https://api.mistral.ai/v1", None),
    ("deepseek", "https://api.deepseek.com", None),
    ("groq", "https://api.groq.com/openai/v1", None),
    ("xai", "https://api.x.ai/v1", None),
    ("openrouter", "https://openrouter.ai/api/v1", None),
    ("together", "https://api.together.ai/v1", None),
  ] {
    providers.push(json!({"name": name, "url": url, "protocol": "openai",
      "builtin": true, "model": model,
      "key": key(false, "none", "$KEY")}));
  }
  providers.push(json!({"name": "ollama",
    "url": "http://localhost:11434/v1", "protocol": "openai",
    "builtin": true,
    "key": {"needed": false, "available": true, "kind": "none",
            "source": "no key needed"}}));
  providers.push(json!({"name": "work", "url": "https://llm.example.com/v1",
    "protocol": "openai", "configured": true, "default": true,
    "model": "big-model",
    "key": key(true, "file", "~/keys/work.txt")}));
  providers.push(json!({"name": "a1", "url": "https://a1.example.net/v1",
    "protocol": "openai", "configured": true,
    "key": key(false, "none", "$KEY")}));
  providers.push(json!({"name": "a2", "url": "https://a2.example.net/v1",
    "protocol": "openai", "configured": true, "model": "m2",
    "key": key(true, "stored-file", "stored (file)")}));
  let mut report = config_report(true);
  report.selected = Some("work".into());
  report.providers = serde_json::from_value(json!(providers)).unwrap();
  let size = Vec2::new(1100.0, 700.0);
  let mut app = App::choose(size, recent());
  app.config.report = Some(report);
  app.open_settings(chook_gui::app::Section::Providers);
  app.glue.clear();
  app.config.loading = false;
  app
}

/// What `chook config check NAME --json` found, handed to the app.
fn checked(app: &mut App, name: &str, models: usize) {
  let models: Vec<String> = (0..models)
    .map(|i| format!("{name}-model-{i:02}"))
    .collect();
  let job = chook_gui::app::ConfigJob::Check(name.into());
  let answer = json!({"provider": name, "ok": true, "checked": true,
                      "models": models});
  app.config_done(job, Ok(answer.to_string()));
}

/// Settings › Providers: only the user's own providers, each with its
/// status in words and the default to click.
#[test]
fn settings_providers_list() {
  let mut app = users_settings();
  checked(&mut app, "work", 19);
  checked(&mut app, "anthropic", 6);
  check("settings-providers", &mut app);
}

/// Add a provider: the user's own server, or a service chook knows.
#[test]
fn settings_add_a_provider() {
  let mut app = users_settings();
  assert!(app.click("cfg-add"));
  check("settings-add-provider", &mut app);
}

/// The own server's form, filled in, with a key the server refused.
#[test]
fn settings_add_a_provider_with_a_rejected_key() {
  let mut app = users_settings();
  assert!(app.click("cfg-add"));
  assert!(app.click("cfg-add-own"));
  let report = chook_protocol::LoginReport {
    provider: "a3".into(),
    problem: Some(chook_protocol::LoginProblem {
      kind: "rejected".into(),
      detail: "HTTP 401: Invalid API key".into(),
    }),
    ..Default::default()
  };
  if let Some(f) = app.settings_view.as_mut().and_then(|v| v.login.as_mut()) {
    f.provider = "a3".into();
    f.url = "https://a3.example.net/v1".into();
    f.error = Some(chook_gui::app::login_problem(&report));
  }
  check("settings-add-provider-rejected", &mut app);
}

/// Claude picked in the chooser: its key, or the ant sign-in.
#[test]
fn settings_add_claude() {
  use chook_gui::app::Section;
  let mut app =
    settings_sized(Section::Providers, true, Vec2::new(1100.0, 700.0));
  assert!(app.click("cfg-add"));
  assert!(app.click("cfg-add-service:anthropic"));
  if let Some(f) = app.settings_view.as_mut().and_then(|v| v.login.as_mut()) {
    f.key = "sk-ant-not-a-real-key-0123456789".into();
  }
  check("settings-add-claude", &mut app);
}

/// What adding a server came to, under its new row: its model to
/// choose from the ones it listed, Done.
#[test]
fn settings_a_provider_added() {
  use chook_gui::app::Added;
  let mut app = users_settings();
  let mut report = app.config.report.clone().unwrap();
  report.providers.push(
    serde_json::from_value(json!({
      "name": "a3", "url": "https://a3.example.net/v1",
      "protocol": "openai", "configured": true,
      "key": {"needed": true, "available": true, "kind": "stored-file",
              "source": "stored (file)"}}))
    .unwrap(),
  );
  app.config.report = Some(report);
  checked(&mut app, "a3", 12);
  if let Some(v) = app.settings_view.as_mut() {
    v.added = Some(Added {
      provider: "a3".into(),
      new: true,
      checked: true,
      models: (0..12).map(|i| format!("model-{i:02}")).collect(),
      ..Added::default()
    });
    v.reveal = true;
  }
  check("settings-provider-added", &mut app);
}

/// Changing a provider under its row: its address and model (from the
/// models its last check listed), a new key.
#[test]
fn settings_change_a_provider() {
  let mut app = users_settings();
  let models = ["big-model", "big-model-mini", "small", "text-embedding-3"];
  let job = chook_gui::app::ConfigJob::Check("work".into());
  let answer = json!({"provider": "work", "ok": true, "checked": true,
                      "models": models});
  app.config_done(job, Ok(answer.to_string()));
  assert!(app.click("cfg-edit:work"));
  check("settings-edit-provider", &mut app);
}

/// Remove asks once, under the row.
#[test]
fn settings_remove_a_provider() {
  let mut app = users_settings();
  assert!(app.click("cfg-remove:a2"));
  check("settings-remove-provider", &mut app);
}

#[test]
fn settings_without_a_provider() {
  use chook_gui::app::Section;
  let mut app = settings_at(Section::Providers, false);
  check("settings-no-provider", &mut app);
}

#[test]
fn settings_model_defaults() {
  use chook_gui::app::Section;
  let mut app = settings_at(Section::Model, true);
  check("settings-model", &mut app);
}

#[test]
fn settings_appearance() {
  use chook_gui::app::Section;
  let mut app = settings_at(Section::Appearance, true);
  check("settings-appearance", &mut app);
}

/// The size rows from the keyboard: Tab rings the row that has the
/// keys, the arrows changed it.
#[test]
fn settings_sizes_from_the_keyboard() {
  use chook_gui::app::Section;
  let mut app = settings_at(Section::Appearance, true);
  let mut clip = gloomy_core::clipboard::MemoryClipboard::new();
  let key = |k| gloomy_core::input::InputEvent::key(k, Modifiers::NONE);
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  for k in [Key::Tab, Key::Tab, Key::Right, Key::Right] {
    app.input(&key(k), &mut clip);
  }
  assert_eq!(app.settings.code_size, 16.0);
  check("settings-sizes-keys", &mut app);
}

#[test]
fn settings_behaviour() {
  use chook_gui::app::Section;
  let mut app = settings_at(Section::Behaviour, true);
  check("settings-behaviour", &mut app);
}

#[test]
fn settings_commands() {
  use chook_gui::app::Section;
  let mut app = settings_at(Section::Commands, true);
  app.settings_view.as_mut().unwrap().netcmd_text = "cargo fetch".into();
  check("settings-commands", &mut app);
}

/// Karl's window: the compact splash in place of the full one.
#[test]
fn the_splash_in_a_low_window() {
  let mut app = crowded_session(1512.0, 611.0);
  check("splash-low", &mut app);
}

/// Settings › About as `chook version --json` filled it in: the app and
/// chook of the same release, the AppImage, a newer release found.
#[test]
fn settings_about() {
  use chook_gui::app::Section;
  let mut app = settings_at(Section::About, true);
  fixed_build(&mut app);
  app.about.loading = false;
  let report = json!({
    "version": "0.1.0",
    "build": {"commit": "abc1234", "date": "2026-11-30",
              "target": "x86_64-unknown-linux-gnu"},
    "protocol_version": 1,
    "install": {"kind": "appimage", "label": "the AppImage",
                "automatic": true},
    "update": {"check": true, "checked_at": "2026-12-01T08:00:00+00:00",
               "latest": "0.2.0",
               "url": "https://github.com/KRuskowski/chook/releases/tag/v0.2.0",
               "note": "It is downloaded and will be installed the next \
                        time you start chook (or now with `chook update`)."},
    "data_dir": "/home/me/.local/share/chook",
    "config_file": "/home/me/.config/chook/config.toml"
  });
  app.version_done(false, Ok(report.to_string()));
  check("settings-about", &mut app);
}

#[test]
fn settings_search() {
  use chook_gui::app::Section;
  let mut app = settings_at(Section::Behaviour, true);
  app.settings_view.as_mut().unwrap().query = "compact".into();
  check("settings-search", &mut app);
}

/// chook takes long to start on a busy computer: the time so far, and
/// the offer to keep waiting or cancel.
#[test]
fn a_slow_start() {
  let mut app =
    App::session(Vec2::new(W as f32, H as f32), Path::new("/home/me/shingle"));
  app.outbox();
  app.now_override = Some(1_800_000_000);
  app.model.started_at = Some(1_800_000_000 - 23);
  check("starting-slow", &mut app);
}

/// chook ended before it was ready: why, its last words, Try again and
/// its log.
#[test]
fn a_start_that_failed() {
  let mut app =
    App::session(Vec2::new(W as f32, H as f32), Path::new("/home/me/shingle"));
  app.outbox();
  app.toasts.animate = false;
  app.model.log_file = Some(PathBuf::from(
    "/home/me/.local/share/chook-gui/logs/chook-serve-1800000000-4242-0.log",
  ));
  app.pump([
    Incoming::Log("chook: reading config.toml".into()),
    Incoming::Log(
      "error: config file /home/me/.config/chook/config.toml: line 12, \
       in [web]: unknown field `serch`, expected one of `enabled`, \
       `search`, `searxng_url`"
        .into(),
    ),
    Incoming::Closed("chook serve ended: exit status: 1".into()),
  ]);
  check("start-failed", &mut app);
}

/// chook 0.2.7 ended because the default provider had no model: the
/// screen offers its models, "Use and remember", another provider, and
/// Open Settings.
#[test]
fn a_start_that_failed_for_want_of_a_model() {
  use chook_gui::app::ConfigJob;
  let mut app =
    App::session(Vec2::new(W as f32, H as f32), Path::new("/home/me/shingle"));
  app.outbox();
  app.toasts.animate = false;
  app.pump([
    Incoming::Log(
      "error: provider `gateway` has no default model; pass -m (see \
       `chook -l`)"
        .into(),
    ),
    Incoming::Closed("chook serve ended: exit code: 1".into()),
  ]);
  let key = json!({"needed": true, "available": true, "kind": "config",
                   "source": "config file"});
  let report = json!({
    "file": "/home/me/.config/chook/config.toml", "exists": true,
    "selected": "gateway",
    "providers": [
      {"name": "gateway", "url": "https://llm.example.com/v1",
       "protocol": "openai", "configured": true, "default": true,
       "key": key},
      {"name": "work", "url": "https://work.example.com/v1",
       "protocol": "openai", "configured": true, "model": "big",
       "key": key}],
    "settings": []});
  app.config_done(ConfigJob::Show, Ok(report.to_string()));
  // The models are asked for once the screen shows the fix.
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  let models = json!({"provider": "gateway", "ok": true, "listed": true,
    "models": [{"id": "claude-sonnet-5-5"}, {"id": "gemini-2.5-flash"},
               {"id": "gpt-5-mini"}, {"id": "llama-4-maverick"},
               {"id": "text-embedding-3-small"}]});
  app.provider_models_done("gateway".into(), Ok(models.to_string()));
  app.click("fix-model:gpt-5-mini");
  app.click("fix-others");
  check("start-no-model", &mut app);
}

// The splash in windows of every size: nothing of it may draw outside
// the conversation's area (over the composer, the status line, the
// sidebar or a side panel).

/// A session as Karl's was when the splash drew over the composer: a
/// project, a long line about the helpers, two notes, the instruction
/// files, the sidebar.
fn crowded_session(w: f32, h: f32) -> App {
  let mut app = App::session(Vec2::new(w, h), Path::new("/home/me/calc"));
  app.settings.sidebar = true;
  app.outbox();
  app.pump([
    line(json!({"jsonrpc": "2.0", "id": 1, "result": {
      "protocol_version": 1, "server_version": "0.1.0",
      "capabilities": {"approvals": true, "helpers": true,
                       "reasoning": true, "helper_approvals": true,
                       "documents": true},
      "models": [{"id": "gemini", "levels": [], "current": true}],
      "status": {"model": "gemini", "provider": "work", "mode": "auto-edit",
                 "tools": true, "busy": false, "helpers": []},
      "sandbox": {"project": "Calc", "root": "/home/me/projects/calc",
                  "locked": true, "lock": "Landlock fully enforced (ABI 7)",
                  "network": "network: TCP only to ports 443, 53",
                  "helpers": false,
                  "helpers_note": "the project folder is not the top of a \
                    git repository and holds none (helpers work in git \
                    clones of it)"},
      "fact": "Old chook saying: never merge on a full moon or a Friday."
    }})),
    event(json!({"type": "session_started", "resumed": false,
      "messages": 0,
      "notes": ["agent mode · project Calc · root ~/projects/calc · \
                 auto-edit · Landlock fully enforced (ABI 7) · network: \
                 TCP only to ports 443, 53 · commands: Landlock ABI 7, \
                 network: TCP only to ports 443, 53",
                "instructions: ~/.config/chook/CHOOK.md"]})),
    with_memory(),
  ]);
  app.outbox();
  app.pump([line(json!({"jsonrpc": "2.0", "id": 3, "result": {
    "workspaces": [], "repos": []}}))]);
  app
}

/// The widget with `id` in `w`, mutably.
fn by_id_mut<'a>(
  w: &'a mut gloomy_core::Widget,
  id: &str,
) -> Option<&'a mut gloomy_core::Widget> {
  if let gloomy_core::Widget::Container { id: Some(i), .. } = w
    && i == id
  {
    return Some(w);
  }
  if let gloomy_core::Widget::Container { children, .. } = w {
    for c in children {
      if let Some(found) = by_id_mut(c, id) {
        return Some(found);
      }
    }
  }
  None
}

/// Renders `tree` in a `w` × `h` window.
fn render_tree(
  tree: &mut gloomy_core::Widget,
  app: &App,
  w: u32,
  h: u32,
) -> Option<image::RgbaImage> {
  let _gpu = gpu();
  gloomy_core::fonts::set_system_fallback(false);
  let mut r = match HeadlessRenderer::new(HeadlessConfig {
    width: w,
    height: h,
    force_fallback_adapter: true,
    ..Default::default()
  }) {
    Ok(r) => r,
    Err(e) => {
      let required =
        adapter_required(std::env::var_os(REQUIRE_ADAPTER).as_deref());
      no_adapter("splash-sizes", &e, required);
      return None;
    }
  };
  Some(
    r.render_with_overlay(tree, None, Some(&app.interaction), None)
      .expect("render"),
  )
}

/// Pixels outside the conversation's area that may differ (see below).
const STRAY_PIXELS: usize = 24;

/// Renders `app` in a `w` × `h` window twice: as it is, and with the
/// conversation's area emptied. Outside that area the two must be the
/// same, pixel for pixel: whatever differs was drawn by the splash
/// where it does not belong. The renders go to `CHOOK_GUI_DUMP` (a
/// folder), when set, to be looked at.
fn nothing_outside_the_conversation(name: &str, app: &mut App, w: u32, h: u32) {
  use gloomy_core::text_area::absolute_bounds;
  app.frame(Vec2::new(w as f32, h as f32), 0.0);
  app.settle();
  let body = absolute_bounds(&app.ui, &app.interaction, "transcript-body")
    .expect("the conversation's area");
  let mut full = app.ui.clone();
  let Some(shown) = render_tree(&mut full, app, w, h) else {
    return;
  };
  let mut empty = app.ui.clone();
  if let Some(gloomy_core::Widget::Container { children, .. }) =
    by_id_mut(&mut empty, "transcript-body")
  {
    children.clear();
  }
  let bare = render_tree(&mut empty, app, w, h).unwrap();
  if let Some(dir) = std::env::var_os("CHOOK_GUI_DUMP") {
    let dir = PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    shown.save(dir.join(format!("{name}.png"))).unwrap();
  }
  // The area, a pixel wider for the edges' smoothing.
  let inside = |x: u32, y: u32| {
    let (x, y) = (x as f32, y as f32);
    x >= body.x - 1.0
      && x <= body.x + body.width + 1.0
      && y >= body.y - 1.0
      && y <= body.y + body.height + 1.0
  };
  let mut stray = Vec::new();
  for (x, y, p) in shown.enumerate_pixels() {
    if inside(x, y) {
      continue;
    }
    let q = bare.get_pixel(x, y);
    let far = (0..3).any(|i| (p[i] as i32 - q[i] as i32).abs() > 24);
    if far {
      stray.push((x, y));
    }
  }
  // A few pixels of text elsewhere come out a little different when the
  // glyph atlas holds other text (a render of the same tree twice is the
  // same); a stray button or line of text is hundreds.
  assert!(
    stray.len() <= STRAY_PIXELS,
    "{name}: {} pixels drawn outside the conversation's area \
     ({body:?}), first at {:?}",
    stray.len(),
    stray.first()
  );
  // And the composer and the status line are below the area.
  let composer =
    absolute_bounds(&app.ui, &app.interaction, "composer").unwrap();
  assert!(composer.y >= body.y + body.height, "{name}: {composer:?}");
}

#[test]
fn the_splash_stays_in_its_area_at_every_size() {
  for (w, h) in [(1512, 611), (1100, 700), (900, 500), (1920, 1080)] {
    let mut app = crowded_session(w as f32, h as f32);
    nothing_outside_the_conversation(
      &format!("splash-{w}x{h}"),
      &mut app,
      w,
      h,
    );
  }
  // With the Instructions panel beside it.
  let mut app = crowded_session(1100.0, 600.0);
  app.click("instructions");
  nothing_outside_the_conversation("splash-panel", &mut app, 1100, 600);
  // Too low even for the compact form, with the details open: it
  // scrolls, as far as its end and no further, and stays in its area.
  use gloomy_core::text_area::absolute_bounds;
  let (w, h) = (820u32, 400u32);
  let mut app = crowded_session(w as f32, h as f32);
  app.frame(Vec2::new(w as f32, h as f32), 0.0);
  assert!(app.click("splash:details"));
  app.frame(Vec2::new(w as f32, h as f32), 0.0);
  let area = absolute_bounds(&app.ui, &app.interaction, "splash").unwrap();
  let middle = Vec2::new(area.x + area.width / 2.0, area.y + 40.0);
  app.scroll(middle, 5000.0);
  app.frame(Vec2::new(w as f32, h as f32), 0.0);
  let end = app.interaction.scroll_offsets["splash"].y;
  assert!(end > 50.0, "it did not scroll: {end}");
  app.scroll(middle, 5000.0);
  assert_eq!(
    app.interaction.scroll_offsets["splash"].y, end,
    "past its end"
  );
  nothing_outside_the_conversation("splash-scrolled", &mut app, w, h);
  app.scroll(middle, -10000.0);
  assert_eq!(app.interaction.scroll_offsets["splash"].y, 0.0);
}

// The model picker with the sixteen models of a gateway.

fn gateway(w: f32, h: f32) -> App {
  let ids = [
    "gemini-2.5-flash",
    "gemini-2.5-pro",
    "gemini-2.5-flash-lite",
    "gemini-2.0-flash",
    "gemini-3-pro-preview",
    "gemini-embedding-001",
    "gemma-3-27b",
    "gemma-3-12b",
    "llama-3.3-70b",
    "llama-4-maverick",
    "gpt-oss-120b",
    "gpt-oss-20b",
    "mistral-small",
    "mistral-medium",
    "mistral-large",
    "claude-sonnet",
  ];
  let models: Vec<Value> = ids
    .iter()
    .enumerate()
    .map(|(i, id)| {
      json!({"id": id, "levels": if i % 3 == 0 { json!(["low", "high"]) }
                                 else { json!([]) },
             "vision": i % 2 == 0, "price": {"input": 0.1 + i as f64 * 0.2,
             "output": 0.4 + i as f64}, "current": *id == "gemini-2.5-flash"})
    })
    .collect();
  let mut app = App::session(Vec2::new(w, h), Path::new("/home/me/calc"));
  app.outbox();
  app.pump([
    line(json!({"jsonrpc": "2.0", "id": 1, "result": {
      "protocol_version": 1, "server_version": "0.1.0",
      "capabilities": {"approvals": true, "helpers": false,
                       "reasoning": true},
      "models": models,
      "status": {"model": "gemini-2.5-flash", "provider": "work",
                 "mode": "ask", "tools": true, "busy": false,
                 "helpers": []},
      "sandbox": {"root": "/home/me/projects/calc", "locked": true,
                  "lock": "Landlock fully enforced (ABI 7)",
                  "helpers": false}}})),
    started(),
  ]);
  app.outbox();
  app.model.open_models();
  app.outbox();
  if let Some(Dialog::Models(p)) = &mut app.model.dialog {
    p.loading = false;
  }
  app
}

#[test]
fn the_model_picker_in_a_low_window() {
  let mut app = gateway(1512.0, 611.0);
  check("models-low", &mut app);
}

#[test]
fn the_model_picker_in_a_tall_window() {
  let mut app = gateway(1920.0, 1080.0);
  check("models-tall", &mut app);
}

// The line above the message field while chook works: nothing in it may
// move sideways while the chick pecks.

/// Where ink starts in each run of columns of `img` within `r` (x, y,
/// w, h): the columns that differ from the background, grouped where
/// gaps of at least `gap` pixels part them.
fn ink_runs(
  img: &image::RgbaImage,
  r: (u32, u32, u32, u32),
  gap: u32,
) -> Vec<(u32, u32)> {
  let bg = *img.get_pixel(r.0 + 1, r.1 + 1);
  let inked = |x: u32| {
    (r.1..r.1 + r.3).any(|y| {
      let p = img.get_pixel(x, y);
      (0..3).any(|i| (p[i] as i32 - bg[i] as i32).abs() > 40)
    })
  };
  let mut runs: Vec<(u32, u32)> = Vec::new();
  let mut blank = gap;
  for x in r.0..r.0 + r.2 {
    if inked(x) {
      match runs.last_mut() {
        Some(last) if blank < gap => last.1 = x,
        _ => runs.push((x, x)),
      }
      blank = 0;
    } else {
      blank += 1;
    }
  }
  runs
}

#[test]
fn the_working_line_stands_still_while_the_chick_pecks() {
  use gloomy_core::text_area::absolute_bounds;
  let mut app = session(true);
  app.pump([event(json!({"type": "user_message", "text": "go"}))]);
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  app.settle();
  let mut lefts = Vec::new();
  let mut strip: Vec<image::RgbaImage> = Vec::new();
  // A peck and a half, a frame every 1/15 s.
  for _ in 0..18 {
    app.frame(Vec2::new(W as f32, H as f32), 1.0 / 15.0);
    let b = absolute_bounds(&app.ui, &app.interaction, "working-slot")
      .expect("the working line");
    let Some(img) = render("working", &mut app) else {
      return;
    };
    let r = (
      b.x as u32,
      b.y as u32,
      (b.width as u32).min(420),
      b.height as u32,
    );
    let runs = ink_runs(&img, r, 9);
    assert!(runs.len() >= 2, "chick and verb: {runs:?}");
    lefts.push((runs[0].0, runs[1].0));
    strip.push(image::imageops::crop_imm(&img, r.0, r.1, r.2, r.3).to_image());
  }
  if let Some(dir) = std::env::var_os("CHOOK_GUI_DUMP") {
    let (w, h) = (strip[0].width(), strip[0].height());
    let mut all = image::RgbaImage::new(w, h * strip.len() as u32);
    for (i, f) in strip.iter().enumerate() {
      image::imageops::replace(&mut all, f, 0, (i as u32 * h) as i64);
    }
    let dir = PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    all.save(dir.join("working-strip.png")).unwrap();
  }
  let first = lefts[0];
  assert!(
    lefts.iter().all(|l| *l == first),
    "the chick or the verb moved sideways: {lefts:?}"
  );
}

// The buttons left of the message field: their icons sit in the middle
// of the field's height, as the Send button's does.

#[test]
fn the_composers_buttons_are_centred_on_the_field() {
  use gloomy_core::text_area::absolute_bounds;
  for (w, h) in [(1512u32, 611u32), (900, 700)] {
    let mut app =
      App::session(Vec2::new(w as f32, h as f32), Path::new("/home/me/calc"));
    app.outbox();
    app.pump([init(true), started()]);
    app.outbox();
    app.frame(Vec2::new(w as f32, h as f32), 0.0);
    let Some(img) = render("composer-buttons", &mut app) else {
      return;
    };
    let field = absolute_bounds(&app.ui, &app.interaction, "composer").unwrap();
    let middle = field.y + field.height / 2.0;
    for action in ["attach:pick", "attach:screenshot", "editor:open"] {
      let at = (0..field.x as i32)
        .flat_map(|x| {
          (field.y as i32..(field.y + field.height) as i32).map(move |y| (x, y))
        })
        .map(|(x, y)| Vec2::new(x as f32, y as f32))
        .find(|p| app.hit(*p).as_deref() == Some(action))
        .unwrap_or_else(|| panic!("no {action} beside the field"));
      // The button's columns: those that report it on the field's
      // middle line.
      let xs: Vec<u32> = (0..field.x as u32)
        .filter(|x| {
          app.hit(Vec2::new(*x as f32, middle)).as_deref() == Some(action)
        })
        .collect();
      assert!(!xs.is_empty(), "{action} is not level with the field");
      let r = (
        xs[0],
        field.y as u32,
        (xs[xs.len() - 1] - xs[0] + 1).max(1),
        field.height as u32,
      );
      let (_, y0, _, y1) = ink(&img, r);
      let dy = (y0 + y1) * 0.5 - middle;
      assert!(
        dy.abs() <= 1.0,
        "{w}x{h} {action} at {at:?}: the icon is {dy:+.1} px off the \
         field's middle"
      );
    }
  }
}

/// A project's CHOOK.md as people write them: a comment for the people
/// who edit it, headings, a nested list, task boxes, a link, a quote, and
/// code blocks.
const PROJECT_INSTRUCTIONS: &str = concat!(
  "# calc\n",
  "\n",
  "<!-- chook reads this file at the start of every session in this\n",
  "     project. Keep it short: every line costs tokens. -->\n",
  "\n",
  "A small calculator library with a command line front end. Answer in \
   English, keep it short, and say what you changed and why, without a \
   summary at the end.\n",
  "\n",
  "## Build and test\n",
  "\n",
  "```sh\n",
  "cargo build --release\n",
  "cargo test --workspace   # all 42 tests, about 3 s\n",
  "```\n",
  "\n",
  "## Style\n",
  "\n",
  "- 2-space indents, 80 columns, see [the style guide](https://google.\
   github.io/styleguide/).\n",
  "  - Comments above the code, never at the end of a line.\n",
  "  - No `unwrap()` outside tests; `anyhow` in *src/main.rs*.\n",
  "- [x] Keep `CHANGELOG.md` up to date (plain language).\n",
  "- [ ] Ask before adding a dependency.\n",
  "\n",
  "> **Never** edit files in `generated/`: run `make gen` instead.\n",
  "\n",
  "```rust\n",
  "/// Adds two numbers.\n",
  "pub fn add(a: i64, b: i64) -> i64 {\n",
  "    a + b\n",
  "}\n",
  "```\n",
);

/// Sends `key` with `mods` to the focused field.
fn press(app: &mut App, key: gloomy_core::input::Key, mods: Modifiers) {
  let mut clip = gloomy_core::clipboard::MemoryClipboard::new();
  app.input(&gloomy_core::input::InputEvent::key(key, mods), &mut clip);
}

/// The Instructions panel's editor on a realistic CHOOK.md: Fira Code,
/// Markdown colours (the code blocks in their language), line numbers,
/// the line with the caret, indent guides of the nested list.
#[test]
fn an_instructions_file_in_the_editor() {
  let mut app = instructions("CHOOK.md", PROJECT_INSTRUCTIONS);
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  // The caret in the long paragraph (line 6, six rows down: the
  // comment above wraps), whose rows are all marked.
  press(&mut app, Key::Home, Modifiers::CTRL);
  for _ in 0..6 {
    press(&mut app, Key::Down, Modifiers::NONE);
  }
  press(&mut app, Key::End, Modifiers::NONE);
  check("instructions-editor", &mut app);
}

/// Ctrl+G with long lines not wrapped (the Wrap switch off): they run
/// on and the field scrolls sideways; the line numbers stay.
#[test]
fn the_larger_editor_without_wrapping() {
  let mut app = session(true);
  app.composer = PROJECT_INSTRUCTIONS.to_string();
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  assert!(app.click("editor:open"));
  assert!(app.click("editor-opt:wrap"));
  assert!(!app.settings.editor_wrap);
  assert!(app.settings_changed);
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  // To the end of the long line 6 and back: the field scrolls along.
  press(&mut app, Key::Home, Modifiers::CTRL);
  for _ in 0..5 {
    press(&mut app, Key::Down, Modifiers::NONE);
  }
  press(&mut app, Key::End, Modifiers::NONE);
  let scrolled = |app: &App| {
    app
      .interaction
      .text_edit(&editor_field(app))
      .map_or(0.0, |s| s.scroll_x)
  };
  assert!(scrolled(&app) > 100.0, "{}", scrolled(&app));
  press(&mut app, Key::Home, Modifiers::NONE);
  assert_eq!(scrolled(&app), 0.0);
  check("editor-long-lines", &mut app);
}

/// The text field of the editor's tab on show.
fn editor_field(app: &App) -> String {
  let tab = app.editor.as_ref().and_then(|e| e.tab()).expect("a tab");
  chook_gui::view::editor::field_id(tab.key)
}

/// Opens project file `path` in the editor with `text`, as chook reads
/// it.
fn open_file(app: &mut App, path: &str, text: &str) {
  app.open_in_editor(chook_gui::app::EditorDoc::file(path));
  let out = app.outbox();
  let r = out
    .iter()
    .rev()
    .find(|r| r.method == "files/read")
    .expect("files/read");
  let chook_protocol::Id::Number(id) = r.id.clone() else {
    panic!("a number id");
  };
  app.pump([line(json!({"jsonrpc": "2.0", "id": id, "result": {
    "path": path, "text": text, "revision": "r1", "size": text.len(),
    "crlf": false, "editable": true}}))]);
  app.frame(app.size, 0.0);
}

const CALC_RS: &str = concat!(
  "//! A small calculator: the four operations on whole numbers.\n",
  "\n",
  "use std::fmt;\n",
  "\n",
  "/// What went wrong.\n",
  "#[derive(Debug, Clone, PartialEq)]\n",
  "pub enum CalcError {\n",
  "  DivideByZero,\n",
  "  Overflow { op: char, a: i64, b: i64 },\n",
  "}\n",
  "\n",
  "impl fmt::Display for CalcError {\n",
  "  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {\n",
  "    match self {\n",
  "      CalcError::DivideByZero => write!(f, \"division by zero\"),\n",
  "      CalcError::Overflow { op, a, b } => {\n",
  "        write!(f, \"{a} {op} {b} does not fit in 64 bits\")\n",
  "      }\n",
  "    }\n",
  "  }\n",
  "}\n",
  "\n",
  "/// Adds two numbers.\n",
  "pub fn add(a: i64, b: i64) -> Result<i64, CalcError> {\n",
  "  a.checked_add(b).ok_or(CalcError::Overflow { op: '+', a, b })\n",
  "}\n",
  "\n",
  "/// Subtracts `b` from `a`.\n",
  "pub fn sub(a: i64, b: i64) -> Result<i64, CalcError> {\n",
  "  a.checked_sub(b).ok_or(CalcError::Overflow { op: '-', a, b })\n",
  "}\n",
  "\n",
  "/// Divides, refusing zero.\n",
  "pub fn div(a: i64, b: i64) -> Result<i64, CalcError> {\n",
  "  if b == 0 {\n",
  "    return Err(CalcError::DivideByZero);\n",
  "  }\n",
  "  Ok(a / b)\n",
  "}\n",
  "\n",
  "#[cfg(test)]\n",
  "mod tests {\n",
  "  use super::*;\n",
  "\n",
  "  #[test]\n",
  "  fn adds() {\n",
  "    assert_eq!(add(2, 3), Ok(5));\n",
  "  }\n",
  "}\n",
);

/// The conversation with a project file open beside it: its tab next
/// to the message's, the path, the find bar with the matches marked,
/// the bracket pair at the caret, the status bar.
fn editor_beside_the_conversation(size: Vec2) -> App {
  let mut app = session_at(size, true);
  app.pump(transcript_lines());
  app.pump([event(json!({"type": "request_finished",
                         "interrupted": false}))]);
  app.frame(size, 0.0);
  open_file(&mut app, "README.md", "# calc\n\nA calculator.\n");
  open_file(&mut app, "src/calc.rs", CALC_RS);
  // The caret on `{` of `impl fmt::Display for CalcError {`.
  press(&mut app, Key::Home, Modifiers::CTRL);
  for _ in 0..11 {
    press(&mut app, Key::Down, Modifiers::NONE);
  }
  press(&mut app, Key::End, Modifiers::NONE);
  press(&mut app, Key::Left, Modifiers::NONE);
  // A change not saved yet.
  app.frame(size, 0.0);
  let mut clip = gloomy_core::clipboard::MemoryClipboard::new();
  press(&mut app, Key::Character("f".into()), Modifiers::CTRL);
  app.frame(size, 0.0);
  for c in "CalcError".chars() {
    app.input(&gloomy_core::input::InputEvent::typed(c), &mut clip);
  }
  app.frame(size, 0.0);
  app
}

/// The editor beside the conversation, 1100 × 700.
#[test]
fn a_file_in_the_editor_beside_the_conversation() {
  let size = Vec2::new(1100.0, 700.0);
  let mut app = editor_beside_the_conversation(size);
  check("editor-split", &mut app);
}

/// The same at 1600 × 1000, with the bracket pair (the text has the
/// keys) and an unsaved change.
#[test]
fn a_file_in_the_editor_beside_the_conversation_wide() {
  let size = Vec2::new(1600.0, 1000.0);
  let mut app = editor_beside_the_conversation(size);
  press(&mut app, Key::Escape, Modifiers::NONE);
  let mut clip = gloomy_core::clipboard::MemoryClipboard::new();
  press(&mut app, Key::Home, Modifiers::CTRL);
  for c in "// Checked arithmetic.\n".chars() {
    let ev = if c == '\n' {
      gloomy_core::input::InputEvent::key(Key::Enter, Modifiers::NONE)
    } else {
      gloomy_core::input::InputEvent::typed(c)
    };
    app.input(&ev, &mut clip);
  }
  for _ in 0..12 {
    press(&mut app, Key::Down, Modifiers::NONE);
  }
  press(&mut app, Key::End, Modifiers::NONE);
  app.frame(size, 0.0);
  check("editor-split-wide", &mut app);
}

/// A Markdown file with its preview beside the text.
#[test]
fn a_markdown_file_with_its_preview() {
  let size = Vec2::new(1100.0, 700.0);
  let mut app = session_at(size, true);
  app.frame(size, 0.0);
  open_file(&mut app, "docs/CHOOK.md", PROJECT_INSTRUCTIONS);
  press(&mut app, Key::Character("p".into()), Modifiers::CTRL);
  app.frame(size, 0.0);
  check("editor-preview", &mut app);
}

/// Maximized (Ctrl+Shift+E) at 1600 × 1000, with the replace row.
#[test]
fn the_editor_maximized_with_find_and_replace() {
  let size = Vec2::new(1600.0, 1000.0);
  let mut app = editor_beside_the_conversation(size);
  press(
    &mut app,
    Key::Character("e".into()),
    Modifiers {
      ctrl: true,
      shift: true,
      ..Modifiers::NONE
    },
  );
  press(&mut app, Key::Character("h".into()), Modifiers::CTRL);
  app.frame(size, 0.0);
  let mut clip = gloomy_core::clipboard::MemoryClipboard::new();
  for c in "CalcErr".chars() {
    app.input(&gloomy_core::input::InputEvent::typed(c), &mut clip);
  }
  app.frame(size, 0.0);
  check("editor-maximized", &mut app);
}

// The whole window zoomed (Ctrl+= / Ctrl+-): the window keeps its
// W × H pixels, the app lays out in W / zoom × H / zoom logical pixels,
// and gloomy draws them larger.

/// The logical size of the W × H window at `zoom`.
fn zoomed(zoom: f32) -> Vec2 {
  Vec2::new(W as f32 / zoom, H as f32 / zoom)
}

#[test]
fn the_transcript_zoomed_to_80_and_150_percent() {
  for (zoom, name) in
    [(0.8, "zoom-80-transcript"), (1.5, "zoom-150-transcript")]
  {
    let mut app = transcript_app(zoomed(zoom));
    check_zoomed(name, &mut app, zoom);
  }
}

#[test]
fn settings_zoomed_to_80_and_150_percent() {
  use chook_gui::app::Section;
  for (zoom, name) in [(0.8, "zoom-80-settings"), (1.5, "zoom-150-settings")] {
    let mut app = settings_sized(Section::Appearance, true, zoomed(zoom));
    app.settings.zoom = (zoom * 100.0).round() as u32;
    check_zoomed(name, &mut app, zoom);
  }
}

#[test]
fn the_model_picker_zoomed_to_80_and_150_percent() {
  for (zoom, name) in [(0.8, "zoom-80-models"), (1.5, "zoom-150-models")] {
    let mut app = model_picker_at(zoomed(zoom));
    check_zoomed(name, &mut app, zoom);
  }
}

/// Larger code and conversation text in the transcript.
#[test]
fn the_transcript_with_larger_code_and_text() {
  let mut app = session(true);
  app.settings.code_size = 17.0;
  app.settings.conversation_size = 16.0;
  app.pump(transcript_lines());
  check("text-sizes", &mut app);
}

/// A point in logical pixels that reports `action` in a window of
/// `size`, searched on a grid.
fn find_in(app: &App, action: &str, size: Vec2) -> Option<Vec2> {
  (0..size.x as i32)
    .step_by(2)
    .flat_map(|x| (0..size.y as i32).step_by(2).map(move |y| (x, y)))
    .map(|(x, y)| Vec2::new(x as f32, y as f32))
    .find(|p| app.hit(*p).as_deref() == Some(action))
}

/// The pixels for which `set` holds that belong to a connected (4-way)
/// area of at least `min` such pixels.
fn connected_areas(
  w: u32,
  h: u32,
  set: impl Fn(u32, u32) -> bool,
  min: usize,
) -> Vec<(u32, u32)> {
  let mut seen = vec![false; (w * h) as usize];
  let mut kept = Vec::new();
  for y in 0..h {
    for x in 0..w {
      if seen[(y * w + x) as usize] || !set(x, y) {
        continue;
      }
      seen[(y * w + x) as usize] = true;
      let mut area = vec![(x, y)];
      let mut next = 0;
      while next < area.len() {
        let (cx, cy) = area[next];
        next += 1;
        let around = [
          (cx.wrapping_sub(1), cy),
          (cx + 1, cy),
          (cx, cy.wrapping_sub(1)),
          (cx, cy + 1),
        ];
        for (nx, ny) in around {
          if nx < w && ny < h && !seen[(ny * w + nx) as usize] && set(nx, ny) {
            seen[(ny * w + nx) as usize] = true;
            area.push((nx, ny));
          }
        }
      }
      if area.len() >= min {
        kept.extend(area);
      }
    }
  }
  kept
}

/// At 150 % a click lands on the button drawn under the pointer: the
/// pixels that change when the pointer rests on a button (its hover
/// colour), taken back to the app's logical pixels the way the window
/// reports the mouse, all hit that button.
#[test]
fn at_150_percent_a_click_lands_on_the_button_drawn_there() {
  let zoom = 1.5;
  let size = zoomed(zoom);
  let mut app = App::choose(size, recent());
  // Only the hover may change: no blinking caret, and no tooltip (the
  // wait for the renderer may last longer than its delay).
  app.interaction.caret.enabled = false;
  app.tooltips.delay = Duration::from_secs(3600);
  app.frame(size, 0.0);
  let action = "open-folder";
  let Some(plain) = render_zoomed("zoom-hit", &mut app, zoom) else {
    return;
  };
  let at = find_in(&app, action, size).expect("the button");
  app.pointer_move(at);
  let Some(hovered) = render_zoomed("zoom-hit", &mut app, zoom) else {
    return;
  };
  assert_eq!(plain.dimensions(), (W, H));
  let (w, h) = plain.dimensions();
  let differs = |x: u32, y: u32| {
    let (p, q) = (hovered.get_pixel(x, y), plain.get_pixel(x, y));
    (0..3).any(|i| p[i].abs_diff(q[i]) > 8)
  };
  // The software renderer may draw a few pixels of the same text a
  // little differently from one frame to the next: scattered specks,
  // not the hover. Only connected areas of changed pixels count.
  let hover = connected_areas(w, h, differs, 200);
  let mut changed = 0;
  let mut on_it = 0;
  for (x, y) in hover {
    changed += 1;
    let at = gloomy_app::physical_to_logical(
      x as f64 + 0.5,
      y as f64 + 0.5,
      1.0,
      zoom,
    );
    if app.hit(at).as_deref() == Some(action) {
      on_it += 1;
    }
  }
  // The button is about 150 × 36 logical pixels: thousands of pixels.
  assert!(changed > 2000, "the hover changed {changed} pixels");
  // Its anti-aliased rim may fall a fraction of a pixel outside.
  let share = on_it as f64 / changed as f64;
  assert!(share > 0.97, "{on_it} of {changed} pixels hit {action}");
}

/// A session whose status carries the sandbox: `commands` for its
/// commands' part.
fn sandboxed(lock: &str, commands: Value) -> App {
  let mut app = session(true);
  let status = json!({
    "type": "status_changed", "model": "claude-opus", "effort": "high", "provider": "work",
    "mode": "ask", "tools": true, "busy": false, "helpers": [],
    "budget": {"spend": 12.5, "max": 50.0}, "session_cost": 0.042,
    "folders": [{"name": "calc", "path": "/home/me/projects/calc",
                 "writable": true}],
    "sandbox": {
      "locked": true, "lock": lock,
      "network": "network: TCP only to ports 443, 53",
      "folders": [
        {"path": "/home/me/projects/calc", "writable": true,
         "kind": "project"},
        {"path": "/home/me/notes", "writable": false, "kind": "extra"}
      ],
      "commands": commands}});
  app.pump([event(status)]);
  app.pump(transcript_lines().into_iter().take(10));
  app.frame(Vec2::new(W as f32, H as f32), 0.0);
  app
}

/// The sandbox popover on Linux: the commands' network off but for the
/// listed commands, the keys on HTTPS.
#[test]
fn the_sandbox_popover() {
  let mut app = sandboxed(
    "Landlock fully enforced (ABI 7)",
    json!({
    "confined": true, "mechanism": "Landlock ABI 7",
    "layers": ["Landlock ABI 7", "seccomp filter", "user namespace"],
    "network": "listed", "network_text": "no network",
    "network_commands": ["git clone*", "git fetch*", "npm ci"],
    "network_live": true, "protect_git": true, "git_protected": true,
    "timeout_secs": 120, "max_timeout_secs": 600, "gaps": []}),
  );
  assert!(app.click("status:sandbox"));
  app.model.sandbox_move(1);
  check("sandbox", &mut app);
}

/// The popover where a project's file limits the network and Windows
/// cannot protect `.git`, with what does not hold there.
#[test]
fn the_sandbox_popover_with_limits() {
  let lock = "AppContainer fully enforced (profile chook.4120.9f3a)";
  let mut app = sandboxed(
    lock,
    json!({
    "confined": true, "mechanism": "AppContainer chook.run.4120.9f3a",
    "layers": ["AppContainer chook.run.4120.9f3a", "job object"],
    "network": "none", "network_text": "no network",
    "network_commands": [], "network_live": false,
    "network_max": "listed",
    "network_max_why": "C:\\src\\calc\\.chook\\config.toml sets [run] \
                        network = \"none\"",
    "protect_git": true, "git_protected": false,
    "protect_git_fixed": "Windows cannot make .git read only for commands",
    "timeout_secs": 60, "max_timeout_secs": 300,
    "gaps": [".git is not protected: Windows cannot make it read only for \
              commands", "commands cannot open NUL: `>nul` fails with \
              \"Access is denied\""]}),
  );
  assert!(app.click("status:sandbox"));
  check("sandbox-limits", &mut app);
}

// Titles far wider than their cards: a command, paths, a search, an MCP
// tool, a change and an approval. Each stays on one line inside its
// card, cut with an ellipsis.

const LONG_COMMAND: &str = "git log --oneline | head -3; ls .git/MERGE_HEAD \
  2>&1 | less; cargo test --workspace --locked --all-targets -- \
  --nocapture --test-threads=1 a_very_long_test_name_that_goes_on";

const LONG_PATH: &str = "crates/chook-core/src/tools/a/very/deep/folder/\
  that/goes/on/and/on/calc-engine-with-a-long-name.rs";

fn long_title_lines() -> Vec<Incoming> {
  let mut out = vec![event(json!({"type": "user_message",
    "text": "Merge the helpers' work and run the tests"}))];
  let tools = [
    (
      "t1",
      "read",
      format!("read {LONG_PATH} (lines 1-90)"),
      "90 lines".to_string(),
    ),
    (
      "t2",
      "search",
      "search `fn a_very_long_function_name_that_nobody_would_write(\
       argument: &SomeType)` in crates/chook-core/src"
        .to_string(),
      "3 matches in 2 files".to_string(),
    ),
    (
      "t3",
      "mcp__a_server_with_a_long_name__create_review_comment",
      "mcp__a_server_with_a_long_name__create_pull_request_review_comment"
        .to_string(),
      "created the comment".to_string(),
    ),
  ];
  for (id, tool, title, detail) in tools {
    out.push(event(
      json!({"type": "tool_started", "id": id, "tool": tool,
                          "label": "working"}),
    ));
    out.push(event(json!({"type": "tool_finished", "id": id,
                          "outcome": "done", "title": title,
                          "detail": detail, "tool": tool})));
  }
  out.extend([
    event(json!({"type": "tool_started", "id": "c1",
                 "tool": "run_command", "label": "running"})),
    event(json!({"type": "command_started", "id": 1,
                 "command": LONG_COMMAND, "cwd": ".", "tool_id": "c1"})),
    event(json!({"type": "command_output", "id": 1,
                 "text": "42fe742 Merge chook helper cpc-sdk\n59\n"})),
    event(json!({"type": "command_finished", "id": 1, "exit_code": 0,
                 "duration_ms": 1200, "output_bytes": 40,
                 "output_lines": 2})),
    event(
      json!({"type": "tool_finished", "id": "c1", "outcome": "done",
                 "title": format!("ran `{LONG_COMMAND}`")}),
    ),
    event(json!({"type": "change_shown",
      "title": format!("edit_file {LONG_PATH}"),
      "summary": format!("Edit {LONG_PATH} (+1 -1)"),
      "diff": format!("--- a/{LONG_PATH}\n+++ b/{LONG_PATH}\n@@ -1 +1 @@\n\
                       -a - b\n+a + b\n")})),
    event(json!({"type": "approval_requested", "id": 1,
      "title": format!("run_command `{LONG_COMMAND}`"),
      "summary": format!("Run {LONG_COMMAND}"),
      "diff": "", "verb": "run?", "class": "command", "target": "command",
      "answers": ["yes", "no"]})),
    event(json!({"type": "approval_resolved", "id": 1, "decision": "yes"})),
  ]);
  out
}

fn long_titles_at(size: Vec2) -> App {
  let mut app = session_at(size, false);
  app.pump(long_title_lines());
  app
}

#[test]
fn long_titles_cut_to_their_cards() {
  let mut app = long_titles_at(Vec2::new(1100.0, 700.0));
  check("long-titles", &mut app);
  let mut app = long_titles_at(Vec2::new(700.0, 700.0));
  check("long-titles-narrow", &mut app);
}

/// A box in window pixels: left, top, right, bottom.
type Edges = (f32, f32, f32, f32);

/// The transcript list's box and its cards' boxes, as laid out in
/// `app`.
fn list_cards(app: &App) -> (Edges, Vec<Edges>) {
  use gloomy_core::Widget;
  use gloomy_core::text_area::absolute_bounds;
  let id = chook_gui::view::LIST_ID;
  let b = absolute_bounds(&app.ui, &app.interaction, id).expect("the list");
  fn find<'a>(w: &'a Widget, id: &str) -> Option<&'a Widget> {
    match w {
      Widget::VirtualList { id: i, .. } if i == id => Some(w),
      Widget::Container { children, .. } => {
        children.iter().find_map(|c| find(c, id))
      }
      _ => None,
    }
  }
  let Some(Widget::VirtualList { items, state, .. }) = find(&app.ui, id) else {
    panic!("no list");
  };
  let cards = state
    .visible_range()
    .map(|i| {
      let c = items[i].bounds();
      (
        b.x + c.x,
        b.y + c.y,
        b.x + c.x + c.width,
        b.y + c.y + c.height,
      )
    })
    .collect();
  ((b.x, b.y, b.x + b.width, b.y + b.height), cards)
}

/// Renders the long titles in a window of `size` logical pixels zoomed
/// by `zoom`, and checks that nothing is drawn to the right of the
/// cards: between each card's right edge and the list's, every pixel
/// is the list's background. A title running past its card draws there
/// (the list clips it only at its own edge).
fn nothing_right_of_the_cards(size: Vec2, zoom: f32) {
  let mut app = long_titles_at(size);
  let name = format!("long-titles-{}x{}@{zoom}", size.x, size.y);
  let Some(image) = render_zoomed(&name, &mut app, zoom) else {
    return;
  };
  if let Some(dir) = std::env::var_os("CHOOK_GUI_DUMP") {
    let dir = PathBuf::from(dir);
    std::fs::create_dir_all(&dir).unwrap();
    image.save(dir.join(format!("{name}.png"))).unwrap();
  }
  let ((_, top, right, bottom), cards) = list_cards(&app);
  assert!(cards.len() >= 8, "{name}: {} cards", cards.len());
  let px = |x: f32, y: f32| {
    *image.get_pixel(
      ((x * zoom) as u32).min(image.width() - 1),
      ((y * zoom) as u32).min(image.height() - 1),
    )
  };
  // The background: the list's right edge at its top.
  let bg = px(right - 2.0, top + 2.0);
  let mut stray = Vec::new();
  for (_, ct, cr, cb) in cards {
    let (y0, y1) =
      ((ct.max(top) * zoom) as u32, (cb.min(bottom) * zoom) as u32);
    let (x0, x1) = (((cr - 1.0) * zoom).ceil() as u32, (right * zoom) as u32);
    for y in y0..y1.min(image.height()) {
      for x in x0..x1.min(image.width()) {
        let p = image.get_pixel(x, y);
        if (0..3).any(|i| (p[i] as i32 - bg[i] as i32).abs() > 24) {
          stray.push((x, y));
        }
      }
    }
  }
  assert!(
    stray.len() <= 4,
    "{name}: {} pixels drawn right of the cards, first at {:?}",
    stray.len(),
    stray.first()
  );
}

#[test]
fn nothing_draws_past_the_cards_at_any_width_or_zoom() {
  // Tall enough that the whole transcript shows (no scrollbar in the
  // list's gutter).
  nothing_right_of_the_cards(Vec2::new(700.0, 1000.0), 1.0);
  nothing_right_of_the_cards(Vec2::new(1100.0, 1000.0), 1.0);
  // 200 %: a window of 1100 pixels is 550 wide.
  nothing_right_of_the_cards(Vec2::new(550.0, 1000.0), 2.0);
  // 67 %: one of 1100 is 1642 wide.
  nothing_right_of_the_cards(Vec2::new(1642.0, 1000.0), 0.67);
}
