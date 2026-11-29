//! The host: what starts and reaches MCP servers for a session.
//!
//! The locked engine can neither start programs nor connect to ports
//! other than its provider's (see [`crate::lockdown`]). So when the lock
//! goes on, chook starts `chook __mcp-host` first, like the supervisor,
//! with piped stdin and stdout, and hands it the session's server
//! definitions in the first line ([`Setup`]). The host is not locked; it
//! accepts nothing but these requests about those servers, one JSON
//! object per line:
//!
//! ```text
//! {"op":"start","server":"github"}
//! {"op":"send","server":"github","message":{...},"headers":{...}}
//! {"op":"cancel","server":"github","id":7}
//! {"op":"stop","server":"github"}
//! {"op":"shutdown"}
//! ```
//!
//! and reports what happens as [`Event`] lines (`started`, `message`,
//! `http_error`, `stderr`, `exited`, `failed`, `log`). It runs no shell
//! and no command but the servers' own, as they were defined when chook
//! started; the engine can name a server, not a program. It starts each
//! stdio server in its own fence (see [`super::confine`]), with a small
//! environment of its own (the session's provider keys are not in it),
//! in a process group of its own, and stops them all when the engine's
//! end of the pipe closes.
//!
//! Without the lock the same [`Core`] runs inside the engine's process
//! ([`InProcess`]), which is also how the tests drive it.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitCode, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::config::{ServerDef, Transport, expand};
use super::http::{Failure, Http};

/// The hidden first argument that turns chook into the host.
pub const ARG: &str = "__mcp-host";
/// Longest line read from a server.
const LINE_LIMIT: usize = 32 * 1024 * 1024;
/// Longest stderr line passed on.
const STDERR_LINE: usize = 2000;
/// How long a stopped server gets to exit before it is killed.
const STOP_GRACE: Duration = Duration::from_secs(2);

/// What the host is told once, first.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Setup {
  pub root: PathBuf,
  pub servers: Vec<ServerDef>,
  /// chook's own files: a fence never reaches them.
  #[serde(default)]
  pub protected: Vec<PathBuf>,
  /// The session's folders (a project of several; empty: the root
  /// alone), with whether they may be changed: `project = "read"` or
  /// `"write"` covers all of them.
  #[serde(default)]
  pub folders: Vec<(PathBuf, bool)>,
}

/// A request to the host.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
  Start {
    server: String,
  },
  Send {
    server: String,
    message: Value,
    /// For HTTP: headers of this request (protocol version, method, ...).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    headers: BTreeMap<String, String>,
  },
  /// For HTTP: stop waiting for request `id` (stdio servers get a
  /// `notifications/cancelled` message instead).
  Cancel {
    server: String,
    id: Value,
  },
  Stop {
    server: String,
  },
  Shutdown,
}

/// What the host reports.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
  Ready,
  /// The server runs (stdio) or can be reached (HTTP); `confinement`
  /// says how it is fenced in.
  Started {
    server: String,
    confinement: String,
  },
  /// It could not be started.
  Failed {
    server: String,
    error: String,
  },
  /// A message from the server.
  Message {
    server: String,
    message: Value,
  },
  /// An HTTP request failed (`status` 0: no answer at all).
  HttpError {
    server: String,
    #[serde(default)]
    id: Option<Value>,
    status: u16,
    body: String,
  },
  /// A message could not be given to the server: it does not run.
  Undelivered {
    server: String,
    #[serde(default)]
    id: Option<Value>,
  },
  /// A line the server wrote to stderr.
  Stderr {
    server: String,
    line: String,
  },
  /// The server's process ended; `stopped` when the engine asked for it.
  Exited {
    server: String,
    #[serde(default)]
    code: Option<i32>,
    stopped: bool,
  },
  /// A note for the log.
  Log {
    server: String,
    text: String,
  },
}

impl Event {
  pub fn server(&self) -> &str {
    match self {
      Event::Ready => "",
      Event::Started { server, .. }
      | Event::Failed { server, .. }
      | Event::Message { server, .. }
      | Event::HttpError { server, .. }
      | Event::Undelivered { server, .. }
      | Event::Stderr { server, .. }
      | Event::Exited { server, .. }
      | Event::Log { server, .. } => server,
    }
  }
}

/// Where events go.
pub type Emit = Arc<dyn Fn(Event) + Send + Sync>;

/// Something requests can be sent to: a host in this process or in its
/// own.
pub trait Link: Send + Sync {
  fn send(&self, request: Request);
}

/// A running stdio server.
struct Proc {
  child: Arc<Mutex<Child>>,
  /// Its own temporary folder.
  temp: Option<PathBuf>,
  stdin: Option<ChildStdin>,
  /// Set when the engine stopped it.
  stopping: Arc<std::sync::atomic::AtomicBool>,
}

enum Running {
  Stdio(Proc),
  Http(Arc<Http>),
}

/// The host's work: the servers it runs.
pub struct Core {
  setup: Setup,
  emit: Emit,
  servers: Mutex<HashMap<String, Running>>,
  rt: tokio::runtime::Runtime,
}

/// The environment variables a server gets from chook's own, besides
/// those of its definition: enough to find programs, the home folder,
/// the locale, the proxies and the temporary folder; not the provider
/// keys or anything else.
const PASSED_ENV: &[&str] = &[
  "PATH",
  "HOME",
  "USER",
  "LOGNAME",
  "LANG",
  "LANGUAGE",
  "LC_ALL",
  "LC_CTYPE",
  "LC_MESSAGES",
  "TZ",
  "TMPDIR",
  "TERM",
  "SHELL",
  "XDG_CONFIG_HOME",
  "XDG_CACHE_HOME",
  "XDG_DATA_HOME",
  "XDG_STATE_HOME",
  "XDG_RUNTIME_DIR",
  "HTTP_PROXY",
  "HTTPS_PROXY",
  "ALL_PROXY",
  "NO_PROXY",
  "http_proxy",
  "https_proxy",
  "all_proxy",
  "no_proxy",
  "SSL_CERT_FILE",
  "SSL_CERT_DIR",
  "NODE_EXTRA_CA_CERTS",
  "NVM_DIR",
  "NVM_BIN",
  "PYENV_ROOT",
  "CARGO_HOME",
  "RUSTUP_HOME",
  "GOPATH",
  "DENO_DIR",
  "BUN_INSTALL",
  // Windows.
  "SystemRoot",
  "SYSTEMROOT",
  "SystemDrive",
  "windir",
  "ComSpec",
  "PATHEXT",
  "USERPROFILE",
  "USERNAME",
  "APPDATA",
  "LOCALAPPDATA",
  "TEMP",
  "TMP",
  "HOMEDRIVE",
  "HOMEPATH",
  "ProgramFiles",
  "ProgramFiles(x86)",
  "ProgramW6432",
  "ProgramData",
  "CommonProgramFiles",
  "NUMBER_OF_PROCESSORS",
  "PROCESSOR_ARCHITECTURE",
  "OS",
  "COMPUTERNAME",
];

fn lookup(name: &str) -> Option<String> {
  std::env::var(name).ok()
}

/// `~/x` with the home folder.
fn expand_home(path: &str) -> PathBuf {
  crate::config::expand_tilde(path)
}

/// Reads one line of at most [`LINE_LIMIT`] bytes; a longer one is
/// skipped up to its end. `None` at the end of the stream.
fn read_line(r: &mut impl BufRead) -> Option<Result<String, usize>> {
  let mut buf = Vec::new();
  let mut too_long = 0usize;
  loop {
    let chunk = match r.fill_buf() {
      Ok(c) => c,
      Err(_) => return None,
    };
    if chunk.is_empty() {
      if buf.is_empty() && too_long == 0 {
        return None;
      }
      break;
    }
    let (part, done) = match chunk.iter().position(|&b| b == b'\n') {
      Some(i) => (&chunk[..i], Some(i + 1)),
      None => (chunk, None),
    };
    if buf.len() + part.len() <= LINE_LIMIT && too_long == 0 {
      buf.extend_from_slice(part);
    } else {
      too_long += buf.len() + part.len();
      buf.clear();
    }
    let used = done.unwrap_or(chunk.len());
    r.consume(used);
    if done.is_some() {
      break;
    }
  }
  if too_long > 0 {
    return Some(Err(too_long));
  }
  Some(Ok(String::from_utf8_lossy(&buf).into_owned()))
}

impl Core {
  pub fn new(setup: Setup, emit: Emit) -> Result<Arc<Core>> {
    remove_stale_temp();
    let rt = tokio::runtime::Builder::new_multi_thread()
      .worker_threads(2)
      .thread_name("mcp-host")
      .enable_all()
      .build()
      .context("cannot start the MCP host's runtime")?;
    Ok(Arc::new(Core {
      setup,
      emit,
      servers: Mutex::new(HashMap::new()),
      rt,
    }))
  }

  fn def(&self, name: &str) -> Option<&ServerDef> {
    self.setup.servers.iter().find(|d| d.name == name)
  }

  /// Handles one request. Starting a program happens here, on the
  /// calling thread, which must live as long as the servers (on Linux
  /// they get a signal when it ends).
  pub fn handle(self: &Arc<Self>, request: Request) {
    match request {
      Request::Start { server } => {
        if let Err(e) = self.start(&server) {
          (self.emit)(Event::Failed {
            server,
            error: format!("{e:#}"),
          });
        }
      }
      Request::Send {
        server,
        message,
        headers,
      } => self.send(&server, message, headers),
      Request::Cancel { server, id } => {
        if let Some(Running::Http(h)) =
          self.servers.lock().expect("servers").get(&server)
        {
          h.cancel(&id);
        }
      }
      Request::Stop { server } => self.stop(&server),
      Request::Shutdown => self.stop_all(),
    }
  }

  pub fn stop_all(&self) {
    let names: Vec<String> = self
      .servers
      .lock()
      .expect("servers")
      .keys()
      .cloned()
      .collect();
    for n in names {
      self.stop(&n);
    }
  }

  fn start(self: &Arc<Self>, name: &str) -> Result<()> {
    let def = self
      .def(name)
      .ok_or_else(|| anyhow!("no server `{name}` in this session"))?
      .clone();
    // A server that still runs is stopped first.
    self.stop(name);
    match &def.transport {
      Transport::Stdio { .. } => self.start_stdio(&def),
      Transport::Http {
        url,
        headers,
        bearer_env,
        key_cmd,
      } => {
        let mut missing = Vec::new();
        let url = {
          let (u, m) = expand(url, &lookup);
          missing.extend(m);
          u
        };
        let mut hs = BTreeMap::new();
        for (k, v) in headers {
          let (v, m) = expand(v, &lookup);
          missing.extend(m);
          hs.insert(k.clone(), v);
        }
        let mut token = None;
        if let Some(var) = bearer_env {
          match lookup(var).filter(|v| !v.is_empty()) {
            Some(t) => token = Some(t),
            None => missing.push(var.clone()),
          }
        }
        if token.is_none()
          && let Some(cmd) = key_cmd
        {
          token = Some(
            crate::config::run_key_cmd(cmd)
              .with_context(|| format!("key_cmd of `{name}`"))?,
          );
        }
        if !missing.is_empty() {
          (self.emit)(Event::Log {
            server: name.to_string(),
            text: format!(
              "environment variables not set: {}",
              missing.join(", ")
            ),
          });
        }
        let http =
          Http::new(url, hs, token, key_cmd.clone()).map_err(|e| anyhow!(e))?;
        self
          .servers
          .lock()
          .expect("servers")
          .insert(name.to_string(), Running::Http(Arc::new(http)));
        (self.emit)(Event::Started {
          server: name.to_string(),
          confinement: "a server on the network (HTTP)".into(),
        });
        Ok(())
      }
    }
  }

  fn start_stdio(self: &Arc<Self>, def: &ServerDef) -> Result<()> {
    let Transport::Stdio {
      command,
      args,
      env,
      cwd,
    } = &def.transport
    else {
      unreachable!("a stdio server");
    };
    let name = def.name.clone();
    let mut missing = Vec::new();
    let mut ex = |t: &str| {
      let (v, m) = expand(t, &lookup);
      missing.extend(m);
      v
    };
    let command = ex(command);
    let args: Vec<String> = args.iter().map(|a| ex(a)).collect();
    let mut vars: BTreeMap<String, String> = PASSED_ENV
      .iter()
      .filter_map(|k| std::env::var(k).ok().map(|v| (k.to_string(), v)))
      .collect();
    for (k, v) in env {
      vars.insert(k.clone(), ex(v));
    }
    let cwd = match cwd {
      Some(c) => expand_home(&ex(c)),
      None => self.setup.root.clone(),
    };
    // A temporary folder of its own, readable only by the user.
    static STARTS: std::sync::atomic::AtomicU64 =
      std::sync::atomic::AtomicU64::new(0);
    let n = STARTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let temp = std::env::temp_dir().join(format!(
      "chook-mcp.{}.{}.{n}",
      std::process::id(),
      def.key
    ));
    let temp = match make_private_dir(&temp) {
      Ok(()) => {
        for k in ["TMPDIR", "TMP", "TEMP"] {
          if !env.contains_key(k) {
            vars.insert(k.to_string(), temp.display().to_string());
          }
        }
        Some(temp)
      }
      Err(_) => None,
    };
    let cwd = if cwd.is_relative() {
      self.setup.root.join(cwd)
    } else {
      cwd
    };
    if !missing.is_empty() {
      (self.emit)(Event::Log {
        server: name.clone(),
        text: format!("environment variables not set: {}", missing.join(", ")),
      });
    }
    let path_var = vars
      .get("PATH")
      .cloned()
      .or_else(|| vars.get("Path").cloned());
    let program = super::confine::which(&command, path_var.as_deref(), &cwd)
      .ok_or_else(|| {
        anyhow!(
          "cannot find the program `{command}`{}",
          if command.contains('/') || command.contains('\\') {
            String::new()
          } else {
            " on the PATH".to_string()
          }
        )
      })?;
    let mut cmd = Command::new(&program);
    cmd
      .args(&args)
      .env_clear()
      .envs(&vars)
      .current_dir(&cwd)
      .stdin(Stdio::piped())
      .stdout(Stdio::piped())
      .stderr(Stdio::piped());
    #[cfg(unix)]
    {
      use std::os::unix::process::CommandExt;
      // Ctrl+C in the terminal is for chook, not for its servers.
      cmd.process_group(0);
    }
    #[cfg(target_os = "linux")]
    {
      use std::os::unix::process::CommandExt;
      // SAFETY: prctl only; the server ends when the host does.
      unsafe {
        cmd.pre_exec(|| {
          libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM, 0, 0, 0);
          Ok(())
        });
      }
    }
    #[cfg(windows)]
    {
      use std::os::windows::process::CommandExt;
      // CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP.
      cmd.creation_flags(0x0800_0000 | 0x0000_0200);
    }
    let input = super::confine::Input {
      command: Some(program.clone()),
      args: args.clone(),
      path_var: vars.get("PATH").cloned(),
      cwd: Some(cwd.clone()),
      project: def.project,
      root: self.setup.root.clone(),
      read: def.read.iter().map(|p| expand_home(p)).collect(),
      write: def.write.iter().map(|p| expand_home(p)).collect(),
      home: dirs::home_dir(),
      protected: self.setup.protected.clone(),
      temp: temp.clone(),
      folders: self.setup.folders.clone(),
    };
    let confinement = self.fence(def, &mut cmd, &input);
    let mut child = cmd
      .spawn()
      .with_context(|| format!("cannot start {}", program.display()))?;
    let stdin = child.stdin.take();
    let stdout = child.stdout.take().expect("piped");
    let stderr = child.stderr.take().expect("piped");
    let child = Arc::new(Mutex::new(child));
    let stopping = Arc::new(std::sync::atomic::AtomicBool::new(false));
    self.servers.lock().expect("servers").insert(
      name.clone(),
      Running::Stdio(Proc {
        child: Arc::clone(&child),
        temp: temp.clone(),
        stdin,
        stopping: Arc::clone(&stopping),
      }),
    );
    (self.emit)(Event::Started {
      server: name.clone(),
      confinement,
    });
    let emit = Arc::clone(&self.emit);
    let n = name.clone();
    let out = std::thread::spawn(move || {
      let mut r = BufReader::with_capacity(64 * 1024, stdout);
      while let Some(line) = read_line(&mut r) {
        match line {
          Ok(l) if l.trim().is_empty() => {}
          Ok(l) => match serde_json::from_str::<Value>(&l) {
            Ok(message) => emit(Event::Message {
              server: n.clone(),
              message,
            }),
            Err(_) => emit(Event::Log {
              server: n.clone(),
              text: format!(
                "not a message on stdout: {}",
                l.chars().take(200).collect::<String>()
              ),
            }),
          },
          Err(len) => emit(Event::Log {
            server: n.clone(),
            text: format!("a message of {len} bytes was too long; skipped"),
          }),
        }
      }
    });
    let emit = Arc::clone(&self.emit);
    let n = name.clone();
    std::thread::spawn(move || {
      let mut r = BufReader::new(stderr);
      while let Some(line) = read_line(&mut r) {
        let line = match line {
          Ok(l) => l,
          Err(len) => format!("[{len} bytes]"),
        };
        let line: String = line.trim_end().chars().take(STDERR_LINE).collect();
        if !line.is_empty() {
          emit(Event::Stderr {
            server: n.clone(),
            line,
          });
        }
      }
    });
    let emit = Arc::clone(&self.emit);
    std::thread::spawn(move || {
      let code = loop {
        if let Ok(Some(status)) = child.lock().expect("child").try_wait() {
          break status.code();
        }
        std::thread::sleep(Duration::from_millis(50));
      };
      // The last messages first.
      let _ = out.join();
      if let Some(t) = temp {
        let _ = std::fs::remove_dir_all(t);
      }
      emit(Event::Exited {
        server: name,
        code,
        stopped: stopping.load(std::sync::atomic::Ordering::SeqCst),
      });
    });
    Ok(())
  }

  /// Puts the fence around `cmd` where this system can, and says what it
  /// is.
  #[allow(unused_variables)]
  fn fence(
    &self,
    def: &ServerDef,
    cmd: &mut Command,
    input: &super::confine::Input,
  ) -> String {
    if !def.sandbox {
      return "not confined (sandbox = false)".into();
    }
    #[cfg(target_os = "linux")]
    {
      let plan = super::confine::plan(input);
      (self.emit)(Event::Log {
        server: def.name.clone(),
        text: format!("fence: {}", plan.describe()),
      });
      match super::confine::prepare(&plan) {
        Ok(prepared) => {
          super::confine::enter_in_child(cmd, &prepared);
          // The ruleset's descriptor must outlive the spawn.
          let summary = prepared.summary.clone();
          FENCES.lock().expect("fences").push(prepared);
          let project = match def.project {
            super::config::ProjectAccess::None => "no access to the project",
            super::config::ProjectAccess::Read => "reads the project",
            super::config::ProjectAccess::Write => {
              "reads and changes the project"
            }
          };
          return format!(
            "{summary}: its program, toolchains and caches; {project}; \
             network allowed"
          );
        }
        Err(why) => return format!("not confined ({why})"),
      }
    }
    #[allow(unreachable_code)]
    "not confined (MCP servers are sandboxed on Linux only)".into()
  }

  fn send(
    self: &Arc<Self>,
    name: &str,
    message: Value,
    headers: BTreeMap<String, String>,
  ) {
    let id = message
      .get("id")
      .filter(|_| message.get("method").is_some())
      .cloned();
    let mut servers = self.servers.lock().expect("servers");
    match servers.get_mut(name) {
      Some(Running::Stdio(p)) => {
        let mut line = serde_json::to_vec(&message).unwrap_or_default();
        line.push(b'\n');
        let ok = p
          .stdin
          .as_mut()
          .is_some_and(|s| s.write_all(&line).and_then(|_| s.flush()).is_ok());
        if !ok {
          (self.emit)(Event::Log {
            server: name.to_string(),
            text: "cannot write to the server; it has ended".into(),
          });
          (self.emit)(Event::Undelivered {
            server: name.to_string(),
            id,
          });
        }
      }
      Some(Running::Http(h)) => {
        let h = Arc::clone(h);
        drop(servers);
        let emit = Arc::clone(&self.emit);
        let n = name.to_string();
        let on_message = Arc::new(move |m: Value| {
          emit(Event::Message {
            server: n.clone(),
            message: m,
          })
        });
        let emit = Arc::clone(&self.emit);
        let n = name.to_string();
        let on_failure = Arc::new(move |id: Option<Value>, f: Failure| {
          let (status, body) = match f {
            Failure::Status(s, b) => (s, b),
            Failure::Network(e) => (0, e),
          };
          emit(Event::HttpError {
            server: n.clone(),
            id,
            status,
            body,
          })
        });
        h.post(self.rt.handle(), message, headers, on_message, on_failure);
      }
      None => (self.emit)(Event::Undelivered {
        server: name.to_string(),
        id,
      }),
    }
  }

  fn stop(&self, name: &str) {
    let running = self.servers.lock().expect("servers").remove(name);
    match running {
      None => {}
      Some(Running::Http(h)) => {
        self.rt.block_on(h.close());
      }
      Some(Running::Stdio(mut p)) => {
        p.stopping.store(true, std::sync::atomic::Ordering::SeqCst);
        // Closing stdin is the polite way; then a kill.
        drop(p.stdin.take());
        let deadline = Instant::now() + STOP_GRACE;
        loop {
          let done = p
            .child
            .lock()
            .expect("child")
            .try_wait()
            .map_or(true, |s| s.is_some());
          if done {
            break;
          }
          if Instant::now() >= deadline {
            let mut c = p.child.lock().expect("child");
            kill_tree(&mut c);
            break;
          }
          std::thread::sleep(Duration::from_millis(20));
        }
        // Here too: the host may end before the thread that waits for
        // the server gets to it.
        if let Some(t) = &p.temp {
          let _ = std::fs::remove_dir_all(t);
        }
      }
    }
  }
}

/// Removes the temporary folders of servers whose host no longer runs
/// (killed, so that it could not clean up): `chook-mcp.<pid>.*` in the
/// temporary folder, where no process `<pid>` exists. Linux only, where
/// `/proc` tells.
#[cfg(target_os = "linux")]
fn remove_stale_temp() {
  let Ok(list) = std::fs::read_dir(std::env::temp_dir()) else {
    return;
  };
  for e in list.flatten() {
    let name = e.file_name().to_string_lossy().into_owned();
    let Some(pid) = name
      .strip_prefix("chook-mcp.")
      .and_then(|r| r.split('.').next())
      .and_then(|p| p.parse::<u32>().ok())
    else {
      continue;
    };
    let mine = e.metadata().is_ok_and(|m| {
      use std::os::unix::fs::MetadataExt;
      // SAFETY: getuid has no preconditions.
      m.uid() == unsafe { libc::getuid() }
    });
    if mine && !Path::new(&format!("/proc/{pid}")).exists() {
      let _ = std::fs::remove_dir_all(e.path());
    }
  }
}

#[cfg(not(target_os = "linux"))]
fn remove_stale_temp() {}

/// Creates `dir` for this user alone (a leftover of the same name is
/// emptied first).
fn make_private_dir(dir: &Path) -> std::io::Result<()> {
  let _ = std::fs::remove_dir_all(dir);
  #[cfg(unix)]
  {
    use std::os::unix::fs::DirBuilderExt;
    std::fs::DirBuilder::new().mode(0o700).create(dir)
  }
  #[cfg(not(unix))]
  std::fs::DirBuilder::new().create(dir)
}

/// Kills a server and what it started in its process group.
fn kill_tree(child: &mut Child) {
  #[cfg(unix)]
  {
    let pid = child.id() as libc::pid_t;
    // SAFETY: signals to the group this host created for the server.
    unsafe {
      libc::kill(-pid, libc::SIGKILL);
    }
  }
  let _ = child.kill();
  let _ = child.wait();
}

/// The rulesets of servers started from this process: their descriptors
/// stay open until the host ends (they are small, one per start).
#[cfg(target_os = "linux")]
static FENCES: Mutex<Vec<super::confine::Prepared>> = Mutex::new(Vec::new());

/// A host in this process: a thread that handles the requests in order.
pub struct InProcess {
  tx: Mutex<mpsc::Sender<Request>>,
}

impl InProcess {
  pub fn start(setup: Setup, emit: Emit) -> Result<InProcess> {
    let core = Core::new(setup, emit)?;
    let (tx, rx) = mpsc::channel::<Request>();
    std::thread::Builder::new()
      .name("mcp-host".into())
      .spawn(move || {
        while let Ok(r) = rx.recv() {
          let last = r == Request::Shutdown;
          core.handle(r);
          if last {
            break;
          }
        }
        core.stop_all();
      })
      .context("cannot start the MCP host thread")?;
    Ok(InProcess { tx: Mutex::new(tx) })
  }
}

impl Link for InProcess {
  fn send(&self, request: Request) {
    let _ = self.tx.lock().expect("host").send(request);
  }
}

impl Drop for InProcess {
  fn drop(&mut self) {
    let _ = self.tx.lock().expect("host").send(Request::Shutdown);
  }
}

/// `chook __mcp-host`: serves requests on stdin until it closes.
pub fn main() -> ExitCode {
  let stdin = std::io::stdin();
  let mut input = stdin.lock();
  let out = Arc::new(Mutex::new(std::io::stdout()));
  let mut line = String::new();
  if input.read_line(&mut line).unwrap_or(0) == 0 {
    return ExitCode::FAILURE;
  }
  let write = {
    let out = Arc::clone(&out);
    move |e: &Event| {
      let text = serde_json::to_string(e).unwrap_or_default();
      let mut o = out.lock().unwrap_or_else(|p| p.into_inner());
      let _ = writeln!(o, "{text}");
      let _ = o.flush();
    }
  };
  let setup: Setup = match serde_json::from_str(&line) {
    Ok(s) => s,
    Err(e) => {
      write(&Event::Log {
        server: String::new(),
        text: format!("bad setup line: {e}"),
      });
      return ExitCode::FAILURE;
    }
  };
  let emit: Emit = {
    let write = write.clone();
    Arc::new(move |e: Event| write(&e))
  };
  let core = match Core::new(setup, emit) {
    Ok(c) => c,
    Err(e) => {
      write(&Event::Log {
        server: String::new(),
        text: format!("{e:#}"),
      });
      return ExitCode::FAILURE;
    }
  };
  write(&Event::Ready);
  loop {
    line.clear();
    match input.read_line(&mut line) {
      Ok(0) | Err(_) => break,
      Ok(_) => {}
    }
    if line.trim().is_empty() {
      continue;
    }
    match serde_json::from_str::<Request>(&line) {
      Ok(Request::Shutdown) => break,
      Ok(r) => core.handle(r),
      Err(e) => write(&Event::Log {
        server: String::new(),
        text: format!("unknown request: {e}"),
      }),
    }
  }
  core.stop_all();
  ExitCode::SUCCESS
}

/// The engine's connection to a host in a process of its own.
pub struct Process {
  child: Option<Child>,
  stdin: Mutex<Option<Box<dyn Write + Send>>>,
  stdout: Mutex<Option<BufReader<Box<dyn Read + Send>>>>,
  /// The raw pipe handles, for a confined copy on Windows.
  #[cfg(windows)]
  pipes: Option<(usize, usize)>,
}

impl Process {
  /// Starts `chook __mcp-host` with `setup` and waits for its ready
  /// line. Must run before the Landlock lock, which forbids starting
  /// programs.
  pub fn spawn(setup: &Setup) -> Result<Process> {
    let exe = std::env::current_exe().context("cannot find chook itself")?;
    Process::spawn_with(&exe, &[ARG], setup)
  }

  /// [`Process::spawn`] with another program (the tests' own binary).
  pub fn spawn_with(
    exe: &Path,
    args: &[&str],
    setup: &Setup,
  ) -> Result<Process> {
    let mut cmd = Command::new(exe);
    cmd
      .args(args)
      .stdin(Stdio::piped())
      .stdout(Stdio::piped())
      .stderr(Stdio::null());
    #[cfg(unix)]
    {
      use std::os::unix::process::CommandExt;
      cmd.process_group(0);
    }
    #[cfg(windows)]
    {
      use std::os::windows::process::CommandExt;
      cmd.creation_flags(0x0000_0200);
    }
    let mut child = cmd.spawn().context("cannot start the MCP host")?;
    let stdin = child.stdin.take().expect("piped");
    let stdout = child.stdout.take().expect("piped");
    #[cfg(windows)]
    let pipes = {
      use std::os::windows::io::AsRawHandle;
      Some((
        stdin.as_raw_handle() as usize,
        stdout.as_raw_handle() as usize,
      ))
    };
    let mut stdin: Box<dyn Write + Send> = Box::new(stdin);
    let mut stdout: BufReader<Box<dyn Read + Send>> =
      BufReader::new(Box::new(stdout));
    let line = serde_json::to_string(setup)?;
    writeln!(stdin, "{line}").and_then(|_| stdin.flush())?;
    let mut answer = String::new();
    stdout.read_line(&mut answer)?;
    match serde_json::from_str::<Event>(&answer) {
      Ok(Event::Ready) => {}
      Ok(Event::Log { text, .. }) => {
        bail!("the MCP host did not start: {text}")
      }
      _ => bail!("the MCP host did not start"),
    }
    Ok(Process {
      child: Some(child),
      stdin: Mutex::new(Some(stdin)),
      stdout: Mutex::new(Some(stdout)),
      #[cfg(windows)]
      pipes,
    })
  }

  /// The connection a warden started and handed over (Windows).
  #[cfg(windows)]
  pub fn from_pipes(stdin: std::fs::File, stdout: std::fs::File) -> Process {
    Process {
      child: None,
      stdin: Mutex::new(Some(Box::new(stdin))),
      stdout: Mutex::new(Some(BufReader::new(Box::new(stdout)))),
      pipes: None,
    }
  }

  /// The pipe handles, for a confined copy to inherit (Windows).
  #[cfg(windows)]
  pub fn pipes(&self) -> Option<(usize, usize)> {
    self.pipes
  }

  /// Reads the host's events into `emit` on a thread of its own; call it
  /// after the lock (threads started before it would not be covered).
  pub fn connect(&self, emit: Emit) {
    let Some(mut stdout) = self.stdout.lock().expect("stdout").take() else {
      return;
    };
    std::thread::spawn(move || {
      while let Some(Ok(line)) = read_line(&mut stdout) {
        if let Ok(e) = serde_json::from_str::<Event>(&line) {
          emit(e);
        }
      }
      emit(Event::Log {
        server: String::new(),
        text: "the MCP host has ended".into(),
      });
    });
  }
}

impl Link for Process {
  fn send(&self, request: Request) {
    let mut stdin = self.stdin.lock().expect("stdin");
    let Some(w) = stdin.as_mut() else { return };
    let line = serde_json::to_string(&request).unwrap_or_default();
    if writeln!(w, "{line}").and_then(|_| w.flush()).is_err() {
      *stdin = None;
    }
  }
}

impl Drop for Process {
  fn drop(&mut self) {
    // Closing stdin stops the host and its servers.
    self.stdin.lock().expect("stdin").take();
    if let Some(mut c) = self.child.take() {
      let deadline = Instant::now() + STOP_GRACE + Duration::from_secs(1);
      while Instant::now() < deadline {
        if !matches!(c.try_wait(), Ok(None)) {
          return;
        }
        std::thread::sleep(Duration::from_millis(20));
      }
      let _ = c.kill();
      let _ = c.wait();
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn requests_and_events_are_json_lines() {
    let r = Request::Send {
      server: "gh".into(),
      message: serde_json::json!({"jsonrpc": "2.0", "id": 1}),
      headers: BTreeMap::new(),
    };
    let text = serde_json::to_string(&r).unwrap();
    assert_eq!(
      text,
      r#"{"op":"send","server":"gh","message":{"id":1,"jsonrpc":"2.0"}}"#
    );
    assert_eq!(serde_json::from_str::<Request>(&text).unwrap(), r);
    let e: Event = serde_json::from_str(
      r#"{"type":"exited","server":"gh","code":1,"stopped":false}"#,
    )
    .unwrap();
    assert_eq!(e.server(), "gh");
    assert!(serde_json::from_str::<Request>(r#"{"op":"exec"}"#).is_err());
  }

  #[test]
  fn long_lines_are_skipped_not_kept() {
    let text = format!("{}\nok\n", "x".repeat(LINE_LIMIT + 10));
    let mut r = std::io::BufReader::new(text.as_bytes());
    assert!(matches!(read_line(&mut r), Some(Err(n)) if n > LINE_LIMIT));
    assert_eq!(read_line(&mut r), Some(Ok("ok".into())));
    assert_eq!(read_line(&mut r), None);
  }
}
