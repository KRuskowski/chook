#!/usr/bin/env bash
#
# Builds chook's apt repository from a release's Debian packages, signed
# with the repository key, into a folder for GitHub Pages:
#
#   <out>/chook.gpg                      the public key, for
#                                        /etc/apt/keyrings/chook.gpg
#   <out>/pool/main/c/chook*/*.deb       the packages
#   <out>/dists/stable/main/binary-{amd64,arm64}/Packages{,.gz}
#   <out>/dists/stable/{Release,InRelease,Release.gpg}
#
# Users set it up once (docs/install.md):
#
#   deb [signed-by=/etc/apt/keyrings/chook.gpg] <url> stable main
#
# The key is an OpenPGP secret key, ASCII-armoured, in CHOOK_APT_KEY, its
# passphrase (if any) in CHOOK_APT_KEY_PASSWORD. It is imported into a
# temporary GnuPG home that is deleted afterwards; the release workflow
# runs this with the key from a GitHub secret (see docs/updates.md).
# Needs gpg, apt-ftparchive (apt-utils) and gzip.
#
# Usage: scripts/apt-repo.sh DEB-DIR OUT-DIR

set -euo pipefail

# shellcheck source=scripts/lib.sh
source "$(dirname "$0")/lib.sh"

main() {
  if (( $# != 2 )); then
    die "usage: scripts/apt-repo.sh DEB-DIR OUT-DIR"
  fi
  local debs out
  debs="$(realpath "$1")"
  out="$(realpath -m "$2")"
  require gpg apt-ftparchive gzip
  if [[ -z "${CHOOK_APT_KEY:-}" ]]; then
    die "CHOOK_APT_KEY is empty: the repository must be signed" \
      "(see docs/updates.md for the key)"
  fi
  shopt -s nullglob
  local files=("${debs}"/chook_*.deb "${debs}"/chook-gui_*.deb)
  (( ${#files[@]} > 0 )) || die "no chook packages in ${debs}"

  rm -rf "${out}"
  mkdir -p "${out}"
  local f
  for f in "${files[@]}"; do
    local name pkg
    name="$(basename "${f}")"
    pkg="${name%%_*}"
    install -Dm644 "${f}" "${out}/pool/main/c/${pkg}/${name}"
  done

  cd "${out}"
  local arch
  for arch in amd64 arm64; do
    local dir="dists/stable/main/binary-${arch}"
    mkdir -p "${dir}"
    apt-ftparchive --arch "${arch}" packages pool > "${dir}/Packages"
    gzip -9 -n -k "${dir}/Packages"
  done
  apt-ftparchive \
    -o APT::FTPArchive::Release::Origin=chook \
    -o APT::FTPArchive::Release::Label=chook \
    -o APT::FTPArchive::Release::Suite=stable \
    -o APT::FTPArchive::Release::Codename=stable \
    -o APT::FTPArchive::Release::Architectures="amd64 arm64" \
    -o APT::FTPArchive::Release::Components=main \
    -o APT::FTPArchive::Release::Description="chook, an AI assistant" \
    release dists/stable > dists/stable/Release

  local home
  home="$(mktemp -d)"
  # The temporary GnuPG home and its own agent (never the user's) go
  # away with the script.
  # shellcheck disable=SC2064  # the folder is fixed now
  trap "gpgconf --homedir '${home}' --kill all 2> /dev/null || true
    rm -rf '${home}'" EXIT
  export GNUPGHOME="${home}"
  chmod 700 "${home}"
  gpg --batch --quiet --import <<< "${CHOOK_APT_KEY}"
  local fpr
  fpr="$(gpg --batch --with-colons --list-secret-keys \
    | awk -F: '/^fpr:/ { print $10; exit }')"
  [[ -n "${fpr}" ]] || die "CHOOK_APT_KEY holds no secret key"
  local sign=(gpg --batch --yes --pinentry-mode loopback
    --passphrase-fd 0 --local-user "${fpr}" --digest-algo SHA512)
  "${sign[@]}" --clearsign --output dists/stable/InRelease \
    dists/stable/Release <<< "${CHOOK_APT_KEY_PASSWORD:-}"
  "${sign[@]}" --armor --detach-sign --output dists/stable/Release.gpg \
    dists/stable/Release <<< "${CHOOK_APT_KEY_PASSWORD:-}"
  gpg --batch --export "${fpr}" > chook.gpg
  echo "apt repository in ${out}, signed by ${fpr}"
}

main "$@"
