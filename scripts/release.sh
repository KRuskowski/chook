#!/usr/bin/env bash
#
# Builds every release file from an x86_64 Linux host and writes them to
# dist/ (which it empties first):
#
#   chook-<version>-x86_64-linux.tar.gz    static musl binary
#   chook-<version>-aarch64-linux.tar.gz   static musl binary (arm64)
#   chook-<version>-x86_64-windows.zip     chook.exe (MinGW, UCRT)
#   chook_<version>-1_amd64.deb            Debian/Ubuntu package
#   chook_<version>-1_arm64.deb            Debian/Ubuntu package (arm64)
#   chook-<version>-x86_64.msi             Windows installer, with the
#                                          desktop app
#   chook-gui_<version>-1_amd64.deb        desktop app, Debian/Ubuntu
#   chook-gui_<version>-1_arm64.deb        desktop app, Debian/Ubuntu (arm64)
#   chook-gui-<version>-x86_64-linux.tar.gz
#                                          desktop app (glibc) and chook
#   chook-gui-<version>-x86_64-windows.zip desktop app and chook.exe
#   chook-<version>-x86_64.AppImage        chook and the desktop app, in
#                                          one file that updates itself
#   chook-<version>-aarch64.AppImage       the same for arm64
#   SHA256SUMS
#
# The release workflow then signs SHA256SUMS (SHA256SUMS.minisig, see
# docs/updates.md); a local build is not signed.
#
# Each chook archive also carries the man page, shell completions (bash,
# zsh, fish, PowerShell), README.md, CHANGELOG.md and LICENSE. The
# packages are built by scripts/package-deb.sh, scripts/package-msi.sh,
# scripts/package-gui.sh (the desktop app in gui/, whose version must be
# chook's) and scripts/package-appimage.sh; the GitHub release workflow
# runs this same script.
#
# All targets are cross-compiled with cargo-zigbuild, which uses Zig as the
# C compiler and linker, so no musl or MinGW toolchain has to be installed.
# Install the pinned tools into target/tools/ once with:
#
#   scripts/install-release-tools.sh
#
# The MSI also needs Docker, or wixl (msitools) on PATH; the desktop app's
# packages need dpkg-deb, readelf and objdump; the AppImages mksquashfs.
#
# Usage: scripts/release.sh

set -euo pipefail

# shellcheck source=scripts/lib.sh
source "$(dirname "$0")/lib.sh"

# Copies the files every archive carries into the staging directory $1.
stage_common() {
  local dir="$1"
  mkdir -p "${dir}/completions"
  cp "${GENERATED_DIR}/chook.1" "${dir}/"
  cp "${GENERATED_DIR}"/completions/* "${dir}/completions/"
  cp README.md CHANGELOG.md LICENSE "${dir}/"
}

# Writes dist/$1.tar.gz with the binary of Rust target $2.
linux_archive() {
  local name="$1"
  local target="$2"
  stage_common "dist/${name}"
  cp "target/${target}/release/chook" "dist/${name}/chook"
  pack_tar_gz "${name}"
}

# Writes dist/$1.zip with chook.exe.
windows_archive() {
  local name="$1"
  stage_common "dist/${name}"
  cp "target/${WINDOWS_TARGET}/release/chook.exe" "dist/${name}/"
  pack_zip "${name}"
}

main() {
  enter_repo
  require cargo cargo-zigbuild cargo-deb zig tar gzip zip sha256sum \
    dpkg-deb readelf objdump mksquashfs

  local version
  version="$(crate_version)"
  if [[ "$(gui_version)" != "${version}" ]]; then
    die "gui/Cargo.toml has version $(gui_version), chook ${version};" \
      "release both with the same version"
  fi
  rm -rf dist
  mkdir -p dist

  generate_assets
  local target
  for target in "${LINUX_TARGET}" "${LINUX_ARM_TARGET}" "${WINDOWS_TARGET}"
  do
    build_target "${target}"
  done

  linux_archive "chook-${version}-x86_64-linux" "${LINUX_TARGET}"
  linux_archive "chook-${version}-aarch64-linux" "${LINUX_ARM_TARGET}"
  windows_archive "chook-${version}-x86_64-windows"
  scripts/package-deb.sh "${LINUX_TARGET}" "${LINUX_ARM_TARGET}"
  scripts/package-msi.sh
  scripts/package-gui.sh deb deb-arm64 tarball windows
  scripts/package-appimage.sh x86_64 aarch64

  (
    cd dist
    local files=()
    mapfile -t files < <(find . -maxdepth 1 -type f -printf '%P\n' \
      | LC_ALL=C sort)
    sha256sum "${files[@]}" > SHA256SUMS
  )
  ls -l dist
  cat dist/SHA256SUMS
}

main "$@"
