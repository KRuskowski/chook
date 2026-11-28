//! A list to choose from, filtered by typing: `/model`, `/theme`,
//! `/resume` and others. Rows of `/model` also carry the model's tier and
//! effort levels; ←/→ change the effort of the highlighted row.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::panel::Dot;
use crate::effort::Effort;
use crate::models::Tier;

#[derive(Debug, Clone, PartialEq)]
pub struct Item {
  pub name: String,
  /// A short description shown after the name (may be empty).
  pub about: String,
  /// What choosing the item returns; the name unless set otherwise.
  pub id: String,
  /// More text the filter looks at besides the name (e.g. a folder).
  pub search: String,
  /// The model's tier, for `/model`.
  pub tier: Option<Tier>,
  /// The effort levels the model takes, lowest first.
  pub levels: Vec<Effort>,
  /// Index into `levels` of the level shown.
  pub level: Option<usize>,
  /// A dot in the colour of a state, where the `●` of the item in use
  /// goes (`/workspaces`).
  pub dot: Option<Dot>,
}

impl Item {
  pub fn new(name: &str, about: &str) -> Item {
    Item {
      name: name.to_string(),
      about: about.to_string(),
      id: name.to_string(),
      search: String::new(),
      tier: None,
      levels: Vec::new(),
      level: None,
      dot: None,
    }
  }

  /// The row starts with a dot in the colour of `dot`.
  pub fn with_dot(mut self, dot: Dot) -> Item {
    self.dot = Some(dot);
    self
  }

  /// The item returns `id` when chosen.
  pub fn with_id(mut self, id: &str) -> Item {
    self.id = id.to_string();
    self
  }

  /// The filter also looks at `text`.
  pub fn with_search(mut self, text: &str) -> Item {
    self.search = text.to_string();
    self
  }

  /// A model row: its tier, the levels it takes, and the one shown first
  /// (moved to a level the model takes).
  pub fn with_model(
    mut self,
    tier: Option<Tier>,
    levels: Vec<Effort>,
    shown: Option<Effort>,
  ) -> Item {
    let shown = shown.and_then(|e| Effort::clamp(e, &levels));
    self.level = shown.and_then(|e| levels.iter().position(|&l| l == e));
    self.levels = levels;
    self.tier = tier;
    self
  }

  /// The effort level shown in the row.
  pub fn effort(&self) -> Option<Effort> {
    self.level.and_then(|i| self.levels.get(i).copied())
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
  /// Rows are models: tier, effort meter and price columns.
  pub models: bool,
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
      models: false,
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
      .position(|&i| Some(&self.items[i].id) == current.as_ref())
      .unwrap_or(0);
  }

  /// Indices of the items that match the filter (anywhere in the name or
  /// the extra search text, ignoring case), in list order.
  pub fn matches(&self) -> Vec<usize> {
    let filter = self.filter.to_lowercase();
    (0..self.items.len())
      .filter(|&i| {
        let item = &self.items[i];
        item.name.to_lowercase().contains(&filter)
          || item.search.to_lowercase().contains(&filter)
      })
      .collect()
  }

  /// The item with the id `id`.
  pub fn item(&self, id: &str) -> Option<&Item> {
    self.items.iter().find(|i| i.id == id)
  }

  /// Moves the effort of the highlighted row one level up or down, within
  /// the levels its model takes.
  fn step_effort(&mut self, up: bool) {
    let Some(&i) = self.matches().get(self.selected) else {
      return;
    };
    let item = &mut self.items[i];
    let n = item.levels.len();
    if n == 0 {
      return;
    }
    item.level = Some(match (item.level, up) {
      (None, _) => Effort::clamp(Effort::Medium, &item.levels)
        .and_then(|e| item.levels.iter().position(|&l| l == e))
        .unwrap_or(0),
      (Some(l), true) => (l + 1).min(n - 1),
      (Some(l), false) => l.saturating_sub(1),
    });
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
          return Picked::Chosen(self.items[i].id.clone());
        }
        let typed = self.filter.trim();
        if self.custom && !typed.is_empty() {
          return Picked::Chosen(typed.to_string());
        }
      }
      KeyCode::Left => self.step_effort(false),
      KeyCode::Right => self.step_effort(true),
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
  fn ids_and_search_text() {
    let mut p = Picker::new("Resume", "conversations", None);
    p.set_items(vec![
      Item::new("Parsing TOML", "")
        .with_id("2026-11-27_10-00-00")
        .with_search("~/src/parser"),
      Item::new("Fix the build", "")
        .with_id("2026-11-26_09-00-00")
        .with_search("~/src/web"),
    ]);
    typed(&mut p, "web");
    assert_eq!(p.matches(), [1]);
    assert_eq!(
      p.key(key(KeyCode::Enter)),
      Picked::Chosen("2026-11-26_09-00-00".into())
    );
    assert_eq!(p.item("2026-11-27_10-00-00").unwrap().name, "Parsing TOML");
  }

  #[test]
  fn arrows_change_the_effort_of_the_highlighted_row() {
    use Effort::*;
    let mut p = Picker::new("Select a model", "models", Some("pro"));
    p.models = true;
    p.set_items(vec![
      Item::new("pro", "").with_model(
        Some(Tier::Frontier),
        vec![Low, Medium, High],
        Some(Max),
      ),
      Item::new("llama", "").with_model(Some(Tier::Standard), vec![], None),
      Item::new("flash", "").with_model(None, vec![Low, High], None),
    ]);
    // Max is moved to what the model takes.
    assert_eq!(p.items()[0].effort(), Some(High));
    p.key(key(KeyCode::Right));
    assert_eq!(p.items()[0].effort(), Some(High), "stays at the top");
    p.key(key(KeyCode::Left));
    p.key(key(KeyCode::Left));
    p.key(key(KeyCode::Left));
    assert_eq!(p.items()[0].effort(), Some(Low), "stays at the bottom");
    p.key(key(KeyCode::Right));
    assert_eq!(p.items()[0].effort(), Some(Medium));
    // No levels: the arrows do nothing.
    p.key(key(KeyCode::Down));
    p.key(key(KeyCode::Right));
    assert_eq!(p.items()[1].effort(), None);
    // Nothing shown yet: the first arrow starts near medium.
    p.key(key(KeyCode::Down));
    p.key(key(KeyCode::Right));
    assert_eq!(p.items()[2].effort(), Some(Low));
    p.key(key(KeyCode::Right));
    assert_eq!(p.items()[2].effort(), Some(High));
    assert_eq!(p.key(key(KeyCode::Enter)), Picked::Chosen("flash".into()));
    // The other rows keep their levels.
    assert_eq!(p.item("pro").unwrap().effort(), Some(Medium));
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
