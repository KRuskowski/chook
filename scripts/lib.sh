# shellcheck shell=bash
#
# Shared helpers for the release scripts. Source it, do not run it.
#
# The tools installed by scripts/install-release-tools.sh live in
# target/tools/ and are put on PATH here, so the scripts find them without
# any setup; tools already on PATH work as well.

# shellcheck disable=SC2034  # used by the scripts that source this file
readonly LINUX_TARGET="x86_64-unknown-linux-musl"
# shellcheck disable=SC2034
readonly LINUX_ARM_TARGET="aarch64-unknown-linux-musl"
# shellcheck disable=SC2034
readonly WINDOWS_TARGET="x86_64-pc-windows-gnu"

# Man page and completions, written by generate_assets.
readonly GENERATED_DIR="target/generated"

err() {
  echo "$(basename "$0"): $*" >&2
}

die() {
  err "$@"
  exit 1
}

require() {
  local tool
  for tool in "$@"; do
    if ! command -v "${tool}" > /dev/null; then
      die "missing '${tool}'; scripts/install-release-tools.sh installs" \
        "the build tools, see also the comment at the top of the script"
    fi
  done
}

# Changes to the repository root and puts target/tools on PATH.
enter_repo() {
  cd "$(dirname "${BASH_SOURCE[0]}")/.." || exit 1
  local zig_dir
  for zig_dir in target/tools/zig-*/; do
    if [[ -x "${zig_dir}zig" ]]; then
      PATH="${PWD}/${zig_dir%/}:${PATH}"
    fi
  done
  if [[ -d target/tools/bin ]]; then
    PATH="${PWD}/target/tools/bin:${PATH}"
  fi
  export PATH
  # Fixed timestamps make the packages reproducible from the same commit.
  if [[ -z "${SOURCE_DATE_EPOCH:-}" ]]; then
    SOURCE_DATE_EPOCH="$(git log -1 --format=%ct)"
  fi
  export SOURCE_DATE_EPOCH
}

# Prints the package version from Cargo.toml.
crate_version() {
  local version
  version="$(cargo metadata --no-deps --format-version 1 \
    | sed -n 's/.*"name":"chook","version":"\([^"]*\)".*/\1/p')"
  if [[ -z "${version}" ]]; then
    die "cannot read the package version"
  fi
  echo "${version}"
}

# Cross-compiles the release binary for the Rust target $1.
build_target() {
  require cargo cargo-zigbuild zig
  cargo zigbuild --release --locked --target "$1"
}

# Writes the man page and the shell completions to GENERATED_DIR, using
# the x86_64 Linux binary, which runs on the (x86_64 Linux) build host.
generate_assets() {
  build_target "${LINUX_TARGET}"
  local bin="target/${LINUX_TARGET}/release/chook"
  rm -rf "${GENERATED_DIR}"
  mkdir -p "${GENERATED_DIR}/completions"
  "${bin}" --generate-man "${GENERATED_DIR}"
  local shell
  for shell in bash zsh fish powershell; do
    "${bin}" --completions "${shell}" \
      > "${GENERATED_DIR}/completions/$(completion_name "${shell}")"
  done
}

# Prints the file name of the completion script for shell $1.
completion_name() {
  case "$1" in
    bash) echo "chook.bash" ;;
    zsh) echo "_chook" ;;
    fish) echo "chook.fish" ;;
    powershell) echo "_chook.ps1" ;;
    *) die "unknown shell '$1'" ;;
  esac
}
