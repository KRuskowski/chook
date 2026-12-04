//! The engine: one chat session with its conversation, model, file tools
//! and helpers, driven by commands and reporting through events.
//!
//! [`Engine::start`] spawns a task that owns the session. Commands that
//! change the session (a message, a model switch, a resume) are queued
//! and run one after the other on that task, so a command sent while a
//! turn runs waits for the turn. A few things must work while a turn
//! runs, and do not queue: [`Engine::cancel`], [`Engine::answer_approval`],
//! [`Engine::status`] and the helper commands.
//!
//! Reads never wait for a turn either. While a turn (or another long job:
//! a compaction, a merge, a model switch) holds the session's task, they
//! answer from a snapshot the task publishes at every step (see
//! [`live`]): the saved conversations, the current conversation's
//! history, its context report and checkpoints. A project file the user
//! opens (`files/read`) is read past the task through a
//! [`crate::user_files::Viewer`]. Out of a turn they still
//! go through the task, so they see every command sent before them.
//! [`Engine::occupied`] tells a client that a command will wait.
//!
//! A message sent while a turn runs is the exception among the commands:
//! it *steers* that turn. It waits in the session's queue of messages
//! ([`Engine::send_with`]) until the turn reaches a safe point, after a
//! round of tool calls (between their results and the next request to the
//! model), and goes in there; when the turn ends first, it starts the
//! next turn. [`Engine::withdraw`] takes one back before that.
//!
//! Everything the session does is reported to the [`Sink`] given at the
//! start, as protocol [`Event`]s; the terminal UI renders them, `chook
//! serve` forwards them as JSON-RPC notifications.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use chook_protocol::{
  self as p, Accepted, ApprovalRequest, Changed, Decision, Event, HelperInfo,
  HelperList, NoticeKind, SessionInfo, SessionList, Status, TurnOutcome,
  TurnSummary,
};
use futures_util::FutureExt;
use futures_util::future::BoxFuture;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::agent::{self, Agent, ClassRow, Lock};
use crate::chat::{self, Session, Turn};
use crate::choice::Origin;
use crate::client::{Budget, Client, KeyInfo, Message};
use crate::config::{self, Provider};
use crate::context::archive::{self, Archive};
use crate::context::{self as ctx, compact};
use crate::effort::Effort;
use crate::events::{Interrupt, SharedSink, Sink};
use crate::helpers::{self, Helpers};
use crate::limits::{Limits, LoopGuard, Repeat};
use crate::memory::session::SessionMemory;
use crate::memory::{FactEdit, RegionKind, RegionSet, RememberInput};
use crate::permissions::{Class, Mode, Policy, Rule, Subject};
use crate::store::{CompactReason, Conversation, Entry, Store};

mod live;

use live::Live;
mod no_model;
mod provider;
mod remember;
mod sandbox;
pub use sandbox::{command_sandbox, sandbox_status};

/// How long `set_model` waits for the model list to check the name.
const CHECK_WAIT: Duration = Duration::from_secs(3);
/// Events kept per helper for [`Engine::helper_events`].
const HELPER_LOG: usize = 500;

/// Which conversation a session starts with.
#[derive(Debug, Clone, PartialEq)]
pub enum Start {
  /// A new one.
  New,
  /// The most recently saved one (`-c`).
  Last,
  /// One the client lets the user choose from a list (`--resume`); the
  /// engine starts with a new one until the client resumes another.
  Pick,
  /// The one saved under this ID (`--resume ID`).
  Id(String),
}

/// How the session starts.
#[derive(Debug, Clone)]
pub struct Opening {
  pub start: Start,
  /// One question, then the end: the notes at the start are kept short.
  pub one_shot: bool,
  /// No notes at all for a one-shot question (`-q`).
  pub quiet: bool,
  /// Most rounds of tool calls per question (`--max-turns`): the turn
  /// ends there, whatever else applies.
  pub max_rounds: Option<usize>,
  /// Stop once the session's answers cost this many dollars.
  pub max_cost: Option<f64>,
  /// A question that reaches a limit of `[agent]` (rounds, a loop, its
  /// cost) ends there at once (scripts), instead of asking the user or
  /// having the model sum up (see [`Engine::set_continue_prompts`]).
  pub hard_limits: bool,
}

/// What a client needs to start the editor (Ctrl+G).
#[derive(Debug, Clone)]
pub struct EditorAccess {
  /// `[sandbox] exec`: the programs chook may start for the user.
  pub exec: Vec<String>,
  /// What the permissions say about starting the editor; None without
  /// file tools.
  pub policy: Option<(Policy, String)>,
  /// The kernel lock is on: only the supervisor can start the editor.
  pub locked: bool,
}

/// A change of a session's folders (see [`Engine::change_folders`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FolderChange {
  /// Adds an absolute path, read-only or not, optionally named.
  Add {
    path: PathBuf,
    read_only: bool,
    name: Option<String>,
  },
  /// Leaves out the folder of this name.
  Remove(String),
}

/// The protocol's view of a session's folders.
pub fn folder_infos(folders: &crate::projects::Folders) -> Vec<p::FolderInfo> {
  folders
    .list
    .iter()
    .map(|f| p::FolderInfo {
      name: f.name.clone(),
      path: f.path.display().to_string(),
      writable: f.writable(),
    })
    .collect()
}

/// The `/permissions` dialog's content.
#[derive(Debug, Clone)]
pub struct PermissionsView {
  pub mode: Mode,
  pub classes: Vec<ClassRow>,
  pub rules: Vec<Rule>,
}

type Job = Box<dyn for<'a> FnOnce(&'a mut State) -> BoxFuture<'a, ()> + Send>;
type Answer = agent::Answer;

/// A message sent while a turn ran, waiting for the turn's next safe
/// point (see [`Engine::send_with`]).
struct Queued {
  id: u64,
  text: String,
  attachments: Vec<crate::attach::Attachment>,
}

/// The messages that wait for the running turn, oldest first.
#[derive(Default)]
struct Steering {
  items: VecDeque<Queued>,
  last_id: u64,
}

/// Joins queued messages, in the order they were sent, into one: their
/// ids, the text and the files.
fn join_queued(
  items: Vec<Queued>,
) -> (Vec<u64>, String, Vec<crate::attach::Attachment>) {
  let ids = items.iter().map(|q| q.id).collect();
  let text = items
    .iter()
    .map(|q| q.text.trim_end())
    .filter(|t| !t.is_empty())
    .collect::<Vec<_>>()
    .join("\n\n");
  let files = items.into_iter().flat_map(|q| q.attachments).collect();
  (ids, text, files)
}

/// Takes back every queued message, telling the client why.
fn withdraw_all(shared: &Shared, reason: &str) {
  let mut steering = shared.steering.lock().expect("steering");
  for q in steering.items.drain(..) {
    shared.sink.emit(Event::QueuedMessageWithdrawn {
      id: q.id,
      text: q.text,
      reason: Some(reason.to_string()),
    });
  }
}

struct Shared {
  sink: SharedSink,
  interrupt: Arc<Interrupt>,
  /// The approval requests waiting for an answer, and where it goes.
  approvals: Mutex<HashMap<u64, Waiting>>,
  next_approval: AtomicU64,
  status: Mutex<Status>,
  /// What the session and its helpers cost so far.
  costs: Mutex<Costs>,
  models: Arc<Models>,
  helpers: Option<Arc<Helpers>>,
  helpers_error: Option<String>,
  /// Recent events of each helper, by workspace name.
  helper_log: Mutex<HashMap<String, VecDeque<Event>>>,
  /// The client answers the helpers' approval requests.
  helper_approvals: AtomicBool,
  /// Helpers' approval requests waiting for the client, by workspace and
  /// id.
  helper_asks: Mutex<HashMap<(String, u64), ApprovalRequest>>,
  /// Helpers' approval requests the user's mode answered (see
  /// [`helper_approval`]): workspace, id.
  helper_auto: Mutex<std::collections::HashSet<(String, u64)>>,
  /// The client asks the user when a question reaches a limit.
  continue_prompts: AtomicBool,
  /// Questions at a limit waiting for the client's answer, by id.
  continues: Mutex<HashMap<u64, oneshot::Sender<bool>>>,
  /// The persistent memory and instruction files, with the file tools.
  memory: Option<Arc<SessionMemory>>,
  /// The instruction files' editor, with the file tools.
  instructions: Option<Arc<crate::instruction_files::Editor>>,
  /// Large files indexed for search, with the file tools.
  documents: Option<Arc<crate::documents::Documents>>,
  /// Earlier conversations, with the memory and `[context] history`.
  history: Option<Arc<ctx::history::History>>,
  /// The provider reads PDFs (the Claude API), so short ones go as they
  /// are.
  native_pdf: AtomicBool,
  /// Documents can be indexed now (file tools, not in chat mode).
  indexing: AtomicBool,
  /// A helper's way to its orchestrator.
  team: Option<Arc<crate::team::Link>>,
  /// The MCP servers, with the file tools.
  mcp: Option<Arc<crate::mcp::Mcp>>,
  /// The model's commands, with the file tools; else why there are none.
  commands: Result<Arc<crate::run::RunTools>, String>,
  /// The hooks, with the file tools (see [`crate::hooks`]).
  hooks: Option<Arc<crate::hooks::Hooks>>,
  /// Custom commands and skills.
  catalog: Option<Arc<crate::custom_commands::Catalog>>,
  /// Helpers whose `HelperStart` hooks ran.
  hooked_helpers: Mutex<std::collections::HashSet<String>>,
  busy: AtomicBool,
  /// Turns sent and not finished yet.
  turns: AtomicUsize,
  /// Messages sent while a turn ran, for its next safe point.
  steering: Mutex<Steering>,
  /// The running turn was cancelled: nothing more goes into it.
  stopping: AtomicBool,
  /// The agent's mode and the user's editor while a turn runs.
  outside: Option<agent::Outside>,
  sandbox: p::SandboxReport,
  /// [`SandboxReport::summary`](p::SandboxReport) as it is now (the mode
  /// and the helpers change), kept with the status.
  summary: Mutex<Vec<p::StatusRow>>,
  /// What reads answer from while a long job holds the session's task
  /// (see [`live`]); replaced whole, never changed.
  live: Mutex<Arc<Live>>,
  /// Long jobs besides turns (a compaction, a merge, a model switch)
  /// queued or running.
  long: AtomicUsize,
  /// The data folder with the saved conversations, if there is one.
  store_root: Option<PathBuf>,
  /// What waits to be written of the conversations.
  saves: Option<crate::store::Saves>,
  /// What the files were before each change, for `session/checkpoints`.
  checkpoints: Option<Arc<crate::checkpoints::Recorder>>,
  /// Reads the user's files while a turn runs, with the file tools (see
  /// [`crate::user_files::Viewer`]).
  viewer: Option<Arc<crate::user_files::Viewer>>,
  /// A name for the current conversation given while a long job ran; it
  /// goes into the conversation at the job's next step.
  rename: Mutex<Option<String>>,
  /// The session's queue of jobs, for work that comes back later (the
  /// check of a remembered model once the provider's list is in).
  jobs: mpsc::WeakUnboundedSender<Job>,
}

/// Counts a long job from when it is queued until it is done (or
/// dropped unrun).
struct LongJob(Arc<Shared>);

impl LongJob {
  fn new(shared: &Arc<Shared>) -> LongJob {
    shared.long.fetch_add(1, Ordering::SeqCst);
    LongJob(Arc::clone(shared))
  }
}

impl Drop for LongJob {
  fn drop(&mut self) {
    self.0.long.fetch_sub(1, Ordering::SeqCst);
  }
}

impl Shared {
  /// Whether the model's commands run without the sandbox (each one
  /// asks).
  fn unconfined_commands(&self) -> bool {
    self
      .commands
      .as_ref()
      .is_ok_and(|t| t.settings.enabled && !t.commands.report.confined)
  }

  /// What the session's helpers cost so far, when one reported a cost.
  fn helpers_cost(&self) -> Option<f64> {
    self.costs.lock().expect("costs").totals().1
  }

  /// The stored status with what changes without the session's task:
  /// whether a turn runs, the helpers at work and their cost.
  fn status_now(&self) -> Status {
    let mut status = self.status.lock().expect("status").clone();
    status.busy = self.busy.load(Ordering::SeqCst);
    if let Some(h) = &self.helpers {
      status.helpers = h.busy();
    }
    status.helpers_cost = self.helpers_cost();
    status
  }

  /// Puts the costs as they are now into the stored status and reports
  /// it when that changed it (a helper's request or a summary ended
  /// while the session's task is busy elsewhere).
  fn publish_costs(&self) {
    let changed = {
      let mut stored = self.status.lock().expect("status");
      let (own, helpers) = self.costs.lock().expect("costs").totals();
      let changed =
        stored.session_cost != own || stored.helpers_cost != helpers;
      stored.session_cost = own;
      stored.helpers_cost = helpers;
      changed
    };
    if changed {
      self
        .sink
        .emit(Event::StatusChanged(Box::new(self.status_now())));
    }
  }
}

/// What a session and its helpers cost, kept where both the session's
/// task and the helpers' relay (another thread) reach it.
#[derive(Debug, Default)]
struct Costs {
  /// The session's own requests: answers, summaries, embeddings.
  own: Option<f64>,
  /// Each helper's, by workspace.
  helpers: HashMap<String, HelperCost>,
}

/// What one helper cost: its engines that ended (a resumed helper runs
/// a new one), and the one that runs now.
#[derive(Debug, Default, Clone, Copy)]
struct HelperCost {
  ended: f64,
  running: f64,
}

impl Costs {
  fn add(&mut self, dollars: f64) {
    *self.own.get_or_insert(0.0) += dollars;
  }

  /// The session's own cost and its helpers' (none until a helper
  /// reported one).
  fn totals(&self) -> (Option<f64>, Option<f64>) {
    let helpers = (!self.helpers.is_empty())
      .then(|| self.helpers.values().map(|h| h.ended + h.running).sum());
    (self.own, helpers)
  }

  /// Takes one of a helper's own events; true when its cost changed.
  /// Its engine reports what it cost so far with each request; a new
  /// engine (`session_started`) starts from nothing again.
  fn helper_event(&mut self, workspace: &str, event: &Event) -> bool {
    match event {
      Event::SessionStarted { .. } => {
        if let Some(h) = self.helpers.get_mut(workspace) {
          h.ended += h.running;
          h.running = 0.0;
        }
        false
      }
      Event::UsageUpdated(u) => {
        let Some(own) = u.session_cost else {
          return false;
        };
        let now = own + u.helpers_cost.unwrap_or(0.0);
        let h = self.helpers.entry(workspace.to_string()).or_default();
        let changed = h.running != now;
        h.running = now;
        changed
      }
      _ => false,
    }
  }
}

/// A handle to a running session. Cheap to clone; all clones talk to the
/// same session.
#[derive(Clone)]
pub struct Engine {
  tx: mpsc::UnboundedSender<Job>,
  shared: Arc<Shared>,
}

impl Engine {
  /// Starts the session's task and reports `session_started` to `sink`.
  /// Must be called inside the tokio runtime. Fails when the conversation
  /// to start with cannot be loaded.
  pub fn start(
    mut session: Session,
    opening: Opening,
    sink: Sink,
  ) -> Result<(Engine, JoinHandle<()>)> {
    let shared_sink = SharedSink::default();
    let interrupt = Arc::new(Interrupt::default());
    let (helpers, helpers_error) = match &session.agent {
      Some(a) => match &a.helpers {
        Ok(h) => (Some(Arc::clone(h)), None),
        Err(helpers::Unavailable(why)) => (None, Some(why.clone())),
      },
      None => (None, Some("this chat has no file tools".to_string())),
    };
    let sandbox = sandbox_report(&session, helpers_error.as_deref());
    let models = Arc::new(Models::new(session.client.clone()));
    let (conv, store, intro) = State::load(&mut session, &opening)?;
    session.fit_effort();
    // What the files were before each change, next to the conversations.
    let checkpoints = match (&store, &session.agent) {
      (Some(store), Some(agent)) => {
        let settings = crate::checkpoints::settings();
        let rec = Arc::new(crate::checkpoints::Recorder::new(
          store.root().join("conversations"),
          settings,
        ));
        rec.set_conversation(conv.id.as_deref());
        agent.sandbox.set_recorder(Some(Arc::clone(&rec)));
        Some(rec)
      }
      _ => None,
    };
    let history = open_history(&session, store.as_ref());
    let saver = store.as_ref().map(crate::store::Saver::new);
    let (tx, mut rx) = mpsc::unbounded_channel::<Job>();
    let live = Live {
      conv: conv.clone(),
      context: live::ContextInputs {
        model: session.model.clone(),
        ..live::ContextInputs::default()
      },
      archive: None,
      checkpoints_unavailable: None,
    };
    let shared = Arc::new(Shared {
      sink: shared_sink.clone(),
      interrupt: Arc::clone(&interrupt),
      approvals: Mutex::new(HashMap::new()),
      next_approval: AtomicU64::new(1),
      status: Mutex::new(placeholder_status(&session)),
      costs: Mutex::new(Costs::default()),
      models,
      helpers,
      helpers_error,
      helper_log: Mutex::new(HashMap::new()),
      helper_approvals: AtomicBool::new(false),
      helper_asks: Mutex::new(HashMap::new()),
      helper_auto: Mutex::new(std::collections::HashSet::new()),
      continue_prompts: AtomicBool::new(false),
      continues: Mutex::new(HashMap::new()),
      memory: session.agent.as_ref().and_then(|a| a.memory.clone()),
      instructions: session.agent.as_ref().and_then(|a| a.instructions.clone()),
      documents: session.agent.as_ref().and_then(|a| a.documents.clone()),
      history,
      native_pdf: AtomicBool::new(false),
      indexing: AtomicBool::new(false),
      team: session.agent.as_ref().and_then(|a| a.team.clone()),
      mcp: session.agent.as_ref().and_then(|a| a.mcp.clone()),
      commands: match &session.agent {
        Some(a) => a.run.clone(),
        None => Err("this chat has no file tools".to_string()),
      },
      hooks: session.agent.as_ref().and_then(|a| a.hooks.clone()),
      catalog: session.custom.clone(),
      hooked_helpers: Mutex::new(std::collections::HashSet::new()),
      busy: AtomicBool::new(false),
      turns: AtomicUsize::new(0),
      steering: Mutex::new(Steering::default()),
      stopping: AtomicBool::new(false),
      outside: session.agent.as_ref().map(|a| a.outside()),
      summary: Mutex::new(sandbox.summary.clone()),
      sandbox,
      live: Mutex::new(Arc::new(live)),
      long: AtomicUsize::new(0),
      store_root: store.as_ref().map(|s| s.root().to_path_buf()),
      saves: saver.as_ref().map(crate::store::Saver::view),
      checkpoints: checkpoints.clone(),
      viewer: session
        .agent
        .as_ref()
        .map(|a| Arc::new(crate::user_files::Viewer::of(a))),
      rename: Mutex::new(None),
      jobs: tx.downgrade(),
    });
    shared_sink.set(logging_sink(Arc::downgrade(&shared), sink));
    if let Some(agent) = &mut session.agent {
      agent.connect(
        shared_sink.clone(),
        approver(Arc::downgrade(&shared)),
        Arc::clone(&interrupt),
      );
    }
    let mut st = State {
      session,
      conv,
      store,
      saver,
      save_warned: false,
      budget: Budget::default(),
      last: None,
      turn: None,
      reported: None,
      archive: None,
      archive_warned: false,
      history_warned: false,
      compacted_at: None,
      checkpoints,
      pending_context: None,
      max_rounds: opening.max_rounds,
      max_cost: opening.max_cost,
      hard_limits: opening.hard_limits,
      spent: 0.0,
      help_refused: false,
      argument_repairs: 0,
      provider_switched: false,
      effort_chosen: false,
      shared: Arc::clone(&shared),
    };
    shared.sink.emit(Event::SessionStarted {
      id: st.conv.id.clone(),
      title: st.conv.title.clone(),
      resumed: !st.conv.messages.is_empty(),
      messages: st.conv.messages.len() as u64,
      notes: intro,
    });
    if !st.conv.tasks.is_empty() {
      shared.sink.emit(Event::TasksUpdated {
        tasks: st.conv.tasks.clone(),
      });
    }
    st.publish_status();
    st.publish_live();
    st.note_session();
    st.start_history();
    st.effort_chosen = st.session.chosen.effort_remembered;
    // A remembered model, or a continued conversation's: checked against
    // the provider's list once it is in.
    let origin = match st.session.chosen.origin {
      Origin::Conversation if !st.conv.messages.is_empty() => {
        Some(Origin::Conversation)
      }
      Origin::Remembered => Some(Origin::Remembered),
      _ => None,
    };
    if let Some(origin) = origin {
      st.watch_model(origin);
    }
    // A provider without a default model: one from its list, before
    // anything else (commands sent meanwhile wait for it).
    let choose = st.session.model.is_empty().then(|| LongJob::new(&shared));
    let task = tokio::spawn(async move {
      if let Some(_long) = choose {
        st.choose_start_model().await;
      }
      st.session_start_hooks("start");
      st.sweep_helpers(crate::hygiene::Scope::Earlier);
      st.publish_live();
      while let Some(job) = rx.recv().await {
        job(&mut st).await;
        st.publish_live();
      }
      st.stop();
    });
    Ok((Engine { tx, shared }, task))
  }

  /// Queues `f` to run on the session's task; the result comes back
  /// through the returned future. Queued at once, before the future is
  /// polled, so commands run in the order they were called.
  fn call<R: Send + 'static>(
    &self,
    f: impl for<'a> FnOnce(&'a mut State) -> BoxFuture<'a, R> + Send + 'static,
  ) -> impl Future<Output = Result<R>> + Send + 'static {
    let (tx, rx) = oneshot::channel();
    let job: Job = Box::new(move |st| {
      Box::pin(async move {
        let r = f(st).await;
        let _ = tx.send(r);
      })
    });
    let sent = self.tx.send(job).is_ok();
    async move {
      if !sent {
        bail!("the session has ended");
      }
      rx.await.map_err(|_| anyhow!("the session has ended"))
    }
  }

  /// [`Engine::call`] for a function that does not wait for anything.
  fn call_sync<R: Send + 'static>(
    &self,
    f: impl FnOnce(&mut State) -> R + Send + 'static,
  ) -> impl Future<Output = Result<R>> + Send + 'static {
    self.call(move |st| Box::pin(async move { f(st) }))
  }

  /// [`Engine::call`] for a job that may take long (a compaction, a
  /// merge waiting for the user, a model switch): reads answer from the
  /// snapshot while it is queued or runs (see [`Engine::occupied`]).
  fn call_long<R: Send + 'static>(
    &self,
    f: impl for<'a> FnOnce(&'a mut State) -> BoxFuture<'a, R> + Send + 'static,
  ) -> impl Future<Output = Result<R>> + Send + 'static {
    let long = LongJob::new(&self.shared);
    self.call(move |st| {
      Box::pin(async move {
        let _long = long;
        f(st).await
      })
    })
  }

  /// Whether a turn or another long job (a compaction, a merge, a model
  /// switch) runs or waits on the session's task. Commands sent now wait
  /// for it (a client can say so); reads answer at once, from the state
  /// as of its last step.
  pub fn occupied(&self) -> bool {
    self.shared.turns.load(Ordering::SeqCst) > 0
      || self.shared.busy.load(Ordering::SeqCst)
      || self.shared.long.load(Ordering::SeqCst) > 0
  }

  /// The snapshot reads answer from during a long job.
  fn live(&self) -> Arc<Live> {
    Arc::clone(&self.shared.live.lock().expect("live"))
  }

  /// The name given to the current conversation during a long job, not
  /// in it yet.
  fn pending_rename(&self) -> Option<String> {
    self.shared.rename.lock().expect("rename").clone()
  }

  /// Waits until what the session does at its start (the `SessionStart`
  /// hooks) and every command queued before is done.
  pub fn settled(&self) -> impl Future<Output = Result<()>> + Send + 'static {
    self.call_sync(|_| ())
  }

  /// Where the session's events go (also for clients that want to report
  /// something in the same stream).
  pub fn sink(&self) -> SharedSink {
    self.shared.sink.clone()
  }

  /// The session as it is now; never waits for a turn.
  pub fn status(&self) -> Status {
    self.shared.status_now()
  }

  /// How the engine is confined, for `initialize`.
  pub fn sandbox(&self) -> p::SandboxReport {
    self.shared.sandbox.clone()
  }

  /// The session's setup in short rows (see
  /// [`SandboxReport::summary`](p::SandboxReport)), as it is now; never
  /// waits for a turn.
  pub fn summary(&self) -> Vec<p::StatusRow> {
    self.shared.summary.lock().expect("summary").clone()
  }

  /// The provider's model list, fetched once in the background.
  pub fn models(&self) -> Arc<Models> {
    Arc::clone(&self.shared.models)
  }

  /// Sends a message; the turn runs on the session's task and reports
  /// through events, ending with `turn_finished`.
  pub fn send_message(&self, text: String) -> Accepted {
    self.send_with(text, Vec::new())
  }

  /// Sends a message with files (see [`crate::attach`]). While a turn
  /// runs (or is about to), the message waits in the session's queue
  /// (`message_queued`, the result has its id) and goes into that turn
  /// at its next safe point, after a round of tool calls; when the turn
  /// ends first, the waiting messages start the next turn together.
  pub fn send_with(
    &self,
    text: String,
    attachments: Vec<crate::attach::Attachment>,
  ) -> Accepted {
    let mut steering = self.shared.steering.lock().expect("steering");
    if self.shared.turns.load(Ordering::SeqCst) == 0
      && steering.items.is_empty()
    {
      self.shared.turns.fetch_add(1, Ordering::SeqCst);
      drop(steering);
      let job: Job =
        Box::new(move |st| Box::pin(st.turn(Some((text, attachments)), None)));
      let _ = self.tx.send(job);
      return Accepted::now(false);
    }
    steering.last_id += 1;
    let id = steering.last_id;
    let position = steering.items.len() as u32;
    let model = self.shared.status.lock().expect("status").model.clone();
    let vision = crate::models::info(&model).vision != Some(false);
    let infos = attachments
      .iter()
      .map(|f| f.info(&model, vision, true))
      .collect();
    // Said before the turn can take it, so `message_queued` always comes
    // before `message_injected`.
    self.shared.sink.emit(Event::MessageQueued {
      id,
      position,
      text: text.clone(),
      attachments: infos,
    });
    steering.items.push_back(Queued {
      id,
      text,
      attachments,
    });
    drop(steering);
    // Starts the next turn with what is still queued once the running one
    // is over; finds nothing when it all went into that turn.
    let job: Job = Box::new(|st| Box::pin(st.run_queued()));
    let _ = self.tx.send(job);
    Accepted {
      queued: true,
      id: Some(id),
      position: Some(position),
    }
  }

  /// Takes back the queued message `id` (the one sent last without an
  /// id) before the model saw it: its id, text and files. None when no
  /// such message waits any more.
  pub fn withdraw(
    &self,
    id: Option<u64>,
  ) -> Option<(u64, String, Vec<crate::attach::Attachment>)> {
    let mut steering = self.shared.steering.lock().expect("steering");
    let at = match id {
      Some(id) => steering.items.iter().position(|q| q.id == id)?,
      None => steering.items.len().checked_sub(1)?,
    };
    let q = steering.items.remove(at)?;
    self.shared.sink.emit(Event::QueuedMessageWithdrawn {
      id: q.id,
      text: q.text.clone(),
      reason: None,
    });
    Some((q.id, q.text, q.attachments))
  }

  /// The messages that wait for the running turn: id and text, oldest
  /// first.
  pub fn queued(&self) -> Vec<(u64, String)> {
    let steering = self.shared.steering.lock().expect("steering");
    steering
      .items
      .iter()
      .map(|q| (q.id, q.text.clone()))
      .collect()
  }

  /// Sends a custom command (`/name arguments`): its text as the message,
  /// its tools, model and effort for this turn. Fails at once when there
  /// is no such command.
  pub fn send_command(
    &self,
    call: p::CustomCommandCall,
    attachments: Vec<crate::attach::Attachment>,
  ) -> Result<Accepted> {
    let expanded = self.catalog()?.expand(&call.name, &call.arguments)?;
    if expanded.text.trim().is_empty() && attachments.is_empty() {
      bail!("the custom command /{} has no text", expanded.name);
    }
    let queued = self.shared.turns.fetch_add(1, Ordering::SeqCst) > 0;
    let text = expanded.text.clone();
    let job: Job = Box::new(move |st| {
      Box::pin(st.turn(Some((text, attachments)), Some(expanded)))
    });
    let _ = self.tx.send(job);
    Ok(Accepted::now(queued))
  }

  fn catalog(&self) -> Result<&Arc<crate::custom_commands::Catalog>> {
    self
      .shared
      .catalog
      .as_ref()
      .ok_or_else(|| anyhow!("this session has no custom commands"))
  }

  /// The custom commands and skills; never waits for a turn.
  pub fn custom_commands(&self) -> p::CustomCommandList {
    match &self.shared.catalog {
      Some(c) => c.list(),
      None => p::CustomCommandList::default(),
    }
  }

  /// A custom command with its arguments filled in.
  pub fn expand_command(
    &self,
    call: &p::CustomCommandCall,
  ) -> Result<p::CustomCommandText> {
    let e = self.catalog()?.expand(&call.name, &call.arguments)?;
    Ok(p::CustomCommandText {
      text: e.text,
      allowed_tools: e.limit.map(|l| l.shown).unwrap_or_default(),
      model: e.model,
      effort: e.effort.map(Into::into),
    })
  }

  /// What sending `a` now would do: index it as a document, or send it
  /// as it is (for the chips of files waiting for the next message).
  pub fn document_plan(
    &self,
    a: &crate::attach::Attachment,
  ) -> crate::documents::Plan {
    let native = self.shared.native_pdf.load(Ordering::SeqCst);
    match crate::documents::plan(a, native) {
      crate::documents::Plan::Index
        if self.shared.indexing.load(Ordering::SeqCst) =>
      {
        crate::documents::Plan::Index
      }
      _ => crate::documents::Plan::Send,
    }
  }

  /// Whether the model in use sees images: true, false, or None when
  /// chook does not know.
  pub fn vision(&self) -> Option<bool> {
    crate::models::info(&self.status().model).vision
  }

  /// The files of the protocol's `turn/send`: bytes are taken as they
  /// are; a path is read by the engine itself, so it has to be inside
  /// what the file tools may read.
  pub fn attachments_of(
    &self,
    inputs: &[p::AttachmentInput],
  ) -> Result<Vec<crate::attach::Attachment>> {
    if inputs.len() > crate::attach::MAX_FILES {
      bail!(
        "at most {} files can be attached to one message",
        crate::attach::MAX_FILES
      );
    }
    let mut out = Vec::new();
    for input in inputs {
      let (name, bytes) = match (&input.data, &input.path) {
        (Some(data), None) => {
          // Base64 is a third longer than the bytes.
          if data.len() > crate::attach::MAX_FILE_BYTES / 3 * 4 + 8 {
            bail!(
              "an attachment is larger than {}",
              crate::attach::size_label(crate::attach::MAX_FILE_BYTES as u64)
            );
          }
          let name = input.name.clone().unwrap_or_else(|| "file".into());
          (name, crate::attach::decode_base64(data)?)
        }
        (None, Some(path)) => {
          let abs = self.readable_path(path)?;
          let name = input.name.clone().unwrap_or_else(|| path.clone());
          let bytes = read_limited(&abs)
            .with_context(|| format!("cannot read `{path}`"))?;
          (name, bytes)
        }
        _ => bail!("an attachment needs either `data` or `path`"),
      };
      out.push(crate::attach::from_bytes(&name, &bytes)?);
    }
    Ok(out)
  }

  /// Where `path` (relative to the project, or absolute) leads, if the
  /// file tools may read it there.
  fn readable_path(&self, path: &str) -> Result<PathBuf> {
    let Some(root) = self.root() else {
      bail!(
        "this session has no project folder to read `{path}` from; send \
         the file's bytes instead"
      );
    };
    let p = std::path::Path::new(path);
    let folders = self.project_folders();
    // With several folders a relative path starts with a folder's name.
    let named = (folders.len() > 1)
      .then(|| {
        let (first, rest) = path.split_once('/').unwrap_or((path, ""));
        let (_, base) = folders.iter().find(|(n, _)| n == first)?;
        Some(if rest.is_empty() {
          base.clone()
        } else {
          base.join(rest)
        })
      })
      .flatten();
    let abs = if p.is_absolute() {
      p.to_path_buf()
    } else {
      named.unwrap_or_else(|| root.join(p))
    };
    let abs = crate::paths::canonical(&abs)
      .with_context(|| format!("cannot find `{path}`"))?;
    if !self.readable_inside(&abs) {
      bail!(
        "`{path}` is outside the project, which the engine cannot read; \
         send the file's bytes instead"
      );
    }
    Ok(abs)
  }

  /// Drops the last answer and asks the last question again.
  pub fn retry(&self) -> Accepted {
    let queued = self.shared.turns.fetch_add(1, Ordering::SeqCst) > 0;
    let job: Job = Box::new(move |st| Box::pin(st.turn(None, None)));
    let _ = self.tx.send(job);
    Accepted::now(queued)
  }

  /// Stops what the running turn waits for: the model's answer (the turn
  /// ends, keeping what arrived), an approval (answered `quit`), or
  /// `wait_agents` (the wait ends, the model goes on). Messages queued
  /// for the turn are taken back (`queued_message_withdrawn`), for the
  /// client to put back into its input.
  pub fn cancel(&self) {
    self.shared.stopping.store(true, Ordering::SeqCst);
    withdraw_all(&self.shared, "the turn was stopped");
    self.shared.interrupt.fire();
    if let Some(link) = &self.shared.team {
      link.cancel();
    }
    let pending: Vec<_> = self
      .shared
      .approvals
      .lock()
      .expect("approvals")
      .drain()
      .collect();
    for (_, (tx, _)) in pending {
      let _ = tx.send(Answer::new(Decision::Quit));
    }
    // A question waiting at a limit ends (the senders are dropped).
    self.shared.continues.lock().expect("continues").clear();
  }

  /// Stop as the user means it (`turn/cancel`, Esc and Ctrl+C in the
  /// terminal): the running turn ([`Engine::cancel`]) and, unless
  /// `helpers` is false (default: `[helpers] stop_with_main`), every
  /// queued or running helper of the session ([`Helpers::stop_all`]).
  /// Says what it stopped.
  pub fn stop(&self, helpers: Option<bool>) -> p::Stopped {
    let (turn, with_helpers) = self.stop_turn(helpers);
    p::Stopped {
      turn,
      helpers: if with_helpers {
        self.stop_helpers()
      } else {
        Vec::new()
      },
    }
  }

  /// The instant part of [`Engine::stop`]: cancels the turn, and with
  /// the helpers keeps the model from starting or continuing any until
  /// the next turn. Whether a turn ran, and whether the helpers are to
  /// be stopped ([`Engine::stop_helpers`], which may wait for the
  /// supervisor).
  pub fn stop_turn(&self, helpers: Option<bool>) -> (bool, bool) {
    let turn = self.shared.busy.load(Ordering::SeqCst)
      || self.shared.turns.load(Ordering::SeqCst) > 0;
    let with_helpers = match &self.shared.helpers {
      Some(h) if helpers.unwrap_or(h.stop_with_main) => {
        // Before the cancel: the wait it ends tells the model so.
        h.halt();
        true
      }
      _ => false,
    };
    self.cancel();
    (turn, with_helpers)
  }

  /// Stops every queued or running helper of the session (see
  /// [`Helpers::stop_all`]); the names of those stopped. A failure is a
  /// warning.
  pub fn stop_helpers(&self) -> Vec<String> {
    let Some(h) = &self.shared.helpers else {
      return Vec::new();
    };
    match h.stop_all() {
      Ok(names) => {
        // Once they have ended, those that changed nothing go (queued
        // now; it runs after a turn that is still ending).
        if !names.is_empty() {
          drop(
            self
              .call_sync(|st| st.sweep_helpers(crate::hygiene::Scope::Session)),
          );
        }
        names
      }
      Err(e) => {
        self.shared.sink.notice(
          NoticeKind::Warning,
          format!("could not stop the helpers: {e:#}"),
        );
        Vec::new()
      }
    }
  }

  /// Whether the client asks the user when a question reaches a limit
  /// (`continue_requested`, answered with [`Engine::answer_continue`]).
  /// Off (the default), and always for a helper, the question stops
  /// there and the model sums up what it found. Returns what applies.
  pub fn set_continue_prompts(&self, on: bool) -> bool {
    let on = on && !helpers::is_helper();
    self.shared.continue_prompts.store(on, Ordering::SeqCst);
    on
  }

  /// Answers the `continue_requested` `id`: go on, or stop the question
  /// with a summary.
  pub fn answer_continue(&self, id: u64, keep_going: bool) -> Result<()> {
    let tx = self
      .shared
      .continues
      .lock()
      .expect("continues")
      .remove(&id)
      .ok_or_else(|| anyhow!("no question {id} waits to go on"))?;
    tx.send(keep_going)
      .map_err(|_| anyhow!("the question {id} is not waiting any more"))
  }

  /// Answers the approval request `id`; `choice` picks one of its
  /// `choices`, if it has any. A `session` or `permanent` the request
  /// does not offer is refused, and the request keeps waiting.
  pub fn answer_approval(
    &self,
    id: u64,
    decision: Decision,
    reason: Option<String>,
    choice: Option<String>,
  ) -> Result<()> {
    let tx = {
      let mut waiting = self.shared.approvals.lock().expect("approvals");
      let (_, request) = waiting
        .get(&id)
        .ok_or_else(|| anyhow!("no approval request {id} is waiting"))?;
      if let Some(why) = request.refusal(decision) {
        bail!("not taken: {why}");
      }
      waiting.remove(&id).expect("looked up above").0
    };
    tx.send(Answer {
      decision,
      reason,
      choice,
    })
    .map_err(|_| anyhow!("approval request {id} is gone"))
  }

  /// Starts a new conversation; the current one stays saved.
  pub fn new_session(
    &self,
  ) -> impl Future<Output = Result<SessionInfo>> + Send + 'static {
    self.call_sync(|st| st.new_conversation())
  }

  /// Switches to the saved conversation `id` (the most recent one without
  /// an id).
  pub fn resume(
    &self,
    id: Option<String>,
  ) -> impl Future<Output = Result<SessionInfo>> + Send + 'static {
    let f = self.call_long(move |st| Box::pin(st.resume(id)));
    async move { f.await? }
  }

  /// The saved conversations, newest first. Never waits for a turn or
  /// for the disk; out of a turn, after the commands sent before it.
  pub fn list_sessions(
    &self,
  ) -> impl Future<Output = Result<SessionList>> + Send + 'static {
    let before = (!self.occupied()).then(|| self.settled());
    let shared = Arc::clone(&self.shared);
    async move {
      if let Some(before) = before {
        before.await?;
      }
      let renamed = shared.rename.lock().expect("rename").clone();
      let current = shared.live.lock().expect("live").conv.id.clone();
      let renamed = current.zip(renamed);
      tokio::task::spawn_blocking(move || {
        live::list_saved(
          shared.store_root.as_deref(),
          shared.saves.as_ref(),
          renamed,
        )
      })
      .await?
    }
  }

  /// Deletes the saved conversation `id` (not the current one) with its
  /// archive, documents and history passages (`session/delete`).
  pub fn delete_session(
    &self,
    id: String,
  ) -> impl Future<Output = Result<p::SessionDeleted>> + Send + 'static {
    use futures_util::future::Either;
    if !self.occupied() {
      let f = self.call_sync(move |st| st.delete_session(&id));
      return Either::Left(async move { f.await? });
    }
    // During a turn: another conversation's files, at once.
    let shared = Arc::clone(&self.shared);
    Either::Right(async move {
      let current = shared.live.lock().expect("live").conv.id.clone();
      tokio::task::spawn_blocking(move || {
        live::delete_saved(
          shared.store_root.as_deref(),
          shared.saves.as_ref(),
          current.as_deref(),
          &id,
        )
      })
      .await?
    })
  }

  /// Searches the text of earlier conversations (`history/search`,
  /// `/history search`). Never waits for a turn.
  pub fn history_search(
    &self,
    params: p::HistorySearchParams,
  ) -> Result<p::HistorySearchResult> {
    let Some(h) = &self.shared.history else {
      return Ok(p::HistorySearchResult {
        enabled: false,
        mode: "off".into(),
        ..p::HistorySearchResult::default()
      });
    };
    let limit = params.limit.unwrap_or(10).clamp(1, 50) as usize;
    let hits = if params.query.trim().is_empty() {
      Vec::new()
    } else {
      h.search(&params.query, limit, None)?
    };
    let words = crate::retrieval::words::stemmed::words(&params.query);
    Ok(p::HistorySearchResult {
      enabled: true,
      mode: h.mode().name().to_string(),
      meaning: h.meaning(),
      hits: hits
        .into_iter()
        .map(|x| {
          let searchable = format!(
            "{}\n{}",
            x.passage.call.as_deref().unwrap_or(""),
            x.passage.text
          );
          p::HistoryHit {
            words: crate::retrieval::words::stemmed::matched(
              &words,
              &searchable,
            ),
            meaning: x
              .passage
              .similarity
              .is_some_and(|s| s >= ctx::tools::MIN_SIMILARITY),
            conversation: x.conversation,
            title: x.title,
            created: x.created.to_rfc3339(),
            project: x.project,
            message: x.passage.message as u64,
            role: x.passage.role,
            call: x.passage.call,
            first_line: x.passage.lines.0 as u64,
            last_line: x.passage.lines.1 as u64,
            text: x.passage.text,
            score: x.passage.score,
          }
        })
        .collect(),
    })
  }

  /// The messages of the current conversation; during a turn, as of
  /// its last step.
  pub fn history(
    &self,
  ) -> impl Future<Output = Result<chook_protocol::History>> + Send + 'static
  {
    use futures_util::future::Either;
    if !self.occupied() {
      return Either::Left(
        self.call_sync(|st| crate::proto::history(&st.conv)),
      );
    }
    let live = self.live();
    let renamed = self.pending_rename();
    Either::Right(async move {
      let mut h = crate::proto::history(&live.conv);
      if renamed.is_some() {
        h.title = renamed;
      }
      Ok(h)
    })
  }

  /// Reads the current conversation with `f`, without copying it; during
  /// a turn, as of its last step. A client that draws a continued
  /// conversation takes what it needs from it this way.
  pub fn read_conversation<R: Send + 'static>(
    &self,
    f: impl FnOnce(&Conversation) -> R + Send + 'static,
  ) -> impl Future<Output = Result<R>> + Send + 'static {
    use futures_util::future::Either;
    if !self.occupied() {
      return Either::Left(self.call_sync(move |st| f(&st.conv)));
    }
    let live = self.live();
    Either::Right(async move { Ok(f(&live.conv)) })
  }

  /// Compacts the conversation now (`/compact`): old outputs become
  /// stubs and the model summarizes all but the last questions, with
  /// `focus` in mind. Waits for a running turn.
  pub fn compact(
    &self,
    focus: Option<String>,
  ) -> impl Future<Output = Result<p::Compacted>> + Send + 'static {
    let f = self.call_long(move |st| Box::pin(st.compact_now(focus)));
    async move { f.await? }
  }

  /// What fills the model's context window (`/context`). During a turn
  /// the numbers are those of its last request (`during_turn`).
  pub fn context(
    &self,
  ) -> impl Future<Output = Result<p::ContextReport>> + Send + 'static {
    use futures_util::future::Either;
    if !self.occupied() {
      return Either::Left(self.call_sync(|st| st.context_report()));
    }
    let live = self.live();
    let history = self.shared.history.clone();
    Either::Right(async move {
      let mut r = live::report_of(
        &live.context,
        &live.conv,
        live.archive.as_ref(),
        history.as_deref(),
      );
      r.during_turn = true;
      Ok(r)
    })
  }

  /// The conversation's questions with what each turn changed
  /// (`/rewind`).
  pub fn checkpoints(
    &self,
  ) -> impl Future<Output = Result<p::CheckpointList>> + Send + 'static {
    use futures_util::future::Either;
    if !self.occupied() {
      return Either::Left(self.call_sync(|st| st.checkpoint_list()));
    }
    let live = self.live();
    let rec = self.shared.checkpoints.clone();
    Either::Right(async move {
      let unavailable = live.checkpoints_unavailable.clone();
      Ok(live::checkpoints_of(&live.conv, rec.as_ref(), unavailable))
    })
  }

  /// Puts the files back as they were before a turn and/or takes the
  /// conversation back to before it (`/rewind`, `/undo`). Waits for a
  /// running turn; a dry run does not.
  pub fn rewind(
    &self,
    params: p::RewindParams,
  ) -> impl Future<Output = Result<p::Rewound>> + Send + 'static {
    use futures_util::future::Either;
    if !(params.dry_run && self.occupied()) {
      return Either::Left(
        self
          .call_sync(move |st| st.rewind(params))
          .map(|r| r.and_then(|x| x)),
      );
    }
    let live = self.live();
    let rec = self.shared.checkpoints.clone();
    Either::Right(async move {
      tokio::task::spawn_blocking(move || {
        live::rewind_preview(&live, rec.as_ref(), &params)
      })
      .await?
    })
  }

  /// A project file's text for the user's editor (`files/read`). Never
  /// waits for a turn: during one it reads the file as the turn left it
  /// so far (chook replaces a file whole, so never half a change), with
  /// the same checks (see [`crate::user_files::Viewer`]). Out of a turn
  /// it goes through the session's task, so it sees a save sent before.
  pub fn files_read(
    &self,
    path: String,
  ) -> impl Future<Output = Result<p::FileText>> + Send + 'static {
    use futures_util::future::Either;
    if !self.occupied() {
      return Either::Left(
        self
          .call_sync(move |st| st.files_read(&path))
          .map(|r| r.and_then(|x| x)),
      );
    }
    let viewer = self.shared.viewer.clone();
    Either::Right(async move {
      let Some(viewer) = viewer else {
        bail!("this chat has no file tools, so it cannot open files");
      };
      tokio::task::spawn_blocking(move || viewer.read(&path)).await?
    })
  }

  /// Saves a project file as the user (`files/write`): see
  /// [`crate::user_files`]. Waits for a running turn.
  pub fn files_write(
    &self,
    params: p::FileWriteParams,
  ) -> impl Future<Output = Result<p::FileWritten>> + Send + 'static {
    self
      .call_sync(move |st| st.files_write(&params))
      .map(|r| r.and_then(|x| x))
  }

  /// `/init`: a turn in which the model looks through the project and
  /// proposes a `CHOOK.md`, or improvements to the instruction file
  /// there; the file is always shown for approval.
  pub fn init_instructions(&self) -> Accepted {
    let queued = self.shared.turns.fetch_add(1, Ordering::SeqCst) > 0;
    let job: Job = Box::new(move |st| Box::pin(st.init_turn()));
    let _ = self.tx.send(job);
    Accepted::now(queued)
  }

  /// Names the current conversation. During a turn at once: the name
  /// goes into the conversation (and its file) at the turn's next step.
  pub fn rename(
    &self,
    name: String,
  ) -> impl Future<Output = Result<SessionInfo>> + Send + 'static {
    use futures_util::future::{Either, ready};
    if !self.occupied() {
      return Either::Left(self.call_sync(move |st| st.rename(&name)));
    }
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    *self.shared.rename.lock().expect("rename") = Some(name.clone());
    let status = {
      let mut stored = self.shared.status.lock().expect("status");
      stored.title = Some(name.clone());
      stored.clone()
    };
    self
      .shared
      .sink
      .emit(Event::StatusChanged(Box::new(status)));
    let live = self.live();
    Either::Right(ready(Ok(SessionInfo {
      id: live.conv.id.clone(),
      title: Some(name.clone()),
      messages: live.conv.messages.len() as u64,
      notes: vec![format!("renamed to “{name}”")],
    })))
  }

  /// Plans a change of the session's folders: adds or leaves out one.
  /// The kernel sandbox cannot be widened in a running process, so
  /// nothing changes here: the answer carries what the restarted session
  /// takes over ([`crate::projects::RESTART_ENV`]), and the client
  /// restarts the engine with it. Only while nothing runs: no turn, no
  /// helper (their workspaces stay and can be resumed afterwards). Saves
  /// the conversation first.
  pub fn change_folders(
    &self,
    change: FolderChange,
  ) -> impl Future<Output = Result<p::FoldersChanged>> + Send + 'static {
    let busy = self.shared.turns.load(Ordering::SeqCst) > 0
      || self.shared.busy.load(Ordering::SeqCst);
    let helpers = self
      .shared
      .helpers
      .as_ref()
      .map(|h| h.busy())
      .unwrap_or_default();
    let job = self.call_sync(move |st| st.change_folders(change));
    async move {
      if busy {
        bail!(
          "chook is working on an answer; folders can be changed when it \
           is done (or stopped)"
        );
      }
      if !helpers.is_empty() {
        bail!(
          "helpers are working ({}); folders can be changed when they are \
           done or cancelled (their workspaces stay)",
          helpers.join(", ")
        );
      }
      job.await?
    }
  }

  /// Switches the model and sets the effort (`effort`, else the level in
  /// use fitted to the model). It is the user's choice: the next session
  /// starts with it too (see [`crate::choice`]).
  pub fn set_model(
    &self,
    model: String,
    effort: Option<Effort>,
  ) -> impl Future<Output = Result<Changed>> + Send + 'static {
    self.call_long(move |st| {
      Box::pin(async move {
        let changed = st.set_model(model, effort).await;
        st.effort_chosen |= effort.is_some();
        st.remember_choice();
        changed
      })
    })
  }

  /// The effort for the current model, moved to a level it takes. The
  /// next session starts with it too.
  pub fn set_effort(
    &self,
    effort: Effort,
  ) -> impl Future<Output = Result<Changed>> + Send + 'static {
    self.call_sync(move |st| {
      let changed = st.set_effort(effort);
      st.effort_chosen = true;
      st.remember_choice();
      changed
    })
  }

  /// Switches the mode for the rest of the session. While a turn runs,
  /// at once: its next tool call is decided in the new mode.
  pub fn set_mode(
    &self,
    mode: Mode,
  ) -> impl Future<Output = Result<Changed>> + Send + 'static {
    use futures_util::future::{Either, ready};
    match self.mode_now(|m| {
      m.set(mode);
      mode
    }) {
      Some(mode) => Either::Left(ready(Ok(Changed::note(mode_note(
        mode,
        self.shared.unconfined_commands(),
      ))))),
      None => Either::Right(self.call_sync(move |st| st.set_mode(mode))),
    }
  }

  /// Switches the mode and makes it the default of new sessions too
  /// (`/mode NAME --default`).
  pub fn set_default_mode(
    &self,
    mode: Mode,
  ) -> impl Future<Output = Result<Changed>> + Send + 'static {
    let done = self.call_sync(move |st| st.set_default_mode(mode));
    async move { done.await? }
  }

  /// The next mode (Shift+Tab); the text says what happened. While a
  /// turn runs, at once, like [`Engine::set_mode`].
  pub fn cycle_mode(
    &self,
  ) -> impl Future<Output = Result<String>> + Send + 'static {
    use futures_util::future::{Either, ready};
    match self.mode_now(|m| m.cycle()) {
      Some(mode) => Either::Left(ready(Ok(mode_note(
        mode,
        self.shared.unconfined_commands(),
      )))),
      None => Either::Right(self.call_sync(|st| st.cycle_mode())),
    }
  }

  /// Whether `mode/set` applies at once now: while a turn runs (with
  /// file tools); otherwise it goes through the session's task.
  pub fn mode_applies_now(&self) -> bool {
    self.busy_outside().is_some()
  }

  /// The agent's handle while a turn runs (the session's task is busy
  /// with it); None otherwise, or without file tools.
  fn busy_outside(&self) -> Option<&agent::Outside> {
    let outside = self.shared.outside.as_ref()?;
    self.shared.busy.load(Ordering::SeqCst).then_some(outside)
  }

  /// Changes the mode with `f` right away when a turn runs (the session's
  /// task is busy with it), and reports the new status; None otherwise.
  fn mode_now(
    &self,
    f: impl FnOnce(&agent::ModeSwitch) -> Mode,
  ) -> Option<Mode> {
    let outside = self.busy_outside()?;
    let mode = f(&outside.modes);
    let status = {
      let mut stored = self.shared.status.lock().expect("status");
      stored.mode = mode.into();
      stored.busy = true;
      stored.clone()
    };
    self
      .shared
      .sink
      .emit(Event::StatusChanged(Box::new(status)));
    Some(mode)
  }

  /// `/agent`, `/agent on`, `/agent off`.
  pub fn switch_tools(
    &self,
    on: Option<bool>,
  ) -> impl Future<Output = Result<Changed>> + Send + 'static {
    self.call_sync(move |st| st.switch_tools(on))
  }

  /// `/orchestrate`, `/orchestrate on`, `/orchestrate off`: whether the
  /// main agent is the orchestrator of its helpers, for the rest of the
  /// session.
  pub fn set_orchestrate(
    &self,
    on: Option<bool>,
  ) -> impl Future<Output = Result<Changed>> + Send + 'static {
    self.call_sync(move |st| st.set_orchestrate(on))
  }

  /// The provider's models with what chook knows about them.
  pub async fn list_models(
    &self,
    refresh: bool,
    wait: Duration,
  ) -> Result<p::ModelList> {
    let names = self
      .shared
      .models
      .listed(wait, refresh)
      .await
      .map_err(|e| anyhow!(e))?;
    Ok(self.model_list(&names))
  }

  /// The provider's models if they are there already; never waits (the
  /// request starts, and [`Engine::list_models`] waits for it). None
  /// while it is on its way.
  pub fn models_now(&self) -> Option<Result<p::ModelList>> {
    self.shared.models.start(false);
    let listed = self.shared.models.poll_listed()?;
    Some(
      listed
        .map(|names| self.model_list(&names))
        .map_err(|e| anyhow!(e)),
    )
  }

  /// `names` (in the provider's order) as the protocol lists them: by
  /// name, with the session's model and the one chook recommends.
  fn model_list(&self, names: &[String]) -> p::ModelList {
    let current = self.status().model;
    let recommended = crate::models::pick_chat_model(names);
    let mut models: Vec<p::ModelInfo> = names
      .iter()
      .map(|n| {
        let mut info = crate::proto::model_info(n, *n == current);
        info.recommended = Some(n) == recommended.as_ref();
        info
      })
      .collect();
    models.sort_by(|a, b| a.id.cmp(&b.id));
    p::ModelList { models }
  }

  /// Spend and budget of the key (LiteLLM gateways).
  pub fn key_info(
    &self,
  ) -> impl Future<Output = Result<KeyInfo>> + Send + 'static {
    let client = self.call_sync(|st| st.session.client.clone());
    async move { client.await?.key_info().await }
  }

  /// The system prompt of the conversation.
  pub fn system(
    &self,
  ) -> impl Future<Output = Result<Option<String>>> + Send + 'static {
    self.call_sync(|st| st.conv.system.clone())
  }

  /// Sets or removes the system prompt.
  pub fn set_system(
    &self,
    text: Option<String>,
  ) -> impl Future<Output = Result<Changed>> + Send + 'static {
    self.call_sync(move |st| {
      let set = text.is_some();
      st.conv.system = text;
      Changed::note(if set {
        "system prompt set; it applies from the next answer on"
      } else {
        "system prompt removed"
      })
    })
  }

  /// The conversation as Markdown; None while it is empty.
  pub fn export_markdown(
    &self,
  ) -> impl Future<Output = Result<Option<String>>> + Send + 'static {
    self.call_sync(|st| {
      (!st.conv.messages.is_empty()).then(|| st.conv.to_markdown())
    })
  }

  /// The last answer's text.
  pub fn last_answer(
    &self,
  ) -> impl Future<Output = Result<Option<String>>> + Send + 'static {
    self.call_sync(|st| st.conv.last_answer().map(|e| e.content.clone()))
  }

  /// The project folder of the file tools.
  pub fn root(&self) -> Option<PathBuf> {
    self.shared.sandbox.root.as_ref().map(PathBuf::from)
  }

  /// True while the kernel lock is on.
  pub fn locked(&self) -> bool {
    self.shared.sandbox.locked
  }

  /// The `/permissions` dialog's content; None without file tools.
  pub fn permissions(
    &self,
  ) -> impl Future<Output = Result<Option<PermissionsView>>> + Send + 'static
  {
    self.call_sync(|st| {
      st.session.agent.as_ref().map(|a| PermissionsView {
        mode: a.mode(),
        classes: a.class_rows(),
        rules: a.rules(),
      })
    })
  }

  /// Sets (or removes) the class-wide session rule for `class`.
  pub fn set_session_class(
    &self,
    class: Class,
    policy: Option<Policy>,
  ) -> impl Future<Output = Result<()>> + Send + 'static {
    self.call_sync(move |st| {
      if let Some(a) = &st.session.agent {
        a.set_session_class(class, policy);
      }
    })
  }

  /// Removes a session rule, by its description.
  pub fn remove_session_rule(
    &self,
    text: String,
  ) -> impl Future<Output = Result<bool>> + Send + 'static {
    self.call_sync(move |st| {
      st.session
        .agent
        .as_ref()
        .is_some_and(|a| a.remove_session_rule(&text))
    })
  }

  /// What a client needs to start the user's editor.
  pub fn editor_access(
    &self,
  ) -> impl Future<Output = Result<EditorAccess>> + Send + 'static {
    self.program_access("editor")
  }

  /// What a client needs to start `program` (`editor`, `shell`): whether
  /// `[sandbox] exec` lists it, and what the `exec` rules say.
  pub fn program_access(
    &self,
    program: &'static str,
  ) -> impl Future<Output = Result<EditorAccess>> + Send + 'static {
    use futures_util::future::{Either, ready};
    if let Some(o) = self.busy_outside() {
      let v = o.modes.decide(Class::Exec, &Subject::Name(program));
      return Either::Left(ready(Ok(EditorAccess {
        exec: o.exec.clone(),
        policy: Some((v.policy, v.why())),
        locked: o.locked,
      })));
    }
    Either::Right(self.call_sync(move |st| {
      match &st.session.agent {
        Some(a) => {
          let v = a.decide(Class::Exec, &Subject::Name(program));
          EditorAccess {
            exec: a.exec.clone(),
            policy: Some((v.policy, v.why())),
            locked: a.lock.active(),
          }
        }
        None => EditorAccess {
          exec: config::current_or_first_file_config()
            .ok()
            .and_then(|f| f.sandbox.and_then(|s| s.exec))
            .unwrap_or_else(|| config::DEFAULT_EXEC.map(String::from).to_vec()),
          policy: None,
          locked: false,
        },
      }
    }))
  }

  /// Ctrl+G under the kernel lock: the supervisor starts the editor. The
  /// edited text, or why the input stays.
  pub fn run_editor(
    &self,
    text: String,
  ) -> impl Future<Output = Result<Result<String, String>>> + Send + 'static {
    use futures_util::future::Either;
    // While a turn runs (Ctrl+G in the box then), not behind it.
    if let Some(outside) = self.busy_outside().cloned() {
      return Either::Left(async move {
        tokio::task::block_in_place(|| outside.run_editor(&text))
      });
    }
    let f = self.call_sync(move |st| match &st.session.agent {
      Some(a) => tokio::task::block_in_place(|| a.run_editor(&text)),
      None => Err(anyhow!("this chat has no supervisor")),
    });
    Either::Right(async move { f.await? })
  }

  /// `/screenshot` (the user's word only): the PNG, or None when the user
  /// cancelled. Through the supervisor while the lock is on.
  pub fn screenshot(
    &self,
    area: bool,
  ) -> impl Future<Output = Result<Option<Vec<u8>>>> + Send + 'static {
    let f = self.call_sync(move |st| match &st.session.agent {
      Some(a) => tokio::task::block_in_place(|| a.screenshot(area)),
      // A chat without file tools is not locked.
      None => tokio::task::block_in_place(|| {
        Ok(match crate::capture::screenshot(area)? {
          crate::capture::Shot::Image(b) => Some(b),
          crate::capture::Shot::Cancelled => None,
        })
      }),
    });
    async move { f.await? }
  }

  /// Reads a file the user attached: directly when the session may read
  /// it, else (outside the project, under the lock) through the
  /// supervisor, which refuses files that look like secrets. Its name
  /// and bytes.
  pub fn read_attachment(
    &self,
    path: PathBuf,
  ) -> impl Future<Output = Result<(String, Vec<u8>)>> + Send + 'static {
    let f = self.call_sync(move |st| {
      let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".into());
      let inside = st.session.agent.as_ref().is_some_and(|a| {
        a.sandbox.locate(&path.to_string_lossy(), false).is_ok()
      });
      if inside || st.session.agent.is_none() {
        if let Some(why) = crate::supervisor::attachment_refused(&path)
          && !inside
        {
          bail!("{why}; chook does not attach it");
        }
        let bytes = read_limited(&path)
          .with_context(|| format!("cannot read {}", path.display()))?;
        return Ok((name, bytes));
      }
      let agent = st.session.agent.as_ref().expect("checked above");
      tokio::task::block_in_place(|| agent.read_outside(&path))
    });
    async move { f.await? }
  }

  /// Whether `path` is inside what the session's file tools may read
  /// (no question is needed to attach it).
  pub fn readable_inside(&self, path: &std::path::Path) -> bool {
    let Ok(real) = crate::paths::canonical(path) else {
      return false;
    };
    let mut places: Vec<PathBuf> =
      self.project_folders().into_iter().map(|(_, p)| p).collect();
    places.extend(self.root());
    places.into_iter().any(|place| {
      let place = crate::paths::canonical(&place).unwrap_or(place);
      real.starts_with(&place)
    })
  }

  /// The session's folders by name (none without file tools).
  fn project_folders(&self) -> Vec<(String, PathBuf)> {
    self
      .shared
      .sandbox
      .folders
      .iter()
      .map(|f| (f.name.clone(), PathBuf::from(&f.path)))
      .collect()
  }

  /// How `/login` keeps a key while the kernel lock is on.
  pub fn login_saver(
    &self,
  ) -> impl Future<Output = Result<Option<crate::login::Saver>>> + Send + 'static
  {
    self.call_sync(|st| st.session.agent.as_ref().and_then(Agent::login_saver))
  }

  /// Continues the conversation with `provider` and its key (`/login`).
  pub fn switch_provider(
    &self,
    provider: Provider,
  ) -> impl Future<Output = Result<Changed>> + Send + 'static {
    let f = self.call_sync(move |st| st.switch_provider(provider));
    async move { f.await? }
  }

  /// The model's commands in this session (`/commands`,
  /// `commands/list`), the running ones first.
  pub fn list_commands(&self) -> p::CommandList {
    let tools = match &self.shared.commands {
      Ok(t) => t,
      Err(why) => {
        return p::CommandList {
          commands: Vec::new(),
          unavailable: Some(why.clone()),
          sandbox: None,
        };
      }
    };
    let mut commands: Vec<p::CommandInfo> =
      tools.commands.list().iter().map(command_info).collect();
    commands.sort_by_key(|c| (!c.running, std::cmp::Reverse(c.id)));
    p::CommandList {
      commands,
      unavailable: None,
      sandbox: Some(tools.describe()),
    }
  }

  /// What command `id` printed, from byte `since` (the start and the end
  /// of long output).
  pub fn command_output(
    &self,
    id: u64,
    since: Option<u64>,
  ) -> Result<p::CommandOutput> {
    let tools = self
      .shared
      .commands
      .as_ref()
      .map_err(|why| anyhow!("no commands in this session: {why}"))?;
    let info = tools
      .commands
      .info(id)
      .ok_or_else(|| anyhow!("there is no command {id}"))?;
    let since = since.unwrap_or(0);
    let text = info.output.window(
      since,
      crate::run::capture::HEAD,
      crate::run::capture::TAIL,
    );
    Ok(p::CommandOutput {
      command: command_info(&info),
      text,
      end: info.output.total(),
    })
  }

  /// Stops command `id` and everything it started.
  pub fn stop_command(&self, id: u64) -> Result<()> {
    let tools = self
      .shared
      .commands
      .as_ref()
      .map_err(|why| anyhow!("no commands in this session: {why}"))?;
    tools.commands.stop(id)
  }

  /// The helpers of this project.
  pub fn list_helpers(&self) -> Result<HelperList> {
    let Some(h) = &self.shared.helpers else {
      return Ok(HelperList {
        helpers: Vec::new(),
        unavailable: self.shared.helpers_error.clone(),
        workspaces_dir: None,
      });
    };
    h.report_finished();
    let mine = h.session_names();
    let helpers = h
      .list(None)?
      .into_iter()
      .map(|info| {
        let m = &info.meta;
        HelperInfo {
          workspace: m.name.clone(),
          // A name a later helper of this session took over is its now.
          short_name: m
            .short_name
            .clone()
            .filter(|s| !mine.contains(&m.name) || h.resolve(s) == m.name),
          state: m.state.into(),
          model: m.model.clone(),
          task: m.task.clone(),
          elapsed_secs: info.elapsed_secs,
          files_changed: m.files_changed.map(|n| n as u64),
          error: m.error.clone(),
          summary: m.summary.clone(),
          this_session: mine.contains(&m.name),
          path: Some(info.path.display().to_string()),
          question: h.team().question_for(&m.name),
          reports: h.team().reports_for(&m.name),
        }
      })
      .collect();
    Ok(HelperList {
      helpers,
      unavailable: None,
      workspaces_dir: Some(h.workspaces_dir.display().to_string()),
    })
  }

  fn helpers(&self) -> Result<&Arc<Helpers>> {
    self.shared.helpers.as_ref().ok_or_else(|| {
      anyhow!(
        "helpers are not available: {}",
        self.shared.helpers_error.as_deref().unwrap_or("unknown")
      )
    })
  }

  /// A message for a running helper; it answers in a turn of its own.
  pub fn send_to_helper(&self, name: &str, text: &str) -> Result<()> {
    self.helpers()?.message(name, text)
  }

  /// Whether the client shows the helpers' approval requests (inside
  /// `helper` events) and answers them with
  /// [`Engine::answer_helper_approval`]. Off by default: the engine then
  /// answers them `unavailable` itself.
  pub fn set_helper_approvals(&self, on: bool) {
    self.shared.helper_approvals.store(on, Ordering::SeqCst);
  }

  /// Answers the approval request `id` of the helper `name`. `permanent`
  /// is refused: the rule would be written without the user seeing it.
  pub fn answer_helper_approval(
    &self,
    name: &str,
    id: u64,
    decision: Decision,
    reason: Option<String>,
  ) -> Result<()> {
    let helpers = self.helpers()?;
    let workspace = helpers.resolve(name);
    let key = (workspace.clone(), id);
    {
      let mut asks = self.shared.helper_asks.lock().expect("helper asks");
      let Some(request) = asks.get(&key) else {
        bail!("helper `{name}` is not waiting for approval request {id}");
      };
      // The helper waits on: another answer can still come.
      if let Some(why) = request.refusal(decision) {
        bail!("not taken: {why}");
      }
      if decision == Decision::Permanent {
        bail!("a helper cannot add permanent rules; answer yes or session");
      }
      asks.remove(&key);
    }
    helpers.answer_approval(&workspace, id, decision, reason)
  }

  /// `team/reply`: the orchestrator's answer to a team call of this
  /// engine's model (it is a helper).
  pub fn team_reply(&self, id: u64, text: &str) -> Result<()> {
    match &self.shared.team {
      Some(link) => link.reply(id, text),
      None => bail!("this session is not a helper; it makes no team calls"),
    }
  }

  /// `team/notice`: news for this helper's model, added to its next tool
  /// result (and shown to whoever watches the helper).
  pub fn team_notice(&self, text: &str) -> Result<()> {
    let Some(link) = &self.shared.team else {
      bail!("this session is not a helper");
    };
    link.notice(text);
    self.shared.sink.notice(NoticeKind::Warning, text.trim());
    Ok(())
  }

  /// The user answers question `id` of helper `name` directly.
  pub fn answer_helper_question(
    &self,
    name: &str,
    id: u64,
    text: &str,
  ) -> Result<()> {
    self.helpers()?.answer_question(name, id, text)
  }

  /// The session's team board (`board/list`, `/board`).
  pub fn board_list(&self, params: p::BoardListParams) -> p::BoardList {
    match &self.shared.helpers {
      Some(h) => {
        h.team()
          .list(params.since, params.kind, params.query.as_deref())
      }
      None => p::BoardList {
        entries: Vec::new(),
        unavailable: Some(format!(
          "there is no team board without helpers: {}",
          self.shared.helpers_error.as_deref().unwrap_or("unknown")
        )),
      },
    }
  }

  /// Keeps board entries as project notes in the memory.
  pub fn board_promote(&self, ids: &[u64]) -> Result<Changed> {
    let lines = self.helpers()?.team().promote(ids)?;
    let mut changed = Changed::default();
    for line in lines {
      let kind = if line.starts_with("Kept") {
        NoticeKind::Note
      } else {
        NoticeKind::Warning
      };
      changed = changed.and(kind, line);
    }
    Ok(changed)
  }

  /// Gives a helper of this session a new short name; the old one keeps
  /// working for the model.
  pub fn rename_helper(&self, name: &str, new_name: &str) -> Result<Changed> {
    let (workspace, old) = self.helpers()?.rename(name, new_name)?;
    let was = old.unwrap_or(workspace);
    Ok(Changed::note(format!(
      "helper {was} is now called {new_name}"
    )))
  }

  /// Stops a queued or running helper; its changes so far are committed
  /// in its workspace.
  pub fn cancel_helper(&self, name: &str) -> Result<()> {
    self.helpers()?.cancel(name)
  }

  /// Deletes a finished helper's workspace, with the notes it kept in
  /// the memory. The client asks first.
  pub fn drop_helper(&self, name: &str) -> Result<Changed> {
    let h = self.helpers()?;
    let d = crate::hygiene::drop(h, self.shared.memory.as_ref(), name)?;
    let workspace = &d.workspace;
    let mut changed = Changed::note(match d.freed {
      Some(b) => format!(
        "deleted workspace {workspace} (freed {})",
        crate::workspace::human_size(b)
      ),
      None => format!("deleted workspace {workspace}"),
    });
    if d.notes > 0 {
      changed = changed.and(
        NoticeKind::Note,
        format!(
          "deleted the {} memory note{} of {workspace}",
          d.notes,
          plural(d.notes)
        ),
      );
    }
    if let Some(e) = &d.notes_error {
      changed = changed.and(
        NoticeKind::Warning,
        format!("could not delete the memory notes of {workspace}: {e}"),
      );
    }
    self.refresh_workspace_usage();
    Ok(changed)
  }

  /// Updates the status's workspace numbers (see [`workspace_usage`])
  /// without waiting for a busy supervisor, and reports a change.
  pub fn refresh_workspace_usage(&self) {
    refresh_workspace_usage(&self.shared);
  }

  /// Shows a finished helper's changes (an approval request) and merges
  /// them on a yes. The text says what happened.
  pub fn merge_helper(
    &self,
    name: String,
  ) -> impl Future<Output = Result<String>> + Send + 'static {
    self.call_long(move |st| {
      Box::pin(async move {
        match st.session.agent.as_mut() {
          None => {
            "helpers need the file tools (this chat was started with --chat)"
              .to_string()
          }
          Some(agent) => {
            tokio::task::block_in_place(|| agent.merge_helper(&name, true)).0
          }
        }
      })
    })
  }

  /// The last `limit` events of a helper (short or workspace name).
  pub fn helper_events(&self, name: &str, limit: usize) -> Result<Vec<Event>> {
    let workspace = self.helpers()?.resolve(name);
    let log = self.shared.helper_log.lock().expect("helper log");
    let Some(events) = log.get(&workspace) else {
      bail!("no events from a helper named `{name}` in this session");
    };
    let skip = events.len().saturating_sub(limit);
    Ok(events.iter().skip(skip).cloned().collect())
  }

  /// Every helper workspace of the project, also from earlier sessions
  /// and dropped ones, with what the workspace manager shows
  /// (`workspaces/list`, `/workspaces`).
  pub fn list_workspaces(&self) -> Result<p::WorkspaceList> {
    let Some(h) = &self.shared.helpers else {
      return Ok(p::WorkspaceList {
        unavailable: self.shared.helpers_error.clone(),
        ..p::WorkspaceList::default()
      });
    };
    h.report_finished();
    let mine = h.session_names();
    let now = chrono::Local::now();
    let workspaces: Vec<p::WorkspaceInfo> = h
      .inspect(None, false)?
      .iter()
      .map(|d| {
        let this = mine.contains(&d.info.meta.name);
        let mut w = crate::proto::workspace_info(d, this, false);
        w.stale = crate::workspace::is_stale(&d.info.meta, h.stale_days, now);
        w
      })
      .collect();
    let (total, pending) = workspace_totals(&workspaces);
    self.refresh_workspace_usage();
    Ok(p::WorkspaceList {
      workspaces,
      unavailable: None,
      workspaces_dir: Some(h.workspaces_dir.display().to_string()),
      repos: h.repos.clone(),
      disk_bytes: Some(total),
      disk_pending: pending,
      stale_days: Some(h.stale_days),
      keep_merged: h.keep_merged,
    })
  }

  /// One workspace (workspace or short name) with its changed files and
  /// its helper's final answer (`workspaces/get`).
  pub fn workspace(&self, name: &str) -> Result<p::WorkspaceInfo> {
    let h = self.helpers()?;
    let workspace = h.resolve_any(name);
    crate::workspace::validate_name(&workspace)?;
    let d = h
      .inspect(Some(&workspace), true)?
      .into_iter()
      .next()
      .ok_or_else(|| anyhow!("there is no workspace named `{name}`"))?;
    let this = h.session_names().contains(&workspace);
    let mut w = crate::proto::workspace_info(&d, this, true);
    w.stale = crate::workspace::is_stale(
      &d.info.meta,
      h.stale_days,
      chrono::Local::now(),
    );
    Ok(w)
  }

  /// [`Engine::merge_helper`] for any workspace of the project, also one
  /// of an earlier session (`workspaces/merge`).
  pub fn merge_workspace(
    &self,
    name: String,
  ) -> impl Future<Output = Result<String>> + Send + 'static {
    let resolved = match self.helpers() {
      Ok(h) => h.resolve_any(&name),
      Err(_) => name,
    };
    self.merge_helper(resolved)
  }

  /// [`Engine::drop_helper`] for any workspace of the project
  /// (`workspaces/drop`): its folder and the memory notes it kept. The
  /// client asks first.
  pub fn drop_workspace(&self, name: &str) -> Result<Changed> {
    let resolved = self.helpers()?.resolve_any(name);
    self.drop_helper(&resolved)
  }

  /// A new short name for any workspace of the project
  /// (`workspaces/rename`).
  pub fn rename_workspace(
    &self,
    name: &str,
    new_name: &str,
  ) -> Result<Changed> {
    let h = self.helpers()?;
    let workspace = h.resolve_any(name);
    let (workspace, old) = h.rename_workspace(&workspace, new_name)?;
    let was = old.unwrap_or(workspace);
    Ok(Changed::note(format!(
      "workspace {was} is now called {}",
      new_name.trim()
    )))
  }

  /// Deletes every workspace that holds nothing unmerged (folder and
  /// memory notes: merged ones, those whose work the project has
  /// already, and finished ones that changed nothing) and forgets the
  /// dropped ones (`workspaces/prune`); with `stale`, the merged and the
  /// stale ones instead, unmerged work included. The client asks first.
  pub fn prune_workspaces(&self, stale: bool) -> Result<p::WorkspacePruned> {
    self.prune_workspaces_with(stale, false)
  }

  /// [`Engine::prune_workspaces`]; with `all`, every workspace whose
  /// helper is not at work goes, a copy of unmerged work kept first (see
  /// [`crate::hygiene::prune_all`]). The client asks first.
  pub fn prune_workspaces_with(
    &self,
    stale: bool,
    all: bool,
  ) -> Result<p::WorkspacePruned> {
    use crate::hygiene::{self, Scope};
    let h = self.helpers()?;
    let mem = self.shared.memory.as_ref();
    let mut changed = Changed::default();
    let swept = if all {
      hygiene::prune_all(h, mem)?
    } else if stale {
      hygiene::Swept::default()
    } else {
      let mut swept = hygiene::sweep(h, mem, Scope::Session, true)?;
      let earlier = hygiene::sweep(h, mem, Scope::Earlier, true)?;
      swept.dropped.extend(earlier.dropped);
      swept.failed.extend(earlier.failed);
      swept.notes_kept.extend(earlier.notes_kept);
      swept
    };
    let crate::helpers::Pruned {
      dropped: pruned,
      removed,
      freed,
    } = h.prune(stale)?;
    let mut notes = 0;
    for name in &pruned {
      if let Some(m) = self.shared.memory.as_ref().filter(|m| m.is_on()) {
        let ws = m.helper_workspace(name, &h.workspaces_dir);
        if let Some(mut mem) = m.lock() {
          match mem.drop_workspace(&ws) {
            Ok(n) => notes += n,
            Err(e) => {
              changed = changed.and(
                NoticeKind::Warning,
                format!("could not delete the memory notes of {name}: {e:#}"),
              )
            }
          }
        }
      }
    }
    let mut dropped: Vec<String> =
      swept.dropped.iter().map(|d| d.workspace.clone()).collect();
    notes += swept.dropped.iter().map(|d| d.notes).sum::<usize>();
    let freed = freed + swept.freed();
    dropped.extend(pruned.iter().cloned());
    let forgotten = removed.iter().filter(|n| !dropped.contains(n)).count();
    let mut text = match (dropped.len(), forgotten) {
      (0, 0) => "nothing to prune".to_string(),
      (d, 0) => format!("deleted {d} workspace{}", plural(d)),
      (0, f) => format!("forgot {f} dropped workspace{}", plural(f)),
      (d, f) => format!(
        "deleted {d} workspace{} and forgot {f} dropped one{}",
        plural(d),
        plural(f)
      ),
    };
    if notes > 0 {
      text.push_str(&format!(" ({notes} memory note{})", plural(notes)));
    }
    if freed > 0 {
      text
        .push_str(&format!(", freed {}", crate::workspace::human_size(freed)));
    }
    let mut notices = Changed::note(text).notices;
    for d in &swept.dropped {
      if let Some(dir) = &d.kept {
        changed = changed.and(
          NoticeKind::Note,
          format!(
            "kept a copy of the unmerged work of {} for {} days in {} \
             (its README.txt says how to get it back)",
            d.name,
            crate::permissions::DISCARD_KEEP_DAYS,
            dir.display()
          ),
        );
      }
    }
    for (name, n) in &swept.notes_kept {
      changed = changed.and(
        NoticeKind::Note,
        format!(
          "kept {n} memory note{} of {name} for the project",
          plural(*n)
        ),
      );
    }
    for (name, why) in &swept.failed {
      changed = changed.and(
        NoticeKind::Warning,
        format!("could not delete the workspace of {name}: {why}"),
      );
    }
    notices.extend(changed.notices);
    self.refresh_workspace_usage();
    Ok(p::WorkspacePruned {
      dropped,
      removed,
      freed_bytes: freed,
      notices,
    })
  }

  /// A new turn of a finished helper in its workspace, continuing its
  /// conversation (`workspaces/resume`); it is a helper of this session
  /// from now on.
  pub fn resume_workspace(
    &self,
    name: &str,
    text: &str,
    model: Option<String>,
  ) -> Result<Changed> {
    let h = self.helpers()?;
    let workspace = h.resume(name, text, model)?;
    Ok(Changed::note(format!(
      "{} is working again in {workspace}",
      h.display_name(&workspace)
    )))
  }

  /// The user's shell in a workspace's folder, on the terminal (the
  /// supervisor starts it; the client gives it the terminal and checks
  /// [`Engine::program_access`] first). Its folder.
  pub fn workspace_shell(&self, name: &str) -> Result<PathBuf> {
    self.helpers()?.shell(name)
  }

  /// The session's memory; an error in a chat without file tools.
  fn memory(&self) -> Result<&Arc<SessionMemory>> {
    self.shared.memory.as_ref().ok_or_else(|| {
      anyhow!("this chat has no memory (it was started without file tools)")
    })
  }

  /// The facts the session sees, with its regions (`memory/list`,
  /// `/memory`). Never waits for a turn. With the memory off, empty lists
  /// and why.
  pub fn memory_list(
    &self,
    params: p::MemoryListParams,
  ) -> Result<p::MemoryList> {
    let m = self.memory()?;
    let Some(mem) = m.lock() else {
      return Ok(p::MemoryList {
        enabled: false,
        off: m.off_reason(),
        ..p::MemoryList::default()
      });
    };
    let browse = memory_browse(&params)?;
    let paged = browse.limit.is_some();
    let page = mem.browse(&browse)?;
    let reminders = match paged {
      true => Vec::new(),
      false => mem.open_reminders()?,
    };
    let regions = page
      .layers
      .iter()
      .map(crate::proto::memory_region)
      .collect();
    let next = browse.offset + page.facts.len();
    let found = match browse.query.is_some() {
      true => page
        .facts
        .iter()
        .map(|b| crate::proto::memory_found(b.found.as_ref()))
        .collect(),
      false => Vec::new(),
    };
    Ok(p::MemoryList {
      facts: page
        .facts
        .iter()
        .map(|b| {
          let mut f = crate::proto::memory_fact(&b.fact);
          if paged {
            f.links = Some(u32::try_from(b.links).unwrap_or(u32::MAX));
          }
          f
        })
        .collect(),
      reminders: reminders.iter().map(crate::proto::memory_fact).collect(),
      regions,
      enabled: true,
      off: None,
      path: mem.path().map(|p| p.display().to_string()),
      total: paged.then_some(page.total as u64),
      offset: browse.offset as u64,
      next_cursor: (paged && next < page.total).then(|| next.to_string()),
      found,
      facets: page.facets.as_ref().map(crate::proto::memory_facets),
    })
  }

  /// The facts that matter for a query, ranked, with why
  /// (`memory/recall`). The user looking does not count as a use.
  pub fn memory_recall(
    &self,
    params: p::MemoryRecallParams,
  ) -> Result<p::MemoryRecallResult> {
    let mem = self.memory()?.get()?;
    let filter = match params.region {
      Some(kind) => RegionSet::of(&[kind.into()]),
      None => RegionSet::ALL,
    };
    let limit = params.limit.unwrap_or(10).clamp(1, 50) as usize;
    let kind = params.kind.map(Into::into);
    let found = mem.search(&params.query, filter, kind, limit)?;
    Ok(p::MemoryRecallResult {
      results: found.iter().map(crate::proto::memory_recalled).collect(),
    })
  }

  /// One fact with its links (`memory/get`).
  pub fn memory_get(&self, name: &str) -> Result<p::MemoryFactDetails> {
    let mem = self.memory()?.get()?;
    Ok(crate::proto::memory_details(&mem.details(name)?))
  }

  /// Saves a fact as the user (`memory/remember`).
  pub fn memory_remember(
    &self,
    params: p::MemoryRememberParams,
  ) -> Result<p::MemoryRemembered> {
    let mut mem = self.memory()?.get()?;
    let done = mem.remember(RememberInput {
      name: params.name,
      description: params.description,
      body: params.body,
      kind: params.kind.map(Into::into),
      importance: params.importance,
      region: params.region.map(Into::into),
      about: params.about,
      source: Some("user".to_string()),
      trigger: params
        .trigger
        .as_deref()
        .filter(|t| !t.trim().is_empty())
        .map(crate::memory::Trigger::parse)
        .transpose()?,
      ..RememberInput::default()
    })?;
    drop(mem);
    self.memory()?.vectors_changed();
    self.memory_changed("saved", vec![done.fact.reference()]);
    Ok(crate::proto::memory_remembered(&done))
  }

  /// Deletes a fact (`memory/forget`, `/memory`).
  pub fn memory_forget(&self, name: &str) -> Result<p::MemoryFactResult> {
    let mut mem = self.memory()?.get()?;
    let fact = mem.forget(name)?;
    drop(mem);
    self.memory_changed("forgot", vec![fact.reference()]);
    Ok(p::MemoryFactResult {
      fact: crate::proto::memory_fact(&fact),
    })
  }

  /// Moves a fact to another region (`memory/promote`, `/memory`).
  pub fn memory_promote(
    &self,
    name: &str,
    to: p::MemoryRegionKind,
  ) -> Result<p::MemoryFactResult> {
    let mut mem = self.memory()?.get()?;
    let fact = mem.move_to(name, RegionKind::from(to))?;
    drop(mem);
    self.memory_changed("moved", vec![fact.reference()]);
    Ok(p::MemoryFactResult {
      fact: crate::proto::memory_fact(&fact),
    })
  }

  /// Changes some fields of a fact (`memory/update`, `/memory`).
  pub fn memory_update(
    &self,
    params: p::MemoryUpdateParams,
  ) -> Result<p::MemoryFactResult> {
    let mut mem = self.memory()?.get()?;
    if params.importance.is_some_and(|i| i > 3) {
      bail!("importance goes from 0 to 3");
    }
    let fact = mem.edit(
      &params.name,
      FactEdit {
        done: params.done,
        description: params.description,
        body: params.body,
        kind: params.kind.map(Into::into),
        importance: params.importance,
        trigger: None,
      },
    )?;
    drop(mem);
    self.memory_changed("updated", vec![fact.reference()]);
    Ok(p::MemoryFactResult {
      fact: crate::proto::memory_fact(&fact),
    })
  }

  /// Every layer the session sees with its numbers, and the state of
  /// meaning search (`memory/layers`).
  pub fn memory_layers(&self) -> Result<p::MemoryLayers> {
    let m = self.memory()?;
    let (mode, ready, note) = m.meaning();
    let layers = m
      .get()?
      .layers()?
      .iter()
      .map(crate::proto::memory_layer)
      .collect();
    Ok(p::MemoryLayers {
      layers,
      meaning: p::MemoryMeaning {
        mode: mode.to_string(),
        ready,
        note,
      },
    })
  }

  /// Moves facts to a layer (`memory/move`): to the layer of id `layer`,
  /// else to the session's layer of kind `to`.
  pub fn memory_move(
    &self,
    params: p::MemoryMoveParams,
  ) -> Result<p::MemoryBulkResult> {
    let mut mem = self.memory()?.get()?;
    let target = match (&params.layer, params.to) {
      (Some(id), _) => crate::proto::parse_layer_id(id)?,
      (None, Some(kind)) => mem.layer_of_kind(kind.into())?.id,
      (None, None) => bail!("say where to: `layer` or `to`"),
    };
    let done = mem.move_many(&params.names, target);
    drop(mem);
    self.memory()?.vectors_changed();
    if !done.done.is_empty() {
      self.memory_changed(
        "moved",
        done.done.iter().map(|f| f.reference()).collect(),
      );
    }
    Ok(crate::proto::memory_bulk(&done))
  }

  /// Deletes several facts (`memory/forget_many`).
  pub fn memory_forget_many(
    &self,
    params: p::MemoryNamesParams,
  ) -> Result<p::MemoryBulkResult> {
    let mut mem = self.memory()?.get()?;
    let done = mem.forget_many(&params.names);
    drop(mem);
    if !done.done.is_empty() {
      self.memory_changed(
        "forgot",
        done.done.iter().map(|f| f.reference()).collect(),
      );
    }
    Ok(crate::proto::memory_bulk(&done))
  }

  /// Tells the client the user changed the memory (`memory_changed`).
  fn memory_changed(&self, change: &str, names: Vec<String>) {
    self.shared.sink.emit(Event::MemoryChanged {
      change: change.to_string(),
      names,
      by: "user".to_string(),
    });
  }

  /// The link graph of the facts (`memory/graph`).
  pub fn memory_graph(
    &self,
    params: p::MemoryGraphParams,
  ) -> Result<p::MemoryGraph> {
    let mem = self.memory()?.get()?;
    let filter = match params.region {
      Some(kind) => RegionSet::of(&[kind.into()]),
      None => RegionSet::ALL,
    };
    let limit = params.limit.unwrap_or(200).clamp(1, 1000) as usize;
    Ok(crate::proto::memory_graph(&mem.graph(filter, limit)?))
  }

  /// The session's documents; an error in a chat without file tools.
  fn documents(&self) -> Result<&Arc<crate::documents::Documents>> {
    self.shared.documents.as_ref().ok_or_else(|| {
      anyhow!("this chat has no documents (it was started without file tools)")
    })
  }

  /// The documents the session can search (`documents/list`,
  /// `/documents`). Never waits for a turn.
  pub fn documents_list(&self) -> Result<p::DocumentList> {
    let Some(d) = &self.shared.documents else {
      return Ok(p::DocumentList {
        enabled: false,
        off: Some(
          "this chat has no file tools, so large files are cut instead of \
           indexed"
            .into(),
        ),
        ..p::DocumentList::default()
      });
    };
    Ok(p::DocumentList {
      documents: d.list()?.iter().map(|l| l.info()).collect(),
      enabled: true,
      off: None,
      meaning: d.meaning(),
    })
  }

  /// Keeps a document for the project or globally (`documents/keep`,
  /// `/documents keep`).
  pub fn documents_keep(
    &self,
    name: &str,
    to: p::DocumentScope,
  ) -> Result<p::DocumentResult> {
    let d = self.documents()?;
    let kept = d.keep(name, to)?;
    Ok(p::DocumentResult {
      document: kept.info(),
    })
  }

  /// Deletes a document with its index (`documents/forget`,
  /// `/documents forget`). The client asks first.
  pub fn documents_forget(&self, name: &str) -> Result<p::DocumentResult> {
    let d = self.documents()?;
    let gone = d.forget(name)?;
    Ok(p::DocumentResult {
      document: gone.info(),
    })
  }

  /// The session's instruction files' editor; an error in a chat without
  /// file tools.
  fn instructions(&self) -> Result<&Arc<crate::instruction_files::Editor>> {
    self.shared.instructions.as_ref().ok_or_else(|| {
      anyhow!(
        "this chat has no instruction files (it was started without file \
         tools)"
      )
    })
  }

  /// The instruction files that apply to the session
  /// (`instructions/list`, `/instructions`). Never waits for a turn; may
  /// ask the supervisor, so call it where blocking is fine.
  pub fn instructions_list(&self) -> Result<p::InstructionsList> {
    Ok(self.instructions()?.list())
  }

  /// One instruction file's text and revision (`instructions/read`).
  pub fn instructions_read(&self, file: &str) -> Result<p::InstructionsText> {
    self.instructions()?.read(file)
  }

  /// Saves an instruction file as the user (`instructions/write`): no
  /// approval, recorded in the audit log, used from the next turn on.
  pub fn instructions_write(
    &self,
    file: &str,
    text: &str,
    revision: &str,
  ) -> Result<p::InstructionsWritten> {
    self.instructions()?.write(file, text, revision)
  }

  fn mcp(&self) -> Result<&Arc<crate::mcp::Mcp>> {
    self.shared.mcp.as_ref().ok_or_else(|| {
      anyhow!(
        "this session has no MCP servers (none is configured, see \
         docs/mcp.md, or the chat has no file tools)"
      )
    })
  }

  /// The MCP servers with their state, tools and prompts (`mcp/list`,
  /// `/mcp`). Never waits for a turn.
  pub fn mcp_list(&self) -> p::McpList {
    match &self.shared.mcp {
      Some(m) => m.list(),
      None => p::McpList {
        unavailable: Some(match &self.shared.sandbox.root {
          None => "this chat has no file tools".into(),
          Some(_) => "no MCP server is configured (see docs/mcp.md)".into(),
        }),
        ..p::McpList::default()
      },
    }
  }

  /// The user approves a server of the project's `.mcp.json`; it starts.
  pub fn mcp_approve(&self, server: &str) -> Result<Changed> {
    let text = self.mcp()?.approve(server).map_err(|e| anyhow!(e))?;
    Ok(Changed::note(text))
  }

  /// Switches a server on or off in this project.
  pub fn mcp_enable(&self, server: &str, on: bool) -> Result<Changed> {
    let text = self
      .mcp()?
      .set_enabled(server, on)
      .map_err(|e| anyhow!(e))?;
    Ok(Changed::note(text))
  }

  /// The session's hooks; never waits for a turn.
  pub fn hooks_list(&self) -> p::HookList {
    match &self.shared.hooks {
      Some(h) => h.list(),
      None => p::HookList {
        unavailable: Some(if self.shared.commands.is_ok() {
          "no hooks are configured (see docs/hooks.md)".into()
        } else {
          "this session has no file tools".into()
        }),
        ..p::HookList::default()
      },
    }
  }

  /// Approves a project's hook (or `all`) for this project, on the user's
  /// word.
  pub fn hooks_approve(&self, name: &str) -> Result<Changed> {
    let hooks = self
      .shared
      .hooks
      .as_ref()
      .ok_or_else(|| anyhow!("this session has no hooks"))?;
    Ok(Changed::note(hooks.approve(name)?))
  }

  /// Starts a server again.
  pub fn mcp_restart(&self, server: &str) -> Result<Changed> {
    let text = self.mcp()?.restart(server).map_err(|e| anyhow!(e))?;
    Ok(Changed::note(text))
  }

  /// A server's prompt with its arguments, as the text of a message.
  /// Blocks until the server answers; call it where blocking is fine.
  pub fn mcp_prompt(
    &self,
    server: &str,
    prompt: &str,
    arguments: &std::collections::BTreeMap<String, String>,
  ) -> Result<String> {
    self
      .mcp()?
      .prompt(server, prompt, arguments)
      .map_err(|e| anyhow!(e))
  }

  /// Ends the session: helpers that still run are stopped (their
  /// workspaces stay), the supervisor exits. Events about that are sent
  /// before this returns.
  pub fn shutdown(&self) -> impl Future<Output = Result<()>> + Send + 'static {
    self.call_sync(|st| st.stop())
  }
}

/// Reads a file of at most [`crate::attach::MAX_FILE_BYTES`].
pub fn read_limited(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
  use std::io::Read;
  let limit = crate::attach::MAX_FILE_BYTES as u64;
  let mut bytes = Vec::new();
  std::fs::File::open(path)?
    .take(limit + 1)
    .read_to_end(&mut bytes)?;
  if bytes.len() as u64 > limit {
    return Err(std::io::Error::other(format!(
      "the file is larger than {}",
      crate::attach::size_label(limit)
    )));
  }
  Ok(bytes)
}

/// Reports a task list `update_tasks` just saved, at once (other calls
/// of the round, such as a wait for helpers, may take long).
fn publish_tasks(shared: &Shared, tasks: &[p::TaskItem]) {
  let status = {
    let mut stored = shared.status.lock().expect("status");
    stored.tasks = tasks.to_vec();
    stored.clone()
  };
  shared.sink.emit(Event::TasksUpdated {
    tasks: tasks.to_vec(),
  });
  shared.sink.emit(Event::StatusChanged(Box::new(status)));
}

/// Updates the status's workspace numbers (see [`workspace_usage`])
/// without waiting for a busy supervisor, and reports a change.
fn refresh_workspace_usage(shared: &Shared) {
  let Some(h) = &shared.helpers else {
    return;
  };
  let usage = h.usage_now().map(|all| Box::new(workspace_usage(h, &all)));
  let status = {
    let mut stored = shared.status.lock().expect("status");
    if stored.workspaces == usage || usage.is_none() {
      return;
    }
    stored.workspaces = usage;
    stored.clone()
  };
  shared.sink.emit(Event::StatusChanged(Box::new(status)));
}

/// The status's numbers about the workspaces in `all`.
fn workspace_usage(
  h: &crate::helpers::Helpers,
  all: &[crate::supervisor::Usage],
) -> p::WorkspaceUsage {
  let s = crate::helpers::summarize(all, h.stale_days, chrono::Local::now());
  p::WorkspaceUsage {
    count: s.count as u64,
    disk_bytes: s.disk_bytes,
    disk_pending: s.pending,
    merged: s.merged.len() as u64,
    stale: s.stale,
    stale_days: s.stale_days,
    unmerged: s.unmerged,
  }
}

/// What the workspaces of a list take together, and whether some sizes
/// are still being measured.
fn workspace_totals(list: &[p::WorkspaceInfo]) -> (u64, bool) {
  let mut total = 0;
  let mut pending = false;
  for w in list {
    if w.state == p::HelperState::Dropped {
      continue;
    }
    match w.disk_bytes {
      Some(b) => total += b,
      None => pending = true,
    }
    pending |= w.disk_pending;
  }
  (total, pending)
}

fn plural(n: usize) -> &'static str {
  if n == 1 { "" } else { "s" }
}

/// Stores helper events for [`Engine::helper_events`] and passes
/// everything on to the client's sink.
fn logging_sink(shared: std::sync::Weak<Shared>, sink: Sink) -> Sink {
  Arc::new(move |event: Event| {
    // A helper's request ended: the session's total moves on with it,
    // right after the helper's own event.
    let mut costs_moved = None;
    // A helper's question the user's mode answered: the client never
    // sees it (the notice says what happened).
    let mut answered = false;
    if let Event::Helper {
      workspace, event, ..
    } = &event
      && let Some(shared) = shared.upgrade()
    {
      {
        let mut log = shared.helper_log.lock().expect("helper log");
        let list = log.entry(workspace.clone()).or_default();
        if list.len() >= HELPER_LOG {
          list.pop_front();
        }
        list.push_back((**event).clone());
      }
      answered = helper_approval(&shared, workspace, event);
      let moved = shared
        .costs
        .lock()
        .expect("costs")
        .helper_event(workspace, event);
      if moved {
        costs_moved = Some(shared);
      }
    }
    if let Event::HelperUpdate {
      name,
      workspace,
      state,
      model,
      ..
    } = &event
      && let Some(shared) = shared.upgrade()
    {
      helper_hooks(&shared, name, workspace, *state, model.as_deref());
    }
    if !answered {
      sink(event);
    }
    if let Some(shared) = costs_moved {
      shared.publish_costs();
    }
  })
}

/// Runs the `HelperStart` and `HelperStop` hooks of a helper whose state
/// changed, on a thread of their own (they only report).
fn helper_hooks(
  shared: &Shared,
  name: &str,
  workspace: &str,
  state: p::HelperState,
  model: Option<&str>,
) {
  use crate::hooks::Event as H;
  use p::HelperState as S;
  let Some(hooks) = shared.hooks.clone() else {
    return;
  };
  let event = {
    let mut started = shared.hooked_helpers.lock().expect("helpers");
    match state {
      S::Running if started.insert(workspace.to_string()) => H::HelperStart,
      S::Done | S::Failed | S::Timeout | S::Interrupted
        if started.remove(workspace) =>
      {
        H::HelperStop
      }
      _ => return,
    }
  };
  if !hooks.wants(event) {
    return;
  }
  let state_name = serde_json::to_value(state)
    .ok()
    .and_then(|v| v.as_str().map(String::from))
    .unwrap_or_default();
  let mut fields = serde_json::Map::new();
  fields.insert("helper".into(), name.into());
  fields.insert("workspace".into(), workspace.into());
  fields.insert("state".into(), state_name.into());
  if let Some(m) = model {
    fields.insert("model".into(), m.into());
  }
  let input = crate::hooks::Input {
    subject: crate::hooks::Subject {
      target: Some(name.to_string()),
      ..Default::default()
    },
    fields,
  };
  std::thread::spawn(move || {
    hooks.fire(event, &input);
  });
}

/// The answer the user's mode gives a helper's question itself. A
/// helper runs in `yolo` for its tools whatever the user's mode, so it
/// asks the questions that follow the mode (running a command again with
/// the network), and the parent answers them here: in `yolo` with yes,
/// as far as the project's `.chook/config.toml` lets commands have the
/// network, and else no with the reason. `None`: the user is asked.
fn mode_answer(
  shared: &Shared,
  request: &ApprovalRequest,
) -> Option<(Decision, Option<String>)> {
  let outside = shared.outside.as_ref()?;
  if outside.modes.mode() != Mode::Yolo {
    return None;
  }
  let level = agent::commands::network_retry_level(request)?;
  let allowed = match &shared.commands {
    Ok(tools) => tools.settings.network_allowed(level),
    Err(why) => Err(why.clone()),
  };
  Some(match allowed {
    Ok(()) => (Decision::Yes, None),
    Err(why) => (Decision::No, Some(why)),
  })
}

/// Keeps track of a helper's approval request, answers it by the user's
/// mode (see [`mode_answer`]), or answers it `unavailable` when the
/// client does not ask the user for helpers. True when the mode answered
/// it: the client is not to see the request, nor its end.
fn helper_approval(shared: &Shared, workspace: &str, event: &Event) -> bool {
  match event {
    Event::ApprovalRequested(r) => {
      if let Some((decision, reason)) = mode_answer(shared, r) {
        let key = (workspace.to_string(), r.id);
        shared.helper_auto.lock().expect("helper auto").insert(key);
        let text = match &reason {
          None => format!(
            "helper {workspace}: `{}` failed for want of the network; it \
             runs again with more network without asking (yolo mode)",
            crate::agent::clip(r.diff.trim(), 60)
          ),
          Some(why) => format!(
            "helper {workspace}: `{}` failed for want of the network; not \
             run again: {why}",
            crate::agent::clip(r.diff.trim(), 60)
          ),
        };
        shared.sink.notice(NoticeKind::Approval, text);
        if let Some(helpers) = shared.helpers.clone() {
          // On a thread of its own, as below.
          let (workspace, id) = (workspace.to_string(), r.id);
          std::thread::spawn(move || {
            let _ = helpers.answer_approval(&workspace, id, decision, reason);
          });
        }
        return true;
      }
      if shared.helper_approvals.load(Ordering::SeqCst) {
        let key = (workspace.to_string(), r.id);
        let mut asks = shared.helper_asks.lock().expect("helper asks");
        asks.insert(key, r.clone());
      } else if let Some(helpers) = shared.helpers.clone() {
        // This runs on the thread that reads the supervisor's output,
        // which the supervisor's reply has to come through.
        let (workspace, id) = (workspace.to_string(), r.id);
        std::thread::spawn(move || {
          let unavailable = Decision::Unavailable;
          let _ = helpers.answer_approval(&workspace, id, unavailable, None);
        });
      }
    }
    Event::ApprovalResolved { id, .. } => {
      let key = (workspace.to_string(), *id);
      if shared.helper_auto.lock().expect("helper auto").remove(&key) {
        return true;
      }
      shared.helper_asks.lock().expect("helper asks").remove(&key);
    }
    _ => {}
  }
  false
}

/// `mode yolo: everything without asking ...`, and where commands run
/// without the sandbox, that they still ask in the modes that would let
/// them run.
fn mode_note(mode: Mode, unconfined: bool) -> String {
  match mode {
    Mode::Yolo if unconfined => "mode yolo: everything without asking but \
      commands, which run without the sandbox here, so each one asks"
      .to_string(),
    Mode::AutoEdit if unconfined => format!(
      "mode {mode}: {}; commands still ask: they run without the sandbox \
       here",
      mode.about()
    ),
    _ => format!("mode {mode}: {}", mode.about()),
  }
}

/// An approval request waiting for its answer: where the answer goes,
/// and the request, to check the answer against.
type Waiting = (std::sync::mpsc::Sender<Answer>, ApprovalRequest);

/// The file tools' way of asking: an `approval_requested` event, then
/// waiting (on the session's task, which runs the tools in a blocking
/// section) for [`Engine::answer_approval`] or [`Engine::cancel`].
fn approver(shared: std::sync::Weak<Shared>) -> agent::Approver {
  Arc::new(move |mut request: ApprovalRequest| {
    let Some(shared) = shared.upgrade() else {
      return Answer::new(Decision::Unavailable);
    };
    let id = shared.next_approval.fetch_add(1, Ordering::SeqCst);
    request.id = id;
    let (tx, rx) = std::sync::mpsc::channel();
    shared
      .approvals
      .lock()
      .expect("approvals")
      .insert(id, (tx, request.clone()));
    shared.sink.emit(Event::ApprovalRequested(request));
    let answer = rx.recv().unwrap_or(Answer::new(Decision::Quit));
    shared.approvals.lock().expect("approvals").remove(&id);
    shared.sink.emit(Event::ApprovalResolved {
      id,
      decision: answer.decision,
    });
    answer
  })
}

fn sandbox_report(
  session: &Session,
  helpers_error: Option<&str>,
) -> p::SandboxReport {
  match &session.agent {
    None => p::SandboxReport {
      root: None,
      locked: false,
      lock: "no file tools".into(),
      network: None,
      status_line: None,
      helpers: false,
      helpers_note: helpers_error.map(str::to_string),
      project: None,
      folders: Vec::new(),
      summary: Vec::new(),
    },
    Some(a) => p::SandboxReport {
      root: Some(a.sandbox.root().display().to_string()),
      locked: a.lock.active(),
      lock: a.lock.describe(),
      network: match &a.lock {
        Lock::Applied(r) if a.lock.active() => Some(r.network.describe()),
        _ => None,
      },
      status_line: Some(a.status()),
      helpers: helpers_error.is_none(),
      helpers_note: helpers_error.map(str::to_string),
      project: a.folders.project.clone(),
      folders: folder_infos(&a.folders),
      summary: a.summary(),
    },
  }
}

fn placeholder_status(session: &Session) -> Status {
  Status {
    model: session.model.clone(),
    effort: None,
    effort_wanted: None,
    provider: session.provider.name.clone(),
    mode: p::Mode::Chat,
    tools: session.agent.is_some(),
    busy: false,
    helpers: Vec::new(),
    budget: p::Budget::default(),
    session_cost: None,
    helpers_cost: None,
    last: None,
    turn: None,
    conversation: None,
    title: None,
    memory: None,
    context: None,
    project: None,
    folders: Vec::new(),
    tasks: Vec::new(),
    orchestrate: None,
    sandbox: None,
    workspaces: None,
    argument_repairs: 0,
  }
}

/// Why the answer loop ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum End {
  Answer,
  /// Cancelled.
  Stopped,
  /// `quit` at an approval prompt.
  Quit,
  /// The session's limit of rounds (`--max-turns`) reached.
  MaxTurns,
  /// `[agent] max_rounds` reached.
  Rounds,
  /// The model kept making the same calls.
  Loop,
  /// `[agent] max_turn_cost` reached.
  TurnCost,
  /// The session's cost limit reached.
  Cost,
}

/// What one ask came to.
struct Asked {
  end: Result<End>,
  total: Option<Turn>,
  added: bool,
  /// It stopped at a limit and the answer is the model's summary.
  summarized: bool,
}

/// Why a question reached a limit of `[agent]`.
enum Pause {
  Rounds,
  Loop(Repeat),
  Cost,
}

impl Pause {
  fn end(&self) -> End {
    match self {
      Pause::Rounds => End::Rounds,
      Pause::Loop(_) => End::Loop,
      Pause::Cost => End::TurnCost,
    }
  }

  fn reason(&self) -> p::ContinueReason {
    match self {
      Pause::Rounds => p::ContinueReason::Rounds,
      Pause::Loop(_) => p::ContinueReason::Loop,
      Pause::Cost => p::ContinueReason::Cost,
    }
  }
}

/// In `yolo` mode a question goes on by itself at `[agent] max_rounds`
/// and asks only at this many times that (1000 rounds by default): the
/// round limit is a safety net for the cost, and the cost limit
/// (`max_turn_cost`) asks in every mode.
pub const YOLO_ROUNDS: usize = 5;

/// The rounds at which a question in `yolo` mode asks next, from
/// `rounds` on; `None` without a round limit.
fn yolo_cap(limits: &Limits, rounds: usize) -> Option<usize> {
  limits
    .max_rounds
    .map(|n| rounds.saturating_add(n.saturating_mul(YOLO_ROUNDS)))
}

/// What happens at a limit.
enum Go {
  /// The user said to go on.
  On,
  /// The model sums up, then the turn ends this way.
  Wrap(End),
  /// The turn ends this way at once.
  Stop(End),
}

/// A question that stopped at a limit, while the model sums up.
struct Wrap {
  end: End,
  /// The model called tools instead of answering: asked again without.
  no_tools: bool,
}

/// `1 round`, `200 rounds`.
fn rounds_text(n: usize) -> String {
  if n == 1 {
    "1 round".to_string()
  } else {
    format!("{n} rounds")
  }
}

/// What a call gets when the model was asked to sum up instead.
const NOT_RUN_WRAP: &str = "Not run: chook stopped the tool calls of this \
  question. Do not call tools; answer with a summary of what you found so \
  far.";

/// The session, owned by the engine's task.
struct State {
  session: Session,
  conv: Conversation,
  store: Option<Store>,
  /// Writes the conversation in the background (see `store::Saver`).
  saver: Option<crate::store::Saver>,
  save_warned: bool,
  /// Spend and budget of the key: the spend the provider reported at the
  /// start of the last turn, with what the turn cost since.
  budget: Budget,
  /// Tokens and time of the last complete answer.
  last: Option<p::Usage>,
  /// The running turn's requests so far (see [`Status::turn`]).
  turn: Option<p::Usage>,
  /// The provider's count of the last request's prompt, with chook's
  /// estimate of it, to scale later estimates.
  reported: Option<ctx::Reported>,
  /// The archive of the current conversation (its id), once opened.
  archive: Option<(String, Arc<Archive>)>,
  /// The archive could not be opened (said once).
  archive_warned: bool,
  /// The conversation could not be put into the history (said once).
  history_warned: bool,
  /// Messages at the last automatic compaction: none again until the
  /// conversation grew.
  compacted_at: Option<usize>,
  /// Keeps what the files were before each change (see
  /// [`crate::checkpoints`]); none without a data folder or file tools.
  checkpoints: Option<Arc<crate::checkpoints::Recorder>>,
  /// What `SessionStart` hooks added, for the next question.
  pending_context: Option<String>,
  /// Most rounds per question, when set for the session (`--max-turns`).
  max_rounds: Option<usize>,
  /// A limit of `[agent]` ends a question at once (see [`Opening`]).
  hard_limits: bool,
  /// The session's cost limit in dollars.
  max_cost: Option<f64>,
  /// What the session's requests cost, as the provider says or as the
  /// model's price makes it, for the cost limit.
  spent: f64,
  /// The provider refused a request whose only tool was `chook_help`
  /// (a model without tools, in chat mode): it is not offered again.
  help_refused: bool,
  /// Calls whose arguments' format was repaired (see
  /// [`crate::arguments`]).
  argument_repairs: u64,
  /// The user switched the provider (`provider/set`): a restart keeps
  /// it (see `engine/provider.rs`).
  provider_switched: bool,
  /// The user picked the effort level in use (or it came with the model
  /// they chose last): their choice of a model keeps it (see
  /// [`crate::choice`]).
  effort_chosen: bool,
  shared: Arc<Shared>,
}

/// What loading the first conversation gives: the conversation, the
/// store, and the notes for the start.
type Loaded = (Conversation, Option<Store>, Vec<String>);

impl State {
  /// Loads the conversation to start with. Returns it with the notes for
  /// the start of the session (agent mode, the recap of a continued
  /// conversation).
  fn load(session: &mut Session, opening: &Opening) -> Result<Loaded> {
    let store = Store::open();
    let one_shot = opening.one_shot;
    let mut intro = Vec::new();
    if let Some(agent) = &session.agent {
      // A one-shot answer gets a word only when something is unusual,
      // and none with -q; the chat shows the whole line, and so does a
      // helper, whose log keeps it.
      let memory = agent.memory.as_ref();
      if !one_shot || helpers::is_helper() {
        intro.push(agent.status());
        intro.extend(agent.folder_notes.iter().cloned());
        intro.extend(agent.broad_root_note());
        intro.extend(memory.and_then(|m| m.note()));
        intro.extend(agent.mcp.iter().flat_map(|m| m.startup_notes()));
        intro.extend(agent.hooks.iter().flat_map(|h| h.startup_note()));
      } else if !opening.quiet {
        intro.extend(agent.notable_status());
        intro.extend(agent.folder_notes.iter().cloned());
        intro.extend(agent.mcp.iter().flat_map(|m| m.startup_notes()));
        intro.extend(agent.hooks.iter().flat_map(|h| h.startup_note()));
        intro.extend(
          memory
            .and_then(|m| m.off_reason())
            .filter(|why| why.starts_with("cannot open"))
            .map(|why| format!("memory off: {why}")),
        );
      }
    }
    // Why the provider or model is not the one chosen last.
    if !(one_shot && opening.quiet) {
      intro.extend(session.chosen.notes.iter().cloned());
    }
    let loaded = match &opening.start {
      Start::New => None,
      Start::Pick if one_shot => bail!(
        "--resume without an ID opens a list; for a single question give \
         the ID: chook --resume ID \"question\" (chook --resume | cat \
         lists the IDs)"
      ),
      Start::Pick => None,
      Start::Last => {
        let last = match &store {
          Some(store) => store.load_last()?,
          None => None,
        };
        if last.is_none() {
          if one_shot {
            bail!("there is no saved conversation to continue");
          }
          intro.push("no saved conversation yet; starting a new one".into());
        }
        last
      }
      Start::Id(id) => match &store {
        Some(store) => Some(store.load(id)?),
        None => bail!("this system has no data folder for conversations"),
      },
    };
    let conv = match loaded {
      Some(mut conv) => {
        intro.extend(adopt(session, &mut conv));
        if !one_shot {
          session.fit_effort();
          intro.extend(recap(&conv, &session.model));
        }
        conv
      }
      None => fresh_conversation(session),
    };
    Ok((conv, store, intro))
  }

  fn notice(&self, kind: NoticeKind, text: impl Into<String>) {
    self.shared.sink.notice(kind, text);
  }

  /// The status as the protocol shows it.
  fn status(&self) -> Status {
    // A name given during a turn shows before it is in the conversation.
    let renamed = self.shared.rename.lock().expect("rename").clone();
    let title = renamed.or_else(|| self.conv.title.clone());
    let mode = match &self.session.agent {
      None => Mode::Chat,
      Some(a) => a.mode(),
    };
    Status {
      model: self.session.model.clone(),
      effort: self.session.effort.map(Into::into),
      effort_wanted: self.session.effort_wanted.map(Into::into),
      provider: self.session.provider.name.clone(),
      mode: mode.into(),
      tools: self.session.agent.is_some(),
      busy: self.shared.busy.load(Ordering::SeqCst),
      helpers: self
        .shared
        .helpers
        .as_ref()
        .map(|h| h.busy())
        .unwrap_or_default(),
      budget: p::Budget {
        spend: self.budget.spend,
        max: self.budget.max,
      },
      session_cost: self.own_cost(),
      helpers_cost: self.shared.helpers_cost(),
      last: self.last.clone(),
      turn: self.turn.clone(),
      conversation: self.conv.id.clone(),
      title,
      memory: self.shared.memory.as_ref().map(|m| p::MemoryStatus {
        enabled: m.is_on(),
        facts: m.facts_loaded() as u64,
        instructions: match &self.shared.instructions {
          Some(editor) => editor.live.shown(),
          None => m.instruction_files.clone(),
        },
        off: m.off_reason(),
      }),
      context: Some(self.context_status()),
      project: self
        .session
        .agent
        .as_ref()
        .and_then(|a| a.folders.project.clone()),
      folders: self
        .session
        .agent
        .as_ref()
        .map(|a| folder_infos(&a.folders))
        .unwrap_or_default(),
      tasks: self.conv.tasks.clone(),
      orchestrate: self
        .session
        .agent
        .as_ref()
        .filter(|a| a.helpers.is_ok())
        .map(|a| a.orchestrate()),
      sandbox: self
        .session
        .agent
        .as_ref()
        .map(|a| Box::new(sandbox_status(a))),
      workspaces: self.shared.helpers.as_ref().and_then(|h| {
        h.usage_now().map(|all| Box::new(workspace_usage(h, &all)))
      }),
      argument_repairs: self.argument_repairs,
    }
  }

  /// Reports the task list (after `update_tasks` or another
  /// conversation).
  fn tasks_changed(&self) {
    self.shared.sink.emit(Event::TasksUpdated {
      tasks: self.conv.tasks.clone(),
    });
    self.publish_status();
  }

  /// The meter of the status line.
  fn context_status(&self) -> p::ContextStatus {
    let s = ctx::settings();
    let (used, reported) = self.context_used();
    p::ContextStatus {
      window: self.window(),
      used,
      reported,
      auto_compact: s.auto_compact,
      threshold: s.threshold,
      compactions: self.conv.compactions.len() as u32,
    }
  }

  /// The model's context window, when chook knows it.
  fn window(&self) -> Option<u64> {
    crate::models::info(&self.session.model).context
  }

  /// The tools of the next request: the agent's, and once the
  /// conversation was compacted, the ones that look back into it; and in
  /// every mode, the plain chat too, `chook_help` (see
  /// [`Self::help_offered`]).
  fn tools_now(&self) -> Option<serde_json::Value> {
    let mut tools = self.agent_tools();
    if self.help_offered() {
      let list = tools.get_or_insert_with(|| serde_json::json!([]));
      if let serde_json::Value::Array(list) = list {
        list.push(crate::help::tool::definition());
      }
    }
    tools
  }

  /// The agent's tools (none without file tools, and in chat mode).
  fn agent_tools(&self) -> Option<serde_json::Value> {
    let agent = self.session.agent.as_ref()?;
    let mut tools = agent.tools()?;
    let compacted = !self.conv.compactions.is_empty();
    if let serde_json::Value::Array(list) = &mut tools {
      if self.shared.history.is_some() {
        list.extend(ctx::tools::history_definitions(compacted));
      } else if compacted {
        list.extend(ctx::tools::definitions());
      }
    }
    // The provider's own web search (see crate::web::native).
    if self.session.provider.protocol == config::Protocol::Anthropic
      && let Some(search) = agent.native_search_tool()
      && let serde_json::Value::Array(list) = &mut tools
    {
      list.push(search);
    }
    Some(tools)
  }

  /// Whether the model gets `chook_help`: in every session but a
  /// helper's (they work on a task the orchestrator gave them), unless
  /// the provider refused it (see `help_refused`); not while `/init`
  /// writes CHOOK.md with its few tools.
  fn help_offered(&self) -> bool {
    !helpers::is_helper()
      && !self.help_refused
      && self.session.agent.as_ref().is_none_or(|a| a.init.is_none())
  }

  /// Whether the agent offers its tools now (not without file tools,
  /// not in chat mode).
  fn agent_offers_tools(&self) -> bool {
    self
      .session
      .agent
      .as_ref()
      .is_some_and(|a| a.mode() != Mode::Chat)
  }

  /// What `chook_help` tells of this session (never a secret: the
  /// provider by its name, not its address).
  fn help_session(&self) -> crate::help::install::Session {
    let agent = self.session.agent.as_ref();
    crate::help::install::Session {
      provider: self.session.provider.name.clone(),
      model: self.session.model.clone(),
      mode: agent.map(|a| a.mode().name().to_string()),
      project: agent.and_then(|a| a.folders.project.clone()),
      folders: agent.map(|a| a.folders.list.clone()).unwrap_or_default(),
      sandbox: agent.map(|a| a.lock.describe()),
    }
  }

  /// Runs the `chook_help` calls, each with its line: their results by
  /// call id. Meaning search only with a local model that is loaded
  /// already (the memory's or the documents'); never a download.
  fn run_help_calls(
    &self,
    calls: &[crate::client::ToolCall],
  ) -> Vec<(String, String)> {
    if calls.is_empty() {
      return Vec::new();
    }
    let session = self.help_session();
    let embedder = self
      .shared
      .memory
      .as_ref()
      .and_then(|m| m.local_embedder())
      .or_else(|| {
        self
          .session
          .agent
          .as_ref()
          .and_then(|a| a.documents_on())
          .and_then(|d| d.embedder())
      })
      .filter(|e| e.ready());
    calls
      .iter()
      .map(|c| {
        let task = crate::events::Task::start(
          &self.shared.sink,
          &c.name,
          "looking in chook's documentation",
        );
        let done = crate::help::tool::run(
          &c.arguments,
          Some(&session),
          embedder.as_deref(),
        );
        task.finish(
          if done.failed {
            p::Outcome::Failed
          } else {
            p::Outcome::Done
          },
          Some(&done.title),
          Some(&done.detail),
        );
        (c.id.clone(), done.result)
      })
      .collect()
  }

  /// Repairs the format of the calls' arguments against their tools'
  /// schemas, and refuses the calls that cannot run as they are, with the
  /// tool's parameters and an example in `invalid` (see
  /// [`crate::arguments`]). The repaired arguments go into the
  /// conversation, so the model sees its calls in the right format.
  /// Repairs are counted, written to the trace file (`CHOOK_TRACE`), and
  /// said in one dim line per question (`noted`).
  fn prepare_calls(
    &mut self,
    calls: &mut [crate::client::ToolCall],
    invalid: &mut Vec<(String, String)>,
    noted: &mut bool,
  ) {
    let Some(serde_json::Value::Array(tools)) = self.tools_now() else {
      return;
    };
    let schemas: Vec<(String, serde_json::Value)> = tools
      .iter()
      .filter_map(|t| {
        let f = &t["function"];
        Some((f["name"].as_str()?.to_string(), f["parameters"].clone()))
      })
      .collect();
    let mut repaired: Vec<String> = Vec::new();
    for call in calls.iter_mut() {
      if invalid.iter().any(|(id, _)| *id == call.id) {
        continue;
      }
      let Some((_, schema)) = schemas.iter().find(|(n, _)| *n == call.name)
      else {
        continue;
      };
      if let Some((text, fixes)) =
        crate::arguments::repair_text(&call.arguments, schema)
      {
        crate::trace::event(|| {
          format!(
            "arguments of {} repaired ({}): {} -> {}",
            call.name,
            fixes.join("; "),
            call.arguments,
            text
          )
        });
        call.arguments = text;
        self.argument_repairs += 1;
        if !repaired.contains(&call.name) {
          repaired.push(call.name.clone());
        }
      }
      let args = serde_json::from_str::<serde_json::Value>(&call.arguments);
      let refusal = match &args {
        Ok(v) => crate::arguments::refusal(&call.name, v, schema, &schemas),
        // Not JSON at all: the tool says so, as it always did.
        Err(_) => None,
      };
      if let Some(error) = refusal {
        invalid.push((call.id.clone(), error));
      }
    }
    if !repaired.is_empty() && !*noted {
      *noted = true;
      self.notice(
        NoticeKind::Note,
        format!("{}: fixed the arguments' format", repaired.join(", ")),
      );
    }
  }

  /// chook's estimate of the next request: (the system prompt and the
  /// tools, everything).
  fn estimate(&self) -> (u64, u64) {
    let tools = self.tools_now();
    let system = self.system_text(tools.is_some());
    live::estimate_of(
      &self.session.model,
      tools.as_ref(),
      system.as_deref(),
      &self.conv,
    )
  }

  /// Tokens the next request takes, and whether that rests on the
  /// provider's count.
  fn context_used(&self) -> (u64, bool) {
    let n = self.conv.compactions.len();
    let (_, estimate) = self.estimate();
    live::used_of(estimate, self.reported.as_ref(), n)
  }

  /// The system prompt of the next request: the agent's instructions (or
  /// only the instruction files without tools) in front of the user's.
  fn system_text(&self, with_tools: bool) -> Option<String> {
    live::system_text_of(self.front(with_tools), self.conv.system.as_ref())
  }

  /// What goes in front of the conversation's system prompt: the agent's
  /// instructions with tools, the instruction files without.
  fn front(&self, with_tools: bool) -> Option<String> {
    let base = self.session.agent.as_ref().and_then(|a| {
      if with_tools && self.agent_offers_tools() {
        Some(a.system_prompt())
      } else {
        a.instructions_prompt()
      }
    });
    if !(with_tools && self.help_offered()) {
      return base;
    }
    let help = crate::help::tool::PROMPT;
    Some(match base {
      Some(text) => format!("{text}\n\n{help}"),
      None => help.to_string(),
    })
  }

  /// What the context report needs besides the conversation.
  fn context_inputs(&self) -> live::ContextInputs {
    let tools = self.tools_now();
    let (instructions, memory) = match &self.session.agent {
      Some(a) if tools.is_some() => a.prompt_parts(),
      Some(a) => (a.instructions_prompt(), None),
      None => (None, None),
    };
    live::ContextInputs {
      model: self.session.model.clone(),
      front: self.front(tools.is_some()),
      tools,
      instructions,
      memory,
      reported: self.reported,
    }
  }

  /// Puts a name given during a long job into the conversation; true
  /// when there was one.
  fn take_rename(&mut self) -> bool {
    let Some(name) = self.shared.rename.lock().expect("rename").take() else {
      return false;
    };
    self.conv.title = Some(name);
    true
  }

  /// Publishes what reads see while a long job holds the session's task
  /// (see [`live`]); a name given meanwhile goes in (and is saved) first.
  fn publish_live(&mut self) {
    if self.take_rename() && !self.conv.messages.is_empty() {
      // Publishes once saved.
      self.save();
      return;
    }
    let archive = match (&self.archive, &self.conv.id) {
      (Some((open, a)), Some(id)) if open == id => Some(Arc::clone(a)),
      _ => None,
    };
    let live = Live {
      conv: self.conv.clone(),
      context: self.context_inputs(),
      archive,
      checkpoints_unavailable: self.checkpoints_unavailable(),
    };
    *self.shared.live.lock().expect("live") = Arc::new(live);
  }

  /// The archive of the current conversation, opened on first use; None
  /// before the conversation was saved, or when it cannot be opened.
  fn open_archive(&mut self) -> Option<Arc<Archive>> {
    let id = self.conv.id.clone()?;
    if let Some((open, a)) = &self.archive
      && *open == id
    {
      return Some(Arc::clone(a));
    }
    let dir = archive::dir_for(self.store.as_ref()?.root(), &id);
    let embedder = self.shared.memory.as_ref().and_then(|m| m.local_embedder());
    match Archive::open(&dir, embedder) {
      Ok(a) => {
        let a = Arc::new(a);
        self.archive = Some((id, Arc::clone(&a)));
        Some(a)
      }
      Err(e) => {
        if !self.archive_warned {
          self.archive_warned = true;
          self.notice(
            NoticeKind::Warning,
            format!(
              "the conversation's archive cannot be opened, so what is \
               summarized cannot be looked up: {e:#}"
            ),
          );
        }
        None
      }
    }
  }

  /// Compacts the conversation for `reason`; None when there was nothing
  /// to do.
  async fn run_compaction(
    &mut self,
    reason: CompactReason,
    focus: Option<String>,
  ) -> Result<Option<p::Compacted>> {
    let s = ctx::settings();
    // The archive is named after the saved conversation.
    if self.conv.id.is_none() && !self.conv.messages.is_empty() {
      self.save();
    }
    if s.compact_model.is_none() {
      self.need_model().await?;
    }
    let archive = self.open_archive();
    self.wait_for_memory();
    let (fixed, _) = self.estimate();
    let model = self.session.model.clone();
    let summarizer = s.compact_model.clone().unwrap_or_else(|| model.clone());
    let sink = self.shared.sink.clone();
    let started = move || {
      sink.emit(Event::CompactionStarted {
        reason: reason.into(),
      })
    };
    // Each summary request is counted as it ends; the window is as full
    // as before until the compaction is done.
    let shared = Arc::clone(&self.shared);
    let (context, turn) = (self.context_status(), self.turn.clone());
    let budget = p::Budget {
      spend: self.budget.spend,
      max: self.budget.max,
    };
    let counted = move |request: &Turn| {
      if let Some(c) = request.cost {
        shared.costs.lock().expect("costs").add(c);
      }
      let (own, helpers) = shared.costs.lock().expect("costs").totals();
      shared
        .sink
        .emit(Event::UsageUpdated(Box::new(p::UsageUpdate {
          source: p::UsageSource::Compaction,
          request: request.usage(),
          turn: turn.clone(),
          session_cost: own,
          helpers_cost: helpers,
          context: context.clone(),
          budget: budget.clone(),
        })));
      shared.publish_costs();
    };
    let job = compact::Job {
      reason,
      focus,
      settings: &s,
      model: &model,
      summarizer: &summarizer,
      window: self.window(),
      fixed,
      archive: archive.as_deref(),
      scale: self
        .reported
        .as_ref()
        .filter(|r| r.compactions == self.conv.compactions.len())
        .map(|r| r.ratio())
        .unwrap_or(1.0),
      started: &started,
      counted: Some(&counted),
    };
    let interrupt = Arc::clone(&self.shared.interrupt);
    let outcome =
      compact::compact(&job, &mut self.conv, &self.session.client, &interrupt)
        .await?;
    let Some(o) = outcome else {
      return Ok(None);
    };
    self.reported = None;
    self.save();
    self.history_index(false);
    let done = crate::proto::compacted(&o);
    self.shared.sink.emit(Event::ContextCompacted(done.clone()));
    if let Some(note) = &o.note {
      self.notice(NoticeKind::Warning, note.clone());
    }
    self.publish_status();
    Ok(Some(done))
  }

  /// `/compact`.
  async fn compact_now(
    &mut self,
    focus: Option<String>,
  ) -> Result<p::Compacted> {
    self.shared.busy.store(true, Ordering::SeqCst);
    self.shared.interrupt.reset();
    self.publish_status();
    let r = self.run_compaction(CompactReason::Manual, focus).await;
    self.shared.busy.store(false, Ordering::SeqCst);
    self.publish_status();
    match r? {
      Some(done) => Ok(done),
      None => bail!(
        "nothing to compact yet: the conversation has no earlier questions \
         to summarize and no large outputs to cut down"
      ),
    }
  }

  /// Compacts when the next request would fill the window past the
  /// threshold.
  async fn auto_compact(&mut self) -> Result<()> {
    let s = ctx::settings();
    let Some(window) = self.window().filter(|_| s.auto_compact) else {
      return Ok(());
    };
    let (used, _) = self.context_used();
    let len = self.conv.messages.len();
    if (used as f64) < window as f64 * s.threshold
      || self.compacted_at == Some(len)
    {
      return Ok(());
    }
    self.compacted_at = Some(len);
    match self.run_compaction(CompactReason::Auto, None).await {
      Ok(_) => Ok(()),
      Err(e) if e.to_string() == "stopped" => Err(e),
      Err(e) => {
        self.notice(
          NoticeKind::Warning,
          format!("compacting the conversation failed: {e:#}"),
        );
        Ok(())
      }
    }
  }

  /// Passages of the archive for a new question (automatic recall).
  fn recall_for(&mut self, question: &str) -> Option<crate::store::Recall> {
    let s = ctx::settings();
    if !s.auto_recall {
      return None;
    }
    let from_archive = match self.conv.compaction() {
      Some(_) => self
        .open_archive()
        .and_then(|a| ctx::tools::recall(question, &self.conv, &a, &s)),
      None => None,
    };
    let from_history = match &self.shared.history {
      Some(h) if s.history_recall => {
        let used = from_archive.as_ref().map_or(0, |r| r.passages);
        let tokens = from_archive
          .as_ref()
          .map_or(0, |r| ctx::estimate_text(&r.text));
        ctx::tools::recall_history(
          question,
          &self.conv,
          h,
          s.recall_passages.saturating_sub(used),
          s.recall_budget.saturating_sub(tokens),
        )
      }
      _ => None,
    };
    ctx::tools::merge(from_archive, from_history)
  }

  /// The earlier conversations a recall took passages from, for the
  /// event.
  fn recalled_conversations(
    &self,
    r: &crate::store::Recall,
  ) -> Vec<p::RecalledConversation> {
    let Some(h) = &self.shared.history else {
      return Vec::new();
    };
    let known = h.conversations();
    let mut out: Vec<p::RecalledConversation> = Vec::new();
    for at in &r.history {
      let Some((id, n)) = at.rsplit_once('#') else {
        continue;
      };
      let n = n.parse().unwrap_or(0);
      match out.iter_mut().find(|c| c.id == id) {
        Some(c) => c.messages.push(n),
        None => out.push(p::RecalledConversation {
          id: id.to_string(),
          title: known
            .iter()
            .find(|(_, c)| c.id == id)
            .map(|(_, c)| c.title.clone())
            .unwrap_or_default(),
          messages: vec![n],
        }),
      }
    }
    out
  }

  /// `/context`: what fills the window, part by part.
  fn context_report(&mut self) -> p::ContextReport {
    let inputs = self.context_inputs();
    let archive = if self.conv.compaction().is_some() {
      self.open_archive()
    } else {
      None
    };
    live::report_of(
      &inputs,
      &self.conv,
      archive.as_ref(),
      self.shared.history.as_deref(),
    )
  }

  /// Stores the status for [`Engine::status`] and reports a change.
  fn publish_status(&self) {
    if let Some(status) = self.store_status() {
      self
        .shared
        .sink
        .emit(Event::StatusChanged(Box::new(status)));
    }
  }

  /// Stores the status for [`Engine::status`]; the new one when that
  /// changed it, to be reported.
  fn store_status(&self) -> Option<Status> {
    self.shared.native_pdf.store(
      self.session.provider.protocol == config::Protocol::Anthropic,
      Ordering::SeqCst,
    );
    let indexing = self
      .session
      .agent
      .as_ref()
      .is_some_and(|a| a.documents_on().is_some());
    self.shared.indexing.store(indexing, Ordering::SeqCst);
    if let Some(agent) = &self.session.agent {
      *self.shared.summary.lock().expect("summary") = agent.summary();
    }
    let mut status = self.status();
    let changed = {
      let mut stored = self.shared.status.lock().expect("status");
      // The helpers' relay may have moved their cost on meanwhile; read
      // under the lock, the newest one is stored last.
      status.helpers_cost = self.shared.helpers_cost();
      let changed = *stored != status;
      *stored = status.clone();
      changed
    };
    changed.then_some(status)
  }

  /// What the session's own requests cost so far.
  fn own_cost(&self) -> Option<f64> {
    self.shared.costs.lock().expect("costs").own
  }

  /// Adds dollars to what the session's own requests cost.
  fn add_cost(&self, cost: Option<f64>) {
    if let Some(c) = cost {
      self.shared.costs.lock().expect("costs").add(c);
    }
  }

  /// Counts a request that ended: its cost goes to the session's, the
  /// running turn (`turn`, its requests so far) and the key's budget
  /// move on, and the clients hear of it at once (`usage_updated`, then
  /// the status), not only when the turn is over.
  fn count_request(
    &mut self,
    source: p::UsageSource,
    request: &Turn,
    turn: Option<&Turn>,
  ) {
    self.add_cost(request.cost);
    self.add_cost(self.take_embedding_cost());
    if let Some(t) = turn {
      self.turn = Some(t.usage());
      if let (Some(spend), Some(max)) = (t.budget.spend, t.budget.max) {
        self.budget = Budget {
          spend: Some(spend + t.cost.unwrap_or(0.0)),
          max: Some(max),
        };
      }
    }
    self.emit_usage(source, request.usage());
    self.publish_status();
  }

  /// Reports what the session used so far, after `request`.
  fn emit_usage(&self, source: p::UsageSource, request: p::Usage) {
    let update = p::UsageUpdate {
      source,
      request,
      turn: self.turn.clone(),
      session_cost: self.own_cost(),
      helpers_cost: self.shared.helpers_cost(),
      context: self.context_status(),
      budget: p::Budget {
        spend: self.budget.spend,
        max: self.budget.max,
      },
    };
    self.shared.sink.emit(Event::UsageUpdated(Box::new(update)));
  }

  /// What embeddings a provider computed for meaning search (opt-in)
  /// cost since the last look, when it says.
  fn take_embedding_cost(&self) -> Option<f64> {
    self
      .shared
      .memory
      .as_ref()
      .and_then(|m| m.take_embedding_usage().cost)
  }

  /// Notes the last complete answer for the status, at the end of a
  /// turn; its requests were counted as they ended
  /// ([`State::count_request`]).
  fn account(&mut self, total: &Turn) {
    // Embeddings a provider computed for meaning search (opt-in) count
    // towards the session's cost when it says what they cost.
    if let Some(cost) = self.take_embedding_cost() {
      self.add_cost(Some(cost));
      if let Some(spend) = &mut self.budget.spend {
        *spend += cost;
      }
    }
    if !total.interrupted {
      self.last = Some(total.usage());
    }
  }

  /// Tells the helpers which conversation they come from, and the
  /// documents which conversation they belong to.
  fn note_session(&self) {
    if let Some(h) = &self.shared.helpers {
      h.set_session(self.conv.id.clone());
    }
    if let Some(d) = &self.shared.documents {
      d.set_conversation(self.conv.id.clone());
    }
  }

  fn save(&mut self) {
    self.take_rename();
    if let Some(saver) = &mut self.saver {
      // What the session uses now, together.
      self.conv.provider = self.session.provider.name.clone();
      self.conv.model = self.session.model.clone();
      let saved = saver.save(&mut self.conv);
      if let Some(rec) = &self.checkpoints {
        rec.set_conversation(self.conv.id.as_deref());
      }
      if let Err(e) = saved
        && !self.save_warned
      {
        self.shared.sink.notice(
          NoticeKind::Warning,
          format!("cannot save the conversation: {e:#}"),
        );
        self.save_warned = true;
      }
    }
    // Reads during the turn see each step.
    self.publish_live();
  }

  /// The request for the next round: with tools, the agent's instructions
  /// go in front of the system prompt; without, earlier tool calls are sent
  /// as plain text.
  fn request(&self, with_tools: bool) -> Vec<Message> {
    // The instruction files apply in chat mode too.
    live::request_of(&self.conv, with_tools, self.front(with_tools).as_deref())
  }

  /// One turn: a new question (`Some`) or a retry of the last one;
  /// `custom`: the custom command it comes from, whose tools, model and
  /// effort hold for this turn.
  async fn turn(
    &mut self,
    question: Option<(String, Vec<crate::attach::Attachment>)>,
    custom: Option<crate::custom_commands::Expanded>,
  ) {
    self.shared.busy.store(true, Ordering::SeqCst);
    self.shared.stopping.store(false, Ordering::SeqCst);
    self.shared.interrupt.reset();
    // A stop of everything held only until the user's next message.
    if let Some(h) = &self.shared.helpers {
      h.resume_work();
    }
    // Instruction files written since the last turn apply from now on.
    if let Some(editor) = &self.shared.instructions {
      editor.live.begin_turn();
    }
    let saved = custom.as_ref().map(|c| self.enter_command(c));
    self.turn = None;
    self.publish_status();
    self.publish_live();
    let summary = match question {
      Some((text, files)) => {
        self.ask_question(text, files, custom.is_some()).await
      }
      None => {
        if let Some(a) = self.session.agent.as_mut() {
          a.new_turn();
        }
        self.retry().await
      }
    };
    self.end_checkpoint_turn();
    if let Some(saved) = saved {
      self.leave_command(saved);
    }
    self.stop_hooks(&summary);
    // Finished helpers that hold nothing unmerged leave no workspace.
    self.sweep_helpers(crate::hygiene::Scope::Session);
    // `q` at an approval stops the work: what waited for it goes back to
    // the client, as with a cancel.
    if summary.outcome == TurnOutcome::Quit {
      withdraw_all(&self.shared, "the turn was stopped");
    }
    self.shared.busy.store(false, Ordering::SeqCst);
    self.shared.turns.fetch_sub(1, Ordering::SeqCst);
    self.turn = None;
    // A `status` asked on `turn_finished` sees the turn's end (the
    // conversation's id, the last answer's usage); the change is
    // reported after it.
    let status = self.store_status();
    self.shared.sink.emit(Event::TurnFinished(summary));
    if let Some(status) = status {
      self
        .shared
        .sink
        .emit(Event::StatusChanged(Box::new(status)));
    }
  }

  /// The job behind each queued message: once the turn it waited for is
  /// over, whatever still waits starts a turn of its own (all of it
  /// together). Nothing when it went into that turn already.
  async fn run_queued(&mut self) {
    let items: Vec<Queued> = {
      let mut steering = self.shared.steering.lock().expect("steering");
      if steering.items.is_empty() {
        return;
      }
      // Counted before the queue is empty, so that a message sent now
      // waits for this turn too.
      self.shared.turns.fetch_add(1, Ordering::SeqCst);
      steering.items.drain(..).collect()
    };
    let (ids, text, files) = join_queued(items);
    self.shared.sink.emit(Event::MessageInjected {
      ids,
      text: text.clone(),
      step: 0,
      new_turn: true,
    });
    self.turn(Some((text, files)), None).await;
  }

  /// The safe point of a turn, after the `step`-th round of tool calls:
  /// messages the user sent meanwhile go into the conversation here,
  /// between the round's results and the next request. Nothing after a
  /// cancel; they start the next turn then, unless taken back.
  fn inject_queued(&mut self, step: usize) {
    if self.shared.stopping.load(Ordering::SeqCst) {
      return;
    }
    let items: Vec<Queued> = {
      let mut steering = self.shared.steering.lock().expect("steering");
      steering.items.drain(..).collect()
    };
    if items.is_empty() {
      return;
    }
    let texts: Vec<(u64, String)> =
      items.iter().map(|q| (q.id, q.text.clone())).collect();
    let (ids, text, files) = join_queued(items);
    let context = match self.prompt_hooks(&text, files.len()) {
      Ok(context) => context,
      Err((name, why)) => {
        let reason = format!("the hook `{name}` refused it: {why}");
        self.notice(
          NoticeKind::Warning,
          format!("the message you added was not sent: {reason}"),
        );
        for (id, text) in texts {
          self.shared.sink.emit(Event::QueuedMessageWithdrawn {
            id,
            text,
            reason: Some(reason.clone()),
          });
        }
        return;
      }
    };
    let files = self.prepare_files(files);
    let infos = self.attachment_infos(&files);
    let mut entry = Entry::user_with(text.clone(), files);
    entry.context = context;
    entry.steered = true;
    self.conv.messages.push(entry);
    self.shared.sink.emit(Event::MessageInjected {
      ids,
      text: text.clone(),
      step: step as u32,
      new_turn: false,
    });
    self.shared.sink.emit(Event::UserMessage {
      text,
      attachments: infos,
    });
    self.save();
  }

  /// Applies a custom command's model, effort and tools for its turn;
  /// returns what to go back to.
  fn enter_command(
    &mut self,
    c: &crate::custom_commands::Expanded,
  ) -> (String, Option<Effort>, Option<Effort>) {
    let saved = (
      self.session.model.clone(),
      self.session.effort,
      self.session.effort_wanted,
    );
    let mut notes = Vec::new();
    if let Some(m) = &c.model
      && *m != self.session.model
    {
      self.session.model = m.clone();
      notes.push(format!("model {m}"));
    }
    if let Some(e) = c.effort {
      self.session.effort = Some(e);
      self.session.effort_wanted = Some(e);
    }
    if c.model.is_some() || c.effort.is_some() {
      self.session.fit_effort();
      if let Some(e) = self.session.effort.filter(|_| c.effort.is_some()) {
        notes.push(format!("effort {e}"));
      }
    }
    if let Some(limit) = &c.limit {
      if let Some(agent) = &mut self.session.agent {
        agent.set_limit(Some((c.name.clone(), limit.clone())));
      }
      notes.push(format!("tools {}", limit.shown.join(", ")));
      if !limit.unknown.is_empty() {
        self.notice(
          NoticeKind::Warning,
          format!(
            "/{}: chook has no tool for {} (left out)",
            c.name,
            limit.unknown.join(", ")
          ),
        );
      }
    }
    if !notes.is_empty() {
      self.notice(
        NoticeKind::Note,
        format!("/{} for this answer: {}", c.name, notes.join(" · ")),
      );
    }
    saved
  }

  /// Goes back to the model, effort and tools before a custom command.
  fn leave_command(&mut self, saved: (String, Option<Effort>, Option<Effort>)) {
    let (model, effort, wanted) = saved;
    self.session.model = model;
    self.session.effort = effort;
    self.session.effort_wanted = wanted;
    if let Some(agent) = &mut self.session.agent {
      agent.set_limit(None);
    }
  }

  fn hooks(&self) -> Option<Arc<crate::hooks::Hooks>> {
    self.shared.hooks.clone()
  }

  /// Runs the `SessionStart` hooks (`source`: `start`, `new` or `resume`);
  /// what they add goes with the next question.
  fn session_start_hooks(&mut self, source: &str) {
    use crate::hooks::{Event as H, Input};
    let Some(hooks) = self.hooks() else { return };
    hooks.set_session(self.conv.id.clone());
    if !hooks.wants(H::SessionStart) {
      return;
    }
    let mut fields = serde_json::Map::new();
    fields.insert("source".into(), source.into());
    fields.insert("model".into(), self.session.model.clone().into());
    fields.insert("messages".into(), (self.conv.messages.len() as u64).into());
    let fired = hooks.fire(
      H::SessionStart,
      &Input {
        fields,
        ..Input::default()
      },
    );
    self.pending_context = fired.context_block();
  }

  /// Runs the `UserPromptSubmit` hooks: what they add for the model, or
  /// the hook that refused the question and why. The context of
  /// `SessionStart` hooks comes along.
  fn prompt_hooks(
    &mut self,
    text: &str,
    files: usize,
  ) -> Result<Option<String>, (String, String)> {
    use crate::hooks::{Event as H, Input};
    let pending = self.pending_context.take();
    let Some(hooks) = self.hooks().filter(|h| h.wants(H::UserPromptSubmit))
    else {
      return Ok(pending);
    };
    hooks.set_session(self.conv.id.clone());
    let mut fields = serde_json::Map::new();
    fields.insert("prompt".into(), text.into());
    fields.insert("attachments".into(), (files as u64).into());
    fields.insert("model".into(), self.session.model.clone().into());
    let fired = hooks.fire(
      H::UserPromptSubmit,
      &Input {
        fields,
        ..Input::default()
      },
    );
    if let Some(deny) = fired.deny {
      self.pending_context = pending;
      return Err(deny);
    }
    let parts: Vec<String> =
      pending.into_iter().chain(fired.context_block()).collect();
    Ok((!parts.is_empty()).then(|| parts.join("\n\n")))
  }

  /// Runs the `Stop` hooks after a turn.
  fn stop_hooks(&self, summary: &TurnSummary) {
    use crate::hooks::{Event as H, Input};
    let Some(hooks) = self.hooks().filter(|h| h.wants(H::Stop)) else {
      return;
    };
    hooks.set_session(self.conv.id.clone());
    let answer = self
      .conv
      .messages
      .last()
      .filter(|e| e.role == "assistant")
      .map(|e| crate::hooks::result_for_input(&e.content))
      .unwrap_or_default();
    let mut fields = serde_json::Map::new();
    let outcome = serde_json::to_value(summary.outcome).unwrap_or_default();
    fields.insert("outcome".into(), outcome);
    fields.insert("answer".into(), answer.into());
    fields.insert("model".into(), summary.model.clone().into());
    if let Some(e) = &summary.error {
      fields.insert("error".into(), e.clone().into());
    }
    hooks.fire(
      H::Stop,
      &Input {
        fields,
        ..Input::default()
      },
    );
  }

  /// Sends the conversation, which ends with a question, and records the
  /// answer. In agent mode this is a loop: as long as the model calls
  /// tools, they run and their results go back to the model. Whatever
  /// happened before a stop or an error stays in the conversation.
  async fn ask(&mut self) -> Asked {
    let start = self.conv.messages.len();
    let mut total: Option<Turn> = None;
    let mut rounds = 0;
    let sink = self.shared.sink.clone();
    let interrupt = Arc::clone(&self.shared.interrupt);
    let mut told_blind = false;
    let mut overflowed = false;
    let limits = self.limits();
    // Where the question pauses next: rounds, dollars of this question.
    let mut next_rounds = limits.max_rounds;
    let mut next_cost = limits.max_turn_cost;
    // Where yolo mode stops going on by itself and asks (see
    // [`YOLO_ROUNDS`]).
    let mut cap = yolo_cap(&limits, 0);
    let spent_before = self.spent;
    let mut guard = LoopGuard::default();
    let mut wrap: Option<Wrap> = None;
    let mut summarized = false;
    // A repair of arguments is said once per question.
    let mut repaired_noted = false;
    // The tools of MCP servers that are still starting.
    if let Some(agent) = &self.session.agent {
      tokio::task::block_in_place(|| agent.wait_for_mcp());
    }
    self.wait_for_memory();
    let end = loop {
      if let Some(max) = self.max_cost
        && rounds == 0
        && self.spent >= max
      {
        self.notice(
          NoticeKind::Warning,
          format!(
            "not asked: this session has cost ${:.4} already, the limit is \
             ${max:.4}",
            self.spent
          ),
        );
        break Ok(End::Cost);
      }
      if !told_blind {
        told_blind = self.tell_if_blind();
      }
      if let Err(e) = self.auto_compact().await {
        break Err(e);
      }
      let tools = match &wrap {
        Some(w) if w.no_tools => None,
        _ => self.tools_now(),
      };
      // Reads during the turn see the conversation as sent.
      self.publish_live();
      let request = self.request(tools.is_some());
      let opts = self.session.request_options();
      let estimated = self.estimate().1;
      let mut turn = match chat::run_turn(
        &self.session,
        &request,
        tools.as_ref(),
        &opts,
        &sink,
        &interrupt,
      )
      .await
      {
        Ok(turn) => turn,
        // Too long for the model: compact once and send it again.
        Err(e) if crate::client::is_overflow(&e) && !overflowed => {
          overflowed = true;
          self.notice(
            NoticeKind::Warning,
            format!(
              "the provider refused the request as too long for {}'s \
               context window; compacting the conversation and sending it \
               again",
              self.session.model
            ),
          );
          match self.run_compaction(CompactReason::Overflow, None).await {
            Ok(Some(_)) => continue,
            Ok(None) => break Err(e),
            Err(again) => break Err(again),
          }
        }
        // A model without tools refuses even chook_help, the only tool of
        // a plain chat: the question goes again without it, and it is not
        // offered again in this session.
        Err(e)
          if !self.help_refused
            && only_help(tools.as_ref())
            && format!("{e:#}").to_lowercase().contains("tool") =>
        {
          self.help_refused = true;
          self.notice(
            NoticeKind::Note,
            format!(
              "{} takes no tools, so it cannot look things up in chook's \
               documentation (chook_help); asking without it",
              self.session.model
            ),
          );
          continue;
        }
        Err(e) => break Err(e),
      };
      overflowed = false;
      self.spent += turn.cost.unwrap_or_else(|| {
        crate::models::info(&self.session.model)
          .price
          .map(|p| {
            p.cost(
              turn.prompt_tokens.unwrap_or(0),
              turn.completion_tokens.unwrap_or(0),
            )
          })
          .unwrap_or(0.0)
      });
      if let Some(prompt) = turn.prompt_tokens.filter(|&n| n > 0) {
        self.reported = Some(ctx::Reported {
          prompt,
          estimated,
          compactions: self.conv.compactions.len(),
        });
      }
      // Some gateways drop streamed tool calls now and then (seen with
      // gpt-oss behind LiteLLM): the stream ends with neither text nor a
      // call. Asking once more without streaming gets the call. (The
      // Claude API ends every stream explicitly, so not there.)
      if tools.is_some()
        && self.session.provider.protocol == config::Protocol::OpenAi
        && !turn.interrupted
        && turn.content.trim().is_empty()
        && turn.tool_calls.is_empty()
      {
        let mut whole = self.session.request_options();
        whole.whole = true;
        let again = chat::run_turn(
          &self.session,
          &request,
          tools.as_ref(),
          &whole,
          &sink,
          &interrupt,
        )
        .await;
        match again {
          Ok(again) => {
            let mut first = std::mem::replace(&mut turn, again);
            first.elapsed = Duration::ZERO;
            match &mut total {
              Some(t) => t.add(&first),
              None => total = Some(first.clone()),
            }
            self.count_request(p::UsageSource::Answer, &first, total.as_ref());
          }
          Err(e) => break Err(e),
        }
      }
      match &mut total {
        Some(t) => t.add(&turn),
        None => total = Some(turn.clone()),
      }
      self.count_request(p::UsageSource::Answer, &turn, total.as_ref());
      if !turn.searches.is_empty()
        && let Some(agent) = &self.session.agent
      {
        agent.record_provider_searches(&turn.searches);
      }
      let model = self.session.model.clone();
      // The provider paused its own tools' work (web search): the answer
      // so far goes back as it is, and the provider goes on.
      if turn.paused && !turn.interrupted && turn.tool_calls.is_empty() {
        let entry = Entry::assistant(turn.content, &model, false)
          .with_blocks(turn.blocks);
        self.conv.messages.push(entry);
        rounds += 1;
        if let Some(w) = &wrap {
          break Ok(w.end);
        }
        if self.max_rounds.is_some_and(|n| rounds >= n) {
          break Ok(End::MaxTurns);
        }
        if next_rounds.is_some_and(|n| rounds >= n) {
          // No tool result to add the request for a summary to.
          match self
            .at_limit(&Pause::Rounds, rounds, 0.0, &limits, &mut cap)
            .await
          {
            Go::On => {
              next_rounds = limits.max_rounds.map(|step| rounds + step);
              continue;
            }
            Go::Wrap(end) | Go::Stop(end) => break Ok(end),
          }
        }
        continue;
      }
      if turn.interrupted || turn.tool_calls.is_empty() {
        if !turn.content.trim().is_empty() || !turn.interrupted {
          let entry = Entry::assistant(turn.content, &model, turn.interrupted)
            .with_blocks(turn.blocks);
          self.conv.messages.push(entry);
        }
        break Ok(match &wrap {
          _ if turn.interrupted => End::Stopped,
          Some(w) => {
            summarized = true;
            w.end
          }
          None => End::Answer,
        });
      }
      let mut calls = turn.tool_calls;
      let mut invalid = turn.invalid;
      self.prepare_calls(&mut calls, &mut invalid, &mut repaired_noted);
      // gpt-oss wants the reasoning behind its calls back while it works.
      let reasoning = if crate::models::is_gpt_oss(&model) {
        turn.reasoning
      } else {
        String::new()
      };
      self.conv.messages.push(
        Entry::tool_calls(turn.content, &model, calls.clone())
          .with_blocks(turn.blocks)
          .with_reasoning(reasoning),
      );
      // Asked to sum up, the model called tools: they do not run, and it
      // is asked once more without them.
      if let Some(w) = &mut wrap {
        for c in &calls {
          self
            .conv
            .messages
            .push(Entry::tool_result(&c.id, NOT_RUN_WRAP).failed(true));
        }
        self.save();
        if w.no_tools {
          break Ok(w.end);
        }
        w.no_tools = true;
        continue;
      }
      // A helper's workspace records the conversation it came from, which
      // gets its id when it is first saved; the checkpoints of changes
      // are kept under that id too, and so are the pages web_fetch
      // indexes in the conversation.
      let changes = |c: &crate::client::ToolCall| {
        c.name == "spawn_agent"
          || c.name == crate::web::FETCH
          || crate::tools::WRITE_TOOLS.contains(&c.name.as_str())
      };
      if self.conv.id.is_none() && calls.iter().any(changes) {
        self.save();
      }
      self.note_session();
      let archive = if calls.iter().any(|c| ctx::tools::is_tool(&c.name)) {
        self.open_archive()
      } else {
        None
      };
      // Calls the model wrote as text that do not fit the tools are not
      // run; the model is told what is wrong instead.
      for (id, error) in &invalid {
        if let Some(c) = calls.iter().find(|c| &c.id == id) {
          self.notice(
            NoticeKind::Warning,
            format!(
              "{}: not run, {}",
              c.name,
              error.split(". ").next().unwrap_or(error)
            ),
          );
        }
      }
      let (help_calls, runnable): (Vec<_>, Vec<_>) = calls
        .iter()
        .filter(|c| !invalid.iter().any(|(id, _)| id == &c.id))
        .cloned()
        .partition(|c| crate::help::tool::is_tool(&c.name));
      // chook_help runs here, in every mode (it needs the session).
      let helped =
        tokio::task::block_in_place(|| self.run_help_calls(&help_calls));
      let conv = &mut self.conv;
      let shared = &self.shared;
      let history = self.shared.history.clone();
      let ran = match self
        .session
        .agent
        .as_mut()
        .filter(|a| a.mode() != Mode::Chat)
      {
        _ if runnable.is_empty() => agent::Ran::default(),
        Some(agent) => tokio::task::block_in_place(|| {
          agent.run_calls_with(&runnable, &mut |call| {
            if crate::tasks::is_tool(&call.name) {
              let done = crate::tasks::run(&call.arguments, &mut conv.tasks);
              if !done.failed {
                publish_tasks(shared, &conv.tasks);
              }
              return Some(done);
            }
            Some(ctx::tools::run(
              &call.name,
              &call.arguments,
              conv,
              archive.as_deref(),
              history.as_deref(),
            ))
          })
        }),
        None => agent::Ran {
          results: runnable
            .iter()
            .map(|c| {
              (
                c.id.clone(),
                "Not run: file tools are switched off in this session."
                  .to_string(),
              )
            })
            .collect(),
          stopped: false,
          failed: Vec::new(),
          attachments: Vec::new(),
        },
      };
      let mut files: HashMap<String, Vec<crate::attach::Attachment>> =
        ran.attachments.into_iter().collect();
      let mut failed = ran.failed;
      let mut ran_results = ran.results;
      ran_results.extend(helped);
      let mut results = Vec::with_capacity(calls.len());
      for c in &calls {
        if let Some((_, error)) = invalid.iter().find(|(id, _)| id == &c.id) {
          failed.push(c.id.clone());
          results.push((c.id.clone(), format!("Not run: {error}")));
        } else if let Some(i) = ran_results.iter().position(|r| r.0 == c.id) {
          results.push(ran_results.remove(i));
        }
      }
      results.append(&mut ran_results);
      let repeat = self.watch_loops(&mut guard, &calls, &mut results, &failed);
      for (id, result) in results {
        let failed = failed.contains(&id);
        let given = files.remove(&id).unwrap_or_default();
        if !given.is_empty() {
          sink.emit(Event::ToolAttachments {
            id: id.clone(),
            attachments: self.attachment_infos(&given),
          });
        }
        self.conv.messages.push(
          Entry::tool_result(&id, result)
            .failed(failed)
            .with_attachments(given),
        );
      }
      self.save();
      // Stop for everything: the turn ends here, also when the stop
      // only ended a wait_agents (the model would go on otherwise).
      if self.shared.helpers.as_ref().is_some_and(|h| h.halted()) {
        break Ok(End::Stopped);
      }
      if ran.stopped {
        break Ok(End::Quit);
      }
      rounds += 1;
      if self.max_rounds.is_some_and(|n| rounds >= n) {
        break Ok(End::MaxTurns);
      }
      let cost = self.spent - spent_before;
      let pause = match repeat {
        Some(r) => Some(Pause::Loop(r)),
        None if next_rounds.is_some_and(|n| rounds >= n) => Some(Pause::Rounds),
        None if next_cost.is_some_and(|c| cost >= c) => Some(Pause::Cost),
        None => None,
      };
      if let Some(pause) = pause {
        match self.at_limit(&pause, rounds, cost, &limits, &mut cap).await {
          Go::On => match pause {
            Pause::Rounds => {
              next_rounds = limits.max_rounds.map(|step| rounds + step);
            }
            Pause::Cost => {
              next_cost = limits.max_turn_cost.map(|step| cost + step);
            }
            Pause::Loop(_) => guard.clear(),
          },
          Go::Stop(end) => break Ok(end),
          Go::Wrap(end) => {
            if !self.ask_for_summary(&pause, rounds, cost) {
              break Ok(end);
            }
            wrap = Some(Wrap {
              end,
              no_tools: false,
            });
            continue;
          }
        }
      }
      if let Some(max) = self.max_cost {
        let spent = self.spent;
        if spent >= max {
          self.notice(
            NoticeKind::Warning,
            format!(
              "stopped: this session cost ${spent:.4}, which reaches the \
               limit of ${max:.4}"
            ),
          );
          break Ok(End::Cost);
        }
      }
      // What the user sent meanwhile, before the next request.
      self.inject_queued(rounds);
    };
    let added = self.conv.messages.len() > start;
    if let Some(total) = &total
      && (added || total.interrupted)
    {
      self.account(total);
    }
    if added {
      self.save();
    }
    Asked {
      end,
      total,
      added,
      summarized,
    }
  }

  /// The rounds a question may take before it ends or asks (0: no
  /// limit), for [`TurnSummary::max_rounds`].
  fn rounds_limit(&self) -> u32 {
    let own = self.limits().max_rounds;
    let n = match (self.max_rounds, own) {
      (Some(a), Some(b)) => a.min(b),
      (a, b) => a.or(b).unwrap_or(0),
    };
    n.min(u32::MAX as usize) as u32
  }

  /// The limits of a question: `[agent]` of the settings.
  fn limits(&self) -> Limits {
    self
      .session
      .agent
      .as_ref()
      .map(|a| a.limits)
      .unwrap_or_default()
  }

  /// Watches a round's calls for loops (see [`LoopGuard`]). The first
  /// loop gets the model a nudge after the call's result; a loop after
  /// that is returned, for the user to decide.
  fn watch_loops(
    &self,
    guard: &mut LoopGuard,
    calls: &[crate::client::ToolCall],
    results: &mut [(String, String)],
    failed: &[String],
  ) -> Option<Repeat> {
    let mut nudged_now = false;
    let mut found = None;
    for (id, result) in results.iter_mut() {
      let Some(call) = calls.iter().find(|c| &c.id == id) else {
        continue;
      };
      let changed = !failed.contains(id)
        && crate::tools::WRITE_TOOLS.contains(&call.name.as_str());
      let Some(r) = guard.record(&call.name, &call.arguments, result, changed)
      else {
        continue;
      };
      if !guard.nudged() {
        guard.set_nudged();
        nudged_now = true;
        result.push_str("\n\n");
        result.push_str(&r.nudge());
        self.notice(
          NoticeKind::Note,
          format!(
            "the model made the same call again ({}); chook told it to \
             change its approach",
            r.describe()
          ),
        );
      } else if !nudged_now && found.is_none() {
        found = Some(r);
      }
    }
    found
  }

  /// A question reached a limit of `[agent]`: asks the user whether to go
  /// on, when the client can; else it ends (scripts) or the model sums up
  /// (helpers, clients that cannot ask). `cost`: what the question cost
  /// so far.
  async fn at_limit(
    &mut self,
    pause: &Pause,
    rounds: usize,
    cost: f64,
    limits: &Limits,
    cap: &mut Option<usize>,
  ) -> Go {
    let end = pause.end();
    if self.hard_limits {
      return Go::Stop(end);
    }
    let why = match pause {
      Pause::Rounds => format!("{} of tool calls", rounds_text(rounds)),
      Pause::Loop(r) => {
        format!("the same calls again and again ({})", r.describe())
      }
      Pause::Cost => format!("${cost:.2} for this question"),
    };
    if !self.shared.continue_prompts.load(Ordering::SeqCst) {
      if let Some(team) = &self.shared.team {
        let text = format!(
          "I stopped after {why}, the limit for one question; my answer \
           sums up what I found so far. Send me a message (message_agent) \
           to go on."
        );
        team.run(
          "report",
          &serde_json::json!({"kind": "warning", "text": text}).to_string(),
        );
      }
      self.notice(
        NoticeKind::Warning,
        format!("stopped after {why}; the model sums up what it found"),
      );
      return Go::Wrap(end);
    }
    // yolo asks only about money: the rounds go on up to a hard cap, a
    // loop the model was told about ends the question with a summary.
    if self.yolo() {
      match pause {
        Pause::Rounds if cap.is_some_and(|c| rounds < c) => {
          self.notice(
            NoticeKind::Note,
            format!(
              "{} of tool calls on this question; going on without asking \
               (yolo mode), up to {}",
              rounds_text(rounds),
              rounds_text(cap.unwrap_or(rounds))
            ),
          );
          return Go::On;
        }
        Pause::Loop(r) => {
          self.notice(
            NoticeKind::Warning,
            format!(
              "stopped: the model kept making the same calls ({}) although \
               chook told it; it sums up what it found (send a message to go \
               on)",
              r.describe()
            ),
          );
          return Go::Wrap(end);
        }
        _ => {}
      }
    }
    let (text, more) = match pause {
      Pause::Rounds => (
        format!(
          "chook has used {} of tools on this question. Keep going?",
          rounds_text(rounds)
        ),
        format!(
          "another {}",
          rounds_text(
            limits
              .max_rounds
              .unwrap_or(crate::limits::DEFAULT_MAX_ROUNDS)
          )
        ),
      ),
      Pause::Loop(r) => (
        format!(
          "The model seems to be going in circles: {}, although chook told \
           it so. Keep going?",
          r.describe()
        ),
        "let it go on".to_string(),
      ),
      Pause::Cost => {
        let step = limits.max_turn_cost.unwrap_or(0.0);
        (
          format!(
            "This question has cost ${cost:.2} so far (your limit per \
             question is ${step:.2}). Keep going?"
          ),
          format!("up to ${:.2}", cost + step),
        )
      }
    };
    let id = self.shared.next_approval.fetch_add(1, Ordering::SeqCst);
    let (tx, rx) = oneshot::channel();
    self
      .shared
      .continues
      .lock()
      .expect("continues")
      .insert(id, tx);
    self
      .shared
      .sink
      .emit(Event::ContinueRequested(p::ContinueRequest {
        id,
        reason: pause.reason(),
        rounds: rounds as u32,
        cost: (cost > 0.0).then_some(cost),
        text,
        more,
      }));
    let interrupt = Arc::clone(&self.shared.interrupt);
    let answer = tokio::select! {
      a = rx => a.ok(),
      _ = interrupt.wait() => None,
    };
    self.shared.continues.lock().expect("continues").remove(&id);
    self.shared.sink.emit(Event::ContinueResolved {
      id,
      keep_going: answer == Some(true),
    });
    match answer {
      Some(true) => {
        if matches!(pause, Pause::Rounds) {
          *cap = yolo_cap(limits, rounds);
        }
        Go::On
      }
      Some(false) => Go::Wrap(end),
      None => Go::Stop(End::Stopped),
    }
  }

  /// The session runs in `yolo` mode.
  fn yolo(&self) -> bool {
    self
      .session
      .agent
      .as_ref()
      .is_some_and(|a| a.mode() == Mode::Yolo)
  }

  /// Adds the request for a summary to the last tool result. False when
  /// the conversation does not end with one.
  fn ask_for_summary(
    &mut self,
    pause: &Pause,
    rounds: usize,
    cost: f64,
  ) -> bool {
    let helper = self.shared.team.is_some();
    let by_chook = helper
      || !self.shared.continue_prompts.load(Ordering::SeqCst)
      || matches!(pause, Pause::Loop(_)) && self.yolo();
    let who = if by_chook {
      "chook stopped the work on this question"
    } else {
      "The user stopped the work on this question"
    };
    let why = match pause {
      Pause::Rounds => {
        format!("after {} of tool calls", rounds_text(rounds))
      }
      Pause::Loop(_) => "because you kept making the same calls".to_string(),
      Pause::Cost => format!("because it has cost ${cost:.2}"),
    };
    let after = if helper {
      " Begin by saying that you stopped at chook's limit for one question; \
       the orchestrator can send you a message to go on."
    } else {
      ""
    };
    let Some(last) = self
      .conv
      .messages
      .last_mut()
      .filter(|e| e.tool_call_id.is_some())
    else {
      return false;
    };
    last.content.push_str(&format!(
      "\n\n[chook: {who} here, {why}. Do not call any more tools. Answer \
       now: sum up what you found so far, what is done, what is still open, \
       and how to go on from here.{after}]"
    ));
    self.save();
    true
  }

  /// The protocol's form of files, with estimates for the model in use.
  fn attachment_infos(
    &self,
    files: &[crate::attach::Attachment],
  ) -> Vec<p::Attachment> {
    let vision = crate::models::info(&self.session.model).vision;
    files
      .iter()
      .map(|f| f.info(&self.session.model, vision != Some(false), true))
      .collect()
  }

  /// Says so when the conversation has images and the model is known not
  /// to see them: they are sent as a line each instead. Returns whether
  /// it said so.
  fn tell_if_blind(&self) -> bool {
    let model = &self.session.model;
    if crate::models::info(model).vision != Some(false) {
      return false;
    }
    let images = self
      .conv
      .messages
      .iter()
      .flat_map(|e| &e.attachments)
      .filter(|a| a.is_image())
      .count();
    if images == 0 {
      return false;
    }
    let what = if images == 1 {
      "the image of this conversation is".to_string()
    } else {
      format!("the {images} images of this conversation are")
    };
    self.notice(
      NoticeKind::Warning,
      format!(
        "{model} does not see images: {what} sent as a line saying so \
         (/model picks one that does)"
      ),
    );
    true
  }

  /// The end of a turn, for the client.
  fn summary(&self, asked: &Asked, nothing: bool, retry: bool) -> TurnSummary {
    let outcome = match &asked.end {
      Ok(End::Answer) => TurnOutcome::Answer,
      Ok(End::Stopped) => TurnOutcome::Stopped,
      Ok(End::Quit) => TurnOutcome::Quit,
      Ok(End::MaxTurns | End::Rounds | End::Loop) => TurnOutcome::Rounds,
      Ok(End::Cost | End::TurnCost) => TurnOutcome::Stopped,
      Err(_) => TurnOutcome::Error,
    };
    let limit = match &asked.end {
      Ok(End::Cost) => Some("max_cost"),
      Ok(End::MaxTurns) => Some("max_rounds"),
      Ok(End::Loop) => Some("loop"),
      Ok(End::TurnCost) => Some("max_turn_cost"),
      _ => None,
    };
    let total = asked.total.clone().unwrap_or_default();
    let budget = match (total.budget.spend, total.budget.max) {
      (Some(spend), Some(max)) => p::Budget {
        spend: Some(spend + total.cost.unwrap_or(0.0)),
        max: Some(max),
      },
      _ => p::Budget::default(),
    };
    TurnSummary {
      outcome,
      model: self.session.model.clone(),
      usage: total.usage(),
      budget,
      interrupted: total.interrupted,
      added: asked.added,
      nothing,
      returned: None,
      retry,
      max_rounds: self.rounds_limit(),
      error: asked.end.as_ref().err().map(|e| format!("{e:#}")),
      limit: limit.map(str::to_string),
      summarized: asked.summarized,
    }
  }

  /// Asks a new question. Without an answer, the question is taken back
  /// out of the conversation and returned to the client.
  async fn ask_question(
    &mut self,
    text: String,
    files: Vec<crate::attach::Attachment>,
    custom: bool,
  ) -> TurnSummary {
    // No model (its provider has none, and its list could not be read):
    // the question goes back with what to do.
    if self.session.model.is_empty() {
      let asked = Asked {
        end: Err(self.no_model_error().await),
        total: None,
        added: false,
        summarized: false,
      };
      let mut summary = self.summary(&asked, true, false);
      summary.returned = Some(text);
      return summary;
    }
    // The first question names the conversation, unless /rename did.
    let titled = self.conv.title.is_none()
      && !self.conv.messages.iter().any(|e| e.role == "user");
    if titled {
      let name = match (text.trim(), files.first()) {
        ("", Some(f)) => f.name.clone(),
        _ => text.clone(),
      };
      self.conv.title = Some(crate::store::title_from(&name));
    }
    let context = match self.prompt_hooks(&text, files.len()) {
      Ok(context) => context,
      Err((name, why)) => {
        if titled {
          self.conv.title = None;
        }
        let message = format!("the hook `{name}` refused this question: {why}");
        self.notice(NoticeKind::Warning, message.clone());
        let asked = Asked {
          end: Err(anyhow!(message)),
          total: None,
          added: false,
          summarized: false,
        };
        let mut summary = self.summary(&asked, true, false);
        summary.returned = Some(text);
        return summary;
      }
    };
    let files = self.prepare_files(files);
    let infos = self.attachment_infos(&files);
    let mut entry = Entry::user_with(text.clone(), files);
    // chook's own notes for the model (see agent/nudges.rs) go after
    // what hooks added; they ask the memory, which may still be opening.
    self.wait_for_memory();
    let notes = self
      .session
      .agent
      .as_mut()
      .and_then(|a| a.begin_turn(&text, custom));
    entry.context = match (context, notes) {
      (Some(c), Some(n)) => Some(format!("{c}\n\n{n}")),
      (c, n) => c.or(n),
    };
    self.conv.messages.push(entry);
    self.shared.sink.emit(Event::UserMessage {
      text: text.clone(),
      attachments: infos,
    });
    if let Some(recall) = self.recall_for(&text) {
      self.shared.sink.emit(Event::ContextRecalled {
        passages: recall.passages as u32,
        messages: recall.messages.iter().map(|&n| n as u64).collect(),
        conversations: self.recalled_conversations(&recall),
      });
      if let Some(last) = self.conv.messages.last_mut() {
        last.recalled = Some(recall);
      }
    }
    let asked_at = self.conv.messages.len();
    if let Some(rec) = &self.checkpoints {
      rec.set_conversation(self.conv.id.as_deref());
      rec.begin_turn(asked_at - 1, &text);
    }
    let asked = self.ask().await;
    let stopped_early = matches!(asked.end, Ok(End::Stopped)) && !asked.added;
    let mut returned = None;
    // After tool calls, an error leaves the rounds so far in place.
    if (stopped_early || asked.end.is_err())
      && self.conv.messages.len() == asked_at
    {
      self.conv.messages.pop();
      self.conv.fit_compactions();
      if titled {
        self.conv.title = None;
      }
      returned = Some(text);
    }
    let mut summary = self.summary(&asked, stopped_early, false);
    summary.returned = returned;
    summary
  }

  /// The files of a question as they go into the conversation: a large
  /// text or PDF is indexed as a document when the session can (it has
  /// the file tools, not in chat mode, and a data folder), with progress
  /// events; the rest as they are (see [`crate::documents::prepare`]).
  fn prepare_files(
    &mut self,
    files: Vec<crate::attach::Attachment>,
  ) -> Vec<crate::attach::Attachment> {
    let native = self.session.provider.protocol == config::Protocol::Anthropic;
    let docs = self
      .session
      .agent
      .as_ref()
      .and_then(|a| a.documents_on().cloned());
    let wanted = files.iter().any(|f| {
      crate::documents::plan(f, native) == crate::documents::Plan::Index
    });
    let conversation = match (&docs, &self.store, wanted) {
      (Some(_), Some(store), true) => match store.reserve(&mut self.conv) {
        Ok(id) => Some(id),
        Err(e) => {
          self.notice(
            NoticeKind::Warning,
            format!("cannot index documents: {e:#}"),
          );
          None
        }
      },
      _ => None,
    };
    self.note_session();
    let sink = self.shared.sink.clone();
    let progress = |name: &str, stage: &str, done: u64, total: u64| {
      sink.emit(Event::DocumentIndexing {
        name: name.to_string(),
        stage: stage.to_string(),
        done,
        total,
      });
    };
    let target = docs.as_deref().zip(conversation.as_deref());
    let prepared = tokio::task::block_in_place(|| {
      crate::documents::prepare(files, target, native, &progress)
    });
    for w in prepared.warnings {
      self.notice(NoticeKind::Warning, w);
    }
    if let Some(d) = &docs {
      for f in prepared.files.iter().filter(|f| f.is_document()) {
        if let crate::attach::Content::Document { id, .. } = &f.content
          && let Ok(found) = d.find(id)
        {
          self.shared.sink.emit(Event::DocumentIndexed {
            document: found.info(),
          });
        }
      }
    }
    prepared.files
  }

  /// Drops everything after the last question and asks it again. Files
  /// already changed stay changed.
  async fn retry(&mut self) -> TurnSummary {
    if self.session.model.is_empty() {
      let asked = Asked {
        end: Err(self.no_model_error().await),
        total: None,
        added: false,
        summarized: false,
      };
      return self.summary(&asked, true, true);
    }
    let last_question =
      self.conv.messages.iter().rposition(|e| e.role == "user");
    let Some(question) =
      last_question.filter(|&i| i + 1 < self.conv.messages.len())
    else {
      self.notice(NoticeKind::Note, "nothing to retry yet");
      return TurnSummary {
        outcome: TurnOutcome::Answer,
        model: self.session.model.clone(),
        usage: p::Usage::default(),
        budget: p::Budget::default(),
        interrupted: false,
        added: false,
        nothing: false,
        returned: None,
        retry: true,
        max_rounds: self.rounds_limit(),
        error: None,
        limit: None,
        summarized: false,
      };
    };
    if let Some(rec) = &self.checkpoints {
      rec.set_conversation(self.conv.id.as_deref());
      rec.begin_turn(question, &self.conv.messages[question].content);
    }
    let old = self.conv.messages.split_off(question + 1);
    let compactions = self.conv.compactions.clone();
    let tasks = self.conv.tasks.clone();
    self.conv.fit_compactions();
    // The list as the calls that are left made it.
    self.conv.tasks =
      crate::tasks::replay(&self.conv.messages).unwrap_or_default();
    if self.conv.tasks != tasks {
      self.tasks_changed();
    }
    let asked = self.ask().await;
    let stopped_early = matches!(asked.end, Ok(End::Stopped)) && !asked.added;
    if stopped_early
      || (asked.end.is_err() && self.conv.messages.len() == question + 1)
    {
      self.conv.messages.extend(old);
      self.conv.compactions = compactions;
      if self.conv.tasks != tasks {
        self.conv.tasks = tasks;
        self.tasks_changed();
      }
    }
    self.summary(&asked, stopped_early, true)
  }

  /// The turn is over: says what it changed, if anything.
  fn end_checkpoint_turn(&mut self) {
    let Some(rec) = &self.checkpoints else { return };
    let Some((turn, _)) = rec.current_turn() else {
      rec.end_turn();
      return;
    };
    let files = rec.end_turn();
    if !files.is_empty() {
      self.shared.sink.emit(Event::CheckpointRecorded {
        turn: turn as u64,
        files,
      });
    }
  }

  /// Why file changes cannot be undone here, if they cannot.
  fn checkpoints_unavailable(&self) -> Option<String> {
    if self.session.agent.is_none() {
      return Some("this chat has no file tools".into());
    }
    match &self.checkpoints {
      None => Some(
        "this system has no data folder, where chook keeps what the files \
         were"
          .into(),
      ),
      Some(rec) if !rec.enabled() => Some(
        "switched off in the config ([checkpoints] enabled = false)".into(),
      ),
      Some(_) => None,
    }
  }

  fn file_agent(&self) -> Result<&agent::Agent> {
    self.session.agent.as_ref().ok_or_else(|| {
      anyhow!("this chat has no file tools, so it cannot open files")
    })
  }

  /// `files/read`.
  fn files_read(&self, path: &str) -> Result<p::FileText> {
    crate::user_files::read(self.file_agent()?, path)
  }

  /// `files/write`: kept under the conversation's latest question.
  fn files_write(&self, params: &p::FileWriteParams) -> Result<p::FileWritten> {
    let agent = self.file_agent()?;
    let question = self
      .conv
      .messages
      .iter()
      .rposition(|m| m.role == "user")
      .map(|index| crate::user_files::Question {
        index,
        text: &self.conv.messages[index].content,
      });
    let turn = question.as_ref().map(|q| q.index as u64);
    let rec = self
      .checkpoints
      .as_deref()
      .map(|r| (r, self.conv.id.as_deref()));
    let (written, files) =
      crate::user_files::write(agent, params, rec, question)?;
    if let Some(turn) = turn
      && !files.is_empty()
    {
      self
        .shared
        .sink
        .emit(Event::CheckpointRecorded { turn, files });
    }
    Ok(written)
  }

  /// Every question of the conversation, with what its turn changed.
  fn checkpoint_list(&self) -> p::CheckpointList {
    live::checkpoints_of(
      &self.conv,
      self.checkpoints.as_ref(),
      self.checkpoints_unavailable(),
    )
  }

  /// `session/rewind`.
  fn rewind(&mut self, params: p::RewindParams) -> Result<p::Rewound> {
    use crate::checkpoints::OnConflict;
    let unavailable = self.checkpoints_unavailable();
    let (turn, files, conversation) =
      live::rewind_target(&self.conv, &params, unavailable.as_deref())?;
    let mut out = p::Rewound {
      turn: params.turn,
      dry_run: params.dry_run,
      ..p::Rewound::default()
    };
    if files && let Some(rec) = &self.checkpoints {
      let report = if params.dry_run {
        live::preview(rec, turn)
      } else {
        let on_conflict = match params.conflicts {
          p::RewindConflicts::Stop => OnConflict::Stop,
          p::RewindConflicts::Skip => OnConflict::Skip,
          p::RewindConflicts::Overwrite => OnConflict::Overwrite,
        };
        let agent = self.session.agent.as_ref().expect("checked above");
        let allowed = |path: &std::path::Path| {
          let shown = path.display().to_string();
          match agent.sandbox.locate(&shown, true) {
            Ok(l) if l.abs == path => Ok(()),
            Ok(_) => Err("it leads somewhere else now".to_string()),
            Err(e) => Err(e.to_string()),
          }
        };
        rec.rewind(turn, on_conflict, &allowed)
      };
      crate::proto::rewound_files(&mut out, &report);
      out.applied = report.applied;
    }
    let stopped = files && !params.dry_run && !out.applied && out.conflicts > 0;
    if conversation && !params.dry_run && !stopped {
      out.question = Some(self.conv.messages[turn].content.clone());
      self.conv.messages.truncate(turn);
      self.conv.fit_compactions();
      // The task list as the calls that are left made it.
      let tasks = crate::tasks::replay(&self.conv.messages).unwrap_or_default();
      if tasks != self.conv.tasks {
        self.conv.tasks = tasks;
        self.tasks_changed();
      }
      if let Some(rec) = &self.checkpoints {
        rec.forget_from(turn);
      }
      self.forget_context();
      self.save();
      out.conversation = true;
      out.applied = true;
      self.publish_status();
    }
    out.messages = self.conv.messages.len() as u64;
    live::rewind_notices(&mut out, stopped);
    if !params.dry_run && out.applied {
      self.shared.sink.emit(Event::Rewound(out.clone()));
    }
    Ok(out)
  }

  /// `/init`: the model looks through the project and writes (or
  /// improves) the project's instruction file, shown for approval.
  async fn init_turn(&mut self) {
    let target = match &self.session.agent {
      None => Err("/init needs the file tools; this chat has none".to_string()),
      Some(a) if a.mode() == Mode::Chat => Err(
        "/init needs the file tools; switch from chat mode first (Shift+Tab \
         or /mode)"
          .to_string(),
      ),
      Some(a) => Ok(crate::instruction_files::init_target(a.sandbox.root())),
    };
    let (path, prompt) = match target {
      Ok(t) => t,
      Err(why) => {
        self.notice(NoticeKind::Error, why.clone());
        self.shared.turns.fetch_sub(1, Ordering::SeqCst);
        self.shared.sink.emit(Event::TurnFinished(TurnSummary {
          outcome: TurnOutcome::Error,
          model: self.session.model.clone(),
          usage: p::Usage::default(),
          budget: p::Budget::default(),
          interrupted: false,
          added: false,
          nothing: true,
          returned: None,
          retry: false,
          max_rounds: self.rounds_limit(),
          error: Some(why),
          limit: None,
          summarized: false,
        }));
        return;
      }
    };
    if let Some(a) = &mut self.session.agent {
      a.init = Some(path);
    }
    self.turn(Some((prompt, Vec::new())), None).await;
    if let Some(a) = &mut self.session.agent {
      a.init = None;
    }
  }

  fn new_conversation(&mut self) -> SessionInfo {
    self.history_index(true);
    if let Some(m) = &self.shared.memory {
      m.refresh();
    }
    let system = self.conv.system.clone();
    self.conv = fresh_conversation(&self.session);
    self.conv.system = system;
    self.forget_context();
    if let Some(rec) = &self.checkpoints {
      rec.set_conversation(None);
    }
    self.started(false, Vec::new());
    self.session_start_hooks("new");
    SessionInfo {
      id: None,
      title: None,
      messages: 0,
      notes: vec!["new conversation".into()],
    }
  }

  /// Forgets what belonged to the conversation before (another one
  /// starts).
  fn forget_context(&mut self) {
    self.pending_context = None;
    self.reported = None;
    self.archive = None;
    self.archive_warned = false;
    self.compacted_at = None;
  }

  /// Reports the (new or resumed) conversation.
  fn started(&self, resumed: bool, notes: Vec<String>) {
    self.note_session();
    self.shared.sink.emit(Event::SessionStarted {
      id: self.conv.id.clone(),
      title: self.conv.title.clone(),
      resumed,
      messages: self.conv.messages.len() as u64,
      notes,
    });
    self.tasks_changed();
  }

  fn info(&self, notes: Vec<String>) -> SessionInfo {
    SessionInfo {
      id: self.conv.id.clone(),
      title: self.conv.title.clone(),
      messages: self.conv.messages.len() as u64,
      notes,
    }
  }

  /// Makes the saved conversation `id` (the latest without one) the
  /// current one; the current one stays saved.
  async fn resume(&mut self, id: Option<String>) -> Result<SessionInfo> {
    self.flush();
    let Some(store) = &self.store else {
      bail!("this system has no data folder for conversations");
    };
    let mut conv = match &id {
      Some(id) if self.conv.id.as_deref() == Some(id.as_str()) => {
        return Ok(self.info(vec!["already in this conversation".into()]));
      }
      Some(id) => store.load(id)?,
      None => store
        .load_last()?
        .context("there is no saved conversation to continue")?,
    };
    if !self.conv.messages.is_empty() {
      self.save();
    }
    self.history_index(true);
    // Its provider, when the session can switch to it here.
    let mut lines = self.provider_of(&conv).await;
    let model_before = self.session.model.clone();
    lines.extend(adopt(&mut self.session, &mut conv));
    self.session.fit_effort();
    if self.session.model != model_before || !lines.is_empty() {
      self.publish_status();
    }
    lines.extend(recap(&conv, &self.session.model));
    if let Some(m) = &self.shared.memory {
      m.refresh();
    }
    self.conv = conv;
    self.forget_context();
    if let Some(rec) = &self.checkpoints {
      rec.set_conversation(self.conv.id.as_deref());
    }
    self.started(true, lines.clone());
    self.session_start_hooks("resume");
    if !self.session.model_given {
      self.watch_model(Origin::Conversation);
    }
    Ok(self.info(lines))
  }

  /// Puts the conversation into the history: what compactions archived
  /// (at once after one), or, when it `ends`, all of it (see
  /// [`ctx::history::Turns`]). Never fails the session: a problem is
  /// said once (and caught up with at the next start).
  fn history_index(&mut self, ends: bool) {
    let Some(h) = self.shared.history.clone() else {
      return;
    };
    if self.conv.id.is_none() || self.conv.messages.is_empty() {
      return;
    }
    let r = if ends {
      h.index_ended(&self.conv)
    } else {
      h.index(&self.conv, &ctx::history::archived(&self.conv), false)
    };
    if let Err(e) = r {
      crate::trace::event(|| format!("history: {e:#}"));
      if !self.history_warned {
        self.history_warned = true;
        self.notice(
          NoticeKind::Warning,
          format!(
            "this conversation could not be put into the conversation \
             history, so later conversations cannot search it yet: {e:#}"
          ),
        );
      }
    }
  }

  /// Starts the thread that brings the history up to date: conversations
  /// of this project saved before (or while another process kept them),
  /// passages of deleted conversations, vectors once the model is there.
  fn start_history(&self) {
    let Some(h) = self.shared.history.clone() else {
      return;
    };
    let Some(store) = &self.store else {
      return;
    };
    let data = store.root().to_path_buf();
    let root = self.conv.root.clone();
    let current = self.conv.id.clone();
    let _ = std::thread::Builder::new()
      .name("chook-history".into())
      .spawn(move || {
        let keep = |id: &str| Some(id) == current.as_deref();
        ctx::history::sweep(&data, &keep);
        if let Some(root) = root {
          h.catch_up(&root, current.as_deref(), HISTORY_CATCH_UP);
        }
        let _ = h.fill_vectors();
      });
  }

  /// Deletes the saved conversation `id` with all that belongs to it;
  /// not the current one.
  fn delete_session(&mut self, id: &str) -> Result<p::SessionDeleted> {
    live::delete_saved(
      self.store.as_ref().map(Store::root),
      self.shared.saves.as_ref(),
      self.conv.id.as_deref(),
      id,
    )
  }

  fn rename(&mut self, name: &str) -> SessionInfo {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    self.conv.title = Some(name.clone());
    let note = if self.conv.messages.is_empty() {
      format!(
        "this conversation will be listed as “{name}” once it is saved \
         after the first answer"
      )
    } else {
      self.save();
      format!("renamed to “{name}”")
    };
    self.publish_status();
    self.info(vec![note])
  }

  /// The model with its effort: `gemini-pro at effort high`.
  fn describe_model(&self) -> String {
    match self.session.effort {
      Some(e) => format!("{} at effort {e}", self.session.model),
      None => self.session.model.clone(),
    }
  }

  async fn set_model(
    &mut self,
    name: String,
    effort: Option<Effort>,
  ) -> Changed {
    let changed = if name.trim().is_empty() {
      Changed::note("which model? give its name (/models lists them)")
    } else if name != self.session.model {
      self.switch_model(name, effort).await
    } else if let Some(level) = effort {
      self.set_effort(level)
    } else {
      Changed::note(format!("already using {}", self.describe_model()))
    };
    self.publish_status();
    changed
  }

  /// Switches to the model `name`, with the effort `wanted` (else the
  /// level in use) fitted to it.
  async fn switch_model(
    &mut self,
    name: String,
    wanted: Option<Effort>,
  ) -> Changed {
    let mut changed = Changed::default();
    if let Ok(names) = self.shared.models.get(CHECK_WAIT, false).await
      && !names.contains(&name)
    {
      changed = changed.and(
        NoticeKind::Warning,
        format!(
          "{name} is not in the provider's model list; if the next answer \
           fails, see /models"
        ),
      );
    }
    let before = self.session.effort;
    // The first model of a session that started without one.
    let first = self.session.model.is_empty();
    self.session.model = name;
    if wanted.is_some() {
      self.session.effort = wanted;
    }
    self.session.fit_effort();
    if first {
      self.fill_helper_model();
    }
    let effort = match (wanted.or(before), self.session.effort) {
      (Some(_), None) => " (it has no effort setting; none is sent)".into(),
      (Some(asked), Some(e)) if wanted.is_some() && asked != e => {
        format!(" at effort {e} (it does not take {asked})")
      }
      (_, Some(e)) => format!(" at effort {e}"),
      (None, None) => String::new(),
    };
    let text = if self.conv.messages.is_empty() {
      format!("now using {}{effort}", self.session.model)
    } else {
      format!(
        "now using {}{effort}; the conversation so far goes with the next \
         question",
        self.session.model
      )
    };
    let text = if first {
      let keep =
        no_model::picked_hint(&self.session.provider.name, &self.session.model);
      format!("{text}; {keep}")
    } else {
      text
    };
    changed.and(NoticeKind::Note, text)
  }

  fn set_effort(&mut self, level: Effort) -> Changed {
    let model = self.session.model.clone();
    let levels = crate::models::info(&model).levels;
    let changed = match Effort::clamp(level, &levels) {
      None => {
        self.session.effort = None;
        Changed::note(format!(
          "{model} has no effort setting known to chook; nothing is sent \
           (a [models] section in the config file can add one)"
        ))
      }
      Some(fitted) => {
        self.session.effort = Some(fitted);
        if fitted == level {
          Changed::note(format!("{model} at effort {fitted}"))
        } else {
          Changed::note(format!(
            "{model} does not take {level}; using {fitted} (it takes {})",
            crate::effort::letters(&levels)
          ))
        }
      }
    };
    self.publish_status();
    changed
  }

  fn set_mode(&mut self, mode: Mode) -> Changed {
    let changed = match &self.session.agent {
      None if mode == Mode::Chat => {
        Changed::note("mode chat: this chat has no file tools")
      }
      None => Changed::note(NO_TOOLS),
      Some(agent) => {
        agent.set_mode(mode);
        Changed::note(mode_note(mode, agent.unconfined_commands()))
      }
    };
    self.publish_status();
    changed
  }

  fn set_default_mode(&mut self, mode: Mode) -> Result<Changed> {
    let Some(agent) = &self.session.agent else {
      bail!("{NO_TOOLS}");
    };
    let file = agent.save_default_mode(mode)?;
    let mut changed = self.set_mode(mode);
    let mut text = format!(
      "mode {mode} for this session and new ones (in {})",
      file.display()
    );
    if mode == Mode::Yolo {
      text.push_str(
        "; new sessions run everything without asking (deny rules and the \
         sandbox still hold)",
      );
    }
    changed.notices.push(p::NoticeLine {
      kind: p::NoticeKind::Note,
      text,
    });
    Ok(changed)
  }

  fn cycle_mode(&mut self) -> String {
    let text = match &self.session.agent {
      None => NO_TOOLS.to_string(),
      Some(agent) => {
        let mode = agent.cycle_mode();
        mode_note(mode, agent.unconfined_commands())
      }
    };
    self.publish_status();
    text
  }

  fn switch_tools(&mut self, on: Option<bool>) -> Changed {
    let Some(agent) = self.session.agent.as_mut() else {
      return Changed::note(NO_TOOLS);
    };
    let mut changed = Changed::default();
    match on {
      None => {}
      Some(true) if agent.mode() != Mode::Chat => {
        changed = changed.and(NoticeKind::Note, "the file tools are already on")
      }
      Some(false) if agent.mode() == Mode::Chat => {
        changed =
          changed.and(NoticeKind::Note, "the file tools are already off")
      }
      Some(true) => agent.set_mode(agent.last_tool_mode()),
      Some(false) => agent.set_mode(Mode::Chat),
    }
    changed = changed.and(NoticeKind::Note, agent.status());
    self.publish_status();
    changed
  }

  fn set_orchestrate(&mut self, on: Option<bool>) -> Changed {
    let Some(agent) = self.session.agent.as_ref() else {
      return Changed::note(NO_TOOLS);
    };
    if let Err(helpers::Unavailable(why)) = &agent.helpers {
      return Changed::note(format!(
        "helper agents are not available here: {why}"
      ));
    }
    if let Some(on) = on {
      agent.set_orchestrate(on);
    }
    let mut changed = Changed::note(if agent.orchestrate() {
      "orchestrator: the model plans the work, hands it to helpers and \
       reviews their changes (/orchestrate off: it does most of the work \
       itself)"
    } else {
      "no orchestrator: the model does most of the work itself and \
       delegates only independent parts (/orchestrate on switches back)"
    });
    if agent.orchestrate() && !agent.orchestrating() {
      let why = match agent.mode() {
        mode @ (Mode::Plan | Mode::Chat) => format!("in {mode} mode"),
        _ => "with the rules in force".to_string(),
      };
      changed = changed.and(
        NoticeKind::Note,
        format!(
          "{why} the model cannot start helpers; it orchestrates once it can"
        ),
      );
    }
    self.publish_status();
    changed
  }

  fn switch_provider(&mut self, provider: Provider) -> Result<Changed> {
    let client = Client::new(&provider)?;
    self.shared.models.reset(client.clone());
    self.session.client = client;
    let mut changed = Changed::default();
    match &provider.model {
      Some(model) => self.session.model = model.clone(),
      None => {
        changed = changed.and(
          NoticeKind::Warning,
          format!(
            "{} has no default model; still using the name {} (pick one \
             with /model, /models lists them)",
            provider.name, self.session.model
          ),
        )
      }
    }
    self.conv.provider = provider.name.clone();
    self.session.provider = provider;
    self.provider_switched = true;
    self.remember_choice();
    changed = changed.and(
      NoticeKind::Note,
      format!(
        "now chatting with {} via {}",
        self.session.model, self.session.provider.name
      ),
    );
    self.publish_status();
    Ok(changed)
  }

  /// See [`Engine::change_folders`].
  fn change_folders(
    &mut self,
    change: FolderChange,
  ) -> Result<p::FoldersChanged> {
    use crate::projects::{Addition, FolderAccess, Restart, Via};
    let Some(agent) = &self.session.agent else {
      bail!("this chat has no file tools, so it has no folders");
    };
    if helpers::is_helper() {
      bail!("a helper works in its own workspace; its folders stay");
    }
    // Reachable already: the folders stay, and the answer says so (with
    // a restart to the same folders for a client that restarts anyway).
    let mut reachable = None;
    let (folders, notices) = match &change {
      FolderChange::Add {
        path,
        read_only,
        name,
      } => {
        let access = if *read_only {
          FolderAccess::Read
        } else {
          FolderAccess::Write
        };
        // What a start would refuse is refused now, rather than by the
        // restart. Not on Windows: the locked session cannot look at
        // folders outside its own there; the restart checks them.
        #[cfg(not(windows))]
        if path.is_absolute() {
          crate::projects::Guard::system().check(path)?;
        }
        match agent
          .folders
          .adding(path, access, name.as_deref(), Via::Chat)?
        {
          Addition::Changed { folders, notes } => (folders, notes),
          Addition::Reachable(note) => {
            reachable = Some(note);
            (agent.folders.clone(), Vec::new())
          }
        }
      }
      FolderChange::Remove(name) => (agent.folders.without(name)?, Vec::new()),
    };
    let mode = agent.mode().name().to_string();
    // What the session changed of its commands' sandbox stays too.
    let run = agent
      .run
      .as_ref()
      .ok()
      .map(|t| t.session_run())
      .filter(|r| !r.is_empty());
    if !self.conv.messages.is_empty() {
      self.save();
    }
    let resume = self
      .conv
      .id
      .clone()
      .filter(|_| !self.conv.messages.is_empty());
    let (provider, model) = self.restart_provider();
    let restart = Restart {
      resume: resume.clone(),
      folders: Some(folders.clone()),
      mode: Some(mode),
      run,
      provider,
      model,
      notices,
    };
    Ok(p::FoldersChanged {
      project: folders.project.clone(),
      folders: folder_infos(&folders),
      conversation: resume,
      restart: restart.to_env(),
      unchanged: reachable.is_some(),
      notices: reachable
        .into_iter()
        .map(|text| p::NoticeLine {
          kind: NoticeKind::Note,
          text,
        })
        .collect(),
    })
  }

  /// Stops the helpers and the supervisor, and ends the memory's session
  /// (idempotent).
  /// Waits until the memory is open: a new project's memory is opened
  /// in the background (see `memory::session`), and the system prompt
  /// and tools of a request need it.
  fn wait_for_memory(&self) {
    if let Some(m) = &self.shared.memory
      && !m.ready()
    {
      tokio::task::block_in_place(|| m.wait_ready());
    }
  }

  /// Deletes the helper workspaces in `scope` that hold nothing
  /// unmerged (see [`crate::agent::Agent::sweep_helpers`]), then updates
  /// the status's workspace numbers.
  fn sweep_helpers(&mut self, scope: crate::hygiene::Scope) {
    let Some(agent) = self.session.agent.as_ref() else {
      return;
    };
    if self.shared.helpers.is_none() {
      return;
    }
    let swept = tokio::task::block_in_place(|| agent.sweep_helpers(scope));
    if swept.is_some_and(|s| !s.dropped.is_empty()) {
      refresh_workspace_usage(&self.shared);
    }
  }

  /// Waits until the saves handed over are on disk (before the saved
  /// conversations are read).
  fn flush(&self) {
    if let Some(s) = &self.saver {
      s.flush();
    }
  }

  fn stop(&mut self) {
    self.flush();
    self.history_index(true);
    self.sweep_helpers(crate::hygiene::Scope::Session);
    if let Some(h) = &self.shared.helpers {
      h.stop();
    }
    if let Some(m) = &self.shared.memory {
      m.end_session();
    }
    if let Some(m) = &self.shared.mcp {
      m.shutdown();
    }
  }
}

/// What a chat without file tools says when asked to switch modes.
pub const NO_TOOLS: &str = "this chat was started without file tools \
  (--chat, or agent = false in the config); the sandbox can only be set up \
  when chook starts, so restart chook without them to use another mode";

/// Conversations of this project the history catches up with at the
/// start of a session, the newest first.
const HISTORY_CATCH_UP: usize = 200;

/// The history of earlier conversations, when `[context] history` asks
/// for it: only for a main session with the memory on (not with
/// `--no-memory`, not for a helper), with the local model of its
/// documents or memory for meaning search.
fn open_history(
  session: &Session,
  store: Option<&Store>,
) -> Option<Arc<ctx::history::History>> {
  let s = ctx::settings();
  if s.history == ctx::history::Mode::Off || helpers::is_helper() {
    return None;
  }
  let agent = session.agent.as_ref()?;
  let memory = agent.memory.as_ref().filter(|m| m.is_on())?;
  let root = agent.sandbox.root();
  let project = memory.project.clone().unwrap_or_else(|| {
    let p = crate::memory::types::ProjectRef::at(root);
    match crate::memory::project::origin_url(root) {
      Some(url) => p.with_remote(&url),
      None => p,
    }
  });
  let embedder = agent
    .documents
    .as_ref()
    .and_then(|d| d.embedder())
    .or_else(|| memory.local_embedder());
  ctx::history::History::new(
    store?.root(),
    &project,
    s.history,
    s.history_turns,
    embedder,
  )
  .map(Arc::new)
}

/// A new conversation for `session`, noting the folder it started in.
fn fresh_conversation(session: &Session) -> Conversation {
  let mut conv = Conversation::new(
    &session.provider.name,
    &session.model,
    session.system.clone(),
  );
  conv.root = match &session.agent {
    Some(agent) => Some(agent.sandbox.root().display().to_string()),
    None => std::env::current_dir()
      .ok()
      .map(|d| d.display().to_string()),
  };
  conv
}

/// Takes over the model and system prompt of a saved conversation, unless
/// they were given on the command line. Returns what to tell the user.
fn adopt(session: &mut Session, conv: &mut Conversation) -> Vec<String> {
  let mut lines = Vec::new();
  if conv.provider == session.provider.name {
    if !session.model_given {
      session.model = conv.model.clone();
    }
  } else {
    lines.push(format!(
      "this conversation was with {} ({}); continuing with {} ({})",
      conv.provider, conv.model, session.provider.name, session.model
    ));
    // It goes on with this provider and model, and is saved so.
    conv.provider = session.provider.name.clone();
    conv.model = session.model.clone();
  }
  if session.system_given {
    conv.system = session.system.clone();
  }
  lines
}

/// The lines that introduce a continued conversation.
fn recap(conv: &Conversation, model: &str) -> Vec<String> {
  let n = conv.messages.len();
  let mut lines = vec![format!(
    "continuing “{}” from {} · {n} earlier message{} · {model}",
    conv.title(),
    conv.created.format("%Y-%m-%d %H:%M"),
    if n == 1 { "" } else { "s" },
  )];
  if let Some(q) = conv.messages.iter().rev().find(|e| e.role == "user") {
    lines.push(format!("last question: {}", preview(&q.content, 70)));
  }
  lines
}

/// The first non-empty line of `text`, cut at `max` characters.
pub fn preview(text: &str, max: usize) -> String {
  let line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
  let line = line.trim();
  match line.char_indices().nth(max) {
    Some((i, _)) => format!("{}…", &line[..i]),
    None if text.trim().lines().count() > 1 => format!("{line} …"),
    None => line.to_string(),
  }
}

// The model list, fetched once in the background on first use.

/// The request for the list, which every caller waits on together.
type Fetch =
  futures_util::future::Shared<BoxFuture<'static, Result<Vec<String>, String>>>;

enum ModelState {
  Idle,
  Loading(Fetch, tokio::task::AbortHandle),
  Ready(Vec<String>),
  Failed(String),
}

/// The provider's model list: asked for once, in the background, and
/// kept, in the provider's order.
pub struct Models {
  client: Mutex<Client>,
  state: Mutex<ModelState>,
}

impl Models {
  fn new(client: Client) -> Models {
    Models {
      client: Mutex::new(client),
      state: Mutex::new(ModelState::Idle),
    }
  }

  /// Forgets the list and asks `client` from now on (after /login).
  fn reset(&self, client: Client) {
    *self.client.lock().unwrap() = client;
    if let ModelState::Loading(_, abort) =
      std::mem::replace(&mut *self.state.lock().unwrap(), ModelState::Idle)
    {
      abort.abort();
    }
  }

  /// Starts the request (the state must be locked by the caller).
  fn fetch(&self, state: &mut ModelState) -> Fetch {
    let client = self.client.lock().unwrap().clone();
    let task = tokio::spawn(async move {
      client.models().await.map_err(|e| format!("{e:#}"))
    });
    let abort = task.abort_handle();
    let fetch = async move {
      match task.await {
        Ok(result) => result,
        Err(e) => Err(format!("cannot list models: {e}")),
      }
    }
    .boxed()
    .shared();
    *state = ModelState::Loading(fetch.clone(), abort);
    fetch
  }

  /// Keeps what `fetch` came to, unless the list was asked anew since.
  fn settle(&self, fetch: &Fetch, result: &Result<Vec<String>, String>) {
    let mut state = self.state.lock().unwrap();
    if let ModelState::Loading(current, _) = &*state
      && current.ptr_eq(fetch)
    {
      *state = match result {
        Ok(names) => ModelState::Ready(names.clone()),
        Err(e) => ModelState::Failed(e.clone()),
      };
    }
  }

  /// The provider's models, sorted by name. Starts the request on first
  /// use and waits up to `wait` for it; a request still running is kept
  /// for the next call (and every caller waits for the same one). After
  /// a failure, only `retry` asks again.
  pub async fn get(
    &self,
    wait: Duration,
    retry: bool,
  ) -> Result<Vec<String>, String> {
    let mut names = self.listed(wait, retry).await?;
    names.sort();
    Ok(names)
  }

  /// [`Models::get`] in the order the provider lists them (which says
  /// which model chook recommends among equals).
  pub async fn listed(
    &self,
    wait: Duration,
    retry: bool,
  ) -> Result<Vec<String>, String> {
    let fetch = {
      let mut state = self.state.lock().unwrap();
      match &*state {
        ModelState::Ready(names) => return Ok(names.clone()),
        ModelState::Failed(e) if !retry => return Err(e.clone()),
        ModelState::Loading(fetch, _) => fetch.clone(),
        ModelState::Idle | ModelState::Failed(_) => self.fetch(&mut state),
      }
    };
    let Ok(result) = tokio::time::timeout(wait, fetch.clone()).await else {
      return Err("the provider has not sent its model list yet".into());
    };
    self.settle(&fetch, &result);
    result
  }

  /// Whether the request for the list is still on its way.
  pub fn pending(&self) -> bool {
    matches!(&*self.state.lock().unwrap(), ModelState::Loading(..))
  }

  /// Starts the request unless the list is there (or failed, unless
  /// `retry`), without waiting.
  pub fn start(&self, retry: bool) {
    let mut state = self.state.lock().unwrap();
    let start = match &*state {
      ModelState::Idle => true,
      ModelState::Failed(_) => retry,
      ModelState::Loading(..) | ModelState::Ready(_) => false,
    };
    if start {
      // The request runs on its own; nobody waits for it here.
      drop(self.fetch(&mut state));
    }
  }

  /// The list (sorted by name), or the error, once the request has
  /// finished; never waits.
  pub fn poll(&self) -> Option<Result<Vec<String>, String>> {
    let mut result = self.poll_listed()?;
    if let Ok(names) = &mut result {
      names.sort();
    }
    Some(result)
  }

  /// [`Models::poll`] in the provider's order.
  pub fn poll_listed(&self) -> Option<Result<Vec<String>, String>> {
    let fetch = match &*self.state.lock().unwrap() {
      ModelState::Ready(names) => return Some(Ok(names.clone())),
      ModelState::Failed(e) => return Some(Err(e.clone())),
      ModelState::Idle => return None,
      ModelState::Loading(fetch, _) => fetch.clone(),
    };
    let result = fetch.clone().now_or_never()?;
    self.settle(&fetch, &result);
    Some(result)
  }
}

/// The protocol's view of a command.
fn command_info(i: &crate::run::Info) -> p::CommandInfo {
  let (running, exit_code, state, seconds) = match &i.finish {
    None => (true, None, "running".to_string(), i.started.elapsed()),
    Some(f) => (false, f.code, f.describe(), f.duration),
  };
  p::CommandInfo {
    id: i.id,
    command: i.command.clone(),
    cwd: i.cwd.clone(),
    background: i.background,
    running,
    seconds: seconds.as_secs_f64(),
    exit_code,
    state,
    output_bytes: i.output.total(),
    output_lines: i.output.lines(),
  }
}

/// What `memory/list` asks for, for [`crate::memory::Memory::browse`].
fn memory_browse(
  params: &p::MemoryListParams,
) -> Result<crate::memory::Browse> {
  use crate::memory::{BrowseSort, ReminderFilter};
  let layer = match &params.layer {
    Some(id) => Some(crate::proto::parse_layer_id(id)?),
    None => None,
  };
  let offset = match &params.cursor {
    Some(c) => c
      .trim()
      .parse::<usize>()
      .map_err(|_| anyhow!("`{c}` is not a cursor of memory/list"))?,
    None => params.offset.unwrap_or(0) as usize,
  };
  if params.min_importance.is_some_and(|i| i > 3) {
    bail!("importance goes from 0 to 3");
  }
  Ok(crate::memory::Browse {
    regions: params.region.map(|k| RegionSet::of(&[k.into()])),
    layer,
    superseded: params.superseded,
    kinds: params.kinds.iter().map(|k| (*k).into()).collect(),
    min_importance: params.min_importance,
    reminders: params.reminders.map(|r| match r {
      p::MemoryReminderFilter::Open => ReminderFilter::Open,
      p::MemoryReminderFilter::Due => ReminderFilter::Due,
      p::MemoryReminderFilter::Done => ReminderFilter::Done,
    }),
    changed_days: params.changed_days,
    about: params.about.clone().filter(|a| !a.trim().is_empty()),
    query: params.query.clone().filter(|q| !q.trim().is_empty()),
    sort: params.sort.map(|s| match s {
      p::MemorySort::Layer => BrowseSort::Layer,
      p::MemorySort::Name => BrowseSort::Name,
      p::MemorySort::Kind => BrowseSort::Kind,
      p::MemorySort::Importance => BrowseSort::Importance,
      p::MemorySort::Updated => BrowseSort::Updated,
      p::MemorySort::Created => BrowseSort::Created,
      p::MemorySort::Used => BrowseSort::Used,
      p::MemorySort::Links => BrowseSort::Links,
      p::MemorySort::Rank => BrowseSort::Rank,
    }),
    desc: params.desc,
    offset,
    limit: params.limit.map(|l| l.clamp(1, MEMORY_PAGE_MAX) as usize),
    facets: params.facets,
  })
}

/// The largest page of `memory/list`.
const MEMORY_PAGE_MAX: u32 = 500;

/// Whether `tools` is `chook_help` alone.
fn only_help(tools: Option<&serde_json::Value>) -> bool {
  let Some(serde_json::Value::Array(list)) = tools else {
    return false;
  };
  list.len() == 1
    && list[0]["function"]["name"].as_str() == Some(crate::help::tool::NAME)
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn yolo_asks_at_five_times_the_round_limit() {
    let limits = Limits {
      max_rounds: Some(200),
      max_turn_cost: Some(2.0),
    };
    assert_eq!(yolo_cap(&limits, 0), Some(1000));
    // After a yes at the cap, the next is as far again.
    assert_eq!(yolo_cap(&limits, 1000), Some(2000));
    let none = Limits {
      max_rounds: None,
      max_turn_cost: None,
    };
    assert_eq!(yolo_cap(&none, 0), None);
    // The status line names what still asks.
    let text = agent::yolo_questions(&limits, false);
    assert!(text.contains("merges and network retries"), "{text}");
    assert!(
      text.ends_with(
        "asks at the cost limit, after 1000 rounds and for your ask rules"
      ),
      "{text}"
    );
    assert_eq!(
      agent::yolo_questions(&none, false),
      "no questions for changes, commands, helpers, merges and network \
       retries; asks for your ask rules"
    );
    // Commands without the sandbox ask in yolo too, and it says so.
    assert_eq!(
      agent::yolo_questions(&limits, true),
      "no questions for changes, helpers, merges and network retries; asks \
       for every command, since commands run without the sandbox here, at \
       the cost limit, after 1000 rounds and for your ask rules"
    );
    assert_eq!(
      mode_note(Mode::Yolo, true),
      "mode yolo: everything without asking but commands, which run \
       without the sandbox here, so each one asks"
    );
    assert!(
      mode_note(Mode::AutoEdit, true)
        .ends_with("; commands still ask: they run without the sandbox here")
    );
    assert_eq!(
      mode_note(Mode::AutoEdit, false),
      format!("mode auto-edit: {}", Mode::AutoEdit.about())
    );
    assert_eq!(
      mode_note(Mode::Ask, true),
      format!("mode ask: {}", Mode::Ask.about())
    );
  }

  #[test]
  fn previews_are_short() {
    assert_eq!(preview("short", 10), "short");
    assert_eq!(preview("\nfirst\nsecond", 10), "first …");
    assert_eq!(preview("abcdefghijkl", 5), "abcde…");
  }

  fn spent(session_cost: f64) -> Event {
    Event::UsageUpdated(Box::new(p::UsageUpdate {
      source: p::UsageSource::Answer,
      request: p::Usage::default(),
      turn: None,
      session_cost: Some(session_cost),
      helpers_cost: None,
      context: p::ContextStatus::default(),
      budget: p::Budget::default(),
    }))
  }

  fn started() -> Event {
    Event::SessionStarted {
      id: None,
      title: None,
      resumed: true,
      messages: 4,
      notes: Vec::new(),
    }
  }

  #[test]
  fn helpers_cost_follows_each_request_and_survives_a_new_engine() {
    let mut c = Costs::default();
    assert_eq!(c.totals(), (None, None));
    c.add(0.5);
    // A helper's engine reports its running total with each request.
    assert!(!c.helper_event("p-login", &started()));
    assert!(c.helper_event("p-login", &spent(0.25)));
    assert!(c.helper_event("p-login", &spent(0.75)));
    assert!(!c.helper_event("p-login", &spent(0.75)));
    assert!(c.helper_event("p-api", &spent(0.5)));
    assert_eq!(c.totals(), (Some(0.5), Some(1.25)));
    // Resumed, the helper runs a new engine, which counts from nothing:
    // what the old one cost stays.
    assert!(!c.helper_event("p-login", &started()));
    assert!(c.helper_event("p-login", &spent(0.25)));
    assert_eq!(c.totals(), (Some(0.5), Some(1.5)));
    // Other events do not move it.
    assert!(!c.helper_event("p-api", &Event::ToolsFinished));
    assert_eq!(c.totals(), (Some(0.5), Some(1.5)));
  }
}
