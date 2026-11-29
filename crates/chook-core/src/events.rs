//! How the engine reports what it does: every event goes to a [`Sink`],
//! which the client supplies (the terminal UI draws them, `chook serve`
//! sends them as JSON-RPC notifications).
//!
//! [`Task`] is the engine's side of one line of work (a tool call, a
//! step under it): it sends `tool_started` when created and
//! `tool_finished` or `tool_cleared` when it ends, like the animated lines
//! of the terminal UI it replaces.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use chook_protocol::{Event, NoticeKind, Outcome};
use tokio::sync::Notify;

/// Where events go. Called from the engine's task and from helper
/// threads, so it must be cheap and must not block for long.
pub type Sink = Arc<dyn Fn(Event) + Send + Sync>;

/// A sink that drops everything.
pub fn null_sink() -> Sink {
  Arc::new(|_| {})
}

/// A sink that can be set after the fact: the file tools and helpers are
/// set up before the engine (and its client) exists.
#[derive(Clone)]
pub struct SharedSink(Arc<Mutex<Sink>>);

impl Default for SharedSink {
  fn default() -> Self {
    SharedSink(Arc::new(Mutex::new(null_sink())))
  }
}

impl SharedSink {
  pub fn set(&self, sink: Sink) {
    *self.0.lock().expect("sink") = sink;
  }

  pub fn emit(&self, event: Event) {
    let sink = Arc::clone(&self.0.lock().expect("sink"));
    sink(event);
  }

  pub fn notice(&self, kind: NoticeKind, text: impl Into<String>) {
    self.emit(Event::Notice {
      kind,
      text: text.into(),
    });
  }
}

static NEXT_LINE: AtomicU64 = AtomicU64::new(1);

/// One line of work, reported as events.
pub struct Task {
  sink: SharedSink,
  id: String,
  tool: String,
  finished: bool,
}

impl Task {
  /// A new block, e.g. a tool call.
  pub fn start(sink: &SharedSink, tool: &str, label: &str) -> Task {
    Task::begin(sink, tool, label, false)
  }

  /// A step under the block before, e.g. writing an approved change. Its
  /// final form has no title, only the detail.
  pub fn step(sink: &SharedSink, tool: &str, label: &str) -> Task {
    Task::begin(sink, tool, label, true)
  }

  fn begin(sink: &SharedSink, tool: &str, label: &str, step: bool) -> Task {
    let id = format!("t{}", NEXT_LINE.fetch_add(1, Ordering::Relaxed));
    sink.emit(Event::ToolStarted {
      id: id.clone(),
      tool: tool.to_string(),
      label: label.to_string(),
      step,
    });
    Task {
      sink: sink.clone(),
      id,
      tool: tool.to_string(),
      finished: false,
    }
  }

  /// The line's id, which events about the call name.
  pub fn id(&self) -> &str {
    &self.id
  }

  /// The line's final form: `title` (the call), `detail` (its result).
  pub fn finish(
    mut self,
    outcome: Outcome,
    title: Option<&str>,
    detail: Option<&str>,
  ) {
    self.finished = true;
    self.sink.emit(Event::ToolFinished {
      id: self.id.clone(),
      outcome,
      title: title.map(str::to_string),
      detail: detail.map(str::to_string),
      tool: Some(self.tool.clone()),
    });
  }

  pub fn done(self, summary: &str) {
    self.finish(Outcome::Done, Some(summary), None);
  }

  pub fn fail(self, error: &str) {
    self.finish(Outcome::Failed, Some(error), None);
  }

  pub fn skip(self, why: &str) {
    self.finish(Outcome::Skipped, Some(why), None);
  }
}

impl Drop for Task {
  fn drop(&mut self) {
    if !self.finished {
      self.sink.emit(Event::ToolCleared {
        id: self.id.clone(),
      });
    }
  }
}

/// Stops what a turn waits for: the model's answer, `wait_agents`, an
/// approval. [`Interrupt::fire`] leaves one permit when nothing waits at
/// that moment, so a cancel that comes while a tool runs stops the next
/// wait of the same turn; [`Interrupt::reset`] at the start of a turn
/// drops a permit left from before.
#[derive(Default)]
pub struct Interrupt {
  current: Mutex<Arc<Notify>>,
}

impl Interrupt {
  pub fn reset(&self) {
    *self.current.lock().expect("interrupt") = Arc::new(Notify::new());
  }

  pub fn fire(&self) {
    self.current.lock().expect("interrupt").notify_one();
  }

  /// Completes when [`Interrupt::fire`] is called (or was, since the last
  /// reset, without anything waiting).
  pub async fn wait(&self) {
    let notify = Arc::clone(&self.current.lock().expect("interrupt"));
    notify.notified().await;
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn recorder() -> (SharedSink, Arc<Mutex<Vec<Event>>>) {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = Arc::clone(&seen);
    let sink = SharedSink::default();
    sink.set(Arc::new(move |e| log.lock().unwrap().push(e)));
    (sink, seen)
  }

  #[test]
  fn tasks_start_and_finish_or_clear() {
    let (sink, seen) = recorder();
    Task::start(&sink, "read_file", "reading a").done("read a");
    drop(Task::step(&sink, "edit_file", "preparing"));
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 4, "{seen:?}");
    let Event::ToolStarted { id, step, .. } = &seen[0] else {
      panic!("{seen:?}");
    };
    assert!(!step);
    assert!(matches!(
      &seen[1],
      Event::ToolFinished { id: i, outcome: Outcome::Done, .. } if i == id
    ));
    assert!(matches!(&seen[2], Event::ToolStarted { step: true, .. }));
    assert!(matches!(&seen[3], Event::ToolCleared { .. }));
  }

  #[tokio::test]
  async fn an_interrupt_waits_for_the_next_wait_until_reset() {
    let i = Interrupt::default();
    i.fire();
    // The permit is kept for the next wait.
    tokio::time::timeout(std::time::Duration::from_secs(1), i.wait())
      .await
      .expect("the stored permit");
    i.fire();
    i.reset();
    let waited =
      tokio::time::timeout(std::time::Duration::from_millis(50), i.wait())
        .await;
    assert!(waited.is_err(), "a reset drops the permit");
  }
}
