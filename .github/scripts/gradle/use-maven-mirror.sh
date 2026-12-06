#!/usr/bin/env bash
# Makes the Gradle builds a job runs after this step resolve Maven Central through Google's
# mirror of it first, and retry a busy or dropped connection instead of failing at once.
# Maven Central answers a runner that asks too often with 429 Too Many Requests, and one such
# answer used to fail a whole Gradle build, and with it every job that needed its output.
#
# Every job that runs Gradle, directly or through a script, has this step before it:
#
#   - name: Resolve Maven Central through a mirror
#     run: bash "$GITHUB_WORKSPACE/.github/scripts/gradle/use-maven-mirror.sh"
#
# It installs maven-mirror.gradle into the Gradle user home's init.d, where every Gradle
# version and every build the job starts reads it (the upstream apps' own builds too), and
# sets Gradle's retry and timeout properties in the same home's gradle.properties, which
# takes precedence over a project's own. The Kotlin CLI (./kotlin) resolves libraries
# without Gradle; it reads Maven Central's address from KOTLIN_DEFAULT_MAVEN_CENTRAL_URL, which
# this step points at the mirror for the rest of the job. The CLI takes one address only, so
# the jobs run it through kotlin-cli.sh, which runs it again with Maven Central's address
# when a run through the mirror fails for any reason but a compile error or a failing test.
set -euo pipefail

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
mirror="https://maven-central.storage-download.googleapis.com/maven2/"
home="${GRADLE_USER_HOME:-$HOME/.gradle}"

mkdir -p "$home/init.d"
cp "$here/maven-mirror.gradle" "$home/init.d/dsa-maven-mirror.gradle"

# Gradle reads two pairs of retry settings: the transport's (each request) and the
# repository's (each module's metadata). Gradle 8 and 9 count 429 and 408 as transient, as do
# dropped connections and server errors. The waits double from the first one: 2, 4, 8, 16 and
# 32 seconds, which outlasts a rate limit's window without stalling a job that will not
# recover. The timeouts are in milliseconds.
properties="$home/gradle.properties"
touch "$properties"
settings=(
  "org.gradle.internal.network.retry.max.attempts=6"
  "org.gradle.internal.network.retry.initial.backOff=2000"
  "org.gradle.internal.repository.max.retries=6"
  "org.gradle.internal.repository.initial.backoff=2000"
  "org.gradle.internal.http.connectionTimeout=60000"
  "org.gradle.internal.http.socketTimeout=60000"
)
for setting in "${settings[@]}"; do
  key="systemProp.${setting%%=*}"
  grep -vF "$key=" "$properties" > "$properties.new" || true
  echo "systemProp.$setting" >> "$properties.new"
  mv "$properties.new" "$properties"
done

if [[ -n "${GITHUB_ENV:-}" ]]; then
  echo "KOTLIN_DEFAULT_MAVEN_CENTRAL_URL=$mirror" >> "$GITHUB_ENV"
fi

echo "Gradle resolves Maven Central through $mirror first, then Maven Central itself:"
echo "  $home/init.d/dsa-maven-mirror.gradle"
printf '  systemProp.%s\n' "${settings[@]}"
