#!/usr/bin/env python3
"""A small reference client for `chook serve --stdio` (standard library only).

Starts chook's engine as a child process, initializes it, sends one message
per argument (one turn each), prints the streamed answer on stdout and the
other events on stderr, and answers approval requests: by asking on the
terminal, or as --approve says. See docs/protocol.md.

Usage:
  scripts/serve-client.py [--chook PATH] [--approve ask|yes|no]
                          [--helper NAME:TEXT] MESSAGE... [-- SERVE-ARGS...]

Example:
  scripts/serve-client.py "what is in this folder?" -- --mode ask
"""
import argparse
import json
import subprocess
import sys
import threading


class Client:
  """One chook serve process and its JSON-RPC stream."""

  def __init__(self, chook, serve_args):
    self.proc = subprocess.Popen(
      [chook, "serve", "--stdio", *serve_args],
      stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True,
      encoding="utf-8", bufsize=1)
    self.next_id = 1
    self.lock = threading.Lock()

  def send(self, method, params=None):
    """Sends a request and returns its id."""
    with self.lock:
      rid = self.next_id
      self.next_id += 1
      msg = {"jsonrpc": "2.0", "id": rid, "method": method}
      if params is not None:
        msg["params"] = params
      self.proc.stdin.write(json.dumps(msg) + "\n")
      self.proc.stdin.flush()
      return rid

  def messages(self):
    """Yields every message the server sends."""
    for line in self.proc.stdout:
      if line.strip():
        yield json.loads(line)

  def wait_response(self, rid, on_event):
    for msg in self.messages():
      if msg.get("id") == rid and "method" not in msg:
        if "error" in msg:
          raise RuntimeError(msg["error"]["message"])
        return msg["result"]
      if msg.get("method") == "event":
        on_event(msg["params"])
    raise RuntimeError("chook serve stopped")


def note(text):
  print(text, file=sys.stderr, flush=True)


def ask_terminal(question):
  """Asks on the terminal itself, so that it works with piped stdin too."""
  if sys.platform == "win32":
    with open("CONOUT$", "w", encoding="utf-8") as out:
      out.write(question)
      out.flush()
    with open("CONIN$", "r", encoding="utf-8") as console:
      return console.readline()
  with open("/dev/tty", "r+", encoding="utf-8") as tty:
    tty.write(question)
    tty.flush()
    return tty.readline()


def approve(event, mode):
  """The decision for an approval request."""
  note(f"\n[approval] {event['title']}: {event['summary']}")
  if event.get("diff"):
    note(event["diff"].rstrip())
  if mode == "yes":
    return "yes", None
  if mode == "no":
    return "no", "declined by the reference client"
  try:
    answer = ask_terminal(f"{event['verb']} [y/n] ").strip().lower()
  except OSError:
    return "unavailable", None
  return ("yes", None) if answer in ("y", "yes") else ("no", None)


def run_turn(client, text, approve_mode):
  """Sends one message and follows its events until turn_finished."""
  client.send("turn/send", {"text": text})
  wrote = False
  for msg in client.messages():
    if msg.get("method") != "event":
      if "error" in msg:
        note(f"[error] {msg['error']['message']}")
      continue
    e = msg["params"]
    kind = e["type"]
    if kind == "assistant_delta":
      print(e["text"], end="", flush=True)
      wrote = True
    elif kind == "request_finished":
      if wrote:
        print(flush=True)
      wrote = False
    elif kind == "tool_finished":
      parts = [p for p in (e.get("title"), e.get("detail")) if p]
      note(f"[{e['outcome']}] {' · '.join(parts)}")
    elif kind == "approval_requested":
      decision, reason = approve(e, approve_mode)
      client.send("approval/answer",
                  {"id": e["id"], "decision": decision, "reason": reason})
    elif kind == "notice":
      note(f"[{e['kind']}] {e['text']}")
    elif kind == "helper_update" and e.get("text"):
      note(f"[helper {e['name']}] {e['text']}")
    elif kind == "turn_finished":
      u = e["usage"]
      note(f"[turn {e['outcome']}] {u.get('prompt_tokens')}→"
           f"{u.get('completion_tokens')} tokens, cost {u.get('cost')}, "
           f"{u['elapsed_ms']} ms")
      return e
  raise RuntimeError("chook serve stopped during the turn")


def main():
  if sys.platform == "win32":
    # Piped output would otherwise be in the ANSI code page, which cannot
    # hold most of what a model writes.
    sys.stdout.reconfigure(encoding="utf-8")
    sys.stderr.reconfigure(encoding="utf-8")
  argv = sys.argv[1:]
  serve_args = []
  if "--" in argv:
    i = argv.index("--")
    argv, serve_args = argv[:i], argv[i + 1:]
  parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
  parser.add_argument("--chook", default="chook")
  parser.add_argument("--approve", choices=["ask", "yes", "no"],
                      default="ask")
  parser.add_argument("messages", nargs="+")
  args = parser.parse_args(argv)

  client = Client(args.chook, serve_args)
  init = client.wait_response(
    client.send("initialize", {"protocol_version": 1,
                               "client_name": "serve-client.py"}),
    lambda e: None)
  status = init["status"]
  note(f"[init] chook {init['server_version']} · {status['model']} via "
       f"{status['provider']} · mode {status['mode']} · "
       f"{init['sandbox']['lock']} · {len(init['models'])} models")
  failed = False
  for text in args.messages:
    summary = run_turn(client, text, args.approve)
    failed |= summary["outcome"] == "error"
  client.wait_response(client.send("shutdown"), lambda e: None)
  client.proc.wait(timeout=30)
  sys.exit(1 if failed else 0)


if __name__ == "__main__":
  main()
