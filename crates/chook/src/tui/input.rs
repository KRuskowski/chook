//! What the keys do in the input box.

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};

use super::history::History;
use super::menu::{Menu, Suggest};
use super::textbox::TextBox;

/// What the caller has to do after a key.
#[derive(Debug, PartialEq)]
pub enum Action {
  None,
  /// Send the text.
  Submit(String),
  /// Leave (Ctrl+D on an empty box).
  Eof,
  /// Open the text in the external editor (Ctrl+G).
  Editor(String),
  /// Clear the screen (Ctrl+L).
  ClearScreen,
  /// Switch to the next permission mode (Shift+Tab).
  CycleMode,
  /// Remove the last attachment (Backspace in an empty box).
  Detach,
  /// Show the whole output of the last command (Ctrl+O).
  ShowOutput,
  /// While the model works: the message queued last back into the box
  /// (Up or Esc on the empty box).
  Withdraw,
  /// While the model works: stop it (Esc on the empty box, nothing
  /// queued).
  Stop,
}

/// Completion candidates shown under the box.
#[derive(Debug, Clone)]
pub struct Completion {
  /// The part of the text the candidates replace.
  pub start: usize,
  pub end: usize,
  pub candidates: Vec<String>,
  /// The candidate in the box, once Tab cycles through them.
  pub index: Option<usize>,
}

/// Ctrl+R.
#[derive(Debug, Clone)]
pub struct Search {
  pub query: String,
  /// The history entry found.
  pub found: Option<usize>,
  /// The text before the search, back on Esc.
  pub saved: TextBox,
}

/// Completes the text with the cursor at the given position: the start of
/// the part to replace, and the candidates.
pub type Complete<'a> = &'a dyn Fn(&str, usize) -> (usize, Vec<String>);

#[derive(Debug, Default)]
pub struct Input {
  pub text: TextBox,
  pub search: Option<Search>,
  pub completion: Option<Completion>,
  /// A short note in place of the status line until the next key.
  pub hint: Option<String>,
  /// Width of the text area, for Up/Down between rows.
  pub width: usize,
  /// Files waiting for the message (their chips are in the box).
  pub chips: usize,
  /// The model works: Enter queues the text (see [`Action::Withdraw`]
  /// and [`Action::Stop`] for Up and Esc).
  pub busy: bool,
  /// Messages queued while the model works.
  pub queued: usize,
  /// Helpers of the session at work while the main agent is idle (on
  /// the main view): Esc and Ctrl+C on the empty box stop them
  /// ([`Action::Stop`]).
  pub helpers: usize,
  /// The list of commands or values under the box while a slash
  /// command is typed (see [`super::menu`]).
  pub menu: Option<Menu>,
  /// The text and busy state the list was made for.
  menu_for: Option<(String, bool)>,
  /// Esc closed the list for this text; it opens again once the text
  /// changes.
  menu_closed: Option<String>,
}

/// True unless the text opens a `"""` block that is not closed yet.
pub type Sendable = fn(&str) -> bool;

impl Input {
  pub fn new(prefill: &str) -> Input {
    Input {
      text: TextBox::new(prefill),
      width: 60,
      ..Input::default()
    }
  }

  /// The text shown in the box: the history entry found while searching.
  pub fn shown<'a>(&'a self, history: &'a History) -> &'a str {
    match &self.search {
      Some(Search { found: Some(i), .. }) => &history.entries()[*i],
      Some(s) => s.saved.text(),
      None => self.text.text(),
    }
  }

  pub fn paste(&mut self, text: &str, history: &mut History) {
    self.completion = None;
    self.hint = None;
    if self.search.is_some() {
      self.accept_search(history);
    }
    history.reset();
    self.text.insert(text);
  }

  /// Makes the list under the box fit the text (asking `suggest` when
  /// the text changed, or the list was still loading). There is a list
  /// only with the cursor at the end of the text, and not while Tab
  /// cycles through completions or the history is searched.
  pub fn sync_menu(&mut self, suggest: Suggest) {
    let text = self.text.text();
    if self.search.is_some()
      || self.completion.is_some()
      || self.text.cursor() != text.len()
      || self.menu_closed.as_deref() == Some(text)
    {
      self.menu = None;
      self.menu_for = None;
      return;
    }
    self.menu_closed = None;
    let now = (text.to_string(), self.busy);
    let loading = self.menu.as_ref().is_some_and(|m| m.loading);
    if self.menu_for.as_ref() == Some(&now) && !loading {
      return;
    }
    let old = self.menu.take();
    let same_text = self.menu_for.as_ref().is_some_and(|f| f.0 == now.0);
    let mut menu = suggest(text, self.busy)
      .filter(|m| !m.entries.is_empty() || m.note.is_some());
    // The same text again (the list arrived, the turn ended): the row
    // chosen stays chosen.
    if let (Some(m), Some(old)) = (&mut menu, old)
      && same_text
      && let Some(label) = old.entries.get(old.selected).map(|e| &e.label)
      && let Some(i) = m.entries.iter().position(|e| &e.label == label)
    {
      m.selected = i;
      m.moved = old.moved;
    }
    self.menu = menu;
    self.menu_for = Some(now);
  }

  /// Handles a key. `complete` lists completions, `suggest` the list
  /// under the box; `sendable` tells whether Enter sends (false inside
  /// an open `"""` block).
  pub fn key(
    &mut self,
    key: KeyEvent,
    history: &mut History,
    complete: Complete,
    suggest: Suggest,
    sendable: Sendable,
  ) -> Action {
    self.sync_menu(suggest);
    let action = match self.menu_key(key) {
      Some(action) => action,
      None => self.edit_key(key, history, complete, sendable),
    };
    self.sync_menu(suggest);
    action
  }

  /// The keys of the list under the box; None for keys it leaves to
  /// the box. ↑↓ (and Ctrl+P, Ctrl+N, Shift+Tab) choose, Tab puts the
  /// choice in, Enter runs it (or puts it in when more has to follow),
  /// Esc closes the list.
  fn menu_key(&mut self, key: KeyEvent) -> Option<Action> {
    let menu = self.menu.as_mut()?;
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let plain = key.modifiers.is_empty();
    let shift = key.modifiers == KeyModifiers::SHIFT;
    match key.code {
      KeyCode::Esc if plain => {
        self.menu_closed = Some(self.text.text().to_string());
        self.menu = None;
        Some(Action::None)
      }
      _ if menu.entries.is_empty() => None,
      KeyCode::Down if plain => {
        menu.step(1);
        Some(Action::None)
      }
      KeyCode::Char('n') if ctrl => {
        menu.step(1);
        Some(Action::None)
      }
      KeyCode::Up if plain => {
        menu.step(-1);
        Some(Action::None)
      }
      KeyCode::Char('p') if ctrl => {
        menu.step(-1);
        Some(Action::None)
      }
      KeyCode::BackTab => {
        menu.step(-1);
        Some(Action::None)
      }
      KeyCode::Tab if shift => {
        menu.step(-1);
        Some(Action::None)
      }
      KeyCode::Tab if plain => {
        self.take_menu_entry();
        Some(Action::None)
      }
      KeyCode::Enter if plain => {
        let typed = &self.text.text()[menu.start..];
        if !menu.enter_takes(typed) {
          return None;
        }
        let runs = menu.entries[menu.selected].runs;
        self.take_menu_entry();
        if !runs {
          return Some(Action::None);
        }
        let line = self.text.text().trim_end().to_string();
        self.text.set("");
        Some(Action::Submit(line))
      }
      _ => None,
    }
  }

  /// Puts the selected row of the list into the text.
  fn take_menu_entry(&mut self) {
    let Some(menu) = self.menu.take() else {
      return;
    };
    let Some(entry) = menu.entries.get(menu.selected) else {
      return;
    };
    let end = self.text.text().len();
    self.text.replace(menu.start..end, &entry.insert);
    self.menu_for = None;
  }

  /// The keys of the box itself.
  fn edit_key(
    &mut self,
    key: KeyEvent,
    history: &mut History,
    complete: Complete,
    sendable: Sendable,
  ) -> Action {
    self.hint = None;
    if self.search.is_some()
      && let Some(action) = self.search_key(key, history)
    {
      return action;
    }
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let alt = key.modifiers.contains(KeyModifiers::ALT);
    let shift = key.modifiers.contains(KeyModifiers::SHIFT);
    // Tab cycles through completions (Shift+Tab backwards); any other
    // key ends that. Without completions, Shift+Tab switches the mode.
    // Terminals send Shift+Tab as BackTab; some, through the keyboard
    // protocol, as Tab with Shift.
    let back_tab =
      key.code == KeyCode::BackTab || (key.code == KeyCode::Tab && shift);
    match key.code {
      _ if back_tab && self.completion.is_none() => {
        return Action::CycleMode;
      }
      _ if back_tab => {
        self.tab(complete, -1);
        return Action::None;
      }
      KeyCode::Tab => {
        self.tab(complete, 1);
        return Action::None;
      }
      KeyCode::Esc if self.completion.is_some() => {
        self.completion = None;
        return Action::None;
      }
      _ => self.completion = None,
    }
    if let Some(action) = self.busy_key(key) {
      return action;
    }
    if let Some(action) = self.helpers_key(key) {
      return action;
    }
    let t = &mut self.text;
    let edits = !matches!(
      key.code,
      KeyCode::Up | KeyCode::Down | KeyCode::Left | KeyCode::Right
    );
    if edits {
      history.reset();
    }
    match key.code {
      KeyCode::Enter if alt || shift || ctrl => t.insert("\n"),
      KeyCode::Enter => {
        if sendable(t.text()) {
          let text = t.text().to_string();
          t.set("");
          return Action::Submit(text);
        }
        t.insert("\n");
      }
      KeyCode::Char('j') if ctrl => t.insert("\n"),
      KeyCode::Char('c') if ctrl => {
        if t.is_empty() {
          self.hint = Some("press Ctrl+D or type /exit to leave".into());
        } else {
          t.set("");
        }
      }
      KeyCode::Char('d') if ctrl => {
        if t.is_empty() {
          return Action::Eof;
        }
        t.delete();
      }
      KeyCode::Char('g') if ctrl => return Action::Editor(t.text().into()),
      KeyCode::Char('l') if ctrl => return Action::ClearScreen,
      KeyCode::Char('o') if ctrl => return Action::ShowOutput,
      KeyCode::Char('r') if ctrl => {
        self.search = Some(Search {
          query: String::new(),
          found: None,
          saved: t.clone(),
        });
      }
      KeyCode::Char('a') if ctrl => t.home(),
      KeyCode::Char('e') if ctrl => t.end(),
      KeyCode::Char('b') if ctrl => t.left(),
      KeyCode::Char('f') if ctrl => t.right(),
      KeyCode::Char('h') if ctrl => t.backspace(),
      KeyCode::Char('w') if ctrl => t.delete_word_before(),
      KeyCode::Char('u') if ctrl => t.kill_to_start(),
      KeyCode::Char('k') if ctrl => t.kill_to_end(),
      KeyCode::Char('p') if ctrl => self.up(history),
      KeyCode::Char('n') if ctrl => self.down(history),
      KeyCode::Char('b') if alt => t.word_left(),
      KeyCode::Char('f') if alt => t.word_right(),
      KeyCode::Char('d') if alt => t.delete_word_after(),
      KeyCode::Char(c) if !ctrl && !alt => {
        let mut buf = [0; 4];
        t.insert(c.encode_utf8(&mut buf));
      }
      KeyCode::Backspace if t.is_empty() && self.chips > 0 => {
        return Action::Detach;
      }
      KeyCode::Backspace if alt || ctrl => t.delete_word_before(),
      KeyCode::Backspace => t.backspace(),
      KeyCode::Delete => t.delete(),
      KeyCode::Left if alt || ctrl => t.word_left(),
      KeyCode::Right if alt || ctrl => t.word_right(),
      KeyCode::Left => t.left(),
      KeyCode::Right => t.right(),
      KeyCode::Home => t.home(),
      KeyCode::End => t.end(),
      KeyCode::Up => self.up(history),
      KeyCode::Down => self.down(history),
      _ => {}
    }
    Action::None
  }

  /// Esc and Ctrl+C on the empty box while the main agent is idle and
  /// its helpers work: Stop, as during an answer. With text in the box
  /// they keep their usual meaning (Ctrl+C empties it first).
  fn helpers_key(&mut self, key: KeyEvent) -> Option<Action> {
    if self.busy || self.helpers == 0 || !self.text.is_empty() {
      return None;
    }
    let ctrl_c =
      key.code == KeyCode::Char('c') && key.modifiers == KeyModifiers::CONTROL;
    let esc = key.code == KeyCode::Esc && key.modifiers.is_empty();
    (ctrl_c || esc).then_some(Action::Stop)
  }

  /// Up and Esc while the model works. On the empty box, Up takes the
  /// last queued message back (history otherwise), and Esc takes it back
  /// too, or stops the model when nothing is queued. With text in the
  /// box Esc does nothing but say so: the text is never lost by it.
  fn busy_key(&mut self, key: KeyEvent) -> Option<Action> {
    if !self.busy || !key.modifiers.is_empty() {
      return None;
    }
    let empty = self.text.is_empty();
    match key.code {
      KeyCode::Up if empty && self.queued > 0 => Some(Action::Withdraw),
      KeyCode::Esc if empty && self.queued > 0 => Some(Action::Withdraw),
      KeyCode::Esc if empty => Some(Action::Stop),
      KeyCode::Esc => {
        self.hint = Some(
          "Esc on the empty box stops the answer · Ctrl+C empties the box"
            .into(),
        );
        Some(Action::None)
      }
      _ => None,
    }
  }

  /// Up: the row above, or the previous history entry on the first row.
  /// A command from the history shows no list: Up goes on through it.
  fn up(&mut self, history: &mut History) {
    if !self.text.up(self.width)
      && let Some(entry) = history.prev(self.text.text())
    {
      let entry = entry.to_string();
      self.text.set(&entry);
      self.menu_closed = Some(entry);
    }
  }

  fn down(&mut self, history: &mut History) {
    if !self.text.down(self.width)
      && let Some(entry) = history.next()
    {
      self.text.set(&entry);
      self.menu_closed = Some(entry);
    }
  }

  fn tab(&mut self, complete: Complete, by: isize) {
    if let Some(c) = &mut self.completion {
      let n = c.candidates.len();
      let next = match c.index {
        None if by > 0 => 0,
        None => n - 1,
        Some(i) => (i as isize + by).rem_euclid(n as isize) as usize,
      };
      c.index = Some(next);
      let range = c.start..c.end;
      let candidate = c.candidates[next].clone();
      self.text.replace(range, &candidate);
      if let Some(c) = &mut self.completion {
        c.end = c.start + candidate.len();
      }
      return;
    }
    let cursor = self.text.cursor();
    let (start, candidates) = complete(self.text.text(), cursor);
    match candidates.len() {
      0 => self.hint = Some("nothing to complete".into()),
      1 => self.text.replace(start..cursor, &candidates[0]),
      _ => {
        let prefix = common_prefix(&candidates);
        let typed = &self.text.text()[start..cursor];
        let end = if prefix.len() > typed.len() && prefix.starts_with(typed) {
          self.text.replace(start..cursor, &prefix);
          start + prefix.len()
        } else {
          cursor
        };
        self.completion = Some(Completion {
          start,
          end,
          candidates,
          index: None,
        });
      }
    }
  }

  /// Keys while searching; None when the key ends the search and should
  /// then be handled as usual.
  fn search_key(
    &mut self,
    key: KeyEvent,
    history: &mut History,
  ) -> Option<Action> {
    let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
    let s = self.search.as_mut().expect("searching");
    match key.code {
      KeyCode::Char('r') if ctrl => {
        if let Some(older) = history.search(&s.query, s.found) {
          s.found = Some(older);
        } else {
          self.hint = Some("no older match".into());
        }
      }
      KeyCode::Char('c' | 'g') if ctrl => {
        self.text = s.saved.clone();
        self.search = None;
      }
      KeyCode::Esc => {
        self.text = s.saved.clone();
        self.search = None;
      }
      KeyCode::Backspace => {
        s.query.pop();
        s.found = history.search(&s.query, None);
      }
      KeyCode::Char(c) if !ctrl && !c.is_control() => {
        s.query.push(c);
        s.found = history.search(&s.query, None);
      }
      KeyCode::Enter => self.accept_search(history),
      _ => {
        self.accept_search(history);
        return None;
      }
    }
    Some(Action::None)
  }

  fn accept_search(&mut self, history: &History) {
    if let Some(s) = self.search.take() {
      match s.found {
        Some(i) => self.text.set(&history.entries()[i]),
        None => self.text = s.saved,
      }
    }
  }
}

fn common_prefix(words: &[String]) -> String {
  let Some(first) = words.first() else {
    return String::new();
  };
  let mut end = first.len();
  for w in &words[1..] {
    end = first
      .char_indices()
      .zip(w.chars())
      .take_while(|((_, a), b)| a == b)
      .last()
      .map_or(0, |((i, a), _)| i + a.len_utf8())
      .min(end);
  }
  first[..end].to_string()
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::tui::menu::{Entry, no_menu};

  fn key(code: KeyCode) -> KeyEvent {
    KeyEvent::new(code, KeyModifiers::NONE)
  }

  fn ctrl(c: char) -> KeyEvent {
    KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
  }

  fn no_completion(_: &str, pos: usize) -> (usize, Vec<String>) {
    (pos, Vec::new())
  }

  fn commands(line: &str, pos: usize) -> (usize, Vec<String>) {
    let names = ["/model", "/models", "/help"];
    let found = names
      .iter()
      .filter(|n| n.starts_with(&line[..pos]))
      .map(|n| n.to_string())
      .collect();
    (0, found)
  }

  fn always(_: &str) -> bool {
    true
  }

  fn entry(label: &str, insert: &str, runs: bool) -> Entry {
    Entry {
      label: label.into(),
      insert: insert.into(),
      runs,
      ..Entry::default()
    }
  }

  /// A small stand-in for the chat's list: three commands, and models
  /// after `/model `.
  fn slash(text: &str, busy: bool) -> Option<Menu> {
    if let Some(typed) = text.strip_prefix("/model ") {
      let entries: Vec<Entry> = ["gemini-pro", "gpt-oss"]
        .iter()
        .filter(|m| m.starts_with(typed))
        .map(|m| entry(m, m, true))
        .collect();
      return Some(Menu {
        start: "/model ".len(),
        entries,
        command: Some("model".into()),
        ..Menu::default()
      });
    }
    if !text.starts_with('/') || text.contains(' ') {
      return None;
    }
    let names = [("/model", true), ("/help", true), ("/rename", false)];
    let entries = names
      .iter()
      .filter(|(n, _)| n.starts_with(text))
      .map(|(n, runs)| Entry {
        after_turn: busy && *n != "/help",
        ..entry(n, &format!("{n} "), *runs)
      })
      .collect();
    Some(Menu {
      entries,
      names: true,
      exact: names.iter().any(|(n, _)| *n == text),
      ..Menu::default()
    })
  }

  fn blocks(text: &str) -> bool {
    !text.starts_with("\"\"\"") || text.len() > 3 && text.ends_with("\"\"\"")
  }

  struct Box {
    input: Input,
    history: History,
  }

  impl Box {
    fn new(history: &[&str]) -> Box {
      Box {
        input: Input::new(""),
        history: History::from(history),
      }
    }

    fn press(&mut self, k: KeyEvent) -> Action {
      self
        .input
        .key(k, &mut self.history, &commands, &no_menu, blocks)
    }

    /// With the list under the box.
    fn with_menu(&mut self, k: KeyEvent) -> Action {
      self
        .input
        .key(k, &mut self.history, &commands, &slash, blocks)
    }

    fn typed_menu(&mut self, text: &str) {
      for c in text.chars() {
        assert_eq!(self.with_menu(key(KeyCode::Char(c))), Action::None);
      }
    }

    fn rows(&self) -> Vec<String> {
      let m = self.input.menu.as_ref().expect("a list");
      m.entries.iter().map(|e| e.label.clone()).collect()
    }

    fn chosen(&self) -> String {
      let m = self.input.menu.as_ref().expect("a list");
      m.entries[m.selected].label.clone()
    }

    fn typed(&mut self, text: &str) {
      for c in text.chars() {
        assert_eq!(self.press(key(KeyCode::Char(c))), Action::None);
      }
    }

    fn text(&self) -> &str {
      self.input.text.text()
    }
  }

  #[test]
  fn enter_sends_and_alt_enter_breaks_the_line() {
    let mut b = Box::new(&[]);
    b.typed("hello");
    let alt = KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT);
    assert_eq!(b.press(alt), Action::None);
    let shift = KeyEvent::new(KeyCode::Enter, KeyModifiers::SHIFT);
    assert_eq!(b.press(shift), Action::None);
    b.typed("x");
    assert_eq!(b.press(ctrl('j')), Action::None);
    assert_eq!(
      b.press(key(KeyCode::Enter)),
      Action::Submit("hello\n\nx\n".into())
    );
    assert_eq!(b.text(), "");
  }

  #[test]
  fn enter_inside_a_block_breaks_the_line() {
    let mut b = Box::new(&[]);
    b.typed("\"\"\"");
    assert_eq!(b.press(key(KeyCode::Enter)), Action::None);
    b.typed("code");
    assert_eq!(b.press(key(KeyCode::Enter)), Action::None);
    b.typed("\"\"\"");
    assert_eq!(
      b.press(key(KeyCode::Enter)),
      Action::Submit("\"\"\"\ncode\n\"\"\"".into())
    );
  }

  #[test]
  fn ctrl_c_clears_then_hints_and_ctrl_d_leaves() {
    let mut b = Box::new(&[]);
    b.typed("oops");
    assert_eq!(b.press(ctrl('d')), Action::None);
    assert_eq!(b.press(ctrl('c')), Action::None);
    assert_eq!(b.text(), "");
    assert!(b.input.hint.is_none());
    b.press(ctrl('c'));
    assert!(b.input.hint.as_deref().unwrap().contains("Ctrl+D"));
    b.typed("a");
    assert!(b.input.hint.is_none(), "any key clears the hint");
    b.press(ctrl('u'));
    assert_eq!(b.press(ctrl('d')), Action::Eof);
  }

  #[test]
  fn ctrl_g_hands_the_text_to_the_editor() {
    let mut b = Box::new(&[]);
    b.typed("draft");
    assert_eq!(b.press(ctrl('g')), Action::Editor("draft".into()));
  }

  #[test]
  fn up_and_down_browse_history() {
    let mut b = Box::new(&["first", "second"]);
    b.typed("new");
    b.press(key(KeyCode::Up));
    assert_eq!(b.text(), "second");
    b.press(key(KeyCode::Up));
    assert_eq!(b.text(), "first");
    b.press(key(KeyCode::Down));
    b.press(key(KeyCode::Down));
    assert_eq!(b.text(), "new");
  }

  #[test]
  fn reverse_search() {
    let mut b = Box::new(&["cargo test", "ls -la", "cargo build"]);
    b.typed("draft");
    b.press(ctrl('r'));
    b.typed("cargo");
    assert_eq!(b.input.shown(&b.history), "cargo build");
    b.press(ctrl('r'));
    assert_eq!(b.input.shown(&b.history), "cargo test");
    b.press(ctrl('r'));
    assert_eq!(b.input.hint.as_deref(), Some("no older match"));
    assert_eq!(b.press(key(KeyCode::Enter)), Action::None);
    assert_eq!(b.text(), "cargo test");
    // Esc goes back to what was typed before.
    b.press(ctrl('r'));
    b.typed("ls");
    b.press(key(KeyCode::Esc));
    assert_eq!(b.text(), "cargo test");
  }

  #[test]
  fn tab_completes_and_cycles() {
    let mut b = Box::new(&[]);
    b.typed("/he");
    b.press(key(KeyCode::Tab));
    assert_eq!(b.text(), "/help");
    b.press(ctrl('u'));
    b.typed("/mo");
    b.press(key(KeyCode::Tab));
    // The common prefix is filled in and the choices are shown.
    assert_eq!(b.text(), "/model");
    assert_eq!(b.input.completion.as_ref().unwrap().candidates.len(), 2);
    b.press(key(KeyCode::Tab));
    assert_eq!(b.text(), "/model");
    b.press(key(KeyCode::Tab));
    assert_eq!(b.text(), "/models");
    b.press(key(KeyCode::Tab));
    assert_eq!(b.text(), "/model");
    // Typing ends the cycling.
    b.typed(" ");
    assert!(b.input.completion.is_none());
    assert_eq!(b.text(), "/model ");
  }

  #[test]
  fn shift_tab_switches_the_mode_unless_completing() {
    let mut b = Box::new(&[]);
    b.typed("draft");
    let back = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
    assert_eq!(b.press(back), Action::CycleMode);
    // The keyboard protocol path: Tab with Shift.
    let shift_tab = KeyEvent::new(KeyCode::Tab, KeyModifiers::SHIFT);
    assert_eq!(b.press(shift_tab), Action::CycleMode);
    assert_eq!(b.text(), "draft", "the text stays");
    // While completions are shown, it goes back through them.
    b.press(ctrl('u'));
    b.typed("/mo");
    b.press(key(KeyCode::Tab));
    b.press(key(KeyCode::Tab));
    assert_eq!(b.text(), "/model");
    assert_eq!(b.press(back), Action::None);
    assert_eq!(b.text(), "/models");
  }

  #[test]
  fn nothing_to_complete_says_so() {
    let mut input = Input::new("hello");
    let mut h = History::default();
    let tab = key(KeyCode::Tab);
    input.key(tab, &mut h, &no_completion, &no_menu, always);
    assert_eq!(input.hint.as_deref(), Some("nothing to complete"));
  }

  #[test]
  fn pastes_keep_their_line_breaks() {
    let mut input = Input::new("");
    let mut h = History::default();
    input.paste("one\r\ntwo\n", &mut h);
    assert_eq!(input.text.text(), "one\ntwo\n");
  }

  #[test]
  fn prefixes() {
    let words =
      |w: &[&str]| -> Vec<String> { w.iter().map(|s| s.to_string()).collect() };
    assert_eq!(common_prefix(&words(&["/model", "/models"])), "/model");
    assert_eq!(common_prefix(&words(&["abc", "abd", "x"])), "");
    assert_eq!(common_prefix(&words(&["äb", "äc"])), "ä");
  }

  #[test]
  fn while_busy_up_and_esc_take_queued_messages_back_or_stop() {
    let mut b = Box::new(&["older"]);
    b.input.busy = true;
    // Nothing queued: Up is history, Esc stops.
    assert_eq!(b.press(key(KeyCode::Up)), Action::None);
    assert_eq!(b.text(), "older");
    b.input.text.set("");
    assert_eq!(b.press(key(KeyCode::Esc)), Action::Stop);
    // Queued: both take the last one back, on the empty box only.
    b.input.queued = 2;
    assert_eq!(b.press(key(KeyCode::Up)), Action::Withdraw);
    assert_eq!(b.press(key(KeyCode::Esc)), Action::Withdraw);
    b.typed("draft");
    assert_eq!(b.press(key(KeyCode::Esc)), Action::None);
    assert_eq!(b.text(), "draft", "Esc never drops typed text");
    assert!(b.input.hint.as_deref().unwrap().contains("Ctrl+C"));
    // Enter still submits: the chat queues it.
    assert_eq!(b.press(key(KeyCode::Enter)), Action::Submit("draft".into()));
    // An open completion takes Esc first.
    b.typed("/mo");
    assert_eq!(b.press(key(KeyCode::Tab)), Action::None);
    assert_eq!(b.press(key(KeyCode::Esc)), Action::None);
    assert!(b.input.completion.is_none());
    // Not busy: neither does anything special.
    let mut idle = Box::new(&[]);
    idle.input.queued = 1;
    assert_eq!(idle.press(key(KeyCode::Esc)), Action::None);
    assert_eq!(idle.press(key(KeyCode::Up)), Action::None);
  }

  #[test]
  fn esc_and_ctrl_c_stop_helpers_that_work_while_the_answer_is_done() {
    let ctrl_c = KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL);
    let mut b = Box::new(&[]);
    // No helper at work: Ctrl+C on the empty box only says how to leave.
    assert_eq!(b.press(ctrl_c), Action::None);
    assert!(b.input.hint.as_deref().unwrap().contains("Ctrl+D"));
    assert_eq!(b.press(key(KeyCode::Esc)), Action::None);
    // Two at work: both keys stop them.
    b.input.helpers = 2;
    assert_eq!(b.press(key(KeyCode::Esc)), Action::Stop);
    assert_eq!(b.press(ctrl_c), Action::Stop);
    // Text in the box goes first: Ctrl+C empties it, Esc leaves it.
    b.typed("draft");
    assert_eq!(b.press(key(KeyCode::Esc)), Action::None);
    assert_eq!(b.text(), "draft");
    assert_eq!(b.press(ctrl_c), Action::None);
    assert_eq!(b.text(), "");
    assert_eq!(b.press(ctrl_c), Action::Stop);
    // The list under the box takes Esc first.
    b.typed("/mo");
    assert_eq!(b.press(key(KeyCode::Esc)), Action::None);
  }

  #[test]
  fn slash_opens_the_list_and_typing_filters_it() {
    let mut b = Box::new(&[]);
    b.typed_menu("/");
    assert_eq!(b.rows(), ["/model", "/help", "/rename"]);
    b.typed_menu("he");
    assert_eq!(b.rows(), ["/help"]);
    // No list for a message, nor with the cursor before the end.
    b.with_menu(ctrl('u'));
    b.typed_menu("hello");
    assert!(b.input.menu.is_none());
    b.with_menu(ctrl('u'));
    b.typed_menu("/mo");
    b.with_menu(key(KeyCode::Left));
    assert!(b.input.menu.is_none());
  }

  #[test]
  fn arrows_and_ctrl_n_p_move_in_the_list() {
    let mut b = Box::new(&["older"]);
    b.typed_menu("/");
    b.with_menu(key(KeyCode::Down));
    assert_eq!(b.chosen(), "/help");
    b.with_menu(ctrl('n'));
    assert_eq!(b.chosen(), "/rename");
    b.with_menu(ctrl('n'));
    assert_eq!(b.chosen(), "/model", "round again");
    b.with_menu(ctrl('p'));
    assert_eq!(b.chosen(), "/rename");
    b.with_menu(key(KeyCode::Up));
    assert_eq!(b.chosen(), "/help");
    let back = KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT);
    assert_eq!(b.with_menu(back), Action::None, "not the next mode");
    assert_eq!(b.chosen(), "/model");
    assert_eq!(b.text(), "/", "the history stays out of it");
  }

  #[test]
  fn tab_puts_the_command_in_and_the_list_turns_to_its_values() {
    let mut b = Box::new(&[]);
    b.typed_menu("/mo");
    assert_eq!(b.with_menu(key(KeyCode::Tab)), Action::None);
    assert_eq!(b.text(), "/model ");
    assert_eq!(b.rows(), ["gemini-pro", "gpt-oss"]);
    b.typed_menu("gp");
    b.with_menu(key(KeyCode::Tab));
    assert_eq!(b.text(), "/model gpt-oss");
  }

  #[test]
  fn enter_runs_or_completes() {
    let mut b = Box::new(&[]);
    // A command without required arguments runs.
    b.typed_menu("/he");
    assert_eq!(
      b.with_menu(key(KeyCode::Enter)),
      Action::Submit("/help".into())
    );
    assert_eq!(b.text(), "");
    // One that needs an argument is put in for it.
    b.typed_menu("/re");
    assert_eq!(b.with_menu(key(KeyCode::Enter)), Action::None);
    assert_eq!(b.text(), "/rename ");
    b.with_menu(ctrl('u'));
    // `/model ` with Enter is `/model`: its own list.
    b.typed_menu("/model ");
    assert_eq!(
      b.with_menu(key(KeyCode::Enter)),
      Action::Submit("/model ".into())
    );
    // A value chosen with the keys runs with the command.
    b.typed_menu("/model ");
    b.with_menu(key(KeyCode::Down));
    assert_eq!(
      b.with_menu(key(KeyCode::Enter)),
      Action::Submit("/model gpt-oss".into())
    );
    // A whole name typed: sent as typed.
    b.typed_menu("/model");
    assert_eq!(
      b.with_menu(key(KeyCode::Enter)),
      Action::Submit("/model".into())
    );
  }

  #[test]
  fn esc_closes_the_list_until_the_text_changes() {
    let mut b = Box::new(&[]);
    b.input.busy = true;
    b.typed_menu("/mo");
    assert_eq!(b.with_menu(key(KeyCode::Esc)), Action::None, "not Stop");
    assert!(b.input.menu.is_none());
    assert_eq!(b.text(), "/mo");
    b.typed_menu("d");
    assert_eq!(b.rows(), ["/model"]);
    assert!(b.input.menu.as_ref().unwrap().entries[0].after_turn);
  }

  #[test]
  fn a_command_from_the_history_shows_no_list() {
    let mut b = Box::new(&["/model", "/help"]);
    b.with_menu(key(KeyCode::Up));
    assert_eq!(b.text(), "/help");
    assert!(b.input.menu.is_none());
    b.with_menu(key(KeyCode::Up));
    assert_eq!(b.text(), "/model", "Up goes on through the history");
  }
}
