#!/usr/bin/env bash
# Records the desktop app's demo GIF for the README.
#
# Usage: scripts/demo/record-gui.sh
#
# Builds and runs gui/examples/demo (the real app against a scripted
# engine, rendered headlessly on a software adapter; no window opens),
# turns its frames into a GIF with ffmpeg, shrinks it with gifsicle and
# writes docs/assets/gui-demo.gif. The frames are removed afterwards.
#
# Needs cargo, ffmpeg, gifsicle and a software GPU adapter (Mesa's
# lavapipe or llvmpipe). The fallback fonts for arrows and emoji are
# Debian's fonts-dejavu-core and fonts-noto-color-emoji.
#
# Environment:
#   KEEP_FRAMES=DIR  keep the frames (PNG) and frames.ffconcat in DIR
#   CHOOK_DEMO_FONTS fallback fonts, paths separated by ':'

set -euo pipefail

here=$(cd "$(dirname "$0")" && pwd)
repo=$(cd "$here/../.." && pwd)
out=$repo/docs/assets/gui-demo.gif

for tool in cargo ffmpeg gifsicle; do
  command -v "$tool" > /dev/null || { echo "missing: $tool" >&2; exit 1; }
done

work=$(mktemp -d)
cleanup() {
  rm -rf "$work"
}
trap cleanup EXIT

frames=${KEEP_FRAMES:-$work/frames}
rm -rf "$frames"

# Without debug info: the GPU stack's is large and the demo needs none.
CARGO_PROFILE_DEV_DEBUG=${CARGO_PROFILE_DEV_DEBUG:-0} \
  cargo build --locked --example demo --manifest-path "$repo/gui/Cargo.toml"
target=${CARGO_TARGET_DIR:-$repo/gui/target}
"$target/debug/examples/demo" "$frames"

# One palette for the whole film (the app's colours are few), no
# dithering (it speckles the dark background), and only the changed
# rectangle of each frame.
(cd "$frames" && ffmpeg -hide_banner -loglevel error \
  -f concat -safe 0 -i frames.ffconcat \
  -vf "split[a][b];[a]palettegen=max_colors=256:stats_mode=full[p];\
[b][p]paletteuse=dither=none:diff_mode=rectangle" \
  -fps_mode vfr -y "$work/raw.gif")
mkdir -p "$(dirname "$out")"
gifsicle -O3 -o "$out" "$work/raw.gif"
size=$(du -h "$out" | cut -f1)
echo "wrote docs/assets/gui-demo.gif ($size)"
