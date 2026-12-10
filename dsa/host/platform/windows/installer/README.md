# installer

The Windows installer: `dsa.wxs` is the package (MSI), `bundle.wxs` wraps it in
`setup.exe` with this project's own setup screens (`setup-ui/`). They are built with WiX 5
and the .NET SDK, build tools that are not shipped with DSA.

```
dotnet tool install --global wix --version 5.0.2
pwsh dsa/host/platform/windows/installer/build.ps1 -Version 0.1.0 -Kernel bzImage `
    -GfxstreamBackend .scratch/build-host/dist/lib `
    -ListUrl https://.../images.json -TrustedKey <public key> -AndroidMajor 17 `
    -ProgramListUrl https://.../program-stable.json `
    -PrereleaseProgramListUrl https://.../program-prerelease.json -Channel prerelease
```

The results land in `dsa/target/installer/`.

The package also installs DSA's Group Policy templates, `policy/dsa.admx` and a `dsa.adml`
for each of the 14 interface languages, into `%WINDIR%\PolicyDefinitions`, where the Local
Group Policy Editor finds them under Administrative Templates, Desktop Subsystem for Android.
A domain's administrator copies the same files to the central store. Each policy writes a
value under `HKLM\Software\Policies\Desktop Subsystem for Android`, which the service follows
at once: which apps can be installed (open, no-sideload or allowlist, and the allowed signing
certificates), root elevation and its approval mode, developer mode and adb, the alternative
stores and microG, and Google Play. A value set there wins over what users choose, and the
settings app shows it as managed by the organization.

`-PlaceholderKernel` builds a test package instead, which only checks the installer: its
kernel and graphics library are empty stand-ins. It cannot be taken for the real one. Its
files are `dsa-test-<version>.msi` and `setup-test-<version>.exe`, its product name ends in
"(test package)", and its service writes a line saying so to its log each time it starts.
CI keeps both: `installer-windows-<version>` holds test packages, and
`installer-real-windows` the real one, built with the published kernel and update lists and
the graphics library of the newest graphics build.

A release ships setup.exe only, as `DSA-v<version>-win-x64-setup.exe`, with its SHA-256 in
`SHA256SUMS.txt`. The package (`dsa-<version>.msi`, and `image.cab` when it carries an
image) is inside it, and that MSI is what deployments with `msiexec` use.
WiX's `wix burn extract DSA-v<version>-win-x64-setup.exe -o <folder>` takes it out, under the names the
engine keeps inside: `a0` is the package and `a1`, when there is one, the image cabinet.
Rename them to `dsa-<version>.msi` and `image.cab` side by side. (`setup.exe /layout`
copies only `setup.exe` itself, because the package is embedded in it.)

## What the package does

- Installs `dsa-hostd` as the `DsaHost` service (SYSTEM, started automatically) and puts
  `dsa` on the system PATH.
- Writes the service's configuration to `C:\ProgramData\DSA\dsa-hostd.json`. A later
  install keeps an edited file.
- Lets the user choose both folders in `setup.exe` (Change, on its first screen): the program folder
  (`C:\Program Files\DSA` by default) and the folder for the configuration, logs and
  Android images (`C:\ProgramData\DSA` by default). The configuration names them as
  `{program}` and `{data}`, and the service fills them in when it reads it. With the MSI
  alone they are the `INSTALLFOLDER` and `DATAFOLDER` properties. The package records
  both under `HKLM\SOFTWARE\thisisthepy\DSA`, and a later version keeps them.
- With `-ProgramListUrl`, lets the service update DSA itself: it checks the signed
  program list, downloads a newer `setup.exe` into `C:\ProgramData\DSA\updates`, and runs
  it quietly once no user's Android is running (or at once on `dsa update`). Setup logs to
  `C:\ProgramData\DSA\logs\setup-<version>.log`. `"program": false` in the `update`
  section of the configuration turns it off.
- With `-PrereleaseProgramListUrl` as well, a computer that takes pre-releases reads that
  list beside the stable one and installs the higher version. `-Channel` (`stable` or
  `prerelease`) records the channel the installer is published on; a first installation
  starts on it, and an upgrade keeps the channel the computer has.
- Keeps each user's Android disk in their own profile, as
  `%LOCALAPPDATA%\DSA\android.vhdx`, the way WSL keeps each user's distributions. The
  service creates it the first time that user starts Android, and gives the VM access to
  that one file when it starts.
- Puts the guest kernel in `C:\Program Files\DSA\vm\` and, when built with `-ImageDir`,
  the first Android image in the update store. `-ImageDir` names a folder made by
  `dsa/guest/image/make-image.py`, and the image's version comes from its `image.json`.
  Without an image the service downloads the newest supported one from `-ListUrl`.
- Installs DSA Settings, the settings app, in `C:\Program Files\DSA\settings\` with a
  Start menu shortcut named "DSA Settings". It is a WPF app with WPF UI's Windows 11 style
  controls (built from `dsa/host/platform/windows/settings/`) for the .NET Framework 4.8 that
  every Windows 10 and 11 has, so it carries no runtime and needs nothing installed first. It
  is one executable, with its libraries merged in, and the installer makes its native image
  with the .NET Framework's NGen after copying it (and removes the image on uninstall), so it
  does not compile itself each time it starts. It changes settings only through the service,
  which keeps them in `C:\ProgramData\DSA\settings` (`settings_dir` in the configuration).
- Installs the APK Installer (`DsaApkInstaller.exe`) beside it, in the same folder and on the
  same runtime, without a Start menu shortcut. `.apk` files open in it, and Open with lists it
  as "APK Installer".
- The arm64 package builds both apps as ARM64 programs, so they run as ARM64 processes. Only
  .NET Framework 4.8.1 has the ARM64 runtime they need. Windows 11 22H2 and later have it;
  Windows 11 21H2 (build 22000) on ARM64 has only 4.8. On an ARM64 PC whose
  `HKLM\SOFTWARE\Microsoft\NET Framework Setup\NDP\v4\Full` `Release` value (in the native
  64-bit view) is missing or below 533320, the arm64 `setup.exe` stops before it detects,
  plans or changes anything. Its screen says that .NET Framework 4.8.1 is needed and that
  Windows Update or Microsoft's download page
  (https://dotnet.microsoft.com/download/dotnet-framework/net481, a link on the screen) has
  it, and offers only Close. `/quiet` and `/passive` show nothing, write the reason to the log
  and end with 1603. The arm64 MSI run directly stops the same way, with a launch condition
  (`Installed OR NETFX4RELEASE >= "#533320"`), so it still repairs and removes an installed
  DSA. Setup does not install .NET Framework itself, and uninstalling (`/uninstall`) is never
  stopped. The x64 package runs on 4.8 and has no such check.
- Puts the licence bundle and master notice in `C:\Program Files\DSA\licenses\` and
  `C:\Program Files\DSA\NOTICE.txt`.
- Keeps the image in `image.cab` beside the MSI, because an MSI holds at most 2 GB.
  `setup.exe` carries both.
- Lets Hyper-V's virtual machines (`S-1-5-83-0`) read the kernel and the images, which a VM
  needs to boot from them. `C:\ProgramData\DSA` is otherwise for SYSTEM and Administrators
  only.
- Replaces every program file on every installation, upgrade and repair, even one whose
  version is higher or that was changed after it was installed. Before that it ends every
  DSA program still running from them in every session (the window manager, the app
  windows and the settings app), and afterwards starts the window manager again for each
  signed-in user.
- Installs a rebuild of the version already installed (development and CI builds share a
  version) as an upgrade: double-click the newer MSI or `setup.exe`. Each build is its own
  product to Windows Installer, so it replaces the one before it rather than repairing it.
  `msiexec /i dsa-<version>.msi REINSTALL=ALL REINSTALLMODE=vamus` does the same for a newer
  build, and repairs the build that is installed when it is the same package.
- Registers nothing for the VMs' Hyper-V sockets under
  `HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Virtualization\GuestCommunicationServices`.
  The service writes who may use each port into each VM's own document instead, for that
  VM's user alone. Earlier versions registered their ports there for every user of the
  computer, so every installation, upgrade, repair and uninstall removes those keys. It
  removes only DSA's service IDs whose `ElementName` is still the one DSA wrote, so another
  program's key for the same port stays; a key already gone is not an error.
- Removes the images, the settings and each user's files only on a real uninstall. A repair
  (`msiexec /fa`, or Repair in Installed apps), a reinstall, a change and an upgrade keep
  them.
- When the image the service last used has missing or broken files, the service moves to
  a usable installed image, or downloads one when there is none, rather than waiting on
  files that cannot boot.
- Leaves nothing behind when it is cancelled or fails. The window managers start and
  virtualization is turned on only in commit actions, once the installation can no longer
  roll back (as deferred actions when rollback is disabled, since nothing is undone then).
  A first installation that rolls back also removes the native images it made and the
  files its service wrote in the data folder.
- Does not stop when virtualization is off. `setup.exe` reads what it can (Virtual Machine
  Platform; `hypervisorlaunchtype` of the boot entry Windows started from, which needs
  administrator rights to read, so it is usually inferred) and, on its full screens, shows
  what is off and offers three buttons: Turn on and install (the default), Install without
  turning on, and Cancel setup, which installs and changes nothing and ends with 1602 like
  any cancel. The reading runs on a worker thread from the moment the window opens, so the
  window never waits on it. On Turn on and install, the package's `EnableVirtualization`
  action runs `dsa virtualization fix` as the system, which reads again and turns on only the
  causes approved that read as off: the feature through the DISM API, the launch type set to
  Auto through the BCD WMI provider. Setup then recommends a restart (it ends with 3010 and
  the last screen offers Restart) and never restarts by itself. Its lines go to
  `virtualization-fix.log` in the data folder's `logs`. `EnableVirtualization` is a commit
  action, so a cancelled or failed installation turns nothing on. On Install without turning
  on, DSA installs anyway and DSA Settings offers [Fix and restart] after the first refused
  start.
- An unattended installation (`/quiet`, `/passive`, or `msiexec /quiet`) asks nothing,
  changes none of it and does not fail, unless the command line says
  `DSA_ENABLE_VIRTUALIZATION=1` (or names the causes, such as
  `DSA_ENABLE_VIRTUALIZATION=hypervisor_launch_off`).
- Uninstalling removes the program, the service, the downloaded images and setup files,
  and keeps each user's Android disk in their profile.

## Why WiX 5

WiX 6 and later ask organisations that earn revenue to pay a maintenance fee and accept a
licence to build with it. WiX 5 is under the Microsoft Reciprocal License only.

## The setup screens

`setup-ui/` is the program behind `setup.exe`'s window: a managed bootstrapper application
for WiX 5's engine, written in C# with WPF. The engine starts it as its own process
(`DsaSetup.exe`) and drives it through `WixToolset.BootstrapperApplicationApi`. It runs on
.NET Framework 4.7.2, which every supported Windows 10 and 11 already has, so setup
installs nothing before it.

It is one small window in the Windows 11 style: a 520 px dialog with Mica behind it (a
solid colour on Windows 10), rounded corners, its own caption bar, and the light or the
dark theme, whichever Windows uses for apps. Every screen shares the same top, the logo,
the product name, the publisher and three chips (the version, the newest Android the
release supports, and x64), and the same footer, with the buttons on the right.

- **Install**: what setup does, the install location with Change, and the licence. Change
  edits both folders, with Browse buttons that open the Windows folder picker. When
  virtualization is off, Install first asks whether to turn it on (see above).
- **Progress**: the percentage, a progress bar and what Windows Installer is doing. Cancel,
  Escape, the caption's close button and Alt+F4 stop the run at any time after Install:
  while the engine plans, it is never told to apply; while it applies, "Stop setup?" holds
  the engine until it is answered, and the window stays open until the engine has stopped.
  A stop that comes after the package has finished is said on the last screen, which does
  not start the window manager. Every button pressed is a line in the setup log, with the
  screen it was on.
- **Installed**: how to follow Android with `dsa status`.
- **Installed already**: Repair or Uninstall, then Repaired or Uninstalled.
- **Did not finish**: Windows Installer's message, if any, and a link to the log file.
- **Restart**: when Windows needs a restart to finish, the last screen says so and offers
  Restart.
- **Help**: `setup.exe /?` lists the command line.
- **.NET Framework 4.8.1 is needed**: the arm64 `setup.exe` on an ARM64 PC without it, before
  anything else (see above). A link opens Microsoft's download page; Close is the only button.

The command line works without the screens: `/quiet` shows nothing and `/passive` shows
only progress; `/install`, `/repair`, `/uninstall` and `/layout [folder]` choose what to
do; `/norestart` never restarts; `/log file` writes a log; `InstallFolder=<folder>
DataFolder=<folder>` choose the folders; and `DSA_ENABLE_VIRTUALIZATION=1` turns on Virtual
Machine Platform and the hypervisor where they read as off, without asking.

The logo (`setup-ui/assets/logo.ico` and `logo.png`) is rendered from the DSA symbol by
`dsa/brand/generate.py`. The window's text, colours and
layout are this project's own.

## Third-party parts and their licences

- WiX 5 (`wix`, the bootstrapper extension, and the engine inside `setup.exe`): Microsoft
  Reciprocal License.
- `WixToolset.BootstrapperApplicationApi` (shipped inside `setup.exe` as
  `WixToolset.BootstrapperApplicationApi.dll` and `mbanative.dll`): Microsoft Reciprocal
  License.
- `Microsoft.NETFramework.ReferenceAssemblies` (used only to build): MIT.

### The licence rule

`generate-licenses.py` writes the licence bundle and fails the build when a shipped
component breaks this rule:

- Rust crates come from `dsa/Cargo.lock` and must carry a licence from `dsa/deny.toml`.
- Every other component (the .NET packages, WiX, gfxstream and its dependencies, the guest
  image and DSA's guest programs) is listed in `dsa/third-party.toml`. A package that a
  shipped `.csproj` or the agent's `build.gradle.kts` references but that file does not
  list fails the check.
- A component linked into a DSA program must carry a permissive licence from the allow list
  there. A file-level reciprocal licence (MS-RL) is allowed only for a component shipped
  unmodified. A GPL licence is allowed only for a separate program whose corresponding
  source ships beside it: the guest kernel, which runs in its own virtual machine and is
  never linked with DSA code. Every release that ships it (the installer and each Android
  image) carries `kernel-source.tar.gz`, made by `dsa/kernel/source-bundle.sh`, and
  `licenses\kernel-source-offer.txt` says where that asset is.

The bundle also has `third-party-components.txt`, which lists those components with their
licences and sources. The settings app's About page opens the bundle's folder.
