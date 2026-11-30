//! A scripted `chook serve --stdio` for the demo recording.
//!
//! It reads the requests the app writes, as the JSON-RPC text that would
//! go down the pipe, and answers with the lines the real engine sends
//! (docs/protocol.md): responses, events of the turns, a helper agent's
//! events, approvals that wait for the app's answer. Nothing runs and no
//! model is asked; the answers and their timing are written below. Time
//! is the recording's clock, so every recording is the same.
//!
//! Every line is checked against the protocol before the app gets it
//! (see [`checked`] and [`reply`]): an event must parse as an `Event`, a
//! result as the type its method returns, and no field may get lost on
//! the way (a misspelt optional field would otherwise vanish silently).
//! A request the engine has no answer for stops the recording.

use std::collections::{HashMap, HashSet, VecDeque};

use chook_gui::model::Incoming;
use chook_protocol as p;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// The project, as the engine reports it.
pub const ROOT: &str = "~/projects/coop";

const MODEL: &str = "claude-opus";
const HELPER_MODEL: &str = "gemini-flash";
const HELPER: &str = "docs";
const WORKSPACE: &str = "coop-docs";
/// 2026-11-28 10:20 +01:00, the recording's "now" (as in main.rs).
const NOW: i64 = 1_795_857_600;

/// The questions that change files: their index among the messages
/// (what `session/rewind` takes).
const FIX_TURN: u64 = 0;
const CLUCK_TURN: u64 = 24;

/// One thing a script does.
enum Step {
  /// Lets time pass.
  Wait(f64),
  /// Writes a line (a response or an event).
  Send(Value),
  /// Waits until the app answers approval `id`.
  Await(u64),
  /// Sends `approval_resolved` for approval `id`, with the app's answer.
  Resolve(u64),
  /// Starts another script that runs alongside (a helper's work).
  Fork(Vec<Step>),
  /// Updates the engine's own state as the script gets there.
  Set(fn(&mut State)),
  /// Sends the status as it is then.
  Status,
}

/// A script on its way.
struct Script {
  steps: VecDeque<Step>,
  /// When the next step may run.
  at: f64,
}

/// What the status line shows, and what the session did so far.
struct State {
  model: String,
  effort: String,
  mode: String,
  busy: bool,
  helpers: Vec<String>,
  spend: f64,
  cost: f64,
  last: Value,
  helper_state: &'static str,
  /// Questions asked so far, in order: (turn, text).
  questions: Vec<(u64, String)>,
  /// The silly change was taken back.
  undone: bool,
  /// Notes dragged to the global layer.
  global: HashSet<String>,
}

/// The fake engine.
pub struct Engine {
  scripts: Vec<Script>,
  /// Answered approvals: when, and the decision.
  answers: HashMap<u64, (f64, String)>,
  state: State,
  rng: u64,
  /// The project folder it reports.
  root: String,
  /// How long its pauses are, as a share of the scripts' (a second
  /// session in the recording goes faster).
  pace: f64,
}

fn response(id: &Value, result: Value) -> Value {
  json!({"jsonrpc": "2.0", "id": id, "result": result})
}

/// The response to a `method` request, checked against the protocol.
fn reply(method: &str, id: &Value, result: Value) -> Step {
  check_result(method, &result);
  Step::Send(response(id, result))
}

fn event(params: Value) -> Value {
  json!({"jsonrpc": "2.0", "method": "event", "params": params})
}

/// `e` as an event of the helper.
fn helper(e: Value) -> Value {
  event(
    json!({"type": "helper", "name": HELPER, "workspace": WORKSPACE,
               "event": e}),
  )
}

impl Engine {
  /// An engine for the project at `root` (as the user knows the path)
  /// whose pauses take `pace` of the time the scripts say.
  pub fn at(root: &str, pace: f64) -> Engine {
    let mut e = Engine::new();
    e.root = root.to_string();
    e.pace = pace;
    e
  }

  pub fn new() -> Engine {
    Engine {
      scripts: Vec::new(),
      answers: HashMap::new(),
      state: State {
        model: MODEL.into(),
        effort: "high".into(),
        mode: "ask".into(),
        busy: false,
        helpers: Vec::new(),
        spend: 12.48,
        cost: 0.0,
        last: Value::Null,
        helper_state: "running",
        questions: Vec::new(),
        undone: false,
        global: HashSet::new(),
      },
      rng: 7,
      root: ROOT.into(),
      pace: 1.0,
    }
  }

  /// Takes one line the app wrote at time `now`.
  pub fn request(&mut self, line: &str, now: f64) {
    let req: Value = serde_json::from_str(line).expect("a JSON-RPC line");
    let id = req["id"].clone();
    let params = &req["params"];
    let method = req["method"].as_str().unwrap_or_default().to_string();
    let m = method.as_str();
    let steps = match m {
      "initialize" => vec![
        // Long enough to read "Starting chook in ...".
        Step::Wait(0.7),
        reply(m, &id, self.initialized()),
        Step::Send(event(json!({
          "type": "session_started", "resumed": false, "messages": 0,
          "notes": [format!("agent mode · root {} · ask · Landlock \
                             fully enforced (ABI 7)", self.root)]}))),
      ],
      "turn/send" => {
        let text = params["text"].as_str().unwrap_or_default().to_string();
        // The story's order: the fix, the web, the cluck, ...
        let turns = [FIX_TURN, 14, CLUCK_TURN, 30, 36];
        let turn = turns[self.state.questions.len().min(turns.len() - 1)];
        self.state.questions.push((turn, text.clone()));
        let mut steps = vec![
          reply(m, &id, json!({"queued": false})),
          Step::Set(|s| s.busy = true),
          Step::Status,
          Step::Send(event(json!({"type": "user_message", "text": text}))),
        ];
        steps.extend(if text.contains("helper") {
          self.hatch()
        } else if text.contains("fact") {
          self.fact()
        } else if text.contains("cluck") {
          self.cluck()
        } else if text.contains("year") {
          self.web()
        } else {
          self.fix()
        });
        steps
      }
      "approval/answer" | "helpers/approve" => {
        let decision = params["decision"].as_str().unwrap_or("yes");
        let n = params["id"].as_u64().unwrap_or_default();
        self.answers.insert(n, (now, decision.to_string()));
        vec![reply(m, &id, json!({}))]
      }
      "model/list" => vec![
        Step::Wait(0.3),
        reply(m, &id, json!({"models": self.models()})),
      ],
      "memory/list" => vec![Step::Wait(0.15), reply(m, &id, self.memory())],
      "memory/layers" => {
        vec![Step::Wait(0.15), reply(m, &id, self.memory_layers())]
      }
      "memory/get" => {
        let name = params["name"].as_str().unwrap_or_default();
        let name = name.rsplit('/').next().unwrap_or(name);
        vec![Step::Wait(0.1), reply(m, &id, self.memory_details(name))]
      }
      "memory/move" => {
        let names: Vec<String> = params["names"]
          .as_array()
          .into_iter()
          .flatten()
          .filter_map(|n| n.as_str())
          .map(|n| n.rsplit('/').next().unwrap_or(n).to_string())
          .collect();
        self.state.global.extend(names.iter().cloned());
        let done: Vec<Value> = self
          .facts()
          .into_iter()
          .map(|(f, _)| f)
          .filter(|f| names.iter().any(|n| f["name"] == n.as_str()))
          .collect();
        vec![
          Step::Wait(0.2),
          reply(m, &id, json!({"done": done, "failed": []})),
        ]
      }
      "session/checkpoints" => {
        vec![Step::Wait(0.1), reply(m, &id, self.checkpoints())]
      }
      "session/rewind" => self.rewind(&id, params),
      "workspaces/list" => {
        vec![Step::Wait(0.35), reply(m, &id, self.workspace_list())]
      }
      "helpers/list" => {
        vec![reply(
          m,
          &id,
          json!({"helpers": [],
                 "workspaces_dir": "~/.local/share/chook/workspaces"}),
        )]
      }
      "helpers/events" => vec![reply(m, &id, json!({"events": []}))],
      "board/list" => vec![reply(m, &id, json!({"entries": []}))],
      other => panic!("the demo engine has no answer for {other}: {line}"),
    };
    self.scripts.push(Script {
      steps: steps.into(),
      at: now,
    });
  }

  /// The lines due by `now`, in order.
  pub fn poll(&mut self, now: f64) -> Vec<Incoming> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < self.scripts.len() {
      let mut forks = Vec::new();
      loop {
        let script = &mut self.scripts[i];
        if script.at > now {
          break;
        }
        let Some(step) = script.steps.pop_front() else {
          break;
        };
        match step {
          Step::Wait(secs) => script.at += secs * self.pace,
          Step::Send(v) => out.push(checked(v)),
          Step::Await(id) => match self.answers.get(&id) {
            Some((t, _)) => script.at = script.at.max(*t),
            None => {
              script.steps.push_front(Step::Await(id));
              break;
            }
          },
          Step::Resolve(id) => {
            let decision =
              self.answers.get(&id).map_or("yes", |(_, d)| d.as_str());
            out.push(checked(event(json!({"type": "approval_resolved",
              "id": id, "decision": decision}))));
          }
          Step::Fork(steps) => forks.push(Script {
            steps: steps.into(),
            at: script.at,
          }),
          Step::Set(f) => f(&mut self.state),
          Step::Status => {
            // `status_changed` carries the status's fields next to its
            // type.
            let mut e = self.status();
            e["type"] = json!("status_changed");
            out.push(checked(event(e)));
          }
        }
      }
      self.scripts.extend(forks);
      if self.scripts[i].steps.is_empty() {
        self.scripts.remove(i);
      } else {
        i += 1;
      }
    }
    out
  }

  fn initialized(&self) -> Value {
    json!({
      "protocol_version": 1, "server_version": "0.2.0",
      "capabilities": {"approvals": true, "helpers": true,
                       "reasoning": true, "helper_approvals": true},
      "models": self.models(),
      "status": self.status(),
      "sandbox": {"root": self.root, "locked": true,
                  "lock": "Landlock fully enforced (ABI 7)",
                  "network": "network: TCP only to the provider",
                  "helpers": true},
      "fact": "The chicken is the closest living relative of the T. rex. \
               Act accordingly."
    })
  }

  fn models(&self) -> Value {
    let current = |id: &str| self.state.model == id;
    let model = |id: &str, tier: &str, levels: &[&str], price: (f64, f64)| {
      let mut m = json!({"id": id, "tier": tier, "levels": levels,
        "price": {"input": price.0, "output": price.1},
        "current": current(id)});
      if let Some(first) = levels.first() {
        m["start_level"] = json!(first);
      }
      m
    };
    json!([
      model(
        "claude-opus",
        "frontier",
        &["low", "medium", "high", "xhigh", "max"],
        (5.0, 25.0)
      ),
      model(
        "claude-sonnet",
        "standard",
        &["low", "medium", "high"],
        (3.0, 15.0)
      ),
      model("gemini-2.5-flash", "light", &["low", "high"], (0.3, 2.5)),
      model("gemini-2.5-pro", "standard", &["low", "high"], (1.25, 10.0)),
      model(
        "gpt-oss-120b",
        "standard",
        &["low", "medium", "high"],
        (0.15, 0.6)
      ),
      model("llama-4-maverick", "standard", &[], (0.22, 0.85)),
      model("llama-4-scout", "light", &[], (0.11, 0.34)),
      model("mistral-large", "standard", &[], (2.0, 6.0)),
      model("mistral-small", "light", &[], (0.1, 0.3)),
    ])
  }

  fn status(&self) -> Value {
    let s = &self.state;
    let mut v = json!({
      "model": s.model, "effort": s.effort, "provider": "work",
      "mode": s.mode, "tools": true, "busy": s.busy,
      "helpers": s.helpers,
      "budget": {"spend": s.spend, "max": 50.0},
      "session_cost": s.cost,
      "memory": {"enabled": true, "facts": 8, "instructions": []},
      "sandbox": self.sandbox()
    });
    if !s.last.is_null() {
      v["last"] = s.last.clone();
    }
    v
  }

  /// What holds the session in, for the sandbox popover.
  fn sandbox(&self) -> Value {
    json!({
      "locked": true, "lock": "Landlock fully enforced (ABI 7)",
      "network": "network: TCP only to ports 443, 53",
      "folders": [
        {"path": self.root, "writable": true, "kind": "project"},
        {"path": "~/.cargo", "writable": false, "kind": "commands"},
        {"path": "~/.rustup", "writable": false, "kind": "commands"}],
      "commands": {
        "confined": true, "mechanism": "Landlock ABI 7",
        "layers": ["Landlock ABI 7", "seccomp filter", "user namespace"],
        "network": "provider",
        "network_text": "network: TCP only to ports 443, 53",
        "network_commands": ["git clone*", "git fetch*", "git pull*",
                             "git ls-remote*", "git submodule update*"],
        "network_live": true, "protect_git": true, "git_protected": true,
        "timeout_secs": 600, "max_timeout_secs": 3600, "gaps": []}
    })
  }

  /// A pseudo-random number in `0..1`, the same every recording.
  fn random(&mut self) -> f64 {
    self.rng = self
      .rng
      .wrapping_mul(6364136223846793005)
      .wrapping_add(1442695040888963407);
    (self.rng >> 33) as f64 / (1u64 << 31) as f64
  }

  /// `text` streamed as `kind` deltas of a few words each, wrapped by
  /// `wrap` (the helper's events are wrapped in `helper`).
  fn stream(
    &mut self,
    kind: &str,
    text: &str,
    pace: f64,
    wrap: fn(Value) -> Value,
  ) -> Vec<Step> {
    let mut steps = Vec::new();
    let mut chunk = String::new();
    let mut words = 0;
    let mut want = 1 + (self.random() * 3.0) as usize;
    for (i, ch) in text.char_indices() {
      chunk.push(ch);
      let end = i + ch.len_utf8() == text.len();
      if ch == ' ' || ch == '\n' {
        words += 1;
      }
      if words >= want || end {
        steps.push(Step::Send(wrap(json!({"type": kind, "text": chunk}))));
        steps.push(Step::Wait(pace * (0.6 + self.random() * 0.8)));
        chunk = String::new();
        words = 0;
        want = 1 + (self.random() * 3.0) as usize;
      }
    }
    steps
  }

  /// A tool line: started, then after `secs` finished.
  fn tool(
    id: &str,
    tool: &str,
    label: &str,
    title: &str,
    detail: &str,
    secs: f64,
    wrap: fn(Value) -> Value,
  ) -> Vec<Step> {
    vec![
      Step::Send(wrap(json!({"type": "tool_started", "id": id,
                             "tool": tool, "label": label}))),
      Step::Wait(secs),
      Step::Send(wrap(json!({"type": "tool_finished", "id": id,
                             "outcome": "done", "title": title,
                             "detail": detail, "tool": tool}))),
    ]
  }

  /// An `update_tasks` call: its line, and the list as it is now. Each
  /// task is (title, state).
  fn tasks(id: &str, list: &[(&str, &str)]) -> Vec<Step> {
    let tasks: Vec<Value> = list
      .iter()
      .enumerate()
      .map(|(i, (title, state))| {
        json!({"id": (i + 1).to_string(), "title": title, "state": state})
      })
      .collect();
    let done = list.iter().filter(|(_, s)| *s == "done").count();
    let mut detail = format!("{done}/{} done", list.len());
    if let Some((now, _)) = list.iter().find(|(_, s)| *s == "in_progress") {
      detail.push_str(&format!(" · now: {now}"));
    }
    vec![
      Step::Send(event(json!({"type": "tool_started", "id": id,
        "tool": "update_tasks", "label": "updating the task list"}))),
      Step::Send(event(json!({"type": "tasks_updated", "tasks": tasks}))),
      Step::Send(event(json!({"type": "tool_finished", "id": id,
        "outcome": "done", "title": "update tasks", "detail": detail,
        "tool": "update_tasks"}))),
    ]
  }

  /// A new round of the model: its request, `wait` seconds of thought.
  fn round(wait: f64) -> Vec<Step> {
    vec![
      Step::Send(event(json!({"type": "request_started",
                              "model": MODEL}))),
      Step::Wait(wait),
    ]
  }

  /// The end of a round that asks for `count` tool calls.
  fn calls(count: u32) -> Vec<Step> {
    vec![
      Step::Send(event(json!({"type": "request_finished",
                              "interrupted": false}))),
      Step::Send(event(json!({"type": "tools_started", "count": count}))),
    ]
  }

  fn tools_done() -> Step {
    Step::Send(event(json!({"type": "tools_finished"})))
  }

  /// The end of a main turn: the summary, the new status.
  fn finish(&self, tokens: (u64, u64), cost: f64, ms: u64) -> Vec<Step> {
    let usage = json!({"prompt_tokens": tokens.0,
                       "completion_tokens": tokens.1,
                       "cache_read": tokens.0 * 3 / 4, "cost": cost,
                       "elapsed_ms": ms});
    let spend = self.state.spend + self.state.cost + cost;
    vec![
      Step::Send(event(json!({"type": "request_finished",
                              "interrupted": false}))),
      Step::Send(event(json!({"type": "turn_finished",
        "outcome": "answer", "model": self.state.model, "usage": usage,
        "budget": {"spend": spend, "max": 50.0}, "interrupted": false,
        "added": true, "nothing": false, "retry": false,
        "max_rounds": 30}))),
    ]
  }

  /// The status after a turn: `set` adds its cost and tokens.
  fn settled(set: fn(&mut State)) -> Vec<Step> {
    vec![Step::Set(set), Step::Status]
  }

  /// "Fix it and run the tests": a task list, two looks, an edit that
  /// asks first, the tests with their output, the ticks.
  fn fix(&mut self) -> Vec<Step> {
    const FIND: &str = "Find why it counts 0";
    const FIX: &str = "Fix eggs_today";
    const TEST: &str = "Run the tests";
    let mut s = vec![Step::Wait(0.3)];
    s.extend(Self::round(0.3));
    s.extend(self.stream("reasoning_delta", REASONING, 0.025, event));
    s.extend(Self::calls(1));
    s.extend(Self::tasks(
      "t1",
      &[(FIND, "in_progress"), (FIX, "open"), (TEST, "open")],
    ));
    s.push(Self::tools_done());
    s.extend(Self::round(0.4));
    s.extend(Self::calls(2));
    s.extend(Self::tool(
      "t2",
      "read_file",
      "reading api/src/eggs.rs",
      "read api/src/eggs.rs",
      "38 lines",
      0.3,
      event,
    ));
    s.extend(Self::tool(
      "t3",
      "search",
      "searching api",
      "search /eggs_today/ in api",
      "4 matching lines in 2 files",
      0.25,
      event,
    ));
    s.push(Self::tools_done());
    s.extend(Self::round(0.35));
    s.extend(self.stream("assistant_delta", FOUND, 0.035, event));
    s.extend(Self::calls(2));
    s.extend(Self::tasks(
      "t4",
      &[(FIND, "done"), (FIX, "in_progress"), (TEST, "open")],
    ));
    // The change: its line goes, the card asks.
    s.extend([
      Step::Send(event(json!({"type": "tool_started", "id": "t5",
        "tool": "edit_file",
        "label": "preparing a change to api/src/eggs.rs"}))),
      Step::Wait(0.2),
      Step::Send(event(json!({"type": "tool_cleared", "id": "t5"}))),
      Step::Send(event(json!({"type": "approval_requested", "id": 1,
        "title": "edit_file api/src/eggs.rs",
        "summary": "Edit api/src/eggs.rs (+1 -1)",
        "diff": FIX_DIFF, "verb": "apply?", "class": "edit",
        "target": "edit of api/src/eggs.rs",
        "answers": ["yes", "session", "permanent", "no", "decline", "quit"],
        "session_rule": "allow edit:api/src/eggs.rs",
        "permanent_rule": "allow = [\"edit:~/projects/coop/api/src/eggs.rs\"]",
        "permanent_file": "~/.config/chook/config.toml"}))),
      Step::Await(1),
    ]);
    s.push(Step::Resolve(1));
    // Writing the approved change: a step under the edit.
    s.extend([
      Step::Send(event(json!({"type": "tool_started", "id": "t6",
        "tool": "edit_file", "label": "writing api/src/eggs.rs",
        "step": true}))),
      Step::Wait(0.25),
      Step::Send(event(json!({"type": "tool_finished", "id": "t6",
        "outcome": "done", "tool": "edit_file",
        "detail": "Edited `api/src/eggs.rs` (+1 -1 lines)."}))),
    ]);
    s.push(Self::tools_done());
    s.extend(Self::round(0.35));
    s.extend(Self::calls(2));
    s.extend(Self::tasks(
      "t7",
      &[(FIND, "done"), (FIX, "done"), (TEST, "in_progress")],
    ));
    s.extend(self.tests());
    s.push(Self::tools_done());
    s.extend(Self::round(0.3));
    s.extend(Self::calls(1));
    s.extend(Self::tasks(
      "t9",
      &[(FIND, "done"), (FIX, "done"), (TEST, "done")],
    ));
    s.push(Self::tools_done());
    s.extend(Self::round(0.35));
    s.extend(self.stream("assistant_delta", FIXED, 0.04, event));
    s.push(Step::Send(event(json!({"type": "checkpoint_recorded",
      "turn": FIX_TURN, "files": ["api/src/eggs.rs"]}))));
    s.extend(self.finish((9210, 842), 0.0712, 16_400));
    s.extend(Self::settled(after_fix));
    s
  }

  /// `cargo test` in api: its card fills up line by line.
  fn tests(&mut self) -> Vec<Step> {
    let command = "cargo test";
    let mut s = vec![
      Step::Send(event(json!({"type": "tool_started", "id": "t8",
        "tool": "run_command", "label": "running `cargo test`"}))),
      Step::Send(event(json!({"type": "command_started", "id": 1,
        "command": command, "cwd": "api", "tool_id": "t8"}))),
      Step::Wait(0.3),
    ];
    let mut bytes = 0;
    let mut lines = 0;
    for (i, part) in TEST_OUTPUT.split_inclusive('\n').enumerate() {
      bytes += part.len();
      lines += 1;
      s.push(Step::Send(event(json!({"type": "command_output", "id": 1,
                                     "text": part}))));
      // Compiling takes a moment; the tests then come quickly.
      let pause = match i {
        0 => 0.55,
        1 | 2 => 0.2,
        _ => 0.08 + self.random() * 0.1,
      };
      s.push(Step::Wait(pause));
    }
    s.extend([
      Step::Send(event(json!({"type": "command_finished", "id": 1,
        "exit_code": 0, "duration_ms": 2140, "output_bytes": bytes,
        "output_lines": lines}))),
      Step::Send(event(json!({"type": "tool_finished", "id": "t8",
        "outcome": "done", "title": "ran `cargo test`",
        "detail": format!("exit 0 · 2.1 s · {lines} lines, {bytes} bytes"),
        "tool": "run_command"}))),
    ]);
    s
  }

  /// "How many eggs a year?": a web search and a page read.
  fn web(&mut self) -> Vec<Step> {
    let mut s = vec![Step::Wait(0.3)];
    s.extend(Self::round(0.4));
    s.extend(Self::calls(1));
    let query = "eggs per year laying hen";
    s.extend([
      Step::Send(event(json!({"type": "tool_started", "id": "w1",
        "tool": "web_search", "label": format!("web_search \"{query}\"")}))),
      Step::Wait(0.4),
      Step::Send(event(json!({"type": "web_searched", "tool_id": "w1",
        "query": query, "via": "searxng", "results": [
          {"title": "Chicken", "domain": "en.wikipedia.org",
           "url": "https://en.wikipedia.org/wiki/Chicken"},
          {"title": "How many eggs does a hen lay?",
           "domain": "coop.example.org",
           "url": "https://coop.example.org/eggs-per-year"},
          {"title": "Laying hens, year by year",
           "domain": "hens.example.com",
           "url": "https://hens.example.com/laying"}]}))),
      Step::Send(event(json!({"type": "tool_finished", "id": "w1",
        "outcome": "done", "title": format!("web_search \"{query}\""),
        "detail": "3 results: en.wikipedia.org, coop.example.org, \
                   hens.example.com",
        "tool": "web_search"}))),
      Self::tools_done(),
    ]);
    s.extend(Self::round(0.35));
    s.extend(Self::calls(1));
    s.extend([
      Step::Send(event(json!({"type": "tool_started", "id": "w2",
        "tool": "web_fetch",
        "label": "web_fetch en.wikipedia.org/wiki/Chicken"}))),
      Step::Wait(0.45),
      Step::Send(event(json!({"type": "web_fetched", "tool_id": "w2",
        "page": {
          "requested": "https://en.wikipedia.org/wiki/Chicken",
          "url": "https://en.wikipedia.org/wiki/Chicken",
          "domain": "en.wikipedia.org", "title": "Chicken - Wikipedia",
          "status": 200, "kind": "html", "bytes": 1_210_000,
          "kept": 98_000, "tokens": 24_500, "indexed": true,
          "document": "d0c1c4e5", "chunks": 64}}))),
      Step::Send(event(json!({"type": "tool_finished", "id": "w2",
        "outcome": "done",
        "title": "web_fetch en.wikipedia.org/wiki/Chicken",
        "detail": "en.wikipedia.org · \"Chicken - Wikipedia\" · 1.2 MB → \
                   96 KB · indexed, 64 passages",
        "tool": "web_fetch"}))),
      Self::tools_done(),
    ]);
    s.extend(Self::round(0.4));
    s.extend(self.stream("assistant_delta", EGGS_A_YEAR, 0.04, event));
    s.extend(self.finish((5230, 196), 0.0285, 4100));
    s.extend(Self::settled(after_medium));
    s
  }

  /// "cluck": a silly change, made without asking (the session allows
  /// changes to that file now), that the user takes back.
  fn cluck(&mut self) -> Vec<Step> {
    let mut s = vec![Step::Wait(0.3)];
    s.extend(Self::round(0.5));
    s.extend(Self::calls(1));
    s.extend([
      Step::Send(event(json!({"type": "tool_started", "id": "c1",
        "tool": "edit_file",
        "label": "preparing a change to api/src/eggs.rs"}))),
      Step::Wait(0.2),
      Step::Send(event(json!({"type": "tool_cleared", "id": "c1"}))),
      Step::Send(event(json!({"type": "change_shown",
        "title": "edit_file api/src/eggs.rs",
        "summary": "Edit api/src/eggs.rs (+1 -1)", "diff": CLUCK_DIFF}))),
      Self::tools_done(),
    ]);
    s.extend(Self::round(0.35));
    s.extend(self.stream("assistant_delta", CLUCKED, 0.04, event));
    s.push(Step::Send(event(json!({"type": "checkpoint_recorded",
      "turn": CLUCK_TURN, "files": ["api/src/eggs.rs"]}))));
    s.extend(self.finish((4980, 112), 0.0121, 3100));
    s.extend(Self::settled(after_short));
    s
  }

  /// The questions with the files their turns changed.
  fn checkpoints(&self) -> Value {
    let turns: Vec<Value> = self
      .state
      .questions
      .iter()
      .enumerate()
      .map(|(i, (turn, text))| {
        let changed = match *turn {
          FIX_TURN => true,
          CLUCK_TURN => !self.state.undone,
          _ => false,
        };
        let files = if changed {
          json!([{"path": "api/src/eggs.rs", "change": "modified"}])
        } else {
          json!([])
        };
        json!({"turn": turn, "number": i + 1, "question": text,
               "time": "2026-11-28T10:21:00+01:00", "files": files,
               "merges": [], "unrecorded": []})
      })
      .collect();
    json!({"turns": turns, "bytes": 3_400, "limit": 268_435_456u64})
  }

  /// `session/rewind`: what it would do, or does.
  fn rewind(&mut self, id: &Value, params: &Value) -> Vec<Step> {
    let dry = params["dry_run"].as_bool().unwrap_or(false);
    let turn = params["turn"].as_u64().unwrap_or(CLUCK_TURN);
    let result = json!({"turn": turn, "dry_run": dry, "applied": !dry,
      "files": [{"path": "api/src/eggs.rs", "action": "restore",
                 "outcome": "done"}],
      "conflicts": 0, "conversation": false, "messages": 30});
    let mut s = vec![Step::Wait(if dry { 0.1 } else { 0.25 })];
    if !dry {
      s.push(Step::Set(|st| st.undone = true));
      s.push(Step::Send(event({
        let mut e = result.clone();
        e["type"] = json!("rewound");
        e
      })));
    }
    s.push(reply("session/rewind", id, result));
    s
  }

  /// "hatch a helper": the model starts one, which works on its own,
  /// and posts on the team board.
  fn hatch(&mut self) -> Vec<Step> {
    let mut s = vec![Step::Wait(0.3)];
    s.extend(Self::round(0.4));
    s.extend(Self::calls(2));
    s.extend(Self::tool(
      "s1",
      "board_post",
      "posting a decision on the board",
      "posted #1 [decision] today means the hen's local day",
      "#1",
      0.2,
      event,
    ));
    s.push(Step::Send(event(json!({"type": "board_posted", "entry": {
      "id": 1, "author": "orchestrator", "kind": "decision",
      "text": "\"today\" means the hen's local day, never UTC",
      "at": NOW - 40}}))));
    s.extend(Self::tool(
      "s2",
      "spawn_agent",
      "starting a helper",
      "spawn_agent docs",
      "started in coop-docs · gemini-flash",
      0.35,
      event,
    ));
    s.push(Step::Send(event(json!({"type": "helper_update",
      "name": HELPER, "workspace": WORKSPACE, "state": "running",
      "model": HELPER_MODEL}))));
    s.push(Step::Set(|st| st.helpers = vec![HELPER.into()]));
    s.push(Step::Status);
    s.push(Step::Fork(self.helper_work()));
    s.push(Self::tools_done());
    s.extend(Self::round(0.35));
    s.extend(self.stream("assistant_delta", HATCHED, 0.04, event));
    s.extend(self.finish((4980, 112), 0.0121, 3100));
    s.extend(Self::settled(after_short));
    s
  }

  /// What the helper does in its workspace, as its events.
  fn helper_work(&mut self) -> Vec<Step> {
    let mut s = vec![
      Step::Send(helper(json!({"type": "session_started",
                               "resumed": false, "messages": 0}))),
      Step::Send(helper(json!({"type": "user_message",
                               "text": HELPER_TASK}))),
      Step::Wait(0.3),
      Step::Send(helper(json!({"type": "request_started",
                               "model": HELPER_MODEL}))),
      Step::Wait(0.45),
      Step::Send(helper(json!({"type": "request_finished",
                               "interrupted": false}))),
      Step::Send(helper(json!({"type": "tools_started", "count": 2}))),
    ];
    s.extend(Self::tool(
      "h1",
      "read_file",
      "reading api/src/eggs.rs",
      "read api/src/eggs.rs",
      "44 lines",
      0.4,
      helper,
    ));
    s.extend(Self::tool(
      "h2",
      "board_post",
      "posting a claim on the board",
      "posted #2 [claim] documenting eggs_today",
      "#2",
      0.3,
      helper,
    ));
    s.push(Step::Send(event(json!({"type": "board_posted", "entry": {
      "id": 2, "author": HELPER, "workspace": WORKSPACE, "kind": "claim",
      "text": "documenting eggs_today", "paths": ["api/src/eggs.rs"],
      "at": NOW - 5}}))));
    s.push(Step::Send(helper(json!({"type": "tools_finished"}))));
    s.push(Step::Send(helper(json!({"type": "request_started",
                                    "model": HELPER_MODEL}))));
    s.push(Step::Wait(0.45));
    s.push(Step::Send(helper(json!({"type": "request_finished",
                                    "interrupted": false}))));
    s.push(Step::Send(helper(
      json!({"type": "tools_started", "count": 1}),
    )));
    s.extend(Self::tool(
      "h3",
      "edit_file",
      "editing api/src/eggs.rs",
      "edit_file api/src/eggs.rs",
      "Edited `api/src/eggs.rs` (+8 -1 lines).",
      0.6,
      helper,
    ));
    s.push(Step::Send(helper(json!({"type": "tools_finished"}))));
    s.push(Step::Send(helper(json!({"type": "request_started",
                                    "model": HELPER_MODEL}))));
    s.push(Step::Wait(0.4));
    s.extend(self.stream("assistant_delta", HELPER_ANSWER, 0.04, helper));
    s.push(Step::Send(helper(json!({"type": "request_finished",
                                    "interrupted": false}))));
    s.push(Step::Send(helper(json!({"type": "turn_finished",
      "outcome": "answer", "model": HELPER_MODEL,
      "usage": {"prompt_tokens": 6120, "completion_tokens": 640,
                "elapsed_ms": 8400},
      "interrupted": false, "added": true, "nothing": false,
      "retry": false, "max_rounds": 30}))));
    s.push(Step::Wait(0.2));
    s.push(Step::Set(|st| {
      st.helpers.clear();
      st.helper_state = "done";
    }));
    s.push(Step::Send(event(json!({"type": "helper_update",
      "name": HELPER, "workspace": WORKSPACE, "state": "done",
      "text": "coop-docs finished · 1 file changed",
      "outcome": "done"}))));
    s.push(Step::Status);
    s
  }

  /// The last question: a chicken fact.
  fn fact(&mut self) -> Vec<Step> {
    let mut s = vec![Step::Wait(0.4)];
    s.extend(Self::round(0.7));
    s.extend(self.stream("assistant_delta", FACT, 0.045, event));
    s.extend(self.finish((5230, 196), 0.0285, 4100));
    s.extend(Self::settled(after_medium));
    s
  }

  fn workspace_list(&self) -> Value {
    // Only the coop project has workspaces, and only once the helper
    // started.
    let list = if self.root == ROOT && self.state.questions.len() > 3 {
      vec![self.workspace()]
    } else {
      Vec::new()
    };
    json!({"workspaces": list, "repos": ["api", "web"],
           "workspaces_dir": "~/.local/share/chook/workspaces"})
  }

  /// The helper's workspace, as `workspaces/list` has it.
  fn workspace(&self) -> Value {
    json!({"name": WORKSPACE, "short_name": HELPER,
      "state": self.state.helper_state,
      "task": HELPER_TASK, "model": HELPER_MODEL, "branch": WORKSPACE,
      "this_session": true, "live": self.state.helper_state == "running",
      "created": "2026-11-28T10:19:40+01:00", "disk_bytes": 96_300,
      "multi": true, "files_changed": 1, "added": 8, "removed": 1,
      "repos": [{"name": "api", "source": format!("{ROOT}/api"),
        "path": format!("~/.local/share/chook/workspaces/{WORKSPACE}/api"),
        "base_commit": "b154f73b95e4", "base_branch": "main",
        "into": "main", "ahead": 1, "behind": 0, "files_changed": 1,
        "added": 8, "removed": 1, "files": []}]})
  }

  /// The notes, with the ones dragged to the global layer there now.
  fn facts(&self) -> Vec<(Value, &'static str)> {
    facts()
      .into_iter()
      .map(|(mut f, body)| {
        let name = f["name"].as_str().unwrap_or_default().to_string();
        if self.state.global.contains(&name) {
          f["region"] = json!("global");
          f["region_label"] = json!("global");
          f["layer"] = json!("g");
          f["updated"] = json!("2026-11-28T09:20:00Z");
        }
        (f, body)
      })
      .collect()
  }

  fn memory(&self) -> Value {
    let facts: Vec<Value> = self.facts().into_iter().map(|(f, _)| f).collect();
    let n = |layer: &str| facts.iter().filter(|f| f["layer"] == layer).count();
    let reminders: Vec<Value> = facts
      .iter()
      .filter(|f| f["kind"] == "reminder")
      .cloned()
      .collect();
    json!({"facts": facts, "reminders": reminders, "enabled": true,
      "regions": [
        {"kind": "agent", "label": "agent main", "facts": n("a"),
         "writable": true, "id": "a"},
        {"kind": "project", "label": "project coop", "facts": n("p"),
         "writable": true, "id": "p"},
        {"kind": "global", "label": "global", "facts": n("g"),
         "writable": true, "id": "g"},
        {"kind": "agent", "label": "agent docs", "facts": n("d"),
         "writable": false, "id": "d", "helper": true}]})
  }

  fn memory_layers(&self) -> Value {
    let facts: Vec<Value> = self.facts().into_iter().map(|(f, _)| f).collect();
    let layer = |id: &str, kind: &str, label: &str, bytes: u64| {
      let n = facts.iter().filter(|f| f["layer"] == id).count();
      json!({"id": id, "kind": kind, "label": label, "facts": n,
             "bytes": bytes, "oldest": "2026-10-02T09:00:00Z",
             "newest": "2026-11-27T17:30:00Z", "vectors": n,
             "missing_vectors": 0, "writable": id != "d",
             "helper": id == "d"})
    };
    json!({"layers": [layer("a", "agent", "agent main", 9216),
                      layer("p", "project", "project coop", 41_984),
                      layer("g", "global", "global", 23_552),
                      layer("d", "agent", "agent docs", 8192)],
           "meaning": {"mode": "local", "ready": true}})
  }

  fn memory_details(&self, name: &str) -> Value {
    let (fact, body) = self
      .facts()
      .into_iter()
      .find(|(f, _)| f["name"] == name)
      .unwrap_or_else(|| facts().remove(0));
    json!({"fact": fact, "body": body, "links_out": [], "links_in": []})
  }
}

/// The status after the fix: its cost and tokens added.
fn after_fix(st: &mut State) {
  st.busy = false;
  st.cost += 0.0712;
  st.last = json!({"prompt_tokens": 9210, "completion_tokens": 842,
                   "cache_read": 6907, "elapsed_ms": 16_400});
}

/// The status after an answer of a few lines.
fn after_medium(st: &mut State) {
  st.busy = false;
  st.cost += 0.0285;
  st.last = json!({"prompt_tokens": 5230, "completion_tokens": 196,
                   "cache_read": 3922, "elapsed_ms": 4100});
}

/// The status after a short answer.
fn after_short(st: &mut State) {
  st.busy = false;
  st.cost += 0.0121;
  st.last = json!({"prompt_tokens": 4980, "completion_tokens": 112,
                   "cache_read": 3735, "elapsed_ms": 3100});
}

/// Checks that `result` is what `method` returns: it parses as the
/// protocol's type and keeps every field.
fn check_result(method: &str, result: &Value) {
  match method {
    "initialize" => typed::<p::InitializeResult>(method, result),
    "turn/send" => typed::<p::Accepted>(method, result),
    "approval/answer" | "helpers/approve" => {
      assert_eq!(result, &json!({}), "{method}")
    }
    "model/list" => typed::<p::ModelList>(method, result),
    "memory/list" => typed::<p::MemoryList>(method, result),
    "memory/layers" => typed::<p::MemoryLayers>(method, result),
    "memory/get" => typed::<p::MemoryFactDetails>(method, result),
    "memory/move" => typed::<p::MemoryBulkResult>(method, result),
    "session/checkpoints" => typed::<p::CheckpointList>(method, result),
    "session/rewind" => typed::<p::Rewound>(method, result),
    "workspaces/list" => typed::<p::WorkspaceList>(method, result),
    "helpers/list" => typed::<p::HelperList>(method, result),
    "helpers/events" => typed::<p::HelperEvents>(method, result),
    "board/list" => typed::<p::BoardList>(method, result),
    other => panic!("no result type known for {other}"),
  }
}

/// `v` parses as a `T`, and turns back into JSON with every field it
/// had.
fn typed<T: DeserializeOwned + Serialize>(what: &str, v: &Value) {
  let t: T = serde_json::from_value(v.clone()).unwrap_or_else(|e| {
    panic!("{what}: not a {}: {e}: {v}", std::any::type_name::<T>())
  });
  let back = serde_json::to_value(&t).expect("serializes");
  kept(what, v, &back, "");
}

/// Panics when a field of `sent` is missing in `back` (a value the
/// protocol does not know). Empty values may be left out on the way
/// back.
fn kept(what: &str, sent: &Value, back: &Value, at: &str) {
  let empty = |v: &Value| match v {
    Value::Null | Value::Bool(false) => true,
    Value::String(s) => s.is_empty(),
    Value::Array(a) => a.is_empty(),
    Value::Object(o) => o.is_empty(),
    _ => false,
  };
  match (sent, back) {
    (Value::Object(a), Value::Object(b)) => {
      for (k, v) in a {
        let path = format!("{at}.{k}");
        match b.get(k) {
          Some(w) => kept(what, v, w, &path),
          None if empty(v) => {}
          None => panic!("{what}: the protocol drops {path}: {sent}"),
        }
      }
    }
    (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
      for (i, (v, w)) in a.iter().zip(b).enumerate() {
        kept(what, v, w, &format!("{at}[{i}]"));
      }
    }
    _ => {}
  }
}

/// `v` as the line the app reads, after checking that an event is the
/// protocol's `Event` (a typo would be dropped silently).
fn checked(v: Value) -> Incoming {
  if v["method"] == "event" {
    typed::<p::Event>("event", &v["params"]);
  }
  Incoming::Line(v.to_string())
}

fn fact_json(
  name: &str,
  kind: &str,
  layer: &str,
  imp: u8,
  desc: &str,
) -> Value {
  let (region, label) = match layer {
    "a" => ("agent", "agent main"),
    "p" => ("project", "project coop"),
    "d" => ("agent", "agent docs"),
    _ => ("global", "global"),
  };
  let source = if layer == "d" { WORKSPACE } else { "main" };
  json!({"name": name, "kind": kind, "region": region, "layer": layer,
         "region_label": label, "description": desc, "importance": imp,
         "source": source, "created": "2026-11-20T09:00:00Z",
         "updated": "2026-11-27T17:30:00Z", "use_count": 4,
         "superseded": false})
}

/// The notes chook keeps here, with their bodies.
fn facts() -> Vec<(Value, &'static str)> {
  let mut corn = fact_json(
    "buy-corn",
    "reminder",
    "p",
    1,
    "Buy more corn before the weekend",
  );
  corn["reminder"] = json!({"trigger": "session", "when": "next session"});
  vec![
    (
      fact_json(
        "run-tests-first",
        "feedback",
        "a",
        2,
        "Run the tests before saying something works",
      ),
      "`cargo test` in api, `npm test` in web.",
    ),
    (corn, "The feeder runs dry on Sundays."),
    (
      fact_json(
        "local-days",
        "feedback",
        "p",
        3,
        "Egg dates are the hen's local day, never UTC",
      ),
      "An egg laid at 00:30 belongs to the day it was laid.",
    ),
    (
      fact_json(
        "one-pun",
        "user",
        "p",
        2,
        "Exactly one chicken pun per answer",
      ),
      "One pun is *eggs*-actly right; two is a fowl.",
    ),
    (
      fact_json(
        "test-hens",
        "reference",
        "p",
        1,
        "Test hens: Henrietta, Mabel and Nugget",
      ),
      "Fixtures live in `api/tests/hens.rs`. Nugget lays nothing on \
       purpose: she is the zero case.",
    ),
    (
      fact_json(
        "docs-style",
        "feedback",
        "d",
        1,
        "Doc comments say what, not how",
      ),
      "Learned while documenting eggs_today.",
    ),
    (
      fact_json(
        "short-answers",
        "user",
        "g",
        3,
        "Short answers without preamble",
      ),
      "No preamble, no summary of what was just said.",
    ),
    (
      fact_json("no-unwrap", "feedback", "g", 2, "No unwrap outside tests"),
      "Use `?` and `anyhow::Context` in library code.",
    ),
  ]
}

const REASONING: &str = "Zero eggs although Henrietta laid three: the \
  filter drops every egg. Plan first, then look at eggs_today.";

const FOUND: &str = "Found it: `eggs_today` keeps eggs laid **after** \
  today, so today's never count.";

const FIX_DIFF: &str = "\
--- a/api/src/eggs.rs
+++ b/api/src/eggs.rs
@@ -12,5 +12,5 @@
 /// Eggs the hen laid today.
 pub fn eggs_today(hen: &Hen, today: Date) -> usize {
-    hen.eggs.iter().filter(|e| e.laid > today).count()
+    hen.eggs.iter().filter(|e| e.laid == today).count()
 }
";

const TEST_OUTPUT: &str = "   Compiling coop-api v0.3.1 (~/projects/coop/api)
    Finished `test` profile [unoptimized + debuginfo] target(s) in 1.84s
     Running unittests src/lib.rs (target/debug/deps/coop_api-5c2f0e)
running 7 tests
test coop::tests::door_closes_at_dusk ... ok
test coop::tests::fox_is_not_a_hen ... ok
test eggs::tests::counts_todays_eggs ... ok
test eggs::tests::nugget_lays_nothing ... ok
test feeder::tests::corn_at_seven ... ok
test hens::tests::henrietta_is_a_hen ... ok
test hens::tests::mabel_roosts_early ... ok
test result: ok. 7 passed; 0 failed; 0 ignored; finished in 0.02s
";

const FIXED: &str = "Fixed: `>` became `==`, and all **7 tests** pass. \
  Henrietta is back to **3** eggs today. 🥚🥚🥚";

const EGGS_A_YEAR: &str = "About **300 eggs a year** for a laying hen \
  in her prime, fewer as she gets older (Wikipedia, *Chicken* § Egg \
  laying). Henrietta is right on track.";

const CLUCK_DIFF: &str = "\
--- a/api/src/eggs.rs
+++ b/api/src/eggs.rs
@@ -21,3 +21,3 @@
 pub fn log_egg(hen: &Hen, egg: &Egg) {
-    info!(\"{} laid an egg\", hen.name);
+    info!(\"🐔 BAWK BAWK! {} laid an egg!!! cluck.\", hen.name);
 }
";

const CLUCKED: &str = "Done: every log line clucks now. Your on-call \
  colleagues will *love* it.";

const HATCHED: &str = "**docs** is on it, in its own copy of the coop. \
  The team board has our decision about *today*.";

const HELPER_TASK: &str = "Document `eggs_today` in api: what *today* \
  means. Keep it short.";

const HELPER_ANSWER: &str = "Documented `eggs_today`: *today* is the \
  hen's local day, with an example. No eggs were harmed.";

const FACT: &str = "\
A chicken can tell more than **100 faces** apart, so it will remember \
yours. Be the one with the corn. 🌽

```
   \\\\
   (•>    cluck!
\\\\_//)
 \\_/_)
  _|_
```";
