//! A scripted `chook serve --stdio` for the demo recording.
//!
//! It reads the requests the app writes, as the JSON-RPC text that would
//! go down the pipe, and answers with the lines the real engine sends
//! (docs/protocol.md): responses, events of the turns, a helper agent's
//! events, approvals that wait for the app's answer. Nothing runs and no
//! model is asked; the answers and their timing are written below. Time
//! is the recording's clock, so every recording is the same.

use std::collections::{HashMap, VecDeque};

use chook_gui::model::Incoming;
use serde_json::{Value, json};

/// The project, as the engine reports it.
pub const ROOT: &str = "~/projects/coop";

const MODEL: &str = "claude-opus";
const HELPER_MODEL: &str = "gemini-flash";
const HELPER: &str = "docs";
const WORKSPACE: &str = "coop-docs";

/// One thing a script does.
enum Step {
  /// Lets time pass.
  Wait(f64),
  /// Writes a line (a response or an event).
  Send(Value),
  /// Waits until the app answers approval `id`.
  Await(u64),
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

/// What the status line shows.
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

fn notes(text: &str) -> Value {
  json!({"notices": [{"kind": "note", "text": text}]})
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
    let method = req["method"].as_str().unwrap_or_default();
    let steps = match method {
      "initialize" => vec![
        // Long enough to read "Starting chook in ...".
        Step::Wait(0.7),
        Step::Send(response(&id, self.initialized())),
        Step::Send(event(json!({
          "type": "session_started", "resumed": false, "messages": 0,
          "notes": [format!("agent mode · root {} · ask · Landlock \
                             fully enforced (ABI 7)", self.root)]}))),
      ],
      "turn/send" => {
        let text = params["text"].as_str().unwrap_or_default().to_string();
        let mut steps = vec![
          Step::Send(response(&id, json!({"queued": false}))),
          Step::Set(|s| s.busy = true),
          Step::Status,
          Step::Send(event(json!({"type": "user_message", "text": text}))),
        ];
        steps.extend(if text.contains("helper") {
          self.hatch()
        } else if text.contains("fact") {
          self.fact()
        } else {
          self.fix()
        });
        steps
      }
      "approval/answer" | "helpers/approve" => {
        let decision = params["decision"].as_str().unwrap_or("yes");
        let n = params["id"].as_u64().unwrap_or_default();
        self.answers.insert(n, (now, decision.to_string()));
        vec![Step::Send(response(&id, json!({})))]
      }
      "helpers/merge" => self.merge(&id),
      "model/list" => vec![
        Step::Wait(0.3),
        Step::Send(response(&id, json!({"models": self.models()}))),
      ],
      "effort/set" => {
        let effort = params["effort"].as_str().unwrap_or("high");
        self.state.effort = effort.to_string();
        let text = format!("{} at effort {effort}", self.state.model);
        vec![Step::Status, Step::Send(response(&id, notes(&text)))]
      }
      "mode/set" => {
        let mode = params["mode"].as_str().unwrap_or("ask");
        self.state.mode = mode.to_string();
        let text = format!("mode: {mode}");
        vec![Step::Status, Step::Send(response(&id, notes(&text)))]
      }
      "model/set" => {
        let model = params["model"].as_str().unwrap_or(MODEL);
        self.state.model = model.to_string();
        if let Some(e) = params["effort"].as_str() {
          self.state.effort = e.to_string();
        }
        let text = format!("model {model}");
        vec![Step::Status, Step::Send(response(&id, notes(&text)))]
      }
      "memory/list" => {
        vec![Step::Wait(0.15), Step::Send(response(&id, memory_list()))]
      }
      "memory/get" => {
        let name = params["name"].as_str().unwrap_or_default();
        let name = name.rsplit('/').next().unwrap_or(name);
        vec![
          Step::Wait(0.1),
          Step::Send(response(&id, memory_details(name))),
        ]
      }
      "workspaces/list" => vec![
        Step::Wait(0.35),
        Step::Send(response(&id, self.workspace_list())),
      ],
      "workspaces/get" => {
        let name = params["name"].as_str().unwrap_or_default();
        let w = self
          .workspaces(true)
          .into_iter()
          .find(|w| w["name"] == name || w["short_name"] == name);
        vec![
          Step::Wait(0.15),
          Step::Send(response(&id, w.unwrap_or(Value::Null))),
        ]
      }
      "helpers/list" => {
        vec![Step::Send(response(&id, json!({"helpers": []})))]
      }
      "helpers/events" => {
        vec![Step::Send(response(&id, json!({"events": []})))]
      }
      _ => vec![Step::Send(response(&id, json!({})))],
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

  /// The decision the app sent for approval `id`.
  fn decision(&self, id: u64) -> String {
    self
      .answers
      .get(&id)
      .map(|(_, d)| d.clone())
      .unwrap_or_else(|| "yes".into())
  }

  fn initialized(&self) -> Value {
    json!({
      "protocol_version": 1, "server_version": "0.1.0",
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
    json!([
      {"id": "gemini-flash", "tier": "light", "levels": ["low", "high"],
       "start_level": "low", "price": {"input": 0.3, "output": 2.5},
       "current": current("gemini-flash")},
      {"id": "gpt-oss-120b", "tier": "standard",
       "levels": ["low", "medium", "high"], "start_level": "medium",
       "price": {"input": 0.15, "output": 0.6},
       "current": current("gpt-oss-120b")},
      {"id": "qwen3-coder", "tier": "standard",
       "levels": ["low", "medium", "high"], "start_level": "medium",
       "price": {"input": 0.22, "output": 0.88},
       "current": current("qwen3-coder")},
      {"id": "claude-opus", "tier": "frontier",
       "levels": ["low", "medium", "high", "xhigh", "max"],
       "start_level": "high", "price": {"input": 5.0, "output": 25.0},
       "current": current("claude-opus")},
      {"id": "local-llama", "levels": [], "current": current("local-llama")}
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
      "memory": {"enabled": true, "facts": 5, "instructions": []}
    });
    if !s.last.is_null() {
      v["last"] = s.last.clone();
    }
    v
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
                             "detail": detail}))),
    ]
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

  /// The first question: two looks, an answer with code, an edit that
  /// asks first.
  fn fix(&mut self) -> Vec<Step> {
    let mut s = vec![
      Step::Wait(0.3),
      Step::Send(event(json!({"type": "request_started",
                              "model": MODEL}))),
      Step::Wait(0.3),
    ];
    s.extend(self.stream("reasoning_delta", REASONING, 0.025, event));
    s.push(Step::Send(event(json!({"type": "request_finished",
                                   "interrupted": false}))));
    s.push(Step::Send(event(
      json!({"type": "tools_started", "count": 2}),
    )));
    s.extend(Self::tool(
      "t1",
      "read",
      "reading api/src/eggs.rs",
      "read api/src/eggs.rs",
      "38 lines",
      0.35,
      event,
    ));
    s.extend(Self::tool(
      "t2",
      "search",
      "searching for eggs_today",
      "search `eggs_today`",
      "4 matches in 2 files",
      0.3,
      event,
    ));
    s.push(Step::Send(event(json!({"type": "tools_finished"}))));
    s.push(Step::Send(event(json!({"type": "request_started",
                                   "model": MODEL}))));
    s.push(Step::Wait(0.35));
    s.extend(self.stream("assistant_delta", ANSWER, 0.04, event));
    s.push(Step::Send(event(json!({"type": "request_finished",
                                   "interrupted": false}))));
    s.push(Step::Send(event(
      json!({"type": "tools_started", "count": 1}),
    )));
    s.push(Step::Wait(0.3));
    s.push(Step::Send(event(
      json!({"type": "approval_requested", "id": 1,
      "title": "edit_file api/src/eggs.rs",
      "summary": "Edit api/src/eggs.rs (+7 -1)",
      "diff": FIX_DIFF, "verb": "apply?", "class": "edit",
      "target": "edit of api/src/eggs.rs",
      "answers": ["yes", "session", "permanent", "no", "decline", "quit"],
      "session_rule": "allow edit:api/src/eggs.rs",
      "permanent_rule": "allow = [\"edit:~/projects/coop/api/src/eggs.rs\"]",
      "permanent_file": "~/.config/chook/config.toml"}),
    )));
    s.push(Step::Await(1));
    s.push(Step::Send(event(
      json!({"type": "approval_resolved", "id": 1,
                                   "decision": self.decision(1)}),
    )));
    // Writing the approved change: a step under the edit, as in
    // docs/protocol.md's example.
    s.extend([
      Step::Send(event(json!({"type": "tool_started", "id": "t3",
        "tool": "write", "label": "writing api/src/eggs.rs",
        "step": true}))),
      Step::Wait(0.35),
      Step::Send(event(json!({"type": "tool_finished", "id": "t3",
        "outcome": "done", "tool": "write",
        "detail": "Edited `api/src/eggs.rs` (+7 -1 lines)."}))),
    ]);
    s.push(Step::Send(event(json!({"type": "tools_finished"}))));
    s.push(Step::Send(event(json!({"type": "request_started",
                                   "model": MODEL}))));
    s.push(Step::Wait(0.5));
    s.extend(self.stream("assistant_delta", FIXED, 0.05, event));
    s.extend(self.finish((4210, 486), 0.0332, 9800));
    s.push(Step::Set(|st| {
      st.busy = false;
      st.cost += 0.0332;
      st.last = json!({"prompt_tokens": 4210, "completion_tokens": 486,
                       "cache_read": 3157, "elapsed_ms": 9800});
    }));
    s.push(Step::Status);
    s
  }

  /// "hatch a helper": the model starts one, which works on its own.
  fn hatch(&mut self) -> Vec<Step> {
    let mut s = vec![
      Step::Wait(0.4),
      Step::Send(event(json!({"type": "request_started",
                              "model": MODEL}))),
      Step::Wait(0.4),
      Step::Send(event(json!({"type": "request_finished",
                              "interrupted": false}))),
      Step::Send(event(json!({"type": "tools_started", "count": 1}))),
    ];
    s.extend(Self::tool(
      "t4",
      "spawn_agent",
      "hatching a helper",
      "spawn_agent docs",
      "started in coop-docs · gemini-flash",
      0.4,
      event,
    ));
    s.push(Step::Send(event(json!({"type": "helper_update",
      "name": HELPER, "workspace": WORKSPACE, "state": "running",
      "model": HELPER_MODEL}))));
    s.push(Step::Set(|st| st.helpers = vec![HELPER.into()]));
    s.push(Step::Status);
    s.push(Step::Fork(self.helper_work()));
    s.push(Step::Send(event(json!({"type": "tools_finished"}))));
    s.push(Step::Send(event(json!({"type": "request_started",
                                   "model": MODEL}))));
    s.push(Step::Wait(0.4));
    s.extend(self.stream("assistant_delta", HATCHED, 0.05, event));
    s.extend(self.finish((4980, 112), 0.0121, 3100));
    s.push(Step::Set(|st| {
      st.busy = false;
      st.cost += 0.0121;
      st.last = json!({"prompt_tokens": 4980, "completion_tokens": 112,
                       "cache_read": 3735, "elapsed_ms": 3100});
    }));
    s.push(Step::Status);
    s
  }

  /// What the helper does in its workspace, as its events.
  fn helper_work(&mut self) -> Vec<Step> {
    let mut s = vec![
      Step::Send(helper(json!({"type": "session_started",
                               "resumed": false, "messages": 0}))),
      Step::Send(helper(json!({"type": "user_message",
                               "text": HELPER_TASK}))),
      Step::Wait(0.4),
      Step::Send(helper(json!({"type": "request_started",
                               "model": HELPER_MODEL}))),
      Step::Wait(0.7),
      Step::Send(helper(json!({"type": "request_finished",
                               "interrupted": false}))),
      Step::Send(helper(json!({"type": "tools_started", "count": 2}))),
    ];
    s.extend(Self::tool(
      "h1",
      "read",
      "reading api/src/eggs.rs",
      "read api/src/eggs.rs",
      "44 lines",
      0.35,
      helper,
    ));
    s.extend(Self::tool(
      "h2",
      "read",
      "reading web/src/counter.ts",
      "read web/src/counter.ts",
      "52 lines",
      0.35,
      helper,
    ));
    s.push(Step::Send(helper(json!({"type": "tools_finished"}))));
    s.push(Step::Send(helper(json!({"type": "request_started",
                                    "model": HELPER_MODEL}))));
    s.push(Step::Wait(0.6));
    s.push(Step::Send(helper(json!({"type": "request_finished",
                                    "interrupted": false}))));
    s.push(Step::Send(helper(
      json!({"type": "tools_started", "count": 2}),
    )));
    s.extend(Self::tool(
      "h3",
      "edit",
      "editing api/src/eggs.rs",
      "edit api/src/eggs.rs",
      "Edited `api/src/eggs.rs` (+8 -1 lines).",
      0.45,
      helper,
    ));
    s.extend(Self::tool(
      "h4",
      "edit",
      "editing web/src/counter.ts",
      "edit web/src/counter.ts",
      "Edited `web/src/counter.ts` (+6 -1 lines).",
      0.45,
      helper,
    ));
    s.push(Step::Send(helper(json!({"type": "tools_finished"}))));
    s.push(Step::Send(helper(json!({"type": "request_started",
                                    "model": HELPER_MODEL}))));
    s.push(Step::Wait(0.5));
    s.extend(self.stream("assistant_delta", HELPER_ANSWER, 0.045, helper));
    s.push(Step::Send(helper(json!({"type": "request_finished",
                                    "interrupted": false}))));
    s.push(Step::Send(helper(json!({"type": "turn_finished",
      "outcome": "answer", "model": HELPER_MODEL,
      "usage": {"prompt_tokens": 6120, "completion_tokens": 640,
                "elapsed_ms": 8400},
      "interrupted": false, "added": true, "nothing": false,
      "retry": false, "max_rounds": 30}))));
    s.push(Step::Wait(0.3));
    s.push(Step::Set(|st| {
      st.helpers.clear();
      st.helper_state = "done";
    }));
    s.push(Step::Send(event(json!({"type": "helper_update",
      "name": HELPER, "workspace": WORKSPACE, "state": "done",
      "text": "coop-docs finished · 2 files changed",
      "outcome": "done"}))));
    s.push(Step::Status);
    s
  }

  /// `helpers/merge`: the grouped diff as a question, then the merge.
  fn merge(&mut self, id: &Value) -> Vec<Step> {
    vec![
      Step::Wait(0.25),
      Step::Send(event(json!({"type": "approval_requested", "id": 2,
        "title": "merge helper coop-docs",
        "summary": "Merge helper coop-docs into api (main), web (main) \
                    (2 files, +14 -2)",
        "diff": MERGE_DIFF, "verb": "merge?", "class": "merge",
        "target": "merge call", "answers": ["yes", "no", "decline"]}))),
      Step::Await(2),
      Step::Send(event(json!({"type": "approval_resolved", "id": 2,
                              "decision": "yes"}))),
      Step::Wait(0.2),
      Step::Set(|st| st.helper_state = "merged"),
      Step::Send(event(json!({"type": "helper_update", "name": HELPER,
        "workspace": WORKSPACE, "state": "merged"}))),
      Step::Send(response(
        id,
        notes(
          "Merged `coop-docs`: api into main (3f9c2e1a7b), web into main \
           (8d41b0c5e2) (2 files). Its workspace stays until you drop it.",
        ),
      )),
    ]
  }

  /// The last question: a chicken fact.
  fn fact(&mut self) -> Vec<Step> {
    let mut s = vec![
      Step::Wait(0.6),
      Step::Send(event(json!({"type": "request_started",
                              "model": self.state.model}))),
      Step::Wait(0.9),
    ];
    s.extend(self.stream("assistant_delta", FACT, 0.05, event));
    s.extend(self.finish((5230, 96), 0.0285, 2600));
    s.push(Step::Set(|st| {
      st.busy = false;
      st.cost += 0.0285;
      st.last = json!({"prompt_tokens": 5230, "completion_tokens": 96,
                       "cache_read": 3922, "elapsed_ms": 2600});
    }));
    s.push(Step::Status);
    s
  }

  fn workspace_list(&self) -> Value {
    // Only the coop project has workspaces.
    let list = if self.root == ROOT {
      self.workspaces(false)
    } else {
      Vec::new()
    };
    json!({"workspaces": list, "repos": ["api", "web"],
           "workspaces_dir": "~/.local/share/chook/workspaces"})
  }

  /// The project's workspaces, oldest first; `files` as from
  /// `workspaces/get`.
  fn workspaces(&self, files: bool) -> Vec<Value> {
    let merged = self.state.helper_state == "merged";
    let repo = |name: &str,
                ws: &str,
                ahead: u64,
                add: u64,
                rm: u64,
                list: Value,
                commit: Option<&str>| {
      let n = list.as_array().map_or(0, Vec::len);
      json!({"name": name, "source": format!("{ROOT}/{name}"),
        "path": format!("~/.local/share/chook/workspaces/{ws}/{name}"),
        "base_commit": "b154f73b95e4", "base_branch": "main",
        "into": "main", "ahead": ahead, "behind": 0, "files_changed": n,
        "added": add, "removed": rm, "merged_commit": commit,
        "files": if files { list } else { json!([]) }})
    };
    vec![
      json!({"name": "coop-dark", "short_name": "dark", "state": "dropped",
        "task": "Try a darker theme for the egg chart", "branch": "coop-dark",
        "this_session": false, "live": false,
        "created": "2026-11-25T14:00:00+01:00", "multi": false,
        "repos": [{"name": "web", "source": format!("{ROOT}/web"),
                   "path": "", "base_commit": "aa"}]}),
      json!({"name": "coop-feeder", "short_name": "feeder", "state": "done",
        "task": "Add an endpoint for the feeder schedule",
        "model": "gpt-oss-120b", "branch": "coop-feeder",
        "this_session": false, "live": false,
        "created": "2026-11-27T16:42:00+01:00", "disk_bytes": 812_000,
        "multi": true, "files_changed": 3, "added": 61, "removed": 4,
        "repos": [
          repo("api", "coop-feeder", 2, 48, 3, json!([
            {"path": "src/routes/feeder.rs", "added": 41, "removed": 0},
            {"path": "src/routes/mod.rs", "added": 7, "removed": 3}]),
            None),
          repo("web", "coop-feeder", 1, 13, 1, json!([
            {"path": "src/feeder.ts", "added": 13, "removed": 1}]),
            None)]}),
      json!({"name": WORKSPACE, "short_name": HELPER,
        "state": self.state.helper_state,
        "task": HELPER_TASK, "model": HELPER_MODEL, "branch": WORKSPACE,
        "this_session": true, "live": false,
        "created": "2026-11-28T10:12:40+01:00", "disk_bytes": 96_300,
        "multi": true, "files_changed": 2, "added": 14, "removed": 2,
        "summary": "Both are documented.",
        "repos": [
          repo("api", WORKSPACE, 1, 8, 1, json!([
            {"path": "src/eggs.rs", "added": 8, "removed": 1}]),
            merged.then_some("3f9c2e1a7b")),
          repo("web", WORKSPACE, 1, 6, 1, json!([
            {"path": "src/counter.ts", "added": 6, "removed": 1}]),
            merged.then_some("8d41b0c5e2"))]}),
    ]
  }
}

/// `v` as the line the app reads, after checking that an event parses
/// as the protocol's `Event` (a typo would be dropped silently).
fn checked(v: Value) -> Incoming {
  if v["method"] == "event" {
    let e =
      serde_json::from_value::<chook_protocol::Event>(v["params"].clone());
    if let Err(err) = e {
      panic!("not an event: {err}: {v}");
    }
  }
  Incoming::Line(v.to_string())
}

fn fact_json(
  name: &str,
  kind: &str,
  region: &str,
  imp: u8,
  desc: &str,
) -> Value {
  let label = if region == "global" {
    "global"
  } else {
    "project coop"
  };
  json!({"name": name, "kind": kind, "region": region,
         "region_label": label, "description": desc, "importance": imp,
         "source": "main", "created": "2026-11-20T09:00:00Z",
         "updated": "2026-11-27T17:30:00Z", "use_count": 4,
         "superseded": false})
}

/// The facts chook remembers here.
fn facts() -> Vec<(Value, &'static str)> {
  vec![
    (
      fact_json(
        "two-repos",
        "project",
        "project",
        2,
        "coop is two repositories: api (Rust) and web (TypeScript)",
      ),
      "The project folder holds **api** (Rust, axum) and **web** \
       (TypeScript, Vite). A change to an endpoint usually needs both; \
       merge api first.",
    ),
    (
      fact_json(
        "local-days",
        "feedback",
        "project",
        3,
        "Egg dates are the hen's local day, never UTC",
      ),
      "An egg laid at 00:30 belongs to the day it was laid. Compare \
       `Date`s, not timestamps, and never convert to UTC first.",
    ),
    (
      fact_json(
        "test-hens",
        "reference",
        "project",
        1,
        "Test hens are Henrietta, Mabel and Nugget",
      ),
      "Fixtures live in `api/tests/hens.rs`. Nugget lays nothing on \
       purpose: she is the zero case.",
    ),
    (
      fact_json(
        "one-pun",
        "user",
        "global",
        2,
        "The user likes short answers with exactly one chicken pun",
      ),
      "Short answers, no preamble. One pun per answer is *eggs*-actly \
       right; two is a fowl.",
    ),
    (
      fact_json(
        "no-unwrap",
        "feedback",
        "global",
        2,
        "No unwrap outside tests",
      ),
      "Use `?` and `anyhow::Context` in library code; `unwrap` only in \
       tests and examples.",
    ),
  ]
}

fn memory_list() -> Value {
  let facts: Vec<Value> = facts().into_iter().map(|(f, _)| f).collect();
  json!({"facts": facts, "enabled": true, "regions": [
    {"kind": "project", "label": "project coop", "facts": 3,
     "writable": true},
    {"kind": "global", "label": "global", "facts": 2, "writable": true}]})
}

fn memory_details(name: &str) -> Value {
  let (fact, body) = facts()
    .into_iter()
    .find(|(f, _)| f["name"] == name)
    .unwrap_or_else(|| facts().remove(0));
  let about = match name {
    "two-repos" => json!(["file:api/Cargo.toml", "file:web/package.json"]),
    "local-days" => json!(["file:api/src/eggs.rs"]),
    "test-hens" => json!(["file:api/tests/hens.rs"]),
    _ => json!([]),
  };
  json!({"fact": fact, "body": body, "about": about, "links_out": [],
         "links_in": [], "dangling": []})
}

const REASONING: &str = "The count is 0 although three eggs exist, so the \
  filter drops every egg. Look at the comparison in eggs_today first.";

const ANSWER: &str = "\
The filter in `eggs_today` keeps eggs laid **after** today, so today's \
eggs never count. It has to keep the ones laid *on* today:

```rust
/// Eggs the hen laid today.
pub fn eggs_today(hen: &Hen, today: Date) -> usize {
    hen.eggs.iter().filter(|e| e.laid == today).count()
}
```

- `laid` is already the hen's local day, so `==` is enough
- a test with Henrietta's three eggs keeps it that way";

const FIX_DIFF: &str = "\
--- a/api/src/eggs.rs
+++ b/api/src/eggs.rs
@@ -12,5 +12,5 @@
 /// Eggs the hen laid today.
 pub fn eggs_today(hen: &Hen, today: Date) -> usize {
-    hen.eggs.iter().filter(|e| e.laid > today).count()
+    hen.eggs.iter().filter(|e| e.laid == today).count()
 }
@@ -38,3 +38,9 @@ mod tests {
     use super::*;
+
+    #[test]
+    fn counts_todays_eggs() {
+        let henrietta = Hen::with_eggs(&[TODAY, TODAY, TODAY]);
+        assert_eq!(eggs_today(&henrietta, TODAY), 3);
+    }
 }
";

const FIXED: &str = "Fixed. Henrietta is back to **3** eggs today, and \
  `counts_todays_eggs` keeps it that way. Credit where it's due: she did \
  all the hard work. 🥚🥚🥚";

const HATCHED: &str = "**docs** is on it, in its own copy of both \
  repositories. Its tab is up top; keep chatting meanwhile.";

const HELPER_TASK: &str = "Write the egg docs: `eggs_today` in api and \
  the egg counter in web. Keep them short.";

const HELPER_ANSWER: &str = "\
Both are documented:

- **api**: `eggs_today` says what *today* means (the hen's local day) \
and has an example
- **web**: `EggCounter` says where its number comes from

Ready to merge. No eggs were harmed.";

const MERGE_DIFF: &str = "\
# repository api (1 file, +8 -1)
diff --git a/api/src/eggs.rs b/api/src/eggs.rs
@@ -10,4 +10,11 @@
-/// Eggs the hen laid today.
+/// Counts the eggs `hen` laid on `today`.
+///
+/// `today` is the hen's local day, never UTC: an egg laid at
+/// 00:30 belongs to the day it was laid.
+///
+/// ```
+/// assert_eq!(eggs_today(&henrietta, today), 3);
+/// ```
 pub fn eggs_today(hen: &Hen, today: Date) -> usize {
# repository web (1 file, +6 -1)
diff --git a/web/src/counter.ts b/web/src/counter.ts
@@ -1,4 +1,9 @@
-// Shows the eggs.
+/**
+ * The egg counter on the coop's front page. It asks the api
+ * for `/hens/:name/eggs/today` once a minute and draws one
+ * small chick per egg.
+ */
 export function EggCounter({ hen }: { hen: string }) {
";

const FACT: &str = "\
Any time! A chicken can tell more than **100 faces** apart, so it will \
remember yours. Be the one with the corn. 🌽

```
   \\\\
   (•>    cluck!
\\\\_//)
 \\_/_)
  _|_
```";
