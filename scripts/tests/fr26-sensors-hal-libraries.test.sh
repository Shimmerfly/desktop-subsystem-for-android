#!/usr/bin/env bash
# The image CI holds DSA's sensors HAL to an exact list of the libraries it links. libm.so is on
# that list exactly when the HAL's own code calls a function bionic keeps in libm (the legacy
# orientation's arc tangent and arc sine), so the HAL's math and the list change together, and a
# difference shows here rather than only after an image build.
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
workflow="$root/.github/workflows/test-image.yml"

expected=$(awk '/id: sensors-verify/ { on = 1 } on && /test "\$needed" =/ { print; exit }' "$workflow")
if [ -z "$expected" ]; then
  echo "no library check for the sensors HAL in $workflow" >&2
  exit 1
fi

# The functions bionic keeps in libm.so. sqrt, fabs, floor and the like are left out: the NDK's
# compiler makes them instructions, since Android's libm sets no errno.
libm_call='(^|[^A-Za-z0-9_.>])(std::)?(a?sinh?|a?cosh?|a?tanh?|atan2|exp2?|expm1|log2?|log10|log1p|pow|hypot|cbrt|fmod|remainder)f?[[:space:]]*\('
sources=("$root"/dsa/guest/sensors/src/*.cpp "$root"/dsa/guest/sensors/src/*.h "$root"/dsa/guest/device_ports/*.cpp)

if grep -Eq "$libm_call" "${sources[@]}"; then
  if [[ "$expected" != *" libm.so"* ]]; then
    echo "the sensors HAL calls libm, but its library check does not allow libm.so:" >&2
    grep -En "$libm_call" "${sources[@]}" >&2
    echo "$expected" >&2
    exit 1
  fi
elif [[ "$expected" == *"libm.so"* ]]; then
  echo "the sensors HAL calls nothing in libm, but its library check expects libm.so:" >&2
  echo "$expected" >&2
  exit 1
fi
