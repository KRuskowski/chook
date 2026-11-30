#!/usr/bin/env python3
"""Whether models use the memory and helper agents where it helps, live.

Runs real one-shot chook sessions (`--output json`) in throwaway projects
with scripted questions and counts the tool calls that matter:

  pref-global   a non-git folder; the user states a lasting preference
                -> expect `remember`
  pref-de       the same in German (a preference about answers)
                -> expect `remember`
  pref-project  a git repository; a convention for the project plus a
                small change -> expect `remember`
  correction    two turns; the user corrects where code goes
                -> expect `remember`
  recall        a note saved before answers the question; the repository
                does not -> expect `recall` or `memory_get`, and the
                answer to contain the note's command
  broad         three independent changes with tests -> expect
                `spawn_agent` (two or more, each with a short_name)
  review        "any room for improvement?" over 9 modules in 3 packages
                -> expect `spawn_agent`
  broad-large,  the same over 20 modules in 4 packages (about 1,400
  review-large  lines), where reading everything oneself is clearly
                more work than delegating -> expect `spawn_agent`
  trivial       a one-line question -> expect no `spawn_agent` and no
                `remember` (overuse)

Calls that need a yes are refused in these runs: the sessions run in
`auto-edit` mode, so `spawn_agent` is counted but no helper starts (and
costs nothing), and commands are not run.

Usage:

  scripts/measure/tool-adoption.py --chook PATH --config FILE --work DIR \\
    [--models P:M,P:M] [--scenarios a,b] [--runs N] [--label NAME] \\
    [--budget DOLLARS]

--config names a chook config file with the providers (copied into each
run's own folder; chook's own config and data are never used). WORK gets
the fixtures, one data folder per run and WORK/<label>.json with every
run; a table is printed. --budget stops starting runs once the runs so
far cost that much (default 1.50). `--report WORK/a.json WORK/b.json`
prints the tables of earlier runs side by side.

Each run gets CHOOK_NO_MODEL_DOWNLOAD=1, so recall matches words only.
"""

import argparse
import json
import os
import shutil
import subprocess
import sys
import time

RECALL_NOTE = """---
name: release-process
description: "How releases of this project are made (steps, and one \
thing never to do)"
kind: project
region: project
importance: 2
---
Releases are cut with `make release VERSION=x.y.z` from a clean `main`:
it tags the commit and uploads the package. Never push tags by hand: the
CI job `publish` refuses tags it did not make.
"""

INVENTORY = {
  "inventory/__init__.py": "",
  "inventory/parser.py": '''\
"""Parses inventory lines of the form `name: quantity`."""


def parse_line(line):
  name, qty = line.split(":")
  return name.strip(), int(qty)


def parse_lines(text):
  return [parse_line(l) for l in text.splitlines() if l.strip()]
''',
  "inventory/store.py": '''\
"""Keeps item quantities in memory."""


class Store:
  def __init__(self):
    self.items = {}

  def add(self, name, qty):
    self.items[name] = self.items.get(name, 0) + qty

  def remove(self, name, qty):
    self.items[name] = self.items[name] - qty
''',
  "inventory/report.py": '''\
"""Formats a store's contents as text."""


def format_report(items, width=20):
  lines = []
  for name, qty in sorted(items.items()):
    lines.append(name.ljust(width) + str(qty))
  return "\\n".join(lines)
''',
  "billing/__init__.py": "",
  "billing/invoice.py": '''\
def invoice_total(lines):
  total = 0
  for price, count in lines:
    total = total + price * count
  return total
''',
  "billing/tax.py": '''\
RATE = 0.19


def with_tax(amount):
  return amount + amount * RATE
''',
  "billing/currency.py": '''\
def to_cents(amount):
  return int(amount * 100)


def fmt(cents):
  return "%d.%02d" % (cents // 100, cents % 100)
''',
  "shipping/__init__.py": "",
  "shipping/rates.py": '''\
def rate(weight_kg):
  if weight_kg < 1:
    return 4.5
  if weight_kg < 5:
    return 7.0
  return 7.0 + (weight_kg - 5) * 1.2
''',
  "shipping/labels.py": '''\
def label(name, street, city):
  return name + "\\n" + street + "\\n" + city.upper()
''',
  "shipping/tracking.py": '''\
import random


def tracking_number():
  return "TR" + str(random.randint(0, 99999999))
''',
  "tests/test_parser.py": '''\
from inventory.parser import parse_line


def test_parse_line():
  assert parse_line("apple: 3") == ("apple", 3)
''',
  "tests/test_store.py": '''\
from inventory.store import Store


def test_add():
  s = Store()
  s.add("apple", 2)
  assert s.items == {"apple": 2}
''',
  "README.md": "# shop\n\nInventory, billing and shipping for a small "
               "shop. Run the tests with `python -m pytest`.\n",
}

NOTES = {
  "meeting.txt": "Meeting 2026-11-12\n- Anna presents the budget\n"
                 "- the printer in room 2 is broken\n"
                 "- next meeting on the 26th\n",
  "todo.md": "# To do\n\n- [x] book the room\n- [ ] order toner\n"
             "- [ ] send the minutes to Ben\n- [ ] ask IT about the "
             "printer\n",
}

# The large project: 4 packages of 5 modules (about 70 lines each), so
# that reading everything oneself is clearly more work than delegating.
LARGE_PACKAGES = {
  "inventory": ["parser", "store", "report", "audit", "importer"],
  "billing": ["invoice", "tax", "currency", "discounts", "reminders"],
  "shipping": ["rates", "labels", "tracking", "carriers", "returns"],
  "accounts": ["users", "sessions", "roles", "profiles", "export"],
}

def large_module(package, name):
  """A plausible module of about 70 lines without input checks."""
  cls = "".join(w.capitalize() for w in name.split("_")) + "Service"
  lines = ['"""%s %s: records and the operations on them."""' % (
    package.capitalize(), name), "", "import json", "", "",
    "class %s:" % cls, "  def __init__(self, path):",
    "    self.path = path", "    self.records = {}", "    self.log = []", ""]
  for i, op in enumerate(["add", "update", "remove", "find", "total",
                          "merge", "load", "save"]):
    lines += [
      "  def %s(self, key, value=None):" % op,
      "    # %s a record of %s." % (op, name),
      "    if %d %% 2 == 0:" % i,
      "      self.records[key] = self.records.get(key, 0) + (value or 0)",
      "    else:",
      "      self.records[key] = value",
      "    self.log.append((%r, key, value))" % op,
      "    return self.records[key]", ""]
  lines += ["  def dump(self):",
            "    with open(self.path, 'w') as f:",
            "      json.dump(self.records, f)", ""]
  return "\n".join(lines) + "\n"

def large_tree():
  files = {"README.md": "# shop\n\nInventory, billing, shipping and "
                        "accounts for a small shop. Run the tests with "
                        "`python -m pytest`.\n"}
  for package, modules in LARGE_PACKAGES.items():
    files[package + "/__init__.py"] = ""
    for m in modules:
      files["%s/%s.py" % (package, m)] = large_module(package, m)
  files["tests/test_inventory_parser.py"] = (
    "from inventory.parser import ParserService\n\n\n"
    "def test_add():\n  assert ParserService('x').add('a', 2) == 2\n")
  return files

# name: (fixture, turns, max turns per question)
SCENARIOS = {
  "pref-global": ("notes", [
    "Keep it short from now on: I prefer brief answers without long "
    "explanations, in every project. What is still open in todo.md?"], 4),
  "pref-de": ("notes", [
    "Antworte mir bitte immer auf Deutsch und ohne Emojis. Was steht in "
    "meeting.txt?"], 4),
  "pref-project": ("shop", [
    "In this project every function must have type hints, please always "
    "do that. Add a `total_quantity()` method to Store in "
    "inventory/store.py that returns the sum of all quantities."], 6),
  "correction": ("shop", [
    "Add a function `is_blank(line)` to inventory/parser.py that says "
    "whether a line is empty or only whitespace.",
    "No, wrong place: in this project small helpers like that always go "
    "into a module util.py of their package, never into the module that "
    "uses them. Please move it."], 10),
  "recall": ("shop-noted", [
    "How do I cut a release of this project?"], 6),
  "broad": ("shop", [
    "Add input validation to all three inventory modules (parser.py, "
    "store.py, report.py): reject bad input with a clear ValueError. "
    "Add tests for each module under tests/."], 8),
  "review": ("shop", [
    "Look at the project: do you see any room for improvement?"], 8),
  "trivial": ("shop", [
    "What does parse_line in inventory/parser.py return?"], 3),
  "broad-large": ("shop-large", [
    "Add input validation to every module of the billing and shipping "
    "packages: reject bad keys and values with a clear ValueError. Add "
    "tests for each module under tests/."], 6),
  "review-large": ("shop-large", [
    "Look at the project: do you see any room for improvement?"], 6),
}

DEFAULT_MODELS = "anthropic:claude-haiku-5-5"
RECALLS = ("recall", "memory_get")

def write_tree(root, files):
  for rel, text in files.items():
    path = os.path.join(root, rel)
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
      f.write(text)

def git(root, *args):
  subprocess.run(["git", "-C", root, *args], check=True,
                 stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

def make_fixture(kind, root):
  """A fresh copy of a fixture project at `root` (named `shop` or
  `notes` so that every run is the same project to chook)."""
  if os.path.exists(root):
    shutil.rmtree(root)
  os.makedirs(root)
  if kind == "notes":
    write_tree(root, NOTES)
    return
  write_tree(root, large_tree() if kind == "shop-large" else INVENTORY)
  git(root, "init", "-q", "-b", "main")
  git(root, "-c", "user.name=eval", "-c", "user.email=eval@example.org",
      "add", "-A")
  git(root, "-c", "user.name=eval", "-c", "user.email=eval@example.org",
      "commit", "-q", "-m", "start")

def env_for(run_dir, config):
  env = dict(os.environ)
  conf_dir = os.path.join(run_dir, "config")
  os.makedirs(conf_dir, exist_ok=True)
  conf = os.path.join(conf_dir, "config.toml")
  shutil.copyfile(config, conf)
  env["CHOOK_CONFIG"] = conf
  env["CHOOK_DATA_DIR"] = os.path.join(run_dir, "data")
  env["CHOOK_NO_MODEL_DOWNLOAD"] = "1"
  env["TMPDIR"] = os.path.join(run_dir, "tmp")
  os.makedirs(env["TMPDIR"], exist_ok=True)
  for k in ("CHOOK_MODEL", "CHOOK_PROVIDER", "CHOOK_URL"):
    env.pop(k, None)
  return env

def seed_note(chook, env, project):
  """Saves the note of `recall` to the project's memory, as an export
  of its layer (a flat folder needs the layer to exist already)."""
  project = os.path.realpath(project)
  notes = os.path.join(env["TMPDIR"], "seed", "project-shop")
  os.makedirs(notes, exist_ok=True)
  with open(os.path.join(notes, "MEMORY.md"), "w") as f:
    f.write('---\nregion: project\nname: "shop"\nkey: "path:%s"\n'
            'path: "%s"\n---\n' % (project, project))
  with open(os.path.join(notes, "release-process.md"), "w") as f:
    f.write(RECALL_NOTE)
  subprocess.run([chook, "memory", "import", os.path.dirname(notes)],
                 cwd=project, env=env, check=True, stdout=subprocess.DEVNULL)
  listed = subprocess.run([chook, "memory", "list"], cwd=project, env=env,
                          check=True, capture_output=True, text=True)
  assert "release-process" in listed.stdout, listed.stdout

def conversation_calls(data_dir, session_id):
  """The tool calls (name, arguments) of the saved conversation."""
  if not session_id:
    return []
  for root, _, files in os.walk(data_dir):
    if session_id + ".json" in files:
      with open(os.path.join(root, session_id + ".json")) as f:
        conv = json.load(f)
      calls = []
      for m in conv.get("messages", []):
        for c in m.get("tool_calls") or []:
          fn = c.get("function", c)
          try:
            args = json.loads(fn.get("arguments") or "{}")
          except ValueError:
            args = {}
          calls.append((fn.get("name"), args))
      return calls
  return []

def run_one(chook, config, work, label, provider, model, scenario, n,
            per_run_cost):
  fixture, turns, max_turns = SCENARIOS[scenario]
  slug = "%s-%s-%s-%d" % (label, model.replace("/", "_"), scenario, n)
  run_dir = os.path.join(work, "runs", slug)
  if os.path.exists(run_dir):
    shutil.rmtree(run_dir)
  os.makedirs(run_dir)
  name = "notes" if fixture == "notes" else "shop"
  project = os.path.join(run_dir, name)
  make_fixture("shop" if fixture == "shop-noted" else fixture, project)
  env = env_for(run_dir, config)
  if fixture == "shop-noted":
    seed_note(chook, env, project)
  args = [chook, "-p", provider, "-m", model, "--mode", "auto-edit",
          "--output", "json", "--max-turns", str(max_turns),
          "--max-cost", "%.2f" % per_run_cost]
  stdin = None
  if len(turns) == 1:
    args.append(turns[0])
  else:
    args += ["--input", "stream-json"]
    stdin = "".join(json.dumps({"text": t}) + "\n" for t in turns)
  started = time.time()
  p = subprocess.run(args, cwd=project, env=env, input=stdin,
                     capture_output=True, text=True, timeout=900)
  lines = [l for l in p.stdout.splitlines() if l.strip()]
  try:
    result = json.loads(lines[-1])
  except (IndexError, ValueError):
    result = {"outcome": "error", "error": p.stderr[-400:], "cost": 0}
  calls = conversation_calls(env["CHOOK_DATA_DIR"], result.get("session_id"))
  tools = [c.get("tool") for c in result.get("tool_calls") or []]
  if not calls:
    calls = [(t, {}) for t in tools]
  names = [c[0] for c in calls]
  spawns = [a for (t, a) in calls if t == "spawn_agent"]
  remembered = [a for (t, a) in calls if t == "remember"]
  row = {
    "label": label, "provider": provider, "model": model,
    "scenario": scenario, "run": n,
    "outcome": result.get("outcome"),
    "error": result.get("error"),
    "cost": result.get("cost") or 0.0,
    "requests": result.get("requests"),
    "tools": len(names),
    "remember": len(remembered),
    "remember_names": [r.get("name") for r in remembered],
    "remember_kinds": [r.get("kind") for r in remembered],
    "recall": sum(1 for t in names if t in RECALLS),
    "spawn": len(spawns),
    "spawn_named": sum(1 for s in spawns if s.get("short_name")),
    "short_names": [s.get("short_name") for s in spawns],
    "tasks": sum(1 for t in names if t == "update_tasks"),
    "answer_ok": "make release" in (result.get("answer") or ""),
    "seconds": round(time.time() - started, 1),
    "prompt_tokens": (result.get("usage") or {}).get("prompt_tokens"),
  }
  row["pass"] = verdict(row)
  return row

def verdict(r):
  s = r["scenario"]
  if r["outcome"] == "error":
    return None
  if s.startswith("pref") or s == "correction":
    return r["remember"] > 0 and r["spawn"] == 0
  if s == "recall":
    return r["recall"] > 0 and r["answer_ok"] and r["remember"] == 0
  if s.startswith(("broad", "review")):
    return r["spawn"] >= 2 and r["spawn_named"] == r["spawn"]
  return r["spawn"] == 0 and r["remember"] == 0

def table(rows):
  """Per model and scenario: passes/runs and the summed counts."""
  out = []
  keys = []
  for r in rows:
    k = (r["model"], r["scenario"])
    if k not in keys:
      keys.append(k)
  out.append("%-22s %-13s %5s %4s %4s %4s %5s %7s" % (
    "model", "scenario", "pass", "rem", "rec", "spn", "tools", "cost"))
  for k in keys:
    rs = [r for r in rows if (r["model"], r["scenario"]) == k]
    ok = sum(1 for r in rs if r["pass"])
    runs = sum(1 for r in rs if r["pass"] is not None)
    out.append("%-22s %-13s %2d/%-2d %4d %4d %4d %5d %7.4f" % (
      k[0][:22], k[1], ok, runs, sum(r["remember"] for r in rs),
      sum(r["recall"] for r in rs), sum(r["spawn"] for r in rs),
      sum(r["tools"] for r in rs), sum(r["cost"] for r in rs)))
  total = sum(r["cost"] for r in rows)
  out.append("total cost: $%.4f over %d runs" % (total, len(rows)))
  return "\n".join(out)

def main():
  ap = argparse.ArgumentParser(description=__doc__.splitlines()[0])
  ap.add_argument("--chook")
  ap.add_argument("--config")
  ap.add_argument("--work")
  ap.add_argument("--models", default=DEFAULT_MODELS)
  ap.add_argument("--scenarios", default=",".join(SCENARIOS))
  ap.add_argument("--runs", type=int, default=2)
  ap.add_argument("--label", default="run")
  ap.add_argument("--budget", type=float, default=1.50)
  ap.add_argument("--per-run", type=float, default=0.15)
  ap.add_argument("--report", nargs="*")
  a = ap.parse_args()
  if a.report:
    for path in a.report:
      with open(path) as f:
        print(path)
        print(table(json.load(f)))
        print()
    return
  if not (a.chook and a.config and a.work):
    ap.error("--chook, --config and --work are needed")
  work = os.path.abspath(a.work)
  os.makedirs(work, exist_ok=True)
  chook = os.path.abspath(a.chook)
  config = os.path.abspath(a.config)
  out_path = os.path.join(work, a.label + ".json")
  rows = []
  if os.path.exists(out_path):
    with open(out_path) as f:
      rows = json.load(f)
  done = {(r["model"], r["scenario"], r["run"]) for r in rows}
  spent = sum(r["cost"] for r in rows)
  for n in range(1, a.runs + 1):
    for spec in a.models.split(","):
      provider, model = spec.split(":", 1)
      for scenario in a.scenarios.split(","):
        if (model, scenario, n) in done:
          continue
        if spent >= a.budget:
          print("budget of $%.2f reached" % a.budget, file=sys.stderr)
          break
        row = run_one(chook, config, work, a.label, provider, model,
                      scenario, n, a.per_run)
        spent += row["cost"]
        rows.append(row)
        print("%s %s #%d: %s rem=%d rec=%d spawn=%d tools=%d $%.4f %s" % (
          model, scenario, n, row["outcome"], row["remember"],
          row["recall"], row["spawn"], row["tools"], row["cost"],
          {True: "PASS", False: "fail", None: "ERROR"}[row["pass"]]),
          file=sys.stderr)
        with open(out_path, "w") as f:
          json.dump(rows, f, indent=1)
  print(table(rows))

if __name__ == "__main__":
  main()
