#!/usr/bin/env bash
# Builds dsa-power (the guest's power, health, thermal and GNSS HALs) and dsa-fingerprint, for x86_64 or arm64 Android (DSA_GUEST_ARCH) with
# the NDK.
#
#   subsystems/dsa/guest/power/build.sh [scratch dir] [output dir]
#
# It fetches the pinned sources (fetch.sh), generates the binder code for the HALs and
# the control channel with the Android SDK's aidl, and builds with CMake. The binaries land
# at <output dir>/dsa-power and <output dir>/dsa-fingerprint
# (default .scratch/build-power).
#
# ANDROID_NDK_HOME (or ANDROID_NDK_ROOT) names the NDK, ANDROID_HOME (or ANDROID_SDK_ROOT)
# the SDK whose newest build-tools provide aidl. Both are found in their usual places when
# unset.
set -euo pipefail

# The guest architecture: x86_64 (default) or arm64. DSA_GUEST_ARCH selects it.
guest_arch="${DSA_GUEST_ARCH:-x86_64}"
case "$guest_arch" in
    x86_64) android_abi=x86_64; android_triple=x86_64-linux-android ;;
    arm64) android_abi=arm64-v8a; android_triple=aarch64-linux-android ;;
    *) echo "DSA_GUEST_ARCH must be x86_64 or arm64, not $guest_arch" >&2; exit 1 ;;
esac

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$here/../../../.." && pwd)"
scratch_arg="${1:-$root/.scratch}"
mkdir -p "$scratch_arg"
scratch="$(cd "$scratch_arg" && pwd)"
out_arg="${2:-$scratch/build-power}"
mkdir -p "$out_arg"
out="$(cd "$out_arg" && pwd)"

"$here/fetch.sh" "$scratch"

windows=false
case "$(uname -s)" in
    MINGW*|MSYS*|CYGWIN*) windows=true ;;
esac
# aidl on Windows compares import paths with backslashes.
native_path() {
    if $windows; then cygpath -w "$1"; else printf '%s\n' "$1"; fi
}

sdk="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-}}"
for candidate in "$sdk" /usr/local/lib/android/sdk "$HOME/AppData/Local/Android/Sdk" "$HOME/Android/Sdk"; do
    if [[ -n "$candidate" && -d "$candidate/build-tools" ]]; then
        sdk="$candidate"
        break
    fi
done
aidl=""
if [[ -d "$sdk/build-tools" ]]; then
    for tools in $(find "$sdk/build-tools" -mindepth 1 -maxdepth 1 -type d | sort -V -r); do
        if [[ -x "$tools/aidl" || -x "$tools/aidl.exe" ]]; then
            aidl="$tools/aidl"
            [[ -x "$aidl" ]] || aidl="$tools/aidl.exe"
            break
        fi
    done
fi
if [[ -z "$aidl" ]]; then
    echo "aidl not found: install Android SDK build-tools and set ANDROID_HOME" >&2
    exit 1
fi
echo "aidl: $aidl"

# The binder code for the power HAL (frozen version 5), the health and thermal HALs (frozen version 3), the
# GNSS HAL (frozen version 4), the packages they import, and the control channel's service.
gen="$out/aidl"
rm -rf "$gen"
mkdir -p "$gen/include" "$gen/src"
api="$scratch/power_interfaces"
power="$api/power/aidl/aidl_api/android.hardware.power/5"
health="$api/health/aidl/aidl_api/android.hardware.health/3"
thermal="$api/thermal/aidl/aidl_api/android.hardware.thermal/3"
gnss="$api/gnss/aidl/aidl_api/android.hardware.gnss/4"
hardware_common="$api/common/aidl/aidl_api/android.hardware.common/2"
fmq="$api/common/fmq/aidl/aidl_api/android.hardware.common.fmq/1"
fingerprint="$api/biometrics/fingerprint/aidl/aidl_api/android.hardware.biometrics.fingerprint/4"
biometrics_common="$api/biometrics/common/aidl/aidl_api/android.hardware.biometrics.common/4"
keymaster="$api/keymaster/aidl/aidl_api/android.hardware.keymaster/4"
sharedsecret="$api/security/sharedsecret/aidl/aidl_api/android.hardware.security.sharedsecret/1"
channel="$root/subsystems/dsa/guest/aidl"

# generate <frozen dir> <version> [<import dir>...]: every type in the package.
generate() {
    local dir="$1" version="$2"
    shift 2
    # The HALs run on Android 14 and later (android-34 below), where every type they use is available.
    local args=(--lang=ndk --structured --stability=vintf --min_sdk_version=34 --version="$version")
    if [[ -f "$dir/.hash" ]]; then
        args+=(--hash="$(tail -n 1 "$dir/.hash")")
    fi
    for import in "$@"; do
        args+=(-I "$(native_path "$import")")
    done
    local files=()
    while IFS= read -r file; do
        files+=("$(native_path "$file")")
    done < <(find "$dir" -name '*.aidl' | sort)
    "$aidl" "${args[@]}" -I "$(native_path "$dir")" \
        -h "$(native_path "$gen/include")" -o "$(native_path "$gen/src")" "${files[@]}"
}

generate "$hardware_common" 2
generate "$fmq" 1 "$hardware_common"
generate "$power" 5 "$hardware_common" "$fmq"
generate "$health" 3
generate "$thermal" 3
generate "$gnss" 4
generate "$keymaster" 4
generate "$biometrics_common" 4
generate "$fingerprint" 4 "$biometrics_common" "$keymaster"
generate "$sharedsecret" 1
generate "$channel" 1

ndk_dir="${ANDROID_NDK_HOME:-${ANDROID_NDK_ROOT:-}}"
for candidate in /usr/local/lib/android/sdk/ndk "$HOME/AppData/Local/Android/Sdk/ndk"; do
    if [[ -z "$ndk_dir" && -d "$candidate" ]]; then
        ndk_dir="$(find "$candidate" -mindepth 1 -maxdepth 1 -type d | sort -V | tail -n 1)"
    fi
done
if [[ -z "$ndk_dir" || ! -f "$ndk_dir/build/cmake/android.toolchain.cmake" ]]; then
    echo "Android NDK not found. Set ANDROID_NDK_HOME or ANDROID_NDK_ROOT." >&2
    exit 1
fi

cmake_bin="${CMAKE_BIN:-cmake}"
if ! command -v "$cmake_bin" >/dev/null 2>&1; then
    for candidate in "$HOME/AppData/Local/Android/Sdk/cmake"/*/bin/cmake.exe \
        "/usr/local/lib/android/sdk/cmake"/*/bin/cmake; do
        if [[ -f "$candidate" ]]; then
            cmake_bin="$candidate"
            break
        fi
    done
fi
generator=()
if command -v ninja >/dev/null 2>&1; then
    generator=(-G Ninja)
elif [[ -f "${cmake_bin%/*}/ninja" ]]; then
    generator=(-G Ninja -DCMAKE_MAKE_PROGRAM="${cmake_bin%/*}/ninja")
elif [[ -f "${cmake_bin%/*}/ninja.exe" ]]; then
    generator=(-G Ninja -DCMAKE_MAKE_PROGRAM="${cmake_bin%/*}/ninja.exe")
fi

"$cmake_bin" -B "$out/cmake" -S "$here" "${generator[@]}" \
    -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_TOOLCHAIN_FILE="$ndk_dir/build/cmake/android.toolchain.cmake" \
    -DANDROID_ABI="$android_abi" \
    -DANDROID_PLATFORM=android-34 \
    -DSCRATCH_DIR="$scratch" \
    -DAIDL_GEN_DIR="$gen"
"$cmake_bin" --build "$out/cmake" --target dsa-power dsa-fingerprint

for binary in dsa-power dsa-fingerprint; do
    cp "$out/cmake/$binary" "$out/$binary"
    echo "Built: $out/$binary"
done
