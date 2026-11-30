//! Opening folders with the system's folder dialog: "Open folder…" on
//! the start screen and in the app's menu (Ctrl+Shift+O, and Ctrl+O on
//! the start screen), "Add folder…" for a new project of several
//! folders and in a session's folders popover. The glue runs the dialog
//! (see `glue.rs`) and hands back what came of it; when no dialog can
//! open (no desktop portal), the start screen says why and its path
//! field, which completes on Tab, takes the folder instead.

use super::*;
use crate::picker::Picked;

/// What a chosen folder is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FolderPurpose {
  /// Open it in the tab that asked (the start screen).
  Open,
  /// Open it in a new tab (the app's menu in a session); in the same
  /// tab when tabs are off.
  NewTab,
  /// One more folder for the new project on the start screen.
  AddToProject,
  /// One more folder for the running session (its folders popover).
  AddToSession,
}

impl FolderPurpose {
  /// The dialog's title.
  pub fn title(self) -> &'static str {
    match self {
      FolderPurpose::Open | FolderPurpose::NewTab => "Open a folder in chook",
      FolderPurpose::AddToProject => "Add a folder to the new project",
      FolderPurpose::AddToSession => "Add a folder to this session",
    }
  }
}

impl App {
  /// Asks the glue for the folder dialog, for `purpose`.
  pub fn pick_folder(&mut self, purpose: FolderPurpose) {
    if self.picking.is_some() {
      // One dialog at a time; the portal would stack them.
      return;
    }
    self.picking = Some(purpose);
    if let Screen::Choose { error, notice, .. } = &mut self.screen {
      *error = None;
      *notice = None;
    }
    self.menu = None;
    self.glue.push(GlueRequest::PickFolder {
      session: self.session_id,
      purpose,
    });
  }

  /// "Open folder…" from the app's menu or its keys: on the start screen
  /// for this tab, in a session for a new one.
  pub fn open_folder_dialog(&mut self) {
    let purpose = if self.screen == Screen::Session {
      FolderPurpose::NewTab
    } else {
      FolderPurpose::Open
    };
    self.pick_folder(purpose);
  }

  /// What came of the folder dialog that session `session` asked for.
  pub fn folder_picked(
    &mut self,
    session: u64,
    purpose: FolderPurpose,
    picked: Picked<PathBuf>,
  ) {
    self.picking = None;
    if purpose == FolderPurpose::NewTab {
      self.folder_for_new_tab(session, picked);
      return;
    }
    self.with_session(session, |a| match picked {
      Picked::Chosen(dir) => match purpose {
        FolderPurpose::AddToProject => a.add_project_folder(dir),
        FolderPurpose::AddToSession => {
          let path = dir.to_string_lossy().into_owned();
          if a.model.folders_add(&path, a.folder_read_only) {
            a.folder_input.clear();
            a.folder_read_only = false;
          }
        }
        _ => a.open(&dir),
      },
      Picked::Cancelled => {}
      Picked::Unavailable(why) => a.no_folder_dialog(purpose, &why),
    });
  }

  /// A folder chosen from the app's menu in a session: a new tab for it
  /// (or this tab, when tabs are off).
  fn folder_for_new_tab(&mut self, session: u64, picked: Picked<PathBuf>) {
    match picked {
      Picked::Cancelled => {}
      Picked::Chosen(dir) if self.settings.tabs == TabsMode::Never => {
        self.with_session(session, |a| a.open(&dir));
      }
      Picked::Chosen(dir) => {
        self.new_tab();
        self.open(&dir);
      }
      Picked::Unavailable(why) if self.settings.tabs == TabsMode::Never => {
        self.no_folder_dialog(FolderPurpose::NewTab, &why);
      }
      Picked::Unavailable(why) => {
        // The new tab's start screen has the path field.
        self.new_tab();
        self.no_folder_dialog(FolderPurpose::Open, &why);
      }
    }
  }

  /// No dialog could open: the path field is the way, and the user is
  /// told why.
  fn no_folder_dialog(&mut self, purpose: FolderPurpose, why: &str) {
    if let Screen::Choose { notice, .. } = &mut self.screen {
      *notice = Some(format!(
        "{}. Type the folder's path below instead; Tab completes it.",
        capitalized(why)
      ));
      self.interaction.focused_id = Some(PATH_ID.into());
      return;
    }
    let field = if purpose == FolderPurpose::AddToSession {
      self.interaction.focused_id = Some(FOLDER_ID.into());
      "the field of the folders list"
    } else {
      "the path field of a new tab (Ctrl+T)"
    };
    self.toasts.push(
      format!(
        "{}  {}. Type the folder's path in {field} instead.",
        ui_icon::TriangleAlert,
        capitalized(why)
      ),
      ToastKind::Warning,
      12.0,
    );
  }

  /// `dir` joins the new project's folders, unless it is there already.
  pub(super) fn add_project_folder(&mut self, dir: PathBuf) {
    if !dir.is_dir() {
      self.choose_error(format!("not a folder: {}", dir.display()));
      return;
    }
    if self.new_project.iter().any(|(d, _)| *d == dir) {
      self.choose_error(format!("{} is in the list already", dir.display()));
      return;
    }
    self.new_project.push((dir, false));
    if let Screen::Choose { error, .. } = &mut self.screen {
      *error = None;
    }
  }
}

/// `text` with its first letter upper case.
fn capitalized(text: &str) -> String {
  let mut chars = text.chars();
  match chars.next() {
    Some(first) => first.to_uppercase().chain(chars).collect(),
    None => String::new(),
  }
}
