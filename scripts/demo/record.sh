#!/usr/bin/env bash
# Records the demo GIFs for the README.
#
# Usage: scripts/demo/record.sh [TAPE...]
#
# Builds chook (release), starts the mock model server, builds the demo
# world (setup.sh), lets vhs type each tape (default: all *.tape files
# here), shrinks the GIFs with gifsicle and writes them to docs/assets/.
# The demo world and the server are removed afterwards.
#
# Needs vhs (with ttyd and a Chromium), gifsicle, python3 and git.
#
# Environment:
#   CHOOK_BIN     record this binary instead of building one
#   KEEP_RAW=DIR  also keep the unoptimised GIFs in DIR (for inspection)
#   LOSSY=n       let gifsicle drop detail to shrink further (--lossy=n;
#                 default 0: lossless, as even 30 speckles the dark
#                 background)
#   CHOOK_DEMO_DIR where the demo world is built (default /tmp/chook-demo)
#   MOCK_LOG=FILE the mock server writes one line per request there

set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
demo=${CHOOK_DEMO_DIR:-/tmp/chook-demo}
assets=$repo/docs/assets
lossy=${LOSSY:-0}

for tool in vhs gifsicle python3 git; do
  command -v "$tool" > /dev/null || { echo "missing: $tool" >&2; exit 1; }
done

if [[ $# -gt 0 ]]; then
  tapes=("$@")
else
  tapes=("$here"/*.tape)
fi

if [[ -z ${CHOOK_BIN:-} ]]; then
  cargo build --release -p chook --manifest-path "$repo/Cargo.toml"
  CHOOK_BIN=$repo/target/release/chook
fi

work=$(mktemp -d)
mock_pid=
cleanup() {
  [[ -n $mock_pid ]] && kill "$mock_pid" 2> /dev/null || true
  rm -rf "$work" "$demo"
}
trap cleanup EXIT

mock_args=(--port-file "$work/port")
if [[ -n ${MOCK_LOG:-} ]]; then
  mock_args+=(--log "$MOCK_LOG")
fi
python3 -I "$here/mock_server.py" "${mock_args[@]}" &
mock_pid=$!
for _ in $(seq 50); do
  [[ -s $work/port ]] && break
  sleep 0.1
done
port=$(cat "$work/port")

mkdir -p "$assets"
for tape in "${tapes[@]}"; do
  name=$(basename "$tape" .tape)
  # A fresh world per tape: no history, no eggs, no helper workspaces.
  "$here/setup.sh" "$CHOOK_BIN" "$port"
  # The tape writes $name.gif into the current folder. It starts the
  # demo shell as /tmp/chook-demo/shell; another CHOOK_DEMO_DIR goes into
  # a copy of it.
  sed "s|/tmp/chook-demo|$demo|g" "$tape" > "$work/$name.tape"
  (cd "$work" && vhs -q "$name.tape")
  if [[ -n ${KEEP_RAW:-} ]]; then
    mkdir -p "$KEEP_RAW"
    cp "$work/$name.gif" "$KEEP_RAW/"
  fi
  shrink=(-O3)
  if [[ $lossy -gt 0 ]]; then
    shrink+=(--lossy="$lossy")
  fi
  gifsicle "${shrink[@]}" -o "$assets/$name.gif" "$work/$name.gif"
  size=$(du -h "$assets/$name.gif" | cut -f1)
  echo "wrote docs/assets/$name.gif ($size)"
done
