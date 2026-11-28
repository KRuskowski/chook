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

/// The window position of a point inside the first message card.
fn first_message_point(app: &mut App) -> Vec2 {
  let Some(Widget::VirtualList { bounds, .. }) =
    find_list_mut(&mut app.ui, LIST_ID)
  else {
    panic!("no transcript")
  };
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
  // A click on the mode goes to the next one.
  let mut clip = MemoryClipboard::new();
  app.pointer_down(mode, Modifiers::NONE, 0, &mut clip);
  assert_eq!(app.outbox()[0].params["mode"], "auto-edit");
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
  assert!(app.modal());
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
  assert!(app.modal());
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
