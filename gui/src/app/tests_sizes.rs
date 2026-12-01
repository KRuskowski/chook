//! The window's zoom and the text sizes: the keys, the wheel, the rows
//! of Settings › Appearance, and what the views build with.

use super::*;
use crate::sizes;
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
      "models": [{"id": "a", "levels": [], "current": true}],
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

/// Ctrl and the key that types `c` (with Shift where a keyboard needs
/// it).
fn ctrl(c: char, shift: bool) -> InputEvent {
  let mods = Modifiers {
    ctrl: true,
    shift,
    ..Modifiers::default()
  };
  InputEvent::key(Key::char(c), mods)
}

fn key(k: Key) -> InputEvent {
  InputEvent::key(k, Modifiers::NONE)
}

fn toast_texts(app: &App) -> Vec<String> {
  app.toasts.toasts().iter().map(|t| t.text.clone()).collect()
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

/// The widget with id `id` in the main tree or the overlay.
fn widget(app: &App, id: &str) -> Widget {
  let mut out = None;
  let mut look = |w: &Widget| {
    if w.id() == Some(id) && out.is_none() {
      out = Some(w.clone());
    }
  };
  walk(&app.ui, &mut look);
  if let Some(o) = &app.overlay {
    walk(o, &mut look);
  }
  out.unwrap_or_else(|| panic!("no widget {id}"))
}

#[test]
fn ctrl_plus_minus_and_zero_zoom_the_window_and_say_so() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.input(&ctrl('=', false), &mut clip);
  assert_eq!(app.settings.zoom, 110);
  assert!(app.settings_changed, "saved");
  assert_eq!(app.window_zoom(Vec2::new(1100.0, 780.0)), 1.1);
  let texts = toast_texts(&app);
  assert_eq!(texts.len(), 1);
  assert!(texts[0].ends_with("110 %"), "{texts:?}");
  // Ctrl++ with Shift (a US keyboard): the next step, in the same
  // toast; nothing is typed into the message.
  app.input(&ctrl('+', true), &mut clip);
  assert_eq!(app.settings.zoom, 125);
  let texts = toast_texts(&app);
  assert_eq!(texts.len(), 1, "one toast, updated: {texts:?}");
  assert!(texts[0].ends_with("125 %"), "{texts:?}");
  assert!(app.composer.is_empty());
  app.input(&ctrl('-', false), &mut clip);
  assert_eq!(app.settings.zoom, 110);
  app.input(&ctrl('0', false), &mut clip);
  assert_eq!(app.settings.zoom, 100);
  // The ends stay put.
  for _ in 0..12 {
    app.input(&ctrl('-', false), &mut clip);
  }
  assert_eq!(app.settings.zoom, 67);
  for _ in 0..12 {
    app.input(&ctrl('=', false), &mut clip);
  }
  assert_eq!(app.settings.zoom, 200);
  assert!(app.composer.is_empty());
}

#[test]
fn the_zoom_keys_work_on_every_screen() {
  let mut clip = MemoryClipboard::new();
  // The start screen: the path field gets nothing.
  let mut app = App::choose(size(), Vec::new());
  app.input(&ctrl('=', false), &mut clip);
  assert_eq!(app.settings.zoom, 110);
  assert!(app.path_input.is_empty());
  // Settings: its search gets nothing.
  app.open_settings(Section::Behaviour);
  app.input(&ctrl('-', false), &mut clip);
  assert_eq!(app.settings.zoom, 100);
  assert!(app.settings_view.as_ref().unwrap().query.is_empty());
  // A popover open in a session.
  let mut app = ready();
  app.click("sessions");
  app.input(&ctrl('=', false), &mut clip);
  assert_eq!(app.settings.zoom, 110);
}

#[test]
fn ctrl_and_the_wheel_zoom_a_step_a_notch() {
  let mut app = ready();
  // A notch up zooms in, two down zoom out twice.
  app.zoom_wheel(-sizes::WHEEL_STEP);
  assert_eq!(app.settings.zoom, 110);
  app.zoom_wheel(sizes::WHEEL_STEP * 2.0);
  assert_eq!(app.settings.zoom, 90);
  // A touchpad's small moves add up.
  app.zoom_wheel(-20.0);
  assert_eq!(app.settings.zoom, 90);
  app.zoom_wheel(-30.0);
  assert_eq!(app.settings.zoom, 100);
}

#[test]
fn a_large_zoom_is_capped_in_a_low_window() {
  let mut app = ready();
  app.settings.zoom = 200;
  // 611 high at 200 % would leave 305 pixels for the whole app.
  let z = app.window_zoom(Vec2::new(1512.0, 611.0));
  assert!(z < 2.0 && 611.0 / z >= sizes::MIN_LAYOUT.y - 0.01, "{z}");
  assert_eq!(app.window_zoom(Vec2::new(1920.0, 1080.0)), 2.0);
}

#[test]
fn appearance_steps_and_resets_the_three_sizes() {
  let mut app = App::choose(size(), Vec::new());
  app.open_settings(Section::Appearance);
  app.frame(size(), 0.0);
  let keys: Vec<&str> = app.settings_rows().iter().map(|r| r.key).collect();
  for k in ["app.zoom", "app.code_size", "app.conversation_size"] {
    assert!(keys.contains(&k), "{k} in {keys:?}");
  }
  assert!(app.click("cfg-step:app.zoom:up"));
  assert_eq!(app.settings.zoom, 110);
  assert!(app.click("cfg-step:app.code_size:up"));
  assert!(app.click("cfg-step:app.code_size:up"));
  assert_eq!(app.settings.code_size, 16.0);
  assert!(app.click("cfg-step:app.conversation_size:down"));
  assert_eq!(app.settings.conversation_size, 13.0);
  assert!(app.settings_changed);
  assert!(app.click("cfg-reset:app.code_size"));
  assert_eq!(app.settings.code_size, sizes::CODE_DEFAULT);
  assert!(app.click("cfg-reset:app.zoom"));
  assert_eq!(app.settings.zoom, 100);
  // The steppers' buttons are there to click.
  app.frame(size(), 0.0);
  for action in [
    "cfg-step:app.zoom:up",
    "cfg-step:app.code_size:down",
    "cfg-reset:app.conversation_size",
  ] {
    let mut found = false;
    walk(&app.ui, &mut |w| {
      if let Widget::Button { action: a, .. } = w {
        found |= a == action;
      }
    });
    assert!(found, "a button for {action}");
  }
}

#[test]
fn appearance_sizes_work_from_the_keyboard() {
  let mut app = App::choose(size(), Vec::new());
  let mut clip = MemoryClipboard::new();
  app.open_settings(Section::Appearance);
  app.frame(size(), 0.0);
  // Tab reaches the size rows, the arrows change them, Backspace
  // resets, and Tab goes on to the next row.
  app.input(&key(Key::Tab), &mut clip);
  assert_eq!(app.size_row_focus(), Some("app.zoom"));
  app.input(&key(Key::Right), &mut clip);
  assert_eq!(app.settings.zoom, 110);
  app.input(&key(Key::Tab), &mut clip);
  assert_eq!(app.size_row_focus(), Some("app.code_size"));
  app.input(&key(Key::Right), &mut clip);
  app.input(&key(Key::Up), &mut clip);
  assert_eq!(app.settings.code_size, 16.0);
  app.input(&key(Key::Left), &mut clip);
  assert_eq!(app.settings.code_size, 15.0);
  app.input(&key(Key::Backspace), &mut clip);
  assert_eq!(app.settings.code_size, 14.0);
  app.input(&InputEvent::key(Key::Tab, Modifiers::SHIFT), &mut clip);
  assert_eq!(app.size_row_focus(), Some("app.zoom"));
  // Nothing went into the search box; Esc leaves the rows first.
  assert!(app.settings_view.as_ref().unwrap().query.is_empty());
  app.input(&key(Key::Escape), &mut clip);
  assert_eq!(app.size_row_focus(), None);
  assert!(app.settings_view.is_some());
}

#[test]
fn the_code_size_reaches_the_editors_and_code_in_answers() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.settings.code_size = 18.0;
  app.settings.conversation_size = 16.0;
  app.pump([
    event(json!({"type": "user_message", "text": "fix it"})),
    event(json!({"type": "request_started", "model": "a"})),
    event(json!({"type": "assistant_delta",
                 "text": "Here:\n\n```rust\nlet x = 1;\n```\n"})),
    event(json!({"type": "request_finished", "interrupted": false})),
  ]);
  app.frame(size(), 0.0);
  // The answer: its text at the conversation's size, its code at the
  // code size.
  let mut bodies = Vec::new();
  walk(&app.ui, &mut |w| {
    if let Widget::Markdown { source, style, .. } = w
      && source.contains("let x")
    {
      bodies.push(style.clone());
    }
  });
  let style = bodies.first().expect("the answer");
  assert_eq!(style.font_size, 16.0);
  assert!((style.font_size * style.code_scale - 18.0).abs() < 0.01);
  // Ctrl+G: the editor, 14 at the default size, follows it.
  app.input(&ctrl('g', false), &mut clip);
  app.frame(size(), 0.0);
  let key = app.editor.as_ref().unwrap().tabs[0].key;
  let Widget::TextArea { font_size, .. } =
    widget(&app, &crate::view::editor::field_id(key))
  else {
    unreachable!()
  };
  assert_eq!(font_size, 18.0);
}

#[test]
fn changing_a_size_rebuilds_the_cards_already_shown() {
  let mut app = ready();
  app.pump([
    event(json!({"type": "user_message", "text": "hello"})),
    event(json!({"type": "request_started", "model": "a"})),
    event(json!({"type": "assistant_delta", "text": "Hi there."})),
    event(json!({"type": "request_finished", "interrupted": false})),
  ]);
  app.frame(size(), 0.0);
  let answer_size = |app: &App| {
    let mut found = None;
    walk(&app.ui, &mut |w| {
      if let Widget::Markdown { source, style, .. } = w
        && source == "Hi there."
      {
        found = Some(style.font_size);
      }
    });
    found.expect("the answer")
  };
  assert_eq!(answer_size(&app), 14.0);
  app.open_settings(Section::Appearance);
  for _ in 0..4 {
    app.click("cfg-step:app.conversation_size:up");
  }
  app.close_settings();
  app.frame(size(), 0.0);
  assert_eq!(answer_size(&app), 18.0);
}
