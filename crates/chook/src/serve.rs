//! `chook serve --stdio`: the engine as a JSON-RPC 2.0 server on stdin
//! and stdout, for programs that drive chook (a desktop app, a script,
//! the supervisor running a helper agent).
//!
//! Framing: one JSON-RPC message per line, compact UTF-8 JSON ended by
//! `\n`. JSON text never contains a raw line break (they are escaped in
//! strings), so a line is always a whole message; any language reads it
//! with its standard line reader and JSON parser, and the stream can be
//! watched and replayed with ordinary text tools. LSP-style
//! `Content-Length` headers would buy nothing here and cost every client a
//! framing parser.
//!
//! Like agent mode in the terminal, the process loads the config and the
//! key and locks itself in with Landlock before the async runtime starts;
//! only then does it read the first message, which must be `initialize`.
//! Events go out as `event` notifications; stderr is a log (the agent
//! status line at the start, `error:` lines for failed turns).
//!
//! See docs/protocol.md for the methods and events.

use std::io::Write;
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{Context, Result};
use chook_core::engine::{Engine, FolderChange, Opening, Start};
use chook_core::events::Sink;
use chook_protocol::{
  self as p, Event, Message, Notification, PROTOCOL_VERSION, Response,
  RpcError, error_code, method,
};
use clap::Parser;
use futures_util::future::BoxFuture;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::mpsc;

use crate::Cli;
use crate::permissions::Mode;

/// `model/list` waits this long unless told otherwise; also how long
/// the list is waited for after `initialize` (`models_changed`).
const LIST_WAIT: Duration = Duration::from_secs(90);

/// The first argument that starts the server.
pub const ARG: &str = "serve";

/// `chook serve`: the options of a session, without the ones for the
/// terminal.
#[derive(Debug, Parser)]
#[command(
  name = "chook serve",
  about = "Run chook's engine as a JSON-RPC 2.0 server on stdin and stdout \
           (one message per line); see docs/protocol.md"
)]
pub struct ServeArgs {
  /// Speak JSON-RPC on stdin and stdout (the only transport so far).
  #[arg(long, required = true)]
  pub stdio: bool,

  /// Model to use (default: the provider's default model).
  #[arg(short, long, env = "CHOOK_MODEL")]
  pub model: Option<String>,

  /// Provider to use (see chook --providers).
  #[arg(short, long)]
  pub provider: Option<String>,

  /// Use this OpenAI-compatible URL directly; the key comes from
  /// CHOOK_API_KEY.
  #[arg(long, env = "CHOOK_URL")]
  pub url: Option<String>,

  /// System prompt for the whole conversation.
  #[arg(short, long)]
  pub system: Option<String>,

  /// low, medium, high, xhigh or max.
  #[arg(short, long, value_enum, value_name = "LEVEL")]
  pub effort: Option<crate::effort::Effort>,

  /// Ask for the model's reasoning (sent as reasoning_delta events).
  #[arg(long)]
  pub reasoning: bool,

  /// Sampling temperature.
  #[arg(short, long)]
  pub temperature: Option<f32>,

  /// Upper limit for the length of an answer, in tokens.
  #[arg(long)]
  pub max_tokens: Option<u32>,

  /// Continue the most recent conversation.
  #[arg(short = 'c', long = "continue", conflicts_with = "resume")]
  pub continue_last: bool,

  /// Resume the conversation with this ID.
  #[arg(short = 'r', long, value_name = "ID")]
  pub resume: Option<String>,

  /// A plain chat without file tools.
  #[arg(long)]
  pub chat: bool,

  /// chat, plan, ask, auto-edit (the default) or yolo.
  #[arg(long, value_enum, value_name = "MODE", conflicts_with = "yes")]
  pub mode: Option<Mode>,

  /// The folder the model works in (default: the current folder).
  #[arg(long, value_name = "DIR", conflicts_with = "project")]
  pub root: Option<std::path::PathBuf>,

  /// Open a project made of several folders (see `chook project list`).
  #[arg(short = 'P', long, value_name = "NAME")]
  pub project: Option<String>,

  /// Add a folder for this session (repeatable).
  #[arg(long, value_name = "DIR")]
  pub add_dir: Vec<std::path::PathBuf>,

  /// Add a folder the model may only read (repeatable).
  #[arg(long, value_name = "DIR")]
  pub add_dir_read_only: Vec<std::path::PathBuf>,

  /// Nothing asks: the same as --mode yolo.
  #[arg(short, long)]
  pub yes: bool,

  /// Allow without asking, e.g. `edit:src/**` (repeatable).
  #[arg(long = "allow", value_name = "RULE")]
  pub allow_rules: Vec<String>,

  /// Ask first (repeatable).
  #[arg(long = "ask", value_name = "RULE")]
  pub ask_rules: Vec<String>,

  /// Never allow (repeatable).
  #[arg(long = "deny", value_name = "RULE")]
  pub deny_rules: Vec<String>,

  /// Let the model read files that look like secrets.
  #[arg(long)]
  pub allow_secrets: bool,

  /// Do not apply the Linux kernel lock (Landlock); for debugging.
  #[arg(long)]
  pub no_lockdown: bool,

  /// No memory: neither remembered facts nor instruction files.
  #[arg(long)]
  pub no_memory: bool,

  /// No hooks this session (see docs/hooks.md).
  #[arg(long)]
  pub no_hooks: bool,
}

impl ServeArgs {
  /// The same session options as the command line's.
  fn into_cli(self) -> Cli {
    let mut cli = Cli::parse_from(["chook"]);
    cli.model = self.model;
    cli.provider = self.provider;
    cli.url = self.url;
    cli.system = self.system;
    cli.effort = self.effort;
    cli.reasoning = self.reasoning;
    cli.temperature = self.temperature;
    cli.max_tokens = self.max_tokens;
    cli.continue_last = self.continue_last;
    cli.resume = self.resume.map(Some);
    cli.chat = self.chat;
    cli.mode = self.mode;
    cli.root = self.root;
    cli.project = self.project;
    cli.add_dir = self.add_dir;
    cli.add_dir_read_only = self.add_dir_read_only;
    cli.yes = self.yes;
    cli.allow_rules = self.allow_rules;
    cli.ask_rules = self.ask_rules;
    cli.deny_rules = self.deny_rules;
    cli.allow_secrets = self.allow_secrets;
    cli.no_lockdown = self.no_lockdown;
    cli.no_memory = self.no_memory;
    cli.no_hooks = self.no_hooks;
    cli.quiet = true;
    cli
  }
}

/// `chook serve ...`; `args` are the arguments after `serve`.
pub fn main(args: Vec<std::ffi::OsString>) -> ExitCode {
  let mut all = vec![std::ffi::OsString::from("chook serve")];
  all.extend(args);
  let parsed = match ServeArgs::try_parse_from(all) {
    Ok(a) => a,
    Err(e) => e.exit(),
  };
  match start(parsed.into_cli()) {
    Ok(code) => code,
    Err(e) => {
      eprintln!("error: {e:#}");
      ExitCode::FAILURE
    }
  }
}

/// Loads the config and the key, sets up the file tools and the lock (in
/// this order, while the process has a single thread), then serves.
fn start(cli: Cli) -> Result<ExitCode> {
  crate::trace::init();
  let file_config = crate::config::load_file_config()?;
  crate::models::install(&file_config.models);
  chook_core::context::install(file_config.context.as_ref());
  chook_core::checkpoints::install(file_config.checkpoints.as_ref());
  // The chicken fact of the initialize answer follows `fun = false`.
  crate::fun::set_enabled(file_config.fun != Some(false));
  // The folders: a restart's (CHOOK_RESTART), the project's, the root
  // and --add-dir.
  let folders = if cli.chat_only(&file_config) {
    None
  } else {
    Some(crate::project_cmd::resolve(&cli)?)
  };
  let project_model = folders
    .as_ref()
    .and_then(|f| f.project.as_ref())
    .and_then(|p| p.model.clone());
  // A restart goes on with the provider the session switched to and the
  // model it used (`provider/set`), whatever the command line says.
  let restart = chook_core::relaunch::restart_state().and_then(Result::ok);
  let mut cli = cli;
  let mut restart_model = None;
  if let Some(r) = restart {
    if let Some(name) = r.provider {
      cli.provider = Some(name);
      cli.url = None;
    }
    restart_model = r.model;
  }
  let provider = crate::config::Provider::load(crate::config::Overrides {
    provider: cli.provider.clone(),
    url: cli.url.clone(),
    model: restart_model.or(cli.model.clone()).or(project_model),
    system: cli.system.clone(),
  })?;
  let start = match folders.as_ref().filter(|f| f.restarted) {
    Some(f) => match &f.resume {
      Some(id) => Start::Id(id.clone()),
      None => Start::New,
    },
    None if cli.continue_last => Start::Last,
    None => match &cli.resume {
      Some(Some(id)) => Start::Id(id.clone()),
      _ => Start::New,
    },
  };
  let model = provider.model.clone().or_else(|| match &start {
    Start::New | Start::Pick => None,
    Start::Last => crate::store::last_model(&provider.name),
    Start::Id(id) => crate::store::model_of(id, &provider.name),
  });
  // No model at all: the engine chooses one from the provider's list,
  // or runs without one until the client picks one (see chook_core's
  // engine/no_model.rs). 0.2.7 and earlier refused to start.
  let model = model.unwrap_or_default();
  let custom =
    std::sync::Arc::new(crate::load_catalog(&file_config, folders.as_ref()));
  let agent = match folders {
    None => None,
    Some(folders) => Some(
      crate::start_tools(&cli, &provider, &model, &file_config, None, folders)?
        .with_catalog(std::sync::Arc::clone(&custom)),
    ),
  };
  // The log: how the engine is confined, as the terminal shows it.
  if let Some(a) = &agent {
    eprintln!("{}", a.status());
  }
  let effort = cli.effort.or_else(|| {
    file_config
      .providers
      .get(&provider.name)
      .and_then(|p| p.effort)
      .or(file_config.effort)
  });
  // The daily look for a new release, when the client asks for it.
  let update = chook_core::updates::Check::for_session(
    crate::update_setting(&file_config),
    crate::apply_setting(&file_config),
    agent.as_ref(),
  );
  let session =
    crate::build_session(&cli, provider, model, effort, agent, custom)?;
  let opening = Opening {
    start,
    one_shot: false,
    quiet: true,
    max_rounds: None,
    max_cost: None,
    hard_limits: false,
  };
  let reasoning = cli.reasoning;
  crate::runtime()?.block_on(serve(session, opening, reasoning, update))
}

/// What the writer task puts on stdout.
enum Out {
  Line(String),
  /// Everything before this is written; stop.
  Close,
}

fn line(msg: &impl Serialize) -> Out {
  Out::Line(serde_json::to_string(msg).unwrap_or_default())
}

/// The session's events on their way to the writer. They are held back
/// until the `initialize` answer is out, then go straight to the writer
/// as they happen: an answer sent after an event is written after it
/// (that of a command that waited for the turn after `turn_finished`,
/// see docs/protocol.md, "During a turn").
struct Events {
  out: mpsc::UnboundedSender<Out>,
  /// The events before the `initialize` answer; None once it is out.
  held: std::sync::Mutex<Option<Vec<Out>>>,
}

impl Events {
  fn new(out: mpsc::UnboundedSender<Out>) -> Events {
    Events {
      out,
      held: std::sync::Mutex::new(Some(Vec::new())),
    }
  }

  fn send(&self, event: &Event) {
    if let Event::TurnFinished(s) = event
      && let Some(e) = &s.error
    {
      eprintln!("error: {e}");
    }
    let text = line(&Notification::event(event));
    // Under the lock, so that the held ones go first.
    let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
    match held.as_mut() {
      Some(waiting) => waiting.push(text),
      None => {
        let _ = self.out.send(text);
      }
    }
  }

  /// Sends what was held back; later events go out at once.
  fn release(&self) {
    let mut held = self.held.lock().unwrap_or_else(|e| e.into_inner());
    for text in held.take().unwrap_or_default() {
      let _ = self.out.send(text);
    }
  }
}

/// Writes everything, in order, one message per line.
fn writer(mut rx: mpsc::UnboundedReceiver<Out>) -> std::thread::JoinHandle<()> {
  std::thread::spawn(move || {
    let stdout = std::io::stdout();
    while let Some(out) = rx.blocking_recv() {
      match out {
        Out::Line(text) => {
          let mut lock = stdout.lock();
          if writeln!(lock, "{text}").and_then(|_| lock.flush()).is_err() {
            return;
          }
        }
        Out::Close => return,
      }
    }
  })
}

async fn serve(
  session: chook_core::chat::Session,
  opening: Opening,
  reasoning: bool,
  update: Option<chook_core::updates::Check>,
) -> Result<ExitCode> {
  let (out_tx, out_rx) = mpsc::unbounded_channel::<Out>();
  let writer = writer(out_rx);
  let mut lines = BufReader::new(tokio::io::stdin()).lines();

  // Nothing but `initialize` first.
  let init = loop {
    let Some(text) = lines.next_line().await.context("cannot read stdin")?
    else {
      return Ok(ExitCode::SUCCESS);
    };
    if text.trim().is_empty() {
      continue;
    }
    match serde_json::from_str::<Message>(&text) {
      Ok(Message::Request(r)) if r.method == method::INITIALIZE => break r,
      Ok(Message::Request(r)) => {
        let _ = out_tx.send(line(&Response::error(
          Some(r.id),
          error_code::NOT_INITIALIZED,
          "send initialize first",
        )));
      }
      Ok(_) => {}
      Err(e) => {
        let _ = out_tx.send(line(&Response::error(
          None,
          error_code::PARSE_ERROR,
          format!("not a JSON-RPC message: {e}"),
        )));
      }
    }
  };
  let params: p::InitializeParams =
    match serde_json::from_value(init.params.clone()) {
      Ok(p) => p,
      Err(e) => {
        let _ = out_tx.send(line(&Response::error(
          Some(init.id),
          error_code::INVALID_PARAMS,
          format!("bad initialize params: {e}"),
        )));
        let _ = out_tx.send(Out::Close);
        let _ = writer.join();
        return Ok(ExitCode::FAILURE);
      }
    };
  if params.protocol_version != PROTOCOL_VERSION {
    let _ = out_tx.send(line(&Response::error(
      Some(init.id),
      error_code::INVALID_REQUEST,
      format!(
        "this chook speaks protocol version {PROTOCOL_VERSION}, not {}",
        params.protocol_version
      ),
    )));
    let _ = out_tx.send(Out::Close);
    let _ = writer.join();
    return Ok(ExitCode::FAILURE);
  }

  // Events are held behind the initialize answer.
  let events = std::sync::Arc::new(Events::new(out_tx.clone()));
  let sink: Sink = {
    let events = std::sync::Arc::clone(&events);
    std::sync::Arc::new(move |event| events.send(&event))
  };
  let (engine, task) = match Engine::start(session, opening, sink) {
    Ok(started) => started,
    Err(e) => {
      let _ = out_tx.send(line(&Response::error(
        Some(init.id),
        error_code::FAILED,
        format!("{e:#}"),
      )));
      let _ = out_tx.send(Out::Close);
      let _ = writer.join();
      return Err(e);
    }
  };
  // The model list never holds up the answer (a gateway waking up takes
  // a minute): what is there, else `models_changed` brings it.
  let (models, models_error, models_pending) = if !params.list_models {
    (Vec::new(), None, false)
  } else {
    match engine.models_now() {
      Some(Ok(list)) => (list.models, None, false),
      Some(Err(e)) => (Vec::new(), Some(format!("{e:#}")), false),
      None => (Vec::new(), None, true),
    }
  };
  let sandbox = engine.sandbox();
  let helper_approvals = params.helper_approvals && sandbox.helpers;
  let update = update.filter(|_| params.update_check);
  engine.set_helper_approvals(helper_approvals);
  let continue_prompts = engine.set_continue_prompts(params.continue_prompts);
  let result = p::InitializeResult {
    protocol_version: PROTOCOL_VERSION,
    server_version: env!("CARGO_PKG_VERSION").to_string(),
    capabilities: p::Capabilities {
      attachments: true,
      continue_prompts,
      approvals: true,
      helpers: sandbox.helpers,
      reasoning,
      helper_approvals,
      update_check: update.is_some(),
      documents: engine.documents_list().is_ok_and(|l| l.enabled),
    },
    models,
    models_error,
    models_pending,
    status: engine.status(),
    sandbox,
    fact: crate::fun::enabled().then(|| crate::fun::cluck().to_string()),
    build: Some(crate::version_cmd::build()),
  };
  let _ = out_tx.send(line(&Response::ok(
    init.id,
    serde_json::to_value(result).unwrap_or_default(),
  )));
  if let Some(check) = update {
    chook_core::updates::spawn(check, engine.sink());
  }
  events.release();
  if models_pending {
    let engine = engine.clone();
    tokio::spawn(async move {
      let event = match engine.list_models(false, LIST_WAIT).await {
        Ok(list) => Event::ModelsChanged {
          models: list.models,
          error: None,
        },
        Err(e) => Event::ModelsChanged {
          models: Vec::new(),
          error: Some(format!("{e:#}")),
        },
      };
      engine.sink().emit(event);
    });
  }

  loop {
    let text = match lines.next_line().await {
      Ok(Some(text)) => text,
      Ok(None) | Err(_) => break,
    };
    if text.trim().is_empty() {
      continue;
    }
    let request = match serde_json::from_str::<Message>(&text) {
      Ok(Message::Request(r)) => r,
      // Notifications and responses from the client mean nothing yet.
      Ok(_) => continue,
      Err(e) => {
        let _ = out_tx.send(line(&Response::error(
          None,
          error_code::PARSE_ERROR,
          format!("not a JSON-RPC message: {e}"),
        )));
        continue;
      }
    };
    if request.method == method::SHUTDOWN {
      // A turn that waits (for an approval, say) would hold up the end.
      engine.cancel();
      let _ = engine.shutdown().await;
      // The events of the shutdown go out before its answer.
      tokio::time::sleep(Duration::from_millis(50)).await;
      let _ = out_tx.send(line(&Response::ok(request.id, json!({}))));
      break;
    }
    let id = request.id.clone();
    // Said before the request is queued, so it always comes before the
    // answer.
    if waits(&engine, &request.method, &request.params) {
      let event = Event::RequestWaiting {
        id: id.clone(),
        method: request.method.clone(),
      };
      let _ = out_tx.send(line(&Notification::event(&event)));
    }
    let reply = dispatch(&engine, &request.method, request.params);
    let out_tx = out_tx.clone();
    tokio::spawn(async move {
      let response = match reply.await {
        Ok(value) => Response::ok(id, value),
        Err(e) => Response {
          jsonrpc: p::JSONRPC.to_string(),
          id: Some(id),
          result: None,
          error: Some(e),
        },
      };
      let _ = out_tx.send(line(&response));
    });
  }
  engine.cancel();
  let _ = engine.shutdown().await;
  drop(engine);
  let _ = task.await;
  let _ = out_tx.send(Out::Close);
  let _ = tokio::task::spawn_blocking(move || writer.join()).await;
  Ok(ExitCode::SUCCESS)
}

type Reply = BoxFuture<'static, Result<Value, RpcError>>;

/// Whether request `name` changes the session in a way that waits for
/// the running turn (or compaction, or merge) right now. Reads never
/// wait (see docs/protocol.md, "During a turn").
pub(crate) fn waits(engine: &Engine, name: &str, params: &Value) -> bool {
  let flag = |key: &str| params.get(key).and_then(Value::as_bool);
  let queued = match name {
    method::SESSION_NEW
    | method::SESSION_RESUME
    | method::SESSION_COMPACT
    | method::MODEL_SET
    | method::PROVIDER_SET
    | method::PROVIDERS_RELOAD
    | method::EFFORT_SET
    | method::HELPERS_ORCHESTRATE
    | method::HELPERS_MERGE
    | method::WORKSPACES_MERGE
    | method::FILES_WRITE => true,
    method::SESSION_REWIND => flag("dry_run") != Some(true),
    // Applies at once during a turn, unless it is the new default too.
    method::MODE_SET => {
      flag("default") == Some(true) || !engine.mode_applies_now()
    }
    _ => false,
  };
  queued && engine.occupied()
}

fn rpc_error(code: i64, message: impl Into<String>) -> RpcError {
  RpcError {
    code,
    message: message.into(),
    data: None,
  }
}

fn params<T: DeserializeOwned>(value: Value) -> Result<T, RpcError> {
  let value = if value.is_null() { json!({}) } else { value };
  serde_json::from_value(value)
    .map_err(|e| rpc_error(error_code::INVALID_PARAMS, format!("{e}")))
}

fn value<T: Serialize>(v: T) -> Result<Value, RpcError> {
  serde_json::to_value(v)
    .map_err(|e| rpc_error(error_code::INTERNAL_ERROR, format!("{e}")))
}

fn failed(e: anyhow::Error) -> RpcError {
  rpc_error(error_code::FAILED, format!("{e:#}"))
}

fn ready(r: Result<Value, RpcError>) -> Reply {
  Box::pin(async move { r })
}

/// Runs a method. The engine command is issued right here, before the
/// returned future is polled, so commands keep the order they came in.
pub(crate) fn dispatch(engine: &Engine, name: &str, raw: Value) -> Reply {
  macro_rules! with_params {
    ($t:ty, |$p:ident| $body:expr) => {
      match params::<$t>(raw) {
        Ok($p) => $body,
        Err(e) => ready(Err(e)),
      }
    };
  }
  macro_rules! later {
    ($fut:expr) => {{
      let fut = $fut;
      Box::pin(async move { value(fut.await.map_err(failed)?) }) as Reply
    }};
  }
  match name {
    method::INITIALIZE => ready(Err(rpc_error(
      error_code::INVALID_REQUEST,
      "already initialized",
    ))),
    method::STATUS => ready(value(engine.status())),
    method::SESSION_NEW => later!(engine.new_session()),
    method::SESSION_RESUME => {
      with_params!(p::ResumeParams, |p| later!(engine.resume(p.id)))
    }
    method::SESSION_LIST => later!(engine.list_sessions()),
    method::SESSION_RENAME => {
      with_params!(p::RenameParams, |p| later!(engine.rename(p.name)))
    }
    method::SESSION_HISTORY => later!(engine.history()),
    method::SESSION_COMPACT => {
      with_params!(p::CompactParams, |p| later!(engine.compact(p.focus)))
    }
    method::SESSION_CONTEXT => later!(engine.context()),
    method::SESSION_CHECKPOINTS => later!(engine.checkpoints()),
    method::SESSION_REWIND => {
      with_params!(p::RewindParams, |p| later!(engine.rewind(p)))
    }
    method::SESSION_DELETE => with_params!(p::SessionDeleteParams, |p| {
      later!(engine.delete_session(p.id))
    }),
    method::HISTORY_SEARCH => with_params!(p::HistorySearchParams, |p| {
      off_thread(engine, move |e| e.history_search(p).map_err(failed))
    }),
    method::TURN_SEND => with_params!(p::SendParams, |p| {
      if let Some(call) = p.command {
        return match engine.attachments_of(&p.attachments) {
          Ok(files) => ready(
            engine
              .send_command(call, files)
              .map_err(failed)
              .and_then(value),
          ),
          Err(e) => {
            ready(Err(rpc_error(error_code::INVALID_PARAMS, format!("{e:#}"))))
          }
        };
      }
      if p.text.trim().is_empty() && p.attachments.is_empty() {
        return ready(Err(rpc_error(
          error_code::INVALID_PARAMS,
          "the text is empty",
        )));
      }
      match engine.attachments_of(&p.attachments) {
        Ok(files) => ready(value(engine.send_with(p.text, files))),
        Err(e) => {
          ready(Err(rpc_error(error_code::INVALID_PARAMS, format!("{e:#}"))))
        }
      }
    }),
    method::TURN_RETRY => ready(value(engine.retry())),
    method::TURN_WITHDRAW => with_params!(p::WithdrawParams, |p| {
      let withdrawn = match engine.withdraw(p.id) {
        Some((id, text, _)) => p::Withdrawn {
          withdrawn: true,
          id: Some(id),
          text: Some(text),
        },
        None => p::Withdrawn::default(),
      };
      ready(value(withdrawn))
    }),
    method::TURN_CANCEL => with_params!(p::CancelParams, |p| {
      // The turn stops at once; the helpers may wait for the supervisor,
      // off the reader's way.
      let (turn, with_helpers) = engine.stop_turn(p.helpers);
      if !with_helpers {
        return ready(value(p::Stopped {
          turn,
          helpers: Vec::new(),
        }));
      }
      off_thread(engine, move |e| {
        Ok(p::Stopped {
          turn,
          helpers: e.stop_helpers(),
        })
      })
    }),
    method::APPROVAL_ANSWER => with_params!(p::AnswerParams, |p| {
      ready(
        engine
          .answer_approval(p.id, p.decision, p.reason, p.choice)
          .map(|()| json!({}))
          .map_err(failed),
      )
    }),
    method::TURN_CONTINUE => with_params!(p::ContinueParams, |p| {
      ready(
        engine
          .answer_continue(p.id, p.keep_going)
          .map(|()| json!({}))
          .map_err(failed),
      )
    }),
    method::MODEL_LIST => with_params!(p::ListModelsParams, |p| {
      let engine = engine.clone();
      let wait = p.wait_secs.map(Duration::from_secs).unwrap_or(LIST_WAIT);
      Box::pin(async move {
        value(engine.list_models(p.refresh, wait).await.map_err(failed)?)
      })
    }),
    method::MODEL_SET => with_params!(p::SetModelParams, |p| {
      later!(engine.set_model(p.model, p.effort.map(Into::into)))
    }),
    method::PROVIDER_SET => with_params!(p::SetProviderParams, |p| {
      later!(engine.set_provider(p.provider, p.model, p.effort.map(Into::into)))
    }),
    method::PROVIDERS_RELOAD => later!(engine.reload_provider()),
    method::EFFORT_SET => with_params!(p::SetEffortParams, |p| {
      later!(engine.set_effort(p.effort.into()))
    }),
    method::MODE_SET => with_params!(p::SetModeParams, |p| {
      if p.default {
        later!(engine.set_default_mode(p.mode.into()))
      } else {
        later!(engine.set_mode(p.mode.into()))
      }
    }),
    method::HELPERS_LIST => {
      ready(engine.list_helpers().map_err(failed).and_then(value))
    }
    method::SANDBOX_SET => {
      with_params!(p::SandboxSetParams, |p| { later!(engine.set_sandbox(p)) })
    }
    method::COMMANDS_LIST => ready(value(engine.list_commands())),
    method::COMMANDS_OUTPUT => with_params!(p::CommandOutputParams, |p| {
      ready(
        engine
          .command_output(p.id, p.since)
          .map_err(failed)
          .and_then(value),
      )
    }),
    method::COMMANDS_STOP => with_params!(p::CommandParams, |p| {
      ready(
        engine
          .stop_command(p.id)
          .map(|()| json!({}))
          .map_err(failed),
      )
    }),
    method::HELPERS_SEND => with_params!(p::HelperMessageParams, |p| {
      ready(
        engine
          .send_to_helper(&p.name, &p.text)
          .map(|()| json!({}))
          .map_err(failed),
      )
    }),
    method::HELPERS_CANCEL => with_params!(p::HelperParams, |p| {
      ready(
        engine
          .cancel_helper(&p.name)
          .map(|()| json!({}))
          .map_err(failed),
      )
    }),
    method::HELPERS_MERGE => with_params!(p::HelperParams, |p| {
      let fut = engine.merge_helper(p.name);
      Box::pin(
        async move { value(p::Changed::note(fut.await.map_err(failed)?)) },
      )
    }),
    method::HELPERS_DROP => with_params!(p::HelperParams, |p| {
      ready(engine.drop_helper(&p.name).map_err(failed).and_then(value))
    }),
    // Reads of the memory run off the reader's way: a search may embed
    // the query, and the database may be busy with a turn's tool call.
    method::MEMORY_LIST => with_params!(p::MemoryListParams, |p| {
      off_thread(engine, move |e| e.memory_list(p).map_err(failed))
    }),
    method::MEMORY_RECALL => with_params!(p::MemoryRecallParams, |p| {
      off_thread(engine, move |e| e.memory_recall(p).map_err(failed))
    }),
    method::MEMORY_GET => with_params!(p::MemoryNameParams, |p| {
      off_thread(engine, move |e| e.memory_get(&p.name).map_err(failed))
    }),
    method::MEMORY_REMEMBER => with_params!(p::MemoryRememberParams, |p| {
      ready(engine.memory_remember(p).map_err(failed).and_then(value))
    }),
    method::MEMORY_FORGET => with_params!(p::MemoryNameParams, |p| {
      ready(
        engine
          .memory_forget(&p.name)
          .map_err(failed)
          .and_then(value),
      )
    }),
    method::MEMORY_PROMOTE => with_params!(p::MemoryPromoteParams, |p| {
      ready(
        engine
          .memory_promote(&p.name, p.to)
          .map_err(failed)
          .and_then(value),
      )
    }),
    method::MEMORY_UPDATE => with_params!(p::MemoryUpdateParams, |p| {
      ready(engine.memory_update(p).map_err(failed).and_then(value))
    }),
    method::MEMORY_LAYERS => {
      off_thread(engine, |e| e.memory_layers().map_err(failed))
    }
    method::MEMORY_MOVE => with_params!(p::MemoryMoveParams, |p| {
      ready(engine.memory_move(p).map_err(failed).and_then(value))
    }),
    method::MEMORY_FORGET_MANY => with_params!(p::MemoryNamesParams, |p| {
      ready(engine.memory_forget_many(p).map_err(failed).and_then(value))
    }),
    method::MEMORY_GRAPH => with_params!(p::MemoryGraphParams, |p| {
      off_thread(engine, move |e| e.memory_graph(p).map_err(failed))
    }),
    method::DOCUMENTS_LIST => {
      off_thread(engine, |e| e.documents_list().map_err(failed))
    }
    method::DOCUMENTS_KEEP => with_params!(p::DocumentKeepParams, |p| {
      let to = p.to.unwrap_or(p::DocumentScope::Project);
      off_thread(engine, move |e| {
        e.documents_keep(&p.document, to).map_err(failed)
      })
    }),
    method::DOCUMENTS_FORGET => with_params!(p::DocumentParams, |p| {
      off_thread(engine, move |e| {
        e.documents_forget(&p.document).map_err(failed)
      })
    }),
    method::HELPERS_EVENTS => with_params!(p::HelperEventsParams, |p| {
      let limit = p.limit.unwrap_or(50) as usize;
      ready(
        engine
          .helper_events(&p.name, limit)
          .map(|events| p::HelperEvents { events })
          .map_err(failed)
          .and_then(value),
      )
    }),
    method::HELPERS_APPROVE => with_params!(p::HelperApprovalParams, |p| {
      ready(
        engine
          .answer_helper_approval(&p.name, p.id, p.decision, p.reason)
          .map(|()| json!({}))
          .map_err(failed),
      )
    }),
    method::HELPERS_RENAME => with_params!(p::HelperRenameParams, |p| {
      ready(
        engine
          .rename_helper(&p.name, &p.new_name)
          .map_err(failed)
          .and_then(value),
      )
    }),
    method::HELPERS_ORCHESTRATE => with_params!(p::OrchestrateParams, |p| {
      later!(engine.set_orchestrate(Some(p.on)))
    }),
    method::HELPERS_ANSWER => with_params!(p::HelperAnswerParams, |p| {
      ready(
        engine
          .answer_helper_question(&p.name, p.id, &p.text)
          .map(|()| json!({}))
          .map_err(failed),
      )
    }),
    // The board is a database the engine opens; off the reader's way.
    method::BOARD_LIST => with_params!(p::BoardListParams, |p| {
      off_thread(engine, move |e| Ok(e.board_list(p)))
    }),
    method::BOARD_PROMOTE => with_params!(p::BoardPromoteParams, |p| {
      off_thread(engine, move |e| e.board_promote(&p.ids).map_err(failed))
    }),
    method::TEAM_REPLY => with_params!(p::TeamReplyParams, |p| {
      ready(
        engine
          .team_reply(p.id, &p.text)
          .map(|()| json!({}))
          .map_err(failed),
      )
    }),
    method::TEAM_NOTICE => with_params!(p::TeamNoticeParams, |p| {
      ready(
        engine
          .team_notice(&p.text)
          .map(|()| json!({}))
          .map_err(failed),
      )
    }),
    method::WORKSPACES_LIST => {
      off_thread(engine, |e| e.list_workspaces().map_err(failed))
    }
    method::WORKSPACES_GET => with_params!(p::WorkspaceParams, |p| {
      off_thread(engine, move |e| e.workspace(&p.name).map_err(failed))
    }),
    method::WORKSPACES_MERGE => with_params!(p::WorkspaceParams, |p| {
      let fut = engine.merge_workspace(p.name);
      Box::pin(
        async move { value(p::Changed::note(fut.await.map_err(failed)?)) },
      )
    }),
    method::WORKSPACES_DROP => with_params!(p::WorkspaceParams, |p| {
      off_thread(engine, move |e| e.drop_workspace(&p.name).map_err(failed))
    }),
    method::WORKSPACES_RENAME => with_params!(p::WorkspaceRenameParams, |p| {
      ready(
        engine
          .rename_workspace(&p.name, &p.new_name)
          .map_err(failed)
          .and_then(value),
      )
    }),
    method::WORKSPACES_PRUNE => with_params!(p::WorkspacePruneParams, |p| {
      off_thread(engine, move |e| {
        e.prune_workspaces_with(p.stale, p.all).map_err(failed)
      })
    }),
    method::WORKSPACES_RESUME => with_params!(p::WorkspaceResumeParams, |p| {
      if p.text.trim().is_empty() {
        ready(Err(rpc_error(
          error_code::INVALID_PARAMS,
          "the text is empty",
        )))
      } else {
        ready(
          engine
            .resume_workspace(&p.name, &p.text, p.model)
            .map_err(failed)
            .and_then(value),
        )
      }
    }),
    // They may ask the supervisor (the user's own file), which blocks.
    method::INSTRUCTIONS_LIST => {
      off_thread(engine, |e| e.instructions_list().map_err(failed))
    }
    method::INSTRUCTIONS_READ => with_params!(p::InstructionsFileParams, |p| {
      off_thread(engine, move |e| {
        e.instructions_read(&p.file).map_err(failed)
      })
    }),
    method::INSTRUCTIONS_INIT => ready(value(engine.init_instructions())),
    method::INSTRUCTIONS_WRITE => {
      with_params!(p::InstructionsWriteParams, |p| {
        off_thread(engine, move |e| {
          e.instructions_write(&p.file, &p.text, &p.revision)
            .map_err(failed)
        })
      })
    }
    // Opening a file never waits for a turn; a save does, as the file
    // tools are the turn's while it runs.
    method::FILES_READ => {
      with_params!(p::FileParams, |p| later!(engine.files_read(p.path)))
    }
    method::FILES_WRITE => {
      with_params!(p::FileWriteParams, |p| later!(engine.files_write(p)))
    }
    method::HOOKS_LIST => ready(value(engine.hooks_list())),
    method::CUSTOM_COMMANDS_LIST => ready(value(engine.custom_commands())),
    method::CUSTOM_COMMANDS_EXPAND => {
      with_params!(p::CustomCommandCall, |p| {
        ready(engine.expand_command(&p).map_err(failed).and_then(value))
      })
    }
    method::HOOKS_APPROVE => with_params!(p::HookParams, |p| {
      ready(
        engine
          .hooks_approve(&p.name)
          .map_err(failed)
          .and_then(value),
      )
    }),
    method::MCP_LIST => ready(value(engine.mcp_list())),
    method::MCP_APPROVE => with_params!(p::McpServerParams, |p| {
      ready(
        engine
          .mcp_approve(&p.server)
          .map_err(failed)
          .and_then(value),
      )
    }),
    method::MCP_ENABLE => with_params!(p::McpEnableParams, |p| {
      ready(
        engine
          .mcp_enable(&p.server, p.enabled)
          .map_err(failed)
          .and_then(value),
      )
    }),
    method::MCP_RESTART => with_params!(p::McpServerParams, |p| {
      ready(
        engine
          .mcp_restart(&p.server)
          .map_err(failed)
          .and_then(value),
      )
    }),
    // Waits for the server's answer.
    method::MCP_PROMPT => with_params!(p::McpPromptParams, |p| {
      off_thread(engine, move |e| {
        e.mcp_prompt(&p.server, &p.prompt, &p.arguments)
          .map(|text| p::McpPromptText { text })
          .map_err(failed)
      })
    }),
    method::FOLDERS_ADD => with_params!(p::FolderAddParams, |p| {
      let path = std::path::PathBuf::from(&p.path);
      if !path.is_absolute() {
        ready(Err(rpc_error(
          error_code::INVALID_PARAMS,
          "the path must be absolute",
        )))
      } else {
        later!(engine.change_folders(FolderChange::Add {
          path,
          read_only: p.read_only,
          name: p.name,
        }))
      }
    }),
    method::FOLDERS_REMOVE => with_params!(p::FolderRemoveParams, |p| {
      later!(engine.change_folders(FolderChange::Remove(p.name)))
    }),
    other => ready(Err(rpc_error(
      error_code::METHOD_NOT_FOUND,
      format!("no method `{other}`"),
    ))),
  }
}

/// Runs `f` on a blocking thread: the workspace methods run git and walk
/// folders, which must not hold up the other requests and the events.
fn off_thread<T: Serialize + Send + 'static>(
  engine: &Engine,
  f: impl FnOnce(&Engine) -> Result<T, RpcError> + Send + 'static,
) -> Reply {
  let engine = engine.clone();
  Box::pin(async move {
    let result = tokio::task::spawn_blocking(move || f(&engine))
      .await
      .map_err(|e| rpc_error(error_code::INTERNAL_ERROR, format!("{e}")))?;
    value(result?)
  })
}

/// True when the command line asks for the server: `chook serve` followed
/// by nothing or by options (`chook serve me a joke` is still a question).
pub fn wanted(args: &[std::ffi::OsString]) -> bool {
  args.get(1).is_some_and(|a| a == ARG)
    && args
      .get(2)
      .is_none_or(|a| a.to_string_lossy().starts_with('-'))
}

#[cfg(test)]
mod tests {
  use super::*;

  fn os(args: &[&str]) -> Vec<std::ffi::OsString> {
    args.iter().map(Into::into).collect()
  }

  #[test]
  fn serve_is_recognised_only_with_options() {
    assert!(wanted(&os(&["chook", "serve", "--stdio"])));
    assert!(wanted(&os(&["chook", "serve"])));
    assert!(!wanted(&os(&["chook", "serve", "me", "a", "joke"])));
    assert!(!wanted(&os(&["chook", "--", "serve"])));
    assert!(!wanted(&os(&["chook", "hi"])));
  }

  #[test]
  fn serve_options_parse_and_map_to_the_session() {
    let args = ServeArgs::try_parse_from([
      "chook serve",
      "--stdio",
      "-m",
      "m",
      "--mode",
      "ask",
      "--root",
      "/x",
      "--allow",
      "edit:src/**",
    ])
    .unwrap();
    let cli = args.into_cli();
    assert_eq!(cli.model.as_deref(), Some("m"));
    assert_eq!(cli.mode, Some(Mode::Ask));
    assert_eq!(cli.allow_rules, ["edit:src/**"]);
    assert!(cli.quiet);
    assert!(
      ServeArgs::try_parse_from(["chook serve"]).is_err(),
      "--stdio"
    );
  }

  #[test]
  fn unknown_methods_and_bad_params_are_errors() {
    let e = params::<p::SendParams>(json!({"txt": 1})).unwrap_err();
    assert_eq!(e.code, error_code::INVALID_PARAMS);
    let ok = params::<p::ResumeParams>(Value::Null).unwrap();
    assert_eq!(ok.id, None);
  }
}
