#!/usr/bin/env bash
#
# Builds the release archives for Linux and Windows (x86_64) from a Linux
# host and writes them to dist/:
#
#   dist/chook-<version>-x86_64-linux.tar.gz    static musl binary
#   dist/chook-<version>-x86_64-windows.zip     chook.exe (MinGW, UCRT)
#   dist/SHA256SUMS
#
# Each archive also carries the man page, shell completions (bash, zsh,
# fish, PowerShell), README.md, CHANGELOG.md and LICENSE.
#
# Both targets are cross-compiled with cargo-zigbuild, which uses Zig as the
# C compiler and linker, so no musl or MinGW toolchain has to be installed:
#
#   rustup target add x86_64-unknown-linux-musl x86_64-pc-windows-gnu
#   cargo install --locked cargo-zigbuild
#   # plus `zig` on PATH: https://ziglang.org/download/ (0.14 is known good)
#
# Usage: scripts/release.sh

set -euo pipefail

readonly LINUX_TARGET="x86_64-unknown-linux-musl"
readonly WINDOWS_TARGET="x86_64-pc-windows-gnu"

err() {
  echo "release: $*" >&2
}

require() {
  local tool
  for tool in "$@"; do
    if ! command -v "${tool}" > /dev/null; then
      err "missing '${tool}' (see the comment at the top of this script)"
      exit 1
    fi
  done
}

# Copies the files every archive carries into the staging directory $1.
stage_common() {
  local dir="$1"
  local bin="$2"
  mkdir -p "${dir}/completions"
  "${bin}" --generate-man "${dir}"
  "${bin}" --completions bash > "${dir}/completions/chook.bash"
  "${bin}" --completions zsh > "${dir}/completions/_chook"
  "${bin}" --completions fish > "${dir}/completions/chook.fish"
  "${bin}" --completions powershell > "${dir}/completions/_chook.ps1"
  cp README.md CHANGELOG.md LICENSE "${dir}/"
}

main() {
  cd "$(dirname "$0")/.."
  require cargo cargo-zigbuild zig tar gzip zip sha256sum

  local version
  version="$(cargo metadata --no-deps --format-version 1 \
    | sed -n 's/.*"name":"chook","version":"\([^"]*\)".*/\1/p')"
  if [[ -z "${version}" ]]; then
    err "cannot read the package version"
    exit 1
  fi

  # Fixed timestamps make the archives reproducible from the same commit.
  export SOURCE_DATE_EPOCH="${SOURCE_DATE_EPOCH:-$(git log -1 --format=%ct)}"

  cargo zigbuild --release --locked --target "${LINUX_TARGET}"
  cargo zigbuild --release --locked --target "${WINDOWS_TARGET}"

  local linux_bin="target/${LINUX_TARGET}/release/chook"
  local windows_bin="target/${WINDOWS_TARGET}/release/chook.exe"
  local linux_name="chook-${version}-x86_64-linux"
  local windows_name="chook-${version}-x86_64-windows"

  rm -rf "dist/${linux_name}" "dist/${windows_name}" \
    "dist/${linux_name}.tar.gz" "dist/${windows_name}.zip" dist/SHA256SUMS
  mkdir -p dist

  # The Linux binary runs on this host, so it writes the man page and the
  # completions for both archives.
  stage_common "dist/${linux_name}" "${linux_bin}"
  cp "${linux_bin}" "dist/${linux_name}/chook"
  stage_common "dist/${windows_name}" "${linux_bin}"
  cp "${windows_bin}" "dist/${windows_name}/chook.exe"

  find "dist/${linux_name}" "dist/${windows_name}" \
    -exec touch -h -d "@${SOURCE_DATE_EPOCH}" {} +
  (
    cd dist
    tar --sort=name --owner=0 --group=0 --numeric-owner \
      --mtime="@${SOURCE_DATE_EPOCH}" -cf - "${linux_name}" \
      | gzip -n -9 > "${linux_name}.tar.gz"
    find "${windows_name}" -print | LC_ALL=C sort \
      | zip -q -X -9 "${windows_name}.zip" -@
    sha256sum "${linux_name}.tar.gz" "${windows_name}.zip" > SHA256SUMS
    rm -rf "${linux_name}" "${windows_name}"
  )

  ls -l "dist/${linux_name}.tar.gz" "dist/${windows_name}.zip"
  cat dist/SHA256SUMS
}

main "$@"
