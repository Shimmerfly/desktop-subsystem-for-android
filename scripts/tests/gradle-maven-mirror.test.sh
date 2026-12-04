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
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$root"
install='.github/scripts/gradle/use-maven-mirror.sh'
init='.github/scripts/gradle/maven-mirror.gradle'
mirror='https://maven-central.storage-download.googleapis.com/maven2/'
failed=0

# The scripts of this repository that start Gradle, and the command that makes each one do it.
# A script that starts Gradle and is not listed here fails the test, so its jobs cannot go
# unchecked.
entries='gradlew|gradle [A-Za-z0-9:-]|\./kotlin '
entries+='|dsa/apps/apps\.py build'
entries+='|dsa/graphics/verify/build-test-apps\.sh'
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
  while read -r job gradle mirror; do
    [[ -z "$job" ]] && continue
    count=$((count + 1))
    if [[ "$mirror" -eq 0 ]]; then
      echo "$workflow: job $job runs Gradle (line $gradle) without the Maven Central mirror step ($install)" >&2
      failed=1
    elif [[ "$mirror" -gt "$gradle" ]]; then
      echo "$workflow: job $job runs Gradle (line $gradle) before the Maven Central mirror step (line $mirror)" >&2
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
grep -Fq 'settings.dependencyResolutionManagement.repositories' "$init"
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

# A change to the mirror runs the guest agent's job, the only Gradle job a test run filters.
grep -Fq "part 'dsa/(guest/agent|protocol)/|\\.github/scripts/gradle/' agent" .github/workflows/test.yml

if [[ "$failed" -ne 0 ]]; then
  exit 1
fi
echo "gradle maven mirror: ok ($count jobs)"
