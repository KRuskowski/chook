#!/usr/bin/env bash
#
# Builds the Debian packages from the static musl binaries with cargo-deb:
#
#   dist/chook_<version>-1_amd64.deb    from x86_64-unknown-linux-musl
#   dist/chook_<version>-1_arm64.deb    from aarch64-unknown-linux-musl
#
# The binary is static, so one package installs on every Debian and Ubuntu
# release. The package contents are listed under [package.metadata.deb] in
# crates/chook/Cargo.toml; the Debian copyright file is packaging/deb/copyright.
#
# Needs cargo-deb, cargo-zigbuild and zig (scripts/install-release-tools.sh
# puts them into target/tools/).
#
# Usage: scripts/package-deb.sh [RUST_TARGET...]   (default: both targets)

set -euo pipefail

# shellcheck source=scripts/lib.sh
source "$(dirname "$0")/lib.sh"

# Writes the Debian changelog that cargo-deb installs as
# changelog.Debian.gz; the full upstream changelog goes next to it.
write_debian_changelog() {
  local deb_version="$1"
  local date
  date="$(LC_ALL=C date -u -R -d "@${SOURCE_DATE_EPOCH}")"
  cat > "${GENERATED_DIR}/changelog.Debian" << EOF
chook (${deb_version}) unstable; urgency=medium

  * Upstream release ${deb_version%-*}. The list of changes is in
    /usr/share/doc/chook/changelog.gz.

 -- Karl Ruskowski <khruskowski@gmail.com>  ${date}
EOF
}

main() {
  enter_repo
  require cargo cargo-deb
  local targets=("$@")
  if (( ${#targets[@]} == 0 )); then
    targets=("${LINUX_TARGET}" "${LINUX_ARM_TARGET}")
  fi

  local version
  version="$(crate_version)"
  # cargo-deb turns a semver pre-release (1.0.0-rc.1) into 1.0.0~rc.1 so
  # that it sorts before 1.0.0, and appends the Debian revision.
  local deb_version="${version/-/\~}-1"

  generate_assets
  write_debian_changelog "${deb_version}"
  mkdir -p dist

  local target
  for target in "${targets[@]}"; do
    build_target "${target}"
    # The binary is already stripped by the release profile, and the host's
    # strip cannot handle other architectures.
    cargo deb -p chook --no-build --no-strip --target "${target}" \
      --output dist/
  done
}

main "$@"
