#!/usr/bin/env bash
# Builds and runs, on the build machine, the tests of the channel link the hwcomposer and the
# Bluetooth, GNSS, power and health HALs share: when they subscribe to the control channel
# daemon, against fake daemons on a real thread.
#
#   subsystems/dsa/guest/channel_link/test.sh
#
# Needs a C++17 compiler. Output goes to the ignored build/ folder beside this script.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
guest="$(cd "$here/.." && pwd)"
out="$here/build/test"
cxx="${CXX:-c++}"
client="$here/channel_client.cpp"
failed=0

# The programs that reach the daemon, each by its folder under subsystems/dsa/guest.
users=(hwcomposer bluetooth power)

# Every channel client in the guest: the shared one, and any a program still keeps of its own,
# so a copy left behind fails the checks below as well as the one that forbids it.
clients=("$client")
for user in "${users[@]}"; do
    if [[ -e "$guest/$user/src/channel_client.cpp" ]]; then
        clients+=("$guest/$user/src/channel_client.cpp")
    fi
done

# The binder client needs the NDK to build, so these are read from its source.

# The service manager's registration callback owns one strong reference to the binder it
# hands over; the client must take it over, or every registration leaks one.
fr3_fr26_pr4_the_client_takes_over_each_registrations_reference() {
    awk '/^void ChannelClient::onRegistered\(/ {f=1} f && /ndk::SpAIBinder\(binder\)/ {found=1} f && /^}/ {f=0} END {exit !found}' "$client"
}

# The registration hands the daemon over, and a process the service manager refuses to report
# to may not find the service either: no client looks the daemon up, once or on a timer.
fr3_fr26_pr4_the_client_never_looks_the_daemon_up() {
    ! grep -nE 'AServiceManager_(checkService|getService|waitForService|waitForServiceWithTimeout)' "${clients[@]}"
}

# The registration notice and the daemon's death are the only events that move a client: none
# waits with a timeout, sleeps or arms a timer to look for the daemon again.
fr3_fr26_pr4_no_channel_client_wakes_on_a_timer() {
    ! grep -nE '\b(wait_for|wait_until|sleep_for|sleep_until|usleep|nanosleep|alarm)\(|timerfd_' \
        "$here/channel_link.cpp" "$here/channel_link.h" "$here/channel_client.h" "${clients[@]}"
}

# Every death notice comes with one cookie, so the notice alone does not say which daemon died.
# A client hands it to the link, which lets go of the daemon only if that one is dead; a client
# that drops its connection on any notice is cut from a restarted daemon by the old one's late
# death.
fr3_fr26_pr4_a_death_notice_lets_go_only_of_a_dead_daemon() {
    local ok=0 file
    for file in "${clients[@]}"; do
        if ! awk '/^void ChannelClient::onBinderDied\(/ {f=1} f && /mLink\.died\(\)/ {found=1} f && /\.reset\(\)|mLost = true/ {cut=1} f && /^}/ {f=0} END {exit !(found && !cut)}' "$file"; then
            echo "${file#"$guest/"}: the death notice does not go through the link's died()" >&2
            ok=1
        fi
    done
    return "$ok"
}

# One client for every program: none keeps a copy of its own, and each builds this one.
fr3_fr26_pr4_every_hal_builds_the_one_channel_client() {
    local ok=0 user
    for user in "${users[@]}"; do
        if [[ -e "$guest/$user/src/channel_client.cpp" || -e "$guest/$user/src/channel_link.cpp" ]]; then
            echo "subsystems/dsa/guest/$user keeps its own channel client; it must build subsystems/dsa/guest/channel_link" >&2
            ok=1
        fi
        if ! grep -q 'subsystems/dsa/guest/channel_link/channel_client.cpp' "$guest/$user/CMakeLists.txt" ||
            ! grep -q 'subsystems/dsa/guest/channel_link/channel_link.cpp' "$guest/$user/CMakeLists.txt"; then
            echo "subsystems/dsa/guest/$user/CMakeLists.txt does not build subsystems/dsa/guest/channel_link" >&2
            ok=1
        fi
    done
    return "$ok"
}

for check in fr3_fr26_pr4_the_client_takes_over_each_registrations_reference \
    fr3_fr26_pr4_the_client_never_looks_the_daemon_up \
    fr3_fr26_pr4_no_channel_client_wakes_on_a_timer \
    fr3_fr26_pr4_a_death_notice_lets_go_only_of_a_dead_daemon \
    fr3_fr26_pr4_every_hal_builds_the_one_channel_client; do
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
