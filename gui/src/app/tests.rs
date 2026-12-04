//! The app with scripted protocol lines: keys, clicks and the cards of
//! the transcript, without a window.

use super::*;
use crate::model::PickRow;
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
fn stop_on_the_main_view_stops_helpers_that_work_after_the_answer() {
  let mut app = ready_with_helpers();
  let mut clip = MemoryClipboard::new();
  assert_eq!(app.send_or_stop(), "send");
  // The answer is done; two helpers still work.
  app.pump([
    helper_update("api", "running"),
    helper_update("docs", "queued"),
  ]);
  app.frame(size(), 0.0);
  assert_eq!(app.send_or_stop(), "cancel");
  assert_eq!(app.stop_tip(), "Stop the helpers (2) <kbd>Esc</kbd>");
  assert!(!app.verb_shown(), "the main agent itself does not work");
  app.outbox();
  // The button: turn/cancel, and a note says what it stopped.
  click_at(&mut app, "cancel", &mut clip);
  let out = app.outbox();
  assert_eq!(methods(&out), ["turn/cancel"]);
  let before = app.toasts.toasts().len();
  app.pump([line(json!({"jsonrpc": "2.0", "id": out[0].id, "result": {
    "turn": false, "helpers": ["api", "docs"]}}))]);
  let toasts = app.toasts.toasts();
  assert_eq!(toasts.len(), before + 1);
  assert!(
    toasts
      .last()
      .unwrap()
      .text
      .contains("stopped: 2 helpers (api, docs)"),
    "{:?}",
    toasts.last().unwrap().text
  );
  // Esc on the main view does the same.
  app.input(&key(Key::Escape), &mut clip);
  assert_eq!(methods(&app.outbox()), ["turn/cancel"]);
  // Stopped: Send again, and Esc has nothing to stop.
  app.pump([
    helper_update("api", "interrupted"),
    helper_update("docs", "interrupted"),
  ]);
  app.frame(size(), 0.0);
  app.outbox();
  assert_eq!(app.send_or_stop(), "send");
  assert_eq!(app.stop_tip(), "Stop (<kbd>Esc</kbd>)");
  app.input(&key(Key::Escape), &mut clip);
  assert!(app.outbox().is_empty());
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

/// A command that runs without the sandbox: every one asks, so the card
/// says so and has no Session or Always; `s` and `p` send nothing.
#[test]
fn an_unconfined_command_has_only_yes_no_and_deny() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.pump([event(json!({"type": "approval_requested", "id": 4,
    "title": "run `cargo test`",
    "summary": "Run in . · runs without the sandbox: chook asks for every \
                such command",
    "diff": "cargo test", "verb": "run?", "class": "run",
    "target": "run of this exact command", "unconfined": true,
    "answers": ["yes", "no", "decline", "quit"]}))]);
  settled(&mut app);
  assert!(spot(&app, "approve:y").is_some());
  assert!(spot(&app, "approve:n").is_some());
  assert!(spot(&app, "approve:d").is_some());
  assert!(spot(&app, "approve:s").is_none());
  assert!(spot(&app, "approve:p").is_none());
  let all = texts(&app);
  assert!(
    all.iter().any(|t| t.contains("No sandbox for this command")
      && t.contains("chook asks before every command")),
    "{all:#?}"
  );
  for c in ['s', 'p'] {
    app.input(&InputEvent::typed(c), &mut clip);
    app.frame(size(), 0.0);
    assert!(app.outbox().is_empty(), "{c} sent an answer");
  }
  app.input(&InputEvent::typed('y'), &mut clip);
  let out = app.outbox();
  assert_eq!(out[0].params, json!({"id": 4, "decision": "yes"}));
}

#[test]
fn a_question_at_a_limit_is_a_card_with_its_answers() {
  // The transcript's cards, as the list holds them.
  fn shows(app: &mut App, action: &str) -> bool {
    let Some(Widget::VirtualList { items, .. }) =
      find_list_mut(&mut app.ui, LIST_ID)
    else {
      return false;
    };
    let mut found = false;
    for item in items.iter() {
      walk(item, &mut |w| {
        if let Widget::Button { action: a, .. } = w
          && a == action
        {
          found = true;
        }
      });
    }
    found
  }
  let mut app = ready();
  let asked = |id: u64| {
    event(json!({"type": "continue_requested", "id": id,
      "reason": "rounds", "rounds": 200,
      "text": "chook has used 200 rounds of tools on this question. Keep \
               going?", "more": "another 200 rounds"}))
  };
  app.pump([
    event(json!({"type": "user_message", "text": "look around"})),
    asked(5),
  ]);
  settled(&mut app);
  assert!(shows(&mut app, "continue:5:go"));
  assert!(shows(&mut app, "continue:5:stop"));
  assert!(app.click("continue:5:go"));
  let out = app.outbox();
  assert_eq!(methods(&out), ["turn/continue"]);
  assert_eq!(out[0].params, json!({"id": 5, "keep_going": true}));
  app.pump([
    event(json!({"type": "continue_resolved", "id": 5, "keep_going": true})),
    asked(6),
  ]);
  settled(&mut app);
  // Answered, the first card has no buttons any more.
  assert!(!shows(&mut app, "continue:5:go"));
  assert!(shows(&mut app, "continue:6:stop"));
  assert!(app.click("continue:6:stop"));
  let out = app.outbox();
  assert_eq!(out[0].params, json!({"id": 6, "keep_going": false}));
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
  // Typing searches; Tab goes to the name.
  app.input(&key(Key::Tab), &mut clip);
  typed(&mut app, "release", &mut clip);
  app.input(&key(Key::Enter), &mut clip);
  let out = app.outbox();
  assert_eq!(methods(&out), ["session/rename"]);
  assert_eq!(out[0].params["name"], "release");
  app.input(&key(Key::Escape), &mut clip);
  assert!(!app.popover_open());
}

/// A `session/list` and a `history/search` answer for the sessions
/// popover just opened (`out`: what it sent).
fn sessions_answered(app: &mut App, out: &[Request], enabled: bool) {
  assert_eq!(methods(out), ["session/list", "history/search"]);
  app.pump([
    line(
      json!({"jsonrpc": "2.0", "id": out[0].id, "result": {"sessions": [
      {"id": "s1", "title": "Release checklist", "updated":
        "2026-11-20T10:00:00+01:00", "model": "a", "provider": "p",
        "messages": 8},
      {"id": "s2", "title": "Staging database", "updated":
        "2026-11-19T10:00:00+01:00", "model": "a", "provider": "p",
        "messages": 4}]}}),
    ),
    line(json!({"jsonrpc": "2.0", "id": out[1].id, "result": {
      "enabled": enabled, "mode": if enabled { "project" } else { "off" },
      "meaning": false, "hits": []}})),
  ]);
}

#[test]
fn the_sessions_field_filters_titles_and_searches_what_was_said() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.input(&InputEvent::key(Key::char('o'), Modifiers::CTRL), &mut clip);
  let out = app.outbox();
  sessions_answered(&mut app, &out, true);
  app.frame(size(), 0.0);
  typed(&mut app, "port", &mut clip);
  // No title has it; the history is asked, once per change.
  let out = app.outbox();
  assert_eq!(methods(&out).last().unwrap(), "history/search");
  assert_eq!(out.last().unwrap().params["query"], "port");
  assert!(app.model.sessions_rows().is_empty());
  app.pump([line(json!({"jsonrpc": "2.0", "id": out.last().unwrap().id,
    "result": {"enabled": true, "mode": "project", "meaning": false,
      "hits": [{"conversation": "s2", "title": "Staging database",
        "created": "2026-11-19T10:00:00+01:00", "project": "p",
        "message": 3, "role": "user", "first_line": 1, "last_line": 1,
        "text": "The staging database listens on port 6543.", "score": 3.2,
        "words": ["port"], "meaning": false}]}}))]);
  app.frame(size(), 0.0);
  let rows = app.model.sessions_rows();
  assert_eq!(rows.len(), 1);
  assert_eq!(rows[0].id(), "s2");
  let shown = overlay_texts(&app);
  assert!(
    shown.iter().any(|t| t == "Said in earlier conversations"),
    "{shown:?}"
  );
  assert!(shown.iter().any(|t| t.contains("Search titles and what")));
  // Enter resumes the conversation it was said in.
  app.input(&key(Key::Enter), &mut clip);
  let out = app.outbox();
  assert_eq!(methods(&out), ["session/resume"]);
  assert_eq!(out[0].params["id"], "s2");
}

#[test]
fn without_the_history_the_sessions_field_filters_titles_only() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.input(&InputEvent::key(Key::char('o'), Modifiers::CTRL), &mut clip);
  let out = app.outbox();
  sessions_answered(&mut app, &out, false);
  app.frame(size(), 0.0);
  let shown = overlay_texts(&app);
  assert!(shown.iter().any(|t| t == "Search titles"), "{shown:?}");
  typed(&mut app, "stag", &mut clip);
  assert!(app.outbox().is_empty(), "nothing to ask");
  let rows = app.model.sessions_rows();
  assert_eq!(rows.len(), 1);
  assert_eq!(rows[0].id(), "s2");
  app.input(&key(Key::Enter), &mut clip);
  assert_eq!(app.outbox()[0].params["id"], "s2");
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
  // Only the cards: the chick works in its own line above the field.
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
  assert_eq!(
    app.open_request.as_ref().map(|l| l.dir.as_path()),
    Some(Path::new("/p"))
  );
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
  assert_eq!(app.open_request, Some(Launch::folder(&here)));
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
fn the_status_line_leaves_working_to_the_conversation() {
  let mut app = ready();
  app.pump([event(
    json!({"type": "status_changed", "model": "a", "provider": "p",
           "mode": "ask", "tools": true, "busy": true, "helpers": []}),
  )]);
  assert!(app.model.busy());
  let line = view::status_line(&app.model, &app.theme);
  assert!(!line.text().contains("working"), "{}", line.text());
}

#[test]
fn the_status_line_gives_way_beside_the_sidebar() {
  let mut app = ready();
  app.pump([event(
    json!({"type": "status_changed", "model": "a", "provider": "p",
           "mode": "ask", "tools": true, "busy": false,
           "helpers": ["docs", "tests"]}),
  )]);
  let all = view::status_pieces(&app.model, &app.theme);
  let actions = |ps: &[view::StatusPiece]| -> Vec<&'static str> {
    ps.iter().filter_map(|p| p.action).collect()
  };
  assert!(
    actions(&all).contains(&"status:helpers"),
    "{:?}",
    actions(&all)
  );
  let roomy = view::fit_status(
    view::status_pieces(&app.model, &app.theme),
    10_000.0,
    20.0,
    12.5,
  );
  assert_eq!(actions(&roomy), actions(&all));
  let tight = view::fit_status(
    view::status_pieces(&app.model, &app.theme),
    120.0,
    20.0,
    12.5,
  );
  let kept = actions(&tight);
  assert!(!kept.contains(&"status:helpers"), "{kept:?}");
  assert!(kept.contains(&"status:model"), "{kept:?}");
  assert!(kept.contains(&"status:mode"), "{kept:?}");
}

#[test]
fn the_conversation_stays_put_when_chook_stops_working() {
  let mut app = with_messages();
  let status = |busy: bool| {
    event(
      json!({"type": "status_changed", "model": "a", "provider": "p",
                 "mode": "ask", "tools": true, "busy": busy,
                 "helpers": []}),
    )
  };
  let list = |app: &App| {
    let b = absolute_bounds(&app.ui, &app.interaction, LIST_ID)
      .expect("no transcript");
    (b.y, b.height)
  };
  app.pump([status(true)]);
  app.frame(size(), 0.0);
  assert!(app.verb_shown());
  let working = list(&app);
  app.pump([status(false)]);
  app.frame(size(), 0.0);
  assert!(!app.verb_shown());
  assert_eq!(list(&app), working);
  // The transcript holds only the conversation, never the chick's row.
  let n = |app: &mut App| match find_list_mut(&mut app.ui, LIST_ID) {
    Some(Widget::VirtualList { items, .. }) => items.len(),
    _ => 0,
  };
  let idle = n(&mut app);
  app.pump([status(true)]);
  app.frame(size(), 0.0);
  assert_eq!(n(&mut app), idle);
}

/// A note as `memory/list` lists it.
fn mem_fact(name: &str, layer: &str, region: &str) -> Value {
  json!({"name": name, "kind": "note", "region": region,
         "region_label": format!("{region} p"), "layer": layer,
         "description": format!("about {name}"), "importance": 1,
         "source": "main", "created": "2026-11-28T09:00:00Z",
         "updated": "2026-11-28T09:00:00Z", "use_count": 0,
         "superseded": false, "links": 0})
}

/// Answers the app's `memory/list` requests from `all`, as the engine
/// pages them; returns the other requests.
fn mem_serve(app: &mut App, all: &[Value]) -> Vec<Request> {
  let mut rest = Vec::new();
  for r in app.outbox() {
    if r.method != "memory/list" {
      rest.push(r);
      continue;
    }
    let offset = r.params["offset"].as_u64().unwrap_or(0) as usize;
    let limit = r.params["limit"].as_u64().unwrap_or(500) as usize;
    let page: Vec<Value> =
      all.iter().skip(offset).take(limit).cloned().collect();
    let id = serde_json::to_value(&r.id).unwrap();
    app.pump([line(json!({"jsonrpc": "2.0", "id": id, "result": {
      "facts": page, "total": all.len(), "offset": offset,
      "regions": [
        {"kind": "agent", "label": "agent main", "facts": 1,
         "writable": true, "id": "a"},
        {"kind": "project", "label": "project p", "facts": 2,
         "writable": true, "id": "p"},
        {"kind": "global", "label": "global", "facts": 0,
         "writable": true, "id": "g"}],
      "enabled": true}}))]);
  }
  rest
}

/// Three notes: `tabs` (agent), `short` and `bench` (project).
fn three_notes() -> Vec<Value> {
  vec![
    mem_fact("tabs", "a", "agent"),
    mem_fact("short", "p", "project"),
    mem_fact("bench", "p", "project"),
  ]
}

/// The memory view open on `all`.
fn memory_app_with(all: &[Value]) -> (App, MemoryClipboard) {
  let mut app = ready();
  let clip = MemoryClipboard::new();
  app.click("memory");
  let rest = mem_serve(&mut app, all);
  assert_eq!(methods(&rest), ["memory/layers"]);
  app.frame(size(), 0.0);
  mem_serve(&mut app, all);
  app.frame(size(), 0.0);
  (app, clip)
}

fn memory_app() -> (App, MemoryClipboard) {
  memory_app_with(&three_notes())
}

#[test]
fn the_memory_view_takes_the_conversations_place() {
  let (mut app, mut clip) = memory_app();
  assert!(app.model.memory().is_some());
  // The search box has the keys; it searches once typing pauses.
  typed(&mut app, "tabs", &mut clip);
  assert!(app.outbox().is_empty(), "not while typing");
  assert!(app.next_poll().is_some(), "the window wakes for it");
  app.frame(size(), 0.1);
  assert!(app.outbox().is_empty());
  app.frame(size(), 0.2);
  let out = app.outbox();
  assert_eq!(methods(&out), ["memory/list"]);
  assert_eq!(out[0].params["query"], "tabs");
  // Esc steps back: the search first (everything listed again), then
  // the view.
  app.input(&key(Key::Escape), &mut clip);
  assert!(app.mem_search.is_empty());
  let out = app.outbox();
  assert!(out[0].params.get("query").is_none(), "{:?}", out[0].params);
  assert!(app.model.memory().is_some());
  app.input(&key(Key::Escape), &mut clip);
  assert!(app.model.memory().is_none());
  // Ctrl+Shift+M opens it again, and closes it.
  app.input(
    &InputEvent::key(Key::Character("m".into()), Modifiers::CTRL_SHIFT),
    &mut clip,
  );
  assert!(app.model.memory().is_some());
}

/// The rows of the memory list on show in the last layout.
fn mem_visible(app: &mut App) -> std::ops::Range<usize> {
  match find_list_mut(&mut app.ui, crate::view::memory::MEM_LIST_ID) {
    Some(Widget::VirtualList { state, .. }) => state.visible_range(),
    _ => 0..0,
  }
}

#[test]
fn the_memory_list_works_with_the_keyboard() {
  let all: Vec<Value> = (0..300)
    .map(|i| mem_fact(&format!("note-{i:03}"), "p", "project"))
    .collect();
  let (mut app, mut clip) = memory_app_with(&all);
  // Down from the search box: the first note, selected and shown.
  app.input(&key(Key::Down), &mut clip);
  let out = app.outbox();
  assert_eq!(methods(&out), ["memory/get"]);
  assert_eq!(out[0].params["name"], "@p/note-000");
  let v = |app: &App| app.model.memory().unwrap().clone();
  assert_eq!(v(&app).cursor, Some(0));
  app.input(&key(Key::Down), &mut clip);
  app.input(&InputEvent::key(Key::Down, Modifiers::SHIFT), &mut clip);
  app.input(&InputEvent::key(Key::Down, Modifiers::SHIFT), &mut clip);
  assert_eq!(v(&app).selected.len(), 3);
  assert_eq!(v(&app).cursor, Some(3));
  // A page down moves by what fits, and the list follows the cursor.
  app.frame(size(), 0.0);
  app.input(&key(Key::PageDown), &mut clip);
  let at = v(&app).cursor.unwrap();
  assert!(at > 8, "a page moves far: {at}");
  app.frame(size(), 0.0);
  let shown = mem_visible(&mut app);
  assert!(shown.contains(&at), "{at} not in {shown:?}");
  // End: the last note, its page asked for, shown when it comes.
  app.input(&key(Key::End), &mut clip);
  app.frame(size(), 0.0);
  mem_serve(&mut app, &all);
  app.frame(size(), 0.0);
  assert_eq!(v(&app).cursor, Some(299));
  assert_eq!(v(&app).shown.as_deref(), Some("@p/note-299"));
  let shown = mem_visible(&mut app);
  assert!(shown.contains(&299), "{shown:?}");
  // Home, then letters jump to a name.
  app.input(&key(Key::Home), &mut clip);
  assert_eq!(v(&app).cursor, Some(0));
  typed(&mut app, "note-02", &mut clip);
  assert_eq!(v(&app).cursor, Some(20));
  // Ctrl+A selects every note; Esc drops the selection, then the note.
  app.input(
    &InputEvent::key(Key::Character("a".into()), Modifiers::CTRL),
    &mut clip,
  );
  assert_eq!(v(&app).selected.len(), 300);
  app.input(&key(Key::Escape), &mut clip);
  assert!(v(&app).selected.len() <= 1);
  // Ctrl+F (or /) goes back to the search box.
  app.input(
    &InputEvent::key(Key::Character("f".into()), Modifiers::CTRL),
    &mut clip,
  );
  assert!(app.focus_is(crate::view::memory::MEM_SEARCH_ID));
}

#[test]
fn rows_are_selected_with_the_mouse_and_forgotten_after_one_question() {
  let (mut app, mut clip) = memory_app();
  // A press without a move is a click: the note in full.
  let pos = center(&app, "memrow:1");
  app.pointer_down(pos, Modifiers::default(), 0, &mut clip);
  app.pointer_up(pos);
  let out = app.outbox();
  assert_eq!(methods(&out), ["memory/get"]);
  let v = |app: &App| app.model.memory().unwrap().clone();
  assert_eq!(v(&app).shown.as_deref(), Some("@p/short"));
  // Ctrl adds one; Shift selects the range from the last click.
  app.frame(size(), 0.0);
  let p0 = center(&app, "memrow:0");
  app.pointer_down(p0, Modifiers::CTRL, 0, &mut clip);
  app.pointer_up(p0);
  app.frame(size(), 0.0);
  let p2 = center(&app, "memrow:2");
  app.pointer_down(p2, Modifiers::SHIFT, 0, &mut clip);
  app.pointer_up(p2);
  assert_eq!(v(&app).selected.len(), 3);
  // Del asks once for all of them; Enter says yes: one request.
  app.frame(size(), 0.0);
  app.input(&key(Key::Delete), &mut clip);
  assert!(v(&app).confirm_forget);
  assert!(app.outbox().is_empty());
  app.frame(size(), 0.0);
  assert!(find_action(&app.ui, "mem-forget-yes"), "the question shows");
  app.input(&key(Key::Enter), &mut clip);
  let out = app.outbox();
  assert_eq!(methods(&out), ["memory/forget_many"]);
  assert_eq!(
    out[0].params,
    json!({"names": ["@a/tabs", "@p/bench", "@p/short"]})
  );
  assert!(!v(&app).confirm_forget);
}

/// Whether a button reports `action` in `w`.
fn find_action(w: &Widget, action: &str) -> bool {
  match w {
    Widget::Button { action: a, .. } => a == action,
    Widget::Container { children, .. } => {
      children.iter().any(|c| find_action(c, action))
    }
    Widget::VirtualList { items, .. } => {
      items.iter().any(|c| find_action(c, action))
    }
    _ => false,
  }
}

#[test]
fn selected_rows_move_in_bulk_and_a_dragged_row_lands_on_a_layer() {
  let (mut app, mut clip) = memory_app();
  app.click("memrow:1");
  app.frame(size(), 0.0);
  let p2 = center(&app, "memrow:2");
  app.pointer_down(p2, Modifiers::CTRL, 0, &mut clip);
  app.pointer_up(p2);
  app.outbox();
  // Wider: both project notes to global.
  assert!(app.click("mem-promote"));
  let out = app.outbox();
  assert_eq!(methods(&out), ["memory/move"]);
  assert_eq!(
    out[0].params,
    json!({"names": ["@p/bench", "@p/short"], "to": "global"})
  );
  // A row dragged onto a layer on the left (the note closed: a narrow
  // window shows the layers beside the list only).
  app.model.memory_unselect();
  app.model.memory_show(None);
  app.frame(size(), 0.0);
  let from = center(&app, "memrow:0");
  let to = center(&app, "memcol:p");
  app.pointer_move(from);
  app.pointer_down(from, Modifiers::default(), 0, &mut clip);
  // A small wobble is no drag yet.
  app.pointer_move(Vec2::new(from.x + 2.0, from.y));
  assert!(app.mem_drag().is_none());
  app.pointer_move(to);
  app.frame(size(), 0.0);
  let d = app.mem_drag().unwrap();
  assert_eq!((d.from.as_str(), d.over.as_deref()), ("a", Some("p")));
  assert!(app.overlay.is_some(), "the ghost follows the pointer");
  app.pointer_up(to);
  let out = app.outbox();
  assert_eq!(methods(&out), ["memory/move"]);
  assert_eq!(out[0].params, json!({"names": ["@a/tabs"], "layer": "p"}));
  // Dropped on its own layer: nothing moves.
  app.frame(size(), 0.0);
  let own = center(&app, "memcol:a");
  app.pointer_down(from, Modifiers::default(), 0, &mut clip);
  app.pointer_move(own);
  app.pointer_up(own);
  assert!(app.outbox().is_empty());
}

#[test]
fn filters_and_columns_ask_for_a_new_list() {
  let (mut app, _clip) = memory_app();
  app.outbox();
  assert!(app.click("memfilter:layer:p"));
  assert!(app.click("memfilter:kind:reminder"));
  assert!(app.click("memfilter:rem:due"));
  assert!(app.click("memsort:updated"));
  let out = app.outbox();
  let last = &out.last().unwrap().params;
  assert_eq!(last["layer"], "p");
  assert_eq!(last["kinds"], json!(["reminder"]));
  assert_eq!(last["reminders"], "due");
  assert_eq!(last["sort"], "updated");
  assert_eq!(last["desc"], true);
  // The same filter again widens the list.
  assert!(app.click("memfilter:kind:reminder"));
  let out = app.outbox();
  assert!(out[0].params.get("kinds").is_none());
  assert!(app.click("memfilter:clear"));
  let out = app.outbox();
  assert!(out[0].params.get("layer").is_none());
}

#[test]
fn the_note_form_works_with_the_keyboard() {
  let (mut app, mut clip) = memory_app();
  app.outbox();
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
  // Esc leaves a form, not the view.
  assert!(app.click("mem-new"));
  app.input(&key(Key::Escape), &mut clip);
  assert!(app.model.memory_form().is_none());
  assert!(app.model.memory().is_some());
  assert!(!app.modal());
}

#[test]
fn a_narrow_window_gives_the_note_the_room_of_the_filters() {
  let (mut app, _clip) = memory_app();
  let width = |app: &App, id: &str| {
    gloomy_core::text_area::absolute_bounds(&app.ui, &app.interaction, id)
      .map(|b| b.width)
      .unwrap_or(0.0)
  };
  app.frame(Vec2::new(860.0, 700.0), 0.0);
  assert!(width(&app, "mem-left") > 0.0);
  assert!(app.click("memrow:0"));
  app.frame(Vec2::new(860.0, 700.0), 0.0);
  assert_eq!(width(&app, "mem-left"), 0.0);
  assert!(width(&app, "mem-pane") >= 280.0);
  assert!(width(&app, "mem-center") >= 240.0);
}

/// The middle of the widget `id` on screen.
fn center(app: &App, id: &str) -> Vec2 {
  let b =
    gloomy_core::text_area::absolute_bounds(&app.ui, &app.interaction, id)
      .unwrap_or_else(|| panic!("no {id}"));
  Vec2::new(b.x + b.width / 2.0, b.y + b.height / 2.0)
}

#[test]
fn a_workspace_shows_from_the_sidebar_and_asks_before_drop() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  assert!(!app.sidebar_shown());
  // Ctrl+Shift+W: the sidebar comes out with the workspaces, fresh.
  app.input(
    &InputEvent::key(Key::char('w'), Modifiers::CTRL_SHIFT),
    &mut clip,
  );
  assert!(app.sidebar_shown());
  assert!(app.settings_changed, "remembered");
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
  settled(&mut app);
  // Its entry, found where it is drawn, shows its view.
  let at = spot(&app, "side:1").expect("the workspace's entry");
  app.pointer_down(at, Modifiers::NONE, 0, &mut clip);
  app.pointer_up(at);
  assert_eq!(app.model.tab, Tab::Workspace("p-x".into()));
  assert_eq!(methods(&app.outbox()), ["workspaces/get"]);
  app.frame(size(), 0.0);
  assert!(app.click("ws-drop"));
  app.frame(size(), 0.0);
  // Esc keeps it.
  app.input(&key(Key::Escape), &mut clip);
  assert_eq!(app.model.workspaces.stage, WorkspaceStage::List);
  assert!(app.outbox().is_empty());
  assert!(app.click("ws-drop"));
  app.input(&key(Key::Enter), &mut clip);
  let out = app.outbox();
  assert_eq!(methods(&out), ["workspaces/drop"]);
  assert_eq!(out[0].params["name"], "p-x");
  // Rename: in the header, the field starts with the short name.
  assert!(app.click("ws-rename"));
  assert_eq!(app.ws_text, "x");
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
  match w {
    Widget::Container { children, .. } => {
      for c in children {
        walk(c, f);
      }
    }
    Widget::VirtualList { items, .. } => {
      for c in items {
        walk(c, f);
      }
    }
    _ => {}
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

// The sidebar, the sessions in tabs, keycaps.

/// The `initialize` answer of a server with helpers.
fn init_with_helpers() -> Incoming {
  line(json!({"jsonrpc": "2.0", "id": 1, "result": {
    "protocol_version": 1, "server_version": "0.1.0",
    "capabilities": {"approvals": true, "helpers": true,
                     "reasoning": false, "helper_approvals": true},
    "models": [{"id": "a", "levels": [], "current": true}],
    "status": {"model": "a", "provider": "p", "mode": "ask",
               "tools": true, "busy": false, "helpers": []},
    "sandbox": {"root": "/p", "locked": true, "lock": "Landlock",
                "helpers": true}}}))
}

/// An app whose server has helpers and answered `initialize`.
fn ready_with_helpers() -> App {
  let mut app = App::session(size(), Path::new("/p"));
  app.outbox();
  app.pump([
    init_with_helpers(),
    event(json!({"type": "session_started", "resumed": false,
                 "messages": 0})),
  ]);
  app.outbox();
  app.frame(size(), 0.0);
  app
}

fn helper_update(name: &str, state: &str) -> Incoming {
  event(json!({"type": "helper_update", "name": name,
    "workspace": format!("p-{name}"), "state": state}))
}

fn helper_event(name: &str, e: Value) -> Incoming {
  event(json!({"type": "helper", "name": name,
    "workspace": format!("p-{name}"), "event": e}))
}

/// Every text and placeholder in the popover or dialog on show.
fn overlay_texts(app: &App) -> Vec<String> {
  let mut out = Vec::new();
  if let Some(o) = &app.overlay {
    walk(o, &mut |w| match w {
      Widget::Label { text, .. } | Widget::Button { text, .. } => {
        out.push(text.clone())
      }
      Widget::TextArea { placeholder, .. } => out.push(placeholder.clone()),
      _ => {}
    });
  }
  out
}

/// Every text in the main tree, markup included.
fn texts(app: &App) -> Vec<String> {
  let mut out = Vec::new();
  walk(&app.ui, &mut |w| match w {
    Widget::Label { text, .. } | Widget::Button { text, .. } => {
      out.push(text.clone())
    }
    _ => {}
  });
  out
}

fn chord(app: &mut App, c: &str, clip: &mut MemoryClipboard) {
  let c = gloomy_core::input::Chord::parse(c).unwrap();
  app.input(
    &InputEvent::Key {
      key: c.key,
      mods: c.mods,
      text: None,
    },
    clip,
  );
}

fn click_at(app: &mut App, action: &str, clip: &mut MemoryClipboard) {
  let at = spot(app, action).unwrap_or_else(|| panic!("no {action} shown"));
  app.pointer_down(at, Modifiers::NONE, 0, clip);
  app.pointer_up(at);
}

#[test]
fn the_first_helper_brings_out_the_sidebar_and_a_click_shows_it() {
  let mut app = ready_with_helpers();
  let mut clip = MemoryClipboard::new();
  assert!(!app.sidebar_shown(), "hidden until there is a helper");
  app.pump([
    helper_update("docs", "running"),
    helper_event("docs", json!({"type": "user_message", "text": "docs"})),
    helper_event(
      "docs",
      json!({"type": "tool_started", "id": "t", "tool": "read",
             "label": "reading src/lib.rs"}),
    ),
  ]);
  assert!(app.sidebar_shown());
  assert!(
    !app.settings_changed,
    "shown for the helper, not remembered"
  );
  settled(&mut app);
  // The entry says what the helper does now.
  assert!(
    texts(&app)
      .iter()
      .any(|t| t.contains("reading src/lib.rs…"))
  );
  click_at(&mut app, "side:1", &mut clip);
  assert_eq!(app.model.tab, Tab::Helper("docs".into()));
  // Ctrl and Alt with a digit jump to entries.
  chord(&mut app, "ctrl+1", &mut clip);
  assert_eq!(app.model.tab, Tab::Main);
  chord(&mut app, "alt+2", &mut clip);
  assert_eq!(app.model.tab, Tab::Helper("docs".into()));
  chord(&mut app, "ctrl+9", &mut clip);
  assert_eq!(app.model.tab, Tab::Helper("docs".into()), "no ninth entry");
}

#[test]
fn a_sidebar_entry_offers_its_actions_on_hover_and_right_click() {
  let mut app = ready_with_helpers();
  let mut clip = MemoryClipboard::new();
  app.pump([helper_update("docs", "running")]);
  app.outbox();
  settled(&mut app);
  // No buttons until the pointer is on the entry.
  assert!(spot(&app, "side-act:cancel:1").is_none());
  let entry = spot(&app, "side:1").unwrap();
  app.pointer_move(entry);
  settled(&mut app);
  click_at(&mut app, "side-act:cancel:1", &mut clip);
  assert_eq!(methods(&app.outbox()), ["helpers/cancel"]);
  // Done: merge, resume, rename and drop; on a right click too.
  app.pump([helper_update("docs", "done")]);
  app.outbox();
  settled(&mut app);
  let verbs: Vec<&str> = app.entry_actions(1).iter().map(|a| a.0).collect();
  assert_eq!(verbs, ["show", "merge", "resume", "rename", "drop"]);
  app.right_click(entry);
  let menu = app.menu.clone().expect("the entry's menu");
  assert!(menu.contains("side-act:merge:1"));
  assert!(menu.contains("side-act:drop:1"));
  app.frame(size(), 0.0);
  click_at(&mut app, "side-act:merge:1", &mut clip);
  assert!(app.menu.is_none());
  let out = app.outbox();
  assert_eq!(methods(&out), ["helpers/merge"]);
  assert_eq!(app.model.tab, Tab::Helper("docs".into()), "shown first");
  // Drop asks in a dialog; rename types the name in the header.
  app.entry_action("drop", 1);
  assert!(app.modal());
  app.model.close_dialog();
  app.entry_action("rename", 1);
  assert_eq!(app.helper_name, "docs");
  assert_eq!(app.interaction.focused_id.as_deref(), Some(HELPER_NAME_ID));
}

#[test]
fn a_waiting_helper_is_marked_in_the_sidebar() {
  let mut app = ready_with_helpers();
  app.pump([
    helper_update("docs", "running"),
    helper_event(
      "docs",
      json!({"type": "approval_requested", "id": 7,
        "title": "edit_file a.rs", "summary": "", "diff": "",
        "verb": "apply?", "class": "edit", "target": "edit of a.rs",
        "answers": ["yes", "no"]}),
    ),
  ]);
  settled(&mut app);
  assert!(
    texts(&app)
      .iter()
      .any(|t| t.contains("waits for your answer"))
  );
}

#[test]
fn the_sidebar_hides_remembers_and_its_edge_drags() {
  let mut app = ready_with_helpers();
  let mut clip = MemoryClipboard::new();
  chord(&mut app, "ctrl+b", &mut clip);
  assert!(app.sidebar_shown());
  assert!(std::mem::take(&mut app.settings_changed));
  settled(&mut app);
  let w0 = app.settings.sidebar_width;
  let edge = spot(&app, "sidebar:resize").expect("the edge");
  app.pointer_down(edge, Modifiers::NONE, 0, &mut clip);
  app.pointer_move(edge - Vec2::new(60.0, 0.0));
  assert_eq!(app.settings.sidebar_width, w0 + 60.0);
  // Never wider than half the window.
  app.pointer_move(Vec2::new(0.0, edge.y));
  assert_eq!(app.settings.sidebar_width, size().x * 0.5);
  app.pointer_up(Vec2::new(0.0, edge.y));
  assert!(
    std::mem::take(&mut app.settings_changed),
    "the width is kept"
  );
  assert!(app.click("sidebar:toggle"));
  assert!(!app.sidebar_shown());
  assert!(app.settings_changed);
}

/// What the glue does for session `id`: it runs chook now, and chook
/// answered `initialize`.
fn start_engine(app: &mut App, id: u64, dir: &Path) {
  app.session_started(id, &Launch::folder(dir));
  app.take_outbox_of(id);
  app.pump_session(
    id,
    [
      init_with_helpers(),
      event(json!({"type": "session_started", "resumed": false,
                   "messages": 0})),
    ],
  );
  app.take_outbox_of(id);
}

#[test]
fn tabs_are_sessions_and_a_question_in_another_one_is_announced() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  // A folder that exists, to open again in the new tab.
  app.dir = Some(PathBuf::from("/"));
  let first = app.session_id();
  assert!(!app.tab_bar_shown());
  chord(&mut app, "ctrl+t", &mut clip);
  assert_eq!(app.session_count(), 2);
  assert!(app.tab_bar_shown());
  let second = app.session_id();
  // The new tab asks for a folder; this one again is a click away.
  let Screen::Choose { here, .. } = &app.screen else {
    panic!("a folder choice")
  };
  assert_eq!(here.as_deref(), Some(Path::new("/")));
  assert!(app.click("here:open"));
  assert_eq!(
    app.take_open_requests(),
    [(second, Launch::folder(Path::new("/")))]
  );
  start_engine(&mut app, second, Path::new("/"));
  assert!(app.model.ready());
  // Back to the first: its conversation is as it was.
  chord(&mut app, "ctrl+tab", &mut clip);
  assert_eq!(app.session_id(), first);
  assert_eq!(app.session_index(), 0);
  // A question in the second tab: a badge and a toast that leads there.
  app.pump_session(second, [approval(9)]);
  assert!(app.model.approval().is_none());
  let tabs = app.tabs();
  assert!(tabs[1].waiting && !tabs[0].waiting);
  let show = format!("session:show:{second}");
  let toast = app.toasts.toasts().last().cloned().unwrap();
  assert_eq!(toast.action.as_ref().map(|a| a.1.as_str()), Some(&*show));
  assert!(toast.text.contains("edit_file a.rs"), "{}", toast.text);
  // Its requests still go out, to its own engine.
  app.with_session(second, |a| a.model.cancel_turn());
  assert!(app.outbox().is_empty(), "not this tab's");
  assert!(app.click(&show));
  assert_eq!(app.session_id(), second);
  assert!(app.approval_focused(), "the card has the keys");
  assert!(app.toasts.toasts().iter().all(|t| t.id != toast.id));
  app.input(&InputEvent::typed('y'), &mut clip);
  let out = app.take_outbox_of(second);
  assert_eq!(out[0].params, json!({"id": 9, "decision": "yes"}));
  // Ctrl+PgUp and PgDn switch too.
  chord(&mut app, "ctrl+page_up", &mut clip);
  assert_eq!(app.session_id(), first);
  chord(&mut app, "ctrl+page_down", &mut clip);
  assert_eq!(app.session_id(), second);
}

#[test]
fn closing_a_busy_tab_asks_and_ends_its_engine() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  let first = app.session_id();
  chord(&mut app, "ctrl+t", &mut clip);
  let second = app.session_id();
  app.open(Path::new("/"));
  app.take_open_requests();
  start_engine(&mut app, second, Path::new("/"));
  busy(&mut app);
  chord(&mut app, "ctrl+w", &mut clip);
  assert_eq!(app.close_asked(), Some(second), "a turn runs: it asks");
  assert!(app.modal());
  app.input(&key(Key::Escape), &mut clip);
  assert_eq!(app.close_asked(), None);
  assert_eq!(app.session_count(), 2);
  chord(&mut app, "ctrl+w", &mut clip);
  app.frame(size(), 0.0);
  assert!(app.click("close:confirm"));
  assert_eq!(app.session_count(), 1);
  assert_eq!(app.session_id(), first);
  // Its engine is told to stop; the glue then ends the process.
  let closed = app.take_closed();
  assert_eq!(closed.len(), 1);
  assert_eq!(closed[0].0, second);
  assert_eq!(methods(&closed[0].1), ["shutdown"]);
  assert!(!app.tab_bar_shown());
  // The last tab closes to the folder choice; the window stays.
  chord(&mut app, "ctrl+w", &mut clip);
  assert!(matches!(app.screen, Screen::Choose { .. }));
  assert_eq!(app.session_count(), 1);
  assert_eq!(app.take_closed()[0].0, first);
}

#[test]
fn the_tab_bar_follows_its_setting() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  assert!(!app.tab_bar_shown(), "auto: one session, no bar");
  app.settings.tabs = TabsMode::Always;
  assert!(app.tab_bar_shown());
  settled(&mut app);
  assert!(spot(&app, "tab:new").is_some(), "a button for a new tab");
  // From the menu.
  assert!(app.click("app-menu"));
  let menu = app.menu.clone().expect("the app's menu");
  assert!(
    menu
      .items
      .iter()
      .any(|i| i.keys.as_deref() == Some("Ctrl+T"))
  );
  app.frame(size(), 0.0);
  click_at(&mut app, "set-tabs:never", &mut clip);
  assert_eq!(app.settings.tabs, TabsMode::Never);
  assert!(app.settings_changed);
  assert!(!app.tab_bar_shown());
  // Never: no second session is offered.
  chord(&mut app, "ctrl+t", &mut clip);
  assert_eq!(app.session_count(), 1);
  assert!(
    app
      .toasts
      .toasts()
      .last()
      .unwrap()
      .text
      .contains("switched off")
  );
  app.click("app-menu");
  assert!(!app.menu.as_ref().unwrap().contains("tab:new"));
}

#[test]
fn the_send_button_is_an_icon_with_its_key_in_the_tooltip() {
  let mut app = ready();
  settled(&mut app);
  let at = spot(&app, "send").unwrap();
  // No words on it: the icon alone.
  let mut faces = Vec::new();
  walk(&app.ui, &mut |w| {
    if let Widget::Container {
      id: Some(id),
      children,
      ..
    } = w
      && id.starts_with("face:")
    {
      for c in children {
        if let Widget::Label { text, .. } = c {
          faces.push(text.clone());
        }
      }
    }
  });
  assert_eq!(
    faces,
    [
      gloomy_core::Icon::SendHorizontal.text(),
      gloomy_core::Icon::Square.text()
    ]
  );
  assert!(app.hit(at).is_some());
  assert_eq!(
    app.tooltips.text_for("send"),
    Some("Send (<kbd>Enter</kbd>)")
  );
  assert_eq!(
    app.tooltips.text_for("cancel"),
    Some("Stop (<kbd>Esc</kbd>)")
  );
}

#[test]
fn approval_buttons_are_compact_with_their_keys_as_keycaps() {
  let mut app = ready();
  app.pump([approval(3)]);
  settled(&mut app);
  let mut found = Vec::new();
  walk(&app.ui, &mut |w| {
    if let Widget::Button {
      action,
      text,
      height,
      ..
    } = w
      && action.starts_with("approve:")
    {
      found.push((action.clone(), text.clone(), *height));
    }
  });
  let keys: Vec<(&str, &str)> = [
    ("approve:y", "<kbd>Y</kbd>"),
    ("approve:s", "<kbd>S</kbd>"),
    ("approve:p", "<kbd>P</kbd>"),
    ("approve:n", "<kbd>N</kbd>"),
    ("approve:d", "<kbd>D</kbd>"),
  ]
  .to_vec();
  for (action, kbd) in keys {
    let (_, text, h) = found
      .iter()
      .find(|f| f.0 == action)
      .unwrap_or_else(|| panic!("no {action}"));
    assert!(text.contains(kbd), "{text}");
    assert!(h.unwrap() <= 28.0);
  }
  // One row: they sit side by side.
  let ys: Vec<f32> = ["approve:y", "approve:d"]
    .iter()
    .map(|a| spot(&app, a).unwrap().y)
    .collect();
  assert!((ys[0] - ys[1]).abs() < 4.0);
  // The card's own hints use keycaps too.
  assert!(texts(&app).iter().any(|t| t.contains("<kbd>")
    && t.contains("Esc")
    && t.contains("stops the turn")));
}

// The Instructions panel.

/// The answers that open the Instructions panel on the user's file.
fn instructions_open(app: &mut App) {
  let out = app.outbox();
  assert_eq!(methods(&out), ["instructions/list"]);
  let chook_protocol::Id::Number(id) = out[0].id.clone() else {
    panic!("id")
  };
  let file = |id: &str, scope: &str, author: &str| {
    json!({"id": id, "scope": scope, "author": author,
           "path": if id == "global" { "~/.config/chook/CHOOK.md" } else { id },
           "exists": id == "global", "size": 18, "loaded": id == "global",
           "editable": true, "not_editable": null})
  };
  app.pump([line(json!({"jsonrpc": "2.0", "id": id, "result": {
    "files": [file("global", "global", "user"),
              file("CHOOK.md", "project", "repository")],
    "enabled": true, "limit": 32768}}))]);
  let out = app.outbox();
  assert_eq!(methods(&out), ["instructions/read"]);
  let chook_protocol::Id::Number(id) = out[0].id.clone() else {
    panic!("id")
  };
  app.pump([line(json!({"jsonrpc": "2.0", "id": id, "result": {
    "file": file("global", "global", "user"),
    "text": "Answer in German.\n", "revision": "r1"}}))]);
}

#[test]
fn the_instructions_panel_edits_and_saves_with_ctrl_s() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  chord(&mut app, "ctrl+shift+i", &mut clip);
  assert!(app.panel_open());
  instructions_open(&mut app);
  assert_eq!(app.instr_text, "Answer in German.\n");
  settled(&mut app);
  assert!(
    spot(&app, "instr-scope:CHOOK.md").is_some(),
    "a scope switch"
  );
  // Typing goes to the text field, not the composer.
  app.input(&key(Key::End), &mut clip);
  typed(&mut app, "Be brief.", &mut clip);
  assert_eq!(app.instr_text, "Answer in German.\nBe brief.");
  assert!(app.composer.is_empty());
  assert!(app.model.instructions().unwrap().dirty(&app.instr_text));
  settled(&mut app);
  assert!(
    spot(&app, "instr-revert").is_some(),
    "unsaved: Revert shows"
  );
  chord(&mut app, "ctrl+s", &mut clip);
  let out = app.outbox();
  assert_eq!(methods(&out), ["instructions/write"]);
  assert_eq!(
    out[0].params,
    json!({"file": "global", "text": "Answer in German.\nBe brief.",
           "revision": "r1"})
  );
  // Esc closes; the panel comes back as it was.
  app.input(&key(Key::Escape), &mut clip);
  assert!(!app.panel_open());
  assert!(app.focus_is(COMPOSER_ID));
}

#[test]
fn the_instructions_panel_opens_from_the_menu_memory_and_splash() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  // The start page, in a session with file tools (a memory status).
  settled(&mut app);
  assert!(
    spot(&app, "instructions").is_none(),
    "not without file tools"
  );
  app.pump([event(json!({"type": "status_changed", "model": "a",
    "provider": "p", "mode": "ask", "tools": true, "busy": false,
    "helpers": [], "memory": {"enabled": true, "facts": 0,
    "instructions": []}}))]);
  settled(&mut app);
  click_at(&mut app, "instructions", &mut clip);
  assert!(app.model.instructions().is_some());
  instructions_open(&mut app);
  app.click("panel:close");
  // The app's menu.
  app.click("app-menu");
  let menu = app.menu.clone().unwrap();
  assert!(menu.contains("instructions"));
  assert!(
    menu
      .items
      .iter()
      .any(|i| i.keys.as_deref() == Some("Ctrl+Shift+I"))
  );
  app.menu = None;
  // The memory panel's header.
  app.model.open_memory();
  app.outbox();
  settled(&mut app);
  click_at(&mut app, "instructions", &mut clip);
  assert!(app.model.instructions().is_some());
}

#[test]
fn a_conflict_in_the_instructions_panel_is_reloaded_or_overwritten() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.click("instructions");
  instructions_open(&mut app);
  app.instr_text = "Mine.\n".into();
  app.click("instr-save");
  let out = app.outbox();
  let chook_protocol::Id::Number(id) = out[0].id.clone() else {
    panic!("id")
  };
  let file = json!({"id": "global", "scope": "global", "author": "user",
    "path": "~/.config/chook/CHOOK.md", "exists": true, "size": 8,
    "loaded": true, "editable": true});
  app.pump([line(json!({"jsonrpc": "2.0", "id": id, "result": {
    "saved": false, "file": file, "revision": "r7",
    "current": "Theirs.\n"}}))]);
  settled(&mut app);
  assert!(spot(&app, "instr-reload").is_some());
  assert!(spot(&app, "instr-overwrite").is_some());
  // Ctrl+S does not write over it ...
  chord(&mut app, "ctrl+s", &mut clip);
  assert!(app.outbox().is_empty());
  // ... Overwrite does, over the revision found.
  click_at(&mut app, "instr-overwrite", &mut clip);
  let out = app.outbox();
  assert_eq!(out[0].params["revision"], "r7");
  assert_eq!(out[0].params["text"], "Mine.\n");
  // Reload takes theirs.
  let chook_protocol::Id::Number(id) = out[0].id.clone() else {
    panic!("id")
  };
  app.pump([line(json!({"jsonrpc": "2.0", "id": id, "result": {
    "saved": false, "file": file, "revision": "r8",
    "current": "Theirs again.\n"}}))]);
  app.click("instr-reload");
  assert_eq!(app.instr_text, "Theirs again.\n");
  assert!(app.model.instructions().unwrap().conflict.is_none());
}

#[test]
fn switching_scope_in_the_instructions_panel_reads_the_other_file() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.click("instructions");
  instructions_open(&mut app);
  app.instr_text = "Draft.\n".into();
  settled(&mut app);
  click_at(&mut app, "instr-scope:CHOOK.md", &mut clip);
  let out = app.outbox();
  assert_eq!(out[0].params, json!({"file": "CHOOK.md"}));
  // Ctrl+P: the preview, and back.
  chord(&mut app, "ctrl+p", &mut clip);
  assert!(app.model.instructions().unwrap().preview);
  chord(&mut app, "ctrl+p", &mut clip);
  assert!(!app.model.instructions().unwrap().preview);
}

#[test]
fn the_memory_opens_from_the_header_the_menu_and_the_sidebar() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.pump([event(json!({"type": "status_changed", "model": "a",
    "provider": "p", "mode": "ask", "tools": true, "busy": false,
    "helpers": [], "memory": {"enabled": true, "facts": 2,
    "instructions": []}}))]);
  app.click("sidebar:toggle");
  settled(&mut app);
  let mut buttons = 0;
  walk(&app.ui, &mut |w| {
    if let Widget::Button { action, .. } = w
      && action == "memory"
    {
      buttons += 1;
    }
  });
  assert_eq!(buttons, 2, "the header's and the sidebar's");
  click_at(&mut app, "memory", &mut clip);
  assert!(app.model.memory().is_some());
  // The same button closes it again.
  settled(&mut app);
  click_at(&mut app, "memory", &mut clip);
  assert!(app.model.memory().is_none());
  app.click("app-menu");
  assert!(app.menu.as_ref().unwrap().contains("memory"));
}

/// A session of the saved project `shop` (api, notes read-only), as
/// the glue starts it.
fn project_session() -> App {
  let mut app = App::choose(size(), vec![]);
  app.projects = vec![crate::projects::SavedProject {
    name: "shop".into(),
    folders: vec![chook_protocol::FolderInfo {
      name: "api".into(),
      path: "/w/api".into(),
      writable: true,
    }],
  }];
  app.frame(size(), 0.0);
  assert!(app.click("project:0"));
  let id = app.session_id();
  let opened = app.take_open_requests();
  assert_eq!(opened, [(id, Launch::project("shop", Path::new("/w/api")))]);
  app.session_started(id, &opened[0].1);
  app.outbox();
  app.pump([
    line(json!({"jsonrpc": "2.0", "id": 1, "result": {
      "protocol_version": 1, "server_version": "0.1.0",
      "capabilities": {"approvals": true, "helpers": false,
                       "reasoning": false},
      "models": [],
      "status": {"model": "a", "provider": "p", "mode": "ask",
                 "tools": true, "busy": false, "helpers": [],
                 "project": "shop",
                 "folders": [
                   {"name": "api", "path": "/w/api", "writable": true},
                   {"name": "notes", "path": "/n", "writable": false}]},
      "sandbox": {"root": "/w/api", "locked": true, "lock": "Landlock",
                  "helpers": false}}})),
    event(json!({"type": "session_started", "resumed": false,
                 "messages": 0})),
  ]);
  app.outbox();
  app.frame(size(), 0.0);
  app
}

/// A folder inside one of the session's: the engine says it is there
/// already; the note shows, nothing restarts and the project stays.
#[test]
fn a_folder_the_session_reaches_already_is_a_note_not_a_restart() {
  let mut app = project_session();
  assert!(app.click("folders"));
  let docs = if cfg!(windows) {
    r"C:\w\api\docs"
  } else {
    "/w/api/docs"
  };
  app.folder_input = docs.into();
  assert!(app.click("folder-add"));
  let sent = app.outbox();
  assert_eq!(sent[0].method, "folders/add");
  let id = sent[0].id.clone();
  app.pump([line(json!({"jsonrpc": "2.0", "id": id, "result": {
    "project": "shop", "conversation": "c-1", "restart": "{\"r\":1}",
    "unchanged": true,
    "notices": [{"kind": "note",
                 "text": "/w/api/docs is already inside /w/api (`api`)"}],
    "folders": [{"name": "api", "path": "/w/api", "writable": true},
                {"name": "notes", "path": "/n", "writable": false}]}}))]);
  assert!(app.open_request.is_none());
  assert!(app.take_project_ops().is_empty());
  assert!(app.model.dialog.is_none());
  assert!(
    app
      .toasts
      .toasts()
      .iter()
      .any(|t| t.text.contains("already inside"))
  );
  // The popover works again.
  assert!(app.model.folders_add("/w/x", false));
}

#[test]
fn a_folder_added_in_the_popover_restarts_chook_and_saves_the_project() {
  let mut app = project_session();
  assert_eq!(app.model.project(), Some("shop"));
  assert!(app.click("folders"));
  assert!(matches!(app.model.dialog, Some(Dialog::Folders)));
  // Absolute as it is: on Windows `/w/web` is on the current drive.
  let web = if cfg!(windows) { r"C:\w\web" } else { "/w/web" };
  app.folder_input = web.into();
  assert!(app.click("folder-ro"));
  assert!(app.click("folder-add"));
  let sent = app.outbox();
  assert_eq!(sent.len(), 1);
  assert_eq!(sent[0].method, "folders/add");
  assert_eq!(sent[0].params["path"], web);
  assert_eq!(sent[0].params["read_only"], true);
  // While it is on its way, nothing else goes out.
  assert!(!app.model.folders_add("/w/x", false));
  let id = sent[0].id.clone();
  app.pump([line(json!({"jsonrpc": "2.0", "id": id, "result": {
    "project": "shop", "conversation": "c-1", "restart": "{\"r\":1}",
    "folders": [{"name": "api", "path": "/w/api", "writable": true},
                {"name": "notes", "path": "/n", "writable": false},
                {"name": "web", "path": web, "writable": false}]}}))]);
  // The change goes into the project, and chook starts again with it.
  let session = app.session_id();
  assert_eq!(
    app.take_project_ops(),
    [(
      session,
      vec![
        "add".into(),
        "shop".into(),
        web.into(),
        "--read-only".into()
      ],
      None
    )]
  );
  let restart = app.open_request.clone().expect("a restart");
  assert_eq!(restart.args, ["-P", "shop"]);
  assert_eq!(
    restart.env,
    [(crate::projects::RESTART_ENV.into(), "{\"r\":1}".into())]
  );
  assert!(app.model.dialog.is_none());
  // A refused change is a warning; nothing restarts.
  let mut app = project_session();
  assert!(app.click("folders"));
  assert!(app.click("folder-remove:1"));
  let sent = app.outbox();
  assert_eq!(sent[0].method, "folders/remove");
  assert_eq!(sent[0].params["name"], "notes");
  let id = sent[0].id.clone();
  app.pump([line(json!({"jsonrpc": "2.0", "id": id, "error": {
    "code": -32000, "message": "helpers are working"}}))]);
  assert!(app.open_request.is_none());
  assert!(app.take_project_ops().is_empty());
  assert!(
    app
      .toasts
      .toasts()
      .iter()
      .any(|t| t.text.contains("helpers"))
  );
}

#[test]
fn the_start_screen_puts_a_project_together() {
  let mut app = App::choose(size(), vec![]);
  let mut clip = MemoryClipboard::new();
  app.frame(size(), 0.0);
  let here = std::env::current_dir().unwrap();
  let parent = here.parent().unwrap().to_path_buf();
  // Nothing typed, or no folder: refused with a word.
  assert!(app.click("project-pick"));
  assert!(app.new_project.is_empty());
  app.path_input = "/no/such/place".into();
  assert!(app.click("project-pick"));
  assert!(matches!(&app.screen, Screen::Choose { error: Some(_), .. }));
  for d in [&here, &parent] {
    app.path_input = d.to_string_lossy().into_owned();
    assert!(app.click("project-pick"));
  }
  assert!(app.path_input.is_empty());
  app.path_input = here.to_string_lossy().into_owned();
  assert!(app.click("project-pick"));
  assert_eq!(app.new_project.len(), 2, "no folder twice");
  assert!(app.click("project-ro:1"));
  assert_eq!(app.new_project[1], (parent.clone(), true));
  // A name is needed.
  assert!(app.click("project-create"));
  assert!(app.project_ops.is_empty());
  app.project_name = "duo".into();
  assert!(app.click("project-create"));
  let id = app.session_id();
  let ops = app.take_project_ops();
  assert_eq!(ops.len(), 1);
  let (session, args, then) = &ops[0];
  assert_eq!(*session, id);
  assert_eq!(
    args,
    &[
      "new".to_string(),
      "duo".into(),
      here.to_string_lossy().into_owned(),
      "--read-only".into(),
      parent.to_string_lossy().into_owned(),
    ]
  );
  assert_eq!(then, &Some(Launch::project("duo", &here)));
  assert!(app.new_project.is_empty() && app.projects_stale);
  // Or the folders once, without saving.
  app.new_project = vec![(here.clone(), false), (parent.clone(), true)];
  assert!(app.click("project-open"));
  let open = app.open_request.clone().unwrap();
  assert_eq!(open.dir, here);
  assert_eq!(
    open.args,
    [
      "--add-dir-read-only".to_string(),
      parent.to_string_lossy().into()
    ]
  );
  // A failed command says why on the start screen.
  app.project_failed("there is a project `duo` already".into());
  assert!(matches!(&app.screen,
    Screen::Choose { error: Some(e), .. } if e.contains("already")));
  // Tab completes the typed folder.
  let base = parent.to_string_lossy().into_owned();
  let name = here.file_name().unwrap().to_string_lossy().into_owned();
  app.path_input.clear();
  typed(&mut app, &format!("{base}/{}", &name[..1]), &mut clip);
  app.input(&key(Key::Tab), &mut clip);
  assert!(
    app.path_input.len() > base.len() + 2,
    "completed: {}",
    app.path_input
  );
}

fn tasks_event(states: [&str; 3]) -> Incoming {
  event(json!({"type": "tasks_updated", "tasks": [
    {"id": "1", "title": "Read the parser", "state": states[0]},
    {"id": "2", "title": "Fix the off-by-one", "state": states[1]},
    {"id": "3", "title": "Run the tests", "state": states[2],
     "helper": "tests"}
  ]}))
}

#[test]
fn the_task_card_folds_and_a_finished_step_gets_its_tick() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  assert!(spot(&app, "tasks:toggle").is_none(), "no list, no card");
  app.pump([tasks_event(["done", "in_progress", "open"])]);
  settled(&mut app);
  let shown = texts(&app).join("\n");
  assert!(shown.contains("Fix the off-by-one"), "{shown}");
  assert!(shown.contains("Run the tests"), "{shown}");
  assert!(shown.contains("1/3 done"), "{shown}");
  // Folded: the heading with the current step only.
  click_at(&mut app, "tasks:toggle", &mut clip);
  assert!(app.tasks_collapsed);
  settled(&mut app);
  let shown = texts(&app).join("\n");
  assert!(!shown.contains("Run the tests"), "{shown}");
  assert!(shown.contains("Fix the off-by-one"), "{shown}");
  click_at(&mut app, "tasks:toggle", &mut clip);
  assert!(!app.tasks_collapsed);
  // Step 2 done: its tick pops in, and settles.
  app.pump([tasks_event(["done", "done", "in_progress"])]);
  app.frame(size(), 0.0);
  assert!(app.anim.borrow().is_moving("task-done:2"));
  assert!(
    !app.anim.borrow().is_moving("task-done:1"),
    "was done before"
  );
  app.frame(size(), 0.2);
  assert!(app.anim.borrow().value("task-done:2").unwrap() > 0.3);
  app.frame(size(), motion::TICK);
  assert!(!app.anim.borrow().is_moving("task-done:2"));
}

#[test]
fn the_app_menu_switches_orchestration_for_the_session() {
  let mut app = ready_with_helpers();
  let mut clip = MemoryClipboard::new();
  // The status says whether chook orchestrates.
  app.pump([event(json!({"type": "status_changed", "model": "a",
    "provider": "p", "mode": "ask", "tools": true, "busy": false,
    "helpers": [], "orchestrate": true}))]);
  settled(&mut app);
  app.click("app-menu");
  assert!(app.menu.as_ref().unwrap().contains("orchestrate:off"));
  app.frame(size(), 0.0);
  click_at(&mut app, "orchestrate:off", &mut clip);
  // The menu also asked for the custom commands (its entries).
  let out = app.outbox();
  let sent: Vec<_> = out
    .iter()
    .filter(|r| r.method != "custom_commands/list")
    .collect();
  assert_eq!(sent.len(), 1, "{:?}", methods(&out));
  assert_eq!(sent[0].method, "helpers/orchestrate");
  assert_eq!(sent[0].params, json!({"on": false}));
  app.pump([event(json!({"type": "status_changed", "model": "a",
    "provider": "p", "mode": "ask", "tools": true, "busy": false,
    "helpers": [], "orchestrate": false}))]);
  app.click("app-menu");
  assert!(app.menu.as_ref().unwrap().contains("orchestrate:on"));
  // Without helpers there is nothing to switch.
  let mut plain = ready();
  plain.click("app-menu");
  let menu = plain.menu.as_ref().unwrap();
  assert!(
    !menu
      .items
      .iter()
      .any(|i| i.action.starts_with("orchestrate"))
  );
}

#[test]
fn the_helper_tools_have_icons_of_their_own() {
  use crate::view::tool_icon;
  use gloomy_core::Icon;
  for (tool, icon) in [
    ("message_agent", Icon::MessageSquare),
    ("ask_orchestrator", Icon::CircleHelp),
    ("report", Icon::Bell),
    ("board_post", Icon::StickyNote),
    ("board_read", Icon::Inbox),
    ("board_search", Icon::Search),
    ("board_promote", Icon::Star),
    ("wait_agents", Icon::Hourglass),
    ("agent_status", Icon::Activity),
    ("agent_diff", Icon::FileDiff),
    ("request_merge", Icon::GitMerge),
    ("update_tasks", Icon::ListChecks),
    // The words still decide for the rest.
    ("read_file", Icon::FileText),
    ("mcp__github__list_issues", Icon::Cpu),
  ] {
    assert_eq!(tool_icon(tool), icon, "{tool}");
  }
}

#[test]
fn the_sidebar_names_the_step_each_helper_works_on() {
  let mut app = ready_with_helpers();
  app.pump([
    helper_update("tests", "running"),
    tasks_event(["done", "in_progress", "in_progress"]),
  ]);
  settled(&mut app);
  let shown = texts(&app).join("\n");
  // The helper's entry has its step, chook's its own.
  assert!(
    shown
      .lines()
      .filter(|l| l.contains("Run the tests"))
      .count()
      >= 2,
    "the card and the entry: {shown}"
  );
}

/// The sixteen models of a gateway: Gemini first in its list, and one
/// for embeddings.
const GATEWAY_MODELS: &[&str] = &[
  "gemini-2.5-flash",
  "gemini-2.5-pro",
  "gemini-2.5-flash-lite",
  "gemini-2.0-flash",
  "gemini-2.0-flash-lite",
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
  "claude-sonnet",
];

/// A session with the gateway's models in a window as low as Karl's.
fn gateway(w: f32, h: f32) -> App {
  let mut app = App::session(Vec2::new(w, h), Path::new("/p"));
  let models: Vec<Value> = GATEWAY_MODELS
    .iter()
    .map(|id| json!({"id": id, "levels": [], "current": *id == "gemini-2.5-flash"}))
    .collect();
  app.outbox();
  app.pump([
    line(json!({"jsonrpc": "2.0", "id": 1, "result": {
      "protocol_version": 1, "server_version": "0.1.0",
      "capabilities": {"approvals": true, "helpers": false,
                       "reasoning": false},
      "models": models,
      "status": {"model": "gemini-2.5-flash", "provider": "work",
                 "mode": "ask", "tools": true, "busy": false,
                 "helpers": []},
      "sandbox": {"root": "/p", "locked": true, "lock": "Landlock",
                  "helpers": false}}})),
    event(json!({"type": "session_started", "resumed": false,
                 "messages": 0})),
  ]);
  app.outbox();
  app.frame(Vec2::new(w, h), 0.0);
  app
}

/// The models a click can pick now: every `pick:N` under a point of the
/// window.
fn pickable(app: &App) -> std::collections::BTreeSet<String> {
  let mut out = std::collections::BTreeSet::new();
  for y in (0..app.size.y as i32).step_by(6) {
    for x in (0..app.size.x as i32).step_by(40) {
      if let Some(a) = app.hit(Vec2::new(x as f32, y as f32))
        && let Some(i) = a.strip_prefix("pick:")
      {
        let i: usize = i.parse().unwrap();
        out.insert(GATEWAY_MODELS[i].to_string());
      }
    }
  }
  out
}

#[test]
fn every_model_is_reachable_by_wheel_and_by_search_in_a_low_window() {
  let size = Vec2::new(1512.0, 611.0);
  let mut app = gateway(size.x, size.y);
  let mut clip = MemoryClipboard::new();
  app.input(&InputEvent::key(Key::char('m'), Modifiers::CTRL), &mut clip);
  app.outbox();
  app.frame(size, 0.0);
  app.settle();
  assert!(app.popover_open());
  let first = pickable(&app);
  assert!(!first.is_empty(), "no model to click");
  // The wheel over the list goes through all of them.
  let at = {
    let mut p = None;
    'find: for y in (0..size.y as i32).step_by(4) {
      for x in (0..size.x as i32).step_by(20) {
        let v = Vec2::new(x as f32, y as f32);
        if app.hit(v).is_some_and(|a| a.starts_with("pick:")) {
          p = Some(v);
          break 'find;
        }
      }
    }
    p.expect("a model's line")
  };
  let mut seen = first.clone();
  for _ in 0..30 {
    app.scroll(at, 60.0);
    app.frame(size, 0.0);
    app.settle();
    seen.extend(pickable(&app));
  }
  let chat: Vec<&str> = GATEWAY_MODELS
    .iter()
    .copied()
    .filter(|m| !m.contains("embedding"))
    .collect();
  for m in &chat {
    assert!(seen.contains(*m), "{m} cannot be reached: {seen:?}");
  }
  // The embedding model is not offered for chat.
  assert!(!seen.contains("gemini-embedding-001"), "{seen:?}");
  // Typing narrows the list at once; Enter takes the first match.
  typed(&mut app, "llama 4", &mut clip);
  app.frame(size, 0.0);
  app.settle();
  assert_eq!(
    pickable(&app).into_iter().collect::<Vec<_>>(),
    ["llama-4-maverick"]
  );
  app.input(&key(Key::Enter), &mut clip);
  let out = app.outbox();
  assert_eq!(methods(&out), ["model/set"]);
  assert_eq!(out[0].params["model"], "llama-4-maverick");
}

#[test]
fn the_keys_scroll_the_model_list_and_families_have_headings() {
  let size = Vec2::new(1512.0, 611.0);
  let mut app = gateway(size.x, size.y);
  let mut clip = MemoryClipboard::new();
  app.input(&InputEvent::key(Key::char('m'), Modifiers::CTRL), &mut clip);
  app.outbox();
  app.frame(size, 0.0);
  app.settle();
  // Down to the last model: it is on show (clickable) when highlighted.
  for _ in 0..14 {
    app.input(&key(Key::Down), &mut clip);
    app.frame(size, 0.0);
    app.settle();
  }
  let Some(Dialog::Models(p)) = &app.model.dialog else {
    panic!("no picker");
  };
  let last = GATEWAY_MODELS[p.selected];
  assert!(pickable(&app).contains(last), "{last} is out of view");
  // The family of the model in use comes first, under its heading.
  let rows = app.model.picker_rows();
  assert_eq!(rows[0], PickRow::Family("Gemini".into()));
  let families: Vec<&PickRow> = rows
    .iter()
    .filter(|r| matches!(r, PickRow::Family(_)))
    .collect();
  assert_eq!(families.len(), 6, "{rows:?}");
}

#[test]
fn chook_started_again_keeps_the_sessions_mode() {
  let mut app = ready();
  app.model.set_mode(Mode::Yolo);
  app.pump([event(json!({"type": "status_changed", "model": "a",
    "provider": "p", "mode": "yolo", "tools": true, "busy": false,
    "helpers": []}))]);
  // chook stopped; Try again.
  app.pump([Incoming::Closed("exit status 1".into())]);
  app.frame(size(), 0.0);
  assert!(app.click("reopen"));
  let launch = app.open_request.clone().expect("a start");
  assert_eq!(launch.args, ["--mode", "yolo"]);
  // A second time replaces it rather than adding one more.
  assert_eq!(launch.with_mode("ask").args, ["--mode", "ask"]);
}

/// The Markdown of the transcript's cards.
fn card_markdown(app: &App) -> Vec<String> {
  let mut out = Vec::new();
  walk(&app.ui, &mut |w| {
    if let Widget::Markdown { source, .. } = w {
      out.push(source.clone());
    }
  });
  out
}

#[test]
fn a_long_change_shows_its_first_lines_until_asked() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  let diff: String = (0..300).map(|i| format!("+line {i}\n")).collect();
  app.pump([
    event(json!({"type": "user_message", "text": "write big.rs"})),
    event(json!({"type": "change_shown", "title": "big.rs",
      "summary": "+300", "diff": diff})),
  ]);
  app.frame(size(), 0.0);
  let diff_of = |app: &App| {
    card_markdown(app)
      .into_iter()
      .find(|m| m.contains("+line 0"))
      .expect("the diff")
  };
  let folded = diff_of(&app);
  assert!(folded.contains("+line 23") && !folded.contains("+line 24\n"));
  assert!(folded.contains("276 more lines"), "{folded}");
  let toggle = spot_action(&app, "change:toggle:");
  click_at(&mut app, &toggle, &mut clip);
  app.frame(size(), 0.0);
  assert!(diff_of(&app).contains("+line 299"));
  assert!(texts(&app).iter().any(|t| t == "Show less"));
  // A short one is shown whole, without a button.
  let mut app = ready();
  app.pump([
    event(json!({"type": "user_message", "text": "fix a.rs"})),
    event(json!({"type": "change_shown", "title": "a.rs",
      "summary": "+1 -1", "diff": "-x\n+y\n"})),
  ]);
  app.frame(size(), 0.0);
  assert!(!texts(&app).iter().any(|t| t.starts_with("Show all")));
}

/// The first action shown that starts with `prefix`.
fn spot_action(app: &App, prefix: &str) -> String {
  let mut found = None;
  walk(&app.ui, &mut |w| {
    if let Widget::Button { action: a, .. } = w
      && a.starts_with(prefix)
      && found.is_none()
    {
      found = Some(a.clone());
    }
  });
  found.unwrap_or_else(|| panic!("no {prefix}… shown"))
}

#[test]
fn a_resumed_conversation_says_it_is_loading_and_why_it_failed() {
  let mut app = ready();
  app.pump([event(json!({"type": "session_started", "id": "c1",
    "resumed": true, "messages": 271, "notes": []}))]);
  let out = app.outbox();
  let history = out
    .iter()
    .find(|r| r.method == "session/history")
    .expect("history asked");
  app.frame(size(), 0.0);
  // Not the empty start page: the list, saying what comes.
  assert!(app.list_tab.is_some(), "the start page instead of the list");
  assert!(
    texts(&app)
      .iter()
      .any(|t| t.contains("Loading the conversation… (271 messages)")),
    "{:?}",
    texts(&app)
  );
  app.pump([line(json!({"jsonrpc": "2.0", "id": history.id,
    "error": {"code": -32000, "message": "cannot read c1.json"}}))]);
  app.frame(size(), 0.0);
  assert!(app.list_tab.is_some());
  assert!(
    card_markdown(&app)
      .iter()
      .any(|m| m.contains("could not be shown: cannot read c1.json")),
    "{:?}",
    card_markdown(&app)
  );
}

/// The sidebar out, with `list` as the answer to `workspaces/list`.
fn with_workspace_list(list: Value) -> App {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.input(
    &InputEvent::key(Key::char('w'), Modifiers::CTRL_SHIFT),
    &mut clip,
  );
  let out = app.outbox();
  assert_eq!(methods(&out), ["workspaces/list"]);
  app.pump([line(json!({"jsonrpc": "2.0", "id": out[0].id,
                        "result": list}))]);
  app.outbox();
  settled(&mut app);
  app
}

/// A workspace for `workspaces/list`.
fn ws_entry(name: &str, state: &str, bytes: Option<u64>) -> Value {
  json!({"name": format!("p-{name}"), "short_name": name, "state": state,
    "task": "t", "branch": format!("p-{name}"), "this_session": false,
    "live": false, "created": "2026-11-28T10:00:00Z", "multi": false,
    "disk_bytes": bytes, "files_changed": 2, "added": 12, "removed": 3,
    "repos": []})
}

#[test]
fn the_workspaces_section_shows_sizes_ages_and_stale_ones() {
  let mut old = ws_entry("old", "done", Some(700_000_000));
  old["stale"] = json!(true);
  let mut new = ws_entry("new", "failed", None);
  new["disk_pending"] = json!(true);
  let app = with_workspace_list(json!({
    "workspaces": [old, new], "repos": ["p"],
    "disk_bytes": 700_000_000u64, "disk_pending": true, "stale_days": 14}));
  let all = texts(&app).join("\n");
  // The section's head: the total so far, and how many went stale.
  assert!(all.contains("700.0 MB…"), "{all}");
  assert!(all.contains("1 stale"), "{all}");
  // Each entry: its size (… while measured), and stale ones say so.
  assert!(all.contains("700.0 MB"), "{all}");
  assert!(all.contains("stale"), "{all}");
  assert!(all.contains('…'), "{all}");
  assert!(spot(&app, "ws-prune-stale").is_some(), "{all}");
}

#[test]
fn prune_stale_asks_names_them_and_prunes_with_stale() {
  let mut old = ws_entry("old", "done", Some(1_000));
  old["stale"] = json!(true);
  let mut app = with_workspace_list(json!({
    "workspaces": [old, ws_entry("fresh", "done", Some(10))],
    "repos": ["p"], "disk_bytes": 1010, "stale_days": 14}));
  let mut clip = MemoryClipboard::new();
  assert!(app.click("ws-prune-stale"));
  assert_eq!(
    app.model.workspaces.stage,
    WorkspaceStage::ConfirmPruneStale
  );
  settled(&mut app);
  // The question is the card's Markdown.
  let mut asked = String::new();
  walk(&app.ui, &mut |w| {
    if let Widget::Markdown { source, .. } = w {
      asked.push_str(source);
    }
  });
  assert!(asked.contains("**old**"), "{asked}");
  assert!(!asked.contains("fresh"), "{asked}");
  assert!(asked.contains("never merged"), "{asked}");
  // Its view shows (workspaces/get), nothing is pruned before the yes.
  let before = methods(&app.outbox());
  assert!(!before.contains(&"workspaces/prune".into()), "{before:?}");
  app.input(&key(Key::Enter), &mut clip);
  let out = app.outbox();
  assert_eq!(methods(&out), ["workspaces/prune"]);
  assert_eq!(out[0].params, json!({"stale": true}));
}

#[test]
fn sizes_being_measured_are_asked_for_again() {
  let mut app = with_workspace_list(json!({
    "workspaces": [ws_entry("x", "done", None)], "repos": ["p"],
    "disk_bytes": 0, "disk_pending": true}));
  app.frame(size(), 1.0);
  assert!(app.outbox().is_empty(), "not at once");
  assert!(app.next_poll().is_some());
  app.frame(size(), 0.6);
  let out = app.outbox();
  assert_eq!(methods(&out), ["workspaces/list"]);
  // Measured: no more asking.
  app.pump([line(json!({"jsonrpc": "2.0", "id": out[0].id, "result": {
    "workspaces": [ws_entry("x", "done", Some(5))], "repos": ["p"],
    "disk_bytes": 5, "disk_pending": false}}))]);
  for _ in 0..4 {
    app.frame(size(), 1.0);
  }
  assert!(app.outbox().is_empty());
  assert!(app.next_poll().is_none());
}

#[test]
fn big_or_stale_workspaces_show_in_the_status_line() {
  let mut app = ready();
  let status = |usage: Value| {
    event(
      json!({"type": "status_changed", "model": "a", "provider": "p",
      "mode": "ask", "tools": true, "busy": false, "helpers": [],
      "workspaces": usage}),
    )
  };
  let find = |app: &App| {
    view::status_pieces(&app.model, &app.theme)
      .into_iter()
      .find(|p| p.action == Some("status:workspaces"))
      .map(|p| p.rich.text().to_string())
  };
  app.pump([status(json!({"count": 3, "disk_bytes": 400_000_000u64,
                          "stale": [], "stale_days": 14}))]);
  assert_eq!(find(&app), None, "small and fresh: nothing");
  app.pump([status(json!({"count": 3, "disk_bytes": 1_200_000_000u64,
                          "stale": [], "stale_days": 14}))]);
  let shown = find(&app).unwrap_or_default();
  assert!(shown.ends_with("workspaces 1.2 GB"), "{shown}");
  app.pump([status(json!({"count": 3, "disk_bytes": 1_000u64,
                          "stale": ["a", "b"], "stale_days": 14}))]);
  let shown = find(&app).unwrap_or_default();
  assert!(shown.ends_with("workspaces 1 KB · 2 stale"), "{shown}");
  // A click brings out the sidebar with the workspaces, fresh.
  assert!(!app.sidebar_shown());
  app.outbox();
  assert!(app.click("status:workspaces"));
  assert!(app.sidebar_shown());
  assert_eq!(methods(&app.outbox()), ["workspaces/list"]);
}

fn working(app: &mut App) {
  app.pump([event(
    json!({"type": "status_changed", "model": "a", "provider": "p",
           "mode": "ask", "tools": true, "busy": true, "helpers": []}),
  )]);
  assert!(app.model.busy());
}

fn sent_texts(out: &[Request]) -> Vec<String> {
  out
    .iter()
    .filter(|r| r.method == "turn/send")
    .map(|r| r.params["text"].as_str().unwrap_or_default().to_string())
    .collect()
}

#[test]
fn ctrl_n_in_the_list_of_commands_moves_and_starts_no_conversation() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  working(&mut app);
  app.interaction.focused_id = Some(COMPOSER_ID.into());
  typed(&mut app, "/", &mut clip);
  app.outbox();
  assert!(app.model.slash_matches("/").len() > 3);
  chord(&mut app, "ctrl+n", &mut clip);
  chord(&mut app, "ctrl+n", &mut clip);
  assert_eq!(app.slash_selected, 2);
  chord(&mut app, "ctrl+p", &mut clip);
  assert_eq!(app.slash_selected, 1);
  app.input(&key(Key::Down), &mut clip);
  assert_eq!(app.slash_selected, 2);
  let out = app.outbox();
  assert!(
    !methods(&out).contains(&"session/new".to_string()),
    "{out:?}"
  );
  assert!(
    app.model.dialog.is_none(),
    "no Keep working / Stop question"
  );
  assert_eq!(app.composer, "/");
  // Esc closes the list and does not stop the turn.
  app.input(&key(Key::Escape), &mut clip);
  assert!(!app.slash_open());
  assert!(!methods(&app.outbox()).contains(&"turn/cancel".to_string()));
  // Without the list, Ctrl+N is a new conversation, which asks first
  // while a turn runs.
  app.composer.clear();
  chord(&mut app, "ctrl+n", &mut clip);
  assert!(matches!(
    app.model.dialog,
    Some(Dialog::ConfirmSwitch(None))
  ));
  assert!(!methods(&app.outbox()).contains(&"session/new".to_string()));
}

#[test]
fn a_built_in_command_runs_in_the_app_and_never_goes_to_the_model() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.interaction.focused_id = Some(COMPOSER_ID.into());
  // `/usage` (and `/cost`): a note, nothing sent.
  typed(&mut app, "/usage", &mut clip);
  app.input(&key(Key::Enter), &mut clip);
  let out = app.outbox();
  assert!(sent_texts(&out).is_empty(), "{out:?}");
  assert_eq!(app.composer, "");
  // `/mo` and Enter: the chosen command, the model list.
  typed(&mut app, "/mo", &mut clip);
  app.input(&key(Key::Enter), &mut clip);
  assert!(matches!(app.model.dialog, Some(Dialog::Models(_))));
  app.input(&key(Key::Escape), &mut clip);
  app.outbox();
  // A command the app has no view for stays in the composer.
  app.composer = "/compact".into();
  app.slash_closed = Some("/compact".into());
  app.send("/compact".into());
  assert!(sent_texts(&app.outbox()).is_empty());
  assert_eq!(app.composer, "/compact", "kept, to be put right");
}

#[test]
fn up_and_down_go_through_what_was_sent_and_back_to_the_draft() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.interaction.focused_id = Some(COMPOSER_ID.into());
  for text in ["first", "second"] {
    typed(&mut app, text, &mut clip);
    app.input(&key(Key::Enter), &mut clip);
  }
  assert_eq!(sent_texts(&app.outbox()), ["first", "second"]);
  typed(&mut app, "draft", &mut clip);
  app.input(&key(Key::Up), &mut clip);
  assert_eq!(app.composer, "second");
  app.input(&key(Key::Up), &mut clip);
  assert_eq!(app.composer, "first");
  app.input(&key(Key::Up), &mut clip);
  assert_eq!(app.composer, "first", "the oldest stays");
  app.input(&key(Key::Down), &mut clip);
  assert_eq!(app.composer, "second");
  app.input(&key(Key::Down), &mut clip);
  assert_eq!(app.composer, "draft", "the text being typed comes back");
  // A repeat is kept once.
  app.composer.clear();
  app.send("second".into());
  assert_eq!(app.history.entries(), ["first", "second"]);
}

#[test]
fn queued_messages_come_back_before_the_history() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.interaction.focused_id = Some(COMPOSER_ID.into());
  typed(&mut app, "older", &mut clip);
  app.input(&key(Key::Enter), &mut clip);
  working(&mut app);
  typed(&mut app, "queued", &mut clip);
  app.input(&key(Key::Enter), &mut clip);
  let out = app.outbox();
  let send = out.iter().find(|r| r.method == "turn/send").unwrap();
  let chook_protocol::Id::Number(n) = send.id else {
    unreachable!()
  };
  app.pump([
    event(json!({"type": "message_queued", "id": 7, "position": 0,
                 "text": "queued"})),
    line(json!({"jsonrpc": "2.0", "id": n,
                "result": {"queued": true, "id": 7, "position": 0}})),
  ]);
  app.outbox();
  // Up on the empty composer: the queued message first.
  app.input(&key(Key::Up), &mut clip);
  assert_eq!(methods(&app.outbox()), ["turn/withdraw"]);
  assert!(!app.history.browsing());
}

#[test]
fn the_list_of_commands_takes_up_and_down_before_the_history() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.interaction.focused_id = Some(COMPOSER_ID.into());
  app.history = History::from(&["/model", "hello"]);
  typed(&mut app, "/", &mut clip);
  app.input(&key(Key::Up), &mut clip);
  assert_eq!(app.composer, "/", "the list moved, not the history");
  assert!(app.slash_selected > 0);
  // A command from the history shows no list: Up goes on.
  app.composer.clear();
  app.input(&key(Key::Up), &mut clip);
  assert_eq!(app.composer, "hello");
  app.input(&key(Key::Up), &mut clip);
  assert_eq!(app.composer, "/model");
  assert!(!app.slash_open());
}

#[test]
fn the_history_file_is_the_terminal_chats() {
  let dir = tempfile::tempdir().unwrap();
  let path = dir.path().join("history.txt");
  // Written by the terminal chat: its header, line breaks as `\n`.
  std::fs::write(&path, "#V2\nfrom the terminal\ntwo\\nlines\n").unwrap();
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.interaction.focused_id = Some(COMPOSER_ID.into());
  app.history = History::load(Some(path.clone()));
  app.input(&key(Key::Up), &mut clip);
  assert_eq!(app.composer, "two\nlines");
  app.composer.clear();
  app.history.reset();
  app.send("from the app\nwith a break".into());
  // Not kept: a leading space (as in the terminal), a repeat.
  app.send(" secret".into());
  app.send("from the app\nwith a break".into());
  assert_eq!(
    std::fs::read_to_string(&path).unwrap(),
    "#V2\nfrom the terminal\ntwo\\nlines\nfrom the app\\nwith a break\n"
  );
  let again = History::load(Some(path));
  assert_eq!(
    again.entries().last().unwrap(),
    "from the app\nwith a break"
  );
}

/// Whether a button of the tree reports `action`.
fn shows(app: &App, action: &str) -> bool {
  let mut found = false;
  walk(&app.ui, &mut |w| {
    if let Widget::Button { action: a, .. } = w
      && a == action
    {
      found = true;
    }
  });
  found
}

/// The main conversation is on show, with the composer's keys.
fn on_chat(app: &App) -> bool {
  app.model.tab == Tab::Main
    && app.model.memory().is_none()
    && app.settings_view.is_none()
    && !app.panel_open()
    && app.focus_is(COMPOSER_ID)
}

#[test]
fn the_project_name_leads_back_to_the_conversation_from_every_view() {
  let mut clip = MemoryClipboard::new();
  // From the memory view, found where the name is drawn; the search
  // typed there stays for the next time.
  let (mut app, _) = memory_app();
  typed(&mut app, "tabs", &mut clip);
  settled(&mut app);
  click_at(&mut app, crate::view::GO_CHAT, &mut clip);
  assert!(on_chat(&app));
  assert_eq!(app.mem_search, "tabs");
  // From a workspace's view.
  let mut app = ready();
  app.model.select(Tab::Workspace("p-x".into()));
  app.model.tab = Tab::Workspace("p-x".into());
  settled(&mut app);
  assert!(app.click(crate::view::GO_CHAT));
  assert!(on_chat(&app));
  // From Settings opened over the session, and from a side panel.
  let mut app = ready();
  app.open_settings(Section::About);
  assert!(app.click(crate::view::GO_CHAT));
  assert!(app.settings_view.is_none() && on_chat(&app));
  app.model.open_documents(None);
  assert!(app.panel_open());
  assert!(app.click(crate::view::GO_CHAT));
  assert!(on_chat(&app));
  // From a helper's tab: its name follows the project's, which leads
  // back.
  let mut app = ready_with_helpers();
  app.pump([helper_update("docs", "running")]);
  app.select_target(Tab::Helper("docs".into()));
  settled(&mut app);
  click_at(&mut app, crate::view::GO_CHAT, &mut clip);
  assert!(on_chat(&app));
  assert!(app.model.helper("docs").is_some(), "the helper stays");
}

#[test]
fn the_back_button_shows_only_off_the_conversation_and_leads_back() {
  let mut clip = MemoryClipboard::new();
  let mut app = ready_with_helpers();
  app.pump([helper_update("docs", "running")]);
  settled(&mut app);
  assert!(!app.chat_hidden());
  assert!(
    !shows(&app, crate::view::BACK_CHAT),
    "not on the conversation"
  );
  app.select_target(Tab::Helper("docs".into()));
  settled(&mut app);
  assert!(app.chat_hidden());
  // First of the icons on the right of the header.
  let back = spot(&app, crate::view::BACK_CHAT).expect("the back button");
  let rename = spot(&app, "helper:rename").expect("rename");
  assert!(back.x < rename.x, "{back:?} {rename:?}");
  click_at(&mut app, crate::view::BACK_CHAT, &mut clip);
  assert!(on_chat(&app));
  settled(&mut app);
  assert!(!shows(&app, crate::view::BACK_CHAT));
  // The memory view has it too.
  let (mut app, _) = memory_app();
  settled(&mut app);
  assert!(shows(&app, crate::view::BACK_CHAT));
  assert!(app.click(crate::view::BACK_CHAT));
  assert!(on_chat(&app));
  // A side panel leaves the conversation on show: no button.
  let mut app = ready();
  app.model.open_documents(None);
  settled(&mut app);
  assert!(!shows(&app, crate::view::BACK_CHAT));
}

#[test]
fn esc_leads_back_where_it_meant_nothing_and_keeps_its_old_meanings() {
  let mut clip = MemoryClipboard::new();
  // A helper's tab with nothing to stop: Esc leads back.
  let mut app = ready_with_helpers();
  app.pump([helper_update("docs", "done")]);
  app.select_target(Tab::Helper("docs".into()));
  settled(&mut app);
  app.input(&key(Key::Escape), &mut clip);
  assert!(on_chat(&app));
  // On the conversation it still stops a running turn, and nothing else.
  let mut app = ready();
  busy(&mut app);
  app.input(&key(Key::Escape), &mut clip);
  assert_eq!(methods(&app.outbox()), ["turn/cancel"]);
  assert!(on_chat(&app));
  // In the memory view it clears the search first, then closes.
  let (mut app, _) = memory_app();
  typed(&mut app, "tabs", &mut clip);
  app.input(&key(Key::Escape), &mut clip);
  assert!(app.mem_search.is_empty());
  assert!(app.model.memory().is_some());
  app.input(&key(Key::Escape), &mut clip);
  assert!(app.model.memory().is_none());
  // In a workspace's name field it only ends the renaming.
  let mut app = ready();
  app.model.tab = Tab::Workspace("p-x".into());
  app
    .model
    .workspace_stage(WorkspaceStage::Rename("p-x".into()));
  app.interaction.focused_id = Some(WS_FIELD_ID.into());
  app.input(&key(Key::Escape), &mut clip);
  assert_eq!(app.model.tab, Tab::Workspace("p-x".into()));
  assert_eq!(app.model.workspaces.stage, WorkspaceStage::List);
}

#[test]
fn slash_version_opens_settings_about() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  typed(&mut app, "/about", &mut clip);
  app.input(&key(Key::Escape), &mut clip);
  app.input(&key(Key::Enter), &mut clip);
  assert_eq!(
    app.settings_view.as_ref().map(|v| v.section),
    Some(Section::About)
  );
  assert!(app.composer.is_empty());
  let sent = methods(&app.outbox());
  assert!(!sent.iter().any(|m| m == "turn/send"), "{sent:?}");
  assert!(app.glue.contains(&GlueRequest::Version(false)));
}
