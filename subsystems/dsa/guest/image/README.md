# guest/image

Makes the Android image DSA boots, without building AOSP: it takes the build inputs
Google CI publishes for the Cuttlefish x86_64 device, or for the 64-bit only arm64 one
(`aosp_cf_arm64_only_phone`) for ARM64 Windows hosts, changes them for DSA and re-signs
them with the project's keys. `make-image.py --arch arm64` makes the arm64 image; the
default is x86_64. The arm64 guest runs no 32-bit ARM code, because the target has none.

| File | What it is |
|---|---|
| `inputs.json` | The pinned inputs: per Android version, the CI build number and the SHA-256 of its `target_files`, `otatools` and `dexpreopt_tools`, and the URL and SHA-256 of `services.jar`'s ART profile at the build's own frameworks/base commit |
| `fetch.sh` | Downloads one version's inputs for one architecture (`x86_64` by default, or `arm64`) into `.scratch/aosp-inputs/<build>-<arch>/` and checks them |
| `make-keys.sh` | Makes a set of signing keys (CI makes a throwaway set each run) |
| `pack-keys.sh`, `unpack-keys.sh` | Split the key set into repository secrets and put it back |
| `make-image.py` | Changes, re-signs and lays out the image |
| `check-image.py` | Checks a made image |
| `pack-pieces.py` | Makes the file of bundles and the index that the system disk is to be published as when it comes in pieces. No release has them yet: the Image test makes them, has `dsa-release` make the disk from them again and compares the two |
| `fstab.dsa` | What the mount table is made from: `make-image.py` makes `fstab.dsa_hosted` of it (the logical partitions with `dax=always` and without dm-verity, and `/data` as the kernel's `hosted_data`). The image does not carry this file |
| `dsa-power-off.rc` | Has the kernel shut Android down, /data unmounted, when the host asks it to end |
| `dsa-console.rc` | Quiets the kernel's console once boot completes, so it carries only the kernel's early boot and a panic |
| `unavailable-features.xml` | Hardware features the guest lacks, withdrawn from the system |
| `unused-apps.xml` | The receivers and services of Android's advertising apps (on-device personalization, federated compute), turned off so no boot starts them |
| `dsa-wifi.xml` | Declares the Wi-Fi HAL in an image whose Wi-Fi follows the host's, which leaves the HAL itself out |
| `pc-feature.xml` | The PC feature, read only when the boot names the `pc` vendor SKU (the device identity says PC) |
| `dsa-channeld.rc` | The service that runs the control channel daemon, and the trigger that drops the guest's caches when it asks |
| `dsa-keymint-key.rc` | Makes the tmpfs folder for KeyMint's root key and starts the daemon's mode that fetches it from the host, on init |
| `dsa-cacerts.rc` | Binds tmpfs copies of Android's system certificate folders over the originals before the zygote starts, so the daemon can add the root certificates the host added beside Android's |
| `dsa-data-disk.rc` | Makes `/data`'s disk ready before `/data` is mounted (the template of a new one, the inode tables of a clean one, the journal of one that was not unmounted), beside the rest of the start |
| `dsa-watchlist.rc` | Puts the hashes of the image's own apps where Android's network watchlist service looks for them, in place of any older ones, so it does not read every app |
| `dsa-memory.rc` | Tunes the kernel's memory settings, keeps the base device's zram off, and hands the kernel's drivers the memory the host shares |
| `dsa-display.rc` | Starts SurfaceFlinger, and so every app, at the density the boot names (the user's main monitor's) |
| `dsa-channel-manifest.xml` | The vendor manifest entry declaring the daemon's binder service |
| `dsa-trace.rc` | Turns on main thread timing in every app when the input trace is on, and marks the steps of a start for a kernel program made to be tested |
| `dsa-arm-translation.rc`, `arm-translation-on.prop`, `arm-translation-off.prop` | Use an ARM translation package (the one the user installed, or the image's default one), only on a boot the host marks (`../arm-translation/README.md`) |
| `dsa-gapps.rc`, `gapps-on.prop`, `gapps-microg.prop`, `gapps-off.prop` | Lay the Google apps the user installed (`dsa gapps install`), or microG (`dsa stores install microg`), over the app and configuration folders of `/product` and `/system_ext`, only on a boot the host marks |
| `dsa-app-memory.rc`, `app-compile.sh` | Take, as the shell, an app an earlier version compiled with `speed` back to `speed-profile`, once, when the agent asks (`sepolicy/app-memory.cil`) |
| `dsa-processors.rc` | Gives the processes behind the app in front a twentieth of its share of the processors, where both want the same one |
| `sepolicy/` | Policy added to the image: the host's GPU for system_server and gpuservice, the control daemon's domain and binder service, the memory controls (`memory.cil`), the audio module's socket to the host (`audio.cil`), and what the agent needs to force Doze (`agent.cil`) |

```
subsystems/dsa/guest/image/fetch.sh 17
subsystems/dsa/guest/image/make-keys.sh .scratch/image-keys
ANDROID_NDK_HOME=/path/to/ndk subsystems/dsa/guest/channeld/build-android.sh .scratch/channeld
subsystems/dsa/guest/hwcomposer/build.sh .scratch .scratch/build-hwcomposer
subsystems/dsa/guest/audio/build.sh .scratch .scratch/build-audio
(cd subsystems/dsa/guest/agent && ./kotlin do assembleRelease)
uv run subsystems/dsa/guest/image/make-image.py --major 17 --keys .scratch/image-keys --channeld .scratch/channeld/dsa-channeld \
    --hwcomposer .scratch/build-hwcomposer/dsa-hwcomposer --audio .scratch/build-audio/dsa-audio \
    --framework .scratch/framework \
    --agent subsystems/dsa/guest/agent/build/outputs/apk/release/dsa-agent-release-unsigned.apk
uv run subsystems/dsa/guest/image/check-image.py subsystems/dsa/target/image/17.0.0-16373615 .scratch/image-keys
```

It needs `gdisk` and `qemu-utils` (Debian and Ubuntu package names), Java and OpenSSL, and
aapt2 from the Android SDK's build-tools for the system screen overlays.

## What changes

- The launcher, SystemUI and the keyboard app are removed: the desktop is the shell, and
  text input goes through the host's input method.
- Apps a desktop has no use for are removed too (`UNNEEDED_APPS` in `make-image.py`, each
  with its reason): telephony apps without a modem, screen savers and wallpaper pickers, the
  launcher's search widget, Bluetooth MIDI, the old AOSP Calendar, Gallery and Music apps
  (no longer maintained upstream), and developer and demo apps. No calendar is shipped; the
  user installs their own. Each is a leaf that
  nothing else needs; WebView, the providers, PackageInstaller, PermissionController,
  DocumentsUI and the other apps that apps call stay. `make-image.py` prints each file it
  removes.
- With `--default-apps`, the image carries DSA's default apps (`apps/`): a clock, a
  gallery, a camera, a music player, a calculator, a recorder and the file manager, each built
  from a pinned LineageOS or AOSP source with DSA's design and under the package name of the
  AOSP app it replaces. The AOSP clock, camera and calculator leave the image, and DocumentsUI
  is replaced in place. `check-image.py` refuses an image without them.
- The guest keeps its memory small, so the host gets back what it does not use. It has no
  swap: its memory is the host's own, which the host compresses and pages out itself. lmkd
  decides from memory pressure. ART keeps less free heap
  (`MEMORY_PROPS` in `make-image.py`), and the zygote does not preload the classes of the
  features a desktop guest has no device for (`PRELOAD_DROPPED_PREFIXES`).
- The oemlock, UWB, Bluetooth and Thread HAL APEXes are removed. Their devices
  (Cuttlefish's virtio consoles, radios) do not exist in DSA, they abort in a loop, and
  system_server waits for the oemlock HAL forever. Bluetooth comes back as a host HAL.
- The VNDK APEXes (`com.android.vndk.v31` to `v34`) are removed. They hold the libraries of older
  Androids for a `/vendor` made for one of them, and the image's own `/vendor` names none.
  `check-image.py` refuses an image with a partition that does.
- init does not run Android 17's `init_dev_config`, a program with which a device says before apexd's first
  start which APEXes it takes. The base device's only turns off an APEX made to show that, and init waited
  65 ms for it. The kernel command line turns the APEX off instead. A program that sets anything else is run.
- `unavailable-features.xml` withdraws the Bluetooth features, so system_server does not
  start a Bluetooth stack that has no controller to talk to, and the UWB feature, so nothing
  waits for its removed HAL. It withdraws AiSeal too (`android.software.aiseal`): AiSeal runs
  AI apps that handle personal data in a protected VM, which the guest does not have, and its
  service in system_server looked for that VM once a second for as long as the guest ran,
  waking an idle guest every second.
- Settings' sound screen loses its media output switcher and its cast volume group. Their
  controllers need the Bluetooth service, which system_server does not start without the
  Bluetooth features: SettingsLib's media manager is then built without its routing half, and
  opening the screen took the Settings process and its window down. `make-image.py` removes
  the two preferences from the compiled `res/xml/sound_settings.xml` in `Settings.apk`
  (`SETTINGS_CONTROLLERS_WITHOUT_BLUETOOTH`), and prints each one it removes. Settings is
  re-signed with every other app. They come back with Bluetooth.
- Settings' accessibility screen loses its hearing devices entry, and two methods in
  `Settings.apk`'s dex files are edited (`SETTINGS_CODE_WITHOUT_BLUETOOTH`): SettingsLib's
  `BluetoothUtils.isAudioSharingSupported` returns false, and
  `AccessibilitySettings.onAttach` no longer hands the fragment manager to the hearing aid
  controller that cannot exist. Both dereferenced the null Bluetooth adapter, and took
  Settings down when Connected devices or Accessibility opened. Each edit keeps the method's
  size, and the dex checksum and signature are written again. `check-image.py` fails an image
  that still has either.
- Settings does not call into the apps the image leaves out. Its Safety & emergency page
  asked EmergencyInfo's content provider for the emergency SOS gesture, and with no such
  provider Settings ended each time the page opened. The Settings overlay turns that entry
  off (`config_show_emergency_gesture_settings`, in `SETTINGS_OVERLAY_BOOLEANS`), and the
  code behind it is edited as well (`SETTINGS_CODE_WITHOUT_REMOVED_APPS`): the gesture reads
  as off without asking the provider. Display's "Brightness level" row started SystemUI's
  brightness dialog by name; that code starts nothing now. `check-image.py` fails an image
  that still shows the entry or still has that code.
- Settings' Display page has no Brightness category ("Brightness level", "Adaptive
  brightness", "HDR brightness"): the host owns the monitor's brightness, and the guest's
  display passes none to it. The category is taken out of the compiled page whole
  (`SETTINGS_PREFERENCES_WITHOUT_BRIGHTNESS`), so no empty "Brightness" title is left, and the
  framework overlay says the device has no adaptive brightness
  (`config_automatic_brightness_available`, in `FRAMEWORK_OVERLAY_BOOLEANS`), which keeps
  Settings' adaptive brightness pages out of search. `check-image.py` fails an image whose
  Display page still has the category, or whose framework overlay still has adaptive
  brightness.
- The system apps users open (`COMPILED_APPS`: Settings, Files, the package installer, the
  share sheet, WebView, the agent and a few more) are compiled to the guest's machine code (x86_64 or arm64) when
  the image is made. The build compiles them with the verify filter only, so they ran
  interpreted and each Settings screen took 100 to 350 ms to open. `make-image.py` runs the build's own `dex2oat` (from
  `dexpreopt_tools.zip`, pinned in `inputs.json`) against the guest's boot image, after the
  dex edits and the signing, and puts each odex and vdex beside its APK: Settings with
  `speed`, the others with `speed-profile` when the APK carries a profile and `speed`
  otherwise. It prints the size each app adds. `check-image.py` fails an image whose compiled
  app is missing, was made for other dex checksums than the APK's, uses another filter, boot
  image or set of shared libraries. The apps whose dex it edits (`EDITED_APPS`: Settings) are
  compiled with `--abort-on-hard-verifier-error`, so an edited method the verifier
  rejects stops the build instead of closing the app when it loads. PermissionController is
  compiled with the other apps of the APEXes, below.
- Every other app with code is compiled with `verify` when the image is made, the filter a
  first boot uses. The published build puts the odex files of these apps in the other slot's
  system partition (`system_b`, from `SYSTEM_OTHER/` in the target files), and a first boot
  copies them to `/data` with a process or more for each, while Android waits: 42 of 164
  seconds on one PC. The image leaves `SYSTEM_OTHER/` and `ro.cp_system_other_odex` out, so
  `system_b` is empty and nothing is copied.
- The apps inside the APEXes are compiled with `verify` too, which a first boot did with 24 runs
  of `dex2oat` while Android waited (38 s on the same PC). An APEX is signed as a whole, so
  their odex files are in `/system/framework/oat/<isa>/`, under the app's path with `@` for `/`,
  where ART looks for them. When an APEX is updated, its apps have other dex or another path, so
  ART leaves these files alone and Android compiles the new apps to `/data`.
- An odex names the shared libraries its app is loaded with, in order, and ART refuses it when
  they differ. `make-image.py` works them out from each app's manifest as PackageManager does
  (`Device`). An app the user updates runs from `/data` with an odex of its own there; the
  image's stays in the image, unused.
- Signing builds the partition images (`IMAGES/system.img` and the rest) before anything is
  compiled, and `add_img_to_target_files -a` keeps an image that is already there. So
  `make-image.py` drops them once it has compiled, builds them again from the compiled
  contents, and then reads each image back (`fsck.erofs --extract`): the build fails when an
  image holds another boot image, odex, vdex, app image or boot class path jar than the target
  files, or one the image removed. Images made before this kept the published boot image and
  odex beside the rebuilt `framework.jar` and `services.jar` (artd reports the boot image's
  `boot-framework.oat` as made for other dex than `framework.jar`), and the compiled system
  apps were not in the image at all. On such an image FLO, an app that Google Play's PairIP
  protects, crashed at its start.
- The apps the published build itself compiled into their own partition (KeyChain,
  SettingsProvider, Telecom and a few more on Android 16) keep their odex, vdex and app image:
  signing leaves an APK's dex as it is. `make-image.py` records them from the published
  target_files (`META/dsa_prebuilt_oat.json`), and compiles any of them whose dex it changes
  again, with the filter, shared libraries and boot image the published build used.
  `check-image.py` fails an image where one of them lost a file, or has one made for another
  dex, another boot image or another filter.
- The host window's title bar is Android's status bar. The agent gives each task status bar
  and caption bar insets as high as the title bar, but stock Android hands a freeform window
  only its caption bar and IME insets, so an app that pads its toolbar by its status bar inset
  drew it under the title bar. Along a task's bottom edge the agent gives nothing: the host
  has no navigation bar, and the 24 dp a gesture navigation phone's navigation bar insets an
  app by would stay an empty band in a window, where the phone shows its gesture handle. An
  app's bottom bar sits on the window's bottom edge, as the app lays it out without a
  navigation bar. `services.jar`'s dex is edited (`SERVICES_CODE`): the window manager's
  `InsetsPolicy` keeps the system bars of a floating window (`systemBars()`), not only its
  caption bar. The jar's stored dex files stay aligned, and the jar is compiled again with the
  published build's filter, class loader context, app image and profile (`services/art-profile`
  and `art-profile-extra` at the build's own frameworks/base commit, pinned in `inputs.json`).
  The framework overlay below also sets Android's status bar height resources
  (`status_bar_height`, `status_bar_height_default` and the rest) to the title bar's height at
  each scale's density, for the apps that read those instead of their insets, and the
  navigation bar height resources (`navigation_bar_height`, `navigation_bar_frame_height` and
  their landscape values) to 0, as the task's navigation bar inset is, also where Android
  gives them 56 dp from a smallest width of 900 dp, so an app that pads by them keeps no band
  along the window's bottom edge either. The navigation mode is gestural, and as AOSP's
  gesture navigation overlay does, the overlay sets `config_navBarDefaultTransparent` on and
  `config_navBarNeedsScrim` off, so should a navigation bar inset reach an app anyway, no
  black or grey strip or contrast scrim shows there. `check-image.py` fails an image without
  the edit, with `services.jar`'s dex unaligned, with status bar heights that are not the
  title bar's, or with navigation bar heights that are not 0.
- A static overlay (`/vendor/overlay/DsaFrameworkOverlay.apk`) sets the framework's tap
  timeout to 0. A view inside anything that scrolls, which includes every list row, waits that
  long before it shows that it is pressed, in case the touch becomes a scroll, so a mouse
  click's ripple started 100 ms late. A touch that becomes a scroll now shows the row pressed
  until it moves past the touch slop. `make-image.py` builds the overlay with aapt2 from the
  Android SDK (`--aapt2`, or found under `ANDROID_HOME`) against the image's own framework.
  The overlay also turns off the fade of the screen as it goes off
  (`config_displayColorFadeDisabled`): Android keeps a picture of the whole guest display for it,
  65 MiB at 4097 by 4097 pixels, and no host shows that display.
  For the same reason the Framework build's window manager takes no picture of home then
  (`../framework/patches`, frameworks/base 0043), which it did for a user with a screen lock.
  This overlay and the build's own two static overlays of the framework are not in the image as
  overlays: `fold_overlays.py` writes what they say into `framework-res.apk`. The zygote starts
  `idmap2` and waits for it at every start of Android as long as there is one static overlay of the
  framework, and every process maps each of them. `make-image.py` reads the result again and stops
  unless every resource has the value it had with the overlays, and `check-image.py` rejects an image
  with one left. The overlays that need a property, for Google Play and for the computer's SIM, stay
  overlays, so `idmap2` still runs for whoever has turned one of those on.
- A second static overlay (`/vendor/overlay/DsaSettingsOverlay.apk`) replaces Settings'
  toolbar back icon (`settingslib_expressive_icon_back`). SettingsLib draws its 40 dp circle
  16 dp into the 56 dp button, so the circle's centre is 8 dp right of the button's. The
  framework draws the button's hover layer and ripple around the button's centre, and they
  showed 8 dp left of the circle at every density. The replacement keeps the 56 dp and puts
  8 dp on each side of the circle. aapt2 builds it the same way as the framework overlay.
  The overlay names what it replaces in a resource map (`android:resourcesMap`), which makes
  the framework rewrite its layouts' ids and attributes to Settings' own.
- A static overlay of SettingsProvider (`/vendor/overlay/DsaSettingsProviderOverlay.apk`)
  sets `def_bluetooth_on` to false, so a fresh data partition starts with Bluetooth off. AOSP
  starts it on, and the Bluetooth service turns the adapter on at every boot while that
  setting is on, so the Bluetooth app and the guest's Bluetooth HAL ran while no app used
  Bluetooth. The agent turns the adapter on while an app that uses Bluetooth is open, and off
  after it closes. SettingsProvider declares no overlayable sets; the overlay sits above
  Cuttlefish's own SettingsProvider overlay, which leaves `def_bluetooth_on` as it is.
- The screens Android draws itself have one design: Settings, Files (DocumentsUI), the
  permission screens and dialogs (PermissionController), the install dialogs
  (PackageInstaller), the share sheet (IntentResolver), and the framework's dialogs and
  toasts. A large title at the top of a Settings screen folds into the toolbar as the list
  scrolls, and starts folded in a window under 600 dp tall, where it would take a third of
  the height. List rows are grouped in rounded cards (26 dp outer corners, square where two
  rows of a group meet), titles are bold, the accent is blue, light and dark themes follow
  the same rules, and dialogs have 26 dp corners with their buttons side by side along the
  bottom. The text is the image's own Roboto at its bold weight; every drawing is DSA's own.
  - Static overlays in `/vendor/overlay` carry it, enabled at every boot: the framework
    overlay above (colours, dialog and sheet corners, the dialog button bar, the toast, and
    bold dialog, window and toolbar titles), the Settings overlay above (the cards, the large
    titles and the home page's title and search bar), and one each for Files (its Material 3
    look, which it offers devices through an overlayable switch), PermissionController (the
    dialog's bold title), PackageInstaller (bold titles) and the share sheet (its headline).
  - Each overlay is built with aapt2 against the image's own framework-res, and checked
    against the app it overlays before it is built: an overlay that would replace a resource
    the app does not have stops the image. Every overlay's references into the framework are
    checked against that framework-res before any is built: one that names a resource it
    lacks, or a private one other than through `@*android:`, stops the image with all of
    them listed, since aapt2 links an overlay only to the framework's public resources and
    would stop at the first. Files, PermissionController and the share sheet declare
    overlayable sets, and idmap2 maps an overlay of such an app only when its manifest names
    the set (`android:targetName`) and the set lets the vendor partition replace what the
    overlay replaces; otherwise the overlay is listed but never applied. So each of their
    overlays names its set, and an overlay that names none, names another, or replaces a
    resource outside it stops the image. It records the SHA-256 of the two resource tables
    in `assets/dsa-overlay.json`; `check-image.py` fails an image with an overlay missing, or
    one built against another framework-res or another build of its app.
  - What no overlay can reach is edited in the app. SettingsLib's toolbar layouts start the
    large title folded in every window (`app:expanded="false"` in the layout itself), so
    their compiled layouts in `Settings.apk` take the value from the app bar's theme
    (`?attr/expanded`), and the Settings overlay's version of that theme says false below
    600 dp and true from 600 dp up. PermissionController declares `<overlayable>` without its
    list backgrounds, so its compiled backgrounds get the cards' corners.
  - The fold follows the window's height when a screen is created. Settings' home page keeps
    its views when its window is resized, so a window resized across 600 dp keeps its title
    area until the page opens again. Files has no title of its own to enlarge: its layouts
    are not overlayable, so it gets the colours and its rounded Material 3 look only.
- Settings, Files and the permission screens take the space below the last row of a list
  from the navigation bar inset alone (Settings' `Utils.setupEdgeToEdge` and Files'
  `BaseActivity` pad their content by it). A task has none. Android 17's Settings home page
  adds `dashboard_padding_bottom` (16 dp) when its window shows a caption bar
  (`TopLevelSettings.isRunningInFreeformWindow`), padding that stands in for the navigation
  bar inset Android's own desktop windows lack. A DSA task has no navigation bar inset
  either, so the home page keeps that padding unedited, and its last card does not sit on
  the window's bottom edge.
- Every other Settings page gets the home page's 16 dp at the end of what it scrolls, because
  Settings gives it to the home list only and the last card of a page opened from it ended
  on the window's bottom edge. The room is padding inside the list, which does not clip to
  it: rows still scroll to the edge, and only the end of the list stops short of it.
  `make-image.py` sets it in `Settings.apk` itself (`SETTINGS_LIST_END`,
  `SETTINGS_CODE_LIST_END`): in the compiled layout every preference page lists its rows in
  (`preference_recyclerview`), in the layouts of the pages with a list of their own (the app
  lists that are not Compose pages, Running services and a service's page, Trusted
  credentials), and in the two SettingsLib scaffolds that lay out the Compose pages (the app
  lists, an app's page, the special access pages), which read the room where they read the
  bottom inset. Android 16's home list, which has no freeform padding, keeps the layout's
  room too. PermissionController's lists get the same padding. A page with buttons fixed
  below what it scrolls keeps its own margins. Files is not changed.
  PermissionController lives in the permission APEX, which `make-image.py` unpacks with
  otatools' `deapexer`, edits (its cards' corners and its lists' padding) and packs with
  `apexer` before signing, as signing itself packs it, and checks again after signing.
  `check-image.py` fails an image whose Settings lacks any of these edits, or the layouts and
  code they are made to.
- Android 17's APEXes each get an erofs as their payload, whose files are not compressed and have
  pages of their own: `make-image.py` packs them again with otatools. `apexd` mounts such an APEX
  from its file. An ext4, which an APEX has by default, needs a loop device, and the kernel keeps
  its disk and its queue in memory for as long as the APEX is mounted. An APEX that keeps the
  signature it came with stays as it is. `apexer` would compress the files and keep their last bytes beside their inodes; the host has no pages of either, and the
  guest would keep what it reads of them in memory a second time. An image that has such an APEX
  after signing is not made. While Widevine is installed `/vendor/apex` is an overlay, from which
  the kernel mounts no erofs, so `apexd` uses loop devices for that boot. Android 16's `apexd`
  mounts through loop devices only, so its APEXes keep their ext4, and one that is an erofs gets an
  ext4.
- With the input trace on (`androidboot.hardware.dsa_input_trace=1`), `dsa-trace.rc` makes every
  app's main thread log each message it takes 16 ms or more to handle, or starts 16 ms or more
  late.
- With the record of the start on (`androidboot.hardware.dsa_boot_trace=1`), `dsa-trace.rc` runs
  `boot-record.sh` until the first app is on the screen; see
  [Where the time of a start goes](#where-the-time-of-a-start-goes).
- Telephony is there only in a boot the host gives the computer's SIM. The image keeps
  TeleService, MmsService and the messaging app at `/system/etc/dsa/cellular`, where the package
  manager does not look, and `dsa-cellular.rc` lays them over `/system/app` and
  `/system/priv-app` when the host puts `androidboot.dsa.cellular=on` in the bootconfig. The same
  script lays `/vendor/etc/dsa/cellular-features.xml` over the file that withdraws the telephony
  features: it declares a SIM and messages, and still withdraws calls, mobile data, IMS and eSIM.
  The product `build.prop` imports
  `/system/etc/dsa/cellular-${ro.boot.dsa.cellular:-off}-gapps-${ro.boot.dsa.gapps:-off}.prop`,
  which makes the first boot with the SIM an upgrade, and so the first one without it. In any other
  boot there is no phone process, no messaging app and no telephony feature. `check-image.py`
  checks all of it.
- ARM app translation stays off unless the host turns it on. The product `build.prop` ends
  with an import of
  `/system/etc/dsa/arm-translation-${ro.boot.dsa.arm_translation:-off}.prop`: the "off" file
  sets nothing; the "on" file, which the host selects while the user has a translation package
  installed (`dsa arm-translation install`) and on, and the "default" file (the same lines),
  which it selects while they have none and the image has a default package, name the native
  bridge and add `arm64-v8a` after `x86_64` to the ABIs. Then `dsa-arm-translation.rc` mounts
  the package's erofs image (the user's from `arm-translation.img` on the add-on disk, or
  the default one from `/system/etc/dsa/arm-translation/default.img`) at
  `/mnt/dsa-arm-translation` before the zygote starts, and binds its parts onto empty places
  an x86_64 image carries for them: `system/lib64` onto `/system_ext/lib64`, on the linker
  search path where the zygote finds the bridge by name; `system/lib64/arm64` and
  `system/bin/arm64` onto the same paths; `system/bin` onto `/system/bin/dsa-arm-translation`,
  where the binfmt_misc rules start the runners; and `system/etc/ld.config.arm64.txt` and
  `system/lib64/libberberis_exec_region.so` onto the same paths. Berberis opens that library by
  its absolute path, not by name, so without it every ARM app aborts as it starts. Links lead `/system/etc/cpuinfo.arm64.txt` and `/system/etc/berberis` into the
  mount. Nothing is laid over `/system/bin`, `/system/lib64` or `/system/etc`: a service run
  through an overlay is looked up with init's credentials, and bpfloader's start failed that
  way and rebooted Android. It then mounts binfmt_misc and registers the package's handlers.
  `make-image.py` refuses a build that already has files in those places, and `check-image.py`
  checks them. `sepolicy/arm-translation.cil` lets init do so. Only an x86_64 image made with
  `--arm-translation` has the default package and
  its "default" file, so a boot told to use one on any other image stays x86_64 only.
- `make-image.py` makes no image without the patched framework: an image that has the published
  one misses every change in `../framework/patches`, and clicks land beside the host's pointer.
  `--published-framework` makes one all the same. Only a release run with its `framework` input
  off uses it.
- With `--framework` (a folder from the "Framework build" workflow, which
  `.github/scripts/framework/download-framework.sh` downloads), SurfaceFlinger, libhwui
  and libEGL are builds of the image's own source with DSA's recovery from a GPU device loss
  (`../framework/patches`). When the host's GPU resets, SurfaceFlinger and every app's renderer
  drop their GPU context, build a new one once the GPU answers, and draw every window again,
  instead of aborting and restarting the framework. The files must come from the image's own
  build number and architecture; `image.json` lists their SHA-256 under `framework`, and
  `check-image.py` finds them in the image. `libinputflinger` comes from the same build: it puts
  the mouse pointer at the place `dsa-channeld`'s mouse says, so `check-image.py` refuses an image
  with only one of the two. `sepolicy/gpu-reset.cil` lets SurfaceFlinger tell
  the apps of a reset through `debug.dsa.gpu.resets`.
- The same Framework build makes `servicemanager`. The published one wakes every five seconds to
  read how many clients each service has; this one does so only while a service that ends with its
  last client has one. It also has init end `credstore`, the identity HAL and the boot HAL when
  the device rests (the screen has gone off, or a wake in Doze has ended) and nobody holds them,
  and start each again when somebody asks for it; the ClearKey HAL is one more. `mediaserver`,
  `media.swcodec` and `dsa-codec2` run with the
  screen in the same way: they start when the screen goes on. `gatekeeperd` starts when a credential is
  checked, and the system server asks for it as the user is asked to confirm who they are. `cameraserver` and the camera HAL start
  when somebody asks for the camera, and the system server asks for them as it opens an app that may
  use one: an app with the camera permission, or the dialog that asks the user for it. A service that somebody still holds
  as the device rests ends when the holder's process does. The build's `libcamera2ndk` waits for
  `cameraserver` when it does not run. `sepolicy/on-call.cil` lets it. `servicemanager` says in
  the log which of them run on while the device rests, and how many hold each
  (`logcat -d -s servicemanager`).
- The build's `libfs_mgr` looks at the start of `/data`'s partition before init asks vold to put back what an
  update that was cut had changed. Without the marks of such an update there is nothing to put back, and
  init does not run and wait for `vdc`. The init that loads it is the published one, so the build compares the
  library with the published one's symbols.
- The framework's `services.jar` starts Settings for a change of the battery's level only when the
  battery is charged, the one level its receiver does anything for.
- The framework's `services.jar` lets go of `android.ext.services` when the device rests: the
  notification assistant is bound again by the next notification, which is posted without waiting
  for it and adjusted once it is there, and the text classifier by the next request.
- The same Framework build makes DSA's KeyMint, `dsa-keymint`. The KeyMint APEX the published
  build selects wraps every key under a fixed all-zero root key, so a copy of the guest's disk
  gives up every key on it. `dsa-keymint` is the same nonsecure KeyMint, patched to take its
  root key from the host: dsa-channeld fetches it each boot and leaves it on tmpfs as
  `/dev/dsa_keymint/root_key`. New keys are wrapped under the host's key; keys wrapped before
  under the built-in one still open, and Android is asked to upgrade each one, which wraps it
  again under the host's key, so an existing install loses no key. Without a key from the host
  it behaves as the APEX did. When the framework folder has it, `make-image.py` installs it as
  vendor files (`/vendor/bin/hw/dsa-keymint`, the `libssl` it needs, `dsa-keymint.rc`, and the
  VINTF fragments and feature file the APEX carries), labels it as the APEX labelled its binary
  (`hal_keymint_default_exec`, so it runs in the same domain as the same service), and selects
  no KeyMint APEX (`androidboot.vendor.apex.com.android.hardware.keymint=none`). `image.json`
  lists its files' SHA-256 under `framework`, and `check-image.py` checks that they are in the
  image, that it declares every instance the service registers and has every library it needs,
  and that no KeyMint APEX is active beside it. A framework folder from before the KeyMint has
  none of these files, and the image keeps the APEX.
- Google Play stays out of the image. A user who wants it runs `dsa gapps install` (or the
  settings app's Google Play item): the host downloads LiteGapps' Core build for this Android
  and makes an erofs image of its apps, permission lists, system configuration and framework
  files, `gapps.img` on the add-on disk. While one is installed the host puts
  `androidboot.dsa.gapps=on` in the bootconfig. Then `dsa-gapps.rc` mounts the image and lays
  each of its folders (`app`, `priv-app`, `framework`, and `etc`'s
  `permissions`, `sysconfig`, `default-permissions` and `preferred-apps`) over the same folder
  of `/product` and `/system_ext` before the zygote starts, so each app's privileged permission
  list stays in its own partition, where the package manager reads it. A partition's root is
  never laid over: its `bin` holds services, which would fail to start through the overlay.
  The image adds those folders where the build lacks them, so each overlay finds both layers. The product `build.prop` imports
  `/system/etc/dsa/gapps-${ro.boot.dsa.gapps:-off}.prop` just before the ARM translation
  import: the "on" file sets the fingerprint of the oem partition, which the image does not
  have, so the boot is an upgrade and the package manager installs the new system apps for every
  user and grants their default permissions. It also sets `ro.control_privapp_permissions=log`:
  a privileged permission that no `privapp-permissions` list names is then logged and granted,
  where `enforce` stops `system_server` at every boot. The host's image carries a list of every
  permission its privileged apps ask for (`dsa-gapps-privapp-permissions.xml` in each
  partition's `etc/permissions`), so the log should stay empty. `sepolicy/gapps.cil` lets init
  lay the image over.
- microG takes the same place with `androidboot.dsa.gapps=microg`: the same script lays its image
  over, and the "microg" file sets the same properties with a fingerprint of its own. Google's
  geocoder and fused location provider are for `on` alone, so with microG the computer's location
  and the agent's geocoder stay.
- Every app sees the computer's own memory as the device's, from the kernel, which is a program of
  the host. The memory the computer is sold with (`MemoryInfo.advertisedMem`, which Google Play
  uploads) comes from the host in the bootconfig as Android's own `androidboot.ddr_size`.
- Google Play sees a display of at least 480 dpi (xxhdpi). Play delivers the density splits of
  an app that match the density the Play Store reads from the default display's metrics, and a
  monitor is far less dense than a phone (130 dpi at 100%, 262 at 200%), so Play delivered
  hdpi and xhdpi splits only and an image an app ships at a higher density alone never arrived.
  The framework build's `services.jar` reports 480 dpi in `getDisplayInfo` to the Play Store and
  Play services only (by their app ids). The display, the density every app draws at (Play
  included) and what every other app reads stay as they are. An app installed before this keeps
  the splits it has until it is installed again; whether a Play update replaces them is not
  checked yet.
- The add-on images a user installs (the Google apps, an ARM translation package, Widevine) are on the
  user's add-on disk, which the host builds, one per user, and gives Android read only.
  Its one partition, `dsa_addons`, is an erofs file system holding each image as a plain,
  uncompressed file (`gapps.img`, `arm-translation.img`, `widevine.img`). While the host attaches it, it puts
  `androidboot.dsa.addon_disk=on` in the bootconfig, and `dsa-addons.rc` mounts the partition
  at `/mnt/dsa-addons` at `post-fs`, before the scripts above mount the images from it with
  `directio`. The images used to be in the encrypted `/data`, where ext4 gives an encrypted file
  no direct I/O and every page read from an image was cached twice; on the add-on disk erofs
  reads each one directly. For one boot after an update from a DSA that kept an image in
  `/data` (`/data/vendor/dsa/gapps/system.img`, `/data/vendor/dsa/arm-translation/system.img`),
  the host says `androidboot.dsa.gapps_image=data` or `androidboot.dsa.arm_translation_image=data`
  and the scripts mount that copy; meanwhile the host reads it through dsa-channeld, puts it on
  the add-on disk, and has dsa-channeld delete it, so the next boot mounts it from the disk.
  `sepolicy/addons.cil` lets init mount the disk, and `check-image.py` checks the scripts.
- Widevine, for a user who installs it (`dsa drm widevine install`): the host takes Google's
  `com.google.android.widevine` APEX, unchanged, out of Google's emulator system image of this
  Android version and architecture, and puts it on the add-on disk as `widevine.img`, an erofs
  image whose one file is the APEX. DSA ships none of it. While it is there the host puts
  `androidboot.dsa.widevine=on` in the bootconfig, and the actions of `dsa-widevine-early.rc`
  mount the image and lay it over `/vendor/apex` at `early-init`, right before
  `apexd-bootstrap`, which activates it as a vendor APEX and checks its signature against
  Google's key. On Android 17 that run activates every pre-installed APEX and `apexd` at
  `post-fs-data` only takes over its mounts, so an APEX laid over later is listed but never
  activated. Only the system's `init.rc` runs before it, so `make-image.py` splices the actions
  into `init.rc`'s `early-init` there. The image always labels the module's service
  (`android.hardware.drm.IDrmFactory/widevine`) in `vendor_service_contexts`. After the user
  removes it the host says `androidboot.dsa.widevine=off`, and `dsa-widevine.rc` removes the
  device certificates the module kept in `/data/vendor/mediadrm`. `sepolicy/widevine.cil` lets init mount and lay the image over;
  where the vendor policy does not declare the module's own types (`hal_drm_widevine`,
  `mediadrm_vendor_data_file`), `sepolicy/widevine-hal.cil` declares them, so the image carries
  the policy before anything is installed. `check-image.py` checks both.
- Cuttlefish's `seriallogging.rc` is removed. Its logger writes to a virtio console DSA
  does not have, and init would restart it every five seconds for as long as the guest runs.
- Nothing loads kernel modules: `kcmdlinemodprobe.rc` is removed, and Cuttlefish's
  `init.cutf_cvm.rc` keeps everything but its module loads. The guest's kernel has everything built
  in and takes none, and init waited for each of them at every start.
- Nine more programs of the published build are left out, because each ran from boot to the
  end and nothing in the guest or on the host uses it: `pmgd` and the motion context HAL (Android
  17 only), the authgraph and secretkeeper HAL APEXes, `rpmb_dev.test.system`,
  `tombstone_transmit`, `socket_vsock_proxy`, `suspend_blocker` and the audio parameter parser
  example. `EXAMPLE_FILES` in
  `make-image.py` says why for each and which release has it, and a build that lacks one it
  should have stops the image. `suspend_blocker` kept the guest from suspending;
  `dsa-stay-awake.rc` now holds a kernel wake lock for that, which needs no program. audioserver
  waited for the audio parser, which gave it nothing DSA's sound uses, so the property that makes
  it wait (`ro.audio.ihaladaptervendorextension_enabled`) is dropped with it.
- `sepolicy/memory.cil` lets the audio HAL and the software codecs share memory through
  memfds. Refused, each falls back to an ashmem device the kernel does not have, and audio
  policy never starts. It also lets the media services' memfds reach apps and each other: an audio
  track's control block (audioserver's), a media extractor's and the media player service's
  buffers, and the camera service's queues. An app runs at an MLS level of its own, so those
  types are `mlstrustedobject`, as `system_server_tmpfs` is in the platform's policy; without
  that, binder refused every reply that carried one, and no app played a sound while SELinux
  was enforcing. `check-image.py` checks each of those rules
  (`make-image.py`'s `MEMFD_SHARING`), and the image workflow's boot check plays sound in an
  ordinary app with SELinux enforcing (`subsystems/dsa/guest/media-probe/`, run by
  `subsystems/dsa/host/platform/linux/tests/media.rs`).
- `wifi.rc` no longer sets up its kernel trace instance when boot completes. The guest has no
  Wi-Fi device to trace, and those tracefs writes held up lmkd's own tracepoint
  setup past its two second watchdog, which then killed the app the user just opened.
- The build becomes a user build (`ro.debuggable=0`). adbd is in it but stopped, and starts
  only while the user's developer mode is on (`dsa settings set developer-mode on`, or the
  settings app). dsa-channeld then sets `vendor.dsa.adb`, and `dsa-channeld.rc` starts or stops
  adbd to match. The agent sets Android's own adb setting (`adb_enabled`) to the same, so the
  framework agrees. The published build's `set_adb`, which turned that setting on at every boot
  and so had the framework start adbd with developer mode off, is taken out. adbd listens on a socket
  inside Android alone (`localabstract:dsa-adb`), never on TCP, and authenticates every client (`ro.adb.secure=1`): a user build's adbd ignores 0 on a verified, locked boot. The
  guest has no SystemUI to show the approval prompt, so the host passes the user's adb public key
  (`adbkey.pub` in their `.android` folder) in each boot's bootconfig, and `dsa-adb.rc` has init
  write it into `/data/misc/adb/dsa_adb_keys` at each boot, before anything can start adbd.
  `/adb_keys`, which adbd reads first, is a link to that file. adb makes the key the first time
  it runs, which may be later, so the host sends the key again before each connection it lets
  through to adbd: dsa-channeld leaves it in `/dev/dsa_adb` and init copies it into that file. The framework's own list
  (`/data/misc/adb/adb_keys`) is left to the framework, which drops keys that were not used for a
  week.
  dsa-channeld ties that socket to the host's `127.0.0.1:58526` (the `adb-port` setting), so
  `adb connect 127.0.0.1:58526` reaches it. `sepolicy/channeld.cil` lets it alone connect there.
- The control channel daemon (`/vendor/bin/dsa-channeld`) is added and runs in its own
  SELinux domain, the only one that may read `/proc/bootconfig`, where the host puts the
  boot's secret. It connects to the host, and tells the host when Android has finished booting
  (`vendor.dsa.boot_completed`, which init sets before its other work for a finished boot) and whether the agent is connected. The host
  calls Android active only then.
- The daemon registers the binder service `io.github.thisisthepy.dsa.channel.IChannel/default`,
  which the agent and the hwcomposer call. `dsa-channel-manifest.xml` declares it in the
  vendor manifest, because servicemanager refuses a stable service no manifest declares.
  `vendor_service_contexts` labels it, and the policy lets only the daemon register it and
  only `system_app`, `platform_app` and the hwcomposer find it, call it and be called back.
- DSA's composer HAL (`/vendor/bin/hw/dsa-hwcomposer`, from `subsystems/dsa/guest/hwcomposer/`)
  replaces Cuttlefish's two composer APEXes when `--hwcomposer` names it. It sends the host
  each task's frames rather than one picture of the whole display. The kernel command line
  sets its display (`androidboot.dsa.display_width`, `_height`, `_dpi`) and drops the
  settings only Cuttlefish's composer read.
- Every app starts at the density of the user's main monitor (130 dpi at a scale of 100%,
  196 at 150%). The image's kernel command line names 130 (`androidboot.dsa.display_dpi` for the
  hwcomposer, `androidboot.lcd_density` for SurfaceFlinger), and the host replaces both at each
  boot. `dsa-display.rc` sets `ro.sf.lcd_density` from it, and no `build.prop` sets that
  property, since a `build.prop` value would come first and hold every boot at 130. An app
  that started at another density than its window's monitor would be relaunched as soon as
  the window asked for the right one.
- DSA's primary audio module (`/vendor/bin/hw/dsa-audio`, from `subsystems/dsa/guest/audio/`) is added when
  `--audio` names it. It serves `IModule/default` in the audio HAL's domain and sends the
  guest's sound to the host, which plays it on the user's default output device. The primary
  module leaves `audio_policy_configuration.xml`, so the image's own audio service no longer
  makes one that plays nowhere, and keeps the remote submix and Bluetooth modules.
  `sepolicy/audio.cil` lets the audio HAL reach the host's audio port.
- The agent (`subsystems/dsa/guest/agent/`) is added as a privileged app in
  `/system_ext/priv-app/DsaAgent/`, with its privileged permission list, and is signed with
  the platform key. It tells the host about each app task, so each gets its own window.
  `sysconfig-dsa-agent.xml` goes with it to `/system_ext/etc/sysconfig/`: Android's backup
  manager uses a backup transport only when a sysconfig file lists it, and the agent's keeps
  app data in the host's backup folder once the user turns backup on (it is off until then).
- KeyMint's root key comes from the host, which keeps it sealed by the computer's TPM (the
  Secure Enclave on a Mac), and by the user's credential store only where there is none, so a
  copy of the guest's disk opens none of Android's keys. `dsa-keymint-key.rc` makes the
  tmpfs folder `/dev/dsa_keymint` (mode 0700, owned by `nobody`, KeyMint's user) on init and
  starts `dsa-channeld --keymint-key` (`dsa-channeld.rc`), a oneshot that runs as `nobody` in
  its own domain. It asks the host by `/dev/host-keymint`, past the control channel's handshake,
  and writes `root_key` there: `key <hex>`, or `none <reason>` when the host has none or cannot
  be reached within 25 seconds. The key never reaches the user's disk. `channeld.cil` labels the
  folder `dsa_keymint_key_file`, which only that domain writes and only KeyMint
  (`hal_keymint_server`) reads; `check-image.py` refuses an image that lets any other domain
  read it.
- The root certificates a user or administrator added to the host (an internet filter's or a
  company proxy's) become system certificates, beside Android's own. Android reads its system
  certificates from `/apex/com.android.conscrypt/cacerts` and `/system/etc/security/cacerts`,
  which are read only. `make-image.py` has `init.rc` make the tmpfs folder `/dev/dsa_cacerts` at
  post-fs-data, as soon as the APEXes are in place, and start `dsa-channeld --cacerts-setup`, which
  copies both folders into it while init goes on. At dsa-before-zygote, right before the zygote
  starts, `dsa-cacerts.rc` has init wait for the copy to be done and binds each over the original, so every app's mount namespace has them.
  The daemon then writes each root the host sends there, named as Android names its own
  (`<subject hash>.<n>`), and takes away those the host no longer names, or all of them when
  the user turns the setting off. It lists what it added in `/dev/dsa_cacerts/host-added`, so
  Android's own files are never touched. Being one tmpfs, a change shows in every app at once,
  and the agent then has the running apps forget the trust anchors they looked up.
  `cacerts.cil` labels the folder `dsa_cacerts_file`, which only the daemon writes and every
  domain reads; `check-image.py` refuses an image that lets any other domain write it.
- Every image has a fingerprint of its own, so Android takes the first start of each for an upgrade: it
  threw away what it had parsed of the installed apps and parsed them all again. `make-image.py` writes
  one hash of all its parser depends on beside the apps' own files (`/system/etc/dsa/package-parser`:
  the framework, its resources, the features, permissions and flags), and the patched framework keeps
  the results of the installed apps in `/data/system/package_cache/dsa-apps-<hash>` until that hash
  changes. The image's own apps are parsed again in every image, as before. `check-image.py` refuses
  an image whose hash is not of its own files.
- Android's network watchlist service reports the SHA-256 of every app's APK once a day, and at once
  on a new `/data`, and reads each app whole for it: some 500 MiB of the system's disk. The image
  turns on the service's own cache (`config_watchlistUseFileHashesCache`) and fills it. Android 16
  and 17 have the same one: `/data/system/file_hash_cache`, with `<path>,<ctime in seconds>,<SHA-256
  in hex>` a line. Android believes a line as long as the file's ctime is that one, and the files of
  every image have the same times, so a line of another image's file would be believed too. So:
  - `make-image.py` makes the table `/system/etc/dsa/apk-hashes` (hash, size and path) of the very
    files it builds the partitions from, after they are signed, and of the apps in the APEXes. It
    compares the built partitions with it, and `check-image.py` refuses a table that is not of the
    image's own files and APEXes.
  - The cache is in the tmpfs folder `/dev/dsa_apk_hashes`, so none outlives a boot.
    `dsa-watchlist.rc` first removes whatever is at Android's path, then links it there, and
    `dsa-channeld --apk-hashes` writes it from the table. The zygote does not wait for it. init waits
    in the stage that loads the network's BPF programs, which `system_server` waits for before it
    runs any code, so the cache is whole by then.
  - An app gets a line only if the file at its path is the image's: nothing is laid over it (the
    Google apps, telephony), its APEX is the one the image shipped and not an update, and its size is
    the table's. Android reads the others itself, and every app the user installed, as before.
  `apk-hashes.cil` labels the folder `dsa_apk_hashes_file` (system's, mode 0700, the file 0600), which
  only the daemon and `system_server` reach.
- The published kernel modules are dropped. They belong to Google's kernel; DSA boots its
  own kernel with the drivers built in.
- `fstab.dsa_hosted`, made from `fstab.dsa`, replaces the mount table. Every partition is found by its name
  (`/dev/block/by-name/...`), never by a kernel disk name such as `/dev/block/sda`. A
  disk's kernel name follows the order the kernel finds the disks in, which changes with
  another disk. The kernel command line names the system disk by the GUID written
  into its GPT (`blkdevparts=<disk GUID>:...`), and DSA's kernel reads that GUID from each
  disk, so the system disk's partition names land on it whichever kernel name it gets. The
  data disk's partitions get their names from its own GPT. `check-image.py` fails an image
  whose command line, mount tables or init scripts name a disk as `sda`.
- Android's log (`logcat`) stays in logd's memory and is never written to a file or to the
  kernel's console. The control daemon reads it only while the host asks (`dsa logcat`, the
  settings app's log view, `dsa logs collect`) and sends it by a device of its own, `/dev/host-log`.
  Cuttlefish's logger, which writes to a virtio console DSA does not have, is removed.
  logd also keeps the kernel's log (`ro.logd.kernel`), and once boot completes the kernel's
  console prints only emergencies (`dsa-console.rc`), because each byte written to it
  takes time from vsync and input. The console keeps the kernel's early boot and a panic, which the host keeps as the kernel's console log.
- The image reports DSA's device identity instead of Cuttlefish's, in every partition's
  `build.prop` and in the generic ramdisk's: manufacturer `thisisthepy`, brand `DSA`, model
  `Desktop Subsystem for Android`, device and product name `dsa_x86_64` (`dsa_arm64` in an
  arm64 image), `ro.build.characteristics=tablet`, and `user` in every fingerprint. The
  product `build.prop` ends with `import` lines that take these properties, and the chip's
  (`ro.soc.*`), from `/second_stage_resources/system/etc/ramdisk/build.prop`. At every boot
  the host appends a small cpio archive with that file to the boot's initrd, holding the
  computer's manufacturer, brand, model, model name and chip, and what the user changed in
  the settings; first stage init keeps it for the second stage, and init reads it before the
  property service locks `ro.*`. `image.json` names the build's release, ID, incremental
  version and tags under `identity`, and its `arch`, so the host can compose a fingerprint.
- Every APK, APEX and verified boot image is re-signed. The published build is signed with
  AOSP's test keys, whose private halves are public.

## One processor per image

An image is put together from several builds: the published one, the Framework build, the
default apps and DSA's guest programs. Before it makes the disks, `make-image.py` looks at every
app, program and library of every partition and inside every APEX, and stops when one is for
another processor than the image's. An app may carry libraries for other processors beside the
image's own, but not in place of them. The reason: nothing boots the arm64 image in CI, and
1.1.1's arm64 image of Android 17 shipped an x86_64 Bluetooth app that kept Android from
starting.

## Tracing a click

The input trace follows one click from the host window to the screen. Each process on the
path writes `input-trace stage=...` lines:

| Stage | Where | Placed at |
|---|---|---|
| `app.pointer` | the app window host, when Windows hands it the press or release, or when `dsa tap` says a press is coming (`source=dsa-tap`) | `host=` |
| `agent.inject` | the agent, when the framework has taken the event | guest `mono=` |
| `app.frame` | the agent, from the app's `gfxinfo framestats`: main thread `late`, `input`, `animation`, `traversal`, `record`; render thread `sync`, `issue`, `swap`, `dequeue`, `gpu` | its intended vsync |
| `sf.frame` | the agent, from `dumpsys SurfaceFlinger --latency` of each of the app's layers: `desired`, `ready`, `actual` | `actual`, when SurfaceFlinger presented it |
| `hwc.frame` | the hwcomposer, when it has composed and posted the task's frame | guest `mono=` |
| `wm.frame` | the window manager, when the window host has copied the frame out | `host=` |
| `app.present` | the window host, after its `Present` | `host=` |
| `app.visible_change` | the window host, for the first frame after a press that changed enough of the 64-pixel square around the press point by enough to be seen (`changed=` is the share of its pixels), compared with what the square showed when the press came | `host=` |
| `app.shown` | the window host, from the swap chain's frame statistics: the vertical blank the present was shown at | `vblank=` |
| `clock` | the service, once a second: the guest's clock against the host's | |

Host lines carry `host=`, milliseconds on the performance counter, which every host process
shares. Guest lines carry `mono=`, the guest's `CLOCK_MONOTONIC`. The service pairs the two:
it sends the guest's control daemon its send time, the daemon answers at once with its own
clock, and the `clock` line gives the round trip and the guest's offset from the trip's
midpoint.

To take a trace:

1. Turn the host's side on: run `dsa settings set input-trace on` as an administrator (or
   set `DSA_INPUT_TRACE=1` for the processes in the user's session). The setting is the
   computer's; `dsa settings set input-trace off` turns it off again. The per-stage resize
   trace is the same kind of setting, `resize-trace`. Earlier releases used empty
   `input-trace` and `resize-trace` files instead; the service turns any it finds into the
   settings and removes them.
2. Turn the guest's side on: add `androidboot.hardware.dsa_input_trace=1` to `kernel_cmdline`
   in the service's configuration. The service probes the clocks only for a guest that boots
   with it.
3. Restart DSA (the service and the user's processes), so every process reads the setting.
4. Click in an app window, with a second or more between clicks.
5. Lay the clicks out on the host clock:

   ```
   uv run scripts/input-trace.py
   ```

   With no arguments it reads `%LOCALAPPDATA%\DSA\logs\*.log` and the machine's
   `%ProgramData%\DSA\logs\*.log`, or the `logs` folder of the data folder chosen at install
   (the service's log, with the `clock` lines), and Android's log, with the guest's stages,
   through `dsa logcat -d -b all`. Android keeps its log in memory, so run it soon after the
   clicks. Files or folders given as arguments are read instead, such as the output of
   `dsa logcat -d -b all` saved to a file.
   For each press and release it prints the stages that follow on the same task or app,
   until the next press or release, with the time since the press and the gap to the stage
   before. Then, for each press, the time to the first app frame, to the first visible
   change around the press point, and to the next screen.

To click without moving the mouse, `dsa tap <package> <x> <y>` presses at a point of the app's
task through the local API, and `measure.ps1 -Part click` in `subsystems/dsa/host/platform/windows/tools`
does the clicks and step 5 itself.

Whether the trace is on or not, each task window logs when it presented its first frame and
when that frame was shown; `dsa launch <package> --wait-first-frame` prints both, from the
launch request.

Turn the trace off again with `dsa settings set input-trace off` and by removing the kernel
command line setting. While on,
it writes a line per stage and the agent reads the app's frame timings after each release.

## Where the time of a start goes

Android can write a record of its own start: for each stage from the kernel to the first app, what
every process ran, and for each step of the zygote and of system_server, how long it ran its own
code, how long the kernel, and how long it waited. It is off, and no build is needed to turn it
on, because the framework and the image carry it already.

1. Add `androidboot.hardware.dsa_boot_trace=1` to `kernel_cmdline` in the service's configuration.
2. Restart DSA and open an app. The record ends when the app is on the screen.
3. Lay it out, soon after, because Android keeps its log in memory:

   ```
   uv run scripts/boot-record.py
   ```

   `dsa logcat -d -b all > start.txt` saves the log, and `boot-record.py start.txt` reads it later.

Android's heaps are not collected in the background while it starts. With
`androidboot.hardware.dsa_start_collects=1` in `kernel_cmdline` they are, to compare the two in one
image.

Processes are counted in steps of 10 ms, and so is the kernel's part of a step. The record itself
costs a little of one processor at the end of each stage, when it reads what every process has
run. A framework without DSA's patches writes no steps, only the stages.

## What comes out

In `subsystems/dsa/target/image/<version>/`:

- `system.vhdx`: the read-only system disk (dynamic). It holds `super` with Android and
  its verified boot data, shared by every user.
- `initrd.img`: the vendor ramdisk followed by the generic one. Of the vendor ramdisk only what a
  normal start reads is there: its recovery, 15 of the 18 MB, is never started.
- `apps.zip`: the image's apps, each with its name in every language and its icon as a PNG of
  256 pixels (`app_list.py`). Android says what its apps are only once it runs, and the first
  of them have started by then, so the host makes their programs from this list. The icons are
  drawn from the apps' own drawables with resvg, which the brand icons are drawn with too. An
  icon that takes a colour from the theme, or anything else only Android can give, is not in the
  list, and the image's log names the app.
- `image.json`: the version, the architecture (`arch`), the source build, the kernel command
  line, and the files' SHA-256. An arm64 image's version ends in `-arm64`, so both images of
  one build are published side by side. The host is the guest's bootloader: it verifies the
  image with DSA's AVB public key before every boot, removes the command line's verified boot
  words, and passes `androidboot.verifiedbootstate`, `androidboot.vbmeta.device_state` and the
  vbmeta digest in the boot's bootconfig. It also says where the disks are, which mount table
  the boot uses and what the console is, so the command line in `image.json` names none of these.
- `image.json.sig`: image.json's signature by the verified boot key (PKCS #1 v1.5, SHA-256),
  made by `sign-image.sh`. The host checks it before every boot, so the kernel, initrd and
  system disk hashes image.json records are as trusted as the vbmeta images. Whatever changes
  image.json afterwards (`dsa-release direct-mapped`) runs `sign-image.sh` again.
- `signed-target_files.zip`: the signed build inputs, kept to make later images and update
  packages from. It is not part of the image and is never published.

## Moving to a newer build

Change the build number and the two SHA-256 values in `inputs.json`. The Image test
workflow makes and checks the image from it.

To publish a remade image of the same build, after a fix to how images are made, raise
`revision` and the version's suffix (`17.0.0-16373615-2`). The image's `build`, which
orders images of one Android version, is the build number times 100 plus the revision, so
the service treats the remade image as newer and moves to it.

The release workflow chooses the revision itself, from the images already published and
the release channel: a stable image is `-<n>` (`17.0.0-16373615-15`), one past the highest
`n` published; a pre-release is `-<n>.<m>` (`17.0.0-16373615-15.1`) on the newest `n`, one
past its highest `m`; a development build is the next pre-release's `-<n>.<m>` with
`-dev.<run number>` after it (`make-image.py --next-revision --channel`). The service orders
them `-15` < `-15.1-dev.k` < `-15.1` < `-15.2` < `-16`. The build number carries `n` alone,
and only computers on the pre-release channel read the list that names pre-release images.

## Releasing

Before a release, run the Image test with `android: all` on the commit to release. A
Development build makes the newest Android's image for one architecture only, so a change
that breaks an older Android release or the other architecture shows up nowhere else
before the release run. The release run makes all four images and lets each one finish,
so it still reports every image's problem in one run, but each failed run costs the time
of the whole build.

The Image release workflow (`.github/workflows/release-image.yml`, run by hand) makes
every image in `inputs.json` with the project's keys and the kernel it builds, publishes
each as the GitHub release `android-<version>`, and publishes the signed list the service
reads as the release `images`. It needs these repository secrets:

- `DSA_ANDROID_KEYS_1` and `DSA_ANDROID_KEYS_2`: the key set, made once and kept, since
  every later image must be signed with the same keys for an update to keep each user's
  data. A secret holds at most 48 KB and the key set is larger, so `pack-keys.sh` splits
  it and prints the command for each part:

  ```
  subsystems/dsa/guest/image/make-keys.sh .scratch/release-keys
  subsystems/dsa/guest/image/pack-keys.sh .scratch/release-keys .scratch/release-keys-packed
  ```

- `DSA_RELEASE_SIGNING_KEY`: the list's key, from `dsa-release keygen`.

Keep a copy of both outside GitHub: a secret cannot be read back, and losing the Android
keys means no image can update an existing install again.
