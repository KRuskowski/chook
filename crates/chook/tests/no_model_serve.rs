//! A provider without a default model (its section has no `model`, no
//! `-m`): `chook serve` starts all the same, against scripted gateways.
//!
//! - its list has an embedding model and a chat model: the session
//!   chooses the chat model, says so with how to keep it, and the first
//!   question goes out with it; `provider/set` to another provider
//!   without a model chooses the same way;
//! - its list cannot be read (nothing listens): `initialize` succeeds, a
//!   question is refused with what to do and comes back, and a model
//!   picked with `model/set` answers;
//! - its list takes 20 s (a gateway waking up): `initialize` answers at
//!   once with the list pending, `models_changed` brings it later, and
//!   the session then chooses its model and answers;
//! - a question on the command line (`chook "..."`) cannot ask anybody:
//!   it ends with an error that says how to give a model.
//!
//! 0.2.7 and earlier ended `chook serve` at once (`provider ... has no
//! default model; pass -m`), which the desktop app could not get past.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::Server;
use serde_json::{Value, json};

/// The models of each chat request a gateway got.
type Log = Arc<Mutex<Vec<String>>>;

/// A gateway on a port of its own: lists `models` (`GET .../models`)
/// and answers each chat request with `answer`.
fn gateway(models: &[&str]) -> (String, Log) {
  slow_gateway(models, Duration::ZERO)
}

/// [`gateway`] that takes `delay` to send its list, like a gateway that
/// was asleep (a cold start).
fn slow_gateway(models: &[&str], delay: Duration) -> (String, Log) {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let base = format!("http://{}", listener.local_addr().unwrap());
  let list: Vec<Value> = models.iter().map(|m| json!({"id": m})).collect();
  let list = json!({"object": "list", "data": list}).to_string();
  let log: Log = Arc::default();
  let seen = Arc::clone(&log);
  std::thread::spawn(move || {
    for mut stream in listener.incoming().flatten() {
      let seen = Arc::clone(&seen);
      let list = list.clone();
      std::thread::spawn(move || {
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut first = String::new();
        if reader.read_line(&mut first).is_err() {
          return;
        }
        let mut len = 0;
        loop {
          let mut h = String::new();
          if reader.read_line(&mut h).unwrap_or(0) == 0 {
            return;
          }
          let h = h.trim_end();
          if h.is_empty() {
            break;
          }
          if let Some((k, v)) = h.split_once(':')
            && k.eq_ignore_ascii_case("content-length")
          {
            len = v.trim().parse().unwrap_or(0);
          }
        }
        let mut body = vec![0; len];
        if reader.read_exact(&mut body).is_err() {
          return;
        }
        if first.starts_with("GET") {
          std::thread::sleep(delay);
          let _ = write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n{list}",
            list.len()
          );
          return;
        }
        let body: Value = serde_json::from_slice(&body).unwrap_or_default();
        let model = body["model"].as_str().unwrap_or("").to_string();
        seen.lock().unwrap().push(model);
        let _ = write!(
          stream,
          "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\n\
           Connection: close\r\n\r\n"
        );
        let chunk = json!({"choices": [{"index": 0,
                           "delta": {"content": "an answer"}}]});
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

/// An address where nothing listens.
fn nowhere() -> String {
  let listener = TcpListener::bind("127.0.0.1:0").unwrap();
  let base = format!("http://{}", listener.local_addr().unwrap());
  drop(listener);
  base
}

/// A throw-away home with a project folder.
fn world() -> (tempfile::TempDir, std::path::PathBuf) {
  let home = tempfile::tempdir().unwrap();
  let project = home.path().join("app");
  std::fs::create_dir_all(&project).unwrap();
  (home, project)
}

/// The config: provider `test` at `base` (the default) without a model,
/// and more sections.
fn write_config(home: &Path, base: &str, more: &str) {
  let text = format!(
    "default = \"test\"\n\n[providers.test]\nurl = \"{base}/v1\"\nkey = \
     \"sk-test\"\n{more}"
  );
  std::fs::write(home.join("config.toml"), text).unwrap();
}

fn notices(events: &[Value]) -> String {
  common::of(events, "notice")
    .iter()
    .map(|n| n["text"].as_str().unwrap_or("").to_string())
    .collect::<Vec<_>>()
    .join("\n")
}

fn finished(events: &[Value]) -> Value {
  common::of(events, "turn_finished")
    .last()
    .map(|e| (*e).clone())
    .expect("turn_finished")
}

#[test]
fn a_provider_without_a_model_starts_with_a_chat_model_of_its_list() {
  let (home, project) = world();
  let (base, log) = gateway(&["text-embedding-3-small", "chat-model"]);
  let more = format!("\n[providers.two]\nurl = \"{base}/v1\"\nkey = \"k\"\n");
  write_config(home.path(), &base, &more);
  let (mut server, init) =
    Server::launch_args(home.path(), &project, &[], &[], json!({}));
  assert_eq!(init["status"]["provider"], "test", "{init}");

  let events = server.turn(json!({"text": "hello"}));
  let end = finished(&events);
  assert!(end["error"].is_null(), "{end}");
  assert_eq!(end["model"], "chat-model", "{end}");
  assert_eq!(log.lock().unwrap().as_slice(), ["chat-model"]);
  let said = notices(&events);
  assert!(said.contains("chose chat-model"), "{said}");
  assert!(
    said.contains("chook config set providers.test.model chat-model"),
    "{said}"
  );
  let status = server.ok("status", json!({}));
  assert_eq!(status["model"], "chat-model", "{status}");

  // Another provider without a model: chosen from its list too.
  let changed = server.ok("provider/set", json!({"provider": "two"}));
  assert_eq!(changed["provider"], "two", "{changed}");
  assert_eq!(changed["model"], "chat-model", "{changed}");
  let text = changed["notices"].to_string();
  assert!(text.contains("chose chat-model"), "{text}");
  assert!(text.contains("providers.two.model"), "{text}");
}

#[test]
fn initialize_does_not_wait_for_a_slow_model_list() {
  let (home, project) = world();
  let (base, log) = slow_gateway(
    &["text-embedding-3-small", "chat-model"],
    Duration::from_secs(20),
  );
  write_config(home.path(), &base, "");
  let (mut server, init) =
    Server::launch_args(home.path(), &project, &[], &[], json!({}));
  // 0.2.8 waited up to 20 s here for the list.
  assert!(
    server.init_took < Duration::from_secs(1),
    "initialize took {:?}",
    server.init_took
  );
  assert_eq!(init["models_pending"], true, "{init}");
  assert_eq!(init["models"], json!([]), "{init}");
  assert!(init["models_error"].is_null(), "{init}");
  assert_eq!(init["status"]["model"], "", "{init}");
  common::fits("initialize-result.json", &init);

  let events = server.turn(json!({"text": "hello"}));
  let end = finished(&events);
  assert!(end["error"].is_null(), "{end}");
  assert_eq!(end["model"], "chat-model", "{end}");
  assert_eq!(log.lock().unwrap().as_slice(), ["chat-model"]);
  let listed = common::of(&events, "models_changed");
  assert_eq!(listed.len(), 1, "{events:?}");
  let models = listed[0]["models"].as_array().expect("models");
  let ids: Vec<&str> = models.iter().filter_map(|m| m["id"].as_str()).collect();
  assert_eq!(ids, ["chat-model", "text-embedding-3-small"]);
  let recommended: Vec<&str> = models
    .iter()
    .filter(|m| m["recommended"] == true)
    .filter_map(|m| m["id"].as_str())
    .collect();
  assert_eq!(recommended, ["chat-model"]);
  common::fits("event.json", listed[0]);
}

#[test]
fn a_provider_without_a_model_or_a_list_starts_and_refuses_a_question() {
  let (home, project) = world();
  write_config(home.path(), &nowhere(), "");
  let (mut server, init) =
    Server::launch_args(home.path(), &project, &[], &[], json!({}));
  assert_eq!(init["status"]["provider"], "test", "{init}");

  let events = server.turn(json!({"text": "hello"}));
  let said = notices(&events);
  assert!(said.contains("test has no default model"), "{said}");
  assert!(said.contains("could not be read"), "{said}");
  let end = finished(&events);
  assert_eq!(end["outcome"], "error", "{end}");
  assert_eq!(end["returned"], "hello", "{end}");
  let error = end["error"].as_str().unwrap_or("");
  assert!(error.starts_with("pick a model first"), "{error}");
  assert!(error.contains("model picker"), "{error}");
  assert!(
    error.contains("chook config set providers.test.model NAME"),
    "{error}"
  );
  let status = server.ok("status", json!({}));
  assert_eq!(status["model"], "", "{status}");

  // A model picked now is used, and the user hears how to keep it.
  let set = server.ok("model/set", json!({"model": "picked"}));
  let text = set["notices"].to_string();
  assert!(text.contains("now using picked"), "{text}");
  assert!(text.contains("providers.test.model picked"), "{text}");
  let status = server.ok("status", json!({}));
  assert_eq!(status["model"], "picked", "{status}");
}

#[test]
fn a_question_on_the_command_line_says_how_to_give_a_model() {
  let (home, project) = world();
  let (base, log) = gateway(&["chat-model"]);
  write_config(home.path(), &base, "");
  let mut cmd = Command::new(env!("CARGO_BIN_EXE_chook"));
  cmd
    .arg("what is 2+2?")
    .env_clear()
    .env("CHOOK_NO_MODEL_DOWNLOAD", "1")
    .current_dir(&project)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
  for var in ["PATH", "SYSTEMROOT", "WINDIR", "TEMP", "TMP"] {
    if let Some(v) = std::env::var_os(var) {
      cmd.env(var, v);
    }
  }
  let h = home.path();
  cmd
    .env("HOME", h)
    .env("USERPROFILE", h)
    .env("APPDATA", h.join("appdata"))
    .env("XDG_CONFIG_HOME", h.join("xdg-config"))
    .env("XDG_DATA_HOME", h.join("xdg-data"))
    .env("CHOOK_DATA_DIR", h.join("data"))
    .env("CHOOK_CONFIG", h.join("config.toml"));
  let out = cmd.output().expect("run chook");
  let err = String::from_utf8_lossy(&out.stderr);
  assert!(!out.status.success(), "{err}");
  assert!(
    err.contains("provider `test` has no default model"),
    "{err}"
  );
  assert!(err.contains("pass -m NAME"), "{err}");
  assert!(
    err.contains("chook config set providers.test.model NAME"),
    "{err}"
  );
  assert!(log.lock().unwrap().is_empty(), "nothing was asked");
}
