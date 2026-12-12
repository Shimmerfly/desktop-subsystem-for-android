#!/usr/bin/env bash
# The translator's host tests run the installed test binary, the one Soong puts its data
# files beside, and never the unstripped copy under symbols/. The tests resolve their data
# (the decoder corpus, the undefined baseline, the tier table) from the binary's own
# directory, so the symbols copy fails every test that reads data in 0 ms. The Translator
# build failed that way on android17 while android16 passed, only because a file search
# listed the two copies in a different order.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
script="$repo_root/.github/scripts/translator/host-tests.sh"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

installed_dir=out/host/linux-x86/nativetest64/berberis_arm64_host_tests
symbols_dir=out/host/linux-x86/symbols/nativetest64/berberis_arm64_host_tests
data=cpu_emulation/decoder/arm64_test/arm64_decoder_undefined_baseline.txt

# The installed copy passes only when its data file sits beside it, as the real tests do.
make_installed() {
  mkdir -p "$1/$installed_dir/$(dirname "$data")"
  : > "$1/$installed_dir/$data"
  cat > "$1/$installed_dir/berberis_arm64_host_tests" <<EOF
#!/usr/bin/env bash
if [[ ! -f "\$(dirname "\$0")/$data" ]]; then
  echo "[  FAILED  ] DecoderObjdumpDiff.UndefinedCoverageBaseline (0 ms)"
  exit 1
fi
echo "[  PASSED  ] 1 test."
EOF
  chmod +x "$1/$installed_dir/berberis_arm64_host_tests"
}

# The symbols copy reports that it ran, so running it is caught even when it exits 0.
make_symbols() {
  mkdir -p "$1/$symbols_dir"
  cat > "$1/$symbols_dir/berberis_arm64_host_tests" <<'EOF'
#!/usr/bin/env bash
echo "[  PASSED  ] the symbols copy ran"
EOF
  chmod +x "$1/$symbols_dir/berberis_arm64_host_tests"
}

# Both copies present: the installed one runs and passes.
tree="$work/both"
make_installed "$tree"
make_symbols "$tree"
if ! output="$("$script" "$tree" "$work/both-report" 2>&1)"; then
  echo "the host tests failed although the installed binary and its data were there:" >&2
  echo "$output" >&2
  exit 1
fi
if grep -Fq "the symbols copy ran" <<<"$output" || ! grep -Fq "$installed_dir/berberis_arm64_host_tests" <<<"$output"; then
  echo "the host tests did not run the installed binary:" >&2
  echo "$output" >&2
  exit 1
fi

# Only the symbols copy present: the script refuses rather than running a binary with no
# data beside it.
tree="$work/symbols-only"
make_symbols "$tree"
if output="$("$script" "$tree" "$work/symbols-report" 2>&1)"; then
  echo "the host tests ran without an installed binary:" >&2
  echo "$output" >&2
  exit 1
fi
if grep -Fq "the symbols copy ran" <<<"$output"; then
  echo "the host tests ran the symbols copy:" >&2
  echo "$output" >&2
  exit 1
fi

echo "the translator's host tests run the installed binary beside its data"
