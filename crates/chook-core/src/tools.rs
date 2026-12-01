//! File tools the model can call, locked into one folder.
//!
//! # Integration
//!
//! The pieces, in the order the chat loop uses them:
//!
//! 1. At startup, after the config and API key are loaded and **before the
//!    tokio runtime is built** (see [`crate::lockdown`]):
//!
//!    ```ignore
//!    let root = std::env::current_dir()?; // or a --root flag
//!    let data = config::data_dir().context("no data directory")?;
//!    let report = lockdown::restrict_session(&root, &data)?;
//!    eprintln!("{}", report.summary()); // "Landlock: fully enforced ..."
//!    let sandbox = Sandbox::new(&root, Access::ReadWrite)?
//!      .with_audit_log(AuditLog::in_dir(&data));
//!    ```
//!
//! 2. Every request sends the tool definitions; read-only sessions do not
//!    even offer the write tools:
//!
//!    ```ignore
//!    body["tools"] = sandbox.definitions(); // OpenAI "tools" array
//!    ```
//!
//! 3. For each tool call in the model's answer, plan it, ask the user when
//!    the plan changes a file, then apply or deny it. The returned string is
//!    the content of the `role: "tool"` message with the call's id:
//!
//!    ```ignore
//!    let call = ToolCall {
//!      id: tc.id, name: tc.function.name, arguments: tc.function.arguments,
//!    };
//!    let result = match sandbox.plan(&call) {
//!      Err(err) => err.to_string(),          // refused; already audited
//!      Ok(plan) if !plan.needs_approval() => sandbox.apply(plan), // reads
//!      Ok(plan) => {
//!        eprintln!("{}\n{}", plan.summary(), plan.diff().unwrap_or(""));
//!        if ask_user_yes_no()? {
//!          sandbox.apply(plan)               // writes atomically
//!        } else {
//!          sandbox.deny(plan, Some("reason the user typed"))
//!        }
//!      }
//!    };
//!    messages.push(tool_message(call.id, result));
//!    ```
//!
//!    Plans may be applied in any order: an `edit_file` or `multi_edit`
//!    whose file was changed by an earlier approved edit is re-applied to
//!    the new content when its texts still match; a `write_file`,
//!    `delete_file` or `move_file` whose file changed in between is
//!    refused instead of overwriting.
//!
//!    Before a change reaches the disk, the sandbox's checkpoint recorder
//!    (if any, see [`crate::checkpoints`]) keeps what every path it
//!    touches was, so the change can be undone.
//!
//! 4. Optionally show [`Sandbox::take_audit_error`] after each call; tool
//!    calls never fail because the audit log cannot be written.
//!
//! Nothing here panics on model input: every problem becomes a readable
//! message for the model. Commands are not run here: see [`crate::run`].

#![allow(dead_code)]

use std::borrow::Cow;
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

use globset::{Glob, GlobMatcher};
use regex::{Regex, RegexBuilder};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use similar::{ChangeTag, TextDiff};

use crate::permissions::Class;
use crate::sandbox::{
  Access, Intent, Located, Resolved, SKIP_DIRS, Sandbox, Visibility, is_secret,
  rel_of,
};

/// Most bytes `read_file` returns in one call.
pub const READ_LIMIT: usize = 256 * 1024;
/// Most entries `list_files` returns.
pub const LIST_LIMIT: usize = 1000;
/// Most matching lines `search` returns.
pub const SEARCH_LIMIT: usize = 200;
/// Files larger than this are skipped by `search`.
const SEARCH_FILE_LIMIT: u64 = 4 * 1024 * 1024;
/// Largest file `write_file` and `edit_file` create or change.
pub const WRITE_LIMIT: usize = 8 * 1024 * 1024;
/// Search results show at most this many characters of a line.
const LINE_DISPLAY_LIMIT: usize = 240;
/// How much of a file is inspected to decide whether it is binary.
const BINARY_PROBE: usize = 8192;

/// Names of the tools that never change anything.
pub const READ_TOOLS: [&str; 3] = ["list_files", "read_file", "search"];
/// Names of the tools that change files (only with [`Access::ReadWrite`]).
pub const WRITE_TOOLS: [&str; 6] = [
  "write_file",
  "edit_file",
  "multi_edit",
  "create_dir",
  "delete_file",
  "move_file",
];
/// Most entries (files and folders) a folder `move_file` moves.
pub const MOVE_DIR_LIMIT: usize = 1000;
/// Largest file `delete_file` and `move_file` take on (its content is kept
/// for undoing; see [`crate::checkpoints::FILE_LIMIT`]).
pub const ENTRY_LIMIT: u64 = crate::checkpoints::FILE_LIMIT;
/// Lines of a deleted file shown before its approval.
const REMOVED_PREVIEW: usize = 40;

/// One function call from the model, as sent in the OpenAI format.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolCall {
  /// The call id, echoed back in the tool result message.
  pub id: String,
  /// Function name, for example `read_file`.
  pub name: String,
  /// Arguments as the JSON text the model produced.
  pub arguments: String,
}

/// A refused or failed tool call. `to_string()` is the tool result to send
/// back to the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolError(String);

impl ToolError {
  pub fn new(message: impl Into<String>) -> Self {
    ToolError(message.into())
  }
}

impl fmt::Display for ToolError {
  fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
    f.write_str(&self.0)
  }
}

impl std::error::Error for ToolError {}

/// A validated tool call, ready for [`Sandbox::apply`] or
/// [`Sandbox::deny`].
#[derive(Debug)]
pub struct Plan {
  pub(crate) id: String,
  pub(crate) tool: String,
  pub(crate) paths: Vec<String>,
  pub(crate) kind: PlanKind,
  /// What a change touches, for the permission decision.
  pub(crate) targets: Vec<Target>,
}

/// A path a change touches and the permission class it counts as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
  pub class: Class,
  pub located: Located,
  /// The `s` and `p` answers add a rule for it (the top of a moved
  /// folder, not every file in it).
  pub rule: bool,
}

#[derive(Debug)]
pub(crate) enum PlanKind {
  /// A read-only tool that already ran; this is its output.
  Output(String),
  /// A file change that has not been written yet.
  Change(Box<Change>),
  /// A file (or empty folder) to delete.
  Delete(Box<Removal>),
  /// A file or folder to move.
  Move(Box<Relocation>),
  /// A folder to create.
  CreateDir(Box<NewDir>),
}

/// One replacement of `edit_file` or `multi_edit`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub(crate) struct Edit {
  pub old_text: String,
  pub new_text: String,
  #[serde(default)]
  pub replace_all: bool,
}

/// A planned `delete_file`.
#[derive(Debug)]
pub(crate) struct Removal {
  pub abs: PathBuf,
  pub rel: String,
  /// The file's content; `None` for an empty folder.
  pub old: Option<Vec<u8>>,
  pub diff: String,
  pub lines: usize,
  pub binary: bool,
}

/// A planned `move_file`.
#[derive(Debug)]
pub(crate) struct Relocation {
  pub from: PathBuf,
  pub from_rel: String,
  pub to: PathBuf,
  pub to_rel: String,
  /// The paths below a moved folder, relative to it; empty for a file.
  pub entries: Vec<PathBuf>,
  pub dir: bool,
  /// The content of a file at `to` that the move replaces.
  pub replaced: Option<Vec<u8>>,
  /// The source's content (a file) when planned, to see it is unchanged.
  pub content: Option<Vec<u8>>,
  pub diff: String,
}

/// A planned `create_dir`.
#[derive(Debug)]
pub(crate) struct NewDir {
  pub abs: PathBuf,
  pub rel: String,
}

/// A computed but unwritten file change.
#[derive(Debug)]
pub(crate) struct Change {
  /// Canonical target path.
  pub abs: PathBuf,
  /// Target relative to the root.
  pub rel: String,
  /// Content when planned; `None` for a new file.
  pub old: Option<Vec<u8>>,
  /// Content to write.
  pub new: Vec<u8>,
  /// For `edit_file` and `multi_edit`: the replacements, to redo them on
  /// newer content.
  pub edits: Option<Vec<Edit>>,
  pub diff: String,
  pub added: usize,
  pub removed: usize,
}

impl Plan {
  /// The id of the tool call this plan came from.
  pub fn call_id(&self) -> &str {
    &self.id
  }

  /// The tool name.
  pub fn tool(&self) -> &str {
    &self.tool
  }

  /// Paths involved, relative to the root.
  pub fn paths(&self) -> &[String] {
    &self.paths
  }

  /// True when the plan changes a file and the user should approve it.
  pub fn needs_approval(&self) -> bool {
    !matches!(self.kind, PlanKind::Output(_))
  }

  /// What the change touches and as which permission class, the first
  /// being the path the call is about; empty for read-only tools.
  pub fn targets(&self) -> &[Target] {
    &self.targets
  }

  /// Unified diff of the change (lines ending in CRLF are shown without the
  /// CR); for a delete the removed lines (the first of them), for a move
  /// `rename from` and `rename to`. `None` for read-only tools.
  pub fn diff(&self) -> Option<&str> {
    match &self.kind {
      PlanKind::Change(change) => Some(&change.diff),
      PlanKind::Delete(d) => Some(&d.diff),
      PlanKind::Move(m) => Some(&m.diff),
      PlanKind::CreateDir(_) => Some(""),
      PlanKind::Output(_) => None,
    }
  }

  /// The output of a read-only tool, before it is handed over by `apply`.
  pub fn output(&self) -> Option<&str> {
    match &self.kind {
      PlanKind::Output(text) => Some(text),
      _ => None,
    }
  }

  /// One line for the approval prompt, e.g. `Edit src/main.rs (+2 -1)`.
  pub fn summary(&self) -> String {
    match &self.kind {
      PlanKind::Change(c) => match (&c.old, &c.edits) {
        (None, _) => format!("Create {} (+{} lines)", c.rel, c.added),
        (Some(_), Some(edits)) if edits.len() > 1 => format!(
          "Edit {} in {} places (+{} -{})",
          c.rel,
          edits.len(),
          c.added,
          c.removed
        ),
        (Some(_), Some(_)) => {
          format!("Edit {} (+{} -{})", c.rel, c.added, c.removed)
        }
        (Some(_), None) => {
          format!("Overwrite {} (+{} -{})", c.rel, c.added, c.removed)
        }
      },
      PlanKind::Delete(d) => match (&d.old, d.binary) {
        (None, _) => format!("Delete the empty folder {}/", d.rel),
        (Some(old), true) => format!(
          "Delete {} (binary, {})",
          d.rel,
          crate::attach::size_label(old.len() as u64)
        ),
        (Some(_), false) => {
          format!("Delete {} ({})", d.rel, lines_label(d.lines))
        }
      },
      PlanKind::Move(m) => {
        let what = if m.dir {
          format!(
            "Move the folder {}/ to {}/ ({})",
            m.from_rel,
            m.to_rel,
            entries_label(m.entries.len())
          )
        } else {
          format!("Move {} to {}", m.from_rel, m.to_rel)
        };
        match &m.replaced {
          Some(_) => format!("{what}, replacing the file there"),
          None => what,
        }
      }
      PlanKind::CreateDir(d) => format!("Create the folder {}/", d.rel),
      PlanKind::Output(_) => {
        format!("{} {}", self.tool, self.paths.join(" "))
      }
    }
  }
}

fn lines_label(n: usize) -> String {
  if n == 1 {
    "1 line".to_string()
  } else {
    format!("{n} lines")
  }
}

fn entries_label(n: usize) -> String {
  if n == 1 {
    "1 entry".to_string()
  } else {
    format!("{n} entries")
  }
}

/// OpenAI function-calling definitions (the `tools` array of a chat
/// completion request). The write tools are left out for read-only access.
pub fn definitions(access: Access) -> Value {
  let mut tools = vec![
    function(
      "list_files",
      "List files and folders in the project folder. Folders end with `/`. \
       Honors .gitignore and skips .git, target and node_modules. Paths are \
       relative to the project folder.",
      json!({
        "path": {
          "type": "string",
          "description": "Folder to list, relative to the project folder. \
                          Default: the project folder itself."
        },
        "recursive": {
          "type": "boolean",
          "description": "Include everything below the folder, not just \
                          its direct content. Default: false, or true when \
                          glob is given."
        },
        "glob": {
          "type": "string",
          "description": "Only list files matching this glob, e.g. `*.rs` \
                          or `src/**/*.toml`."
        }
      }),
      &[],
    ),
    function(
      "read_file",
      "Read a file from the project folder. Text comes back as text, at \
       most 256 KiB; use start_line and end_line to read large files in \
       parts. Images (PNG, JPEG, WebP, GIF) come back as an image you can \
       look at, PDFs as their text. Office documents (Word, Excel, \
       PowerPoint, OpenDocument: .docx, .xlsx, .xls, .pptx, .odt, .ods, \
       .odp) come back converted to Markdown, as last saved; for a \
       spreadsheet give sheet and range to read cells (a large one \
       comes back as an outline of its sheets first). Other binary files \
       are refused.",
      json!({
        "path": {
          "type": "string",
          "description": "File to read, relative to the project folder."
        },
        "start_line": {
          "type": "integer",
          "minimum": 1,
          "description": "First line to return, counting from 1."
        },
        "end_line": {
          "type": "integer",
          "minimum": 1,
          "description": "Last line to return (inclusive)."
        },
        "sheet": {
          "type": "string",
          "description": "Spreadsheets only: the sheet to read."
        },
        "range": {
          "type": "string",
          "description": "Spreadsheets only: cells to read, e.g. \
                          `Sales!A1:F200`, `A1:F200` (with sheet), `A:C` \
                          or `5:10`."
        }
      }),
      &["path"],
    ),
    function(
      "search",
      "Search file contents in the project folder with a regular expression \
       (Rust regex syntax). Returns matching lines as `path:line: text`. \
       Honors .gitignore; skips binary files.",
      json!({
        "pattern": {
          "type": "string",
          "description": "Regular expression to search for."
        },
        "path": {
          "type": "string",
          "description": "File or folder to search in, relative to the \
                          project folder. Default: the whole project folder."
        },
        "glob": {
          "type": "string",
          "description": "Only search files matching this glob, e.g. `*.rs`."
        },
        "case_insensitive": {
          "type": "boolean",
          "description": "Ignore upper and lower case. Default: false."
        }
      }),
      &["pattern"],
    ),
  ];
  if access == Access::ReadWrite {
    tools.push(function(
      "write_file",
      "Create a file, or replace a file's whole content, in the project \
       folder. Missing folders are created. The user approves every change. \
       To change part of an existing file, prefer edit_file.",
      json!({
        "path": {
          "type": "string",
          "description": "File to write, relative to the project folder."
        },
        "content": {
          "type": "string",
          "description": "The complete new content of the file."
        }
      }),
      &["path", "content"],
    ));
    tools.push(function(
      "edit_file",
      "Replace one exact piece of text in an existing file. old_text must \
       match the file exactly, including whitespace and indentation, and \
       must occur exactly once (include enough surrounding lines to make it \
       unique), unless replace_all is true, which replaces every \
       occurrence. The user approves every change.",
      json!({
        "path": {
          "type": "string",
          "description": "File to change, relative to the project folder."
        },
        "old_text": {
          "type": "string",
          "description": "The exact text to replace."
        },
        "new_text": {
          "type": "string",
          "description": "The text to put in its place."
        },
        "replace_all": {
          "type": "boolean",
          "description": "Replace every occurrence of old_text, for \
                          example to rename something throughout the \
                          file. Default: false."
        }
      }),
      &["path", "old_text", "new_text"],
    ));
    tools.push(function(
      "multi_edit",
      "Make several exact replacements in one file at once. The edits are \
       applied in order, each to the result of the one before, with the \
       rules of edit_file; if any of them does not match, none is applied \
       and the file stays as it was. Prefer it to several edit_file calls \
       on the same file.",
      json!({
        "path": {
          "type": "string",
          "description": "File to change, relative to the project folder."
        },
        "edits": {
          "type": "array",
          "minItems": 1,
          "description": "The replacements, in order.",
          "items": {
            "type": "object",
            "properties": {
              "old_text": {
                "type": "string",
                "description": "The exact text to replace."
              },
              "new_text": {
                "type": "string",
                "description": "The text to put in its place."
              },
              "replace_all": {
                "type": "boolean",
                "description": "Replace every occurrence. Default: false."
              }
            },
            "required": ["old_text", "new_text"],
            "additionalProperties": false
          }
        }
      }),
      &["path", "edits"],
    ));
    tools.push(function(
      "create_dir",
      "Create a folder (and any missing folders above it) in the project \
       folder. Not needed before write_file, which creates missing folders \
       itself.",
      json!({
        "path": {
          "type": "string",
          "description": "Folder to create, relative to the project folder."
        }
      }),
      &["path"],
    ));
    tools.push(function(
      "delete_file",
      "Delete a file, or an empty folder, in the project folder. The user \
       is asked first unless their settings allow deleting; chook keeps \
       what was deleted so the user can undo it.",
      json!({
        "path": {
          "type": "string",
          "description": "File or empty folder to delete, relative to the \
                          project folder."
        }
      }),
      &["path"],
    ));
    tools.push(function(
      "move_file",
      "Move or rename a file or a folder within the project's folders. \
       Missing folders above the new path are created. Refuses to replace \
       an existing file unless overwrite is true; never replaces a folder.",
      json!({
        "from": {
          "type": "string",
          "description": "File or folder to move, relative to the project \
                          folder."
        },
        "to": {
          "type": "string",
          "description": "Its new path, relative to the project folder \
                          (the full path, not the folder to move it into)."
        },
        "overwrite": {
          "type": "boolean",
          "description": "Replace a file that already exists at `to`. \
                          Default: false."
        }
      }),
      &["from", "to"],
    ));
  }
  Value::Array(tools)
}

fn function(
  name: &str,
  description: &str,
  properties: Value,
  required: &[&str],
) -> Value {
  json!({
    "type": "function",
    "function": {
      "name": name,
      "description": description,
      "parameters": {
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false
      }
    }
  })
}

#[derive(Deserialize)]
struct ListArgs {
  path: Option<String>,
  recursive: Option<bool>,
  glob: Option<String>,
}

#[derive(Deserialize)]
struct ReadArgs {
  path: String,
  start_line: Option<u64>,
  end_line: Option<u64>,
  /// A spreadsheet's sheet.
  #[serde(default)]
  sheet: Option<String>,
  /// A spreadsheet's cell range (`Sales!A1:F200`).
  #[serde(default)]
  range: Option<String>,
}

#[derive(Deserialize)]
struct SearchArgs {
  pattern: String,
  path: Option<String>,
  glob: Option<String>,
  case_insensitive: Option<bool>,
}

#[derive(Deserialize)]
struct WriteArgs {
  path: String,
  content: String,
}

#[derive(Deserialize)]
struct EditArgs {
  path: String,
  old_text: String,
  new_text: String,
  #[serde(default)]
  replace_all: bool,
}

#[derive(Deserialize)]
struct MultiEditArgs {
  path: String,
  edits: Vec<Edit>,
}

#[derive(Deserialize)]
struct PathArgs {
  path: String,
}

#[derive(Deserialize)]
struct MoveArgs {
  from: String,
  to: String,
  #[serde(default)]
  overwrite: bool,
}

fn parse_args<T: DeserializeOwned>(
  tool: &str,
  arguments: &str,
) -> Result<T, ToolError> {
  let text = if arguments.trim().is_empty() {
    "{}"
  } else {
    arguments
  };
  serde_json::from_str(text)
    .map_err(|e| ToolError::new(format!("Invalid arguments for {tool}: {e}")))
}

/// Validates and, for read-only tools, runs a call. Called through
/// [`Sandbox::plan`], which also writes the audit line.
pub(crate) fn plan(sb: &Sandbox, call: &ToolCall) -> Result<Plan, ToolError> {
  let name = call.name.as_str();
  let output = |paths: Vec<String>, text: String| Plan {
    id: call.id.clone(),
    tool: name.to_string(),
    paths,
    kind: PlanKind::Output(text),
    targets: Vec::new(),
  };
  let planned =
    |paths: Vec<String>, kind: PlanKind, targets: Vec<Target>| Plan {
      id: call.id.clone(),
      tool: name.to_string(),
      paths,
      kind,
      targets,
    };
  let change = |c: Change, class: Class| {
    let targets = vec![target(sb, class, &c.abs, true)];
    planned(vec![c.rel.clone()], PlanKind::Change(Box::new(c)), targets)
  };
  match name {
    "list_files" => {
      let (rel, text) = list_files(sb, parse_args(name, &call.arguments)?)?;
      Ok(output(vec![rel], text))
    }
    "read_file" => {
      let (rel, text) = read_file(sb, parse_args(name, &call.arguments)?)?;
      Ok(output(vec![rel], text))
    }
    "search" => {
      let (rel, text) = search(sb, parse_args(name, &call.arguments)?)?;
      Ok(output(vec![rel], text))
    }
    name if WRITE_TOOLS.contains(&name) && sb.access() == Access::ReadOnly => {
      Err(ToolError::new(format!(
        "{name} is not available: this session has read-only access to the \
         files. Only list_files, read_file and search can be used."
      )))
    }
    "write_file" => Ok(change(
      plan_write(sb, parse_args(name, &call.arguments)?)?,
      Class::Write,
    )),
    "edit_file" => Ok(change(
      plan_edit(sb, parse_args(name, &call.arguments)?)?,
      Class::Edit,
    )),
    "multi_edit" => Ok(change(
      plan_multi_edit(sb, parse_args(name, &call.arguments)?)?,
      Class::Edit,
    )),
    "create_dir" => {
      let args: PathArgs = parse_args(name, &call.arguments)?;
      match plan_create_dir(sb, &args.path)? {
        Err(text) => Ok(output(vec![args.path], text)),
        Ok(d) => {
          let targets = vec![target(sb, Class::Write, &d.abs, true)];
          Ok(planned(
            vec![d.rel.clone()],
            PlanKind::CreateDir(Box::new(d)),
            targets,
          ))
        }
      }
    }
    "delete_file" => {
      let args: PathArgs = parse_args(name, &call.arguments)?;
      let d = plan_delete(sb, &args.path)?;
      let targets = vec![target(sb, Class::Delete, &d.abs, true)];
      Ok(planned(
        vec![d.rel.clone()],
        PlanKind::Delete(Box::new(d)),
        targets,
      ))
    }
    "move_file" => {
      let m = plan_move(sb, parse_args(name, &call.arguments)?)?;
      let targets = move_targets(sb, &m);
      Ok(planned(
        vec![m.from_rel.clone(), m.to_rel.clone()],
        PlanKind::Move(Box::new(m)),
        targets,
      ))
    }
    _ => {
      let available: Vec<&str> = match sb.access() {
        Access::ReadOnly => READ_TOOLS.to_vec(),
        Access::ReadWrite => {
          READ_TOOLS.iter().chain(&WRITE_TOOLS).copied().collect()
        }
      };
      let shown: String = name.chars().take(64).collect();
      Err(ToolError::new(format!(
        "Unknown tool `{shown}`. Available tools: {}.",
        available.join(", ")
      )))
    }
  }
}

fn compile_glob(pattern: &str) -> Result<GlobMatcher, ToolError> {
  Glob::new(pattern)
    .map(|g| g.compile_matcher())
    .map_err(|e| ToolError::new(format!("Invalid glob `{pattern}`: {e}")))
}

/// True when `rel` (relative to the listed folder) or its file name
/// matches.
fn glob_matches(glob: &GlobMatcher, rel: &str) -> bool {
  let name = rel.rsplit('/').next().unwrap_or(rel);
  glob.is_match(rel) || glob.is_match(name)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
  Dir,
  File,
  Link,
  Other,
}

struct WalkEntry {
  path: PathBuf,
  kind: Kind,
}

/// Entries below `start` (excluding `start`), honoring ignore files from
/// the root down. Never reads anything outside the root, so ignore files
/// above it and the user's global git excludes are not used.
fn walk(root: &Path, start: &Path, recursive: bool) -> Vec<WalkEntry> {
  let (entries, seen_start) = walk_from(root, start, recursive);
  if start != root && !seen_start {
    // `start` itself is ignored (or inside a skipped folder); the model
    // asked for it by name, so list it anyway.
    return walk_from(start, start, recursive).0;
  }
  entries
}

fn walk_from(
  base: &Path,
  start: &Path,
  recursive: bool,
) -> (Vec<WalkEntry>, bool) {
  let start_owned = start.to_path_buf();
  let start_depth = start
    .strip_prefix(base)
    .map_or(0, |r| r.components().count());
  let mut builder = ignore::WalkBuilder::new(base);
  builder
    .hidden(false)
    .parents(false)
    .ignore(true)
    .git_ignore(true)
    .git_global(false)
    .git_exclude(true)
    .require_git(false)
    .follow_links(false)
    .sort_by_file_name(|a, b| a.cmp(b));
  if !recursive {
    builder.max_depth(Some(start_depth + 1));
  }
  builder.filter_entry(move |entry| {
    let path = entry.path();
    if start_owned.starts_with(path) {
      // On the way down to `start`, or `start` itself.
      return true;
    }
    if !path.starts_with(&start_owned) {
      return false;
    }
    let is_dir = entry.file_type().is_some_and(|t| t.is_dir());
    let name = entry.file_name().to_string_lossy();
    // The lock files Office keeps beside an open document are not
    // documents.
    if !is_dir && crate::office::is_lock_file(&name) {
      return false;
    }
    !(is_dir && SKIP_DIRS.contains(&name.as_ref()))
  });
  let mut entries = Vec::new();
  let mut seen_start = false;
  for entry in builder.build().flatten() {
    let path = entry.path();
    if path == start {
      seen_start = true;
      continue;
    }
    if !path.starts_with(start) {
      continue;
    }
    let kind = match entry.file_type() {
      Some(t) if t.is_dir() => Kind::Dir,
      Some(t) if t.is_file() => Kind::File,
      Some(t) if t.is_symlink() => Kind::Link,
      _ => Kind::Other,
    };
    entries.push(WalkEntry {
      path: path.to_path_buf(),
      kind,
    });
  }
  (entries, seen_start)
}

fn list_files(
  sb: &Sandbox,
  args: ListArgs,
) -> Result<(String, String), ToolError> {
  let target = sb.resolve(args.path.as_deref().unwrap_or("."), Intent::List)?;
  let glob = args.glob.as_deref().map(compile_glob).transpose()?;
  let recursive = args.recursive.unwrap_or(glob.is_some());
  if target.meta.as_ref().is_some_and(|m| !m.is_dir()) {
    return Ok((target.rel.clone(), target.rel));
  }
  let mut lines = Vec::new();
  let mut total = 0usize;
  let mut hidden = 0usize;
  let entries = if target.top {
    // The folders of the project, each followed by its content.
    let mut all = Vec::new();
    for m in sb.members() {
      all.push(WalkEntry {
        path: m.path.clone(),
        kind: Kind::Dir,
      });
      if recursive {
        all.extend(walk(&m.path, &m.path, true));
      }
    }
    all
  } else {
    walk(&sb.base_of(&target.abs), &target.abs, recursive)
  };
  for entry in entries {
    let rel = sb.display_of(&entry.path);
    if sb.visible(&entry.path, &rel) == Visibility::Hidden {
      hidden += 1;
      continue;
    }
    if let Some(glob) = &glob {
      let below = if target.top {
        rel.clone()
      } else {
        rel_of(&target.abs, &entry.path)
      };
      if entry.kind == Kind::Dir || !glob_matches(glob, &below) {
        continue;
      }
    }
    total += 1;
    if lines.len() >= LIST_LIMIT {
      continue;
    }
    lines.push(match entry.kind {
      Kind::Dir => format!("{rel}/"),
      Kind::Link => match fs::read_link(&entry.path) {
        Ok(to) => format!("{rel} -> {}", to.display()),
        Err(_) => format!("{rel} -> ?"),
      },
      Kind::File | Kind::Other => rel,
    });
  }
  let mut text = if lines.is_empty() {
    match &glob {
      Some(_) => format!("No files in `{}` match the glob.", target.rel),
      None => format!("`{}` is empty.", target.rel),
    }
  } else {
    lines.join("\n")
  };
  if total > lines.len() {
    text.push_str(&format!(
      "\n[Truncated: showing {} of {total} entries. Narrow it down with \
       path or glob.]",
      lines.len()
    ));
  }
  if hidden > 0 {
    text.push_str(&format!(
      "\n[{hidden} entries are not shown: the user's permission rules keep \
       them from you.]"
    ));
  }
  if target.top && glob.is_none() {
    let read_only: Vec<&str> = sb
      .members()
      .iter()
      .filter(|m| !m.writable)
      .map(|m| m.name.as_str())
      .collect();
    if !read_only.is_empty() {
      text.push_str(&format!(
        "\n[Read-only folders (no changes possible): {}]",
        read_only.join(", ")
      ));
    }
  }
  Ok((target.rel, text))
}

/// Opens a file for reading without following a link in the last path
/// component, and without blocking on a FIFO swapped in after the checks.
/// On Windows it lets others go on reading, writing and deleting the
/// file, so a document open in Word or Excel (which keep it open for
/// writing) can be read, as last saved, without disturbing them.
pub(crate) fn open_for_read(path: &Path) -> io::Result<File> {
  let mut options = OpenOptions::new();
  options.read(true);
  #[cfg(unix)]
  {
    use std::os::unix::fs::OpenOptionsExt;
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
  }
  #[cfg(windows)]
  {
    use std::os::windows::fs::OpenOptionsExt;
    use windows_sys::Win32::Storage::FileSystem::{
      FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    };
    options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
  }
  let file = options.open(path)?;
  if !file.metadata()?.is_file() {
    return Err(io::Error::other("not a regular file"));
  }
  Ok(file)
}

/// NUL bytes or invalid UTF-8 in the first [`BINARY_PROBE`] bytes. A
/// multi-byte character cut off at the end of the probe does not count.
fn looks_binary(prefix: &[u8]) -> bool {
  let prefix = &prefix[..prefix.len().min(BINARY_PROBE)];
  if prefix.contains(&0) {
    return true;
  }
  match std::str::from_utf8(prefix) {
    Ok(_) => false,
    Err(e) => e.error_len().is_some(),
  }
}

/// Longest prefix of `s` that fits in `max` bytes without splitting a
/// character.
fn clip(s: &str, max: usize) -> &str {
  if s.len() <= max {
    return s;
  }
  let mut end = max;
  while !s.is_char_boundary(end) {
    end -= 1;
  }
  &s[..end]
}

fn read_file(
  sb: &Sandbox,
  args: ReadArgs,
) -> Result<(String, String), ToolError> {
  let target = sb.resolve(&args.path, Intent::Read)?;
  let rel = target.rel.clone();
  let start = args.start_line.unwrap_or(1);
  if start == 0 {
    return Err(ToolError::new("start_line counts from 1."));
  }
  if let Some(end) = args.end_line
    && end < start
  {
    return Err(ToolError::new(format!(
      "end_line ({end}) is before start_line ({start})."
    )));
  }
  let io_error =
    |e: io::Error| ToolError::new(format!("Cannot read `{rel}`: {e}"));
  let file = open_for_read(&target.abs).map_err(io_error)?;
  let mut reader = BufReader::with_capacity(64 * 1024, file);
  let head = reader.fill_buf().map_err(io_error)?;
  match crate::attach::sniff(head) {
    crate::attach::Sniffed::Image(_) => {
      return read_image(sb, &rel, reader);
    }
    crate::attach::Sniffed::Pdf => {
      return read_pdf(&rel, reader, start, args.end_line);
    }
    _ if crate::office::maybe(head) => {
      return read_office(&rel, reader, &args);
    }
    _ => {}
  }
  if args.range.is_some() || args.sheet.is_some() {
    return Err(ToolError::new(format!(
      "range and sheet are for spreadsheets; `{rel}` is not one."
    )));
  }
  if looks_binary(head) {
    return Err(ToolError::new(format!(
      "`{rel}` looks like a binary file; read_file returns text, images \
       (PNG, JPEG, WebP, GIF) and the text of PDFs."
    )));
  }

  let mut out = String::new();
  let mut line = Vec::new();
  let mut number = 0u64;
  let mut last_shown = 0u64;
  let mut truncated = false;
  let mut cut_line = false;
  loop {
    line.clear();
    if reader.read_until(b'\n', &mut line).map_err(io_error)? == 0 {
      break;
    }
    number += 1;
    if number < start || truncated || args.end_line.is_some_and(|e| number > e)
    {
      continue;
    }
    let text = String::from_utf8_lossy(&line);
    if out.len() + text.len() > READ_LIMIT {
      if out.is_empty() {
        out.push_str(clip(&text, READ_LIMIT));
        last_shown = number;
        cut_line = true;
      }
      truncated = true;
      continue;
    }
    out.push_str(&text);
    last_shown = number;
  }
  let total = number;
  if total == 0 {
    return Ok((rel.clone(), format!("`{rel}` is empty.")));
  }
  if start > total {
    return Err(ToolError::new(format!(
      "start_line {start} is past the end of `{rel}`, which has {total} \
       lines."
    )));
  }
  let mut text = String::new();
  if start > 1 || last_shown < total {
    text.push_str(&format!("[{rel}: lines {start}-{last_shown} of {total}]\n"));
  }
  text.push_str(&out);
  if truncated {
    if !text.ends_with('\n') {
      text.push('\n');
    }
    if cut_line {
      text.push_str(&format!(
        "[Truncated: line {last_shown} is longer than 256 KiB and was cut \
         off.]"
      ));
    } else {
      text.push_str(&format!(
        "[Truncated: read_file returns at most 256 KiB at a time. Continue \
         with start_line={}.]",
        last_shown + 1
      ));
    }
  }
  Ok((rel, text))
}

/// Reads a whole file of at most [`crate::attach::MAX_FILE_BYTES`].
fn read_all(rel: &str, mut reader: impl Read) -> Result<Vec<u8>, ToolError> {
  let limit = crate::attach::MAX_FILE_BYTES as u64;
  let mut bytes = Vec::new();
  reader
    .by_ref()
    .take(limit + 1)
    .read_to_end(&mut bytes)
    .map_err(|e| ToolError::new(format!("Cannot read `{rel}`: {e}")))?;
  if bytes.len() as u64 > limit {
    return Err(ToolError::new(format!(
      "`{rel}` is larger than {}; read_file does not read files that \
       large.",
      crate::attach::size_label(limit)
    )));
  }
  Ok(bytes)
}

/// `read_file` of an image: the image goes to the model with the result
/// (see [`Sandbox::take_attachments`]), the text describes it.
fn read_image(
  sb: &Sandbox,
  rel: &str,
  reader: impl Read,
) -> Result<(String, String), ToolError> {
  let bytes = read_all(rel, reader)?;
  let a = crate::attach::from_bytes(rel, &bytes)
    .map_err(|e| ToolError::new(format!("{e:#}")))?;
  let crate::attach::Content::Image {
    width,
    height,
    ref media_type,
    ..
  } = a.content
  else {
    return Err(ToolError::new(format!("`{rel}` is not an image.")));
  };
  let kind = media_type.trim_start_matches("image/").to_uppercase();
  let scaled = a
    .note
    .as_deref()
    .map(|n| format!(", {n}"))
    .unwrap_or_default();
  let text = format!(
    "`{rel}` is an image ({}, {width}×{height} as sent as {kind}{scaled}); \
     it is attached to this result.",
    crate::attach::size_label(a.size)
  );
  sb.stash_attachment(a);
  Ok((rel.to_string(), text))
}

/// Converted text of a spreadsheet larger than this comes back as an
/// outline when no lines or range are asked for (about 12,000 tokens).
const SHEET_OUTLINE_BYTES: usize = 48 * 1024;

/// `read_file` of what may be an Office document (a ZIP or an OLE file):
/// its text converted to Markdown, by lines like a text file; a range
/// of a spreadsheet; a large spreadsheet's outline. Anything else is a
/// binary file.
fn read_office(
  rel: &str,
  reader: impl Read,
  args: &ReadArgs,
) -> Result<(String, String), ToolError> {
  let bytes = read_all(rel, reader)?;
  if crate::office::detect(rel, &bytes).is_none() {
    return Err(ToolError::new(format!(
      "`{rel}` looks like a binary file; read_file returns text, images \
       (PNG, JPEG, WebP, GIF), the text of PDFs and Office documents."
    )));
  }
  let c = crate::office::convert(rel, &bytes)
    .map_err(|e| ToolError::new(format!("{e:#}")))?;
  let banner = c.banner(rel);
  let spreadsheet = c.format.kind() == crate::office::Kind::Spreadsheet;
  if args.range.is_some() || args.sheet.is_some() {
    if !spreadsheet {
      return Err(ToolError::new(format!(
        "range and sheet are for spreadsheets; `{rel}` is {}.",
        c.format.label()
      )));
    }
    let table = crate::office::sheet::read_range(
      &c.text,
      args.sheet.as_deref(),
      args.range.as_deref(),
      READ_LIMIT,
    )
    .map_err(|e| ToolError::new(format!("{e:#}")))?;
    return Ok((rel.to_string(), format!("{banner}\n{table}\n")));
  }
  let start = args.start_line.unwrap_or(1);
  if spreadsheet
    && args.start_line.is_none()
    && args.end_line.is_none()
    && c.text.len() > SHEET_OUTLINE_BYTES
  {
    let sheets: Vec<String> =
      c.sheets.iter().map(|s| format!("- {}", s.line())).collect();
    let first = c
      .sheets
      .iter()
      .find(|s| s.range.is_some() && !s.chart)
      .map(|s| crate::office::sheet::sheet_ref(&s.name))
      .unwrap_or_else(|| "Sheet1".into());
    let lines = c.text.lines().count();
    let text = format!(
      "{banner}\n[It is large (about {} tokens as text, {lines} lines), so \
       here are its sheets; read cells with range (e.g. \
       range=\"{first}!A1:F100\") or the text with start_line and \
       end_line.]\nSheets:\n{}\n",
      c.text.len().div_ceil(4),
      sheets.join("\n")
    );
    return Ok((rel.to_string(), text));
  }
  let lines: Vec<&str> = c.text.lines().collect();
  let total = lines.len() as u64;
  if start > total.max(1) {
    return Err(ToolError::new(format!(
      "start_line {start} is past the end of the text of `{rel}`, which \
       has {total} lines."
    )));
  }
  let last = args.end_line.unwrap_or(total).min(total);
  let mut out = format!("{banner}\n");
  if start > 1 || last < total {
    out.push_str(&format!("[lines {start}-{last} of {total} of the text]\n"));
  }
  let mut shown = start.saturating_sub(1);
  for line in lines
    .iter()
    .take(last as usize)
    .skip(start.saturating_sub(1) as usize)
  {
    if out.len() + line.len() + 1 > READ_LIMIT {
      out.push_str(&format!(
        "[Truncated: read_file returns at most 256 KiB at a time. Continue \
         with start_line={}.]",
        shown + 1
      ));
      return Ok((rel.to_string(), out));
    }
    out.push_str(line);
    out.push('\n');
    shown += 1;
  }
  Ok((rel.to_string(), out))
}

/// `read_file` of a PDF: its text, by lines like a text file.
fn read_pdf(
  rel: &str,
  reader: impl Read,
  start: u64,
  end: Option<u64>,
) -> Result<(String, String), ToolError> {
  let bytes = read_all(rel, reader)?;
  let pages = crate::attach::pdf_text(&bytes)
    .map_err(|e| ToolError::new(format!("Cannot read the PDF `{rel}`: {e}")))?;
  let all = crate::attach::join_pages(&pages);
  let n = pages.len();
  let s = if n == 1 { "" } else { "s" };
  if all.trim().is_empty() {
    return Ok((
      rel.to_string(),
      format!(
        "`{rel}` is a PDF of {n} page{s} without text (perhaps scanned \
         pages); read_file cannot show its pictures."
      ),
    ));
  }
  let lines: Vec<&str> = all.lines().collect();
  let total = lines.len() as u64;
  if start > total {
    return Err(ToolError::new(format!(
      "start_line {start} is past the end of the text of `{rel}`, which \
       has {total} lines."
    )));
  }
  let last = end.unwrap_or(total).min(total);
  let mut out = format!(
    "[`{rel}`: the text of a PDF of {n} page{s}, lines {start}-{last} of \
     {total}; its layout, pictures and charts are lost]\n"
  );
  let mut shown = start - 1;
  for line in &lines[(start - 1) as usize..last as usize] {
    if out.len() + line.len() + 1 > READ_LIMIT {
      out.push_str(&format!(
        "[Truncated: read_file returns at most 256 KiB at a time. Continue \
         with start_line={}.]",
        shown + 1
      ));
      return Ok((rel.to_string(), out));
    }
    out.push_str(line);
    out.push('\n');
    shown += 1;
  }
  Ok((rel.to_string(), out))
}

fn search(
  sb: &Sandbox,
  args: SearchArgs,
) -> Result<(String, String), ToolError> {
  let regex: Regex = RegexBuilder::new(&args.pattern)
    .case_insensitive(args.case_insensitive.unwrap_or(false))
    .size_limit(1 << 22)
    .build()
    .map_err(|e| ToolError::new(format!("Invalid regular expression: {e}")))?;
  let glob = args.glob.as_deref().map(compile_glob).transpose()?;
  let target = sb.resolve(args.path.as_deref().unwrap_or("."), Intent::List)?;
  let files: Vec<PathBuf> = if target.top {
    sb.members()
      .iter()
      .flat_map(|m| walk(&m.path, &m.path, true))
      .filter(|e| e.kind == Kind::File)
      .map(|e| e.path)
      .collect()
  } else if target.meta.as_ref().is_some_and(|m| m.is_file()) {
    // A single file named explicitly gets the full read checks.
    let checked = sb.resolve(&target.rel, Intent::Read)?;
    vec![checked.abs]
  } else {
    walk(&sb.base_of(&target.abs), &target.abs, true)
      .into_iter()
      .filter(|e| e.kind == Kind::File)
      .map(|e| e.path)
      .collect()
  };

  let mut matches = Vec::new();
  let mut files_with_matches = 0usize;
  let mut skipped_secret = 0usize;
  let mut skipped_large = 0usize;
  let mut skipped_rules = 0usize;
  let mut skipped_ask = 0usize;
  let mut truncated = false;
  'files: for path in &files {
    let rel = sb.display_of(path);
    let below = if target.top {
      rel.clone()
    } else {
      rel_of(&target.abs, path)
    };
    if let Some(glob) = &glob
      && !glob_matches(glob, &below)
    {
      continue;
    }
    if !sb.secrets_allowed() && is_secret(&rel) {
      skipped_secret += 1;
      continue;
    }
    match sb.visible(path, &rel) {
      Visibility::Shown => {}
      Visibility::NeedsApproval => {
        skipped_ask += 1;
        continue;
      }
      Visibility::Hidden => {
        skipped_rules += 1;
        continue;
      }
    }
    let Ok(mut file) = open_for_read(path) else {
      continue;
    };
    if file.metadata().is_ok_and(|m| m.len() > SEARCH_FILE_LIMIT) {
      skipped_large += 1;
      continue;
    }
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() || looks_binary(&bytes) {
      continue;
    }
    let mut found = false;
    for (index, raw) in bytes.split(|&b| b == b'\n').enumerate() {
      let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
      let line = String::from_utf8_lossy(raw);
      if !regex.is_match(&line) {
        continue;
      }
      if matches.len() >= SEARCH_LIMIT {
        truncated = true;
        break 'files;
      }
      found = true;
      let shown = clip(line.trim_end(), LINE_DISPLAY_LIMIT);
      let more = if shown.len() < line.trim_end().len() {
        " …"
      } else {
        ""
      };
      matches.push(format!("{rel}:{}: {shown}{more}", index + 1));
    }
    if found {
      files_with_matches += 1;
    }
  }

  let mut text = if matches.is_empty() {
    format!("No matches for `{}` in `{}`.", args.pattern, target.rel)
  } else {
    let mut t = matches.join("\n");
    t.push_str(&format!(
      "\n[{} matching lines in {files_with_matches} files]",
      matches.len()
    ));
    t
  };
  if truncated {
    text.push_str(&format!(
      "\n[Stopped after {SEARCH_LIMIT} matches. Narrow it down with path, \
       glob or a more specific pattern.]"
    ));
  }
  if skipped_secret > 0 {
    text.push_str(&format!(
      "\n[{skipped_secret} files that look like secrets were not searched.]"
    ));
  }
  if skipped_large > 0 {
    text.push_str(&format!(
      "\n[{skipped_large} files larger than 4 MiB were not searched.]"
    ));
  }
  if skipped_rules > 0 {
    text.push_str(&format!(
      "\n[{skipped_rules} files were not searched: the user's permission \
       rules keep them from you.]"
    ));
  }
  if skipped_ask > 0 {
    text.push_str(&format!(
      "\n[{skipped_ask} files were not searched because reading them needs \
       the user's approval; read one with read_file to ask.]"
    ));
  }
  Ok((target.rel, text))
}

/// Reads an existing file that is about to be changed: text only, at most
/// [`WRITE_LIMIT`] bytes.
pub(crate) fn read_for_change(target: &Resolved) -> Result<Vec<u8>, ToolError> {
  let rel = &target.rel;
  let io_error =
    |e: io::Error| ToolError::new(format!("Cannot read `{rel}`: {e}"));
  let mut file = open_for_read(&target.abs).map_err(io_error)?;
  let len = file.metadata().map_err(io_error)?.len();
  if len > WRITE_LIMIT as u64 {
    return Err(ToolError::new(format!(
      "`{rel}` is too large to change ({:.1} MiB; the limit is 8 MiB).",
      len as f64 / (1024.0 * 1024.0)
    )));
  }
  let mut bytes = Vec::new();
  file.read_to_end(&mut bytes).map_err(io_error)?;
  if looks_binary(&bytes) {
    return Err(ToolError::new(format!(
      "`{rel}` looks like a binary file; chook only changes text files."
    )));
  }
  Ok(bytes)
}

/// More CRLF line ends than bare LF ones.
pub(crate) fn uses_crlf(bytes: &[u8]) -> bool {
  let crlf = bytes.windows(2).filter(|w| w == b"\r\n").count();
  let lf = bytes.iter().filter(|&&b| b == b'\n').count();
  crlf > 0 && crlf * 2 > lf
}

/// Turns every bare LF into CRLF.
fn lf_to_crlf(text: &str) -> String {
  text.replace("\r\n", "\n").replace('\n', "\r\n")
}

fn plan_write(sb: &Sandbox, args: WriteArgs) -> Result<Change, ToolError> {
  let target = sb.resolve(&args.path, Intent::Write)?;
  if args.content.len() > WRITE_LIMIT {
    return Err(ToolError::new(format!(
      "The content is too large ({} bytes; the limit is 8 MiB).",
      args.content.len()
    )));
  }
  let old = match &target.meta {
    Some(_) => Some(read_for_change(&target)?),
    None => None,
  };
  let keep_crlf =
    old.as_deref().is_some_and(uses_crlf) && !args.content.contains("\r\n");
  let new = if keep_crlf {
    lf_to_crlf(&args.content)
  } else {
    args.content
  };
  Ok(Change::new(target, old, new.into_bytes(), None))
}

fn plan_edit(sb: &Sandbox, args: EditArgs) -> Result<Change, ToolError> {
  let edit = Edit {
    old_text: args.old_text,
    new_text: args.new_text,
    replace_all: args.replace_all,
  };
  plan_edits(sb, &args.path, vec![edit])
}

fn plan_multi_edit(
  sb: &Sandbox,
  args: MultiEditArgs,
) -> Result<Change, ToolError> {
  if args.edits.is_empty() {
    return Err(ToolError::new(
      "edits is empty; give at least one replacement.",
    ));
  }
  plan_edits(sb, &args.path, args.edits)
}

fn plan_edits(
  sb: &Sandbox,
  path: &str,
  edits: Vec<Edit>,
) -> Result<Change, ToolError> {
  let target = sb.resolve(path, Intent::Write)?;
  if target.meta.is_none() {
    return Err(ToolError::new(format!(
      "`{}` does not exist. Use write_file to create a new file.",
      target.rel
    )));
  }
  let old = read_for_change(&target)?;
  let new = apply_edits(&old, &edits, &target.rel)?;
  Ok(Change::new(target, Some(old), new, Some(edits)))
}

/// Applies `edits` in order, each to the result of the one before; any
/// that does not apply fails them all (the error says which one).
pub(crate) fn apply_edits(
  content: &[u8],
  edits: &[Edit],
  rel: &str,
) -> Result<Vec<u8>, ToolError> {
  let mut now = content.to_vec();
  for (i, e) in edits.iter().enumerate() {
    now = apply_edit(&now, &e.old_text, &e.new_text, e.replace_all, rel)
      .map_err(|err| {
        if edits.len() == 1 {
          err
        } else {
          ToolError::new(format!(
            "Edit {} of {}: {err} None of the edits was applied; `{rel}` is \
             unchanged.",
            i + 1,
            edits.len()
          ))
        }
      })?;
  }
  Ok(now)
}

/// Replaces the single occurrence of `old_text` in `content` (every one
/// with `all`). When the file uses CRLF and `old_text` has bare LFs, both
/// texts are matched and inserted with CRLF.
pub(crate) fn apply_edit(
  content: &[u8],
  old_text: &str,
  new_text: &str,
  all: bool,
  rel: &str,
) -> Result<Vec<u8>, ToolError> {
  if old_text.is_empty() {
    return Err(ToolError::new(
      "old_text is empty. Give the exact text to replace, or use write_file \
       to create a file.",
    ));
  }
  if old_text == new_text {
    return Err(ToolError::new(
      "old_text and new_text are identical; there is nothing to change.",
    ));
  }
  let text = std::str::from_utf8(content).map_err(|_| {
    ToolError::new(format!(
      "`{rel}` is not valid UTF-8, so edit_file cannot change it safely."
    ))
  })?;
  let mut find = Cow::Borrowed(old_text);
  let mut replace = Cow::Borrowed(new_text);
  let mut count = text.matches(old_text).count();
  if count == 0 && text.contains("\r\n") && !old_text.contains('\r') {
    let crlf = lf_to_crlf(old_text);
    let crlf_count = text.matches(crlf.as_str()).count();
    if crlf_count > 0 {
      count = crlf_count;
      find = Cow::Owned(crlf);
      replace = Cow::Owned(lf_to_crlf(new_text));
    }
  }
  match count {
    0 => Err(not_found(text, old_text, rel)),
    _ if all => Ok(text.replace(find.as_ref(), &replace).into_bytes()),
    1 => Ok(text.replacen(find.as_ref(), &replace, 1).into_bytes()),
    n => {
      let lines: Vec<String> = text
        .match_indices(find.as_ref())
        .take(10)
        .map(|(i, _)| line_number(text, i).to_string())
        .collect();
      Err(ToolError::new(format!(
        "old_text occurs {n} times in `{rel}` (starting at lines {}). It \
         must match exactly once: include more of the surrounding lines, \
         or set replace_all to change every occurrence.",
        lines.join(", ")
      )))
    }
  }
}

fn line_number(text: &str, byte: usize) -> usize {
  text[..byte].matches('\n').count() + 1
}

fn not_found(text: &str, old_text: &str, rel: &str) -> ToolError {
  let mut message = format!(
    "old_text was not found in `{rel}`. It must match the file exactly, \
     including whitespace, indentation and line breaks."
  );
  let first = old_text.lines().map(str::trim).find(|l| !l.is_empty());
  if let Some(first) = first {
    let hits: Vec<String> = text
      .lines()
      .enumerate()
      .filter(|(_, l)| l.trim() == first)
      .take(5)
      .map(|(i, _)| (i + 1).to_string())
      .collect();
    if !hits.is_empty() {
      message.push_str(&format!(
        " Its first line appears, apart from surrounding whitespace, at \
         line {}; compare the indentation and the following lines.",
        hits.join(", ")
      ));
    }
  }
  message.push_str(" Read the file again to get its current text.");
  ToolError::new(message)
}

impl Change {
  fn new(
    target: Resolved,
    old: Option<Vec<u8>>,
    new: Vec<u8>,
    edits: Option<Vec<Edit>>,
  ) -> Change {
    // Diff without CRs so CRLF files do not show `^M` everywhere.
    let old_text = old
      .as_deref()
      .map(|b| String::from_utf8_lossy(b).replace("\r\n", "\n"))
      .unwrap_or_default();
    let new_text = String::from_utf8_lossy(&new).replace("\r\n", "\n");
    let diff = TextDiff::configure()
      .timeout(Duration::from_secs(2))
      .diff_lines(old_text.as_str(), new_text.as_str());
    let mut added = 0;
    let mut removed = 0;
    for change in diff.iter_all_changes() {
      match change.tag() {
        ChangeTag::Insert => added += 1,
        ChangeTag::Delete => removed += 1,
        ChangeTag::Equal => {}
      }
    }
    let old_name = match old {
      Some(_) => format!("a/{}", target.rel),
      None => "/dev/null".to_string(),
    };
    let new_name = format!("b/{}", target.rel);
    let diff = diff
      .unified_diff()
      .context_radius(3)
      .header(&old_name, &new_name)
      .to_string();
    Change {
      abs: target.abs,
      rel: target.rel,
      old,
      new,
      edits,
      diff,
      added,
      removed,
    }
  }
}

/// The permission target of a canonical path.
fn target(sb: &Sandbox, class: Class, abs: &Path, rule: bool) -> Target {
  Target {
    class,
    located: sb.located(abs),
    rule,
  }
}

/// A move counts as changing its source and writing its destination,
/// and, when it replaces a file, as deleting that one; a folder's move
/// counts for everything in it too.
fn move_targets(sb: &Sandbox, m: &Relocation) -> Vec<Target> {
  let mut out = vec![
    target(sb, Class::Edit, &m.from, true),
    target(sb, Class::Write, &m.to, true),
  ];
  if m.replaced.is_some() {
    out.push(target(sb, Class::Delete, &m.to, true));
  }
  for e in &m.entries {
    out.push(target(sb, Class::Edit, &m.from.join(e), false));
    out.push(target(sb, Class::Write, &m.to.join(e), false));
  }
  out
}

/// What `create_dir` does: `Err` with the result when the folder is
/// there already (nothing to approve).
fn plan_create_dir(
  sb: &Sandbox,
  path: &str,
) -> Result<Result<NewDir, String>, ToolError> {
  let target = sb.resolve(path, Intent::Entry)?;
  match &target.meta {
    Some(m) if m.is_dir() => {
      Ok(Err(format!("The folder `{}` already exists.", target.rel)))
    }
    Some(_) => Err(ToolError::new(format!(
      "`{}` exists and is not a folder.",
      target.rel
    ))),
    None => Ok(Ok(NewDir {
      abs: target.abs,
      rel: target.rel,
    })),
  }
}

fn plan_delete(sb: &Sandbox, path: &str) -> Result<Removal, ToolError> {
  let target = sb.resolve(path, Intent::Entry)?;
  let Some(meta) = &target.meta else {
    return Err(ToolError::new(format!(
      "`{}` does not exist (relative to the project folder).",
      target.rel
    )));
  };
  if meta.is_dir() {
    let empty = fs::read_dir(&target.abs)
      .map(|mut d| d.next().is_none())
      .map_err(|e| {
        ToolError::new(format!("Cannot read `{}`: {e}", target.rel))
      })?;
    if !empty {
      return Err(ToolError::new(format!(
        "`{}` is a folder with files in it. delete_file deletes files and \
         empty folders only; delete the files in it first.",
        target.rel
      )));
    }
    return Ok(Removal {
      abs: target.abs,
      rel: target.rel,
      old: None,
      diff: String::new(),
      lines: 0,
      binary: false,
    });
  }
  let old = read_entry(&target.abs, &target.rel)?;
  let binary = looks_binary(&old);
  let (diff, lines) = if binary {
    (
      format!(
        "Binary file ({}), not shown\n",
        crate::attach::size_label(old.len() as u64)
      ),
      0,
    )
  } else {
    removal_diff(&target.rel, &old)
  };
  Ok(Removal {
    abs: target.abs,
    rel: target.rel,
    old: Some(old),
    diff,
    lines,
    binary,
  })
}

/// Reads a file that is about to be deleted or moved: any content, at
/// most [`ENTRY_LIMIT`] bytes, a regular file and no link.
pub(crate) fn read_entry(abs: &Path, rel: &str) -> Result<Vec<u8>, ToolError> {
  let io_error =
    |e: io::Error| ToolError::new(format!("Cannot read `{rel}`: {e}"));
  let mut file = open_for_read(abs).map_err(io_error)?;
  let len = file.metadata().map_err(io_error)?.len();
  if len > ENTRY_LIMIT {
    return Err(ToolError::new(format!(
      "`{rel}` is too large ({}; the limit is {}): chook could not keep it \
       to undo the change. Ask the user to do this themselves.",
      crate::attach::size_label(len),
      crate::attach::size_label(ENTRY_LIMIT)
    )));
  }
  let mut bytes = Vec::new();
  file.read_to_end(&mut bytes).map_err(io_error)?;
  Ok(bytes)
}

/// The removed lines of a deleted file, the first [`REMOVED_PREVIEW`] of
/// them, as a diff; and how many lines it had.
fn removal_diff(rel: &str, bytes: &[u8]) -> (String, usize) {
  let text = String::from_utf8_lossy(bytes).replace("\r\n", "\n");
  let lines: Vec<&str> = text.lines().collect();
  let n = lines.len();
  let mut out = format!("--- a/{rel}\n+++ /dev/null\n@@ -1,{n} +0,0 @@\n");
  for line in lines.iter().take(REMOVED_PREVIEW) {
    out.push('-');
    out.push_str(line);
    out.push('\n');
  }
  if n > REMOVED_PREVIEW {
    out.push_str(&format!("… {} more lines not shown\n", n - REMOVED_PREVIEW));
  }
  (out, n)
}

fn plan_move(sb: &Sandbox, args: MoveArgs) -> Result<Relocation, ToolError> {
  let from = sb.resolve(&args.from, Intent::Entry)?;
  let Some(from_meta) = &from.meta else {
    return Err(ToolError::new(format!(
      "`{}` does not exist (relative to the project folder).",
      from.rel
    )));
  };
  let to = sb.resolve(&args.to, Intent::Entry)?;
  if to.abs == from.abs {
    return Err(ToolError::new(format!(
      "`{}` and `{}` are the same file; nothing to move.",
      from.rel, to.rel
    )));
  }
  let dir = from_meta.is_dir();
  if dir && to.abs.starts_with(&from.abs) {
    return Err(ToolError::new(format!(
      "`{}` is inside `{}`; a folder cannot be moved into itself.",
      to.rel, from.rel
    )));
  }
  let replaced = match &to.meta {
    None => None,
    Some(m) if m.is_dir() => {
      return Err(ToolError::new(format!(
        "`{}` is a folder. Give the full new path, e.g. `{}/{}`; \
         move_file never replaces a folder.",
        to.rel,
        to.rel,
        from.abs.file_name().unwrap_or_default().to_string_lossy()
      )));
    }
    Some(_) if !args.overwrite => {
      return Err(ToolError::new(format!(
        "`{}` already exists. Set overwrite to true to replace it, or pick \
         another name.",
        to.rel
      )));
    }
    Some(_) if dir => {
      return Err(ToolError::new(format!(
        "`{}` is a file; a folder cannot replace it.",
        to.rel
      )));
    }
    Some(_) => Some(read_entry(&to.abs, &to.rel)?),
  };
  let (entries, content) = if dir {
    (folder_entries(sb, &from.abs, &from.rel)?, None)
  } else {
    (Vec::new(), Some(read_entry(&from.abs, &from.rel)?))
  };
  let mut diff = if dir {
    format!(
      "rename from {}/ ({})\nrename to {}/\n",
      from.rel,
      entries_label(entries.len()),
      to.rel
    )
  } else {
    format!("rename from {}\nrename to {}\n", from.rel, to.rel)
  };
  if let Some(old) = &replaced {
    if looks_binary(old) {
      diff.push_str(&format!(
        "replaces {}: binary file ({}), not shown\n",
        to.rel,
        crate::attach::size_label(old.len() as u64)
      ));
    } else {
      let (removed, _) = removal_diff(&to.rel, old);
      diff.push_str(&removed);
    }
  }
  Ok(Relocation {
    from: from.abs,
    from_rel: from.rel,
    to: to.abs,
    to_rel: to.rel,
    entries,
    dir,
    replaced,
    content,
    diff,
  })
}

/// Everything below a folder about to be moved, relative to it: files
/// and folders only (no links), nothing secret, no `.git`, nothing of
/// chook's own, at most [`MOVE_DIR_LIMIT`] of them.
pub(crate) fn folder_entries(
  sb: &Sandbox,
  abs: &Path,
  rel: &str,
) -> Result<Vec<PathBuf>, ToolError> {
  let mut out = Vec::new();
  let mut stack = vec![abs.to_path_buf()];
  while let Some(dir) = stack.pop() {
    let read = fs::read_dir(&dir)
      .map_err(|e| ToolError::new(format!("Cannot read `{rel}`: {e}")))?;
    let mut names: Vec<_> = read.flatten().collect();
    names.sort_by_key(|e| e.file_name());
    for e in names {
      let path = e.path();
      let below = path.strip_prefix(abs).unwrap_or(&path).to_path_buf();
      let shown = format!("{rel}/{}", slashed_rel(&below));
      let kind = e.file_type().map_err(|err| {
        ToolError::new(format!("Cannot read `{shown}`: {err}"))
      })?;
      if e.file_name().eq_ignore_ascii_case(".git") {
        return Err(ToolError::new(format!(
          "`{rel}` holds a git repository (`{shown}`); chook does not move \
           git's files."
        )));
      }
      if !sb.secrets_allowed() && is_secret(&shown) {
        return Err(ToolError::new(format!(
          "`{rel}` holds `{shown}`, which looks like a file with secrets; \
           chook does not move it. Ask the user to move the folder."
        )));
      }
      if sb.is_protected(&path) {
        return Err(ToolError::new(format!(
          "`{rel}` holds chook's own settings or data; it cannot be moved."
        )));
      }
      if kind.is_dir() {
        stack.push(path);
      } else if !kind.is_file() {
        return Err(ToolError::new(format!(
          "`{shown}` is a symbolic link or another special file; move_file \
           moves folders of files and folders only."
        )));
      }
      out.push(below);
      if out.len() > MOVE_DIR_LIMIT {
        return Err(ToolError::new(format!(
          "`{rel}` has more than {MOVE_DIR_LIMIT} files and folders; \
           move_file moves smaller folders only. Ask the user to move it."
        )));
      }
    }
  }
  out.sort();
  Ok(out)
}

fn slashed_rel(p: &Path) -> String {
  p.components()
    .map(|c| c.as_os_str().to_string_lossy().into_owned())
    .collect::<Vec<_>>()
    .join("/")
}

// The explicit path keeps this working when tests/landlock.rs includes
// this file with #[path].
#[cfg(test)]
#[path = "tools/tests.rs"]
mod tests;
