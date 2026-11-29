#!/usr/bin/env bash
#
# Signs a release's SHA256SUMS with minisign: DIST/SHA256SUMS.minisig,
# with the trusted comment `chook VERSION`, which chook checks before it
# installs an update (crates/chook-core/src/updates/verify.rs). Then
# checks the signature with the public key PUBKEY (the one built into
# chook), so a secret key that does not belong to it fails the release.
#
# The secret key (the contents of the file `minisign -G` wrote) comes
# from CHOOK_SIGNING_KEY, its password from CHOOK_SIGNING_PASSWORD (empty
# for a key made with -W). The key is written to a private temporary file
# for minisign and deleted right after. Without CHOOK_SIGNING_KEY the
# script fails: a release is never published unsigned.
#
# Usage: scripts/sign-release.sh DIST VERSION PUBKEY

set -euo pipefail

# shellcheck source=scripts/lib.sh
source "$(dirname "$0")/lib.sh"

main() {
  if (( $# != 3 )); then
    die "usage: scripts/sign-release.sh DIST VERSION PUBKEY"
  fi
  local dist="$1"
  local version="$2"
  local pubkey="$3"
  require minisign
  if [[ -z "${CHOOK_SIGNING_KEY:-}" ]]; then
    die "CHOOK_SIGNING_KEY is not set: the release cannot be signed." \
      "Store the release key as a GitHub Actions secret (see 'Setting up" \
      "the keys' in docs/updates.md); releases are never published unsigned."
  fi
  [[ -s "${pubkey}" ]] || die "no public key at ${pubkey}"
  [[ -s "${dist}/SHA256SUMS" ]] || die "no ${dist}/SHA256SUMS"
  local tmp
  tmp="$(mktemp -d)"
  # shellcheck disable=SC2064  # the folder is fixed now
  trap "rm -rf '${tmp}'" EXIT
  chmod 700 "${tmp}"
  ( umask 077; printf '%s\n' "${CHOOK_SIGNING_KEY}" > "${tmp}/key" )
  rm -f "${dist}/SHA256SUMS.minisig"
  printf '%s\n' "${CHOOK_SIGNING_PASSWORD:-}" \
    | minisign -S -s "${tmp}/key" -m "${dist}/SHA256SUMS" \
      -x "${dist}/SHA256SUMS.minisig" -t "chook ${version}" > /dev/null
  rm -f "${tmp}/key"
  local out
  if ! out="$(minisign -V -p "${pubkey}" -m "${dist}/SHA256SUMS" \
    -x "${dist}/SHA256SUMS.minisig")"; then
    rm -f "${dist}/SHA256SUMS.minisig"
    die "the signature does not verify with ${pubkey}: the secret key in" \
      "CHOOK_SIGNING_KEY is not the one chook trusts"
  fi
  if ! grep -qx "Trusted comment: chook ${version}" <<< "${out}"; then
    rm -f "${dist}/SHA256SUMS.minisig"
    die "unexpected trusted comment: ${out}"
  fi
  echo "signed ${dist}/SHA256SUMS for chook ${version}"
}

main "$@"
