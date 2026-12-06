# Builds the DSA package (dsa-<version>.msi) and setup.exe (setup-<version>.exe) into
# dsa\target\installer. Needs Rust, the .NET 8 SDK (for the setup screens in setup-ui\ and
# the settings app in ..\settings\), and WiX 5:
#
#   dotnet tool install --global wix --version 5.0.2
#
# The bootstrapper extension is downloaded from NuGet into dsa\target\installer and passed
# to WiX by path. (In 5.0.2 its DLL is named WixToolset.BootstrapperApplications.wixext.dll,
# which WiX does not find under the package's name.) setup.exe needs it for the variables
# that the command line may set.
#
# -AndroidMajor is the Android major the default setup.exe installs: the newest image's in the
# release's image list. The first screen of setup.exe shows it. Without it that screen leaves
# it out.
#
# -PresetMajors builds, beside the default setup.exe, one preset setup.exe per Android major
# (setup-a<major>-<version>.exe, with dsa-a<major>-<version>.msi inside): the same programs,
# with installer-preset.json added, which fixes the computer to that major. Its first screen
# names that major as fixed. Only the packages are built again, not the programs.
#
# -ImageDir names an image folder made by dsa/guest/image/make-image.py; its version comes
# from its image.json. (-ImageVersion, -ImageMajor and -ImageBuild describe an older folder
# that holds only system.vhdx.) Without -ImageDir the package carries no Android image; the service then downloads the
# newest supported image from -ListUrl after installation. -PlaceholderKernel puts an empty
# kernel in the package, for testing the installer before a kernel is built.
#
# -PlaceholderKernel makes a test package, which must never be taken for the real one: its
# files are dsa-test-<version>.msi and setup-test-<version>.exe, its product name ends in
# "(test package)", and its service says it is a test package each time it starts. A real
# package needs -Kernel and -GfxstreamBackend (or the renderer a local graphics build left).
#
# -Arch is the platform the package is for: x64 or arm64. Without it the package is for the
# machine that builds it. The programs are built for that platform's Rust target
# (x86_64-pc-windows-msvc or aarch64-pc-windows-msvc) and the settings app for its runtime
# (win-x64 or win-arm64). The arm64 package installs only on ARM64 Windows; its kernel is the
# arm64 build's Image rather than bzImage. The setup screens stay x64 in both: they are a
# .NET Framework 4.7.2 program that the engine starts as its own process, and ARM64 Windows
# 11 runs it under emulation.
#
# -ProgramListUrl names the signed program list the service updates DSA itself from (it
# needs -ListUrl, and the same -TrustedKey signs both lists). Without it the installed DSA
# is updated by hand. It is the stable channel's list; -PrereleaseProgramListUrl names the
# pre-release channel's, which a computer that takes pre-releases reads beside it.
#
# -Channel is the release channel this installer is published on, stable or prerelease. A
# computer whose settings record no channel yet starts on it; upgrades keep the channel the
# computer has. Without it the version decides: below 1.0 every release is a pre-release.
#
# -ReleaseTag names the GitHub release this build is published as (v<version>); the licence
# bundle points at the kernel source asset of that release.
#
# -GeodataDir names a folder that dsa/host/core/geodata/build-geodata.py filled (its
# address-boundaries.bin and NOTICE.txt): the boundaries the window manager turns positions
# into addresses with. Without it this script runs build-geodata.py, which downloads its pinned
# sources once into .scratch\geodata in the repository.
#
# -AvbKey gives DSA's AVB public key (the modulus `openssl rsa -noout -modulus` prints for the
# key set's avb.pem), which the service is built with to verify every boot. -RequireAvbKey, which
# a release passes, refuses to build without it.
param(
    [string]$Version = "0.1.0",
    [string]$Kernel,
    [switch]$PlaceholderKernel,
    [string]$ImageDir,
    [string]$ImageVersion,
    [int]$ImageMajor,
    [long]$ImageBuild,
    [string]$ListUrl,
    [string[]]$TrustedKey = @(),
    [string]$ProgramListUrl,
    [string]$PrereleaseProgramListUrl,
    [ValidateSet("", "stable", "prerelease")]
    [string]$Channel = "",
    [string]$PipeSddl,
    [int]$AndroidMajor,
    [int[]]$PresetMajors = @(),
    [string]$GfxstreamBackend,
    [string]$ReleaseTag,
    [string]$GeodataDir,
    [ValidateSet("x64", "arm64")]
    [string]$Arch,
    [string]$AvbKey,
    [switch]$RequireAvbKey
)
$ErrorActionPreference = "Stop"

if (-not $Arch) {
    # The machine's own processor: PROCESSOR_ARCHITEW6432 is set when this PowerShell is
    # itself emulated.
    $native = if ($env:PROCESSOR_ARCHITEW6432) { $env:PROCESSOR_ARCHITEW6432 } else { $env:PROCESSOR_ARCHITECTURE }
    $Arch = if ($native -eq "ARM64") { "arm64" } else { "x64" }
}
# Windows Installer and the setup engine take versions of numbers only. A release's version
# is that already. A development build's, <major>.<minor>.<patch>-dev.<n>, which the
# Development build workflow passes, comes after the release before <major>.<minor>.<patch>
# and before that release itself, so it is packaged as the release before it with <n> as a
# fourth part: 0.2.4-dev.7 is 0.2.3.7. Setup then upgrades 0.2.3 to it, one development build
# to the next, and it to 0.2.4. The programs, the service's update check and the file names
# keep the full version.
if ($Version -match '^(\d+)\.(\d+)\.(\d+)-dev\.(\d+)$') {
    $vMajor = [int]$Matches[1]; $vMinor = [int]$Matches[2]; $vPatch = [int]$Matches[3]; $vDev = [int]$Matches[4]
    if ($vDev -gt 65535) { throw "the development build number $vDev is above 65535, which a package version cannot hold" }
    if ($vPatch -gt 0) { $vPatch -= 1 }
    elseif ($vMinor -gt 0) { $vMinor -= 1; $vPatch = 65534 }
    elseif ($vMajor -gt 0) { $vMajor -= 1; $vMinor = 255; $vPatch = 65534 }
    else { throw "$Version has no release before it to package it after" }
    $packageVersion = "$vMajor.$vMinor.$vPatch.$vDev"
} elseif ($Version -match '^\d+(\.\d+){0,3}$') {
    $packageVersion = $Version
} else {
    throw "$Version is not a version of numbers (such as 0.2.4) or a development build's (such as 0.2.4-dev.7)"
}

$rustTarget = if ($Arch -eq "arm64") { "aarch64-pc-windows-msvc" } else { "x86_64-pc-windows-msvc" }
$kernelName = if ($Arch -eq "arm64") { "Image" } else { "bzImage" }

$localGraphics = if ($Arch -eq "arm64") { "build-host-arm64" } else { "build-host" }

$testPackage = [bool]$PlaceholderKernel
$productName = if ($testPackage) { "Desktop Subsystem for Android (test package)" } else { "Desktop Subsystem for Android" }
$fileTag = if ($testPackage) { "test-" } else { "" }

$installer = $PSScriptRoot
$dsa = Resolve-Path (Join-Path $installer "..\..\..\..")
$out = Join-Path $dsa "target\installer"
$stage = Join-Path $out "stage"
Remove-Item -Recurse -Force $stage -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $stage | Out-Null

# The programs report this release's version, not their crates' own.
$env:DSA_VERSION = $Version
# DSA's AVB public key (-AvbKey, the modulus `openssl rsa -noout -modulus` prints), built into
# the service so it verifies every boot as a bootloader does and refuses an image the key did not
# sign. Without it the service boots every image unverified (orange, unlocked); a release refuses
# to build so (-RequireAvbKey).
$avbModulus = ($AvbKey -replace '^Modulus=', '').Trim()
if ($avbModulus) {
    if ($avbModulus -notmatch '^[0-9A-Fa-f]{512,}$') { throw "-AvbKey is not an RSA modulus of 2048 bits or more in hexadecimal" }
    $env:DSA_AVB_PUBLIC_KEY = $avbModulus
} elseif ($RequireAvbKey) {
    throw "-RequireAvbKey: a release builds DSA's AVB public key into the host, and -AvbKey is empty"
} else {
    Remove-Item Env:DSA_AVB_PUBLIC_KEY -ErrorAction SilentlyContinue
    Write-Warning "no -AvbKey: this build's service boots every image unverified"
}
# gfxstream's renderer is linked into dsa-gfx.exe from its static library: -GfxstreamBackend
# names the folder with dsa_gfx_backend.lib and dsa_gfx_backend.link (the dist\lib of
# dsa/graphics/host/build.ps1), or a local graphics build's is taken. No library is installed
# beside dsa-gfx.exe. A test package (-PlaceholderKernel) without one gets a dsa-gfx.exe that
# starts and says it has no renderer.
$localRenderer = Join-Path $dsa "..\..\..\.scratch\$localGraphics\dist\lib"
$gfxstreamDir = if ($GfxstreamBackend) {
    $GfxstreamBackend
} elseif (Test-Path (Join-Path $localRenderer "dsa_gfx_backend.lib")) {
    $localRenderer
} elseif ($PlaceholderKernel) {
    $null
} else {
    throw "name the folder with the renderer's static library with -GfxstreamBackend (or -PlaceholderKernel for an installer test)"
}
$rendererFeature = @()
if ($gfxstreamDir) {
    if (-not (Test-Path (Join-Path $gfxstreamDir "dsa_gfx_backend.lib"))) {
        throw "-GfxstreamBackend $gfxstreamDir holds no dsa_gfx_backend.lib"
    }
    $gfxstreamDir = (Resolve-Path $gfxstreamDir).Path
    $rendererFeature = @("--features", "dsa-host-windows/gfxstream")
}
Push-Location $dsa
try {
    # The renderer's folder is in the environment for this one cargo command only.
    if ($gfxstreamDir) { $env:DSA_GFX_BACKEND_DIR = $gfxstreamDir }
    cargo build --release --target $rustTarget -p dsa-host-windows --bin dsa-hostd --bin dsa-wm --bin dsa-gfx --bin dsa-app-window -p dsa-cli --bin dsa @rendererFeature
    if ($LASTEXITCODE -ne 0) { throw "cargo build for $rustTarget failed (rustup target add $rustTarget adds the target)" }
} finally {
    Remove-Item Env:DSA_GFX_BACKEND_DIR -ErrorAction SilentlyContinue
    Pop-Location
}
$built = Join-Path $dsa "target\$rustTarget\release"
foreach ($program in @("dsa-hostd.exe", "dsa-wm.exe", "dsa-gfx.exe", "dsa-app-window.exe", "dsa.exe")) {
    Copy-Item (Join-Path $built $program) $stage
}

# Generate the licence bundle for all shipped components and dependencies.
$python = if (Get-Command python3 -ErrorAction SilentlyContinue) { "python3" } else { "python" }
$licensesDir = Join-Path $stage "licenses"
$masterNotice = Join-Path $stage "NOTICE.txt"
$generateScript = Join-Path $installer "generate-licenses.py"
$releaseTagArgs = if ($ReleaseTag) { @("--release-tag", $ReleaseTag) } else { @() }
& $python $generateScript --workspace $dsa --out-dir $licensesDir --master-notice $masterNotice @releaseTagArgs
if ($LASTEXITCODE -ne 0) { throw "generating the licence bundle failed" }

# The address data: the administrative boundaries the window manager answers Android's
# address lookups from, with no server.
$stageGeodata = Join-Path $stage "geodata"
New-Item -ItemType Directory -Force $stageGeodata | Out-Null
if (-not $GeodataDir) {
    $GeodataDir = Join-Path $out "geodata"
    $geodataScript = Join-Path $dsa "host\core\geodata\build-geodata.py"
    $geodataArgs = @($geodataScript, "--out", (Join-Path $GeodataDir "address-boundaries.bin"))
    if (Get-Command uv -ErrorAction SilentlyContinue) {
        uv run @geodataArgs
    } else {
        & $python @geodataArgs
    }
    if ($LASTEXITCODE -ne 0) { throw "building the address data failed" }
}
foreach ($name in @("address-boundaries.bin", "NOTICE.txt")) {
    $file = Join-Path $GeodataDir $name
    if (-not (Test-Path $file)) { throw "$GeodataDir has no $name (build-geodata.py makes it)" }
    Copy-Item $file $stageGeodata
}

# Reject Microsoft WSA binaries or components in the payload.
$checkNoWsaScript = Join-Path $installer "check-no-wsa.py"
& $python $checkNoWsaScript --manifests (Join-Path $installer "dsa.wxs") (Join-Path $installer "bundle.wxs") `
    --stage-dir $stage --image-inputs (Join-Path $dsa "guest\image\inputs.json")
if ($LASTEXITCODE -ne 0) { throw "WSA binary check failed" }

if ($Kernel) {
    Copy-Item $Kernel (Join-Path $stage $kernelName)
} elseif ($PlaceholderKernel) {
    Set-Content -Path (Join-Path $stage $kernelName) -Value "" -NoNewline
} else {
    throw "name the guest kernel with -Kernel (or -PlaceholderKernel for an installer test)"
}

if ($ImageDir) { $ImageDir = (Resolve-Path $ImageDir).Path }
$imageManifest = $ImageDir -and (Test-Path (Join-Path $ImageDir "image.json"))
if ($imageManifest) {
    $image = Get-Content -Raw (Join-Path $ImageDir "image.json") | ConvertFrom-Json
    foreach ($name in @($image.files.PSObject.Properties.Name)) {
        if ($name -notin @("disk.vhdx", "system.vhdx", "data.vhdx", "initrd.img", $kernelName, "NOTICE.html.gz", "NOTICE.xml.gz", "NOTICE.txt")) {
            throw "image.json names $name, which this package does not know how to install"
        }
        if (-not (Test-Path (Join-Path $ImageDir $name))) { throw "$ImageDir has no $name" }
    }
    $ImageVersion = $image.version
    $ImageMajor = $image.android_major
    $ImageBuild = $image.build
}
if ($ImageDir) {
    if (-not $ImageVersion) { throw "-ImageDir needs an image.json, or -ImageVersion, -ImageMajor and -ImageBuild" }
    $first = [ordered]@{ version = $ImageVersion; android_major = $ImageMajor; build = $ImageBuild }
} else {
    # No image yet: any supported image is newer than this, so the first check downloads one.
    $first = [ordered]@{ version = "none"; android_major = 0; build = 0 }
}
# The user chooses both folders while installing, so the service fills in {program} (its
# own folder) and {data} (this file's folder) when it reads the file. Each user's Android
# disk is in their own profile, so the file names no data_dir.
$config = [ordered]@{
    kernel        = "{program}\vm\$kernelName"
    images_dir    = "{data}\images"
    first_image   = $first
    log_file      = "{data}\logs\dsa-hostd.log"
    settings_dir  = "{data}\settings"
}
if ($testPackage) { $config.test_package = $true }
if ($PipeSddl) { $config.pipe_sddl = $PipeSddl }
if ($ListUrl) {
    if ($TrustedKey.Count -eq 0) { throw "-ListUrl needs at least one -TrustedKey" }
    $config.update = [ordered]@{ list_url = $ListUrl; trusted_keys = $TrustedKey }
}
if ($ProgramListUrl) {
    if (-not $ListUrl) { throw "-ProgramListUrl needs -ListUrl and -TrustedKey" }
    # Downloaded setup files go to the service's own folder, which only SYSTEM and
    # Administrators can write to, since the service runs them.
    $config.update.program_list_url = $ProgramListUrl
    $config.update.program_dir = "{data}\updates"
}
if ($PrereleaseProgramListUrl) {
    if (-not $ProgramListUrl) { throw "-PrereleaseProgramListUrl needs -ProgramListUrl" }
    $config.update.prerelease_program_list_url = $PrereleaseProgramListUrl
}
if ($Channel) {
    if (-not $ProgramListUrl) { throw "-Channel needs -ProgramListUrl" }
    $config.update.channel = $Channel
}
$config | ConvertTo-Json -Depth 5 | Set-Content -Encoding utf8NoBOM (Join-Path $stage "dsa-hostd.json")
# An upgrade keeps dsa-hostd.json as the user left it, so it goes on naming the first
# installation's image and release lists. This file is replaced by every installation and
# tells the service what this package carries: the image it bundled (booted when newer than
# the current one) and the lists it was built for.
$package = [ordered]@{ first_image = $first }
if ($testPackage) { $package.test_package = $true }
if ($config.Contains("update")) { $package.update = $config.update }
$package | ConvertTo-Json -Depth 5 | Set-Content -Encoding utf8NoBOM (Join-Path $stage "installed-package.json")

# The setup screens: a .NET Framework 4.7.2 program that setup.exe carries and starts.
$setupUi = Join-Path $out "setup-ui"
dotnet build (Join-Path $installer "setup-ui\DsaSetup.csproj") -c Release -o $setupUi -p:Version=$packageVersion -p:InformationalVersion=$Version
if ($LASTEXITCODE -ne 0) { throw "building the setup screens failed" }

# The settings app and the APK Installer, the program .apk files open in: WPF apps for the
# .NET Framework 4.8 in Windows, installed in the program folder's settings\ folder beside
# dsa.exe. Each build merges the app's libraries (DsaSettings.Core, WPF UI and the packages
# they use) into its executable, so the folder gets each app's .exe, its .exe.config and its
# language folders, and nothing else: no runtime, no library. The installer makes their native
# images (dsa.wxs). Each is built for the package's processor, so an ARM64 package's apps run
# as ARM64 processes.
$settingsApp = Join-Path $out "settings-app"
Remove-Item -Recurse -Force $settingsApp -ErrorAction SilentlyContinue
New-Item -ItemType Directory -Force $settingsApp | Out-Null
$settingsPlatform = if ($Arch -eq "arm64") { "ARM64" } else { "x64" }
foreach ($app in @("DsaSettings", "DsaApkInstaller")) {
    dotnet build (Join-Path $installer "..\settings\$app\$app.csproj") -c Release -p:Platform=$settingsPlatform `
        -p:Version=$packageVersion -p:InformationalVersion=$Version
    if ($LASTEXITCODE -ne 0) { throw "building $app failed" }
    # Where Directory.Build.props puts the build: dsa\target\settings\<project>\bin\<platform>\Release\net48.
    $appBuild = Join-Path $dsa "target\settings\$app\bin\$settingsPlatform\Release\net48"
    if (-not (Test-Path (Join-Path $appBuild "$app.exe"))) { throw "building $app made no $app.exe in $appBuild" }
    Copy-Item (Join-Path $appBuild "$app.exe"), (Join-Path $appBuild "$app.exe.config") $settingsApp
    foreach ($satellite in Get-ChildItem $appBuild -Directory) {
        $resources = Join-Path $satellite.FullName "$app.resources.dll"
        if (Test-Path $resources) {
            New-Item -ItemType Directory -Force (Join-Path $settingsApp $satellite.Name) | Out-Null
            Copy-Item $resources (Join-Path $settingsApp $satellite.Name)
        }
    }
}
# Only the two executables, their .exe.config and their own satellite resources.
$unexpected = Get-ChildItem $settingsApp -Recurse -File | Where-Object {
    $_.Name -notin @("DsaSettings.exe", "DsaSettings.exe.config", "DsaApkInstaller.exe", "DsaApkInstaller.exe.config",
        "DsaSettings.resources.dll", "DsaApkInstaller.resources.dll")
}
if ($unexpected) { throw "the settings folder has files besides the two apps: $($unexpected.FullName -join ', ')" }

$balVersion = "5.0.2"
$balDir = Join-Path $out "ext\bal-$balVersion"
$balDll = Join-Path $balDir "wixext5\WixToolset.BootstrapperApplications.wixext.dll"
if (-not (Test-Path $balDll)) {
    New-Item -ItemType Directory -Force $balDir | Out-Null
    $nupkg = Join-Path $balDir "bal.zip"
    Invoke-WebRequest -Uri "https://api.nuget.org/v3-flatcontainer/wixtoolset.bal.wixext/$balVersion/wixtoolset.bal.wixext.$balVersion.nupkg" -OutFile $nupkg
    Expand-Archive -Path $nupkg -DestinationPath $balDir -Force
    if (-not (Test-Path $balDll)) { throw "the bootstrapper extension has no $balDll" }
}

$utilVersion = "5.0.2"
$utilDir = Join-Path $out "ext\util-$utilVersion"
$utilDll = Join-Path $utilDir "wixext5\WixToolset.Util.wixext.dll"
if (-not (Test-Path $utilDll)) {
    New-Item -ItemType Directory -Force $utilDir | Out-Null
    $nupkg = Join-Path $utilDir "util.zip"
    Invoke-WebRequest -Uri "https://api.nuget.org/v3-flatcontainer/wixtoolset.util.wixext/$utilVersion/wixtoolset.util.wixext.$utilVersion.nupkg" -OutFile $nupkg
    Expand-Archive -Path $nupkg -DestinationPath $utilDir -Force
    if (-not (Test-Path $utilDll)) { throw "the util extension has no $utilDll" }
}

$msi = Join-Path $out "dsa-$fileTag$Version.msi"
$setup = Join-Path $out "setup-$fileTag$Version.exe"
$defines = @("-d", "Arch=$Arch", "-d", "KernelName=$kernelName", "-d", "Version=$packageVersion", "-d", "ProductName=$productName", "-d", "SourceDir=$stage", "-d", "SettingsDir=$settingsApp")
if ($ImageDir) { $defines += @("-d", "ImageDir=$ImageDir", "-d", "ImageVersion=$ImageVersion") }
if ($imageManifest) {
    $defines += @("-d", "ImageManifest=1")
    # An image of one disk (disk.vhdx), or of a system image and a data disk template.
    if ($image.files.PSObject.Properties.Name -contains "system.vhdx") { $defines += @("-d", "ImageSplitDisks=1") }
    if ($image.files.PSObject.Properties.Name -contains $kernelName) { $defines += @("-d", "ImageKernel=$kernelName") }
    foreach ($noticeCandidate in @("NOTICE.html.gz", "NOTICE.xml.gz", "NOTICE.txt")) {
        if (Test-Path (Join-Path $ImageDir $noticeCandidate)) {
            $defines += @("-d", "ImageNotice=$noticeCandidate")
            break
        }
    }
}

Push-Location $installer
try {
    $msiExt = if (Test-Path $utilDll) { @("-ext", $utilDll) } else { @("-ext", "WixToolset.Util.wixext") }
    # The package's own tables are English (the machine's package, one language); every word
    # Windows shows each user afterwards is an indirect string into dsa-app-window.exe, in
    # that user's display language. dsa.<culture>.wxl holds the same strings in each of the
    # other interface languages, for a package built with that -culture.
    $loc = @("-culture", "en-US", "-loc", "dsa.en-us.wxl")
    foreach ($wxl in @("dsa.ko-kr.wxl", "dsa.ja-jp.wxl", "dsa.zh-cn.wxl", "dsa.zh-tw.wxl", "dsa.es-es.wxl", "dsa.fr-fr.wxl",
            "dsa.de-de.wxl", "dsa.pt-br.wxl", "dsa.ru-ru.wxl", "dsa.it-it.wxl", "dsa.vi-vn.wxl", "dsa.id-id.wxl", "dsa.tr-tr.wxl")) {
        $loc += @("-loc", $wxl)
    }
    wix build -arch $Arch @msiExt @defines @loc dsa.wxs -o $msi
    if ($LASTEXITCODE -ne 0) { throw "building the package failed" }
    $bundleDefines = @("-d", "Arch=$Arch", "-d", "Version=$packageVersion", "-d", "ProductName=$productName", "-d", "MsiPath=$msi", "-d", "SetupUiDir=$setupUi")
    if ($AndroidMajor -gt 0) { $bundleDefines += @("-d", "AndroidMajor=$AndroidMajor") }
    if ($ImageDir) { $bundleDefines += @("-d", "BundledImage=1") }
    wix build -arch $Arch -ext $balDll @bundleDefines bundle.wxs -o $setup
    if ($LASTEXITCODE -ne 0) { throw "building setup.exe failed" }
    Write-Host "built $msi and $setup"

    # The preset packages: the same stage with installer-preset.json added.
    $presetFile = Join-Path $stage "installer-preset.json"
    try {
        foreach ($major in $PresetMajors) {
            if ($major -le 0) { throw "-PresetMajors names $major, which is no Android major" }
            ([ordered]@{ android_major = $major } | ConvertTo-Json) | Set-Content -Encoding utf8NoBOM $presetFile
            $presetMsi = Join-Path $out "dsa-${fileTag}a$major-$Version.msi"
            $presetSetup = Join-Path $out "setup-${fileTag}a$major-$Version.exe"
            wix build -arch $Arch @msiExt @defines -d "PresetMajor=$major" @loc dsa.wxs -o $presetMsi
            if ($LASTEXITCODE -ne 0) { throw "building the Android $major package failed" }
            $presetDefines = @("-d", "Arch=$Arch", "-d", "Version=$packageVersion", "-d", "ProductName=$productName", "-d", "MsiPath=$presetMsi",
                "-d", "SetupUiDir=$setupUi", "-d", "AndroidMajor=$major", "-d", "AndroidPinned=1")
            if ($ImageDir) { $presetDefines += @("-d", "BundledImage=1") }
            wix build -arch $Arch -ext $balDll @presetDefines bundle.wxs -o $presetSetup
            if ($LASTEXITCODE -ne 0) { throw "building the Android $major setup.exe failed" }
            Write-Host "built $presetMsi and $presetSetup"
        }
    } finally { Remove-Item -Force $presetFile -ErrorAction SilentlyContinue }
} finally { Pop-Location }
