//! A continued conversation shows what was said before, also without a
//! terminal: `chook -c` with its output in a pipe prints the recent part
//! of the conversation (the questions with `›`, the answers, the tool
//! calls as their lines), with a line about the earlier messages when
//! it is long; a short one comes whole, with the summary of where it
//! was compacted. The terminal's looks are in `tui_resume.rs`.

mod common;

use std::path::Path;
use std::process::{Command, Stdio};

use common::{long_conversation, provider, save_conversation, text};

/// `chook -c` in `home` against the provider at `url`, without a
/// terminal and with nothing to read: what it printed on stdout.
fn continue_plain(home: &Path, url: &str) -> String {
  let project = home.join("app");
  std::fs::create_dir_all(&project).unwrap();
  std::fs::write(home.join("config.toml"), "fun = false\n").unwrap();
  let mut cmd = Command::new(env!("CARGO_BIN_EXE_chook"));
  cmd
    .args(["--url", url, "-m", "m", "-c"])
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
    .current_dir(&project)
    .stdin(Stdio::null())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
  for var in ["PATH", "SYSTEMROOT", "WINDIR", "TEMP", "TMP"] {
    if let Some(v) = std::env::var_os(var) {
      cmd.env(var, v);
    }
  }
  let out = cmd.output().unwrap();
  let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
  assert!(
    out.status.success(),
    "stdout: {stdout}\nstderr: {}",
    String::from_utf8_lossy(&out.stderr)
  );
  stdout
}

#[test]
fn chook_c_without_a_terminal_prints_the_recent_history() {
  let home = tempfile::tempdir().unwrap();
  let conv = long_conversation("2026-12-01_15-43-40", 38, 22, 0, true);
  save_conversation(&home.path().join("data"), &conv);
  let (url, asked) = provider(|_| text("not asked"));
  let out = continue_plain(home.path(), &url);
  // The last question, the calls of its turn and its answer, in order.
  let question = out.find("› Question 37: what about part 37?");
  let call = out.rfind("✓ ran `cargo test -p part21`");
  let answer = out.find("Final answer of turn 37: part 37 is **done**.");
  assert!(
    question.is_some() && call.is_some() && answer.is_some(),
    "{out}"
  );
  assert!(question < call && call < answer, "{out}");
  assert!(out.contains("Looking at step 20 of turn 37."), "{out}");
  // The earlier messages are not printed, and a line says so.
  assert!(out.contains("earlier messages are not shown here"), "{out}");
  assert!(!out.contains("Question 0:"), "{out}");
  assert!(asked.lock().unwrap().is_empty(), "nothing was asked");
}

#[test]
fn a_short_conversation_comes_whole_with_its_summary() {
  let home = tempfile::tempdir().unwrap();
  let conv = long_conversation("2026-12-01_15-43-40", 3, 2, 0, true);
  save_conversation(&home.path().join("data"), &conv);
  let (url, _) = provider(|_| text("not asked"));
  let out = continue_plain(home.path(), &url);
  assert!(!out.contains("earlier messages"), "{out}");
  let first = out.find("› Question 0:").expect("the first question");
  let summary = out.find("The summary of turn 0.").expect("the summary");
  let divider = out.find("earlier part summarised").expect("the divider");
  let second = out.find("› Question 1:").expect("the second question");
  let line = out
    .find("compacted the conversation: 145k tokens → 41k tokens")
    .expect("the compaction's line");
  let third = out.find("› Question 2:").expect("the third question");
  assert!(first < divider && divider < summary && summary < second);
  assert!(second < line && line < third, "{out}");
}
