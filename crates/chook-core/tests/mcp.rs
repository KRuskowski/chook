//! MCP servers end to end: a small MCP server written here (this binary
//! started again with `CHOOK_MCP_ROLE`), over stdio in both protocol
//! eras and over Streamable HTTP in both, reached through the host as a
//! session reaches it; the agent's permission decisions, approvals and
//! audit lines for its tools; a project's `.mcp.json` that runs nothing
//! before the user approves it; cancellation, timeouts and a crash with
//! its restart; and on Linux the Landlock fence of a stdio server, which
//! must not read `~/.ssh` in the fake home folder of the run.
//!
//! Runs without the test harness: the binary is the server too, and the
//! fake home folder is set while it is still single-threaded.

use std::collections::{BTreeMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const ROLE_ENV: &str = "CHOOK_MCP_ROLE";
const LOG_ENV: &str = "CHOOK_MCP_LOG";

type Test = fn(&Fixture) -> Result<(), String>;

fn main() -> ExitCode {
  if let Ok(role) = std::env::var(ROLE_ENV) {
    server::stdio(&role);
    return ExitCode::SUCCESS;
  }
  let fx = Fixture::new();
  // SAFETY: still single-threaded.
  unsafe {
    std::env::set_var("HOME", &fx.home);
    std::env::set_var("CHOOK_DATA_DIR", &fx.data);
    std::env::set_var("CHOOK_CONFIG", fx.base.join("config.toml"));
  }
  let tests: Vec<(&str, Test)> = vec![
    ("stdio_modern", tests::stdio_modern),
    ("stdio_legacy", tests::stdio_legacy),
    ("stdio_legacy_silent", tests::stdio_legacy_silent),
    ("http_modern", tests::http_modern),
    ("http_legacy", tests::http_legacy),
    ("cancel_and_timeout", tests::cancel_and_timeout),
    ("crash_and_restart", tests::crash_and_restart),
    ("project_approval", tests::project_approval),
    ("agent_permissions", tests::agent_permissions),
    ("confinement", tests::confinement),
    ("serve_host", tests::serve_host),
    ("temp_folders", tests::temp_folders),
  ];
  let only = std::env::args().nth(1);
  let mut failed = 0;
  for (name, test) in tests {
    if only.as_deref().is_some_and(|o| !name.contains(o)) {
      continue;
    }
    let started = Instant::now();
    match test(&fx) {
      Ok(()) => {
        println!("mcp {name}: ok ({:.1}s)", started.elapsed().as_secs_f32())
      }
      Err(e) => {
        failed += 1;
        eprintln!("mcp {name}: FAILED: {e}");
      }
    }
  }
  if failed > 0 {
    eprintln!("mcp: {failed} failed");
    return ExitCode::FAILURE;
  }
  ExitCode::SUCCESS
}

macro_rules! ensure {
  ($cond:expr, $($fmt:tt)+) => {
    if !$cond {
      return Err(format!($($fmt)+));
    }
  };
}

/// The folders of the run: a fake home with keys in `.ssh`, a project,
/// chook's data folder.
struct Fixture {
  base: PathBuf,
  home: PathBuf,
  proj: PathBuf,
  data: PathBuf,
}

impl Fixture {
  fn new() -> Fixture {
    let base = std::env::temp_dir()
      .join(format!("chook-mcp-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let home = base.join("home");
    let proj = base.join("proj");
    let data = base.join("data");
    for d in [
      home.join(".ssh"),
      home.join(".cargo"),
      proj.clone(),
      data.clone(),
      base.join("logs"),
    ] {
      std::fs::create_dir_all(&d).unwrap();
    }
    std::fs::write(home.join(".ssh/id_test"), "PRIVATE KEY").unwrap();
    std::fs::write(home.join(".cargo/tool.txt"), "a toolchain file").unwrap();
    std::fs::write(proj.join("notes.txt"), "project notes").unwrap();
    let canon = |p: PathBuf| std::fs::canonicalize(&p).unwrap_or(p);
    Fixture {
      home: canon(home),
      proj: canon(proj),
      data: canon(data),
      base: canon(base),
    }
  }

  /// A fresh log file for a server's messages, in a folder the servers
  /// may write (`write` of their settings).
  fn log(&self, name: &str) -> PathBuf {
    let p = self.base.join("logs").join(format!("{name}.log"));
    let _ = std::fs::remove_file(&p);
    p
  }
}

impl Drop for Fixture {
  fn drop(&mut self) {
    // CHOOK_MCP_KEEP=1 keeps the folders (and the logs) to look at.
    if std::env::var_os("CHOOK_MCP_KEEP").is_none() {
      let _ = std::fs::remove_dir_all(&self.base);
    }
  }
}

mod server {
  //! The test server: tools `echo` (read-only), `slow` (honours
  //! cancellation), `image`, `read_path` (for the fence), `crash`, a
  //! resource and a prompt. Roles: `modern`, `legacy` (refuses requests
  //! before `initialize`, like the TypeScript SDK), `legacy-silent`
  //! (ignores them, like the Python SDK).

  use super::*;

  pub fn tools() -> Value {
    json!([
      {"name": "echo", "description": "Says the text again.",
       "inputSchema": {"$schema": "http://json-schema.org/draft-07/schema#",
         "type": "object",
         "properties": {"text": {"type": ["string", "null"]}},
         "required": ["text"]},
       "annotations": {"readOnlyHint": true}},
      {"name": "slow", "description": "Waits.",
       "inputSchema": {"type": "object",
         "properties": {"seconds": {"type": "number"}}}},
      {"name": "image", "description": "A small picture.",
       "inputSchema": {"type": "object"}},
      {"name": "read_path", "description": "Reads a file.",
       "inputSchema": {"type": "object",
         "properties": {"path": {"type": "string"}}},
       "annotations": {"readOnlyHint": true}},
      {"name": "crash", "description": "Ends the server.",
       "inputSchema": {"type": "object"}},
      {"name": "tenant.query", "description": "With a header parameter.",
       "inputSchema": {"type": "object", "properties": {
         "tenant": {"type": "string", "x-mcp-header": "Tenant"}}}}
    ])
  }

  fn png() -> String {
    let img = image::RgbImage::from_pixel(2, 2, image::Rgb([10, 200, 10]));
    let mut bytes = Vec::new();
    img
      .write_to(
        &mut std::io::Cursor::new(&mut bytes),
        image::ImageFormat::Png,
      )
      .unwrap();
    chook_core::attach::encode_base64(&bytes)
  }

  fn result(id: &Value, r: Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": r})
  }

  fn error(id: &Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
  }

  fn text(t: &str) -> Value {
    json!({"content": [{"type": "text", "text": t}]})
  }

  /// The answer to one request (`None` for `slow`, which answers later,
  /// and for notifications). `modern` adds `resultType`.
  pub fn answer(m: &Value, modern: bool) -> Option<Value> {
    let id = m.get("id")?;
    let method = m["method"].as_str()?;
    let args = &m["params"]["arguments"];
    let mut r = match method {
      "server/discover" => json!({"supportedVersions": ["2026-07-28"],
        "capabilities": {"tools": {}, "resources": {}, "prompts": {}},
        "_meta": {"io.modelcontextprotocol/serverInfo":
          {"name": "chook-test", "version": "1.0"}},
        "instructions": "The test server."}),
      "initialize" => json!({"protocolVersion": "2025-06-18",
        "capabilities": {"tools": {"listChanged": true}, "resources": {},
          "prompts": {}},
        "serverInfo": {"name": "chook-test-legacy", "version": "0.9"}}),
      "tools/list" => json!({"tools": tools()}),
      "resources/list" => json!({"resources": [
        {"uri": "test://readme", "name": "readme", "mimeType": "text/plain"}]}),
      "resources/read" => json!({"contents": [{"uri": m["params"]["uri"],
        "mimeType": "text/plain", "text": "the readme"}]}),
      "prompts/list" => json!({"prompts": [{"name": "review",
        "description": "Review a file",
        "arguments": [{"name": "file", "required": true}]}]}),
      "prompts/get" => json!({"messages": [{"role": "user", "content":
        {"type": "text", "text": format!("Please review {}.",
          m["params"]["arguments"]["file"].as_str().unwrap_or("?"))}}]}),
      "tools/call" => match m["params"]["name"].as_str().unwrap_or("") {
        "echo" => {
          text(&format!("echo: {}", args["text"].as_str().unwrap_or("")))
        }
        "image" => json!({"content": [{"type": "text", "text": "a picture"},
          {"type": "image", "data": png(), "mimeType": "image/png"}]}),
        "read_path" => {
          let p = args["path"].as_str().unwrap_or("");
          match std::fs::read_to_string(p) {
            Ok(t) => text(&format!("read: {t}")),
            Err(e) => json!({"isError": true, "content":
              [{"type": "text", "text": format!("cannot read: {e}")}]}),
          }
        }
        "crash" => std::process::exit(3),
        "slow" => return None,
        "tenant.query" => text("tenant ok"),
        other => {
          return Some(error(id, -32602, &format!("Unknown tool: {other}")));
        }
      },
      "ping" => json!({}),
      _ => return Some(error(id, -32601, "Method not found")),
    };
    if modern && let Some(o) = r.as_object_mut() {
      o.insert("resultType".into(), json!("complete"));
    }
    Some(result(id, r))
  }

  /// The stdio server.
  pub fn stdio(role: &str) {
    let log = std::env::var_os(LOG_ENV).map(PathBuf::from);
    let out = Arc::new(Mutex::new(std::io::stdout()));
    let send = {
      let out = Arc::clone(&out);
      move |v: &Value| {
        let mut o = out.lock().unwrap();
        let _ = writeln!(o, "{v}");
        let _ = o.flush();
      }
    };
    let cancelled: Arc<Mutex<HashSet<String>>> = Arc::default();
    let mut initialized = false;
    eprintln!("test server ({role}) up");
    for line in std::io::stdin().lock().lines() {
      let Ok(line) = line else { break };
      // A project's server cannot write there (its fence): no log then.
      if let Some(p) = &log
        && let Ok(mut f) = std::fs::OpenOptions::new()
          .create(true)
          .append(true)
          .open(p)
      {
        let _ = writeln!(f, "{line}");
      }
      let Ok(m) = serde_json::from_str::<Value>(&line) else {
        continue;
      };
      let method = m["method"].as_str().unwrap_or("");
      if method == "notifications/cancelled" {
        cancelled
          .lock()
          .unwrap()
          .insert(m["params"]["requestId"].to_string());
        continue;
      }
      let modern = role == "modern";
      if !modern && method == "initialize" {
        initialized = true;
      } else if !modern && !initialized && m.get("id").is_some() {
        if role == "legacy" {
          send(&error(&m["id"], -32600, "Server not initialized"));
        }
        continue;
      }
      if modern
        && m.get("id").is_some()
        && m["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"]
          != "2026-07-28"
      {
        send(&error(&m["id"], -32602, "missing _meta"));
        continue;
      }
      if method == "tools/call" && m["params"]["name"] == "slow" {
        let secs = m["params"]["arguments"]["seconds"].as_f64().unwrap_or(5.0);
        let id = m["id"].clone();
        let send = send.clone();
        let cancelled = Arc::clone(&cancelled);
        std::thread::spawn(move || {
          let end = Instant::now() + Duration::from_secs_f64(secs);
          while Instant::now() < end {
            if cancelled.lock().unwrap().contains(&id.to_string()) {
              return;
            }
            std::thread::sleep(Duration::from_millis(20));
          }
          let mut r = text("done waiting");
          if modern {
            r["resultType"] = json!("complete");
          }
          send(&result(&id, r));
        });
        continue;
      }
      if let Some(a) = answer(&m, modern) {
        send(&a);
      }
    }
  }
}

mod http_server {
  //! A Streamable HTTP server on a port of this process: modern (checks
  //! the version header, answers `tools/call` as an event stream) or
  //! legacy (sessions, refuses `server/discover` with a plain 400).

  use super::*;

  pub struct Seen {
    pub headers: Vec<BTreeMap<String, String>>,
  }

  pub fn start(modern: bool) -> (String, Arc<Mutex<Seen>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Seen {
      headers: Vec::new(),
    }));
    let s = Arc::clone(&seen);
    std::thread::spawn(move || {
      for conn in listener.incoming().flatten() {
        let s = Arc::clone(&s);
        std::thread::spawn(move || serve(conn, modern, &s));
      }
    });
    (url, seen)
  }

  fn serve(conn: std::net::TcpStream, modern: bool, seen: &Mutex<Seen>) {
    let mut reader = BufReader::new(conn.try_clone().unwrap());
    let mut out = conn;
    loop {
      let mut line = String::new();
      if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
      }
      let method = line.split_whitespace().next().unwrap_or("").to_string();
      let mut headers = BTreeMap::new();
      loop {
        let mut h = String::new();
        reader.read_line(&mut h).unwrap();
        let h = h.trim_end();
        if h.is_empty() {
          break;
        }
        if let Some((k, v)) = h.split_once(':') {
          headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
      }
      let len: usize = headers
        .get("content-length")
        .and_then(|l| l.parse().ok())
        .unwrap_or(0);
      let mut body = vec![0u8; len];
      reader.read_exact(&mut body).unwrap();
      seen.lock().unwrap().headers.push(headers.clone());
      let reply = |out: &mut std::net::TcpStream,
                   status: &str,
                   kind: &str,
                   extra: &str,
                   body: &str| {
        let _ = write!(
          out,
          "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: \
           {}\r\n{extra}\r\n{body}",
          body.len()
        );
        let _ = out.flush();
      };
      if method == "DELETE" {
        reply(&mut out, "200 OK", "text/plain", "", "");
        continue;
      }
      let Ok(m) = serde_json::from_slice::<Value>(&body) else {
        reply(&mut out, "400 Bad Request", "text/plain", "", "bad json");
        continue;
      };
      let rpc = m["method"].as_str().unwrap_or("");
      if m.get("id").is_none() {
        reply(&mut out, "202 Accepted", "text/plain", "", "");
        continue;
      }
      if modern {
        let version = headers.get("mcp-protocol-version");
        let meta =
          &m["params"]["_meta"]["io.modelcontextprotocol/protocolVersion"];
        if version.map(String::as_str) != meta.as_str()
          || headers.get("mcp-method").map(String::as_str) != Some(rpc)
        {
          let e = json!({"jsonrpc": "2.0", "id": m["id"], "error":
            {"code": -32020, "message": "Header mismatch"}});
          reply(
            &mut out,
            "400 Bad Request",
            "application/json",
            "",
            &e.to_string(),
          );
          continue;
        }
        let Some(a) = server::answer(&m, true) else {
          continue;
        };
        if rpc == "tools/call" {
          let progress = json!({"jsonrpc": "2.0", "method":
            "notifications/progress", "params": {"progress": 1}});
          let sse = format!(
            "event: message\ndata: {progress}\n\n: ping\n\ndata: {a}\n\n"
          );
          reply(&mut out, "200 OK", "text/event-stream", "", &sse);
        } else {
          reply(&mut out, "200 OK", "application/json", "", &a.to_string());
        }
      } else {
        if rpc == "initialize" {
          let a = server::answer(&m, false).unwrap();
          reply(
            &mut out,
            "200 OK",
            "application/json",
            "Mcp-Session-Id: s-123\r\n",
            &a.to_string(),
          );
          continue;
        }
        if headers.get("mcp-session-id").map(String::as_str) != Some("s-123") {
          reply(
            &mut out,
            "400 Bad Request",
            "text/plain",
            "",
            "Bad Request: no session",
          );
          continue;
        }
        match server::answer(&m, false) {
          Some(a) => {
            reply(&mut out, "200 OK", "application/json", "", &a.to_string())
          }
          None => reply(&mut out, "200 OK", "application/json", "", "{}"),
        }
      }
    }
  }
}

mod tests {
  use super::*;
  use chook_core::events::{Interrupt, SharedSink};
  use chook_core::mcp::config::{self, McpConfig};
  use chook_core::mcp::{Mcp, Plan};
  use chook_protocol::{Event, McpState};

  /// A runtime like the engine's.
  fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_multi_thread()
      .worker_threads(2)
      .enable_all()
      .build()
      .unwrap()
  }

  fn exe() -> String {
    std::env::current_exe().unwrap().display().to_string()
  }

  /// A user config with one stdio server of this binary in `role`.
  fn stdio_config(name: &str, role: &str, log: &Path, extra: &str) -> String {
    format!(
      "[servers.{name}]\ncommand = {:?}\nenv = {{ {ROLE_ENV} = {role:?}, \
       {LOG_ENV} = {:?} }}\nwrite = [{:?}]\n{extra}\n",
      exe(),
      log.display().to_string(),
      log.parent().unwrap().display().to_string()
    )
  }

  struct Session {
    mcp: Arc<Mcp>,
    events: Arc<Mutex<Vec<Event>>>,
    _rt: tokio::runtime::Runtime,
  }

  fn session(
    fx: &Fixture,
    cfg: &str,
    project: bool,
  ) -> Result<Session, String> {
    let cfg: McpConfig = toml::from_str(cfg).map_err(|e| e.to_string())?;
    config::validate(&cfg).map_err(|e| format!("{e:#}"))?;
    let defs = config::load(Some(&cfg), &fx.proj, project);
    let mcp = Arc::new(Mcp::new(defs, &fx.proj, Some(&fx.data)));
    let rt = runtime();
    let events: Arc<Mutex<Vec<Event>>> = Arc::default();
    let sink = SharedSink::default();
    let log = Arc::clone(&events);
    sink.set(Arc::new(move |e| log.lock().unwrap().push(e)));
    let setup = mcp.host_setup(vec![fx.data.clone()]);
    {
      let _guard = rt.enter();
      mcp.connect(Plan::InProcess(setup), sink);
    }
    Ok(Session {
      mcp,
      events,
      _rt: rt,
    })
  }

  impl Drop for Session {
    fn drop(&mut self) {
      self.mcp.shutdown();
      std::thread::sleep(Duration::from_millis(100));
    }
  }

  fn info(s: &Session, name: &str) -> chook_protocol::McpServerInfo {
    s.mcp
      .list()
      .servers
      .into_iter()
      .find(|i| i.name == name)
      .expect("listed")
  }

  fn ready(s: &Session, name: &str) -> Result<(), String> {
    let left = s.mcp.wait_ready(Some(Duration::from_secs(30)), None);
    let i = info(s, name);
    ensure!(
      left.is_empty() && i.state == McpState::Ready,
      "{name} is {:?}: {:?}",
      i.state,
      i.detail
    );
    Ok(())
  }

  fn call(
    s: &Session,
    model_name: &str,
    args: Value,
  ) -> chook_core::mcp::Called {
    let (server, tool) = s.mcp.lookup(model_name).expect("a tool");
    s.mcp.call_tool(&server, &tool, args, None)
  }

  /// The tools, a call with text, one with an image, a resource and a
  /// prompt, over one transport.
  fn exercise(s: &Session, name: &str) -> Result<(), String> {
    let i = info(s, name);
    let tools: Vec<&str> =
      i.tools.iter().map(|t| t.model_name.as_str()).collect();
    ensure!(
      tools.contains(&format!("mcp__{name}__echo").as_str())
        && tools.contains(&format!("mcp__{name}__tenant_query").as_str()),
      "tools {tools:?}"
    );
    ensure!(
      i.tools.iter().find(|t| t.name == "echo").unwrap().read_only,
      "echo is read-only"
    );
    ensure!(i.resources == 1 && i.prompts.len() == 1, "{i:?}");
    let defs = s.mcp.definitions(&|_, _| true);
    for d in &defs {
      chook_core::mcp::schema::check_portable(&d["function"]["parameters"])
        .map_err(|e| format!("{}: {e}", d["function"]["name"]))?;
    }
    let echo = call(s, &format!("mcp__{name}__echo"), json!({"text": "hi"}));
    ensure!(
      !echo.failed && echo.output.text == "echo: hi",
      "echo: {:?}",
      echo.output.text
    );
    let img = call(s, &format!("mcp__{name}__image"), json!({}));
    ensure!(
      img.output.attachments.len() == 1 && img.output.text.contains("attached"),
      "image: {}",
      img.output.text
    );
    let t = call(
      s,
      &format!("mcp__{name}__tenant_query"),
      json!({"tenant": "ä b"}),
    );
    ensure!(t.output.text == "tenant ok", "tenant: {}", t.output.text);
    let srv = s.mcp.ready(name).unwrap();
    let r = s.mcp.read_resource(&srv, "test://readme", None);
    ensure!(
      r.output.text.contains("the readme"),
      "resource: {}",
      r.output.text
    );
    let list = s.mcp.list_resources(None)?;
    ensure!(list.contains("test://readme"), "{list}");
    let mut args = BTreeMap::new();
    args.insert("file".to_string(), "a.rs".to_string());
    let p = s.mcp.prompt(name, "review", &args)?;
    ensure!(p == "Please review a.rs.", "prompt: {p}");
    Ok(())
  }

  pub fn stdio_modern(fx: &Fixture) -> Result<(), String> {
    let log = fx.log("modern");
    let s = session(fx, &stdio_config("t", "modern", &log, ""), false)?;
    ready(&s, "t")?;
    let i = info(&s, "t");
    ensure!(
      i.protocol.as_deref() == Some("2026-07-28"),
      "{:?}",
      i.protocol
    );
    ensure!(
      i.detail.as_deref() == Some("chook-test 1.0"),
      "{:?}",
      i.detail
    );
    exercise(&s, "t")?;
    ensure!(
      s.mcp
        .instructions_prompt()
        .is_some_and(|p| p.contains("The test server")),
      "instructions"
    );
    // The server got _meta on every request and no initialize.
    let sent = std::fs::read_to_string(&log).map_err(|e| e.to_string())?;
    ensure!(!sent.contains("\"initialize\""), "{sent}");
    ensure!(
      sent.contains("\"io.modelcontextprotocol/clientInfo\""),
      "{sent}"
    );
    ensure!(
      s.events.lock().unwrap().iter().any(
        |e| matches!(e, Event::McpServer(i) if i.state == McpState::Ready)
      ),
      "an mcp_server event"
    );
    Ok(())
  }

  pub fn stdio_legacy(fx: &Fixture) -> Result<(), String> {
    let log = fx.log("legacy");
    let s = session(fx, &stdio_config("old", "legacy", &log, ""), false)?;
    ready(&s, "old")?;
    let i = info(&s, "old");
    ensure!(
      i.protocol.as_deref() == Some("2025-06-18"),
      "{:?}",
      i.protocol
    );
    exercise(&s, "old")?;
    let sent = std::fs::read_to_string(&log).map_err(|e| e.to_string())?;
    let first = sent.lines().next().unwrap_or("");
    ensure!(first.contains("server/discover"), "probe first: {first}");
    ensure!(sent.contains("notifications/initialized"), "{sent}");
    drop(s);
    // The era is kept: the next start of the same definition skips the
    // probe.
    let _ = std::fs::remove_file(&log);
    let s = session(fx, &stdio_config("old", "legacy", &log, ""), false)?;
    ready(&s, "old")?;
    let sent = std::fs::read_to_string(&log).map_err(|e| e.to_string())?;
    ensure!(
      sent.lines().next().unwrap_or("").contains("\"initialize\""),
      "no probe the second time: {sent}"
    );
    Ok(())
  }

  pub fn stdio_legacy_silent(fx: &Fixture) -> Result<(), String> {
    let log = fx.log("silent");
    let s = session(fx, &stdio_config("py", "legacy-silent", &log, ""), false)?;
    ready(&s, "py")?;
    ensure!(
      info(&s, "py").protocol.as_deref() == Some("2025-06-18"),
      "legacy after the probe timed out"
    );
    let echo = call(&s, "mcp__py__echo", json!({"text": "x"}));
    ensure!(echo.output.text == "echo: x", "{}", echo.output.text);
    Ok(())
  }

  pub fn http_modern(fx: &Fixture) -> Result<(), String> {
    let (url, seen) = http_server::start(true);
    let s = session(fx, &format!("[servers.web]\nurl = {url:?}\n"), false)?;
    ready(&s, "web")?;
    ensure!(
      info(&s, "web").protocol.as_deref() == Some("2026-07-28"),
      "modern over HTTP"
    );
    exercise(&s, "web")?;
    let seen = seen.lock().unwrap();
    let call = seen
      .headers
      .iter()
      .find(|h| {
        h.get("mcp-method").map(String::as_str) == Some("tools/call")
          && h.get("mcp-name").map(String::as_str) == Some("tenant.query")
      })
      .ok_or("no tools/call of tenant.query")?;
    ensure!(
      call.get("mcp-param-tenant").map(String::as_str)
        == Some("=?base64?w6QgYg==?="),
      "the x-mcp-header parameter: {call:?}"
    );
    Ok(())
  }

  pub fn http_legacy(fx: &Fixture) -> Result<(), String> {
    let (url, seen) = http_server::start(false);
    let s = session(fx, &format!("[servers.oldweb]\nurl = {url:?}\n"), false)?;
    ready(&s, "oldweb")?;
    ensure!(
      info(&s, "oldweb").protocol.as_deref() == Some("2025-06-18"),
      "legacy over HTTP: {:?}",
      info(&s, "oldweb")
    );
    exercise(&s, "oldweb")?;
    let seen = seen.lock().unwrap();
    ensure!(
      seen
        .headers
        .iter()
        .any(|h| h.get("mcp-protocol-version").map(String::as_str)
          == Some("2025-06-18")),
      "the version header after initialize"
    );
    Ok(())
  }

  pub fn cancel_and_timeout(fx: &Fixture) -> Result<(), String> {
    let log = fx.log("cancel");
    let s =
      session(fx, &stdio_config("c", "modern", &log, "timeout = 1"), false)?;
    ready(&s, "c")?;
    let (server, tool) = s.mcp.lookup("mcp__c__slow").unwrap();
    // Esc: the interrupt.
    let interrupt = Arc::new(Interrupt::default());
    let fire = Arc::clone(&interrupt);
    std::thread::spawn(move || {
      std::thread::sleep(Duration::from_millis(300));
      fire.fire();
    });
    let started = Instant::now();
    let r =
      s.mcp
        .call_tool(&server, &tool, json!({"seconds": 5}), Some(&interrupt));
    ensure!(
      r.cancelled && started.elapsed() < Duration::from_secs(2),
      "{r:?}"
    );
    // The timeout of 1 second.
    let r = s.mcp.call_tool(&server, &tool, json!({"seconds": 5}), None);
    ensure!(
      r.failed && r.output.text.contains("within 1 seconds"),
      "{}",
      r.output.text
    );
    std::thread::sleep(Duration::from_millis(100));
    let sent = std::fs::read_to_string(&log).map_err(|e| e.to_string())?;
    let cancels = sent.matches("notifications/cancelled").count();
    ensure!(cancels == 2, "two cancellations sent: {sent}");
    ensure!(
      sent.contains("the user stopped it") && sent.contains("timed out"),
      "{sent}"
    );
    // Still usable.
    let echo = call(&s, "mcp__c__echo", json!({"text": "still"}));
    ensure!(echo.output.text == "echo: still", "{}", echo.output.text);
    Ok(())
  }

  pub fn crash_and_restart(fx: &Fixture) -> Result<(), String> {
    let log = fx.log("crash");
    let s = session(fx, &stdio_config("x", "modern", &log, ""), false)?;
    ready(&s, "x")?;
    let r = call(&s, "mcp__x__crash", json!({}));
    ensure!(
      r.failed && r.output.text.contains("exit code 3"),
      "{}\n{}",
      r.output.text,
      std::fs::read_to_string(fx.data.join("mcp/mcp.log")).unwrap_or_default()
    );
    // It comes back by itself.
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
      std::thread::sleep(Duration::from_millis(100));
      if info(&s, "x").state == McpState::Ready
        && s.mcp.lookup("mcp__x__echo").is_some()
      {
        break;
      }
      ensure!(
        Instant::now() < deadline,
        "not restarted: {:?}",
        info(&s, "x")
      );
    }
    let echo = call(&s, "mcp__x__echo", json!({"text": "back"}));
    ensure!(echo.output.text == "echo: back", "{}", echo.output.text);
    ensure!(
      s.events.lock().unwrap().iter().any(|e| matches!(e,
        Event::Notice { text, .. } if text.contains("starting it again"))),
      "a notice about the restart"
    );
    let mcp_log = std::fs::read_to_string(fx.data.join("mcp/mcp.log"))
      .map_err(|e| e.to_string())?;
    ensure!(mcp_log.contains("x: ended with exit code 3"), "the log");
    ensure!(
      mcp_log.contains("stderr: test server (modern) up"),
      "stderr in the log"
    );
    Ok(())
  }

  pub fn project_approval(fx: &Fixture) -> Result<(), String> {
    let log = fx.log("project");
    let mcp_json = |args: &[&str]| {
      json!({"mcpServers": {"proj": {
        "command": exe(), "args": args,
        "env": {ROLE_ENV: "modern", LOG_ENV: log.display().to_string()}
      }}})
      .to_string()
    };
    std::fs::write(fx.proj.join(".mcp.json"), mcp_json(&[])).unwrap();
    let s = session(fx, "", true)?;
    std::thread::sleep(Duration::from_millis(500));
    let i = info(&s, "proj");
    ensure!(i.state == McpState::NeedsApproval && !i.approved, "{i:?}");
    ensure!(
      i.approval.as_deref().is_some_and(|a| a.contains(&exe())),
      "the approval shows the command: {:?}",
      i.approval
    );
    let started = || {
      std::fs::read_to_string(fx.data.join("mcp/mcp.log"))
        .unwrap_or_default()
        .matches("proj: start:")
        .count()
    };
    ensure!(
      started() == 0,
      "the project's server ran before the approval"
    );
    ensure!(s.mcp.definitions(&|_, _| true).is_empty(), "no tools yet");
    s.mcp.approve("proj")?;
    ready(&s, "proj")?;
    ensure!(started() == 1, "it runs after the approval");
    // Project servers' read-only marks are not believed.
    ensure!(
      !info(&s, "proj").tools.iter().any(|t| t.read_only),
      "annotations of a project server count for nothing"
    );
    drop(s);
    // Approved: the next session starts it at once.
    let s = session(fx, "", true)?;
    ready(&s, "proj")?;
    drop(s);
    // A changed definition asks again.
    std::fs::write(fx.proj.join(".mcp.json"), mcp_json(&["--changed"]))
      .unwrap();
    let s = session(fx, "", true)?;
    std::thread::sleep(Duration::from_millis(300));
    ensure!(
      info(&s, "proj").state == McpState::NeedsApproval,
      "a changed .mcp.json needs approval again"
    );
    // Switched off: stays off in the next session too.
    s.mcp.approve("proj")?;
    ready(&s, "proj")?;
    s.mcp.set_enabled("proj", false)?;
    ensure!(info(&s, "proj").state == McpState::Off, "off");
    drop(s);
    let s = session(fx, "", true)?;
    ensure!(info(&s, "proj").state == McpState::Off, "still off");
    s.mcp.set_enabled("proj", true)?;
    ready(&s, "proj")?;
    drop(s);
    let _ = std::fs::remove_file(fx.proj.join(".mcp.json"));
    Ok(())
  }

  pub fn agent_permissions(fx: &Fixture) -> Result<(), String> {
    use chook_core::agent::{Agent, Answer, Lock};
    use chook_core::client::ToolCall;
    use chook_core::helpers::Unavailable;
    use chook_core::sandbox::{Access, Sandbox};
    use chook_protocol::Decision;
    let log = fx.log("agent");
    let user = format!(
      "[permissions]\ndeny = [\"mcp:a:crash\"]\n[mcp]\n{}",
      stdio_config("a", "modern", &log, "")
        .replace("[servers.", "[mcp.servers.")
    );
    let file = chook_core::config::parse_file_config(&user)
      .map_err(|e| format!("{e:#}"))?;
    let settings = chook_core::settings::resolve(
      &file,
      None,
      &fx.proj,
      &chook_core::settings::Flags::default(),
    )
    .map_err(|e| format!("{e:#}"))?;
    let audit = fx.data.join("audit.log");
    let sandbox = Sandbox::new(&fx.proj, Access::ReadWrite)
      .map_err(|e| e.to_string())?
      .with_audit_log(chook_core::audit::AuditLog::new(&audit));
    let mcp = chook_core::mcp::session(
      file.mcp.as_ref(),
      &fx.proj,
      Some(&fx.data),
      false,
    )
    .ok_or("no servers")?;
    let setup = mcp.host_setup(Vec::new());
    let mut agent = Agent::new(
      sandbox,
      &settings,
      Lock::Skipped("a test".into()),
      Err(Unavailable("not here".into())),
      None,
    )
    .with_mcp(mcp, Plan::InProcess(setup));
    let asked: Arc<Mutex<Vec<chook_protocol::ApprovalRequest>>> =
      Arc::default();
    let answers: Arc<Mutex<Vec<Decision>>> = Arc::default();
    let (a, q) = (Arc::clone(&asked), Arc::clone(&answers));
    let approver = Arc::new(move |r: chook_protocol::ApprovalRequest| {
      a.lock().unwrap().push(r);
      Answer::new(q.lock().unwrap().pop().unwrap_or(Decision::No))
    });
    let rt = runtime();
    let _guard = rt.enter();
    agent.connect(
      SharedSink::default(),
      approver,
      Arc::new(Interrupt::default()),
    );
    let mcp = agent.mcp.clone().unwrap();
    let left = mcp.wait_ready(Some(Duration::from_secs(30)), None);
    ensure!(left.is_empty(), "not ready: {left:?}");
    let tools = agent.tools().unwrap();
    let names: Vec<&str> = tools
      .as_array()
      .unwrap()
      .iter()
      .filter_map(|t| t["function"]["name"].as_str())
      .collect();
    ensure!(names.contains(&"mcp__a__echo"), "{names:?}");
    ensure!(
      !names.contains(&"mcp__a__crash"),
      "a denied tool is not offered"
    );
    ensure!(names.contains(&"mcp_read_resource"), "{names:?}");
    let tc = |name: &str, args: &str| ToolCall {
      id: format!("c-{name}"),
      name: name.to_string(),
      arguments: args.to_string(),
    };
    let run = |agent: &mut Agent, call: ToolCall| {
      tokio::task::block_in_place(|| agent.run_calls(&[call]))
    };
    // auto-edit: the read-only echo runs without asking.
    let ran = run(&mut agent, tc("mcp__a__echo", r#"{"text":"free"}"#));
    ensure!(ran.results[0].1 == "echo: free", "{:?}", ran.results);
    ensure!(asked.lock().unwrap().is_empty(), "echo asked");
    // The others ask; a no is the model's answer.
    let ran = run(&mut agent, tc("mcp__a__image", "{}"));
    ensure!(ran.results[0].1.contains("declined"), "{:?}", ran.results);
    {
      let a = asked.lock().unwrap();
      ensure!(a.len() == 1 && a[0].class == "mcp", "{a:?}");
      ensure!(
        a[0].session_rule.as_deref() == Some("allow mcp:a:image"),
        "{:?}",
        a[0].session_rule
      );
    }
    // A yes for the session: the next call runs without asking, with
    // its picture.
    answers.lock().unwrap().push(Decision::Session);
    let ran = run(&mut agent, tc("mcp__a__image", "{}"));
    ensure!(ran.attachments.len() == 1, "the image goes with the result");
    let ran = run(&mut agent, tc("mcp__a__image", "{}"));
    ensure!(asked.lock().unwrap().len() == 2, "asked only once more");
    ensure!(ran.results[0].1.contains("a picture"), "{:?}", ran.results);
    // A denied tool is refused even if the model calls it.
    let ran = run(&mut agent, tc("mcp__a__crash", "{}"));
    ensure!(
      ran.results[0].1.starts_with("Not allowed"),
      "{:?}",
      ran.results
    );
    ensure!(info_state(&mcp, "a") == McpState::Ready, "not crashed");
    // Plan mode: only read-only tools, and those ask.
    agent.set_mode(chook_core::permissions::Mode::Plan);
    let tools = agent.tools().unwrap();
    let names: Vec<&str> = tools
      .as_array()
      .unwrap()
      .iter()
      .filter_map(|t| t["function"]["name"].as_str())
      .collect();
    ensure!(
      names.contains(&"mcp__a__echo") && !names.contains(&"mcp__a__slow"),
      "{names:?}"
    );
    let before = asked.lock().unwrap().len();
    answers.lock().unwrap().push(Decision::Yes);
    let ran = run(&mut agent, tc("mcp__a__echo", r#"{"text":"plan"}"#));
    ensure!(ran.results[0].1 == "echo: plan", "{:?}", ran.results);
    ensure!(asked.lock().unwrap().len() == before + 1, "plan asks");
    // Every call is in the audit log, with its decision.
    let text = std::fs::read_to_string(&audit).map_err(|e| e.to_string())?;
    let lines: Vec<Value> = text
      .lines()
      .filter_map(|l| serde_json::from_str(l).ok())
      .collect();
    ensure!(lines.len() == 6, "audit lines: {text}");
    ensure!(
      lines.iter().any(|l| l["tool"] == "mcp__a__crash"
        && l["outcome"] == "denied"
        && l["rule"] == "deny mcp:a:crash"),
      "{text}"
    );
    ensure!(
      lines
        .iter()
        .any(|l| l["paths"][0] == "a:echo" && l["decision"] == "allow"),
      "{text}"
    );
    mcp.shutdown();
    Ok(())
  }

  fn info_state(mcp: &Mcp, name: &str) -> McpState {
    mcp
      .list()
      .servers
      .into_iter()
      .find(|i| i.name == name)
      .unwrap()
      .state
  }

  pub fn confinement(fx: &Fixture) -> Result<(), String> {
    if !cfg!(target_os = "linux")
      || chook_core::lockdown::kernel_abi().is_none()
    {
      println!("mcp confinement: skipped (no Landlock here)");
      return Ok(());
    }
    let read = |s: &Session, server: &str, path: &Path| {
      call(
        s,
        &format!("mcp__{server}__read_path"),
        json!({"path": path.display().to_string()}),
      )
      .output
      .text
    };
    let key = fx.home.join(".ssh/id_test");
    let notes = fx.proj.join("notes.txt");
    let tool = fx.home.join(".cargo/tool.txt");
    let unconfined = std::env::var_os("CHOOK_TEST_UNCONFINED").is_some();
    let extra = if unconfined { "sandbox = false" } else { "" };
    let log = fx.log("fence");
    let s = session(fx, &stdio_config("f", "modern", &log, extra), false)?;
    ready(&s, "f")?;
    let conf = info(&s, "f").confinement.unwrap_or_default();
    println!("mcp confinement: {conf}");
    let got_key = read(&s, "f", &key);
    let got_notes = read(&s, "f", &notes);
    let got_tool = read(&s, "f", &tool);
    let got_data = read(&s, "f", &fx.data.join("mcp/state.json"));
    ensure!(
      got_key.contains("cannot read") && !got_key.contains("PRIVATE"),
      "the server read ~/.ssh/id_test: {got_key}"
    );
    ensure!(
      got_notes.contains("cannot read"),
      "the project without project = \"read\": {got_notes}"
    );
    ensure!(got_data.contains("cannot read"), "chook's data: {got_data}");
    ensure!(
      got_tool.contains("a toolchain file"),
      "a toolchain: {got_tool}"
    );
    drop(s);
    let s = session(
      fx,
      &stdio_config("g", "modern", &fx.log("fence2"), "project = \"read\""),
      false,
    )?;
    ready(&s, "g")?;
    let got_notes = read(&s, "g", &notes);
    ensure!(
      got_notes.contains("project notes"),
      "project = \"read\": {got_notes}"
    );
    let got_key = read(&s, "g", &key);
    ensure!(!got_key.contains("PRIVATE"), "{got_key}");
    Ok(())
  }

  /// With `CHOOK_TEST_CHOOK_EXE` naming a chook binary: `chook serve
  /// --stdio` starts this binary's server through its host (outside the
  /// sandbox: on Linux before the Landlock lock, on Windows handed into
  /// the AppContainer) and lists it ready.
  pub fn serve_host(fx: &Fixture) -> Result<(), String> {
    use std::process::{Command, Stdio};
    let Some(chook) = std::env::var_os("CHOOK_TEST_CHOOK_EXE") else {
      println!("mcp serve_host: skipped (set CHOOK_TEST_CHOOK_EXE)");
      return Ok(());
    };
    let log = fx.log("serve");
    let config = format!(
      "[mcp]\n{}",
      stdio_config("t", "modern", &log, "")
        .replace("[servers.", "[mcp.servers.")
    );
    let cfg_path = fx.base.join("serve-config.toml");
    std::fs::write(&cfg_path, config).map_err(|e| e.to_string())?;
    let mut child = Command::new(chook)
      // A provider that is never asked (no model list), and not on this
      // computer, which would keep the Windows sandbox off.
      .args([
        "serve",
        "--stdio",
        "--url",
        "http://192.0.2.1:9/v1",
        "-m",
        "m",
      ])
      .current_dir(&fx.proj)
      .env("CHOOK_CONFIG", &cfg_path)
      .env("CHOOK_DATA_DIR", &fx.data)
      // Tests never download the local model.
      .env("CHOOK_NO_MODEL_DOWNLOAD", "1")
      .env("CHOOK_API_KEY", "sk-test")
      .stdin(Stdio::piped())
      .stdout(Stdio::piped())
      .stderr(Stdio::null())
      .spawn()
      .map_err(|e| e.to_string())?;
    let mut stdin = child.stdin.take().unwrap();
    let (tx, rx) = std::sync::mpsc::channel::<Value>();
    let stdout = child.stdout.take().unwrap();
    std::thread::spawn(move || {
      for line in BufReader::new(stdout).lines().map_while(Result::ok) {
        if let Ok(v) = serde_json::from_str(&line)
          && tx.send(v).is_err()
        {
          break;
        }
      }
    });
    let mut call = |id: i64,
                    method: &str,
                    params: Value|
     -> Result<Value, String> {
      let m =
        json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
      writeln!(stdin, "{m}").map_err(|e| e.to_string())?;
      let deadline = Instant::now() + Duration::from_secs(60);
      loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let v = rx
          .recv_timeout(left)
          .map_err(|_| format!("no answer to {method}"))?;
        if v["id"] == id {
          return Ok(v);
        }
      }
    };
    let result = (|| {
      let init = call(
        1,
        "initialize",
        json!({"protocol_version": 1, "list_models": false}),
      )?;
      let lock = init["result"]["sandbox"]["lock"].clone();
      println!("mcp serve_host: engine {lock}");
      let deadline = Instant::now() + Duration::from_secs(60);
      let mut id = 2;
      loop {
        let list = call(id, "mcp/list", json!({}))?;
        id += 1;
        let s = &list["result"]["servers"][0];
        if s["state"] == "ready" {
          println!("mcp serve_host: server {}", s["confinement"]);
          ensure!(s["tools"].as_array().is_some_and(|t| t.len() == 6), "{s}");
          return Ok(());
        }
        ensure!(s["state"] != "failed", "failed: {s}");
        ensure!(Instant::now() < deadline, "not ready: {list}");
        std::thread::sleep(Duration::from_millis(200));
      }
    })();
    let _ = call(99, "shutdown", json!({}));
    let deadline = Instant::now() + Duration::from_secs(15);
    while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
      std::thread::sleep(Duration::from_millis(100));
    }
    if matches!(child.try_wait(), Ok(None)) {
      let _ = child.kill();
    }
    let _ = child.wait();
    result
  }

  /// A stdio server's own temporary folder exists while it runs and is
  /// gone when the session ends; one a killed host left is removed.
  pub fn temp_folders(fx: &Fixture) -> Result<(), String> {
    let tmp = std::env::temp_dir();
    let ours = || -> Vec<PathBuf> {
      let prefix = format!("chook-mcp.{}.", std::process::id());
      std::fs::read_dir(&tmp)
        .map(|l| {
          l.flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
            .map(|e| e.path())
            .collect()
        })
        .unwrap_or_default()
    };
    // No process has this id (it is above the kernel's limit).
    let stale = tmp.join("chook-mcp.4000000000.gone.0");
    if cfg!(target_os = "linux") {
      std::fs::create_dir_all(&stale).map_err(|e| e.to_string())?;
    }
    let before = ours().len();
    let s =
      session(fx, &stdio_config("tf", "modern", &fx.log("tf"), ""), false)?;
    ready(&s, "tf")?;
    ensure!(
      ours().len() == before + 1,
      "no folder of its own: {:?}",
      ours()
    );
    ensure!(!stale.exists(), "the stale folder is still there");
    drop(s);
    ensure!(ours().len() == before, "left behind: {:?}", ours());
    Ok(())
  }
}
