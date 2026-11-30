//! The system's dialogs for choosing folders and files, behind a trait
//! so that tests (and the glue's jobs) can put a scripted one in their
//! place.
//!
//! [`SystemPicker`] uses `rfd`: on Linux the desktop portal's file
//! chooser (`org.freedesktop.portal.FileChooser` over the session bus,
//! with libdbus opened at run time; GNOME, KDE and the GTK portal used by
//! wlroots desktops answer it), then `zenity` if the portal cannot be
//! reached; on Windows the system's IFileOpenDialog; on macOS the
//! NSOpenPanel. A dialog cannot be tested without a desktop, so the
//! tests use a scripted picker and only the build checks the real one.
//!
//! rfd answers "nothing chosen" both when the user cancels and when no
//! dialog could be shown at all. It logs why in the second case, so the
//! picker listens to rfd's log messages on its own thread while the
//! dialog runs and tells the two apart: the app then explains why and
//! offers its path field instead.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

/// What came of a dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Picked<T> {
  /// The user chose this.
  Chosen(T),
  /// The user closed the dialog without choosing.
  Cancelled,
  /// No dialog could be shown, and why.
  Unavailable(String),
}

/// Something that asks the user for a folder or files.
pub trait Picker: Send + Sync {
  /// One folder; `start` is where the dialog opens.
  fn pick_folder(&self, title: &str, start: Option<&Path>) -> Picked<PathBuf>;
  /// One or more files.
  fn pick_files(&self, title: &str) -> Picked<Vec<PathBuf>>;
}

/// The system's dialogs, through `rfd`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemPicker;

impl SystemPicker {
  pub fn new() -> SystemPicker {
    install_log_capture();
    SystemPicker
  }
}

impl Picker for SystemPicker {
  fn pick_folder(&self, title: &str, start: Option<&Path>) -> Picked<PathBuf> {
    let mut dialog = rfd::FileDialog::new().set_title(title);
    if let Some(dir) = start.filter(|d| d.is_dir()) {
      dialog = dialog.set_directory(dir);
    }
    let (chosen, log) = capturing(|| dialog.pick_folder());
    outcome(chosen, &log)
  }

  fn pick_files(&self, title: &str) -> Picked<Vec<PathBuf>> {
    let dialog = rfd::FileDialog::new().set_title(title);
    let (chosen, log) = capturing(|| dialog.pick_files());
    outcome(chosen.filter(|f| !f.is_empty()), &log)
  }
}

/// Turns rfd's answer and what it logged meanwhile into an outcome.
pub fn outcome<T>(chosen: Option<T>, log: &[String]) -> Picked<T> {
  if let Some(c) = chosen {
    return Picked::Chosen(c);
  }
  match unavailable(log) {
    Some(why) => Picked::Unavailable(why),
    None => Picked::Cancelled,
  }
}

/// Why no dialog was shown, from rfd's messages: the portal failed and
/// so did its fallback, zenity. None when the dialog was shown (and
/// cancelled).
pub fn unavailable(log: &[String]) -> Option<String> {
  if !log.iter().any(|l| l.contains("with zenity")) {
    return None;
  }
  let portal = log
    .iter()
    .find(|l| !l.contains("zenity"))
    .map(|l| l.trim().trim_end_matches('.').to_string())
    .unwrap_or_else(|| "the desktop portal did not answer".into());
  Some(format!(
    "the system's file dialog cannot open here ({portal}; zenity is not \
     installed either)"
  ))
}

thread_local! {
  /// rfd's messages on this thread while a dialog runs.
  static CAPTURE: RefCell<Option<Vec<String>>> = const { RefCell::new(None) };
}

/// Runs `f` and returns what rfd logged on this thread meanwhile.
fn capturing<T>(f: impl FnOnce() -> T) -> (T, Vec<String>) {
  CAPTURE.with(|c| *c.borrow_mut() = Some(Vec::new()));
  let out = f();
  let log = CAPTURE.with(|c| c.borrow_mut().take()).unwrap_or_default();
  (out, log)
}

/// Takes rfd's warnings and errors: into the capture of the thread that
/// runs a dialog, and onto stderr.
struct LogCapture;

impl log::Log for LogCapture {
  fn enabled(&self, meta: &log::Metadata) -> bool {
    meta.level() <= log::Level::Warn && meta.target().starts_with("rfd")
  }

  fn log(&self, record: &log::Record) {
    if !self.enabled(record.metadata()) {
      return;
    }
    let text = record.args().to_string();
    CAPTURE.with(|c| {
      if let Some(list) = c.borrow_mut().as_mut() {
        list.push(text.clone());
      }
    });
    eprintln!("chook-gui: file dialog: {text}");
  }

  fn flush(&self) {}
}

static LOGGER: LogCapture = LogCapture;

/// Installs the capture once (no other logger is set in the app).
fn install_log_capture() {
  static ONCE: std::sync::Once = std::sync::Once::new();
  ONCE.call_once(|| {
    if log::set_logger(&LOGGER).is_ok() {
      log::set_max_level(log::LevelFilter::Warn);
    }
  });
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn a_dialog_that_was_not_shown_is_told_from_a_cancel() {
    // The portal answered and the user closed the dialog: nothing logged.
    assert_eq!(outcome::<PathBuf>(None, &[]), Picked::Cancelled);
    let chosen = Some(PathBuf::from("/w/api"));
    assert_eq!(
      outcome(chosen, &["anything".into()]),
      Picked::Chosen(PathBuf::from("/w/api"))
    );
    // No portal and no zenity: rfd's messages say why.
    let log = vec![
      "Can't connect to a portal: libdbus-1.so not found".to_string(),
      "Using zenity fallback".to_string(),
      "Failed to pick folder with zenity: No such file or directory"
        .to_string(),
    ];
    match outcome::<PathBuf>(None, &log) {
      Picked::Unavailable(why) => {
        assert!(why.contains("libdbus-1.so not found"), "{why}");
        assert!(why.contains("zenity is not"), "{why}");
      }
      other => panic!("{other:?}"),
    }
  }

  #[test]
  fn rfd_messages_are_captured_on_the_dialogs_thread_only() {
    install_log_capture();
    let (_, log) = capturing(|| {
      log::error!(target: "rfd::backend", "OpenFile failed: no portal");
      log::error!(target: "other", "not rfd");
    });
    assert_eq!(log, ["OpenFile failed: no portal"]);
    // Outside a capture nothing is kept.
    log::error!(target: "rfd::backend", "later");
    let (_, log) = capturing(|| ());
    assert!(log.is_empty());
  }
}
