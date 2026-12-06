#!/usr/bin/env bash
# The image CI builds DSA's Bluetooth HAL, checks it links only the platform's libraries (its C
# libraries and BoringSSL's libcrypto) and starts on the image, and installs it; a released image
# is made the same way.
set -euo pipefail

workflow="$(cd "$(dirname "$0")/../.." && pwd)/.github/workflows/test-image.yml"
grep -Fq 'dsa/guest/bluetooth/build.sh' "$workflow"
grep -Fq 'guest-bluetooth-hal' "$workflow"
grep -Fq 'Verify the Bluetooth HAL links only the platform' "$workflow"
grep -Fq 'libbinder_ndk.so libc.so libcrypto.so libdl.so liblog.so' "$workflow"
grep -Fq -- '--executable .scratch/bluetooth-hal/dsa-bluetooth' "$workflow"
grep -Fq -- '--bluetooth-hal .scratch/bluetooth-hal/dsa-bluetooth' "$workflow"

release="$(dirname "$workflow")/release-image.yml"
grep -Fq 'dsa/guest/bluetooth/build.sh' "$release"
grep -Fq 'guest-bluetooth-hal' "$release"
grep -Fq -- '--executable .scratch/bluetooth-hal/dsa-bluetooth' "$release"
grep -Fq -- '--bluetooth-hal .scratch/bluetooth-hal/dsa-bluetooth' "$release"
