#!/usr/bin/env bash
# Runs Digitalis' host tests (berberis_arm64_host_tests) from a tree build.sh built, and
# keeps their XML report and full output in <report dir>.
#
#   host-tests.sh <tree> <report dir>
#
# The binary links the translator statically and runs translated ARM64 code on this
# x86_64 runner, so it tests the same translator the package carries.
set -euo pipefail

top="$(cd "$1" && pwd)"
mkdir -p "$2"
report="$(cd "$2" && pwd)"
# The tests read their data files (the decoder corpus, the undefined baseline, the tier
# table) from the directory the binary runs from, and Soong installs those files only
# beside the installed test, nativetest64/<name>/. The build also leaves an unstripped
# copy under symbols/nativetest64/<name>/ with no data beside it, so the binary is named
# by its installed path rather than found: a search returns whichever copy the
# directory order lists first, and the symbols copy fails every test that reads data.
binary="$top/out/host/linux-x86/nativetest64/berberis_arm64_host_tests/berberis_arm64_host_tests"
if [[ ! -x "$binary" ]]; then
  echo "the build installed no berberis_arm64_host_tests at $binary" >&2
  exit 1
fi
echo "running $binary"
cd "$(dirname "$binary")"
status=0
timeout 75m "$binary" --gtest_color=no --gtest_output="xml:$report/berberis_arm64_host_tests.xml" \
  > "$report/berberis_arm64_host_tests.txt" 2>&1 || status=$?
grep -E "^\[  (PASSED|FAILED|SKIPPED) |^\[==========\]|^\[  FAILED  \]" "$report/berberis_arm64_host_tests.txt" | tail -n 60 || true
if (( status == 124 )); then
  echo "the host tests did not finish in 75 minutes" >&2
fi
exit "$status"
