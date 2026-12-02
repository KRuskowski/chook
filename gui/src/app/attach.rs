//! Files for the next message: the paperclip (a file picker the window
//! glue opens), a drop onto the window, Ctrl+V of a picture or of files,
//! the screenshot button (the glue runs `chook __screenshot`, which asks
//! through the desktop's own dialog). They wait as chips above the
//! composer and go with the next message to the main session. A model
//! that does not see images gets none without the user's yes.
//!
//! The pictures of the conversation open larger in a lightbox.

use super::*;
use crate::attach::{self, Draft};
use gloomy_app::FileDrop;

/// What the window glue does for the app: things that need the desktop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GlueRequest {
  /// The system's file picker, for files to attach.
  PickFiles,
  /// The system's folder dialog, for session `session`.
  PickFolder {
    session: u64,
    purpose: super::FolderPurpose,
  },
  /// A `chook config` command (settings, keys).
  Config(super::ConfigJob),
  /// `chook version --json`, with `--check` when true (Settings ›
  /// About).
  Version(bool),
  /// A file of the app's own (a log) for the system to open.
  OpenFile(PathBuf),
  /// A screenshot (`area`: the user picks a part of the screen).
  Screenshot { area: bool },
  /// A web address the user clicked, for the browser (only `http` and
  /// `https`, see `gloomy_core::links::open_url`).
  OpenUrl(String),
  /// `chook config models NAME --json`: another provider's models for
  /// the model picker.
  ProviderModels(String),
}

impl App {
  /// Adds a draft; a toast says why not when the file cannot go.
  pub fn attach_draft(&mut self, made: Result<Draft, String>) {
    if self.drafts.len() >= chook_protocol::attach::MAX_FILES {
      self.toasts.push(
        format!(
          "{}  at most {} files go with one message",
          ui_icon::TriangleAlert,
          chook_protocol::attach::MAX_FILES
        ),
        ToastKind::Warning,
        6.0,
      );
      return;
    }
    match made {
      Ok(d) => {
        self.drafts.push(d);
        self.interaction.focused_id = Some(COMPOSER_ID.into());
      }
      Err(e) => {
        self.toasts.push(
          format!("{}  {e}", ui_icon::TriangleAlert),
          ToastKind::Warning,
          7.0,
        );
      }
    }
  }

  /// Files the user picked or dropped.
  pub fn attach_files(&mut self, paths: &[PathBuf]) {
    if self.screen != Screen::Session {
      return;
    }
    for p in paths {
      self.attach_draft(attach::draft_of_file(p));
    }
  }

  /// A file that arrived as bytes (a screenshot).
  pub fn attach_bytes(&mut self, name: &str, bytes: Vec<u8>) {
    self.attach_draft(attach::draft(name, bytes));
  }

  /// Something the glue could not do (no file picker, no screenshot).
  pub fn glue_failed(&mut self, what: &str) {
    self.toasts.push(
      format!("{}  {what}", ui_icon::OctagonAlert),
      ToastKind::Error,
      10.0,
    );
  }

  /// Removes the draft `i`.
  pub fn detach(&mut self, i: usize) {
    if i < self.drafts.len() {
      let d = self.drafts.remove(i);
      d.forget();
    }
  }

  /// A file dragged over the window, or dropped onto it.
  pub fn file_drop(&mut self, drop: FileDrop) {
    match drop {
      FileDrop::Hovered(_) => self.drop_hover = self.screen == Screen::Session,
      FileDrop::Cancelled => self.drop_hover = false,
      FileDrop::Dropped(path) => {
        self.drop_hover = false;
        self.attach_files(&[path]);
      }
    }
  }

  /// Ctrl+V with a picture or files on the clipboard: they are attached
  /// (in the main session's view); text pastes as usual. Returns whether
  /// the key was used.
  pub(super) fn paste_files(&mut self, clip: &mut dyn Clipboard) -> bool {
    if self.screen != Screen::Session || self.model.tab != Tab::Main {
      return false;
    }
    let files = clip.get_files();
    if !files.is_empty() {
      self.attach_files(&files);
      return true;
    }
    if let Some(img) = clip.get_image() {
      let made = attach::draft_of_pixels(
        "pasted-image.png",
        img.width,
        img.height,
        img.rgba,
      );
      self.attach_draft(made);
      return true;
    }
    false
  }

  /// Sends the composer's text with the drafts. Images for a model that
  /// does not see them wait for the user's word.
  pub(super) fn send_with_files(&mut self, text: String) {
    if self.model.tab == Tab::Main
      && self.drafts.iter().any(Draft::is_image)
      && self.model.vision() == Some(false)
    {
      self.composer = text;
      self.confirm_blind = true;
      return;
    }
    let files = if self.model.tab == Tab::Main {
      self.drafts.iter().map(Draft::input).collect()
    } else {
      Vec::new()
    };
    if self.model.submit_with(&text, files) {
      self.composer.clear();
      if self.model.tab == Tab::Main {
        for d in self.drafts.drain(..) {
          d.forget();
        }
      }
    } else {
      // Not sent (empty, or not connected): keep it.
      self.composer = text;
    }
  }

  /// The answer to "send without the images?".
  pub(super) fn blind_answer(&mut self, send: bool) {
    self.confirm_blind = false;
    if !send {
      self.interaction.focused_id = Some(COMPOSER_ID.into());
      return;
    }
    let mut kept = Vec::new();
    for d in self.drafts.drain(..) {
      if d.is_image() {
        d.forget();
      } else {
        kept.push(d);
      }
    }
    self.drafts = kept;
    let text = self.composer.clone();
    self.send_with_files(text);
  }

  /// The files of a question the engine handed back, back as drafts.
  pub(super) fn refill_files(&mut self) {
    let files = std::mem::take(&mut self.model.files_refill);
    for f in &files {
      if let Some(d) = attach::draft_of_input(f) {
        self.drafts.push(d);
      }
    }
  }

  /// A picture of the transcript on show, larger: `id` the entry, `n`
  /// its file.
  pub(super) fn open_picture(&mut self, arg: &str) {
    let Some((id, n)) = arg.split_once(':') else {
      return;
    };
    let (Ok(id), Ok(n)) = (id.parse::<u64>(), n.parse::<usize>()) else {
      return;
    };
    let found =
      self
        .shown()
        .items()
        .iter()
        .find(|i| i.id == id)
        .and_then(|i| match &i.entry {
          Entry::User { attachments, .. } | Entry::Tool { attachments, .. } => {
            attachments.get(n).cloned()
          }
          _ => None,
        });
    if let Some(a) = found
      && let Some((key, _)) = attach::full_key(&a)
    {
      self.lightbox = Some((key, attach::describe(&a)));
    }
  }
}
