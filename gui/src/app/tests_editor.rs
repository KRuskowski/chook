//! The editor: the message's tab (Ctrl+G) and its way back into the
//! composer, tabs of project files, instruction files and notes opened,
//! switched and closed, unsaved changes marked, saves through the
//! engine's file path (and what it answers: saved, refused by a rule, a
//! conflict), find and replace, go to line, the marks laid over the
//! text, and how quickly a large file is handled.

use super::*;
use chook_protocol::Id;
use gloomy_core::clipboard::MemoryClipboard;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn line(v: Value) -> Incoming {
  Incoming::Line(v.to_string())
}

fn size() -> Vec2 {
  Vec2::new(1100.0, 700.0)
}

fn ready() -> App {
  let mut app = App::session(size(), Path::new("/p"));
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
    line(json!({"jsonrpc": "2.0", "method": "event", "params":
      {"type": "session_started", "resumed": false, "messages": 0}})),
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

/// The id of the last request in `out` with `method`.
fn id_of(out: &[chook_protocol::Request], method: &str) -> u64 {
  let r = out
    .iter()
    .rev()
    .find(|r| r.method == method)
    .unwrap_or_else(|| panic!("no {method} in {out:?}"));
  match r.id {
    Id::Number(n) => n as u64,
    _ => panic!("not a number id"),
  }
}

fn answer(app: &mut App, id: u64, result: Value) {
  app.pump([line(json!({"jsonrpc": "2.0", "id": id, "result": result}))]);
  app.frame(size(), 0.0);
}

fn refuse(app: &mut App, id: u64, message: &str) {
  app.pump([line(json!({"jsonrpc": "2.0", "id": id,
    "error": {"code": -32000, "message": message}}))]);
  app.frame(size(), 0.0);
}

/// Opens project file `path` and answers its read with `text`.
fn open_file(app: &mut App, path: &str, text: &str, editable: bool) -> u64 {
  let key = app.open_in_editor(EditorDoc::file(path));
  let out = app.outbox();
  assert_eq!(out.last().unwrap().params, json!({"path": path}));
  let id = id_of(&out, "files/read");
  answer(
    app,
    id,
    json!({"path": path, "text": text, "revision": "r1",
           "size": text.len(), "crlf": false, "editable": editable,
           "not_editable": if editable { Value::Null }
             else { json!("your permission rule `deny edit:locked/**` \
                           (user config.toml:2) denies it") }}),
  );
  key
}

fn pane(app: &App) -> &EditorPane {
  app.editor.as_ref().expect("the editor")
}

fn tab(app: &App) -> &EditorTab {
  pane(app).tab().expect("a tab")
}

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

/// The caret of the tab on show, and its selection's other end.
fn caret(app: &App) -> (usize, usize) {
  let s = app.interaction.text_edit(&tab(app).field()).expect("state");
  (s.editor.cursor(), s.editor.anchor())
}

#[test]
fn ctrl_g_writes_the_message_in_a_tab_and_back_into_the_composer() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  typed(&mut app, "draft", &mut clip);
  app.input(&ctrl("g"), &mut clip);
  app.frame(size(), 0.0);
  // A surface beside the conversation, no dialog over it.
  assert!(!app.modal());
  assert!(app.overlay.as_ref().is_none_or(|o| !has(o, "editor")));
  assert!(has(&app.ui, crate::view::editor::SURFACE_ID));
  assert!(has(&app.ui, view::BODY_ID), "the conversation stays");
  assert_eq!(tab(&app).kind, DocKind::Draft);
  assert_eq!(tab(&app).text, "draft");
  assert!(app.editor_focused());
  // Typing goes into the tab; Enter is a new line there.
  app.input(&key(Key::End), &mut clip);
  app.input(&key(Key::Enter), &mut clip);
  typed(&mut app, "more", &mut clip);
  assert_eq!(tab(&app).text, "draft\nmore");
  assert!(app.outbox().is_empty());
  // Ctrl+P: Markdown's preview beside the text, and away again.
  app.input(&ctrl("p"), &mut clip);
  assert!(tab(&app).preview);
  app.frame(size(), 0.0);
  assert!(has(
    &app.ui,
    &format!("editor-preview-box:{}", tab(&app).key)
  ));
  app.input(&ctrl("p"), &mut clip);
  // Ctrl+S: back into the composer; the tab closes.
  app.input(&ctrl("s"), &mut clip);
  assert!(app.editor.is_none());
  assert_eq!(app.composer, "draft\nmore");
  assert!(app.focus_is(COMPOSER_ID));
  assert!(app.outbox().is_empty());
  // Esc goes back to the conversation and keeps the tab for Ctrl+G.
  app.input(&ctrl("g"), &mut clip);
  app.frame(size(), 0.0);
  app.input(&key(Key::End), &mut clip);
  typed(&mut app, "!", &mut clip);
  app.input(&key(Key::Escape), &mut clip);
  app.frame(size(), 0.0);
  assert!(!app.editor_shown());
  assert!(!has(&app.ui, crate::view::editor::SURFACE_ID));
  assert_eq!(app.composer, "draft\nmore", "the composer as it was");
  app.input(&ctrl("g"), &mut clip);
  app.frame(size(), 0.0);
  let kept = tab(&app).text.clone();
  assert_eq!(kept, "draft\nmore!");
  // Ctrl+Enter sends it; the conversation is back.
  app.input(&InputEvent::key(Key::Enter, Modifiers::CTRL), &mut clip);
  let out = app.outbox();
  assert_eq!(out[0].method, "turn/send");
  assert_eq!(out[0].params["text"], kept);
  assert!(app.composer.is_empty());
  assert!(app.editor.is_none());
  assert!(app.focus_is(COMPOSER_ID));
}

#[test]
fn the_message_tab_sends_from_its_button_and_leaves_other_tabs_open() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  open_file(&mut app, "src/lib.rs", "fn a() {}\n", true);
  app.input(&ctrl("g"), &mut clip);
  app.frame(size(), 0.0);
  assert_eq!(pane(&app).tabs.len(), 2);
  assert_eq!(tab(&app).kind, DocKind::Draft, "the message comes first");
  assert_eq!(pane(&app).active, 0);
  typed(&mut app, "look at lib.rs", &mut clip);
  assert!(app.click("editor:send"));
  let out = app.outbox();
  assert_eq!(out[0].method, "turn/send");
  assert_eq!(out[0].params["text"], "look at lib.rs");
  // The file's tab stays, the conversation has the keys.
  assert_eq!(pane(&app).tabs.len(), 1);
  assert!(app.focus_is(COMPOSER_ID));
}

#[test]
fn tabs_open_switch_close_and_mark_unsaved_changes() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  let lib = open_file(&mut app, "src/lib.rs", "fn a() {}\n", true);
  assert_eq!(tab(&app).title, "lib.rs");
  assert!(!tab(&app).dirty() && !tab(&app).loading);
  let readme = open_file(&mut app, "README.md", "# App\n", true);
  assert_eq!(pane(&app).active, 1);
  // The same file again: its tab, no second read.
  app.open_in_editor(EditorDoc::file("./src/lib.rs"));
  assert!(app.outbox().is_empty());
  assert_eq!(pane(&app).active, 0);
  assert_eq!(pane(&app).tabs.len(), 2);
  // Ctrl+Tab and Ctrl+Shift+Tab go round the tabs.
  app.input(&InputEvent::key(Key::Tab, Modifiers::CTRL), &mut clip);
  assert_eq!(tab(&app).key, readme);
  app.input(&InputEvent::key(Key::Tab, Modifiers::CTRL), &mut clip);
  assert_eq!(tab(&app).key, lib);
  app.input(
    &InputEvent::key(
      Key::Tab,
      Modifiers {
        ctrl: true,
        shift: true,
        ..Modifiers::NONE
      },
    ),
    &mut clip,
  );
  assert_eq!(tab(&app).key, readme);
  // A click on a tab shows it.
  assert!(app.click(&format!("editor:tab:{lib}")));
  assert_eq!(tab(&app).key, lib);
  assert!(app.click(&format!("editor:tab:{readme}")));
  // Typing marks the tab as changed: a dot instead of its close button.
  app.input(&key(Key::End), &mut clip);
  typed(&mut app, "More.", &mut clip);
  assert!(tab(&app).dirty());
  app.frame(size(), 0.0);
  let mut dots = 0;
  walk(&app.ui, &mut |w| {
    if let Widget::Label { text, .. } = w
      && text.contains("●")
    {
      dots += 1;
    }
  });
  assert!(dots >= 1, "a dot for the unsaved tab");
  // Ctrl+W on it asks first, in the editor.
  app.input(&ctrl("w"), &mut clip);
  assert_eq!(pane(&app).confirm_close, Some(readme));
  assert_eq!(pane(&app).tabs.len(), 2);
  assert!(!app.modal());
  // Cancel keeps it; Discard closes it.
  assert!(app.click("editor:keep"));
  assert_eq!(pane(&app).confirm_close, None);
  app.input(&ctrl("w"), &mut clip);
  assert!(app.click(&format!("editor:discard:{readme}")));
  assert_eq!(pane(&app).tabs.len(), 1);
  assert_eq!(tab(&app).key, lib);
  // A tab without changes closes at once; the last one closes the
  // editor and the conversation gets the keys.
  app.input(&ctrl("w"), &mut clip);
  assert!(app.editor.is_none());
  assert!(app.focus_is(COMPOSER_ID));
  // Ctrl+W in the conversation is still the session's.
  app.frame(size(), 0.0);
}

#[test]
fn saving_a_file_goes_through_files_write_and_follows_the_answer() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  open_file(&mut app, "src/lib.rs", "fn a() {}\n", true);
  // A file opens with the caret at its top.
  assert_eq!(caret(&app), (0, 0));
  app.input(&InputEvent::key(Key::End, Modifiers::CTRL), &mut clip);
  typed(&mut app, "// x", &mut clip);
  app.input(&ctrl("s"), &mut clip);
  let out = app.outbox();
  let id = id_of(&out, "files/write");
  assert_eq!(
    out.last().unwrap().params,
    json!({"path": "src/lib.rs", "text": "fn a() {}\n// x", "revision": "r1"})
  );
  assert!(tab(&app).saving);
  answer(
    &mut app,
    id,
    json!({"saved": true, "path": "src/lib.rs", "revision": "r2",
           "checkpoint": 4, "note": "Saved src/lib.rs. Undo changes on \
           the last question (or /rewind) puts it back."}),
  );
  assert!(!tab(&app).saving && !tab(&app).dirty());
  assert_eq!(tab(&app).revision.as_deref(), Some("r2"));
  let shown: Vec<String> =
    app.toasts.toasts().iter().map(|t| t.text.clone()).collect();
  assert!(shown.iter().any(|t| t.contains("/rewind")), "{shown:?}");

  // A permission rule refuses: the text stays, unsaved, and why shows.
  typed(&mut app, "!", &mut clip);
  app.input(&ctrl("s"), &mut clip);
  let id = id_of(&app.outbox(), "files/write");
  refuse(
    &mut app,
    id,
    "not saved: your permission rule `deny edit:src/**` (user config) \
     does not allow changing `src/lib.rs`",
  );
  assert!(tab(&app).dirty() && !tab(&app).saving);
  let shown: Vec<String> =
    app.toasts.toasts().iter().map(|t| t.text.clone()).collect();
  assert!(
    shown.iter().any(|t| t.contains("deny edit:src/**")),
    "{shown:?}"
  );

  // Changed elsewhere: nothing saved; overwrite goes over the revision
  // found then.
  app.input(&ctrl("s"), &mut clip);
  let id = id_of(&app.outbox(), "files/write");
  answer(
    &mut app,
    id,
    json!({"saved": false, "path": "src/lib.rs", "revision": "r9",
           "current": "fn other() {}\n"}),
  );
  assert!(tab(&app).conflict.is_some());
  // Ctrl+S waits for a choice.
  app.input(&ctrl("s"), &mut clip);
  assert!(app.outbox().is_empty());
  assert!(app.click("editor:overwrite"));
  let out = app.outbox();
  assert_eq!(out.last().unwrap().params["revision"], "r9");
  // Or the file as it is now.
  assert!(app.click("editor:reload") || tab(&app).conflict.is_none());
}

#[test]
fn a_file_the_rules_keep_from_changing_opens_read_only() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  open_file(&mut app, "locked/api.md", "# API\n", false);
  let why = tab(&app).read_only.clone().expect("read-only");
  assert!(why.contains("deny edit:locked/**"), "{why}");
  typed(&mut app, "x", &mut clip);
  assert_eq!(tab(&app).text, "# API\n", "nothing typed in");
  app.input(&ctrl("s"), &mut clip);
  assert!(app.outbox().is_empty(), "no save asked for");
  // A file that cannot be read says why.
  app.open_in_editor(EditorDoc::file("private/x.md"));
  let id = id_of(&app.outbox(), "files/read");
  refuse(
    &mut app,
    id,
    "your permission rule `deny read:private/**` keeps it closed",
  );
  assert!(tab(&app).error.as_deref().unwrap().contains("private"));
  assert!(tab(&app).read_only.is_some());
}

#[test]
fn an_office_document_opens_as_its_converted_text_read_only() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  let key = app.open_in_editor(EditorDoc::file("docs/minutes.docx"));
  let id = id_of(&app.outbox(), "files/read");
  let text =
    "[minutes.docx: a Word document (.docx), converted]\n\n# Minutes\n";
  answer(
    &mut app,
    id,
    json!({"path": "docs/minutes.docx", "text": text, "revision": "r1",
           "size": 9000, "crlf": false, "editable": false,
           "not_editable": "converted from .docx — edit the original in \
                            Word; this shows the file as last saved"}),
  );
  assert_eq!(tab(&app).key, key);
  let why = tab(&app).read_only.clone().expect("read-only");
  assert!(why.starts_with("converted from .docx"), "{why}");
  // Its text is Markdown: coloured so, with the preview.
  assert!(tab(&app).markdown());
  typed(&mut app, "x", &mut clip);
  assert_eq!(tab(&app).text, text, "nothing typed in");
  app.input(&ctrl("s"), &mut clip);
  assert!(app.outbox().is_empty(), "no save asked for");
}

#[test]
fn notes_and_instructions_save_where_they_belong() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  app.open_in_editor(EditorDoc::memory_note(
    "@project/style",
    "How the code looks",
    "Two spaces.",
    chook_protocol::MemoryKind::Feedback,
    2,
  ));
  app.frame(size(), 0.0);
  assert!(app.outbox().is_empty(), "a note comes with its text");
  assert_eq!(tab(&app).title, "style.md");
  app.input(&key(Key::End), &mut clip);
  typed(&mut app, " No tabs.", &mut clip);
  app.input(&ctrl("s"), &mut clip);
  let out = app.outbox();
  let r = out.last().unwrap();
  assert_eq!(r.method, "memory/update");
  assert_eq!(r.params["name"], "@project/style");
  assert_eq!(r.params["body"], "Two spaces. No tabs.");
  assert_eq!(r.params["description"], "How the code looks");
  assert_eq!(r.params["importance"], 2);
  let id = id_of(&out, "memory/update");
  answer(&mut app, id, json!({"notices": []}));
  assert!(!tab(&app).dirty());

  app.open_in_editor(EditorDoc::instructions("CHOOK.md", "CHOOK.md"));
  let id = id_of(&app.outbox(), "instructions/read");
  answer(
    &mut app,
    id,
    json!({"file": {"id": "CHOOK.md", "scope": "project",
                    "author": "repository", "path": "CHOOK.md",
                    "exists": true, "size": 6, "loaded": true,
                    "editable": true},
           "text": "# App\n", "revision": "i1"}),
  );
  assert_eq!(tab(&app).text, "# App\n");
  app.input(&InputEvent::key(Key::End, Modifiers::CTRL), &mut clip);
  typed(&mut app, "Be brief.", &mut clip);
  app.input(&ctrl("s"), &mut clip);
  let out = app.outbox();
  assert_eq!(
    out.last().unwrap().params,
    json!({"file": "CHOOK.md", "text": "# App\nBe brief.", "revision": "i1"})
  );
}

const CODE: &str = "fn alpha(a: u8) -> u8 {\n  a + 1\n}\n\nfn beta() {\n  \
                    alpha(2);\n}\n";

#[test]
fn find_and_replace_in_a_tab() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  open_file(&mut app, "src/lib.rs", CODE, true);
  app.input(&ctrl("f"), &mut clip);
  app.frame(size(), 0.0);
  assert!(app.focus_is(crate::view::editor::FIND_ID));
  typed(&mut app, "alpha", &mut clip);
  let find = |app: &App| pane(app).find.clone().expect("the find bar");
  assert_eq!(find(&app).matches.len(), 2);
  // Typing selected the first match from the caret on.
  assert_eq!(find(&app).current, Some(0));
  assert_eq!(caret(&app), (8, 3));
  // Enter: the next; Shift+Enter: the one before (round).
  app.input(&key(Key::Enter), &mut clip);
  assert_eq!(find(&app).current, Some(1));
  let second = CODE.rfind("alpha").unwrap();
  assert_eq!(caret(&app), (second + 5, second));
  app.input(&InputEvent::key(Key::Enter, Modifiers::SHIFT), &mut clip);
  assert_eq!(find(&app).current, Some(0));
  // A regular expression, with Alt+R.
  app.input(
    &InputEvent::key(Key::Character("r".into()), Modifiers::ALT),
    &mut clip,
  );
  assert!(find(&app).query.regex);
  for _ in 0..5 {
    app.input(&key(Key::Backspace), &mut clip);
  }
  typed(&mut app, r"^fn (\w+", &mut clip);
  assert!(find(&app).error.is_some(), "not closed yet");
  typed(&mut app, ")", &mut clip);
  assert_eq!(find(&app).matches.len(), 2);
  // Ctrl+H: the replace field; `$1` takes the group.
  app.input(&ctrl("h"), &mut clip);
  app.frame(size(), 0.0);
  assert!(app.focus_is(crate::view::editor::REPLACE_ID));
  typed(&mut app, "pub fn $1", &mut clip);
  // The caret was past `fn alpha`: the next match is `fn beta`.
  app.input(&key(Key::Enter), &mut clip);
  assert!(
    tab(&app).text.contains("\npub fn beta"),
    "{}",
    tab(&app).text
  );
  assert!(tab(&app).text.starts_with("fn alpha"), "one replaced");
  assert!(app.click("editor:replace-all"));
  assert!(tab(&app).text.starts_with("pub fn alpha(a: u8)"));
  assert!(!tab(&app).text.contains("pub pub"), "{}", tab(&app).text);
  // Undo takes the replacing back step by step (all, then the one).
  app.interaction.focused_id = Some(tab(&app).field());
  app.input(&ctrl("z"), &mut clip);
  assert!(tab(&app).text.starts_with("fn alpha"));
  assert!(tab(&app).text.contains("\npub fn beta"));
  app.input(&ctrl("z"), &mut clip);
  assert_eq!(tab(&app).text, CODE);
  // Esc in the bar closes it and gives the text the keys.
  app.input(&ctrl("f"), &mut clip);
  app.frame(size(), 0.0);
  app.input(&key(Key::Escape), &mut clip);
  assert!(pane(&app).find.is_none());
  assert!(app.focus_is(&tab(&app).field()));
}

#[test]
fn the_marks_show_the_matches_and_the_bracket_at_the_caret() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  open_file(&mut app, "src/lib.rs", CODE, true);
  let marks = |app: &App| {
    let mut n = 0;
    walk(&app.ui, &mut |w| {
      if let Widget::Container { id, children, .. } = w
        && id.as_deref() == Some(crate::view::editor::BODY_HOLDER)
      {
        n = children.len() - 1;
      }
    });
    n
  };
  // The caret before `(`: it and its `)` are framed.
  app.input(&InputEvent::key(Key::Home, Modifiers::CTRL), &mut clip);
  for _ in 0..8 {
    app.input(&key(Key::Right), &mut clip);
  }
  app.frame(size(), 0.0);
  assert_eq!(marks(&app), 2, "the bracket pair");
  // After it, still; one further on, none.
  app.input(&key(Key::Right), &mut clip);
  app.frame(size(), 0.0);
  assert_eq!(marks(&app), 2, "the bracket before the caret");
  app.input(&key(Key::Right), &mut clip);
  app.frame(size(), 0.0);
  assert_eq!(marks(&app), 0, "no bracket at the caret");
  // Every match of a search, wherever the caret is.
  app.input(&ctrl("f"), &mut clip);
  app.frame(size(), 0.0);
  typed(&mut app, "a", &mut clip);
  app.frame(size(), 0.0);
  let n = pane(&app).find.as_ref().unwrap().matches.len();
  assert!(n >= 5, "{n}");
  assert_eq!(marks(&app), n);
}

#[test]
fn go_to_line_moves_the_caret_and_scrolls_to_it() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  let text: String = (1..=600).map(|i| format!("line {i}\n")).collect();
  open_file(&mut app, "notes.txt", &text, true);
  app.frame(size(), 0.0);
  app.input(&ctrl("l"), &mut clip);
  app.frame(size(), 0.0);
  assert!(app.focus_is(crate::view::editor::GOTO_ID));
  typed(&mut app, "400:3", &mut clip);
  app.input(&key(Key::Enter), &mut clip);
  assert!(pane(&app).goto.is_none());
  let want = crate::editing::offset_of(&text, 400, 3);
  assert_eq!(caret(&app), (want, want));
  assert!(app.focus_is(&tab(&app).field()));
  app.frame(size(), 0.0);
  let id = tab(&app).field();
  let scroll = app.interaction.text_edit(&id).unwrap().scroll_y;
  assert!(scroll > 300.0 * 15.0, "scrolled to line 400: {scroll}");
  // The caret is drawn inside the field.
  let field = absolute_bounds(&app.ui, &app.interaction, &id).unwrap();
  let (pos, _) =
    gloomy_core::text_area::ime_cursor_area(&app.ui, &app.interaction).unwrap();
  assert!(pos.y > field.y && pos.y < field.y + field.height, "{pos:?}");
  // The status bar says where it is.
  let mut status = String::new();
  walk(&app.ui, &mut |w| {
    if let Widget::Label { text, .. } = w {
      status.push_str(text);
      status.push('\n');
    }
  });
  assert!(status.contains("Ln 400, Col 3"), "{status}");
}

#[test]
fn the_editor_can_take_the_conversations_place_and_give_it_back() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  open_file(&mut app, "src/lib.rs", "fn a() {}\n", true);
  app.frame(size(), 0.0);
  assert!(has(&app.ui, view::BODY_ID));
  app.input(
    &InputEvent::key(
      Key::Character("e".into()),
      Modifiers {
        ctrl: true,
        shift: true,
        ..Modifiers::NONE
      },
    ),
    &mut clip,
  );
  app.frame(size(), 0.0);
  assert!(pane(&app).maximized);
  assert!(!has(&app.ui, view::BODY_ID), "in the conversation's place");
  assert!(app.click("editor:max"));
  app.frame(size(), 0.0);
  assert!(has(&app.ui, view::BODY_ID));
  // Ctrl+E: the keys to the conversation and back.
  app.input(&ctrl("e"), &mut clip);
  assert!(app.focus_is(COMPOSER_ID));
  app.input(&ctrl("e"), &mut clip);
  assert!(app.editor_focused());
}

/// Rust source of `lines` lines.
fn big_rust(lines: usize) -> String {
  let mut s = String::new();
  let mut i = 0;
  while s.lines().count() < lines {
    s.push_str(&format!(
      "/// Doubles {i}.\npub fn double_{i}(x: u64) -> u64 {{\n  \
       let s = \"text {i}\";\n  x * 2 + s.len() as u64\n}}\n\n"
    ));
    i += 1;
  }
  s
}

/// What drawing the frame does to the text field: lays its text out
/// and colours it (gloomy caches both; an edit redoes the lines it
/// changed).
fn draw(app: &App) {
  let mut i = app.interaction.clone();
  i.focused_id = Some(tab(app).field());
  gloomy_core::text_area::ime_cursor_area(&app.ui, &i).expect("the caret");
}

/// The times of `n` runs of `f`, sorted.
fn timed(n: usize, mut f: impl FnMut()) -> Vec<Duration> {
  let mut times: Vec<Duration> = (0..n)
    .map(|_| {
      let t = Instant::now();
      f();
      t.elapsed()
    })
    .collect();
  times.sort();
  times
}

/// The median of `n` runs of `f`.
fn median(n: usize, f: impl FnMut()) -> Duration {
  timed(n, f)[n / 2]
}

#[test]
fn a_large_file_stays_quick_to_open_scroll_and_type_in() {
  // The budgets hold for a debug build on a busy machine; a release
  // build is about ten times as quick (see the README).
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  let text = big_rust(10_000);
  let lines = crate::editing::line_count(&text);
  assert!(lines >= 10_000);
  let t = Instant::now();
  open_file(&mut app, "src/big.rs", &text, true);
  app.frame(size(), 0.0);
  draw(&app);
  let open = t.elapsed();
  let id = tab(&app).field();
  // Only the lines around those on show are coloured.
  let window = tab(&app).window.expect("a window");
  assert!(window.1 - window.0 < 1500, "{window:?}");
  // A frame with nothing changed.
  let idle = median(5, || {
    app.frame(size(), 0.0);
    draw(&app);
  });
  // Typing at the top, including what opens a comment over everything
  // below it.
  app.input(&InputEvent::key(Key::Home, Modifiers::CTRL), &mut clip);
  let mut chars = "/*x".chars();
  // The slowest key counts: `/*` colours everything below again
  // unless only the lines around those on show are coloured.
  let typing = *timed(3, || {
    let c = chars.next().unwrap();
    app.input(&InputEvent::typed(c), &mut clip);
    app.frame(size(), 0.0);
    draw(&app);
  })
  .last()
  .unwrap();
  assert!(tab(&app).text.starts_with("/*x"));
  // Scrolling to the middle moves the coloured lines along.
  let field = absolute_bounds(&app.ui, &app.interaction, &id).unwrap();
  let mid = Vec2::new(field.x + 200.0, field.y + 100.0);
  let mut step = 0;
  let scrolling = median(5, || {
    step += 1;
    app.scroll(mid, 19.0 * 1000.0 * step as f32);
    app.frame(size(), 0.0);
    draw(&app);
  });
  let moved = tab(&app).window.unwrap();
  assert!(moved.0 > window.0, "{moved:?} after {window:?}");
  eprintln!(
    "large file ({lines} lines): open {open:?}, idle frame {idle:?}, \
     typing {typing:?}, scrolling {scrolling:?}"
  );
  assert!(open < Duration::from_millis(2500), "open {open:?}");
  assert!(idle < Duration::from_millis(300), "idle {idle:?}");
  assert!(typing < Duration::from_millis(250), "typing {typing:?}");
  assert!(
    scrolling < Duration::from_millis(1500),
    "scrolling {scrolling:?}"
  );
}

#[test]
fn files_open_from_tool_lines_changes_and_the_folders_popover() {
  assert_eq!(
    view::changed_file("read src/a.rs (lines 1-9)").as_deref(),
    Some("src/a.rs")
  );
  assert_eq!(
    view::changed_file("edit_file docs/b c.md").as_deref(),
    Some("docs/b c.md")
  );
  assert_eq!(view::changed_file("run `ls`"), None);
  assert_eq!(view::changed_file("list src"), None);
  let mut app = ready();
  let event =
    |v: Value| line(json!({"jsonrpc": "2.0", "method": "event", "params": v}));
  app.pump([
    event(json!({"type": "user_message", "text": "fix calc"})),
    event(json!({"type": "tool_started", "id": "t1", "tool": "read",
                 "label": "reading src/calc.rs"})),
    event(
      json!({"type": "tool_finished", "id": "t1", "outcome": "done",
                 "title": "read src/calc.rs", "detail": "42 lines"}),
    ),
    event(
      json!({"type": "change_shown", "title": "edit_file src/x.rs",
                 "summary": "+1 -1",
                 "diff": "--- a/src/x.rs\n+++ b/src/x.rs\n@@ -1 +1 @@\n\
                          -a\n+b\n"}),
    ),
  ]);
  app.frame(size(), 0.0);
  // The change's card has a button; the line of work a link.
  let mut actions = Vec::new();
  let mut sources = String::new();
  walk(&app.ui, &mut |w| match w {
    Widget::Button { action, .. } if action.starts_with("editor:file:") => {
      actions.push(action.clone())
    }
    Widget::Markdown { source, .. } => sources.push_str(source),
    _ => {}
  });
  assert_eq!(actions, ["editor:file:src/x.rs"]);
  assert!(
    sources.contains("read [src/calc.rs](chook-file:src/calc.rs)"),
    "{sources}"
  );
  let link = gloomy_core::markdown::link_action("e3", "chook-file:src/calc.rs");
  assert!(app.click(&link));
  let out = app.outbox();
  assert_eq!(out.last().unwrap().method, "files/read");
  assert_eq!(out.last().unwrap().params, json!({"path": "src/calc.rs"}));
  assert_eq!(tab(&app).title, "calc.rs");
  assert!(tab(&app).loading);
  // The folders popover's field opens one typed in.
  app.open_file_input = "Cargo.toml".into();
  assert!(app.click("folder-open-file"));
  assert_eq!(
    app.outbox().last().unwrap().params,
    json!({"path": "Cargo.toml"})
  );
  assert_eq!(pane(&app).tabs.len(), 2);
  assert!(app.open_file_input.is_empty());
}

#[test]
fn the_instructions_panel_hands_its_file_to_the_editor() {
  let mut app = ready();
  app.click("instructions");
  let id = id_of(&app.outbox(), "instructions/list");
  let file = json!({"id": "global", "scope": "global", "author": "user",
                    "path": "~/.config/chook/CHOOK.md", "exists": true,
                    "size": 18, "loaded": true, "editable": true});
  answer(
    &mut app,
    id,
    json!({"files": [file], "enabled": true,
                              "limit": 32768}),
  );
  let id = id_of(&app.outbox(), "instructions/read");
  answer(
    &mut app,
    id,
    json!({"file": file, "text": "Answer in German.\n",
                              "revision": "g1"}),
  );
  // Typed in the panel, not saved yet.
  app.instr_text = "Answer in Dutch.\n".into();
  assert!(app.click("instr-editor"));
  assert!(app.model.instructions().is_none(), "the panel closes");
  let t = tab(&app);
  assert_eq!(t.title, "CHOOK.md");
  assert_eq!(t.path, "~/.config/chook/CHOOK.md");
  assert_eq!(t.text, "Answer in Dutch.\n");
  assert!(t.dirty(), "still unsaved");
  assert!(app.outbox().is_empty(), "no second read");
  let mut clip = MemoryClipboard::new();
  app.input(&ctrl("s"), &mut clip);
  let out = app.outbox();
  assert_eq!(
    out.last().unwrap().params,
    json!({"file": "global", "text": "Answer in Dutch.\n", "revision": "g1"})
  );
}

fn event(app: &mut App, params: Value) {
  app.pump([line(json!({"jsonrpc": "2.0", "method": "event",
                        "params": params}))]);
  app.frame(size(), 0.0);
}

/// Every text on show.
fn all_text(app: &App) -> String {
  fn texts(w: &Widget, out: &mut String) {
    match w {
      Widget::Label { text, .. } | Widget::Button { text, .. } => {
        out.push_str(text);
        out.push('\n');
      }
      Widget::Container { children, .. } => {
        for c in children {
          texts(c, out);
        }
      }
      _ => {}
    }
  }
  let mut s = String::new();
  texts(&app.ui, &mut s);
  s
}

fn toasts(app: &App) -> Vec<String> {
  app.toasts.toasts().iter().map(|t| t.text.clone()).collect()
}

/// A turn runs: chook said so.
fn busy(app: &mut App) {
  event(
    app,
    json!({"type": "status_changed", "model": "m", "provider": "p",
           "mode": "ask", "tools": true, "busy": true, "helpers": []}),
  );
  assert!(app.model.busy());
}

#[test]
fn during_a_turn_a_file_opens_at_once_and_a_save_says_it_waits() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  busy(&mut app);
  // The read goes out at once and its answer opens the tab: no
  // "Opening…" and nothing about the turn.
  open_file(&mut app, "src/lib.rs", "fn a() {}\n", true);
  let t = tab(&app);
  assert!(!t.loading && t.read_only.is_none(), "{t:?}");
  let shown = all_text(&app);
  assert!(!shown.contains("Opening"), "{shown}");
  assert!(!shown.contains("after this turn"), "{shown}");
  assert!(
    !toasts(&app).iter().any(|t| t.contains("after this turn")),
    "{:?}",
    toasts(&app)
  );

  // A save waits for the turn, and the tab says so.
  app.input(&InputEvent::key(Key::End, Modifiers::CTRL), &mut clip);
  typed(&mut app, "// x", &mut clip);
  app.input(&ctrl("s"), &mut clip);
  let id = id_of(&app.outbox(), "files/write");
  event(
    &mut app,
    json!({"type": "request_waiting", "id": id, "method": "files/write"}),
  );
  assert!(app.model.editor_save_waits(tab(&app).key));
  let shown = all_text(&app);
  assert!(shown.contains("Saves after this turn"), "{shown}");
  assert!(!shown.contains("Saving…"), "{shown}");
  assert!(
    toasts(&app)
      .iter()
      .any(|t| t.contains("Your file is saved after this turn.")),
    "{:?}",
    toasts(&app)
  );
  answer(
    &mut app,
    id,
    json!({"saved": true, "path": "src/lib.rs", "revision": "r2"}),
  );
  assert!(!tab(&app).saving && !tab(&app).dirty());
  assert!(!all_text(&app).contains("Saves after this turn"));
}

#[test]
fn a_file_changed_while_open_offers_the_new_text() {
  let mut app = ready();
  let mut clip = MemoryClipboard::new();
  open_file(&mut app, "src/lib.rs", "fn a() {}\n", true);
  assert!(app.outbox().is_empty());

  // The model changes files: the open one is read again.
  event(
    &mut app,
    json!({"type": "change_shown", "title": "write_file src/lib.rs",
           "summary": "Write src/lib.rs", "diff": ""}),
  );
  let out = app.outbox();
  assert_eq!(out.last().unwrap().params, json!({"path": "src/lib.rs"}));
  let id = id_of(&out, "files/read");
  answer(
    &mut app,
    id,
    json!({"path": "src/lib.rs", "text": "fn model() {}\n",
           "revision": "r2", "size": 14, "crlf": false, "editable": true}),
  );
  // Offered, not put over the text.
  assert_eq!(tab(&app).text, "fn a() {}\n");
  assert!(tab(&app).changed.is_some());
  assert!(all_text(&app).contains("Changed on disk while open."));
  assert!(app.click("editor:reload-changed"));
  app.frame(size(), 0.0);
  let t = tab(&app);
  assert_eq!(t.text, "fn model() {}\n");
  assert_eq!(t.revision.as_deref(), Some("r2"));
  assert!(t.changed.is_none() && !t.dirty());

  // Read again as it is: nothing to say.
  event(
    &mut app,
    json!({"type": "checkpoint_recorded", "turn": 1,
                          "files": ["src/lib.rs"]}),
  );
  let id = id_of(&app.outbox(), "files/read");
  answer(
    &mut app,
    id,
    json!({"path": "src/lib.rs", "text": "fn model() {}\n",
           "revision": "r2", "size": 14, "crlf": false, "editable": true}),
  );
  assert!(tab(&app).changed.is_none());
  assert!(!all_text(&app).contains("Changed on disk"));

  // With edits of the user's: they stay; kept, the same change is not
  // offered again (a save then shows the conflict).
  typed(&mut app, "// mine", &mut clip);
  event(
    &mut app,
    json!({"type": "checkpoint_recorded", "turn": 1,
                          "files": ["src/lib.rs"]}),
  );
  let id = id_of(&app.outbox(), "files/read");
  let other = json!({"path": "src/lib.rs", "text": "fn other() {}\n",
                     "revision": "r3", "size": 14, "crlf": false,
                     "editable": true});
  answer(&mut app, id, other.clone());
  assert!(tab(&app).dirty());
  assert!(all_text(&app).contains("your edits are not saved yet"));
  assert!(app.click("editor:keep-changed"));
  app.frame(size(), 0.0);
  assert!(tab(&app).changed.is_none() && tab(&app).dirty());
  event(
    &mut app,
    json!({"type": "checkpoint_recorded", "turn": 1,
                          "files": ["src/lib.rs"]}),
  );
  let id = id_of(&app.outbox(), "files/read");
  answer(&mut app, id, other);
  assert!(tab(&app).changed.is_none(), "not offered again");

  // Events that change nothing read nothing.
  event(&mut app, json!({"type": "request_started", "model": "m"}));
  assert!(app.outbox().is_empty());
}
