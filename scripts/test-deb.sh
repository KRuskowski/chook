#!/usr/bin/env bash
#
# Installs each Debian package in clean containers of the supported
# distributions and checks it: the binary runs, the man page and the
# completions are where the shells look for them, the AppArmor profile is
# installed where AppArmor 4 is (and parses) and left out elsewhere, and
# `apt remove` takes everything away again. A container has no AppArmor
# of its own, so the profile is only parsed there, not loaded. arm64
# packages run through QEMU user emulation (binfmt_misc), which the host
# must have set up.
#
# The desktop app's package (chook-gui_*.deb) is installed together with
# the chook package of the same architecture from the same folder: the
# program runs (`--version`; no display is needed for that), the
# libraries it opens at run time came with its dependencies, the app menu
# entry is valid, and `apt remove` takes it away again.
#
# Usage: scripts/test-deb.sh [DEB...]   (default: dist/chook_*.deb)
# TEST_IMAGES overrides the image list (space separated).

set -euo pipefail

# shellcheck source=scripts/lib.sh
source "$(dirname "$0")/lib.sh"

readonly DEFAULT_IMAGES=(
  debian:trixie debian:bookworm ubuntu:24.04 ubuntu:22.04
)

# Runs inside the container, with the package mounted at /pkg/$1.
# shellcheck disable=SC2016  # expanded by the container's shell
readonly IN_CONTAINER='
set -eu
deb="/pkg/$1"
export DEBIAN_FRONTEND=noninteractive
# Ubuntu images are minimized: dpkg leaves out man pages and docs, and
# /usr/bin/man is diverted to a stub. Undo both (as `unminimize` does) so
# the package installs as on a normal system.
rm -f /etc/dpkg/dpkg.cfg.d/excludes
if [ -n "$(dpkg-divert --list /usr/bin/man)" ]; then
  rm -f /usr/bin/man
  dpkg-divert --quiet --local --remove --rename /usr/bin/man
fi
apt-get update -qq
apt-get install -y -qq --no-install-recommends man-db zsh fish \
  desktop-file-utils apparmor > /dev/null
apt-get install -y -qq --no-install-recommends "${deb}" > /dev/null
echo "installed: $(dpkg-query -W -f "\${Package} \${Version} \${Architecture}" \
  chook)"

chook --version
chook --providers > /tmp/providers
grep -q openai /tmp/providers
echo "chook --providers: ok ($(wc -l < /tmp/providers) lines)"
echo "man page: $(man -w chook)"
man chook 2> /dev/null | grep -q chook

bash_c=/usr/share/bash-completion/completions/chook
zsh_c=/usr/share/zsh/vendor-completions/_chook
fish_c=/usr/share/fish/vendor_completions.d/chook.fish
for f in "${bash_c}" "${zsh_c}" "${fish_c}" /usr/share/doc/chook/copyright \
  /usr/share/doc/chook/changelog.gz; do
  test -s "${f}"
done
bash -c ". ${bash_c} && complete -p chook" > /dev/null
zsh -n "${zsh_c}"
fish --no-execute "${fish_c}"
echo "completions (bash, zsh, fish) and docs: ok"

desktop=/usr/share/applications/chook.desktop
desktop-file-validate "${desktop}"
grep -qx "Exec=chook" "${desktop}"
grep -qx "Terminal=true" "${desktop}"
icons=/usr/share/icons/hicolor
for size in 16 24 32 48 64 128 256 512; do
  test -s "${icons}/${size}x${size}/apps/chook.png"
done
test -s "${icons}/scalable/apps/chook.svg"
echo "app menu entry and icons: ok"

profile=/etc/apparmor.d/chook
if [ -e /etc/apparmor.d/abi/4.0 ]; then
  grep -q "^profile chook /usr/bin/chook flags=(unconfined) {" "${profile}"
  grep -qx "  userns," "${profile}"
  apparmor_parser --skip-kernel-load --skip-cache "${profile}"
  echo "AppArmor profile: installed, parses"
elif [ -e "${profile}" ]; then
  echo "${profile} installed, but there is no AppArmor 4 here" >&2
  exit 1
else
  echo "AppArmor profile: not installed (AppArmor $(apparmor_parser \
    --version | sed -n "s/.*version //p"))"
fi

files="$(dpkg -L chook | while read -r p; do [ -f "${p}" ] && echo "${p}"; \
  done)"
apt-get remove -y -qq chook > /dev/null
if [ -e /usr/bin/chook ]; then
  echo "/usr/bin/chook still there after apt remove" >&2
  exit 1
fi
for f in ${files}; do
  if [ -e "${f}" ]; then
    echo "left behind after apt remove: ${f}" >&2
    exit 1
  fi
done
if [ -e "${profile}" ]; then
  echo "left behind after apt remove: ${profile}" >&2
  exit 1
fi
if dpkg-query -W chook > /dev/null 2>&1; then
  echo "dpkg still knows chook: $(dpkg-query -W -f "\${Status}" chook)" >&2
  exit 1
fi
echo "apt remove: all $(echo "${files}" | wc -l) files gone"
'

# Runs inside the container, with the packages mounted at /pkg: $1 is
# chook-gui, $2 the chook package it depends on.
# shellcheck disable=SC2016  # expanded by the container's shell
readonly IN_CONTAINER_GUI='
set -eu
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq
apt-get install -y -qq --no-install-recommends desktop-file-utils \
  > /dev/null
apt-get install -y -qq --no-install-recommends "/pkg/$1" "/pkg/$2" \
  > /dev/null
echo "installed: $(dpkg-query -W -f "\${Package} \${Version}" chook-gui)"

chook-gui --version
chook-gui --help | grep -q chook

# What winit and wgpu open at run time (scripts/package-gui.sh): one of
# Vulkan or EGL, everything else always.
libs="$(ldconfig -p)"
for lib in libxkbcommon.so.0 libwayland-client.so.0 libX11.so.6 \
  libX11-xcb.so.1 libxcb.so.1 libXcursor.so.1 libXi.so.6 \
  libxkbcommon-x11.so.0; do
  if ! echo "${libs}" | grep -qF "${lib} "; then
    echo "${lib} is missing after installing chook-gui" >&2
    exit 1
  fi
done
if ! echo "${libs}" | grep -qE "lib(vulkan\.so\.1|EGL\.so\.1) "; then
  echo "neither libvulkan.so.1 nor libEGL.so.1 after installing" >&2
  exit 1
fi
echo "run-time libraries: ok"

desktop=/usr/share/applications/chook-gui.desktop
desktop-file-validate "${desktop}"
grep -qx "Exec=chook-gui %f" "${desktop}"
grep -qx "Icon=chook" "${desktop}"
test -s /usr/share/icons/hicolor/scalable/apps/chook.svg
echo "app menu entry: ok"

files="$(dpkg -L chook-gui | while read -r p; do [ -f "${p}" ] \
  && echo "${p}"; done)"
apt-get remove -y -qq chook-gui > /dev/null
for f in ${files}; do
  if [ -e "${f}" ]; then
    echo "left behind after apt remove: ${f}" >&2
    exit 1
  fi
done
echo "apt remove: all $(echo "${files}" | wc -l) files gone"
'

# Tests the package $1 on image $2: chook alone, or chook-gui with chook.
run_test() {
  local deb="$1"
  local image="$2"
  local arch dir
  arch="$(dpkg-deb --field "${deb}" Architecture)"
  dir="$(realpath "$(dirname "${deb}")")"
  local script="${IN_CONTAINER}"
  local args=("$(basename "${deb}")")
  if [[ "$(dpkg-deb --field "${deb}" Package)" == "chook-gui" ]]; then
    local chook=("${dir}"/chook_*_"${arch}".deb)
    if [[ ! -f "${chook[0]}" ]]; then
      err "no chook_*_${arch}.deb next to ${deb}, which chook-gui needs"
      return 1
    fi
    script="${IN_CONTAINER_GUI}"
    args+=("$(basename "${chook[0]}")")
  fi
  docker run --rm --platform "linux/${arch}" --volume "${dir}:/pkg:ro" \
    "${image}" sh -c "${script}" sh "${args[@]}"
}

main() {
  enter_repo
  require docker dpkg-deb
  local debs=("$@")
  if (( ${#debs[@]} == 0 )); then
    debs=(dist/chook_*.deb)
  fi
  local images=("${DEFAULT_IMAGES[@]}")
  if [[ -n "${TEST_IMAGES:-}" ]]; then
    read -r -a images <<< "${TEST_IMAGES}"
  fi

  local deb image arch failed=0
  for deb in "${debs[@]}"; do
    [[ -f "${deb}" ]] || die "no such package: ${deb}"
    arch="$(dpkg-deb --field "${deb}" Architecture)"
    for image in "${images[@]}"; do
      echo "=== $(basename "${deb}") on ${image} (linux/${arch})"
      if run_test "${deb}" "${image}"; then
        echo "=== PASS $(basename "${deb}") on ${image}"
      else
        echo "=== FAIL $(basename "${deb}") on ${image}"
        failed=1
      fi
    done
  done
  return "${failed}"
}

main "$@"
