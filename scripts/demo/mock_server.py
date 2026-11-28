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
EVAL_ANSWER = """\
Let **`ast`** parse it into a tree and walk only the parts you allow:

```python
import ast, operator as op

OPS = {ast.Add: op.add, ast.Sub: op.sub,
       ast.Mult: op.mul, ast.Div: op.truediv}

def calc(expr: str) -> float:
    def ev(node):
        if isinstance(node, ast.Constant):
            return node.value
        if isinstance(node, ast.BinOp):
            return OPS[type(node.op)](ev(node.left), ev(node.right))
        raise ValueError("that is not maths, that is poultry")
    return ev(ast.parse(expr, mode="eval").body)
```

- `ast.parse` only builds the tree, it never runs anything
- precedence comes for free: `calc("2 + 3 * 4")` is `14`
"""

FIX_ANSWER = """\
Fixed: `//` is *floor* division, so `divide(7, 2)` came out as **3**. \
Plain `/` gives `3.5`, and the test passes.
"""

HATCHED_ANSWER = """\
**docs** is on it, in its own copy of the project. Press Alt+1 to watch \
it, or just keep chatting.
"""

REMEMBERED_ANSWER = """\
Noted, for this and every later chat. I will keep the puns \
*eggs*-tremely short.
"""

# The helper's first change, and the one it is asked for while it works.
README_OLD = "A tiny calculator for the terminal.\n"
README_NEW = """\
A tiny calculator for the terminal.

## Usage

```sh
python -m calc "2 + 3 * 4"    # 14
```
"""
JOKE_OLD = "python -m calc \"2 + 3 * 4\"    # 14\n```\n"
JOKE_NEW = """\
python -m calc "2 + 3 * 4"    # 14
```

Why did the chicken learn maths? To count its eggs *before* they hatch.
"""

# Seconds before the first chunk of an answer: long enough for the
# spinner to show on the first answer, short on tool rounds.
THINK_FIRST = 1.6
THINK_TOOLS = 0.6
THINK_ANSWER = 0.8
# The helper takes its time, so it is still busy when the tape opens its
# view and sends it a message, and its silly verb is on screen meanwhile.
THINK_HELPER = 1.8

_spend_lock = threading.Lock()
_spend = [SPEND_START]

def call(name, args, n):
  return {"id": f"call_{name}_{n}", "name": name, "args": args}

def text_of(message):
  content = message.get("content") or ""
  if isinstance(content, list):
    return " ".join(p.get("text", "") for p in content)
  return content

def first_user(messages):
  """The first user message: a helper's task."""
  for m in messages:
    if m.get("role") == "user":
      return text_of(m)
  return ""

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

def main_session(user, tail):
  """The next step of the main chat: (think seconds, text, tool calls)."""
  calls = last_calls(tail)
  low = user.lower()
  if not calls:
    if "remember" in low:
      return THINK_TOOLS, "", [call("remember", {
        "name": "likes-chicken-puns",
        "description": "Wants a chicken pun in every answer",
        "body": "The user asked for a chicken pun in every answer. Keep "
                "them short.",
        "kind": "user",
        "importance": 2,
        "region": "global",
      }, 1)]
    if "fail" in low:
      return THINK_TOOLS, "", [
        call("read_file", {"path": "tests/test_ops.py"}, 1),
        call("read_file", {"path": "calc/ops.py"}, 2),
      ]
    if "helper" in low or "hatch" in low:
      return THINK_TOOLS, "", [call("spawn_agent", {
        "name": "docs",
        "short_name": "docs",
        "task": "Add a Usage section with one example to README.md. "
                "Change no other file.",
      }, 1)]
    return THINK_FIRST, EVAL_ANSWER, []
  if calls == ["read_file", "read_file"]:
    return THINK_TOOLS, "", [call("edit_file", {
      "path": "calc/ops.py",
      "old_text": "  return a // b\n",
      "new_text": "  return a / b\n",
    }, 3)]
  if calls == ["edit_file"]:
    return THINK_ANSWER, FIX_ANSWER, []
  if calls == ["spawn_agent"]:
    return THINK_ANSWER, HATCHED_ANSWER, []
  if calls == ["remember"]:
    return THINK_ANSWER, REMEMBERED_ANSWER, []
  return THINK_ANSWER, "Done.", []

def helper_session(messages, user, tail):
  """The next step of a helper agent: its task first, then the message the
  tape sends it while it works."""
  calls = last_calls(tail)
  if user == first_user(messages):
    if not calls:
      return THINK_HELPER, "", [call("read_file", {"path": "README.md"}, 1)]
    if calls == ["read_file"]:
      return THINK_HELPER, "", [call("edit_file", {
        "path": "README.md", "old_text": README_OLD, "new_text": README_NEW,
      }, 2)]
    return THINK_HELPER, "Added a Usage section to README.md.", []
  if not calls:
    return THINK_TOOLS, "", [call("edit_file", {
      "path": "README.md", "old_text": JOKE_OLD, "new_text": JOKE_NEW,
    }, 3)]
  return THINK_ANSWER, "Done: the README now ends with a joke. *Bawk.*", []

def chunks(text, seed):
  """`text` in pieces of 2 to 7 characters, the same pieces every time."""
  rng = random.Random(seed)
  i = 0
  while i < len(text):
    n = rng.randint(2, 7)
    yield text[i:i + n], rng.uniform(0.012, 0.026)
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
      think, text, calls = helper_session(messages, user, tail)
    else:
      think, text, calls = main_session(user, tail)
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
