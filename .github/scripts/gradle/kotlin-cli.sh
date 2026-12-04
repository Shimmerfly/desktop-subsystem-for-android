#!/usr/bin/env bash
# Runs the Kotlin CLI (./kotlin in the current directory) with the given arguments, through
# Maven Central's mirror first and through Maven Central itself when the mirror fails. Every
# job step that runs the guest agent's build calls it in place of ./kotlin:
#
#   run: bash "$GITHUB_WORKSPACE/.github/scripts/gradle/kotlin-cli.sh" do assembleRelease
#
# use-maven-mirror.sh points KOTLIN_DEFAULT_MAVEN_CENTRAL_URL at Google's mirror of Maven
# Central. The Kotlin CLI reads Maven Central's address from that one variable, and nothing
# else gives it a second one for the files it fetches for itself:
#
#   - A module's libraries resolve from the module's repository list, where Maven Central is
#     the entry this variable sets.
#   - The Kotlin compiler resolves from that address and JetBrains' Kotlin bootstrap
#     repository only, which holds Kotlin's development builds and not the released
#     compiler the agent uses, nor its dependencies.
#   - The JUnit console launcher of `./kotlin test` is a single download from that address.
#
# So a second repository in module.yaml would cover the libraries and leave the compiler and
# the launcher on the mirror alone. Instead, when a run through the mirror fails because of a
# download, this script runs the same command once more with Maven Central's address. The
# files the first run fetched stay in the CLI's cache, so the second run fetches only the rest.
#
# A download failure is told apart by what the CLI 0.13.0 prints for one: its dependency
# resolution reports "Unable to download ...", "Unable to reach URL ...", "Unable to resolve
# ..." or "Unexpected error occurred on the attempt to download ...", and its file downloader
# fails with an error that names the URL it asked for. A compile error or a failing test prints
# none of these and names no download address, so such a run fails at once and is not repeated:
# a flaky test is never run again until it passes. The CLI version these messages were read
# from is checked_cli_version below; scripts/tests/gradle-maven-mirror.test.sh fails when the
# agent's ./kotlin pins another one, so the messages are read again before an update lands.
#
# Without KOTLIN_DEFAULT_MAVEN_CENTRAL_URL (a developer's machine), or when it already is
# Maven Central, the CLI runs once as it would on its own.
set -euo pipefail

checked_cli_version=0.13.0
central="https://repo1.maven.org/maven2"
mirror="${KOTLIN_DEFAULT_MAVEN_CENTRAL_URL:-}"

if [[ -z "$mirror" || "${mirror%/}" == "$central" ]]; then
  exec ./kotlin "$@"
fi

# The mirror's host, as the CLI prints it inside a URL.
mirror_host="${mirror#*://}"
mirror_host="${mirror_host%%/*}"

log="$(mktemp "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/kotlin-cli.XXXXXX")"
trap 'rm -f "$log"' EXIT

set +e
./kotlin "$@" 2>&1 | tee "$log"
status=${PIPESTATUS[0]}
set -e
if [[ "$status" -eq 0 ]]; then
  exit 0
fi

# A line that reports a failed resolution, or that names the mirror without being one of the
# CLI's progress lines for a file it is fetching or has fetched.
download_failed=0
if grep -qE 'Unable to (download|reach|resolve) |Unexpected error occurred on the attempt to download ' "$log"; then
  download_failed=1
elif grep -vE 'Download(ing|ed) ' "$log" | grep -qF "$mirror_host"; then
  download_failed=1
fi
if [[ "$download_failed" -eq 0 ]]; then
  exit "$status"
fi

echo "The Kotlin CLI could not download from $mirror; running it again through $central." >&2
KOTLIN_DEFAULT_MAVEN_CENTRAL_URL="$central" ./kotlin "$@"
