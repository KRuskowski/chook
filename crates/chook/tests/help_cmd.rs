//! `chook help` end to end: the commands like `/help`, and other words
//! looked up in the documentation packed into chook, offline (no
//! provider is configured here), with this computer's real paths.

use std::path::Path;
use std::process::{Command, Output};

fn chook(home: &Path, args: &[&str]) -> Output {
  Command::new(env!("CARGO_BIN_EXE_chook"))
    .args(args)
    .env_clear()
    .env("PATH", std::env::var_os("PATH").unwrap_or_default())
    .env("HOME", home)
    .env("USERPROFILE", home)
    .env("CHOOK_DATA_DIR", home.join("data"))
    .env("CHOOK_CONFIG", home.join("config.toml"))
    .env("CHOOK_NO_UPDATE_CHECK", "1")
    .env("NO_COLOR", "1")
    .output()
    .expect("run chook")
}

fn stdout(out: &Output) -> String {
  String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn help_with_a_question_shows_the_documentation_and_the_paths() {
  let home = tempfile::tempdir().unwrap();
  let home = chook_core::paths::canonical(home.path()).unwrap();
  let out = chook(&home, &["help", "where is the config file"]);
  assert!(out.status.success(), "{out:?}");
  let text = stdout(&out);
  assert!(text.contains("docs/providers.md#the-config-file"), "{text}");
  let sep = std::path::MAIN_SEPARATOR;
  assert!(
    text.contains(&format!("This computer: config file ~{sep}config.toml")),
    "{text}"
  );
  // Several words without quotes are one question too.
  let out = chook(
    &home,
    &["help", "add", "a", "folder", "to", "the", "project"],
  );
  assert!(
    stdout(&out).contains("docs/projects.md#folders-for-one-session"),
    "{}",
    stdout(&out)
  );
}

#[test]
fn help_names_commands_and_topics_as_in_the_chat() {
  let home = tempfile::tempdir().unwrap();
  let overview = stdout(&chook(home.path(), &["help"]));
  assert!(overview.contains("/help NAME"), "{overview}");
  let model = stdout(&chook(home.path(), &["help", "model"]));
  assert!(model.starts_with("/model [name] [effort]"), "{model}");
  let usage = stdout(&chook(home.path(), &["help", "--help"]));
  assert!(usage.contains("Usage: chook help"), "{usage}");
  let none = chook(home.path(), &["help", "xylophone zebra"]);
  assert!(!none.status.success());
  assert!(
    String::from_utf8_lossy(&none.stderr).contains("no command or topic"),
    "{none:?}"
  );
}
