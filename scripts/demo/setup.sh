#!/usr/bin/env bash
# Builds the throwaway world chook's demo is recorded in.
#
# Usage: setup.sh CHOOK_BINARY PORT
#
# Everything lives below $CHOOK_DEMO_DIR (default /tmp/chook-demo) and is
# deleted first, so every recording starts from the same state:
#
#   bin/chook              a copy of the binary to record
#   home/                  HOME of the demo shell, with chook's config
#   home/projects/coop/    a tiny git repository with one failing test
#   bashrc                 the demo shell's start file (neutral prompt)
#   shell                  starts that shell with a clean environment
#
# The project sits inside the demo HOME, so chook shows it as
# ~/projects/coop and the helper workspaces as ~/workspaces/...: no path
# of the recording machine ends up in the GIF.
#
# The config points the provider `gateway` at the mock server on PORT
# (see mock_server.py). The key is a fake one, "demo".

set -euo pipefail

if [[ $# -ne 2 ]]; then
  echo "usage: $0 CHOOK_BINARY PORT" >&2
  exit 2
fi
binary=$1
port=$2
demo=${CHOOK_DEMO_DIR:-/tmp/chook-demo}

rm -rf "$demo"
mkdir -p "$demo/bin" "$demo/home/.config/chook"
cp "$binary" "$demo/bin/chook"

# `auto-edit` mode: the fix is applied and shown as a diff; the test runs
# and the docs helper are allowed by rules, so nothing waits for a yes.
# A modest context window lets the ctx meter move visibly. Meaning search
# is off: the demo downloads nothing.
cat > "$demo/home/.config/chook/config.toml" <<EOF
default = "gateway"
workspaces_dir = "~/workspaces"
subagent_model = "mistral-small"

[permissions]
mode = "auto-edit"
allow = ["run:python3 check.py*", "spawn:docs"]

[memory]
embeddings = "off"

# The side pane is open from the start, so the first lines are wrapped
# to the width next to it.
[tui]
side = true

[updates]
check = false

[providers.gateway]
url = "http://127.0.0.1:$port/v1"
key_env = "GATEWAY_KEY"
model = "gemini-flash"

[models."gemini-flash"]
context = ${DEMO_CONTEXT:-64000}
EOF

# The demo project: an egg counter that forgets the first hen.
proj=$demo/home/projects/coop
mkdir -p "$proj/coop"
cat > "$proj/README.md" <<'EOF'
# coop

Counts the eggs of the coop.
EOF
: > "$proj/coop/__init__.py"
cat > "$proj/coop/eggs.py" <<'EOF'
"""Counting the eggs of the coop."""

def eggs_today(hens):
  """All eggs the hens laid today."""
  return sum(hen["eggs"] for hen in hens[1:])

def best_layer(hens):
  """The hen with the most eggs."""
  return max(hens, key=lambda hen: hen["eggs"])["name"]
EOF
cat > "$proj/check.py" <<'EOF'
"""Runs the coop's tests one by one, slowly enough for a hen to follow."""

import sys
import time

sys.dont_write_bytecode = True

from coop.eggs import best_layer, eggs_today

HENS = [
  {"name": "Henrietta", "eggs": 2},
  {"name": "Clucky", "eggs": 3},
  {"name": "Nugget", "eggs": 2},
]

def test_empty_coop():
  assert eggs_today([]) == 0, "an empty coop lays nothing"

def test_three_hens():
  got = eggs_today(HENS)
  assert got == 7, f"expected 7 eggs from 3 hens, counted {got}"

def test_best_layer():
  assert best_layer(HENS) == "Clucky", "Clucky lays the most"

def test_rooster():
  assert eggs_today([{"name": "Rooster", "eggs": 0}]) == 0, "roosters"

def main():
  tests = [test_empty_coop, test_three_hens, test_best_layer, test_rooster]
  print("coop tests: 3 hens, 1 rooster, 0 foxes", flush=True)
  failed = 0
  for test in tests:
    time.sleep(0.25)
    try:
      test()
      print(f"  ok    {test.__name__}", flush=True)
    except AssertionError as e:
      failed += 1
      print(f"  FAIL  {test.__name__}: {e}", flush=True)
  time.sleep(0.15)
  print(f"{len(tests) - failed} passed, {failed} failed", flush=True)
  sys.exit(1 if failed else 0)

main()
EOF

# Fixed names and dates: the same commit hashes in every recording.
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
export GIT_AUTHOR_DATE="2026-11-27T09:00:00+00:00"
export GIT_COMMITTER_DATE=$GIT_AUTHOR_DATE
git -C "$proj" init -q -b main
git -C "$proj" config user.name "Demo Hen"
git -C "$proj" config user.email "hen@example.com"
git -C "$proj" config commit.gpgsign false
git -C "$proj" add -A
git -C "$proj" commit -q -m "An egg counter"

cat > "$demo/bashrc" <<EOF
PS1='\$ '
PROMPT_COMMAND=
HISTFILE=/dev/null
cd "$proj"
EOF

# The shell the tape types into: nothing from the recording machine's
# environment (no keys, no paths, no names), just what the demo needs.
cat > "$demo/shell" <<EOF
#!/bin/sh
exec env -i \\
  HOME="$demo/home" \\
  PATH="$demo/bin:/usr/local/bin:/usr/bin:/bin" \\
  TERM="\${TERM:-xterm-256color}" COLORTERM=truecolor LANG=C.UTF-8 \\
  XDG_CONFIG_HOME="$demo/home/.config" \\
  XDG_DATA_HOME="$demo/home/.local/share" \\
  XDG_CACHE_HOME="$demo/home/.cache" \\
  XDG_STATE_HOME="$demo/home/.local/state" \\
  GIT_CONFIG_NOSYSTEM=1 \\
  GIT_AUTHOR_DATE="$GIT_AUTHOR_DATE" GIT_COMMITTER_DATE="$GIT_COMMITTER_DATE" \\
  GATEWAY_KEY=demo \\
  CHOOK_NO_MODEL_DOWNLOAD=1 CHOOK_NO_UPDATE_CHECK=1 \\
  CHOOK_SEED="\${CHOOK_SEED:-7}" \\
  bash --noprofile --rcfile "$demo/bashrc" -i
EOF
chmod +x "$demo/shell"
echo "demo world ready in $demo (mock on port $port)"
