//! Starting up: the command line, finding the `chook` program, the
//! list of recently opened project folders and the app's settings (the
//! app's only files of its own, in `<config dir>/chook-gui/`).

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

/// How many log files of chook's stderr are kept.
pub const LOGS_KEPT: usize = 20;

/// The folder of the logs: `<local data dir>/chook-gui/logs`.
pub fn logs_dir() -> Option<PathBuf> {
  dirs::data_local_dir().map(|d| d.join("chook-gui").join("logs"))
}

/// A new log file for one `chook serve`'s stderr, in [`logs_dir`]; the
/// oldest go so that [`LOGS_KEPT`] stay.
pub fn log_file() -> Option<PathBuf> {
  let dir = logs_dir()?;
  prune_logs(&dir, LOGS_KEPT.saturating_sub(1));
  static N: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
  let n = N.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
  let secs = std::time::SystemTime::now()
    .duration_since(std::time::UNIX_EPOCH)
    .map_or(0, |d| d.as_secs());
  Some(dir.join(format!("chook-serve-{secs}-{}-{n}.log", std::process::id())))
}

/// Removes all but the `keep` newest `chook-serve-*.log` files of `dir`.
pub fn prune_logs(dir: &Path, keep: usize) {
  let Ok(entries) = std::fs::read_dir(dir) else {
    return;
  };
  let mut logs: Vec<(std::time::SystemTime, PathBuf)> = entries
    .flatten()
    .filter(|e| {
      let name = e.file_name().to_string_lossy().into_owned();
      name.starts_with("chook-serve-") && name.ends_with(".log")
    })
    .filter_map(|e| Some((e.metadata().ok()?.modified().ok()?, e.path())))
    .collect();
  logs.sort();
  let extra = logs.len().saturating_sub(keep);
  for (_, path) in logs.into_iter().take(extra) {
    let _ = std::fs::remove_file(path);
  }
}

/// When the tab bar (one tab per session) shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TabsMode {
  /// While there is more than one session.
  #[default]
  Auto,
  Always,
  /// Never; and no second session is offered.
  Never,
}

impl TabsMode {
  pub fn name(self) -> &'static str {
    match self {
      TabsMode::Auto => "auto",
      TabsMode::Always => "always",
      TabsMode::Never => "never",
    }
  }

  pub fn parse(s: &str) -> Option<TabsMode> {
    match s {
      "auto" => Some(TabsMode::Auto),
      "always" => Some(TabsMode::Always),
      "never" => Some(TabsMode::Never),
      _ => None,
    }
  }
}

/// The app's colours.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ThemeChoice {
  /// chook's own: dark with khaki, lavender and coral.
  #[default]
  Psychotropic,
  /// A plainer dark one.
  Dark,
  /// Dark with stronger contrast.
  HighContrast,
}

impl ThemeChoice {
  pub const ALL: [ThemeChoice; 3] = [
    ThemeChoice::Psychotropic,
    ThemeChoice::Dark,
    ThemeChoice::HighContrast,
  ];

  pub fn name(self) -> &'static str {
    match self {
      ThemeChoice::Psychotropic => "psychotropic",
      ThemeChoice::Dark => "dark",
      ThemeChoice::HighContrast => "high-contrast",
    }
  }

  /// For the Settings view.
  pub fn label(self) -> &'static str {
    match self {
      ThemeChoice::Psychotropic => "chook",
      ThemeChoice::Dark => "dark",
      ThemeChoice::HighContrast => "high contrast",
    }
  }

  pub fn parse(s: &str) -> Option<ThemeChoice> {
    ThemeChoice::ALL.into_iter().find(|t| t.name() == s)
  }

  /// gloomy's theme of this choice.
  pub fn theme(self) -> gloomy_core::Theme {
    use gloomy_core::Theme;
    match self {
      ThemeChoice::Psychotropic => Theme::psychotropic(),
      ThemeChoice::Dark => Theme::dark(),
      ThemeChoice::HighContrast => Theme::high_contrast(),
    }
  }
}

/// The sidebar's width when nobody chose one.
pub const SIDEBAR_WIDTH: f32 = 300.0;
/// The narrowest and widest the sidebar can be dragged.
pub const SIDEBAR_MIN: f32 = 220.0;
pub const SIDEBAR_MAX: f32 = 520.0;

/// The app's settings: `<config dir>/chook-gui/settings.toml`, flat
/// `key = value` lines.
///
/// ```toml
/// tabs = "auto"        # "auto" | "always" | "never"
/// sidebar = "hidden"   # "shown" | "hidden"
/// sidebar_width = 300
/// theme = "psychotropic"   # "psychotropic" | "dark" | "high-contrast"
/// reduced_motion = false
/// editor_line_numbers = true   # the editors (Instructions, Ctrl+G)
/// editor_wrap = true
/// zoom = 100               # percent, 67 to 200 (Ctrl+= / Ctrl+-)
/// code_size = 14           # code and the editors, pixels at 100 %
/// conversation_size = 14   # messages and answers
/// ```
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
  pub tabs: TabsMode,
  /// The sidebar is shown (else hidden until the first helper starts).
  pub sidebar: bool,
  pub sidebar_width: f32,
  pub theme: ThemeChoice,
  /// No animations (`--reduced-motion` switches them off too).
  pub reduced_motion: bool,
  /// The editors (Instructions, Ctrl+G) show line numbers.
  pub editor_line_numbers: bool,
  /// The editors wrap long lines (else they scroll sideways).
  pub editor_wrap: bool,
  /// The whole window's zoom in percent (Ctrl+= / Ctrl+- / Ctrl+0).
  pub zoom: u32,
  /// The size of code and of the editors' text, in pixels at 100 %.
  pub code_size: f32,
  /// The size of the conversation's messages and answers.
  pub conversation_size: f32,
}

impl Default for Settings {
  fn default() -> Settings {
    Settings {
      tabs: TabsMode::Auto,
      sidebar: false,
      sidebar_width: SIDEBAR_WIDTH,
      theme: ThemeChoice::default(),
      reduced_motion: false,
      editor_line_numbers: true,
      editor_wrap: true,
      zoom: crate::sizes::ZOOM_DEFAULT,
      code_size: crate::sizes::CODE_DEFAULT,
      conversation_size: crate::sizes::CONVERSATION_DEFAULT,
    }
  }
}

/// A `true` or `false` setting; anything else leaves `to` as it is.
fn parse_bool(value: &str, to: &mut bool) {
  match value {
    "true" => *to = true,
    "false" => *to = false,
    _ => {}
  }
}

impl Settings {
  /// Reads settings from the file's text; unknown keys and bad values
  /// are skipped, missing ones keep their defaults.
  pub fn parse(text: &str) -> Settings {
    let mut s = Settings::default();
    for line in text.lines() {
      let line = line.split('#').next().unwrap_or("").trim();
      let Some((key, value)) = line.split_once('=') else {
        continue;
      };
      let value = value.trim().trim_matches('"');
      match key.trim() {
        "tabs" => {
          if let Some(t) = TabsMode::parse(value) {
            s.tabs = t;
          }
        }
        "sidebar" => match value {
          "shown" => s.sidebar = true,
          "hidden" => s.sidebar = false,
          _ => {}
        },
        "sidebar_width" => {
          if let Ok(w) = value.parse::<f32>() {
            s.sidebar_width = w.clamp(SIDEBAR_MIN, SIDEBAR_MAX);
          }
        }
        "theme" => {
          if let Some(t) = ThemeChoice::parse(value) {
            s.theme = t;
          }
        }
        "reduced_motion" => parse_bool(value, &mut s.reduced_motion),
        "editor_line_numbers" => parse_bool(value, &mut s.editor_line_numbers),
        "editor_wrap" => parse_bool(value, &mut s.editor_wrap),
        "zoom" => {
          if let Ok(z) = value.parse::<f32>()
            && z.is_finite()
          {
            s.zoom = crate::sizes::clamp_zoom(z.round().max(0.0) as u32);
          }
        }
        "code_size" => {
          s.code_size = crate::sizes::clamp_size(
            value.parse().unwrap_or(f32::NAN),
            crate::sizes::CODE_RANGE,
            crate::sizes::CODE_DEFAULT,
          );
        }
        "conversation_size" => {
          s.conversation_size = crate::sizes::clamp_size(
            value.parse().unwrap_or(f32::NAN),
            crate::sizes::CONVERSATION_RANGE,
            crate::sizes::CONVERSATION_DEFAULT,
          );
        }
        _ => {}
      }
    }
    s
  }

  /// The file's text.
  pub fn to_text(&self) -> String {
    format!(
      "# chook-gui settings\n\
       # tabs: \"auto\" (when there are several sessions), \"always\" or \
       \"never\"\n\
       tabs = \"{}\"\n\
       sidebar = \"{}\"\n\
       sidebar_width = {}\n\
       # theme: \"psychotropic\", \"dark\" or \"high-contrast\"\n\
       theme = \"{}\"\n\
       reduced_motion = {}\n\
       # the editors (Instructions, Ctrl+G): line numbers, long lines \
       wrapped\n\
       editor_line_numbers = {}\n\
       editor_wrap = {}\n\
       # sizes: the whole window's zoom in percent (67 to 200), and the \
       pixel sizes of code\n\
       # (with the editors) and of the conversation's text at 100 %\n\
       zoom = {}\n\
       code_size = {}\n\
       conversation_size = {}\n",
      self.tabs.name(),
      if self.sidebar { "shown" } else { "hidden" },
      self.sidebar_width.round(),
      self.theme.name(),
      self.reduced_motion,
      self.editor_line_numbers,
      self.editor_wrap,
      self.zoom,
      self.code_size,
      self.conversation_size
    )
  }
}

/// The settings file: `<config dir>/chook-gui/settings.toml`.
pub fn settings_file() -> Option<PathBuf> {
  dirs::config_dir().map(|d| d.join("chook-gui").join("settings.toml"))
}

/// Reads the settings; the defaults when there is no file yet.
pub fn load_settings(file: &Path) -> Settings {
  std::fs::read_to_string(file)
    .map(|t| Settings::parse(&t))
    .unwrap_or_default()
}

/// Writes the settings.
pub fn save_settings(file: &Path, s: &Settings) -> std::io::Result<()> {
  if let Some(dir) = file.parent() {
    std::fs::create_dir_all(dir)?;
  }
  std::fs::write(file, s.to_text())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn settings_read_what_they_write_and_skip_the_rest() {
    let s = Settings {
      tabs: TabsMode::Always,
      sidebar: true,
      sidebar_width: 333.0,
      theme: ThemeChoice::HighContrast,
      reduced_motion: true,
      editor_line_numbers: false,
      editor_wrap: false,
      zoom: 125,
      code_size: 16.5,
      conversation_size: 15.0,
    };
    assert_eq!(Settings::parse(&s.to_text()), s);
    // Sizes: within their ranges, defaults for what is not a number.
    let p =
      Settings::parse("zoom = 900\ncode_size = 3\nconversation_size = big\n");
    assert_eq!(p.zoom, 200);
    assert_eq!(p.code_size, crate::sizes::CODE_RANGE.0);
    assert_eq!(p.conversation_size, crate::sizes::CONVERSATION_DEFAULT);
    let p = Settings::parse("zoom = 105\nconversation_size = 30.2\n");
    assert_eq!(p.zoom, 105);
    assert_eq!(p.conversation_size, crate::sizes::CONVERSATION_RANGE.1);
    let odd = "tabs = never\nsidebar = \"wide\"\nsidebar_width = 9999\n\
               colour = 3\n# tabs = always\njunk\n";
    let p = Settings::parse(odd);
    assert_eq!(p.tabs, TabsMode::Never);
    assert!(!p.sidebar);
    assert_eq!(p.sidebar_width, SIDEBAR_MAX);
    assert_eq!(p.theme, ThemeChoice::Psychotropic);
    let p = Settings::parse("theme = \"dark\"\nreduced_motion = yes\n");
    assert_eq!(p.theme, ThemeChoice::Dark);
    assert!(!p.reduced_motion);
    // The editors: line numbers and wrapping on unless switched off.
    assert!(p.editor_line_numbers && p.editor_wrap);
    let p = Settings::parse("editor_wrap = false\neditor_line_numbers = 1\n");
    assert!(!p.editor_wrap);
    assert!(p.editor_line_numbers);
    assert_eq!(Settings::parse(""), Settings::default());
    let dir = std::env::temp_dir()
      .join(format!("chook-gui-settings-{}", std::process::id()));
    let file = dir.join("chook-gui").join("settings.toml");
    assert_eq!(load_settings(&file), Settings::default());
    save_settings(&file, &s).unwrap();
    assert_eq!(load_settings(&file), s);
    let _ = std::fs::remove_dir_all(&dir);
  }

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
  fn only_the_newest_logs_are_kept() {
    let dir = tempfile::tempdir().unwrap();
    for i in 0..5 {
      let p = dir.path().join(format!("chook-serve-{i}.log"));
      std::fs::write(&p, "x").unwrap();
      let t = std::time::SystemTime::UNIX_EPOCH
        + std::time::Duration::from_secs(1_000 + i);
      std::fs::File::options()
        .write(true)
        .open(&p)
        .unwrap()
        .set_modified(t)
        .unwrap();
    }
    std::fs::write(dir.path().join("notes.txt"), "mine").unwrap();
    prune_logs(dir.path(), 2);
    let mut left: Vec<String> = std::fs::read_dir(dir.path())
      .unwrap()
      .flatten()
      .map(|e| e.file_name().to_string_lossy().into_owned())
      .collect();
    left.sort();
    assert_eq!(
      left,
      ["chook-serve-3.log", "chook-serve-4.log", "notes.txt"]
    );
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
