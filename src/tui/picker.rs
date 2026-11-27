//! A list to choose from, filtered by typing: `/model` and `/theme`.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
  pub name: String,
  /// A short description shown after the name (may be empty).
  pub about: String,
}

impl Item {
  pub fn new(name: &str, about: &str) -> Item {
    Item {
      name: name.to_string(),
      about: about.to_string(),
    }
  }
}

/// What a key did to the picker.
#[derive(Debug, PartialEq)]
pub enum Picked {
  /// Still choosing.
  Open,
  Cancelled,
  Chosen(String),
}

#[derive(Debug)]
pub struct Picker {
  pub title: String,
  /// What the list is of, e.g. "models".
  pub what: String,
  items: Vec<Item>,
  /// The name in use now; marked in the list.
  pub current: Option<String>,
  pub filter: String,
  /// Index into [`Picker::matches`].
  selected: usize,
  /// First match on screen.
  top: usize,
  /// Rows of matches on screen, from the last draw.
  page: usize,
  /// Still waiting for the list.
  pub loading: bool,
  /// The list could not be had; the text says why.
  pub error: Option<String>,
  /// Enter takes the typed text when nothing matches.
  pub custom: bool,
  /// The keys line under the list, instead of the usual one.
  pub label: Option<String>,
}

impl Picker {
  pub fn new(title: &str, what: &str, current: Option<&str>) -> Picker {
    Picker {
      title: title.to_string(),
      what: what.to_string(),
      items: Vec::new(),
      current: current.map(str::to_string),
      filter: String::new(),
      selected: 0,
      top: 0,
      page: 8,
      loading: true,
      error: None,
      custom: false,
      label: None,
    }
  }

  pub fn items(&self) -> &[Item] {
    &self.items
  }

  /// The list arrived; the current item is selected.
  pub fn set_items(&mut self, items: Vec<Item>) {
    self.items = items;
    self.loading = false;
    self.error = None;
    self.select_current();
  }

  pub fn set_error(&mut self, error: String) {
    self.loading = false;
    self.error = Some(error);
  }

  fn select_current(&mut self) {
    let current = self.current.clone();
    self.selected = self
      .matches()
      .iter()
      .position(|&i| Some(&self.items[i].name) == current.as_ref())
      .unwrap_or(0);
  }

  /// Indices of the items that match the filter (anywhere in the name,
  /// ignoring case), in list order.
  pub fn matches(&self) -> Vec<usize> {
    let filter = self.filter.to_lowercase();
    (0..self.items.len())
      .filter(|&i| self.items[i].name.to_lowercase().contains(&filter))
      .collect()
  }

  pub fn selected(&self) -> usize {
    self.selected
  }

  /// The matches to show in `rows` rows: the range of indices into
  /// [`Picker::matches`], scrolled so the selection is visible.
  pub fn window(&mut self, rows: usize) -> std::ops::Range<usize> {
    let rows = rows.max(1);
    self.page = rows;
    let n = self.matches().len();
    if self.selected < self.top {
      self.top = self.selected;
    } else if self.selected >= self.top + rows {
      self.top = self.selected + 1 - rows;
    }
    self.top = self.top.min(n.saturating_sub(rows));
    self.top..(self.top + rows).min(n)
  }

  fn move_by(&mut self, by: isize) {
    let n = self.matches().len();
    if n == 0 {
      return;
    }
    self.selected = self.selected.saturating_add_signed(by).min(n - 1);
  }

  pub fn key(&mut self, key: KeyEvent) -> Picked {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    match key.code {
      KeyCode::Esc => return Picked::Cancelled,
      KeyCode::Char('c' | 'g') if ctrl => return Picked::Cancelled,
      KeyCode::Enter => {
        let matches = self.matches();
        if let Some(&i) = matches.get(self.selected) {
          return Picked::Chosen(self.items[i].name.clone());
        }
        let typed = self.filter.trim();
        if self.custom && !typed.is_empty() {
          return Picked::Chosen(typed.to_string());
        }
      }
      KeyCode::Up => self.move_by(-1),
      KeyCode::Char('p') if ctrl => self.move_by(-1),
      KeyCode::Down | KeyCode::Tab => self.move_by(1),
      KeyCode::Char('n') if ctrl => self.move_by(1),
      KeyCode::PageUp => self.move_by(-(self.page as isize)),
      KeyCode::PageDown => self.move_by(self.page as isize),
      KeyCode::Home => self.selected = 0,
      KeyCode::End => self.move_by(isize::MAX),
      KeyCode::Backspace => {
        if self.filter.pop().is_some() {
          self.refiltered();
        }
      }
      KeyCode::Char('u') if ctrl => {
        self.filter.clear();
        self.refiltered();
      }
      KeyCode::Char(c) if !ctrl && !c.is_control() => {
        self.filter.push(c);
        self.refiltered();
      }
      _ => {}
    }
    Picked::Open
  }

  fn refiltered(&mut self) {
    self.top = 0;
    if self.filter.is_empty() {
      self.select_current();
    } else {
      self.selected = 0;
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
  }

  fn typed(p: &mut Picker, text: &str) {
    for c in text.chars() {
      assert_eq!(p.key(key(KeyCode::Char(c))), Picked::Open);
    }
  }

  fn models() -> Picker {
    let mut p = Picker::new("Select a model", "models", Some("gemini"));
    p.set_items(
      [
        "gpt-oss",
        "gemini",
        "Mistral-Medium",
        "mistral-small",
        "llama",
      ]
      .iter()
      .map(|n| Item::new(n, ""))
      .collect(),
    );
    p
  }

  #[test]
  fn starts_on_the_current_item() {
    let mut p = models();
    assert_eq!(p.selected(), 1);
    assert_eq!(p.key(key(KeyCode::Enter)), Picked::Chosen("gemini".into()));
  }

  #[test]
  fn typing_filters_ignoring_case() {
    let mut p = models();
    typed(&mut p, "MIS");
    let names: Vec<&str> = p
      .matches()
      .iter()
      .map(|&i| p.items()[i].name.as_str())
      .collect();
    assert_eq!(names, ["Mistral-Medium", "mistral-small"]);
    assert_eq!(p.selected(), 0);
    p.key(key(KeyCode::Down));
    p.key(key(KeyCode::Down));
    assert_eq!(
      p.key(key(KeyCode::Enter)),
      Picked::Chosen("mistral-small".into())
    );
    // Clearing the filter goes back to the current item.
    for _ in 0..3 {
      p.key(key(KeyCode::Backspace));
    }
    assert_eq!(p.selected(), 1);
  }

  #[test]
  fn no_match_takes_the_typed_name_only_when_allowed() {
    let mut p = models();
    typed(&mut p, "my-own");
    assert_eq!(p.key(key(KeyCode::Enter)), Picked::Open);
    p.custom = true;
    assert_eq!(p.key(key(KeyCode::Enter)), Picked::Chosen("my-own".into()));
  }

  #[test]
  fn paging_and_scrolling() {
    let mut p = Picker::new("t", "x", None);
    p.set_items((0..30).map(|i| Item::new(&format!("i{i}"), "")).collect());
    assert_eq!(p.window(5), 0..5);
    p.key(key(KeyCode::PageDown));
    assert_eq!(p.selected(), 5);
    assert_eq!(p.window(5), 1..6);
    p.key(key(KeyCode::End));
    assert_eq!(p.window(5), 25..30);
    p.key(key(KeyCode::Home));
    assert_eq!(p.window(5), 0..5);
    p.key(key(KeyCode::Up));
    assert_eq!(p.selected(), 0);
  }

  #[test]
  fn escape_cancels() {
    let mut p = models();
    assert_eq!(p.key(key(KeyCode::Esc)), Picked::Cancelled);
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    assert_eq!(p.key(ctrl_c), Picked::Cancelled);
  }

  #[test]
  fn failed_lists_still_take_a_typed_name() {
    let mut p = Picker::new("t", "models", None);
    p.custom = true;
    p.set_error("cannot list models".into());
    assert!(!p.loading);
    typed(&mut p, "gemini");
    assert_eq!(p.key(key(KeyCode::Enter)), Picked::Chosen("gemini".into()));
  }
}
