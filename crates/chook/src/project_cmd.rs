//! `chook project ...`: the user's project definitions (see
//! `chook_core::projects` and docs/projects.md), and the folders of a
//! session from the command line (`-P`, `--root`, `--add-dir`) or from a
//! restart.

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Context, Result, bail};
use chook_core::projects::{
  self, Addition, FolderAccess, Folders, Guard, Project, Via,
};
use clap::{Parser, Subcommand};

use crate::Cli;

/// The first argument of the command.
pub const ARG: &str = "project";

#[derive(Debug, Parser)]
#[command(
  name = "chook project",
  about = "Projects made of several folders, kept in chook's config folder \
           (see docs/projects.md); open one with chook -P NAME"
)]
struct ProjectArgs {
  #[command(subcommand)]
  command: ProjectCommand,
}

#[derive(Debug, Subcommand)]
enum ProjectCommand {
  /// Make a project of one or more folders.
  New {
    name: String,
    /// Folders the model may read and change.
    #[arg(value_name = "DIR", required_unless_present = "read_only")]
    dirs: Vec<PathBuf>,
    /// A folder the model may only read (repeatable).
    #[arg(long, value_name = "DIR")]
    read_only: Vec<PathBuf>,
  },
  /// Add a folder to a project.
  Add {
    name: String,
    #[arg(value_name = "DIR")]
    dir: PathBuf,
    /// The model may only read the folder.
    #[arg(long)]
    read_only: bool,
    /// What the model calls the folder (default: its own name).
    #[arg(long = "name", value_name = "FOLDER")]
    folder_name: Option<String>,
  },
  /// Remove a folder (by its name or path) from a project.
  #[command(alias = "remove")]
  Rm {
    name: String,
    #[arg(value_name = "DIR")]
    dir: String,
  },
  /// List the projects and their folders.
  #[command(alias = "ls")]
  List {
    /// As JSON, for other programs.
    #[arg(long)]
    json: bool,
  },
}

/// True when the command line asks for `chook project`: `project`
/// followed by one of its commands or an option (`chook project status
/// of the api?` is still a question).
pub fn wanted(args: &[std::ffi::OsString]) -> bool {
  const COMMANDS: [&str; 7] =
    ["new", "add", "rm", "remove", "list", "ls", "help"];
  args.get(1).is_some_and(|a| a == ARG)
    && args.get(2).is_some_and(|a| {
      let a = a.to_string_lossy();
      a.starts_with('-') || COMMANDS.contains(&a.as_ref())
    })
}

/// `chook project ...`; `args` are the arguments after `project`.
pub fn main(args: Vec<std::ffi::OsString>) -> ExitCode {
  let mut all = vec![std::ffi::OsString::from("chook project")];
  all.extend(args);
  let parsed = match ProjectArgs::try_parse_from(all) {
    Ok(a) => a,
    Err(e) => e.exit(),
  };
  match run(parsed.command) {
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

fn dir() -> Result<PathBuf> {
  projects::projects_dir().context("this system has no config folder")
}

fn run(command: ProjectCommand) -> Result<String> {
  let guard = Guard::system();
  match command {
    ProjectCommand::New {
      name,
      dirs,
      read_only,
    } => {
      let folders: Vec<_> = dirs
        .into_iter()
        .map(|d| (d, FolderAccess::Write))
        .chain(read_only.into_iter().map(|d| (d, FolderAccess::Read)))
        .collect();
      let (p, notes) = projects::create(&dir()?, &name, &folders, &guard)?;
      Ok(format!(
        "{}made project {} ({})\n{}open it with: chook -P {}\n",
        lines(&notes),
        p.name,
        crate::config::tilde(&p.file),
        describe(&p),
        p.name
      ))
    }
    ProjectCommand::Add {
      name,
      dir: path,
      read_only,
      folder_name,
    } => {
      let access = if read_only {
        FolderAccess::Read
      } else {
        FolderAccess::Write
      };
      let (p, notes) = projects::add(
        &dir()?,
        &name,
        &path,
        access,
        folder_name.as_deref(),
        &guard,
      )?;
      Ok(format!(
        "{}project {} now has these folders:\n{}",
        lines(&notes),
        p.name,
        describe(&p)
      ))
    }
    ProjectCommand::Rm { name, dir: which } => {
      let p = projects::remove(&dir()?, &name, &which)?;
      Ok(format!(
        "project {} now has these folders:\n{}",
        p.name,
        describe(&p)
      ))
    }
    ProjectCommand::List { json } => {
      let list = projects::list(&dir()?)?;
      if json {
        let value: Vec<serde_json::Value> = list
          .iter()
          .map(|p| {
            serde_json::json!({
              "name": p.name,
              "file": p.file,
              "folders": chook_core::engine::folder_infos(&p.folders),
              "model": p.model,
              "mode": p.mode.map(|m| m.name()),
            })
          })
          .collect();
        return Ok(serde_json::to_string_pretty(&value)? + "\n");
      }
      if list.is_empty() {
        return Ok(
          "no projects yet; make one with: chook project new NAME DIR...\n"
            .into(),
        );
      }
      Ok(
        list
          .iter()
          .map(|p| format!("{}\n{}", p.name, describe(p)))
          .collect::<Vec<_>>()
          .join("\n"),
      )
    }
  }
}

/// `notes`, one per line.
fn lines(notes: &[String]) -> String {
  notes.iter().map(|n| format!("{n}\n")).collect()
}

/// The folders of a project, one per line.
fn describe(p: &Project) -> String {
  let width = p
    .folders
    .list
    .iter()
    .map(|f| f.name.len())
    .max()
    .unwrap_or(0);
  let mut out = String::new();
  for f in &p.folders.list {
    out.push_str(&format!(
      "  {:<width$}  {}  {}\n",
      f.name,
      f.access.short(),
      crate::config::tilde(&f.path)
    ));
  }
  out
}

/// The folders of a session and the project definition it opened.
pub struct SessionFolders {
  /// Checked, canonical; the first is the root.
  pub folders: Folders,
  pub project: Option<Project>,
  /// The conversation a restart goes on with.
  pub resume: Option<String>,
  /// This session was restarted with other folders.
  pub restarted: bool,
  /// The mode the session had before a restart: it keeps it.
  pub mode: Option<chook_core::permissions::Mode>,
  /// What the session changed of its commands' sandbox before a
  /// restart: it keeps it too.
  pub run: Option<chook_core::run::SessionRun>,
  /// What to tell about the folders at the start: one given that the
  /// others reach already or that took others' place, or why a restart
  /// goes on with other folders than it asked for.
  pub notes: Vec<String>,
}

/// The folders of the session the command line asks for: a restart's,
/// the named project's (`-P`), or the root (`--root`, else the current
/// folder); and the folders added with `--add-dir`.
pub fn resolve(cli: &Cli) -> Result<SessionFolders> {
  let guard = Guard::system();
  let restart = chook_core::relaunch::restart_state().transpose()?;
  let mode = restart
    .as_ref()
    .and_then(|r| r.mode.as_deref())
    .and_then(|m| crate::settings::parse_mode(m).ok());
  let run = restart.as_ref().and_then(|r| r.run.clone());
  let mut notes = Vec::new();
  if let Some(r) = &restart {
    match r.checked(&guard) {
      Ok(Some(folders)) => {
        let project = folders
          .project
          .as_ref()
          .and_then(|name| projects::load(&dir().ok()?, name).ok());
        return Ok(SessionFolders {
          folders,
          project,
          resume: r.resume.clone(),
          restarted: true,
          mode,
          run,
          notes: r.notices.clone(),
        });
      }
      Ok(None) => notes.extend(r.notices.iter().cloned()),
      // Changed on the disk since the session asked (the terminal's
      // launcher checks them before): the conversation goes on with the
      // folders of the command line, and says why.
      Err(e) => notes.push(format!(
        "the folders cannot be used ({e:#}); going on with those of the \
         command line"
      )),
    }
  }
  // A helper that reads some repositories of its project where they
  // are: its clones and those, as the supervisor named them.
  if let Some(folders) = projects::helper_folders().transpose()? {
    return Ok(SessionFolders {
      folders: folders.checked(&guard, true)?,
      project: None,
      resume: None,
      restarted: false,
      mode: None,
      run: None,
      notes: Vec::new(),
    });
  }
  let (resume, restarted) = match restart {
    Some(r) => (r.resume, true),
    None => (None, false),
  };
  let (mut folders, project) = match &cli.project {
    Some(name) => {
      let p = projects::load(&dir()?, name)?;
      (p.folders.clone(), Some(p))
    }
    None => (Folders::single(&cli.root_dir()?), None),
  };
  for (list, access) in [
    (&cli.add_dir, FolderAccess::Write),
    (&cli.add_dir_read_only, FolderAccess::Read),
  ] {
    for d in list {
      let path = std::path::absolute(d)
        .with_context(|| format!("cannot use {}", d.display()))?;
      // What may not be a folder at all says so first.
      guard.check(&path)?;
      match folders.adding(&path, access, None, Via::CommandLine)? {
        Addition::Changed {
          folders: next,
          notes: said,
        } => {
          folders = next;
          notes.extend(said);
        }
        Addition::Reachable(note) => notes.push(note),
      }
    }
  }
  if folders.list.is_empty() {
    bail!("the session has no folder");
  }
  let lenient = folders.project.is_none();
  let folders = folders.checked(&guard, lenient)?;
  Ok(SessionFolders {
    folders,
    project,
    resume,
    restarted,
    mode,
    run,
    notes,
  })
}

#[cfg(test)]
mod tests {
  use super::*;

  fn os(args: &[&str]) -> Vec<std::ffi::OsString> {
    args.iter().map(Into::into).collect()
  }

  #[test]
  fn project_is_a_command_only_with_one_of_its_commands() {
    assert!(wanted(&os(&["chook", "project", "list"])));
    assert!(wanted(&os(&["chook", "project", "new", "x", "/a"])));
    assert!(wanted(&os(&["chook", "project", "--help"])));
    assert!(!wanted(&os(&["chook", "project", "status", "of", "x?"])));
    assert!(!wanted(&os(&["chook", "project"])));
    assert!(!wanted(&os(&["chook", "-P", "project"])));
  }

  #[test]
  fn project_commands_parse() {
    let p = ProjectArgs::try_parse_from([
      "chook project",
      "add",
      "stack",
      "/x/notes",
      "--read-only",
      "--name",
      "n",
    ])
    .unwrap();
    match p.command {
      ProjectCommand::Add {
        read_only,
        folder_name,
        ..
      } => {
        assert!(read_only);
        assert_eq!(folder_name.as_deref(), Some("n"));
      }
      other => panic!("{other:?}"),
    }
    assert!(
      ProjectArgs::try_parse_from(["chook project", "new", "x"]).is_err()
    );
    let p = ProjectArgs::try_parse_from([
      "chook project",
      "new",
      "x",
      "--read-only",
      "/n",
    ])
    .unwrap();
    assert!(matches!(
      p.command,
      ProjectCommand::New { ref dirs, ref read_only, .. }
        if dirs.is_empty() && read_only.len() == 1
    ));
  }
}
