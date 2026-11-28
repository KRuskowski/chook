//! The app with scripted protocol lines: keys, clicks and the cards of
//! the transcript, without a window.

use super::*;
use gloomy_core::clipboard::MemoryClipboard;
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
  assert!(app.modal());
  // Typing goes to the dialog, not the composer.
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
  assert!(!app.modal());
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
  app.pointer_down(hit, Modifiers::NONE, 0);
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
  assert!(!app.modal());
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
  assert_eq!(n, app.shown().len());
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
