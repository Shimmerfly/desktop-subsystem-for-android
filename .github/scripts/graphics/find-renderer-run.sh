#!/usr/bin/env bash
# Finds the run that built the host graphics renderer from this checkout's renderer sources,
# and prints "<run id> <artifact id>": the newest Graphics test run (test-graphics.yml, or
# checks.yml, which calls it) whose commit has the same git trees at dsx/hal/graphics/renderer,
# dsx/hal/graphics/include, patches/gfxstream and patches/aemu as HEAD, whose job `job` passed, and which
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
# The artifact is looked up by its name in every run that still holds it. Going through the newest
# runs instead missed a renderer that was there: most runs of checks.yml build none, and a day of
# them pushed the last that did out of the newest 40.
set -euo pipefail
source "$(dirname "${BASH_SOURCE[0]}")/../ci/gh-again.sh"

if [[ $# -ne 3 ]]; then
    echo "usage: find-renderer-run.sh <owner/repo> <artifact> <job>" >&2
    exit 2
fi
repo="$1"
artifact="$2"
job="$3"
parts="dsx/hal/graphics/renderer dsx/hal/graphics/include patches/gfxstream patches/aemu"

# What this checkout's renderer is made from, as "<folder>=<tree>" for each folder above.
want=""
for part in $parts; do
    tree="$(git rev-parse "HEAD:$part" 2>/dev/null)" || {
        echo "find-renderer-run: this checkout has no $part" >&2
        exit 1
    }
    want="${want:+$want }$part=$tree"
done

# The same for commit `sha`, as the repository on GitHub has it (a shallow checkout lacks it).
# The folders are listed one parent folder at a time, in the order of $parts.
trees_at() {
    local listed line name part parent="" have=""
    for part in $parts; do
        if [[ "${part%/*}" != "$parent" ]]; then
            parent="${part%/*}"
            listed="$(gh api "repos/$repo/contents/$parent?ref=$1" \
                --jq '.[] | select(.type == "dir") | "\(.name)=\(.sha)"' | tr -d '\r')" || return 0
        fi
        while IFS= read -r line; do
            name="${line%%=*}"
            if [[ "$name" == "${part##*/}" ]]; then
                have="${have:+$have }$part=${line#*=}"
            fi
        done <<< "$listed"
    done
    printf '%s' "$have"
}

# The runs of this repository's own code that hold the artifact, newest first, each with the
# artifact's ID. Each commit's trees are asked for once.
runs="$(
    gh api --paginate "repos/$repo/actions/artifacts?name=$artifact&per_page=100" \
        --jq '.artifacts[] | select(.expired | not) | . as $it | .workflow_run
              | select(.head_repository_id == .repository_id) | "\(.id) \(.head_sha) \($it.id)"' \
        | tr -d '\r' | sort -rn -k1,1
)"
known="$(mktemp -d)"
trap 'rm -rf "$known"' EXIT
newest=""
while read -r run sha id; do
    [[ -n "$run" && -n "$sha" && -n "$id" ]] || continue
    if [[ -z "$newest" ]]; then
        newest="run $run (commit ${sha:0:9})"
    fi
    if [[ ! -f "$known/$sha" ]]; then
        trees_at "$sha" > "$known/$sha"
    fi
    [[ "$(cat "$known/$sha")" == "$want" ]] || continue
    workflow="$(gh api "repos/$repo/actions/runs/$run" --jq .path | tr -d '\r')"
    case "${workflow%%@*}" in
        .github/workflows/test-graphics.yml | .github/workflows/checks.yml) ;;
        *) continue ;;
    esac
    # In small pages: GitHub ends a request after 10 s, and 89 jobs of one run took it longer.
    conclusion="$(gh api --paginate "repos/$repo/actions/runs/$run/jobs?per_page=30" \
        --jq ".jobs[] | select(.name == \"$job\" or (.name | endswith(\" / $job\"))) | .conclusion" \
        | tr -d '\r' | awk 'NR == 1')"
    [[ "$conclusion" == success ]] || continue
    echo "$run $id"
    exit 0
done <<< "$runs"

{
    echo "find-renderer-run: no Graphics test run built $artifact from this commit's renderer sources ($want) with a passing \"$job\"."
    if [[ -n "$newest" ]]; then
        echo "The newest run that has one, $newest, was made from other sources; linking it would ship an allocator that disagrees with this commit's service, renderer process and guest kernel."
    fi
    echo "Run the Graphics test on this commit first (gh workflow run test-graphics.yml --repo $repo --ref <branch>), then build again."
} >&2
exit 1
