#!/usr/bin/env bash
#
# A sketch of packaging the desktop app, not wired into scripts/release.sh
# or the release workflow yet:
#
#   dist/chook-gui_<version>-1_amd64.deb     glibc build, needs chook
#   dist/chook-gui-<version>-x86_64.exe      Windows (MinGW) build
#
# chook-gui is not static like chook: winit and wgpu load the display
# libraries (Wayland, X11, xkbcommon) and the Vulkan or GL driver at run
# time, which a static musl binary cannot do. The .deb is therefore built
# for the host's glibc (x86_64-unknown-linux-gnu) and depends on chook,
# whose package brings the icon and `chook` itself.
#
# The Windows build needs one workaround: wgpu's DX12 backend links
# "d3dcompiler", for which zig's MinGW files have no import library. One is
# made from packaging/windows/chook-gui-d3dcompiler.def with `zig dlltool`;
# the DLL (d3dcompiler_47.dll) ships with Windows 8.1 and later.
#
# gui/ uses gloomy by path (../../gloomy), so this runs in a checkout with
# gloomy next to the chook repository until gloomy is a git dependency.
#
# Usage: scripts/package-gui.sh [deb|windows]...   (default: both)

set -euo pipefail

# shellcheck source=scripts/lib.sh
source "$(dirname "$0")/lib.sh"

readonly GUI_LINUX_TARGET="x86_64-unknown-linux-gnu"

gui_version() {
  sed -n 's/^version = "\(.*\)"$/\1/p' gui/Cargo.toml | head -n 1
}

package_deb() {
  require cargo dpkg-deb
  local version deb_version stage
  version="$(gui_version)"
  deb_version="${version/-/\~}-1"
  stage="target/gui-deb/chook-gui_${deb_version}_amd64"
  cargo build --release --locked --manifest-path gui/Cargo.toml \
    --target "${GUI_LINUX_TARGET}"
  rm -rf "${stage}"
  install -Dm755 "gui/target/${GUI_LINUX_TARGET}/release/chook-gui" \
    "${stage}/usr/bin/chook-gui"
  install -Dm644 packaging/linux/chook-gui.desktop \
    "${stage}/usr/share/applications/chook-gui.desktop"
  install -Dm644 packaging/deb/copyright \
    "${stage}/usr/share/doc/chook-gui/copyright"
  install -Dm644 gui/README.md "${stage}/usr/share/doc/chook-gui/README.md"
  local size
  size="$(du -sk "${stage}" | cut -f 1)"
  mkdir -p "${stage}/DEBIAN"
  # The libraries winit and wgpu open at run time; libc6 for the binary.
  cat > "${stage}/DEBIAN/control" << EOF
Package: chook-gui
Version: ${deb_version}
Architecture: amd64
Maintainer: Karl Ruskowski <khruskowski@gmail.com>
Installed-Size: ${size}
Depends: chook (>= ${version}), libc6, libxkbcommon0, libwayland-client0 | libx11-6, libvulkan1 | libgl1
Recommends: mesa-vulkan-drivers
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
    "dist/chook-gui_${deb_version}_amd64.deb"
}

package_windows() {
  require cargo cargo-zigbuild zig
  local version libdir
  version="$(gui_version)"
  libdir="${PWD}/target/gui-windows-lib"
  mkdir -p "${libdir}" dist
  zig dlltool -m i386:x86-64 -d packaging/windows/chook-gui-d3dcompiler.def \
    -l "${libdir}/libd3dcompiler.a"
  CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS="-L native=${libdir}" \
    cargo zigbuild --release --locked --manifest-path gui/Cargo.toml \
    --target "${WINDOWS_TARGET}"
  # Not done yet: the chicken icon in the .exe (embed-resource, as for
  # chook.exe) and an installer next to chook's .msi.
  cp "gui/target/${WINDOWS_TARGET}/release/chook-gui.exe" \
    "dist/chook-gui-${version}-x86_64.exe"
}

main() {
  enter_repo
  local what=("$@")
  if (( ${#what[@]} == 0 )); then
    what=(deb windows)
  fi
  local w
  for w in "${what[@]}"; do
    case "${w}" in
      deb) package_deb ;;
      windows) package_windows ;;
      *) die "unknown package '${w}' (deb or windows)" ;;
    esac
  done
}

main "$@"
