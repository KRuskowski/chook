//! Starting up: the command line, finding the `chook` program, and the
//! list of recently opened project folders (the app's only file of its
//! own).

use std::ffi::{OsStr, OsString};
use std::path::{Path, PathBuf};

/// What the command line asks for.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Args {
  /// The project folder; none to choose one in the window.
  pub dir: Option<PathBuf>,
  /// The `chook` program to start.
  pub chook: Option<PathBuf>,
  /// Options passed on to `chook serve --stdio` (after `--`).
  pub serve_args: Vec<String>,
  pub help: bool,
  pub version: bool,
  /// No animations: nothing slides, fades or pecks.
  pub reduced_motion: bool,
}

pub const USAGE: &str = "\
chook-gui: the desktop app for chook

Usage: chook-gui [DIR] [--chook PATH] [-- SERVE-OPTIONS...]

  DIR            the project folder (default: choose one in the window)
  --chook PATH   the chook program (default: next to chook-gui, else PATH)
  --reduced-motion
                 no animations (also GLOOMY_REDUCED_MOTION=1)
  -- ...         options for `chook serve --stdio`, e.g. -- --mode ask
  -h, --help     this text
  -V, --version  the version
";

/// Parses the arguments after the program name.
pub fn parse_args(
  args: impl IntoIterator<Item = OsString>,
) -> Result<Args, String> {
  let mut out = Args::default();
  let mut it = args.into_iter();
  while let Some(arg) = it.next() {
    let s = arg.to_string_lossy();
    match s.as_ref() {
      "--" => {
        out.serve_args = it.map(|a| a.to_string_lossy().into_owned()).collect();
        break;
      }
      "-h" | "--help" => out.help = true,
      "-V" | "--version" => out.version = true,
      "--reduced-motion" => out.reduced_motion = true,
      "--chook" => {
        let path = it.next().ok_or("--chook needs a path")?;
        out.chook = Some(PathBuf::from(path));
      }
      _ if s.starts_with("--chook=") => {
        out.chook = Some(PathBuf::from(&s["--chook=".len()..]));
      }
      _ if s.starts_with('-') => return Err(format!("unknown option {s}")),
      _ if out.dir.is_none() => out.dir = Some(PathBuf::from(arg)),
      _ => return Err(format!("one folder only, not also {s}")),
    }
  }
  Ok(out)
}

/// The file name of the chook program on this system.
pub fn chook_file_name() -> &'static str {
  if cfg!(windows) { "chook.exe" } else { "chook" }
}

/// Finds the chook program: `chosen`, else next to this program
/// (`exe_dir`), else on `path` (the PATH variable). `is_file` says
/// whether a path is a program file (injected for tests).
pub fn locate_chook(
  chosen: Option<&Path>,
  exe_dir: Option<&Path>,
  path: Option<&OsStr>,
  is_file: impl Fn(&Path) -> bool,
) -> Option<PathBuf> {
  if let Some(c) = chosen {
    return is_file(c).then(|| c.to_path_buf());
  }
  let name = chook_file_name();
  let beside = exe_dir.map(|d| d.join(name));
  let on_path = path
    .into_iter()
    .flat_map(std::env::split_paths)
    .map(|d| d.join(name));
  beside.into_iter().chain(on_path).find(|p| is_file(p))
}

/// [`locate_chook`] for this process.
pub fn find_chook(chosen: Option<&Path>) -> Option<PathBuf> {
  let exe = std::env::current_exe().ok();
  let exe_dir = exe.as_deref().and_then(Path::parent);
  let path = std::env::var_os("PATH");
  locate_chook(chosen, exe_dir, path.as_deref(), Path::is_file)
}

/// How many recent folders are kept.
pub const RECENT_MAX: usize = 10;

/// `dir` moved to the front of `list`, without duplicates, at most
/// [`RECENT_MAX`] long.
pub fn remember(list: &[PathBuf], dir: &Path) -> Vec<PathBuf> {
  let mut out = vec![dir.to_path_buf()];
  out.extend(list.iter().filter(|p| p.as_path() != dir).cloned());
  out.truncate(RECENT_MAX);
  out
}

/// The file of recent folders: `<config dir>/chook-gui/recent`, one
/// folder per line. Not chook's own config folder: the app keeps out of
/// the engine's settings and keys.
pub fn recent_file() -> Option<PathBuf> {
  dirs::config_dir().map(|d| d.join("chook-gui").join("recent"))
}

/// Reads the recent folders; none when there is no file yet.
pub fn load_recent(file: &Path) -> Vec<PathBuf> {
  std::fs::read_to_string(file)
    .map(|text| {
      text
        .lines()
        .filter(|l| !l.trim().is_empty())
        .map(PathBuf::from)
        .take(RECENT_MAX)
        .collect()
    })
    .unwrap_or_default()
}

/// Writes the recent folders.
pub fn save_recent(file: &Path, list: &[PathBuf]) -> std::io::Result<()> {
  if let Some(dir) = file.parent() {
    std::fs::create_dir_all(dir)?;
  }
  let mut text = String::new();
  for p in list {
    text.push_str(&p.to_string_lossy());
    text.push('\n');
  }
  std::fs::write(file, text)
}

#[cfg(test)]
mod tests {
  use super::*;

  fn args(a: &[&str]) -> Result<Args, String> {
    parse_args(a.iter().map(OsString::from))
  }

  #[test]
  fn the_command_line_takes_a_folder_a_program_and_serve_options() {
    let a =
      args(&["proj", "--chook", "/opt/chook", "--", "--mode", "ask"]).unwrap();
    assert_eq!(a.dir, Some(PathBuf::from("proj")));
    assert_eq!(a.chook, Some(PathBuf::from("/opt/chook")));
    assert_eq!(a.serve_args, ["--mode", "ask"]);
    assert_eq!(args(&[]).unwrap(), Args::default());
    assert!(args(&["--help"]).unwrap().help);
    assert_eq!(
      args(&["--chook=/x"]).unwrap().chook,
      Some(PathBuf::from("/x"))
    );
    assert!(args(&["--bogus"]).is_err());
    assert!(args(&["a", "b"]).is_err());
    assert!(args(&["--chook"]).is_err());
    assert!(args(&["--reduced-motion", "p"]).unwrap().reduced_motion);
    assert!(!args(&["p"]).unwrap().reduced_motion);
  }

  #[test]
  fn chook_is_found_beside_the_app_before_the_path() {
    let name = chook_file_name();
    let beside = PathBuf::from("/app").join(name);
    let on_path = PathBuf::from("/usr/bin").join(name);
    let path = std::env::join_paths(["/nope", "/usr/bin"]).unwrap();
    let both = |p: &Path| p == beside || p == on_path;
    assert_eq!(
      locate_chook(None, Some(Path::new("/app")), Some(&path), both),
      Some(beside.clone())
    );
    let path_only = |p: &Path| p == on_path;
    assert_eq!(
      locate_chook(None, Some(Path::new("/app")), Some(&path), path_only),
      Some(on_path.clone())
    );
    assert_eq!(locate_chook(None, None, None, |_| true), None);
    // A chosen program must exist; nothing else is tried then.
    let chosen = Path::new("/my/chook");
    assert_eq!(
      locate_chook(Some(chosen), Some(Path::new("/app")), None, both),
      None
    );
    assert_eq!(
      locate_chook(Some(chosen), None, None, |_| true),
      Some(chosen.to_path_buf())
    );
  }

  #[test]
  fn recent_folders_move_to_the_front_without_duplicates() {
    let list: Vec<PathBuf> = (0..RECENT_MAX)
      .map(|i| PathBuf::from(format!("/p{i}")))
      .collect();
    let out = remember(&list, Path::new("/p3"));
    assert_eq!(out[0], PathBuf::from("/p3"));
    assert_eq!(out.len(), RECENT_MAX);
    assert_eq!(out.iter().filter(|p| p.ends_with("p3")).count(), 1);
    let out = remember(&list, Path::new("/new"));
    assert_eq!(out.len(), RECENT_MAX);
    assert!(!out.contains(&PathBuf::from(format!("/p{}", RECENT_MAX - 1))));
  }

  #[test]
  fn recent_folders_survive_a_round_trip() {
    let dir = std::env::temp_dir()
      .join(format!("chook-gui-recent-{}", std::process::id()));
    let file = dir.join("sub").join("recent");
    assert!(load_recent(&file).is_empty());
    let list = vec![PathBuf::from("/a b"), PathBuf::from("/c")];
    save_recent(&file, &list).unwrap();
    assert_eq!(load_recent(&file), list);
    let _ = std::fs::remove_dir_all(&dir);
  }
}
