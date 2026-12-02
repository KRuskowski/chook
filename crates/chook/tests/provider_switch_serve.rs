//! Switching the provider of a running `chook serve` (`provider/set`) and
//! reading its settings again (`providers/reload`), against scripted
//! gateways that record which address and key each request came with:
//!
//! - a provider added to the config while the session runs (its key in
//!   chook's key folder, on the same server as the session's provider)
//!   is switched to in place; the next request goes to its address with
//!   its key, and the conversation goes on;
//! - a changed key is used after `providers/reload`; a provider taken
//!   out of the config leaves the session working;
//! - a provider on a port the session's sandbox does not reach is
//!   switched to by a restart that keeps the conversation.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::sync::{Arc, Mutex};

use common::Server;
use serde_json::{Value, json};

/// One chat request a gateway got: its path, its `Authorization`, its
/// body.
#[derive(Debug, Clone)]
struct Seen {
  path: String,
  auth: String,
  body: Value,
}

type Log = Arc<Mutex<Vec<Seen>>>;

/// A gateway on a port of its own: lists models `m1`, `m2` and `mf`
/// (`GET .../models`) and answers each chat request with `answer N`.
fn gateway() -> (String, Log) {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let base = format!("http://{}", listener.local_addr().unwrap());
  let log: Log = Arc::default();
  let seen = Arc::clone(&log);
  std::thread::spawn(move || {
    for mut stream in listener.incoming().flatten() {
      let seen = Arc::clone(&seen);
      std::thread::spawn(move || {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut first = String::new();
        if reader.read_line(&mut first).is_err() {
          return;
        }
        let mut len = 0;
        let mut auth = String::new();
        loop {
          let mut h = String::new();
          if reader.read_line(&mut h).unwrap_or(0) == 0 {
            return;
          }
          let h = h.trim_end();
          if h.is_empty() {
            break;
          }
          if let Some((k, v)) = h.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
              len = v.trim().parse().unwrap_or(0);
            }
            if k.eq_ignore_ascii_case("authorization") {
              auth = v.trim().to_string();
            }
          }
        }
        let mut body = vec![0; len];
        if reader.read_exact(&mut body).is_err() {
          return;
        }
        let path = first.split_whitespace().nth(1).unwrap_or("").to_string();
        if first.starts_with("GET") {
          let body = r#"{"object":"list","data":[{"id":"m1"},{"id":"m2"},
            {"id":"mf"}]}"#;
          let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
          );
          return;
        }
        let body: Value = serde_json::from_slice(&body).unwrap_or_default();
        let n = {
          let mut log = seen.lock().unwrap();
          log.push(Seen { path, auth, body });
          log.len()
        };
        let _ = write!(
          stream,
          "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
           Connection: close\r\n\r\n"
        );
        let chunk = json!({"choices": [{"index": 0,
                           "delta": {"content": format!("answer {n}")}}]});
        let _ = write!(stream, "data: {chunk}\n\n");
        let _ = write!(
          stream,
          "data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":3,\
           \"completion_tokens\":4}}}}\n\ndata: [DONE]\n\n"
        );
      });
    }
  });
  (base, log)
}

/// A throw-away home with a project folder.
fn world() -> (tempfile::TempDir, std::path::PathBuf) {
  let home = tempfile::tempdir().unwrap();
  let project = home.path().join("app");
  std::fs::create_dir_all(&project).unwrap();
  (home, project)
}

/// Keeps `key` for `provider` as `chook --login` does with
/// `key_store = "file"`: in the key folder next to the config.
fn store_key(home: &Path, provider: &str, key: &str) {
  let dir = home.join("keys");
  std::fs::create_dir_all(&dir).unwrap();
  let file = dir.join(provider);
  std::fs::write(&file, key).unwrap();
  #[cfg(unix)]
  {
    use std::os::unix::fs::PermissionsExt;
    let mode = std::fs::Permissions::from_mode(0o700);
    std::fs::set_permissions(&dir, mode).unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600))
      .unwrap();
  }
}

fn write_config(home: &Path, text: &str) {
  std::fs::write(home.join("config.toml"), text).unwrap();
}

/// The config with provider `one` (the default) and, when given, more
/// sections.
fn config(base: &str, more: &str) -> String {
  format!(
    "default = \"one\"\nkey_store = \"file\"\n\n[providers.one]\nurl = \
     \"{base}/one/v1\"\nmodel = \"m1\"\nkey = \"sk-one\"\n{more}"
  )
}

/// The text of the messages of a request, in order.
fn texts(body: &Value) -> Vec<String> {
  body["messages"]
    .as_array()
    .into_iter()
    .flatten()
    .map(common::content_text)
    .collect()
}

fn notices(result: &Value) -> String {
  result["notices"]
    .as_array()
    .into_iter()
    .flatten()
    .map(|n| n["text"].as_str().unwrap_or("").to_string())
    .collect::<Vec<_>>()
    .join("\n")
}

fn last(log: &Log) -> Seen {
  log.lock().unwrap().last().cloned().expect("a request")
}

#[test]
fn a_provider_added_while_the_session_runs_takes_over_the_conversation() {
  let (home, project) = world();
  let (base, log) = gateway();
  write_config(home.path(), &config(&base, ""));
  let (mut server, init) =
    Server::launch_args(home.path(), &project, &[], &[], json!({}));
  assert_eq!(init["status"]["provider"], "one", "{init}");
  server.turn(json!({"text": "hello"}));
  let first = last(&log);
  assert_eq!(first.path, "/one/v1/chat/completions");
  assert_eq!(first.auth, "Bearer sk-one");

  // Settings adds `two` on the same server, its key kept in a file.
  store_key(home.path(), "two", "sk-two");
  write_config(
    home.path(),
    &config(
      &base,
      &format!("\n[providers.two]\nurl = \"{base}/two/v1\"\nmodel = \"m2\"\n"),
    ),
  );
  let changed =
    server.ok("provider/set", json!({"provider": "two", "model": "m2"}));
  common::fits("provider-changed.json", &changed);
  assert_eq!(changed["provider"], "two", "{changed}");
  assert_eq!(changed["model"], "m2");
  assert!(changed.get("restart").is_none(), "{changed}");
  assert!(notices(&changed).contains("via two"), "{changed}");
  let status = server.ok("status", json!({}));
  assert_eq!(status["provider"], "two", "{status}");
  assert_eq!(status["model"], "m2");

  server.turn(json!({"text": "and now?"}));
  let second = last(&log);
  assert_eq!(second.path, "/two/v1/chat/completions");
  assert_eq!(second.auth, "Bearer sk-two");
  assert_eq!(second.body["model"], "m2");
  let said = texts(&second.body);
  assert!(said.iter().any(|t| t == "hello"), "{said:?}");
  assert!(said.iter().any(|t| t == "answer 1"), "{said:?}");
  assert_eq!(said.last().map(String::as_str), Some("and now?"));

  // A new key for `two`: read again.
  store_key(home.path(), "two", "sk-two-new");
  let changed = server.ok("providers/reload", json!({}));
  common::fits("changed.json", &changed);
  assert!(notices(&changed).contains("changed"), "{changed}");
  server.turn(json!({"text": "third"}));
  assert_eq!(last(&log).auth, "Bearer sk-two-new");
  // Nothing changed: nothing to say.
  let same = server.ok("providers/reload", json!({}));
  assert_eq!(notices(&same), "", "{same}");

  // `two` removed from the settings: the session goes on with it, and
  // switching to it again is refused.
  write_config(home.path(), &config(&base, ""));
  std::fs::remove_file(home.path().join("keys").join("two")).unwrap();
  let changed = server.ok("providers/reload", json!({}));
  assert!(notices(&changed).contains("goes on"), "{changed}");
  server.turn(json!({"text": "fourth"}));
  assert_eq!(last(&log).auth, "Bearer sk-two-new");
  let refused =
    server.call("provider/set", json!({"provider": "two"}), &mut Vec::new());
  assert!(refused["error"]["message"].is_string(), "{refused}");
  // Back to `one`, which has its default model.
  let changed = server.ok("provider/set", json!({"provider": "one"}));
  assert_eq!(changed["model"], "m1", "{changed}");
  server.turn(json!({"text": "fifth"}));
  let back = last(&log);
  assert_eq!(back.path, "/one/v1/chat/completions");
  assert_eq!(back.auth, "Bearer sk-one");
  let said = texts(&back.body);
  assert!(said.iter().any(|t| t == "hello"), "{said:?}");
  assert!(said.iter().any(|t| t == "answer 4"), "{said:?}");
}

#[test]
fn a_provider_out_of_the_sandboxs_reach_is_switched_to_by_a_restart() {
  let (home, project) = world();
  let (base, _log) = gateway();
  let (far, far_log) = gateway();
  write_config(
    home.path(),
    &config(
      &base,
      &format!(
        "\n[providers.far]\nurl = \"{far}/v1\"\nmodel = \"mf\"\nkey = \
         \"sk-far\"\n"
      ),
    ),
  );
  let (mut server, _) =
    Server::launch_args(home.path(), &project, &[], &[], json!({}));
  server.turn(json!({"text": "hello"}));
  let changed = server.ok("provider/set", json!({"provider": "far"}));
  common::fits("provider-changed.json", &changed);
  assert_eq!(changed["provider"], "far", "{changed}");
  assert_eq!(changed["model"], "mf");
  // Where Landlock restricts the network, it holds the engine to the
  // first provider's port.
  let restricted = chook_core::lockdown::network_support().is_none();
  assert_eq!(changed["restart"].is_string(), restricted, "{changed}");
  let mut server = match changed["restart"].as_str() {
    // Landlock holds the connections to the first provider's port: a
    // new engine goes on with the conversation.
    Some(restart) => {
      assert!(notices(&changed).contains("starts again"), "{changed}");
      drop(server);
      let (server, init) = Server::launch_args(
        home.path(),
        &project,
        &[],
        &[("CHOOK_RESTART", restart)],
        json!({}),
      );
      assert_eq!(init["status"]["provider"], "far", "{init}");
      assert_eq!(init["status"]["model"], "mf");
      server
    }
    // No network rules on this system: switched in place.
    None => server,
  };
  server.turn(json!({"text": "and now?"}));
  let seen = last(&far_log);
  assert_eq!(seen.path, "/v1/chat/completions");
  assert_eq!(seen.auth, "Bearer sk-far");
  let said = texts(&seen.body);
  assert!(said.iter().any(|t| t == "hello"), "{said:?}");
  assert_eq!(said.last().map(String::as_str), Some("and now?"));
}

#[test]
fn a_restart_for_a_folder_keeps_the_model_and_the_provider_switched_to() {
  let (home, project) = world();
  let (base, log) = gateway();
  let docs = home.path().join("docs");
  std::fs::create_dir_all(&docs).unwrap();
  store_key(home.path(), "two", "sk-two");
  write_config(
    home.path(),
    &config(
      &base,
      &format!("\n[providers.two]\nurl = \"{base}/two/v1\"\nmodel = \"m2\"\n"),
    ),
  );
  let (mut server, _) =
    Server::launch_args(home.path(), &project, &[], &[], json!({}));
  server.turn(json!({"text": "hello"}));
  server.ok("provider/set", json!({"provider": "two", "model": "mf"}));
  let added = server.ok(
    "folders/add",
    json!({"path": docs.to_string_lossy(), "read_only": true}),
  );
  let restart = added["restart"].as_str().expect("a restart").to_string();
  drop(server);
  let (mut server, init) = Server::launch_args(
    home.path(),
    &project,
    &[],
    &[("CHOOK_RESTART", &restart)],
    json!({}),
  );
  assert_eq!(init["status"]["provider"], "two", "{init}");
  assert_eq!(init["status"]["model"], "mf");
  server.turn(json!({"text": "again"}));
  let seen = last(&log);
  assert_eq!(seen.path, "/two/v1/chat/completions");
  assert_eq!(seen.body["model"], "mf");
}
