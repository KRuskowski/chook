//! The app with scripted protocol lines: keys, clicks and the cards of
//! the transcript, without a window.

use super::*;
use gloomy_core::clipboard::{Clipboard, MemoryClipboard};
use serde_json::{Value, json};

fn line(v: Value) -> Incoming {
  Incoming::Line(v.to_string())
}

fn event(v: Value) -> Incoming {
  line(json!({"jsonrpc": "2.0", "method": "event", "params": v}))
}

fn size() -> Vec2 {
  Vec2::new(900.0, 700.0)
}

/// An app whose server answered `initialize`.
fn ready() -> App {
  let mut app = App::session(size(), Path::new("/p"));
  app.outbox();
  app.pump([
    line(json!({"jsonrpc": "2.0", "id": 1, "result": {
      "protocol_version": 1, "server_version": "0.1.0",
      "capabilities": {"approvals": true, "helpers": false,
                       "reasoning": false},
      "models": [
        {"id": "a", "levels": [], "current": true},
        {"id": "b", "levels": ["low", "high"], "current": false}],
      "status": {"model": "a", "provider": "p", "mode": "ask",
                 "tools": true, "busy": false, "helpers": []},
      "sandbox": {"root": "/p", "locked": true, "lock": "Landlock",
                  "helpers": false}}})),
    event(json!({"type": "session_started", "resumed": false,
                 "messages": 0})),
  ]);
  app.outbox();
  app.frame(size(), 0.0);
  app
}

fn key(k: Key) -> InputEvent {
  InputEvent::key(k, Modifiers::NONE)
}

fn typed(app: &mut App, text: &str, clip: &mut MemoryClipboard) {
  for c in text.chars() {
    app.input(&InputEvent::typed(c), clip);
  }
}

fn methods(out: &[Request]) -> Vec<String> {
  out.iter().map(|r| r.method.clone()).collect()
}

fn approval(id: u64) -> Incoming {
  event(json!({"type": "approval_requested", "id": id,
    "title": "edit_file a.rs", "summary": "Edit a.rs (+1 -1)",
    "diff": "--- a/a.rs\n+++ b/a.rs\n-x\n+y\n", "verb": "apply?",
    "class": "edit", "target": "edit of a.rs",
    "answers": ["yes", "session", "permanent", "no", "decline", "quit"],
    "permanent_rule": "allow = [\"edit:a.rs\"]",
    "permanent_file": "/c/config.toml"}))
}

#[test]
fn enter_sends_and_shift_enter_starts_a_new_line() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  typed(&mut app, "one", &mut clip);
  app.input(&InputEvent::key(Key::Enter, Modifiers::SHIFT), &mut clip);
  typed(&mut app, "two", &mut clip);
  assert_eq!(app.composer, "one\ntwo");
  assert!(app.outbox().is_empty());
  app.input(&key(Key::Enter), &mut clip);
  let out = app.outbox();
  assert_eq!(methods(&out), ["turn/send"]);
  assert_eq!(out[0].params["text"], "one\ntwo");
  assert!(app.composer.is_empty());
}

#[test]
fn escape_stops_a_running_turn() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.input(&key(Key::Escape), &mut clip);
  assert!(app.outbox().is_empty(), "nothing runs");
  app.pump([event(json!({"type": "user_message", "text": "q"}))]);
  app.input(&key(Key::Escape), &mut clip);
  assert_eq!(methods(&app.outbox()), ["turn/cancel"]);
}

#[test]
fn approval_keys_answer_and_p_and_d_ask_first() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.pump([approval(1)]);
  app.frame(size(), 0.0);
  // No dialog: the card in the transcript has the keys.
  assert!(!app.modal());
  assert!(app.approval_focused());
  // Typing goes to the card, not the composer.
  app.input(&InputEvent::typed('p'), &mut clip);
  assert!(app.composer.is_empty());
  assert!(app.outbox().is_empty(), "p asks for a confirmation");
  app.input(&key(Key::Enter), &mut clip);
  let out = app.outbox();
  assert_eq!(out[0].params, json!({"id": 1, "decision": "permanent"}));

  app.pump([approval(2)]);
  app.frame(size(), 0.0);
  app.input(&InputEvent::typed('d'), &mut clip);
  app.frame(size(), 0.0);
  typed(&mut app, "not this file", &mut clip);
  app.input(&key(Key::Enter), &mut clip);
  let out = app.outbox();
  assert_eq!(
    out[0].params,
    json!({"id": 2, "decision": "decline", "reason": "not this file"})
  );
  assert!(!app.approval_focused());
  assert_eq!(app.interaction.focused_id.as_deref(), Some(COMPOSER_ID));
}

#[test]
fn approval_buttons_answer_too() {
  let mut app = ready();
  app.pump([approval(3)]);
  app.frame(size(), 0.0);
  assert!(app.click("approve:s"));
  let out = app.outbox();
  assert_eq!(out[0].params, json!({"id": 3, "decision": "session"}));
}

#[test]
fn the_send_button_is_found_by_hit_testing() {
  let mut app = ready();
  app.composer = "via the button".into();
  app.frame(size(), 0.0);
  // Somewhere along the bottom right is the Send button.
  let hit = (600..900)
    .step_by(4)
    .flat_map(|x| (560..700).step_by(4).map(move |y| (x, y)))
    .map(|(x, y)| Vec2::new(x as f32, y as f32))
    .find(|p| app.hit(*p).as_deref() == Some("send"))
    .expect("a send button");
  let mut clip = MemoryClipboard::new();
  app.pointer_down(hit, Modifiers::NONE, 0, &mut clip);
  app.pointer_up(hit);
  let out = app.outbox();
  assert_eq!(out[0].params["text"], "via the button");
}

#[test]
fn the_model_picker_works_with_keys() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.input(&InputEvent::key(Key::char('m'), Modifiers::CTRL), &mut clip);
  assert_eq!(methods(&app.outbox()), ["model/list"]);
  assert!(app.popover_open());
  app.input(&key(Key::Down), &mut clip);
  app.input(&key(Key::Right), &mut clip);
  app.frame(size(), 0.0);
  app.input(&key(Key::Enter), &mut clip);
  let out = app.outbox();
  assert_eq!(methods(&out), ["model/set"]);
  assert_eq!(out[0].params, json!({"model": "b", "effort": "high"}));
}

#[test]
fn shift_tab_cycles_the_mode() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.input(&InputEvent::key(Key::Tab, Modifiers::SHIFT), &mut clip);
  let out = app.outbox();
  assert_eq!(out[0].params["mode"], "auto-edit");
}

#[test]
fn the_sessions_dialog_renames_from_its_field() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.input(&InputEvent::key(Key::char('o'), Modifiers::CTRL), &mut clip);
  app.outbox();
  app.frame(size(), 0.0);
  typed(&mut app, "release", &mut clip);
  app.input(&key(Key::Enter), &mut clip);
  let out = app.outbox();
  assert_eq!(methods(&out), ["session/rename"]);
  assert_eq!(out[0].params["name"], "release");
  app.input(&key(Key::Escape), &mut clip);
  assert!(!app.popover_open());
}

/// The Markdown widget of the card for entry `id`, with its source.
fn card_source(app: &mut App, id: u64) -> Option<String> {
  let want = format!("e{id}");
  let Some(Widget::VirtualList { items, .. }) =
    find_list_mut(&mut app.ui, LIST_ID)
  else {
    return None;
  };
  fn find(w: &Widget, want: &str) -> Option<String> {
    match w {
      Widget::Markdown {
        id: Some(i),
        source,
        ..
      } if i == want => Some(source.clone()),
      Widget::Container { children, .. } => {
        children.iter().find_map(|c| find(c, want))
      }
      _ => None,
    }
  }
  items.iter().find_map(|w| find(w, &want))
}

#[test]
fn a_streaming_answer_updates_its_card_in_place() {
  let mut app = ready();
  app.pump([
    event(json!({"type": "user_message", "text": "q"})),
    event(json!({"type": "request_started", "model": "a"})),
    event(json!({"type": "assistant_delta", "text": "Hel"})),
  ]);
  app.frame(size(), 0.0);
  let id = app.shown().items().last().unwrap().id;
  assert_eq!(card_source(&mut app, id).as_deref(), Some("Hel"));
  app.pump([event(json!({"type": "assistant_delta", "text": "lo"}))]);
  app.frame(size(), 0.0);
  assert_eq!(card_source(&mut app, id).as_deref(), Some("Hello"));
  // A line of work that goes away takes its card along.
  app.pump([
    event(json!({"type": "tool_started", "id": "t", "tool": "w",
                 "label": "writing"})),
    event(json!({"type": "tool_cleared", "id": "t"})),
  ]);
  app.frame(size(), 0.0);
  let n = match find_list_mut(&mut app.ui, LIST_ID) {
    Some(Widget::VirtualList { items, .. }) => items.len(),
    _ => 0,
  };
  // The cards, and the chick's row while the turn runs.
  assert_eq!(n, app.shown().len() + 1);
}

#[test]
fn notices_become_toasts_and_returned_questions_refill_the_composer() {
  let mut app = ready();
  app.pump([
    event(json!({"type": "notice", "kind": "warning", "text": "careful"})),
    event(json!({"type": "user_message", "text": "lost"})),
    event(
      json!({"type": "turn_finished", "outcome": "error", "model": "a",
      "usage": {"elapsed_ms": 1}, "interrupted": false, "added": false,
      "nothing": true, "returned": "lost", "retry": false,
      "max_rounds": 30, "error": "HTTP 500"}),
    ),
  ]);
  assert_eq!(app.toasts.toasts().len(), 1);
  assert_eq!(app.composer, "lost");
}

#[test]
fn a_failed_start_offers_a_restart() {
  let mut app = App::session(size(), Path::new("/p"));
  app.pump([
    Incoming::Log("error: no key".into()),
    Incoming::Closed("exit status 1".into()),
  ]);
  app.frame(size(), 0.0);
  assert!(app.click("reopen"));
  assert_eq!(app.open_request.as_deref(), Some(Path::new("/p")));
  assert!(app.click("choose"));
  assert!(app.close_request);
}

#[test]
fn the_start_screen_opens_typed_folders_only() {
  let mut app = App::choose(size(), vec![]);
  let mut clip = MemoryClipboard::new();
  app.frame(size(), 0.0);
  typed(&mut app, "/no/such/folder/here", &mut clip);
  app.input(&key(Key::Enter), &mut clip);
  assert!(app.open_request.is_none());
  assert!(matches!(&app.screen, Screen::Choose { error: Some(_), .. }));
  let here = std::env::current_dir().unwrap();
  app.path_input = here.to_string_lossy().into_owned();
  assert!(app.click("open-path"));
  assert_eq!(app.open_request, Some(here));
}

#[test]
fn digits_pick_the_choices_of_a_request() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.pump([event(json!({"type": "approval_requested", "id": 8,
    "title": "keep the notes of login", "verb": "keep them?",
    "class": "memory", "target": "memory", "answers": ["yes", "no"],
    "diff": "- [a] (note) — x\n",
    "choices": [{"id": "project", "label": "for the project"},
                {"id": "global", "label": "everywhere"}]}))]);
  app.frame(size(), 0.0);
  app.input(&InputEvent::typed('2'), &mut clip);
  let out = app.outbox();
  assert_eq!(
    out[0].params,
    json!({"id": 8, "decision": "yes", "choice": "global"})
  );
}

#[test]
fn a_helper_is_renamed_from_its_tab() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.pump([event(json!({"type": "helper_update", "name": "login",
    "workspace": "p-login", "state": "running"}))]);
  app.model.select_tab(1);
  app.frame(size(), 0.0);
  assert!(app.click("helper:rename"));
  app.frame(size(), 0.0);
  // The field starts with the old name; replace it.
  app.input(&InputEvent::key(Key::char('a'), Modifiers::CTRL), &mut clip);
  typed(&mut app, "auth", &mut clip);
  app.input(&key(Key::Enter), &mut clip);
  let out = app.outbox();
  assert_eq!(methods(&out), ["helpers/rename"]);
  assert_eq!(out[0].params, json!({"name": "login", "new_name": "auth"}));
}

/// The window position of a point inside the first message card.
fn first_message_point(app: &mut App) -> Vec2 {
  let bounds =
    absolute_bounds(&app.ui, &app.interaction, LIST_ID).expect("no transcript");
  Vec2::new(bounds.x + bounds.width - 60.0, bounds.y + 40.0)
}

fn with_messages() -> App {
  let mut app = ready();
  app.pump([
    event(json!({"type": "user_message", "text": "alpha question"})),
    event(json!({"type": "request_started", "model": "a"})),
    event(json!({"type": "assistant_delta",
                 "text": "beta answer\n\n```rust\nlet x = 1;\n```"})),
    event(json!({"type": "request_finished", "interrupted": false})),
    event(
      json!({"type": "turn_finished", "outcome": "answer", "model": "a",
      "usage": {"elapsed_ms": 1}, "interrupted": false, "added": true,
      "nothing": false, "retry": false, "max_rounds": 30}),
    ),
  ]);
  app.frame(size(), 0.0);
  app
}

#[test]
fn ctrl_a_and_ctrl_c_copy_the_whole_transcript() {
  let mut app = with_messages();
  let mut clip = MemoryClipboard::new();
  app.interaction.focused_id = Some(LIST_ID.into());
  app.input(&InputEvent::key(Key::char('a'), Modifiers::CTRL), &mut clip);
  app.input(&InputEvent::key(Key::char('c'), Modifiers::CTRL), &mut clip);
  let text = clip.get_text().unwrap_or_default();
  assert!(text.contains("alpha question"), "{text:?}");
  assert!(text.contains("beta answer"), "{text:?}");
}

#[test]
fn the_right_click_menu_selects_and_copies() {
  let mut app = with_messages();
  let mut clip = MemoryClipboard::new();
  let at = first_message_point(&mut app);
  app.right_click(at);
  let menu = app.menu.clone().expect("a menu over a message");
  assert!(menu.contains(gloomy_core::text_area::SELECT_ALL_ACTION));
  app.frame(size(), 0.0);
  // Click "Select all", then open the menu again and click "Copy".
  let entry = |app: &App, action: &str| {
    (0..900)
      .step_by(3)
      .flat_map(|x| (0..700).step_by(3).map(move |y| (x, y)))
      .map(|(x, y)| Vec2::new(x as f32, y as f32))
      .find(|p| app.hit(*p).as_deref() == Some(action))
  };
  let p = entry(&app, gloomy_core::text_area::SELECT_ALL_ACTION).unwrap();
  app.pointer_down(p, Modifiers::NONE, 0, &mut clip);
  assert!(app.menu.is_none());
  app.right_click(at);
  app.frame(size(), 0.0);
  let p = entry(&app, gloomy_core::text_area::COPY_ACTION).unwrap();
  app.pointer_down(p, Modifiers::NONE, 10, &mut clip);
  let text = clip.get_text().unwrap_or_default();
  assert!(text.contains("beta answer"), "{text:?}");
}

#[test]
fn tooltips_explain_buttons_and_status_line_pieces() {
  let mut app = ready();
  app.frame(size(), 0.0);
  let find = |app: &App, action: &str| {
    (0..900)
      .step_by(2)
      .flat_map(|x| (500..700).step_by(2).map(move |y| (x, y)))
      .map(|(x, y)| Vec2::new(x as f32, y as f32))
      .find(|p| app.hit(*p).as_deref() == Some(action))
  };
  let mode = find(&app, "status:mode").expect("the mode in the status line");
  app.pointer_move(mode);
  let later = Instant::now() + app.tooltips.delay;
  let (text, _) = app.tooltips.visible(later).expect("a tooltip");
  assert!(text.contains("ask"), "{text}");
  // A click on the mode opens the modes; one more picks one.
  let mut clip = MemoryClipboard::new();
  app.pointer_down(mode, Modifiers::NONE, 0, &mut clip);
  assert!(matches!(app.model.dialog, Some(Dialog::Mode { .. })));
  assert!(app.click("mode-pick:3"));
  assert_eq!(app.outbox()[0].params["mode"], "auto-edit");
  assert!(!app.popover_open());
  app.frame(size(), 0.0);
  let send = find(&app, "send").expect("the send button");
  app.pointer_move(send);
  let later = Instant::now() + app.tooltips.delay;
  assert!(app.tooltips.visible(later).unwrap().0.contains("Enter"));
}

#[test]
fn the_status_line_counts_helpers() {
  let mut app = ready();
  let status = |helpers: &[&str]| {
    event(
      json!({"type": "status_changed", "model": "a", "provider": "p",
                 "mode": "ask", "tools": true, "busy": false,
                 "helpers": helpers}),
    )
  };
  app.pump([status(&["docs"])]);
  let line = view::status_line(&app.model, &app.theme);
  assert!(line.text().contains("1 helper  ·"), "{}", line.text());
  app.pump([status(&["docs", "tests"])]);
  let line = view::status_line(&app.model, &app.theme);
  assert!(line.text().contains("2 helpers"), "{}", line.text());
}

#[test]
fn the_note_form_works_with_the_keyboard() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.model.open_memory();
  app.outbox();
  app.pump([line(json!({"jsonrpc": "2.0", "id": 2, "result": {
    "facts": [], "regions": [{"kind": "project", "label": "project p",
    "facts": 0, "writable": true}], "enabled": true}}))]);
  app.frame(size(), 0.0);
  assert!(app.click("mem-new"));
  app.frame(size(), 0.0);
  typed(&mut app, "short", &mut clip);
  app.input(&key(Key::Tab), &mut clip);
  typed(&mut app, "short answers", &mut clip);
  app.input(&key(Key::Tab), &mut clip);
  app.frame(size(), 0.0);
  typed(&mut app, "No preamble.", &mut clip);
  assert!(app.click("mem-imp:2"));
  app.frame(size(), 0.0);
  app.input(&InputEvent::key(Key::Enter, Modifiers::CTRL), &mut clip);
  let out = app.outbox();
  assert_eq!(methods(&out), ["memory/remember"]);
  assert_eq!(
    out[0].params,
    json!({"name": "short", "description": "short answers",
           "body": "No preamble.", "kind": "note", "importance": 2})
  );
  // Esc leaves a form, not the dialog.
  assert!(app.click("mem-new"));
  app.input(&key(Key::Escape), &mut clip);
  assert!(app.model.memory_form().is_none());
  assert!(app.panel_open());
  assert!(!app.modal());
}

#[test]
fn the_workspace_manager_opens_with_its_shortcut_and_asks_before_drop() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.input(
    &InputEvent::key(Key::char('w'), Modifiers::CTRL_SHIFT),
    &mut clip,
  );
  let out = app.outbox();
  assert_eq!(methods(&out), ["workspaces/list"]);
  app.pump([line(json!({"jsonrpc": "2.0", "id": out[0].id, "result": {
    "workspaces": [{"name": "p-x", "short_name": "x", "state": "done",
      "task": "t", "branch": "p-x", "this_session": false, "live": false,
      "created": "2026-11-28T10:00:00Z", "multi": false,
      "repos": [{"name": "p", "source": "/s", "path": "/w",
                 "base_commit": "c"}]}],
    "repos": ["p"]}}))]);
  app.outbox();
  app.frame(size(), 0.0);
  assert!(app.click("ws-drop"));
  app.frame(size(), 0.0);
  // Esc goes back to the list without dropping.
  app.input(&key(Key::Escape), &mut clip);
  assert!(app.panel_open());
  assert!(app.outbox().is_empty());
  assert!(app.click("ws-drop"));
  app.input(&key(Key::Enter), &mut clip);
  let out = app.outbox();
  assert_eq!(methods(&out), ["workspaces/drop"]);
  assert_eq!(out[0].params["name"], "p-x");
  // Rename: the field starts with the short name.
  assert!(app.click("ws-rename"));
  app.frame(size(), 0.0);
  app.input(&InputEvent::key(Key::char('a'), Modifiers::CTRL), &mut clip);
  typed(&mut app, "y2", &mut clip);
  app.input(&key(Key::Enter), &mut clip);
  let out = app.outbox();
  assert_eq!(out[0].params, json!({"name": "p-x", "new_name": "y2"}));
}

#[test]
fn ages_sizes_and_times_read_well() {
  use crate::view::{age, bytes, rfc3339_secs};
  let a = rfc3339_secs("2026-11-28T10:00:00+01:00").unwrap();
  let b = rfc3339_secs("2026-11-28T09:00:00Z").unwrap();
  assert_eq!(a, b);
  assert_eq!(rfc3339_secs("1970-01-01T00:00:00Z"), Some(0));
  assert_eq!(rfc3339_secs("2000-03-01T00:00:00.123Z"), Some(951_868_800));
  assert_eq!(age(30), "30 s");
  assert_eq!(age(7200), "2 h");
  assert_eq!(age(3 * 86_400), "3 d");
  assert_eq!(bytes(64_678), "65 KB");
  assert_eq!(bytes(1_200_000), "1.2 MB");
}

/// Rebuilds with everything that slides or fades in arrived.
fn settled(app: &mut App) {
  app.frame(size(), 0.0);
  app.settle();
}

/// A point that reports `action`, searched on a grid over the window.
fn spot(app: &App, action: &str) -> Option<Vec2> {
  (0..900)
    .step_by(3)
    .flat_map(|x| (0..700).step_by(3).map(move |y| (x, y)))
    .map(|(x, y)| Vec2::new(x as f32, y as f32))
    .find(|p| app.hit(*p).as_deref() == Some(action))
}

/// A turn that runs: the user's message.
fn busy(app: &mut App) {
  app.pump([event(json!({"type": "user_message", "text": "q"}))]);
}

fn turn_done() -> Incoming {
  event(
    json!({"type": "turn_finished", "outcome": "answer", "model": "a",
    "usage": {"elapsed_ms": 1}, "interrupted": false, "added": true,
    "nothing": false, "retry": false, "max_rounds": 30}),
  )
}

#[test]
fn send_and_stop_are_one_button_that_morphs() {
  let mut app = ready();
  app.set_reduced_motion(false);
  let mut clip = MemoryClipboard::new();
  settled(&mut app);
  let at = spot(&app, "send").expect("the send button");
  assert!(spot(&app, "cancel").is_none(), "no separate stop button");
  // A turn runs: the same button stops it.
  busy(&mut app);
  assert!(app.frame(size(), 0.016), "the button morphs");
  assert_eq!(app.hit(at).as_deref(), Some("cancel"));
  assert!(app.anim.borrow().is_moving("send-stop"));
  app.pointer_down(at, Modifiers::NONE, 0, &mut clip);
  app.pointer_up(at);
  assert_eq!(methods(&app.outbox()), ["turn/cancel"]);
  // Esc still stops too.
  app.input(&key(Key::Escape), &mut clip);
  assert_eq!(methods(&app.outbox()), ["turn/cancel"]);
  // The morph ends, and the faces swapped places.
  for _ in 0..40 {
    app.frame(size(), 0.016);
  }
  assert!(!app.anim.borrow().is_moving("send-stop"));
  assert_eq!(app.anim.borrow().value("send-stop"), Some(1.0));
  let send_face = app.interaction.effect("face:send").unwrap();
  assert_eq!(send_face.opacity, 0.0);
  // The turn is over: Send again.
  app.pump([turn_done()]);
  app.frame(size(), 0.016);
  assert_eq!(app.hit(at).as_deref(), Some("send"));
}

#[test]
fn reduced_motion_stops_every_animation() {
  let mut app = ready();
  app.set_reduced_motion(true);
  settled(&mut app);
  busy(&mut app);
  app.pump([approval(4)]);
  // The Stop face, the card and the chick: all where they end, at once.
  assert!(!app.frame(size(), 0.016), "nothing moves");
  assert_eq!(app.anim.borrow().value("send-stop"), Some(1.0));
  assert_eq!(app.next_pose(), None, "the chick does not peck");
  assert!(app.interaction.effect("approval-card").is_none());
  assert!(!app.toasts.animate);
}

#[test]
fn the_approval_is_a_card_in_the_transcript_answered_by_click() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.pump([approval(5)]);
  settled(&mut app);
  app.settle();
  assert!(app.overlay.is_none(), "no dialog over the window");
  let yes = spot(&app, "approve:y").expect("the card's yes button");
  // It is part of the main tree, in the transcript.
  let in_ui = hit_test(&app.ui, yes, Some(&app.interaction)).map(|h| h.action);
  assert_eq!(in_ui.as_deref(), Some("approve:y"));
  // The composer still works while it waits.
  let composer = spot(&app, "send").unwrap();
  let _ = composer;
  app.interaction.focused_id = Some(COMPOSER_ID.into());
  typed(&mut app, "yes but", &mut clip);
  assert_eq!(app.composer, "yes but");
  assert!(app.outbox().is_empty(), "typing does not answer");
  // A click answers.
  app.pointer_down(yes, Modifiers::NONE, 0, &mut clip);
  let out = app.outbox();
  assert_eq!(methods(&out), ["approval/answer"]);
  assert_eq!(out[0].params, json!({"id": 5, "decision": "yes"}));
}

#[test]
fn the_card_takes_the_keys_back_with_a_click() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.pump([approval(6)]);
  settled(&mut app);
  app.interaction.focused_id = Some(COMPOSER_ID.into());
  settled(&mut app);
  assert!(!app.approval_focused());
  assert!(app.click("approval:focus"));
  app.input(&InputEvent::typed('n'), &mut clip);
  let out = app.outbox();
  assert_eq!(out[0].params, json!({"id": 6, "decision": "no"}));
}

#[test]
fn a_long_diff_folds_and_unfolds_in_the_card() {
  let mut app = ready();
  let diff: String = (0..40).map(|i| format!("+line {i}\n")).collect();
  app.pump([event(json!({"type": "approval_requested", "id": 7,
    "title": "write_file big.txt", "summary": "Write big.txt (+40)",
    "diff": diff, "verb": "apply?", "class": "edit",
    "target": "edit of big.txt", "answers": ["yes", "no"]}))]);
  settled(&mut app);
  let shown = |app: &mut App| {
    let Some(Widget::VirtualList { items, .. }) =
      find_list_mut(&mut app.ui, LIST_ID)
    else {
      panic!("no transcript")
    };
    let mut lines = 0;
    for item in items.iter() {
      walk(item, &mut |w| {
        if let Widget::Markdown {
          id: Some(id),
          source,
          ..
        } = w
          && id.ends_with("-diff")
        {
          lines = source.matches("+line").count();
        }
      });
    }
    lines
  };
  assert_eq!(shown(&mut app), 14);
  assert!(spot(&app, "diff:toggle").is_some());
  assert!(app.click("diff:toggle"));
  settled(&mut app);
  assert_eq!(shown(&mut app), 40);
  assert!(app.click("diff:toggle"));
  settled(&mut app);
  assert_eq!(shown(&mut app), 14);
}

fn walk(w: &Widget, f: &mut dyn FnMut(&Widget)) {
  f(w);
  if let Widget::Container { children, .. } = w {
    for c in children {
      walk(c, f);
    }
  }
}

/// The app with model `b` (effort levels low and high) in use.
fn with_levels() -> App {
  let mut app = ready();
  app.pump([event(json!({"type": "status_changed", "model": "b",
    "provider": "p", "effort": "low", "mode": "ask", "tools": true,
    "busy": false, "helpers": []}))]);
  settled(&mut app);
  app
}

#[test]
fn the_effort_meter_opens_on_the_status_line_and_applies_at_once() {
  let mut app = with_levels();
  let mut clip = MemoryClipboard::new();
  let effort = spot(&app, "status:effort").expect("the effort piece");
  app.pointer_down(effort, Modifiers::NONE, 0, &mut clip);
  app.pointer_up(effort);
  assert!(matches!(app.model.dialog, Some(Dialog::Effort)));
  settled(&mut app);
  // The popover opens above the piece it belongs to.
  let high = spot(&app, "effort-set:high").expect("the meter");
  assert!(high.y < effort.y);
  app.pointer_down(high, Modifiers::NONE, 0, &mut clip);
  app.pointer_up(high);
  let out = app.outbox();
  assert_eq!(methods(&out), ["effort/set"]);
  assert_eq!(out[0].params["effort"], "high");
  // The arrows step through the levels, applying each.
  app.input(&key(Key::Right), &mut clip);
  assert!(app.outbox().is_empty(), "high is the top");
  app.input(&key(Key::Left), &mut clip);
  assert_eq!(app.outbox()[0].params["effort"], "low");
  // Dragging along the meter sets the level under the pointer.
  settled(&mut app);
  let low = spot(&app, "effort-set:low").unwrap();
  let high = spot(&app, "effort-set:high").unwrap();
  app.pointer_down(low, Modifiers::NONE, 0, &mut clip);
  app.outbox();
  app.pointer_move(high);
  assert_eq!(app.outbox()[0].params["effort"], "high");
  app.pointer_up(high);
  // Esc closes it.
  app.input(&key(Key::Escape), &mut clip);
  assert!(!app.popover_open());
}

#[test]
fn a_click_on_a_model_in_its_popover_takes_it() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  let model = spot(&app, "status:model").expect("the model piece");
  app.pointer_down(model, Modifiers::NONE, 0, &mut clip);
  assert_eq!(methods(&app.outbox()), ["model/list"]);
  settled(&mut app);
  let b = spot(&app, "pick:1").expect("model b in the popover");
  assert!(b.y < model.y, "above the status line");
  app.pointer_down(b, Modifiers::NONE, 0, &mut clip);
  let out = app.outbox();
  assert_eq!(methods(&out), ["model/set"]);
  assert_eq!(out[0].params["model"], "b");
  assert!(!app.popover_open());
}

#[test]
fn the_mode_popover_picks_with_keys_and_closes_on_a_click_outside() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  assert!(app.click("status:mode"));
  settled(&mut app);
  assert!(spot(&app, "mode-pick:0").is_some());
  // A click anywhere else closes it, choosing nothing.
  let outside = Vec2::new(850.0, 120.0);
  assert_eq!(
    app.hit(outside).as_deref(),
    Some(gloomy_core::overlay::POPOVER_DISMISS_ACTION)
  );
  app.pointer_down(outside, Modifiers::NONE, 0, &mut clip);
  assert!(!app.popover_open());
  assert!(app.outbox().is_empty());
  // Again, with the keys: ask is highlighted, down twice is yolo.
  assert!(app.click("status:mode"));
  app.input(&key(Key::Down), &mut clip);
  app.input(&key(Key::Down), &mut clip);
  app.input(&key(Key::Enter), &mut clip);
  assert_eq!(app.outbox()[0].params["mode"], "yolo");
  assert!(!app.popover_open());
}

#[test]
fn a_merge_from_a_helper_tab_is_reviewed_in_that_tab() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.pump([event(json!({"type": "helper_update", "name": "login",
    "workspace": "p-login", "state": "done"}))]);
  app.model.select_tab(1);
  settled(&mut app);
  assert!(app.click("helper:merge"));
  assert_eq!(methods(&app.outbox()), ["helpers/merge"]);
  app.pump([event(json!({"type": "approval_requested", "id": 9,
    "title": "merge helper p-login", "summary": "Merge (1 file)",
    "diff": "+x\n", "verb": "merge?", "class": "merge",
    "target": "merge call", "answers": ["yes", "no", "decline"]}))]);
  settled(&mut app);
  assert_eq!(app.model.approval_tab(), Some(&Tab::Helper("login".into())));
  assert!(
    spot(&app, "approve:y").is_some(),
    "the card in the helper tab"
  );
  assert!(spot(&app, "approval:show").is_none());
  app.input(&InputEvent::typed('y'), &mut clip);
  let out = app.outbox();
  assert_eq!(methods(&out), ["approval/answer"]);
  assert_eq!(out[0].params, json!({"id": 9, "decision": "yes"}));
  // The answer shows in the helper's transcript, not in main's.
  app.pump([event(json!({"type": "approval_resolved", "id": 9,
    "decision": "yes"}))]);
  let answered = |t: &Transcript| {
    t.items().iter().any(|i| {
      matches!(
        i.entry,
        Entry::Approval {
          decision: Some(_),
          ..
        }
      )
    })
  };
  assert!(answered(&app.model.helper("login").unwrap().transcript));
  assert!(!answered(&app.model.main));
}

#[test]
fn a_question_in_another_tab_shows_a_bar_that_leads_there() {
  let mut app = ready();
  // The server sends the helpers' questions to this window.
  if let Some(s) = &mut app.model.server {
    s.capabilities.helper_approvals = true;
  }
  app.pump([
    event(json!({"type": "helper_update", "name": "deps",
      "workspace": "p-deps", "state": "running"})),
    event(
      json!({"type": "helper", "name": "deps", "workspace": "p-deps",
      "event": {"type": "approval_requested", "id": 1,
        "title": "edit_file Cargo.toml", "verb": "apply?", "class": "edit",
        "target": "edit of Cargo.toml", "answers": ["yes", "no"]}}),
    ),
  ]);
  settled(&mut app);
  assert_eq!(app.model.tab, Tab::Main);
  assert!(spot(&app, "approve:y").is_none());
  let bar = spot(&app, "approval:show").expect("the bar");
  let mut clip = MemoryClipboard::new();
  app.pointer_down(bar, Modifiers::NONE, 0, &mut clip);
  assert_eq!(app.model.tab, Tab::Helper("deps".into()));
  settled(&mut app);
  assert!(spot(&app, "approve:y").is_some());
}

#[test]
fn only_dropping_a_helper_is_a_modal_dialog() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.pump([event(json!({"type": "helper_update", "name": "login",
    "workspace": "p-login", "state": "done"}))]);
  app.model.select_tab(1);
  settled(&mut app);
  assert!(app.click("helper:drop"));
  settled(&mut app);
  assert!(app.modal());
  // Keys and clicks go to the dialog only.
  typed(&mut app, "x", &mut clip);
  assert!(app.composer.is_empty());
  app.input(&key(Key::Escape), &mut clip);
  assert!(!app.modal());
  assert!(app.outbox().is_empty());
}
