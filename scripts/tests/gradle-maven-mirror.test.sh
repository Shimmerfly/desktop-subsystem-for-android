#!/usr/bin/env bash
# Every workflow job that runs Gradle resolves Maven Central through a mirror first. Maven
# Central answered busy runners with 429 Too Many Requests, and each such answer failed a
# Gradle job (the default apps, the graphics test apps) and with it the image jobs that needed
# its output, on three develop runs in one day.
#
# A job runs Gradle when a step calls a Gradle wrapper or gradle, the Kotlin CLI (./kotlin),
# or a script of this repository that does: any script under dsa/ or .github/scripts/ that
# calls gradlew or ./kotlin (apps.py build, build-test-apps.sh). Such a job must run
# use-maven-mirror.sh before the first of those steps.
#
# The Kotlin CLI takes one address for Maven Central, so the mirror alone would stand behind
# the guest agent's build. The jobs run the CLI through kotlin-cli.sh, which runs it again
# with Maven Central's address when a run through the mirror fails without a compile error or
# a failing test; this test runs that script against a stand-in CLI to check it does so for
# every download path (including a connection error that names nothing it could match), and
# that it never repeats a compile error or a failing test.
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$root"
install='.github/scripts/gradle/use-maven-mirror.sh'
init='.github/scripts/gradle/maven-mirror.gradle'
cli='.github/scripts/gradle/kotlin-cli.sh'
mirror='https://maven-central.storage-download.googleapis.com/maven2/'
failed=0

# The scripts of this repository that start Gradle, and the command that makes each one do it.
# A script that starts Gradle and is not listed here fails the test, so its jobs cannot go
# unchecked.
entries='gradlew|gradle [A-Za-z0-9:-]|\./kotlin '
entries+='|dsa/apps/apps\.py build'
entries+='|dsa/graphics/verify/build-test-apps\.sh'
entries+='|\.github/scripts/gradle/kotlin-cli\.sh'
known=$'dsa/apps/apps.py\ndsa/graphics/verify/build-test-apps.sh'
scripts=$(grep -rlE '(^|[^[:alnum:]_])(gradlew|\./kotlin )' dsa .github/scripts \
  --include='*.sh' --include='*.py' \
  | grep -vE '(^|/)(tests?/|test_[^/]*\.py$|[^/]*_test\.py$|[^/]*\.test\.sh$)' \
  | grep -v '^\.github/scripts/gradle/' | LC_ALL=C sort -u || true)
if [[ "$scripts" != "$known" ]]; then
  echo "the scripts that start Gradle changed; name each one's Gradle command in this test:" >&2
  echo "$scripts" >&2
  failed=1
fi

count=0
for workflow in .github/workflows/*.yml; do
  # One line per job that runs Gradle: "<job> <first Gradle line> <first mirror line>",
  # with 0 when the job has no mirror step.
  report=$(ENTRIES="$entries" INSTALL="$install" awk '
    BEGIN { pattern = ENVIRON["ENTRIES"]; install = ENVIRON["INSTALL"] }
    function flush() {
      if (job != "" && gradle > 0) print job, gradle, mirror
      job = ""; gradle = 0; mirror = 0
    }
    /^jobs:/ { injobs = 1; next }
    injobs && /^[^ #]/ { flush(); injobs = 0 }
    injobs && /^  [A-Za-z0-9_-]+:[ \t]*$/ { flush(); job = $1; sub(/:$/, "", job); next }
    injobs && job != "" && /^[ \t]*#/ { next }
    injobs && job != "" {
      if (mirror == 0 && index($0, install) > 0) mirror = NR
      else if (gradle == 0 && $0 ~ pattern) gradle = NR
    }
    END { flush() }
  ' "$workflow")
  # The line numbers have names of their own: $mirror is the mirror's address, which the
  # checks below still need.
  while read -r job gradle_line mirror_line; do
    [[ -z "$job" ]] && continue
    count=$((count + 1))
    if [[ "$mirror_line" -eq 0 ]]; then
      echo "$workflow: job $job runs Gradle (line $gradle_line) without the Maven Central mirror step ($install)" >&2
      failed=1
    elif [[ "$mirror_line" -gt "$gradle_line" ]]; then
      echo "$workflow: job $job runs Gradle (line $gradle_line) before the Maven Central mirror step (line $mirror_line)" >&2
      failed=1
    fi
  done <<<"$report"
done
# The guest agent (test.yml, test-image.yml, release-image.yml), the default apps
# (test-image.yml, release-image.yml) and the graphics test apps (test-image.yml,
# test-graphics.yml): seven jobs, so a scan that finds fewer has stopped seeing them. The
# patterns stay within what every awk reads (mawk is Ubuntu's), so no character classes.
if [[ "$count" -lt 7 ]]; then
  echo "found $count jobs that run Gradle; expected at least 7, so the scan has stopped matching them" >&2
  failed=1
fi

# The step uses the same line everywhere, so a new Gradle job copies it.
step='run: bash "$GITHUB_WORKSPACE/.github/scripts/gradle/use-maven-mirror.sh"'
if grep -n "$install" .github/workflows/*.yml | grep -vF "$step" >&2; then
  echo "the mirror step above is not the shared line: $step" >&2
  failed=1
fi

# The init script puts the mirror first and keeps Maven Central and the plugin portal after
# it, in every kind of repository list.
grep -Fq "def mirrorUrl = '$mirror'" "$init"
grep -Fq "def centralHosts = ['repo.maven.apache.org', 'repo1.maven.org']" "$init"
grep -Fq "def portalHost = 'plugins.gradle.org'" "$init"
grep -Fq 'setUrlOf(repository, mirrorUrl)' "$init"
grep -Fq 'setUrlOf(added, original.toString())' "$init"
grep -Fq 'settings.pluginManagement.repositories' "$init"
# The settings' dependency repositories, read where the Gradle has them (6.8 and later).
grep -Fq 'management = settings.dependencyResolutionManagement' "$init"
grep -Fq "mirror(management.repositories, 'dependency')" "$init"
grep -Fq 'settings.buildscript.repositories' "$init"
grep -Fq 'project.buildscript.repositories' "$init"
grep -Fq 'mirror(project.repositories' "$init"

# The install script puts it where every Gradle build of the job reads it, with the retries
# and timeouts, and points the Kotlin CLI at the mirror.
grep -Fq 'home="${GRADLE_USER_HOME:-$HOME/.gradle}"' "$install"
grep -Fq 'cp "$here/maven-mirror.gradle" "$home/init.d/dsa-maven-mirror.gradle"' "$install"
for key in org.gradle.internal.network.retry.max.attempts org.gradle.internal.network.retry.initial.backOff \
  org.gradle.internal.repository.max.retries org.gradle.internal.repository.initial.backoff \
  org.gradle.internal.http.connectionTimeout org.gradle.internal.http.socketTimeout; do
  grep -Eq "\"$key=[0-9]+\"" "$install"
done
grep -Fq "mirror=\"$mirror\"" "$install"
grep -Fq 'echo "KOTLIN_DEFAULT_MAVEN_CENTRAL_URL=$mirror" >> "$GITHUB_ENV"' "$install"

# The jobs run the Kotlin CLI only through kotlin-cli.sh, so none of them has the mirror without
# Maven Central behind it.
cli_step='bash "$GITHUB_WORKSPACE/.github/scripts/gradle/kotlin-cli.sh" '
if grep -nE '(^|[^[:alnum:]_/.])\./kotlin( |$)' .github/workflows/*.yml >&2; then
  echo "the lines above run the Kotlin CLI directly; run it as: $cli_step<arguments>" >&2
  failed=1
fi
if [[ "$(grep -cF "$cli_step" .github/workflows/*.yml | awk -F: '{ n += $2 } END { print n }')" -lt 4 ]]; then
  echo "expected the guest agent's four Kotlin CLI commands (test.yml twice, test-image.yml, release-image.yml) to run through $cli" >&2
  failed=1
fi

# kotlin-cli.sh recognises a compile error and a failing test by the lines of the CLI version it
# was written against. An update of the agent's CLI has to read those lines again.
pinned=$(sed -n 's/^kotlin_cli_version=//p' dsa/guest/agent/kotlin)
checked=$(sed -n 's/^checked_cli_version=//p' "$cli")
if [[ -z "$pinned" || "$pinned" != "$checked" ]]; then
  echo "dsa/guest/agent/kotlin pins Kotlin CLI '$pinned', but $cli reads the compile and test failure lines of '$checked'; check the CLI's lines and update checked_cli_version" >&2
  failed=1
fi

# kotlin-cli.sh against a stand-in ./kotlin. The stand-in records the Maven Central address it
# was given and its arguments, and prints what the scenario says for that address.
mkdir -p "$root/.scratch"
work="$(mktemp -d "$root/.scratch/gradle-maven-mirror-test.XXXXXX")"
trap 'rm -rf "$work"' EXIT
cat > "$work/kotlin" <<'STAND_IN'
#!/usr/bin/env bash
echo "${KOTLIN_DEFAULT_MAVEN_CENTRAL_URL:-unset} $*" >> calls
case "${KOTLIN_DEFAULT_MAVEN_CENTRAL_URL:-unset}" in
  https://repo1.maven.org/maven2) echo "Downloaded protobuf-javalite-3.21.12.jar from https://repo1.maven.org/maven2"; exit 0 ;;
  unset) echo "e: Agent.kt:1:1 Unresolved reference 'x'"; exit 3 ;;
esac
cat scenario
exit "$(cat scenario-status)"
STAND_IN
chmod +x "$work/kotlin"

# run_cli <scenario output> <status the stand-in exits with through the mirror> [mirror]
run_cli() {
  rm -f "$work/calls"
  printf '%s
' "$1" > "$work/scenario"
  echo "$2" > "$work/scenario-status"
  local status=0
  (cd "$work" && RUNNER_TEMP="$work" KOTLIN_DEFAULT_MAVEN_CENTRAL_URL="${3-$mirror}"     bash "$root/$cli" do assembleRelease > output 2>&1) || status=$?
  echo "$status"
}

expect() { # expect <name> <status> <actual status> <expected calls>
  local calls
  calls=$(cat "$work/calls" 2>/dev/null || true)
  if [[ "$2" != "$3" || "$calls" != "$4" ]]; then
    echo "kotlin-cli.sh, $1: exit $3 (expected $2), calls:" >&2
    echo "$calls" >&2
    echo "expected:" >&2
    echo "$4" >&2
    sed 's/^/  | /' "$work/output" >&2
    failed=1
  fi
}

through_mirror="$mirror do assembleRelease"
through_central="https://repo1.maven.org/maven2 do assembleRelease"
twice="$through_mirror"$'\n'"$through_central"

# The download failures the CLI names. Any failure without a compile error or a failing test
# runs again, so these pass through Maven Central.
status=$(run_cli "Unable to download file protobuf-javalite-3.21.12.pom for dependency com.google.protobuf:protobuf-javalite:3.21.12"$'\n'"ERROR: Unable to resolve dependencies for module 'agent', see the errors above." 1)
expect "a library the mirror did not serve" 0 "$status" "$twice"

status=$(run_cli "Unable to reach URL ${mirror}org/jetbrains/kotlin/kotlin-compiler-embeddable/2.2.20/kotlin-compiler-embeddable-2.2.20.pom" 1)
expect "an unreachable mirror" 0 "$status" "$twice"

status=$(run_cli "HttpStatusException(status=429, url=${mirror}org/junit/platform/junit-platform-console-standalone/1.10.1/junit-platform-console-standalone-1.10.1.jar, message=Cannot download)" 1)
expect "the test launcher's download refused by the mirror" 0 "$status" "$twice"

# A connection error on each of the three download paths, printed as the CLI prints an
# exception it did not expect: a stack trace that names neither the mirror nor a resolution
# message.
status=$(run_cli "Internal error:"$'\n'"java.net.SocketTimeoutException: Connect timed out"$'\n'"	at org.jetbrains.amper.dependency.resolution.FileCacheEntry.download(files.kt:412)"$'\n'"ERROR: Unable to resolve dependencies for module 'agent', see the errors above." 1)
expect "a connection timeout while resolving a library" 0 "$status" "$twice"

status=$(run_cli "Internal error:"$'\n'"java.net.SocketException: Connection reset"$'\n'"	at org.jetbrains.amper.compilation.KotlinArtifactsDownloader.downloadMavenArtifact(KotlinArtifactsDownloader.kt:88)" 1)
expect "a connection reset while fetching the Kotlin compiler" 0 "$status" "$twice"

status=$(run_cli "Internal error:"$'\n'"javax.net.ssl.SSLHandshakeException: Remote host terminated the handshake"$'\n'"	at org.jetbrains.amper.core.downloader.Downloader.downloadFileToCacheLocation(Downloader.kt:120)"$'\n'"	at org.jetbrains.amper.tasks.jvm.JvmTestTask.run(JvmTestTask.kt:110)" 1)
expect "a TLS failure while fetching the test launcher" 0 "$status" "$twice"

# Errors in the sources and failing tests, reported by the CLI's own lines, run once and keep
# their exit status, also after downloads from the mirror and also when another task's
# failure ended the run first.
status=$(run_cli "Downloaded protobuf-javalite-3.21.12.jar from $mirror"$'\n'"e: Agent.kt:890:13 Unresolved reference 'reads'"$'\n'"ERROR: Kotlin compilation failed with 1 errors (see above)" 1)
expect "a compile error after downloads from the mirror" 1 "$status" "$through_mirror"

status=$(run_cli "error: cannot find symbol"$'\n'"ERROR: Java compilation failed (see errors above)" 1)
expect "a Java compile error" 1 "$status" "$through_mirror"

status=$(run_cli "build-plugin/src/Plugin.kt:12:5: Unexpected type"$'\n'"ERROR: Local plugins pre-processing failed, see the errors above." 1)
expect "an error in the local plugin's sources" 1 "$status" "$through_mirror"

status=$(run_cli "Downloading ${mirror}org/junit/platform/junit-platform-console-standalone/1.10.1/junit-platform-console-standalone-1.10.1.jar to cache"$'\n'"AgentTest > reportsTasks FAILED"$'\n'"ERROR: JVM tests failed for module 'agent' with exit code 1 (see errors above)" 2)
expect "a failing test after downloads from the mirror" 2 "$status" "$through_mirror"

status=$(run_cli "Internal error:"$'\n'"java.net.SocketException: Connection reset"$'\n'"	Suppressed: org.jetbrains.amper.cli.UserReadableError: Kotlin compilation failed with 2 errors (see above)" 1)
expect "a compile error behind another task's failure" 1 "$status" "$through_mirror"

status=$(run_cli "BUILD SUCCESSFUL" 0)
expect "a build that succeeds through the mirror" 0 "$status" "$through_mirror"

status=$(run_cli "unused" 0 "")
expect "a machine without the mirror" 3 "$status" "unset do assembleRelease"

# A change to the mirror runs the guest agent's job, the only Gradle job a test run filters.
grep -Fq "part 'dsa/(guest/agent|protocol)/|\\.github/scripts/gradle/' agent" .github/workflows/test.yml

if [[ "$failed" -ne 0 ]]; then
  exit 1
fi
echo "gradle maven mirror: ok ($count jobs)"
