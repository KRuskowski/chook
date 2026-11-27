//! The interactive chat's input: a box at the bottom of the terminal with
//! a status line under it, and pickers for `/model` and `/theme`.
//!
//! The box lives in a region of lines right below the conversation, drawn
//! with relative cursor movements only (no full-screen mode, no asking the
//! terminal where the cursor is), so the conversation stays in the
//! terminal's own scrollback. While chook prints (an answer, tool calls,
//! notes), the region is cleared and the terminal is back in its normal
//! mode; afterwards the box is drawn again below the new output.

mod history;
pub mod input;
pub mod picker;
pub mod status;
pub mod textbox;
pub mod view;

use std::io::{self, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use crossterm::cursor::{Hide, MoveToColumn, MoveUp, Show};
use crossterm::event::{self, Event, KeyEvent, KeyEventKind};
use crossterm::terminal::{self, BeginSynchronizedUpdate, Clear, ClearType};
use crossterm::{execute, queue};

use crate::chat::stdout_colors;
use crate::fun::{self, Mascot};
use crate::ui;
use history::History;
use input::{Action, Input};
pub use picker::{Item, Picked, Picker};
pub use status::{Mode, Status};
use view::{Look, View};

/// How often the status line is checked for changes while waiting.
const REFRESH: Duration = Duration::from_millis(250);
/// Animation speed of the mascot and the picker's spinner.
const TICK: Duration = Duration::from_millis(80);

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
  /// Lines to print above the box (e.g. finished helpers), if any; the
  /// box steps aside while they are printed.
  pub pending: &'a dyn Fn() -> bool,
  pub print_pending: &'a dyn Fn(),
}

/// The lines at the bottom of the terminal that chook redraws.
#[derive(Debug, Default)]
struct Region {
  /// Rows from the top of the region to the cursor.
  cursor_row: usize,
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
    self.drawn = true;
    Ok(())
  }

  fn go_top(&self, out: &mut impl Write) -> io::Result<()> {
    if self.drawn && self.cursor_row > 0 {
      queue!(out, MoveUp(self.cursor_row as u16))?;
    }
    queue!(out, MoveToColumn(0))
  }

  /// Removes the region; the cursor is left where it began.
  fn clear(&mut self, out: &mut impl Write) -> io::Result<()> {
    if self.drawn {
      self.go_top(out)?;
      queue!(out, Clear(ClearType::FromCursorDown), Show)?;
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
  *KNOWN
    .get_or_init(|| terminal::supports_keyboard_enhancement().unwrap_or(false))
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
  Ok(match event::read()? {
    Event::Key(KeyEvent {
      kind: KeyEventKind::Release,
      ..
    }) => None,
    e => Some(e),
  })
}

/// Echo comes back on when the chat ends.
impl Drop for Tui {
  fn drop(&mut self) {
    set_echo(true);
  }
}

pub struct Tui {
  region: Region,
  history: History,
  history_warned: bool,
  mascot: Option<Mascot>,
}

impl Tui {
  /// The input box, with history from (and saved to) `history`.
  pub fn new(history: Option<PathBuf>) -> Tui {
    Tui {
      region: Region::default(),
      history: History::load(history),
      history_warned: false,
      mascot: fun::enabled().then(|| Mascot::new(Instant::now())),
    }
  }

  fn look(&self) -> Look {
    Look {
      columns: ui::columns(),
      rows: ui::rows(),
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

  fn face(&self, colors: bool) -> Option<String> {
    let m = self.mascot.as_ref()?;
    Some(m.face(Instant::now(), fun::ascii(colors)))
  }

  fn status_line(
    &self,
    look: &Look,
    hooks: &Hooks,
    hint: Option<&str>,
  ) -> String {
    let face = self.face(look.colors);
    view::status_line(look, face.as_deref(), &(hooks.status)(), hint)
  }

  /// The splash at the start: a chick hatching, under a second, skipped
  /// by any key (a typed character is kept for the box). Leaves the
  /// one-line banner behind.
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
    Ok(kept)
  }

  /// Shows the box with `prefill` in it and returns what the user did.
  /// The box is gone when this returns.
  pub fn read(&mut self, prefill: &str, hooks: &Hooks) -> io::Result<Read> {
    ui::gap();
    let mut raw = Some(Raw::enter()?);
    let mut out = io::stdout();
    let mut input = Input::new(prefill);
    let mut last = String::new();
    let read = loop {
      if (hooks.pending)() {
        // Finished helpers: print them above, then draw the box again.
        self.region.clear(&mut out)?;
        drop(raw.take());
        (hooks.print_pending)();
        ui::gap();
        raw = Some(Raw::enter()?);
      }
      let look = self.look();
      let status = self.status_line(&look, hooks, input.hint.as_deref());
      let view = view::input(&look, &mut input, &self.history, status);
      let frame = view.lines.join("\n");
      if frame != last || !self.region.drawn {
        self.region.draw(&mut out, &view)?;
        last = frame;
      }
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
      let action = match event {
        Event::Key(key) => {
          input.key(key, &mut self.history, hooks.complete, hooks.sendable)
        }
        Event::Paste(text) => {
          input.paste(&text, &mut self.history);
          Action::None
        }
        Event::Resize(..) => {
          // The terminal may have rewrapped the old box: start afresh.
          self.region.clear(&mut out)?;
          last.clear();
          Action::None
        }
        _ => Action::None,
      };
      match action {
        Action::None => {}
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
    if let Read::Line(text) = &read
      && let Err(e) = self.history.add(text)
      && !self.history_warned
    {
      self.history_warned = true;
      ui::eline(
        crate::theme::current().diff_removed,
        &format!("cannot save input history: {e}"),
      );
    }
    Ok(read)
  }

  /// Shows `picker` until something is chosen (or Esc). While its list
  /// is still loading, `load` is asked for it now and then.
  pub fn pick(
    &mut self,
    mut picker: Picker,
    load: &mut dyn FnMut() -> Option<Result<Vec<Item>, String>>,
    hooks: &Hooks,
  ) -> io::Result<Option<String>> {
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
      let look = self.look();
      let status = self.status_line(&look, hooks, None);
      let view = view::picker(&look, &mut picker, frame, status);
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
    Ok(chosen)
  }
}
