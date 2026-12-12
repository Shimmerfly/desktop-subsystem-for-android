#!/usr/bin/env bash
# Checks that every release publishes the macOS and Linux hosts beside the Windows installers:
# the macOS package and disk image, default and one pair per Android major with an image, and
# the .deb and .rpm of each architecture, under the names the release gives them, in
# SHA256SUMS.txt and the notes. A release that lacks one of them, or carries one named
# otherwise, fails. They are built by the same steps the package tests run, from the image
# list, and the Windows installers never wait for them.
set -euo pipefail

root="$(cd "$(dirname "$0")/../.." && pwd)"
release="$root/.github/scripts/release"
assets="$release/unix-assets.sh"
notes="$release/unix-release-notes.sh"
publish="$release/publish-unix-assets.sh"
workflow="$root/.github/workflows/release-image.yml"
macos_test="$root/.github/workflows/test-macos-package.yml"
linux_test="$root/.github/workflows/test-linux-package.yml"

fail() {
    echo "fr1 fr15 macOS and Linux release: $*" >&2
    exit 1
}

scratch="$(mktemp -d "${TMPDIR:-/tmp}/fr1-unix.XXXXXX")"
trap 'rm -rf "$scratch"' EXIT

# A job's own text in the release workflow, up to the next job.
job() {
    awk -v job="  $1:" '$0 == job { on = 1; next } on && /^  [A-Za-z0-9_-]+:$/ { exit } on' "$workflow"
}

# fr1_a_release_names_the_macos_packages_per_major
out="$(bash "$assets" names --version 1.2.0 --macos "17 16")"
expected="DSA-v1.2.0-macos-arm64.pkg
DSA-v1.2.0-macos-arm64.dmg
DSA-v1.2.0-a17-macos-arm64.pkg
DSA-v1.2.0-a17-macos-arm64.dmg
DSA-v1.2.0-a16-macos-arm64.pkg
DSA-v1.2.0-a16-macos-arm64.dmg
kernel-source-arm64.tar.gz"
[[ "$out" == "$expected" ]] || fail "the macOS files are not named DSA-v<version>[-a<major>]-macos-arm64.pkg and .dmg with the arm64 kernel's source: $out"
# When 18 ships, the names follow the majors given, with no edit here.
bash "$assets" names --version 1.3.0 --macos "18 17" | grep -qx 'DSA-v1.3.0-a18-macos-arm64.pkg' \
    || fail "a preset for a new major is not named"
[[ "$(bash "$assets" names --version 1.2.1-dev.7 --macos "")" == "DSA-v1.2.1-dev.7-macos-arm64.pkg
DSA-v1.2.1-dev.7-macos-arm64.dmg
kernel-source-arm64.tar.gz" ]] || fail "a Development build's default macOS pair is not named as a release's"

# fr15_a_release_names_the_linux_packages_per_architecture
out="$(bash "$assets" names --version 1.2.0 --linux "x64 arm64")"
expected="DSA-v1.2.0-linux-x64.deb
DSA-v1.2.0-linux-x64.rpm
DSA-v1.2.0-linux-arm64.deb
DSA-v1.2.0-linux-arm64.rpm
kernel-source-arm64.tar.gz"
[[ "$out" == "$expected" ]] || fail "the Linux files are not named DSA-v<version>-linux-<arch>.deb and .rpm with the arm64 kernel's source: $out"
# The x86_64 packages alone ship no arm64 kernel; their kernel's source is the Windows
# installer's kernel-source.tar.gz.
[[ "$(bash "$assets" names --version 1.2.0 --linux x64)" == "DSA-v1.2.0-linux-x64.deb
DSA-v1.2.0-linux-x64.rpm" ]] || fail "the x86_64 Linux packages alone are named with an arm64 kernel source"
if bash "$assets" names --version 1.2.0 --linux amd64 >/dev/null 2>&1; then
    fail "a Linux architecture other than the Windows files' x64 and arm64 was named"
fi

# fr1_a_release_without_the_macos_or_linux_files_fails
full=(--version 1.2.0 --macos "17 16" --linux "x64 arm64")
dir="$scratch/release"
mkdir -p "$dir"
while read -r name; do printf 'x' > "$dir/$name"; done < <(bash "$assets" names "${full[@]}")
bash "$assets" check "${full[@]}" "$dir" >/dev/null || fail "a release with every file was refused"
for gone in DSA-v1.2.0-a16-macos-arm64.dmg DSA-v1.2.0-macos-arm64.pkg DSA-v1.2.0-linux-arm64.rpm DSA-v1.2.0-linux-x64.deb; do
    mv "$dir/$gone" "$scratch/held"
    if out="$(bash "$assets" check "${full[@]}" "$dir" 2>&1)"; then
        fail "a release without $gone was accepted"
    fi
    [[ "$out" == *"$gone is missing"* ]] || fail "the missing $gone is not named: $out"
    mv "$scratch/held" "$dir/$gone"
done
rm "$dir"/*-macos-*
if bash "$assets" check "${full[@]}" "$dir" >/dev/null 2>&1; then
    fail "a release without any macOS file was accepted"
fi
while read -r name; do printf 'x' > "$dir/$name"; done < <(bash "$assets" names "${full[@]}")
: > "$dir/DSA-v1.2.0-linux-x64.deb"
if bash "$assets" check "${full[@]}" "$dir" >/dev/null 2>&1; then
    fail "an empty package was accepted"
fi
printf 'x' > "$dir/DSA-v1.2.0-linux-x64.deb"

# fr1_a_release_with_an_arm64_kernel_and_no_arm64_source_fails
# The macOS files and the arm64 Linux packages carry the arm64 kernel, so each set alone needs
# its source too.
for set in "--macos 17" "--linux arm64" "--macos 17 --linux x64"; do
    read -r -a flags <<<"$set"
    mv "$dir/kernel-source-arm64.tar.gz" "$scratch/held"
    if out="$(bash "$assets" check --version 1.2.0 "${flags[@]}" "$dir" 2>&1)"; then
        mv "$scratch/held" "$dir/kernel-source-arm64.tar.gz"
        fail "a release with the arm64 kernel and no arm64 source was accepted ($set)"
    fi
    [[ "$out" == *"kernel-source-arm64.tar.gz is missing"* ]] || fail "the missing arm64 source is not named ($set): $out"
    mv "$scratch/held" "$dir/kernel-source-arm64.tar.gz"
done
mv "$dir/kernel-source-arm64.tar.gz" "$scratch/held"
x64="$scratch/x64"
mkdir -p "$x64"
cp "$dir/DSA-v1.2.0-linux-x64.deb" "$dir/DSA-v1.2.0-linux-x64.rpm" "$x64/"
bash "$assets" check --version 1.2.0 --linux x64 "$x64" >/dev/null \
    || fail "the x86_64 Linux packages alone were asked for an arm64 kernel source"
mv "$scratch/held" "$dir/kernel-source-arm64.tar.gz"
: > "$dir/kernel-source-arm64.tar.gz"
if bash "$assets" check "${full[@]}" "$dir" >/dev/null 2>&1; then
    fail "an empty arm64 kernel source was accepted"
fi
printf 'x' > "$dir/kernel-source-arm64.tar.gz"
# Every job that ships the arm64 kernel takes the source the kernel build made, from the image
# that carries the kernel, and publishes it through one script.
grep -Fq -- '--kernel-source .scratch/kernel-source/kernel-source-arm64.tar.gz' <<<"$(job macos-package)" \
    || fail "the macOS packages are built without their kernel's source"
grep -Fq -- '--kernel-source .scratch/kernel-source/kernel-source-arm64.tar.gz' <<<"$(job linux-packages)" \
    || fail "the arm64 Linux packages are built without their kernel's source"
installer_arm64="$(job installer-arm64)"
grep -Fq 'publish-kernel-source.sh --version $version --arch arm64' <<<"$installer_arm64" \
    || fail "the ARM64 installer ships the arm64 kernel without its source"
grep -Fq 'kernel-source.tar.gz' <<<"$installer_arm64" || fail "the ARM64 installer does not take the source of its kernel"
grep -Fq 'publish-kernel-source.sh' "$publish" || fail "the macOS and Linux files are published without the arm64 kernel's source"
for text in 'SHA256SUMS.txt' 'gh release edit "$tag" --notes-file' 'kernel-source-$arch.tar.gz' 'cmp -s'; do
    grep -Fq "$text" "$release/publish-kernel-source.sh" || fail "publish-kernel-source.sh does not use $text"
done
grep -Fq 'carries another $arch kernel than the images taken before it' "$release/take-image.sh" \
    || fail "images with different arm64 kernels could share one source file"

# fr1_a_file_named_otherwise_fails
for stray in DSA-1.2.0.pkg DSA-1.2.0-a17.dmg desktop-subsystem-for-android_1.2.0_amd64.deb DSA-v1.2.0-a15-macos-arm64.pkg; do
    printf 'x' > "$dir/$stray"
    if out="$(bash "$assets" check "${full[@]}" "$dir" 2>&1)"; then
        fail "a release with $stray was accepted"
    fi
    [[ "$out" == *"$stray is not a name the release gives its files"* ]] || fail "$stray is not named: $out"
    # Nothing is published from a folder holding it; this fails before gh is reached.
    if out="$(GH_TOKEN= bash "$publish" --version 1.2.0 --preset-majors "17 16" --newest-major 17 --repo-key no "$dir" 2>&1)"; then
        fail "publishing a folder with $stray went ahead"
    fi
    [[ "$out" == *"$stray is not a name the release gives its files"* ]] || fail "publishing did not refuse $stray: $out"
    rm "$dir/$stray"
done

# fr1_a_dmg_that_does_not_carry_what_its_pkg_installs_fails
# A disk image's contents stand in for the mounted image: the check takes a folder in its place.
dmg_check="$release/macos-dmg.sh"
pairs="$scratch/dmg-pairs"
mkdir -p "$pairs/DSA-v1.2.0-macos-arm64.dmg" "$pairs/DSA-v1.2.0-a16-macos-arm64.dmg"
printf 'the default package' > "$pairs/DSA-v1.2.0-macos-arm64.pkg"
printf 'the a16 package' > "$pairs/DSA-v1.2.0-a16-macos-arm64.pkg"
cp "$pairs/DSA-v1.2.0-macos-arm64.pkg" "$pairs/DSA-v1.2.0-macos-arm64.dmg/Install DSA.pkg"
cp "$pairs/DSA-v1.2.0-a16-macos-arm64.pkg" "$pairs/DSA-v1.2.0-a16-macos-arm64.dmg/Install DSA.pkg"
bash "$dmg_check" pairs "$pairs" >/dev/null || fail "disk images that hold their own packages were refused"
# DSA.app alone, as the disk images held before: no configuration and no image.
mv "$pairs/DSA-v1.2.0-a16-macos-arm64.dmg/Install DSA.pkg" "$scratch/held.pkg"
mkdir -p "$pairs/DSA-v1.2.0-a16-macos-arm64.dmg/DSA.app/Contents"
if out="$(bash "$dmg_check" pairs "$pairs" 2>&1)"; then
    fail "a disk image holding DSA.app alone was accepted"
fi
[[ "$out" == *"does not hold Install DSA.pkg"* ]] || fail "the missing package is not named: $out"
[[ "$out" == *"holds DSA.app"* ]] || fail "DSA.app beside the package is not named: $out"
rm -rf "$pairs/DSA-v1.2.0-a16-macos-arm64.dmg/DSA.app"
# The default package inside the a16 disk image: it would install another Android.
cp "$pairs/DSA-v1.2.0-macos-arm64.pkg" "$pairs/DSA-v1.2.0-a16-macos-arm64.dmg/Install DSA.pkg"
if out="$(bash "$dmg_check" pairs "$pairs" 2>&1)"; then
    fail "a disk image holding another package was accepted"
fi
[[ "$out" == *"is not DSA-v1.2.0-a16-macos-arm64.pkg"* ]] || fail "the wrong package is not named: $out"
mv "$scratch/held.pkg" "$pairs/DSA-v1.2.0-a16-macos-arm64.dmg/Install DSA.pkg"
rm "$pairs/DSA-v1.2.0-a16-macos-arm64.pkg"
if bash "$dmg_check" pairs "$pairs" >/dev/null 2>&1; then
    fail "a disk image without a package of its name was accepted"
fi
job_text="$(awk '$0 == "  macos-package:" { on = 1; next } on && /^  [A-Za-z0-9_-]+:$/ { exit } on' "$workflow")"
grep -Fq 'macos-dmg.sh pairs "$out"' <<<"$job_text" || fail "the release does not check each disk image holds its package"
grep -Fq 'macos-dmg.sh" pairs .' "$macos_test" || fail "the macOS package test does not check the disk image holds its package"
grep -Eq '^make_image "\$package" ' "$root/dsa/host/platform/macos/packaging/build-app.sh" \
    || fail "the default disk image is not made from its package"
grep -Eq '^    make_image "\$preset_package" ' "$root/dsa/host/platform/macos/packaging/build-app.sh" \
    || fail "a preset disk image is not made from its package"

# fr1_the_release_notes_say_the_hosts_are_previews_and_how_to_open_the_macos_files
section="$(bash "$notes" --version 1.2.0 --newest-major 17 --repo-key no "$dir")"
for text in "preview" "may not work fully" "not notarized" "Open Anyway" "Control-click" \
    "register no package repository" "SHA256SUMS.txt" "<!-- dsa-macos-linux:start -->" "<!-- dsa-macos-linux:end -->" \
    "double-click **Install DSA**" "installs the same thing as that .pkg" "updates the Android image"; do
    [[ "$section" == *"$text"* ]] || fail "the notes do not say \"$text\": $section"
done
while read -r name; do
    # The arm64 kernel's source has its own line (publish-kernel-source.sh).
    [[ "$name" == *.tar.gz ]] && continue
    [[ "$section" == *"**$name**"* ]] || fail "the notes do not name $name"
done < <(bash "$assets" names "${full[@]}")
# a17 before a16, as the Windows table lists them.
[[ "$section" == *"a17-macos-arm64.pkg"*"a16-macos-arm64.pkg"* ]] || fail "the presets are not newest first"
section="$(bash "$notes" --version 1.2.0 --newest-major 17 --repo-key yes "$dir")"
[[ "$section" == *"registers DSA's signed package repository"* ]] || fail "with the key, the notes do not say the packages register the repository"
# A file the release does not carry is never named.
rm "$dir"/*.deb "$dir"/*.rpm
section="$(bash "$notes" --version 1.2.0 --newest-major 17 --repo-key no "$dir")"
[[ "$section" != *".deb"* && "$section" != *"package repository"* ]] || fail "the notes name Linux packages the release lacks"

# fr1_the_release_builds_macos_and_linux_with_the_package_tests_steps
grep -Fq 'uses: ./.github/actions/macos-package' "$workflow" || fail "the release does not build macOS through the shared action"
grep -Fq 'uses: ./.github/actions/macos-package' "$macos_test" || fail "the macOS package test does not build through the shared action"
grep -Fq 'uses: ./.github/actions/linux-packages' "$workflow" || fail "the release does not build Linux through the shared action"
grep -Fq 'uses: ./.github/actions/linux-packages' "$linux_test" || fail "the Linux package test does not build through the shared action"
for test_workflow in "$macos_test" "$linux_test" "$workflow"; do
    if grep -Eq '^[^#]*(build-app\.sh|build-packages\.sh)' "$test_workflow"; then
        fail "$(basename "$test_workflow") calls the packaging script itself instead of the shared action"
    fi
done

# fr1_the_macos_packages_carry_an_image_and_presets_from_the_list
macos_job="$(job macos-package)"
[[ -n "$macos_job" ]] || fail "the release has no macos-package job"
grep -Fq 'name: Build the macOS packages (macos-latest, arm64)' <<<"$macos_job" || fail "the macOS job is not named in sentence case with its runner"
grep -Fq 'preset_majors' <<<"$macos_job" || fail "the macOS presets are not taken from the image list"
grep -Fq 'take-image.sh' <<<"$macos_job" || fail "the macOS packages carry no image from the signed lists"
grep -Fq 'images: .scratch/macos-images' <<<"$macos_job" || fail "the macOS packages are built without their images"
grep -Fq 'releases/download/images/images-arm64.json' <<<"$macos_job" || fail "the macOS service does not read the ARM64 image list"
if grep -Eq '(a1[0-9]|"1[0-9] 1[0-9]"|--major 1[0-9])' <<<"$macos_job"; then
    fail "the macOS job writes an Android major by hand"
fi
grep -Fq 'DSA_IMAGES' "$root/dsa/host/platform/macos/packaging/build-app.sh" || fail "build-app.sh puts no image in the package"
# fr14_the_macos_package_configures_image_updates (the macOS host's tests read the same file)
grep -Fq '"$here/installer/dsa-hostd.json.in"' "$root/dsa/host/platform/macos/packaging/build-app.sh" \
    || fail "the macOS package does not write its configuration from dsa-hostd.json.in"
grep -Fq '"list_url": "@IMAGE_LIST_URL@"' "$root/dsa/host/platform/macos/packaging/installer/dsa-hostd.json.in" \
    || fail "the macOS package's configuration names no image list"
grep -Fq '@IMAGE_CHOICE@' "$root/dsa/host/platform/macos/packaging/installer/Distribution.xml" \
    || fail "the installer package has no place for the image component"

# fr15_the_linux_packages_carry_the_kernel_and_image_for_each_architecture
linux_job="$(job linux-packages)"
[[ -n "$linux_job" ]] || fail "the release has no linux-packages job"
grep -Fq 'name: Build the Linux packages (${{ matrix.os }}, ${{ matrix.arch }})' <<<"$linux_job" || fail "the Linux job is not named <what> (<os>, <arch>)"
grep -Fq 'fromJSON(needs.channel.outputs.linux_matrix)' <<<"$linux_job" || fail "the Linux architectures do not come from the channel job"
grep -Fq '"asset_arch":"x64"' "$workflow" && grep -Fq '"asset_arch":"arm64"' "$workflow" \
    || fail "a release does not build Linux for x64 and arm64"
grep -Fq 'take-image.sh' <<<"$linux_job" || fail "the Linux packages carry no image from the signed lists"
grep -Fq 'kernel: ${{ env.KERNEL }}' <<<"$linux_job" || fail "the Linux packages carry no real kernel"
grep -Fq 'secrets.DSA_REPO_GPG_KEY' <<<"$linux_job" || fail "the Linux packages never register the signed repository"
grep -Fq -- '--no-repo' "$root/.github/actions/linux-packages/action.yml" \
    || fail "without the repository key the Linux packages are not built at all"

# fr15_the_linux_packages_service_updates_the_image_from_its_architectures_list
packaging="$root/dsa/host/platform/linux/packaging"
grep -Fq '"$here/dsa-hostd.json.in"' "$packaging/build-packages.sh" || fail "the Linux package does not write its configuration from dsa-hostd.json.in"
for key in '"images_dir": "/var/lib/dsa"' '"first_image"' '"list_url": "@IMAGE_LIST_URL@"' '"trusted_keys": ["@TRUSTED_KEY@"]' '"channel": "@CHANNEL@"'; do
    grep -Fq "$key" "$packaging/dsa-hostd.json.in" || fail "the Linux package's configuration lacks $key"
done
if grep -Eq '"image_dir"|"system_image"' "$packaging/dsa-hostd.json.in"; then
    fail "the Linux package boots a fixed image folder instead of its update store"
fi
grep -Fq 'store_image="$stage/var/lib/dsa/images/$image_version"' "$packaging/build-packages.sh" \
    || fail "the Linux package does not put its image in the service's update store"
grep -Fq 'image-list-url: https://github.com/${{ env.OFFICIAL_REPOSITORY }}/releases/download/images/images${{ matrix.image_arch == '"'arm64'"' && '"'-arm64'"' || '"''"' }}.json' <<<"$linux_job" \
    || fail "the release's Linux packages do not name their architecture's image list"
grep -Fq 'trusted-key: ${{ needs.list.outputs.public_key || needs.published.outputs.public_key }}' <<<"$linux_job" \
    || fail "the release's Linux packages do not name the image lists' key"

# fr1_a_failing_macos_or_linux_build_never_stops_the_windows_installers
for windows in installer installer-arm64 dev-installer; do
    # Read from the job's whole text, not through a pipe: grep -m1 stops at the first match,
    # and awk, still writing a job longer than its buffer, then dies of SIGPIPE, which
    # pipefail turns into a silent end of this script.
    windows_job="$(job "$windows")"
    needs="$(grep -m1 '^    needs:' <<<"$windows_job" || true)"
    [[ -n "$needs" ]] || fail "the $windows job was not found"
    if grep -Eq 'macos-package|linux-packages|unix-publish' <<<"$needs"; then
        fail "the $windows job waits for the macOS or Linux packages: $needs"
    fi
done

# fr1_the_release_publishes_and_checks_every_macos_and_linux_file
publish_job="$(job unix-publish)"
[[ -n "$publish_job" ]] || fail "the release has no job that publishes the macOS and Linux files"
needs="$(grep -m1 '^    needs:' <<<"$publish_job")"
for need in installer installer-arm64 macos-package linux-packages; do
    grep -Eq "[[ ,]$need[],]" <<<"$needs" || fail "the publish job does not wait for $need: $needs"
done
grep -Fq "needs.installer.result == 'success'" <<<"$publish_job" || fail "the publish job does not need the Windows release to exist"
grep -Fq "github.repository == 'thisisthepy/desktop-subsystem-for-android'" <<<"$publish_job" || fail "the publish job runs outside the official repository"
grep -Fq '!inputs.dev_build' <<<"$publish_job" || fail "a Development build publishes its macOS and Linux files"
grep -Fq 'publish-unix-assets.sh' <<<"$publish_job" || fail "the publish job does not add the files, their hashes and their notes"
grep -Fq 'unix-assets.sh check --version "$VERSION"' <<<"$publish_job" || fail "the publish job does not check the release has every file"
grep -Fq -- '--macos "$PRESET_MAJORS" --linux "x64 arm64"' <<<"$publish_job" || fail "the publish job does not check every macOS and Linux file"
grep -Fq 'SHA256SUMS.txt' "$publish" || fail "the macOS and Linux files are not in SHA256SUMS.txt"
grep -Fq 'gh release edit "$tag" --notes-file' "$publish" || fail "the macOS and Linux files are not in the notes"

# fr15_the_release_updates_the_signed_linux_repository
grep -Fq 'gh workflow run release-linux-repo.yml --ref "$GITHUB_REF_NAME"' <<<"$publish_job" \
    || fail "the release does not update the signed Linux repository"
grep -Fq 'HAS_REPO_KEY: ${{ secrets.DSA_REPO_GPG_KEY' <<<"$publish_job" || fail "the repository update does not depend on its signing key"
grep -Fq 'uses: ./.github/workflows/release-site.yml' "$root/.github/workflows/release-linux-repo.yml" \
    || fail "Linux repository release no longer builds the site with the repositories"
grep -Fq -- "--pattern '*.deb' --pattern '*.rpm'" "$root/.github/workflows/release-site.yml" \
    || fail "the site does not gather the .deb and .rpm files of every release"

# fr15_a_development_build_orders_below_its_release
grep -Fq '~dev.' "$root/dsa/host/platform/linux/packaging/build-packages.sh" \
    || fail "a Development build's Linux packages are not ordered below the release they lead up to"

echo "fr1 fr15 macOS and Linux release: ok"
