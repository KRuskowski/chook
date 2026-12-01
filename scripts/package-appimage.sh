#!/usr/bin/env bash
#
# Builds the AppImages, one file per architecture that runs chook from a
# terminal and the desktop app from the menu:
#
#   dist/chook-<version>-x86_64.AppImage    chook and chook-gui
#   dist/chook-<version>-aarch64.AppImage   chook and chook-gui (ARM64)
#
# An AppImage is the AppImage project's static runtime (pinned, installed
# by scripts/install-release-tools.sh into target/tools/appimage/)
# followed by a squashfs image of the AppDir, made with mksquashfs
# (squashfs-tools). Nothing else is needed: no appimagetool, no FUSE on
# the build machine. The runtime mounts the image with FUSE when the
# AppImage starts; without FUSE, APPIMAGE_EXTRACT_AND_RUN=1 unpacks it to
# /tmp instead (see docs/install.md).
#
# The AppDir:
#
#   AppRun                    packaging/linux/AppRun: chook, or chook-gui
#                             with --gui, as chook-gui (a link named so),
#                             or when started without a terminal
#   chook.desktop, chook.png  what the AppImage format asks for at the top
#   .DirIcon                  the icon again, for file managers
#   usr/bin/chook             the static musl binary
#   usr/bin/chook-gui         the desktop app (glibc 2.31), checked as
#                             scripts/package-gui.sh checks it
#   usr/share/...             man page, completions, licence
#
# chook-gui starts the chook next to it, so the desktop app inside the
# AppImage uses the chook inside it.
#
# Usage: scripts/package-appimage.sh [x86_64|aarch64]...   (default: both)

set -euo pipefail

# shellcheck source=scripts/lib.sh
source "$(dirname "$0")/lib.sh"

# Builds the AppImage for architecture $1 (x86_64 or aarch64).
package() {
  local arch="$1"
  local target gui_target
  case "${arch}" in
    x86_64) target="${LINUX_TARGET}"; gui_target="${GUI_LINUX_TARGET}" ;;
    aarch64)
      target="${LINUX_ARM_TARGET}"
      gui_target="${GUI_LINUX_ARM_TARGET}"
      ;;
    *) die "unknown architecture '${arch}' (x86_64 or aarch64)" ;;
  esac
  local runtime="target/tools/appimage/runtime-${arch}"
  [[ -f "${runtime}" ]] \
    || die "no AppImage runtime at ${runtime}; run" \
      "scripts/install-release-tools.sh"
  local version
  version="$(crate_version)"
  local appdir="target/appimage/${arch}/chook.AppDir"
  rm -rf "${appdir}"
  build_target "${target}"
  install -Dm755 "target/${target}/release/chook" "${appdir}/usr/bin/chook"
  gui_linux_binary "${gui_target}"
  install -Dm755 "gui/target/${gui_target}/release/chook-gui" \
    "${appdir}/usr/bin/chook-gui"
  install -Dm755 packaging/linux/AppRun "${appdir}/AppRun"
  install -Dm644 packaging/linux/chook-appimage.desktop \
    "${appdir}/chook.desktop"
  install -Dm644 packaging/icons/png/chook-256.png "${appdir}/chook.png"
  cp "${appdir}/chook.png" "${appdir}/.DirIcon"
  install -Dm644 packaging/icons/png/chook-256.png \
    "${appdir}/usr/share/icons/hicolor/256x256/apps/chook.png"
  install -Dm644 "${GENERATED_DIR}/chook.1" \
    "${appdir}/usr/share/man/man1/chook.1"
  local shell
  for shell in bash zsh fish; do
    local name
    name="$(completion_name "${shell}")"
    install -Dm644 "${GENERATED_DIR}/completions/${name}" \
      "${appdir}/usr/share/chook/completions/${name}"
  done
  install -Dm644 LICENSE "${appdir}/usr/share/doc/chook/LICENSE"
  find "${appdir}" -exec touch -h -d "@${SOURCE_DATE_EPOCH}" {} +

  local out="dist/chook-${version}-${arch}.AppImage"
  local image="target/appimage/${arch}/image.squashfs"
  rm -f "${image}" "${out}"
  mkdir -p dist
  # zstd, which the runtime reads; fixed owner, and the times from
  # SOURCE_DATE_EPOCH (which mksquashfs reads itself), for reproducible
  # files.
  mksquashfs "${appdir}" "${image}" -root-owned -noappend -quiet \
    -comp zstd -Xcompression-level 19 > /dev/null
  cat "${runtime}" "${image}" > "${out}"
  chmod 755 "${out}"
  rm -f "${image}"
  check "${out}" "${arch}"
  ls -l "${out}"
}

# Runs the AppImage $1 for architecture $2 (on this host only when it is
# that architecture), unpacked, so no FUSE is needed: chook and chook-gui
# answer --version.
check() {
  local out="$1"
  local arch="$2"
  if [[ "$(uname -m)" != "${arch}" ]]; then
    echo "${out}: not run (built for ${arch})"
    return
  fi
  local version
  version="$(crate_version)"
  local got
  got="$(APPIMAGE_EXTRACT_AND_RUN=1 "${out}" --version)"
  # Built from a git checkout, chook names its commit after the version:
  # `chook 0.2.3 (abc1234)`.
  case "${got}" in
    "chook ${version}" | "chook ${version} ("*")") ;;
    *) die "${out} --version said '${got}'" ;;
  esac
  got="$(APPIMAGE_EXTRACT_AND_RUN=1 "${out}" --gui --version)"
  [[ "${got}" == "chook-gui ${version}" ]] \
    || die "${out} --gui --version said '${got}'"
  echo "${out}: ${got}"
}

main() {
  enter_repo
  require cargo cargo-zigbuild zig mksquashfs readelf objdump
  local archs=("$@")
  if (( ${#archs[@]} == 0 )); then
    archs=(x86_64 aarch64)
  fi
  if [[ ! -f "${GENERATED_DIR}/chook.1" ]]; then
    generate_assets
  fi
  local a
  for a in "${archs[@]}"; do
    package "${a}"
  done
}

main "$@"
