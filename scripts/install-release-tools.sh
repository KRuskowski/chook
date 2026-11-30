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
#                   x86_64 and ARM64 Linux for the desktop app
#   AppImage        the AppImage project's static runtime (type2-runtime,
#   runtimes        MIT) for x86_64 and aarch64, checked against pinned
#                   SHA-256s, into target/tools/appimage/
#
# With passwordless sudo on Debian or Ubuntu, it also installs llvm and
# clang through apt when no resource compiler for the Windows icon is found
# (llvm-windres, which preprocesses with clang).
#
# Not installed here: Docker (scripts/package-msi.sh runs wixl in a
# debian:trixie container unless `wixl` is on PATH), tar, gzip, zip,
# sha256sum, curl, for the desktop app's packages dpkg-deb, readelf and
# objdump (binutils), and for the AppImages mksquashfs (squashfs-tools).
#
# The Rust targets go into the toolchain RUST_TOOLCHAIN when that is set
# (the GitHub workflows set it), else into the active one. To keep them
# out of your own rustup, point RUSTUP_HOME at a folder of your own, for
# example RUSTUP_HOME="${PWD}/target/rustup": a rustup folder without a
# toolchain gets MSRV_TOOLCHAIN (minimal profile) as its default first.
# Build the release with the same RUSTUP_HOME then.
#
# Usage: scripts/install-release-tools.sh

set -euo pipefail

# shellcheck source=scripts/lib.sh
source "$(dirname "$0")/lib.sh"

# rust-version in Cargo.toml, the toolchain the releases are built with.
readonly MSRV_TOOLCHAIN="1.91.0"
readonly CARGO_ZIGBUILD_VERSION="0.24.1"
readonly CARGO_DEB_VERSION="3.8.0"
readonly ZIG_VERSION="0.14.1"
readonly ZIG_SHA256="24aeeec8af16c381934a6cd7d95c807a8cb2cf7df9fa40d359aa884195c4716c"
# https://github.com/AppImage/type2-runtime/releases/tag/20251108
readonly APPIMAGE_RUNTIME_VERSION="20251108"
readonly APPIMAGE_RUNTIME_X86_64_SHA256="2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d"
readonly APPIMAGE_RUNTIME_AARCH64_SHA256="00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444"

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
    curl --fail --location --retry 3 --retry-all-errors --output "${tarball}.part" \
      "https://ziglang.org/download/${ZIG_VERSION}/${name}.tar.xz"
    mv "${tarball}.part" "${tarball}"
  fi
  if ! echo "${ZIG_SHA256}  ${tarball}" | sha256sum --check --quiet; then
    rm -f "${tarball}"
    die "checksum mismatch for ${tarball}; removed it"
  fi
  tar -C target/tools -xJf "${tarball}"
}

# Adds the Rust targets $@ to RUST_TOOLCHAIN or the active toolchain.
# Without either (a new RUSTUP_HOME), it installs MSRV_TOOLCHAIN and makes
# it the default.
install_rust_targets() {
  local toolchain="${RUST_TOOLCHAIN:-}"
  if [[ -z "${toolchain}" ]]; then
    toolchain="$(rustup show active-toolchain 2> /dev/null \
      | cut -d ' ' -f 1)" || toolchain=""
  fi
  if [[ -z "${toolchain}" ]]; then
    toolchain="${MSRV_TOOLCHAIN}"
    rustup toolchain install "${toolchain}" --profile minimal
    rustup default "${toolchain}"
  fi
  rustup target add --toolchain "${toolchain}" "$@"
}

# Downloads the AppImage runtime for architecture $1 and checks it
# against $2.
install_appimage_runtime() {
  local arch="$1"
  local sha256="$2"
  local file="target/tools/appimage/runtime-${arch}"
  if [[ -f "${file}" ]] \
    && echo "${sha256}  ${file}" | sha256sum --check --quiet; then
    echo "AppImage runtime ${arch}: already installed"
    return
  fi
  mkdir -p target/tools/appimage
  local base="https://github.com/AppImage/type2-runtime/releases/download"
  curl --fail --location --retry 3 --retry-all-errors --output "${file}.part" \
    "${base}/${APPIMAGE_RUNTIME_VERSION}/runtime-${arch}"
  if ! echo "${sha256}  ${file}.part" | sha256sum --check --quiet; then
    rm -f "${file}.part"
    die "checksum mismatch for the AppImage runtime ${arch}; removed it"
  fi
  mv "${file}.part" "${file}"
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
  install_rust_targets "${LINUX_TARGET}" "${LINUX_ARM_TARGET}" \
    "${WINDOWS_TARGET}" "${GUI_LINUX_TARGET}" "${GUI_LINUX_ARM_TARGET}"
  install_crate cargo-zigbuild "${CARGO_ZIGBUILD_VERSION}"
  install_crate cargo-deb "${CARGO_DEB_VERSION}"
  install_zig
  install_appimage_runtime x86_64 "${APPIMAGE_RUNTIME_X86_64_SHA256}"
  install_appimage_runtime aarch64 "${APPIMAGE_RUNTIME_AARCH64_SHA256}"
  install_windres
}

main "$@"
