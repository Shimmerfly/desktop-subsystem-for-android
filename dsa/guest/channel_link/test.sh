#!/usr/bin/env bash
# Builds and runs, on the build machine, the tests of the channel link the Bluetooth, GNSS,
# power and health HALs share: when they subscribe to the control channel daemon, against fake
# daemons on a real thread.
#
#   dsa/guest/channel_link/test.sh
#
# Needs a C++17 compiler. Output goes to the ignored build/ folder beside this script.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
guest="$(cd "$here/.." && pwd)"
out="$here/build/test"
cxx="${CXX:-c++}"
client="$here/channel_client.cpp"
failed=0

# The binder client needs the NDK to build, so these are read from its source.

# The service manager's registration callback owns one strong reference to the binder it
# hands over; the client must take it over, or every registration leaks one.
fr26_pr4_the_client_takes_over_each_registrations_reference() {
    awk '/^void ChannelClient::onRegistered\(/ {f=1} f && /ndk::SpAIBinder\(binder\)/ {found=1} f && /^}/ {f=0} END {exit !found}' "$client"
}

# The registration hands the daemon over, and a process the service manager refuses to report
# to may not find the service either: the client never looks the daemon up, once or on a timer.
fr26_pr4_the_client_never_looks_the_daemon_up() {
    ! grep -nE 'AServiceManager_(checkService|getService|waitForService|waitForServiceWithTimeout)' "$client"
}

# One client for every HAL: none keeps a copy of its own, and each builds this one.
fr26_pr4_every_hal_builds_the_one_channel_client() {
    local ok=0 hal
    for hal in bluetooth gnss power; do
        if [[ -e "$guest/$hal/src/channel_client.cpp" || -e "$guest/$hal/src/channel_link.cpp" ]]; then
            echo "dsa/guest/$hal keeps its own channel client; it must build dsa/guest/channel_link" >&2
            ok=1
        fi
        if ! grep -q 'dsa/guest/channel_link/channel_client.cpp' "$guest/$hal/CMakeLists.txt" ||
            ! grep -q 'dsa/guest/channel_link/channel_link.cpp' "$guest/$hal/CMakeLists.txt"; then
            echo "dsa/guest/$hal/CMakeLists.txt does not build dsa/guest/channel_link" >&2
            ok=1
        fi
    done
    return "$ok"
}

for check in fr26_pr4_the_client_takes_over_each_registrations_reference \
    fr26_pr4_the_client_never_looks_the_daemon_up \
    fr26_pr4_every_hal_builds_the_one_channel_client; do
    if "$check"; then
        echo "ok   $check"
    else
        echo "FAIL $check"
        failed=1
    fi
done

rm -rf "$out"
mkdir -p "$out"

"$cxx" -std=c++17 -Wall -Wextra -Werror -I"$here" -I"$here/tests" \
    "$here/channel_link.cpp" "$here/tests/channel_link_test.cpp" \
    -pthread -o "$out/channel_link_test"
"$out/channel_link_test" || failed=1

exit "$failed"
