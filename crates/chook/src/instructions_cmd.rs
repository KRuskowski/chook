//! `/instructions`: the instruction files (`CHOOK.md`, and the files of
//! other AI tools such as `AGENTS.md`) that apply to the session, listed
//! with who they were written for; `/instructions global` or
//! `/instructions project` opens one in the user's editor (through the supervisor while the
//! sandbox lock is on, like Ctrl+G) and saves it through the engine,
//! which writes the user's own file through the supervisor too. A file
//! that is not there yet starts with a short commented example.
//!
//! The terminal parts (the editor, the prompts) are in `repl.rs`; what is
//! decided here is tested without a terminal.

use chook_core::instruction_files;
use chook_protocol::{
  InstructionAuthor, InstructionFileInfo, InstructionScope, InstructionTool,
  InstructionsList, InstructionsText,
};

/// The file id for an argument of `/instructions`: `global` (also `user`,
/// `everywhere`), `project` (the project's `CHOOK.md`), or an id from the
/// list (`src/CHOOK.md`, `.chook/instructions.md`).
pub fn file_id(arg: &str) -> String {
  match arg.trim() {
    "global" | "user" | "everywhere" => instruction_files::GLOBAL.into(),
    "project" => "CHOOK.md".into(),
    other => other.replace('\\', "/"),
  }
}

/// How a scope is named to the user.
pub fn scope_name(scope: InstructionScope) -> &'static str {
  match scope {
    InstructionScope::Global => "everywhere (you)",
    InstructionScope::Project => "this project",
    InstructionScope::Folder => "this folder",
  }
}

/// A size for people: `204 B`, `1.2 KiB`.
fn size(bytes: u64) -> String {
  if bytes < 1024 {
    format!("{bytes} B")
  } else {
    format!("{:.1} KiB", bytes as f64 / 1024.0)
  }
}

/// One line of the list: where it applies, the file, and its state.
pub fn row(f: &InstructionFileInfo) -> String {
  let mut state = Vec::new();
  if !f.exists {
    state.push("not there yet".to_string());
  } else {
    state.push(size(f.size));
    state.push(match (&f.not_loaded, f.loaded) {
      (_, true) => "in use".to_string(),
      (Some(why), false) => format!("not in use: {why}"),
      (None, false) => "not in use".to_string(),
    });
  }
  if f.tool != InstructionTool::Chook {
    state.push(format!("written for {}", f.tool.label()));
  }
  if f.author == InstructionAuthor::Repository {
    state.push("shared through the repository".into());
  }
  if let Some(why) = &f.not_editable {
    state.push(format!("cannot be edited here: {why}"));
  }
  let mark = if f.loaded { "●" } else { "○" };
  format!(
    "{mark} {:<17} {:<28} {}",
    scope_name(f.scope),
    f.path,
    state.join(" · ")
  )
}

/// The lines `/instructions` prints, then the hint below them.
pub fn list_lines(list: &InstructionsList) -> (Vec<String>, String) {
  let mut lines: Vec<String> = list.files.iter().map(row).collect();
  if let Some(why) = &list.off {
    lines.push(format!("instruction files are off in this session: {why}"));
  }
  let hint = "/instructions global or /instructions project opens one in \
              your editor; the model gets them in this order, the nearest \
              last"
    .to_string();
  (lines, hint)
}

/// What the editor starts with: the file's text, or the commented
/// example for a file that is empty or not there yet.
pub fn start_text(read: &InstructionsText) -> String {
  if read.text.trim().is_empty() {
    instruction_files::template(read.file.scope)
  } else {
    read.text.clone()
  }
}

/// The text to save after the editor: `None` when nothing changed (the
/// editor keeps trailing line breaks off; the file gets one).
pub fn to_save(start: &str, edited: &str) -> Option<String> {
  if edited.trim_end() == start.trim_end() {
    return None;
  }
  let mut text = edited.trim_end_matches(['\n', '\r']).to_string();
  text.push('\n');
  Some(text)
}

#[cfg(test)]
mod tests {
  use super::*;

  fn info(scope: InstructionScope, exists: bool) -> InstructionFileInfo {
    InstructionFileInfo {
      id: "CHOOK.md".into(),
      scope,
      author: if scope == InstructionScope::Global {
        InstructionAuthor::User
      } else {
        InstructionAuthor::Repository
      },
      tool: InstructionTool::Chook,
      path: "CHOOK.md".into(),
      exists,
      size: if exists { 1300 } else { 0 },
      loaded: exists,
      not_loaded: None,
      editable: true,
      not_editable: None,
    }
  }

  #[test]
  fn arguments_name_files() {
    assert_eq!(file_id("global"), "global");
    assert_eq!(file_id(" user "), "global");
    assert_eq!(file_id("project"), "CHOOK.md");
    assert_eq!(file_id("src\\CHOOK.md"), "src/CHOOK.md");
  }

  #[test]
  fn rows_say_where_what_and_who() {
    let r = row(&info(InstructionScope::Global, true));
    assert!(r.starts_with("● everywhere (you)"), "{r}");
    assert!(r.contains("1.3 KiB · in use"), "{r}");
    assert!(!r.contains("repository"), "{r}");
    let r = row(&info(InstructionScope::Project, false));
    assert!(r.starts_with("○ this project"), "{r}");
    assert!(r.contains("not there yet · shared through the repository"));
    let mut locked = info(InstructionScope::Global, true);
    locked.not_editable = Some("the supervisor is not running".into());
    assert!(row(&locked).contains("cannot be edited here: the supervisor"));
    // Files of other tools say who they were written for, and why one
    // that is there is not used.
    let mut claude = info(InstructionScope::Project, true);
    claude.path = "CLAUDE.md".into();
    claude.tool = InstructionTool::ClaudeCode;
    claude.loaded = false;
    claude.not_loaded = Some("it holds the same as AGENTS.md".into());
    let r = row(&claude);
    assert!(
      r.contains(
        "CLAUDE.md                    1.3 KiB · not in use: it holds the \
         same as AGENTS.md · written for Claude Code · shared through the \
         repository"
      ),
      "{r}"
    );
    let mut agents = info(InstructionScope::Folder, true);
    agents.tool = InstructionTool::Agents;
    assert!(row(&agents).contains("in use · written for AI agents in general"));
    let list = InstructionsList {
      files: vec![info(InstructionScope::Global, true)],
      enabled: false,
      off: Some("--no-memory".into()),
      limit: 32768,
    };
    let (lines, hint) = list_lines(&list);
    assert_eq!(lines.len(), 2);
    assert!(lines[1].contains("off in this session: --no-memory"));
    assert!(hint.contains("/instructions global"));
  }

  #[test]
  fn a_new_file_starts_with_the_example_and_saves_only_changes() {
    let read = InstructionsText {
      file: info(InstructionScope::Global, false),
      text: String::new(),
      revision: instruction_files::revision(b""),
    };
    let start = start_text(&read);
    assert!(start.starts_with("<!--"), "{start}");
    assert!(start.contains("every session"));
    // Saved as it came back from the editor: nothing to do.
    assert_eq!(to_save(&start, start.trim_end()), None);
    let edited = format!("{start}Answer in German.");
    assert_eq!(
      to_save(&start, &edited),
      Some(format!("{start}Answer in German.\n"))
    );
    let read = InstructionsText {
      text: "Use tabs.\n".into(),
      ..read
    };
    assert_eq!(start_text(&read), "Use tabs.\n");
  }
}
