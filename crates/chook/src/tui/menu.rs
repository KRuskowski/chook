//! The list under the input box while a slash command is typed: the
//! commands that fit what is typed, then, after the command's name, the
//! values of its argument (models, modes, themes, ...). The chat says
//! what is in it (see `crate::slash`); the box moves through it and
//! puts the choice in.

/// One row of the list.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Entry {
  /// What replaces the text from [`Menu::start`]: `/model ` or
  /// `gemini-pro`.
  pub insert: String,
  /// What the row shows first: `/model`, `gemini-pro`.
  pub label: String,
  /// Shown dim after the label: `[name] [effort]`, a tier.
  pub args: String,
  /// What it does or is.
  pub about: String,
  /// It waits for the end of the turn (only set while the model works).
  pub after_turn: bool,
  /// Enter sends the line with it; otherwise Enter only puts it in, as
  /// Tab does, for the rest of the line.
  pub runs: bool,
  /// The model, theme or mode in use.
  pub current: bool,
}

/// The list as it stands for the text in the box.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Menu {
  /// Where in the text an entry's `insert` goes (to the end).
  pub start: usize,
  pub entries: Vec<Entry>,
  pub selected: usize,
  /// The selection was moved with the keys.
  pub moved: bool,
  /// Commands (not the values of an argument).
  pub names: bool,
  /// What is typed is a whole command already: Enter sends it as typed.
  pub exact: bool,
  /// The command the values are for (`model`), for the hint.
  pub command: Option<String>,
  /// Said instead of entries: `loading models…`, or why there are none.
  pub note: Option<String>,
  /// The values are still coming: asked again on the next frame.
  pub loading: bool,
}

impl Menu {
  /// The command `/help NAME` would explain for the selected row.
  pub fn help_name(&self) -> Option<String> {
    if self.names {
      let e = self.entries.get(self.selected)?;
      Some(e.label.trim_start_matches('/').to_string())
    } else {
      self.command.clone()
    }
  }

  pub fn step(&mut self, by: isize) {
    let n = self.entries.len();
    if n == 0 {
      return;
    }
    self.selected =
      (self.selected as isize + by).rem_euclid(n as isize) as usize;
    self.moved = true;
  }

  /// Whether Enter takes the selected row: always for a command, for a
  /// value once chosen with the keys or begun to be typed (so that
  /// `/model ` with Enter still opens the model list).
  pub fn enter_takes(&self, typed: &str) -> bool {
    if self.exact {
      return false;
    }
    let Some(e) = self.entries.get(self.selected) else {
      return false;
    };
    let typed = typed.to_lowercase();
    self.names
      || self.moved
      || (!typed.is_empty() && e.insert.to_lowercase().starts_with(&typed))
  }
}

/// Makes the list for the text in the box (with the cursor at its end)
/// while the model works (`true`) or not; None when there is none.
pub type Suggest<'a> = &'a dyn Fn(&str, bool) -> Option<Menu>;

/// For callers without a list.
#[cfg(test)]
pub fn no_menu(_: &str, _: bool) -> Option<Menu> {
  None
}

#[cfg(test)]
mod tests {
  use super::*;

  fn menu(names: bool) -> Menu {
    Menu {
      names,
      entries: vec![
        Entry {
          insert: "gemini-pro".into(),
          ..Entry::default()
        },
        Entry {
          insert: "gpt-oss".into(),
          ..Entry::default()
        },
      ],
      ..Menu::default()
    }
  }

  #[test]
  fn steps_wrap_around() {
    let mut m = menu(true);
    m.step(-1);
    assert_eq!(m.selected, 1);
    m.step(1);
    assert_eq!(m.selected, 0);
    assert!(m.moved);
  }

  #[test]
  fn enter_takes_commands_and_values_begun_or_chosen() {
    assert!(menu(true).enter_takes(""));
    let mut m = menu(false);
    assert!(!m.enter_takes(""), "a bare `/model ` opens its list");
    assert!(m.enter_takes("gem"));
    assert!(!m.enter_takes("x"));
    m.step(1);
    assert!(m.enter_takes(""));
    m.exact = true;
    assert!(!m.enter_takes("gpt-oss"));
  }
}
