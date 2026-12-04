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
//!
//! Under the status line, the helper panel lists the session's helper
//! agents (see [`panel`]); it takes no rows while there are none. Its
//! keys ([`focus`]) select a helper and open its *view*: the terminal's
//! alternate screen, with the same footer, showing the helper's output
//! (replayed from [`book`], then live) and sending what is typed to the
//! helper. Leaving the view returns to the normal screen, where the main
//! conversation is exactly as it was, scrollback included.

pub mod book;
mod cells;
pub mod focus;
mod history;
pub mod input;
pub mod menu;
pub mod panel;
pub mod picker;
pub mod status;
pub mod tasks;
pub mod textbox;
mod transcript;
pub mod view;

use std::collections::VecDeque;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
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
use book::Book;
use cells::{Cell, cells, diff_row, put_cursor};
use focus::{Act, Focus, Routed};
use history::History;
use input::{Action, Input};
use panel::{Entry, Target};
pub use picker::{Item, Picked, Picker};
pub use status::Status;
use transcript::Transcript;
use view::{Look, View};

/// How often the status line is checked for changes while waiting.
const REFRESH: Duration = Duration::from_millis(250);
/// While a running helper is on screen (its output, its panel row), the
/// box looks for news this often; keys are still handled at once.
const LIVE: Duration = Duration::from_millis(50);
/// Animation speed of the picker's spinner.
const TICK: Duration = Duration::from_millis(80);
/// While the model works, the live box is drawn at least this often
/// (the status line, the panel), and at once after a key.
const LIVE_FRAME: Duration = Duration::from_millis(100);
/// Most keys the live box takes at one look.
const LIVE_KEYS: usize = 512;
/// A question waits while keys come quicker than this.
const SETTLE: Duration = Duration::from_millis(400);
/// But not longer than this.
const SETTLE_MAX: Duration = Duration::from_secs(4);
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

/// What came out of the input box. After `Switch`, `Act` and `Ask` the
/// text typed so far stays in the box for the next [`Tui::read`].
#[derive(Debug, PartialEq)]
pub enum Read {
  /// Text to send (may be empty or a command).
  Line(String),
  /// Ctrl+D on an empty box.
  Eof,
  /// Ctrl+G: edit this text in the external editor.
  Editor(String),
  /// Show this agent (Alt+digit, Enter in the panel, Esc in a view).
  Switch(Target),
  /// Act on the helper in this workspace (a key in the panel).
  Act(Act, String),
  /// The helper in this workspace waits for an approval.
  Ask(String),
  /// Esc or Ctrl+C on the empty box of the main view while helpers work
  /// (the main agent idle): stop them.
  Stop,
}

/// A key pressed while the main agent works, for the chat to act on.
#[derive(Debug, PartialEq)]
pub enum TurnKey {
  Switch(Target),
  Act(Act, String),
}

/// True while the fixed footer is up: the helper panel shows the helpers,
/// so the animated helper lines in the conversation are left out.
static PANEL: AtomicBool = AtomicBool::new(false);

/// True while a helper's view (the alternate screen) is open.
static VIEW: AtomicBool = AtomicBool::new(false);

/// True while the box takes keys during a turn (see [`Tui::live_start`]).
/// The box draws its own cursor; the terminal's stays hidden meanwhile,
/// or it would show as a second one in the conversation, where the
/// output goes on.
static LIVE_BOX: AtomicBool = AtomicBool::new(false);

/// Whether the box takes keys during a turn: the terminal's cursor is
/// not shown then.
pub fn box_live() -> bool {
  LIVE_BOX.load(Ordering::Relaxed)
}

/// Whether the helper panel is on screen.
pub fn panel_active() -> bool {
  PANEL.load(Ordering::Relaxed)
}

/// What the input box asks of the chat.
pub struct Hooks<'a> {
  /// The status line's content, asked again now and then.
  pub status: &'a dyn Fn() -> Status,
  /// Tab completion (see `repl::complete_input`).
  pub complete: input::Complete<'a>,
  /// The list under the box while a slash command is typed (see
  /// `crate::slash::suggest`).
  pub suggest: menu::Suggest<'a>,
  /// False while the text opens a `"""` block that is not closed yet.
  pub sendable: fn(&str) -> bool,
  /// Lines to print above the box (e.g. finished helpers), if any.
  pub pending: &'a dyn Fn() -> bool,
  pub print_pending: &'a dyn Fn(),
  /// Shift+Tab: switches to the next mode; the text says what happened.
  pub cycle_mode: &'a dyn Fn() -> String,
  /// The chips of the files that go with the next message.
  pub chips: &'a dyn Fn() -> Vec<String>,
  /// Backspace in the empty box: removes the last file; says which.
  pub detach: &'a dyn Fn() -> Option<String>,
}

/// A click at (`row`, `col`) of the footer, whose box shows its cursor at
/// `at`: the cursor moves there when the click is on the box's text.
fn click_box(input: &mut Input, at: (usize, usize), row: usize, col: usize) {
  let w = input.width;
  let (cur_row, cur_col) = input.text.cursor_pos(w);
  let Some(target) = (cur_row + row).checked_sub(at.0) else {
    return;
  };
  let rows = input.text.rows(w).len();
  // Only the rows of the text (not the frame, the status line, ...).
  if target >= rows || at.1 < cur_col.min(w) {
    return;
  }
  let start = at.1 - cur_col.min(w);
  let Some(c) = col.checked_sub(start) else {
    return;
  };
  if c > w + 1 {
    return;
  }
  input.text.click(w, target, c);
  input.completion = None;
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
  /// resize then.
  idle: Option<Idle>,
  /// The terminal was resized since the footer was laid out, maybe more
  /// than once and back to the same size (the full screen's side pane
  /// opened and closed between two frames): the rows on screen may have
  /// been cut or moved, so the next layout starts over.
  resized: bool,
}

/// The footer while chook prints: the status, the mascot's face, the
/// helper the box talks to, and the panel's rows.
#[derive(Debug, Clone)]
struct Idle {
  status: Status,
  /// The task list to draw above the box (see [`tasks::Shown`]).
  tasks: Vec<chook_protocol::TaskItem>,
  face: Option<String>,
  to: Option<String>,
  entries: Vec<Entry>,
  selected: Option<usize>,
  viewing: Target,
}

impl Idle {
  /// The footer's lines on a terminal `columns` by `rows`.
  fn view(&self, columns: usize, rows: usize, colors: bool) -> View {
    let full = Look {
      columns,
      rows,
      colors,
    };
    let panel = panel::lines(
      &full,
      &self.entries,
      panel::cap(rows),
      self.selected,
      &self.viewing,
    );
    let look = Look {
      columns,
      rows: rows.saturating_sub(MIN_OUTPUT_ROWS + panel.len()),
      colors,
    };
    let line = (rows >= MIN_STATUS_ROWS).then(|| {
      view::status_line(&look, self.face.as_deref(), &self.status, None)
    });
    let mut v = view::idle(&look, line, self.to.as_deref());
    v.lines.extend(panel);
    with_tasks(&mut v, &full, &self.tasks);
    v
  }
}

/// Puts the task list on top of the footer `v`, as far as the terminal
/// (`look.rows` high) has room for it; the cursor moves down with it.
fn with_tasks(v: &mut View, look: &Look, list: &[chook_protocol::TaskItem]) {
  if list.is_empty() {
    return;
  }
  let (room, fold) = tasks::room(look.rows, v.lines.len());
  let rows = tasks::lines(look, list, room, fold);
  if rows.is_empty() {
    return;
  }
  if let Some((row, _)) = &mut v.cursor {
    *row += rows.len();
  }
  v.lines.splice(0..0, rows);
}

impl Footer {
  fn top(&self) -> usize {
    self.rows - self.height
  }

  /// Makes the footer `k` rows high on a terminal `cols` by `rows`: sets
  /// up the scroll region, making room below the output first.
  fn layout(&mut self, k: usize, cols: usize, rows: usize, buf: &mut String) {
    let k = k.min(rows.saturating_sub(MIN_OUTPUT_ROWS)).max(1);
    let moved = cols != self.cols || rows != self.rows || self.resized;
    self.resized = false;
    if self.on && moved {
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
      PANEL.store(true, Ordering::Relaxed);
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
    PANEL.store(false, Ordering::Relaxed);
    LIVE_BOX.store(false, Ordering::Relaxed);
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

/// Tells the full screen that a list is open (it then leaves PgUp and
/// PgDn to the list) while it lives.
struct ListOpen;

impl ListOpen {
  fn new() -> ListOpen {
    crate::fullscreen::guest::picker(true);
    ListOpen
  }
}

impl Drop for ListOpen {
  fn drop(&mut self) {
    crate::fullscreen::guest::picker(false);
  }
}

/// The terminal in raw mode with bracketed paste (and, on Unix, the
/// keyboard protocol that tells Shift+Enter from Enter, where the terminal
/// has it), until dropped.
struct Raw {
  keyboard: bool,
  mouse: bool,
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
    // In the full screen, clicks into the box come to the chat.
    let mouse = crate::fullscreen::guest::hosted();
    if mouse {
      let _ = out.write_all(MOUSE_ON.as_bytes());
      let _ = out.flush();
    }
    Ok(Raw { keyboard, mouse })
  }
}

/// Mouse reports (presses and releases, SGR encoding), and off again.
const MOUSE_ON: &str = "\x1b[?1000h\x1b[?1006h";
const MOUSE_OFF: &str = "\x1b[?1006l\x1b[?1000l";

impl Drop for Raw {
  fn drop(&mut self) {
    let mut out = io::stdout();
    if self.mouse {
      let _ = out.write_all(MOUSE_OFF.as_bytes());
    }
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

/// Switches the terminal's line buffering on or off. Off while the main
/// agent works and there are helpers, so that the panel's keys arrive
/// at once; echo stays off and Ctrl+C still stops the answer.
#[cfg(unix)]
fn set_canonical(on: bool) {
  use std::os::fd::AsRawFd;
  let fd = io::stdin().as_raw_fd();
  // SAFETY: termios is plain data, filled in by tcgetattr on an open fd.
  unsafe {
    let mut t: libc::termios = std::mem::zeroed();
    if libc::isatty(fd) != 1 || libc::tcgetattr(fd, &mut t) != 0 {
      return;
    }
    if on {
      t.c_lflag |= libc::ICANON;
    } else {
      t.c_lflag &= !(libc::ICANON | libc::ECHO);
      t.c_cc[libc::VMIN] = 1;
      t.c_cc[libc::VTIME] = 0;
    }
    libc::tcsetattr(fd, libc::TCSANOW, &t);
  }
}

#[cfg(not(unix))]
fn set_canonical(_on: bool) {}

/// Switches the console's escape sequences back on after another program
/// ran on it (the editor, a shell). cmd.exe and others may switch them
/// off on their way out, and chook's screen would then show raw codes.
/// Nothing to do elsewhere.
pub fn reclaim_console() {
  #[cfg(windows)]
  let _ = enable_ansi_support::enable_ansi_support();
}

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
      if VIEW.load(Ordering::Relaxed) {
        // Out of a helper's view first, so the message stays readable.
        let _ = out.write_all(b"\x1b[r\x1b[?1049l");
      }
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
  /// The session's helpers, filled in by the engine's events.
  book: Arc<Mutex<Book>>,
  /// The panel's selection.
  focus: Focus,
  /// The helper on screen, if any.
  view: Option<HelperView>,
  /// The main screen's footer and cursor, while a view is open.
  main_footer: Option<(Footer, Option<(u16, u16)>)>,
  /// Text typed before a switch, back in the box afterwards.
  draft: Option<String>,
  /// Keys pressed while the main agent worked, for the next box.
  typeahead: VecDeque<Event>,
  /// Line buffering is off for the panel keys during a turn.
  turn_keys: bool,
  /// A note for the status line of the next box.
  next_hint: Option<String>,
  /// The task list as last drawn, to hide one that is all done.
  tasks: tasks::Shown,
  /// The box while the main agent works, when it is live.
  live: Option<Live>,
}

/// Where a box's cursor is drawn: footer row and column.
type Cursor = Option<(usize, usize)>;

/// What the live box asks of the chat (see [`Tui::live_poll`]).
#[derive(Debug, PartialEq)]
pub enum LiveRead {
  /// Enter: a message to queue, or a command.
  Line(String),
  /// Ctrl+G with this text; the result goes back into the box.
  Editor(String),
  /// Up or Esc on the empty box: the message queued last, back.
  Withdraw,
  /// Esc on the empty box with nothing queued: stop the answer.
  Stop,
  /// Ctrl+O: the last command's whole output.
  ShowOutput,
  /// A panel key.
  Turn(TurnKey),
}

/// The box while the main agent works (see [`Tui::live_start`]).
struct Live {
  input: Input,
  last_panel: Option<(usize, usize, Vec<String>)>,
  /// The panel's rows as last drawn, for routing keys.
  entries: Vec<Entry>,
  /// Something changed since the last frame.
  dirty: bool,
  drawn: Option<Instant>,
  /// When the last key came.
  last_key: Option<Instant>,
  /// Messages listed above the box at the last frame.
  queued: usize,
  /// Where the box's cursor was drawn, for clicks.
  cursor: Cursor,
}

/// `first`, then `second` on a line of its own, either of them empty.
fn join_text(first: &str, second: &str) -> String {
  match (first.trim().is_empty(), second.trim().is_empty()) {
    (_, true) => first.to_string(),
    (true, false) => second.to_string(),
    (false, false) => format!("{}\n{second}", first.trim_end()),
  }
}

/// An open helper view.
struct HelperView {
  workspace: String,
  transcript: Transcript,
  /// The last of the helper's events on screen.
  seen: u64,
  /// The line at the top of the view, until it is drawn.
  intro: Option<String>,
}

/// The chat ends: the terminal gets its whole screen and its echo back.
impl Drop for Tui {
  fn drop(&mut self) {
    if let Some(w) = self.watcher.take() {
      w.abort();
    }
    let _ = self.unwatch();
    if self.live.take().is_some() {
      let _ = execute!(io::stdout(), event::DisableBracketedPaste);
    }
    self.turn_keys_off();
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
  pub fn new(history: Option<PathBuf>, book: Arc<Mutex<Book>>) -> Tui {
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
      book,
      focus: Focus::default(),
      view: None,
      main_footer: None,
      draft: None,
      typeahead: VecDeque::new(),
      turn_keys: false,
      next_hint: None,
      tasks: tasks::Shown::default(),
      live: None,
    }
  }

  /// The task list to draw now: the main agent's, not in a helper's
  /// view, and none once it has been all done for a while.
  fn task_rows(&mut self, status: &Status) -> Vec<chook_protocol::TaskItem> {
    if self.view.is_some() {
      return Vec::new();
    }
    self.tasks.visible(&status.tasks, Instant::now())
  }

  /// Says `text` in place of the status line of the next box, until a
  /// key is pressed.
  pub fn hint(&mut self, text: String) {
    self.next_hint = Some(text);
  }

  /// The workspace of the helper on screen, if any.
  pub fn viewing(&self) -> Option<&str> {
    self.view.as_ref().map(|v| v.workspace.as_str())
  }

  fn target(&self) -> Target {
    match &self.view {
      Some(v) => Target::Helper(v.workspace.clone()),
      None => Target::Main,
    }
  }

  /// The name the helper on screen goes by.
  fn view_name(&self) -> Option<String> {
    let v = self.view.as_ref()?;
    let book = self.book.lock().expect("book");
    Some(
      book
        .get(&v.workspace)
        .map_or(v.workspace.clone(), |h| h.name.clone()),
    )
  }

  /// The status with what only the box knows: the helper on screen and
  /// who waits for an approval.
  fn decorate(&self, mut status: Status) -> Status {
    let book = self.book.lock().expect("book");
    status.viewing = self.view.as_ref().map(|v| {
      book
        .get(&v.workspace)
        .map_or(v.workspace.clone(), |h| h.name.clone())
    });
    status.badge = if book.main_asking && self.view.is_some() {
      Some("main asks · Alt+0".into())
    } else {
      book
        .asking()
        .map(|(i, h)| {
          if crate::fullscreen::guest::hosted() {
            // The full screen has Alt+1 to Alt+7 for its tabs.
            format!("{} asks · Agents tab, Alt+2", h.name)
          } else if i < 9 {
            format!("{} asks · Alt+{}", h.name, i + 1)
          } else {
            format!("{} asks", h.name)
          }
        })
        // A question the orchestrator passed on to the user.
        .or_else(|| {
          book
            .asks_user()
            .map(|h| format!("{} asks you · /answer {} …", h.name, h.name))
        })
    };
    status
  }

  /// The panel's rows now.
  fn entries(&self, status: &Status) -> Vec<Entry> {
    let book = self.book.lock().expect("book");
    let main = panel::Main {
      busy: status.busy,
      asking: book.main_asking,
    };
    panel::entries(&book, self.viewing(), main, Instant::now())
  }

  /// Something is moving in the panel or the view, so it is redrawn more
  /// often than the status line.
  fn lively(&self) -> bool {
    let book = self.book.lock().expect("book");
    book.running() > 0 || self.view.is_some()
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
    let status = self.decorate(status);
    let colors = stdout_colors();
    let idle = Idle {
      tasks: self.task_rows(&status),
      face: self.face(colors, &status),
      to: self.view_name(),
      entries: self.entries(&status),
      selected: self.focus.selected,
      viewing: self.target(),
      status,
    };
    let v = idle.view(ui::columns(), ui::rows(), colors);
    self.footer.lock().expect("footer").idle = Some(idle);
    self.show(&v)
  }

  /// Redraws the inactive footer (the panel moves, the status changes)
  /// while the main agent works; only what changed is written.
  pub fn refresh_idle(&mut self, status: Status) -> io::Result<()> {
    let on = {
      let f = self.footer.lock().expect("footer");
      f.on && !f.input && f.idle.is_some()
    };
    if !on || !fixed_possible(ui::rows()) {
      return Ok(());
    }
    self.show_idle(status)
  }

  /// The header at the start (see [`crate::header`]): still, with the
  /// mascot's face as its logo when the poultry is on.
  pub fn header(&mut self, header: &crate::header::Header) {
    let colors = stdout_colors();
    let face = fun::face(colors);
    let look = crate::header::Look {
      columns: ui::columns(),
      colors,
      logo: fun::enabled().then_some(face.as_str()),
    };
    ui::gap();
    for line in crate::header::lines(header, &look) {
      println!("{line}");
    }
    ui::wrote();
  }

  /// Shows the box with `prefill` (or the text left from a switch) in it
  /// and returns what the user did.
  pub fn read(&mut self, prefill: &str, hooks: &Hooks) -> io::Result<Read> {
    let draft = self.draft.take().unwrap_or_default();
    let joined = join_text(prefill, &draft);
    let prefill = joined.as_str();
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
    input.hint = self.next_hint.take();
    // The panel as last drawn, and whether the last event was typing: the
    // frame that shows a typed key keeps the panel as it was, so that it
    // costs exactly the key's cells; the panel catches up a moment later.
    let mut last_panel: Option<(usize, usize, Vec<String>)> = None;
    let mut typed = false;
    // A line the full screen sent (a click on a button) is not typed
    // input, so it stays out of the history.
    let mut from_host = false;
    let read = loop {
      match crate::fullscreen::guest::take_command() {
        Some(crate::fullscreen::guest::Command::Line(line)) => {
          from_host = true;
          self.draft = Some(input.text.text().to_string());
          break Read::Line(line);
        }
        Some(crate::fullscreen::guest::Command::Type(text)) => {
          input.text.set(&text);
        }
        None => {}
      }
      if self.view.is_none() && (hooks.pending)() {
        // Finished helpers: printed above the footer, at the cursor.
        drop(raw.take());
        (hooks.print_pending)();
        raw = Some(Raw::enter()?);
      }
      let rows = ui::rows();
      if !fixed_possible(rows) {
        // Too small now: inline from here on (a view cannot stay).
        if self.view.is_some() {
          break Read::Switch(Target::Main);
        }
        self.suspend()?;
        drop(raw.take());
        return self.read_inline(input.text.text(), hooks);
      }
      let (entries, live_cursor) =
        self.draw_input(&mut input, hooks, &mut last_panel, typed, &[])?;
      typed = false;
      // Where the box's cursor is drawn (footer row, column), for clicks.
      let shown_cursor = live_cursor;
      self.follow_view()?;
      // A helper's approval request: asked above the box, after the
      // view (if one is open) shows what led to it.
      let asking = {
        let book = self.book.lock().expect("book");
        book.unasked().map(|h| h.workspace.clone())
      };
      if let Some(ws) = asking {
        break Read::Ask(ws);
      }
      let wait = if self.lively() { LIVE } else { REFRESH };
      let event = match self.typeahead.pop_front() {
        Some(e) => Some(e),
        None => next_event(wait)?,
      };
      let Some(event) = event else {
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
          let box_idle = input.text.is_empty()
            && input.completion.is_none()
            && input.search.is_none();
          let viewing = self.view.is_some();
          match focus::route(key, &mut self.focus, &entries, viewing, box_idle)
          {
            Routed::Input => {
              typed = true;
              input.helpers =
                if viewing { 0 } else { (hooks.status)().helpers };
              input.key(
                key,
                &mut self.history,
                hooks.complete,
                hooks.suggest,
                hooks.sendable,
              )
            }
            Routed::Done => Action::None,
            Routed::Hint(text) => {
              input.hint = Some(text);
              Action::None
            }
            Routed::Switch(target) if target == self.target() => {
              input.hint = Some("on screen already".into());
              Action::None
            }
            Routed::Switch(target) => {
              self.draft = Some(input.text.text().to_string());
              break Read::Switch(target);
            }
            Routed::Act(Act::Rename, ws) => {
              let book = self.book.lock().expect("book");
              let name = book.get(&ws).map_or(ws.clone(), |h| h.name.clone());
              input.text.set(&format!("/nick {name} "));
              input.hint = Some(format!("type the new name for {name}"));
              Action::None
            }
            Routed::Act(act, ws) => {
              self.draft = Some(input.text.text().to_string());
              break Read::Act(act, ws);
            }
          }
        }
        Event::Paste(text) => {
          self.focus.selected = None;
          input.paste(&text, &mut self.history);
          Action::None
        }
        Event::Mouse(m) => {
          if let event::MouseEventKind::Down(event::MouseButton::Left) = m.kind
            && let Some(at) = shown_cursor
            && input.search.is_none()
          {
            let top = self.footer.lock().expect("footer").top();
            let row = usize::from(m.row).checked_sub(top);
            if let Some(row) = row {
              click_box(&mut input, at, row, usize::from(m.column));
            }
          }
          Action::None
        }
        // The next frame notices the new size.
        _ => Action::None,
      };
      match action {
        // Only while the model works (the live box).
        Action::None | Action::Withdraw => {}
        // Helpers at work on the main view (see `Input::helpers`).
        Action::Stop if self.view.is_none() => break Read::Stop,
        Action::Stop => {}
        Action::CycleMode => input.hint = Some((hooks.cycle_mode)()),
        Action::Detach => {
          input.hint = (hooks.detach)().map(|name| format!("removed {name}"))
        }
        Action::Submit(text) => break Read::Line(text),
        Action::ShowOutput => break Read::Line("/output".into()),
        // In a view, Ctrl+D goes back to the main agent.
        Action::Eof if self.view.is_some() => break Read::Switch(Target::Main),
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
      Read::Switch(_) | Read::Act(..) | Read::Ask(_) | Read::Stop => {
        if self.draft.is_none() {
          self.draft = Some(input.text.text().to_string());
        }
        self.show_idle((hooks.status)())?;
      }
    }
    self.footer.lock().expect("footer").input = false;
    emit("\x1b[?25h")?;
    drop(raw.take());
    if !from_host {
      self.remember(&read);
    }
    Ok(read)
  }

  /// Draws the box with `input` and what goes around it (the status
  /// line, the panel, the task list, the messages `queued` while the
  /// model works); returns the panel's rows, which keys are routed by,
  /// and where the box's cursor is drawn (for clicks).
  /// After a typed key (`typed`) the panel stays as last drawn
  /// (`last_panel`), so the frame costs only the key's cells.
  fn draw_input(
    &mut self,
    input: &mut Input,
    hooks: &Hooks,
    last_panel: &mut Option<(usize, usize, Vec<String>)>,
    typed: bool,
    queued: &[(String, bool)],
  ) -> io::Result<(Vec<Entry>, Cursor)> {
    let rows = ui::rows();
    let status = self.decorate((hooks.status)());
    let entries = self.entries(&status);
    self.focus.clamp(entries.len());
    let full = self.look(rows);
    let viewing = self.target();
    let size = (full.columns, rows);
    let panel = match last_panel.take() {
      Some((c, r, lines)) if typed && (c, r) == size => lines,
      _ => panel::lines(
        &full,
        &entries,
        panel::cap(rows),
        self.focus.selected,
        &viewing,
      ),
    };
    *last_panel = Some((size.0, size.1, panel.clone()));
    let waiting = view::queued_rows(&full, queued);
    let look = self
      .look(rows.saturating_sub(MIN_OUTPUT_ROWS + panel.len() + waiting.len()));
    let now = Instant::now();
    let quiet = !input.text.is_empty()
      || input.search.is_some()
      || input.busy
      || status.helpers > 0
      || self.view.is_some();
    let fact = self.facts.as_mut().and_then(|f| f.tick(now, quiet));
    let hint = match (input.hint.as_deref(), fact) {
      (Some(note), _) => Some(view::Hint::Note(note)),
      (None, Some(fact)) => Some(view::Hint::Fact(fact)),
      (None, None) => None,
    };
    let line = self.status_line(&look, &status, hint);
    let to = self.view_name();
    // Files go only with messages to the main agent.
    let chips = if self.view.is_none() {
      (hooks.chips)()
    } else {
      Vec::new()
    };
    input.chips = chips.len();
    // The list under the box follows the text (and values that arrive).
    input.sync_menu(hooks.suggest);
    let mut view =
      view::input(&look, input, &self.history, line, to.as_deref(), &chips);
    view.lines.extend(panel);
    if !waiting.is_empty() {
      if let Some((row, _)) = &mut view.cursor {
        *row += waiting.len();
      }
      view.lines.splice(0..0, waiting);
    }
    let list = self.task_rows(&status);
    with_tasks(&mut view, &full, &list);
    self.show(&view)?;
    Ok((entries, view.cursor))
  }

  /// Makes the box live while the main agent works: keys go into it at
  /// once (line buffering and echo are off; Ctrl+C still reaches the chat
  /// as a signal), pastes arrive whole, and [`Tui::live_poll`] hands out
  /// what the chat has to do. `prefill` (or the text left from a switch)
  /// is put in. False where the box cannot stay up (a short window, input
  /// that is not a terminal): keys then wait for the next box as before.
  pub fn live_start(&mut self, prefill: &str) -> bool {
    if self.live.is_some() {
      return true;
    }
    let on = self.footer.lock().expect("footer").on;
    if !on
      || !fixed_possible(ui::rows())
      || !std::io::IsTerminal::is_terminal(&io::stdin())
    {
      return false;
    }
    let draft = self.draft.take().unwrap_or_default();
    let text = join_text(prefill, &draft);
    if !self.turn_keys {
      set_canonical(false);
      self.turn_keys = true;
    }
    let _ = execute!(io::stdout(), event::EnableBracketedPaste);
    self.footer.lock().expect("footer").input = true;
    LIVE_BOX.store(true, Ordering::Relaxed);
    let _ = emit("\x1b[?25l");
    let mut input = Input::new(&text);
    input.busy = true;
    self.live = Some(Live {
      input,
      last_panel: None,
      entries: Vec::new(),
      dirty: true,
      drawn: None,
      last_key: None,
      queued: 0,
      cursor: None,
    });
    true
  }

  /// Whether the box is live (see [`Tui::live_start`]).
  pub fn live(&self) -> bool {
    self.live.is_some()
  }

  /// The end of the main agent's work: the box gives up the keys, and
  /// what is typed in it waits for the next [`Tui::read`].
  pub fn live_end(&mut self, hooks: &Hooks) -> io::Result<()> {
    let Some(live) = self.live.take() else {
      return Ok(());
    };
    let text = live.input.text.text();
    if !text.is_empty() {
      let draft = self.draft.take().unwrap_or_default();
      self.draft = Some(join_text(text, &draft));
    }
    let _ = execute!(io::stdout(), event::DisableBracketedPaste);
    self.turn_keys_off();
    self.footer.lock().expect("footer").input = false;
    LIVE_BOX.store(false, Ordering::Relaxed);
    let _ = emit("\x1b[?25h");
    self.show_idle((hooks.status)())
  }

  /// The keys typed since the last call, put into the live box, and what
  /// the chat has to do about them; draws the box when something changed
  /// (or now and then, for the status line and the panel).
  pub fn live_poll(
    &mut self,
    hooks: &Hooks,
    queued: &[(String, bool)],
  ) -> io::Result<Vec<LiveRead>> {
    let Some(mut live) = self.live.take() else {
      return Ok(Vec::new());
    };
    let got = self.live_keys(&mut live, hooks, queued);
    self.live = Some(live);
    got
  }

  /// Before a question above the box (an approval): every key typed so
  /// far goes into the box, and while the user is still typing the
  /// question waits until they pause (at most a few seconds), so that no
  /// key meant for the box answers it. Then the question has the
  /// keyboard until [`Tui::live_resume`].
  pub fn live_pause(
    &mut self,
    hooks: &Hooks,
    queued: &[(String, bool)],
  ) -> io::Result<Vec<LiveRead>> {
    let Some(mut live) = self.live.take() else {
      return Ok(Vec::new());
    };
    let mut got = self.live_keys(&mut live, hooks, queued)?;
    let start = Instant::now();
    while live.last_key.is_some_and(|t| t.elapsed() < SETTLE)
      && start.elapsed() < SETTLE_MAX
    {
      if live.input.hint.is_none() {
        live.input.hint =
          Some("a question is waiting: it shows when you pause typing".into());
        live.dirty = true;
      }
      if event::poll(Duration::from_millis(40))? {
        got.extend(self.live_keys(&mut live, hooks, queued)?);
      }
    }
    live.input.hint =
      Some("answer the question above · your text waits here".into());
    live.drawn = None;
    let result = self.live_keys(&mut live, hooks, queued);
    let _ = execute!(io::stdout(), event::DisableBracketedPaste);
    self.live = Some(live);
    got.extend(result?);
    Ok(got)
  }

  /// After the question: the box has the keys again.
  pub fn live_resume(&mut self) {
    let Some(live) = &mut self.live else {
      return;
    };
    live.input.hint = None;
    live.dirty = true;
    let _ = execute!(io::stdout(), event::EnableBracketedPaste);
    // The question's reader put back the settings it found; to be sure.
    set_canonical(false);
  }

  /// Ctrl+C while the model works: empties the live box; false when it
  /// was empty (then Ctrl+C stops the answer).
  pub fn live_clear(&mut self) -> bool {
    let Some(live) = &mut self.live else {
      return false;
    };
    if live.input.text.is_empty() {
      return false;
    }
    live.input.text.set("");
    live.input.completion = None;
    live.input.hint = Some("Ctrl+C again stops the answer".into());
    live.dirty = true;
    true
  }

  /// Puts `text` (a queued message taken back) into the live box, after
  /// what is typed there; false when the box is not live.
  pub fn live_put(&mut self, text: &str) -> bool {
    let Some(live) = &mut self.live else {
      return false;
    };
    let joined = join_text(live.input.text.text(), text);
    live.input.text.set(&joined);
    live.dirty = true;
    true
  }

  /// A note in place of the live box's status line, until the next key.
  pub fn live_hint(&mut self, text: impl Into<String>) {
    if let Some(live) = &mut self.live {
      live.input.hint = Some(text.into());
      live.dirty = true;
    }
  }

  fn live_keys(
    &mut self,
    live: &mut Live,
    hooks: &Hooks,
    queued: &[(String, bool)],
  ) -> io::Result<Vec<LiveRead>> {
    let mut got = Vec::new();
    let mut typed = false;
    live.input.queued = queued.len();
    if live.queued != queued.len() {
      live.queued = queued.len();
      live.dirty = true;
    }
    // A helper picked in the full screen (the Agents tab, the side pane):
    // watched at once, as Alt+digit, not after the turn.
    if let Some(name) = crate::fullscreen::guest::take_watch() {
      let ws = self.book.lock().expect("book").resolve(&name);
      if let Some(ws) = ws {
        got.push(LiveRead::Turn(TurnKey::Switch(Target::Helper(ws))));
        return Ok(got);
      }
    }
    for _ in 0..LIVE_KEYS {
      let event = match self.typeahead.pop_front() {
        Some(e) => Some(e),
        None => next_event(Duration::ZERO)?,
      };
      let Some(event) = event else {
        break;
      };
      live.dirty = true;
      live.last_key = Some(Instant::now());
      if let Some(m) = &mut self.mascot {
        m.poke(Instant::now());
      }
      let key = match event {
        Event::Key(key) => key,
        Event::Paste(text) => {
          self.focus.selected = None;
          live.input.paste(&text, &mut self.history);
          continue;
        }
        _ => continue,
      };
      let box_idle = live.input.text.is_empty()
        && live.input.completion.is_none()
        && live.input.search.is_none();
      let input = &mut live.input;
      match focus::route(key, &mut self.focus, &live.entries, false, box_idle) {
        Routed::Input => {
          typed = true;
          match input.key(
            key,
            &mut self.history,
            hooks.complete,
            hooks.suggest,
            hooks.sendable,
          ) {
            Action::None => {}
            Action::Submit(text) => {
              self.remember(&Read::Line(text.clone()));
              got.push(LiveRead::Line(text));
            }
            Action::Editor(text) => {
              input.text.set("");
              got.push(LiveRead::Editor(text));
              break;
            }
            Action::Eof => {
              input.hint = Some(
                "Ctrl+D leaves once the answer is done · Ctrl+C stops it"
                  .into(),
              )
            }
            Action::ClearScreen => {
              self.suspend()?;
              execute!(
                io::stdout(),
                Clear(ClearType::All),
                crossterm::cursor::MoveTo(0, 0)
              )?;
            }
            Action::CycleMode => input.hint = Some((hooks.cycle_mode)()),
            Action::Detach => {
              input.hint = (hooks.detach)().map(|n| format!("removed {n}"))
            }
            Action::ShowOutput => got.push(LiveRead::ShowOutput),
            Action::Withdraw => got.push(LiveRead::Withdraw),
            Action::Stop => got.push(LiveRead::Stop),
          }
        }
        Routed::Done => {}
        Routed::Hint(text) => input.hint = Some(text),
        Routed::Switch(Target::Main) => {
          input.hint = Some("on screen already".into())
        }
        Routed::Switch(target) => {
          got.push(LiveRead::Turn(TurnKey::Switch(target)));
          break;
        }
        Routed::Act(Act::Rename, ws) => {
          let book = self.book.lock().expect("book");
          let name = book.get(&ws).map_or(ws.clone(), |h| h.name.clone());
          input.text.set(&format!("/nick {name} "));
          input.hint = Some(format!("type the new name for {name}"));
        }
        Routed::Act(act, ws) => got.push(LiveRead::Turn(TurnKey::Act(act, ws))),
      }
    }
    let stale = live.drawn.is_none_or(|t| t.elapsed() >= LIVE_FRAME);
    if (live.dirty || stale) && fixed_possible(ui::rows()) {
      (live.entries, live.cursor) = self.draw_input(
        &mut live.input,
        hooks,
        &mut live.last_panel,
        typed,
        queued,
      )?;
      live.dirty = false;
      live.drawn = Some(Instant::now());
    }
    Ok(got)
  }

  /// Draws what the helper on screen did since the last look, at the end
  /// of its output.
  fn follow_view(&mut self) -> io::Result<()> {
    let Some(v) = &mut self.view else {
      return Ok(());
    };
    let (events, seq, lost) = {
      let book = self.book.lock().expect("book");
      match book.get(&v.workspace) {
        Some(h) => h.events_after(v.seen),
        None => (Vec::new(), v.seen, false),
      }
    };
    let mut text = String::new();
    if let Some(intro) = v.intro.take() {
      text.push_str(&v.transcript.note(&intro));
    }
    if lost {
      text.push_str(&v.transcript.note("… earlier output was not kept"));
    }
    for e in &events {
      text.push_str(&v.transcript.event(e));
    }
    v.seen = seq;
    if text.is_empty() {
      return Ok(());
    }
    emit(&transcript::crlf(&text))
  }

  /// Opens the view of the helper in `workspace` (or switches to it from
  /// another one): the alternate screen with its output so far, then
  /// live. False when the terminal is too small for it.
  pub fn watch(&mut self, workspace: &str) -> io::Result<bool> {
    if !fixed_possible(ui::rows()) {
      return Ok(false);
    }
    let mut buf = String::new();
    if self.view.is_none() {
      crate::anim::pause();
      // Where the main output ends, for the way back (see `unwatch`).
      let cursor = crossterm::cursor::position().ok();
      let main = std::mem::take(&mut *self.footer.lock().expect("footer"));
      self.main_footer = Some((main, cursor));
      buf.push_str("\x1b[?1049h");
      VIEW.store(true, Ordering::Relaxed);
    } else {
      *self.footer.lock().expect("footer") = Footer::default();
      buf.push_str("\x1b[r");
    }
    buf.push_str("\x1b[H\x1b[2J");
    emit(&buf)?;
    self.start_view(workspace);
    Ok(true)
  }

  fn start_view(&mut self, workspace: &str) {
    let (name, model) = {
      let mut book = self.book.lock().expect("book");
      // Its warning is seen now.
      book.seen(workspace);
      match book.get(workspace) {
        Some(h) => (h.name.clone(), h.model.clone()),
        None => (workspace.to_string(), None),
      }
    };
    let mut intro = format!("watching {name}");
    if name != workspace {
      intro.push_str(&format!(" ({workspace})"));
    }
    if let Some(m) = model {
      intro.push_str(&format!(" · {m}"));
    }
    intro.push_str(" · type to message it · Esc or Alt+0 back to main");
    self.view = Some(HelperView {
      workspace: workspace.to_string(),
      transcript: Transcript::new(ui::columns(), stdout_colors()),
      seen: 0,
      intro: Some(intro),
    });
    self.focus = Focus::default();
  }

  /// Draws the open view again from the start, e.g. after the editor
  /// (which may have left the alternate screen).
  pub fn redraw_view(&mut self) -> io::Result<()> {
    let Some(ws) = self.view.as_ref().map(|v| v.workspace.clone()) else {
      return Ok(());
    };
    *self.footer.lock().expect("footer") = Footer::default();
    emit("\x1b[?1049h\x1b[r\x1b[H\x1b[2J")?;
    self.start_view(&ws);
    Ok(())
  }

  /// Closes the helper's view: back to the main screen, where the
  /// conversation is as it was, and its footer is drawn again.
  pub fn unwatch(&mut self) -> io::Result<()> {
    if self.view.take().is_none() {
      return Ok(());
    }
    let (main, cursor) = self.main_footer.take().unwrap_or_default();
    let mut buf = String::from("\x1b[r\x1b[?1049l");
    {
      let mut f = self.footer.lock().expect("footer");
      *f = main;
      let same_size = f.cols == ui::columns() && f.rows == ui::rows();
      if f.on && same_size {
        // Terminals differ in whether leaving the alternate screen puts
        // the cursor back; this does, and sets the region again.
        if let Some((col, row)) = cursor {
          buf.push_str(&format!("\x1b[{};{}H", row + 1, col + 1));
        }
        buf.push_str(&format!("{SAVE}\x1b[1;{}r{RESTORE}", f.rows - f.height));
        f.last.clear();
      }
    }
    emit(&buf)?;
    VIEW.store(false, Ordering::Relaxed);
    crate::anim::resume();
    self.focus = Focus::default();
    Ok(())
  }

  /// Prints `text` into the open view (a note of the chat about the
  /// helper), or does nothing without one.
  pub fn view_note(&mut self, text: &str) -> io::Result<()> {
    let Some(v) = &mut self.view else {
      return Ok(());
    };
    let out = v.transcript.note(text);
    emit(&transcript::crlf(&out))
  }

  /// While the main agent works: the panel keys (the others are kept for
  /// the box). Only with helpers and the fixed footer; the first call
  /// switches the terminal's line buffering off, [`Tui::turn_keys_off`]
  /// back on.
  pub fn turn_key(&mut self) -> Option<TurnKey> {
    if self.live.is_some() || self.book.lock().expect("book").is_empty() {
      return None;
    }
    let on = self.footer.lock().expect("footer").on;
    if !on || !std::io::IsTerminal::is_terminal(&io::stdin()) {
      return None;
    }
    // A helper clicked in the full screen: watched at once, as Alt+digit.
    if let Some(name) = crate::fullscreen::guest::take_watch() {
      let ws = self.book.lock().expect("book").resolve(&name);
      if let Some(ws) = ws {
        return Some(TurnKey::Switch(Target::Helper(ws)));
      }
    }
    if !self.turn_keys {
      set_canonical(false);
      self.turn_keys = true;
    }
    let status = Status::default();
    while let Ok(Some(event)) = next_event(Duration::ZERO) {
      let Event::Key(key) = event else {
        if let Event::Paste(_) = event {
          self.typeahead.push_back(event);
        }
        continue;
      };
      let entries = self.entries(&status);
      let idle = self.typeahead.is_empty();
      match focus::route(key, &mut self.focus, &entries, false, idle) {
        Routed::Switch(Target::Helper(ws)) => {
          return Some(TurnKey::Switch(Target::Helper(ws)));
        }
        Routed::Act(act, ws) => return Some(TurnKey::Act(act, ws)),
        Routed::Input => {
          let ctrl = key.modifiers.contains(event::KeyModifiers::CONTROL);
          let stop =
            ctrl && matches!(key.code, event::KeyCode::Char('c' | 'd'));
          if !stop {
            self.typeahead.push_back(Event::Key(key));
          }
        }
        Routed::Switch(Target::Main) | Routed::Done | Routed::Hint(_) => {}
      }
    }
    None
  }

  /// The end of a turn: line buffering as before.
  pub fn turn_keys_off(&mut self) {
    if std::mem::take(&mut self.turn_keys) {
      set_canonical(true);
    }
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
    let _open = ListOpen::new();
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
      let asking = {
        let book = self.book.lock().expect("book");
        book.unasked().map(|h| h.workspace.clone())
      };
      if let Some(ws) = asking {
        self.draft = Some(input.text.text().to_string());
        break Read::Ask(ws);
      }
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
      let chips = (hooks.chips)();
      input.chips = chips.len();
      input.sync_menu(hooks.suggest);
      let mut view =
        view::input(&look, &mut input, &self.history, line, None, &chips);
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
          input.helpers = (hooks.status)().helpers;
          input.key(
            key,
            &mut self.history,
            hooks.complete,
            hooks.suggest,
            hooks.sendable,
          )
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
        // Only while the model works (the live box).
        Action::None | Action::Withdraw => {}
        // Helpers at work (see `Input::helpers`).
        Action::Stop => break Read::Stop,
        Action::CycleMode => input.hint = Some((hooks.cycle_mode)()),
        Action::Detach => {
          input.hint = (hooks.detach)().map(|name| format!("removed {name}"))
        }
        Action::Submit(text) => break Read::Line(text),
        Action::ShowOutput => break Read::Line("/output".into()),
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
        // Whoever lays the footer out next starts over.
        f.resized = true;
        if !f.on || f.input {
          continue;
        }
        let Some(idle) = f.idle.clone() else {
          continue;
        };
        let (columns, rows) = (ui::columns(), ui::rows());
        let v = idle.view(columns, rows, stdout_colors());
        if !fixed_possible(rows) {
          f.teardown(&mut buf);
        } else {
          f.layout(v.lines.len(), columns, rows, &mut buf);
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
  fn a_resize_back_to_the_same_size_still_starts_over() {
    let mut f = Footer::default();
    let mut buf = String::new();
    f.layout(4, 80, 24, &mut buf);
    f.paint(&lines(4), None, &mut buf);
    buf.clear();
    // Narrower and back between two frames: the size is the same, but
    // the rows on screen were cut meanwhile.
    f.resized = true;
    f.layout(4, 80, 24, &mut buf);
    assert!(buf.starts_with("\x1b7\x1b[r\x1b8\x1b[J"), "{buf:?}");
    buf.clear();
    f.paint(&lines(4), None, &mut buf);
    assert!(buf.contains("\x1b[21;1H\x1b[2K"), "every row anew: {buf:?}");
    buf.clear();
    f.layout(4, 80, 24, &mut buf);
    assert_eq!(buf, "", "once");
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

  fn idle_with(helpers: &[&str]) -> Idle {
    let mut b = Book::default();
    let now = Instant::now();
    for h in helpers {
      let ws = format!("app-{h}");
      b.update(h, &ws, chook_protocol::HelperState::Running, None, now);
    }
    Idle {
      status: Status {
        model: "m".into(),
        mode: "ask".into(),
        ..Status::default()
      },
      tasks: Vec::new(),
      face: None,
      to: None,
      entries: panel::entries(&b, None, panel::Main::default(), now),
      selected: None,
      viewing: Target::Main,
    }
  }

  /// Two helpers at work and one done, under the box: each row says
  /// what the helper was asked to do and what it does now; the done one
  /// is its result.
  #[test]
  fn the_footer_shows_what_each_helper_does() {
    use chook_protocol::{Event, HelperState, Usage, UsageUpdate};
    use std::time::Duration;
    let now = Instant::now();
    let ago = |s: u64| now - Duration::from_secs(s);
    let mut b = Book::default();
    let usage = |p: u64, c: u64, cost: f64| {
      Event::UsageUpdated(Box::new(UsageUpdate {
        source: chook_protocol::UsageSource::Answer,
        request: Usage::default(),
        turn: Some(Usage {
          prompt_tokens: Some(p),
          completion_tokens: Some(c),
          cost: Some(cost),
          ..Usage::default()
        }),
        session_cost: None,
        helpers_cost: None,
        context: Default::default(),
        budget: Default::default(),
      }))
    };
    let model = || Event::RequestStarted { model: "m".into() };
    let tool = |id: &str, label: &str| Event::ToolStarted {
      id: id.into(),
      tool: String::new(),
      label: label.into(),
      step: false,
    };
    b.update(
      "packaging",
      "app-packaging",
      HelperState::Running,
      None,
      ago(252),
    );
    b.set_task(
      "app-packaging",
      Some("CMake install, CPack, udev rules".into()),
    );
    for _ in 0..7 {
      b.event("packaging", "app-packaging", model());
    }
    b.event(
      "packaging",
      "app-packaging",
      tool("1", "edit_file CMakeLists.txt"),
    );
    b.event("packaging", "app-packaging", usage(48_200, 3_100, 0.031));
    b.update("tests", "app-tests", HelperState::Running, None, ago(130));
    b.set_task("app-tests", Some("Run the test suites".into()));
    b.event("tests", "app-tests", model());
    b.event(
      "tests",
      "app-tests",
      tool("2", "run `ctest --output-on-failure`"),
    );
    b.event(
      "tests",
      "app-tests",
      Event::ToolFinished {
        id: "2".into(),
        outcome: chook_protocol::Outcome::Done,
        title: None,
        detail: None,
        tool: None,
      },
    );
    b.event("tests", "app-tests", model());
    b.event("tests", "app-tests", usage(12_400, 900, 0.008));
    b.update("docs", "app-docs", HelperState::Running, None, ago(62));
    b.set_task("app-docs", Some("THIRD_PARTY.md and guides".into()));
    b.event("docs", "app-docs", model());
    b.event(
      "docs",
      "app-docs",
      Event::AssistantDelta {
        text: "Wrote THIRD_PARTY.md and the install guide.".into(),
      },
    );
    b.update("docs", "app-docs", HelperState::Done, None, now);
    b.set_result("app-docs", "app-docs finished · 2 files changed");
    let idle = Idle {
      status: Status {
        model: "gemini".into(),
        mode: "yolo".into(),
        ..Status::default()
      },
      tasks: Vec::new(),
      face: Some("(o>".into()),
      to: None,
      entries: panel::entries(&b, None, panel::Main::default(), now),
      selected: None,
      viewing: Target::Main,
    };
    let v = idle.view(100, 30, false);
    println!("{}", v.lines.join("\n"));
    let rows = &v.lines[v.lines.len() - 3..];
    assert!(rows[0].contains("1 ● packaging"), "{rows:#?}");
    assert!(rows[0].contains("CMake install, CPack"), "{rows:#?}");
    assert!(rows[0].contains("editing CMakeLists.txt"), "{rows:#?}");
    assert!(rows[0].trim_end().ends_with("4m12s"), "{rows:#?}");
    assert!(
      rows[1].contains("Run the test suites · thinking"),
      "{rows:#?}"
    );
    assert!(rows[1].contains("last: ran `ctest"), "{rows:#?}");
    assert!(rows[2].contains("3 ✓ docs"), "{rows:#?}");
    assert!(
      rows[2].contains("finished · 2 files changed · Wrote THIRD_PARTY.md"),
      "{rows:#?}"
    );
  }

  #[test]
  fn the_panel_sits_under_the_status_line_and_collapses() {
    let none = idle_with(&[]).view(60, 24, false);
    assert_eq!(none.lines.len(), 4, "box and status only: {:?}", none.lines);
    let two = idle_with(&["login", "docs"]).view(60, 24, false);
    assert_eq!(two.lines.len(), 6);
    assert!(two.lines[2].starts_with(" ╰"), "{:?}", two.lines);
    assert!(two.lines[3].contains("m · ask"), "{:?}", two.lines);
    assert!(two.lines[4].contains("1 ● login"), "{:?}", two.lines);
    assert!(two.lines[5].contains("2 ● docs"), "{:?}", two.lines);
  }

  #[test]
  fn the_task_list_sits_above_the_box_and_folds_on_short_terminals() {
    use chook_protocol::{TaskItem, TaskState};
    let task = |title: &str, state| TaskItem {
      id: title.into(),
      title: title.into(),
      state,
      helper: None,
      note: None,
    };
    let mut idle = idle_with(&["login"]);
    idle.tasks = vec![
      task("Read", TaskState::Done),
      task("Fix", TaskState::InProgress),
      task("Test", TaskState::Open),
    ];
    let v = idle.view(60, 30, false);
    // The list, then the box, the status line and the panel as before.
    assert_eq!(v.lines.len(), 4 + 5, "{:?}", v.lines);
    assert!(v.lines[0].contains("Tasks · 1/3 done"), "{:?}", v.lines);
    assert!(v.lines[2].contains("▸ Fix"), "{:?}", v.lines);
    assert!(v.lines[4].starts_with(" ╭"), "{:?}", v.lines);
    assert!(v.lines[6].starts_with(" ╰"), "{:?}", v.lines);
    assert!(v.lines[8].contains("1 ● login"), "{:?}", v.lines);
    // A short window: one line, and the box keeps its place under it.
    let v = idle.view(60, 16, false);
    assert!(
      v.lines[0].contains("▸ 1/3 done · current: Fix"),
      "{:?}",
      v.lines
    );
    assert!(v.lines[1].starts_with(" ╭"), "{:?}", v.lines);
    assert!(v.lines.len() + MIN_OUTPUT_ROWS <= 16);
    // The smallest fixed footer still has the line, and the
    // conversation its rows.
    let v = idle.view(60, 10, false);
    assert!(v.lines[0].contains("1/3 done"), "{:?}", v.lines);
    assert!(v.lines.len() + MIN_OUTPUT_ROWS <= 10);
  }

  #[test]
  fn short_terminals_cap_the_panel_and_keep_the_box() {
    let names: Vec<String> = (0..9).map(|i| format!("h{i}")).collect();
    let refs: Vec<&str> = names.iter().map(String::as_str).collect();
    let idle = idle_with(&refs);
    for (rows, panel_rows, status) in [
      (40, 6, true),
      (24, 6, true),
      (14, 5, true),
      (12, 3, false),
      (10, 1, false),
    ] {
      let v = idle.view(60, rows, false);
      let want = 3 + usize::from(status) + panel_rows;
      assert_eq!(v.lines.len(), want, "{rows} rows: {:?}", v.lines);
      assert!(v.lines.len() + MIN_OUTPUT_ROWS <= rows, "{rows} rows");
      let last = v.lines.last().unwrap();
      assert!(last.contains("more"), "{rows} rows: {last:?}");
    }
  }

  #[test]
  fn a_resize_lays_the_panel_out_again() {
    let idle = idle_with(&["日本語の助っ人", "docs"]);
    for cols in [120, 80, 50, 30, 20] {
      let v = idle.view(cols, 24, false);
      for line in &v.lines {
        assert!(crate::wrap::width(line) < cols, "{cols}: {line:?}");
      }
    }
    // The footer itself starts over at the new size.
    let mut f = Footer::default();
    let mut buf = String::new();
    let v = idle.view(80, 24, false);
    f.layout(v.lines.len(), 80, 24, &mut buf);
    f.paint(&v.lines, None, &mut buf);
    buf.clear();
    let v = idle.view(50, 30, false);
    f.layout(v.lines.len(), 50, 30, &mut buf);
    assert!(buf.starts_with("\x1b7\x1b[r\x1b8\x1b[J"), "{buf:?}");
    assert!(buf.contains(&format!("\x1b[1;{}r", 30 - v.lines.len())));
  }

  #[test]
  fn the_panel_adds_nothing_to_a_key() {
    let idle = idle_with(&["login", "docs", "tests"]);
    let mut lines = idle.view(80, 24, false).lines;
    let mut f = Footer::default();
    let mut buf = String::new();
    f.layout(lines.len(), 80, 24, &mut buf);
    f.paint(&lines, Some((1, 6)), &mut buf);
    buf.clear();
    lines[1] = lines[1].replacen("…", "h", 1);
    f.paint(&lines, Some((1, 7)), &mut buf);
    assert!(!buf.contains("2026"), "one row: {buf:?}");
    assert!(buf.len() < 60, "{} bytes: {buf:?}", buf.len());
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
