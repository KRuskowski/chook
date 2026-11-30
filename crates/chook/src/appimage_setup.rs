//! The AppImage's first start on a terminal: chook offers, once, to add
//! itself to the desktop's app menu (chook in a terminal and the desktop
//! app) and to put `chook` and `chook-gui` links into `~/.local/bin`. The
//! answer is kept in `appimage-setup.json` in the data folder, together
//! with the AppImage's place, so a moved AppImage asks again.

use std::io::{BufRead, IsTerminal, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chook_core::config;
use chook_core::updates::Install;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Default)]
struct Answer {
  file: PathBuf,
  added: bool,
}

const STATE: &str = "appimage-setup.json";

/// Asks once per AppImage place, on a terminal only.
pub fn offer() {
  let Install::AppImage { file } = Install::detect() else {
    return;
  };
  if !(std::io::stdin().is_terminal() && std::io::stderr().is_terminal()) {
    return;
  }
  let Some(data) = config::data_dir() else {
    return;
  };
  let state = data.join(STATE);
  let known: Option<Answer> = std::fs::read_to_string(&state)
    .ok()
    .and_then(|t| serde_json::from_str(&t).ok());
  if known.is_some_and(|a| a.file == file) {
    return;
  }
  let Some(home) = chook_core::paths::home_dir() else {
    return;
  };
  eprint!(
    "chook runs from an AppImage. Add chook and the desktop app to your \
     app menu, and `chook` to ~/.local/bin? [Y/n] "
  );
  let _ = std::io::stderr().flush();
  let mut line = String::new();
  // No answer (Ctrl+D, an error): asked again next time.
  match std::io::stdin().lock().read_line(&mut line) {
    Ok(0) | Err(_) => {
      eprintln!();
      return;
    }
    Ok(_) => {}
  }
  let yes = matches!(line.trim().to_lowercase().as_str(), "" | "y" | "yes");
  let mut added = false;
  if yes {
    let appdir = std::env::var_os("APPDIR").map(PathBuf::from);
    match integrate(&file, &home, appdir.as_deref()) {
      Ok(notes) => {
        added = true;
        for n in notes {
          eprintln!("{n}");
        }
      }
      Err(e) => eprintln!("chook: could not add it: {e:#}"),
    }
  } else {
    eprintln!("Not added; chook will not ask again for this AppImage.");
  }
  let _ = std::fs::create_dir_all(&data);
  let _ = chook_core::scratch::atomic_write(
    &state,
    serde_json::to_string(&Answer { file, added })
      .unwrap_or_default()
      .as_bytes(),
  );
}

/// Writes the menu entries, the icon and the links for the AppImage
/// `file` under `home`; the lines that say what was done.
pub fn integrate(
  file: &Path,
  home: &Path,
  appdir: Option<&Path>,
) -> Result<Vec<String>> {
  let mut notes = Vec::new();
  let apps = home.join(".local/share/applications");
  std::fs::create_dir_all(&apps)
    .with_context(|| format!("cannot create {}", apps.display()))?;
  let exec = desktop_quote(&file.to_string_lossy());
  chook_core::scratch::atomic_write(
    &apps.join("chook.desktop"),
    format!(
      "[Desktop Entry]\nType=Application\nName=chook\nComment=Chat with AI \
       models from the terminal\nExec={exec}\nIcon=chook\nTerminal=true\n\
       Categories=Development;Utility;\n"
    )
    .as_bytes(),
  )?;
  chook_core::scratch::atomic_write(
    &apps.join("chook-gui.desktop"),
    format!(
      "[Desktop Entry]\nType=Application\nName=chook desktop\nComment=Chat \
       with AI models in a window\nExec={exec} --gui\nIcon=chook\n\
       Terminal=false\nCategories=Development;Utility;\nStartupWMClass=\
       chook-gui\n"
    )
    .as_bytes(),
  )?;
  notes.push(format!(
    "Added chook and chook desktop to the app menu ({}).",
    apps.display()
  ));
  if let Some(icon) =
    appdir.map(|d| d.join("chook.png")).filter(|p| p.is_file())
  {
    let dir = home.join(".local/share/icons/hicolor/256x256/apps");
    if std::fs::create_dir_all(&dir).is_ok() {
      let _ = std::fs::copy(icon, dir.join("chook.png"));
    }
  }
  let bin = home.join(".local/bin");
  std::fs::create_dir_all(&bin)?;
  for name in ["chook", "chook-gui"] {
    let link = bin.join(name);
    match std::fs::read_link(&link) {
      Ok(to) if to == file => continue,
      Ok(_) | Err(_) if link.symlink_metadata().is_ok() => {
        notes.push(format!(
          "{} exists already and is left as it is.",
          link.display()
        ));
        continue;
      }
      _ => {}
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(file, &link)
      .with_context(|| format!("cannot create {}", link.display()))?;
    notes.push(format!("{} → {}", link.display(), file.display()));
  }
  Ok(notes)
}

/// Quotes a path for an `Exec=` line of a desktop file.
fn desktop_quote(path: &str) -> String {
  let escaped: String = path
    .chars()
    .flat_map(|c| match c {
      '"' | '`' | '$' | '\\' => vec!['\\', c],
      '%' => vec!['%', '%'],
      c => vec![c],
    })
    .collect();
  format!("\"{escaped}\"")
}

#[cfg(all(test, unix))]
mod tests {
  use super::*;

  #[test]
  fn adds_menu_entries_and_links_and_leaves_foreign_files() {
    let home = tempfile::tempdir().unwrap();
    let h = home.path();
    let file = h.join("Apps/chook 0.2.AppImage");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(&file, b"x").unwrap();
    std::fs::create_dir_all(h.join(".local/bin")).unwrap();
    std::fs::write(h.join(".local/bin/chook-gui"), b"mine").unwrap();
    let notes = integrate(&file, h, None).unwrap();
    let gui = std::fs::read_to_string(
      h.join(".local/share/applications/chook-gui.desktop"),
    )
    .unwrap();
    assert!(
      gui.contains(&format!("Exec=\"{}\" --gui", file.display())),
      "{gui}"
    );
    let term = std::fs::read_to_string(
      h.join(".local/share/applications/chook.desktop"),
    )
    .unwrap();
    assert!(term.contains("Terminal=true"), "{term}");
    assert_eq!(
      std::fs::read_link(h.join(".local/bin/chook")).unwrap(),
      file
    );
    // Someone else's file stays.
    assert_eq!(
      std::fs::read(h.join(".local/bin/chook-gui")).unwrap(),
      b"mine"
    );
    assert!(
      notes.iter().any(|n| n.contains("left as it is")),
      "{notes:?}"
    );
    // Again: nothing breaks.
    integrate(&file, h, None).unwrap();
  }

  #[test]
  fn desktop_exec_lines_are_quoted() {
    assert_eq!(desktop_quote("/a b/c"), "\"/a b/c\"");
    assert_eq!(desktop_quote("/a$b/50%"), "\"/a\\$b/50%%\"");
  }
}
