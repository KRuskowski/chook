#!/usr/bin/env python3
"""A scripted, OpenAI-compatible model server for recording chook's demo.

It answers like a real gateway would: answers stream in small chunks with
natural pacing, every answer ends with a usage chunk and a small cost, and
the LiteLLM budget headers report a made-up budget. The conversation is
scripted (see demo.tape): which answer comes next is decided only by the
content of the request, so the same tape always gives the same recording.

Two kinds of requests arrive:

- helper agents (chook processes started by the supervisor) are told
  apart from the main session by their tools: helpers cannot start
  helpers, so their requests have no `spawn_agent` tool, but they have
  `ask_orchestrator`;
- everything else is the main session.

Within a question, the step is the number of tool rounds since the last
user message, so every request of a question gets its scripted answer.

Usage: mock_server.py [--port PORT] [--port-file FILE] [--log FILE]
Standard library only.
"""

import argparse
import json
import random
import threading
import time
import zlib
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer

MODELS = [
  "gemini-flash",
  "gpt-oss-120b",
  "llama-4-scout",
  "mistral-small",
  "qwen3-coder",
]

# Dollars per million tokens (input, output): small, plausible prices.
PRICES = {
  "gemini-flash": (0.30, 2.50),
  "mistral-small": (0.10, 0.30),
}
DEFAULT_PRICE = (0.20, 0.60)

# The key's budget as a LiteLLM gateway reports it (made up).
BUDGET = 20.00
SPEND_START = 0.42

# The answer to the warm-up run before the recording.
WARMUP_ANSWER = "Bawk? Ask me about the coop."

# The fix: eggs_today skipped the first hen.
EGGS_OLD = "  return sum(hen[\"eggs\"] for hen in hens[1:])\n"
EGGS_NEW = "  return sum(hen[\"eggs\"] for hen in hens)\n"

FIX_ANSWER = """\
Fixed: `eggs_today` started at `hens[1:]`, so **Henrietta**'s 2 eggs were \
never counted. All 4 tests pass now. *Egg-cellent.*
"""

# The same, after "keep it short" was typed while chook worked.
FIX_ANSWER_SHORT = """\
Fixed `hens[1:]` → `hens` in `eggs_today`. **4/4 pass.** *Egg-cellent.*
"""

# How chook marks a message typed while it worked (store.rs).
STEERED_MARK = "[The user added this while you were working"

# The task list of the fix, step by step: (title, state) per step.
TASKS = ["run the tests", "find the lost eggs", "fix eggs_today",
         "run the tests again"]

def task_list(current):
  """The list with the tasks before `current` done and `current` in
  progress (len(TASKS): all done)."""
  tasks = []
  for i, title in enumerate(TASKS):
    if i < current:
      state = "done"
    elif i == current:
      state = "in_progress"
    else:
      state = "open"
    tasks.append({"id": str(i + 1), "title": title, "state": state})
  return {"tasks": tasks}

HATCHED_ANSWER = """\
**docs** is done: README.md has a Usage section with one example. On the \
team board:

- `#1 claim` README.md, a Usage section (docs)
- `#2 decision` we say *eggs*, never *ova* (docs, after asking me)
"""

# The answer to a question about chook itself, after a look into chook's
# documentation with the chook_help tool.
HELP_QUERY = "add a folder to the project"
HELP_ANSWER = """\
For this session: `/add-dir ~/notes` (with `-r` to only read it). To \
keep it, save a project: `chook project new coop ~/projects/coop ~/notes`, \
then start with `chook -P coop`.
"""

# The helper's change to the README.
README_OLD = "Counts the eggs of the coop.\n"
README_NEW = """\
Counts the eggs of the coop.

## Usage

```sh
python3 check.py    # 4 tests, 0 foxes
```
"""

# Seconds before the first chunk of an answer: long enough for the
# spinner to show on the first answer, short on tool rounds.
THINK_FIRST = 0.7
THINK_TOOLS = 0.35
THINK_ANSWER = 0.4
# The helper takes its time, so the tape can watch it at work.
THINK_HELPER = 2.0
# The orchestrator "thinks" over the helper's question for a moment, so
# the question is on show in the Agents tab.
THINK_QUESTION = 1.6

# Set by --log: each request's kind, step and tokens go there.
LOG = [None]

_spend_lock = threading.Lock()
_spend = [SPEND_START]

def call(name, args, n):
  return {"id": f"call_{name}_{n}", "name": name, "args": args}

def text_of(message):
  content = message.get("content") or ""
  if isinstance(content, list):
    return " ".join(p.get("text", "") for p in content
                    if isinstance(p, dict))
  return content

def is_steered(message):
  """Whether `message` was typed while chook worked (crates/chook-core/
  src/store.rs, STEERED_MARK): news for the running question, not a new
  one."""
  return (message.get("role") == "user"
          and text_of(message).startswith(STEERED_MARK))

def tail_after_last_user(messages):
  """The messages after the last question (a user message that was not
  typed while chook worked), and that question."""
  for i in range(len(messages) - 1, -1, -1):
    if messages[i].get("role") == "user" and not is_steered(messages[i]):
      return text_of(messages[i]), messages[i + 1:]
  return "", messages

def steered(tail):
  """What the user typed while chook worked on the question, lower
  case."""
  return " ".join(text_of(m).lower() for m in tail if is_steered(m))

def rounds(tail):
  """Tool rounds so far in `tail`: assistant messages with tool calls."""
  return sum(1 for m in tail
             if m.get("role") == "assistant" and m.get("tool_calls"))

def calls_made(tail, name):
  """How often `tail` called the tool `name`."""
  return sum(1 for m in tail if m.get("role") == "assistant"
             for c in m.get("tool_calls") or []
             if c["function"]["name"] == name)

def last_result(tail):
  """The content of the last tool result in `tail`."""
  for m in reversed(tail):
    if m.get("role") == "tool":
      return text_of(m)
  return ""

def fix_session(step, news):
  """The fix of the failing test, with its task list; `news` is what the
  user typed meanwhile."""
  if step == 0:
    return THINK_FIRST, "", [
      call("update_tasks", task_list(0), 1),
      call("run_command", {"command": "python3 check.py"}, 2),
      call("read_file", {"path": "coop/eggs.py"}, 3),
    ]
  if step == 1:
    return THINK_TOOLS, "", [
      call("update_tasks", task_list(2), 4),
      call("edit_file", {"path": "coop/eggs.py", "old_text": EGGS_OLD,
                         "new_text": EGGS_NEW}, 5),
    ]
  if step == 2:
    return THINK_TOOLS, "", [
      call("update_tasks", task_list(3), 6),
      call("run_command", {"command": "python3 check.py"}, 7),
    ]
  if step == 3:
    return THINK_TOOLS, "", [call("update_tasks", task_list(4), 8)]
  if "short" in news:
    return THINK_ANSWER, FIX_ANSWER_SHORT, []
  return THINK_ANSWER, FIX_ANSWER, []

def last_call(tail):
  """The name of the last tool call in `tail`, or None."""
  for m in reversed(tail):
    if m.get("role") == "assistant" and m.get("tool_calls"):
      return m["tool_calls"][-1]["function"]["name"]
  return None

def helper_lead(tail):
  """The main session while the docs helper works: start it and wait,
  answer its question and wait again, then report."""
  last = last_call(tail)
  n = rounds(tail) * 2
  wait = call("wait_agents", {"names": ["docs"]}, n + 2)
  if last is None:
    return THINK_TOOLS, "", [call("spawn_agent", {
      "name": "docs",
      "short_name": "docs",
      "task": "Add a Usage section with one example to README.md. Change "
              "no other file.",
    }, n + 1), wait]
  result = last_result(tail)
  asked = "asks (question" in result or "open question" in result
  if asked and not calls_made(tail, "message_agent"):
    return THINK_QUESTION, "", [call("message_agent", {
      "name": "docs",
      "text": "Eggs. Always eggs: ova is for biologists.",
    }, n + 1), wait]
  if "running" in result and calls_made(tail, "wait_agents") < 5:
    return THINK_TOOLS, "", [wait]
  return THINK_ANSWER, HATCHED_ANSWER, []

def help_session(step):
  """A question about chook: look it up with chook_help, then answer."""
  if step == 0:
    return THINK_TOOLS, "", [
      call("chook_help", {"query": HELP_QUERY}, 1),
    ]
  return THINK_ANSWER, HELP_ANSWER, []

def main_session(user, tail):
  """The next step of the main chat: (think seconds, text, tool calls)."""
  low = user.lower()
  if "folder" in low:
    return help_session(rounds(tail))
  if "helper" in low or "hatch" in low:
    return helper_lead(tail)
  if "fail" in low or "fix" in low:
    return fix_session(rounds(tail), steered(tail))
  return THINK_ANSWER, WARMUP_ANSWER, []

def helper_session(tail):
  """The next step of the docs helper: claim the README on the board and
  ask the lead a question, read the README, post the decision and write
  the section, report."""
  step = rounds(tail)
  if step == 0:
    return THINK_HELPER, "", [
      call("board_post", {"kind": "claim",
                          "text": "README.md: a Usage section",
                          "paths": ["README.md"]}, 1),
      call("ask_orchestrator", {"question": "Does the README say eggs or "
                                            "ova?",
                                "options": ["eggs", "ova"]}, 2),
    ]
  if step == 1:
    return THINK_HELPER, "", [call("read_file", {"path": "README.md"}, 3)]
  if step == 2:
    return THINK_HELPER, "", [
      call("board_post", {"kind": "decision",
                          "text": "We say eggs, never ova."}, 4),
      call("edit_file", {"path": "README.md", "old_text": README_OLD,
                         "new_text": README_NEW}, 5),
    ]
  return THINK_HELPER, (
    "Added a Usage section to README.md (the only file changed). "
    "Ran nothing: it is docs only. Nothing open."), []

def chunks(text, seed, size=(2, 7)):
  """`text` in pieces of 2 to 7 characters (or `size`), the same pieces
  every time."""
  rng = random.Random(seed)
  i = 0
  while i < len(text):
    n = rng.randint(*size)
    yield text[i:i + n], rng.uniform(0.008, 0.016)
    i += n

class Handler(BaseHTTPRequestHandler):
  protocol_version = "HTTP/1.1"

  def log_message(self, *args):
    pass

  def send_json(self, obj, status=200):
    body = json.dumps(obj).encode()
    self.send_response(status)
    self.send_header("Content-Type", "application/json")
    self.send_header("Content-Length", str(len(body)))
    self.end_headers()
    self.wfile.write(body)

  def do_GET(self):
    if self.path.rstrip("/").endswith("/models"):
      time.sleep(0.35)
      self.send_json({
        "object": "list",
        "data": [{"id": m, "object": "model", "owned_by": "demo"}
                 for m in MODELS],
      })
    else:
      self.send_json({"error": {"message": "not found"}}, 404)

  def do_POST(self):
    if not self.path.rstrip("/").endswith("/chat/completions"):
      self.send_json({"error": {"message": "not found"}}, 404)
      return
    n = int(self.headers.get("Content-Length", 0))
    req = json.loads(self.rfile.read(n) or b"{}")
    model = req.get("model", MODELS[0])
    messages = req.get("messages", [])
    tools = [t["function"]["name"] for t in req.get("tools") or []]
    user, tail = tail_after_last_user(messages)
    if "ask_orchestrator" in tools and "spawn_agent" not in tools:
      think, text, calls = helper_session(tail)
    else:
      think, text, calls = main_session(user, tail)
    # About four characters a token, as a real tokenizer would count the
    # messages and the tool definitions.
    sent = len(json.dumps(messages)) + len(json.dumps(req.get("tools")))
    prompt_tokens = sent // 4
    completion_tokens = max(8, len(text) // 4 + 24 * len(calls))
    price_in, price_out = PRICES.get(model, DEFAULT_PRICE)
    cost = (prompt_tokens * price_in + completion_tokens * price_out) / 1e6
    with _spend_lock:
      _spend[0] += cost
      spend = _spend[0]
    headers = {
      "x-litellm-key-spend": f"{spend:.6f}",
      "x-litellm-key-max-budget": f"{BUDGET:.2f}",
    }
    usage = {
      "prompt_tokens": prompt_tokens,
      "completion_tokens": completion_tokens,
      "total_tokens": prompt_tokens + completion_tokens,
      "cost": round(cost, 6),
    }
    if LOG[0]:
      with open(LOG[0], "a") as f:
        kind = ("helper" if "ask_orchestrator" in tools
                and "spawn_agent" not in tools else "main")
        f.write(json.dumps({
          "t": round(time.time(), 2), "kind": kind, "user": user[:60],
          "step": rounds(tail), "calls": [c["name"] for c in calls],
          "prompt_tokens": prompt_tokens,
          "result": last_result(tail)[:300],
          "tools": {t["function"]["name"]: len(json.dumps(t)) // 4
                    for t in req.get("tools") or []},
          "system": sum(len(text_of(m)) for m in messages
                        if m.get("role") == "system") // 4,
          "roles": [(m.get("role"), text_of(m)[:70]) for m in messages
                    if m.get("role") != "system"][-6:],
        }) + "\n")
    time.sleep(think)
    if not req.get("stream"):
      self.reply_whole(model, text, calls, usage, headers)
    else:
      self.reply_stream(model, text, calls, usage, headers, (2, 7))

  def reply_whole(self, model, text, calls, usage, headers):
    message = {"role": "assistant", "content": text or None}
    if calls:
      message["tool_calls"] = [{
        "id": c["id"], "type": "function",
        "function": {"name": c["name"], "arguments": json.dumps(c["args"])},
      } for c in calls]
    body = json.dumps({
      "id": "chatcmpl-demo", "object": "chat.completion", "model": model,
      "choices": [{"index": 0, "message": message,
                   "finish_reason": "tool_calls" if calls else "stop"}],
      "usage": usage,
    }).encode()
    self.send_response(200)
    self.send_header("Content-Type", "application/json")
    self.send_header("Content-Length", str(len(body)))
    for k, v in headers.items():
      self.send_header(k, v)
    self.end_headers()
    self.wfile.write(body)

  def reply_stream(self, model, text, calls, usage, headers, size):
    self.send_response(200)
    self.send_header("Content-Type", "text/event-stream")
    self.send_header("Cache-Control", "no-cache")
    self.send_header("Connection", "close")
    for k, v in headers.items():
      self.send_header(k, v)
    self.end_headers()

    def send(delta=None, finish=None, extra=None):
      chunk = {"id": "chatcmpl-demo", "object": "chat.completion.chunk",
               "model": model, "choices": []}
      if delta is not None or finish:
        chunk["choices"] = [{"index": 0, "delta": delta or {},
                             "finish_reason": finish}]
      chunk.update(extra or {})
      self.wfile.write(f"data: {json.dumps(chunk)}\n\n".encode())
      self.wfile.flush()

    send({"role": "assistant", "content": ""})
    for piece, pause in chunks(text, zlib.crc32(text.encode()), size):
      send({"content": piece})
      time.sleep(pause)
    for i, c in enumerate(calls):
      args = json.dumps(c["args"])
      send({"tool_calls": [{"index": i, "id": c["id"], "type": "function",
                            "function": {"name": c["name"],
                                         "arguments": ""}}]})
      for k in range(0, len(args), 24):
        send({"tool_calls": [{"index": i,
                              "function": {"arguments": args[k:k + 24]}}]})
        time.sleep(0.004)
    send({}, finish="tool_calls" if calls else "stop")
    send(extra={"usage": usage})
    self.wfile.write(b"data: [DONE]\n\n")
    self.wfile.flush()
    self.close_connection = True

def main():
  parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
  parser.add_argument("--port", type=int, default=0)
  parser.add_argument("--port-file", help="write the port to this file")
  parser.add_argument("--log", help="append each request's kind and step "
                                    "to this file")
  args = parser.parse_args()
  LOG[0] = args.log
  server = ThreadingHTTPServer(("127.0.0.1", args.port), Handler)
  server.daemon_threads = True
  if args.port_file:
    with open(args.port_file, "w") as f:
      f.write(f"{server.server_address[1]}\n")
  server.serve_forever()

if __name__ == "__main__":
  main()
