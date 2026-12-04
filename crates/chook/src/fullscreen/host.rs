//! The full screen on a real terminal: the launcher (see
//! `chook_core::relaunch`) starts the chat on a pseudo terminal of its
//! own, the way zellij or tmux start a shell, shows that terminal's
//! screen in its conversation pane and draws its own parts around it.
//!
//! The chat does not know much of this. It sees a terminal of the pane's
//! size, as its controlling terminal (so `/dev/tty`, Ctrl+C, the
//! approval prompts and the editor work as on any terminal), and draws
//! its usual inline layout on it: the conversation scrolling above the
//! input box. What it writes goes through the emulator ([`super::vt`]);
//! what the user types goes to it byte for byte, except for the full
//! screen's own keys and the mouse over its parts. Over the link
//! ([`super::link`]) the full screen asks the chat's engine for the
//! panels' contents, and the chat asks for the whole terminal when it
//! starts the editor or a shell.
//!
//! The real terminal is in raw mode on its alternate screen with mouse
//! reporting on; all of that is undone on the way out, after a panic,
//! and while chook is suspended (Ctrl+Z).

use std::collections::HashMap;
use std::io::{self, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde_json::{Value, json};

use super::grid::{self, Grid};
use super::keys::Tokenizer;
use super::link::{self, HostLink, Incoming};
use super::panels::{Effect, Tab, Want};
use super::scroll::osc52;
use super::ui::{Prefs, Ui};
use super::vt::Term;

/// At most this many frames a second.
const FRAME: Duration = Duration::from_millis(16);
/// How long a cut escape sequence waits for its rest.
const ESC_WAIT: Duration = Duration::from_millis(30);
/// How often the status and the helpers are asked for.
const POLL: Duration = Duration::from_millis(1000);
/// How often an open tab is filled again.
const TAB_POLL: Duration = Duration::from_secs(3);

/// The terminal modes the full screen switches on.
const ENTER: &str = "\x1b[?1049h\x1b[?25l\x1b[?1000h\x1b[?1002h\x1b[?1003h\
                     \x1b[?1006h\x1b[?2004h\x1b[H\x1b[2J";
/// And off again.
const LEAVE: &str = "\x1b[?1003l\x1b[?1002l\x1b[?1000l\x1b[?1006l\
                     \x1b[?2004l\x1b[?2026l\x1b[0m\x1b[?25h\x1b[?1049l";

/// The terminal's settings before raw mode, for the panic hook.
static SAVED: Mutex<Option<libc::termios>> = Mutex::new(None);
/// The write end of the signal pipe.
static SIGNAL_FD: AtomicI32 = AtomicI32::new(-1);

extern "C" fn on_signal(_: libc::c_int) {
  let fd = SIGNAL_FD.load(Ordering::Relaxed);
  if fd >= 0 {
    // SAFETY: write is async-signal-safe; a full pipe just drops it.
    unsafe { libc::write(fd, b"!".as_ptr().cast(), 1) };
  }
}

/// Size of the terminal on `fd`: columns, rows.
pub fn size_of(fd: RawFd) -> Option<(usize, usize)> {
  // SAFETY: winsize is plain data filled in by the ioctl.
  unsafe {
    let mut ws: libc::winsize = std::mem::zeroed();
    if libc::ioctl(fd, libc::TIOCGWINSZ, &mut ws) == 0 && ws.ws_col > 0 {
      Some((usize::from(ws.ws_col), usize::from(ws.ws_row)))
    } else {
      None
    }
  }
}

fn set_size(fd: RawFd, cols: usize, rows: usize) {
  let ws = libc::winsize {
    ws_row: rows.min(u16::MAX as usize) as u16,
    ws_col: cols.min(u16::MAX as usize) as u16,
    ws_xpixel: 0,
    ws_ypixel: 0,
  };
  // SAFETY: TIOCSWINSZ reads the struct.
  unsafe { libc::ioctl(fd, libc::TIOCSWINSZ, &ws) };
}

fn raw_mode() -> io::Result<()> {
  // SAFETY: termios is plain data filled in by tcgetattr on stdin.
  unsafe {
    let mut t: libc::termios = std::mem::zeroed();
    if libc::tcgetattr(0, &mut t) != 0 {
      return Err(io::Error::last_os_error());
    }
    let mut saved = SAVED.lock().expect("saved");
    if saved.is_none() {
      *saved = Some(t);
    }
    libc::cfmakeraw(&mut t);
    if libc::tcsetattr(0, libc::TCSANOW, &t) != 0 {
      return Err(io::Error::last_os_error());
    }
  }
  Ok(())
}

fn cooked_mode() {
  if let Ok(saved) = SAVED.lock()
    && let Some(t) = *saved
  {
    // SAFETY: puts back the settings read in raw_mode.
    unsafe { libc::tcsetattr(0, libc::TCSANOW, &t) };
  }
}

fn out(bytes: &[u8]) {
  let mut o = io::stdout().lock();
  let _ = o.write_all(bytes);
  let _ = o.flush();
}

/// Gives the terminal back if the full screen panics.
fn install_panic_hook() {
  let previous = std::panic::take_hook();
  std::panic::set_hook(Box::new(move |info| {
    out(LEAVE.as_bytes());
    cooked_mode();
    previous(info);
  }));
}

/// A pseudo terminal: the side chook reads and writes, and the side the
/// chat gets as its terminal.
struct Pty {
  master: OwnedFd,
  slave: OwnedFd,
}

impl Pty {
  fn open(cols: usize, rows: usize) -> io::Result<Pty> {
    // SAFETY: the standard sequence for a new pseudo terminal; every
    // result is checked, and the descriptors are owned from here on.
    unsafe {
      let m =
        libc::posix_openpt(libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC);
      if m < 0 {
        return Err(io::Error::last_os_error());
      }
      let master = OwnedFd::from_raw_fd(m);
      if libc::grantpt(m) != 0 || libc::unlockpt(m) != 0 {
        return Err(io::Error::last_os_error());
      }
      // ptsname's buffer is static; the launcher has one thread here.
      let name = libc::ptsname(m);
      if name.is_null() {
        return Err(io::Error::last_os_error());
      }
      let name = std::ffi::CStr::from_ptr(name).to_owned();
      let s = libc::open(
        name.as_ptr(),
        libc::O_RDWR | libc::O_NOCTTY | libc::O_CLOEXEC,
      );
      if s < 0 {
        return Err(io::Error::last_os_error());
      }
      let slave = OwnedFd::from_raw_fd(s);
      let flags = libc::fcntl(m, libc::F_GETFL);
      libc::fcntl(m, libc::F_SETFL, flags | libc::O_NONBLOCK);
      set_size(m, cols, rows);
      Ok(Pty { master, slave })
    }
  }
}

/// What the launcher does while a chat runs.
struct Host {
  ui: Ui,
  term: Term,
  pty: Pty,
  tokens: Tokenizer,
  last: Option<Grid>,
  dirty: bool,
  last_frame: Instant,
  /// Keys for the chat that did not fit into the terminal yet.
  to_chat: Vec<u8>,
  /// The chat has the whole terminal (its editor, a shell).
  exclusive: bool,
  signals: (OwnedFd, OwnedFd),
  /// The terminal went away (the window was closed).
  gone: bool,
  /// The request for the earlier part of a continued conversation that
  /// is on its way.
  earlier: Option<Asked>,
}

/// A request for the earlier part of a continued conversation.
struct Asked {
  id: u64,
  /// The mark's token.
  token: String,
  /// For Home: the view goes to the top once it is there.
  top: bool,
}

/// Runs the chat in the full screen, for every restart it asks for, and
/// returns its exit code.
pub fn run(data_dir: &Path, prefs: Prefs, colors: bool) -> Result<i32> {
  let (cols, rows) = size_of(1).context("the output is not a terminal")?;
  let mut ui = Ui::new(cols, rows, prefs, colors);
  ui.place = place();
  let (w, h) = ui.inner_size();
  let pty = Pty::open(w, h).context("cannot open a pseudo terminal")?;
  let signals = signal_pipe()?;
  raw_mode().context("cannot switch the terminal to raw mode")?;
  install_panic_hook();
  out(ENTER.as_bytes());
  let mut host = Host {
    ui,
    term: Term::new(w, h),
    pty,
    tokens: Tokenizer::default(),
    last: None,
    dirty: true,
    last_frame: Instant::now() - FRAME,
    to_chat: Vec::new(),
    exclusive: false,
    signals,
    gone: false,
    earlier: None,
  };
  let result =
    chook_core::relaunch::run_with(data_dir, &mut |cmd| host.run_chat(cmd));
  out(host.term.modes_off().as_bytes());
  out(LEAVE.as_bytes());
  cooked_mode();
  // The alternate screen is gone; say where the conversation is.
  let code = result.as_ref().copied().unwrap_or(1);
  print!("{}", host.summary(code));
  let _ = io::stdout().flush();
  result
}

/// The project's or folder's name for the tab bar.
fn place() -> String {
  std::env::current_dir()
    .ok()
    .and_then(|d| d.file_name().map(|n| n.to_string_lossy().into_owned()))
    .unwrap_or_default()
}

fn signal_pipe() -> Result<(OwnedFd, OwnedFd)> {
  let mut fds = [0; 2];
  // SAFETY: pipe2 fills two descriptors, owned below.
  if unsafe {
    libc::pipe2(fds.as_mut_ptr(), libc::O_CLOEXEC | libc::O_NONBLOCK)
  } != 0
  {
    return Err(io::Error::last_os_error()).context("cannot make a pipe");
  }
  // SAFETY: just created.
  let (r, w) =
    unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
  SIGNAL_FD.store(w.as_raw_fd(), Ordering::Relaxed);
  // SAFETY: a handler that only writes to the pipe.
  unsafe {
    let mut sa: libc::sigaction = std::mem::zeroed();
    sa.sa_sigaction = on_signal as usize;
    sa.sa_flags = libc::SA_RESTART;
    libc::sigemptyset(&mut sa.sa_mask);
    libc::sigaction(libc::SIGWINCH, &sa, std::ptr::null_mut());
    libc::sigaction(libc::SIGCHLD, &sa, std::ptr::null_mut());
  }
  Ok((r, w))
}

impl Host {
  /// Starts the chat from `cmd` on the pseudo terminal and shows it
  /// until it ends.
  fn run_chat(&mut self, cmd: &mut Command) -> Result<ExitStatus> {
    let (mine, theirs) = UnixStream::pair().context("cannot make the link")?;
    let mut link = HostLink::new(mine)?;
    let theirs_fd = theirs.as_raw_fd();
    cmd
      .stdin(Stdio::from(self.pty.slave.try_clone()?))
      .stdout(Stdio::from(self.pty.slave.try_clone()?))
      .stderr(Stdio::from(self.pty.slave.try_clone()?))
      .env(link::ENV, link::FD.to_string())
      // The emulator does not show pictures: one line each.
      .env("CHOOK_IMAGES", "text");
    // SAFETY: only async-signal-safe calls between fork and exec: a new
    // session with the pseudo terminal as its terminal, and the link as
    // descriptor 3.
    unsafe {
      cmd.pre_exec(move || {
        if libc::setsid() < 0 {
          return Err(io::Error::last_os_error());
        }
        if libc::ioctl(0, libc::TIOCSCTTY as _, 0) < 0 {
          return Err(io::Error::last_os_error());
        }
        if theirs_fd == link::FD {
          let flags = libc::fcntl(theirs_fd, libc::F_GETFD);
          libc::fcntl(theirs_fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC);
        } else if libc::dup2(theirs_fd, link::FD) < 0 {
          return Err(io::Error::last_os_error());
        }
        Ok(())
      });
    }
    // A request of the chat before (a restart) gets no answer.
    self.earlier = None;
    let mut child = cmd.spawn().context("cannot start the session")?;
    drop(theirs);
    chook_core::relaunch::watch(child.id());
    let status = self.follow(&mut child, &mut link);
    chook_core::relaunch::watch(0);
    status
  }

  fn follow(
    &mut self,
    child: &mut Child,
    link: &mut HostLink,
  ) -> Result<ExitStatus> {
    let mut wants: HashMap<u64, Want> = HashMap::new();
    let mut last_poll = Instant::now() - POLL;
    let mut last_tab_poll = Instant::now();
    let mut pending_since: Option<Instant> = None;
    loop {
      if let Some(status) = child.try_wait()? {
        self.drain_chat();
        // Its last words on the link (its status at the end).
        for msg in link.read() {
          self.on_link(msg, link, &mut wants);
        }
        if self.exclusive {
          self.set_exclusive(false);
        }
        self.render(true);
        return Ok(status);
      }
      let now = Instant::now();
      let polling = wants.values().any(|w| *w == Want::Status);
      if !self.exclusive
        && !polling
        && now.duration_since(last_poll) >= POLL
        && !link.closed
      {
        last_poll = now;
        for (want, method) in [
          (Want::Status, chook_protocol::method::STATUS),
          (Want::Helpers, chook_protocol::method::HELPERS_LIST),
        ] {
          let id = link.request(method, json!({}));
          wants.insert(id, want);
        }
      }
      if !self.exclusive
        && self.ui.tab != Tab::Chat
        && now.duration_since(last_tab_poll) >= TAB_POLL
      {
        last_tab_poll = now;
        let effects = self.ui.panels.refresh(self.ui.tab);
        self.apply(effects, link, &mut wants);
      }
      // Wait for something, at most until the next frame is due.
      let timeout = if self.tokens.pending() {
        ESC_WAIT
      } else if self.dirty {
        FRAME.saturating_sub(now.duration_since(self.last_frame))
      } else {
        Duration::from_millis(250)
      };
      let mut fds = vec![
        libc::pollfd {
          fd: self.signals.0.as_raw_fd(),
          events: libc::POLLIN,
          revents: 0,
        },
        libc::pollfd {
          fd: self.pty.master.as_raw_fd(),
          events: libc::POLLIN
            | if self.to_chat.is_empty() {
              0
            } else {
              libc::POLLOUT
            },
          revents: 0,
        },
        libc::pollfd {
          fd: link.fd(),
          events: if link.closed {
            0
          } else {
            libc::POLLIN | if link.wants_write() { libc::POLLOUT } else { 0 }
          },
          revents: 0,
        },
      ];
      if !self.gone {
        fds.push(libc::pollfd {
          fd: 0,
          events: libc::POLLIN,
          revents: 0,
        });
      }
      let ms = timeout.as_millis().min(1000) as i32;
      // SAFETY: fds is a valid array of pollfd for its length.
      let n =
        unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, ms) };
      if n < 0 {
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
          return Err(e).context("poll");
        }
        continue;
      }
      if fds[0].revents != 0 {
        self.on_signals();
      }
      if fds[1].revents & libc::POLLIN != 0 {
        self.read_chat();
      }
      if fds[1].revents & libc::POLLOUT != 0 || !self.to_chat.is_empty() {
        self.write_chat();
      }
      if fds[2].revents != 0 {
        link.flush();
        for msg in link.read() {
          self.on_link(msg, link, &mut wants);
        }
      }
      if fds.len() > 3 && fds[3].revents != 0 {
        self.read_terminal(link, &mut wants);
        pending_since = self.tokens.pending().then_some(Instant::now());
      } else if self.tokens.pending()
        && pending_since.is_some_and(|t| t.elapsed() >= ESC_WAIT)
      {
        let tokens = self.tokens.flush();
        pending_since = None;
        self.handle_tokens(tokens, link, &mut wants);
      }
      if self.ui.toast.is_some() {
        self.dirty = true;
      }
      self.fit_chat();
      self.ask_earlier(link);
      self.render(false);
    }
  }

  /// The chat's screen has the size of the pane (which changes with the
  /// window, the side pane and the hint bar).
  fn fit_chat(&mut self) {
    if self.exclusive {
      return;
    }
    let (w, h) = self.ui.inner_size();
    if self.term.size() != (w, h) {
      self.term.resize(w, h);
      set_size(self.pty.master.as_raw_fd(), w, h);
      self.dirty = true;
    }
  }

  fn on_signals(&mut self) {
    let mut buf = [0u8; 64];
    // SAFETY: reading into a local buffer.
    while unsafe {
      libc::read(
        self.signals.0.as_raw_fd(),
        buf.as_mut_ptr().cast(),
        buf.len(),
      )
    } > 0
    {}
    if let Some((cols, rows)) = size_of(1)
      && (cols, rows) != (self.ui.cols, self.ui.rows)
    {
      self.ui.resize(cols, rows);
      self.last = None;
      self.dirty = true;
      if self.exclusive {
        set_size(self.pty.master.as_raw_fd(), cols, rows);
      }
    }
  }

  fn read_chat(&mut self) {
    let mut buf = [0u8; 65536];
    for _ in 0..16 {
      // SAFETY: reading into a local buffer.
      let n = unsafe {
        libc::read(
          self.pty.master.as_raw_fd(),
          buf.as_mut_ptr().cast(),
          buf.len(),
        )
      };
      if n <= 0 {
        break;
      }
      let bytes = &buf[..n as usize];
      if self.exclusive {
        out(bytes);
        continue;
      }
      self.term.feed(bytes);
      let replies = self.term.take_replies();
      self.to_chat.extend_from_slice(&replies);
      let pass = self.term.take_passthrough();
      if !pass.is_empty() {
        out(&pass);
      }
      if self.term.take_dirty() {
        self.dirty = true;
      }
    }
  }

  /// Whatever the chat wrote before it ended.
  fn drain_chat(&mut self) {
    self.read_chat();
  }

  fn write_chat(&mut self) {
    while !self.to_chat.is_empty() {
      // SAFETY: writing from a live buffer.
      let n = unsafe {
        libc::write(
          self.pty.master.as_raw_fd(),
          self.to_chat.as_ptr().cast(),
          self.to_chat.len(),
        )
      };
      if n <= 0 {
        return;
      }
      self.to_chat.drain(..n as usize);
    }
  }

  fn read_terminal(
    &mut self,
    link: &mut HostLink,
    wants: &mut HashMap<u64, Want>,
  ) {
    let mut buf = [0u8; 16384];
    // SAFETY: reading into a local buffer; not through std's buffered
    // stdin, whose buffer poll would not see.
    let n = unsafe { libc::read(0, buf.as_mut_ptr().cast(), buf.len()) };
    if n == 0
      || (n < 0
        && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted)
    {
      // The terminal is gone; the chat gets SIGHUP from the launcher.
      self.gone = true;
      return;
    }
    if n < 0 {
      return;
    }
    let n = n as usize;
    if self.exclusive {
      self.to_chat.extend_from_slice(&buf[..n]);
      self.write_chat();
      return;
    }
    let tokens = self.tokens.feed(&buf[..n]);
    self.handle_tokens(tokens, link, wants);
  }

  fn handle_tokens(
    &mut self,
    tokens: Vec<super::keys::Token>,
    link: &mut HostLink,
    wants: &mut HashMap<u64, Want>,
  ) {
    for t in tokens {
      let effects = self.ui.token(&self.term, t, Instant::now());
      self.apply(effects, link, wants);
      self.dirty = true;
    }
    self.write_chat();
  }

  fn apply(
    &mut self,
    effects: Vec<Effect>,
    link: &mut HostLink,
    wants: &mut HashMap<u64, Want>,
  ) {
    let effects = self.ui.settle(effects, Instant::now());
    for e in effects {
      match e {
        Effect::Forward(bytes) => self.to_chat.extend_from_slice(&bytes),
        Effect::Rpc(want, method, params) => {
          if link.closed {
            continue;
          }
          let id = link.request(method, params);
          wants.insert(id, want);
        }
        Effect::Command(line) => {
          link.notify(link::COMMAND, json!({"line": line}))
        }
        Effect::Type(text) => link.notify(link::TYPE, json!({"text": text})),
        Effect::Copy(text) => out(osc52(&text).as_bytes()),
        Effect::Diff(path) => {
          let lines = git_diff(&path);
          self.ui.panels.data.show_diff(path, lines);
        }
        Effect::Suspend => self.suspend(),
        Effect::Show(_) | Effect::Toast(_) => {}
      }
    }
    self.dirty = true;
  }

  /// Asks the chat for the earlier part of a continued conversation
  /// when the view comes within a screen of its mark, or the whole
  /// conversation is wanted (Home, a search).
  fn ask_earlier(&mut self, link: &mut HostLink) {
    if self.earlier.is_some() || self.exclusive || link.closed {
      return;
    }
    let Some(mark) = self.term.earlier() else {
      self.ui.earlier_all = false;
      return;
    };
    let (cols, rows) = self.term.size();
    let top = self.ui.viewer.line_at_row(&self.term, 0);
    let all = std::mem::take(&mut self.ui.earlier_all);
    if !all && mark.line + (rows as u64) < top {
      return;
    }
    let token = mark.token.clone();
    let id = link.request(
      link::EARLIER,
      json!({"token": token, "cols": cols, "rows": rows, "all": all}),
    );
    let top = all && self.ui.viewer.offset >= self.term.history_len();
    self.earlier = Some(Asked { id, token, top });
  }

  /// The earlier part came: in place of its mark, the view where it was
  /// (a search finds in it too).
  fn put_earlier(&mut self, asked: Asked, result: Result<Value, String>) {
    let text = match result {
      Ok(v) => v["text"].as_str().unwrap_or_default().to_string(),
      Err(_) => {
        self.term.drop_earlier(&asked.token);
        self.dirty = true;
        return;
      }
    };
    if !self.term.put_earlier(&asked.token, &text) {
      return;
    }
    let viewer = &mut self.ui.viewer;
    viewer.grew(&self.term);
    if asked.top {
      viewer.jump_top(&self.term);
    }
    viewer.selection = None;
    if let Some(s) = viewer.search.clone() {
      viewer.find(&self.term, &s.query);
      if let Some(found) = &mut viewer.search {
        found.editing = s.editing;
      }
    }
    self.dirty = true;
  }

  fn on_link(
    &mut self,
    msg: Incoming,
    link: &mut HostLink,
    wants: &mut HashMap<u64, Want>,
  ) {
    match msg {
      Incoming::Response { id, result }
        if self.earlier.as_ref().is_some_and(|a| a.id == id) =>
      {
        let asked = self.earlier.take().expect("checked");
        self.put_earlier(asked, result);
      }
      Incoming::Response { id, result } => {
        let Some(want) = wants.remove(&id) else {
          return;
        };
        let tab = self.ui.tab;
        let effects = self.ui.panels.answer(tab, want, result);
        self.apply(effects, link, wants);
      }
      Incoming::Request { id, method, params } => {
        let result = match method.as_str() {
          link::EXCLUSIVE => {
            let on = params.get("on").and_then(Value::as_bool).unwrap_or(false);
            self.set_exclusive(on);
            Ok(json!({}))
          }
          link::BYE => {
            if let Ok(status) = serde_json::from_value(params) {
              self.ui.panels.data.status = Some(status);
            }
            Ok(json!({}))
          }
          link::PICKER => {
            self.ui.picker =
              params.get("open").and_then(Value::as_bool).unwrap_or(false);
            Ok(json!({}))
          }
          other => Err(format!("no method `{other}`")),
        };
        if let Some(id) = id {
          link.respond(id, result);
        }
      }
    }
  }

  /// Gives the whole terminal to the chat's program (`on`), or takes it
  /// back.
  fn set_exclusive(&mut self, on: bool) {
    if on == self.exclusive {
      return;
    }
    self.exclusive = on;
    if on {
      out(self.term.modes_off().as_bytes());
      out(LEAVE.as_bytes());
      let (c, r) = (self.ui.cols, self.ui.rows);
      set_size(self.pty.master.as_raw_fd(), c, r);
    } else {
      out(ENTER.as_bytes());
      out(self.term.modes_on().as_bytes());
      let (w, h) = self.ui.inner_size();
      self.term.resize(w, h);
      set_size(self.pty.master.as_raw_fd(), w, h);
      self.last = None;
      self.dirty = true;
    }
  }

  /// Ctrl+Z: the terminal as it was, chook stopped; on `fg`, all back.
  fn suspend(&mut self) {
    out(self.term.modes_off().as_bytes());
    out(LEAVE.as_bytes());
    cooked_mode();
    // SAFETY: stops this process group (the shell's job: the launcher,
    // and a script that started it), as the terminal's own Ctrl+Z does.
    // The chat, in a session of its own, runs on; its output waits in the
    // pseudo terminal.
    unsafe { libc::kill(0, libc::SIGTSTP) };
    let _ = raw_mode();
    out(ENTER.as_bytes());
    out(self.term.modes_on().as_bytes());
    if let Some((c, r)) = size_of(1) {
      self.ui.resize(c, r);
    }
    self.last = None;
    self.dirty = true;
  }

  fn render(&mut self, force: bool) {
    if self.exclusive || self.gone {
      return;
    }
    if !self.dirty && !force {
      return;
    }
    let now = Instant::now();
    if !force && now.duration_since(self.last_frame) < FRAME {
      return;
    }
    self.last_frame = now;
    self.dirty = false;
    let (frame, cursor) = self.ui.render(&self.term, now);
    let mut bytes = String::from("\x1b[?2026h\x1b[?25l");
    bytes.push_str(&grid::diff(self.last.as_ref(), &frame));
    if let Some((x, y)) = cursor {
      bytes.push_str(&format!("\x1b[{};{}H\x1b[?25h", y + 1, x + 1));
    }
    bytes.push_str("\x1b[?2026l");
    out(bytes.as_bytes());
    self.last = Some(frame);
  }

  /// What is printed on the normal screen once the full screen is gone.
  fn summary(&self, code: i32) -> String {
    let mut s = String::new();
    if code != 0 && code != i32::from(chook_core::relaunch::RESTART_CODE) {
      // The chat's last words (an error) were on the alternate screen.
      let text = self.term.text();
      let lines: Vec<&str> =
        text.lines().filter(|l| !l.trim().is_empty()).collect();
      for l in &lines[lines.len().saturating_sub(12)..] {
        s.push_str(l.trim_end());
        s.push('\n');
      }
    }
    let Some(st) = &self.ui.panels.data.status else {
      return s;
    };
    let mut first = format!("chook {}", crate::version_cmd::VERSION_TEXT);
    if let Some(t) = st.title.as_deref().filter(|t| !t.is_empty()) {
      first.push_str(&format!(" · \"{t}\""));
    }
    if let Some(c) = crate::chat::total_cost(st.session_cost, st.helpers_cost) {
      first.push_str(&format!(" · ${c:.4}"));
    }
    let helpers = self.ui.panels.data.helpers.len();
    if helpers > 0 {
      first.push_str(&format!(" · {helpers} helpers"));
    }
    s.push_str(&first);
    s.push('\n');
    if let Some(id) = &st.conversation {
      s.push_str(&format!("conversation saved: chook --resume {id}\n"));
    }
    s
  }
}

/// The diff of `path` against the last commit, by git, for the Files
/// tab; a line that says why when there is none.
fn git_diff(path: &str) -> Vec<String> {
  let output = Command::new("git")
    .args(["--no-pager", "diff", "--no-color", "HEAD", "--", path])
    .stdin(Stdio::null())
    .stderr(Stdio::piped())
    .output();
  match output {
    Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
      .lines()
      .map(|l| l.replace('\t', "    "))
      .collect(),
    Ok(o) => vec![format!(
      "no diff: {}",
      String::from_utf8_lossy(&o.stderr).trim()
    )],
    Err(e) => vec![format!("no diff: git did not start ({e})")],
  }
}
