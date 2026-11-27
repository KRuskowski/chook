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
#   henhouse/              a tiny git repository with one failing test
#   bashrc                 the demo shell's start file (neutral prompt)
#   shell                  starts that shell with a clean environment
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

cat > "$demo/home/.config/chook/config.toml" <<EOF
default = "gateway"
workspaces_dir = "~/workspaces"
subagent_model = "mistral-small"

[providers.gateway]
url = "http://127.0.0.1:$port/v1"
key_env = "GATEWAY_KEY"
model = "gemini-flash"
EOF

# The demo project: egg bookkeeping with an off-by-one bug.
proj=$demo/henhouse
mkdir -p "$proj/henhouse" "$proj/tests"
cat > "$proj/README.md" <<'EOF'
# henhouse

Egg bookkeeping for a small backyard flock.
EOF
: > "$proj/henhouse/__init__.py"
cat > "$proj/henhouse/coop.py" <<'EOF'
"""Egg bookkeeping for a small backyard flock."""
from datetime import date

def laying_days(start: date, end: date) -> int:
  """Days from start to end, both days included."""
  return (end - start).days

def eggs_per_day(eggs: int, start: date, end: date) -> float:
  """Average eggs laid per day over the period."""
  return eggs / laying_days(start, end)
EOF
cat > "$proj/henhouse/cli.py" <<'EOF'
"""Egg report: python -m henhouse.cli EGGS START END"""
import sys
from datetime import date

from henhouse.coop import eggs_per_day, laying_days

def main(argv):
  eggs = int(argv[0])
  start = date.fromisoformat(argv[1])
  end = date.fromisoformat(argv[2])
  days = laying_days(start, end)
  print(f"{days} laying days, {eggs_per_day(eggs, start, end):.1f} eggs/day")

if __name__ == "__main__":
  main(sys.argv[1:])
EOF
cat > "$proj/tests/test_coop.py" <<'EOF'
from datetime import date

from henhouse.coop import eggs_per_day, laying_days

def test_a_week_has_seven_laying_days():
  assert laying_days(date(2026, 11, 1), date(2026, 11, 7)) == 7

def test_eggs_per_day():
  assert eggs_per_day(42, date(2026, 11, 1), date(2026, 11, 7)) == 6.0
EOF

# Fixed names and dates: the same commit hashes in every recording.
export GIT_CONFIG_NOSYSTEM=1 GIT_CONFIG_GLOBAL=/dev/null
export GIT_AUTHOR_DATE="2026-11-27T09:00:00+00:00"
export GIT_COMMITTER_DATE=$GIT_AUTHOR_DATE
git -C "$proj" init -q -b main
git -C "$proj" config user.name "Henrietta Demo"
git -C "$proj" config user.email "hen@example.com"
git -C "$proj" config commit.gpgsign false
git -C "$proj" add -A
git -C "$proj" commit -q -m "Egg bookkeeping"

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
