//! The memory of one chook session: the instruction files and the
//! remembered facts, opened once at the start (before the Landlock lock,
//! which hides the config folder) and shared by the agent (the tools and
//! the system prompt) and the engine (`/memory`, the `memory/*` protocol
//! methods, the end of the session).
//!
//! Where a session runs decides what it sees ([`Context`]):
//!
//! - a plain session sees global + its project;
//! - a session in a workspace sees global + the workspace + the projects
//!   it belongs to. A session is in a workspace when [`WORKSPACE_ENV`]
//!   names one (the supervisor sets it for helpers; other tools that make
//!   takt-style workspaces may set it too), or when the folder above the
//!   project folder holds a chook workspace's `workspace.json`. The
//!   workspace is that folder above; its project is the repository the
//!   clone was made from (its `origin`, when that is a local folder), so a
//!   helper and its parent share the project's memory.
//!
//! Every session also has an agent layer: the main agent's in its
//! project, or a helper's, named after it ([`AGENT_ENV`], else its
//! workspace), so a helper started again under the same name finds what
//! it learned before.
//!
//! A helper opens the main session's memory folder ([`DIR_ENV`], set by
//! the supervisor) with [`MemoryAccess::helper`]: it reads global,
//! project, its workspace and its agent layer, and writes only the last
//! two. Without that variable a helper has no memory at all, rather than
//! one of its own.
//!
//! Meaning search ([`super::embed`]) starts after the lock
//! ([`SessionMemory::start`]): the local model loads in the background,
//! and a background thread gives every fact without a vector one,
//! batch by batch, without holding the memory for long.
//!
//! Opening the memory usually writes nothing and takes milliseconds. The
//! first session in a new project (or with a new data folder) creates
//! layers, though, and each new layer flushes some twenty files: on a
//! busy disk that took a minute, before the session could answer at all.
//! The main session, which may write the whole memory folder under
//! Landlock anyway, then opens it in the background after the lock
//! ([`SessionMemory::start`]); whatever needs the memory first (the
//! system prompt of the first question, `/memory`) waits for it. A helper
//! opens its memory at once: its Landlock rules name the layer folders.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use anyhow::Result;
use serde_json::Value;

use super::embed::{self, Embedder};
use super::engine::{DIR_ENV, MAIN_AGENT, Memory, dir};
use super::instructions::{self, Trust};
use super::project::{canonical, origin_url};
use super::reminders::{self, Event, Fired};
use super::store::VectorModel;
use super::tools;
use super::types::{Context, MemoryAccess, ProjectRef, WorkspaceRef};
use crate::settings::{Embeddings, MemorySettings};

/// Names the workspace a session runs in (the supervisor sets it for
/// helpers).
pub const WORKSPACE_ENV: &str = "CHOOK_MEMORY_WORKSPACE";
/// The project folder whose memory a helper shares (the supervisor sets
/// it): a helper of a project with several repositories works in a
/// folder of clones, which cannot tell.
pub const PROJECT_ENV: &str = "CHOOK_MEMORY_PROJECT";
/// The agent name of a helper, for its agent layer (the supervisor sets
/// it to the helper's name).
pub const AGENT_ENV: &str = "CHOOK_MEMORY_AGENT";
/// Facts given vectors per batch in the background.
const FILL_BATCH: usize = 64;

/// The memory of a session; see the module docs.
pub struct SessionMemory {
  /// The database handle, opened at once or in the background.
  memory: Arc<Lazy>,
  /// The memory folder, when the memory is open: out of the file tools'
  /// reach, and (for the main session) writable under Landlock.
  pub dir: Option<PathBuf>,
  /// The layer folders this session writes, and those it only reads
  /// (with the model folder): a helper's Landlock rules give it exactly
  /// these instead of the whole memory folder.
  pub write_dirs: Vec<PathBuf>,
  pub read_dirs: Vec<PathBuf>,
  /// The instruction files, rendered for the system prompt.
  instructions: String,
  /// The instruction files as shown to the user (`CHOOK.md`,
  /// `~/.config/chook/CHOOK.md`).
  pub instruction_files: Vec<String>,
  pub budget: usize,
  /// The session's project.
  pub project: Option<ProjectRef>,
  /// The workspace the session runs in, if any.
  pub workspace: Option<WorkspaceRef>,
  /// Why the memory is off (a setting, or an error opening it).
  pub off: Option<String>,
  /// The agent's name (`main`, or the helper's).
  pub agent: String,
  /// Which embeddings the settings ask for.
  embeddings: Embeddings,
  /// Wakes the thread that fills in missing vectors.
  wake: Arc<(Mutex<bool>, Condvar)>,
  /// Reminders that came up in this session already.
  fired: Fired,
  /// The local model is being downloaded for this session (said once,
  /// under the banner).
  fetching: Mutex<bool>,
}

/// What opening the memory needs, kept until it is opened.
struct Plan {
  folder: PathBuf,
  ctx: Context,
  access: MemoryAccess,
  source: String,
  vectors: Option<VectorModel>,
}

/// The memory of a session: opened once, at once or later by whoever
/// needs it first (see the module docs).
#[derive(Default)]
struct Lazy {
  /// Set once: the handle, or `None` when the memory is off or could
  /// not be opened.
  cell: OnceLock<Option<Arc<Mutex<Memory>>>>,
  /// The opening still to do.
  plan: Mutex<Option<Plan>>,
  /// Why the opening failed.
  failed: Mutex<Option<String>>,
  /// The `## Memory index` part of the system prompt, as of the opening
  /// (or the last [`SessionMemory::refresh`]).
  index: Mutex<String>,
  /// What converting an older memory did, said once in [`note`].
  ///
  /// [`note`]: SessionMemory::note
  migrated: Mutex<Option<String>>,
  /// The model for meaning search, once set.
  embedder: Mutex<Option<Arc<dyn Embedder>>>,
  budget: usize,
}

impl Lazy {
  fn off() -> Lazy {
    let lazy = Lazy::default();
    let _ = lazy.cell.set(None);
    lazy
  }

  /// The handle, opening it first when that is still to do (another
  /// thread that opens it meanwhile is waited for).
  fn get(&self) -> Option<&Arc<Mutex<Memory>>> {
    let mut opened = false;
    let memory = self.cell.get_or_init(|| {
      opened = true;
      self.open()
    });
    if opened && let Some(m) = memory {
      // A model set while it was being opened.
      let embedder = lock(&self.embedder).clone();
      if embedder.is_some() {
        lock(m).set_embedder(embedder);
      }
    }
    memory.as_ref()
  }

  /// Opened (or failed) already: never waits.
  fn ready(&self) -> bool {
    self.cell.get().is_some()
  }

  /// Not off, and not failed so far.
  fn is_on(&self) -> bool {
    match self.cell.get() {
      Some(m) => m.is_some(),
      None => lock(&self.failed).is_none(),
    }
  }

  fn open(&self) -> Option<Arc<Mutex<Memory>>> {
    let plan = lock(&self.plan).take()?;
    match Memory::open_with(
      &plan.folder,
      &plan.ctx,
      plan.access,
      &plan.source,
      plan.vectors,
    ) {
      Ok(memory) => {
        *lock(&self.index) = tools::index_section(&memory, self.budget);
        *lock(&self.migrated) = memory.migrated().map(|r| r.to_string());
        Some(Arc::new(Mutex::new(memory)))
      }
      Err(e) => {
        *lock(&self.failed) = Some(format!("cannot open the memory: {e:#}"));
        None
      }
    }
  }
}

/// `m` locked, also after a thread panicked with it.
fn lock<T: ?Sized>(m: &Mutex<T>) -> MutexGuard<'_, T> {
  m.lock().unwrap_or_else(|e| e.into_inner())
}

impl SessionMemory {
  /// A session without memory or instructions.
  pub fn none(why: &str) -> SessionMemory {
    SessionMemory {
      memory: Arc::new(Lazy::off()),
      dir: None,
      instructions: String::new(),
      instruction_files: Vec::new(),
      budget: 0,
      project: None,
      workspace: None,
      off: Some(why.to_string()),
      agent: String::new(),
      write_dirs: Vec::new(),
      read_dirs: Vec::new(),
      embeddings: Embeddings::Off,
      wake: Arc::new((Mutex::new(false), Condvar::new())),
      fired: Fired::default(),
      fetching: Mutex::new(false),
    }
  }

  /// Collects the instruction files and opens the memory in `data_dir`
  /// for a session in `root` (canonical), started in `cwd`. Never fails:
  /// a memory that cannot be opened is off, and [`SessionMemory::off`]
  /// says why. Call it before the Landlock lock.
  pub fn open(
    settings: &MemorySettings,
    root: &Path,
    cwd: &Path,
    data_dir: &Path,
  ) -> SessionMemory {
    let user_dir = instructions::user_dir();
    SessionMemory::open_in(settings, user_dir.as_deref(), root, cwd, data_dir)
  }

  /// [`SessionMemory::open`] with the user's config folder given (the
  /// one that holds their own `CHOOK.md`), so tests stay away from the
  /// real one.
  pub fn open_in(
    settings: &MemorySettings,
    user_dir: Option<&Path>,
    root: &Path,
    cwd: &Path,
    data_dir: &Path,
  ) -> SessionMemory {
    let helper = crate::helpers::is_helper();
    let mut out = SessionMemory::none("");
    out.off = settings.off.clone();
    out.budget = settings.budget;
    out.embeddings = settings.embeddings.clone();
    if settings.instructions {
      let files = crate::instruction_sources::collect(
        user_dir,
        &settings.sources,
        root,
        cwd,
      );
      out.instructions = instructions::render(&files, root);
      out.instruction_files = files
        .files
        .iter()
        .map(|f| shown_path(&f.path, f.trust, root))
        .collect();
    }
    if !settings.enabled {
      return out;
    }
    if helper && std::env::var_os(DIR_ENV).is_none_or(|d| d.is_empty()) {
      out.off = Some(
        "a helper uses its parent's memory, and none was passed to it"
          .to_string(),
      );
      return out;
    }
    let (ctx, source) = context(root);
    out.agent = ctx.agent.clone().unwrap_or_default();
    let access = if helper {
      MemoryAccess::helper()
    } else {
      MemoryAccess::main()
    };
    let folder = dir(data_dir);
    let vectors = match &out.embeddings {
      Embeddings::Local => Some(embed::LOCAL_MODEL.vector_model()),
      // A provider's vector length is known once it answered.
      _ => None,
    };
    let plan = Plan {
      folder: folder.clone(),
      ctx: ctx.clone(),
      access,
      source,
      vectors,
    };
    let lazy = Lazy {
      plan: Mutex::new(Some(plan)),
      budget: out.budget,
      ..Lazy::default()
    };
    // Layers to create (see the module docs): later, unless a helper,
    // whose Landlock rules need the layer folders now.
    let later = !helper
      && !Memory::opens_without_writing(&folder, &ctx)
      && super::layers::create_private_dir(&folder).is_ok();
    out.memory = Arc::new(lazy);
    if later {
      out.dir = Some(canonical(&folder));
      out.off = None;
    } else if let Some(memory) = out.memory.get() {
      let (write, read) = lock(memory).layer_dirs();
      out.write_dirs = write;
      out.read_dirs = read;
      out.read_dirs.push(embed::models_dir(&folder));
      out.dir = Some(canonical(&folder));
      out.off = None;
    } else {
      out.off = lock(&out.memory.failed).clone();
    }
    out.project = ctx.project.or_else(|| {
      ctx
        .workspace
        .as_ref()
        .and_then(|w| w.projects.first().cloned())
    });
    out.workspace = ctx.workspace;
    out
  }

  /// True when the remembered facts are there to read and save (or
  /// still being opened).
  pub fn is_on(&self) -> bool {
    self.memory.is_on()
  }

  /// Why the memory is off: a setting, or an error opening it.
  pub fn off_reason(&self) -> Option<String> {
    self
      .off
      .clone()
      .or_else(|| lock(&self.memory.failed).clone())
  }

  /// The memory is open (or failed to open): nothing that needs it
  /// waits.
  pub fn ready(&self) -> bool {
    self.memory.ready()
  }

  /// Starts meaning search, after the Landlock lock (the threads it
  /// starts must be confined too): loads the local model in the
  /// background (downloading it first when `download` allows and it is
  /// missing), or uses `provider` for `embeddings = { provider = .. }`,
  /// and starts the thread that gives facts without a vector one.
  pub fn start(&self, download: bool, provider: Option<Arc<dyn Embedder>>) {
    let fetch = if download {
      embed::Fetch::Direct
    } else {
      embed::Fetch::Never
    };
    self.start_with(fetch, provider);
  }

  /// [`SessionMemory::start`], getting a missing local model by `fetch`
  /// (in the background: the session never waits for it).
  pub fn start_with(
    &self,
    fetch: embed::Fetch,
    provider: Option<Arc<dyn Embedder>>,
  ) {
    if !self.is_on() {
      return;
    }
    let Some(dir) = &self.dir else {
      return;
    };
    if !self.memory.ready() {
      // Opened in the background, after the lock like every thread.
      let lazy = Arc::clone(&self.memory);
      let _ = std::thread::Builder::new()
        .name("chook-memory".into())
        .spawn(move || {
          lazy.get();
        });
    }
    let embedder: Arc<dyn Embedder> = match (&self.embeddings, provider) {
      (Embeddings::Off, _) => return,
      (Embeddings::Provider { .. }, Some(p)) => p,
      (Embeddings::Provider { .. }, None) => return,
      (Embeddings::Local, _) => {
        if !embed::model_present(dir, &embed::LOCAL_MODEL) && fetch.possible() {
          *self.fetching.lock().unwrap_or_else(|e| e.into_inner()) = true;
        }
        let local = Arc::new(embed::LocalEmbedder::with_fetch(
          dir,
          embed::LOCAL_MODEL,
          fetch,
        ));
        let wake = Arc::clone(&self.wake);
        local.start(move || wake_up(&wake));
        local
      }
    };
    self.set_embedder(Arc::clone(&embedder));
    let lazy = Arc::clone(&self.memory);
    let wake = Arc::clone(&self.wake);
    let _ = std::thread::Builder::new()
      .name("chook-vectors".into())
      .spawn(move || {
        if let Some(memory) = lazy.get() {
          fill_forever(memory, &*embedder, &wake);
        }
      });
    self.vectors_changed();
  }

  /// Uses `embedder` for meaning search from now on.
  pub fn set_embedder(&self, embedder: Arc<dyn Embedder>) {
    *lock(&self.memory.embedder) = Some(Arc::clone(&embedder));
    // Still being opened: the opening sets it.
    if let Some(Some(m)) = self.memory.cell.get() {
      lock(m).set_embedder(Some(embedder));
    }
  }

  /// The model for meaning search, once set (for other stores of the
  /// session that search by meaning too, such as the team board).
  pub fn embedder(&self) -> Option<Arc<dyn Embedder>> {
    lock(&self.memory.embedder).clone()
  }

  /// The local embedding model, when meaning search uses it: the
  /// conversation archive takes only a local one, so its text stays on
  /// this computer (see crate::context::archive), and the document store
  /// shares it.
  pub fn local_embedder(&self) -> Option<Arc<dyn Embedder>> {
    self
      .embedder()
      .filter(|e| e.model().is_some_and(|m| m.key.starts_with("local:")))
  }

  /// Embedding usage since the last call (provider embeddings only).
  pub fn take_embedding_usage(&self) -> embed::Usage {
    lock(&self.memory.embedder)
      .as_ref()
      .map(|e| e.take_usage())
      .unwrap_or_default()
  }

  /// Whether recall finds facts by meaning too: the mode (`local`,
  /// `provider`, `off`), whether the model answers now, and a note for
  /// people when it does not.
  pub fn meaning(&self) -> (&'static str, bool, Option<String>) {
    let ready = lock(&self.memory.embedder)
      .as_ref()
      .is_some_and(|e| e.ready());
    match &self.embeddings {
      Embeddings::Off => (
        "off",
        false,
        Some("switched off ([memory] embeddings = \"off\")".into()),
      ),
      Embeddings::Provider { .. } => ("provider", ready, None),
      Embeddings::Local => {
        let note = match &self.dir {
          _ if ready => None,
          Some(dir) if !embed::model_present(dir, &embed::LOCAL_MODEL) => {
            Some("the local model is not downloaded yet".into())
          }
          _ => Some("the local model is loading".into()),
        };
        ("local", ready, note)
      }
    }
  }

  /// Tells the background thread that facts changed.
  pub fn vectors_changed(&self) {
    wake_up(&self.wake);
  }

  /// The note about reminders that `event` brings up (each once per
  /// session), for the model next to a tool's result.
  pub fn reminders_for(&self, event: Event<'_>) -> Option<String> {
    let m = self.lock()?;
    let due = reminders::due(&m, event, &self.fired).ok()?;
    reminders::note(&due)
  }

  /// The database, locked; `None` when the memory is off.
  pub fn lock(&self) -> Option<MutexGuard<'_, Memory>> {
    self.memory.get().map(|m| lock(m))
  }

  /// [`SessionMemory::lock`] once the memory is open; `None` while it is
  /// still being opened, instead of waiting (see the module docs).
  fn lock_if_ready(&self) -> Option<MutexGuard<'_, Memory>> {
    if self.memory.ready() {
      self.lock()
    } else {
      None
    }
  }

  /// Waits until the memory is open (or failed to open): a turn does
  /// before it sends anything, so its system prompt and tools have it.
  pub fn wait_ready(&self) {
    self.memory.get();
  }

  /// Like [`SessionMemory::lock`], with an error that says why there is
  /// no memory.
  pub fn get(&self) -> Result<MutexGuard<'_, Memory>> {
    self.lock().ok_or_else(|| {
      anyhow::anyhow!(
        "the memory is off{}",
        self
          .off_reason()
          .map(|w| format!(" ({w})"))
          .unwrap_or_default()
      )
    })
  }

  /// What the handle may do; `None` while it is still being opened (see
  /// [`SessionMemory::prompt`]).
  pub fn access(&self) -> Option<MemoryAccess> {
    self.lock_if_ready().map(|m| m.access())
  }

  /// The instruction files for the system prompt (empty without any).
  pub fn instructions(&self) -> &str {
    &self.instructions
  }

  /// The memory part of the system prompt: how to use the memory, then
  /// the index. `write` is false when the session may not change the
  /// memory now (plan mode, a `memory:write` deny rule). Empty when the
  /// memory is off. While the memory is still being opened, empty: the
  /// status's estimate of the context does not wait for it, and a turn
  /// waits ([`SessionMemory::wait_ready`]) before it asks for the prompt.
  pub fn prompt(&self, write: bool) -> String {
    let Some(m) = self.lock_if_ready() else {
      return String::new();
    };
    let access = if write {
      m.access()
    } else {
      MemoryAccess::read_only()
    };
    let mut text = tools::guidance(&access, m.readable_regions());
    text.push_str(&lock(&self.memory.index));
    text
  }

  /// The tool definitions; the write tools only with `write`. None while
  /// the memory is still being opened (see [`SessionMemory::prompt`]).
  pub fn definitions(&self, write: bool) -> Vec<Value> {
    let Some(m) = self.lock_if_ready() else {
      return Vec::new();
    };
    if write {
      m.tool_definitions()
    } else {
      tools::definitions(&MemoryAccess::read_only(), m.readable_regions())
    }
  }

  /// Runs a memory tool call (see [`tools::call`]).
  pub fn call(&self, name: &str, arguments: &str) -> String {
    let out = match self.lock() {
      Some(mut m) => tools::call(&mut m, name, arguments)
        .unwrap_or_else(|| format!("Error: {name} is not a memory tool.")),
      None => "Error: the memory is off in this session.".to_string(),
    };
    if tools::is_write_tool(name) {
      self.vectors_changed();
    }
    out
  }

  /// Takes a new snapshot of the index for the system prompt (a new
  /// conversation sees what the last one saved).
  pub fn refresh(&self) {
    if let Some(m) = self.lock() {
      let index = tools::index_section(&m, self.budget);
      *lock(&self.memory.index) = index;
    }
  }

  /// How many facts the index in the system prompt lists.
  pub fn facts_loaded(&self) -> usize {
    lock(&self.memory.index)
      .lines()
      .filter(|l| l.starts_with("- ["))
      .count()
  }

  /// The short line under the banner: `memory: 4 facts · instructions:
  /// CHOOK.md`. `None` when there is nothing worth a line.
  pub fn note(&self) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(m) = lock(&self.memory.migrated).clone() {
      parts.push(m);
    }
    if self.is_on() {
      let n = self.facts_loaded();
      if n > 0 {
        parts.push(format!(
          "memory: {n} fact{} (/memory)",
          if n == 1 { "" } else { "s" }
        ));
      }
    } else if let Some(why) = self.off_reason()
      && why.starts_with("cannot open")
    {
      parts.push(format!("memory off: {why}"));
    }
    if !self.instruction_files.is_empty() {
      parts.push(format!(
        "instructions: {}",
        self.instruction_files.join(", ")
      ));
    }
    if std::mem::take(
      &mut *self.fetching.lock().unwrap_or_else(|e| e.into_inner()),
    ) {
      parts.push(fetch_notice());
    }
    (!parts.is_empty()).then(|| parts.join(" · "))
  }

  /// The end of the session: nothing per run is kept, so nothing goes.
  pub fn end_session(&self) -> usize {
    self
      .lock()
      .and_then(|mut m| m.end_session().ok())
      .unwrap_or(0)
  }

  /// The workspace of a helper of this session, named `name` in
  /// `workspaces_dir`, as the helper itself sees it.
  pub fn helper_workspace(
    &self,
    name: &str,
    workspaces_dir: &Path,
  ) -> WorkspaceRef {
    WorkspaceRef::new(
      name,
      &canonical(&workspaces_dir.join(name)),
      self.project.iter().cloned().collect(),
    )
  }
}

/// Said once, the first time a session gets the local model.
pub fn fetch_notice() -> String {
  format!(
    "meaning search: getting the local model once ({} MB, in the \
     background; nothing is sent; [memory] embeddings = \"off\" declines \
     it)",
    embed::LOCAL_MODEL.total_bytes().div_ceil(1_000_000)
  )
}

fn wake_up(wake: &(Mutex<bool>, Condvar)) {
  *wake.0.lock().unwrap_or_else(|e| e.into_inner()) = true;
  wake.1.notify_all();
}

/// The background thread: whenever woken (and every minute), gives
/// facts without a current vector one, batch by batch. The memory is
/// locked only to find the facts and to store the vectors, not while a
/// provider computes them.
fn fill_forever(
  memory: &Mutex<Memory>,
  embedder: &dyn Embedder,
  wake: &(Mutex<bool>, Condvar),
) {
  loop {
    {
      let mut woken = wake.0.lock().unwrap_or_else(|e| e.into_inner());
      if !*woken {
        woken = wake
          .1
          .wait_timeout(woken, Duration::from_secs(60))
          .map(|(g, _)| g)
          .unwrap_or_else(|e| e.into_inner().0);
      }
      *woken = false;
    }
    for _ in 0..10_000 {
      let todo = {
        let m = memory.lock().unwrap_or_else(|e| e.into_inner());
        m.vector_todo(FILL_BATCH).unwrap_or_default()
      };
      if todo.is_empty() {
        break;
      }
      let texts: Vec<String> = todo.iter().map(|t| t.text.clone()).collect();
      let Ok(vectors) = embedder.passages(&texts) else {
        // Not ready, or the provider failed: try again when woken.
        break;
      };
      let items: Vec<(i64, u64, Vec<f32>)> = todo
        .iter()
        .zip(vectors)
        .map(|(t, v)| (t.id, t.hash, v))
        .collect();
      let mut m = memory.lock().unwrap_or_else(|e| e.into_inner());
      if m.store_vectors(embedder, &items).unwrap_or(0) == 0 {
        break;
      }
    }
  }
}

/// The context of a session in `root`, and the source its writes are
/// recorded under.
/// The context a session started in `root` (canonical) opens the memory
/// in: what `chook memory` uses to show the same layers as a chat there.
pub fn context_for(root: &Path) -> Context {
  context(root).0
}

fn context(root: &Path) -> (Context, String) {
  let helper = crate::helpers::is_helper();
  let named = std::env::var(WORKSPACE_ENV)
    .ok()
    .filter(|n| !n.trim().is_empty());
  let parent = root.parent().filter(|p| p.parent().is_some());
  let detected = parent
    .filter(|p| p.join(crate::workspace::META_FILE).is_file())
    .and_then(|p| p.file_name())
    .map(|n| n.to_string_lossy().into_owned());
  let workspace = match (named.or(detected), parent) {
    // A helper with several repositories is locked into the workspace
    // folder itself.
    (Some(name), _)
      if root
        .file_name()
        .is_some_and(|f| f.to_string_lossy() == name) =>
    {
      Some((name, root.to_path_buf()))
    }
    (Some(name), Some(dir)) => Some((name, dir.to_path_buf())),
    _ => None,
  };
  let ctx = match workspace {
    Some((name, dir)) => {
      let project = std::env::var_os(PROJECT_ENV)
        .filter(|_| helper)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute() && p.is_dir())
        .map(|p| ProjectRef::detect(&canonical(&p)))
        .unwrap_or_else(|| upstream_project(root));
      Context::workspace(WorkspaceRef::new(&name, &dir, vec![project]))
    }
    None => Context::project(ProjectRef::detect(root)),
  };
  let source = match (&ctx.workspace, helper) {
    (Some(ws), true) => ws.name.clone(),
    _ => MAIN_AGENT.to_string(),
  };
  let agent = match helper {
    true => std::env::var(AGENT_ENV)
      .ok()
      .filter(|n| !n.trim().is_empty())
      .unwrap_or_else(|| source.clone()),
    false => MAIN_AGENT.to_string(),
  };
  (ctx.with_agent(&agent), source)
}

/// The project a clone in a workspace belongs to: the repository its
/// `origin` points at when that is a local folder (`git clone --local`),
/// else the clone itself.
pub fn upstream_project(root: &Path) -> ProjectRef {
  let local = origin_url(root).and_then(|url| {
    let path = PathBuf::from(url.strip_prefix("file://").unwrap_or(&url));
    (path.is_absolute() && path.join(".git").exists()).then_some(path)
  });
  match local {
    Some(path) => ProjectRef::detect(&canonical(&path)),
    None => ProjectRef::detect(root),
  }
}

/// How an instruction file is named to the user: relative to the
/// project for the repository's, with `~` for the home folder otherwise.
fn shown_path(path: &Path, trust: Trust, root: &Path) -> String {
  if trust == Trust::Repository
    && let Ok(rel) = path.strip_prefix(root)
  {
    return rel.display().to_string();
  }
  if let Some(home) = crate::paths::home_dir()
    && let Some(rel) = crate::paths::below(path, &home)
  {
    return format!("~/{}", rel.display());
  }
  path.display().to_string()
}

#[cfg(test)]
mod tests {
  use super::*;

  fn settings() -> MemorySettings {
    MemorySettings {
      enabled: true,
      instructions: true,
      budget: 4_000,
      off: None,
      embeddings: crate::settings::Embeddings::Off,
      sources: Default::default(),
    }
  }

  #[test]
  fn a_clone_in_a_workspace_shares_its_source_project() {
    let tmp = tempfile::tempdir().unwrap();
    let base = canonical(tmp.path());
    let main = base.join("main");
    std::fs::create_dir_all(main.join(".git")).unwrap();
    std::fs::write(
      main.join(".git/config"),
      "[remote \"origin\"]\n  url = https://example.org/me/main.git\n",
    )
    .unwrap();
    let ws = base.join("ws/main-fix");
    let clone = ws.join("main");
    std::fs::create_dir_all(clone.join(".git")).unwrap();
    std::fs::write(
      clone.join(".git/config"),
      format!("[remote \"origin\"]\n  url = {}\n", main.display()),
    )
    .unwrap();
    std::fs::write(ws.join(crate::workspace::META_FILE), "{}").unwrap();
    let (ctx, source) = context(&clone);
    let w = ctx.workspace.expect("a workspace");
    assert_eq!(w.name, "main-fix");
    assert_eq!(w.dir, ws);
    assert_eq!(w.projects[0].root, main);
    assert_eq!(
      w.projects[0].remote.as_deref(),
      Some("https://example.org/me/main.git")
    );
    assert_eq!(source, "main");
    assert_eq!(ctx.agent.as_deref(), Some("main"));
    // The main checkout itself is a plain project session.
    let (ctx, _) = context(&main);
    assert!(ctx.workspace.is_none());
    assert_eq!(ctx.project.unwrap().root, main);
  }

  #[test]
  fn opens_with_instructions_index_and_agent_notes() {
    let tmp = tempfile::tempdir().unwrap();
    let base = canonical(tmp.path());
    let root = base.join("proj");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("CHOOK.md"), "Use tabs.").unwrap();
    // The user's own CHOOK.md, in a config folder of the test's.
    let config = base.join("config");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("CHOOK.md"), "Answer briefly.").unwrap();
    let data = base.join("data");
    let open = |s: &MemorySettings| {
      SessionMemory::open_in(s, Some(&config), &root, &root, &data)
    };
    let m = open(&settings());
    assert!(m.is_on(), "{:?}", m.off);
    assert_eq!(m.dir.as_deref(), Some(data.join("memory").as_path()));
    assert!(m.instructions().contains("Use tabs."));
    assert!(m.instructions().contains("from the repository (CHOOK.md)"));
    assert!(m.instructions().contains("Answer briefly."));
    assert_eq!(m.instruction_files.len(), 2, "{:?}", m.instruction_files);
    assert!(Path::new(&m.instruction_files[0]).ends_with("config/CHOOK.md"));
    assert_eq!(m.instruction_files[1], "CHOOK.md");
    assert_eq!(m.facts_loaded(), 0);
    let saved = m.call(
      "remember",
      r#"{"name":"uses-tabs","description":"The project indents with tabs",
          "body":"x"}"#,
    );
    assert!(saved.starts_with("Saved [uses-tabs]"), "{saved}");
    let note = m.call(
      "remember",
      r#"{"name":"my-way","description":"Diff before committing","body":"",
          "region":"agent"}"#,
    );
    assert!(note.contains("in agent main"), "{note}");
    // The snapshot changes only on refresh.
    assert!(!m.prompt(true).contains("uses-tabs"));
    m.refresh();
    assert!(m.prompt(true).contains("[uses-tabs]"));
    assert!(m.prompt(true).contains("[my-way]"));
    assert_eq!(m.facts_loaded(), 2);
    assert!(m.prompt(false).contains("can only read the memory"));
    let names = |defs: Vec<Value>| -> Vec<String> {
      defs
        .iter()
        .map(|d| d["function"]["name"].as_str().unwrap().to_string())
        .collect()
    };
    assert!(names(m.definitions(true)).contains(&"remember".to_string()));
    assert_eq!(names(m.definitions(false)), ["recall", "memory_get"]);
    let note = m.note().unwrap();
    assert!(
      note.starts_with("memory: 2 facts (/memory) · instructions: ")
        && note.ends_with(&format!("{}, CHOOK.md", m.instruction_files[0])),
      "{note}"
    );
    assert_eq!(m.end_session(), 0);
    let off = MemorySettings {
      enabled: false,
      instructions: false,
      off: Some("--no-memory".into()),
      ..settings()
    };
    let m = open(&off);
    assert!(!m.is_on() && m.instructions().is_empty());
    assert!(m.prompt(true).is_empty() && m.definitions(true).is_empty());
    assert_eq!(m.off.as_deref(), Some("--no-memory"));
    assert_eq!(m.note(), None);
  }

  #[test]
  fn a_memory_that_needs_new_layers_opens_when_first_needed() {
    // Creating a layer flushes some twenty files; on a busy disk the
    // first session of a project waited a minute before it could
    // answer. Now nothing is created before the session is up.
    let tmp = tempfile::tempdir().unwrap();
    let base = canonical(tmp.path());
    let root = base.join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let data = base.join("data");
    let open =
      || SessionMemory::open_in(&settings(), Some(&base), &root, &root, &data);
    let global = data.join("memory").join("global").join("layer.json");
    let m = open();
    assert!(m.is_on() && !m.ready(), "{:?}", m.off_reason());
    assert!(!global.exists(), "no layer created yet");
    // Landlock is given the folder all the same.
    assert_eq!(m.dir.as_deref(), Some(data.join("memory").as_path()));
    assert!(data.join("memory").is_dir());
    // Opened in the background after the lock; what needs it waits.
    m.start_with(embed::Fetch::Never, None);
    assert!(m.lock().is_some());
    assert!(m.ready() && global.exists());
    drop(m);
    // Next time everything is there: opened at once, as before.
    let m = open();
    assert!(m.ready());
    assert!(m.lock().is_some());
  }

  #[test]
  fn getting_the_model_is_said_once_and_only_when_it_can_be_had() {
    let tmp = tempfile::tempdir().unwrap();
    let base = canonical(tmp.path());
    let root = base.join("proj");
    std::fs::create_dir_all(&root).unwrap();
    let data = base.join("data");
    let local = MemorySettings {
      embeddings: Embeddings::Local,
      ..settings()
    };
    let open =
      || SessionMemory::open_in(&local, Some(&base), &root, &root, &data);
    // It cannot be had: nothing said.
    let m = open();
    m.start_with(embed::Fetch::Never, None);
    assert!(m.note().is_none_or(|n| !n.contains("meaning search")));
    // Fetched elsewhere (here: never arrives, as no one fetches it).
    let m = open();
    m.start_with(embed::Fetch::Via(Arc::new(|| Ok(()))), None);
    let note = m.note().unwrap();
    assert!(note.contains("getting the local model once"), "{note}");
    assert!(note.contains("embeddings = \"off\" declines it"), "{note}");
    assert!(m.note().is_none_or(|n| !n.contains("meaning search")));
    // Switched off: no download at all.
    let off = MemorySettings {
      embeddings: Embeddings::Off,
      ..settings()
    };
    let m = SessionMemory::open_in(&off, Some(&base), &root, &root, &data);
    m.start_with(embed::Fetch::Direct, None);
    assert!(m.note().is_none_or(|n| !n.contains("meaning search")));
  }
}
