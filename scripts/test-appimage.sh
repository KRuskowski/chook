#!/usr/bin/env bash
#
# Runs each AppImage in clean containers of the supported distributions.
# Containers have no FUSE, so the AppImage is started the way docs/
# install.md describes for such systems (APPIMAGE_EXTRACT_AND_RUN=1), and
# once without it, where it must fail with the runtime's FUSE message
# rather than anything worse. Checked: chook runs (`--version`, the
# update self-test), finds itself to be an AppImage (`chook update
# --check` names it, with no network: CHOOK_UPDATE_FEED points nowhere),
# and the desktop app answers `--gui --version` and, through a link named
# chook-gui, `--version`. The aarch64 AppImage has no desktop app; asking
# for it must say so. Each AppImage needs a host of its architecture: an
# AppImage's header does not match QEMU's binfmt entry, so emulation does
# not start it.
#
# Usage: scripts/test-appimage.sh APPIMAGE...
# TEST_IMAGES overrides the image list (space separated).

set -euo pipefail

# shellcheck source=scripts/lib.sh
source "$(dirname "$0")/lib.sh"

readonly DEFAULT_IMAGES=(
  debian:trixie ubuntu:24.04 ubuntu:22.04 debian:bullseye
)

# shellcheck disable=SC2016  # expanded by the container's shell
readonly IN_CONTAINER='
set -eu
app="/pkg/$1"
version="$2"
if "${app}" --version > /tmp/out 2>&1; then
  echo "started without FUSE: $(cat /tmp/out)" >&2
  exit 1
fi
grep -q "FUSE" /tmp/out
echo "without FUSE: the runtime says so"
export APPIMAGE_EXTRACT_AND_RUN=1
test "$("${app}" --version)" = "chook ${version}"
test "$("${app}" __update-selftest)" = "chook ${version}"
CHOOK_UPDATE_FEED=http://127.0.0.1:9 CHOOK_DATA_DIR=/tmp/data \
  "${app}" update --check > /tmp/check 2>&1 || true
grep -q "This chook is the AppImage" /tmp/check
echo "chook ${version}: runs"
mkdir -p /tmp/bin
ln -s "${app}" /tmp/bin/chook-gui
case "$(uname -m)" in
  x86_64)
    test "$("${app}" --gui --version)" = "chook-gui ${version}"
    test "$(/tmp/bin/chook-gui --version)" = "chook-gui ${version}"
    echo "chook-gui ${version}: runs"
    ;;
  *)
    if "${app}" --gui > /tmp/gui 2>&1; then
      echo "--gui did not fail" >&2
      exit 1
    fi
    grep -q "no desktop app" /tmp/gui
    echo "no desktop app: said so"
    ;;
esac
'

main() {
  enter_repo
  require docker
  (( $# > 0 )) || die "usage: scripts/test-appimage.sh APPIMAGE..."
  local version
  version="$(crate_version)"
  local images
  read -r -a images <<< "${TEST_IMAGES:-${DEFAULT_IMAGES[*]}}"
  local app image
  for app in "$@"; do
    local dir name platform=()
    dir="$(cd "$(dirname "${app}")" && pwd)"
    name="$(basename "${app}")"
    if [[ "${name}" == *aarch64* ]]; then
      platform=(--platform linux/arm64)
    fi
    for image in "${images[@]}"; do
      echo "== ${name} on ${image}"
      docker run --rm "${platform[@]}" --volume "${dir}:/pkg:ro" \
        "${image}" sh -c "${IN_CONTAINER}" sh "${name}" "${version}"
    done
  done
}

main "$@"
