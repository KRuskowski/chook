//! The model's task list: `update_tasks` replaces the session's list of
//! steps (open, in progress, done, blocked), which the terminal shows
//! above the input box and the desktop app on a card. The list belongs
//! to the conversation: it is saved with it, comes back on resume, and a
//! compaction keeps it in the summary (see [`crate::store::Compaction`]).
//!
//! The engine runs the tool itself, since the list lives in the
//! conversation it owns; [`run`] checks and tidies what the model sent.

use chook_protocol::{TaskItem, TaskState};
use serde_json::{Value, json};

use crate::context::tools::Done;

pub const UPDATE: &str = "update_tasks";

/// Most tasks in a list: a plan, not a backlog.
pub const MAX_TASKS: usize = 20;
/// Most characters of a title; longer ones are cut.
pub const MAX_TITLE: usize = 80;
/// Most characters of a note; longer ones are cut.
pub const MAX_NOTE: usize = 160;
/// Most characters of an id.
const MAX_ID: usize = 24;

pub fn is_tool(name: &str) -> bool {
  name == UPDATE
}

/// The tool's definition.
pub fn definition() -> Value {
  let states: Vec<&str> = TaskState::ALL.iter().map(|s| s.name()).collect();
  json!({
    "type": "function",
    "function": {
      "name": UPDATE,
      "description": format!(
        "Replace your task list for this conversation, which the user \
         sees while you work. Use it for work of three or more distinct \
         steps: call it before the first step with the plan, then again \
         whenever a step starts or is done. Send the whole list every \
         time (at most {MAX_TASKS} short steps, in order); an empty list \
         removes it. Keep exactly one task in_progress at a time, and \
         mark a task done as soon as it is."
      ),
      "parameters": {
        "type": "object",
        "properties": {
          "tasks": {
            "type": "array",
            "items": {
              "type": "object",
              "properties": {
                "id": {
                  "type": "string",
                  "description": "Keep it when a task changes (default: \
                    its position)."
                },
                "title": {
                  "type": "string",
                  "description": format!(
                    "The step in a few words (at most {MAX_TITLE} \
                     characters)."
                  )
                },
                "state": {"type": "string", "enum": states},
                "helper": {
                  "type": "string",
                  "description": "The short name of the helper agent \
                    working on it, if one is."
                },
                "note": {
                  "type": "string",
                  "description": "Optional: why it is blocked, what came \
                    of it."
                }
              },
              "required": ["title", "state"]
            }
          }
        },
        "required": ["tasks"]
      }
    }
  })
}

/// What the system prompt says about the list. `orchestrating`: helpers
/// may work on tasks at the same time.
pub fn prompt(orchestrating: bool) -> String {
  let mut text = String::from(
    " Plan and track your work with update_tasks: as soon as a request \
     takes three or more distinct steps (fixing several things, a change \
     with its tests, running checks), call update_tasks before anything \
     else, with a short plan (steps of a few words each); then call it \
     again whenever a step starts or is done, with exactly one task \
     in_progress, and when the plan changes. Every call replaces the whole \
     list. Do not make a list for a question or a change of one or two \
     simple steps.",
  );
  if orchestrating {
    text.push_str(
      " Give a task the helper working on it (`helper`: its short name); \
       tasks of different helpers may be in progress at the same time, \
       besides the one you do yourself.",
    );
  }
  text
}

/// Cuts `text` to `max` characters, with `…` when it was longer.
fn cut(text: &str, max: usize) -> (String, bool) {
  let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
  match text.char_indices().nth(max) {
    Some(_) => {
      let keep = text.char_indices().nth(max - 1).map_or(0, |(i, _)| i);
      let mut short = text[..keep].trim_end().to_string();
      short.push('…');
      (short, true)
    }
    None => (text, false),
  }
}

fn state_of(v: &Value) -> Option<TaskState> {
  let s = v
    .as_str()?
    .trim()
    .to_ascii_lowercase()
    .replace(['-', ' '], "_");
  match s.as_str() {
    "open" | "todo" | "pending" => Some(TaskState::Open),
    "in_progress" | "active" | "doing" => Some(TaskState::InProgress),
    "done" | "completed" | "complete" => Some(TaskState::Done),
    "blocked" => Some(TaskState::Blocked),
    _ => None,
  }
}

/// A short name as the helpers use them: lower-case letters, digits and
/// dashes, starting with a letter.
fn helper_of(v: &Value) -> Result<Option<String>, String> {
  let Some(s) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
    return Ok(None);
  };
  crate::workspace::validate_short_name(s)
    .map_err(|e| format!("helper `{}`: {e:#}", cut(s, 32).0))?;
  Ok(Some(s.to_string()))
}

/// Checks and tidies the list the model sent: the list, and what to tell
/// it (cut titles, more than one task of its own in progress), or why
/// the list was refused.
pub fn parse(
  arguments: &str,
  previous: &[TaskItem],
) -> Result<(Vec<TaskItem>, Vec<String>), String> {
  let args: Value = serde_json::from_str(arguments)
    .map_err(|_| "the arguments are not a JSON object".to_string())?;
  let list = match &args["tasks"] {
    Value::Array(list) => list,
    Value::Null => return Err("give `tasks`, a list".into()),
    _ => return Err("`tasks` must be a list".into()),
  };
  if list.len() > MAX_TASKS {
    return Err(format!(
      "{} tasks is too many: at most {MAX_TASKS}; join small steps",
      list.len()
    ));
  }
  let mut tasks: Vec<TaskItem> = Vec::with_capacity(list.len());
  let mut notes = Vec::new();
  let mut cut_titles = 0;
  for (i, t) in list.iter().enumerate() {
    let n = i + 1;
    let title = t["title"].as_str().map(str::trim).unwrap_or("");
    if title.is_empty() {
      return Err(format!("task {n} has no title"));
    }
    let (title, was_cut) = cut(title, MAX_TITLE);
    cut_titles += usize::from(was_cut);
    let state = state_of(&t["state"]).ok_or_else(|| {
      let names: Vec<&str> = TaskState::ALL.iter().map(|s| s.name()).collect();
      format!("task {n}: `state` must be one of {}", names.join(", "))
    })?;
    let helper =
      helper_of(&t["helper"]).map_err(|e| format!("task {n}: {e}"))?;
    let note = t["note"]
      .as_str()
      .map(str::trim)
      .filter(|s| !s.is_empty())
      .map(|s| cut(s, MAX_NOTE).0);
    let id = match &t["id"] {
      Value::String(s) if !s.trim().is_empty() => cut(s.trim(), MAX_ID).0,
      Value::Number(x) => x.to_string(),
      // The id it had, when a task of that title was there before.
      _ => previous
        .iter()
        .find(|p| p.title == title)
        .map(|p| p.id.clone())
        .unwrap_or_else(|| n.to_string()),
    };
    tasks.push(TaskItem {
      id,
      title,
      state,
      helper,
      note,
    });
  }
  // Ids must tell the tasks apart; doubles get their position.
  for i in 0..tasks.len() {
    if tasks[..i].iter().any(|t| t.id == tasks[i].id) {
      let mut n = i + 1;
      while tasks.iter().any(|t| t.id == n.to_string()) {
        n += 1;
      }
      tasks[i].id = n.to_string();
    }
  }
  if cut_titles > 0 {
    notes.push(format!(
      "{cut_titles} title{} cut to {MAX_TITLE} characters",
      if cut_titles == 1 { " was" } else { "s were" }
    ));
  }
  let own = tasks
    .iter()
    .filter(|t| t.state == TaskState::InProgress && t.helper.is_none())
    .count();
  if own > 1 {
    notes.push(format!(
      "{own} tasks of your own are in_progress; keep exactly one"
    ));
  }
  Ok((tasks, notes))
}

/// `2/5 done`.
pub fn progress(tasks: &[TaskItem]) -> String {
  let done = tasks.iter().filter(|t| t.state == TaskState::Done).count();
  format!("{done}/{} done", tasks.len())
}

/// The task worked on now: the first one in progress of the model's own,
/// else the first in progress.
pub fn current(tasks: &[TaskItem]) -> Option<&TaskItem> {
  let active = |t: &&TaskItem| t.state == TaskState::InProgress;
  tasks
    .iter()
    .filter(active)
    .find(|t| t.helper.is_none())
    .or_else(|| tasks.iter().find(active))
}

/// Whether every task is done.
pub fn all_done(tasks: &[TaskItem]) -> bool {
  !tasks.is_empty() && tasks.iter().all(|t| t.state == TaskState::Done)
}

/// The tool line's detail: `2/5 done · now: write the tests`.
pub fn summary(tasks: &[TaskItem]) -> String {
  if tasks.is_empty() {
    return "list cleared".into();
  }
  let mut out = progress(tasks);
  if let Some(t) = current(tasks) {
    out.push_str(&format!(" · now: {}", t.title));
  }
  out
}

/// The list as text for the model: one line per task, `[x] 2. Write the
/// tests (helper tests) — note`.
pub fn render(tasks: &[TaskItem]) -> String {
  tasks
    .iter()
    .map(|t| {
      let mark = match t.state {
        TaskState::Open => "[ ]",
        TaskState::InProgress => "[>]",
        TaskState::Done => "[x]",
        TaskState::Blocked => "[!]",
      };
      let mut line = format!("{mark} {}. {}", t.id, t.title);
      if let Some(h) = &t.helper {
        line.push_str(&format!(" (helper {h})"));
      }
      if let Some(n) = &t.note {
        line.push_str(&format!(" — {n}"));
      }
      line
    })
    .collect::<Vec<_>>()
    .join("\n")
}

/// Runs `update_tasks` on `tasks`: replaces them when the list is fine.
pub fn run(arguments: &str, tasks: &mut Vec<TaskItem>) -> Done {
  let title = "update tasks".to_string();
  match parse(arguments, tasks) {
    Err(e) => Done {
      title,
      detail: e.clone(),
      result: format!("Error: {e}. The task list is unchanged."),
      failed: true,
    },
    Ok((new, notes)) => {
      *tasks = new;
      let mut result = if tasks.is_empty() {
        "Task list cleared.".to_string()
      } else {
        format!("Task list saved ({}).", progress(tasks))
      };
      for n in &notes {
        result.push_str(&format!(" Note: {n}."));
      }
      Done {
        title,
        detail: summary(tasks),
        result,
        failed: false,
      }
    }
  }
}

/// The list the last successful `update_tasks` of `messages` left
/// (after a retry took answers back); `None` when no call is left.
pub fn replay(messages: &[crate::store::Entry]) -> Option<Vec<TaskItem>> {
  let mut tasks: Option<Vec<TaskItem>> = None;
  for e in messages {
    for c in e.tool_calls.iter().flatten() {
      if !is_tool(&c.name) {
        continue;
      }
      let ok = messages.iter().any(|r| {
        r.tool_call_id.as_deref() == Some(c.id.as_str()) && !r.is_error
      });
      if !ok {
        continue;
      }
      let before = tasks.clone().unwrap_or_default();
      if let Ok((list, _)) = parse(&c.arguments, &before) {
        tasks = Some(list);
      }
    }
  }
  tasks
}

#[cfg(test)]
mod tests {
  use super::*;

  fn item(id: &str, title: &str, state: TaskState) -> TaskItem {
    TaskItem {
      id: id.into(),
      title: title.into(),
      state,
      helper: None,
      note: None,
    }
  }

  #[test]
  fn a_list_replaces_the_one_before() {
    let mut tasks = vec![item("1", "old", TaskState::Open)];
    let done = run(
      r#"{"tasks": [
        {"title": "Read the parser", "state": "done"},
        {"title": "Fix the off-by-one", "state": "in_progress"},
        {"title": "Run the tests", "state": "open", "note": "cargo test"}
      ]}"#,
      &mut tasks,
    );
    assert!(!done.failed, "{}", done.result);
    assert_eq!(done.result, "Task list saved (1/3 done).");
    assert_eq!(done.detail, "1/3 done · now: Fix the off-by-one");
    let ids: Vec<&str> = tasks.iter().map(|t| t.id.as_str()).collect();
    assert_eq!(ids, ["1", "2", "3"]);
    assert_eq!(tasks[2].note.as_deref(), Some("cargo test"));
    // An empty list clears it.
    let done = run(r#"{"tasks": []}"#, &mut tasks);
    assert!(tasks.is_empty() && !done.failed);
    assert_eq!(done.detail, "list cleared");
  }

  #[test]
  fn ids_stay_with_their_task() {
    let mut tasks = Vec::new();
    run(
      r#"{"tasks": [{"id": "a", "title": "One", "state": "open"},
                    {"title": "Two", "state": "open"}]}"#,
      &mut tasks,
    );
    assert_eq!(tasks[1].id, "2");
    // A step put in front: the others keep their ids by title.
    run(
      r#"{"tasks": [{"title": "Zero", "state": "done"},
                    {"title": "One", "state": "in_progress"},
                    {"title": "Two", "state": "open"},
                    {"id": 7, "title": "Three", "state": "open"},
                    {"id": "7", "title": "Four", "state": "open"}]}"#,
      &mut tasks,
    );
    let ids: Vec<&str> = tasks.iter().map(|t| t.id.as_str()).collect();
    // "Four" doubled "7" and got its position.
    assert_eq!(ids, ["1", "a", "2", "7", "5"]);
  }

  #[test]
  fn bad_lists_are_refused_and_the_old_one_stays() {
    let mut tasks = vec![item("1", "keep me", TaskState::InProgress)];
    let too_many: Vec<Value> = (0..=MAX_TASKS)
      .map(|i| json!({"title": format!("step {i}"), "state": "open"}))
      .collect();
    for (args, why) in [
      ("not json".to_string(), "not a JSON object"),
      (r#"{"todo": []}"#.into(), "give `tasks`"),
      (
        r#"{"tasks": [{"state": "open"}]}"#.into(),
        "task 1 has no title",
      ),
      (
        r#"{"tasks": [{"title": "x", "state": "maybe"}]}"#.into(),
        "must be one of open, in_progress, done, blocked",
      ),
      (
        r#"{"tasks": [{"title": "x", "state": "open", "helper": "No Way"}]}"#
          .into(),
        "task 1: helper `No Way`",
      ),
      (json!({"tasks": too_many}).to_string(), "at most 20"),
    ] {
      let done = run(&args, &mut tasks);
      assert!(done.failed, "{args}");
      assert!(done.result.contains(why), "{args}: {}", done.result);
      assert!(done.result.ends_with("The task list is unchanged."));
      assert_eq!(tasks, [item("1", "keep me", TaskState::InProgress)]);
    }
  }

  #[test]
  fn long_titles_are_cut_and_two_own_tasks_in_progress_are_named() {
    let long = "word ".repeat(40);
    let mut tasks = Vec::new();
    let args = json!({"tasks": [
      {"title": long, "state": "in_progress"},
      {"title": "b", "state": "in-progress"},
      {"title": "c", "state": "in_progress", "helper": "tests"},
    ]});
    let done = run(&args.to_string(), &mut tasks);
    assert!(!done.failed);
    assert!(tasks[0].title.chars().count() <= MAX_TITLE);
    assert!(tasks[0].title.ends_with('…'));
    assert_eq!(tasks[1].state, TaskState::InProgress);
    assert_eq!(tasks[2].helper.as_deref(), Some("tests"));
    assert!(done.result.contains("1 title was cut"), "{}", done.result);
    // The helper's task does not count as the model's own.
    assert!(
      done.result.contains("2 tasks of your own are in_progress"),
      "{}",
      done.result
    );
  }

  #[test]
  fn helpers_can_work_on_tasks_beside_the_model() {
    let mut tasks = Vec::new();
    run(
      r#"{"tasks": [
        {"title": "Plan", "state": "done"},
        {"title": "Tests", "state": "in_progress", "helper": "tests"},
        {"title": "Docs", "state": "in_progress", "helper": "docs"},
        {"title": "Review", "state": "in_progress"}
      ]}"#,
      &mut tasks,
    );
    // The model's own task is the current one, not the helpers'.
    assert_eq!(current(&tasks).unwrap().title, "Review");
    assert_eq!(
      render(&tasks),
      "[x] 1. Plan\n[>] 2. Tests (helper tests)\n[>] 3. Docs (helper \
       docs)\n[>] 4. Review"
    );
  }

  #[test]
  fn a_retry_finds_the_list_the_calls_left_behind() {
    use crate::client::ToolCall;
    use crate::store::Entry;
    let call = |id: &str, args: &str| ToolCall {
      id: id.into(),
      name: UPDATE.into(),
      arguments: args.into(),
    };
    let mut messages = vec![
      Entry::user("plan it"),
      Entry::tool_calls(
        "",
        "m",
        vec![call(
          "a",
          r#"{"tasks": [{"title": "One", "state": "open"}]}"#,
        )],
      ),
      Entry::tool_result("a", "Task list saved (0/1 done)."),
      // A refused list does not count.
      Entry::tool_calls("", "m", vec![call("b", r#"{"tasks": 3}"#)]),
      Entry::tool_result("b", "Error: ...").failed(true),
    ];
    let list = replay(&messages).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].title, "One");
    messages.truncate(1);
    assert_eq!(replay(&messages), None);
  }

  #[test]
  fn the_prompt_asks_for_a_plan_and_one_task_at_a_time() {
    let text = prompt(false);
    for part in [
      "three or more distinct steps",
      "call update_tasks before anything else, with a short plan",
      "with exactly one task in_progress",
      "whenever a step starts or is done",
      "Do not make a list for a question or a change of one or two simple \
       steps",
    ] {
      assert!(text.contains(part), "{part}: {text}");
    }
    assert!(!text.contains("helper"), "{text}");
    assert!(prompt(true).contains("(`helper`: its short name)"));
  }
}
