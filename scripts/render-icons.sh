#!/usr/bin/env bash
#
# Renders the icon from its SVG sources into the PNG and ICO files that are
# committed next to them:
#
#   packaging/icons/png/chook-<size>.png   16 to 512 pixels
#   packaging/icons/chook.ico              16, 24, 32, 48, 64, 256 pixels
#
# chook-small.svg is drawn for 16 and 24 pixels, chook.svg for the rest.
# The rasters are committed rather than built in CI, so every build uses
# the same pixels and needs no SVG renderer. Run this after changing an SVG
# and look at the result before committing.
#
# Needs rsvg-convert (librsvg2-bin) and icotool (icoutils).
#
# Usage: scripts/render-icons.sh

set -euo pipefail

# shellcheck source=scripts/lib.sh
source "$(dirname "$0")/lib.sh"

readonly ICON_DIR="packaging/icons"
readonly PNG_SIZES=(16 24 32 48 64 128 256 512)
readonly ICO_SIZES=(16 24 32 48 64 256)

main() {
  enter_repo
  require rsvg-convert icotool
  mkdir -p "${ICON_DIR}/png"
  local size source
  for size in "${PNG_SIZES[@]}"; do
    source="${ICON_DIR}/chook.svg"
    if (( size <= 24 )); then
      source="${ICON_DIR}/chook-small.svg"
    fi
    rsvg-convert --width "${size}" --height "${size}" \
      --output "${ICON_DIR}/png/chook-${size}.png" "${source}"
  done

  local ico_args=()
  for size in "${ICO_SIZES[@]}"; do
    # 256 pixels as PNG inside the ICO (smaller; Windows Vista and later).
    if (( size == 256 )); then
      ico_args+=(--raw="${ICON_DIR}/png/chook-${size}.png")
    else
      ico_args+=("${ICON_DIR}/png/chook-${size}.png")
    fi
  done
  icotool --create --output="${ICON_DIR}/chook.ico" "${ico_args[@]}"
  ls -l "${ICON_DIR}/chook.ico" "${ICON_DIR}"/png/
}

main "$@"
