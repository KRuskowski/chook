//! The sandbox piece of the status line and its popover, with scripted
//! protocol lines: what it shows, the requests its controls send, the
//! keys, a project's limits and a change that needs a restart.

use super::*;
use crate::model::SandboxRow;
use chook_protocol::CommandNetwork;
use gloomy_core::clipboard::MemoryClipboard;
use serde_json::{Value, json};

fn line(v: Value) -> Incoming {
  Incoming::Line(v.to_string())
}

fn event(v: Value) -> Incoming {
  line(json!({"jsonrpc": "2.0", "method": "event", "params": v}))
}

fn size() -> Vec2 {
  Vec2::new(1000.0, 760.0)
}

fn key(k: Key) -> InputEvent {
  InputEvent::key(k, Modifiers::NONE)
}

/// The commands' sandbox of a Linux session with HTTPS.
fn commands() -> Value {
  json!({
    "confined": true, "mechanism": "Landlock ABI 7",
    "layers": ["Landlock ABI 7", "seccomp filter", "user namespace"],
    "network": "provider",
    "network_text": "network: TCP only to ports 443, 53",
    "network_commands": ["git clone*", "git fetch*"],
    "network_live": true, "protect_git": true, "git_protected": true,
    "timeout_secs": 120, "max_timeout_secs": 600, "gaps": []
  })
}

/// The session's sandbox with `commands`.
fn sandbox(commands: Value) -> Value {
  json!({
    "locked": true, "lock": "Landlock fully enforced (ABI 7)",
    "network": "network: TCP only to ports 443, 53",
    "folders": [
      {"path": "/p", "writable": true, "kind": "project"},
      {"path": "/home/me/notes", "writable": false, "kind": "extra"}
    ],
    "commands": commands
  })
}

/// An app whose server answered `initialize` with `sandbox` in its
/// status.
fn ready(sandbox: Value) -> App {
  let mut app = App::session(size(), Path::new("/p"));
  app.outbox();
  app.pump([
    line(json!({"jsonrpc": "2.0", "id": 1, "result": {
      "protocol_version": 1, "server_version": "0.1.0",
      "capabilities": {"approvals": true, "helpers": false,
                       "reasoning": false},
      "models": [{"id": "a", "levels": [], "current": true}],
      "status": {"model": "a", "provider": "p", "mode": "ask",
                 "tools": true, "busy": false, "helpers": [],
                 "folders": [{"name": "p", "path": "/p", "writable": true}],
                 "sandbox": sandbox},
      "sandbox": {"root": "/p", "locked": true, "lock": "Landlock",
                  "helpers": false}}})),
    event(json!({"type": "session_started", "resumed": false,
                 "messages": 0})),
  ]);
  app.outbox();
  app.frame(size(), 0.0);
  app
}

/// The sandbox piece of the status line: its text without the icon, and
/// its markup (with the colours).
fn chip(app: &App) -> (String, String) {
  let pieces = crate::view::status_pieces(&app.model, &app.theme);
  let p = pieces
    .iter()
    .find(|p| p.action == Some("status:sandbox"))
    .expect("the sandbox piece");
  let markup = match p.rich.label(12.0) {
    Widget::Label { text, .. } => text,
    _ => unreachable!(),
  };
  let text = p.rich.text();
  let text = text.split_once(' ').map_or(text, |(_, t)| t).to_string();
  (text, markup)
}

fn texts(w: &Widget, out: &mut String) {
  match w {
    Widget::Label { text, .. } | Widget::Button { text, .. } => {
      out.push_str(text);
      out.push('\n');
    }
    Widget::Markdown { source, .. } => {
      out.push_str(source);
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

/// Every text on show.
fn all_text(app: &App) -> String {
  let mut s = String::new();
  texts(&app.ui, &mut s);
  if let Some(o) = &app.overlay {
    texts(o, &mut s);
  }
  s
}

/// The answer to request `id` of `sandbox/set`, with `commands`.
fn changed(
  id: &chook_protocol::Id,
  commands: Value,
  restart: Option<&str>,
) -> Incoming {
  let mut result = json!({
    "notices": [{"kind": "note", "text": "commands have no network from \
                 the next command on"}],
    "sandbox": sandbox(commands)});
  if let Some(r) = restart {
    result["restart"] = json!(r);
  }
  line(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

#[test]
fn the_chip_says_what_holds_and_a_click_opens_the_popover() {
  let mut app = ready(sandbox(commands()));
  let (text, _) = chip(&app);
  assert_eq!(text, "sandboxed · HTTPS");
  assert!(app.click("status:sandbox"));
  assert!(app.popover_open());
  assert!(matches!(app.model.dialog, Some(Dialog::Sandbox(_))));
  app.frame(size(), 0.0);
  let shown = all_text(&app);
  for want in [
    "Landlock ABI 7 · seccomp filter · user namespace",
    "chook itself: Landlock fully enforced (ABI 7)",
    "/home/me/notes",
    "Network for commands",
    "HTTPS and DNS: port 443 of any site",
    "Protect git's hooks and settings",
    "Time limit 120 s per command, at most 600 s",
  ] {
    assert!(shown.contains(want), "{want} missing in:\n{shown}");
  }
  // The network in use is highlighted; a second click closes it.
  assert_eq!(
    app.model.sandbox_selected(),
    Some(SandboxRow::Net(CommandNetwork::Provider))
  );
  assert!(app.click("status:sandbox"));
  assert!(!app.popover_open());
}

#[test]
fn choosing_a_network_sends_it_and_the_answer_shows() {
  let mut app = ready(sandbox(commands()));
  assert!(app.click("status:sandbox"));
  assert!(app.click("sandbox-net:none"));
  let out = app.outbox();
  assert_eq!(out.len(), 1);
  assert_eq!(out[0].method, "sandbox/set");
  assert_eq!(out[0].params, json!({"network": "none"}));
  // The one in use sends nothing.
  assert!(app.click("sandbox-net:none"));
  assert!(app.outbox().is_empty(), "a second request while one is out");
  let mut c = commands();
  c["network"] = json!("none");
  app.pump([changed(&out[0].id, c, None)]);
  assert_eq!(chip(&app).0, "sandboxed · offline");
  assert!(app.popover_open(), "the popover stays for more changes");
  assert!(app.click("sandbox-net:provider"));
  assert_eq!(app.outbox()[0].params, json!({"network": "provider"}));
}

#[test]
fn the_keys_move_through_the_rows_and_enter_takes_one() {
  let mut app = ready(sandbox(commands()));
  let mut clip = MemoryClipboard::new();
  assert!(app.click("status:sandbox"));
  app.frame(size(), 0.0);
  // From HTTPS up to the listed commands.
  app.input(&key(Key::Up), &mut clip);
  app.input(&key(Key::Enter), &mut clip);
  let out = app.outbox();
  assert_eq!(out[0].params, json!({"network": "listed"}));
  let mut c = commands();
  c["network"] = json!("listed");
  app.pump([changed(&out[0].id, c, None)]);
  app.frame(size(), 0.0);
  // The list is on show: typing goes into its field, Enter adds.
  assert!(all_text(&app).contains("git fetch*"));
  for ch in "npm  ci".chars() {
    app.input(&InputEvent::typed(ch), &mut clip);
  }
  app.input(&key(Key::Enter), &mut clip);
  let out = app.outbox();
  assert_eq!(
    out[0].params,
    json!({"network_commands": ["git clone*", "git fetch*", "npm ci"]})
  );
  app.pump([changed(&out[0].id, commands(), None)]);
  assert!(app.click("sandbox-cmd-remove:0"));
  assert_eq!(
    app.outbox()[0].params,
    json!({"network_commands": ["git fetch*"]})
  );
  // Esc closes it.
  app.input(&key(Key::Escape), &mut clip);
  assert!(!app.popover_open());
}

#[test]
fn a_project_file_that_forbids_more_network_disables_it_with_the_reason() {
  let mut c = commands();
  c["network"] = json!("listed");
  c["network_max"] = json!("listed");
  c["network_max_why"] =
    json!("/p/.chook/config.toml sets [run] network = \"none\"");
  c["protect_git_fixed"] =
    json!("/p/.chook/config.toml sets [run] protect_git = true");
  let mut app = ready(sandbox(c));
  assert!(app.click("status:sandbox"));
  app.frame(size(), 0.0);
  assert!(app.click("sandbox-net:provider"));
  assert!(app.click("sandbox-net:any"));
  assert!(app.click("sandbox-git"));
  assert!(app.outbox().is_empty(), "a loosening was sent");
  let shown = all_text(&app);
  assert!(
    shown.contains("sets [run] network = \"none\", and a project's file"),
    "{shown}"
  );
  assert!(shown.contains("protect_git = true"), "{shown}");
  // Tighter is fine.
  assert!(app.click("sandbox-net:none"));
  assert_eq!(app.outbox()[0].params, json!({"network": "none"}));
}

#[test]
fn loosening_shows_a_warning_and_git_restarts_chook() {
  let mut c = commands();
  c["network"] = json!("any");
  c["protect_git"] = json!(false);
  let mut app = ready(sandbox(c.clone()));
  assert_eq!(chip(&app).0, "sandboxed · open network");
  assert!(app.click("status:sandbox"));
  app.frame(size(), 0.0);
  let shown = all_text(&app);
  assert!(shown.contains("Commands can reach every host and port"));
  assert!(
    shown.contains("a command could leave a git hook"),
    "{shown}"
  );
  assert!(app.click("sandbox-git"));
  let out = app.outbox();
  assert_eq!(out[0].params, json!({"protect_git": true}));
  // The engine plans a restart; the app starts chook again with it.
  app.pump([changed(&out[0].id, c, Some("{\"run\":{}}"))]);
  let launch = app.open_request.take().expect("a restart");
  assert!(
    launch
      .env
      .iter()
      .any(|(k, v)| k == "CHOOK_RESTART" && v == "{\"run\":{}}"),
    "{launch:?}"
  );
  assert!(!app.popover_open());
}

#[test]
fn without_a_sandbox_the_chip_warns() {
  let mut c = commands();
  c["confined"] = json!(false);
  c["layers"] = json!([]);
  c["mechanism"] = json!("Landlock not enforced: this kernel has no Landlock");
  let mut s = sandbox(c);
  s["locked"] = json!(false);
  let mut app = ready(s);
  let (text, markup) = chip(&app);
  assert_eq!(text, "no sandbox");
  let warning = crate::ui::hex(app.theme.colors.warning);
  assert!(markup.contains(&warning), "{markup}");
  assert!(app.click("status:sandbox"));
  app.frame(size(), 0.0);
  let shown = all_text(&app);
  assert!(shown.contains("chook asks before each command"), "{shown}");
  // No network to choose: it is not restricted.
  assert!(!shown.contains("Network for commands"), "{shown}");
  assert!(app.click("sandbox-net:none"));
  assert!(app.outbox().is_empty());
}
