//! chook for scripts (docs/scripting.md): `--output json` prints one
//! result, `--output stream-json` one event per line and the result last,
//! each checked against its JSON Schema in docs/protocol/; `--input
//! stream-json` takes several messages; the exit codes; approvals that
//! nobody can give fail closed; `--max-turns` and `--max-cost`.

mod common;

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use common::{answered, fits, last_user, of, provider, text, tool_call};
use serde_json::{Value, json};

struct Out {
  code: i32,
  stdout: String,
  stderr: String,
}

/// Runs `chook ARGS` in `project` against the provider at `url`.
fn chook(
  home: &Path,
  project: &Path,
  url: &str,
  args: &[&str],
  stdin: Option<&str>,
) -> Out {
  let mut cmd = Command::new(env!("CARGO_BIN_EXE_chook"));
  cmd
    .args(["--url", url, "-m", "m"])
    .args(args)
    .env_clear()
    .env("CHOOK_NO_MODEL_DOWNLOAD", "1")
    .env("CHOOK_LAUNCHER", "never")
    .env("HOME", home)
    .env("USERPROFILE", home)
    .env("APPDATA", home.join("appdata"))
    .env("XDG_CONFIG_HOME", home.join("xdg-config"))
    .env("XDG_DATA_HOME", home.join("xdg-data"))
    .env("CHOOK_DATA_DIR", home.join("data"))
    .env("CHOOK_CONFIG", home.join("config.toml"))
    .env("CHOOK_API_KEY", "sk-test")
    .current_dir(project)
    .stdin(if stdin.is_some() {
      Stdio::piped()
    } else {
      Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
  for var in ["PATH", "SYSTEMROOT", "WINDIR", "TEMP", "TMP"] {
    if let Some(v) = std::env::var_os(var) {
      cmd.env(var, v);
    }
  }
  let mut child = cmd.spawn().unwrap();
  if let Some(input) = stdin {
    let mut w = child.stdin.take().unwrap();
    w.write_all(input.as_bytes()).unwrap();
  }
  let out = child.wait_with_output().unwrap();
  Out {
    code: out.status.code().unwrap_or(-1),
    stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
    stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
  }
}

fn world(config: &str) -> (tempfile::TempDir, std::path::PathBuf) {
  let home = tempfile::tempdir().unwrap();
  let project = home.path().join("app");
  std::fs::create_dir_all(&project).unwrap();
  std::fs::write(home.path().join("config.toml"), config).unwrap();
  (home, project)
}

/// The one result of `--output json`, checked.
fn result(out: &Out) -> Value {
  let lines: Vec<&str> = out.stdout.lines().collect();
  assert_eq!(
    lines.len(),
    1,
    "stdout: {}\nstderr: {}",
    out.stdout,
    out.stderr
  );
  let v: Value = serde_json::from_str(lines[0]).unwrap();
  fits("run-result.json", &v);
  assert_eq!(v["exit_code"], out.code, "{v}");
  v
}

/// The lines of `--output stream-json`: events, then the result.
fn stream(out: &Out) -> (Vec<Value>, Value) {
  let mut lines: Vec<Value> = out
    .stdout
    .lines()
    .map(|l| {
      serde_json::from_str(l).unwrap_or_else(|e| panic!("not JSON: {l}: {e}"))
    })
    .collect();
  let last = lines.pop().expect("a result line");
  fits("run-result.json", &last);
  assert_eq!(last["type"], "result");
  for e in &lines {
    fits("event.json", e);
  }
  (lines, last)
}

/// Reads a file, then answers.
fn reads(req: &Value) -> Vec<Value> {
  if answered(req) {
    return text("It says hello.");
  }
  tool_call("c1", "read_file", json!({"path": "a.txt"}))
}

#[test]
fn json_output_is_one_result_with_the_answer_and_the_calls() {
  let (home, project) = world("");
  std::fs::write(project.join("a.txt"), "hello\n").unwrap();
  let (url, _seen) = provider(reads);
  let out = chook(
    home.path(),
    &project,
    &url,
    &["--output", "json", "what is in a.txt?"],
    None,
  );
  assert_eq!(out.code, 0, "{}", out.stderr);
  let r = result(&out);
  assert_eq!(r["outcome"], "answer");
  assert_eq!(r["answer"], "It says hello.");
  assert_eq!(r["turns"], 1);
  assert_eq!(r["requests"], 2);
  assert_eq!(r["model"], "m");
  assert_eq!(r["usage"]["prompt_tokens"], 6);
  assert_eq!(r["usage"]["completion_tokens"], 8);
  assert_eq!(r["tool_calls"][0]["tool"], "read_file");
  assert_eq!(r["tool_calls"][0]["outcome"], "done");
  assert_eq!(r["tool_calls"][0]["detail"], "1 line");
  // The conversation was saved and can be continued.
  let id = r["session_id"].as_str().expect("a session id").to_string();
  let again = chook(
    home.path(),
    &project,
    &url,
    &["--output", "json", "--resume", &id, "and now?"],
    None,
  );
  assert_eq!(result(&again)["session_id"], id.as_str());
}

#[test]
fn stream_json_prints_protocol_events_and_takes_messages_on_stdin() {
  let (home, project) = world("");
  let (url, seen) = provider(|req| {
    let n = req["messages"]
      .as_array()
      .unwrap()
      .iter()
      .filter(|m| m["role"] == "user")
      .count();
    text(&format!("answer {n}"))
  });
  let input = "{\"text\": \"first\"}\n\n{\"text\": \"second\"}\n";
  let out = chook(
    home.path(),
    &project,
    &url,
    &["--output", "stream-json", "--input", "stream-json"],
    Some(input),
  );
  assert_eq!(out.code, 0, "{}", out.stderr);
  let (events, r) = stream(&out);
  let kinds: Vec<&str> =
    events.iter().map(|e| e["type"].as_str().unwrap()).collect();
  assert_eq!(kinds[0], "session_started", "{kinds:?}");
  assert_eq!(kinds.iter().filter(|k| **k == "turn_finished").count(), 2);
  let users: Vec<&Value> = events
    .iter()
    .filter(|e| e["type"] == "user_message")
    .collect();
  assert_eq!(users[0]["text"], "first");
  assert_eq!(users[1]["text"], "second");
  assert_eq!(r["turns"], 2);
  assert_eq!(r["answer"], "answer 2");
  assert_eq!(seen.lock().unwrap().len(), 2);
  // A bad line ends the run with an error.
  let out = chook(
    home.path(),
    &project,
    &url,
    &["--output", "json", "--input", "stream-json"],
    Some("{\"text\": \"ok\"}\nnot json\n{\"text\": \"never\"}\n"),
  );
  assert_eq!(out.code, 1);
  let r = result(&out);
  assert_eq!(r["outcome"], "error");
  assert!(
    r["error"].as_str().unwrap().contains("line 2 of stdin"),
    "{r}"
  );
  assert_eq!(r["turns"], 1);
}

#[test]
fn approvals_nobody_can_give_fail_closed_unless_allowed() {
  let (home, project) = world("");
  let writes = |req: &Value| {
    if answered(req) {
      return text("tried");
    }
    tool_call("c1", "write_file", json!({"path": "b.txt", "content": "b"}))
  };
  let (url, _seen) = provider(writes);
  let out = chook(
    home.path(),
    &project,
    &url,
    &["--output", "json", "--mode", "ask", "write b.txt"],
    None,
  );
  assert_eq!(out.code, 3, "{}", out.stderr);
  let r = result(&out);
  assert_eq!(r["outcome"], "refused");
  assert_eq!(r["refused"][0], "write_file b.txt");
  assert_eq!(r["tool_calls"][0]["outcome"], "skipped");
  assert!(!project.join("b.txt").exists());
  // --yes (or a rule) lets it through.
  let out = chook(
    home.path(),
    &project,
    &url,
    &["--output", "json", "--yes", "write b.txt"],
    None,
  );
  assert_eq!(out.code, 0, "{}", out.stderr);
  assert!(project.join("b.txt").exists());
  assert_eq!(result(&out)["refused"], json!([]));
}

#[test]
fn limits_stop_the_run_with_their_own_exit_code() {
  // Prices that make three prompt tokens cost three dollars.
  let (home, project) =
    world("[models.m]\nprice = { input = 1000000.0, output = 1000000.0 }\n");
  std::fs::write(project.join("a.txt"), "hello\n").unwrap();
  let (url, seen) =
    provider(|_| tool_call("c1", "read_file", json!({"path": "a.txt"})));
  let out = chook(
    home.path(),
    &project,
    &url,
    &["--output", "json", "--max-turns", "2", "loop"],
    None,
  );
  assert_eq!(out.code, 4, "{}", out.stderr);
  let r = result(&out);
  assert_eq!(r["outcome"], "max_turns");
  assert_eq!(r["requests"], 2);
  let before = seen.lock().unwrap().len();
  let out = chook(
    home.path(),
    &project,
    &url,
    &["--output", "json", "--max-cost", "1", "loop"],
    None,
  );
  assert_eq!(out.code, 4, "{}", out.stderr);
  let r = result(&out);
  assert_eq!(r["outcome"], "max_cost");
  assert_eq!(seen.lock().unwrap().len() - before, 1);
  assert!(r["cost"].as_f64().unwrap() >= 1.0, "{r}");
  // Without a price the limit cannot hold: chook does not start.
  let (home, project) = world("");
  let out = chook(
    home.path(),
    &project,
    &url,
    &["--output", "json", "--max-cost", "1", "loop"],
    None,
  );
  assert_eq!(out.code, 1);
  let r = result(&out);
  assert!(r["error"].as_str().unwrap().contains("price of m"), "{r}");
}

#[test]
fn limits_of_the_config_are_hard_in_scripts() {
  // The limit of rounds: no question, no summary, exit code 4.
  let (home, project) = world("[agent]\nmax_rounds = 2\n");
  for i in 0..4 {
    std::fs::write(project.join(format!("f{i}.txt")), "x\n").unwrap();
  }
  let (url, seen) = provider(|req| {
    let n = common::tool_results(req).len();
    tool_call(
      &format!("c{n}"),
      "read_file",
      json!({"path": format!("f{n}.txt")}),
    )
  });
  let out = chook(
    home.path(),
    &project,
    &url,
    &["--output", "json", "look around"],
    None,
  );
  assert_eq!(out.code, 4, "{}", out.stderr);
  let r = result(&out);
  assert_eq!(r["outcome"], "rounds");
  assert_eq!(r["requests"], 2);
  assert_eq!(seen.lock().unwrap().len(), 2);
  // The same call again and again: a nudge, then the end.
  let (home, project) = world("");
  std::fs::write(project.join("a.txt"), "hello\n").unwrap();
  let (url, seen) = provider(|req| {
    let n = common::tool_results(req).len();
    tool_call(&format!("c{n}"), "read_file", json!({"path": "a.txt"}))
  });
  let out = chook(
    home.path(),
    &project,
    &url,
    &["--output", "json", "look around"],
    None,
  );
  assert_eq!(out.code, 4, "{}", out.stderr);
  let r = result(&out);
  assert_eq!(r["outcome"], "loop");
  let seen = seen.lock().unwrap();
  assert_eq!(seen.len(), 4);
  let last = common::tool_results(&seen[3]);
  assert!(
    last[2].contains("You already made this exact call"),
    "{last:?}"
  );
}

#[test]
fn a_hook_that_refuses_the_question_and_a_custom_command() {
  // The hook runs in the commands' shell: cmd.exe on Windows.
  let run = if cfg!(windows) {
    "findstr /c:secret >nul && (echo no 1>&2 & exit 2) || exit /b 0"
  } else {
    "grep -q secret && { echo no >&2; exit 2; }; true"
  };
  let (home, project) = world(&format!(
    "[[hooks]]\nevent = \"UserPromptSubmit\"\nrun = '{run}'\n"
  ));
  std::fs::create_dir_all(project.join(".chook/commands")).unwrap();
  std::fs::write(project.join(".chook/commands/hi.md"), "Say hi to $1.")
    .unwrap();
  let (url, seen) = provider(|_| text("hi!"));
  let out = chook(
    home.path(),
    &project,
    &url,
    &["--output", "json", "tell me the secret"],
    None,
  );
  assert_eq!(out.code, 3, "{}", out.stderr);
  assert_eq!(result(&out)["outcome"], "refused");
  assert!(seen.lock().unwrap().is_empty());
  let out = chook(
    home.path(),
    &project,
    &url,
    &["--output", "stream-json", "/hi Ada"],
    None,
  );
  assert_eq!(out.code, 0, "{}", out.stderr);
  let (events, _) = stream(&out);
  let user = events.iter().find(|e| e["type"] == "user_message").unwrap();
  assert_eq!(user["text"], "Say hi to Ada.");
}

/// A question that states a preference gets chook's note to save it,
/// after the question, and the saved note shows as `remembered: …`; a
/// plain question gets no note, and neither does one without a memory.
#[test]
fn a_stated_preference_is_noted_and_the_saved_note_shown() {
  let (home, project) = world("");
  let (url, seen) = provider(|req| {
    if answered(req) {
      return text("Noted.");
    }
    if last_user(req).contains("[chook: memory]") {
      return tool_call(
        "c1",
        "remember",
        json!({
          "name": "prefers-short-answers",
          "description": "Prefers short answers",
          "body": "Keep answers brief.",
          "kind": "user",
          "region": "global"
        }),
      );
    }
    text("Hello.")
  });
  let out = chook(
    home.path(),
    &project,
    &url,
    &[
      "--output",
      "stream-json",
      "I prefer short answers from now on.",
    ],
    None,
  );
  assert_eq!(out.code, 0, "{}", out.stderr);
  let (events, r) = stream(&out);
  assert_eq!(r["answer"], "Noted.");
  let done = of(&events, "tool_finished");
  assert_eq!(done[0]["title"], "remembered: Prefers short answers");
  let question = last_user(&seen.lock().unwrap()[0]);
  assert!(
    question.starts_with("I prefer short answers from now on.\n\n"),
    "{question}"
  );
  assert!(question.contains("save it now with remember"), "{question}");
  // A plain question, and the same without a memory: no note.
  for args in [
    &["--output", "json", "what is in this folder?"][..],
    &["--output", "json", "--no-memory", "I prefer short answers."][..],
  ] {
    seen.lock().unwrap().clear();
    let out = chook(home.path(), &project, &url, args, None);
    assert_eq!(result(&out)["answer"], "Hello.", "{args:?}");
    let question = last_user(&seen.lock().unwrap()[0]);
    assert!(!question.contains("[chook:"), "{args:?}");
  }
}
