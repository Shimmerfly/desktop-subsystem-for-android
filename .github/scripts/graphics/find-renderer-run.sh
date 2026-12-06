#!/usr/bin/env bash
# Finds the run that built the host graphics renderer from this checkout's renderer sources,
# and prints "<run id> <artifact id>": the newest Graphics test run (test-graphics.yml, or
# checks.yml, which calls it) whose commit has the same git trees at dsa/graphics/host,
# dsa/graphics/include and dsa/graphics/patches as HEAD, whose job `job` passed, and which
# still holds the artifact `artifact`. The artifact can be taken while the rest of its run
# still goes.
#
#   find-renderer-run.sh <owner/repo> <artifact> <job>
#   find-renderer-run.sh b-re-w/desktop-subsystem-for-android host-gfxstream-windows \
#       'Build the host graphics renderer (windows, x64)'
#
# Why the sources and not the newest run: the renderer is linked into dsa-gfx, and it holds the
# graphics memory allocator, whose layout the service, the window manager's renderer process and
# the guest kernel of the same commit share. A renderer from other sources may disagree with
# them. Development build 79 linked the renderer of the newest Graphics test run, made before the
# allocator learned to keep the release slots at the start of a fixed data region out of every
# grant; it granted them, the renderer process refused to commit them, and every host-visible
# allocation was copied through the stream instead of shared. So a run from other sources is
# never taken, however new: with none, this fails and says what to run.
#
# RENDERER_RUNS_LIMIT (default 40) is how many runs of each workflow are looked at.
set -euo pipefail

if [[ $# -ne 3 ]]; then
    echo "usage: find-renderer-run.sh <owner/repo> <artifact> <job>" >&2
    exit 2
fi
repo="$1"
artifact="$2"
job="$3"
limit="${RENDERER_RUNS_LIMIT:-40}"
parts="host include patches"

# What this checkout's renderer is made from, as "host=<tree> include=<tree> patches=<tree>".
want=""
for part in $parts; do
    tree="$(git rev-parse "HEAD:dsa/graphics/$part" 2>/dev/null)" || {
        echo "find-renderer-run: this checkout has no dsa/graphics/$part" >&2
        exit 1
    }
    want="${want:+$want }$part=$tree"
done

# The same for commit `sha`, as the repository on GitHub has it (a shallow checkout lacks it).
trees_at() {
    local listed line name have=""
    listed="$(gh api "repos/$repo/contents/dsa/graphics?ref=$1" \
        --jq '.[] | select(.type == "dir") | "\(.name)=\(.sha)"' | tr -d '\r')" || return 0
    for part in $parts; do
        while IFS= read -r line; do
            name="${line%%=*}"
            if [[ "$name" == "$part" ]]; then
                have="${have:+$have }$line"
            fi
        done <<< "$listed"
    done
    printf '%s' "$have"
}

# Runs of both workflows, newest first. Each commit's trees are asked for once.
runs="$(
    for workflow in test-graphics.yml checks.yml; do
        gh run list --repo "$repo" --workflow "$workflow" --limit "$limit" \
            --json databaseId,headSha --jq '.[] | "\(.databaseId) \(.headSha)"'
    done | tr -d '\r' | sort -rn -k1,1
)"
known="$(mktemp -d)"
trap 'rm -rf "$known"' EXIT
newest=""
while read -r run sha; do
    [[ -n "$run" && -n "$sha" ]] || continue
    if [[ -z "$newest" ]]; then
        newest="run $run (commit ${sha:0:9})"
    fi
    if [[ ! -f "$known/$sha" ]]; then
        trees_at "$sha" > "$known/$sha"
    fi
    [[ "$(cat "$known/$sha")" == "$want" ]] || continue
    conclusion="$(gh api --paginate "repos/$repo/actions/runs/$run/jobs?per_page=100" \
        --jq ".jobs[] | select(.name == \"$job\" or (.name | endswith(\" / $job\"))) | .conclusion" \
        | tr -d '\r' | head -n 1)"
    [[ "$conclusion" == success ]] || continue
    id="$(gh api "repos/$repo/actions/runs/$run/artifacts?per_page=100" \
        --jq ".artifacts[] | select(.name == \"$artifact\" and (.expired | not)) | .id" \
        | tr -d '\r' | head -n 1)"
    [[ -n "$id" ]] || continue
    echo "$run $id"
    exit 0
done <<< "$runs"

{
    echo "find-renderer-run: no Graphics test run built $artifact from this commit's renderer sources ($want) with a passing \"$job\"."
    if [[ -n "$newest" ]]; then
        echo "The newest run, $newest, was made from other sources; linking it would ship an allocator that disagrees with this commit's service, renderer process and guest kernel."
    fi
    echo "Run the Graphics test on this commit first (gh workflow run test-graphics.yml --repo $repo --ref <branch>), then build again."
} >&2
exit 1
