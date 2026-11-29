#!/usr/bin/env python3
"""How details fare over repeated compactions, live with a model.

The session comes from the Rust test `measure_repeated_compactions`
(crates/chook-core/src/context/tests.rs): a first phase of 60 turns with
30 planted details, then later phases of 20 turns each (6 more details in
the first three). Write it with

  CHOOK_TEST_WRITE_PHASES=WORK/data cargo test -p chook-core --lib \
    measure_repeated_compactions -- --ignored

then run

  scripts/measure/compaction-decay.py CHOOK WORK [CYCLES]

With CHOOK_DECAY_CONFIG naming a config file with the provider, that file
is copied into WORK twice, with automatic recall on and off, and all
three ways below are measured. Without it, chook's own config file is
used as it is (read only) and only (a) and (c) are measured, (a) without
the archive. Saved conversations and the archive go to WORK only. The
provider and model are taken from CHOOK_DECAY_ARGS (default "-p anthropic
-m claude-haiku-5-5").

Each cycle adds the next phase (from cycle 2 on), compacts with
`session/compact` (the model writes the summary from the previous summary
and the new turns) and asks every detail planted in the summarized part,
each on its own, in three ways at once: (a) the summary only (a chat
without tools, no recall), (b) with search_conversation and read_turn,
(c) with those and automatic recall. Answers count as right (the value is
in them), "unknown" (the model says it does not know) or wrong. Results go
to WORK/decay.json; a table is printed.
"""

import json
import os
import shutil
import subprocess
import sys
import threading

SUFFIX = (" Answer in one short line. If you cannot find it in the "
          "conversation or with your tools, answer exactly UNKNOWN.")
UNKNOWN = ("unknown", "don't know", "do not know", "can't find",
           "cannot find", "couldn't find", "could not find", "no record",
           "not mentioned", "don't have", "isn't in", "is not in",
           "no information", "not in the conversation")

class Serve:
  """`chook serve --stdio`, one JSON-RPC message per line."""

  def __init__(self, chook, cwd, env, args):
    self.p = subprocess.Popen(
      [chook, "serve", "--stdio"] + args, cwd=cwd, env=env,
      stdin=subprocess.PIPE, stdout=subprocess.PIPE,
      stderr=subprocess.DEVNULL, text=True, bufsize=1)
    self.n = 0
    reply = self.call("initialize",
                      {"protocol_version": 1, "list_models": False})
    assert "result" in reply, reply

  def call(self, method, params=None):
    self.n += 1
    self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.n,
      "method": method, "params": params or {}}) + "\n")
    self.p.stdin.flush()
    while True:
      line = self.p.stdout.readline()
      if not line:
        raise SystemExit("chook serve stopped")
      m = json.loads(line)
      if m.get("id") == self.n:
        return m

  def turn(self, text):
    self.n += 1
    self.p.stdin.write(json.dumps({"jsonrpc": "2.0", "id": self.n,
      "method": "turn/send", "params": {"text": text}}) + "\n")
    self.p.stdin.flush()
    answer, tools, recalled = "", [], []
    while True:
      line = self.p.stdout.readline()
      if not line:
        raise SystemExit("chook serve stopped")
      m = json.loads(line)
      if m.get("method") != "event":
        continue
      e = m["params"]
      if e["type"] == "assistant_delta":
        answer += e["text"]
      elif e["type"] == "tool_finished" and e.get("tool"):
        tools.append(e["tool"])
      elif e["type"] == "context_recalled":
        recalled.extend(e["messages"])
      elif e["type"] == "turn_finished":
        return answer, tools, recalled, e["usage"].get("cost") or 0.0

  def close(self):
    try:
      self.call("shutdown")
    except SystemExit:
      pass
    self.p.wait(timeout=30)

def grade(answer, expected):
  low = answer.lower()
  if expected.lower() in low:
    return "right"
  if any(u in low for u in UNKNOWN):
    return "unknown"
  return "wrong"

def in_summary(summary, fact):
  low = summary.lower()
  if fact["answer"].lower() in low:
    return "kept"
  if fact["subject"].lower() in low:
    return "mentioned"
  return "dropped"

def main():
  chook, work = sys.argv[1], os.path.abspath(sys.argv[2])
  cycles = int(sys.argv[3]) if len(sys.argv) > 3 else 8
  base = os.environ.get("CHOOK_DECAY_CONFIG")
  args = os.environ.get("CHOOK_DECAY_ARGS",
                        "-p anthropic -m claude-haiku-5-5").split()
  data = os.path.join(work, "data")
  convs = os.path.join(data, "conversations")
  cid = [f[:-5] for f in os.listdir(convs) if f.endswith(".json")][0]
  conv_path = os.path.join(convs, cid + ".json")
  phases = json.load(open(os.path.join(data, "phases.json")))
  facts = json.load(open(os.path.join(data, "questions.json")))
  configs = {"norecall": None, "recall": None}
  if base:
    provider = open(base).read()
    for name, recall in (("recall", "true"), ("norecall", "false")):
      path = os.path.join(work, name + ".toml")
      fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
      os.write(fd, (provider + f"\n[context]\nauto_recall = {recall}\n"
                    "auto_compact = false\n").encode())
      os.close(fd)
      configs[name] = path
  project = os.path.join(work, "project")
  os.makedirs(project, exist_ok=True)

  def env(config, data_dir):
    e = dict(os.environ)
    e.update(CHOOK_DATA_DIR=data_dir, CHOOK_NO_UPDATE_CHECK="1")
    if config:
      e["CHOOK_CONFIG"] = config
    return e

  conditions = [
    ("a", "summary only", "norecall", ["--chat"]),
    ("b", "summary + tools", "norecall", ["--mode", "plan"]),
    ("c", "summary + tools + recall", "recall", ["--mode", "plan"]),
  ]
  if not base:
    # Without a config of its own, recall cannot be switched off: (a)
    # runs without the archive (nothing to recall), (b) is left out.
    conditions = [conditions[0], conditions[2]]
  results, cost = [], 0.0
  lock = threading.Lock()
  for cycle in range(1, cycles + 1):
    conv = json.load(open(conv_path))
    if cycle > 1:
      conv["messages"].extend(phases[cycle - 2])
      json.dump(conv, open(conv_path, "w"))
    s = Serve(chook, project, env(configs["norecall"], data), args +
              ["--mode", "plan"])
    assert "result" in s.call("session/resume", {"id": cid})
    done = s.call("session/compact", {})["result"]
    cost += s.call("status")["result"].get("session_cost") or 0.0
    s.close()
    summary = done.get("summary") or ""
    upto = done["at"]
    asked = [f for f in facts if 0 < f["message"] <= upto]
    snapshot = os.path.join(work, f"cycle{cycle}")
    shutil.rmtree(snapshot, ignore_errors=True)
    shutil.copytree(convs, os.path.join(snapshot, "conversations"))
    row = {"cycle": cycle, "summary_chars": len(summary),
           "tokens_before": done["tokens_before"],
           "tokens_after": done["tokens_after"], "summarized": upto,
           "facts": {}, "conditions": {}}
    for f in asked:
      row["facts"][f["question"]] = {"summary": in_summary(summary, f)}

    def run(key, config, extra):
      nonlocal cost
      own = os.path.join(work, f"run-{key}")
      shutil.rmtree(own, ignore_errors=True)
      shutil.copytree(snapshot, own)
      if key == "a" and not base:
        shutil.rmtree(os.path.join(own, "conversations", cid + ".archive"))
      own_conv = os.path.join(own, "conversations", cid + ".json")
      saved = open(own_conv).read()
      s = Serve(chook, project, env(configs[config], own), args + extra)
      counts = {"right": 0, "wrong": 0, "unknown": 0}
      for f in asked:
        open(own_conv, "w").write(saved)
        s.call("session/new")
        assert "result" in s.call("session/resume", {"id": cid})
        answer, tools, recalled, c = s.turn(f["question"] + SUFFIX)
        with lock:
          cost += c
        g = grade(answer, f["answer"])
        counts[g] += 1
        row["facts"][f["question"]][key] = {
          "grade": g, "answer": answer.strip()[:200], "tools": tools,
          "recalled": recalled}
      s.close()
      row["conditions"][key] = counts

    threads = [threading.Thread(target=run, args=(k, cfg, extra))
               for k, _, cfg, extra in conditions]
    for t in threads:
      t.start()
    for t in threads:
      t.join()
    results.append(row)
    json.dump(results, open(os.path.join(work, "decay.json"), "w"),
              indent=1)
    kept = sum(1 for v in row["facts"].values() if v["summary"] == "kept")
    line = " | ".join(
      "{right}/{wrong}/{unknown}".format(**row["conditions"][k])
      for k, _, _, _ in conditions)
    print(f"cycle {cycle}: {len(asked)} asked, summary {len(summary)} "
          f"chars ({kept} values kept) | a, b, c right/wrong/unknown: "
          f"{line} | spent so far ${cost:.3f}", flush=True)
  print(f"total spent: ${cost:.3f}")

if __name__ == "__main__":
  main()
