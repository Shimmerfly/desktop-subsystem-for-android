#!/usr/bin/env bash
# Puts the macOS host's programs together as DSA.app, signs it with the virtualization
# entitlement, and wraps it in an installer package (.pkg) and a disk image (.dmg) that holds
# that same package, so either file installs the same thing.
#
# Usage: build-app.sh <version> <programs folder> <output folder> [with renderer]
#
# A fourth argument (anything but empty) says dsa-gfx in the programs folder has gfxstream's
# renderer linked into it (built with the gfxstream feature). No renderer library goes into
# the bundle; the Vulkan loader and MoltenVK the renderer runs on go into Frameworks.
#
# The programs folder holds the release builds (dsa-app-window, dsa, and the service, window
# manager, graphics renderer and device lender programs when they are built). The settings app (dsa-settings)
# is taken from there too, or built from the Swift package in ../settings when it is not.
# The icons are the ones dsa/brand/generate.py renders into ./icon. DSA_SIGN_IDENTITY names
# the Developer ID to sign with; without it the bundle is signed ad hoc, which runs on the machine that
# built it and is ready to be signed for distribution. DSA_INSTALLER_IDENTITY signs the
# package the same way.
#
# DSA_PRESET_MAJORS names Android majors (such as "17 16") to build preset packages for, beside
# the default ones: DSA-<version>-a<major>.pkg and .dmg. Each is the same signed programs with
# Contents/Resources/installer-preset.json added, which fixes the computer to that major; only
# the bundle's outer signature is made again. The release names them
# DSA-v<version>-a<major>-macos-arm64.pkg and .dmg.
#
# DSA_IMAGES names a folder of Android image folders (each with its image.json, as
# dsa/guest/image/make-image.py makes them and a release publishes them). With it, each
# package also installs into the computer's DSA folder (/Library/Application Support/DSA) the
# image of its Android major, under images/<image version>, and the service's configuration,
# dsa-hostd.json, which names that image as the first one: the agent reads both when it
# starts, and ends at once without them. The default package takes the image of
# DSA_ANDROID_MAJOR, each preset package the image of its own major. DSA_IMAGE_LIST_URL and
# DSA_TRUSTED_KEY (the signed image list for ARM64 hosts and the public key that signs it)
# and DSA_CHANNEL (stable or prerelease) go into the configuration (installer/dsa-hostd.json.in),
# so the service takes image updates as it does on every host: each user's agent boots the
# installed image where it is and downloads newer ones into the user's own DSA folder, which
# it may write without a password. The image goes in a component package of its own, made
# once per major and shared by every package of that major.
#
# The address data (the administrative boundaries the device lender turns Android's positions
# into addresses with) goes into Contents/Resources/geodata: from DSA_GEODATA_DIR, a folder
# dsa/host/core/geodata/build-geodata.py filled, or made here by that script, which downloads
# its pinned sources once into .scratch/geodata in the repository.
set -euo pipefail

version="${1:?the version, such as 0.1.0}"
programs="${2:?the folder of the built programs}"
out_arg="${3:?the output folder}"
renderer="${4:-}"

here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
root="$(cd "$here/../../../../.." && pwd)"
mkdir -p "$out_arg"
out="$(cd "$out_arg" && pwd)"

app="$out/DSA.app"
rm -rf "$app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Frameworks" "$app/Contents/Resources/licenses"

sed "s/@VERSION@/$version/g" "$here/Info.plist" > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"
printf 'APPL????' > "$app/Contents/PkgInfo"

# The bundle's executable is the settings app (SwiftUI): its window, its menu bar item and its
# Dock icon are what opening DSA.app shows. It is built here from the Swift package beside
# this folder unless the programs folder already holds it.
settings_package="$here/../settings"
if [[ ! -x "$programs/dsa-settings" ]]; then
    scratch="$root/dsa/target/dsa-settings"
    swift build -c release --package-path "$settings_package" --scratch-path "$scratch" \
        --product dsa-settings
    swift_bin="$(swift build -c release --package-path "$settings_package" --scratch-path "$scratch" --show-bin-path)"
else
    swift_bin="$programs"
fi
cp "$swift_bin/dsa-settings" "$app/Contents/MacOS/"

# The window host is required: it is the template each app's own bundle copies, and the
# window manager runs it for an app that has no bundle. It lives in a helper bundle of its own,
# with its own bundle identifier, and never in DSA.app's Contents/MacOS: a window host that ran
# as DSA.app would make macOS take DSA.app for running, and opening DSA.app would then bring
# that window forward instead of starting the settings app.
helper="$app/Contents/Helpers/DSA App Window.app"
mkdir -p "$helper/Contents/MacOS" "$helper/Contents/Resources"
sed "s/@VERSION@/$version/g" "$here/window-host-Info.plist" > "$helper/Contents/Info.plist"
plutil -lint "$helper/Contents/Info.plist"
printf 'APPL????' > "$helper/Contents/PkgInfo"
cp "$programs/dsa-app-window" "$helper/Contents/MacOS/"
# The others are taken when they were built.
for program in dsa dsa-hostd dsa-gfx; do
    if [[ -f "$programs/$program" ]]; then
        cp "$programs/$program" "$app/Contents/MacOS/"
    fi
done
# The window manager and the device lender run all session long and talk to the window
# server, so each gets a helper bundle of its own, with its own bundle identifier, like the
# window host. Run from DSA.app's Contents/MacOS, either would make macOS take DSA.app for
# running, and opening DSA.app would only reactivate it instead of starting the settings app.
# make_helper <bundle name> <program> <Info.plist>: the helper's path is printed.
make_helper() {
    local bundle="$app/Contents/Helpers/$1"
    mkdir -p "$bundle/Contents/MacOS" "$bundle/Contents/Resources"
    sed "s/@VERSION@/$version/g" "$here/$3" > "$bundle/Contents/Info.plist"
    plutil -lint "$bundle/Contents/Info.plist" >&2
    printf 'APPL????' > "$bundle/Contents/PkgInfo"
    cp "$programs/$2" "$bundle/Contents/MacOS/"
    cp "$here/icon/DSA.icns" "$bundle/Contents/Resources/DSA.icns"
    printf '%s\n' "$bundle"
}
wm_helper=""
if [[ -f "$programs/dsa-wm" ]]; then
    wm_helper="$(make_helper "DSA Window Manager.app" dsa-wm dsa-wm-Info.plist)"
fi
devices_helper=""
if [[ -f "$programs/dsa-devices" ]]; then
    devices_helper="$(make_helper "DSA Devices.app" dsa-devices dsa-devices-Info.plist)"
fi
# The agents DSA.app registers through SMAppService (dsa-hostd install-agent), so macOS names
# them DSA in its background item notices and Login Items settings. Each property list names
# its program relative to the bundle and is sealed by the app's signature below. One whose
# program was not built is left out, and install-agent then falls back to legacy agents.
agents="$app/Contents/Library/LaunchAgents"
mkdir -p "$agents"
add_agent() {
    sed "s/@VERSION@/$version/g" "$here/launch-agents/$1.plist" > "$agents/$1.plist"
    plutil -lint "$agents/$1.plist"
}
if [[ -f "$app/Contents/MacOS/dsa-hostd" ]]; then
    add_agent io.github.thisisthepy.dsa.hostd
fi
if [[ -n "$wm_helper" ]]; then
    add_agent io.github.thisisthepy.dsa.wm
fi
if [[ -n "$devices_helper" ]]; then
    add_agent io.github.thisisthepy.dsa.devices
fi
if [[ -n "$renderer" ]]; then
    frameworks="$app/Contents/Frameworks"
    renderer_program="$app/Contents/MacOS/dsa-gfx"
    [[ -f "$renderer_program" ]] || { echo "dsa-gfx is not in $programs" >&2; exit 1; }
    # gfxstream is linked into dsa-gfx. A library it links from where it was built (Homebrew)
    # comes along into Frameworks and dsa-gfx is pointed at that copy, so DSA.app runs on a
    # Mac without Homebrew.
    while read -r dependency; do
        case "$dependency" in
            /usr/lib/* | /System/* | @*) continue ;;
        esac
        name="$(basename "$dependency")"
        cp "$dependency" "$frameworks/$name"
        chmod u+w "$frameworks/$name"
        install_name_tool -id "@rpath/$name" "$frameworks/$name"
        install_name_tool -change "$dependency" "@executable_path/../Frameworks/$name" \
            "$renderer_program"
    done < <(otool -L "$renderer_program" | tail -n +2 | awk '{print $1}')
    # The renderer opens the Vulkan loader by name when it runs, so nothing above listed it.
    loader="${DSA_VULKAN_LOADER:-}"
    if [[ -z "$loader" ]] && command -v brew >/dev/null; then
        loader="$(brew --prefix vulkan-loader 2>/dev/null)/lib/libvulkan.dylib"
    fi
    if [[ -n "$loader" && -f "$loader" ]]; then
        bash "$here/bundle-vulkan-loader.sh" "$loader" "$frameworks"
    else
        echo "the Vulkan loader was not found (set DSA_VULKAN_LOADER); the renderer needs it" >&2
        exit 1
    fi
    # MoltenVK is the Vulkan driver the loader opens; its description sits in Resources,
    # where the window manager points the loader (VK_ICD_FILENAMES).
    moltenvk="${DSA_MOLTENVK:-}"
    if [[ -z "$moltenvk" ]] && command -v brew >/dev/null; then
        moltenvk="$(brew --prefix molten-vk 2>/dev/null)/lib/libMoltenVK.dylib"
    fi
    if [[ -n "$moltenvk" && -f "$moltenvk" ]]; then
        cp "$moltenvk" "$frameworks/libMoltenVK.dylib"
        mkdir -p "$app/Contents/Resources/vulkan/icd.d"
        cat > "$app/Contents/Resources/vulkan/icd.d/MoltenVK_icd.json" <<'JSON'
{
    "file_format_version": "1.0.0",
    "ICD": {
        "library_path": "../../../Frameworks/libMoltenVK.dylib",
        "api_version": "1.2.0",
        "is_portability_driver": true
    }
}
JSON
    else
        echo "MoltenVK was not found (set DSA_MOLTENVK); the renderer needs it installed" >&2
    fi
fi
cp "$root/LICENSE" "$app/Contents/Resources/licenses/DSA.txt"

geodata="${DSA_GEODATA_DIR:-}"
if [[ -z "$geodata" ]]; then
    geodata="$out/geodata"
    if command -v uv >/dev/null; then
        uv run "$root/dsa/host/core/geodata/build-geodata.py" --out "$geodata/address-boundaries.bin"
    else
        python3 "$root/dsa/host/core/geodata/build-geodata.py" --out "$geodata/address-boundaries.bin"
    fi
fi
mkdir -p "$app/Contents/Resources/geodata"
for file in address-boundaries.bin NOTICE.txt; do
    if [[ ! -f "$geodata/$file" ]]; then
        echo "$geodata has no $file (build-geodata.py makes it)" >&2
        exit 1
    fi
    cp "$geodata/$file" "$app/Contents/Resources/geodata/"
done

# The app icon, one for every macOS version, at every size from 16 to 1024 px in one .icns,
# and the menu bar's template image at 1x and 2x.
cp "$here/icon/DSA.icns" "$app/Contents/Resources/DSA.icns"
cp "$here/icon/DSA.icns" "$helper/Contents/Resources/DSA.icns"
# Each companion app's own icon in the same format and sizes, none with a badge: the settings
# app (DSA.app itself) and Files are the plain symbol, the APK Installer the open box.
cp "$here/icon/Settings.icns" "$here/icon/ApkInstaller.icns" "$here/icon/Files.icns" \
    "$app/Contents/Resources/"
cp "$here/icon/MenuBarTemplate.png" "$here/icon/MenuBarTemplate@2x.png" "$app/Contents/Resources/"
# The same picture as a layered Icon Composer source, for the Liquid Glass look. It goes
# beside the package and the disk image.
rm -rf "$out/DSA.icon"
cp -R "$here/icon/DSA.icon" "$out/DSA.icon"

# The settings app's texts: its String Catalog compiled to a string table for each of the
# fourteen languages the bundle declares (CFBundleLocalizations), looked up in the user's
# language. A language the catalog left out would show its keys, so the build stops.
xcrun xcstringstool compile "$settings_package/Resources/Localizable.xcstrings" \
    --output-directory "$app/Contents/Resources"
declared="$(/usr/libexec/PlistBuddy -c "Print :CFBundleLocalizations" "$app/Contents/Info.plist")"
for language in en ko ja zh-Hans zh-Hant es fr de pt-BR ru it vi id tr; do
    if ! grep -qx "[[:space:]]*$language" <<<"$declared"; then
        echo "Info.plist does not list $language in CFBundleLocalizations" >&2
        exit 1
    fi
    table="$app/Contents/Resources/$language.lproj/Localizable.strings"
    if [[ ! -s "$table" ]]; then
        echo "the String Catalog gave no $language table ($table)" >&2
        exit 1
    fi
    plutil -lint "$table"
done

identity="${DSA_SIGN_IDENTITY:--}"
sign() {
    codesign --force --timestamp=none --options runtime \
        --entitlements "$here/dsa.entitlements" --sign "$identity" "$@"
}
# The Mac's passkeys for Android apps need dsa-devices signed with Apple's browser passkey
# entitlement, which only a provisioning profile that grants it allows. DSA_PASSKEY_PROFILE
# names that profile; it is embedded in the bundle, and its identifiers are merged into
# dsa-devices' entitlements. Without it dsa-devices is signed like the other programs, and
# Android is told the Mac's passkeys are unavailable.
devices_entitlements="$here/dsa.entitlements"
if [[ -n "${DSA_PASSKEY_PROFILE:-}" ]]; then
    if [[ -z "$devices_helper" ]]; then
        echo "DSA_PASSKEY_PROFILE is set but dsa-devices was not built" >&2
        exit 1
    fi
    # The profile belongs to the bundle that holds dsa-devices, its helper bundle.
    cp "$DSA_PASSKEY_PROFILE" "$devices_helper/Contents/embedded.provisionprofile"
    devices_entitlements="$out/dsa-devices.entitlements"
    cp "$here/dsa-devices-passkeys.entitlements" "$devices_entitlements"
    granted="$out/profile-entitlements.plist"
    security cms -D -i "$DSA_PASSKEY_PROFILE" > "$out/profile.plist"
    /usr/libexec/PlistBuddy -x -c "Print :Entitlements" "$out/profile.plist" > "$granted"
    for key in com.apple.application-identifier com.apple.developer.team-identifier; do
        if value="$(/usr/libexec/PlistBuddy -c "Print :$key" "$granted" 2>/dev/null)"; then
            /usr/libexec/PlistBuddy -c "Add :$key string $value" "$devices_entitlements"
        fi
    done
    rm -f "$out/profile.plist" "$granted"
fi
# Inside out: libraries and programs first, then the helper bundles, the app last.
for library in "$app/Contents/Frameworks"/*.dylib; do
    [[ -e "$library" ]] || continue
    codesign --force --timestamp=none --sign "$identity" "$library"
done
for program in "$app/Contents/MacOS"/*; do
    case "$(basename "$program")" in
        dsa-settings) continue ;;
        *) sign "$program" ;;
    esac
done
# Each helper bundle is signed whole (its program and its Info.plist), before the outer app.
if [[ -n "$devices_helper" ]]; then
    codesign --force --timestamp=none --options runtime \
        --entitlements "$devices_entitlements" --sign "$identity" "$devices_helper"
fi
if [[ "$devices_entitlements" == "$out/"* ]]; then
    rm -f "$devices_entitlements"
fi
if [[ -n "$wm_helper" ]]; then
    sign "$wm_helper"
fi
sign "$helper"
sign "$app"
codesign --verify --strict --verbose=2 "$app"

installer_identity=()
if [[ -n "${DSA_INSTALLER_IDENTITY:-}" ]]; then
    installer_identity=(--sign "$DSA_INSTALLER_IDENTITY")
fi

# The Android images the packages install, when DSA_IMAGES names them.
images_root="${DSA_IMAGES:-}"
if [[ -n "$images_root" ]]; then
    [[ -d "$images_root" ]] || { echo "DSA_IMAGES names $images_root, which is no folder" >&2; exit 1; }
    images_root="$(cd "$images_root" && pwd)"
    if [[ ! "${DSA_ANDROID_MAJOR:-}" =~ ^[1-9][0-9]*$ ]]; then
        echo "DSA_IMAGES needs DSA_ANDROID_MAJOR, the Android major the default package installs" >&2
        exit 1
    fi
    # The installed agent updates its image from the list, as on every host.
    if [[ ! "${DSA_IMAGE_LIST_URL:-}" =~ ^https://[^[:space:]\"]+$ ]]; then
        echo "DSA_IMAGES needs DSA_IMAGE_LIST_URL, the https address of the signed image list for ARM64 hosts" >&2
        exit 1
    fi
    if [[ ! "${DSA_TRUSTED_KEY:-}" =~ ^[0-9a-fA-F]{64}$ ]]; then
        echo "DSA_IMAGES needs DSA_TRUSTED_KEY, the list's public key in hexadecimal" >&2
        exit 1
    fi
    case "${DSA_CHANNEL:-}" in
        stable | prerelease) ;;
        *) echo "DSA_IMAGES needs DSA_CHANNEL, stable or prerelease, not \"${DSA_CHANNEL:-}\"" >&2; exit 1 ;;
    esac
    command -v jq >/dev/null || { echo "jq reads the images' image.json and is not installed" >&2; exit 1; }
    rm -rf "$out/components"
fi
# image_for <major>: the image folder under DSA_IMAGES whose image.json names that major.
image_for() {
    local dir
    for dir in "$images_root"/*/; do
        dir="${dir%/}"
        [[ -f "$dir/image.json" ]] || continue
        if [[ "$(jq -r .android_major "$dir/image.json")" == "$1" ]]; then
            printf '%s\n' "$dir"
            return
        fi
    done
    echo "DSA_IMAGES has no image of Android $1" >&2
    return 1
}
# image_component <major>: the component package that puts Android <major>'s image and the
# service's configuration in the computer's DSA folder. Made once per major; its path is
# printed.
image_component() {
    local major="$1"
    local component="$out/components/DSA-image-a$major.pkg"
    if [[ -f "$component" ]]; then
        printf '%s\n' "$component"
        return
    fi
    local dir image_version build root
    dir="$(image_for "$major")" || return 1
    image_version="$(jq -r .version "$dir/image.json")"
    build="$(jq -r .build "$dir/image.json")"
    root="$out/image-root-a$major"
    rm -rf "$root"
    mkdir -p "$root/images/$image_version" "$out/components"
    # Hard links where the image is on the same disk, as it is gigabytes.
    local file
    for file in "$dir"/*; do
        ln -f "$file" "$root/images/$image_version/" 2>/dev/null \
            || cp "$file" "$root/images/$image_version/"
        chmod 0644 "$root/images/$image_version/$(basename "$file")"
    done
    # The configuration the macOS host's tests read too (installer/dsa-hostd.json.in). The
    # image stays in this folder, which only an administrator may change; each user's agent
    # boots it from here and keeps the images it downloads in the user's own DSA folder.
    sed -e "s|@IMAGE_VERSION@|$image_version|g" -e "s|@ANDROID_MAJOR@|$major|g" \
        -e "s|@BUILD@|$build|g" -e "s|@IMAGE_LIST_URL@|$DSA_IMAGE_LIST_URL|g" \
        -e "s|@TRUSTED_KEY@|$DSA_TRUSTED_KEY|g" -e "s|@CHANNEL@|$DSA_CHANNEL|g" \
        "$here/installer/dsa-hostd.json.in" > "$root/dsa-hostd.json"
    if grep -q '@' "$root/dsa-hostd.json"; then
        echo "dsa-hostd.json.in has a placeholder build-app.sh does not fill" >&2
        exit 1
    fi
    jq -e '.first_image and .update.list_url' "$root/dsa-hostd.json" >/dev/null
    pkgbuild --root "$root" --install-location "/Library/Application Support/DSA" \
        --identifier org.thisisthepy.dsa.image --version "$version" "$component" >&2
    rm -rf "$root"
    printf '%s\n' "$component"
}
# make_package <app> <package>: the component package (the app and its postinstall) goes
# inside a product archive that carries the installer's design: the artwork, the welcome and
# conclusion pages in every language the Windows installer speaks, and the licence. Only the
# product archive is signed. The component always replaces /Applications/DSA.app, also over a
# higher version (a development build over a release, or an older Android preset), and never
# goes into a copy of DSA.app found elsewhere on the disk. With an image component (its path as
# the third argument), the product archive installs it first, so the configuration and the
# image are in place before the app's postinstall starts the agent.
make_package() {
    local bundle="$1" target="$2" image_pkg="${3:-}"
    local work="$out/pkg"
    rm -rf "$work"
    mkdir -p "$work/root"
    cp -R "$bundle" "$work/root/"
    pkgbuild --analyze --root "$work/root" "$work/component.plist"
    plutil -replace 0.BundleIsVersionChecked -bool NO "$work/component.plist"
    plutil -replace 0.BundleIsRelocatable -bool NO "$work/component.plist"
    plutil -replace 0.BundleOverwriteAction -string upgrade "$work/component.plist"
    pkgbuild --root "$work/root" --component-plist "$work/component.plist" \
        --install-location /Applications \
        --scripts "$here/scripts" \
        --identifier org.thisisthepy.dsa --version "$version" "$work/DSA-component.pkg"
    cp -R "$here/installer/resources" "$work/resources"
    cp "$root/LICENSE" "$work/resources/LICENSE.txt"
    sed "s/@VERSION@/$version/" "$here/installer/Distribution.xml" > "$work/Distribution.xml"
    if [[ -n "$image_pkg" ]]; then
        ln -f "$image_pkg" "$work/DSA-image.pkg" 2>/dev/null || cp "$image_pkg" "$work/DSA-image.pkg"
        sed -i '' \
            -e 's|<!-- @IMAGE_CHOICE@ -->|<pkg-ref id="org.thisisthepy.dsa.image" />|' \
            -e "s|<!-- @IMAGE_PKG_REF@ -->|<pkg-ref id=\"org.thisisthepy.dsa.image\" version=\"$version\" onConclusion=\"none\">DSA-image.pkg</pkg-ref>|" \
            "$work/Distribution.xml"
        grep -Fq 'DSA-image.pkg</pkg-ref>' "$work/Distribution.xml" \
            || { echo "Distribution.xml has no place for the image component" >&2; exit 1; }
    fi
    productbuild --distribution "$work/Distribution.xml" --resources "$work/resources" \
        --package-path "$work" \
        ${installer_identity[@]+"${installer_identity[@]}"} "$target"
    rm -rf "$work"
}

# The disk image window's background, drawn once (installer/make-dmg-art.swift): the line that
# says to open the package, in the installer artwork's colours, at 1x and 2x in one TIFF.
dmg_background=""
dmg_background() {
    if [[ -z "$dmg_background" ]]; then
        local art="$out/dmg-art"
        rm -rf "$art"
        swift "$here/installer/make-dmg-art.swift" \
            "$root/dsa/host/platform/windows/installer/setup-ui/assets/logo.png" "$art"
        tiffutil -cathidpicheck "$art/dmg-background.png" "$art/dmg-background@2x.png" \
            -out "$art/background.tiff"
        dmg_background="$art/background.tiff"
    fi
}

# make_image <package> <image> <volume name>: the disk image of an installer package, which
# holds that same package as Install DSA.pkg and nothing else to open, so the disk image and
# the package of one name install the same thing: DSA.app, and with an image the configuration
# and the first Android image in the computer's DSA folder, which dragging an app could never
# place. The window's design is one TIFF holding the 1x and 2x background, and a .DS_Store that
# make-dmg-store.swift writes on the mounted read-write image (no Finder involved), because
# the background's alias names the volume's creation date and the file's catalog ID. A
# placeholder of the store's size keeps room for it on the tightly sized image.
make_image() {
    local package="$1" target="$2" volume="$3"
    local staging="$out/dmg"
    local writable="${target%.dmg}-rw.dmg"
    dmg_background
    rm -rf "$staging" "$target" "$writable"
    mkdir -p "$staging/.background"
    # A hard link: the package with an image is gigabytes, and hdiutil copies it in anyway.
    ln -f "$package" "$staging/Install DSA.pkg" 2>/dev/null || cp "$package" "$staging/Install DSA.pkg"
    cp "$dmg_background" "$staging/.background/background.tiff"
    head -c 8196 /dev/zero > "$staging/.DS_Store"
    hdiutil create -volname "$volume" -srcfolder "$staging" -fs HFS+ -format UDRW "$writable"
    rm -rf "$staging"
    local mount
    mount="$(hdiutil attach -nobrowse -noautoopen "$writable" | awk -F '\t' '/^\/dev\/.*Apple_HFS/ { print $NF }')"
    [[ -d "$mount" ]] || { echo "could not mount $writable" >&2; exit 1; }
    swift "$here/installer/make-dmg-store.swift" "$mount" || { hdiutil detach "$mount"; exit 1; }
    hdiutil detach "$mount"
    hdiutil convert "$writable" -format UDZO -o "$target"
    rm -f "$writable"
}

default_image_pkg=""
if [[ -n "$images_root" ]]; then
    default_image_pkg="$(image_component "$DSA_ANDROID_MAJOR")"
fi
package="$out/DSA-$version.pkg"
make_package "$app" "$package" "$default_image_pkg"
image="$out/DSA-$version.dmg"
make_image "$package" "$image" "DSA $version"

echo "Built $app"
echo "Built $package"
echo "Built $image"

for major in ${DSA_PRESET_MAJORS:-}; do
    if [[ ! "$major" =~ ^[1-9][0-9]*$ ]]; then
        echo "DSA_PRESET_MAJORS names $major, which is no Android major" >&2
        exit 1
    fi
    preset_root="$out/preset-a$major"
    rm -rf "$preset_root"
    mkdir -p "$preset_root"
    cp -R "$app" "$preset_root/"
    preset_app="$preset_root/DSA.app"
    printf '{\n  "android_major": %s\n}\n' "$major" > "$preset_app/Contents/Resources/installer-preset.json"
    sign "$preset_app"
    codesign --verify --strict --verbose=2 "$preset_app"
    preset_image_pkg=""
    if [[ -n "$images_root" ]]; then
        preset_image_pkg="$(image_component "$major")"
    fi
    preset_package="$out/DSA-$version-a$major.pkg"
    make_package "$preset_app" "$preset_package" "$preset_image_pkg"
    preset_image="$out/DSA-$version-a$major.dmg"
    make_image "$preset_package" "$preset_image" "DSA $version (Android $major)"
    rm -rf "$preset_root"
    echo "Built $preset_package"
    echo "Built $preset_image"
done
# The image components are inside the packages now.
rm -rf "$out/components" "$out/dmg-art"
