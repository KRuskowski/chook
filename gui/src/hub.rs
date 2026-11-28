//! The connections of all sessions: one `chook serve --stdio` per tab.
//! [`Hub::exchange`] starts the processes the sessions ask for, moves
//! lines from each process to its session and requests back, and ends
//! the processes of closed sessions. The window and the end-to-end
//! tests both use it, so what they test is what runs.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use crate::app::App;
use crate::model::Incoming;
use crate::rpc::Connection;

/// How long a closed session's process gets to stop on its own.
const GRACE: Duration = Duration::from_secs(3);

/// The running processes, by session id.
#[derive(Default)]
pub struct Hub {
  conns: HashMap<u64, Connection>,
}

impl Hub {
  pub fn new() -> Hub {
    Hub::default()
  }

  /// The number of running processes.
  pub fn len(&self) -> usize {
    self.conns.len()
  }

  pub fn is_empty(&self) -> bool {
    self.conns.is_empty()
  }

  /// Whether session `id` has a process.
  pub fn has(&self, id: u64) -> bool {
    self.conns.contains_key(&id)
  }

  /// One round: starts what the sessions ask for with `spawn` (a folder
  /// to a connection, or why not), stops what they closed, and moves
  /// lines and requests. Returns the folders chook was started in.
  pub fn exchange(
    &mut self,
    app: &mut App,
    spawn: &mut dyn FnMut(&Path) -> Result<Connection, String>,
  ) -> Vec<PathBuf> {
    let mut opened = Vec::new();
    for (id, dir) in app.take_open_requests() {
      if let Some(old) = self.conns.remove(&id) {
        close_later(old, Vec::new());
      }
      match spawn(&dir) {
        Ok(conn) => {
          self.conns.insert(id, conn);
          app.session_started(id, &dir);
          opened.push(dir);
        }
        Err(why) => app.session_failed(id, why),
      }
    }
    for id in app.take_close_requests() {
      if let Some(c) = self.conns.remove(&id) {
        close_later(c, Vec::new());
      }
      let recent = app.recent.clone();
      app.with_session(id, |a| a.back_to_choice(recent, None));
    }
    for (id, requests) in app.take_closed() {
      if let Some(c) = self.conns.remove(&id) {
        close_later(c, requests);
      }
    }
    let ids: Vec<u64> = self.conns.keys().copied().collect();
    for id in ids {
      let Some(conn) = self.conns.get_mut(&id) else {
        continue;
      };
      let mut incoming = conn.drain();
      for i in &mut incoming {
        if let Incoming::Closed(why) = i {
          // Give the process a moment to report how it ended.
          let deadline = Instant::now() + Duration::from_millis(300);
          while Instant::now() < deadline {
            if let Some(status) = conn.exit_status() {
              *why = format!("chook serve ended: {status}");
              break;
            }
            thread::sleep(Duration::from_millis(20));
          }
        }
      }
      if !incoming.is_empty() {
        app.pump_session(id, incoming);
      }
      for request in app.take_outbox_of(id) {
        if conn.send(&request).is_err() {
          break;
        }
      }
    }
    opened
  }

  /// The window closes: every session asks its engine to stop, and the
  /// processes get `grace` to end before they are killed.
  pub fn shutdown(&mut self, app: &mut App, grace: Duration) {
    let requests: HashMap<u64, Vec<chook_protocol::Request>> =
      app.shutdown_all().into_iter().collect();
    let mut waits = Vec::new();
    for (id, mut conn) in self.conns.drain() {
      for r in requests.get(&id).into_iter().flatten() {
        let _ = conn.send(r);
      }
      waits.push(thread::spawn(move || conn.close(grace)));
    }
    for w in waits {
      let _ = w.join();
    }
  }
}

/// Sends `requests` and closes `conn` on a thread of its own, so the
/// window does not wait for the process to stop.
fn close_later(mut conn: Connection, requests: Vec<chook_protocol::Request>) {
  for r in &requests {
    let _ = conn.send(r);
  }
  let _ = thread::Builder::new()
    .name("chook-close".into())
    .spawn(move || conn.close(GRACE));
}
