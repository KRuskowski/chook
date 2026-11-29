#!/usr/bin/env bash
#
# Tests the apt repository (scripts/apt-repo.sh) in a clean container: it
# makes a throwaway signing key there, builds the repository from the
# packages in DIST, serves it on the container's loopback, sets it up the
# way docs/install.md tells users to (keyring in /etc/apt/keyrings,
# signed-by), and installs chook (and chook-gui on amd64) with apt. Then
# it checks that apt refuses the repository once its package list was
# changed without a new signature, and once it is signed by another key.
# Nothing is left on the host; the key never leaves the container.
#
# Usage: scripts/test-apt-repo.sh [DIST]   (default: dist)
# TEST_IMAGE overrides the image (default debian:trixie).

set -euo pipefail

# shellcheck source=scripts/lib.sh
source "$(dirname "$0")/lib.sh"

# shellcheck disable=SC2016  # expanded by the container's shell
readonly IN_CONTAINER='
set -eu
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq --no-install-recommends gnupg apt-utils python3 \
  ca-certificates > /dev/null
key() {
  home="$(mktemp -d)"
  GNUPGHOME="${home}" gpg --batch --quiet --passphrase "$2" \
    --quick-gen-key "$1" ed25519 sign never
  GNUPGHOME="${home}" gpg --batch --pinentry-mode loopback \
    --passphrase "$2" --armor --export-secret-keys
  GNUPGHOME="${home}" gpgconf --kill all
  rm -rf "${home}"
}
CHOOK_APT_KEY="$(key "chook test repository <test@example.invalid>" pw)"
CHOOK_APT_KEY_PASSWORD=pw
export CHOOK_APT_KEY CHOOK_APT_KEY_PASSWORD
/src/scripts/apt-repo.sh /dist /srv/apt > /dev/null
( cd /srv && python3 -m http.server 8765 --bind 127.0.0.1 \
  > /dev/null 2>&1 & )
sleep 1
# What users do, from docs/install.md.
install -d -m 755 /etc/apt/keyrings
cp /srv/apt/chook.gpg /etc/apt/keyrings/chook.gpg
echo "deb [signed-by=/etc/apt/keyrings/chook.gpg]" \
  "http://127.0.0.1:8765/apt stable main" > /etc/apt/sources.list.d/chook.list
apt-get update -qq
arch="$(dpkg --print-architecture)"
pkgs="chook"
if [ "${arch}" = amd64 ]; then
  pkgs="chook chook-gui"
fi
# shellcheck disable=SC2086
apt-get install -y -qq --no-install-recommends ${pkgs} > /dev/null
chook --version
if [ "${arch}" = amd64 ]; then
  chook-gui --version
fi
echo "installed from the repository: ${pkgs}"
# A package list changed after signing.
echo "Package: evil" >> /srv/apt/dists/stable/main/binary-${arch}/Packages
rm -f /srv/apt/dists/stable/main/binary-${arch}/Packages.gz
rm -rf /var/lib/apt/lists/*
if apt-get update -qq 2> /tmp/err && apt-cache show evil > /dev/null 2>&1; then
  echo "apt took a changed package list" >&2
  exit 1
fi
echo "changed package list: refused"
# Signed by another key.
CHOOK_APT_KEY="$(key "someone else <other@example.invalid>" pw)"
/src/scripts/apt-repo.sh /dist /srv/apt > /dev/null
rm -rf /var/lib/apt/lists/*
if apt-get update -qq 2> /tmp/err; then
  if ! grep -q "NO_PUBKEY\|not signed\|signature" /tmp/err; then
    echo "apt took a repository signed by another key" >&2
    exit 1
  fi
fi
grep -q "NO_PUBKEY\|signature\|not signed" /tmp/err
echo "other key: refused"
'

main() {
  enter_repo
  require docker
  local dist
  dist="$(realpath "${1:-dist}")"
  local image="${TEST_IMAGE:-debian:trixie}"
  echo "== ${image}"
  docker run --rm --volume "${PWD}:/src:ro" --volume "${dist}:/dist:ro" \
    "${image}" sh -c "${IN_CONTAINER}"
}

main "$@"
