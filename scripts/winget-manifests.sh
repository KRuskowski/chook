#!/usr/bin/env bash
#
# Writes the winget manifests for a release's MSI, in the layout of
# microsoft/winget-pkgs:
#
#   OUT/manifests/k/KRuskowski/chook/<version>/
#     KRuskowski.chook.yaml                 version
#     KRuskowski.chook.installer.yaml       the MSI, per user and per
#                                           machine (ALLUSERS=1)
#     KRuskowski.chook.locale.en-US.yaml    name, description, licence
#
# The MSI's ProductCode is read with msiinfo (msitools), its SHA-256 from
# the file. The release workflow submits these to winget-pkgs when the
# WINGET_TOKEN secret is set (see docs/updates.md) and keeps them as an
# artefact either way. `winget validate --manifest <folder>` checks them on
# Windows.
#
# Usage: scripts/winget-manifests.sh VERSION MSI OUT

set -euo pipefail

# shellcheck source=scripts/lib.sh
source "$(dirname "$0")/lib.sh"

readonly ID="KRuskowski.chook"
readonly MANIFEST_VERSION="1.9.0"
readonly UPGRADE_CODE="{4FA11303-5328-4C07-9645-012D08ED5754}"

main() {
  if (( $# != 3 )); then
    die "usage: scripts/winget-manifests.sh VERSION MSI OUT"
  fi
  local version="$1"
  local msi="$2"
  local out="$3"
  require sha256sum
  local sha product
  sha="$(sha256sum "${msi}" | cut -d ' ' -f 1 | tr '[:lower:]' '[:upper:]')"
  if [[ -n "${MSI_PRODUCT_CODE:-}" ]]; then
    product="${MSI_PRODUCT_CODE}"
  else
    require msiinfo
    product="$(msiinfo export "${msi}" Property \
      | awk -F '\t' '$1 == "ProductCode" { print $2 }' | tr -d '\r')"
  fi
  [[ "${product}" =~ ^\{[0-9A-F-]{36}\}$ ]] \
    || die "no ProductCode in ${msi} ('${product}')"
  local url="https://github.com/KRuskowski/chook/releases/download/v${version}/$(basename "${msi}")"
  local dir="${out}/manifests/k/KRuskowski/chook/${version}"
  mkdir -p "${dir}"

  cat > "${dir}/${ID}.yaml" << EOF
# Created by scripts/winget-manifests.sh
# yaml-language-server: \$schema=https://aka.ms/winget-manifest.version.${MANIFEST_VERSION}.schema.json
PackageIdentifier: ${ID}
PackageVersion: ${version}
DefaultLocale: en-US
ManifestType: version
ManifestVersion: ${MANIFEST_VERSION}
EOF

  cat > "${dir}/${ID}.installer.yaml" << EOF
# Created by scripts/winget-manifests.sh
# yaml-language-server: \$schema=https://aka.ms/winget-manifest.installer.${MANIFEST_VERSION}.schema.json
PackageIdentifier: ${ID}
PackageVersion: ${version}
MinimumOSVersion: 10.0.17763.0
InstallerType: msi
UpgradeBehavior: install
ProductCode: '${product}'
AppsAndFeaturesEntries:
- UpgradeCode: '${UPGRADE_CODE}'
Commands:
- chook
- chook-gui
Installers:
- Architecture: x64
  Scope: user
  InstallerUrl: ${url}
  InstallerSha256: ${sha}
- Architecture: x64
  Scope: machine
  InstallerUrl: ${url}
  InstallerSha256: ${sha}
  InstallerSwitches:
    Custom: ALLUSERS=1
ManifestType: installer
ManifestVersion: ${MANIFEST_VERSION}
EOF

  cat > "${dir}/${ID}.locale.en-US.yaml" << EOF
# Created by scripts/winget-manifests.sh
# yaml-language-server: \$schema=https://aka.ms/winget-manifest.defaultLocale.${MANIFEST_VERSION}.schema.json
PackageIdentifier: ${ID}
PackageVersion: ${version}
PackageLocale: en-US
Publisher: Karl Ruskowski
PublisherUrl: https://github.com/KRuskowski
PublisherSupportUrl: https://github.com/KRuskowski/chook/issues
PackageName: chook
PackageUrl: https://github.com/KRuskowski/chook
License: MIT
LicenseUrl: https://github.com/KRuskowski/chook/blob/main/LICENSE
ShortDescription: An AI assistant for the terminal and the desktop, for any OpenAI-compatible service and Claude.
Description: chook reads, searches and changes the files of the folder it starts in, shows every change before it is made, and is locked into that folder by Windows' AppContainer sandbox. It comes with a desktop app.
Moniker: chook
Tags:
- ai
- assistant
- chat
- cli
- llm
ReleaseNotesUrl: https://github.com/KRuskowski/chook/releases/tag/v${version}
ManifestType: defaultLocale
ManifestVersion: ${MANIFEST_VERSION}
EOF
  echo "winget manifests in ${dir}"
}

main "$@"
