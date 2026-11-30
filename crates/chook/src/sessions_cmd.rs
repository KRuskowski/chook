//! `chook sessions ...`: the saved conversations from the shell. `list`
//! shows them, `rm ID` deletes one with everything that belongs to it:
//! its archive, its documents, its passages in the conversation history
//! and its checkpoints (see docs/context.md).

use std::ffi::OsString;
use std::process::ExitCode;

use anyhow::{Context as _, Result, bail};
use chook_core::store::Store;
use clap::{Parser, Subcommand};

/// The first argument of the command.
pub const ARG: &str = "sessions";

#[derive(Debug, Parser)]
#[command(
  name = "chook sessions",
  about = "The saved conversations: list them, delete one with its \
           archive, documents, history and checkpoints"
)]
struct SessionsArgs {
  #[command(subcommand)]
  command: SessionsCommand,
}

#[derive(Debug, Subcommand)]
enum SessionsCommand {
  /// List the saved conversations, the newest first.
  #[command(alias = "ls")]
  List {
    /// As JSON, for other programs.
    #[arg(long)]
    json: bool,
  },
  /// Delete a saved conversation with its archive, its documents, its
  /// passages in the conversation history and its checkpoints (asks
  /// first).
  #[command(alias = "remove")]
  Rm {
    /// The conversation's ID (see `chook sessions list`).
    id: String,
    /// Do not ask.
    #[arg(short, long)]
    yes: bool,
  },
}

/// True when the command line asks for `chook sessions`: `sessions`
/// followed by one of its commands or an option (`chook sessions of the
/// week?` is still a question).
pub fn wanted(args: &[OsString]) -> bool {
  const COMMANDS: [&str; 5] = ["list", "ls", "rm", "remove", "help"];
  args.get(1).is_some_and(|a| a == ARG)
    && args.get(2).is_some_and(|a| {
      let a = a.to_string_lossy();
      a.starts_with('-') || COMMANDS.contains(&a.as_ref())
    })
}

/// `chook sessions ...`; `args` are the arguments after `sessions`.
pub fn main(args: Vec<OsString>) -> ExitCode {
  let mut all = vec![OsString::from("chook sessions")];
  all.extend(args);
  let parsed = match SessionsArgs::try_parse_from(all) {
    Ok(a) => a,
    Err(e) => e.exit(),
  };
  match run(parsed.command, &|q| crate::approval::confirm(q)) {
    Ok(text) => {
      print!("{text}");
      ExitCode::SUCCESS
    }
    Err(e) => {
      eprintln!("error: {e:#}");
      ExitCode::FAILURE
    }
  }
}

/// What `rm` deleted, as a line.
pub fn deleted_line(d: &chook_protocol::SessionDeleted) -> String {
  let mut with = Vec::new();
  if d.archive {
    with.push("its archive");
  }
  if d.documents {
    with.push("its documents");
  }
  if d.history {
    with.push("its passages in the conversation history");
  }
  if d.checkpoints {
    with.push("its checkpoints");
  }
  let tail = match with.as_slice() {
    [] => String::new(),
    [one] => format!(" with {one}"),
    [rest @ .., last] => format!(" with {} and {last}", rest.join(", ")),
  };
  format!("deleted \"{}\" ({}){tail}", d.title, d.id)
}

fn run(
  command: SessionsCommand,
  confirm: &dyn Fn(&str) -> Option<bool>,
) -> Result<String> {
  let store = Store::open().context("this system has no data folder")?;
  match command {
    SessionsCommand::List { json } => {
      let list = store.list()?;
      if json {
        let items: Vec<serde_json::Value> = list
          .iter()
          .map(|s| {
            serde_json::json!({
              "id": s.id,
              "title": s.title,
              "updated": s.updated.to_rfc3339(),
              "model": s.model,
              "provider": s.provider,
              "messages": s.messages,
              "root": s.root,
            })
          })
          .collect();
        return Ok(serde_json::to_string_pretty(&items)? + "\n");
      }
      if list.is_empty() {
        return Ok("no saved conversations yet\n".into());
      }
      let now = chrono::Local::now();
      Ok(
        list
          .iter()
          .map(|s| format!("{}  {}  {}\n", s.id, s.title, s.details(now)))
          .collect(),
      )
    }
    SessionsCommand::Rm { id, yes } => {
      let conv = store.load(&id)?;
      if !yes {
        let question = format!(
          "delete \"{}\" ({id}) with its archive, documents, history and \
           checkpoints? [y/N]: ",
          conv.title()
        );
        match confirm(&question) {
          None => bail!("there is no terminal to ask on; --yes deletes it"),
          Some(false) => return Ok(format!("kept {id}\n")),
          Some(true) => {}
        }
      }
      let d = store.delete(&id)?;
      Ok(
        deleted_line(&chook_protocol::SessionDeleted {
          id,
          title: d.title,
          archive: d.archive,
          documents: d.documents,
          history: d.history,
          checkpoints: d.checkpoints,
        }) + "\n",
      )
    }
  }
}
