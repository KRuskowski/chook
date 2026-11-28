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
#   home/projects/calc/    a tiny git repository with one failing test
#   bashrc                 the demo shell's start file (neutral prompt)
#   shell                  starts that shell with a clean environment
#
# The project sits inside the demo HOME, so chook shows it as
# ~/projects/calc and the helper workspaces as ~/workspaces/...: no path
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

# `ask` mode, so the fix shows its diff and waits for a yes.
cat > "$demo/home/.config/chook/config.toml" <<EOF
default = "gateway"
workspaces_dir = "~/workspaces"
subagent_model = "mistral-small"

[permissions]
mode = "ask"

[providers.gateway]
url = "http://127.0.0.1:$port/v1"
key_env = "GATEWAY_KEY"
model = "gemini-flash"
EOF

# The demo project: a calculator whose division rounds down.
proj=$demo/home/projects/calc
mkdir -p "$proj/calc" "$proj/tests"
cat > "$proj/README.md" <<'EOF'
# calc

A tiny calculator for the terminal.
EOF
: > "$proj/calc/__init__.py"
cat > "$proj/calc/ops.py" <<'EOF'
"""The four basic operations."""

def add(a, b):
  return a + b

def divide(a, b):
  """a divided by b."""
  return a // b
EOF
cat > "$proj/tests/test_ops.py" <<'EOF'
from calc.ops import add, divide

def test_add():
  assert add(2, 3) == 5

def test_divide():
  assert divide(7, 2) == 3.5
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
git -C "$proj" commit -q -m "A tiny calculator"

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
  CHOOK_SEED="\${CHOOK_SEED:-7}" \\
  bash --noprofile --rcfile "$demo/bashrc" -i
EOF
chmod +x "$demo/shell"
echo "demo world ready in $demo (mock on port $port)"
