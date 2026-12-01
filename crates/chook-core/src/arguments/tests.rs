//! The repair of arguments against the real schemas of chook's tools, and
//! the errors for what is not repaired.

use serde_json::{Value, json};

use super::*;

/// Every tool a session with helpers and commands offers: name and
/// parameter schema.
fn all_tools() -> Vec<(String, Value)> {
  let mut defs: Vec<Value> =
    crate::tools::definitions(crate::sandbox::Access::ReadWrite)
      .as_array()
      .cloned()
      .unwrap_or_default();
  defs.push(crate::tasks::definition());
  defs.extend(crate::helpers::definitions(4, &[]));
  defs.extend(crate::run::definitions(&crate::run::RunSettings::default()));
  defs
    .iter()
    .map(|d| {
      let f = &d["function"];
      (
        f["name"].as_str().unwrap().to_string(),
        f["parameters"].clone(),
      )
    })
    .collect()
}

fn schema(name: &str) -> Value {
  all_tools()
    .into_iter()
    .find(|(n, _)| n == name)
    .unwrap_or_else(|| panic!("no tool {name}"))
    .1
}

/// The arguments repaired against `tool`'s schema, and the fixes.
fn repaired(tool: &str, args: Value) -> (Value, Vec<String>) {
  let mut args = args;
  let fixes = repair(&mut args, &schema(tool));
  (args, fixes)
}

fn tasks() -> Value {
  json!([
    {"title": "Add sub to src/main.cpp", "state": "done"},
    {"title": "Add a test for sub", "state": "in_progress"},
  ])
}

#[test]
fn update_tasks_list_sent_as_a_python_literal() {
  // Exactly what Llama 4 Maverick sent through an OpenAI-compatible
  // gateway.
  let text = "[{'title': 'Add sub to src/main.cpp', 'state': 'done'}, \
              {'title': 'Add a test for sub', 'state': 'in_progress'}]";
  let (args, fixes) = repaired("update_tasks", json!({"tasks": text}));
  assert_eq!(args, json!({"tasks": tasks()}));
  assert_eq!(fixes, vec!["`tasks`: text read as JSON".to_string()]);
}

#[test]
fn update_tasks_list_sent_as_json_text_and_in_a_code_fence() {
  let json_text = tasks().to_string();
  let (args, _) = repaired("update_tasks", json!({"tasks": json_text}));
  assert_eq!(args, json!({"tasks": tasks()}));
  let fenced = format!("```json\n{}\n```", tasks());
  let (args, fixes) = repaired("update_tasks", json!({"tasks": fenced}));
  assert_eq!(args, json!({"tasks": tasks()}));
  assert_eq!(fixes.len(), 1);
}

#[test]
fn update_tasks_single_object_becomes_a_list() {
  let one = json!({"title": "Build", "state": "open"});
  let (args, fixes) = repaired("update_tasks", json!({"tasks": one}));
  assert_eq!(args, json!({"tasks": [one]}));
  assert_eq!(fixes, vec!["`tasks`: made a list of one".to_string()]);
  // A single object as text, too.
  let (args, _) = repaired("update_tasks", json!({"tasks": one.to_string()}));
  assert_eq!(args, json!({"tasks": [one]}));
}

#[test]
fn whole_arguments_as_json_text() {
  let inner = json!({"tasks": tasks()});
  let (text, fixes) = repair_text(
    &serde_json::to_string(&inner.to_string()).unwrap(),
    &schema("update_tasks"),
  )
  .unwrap();
  assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), inner);
  assert_eq!(fixes, vec!["the arguments: text read as JSON".to_string()]);
}

#[test]
fn wrapped_arguments_are_taken_out() {
  for key in ["parameters", "arguments", "input"] {
    let (args, fixes) = repaired(
      "message_agent",
      json!({key: {"name": "docs", "text": "Also mention overflow."}}),
    );
    assert_eq!(
      args,
      json!({"name": "docs", "text": "Also mention overflow."})
    );
    assert_eq!(fixes, vec![format!("the arguments: taken out of `{key}`")]);
  }
  // Inside a wrapper as JSON text, and with stringified lists inside.
  let (args, _) = repaired(
    "update_tasks",
    json!({"parameters": json!({"tasks": tasks().to_string()}).to_string()}),
  );
  assert_eq!(args, json!({"tasks": tasks()}));
}

#[test]
fn a_wrapper_that_does_not_fit_stays() {
  // `text` is missing inside: not the arguments of message_agent.
  let given = json!({"parameters": {"name": "docs"}});
  let (args, fixes) = repaired("message_agent", given.clone());
  assert_eq!(args, given);
  assert!(fixes.is_empty());
  // A tool with a parameter of that name keeps it.
  let schema = json!({"type": "object",
    "properties": {"input": {"type": "object"}}, "required": ["input"]});
  let mut args = json!({"input": {"a": 1}});
  assert!(repair(&mut args, &schema).is_empty());
  assert_eq!(args, json!({"input": {"a": 1}}));
}

#[test]
fn booleans_and_numbers_in_quotes() {
  let (args, fixes) = repaired(
    "message_agent",
    json!({"name": "docs", "text": "hi", "escalate": "True"}),
  );
  assert_eq!(args["escalate"], json!(true));
  assert_eq!(
    fixes,
    vec!["`escalate`: text read as a boolean".to_string()]
  );
  let (args, _) = repaired(
    "run_command",
    json!({"command": "make", "timeout": "120", "background": "false"}),
  );
  assert_eq!(
    args,
    json!({"command": "make", "timeout": 120, "background": false})
  );
  let (args, _) = repaired("wait_agents", json!({"timeout_s": " 2.5 "}));
  assert_eq!(args, json!({"timeout_s": 2.5}));
  // A whole number written as a float, for an integer.
  let (args, _) =
    repaired("run_command", json!({"command": "x", "timeout": "30.0"}));
  assert_eq!(args["timeout"], json!(30));
}

#[test]
fn multi_edit_edits_as_text_and_inner_booleans() {
  let edits = r#"[{"old_text": "a", "new_text": "b", "replace_all": "true"}]"#;
  let (args, fixes) =
    repaired("multi_edit", json!({"path": "src/a.rs", "edits": edits}));
  assert_eq!(
    args,
    json!({"path": "src/a.rs",
      "edits": [{"old_text": "a", "new_text": "b", "replace_all": true}]})
  );
  assert_eq!(fixes.len(), 2, "{fixes:?}");
  assert_eq!(fixes[1], "`edits`[0].replace_all: text read as a boolean");
  // One edit as an object.
  let (args, _) = repaired(
    "multi_edit",
    json!({"path": "a", "edits": {"old_text": "a", "new_text": "b"}}),
  );
  assert_eq!(args["edits"], json!([{"old_text": "a", "new_text": "b"}]));
}

#[test]
fn spawn_agent_and_edit_file_strings_stay_strings() {
  // Text that looks like JSON is left alone where the schema wants text.
  for (tool, args) in [
    (
      "spawn_agent",
      json!({"task": "[1, 2]", "short_name": "true"}),
    ),
    (
      "edit_file",
      json!({"path": "a.json", "old_text": "{\"a\": 1}",
      "new_text": "{\"a\": 2}", "replace_all": false}),
    ),
    ("run_command", json!({"command": "echo 5"})),
  ] {
    let (after, fixes) = repaired(tool, args.clone());
    assert_eq!(after, args, "{tool}");
    assert!(fixes.is_empty(), "{tool}: {fixes:?}");
  }
}

#[test]
fn edit_file_replace_all_in_quotes() {
  let (args, _) = repaired(
    "edit_file",
    json!({"path": "a", "old_text": "x", "new_text": "y",
      "replace_all": "FALSE"}),
  );
  assert_eq!(args["replace_all"], json!(false));
}

#[test]
fn no_guessing_values_that_do_not_convert_stay() {
  for (tool, args) in [
    ("update_tasks", json!({"tasks": "first build, then test"})),
    ("update_tasks", json!({"tasks": "[{'title': 'unclosed'"})),
    (
      "message_agent",
      json!({"name": "d", "text": "t", "escalate": "yes"}),
    ),
    ("run_command", json!({"command": "x", "timeout": "ten"})),
    ("run_command", json!({"command": "x", "timeout": "1.5"})),
    // A list of strings never takes an object.
    ("wait_agents", json!({"names": {"name": "docs"}})),
  ] {
    let (after, fixes) = repaired(tool, args.clone());
    assert_eq!(after, args, "{tool}");
    assert!(fixes.is_empty(), "{tool}: {fixes:?}");
  }
}

#[test]
fn no_guessing_near_miss_names_are_refused_with_the_schema() {
  let tools = all_tools();
  // `message` for `text`: not renamed, refused with the parameters.
  let args = json!({"name": "docs", "message": "Also mention overflow."});
  let (after, fixes) = repaired("message_agent", args.clone());
  assert_eq!(after, args);
  assert!(fixes.is_empty());
  let e = refusal("message_agent", &after, &schema("message_agent"), &tools)
    .expect("refused");
  for part in [
    "unknown argument `message`",
    "`text` is missing",
    "`message_agent` takes: name (string, required), text (string, \
     required), escalate (boolean).",
    r#"Example: {"name":"<name>","text":"<text>"}"#,
  ] {
    assert!(e.contains(part), "{part} not in: {e}");
  }
}

#[test]
fn refusal_names_the_tool_the_arguments_fit() {
  // Llama 4 through a gateway: the task list's arguments under another
  // tool's name.
  let tools = all_tools();
  let args = json!({"tasks": tasks()});
  for tool in ["spawn_agent", "list_files"] {
    let e = refusal(tool, &args, &schema(tool), &tools).expect(tool);
    assert!(e.contains("unknown argument `tasks`"), "{e}");
    assert!(
      e.contains("These arguments are the ones `update_tasks` takes"),
      "{e}"
    );
  }
  // spawn_agent's arguments under message_agent's name.
  let args = json!({"name": "update-api-docs", "short_name": "docs",
    "task": "Document add."});
  let e =
    refusal("message_agent", &args, &schema("message_agent"), &tools).unwrap();
  assert!(e.contains("`text` is missing"), "{e}");
  assert!(e.contains("the ones `spawn_agent` takes"), "{e}");
  // Seen live: create_dir's arguments under wait_agents' name. They fit
  // several tools; all are named, none is picked.
  let args = json!({"path": "src"});
  let e =
    refusal("wait_agents", &args, &schema("wait_agents"), &tools).unwrap();
  assert!(
    e.contains(
      "These arguments fit `list_files`, `read_file`, `create_dir`, \
       `delete_file` instead"
    ),
    "{e}"
  );
}

#[test]
fn update_tasks_refusal_shows_the_fields_of_a_task() {
  let tools = all_tools();
  let args = json!({"tasks": "first build, then test"});
  let e =
    refusal("update_tasks", &args, &schema("update_tasks"), &tools).unwrap();
  for part in [
    "`tasks` must be list of objects",
    "tasks (list of objects, required, each with: title (string, \
     required), state (string, required, one of open, in_progress, done, \
     blocked), helper (string), id (string), note (string))",
    r#"Example: {"tasks":[{"state":"open","title":"<title>"}]}"#,
  ] {
    assert!(e.contains(part), "{part} not in: {e}");
  }
}

#[test]
fn refusal_lets_known_arguments_with_an_extra_one_pass() {
  let tools = all_tools();
  // As before: the tools ignore an argument they do not know.
  let args = json!({"path": "src", "explanation": "look around"});
  assert_eq!(
    refusal("list_files", &args, &schema("list_files"), &tools),
    None
  );
  assert_eq!(
    refusal(
      "cleanup_agents",
      &json!({}),
      &schema("cleanup_agents"),
      &tools
    ),
    None
  );
  assert_eq!(
    refusal(
      "cleanup_agents",
      &Value::Null,
      &schema("cleanup_agents"),
      &tools
    ),
    None
  );
  // The strict check (calls written as text) refuses it.
  let e = problem("list_files", &args, &schema("list_files"), &tools).unwrap();
  assert!(e.contains("unknown argument `explanation`"), "{e}");
}

#[test]
fn every_offered_tool_has_a_valid_example() {
  let tools = all_tools();
  for (name, schema) in &tools {
    let example = example(schema);
    assert_eq!(problem(name, &example, schema, &tools), None, "{name}");
    assert_eq!(refusal(name, &example, schema, &tools), None, "{name}");
  }
}

#[test]
fn valid_arguments_are_untouched() {
  for (tool, args) in [
    ("update_tasks", json!({"tasks": tasks()})),
    ("message_agent", json!({"name": "docs", "text": "hi"})),
    (
      "spawn_agent",
      json!({"task": "Document add.", "short_name": "docs"}),
    ),
    ("run_command", json!({"command": "make", "timeout": 60})),
    (
      "edit_file",
      json!({"path": "a", "old_text": "x", "new_text": "y"}),
    ),
  ] {
    let text = args.to_string();
    assert_eq!(repair_text(&text, &schema(tool)), None, "{tool}");
  }
  assert_eq!(repair_text("", &schema("cleanup_agents")), None);
  assert_eq!(repair_text("not json", &schema("update_tasks")), None);
}
