//! MCP: chook as a client of Model Context Protocol servers, whose tools
//! the model gets next to the file tools.
//!
//! - [`config`]: the servers of the user's config (`[mcp.servers.NAME]`)
//!   and of the project's `.mcp.json` (Claude Code's format).
//! - [`state`]: the user's approvals of a project's servers, servers
//!   switched off per project, the protocol era a server spoke.
//! - [`host`]: what starts and reaches the servers; inside the engine's
//!   process without the lock, else `chook __mcp-host` (the locked engine
//!   can start no program and reach only the provider's port).
//! - [`confine`]: the Landlock fence of a stdio server.
//! - [`http`]: Streamable HTTP.
//! - [`schema`]: tool names and input schemas both providers take.
//! - [`content`]: results for the model (text, images, links).
//!
//! This module is the protocol: [`Mcp`] speaks JSON-RPC with each server
//! through the host. It speaks the current revision, 2026-07-28 (every
//! request carries its version, client info and capabilities in
//! `_meta`; `server/discover` tells what a server speaks), and the
//! handshake revisions before it (`initialize`, from 2024-11-05 to
//! 2025-11-25), finding out which one a server speaks as the spec
//! describes: a `server/discover` probe, and `initialize` when the answer
//! is not a modern one. The era is kept per definition (see [`state`]).
//! chook declares no client capabilities: no sampling, no elicitation, no
//! roots; a server that needs them gets an error.
//!
//! The agent decides the calls (permission class `mcp`, see
//! [`crate::permissions`]), runs them through [`Mcp::call_tool`], and
//! audits them like every other call.

pub mod config;
pub mod confine;
pub mod content;
pub mod host;
pub mod http;
pub mod schema;
pub mod state;

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chook_protocol as p;
use serde_json::{Value, json};
use tokio::sync::{Notify, oneshot};

use crate::events::{Interrupt, SharedSink};
use config::{Defs, Origin, ServerDef};
use host::{Event as HostEvent, Link, Request as HostRequest};
use state::State;

/// The revision chook speaks first.
pub const MODERN: &str = "2026-07-28";
/// The handshake revisions chook speaks too, newest first.
pub const LEGACY: [&str; 4] =
  ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];
/// Error codes only modern servers send (header mismatch, a missing
/// client capability, an unsupported version).
const MODERN_ERRORS: [i64; 3] = [-32020, -32021, -32022];
/// How long the `server/discover` probe waits for a stdio server before
/// taking it for a legacy one.
const PROBE_WAIT: Duration = Duration::from_secs(10);
/// How long the handshake and the lists may take.
const SETUP_WAIT: Duration = Duration::from_secs(60);
/// Most pages of a list.
const MAX_PAGES: usize = 20;
/// Restarts after a crash within [`RESTART_WINDOW`].
const MAX_RESTARTS: usize = 3;
const RESTART_WINDOW: Duration = Duration::from_secs(600);
/// The log, below the data folder, and its size before it is rotated.
const LOG_FILE: &str = "mcp/mcp.log";
const LOG_MAX: u64 = 2 * 1024 * 1024;
/// stderr lines kept per server for the error of a crash.
const STDERR_TAIL: usize = 20;
/// The tools that read a server's resources.
pub const READ_RESOURCE: &str = "mcp_read_resource";
pub const LIST_RESOURCES: &str = "mcp_list_resources";

/// Whether `name` is a tool of an MCP server (or one of chook's resource
/// tools).
pub fn is_tool(name: &str) -> bool {
  name.starts_with("mcp__") || name == READ_RESOURCE || name == LIST_RESOURCES
}

/// Which protocol a server speaks.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Era {
  Modern(String),
  Legacy(String),
}

impl Era {
  fn version(&self) -> &str {
    match self {
      Era::Modern(v) | Era::Legacy(v) => v,
    }
  }

  fn text(&self) -> String {
    match self {
      Era::Modern(v) => format!("modern {v}"),
      Era::Legacy(v) => format!("legacy {v}"),
    }
  }

  fn parse(text: &str) -> Option<Era> {
    let (kind, v) = text.split_once(' ')?;
    match kind {
      "modern" if v == MODERN => Some(Era::Modern(v.into())),
      "legacy" if LEGACY.contains(&v) => Some(Era::Legacy(v.into())),
      _ => None,
    }
  }
}

/// What came back for a request.
#[derive(Debug, Clone)]
enum Reply {
  Result(Value),
  Error {
    code: i64,
    message: String,
    data: Value,
  },
  /// The HTTP request failed (status 0: no connection).
  Http(u16, String),
  /// The server ended, or chook stopped waiting.
  Gone(String),
  Timeout,
  Cancelled,
}

impl Reply {
  fn describe(&self) -> String {
    match self {
      Reply::Result(_) => "done".into(),
      Reply::Error { code, message, .. } => format!("{message} ({code})"),
      Reply::Http(0, e) => format!("cannot reach the server: {e}"),
      Reply::Http(s, b) => {
        let b: String = b.chars().take(300).collect();
        format!("HTTP {s}: {}", b.trim())
      }
      Reply::Gone(why) => why.clone(),
      Reply::Timeout => "no answer in time".into(),
      Reply::Cancelled => "cancelled".into(),
    }
  }

  /// A modern error, from either transport.
  fn modern_error(&self) -> Option<(i64, Value)> {
    match self {
      Reply::Error { code, data, .. } if MODERN_ERRORS.contains(code) => {
        Some((*code, data.clone()))
      }
      Reply::Http(_, body) => {
        let v: Value = serde_json::from_str(body).ok()?;
        let code = v["error"]["code"].as_i64()?;
        MODERN_ERRORS
          .contains(&code)
          .then(|| (code, v["error"]["data"].clone()))
      }
      _ => None,
    }
  }
}

/// A tool of a server, as the model sees it.
#[derive(Debug, Clone)]
pub struct Tool {
  /// The server's name for it.
  pub name: String,
  /// `mcp__<server>__<tool>`.
  pub model_name: String,
  pub title: Option<String>,
  pub description: String,
  /// The schema as sanitized for the providers.
  pub schema: Value,
  /// Marked read-only, by a server whose marks are believed.
  pub read_only: bool,
  /// `x-mcp-header` parameters: (property path, header name).
  headers: Vec<(Vec<String>, String)>,
}

#[derive(Debug, Clone)]
struct Resource {
  uri: String,
  name: String,
  mime: Option<String>,
  description: Option<String>,
}

/// Where a server stands, with why.
#[derive(Debug, Clone, PartialEq)]
enum Phase {
  NeedsApproval,
  Off(String),
  Starting,
  Ready,
  Failed(String),
}

#[derive(Debug)]
struct ServerState {
  phase: Phase,
  era: Option<Era>,
  capabilities: Value,
  info: Option<String>,
  instructions: Option<String>,
  tools: Vec<Tool>,
  resources: Vec<Resource>,
  prompts: Vec<p::McpPromptInfo>,
  confinement: Option<String>,
  /// Restarts after crashes, for the limit.
  restarts: Vec<Instant>,
  stderr: VecDeque<String>,
  /// Answer of the host to a start.
  starting: Option<oneshot::Sender<Result<String, String>>>,
}

/// One server of the session.
pub struct Server {
  pub def: ServerDef,
  st: Mutex<ServerState>,
  pending: Mutex<HashMap<i64, oneshot::Sender<Reply>>>,
  next_id: AtomicI64,
  /// Counts starts, so that a late event of an earlier run is ignored.
  generation: AtomicU64,
}

/// The MCP servers of a session.
pub struct Mcp {
  defs: Defs,
  root: PathBuf,
  state: State,
  servers: Vec<Arc<Server>>,
  link: Mutex<Option<Arc<dyn Link>>>,
  sink: Mutex<SharedSink>,
  log: Log,
  rt: Mutex<Option<tokio::runtime::Handle>>,
  /// Fires whenever a server's phase changes.
  changed: Notify,
  /// Model names in use, for unique names.
  names: Mutex<BTreeSet<String>>,
}

/// How the servers are reached, prepared before the lock.
pub enum Plan {
  /// No servers, or none that could run.
  None,
  /// A host inside this process (no lock).
  InProcess(host::Setup),
  /// A host in its own process, started before the lock.
  Process(host::Process),
}

/// Appends to `<data dir>/mcp/mcp.log`.
#[derive(Debug, Clone)]
struct Log {
  path: Option<PathBuf>,
  lock: Arc<Mutex<()>>,
}

impl Log {
  fn line(&self, server: &str, text: &str) {
    let Some(path) = &self.path else { return };
    let _guard = self.lock.lock();
    if let Some(dir) = path.parent() {
      let _ = std::fs::create_dir_all(dir);
    }
    if std::fs::metadata(path).is_ok_and(|m| m.len() > LOG_MAX) {
      let _ = std::fs::rename(path, path.with_extension("log.1"));
    }
    let time = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
    let who = if server.is_empty() { "-" } else { server };
    if let Ok(mut f) = std::fs::OpenOptions::new()
      .create(true)
      .append(true)
      .open(path)
    {
      let _ = writeln!(f, "{time} {who}: {}", text.replace('\n', " | "));
    }
  }
}

/// What a call gave.
#[derive(Debug, Default)]
pub struct Called {
  pub output: content::Output,
  /// The call did not complete (an error of the server or the
  /// connection, a timeout); the text says why.
  pub failed: bool,
  /// The user stopped it.
  pub cancelled: bool,
}

fn client_info() -> Value {
  json!({"name": "chook", "version": env!("CARGO_PKG_VERSION")})
}

fn plural(n: usize, one: &str, many: &str) -> String {
  if n == 1 {
    format!("1 {one}")
  } else {
    format!("{n} {many}")
  }
}

impl Mcp {
  /// The servers of a session in `root` (canonical), with their state in
  /// `data_dir`. Nothing runs yet: see [`Mcp::plan`] and [`Mcp::connect`].
  pub fn new(defs: Defs, root: &Path, data_dir: Option<&Path>) -> Mcp {
    let state = State::new(data_dir, root);
    let servers = defs
      .servers
      .iter()
      .map(|d| {
        let phase = if !d.enabled {
          Phase::Off("enabled = false in the config".into())
        } else if state.disabled(&d.name) {
          Phase::Off("switched off in this project (/mcp)".into())
        } else if d.origin == Origin::Project
          && !state.approved(&d.name, &d.fingerprint)
        {
          Phase::NeedsApproval
        } else {
          Phase::Starting
        };
        Arc::new(Server {
          def: d.clone(),
          st: Mutex::new(ServerState {
            phase,
            era: None,
            capabilities: Value::Null,
            info: None,
            instructions: None,
            tools: Vec::new(),
            resources: Vec::new(),
            prompts: Vec::new(),
            confinement: None,
            restarts: Vec::new(),
            stderr: VecDeque::new(),
            starting: None,
          }),
          pending: Mutex::new(HashMap::new()),
          next_id: AtomicI64::new(1),
          generation: AtomicU64::new(0),
        })
      })
      .collect();
    Mcp {
      root: root.to_path_buf(),
      state,
      servers,
      link: Mutex::new(None),
      sink: Mutex::new(SharedSink::default()),
      log: Log {
        path: data_dir.map(|d| d.join(LOG_FILE)),
        lock: Arc::new(Mutex::new(())),
      },
      rt: Mutex::new(None),
      changed: Notify::new(),
      names: Mutex::new(BTreeSet::new()),
      defs,
    }
  }

  /// The setup a host gets: the definitions and chook's own files.
  pub fn host_setup(&self, protected: Vec<PathBuf>) -> host::Setup {
    host::Setup {
      root: self.root.clone(),
      servers: self.defs.servers.clone(),
      protected,
      folders: Vec::new(),
    }
  }

  /// Whether any server is to be started now or after an approval.
  pub fn wanted(&self) -> bool {
    !self.servers.is_empty()
  }

  /// Lines for the start of a session: servers that wait for approval,
  /// definitions that could not be used.
  pub fn startup_notes(&self) -> Vec<String> {
    let mut notes = Vec::new();
    let waiting: Vec<&str> = self
      .servers
      .iter()
      .filter(|s| s.phase() == Phase::NeedsApproval)
      .map(|s| s.def.name.as_str())
      .collect();
    if !waiting.is_empty() {
      notes.push(format!(
        "the project's .mcp.json has {} that {} not run until you approve \
         {}: {} (/mcp)",
        plural(waiting.len(), "MCP server", "MCP servers"),
        if waiting.len() == 1 { "does" } else { "do" },
        if waiting.len() == 1 { "it" } else { "them" },
        waiting.join(", ")
      ));
    }
    for p in &self.defs.problems {
      notes.push(format!("MCP server left out: {p}"));
    }
    notes
  }

  /// Connects to the host and starts the servers that may run. Call it
  /// inside the tokio runtime, after the lock.
  pub fn connect(self: &Arc<Self>, plan: Plan, sink: SharedSink) {
    *self.sink.lock().expect("sink") = sink;
    *self.rt.lock().expect("rt") = tokio::runtime::Handle::try_current().ok();
    let weak = Arc::downgrade(self);
    let emit: host::Emit = Arc::new(move |e| {
      if let Some(m) = weak.upgrade() {
        m.on_host(e);
      }
    });
    let link: Option<Arc<dyn Link>> = match plan {
      Plan::None => None,
      Plan::InProcess(setup) => match host::InProcess::start(setup, emit) {
        Ok(h) => Some(Arc::new(h)),
        Err(e) => {
          self.log.line("", &format!("{e:#}"));
          None
        }
      },
      Plan::Process(p) => {
        p.connect(emit);
        Some(Arc::new(p))
      }
    };
    let Some(link) = link else {
      for s in &self.servers {
        if s.phase() == Phase::Starting {
          self
            .set_phase(s, Phase::Failed("the MCP host is not running".into()));
        }
      }
      return;
    };
    *self.link.lock().expect("link") = Some(link);
    for s in &self.servers {
      if s.phase() == Phase::Starting {
        self.spawn_start(Arc::clone(s));
      }
    }
  }

  fn link(&self) -> Option<Arc<dyn Link>> {
    self.link.lock().expect("link").clone()
  }

  fn send(&self, req: HostRequest) {
    if let Some(l) = self.link() {
      l.send(req);
    }
  }

  fn server(&self, name: &str) -> Option<&Arc<Server>> {
    self.servers.iter().find(|s| s.def.name == name)
  }

  fn emit_server(&self, s: &Server) {
    let info = self.info(s);
    let sink = self.sink.lock().expect("sink").clone();
    sink.emit(p::Event::McpServer(info));
  }

  fn notice(&self, kind: p::NoticeKind, text: String) {
    let sink = self.sink.lock().expect("sink").clone();
    sink.notice(kind, text);
  }

  fn set_phase(&self, s: &Server, phase: Phase) {
    {
      let mut st = s.st.lock().expect("server");
      if st.phase == phase {
        return;
      }
      st.phase = phase.clone();
    }
    let text = match &phase {
      Phase::NeedsApproval => "waits for approval".to_string(),
      Phase::Off(why) => format!("off: {why}"),
      Phase::Starting => "starting".into(),
      Phase::Ready => "ready".into(),
      Phase::Failed(e) => format!("failed: {e}"),
    };
    self.log.line(&s.def.name, &text);
    self.changed.notify_waiters();
    self.emit_server(s);
  }

  fn spawn_start(self: &Arc<Self>, s: Arc<Server>) {
    let rt = self.rt.lock().expect("rt").clone();
    let this = Arc::clone(self);
    let job = async move { this.start_server(&s).await };
    match rt {
      Some(rt) => {
        rt.spawn(job);
      }
      None => {
        std::thread::spawn(move || {
          if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
          {
            rt.block_on(job);
          }
        });
      }
    }
  }

  /// Starts a server and sets it up: the era, the lists.
  async fn start_server(self: &Arc<Self>, s: &Arc<Server>) {
    let generation = s.generation.fetch_add(1, Ordering::SeqCst) + 1;
    let (tx, rx) = oneshot::channel();
    {
      let mut st = s.st.lock().expect("server");
      st.starting = Some(tx);
      st.era = None;
      st.resources.clear();
      st.prompts.clear();
      st.stderr.clear();
    }
    self.drop_tools(s);
    self.set_phase(s, Phase::Starting);
    self
      .log
      .line(&s.def.name, &format!("start: {}", s.def.describe()));
    self.send(HostRequest::Start {
      server: s.def.name.clone(),
    });
    let started = tokio::time::timeout(SETUP_WAIT, rx).await;
    let confinement = match started {
      Ok(Ok(Ok(c))) => c,
      Ok(Ok(Err(e))) => {
        self.notice(
          p::NoticeKind::Warning,
          format!("MCP server {} did not start: {e}", s.def.name),
        );
        return self.set_phase(s, Phase::Failed(e));
      }
      _ => {
        return self
          .set_phase(s, Phase::Failed("the MCP host did not answer".into()));
      }
    };
    s.st.lock().expect("server").confinement = Some(confinement);
    match self.setup(s).await {
      Ok(()) => {
        if s.generation.load(Ordering::SeqCst) == generation {
          self.set_phase(s, Phase::Ready);
        }
      }
      Err(e) => {
        if s.generation.load(Ordering::SeqCst) == generation {
          self.send(HostRequest::Stop {
            server: s.def.name.clone(),
          });
          let tail = self.stderr_tail(s);
          let why = format!("{e}{tail}");
          self.notice(
            p::NoticeKind::Warning,
            format!("MCP server {} did not start: {why}", s.def.name),
          );
          self.set_phase(s, Phase::Failed(why));
        }
      }
    }
  }

  fn stderr_tail(&self, s: &Server) -> String {
    let st = s.st.lock().expect("server");
    match st.stderr.back() {
      Some(l) => format!(" (it said: {l})"),
      None => String::new(),
    }
  }

  /// The era, then tools, resources and prompts.
  async fn setup(&self, s: &Arc<Server>) -> Result<(), String> {
    let cached = self
      .state
      .era(&s.def.fingerprint)
      .and_then(|e| Era::parse(&e));
    let era = match cached {
      Some(e) => match self.handshake(s, &e).await {
        Ok(()) => e,
        // The server changed (an update): find out again.
        Err(_) => self.detect(s).await?,
      },
      None => self.detect(s).await?,
    };
    let _ = self.state.set_era(&s.def.fingerprint, Some(&era.text()));
    self.list_all(s).await
  }

  /// Finds out which revision the server speaks and does its handshake.
  async fn detect(&self, s: &Arc<Server>) -> Result<Era, String> {
    s.st.lock().expect("server").era = Some(Era::Modern(MODERN.into()));
    let wait = if s.def.is_http() {
      SETUP_WAIT
    } else {
      PROBE_WAIT
    };
    let reply = self.request(s, "server/discover", json!({}), wait).await;
    let legacy_version = |supported: &[&str]| {
      LEGACY
        .iter()
        .find(|v| supported.contains(v))
        .map(|v| v.to_string())
    };
    let era = match &reply {
      Reply::Result(r) => {
        let supported: Vec<&str> = r["supportedVersions"]
          .as_array()
          .into_iter()
          .flatten()
          .filter_map(Value::as_str)
          .collect();
        if supported.contains(&MODERN) || supported.is_empty() {
          self.take_server_info(s, r);
          return Ok(Era::Modern(MODERN.into()));
        }
        match legacy_version(&supported) {
          Some(v) => Era::Legacy(v),
          None => {
            return Err(format!(
              "it speaks MCP {} only; chook speaks {MODERN} and {}",
              supported.join(", "),
              LEGACY.join(", ")
            ));
          }
        }
      }
      Reply::Http(0, e) => return Err(format!("cannot reach it: {e}")),
      Reply::Gone(why) => return Err(why.clone()),
      other => match other.modern_error() {
        Some((-32022, data)) => {
          let supported: Vec<&str> = data["supported"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect();
          match legacy_version(&supported) {
            Some(v) => Era::Legacy(v),
            None => {
              return Err(format!(
                "it speaks MCP {} only",
                supported.join(", ")
              ));
            }
          }
        }
        Some((code, _)) => {
          return Err(format!("it refused the first request ({code})"));
        }
        None => Era::Legacy(LEGACY[0].into()),
      },
    };
    self.handshake(s, &era).await?;
    Ok(era)
  }

  /// `initialize` for a legacy server (and nothing for a modern one,
  /// except the discover call that brings its instructions).
  async fn handshake(&self, s: &Arc<Server>, era: &Era) -> Result<(), String> {
    s.st.lock().expect("server").era = Some(era.clone());
    match era {
      Era::Modern(_) => {
        let r = self
          .request(s, "server/discover", json!({}), SETUP_WAIT)
          .await;
        match r {
          Reply::Result(r) => {
            self.take_server_info(s, &r);
            Ok(())
          }
          other => Err(other.describe()),
        }
      }
      Era::Legacy(v) => {
        let params = json!({
          "protocolVersion": v,
          "capabilities": {},
          "clientInfo": client_info(),
        });
        let r = self.request(s, "initialize", params, SETUP_WAIT).await;
        let Reply::Result(r) = r else {
          return Err(format!("initialize: {}", r.describe()));
        };
        let agreed = r["protocolVersion"].as_str().unwrap_or("");
        if !LEGACY.contains(&agreed) {
          return Err(format!(
            "it answered with MCP version `{agreed}`, which chook does not \
             speak"
          ));
        }
        s.st.lock().expect("server").era = Some(Era::Legacy(agreed.into()));
        self.take_server_info(s, &r);
        self.notify(s, "notifications/initialized", json!({}));
        Ok(())
      }
    }
  }

  fn take_server_info(&self, s: &Server, r: &Value) {
    let info = r["serverInfo"]
      .as_object()
      .or_else(|| r["_meta"]["io.modelcontextprotocol/serverInfo"].as_object())
      .map(|i| {
        let name = i.get("name").and_then(Value::as_str).unwrap_or("?");
        match i.get("version").and_then(Value::as_str) {
          Some(v) => format!("{name} {v}"),
          None => name.to_string(),
        }
      });
    let mut st = s.st.lock().expect("server");
    st.capabilities = r["capabilities"].clone();
    st.info = info;
    st.instructions = r["instructions"]
      .as_str()
      .filter(|t| !t.trim().is_empty())
      .map(|t| t.chars().take(2000).collect());
  }

  /// All pages of `method`'s `key` list.
  async fn list_pages(
    &self,
    s: &Arc<Server>,
    method: &str,
    key: &str,
  ) -> Result<Vec<Value>, String> {
    let mut all = Vec::new();
    let mut cursor: Option<String> = None;
    for _ in 0..MAX_PAGES {
      let params = match &cursor {
        Some(c) => json!({ "cursor": c }),
        None => json!({}),
      };
      match self.request(s, method, params, SETUP_WAIT).await {
        Reply::Result(r) => {
          all.extend(r[key].as_array().cloned().unwrap_or_default());
          match r["nextCursor"].as_str() {
            Some(c) if !c.is_empty() => cursor = Some(c.to_string()),
            _ => return Ok(all),
          }
        }
        other => return Err(format!("{method}: {}", other.describe())),
      }
    }
    Ok(all)
  }

  async fn list_all(&self, s: &Arc<Server>) -> Result<(), String> {
    let caps = s.st.lock().expect("server").capabilities.clone();
    let has = |k: &str| caps.is_null() || !caps[k].is_null();
    if has("tools") {
      let raw = self.list_pages(s, "tools/list", "tools").await?;
      let tools = self.tools_of(s, &raw);
      s.st.lock().expect("server").tools = tools;
    }
    if !caps["resources"].is_null() {
      // A server that fails to list its resources keeps its tools.
      if let Ok(raw) = self.list_pages(s, "resources/list", "resources").await {
        let list = raw
          .iter()
          .filter_map(|r| {
            Some(Resource {
              uri: r["uri"].as_str()?.to_string(),
              name: r["name"].as_str().unwrap_or("").to_string(),
              mime: r["mimeType"].as_str().map(str::to_string),
              description: r["description"].as_str().map(str::to_string),
            })
          })
          .collect();
        s.st.lock().expect("server").resources = list;
      }
    }
    if !caps["prompts"].is_null()
      && let Ok(raw) = self.list_pages(s, "prompts/list", "prompts").await
    {
      let list = raw
        .iter()
        .filter_map(|p| {
          Some(p::McpPromptInfo {
            name: p["name"].as_str()?.to_string(),
            description: p["description"].as_str().unwrap_or("").into(),
            arguments: p["arguments"]
              .as_array()
              .into_iter()
              .flatten()
              .filter_map(|a| {
                Some(p::McpPromptArg {
                  name: a["name"].as_str()?.to_string(),
                  description: a["description"].as_str().unwrap_or("").into(),
                  required: a["required"].as_bool().unwrap_or(false),
                })
              })
              .collect(),
          })
        })
        .collect();
      s.st.lock().expect("server").prompts = list;
    }
    Ok(())
  }

  /// Forgets a server's tools and frees their names.
  fn drop_tools(&self, s: &Server) {
    let old = std::mem::take(&mut s.st.lock().expect("server").tools);
    let mut names = self.names.lock().expect("names");
    for t in old {
      names.remove(&t.model_name);
    }
  }

  /// The tools of a `tools/list`, named for the model.
  fn tools_of(&self, s: &Server, raw: &[Value]) -> Vec<Tool> {
    let mut names = self.names.lock().expect("names");
    // This server's earlier names are free again.
    let old: Vec<String> = s
      .st
      .lock()
      .expect("server")
      .tools
      .iter()
      .map(|t| t.model_name.clone())
      .collect();
    for n in old {
      names.remove(&n);
    }
    let mut out = Vec::new();
    for t in raw {
      let Some(name) = t["name"].as_str().filter(|n| !n.is_empty()) else {
        continue;
      };
      let input = t.get("inputSchema").cloned().unwrap_or(json!({}));
      let headers = match header_params(&input) {
        Ok(h) => h,
        Err(why) if s.def.is_http() => {
          self.log.line(
            &s.def.name,
            &format!("tool {name} left out: x-mcp-header {why}"),
          );
          continue;
        }
        Err(_) => Vec::new(),
      };
      let model_name = schema::tool_name(&s.def.key, name, &names);
      names.insert(model_name.clone());
      let read_only = s.def.trust_annotations
        && t["annotations"]["readOnlyHint"].as_bool() == Some(true);
      out.push(Tool {
        name: name.to_string(),
        model_name,
        title: t["title"]
          .as_str()
          .or_else(|| t["annotations"]["title"].as_str())
          .map(str::to_string),
        description: t["description"].as_str().unwrap_or("").to_string(),
        schema: schema::sanitize(&input),
        read_only,
        headers,
      });
    }
    out
  }

  /// Sends a request and waits for its answer.
  async fn request(
    &self,
    s: &Arc<Server>,
    method: &str,
    params: Value,
    wait: Duration,
  ) -> Reply {
    self.request_with(s, method, params, wait, None, None).await
  }

  async fn request_with(
    &self,
    s: &Arc<Server>,
    method: &str,
    mut params: Value,
    wait: Duration,
    interrupt: Option<&Interrupt>,
    tool: Option<&Tool>,
  ) -> Reply {
    let id = s.next_id.fetch_add(1, Ordering::SeqCst);
    let era = s.st.lock().expect("server").era.clone();
    if let Some(Era::Modern(v)) = &era
      && let Some(obj) = params.as_object_mut()
    {
      obj.insert(
        "_meta".into(),
        json!({
          "io.modelcontextprotocol/protocolVersion": v,
          "io.modelcontextprotocol/clientInfo": client_info(),
          "io.modelcontextprotocol/clientCapabilities": {},
        }),
      );
    }
    let mut headers = BTreeMap::new();
    if s.def.is_http() {
      if let Some(e) = &era {
        // 2025-03-26 had no version header.
        if e.version() != "2025-03-26" {
          headers.insert("MCP-Protocol-Version".into(), e.version().into());
        }
      }
      if let Some(Era::Modern(_)) = &era {
        headers.insert("Mcp-Method".into(), method.into());
        let name = params["name"].as_str().or_else(|| params["uri"].as_str());
        if let Some(n) = name
          && matches!(method, "tools/call" | "resources/read" | "prompts/get")
        {
          headers.insert("Mcp-Name".into(), http::header_value(n));
        }
        if let Some(t) = tool {
          for (path, h) in &t.headers {
            let mut v = &params["arguments"];
            for k in path {
              v = &v[k];
            }
            let text = match v {
              Value::String(s) => Some(s.clone()),
              Value::Bool(b) => Some(b.to_string()),
              Value::Number(n) if n.is_i64() || n.is_u64() => {
                Some(n.to_string())
              }
              _ => None,
            };
            if let Some(text) = text {
              headers
                .insert(format!("Mcp-Param-{h}"), http::header_value(&text));
            }
          }
        }
      }
    }
    let message = json!({
      "jsonrpc": "2.0",
      "id": id,
      "method": method,
      "params": params,
    });
    let (tx, rx) = oneshot::channel();
    s.pending.lock().expect("pending").insert(id, tx);
    self.send(HostRequest::Send {
      server: s.def.name.clone(),
      message,
      headers,
    });
    let never = Interrupt::default();
    let interrupt = interrupt.unwrap_or(&never);
    let reply = tokio::select! {
      r = rx => r.unwrap_or(Reply::Gone("the server ended".into())),
      _ = tokio::time::sleep(wait) => Reply::Timeout,
      _ = interrupt.wait() => Reply::Cancelled,
    };
    if matches!(reply, Reply::Timeout | Reply::Cancelled) {
      s.pending.lock().expect("pending").remove(&id);
      let reason = if matches!(reply, Reply::Timeout) {
        "timed out"
      } else {
        "the user stopped it"
      };
      self.cancel(s, id, reason);
    }
    reply
  }

  /// Tells the server to stop working on request `id`.
  fn cancel(&self, s: &Server, id: i64, reason: &str) {
    let legacy_http = s.def.is_http()
      && matches!(s.st.lock().expect("server").era, Some(Era::Legacy(_)));
    if !s.def.is_http() || legacy_http {
      self.notify(
        s,
        "notifications/cancelled",
        json!({"requestId": id, "reason": reason}),
      );
    }
    if s.def.is_http() {
      self.send(HostRequest::Cancel {
        server: s.def.name.clone(),
        id: json!(id),
      });
    }
  }

  fn notify(&self, s: &Server, method: &str, params: Value) {
    let mut headers = BTreeMap::new();
    if s.def.is_http()
      && let Some(e) = &s.st.lock().expect("server").era
      && e.version() != "2025-03-26"
    {
      headers.insert("MCP-Protocol-Version".into(), e.version().into());
    }
    self.send(HostRequest::Send {
      server: s.def.name.clone(),
      message: json!({"jsonrpc": "2.0", "method": method, "params": params}),
      headers,
    });
  }

  /// What the host reports.
  fn on_host(self: &Arc<Self>, e: HostEvent) {
    if matches!(e, HostEvent::Ready) {
      return;
    }
    let name = e.server().to_string();
    let Some(s) = self.server(&name).cloned() else {
      if let HostEvent::Log { text, .. } = &e {
        self.log.line("", text);
      }
      return;
    };
    match e {
      HostEvent::Ready => {}
      HostEvent::Started { confinement, .. } => {
        self.log.line(&name, &format!("running; {confinement}"));
        if let Some(tx) = s.st.lock().expect("server").starting.take() {
          let _ = tx.send(Ok(confinement));
        }
      }
      HostEvent::Failed { error, .. } => {
        self.log.line(&name, &format!("cannot start: {error}"));
        if let Some(tx) = s.st.lock().expect("server").starting.take() {
          let _ = tx.send(Err(error));
        }
      }
      HostEvent::Message { message, .. } => self.on_message(&s, message),
      HostEvent::HttpError {
        id, status, body, ..
      } => {
        self.log.line(
          &name,
          &format!(
            "HTTP {status}: {}",
            body.chars().take(300).collect::<String>()
          ),
        );
        if let Some(id) = id.as_ref().and_then(Value::as_i64)
          && let Some(tx) = s.pending.lock().expect("pending").remove(&id)
        {
          let _ = tx.send(Reply::Http(status, body));
        }
      }
      HostEvent::Undelivered { id, .. } => {
        if let Some(id) = id.as_ref().and_then(Value::as_i64)
          && let Some(tx) = s.pending.lock().expect("pending").remove(&id)
        {
          let _ = tx.send(Reply::Gone("the server is not running".into()));
        }
      }
      HostEvent::Stderr { line, .. } => {
        self.log.line(&name, &format!("stderr: {line}"));
        let mut st = s.st.lock().expect("server");
        if st.stderr.len() >= STDERR_TAIL {
          st.stderr.pop_front();
        }
        st.stderr.push_back(line);
      }
      HostEvent::Log { text, .. } => self.log.line(&name, &text),
      HostEvent::Exited { code, stopped, .. } => {
        self.on_exit(&s, code, stopped)
      }
    }
  }

  fn on_message(self: &Arc<Self>, s: &Arc<Server>, m: Value) {
    let method = m["method"].as_str().map(str::to_string);
    match (method, m.get("id").cloned()) {
      (None, Some(id)) => {
        let Some(id) = id.as_i64() else { return };
        let reply = if let Some(e) = m.get("error") {
          Reply::Error {
            code: e["code"].as_i64().unwrap_or(0),
            message: e["message"].as_str().unwrap_or("error").to_string(),
            data: e["data"].clone(),
          }
        } else {
          Reply::Result(m["result"].clone())
        };
        if let Some(tx) = s.pending.lock().expect("pending").remove(&id) {
          let _ = tx.send(reply);
        }
      }
      // A request of a legacy server: only ping is answered; chook
      // declared no capability that others need.
      (Some(method), Some(id)) => {
        let answer = if method == "ping" {
          json!({"jsonrpc": "2.0", "id": id, "result": {}})
        } else {
          self.log.line(
            &s.def.name,
            &format!("asked for {method}, which chook does not offer"),
          );
          json!({"jsonrpc": "2.0", "id": id, "error": {
            "code": -32601,
            "message": format!("chook does not support {method}"),
          }})
        };
        self.send(HostRequest::Send {
          server: s.def.name.clone(),
          message: answer,
          headers: BTreeMap::new(),
        });
      }
      (Some(method), None) => match method.as_str() {
        "notifications/tools/list_changed"
        | "notifications/prompts/list_changed"
        | "notifications/resources/list_changed" => {
          if s.phase() == Phase::Ready {
            let this = Arc::clone(self);
            let s = Arc::clone(s);
            if let Some(rt) = self.rt.lock().expect("rt").clone() {
              rt.spawn(async move {
                if this.list_all(&s).await.is_ok() {
                  this.log.line(&s.def.name, "lists refreshed");
                  this.emit_server(&s);
                }
              });
            }
          }
        }
        "notifications/message" => {
          let level = m["params"]["level"].as_str().unwrap_or("info");
          let data = &m["params"]["data"];
          let text = data
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| data.to_string());
          self.log.line(&s.def.name, &format!("{level}: {text}"));
        }
        _ => {}
      },
      (None, None) => {}
    }
  }

  fn on_exit(
    self: &Arc<Self>,
    s: &Arc<Server>,
    code: Option<i32>,
    stopped: bool,
  ) {
    let pending: Vec<_> = s.pending.lock().expect("pending").drain().collect();
    let how = match code {
      Some(c) => format!("ended with exit code {c}"),
      None => "was killed".to_string(),
    };
    for (_, tx) in pending {
      let _ = tx.send(Reply::Gone(format!("the server {how}")));
    }
    self.log.line(&s.def.name, &how);
    if stopped {
      return;
    }
    let phase = s.phase();
    if !matches!(phase, Phase::Ready | Phase::Starting) {
      return;
    }
    let tail = self.stderr_tail(s);
    let restart = {
      let mut st = s.st.lock().expect("server");
      st.restarts.retain(|t| t.elapsed() < RESTART_WINDOW);
      let ok = phase == Phase::Ready && st.restarts.len() < MAX_RESTARTS;
      if ok {
        st.restarts.push(Instant::now());
      }
      ok.then_some(st.restarts.len())
    };
    match restart {
      Some(n) => {
        // Its tools are gone until it is back.
        self.drop_tools(s);
        self.set_phase(s, Phase::Starting);
        self.notice(
          p::NoticeKind::Warning,
          format!(
            "MCP server {} {how}{tail}; starting it again ({n} of \
             {MAX_RESTARTS})",
            s.def.name
          ),
        );
        let this = Arc::clone(self);
        let s = Arc::clone(s);
        let delay = Duration::from_millis(500 * (1 << n.min(4)));
        if let Some(rt) = self.rt.lock().expect("rt").clone() {
          rt.spawn(async move {
            tokio::time::sleep(delay).await;
            this.start_server(&s).await;
          });
        }
      }
      None => {
        let why = format!("it {how}{tail}");
        self.notice(
          p::NoticeKind::Warning,
          format!("MCP server {}: {why}; /mcp starts it again", s.def.name),
        );
        self.set_phase(s, Phase::Failed(why));
      }
    }
  }

  // The engine's side.

  /// The tools for the model, of the servers that are ready, as OpenAI
  /// function definitions; `keep` decides each by its server and tool.
  pub fn definitions(
    &self,
    keep: &dyn Fn(&Server, &Tool) -> bool,
  ) -> Vec<Value> {
    let mut out = Vec::new();
    let mut resources = false;
    for s in &self.servers {
      let st = s.st.lock().expect("server");
      if st.phase != Phase::Ready {
        continue;
      }
      resources |= !st.capabilities["resources"].is_null();
      for t in &st.tools {
        if !keep(s, t) {
          continue;
        }
        out.push(json!({
          "type": "function",
          "function": {
            "name": t.model_name,
            "description": tool_description(&s.def.name, t),
            "parameters": t.schema,
          }
        }));
      }
    }
    if resources {
      let servers: Vec<String> = self
        .servers
        .iter()
        .filter(|s| {
          let st = s.st.lock().expect("server");
          st.phase == Phase::Ready && !st.capabilities["resources"].is_null()
        })
        .map(|s| s.def.name.clone())
        .collect();
      out.push(json!({
        "type": "function",
        "function": {
          "name": LIST_RESOURCES,
          "description": format!(
            "List the resources (documents, files, records) the MCP \
             servers offer: {}.", servers.join(", ")),
          "parameters": {"type": "object", "properties": {
            "server": {"type": "string", "description":
              "Only this server's. Default: all of them."}
          }, "additionalProperties": false}
        }
      }));
      out.push(json!({
        "type": "function",
        "function": {
          "name": READ_RESOURCE,
          "description": "Read one resource of an MCP server by its URI \
            (from mcp_list_resources or a resource link in a result).",
          "parameters": {"type": "object", "properties": {
            "server": {"type": "string", "description": "The server."},
            "uri": {"type": "string", "description": "The resource's URI."}
          }, "required": ["server", "uri"], "additionalProperties": false}
        }
      }));
    }
    out
  }

  /// The server and tool behind a model name.
  pub fn lookup(&self, model_name: &str) -> Option<(Arc<Server>, Tool)> {
    for s in &self.servers {
      let st = s.st.lock().expect("server");
      if let Some(t) = st.tools.iter().find(|t| t.model_name == model_name) {
        return Some((Arc::clone(s), t.clone()));
      }
    }
    None
  }

  /// A server by its name, if it is ready.
  pub fn ready(&self, name: &str) -> Option<Arc<Server>> {
    self
      .server(name)
      .filter(|s| s.phase() == Phase::Ready)
      .cloned()
  }

  /// The names of the servers that are ready.
  pub fn ready_names(&self) -> Vec<String> {
    self
      .servers
      .iter()
      .filter(|s| s.phase() == Phase::Ready)
      .map(|s| s.def.name.clone())
      .collect()
  }

  /// Runs a tool. Blocks (call it where blocking is fine, as the agent's
  /// calls are); `interrupt` stops it and tells the server.
  pub fn call_tool(
    &self,
    s: &Arc<Server>,
    tool: &Tool,
    arguments: Value,
    interrupt: Option<&Interrupt>,
  ) -> Called {
    let params = json!({"name": tool.name, "arguments": arguments});
    let reply = self.block(self.request_with(
      s,
      "tools/call",
      params,
      s.def.timeout(),
      interrupt,
      Some(tool),
    ));
    self.called(s, reply, content::tool_result)
  }

  /// `resources/read`.
  pub fn read_resource(
    &self,
    s: &Arc<Server>,
    uri: &str,
    interrupt: Option<&Interrupt>,
  ) -> Called {
    let reply = self.block(self.request_with(
      s,
      "resources/read",
      json!({ "uri": uri }),
      s.def.timeout(),
      interrupt,
      None,
    ));
    self.called(s, reply, content::resource_contents)
  }

  /// The resources of one server or all, as a list for the model.
  pub fn list_resources(&self, server: Option<&str>) -> Result<String, String> {
    let mut lines = Vec::new();
    for s in &self.servers {
      if server.is_some_and(|n| n != s.def.name) {
        continue;
      }
      let st = s.st.lock().expect("server");
      if st.phase != Phase::Ready || st.capabilities["resources"].is_null() {
        continue;
      }
      for r in &st.resources {
        let mut line = format!("{}: {} <{}>", s.def.name, r.name, r.uri);
        if let Some(m) = &r.mime {
          line.push_str(&format!(" ({m})"));
        }
        if let Some(d) = &r.description {
          line.push_str(&format!(" — {d}"));
        }
        lines.push(line);
      }
    }
    if lines.is_empty() {
      return match server {
        Some(n) if self.ready(n).is_none() => {
          Err(format!("no MCP server `{n}` with resources is ready"))
        }
        _ => Ok("No resources are listed.".into()),
      };
    }
    let (text, _) = content::cap(&lines.join("\n"), self.defs.max_output);
    Ok(text)
  }

  fn called(
    &self,
    s: &Server,
    reply: Reply,
    map: impl Fn(&Value, usize) -> content::Output,
  ) -> Called {
    match reply {
      Reply::Result(r) if r["resultType"] == "input_required" => Called {
        output: content::Output {
          text: format!(
            "The MCP server {} asks for input chook cannot give (it \
             supports no elicitation, sampling or roots); the call was not \
             completed.",
            s.def.name
          ),
          ..Default::default()
        },
        failed: true,
        cancelled: false,
      },
      Reply::Result(r) => {
        let output = map(&r, self.defs.max_output);
        let failed = output.is_error;
        Called {
          output,
          failed,
          cancelled: false,
        }
      }
      Reply::Cancelled => Called {
        output: content::Output {
          text: "Cancelled: the user stopped this call.".into(),
          ..Default::default()
        },
        failed: true,
        cancelled: true,
      },
      Reply::Timeout => Called {
        output: content::Output {
          text: format!(
            "The MCP server {} did not answer within {} seconds; chook \
             cancelled the call.",
            s.def.name, s.def.timeout_secs
          ),
          ..Default::default()
        },
        failed: true,
        cancelled: false,
      },
      other => Called {
        output: content::Output {
          text: format!(
            "The MCP server {} failed: {}",
            s.def.name,
            other.describe()
          ),
          ..Default::default()
        },
        failed: true,
        cancelled: false,
      },
    }
  }

  /// Runs `fut` to its end from a blocking context: on a thread of its
  /// own that drives it on the session's runtime, so that it works from
  /// a worker (inside `block_in_place`), a blocking thread or a plain
  /// one alike.
  fn block<F>(&self, fut: F) -> F::Output
  where
    F: std::future::Future + Send,
    F::Output: Send,
  {
    let rt = self.rt.lock().expect("rt").clone();
    std::thread::scope(|scope| {
      scope
        .spawn(move || match rt {
          Some(h) => h.block_on(fut),
          None => tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a runtime")
            .block_on(fut),
        })
        .join()
        .expect("the MCP call's thread")
    })
  }

  /// Waits until no server is starting, at most `limit`; `interrupt`
  /// ends the wait. Returns the names of those still starting.
  pub fn wait_ready(
    &self,
    limit: Option<Duration>,
    interrupt: Option<&Interrupt>,
  ) -> Vec<String> {
    let limit = limit.unwrap_or(self.defs.startup_timeout);
    let starting = || -> Vec<String> {
      self
        .servers
        .iter()
        .filter(|s| s.phase() == Phase::Starting)
        .map(|s| s.def.name.clone())
        .collect()
    };
    if starting().is_empty() || self.link().is_none() {
      return starting();
    }
    let never = Interrupt::default();
    let interrupt = interrupt.unwrap_or(&never);
    self.block(async {
      let deadline = tokio::time::Instant::now() + limit;
      loop {
        let notified = self.changed.notified();
        if starting().is_empty() {
          break;
        }
        tokio::select! {
          _ = notified => {}
          _ = tokio::time::sleep_until(deadline) => break,
          _ = interrupt.wait() => break,
        }
      }
    });
    starting()
  }

  /// The servers' own instructions for the system prompt.
  pub fn instructions_prompt(&self) -> Option<String> {
    let mut parts = Vec::new();
    for s in &self.servers {
      let st = s.st.lock().expect("server");
      if st.phase == Phase::Ready
        && let Some(i) = &st.instructions
      {
        parts.push(format!("- `{}`: {}", s.def.name, i.trim()));
      }
    }
    (!parts.is_empty()).then(|| {
      format!(
        "Instructions of the MCP servers whose tools you have (tools \
         named mcp__<server>__<tool>):\n{}",
        parts.join("\n")
      )
    })
  }

  /// `/mcp` and `mcp/list`.
  pub fn list(&self) -> p::McpList {
    p::McpList {
      servers: self.servers.iter().map(|s| self.info(s)).collect(),
      problems: self.defs.problems.clone(),
      unavailable: None,
    }
  }

  fn info(&self, s: &Server) -> p::McpServerInfo {
    let st = s.st.lock().expect("server");
    let (state, detail) = match &st.phase {
      Phase::NeedsApproval => (p::McpState::NeedsApproval, None),
      Phase::Off(why) => (p::McpState::Off, Some(why.clone())),
      Phase::Starting => (p::McpState::Starting, None),
      Phase::Ready => (p::McpState::Ready, st.info.clone()),
      Phase::Failed(e) => (p::McpState::Failed, Some(e.clone())),
    };
    p::McpServerInfo {
      name: s.def.name.clone(),
      origin: match s.def.origin {
        Origin::User => "user".into(),
        Origin::Project => "project".into(),
      },
      transport: if s.def.is_http() { "http" } else { "stdio" }.into(),
      command: s.def.describe(),
      approval: (s.def.origin == Origin::Project)
        .then(|| s.def.approval_text()),
      state,
      detail,
      confinement: st.confinement.clone(),
      protocol: st.era.as_ref().map(|e| e.version().to_string()),
      enabled: !matches!(st.phase, Phase::Off(_)),
      approved: s.def.origin == Origin::User
        || self.state.approved(&s.def.name, &s.def.fingerprint),
      tools: st
        .tools
        .iter()
        .map(|t| p::McpToolInfo {
          name: t.name.clone(),
          model_name: t.model_name.clone(),
          title: t.title.clone(),
          description: t.description.chars().take(300).collect(),
          read_only: t.read_only,
        })
        .collect(),
      resources: u32::try_from(st.resources.len()).unwrap_or(u32::MAX),
      prompts: st.prompts.clone(),
    }
  }

  /// The user approves a project server; it starts.
  pub fn approve(self: &Arc<Self>, name: &str) -> Result<String, String> {
    let s = self
      .server(name)
      .ok_or_else(|| format!("there is no MCP server `{name}`"))?
      .clone();
    if s.def.origin != Origin::Project {
      return Err(format!("{name} is your own server; it needs no approval"));
    }
    self
      .state
      .approve(name, &s.def.fingerprint)
      .map_err(|e| format!("{e:#}"))?;
    self
      .log
      .line(name, &format!("approved: {}", s.def.describe()));
    if s.phase() == Phase::NeedsApproval {
      self.set_phase(&s, Phase::Starting);
      self.spawn_start(s);
      return Ok(format!("approved {name} for this project; it starts"));
    }
    Ok(format!("approved {name} for this project"))
  }

  /// Switches a server on or off in this project.
  pub fn set_enabled(
    self: &Arc<Self>,
    name: &str,
    on: bool,
  ) -> Result<String, String> {
    let s = self
      .server(name)
      .ok_or_else(|| format!("there is no MCP server `{name}`"))?
      .clone();
    if on && !s.def.enabled {
      return Err(format!(
        "{name} has enabled = false in your config; change it there"
      ));
    }
    self
      .state
      .set_disabled(name, !on)
      .map_err(|e| format!("{e:#}"))?;
    if on {
      if !matches!(s.phase(), Phase::Off(_)) {
        return Ok(format!("{name} is on"));
      }
      let approved = s.def.origin == Origin::User
        || self.state.approved(name, &s.def.fingerprint);
      if !approved {
        self.set_phase(&s, Phase::NeedsApproval);
        return Ok(format!("{name} is on; it waits for your approval"));
      }
      self.set_phase(&s, Phase::Starting);
      self.spawn_start(s);
      Ok(format!("{name} is on; it starts"))
    } else {
      s.generation.fetch_add(1, Ordering::SeqCst);
      self.send(HostRequest::Stop {
        server: name.to_string(),
      });
      self.set_phase(
        &s,
        Phase::Off("switched off in this project (/mcp)".into()),
      );
      Ok(format!("{name} is off in this project"))
    }
  }

  /// Starts a server again.
  pub fn restart(self: &Arc<Self>, name: &str) -> Result<String, String> {
    let s = self
      .server(name)
      .ok_or_else(|| format!("there is no MCP server `{name}`"))?
      .clone();
    match s.phase() {
      Phase::NeedsApproval => Err(format!("{name} waits for your approval")),
      Phase::Off(why) => Err(format!("{name} is off ({why})")),
      _ => {
        s.st.lock().expect("server").restarts.clear();
        self.spawn_start(s);
        Ok(format!("{name} starts again"))
      }
    }
  }

  /// A prompt's text with its arguments.
  pub fn prompt(
    &self,
    name: &str,
    prompt: &str,
    arguments: &BTreeMap<String, String>,
  ) -> Result<String, String> {
    let s = self
      .ready(name)
      .ok_or_else(|| format!("the MCP server `{name}` is not ready"))?;
    let reply = self.block(self.request(
      &s,
      "prompts/get",
      json!({"name": prompt, "arguments": arguments}),
      s.def.timeout(),
    ));
    match reply {
      Reply::Result(r) => {
        let text = content::prompt_text(&r);
        if text.trim().is_empty() {
          Err(format!("the prompt {prompt} of {name} is empty"))
        } else {
          Ok(text)
        }
      }
      other => Err(format!("{name}: {}", other.describe())),
    }
  }

  /// Stops every server.
  pub fn shutdown(&self) {
    for s in &self.servers {
      s.generation.fetch_add(1, Ordering::SeqCst);
    }
    if let Some(l) = self.link.lock().expect("link").take() {
      l.send(HostRequest::Shutdown);
    }
  }
}

impl Server {
  fn phase(&self) -> Phase {
    self.st.lock().expect("server").phase.clone()
  }
}

/// The `x-mcp-header` parameters of a tool's input schema: the property
/// path and the header name of each, or why the tool is invalid
/// (Streamable HTTP clients must leave such tools out).
fn header_params(schema: &Value) -> Result<Vec<(Vec<String>, String)>, String> {
  fn walk(
    v: &Value,
    path: &mut Vec<String>,
    reachable: bool,
    out: &mut Vec<(Vec<String>, String)>,
  ) -> Result<(), String> {
    let Some(obj) = v.as_object() else {
      return Ok(());
    };
    if let Some(h) = obj.get("x-mcp-header") {
      let name = h.as_str().ok_or("is not a string")?;
      if !reachable || path.is_empty() {
        return Err(format!("`{name}` is not on a plain property"));
      }
      let token = !name.is_empty()
        && name.bytes().all(|b| {
          b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b)
        });
      if !token {
        return Err(format!("`{name}` is not a header name"));
      }
      let kind = obj.get("type").and_then(Value::as_str).unwrap_or("");
      if !matches!(kind, "string" | "integer" | "boolean") {
        return Err(format!("`{name}` is on a {kind} parameter"));
      }
      let lower = name.to_ascii_lowercase();
      if out.iter().any(|(_, n)| n.to_ascii_lowercase() == lower) {
        return Err(format!("`{name}` appears twice"));
      }
      out.push((path.clone(), name.to_string()));
    }
    for (k, sub) in obj {
      match k.as_str() {
        "properties" => {
          if let Some(props) = sub.as_object() {
            for (pk, pv) in props {
              path.push(pk.clone());
              walk(pv, path, reachable, out)?;
              path.pop();
            }
          }
        }
        "x-mcp-header" => {}
        _ => match sub {
          Value::Object(_) => walk(sub, path, false, out)?,
          Value::Array(list) => {
            for item in list {
              walk(item, path, false, out)?;
            }
          }
          _ => {}
        },
      }
    }
    Ok(())
  }
  let mut out = Vec::new();
  walk(schema, &mut Vec::new(), true, &mut out)?;
  Ok(out)
}

/// The servers of a session in `root`: the user's from `cfg`, and the
/// project's `.mcp.json` unless `project_on` is false. None for a helper
/// agent, which gets no MCP servers of its own.
pub fn session(
  cfg: Option<&config::McpConfig>,
  root: &Path,
  data_dir: Option<&Path>,
  project_on: bool,
) -> Option<Mcp> {
  if crate::helpers::is_helper() {
    return None;
  }
  let defs = config::load(cfg, root, project_on);
  if defs.servers.is_empty() && defs.problems.is_empty() {
    return None;
  }
  Some(Mcp::new(defs, root, data_dir))
}

/// What the model reads about a server's tool: the server, the tool's
/// title and its description. A tool with neither gets one made of its
/// name, its server and its parameters' names: some providers refuse a
/// tool without a description (see [`crate::client::described`]).
fn tool_description(server: &str, t: &Tool) -> String {
  let blank = |x: &str| x.trim().is_empty();
  let description =
    if blank(&t.description) && t.title.as_deref().is_none_or(blank) {
      format!(
        "Tool `{}` from MCP server `{server}`.{}",
        t.name,
        crate::client::parameters_note(&t.schema)
      )
    } else {
      let mut d = format!("(MCP server `{server}`) ");
      if let Some(title) = t.title.as_deref().filter(|x| !blank(x))
        && !t.description.starts_with(title)
      {
        d.push_str(&format!("{title}. "));
      }
      d.push_str(&t.description);
      d.trim_end().to_string()
    };
  description.chars().take(2048).collect()
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn tools_without_a_description_get_one() {
    let tool = |title: Option<&str>, description: &str| Tool {
      name: "lookup".into(),
      model_name: "mcp__wiki__lookup".into(),
      title: title.map(str::to_string),
      description: description.into(),
      schema: json!({"type": "object", "properties": {
        "page": {"type": "string"}, "section": {"type": "string"}}}),
      read_only: false,
      headers: Vec::new(),
    };
    assert_eq!(
      tool_description("wiki", &tool(None, "")),
      "Tool `lookup` from MCP server `wiki`. Parameters: `page`, `section`."
    );
    assert_eq!(
      tool_description("wiki", &tool(Some(" "), " \n")),
      "Tool `lookup` from MCP server `wiki`. Parameters: `page`, `section`."
    );
    let mut bare = tool(None, "");
    bare.schema = json!({"type": "object"});
    assert_eq!(
      tool_description("wiki", &bare),
      "Tool `lookup` from MCP server `wiki`."
    );
    assert_eq!(
      tool_description("wiki", &tool(Some("Look up"), "")),
      "(MCP server `wiki`) Look up."
    );
    assert_eq!(
      tool_description("wiki", &tool(Some("Look up"), "Finds a page.")),
      "(MCP server `wiki`) Look up. Finds a page."
    );
    assert_eq!(
      tool_description("wiki", &tool(None, "Finds a page.")),
      "(MCP server `wiki`) Finds a page."
    );
  }

  #[test]
  fn header_params_are_found_on_plain_properties_only() {
    let ok = json!({"type": "object", "properties": {
      "region": {"type": "string", "x-mcp-header": "Region"},
      "opts": {"type": "object", "properties": {
        "tenant": {"type": "integer", "x-mcp-header": "Tenant"}}},
      "query": {"type": "string"}
    }});
    let h = header_params(&ok).unwrap();
    assert_eq!(
      h,
      vec![
        (
          vec!["opts".to_string(), "tenant".to_string()],
          "Tenant".into()
        ),
        (vec!["region".to_string()], "Region".into()),
      ]
    );
    for bad in [
      json!({"properties": {"a": {"type": "array", "items":
        {"type": "string", "x-mcp-header": "A"}}}}),
      json!({"properties": {"a": {"type": "number", "x-mcp-header": "A"}}}),
      json!({"properties": {"a": {"type": "string", "x-mcp-header": "A B"}}}),
      json!({"properties": {"a": {"type": "string", "x-mcp-header": "X"},
                            "b": {"type": "string", "x-mcp-header": "x"}}}),
      json!({"anyOf": [{"properties": {"a": {"type": "string",
        "x-mcp-header": "A"}}}]}),
    ] {
      assert!(header_params(&bad).is_err(), "{bad}");
    }
  }

  #[test]
  fn eras_round_trip_through_the_state_file_text() {
    for e in [Era::Modern(MODERN.into()), Era::Legacy("2025-06-18".into())] {
      assert_eq!(Era::parse(&e.text()), Some(e));
    }
    assert_eq!(Era::parse("modern 2099-01-01"), None);
    assert_eq!(Era::parse("legacy 1999-01-01"), None);
  }

  #[test]
  fn modern_errors_are_recognised_in_http_bodies_too() {
    let r = Reply::Http(
      400,
      r#"{"jsonrpc":"2.0","id":1,"error":{"code":-32022,"message":"x",
        "data":{"supported":["2026-07-28"]}}}"#
        .into(),
    );
    assert_eq!(r.modern_error().unwrap().0, -32022);
    assert!(
      Reply::Http(400, "Bad Request".into())
        .modern_error()
        .is_none()
    );
    let legacy = Reply::Error {
      code: -32601,
      message: "Method not found".into(),
      data: Value::Null,
    };
    assert!(legacy.modern_error().is_none());
  }
}
