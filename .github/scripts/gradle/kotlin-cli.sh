#!/usr/bin/env bash
# Runs the Kotlin CLI (./kotlin in the current directory) with the given arguments, through
# Maven Central's mirror first and through Maven Central itself when that run fails for any
# reason but a compile error or a failing test. Every job step that runs the guest agent's
# build calls it in place of ./kotlin:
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
# the launcher on the mirror alone. Instead this script runs the same command once more with
# Maven Central's address. The files the first run fetched stay in the CLI's cache, so the
# second run fetches only the rest.
#
# The script does not try to recognise a download failure: a connection that times out, is
# reset or fails its TLS handshake can surface as an exception that names neither the mirror
# nor a resolution message. It recognises the failures that must not run again (errors in the
# sources and failing tests), by the lines the CLI 0.13.0 prints for them, and runs again after
# every other failure:
#
#   - "Kotlin compilation failed with N errors (see above)" and "Java compilation failed (see
#     errors above)", after the compiler has run on the sources and reported errors;
#   - "Local plugins pre-processing failed, see the errors above.", after the CLI has read the
#     sources of a local plugin (build-plugin) and found errors in them;
#   - "JVM tests failed for module '<module>' with exit code ...", after the JUnit launcher
#     has run the tests and some failed.
#
# The CLI prints each as its final ERROR line, or inside the stack trace of another failure
# that ended the run first (as a suppressed UserReadableError). None of them can follow a
# failed download in the same task: a task whose libraries, compiler or launcher could not be
# fetched stops before it compiles or runs anything, and the tasks that need it are skipped.
# So a compile error or a failing test is never run again, and a flaky test never gets a
# second chance to pass. The CLI version these lines were read from is checked_cli_version
# below; scripts/tests/gradle-maven-mirror.test.sh fails when the agent's ./kotlin pins
# another one, so the lines are read again before an update lands.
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

log="$(mktemp "${RUNNER_TEMP:-${TMPDIR:-/tmp}}/kotlin-cli.XXXXXX")"
trap 'rm -f "$log"' EXIT

set +e
./kotlin "$@" 2>&1 | tee "$log"
status=${PIPESTATUS[0]}
set -e
if [[ "$status" -eq 0 ]]; then
  exit 0
fi

if grep -qE "Kotlin compilation failed with |Java compilation failed \(see errors above\)|Local plugins pre-processing failed, see the errors above\.|JVM tests failed for module '" "$log"; then
  exit "$status"
fi

echo "The Kotlin CLI failed through $mirror without a compile error or a failing test; running it again through $central." >&2
KOTLIN_DEFAULT_MAVEN_CENTRAL_URL="$central" ./kotlin "$@"
