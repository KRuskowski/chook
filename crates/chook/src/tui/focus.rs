//! Moving between the main agent and the helpers: which keys select a
//! row of the helper panel, switch the view, or act on a helper.
//!
//! | Key | What it does |
//! | --- | --- |
//! | Alt+↓ or Ctrl+↓ | into the panel, then down a row |
//! | Alt+↑ or Ctrl+↑ | up a row; above the first, back to the box |
//! | Alt+1 … Alt+9 | watch helper 1 to 9 |
//! | Alt+0 | back to the main agent |
//! | in the panel: ↑ ↓, Enter, Esc | move, watch the row, back to the box |
//! | in the panel: c, m, d, r | cancel, merge, drop, rename the helper |
//! | in the panel: any other key | back to the box, where it is typed |
//! | Esc in a helper's view, box empty | back to the main agent |
//!
//! Terminals send Alt+arrow and Ctrl+arrow as `ESC [1;3A` and `ESC [1;5A`
//! (xterm, kitty, tmux, Windows Terminal, the Linux console), and Alt+digit
//! as `ESC 1`; crossterm reports all of them with the modifier. The input
//! box binds none of them: Up and Down without a modifier stay history.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::panel::{Entry, Target};

/// Something to do to a helper, from the panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
  Cancel,
  Merge,
  Drop,
  Rename,
}

/// Where a key went.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Routed {
  /// To the input box, as usual.
  Input,
  /// Used up here (the selection moved, or nothing happens).
  Done,
  /// Show this agent.
  Switch(Target),
  /// Act on the helper in this workspace.
  Act(Act, String),
  /// Say this in place of the status line.
  Hint(String),
}

/// The panel's selection; None while the box has the keyboard.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Focus {
  pub selected: Option<usize>,
}

impl Focus {
  /// Keeps the selection on a row that exists.
  pub fn clamp(&mut self, rows: usize) {
    if rows == 0 {
      self.selected = None;
    } else if let Some(s) = &mut self.selected {
      *s = (*s).min(rows - 1);
    }
  }
}

/// Routes `key`. `entries` are the panel's rows, in order; `viewing`
/// says a helper is shown; `box_idle` that the box is empty and neither
/// completing nor searching.
pub fn route(
  key: KeyEvent,
  focus: &mut Focus,
  entries: &[Entry],
  viewing: bool,
  box_idle: bool,
) -> Routed {
  let alt = key.modifiers.contains(KeyModifiers::ALT);
  let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
  let n = entries.len();
  focus.clamp(n);
  match key.code {
    KeyCode::Down if alt || ctrl => return down(focus, n),
    KeyCode::Up if alt || ctrl => return up(focus),
    KeyCode::Char(c @ '0'..='9') if alt && !ctrl => {
      focus.selected = None;
      return by_number(c, entries, viewing);
    }
    _ => {}
  }
  let Some(sel) = focus.selected else {
    if key.code == KeyCode::Esc && viewing && box_idle && !alt && !ctrl {
      return Routed::Switch(Target::Main);
    }
    return Routed::Input;
  };
  let plain = !alt && !ctrl;
  match key.code {
    KeyCode::Down if plain => down(focus, n),
    KeyCode::Up if plain => up(focus),
    KeyCode::Enter if plain => {
      focus.selected = None;
      Routed::Switch(entries[sel].target.clone())
    }
    KeyCode::Esc => {
      focus.selected = None;
      Routed::Done
    }
    KeyCode::Char(c @ '0'..='9') if plain => {
      focus.selected = None;
      by_number(c, entries, viewing)
    }
    KeyCode::Char(c @ ('c' | 'm' | 'd' | 'r')) if plain => {
      let act = match c {
        'c' => Act::Cancel,
        'm' => Act::Merge,
        'd' => Act::Drop,
        _ => Act::Rename,
      };
      match &entries[sel].target {
        Target::Helper(ws) => {
          focus.selected = None;
          Routed::Act(act, ws.clone())
        }
        Target::Main => {
          Routed::Hint("that is the main agent; pick a helper".into())
        }
      }
    }
    // Anything else: back to the box, which gets the key.
    _ => {
      focus.selected = None;
      Routed::Input
    }
  }
}

fn down(focus: &mut Focus, n: usize) -> Routed {
  if n == 0 {
    return Routed::Hint("no helpers yet".into());
  }
  focus.selected = Some(match focus.selected {
    None => 0,
    Some(i) => (i + 1).min(n - 1),
  });
  Routed::Done
}

fn up(focus: &mut Focus) -> Routed {
  focus.selected = match focus.selected {
    None | Some(0) => None,
    Some(i) => Some(i - 1),
  };
  Routed::Done
}

fn by_number(c: char, entries: &[Entry], viewing: bool) -> Routed {
  let d = c.to_digit(10).unwrap_or(0) as usize;
  if d == 0 {
    return if viewing {
      Routed::Switch(Target::Main)
    } else {
      Routed::Hint("this is the main agent already".into())
    };
  }
  match entries.iter().find(|e| e.index == Some(d)) {
    Some(e) => Routed::Switch(e.target.clone()),
    None => Routed::Hint(format!("there is no helper {d}")),
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::tui::panel::Dot;

  fn entry(target: Target, index: usize) -> Entry {
    let name = match &target {
      Target::Main => "main".to_string(),
      Target::Helper(w) => w.clone(),
    };
    Entry {
      target,
      index: Some(index),
      name,
      dot: Dot::Running,
      task: String::new(),
      activity: String::new(),
      rounds: String::new(),
      usage: String::new(),
      elapsed: String::new(),
    }
  }

  fn helpers() -> Vec<Entry> {
    vec![
      entry(Target::Helper("a-login".into()), 1),
      entry(Target::Helper("a-docs".into()), 2),
    ]
  }

  fn key(code: KeyCode, m: KeyModifiers) -> KeyEvent {
    KeyEvent::new(code, m)
  }

  const ALT: KeyModifiers = KeyModifiers::ALT;
  const CTRL: KeyModifiers = KeyModifiers::CONTROL;
  const NONE: KeyModifiers = KeyModifiers::NONE;

  #[test]
  fn alt_arrows_walk_the_panel_and_back() {
    let e = helpers();
    let mut f = Focus::default();
    let r = |f: &mut Focus, k| route(k, f, &e, false, true);
    assert_eq!(r(&mut f, key(KeyCode::Down, ALT)), Routed::Done);
    assert_eq!(f.selected, Some(0));
    assert_eq!(r(&mut f, key(KeyCode::Down, CTRL)), Routed::Done);
    assert_eq!(f.selected, Some(1));
    // At the bottom it stays.
    r(&mut f, key(KeyCode::Down, NONE));
    assert_eq!(f.selected, Some(1));
    r(&mut f, key(KeyCode::Up, NONE));
    r(&mut f, key(KeyCode::Up, ALT));
    assert_eq!(f.selected, None, "above the first row: the box again");
    // Up and Down without a modifier are the box's (history).
    assert_eq!(r(&mut f, key(KeyCode::Up, NONE)), Routed::Input);
  }

  #[test]
  fn enter_watches_and_esc_leaves_the_panel() {
    let e = helpers();
    let mut f = Focus { selected: Some(1) };
    let got = route(key(KeyCode::Enter, NONE), &mut f, &e, false, true);
    assert_eq!(got, Routed::Switch(Target::Helper("a-docs".into())));
    assert_eq!(f.selected, None);
    f.selected = Some(0);
    let got = route(key(KeyCode::Esc, NONE), &mut f, &e, false, true);
    assert_eq!(got, Routed::Done);
    assert_eq!(f.selected, None);
  }

  #[test]
  fn alt_digits_switch_directly() {
    let e = helpers();
    let mut f = Focus::default();
    let got = route(key(KeyCode::Char('2'), ALT), &mut f, &e, false, true);
    assert_eq!(got, Routed::Switch(Target::Helper("a-docs".into())));
    let got = route(key(KeyCode::Char('7'), ALT), &mut f, &e, false, true);
    assert_eq!(got, Routed::Hint("there is no helper 7".into()));
    let got = route(key(KeyCode::Char('0'), ALT), &mut f, &e, false, true);
    assert!(matches!(got, Routed::Hint(_)), "main already: {got:?}");
    let got = route(key(KeyCode::Char('0'), ALT), &mut f, &e, true, true);
    assert_eq!(got, Routed::Switch(Target::Main));
    // Plain digits are text.
    let got = route(key(KeyCode::Char('2'), NONE), &mut f, &e, false, true);
    assert_eq!(got, Routed::Input);
  }

  #[test]
  fn letters_act_on_the_selected_helper() {
    let e = helpers();
    for (c, act) in [
      ('c', Act::Cancel),
      ('m', Act::Merge),
      ('d', Act::Drop),
      ('r', Act::Rename),
    ] {
      let mut f = Focus { selected: Some(0) };
      let got = route(key(KeyCode::Char(c), NONE), &mut f, &e, false, true);
      assert_eq!(got, Routed::Act(act, "a-login".into()));
      assert_eq!(f.selected, None);
    }
    // Other letters go back to the box, which types them.
    let mut f = Focus { selected: Some(0) };
    let got = route(key(KeyCode::Char('x'), NONE), &mut f, &e, false, true);
    assert_eq!(got, Routed::Input);
    assert_eq!(f.selected, None);
  }

  #[test]
  fn the_main_row_cannot_be_dropped() {
    let mut e = vec![entry(Target::Main, 0)];
    e.extend(helpers());
    let mut f = Focus { selected: Some(0) };
    let got = route(key(KeyCode::Char('d'), NONE), &mut f, &e, true, true);
    assert!(matches!(got, Routed::Hint(_)));
    let got = route(key(KeyCode::Enter, NONE), &mut f, &e, true, true);
    assert_eq!(got, Routed::Switch(Target::Main));
  }

  #[test]
  fn esc_in_a_helper_view_goes_back_only_from_an_empty_box() {
    let e = helpers();
    let mut f = Focus::default();
    let esc = key(KeyCode::Esc, NONE);
    assert_eq!(
      route(esc, &mut f, &e, true, true),
      Routed::Switch(Target::Main)
    );
    assert_eq!(route(esc, &mut f, &e, true, false), Routed::Input);
    assert_eq!(route(esc, &mut f, &e, false, true), Routed::Input);
  }

  #[test]
  fn without_helpers_the_panel_says_so() {
    let mut f = Focus::default();
    let got = route(key(KeyCode::Down, ALT), &mut f, &[], false, true);
    assert_eq!(got, Routed::Hint("no helpers yet".into()));
    assert_eq!(f.selected, None);
  }

  #[test]
  fn a_vanished_row_moves_the_selection() {
    let e = helpers();
    let mut f = Focus { selected: Some(5) };
    route(key(KeyCode::Up, NONE), &mut f, &e, false, true);
    assert_eq!(f.selected, Some(0));
  }
}
