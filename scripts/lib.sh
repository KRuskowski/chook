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

# The desktop app (gui/, a Cargo workspace of its own) for Linux: glibc,
# not musl, because winit and wgpu load the display and graphics libraries
# at run time, which a static musl binary cannot do. Linked against the
# old glibc GUI_GLIBC, so the binary runs on that and every newer one
# (Debian 11 and Ubuntu 20.04 have 2.31).
readonly GUI_LINUX_TARGET="x86_64-unknown-linux-gnu"
readonly GUI_GLIBC="2.31"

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

# Prints the resource compiler that embeds the icon into chook.exe: GNU
# windres from MinGW, or llvm-windres (which preprocesses with clang).
find_windres() {
  local candidate
  for candidate in x86_64-w64-mingw32-windres llvm-windres; do
    if command -v "${candidate}" > /dev/null; then
      echo "${candidate}"
      return
    fi
  done
  # Debian and Ubuntu name it after the LLVM version; take the newest.
  candidate="$(compgen -c llvm-windres- | sort -t- -k3 -n | tail -n 1)"
  if [[ -n "${candidate}" ]]; then
    echo "${candidate}"
    return
  fi
  die "no resource compiler for the Windows icon; install llvm and clang" \
    "(scripts/install-release-tools.sh does) or MinGW binutils"
}

# Cross-compiles the release binary for the Rust target $1.
build_target() {
  require cargo cargo-zigbuild zig
  if [[ "$1" == "${WINDOWS_TARGET}" ]]; then
    # Read by embed-resource in build.rs.
    RC_x86_64_pc_windows_gnu="$(find_windres)"
    export RC_x86_64_pc_windows_gnu
  fi
  cargo zigbuild --release --locked -p chook --target "$1"
}

# Prints the desktop app's version from gui/Cargo.toml.
gui_version() {
  local version
  version="$(sed -n 's/^version = "\(.*\)"$/\1/p' gui/Cargo.toml \
    | head -n 1)"
  if [[ -z "${version}" ]]; then
    die "cannot read the version in gui/Cargo.toml"
  fi
  echo "${version}"
}

# Builds gui/target/GUI_LINUX_TARGET/release/chook-gui against GUI_GLIBC.
build_gui_linux() {
  require cargo cargo-zigbuild zig
  cargo zigbuild --release --locked --manifest-path gui/Cargo.toml \
    --target "${GUI_LINUX_TARGET}.${GUI_GLIBC}"
}

# Builds gui/target/WINDOWS_TARGET/release/chook-gui.exe, with the icon.
#
# wgpu's DX12 backend links "d3dcompiler", for which zig's MinGW files
# have no import library. One is made from
# packaging/windows/chook-gui-d3dcompiler.def with `zig dlltool`; the DLL
# (d3dcompiler_47.dll) ships with Windows 8.1 and later.
build_gui_windows() {
  require cargo cargo-zigbuild zig
  local libdir="${PWD}/target/gui-windows-lib"
  mkdir -p "${libdir}"
  zig dlltool -m i386:x86-64 -d packaging/windows/chook-gui-d3dcompiler.def \
    -l "${libdir}/libd3dcompiler.a"
  # Read by embed-resource in gui/build.rs.
  RC_x86_64_pc_windows_gnu="$(find_windres)"
  export RC_x86_64_pc_windows_gnu
  CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS="-L native=${libdir}" \
    cargo zigbuild --release --locked --manifest-path gui/Cargo.toml \
    --target "${WINDOWS_TARGET}"
}

# Packs dist/$1/ into dist/$1.tar.gz and removes the folder. Fixed
# timestamps and owners make the archive reproducible.
pack_tar_gz() {
  local name="$1"
  find "dist/${name}" -exec touch -h -d "@${SOURCE_DATE_EPOCH}" {} +
  tar -C dist --sort=name --owner=0 --group=0 --numeric-owner \
    --mtime="@${SOURCE_DATE_EPOCH}" -cf - "${name}" \
    | gzip -n -9 > "dist/${name}.tar.gz"
  rm -rf "dist/${name}"
}

# Packs dist/$1/ into dist/$1.zip and removes the folder.
pack_zip() {
  local name="$1"
  find "dist/${name}" -exec touch -h -d "@${SOURCE_DATE_EPOCH}" {} +
  (
    cd dist || exit 1
    rm -f "${name}.zip"
    find "${name}" -print | LC_ALL=C sort | zip -q -X -9 "${name}.zip" -@
  )
  rm -rf "dist/${name}"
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
