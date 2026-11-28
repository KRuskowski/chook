#!/usr/bin/env bash
#
# Installs the pinned tools the release scripts need into target/tools/
# (git-ignored), without root rights. The release scripts put target/tools
# on PATH by themselves. The GitHub release workflow runs this too, so a
# local build uses the same versions as CI.
#
#   cargo-zigbuild  cross-compiles with Zig as C compiler and linker; also
#                   links the desktop app against an old glibc
#   cargo-deb       builds chook's Debian packages
#   zig             checked against its published SHA-256; `zig dlltool`
#                   makes the desktop app's d3dcompiler import library
#   Rust targets    the two musl targets, Windows (MinGW, UCRT) and glibc
#                   x86_64 Linux for the desktop app
#
# With passwordless sudo on Debian or Ubuntu, it also installs llvm and
# clang through apt when no resource compiler for the Windows icon is found
# (llvm-windres, which preprocesses with clang).
#
# Not installed here: Docker (scripts/package-msi.sh runs wixl in a
# debian:trixie container unless `wixl` is on PATH), tar, gzip, zip,
# sha256sum, curl, and for the desktop app's packages dpkg-deb, readelf
# and objdump (binutils).
#
# Usage: scripts/install-release-tools.sh

set -euo pipefail

# shellcheck source=scripts/lib.sh
source "$(dirname "$0")/lib.sh"

readonly CARGO_ZIGBUILD_VERSION="0.24.1"
readonly CARGO_DEB_VERSION="3.8.0"
readonly ZIG_VERSION="0.14.1"
readonly ZIG_SHA256="24aeeec8af16c381934a6cd7d95c807a8cb2cf7df9fa40d359aa884195c4716c"

# Installs crate $1 in version $2 unless that version is there already.
install_crate() {
  local crate="$1"
  local version="$2"
  if [[ -x "target/tools/bin/${crate}" ]] \
    && "target/tools/bin/${crate}" --version 2> /dev/null \
      | grep -qF "${version}"; then
    echo "${crate} ${version}: already installed"
    return
  fi
  cargo install --locked --version "${version}" --root target/tools \
    "${crate}"
}

install_zig() {
  local name="zig-x86_64-linux-${ZIG_VERSION}"
  if [[ -x "target/tools/${name}/zig" ]]; then
    echo "zig ${ZIG_VERSION}: already installed"
    return
  fi
  local tarball="target/tools/${name}.tar.xz"
  if [[ ! -f "${tarball}" ]]; then
    curl --fail --location --retry 3 --output "${tarball}.part" \
      "https://ziglang.org/download/${ZIG_VERSION}/${name}.tar.xz"
    mv "${tarball}.part" "${tarball}"
  fi
  if ! echo "${ZIG_SHA256}  ${tarball}" | sha256sum --check --quiet; then
    rm -f "${tarball}"
    die "checksum mismatch for ${tarball}; removed it"
  fi
  tar -C target/tools -xJf "${tarball}"
}

# Makes sure a resource compiler for chook.exe's icon is there.
install_windres() {
  if (find_windres > /dev/null 2>&1) && command -v clang > /dev/null; then
    echo "resource compiler: $(find_windres)"
    return
  fi
  if command -v apt-get > /dev/null && sudo -n true 2> /dev/null; then
    sudo -n apt-get update -qq
    sudo -n env DEBIAN_FRONTEND=noninteractive apt-get install -y -qq \
      --no-install-recommends llvm clang
    echo "resource compiler: $(find_windres)"
  else
    die "install llvm and clang (for llvm-windres), or MinGW binutils"
  fi
}

main() {
  enter_repo
  require cargo rustup curl sha256sum tar
  if [[ "$(uname -m)" != "x86_64" ]]; then
    die "the release build runs on x86_64 Linux hosts only"
  fi
  mkdir -p target/tools
  rustup target add "${LINUX_TARGET}" "${LINUX_ARM_TARGET}" \
    "${WINDOWS_TARGET}" "${GUI_LINUX_TARGET}"
  install_crate cargo-zigbuild "${CARGO_ZIGBUILD_VERSION}"
  install_crate cargo-deb "${CARGO_DEB_VERSION}"
  install_zig
  install_windres
}

main "$@"
