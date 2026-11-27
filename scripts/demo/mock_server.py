#!/usr/bin/env python3
"""A scripted, OpenAI-compatible model server for recording chook's demo.

It answers like a real gateway would: answers stream in small chunks with
natural pacing, every answer ends with a usage chunk and a small cost, and
the LiteLLM budget headers report a made-up budget. The conversation is
scripted (see demo.tape): which answer comes next is decided only by the
content of the request, so the same tape always gives the same recording.

Helper agents (chook processes started by the supervisor) talk to the same
server. They are told apart from the main session by their tools: helpers
cannot start helpers, so their requests have no `spawn_agent` tool.

Usage: mock_server.py [--port PORT] [--port-file FILE]
Standard library only.
"""

import argparse
import json
import random
import re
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

# The first answer of the demo: short, with a highlighted code block.
RUST_ANSWER = """\
Wrap the file in a **`BufReader`** and walk over its `lines()`:

```rust
use std::fs::File;
use std::io::{BufRead, BufReader};

fn main() -> std::io::Result<()> {
    let file = File::open("eggs.txt")?;
    for line in BufReader::new(file).lines() {
        println!("{}", line?);
    }
    Ok(())
}
```

- `lines()` strips the newline, and reads lazily: big files are fine
- each line is a `Result`, so invalid UTF-8 is an error, not a panic
"""

FIX_ANSWER = """\
Found it: `laying_days` counted the **nights** between the two dates, so \
1 to 7 November came out as `6`. Counting the start day as well fixes it, so \
the test should pass again.
"""

HATCHED_ANSWER = """\
Two chicks are on it, each in its own copy of the project: \
`henhouse-readme` and `henhouse-date-check`. Say the word and I will \
review their work and ask you before anything is merged.
"""

MERGED_ANSWER = """\
Both chicks are home and merged:

- **README.md** now has a Usage section with an example run
- **cli.py** refuses an end date before the start date, with a clear message
"""

README_OLD = "Egg bookkeeping for a small backyard flock.\n"
README_NEW = """\
Egg bookkeeping for a small backyard flock.

## Usage

```sh
python -m henhouse.cli 42 2026-11-01 2026-11-07
```

Prints the laying days and the average number of eggs per day.
"""

CLI_OLD = "  end = date.fromisoformat(argv[2])\n"
CLI_NEW = """\
  end = date.fromisoformat(argv[2])
  if end < start:
    sys.exit("henhouse: the end date is before the start date")
"""

# Seconds before the first chunk of an answer: long enough for the
# spinner to show on the first answer, short on tool rounds.
THINK_FIRST = 2.2
THINK_TOOLS = 0.7
THINK_ANSWER = 0.9

_spend_lock = threading.Lock()
_spend = [SPEND_START]

def call(name, args, n):
  return {"id": f"call_{name}_{n}", "name": name, "args": args}

def text_of(message):
  content = message.get("content") or ""
  if isinstance(content, list):
    return " ".join(p.get("text", "") for p in content)
  return content

def tail_after_last_user(messages):
  """The messages after the last user message, and that message."""
  for i in range(len(messages) - 1, -1, -1):
    if messages[i].get("role") == "user":
      return text_of(messages[i]), messages[i + 1:]
  return "", messages

def last_calls(tail):
  """Names of the tool calls in the last assistant message of `tail`."""
  for m in reversed(tail):
    if m.get("role") == "assistant" and m.get("tool_calls"):
      return [c["function"]["name"] for c in m["tool_calls"]]
  return []

def helper_names(messages):
  """Workspace names from the results of spawn_agent."""
  names = []
  for m in messages:
    if m.get("role") == "tool":
      found = re.search(r"Helper `([a-z0-9_-]+)`", text_of(m))
      if found and found.group(1) not in names:
        names.append(found.group(1))
  return names

def main_session(messages, user, tail):
  """The next step of the main chat: (think seconds, text, tool calls)."""
  calls = last_calls(tail)
  names = helper_names(messages)
  if not calls:
    low = user.lower()
    if "merge" in low:
      return THINK_TOOLS, "", [call("wait_agents", {}, 3)]
    if "test" in low and "fail" in low:
      return THINK_TOOLS, "", [
        call("read_file", {"path": "tests/test_coop.py"}, 1),
        call("read_file", {"path": "henhouse/coop.py"}, 2),
      ]
    if "chick" in low or "helper" in low:
      return THINK_TOOLS, "", [
        call("spawn_agent", {
          "name": "readme",
          "task": "Add a short Usage section to README.md, right below "
                  "the first paragraph, with one example run of "
                  "`python -m henhouse.cli EGGS START END`. Change no "
                  "other file.",
        }, 1),
        call("spawn_agent", {
          "name": "date-check",
          "task": "In henhouse/cli.py, exit with a clear message when "
                  "the end date is before the start date. Change no "
                  "other file.",
        }, 2),
      ]
    return THINK_FIRST, RUST_ANSWER, []
  if calls == ["read_file", "read_file"]:
    return THINK_TOOLS, "", [call("edit_file", {
      "path": "henhouse/coop.py",
      "old_text": "  return (end - start).days\n",
      "new_text": "  return (end - start).days + 1\n",
    }, 3)]
  if calls == ["edit_file"]:
    return THINK_ANSWER, FIX_ANSWER, []
  if calls == ["spawn_agent", "spawn_agent"]:
    return THINK_ANSWER, HATCHED_ANSWER, []
  if calls == ["wait_agents"]:
    return THINK_TOOLS, "", [
      call("agent_diff", {"name": n}, 4 + i) for i, n in enumerate(names)
    ]
  if calls[0] == "agent_diff":
    return THINK_TOOLS, "", [
      call("request_merge", {"name": n}, 6 + i) for i, n in enumerate(names)
    ]
  if calls[0] == "request_merge":
    return THINK_ANSWER, MERGED_ANSWER, []
  return THINK_ANSWER, "Done.", []

def helper_session(task, tail):
  """The next step of a helper agent."""
  readme = "README" in task
  path = "README.md" if readme else "henhouse/cli.py"
  # The two helpers take a different time, so they finish one by one.
  think = 0.9 if readme else 1.4
  calls = last_calls(tail)
  if not calls:
    return think, "", [call("read_file", {"path": path}, 1)]
  if calls == ["read_file"]:
    old, new = (README_OLD, README_NEW) if readme else (CLI_OLD, CLI_NEW)
    return think, "", [call("edit_file", {
      "path": path, "old_text": old, "new_text": new,
    }, 2)]
  if readme:
    return think, "Added a Usage section with an example to README.md.", []
  return think, "cli.py now exits with a message if END is before START.", []

def chunks(text, seed):
  """`text` in pieces of 2 to 7 characters, the same pieces every time."""
  rng = random.Random(seed)
  i = 0
  while i < len(text):
    n = rng.randint(2, 7)
    yield text[i:i + n], rng.uniform(0.018, 0.038)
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
    if tools and "spawn_agent" not in tools and "read_file" in tools:
      think, text, calls = helper_session(user, tail)
    else:
      think, text, calls = main_session(messages, user, tail)
    prompt_tokens = sum(len(text_of(m)) for m in messages) // 4 + 180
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
    time.sleep(think)
    if not req.get("stream"):
      self.reply_whole(model, text, calls, usage, headers)
    else:
      self.reply_stream(model, text, calls, usage, headers)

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

  def reply_stream(self, model, text, calls, usage, headers):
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
    for piece, pause in chunks(text, zlib.crc32(text.encode())):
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
  args = parser.parse_args()
  server = ThreadingHTTPServer(("127.0.0.1", args.port), Handler)
  server.daemon_threads = True
  if args.port_file:
    with open(args.port_file, "w") as f:
      f.write(f"{server.server_address[1]}\n")
  server.serve_forever()

if __name__ == "__main__":
  main()
