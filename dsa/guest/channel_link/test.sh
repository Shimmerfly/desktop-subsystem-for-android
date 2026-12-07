#!/usr/bin/env bash
# Builds and runs, on the build machine, the tests of the channel link the guest HALs share:
# when they subscribe to the control channel daemon, against fake daemons on a real thread.
#
#   dsa/guest/channel_link/test.sh
#
# Needs a C++17 compiler. Output goes to the ignored build/ folder beside this script.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
out="$here/build/test"
cxx="${CXX:-c++}"

rm -rf "$out"
mkdir -p "$out"

"$cxx" -std=c++17 -Wall -Wextra -Werror -I"$here" -I"$here/tests" \
    "$here/channel_link.cpp" "$here/tests/channel_link_test.cpp" \
    -pthread -o "$out/channel_link_test"
"$out/channel_link_test"
