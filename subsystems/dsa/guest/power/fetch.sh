#!/usr/bin/env bash
# Fetches what the DSA power, health, thermal, GNSS and fingerprint HALs build against, at pinned revisions, into
# .scratch/:
#
# - the frozen AIDL definitions of the HALs they serve (power version 5, health version 3,
#   thermal version 3, GNSS version 4, fingerprint version 4 and shared secret version 1, the versions the compatibility matrix of
#   every supported image accepts) and the packages they import;
# - BoringSSL's headers, for the platform's libcrypto, which the fingerprint HAL links for
#   KeyMint's shared HMAC key;
# - libbinder_ndk's C++ headers, which the NDK does not ship;
# - the protobuf-lite runtime matching the protoc that generated dsx/protocol/cpp/generated.
#
#   subsystems/dsa/guest/power/fetch.sh [scratch dir]
#
# None of it is kept in Git; a build always starts here so it cannot pick up another
# upstream revision by accident.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../../../.." && pwd)"
scratch_arg="${1:-$root/.scratch}"
mkdir -p "$scratch_arg"
scratch="$(cd "$scratch_arg" && pwd)"

# android-16.0.0_r1. Frozen AIDL versions never change, so any later tag gives the same files.
interfaces_dir="$scratch/power_interfaces"
interfaces_revision="5688f7eb1e117ed26e642a695de300b7683acb87"
if [[ ! -d "$interfaces_dir/.git" ]]; then
    git clone --filter=blob:none --no-checkout \
        https://android.googlesource.com/platform/hardware/interfaces "$interfaces_dir"
fi
git -C "$interfaces_dir" sparse-checkout set --no-cone \
    'power/aidl/aidl_api/android.hardware.power/5/' \
    'health/aidl/aidl_api/android.hardware.health/3/' \
    'thermal/aidl/aidl_api/android.hardware.thermal/3/' \
    'gnss/aidl/aidl_api/android.hardware.gnss/4/' \
    'common/aidl/aidl_api/android.hardware.common/2/' \
    'common/fmq/aidl/aidl_api/android.hardware.common.fmq/1/' \
    'biometrics/fingerprint/aidl/aidl_api/android.hardware.biometrics.fingerprint/4/' \
    'biometrics/common/aidl/aidl_api/android.hardware.biometrics.common/4/' \
    'keymaster/aidl/aidl_api/android.hardware.keymaster/4/' \
    'security/sharedsecret/aidl/aidl_api/android.hardware.security.sharedsecret/1/'
git -C "$interfaces_dir" fetch --depth=1 --no-tags origin "$interfaces_revision"
git -C "$interfaces_dir" checkout --detach "$interfaces_revision"
git -C "$interfaces_dir" reset --hard "$interfaces_revision"

# android-16.0.0_r1: the binder NDK headers the generated code and the services use.
binder_dir="$scratch/binder_ndk"
binder_revision="2827a4a16b0340ecd07c2d5a6c89991799b362bb"
if [[ ! -d "$binder_dir/.git" ]]; then
    git clone --filter=blob:none --no-checkout \
        https://android.googlesource.com/platform/frameworks/native "$binder_dir"
fi
git -C "$binder_dir" sparse-checkout set --no-cone \
    'libs/binder/ndk/include_cpp/' 'libs/binder/ndk/include_ndk/' 'libs/binder/ndk/include_platform/'
git -C "$binder_dir" fetch --depth=1 --no-tags origin "$binder_revision"
git -C "$binder_dir" checkout --detach "$binder_revision"
git -C "$binder_dir" reset --hard "$binder_revision"

# protobuf v21.12 (3.21.12), the runtime dsx/protocol/cpp/generated was generated for.
protobuf_dir="$scratch/protobuf-21.12"
protobuf_revision="f0dc78d7e6e331b8c6bb2d5283e06aa26883ca7c"
if [[ ! -d "$protobuf_dir/.git" ]]; then
    git clone --filter=blob:none --no-checkout https://github.com/protocolbuffers/protobuf "$protobuf_dir"
fi
git -C "$protobuf_dir" fetch --depth=1 --no-tags origin "$protobuf_revision"
git -C "$protobuf_dir" checkout --detach "$protobuf_revision"
git -C "$protobuf_dir" reset --hard "$protobuf_revision"

# android-16.0.0_r1's external/boringssl (the commit the framework lock pins for Android 16):
# only the headers, as for the Bluetooth HAL. The fingerprint HAL calls functions whose
# signatures both supported releases' libcrypto share, and the vendor partition of each
# carries libcrypto.so.
boringssl_dir="$scratch/boringssl"
boringssl_revision="1e3b727981831886a0910cd9e82d5bbee4cc7029"
if [[ ! -d "$boringssl_dir/.git" ]]; then
    git clone --filter=blob:none --no-checkout \
        https://android.googlesource.com/platform/external/boringssl "$boringssl_dir"
fi
git -C "$boringssl_dir" sparse-checkout set --no-cone 'src/include/'
git -C "$boringssl_dir" fetch --depth=1 --no-tags origin "$boringssl_revision"
git -C "$boringssl_dir" checkout --detach "$boringssl_revision"
git -C "$boringssl_dir" reset --hard "$boringssl_revision"
