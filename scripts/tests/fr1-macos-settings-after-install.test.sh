#!/usr/bin/env bash
# Checks that the macOS package opens DSA's settings for the user after a first installation, and
# not after an update or an installation from the command line. The package's own scripts run, with
# stand-ins for the programs of macOS that they call.
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
scripts="$root/subsystems/dsa/host/platform/macos/packaging/scripts"

fail() {
    echo "fr1 settings after a macOS installation: $*" >&2
    exit 1
}

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/bin"
printf '#!/bin/sh\necho someone\n' >"$work/bin/stat"
printf '#!/bin/sh\necho 501\n' >"$work/bin/id"
printf '#!/bin/sh\necho "$@" >>"%s/asked"\n' "$work" >"$work/bin/launchctl"
chmod +x "$work/bin/"*
sed "s|/bin/launchctl|$work/bin/launchctl|g" "$scripts/postinstall" >"$work/postinstall"

# installs <name> <command line: 1 or empty> <installed before: yes or no>
installs() {
    local apps="$work/$1" temp="$work/$1-temp"
    mkdir -p "$apps" "$temp"
    [[ "$3" == no ]] || mkdir -p "$apps/DSA.app"
    INSTALLER_TEMP="$temp" sh "$scripts/preinstall" package "$apps"
    mkdir -p "$apps/DSA.app/Contents/MacOS"
    printf '#!/bin/sh\n' >"$apps/DSA.app/Contents/MacOS/dsa-hostd"
    chmod +x "$apps/DSA.app/Contents/MacOS/dsa-hostd"
    : >"$work/asked"
    COMMAND_LINE_INSTALL="$2" INSTALLER_TEMP="$temp" PATH="$work/bin:$PATH" \
        sh "$work/postinstall" package "$apps"
    grep -q 'install-agent' "$work/asked" || fail "$1: the agents were not registered"
}

opens() { grep -q "/usr/bin/open $work/$1/DSA.app" "$work/asked"; }

installs first "" no
opens first || fail "a first installation opens nothing"
installs update "" yes
! opens update || fail "an update opens the settings"
installs silent 1 no
! opens silent || fail "an installation from the command line opens the settings"

echo "fr1 settings after a macOS installation: ok"
