# Desktop Subsystem for Android (DSA)
# Takes an app an earlier version of DSA compiled with ART's speed filter back to speed-profile,
# as the agent asks while the guest is idle (vendor.dsa.app.compile, dsa-app-memory.rc): the
# package's name. The answer goes to the agent as a broadcast with the package and a result:
#   lowered   the package was compiled with speed from a shell, and is not any more
#   kept      it was not, so it is left alone: something else compiled it since
#   failed    the package manager refused, the compile failed, or there is no such package
#
# ART compiles an app again only for a better filter than it has, so the way down is a forced
# compile. With the app's profile (its own, or the one its package brought) the result is
# speed-profile, and without any it is verify, as at an install; ART's background job raises
# that once the app has been used enough to have a profile. The profile is kept, which
# "cmd package compile --reset" would clear.
#
# ART records a compile asked for from a shell with the reason "cmdline", as DSA's speed compile
# was. An app compiled with speed by its install or the image has another reason, and stays.

tag=DsaAppCompile
agent=io.github.thisisthepy.dsa.agent

# The compiler filter and the compile reason of the base APK's code for the primary ABI, as
# "speed cmdline", from ART's dump of the package (as gapps-compile.sh reads it). Empty when
# the package is not installed.
status() {
    cmd package art dump "$1" 2>/dev/null |
        sed -n '/path: /,/\[primary-abi\]/{
/\[primary-abi\]/{
s/.*\[status=\([^]]*\)\] \[reason=\([^]]*\)\].*/\1 \2/p
q
}
}'
}

lower() {
    case "$1" in
        "" | *[!A-Za-z0-9._]*) echo failed; return ;;
    esac
    before=$(status "$1")
    case "$before" in
        "") echo failed; return ;;
        "speed cmdline") ;;
        *) echo kept; return ;;
    esac
    cmd package compile -m speed-profile -p PRIORITY_BACKGROUND -f "$1" > /dev/null 2>&1
    after=$(status "$1")
    case "$after" in
        "" | "speed cmdline")
            log -p w -t "$tag" "could not compile $1 back from speed (it is '$after')"
            echo failed
            ;;
        *)
            log -t "$tag" "compiled $1 back from speed: $after"
            echo lowered
            ;;
    esac
}

# The broadcast returns once the agent has taken it, and has asked for the next package.
while :; do
    asked=$(getprop vendor.dsa.app.compile)
    result=$(lower "$asked")
    cmd activity broadcast --user 0 -a "$agent.SPEED_UNDO_ANSWER" -p "$agent" \
        --es package "$asked" --es result "$result" > /dev/null 2>&1
    [ "$(getprop vendor.dsa.app.compile)" = "$asked" ] && break
done
