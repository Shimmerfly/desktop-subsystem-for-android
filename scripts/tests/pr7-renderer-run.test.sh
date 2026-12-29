#!/usr/bin/env bash
# Checks that every build links the host graphics renderer made from its own renderer sources
# (.github/scripts/graphics/find-renderer-run.sh), never merely the newest Graphics test run.
#
# Development build 79 (develop 615db2bd3) linked the renderer of Graphics test run 47642746712
# (commit 90a7eb782), the newest that had passed, made before the allocator kept the release
# slots at the start of a fixed data region out of every grant. Its first grant of every
# allocation was offset 0, the window manager's renderer process refused to commit pages there
# ("the grant lies outside the data region"), the range went back to the free list, and every
# host-visible allocation after it was copied through the stream. This test replays that: the
# newest run is made from the old allocator, an older one from this commit's.
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
find_run="$root/.github/scripts/graphics/find-renderer-run.sh"

fail() {
    echo "renderer run: $*" >&2
    exit 1
}

[[ -f "$find_run" ]] || fail "there is no script that finds the renderer of the build's own sources"

# Nothing that links a renderer takes the newest Graphics test run by itself any more.
if grep -rn -- '--workflow test-graphics.yml' "$root/.github/workflows" "$root/.github/actions" \
    | grep -v 'workflow run test-graphics.yml'; then
    fail "a workflow still picks a Graphics test run without comparing its renderer sources"
fi
for file in "$root/.github/actions/windows-installer/action.yml" \
    "$root/.github/workflows/test-installer.yml" "$root/.github/workflows/release-image.yml"; do
    grep -q 'find-renderer-run.sh' "$file" || fail "$(basename "$file") does not use find-renderer-run.sh"
done
[[ "$(grep -c 'find-renderer-run.sh' "$root/.github/workflows/release-image.yml")" -ge 2 ]] \
    || fail "the release's ARM64 and macOS renderers are not both found by their sources"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

# A repository with the renderer's sources, at the allocator before the fix and after it.
repo="$work/repo"
git init -q "$repo"
commit() {
    git -C "$repo" add -A
    git -C "$repo" -c user.name=test -c user.email=test@example.com commit -q -m "$1"
    git -C "$repo" rev-parse HEAD
}
mkdir -p "$repo/dsx/hal/graphics/renderer" "$repo/dsx/hal/graphics/include" "$repo/patches/gfxstream" \
    "$repo/patches/aemu" "$repo/patches/mesa" "$repo/subsystems/dsa/graphics/tests"
echo 'project(dsx_gfx)' > "$repo/dsx/hal/graphics/renderer/CMakeLists.txt"
echo '# 0037 share host-visible memory' > "$repo/patches/gfxstream/0037.patch"
echo '# 0001 yield without the x86 pause instruction' > "$repo/patches/aemu/0001.patch"
echo '# 0001 a guest driver patch' > "$repo/patches/mesa/0001.patch"
echo 'mFree.emplace(0, mWindowLength);' > "$repo/dsx/hal/graphics/include/dsx_graphics_memory.h"
echo 'test 1' > "$repo/subsystems/dsa/graphics/tests/graphics_memory_test.cpp"
old="$(commit 'allocator that grants from offset 0')"
echo 'mFree.emplace(ackBytes, mWindowLength - ackBytes);' > "$repo/dsx/hal/graphics/include/dsx_graphics_memory.h"
fixed="$(commit 'allocator that keeps the release slots out')"
# A change outside the renderer's sources does not ask for another renderer.
echo 'test 2' > "$repo/subsystems/dsa/graphics/tests/graphics_memory_test.cpp"
mkdir -p "$repo/subsystems/dsa/host"
echo 'fn main() {}' > "$repo/subsystems/dsa/host/main.rs"
head="$(commit 'a test and the host change')"

# A stand-in gh that answers from files: $RUNS/<workflow> holds "<run> <sha>" lines, $JOBS/<run>
# the job's conclusion, $ARTIFACTS/<run> the ID of the artifact while the run holds it; a commit's
# trees come from the repository above, with a directory that is not the renderer's beside them.
mkdir -p "$work/bin" "$work/runs" "$work/jobs" "$work/artifacts"
cat > "$work/bin/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
if [[ -s "$FAILURES" ]]; then
    head -n 1 "$FAILURES" >&2
    sed -i 1d "$FAILURES"
    exit 1
fi
[[ "$1" == api ]] || { echo "unexpected gh $*" >&2; exit 1; }
path="$2"
[[ "$path" == --paginate ]] && path="$3"
case "$path" in
    repos/*/contents/*\?ref=*)
        sha="${path##*ref=}"
        parent="${path#*/contents/}"
        parent="${parent%%\?*}"
        git -C "$REPO" ls-tree -d "$sha:$parent" | while IFS=$'\t' read -r meta name; do
            printf '%s=%s\r\n' "$name" "${meta##* }"
        done
        ;;
    repos/*/actions/runs/*/jobs*)
        # As GitHub does for a run of 89 jobs: it takes longer than the 10 s a request may.
        if ((${path##*per_page=} > 50)); then
            echo "gh: Server Error (HTTP 502)" >&2
            exit 1
        fi
        run="${path#*actions/runs/}"
        cat "$JOBS/${run%%/*}" 2>/dev/null || true
        ;;
    repos/*/actions/artifacts\?name=host-gfxstream-windows\&*)
        cat "$RUNS"/* | while read -r run sha; do
            id="$(cat "$ARTIFACTS/$run" 2>/dev/null || true)"
            [[ -z "$id" ]] || printf '%s %s %s\r\n' "$run" "$sha" "$id"
        done
        ;;
    repos/*/actions/runs/*)
        file="$(grep -l "^${path##*/} " "$RUNS"/*)"
        printf '.github/workflows/%s\r\n' "${file##*/}"
        ;;
    *) echo "unexpected gh $*" >&2; exit 1 ;;
esac
EOF
chmod +x "$work/bin/gh"

find_renderer() {
    (cd "$repo" && PATH="$work/bin:$PATH" REPO="$repo" RUNS="$work/runs" JOBS="$work/jobs" \
        ARTIFACTS="$work/artifacts" FAILURES="$work/failures" GH_AGAIN_AFTER="0 0" bash "$find_run" owner/repo host-gfxstream-windows \
        'Build the host graphics renderer (windows, x64)')
}
git -C "$repo" checkout -q "$head"
: > "$work/failures"

# Build 79's case: the newest passing run was made from the old allocator.
printf '47642746712 %s\n' "$old" > "$work/runs/test-graphics.yml"
echo success > "$work/jobs/47642746712"
echo 901 > "$work/artifacts/47642746712"
if out="$(find_renderer 2> "$work/why")"; then
    fail "the renderer of other sources was taken: $out"
fi
grep -q 'Run the Graphics test on this commit' "$work/why" || fail "the refusal does not say what to run: $(cat "$work/why")"
grep -q '47642746712' "$work/why" || fail "the refusal does not name the newest run"

# An older run from this commit's renderer sources is taken over the newer one; a commit that
# changed only tests or the host has the same renderer.
printf '47642746712 %s\n47600000000 %s\n' "$old" "$fixed" > "$work/runs/test-graphics.yml"
echo success > "$work/jobs/47600000000"
echo 902 > "$work/artifacts/47600000000"
[[ "$(find_renderer)" == "47600000000 902" ]] || fail "the run of this commit's renderer sources was not taken"

# A Checks run (which calls the Graphics test) counts, newest first among both workflows.
printf '47700000000 %s\n' "$head" > "$work/runs/checks.yml"
echo success > "$work/jobs/47700000000"
echo 903 > "$work/artifacts/47700000000"
[[ "$(find_renderer)" == "47700000000 903" ]] || fail "a Checks run of the same sources was not taken first"

# GitHub failing for a moment does not hide it. A server that goes on failing is said, and so is an
# answer that says no, which is not asked for again.
printf 'gh: Server Error (HTTP 502)\nstream error: stream ID 1; CANCEL; received from peer\n' > "$work/failures"
[[ "$(find_renderer 2> /dev/null)" == "47700000000 903" ]] || fail "one failure of GitHub's server ended the search"
printf 'gh: Server Error (HTTP 502)\n%.0s' 1 2 3 4 > "$work/failures"
if find_renderer > /dev/null 2> "$work/why"; then
    fail "a server that goes on failing was not told"
fi
grep -q 'HTTP 502' "$work/why" || fail "the reason is not said: $(cat "$work/why")"
printf 'gh: Bad credentials (HTTP 401)\nleft\n' > "$work/failures"
if find_renderer > /dev/null 2>&1; then
    fail "a refusal was taken for an answer"
fi
[[ "$(cat "$work/failures")" == left ]] || fail "a refusal was asked for again"
: > "$work/failures"

# However many newer runs there are that built no renderer, it is found.
for ((run = 0; run < 100; run++)); do
    printf '478%08d %s\n' "$run" "$head"
done >> "$work/runs/checks.yml"
[[ "$(find_renderer)" == "47700000000 903" ]] || fail "newer runs without a renderer hid the one there is"

# Another workflow's artifact of that name is not a renderer that was tested.
printf '47900000000 %s\n' "$head" > "$work/runs/other.yml"
echo success > "$work/jobs/47900000000"
echo 904 > "$work/artifacts/47900000000"
[[ "$(find_renderer)" == "47700000000 903" ]] || fail "another workflow's artifact was taken"

# A run whose renderer job did not pass, or whose artifact is gone, is passed over.
echo failure > "$work/jobs/47700000000"
[[ "$(find_renderer)" == "47600000000 902" ]] || fail "a run whose renderer failed was taken"
: > "$work/artifacts/47600000000"
if out="$(find_renderer 2>/dev/null)"; then
    fail "a run whose artifact is gone was taken: $out"
fi

echo "renderer run: the renderer of the build's own sources is the only one taken"
