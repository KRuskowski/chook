//! The link between the full screen (the launcher, which hosts the chat
//! on a pseudo terminal) and the chat it hosts: a Unix socket the chat
//! finds as file descriptor [`FD`], named by [`ENV`].
//!
//! On it, the full screen asks the chat's engine the same JSON-RPC
//! methods the desktop app asks `chook serve` (`status`, `helpers/list`,
//! `memory/list`, `workspaces/list`, `board/list`, ...); the chat answers
//! them with `serve`'s own dispatch, so the panels show exactly what the
//! engine knows. A few methods of its own (`host/*`) carry what only the
//! terminal side has:
//!
//! - `host/command` (full screen → chat): run this line as if typed in
//!   the box, when the chat is next ready for one (`/merge NAME`).
//! - `host/type` (full screen → chat): put this text into the box.
//! - `host/exclusive` (chat → full screen, a request): give the program
//!   the chat starts next (the editor, a shell) the whole terminal, or
//!   take it back; answered once done.
//! - `host/bye` (chat → full screen): the chat ends; its last status.
//! - `host/picker` (chat → full screen): a list is open (`/model`), and
//!   takes PgUp and PgDn; or not any more.
//! - `host/earlier` (full screen → chat, a request): the part of a
//!   continued conversation before the one drawn last, for the mark
//!   `token` on its line, drawn `cols` wide (all of it with `all`); the
//!   answer is `{"text"}` (see `crate::past`).
//!
//! One compact JSON message per line, as `chook serve` frames them.

use std::collections::{HashMap, VecDeque};
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use serde_json::{Value, json};

/// The environment variable that tells the chat it is hosted.
pub const ENV: &str = "CHOOK_HOST_FD";
/// The descriptor of the socket in the chat.
pub const FD: i32 = 3;

pub const COMMAND: &str = "host/command";
pub const TYPE: &str = "host/type";
pub const EXCLUSIVE: &str = "host/exclusive";
pub const PICKER: &str = "host/picker";
pub const BYE: &str = "host/bye";
pub const EARLIER: &str = "host/earlier";

/// A message that came over the link.
#[derive(Debug, Clone, PartialEq)]
pub enum Incoming {
  Response {
    id: u64,
    result: Result<Value, String>,
  },
  Request {
    id: Option<u64>,
    method: String,
    params: Value,
  },
}

/// Parses one line; None for nonsense.
pub fn parse(line: &str) -> Option<Incoming> {
  let v: Value = serde_json::from_str(line).ok()?;
  let id = v.get("id").and_then(Value::as_u64);
  if let Some(method) = v.get("method").and_then(Value::as_str) {
    return Some(Incoming::Request {
      id,
      method: method.to_string(),
      params: v.get("params").cloned().unwrap_or(Value::Null),
    });
  }
  let id = id?;
  let result = match v.get("error") {
    Some(e) if !e.is_null() => Err(
      e.get("message")
        .and_then(Value::as_str)
        .unwrap_or("failed")
        .to_string(),
    ),
    _ => Ok(v.get("result").cloned().unwrap_or(Value::Null)),
  };
  Some(Incoming::Response { id, result })
}

fn request_line(id: Option<u64>, method: &str, params: Value) -> String {
  let mut v = json!({"jsonrpc": "2.0", "method": method, "params": params});
  if let Some(id) = id {
    v["id"] = json!(id);
  }
  format!("{v}\n")
}

fn response_line(id: u64, result: Result<Value, String>) -> String {
  let v = match result {
    Ok(r) => json!({"jsonrpc": "2.0", "id": id, "result": r}),
    Err(e) => json!({
      "jsonrpc": "2.0",
      "id": id,
      "error": {"code": -32000, "message": e},
    }),
  };
  format!("{v}\n")
}

/// The full screen's end: never blocks.
pub struct HostLink {
  stream: UnixStream,
  inbuf: Vec<u8>,
  outbuf: Vec<u8>,
  next_id: u64,
  /// The link is gone (the chat ended or never spoke).
  pub closed: bool,
}

impl HostLink {
  pub fn new(stream: UnixStream) -> io::Result<HostLink> {
    stream.set_nonblocking(true)?;
    Ok(HostLink {
      stream,
      inbuf: Vec::new(),
      outbuf: Vec::new(),
      next_id: 1,
      closed: false,
    })
  }

  pub fn fd(&self) -> i32 {
    use std::os::fd::AsRawFd;
    self.stream.as_raw_fd()
  }

  /// Sends a request; its answer comes with this id.
  pub fn request(&mut self, method: &str, params: Value) -> u64 {
    let id = self.next_id;
    self.next_id += 1;
    self
      .outbuf
      .extend_from_slice(request_line(Some(id), method, params).as_bytes());
    self.flush();
    id
  }

  pub fn notify(&mut self, method: &str, params: Value) {
    self
      .outbuf
      .extend_from_slice(request_line(None, method, params).as_bytes());
    self.flush();
  }

  pub fn respond(&mut self, id: u64, result: Result<Value, String>) {
    self
      .outbuf
      .extend_from_slice(response_line(id, result).as_bytes());
    self.flush();
  }

  pub fn wants_write(&self) -> bool {
    !self.outbuf.is_empty() && !self.closed
  }

  /// Writes what it can.
  pub fn flush(&mut self) {
    while !self.outbuf.is_empty() && !self.closed {
      match self.stream.write(&self.outbuf) {
        Ok(0) => self.closed = true,
        Ok(n) => {
          self.outbuf.drain(..n);
        }
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => return,
        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
        Err(_) => self.closed = true,
      }
    }
  }

  /// Reads what came; the complete messages.
  pub fn read(&mut self) -> Vec<Incoming> {
    let mut buf = [0u8; 16384];
    loop {
      match self.stream.read(&mut buf) {
        Ok(0) => {
          self.closed = true;
          break;
        }
        Ok(n) => self.inbuf.extend_from_slice(&buf[..n]),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
        Err(_) => {
          self.closed = true;
          break;
        }
      }
    }
    let mut out = Vec::new();
    while let Some(end) = self.inbuf.iter().position(|&b| b == b'\n') {
      let line: Vec<u8> = self.inbuf.drain(..=end).collect();
      if let Some(m) = parse(&String::from_utf8_lossy(&line)) {
        out.push(m);
      }
    }
    out
  }
}

/// What the full screen asked the chat's box to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
  /// Run this line as if typed and sent.
  Line(String),
  /// Put this text into the box.
  Type(String),
}

/// The chat's end.
struct Guest {
  writer: Mutex<UnixStream>,
  /// The chat's engine, until the chat ends.
  engine: Mutex<Option<chook_core::engine::Engine>>,
  commands: Mutex<VecDeque<Command>>,
  waiting: Mutex<HashMap<u64, mpsc::Sender<Result<Value, String>>>>,
  next_id: Mutex<u64>,
}

/// The socket, taken from the environment at the start (before any
/// thread), until the chat starts serving on it.
static SOCKET: Mutex<Option<UnixStream>> = Mutex::new(None);
static GUEST: OnceLock<Guest> = OnceLock::new();

/// Takes the link the launcher handed over, if it did; called first
/// thing in `main`, while the process has one thread. The variable goes
/// from the environment and the descriptor is closed for programs chook
/// starts, so neither reaches helpers or the model's commands.
pub fn adopt() {
  let Some(value) = std::env::var_os(ENV) else {
    return;
  };
  // SAFETY: called while the process has a single thread (see above).
  unsafe { std::env::remove_var(ENV) };
  if value.to_str() != Some(&FD.to_string()) {
    return;
  }
  // SAFETY: fstat only fills the struct for an open descriptor.
  let is_socket = unsafe {
    let mut st: libc::stat = std::mem::zeroed();
    libc::fstat(FD, &mut st) == 0 && st.st_mode & libc::S_IFMT == libc::S_IFSOCK
  };
  if !is_socket {
    return;
  }
  // SAFETY: the descriptor is an open socket, owned from here on.
  let stream = unsafe {
    libc::fcntl(FD, libc::F_SETFD, libc::FD_CLOEXEC);
    use std::os::fd::FromRawFd;
    UnixStream::from_raw_fd(FD)
  };
  *SOCKET.lock().expect("link") = Some(stream);
}

/// True when the chat runs inside the full screen.
pub fn hosted() -> bool {
  GUEST.get().is_some() || SOCKET.lock().is_ok_and(|s| s.is_some())
}

/// Starts answering the full screen's requests with `engine`. Must be
/// called inside the tokio runtime.
pub fn serve(engine: chook_core::engine::Engine) {
  let Some(stream) = SOCKET.lock().expect("link").take() else {
    return;
  };
  let Ok(reader) = stream.try_clone() else {
    return;
  };
  let guest = Guest {
    writer: Mutex::new(stream),
    engine: Mutex::new(Some(engine)),
    commands: Mutex::new(VecDeque::new()),
    waiting: Mutex::new(HashMap::new()),
    next_id: Mutex::new(1),
  };
  if GUEST.set(guest).is_err() {
    return;
  }
  let handle = tokio::runtime::Handle::current();
  std::thread::spawn(move || guest_reader(reader, handle));
}

fn guest() -> Option<&'static Guest> {
  GUEST.get()
}

fn guest_write(text: &str) {
  if let Some(g) = guest()
    && let Ok(mut w) = g.writer.lock()
  {
    let _ = w.write_all(text.as_bytes());
  }
}

fn guest_reader(stream: UnixStream, handle: tokio::runtime::Handle) {
  use std::io::BufRead;
  let reader = io::BufReader::new(stream);
  for line in reader.lines() {
    let Ok(line) = line else { break };
    let Some(msg) = parse(&line) else { continue };
    match msg {
      Incoming::Response { id, result } => {
        let tx = guest().and_then(|g| g.waiting.lock().ok()?.remove(&id));
        if let Some(tx) = tx {
          let _ = tx.send(result);
        }
      }
      Incoming::Request { id, method, params } => {
        if method == COMMAND || method == TYPE {
          let text = params
            .get(if method == COMMAND { "line" } else { "text" })
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
          let cmd = if method == COMMAND {
            Command::Line(text)
          } else {
            Command::Type(text)
          };
          if let Some(g) = guest() {
            g.commands.lock().expect("commands").push_back(cmd);
          }
          if let Some(id) = id {
            guest_write(&response_line(id, Ok(json!({}))));
          }
          continue;
        }
        if method == EARLIER {
          handle.spawn_blocking(move || {
            let num = |k: &str| params[k].as_u64().unwrap_or(0) as usize;
            let result = crate::past::earlier(
              params["token"].as_str().unwrap_or_default(),
              num("cols"),
              num("rows"),
              params["all"].as_bool().unwrap_or(false),
            )
            .map(|text| json!({"text": text}));
            if let Some(id) = id {
              guest_write(&response_line(id, result));
            }
          });
          continue;
        }
        let engine = guest().and_then(|g| g.engine.lock().ok()?.clone());
        let Some(engine) = engine else {
          if let Some(id) = id {
            guest_write(&response_line(id, Err("the chat has ended".into())));
          }
          continue;
        };
        handle.spawn(async move {
          let reply = crate::serve::dispatch(&engine, &method, params);
          let result = reply.await.map_err(|e| e.message);
          if let Some(id) = id {
            guest_write(&response_line(id, result));
          }
        });
      }
    }
  }
}

/// The helper of a `/watch NAME` the full screen asked for, if that is
/// the next thing it asked; taken while the main agent works.
pub fn take_watch() -> Option<String> {
  let mut q = guest()?.commands.lock().ok()?;
  let name = match q.front()? {
    Command::Line(l) => l.strip_prefix("/watch ")?.trim().to_string(),
    Command::Type(_) => return None,
  };
  q.pop_front();
  Some(name)
}

/// Closes the link: the reader stops and lets go of the engine, which
/// would otherwise keep the session's helpers' processes (and so the
/// end of the program) waiting.
pub fn stop() {
  let Some(g) = guest() else { return };
  // The last status, for the lines printed once the full screen is gone
  // (the conversation's id, its title, its cost).
  let engine = g.engine.lock().ok().and_then(|mut e| e.take());
  if let Some(engine) = engine
    && let Ok(status) = serde_json::to_value(engine.status())
  {
    guest_write(&request_line(None, BYE, status));
  }
  if let Ok(w) = g.writer.lock() {
    let _ = w.shutdown(std::net::Shutdown::Both);
  }
}

/// The next thing the full screen asked the box to do.
pub fn take_command() -> Option<Command> {
  guest()?.commands.lock().ok()?.pop_front()
}

/// Asks the full screen to give the whole terminal to a program the
/// chat starts next (`on`), or to take it back; waits until it did, at
/// most a few seconds. Nothing happens when the chat is not hosted.
pub fn exclusive(on: bool) {
  let Some(g) = guest() else { return };
  let (tx, rx) = mpsc::channel();
  let id = {
    let mut next = g.next_id.lock().expect("id");
    *next += 1;
    *next
  };
  g.waiting.lock().expect("waiting").insert(id, tx);
  guest_write(&request_line(Some(id), EXCLUSIVE, json!({"on": on})));
  let _ = rx.recv_timeout(Duration::from_secs(3));
}

/// Tells the full screen whether a list is open in the chat.
pub fn picker(open: bool) {
  if guest().is_some() {
    guest_write(&request_line(None, PICKER, json!({"open": open})));
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn messages_go_both_ways() {
    let (a, b) = UnixStream::pair().unwrap();
    let mut host = HostLink::new(a).unwrap();
    let id = host.request("status", json!({}));
    host.notify(COMMAND, json!({"line": "/merge x"}));
    let mut lines = io::BufReader::new(b.try_clone().unwrap());
    use std::io::BufRead;
    let mut first = String::new();
    lines.read_line(&mut first).unwrap();
    assert_eq!(
      parse(&first),
      Some(Incoming::Request {
        id: Some(id),
        method: "status".into(),
        params: json!({}),
      })
    );
    let mut second = String::new();
    lines.read_line(&mut second).unwrap();
    let Some(Incoming::Request {
      id: None,
      method,
      params,
    }) = parse(&second)
    else {
      panic!("{second}");
    };
    assert_eq!(method, COMMAND);
    assert_eq!(params["line"], "/merge x");
    let mut w = b;
    w.write_all(response_line(id, Ok(json!({"busy": true}))).as_bytes())
      .unwrap();
    w.write_all(response_line(9, Err("no such helper".into())).as_bytes())
      .unwrap();
    // Nonblocking: poll until both are in.
    let mut got = Vec::new();
    for _ in 0..100 {
      got.extend(host.read());
      if got.len() == 2 {
        break;
      }
      std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(
      got,
      [
        Incoming::Response {
          id,
          result: Ok(json!({"busy": true})),
        },
        Incoming::Response {
          id: 9,
          result: Err("no such helper".into()),
        },
      ]
    );
  }
}
