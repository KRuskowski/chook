//! Long titles in the transcript: commands, paths, searches, MCP tools,
//! web lookups, changes and approvals whose titles are far wider than
//! the card. At every width each one stays on one line inside its card,
//! cut with an ellipsis (paths in their middle, keeping the file name);
//! the whole title shows on hover and opens below the line on a click.

use super::*;
use gloomy_core::fonts::FontFace;
use gloomy_core::rich_text::{RichText, TextStyle};
use gloomy_core::text_area::absolute_bounds;
use gloomy_core::widget::TextAlign;
use serde_json::{Value, json};

fn line(v: Value) -> Incoming {
  Incoming::Line(v.to_string())
}

fn event(v: Value) -> Incoming {
  line(json!({"jsonrpc": "2.0", "method": "event", "params": v}))
}

const COMMAND: &str = "git log --oneline | head -3; ls .git/MERGE_HEAD 2>&1 \
  | less; cargo test --workspace --locked --all-targets -- --nocapture \
  --test-threads=1 a_very_long_test_name_that_goes_on_and_on";

const PATH: &str = "crates/chook-core/src/tools/a/very/deep/folder/that/goes/\
  on/and/on/calc-engine-with-a-long-name.rs";

const SEARCH: &str = "search `fn a_very_long_function_name_that_nobody_would_\
  write(argument: &SomeType, other: Option<String>)` in crates/chook-core/src";

const MCP: &str = "mcp__a_server_with_a_long_name__create_pull_request_review_\
  comment_with_a_long_name";

const TITLE: &str = "Ownership rules for parallel helpers: each helper edits \
  only its own area, nobody edits the bindings, and the changelog is \
  written once at the end";

fn size(w: f32) -> Vec2 {
  // Tall enough that every card is laid out at once.
  Vec2::new(w, 2400.0)
}

fn ready(w: f32) -> App {
  let mut app = App::session(size(w), Path::new("/p"));
  app.outbox();
  app.pump([
    line(json!({"jsonrpc": "2.0", "id": 1, "result": {
      "protocol_version": 1, "server_version": "0.1.0",
      "capabilities": {"approvals": true, "helpers": false,
                       "reasoning": false},
      "models": [{"id": "m", "levels": [], "current": true}],
      "status": {"model": "m", "provider": "p", "mode": "ask",
                 "tools": true, "busy": false, "helpers": []},
      "sandbox": {"root": "/p", "locked": true, "lock": "Landlock",
                  "helpers": false}}})),
    event(json!({"type": "session_started", "resumed": false,
                 "messages": 0, "title": TITLE})),
  ]);
  app.outbox();
  app
}

/// Every kind of line and card, with titles far too long for it.
fn long_titles(app: &mut App) {
  let finished = |id: &str, tool: &str, title: &str, detail: &str| {
    [
      event(json!({"type": "tool_started", "id": id, "tool": tool,
                   "label": format!("running {tool}")})),
      event(json!({"type": "tool_finished", "id": id, "outcome": "done",
                   "title": title, "detail": detail, "tool": tool})),
    ]
  };
  app.pump([event(json!({"type": "user_message", "text": "go"}))]);
  app.pump(finished(
    "t1",
    "read",
    &format!("read {PATH} (lines 1-90)"),
    "90 lines",
  ));
  app.pump(finished(
    "t2",
    "search",
    SEARCH,
    "3 matches in 2 files, in crates/chook-core/src/agent/commands.rs",
  ));
  app.pump(finished(
    "t3",
    MCP,
    MCP,
    "created the comment on the pull request",
  ));
  app.pump(finished(
    "t4",
    "spawn_agent",
    &format!("started helper docs: {TITLE}"),
    "",
  ));
  app.pump(finished(
    "t5",
    "web_fetch",
    "fetched https://en.wikipedia.org/wiki/A_page_with_a_very_long_title_\
     that_goes_on_and_on_and_on",
    "indexed",
  ));
  // A line still running, and a failed one.
  app.pump([event(json!({"type": "tool_started", "id": "t6",
    "tool": "list_files", "label": format!("listing {PATH}")}))]);
  app.pump([
    event(
      json!({"type": "tool_started", "id": "t7", "tool": "edit_file",
                 "label": "editing"}),
    ),
    event(
      json!({"type": "tool_finished", "id": "t7", "outcome": "failed",
                 "title": format!("edit_file {PATH}"),
                 "detail": "the text to replace was not found"}),
    ),
  ]);
  app.pump([
    event(json!({"type": "tool_started", "id": "c1",
                 "tool": "run_command", "label": "running"})),
    event(
      json!({"type": "command_started", "id": 1, "command": COMMAND,
                 "cwd": "crates/chook-core/src/tools/a/very/deep/folder",
                 "tool_id": "c1"}),
    ),
    event(json!({"type": "command_output", "id": 1,
                 "text": "42fe742 Merge\n59\n"})),
    event(json!({"type": "command_finished", "id": 1, "exit_code": 0,
                 "duration_ms": 1200, "output_bytes": 17,
                 "output_lines": 2})),
    event(
      json!({"type": "tool_finished", "id": "c1", "outcome": "done",
                 "title": format!("ran `{COMMAND}`")}),
    ),
  ]);
  app.pump([event(json!({"type": "change_shown",
    "title": format!("edit_file {PATH}"),
    "summary": format!("Edit {PATH} (+1 -1)"),
    "diff": "--- a\n+++ b\n@@ -1 +1 @@\n-a\n+b\n"}))]);
  let approval = |id: u64| {
    event(json!({"type": "approval_requested", "id": id,
      "title": format!("run_command `{COMMAND}`"),
      "summary": format!("Run {COMMAND} in {PATH}"),
      "diff": "", "verb": "run?", "class": "command",
      "target": "command", "answers": ["yes", "no"]}))
  };
  // One answered (a line), one waiting (the card).
  app.pump([approval(1)]);
  app.pump([event(json!({"type": "approval_resolved", "id": 1,
                         "decision": "yes"}))]);
  app.pump([approval(2)]);
}

fn titled(w: f32) -> App {
  let mut app = ready(w);
  long_titles(&mut app);
  app.frame(size(w), 0.0);
  app.settle();
  app
}

/// A rectangle in window pixels: left, top, right, bottom.
type Rect = (f32, f32, f32, f32);

/// How wide `text` (a label's text or markup) is drawn at `size`.
fn label_width(text: &str, size: f32, font: Option<&str>) -> f32 {
  if RichText::has_markup(text) {
    let style = TextStyle {
      font_size: Some(size),
      ..Default::default()
    };
    RichText::parse(text, style).width(size)
  } else {
    gloomy_core::fonts::measure(FontFace::from_name(font), size, text)
  }
}

/// Every text in `w` (whose parent's top-left is at `origin`) with the
/// box of the card it is in (the innermost container with a fill or a
/// border, else `card`): its text, its own box and the card's.
fn texts(
  w: &Widget,
  origin: Vec2,
  card: Rect,
  out: &mut Vec<(String, Rect, Rect)>,
) {
  match w {
    Widget::Container {
      bounds,
      style,
      children,
      ..
    } => {
      let at = origin + Vec2::new(bounds.x, bounds.y);
      let boxed =
        style.background.is_some_and(|c| c.3 > 0.0) || style.border.is_some();
      let card = if boxed {
        (at.x, at.y, at.x + bounds.width, at.y + bounds.height)
      } else {
        card
      };
      for c in children {
        texts(c, at, card, out);
      }
    }
    Widget::Label {
      text,
      x,
      y,
      width,
      height,
      size,
      font,
      text_align,
      ..
    } => {
      let tw = label_width(text, *size, font.as_deref());
      let left = origin.x
        + x
        + match text_align {
          TextAlign::Left => 0.0,
          TextAlign::Center => (width - tw) / 2.0,
          TextAlign::Right => width - tw,
        };
      let top = origin.y + y;
      out.push((text.clone(), (left, top, left + tw, top + height), card));
    }
    Widget::Markdown { source, bounds, .. } => {
      let at = origin + Vec2::new(bounds.x, bounds.y);
      out.push((
        source.clone(),
        (at.x, at.y, at.x + bounds.width, at.y + bounds.height),
        card,
      ));
    }
    _ => {}
  }
}

/// The texts of the transcript's cards, laid out in `app`.
fn card_texts(app: &App) -> Vec<(String, Rect, Rect)> {
  let list = absolute_bounds(&app.ui, &app.interaction, LIST_ID)
    .expect("the transcript");
  let mut out = Vec::new();
  let Some(Widget::VirtualList { items, state, .. }) =
    find_list(&app.ui, LIST_ID)
  else {
    panic!("no list");
  };
  let origin = Vec2::new(list.x, list.y);
  for i in state.visible_range() {
    let b = items[i].bounds();
    let item = (
      origin.x + b.x,
      origin.y + b.y,
      origin.x + b.x + b.width,
      origin.y + b.y + b.height,
    );
    texts(&items[i], origin, item, &mut out);
  }
  assert!(
    state.visible_range().len() == items.len(),
    "not every card is on show: {:?} of {}",
    state.visible_range(),
    items.len()
  );
  out
}

fn find_list<'a>(w: &'a Widget, id: &str) -> Option<&'a Widget> {
  match w {
    Widget::VirtualList { id: i, .. } if i == id => Some(w),
    Widget::Container { children, .. } => {
      children.iter().find_map(|c| find_list(c, id))
    }
    _ => None,
  }
}

/// Asserts that no text of the transcript draws outside its card.
fn all_inside(app: &App, what: &str) {
  let texts = card_texts(app);
  assert!(texts.len() > 10, "{what}: only {} texts", texts.len());
  for (text, (l, t, r, b), (cl, ct, cr, cb)) in texts {
    // Half a pixel for the rounding of the layout.
    let inside =
      l >= cl - 0.5 && r <= cr + 0.5 && t >= ct - 0.5 && b <= cb + 0.5;
    assert!(
      inside,
      "{what}: {text:?} at {:?} is outside its card {:?}",
      (l, t, r, b),
      (cl, ct, cr, cb)
    );
  }
}

/// The Markdown sources and label texts of the transcript.
fn sources(app: &App) -> Vec<String> {
  card_texts(app).into_iter().map(|t| t.0).collect()
}

#[test]
fn long_titles_stay_inside_their_cards_at_every_width() {
  // From a narrow window to a wide one; zoomed out (67 %) a window of
  // 1920 pixels is 2865 wide, zoomed in (200 %) one of 1100 is 550.
  for w in [520.0, 700.0, 900.0, 1100.0, 1512.0, 2865.0] {
    let app = titled(w);
    all_inside(&app, &format!("{w} wide"));
  }
}

#[test]
fn a_line_of_work_stays_on_one_line() {
  for w in [520.0, 1100.0] {
    let app = titled(w);
    let Some(Widget::VirtualList { items, .. }) = find_list(&app.ui, LIST_ID)
    else {
      panic!("no list");
    };
    let mut lines = 0;
    for item in items {
      let mut md = Vec::new();
      collect_markdown(item, &mut md);
      for (source, width, height, size) in md {
        // The tool lines: a sign in bold, then the title.
        if !source.starts_with("**") {
          continue;
        }
        lines += 1;
        let one = (size * 1.45).ceil() + 1.0;
        assert!(
          height <= one,
          "{w} wide: {source:?} takes {height} px, more than a line \
           ({one}) in {width}"
        );
      }
    }
    assert!(lines >= 6, "{w} wide: {lines} lines of work");
  }
}

fn collect_markdown(w: &Widget, out: &mut Vec<(String, f32, f32, f32)>) {
  match w {
    Widget::Container { children, .. } => {
      for c in children {
        collect_markdown(c, out);
      }
    }
    Widget::Markdown {
      source,
      bounds,
      style,
      ..
    } => {
      out.push((source.clone(), bounds.width, bounds.height, style.font_size))
    }
    _ => {}
  }
}

#[test]
fn a_long_path_keeps_its_file_name() {
  let app = titled(520.0);
  let all = sources(&app);
  // The line of work that read it, the failed edit and the change's card.
  let named: Vec<&String> = all
    .iter()
    .filter(|s| s.contains("calc-engine-with-a-long-name.rs"))
    .collect();
  assert!(named.len() >= 3, "{all:#?}");
  for s in &named {
    assert!(s.contains('…'), "not cut: {s}");
  }
  // The link still opens the whole path.
  assert!(
    all
      .iter()
      .any(|s| s.contains(&format!("(chook-file:{PATH})")) && s.contains("…")),
    "{all:#?}"
  );
  // The command is cut at its end: its start stays.
  assert!(
    all
      .iter()
      .any(|s| s.contains("$ git log --oneline") && s.contains('…')),
    "{all:#?}"
  );
}

/// The entry id of the first transcript entry that `f` picks.
fn entry_id(app: &App, f: impl Fn(&Entry) -> bool) -> u64 {
  app
    .shown()
    .items()
    .iter()
    .find(|i| f(&i.entry))
    .map(|i| i.id)
    .expect("an entry")
}

/// A point near the start of the widget that reports `action`.
fn spot_start(app: &App, action: &str) -> Option<Vec2> {
  spot_at(app, action, 0.0)
}

/// The middle of the widget that reports `action`.
fn spot(app: &App, action: &str) -> Option<Vec2> {
  spot_at(app, action, 0.5)
}

/// The point at `share` of the width of the widget that reports
/// `action` (4 pixels in at least), half way down.
fn spot_at(app: &App, action: &str, share: f32) -> Option<Vec2> {
  fn walk(w: &Widget, at: Vec2, action: &str, k: f32) -> Option<Vec2> {
    match w {
      Widget::Container {
        bounds, children, ..
      } => {
        let at = at + Vec2::new(bounds.x, bounds.y);
        children.iter().find_map(|c| walk(c, at, action, k))
      }
      Widget::Button {
        bounds, action: a, ..
      } if a == action => Some(
        at + Vec2::new(
          bounds.x + (bounds.width * k).max(4.0),
          bounds.y + bounds.height / 2.0,
        ),
      ),
      Widget::VirtualList {
        bounds,
        items,
        state,
        ..
      } => {
        let at = at + Vec2::new(bounds.x, bounds.y);
        state
          .visible_range()
          .find_map(|i| walk(&items[i], at, action, k))
      }
      _ => None,
    }
  }
  walk(&app.ui, Vec2::ZERO, action, share)
}

#[test]
fn the_whole_title_shows_on_hover() {
  let mut app = titled(700.0);
  let cmd = entry_id(&app, |e| matches!(e, Entry::Command { .. }));
  let action = format!("title:{cmd}");
  let at = spot(&app, &action).expect("the command's title is a hotspot");
  assert_eq!(app.hit(at).as_deref(), Some(action.as_str()));
  app.pointer_move(at);
  let tip = app.tooltips.text_for(&action).expect("a tooltip");
  // The whole command, not cut.
  assert!(tip.contains(COMMAND), "{tip}");
  // A line of work with a path: its whole title.
  let read = entry_id(
    &app,
    |e| matches!(e, Entry::Tool { tool, .. } if tool == "read"),
  );
  let action = format!("title:{read}");
  let at = spot(&app, &action).expect("the read line is a hotspot");
  // Over the line's link: the link, and its whole path.
  let link = app.hit(at).expect("the link");
  assert!(
    link.ends_with(&format!(":link:chook-file:{PATH}")),
    "{link}"
  );
  app.pointer_move(at);
  let tip = app.tooltips.text_for(&link).expect("a tooltip");
  assert!(tip.contains(PATH), "{tip}");
  // Over its sign, at the start of the line: the whole title.
  let start = spot_start(&app, &action).unwrap();
  assert_eq!(app.hit(start).as_deref(), Some(action.as_str()));
  app.pointer_move(start);
  let tip = app.tooltips.text_for(&action).expect("a tooltip");
  assert!(tip.contains(PATH), "{tip}");
  assert!(tip.contains("90 lines"), "{tip}");
  // A title that fits needs none.
  let mut app = ready(1100.0);
  app.pump([
    event(json!({"type": "tool_started", "id": "t1", "tool": "read",
                 "label": "reading"})),
    event(
      json!({"type": "tool_finished", "id": "t1", "outcome": "done",
                 "title": "read src/a.rs", "detail": "4 lines"}),
    ),
  ]);
  app.frame(size(1100.0), 0.0);
  let id = entry_id(&app, |e| matches!(e, Entry::Tool { .. }));
  assert!(spot(&app, &format!("title:{id}")).is_none());
}

#[test]
fn a_click_opens_the_whole_title_below_its_line() {
  let mut app = titled(700.0);
  let cmd = entry_id(&app, |e| matches!(e, Entry::Command { .. }));
  let search = entry_id(
    &app,
    |e| matches!(e, Entry::Tool { tool, .. } if tool == "search"),
  );
  let before = sources(&app);
  assert!(!before.iter().any(|s| s.contains(COMMAND)));
  assert!(app.click(&format!("title:{cmd}")));
  assert!(app.click(&format!("title:{search}")));
  app.frame(size(700.0), 0.0);
  let after = sources(&app);
  assert!(after.iter().any(|s| s.contains(COMMAND)), "{after:#?}");
  assert!(
    after
      .iter()
      .any(|s| s.contains(SEARCH) && s.contains("3 matches")),
    "{after:#?}"
  );
  // Still inside the cards, and closed again by another click.
  all_inside(&app, "opened");
  assert!(app.click(&format!("title:{cmd}")));
  app.frame(size(700.0), 0.0);
  assert!(!sources(&app).iter().any(|s| s.contains(COMMAND)));
}

#[test]
fn a_narrower_window_cuts_again() {
  let mut app = titled(1512.0);
  all_inside(&app, "wide");
  for w in [1100.0, 760.0, 520.0, 900.0] {
    app.frame(size(w), 0.0);
    all_inside(&app, &format!("resized to {w}"));
  }
}

/// Every text in the whole tree with the box of the card it is in.
fn tree_texts(app: &App) -> Vec<(String, Rect, Rect)> {
  let mut out = Vec::new();
  let all = (0.0, 0.0, app.size.x, app.size.y);
  texts(&app.ui, Vec2::ZERO, all, &mut out);
  out
}

#[test]
fn the_steps_of_the_task_list_stay_in_their_card() {
  let mut app = ready(700.0);
  app.pump([event(json!({"type": "tasks_updated", "tasks": [
    {"id": "1", "title": TITLE, "state": "in_progress"},
    {"id": "2", "title": "Short", "state": "open"},
    {"id": "3", "title": TITLE, "state": "blocked", "helper": "docs",
     "note": "plain git commit fails: gpg No secret key; doing Rust \
              myself meanwhile"}
  ]}))]);
  app.frame(Vec2::new(700.0, 700.0), 0.0);
  app.settle();
  let card = absolute_bounds(&app.ui, &app.interaction, view::TASKS_ID)
    .expect("the task card");
  let (cl, cr) = (card.x, card.x + card.width);
  let mut steps = 0;
  for (text, (l, t, r, _), _) in tree_texts(&app) {
    let inside_card = t >= card.y && t <= card.y + card.height;
    if !inside_card || !text.contains("Ownership") {
      continue;
    }
    steps += 1;
    assert!(text.contains('…'), "not cut: {text}");
    assert!(l >= cl && r <= cr, "{text} at {l}..{r}, card {cl}..{cr}");
  }
  assert_eq!(steps, 2);
  // The whole step on hover.
  let action = view::tasks::title_action("3");
  let at = spot_start(&app, &action).expect("a cut step has a hotspot");
  app.pointer_move(at);
  let tip = app.tooltips.text_for(&action).expect("a tooltip");
  assert!(tip.contains("written once at the end"), "{tip}");
  assert!(tip.contains("doing Rust myself meanwhile"), "{tip}");
  assert!(spot(&app, &view::tasks::title_action("2")).is_none());
}
