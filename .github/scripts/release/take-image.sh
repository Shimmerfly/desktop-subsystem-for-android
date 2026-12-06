#!/usr/bin/env bash
# Usage: ./.github/scripts/release/take-image.sh --lists <folder> --channel stable|prerelease
#                                                --major <n> --arch x86_64|arm64 --out <folder>
#                                                [--local <image folder>]
#
# Fills <out> with the files of one Android image, for the macOS and Linux packages, which carry
# the image their first start boots. The image is the newest of Android <n> for <arch> on the
# signed image list of the channel: images-prerelease.json (images-prerelease-arm64.json) on
# the pre-release channel, which names the stable images too, and images.json
# (images-arm64.json) on the stable one. <lists> holds the lists the release job signed or the
# published ones it verified, so this reads only lists already checked against DSA's key. Each
# file is downloaded from where the list says and checked against the size and SHA-256 the list
# gives, so a package never carries a file the list does not vouch for.
#
# --local names an image folder this run made and kept as an artifact (a Development build's,
# whose list points at the run and serves nothing). When it is the image asked for, its files
# are taken from there, hard linked, instead of being downloaded.
#
# Prints the image's version.

set -euo pipefail

die() {
    echo "take-image: $*" >&2
    exit 1
}

lists=""
channel=""
major=""
arch=""
out=""
local_dir=""
while [[ $# -gt 0 ]]; do
    case "$1" in
        --lists) lists="$2"; shift 2 ;;
        --channel) channel="$2"; shift 2 ;;
        --major) major="$2"; shift 2 ;;
        --arch) arch="$2"; shift 2 ;;
        --out) out="$2"; shift 2 ;;
        --local) local_dir="$2"; shift 2 ;;
        *) die "unknown argument $1" ;;
    esac
done
[[ "$major" =~ ^[1-9][0-9]*$ ]] || die "name the Android major with --major"
case "$arch" in
    x86_64) suffix=""; kernel=bzImage ;;
    arm64) suffix="-arm64"; kernel=Image ;;
    *) die "the architecture is x86_64 or arm64, not $arch" ;;
esac
case "$channel" in
    stable | prerelease) ;;
    *) die "the channel is stable or prerelease, not $channel" ;;
esac
[[ -n "$out" ]] || die "name the output folder with --out"
rm -rf "$out"
mkdir -p "$out"

# This run's own image, when it is the one asked for: Android <major>, with the kernel of <arch>.
if [[ -n "$local_dir" && -f "$local_dir/image.json" ]] \
    && [[ "$(jq -r .android_major "$local_dir/image.json")" == "$major" ]] \
    && jq -e --arg kernel "$kernel" '.files | has($kernel)' "$local_dir/image.json" > /dev/null; then
    for name in image.json $(jq -r '.files | keys[]' "$local_dir/image.json"); do
        ln -f "$local_dir/$name" "$out/$name" 2>/dev/null || cp "$local_dir/$name" "$out/$name"
    done
    if [[ -f "$local_dir/image.json.sig" ]]; then
        ln -f "$local_dir/image.json.sig" "$out/" 2>/dev/null || cp "$local_dir/image.json.sig" "$out/"
    fi
    jq -r .version "$out/image.json"
    exit 0
fi

[[ -n "$lists" && -d "$lists" ]] || die "name the folder of the checked image lists with --lists"
list="$lists/images$suffix.json"
if [[ "$channel" == prerelease && -f "$lists/images-prerelease$suffix.json" ]]; then
    list="$lists/images-prerelease$suffix.json"
fi
[[ -f "$list" ]] || die "there is no image list for $arch ($(basename "$list")) in $lists"

# The newest by build and pre-release number (-<n>.<m>), as the service orders them.
entry="$(jq -c --argjson major "$major" '[.images[] | select(.android_major == $major)]
    | max_by([.build, ((.version | split("-")[2] // "" | split(".")[1] // "0") | tonumber? // 0)]) // empty' "$list")"
[[ -n "$entry" ]] || die "$(basename "$list") names no image of Android $major"
version="$(jq -r .version <<<"$entry")"
jq -e --arg kernel "$kernel" '[.files[].name] | index($kernel)' <<<"$entry" > /dev/null \
    || die "the image $version on $(basename "$list") has no $kernel, so it is not an $arch image"

while IFS=$'\t' read -r name url size sha; do
    [[ "$name" =~ ^[A-Za-z0-9._-]+$ ]] || die "the list names a file $name, which is no plain file name"
    curl -fsSL --retry 5 --retry-all-errors -o "$out/$name" "$url"
    actual_size="$(stat -c %s "$out/$name" 2>/dev/null || stat -f %z "$out/$name")"
    [[ "$actual_size" == "$size" ]] || die "$name of $version is $actual_size bytes, and the list says $size"
    actual_sha="$( (sha256sum "$out/$name" 2>/dev/null || shasum -a 256 "$out/$name") | cut -d' ' -f1)"
    [[ "$actual_sha" == "$sha" ]] || die "$name of $version does not have the SHA-256 the list gives"
done < <(jq -r '.files[] | [.name, .url, (.size | tostring), .sha256] | @tsv' <<<"$entry")
[[ -f "$out/image.json" ]] || die "the image $version has no image.json on the list"
echo "$version"
