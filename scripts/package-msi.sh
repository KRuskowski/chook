#!/usr/bin/env bash
#
# Builds the Windows installer from the MinGW (UCRT) build of chook.exe:
#
#   dist/chook-<version>-x86_64.msi
#
# The package is packaging/windows/chook.wxs, compiled with wixl from
# msitools (LGPL, runs on Linux). Without `wixl` on PATH, it runs in a
# debian:trixie container through Docker, which is also what the GitHub
# release workflow does. After building, the HKMU registry root is fixed
# up and the Environment table is checked so that uninstalling removes the
# PATH entry again.
#
# For testing upgrades, CHOOK_MSI_VERSION=0.0.9 builds the package with
# another version (chook.exe itself is unchanged), and CHOOK_MSI_DIR (a
# path relative to the repository) puts it somewhere else than dist/.
#
# Usage: scripts/package-msi.sh

set -euo pipefail

# shellcheck source=scripts/lib.sh
source "$(dirname "$0")/lib.sh"

readonly WIXL_IMAGE="${WIXL_IMAGE:-debian:trixie}"
readonly STAGE_DIR="target/msi/stage"

# Compiles $1 (MSI version x.y.z) into $2 and checks the result. Runs on
# the host or inside the container; needs only wixl and msiinfo.
compile_msi() {
  local msi_version="$1"
  local out="$2"
  wixl --arch x64 -D "Version=${msi_version}" -D "StageDir=${STAGE_DIR}" \
    --output "${out}" packaging/windows/chook.wxs
  # wixl writes Root="HKMU" as 4; Windows Installer wants -1 (HKCU for
  # per-user installs, HKLM for per-machine ones).
  # shellcheck disable=SC2016  # backticks quote SQL names, not commands
  msibuild "${out}" \
    -q 'UPDATE `Registry` SET `Root` = -1 WHERE `Root` = 4'
  if msiinfo export "${out}" Registry | cut -f 2 | grep -qx 4; then
    die "registry root 4 left in ${out}"
  fi
  local env_table
  env_table="$(msiinfo export "${out}" Environment)"
  # "=-" sets the entry and removes it on uninstall, "*" is the system PATH.
  if ! grep -qP '\t=-PATH\t\[~\];\[INSTALLDIR\]\t' <<< "${env_table}" \
    || ! grep -qP '\t=-\*PATH\t\[~\];\[INSTALLDIR\]\t' <<< "${env_table}"
  then
    echo "${env_table}" >&2
    die "unexpected Environment table in ${out}; the PATH entry would not" \
      "be removed on uninstall (see the comment in chook.wxs)"
  fi
}

# Copies chook.exe and the files installed next to it into STAGE_DIR.
stage() {
  rm -rf "${STAGE_DIR}"
  mkdir -p "${STAGE_DIR}/completions"
  cp "target/${WINDOWS_TARGET}/release/chook.exe" "${STAGE_DIR}/"
  cp LICENSE "${STAGE_DIR}/LICENSE.txt"
  cp README.md CHANGELOG.md "${STAGE_DIR}/"
  cp "${GENERATED_DIR}/completions/_chook.ps1" "${STAGE_DIR}/completions/"
  cp packaging/icons/chook.ico "${STAGE_DIR}/"
}

main() {
  if [[ "${1:-}" == "--compile" ]]; then
    # Inside the container: the repository is the working directory.
    shift
    compile_msi "$@"
    return
  fi

  enter_repo
  local version="${CHOOK_MSI_VERSION:-$(crate_version)}"
  # Windows Installer versions are numeric: 1.2.0-rc.1 becomes 1.2.0.
  local msi_version="${version%%[-+]*}"
  if [[ ! "${msi_version}" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
    die "cannot make an MSI version from '${version}'"
  fi
  local out_dir="${CHOOK_MSI_DIR:-dist}"
  local out="${out_dir}/chook-${version}-x86_64.msi"

  generate_assets
  build_target "${WINDOWS_TARGET}"
  stage
  mkdir -p "${out_dir}"
  rm -f "${out}"

  if command -v wixl > /dev/null && command -v msiinfo > /dev/null \
    && command -v msibuild > /dev/null; then
    compile_msi "${msi_version}" "${out}"
  else
    require docker
    echo "wixl not on PATH, running it in ${WIXL_IMAGE}"
    docker run --rm --volume "${PWD}:/src" --workdir /src "${WIXL_IMAGE}" \
      bash -c "
        set -e
        apt-get update -qq
        DEBIAN_FRONTEND=noninteractive apt-get install -y -qq \
          --no-install-recommends wixl msitools > /dev/null
        wixl --version
        trap 'chown $(id -u):$(id -g) ${out}' EXIT
        scripts/package-msi.sh --compile ${msi_version} ${out}
      "
  fi
  ls -l "${out}"
}

main "$@"
