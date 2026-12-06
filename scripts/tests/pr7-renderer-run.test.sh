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
mkdir -p "$repo/dsa/graphics/host" "$repo/dsa/graphics/include" "$repo/dsa/graphics/patches" \
    "$repo/dsa/graphics/tests"
echo 'project(dsa_gfx)' > "$repo/dsa/graphics/host/CMakeLists.txt"
echo '# 0037 share host-visible memory' > "$repo/dsa/graphics/patches/0037.patch"
echo 'mFree.emplace(0, mWindowLength);' > "$repo/dsa/graphics/include/dsa_graphics_memory.h"
echo 'test 1' > "$repo/dsa/graphics/tests/graphics_memory_test.cpp"
old="$(commit 'allocator that grants from offset 0')"
echo 'mFree.emplace(ackBytes, mWindowLength - ackBytes);' > "$repo/dsa/graphics/include/dsa_graphics_memory.h"
fixed="$(commit 'allocator that keeps the release slots out')"
# A change outside the renderer's sources does not ask for another renderer.
echo 'test 2' > "$repo/dsa/graphics/tests/graphics_memory_test.cpp"
mkdir -p "$repo/dsa/host"
echo 'fn main() {}' > "$repo/dsa/host/main.rs"
head="$(commit 'a test and the host change')"

# A stand-in gh that answers from files: $RUNS/<workflow> holds "<run> <sha>" lines, $JOBS/<run>
# the job's conclusion, $ARTIFACTS/<run> the artifact's ID; a commit's trees come from the
# repository above, with a directory that is not the renderer's beside them.
mkdir -p "$work/bin" "$work/runs" "$work/jobs" "$work/artifacts"
cat > "$work/bin/gh" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
args=("$@")
if [[ "$1 $2" == "run list" ]]; then
    for ((i = 0; i < ${#args[@]}; i++)); do
        if [[ "${args[$i]}" == --workflow ]]; then
            cat "$RUNS/${args[$((i + 1))]}" 2>/dev/null || true
        fi
    done
    exit 0
fi
[[ "$1" == api ]] || { echo "unexpected gh $*" >&2; exit 1; }
path="$2"
[[ "$path" == --paginate ]] && path="$3"
case "$path" in
    repos/*/contents/dsa/graphics\?ref=*)
        sha="${path##*ref=}"
        for part in host include patches tests; do
            printf '%s=%s\r\n' "$part" "$(git -C "$REPO" rev-parse "$sha:dsa/graphics/$part")"
        done
        ;;
    repos/*/actions/runs/*/jobs*)
        run="${path#*actions/runs/}"
        cat "$JOBS/${run%%/*}" 2>/dev/null || true
        ;;
    repos/*/actions/runs/*/artifacts*)
        run="${path#*actions/runs/}"
        cat "$ARTIFACTS/${run%%/*}" 2>/dev/null || true
        ;;
    *) echo "unexpected gh $*" >&2; exit 1 ;;
esac
EOF
chmod +x "$work/bin/gh"

find_renderer() {
    (cd "$repo" && PATH="$work/bin:$PATH" REPO="$repo" RUNS="$work/runs" JOBS="$work/jobs" \
        ARTIFACTS="$work/artifacts" bash "$find_run" owner/repo host-gfxstream-windows \
        'Build the host graphics renderer (windows, x64)')
}
git -C "$repo" checkout -q "$head"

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

# A run whose renderer job did not pass, or whose artifact is gone, is passed over.
echo failure > "$work/jobs/47700000000"
[[ "$(find_renderer)" == "47600000000 902" ]] || fail "a run whose renderer failed was taken"
: > "$work/artifacts/47600000000"
if out="$(find_renderer 2>/dev/null)"; then
    fail "a run whose artifact is gone was taken: $out"
fi

echo "renderer run: the renderer of the build's own sources is the only one taken"
