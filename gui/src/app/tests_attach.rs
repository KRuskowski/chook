//! Attachments in the app: files picked, dropped and pasted become chips
//! and go with the next message; a model that does not see images asks
//! first; pictures of the conversation open larger; Ctrl+G opens the
//! larger editor.

use super::*;
use gloomy_core::clipboard::{ClipboardImage, MemoryClipboard};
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

/// An app whose server answered `initialize`; model `a` sees images,
/// `blind` does not.
fn ready() -> App {
  let mut app = App::session(size(), Path::new("/p"));
  app.outbox();
  app.pump([
    line(json!({"jsonrpc": "2.0", "id": 1, "result": {
      "protocol_version": 1, "server_version": "0.1.0",
      "capabilities": {"approvals": true, "helpers": false,
                       "reasoning": false, "attachments": true},
      "models": [
        {"id": "claude-a", "levels": [], "vision": true, "current": true},
        {"id": "blind", "levels": [], "vision": false, "current": false}],
      "status": {"model": "claude-a", "provider": "p", "mode": "ask",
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

fn ctrl(c: &str) -> InputEvent {
  InputEvent::key(Key::Character(c.into()), Modifiers::CTRL)
}

fn typed(app: &mut App, text: &str, clip: &mut MemoryClipboard) {
  for c in text.chars() {
    app.input(&InputEvent::typed(c), clip);
  }
}

fn png(w: u32, h: u32) -> Vec<u8> {
  let mut out = std::io::Cursor::new(Vec::new());
  image::DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
    w,
    h,
    image::Rgb([200, 40, 40]),
  ))
  .write_to(&mut out, image::ImageFormat::Png)
  .unwrap();
  out.into_inner()
}

fn files() -> (tempfile::TempDir, PathBuf, PathBuf) {
  let dir = tempfile::tempdir().unwrap();
  let shot = dir.path().join("shot.png");
  std::fs::write(&shot, png(400, 200)).unwrap();
  let notes = dir.path().join("notes.md");
  std::fs::write(&notes, "# Notes\nfine\n").unwrap();
  (dir, shot, notes)
}

/// Whether the widget `id` is in `w`.
fn has(w: &Widget, id: &str) -> bool {
  let mut found = false;
  walk(w, &mut |w| {
    if w.id() == Some(id) {
      found = true;
    }
  });
  found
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

/// The paths of the image widgets in `w`.
fn pictures(w: &Widget) -> Vec<String> {
  let mut out = Vec::new();
  walk(w, &mut |w| {
    if let Widget::Image { path, .. } = w {
      out.push(path.clone());
    }
  });
  out
}

#[test]
fn picked_files_become_chips_and_go_with_the_message() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  let (_dir, shot, notes) = files();
  // The paperclip asks the glue for the file picker.
  assert!(app.click("attach:pick"));
  assert_eq!(app.glue, [GlueRequest::PickFiles]);
  app.attach_files(&[shot, notes]);
  app.frame(size(), 0.0);
  assert_eq!(app.drafts.len(), 2);
  assert!(has(&app.ui, "chips"));
  assert!(has(&app.ui, "chip:0") && has(&app.ui, "chip:1"));
  let thumb = app.drafts[0].thumb.clone().unwrap();
  assert!(pictures(&app.ui).contains(&thumb), "the chip's thumbnail");
  // Removing one with its ×.
  assert!(app.click("detach:1"));
  assert_eq!(app.drafts.len(), 1);
  typed(&mut app, "what is this?", &mut clip);
  app.input(&key(Key::Enter), &mut clip);
  let out = app.outbox();
  assert_eq!(out[0].method, "turn/send");
  assert_eq!(out[0].params["text"], "what is this?");
  let sent = &out[0].params["attachments"];
  assert_eq!(sent[0]["name"], "shot.png");
  let data = crate::attach::decode(sent[0]["data"].as_str().unwrap()).unwrap();
  assert_eq!(data, png(400, 200));
  // Sent: the chips are gone, the thumbnail freed.
  assert!(app.drafts.is_empty());
  assert!(!gloomy_core::images::contains(&thumb));
}

#[test]
fn files_alone_can_be_sent_and_come_back_with_the_question() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.attach_bytes("a.txt", b"hello".to_vec());
  app.input(&key(Key::Enter), &mut clip);
  let out = app.outbox();
  assert_eq!(out[0].params["text"], "");
  assert_eq!(out[0].params["attachments"][0]["name"], "a.txt");
  // The engine hands the question back (stopped before an answer).
  app.pump([
    event(json!({"type": "user_message", "text": "", "attachments": [
      {"name": "a.txt", "kind": "text", "media_type": "text/plain",
       "size": 5, "lines": 1, "tokens": 22}]})),
    event(json!({"type": "turn_finished", "outcome": "stopped",
      "model": "claude-a", "usage": {"elapsed_ms": 1}, "interrupted": true,
      "added": false, "nothing": true, "returned": "", "retry": false,
      "max_rounds": 30})),
  ]);
  assert_eq!(app.drafts.len(), 1, "the file is back as a chip");
  assert_eq!(app.drafts[0].name, "a.txt");
}

#[test]
fn ctrl_v_attaches_pictures_and_files_and_pastes_text_as_before() {
  let mut app = ready();
  let (_dir, shot, _) = files();
  let mut clip = MemoryClipboard {
    image: Some(ClipboardImage {
      width: 2,
      height: 2,
      rgba: vec![255; 16],
    }),
    ..MemoryClipboard::default()
  };
  app.input(&ctrl("v"), &mut clip);
  assert_eq!(app.drafts.len(), 1);
  assert_eq!(app.drafts[0].name, "pasted-image.png");
  assert!(app.composer.is_empty());
  let mut clip = MemoryClipboard {
    files: vec![shot],
    ..MemoryClipboard::default()
  };
  app.input(&ctrl("v"), &mut clip);
  assert_eq!(app.drafts.len(), 2);
  assert_eq!(app.drafts[1].name, "shot.png");
  let mut clip = MemoryClipboard::new();
  clip.text = Some("plain words".into());
  app.input(&ctrl("v"), &mut clip);
  assert_eq!(app.drafts.len(), 2);
  assert_eq!(app.composer, "plain words");
}

#[test]
fn files_dropped_on_the_window_are_attached() {
  let mut app = ready();
  let (_dir, shot, _) = files();
  app.file_drop(gloomy_app::FileDrop::Hovered(shot.clone()));
  app.frame(size(), 0.0);
  assert!(app.drop_hover);
  assert!(app.overlay.is_some(), "a hint over the window");
  app.file_drop(gloomy_app::FileDrop::Cancelled);
  assert!(!app.drop_hover);
  app.file_drop(gloomy_app::FileDrop::Dropped(shot));
  assert_eq!(app.drafts.len(), 1);
  // A file that cannot go says why.
  let bin = _dir.path().join("tool.bin");
  std::fs::write(&bin, b"\x7fELF\x00\x01").unwrap();
  app.file_drop(gloomy_app::FileDrop::Dropped(bin));
  assert_eq!(app.drafts.len(), 1);
  app.frame(size(), 0.0);
  assert!(
    app
      .toasts
      .toasts()
      .iter()
      .any(|t| t.text.contains("cannot be attached"))
  );
}

#[test]
fn a_model_that_does_not_see_images_asks_before_sending_without() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.pump([event(json!({"type": "status_changed", "model": "blind",
    "provider": "p", "mode": "ask", "tools": true, "busy": false,
    "helpers": []}))]);
  app.attach_bytes("shot.png", png(10, 10));
  app.attach_bytes("a.txt", b"words".to_vec());
  typed(&mut app, "describe", &mut clip);
  app.input(&key(Key::Enter), &mut clip);
  assert!(app.outbox().is_empty(), "nothing sent yet");
  assert!(app.confirm_blind && app.modal());
  assert_eq!(app.composer, "describe");
  // Keep editing: nothing lost.
  app.input(&key(Key::Escape), &mut clip);
  assert!(!app.confirm_blind);
  assert_eq!(app.drafts.len(), 2);
  app.frame(size(), 0.0);
  app.input(&key(Key::Enter), &mut clip);
  assert!(app.confirm_blind);
  assert!(app.click("blind:send"));
  let out = app.outbox();
  let sent = out[0].params["attachments"].as_array().unwrap();
  assert_eq!(sent.len(), 1, "only the text file");
  assert_eq!(sent[0]["name"], "a.txt");
  assert_eq!(out[0].params["text"], "describe");
}

fn user_with_picture() -> Incoming {
  let thumb = crate::attach::encode(&png(256, 128));
  let full = crate::attach::encode(&png(800, 400));
  event(
    json!({"type": "user_message", "text": "look", "attachments": [
    {"name": "shot.png", "kind": "image", "media_type": "image/png",
     "size": 1234, "width": 800, "height": 400, "tokens": 450,
     "thumbnail": thumb, "data": full},
    {"name": "notes.md", "kind": "text", "media_type": "text/plain",
     "size": 12, "lines": 2, "tokens": 30}]}),
  )
}

#[test]
fn pictures_of_the_conversation_open_larger() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.pump([user_with_picture()]);
  app.frame(size(), 0.0);
  let id = app.shown().items().last().unwrap().id;
  let shown = pictures(&app.ui);
  assert_eq!(shown.len(), 1, "{shown:?}");
  assert!(shown[0].starts_with("chook-thumb:"));
  assert!(app.click(&format!("picture:{id}:0")));
  app.frame(size(), 0.0);
  let (full, about) = app.lightbox.clone().unwrap();
  assert!(full.starts_with("chook-full:"));
  assert_eq!(gloomy_core::images::size(&full), Some((800, 400)));
  assert!(about.starts_with("shot.png · 800×400"), "{about}");
  assert!(pictures(app.overlay.as_ref().unwrap()).contains(&full));
  app.input(&key(Key::Escape), &mut clip);
  assert!(app.lightbox.is_none());
  // A click on the dark around it closes it too.
  app.click(&format!("picture:{id}:0"));
  assert!(app.click("lightbox:close"));
  assert!(app.lightbox.is_none());
}

#[test]
fn a_tool_line_shows_what_the_model_looked_at() {
  let mut app = ready();
  let thumb = crate::attach::encode(&png(64, 64));
  app.pump([
    event(json!({"type": "user_message", "text": "q"})),
    event(json!({"type": "tool_started", "id": "t1", "tool": "read",
                 "label": "reading logo.png"})),
    event(
      json!({"type": "tool_finished", "id": "t1", "outcome": "done",
                 "title": "read logo.png", "detail": "image 64×64"}),
    ),
    event(
      json!({"type": "tool_attachments", "id": "t1", "attachments": [
      {"name": "logo.png", "kind": "image", "media_type": "image/png",
       "size": 300, "width": 64, "height": 64, "tokens": 9,
       "thumbnail": thumb}]}),
    ),
  ]);
  app.frame(size(), 0.0);
  let tool = app
    .shown()
    .items()
    .iter()
    .find_map(|i| match &i.entry {
      Entry::Tool { attachments, .. } => Some(attachments.clone()),
      _ => None,
    })
    .unwrap();
  assert_eq!(tool.len(), 1);
  assert_eq!(pictures(&app.ui).len(), 1);
}

#[test]
fn resumed_conversations_show_their_files() {
  let mut t = crate::transcript::Transcript::new();
  let thumb = crate::attach::encode(&png(8, 8));
  let messages: Vec<chook_protocol::HistoryMessage> =
    serde_json::from_value(json!([
      {"role": "user", "text": "see", "attachments": [
        {"name": "a.png", "kind": "image", "media_type": "image/png",
         "size": 9, "width": 8, "height": 8, "tokens": 1,
         "thumbnail": thumb}]},
      {"role": "assistant", "text": "", "tool_calls": [
        {"id": "c1", "name": "read_file", "title": "read b.png"}]},
      {"role": "tool", "text": "image 8×8", "tool_call_id": "c1",
       "attachments": [{"name": "b.png", "kind": "image",
         "media_type": "image/png", "size": 9, "width": 8, "height": 8,
         "tokens": 1}]}
    ]))
    .unwrap();
  t.load_history(&messages);
  let files: Vec<usize> = t
    .items()
    .iter()
    .map(|i| match &i.entry {
      Entry::User { attachments, .. } | Entry::Tool { attachments, .. } => {
        attachments.len()
      }
      _ => 0,
    })
    .collect();
  assert_eq!(files, [1, 1]);
}

#[test]
fn ctrl_g_opens_the_larger_editor_and_puts_the_text_back() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  typed(&mut app, "draft", &mut clip);
  app.input(&ctrl("g"), &mut clip);
  app.frame(size(), 0.0);
  assert!(app.modal());
  assert_eq!(app.editor.as_ref().unwrap().text, "draft");
  assert!(has(app.overlay.as_ref().unwrap(), "editor"));
  // Typing goes into the editor; Enter is a new line there.
  app.input(&key(Key::End), &mut clip);
  app.input(&key(Key::Enter), &mut clip);
  typed(&mut app, "more", &mut clip);
  assert_eq!(app.editor.as_ref().unwrap().text, "draft\nmore");
  assert!(app.outbox().is_empty());
  // Ctrl+P: the preview, and back.
  app.input(&ctrl("p"), &mut clip);
  assert!(app.editor.as_ref().unwrap().preview);
  app.input(&ctrl("p"), &mut clip);
  // Ctrl+S: back into the composer.
  app.input(&ctrl("s"), &mut clip);
  assert!(app.editor.is_none());
  assert_eq!(app.composer, "draft\nmore");
  assert!(app.outbox().is_empty());
  // Esc keeps the editor's text for the next Ctrl+G.
  app.input(&ctrl("g"), &mut clip);
  app.frame(size(), 0.0);
  typed(&mut app, "!", &mut clip);
  app.input(&key(Key::Escape), &mut clip);
  assert!(app.editor.is_none());
  assert_eq!(app.composer, "draft\nmore", "the composer as it was");
  app.input(&ctrl("g"), &mut clip);
  app.frame(size(), 0.0);
  let kept = app.editor.as_ref().unwrap().text.clone();
  assert!(kept.contains('!'), "{kept:?}");
  // Ctrl+Enter puts it back and sends it.
  app.input(&InputEvent::key(Key::Enter, Modifiers::CTRL), &mut clip);
  let out = app.outbox();
  assert_eq!(out[0].method, "turn/send");
  assert_eq!(out[0].params["text"], kept.trim_end());
  assert!(app.composer.is_empty());
}

/// The editor's text field in the overlay.
fn editor_field(app: &App) -> Widget {
  let mut out = None;
  walk(app.overlay.as_ref().unwrap(), &mut |w| {
    if w.id() == Some(crate::view::editor::EDITOR_ID) {
      out = Some(w.clone());
    }
  });
  out.expect("the editor's field")
}

/// The middle of row `row` of the editor's field, `x` px from its left
/// edge (the gutter is at the left).
fn editor_point(app: &App, row: usize, x: f32) -> Vec2 {
  let id = crate::view::editor::EDITOR_ID;
  let b = gloomy_core::text_area::absolute_bounds(
    app.overlay.as_ref().unwrap(),
    &app.interaction,
    id,
  )
  .unwrap();
  let Widget::TextArea {
    style, font_size, ..
  } = editor_field(app)
  else {
    unreachable!()
  };
  let h = font_size * style.line_height;
  Vec2::new(b.x + x, b.y + style.padding + h * (row as f32 + 0.5))
}

#[test]
fn the_editor_has_fira_code_markdown_colours_and_a_line_gutter() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.composer = "# Plan\nfirst step\nsecond step".into();
  app.input(&ctrl("g"), &mut clip);
  app.frame(size(), 0.0);
  let Widget::TextArea {
    font,
    line_numbers,
    wrap,
    highlighter,
    ..
  } = editor_field(&app)
  else {
    unreachable!()
  };
  assert_eq!(font.as_deref(), Some(gloomy_core::fonts::FIRA_CODE));
  assert!(line_numbers && wrap, "both on by default");
  assert_eq!(
    highlighter,
    crate::highlight::markdown_editor("Psychotropic")
  );
  // A click on the number of line 2 selects that line.
  app.pointer_down(editor_point(&app, 1, 14.0), Modifiers::NONE, 10, &mut clip);
  app.pointer_up(editor_point(&app, 1, 14.0));
  let selected = |app: &App| {
    app
      .interaction
      .text_edit(crate::view::editor::EDITOR_ID)
      .and_then(|s| s.editor.selected_text().map(str::to_string))
  };
  assert_eq!(selected(&app).as_deref(), Some("first step\n"));
  // Ctrl+C copies it, as any selection.
  app.input(&ctrl("c"), &mut clip);
  assert_eq!(clip.text.as_deref(), Some("first step\n"));
}

#[test]
fn the_editor_switches_are_remembered_in_the_settings() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.composer = "one\ntwo".into();
  app.input(&ctrl("g"), &mut clip);
  app.frame(size(), 0.0);
  assert!(app.click("editor-opt:numbers"));
  assert!(app.click("editor-opt:wrap"));
  assert!(app.settings_changed);
  assert!(!app.settings.editor_line_numbers && !app.settings.editor_wrap);
  let text = app.settings.to_text();
  assert!(text.contains("editor_line_numbers = false"), "{text}");
  assert!(text.contains("editor_wrap = false"), "{text}");
  app.frame(size(), 0.0);
  let Widget::TextArea {
    line_numbers, wrap, ..
  } = editor_field(&app)
  else {
    unreachable!()
  };
  assert!(!line_numbers && !wrap);
  // Without numbers, a click at the left edge (where the numbers were)
  // puts the caret at the start of the line; it selects nothing.
  app.pointer_down(editor_point(&app, 1, 11.0), Modifiers::NONE, 10, &mut clip);
  app.pointer_up(editor_point(&app, 1, 11.0));
  let state = app
    .interaction
    .text_edit(crate::view::editor::EDITOR_ID)
    .unwrap();
  assert_eq!(state.editor.selection(), None);
  assert_eq!(state.editor.cursor(), 4);
  // Switched on again, in the Instructions panel's editor too (they
  // share the settings).
  assert!(app.click("editor-opt:numbers"));
  assert!(app.settings.editor_line_numbers);
}

#[test]
fn the_composer_has_the_paperclip_screenshot_and_editor_buttons() {
  let mut app = ready();
  app.frame(size(), 0.0);
  for action in ["attach:pick", "attach:screenshot", "editor:open"] {
    let found = (0..900)
      .step_by(3)
      .flat_map(|x| (0..700).step_by(3).map(move |y| (x, y)))
      .any(|(x, y)| {
        app.hit(Vec2::new(x as f32, y as f32)).as_deref() == Some(action)
      });
    assert!(found, "{action}");
  }
  assert!(app.click("attach:screenshot"));
  assert_eq!(app.glue, [GlueRequest::Screenshot { area: true }]);
  // The models popover marks which see images.
  app.click("models");
  app.frame(size(), 0.0);
  let mut eyes = Vec::new();
  walk(app.overlay.as_ref().unwrap(), &mut |w| {
    if let Widget::Label { text, .. } = w
      && (text.contains(ui_icon::Eye.text().as_str())
        || text.contains(ui_icon::EyeOff.text().as_str()))
    {
      eyes.push(text.clone());
    }
  });
  // One per model that says, and the legend.
  assert_eq!(eyes.len(), 3, "{eyes:?}");
  assert!(eyes[0].contains("sees images"), "{eyes:?}");
}
