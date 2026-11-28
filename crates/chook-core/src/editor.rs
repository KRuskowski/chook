//! Ctrl+G in the chat: edit the current input in the user's own editor.
//!
//! The editor is `$VISUAL`, else `$EDITOR`, else `vi` (`notepad` on
//! Windows). The value may carry arguments (`code --wait`), so it runs
//! through the shell, with the file name passed as a separate argument on
//! Unix so that no quoting can break it.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{Context, Result, bail};

/// The editor command line the user configured.
pub fn editor() -> String {
  ["VISUAL", "EDITOR"]
    .iter()
    .filter_map(std::env::var_os)
    .map(|v| v.to_string_lossy().trim().to_string())
    .find(|v| !v.is_empty())
    .unwrap_or_else(|| if cfg!(windows) { "notepad" } else { "vi" }.to_string())
}

/// The command that opens `path` in `editor`.
#[cfg(unix)]
pub fn command(editor: &str, path: &Path) -> Command {
  let mut cmd = Command::new("sh");
  cmd
    .arg("-c")
    .arg(format!("{editor} \"$1\""))
    .arg("sh")
    .arg(path);
  cmd
}

/// The command that opens `path` in `editor`.
#[cfg(windows)]
pub fn command(editor: &str, path: &Path) -> Command {
  use std::os::windows::process::CommandExt;
  let mut cmd = Command::new("cmd");
  cmd.raw_arg(cmd_arguments(editor, path));
  cmd
}

/// The arguments of `cmd.exe` that open `path` in `editor`. The whole
/// command line is wrapped in one more pair of quotes for `/S`, which
/// makes cmd remove exactly those: without it, cmd strips the first and
/// the last quote of `"C:\Program Files\Git\usr\bin\nano.exe" "file"`
/// and finds no program. Temporary file names never contain quotes, so
/// plain quoting is safe.
#[cfg_attr(not(windows), allow(dead_code))]
fn cmd_arguments(editor: &str, path: &Path) -> String {
  format!("/S /C \"{editor} \"{}\"\"", path.display())
}

/// What came back from the editor.
#[derive(Debug, PartialEq, Eq)]
pub enum Edited {
  /// The new text, without trailing line breaks.
  Text(String),
  /// The input stays as it was; the text says why.
  Kept(String),
}

/// Writes `text` to a temporary `chook-prompt-*.md` file, opens it in
/// `editor` and returns what was saved. The file is removed afterwards.
pub fn edit(editor: &str, text: &str) -> Result<Edited> {
  edit_with(editor, text, |_| Ok(()))
}

/// Like [`edit`], with `configure` setting up the editor's command (its
/// terminal, its process group) before it starts.
pub fn edit_with(
  editor: &str,
  text: &str,
  configure: impl FnOnce(&mut Command) -> std::io::Result<()>,
) -> Result<Edited> {
  let path = temp_file(text)?;
  let mut cmd = command(editor, &path);
  let status = configure(&mut cmd).and_then(|_| cmd.status());
  let saved = fs::read_to_string(&path);
  let _ = fs::remove_file(&path);
  let status =
    status.with_context(|| format!("cannot start the editor `{editor}`"))?;
  if !status.success() {
    return Ok(Edited::Kept(format!(
      "the editor exited with {status}; your input is unchanged"
    )));
  }
  let saved = saved.context("cannot read the edited text back")?;
  let saved = saved.trim_end_matches(['\n', '\r']);
  if saved.trim().is_empty() {
    return Ok(Edited::Kept(
      "the file was left empty; your input is unchanged".to_string(),
    ));
  }
  Ok(Edited::Text(saved.to_string()))
}

fn temp_file(text: &str) -> Result<PathBuf> {
  let dir = std::env::temp_dir();
  let stamp = std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .map(|d| d.subsec_nanos())
    .unwrap_or(0);
  for n in 0..100 {
    let path = dir.join(format!(
      "chook-prompt-{}-{stamp}-{n}.md",
      std::process::id()
    ));
    let file = OpenOptions::new().write(true).create_new(true).open(&path);
    match file {
      Ok(mut file) => {
        let mut body = text.to_string();
        if !body.is_empty() && !body.ends_with('\n') {
          body.push('\n');
        }
        file
          .write_all(body.as_bytes())
          .with_context(|| format!("cannot write {}", path.display()))?;
        return Ok(path);
      }
      Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
      Err(e) => {
        return Err(e)
          .with_context(|| format!("cannot create {}", path.display()));
      }
    }
  }
  bail!("cannot create a temporary file in {}", dir.display())
}

#[cfg(all(test, unix))]
mod tests {
  use super::*;

  #[test]
  fn path_is_passed_as_its_own_argument() {
    let path = Path::new("/tmp/a dir/it's \"here\".md");
    let cmd = command("code --wait", path);
    assert_eq!(cmd.get_program(), "sh");
    let args: Vec<_> = cmd.get_args().collect();
    assert_eq!(
      args,
      [
        "-c",
        "code --wait \"$1\"",
        "sh",
        "/tmp/a dir/it's \"here\".md"
      ]
    );
  }

  #[test]
  fn editor_with_arguments_edits_a_path_with_spaces() {
    let dir = tempfile::tempdir().unwrap();
    let script = dir.path().join("my editor.sh");
    fs::write(&script, "#!/bin/sh\nprintf '%s\\n' \"$1\" >> \"$2\"\n").unwrap();
    let editor = format!("sh '{}' 'added line'", script.display());
    let got = edit(&editor, "first\nsecond").unwrap();
    assert_eq!(got, Edited::Text("first\nsecond\nadded line".into()));
  }

  #[test]
  fn emptied_file_or_failing_editor_keeps_the_input() {
    let got = edit("truncate -s 0", "keep me").unwrap();
    assert!(matches!(got, Edited::Kept(m) if m.contains("left empty")));
    let got = edit("false", "keep me").unwrap();
    assert!(matches!(got, Edited::Kept(m) if m.contains("exited with")));
  }
}

#[cfg(test)]
mod cmd_tests {
  use std::path::Path;

  use super::cmd_arguments;

  #[test]
  fn a_quoted_editor_path_keeps_its_quotes_for_cmd() {
    let path = Path::new(r"D:\t\p.md");
    assert_eq!(
      cmd_arguments(r#""C:\Program Files\Git\usr\bin\nano.exe""#, path),
      concat!(
        r#"/S /C ""C:\Program Files\Git\usr\bin\nano.exe" "#,
        r#""D:\t\p.md"""#
      )
    );
    assert_eq!(
      cmd_arguments("code --wait", path),
      r#"/S /C "code --wait "D:\t\p.md"""#
    );
  }

  /// cmd with `/S` removes the first and the last quote of what follows
  /// `/C`, and nothing else: what is left is the command line as typed.
  #[test]
  fn cmd_gets_back_the_command_line_as_typed() {
    let editor = r#""C:\Program Files\Notepad++\notepad++.exe" -multiInst"#;
    let path = Path::new(r"C:\Users\me\AppData\Local\Temp\p.md");
    let args = cmd_arguments(editor, path);
    let line = args.strip_prefix("/S /C ").unwrap();
    let inner = &line[1..line.len() - 1];
    assert_eq!(inner, format!("{editor} \"{}\"", path.display()));
  }

  /// An editor in a folder with spaces, quoted as Windows users write it.
  #[cfg(windows)]
  #[test]
  fn a_quoted_editor_in_a_folder_with_spaces_runs() {
    let dir = tempfile::tempdir().unwrap();
    let folder = dir.path().join("my editors");
    std::fs::create_dir(&folder).unwrap();
    let script = folder.join("add line.cmd");
    std::fs::write(&script, "@echo added line>> %1\r\n").unwrap();
    let editor = format!("\"{}\"", script.display());
    let got = super::edit(&editor, "first").unwrap();
    assert_eq!(got, super::Edited::Text("first\nadded line".into()));
  }
}
