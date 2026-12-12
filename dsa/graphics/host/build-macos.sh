#!/usr/bin/env bash
# Builds gfxstream's host renderer on macOS as one static library,
# dist/lib/libdsa_gfx_backend.a, as build.sh does on Linux and build.ps1 on Windows. dsa-gfx
# links it (dsa/graphics/host/sys); dist/lib/dsa_gfx_backend.link names the system libraries
# and frameworks it needs. The renderer runs on Vulkan, which macOS provides through MoltenVK
# over Metal; the Vulkan loader, its headers and MoltenVK come from Homebrew (vulkan-loader,
# vulkan-headers, molten-vk). Each task's frames reach the window manager in IOSurfaces it
# hands over, or by read-back (dsa_gfx_set_display_pixels_callback).
#
# Usage: build-macos.sh [scratch dir] [out dir] [config] [--test-library]
#
# --test-library also builds the shared library the renderer's own tests load
# (dist/test/libgfxstream_backend.dylib). Nothing ships it.
set -euo pipefail

test_library=0
args=()
for arg in "$@"; do
    case "$arg" in
        --test-library) test_library=1 ;;
        *) args+=("$arg") ;;
    esac
done
set -- ${args[@]+"${args[@]}"}

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$here/../../.." && pwd)"
scratch="${1:-$root/.scratch}"
mkdir -p "$scratch"
scratch="$(cd "$scratch" && pwd)"
out="${2:-$scratch/build-host-gfxstream-macos}"
config="${3:-Release}"

if [[ "$(uname -s)" != Darwin ]]; then
    echo "build-macos.sh builds the macOS renderer and runs on macOS only" >&2
    exit 1
fi

if [[ ! -f "$scratch/gfxstream/CMakeLists.txt" || ! -f "$scratch/aemu/CMakeLists.txt" ||
      ! -d "$scratch/angle/include" ]]; then
    bash "$here/fetch.sh" "$scratch"
fi

brew_prefix="$(brew --prefix 2>/dev/null || echo /opt/homebrew)"
generator=()
if command -v ninja >/dev/null; then
    generator=(-G Ninja)
fi

# The macOS the archive is built for comes from the app's Info.plist (CMakeLists.txt reads
# it), and its link list says it, so dsa-gfx is linked for the same one.
cmake -B "$out" -S "$here" ${generator[@]+"${generator[@]}"} \
    -DCMAKE_BUILD_TYPE="$config" \
    -DCMAKE_PREFIX_PATH="$brew_prefix" \
    -DSCRATCH_DIR="$scratch" \
    -DDIST_DIR="$out/dist"
cmake --build "$out" --config "$config" --target dist_host_gfxstream
if [[ "$test_library" == 1 ]]; then
    cmake --build "$out" --config "$config" --target dist_host_gfxstream_test_library
    [[ -f "$out/dist/test/libgfxstream_backend.dylib" ]] || {
        echo "the build finished but the test library libgfxstream_backend.dylib was not made" >&2
        exit 1
    }
fi

library="$out/dist/lib/libdsa_gfx_backend.a"
for made in "$library" "$out/dist/lib/dsa_gfx_backend.link"; do
    [[ -f "$made" ]] || { echo "the build finished but $made was not made" >&2; exit 1; }
done
echo "Built host graphics renderer: $library ($(du -h "$library" | cut -f1))"
