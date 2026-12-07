#!/usr/bin/env bash
# Builds and runs the Bluetooth HAL's tests on the build machine: its control messages against
# the protocol vectors, what the virtual controller answers Android's stack as it starts, an
# app's scan, GATT, RFCOMM and pairing through it to a fake host. When it subscribes to the
# control channel daemon is tested with the other HALs that share it, by
# dsa/guest/channel_link/test.sh.
#
#   dsa/guest/bluetooth/test.sh
#
# Needs a C++17 compiler, the protobuf-lite headers and library of the same version as
# the protoc that generated dsa/protocol/cpp/generated (Debian: libprotobuf-dev), and OpenSSL's
# libcrypto (Debian: libssl-dev), which stands in for the device's BoringSSL: the HAL calls
# only functions both declare alike. OpenSSL 3 marks some of them deprecated, which is not a
# fault here, so their warnings are turned off.
# PROTOBUF_PREFIX points at another installation root (with include/ and lib/). Output goes
# to the ignored build/ folder beside this script.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
protocol="$(cd "$here/../../protocol" && pwd)"
out="$here/build/test"
cxx="${CXX:-c++}"
flags=(-std=c++17 -Wall -Wextra -Werror -DOPENSSL_SUPPRESS_DEPRECATED -I"$here/src")
protobuf=()
if [[ -n "${PROTOBUF_PREFIX:-}" ]]; then
    protobuf+=(-I"$PROTOBUF_PREFIX/include" -L"$PROTOBUF_PREFIX/lib" -Wl,-rpath,"$PROTOBUF_PREFIX/lib")
fi

# The binder service needs the NDK to build, so this part is read from its source: the HAL is
# a lazy service, which exits when the stack lets it go, and its init script starts it only
# when asked for.
if ! grep -q 'AServiceManager_registerLazyService' "$here/src/main.cpp"; then
    echo "fr26: dsa-bluetooth must register as a lazy service, so it exits while no app uses Bluetooth" >&2
    exit 1
fi
if ! grep -q '^    disabled$' "$here/dsa-bluetooth.rc" || ! grep -q '^    interface aidl android.hardware.bluetooth.IBluetoothHci/default$' "$here/dsa-bluetooth.rc"; then
    echo "fr26: dsa-bluetooth.rc must start it only when the stack asks for the HAL" >&2
    exit 1
fi

rm -rf "$out"
mkdir -p "$out"

# The generated codec is not ours to warn about.
"$cxx" -std=c++17 -I"$protocol/cpp/generated" "${protobuf[@]}" -c \
    "$protocol/cpp/generated/control.pb.cc" -o "$out/control.pb.o"
"$cxx" "${flags[@]}" -I"$here/tests" -I"$protocol/cpp/generated" "${protobuf[@]}" \
    "$here/src/controller.cpp" "$here/src/peer.cpp" "$here/src/peripheral.cpp" \
    "$here/src/aes.cpp" "$here/src/secure_connections.cpp" \
    "$here/tests/bluetooth_test.cpp" "$out/control.pb.o" \
    -lprotobuf-lite -lcrypto -pthread -o "$out/bluetooth_test"
"$out/bluetooth_test" "$protocol" "$out"
