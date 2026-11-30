#!/usr/bin/env bash
#
# Packages the desktop app (gui/), next to chook's own release files:
#
#   dist/chook-gui_<version>-1_amd64.deb           Debian/Ubuntu, needs chook
#   dist/chook-gui_<version>-1_arm64.deb           the same for ARM64
#   dist/chook-gui-<version>-x86_64-linux.tar.gz   chook-gui and chook
#   dist/chook-gui-<version>-x86_64-windows.zip    chook-gui.exe and chook.exe
#
# The Windows installer (scripts/package-msi.sh) carries chook-gui.exe as
# well; scripts/release.sh runs both.
#
# chook-gui is not static like chook: winit and wgpu load the display
# libraries (Wayland, X11, xkbcommon) and the Vulkan or GL driver at run
# time, which a static musl binary cannot do. It is built with
# cargo-zigbuild against glibc GUI_GLIBC (scripts/lib.sh), so one binary
# per architecture (x86_64 and ARM64, cross-compiled like chook) runs on
# Debian 11, Ubuntu 20.04 and everything newer; the build fails
# when a newer glibc symbol or a linked library other than glibc's own
# creeps in. The .deb depends on chook, whose package brings the icon and
# `chook` itself, and on the libraries opened at run time.
#
# The archives carry chook next to chook-gui, which starts the chook next
# to itself first, so unpacking one is enough to run the app.
#
# The Windows build needs a workaround for d3dcompiler (see
# build_gui_windows in scripts/lib.sh).
#
# Usage: scripts/package-gui.sh [deb|deb-arm64|tarball|windows]...
#        (default: all)

set -euo pipefail

# shellcheck source=scripts/lib.sh
source "$(dirname "$0")/lib.sh"

# The libraries winit and wgpu open at run time, as Debian packages:
#   libxkbcommon0       keyboard, Wayland and X11
#   libwayland-client0  Wayland
#   libx11-6, libx11-xcb1, libxcb1, libxcursor1, libxi6,
#   libxkbcommon-x11-0  X11
#   libvulkan1          Vulkan; libegl1 for OpenGL instead
# Recommended: a Vulkan driver, Mesa's EGL and libwayland-egl1 for OpenGL
# on Wayland.
readonly GUI_DEPENDS="libxkbcommon0, libwayland-client0, libx11-6, \
libx11-xcb1, libxcb1, libxcursor1, libxi6, libxkbcommon-x11-0, \
libvulkan1 | libegl1"
readonly GUI_RECOMMENDS="mesa-vulkan-drivers | vulkan-icd, libegl-mesa0, \
libwayland-egl1"

# Prints the Rust target of the desktop app for the Debian architecture
# $1 (amd64 or arm64).
gui_target() {
  case "$1" in
    amd64) echo "${GUI_LINUX_TARGET}" ;;
    arm64) echo "${GUI_LINUX_ARM_TARGET}" ;;
    *) die "unknown architecture '$1' (amd64 or arm64)" ;;
  esac
}

# Builds the Linux binary for the Debian architecture $1 (default amd64)
# and checks it.
linux_binary() {
  gui_linux_binary "$(gui_target "${1:-amd64}")"
}

# Builds dist/chook-gui_<version>-1_$1.deb for the Debian architecture $1
# (amd64 or arm64).
package_deb() {
  require dpkg-deb
  local arch="$1"
  local version deb_version stage target
  version="$(gui_version)"
  deb_version="${version/-/\~}-1"
  target="$(gui_target "${arch}")"
  stage="target/gui-deb/chook-gui_${deb_version}_${arch}"
  linux_binary "${arch}"
  rm -rf "${stage}"
  install -Dm755 "gui/target/${target}/release/chook-gui" \
    "${stage}/usr/bin/chook-gui"
  install -Dm644 packaging/linux/chook-gui.desktop \
    "${stage}/usr/share/applications/chook-gui.desktop"
  install -Dm644 packaging/deb/copyright \
    "${stage}/usr/share/doc/chook-gui/copyright"
  install -Dm644 gui/README.md "${stage}/usr/share/doc/chook-gui/README.md"
  find "${stage}" -exec touch -h -d "@${SOURCE_DATE_EPOCH}" {} +
  local size
  size="$(du -sk "${stage}" | cut -f 1)"
  mkdir -p "${stage}/DEBIAN"
  cat > "${stage}/DEBIAN/control" << EOF
Package: chook-gui
Version: ${deb_version}
Architecture: ${arch}
Maintainer: Karl Ruskowski <khruskowski@gmail.com>
Installed-Size: ${size}
Depends: chook (>= ${version}), libc6 (>= ${GUI_GLIBC}), ${GUI_DEPENDS}
Recommends: ${GUI_RECOMMENDS}
Section: utils
Priority: optional
Homepage: https://github.com/KRuskowski/chook
Description: desktop app for the chook AI assistant
 A window for chook: answers formatted as they arrive, a dialog that shows
 every change before it is made, model and mode pickers, helper agents in
 tabs, saved conversations and chook's memory. It starts chook in the
 project folder, where the kernel locks chook in; the app itself never
 touches your files.
EOF
  mkdir -p dist
  dpkg-deb --build --root-owner-group "${stage}" \
    "dist/chook-gui_${deb_version}_${arch}.deb"
  rm -rf "${stage}"
}

package_tarball() {
  local name
  name="chook-gui-$(gui_version)-x86_64-linux"
  linux_binary
  build_target "${LINUX_TARGET}"
  rm -rf "dist/${name}"
  mkdir -p "dist/${name}"
  cp "gui/target/${GUI_LINUX_TARGET}/release/chook-gui" \
    "target/${LINUX_TARGET}/release/chook" "dist/${name}/"
  cp packaging/linux/chook-gui.desktop packaging/icons/chook.svg \
    README.md CHANGELOG.md LICENSE "dist/${name}/"
  pack_tar_gz "${name}"
}

package_windows() {
  local name
  name="chook-gui-$(gui_version)-x86_64-windows"
  build_gui_windows
  build_target "${WINDOWS_TARGET}"
  rm -rf "dist/${name}"
  mkdir -p "dist/${name}"
  cp "gui/target/${WINDOWS_TARGET}/release/chook-gui.exe" \
    "target/${WINDOWS_TARGET}/release/chook.exe" "dist/${name}/"
  cp README.md CHANGELOG.md LICENSE "dist/${name}/"
  pack_zip "${name}"
}

main() {
  enter_repo
  local what=("$@")
  if (( ${#what[@]} == 0 )); then
    what=(deb deb-arm64 tarball windows)
  fi
  local w
  for w in "${what[@]}"; do
    case "${w}" in
      deb) package_deb amd64 ;;
      deb-arm64) package_deb arm64 ;;
      tarball) package_tarball ;;
      windows) package_windows ;;
      *)
        die "unknown package '${w}' (deb, deb-arm64, tarball or windows)"
        ;;
    esac
  done
}

main "$@"
