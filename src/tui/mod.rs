//! The interactive chat's input: a box at the bottom of the terminal with
//! a status line under it, and pickers for `/model`, `/theme`, `/resume`
//! and others.
//!
//! The box and status line are a fixed footer. The terminal's scroll
//! region is set to the rows above it, so everything chook prints (answers,
//! the spinner, tool calls, the approval prompt) scrolls there, and lines
//! leaving the top go into the terminal's own scrollback as usual. The
//! footer is drawn with absolute positions, wrapped in save/restore of the
//! cursor, so output never has to make way for it.
//!
//! The terminal's cursor always stays at the end of the output. The cursor
//! in the box is drawn as a reversed cell, which is what lets the footer be
//! redrawn at any time (even while an answer streams in, after a resize)
//! without moving the output. Only the cells that changed are written:
//! typing a letter costs a few dozen bytes.
//!
//! On a very small terminal the box is drawn the old way instead, in a
//! region right below the output that is cleared before chook prints.

mod cells;
mod history;
pub mod input;
pub mod picker;
pub mod status;
pub mod textbox;
pub mod view;

use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crossterm::cursor::{Hide, MoveToColumn, MoveUp, Show};
use crossterm::event::{self, Event, KeyEvent, KeyEventKind};
use crossterm::terminal::{self, BeginSynchronizedUpdate, Clear, ClearType};
use crossterm::{execute, queue};

use crate::chat::stdout_colors;
use crate::fun::{self, Mascot};
use crate::trace;
use crate::ui;
use cells::{Cell, cells, diff_row, put_cursor};
use history::History;
use input::{Action, Input};
pub use picker::{Item, Picked, Picker};
pub use status::Status;
use view::{Look, View};

/// How often the status line is checked for changes while waiting.
const REFRESH: Duration = Duration::from_millis(250);
/// Animation speed of the mascot and the picker's spinner.
const TICK: Duration = Duration::from_millis(80);
/// Rows the conversation keeps above the footer, at least.
const MIN_OUTPUT_ROWS: usize = 3;
/// Below this many rows, the box is drawn inline instead of fixed.
const MIN_FIXED_ROWS: usize = 10;
/// Below this many rows, there is no status line.
const MIN_STATUS_ROWS: usize = 14;

const SAVE: &str = "\x1b7";
const RESTORE: &str = "\x1b8";
/// Moves the cursor down a row, scrolling at the bottom of the region,
/// without going back to the first column.
const INDEX: &str = "\x1bD";
const SYNC_ON: &str = "\x1b[?2026h";
const SYNC_OFF: &str = "\x1b[?2026l";

/// What came out of the input box.
#[derive(Debug, PartialEq)]
pub enum Read {
  /// Text to send (may be empty or a command).
  Line(String),
  /// Ctrl+D on an empty box.
  Eof,
  /// Ctrl+G: edit this text in the external editor.
  Editor(String),
}

/// What the input box asks of the chat.
pub struct Hooks<'a> {
  /// The status line's content, asked again now and then.
  pub status: &'a dyn Fn() -> Status,
  /// Tab completion (see `repl::complete_input`).
  pub complete: input::Complete<'a>,
  /// False while the text opens a `"""` block that is not closed yet.
  pub sendable: fn(&str) -> bool,
  /// Lines to print above the box (e.g. finished helpers), if any.
  pub pending: &'a dyn Fn() -> bool,
  pub print_pending: &'a dyn Fn(),
  /// Shift+Tab: switches to the next mode; the text says what happened.
  pub cycle_mode: &'a dyn Fn() -> String,
}

/// Writes `bytes` to the terminal in one go, with stdout and stderr held so
/// that nothing else (the answer, the spinner) lands in the middle.
fn emit(bytes: &str) -> io::Result<()> {
  if bytes.is_empty() {
    return Ok(());
  }
  let stdout = io::stdout();
  let mut out = stdout.lock();
  let _err = io::stderr().lock();
  let start = Instant::now();
  out.write_all(bytes.as_bytes())?;
  let written = start.elapsed().as_micros();
  out.flush()?;
  let flushed = start.elapsed().as_micros();
  trace::event(|| {
    format!(
      "wrote {} bytes in {written} us, flushed after {flushed} us",
      bytes.len()
    )
  });
  Ok(())
}

/// The fixed footer at the bottom of the terminal.
#[derive(Debug, Default)]
struct Footer {
  /// The scroll region is set and the footer is drawn.
  on: bool,
  cols: usize,
  rows: usize,
  height: usize,
  /// The cells on screen, per footer row.
  last: Vec<Vec<Cell>>,
  /// The box has the keyboard (resizes are handled by the input loop).
  input: bool,
  /// What the footer shows while chook prints, for redrawing it after a
  /// resize then: the status and the mascot's face.
  idle: Option<(Status, Option<String>)>,
}

impl Footer {
  fn top(&self) -> usize {
    self.rows - self.height
  }

  /// Makes the footer `k` rows high on a terminal `cols` by `rows`: sets
  /// up the scroll region, making room below the output first.
  fn layout(&mut self, k: usize, cols: usize, rows: usize, buf: &mut String) {
    let k = k.min(rows.saturating_sub(MIN_OUTPUT_ROWS)).max(1);
    if self.on && (cols != self.cols || rows != self.rows) {
      // Resized: the old footer may have moved or been rewrapped, but it
      // is below the output; clear from there and start over.
      buf.push_str(&format!("{SAVE}\x1b[r{RESTORE}\x1b[J"));
      self.on = false;
      trace::event(|| format!("resized to {cols}x{rows}"));
    }
    if !self.on {
      make_room(k, buf);
      buf.push_str(&format!("{SAVE}\x1b[1;{}r{RESTORE}\x1b[J", rows - k));
      self.on = true;
      self.cols = cols;
      self.rows = rows;
      self.height = k;
      self.last.clear();
      return;
    }
    if k == self.height {
      return;
    }
    if k > self.height {
      make_room(k - self.height, buf);
      buf.push_str(&format!("{SAVE}\x1b[1;{}r{RESTORE}", rows - k));
    } else {
      let old_top = self.top();
      buf.push_str(&format!("{SAVE}\x1b[1;{}r", rows - k));
      for y in old_top..rows - k {
        buf.push_str(&format!("\x1b[{};1H\x1b[2K", y + 1));
      }
      buf.push_str(RESTORE);
    }
    self.height = k;
    self.last.clear();
  }

  /// Draws `lines` (exactly the footer's height), writing only the cells
  /// that changed; `cursor` is the box's cursor (row, column).
  fn paint(
    &mut self,
    lines: &[String],
    cursor: Option<(usize, usize)>,
    buf: &mut String,
  ) {
    let mut new: Vec<Vec<Cell>> =
      lines.iter().take(self.height).map(|l| cells(l)).collect();
    if let Some((r, c)) = cursor
      && let Some(row) = new.get_mut(r)
    {
      put_cursor(row, c);
    }
    let fresh = self.last.is_empty();
    let top = self.top();
    let mut body = String::new();
    let mut changed = 0;
    for (i, row) in new.iter().enumerate() {
      let y = top + i;
      if fresh {
        body.push_str(&format!("\x1b[{};1H\x1b[2K", y + 1));
      }
      let old = if fresh { &[][..] } else { &self.last[i][..] };
      let d = diff_row(y, old, row);
      if !d.is_empty() {
        changed += 1;
        body.push_str(&d);
      }
    }
    self.last = new;
    if body.is_empty() {
      return;
    }
    let sync = changed > 1;
    if sync {
      buf.push_str(SYNC_ON);
    }
    buf.push_str(SAVE);
    buf.push_str(&body);
    buf.push_str(RESTORE);
    if sync {
      buf.push_str(SYNC_OFF);
    }
  }

  /// Gives the whole terminal back: no scroll region, no footer. The
  /// footer rows are blanked one by one before the rest below the cursor
  /// is cleared: with the cursor in the top-left corner (nothing printed
  /// yet, e.g. after the list of `chook --resume`), clearing a screen
  /// that still shows the footer makes tmux copy it into the scrollback.
  fn teardown(&mut self, buf: &mut String) {
    if self.on {
      buf.push_str(&format!("{SAVE}\x1b[r"));
      for y in self.top()..self.rows {
        buf.push_str(&format!("\x1b[{};1H\x1b[2K", y + 1));
      }
      buf.push_str(&format!("{RESTORE}\x1b[J"));
      self.on = false;
      self.last.clear();
    }
    buf.push_str("\x1b[?25h");
  }
}

/// Moves the output `k` rows up if it would otherwise be covered by a
/// footer of that height; the cursor stays on its row of text.
fn make_room(k: usize, buf: &mut String) {
  if k == 0 {
    return;
  }
  buf.push_str(&INDEX.repeat(k));
  buf.push_str(&format!("\x1b[{k}A"));
}

/// The lines below the output in the inline fallback (small terminals),
/// drawn with relative cursor movements.
#[derive(Debug, Default)]
struct Region {
  /// Rows from the top of the region to the cursor.
  cursor_row: usize,
  height: usize,
  drawn: bool,
}

impl Region {
  fn draw(&mut self, out: &mut impl Write, view: &View) -> io::Result<()> {
    queue!(out, BeginSynchronizedUpdate, Hide)?;
    self.go_top(out)?;
    for (i, line) in view.lines.iter().enumerate() {
      if i > 0 {
        out.write_all(b"\r\n")?;
      }
      out.write_all(line.as_bytes())?;
      queue!(out, Clear(ClearType::UntilNewLine))?;
    }
    queue!(out, Clear(ClearType::FromCursorDown))?;
    let last = view.lines.len().saturating_sub(1);
    let (row, col) = view.cursor.unwrap_or((last, 0));
    if last > row {
      queue!(out, MoveUp((last - row) as u16))?;
    }
    queue!(out, MoveToColumn(col as u16))?;
    if view.cursor.is_some() {
      queue!(out, Show)?;
    }
    queue!(out, terminal::EndSynchronizedUpdate)?;
    out.flush()?;
    self.cursor_row = row;
    self.height = view.lines.len();
    self.drawn = true;
    Ok(())
  }

  fn go_top(&self, out: &mut impl Write) -> io::Result<()> {
    if self.drawn && self.cursor_row > 0 {
      queue!(out, MoveUp(self.cursor_row as u16))?;
    }
    queue!(out, MoveToColumn(0))
  }

  /// Removes the region; the cursor is left where it began. Line by
  /// line: clearing the screen from its top-left corner makes some
  /// terminals (tmux) keep a copy of it in the scrollback.
  fn clear(&mut self, out: &mut impl Write) -> io::Result<()> {
    if self.drawn {
      self.go_top(out)?;
      for i in 0..self.height {
        if i > 0 {
          queue!(out, crossterm::cursor::MoveDown(1))?;
        }
        queue!(out, Clear(ClearType::CurrentLine))?;
      }
      if self.height > 1 {
        queue!(out, MoveUp((self.height - 1) as u16))?;
      }
      queue!(out, Show)?;
      out.flush()?;
    }
    self.drawn = false;
    self.cursor_row = 0;
    Ok(())
  }
}

/// The terminal in raw mode with bracketed paste (and, on Unix, the
/// keyboard protocol that tells Shift+Enter from Enter, where the terminal
/// has it), until dropped.
struct Raw {
  keyboard: bool,
}

/// Whether the terminal speaks the keyboard protocol; asked once (the
/// terminal answers right away, also when it does not have it).
#[cfg(unix)]
fn keyboard_protocol() -> bool {
  static KNOWN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
  *KNOWN.get_or_init(|| {
    let start = Instant::now();
    let yes = terminal::supports_keyboard_enhancement().unwrap_or(false);
    let took = start.elapsed().as_micros();
    trace::event(|| format!("query keyboard protocol: {yes}, {took} us"));
    yes
  })
}

impl Raw {
  fn enter() -> io::Result<Raw> {
    // Raw mode remembers the settings to go back to: echo on.
    set_echo(true);
    terminal::enable_raw_mode()?;
    let mut out = io::stdout();
    let _ = execute!(out, event::EnableBracketedPaste);
    #[cfg(unix)]
    let keyboard = keyboard_protocol()
      && execute!(
        out,
        event::PushKeyboardEnhancementFlags(
          event::KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES
        )
      )
      .is_ok();
    #[cfg(not(unix))]
    let keyboard = false;
    Ok(Raw { keyboard })
  }
}

impl Drop for Raw {
  fn drop(&mut self) {
    let mut out = io::stdout();
    if self.keyboard {
      let _ = execute!(out, event::PopKeyboardEnhancementFlags);
    }
    let _ = execute!(out, event::DisableBracketedPaste);
    let _ = terminal::disable_raw_mode();
    set_echo(false);
  }
}

/// Switches the terminal's echo of typed keys on or off. Off while chook
/// prints, so that keys typed meanwhile (and the `^C` of Ctrl+C) do not
/// land in the middle of the output; they still arrive in the box.
#[cfg(unix)]
pub fn set_echo(on: bool) {
  use std::os::fd::AsRawFd;
  let fd = io::stdin().as_raw_fd();
  // SAFETY: termios is plain data, filled in by tcgetattr on an open fd.
  unsafe {
    let mut t: libc::termios = std::mem::zeroed();
    if libc::isatty(fd) != 1 || libc::tcgetattr(fd, &mut t) != 0 {
      return;
    }
    if on {
      t.c_lflag |= libc::ECHO;
    } else {
      t.c_lflag &= !libc::ECHO;
    }
    libc::tcsetattr(fd, libc::TCSANOW, &t);
  }
}

#[cfg(not(unix))]
pub fn set_echo(_on: bool) {}

/// The next key or paste within `timeout`; None when nothing came.
fn next_event(timeout: Duration) -> io::Result<Option<Event>> {
  if !event::poll(timeout)? {
    return Ok(None);
  }
  let e = event::read()?;
  trace::event(|| format!("event {e:?}"));
  Ok(match e {
    Event::Key(KeyEvent {
      kind: KeyEventKind::Release,
      ..
    }) => None,
    e => Some(e),
  })
}

/// Gives the terminal back if chook panics with the footer up.
fn install_panic_hook() {
  static ONCE: std::sync::Once = std::sync::Once::new();
  ONCE.call_once(|| {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
      let _ = terminal::disable_raw_mode();
      set_echo(true);
      let mut out = io::stdout();
      let _ = out.write_all(b"\x1b7\x1b[r\x1b8\x1b[J\x1b[?25h\n");
      let _ = out.flush();
      previous(info);
    }));
  });
}

/// True when the terminal can have the fixed footer: tall enough, and on
/// Windows, a console that understands escape sequences.
fn fixed_possible(rows: usize) -> bool {
  #[cfg(windows)]
  if !crossterm::ansi_support::supports_ansi() {
    return false;
  }
  rows >= MIN_FIXED_ROWS
}

pub struct Tui {
  footer: Arc<Mutex<Footer>>,
  region: Region,
  history: History,
  history_warned: bool,
  mascot: Option<Mascot>,
  /// When the mascot tells an idle chicken fact.
  facts: Option<fun::IdleFacts>,
  /// Redraws the footer when the terminal is resized while chook prints.
  watcher: Option<tokio::task::JoinHandle<()>>,
}

/// The chat ends: the terminal gets its whole screen and its echo back.
impl Drop for Tui {
  fn drop(&mut self) {
    if let Some(w) = self.watcher.take() {
      w.abort();
    }
    let mut buf = String::new();
    if let Ok(mut f) = self.footer.lock() {
      f.teardown(&mut buf);
    }
    let _ = emit(&buf);
    set_echo(true);
  }
}

impl Tui {
  /// The input box, with history from (and saved to) `history`. Must be
  /// called inside the tokio runtime.
  pub fn new(history: Option<PathBuf>) -> Tui {
    install_panic_hook();
    let footer = Arc::new(Mutex::new(Footer::default()));
    Tui {
      watcher: watch_resizes(footer.clone()),
      footer,
      region: Region::default(),
      history: History::load(history),
      history_warned: false,
      mascot: fun::enabled().then(|| Mascot::new(Instant::now())),
      facts: fun::enabled().then(|| fun::IdleFacts::new(Instant::now())),
    }
  }

  fn look(&self, rows: usize) -> Look {
    Look {
      columns: ui::columns(),
      rows,
      colors: stdout_colors(),
    }
  }

  /// The mascot is pleased (an answer arrived).
  pub fn cheer(&mut self) {
    if let Some(m) = &mut self.mascot {
      m.cheer(Instant::now());
    }
  }

  /// The mascot is dizzy (an error).
  pub fn stumble(&mut self) {
    if let Some(m) = &mut self.mascot {
      m.stumble(Instant::now());
    }
  }

  fn face(&self, colors: bool, status: &Status) -> Option<String> {
    let m = self.mascot.as_ref()?;
    let focused = status.effort.is_some_and(fun::focused);
    Some(m.face(Instant::now(), fun::ascii(colors), focused))
  }

  /// The status line, unless the terminal is too short for one.
  fn status_line(
    &self,
    look: &Look,
    status: &Status,
    hint: Option<view::Hint>,
  ) -> Option<String> {
    if ui::rows() < MIN_STATUS_ROWS {
      return None;
    }
    let face = self.face(look.colors, status);
    Some(view::status_line(look, face.as_deref(), status, hint))
  }

  /// Gives the terminal back (no footer, whole screen), e.g. before an
  /// external editor starts; the next [`Tui::read`] sets it up again.
  pub fn suspend(&mut self) -> io::Result<()> {
    let mut buf = String::new();
    self.footer.lock().expect("footer").teardown(&mut buf);
    emit(&buf)
  }

  /// Draws `view` as the footer.
  fn show(&mut self, view: &View) -> io::Result<()> {
    let start = Instant::now();
    let mut buf = String::new();
    {
      let mut f = self.footer.lock().expect("footer");
      f.layout(view.lines.len(), ui::columns(), ui::rows(), &mut buf);
      f.paint(&view.lines, view.cursor, &mut buf);
    }
    if !buf.is_empty() {
      let built = start.elapsed().as_micros();
      trace::event(|| {
        format!("frame built in {built} us, {} bytes", buf.len())
      });
    }
    emit(&buf)
  }

  /// Shows the inactive box while chook prints, and remembers it for
  /// redrawing after a resize.
  fn show_idle(&mut self, status: Status) -> io::Result<()> {
    let rows = ui::rows();
    let look = self.look(rows.saturating_sub(MIN_OUTPUT_ROWS));
    let face = self.face(look.colors, &status);
    let line = self.status_line(&look, &status, None);
    self.footer.lock().expect("footer").idle = Some((status, face));
    self.show(&view::idle(&look, line))
  }

  /// The splash at the start: a chick hatching, under a second, skipped
  /// by any key (a typed character is kept for the box). Leaves the
  /// one-line banner behind, with a chicken fact under it (with `fun`).
  pub fn splash(&mut self, details: &str) -> io::Result<String> {
    let version = env!("CARGO_PKG_VERSION");
    let colors = stdout_colors();
    let mut kept = String::new();
    if fun::enabled() {
      let _raw = Raw::enter()?;
      let mut out = io::stdout();
      for i in 0..fun::splash_frames() {
        let lines = fun::splash(i, version, ui::columns(), colors);
        self.region.draw(
          &mut out,
          &View {
            lines,
            cursor: None,
          },
        )?;
        if let Some(e) = next_event(fun::SPLASH_FRAME)? {
          if let Event::Key(k) = e
            && let event::KeyCode::Char(c) = k.code
            && k
              .modifiers
              .difference(event::KeyModifiers::SHIFT)
              .is_empty()
          {
            kept.push(c);
          }
          break;
        }
      }
      self.region.clear(&mut out)?;
    }
    let banner = fun::banner(version, details, colors, fun::enabled());
    ui::print_text(&banner, "");
    if fun::enabled() {
      ui::print_text(&fun::banner_fact(fun::cluck(), colors), "    ");
    }
    Ok(kept)
  }

  /// Shows the box with `prefill` in it and returns what the user did.
  pub fn read(&mut self, prefill: &str, hooks: &Hooks) -> io::Result<Read> {
    if !fixed_possible(ui::rows()) {
      return self.read_inline(prefill, hooks);
    }
    let mut raw = Some(Raw::enter()?);
    self.footer.lock().expect("footer").input = true;
    emit("\x1b[?25l")?;
    if let Some(f) = &mut self.facts {
      f.poke(Instant::now());
    }
    let mut input = Input::new(prefill);
    let read = loop {
      if (hooks.pending)() {
        // Finished helpers: printed above the footer, at the cursor.
        drop(raw.take());
        (hooks.print_pending)();
        raw = Some(Raw::enter()?);
      }
      let rows = ui::rows();
      if !fixed_possible(rows) {
        // Too small now: inline from here on.
        self.suspend()?;
        drop(raw.take());
        return self.read_inline(input.text.text(), hooks);
      }
      let look = self.look(rows.saturating_sub(MIN_OUTPUT_ROWS));
      let status = (hooks.status)();
      let now = Instant::now();
      let quiet =
        !input.text.is_empty() || input.search.is_some() || status.helpers > 0;
      let fact = self.facts.as_mut().and_then(|f| f.tick(now, quiet));
      let hint = match (input.hint.as_deref(), fact) {
        (Some(note), _) => Some(view::Hint::Note(note)),
        (None, Some(fact)) => Some(view::Hint::Fact(fact)),
        (None, None) => None,
      };
      let line = self.status_line(&look, &status, hint);
      let view = view::input(&look, &mut input, &self.history, line);
      self.show(&view)?;
      let wait = match &self.mascot {
        Some(m) if m.animating(Instant::now()) => TICK,
        _ => REFRESH,
      };
      let Some(event) = next_event(wait)? else {
        continue;
      };
      if let Some(m) = &mut self.mascot {
        m.poke(Instant::now());
      }
      if let Some(f) = &mut self.facts {
        f.poke(Instant::now());
      }
      let action = match event {
        Event::Key(key) => {
          input.key(key, &mut self.history, hooks.complete, hooks.sendable)
        }
        Event::Paste(text) => {
          input.paste(&text, &mut self.history);
          Action::None
        }
        // The next frame notices the new size.
        _ => Action::None,
      };
      match action {
        Action::None => {}
        Action::CycleMode => input.hint = Some((hooks.cycle_mode)()),
        Action::Submit(text) => break Read::Line(text),
        Action::Eof => break Read::Eof,
        Action::Editor(text) => break Read::Editor(text),
        Action::ClearScreen => {
          self.suspend()?;
          execute!(
            io::stdout(),
            Clear(ClearType::All),
            crossterm::cursor::MoveTo(0, 0),
            Hide
          )?;
        }
      }
    };
    match &read {
      Read::Line(_) => self.show_idle((hooks.status)())?,
      Read::Eof | Read::Editor(_) => self.suspend()?,
    }
    self.footer.lock().expect("footer").input = false;
    emit("\x1b[?25h")?;
    drop(raw.take());
    self.remember(&read);
    Ok(read)
  }

  fn remember(&mut self, read: &Read) {
    if let Read::Line(text) = read
      && let Err(e) = self.history.add(text)
      && !self.history_warned
    {
      self.history_warned = true;
      ui::eline(
        crate::theme::current().diff_removed,
        &format!("cannot save input history: {e}"),
      );
    }
  }

  /// Shows `picker` until something is chosen (or Esc). While its list
  /// is still loading, `load` is asked for it now and then.
  pub fn pick(
    &mut self,
    picker: Picker,
    load: &mut dyn FnMut() -> Option<Result<Vec<Item>, String>>,
    hooks: &Hooks,
  ) -> io::Result<Option<String>> {
    Ok(self.pick_effort(picker, load, hooks)?.map(|(id, _)| id))
  }

  /// [`Tui::pick`], also returning the effort level shown in the chosen
  /// row (model lists).
  pub fn pick_effort(
    &mut self,
    picker: Picker,
    load: &mut dyn FnMut() -> Option<Result<Vec<Item>, String>>,
    hooks: &Hooks,
  ) -> io::Result<Option<(String, Option<crate::effort::Effort>)>> {
    let (picker, chosen) = self.pick_open(picker, load, hooks)?;
    Ok(chosen.map(|id| {
      let effort = picker.item(&id).and_then(Item::effort);
      (id, effort)
    }))
  }

  fn pick_open(
    &mut self,
    mut picker: Picker,
    load: &mut dyn FnMut() -> Option<Result<Vec<Item>, String>>,
    hooks: &Hooks,
  ) -> io::Result<(Picker, Option<String>)> {
    if !fixed_possible(ui::rows()) {
      return self.pick_inline(picker, load, hooks);
    }
    let raw = Raw::enter()?;
    self.footer.lock().expect("footer").input = true;
    emit("\x1b[?25l")?;
    let mut frame = 0;
    let chosen = loop {
      if picker.loading
        && let Some(result) = load()
      {
        match result {
          Ok(items) => picker.set_items(items),
          Err(e) => picker.set_error(e),
        }
      }
      let rows = ui::rows();
      let look = self.look(rows.saturating_sub(MIN_OUTPUT_ROWS));
      let status = (hooks.status)();
      let line = self.status_line(&look, &status, None);
      let view = view::picker(&look, &mut picker, frame, line);
      self.show(&view)?;
      frame += 1;
      let wait = if picker.loading { TICK } else { REFRESH };
      match next_event(wait)? {
        Some(Event::Key(key)) => match picker.key(key) {
          Picked::Open => {}
          Picked::Cancelled => break None,
          Picked::Chosen(name) => break Some(name),
        },
        Some(Event::Paste(text)) => {
          picker.filter.push_str(text.lines().next().unwrap_or(""));
        }
        _ => {}
      }
    };
    self.show_idle((hooks.status)())?;
    self.footer.lock().expect("footer").input = false;
    emit("\x1b[?25h")?;
    drop(raw);
    Ok((picker, chosen))
  }

  /// [`Tui::read`] on a terminal too small for the fixed footer.
  fn read_inline(&mut self, prefill: &str, hooks: &Hooks) -> io::Result<Read> {
    ui::gap();
    let mut raw = Some(Raw::enter()?);
    let mut out = io::stdout();
    let mut input = Input::new(prefill);
    let mut last = String::new();
    let read = loop {
      if (hooks.pending)() {
        self.region.clear(&mut out)?;
        drop(raw.take());
        (hooks.print_pending)();
        ui::gap();
        raw = Some(Raw::enter()?);
      }
      let look = self.look(ui::rows());
      let hint = input.hint.as_deref().map(view::Hint::Note);
      let line = self.status_line(&look, &(hooks.status)(), hint);
      let mut view = view::input(&look, &mut input, &self.history, line);
      if view.lines.len() >= ui::rows() {
        view.lines.truncate(ui::rows().saturating_sub(1).max(1));
      }
      let frame = view.lines.join("\n");
      if frame != last || !self.region.drawn {
        self.region.draw(&mut out, &view)?;
        last = frame;
      }
      let Some(event) = next_event(REFRESH)? else {
        continue;
      };
      let action = match event {
        Event::Key(key) => {
          input.key(key, &mut self.history, hooks.complete, hooks.sendable)
        }
        Event::Paste(text) => {
          input.paste(&text, &mut self.history);
          Action::None
        }
        Event::Resize(..) => {
          self.region.clear(&mut out)?;
          last.clear();
          Action::None
        }
        _ => Action::None,
      };
      match action {
        Action::None => {}
        Action::CycleMode => input.hint = Some((hooks.cycle_mode)()),
        Action::Submit(text) => break Read::Line(text),
        Action::Eof => break Read::Eof,
        Action::Editor(text) => break Read::Editor(text),
        Action::ClearScreen => {
          execute!(
            out,
            Clear(ClearType::All),
            crossterm::cursor::MoveTo(0, 0)
          )?;
          self.region.drawn = false;
          last.clear();
        }
      }
    };
    self.region.clear(&mut out)?;
    drop(raw.take());
    self.remember(&read);
    Ok(read)
  }

  /// [`Tui::pick`] on a terminal too small for the fixed footer.
  fn pick_inline(
    &mut self,
    mut picker: Picker,
    load: &mut dyn FnMut() -> Option<Result<Vec<Item>, String>>,
    hooks: &Hooks,
  ) -> io::Result<(Picker, Option<String>)> {
    let raw = Raw::enter()?;
    let mut out = io::stdout();
    let mut frame = 0;
    let chosen = loop {
      if picker.loading
        && let Some(result) = load()
      {
        match result {
          Ok(items) => picker.set_items(items),
          Err(e) => picker.set_error(e),
        }
      }
      let look = self.look(ui::rows());
      let line = self.status_line(&look, &(hooks.status)(), None);
      let view = view::picker(&look, &mut picker, frame, line);
      self.region.draw(&mut out, &view)?;
      frame += 1;
      match next_event(TICK)? {
        Some(Event::Key(key)) => match picker.key(key) {
          Picked::Open => {}
          Picked::Cancelled => break None,
          Picked::Chosen(name) => break Some(name),
        },
        Some(Event::Paste(text)) => {
          picker.filter.push_str(text.lines().next().unwrap_or(""));
        }
        Some(Event::Resize(..)) => self.region.clear(&mut out)?,
        _ => {}
      }
    };
    self.region.clear(&mut out)?;
    drop(raw);
    Ok((picker, chosen))
  }
}

/// While chook prints, a resized terminal gets its scroll region and the
/// footer back right away (Unix; elsewhere at the next input).
#[cfg(unix)]
fn watch_resizes(
  footer: Arc<Mutex<Footer>>,
) -> Option<tokio::task::JoinHandle<()>> {
  use tokio::signal::unix::{SignalKind, signal};
  let mut sig = signal(SignalKind::window_change()).ok()?;
  Some(tokio::spawn(async move {
    while sig.recv().await.is_some() {
      let mut buf = String::new();
      {
        let Ok(mut f) = footer.lock() else { return };
        if !f.on || f.input {
          continue;
        }
        let Some((status, face)) = f.idle.clone() else {
          continue;
        };
        let rows = ui::rows();
        let look = Look {
          columns: ui::columns(),
          rows: rows.saturating_sub(MIN_OUTPUT_ROWS),
          colors: stdout_colors(),
        };
        let line = (rows >= MIN_STATUS_ROWS)
          .then(|| view::status_line(&look, face.as_deref(), &status, None));
        let v = view::idle(&look, line);
        if !fixed_possible(rows) {
          f.teardown(&mut buf);
        } else {
          f.layout(v.lines.len(), look.columns, rows, &mut buf);
          f.paint(&v.lines, None, &mut buf);
        }
      }
      let _ = emit(&buf);
    }
  }))
}

#[cfg(not(unix))]
fn watch_resizes(
  _footer: Arc<Mutex<Footer>>,
) -> Option<tokio::task::JoinHandle<()>> {
  None
}

#[cfg(test)]
mod tests {
  use super::*;

  fn lines(n: usize) -> Vec<String> {
    (0..n).map(|i| format!(" row {i}")).collect()
  }

  #[test]
  fn the_footer_reserves_rows_and_sets_the_region() {
    let mut f = Footer::default();
    let mut buf = String::new();
    f.layout(4, 80, 24, &mut buf);
    // Room first (four rows down and back up), then the region 1..20.
    assert_eq!(buf, "\x1bD\x1bD\x1bD\x1bD\x1b[4A\x1b7\x1b[1;20r\x1b8\x1b[J");
    buf.clear();
    f.paint(&lines(4), None, &mut buf);
    assert!(
      buf.starts_with("\x1b[?2026h\x1b7\x1b[21;1H\x1b[2K"),
      "{buf:?}"
    );
    assert!(buf.ends_with("\x1b8\x1b[?2026l"));
  }

  #[test]
  fn unchanged_frames_cost_nothing_and_typing_little() {
    let mut f = Footer::default();
    let mut buf = String::new();
    let mut view = vec![
      " ╭────╮".to_string(),
      " │ > h│".to_string(),
      " ╰────╯".to_string(),
    ];
    f.layout(3, 80, 24, &mut buf);
    f.paint(&view, Some((1, 6)), &mut buf);
    buf.clear();
    f.paint(&view, Some((1, 6)), &mut buf);
    assert_eq!(buf, "");
    view[1] = " │ > hi│".to_string();
    f.paint(&view, Some((1, 7)), &mut buf);
    // One row: no synchronized-update brackets, and only the new letter,
    // the moved cursor cell and the border after it.
    assert!(!buf.contains("2026"), "{buf:?}");
    assert!(buf.len() < 60, "{} bytes: {buf:?}", buf.len());
  }

  #[test]
  fn growing_makes_room_and_shrinking_clears_the_old_rows() {
    let mut f = Footer::default();
    let mut buf = String::new();
    f.layout(4, 80, 24, &mut buf);
    buf.clear();
    f.layout(6, 80, 24, &mut buf);
    assert_eq!(buf, "\x1bD\x1bD\x1b[2A\x1b7\x1b[1;18r\x1b8");
    buf.clear();
    f.layout(4, 80, 24, &mut buf);
    assert_eq!(
      buf,
      "\x1b7\x1b[1;20r\x1b[19;1H\x1b[2K\x1b[20;1H\x1b[2K\x1b8"
    );
  }

  #[test]
  fn a_resize_starts_over_below_the_output() {
    let mut f = Footer::default();
    let mut buf = String::new();
    f.layout(4, 80, 24, &mut buf);
    buf.clear();
    f.layout(4, 60, 30, &mut buf);
    assert!(buf.starts_with("\x1b7\x1b[r\x1b8\x1b[J\x1bD"), "{buf:?}");
    assert!(buf.contains("\x1b[1;26r"), "{buf:?}");
  }

  #[test]
  fn teardown_resets_the_region() {
    let mut f = Footer::default();
    let mut buf = String::new();
    f.layout(4, 80, 24, &mut buf);
    buf.clear();
    f.teardown(&mut buf);
    assert_eq!(
      buf,
      "\x1b7\x1b[r\x1b[21;1H\x1b[2K\x1b[22;1H\x1b[2K\x1b[23;1H\x1b[2K\
       \x1b[24;1H\x1b[2K\x1b8\x1b[J\x1b[?25h"
    );
    assert!(!f.on);
  }
}
