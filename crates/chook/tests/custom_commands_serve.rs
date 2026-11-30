//! Custom commands and skills (docs/custom-commands.md) through `chook
//! serve --stdio`: the user's, the project's and Claude Code's Markdown
//! files, which wins a name, `$ARGUMENTS` and `$1`, front matter that
//! limits the turn's tools and picks its model and effort, and skills the
//! model loads with `use_skill`. Results are checked against their JSON
//! Schemas.

mod common;

use std::path::Path;

use common::{
  Server, answered, fits, last_user, of, provider, text, tool_call, tool_names,
  tool_results,
};
use serde_json::{Value, json};

fn write(path: &Path, text: &str) {
  std::fs::create_dir_all(path.parent().unwrap()).unwrap();
  std::fs::write(path, text).unwrap();
}

/// A home with a project, the user's commands and the project's.
fn world(config: &str) -> (tempfile::TempDir, std::path::PathBuf) {
  let home = tempfile::tempdir().unwrap();
  let project = home.path().join("app");
  std::fs::create_dir_all(&project).unwrap();
  std::fs::write(home.path().join("config.toml"), config).unwrap();
  // The user's own (next to the config file).
  write(
    &home.path().join("commands/review.md"),
    "---\ndescription: Review with care\nargument-hint: FILE\n---\n\
     Review $1 and say what is wrong. Focus: $ARGUMENTS",
  );
  // The project's: loses `review` to the user's.
  write(
    &project.join(".chook/commands/review.md"),
    "the project's review",
  );
  write(
    &project.join(".chook/commands/audit.md"),
    "---\ndescription: Read-only audit\nallowed-tools: Read, Grep, \
     Bash(git status:*)\nmodel: m-small\neffort: low\n---\nAudit $ARGUMENTS",
  );
  // Claude Code's, in the project and in the user's home.
  write(
    &project.join(".claude/commands/frontend/component.md"),
    "Make a component called $1.",
  );
  write(
    &home.path().join(".claude/commands/mine.md"),
    "---\ndescription: from ~/.claude\n---\nmine",
  );
  write(
    &project.join(".chook/skills/release/SKILL.md"),
    "---\nname: release\ndescription: How this project cuts a release\n\
     ---\n1. Bump the version.\n2. Tag it.",
  );
  (home, project)
}

fn names(list: &Value) -> Vec<String> {
  list["commands"]
    .as_array()
    .unwrap()
    .iter()
    .map(|c| c["name"].as_str().unwrap().to_string())
    .collect()
}

#[test]
fn commands_come_from_the_user_the_project_and_claude_code() {
  let (home, project) = world("");
  let (url, seen) = provider(|_| text("ok"));
  let mut server = Server::start(home.path(), &project, &url, &[]);
  let list = server.ok("custom_commands/list", json!({}));
  fits("custom-command-list.json", &list);
  // ~/.claude/commands only when the user asks for it.
  assert_eq!(names(&list), vec!["audit", "frontend:component", "review"]);
  let review = &list["commands"][2];
  assert_eq!(review["origin"], "user");
  assert_eq!(review["description"], "Review with care");
  assert_eq!(review["argument_hint"], "FILE");
  assert!(
    list["problems"]
      .as_array()
      .unwrap()
      .iter()
      .any(|p| p.as_str().unwrap().contains("/review is taken")),
    "{list}"
  );
  assert_eq!(list["skills"][0]["name"], "release");
  // Expanded as it would be sent.
  let text = server.ok(
    "custom_commands/expand",
    json!({"name": "review", "arguments": "src/main.rs tests"}),
  );
  fits("custom-command-text.json", &text);
  assert_eq!(
    text["text"],
    "Review src/main.rs and say what is wrong. Focus: src/main.rs tests"
  );
  // Sent: the model gets the expanded text.
  let events = server.turn(json!({
    "text": "",
    "command": {"name": "frontend:component", "arguments": "Button"}
  }));
  let user = of(&events, "user_message");
  assert_eq!(user[0]["text"], "Make a component called Button.");
  let reqs = seen.lock().unwrap().clone();
  assert_eq!(
    last_user(reqs.last().unwrap()),
    "Make a component called Button."
  );
  // An unknown one fails at once.
  let reply = server.call(
    "turn/send",
    json!({"text": "", "command": {"name": "nope"}}),
    &mut Vec::new(),
  );
  assert!(
    reply["error"]["message"]
      .as_str()
      .unwrap()
      .contains("no custom command /nope"),
    "{reply}"
  );
  drop(server);
  // With `claude_user = true`, ~/.claude/commands counts too.
  std::fs::write(
    home.path().join("config.toml"),
    "[custom_commands]\nclaude_user = true\n",
  )
  .unwrap();
  let mut server = Server::start(home.path(), &project, &url, &[]);
  let list = server.ok("custom_commands/list", json!({}));
  assert!(names(&list).contains(&"mine".to_string()), "{list}");
  drop(server);
  // And `claude = false` leaves the projects' .claude alone.
  std::fs::write(
    home.path().join("config.toml"),
    "[custom_commands]\nclaude = false\n",
  )
  .unwrap();
  let mut server = Server::start(home.path(), &project, &url, &[]);
  let list = server.ok("custom_commands/list", json!({}));
  assert_eq!(names(&list), vec!["audit", "review"]);
}

#[test]
fn front_matter_limits_the_turn_and_picks_its_model() {
  let (home, project) = world("");
  std::fs::write(project.join("a.txt"), "hello").unwrap();
  let (url, seen) = provider(|req| {
    let done = tool_results(req).len();
    match done {
      0 if tool_names(req).contains(&"write_file".to_string()) => {
        text("unexpected: write_file offered")
      }
      0 => {
        tool_call("c1", "write_file", json!({"path": "b.txt", "content": "x"}))
      }
      1 => tool_call("c2", "run_command", json!({"command": "rm -rf a.txt"})),
      _ => text("audited"),
    }
  });
  let mut server =
    Server::start(home.path(), &project, &url, &["--mode", "yolo"]);
  let events = server.turn(json!({
    "text": "",
    "command": {"name": "audit", "arguments": "the parser"}
  }));
  let reqs = seen.lock().unwrap().clone();
  let first = &reqs[0];
  assert_eq!(last_user(first), "Audit the parser");
  assert_eq!(first["model"], "m-small");
  let offered = tool_names(first);
  assert!(offered.contains(&"read_file".to_string()), "{offered:?}");
  assert!(offered.contains(&"run_command".to_string()), "{offered:?}");
  for missing in ["write_file", "edit_file", "spawn_agent"] {
    assert!(!offered.contains(&missing.to_string()), "{offered:?}");
  }
  // Calls outside the list are refused, even in yolo mode.
  assert!(!project.join("b.txt").exists());
  assert!(project.join("a.txt").exists());
  let results = tool_results(reqs.last().unwrap()).join("\n");
  assert!(
    results.contains("limits this turn to Read, Grep, Bash(git status:*)"),
    "{results}"
  );
  assert!(
    of(&events, "notice")
      .iter()
      .any(|n| n["text"].as_str().unwrap().contains("model m-small")),
    "{events:#?}"
  );
  // The next turn is back to the session's model and tools.
  server.turn(json!({"text": "thanks"}));
  let reqs = seen.lock().unwrap().clone();
  let last = reqs.last().unwrap();
  assert_eq!(last["model"], "m");
  assert!(tool_names(last).contains(&"write_file".to_string()));
}

#[test]
fn the_model_loads_a_skill_when_it_needs_it() {
  let (home, project) = world("");
  let (url, seen) = provider(|req| {
    if answered(req) {
      return text("released");
    }
    tool_call("c1", "use_skill", json!({"name": "release"}))
  });
  let mut server = Server::start(home.path(), &project, &url, &[]);
  server.turn(json!({"text": "cut a release"}));
  let reqs = seen.lock().unwrap().clone();
  let first = &reqs[0];
  let system = common::content_text(&first["messages"][0]);
  assert!(
    system.contains("- release: How this project cuts a release"),
    "{system}"
  );
  let use_skill = first["tools"]
    .as_array()
    .unwrap()
    .iter()
    .find(|t| t["function"]["name"] == "use_skill")
    .expect("use_skill offered");
  assert_eq!(
    use_skill["function"]["parameters"]["properties"]["name"]["enum"],
    json!(["release"])
  );
  let result = tool_results(reqs.last().unwrap()).join("\n");
  assert!(result.contains("1. Bump the version."), "{result}");
}
