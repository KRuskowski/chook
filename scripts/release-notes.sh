#!/usr/bin/env bash
#
# Prints the CHANGELOG.md section for a version, for the GitHub release
# notes: the text under "## <version>" up to the next "## " heading. Falls
# back to the "## Unreleased" section when the version has none yet, and
# fails when neither exists or the section is empty.
#
# Usage: scripts/release-notes.sh VERSION   (with or without leading "v")
# CHANGELOG_FILE reads another file than CHANGELOG.md.

set -euo pipefail

# shellcheck source=scripts/lib.sh
source "$(dirname "$0")/lib.sh"

# Prints the body of section "## $1" of CHANGELOG.md without leading and
# trailing blank lines.
section() {
  awk -v want="$1" '
    /^## / {
      if (found) exit
      heading = substr($0, 4)
      sub(/[[:space:]]+$/, "", heading)
      found = (heading == want)
      next
    }
    found {
      lines[++n] = $0
      if ($0 ~ /[^[:space:]]/) {
        if (!first) first = n
        last = n
      }
    }
    END {
      for (i = first; first && i <= last; i++) print lines[i]
    }
  ' "${CHANGELOG_FILE:-CHANGELOG.md}"
}

main() {
  (( $# == 1 )) || die "usage: $0 VERSION"
  cd "$(dirname "$0")/.."
  local version="${1#v}"
  local notes
  notes="$(section "${version}")"
  if [[ -z "${notes}" ]]; then
    err "CHANGELOG.md has no '## ${version}' section, using '## Unreleased'"
    notes="$(section "Unreleased")"
  fi
  [[ -n "${notes}" ]] || die "no release notes for ${version} in CHANGELOG.md"
  echo "${notes}"
}

main "$@"
